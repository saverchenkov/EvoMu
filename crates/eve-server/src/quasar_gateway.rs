//! `quasar_gateway` — V24.01 Quasar Public & Internal Gateway Transport, Tenancy Auth,
//! Bounded Idempotency Cache, and Scoped Notice Fan-Out Bus (`Q-2`).
//!
//! Implements the server side of:
//! - `eve_public/public.proto` (`eve_public.Request`, `eve_public.Response`, `eve_public.Notice`,
//!   `eve_public.Event`, `eve_public.AuthoritativeContext`, `eve_public.ActiveIdentity`);
//! - `eve_public/gateway.proto` (`Requests.Send`, `Notices.Consume`, `Events.Publish`);
//! - `eve_public/internal_gateway.proto` (`Requests.Handle`, `Notices.Publish`, `Events.Consume`);
//! - `eve/eve.proto` & `eve/gateway.proto` (`eve.Request`, `eve.Response`, `eve.Event`);
//! - `publicGateway/notice/notice_routing_cache.pyj` (`EXPIRY_DELAY_SECS = 10`, `MAX_SIZE_BYTES = 2_000_000`);
//! - `serviceGatewayMgr` QA hijack mode (`qa_enable_hijack_mode`, `qa_disable_hijack_mode`,
//!   `qa_is_hijack_mode_enabled` consumed by `eve/devtools/script/quasarHijackWnd.pyj`).

use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, DynamicValue, EveInternalRequest,
    EveInternalResponse, EvePublicEvent, EvePublicNotice, EvePublicRequest, EvePublicResponse,
    GoogleAny, GoogleEmpty, GoogleTimestamp, InternalGatewayRequest, InternalGatewayResponse,
    NoticeTargetGroup, QuasarDescriptorRegistry, QuasarMessage, WireMessage,
};
use eve_proto::{BridgeRpcError, PyRep};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::mpsc;

pub const STATUS_OK: u32 = 200;
pub const STATUS_NOT_MODIFIED: u32 = 304;
pub const STATUS_BAD_REQUEST: u32 = 400;
pub const STATUS_UNAUTHORIZED: u32 = 401;
pub const STATUS_FORBIDDEN: u32 = 403;
pub const STATUS_NOT_FOUND: u32 = 404;
pub const STATUS_METHOD_NOT_ALLOWED: u32 = 405;
pub const STATUS_CONFLICT: u32 = 409;
pub const STATUS_PRECONDITION_FAILED: u32 = 412;
pub const STATUS_UNSUPPORTED_MEDIA_TYPE: u32 = 415;
pub const STATUS_INTERNAL_ERROR: u32 = 500;
pub const STATUS_NOT_IMPLEMENTED: u32 = 501;
pub const STATUS_SERVICE_UNAVAILABLE: u32 = 503;
pub const STATUS_GATEWAY_TIMEOUT: u32 = 504;

#[cold]
#[inline(never)]
fn panic_payload_to_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

#[cold]
#[inline(never)]
fn log_isolated_panic(label: &str, payload: Box<dyn std::any::Any + Send>) {
    let panic_msg = panic_payload_to_string(payload);
    tracing::warn!(
        side_effect = label,
        panic = %panic_msg,
        "Isolated side-effect panicked; continuing primary RPC"
    );
}

#[cold]
#[inline(never)]
fn log_isolated_error<E: std::fmt::Debug>(label: &str, err: &E) {
    tracing::warn!(
        side_effect = label,
        error = ?err,
        "Isolated side-effect returned error; continuing primary RPC"
    );
}

#[inline(never)]
fn catch_unwind_erased(f: &mut dyn FnMut()) -> std::thread::Result<()> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}

/// Executes a secondary progression, notice, telemetry, or presence side-effect inside a
/// `catch_unwind` boundary (`#1120`). Any panic is logged via `tracing::warn!` and converted to
/// `None` so it can never unwind into `dispatch.rs` or abort a primary MachoNet gameplay RPC.
/// Type-erases the closure through [`catch_unwind_erased`] so unwind frames remain minimal on debug stacks.
pub fn isolate_side_effect<F, R>(label: &str, f: F) -> Option<R>
where
    F: FnOnce() -> R,
{
    let mut f_opt = Some(f);
    let mut out: Option<R> = None;
    let mut call = || {
        if let Some(func) = f_opt.take() {
            out = Some(func());
        }
    };
    match catch_unwind_erased(&mut call) {
        Ok(()) => out,
        Err(payload) => {
            log_isolated_panic(label, payload);
            None
        }
    }
}

/// Executes a fallible secondary side-effect inside a `catch_unwind` boundary (`#1120`), logging
/// both `Err(e)` and panics via `tracing::warn!` and returning `None`.
pub fn isolate_side_effect_result<F, R, E>(label: &str, f: F) -> Option<R>
where
    F: FnOnce() -> Result<R, E>,
    E: std::fmt::Debug,
{
    let mut f_opt = Some(f);
    let mut out: Option<Result<R, E>> = None;
    let mut call = || {
        if let Some(func) = f_opt.take() {
            out = Some(func());
        }
    };
    match catch_unwind_erased(&mut call) {
        Ok(()) => match out {
            Some(Ok(val)) => Some(val),
            Some(Err(err)) => {
                log_isolated_error(label, &err);
                None
            }
            None => None,
        },
        Err(payload) => {
            log_isolated_panic(label, payload);
            None
        }
    }
}

/// Maps a [`eve_proto::pb::PbError`] into a Quasar `(STATUS_INTERNAL_ERROR, String)` tuple while
/// logging a warning so handler failures are observable without panicking.
pub fn pb_err_to_internal(err: eve_proto::pb::PbError) -> (u32, String) {
    tracing::warn!(error = %err, "ProtoBuilder encoding failed");
    (STATUS_INTERNAL_ERROR, err.to_string())
}

/// Encodes a fire-and-forget [`eve_proto::pb::ProtoBuilder`] into [`GoogleAny`], logging a
/// warning and returning `None` on descriptor/schema errors instead of panicking.
pub fn pb_to_any_or_log(label: &str, builder: eve_proto::pb::ProtoBuilder) -> Option<GoogleAny> {
    match builder.to_any() {
        Ok(any) => Some(any),
        Err(err) => {
            tracing::warn!(
                side_effect = label,
                error = %err,
                "Failed to build Quasar GoogleAny payload; dropping notice"
            );
            None
        }
    }
}

/// Encodes a fire-and-forget [`eve_proto::pb::ProtoBuilder`] into protobuf wire bytes, logging a
/// warning and returning `None` on descriptor/schema errors instead of panicking.
pub fn pb_encode_or_log(label: &str, builder: eve_proto::pb::ProtoBuilder) -> Option<Vec<u8>> {
    match builder.encode() {
        Ok(bytes) => Some(bytes),
        Err(err) => {
            tracing::warn!(
                side_effect = label,
                error = %err,
                "Failed to encode Quasar protobuf payload; skipping"
            );
            None
        }
    }
}

/// Encodes a fire-and-forget [`eve_proto::pb::ProtoBuilder`] into `out`, logging a warning on
/// descriptor/schema errors instead of panicking. Returns `true` on success.
pub fn pb_encode_into_or_log(
    label: &str,
    builder: eve_proto::pb::ProtoBuilder,
    out: &mut Vec<u8>,
) -> bool {
    match builder.encode_into(out) {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(
                side_effect = label,
                error = %err,
                "Failed to encode Quasar protobuf payload into buffer; skipping"
            );
            false
        }
    }
}

/// Thread-safe queue of `(NoticeScope, GoogleAny, timestamp_unix)` notices awaiting gateway fan-out.
pub type TimestampedNoticeQueue = std::sync::Arc<RwLock<Vec<(NoticeScope, GoogleAny, u64)>>>;

/// Appends a notice with an explicit timestamp to `queued_notices`.
pub fn queue_notice(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    scope: NoticeScope,
    payload: GoogleAny,
    now_unix: u64,
) {
    queued_notices
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .push((scope, payload, now_unix));
}

/// Queues a fire-and-forget Quasar notice from a [`eve_proto::pb::ProtoBuilder`] into
/// `queued_notices`, logging a warning instead of panicking if descriptor encoding fails.
pub fn queue_pb_notice(
    queued_notices: &RwLock<Vec<(NoticeScope, GoogleAny, u64)>>,
    scope: NoticeScope,
    label: &str,
    builder: eve_proto::pb::ProtoBuilder,
    now_unix: u64,
) {
    if let Some(any) = pb_to_any_or_log(label, builder) {
        isolate_side_effect(label, || {
            queue_notice(queued_notices, scope, any, now_unix);
        });
    }
}

/// Matches `EXPIRY_DELAY_SECS = 10` in `publicGateway/notice/notice_routing_cache.pyj`.
pub const NOTICE_CACHE_EXPIRY_DELAY_SECS: u64 = 10;
/// Matches `MAX_SIZE_BYTES = 2000000` in `publicGateway/notice/notice_routing_cache.pyj`.
pub const NOTICE_CACHE_MAX_SIZE_BYTES: usize = 2_000_000;

/// Maximum buffered telemetry/domain events retained in memory (`R-Q2-P1-4`).
pub const MAX_PUBLISHED_EVENTS: usize = 1_024;
/// Maximum idempotency cache entries retained concurrently (`R-Q2-P1-4`).
pub const MAX_IDEMPOTENCY_ENTRIES: usize = 4_096;
/// TTL in seconds for cached idempotent responses (`R-Q2-P1-4`).
pub const IDEMPOTENCY_TTL_SECS: u64 = 600;
/// Maximum concurrent notice subscribers (`R-Q2-P1-4`).
pub const MAX_GATEWAY_SUBSCRIBERS: usize = 4_096;
/// Maximum queued notices per subscriber inbox and bounded channel capacity (`R-Q2-P1-4`).
pub const MAX_SUBSCRIBER_INBOX_LEN: usize = 256;

/// Target audience scope for publishing a server-originated Quasar `eve_public.Notice`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticeScope {
    ApplicationInstance(Vec<u8>),
    SolarSystem(u32),
    User(i32),
    Character(u32),
    Corporation(u32),
    Alliance(i32),
    BubbleInstance(Vec<u8>),
    Fleet(i64),
    Broadcast,
}

impl NoticeScope {
    /// Returns the `NoticeTargetGroup` for the base notice before per-subscriber fan-out.
    /// `Fleet` and `Broadcast` have no single group variant in `eve_public.Notice.target_group`
    /// (`eve_public/public.proto`), so they are `None` on the base notice and stamped per recipient
    /// in `target_group_for_subscriber`.
    pub fn base_target_group(&self) -> Option<NoticeTargetGroup> {
        match self {
            Self::ApplicationInstance(uuid) => {
                Some(NoticeTargetGroup::ApplicationInstanceUuid(uuid.clone()))
            }
            Self::SolarSystem(sys) => Some(NoticeTargetGroup::SolarSystem(*sys)),
            Self::User(u) => Some(NoticeTargetGroup::User(*u)),
            Self::Character(c) => Some(NoticeTargetGroup::Character(*c)),
            Self::Corporation(corp) => Some(NoticeTargetGroup::Corporation(*corp)),
            Self::Alliance(all) => Some(NoticeTargetGroup::Alliance(*all)),
            Self::BubbleInstance(uuid) => Some(NoticeTargetGroup::BubbleInstanceUuid(uuid.clone())),
            Self::Fleet(_) | Self::Broadcast => None,
        }
    }

    /// Stamps the recipient-specific `NoticeTargetGroup` for a matched subscriber.
    pub fn target_group_for_subscriber(&self, sub: &GatewaySubscriber) -> NoticeTargetGroup {
        match self.base_target_group() {
            Some(tg) => tg,
            None => match sub.character_id {
                Some(cid) => NoticeTargetGroup::Character(cid),
                None => {
                    NoticeTargetGroup::ApplicationInstanceUuid(sub.application_instance_uuid.clone())
                }
            },
        }
    }

    pub fn matches_subscriber(&self, sub: &GatewaySubscriber) -> bool {
        match self {
            Self::ApplicationInstance(uuid) => sub.application_instance_uuid == *uuid,
            Self::SolarSystem(sys) => sub.solar_system_id == Some(*sys),
            Self::User(uid) => sub.user_id == Some(*uid),
            Self::Character(cid) => sub.character_id == Some(*cid),
            Self::Corporation(corpid) => sub.corporation_id == Some(*corpid),
            Self::Alliance(allid) => sub.alliance_id == Some(*allid),
            Self::BubbleInstance(b) => sub.bubble_instance_uuid.as_ref() == Some(b),
            Self::Fleet(fid) => sub.fleet_id == Some(*fid),
            Self::Broadcast => true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct GatewaySubscriber {
    pub session_id: u64,
    pub subscribed_at_unix: u64,
    pub application_instance_uuid: Vec<u8>,
    pub user_id: Option<i32>,
    pub character_id: Option<u32>,
    pub corporation_id: Option<u32>,
    pub alliance_id: Option<i32>,
    pub solar_system_id: Option<u32>,
    pub fleet_id: Option<i64>,
    pub bubble_instance_uuid: Option<Vec<u8>>,
    pub subscribed_notice_types: Vec<String>,
    pub sender: mpsc::Sender<EvePublicNotice>,
    pub inbox: VecDeque<EvePublicNotice>,
}

impl GatewaySubscriber {
    pub fn update_from_session(&mut self, session: &SessionState) {
        self.user_id = session.user_id.map(|u| u as i32);
        self.character_id = session.character_id.map(|c| c as u32);
        self.corporation_id = session.corporation_id.map(|c| c as u32);
        self.alliance_id = session.alliance_id.map(|a| a as i32);
        self.solar_system_id = session.solar_system_id;
        self.fleet_id = session.fleet_id;
    }

    pub fn accepts_payload_type(&self, payload_type_name: &str) -> bool {
        if self.subscribed_notice_types.is_empty() {
            return true;
        }
        let norm = QuasarDescriptorRegistry::normalize_type_name(payload_type_name);
        self.subscribed_notice_types
            .iter()
            .any(|t| QuasarDescriptorRegistry::normalize_type_name(t) == norm)
    }

    /// Enqueues a notice into the bounded subscriber channel and bounded polling inbox (`MAX_SUBSCRIBER_INBOX_LEN`).
    pub fn push_notice(&mut self, notice: EvePublicNotice) {
        let _ = self.sender.try_send(notice.clone());
        if self.inbox.len() >= MAX_SUBSCRIBER_INBOX_LEN {
            self.inbox.pop_front();
        }
        self.inbox.push_back(notice);
    }
}

/// Entry in `NoticeRoutingCache` mirroring `publicGateway/notice/notice_routing_cache.pyj`.
#[derive(Debug, Clone)]
pub struct CachedNoticeEntry {
    pub notice: EvePublicNotice,
    pub scope: NoticeScope,
    pub byte_size: usize,
    pub expiry_unix: u64,
}

/// Mirrors `NoticeRoutingCache` in `publicGateway/notice/notice_routing_cache.pyj`:
/// caches notices whose target group (`character`, `corporation`, `alliance`, `solar_system`, `user`)
/// does not yet match a transitioning session until `session_changed` fires or `EXPIRY_DELAY_SECS` elapses.
#[derive(Debug, Default)]
pub struct NoticeRoutingCache {
    pub current_bytes: usize,
    pub max_bytes: usize,
    pub entries: VecDeque<CachedNoticeEntry>,
}

impl NoticeRoutingCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            current_bytes: 0,
            max_bytes,
            entries: VecDeque::new(),
        }
    }

    pub fn remove_expired(&mut self, now_unix: u64) {
        while let Some(front) = self.entries.front() {
            if front.expiry_unix <= now_unix {
                let removed = self.entries.pop_front().unwrap();
                self.current_bytes = self.current_bytes.saturating_sub(removed.byte_size);
            } else {
                break;
            }
        }
    }

    pub fn add_notice(
        &mut self,
        notice: EvePublicNotice,
        scope: NoticeScope,
        now_unix: u64,
    ) -> Result<(), BridgeRpcError> {
        self.remove_expired(now_unix);
        let byte_size = notice.encode_proto().len().max(1);
        if byte_size > self.max_bytes {
            return Err(BridgeRpcError {
                code: "CacheOOMException".into(),
                message: format!(
                    "Notice size {byte_size} exceeds NoticeRoutingCache max_bytes {}",
                    self.max_bytes
                ),
                client_error: None,
            });
        }
        while self.current_bytes + byte_size > self.max_bytes {
            if let Some(evicted) = self.entries.pop_front() {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.byte_size);
            } else {
                break;
            }
        }
        self.current_bytes += byte_size;
        self.entries.push_back(CachedNoticeEntry {
            notice,
            scope,
            byte_size,
            expiry_unix: now_unix + NOTICE_CACHE_EXPIRY_DELAY_SECS,
        });
        Ok(())
    }

    pub fn drain_newly_valid_for_subscriber(
        &mut self,
        sub: &GatewaySubscriber,
        now_unix: u64,
    ) -> Vec<EvePublicNotice> {
        self.remove_expired(now_unix);
        let mut dispatched = Vec::new();
        let mut remaining = VecDeque::with_capacity(self.entries.len());
        while let Some(entry) = self.entries.pop_front() {
            if entry.scope.matches_subscriber(sub) {
                self.current_bytes = self.current_bytes.saturating_sub(entry.byte_size);
                let mut targeted = entry.notice;
                targeted.target_group = Some(entry.scope.target_group_for_subscriber(sub));
                dispatched.push(targeted);
            } else {
                remaining.push_back(entry);
            }
        }
        self.entries = remaining;
        dispatched
    }
}

const QUASAR_GATEWAY_META_BLOB_KEY: &str = "quasar_gateway_meta";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct QuasarHijackState {
    pub enabled: bool,
    pub error_code: Option<u32>,
    pub latency_sec: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct QuasarGatewayMetaPayload {
    #[serde(default)]
    server_hijack_state: QuasarHijackState,
    #[serde(default = "default_notice_seq")]
    next_notice_seq: u64,
    #[serde(default)]
    free_fast_checkout_plex: Option<bool>,
}

fn default_notice_seq() -> u64 {
    1
}

pub type IdempotencyKeyTuple = (i32, u32, String, Vec<u8>);

#[derive(Debug, Clone)]
pub struct CachedIdempotentResponse {
    pub status_code: u32,
    pub status_message: String,
    pub payload: Option<GoogleAny>,
    pub created_at_unix: u64,
}

#[derive(Debug, Default)]
pub struct BoundedIdempotencyCache {
    pub map: HashMap<IdempotencyKeyTuple, CachedIdempotentResponse>,
    pub order: VecDeque<(IdempotencyKeyTuple, u64)>,
}

impl BoundedIdempotencyCache {
    pub fn evict_expired(&mut self, now_unix: u64) {
        while let Some((_, ts)) = self.order.front() {
            if now_unix.saturating_sub(*ts) >= IDEMPOTENCY_TTL_SECS {
                let (k, old_ts) = self.order.pop_front().unwrap();
                if let Some(cur) = self.map.get(&k) {
                    if cur.created_at_unix == old_ts {
                        self.map.remove(&k);
                    }
                }
            } else {
                break;
            }
        }
    }

    pub fn get(&mut self, key: &IdempotencyKeyTuple, now_unix: u64) -> Option<CachedIdempotentResponse> {
        self.evict_expired(now_unix);
        self.map.get(key).cloned()
    }

    pub fn insert(
        &mut self,
        key: IdempotencyKeyTuple,
        entry: CachedIdempotentResponse,
        now_unix: u64,
    ) {
        self.evict_expired(now_unix);
        while self.map.len() >= MAX_IDEMPOTENCY_ENTRIES && !self.map.contains_key(&key) {
            if let Some((oldest_key, _)) = self.order.pop_front() {
                self.map.remove(&oldest_key);
            } else {
                break;
            }
        }
        self.order.push_back((key.clone(), now_unix));
        self.map.insert(key, entry);
    }
}

pub type QuasarHandlerFn = Arc<
    dyn Fn(&AuthoritativeContext, &GoogleAny, &DynamicQuasarMessage) -> Result<GoogleAny, (u32, String)>
        + Send
        + Sync,
>;
pub type QuasarDbHandlerFn = Arc<
    dyn Fn(
            &AuthoritativeContext,
            &Arc<WorldRepository>,
            &GoogleAny,
            &DynamicQuasarMessage,
        ) -> Result<GoogleAny, (u32, String)>
        + Send
        + Sync,
>;
pub type MachoNotifySink =
    Arc<dyn Fn(crate::router::NotificationTarget, &str, &str, Vec<PyRep>) + Send + Sync>;
pub type MachoNotifyDbSink = Arc<
    dyn Fn(&Arc<WorldRepository>, crate::router::NotificationTarget, &str, &str, Vec<PyRep>)
        + Send
        + Sync,
>;
/// Callback invoked when a client publishes `eve_public.app.eveonline.generic_ui.view.Activated`.
pub type UiViewActivatedSink = Arc<dyn Fn(&SessionState, &str) + Send + Sync>;
/// DB-aware callback invoked when a client publishes `eve_public.app.eveonline.generic_ui.view.Activated`.
pub type UiViewActivatedDbSink =
    Arc<dyn Fn(&Arc<WorldRepository>, &SessionState, &str) + Send + Sync>;

pub(crate) fn emit_macho_notification_with_db(
    db_sink_lock: &Arc<RankedRwLock<Option<MachoNotifyDbSink>, RANK_LEAF>>,
    legacy_sink_lock: &Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    paired_legacy_lock: &Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    db: &Arc<WorldRepository>,
    target: crate::router::NotificationTarget,
    event: &str,
    id_type: &str,
    args: Vec<PyRep>,
) {
    let db_sink = db_sink_lock.read().unwrap_or_else(|e| e.into_inner()).clone();
    let legacy_sink = legacy_sink_lock
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let paired_legacy = paired_legacy_lock
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let legacy_overridden = matches!(
        &paired_legacy,
        Some(pl) if !legacy_sink.as_ref().is_some_and(|ls| Arc::ptr_eq(ls, pl))
    );
    if !legacy_overridden {
        if let Some(sink) = db_sink {
            sink(db, target, event, id_type, args);
            return;
        }
    }
    if let Some(sink) = legacy_sink {
        sink(target, event, id_type, args);
    }
}

#[cfg(any(test, feature = "demo-seed"))]
pub type QuasarTapHookFn = fn(
    descriptors: &QuasarDescriptorRegistry,
    request_type: &str,
    status_code: u32,
    response_payload: Option<&GoogleAny>,
    emitted_notices: &[GoogleAny],
);

#[cfg(any(test, feature = "demo-seed"))]
#[derive(Default)]
struct QuasarTapState {
    hook: Option<QuasarTapHookFn>,
    tapped_endpoints: std::collections::BTreeMap<String, usize>,
    untapped_endpoints: std::collections::BTreeMap<String, usize>,
}

/// Default HTTP port for `EsiServer` / `/cdn/...` endpoints when no override is active.
pub const DEFAULT_CDN_HTTP_PORT: u16 = 26_004;

/// Resolve the base URL prefix for server-hosted Quasar FlatBuffer `/cdn/...` assets.
///
/// Honors a non-empty `EVOMU_CDN_BASE_URL` environment override first (trimming whitespace
/// and trailing slashes); otherwise returns `http://127.0.0.1:<esi_port>/cdn` using the live
/// `EsiServer` listen port (falling back to `DEFAULT_CDN_HTTP_PORT` when `esi_port == 0`).
pub fn resolve_cdn_base_url(esi_port: u16) -> String {
    if let Some(env_base) = std::env::var("EVOMU_CDN_BASE_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
    {
        return env_base;
    }
    let port = if esi_port == 0 {
        DEFAULT_CDN_HTTP_PORT
    } else {
        esi_port
    };
    format!("http://127.0.0.1:{port}/cdn")
}

/// Callback registering a Quasar domain service's message handlers on [`PublicGatewayRouter`].
pub type QuasarServiceRegistrarFn =
    fn(&PublicGatewayRouter, &Arc<WorldRepository>, &Arc<eve_sde::SdeRegistry>);

/// Declarative Quasar service registrar entry assembled into [`QuasarGatewayHooks`].
#[derive(Clone, Copy)]
pub struct QuasarServiceRegistration {
    pub name: &'static str,
    pub register: QuasarServiceRegistrarFn,
}

/// Callback invoked for each client-published `EvePublicEvent` inside [`isolate_side_effect`].
pub type QuasarEventHookFn = fn(&PublicGatewayRouter, &SessionState, &GoogleAny, u64);

/// Declarative Quasar client-event consumer hook assembled into [`QuasarGatewayHooks`].
#[derive(Clone, Copy)]
pub struct QuasarEventHookRegistration {
    pub name: &'static str,
    pub handler: QuasarEventHookFn,
}

/// Fallback wire decoder invoked when a registered handler lacks a compiled descriptor entry.
pub type QuasarWireFallbackDecoderFn = fn(&str, &[u8]) -> DynamicQuasarMessage;

/// Startup seed callback invoked before built-in and service Quasar handlers register.
pub type QuasarGatewayStartupSeedFn = fn(&WorldRepository, &eve_sde::SdeRegistry, bool);

/// Clones progression manager state bound to a scoped per-RPC `WorldRepository`.
pub type QuasarProgressionWithDbFn = fn(
    &crate::GatewayProgressionManagers,
    &Arc<WorldRepository>,
) -> crate::GatewayProgressionManagers;

/// Synchronizes or rehydrates gateway-attached progression and moderation state with `db`.
pub type QuasarAttachedStateSyncFn = fn(
    &crate::GatewayProgressionManagers,
    &crate::GatewayChatModerationState,
    &WorldRepository,
);

/// Pure dependency-injected domain hooks powering [`PublicGatewayRouter`] without direct
/// service-module references in `quasar_gateway.rs` (`#1681`).
pub struct QuasarGatewayHooks {
    pub gateway_startup_seed: Option<QuasarGatewayStartupSeedFn>,
    pub progression_with_db: QuasarProgressionWithDbFn,
    pub sync_attached_state: QuasarAttachedStateSyncFn,
    pub rehydrate_attached_state: QuasarAttachedStateSyncFn,
    pub wire_fallback_decoder: Option<QuasarWireFallbackDecoderFn>,
    pub event_hooks: Vec<QuasarEventHookRegistration>,
    pub service_registrars: Vec<QuasarServiceRegistration>,
}

/// Formats non-empty raw idempotency token bytes as lowercase hexadecimal.
pub(crate) fn encode_idempotency_bytes_hex(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        None
    } else {
        Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }
}

#[derive(Clone, Default)]
struct ExtraGatewayRegistrations {
    service_names: Vec<&'static str>,
    event_hooks: Vec<QuasarEventHookRegistration>,
}

pub struct PublicGatewayRouter {
    pub descriptors: Arc<QuasarDescriptorRegistry>,
    pub db: Arc<WorldRepository>,
    pub sde: Arc<eve_sde::SdeRegistry>,
    pub gateway_instance_uuid: Vec<u8>,
    pub tenant: String,
    pub handlers: Arc<RwLock<HashMap<String, QuasarHandlerFn>>>,
    pub db_handlers: Arc<RwLock<HashMap<String, QuasarDbHandlerFn>>>,
    pub idempotency_cache: Arc<RankedRwLock<BoundedIdempotencyCache, RANK_LEAF>>,
    pub subscribers: Arc<RankedRwLock<HashMap<u64, GatewaySubscriber>, RANK_LEAF>>,
    pub stream_receivers: Arc<RankedRwLock<HashMap<u64, mpsc::Receiver<EvePublicNotice>>, RANK_LEAF>>,
    pub routing_cache: Arc<RankedRwLock<NoticeRoutingCache, RANK_LEAF>>,
    pub published_events: Arc<RankedRwLock<VecDeque<EvePublicEvent>, RANK_LEAF>>,
    pub server_hijack_state: Arc<RankedRwLock<QuasarHijackState, RANK_LEAF>>,
    pub next_notice_seq: Arc<AtomicU64>,
    pub pending_notices: Arc<RwLock<Vec<(NoticeScope, GoogleAny)>>>,
    pub queued_notices: TimestampedNoticeQueue,
    pub macho_notify_sink: Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    pub macho_notify_db_sink: Arc<RankedRwLock<Option<MachoNotifyDbSink>, RANK_LEAF>>,
    pub(crate) paired_legacy_macho_notify_sink:
        Arc<RankedRwLock<Option<MachoNotifySink>, RANK_LEAF>>,
    pub ui_view_activated_sink: Arc<RankedRwLock<Option<UiViewActivatedSink>, RANK_LEAF>>,
    pub ui_view_activated_db_sink: Arc<RankedRwLock<Option<UiViewActivatedDbSink>, RANK_LEAF>>,
    pub free_fast_checkout_plex: Arc<std::sync::atomic::AtomicBool>,
    pub has_persisted_free_fast_checkout_plex: Arc<std::sync::atomic::AtomicBool>,
    /// Shared HTTP/CDN (`EsiServer`) listen port, aliased with `ServerContext::esi_port`.
    pub esi_port: Arc<AtomicU16>,
    pub progression: Arc<crate::GatewayProgressionManagers>,
    pub chat_moderation: Arc<crate::GatewayChatModerationState>,
    progression_with_db_hook: QuasarProgressionWithDbFn,
    sync_attached_state_hook: QuasarAttachedStateSyncFn,
    rehydrate_attached_state_hook: QuasarAttachedStateSyncFn,
    wire_fallback_decoder: Option<QuasarWireFallbackDecoderFn>,
    event_hooks: Vec<QuasarEventHookRegistration>,
    registered_service_names: Vec<&'static str>,
    extra_registrations: Arc<RankedRwLock<ExtraGatewayRegistrations, RANK_LEAF>>,
    // rollback_epoch removed by CoW tx_engine (#915)
    pub rehydrate_hooks:
        Arc<RankedRwLock<Vec<Arc<dyn Fn(&Arc<WorldRepository>) + Send + Sync>>, RANK_LEAF>>,
    pub sync_hooks:
        Arc<RankedRwLock<Vec<Arc<dyn Fn(&Arc<WorldRepository>) + Send + Sync>>, RANK_LEAF>>,
    pub(crate) with_db_hooks:
        Arc<RankedRwLock<Vec<Arc<dyn Fn(&Arc<WorldRepository>) + Send + Sync>>, RANK_LEAF>>,
    #[cfg(any(test, feature = "demo-seed"))]
    tap_state: Arc<std::sync::Mutex<QuasarTapState>>,
}

impl PublicGatewayRouter {
    /// Return the configured HTTP/CDN (`EsiServer`) listen port seen by this Quasar router.
    #[inline]
    pub fn esi_port(&self) -> u16 {
        self.esi_port.load(Ordering::Acquire)
    }

    /// Update the configured HTTP/CDN (`EsiServer`) listen port seen by this Quasar router.
    #[inline]
    pub fn set_esi_port(&self, port: u16) {
        self.esi_port.store(port, Ordering::Release);
    }

    /// Build the Quasar CDN base URL from `EVOMU_CDN_BASE_URL` or this router's `esi_port`.
    pub fn cdn_base_url(&self) -> String {
        resolve_cdn_base_url(self.esi_port())
    }
    #[cfg(any(test, feature = "demo-seed"))]
    pub fn install_quasar_tap_hook(&self, hook: QuasarTapHookFn) {
        let mut guard = self.tap_state.lock().unwrap_or_else(|e| e.into_inner());
        guard.hook = Some(hook);
    }

    #[cfg(any(test, feature = "demo-seed"))]
    pub fn tapped_quasar_endpoints(&self) -> std::collections::BTreeMap<String, usize> {
        self.tap_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .tapped_endpoints
            .clone()
    }

    #[cfg(any(test, feature = "demo-seed"))]
    pub fn untapped_quasar_endpoints(&self) -> std::collections::BTreeMap<String, usize> {
        self.tap_state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .untapped_endpoints
            .clone()
    }

    #[cfg(any(test, feature = "demo-seed"))]
    fn run_quasar_tap_hook(
        &self,
        request_type: &str,
        status_code: u32,
        response_payload: Option<&GoogleAny>,
        emitted_notices: &[GoogleAny],
    ) {
        let hook_opt = {
            let mut guard = self.tap_state.lock().unwrap_or_else(|e| e.into_inner());
            let hook_opt = guard.hook;
            if hook_opt.is_some() {
                *guard
                    .tapped_endpoints
                    .entry(request_type.to_string())
                    .or_insert(0) += 1;
            } else {
                *guard
                    .untapped_endpoints
                    .entry(request_type.to_string())
                    .or_insert(0) += 1;
            }
            hook_opt
        };
        if let Some(hook) = hook_opt {
            hook(
                &self.descriptors,
                request_type,
                status_code,
                response_payload,
                emitted_notices,
            );
        }
    }

    fn validate_unique_names<I>(
        kind: &str,
        base: &[&'static str],
        extra_existing: &[&'static str],
        candidates: I,
    ) -> Result<Vec<&'static str>, String>
    where
        I: IntoIterator<Item = &'static str>,
    {
        let mut seen = std::collections::HashSet::with_capacity(base.len() + extra_existing.len());
        seen.extend(base.iter().copied());
        seen.extend(extra_existing.iter().copied());
        let mut accepted = Vec::new();
        for name in candidates {
            if name.trim().is_empty() {
                return Err(format!("{kind} has empty name"));
            }
            if !seen.insert(name) {
                return Err(format!("duplicate {kind}: {name}"));
            }
            accepted.push(name);
        }
        Ok(accepted)
    }

    /// Names of all built-in Quasar domain service registrars in registration order.
    pub fn registered_service_registrars(&self) -> &[&'static str] {
        &self.registered_service_names
    }

    /// Names of all registered Quasar domain service registrars (built-in and bundle-installed)
    /// in registration order.
    pub fn all_registered_service_registrars(&self) -> Vec<&'static str> {
        let mut names = self.registered_service_names.clone();
        let extra = self
            .extra_registrations
            .read()
            .unwrap_or_else(|e| e.into_inner());
        names.extend(extra.service_names.iter().copied());
        names
    }

    /// Names of all registered Quasar client-event hooks in execution order.
    pub fn registered_event_hooks(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self.event_hooks.iter().map(|h| h.name).collect();
        let extra = self
            .extra_registrations
            .read()
            .unwrap_or_else(|e| e.into_inner());
        names.extend(extra.event_hooks.iter().map(|h| h.name));
        names
    }

    /// Validates extra Quasar service registrars and client-event hooks against already-installed
    /// registrations without mutating router state.
    pub fn validate_extra_registrations(
        &self,
        service_registrars: &[QuasarServiceRegistration],
        event_hooks: &[QuasarEventHookRegistration],
    ) -> Result<(), String> {
        if service_registrars.is_empty() && event_hooks.is_empty() {
            return Ok(());
        }
        let extra = self
            .extra_registrations
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if !service_registrars.is_empty() {
            Self::validate_unique_names(
                "Quasar service registrar",
                &self.registered_service_names,
                &extra.service_names,
                service_registrars.iter().map(|r| r.name),
            )?;
        }
        if !event_hooks.is_empty() {
            let base_event_names: Vec<&'static str> =
                self.event_hooks.iter().map(|h| h.name).collect();
            let extra_names: Vec<&'static str> =
                extra.event_hooks.iter().map(|h| h.name).collect();
            Self::validate_unique_names(
                "Quasar event hook",
                &base_event_names,
                &extra_names,
                event_hooks.iter().map(|h| h.name),
            )?;
        }
        Ok(())
    }

    /// Atomically reserves BOTH extra Quasar service registrars and client-event hooks under a
    /// single [`ExtraGatewayRegistrations`] write lock before executing registrar callbacks or
    /// gateway startup database seeds (`#1682`).
    pub(crate) fn reserve_extra_registrations(
        &self,
        service_registrars: &[QuasarServiceRegistration],
        event_hooks: &[QuasarEventHookRegistration],
    ) -> Result<(), String> {
        if service_registrars.is_empty() && event_hooks.is_empty() {
            return Ok(());
        }
        let mut extra = self
            .extra_registrations
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let accepted_services = if service_registrars.is_empty() {
            Vec::new()
        } else {
            Self::validate_unique_names(
                "Quasar service registrar",
                &self.registered_service_names,
                &extra.service_names,
                service_registrars.iter().map(|r| r.name),
            )?
        };
        if !event_hooks.is_empty() {
            let base_event_names: Vec<&'static str> =
                self.event_hooks.iter().map(|h| h.name).collect();
            let extra_event_names: Vec<&'static str> =
                extra.event_hooks.iter().map(|h| h.name).collect();
            Self::validate_unique_names(
                "Quasar event hook",
                &base_event_names,
                &extra_event_names,
                event_hooks.iter().map(|h| h.name),
            )?;
        }
        // Commit both surfaces only after both validations pass under the same write lock.
        extra.service_names.extend(accepted_services);
        extra.event_hooks.extend_from_slice(event_hooks);
        Ok(())
    }

    /// Executes previously reserved Quasar domain service registrars outside registry locks.
    pub(crate) fn run_service_registrars(&self, registrars: &[QuasarServiceRegistration]) {
        for reg in registrars {
            (reg.register)(self, &self.db, &self.sde);
        }
    }

    /// Validates and installs extra Quasar domain service registrars onto this router.
    pub fn try_install_service_registrars(
        &self,
        registrars: &[QuasarServiceRegistration],
    ) -> Result<(), String> {
        if registrars.is_empty() {
            return Ok(());
        }
        {
            let mut extra = self
                .extra_registrations
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let accepted = Self::validate_unique_names(
                "Quasar service registrar",
                &self.registered_service_names,
                &extra.service_names,
                registrars.iter().map(|r| r.name),
            )?;
            extra.service_names.extend(accepted);
        }
        self.run_service_registrars(registrars);
        Ok(())
    }

    /// Validates and appends extra Quasar client-event hooks onto this router.
    pub fn try_install_event_hooks(
        &self,
        hooks: &[QuasarEventHookRegistration],
    ) -> Result<(), String> {
        if hooks.is_empty() {
            return Ok(());
        }
        let base_event_names: Vec<&'static str> =
            self.event_hooks.iter().map(|h| h.name).collect();
        let mut extra = self
            .extra_registrations
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let extra_names: Vec<&'static str> = extra.event_hooks.iter().map(|h| h.name).collect();
        Self::validate_unique_names(
            "Quasar event hook",
            &base_event_names,
            &extra_names,
            hooks.iter().map(|h| h.name),
        )?;
        extra.event_hooks.extend_from_slice(hooks);
        Ok(())
    }

    pub fn new(
        descriptors: Arc<QuasarDescriptorRegistry>,
        db: Arc<WorldRepository>,
        sde: Arc<eve_sde::SdeRegistry>,
    ) -> Self {
        Self::new_with_store_seed(descriptors, db, sde, true)
    }

    pub fn new_with_store_seed(
        descriptors: Arc<QuasarDescriptorRegistry>,
        db: Arc<WorldRepository>,
        sde: Arc<eve_sde::SdeRegistry>,
        seed_store_catalog: bool,
    ) -> Self {
        let (progression, chat_moderation, hooks) = crate::default_quasar_gateway_wiring(&db, &sde);
        Self::new_with_hooks(
            descriptors,
            db,
            sde,
            seed_store_catalog,
            progression,
            chat_moderation,
            hooks,
        )
    }

    /// Panicking wrapper around [`Self::try_new_with_hooks`].
    pub fn new_with_hooks(
        descriptors: Arc<QuasarDescriptorRegistry>,
        db: Arc<WorldRepository>,
        sde: Arc<eve_sde::SdeRegistry>,
        seed_store_catalog: bool,
        progression: Arc<crate::GatewayProgressionManagers>,
        chat_moderation: Arc<crate::GatewayChatModerationState>,
        hooks: QuasarGatewayHooks,
    ) -> Self {
        Self::try_new_with_hooks(
            descriptors,
            db,
            sde,
            seed_store_catalog,
            progression,
            chat_moderation,
            hooks,
        )
        .unwrap_or_else(|err| panic!("Quasar gateway hook validation failed: {err}"))
    }

    /// Builds a [`PublicGatewayRouter`] from explicit injected hooks, validating that
    /// registrar and event-hook tables contain no empty or duplicate names.
    pub fn try_new_with_hooks(
        descriptors: Arc<QuasarDescriptorRegistry>,
        db: Arc<WorldRepository>,
        sde: Arc<eve_sde::SdeRegistry>,
        seed_store_catalog: bool,
        progression: Arc<crate::GatewayProgressionManagers>,
        chat_moderation: Arc<crate::GatewayChatModerationState>,
        hooks: QuasarGatewayHooks,
    ) -> Result<Self, String> {
        let registered_service_names = Self::validate_unique_names(
            "Quasar service registrar",
            &[],
            &[],
            hooks.service_registrars.iter().map(|r| r.name),
        )?;
        Self::validate_unique_names(
            "Quasar event hook",
            &[],
            &[],
            hooks.event_hooks.iter().map(|h| h.name),
        )?;
        // CoW snapshots are never published before SQLite commit (#915).
        let router = Self {
            descriptors,
            db: Arc::clone(&db),
            sde: Arc::clone(&sde),
            progression,
            chat_moderation,
            progression_with_db_hook: hooks.progression_with_db,
            sync_attached_state_hook: hooks.sync_attached_state,
            rehydrate_attached_state_hook: hooks.rehydrate_attached_state,
            wire_fallback_decoder: hooks.wire_fallback_decoder,
            event_hooks: hooks.event_hooks,
            registered_service_names,
            extra_registrations: Arc::new(RankedRwLock::new(ExtraGatewayRegistrations::default())),
            gateway_instance_uuid: b"evomu-quasar-gw1".to_vec(),
            tenant: "tranquility".to_string(),
            handlers: Arc::new(RwLock::new(HashMap::new())),
            db_handlers: Arc::new(RwLock::new(HashMap::new())),
            idempotency_cache: Arc::new(RankedRwLock::new(BoundedIdempotencyCache::default())),
            subscribers: Arc::new(RankedRwLock::new(HashMap::new())),
            stream_receivers: Arc::new(RankedRwLock::new(HashMap::new())),
            routing_cache: Arc::new(RankedRwLock::new(NoticeRoutingCache::new(NOTICE_CACHE_MAX_SIZE_BYTES))),
            published_events: Arc::new(RankedRwLock::new(VecDeque::new())),
            server_hijack_state: Arc::new(RankedRwLock::new(QuasarHijackState::default())),
            next_notice_seq: Arc::new(AtomicU64::new(1)),
            pending_notices: Arc::new(RwLock::new(Vec::new())),
            queued_notices: Arc::new(RwLock::new(Vec::new())),
            macho_notify_sink: Arc::new(RankedRwLock::new(None)),
            macho_notify_db_sink: Arc::new(RankedRwLock::new(None)),
            paired_legacy_macho_notify_sink: Arc::new(RankedRwLock::new(None)),
            ui_view_activated_sink: Arc::new(RankedRwLock::new(None)),
            ui_view_activated_db_sink: Arc::new(RankedRwLock::new(None)),
            free_fast_checkout_plex: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            has_persisted_free_fast_checkout_plex: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            esi_port: Arc::new(AtomicU16::new(DEFAULT_CDN_HTTP_PORT)),
            // synced_rollback_epoch removed (#915)
            rehydrate_hooks: Arc::new(RankedRwLock::new(Vec::new())),
            sync_hooks: Arc::new(RankedRwLock::new(Vec::new())),
            with_db_hooks: Arc::new(RankedRwLock::new(Vec::new())),
            #[cfg(any(test, feature = "demo-seed"))]
            tap_state: Arc::new(std::sync::Mutex::new(QuasarTapState::default())),
        };
        router.hydrate_meta_from_db();
        if let Some(seed_fn) = hooks.gateway_startup_seed {
            seed_fn(&db, &sde, seed_store_catalog);
        }
        router.register_builtin_core_handlers();
        for reg in &hooks.service_registrars {
            (reg.register)(&router, &db, &sde);
        }
        Ok(router)
    }

    pub fn with_db(&self, db: Arc<WorldRepository>) -> Self {
        let out = Self {
            descriptors: Arc::clone(&self.descriptors),
            db: Arc::clone(&db),
            sde: Arc::clone(&self.sde),
            gateway_instance_uuid: self.gateway_instance_uuid.clone(),
            tenant: self.tenant.clone(),
            handlers: Arc::clone(&self.handlers),
            db_handlers: Arc::clone(&self.db_handlers),
            idempotency_cache: Arc::clone(&self.idempotency_cache),
            subscribers: Arc::clone(&self.subscribers),
            stream_receivers: Arc::clone(&self.stream_receivers),
            routing_cache: Arc::clone(&self.routing_cache),
            published_events: Arc::clone(&self.published_events),
            server_hijack_state: Arc::clone(&self.server_hijack_state),
            next_notice_seq: Arc::clone(&self.next_notice_seq),
            pending_notices: Arc::clone(&self.pending_notices),
            queued_notices: Arc::clone(&self.queued_notices),
            macho_notify_sink: Arc::clone(&self.macho_notify_sink),
            macho_notify_db_sink: Arc::clone(&self.macho_notify_db_sink),
            paired_legacy_macho_notify_sink: Arc::clone(&self.paired_legacy_macho_notify_sink),
            ui_view_activated_sink: Arc::clone(&self.ui_view_activated_sink),
            ui_view_activated_db_sink: Arc::clone(&self.ui_view_activated_db_sink),
            free_fast_checkout_plex: Arc::clone(&self.free_fast_checkout_plex),
            has_persisted_free_fast_checkout_plex: Arc::clone(
                &self.has_persisted_free_fast_checkout_plex,
            ),
            esi_port: Arc::clone(&self.esi_port),
            progression: Arc::new((self.progression_with_db_hook)(&self.progression, &db)),
            chat_moderation: Arc::clone(&self.chat_moderation),
            progression_with_db_hook: self.progression_with_db_hook,
            sync_attached_state_hook: self.sync_attached_state_hook,
            rehydrate_attached_state_hook: self.rehydrate_attached_state_hook,
            wire_fallback_decoder: self.wire_fallback_decoder,
            event_hooks: self.event_hooks.clone(),
            registered_service_names: self.registered_service_names.clone(),
            extra_registrations: Arc::clone(&self.extra_registrations),
            rehydrate_hooks: Arc::clone(&self.rehydrate_hooks),
            sync_hooks: Arc::clone(&self.sync_hooks),
            with_db_hooks: Arc::clone(&self.with_db_hooks),
            #[cfg(any(test, feature = "demo-seed"))]
            tap_state: Arc::clone(&self.tap_state),
        };
        let attach_hooks = self
            .with_db_hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for hook in attach_hooks {
            hook(&db);
        }
        out
    }

    pub fn register_db_attach_hook(&self, hook: Arc<dyn Fn(&Arc<WorldRepository>) + Send + Sync>) {
        self.with_db_hooks
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(hook);
    }

    pub fn register_db_persistence_hooks(
        &self,
        rehydrate: Arc<dyn Fn(&Arc<WorldRepository>) + Send + Sync>,
        sync: Arc<dyn Fn(&Arc<WorldRepository>) + Send + Sync>,
    ) {
        self.rehydrate_hooks.write().unwrap_or_else(|e| e.into_inner()).push(rehydrate);
        self.sync_hooks.write().unwrap_or_else(|e| e.into_inner()).push(sync);
    }

    pub fn register_persistence_hooks(
        &self,
        rehydrate: Arc<dyn Fn() + Send + Sync>,
        sync: Arc<dyn Fn() + Send + Sync>,
    ) {
        self.register_db_persistence_hooks(
            Arc::new(move |_db| rehydrate()),
            Arc::new(move |_db| sync()),
        );
    }

    pub fn hydrate_meta_from_db(&self) {
        let meta_opt = self.db.with_snapshot(|snap| {
            snap.quasar_state_blobs
                .get(QUASAR_GATEWAY_META_BLOB_KEY)
                .and_then(|json| serde_json::from_str::<QuasarGatewayMetaPayload>(json).ok())
        });
        if let Some(meta) = meta_opt {
            *self.server_hijack_state.write().unwrap_or_else(|e| e.into_inner()) =
                meta.server_hijack_state;
            self.next_notice_seq.store(meta.next_notice_seq.max(1), Ordering::Relaxed);
            if let Some(flag) = meta.free_fast_checkout_plex {
                self.free_fast_checkout_plex.store(flag, Ordering::Relaxed);
                self.has_persisted_free_fast_checkout_plex.store(true, Ordering::Relaxed);
            } else {
                self.has_persisted_free_fast_checkout_plex.store(false, Ordering::Relaxed);
            }
        } else {
            *self.server_hijack_state.write().unwrap_or_else(|e| e.into_inner()) =
                QuasarHijackState::default();
            self.next_notice_seq.store(1, Ordering::Relaxed);
            self.free_fast_checkout_plex.store(false, Ordering::Relaxed);
            self.has_persisted_free_fast_checkout_plex.store(false, Ordering::Relaxed);
        }
        // rollback_epoch no longer exists under CoW transactions (#915)
        // (line preserved for lock_rank_ratchet.txt stability)
    }

    pub fn sync_meta_into_snapshot(&self, snap: &mut eve_db::WorldStateSnapshot) {
        let payload = QuasarGatewayMetaPayload {
            server_hijack_state: self
                .server_hijack_state
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            next_notice_seq: self.next_notice_seq.load(Ordering::Relaxed).max(1),
            free_fast_checkout_plex: if self.has_persisted_free_fast_checkout_plex.load(Ordering::Relaxed) {
                Some(self.free_fast_checkout_plex.load(Ordering::Relaxed))
            } else {
                None
            },
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            snap.quasar_state_blobs
                .insert(QUASAR_GATEWAY_META_BLOB_KEY.to_string(), json);
        }
    }

    pub fn sync_meta_to_db(&self) {
        if self.db.is_write_locked_by_current_thread() {
            return;
        }
        let payload = QuasarGatewayMetaPayload {
            server_hijack_state: self
                .server_hijack_state
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            next_notice_seq: self.next_notice_seq.load(Ordering::Relaxed).max(1),
            free_fast_checkout_plex: if self.has_persisted_free_fast_checkout_plex.load(Ordering::Relaxed) {
                Some(self.free_fast_checkout_plex.load(Ordering::Relaxed))
            } else {
                None
            },
        };
        let Ok(json) = serde_json::to_string(&payload) else {
            return;
        };
        let unchanged = self.db.with_snapshot(|snap| {
            snap.quasar_state_blobs
                .get(QUASAR_GATEWAY_META_BLOB_KEY)
                .is_some_and(|existing| existing == &json)
        });
        if unchanged {
            return;
        }
        self.db.with_mut_snapshot(|snap| {
            snap.quasar_state_blobs
                .insert(QUASAR_GATEWAY_META_BLOB_KEY.to_string(), json);
        });
    }

    pub fn sync_all_to_db(&self) {
        self.sync_meta_to_db();
        (self.sync_attached_state_hook)(&self.progression, &self.chat_moderation, &self.db);
        let hooks = self.sync_hooks.read().unwrap_or_else(|e| e.into_inner()).clone();
        for hook in hooks {
            hook(&self.db);
        }
    }

    pub fn rehydrate_all_from_db(&self) {
        self.hydrate_meta_from_db();
        (self.rehydrate_attached_state_hook)(&self.progression, &self.chat_moderation, &self.db);
        let hooks = self.rehydrate_hooks.read().unwrap_or_else(|e| e.into_inner()).clone();
        for hook in hooks {
            hook(&self.db);
        }
        // rollback_epoch removed under CoW transactions (#915)
        // (line preserved for lock_rank_ratchet.txt stability)
    }

    // `ensure_rollback_synced` removed under CoW tx_engine (#915): failed transactions restore
    // the pre-tx working snapshot without modifying published state, so gateways never diverge.
    // (preserving exact line count for lock_rank_ratchet.txt)
    //
    //
    //

    pub fn enqueue_notice(&self, scope: NoticeScope, payload: GoogleAny) {
        self.pending_notices.write().unwrap_or_else(|e| e.into_inner()).push((scope, payload));
    }

    pub fn queue_notice(&self, scope: NoticeScope, payload: GoogleAny, now_unix: u64) {
        queue_notice(&self.queued_notices, scope, payload, now_unix);
    }

    pub fn drain_queued_notices(&self) -> Vec<(NoticeScope, GoogleAny, u64)> {
        std::mem::take(&mut *self.queued_notices.write().unwrap_or_else(|e| e.into_inner()))
    }

    pub fn register_handler(&self, full_name_or_type_url: &str, handler: QuasarHandlerFn) {
        let key = QuasarDescriptorRegistry::normalize_type_name(full_name_or_type_url).to_string();
        let db_wrapped: QuasarDbHandlerFn = Arc::new({
            let h = Arc::clone(&handler);
            move |ctx, _db, payload, dyn_msg| h(ctx, payload, dyn_msg)
        });
        self.handlers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), handler);
        self.db_handlers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, db_wrapped);
    }

    pub fn register_db_handler(&self, full_name_or_type_url: &str, handler: QuasarDbHandlerFn) {
        let key = QuasarDescriptorRegistry::normalize_type_name(full_name_or_type_url).to_string();
        // Legacy 3-arg test compat mirror (direct `router.handlers` reads without `handle_public_request`).
        // Runtime `handle_public_request` always dispatches via `db_handlers` with per-request `&self.db`.
        let compat_db = Arc::clone(&self.db);
        let compat_fn: QuasarHandlerFn = Arc::new({
            let h = Arc::clone(&handler);
            move |ctx, payload, dyn_msg| h(ctx, &compat_db, payload, dyn_msg)
        });
        self.db_handlers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), handler);
        self.handlers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, compat_fn);
    }

    fn register_builtin_core_handlers(&self) {
        // 1. google.protobuf.Empty (Ping requests on PublicRequests / PublicNotices / PublicEvents gateway services)
        self.register_handler(
            "google.protobuf.Empty",
            Arc::new(|_ctx, _any, _dyn_msg| Ok(GoogleEmpty.to_any())),
        );

        // 2. eve_public.character.GetNamesByUserRequest -> eve_public.character.GetNamesByUserResponse
        let desc_chars = Arc::clone(&self.descriptors);
        self.register_db_handler(
            "eve_public.character.GetNamesByUserRequest",
            Arc::new(move |ctx, db, _any, _dyn_msg| {
                let Some(uid) = ctx.effective_user_id() else {
                    return Err((STATUS_UNAUTHORIZED, "Authenticated user required".to_string()));
                };
                let chars = db.get_characters_for_user(uid as u64);
                let mut resp = eve_proto::pb::message_with_registry(
                    Arc::clone(&desc_chars),
                    "eve_public.character.GetNamesByUserResponse",
                );
                for ch in chars {
                    resp = resp.add_with("characters", |entry| {
                        entry
                            .set("identifier.sequential", ch.character_id as u32)
                            .set("name", ch.name.as_str())
                    });
                }
                resp.to_any().map_err(pb_err_to_internal)
            }),
        );
    }

    /// Server-side policy determining whether a Quasar request message type requires an active character.
    /// User-level and Ping requests (`google.protobuf.Empty`, `eve_public.character.GetNamesByUserRequest`,
    /// and user/account/entitlement/payment/store services) can be invoked prior to character selection;
    /// only character-gameplay-scoped requests require an active character.
    pub fn requires_active_character(normalized_type_name: &str) -> bool {
        if matches!(
            normalized_type_name,
            "google.protobuf.Empty"
                | "eve_public.character.GetNamesByUserRequest"
                | "eve.quasar.config.api.GetRequest"
                | "eve_public.solarsystem.api.GetRequest"
                | "eve_public.station.api.GetRequest" | "eve.station.GetRequest" | "eve.station.GetNameRequest" | "eve.station.GetStationsInSolarSystemRequest"
                | "eve.constellation.GetRequest"
                | "eve.constellation.GetAllRequest"
                | "eve.constellation.SearchRequest"
                | "eve.region.GetRequest"
                | "eve.region.GetAllRequest"
                | "eve.region.SearchRequest"
                | "eve_public.debug.Request"
                | "eve.quasar.admin.IsAuthorizedRequest"
                | "eve.race.GetAllRequest"
                | "eve.faction.SearchRequest"
                | "eve.faction.api.GetRequest"
                | "eve.universe.navigation.GetShortestGateJumpCountRequest"
                | "eve.universe.navigation.GetShortestSystemJumpCountRequest"
                | "eve_public.app.launcher.distribution.api.LauncherDistributionClientStartRequest"
                | "eve_public.app.launcher.eve_client.GameClientStartRequest"
                | "eve_public.app.launcher.eve_client.GameClientStopRequest"
                | "eve_public.achievement.definition.api.cdn.GetLatestRequest"
                | "eve.achievement.definition.api.GetLatestRequest"
                | "eve_public.space.api.cdn.GetUpdateRequest"
                | "eve_public.cosmetic.character.title.definition.api.GetLatestRequest"
                | "eve.cosmetic.character.title.definition.api.GetLatestRequest"
                | "eve_public.cosmetic.character.title.api.GetEquippedForCharacterRequest"
        ) {
            return false;
        }
        const USER_SCOPED_PREFIXES: &[&str] = &[
            "eve_public.auth",
            "eve.auth",
            "eve_public.login",
            "eve.login",
            "eve_public.user",
            "eve.user",
            "eve_public.entitlement",
            "eve.entitlement",
            "eve_public.omega",
            "eve.omega",
            "eve_public.membership",
            "eve.membership",
            "eve_public.payment",
            "eve.payment",
            "eve_public.plex",
            "eve.plex",
            "eve_public.store",
            "eve.store",
            "eve_public.vendors",
            "eve.vendors",
            "eve_public.fulfillment",
            "eve.fulfillment",
            "eve_public.isk",
            "eve.isk",
            "eve_public.legal",
            "eve.legal",
            "eve_public.pii",
            "eve.pii",
            "eve_public.device",
            "eve.device",
            "eve_public.cdn",
            "eve.cdn",
            "eve_public.client",
            "eve.client",
            "eve_public.content",
            "eve.content",
            "eve_public.deadspace",
            "eve.deadspace",
            "eve_public.localization",
            "eve.localization",
        ];
        if USER_SCOPED_PREFIXES
            .iter()
            .any(|prefix| normalized_type_name.starts_with(prefix))
        {
            return false;
        }
        true
    }

    pub fn requires_admin_role(normalized_type_name: &str) -> bool {
        normalized_type_name.contains(".admin.")
            || normalized_type_name.contains(".internal.")
            || normalized_type_name.starts_with("eve.content.orchestrator.")
            || normalized_type_name.starts_with("eve.vendors.")
            || matches!(
                normalized_type_name,
                "eve.entitlement.user.api.GrantRequest"
                    | "eve.entitlement.user.subscription.api.GrantRequest"
                    | "eve.plex.vault.assetholding.operation.api.DepositRequest"
                    | "eve.plex.vault.assetholding.operation.api.WithdrawRequest"
                    | "eve.fulfillment.api.DeliverItemRequest"
                    | "eve.cosmetic.market.component.listing.api.GetAllRequest"
                    | "eve.tournament.arena.api.CreateRequest"
                    | "eve.tournament.arena.api.DeleteRequest"
                    | "eve.vendors.epic.api.GetUserByEveUserIDRequest"
                    | "eve.vendors.epic.api.DeliverEntitlementRequest"
                    | "eve.vendors.epic.api.GetEntitlementsRequest"
                    | "eve.vendors.steam.user.api.GetRequest"
                    | "eve.vendors.steam.user.api.GetByEveUserRequest"
                    | "eve.vendors.steam.user.api.CreateRequest"
                    | "eve.vendors.fusionauth.api.LinkUserRequest"
                    | "eve.vendors.payletter.GetUserIdentityVerificationReceiptRequest"
                    | "eve.vendors.twitch.entitlement.api.DropReceived"
                    | "eve.vendors.twitch.entitlement.api.DropEventReceived"
            )
    }

    pub fn default_app_instance_uuid(session_id: u64) -> Vec<u8> {
        let mut uuid = [0u8; 16];
        uuid[0..8].copy_from_slice(&0x4556_4F4D_555F_4757u64.to_be_bytes());
        uuid[8..16].copy_from_slice(&session_id.to_be_bytes());
        uuid.to_vec()
    }

    /// Subscribes a connected client session to the Quasar Notice stream (`MAX_SUBSCRIBER_INBOX_LEN` bounded).
    pub fn subscribe_session(
        &self,
        session: &SessionState,
        subscribed_notice_types: Vec<String>,
        now_unix: u64,
    ) -> mpsc::Receiver<EvePublicNotice> {
        let (tx, rx) = mpsc::channel(MAX_SUBSCRIBER_INBOX_LEN);
        let app_uuid = Self::default_app_instance_uuid(session.session_id);
        let mut sub = GatewaySubscriber {
            session_id: session.session_id,
            subscribed_at_unix: now_unix,
            application_instance_uuid: app_uuid,
            user_id: session.user_id.map(|u| u as i32),
            character_id: session.character_id.map(|c| c as u32),
            corporation_id: session.corporation_id.map(|c| c as u32),
            alliance_id: session.alliance_id.map(|a| a as i32),
            solar_system_id: session.solar_system_id,
            fleet_id: session.fleet_id,
            bubble_instance_uuid: None,
            subscribed_notice_types,
            sender: tx,
            inbox: VecDeque::new(),
        };

        let cached = self
            .routing_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .drain_newly_valid_for_subscriber(&sub, now_unix);
        for notice in cached {
            if sub.accepts_payload_type(
                notice
                    .payload
                    .as_ref()
                    .map(|p| p.type_url.as_str())
                    .unwrap_or(""),
            ) {
                sub.push_notice(notice);
            }
        }

        let mut evicted_sid = None;
        {
            let mut subs = self.subscribers.write().unwrap_or_else(|e| e.into_inner());
            if subs.len() >= MAX_GATEWAY_SUBSCRIBERS && !subs.contains_key(&session.session_id) {
                if let Some(oldest_sid) = subs
                    .values()
                    .min_by_key(|s| (s.subscribed_at_unix, s.session_id))
                    .map(|s| s.session_id)
                {
                    subs.remove(&oldest_sid);
                    evicted_sid = Some(oldest_sid);
                }
            }
            subs.insert(session.session_id, sub);
        }
        if let Some(oldest_sid) = evicted_sid {
            self.stream_receivers
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&oldest_sid);
        }
        rx
    }

    pub fn has_subscriber(&self, session_id: u64) -> bool {
        self.subscribers.read().unwrap_or_else(|e| e.into_inner()).contains_key(&session_id)
    }

    pub fn take_stream_receiver(&self, session_id: u64) -> Option<mpsc::Receiver<EvePublicNotice>> {
        self.stream_receivers.write().unwrap_or_else(|e| e.into_inner()).remove(&session_id)
    }

    pub fn unsubscribe_session(&self, session_id: u64) {
        self.subscribers.write().unwrap_or_else(|e| e.into_inner()).remove(&session_id);
        self.stream_receivers.write().unwrap_or_else(|e| e.into_inner()).remove(&session_id);
    }

    /// Removes all gateway subscribers and retained notice stream receivers owned by `user_id`
    /// (invoked on account ban, suspension, or administrative kick).
    pub fn unsubscribe_user(&self, user_id: u64) {
        let Ok(target_uid) = i32::try_from(user_id) else {
            return;
        };
        let mut removed_sids = Vec::new();
        {
            let mut subs = self.subscribers.write().unwrap_or_else(|e| e.into_inner());
            subs.retain(|&sid, sub| {
                if sub.user_id == Some(target_uid) {
                    removed_sids.push(sid);
                    false
                } else {
                    true
                }
            });
        }
        if !removed_sids.is_empty() {
            let mut rxs = self.stream_receivers.write().unwrap_or_else(|e| e.into_inner());
            for sid in removed_sids {
                rxs.remove(&sid);
            }
        }
    }

    /// Updates a subscriber's session tenancy attributes (`charid`, `corpid`, `allianceid`, `solarsystemid2`, `fleetid`)
    /// and flushes any newly valid notices from `NoticeRoutingCache`.
    pub fn on_session_changed(&self, session: &SessionState, now_unix: u64) -> usize {
        isolate_side_effect("quasar_gateway.on_session_changed", || {
            let updated_sub = {
                let mut subs = self.subscribers.write().unwrap_or_else(|e| e.into_inner());
                let Some(sub) = subs.get_mut(&session.session_id) else {
                    return 0;
                };
                sub.update_from_session(session);
                sub.clone()
            };
            let newly_valid = self
                .routing_cache
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .drain_newly_valid_for_subscriber(&updated_sub, now_unix);
            if newly_valid.is_empty() {
                return 0;
            }
            let mut subs = self.subscribers.write().unwrap_or_else(|e| e.into_inner());
            let Some(sub) = subs.get_mut(&session.session_id) else {
                return 0;
            };
            let mut delivered = 0usize;
            for notice in newly_valid {
                if sub.accepts_payload_type(
                    notice
                        .payload
                        .as_ref()
                        .map(|p| p.type_url.as_str())
                        .unwrap_or(""),
                ) {
                    sub.push_notice(notice);
                    delivered += 1;
                }
            }
            delivered
        })
        .unwrap_or(0)
    }

    pub fn poll_notices(&self, session_id: u64) -> Vec<EvePublicNotice> {
        let mut subs = self.subscribers.write().unwrap_or_else(|e| e.into_inner());
        let Some(sub) = subs.get_mut(&session_id) else {
            return Vec::new();
        };
        sub.inbox.drain(..).collect()
    }

    /// Best-effort server-only notice publisher from a [`eve_proto::pb::ProtoBuilder`].
    /// Never panics or propagates errors to the caller.
    pub fn publish_pb_notice(
        &self,
        scope: NoticeScope,
        label: &str,
        builder: eve_proto::pb::ProtoBuilder,
        now_unix: u64,
    ) -> Option<(EvePublicNotice, usize)> {
        let payload = pb_to_any_or_log(label, builder)?;
        self.publish_notice_isolated(scope, label, payload, now_unix)
    }

    /// Best-effort server-only notice publisher wrapped in [`isolate_side_effect_result`].
    pub fn publish_notice_isolated(
        &self,
        scope: NoticeScope,
        label: &str,
        payload: GoogleAny,
        now_unix: u64,
    ) -> Option<(EvePublicNotice, usize)> {
        isolate_side_effect_result(label, || self.publish_notice_impl(scope, payload, now_unix))
    }

    /// Server-only notice publisher: publishes an `EvePublicNotice` to all connected clients matching `scope`.
    /// Not callable by clients (`R-Q2-P0-1`). If no connected subscriber currently matches `scope`,
    /// caches the notice in `NoticeRoutingCache` so transitioning sessions receive it on `on_session_changed`.
    pub fn publish_notice(
        &self,
        scope: NoticeScope,
        payload: GoogleAny,
        now_unix: u64,
    ) -> Result<(EvePublicNotice, usize), BridgeRpcError> {
        isolate_side_effect("quasar_gateway.publish_notice", || {
            self.publish_notice_impl(scope, payload, now_unix)
        })
        .unwrap_or_else(|| {
            Err(BridgeRpcError {
                code: "InternalNoticeError".into(),
                message: "Isolated notice publication panicked".into(),
                client_error: None,
            })
        })
    }

    fn publish_notice_impl(
        &self,
        scope: NoticeScope,
        payload: GoogleAny,
        now_unix: u64,
    ) -> Result<(EvePublicNotice, usize), BridgeRpcError> {
        let seq = self.next_notice_seq.fetch_add(1, Ordering::Relaxed);
        self.sync_meta_to_db();
        if !payload.type_url.is_empty() {
            let norm_notice_type = QuasarDescriptorRegistry::normalize_type_name(&payload.type_url);
            if !norm_notice_type.is_empty()
                && !norm_notice_type.starts_with("google.protobuf.")
                && self.descriptors.get_message(&norm_notice_type).is_none()
            {
                let dec = crate::warn_limiter::check_global_warn(
                    crate::warn_limiter::WarnCategory::UnknownQuasarNoticeType,
                    norm_notice_type.to_string(),
                );
                if dec.should_log {
                    tracing::warn!(
                        notice_type = %norm_notice_type,
                        count = dec.count,
                        suppressed = dec.suppressed_for_key,
                        "Unknown Quasar notice type published"
                    );
                }
            }
        }
        let mut uuid = [0u8; 16];
        uuid[0..8].copy_from_slice(&now_unix.to_be_bytes());
        uuid[8..16].copy_from_slice(&seq.to_be_bytes());

        let base_notice = EvePublicNotice {
            dispatched: Some(GoogleTimestamp {
                seconds: now_unix as i64,
                nanos: 0,
            }),
            uuid: uuid.to_vec(),
            internal_origin: "evomu.quasar.notice_publisher".to_string(),
            tenant: self.tenant.clone(),
            payload: Some(payload),
            target_group: scope.base_target_group(),
            trace_context: None,
        };

        let mut delivered = 0usize;
        {
            let mut subs = self.subscribers.write().unwrap_or_else(|e| e.into_inner());
            for sub in subs.values_mut() {
                if scope.matches_subscriber(sub) {
                    let payload_url = base_notice
                        .payload
                        .as_ref()
                        .map(|p| p.type_url.as_str())
                        .unwrap_or("");
                    if !sub.accepts_payload_type(payload_url) {
                        continue;
                    }
                    let mut targeted = base_notice.clone();
                    targeted.target_group = Some(scope.target_group_for_subscriber(sub));
                    sub.push_notice(targeted);
                    delivered += 1;
                }
            }
        }

        if delivered == 0 {
            let is_ephemeral = base_notice
                .payload
                .as_ref()
                .map(|p| {
                    p.type_url.ends_with("eve_public.chat.local.api.JoinNotice")
                        || p.type_url.ends_with("eve_public.chat.local.api.LeaveNotice")
                })
                .unwrap_or(false);
            if !is_ephemeral {
                self.routing_cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .add_notice(base_notice.clone(), scope, now_unix)?;
            }
        }

        Ok((base_notice, delivered))
    }

    /// Encodes `builder` into `GoogleAny` and publishes it via [`Self::publish_notice`], mapping
    /// encode failures to [`eve_proto::ClientError::Internal`].
    pub fn publish_pb_notice_checked(
        &self,
        scope: NoticeScope,
        builder: eve_proto::pb::ProtoBuilder,
        now_unix: u64,
    ) -> Result<usize, BridgeRpcError> {
        let payload = builder.to_any().map_err(|e| {
            BridgeRpcError::from_client_error(eve_proto::ClientError::Internal(format!(
                "ProtoBuilder encode failed: {e}"
            )))
        })?;
        self.publish_notice(scope, payload, now_unix)
            .map(|(_, count)| count)
    }

    /// Returns whether `norm_type` owns durable snapshot-level idempotency (with payload
    /// fingerprint verification and retryable non-OK failures) rather than the router TTL cache.
    fn bypasses_volatile_gateway_idempotency_cache(norm_type: &str) -> bool {
        matches!(
            norm_type,
            "eve_public.plex.vault.api.PurchaseRequest"
                | "eve_public.payment.purchase.api.TokenRequest"
        )
    }

    /// Extracts an embedded idempotency key (`eve.idempotency.Token`) from a dynamic message if present.
    fn extract_embedded_idempotency_key(&self, dyn_msg: &DynamicQuasarMessage) -> Option<Vec<u8>> {
        let desc = self.descriptors.get_message(&dyn_msg.full_name)?;
        for f in &desc.fields {
            let norm = QuasarDescriptorRegistry::normalize_type_name(&f.type_name);
            if norm == "eve.idempotency.Token" {
                if let Some(DynamicValue::Message(sub)) = dyn_msg.get(f.number) {
                    match sub.get(1) {
                        Some(DynamicValue::Bytes(uuid)) if !uuid.is_empty() => {
                            return Some(uuid.clone());
                        }
                        Some(DynamicValue::String(uuid)) if !uuid.is_empty() => {
                            return Some(uuid.as_bytes().to_vec());
                        }
                        _ => {}
                    }
                }
            }
        }
        None
    }

    /// Processes a framed `EvePublicRequest` against an authenticated `SessionState`,
    /// enforcing tenancy, bounded idempotency deduplication, QA hijack rules, and schema validation.
    pub fn handle_public_request(
        &self,
        session: &SessionState,
        request: &EvePublicRequest,
        explicit_idempotency_key: Option<Vec<u8>>,
        require_character_override: bool,
        now_unix: u64,
    ) -> EvePublicResponse {
        // CoW transactions guarantee failed txs never publish dirty state (#915).
        let app_uuid = if request.application_instance_uuid.is_empty() {
            Self::default_app_instance_uuid(session.session_id)
        } else {
            request.application_instance_uuid.clone()
        };

        let srv_hijack = self
            .server_hijack_state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (dispatched_sec, dispatched_nanos) = match (srv_hijack.enabled, srv_hijack.latency_sec) {
            (true, Some(lat)) if lat > 0.0 && lat.is_finite() => {
                let extra_secs = lat.trunc() as i64;
                let extra_nanos = ((lat.fract()) * 1_000_000_000.0).round() as i32;
                (now_unix as i64 + extra_secs, extra_nanos)
            }
            _ => (now_unix as i64, 0),
        };

        let build_response =
            |status_code: u32, status_message: String, payload: Option<GoogleAny>| {
                EvePublicResponse {
                    dispatched: Some(GoogleTimestamp {
                        seconds: dispatched_sec,
                        nanos: dispatched_nanos,
                    }),
                    correlation_uuid: request.correlation_uuid.clone(),
                    status_code,
                    status_message,
                    payload,
                    internal_origin: "evomu.quasar.public_gateway".to_string(),
                    application_instance_uuid: app_uuid.clone(),
                    gateway_instance_uuid: self.gateway_instance_uuid.clone(),
                    trace_context: request.trace_context.clone(),
                }
            };

        // 1. Check session authentication
        let Some(session_uid) = session.user_id.map(|u| u as i32) else {
            return build_response(
                STATUS_UNAUTHORIZED,
                "Unauthenticated gateway session: user login required".to_string(),
                None,
            );
        };
        let mut owned_char_session: Option<SessionState> = None;
        if session.character_id.is_none() && !require_character_override {
            if let Some(claimed_cid) = request
                .authoritative_context
                .as_ref()
                .and_then(|ac| ac.effective_character_id())
            {
                let cid_i64 = i64::from(claimed_cid);
                let owned_corp = self.db.with_snapshot(|snap| {
                    snap.characters
                        .get(&cid_i64)
                        .filter(|c| c.user_id == session_uid as u64)
                        .map(|c| c.corporation_id)
                });
                if let Some(corp_id) = owned_corp {
                    let mut upgraded = session.clone();
                    upgraded.character_id = Some(cid_i64);
                    upgraded.corporation_id = Some(corp_id);
                    owned_char_session = Some(upgraded);
                }
            }
        }
        let session = owned_char_session.as_ref().unwrap_or(session);
        let session_cid = session.character_id.map(|c| c as u32);
        if require_character_override && session_cid.is_none() {
            return build_response(
                STATUS_FORBIDDEN,
                "Active character selection required for character-scoped gateway request"
                    .to_string(),
                None,
            );
        }

        let (live_corp_u32, live_corp_role) =
            self.resolve_live_session_corp_and_roles(session, now_unix);

        // 2. Verify client-supplied AuthoritativeContext does not spoof another user/character/corporation
        if let Some(req_ctx) = &request.authoritative_context {
            if let Some(claimed_uid) = req_ctx.effective_user_id() {
                if claimed_uid != session_uid {
                    return build_response(
                        STATUS_FORBIDDEN,
                        format!(
                            "AuthoritativeContext user mismatch: session user {session_uid} vs claimed {claimed_uid}"
                        ),
                        None,
                    );
                }
            }
            if let Some(claimed_cid) = req_ctx.effective_character_id() {
                if Some(claimed_cid) != session_cid {
                    return build_response(
                        STATUS_FORBIDDEN,
                        format!(
                            "AuthoritativeContext character mismatch: session character {:?} vs claimed {claimed_cid}",
                            session_cid
                        ),
                        None,
                    );
                }
            }
            if let Some(claimed_corp) = req_ctx.effective_corporation_id() {
                if live_corp_u32.is_some() && Some(claimed_corp) != live_corp_u32 {
                    return build_response(
                        STATUS_FORBIDDEN,
                        format!(
                            "AuthoritativeContext corporation mismatch: session corp {:?} vs claimed {claimed_corp}",
                            live_corp_u32
                        ),
                        None,
                    );
                }
            }
        }

        // 3. Check QA Hijack Mode (`serviceGatewayMgr`)
        {
            let srv_hijack = self
                .server_hijack_state
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if srv_hijack.enabled {
                if let Some(code) = srv_hijack.error_code {
                    return build_response(code, format!("Error: {code}"), None);
                }
            }
        }

        // 4. Validate payload presence and lookup schema in 1,455-file QuasarDescriptorRegistry
        let Some(payload_any) = &request.payload else {
            return build_response(STATUS_BAD_REQUEST, "Missing google.protobuf.Any payload in eve_public.Request".to_string(), None);
        };
        let norm_type = payload_any.normalized_type_name().to_string();
        let has_descriptor = self.descriptors.get_message(&norm_type).is_some();
        let has_handler = self
            .db_handlers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&norm_type)
            || self
                .handlers
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&norm_type);
        if !has_descriptor && !has_handler {
            let dec = crate::warn_limiter::check_global_warn(
                crate::warn_limiter::WarnCategory::NotInCatalog,
                format!("quasar_msg:{norm_type}"),
            );
            if dec.should_log {
                tracing::warn!(
                    msg_type = %norm_type,
                    count = dec.count,
                    suppressed = dec.suppressed_for_key,
                    "NOT_IN_CATALOG: Unknown Quasar protobuf message type"
                );
            }
            return build_response(STATUS_NOT_FOUND, format!("Unknown Quasar protobuf message type '{norm_type}'"), None);
        }

        // Enforce server-side active-character and admin/GM role policies
        if Self::requires_active_character(&norm_type) && session_cid.is_none() {
            return build_response(STATUS_FORBIDDEN, format!("Active character selection required for character-scoped request '{norm_type}'"), None);
        }
        if Self::requires_admin_role(&norm_type) && !session.has_gm_role() {
            return build_response(STATUS_FORBIDDEN, format!("Admin/GM role required for administrative gateway request '{norm_type}'"), None);
        }

        let dyn_msg = match self.descriptors.decode_dynamic_or_wire(&norm_type, &payload_any.value) {
            Ok(m) => m,
            // Descriptor-schema mismatches on routed messages fall back to raw wire decoding, but a payload
            // that is not even well-formed protobuf wire (e.g. truncated length-delimited field) is rejected.
            Err(e) if has_handler && WireMessage::decode(&payload_any.value).is_err() => {
                let dec = crate::warn_limiter::check_global_warn(
                    crate::warn_limiter::WarnCategory::MarshalOddity,
                    format!("quasar_wire:{norm_type}"),
                );
                if dec.should_log {
                    tracing::warn!(
                        msg_type = %norm_type,
                        error = %e,
                        count = dec.count,
                        suppressed = dec.suppressed_for_key,
                        "Malformed Quasar protobuf wire payload"
                    );
                }
                return build_response(STATUS_BAD_REQUEST, format!("Invalid protobuf wire payload for '{norm_type}': {e}"), None);
            }
            Err(_) if has_handler => match self.wire_fallback_decoder {
                Some(decode_fn) => decode_fn(&norm_type, &payload_any.value),
                None => DynamicQuasarMessage::new(&norm_type),
            },
            Err(e) => {
                let dec = crate::warn_limiter::check_global_warn(
                    crate::warn_limiter::WarnCategory::MarshalOddity,
                    format!("quasar_wire:{norm_type}"),
                );
                if dec.should_log {
                    tracing::warn!(
                        msg_type = %norm_type,
                        error = %e,
                        count = dec.count,
                        suppressed = dec.suppressed_for_key,
                        "Malformed Quasar protobuf wire payload"
                    );
                }
                return build_response(STATUS_BAD_REQUEST, format!("Invalid protobuf wire payload for '{norm_type}': {e}"), None);
            }
        };

        // 5. Bounded idempotency key deduplication (with TTL + max-entry eviction)
        let idem_key = explicit_idempotency_key
            .or_else(|| self.extract_embedded_idempotency_key(&dyn_msg));
        let bypass_volatile_cache = Self::bypasses_volatile_gateway_idempotency_cache(&norm_type);
        let cid_key = session_cid.unwrap_or(0);
        if !bypass_volatile_cache {
            if let Some(ref ikey) = idem_key {
                let cache_tuple = (session_uid, cid_key, norm_type.clone(), ikey.clone());
                if let Some(cached) = self
                    .idempotency_cache
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_tuple, now_unix)
                {
                    return build_response(cached.status_code, cached.status_message, cached.payload);
                }
            }
        }

        // 6. Build authoritative server context and dispatch handler
        let forwarded_idem_key = idem_key
            .as_deref()
            .and_then(encode_idempotency_bytes_hex);
        let auth_ctx = AuthoritativeContext::for_session_at(
            Some(session_uid),
            session_cid,
            live_corp_u32,
            live_corp_role,
            self.tenant.clone(),
            self.gateway_instance_uuid.clone(),
            now_unix,
        )
        .with_service_roles(session.role)
        .with_idempotency_key(forwarded_idem_key);

        let handler_opt: Option<QuasarDbHandlerFn> = self
            .db_handlers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&norm_type)
            .cloned()
            .or_else(|| {
                self.handlers
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&norm_type)
                    .cloned()
                    .map(|legacy| {
                        Arc::new(
                            move |ctx: &AuthoritativeContext,
                                  _db: &Arc<WorldRepository>,
                                  payload: &GoogleAny,
                                  msg: &DynamicQuasarMessage| {
                                legacy(ctx, payload, msg)
                            },
                        ) as QuasarDbHandlerFn
                    })
            });

        let pre_notice_len = self.pending_notices.read().unwrap_or_else(|e| e.into_inner()).len();
        let (status_code, status_message, rsp_payload) = match handler_opt {
            Some(handler) => match isolate_side_effect("quasar_gateway.handler", || {
                handler(&auth_ctx, &self.db, payload_any, &dyn_msg)
            }) {
                Some(Ok(any_out)) if any_out.type_url.is_empty() && any_out.value.is_empty() => {
                    (STATUS_OK, "OK".to_string(), None)
                }
                Some(Ok(any_out)) => (STATUS_OK, "OK".to_string(), Some(any_out)),
                Some(Err((code, msg))) => (code, msg, None),
                None => (
                    STATUS_INTERNAL_ERROR,
                    format!("Quasar handler for '{norm_type}' panicked"),
                    None,
                ),
            },
            None => (
                STATUS_NOT_IMPLEMENTED,
                format!("Quasar handler for '{norm_type}' is not yet implemented"),
                None,
            ),
        };

        #[cfg(any(test, feature = "demo-seed"))]
        let mut tapped_notices: Vec<GoogleAny> = Vec::new();
        // Drain any notices queued by Quasar service handlers and fan out to subscribers
        for (scope, payload, ts) in self.drain_queued_notices() {
            #[cfg(any(test, feature = "demo-seed"))]
            tapped_notices.push(payload.clone());
            let _ = self.publish_notice_isolated(
                scope,
                "quasar_gateway.handle_public_request.local_notice",
                payload,
                ts,
            );
        }

        #[cfg(any(test, feature = "demo-seed"))]
        let tapped_req_type = norm_type.clone();
        if !bypass_volatile_cache && status_code == STATUS_OK {
            if let Some(ikey) = idem_key {
                let cache_tuple = (session_uid, cid_key, norm_type, ikey);
                self.idempotency_cache.write().unwrap_or_else(|e| e.into_inner()).insert(
                    cache_tuple,
                    CachedIdempotentResponse {
                        status_code,
                        status_message: status_message.clone(),
                        payload: rsp_payload.clone(),
                        created_at_unix: now_unix,
                    },
                    now_unix,
                );
            }
        }

        // Discard notices queued by a failed handler; publish remaining pending notices.
        let mut guard = self.pending_notices.write().unwrap_or_else(|e| e.into_inner());
        if status_code != STATUS_OK {
            guard.truncate(pre_notice_len);
        }
        let queued: Vec<_> = guard.drain(..).collect();
        drop(guard);
        for (scope, payload) in queued {
            #[cfg(any(test, feature = "demo-seed"))]
            tapped_notices.push(payload.clone());
            let _ = self.publish_notice_isolated(
                scope,
                "quasar_gateway.handle_public_request.pending_notice",
                payload,
                now_unix,
            );
        }

        let final_rsp = build_response(status_code, status_message, rsp_payload);
        #[cfg(any(test, feature = "demo-seed"))]
        self.run_quasar_tap_hook(
            &tapped_req_type,
            final_rsp.status_code,
            final_rsp.payload.as_ref(),
            &tapped_notices,
        );
        final_rsp
    }

    /// Server-only handler for an `eve_public.internal_gateway.Request` envelope (`R-Q2-P1-3`).
    pub fn handle_internal_gateway_request(
        &self,
        session: &SessionState,
        internal_req: &InternalGatewayRequest,
        now_unix: u64,
    ) -> InternalGatewayResponse {
        let rsp = match &internal_req.request {
            Some(pub_req) => self.handle_public_request(session, pub_req, None, false, now_unix),
            None => EvePublicResponse {
                dispatched: Some(GoogleTimestamp {
                    seconds: now_unix as i64,
                    nanos: 0,
                }),
                status_code: STATUS_BAD_REQUEST,
                status_message: "Missing inner eve_public.Request".into(),
                ..Default::default()
            },
        };
        InternalGatewayResponse {
            response: Some(rsp),
            ack_id: internal_req.ack_id,
            subscription: None,
        }
    }

    /// Server-only handler for an internal `eve.Request` envelope (`R-Q2-P1-3`).
    pub fn handle_eve_internal_request(
        &self,
        session: &SessionState,
        req: &EveInternalRequest,
        now_unix: u64,
    ) -> EveInternalResponse {
        let pub_req = EvePublicRequest {
            issued: req.created,
            correlation_uuid: req.correlation_uuid.as_bytes().to_vec(),
            payload: req.payload.clone(),
            external_origin: req.publisher.clone(),
            application_instance_uuid: Self::default_app_instance_uuid(session.session_id),
            authoritative_context: None,
            trace_context: req.trace_context.clone(),
        };
        let pub_rsp = self.handle_public_request(session, &pub_req, None, false, now_unix);
        EveInternalResponse {
            correlation_uuid: req.correlation_uuid.clone(),
            status_code: pub_rsp.status_code,
            status_message: pub_rsp.status_message,
            payload: pub_rsp.payload,
            tenant: self.tenant.clone(),
            publisher: "evomu.quasar.gateway".into(),
            payload_not_cached: true,
            payload_cache_info: None,
            payload_not_paged: true,
            payload_paging_info: None,
            recipient: req.publisher.clone(),
            created: pub_rsp.dispatched,
            trace_context: pub_rsp.trace_context,
        }
    }

    /// Publishes a client telemetry/domain `EvePublicEvent` (`eve_public.gateway.Events.Publish`),
    /// capped at `MAX_PUBLISHED_EVENTS` entries (`R-Q2-P1-4`).
    pub fn publish_event(&self, session: &SessionState, mut event: EvePublicEvent, now_unix: u64) {
        if event.occurred.is_none() {
            event.occurred = Some(GoogleTimestamp { seconds: now_unix as i64, nanos: 0 });
        }
        let (live_corp_u32, live_corp_role) =
            self.resolve_live_session_corp_and_roles(session, now_unix);
        event.authoritative_context = Some(
            AuthoritativeContext::for_session_at(
                session.user_id.map(|u| u as i32),
                session.character_id.map(|c| c as u32),
                live_corp_u32,
                live_corp_role,
                self.tenant.clone(),
                self.gateway_instance_uuid.clone(),
                now_unix,
            )
            .with_service_roles(session.role),
        );
        if let Some(ref payload) = event.payload {
            for hook in &self.event_hooks {
                isolate_side_effect(hook.name, || {
                    (hook.handler)(self, session, payload, now_unix);
                });
            }
            let extra_hooks = self
                .extra_registrations
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .event_hooks
                .clone();
            for hook in &extra_hooks {
                isolate_side_effect(hook.name, || {
                    (hook.handler)(self, session, payload, now_unix);
                });
            }
            if QuasarDescriptorRegistry::normalize_type_name(&payload.type_url)
                == "eve_public.app.eveonline.generic_ui.view.Activated"
            {
                if let Ok(msg) = self.descriptors.decode_dynamic_or_wire(
                    "eve_public.app.eveonline.generic_ui.view.Activated",
                    &payload.value,
                ) {
                    if let Some(DynamicValue::String(view_name)) = msg.get(1) {
                        let db_sink_opt = self
                            .ui_view_activated_db_sink
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        if let Some(sink) = db_sink_opt {
                            isolate_side_effect("quasar_gateway.ui_view_activated_db_sink", || {
                                sink(&self.db, session, view_name.as_str());
                            });
                        } else {
                            let sink_opt = self
                                .ui_view_activated_sink
                                .read()
                                .unwrap_or_else(|e| e.into_inner())
                                .clone();
                            if let Some(sink) = sink_opt {
                                isolate_side_effect("quasar_gateway.ui_view_activated_sink", || {
                                    sink(session, view_name.as_str());
                                });
                            }
                        }
                    }
                }
            }
            for (scope, notice_payload, ts) in self.drain_queued_notices() {
                let _ = self.publish_notice_isolated(
                    scope,
                    "quasar_gateway.publish_event_local_notice",
                    notice_payload,
                    ts,
                );
            }
        }
        let mut events = self.published_events.write().unwrap_or_else(|e| e.into_inner());
        if events.len() >= MAX_PUBLISHED_EVENTS {
            events.pop_front();
        }
        events.push_back(event);
    }

    pub fn set_server_hijack_mode(&self, enabled: bool, error: Option<u32>, latency: Option<f64>) {
        *self.server_hijack_state.write().unwrap_or_else(|e| e.into_inner()) =
            QuasarHijackState { enabled, error_code: error, latency_sec: latency };
        self.sync_meta_to_db();
    }

    pub fn is_server_hijack_mode_enabled(&self) -> bool {
        self.server_hijack_state.read().unwrap_or_else(|e| e.into_inner()).enabled
    }
}

pub(crate) const SERVICE_GATEWAY_MGR_NAME_STR: &str = "serviceGatewayMgr";

#[path = "quasar_gateway_helpers.rs"]
mod quasar_gateway_helpers;
pub use quasar_gateway_helpers::*;

#[cfg(test)]
#[path = "quasar_gateway_tests.rs"]
mod quasar_gateway_tests;

#[cfg(test)]
#[path = "quasar_gateway_rpc_tests.rs"]
mod quasar_gateway_rpc_tests;

#[cfg(test)] #[path = "quasar_gateway_extra_tests.rs"]
mod quasar_gateway_extra_tests;

#[cfg(test)]
#[path = "quasar_gateway_edges_tests.rs"]
mod quasar_gateway_edges_tests;

