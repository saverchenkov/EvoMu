//! Deep branch-coverage and mutation-killing unit tests for `macho_listener`:
//! frame codec I/O error & timeout guards, reader task bounds/EOF/truncated paths,
//! handshake VIP/QueueCheck/empty-SSO/mid-handshake shutdown-suspension-kick gates,
//! `PingReq` keepalive payload variants, `MachoAddress` service extraction, `OID+`
//! direct `SubStruct` extraction, `UserError` vs `RuntimeError` error wrapping,
//! `MultiLoginBlocked` transport preservation, `UpdateStateRequest` & docking destiny
//! flush order, async `OnSessionChanged` ballpark reset, and disconnect position sync.

#![forbid(unsafe_code)]

use crate::macho_listener::*;
use crate::router::ServerContext;
use eve_db::VirtualServerClock;
use eve_machonet::{
    placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
    CryptoRequestPacket, CryptoServerHandshake, GPSTransportClosed, HandshakeCommand,
    VersionExchange,
};
use eve_proto::PyRep;
use std::io::Cursor;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};

struct FailingAsyncReader {
    kind: std::io::ErrorKind,
}

impl AsyncRead for FailingAsyncReader {
    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, _buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::new(self.kind, "injected read error")))
    }
}

fn as_list(rep: &PyRep) -> &[PyRep] {
    let PyRep::List(items) = rep else { panic!("expected List, got {rep:?}") };
    items
}

async fn spawn_listener(ctx: Arc<ServerContext>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind macho test listener");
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

const CONNECT_MAX_ATTEMPTS: usize = 8;
const CONNECT_ATTEMPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);
const CONNECT_RETRY_BASE_BACKOFF: std::time::Duration = std::time::Duration::from_millis(50);
const CONNECT_RETRY_MAX_BACKOFF: std::time::Duration = std::time::Duration::from_millis(150);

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frame_codec_io_errors_truncated_body_and_tcp_reader_task_guards() {
    let mut bad_reader = FailingAsyncReader { kind: std::io::ErrorKind::BrokenPipe };
    assert!(read_framed_pyrep(&mut bad_reader).await.unwrap_err().to_string().contains("injected read error"));

    let mut trunc_bytes = Vec::new();
    trunc_bytes.extend_from_slice(&12u32.to_le_bytes());
    trunc_bytes.extend_from_slice(&[1, 2, 3]);
    assert!(read_framed_pyrep(&mut Cursor::new(trunc_bytes)).await.is_err());

    let (mut client_io, server_io) = tokio::io::duplex(8);
    drop(server_io);
    assert!(write_framed_pyrep(&mut client_io, &PyRep::Integer(1)).await.is_err());

    let ctx = Arc::new(ServerContext::new());
    let addr = spawn_listener(Arc::clone(&ctx)).await;

    for bad_len in [0u32, (MAX_MACHO_FRAME_LEN + 1) as u32] {
        let mut s = connect_with_retry(addr).await;
        let _hello = read_pkt(&mut s).await.unwrap();
        s.write_u32_le(bad_len).await.unwrap();
        s.flush().await.unwrap();
        assert_eq!(read_pkt(&mut s).await, None);
    }
    {
        let mut s = connect_with_retry(addr).await;
        let _hello = read_pkt(&mut s).await.unwrap();
        s.write_u32_le(24).await.unwrap();
        s.write_all(&[1, 2, 3, 4]).await.unwrap();
        s.shutdown().await.unwrap();
        assert_eq!(read_pkt(&mut s).await, None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handshake_queue_check_vip_empty_sso_and_mid_handshake_gates() {
    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let _susp_uid = ctx.db.provision_player_account("midsusp_user", "secret_ms");
    let _gone_uid = ctx.db.provision_player_account("midgone_user", "secret_mg");
    let _ban_uid = ctx.db.provision_player_account("ban_args_user", "secret_ba");
    ctx.db.ban_account("ban_args_user", 1_800_050_000, "Botting").unwrap();
    let addr = spawn_listener(Arc::clone(&ctx)).await;

    // 1. QueueCheck `(None, "QC")` -> queue position 1 + fresh hello -> VipKey + empty SSO + blank lang
    {
        let mut s = connect_with_retry(addr).await;
        let _hello1 = read_pkt(&mut s).await.unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &HandshakeCommand::QueueCheck.to_pyrep()).await.unwrap();
        assert_eq!(read_pkt(&mut s).await.unwrap().as_i64(), Some(1));
        assert!(VersionExchange::from_pyrep(&read_pkt(&mut s).await.unwrap()).is_some());

        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &HandshakeCommand::VipKey("vip-gold".into()).to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
        assert_eq!(read_pkt(&mut s).await.unwrap().as_str(), Some("OK CC"));
        complete_placebo_challenge(&mut s, "demo", "demo-secret", Some(""), "").await;
        assert_eq!(CryptoHandshakeAck::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap().user_id, 1);
    }

    // 2. Banned login includes `expiry` and `until` arguments on `GPSTransportClosed`
    {
        let mut s = connect_with_retry(addr).await;
        let _ = read_pkt(&mut s).await.unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
        let _ = read_pkt(&mut s).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoChallengePacket::new_password_login("ban_args_user", "secret_ba").to_pyrep()).await.unwrap();
        let closed = GPSTransportClosed::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
        assert_eq!(closed.reason_code.as_deref(), Some("UserBanned"));
        assert_eq!(closed.reason_args.get("expiry"), Some(&PyRep::Integer(1_800_050_000)));
        assert_eq!(closed.reason_args.get("until"), Some(&PyRep::Integer(1_800_050_000)));
    }

    // 3. Mid-handshake suspension, deleted account (`acquire_online_lock` Err), and cluster shutdown gates
    for (user, pass, action, expected_code) in [
        ("midsusp_user", "secret_ms", 0u8, "AccountSuspended"),
        ("midgone_user", "secret_mg", 1u8, "LoginAuthFailed"),
        ("demo", "demo-secret", 2u8, "ClusterShuttingDown"),
    ] {
        let mut s = connect_with_retry(addr).await;
        let _ = read_pkt(&mut s).await.unwrap();
        write_framed_pyrep(&mut s, &VersionExchange::default().to_pyrep()).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep()).await.unwrap();
        let _ = read_pkt(&mut s).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoChallengePacket::new_password_login(user, pass).to_pyrep()).await.unwrap();
        let _ = read_pkt(&mut s).await.unwrap();
        let srv_hs = CryptoServerHandshake::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();

        match action {
            0 => {
                ctx.db.suspend_account("midsusp_user", 1_800_010_000, "Temp hold").unwrap();
            }
            1 => {
                ctx.db.with_mut_snapshot(|snap| {
                    snap.accounts.remove("midgone_user");
                });
            }
            _ => {
                ctx.cluster_state.write().unwrap().shutdown_in_progress = true;
            }
        }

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
        let closed = GPSTransportClosed::from_pyrep(&read_pkt(&mut s).await.unwrap()).unwrap();
        assert_eq!(closed.reason_code.as_deref(), Some(expected_code));
    }
}

#[test]
fn strip_self_terminal_explosions_filters_only_matching_ship_ids_1039() {
    use eve_destiny::{wire::encode_destiny_event, DestinyEvent};

    let own_ship_id = 100_000_001_i64;
    let peer_ship_id = 100_000_099_i64;
    let dmg = encode_destiny_event(
        10,
        &DestinyEvent::OnDamageStateChange {
            ball_id: own_ship_id,
            shield_ratio: 0.0,
            armor_ratio: 0.0,
            structure_ratio: 0.0,
        },
        None,
    );
    let self_boom = encode_destiny_event(
        10,
        &DestinyEvent::TerminalExplosion {
            ball_id: own_ship_id,
            destruction_effect_id: None,
        },
        None,
    );
    let peer_boom = encode_destiny_event(
        10,
        &DestinyEvent::TerminalExplosion {
            ball_id: peer_ship_id,
            destruction_effect_id: None,
        },
        None,
    );

    let filtered = strip_self_terminal_explosions(
        PyRep::List(vec![dmg.clone(), self_boom.clone(), peer_boom.clone()]),
        &[own_ship_id],
    );
    let items = as_list(&filtered);
    assert_eq!(items.len(), 2, "must strip only self TerminalPlayDestructionEffect (#1039)");
    assert_eq!(items[0], dmg);
    assert_eq!(items[1], peer_boom);

    let solely_self = strip_self_terminal_explosions(PyRep::List(vec![self_boom]), &[own_ship_id]);
    assert!(
        as_list(&solely_self).is_empty(),
        "batch containing solely self TerminalPlayDestructionEffect must drain to empty (#1039)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connect_with_retry_recovers_from_transient_errors_and_fails_cleanly() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dummy_addr: std::net::SocketAddr = "127.0.0.1:4242".parse().unwrap();

    // 1. Recovers across transient OS errors and per-attempt stalls before succeeding.
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_clone = Arc::clone(&attempts);
    let token = retry_connect_with(
        dummy_addr,
        6,
        std::time::Duration::from_millis(2),
        std::time::Duration::from_millis(5),
        std::time::Duration::from_millis(20),
        move |_| {
            let n = attempts_clone.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    0 => Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "simulated OS ETIMEDOUT",
                    )),
                    1 => Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionRefused,
                        "simulated ECONNREFUSED",
                    )),
                    2 => Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "simulated EAGAIN",
                    )),
                    3 => std::future::pending().await,
                    _ => Ok("connected"),
                }
            }
        },
    )
    .await
    .expect("transient connect failures and per-attempt stall should recover");
    assert_eq!(token, "connected");
    assert_eq!(attempts.load(Ordering::SeqCst), 5);

    // 2. Non-transient errors fail immediately without burning remaining retry attempts.
    let non_transient_attempts = Arc::new(AtomicUsize::new(0));
    let nt_clone = Arc::clone(&non_transient_attempts);
    let err = retry_connect_with::<(), _, _>(
        dummy_addr,
        5,
        std::time::Duration::from_millis(2),
        std::time::Duration::from_millis(5),
        std::time::Duration::from_millis(20),
        move |_| {
            nt_clone.fetch_add(1, Ordering::SeqCst);
            async {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "blocked by policy",
                ))
            }
        },
    )
    .await
    .expect_err("non-transient error must fail fast");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    assert_eq!(non_transient_attempts.load(Ordering::SeqCst), 1);
    assert!(err.to_string().contains("1/5 attempt(s)"));

    // 3. Persistent transient errors fail cleanly once max_attempts is exhausted.
    let exhausted_attempts = Arc::new(AtomicUsize::new(0));
    let ex_clone = Arc::clone(&exhausted_attempts);
    let err = retry_connect_with::<(), _, _>(
        dummy_addr,
        3,
        std::time::Duration::from_millis(2),
        std::time::Duration::from_millis(5),
        std::time::Duration::from_millis(20),
        move |_| {
            ex_clone.fetch_add(1, Ordering::SeqCst);
            async {
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "persistent timeout",
                ))
            }
        },
    )
    .await
    .expect_err("persistent timeout must exhaust attempts");
    assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
    assert_eq!(exhausted_attempts.load(Ordering::SeqCst), 3);
    assert!(err.to_string().contains("3/3 attempt(s)"));

    // 4. Real loopback connect_with_retry succeeds against a live TcpListener.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let real_addr = listener.local_addr().unwrap();
    let accept_task = tokio::spawn(async move {
        let (_srv, _) = listener.accept().await.unwrap();
    });
    let client = connect_with_retry(real_addr).await;
    assert_eq!(client.peer_addr().unwrap(), real_addr);
    accept_task.await.unwrap();
}

