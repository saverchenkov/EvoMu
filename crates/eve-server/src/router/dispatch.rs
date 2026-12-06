//! Authenticated RPC and Quasar protobuf message dispatching.

use crate::router::context::ServerContext;
use crate::warn_limiter::{check_global_warn, WarnCategory};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;
use tracing::{info, warn};

#[path = "dispatch_social_helpers.rs"]
pub mod dispatch_social_helpers;
pub(crate) use dispatch_social_helpers::execute_pending_auto_kicks_on_downtime;
pub use dispatch_social_helpers::{
    has_active_disconnected_ship, register_dispatch_milestone_hook,
    register_dispatch_social_hooks, DispatchPauseMilestonePlaytimeFn, DispatchSocialHooks,
};

/// World-sim async callback ensuring Zarzakh gate guns and patrol fleets on `beyonce` bind (`#1681`, `#1682`).
pub type DispatchEnsureZarzakhPatrolsAndGateGunsFn = for<'a> fn(
    &'a ServerContext,
    u32,
) -> std::pin::Pin<
    Box<dyn std::future::Future<Output = ()> + Send + 'a>,
>;

/// World-sim runtime hooks injected into `router/dispatch` via [`eve_sde::SdeRegistry`] during
/// `ServerContext` initialization (`#1681`, `#1682`).
#[derive(Clone, Copy)]
pub struct DispatchWorldSimHooks {
    /// Ensures Zarzakh gate guns and patrol fleets are spawned on live `beyonce` bind.
    pub ensure_zarzakh_patrols_and_gate_guns: DispatchEnsureZarzakhPatrolsAndGateGunsFn,
}

/// Registers world-sim `router/dispatch` hooks onto `sde` during `ServerContext` initialization.
pub fn register_dispatch_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
    hooks: DispatchWorldSimHooks,
) {
    sde.set_runtime_hook(hooks);
}

/// Returns the registered [`DispatchWorldSimHooks`] for `sde`, if installed.
pub fn try_dispatch_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<std::sync::Arc<DispatchWorldSimHooks>> {
    sde.get_runtime_hook::<DispatchWorldSimHooks>()
}

/// Invokes the injected Zarzakh patrol/gate-gun ensure hook when [`DispatchWorldSimHooks`]
/// has been installed on `ctx.sde`, or returns cleanly when absent.
pub(crate) async fn ensure_zarzakh_patrols_and_gate_guns_via_hook(
    ctx: &ServerContext,
    solar_system_id: u32,
) {
    let Some(hooks) = try_dispatch_world_sim_hooks(&ctx.sde) else {
        return;
    };
    (hooks.ensure_zarzakh_patrols_and_gate_guns)(ctx, solar_system_id).await;
}

/// Returns `true` when `method` is a strictly read-only inspection RPC allowed on a bound
/// simulated fitting inventory stub (`GH #1631`).
pub(crate) fn is_read_only_simulated_stub_method(method: &str) -> bool {
    matches!(
        method,
        "GetSelfInvItem"
            | "List"
            | "ListByFlags"
            | "GetAvailableTurretSlots"
            | "GetItemDescriptor"
    )
}

/// Typed rejection returned when a mutating or un-allowlisted RPC targets a read-only
/// simulated fitting inventory stub (`GH #1631`).
pub(crate) fn simulated_stub_read_only_err(stub_id: i64, method: &str) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "ReadOnlyInventory",
        format!("Simulated inventory {stub_id} is read-only ({method} is not permitted)"),
        eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
    )
}

/// Slow-work warning threshold (ms) for RPC handlers and `after_call` hooks (`#1087`).
pub const SLOW_RPC_THRESHOLD_MS: u64 = 100;

tokio::task_local! {
    static ACTIVE_RPC_CALL_ID: u64;
}

/// Explicit per-call options controlling [`ServerContext::dispatch_rpc_with_options`] (`#1434`, `#1583`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchOptions {
    /// Suppresses `quasar_gateway.on_session_changed` inside `dispatch_rpc_inner_with_options`.
    ///
    /// Used by `SafeLogoffTeardownGrace` read-only RPC dispatch (`#1434`) so a temporary cloned
    /// `SessionState` with `character_id = Some(grace_char_id)` never transiently re-attaches
    /// character tenancy on the live charsel `GatewaySubscriber` or drains `NoticeRoutingCache`.
    pub suppress_quasar_session_change: bool,
}

/// Runs `fut` with `call_id` bound for `rpc.slow` diagnostics.
pub async fn with_active_rpc_call_id<F, R>(call_id: u64, fut: F) -> R
where
    F: std::future::Future<Output = R>,
{
    ACTIVE_RPC_CALL_ID.scope(call_id, Box::pin(fut)).await
}

#[inline]
fn current_rpc_call_id() -> u64 {
    ACTIVE_RPC_CALL_ID.try_with(|id| *id).unwrap_or(0)
}

#[inline(never)]
pub fn box_fut<'a, F, Fut, T>(
    f: F,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T> + Send + 'a,
{
    Box::pin(f())
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dispatch_rpc_boxed<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    bound_id: Option<u64>,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
    caller_trace: Option<&'a str>,
    options: DispatchOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<PyRep, BridgeRpcError>> + Send + 'a>> {
    Box::pin(ctx.dispatch_rpc_with_options(
        session,
        service,
        bound_id,
        method,
        args,
        kwargs,
        caller_trace,
        options,
    ))
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn dispatch_rpc_inner_boxed<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    bound_id: Option<u64>,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
    caller_trace: Option<&'a str>,
    options: DispatchOptions,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<PyRep, BridgeRpcError>> + Send + 'a>> {
    Box::pin(ctx.dispatch_rpc_inner_with_options(
        session,
        service,
        bound_id,
        method,
        args,
        kwargs,
        caller_trace,
        options,
    ))
}

struct CatchUnwindFuture<F>(F);

impl<F: std::future::Future + Unpin> std::future::Future for CatchUnwindFuture<F> {
    type Output = Result<F::Output, Box<dyn std::any::Any + Send>>;
    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let inner = std::pin::Pin::into_inner(self);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::pin::Pin::new(&mut inner.0).poll(cx)
        })) {
            Ok(std::task::Poll::Ready(v)) => std::task::Poll::Ready(Ok(v)),
            Ok(std::task::Poll::Pending) => std::task::Poll::Pending,
            Err(e) => std::task::Poll::Ready(Err(e)),
        }
    }
}

fn format_panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected panic in RPC handler".to_string()
    }
}

pub(crate) fn append_unimplemented_rpc_log(
    session_id: u64,
    service: &str,
    method: &str,
    arg_count: usize,
    kwarg_keys: Vec<&str>,
    caller_trace: Option<&str>,
) {
    use std::io::Write;
    let _ = std::fs::create_dir_all("logs");
    let path = "logs/unimplemented_rpcs.jsonl";
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.len() >= MAX_UNIMPLEMENTED_LOG_BYTES {
            return;
        }
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let sanitized_trace: String = caller_trace
            .unwrap_or("unknown")
            .chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect();
        let record = serde_json::json!({
            "session_id": session_id,
            "service": service,
            "method": method,
            "arg_count": arg_count,
            "kwarg_keys": kwarg_keys,
            "caller_trace": sanitized_trace,
        });
        let _ = writeln!(file, "{record}");
    }
}

fn format_pyrep_summary(rep: &PyRep) -> String {
    match rep {
        PyRep::None => "None".to_string(),
        PyRep::Bool(b) => format!("Bool({b})"),
        PyRep::Integer(i) => format!("Int({i})"),
        PyRep::Real(f) => format!("Real({f:.2})"),
        PyRep::String(s) => format!("Str[{}]", s.len()),
        PyRep::List(l) => format!("List[{}]", l.len()),
        PyRep::Tuple(t) => format!("Tuple[{}]", t.len()),
        PyRep::Dict(d) => format!("Dict[{}]", d.len()),
        PyRep::Object { type_name, .. } => format!("Obj({type_name})"),
        _ => "PyRep".to_string(),
    }
}

impl ServerContext {
    /// Returns `true` when daily downtime is currently active in persisted DB state
    /// (`downtime_until_unix > now`).
    pub fn is_downtime_active_in_db(&self) -> bool {
        let now = self.now_unix();
        self.db.with_snapshot(|snap| {
            snap.cluster_and_runtime
                .cluster_downtime_state
                .downtime_until_unix
                .is_some_and(|until| now < until)
        })
    }

    fn parse_macho_bind_piggyback(
        arg: Option<&PyRep>,
    ) -> Result<Option<(&str, Vec<PyRep>, HashMap<String, PyRep>)>, BridgeRpcError> {
        let Some(PyRep::Tuple(call_tuple)) = arg else {
            return Ok(None);
        };
        if call_tuple.is_empty() {
            return Ok(None);
        }
        let sub_method = call_tuple.first().and_then(|m| m.as_str()).ok_or_else(|| {
            BridgeRpcError {
                code: "InvalidArgument".into(),
                message: "Piggybacked call in MachoBindObject requires string method name".into(),
                client_error: None,
            }
        })?;
        let sub_args: Vec<PyRep> = match call_tuple.get(1) {
            Some(PyRep::Tuple(items)) | Some(PyRep::List(items)) => items.clone(),
            _ => Vec::new(),
        };
        let mut sub_kwargs = HashMap::new();
        if let Some(PyRep::Dict(entries)) = call_tuple.get(2) {
            for (k, v) in entries {
                if let Some(ks) = k.as_str() {
                    sub_kwargs.insert(ks.to_owned(), v.clone());
                }
            }
        }
        Ok(Some((sub_method, sub_args, sub_kwargs)))
    }

    /// Dispatches an incoming RPC call `(service, bound_id, method, args, kwargs)` across the 12
    /// modular domain handlers, enforcing authentication and ownership checks.
    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_rpc(
        &self,
        session: &mut SessionState,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
        args: &[PyRep],
        kwargs: &HashMap<String, PyRep>,
        caller_trace: Option<&str>,
    ) -> Result<PyRep, BridgeRpcError> {
        self.dispatch_rpc_with_options(
            session,
            service,
            bound_id,
            method,
            args,
            kwargs,
            caller_trace,
            DispatchOptions::default(),
        )
        .await
    }

    /// Dispatches an incoming RPC call `(service, bound_id, method, args, kwargs)` with explicit
    /// per-call [`DispatchOptions`] (`#1434`, `#1583`).
    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_rpc_with_options(
        &self,
        session: &mut SessionState,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
        args: &[PyRep],
        kwargs: &HashMap<String, PyRep>,
        caller_trace: Option<&str>,
        options: DispatchOptions,
    ) -> Result<PyRep, BridgeRpcError> {
        let existing_scope = self.dispatch_scope();
        let is_outer_scope = existing_scope.is_none();
        if is_outer_scope {
            if let Err(rate_err) =
                self.enforce_session_rpc_rate_budget(session, service, bound_id, method)
            {
                return Err(rate_err);
            }
        }

        #[cfg(any(test, feature = "testkit"))]
        self.record_fixture_census_on_first_rpc(session, service, bound_id, method);

        let pre_sync_char_id = session.character_id;
        let pre_sync_loc = (
            session.solar_system_id,
            session.station_id,
            session.structure_id,
        );
        self.sync_session(session);
        let post_sync_loc = (
            session.solar_system_id,
            session.station_id,
            session.structure_id,
        );
        if pre_sync_loc.0.is_some() && post_sync_loc != pre_sync_loc {
            if let (Some(cid), Some(sys_id)) = (session.character_id, session.solar_system_id) {
                self.invalidate_bound_objects_for_session_transition(
                    cid,
                    sys_id,
                    session.station_id.or(session.structure_id),
                    "session_location_change",
                );
            }
        }
        if pre_sync_char_id.is_some() && session.character_id != pre_sync_char_id {
            self.purge_transition_grace_for_session(session.session_id);
        } else if pre_sync_char_id == session.character_id && session.character_id.is_some() {
            self.update_transition_departed_locations(
                session,
                pre_sync_loc.0,
                pre_sync_loc.1.or(pre_sync_loc.2),
                post_sync_loc.0,
                post_sync_loc.1.or(post_sync_loc.2),
            );
        }
        let pre_seq = session
            .character_id
            .map(|cid| self.latest_notification_seq_for_char(cid))
            .unwrap_or(0);
        let pre_session_notif_len = session.notifications.len();

        let prev_station_id = session.station_id;
        let initial_active_char_id = session.character_id;
        let pre_dispatch_user_id = session.user_id;
        let pre_dispatch_was_docked = session.station_id.is_some() || session.structure_id.is_some();
        let keepalive = if existing_scope.is_none() {
            let scope = std::sync::Arc::new(
                crate::router::cache_notifications::DispatchScope::new(
                    initial_active_char_id,
                    &*self.pending_notifications,
                    &self.notify_tx,
                ),
            );
            let scoped = self.with_dispatch_scope(std::sync::Arc::clone(&scope));
            Some((scope, scoped))
        } else {
            None
        };
        let (active_ctx, active_scope): (
            &ServerContext,
            &crate::router::cache_notifications::DispatchScope,
        ) = if let Some(outer_scope) = existing_scope {
            if outer_scope.active_char_id().is_none() && initial_active_char_id.is_some() {
                outer_scope.set_active_char_id(initial_active_char_id);
            }
            (self, outer_scope)
        } else {
            let (s, c) = keepalive.as_ref().expect("keepalive");
            (c, s.as_ref())
        };
        let start_time = std::time::Instant::now();
        let (res, tx_poisoned) = Box::pin(async {
            let mut res = match CatchUnwindFuture(dispatch_rpc_inner_boxed(
                active_ctx,
                session,
                service,
                bound_id,
                method,
                args,
                kwargs,
                caller_trace,
                options,
            ))
            .await
            {
                Ok(r) => r,
                Err(panic_payload) => {
                    let panic_msg = format_panic_payload(panic_payload.as_ref());
                    warn!(
                        session_id = session.session_id,
                        service,
                        method,
                        panic_msg = %panic_msg,
                        "Caught panic in RPC handler; converting to ErrorResponse (ORD-2)"
                    );
                    Err(BridgeRpcError {
                        code: "InternalError".into(),
                        message: format!(
                            "RPC handler panicked in {service}.{method}: {panic_msg}"
                        ),
                        client_error: None,
                    })
                }
            };

            if res.is_ok()
                && eve_db::DispatchTxScope::check_tx_poisoned(active_scope).is_none()
                && matches!(
                    service,
                    "stationSvc" | "ship" | "structureDocking" | "beyonce"
                )
            {
                if let Some(cid) = session.character_id {
                    let guest_row = || {
                        active_ctx.db.with_snapshot(|snap| {
                            let c = snap.characters.get(&cid);
                            PyRep::Tuple(vec![
                                PyRep::Integer(cid),
                                c.map(|c| PyRep::Integer(c.corporation_id))
                                    .unwrap_or(PyRep::None),
                                c.and_then(|c| c.alliance_id)
                                    .map(PyRep::Integer)
                                    .unwrap_or(PyRep::None),
                                c.and_then(|c| c.war_faction_id)
                                    .map(PyRep::Integer)
                                    .unwrap_or(PyRep::None),
                            ])
                        })
                    };
                    if method == "Undock" {
                        if let Some(st_id) =
                            prev_station_id.filter(|_| session.station_id.is_none())
                        {
                            let row = guest_row();
                            for (peer_cid, _) in active_ctx.resolve_notification_recipients(
                                &crate::router::NotificationTarget::Station(st_id),
                            ) {
                                if peer_cid != cid {
                                    active_ctx.notify(
                                        crate::router::NotificationTarget::Character(peer_cid),
                                        "OnCharNoLongerInStation",
                                        "charid",
                                        vec![row.clone()],
                                    );
                                }
                            }
                        }
                    } else if matches!(method, "Dock" | "CmdDock") {
                        if let Some(st_id) =
                            session.station_id.filter(|_| prev_station_id.is_none())
                        {
                            let row = guest_row();
                            for (peer_cid, _) in active_ctx.resolve_notification_recipients(
                                &crate::router::NotificationTarget::Station(st_id),
                            ) {
                                if peer_cid != cid {
                                    active_ctx.notify(
                                        crate::router::NotificationTarget::Character(peer_cid),
                                        "OnCharNowInStation",
                                        "charid",
                                        vec![row.clone()],
                                    );
                                }
                            }
                        }
                        dispatch_social_helpers::execute_pending_auto_kicks_for_docked_char(
                            active_ctx, session, cid,
                        );
                    }
                }
            } else if res.is_ok()
                && eve_db::DispatchTxScope::check_tx_poisoned(active_scope).is_none()
                && matches!(method, "Dock" | "CmdDock")
            {
                if let Some(cid) = session.character_id {
                    dispatch_social_helpers::execute_pending_auto_kicks_for_docked_char(
                        active_ctx, session, cid,
                    );
                }
            }

            let mut tx_poisoned = false;
            if is_outer_scope {
                if let Some((code, msg)) = active_scope.take_tx_error() {
                    tx_poisoned = true;
                    let preserve_existing_err = matches!(
                        &res,
                        Err(e) if matches!(
                            e.code.as_str(),
                            "PersistenceFailure"
                                | "DatabasePersistenceError"
                                | "ValidationError"
                        )
                    );
                    if !preserve_existing_err {
                        res = Err(BridgeRpcError {
                            code,
                            message: msg,
                            client_error: None,
                        });
                    }
                }
            } else if eve_db::DispatchTxScope::check_tx_poisoned(active_scope).is_some() {
                tx_poisoned = true;
            }
            if matches!(
                &res,
                Err(e) if matches!(
                    e.code.as_str(),
                    "PersistenceFailure"
                        | "DatabasePersistenceError"
                        | "ValidationError"
                        | "InternalError"
                )
            ) {
                tx_poisoned = true;
            }

            if tx_poisoned {
                if is_outer_scope {
                    active_scope.discard_staged_notifications();
                }
                session.notifications.truncate(pre_session_notif_len);
            } else if is_outer_scope {
                active_scope.set_active_char_id(session.character_id);
                crate::router::cache_notifications::flush_staged_dispatch_notifications(
                    Some(active_scope),
                    &*active_ctx.pending_notifications,
                    &active_ctx.notify_tx,
                );
            }

            (res, tx_poisoned)
        })
        .await;
        let duration = start_time.elapsed();
        let resolved_service =
            bound_id.and_then(|bid| self.owned_bound_service_for_metrics(session, bid));
        let metric_service = resolved_service.as_deref().unwrap_or(service);
        let genuine_bootstrap_transition = match (metric_service, method) {
            ("authentication", "Login") => {
                session.user_id.is_some() && pre_dispatch_user_id != session.user_id
            }
            ("charUnboundMgr", "SelectCharacterID") => {
                session.character_id.is_some() && initial_active_char_id != session.character_id
            }
            ("stationSvc", "Undock") | ("structureDocking", "Undock") | ("ship", "Undock") => {
                pre_dispatch_was_docked
                    && session.station_id.is_none()
                    && session.structure_id.is_none()
            }
            _ => false,
        };
        if is_outer_scope && !tx_poisoned && res.is_ok() && genuine_bootstrap_transition {
            self.grant_session_bootstrap_burst(session.session_id);
        }
        let track_individual =
            self.should_track_rpc_latency_individually(session, metric_service, method, &res);
        self.flight_recorder.record_rpc_latency_classified(
            metric_service,
            method,
            track_individual,
            duration,
        );
        if duration > std::time::Duration::from_millis(crate::flight_recorder::PACKET_PERF_WARN_THRESHOLD_MS)
        {
            let arg_size = crate::flight_recorder::encoded_args_byte_size(args, kwargs);
            let (perf_service, perf_method) = if track_individual {
                (metric_service, method)
            } else {
                (
                    crate::flight_recorder::UNKNOWN_RPC_LABEL,
                    crate::flight_recorder::UNKNOWN_RPC_LABEL,
                )
            };
            let is_bootstrap = matches!(
                (perf_service, perf_method),
                ("charUnboundMgr", "SelectCharacterID")
                    | ("charUnboundMgr", "GetCharacterInfo")
                    | ("character", "GetCharacterSelectionInfo")
                    | ("stationSvc", "Undock")
                    | ("structureDocking", "Undock")
                    | ("ship", "Undock")
                    | ("beyonce", "MachoBindObject")
                    | ("beyonce", "GetFormations")
                    | ("beyonce", "UpdateStateRequest")
            );
            tracing::warn!(
                target: "packet_perf",
                service = %perf_service,
                method = %perf_method,
                arg_size,
                duration_ms = duration.as_millis() as u64,
                session_id = session.session_id,
                bootstrap = is_bootstrap,
                "[PacketPerf] slow RPC handler"
            );
            self.flight_recorder.record_packet_perf_warning(
                session.session_id,
                perf_service,
                perf_method,
                arg_size,
                duration,
                is_bootstrap,
            );
        }
        let call_id = current_rpc_call_id();
        let handler_ms = duration.as_millis() as u64;
        if handler_ms >= SLOW_RPC_THRESHOLD_MS {
            warn!(
                target: "rpc.slow",
                service,
                method,
                call_id,
                ms = handler_ms,
                "RPC handler exceeded slow-work threshold"
            );
        }

        let status_desc = match &res {
            Ok(rep) => format!("Ok({})", format_pyrep_summary(rep)),
            Err(e) => format!("Err({}: {})", e.code, e.message),
        };
        self.flight_recorder.record(
            session.session_id,
            service,
            bound_id,
            method,
            args,
            kwargs,
            duration,
            &status_desc,
        );

        let after_call_start = std::time::Instant::now();

        if !tx_poisoned {
            if initial_active_char_id.is_some() && session.character_id != initial_active_char_id {
                self.purge_transition_grace_for_session(session.session_id);
            }
            if let Some(cid) = session.character_id {
                let post_rpc_loc = (
                    session.solar_system_id,
                    session.station_id,
                    session.structure_id,
                );
                if res.is_ok() && session.character_id == initial_active_char_id {
                    self.update_transition_departed_locations(
                        session,
                        post_sync_loc.0,
                        post_sync_loc.1.or(post_sync_loc.2),
                        post_rpc_loc.0,
                        post_rpc_loc.1.or(post_rpc_loc.2),
                    );
                }
                let is_undock_rpc = matches!(
                    (metric_service, method),
                    ("stationSvc" | "structureDocking" | "ship", "Undock")
                );
                if res.is_ok()
                    && !is_undock_rpc
                    && post_sync_loc.0.is_some()
                    && post_rpc_loc != post_sync_loc
                {
                    if let Some(sys_id) = session.solar_system_id {
                        self.invalidate_bound_objects_for_session_transition(
                            cid,
                            sys_id,
                            session.station_id.or(session.structure_id),
                            "session_location_change",
                        );
                    }
                }
                if !session.live_notify_listener {
                    if let Some(notifs) = self.pending_notifications.read().ok().and_then(|q| {
                        q.get(&cid).map(|v| {
                            v.iter()
                                .filter(|n| n.seq_id > pre_seq)
                                .cloned()
                                .collect::<Vec<_>>()
                        })
                    }) {
                        for notif in notifs {
                            session.push_notification(notif.event, notif.args);
                        }
                    }
                }
            }
        }

        let after_call_ms = after_call_start.elapsed().as_millis() as u64;
        if after_call_ms >= SLOW_RPC_THRESHOLD_MS {
            warn!(
                target: "rpc.slow",
                service,
                method,
                call_id,
                hook = "after_call",
                ms = after_call_ms,
                "RPC after_call hooks exceeded slow-work threshold"
            );
        }

        res
    }

    /// Internal, test/admin, and Quasar gateway services implemented outside `rpc_service_catalog.json`.
    const INTERNAL_LATENCY_TRACKED_SERVICES: &'static [&'static str] = &[
        "cluster",
        "contractMgr",
        "fleetSvc",
        "harness",
        "incursion",
        "officeManager",
        "ownerGroupManager",
        "publicGatewaySvc",
        "scanSvc",
        "sovHubSvc",
        "structureProfiles",
        "timeControl",
    ];

    pub(crate) fn owned_bound_service_for_metrics(
        &self,
        session: &SessionState,
        bound_id: u64,
    ) -> Option<String> {
        self.bound_objects
            .read()
            .ok()
            .and_then(|m| {
                m.get(&bound_id)
                    .filter(|e| {
                        e.session_id == session.session_id && Some(e.user_id) == session.user_id
                    })
                    .map(|e| e.service.clone())
            })
            .or_else(|| self.transition_grace_service_for_bound_id(session, bound_id))
    }

    pub fn has_bound_service(&self, session_id: u64, service: &str) -> bool {
        self.bound_objects
            .read()
            .ok()
            .is_some_and(|m| {
                m.values()
                    .any(|e| e.session_id == session_id && e.service == service)
            })
    }

    fn is_trackable_latency_service(&self, effective_service: &str) -> bool {
        self.cataloged_services.contains(effective_service)
            || Self::INTERNAL_LATENCY_TRACKED_SERVICES.contains(&effective_service)
    }

    /// Resolves the compiled [`RpcAccess`] mode (`Read` or `Write`) for `(service, bound_id, method)`
    /// in `session`, matching `dispatch_rpc_inner` routing (`#1194`).
    pub fn lookup_rpc_access_for_session(
        &self,
        session: &SessionState,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
    ) -> Option<crate::router::rpc_registry::RpcAccess> {
        let resolved_service =
            bound_id.and_then(|bid| self.owned_bound_service_for_metrics(session, bid));
        let effective_service = resolved_service.as_deref().unwrap_or(service);
        let lookup_service = if method == "ClientHasReleasedTheseObjects"
            && bound_id.is_none()
            && (effective_service == "machoNet" || session.user_id.is_some())
        {
            "machoNet"
        } else {
            effective_service
        };
        self.rpc_registry
            .lookup(lookup_service, method)
            .map(|entry| entry.access)
    }

    pub fn require_senior_gm_role(
        session: &SessionState,
        service: &str,
        method: &str,
    ) -> Result<(), BridgeRpcError> {
        let required_mask = eve_machonet::service_roles::ROLE_SENIOR_GM_MASK;
        if !session.has_senior_gm_role() {
            return Err(Self::insufficient_role_error(
                required_mask,
                session.role,
                service,
                method,
                "ROLE_GMH, ROLE_GML, ROLE_GMS, or ROLE_ADMIN",
            ));
        }
        Ok(())
    }

    fn insufficient_role_error(
        required_role_mask: u64,
        actual_role_mask: u64,
        service: &str,
        method: &str,
        requirement: &str,
    ) -> BridgeRpcError {
        BridgeRpcError::insufficient_role(
            required_role_mask,
            actual_role_mask,
            format!("{service}.{method}"),
            format!(
                "UserError: GM_InsufficientRole: {service}.{method} requires {requirement}"
            ),
        )
    }

    fn extract_moniker_object_id(args: &[PyRep], rpc_name: &str) -> Result<i64, BridgeRpcError> {
        match args.first() {
            Some(PyRep::Integer(id)) => Ok(*id),
            Some(PyRep::String(s)) | Some(PyRep::Token(s)) if !s.is_empty() => Ok(s
                .bytes()
                .fold(1_000i64, |acc, b| {
                    acc.wrapping_mul(31).wrapping_add(b as i64)
                })
                .saturating_abs()
                .max(1)),
            Some(PyRep::Tuple(items)) => {
                if let Some(id) = items.first().and_then(|v| v.as_i64()) {
                    Ok(id)
                } else if let Some(s) = items
                    .first()
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                {
                    Ok(s.bytes()
                        .fold(1_000i64, |acc, b| {
                            acc.wrapping_mul(31).wrapping_add(b as i64)
                        })
                        .saturating_abs()
                        .max(1))
                } else {
                    Err(BridgeRpcError {
                        code: "InvalidArgument".into(),
                        message: format!("{rpc_name} bind tuple missing objectID"),
                        client_error: None,
                    })
                }
            }
            _ => Err(BridgeRpcError {
                code: "InvalidArgument".into(),
                message: format!(
                    "{rpc_name} requires an explicit integer or string objectID"
                ),
                client_error: None,
            }),
        }
    }

    /// Returns `true` for bootstrap RPCs expected during login/character-select/undock bursts.
    pub(crate) fn is_bootstrap_burst_rpc(service: &str, method: &str) -> bool {
        matches!(
            (service, method),
            ("authentication", "Logout" | "Ping")
                | (
                    "machoNet",
                    "GetTime"
                        | "GetGlobalConfig"
                        | "GetServiceInfo"
                        | "NoBlock"
                        | "ClientHasReleasedTheseObjects"
                        | "MachoBindObject"
                )
                | ("cache", "Rowset" | "Setting" | "GetServerVersionAndBuild")
                | ("objectCaching", "GetCachableObject")
                | ("charUnboundMgr", "GetCharactersToSelect" | "GetCharacterInfo")
                | (
                    "character",
                    "GetCharacterSelectionInfo" | "GetCharacterToSelect"
                )
                | (
                    "config",
                    "GetBlackListedPlanets"
                        | "GetOldStationData"
                        | "GetMultiOwnersEx"
                        | "GetLocationsEx"
                        | "GetMultiLocationsEx"
                        | "GetMultiAllianceShortNamesEx"
                        | "GetMultiCorpTickerNamesEx"
                        | "GetStationSolarSystemsByOwner"
                )
                | (
                    "stationSvc",
                    "Undock" | "GetStation" | "GetSolarSystem" | "GetGuests"
                )
                | ("structureDocking", "Undock")
                | (
                    "beyonce",
                    "MachoBindObject" | "GetFormations" | "UpdateStateRequest"
                )
                | (
                    "dogmaIM",
                    "MachoBindObject" | "GetAllInfo" | "GetDynamicItemAttributes"
                )
                | (
                    "skillMgr2",
                    "MachoBindObject" | "GetSkills" | "GetSkillQueueAndFreePoints"
                )
                | ("invbroker", "MachoBindObject" | "List")
                | (
                    "ship",
                    "Undock" | "MachoBindObject" | "GetShipConfiguration"
                )
                | ("publicGatewaySvc", "MachoBindObject")
        )
    }

    fn enforce_session_rpc_rate_budget(
        &self,
        session: &SessionState,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
    ) -> Result<(), BridgeRpcError> {
        if self.is_gm_ops_enabled() && session.has_gm_role() {
            return Ok(());
        }
        let resolved_service =
            bound_id.and_then(|bid| self.owned_bound_service_for_metrics(session, bid));
        let effective_service = resolved_service.as_deref().unwrap_or(service);
        let is_bootstrap = Self::is_bootstrap_burst_rpc(effective_service, method);
        if self.try_consume_rpc_token_at(
            session.session_id,
            std::time::Instant::now(),
            is_bootstrap,
        ) {
            return Ok(());
        }
        self.flight_recorder.record_rpc_latency_classified(
            effective_service,
            method,
            false,
            std::time::Duration::ZERO,
        );
        Err(BridgeRpcError {
            code: "RateLimited".into(),
            message: format!(
                "Per-session RPC rate budget exceeded for {effective_service}.{method}"
            ),
            client_error: None,
        })
    }

    /// Returns `true` only when `(effective_service, method)` represents a matched/known RPC
    /// eligible for its own latency bucket rather than collapsing into `<unknown>`.
    fn should_track_rpc_latency_individually(
        &self,
        session: &SessionState,
        effective_service: &str,
        method: &str,
        res: &Result<PyRep, BridgeRpcError>,
    ) -> bool {
        if let Err(err) = res {
            if matches!(
                err.code.as_str(),
                "UnimplementedRPC"
                    | "RateLimited"
                    | "Unauthorized"
                    | "AuthenticationRequired"
                    | "AuthenticationFailed"
                    | "InvalidLoginArguments"
                    | "CharacterNotSelected"
                    | "InsufficientRole"
                    | "ClusterShuttingDown"
                    | "UserBanned"
                    | "AccountSuspended"
                    | "MultiLoginBlocked"
                    | "SessionKicked"
                    | "InvalidBoundObject"
                    | "BindAuthorizationDenied"
                    | super::binding::ERR_BOUND_OWNERSHIP
                    | "FeatureDisabled"
                    | "UnknownQuasarDomain"
            ) {
                return false;
            }
        }
        if !self.is_trackable_latency_service(effective_service) {
            return false;
        }
        if !session.is_authenticated() {
            return res.is_ok()
                && self
                    .rpc_registry
                    .lookup(effective_service, method)
                    .is_some_and(|e| {
                        e.caller == crate::router::rpc_registry::RpcCallerClass::PreAuth
                    })
                && !matches!(
                    (effective_service, method),
                    ("machoNet", "ClientHasReleasedTheseObjects" | "GetGlobalConfig")
                );
        }
        if method == "MachoBindObject" {
            return res.is_ok();
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_rpc_inner(
        &self,
        session: &mut SessionState,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
        args: &[PyRep],
        kwargs: &HashMap<String, PyRep>,
        caller_trace: Option<&str>,
    ) -> Result<PyRep, BridgeRpcError> {
        self.dispatch_rpc_inner_with_options(
            session,
            service,
            bound_id,
            method,
            args,
            kwargs,
            caller_trace,
            DispatchOptions::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn dispatch_rpc_inner_with_options(
        &self,
        session: &mut SessionState,
        service: &str,
        bound_id: Option<u64>,
        method: &str,
        args: &[PyRep],
        kwargs: &HashMap<String, PyRep>,
        caller_trace: Option<&str>,
        options: DispatchOptions,
    ) -> Result<PyRep, BridgeRpcError> {
        info!(
            session_id = session.session_id,
            user_id = ?session.user_id,
            char_id = ?session.character_id,
            service,
            ?bound_id,
            method,
            "Dispatching RPC call"
        );

        // Enforce session revocation (ban, kick, or multi-login displacement) on EVERY call
        // except un-bound authentication.Login/Logout/Ping (`R35-P1-3`, `R36-P1-3`).
        let is_exempt_auth_call = bound_id.is_none()
            && service == "authentication"
            && matches!(method, "Login" | "Logout" | "Ping");
        let is_multi_login_blocker_call =
            bound_id.is_none() && service == "multiLoginBlocker" && matches!(method, "Login");
        let is_exempt_petitioner_call =
            bound_id.is_none() && service == "petitioner" && matches!(method, "MayPetition");

        if !is_exempt_auth_call
            && !is_exempt_petitioner_call
            && !session.has_gm_role()
            && (self.is_shutting_down() || self.is_downtime_active_in_db())
        {
            self.release_session_bindings(session.session_id);
            self.clear_pending_structure_view_outside_set_state_for_session(session.session_id);
            self.quasar_gateway.unsubscribe_session(session.session_id);
            if let Some(uid) = session.user_id {
                let _ = self.db.release_online_lock(uid, session.session_id);
            }
            if let Some(cid) = session.character_id {
                self.logoff_character_sync(cid, Some(session));
            }
            self.disconnect_session(
                session.session_id,
                "ClusterShuttingDown",
                "Cluster is undergoing scheduled daily downtime",
            );
            session.user_id = None;
            session.role = 0;
            session.clear_character();
            return Err(BridgeRpcError {
                code: "ClusterShuttingDown".into(),
                message: "Cluster is undergoing scheduled daily downtime; non-GM gameplay RPCs are rejected".into(),
                client_error: None,
            });
        }

        if !is_exempt_auth_call && !is_exempt_petitioner_call {
            if let Some(uid) = session.user_id {
                if let Some(revocation) =
                    self.db
                        .check_session_revoked_reason(uid, session.session_id, self.now_unix())
                {
                    self.release_session_bindings(session.session_id);
                    self.clear_pending_structure_view_outside_set_state_for_session(
                        session.session_id,
                    );
                    self.quasar_gateway.unsubscribe_session(session.session_id);
                    if revocation.is_multi_login_blocked() {
                        if !is_multi_login_blocker_call {
                            return Err(BridgeRpcError {
                                code: revocation.code().into(),
                                message: revocation.message(),
                                client_error: None,
                            });
                        }
                    } else {
                        let _ = self.db.release_online_lock(uid, session.session_id);
                        if let Some(cid) = session.character_id {
                            if !self.is_character_online(cid, uid)
                                && !has_active_disconnected_ship(&self.db, cid)
                            {
                                self.logoff_character_sync(cid, Some(session));
                            } else {
                                crate::quasar_gateway::isolate_side_effect(
                                    "dispatch.disconnect.pause_milestone_playtime",
                                    || {
                                        dispatch_social_helpers::pause_milestone_playtime(
                                            &self.db,
                                            cid,
                                            self.now_unix(),
                                        );
                                    },
                                );
                            }
                        }
                        session.user_id = None;
                        session.role = 0;
                        session.clear_character();
                        return Err(BridgeRpcError {
                            code: revocation.code().into(),
                            message: revocation.message(),
                            client_error: None,
                        });
                    }
                }
            }
        }

        // Synchronize active character's ship/station/structure/solar-system state from DB
        if let Some(cid) = session.character_id {
            dispatch_social_helpers::sync_session_fleet(self, session, cid);
            if let Ok(ch) = self.db.get_character(cid) {
                crate::router::apply_session_from_character(session, &ch, None, Some(&self.sde));
            }
        }
        let now_unix = self.now_unix();
        if !options.suppress_quasar_session_change {
            let _ = self.quasar_gateway.on_session_changed(session, now_unix);
        }

        let bound_entry = if let Some(bid) = bound_id {
            match self.verify_bound_object(session, bid) {
                Ok(entry) => Some(entry),
                Err(err) if err.code == "InvalidBoundObject" => {
                    match self.resolve_late_call_with_policy(session, bid, method, args, kwargs) {
                        crate::router::binding::LateCallResolution::DispatchWithBinding(entry) => {
                            tracing::debug!(
                                session_id = session.session_id,
                                char_id = ?session.character_id,
                                bound_id = bid,
                                object_id = entry.object_id,
                                service = %entry.service,
                                method,
                                "Dispatching late RPC via scene-epoch policy (#1146, #1150, #1190)"
                            );
                            Some(entry)
                        }
                        crate::router::binding::LateCallResolution::RespondImmediate(rep) => {
                            return Ok(rep);
                        }
                        crate::router::binding::LateCallResolution::RejectStale => return Err(err),
                    }
                }
                Err(err) => return Err(err),
            }
        } else {
            None
        };

        if let Some(entry) = bound_entry.as_ref() {
            if entry.service == "invbroker"
                && entry.is_simulated_stub
                && !is_read_only_simulated_stub_method(method)
            {
                return Err(simulated_stub_read_only_err(entry.object_id, method));
            }
        }

        let effective_service = bound_entry
            .as_ref()
            .map(|b| b.service.as_str())
            .unwrap_or(service);

        let (enable_living_world, enable_quasar_gateway) = {
            let flags = self.feature_flags.read().unwrap_or_else(|e| e.into_inner());
            (flags.enable_living_world, flags.enable_quasar_gateway)
        };
        if effective_service == "taleMgr" && !enable_living_world {
            return Err(BridgeRpcError {
                // rpc-lint: allow "FeatureDisabled" is an error code, not a taleMgr method
                code: "FeatureDisabled".into(),
                message: "Living World Director (taleMgr) is disabled in evomu.toml feature_flags"
                    .into(),
                client_error: None,
            });
        }

        if effective_service == "publicGatewaySvc" && !enable_quasar_gateway {
            return Err(BridgeRpcError {
                // rpc-lint: allow "FeatureDisabled" is an error code, not a publicGatewaySvc method
                code: "FeatureDisabled".into(),
                message: "Quasar publicGatewaySvc is disabled in evomu.toml feature_flags".into(),
                client_error: None,
            });
        }

        // Route unbound `ClientHasReleasedTheseObjects` through the `machoNet` table entry
        // regardless of the wire service name (`#1194`), while keeping unauthenticated
        // non-`machoNet` calls gated by `require_auth` below (`#1350`).
        let lookup_service = if method == "ClientHasReleasedTheseObjects"
            && bound_id.is_none()
            && (effective_service == "machoNet" || session.user_id.is_some())
        {
            "machoNet"
        } else {
            effective_service
        };

        // Single table lookup driving PreAuth/Account/Character/QA/GM/SeniorGm gates and downstream handler dispatch (`#1194`).
        let entry_opt = self.rpc_registry.lookup(lookup_service, method).copied();

        // Framed Quasar gateway requests carry wire-encoded protobuf envelopes that return
        // structured EvePublicResponse STATUS_UNAUTHORIZED (401) rather than MachoNet exceptions;
        // empty/non-framed calls and notice/event RPCs remain hard-gated by require_auth.
        let is_framed_quasar_request = effective_service == "publicGatewaySvc"
            && matches!(method, "SendRequest" | "Send")
            && matches!(
                args.iter().next().or_else(|| kwargs.get("request")),
                Some(PyRep::Bytes(_) | PyRep::Buffer(_))
            );
        if session.user_id.is_none()
            && !entry_opt
                .is_some_and(|e| e.caller == crate::router::rpc_registry::RpcCallerClass::PreAuth)
            && !is_framed_quasar_request
        {
            let _ = Self::require_auth(session)?;
        }

        if let Some(entry) = entry_opt {
            use crate::router::rpc_registry::RpcCallerClass;
            match entry.caller {
                RpcCallerClass::PreAuth | RpcCallerClass::Account => {}
                RpcCallerClass::Character => {
                    let _ = Self::require_character(session)?;
                }
                RpcCallerClass::SeniorGm => {
                    let _ = Self::require_auth(session)?;
                    Self::require_senior_gm_role(session, effective_service, method)?;
                }
                RpcCallerClass::Gm => {
                    let _ = Self::require_auth(session)?;
                    const SLASH_SUBROLE_MASK: u64 = eve_machonet::service_roles::ROLE_QA
                        | eve_machonet::service_roles::ROLE_SPAWN
                        | eve_machonet::service_roles::ROLE_ROLEADMIN;
                    let slash_subrole =
                        effective_service == "slash" && (session.role & SLASH_SUBROLE_MASK) != 0;
                    // V24.01 `svc_slash.FetchRemoteCommandList` calls `slash.SlashCmd("/")` for all
                    // `/localdevtools` sessions; denying it with `InsufficientRole` triggers `eval()`
                    // failure and a modal error popup, whereas `SlashError` `"Commands: []"` hides
                    // privileged commands cleanly without exposing any GM command names.
                    let slash_fetch_command_list = matches!(
                        (effective_service, method),
                        ("slash", "SlashCmd")
                    ) && args
                        .first()
                        .and_then(|a| a.as_str())
                        .map(str::trim)
                        == Some("/");
                    if !session.has_gm_role() && !slash_subrole && !slash_fetch_command_list {
                        let required_mask = if effective_service == "slash" {
                            eve_machonet::service_roles::ROLE_GM_MASK | SLASH_SUBROLE_MASK
                        } else {
                            eve_machonet::service_roles::ROLE_GM_MASK
                        };
                        return Err(Self::insufficient_role_error(
                            required_mask,
                            session.role,
                            effective_service,
                            method,
                            "a V24.01 GM/Admin service role bitmask",
                        ));
                    }
                }
                RpcCallerClass::Qa => {
                    let _ = Self::require_auth(session)?;
                    let required_mask = eve_machonet::service_roles::ROLE_GM_MASK
                        | eve_machonet::service_roles::ROLE_QA;
                    if (session.role & required_mask) == 0 {
                        return Err(Self::insufficient_role_error(
                            required_mask,
                            session.role,
                            effective_service,
                            method,
                            "a V24.01 GM/QA/Admin service role bitmask",
                        ));
                    }
                }
            }
            use crate::router::rpc_registry::RpcSceneClass;
            match entry.scene {
                RpcSceneClass::Any => {}
                RpcSceneClass::Docked => {
                    let _ = Self::require_character(session)?;
                    let _ = self.require_docked_scene(session)?;
                }
                RpcSceneClass::InSpace => {
                    let _ = Self::require_character(session)?;
                    self.require_in_space_scene(session)?;
                }
            }
        }

        // Handle universal `MachoResolveObject` moniker node lookup (`carbon/common/script/net/moniker.pyj`)
        if method == "MachoResolveObject" {
            if matches!(effective_service, "keeper" | "tourneyMgr" | "planetMgr") {
                let (_, char_id) = Self::require_character(session)?;
                let obj_id = Self::extract_moniker_object_id(args, "MachoResolveObject")?;
                if !crate::router::binding_auth::authorize_service_binding(
                    self,
                    session,
                    char_id,
                    effective_service,
                    obj_id,
                ) {
                    const ERR_BIND_AUTH_DENIED: &str = "BindAuthorizationDenied";
                    return Err(BridgeRpcError {
                        code: ERR_BIND_AUTH_DENIED.into(),
                        message: format!(
                            "MachoResolveObject denied for {effective_service}({obj_id})"
                        ),
                        client_error: None,
                    });
                }
            } else {
                let _ = Self::require_auth(session)?;
            }
            return Ok(PyRep::Integer(eve_machonet::MACHO_PROXY_NODE_ID as i64));
        }

        // Handle universal `MachoBindObject` + optional piggybacked RPC call
        if method == "MachoBindObject" {
            if effective_service != "populationCap" {
                let _ = Self::require_character(session)?;
            } else {
                let _ = Self::require_auth(session)?;
            }
            let obj_id = Self::extract_moniker_object_id(args, "MachoBindObject")?;
            let parsed_piggyback = Self::parse_macho_bind_piggyback(args.get(1));
            let (bid, bound_in_map) = match self.bind_object(session, effective_service, obj_id) {
                Ok(bid) => (bid, true),
                Err(err) if err.code == "BindAuthorizationDenied" => {
                    let grace_bid = match &parsed_piggyback {
                        Ok(Some((sub_method, sub_args, sub_kwargs))) => self
                            .allocate_late_call_grace_binding(
                                session,
                                effective_service,
                                obj_id,
                                sub_method,
                                sub_args,
                                sub_kwargs,
                            ),
                        _ => None,
                    };
                    if let Some(grace_bid) = grace_bid {
                        (grace_bid, false)
                    } else {
                        return Err(err);
                    }
                }
                Err(err) => return Err(err),
            };
            if effective_service == "beyonce" {
                let requested_sys = u32::try_from(obj_id)
                    .ok()
                    .filter(|&id| self.sde.solar_systems.contains_key(&id));
                if let Some(sys_id) = session.solar_system_id {
                    if requested_sys.is_none_or(|req_id| req_id == sys_id) {
                        ensure_zarzakh_patrols_and_gate_guns_via_hook(self, sys_id).await;
                    }
                }
                let has_piggybacked_update_state = matches!(
                    args.get(1),
                    Some(PyRep::Tuple(call_tuple))
                        if call_tuple.first().and_then(|m| m.as_str()) == Some("UpdateStateRequest")
                );
                if !has_piggybacked_update_state && session.station_id.is_none() {
                    if let (Some(cid), Some(sys_id)) =
                        (session.character_id, session.solar_system_id)
                    {
                        if !self.is_space_ballpark_bootstrapped(session.session_id, cid, sys_id) {
                            self.dispatch_implicit_beyonce_update_state(session, cid).await;
                        }
                    }
                }
            }

            let call_result = match parsed_piggyback {
                Err(err) => Err(err),
                Ok(None) => Ok(PyRep::None),
                Ok(Some((sub_method, sub_args, sub_kwargs))) => {
                    dispatch_rpc_boxed(
                        self,
                        session,
                        effective_service,
                        Some(bid),
                        sub_method,
                        &sub_args,
                        &sub_kwargs,
                        caller_trace,
                        options,
                    )
                    .await
                }
            };
            let call_result = match call_result {
                Ok(rep) => rep,
                Err(err) => {
                    if bound_in_map {
                        self.remove_bound_object_without_notify(session.session_id, bid);
                    } else {
                        self.purge_transition_grace_entry(session.session_id, bid);
                    }
                    return Err(err);
                }
            };

            // `ObjectCall.GetObjectID` (`carbon/common/script/net/ObjectCallGPCS.pyj`) marshals
            // bound objects as `SubStruct(SubStream((f"N={nodeID}:{boundID}", refID)))`.
            let oid_rep = self.bound_object_rep(bid, caller_trace);
            return Ok(PyRep::Tuple(vec![oid_rep, call_result]));
        }

        if let Some(entry) = entry_opt {
            if entry.access == crate::router::rpc_registry::RpcAccess::Write {
                self.wait_in_space_post_unlock_barrier(session).await;
            }
            use crate::router::rpc_registry::RpcDispatchHandler;
            let registry_res = match entry.handler {
                RpcDispatchHandler::Sync(f) => {
                    f(self, session, effective_service, method, args, kwargs)
                }
                RpcDispatchHandler::SyncReadOnlySession(f) => {
                    f(self, session, effective_service, method, args, kwargs)
                }
                RpcDispatchHandler::SyncNoKwargs(f) => {
                    f(self, session, effective_service, method, args)
                }
                RpcDispatchHandler::SyncNoService(f) => f(self, session, method, args, kwargs),
                RpcDispatchHandler::SyncCallerTrace(f) => {
                    f(self, session, effective_service, method, args, kwargs, caller_trace)
                }
                RpcDispatchHandler::Async(f) => {
                    f(self, session, effective_service, method, args, kwargs).await
                }
                RpcDispatchHandler::BoundAsync(f) => {
                    f(
                        self,
                        session,
                        bound_entry.as_ref(),
                        effective_service,
                        method,
                        args,
                        kwargs,
                    )
                    .await
                }
                RpcDispatchHandler::BoundSync(f) => f(
                    self,
                    session,
                    bound_entry.as_ref(),
                    effective_service,
                    method,
                    args,
                ),
            };
            let result = match registry_res {
                Some(res) => res,
                None => {
                    debug_assert!(
                        false,
                        "registered RPC handler for {effective_service}.{method} returned None"
                    );
                    self.unimplemented_rpc_error(
                        session,
                        effective_service,
                        method,
                        args,
                        kwargs,
                        caller_trace,
                    )
                }
            };
            let result = self.service_layers.apply_rpc_fault_policy(
                effective_service,
                method,
                result,
            );
            return result;
        }

        self.unimplemented_rpc_error(session, effective_service, method, args, kwargs, caller_trace)
    }

    /// Invokes `beyonce.UpdateStateRequest` through `rpc_registry` when an unbootstrapped
    /// session binds `beyonce` without a piggybacked `UpdateStateRequest`, clearing the explicit
    /// cooldown guard so an immediate follow-up `UpdateStateRequest` RPC still succeeds.
    async fn dispatch_implicit_beyonce_update_state(&self, session: &mut SessionState, char_id: i64) {
        if let Some(entry) = self.rpc_registry.lookup("beyonce", "UpdateStateRequest") {
            let empty_kwargs = HashMap::new();
            let _ = match entry.handler {
                crate::router::rpc_registry::RpcDispatchHandler::BoundAsync(f) => {
                    f(
                        self,
                        session,
                        None,
                        "beyonce",
                        "UpdateStateRequest",
                        &[],
                        &empty_kwargs,
                    )
                    .await
                }
                crate::router::rpc_registry::RpcDispatchHandler::Async(f) => {
                    f(
                        self,
                        session,
                        "beyonce",
                        "UpdateStateRequest",
                        &[],
                        &empty_kwargs,
                    )
                    .await
                }
                _ => None,
            };
            self.systems
                .clear_explicit_update_state_guard(session.session_id, char_id);
        }
    }

    pub(crate) async fn wait_in_space_post_unlock_barrier(&self, session: &SessionState) {
        if session.station_id.is_some() || session.structure_id.is_some() {
            return;
        }
        if let Some(sys) = session.solar_system_id.and_then(|id| self.systems.get_handle(id)) {
            let _ = sys.wait_for_post_unlock_barrier().await;
        }
    }

    pub(crate) fn unimplemented_rpc_error(
        &self,
        session: &SessionState,
        effective_service: &str,
        method: &str,
        args: &[PyRep],
        kwargs: &HashMap<String, PyRep>,
        caller_trace: Option<&str>,
    ) -> Result<PyRep, BridgeRpcError> {
        let in_catalog = self.cataloged_services.contains(effective_service);
        let warn_cat = if in_catalog {
            WarnCategory::UnknownRpc
        } else {
            WarnCategory::NotInCatalog
        };
        let dec = check_global_warn(warn_cat, format!("{effective_service}.{method}"));
        if dec.should_log {
            if in_catalog {
                warn!(
                    service = effective_service,
                    method,
                    arg_count = args.len(),
                    caller = caller_trace.unwrap_or("unknown"),
                    count = dec.count,
                    suppressed = dec.suppressed_for_key,
                    "Unknown RPC intercepted — returning explicit UnimplementedRPC error"
                );
            } else {
                warn!(
                    service = effective_service,
                    method,
                    arg_count = args.len(),
                    caller = caller_trace.unwrap_or("unknown"),
                    count = dec.count,
                    suppressed = dec.suppressed_for_key,
                    "NOT_IN_CATALOG: unknown service/RPC intercepted — returning explicit UnimplementedRPC error"
                );
            }
        }
        if session.is_authenticated() {
            append_unimplemented_rpc_log(
                session.session_id,
                effective_service,
                method,
                args.len(),
                kwargs.keys().map(|s| s.as_str()).collect(),
                caller_trace,
            );
        }
        Err(BridgeRpcError {
            code: "UnimplementedRPC".into(),
            message: format!("{effective_service}.{method} is not yet implemented"),
            client_error: None,
        })
    }
}

const MAX_UNIMPLEMENTED_LOG_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB cap


#[cfg(any(test, feature = "testkit"))]
#[path = "dispatch_test_helpers.rs"]
mod dispatch_test_helpers;
#[cfg(any(test, feature = "testkit"))]
pub use dispatch_test_helpers::seed_system_mining_sites_from_sde;

/// Emits a single `DoSimClockRebase` before ballpark bootstrap when logging into a solar
/// system whose simulation clock lags behind wallclock (`#1083`, `#1085`).
pub fn maybe_emit_login_sim_clock_rebase(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: u32,
) {
    let already_rebased = {
        let cn = ctx
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let gen = cn
            .rebase_generation_by_system
            .get(&solar_system_id)
            .copied()
            .unwrap_or(1);
        cn.char_rebased_system_gen.get(&char_id).copied() == Some((solar_system_id, gen))
    };
    if already_rebased {
        return;
    }
    let now_wall_ft = ctx.now_machonet_wallclock_filetime_ticks();
    let cur_sim_ft_opt = {
        let cn = ctx
            .systems
            .cluster_nodes
            .read()
            .unwrap_or_else(|e| e.into_inner());
        cn.sim_clock_anchoring
            .get(&solar_system_id)
            .copied()
            .map(|(anchor_wall_ft, anchor_sim_ft, factor)| {
                let elapsed = now_wall_ft.saturating_sub(anchor_wall_ft).max(0);
                anchor_sim_ft.saturating_add(((elapsed as f64) * factor).round() as i64)
            })
    }
    .or_else(|| {
        let handle = ctx.systems.get_handle(solar_system_id)?;
        let bp_unix = handle.view().sim_unix_secs;
        let client_now_unix = ctx
            .now_unix()
            .saturating_sub(ctx.unrebased_clock_offset_secs());
        (bp_unix > 0 && bp_unix < client_now_unix)
            .then(|| ctx.wall_unix_to_filetime(bp_unix).as_ticks())
    });
    if let Some(cur_sim_ft) = cur_sim_ft_opt {
        if cur_sim_ft < now_wall_ft {
            {
                let mut cn = ctx
                    .systems
                    .cluster_nodes
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let gen = *cn
                    .rebase_generation_by_system
                    .entry(solar_system_id)
                    .or_insert(1);
                if cn.char_rebased_system_gen.get(&char_id).copied()
                    == Some((solar_system_id, gen))
                {
                    return;
                }
                cn.char_rebased_system_gen
                    .insert(char_id, (solar_system_id, gen));
            }
            // parity: notify:DoSimClockRebase
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::DoSimClockRebase {
                    times: (
                        eve_db::clock::SimFileTime::from_ticks(now_wall_ft),
                        eve_db::clock::SimFileTime::from_ticks(cur_sim_ft),
                    ),
                },
            );
        }
    }
}

#[cfg(test)]
#[path = "dispatch_wal_tests.rs"]
mod wal_poison_tests;

#[cfg(test)]
#[path = "dispatch_unit_tests.rs"]
mod dispatch_unit_tests;
#[cfg(test)]
#[path = "dispatch_edges_tests.rs"]
mod dispatch_edges_tests;
