//! Stateful object binding and moniker handles (`MachoBindObject`).

#[path = "binding_helpers.rs"]
pub mod binding_helpers;

pub(crate) use super::binding_transition_policy::{
    AtomicSceneTransitionRecord, LateCallResolution,
};
pub use super::binding_transition_policy::ReconnectHoldGuard;

use crate::router::context::{BoundObjectEntry, ServerContext};
use crate::router::notify_registry::{
    emit_typed_target_to_char_capped, OnChargeBeingLoadedToModule,
    OnGodmaShipEffect, OnMachoObjectDisconnect, OnMultiEvent, OnNewSkillQueueSaved,
    OnSkillQueuePausedServer, OnSpecialFX, TypedNotification,
};
use crate::router::{NotificationTarget, PendingMachoNotification};
use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock, Weak};

const ERR_BIND_AUTH_DENIED: &str = "BindAuthorizationDenied";
pub(crate) const ERR_BOUND_OWNERSHIP: &str = "BoundObjectOwnershipViolation";

/// Constructs a typed session-displacement [`BridgeRpcError`] backed by
/// [`eve_proto::ClientError::SessionMismatch`].
pub fn session_kicked_error(message: impl Into<String>) -> BridgeRpcError {
    let msg = message.into();
    BridgeRpcError::with_client_error(
        "SessionKicked",
        msg.clone(),
        eve_proto::ClientError::SessionMismatch(msg),
    )
}

/// Constructs a [`BridgeRpcError`] from a typed [`eve_db::SessionRevocation`], attaching
/// [`eve_proto::ClientError::SessionMismatch`] for kick and multi-login displacement variants.
pub fn session_revoked_error(revocation: eve_db::SessionRevocation) -> BridgeRpcError {
    let code = revocation.code().to_string();
    let message = revocation.message();
    if revocation.is_session_mismatch() {
        BridgeRpcError::with_client_error(
            code,
            message.clone(),
            eve_proto::ClientError::SessionMismatch(message),
        )
    } else {
        BridgeRpcError {
            code,
            message,
            client_error: None,
        }
    }
}

/// Typed session control/close event carried across `session_closers` notifications.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionCloseEvent {
    /// Safe logoff returning an authenticated TCP connection to character selection without
    /// sending `GPSTransportClosed`.
    SafeLogoffToCharsel { target_char_id: Option<i64> },
    /// Safe logoff closing the TCP transport (`GPSTransportClosed`).
    SafeLogoffDisconnect { reason: String },
    /// Displaced by a concurrent login on the same account.
    Displaced { reason: String },
    /// Transport close for any other administrative/lifecycle reason.
    TransportClosed { reason_code: String, reason: String },
}

impl SessionCloseEvent {
    pub const CODE_SAFE_LOGOFF_CHARSEL: &'static str = "SafeLogoffCharsel";
    pub const CODE_SAFE_LOGOFF: &'static str = "SafeLogoff";
    pub const CODE_DISPLACED: &'static str = "ACL_DISPLACED";

    /// Decodes a legacy `(reason_code, reason)` tuple at the `close_rx` boundary into a typed event.
    pub fn from_wire_signal(reason_code: String, reason: String) -> Self {
        match reason_code.as_str() {
            Self::CODE_SAFE_LOGOFF_CHARSEL => Self::SafeLogoffToCharsel {
                target_char_id: reason.trim().parse::<i64>().ok(),
            },
            Self::CODE_SAFE_LOGOFF => Self::SafeLogoffDisconnect { reason },
            Self::CODE_DISPLACED => Self::Displaced { reason },
            _ => Self::TransportClosed {
                reason_code,
                reason,
            },
        }
    }

    /// Encodes this typed event onto the `session_closers` channel tuple format.
    pub fn into_wire_signal(self) -> (String, String) {
        match self {
            Self::SafeLogoffToCharsel { target_char_id } => (
                Self::CODE_SAFE_LOGOFF_CHARSEL.to_string(),
                target_char_id.map(|id| id.to_string()).unwrap_or_default(),
            ),
            Self::SafeLogoffDisconnect { reason } => (Self::CODE_SAFE_LOGOFF.to_string(), reason),
            Self::Displaced { reason } => (Self::CODE_DISPLACED.to_string(), reason),
            Self::TransportClosed {
                reason_code,
                reason,
            } => (reason_code, reason),
        }
    }
}

/// Reason why a transport or headless session is ending via [`ServerContext::end_session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionEndReason {
    /// Normal async disconnect teardown at the end of a client connection loop.
    ClientDisconnect,
    /// Deferred async teardown spawned by [`SessionCleanupGuard::drop`] on early return, panic, or abort.
    GuardDrop,
    /// Server-initiated headless disconnect (`disconnect_session` when no live closer exists).
    ServerDisconnect,
}

/// Maximum concurrent bound objects retained per client session (`#882` / `C20`, raised to 512 for V24 GC headroom).
pub const MAX_BOUND_OBJECTS_PER_SESSION: usize = 512;

/// Separate per-`(session_id, service)` quota for notification-pushed sub-object bindings
/// (e.g., incoming `trademgr` trade sessions) so cross-session notifications never evict
/// unrelated bound services (`invbroker`, `dogmaIM`, `station`, etc.).
pub const MAX_NOTIFICATION_SUB_OBJECTS_PER_TARGET_SERVICE: usize = 16;

/// Maximum unattached (`session_id == 0`) bound objects retained across synthetic test sessions.
const MAX_OFFLINE_BOUND_OBJECTS_TOTAL: usize = 256;

const NOTIFICATION_BOUND_IDS_SLOT_KEY: &str = "router_notification_bound_ids";

#[derive(Default)]
struct CtxBoundTracking {
    notif_ids: HashSet<u64>,
    last_used_seq: HashMap<u64, u64>,
}

struct NotificationBoundIdsSlot {
    next_seq: std::sync::atomic::AtomicU64,
    by_ctx: RwLock<
        HashMap<
            u64,
            (
                Weak<RankedRwLock<HashMap<u64, BoundObjectEntry>, RANK_LEAF>>,
                CtxBoundTracking,
            ),
        >,
    >,
}

impl NotificationBoundIdsSlot {
    fn new() -> Self {
        Self {
            next_seq: std::sync::atomic::AtomicU64::new(1),
            by_ctx: RwLock::new(HashMap::new()),
        }
    }

    fn snapshot_tracking_for(&self, ctx_instance_id: u64) -> (HashSet<u64>, HashMap<u64, u64>) {
        let guard = self.by_ctx.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get(&ctx_instance_id)
            .map(|(_, t)| (t.notif_ids.clone(), t.last_used_seq.clone()))
            .unwrap_or_default()
    }

    fn record_usage(
        &self,
        ctx_instance_id: u64,
        owner: Weak<RankedRwLock<HashMap<u64, BoundObjectEntry>, RANK_LEAF>>,
        live_map: Option<&HashMap<u64, BoundObjectEntry>>,
        bound_id: u64,
        is_notification: bool,
    ) {
        let seq = self
            .next_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut guard = self.by_ctx.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, (w, _)| w.strong_count() > 0);
        let (_, tracking) = guard
            .entry(ctx_instance_id)
            .or_insert_with(|| (owner, CtxBoundTracking::default()));
        if let Some(live) = live_map {
            tracking.notif_ids.retain(|id| live.contains_key(id));
            tracking.last_used_seq.retain(|id, _| live.contains_key(id));
        }
        if is_notification {
            tracking.notif_ids.insert(bound_id);
        }
        tracking.last_used_seq.insert(bound_id, seq);
    }

    fn prune_to_live(&self, ctx_instance_id: u64, live_map: &HashMap<u64, BoundObjectEntry>) {
        let mut guard = self.by_ctx.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, (w, _)| w.strong_count() > 0);
        if let Some((_, tracking)) = guard.get_mut(&ctx_instance_id) {
            tracking.notif_ids.retain(|id| live_map.contains_key(id));
            tracking
                .last_used_seq
                .retain(|id, _| live_map.contains_key(id));
            if tracking.notif_ids.is_empty() && tracking.last_used_seq.is_empty() {
                guard.remove(&ctx_instance_id);
            }
        }
    }
}

/// Session-lifetime singleton bound objects returned once by non-moniker RPCs
/// (`skillMgr2.GetMySkillHandler`, `fleetObjectHandler.CreateFleet`) that clients
/// cannot transparently rebind via `MachoBindObject` after eviction (`#1707`, `#1708`).
fn is_protected_singleton_service(service: &str) -> bool {
    matches!(service, "skillMgr2" | "fleetObjectHandler")
}

/// Evicts excess bound objects for `incoming.session_id` before inserting `incoming`, ordering
/// candidates by `(is_protected_singleton, has_newer_duplicate_false, last_used_seq, bound_id)`
/// so superseded duplicate bindings evict first, active LRU bindings stay warm, and
/// non-rebindable singletons (`skillMgr2`, `fleetObjectHandler`) evict strictly last.
fn evict_excess_bound_objects_for_insert(
    map: &mut HashMap<u64, BoundObjectEntry>,
    notif_ids: &HashSet<u64>,
    last_used: &HashMap<u64, u64>,
    incoming: &BoundObjectEntry,
    cap: usize,
) {
    let ranked = {
        let candidates: Vec<(u64, &str, i64, bool)> = map
            .values()
            .filter(|e| e.session_id == incoming.session_id && !notif_ids.contains(&e.bound_id))
            .map(|e| {
                (
                    e.bound_id,
                    e.service.as_str(),
                    e.object_id,
                    e.is_simulated_stub,
                )
            })
            .collect();
        if candidates.len() < cap {
            return;
        }
        let excess = candidates.len() - cap + 1;

        let mut newest_by_target: HashMap<(&str, i64, bool), u64> =
            HashMap::with_capacity(candidates.len() + 1);
        newest_by_target.insert(
            (
                incoming.service.as_str(),
                incoming.object_id,
                incoming.is_simulated_stub,
            ),
            incoming.bound_id,
        );
        for &(bid, svc, oid, is_stub) in &candidates {
            newest_by_target
                .entry((svc, oid, is_stub))
                .and_modify(|max_bid| *max_bid = (*max_bid).max(bid))
                .or_insert(bid);
        }

        let mut ranked: Vec<((bool, bool, u64, u64), u64)> = candidates
            .into_iter()
            .map(|(bid, svc, oid, is_stub)| {
                let is_protected = is_protected_singleton_service(svc);
                let has_newer_duplicate = newest_by_target
                    .get(&(svc, oid, is_stub))
                    .is_some_and(|&max_bid| max_bid > bid);
                let has_newer_duplicate_false = !has_newer_duplicate;
                let seq = last_used.get(&bid).copied().unwrap_or(0);
                ((is_protected, has_newer_duplicate_false, seq, bid), bid)
            })
            .collect();
        ranked.sort_unstable_by_key(|(key, _)| *key);
        ranked.truncate(excess);
        ranked
    };

    for (_, old_bid) in ranked {
        map.remove(&old_bid);
    }
}

/// RAII guard for TCP client connection tasks (`machoNet` and Python Client Bridge).
///
/// On drop (when not disarmed by explicit async cleanup), aborts the reader task, detaches
/// in-memory transport handles (`session_closers`, `bound_objects`, rate bucket, Quasar gateway
/// subscriber, scene epoch) without touching any DB/SQLite locks, and spawns an async task to run
/// the unified [`ServerContext::end_session`] online-lock release and character logoff teardown off
/// the unwinding thread.
pub struct SessionCleanupGuard {
    ctx: Arc<ServerContext>,
    session_id: u64,
    reader_abort: Option<tokio::task::AbortHandle>,
    runtime_handle: Option<tokio::runtime::Handle>,
    armed: bool,
    completion_tx: Option<tokio::sync::oneshot::Sender<()>>,
}

impl SessionCleanupGuard {
    pub fn new(ctx: Arc<ServerContext>, session_id: u64) -> Self {
        Self {
            ctx,
            session_id,
            reader_abort: None,
            runtime_handle: tokio::runtime::Handle::try_current().ok(),
            armed: true,
            completion_tx: None,
        }
    }

    pub fn set_reader_abort(&mut self, abort_handle: tokio::task::AbortHandle) {
        self.reader_abort = Some(abort_handle);
    }

    /// Disarms the guard after explicit async teardown (`cleanup_disconnected_client_session`)
    /// has completed so `Drop` does not spawn redundant cleanup work.
    pub fn disarm(&mut self) {
        self.armed = false;
        if let Some(tx) = self.completion_tx.take() {
            let _ = tx.send(());
        }
    }

    /// Returns a oneshot receiver signaled when the guard's deferred async cleanup finishes
    /// (or immediately when disarmed / dropped without a Tokio runtime).
    #[cfg(test)]
    pub(crate) fn subscribe_async_cleanup_done(
        &mut self,
    ) -> tokio::sync::oneshot::Receiver<()> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.completion_tx = Some(tx);
        rx
    }
}

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        if let Some(ref handle) = self.reader_abort {
            handle.abort();
        }
        if !self.armed {
            if let Some(tx) = self.completion_tx.take() {
                let _ = tx.send(());
            }
            return;
        }
        // Detach purely in-memory handles synchronously (zero DB/SQLite I/O) so aborted tasks
        // release closers, bindings, gateway streams, and scene epochs immediately.
        self.ctx.detach_session_handles_in_memory(self.session_id, None);

        let ctx = Arc::clone(&self.ctx);
        let session_id = self.session_id;
        let completion_tx = self.completion_tx.take();
        let rt = self
            .runtime_handle
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok());
        if let Some(handle) = rt {
            handle.spawn(async move {
                let _ = tokio::task::spawn_blocking(move || {
                    ctx.end_session(session_id, SessionEndReason::GuardDrop, None);
                })
                .await;
                if let Some(tx) = completion_tx {
                    let _ = tx.send(());
                }
            });
        } else {
            tracing::warn!(
                session_id,
                panicking = std::thread::panicking(),
                "SessionCleanupGuard dropped without an active Tokio runtime; skipped async DB teardown"
            );
            if let Some(tx) = completion_tx {
                let _ = tx.send(());
            }
        }
    }
}

impl ServerContext {
    /// Registers a disconnect notification channel for an active TCP client session (`session_id`).
    pub fn register_session_closer(
        &self,
        session_id: u64,
        tx: tokio::sync::mpsc::UnboundedSender<(String, String)>,
    ) {
        self.session_closers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(session_id, tx);
    }

    /// Removes the disconnect notification channel for `session_id`.
    pub fn unregister_session_closer(&self, session_id: u64) {
        self.session_closers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id);
    }

    /// Detaches all purely in-memory transport/session handles for `session_id` without acquiring
    /// database snapshot or SQLite write locks.
    fn detach_session_handles_in_memory(&self, session_id: u64, scoped_user_id: Option<u64>) {
        self.unregister_session_closer(session_id);
        if let Some(uid) = scoped_user_id {
            let notif_slot = self.notification_bound_ids_slot();
            {
                let mut map = self
                    .bound_objects
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                map.retain(|_, v| {
                    !(v.session_id == session_id && (v.user_id == 0 || v.user_id == uid))
                });
                self.prune_notification_bound_ids_locked(&notif_slot, &map);
            }
            self.purge_transition_grace_for_session(session_id);
            self::binding_helpers::prune_simulated_ship_stubs_for_session(
                self,
                session_id,
            );
        } else {
            self.release_session_bindings(session_id);
        }
        self.release_session_rate_bucket(session_id);
        self.quasar_gateway.unsubscribe_session(session_id);
        self.clear_session_scene_epoch(session_id);
    }

    /// Single unified teardown for ending a session (`ClientDisconnect`, `GuardDrop`, or headless
    /// `ServerDisconnect`): detaches in-memory handles, consumes any pending displaced-logoff
    /// obligation, releases the account online lock if still held by `session_id`, and runs
    /// `logoff_character_sync` under one consistent ownership & displacement rule.
    pub fn end_session(
        &self,
        session_id: u64,
        reason: SessionEndReason,
        mut session: Option<&mut SessionState>,
    ) {
        // Detach in-memory handles (including `session_closers`) BEFORE consuming
        // `pending_displaced_logoffs`: any concurrent `disconnect_displaced_session` that won
        // `session_closers.remove` already published its pending obligation beforehand, while any
        // caller arriving afterwards sees `!sent_to_live` and runs headless `end_session` itself.
        let scoped_uid = session.as_ref().and_then(|s| s.user_id);
        self.detach_session_handles_in_memory(session_id, scoped_uid);
        let pending_displaced = self.take_pending_displaced_logoff(session_id);

        let (uid_opt, session_char_opt) = match session.as_ref() {
            Some(s) => (s.user_id, s.character_id),
            None => match self.db.find_online_session_by_id(session_id) {
                Some(os) => (Some(os.user_id), os.character_id),
                None => (None, None),
            },
        };
        tracing::debug!(
            session_id,
            ?reason,
            user_id = ?uid_opt,
            character_id = ?session_char_opt,
            has_pending_displaced = pending_displaced.is_some(),
            "Ending session via unified teardown"
        );

        if let Some(uid) = uid_opt {
            let released = self.db.release_online_lock(uid, session_id);
            // `release_online_lock` leaves `displaced_sessions[session_id]` intact when
            // `released == false`, so checking typed revocation post-release cleanly distinguishes
            // multi-login displacement from an administrative kick.
            let is_displaced_revocation = !released
                && pending_displaced.is_none()
                && self
                    .db
                    .check_session_revoked_reason(uid, session_id, self.now_unix())
                    .is_some_and(|rev| rev.is_displaced());
            if !is_displaced_revocation {
                let effective_cid = session_char_opt.or_else(|| {
                    pending_displaced.and_then(|(pending_uid, pending_cid)| {
                        (pending_uid == uid).then_some(pending_cid)
                    })
                });
                if let Some(cid) = effective_cid {
                    let char_owned_elsewhere = self.is_character_online(cid, uid);
                    let needs_logoff = (released
                        || !crate::router::dispatch::has_active_disconnected_ship(&self.db, cid))
                        && !char_owned_elsewhere;
                    if needs_logoff {
                        let pass_session = if released { session.take() } else { None };
                        self.logoff_character_sync(cid, pass_session);
                    } else if !char_owned_elsewhere {
                        self.clear_notifications_for_char(cid);
                    }
                }
            }
        } else if let Some((uid, cid)) = pending_displaced {
            let effective_uid = self
                .db
                .with_snapshot(|snap| snap.characters.get(&cid).map(|c| c.user_id))
                .unwrap_or(uid);
            let char_owned_elsewhere = self.is_character_online(cid, effective_uid);
            if !crate::router::dispatch::has_active_disconnected_ship(&self.db, cid)
                && !char_owned_elsewhere
            {
                self.logoff_character_sync(cid, None);
            }
        }
        self.db.prune_displaced_sessions(self.now_unix());
    }

    /// Signals a typed [`SessionCloseEvent`] to an open TCP session (`session_id`), falling back
    /// to unified headless teardown ([`Self::end_session`]) when no live closer is active.
    pub fn disconnect_session_with_event(
        &self,
        session_id: u64,
        event: SessionCloseEvent,
    ) -> bool {
        self.release_session_bindings(session_id);
        self.quasar_gateway.unsubscribe_session(session_id);
        let tx = self
            .session_closers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&session_id);
        let sent_to_live = tx
            .map(|sender| sender.send(event.into_wire_signal()).is_ok())
            .unwrap_or(false);
        if !sent_to_live {
            self.end_session(session_id, SessionEndReason::ServerDisconnect, None);
        }
        sent_to_live
    }

    /// Actively signals an open TCP session (`session_id`) to send `GPSTransportClosed` and close its socket,
    /// releasing bound objects and unsubscribing any Quasar gateway notice stream/receiver.
    /// When no live TCP closer is registered (or sending fails), invokes [`Self::end_session`]
    /// to release any active online lock and run `logoff_character_sync` under the unified rule.
    pub fn disconnect_session(&self, session_id: u64, reason_code: &str, reason: &str) -> bool {
        let event = SessionCloseEvent::from_wire_signal(reason_code.to_string(), reason.to_string());
        self.disconnect_session_with_event(session_id, event)
    }

    /// Signals closure and releases bound objects for a displaced online session, deferring
    /// `logoff_character_sync` to that session's disconnect cleanup when a live closer is active
    /// so in-flight RPC handoffs finish before logoff state is recorded.
    pub fn disconnect_displaced_session(
        &self,
        current_session_id: u64,
        displaced: &eve_db::OnlineSessionRecord,
    ) {
        if displaced.session_id == current_session_id {
            return;
        }
        // Publish the deferred logoff obligation before signaling `close_tx` so a fast-unwinding
        // displaced task entering `SessionCleanupGuard::drop` concurrently always observes it;
        // when no live closer exists, `disconnect_session_with_event` runs `end_session` and
        // consumes the recorded obligation immediately.
        if let Some(disp_cid) = displaced.character_id {
            self.record_pending_displaced_logoff(
                displaced.session_id,
                displaced.user_id,
                disp_cid,
            );
        }
        let _ = self.disconnect_session_with_event(
            displaced.session_id,
            SessionCloseEvent::Displaced {
                reason: "Displaced by concurrent login on same account".to_string(),
            },
        );
    }

    /// Releases all bound objects associated with `session_id` (called on disconnect or re-login).
    pub fn release_session_bindings(&self, session_id: u64) {
        let notif_slot = self.notification_bound_ids_slot();
        {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            map.retain(|_, v| v.session_id != session_id);
            self.prune_notification_bound_ids_locked(&notif_slot, &map);
        }
        self.purge_transition_grace_for_session(session_id);
        self::binding_helpers::prune_simulated_ship_stubs_for_session(self, session_id);
    }

    /// Releases all bound objects and Quasar notice subscriptions associated with `user_id`
    /// (called on ban, suspension, kick, or session displacement).
    pub fn release_user_bindings(&self, user_id: u64) {
        let notif_slot = self.notification_bound_ids_slot();
        {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            map.retain(|_, v| v.user_id != user_id);
            self.prune_notification_bound_ids_locked(&notif_slot, &map);
        }
        self.purge_transition_grace_for_user(user_id);
        self.quasar_gateway.unsubscribe_user(user_id);
        self::binding_helpers::prune_simulated_ship_stubs_for_user(self, user_id);
    }

    /// Unified character logoff/disconnect teardown shared across socket disconnects,
    /// `/kick`, `/ban`, `/suspend`, scheduled daily downtime, `authentication.Logout`,
    /// `userSvc.UserLogOffCharacter`, and task panic/abort cleanup (`#851` / `B13`, `#881` / `C19`).
    pub fn logoff_character_sync(
        &self,
        char_id: i64,
        mut session_opt: Option<&mut SessionState>,
    ) {
        self::binding_helpers::release_all_structure_control_for_character(
            self,
            session_opt.as_deref_mut(),
            char_id,
        );
        if let Some(s) = session_opt.as_ref() {
            if let Some(struct_id) = s.structure_id {
                self.db.with_mut_snapshot(|snap| {
                    if let Some(ch) = snap.characters.get_mut(&char_id) {
                        ch.structure_id = Some(struct_id);
                        ch.station_id = None;
                        if let Some(sys) = s.solar_system_id {
                            ch.solar_system_id = sys;
                        }
                    }
                });
            }
        }
        super::teardown_registry::run_disconnect_teardown_sync(
            self,
            char_id,
            session_opt.as_deref(),
        );
    }

    /// Unified disconnect cleanup shared by both native `machoNet` TCP (`handle_macho_client`)
    /// and Python Client Bridge TCP (`handle_bridge_client`) listeners.
    ///
    /// Delegates to [`Self::end_session`] with [`SessionEndReason::ClientDisconnect`].
    pub async fn cleanup_disconnected_client_session(&self, session: &mut SessionState) {
        self.end_session(
            session.session_id,
            SessionEndReason::ClientDisconnect,
            Some(session),
        );
    }

    /// Binds a stateful remote object scoped to `(session_id, user_id, character_id)`.
    pub fn bind_object(
        &self,
        session: &SessionState,
        service: &str,
        object_id: i64,
    ) -> Result<u64, BridgeRpcError> {
        let user_id = Self::require_auth(session)?;
        let char_id = match session.character_id {
            Some(cid) => cid,
            None if service == "populationCap" => {
                // `populationCap` is bound on the character-selection screen (`TryEnterGame`)
                // before `SelectCharacterID` sets `session.character_id`; the bound character ID
                // must belong to the authenticated account.
                let owned = self
                    .db
                    .get_characters_for_user(user_id)
                    .iter()
                    .any(|c| c.character_id == object_id);
                if !owned {
                    return Err(BridgeRpcError {
                        code: ERR_BIND_AUTH_DENIED.into(),
                        message: format!(
                            "Service '{service}' cannot be bound to character {object_id} not owned by user {user_id}"
                        ),
                        client_error: None,
                    });
                }
                object_id
            }
            None => {
                return Err(BridgeRpcError {
                    code: "CharacterNotSelected".into(),
                    message: "Cannot bind object before selecting a character".into(),
                    client_error: None,
                });
            }
        };

        let authorized =
            crate::router::binding_auth::authorize_service_binding(self, session, char_id, service, object_id);

        if !authorized {
            return Err(BridgeRpcError {
                code: ERR_BIND_AUTH_DENIED.into(),
                message: format!(
                    "Service '{service}' cannot be bound to object_id {object_id} for current session state"
                ),
                client_error: None,
            });
        }

        let bound_id = self.allocate_bound_id();
        self.insert_bound_entry(session, bound_id, user_id, char_id, service, object_id);
        Ok(bound_id)
    }

    /// Binds a sub-object handed out by an already-bound service method (e.g. the inventory
    /// returned by `invbroker.GetInventoryFromId`). The caller must have verified that the
    /// session may access `object_id`; only character selection is checked here.
    pub fn bind_verified_sub_object(
        &self,
        session: &SessionState,
        service: &str,
        object_id: i64,
    ) -> Result<u64, BridgeRpcError> {
        let (user_id, char_id) = Self::require_character(session)?;
        let bound_id = self.allocate_bound_id();
        self.insert_bound_entry(session, bound_id, user_id, char_id, service, object_id);
        Ok(bound_id)
    }

    /// Binds a read-only synthetic `invbroker` simulated fitting stub (`GH #1631`).
    /// Only `inventory_bound` calls this when binding an active simulated stub so real
    /// ships in the same numeric range never inherit `is_simulated_stub = true`.
    pub(crate) fn bind_verified_simulated_stub(
        &self,
        session: &SessionState,
        stub_id: i64,
    ) -> Result<u64, BridgeRpcError> {
        let (user_id, char_id) = Self::require_character(session)?;
        let bound_id = self.allocate_bound_id();
        let mut entry = self.make_bound_object_entry(
            session.session_id,
            bound_id,
            user_id,
            char_id,
            "invbroker",
            stub_id,
        );
        entry.is_simulated_stub = true;
        self.insert_bound_entry_record(entry);
        Ok(bound_id)
    }

    pub(super) fn retain_bound_objects(
        &self,
        pred: impl FnMut(&u64, &mut BoundObjectEntry) -> bool,
    ) {
        let notif_slot = self.notification_bound_ids_slot();
        let mut map = self
            .bound_objects
            .write()
            .unwrap_or_else(|e| e.into_inner());
        map.retain(pred);
        self.prune_notification_bound_ids_locked(&notif_slot, &map);
    }

    pub(super) fn make_bound_object_entry_at(
        session_id: u64,
        bound_id: u64,
        user_id: u64,
        char_id: i64,
        service: &str,
        object_id: i64,
        now_unix: u64,
    ) -> BoundObjectEntry {
        let oid_str = format!("N={}:{bound_id}", eve_machonet::MACHO_PROXY_NODE_ID);
        let ref_id = (now_unix as i64 + 11_644_473_600).saturating_mul(10_000_000);
        BoundObjectEntry {
            bound_id,
            session_id,
            user_id,
            character_id: char_id,
            service: service.to_string(),
            object_id,
            oid_str,
            ref_id,
            is_simulated_stub: false,
        }
    }

    pub(super) fn make_bound_object_entry(
        &self,
        session_id: u64,
        bound_id: u64,
        user_id: u64,
        char_id: i64,
        service: &str,
        object_id: i64,
    ) -> BoundObjectEntry {
        Self::make_bound_object_entry_at(
            session_id,
            bound_id,
            user_id,
            char_id,
            service,
            object_id,
            self.now_unix(),
        )
    }

    fn notification_bound_ids_slot(&self) -> Arc<NotificationBoundIdsSlot> {
        self.db.get_or_init_transient_runtime_slot(
            NOTIFICATION_BOUND_IDS_SLOT_KEY,
            NotificationBoundIdsSlot::new,
        )
    }

    #[cfg(test)]
    pub(super) fn notification_bound_ids_snapshot(&self) -> HashSet<u64> {
        self.db
            .get_transient_runtime_slot::<NotificationBoundIdsSlot>(
                NOTIFICATION_BOUND_IDS_SLOT_KEY,
            )
            .flatten()
            .map(|slot| slot.snapshot_tracking_for(self.instance_id).0)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn debug_notification_bound_ids_slot_weak(
        &self,
    ) -> Option<Weak<dyn std::any::Any + Send + Sync>> {
        self.db
            .get_transient_runtime_slot::<NotificationBoundIdsSlot>(
                NOTIFICATION_BOUND_IDS_SLOT_KEY,
            )
            .flatten()
            .map(|slot| {
                let any_arc: Arc<dyn std::any::Any + Send + Sync> = slot;
                Arc::downgrade(&any_arc)
            })
    }

    fn record_notification_bound_id_locked(
        &self,
        slot: &NotificationBoundIdsSlot,
        live_map: &HashMap<u64, BoundObjectEntry>,
        bound_id: u64,
    ) {
        slot.record_usage(
            self.instance_id,
            Arc::downgrade(&self.bound_objects),
            Some(live_map),
            bound_id,
            true,
        );
    }

    fn prune_notification_bound_ids_locked(
        &self,
        slot: &NotificationBoundIdsSlot,
        live_map: &HashMap<u64, BoundObjectEntry>,
    ) {
        slot.prune_to_live(self.instance_id, live_map);
    }

    fn touch_bound_object_lru(&self, bound_id: u64) {
        // Acquired strictly outside any `bound_objects` lock so `RANK_LEAF` lock order stays clean.
        let notif_slot = self.notification_bound_ids_slot();
        notif_slot.record_usage(
            self.instance_id,
            Arc::downgrade(&self.bound_objects),
            None,
            bound_id,
            false,
        );
    }

    fn insert_bound_entry_record(&self, entry: BoundObjectEntry) {
        // Fetch transient slot before acquiring `bound_objects.write()` (`RANK_LEAF` discipline).
        let notif_slot = self.notification_bound_ids_slot();
        let mut map = self
            .bound_objects
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let (notif_ids, last_used) = notif_slot.snapshot_tracking_for(self.instance_id);
        let cap = if entry.session_id != 0 {
            MAX_BOUND_OBJECTS_PER_SESSION
        } else {
            MAX_OFFLINE_BOUND_OBJECTS_TOTAL
        };
        evict_excess_bound_objects_for_insert(&mut map, &notif_ids, &last_used, &entry, cap);
        let inserted_bid = entry.bound_id;
        map.insert(inserted_bid, entry);
        notif_slot.record_usage(
            self.instance_id,
            Arc::downgrade(&self.bound_objects),
            Some(&map),
            inserted_bid,
            false,
        );
    }

    fn insert_bound_entry(
        &self,
        session: &SessionState,
        bound_id: u64,
        user_id: u64,
        char_id: i64,
        service: &str,
        object_id: i64,
    ) {
        let entry = self.make_bound_object_entry(
            session.session_id,
            bound_id,
            user_id,
            char_id,
            service,
            object_id,
        );
        self.insert_bound_entry_record(entry);
    }

    /// Binds a notification-pushed sub-object for `char_id` on their active online session
    /// (or explicit `fallback_session` in headless unit tests), returning `(bound_id, wire_rep)`.
    /// Enforces a dedicated per-`(session_id, service)` quota and never evicts unrelated bound
    /// services on the recipient's session (`RV-1188-P1-01`).
    pub fn bind_sub_object_for_notification(
        &self,
        char_id: i64,
        fallback_session: Option<&SessionState>,
        service: &str,
        object_id: i64,
    ) -> Result<(u64, PyRep), BridgeRpcError> {
        let fallback_pair = fallback_session
            .filter(|s| s.character_id == Some(char_id))
            .and_then(|s| s.user_id.map(|uid| (s.session_id, uid)));
        let online_pair = fallback_pair.or_else(|| {
            self.db.online_sessions_snapshot().into_iter().find_map(|(uid, sid)| {
                self.db
                    .get_online_session(uid)
                    .filter(|rec| rec.character_id == Some(char_id))
                    .map(|_| (sid, uid))
            })
        });
        let (session_id, user_id) = match online_pair {
            Some(pair) => pair,
            None => {
                if self.db.get_character(char_id).is_err() {
                    return Err(BridgeRpcError {
                        code: "CharacterNotFound".into(),
                        message: format!("character {char_id} not found for bound notification"),
                        client_error: None,
                    });
                }
                return Err(BridgeRpcError {
                    code: "CharacterOffline".into(),
                    message: format!("character {char_id} is offline for bound notification"),
                    client_error: None,
                });
            }
        };
        let bound_id = self.allocate_bound_id();
        let entry = self.make_bound_object_entry(
            session_id,
            bound_id,
            user_id,
            char_id,
            service,
            object_id,
        );
        let wire_rep = PyRep::SubStruct(Box::new(PyRep::SubStream(Box::new(PyRep::Tuple(vec![
            PyRep::ascii_bytes(entry.oid_str.clone()),
            PyRep::Integer(entry.ref_id),
        ])))));
        let notif_slot = self.notification_bound_ids_slot();
        {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if session_id != 0 {
                let svc_count = map
                    .values()
                    .filter(|e| e.session_id == session_id && e.service == service)
                    .count();
                if svc_count >= MAX_NOTIFICATION_SUB_OBJECTS_PER_TARGET_SERVICE {
                    return Err(BridgeRpcError {
                        code: "TooManyBoundSubObjects".into(),
                        message: format!(
                            "Recipient session already holds the maximum {MAX_NOTIFICATION_SUB_OBJECTS_PER_TARGET_SERVICE} notification sub-objects for '{service}'"
                        ),
                        client_error: None,
                    });
                }
            } else {
                let char_svc_count = map
                    .values()
                    .filter(|e| {
                        e.session_id == 0 && e.character_id == char_id && e.service == service
                    })
                    .count();
                let offline_total = map.values().filter(|e| e.session_id == 0).count();
                if char_svc_count >= MAX_NOTIFICATION_SUB_OBJECTS_PER_TARGET_SERVICE
                    || offline_total >= MAX_OFFLINE_BOUND_OBJECTS_TOTAL
                {
                    return Err(BridgeRpcError {
                        code: "TooManyBoundSubObjects".into(),
                        message: format!(
                            "Synthetic offline notification sub-object limit reached for '{service}'"
                        ),
                        client_error: None,
                    });
                }
            }
            map.insert(entry.bound_id, entry);
            self.record_notification_bound_id_locked(&notif_slot, &map, bound_id);
        }
        Ok((bound_id, wire_rep))
    }

    /// Parses a bound object ID from either an `"N=<nodeID>:<boundID>"` string or an integer `bound_id`.
    fn parse_bound_id_rep(rep: &PyRep) -> Option<u64> {
        match rep {
            PyRep::Integer(v) if *v > 0 => Some(*v as u64),
            _ => {
                let s = rep.as_str()?;
                let (_, right) = s.trim().rsplit_once(':')?;
                right.parse::<u64>().ok()
            }
        }
    }

    fn collect_bound_ids_from_pyrep(rep: &PyRep, out: &mut Vec<u64>) {
        if let Some(bid) = Self::parse_bound_id_rep(rep) {
            out.push(bid);
            return;
        }
        match rep {
            PyRep::Tuple(items)
                if items.len() == 2
                    && items[0].as_str().is_some_and(|s| s.contains(':'))
                    && Self::parse_bound_id_rep(&items[0]).is_some()
                    && matches!(items[1], PyRep::Integer(_)) =>
            {
                // V24 GPCS `(oid_str, refID)` pairs carry a BlueOS FILETIME `refID` in `items[1]`,
                // not a second bound object ID.
                if let Some(bid) = Self::parse_bound_id_rep(&items[0]) {
                    out.push(bid);
                }
            }
            PyRep::List(items) | PyRep::Tuple(items) => {
                for item in items {
                    Self::collect_bound_ids_from_pyrep(item, out);
                }
            }
            PyRep::Dict(entries) => {
                for (k, v) in entries {
                    if k.as_str() == Some("machoVersion") {
                        continue;
                    }
                    if let Some(bid) = Self::parse_bound_id_rep(k) {
                        out.push(bid);
                    } else {
                        Self::collect_bound_ids_from_pyrep(k, out);
                        Self::collect_bound_ids_from_pyrep(v, out);
                    }
                }
            }
            PyRep::SubStream(inner) | PyRep::SubStruct(inner) => {
                Self::collect_bound_ids_from_pyrep(inner, out);
            }
            _ => {}
        }
    }

    /// Releases bound objects owned by `session_id` referenced in `rep` (`OID-` or `ClientHasReleasedTheseObjects`, `#882` / `C20`).
    pub fn release_bound_objects_from_pyrep(&self, session_id: u64, rep: &PyRep) -> usize {
        let mut target_bids = Vec::new();
        Self::collect_bound_ids_from_pyrep(rep, &mut target_bids);
        if target_bids.is_empty() {
            return 0;
        }
        let notif_slot = self.notification_bound_ids_slot();
        let (removed, released_sim_stubs) = {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let mut count = 0;
            let mut candidate_sim_stubs = Vec::new();
            for &bid in &target_bids {
                if map.get(&bid).is_some_and(|e| e.session_id == session_id) {
                    if let Some(entry) = map.remove(&bid) {
                        if entry.service == "invbroker" && entry.is_simulated_stub {
                            candidate_sim_stubs.push((entry.session_id, entry.object_id));
                        }
                        count += 1;
                    }
                }
            }
            if count > 0 {
                self.prune_notification_bound_ids_locked(&notif_slot, &map);
            }
            let orphaned_sim_stubs: Vec<(u64, i64)> = candidate_sim_stubs
                .into_iter()
                .filter(|&(sid, oid)| {
                    !map.values().any(|e| {
                        e.session_id == sid
                            && e.service == "invbroker"
                            && e.object_id == oid
                            && e.is_simulated_stub
                    })
                })
                .collect();
            (count, orphaned_sim_stubs)
        };
        self.purge_transition_grace_with(
            |bid, e| e.session_id == session_id && target_bids.contains(bid),
            |_, _| false,
        );
        if !released_sim_stubs.is_empty() {
            self::binding_helpers::prune_simulated_ship_stubs_for_entries(
                self,
                &released_sim_stubs,
            );
        }
        removed
    }

    /// Processes client-initiated bound object releases from `pkt.named_payload["OID-"]` and
    /// `ClientHasReleasedTheseObjects` notification/broadcast packets (`#882` / `C20`).
    /// Returns `(released_count, is_dedicated_release_notification)`.
    pub fn process_client_bound_object_releases(
        &self,
        session_id: u64,
        pkt: &eve_machonet::MachoPacket,
    ) -> (usize, bool) {
        let mut released = 0;
        if let Some(oid_minus) = pkt.named_payload.get("OID-") {
            released += self.release_bound_objects_from_pyrep(session_id, oid_minus);
        }
        if pkt.packet_type != eve_machonet::MachoPacketType::Notification {
            return (released, false);
        }
        let is_release_broadcast = matches!(
            &pkt.destination,
            eve_machonet::MachoAddress::Broadcast { broadcast_id, .. }
                if broadcast_id == "ClientHasReleasedTheseObjects"
        );
        if is_release_broadcast {
            released += self.release_bound_objects_from_pyrep(session_id, &pkt.payload);
            return (released, true);
        }
        if let Some(release_args) = Self::extract_release_notification_args(&pkt.payload) {
            for rep in release_args {
                released += self.release_bound_objects_from_pyrep(session_id, rep);
            }
            return (released, true);
        }
        (released, false)
    }

    fn extract_release_notification_args(payload: &PyRep) -> Option<Vec<&PyRep>> {
        let mut cur = payload;
        // V24 GPCS notifications wrap `(target, method, args, kwargs)` in up to 5 envelope layers
        // before `SubStream` (`Tuple -> (0, (0, (1, SubStream(...))))`).
        for _ in 0..8 {
            match cur {
                PyRep::SubStream(inner) | PyRep::SubStruct(inner) => {
                    cur = inner.as_ref();
                }
                PyRep::Tuple(items) if items.len() == 1 => {
                    cur = &items[0];
                }
                PyRep::Tuple(items)
                    if items.len() == 2
                        && matches!(items[0], PyRep::Integer(_))
                        && matches!(items[1], PyRep::SubStream(_) | PyRep::SubStruct(_) | PyRep::Tuple(_)) =>
                {
                    cur = &items[1];
                }
                _ => break,
            }
        }
        let PyRep::Tuple(items) = cur else {
            return None;
        };
        if items.first().and_then(|v| v.as_str()) == Some("ClientHasReleasedTheseObjects") {
            let end = if items.len() > 2 && matches!(items.last(), Some(PyRep::Dict(_))) {
                items.len() - 1
            } else {
                items.len()
            };
            return Some(items[1..end].iter().collect());
        }
        if items.len() >= 2 && items[1].as_str() == Some("ClientHasReleasedTheseObjects") {
            let end = if items.len() > 3 && matches!(items.last(), Some(PyRep::Dict(_))) {
                items.len() - 1
            } else {
                items.len()
            };
            let mut out = Vec::with_capacity(1 + end.saturating_sub(2));
            out.push(&items[0]);
            out.extend(items[2..end].iter());
            return Some(out);
        }
        None
    }

    /// Wire form (`SubStruct(SubStream((b"N={nodeID}:{boundID}", refID)))`) of a bound-object
    /// reference for Macho notifications delivered over `:26000`.
    pub fn bound_object_wire_rep(&self, bound_id: u64) -> PyRep {
        let (oid_str, ref_id) = self
            .bound_objects
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&bound_id)
            .map(|b| (b.oid_str.clone(), b.ref_id))
            .unwrap_or_else(|| {
                (
                    format!("N={}:{bound_id}", eve_machonet::MACHO_PROXY_NODE_ID),
                    (self.now_unix() as i64 + 11_644_473_600).saturating_mul(10_000_000),
                )
            });
        PyRep::SubStruct(Box::new(PyRep::SubStream(Box::new(PyRep::Tuple(vec![
            PyRep::ascii_bytes(oid_str),
            PyRep::Integer(ref_id),
        ])))))
    }

    /// Canonical wire form of a bound-object reference (`SubStruct(SubStream((b"N={nodeID}:{boundID}", refID)))`),
    /// which `ObjectCall.GetObjectID` (`carbon/common/script/net/ObjectCallGPCS.pyj`) / `ParseObjectID`
    /// turn into a remote object.
    pub fn bound_object_rep(&self, bound_id: u64, _caller_trace: Option<&str>) -> PyRep {
        self.bound_object_wire_rep(bound_id)
    }

    /// Verifies that `bound_id` exists and belongs to the caller's `(session_id, user_id, character_id)`.
    pub fn verify_bound_object(
        &self,
        session: &SessionState,
        bound_id: u64,
    ) -> Result<BoundObjectEntry, BridgeRpcError> {
        let entry = self
            .bound_objects
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&bound_id)
            .cloned()
            .ok_or_else(|| BridgeRpcError {
                code: "InvalidBoundObject".into(),
                message: format!("Bound object {bound_id} does not exist"),
                client_error: None,
            })?;

        let char_matches = Some(entry.character_id) == session.character_id
            || (entry.service == "populationCap" && session.character_id.is_none());
        if entry.session_id != session.session_id
            || Some(entry.user_id) != session.user_id
            || !char_matches
        {
            return Err(BridgeRpcError {
                code: ERR_BOUND_OWNERSHIP.into(),
                message: format!("Bound object {bound_id} is not owned by this session"),
                client_error: None,
            });
        }

        let context_valid =
            crate::router::binding_auth::verify_service_binding_context(self, session, &entry);
        if !context_valid {
            return Err(BridgeRpcError {
                code: ERR_BOUND_OWNERSHIP.into(),
                message: format!(
                    "Bound object {bound_id} ({}) for object_id {} is no longer valid in current session context",
                    entry.service, entry.object_id
                ),
                client_error: None,
            });
        }
        // `bound_objects.read()` was already dropped above, so bumping LRU preserves `RANK_LEAF` order.
        self.touch_bound_object_lru(bound_id);
        Ok(entry)
    }

    pub(super) fn emit_macho_object_disconnect(&self, entry: &BoundObjectEntry) {
        if entry.character_id <= 0 {
            return;
        }
        let macho_client_id =
            1_000_000_000_000_u64.saturating_add(entry.session_id) as i64;
        self.emit_typed(
            NotificationTarget::Character(entry.character_id),
            OnMachoObjectDisconnect {
                object_id: PyRep::ascii_bytes(entry.oid_str.clone()),
                client_id: macho_client_id,
                ref_id: entry.ref_id,
            },
        );
    }

    /// Clears transition-related ballpark/brain state and removes invalidated bound objects for
    /// `char_id` from `bound_objects` without yet recording grace or emitting notifications.
    pub(crate) fn collect_invalidated_bound_objects_for_session_transition(
        &self,
        char_id: i64,
        system_id: u32,
        active_dock_id: Option<i64>,
        reason: &str,
    ) -> Vec<BoundObjectEntry> {
        if !matches!(reason, "set_account_key")
            && !reason.starts_with("board")
            && !reason.starts_with("eject")
        {
            self.clear_space_ballpark_bootstrapped(char_id);
        }
        if matches!(reason, "login" | "logout") {
            self.clear_brain_primed_for_char(char_id);
        }
        if crate::router::binding_transition_policy::is_non_invalidating_transition_reason(reason) {
            return Vec::new();
        }
        let removed = {
            let candidates: Vec<(u64, BoundObjectEntry)> = self
                .bound_objects
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .filter(|(_, b)| b.character_id == char_id)
                .map(|(&bid, b)| (bid, b.clone()))
                .collect();
            if candidates.is_empty() {
                Vec::new()
            } else {
                let mut to_remove_ids = Vec::new();
                for (bid, b) in &candidates {
                    if crate::router::binding_auth::should_invalidate_bound_object(
                        self,
                        b,
                        system_id,
                        active_dock_id,
                        reason,
                    ) {
                        to_remove_ids.push(*bid);
                    }
                }
                if to_remove_ids.is_empty() {
                    Vec::new()
                } else {
                    let mut removed = Vec::with_capacity(to_remove_ids.len());
                    let notif_slot = self.notification_bound_ids_slot();
                    let mut map = self
                        .bound_objects
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    for bid in to_remove_ids {
                        if let Some(entry) = map.remove(&bid) {
                            removed.push(entry);
                        }
                    }
                    self.prune_notification_bound_ids_locked(&notif_slot, &map);
                    removed
                }
            }
        };
        self::binding_helpers::prune_simulated_ship_stubs_for_transition(
            self,
            char_id,
            system_id,
            active_dock_id,
            reason,
        );
        removed
    }

    /// Invalidates solar-system-scoped and station/structure-scoped bound objects for `char_id`
    /// across location transitions (`stargate_jump`, `dock`, `undock`, `podding`, `wormhole_jump`,
    /// `jump_drive`, `cyno_jump`, `filamentJump`, `jump_bridge`, `shipcaster`, `clone_jump`, etc.)
    /// and emits `OnMachoObjectDisconnect(oid_str, macho_client_id, ref_id)` for each removed binding.
    pub fn invalidate_bound_objects_for_session_transition(
        &self,
        char_id: i64,
        system_id: u32,
        active_dock_id: Option<i64>,
        reason: &str,
    ) {
        if crate::router::binding_transition_policy::is_non_invalidating_transition_reason(reason) {
            let _ = self.collect_invalidated_bound_objects_for_session_transition(
                char_id,
                system_id,
                active_dock_id,
                reason,
            );
            return;
        }
        if reason == "logout" {
            self.purge_transition_grace_with(
                |_, e| e.character_id == char_id,
                |_, cid| cid == char_id,
            );
        }
        let removed = self.collect_invalidated_bound_objects_for_session_transition(
            char_id,
            system_id,
            active_dock_id,
            reason,
        );
        if reason != "logout" {
            self.record_transition_grace_bindings(&removed, Some(system_id), active_dock_id);
        }
        for entry in &removed {
            self.emit_macho_object_disconnect(entry);
        }
    }

    /// Removes active `invbroker` bound entries matching `(session_id, object_id)` pairs
    /// (e.g., when a per-session simulated fitting stub bucket evicts an oldest entry, `GH #1631`).
    pub(crate) fn release_invbroker_bindings_by_session_and_object(&self, targets: &[(u64, i64)]) {
        if targets.is_empty() {
            return;
        }
        let notif_slot = self.notification_bound_ids_slot();
        let mut removed_ids = Vec::new();
        {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            map.retain(|&bid, entry| {
                let drop_entry = entry.service == "invbroker"
                    && entry.is_simulated_stub
                    && targets.contains(&(entry.session_id, entry.object_id));
                if drop_entry {
                    removed_ids.push((entry.session_id, bid));
                }
                !drop_entry
            });
            if !removed_ids.is_empty() {
                self.prune_notification_bound_ids_locked(&notif_slot, &map);
            }
        }
        for (session_id, bound_id) in removed_ids {
            self.purge_transition_grace_entry(session_id, bound_id);
        }
    }

    pub(crate) fn remove_bound_object_without_notify(&self, session_id: u64, bound_id: u64) {
        let notif_slot = self.notification_bound_ids_slot();
        let mut map = self
            .bound_objects
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if map.get(&bound_id).is_some_and(|e| e.session_id == session_id) {
            map.remove(&bound_id);
            self.prune_notification_bound_ids_locked(&notif_slot, &map);
        }
        drop(map);
        self.purge_transition_grace_entry(session_id, bound_id);
    }

    /// Releases all bound objects across sessions for `(service, object_id)`
    /// (e.g., when a shared station direct trade window completes or cancels).
    pub fn release_bound_objects_for_object(&self, service: &str, object_id: i64) -> usize {
        let notif_slot = self.notification_bound_ids_slot();
        let removed_count = {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let target_bids: Vec<u64> = map
                .iter()
                .filter(|(_, e)| e.service == service && e.object_id == object_id)
                .map(|(&bid, _)| bid)
                .collect();
            for &bid in &target_bids {
                map.remove(&bid);
            }
            if !target_bids.is_empty() {
                self.prune_notification_bound_ids_locked(&notif_slot, &map);
            }
            target_bids.len()
        };
        self.purge_transition_grace_with(
            |_, e| e.service == service && e.object_id == object_id,
            |_, _| false,
        );
        removed_count
    }

    /// Releases a single bound object `bound_id` after verifying session ownership.
    pub fn release_bound_object(
        &self,
        session: &SessionState,
        bound_id: u64,
    ) -> Result<(), BridgeRpcError> {
        let _ = self.verify_bound_object(session, bound_id)?;
        let notif_slot = self.notification_bound_ids_slot();
        let (removed, orphaned_sim_stub) = {
            let mut map = self
                .bound_objects
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let entry = map.remove(&bound_id);
            let orphaned = entry.as_ref().and_then(|removed_entry| {
                if removed_entry.service == "invbroker"
                    && removed_entry.is_simulated_stub
                    && !map.values().any(|e| {
                        e.session_id == removed_entry.session_id
                            && e.service == "invbroker"
                            && e.object_id == removed_entry.object_id
                            && e.is_simulated_stub
                    })
                {
                    Some((removed_entry.session_id, removed_entry.object_id))
                } else {
                    None
                }
            });
            if entry.is_some() {
                self.prune_notification_bound_ids_locked(&notif_slot, &map);
            }
            (entry, orphaned)
        };
        if let Some(entry) = removed {
            self.purge_transition_grace_with(|&bid, _| bid == bound_id, |_, _| false);
            if let Some(pair) = orphaned_sim_stub {
                self::binding_helpers::prune_simulated_ship_stubs_for_entries(
                    self,
                    &[pair],
                );
            }
            self.emit_macho_object_disconnect(&entry);
        }
        Ok(())
    }

    /// Validates container ownership, co-location, and 2,500m in-space loot range for `invbroker.GetContainerContents`.
    pub async fn get_container_contents(
        &self,
        session: &SessionState,
        bound_entry: Option<&BoundObjectEntry>,
        char_id: i64,
        container_id: i64,
    ) -> Result<eve_proto::PyRep, BridgeRpcError> {
        use eve_proto::{DBRowDescriptor, PyRep};

        let (owner_id, loc_id, group_id, category_id, owned_docked_or_ship_rooted, rows) =
            self.db.with_snapshot(|snap| {
                let Some(container) = snap.items.get(&container_id) else {
                    return Err(BridgeRpcError {
                        code: "ItemNotFound".into(),
                        message: format!("Container item {container_id} not found"),
                        client_error: None,
                    });
                };
                if self::binding_helpers::is_locked_space_container_item(container) {
                    return Err(self::binding_helpers::locked_space_container_err(
                        container_id,
                    ));
                }
                if container.flag == eve_db::InventoryFlag::Locked
                    || snap.is_item_or_ancestor_locked_or_impounded(container_id)
                {
                    let msg = format!(
                        "Container {container_id} is locked or impounded and cannot be viewed"
                    );
                    return Err(BridgeRpcError::with_client_error(
                        "ContainerLocked",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    ));
                }
                let (grp, cat) = self
                    .sde
                    .types
                    .get(&container.type_id)
                    .map(|t| (t.group_id, t.category_id))
                    .unwrap_or((0, 0));
                let mut owned_docked_or_ship_rooted = session.ship_id == Some(container_id);
                if !owned_docked_or_ship_rooted && container.owner_id == char_id {
                    let mut cur = container.location_id;
                    for _ in 0..8 {
                        if cur == container_id {
                            break;
                        }
                        if session.station_id == Some(cur)
                            || session.structure_id == Some(cur)
                            || session.ship_id == Some(cur)
                            || self.sde.stations.contains_key(&cur)
                            || snap
                                .structures
                                .get(&cur)
                                .is_some_and(|st| st.state != "Destroyed")
                        {
                            owned_docked_or_ship_rooted = true;
                            break;
                        }
                        let Some(parent) = snap.items.get(&cur) else {
                            break;
                        };
                        if parent.owner_id != char_id {
                            // Never traverse through a foreign ship/container ancestor (#1290).
                            break;
                        }
                        cur = parent.location_id;
                    }
                }
                let rows: Vec<Vec<PyRep>> = snap
                    .items
                    .values()
                    .filter(|i| i.location_id == container_id)
                    .map(|i| {
                        let (g, c) = self
                            .sde
                            .types
                            .get(&i.type_id)
                            .map(|t| (t.group_id as i64, t.category_id as i64))
                            .unwrap_or((0, 0));
                        let qty = if i.is_blueprint_copy {
                            -2
                        } else if i.singleton {
                            -1
                        } else {
                            i.quantity as i64
                        };
                        vec![
                            PyRep::Integer(i.item_id),
                            PyRep::Integer(i.type_id as i64),
                            PyRep::Integer(i.owner_id),
                            PyRep::Integer(i.location_id),
                            PyRep::Integer(i.flag as i64),
                            PyRep::Integer(qty),
                            PyRep::Integer(g),
                            PyRep::Integer(c),
                            PyRep::String(String::new()),
                        ]
                    })
                    .collect();
                Ok((
                    container.owner_id,
                    container.location_id,
                    grp,
                    cat,
                    owned_docked_or_ship_rooted,
                    rows,
                ))
            })?;

        let deny = || BridgeRpcError {
            code: "CantDoThatWithSomeoneElsesStuff".into(),
            message: format!("Container {container_id} is not accessible by character {char_id}"),
            client_error: None,
        };

        if let Some(b) = bound_entry {
            let bound_is_session_mgr = b.service == "invbroker"
                && (session.station_id == Some(b.object_id)
                    || session.structure_id == Some(b.object_id)
                    || (session.station_id.is_none()
                        && session.solar_system_id.map(i64::from) == Some(b.object_id)));
            if b.object_id != container_id && b.object_id != loc_id && !bound_is_session_mgr {
                return Err(deny());
            }
        }

        if owner_id == char_id {
            if !owned_docked_or_ship_rooted {
                let Some(sys_id) = u32::try_from(loc_id).ok().filter(|s| {
                    session.station_id.is_none()
                        && session.structure_id.is_none()
                        && session.solar_system_id == Some(*s)
                        && self.sde.solar_systems.contains_key(s)
                }) else {
                    return Err(deny());
                };
                let Some(ship_id) = session.ship_id else {
                    return Err(deny());
                };
                let Some(sys_handle) = self.systems.get_handle(sys_id) else {
                    return Err(deny());
                };
                let ship_ball = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten();
                let cont_ball = sys_handle
                    .get_ball_snapshot(container_id)
                    .await
                    .ok()
                    .flatten();
                let (Some((_, sb)), Some((_, cb))) = (ship_ball, cont_ball) else {
                    return Err(deny());
                };
                if sb.surface_distance(&cb) > 2_500.0 {
                    return Err(deny());
                }
            }
        } else {
            let is_openable_container =
                category_id != 6 && matches!(group_id, 12 | 186 | 340 | 448 | 649);
            if !is_openable_container {
                return Err(deny());
            }
            let Some(sys_id) = u32::try_from(loc_id).ok().filter(|s| {
                session.station_id.is_none()
                    && session.structure_id.is_none()
                    && session.solar_system_id == Some(*s)
                    && self.sde.solar_systems.contains_key(s)
            }) else {
                return Err(deny());
            };
            let Some(ship_id) = session.ship_id else {
                return Err(deny());
            };
            let Some(sys_handle) = self.systems.get_handle(sys_id) else {
                return Err(deny());
            };
            let ship_ball = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten();
            let cont_ball = sys_handle
                .get_ball_snapshot(container_id)
                .await
                .ok()
                .flatten();
            let (Some((_, sb)), Some((_, cb))) = (ship_ball, cont_ball) else {
                return Err(deny());
            };
            if sb.surface_distance(&cb) > 2_500.0 {
                return Err(deny());
            }
        }

        Ok(DBRowDescriptor::inv_item_header().build_crowset(rows))
    }

    /// Builds a `CombatState` for a player's ship populated from its Dogma `ShipFittingEngine`
    /// attributes (or SDE `default_attributes` fallback), including all 12 shield/armor/hull resonances.
    pub fn build_ship_combat_state(
        &self,
        char_id: i64,
        ship_id: i64,
        type_id: u32,
    ) -> eve_destiny::CombatState {
        if let Some(proj) = self.build_fit_projection(char_id, ship_id, self.current_fit_rev(ship_id)) {
            let b = proj.baseline;
            let tp_mult = self.effective_target_painter_multiplier(ship_id);
            let base_sig = b.signature_radius;
            let sig = if tp_mult > 1.0 + 1e-6 { base_sig * tp_mult } else { base_sig };
            let mut cs = eve_destiny::CombatState {
                shield_hp: b.max_shield_hp,
                max_shield_hp: b.max_shield_hp,
                armor_hp: b.max_armor_hp,
                max_armor_hp: b.max_armor_hp,
                structure_hp: b.max_structure_hp,
                max_structure_hp: b.max_structure_hp,
                capacitor: b.max_capacitor,
                max_capacitor: b.max_capacitor,
                signature_radius: sig,
                base_signature_radius: Some(base_sig),
                tp_sig_multiplier: (tp_mult > 1.0 + 1e-6).then_some(tp_mult),
                shield_recharge_time_ms: b.shield_recharge_time_ms,
                capacitor_recharge_time_ms: b.capacitor_recharge_time_ms,
                shield_resonance: b.shield_resonance,
                armor_resonance: b.armor_resonance,
                structure_resonance: b.structure_resonance,
                base_max_velocity: (b.max_velocity > 0.0).then_some(b.max_velocity),
                base_mass: (b.mass > 0.0).then_some(b.mass),
                base_inertia: (b.agility > 0.0).then_some(b.agility),
                base_shield_resonance: Some(b.shield_resonance),
                base_armor_resonance: Some(b.armor_resonance),
                base_structure_resonance: Some(b.structure_resonance),
                base_max_shield_hp: Some(b.max_shield_hp),
                base_max_armor_hp: Some(b.max_armor_hp),
                base_max_structure_hp: Some(b.max_structure_hp),
                base_max_capacitor: Some(b.max_capacitor),
                base_capacitor_recharge_time_ms: Some(b.capacitor_recharge_time_ms),
                rng_state: eve_destiny::CombatState::seed_rng_from_u64(
                    (ship_id as u64)
                        ^ (char_id as u64).rotate_left(17)
                        ^ (u64::from(type_id) << 32),
                ),
                ..eve_destiny::CombatState::default()
            };
            self::binding_helpers::apply_persisted_hp_to_combat_state(self, ship_id, &mut cs);
            return cs;
        }
        let mut cs = self.build_type_combat_state(type_id);
        {
            use eve_sde::attr_ids as a;
            let mut eff_attrs: std::collections::HashMap<u16, f64> = [
                (a::SHIELD_CAPACITY, cs.max_shield_hp), (a::ARMOR_HP, cs.max_armor_hp),
                (a::HP_STRUCT, cs.max_structure_hp), (a::CAPACITOR_CAPACITY, cs.max_capacitor),
                (a::SIGNATURE_RADIUS, cs.signature_radius),
                (a::SHIELD_RECHARGE_RATE, cs.shield_recharge_time_ms),
                (a::RECHARGE_RATE, cs.capacitor_recharge_time_ms),
                (a::SHIELD_EM_DAMAGE_RESONANCE, cs.shield_resonance[0]),
                (a::SHIELD_THERMAL_DAMAGE_RESONANCE, cs.shield_resonance[1]),
                (a::SHIELD_KINETIC_DAMAGE_RESONANCE, cs.shield_resonance[2]),
                (a::SHIELD_EXPLOSIVE_DAMAGE_RESONANCE, cs.shield_resonance[3]),
                (a::ARMOR_EM_DAMAGE_RESONANCE, cs.armor_resonance[0]),
                (a::ARMOR_THERMAL_DAMAGE_RESONANCE, cs.armor_resonance[1]),
                (a::ARMOR_KINETIC_DAMAGE_RESONANCE, cs.armor_resonance[2]),
                (a::ARMOR_EXPLOSIVE_DAMAGE_RESONANCE, cs.armor_resonance[3]),
                (a::EM_DAMAGE_RESONANCE, cs.structure_resonance[0]),
                (a::THERMAL_DAMAGE_RESONANCE, cs.structure_resonance[1]),
                (a::KINETIC_DAMAGE_RESONANCE, cs.structure_resonance[2]),
                (a::EXPLOSIVE_DAMAGE_RESONANCE, cs.structure_resonance[3]),
            ].into_iter().collect();
            self::binding_helpers::apply_active_dbuffs_and_system_effects_to_ship_attrs(
                self,
                ship_id,
                &mut eff_attrs,
            );
            (cs.max_shield_hp, cs.shield_hp) = (eff_attrs[&a::SHIELD_CAPACITY], eff_attrs[&a::SHIELD_CAPACITY]);
            (cs.max_armor_hp, cs.armor_hp) = (eff_attrs[&a::ARMOR_HP], eff_attrs[&a::ARMOR_HP]);
            (cs.max_structure_hp, cs.structure_hp) = (eff_attrs[&a::HP_STRUCT], eff_attrs[&a::HP_STRUCT]);
            (cs.max_capacitor, cs.capacitor) = (eff_attrs[&a::CAPACITOR_CAPACITY], eff_attrs[&a::CAPACITOR_CAPACITY]);
            cs.signature_radius = eff_attrs[&a::SIGNATURE_RADIUS];
            cs.shield_recharge_time_ms = eff_attrs[&a::SHIELD_RECHARGE_RATE];
            cs.capacitor_recharge_time_ms = eff_attrs[&a::RECHARGE_RATE];
            cs.shield_resonance = [eff_attrs[&a::SHIELD_EM_DAMAGE_RESONANCE], eff_attrs[&a::SHIELD_THERMAL_DAMAGE_RESONANCE], eff_attrs[&a::SHIELD_KINETIC_DAMAGE_RESONANCE], eff_attrs[&a::SHIELD_EXPLOSIVE_DAMAGE_RESONANCE]];
            cs.armor_resonance = [eff_attrs[&a::ARMOR_EM_DAMAGE_RESONANCE], eff_attrs[&a::ARMOR_THERMAL_DAMAGE_RESONANCE], eff_attrs[&a::ARMOR_KINETIC_DAMAGE_RESONANCE], eff_attrs[&a::ARMOR_EXPLOSIVE_DAMAGE_RESONANCE]];
            cs.structure_resonance = [eff_attrs[&a::EM_DAMAGE_RESONANCE], eff_attrs[&a::THERMAL_DAMAGE_RESONANCE], eff_attrs[&a::KINETIC_DAMAGE_RESONANCE], eff_attrs[&a::EXPLOSIVE_DAMAGE_RESONANCE]];
            cs.base_max_shield_hp = Some(cs.max_shield_hp);
            cs.base_max_armor_hp = Some(cs.max_armor_hp);
            cs.base_max_structure_hp = Some(cs.max_structure_hp);
            cs.base_max_capacitor = Some(cs.max_capacitor);
            cs.base_capacitor_recharge_time_ms = Some(cs.capacitor_recharge_time_ms);
            cs.base_signature_radius = Some(cs.signature_radius);
            cs.base_shield_resonance = Some(cs.shield_resonance);
            cs.base_armor_resonance = Some(cs.armor_resonance);
            cs.base_structure_resonance = Some(cs.structure_resonance);
        }
        cs.rng_state = eve_destiny::CombatState::seed_rng_from_u64(
            (ship_id as u64) ^ (char_id as u64).rotate_left(17) ^ (u64::from(type_id) << 32),
        );
        self::binding_helpers::apply_persisted_hp_to_combat_state(self, ship_id, &mut cs);
        cs
    }

    /// Builds a `CombatState` directly from a type's SDE `default_attributes` (for NPCs, wrecks, or fallback hulls).
    /// Builds a [`eve_destiny::CombatState`] directly from an [`eve_sde::SdeRegistry`] with caller-supplied RNG seed.
    pub fn build_type_combat_state_from_sde_seeded(
        sde: &eve_sde::SdeRegistry,
        type_id: u32,
        rng_seed: u64,
    ) -> eve_destiny::CombatState {
        let rng_state = eve_destiny::CombatState::seed_rng_from_u64(rng_seed);
        if let Some(t) = sde.types.get(&type_id) {
            let a = &t.default_attributes;
            let shield = a
                .get(&eve_sde::attr_ids::SHIELD_CAPACITY)
                .copied()
                .unwrap_or(50.0);
            let armor = a.get(&eve_sde::attr_ids::ARMOR_HP).copied().unwrap_or(50.0);
            let hull = a
                .get(&eve_sde::attr_ids::HP_STRUCT)
                .copied()
                .unwrap_or(50.0);
            let cap = a
                .get(&eve_sde::attr_ids::CAPACITOR_CAPACITY)
                .copied()
                .unwrap_or(100.0);
            let sig = a
                .get(&eve_sde::attr_ids::SIGNATURE_RADIUS)
                .copied()
                .unwrap_or(t.radius.max(25.0));
            let shield_rech = a
                .get(&eve_sde::attr_ids::SHIELD_RECHARGE_RATE)
                .copied()
                .unwrap_or(120_000.0);
            let cap_rech = a
                .get(&eve_sde::attr_ids::RECHARGE_RATE)
                .copied()
                .unwrap_or(120_000.0);
            let shield_res = [
                a.get(&eve_sde::attr_ids::SHIELD_EM_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::SHIELD_THERMAL_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::SHIELD_KINETIC_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::SHIELD_EXPLOSIVE_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
            ];
            let armor_res = [
                a.get(&eve_sde::attr_ids::ARMOR_EM_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::ARMOR_THERMAL_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::ARMOR_KINETIC_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::ARMOR_EXPLOSIVE_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
            ];
            let struct_res = [
                a.get(&eve_sde::attr_ids::EM_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::THERMAL_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::KINETIC_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
                a.get(&eve_sde::attr_ids::EXPLOSIVE_DAMAGE_RESONANCE)
                    .copied()
                    .unwrap_or(1.0),
            ];
            return eve_destiny::CombatState {
                shield_hp: shield,
                max_shield_hp: shield,
                armor_hp: armor,
                max_armor_hp: armor,
                structure_hp: hull,
                max_structure_hp: hull,
                capacitor: cap,
                max_capacitor: cap,
                signature_radius: sig,
                base_signature_radius: Some(sig),
                shield_recharge_time_ms: shield_rech,
                capacitor_recharge_time_ms: cap_rech,
                shield_resonance: shield_res,
                armor_resonance: armor_res,
                structure_resonance: struct_res,
                base_max_velocity: a.get(&eve_sde::attr_ids::MAX_VELOCITY).copied().filter(|&v| v > 0.0),
                base_mass: a.get(&eve_sde::attr_ids::MASS).copied().filter(|&v| v > 0.0),
                base_inertia: a.get(&eve_sde::attr_ids::AGILITY).copied().filter(|&v| v > 0.0),
                base_shield_resonance: Some(shield_res),
                base_armor_resonance: Some(armor_res),
                base_structure_resonance: Some(struct_res),
                base_max_shield_hp: Some(shield),
                base_max_armor_hp: Some(armor),
                base_max_structure_hp: Some(hull),
                base_max_capacitor: Some(cap),
                base_capacitor_recharge_time_ms: Some(cap_rech),
                rng_state,
                ..eve_destiny::CombatState::default()
            };
        }
        eve_destiny::CombatState {
            rng_state,
            ..eve_destiny::CombatState::default()
        }
    }

    pub fn build_type_combat_state(&self, type_id: u32) -> eve_destiny::CombatState {
        let seq = self
            .combat_rng_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self::build_type_combat_state_from_sde_seeded(
            &self.sde,
            type_id,
            seq ^ (u64::from(type_id) << 32),
        )
    }

    /// Builds a [`eve_destiny::SlimItemMeta`] for a player ship from SDE type metadata and the character's DB record (`P-7`).
    pub fn build_ship_slim_meta(&self, char_id: i64, type_id: u32) -> eve_destiny::SlimItemMeta {
        let (group_id, category_id) = self
            .sde
            .types
            .get(&type_id)
            .map(|t| (t.group_id, t.category_id))
            .unwrap_or((25, 6));
        let (corp_id, alliance_id, war_faction_id, security_status, raw_skin, custom_name) = self.db.with_snapshot(|snap| {
            let Some(ch) = snap.characters.get(&char_id) else {
                return (1_000_009, 0, None, 0.0, None, None);
            };
            let skin = snap.applied_ship_skins.get(&ch.active_ship_id).copied();
            let ship_name = snap
                .item_custom_names
                .get(&ch.active_ship_id)
                .filter(|n| !n.is_empty() && snap.items.get(&ch.active_ship_id).is_some_and(|i| i.type_id == type_id))
                .cloned();
            (
                ch.corporation_id,
                ch.alliance_id.unwrap_or(0),
                ch.war_faction_id,
                ch.security_status,
                skin,
                ship_name,
            )
        });
        let ship_display_name = custom_name
            .or_else(|| self.sde.types.get(&type_id).map(|t| t.name.clone()).filter(|n| !n.is_empty()));
        let skin_id = raw_skin.map(|raw| {
            self.sde
                .skin_licenses
                .get(&raw)
                .map(|l| l.skin_id)
                .unwrap_or(raw)
        });
        let skin_material_set_id = skin_id
            .and_then(|sid| self.sde.skins.get(&sid))
            .and_then(|sk| self.sde.skin_materials.get(&sk.skin_material_id))
            .and_then(|m| m.material_set_id);
        eve_destiny::SlimItemMeta {
            group_id,
            category_id,
            owner_id: char_id,
            char_id: Some(char_id),
            corp_id,
            alliance_id,
            security_status,
            is_cloaked: false,
            skin_id,
            skin_material_set_id,
            jump_target: None,
            war_faction_id,
            name: ship_display_name,
            ..Default::default()
        }
    }

    /// Emits an `OnSkillQueuePausedServer` notification to character (`feat:skills.queue-pause`).
    pub fn notify_skill_queue_paused_server(&self, char_id: i64) -> Vec<PendingMachoNotification> {
        self.emit_typed(
            NotificationTarget::Character(char_id),
            OnSkillQueuePausedServer { paused: None },
        )
    }

    /// `OnNewSkillQueueSaved(newQueue)`; the client stores `newQueue` as its skill queue and
    /// scatters `OnSkillQueueChanged`.
    pub fn notify_new_skill_queue_saved(
        &self,
        char_id: i64,
        new_queue: PyRep,
    ) -> Vec<PendingMachoNotification> {
        self.emit_typed(
            NotificationTarget::Character(char_id),
            OnNewSkillQueueSaved { new_queue },
        )
    }

    /// Wires the module deactivation hook on the `SystemRegistry` to handle automatic cycle deactivations
    /// (e.g. entering warp, target out of range, or target leaving the ballpark).
    /// Emits `OnGodmaShipEffect` (with `isActive = 0`) to the pilot and invalidates the cached ship fitting.
    /// Wires both the synchronous actor post-unlock deactivation hook (`#1541`) and the legacy
    /// 3-argument hook (`module_deactivation_hook`) used by non-actor callers/unit tests.
    pub fn wire_module_deactivation_hook(&self) {
        let ctx_w = self.downgrade();
        let run_deact_cleanup = Arc::new(move |sys_id: u32, char_id: i64, cycle: &crate::system_actor::ActiveModuleCycle, pre_flushed_ewar: Option<crate::system_actor::ModuleEwarFlushSnapshot>, already_recorded_in_actor: bool| {
            let Some(step_ctx) = ctx_w.upgrade() else {
                return;
            };
            let sde = &step_ctx.sde;
            let db = &step_ctx.db;
            let pending = &step_ctx.pending_notifications;
            let notify_tx = &step_ctx.notify_tx;
            let solar_system_id = (sys_id > 0).then_some(sys_id);
            if eve_db::lock_rank::held_lock_ranks().is_empty() {
                step_ctx.invalidate_and_push_fit(cycle.ship_id);
            } else {
                step_ctx.invalidate_ship_fitting_cache_only(cycle.ship_id);
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    let ctx_w_spawn = ctx_w.clone();
                    let sid = cycle.ship_id;
                    rt.spawn(async move {
                        if let Some(c) = ctx_w_spawn.upgrade() {
                            c.push_fit_projection_for_ship(sid);
                        }
                    });
                }
            }

            let is_cloak = sde
                .types
                .get(&cycle.module_type_id)
                .is_some_and(|t| t.group_id == 330)
                || cycle.effect_name.to_ascii_lowercase().contains("cloak");
            if is_cloak {
                let reactiv_delay_s = if cycle.reactivation_delay_s > 0.0 {
                    cycle.reactivation_delay_s
                } else {
                    sde.types
                        .get(&cycle.module_type_id)
                        .and_then(|t| t.default_attributes.get(&669).copied())
                        .map(|ms| ms / 1000.0)
                        .unwrap_or(0.0)
                };
                if reactiv_delay_s > 0.0 {
                    if let Some(sys_id) = solar_system_id {
                        if already_recorded_in_actor {
                            step_ctx.spawn_purge_module_cooldown_other_systems(
                                sys_id,
                                cycle.ship_id,
                                cycle.module_id,
                                cycle.module_type_id,
                            );
                        } else {
                            step_ctx.record_module_reactivation_delay_for_system(
                                Some(sys_id),
                                cycle.ship_id,
                                cycle.module_id,
                                cycle.module_type_id,
                                reactiv_delay_s,
                            );
                        }
                    }
                }
            }

            let fanout_modules: Vec<i64> = if cycle.linked_turrets.is_empty() {
                vec![cycle.module_id]
            } else {
                cycle.linked_turrets.clone()
            };
            let (removed_charge_tid, fanout_types, user_id, char_in_origin_space) =
                db.with_mut_snapshot(|snap| {
                    snap.module_active_states.remove(&cycle.module_id);
                    let removed_charge = snap.module_active_charges.remove(&cycle.module_id);
                    for &mid in &fanout_modules {
                        if mid != cycle.module_id {
                            snap.module_active_states.remove(&mid);
                            snap.module_active_charges.remove(&mid);
                        }
                    }
                    let types: Vec<(i64, u32)> = fanout_modules
                        .iter()
                        .map(|&mid| {
                            let tid = snap
                                .items
                                .get(&mid)
                                .map(|i| i.type_id)
                                .unwrap_or(cycle.module_type_id);
                            (mid, tid)
                        })
                        .collect();
                    let uid = snap.characters.get(&char_id).map(|c| c.user_id);
                    let char_in_origin_space = solar_system_id.is_some_and(|sfx_sys| {
                        step_ctx.space_char_sys_in_snapshot(snap, char_id) == Some(sfx_sys)
                    });
                    (removed_charge, types, uid, char_in_origin_space)
                });
            let charge_type_id = cycle.ammo_type_id.or(removed_charge_tid);

            if let Some(snap) = pre_flushed_ewar {
                let _ = self::binding_helpers::finish_flushed_module_ewar(
                    &step_ctx,
                    char_id,
                    solar_system_id,
                    cycle.ship_id,
                    cycle.module_id,
                    snap,
                );
            } else {
                let _ = self::binding_helpers::flush_module_ewar_end(
                    &step_ctx,
                    char_id,
                    solar_system_id,
                    cycle.ship_id,
                    cycle.module_id,
                );
            }
            self::binding_helpers::remove_projected_remote_assistance(
                &step_ctx,
                cycle.ship_id,
                cycle.module_id,
            );
            if sde
                .types
                .get(&cycle.module_type_id)
                .is_some_and(|t| t.group_id == 1815)
            {
                let cleared = self::binding_helpers::clear_ship_dbuffs_by_source_module(
                    &step_ctx,
                    cycle.module_id,
                );
                if !cleared.is_empty() {
                    let sync_now = step_ctx.now_unix_secs();
                    if eve_db::lock_rank::held_lock_ranks().is_empty() {
                        self::binding_helpers::sync_ship_dbuffs_and_destiny_sync(
                            &step_ctx, &cleared, sync_now,
                        );
                    } else {
                        for &sid in &cleared {
                            step_ctx.invalidate_ship_fitting_cache_only(sid);
                        }
                        if let Some(handle) = solar_system_id
                            .and_then(|sid| step_ctx.systems.get_handle(sid))
                            .or_else(|| step_ctx.systems.find_ship_live_handle(cycle.ship_id))
                        {
                            let ctx_w_dbuff = ctx_w.clone();
                            handle.enqueue_post_unlock_action(Box::new(move || {
                                if let Some(c) = ctx_w_dbuff.upgrade() {
                                    self::binding_helpers::sync_ship_dbuffs_and_destiny_sync(
                                        &c,
                                        &cleared,
                                        sync_now,
                                    );
                                }
                            }));
                        }
                    }
                }
            }

            let effect_id = effect_id_for_module_sde(
                sde,
                cycle.module_type_id,
                Some(&cycle.effect_name),
            )
            .unwrap_or(0);
            let now = step_ctx.now_system_sim_filetime(solar_system_id);
            let environment = PyRep::Tuple(vec![
                PyRep::Integer(cycle.module_id),
                PyRep::Integer(char_id),
                PyRep::Integer(cycle.ship_id),
                cycle.target_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                PyRep::None,
                PyRep::List(vec![]),
                PyRep::Integer(effect_id),
            ]);
            emit_typed_target_to_char_capped(
                None,
                db.next_notification_seq_id(),
                Some(&**pending),
                Some(notify_tx),
                char_id,
                user_id,
                OnGodmaShipEffect::DEFAULT_ID_TYPE,
                now.as_ticks(),
                512,
                OnGodmaShipEffect {
                    item_id: cycle.module_id,
                    effect_id,
                    t: now,
                    start: 0,
                    active: 0,
                    environment,
                    start_time: now,
                    duration: 0.0,
                    repeat: 0,
                    error: PyRep::None,
                    actual_stop_time: None,
                },
            );

            if let Some(sfx_sys_id) = solar_system_id {
                if let Some(sfx_base_scene) =
                    crate::router::notify_registry::BallparkScene::try_solar_system(sfx_sys_id)
                {
                    let observers = step_ctx.space_observer_chars_in_system(sfx_sys_id, char_id);
                    let pilot_scene_opt = if char_in_origin_space {
                        match cycle.origin_scene_epoch {
                            Some(origin_ep) => {
                                let cur_epoch =
                                    step_ctx.active_session_scene_epoch_for_char(char_id);
                                if cur_epoch.is_some_and(|cur| cur != origin_ep) {
                                    None
                                } else {
                                    crate::router::notify_registry::BallparkScene::try_with_epoch(
                                        sfx_sys_id, origin_ep,
                                    )
                                }
                            }
                            None => Some(sfx_base_scene),
                        }
                    } else {
                        None
                    };
                    for (fan_mod_id, fan_type_id) in fanout_types {
                        let fan_effect_id = effect_id_for_module_sde(
                            sde,
                            fan_type_id,
                            Some(&cycle.effect_name),
                        )
                        .unwrap_or(effect_id);
                        if let Some((sfx_guid, is_offensive)) = special_fx_guid_for_module_sde(
                            sde,
                            fan_type_id,
                            fan_effect_id,
                            Some(&cycle.effect_name),
                        ) {
                            let sfx_notif = OnSpecialFX {
                                scene: sfx_base_scene,
                                ship_id: cycle.ship_id,
                                module_id: Some(fan_mod_id),
                                module_type_id: Some(i64::from(fan_type_id)),
                                target_id: cycle.target_id,
                                other_type_id: charge_type_id.map(i64::from),
                                guid: sfx_guid,
                                is_offensive,
                                start: 0,
                                active: 0,
                                duration: cycle.duration_s * 1000.0,
                                repeat: 0,
                                start_time: now,
                                time_from_start: 0.0,
                                graphic_info: None,
                            };
                            let push_sfx = |recip_cid: i64,
                                            recip_uid: Option<u64>,
                                            recip_scene: crate::router::notify_registry::BallparkScene| {
                                let mut notif = sfx_notif.clone();
                                notif.scene = recip_scene;
                                emit_typed_target_to_char_capped(
                                    None,
                                    db.next_notification_seq_id(),
                                    Some(&**pending),
                                    Some(notify_tx),
                                    recip_cid,
                                    recip_uid,
                                    OnSpecialFX::DEFAULT_ID_TYPE,
                                    now.as_ticks(),
                                    512,
                                    notif,
                                );
                            };
                            if let Some(pilot_scene) = pilot_scene_opt {
                                push_sfx(char_id, user_id, pilot_scene);
                            }
                            for &(obs_cid, obs_uid) in &observers {
                                if let Some(obs_scene) =
                                    step_ctx.ballpark_scene_for_char(obs_cid, sfx_sys_id)
                                {
                                    push_sfx(obs_cid, Some(obs_uid), obs_scene);
                                }
                            }
                        }
                    }
                }
            }

            let auto_reload_ev: Option<(Vec<i64>, u32, f64)> = db.with_mut_snapshot(|snap| {
                snap.cluster_and_runtime
                    .auto_reloaded_event
                    .remove(&cycle.module_id)
            });
            if let Some((mod_ids, charge_tid, reload_ms)) = auto_reload_ev {
                emit_typed_target_to_char_capped(
                    None,
                    db.next_notification_seq_id(),
                    Some(&**pending),
                    Some(notify_tx),
                    char_id,
                    user_id,
                    OnChargeBeingLoadedToModule::DEFAULT_ID_TYPE,
                    now.as_ticks(),
                    512,
                    OnChargeBeingLoadedToModule {
                        item_ids: mod_ids,
                        charge_type_id: i64::from(charge_tid),
                        time_ms: reload_ms,
                    },
                );
            }
        });
        let run_for_raw = Arc::clone(&run_deact_cleanup);
        let raw_hook: crate::system_actor::ModuleDeactivationHook = Arc::new(
            move |sys_id, char_id, cycle| {
                run_for_raw(sys_id, char_id, cycle, None, false);
            },
        );
        let run_for_post_unlock = Arc::clone(&run_deact_cleanup);
        let post_unlock_hook: crate::system_actor::ModuleDeactivationPostUnlockHook = Arc::new(
            move |sys_id, char_id, cycle, ewar_snap| {
                run_for_post_unlock(sys_id, char_id, &cycle, Some(ewar_snap), true);
            },
        );
        self.systems.set_module_deactivation_hook(Arc::clone(&raw_hook));
        self.systems
            .set_module_deactivation_post_unlock_hook((raw_hook, post_unlock_hook));

        let db_lock = self.db.downgrade();
        let pending_lock = Arc::downgrade(&self.pending_notifications);
        let notify_tx_lock = self.notify_tx.clone();
        self.systems.set_target_lock_completed_hook(Arc::new(move |char_id, target_id| {
            let (Some(db_lock), Some(pending_lock)) = (db_lock.upgrade(), pending_lock.upgrade()) else {
                return;
            };
            let now = db_lock.clock().now_blueos_filetime_ticks();
            let enqueue_target_ev = |rcpt_char: i64, rcpt_user: Option<u64>, sub_ev: &str, item_id: i64| {
                emit_typed_target_to_char_capped(
                    None,
                    db_lock.next_notification_seq_id(),
                    Some(&*pending_lock),
                    Some(&notify_tx_lock),
                    rcpt_char,
                    rcpt_user,
                    OnMultiEvent::DEFAULT_ID_TYPE,
                    now,
                    512,
                    OnMultiEvent {
                        events: vec![PyRep::Tuple(vec![
                            PyRep::Tuple(vec![
                                PyRep::String("OnTarget".into()),
                                PyRep::String(sub_ev.into()),
                                PyRep::Integer(item_id),
                                PyRep::String(String::new()),
                            ]),
                            PyRep::Integer(0),
                        ])],
                    },
                );
            };
            let hook_info = db_lock.with_snapshot(|s| {
                let locker = s.characters.get(&char_id)?;
                if locker.station_id.is_some() { return None; }
                let target_info = s.items.get(&target_id).map(|i| i.owner_id)
                    .filter(|&oid| oid != char_id && s.characters.contains_key(&oid))
                    .and_then(|target_char| {
                        let target = s.characters.get(&target_char)?;
                        if target.station_id.is_some() || locker.solar_system_id != target.solar_system_id {
                            return None;
                        }
                        let locker_ship = self::binding_helpers::controlled_structure_for_pilot_in_snap(s, char_id)
                            .or_else(|| (locker.active_ship_id > 0).then_some(locker.active_ship_id))
                            .unwrap_or(char_id);
                        Some((target_char, Some(target.user_id), locker_ship))
                    });
                Some((Some(locker.user_id), target_info))
            });
            if let Some((locker_user, target_owner_info)) = hook_info {
                enqueue_target_ev(char_id, locker_user, "add", target_id);
                if let Some((target_char, target_user, locker_ship)) = target_owner_info {
                    enqueue_target_ev(target_char, target_user, "otheradd", locker_ship);
                }
            }
        }));
    }

    pub fn upsert_projected_ewar_on_ship(
        &self,
        source_ship_id: i64,
        target_ship_id: i64,
        effect: eve_dogma::ProjectedEwarEffect,
    ) {
        let handle_opt = self
            .systems
            .find_ship_live_handle(target_ship_id)
            .or_else(|| self.systems.find_ship_live_handle(source_ship_id))
            .or_else(|| {
                self.resolve_ship_system_opt(target_ship_id)
                    .or_else(|| self.resolve_ship_system_opt(source_ship_id))
                    .and_then(|sid| self.systems.get_handle(sid))
            });
        let Some(handle) = handle_opt else {
            return;
        };
        if handle
            .upsert_projected_ewar_sync(source_ship_id, target_ship_id, effect.clone())
            .is_err()
        {
            return;
        }
        {
            let mut fit_guard = self
                .ship_fittings
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(fit) = fit_guard.get_mut(&target_ship_id) {
                fit.upsert_projected_ewar(effect, &self.sde);
            }
        }
        self.push_fit_projection_for_ship(target_ship_id);
    }

    pub fn remove_projected_ewar_by_module(&self, source_ship_id: i64, source_module_id: i64) -> Vec<i64> {
        let allow_db_source_fallback = self.db.with_snapshot(|s| {
            s.items
                .get(&source_module_id)
                .is_some_and(|i| i.location_id == source_ship_id)
        });
        let mut affected_ships = Vec::new();
        for (_, handle) in self.systems.active_system_handles() {
            let view = handle.view();
            let may_match = match view.ewar.projected_ewar_sources.get(&source_module_id).copied() {
                Some(recorded_ship) => recorded_ship == source_ship_id,
                None => {
                    allow_db_source_fallback
                        && view
                            .ewar
                            .projected_ewar
                            .values()
                            .any(|list| list.iter().any(|e| e.source_module_id == source_module_id))
                }
            };
            if may_match {
                if let Ok(ships) = handle.remove_projected_ewar_by_module_sync(
                    source_ship_id,
                    source_module_id,
                    allow_db_source_fallback,
                ) {
                    for sid in ships {
                        if !affected_ships.contains(&sid) {
                            affected_ships.push(sid);
                        }
                    }
                }
            }
        }
        if !affected_ships.is_empty() {
            {
                let mut fit_guard = self
                    .ship_fittings
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                for &ship_id in &affected_ships {
                    if let Some(fit) = fit_guard.get_mut(&ship_id) {
                        fit.remove_projected_ewar(source_module_id, &self.sde);
                    }
                }
            }
            for &ship_id in &affected_ships {
                self.push_fit_projection_for_ship(ship_id);
            }
        }
        affected_ships
    }

    /// Computes a target entity's effective signature radius including active Target Painters
    /// (`group 379`, stacking-penalized) and ship fitting modifiers (`feat:combat.target-painter-bloom`).
    pub fn effective_target_signature_radius(&self, target_ball_id: i64, fallback_base_sig: f64) -> f64 {
        let (owner_char_opt, item_base_sig_opt, tp_resist_opt) = self.db.with_snapshot(|snap| {
            let char_id = snap.characters.values().find(|c| c.active_ship_id == target_ball_id).map(|c| c.character_id)
                .or_else(|| snap.items.get(&target_ball_id).map(|i| i.owner_id).filter(|oid| snap.characters.contains_key(oid)));
            let item_t = snap.items.get(&target_ball_id).and_then(|i| self.sde.types.get(&i.type_id));
            let base_sig = item_t
                .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::SIGNATURE_RADIUS).copied()).filter(|&v| v > 0.0);
            let tp_resist = item_t
                .and_then(|t| t.default_attributes.get(&2114).copied());
            (char_id, base_sig, tp_resist)
        });
        if let Some(cid) = owner_char_opt {
            if let Ok(fit) = self.fit(cid, target_ball_id) {
                let sig = fit.ship.get_attribute(eve_sde::attr_ids::SIGNATURE_RADIUS, &self.sde);
                if sig > 0.0 {
                    return sig;
                }
            }
        }
        let base_sig = item_base_sig_opt.unwrap_or_else(|| fallback_base_sig.max(1.0));
        let tp_resist = tp_resist_opt.unwrap_or(1.0).clamp(0.0, 1.0);
        let projected = self.systems.ship_ewar_projections(target_ball_id);
        let bonuses: Vec<f64> = projected
            .iter()
            .filter(|proj| {
                self.sde
                    .types
                    .get(&proj.source_module_type_id)
                    .is_some_and(|t| t.group_id == 379)
                    || proj.effective_module.base_attributes.contains_key(&554)
            })
            .map(|proj| {
                let opt = proj
                    .effective_module
                    .get_attribute(eve_sde::attr_ids::MAX_RANGE, &self.sde);
                let fall = eve_dogma::get_module_falloff(&proj.effective_module, &self.sde);
                let att = eve_dogma::compute_falloff_attenuation(proj.distance, opt, fall);
                proj.effective_module.get_attribute(554, &self.sde) * att * tp_resist
            })
            .collect();
        eve_dogma::eval_target_painters_sig_radius(base_sig, &bonuses)
    }

    /// Computes ONLY the stacking-penalized Target Painter signature radius multiplier (`>= 1.0`)
    /// from active projected EWAR on `target_ball_id` (`#584`).
    pub fn effective_target_painter_multiplier(&self, target_ball_id: i64) -> f64 {
        let tp_resist = self.db.with_snapshot(|snap| {
            snap.items
                .get(&target_ball_id)
                .and_then(|i| self.sde.types.get(&i.type_id))
                .and_then(|t| t.default_attributes.get(&2114).copied())
        }).unwrap_or(1.0).clamp(0.0, 1.0);
        let projected = self.systems.ship_ewar_projections(target_ball_id);
        let bonuses: Vec<f64> = projected
            .iter()
            .filter(|proj| {
                self.sde
                    .types
                    .get(&proj.source_module_type_id)
                    .is_some_and(|t| t.group_id == 379)
                    || proj.effective_module.base_attributes.contains_key(&554)
            })
            .map(|proj| {
                let opt = proj
                    .effective_module
                    .get_attribute(eve_sde::attr_ids::MAX_RANGE, &self.sde);
                let fall = eve_dogma::get_module_falloff(&proj.effective_module, &self.sde);
                let att =
                    eve_dogma::compute_falloff_attenuation(proj.distance, opt, fall);
                proj.effective_module.get_attribute(554, &self.sde) * att * tp_resist
            })
            .collect();
        if bonuses.is_empty() {
            1.0
        } else {
            eve_dogma::eval_target_painters_sig_radius(1.0, &bonuses)
        }
    }

    // Covers: ship boarding skill and clone checks (`feat:ships.board-ship-skill-and-clone-check`)
    pub fn check_type_skill_prerequisites_in_snapshot(
        &self,
        snap: &eve_db::WorldStateSnapshot,
        char_id: i64,
        type_id: u32,
    ) -> Result<(), BridgeRpcError> {
        let Some(t) = self.sde.types.get(&type_id) else {
            return Ok(());
        };
        let char_skills = snap.skills.get(&char_id);
        let char_rec = snap.characters.get(&char_id);
        let is_omega = char_rec.is_some_and(|c| {
            let exp_opt = self::binding_helpers::subscription_expiry_for_user(snap, c.user_id);
            c.clone_grade >= 2 && exp_opt.map(|u| u > self.now_unix()).unwrap_or(true)
        });
        let is_alpha_clone = !is_omega;
        let race_id = char_rec.map(|c| c.race_id).unwrap_or(1);
        let expert_skills = crate::router::context_skills_boosters::get_active_expert_system_skills(
            snap,
            char_id,
            self.now_blueos_filetime_ticks(),
        );
        let req_pairs = [
            (182_u16, 277_u16),
            (183, 278),
            (184, 279),
            (1285, 1286),
            (1289, 1287),
            (1290, 1288),
        ];
        for (req_skill_attr, req_lvl_attr) in req_pairs {
            if let Some(&skill_f) = t.default_attributes.get(&req_skill_attr) {
                let skill_id = skill_f.round() as u32;
                if skill_id > 0 {
                    let req_lvl = t
                        .default_attributes
                        .get(&req_lvl_attr)
                        .copied()
                        .unwrap_or(1.0)
                        .round()
                        .clamp(1.0, 5.0) as u8;
                    let expert_lvl = expert_skills.get(&skill_id).copied().unwrap_or(0);
                    let mut raw_trained = char_skills
                        .and_then(|m| m.get(&skill_id))
                        .map(|r| r.level)
                        .unwrap_or(0);
                    if raw_trained < req_lvl && (12180..=12199).contains(&skill_id) && skill_id != 12189 {
                        for alt_skill in [60377_u32, 60378, 60379, 60380, 60381] {
                            let alt_lvl = char_skills
                                .and_then(|m| m.get(&alt_skill))
                                .map(|r| r.level)
                                .unwrap_or(0);
                            raw_trained = raw_trained.max(alt_lvl);
                        }
                    }
                    // Active Expert Systems temporarily grant virtual skill levels even when
                    // the underlying skill book is uninjected or capped by Alpha clone limits.
                    if raw_trained.max(expert_lvl) < req_lvl {
                        let is_ship = t.category_id == 6;
                        if is_ship {
                            let skill_name = self
                                .sde
                                .types
                                .get(&skill_id)
                                .map(|st| st.name.as_str())
                                .unwrap_or("Skill");
                            return Err(BridgeRpcError::with_client_error(
                                "ShipHasSkillPrerequisites",
                                format!("{} requires {skill_name} level {req_lvl}", t.name),
                                eve_proto::ClientError::user_with_args(
                                    eve_proto::UserErrorKey::ShipHasSkillPrerequisites,
                                    [
                                        ("item", eve_proto::UserErrorArg::Int(i64::from(type_id))),
                                        ("skillCount", eve_proto::UserErrorArg::Int(1)),
                                        (
                                            "requiredSkills",
                                            eve_proto::UserErrorArg::Str(format!(
                                                "{skill_name} {req_lvl}"
                                            )),
                                        ),
                                    ],
                                ),
                            ));
                        }
                        return Err(BridgeRpcError::user_error("SkillPrerequisitesNotMet"));
                    }
                    if is_alpha_clone {
                        let alpha_cap = self::binding_helpers::alpha_skill_cap_for_character(
                            &self.sde, race_id, skill_id,
                        );
                        let effective_trained = raw_trained.min(alpha_cap).max(expert_lvl);
                        if effective_trained < req_lvl {
                            let is_ship = t.category_id == 6;
                            let code = if is_ship { "TrialAccountRestriction" } else { "SkillPrerequisitesNotMet" };
                            return Err(BridgeRpcError::user_error(code));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

pub(crate) use crate::router::binding_effects::fallback_effect_id_for_name;
pub use crate::router::binding_effects::{
    effect_id_for_module_sde, special_fx_guid_for_module_sde,
};

#[cfg(test)] #[path = "binding_unit_tests.rs"] mod binding_unit_tests;
