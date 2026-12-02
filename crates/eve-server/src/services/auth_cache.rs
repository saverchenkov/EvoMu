//! `auth_cache` — Domain 1: Session, Authentication, Object Caching, Config, & Quasar Gateway (`§3.1`).

#![forbid(unsafe_code)]

use crate::router::notify_registry::OnNotificationReceived;
use crate::router::{NotificationTarget, ServerContext};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;

pub fn get_init_vals(ctx: &ServerContext) -> PyRep {
    let mut sorted_svcs: Vec<&String> = ctx.cataloged_services.iter().collect();
    sorted_svcs.sort();
    let service_entries: Vec<(PyRep, PyRep)> = sorted_svcs
        .into_iter()
        .map(|svc| (PyRep::String(svc.clone()), PyRep::String("sol".into())))
        .collect();
    let cluster_info = vec![(
        PyRep::String("catalogedServices".into()),
        PyRep::Integer(ctx.cataloged_services.len() as i64),
    )];
    PyRep::Tuple(vec![
        PyRep::Dict(service_entries),
        PyRep::Dict(cluster_info),
    ])
}

pub use crate::router::slash_registry::{
    format_remote_command_list_reason, remote_slash_commands_for_role, required_slash_role,
};

/// Persists a GM slash-command audit entry directly to SQLite `gm_audit_log` (`ECO-86`).
pub fn record_gm_audit(ctx: &ServerContext, char_id: i64, cmd: &str, ok: bool) {
    let ts = ctx.now_unix();
    tracing::info!(char_id, cmd, ts, ok, "GM slash command audit");
    if let Err(err) = ctx.db.append_gm_audit_entry(char_id, cmd, ts, ok) {
        tracing::warn!(char_id, cmd, "record_gm_audit persistence failed: {err}");
    }
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("machoNet", "GetServiceInfo") => {
            let mut sorted_svcs: Vec<&String> = ctx.cataloged_services.iter().collect();
            sorted_svcs.sort();
            let service_entries: Vec<(PyRep, PyRep)> = sorted_svcs
                .into_iter()
                .map(|svc| (PyRep::String(svc.clone()), PyRep::String("sol".into())))
                .collect();
            Some(Ok(PyRep::Dict(service_entries)))
        }

        // CCP `machoNet.py` `GetTime` returns `blue.os.GetWallclockTimeNow()`. Subtracting offsets
        // added by `advance_secs_without_sim_clock_rebase` (`timeControl.AdvanceClock` /
        // `/advancetime`) preserves `SetClock`/`advance_virtual_clock` behavior while preventing
        // `ClockSyncDaemon` `timeSyncAdjustFactor` from drifting up to 1.95x vs 1.0x physics (#1031).
        ("machoNet", "GetTime") => {
            let ticks = ctx.now_machonet_wallclock_filetime_ticks();
            Some(Ok(PyRep::Integer(ticks)))
        }

        ("machoNet", "NoBlock") => handle_machonet_noblock(ctx, session),

        ("machoNet", "GetCachedObject") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let (shared, object_id) = match (args.first(), args.get(1)) {
                (Some(PyRep::Bool(b)), Some(oid)) => (*b, oid),
                (Some(PyRep::Integer(i)), Some(oid)) => (*i != 0, oid),
                (Some(oid), None) => (true, oid),
                _ => {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidArgument".into(),
                        message: "machoNet.GetCachedObject requires (shared, objectID) or (objectID,)".into(),
                        client_error: None,
                    }));
                }
            };
            let Some(rec) = ctx.get_or_populate_cached_object(object_id, shared) else {
                return Some(Err(BridgeRpcError {
                    code: "CachedObjectNotFound".into(),
                    message: format!("Cached object {:?} is not registered", object_id),
                    client_error: None,
                }));
            };
            Some(Ok(rec.to_cached_object_pyrep()))
        }

        ("machoNet", "ForwardCharacterNotification") => {
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "machoNet.ForwardCharacterNotification",
                    "machoNet.ForwardCharacterNotification requires GM privileges",
                )));
            }
            let Some(char_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "ForwardCharacterNotification requires charID as first argument".into(),
                    client_error: None,
                }));
            };
            let notif_name = args.get(1).and_then(|a| a.as_str()).unwrap_or("OnNotificationReceived");
            let payload: Vec<PyRep> = match args.get(2) {
                Some(PyRep::List(l)) | Some(PyRep::Tuple(l)) => l.clone(),
                Some(other) => vec![other.clone()],
                None => Vec::new(),
            };
            if notif_name == "OnNotificationReceived" && payload.len() <= 1 {
                let data = payload.into_iter().next().unwrap_or(PyRep::None);
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    OnNotificationReceived {
                        notification_id: 0,
                        type_id: 0,
                        sender_id: session.character_id,
                        created: ctx.now_blueos_wall_filetime(),
                        data,
                    },
                );
            } else if crate::router::notify_registry::is_ballpark_scoped_notification(notif_name)
                || ctx
                    .emit_registered_to_char(char_id, notif_name, "charid", payload)
                    .is_none()
            {
                let message = if crate::router::notify_registry::is_ballpark_scoped_notification(
                    notif_name,
                ) {
                    format!(
                        "ForwardCharacterNotification: ballpark-scoped notification {notif_name} cannot be forwarded via char RPC"
                    )
                } else {
                    format!(
                        "ForwardCharacterNotification: unknown notification or invalid arity for {notif_name}"
                    )
                };
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message,
                    client_error: None,
                }));
            }
            Some(Ok(PyRep::Bool(true)))
        }

        ("machoNet", "SetGlobalConfigValue") => {
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "machoNet.SetGlobalConfigValue",
                    "SetGlobalConfigValue requires GM role",
                )));
            }
            let key = args
                .first()
                .and_then(|a| a.as_str())
                .or_else(|| kwargs.get("key").and_then(|a| a.as_str()))
                .unwrap_or("")
                .to_string();
            if key.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "SetGlobalConfigValue requires config key".into(),
                    client_error: None,
                }));
            }
            let val = args
                .get(1)
                .cloned()
                .or_else(|| kwargs.get("value").cloned())
                .or_else(|| kwargs.get("val").cloned())
                .unwrap_or(PyRep::None);
            let config_map = {
                let mut guard = ctx
                    .global_config_values
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                guard.insert(key.clone(), val.clone());
                guard.clone()
            };
            ctx.db.with_mut_snapshot(|snap| {
                snap.cluster_and_runtime.macho_global_config = config_map;
            });
            crate::services::notify_emitters_character_services::emit_global_config_updated(ctx, &key, &val);
            Some(Ok(PyRep::Bool(true)))
        }

        ("cache", "GetServerVersionAndBuild") => {
            // V24 `eve/client/script/ui/services/bugReporting.pyj:218` (`CollectData`):
            // `serverVersion, serverBuild = sm.RemoteSvc('cache').GetServerVersionAndBuild()`
            Some(Ok(PyRep::Tuple(vec![
                PyRep::Real(eve_machonet::V24_VERSION_NUMBER),
                PyRep::Integer(eve_machonet::V24_BOOT_BUILD as i64),
            ])))
        }

        ("cache", "Rowset") => {
            let table_name = args.first().and_then(|a| a.as_str()).unwrap_or("roles");
            let rowset = match table_name {
                "corpmgt__roles" | "roles" => {
                    let rows = crate::domain::corp_governance::CORP_ROLE_DEFINITIONS
                        .iter()
                        .map(|&(bit, client_name, _)| {
                            vec![PyRep::Integer(bit as i64), PyRep::String(client_name.into())]
                        })
                        .collect();
                    PyRep::Rowset { columns: vec!["roleID".into(), "roleName".into()], rows }
                }
                "races" => {
                    let mut ids: Vec<u32> = ctx.sde.races.keys().copied().collect();
                    ids.sort_unstable();
                    let rows = ids.into_iter().filter_map(|id| ctx.sde.races.get(&id).map(|r| vec![PyRep::Integer(i64::from(r.race_id)), PyRep::String(r.name.clone())])).collect();
                    PyRep::Rowset { columns: vec!["raceID".into(), "raceName".into()], rows }
                }
                "factions" => {
                    let mut ids: Vec<u32> = ctx.sde.factions.keys().copied().collect();
                    ids.sort_unstable();
                    let rows = ids.into_iter().filter_map(|id| ctx.sde.factions.get(&id).map(|f| vec![PyRep::Integer(i64::from(f.faction_id)), PyRep::String(f.name.clone())])).collect();
                    PyRep::Rowset { columns: vec!["factionID".into(), "factionName".into()], rows }
                }
                "bloodlines" => {
                    let mut ids: Vec<u32> = ctx.sde.bloodlines.keys().copied().collect();
                    ids.sort_unstable();
                    let rows = ids.into_iter().filter_map(|id| ctx.sde.bloodlines.get(&id).map(|b| vec![PyRep::Integer(i64::from(b.bloodline_id)), PyRep::String(b.name.clone()), PyRep::Integer(i64::from(b.race_id))])).collect();
                    PyRep::Rowset { columns: vec!["bloodlineID".into(), "bloodlineName".into(), "raceID".into()], rows }
                }
                "ancestries" => {
                    let mut ids: Vec<u32> = ctx.sde.ancestries.keys().copied().collect();
                    ids.sort_unstable();
                    let rows = ids.into_iter().filter_map(|id| ctx.sde.ancestries.get(&id).map(|a| vec![PyRep::Integer(i64::from(a.ancestry_id)), PyRep::String(a.name.clone()), PyRep::Integer(i64::from(a.bloodline_id))])).collect();
                    PyRep::Rowset { columns: vec!["ancestryID".into(), "ancestryName".into(), "bloodlineID".into()], rows }
                }
                _ => return Some(Err(BridgeRpcError::user_error("UnknownCacheRowset"))),
            };
            Some(Ok(rowset))
        }

        ("cache", "Setting") => {
            let (section, key, new_val, clear_val) = match args {
                [PyRep::String(s), PyRep::String(k), PyRep::String(v), ..]
                    if !s.is_empty() && !k.is_empty() =>
                {
                    (s.as_str(), k.as_str(), Some(v.as_str()), false)
                }
                [PyRep::String(s), PyRep::String(k), PyRep::None, ..]
                    if !s.is_empty() && !k.is_empty() =>
                {
                    (s.as_str(), k.as_str(), None, true)
                }
                [PyRep::String(s), PyRep::String(k)] if !s.is_empty() && !k.is_empty() => {
                    (s.as_str(), k.as_str(), None, false)
                }
                [PyRep::String(k)] if !k.is_empty() => ("zsystem", k.as_str(), None, false),
                _ => return Some(Err(BridgeRpcError::user_error("InvalidArguments"))),
            };
            let sub_key = format!("{section}:{key}");
            if clear_val {
                if let Err(e) = ServerContext::require_auth(session) {
                    return Some(Err(e));
                }
                if !session.has_gm_role() {
                    return Some(Err(BridgeRpcError {
                        code: "UserError".into(),
                        message: "NotAuthorized".into(),
                        client_error: None,
                    }));
                }
                let blob_key = format!("cache_setting:{section}:{key}");
                ctx.db.with_mut_snapshot(|snap| {
                    snap.service_state_blobs.remove(&blob_key);
                    snap.kv_mut(eve_db::Ns::CacheSetting).remove(0, &sub_key);
                });
                return Some(Ok(PyRep::None));
            }
            if let Some(v) = new_val {
                if let Err(e) = ServerContext::require_auth(session) {
                    return Some(Err(e));
                }
                if !session.has_gm_role() {
                    return Some(Err(BridgeRpcError {
                        code: "UserError".into(),
                        message: "NotAuthorized".into(),
                        client_error: None,
                    }));
                }
                let blob_key = format!("cache_setting:{section}:{key}");
                let safe_val: String = v.chars().take(1000).collect();
                let now_unix = ctx.now_unix();
                ctx.db.with_mut_snapshot(|snap| {
                    snap.service_state_blobs.remove(&blob_key);
                    let _ = snap
                        .kv_mut(eve_db::Ns::CacheSetting)
                        .set_with_unix(0, &sub_key, &safe_val, now_unix);
                });
                return Some(Ok(PyRep::String(safe_val)));
            }
            // Read-only path: do not insert arbitrary caller keys into entity_kv / service_state_blobs
            let blob_key = format!("cache_setting:{section}:{key}");
            let val = ctx.db.with_snapshot(|snap| {
                if let Some(existing) = snap
                    .kv(eve_db::Ns::CacheSetting)
                    .get::<String>(0, &sub_key)
                    .or_else(|| snap.service_state_blobs.get(&blob_key).cloned())
                {
                    existing
                } else if key == "SP-Allowed-Extensions" {
                    "txt,csv,log,png,jpg,dds,json,yaml".to_string()
                } else {
                    String::new()
                }
            });
            Some(Ok(PyRep::String(val)))
        }

        ("authentication", "Login") => {
            if args.len() != 2 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLoginArguments".into(),
                    message: "authentication.Login expects (username, password)".into(),
                    client_error: None,
                }));
            }
            let username = args.first().and_then(|a| a.as_str()).unwrap_or("");
            let token = args.get(1).and_then(|a| a.as_str()).unwrap_or("");
            let now_unix = ctx.now_unix();
            let res =
                ctx.db
                    .authenticate_at(username, token, now_unix)
                    .map_err(|e| BridgeRpcError {
                        code: match e {
                            eve_db::DbError::AccountBanned { .. } => "UserBanned".into(),
                            eve_db::DbError::AccountSuspended { .. } => "AccountSuspended".into(),
                            _ => "AuthenticationFailed".into(),
                        },
                        message: e.to_string(),
                        client_error: None,
                    });
            let acc = match res {
                Ok(a) => a,
                Err(e) => return Some(Err(e)),
            };

            if (ctx.is_shutting_down()
                || crate::services::serverops_cluster::is_downtime_active_in_db(ctx))
                && (acc.role & eve_machonet::service_roles::ROLE_GMS == 0)
            {
                return Some(Err(BridgeRpcError {
                    code: "ClusterShuttingDown".into(),
                    message: "Cluster shutdown in progress. Non-GM logins are rejected.".into(),
                    client_error: None,
                }));
            }

            if let Some(prev_cid) = session.character_id {
                ctx.logoff_character_sync(prev_cid, Some(session));
            }
            if let Some(prev_uid) = session.user_id {
                if prev_uid != acc.user_id {
                    ctx.db.release_online_lock(prev_uid, session.session_id);
                }
            }
            ctx.release_session_bindings(session.session_id);
            ctx.quasar_gateway.unsubscribe_session(session.session_id);
            ctx.db
                .clear_revocation_on_fresh_login(acc.user_id, session.session_id);

            let lock_res = ctx.db.acquire_online_lock(acc.user_id, session.session_id, None, true, now_unix);
            ctx.db.set_online_session_peer_ip(acc.user_id, session.session_id, &session.address);
            if let Ok(Some(displaced)) = lock_res {
                ctx.disconnect_displaced_session(session.session_id, &displaced);
            }
            let prev_role = session.role;
            session.user_id = Some(acc.user_id);
            session.role = acc.role;
            session.character_id = None;
            session.corporation_id = None;
            session.alliance_id = None;
            crate::router::clear_session_character_state(session);
            session.corp_role = 0;
            session.fleet_id = None;
            session.war_faction_id = None;

            Some(Ok(PyRep::keyval([
                ("userID", PyRep::Integer(acc.user_id as i64)),
                ("role", PyRep::Integer(acc.role as i64)),
                (
                    "sessionChange",
                    PyRep::Dict(vec![
                        (
                            PyRep::String("userid".into()),
                            PyRep::Tuple(vec![PyRep::None, PyRep::Integer(acc.user_id as i64)]),
                        ),
                        (
                            PyRep::String("role".into()),
                            PyRep::Tuple(vec![
                                PyRep::Integer(prev_role as i64),
                                PyRep::Integer(acc.role as i64),
                            ]),
                        ),
                    ]),
                ),
            ])))
        }

        ("authentication", "SetLanguageID") => {
            let _ = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let Some(lang) = args.first().and_then(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLanguageID".into(),
                    message: "SetLanguageID requires a non-empty language code".into(),
                    client_error: None,
                }));
            };
            session.language_id = lang.to_string();
            Some(Ok(PyRep::None))
        }

        ("multiLoginBlocker", "Login") => {
            let uid = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let raw_hash = if args.len() == 1 {
                args.first()
            } else if args.is_empty() {
                kwargs
                    .get("computerhash")
                    .or_else(|| kwargs.get("computerHash"))
            } else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidComputerHash".into(),
                    message: "multiLoginBlocker.Login expects a single computerhash argument".into(),
                    client_error: None,
                }));
            };
            // V24 client `characterSelection.pyj` (`_CanLogin`) passes `computerhash` as `args[0]` (str/bytes)
            // and expects a boolean `True` (allowed) or `False` (blocked -> opens `MultiLoginBlockedWindow`).
            let computer_hash = match raw_hash {
                Some(PyRep::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
                Some(PyRep::Bytes(b)) => {
                    let s = String::from_utf8_lossy(b);
                    if s.trim().is_empty() {
                        return Some(Err(BridgeRpcError {
                            code: "InvalidComputerHash".into(),
                            message:
                                "multiLoginBlocker.Login requires a non-empty computerhash string"
                                    .into(),
                            client_error: None,
                        }));
                    }
                    s.trim().to_string()
                }
                _ => {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidComputerHash".into(),
                        message: "multiLoginBlocker.Login requires a non-empty computerhash string"
                            .into(),
                        client_error: None,
                    }))
                }
            };
            if ctx
                .db
                .has_alpha_computer_hash_conflict(uid, session.session_id, &computer_hash)
            {
                return Some(Ok(PyRep::Bool(false)));
            }
            match ctx.db.acquire_online_lock_with_computer_hash(
                uid,
                session.session_id,
                session.character_id,
                Some(computer_hash),
                false,
                now_unix,
            ) {
                Ok(displaced) => {
                    ctx.db.set_online_session_peer_ip(uid, session.session_id, &session.address);
                    if let Some(prev) = displaced {
                        ctx.disconnect_displaced_session(session.session_id, &prev);
                    }
                    Some(Ok(PyRep::Bool(true)))
                }
                Err(eve_db::DbError::AccountBanned { .. }) => Some(Err(BridgeRpcError {
                    code: "UserBanned".into(),
                    message: "Account is banned".into(),
                    client_error: None,
                })),
                Err(eve_db::DbError::AccountSuspended { .. }) => Some(Err(BridgeRpcError {
                    code: "AccountSuspended".into(),
                    message: "Account is suspended".into(),
                    client_error: None,
                })),
                Err(eve_db::DbError::ValidationError(msg)) => Some(Err(BridgeRpcError {
                    code: "SessionKicked".into(),
                    message: msg,
                    client_error: None,
                })),
                Err(_) => Some(Ok(PyRep::Bool(false))),
            }
        }

        ("subscriptionMgr", "GetCloneGrade") => {
            let uid = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            // Client `clonegrade.const`: `CLONE_STATE_ALPHA = 0`, `CLONE_STATE_OMEGA = 1`
            // (`eve-db` stores `1 = Alpha, 2 = Omega`).
            let clone_grade_u8 = session
                .character_id
                .and_then(|cid| ctx.db.get_character(cid).ok())
                .map(|c| c.clone_grade)
                .unwrap_or_else(|| {
                    ctx.db
                        .get_characters_for_user(uid)
                        .into_iter()
                        .map(|c| c.clone_grade)
                        .max()
                        .unwrap_or(1)
                });
            let client_clone_state = if clone_grade_u8 >= 2 { 1 } else { 0 };
            Some(Ok(PyRep::Integer(client_clone_state)))
        }

        ("loginRewardFacilities", "get_my_clone_grade") => {
            let uid = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let clone_grade_u8 = session
                .character_id
                .and_then(|cid| ctx.db.get_character(cid).ok())
                .map(|c| c.clone_grade)
                .unwrap_or_else(|| {
                    ctx.db
                        .get_characters_for_user(uid)
                        .into_iter()
                        .map(|c| c.clone_grade)
                        .max()
                        .unwrap_or(1)
                });
            let client_clone_state = if clone_grade_u8 >= 2 { 1 } else { 0 };
            Some(Ok(PyRep::Integer(client_clone_state)))
        }

        ("slash", "SlashCmd") => Some(
            crate::router::slash_registry::dispatch_slash_command_async(
                ctx, session, service, args,
            )
            .await,
        ),

        _ => super::config_service::handle(ctx, session, service, method, args, kwargs),
    }
}

/// Handles `machoNet.NoBlock` client keepalive ping semantics.
///
/// The client periodically issues non-blocking pings (`machoNet.NoBlock`) to confirm transport
/// liveness and refresh proxy/gateway session activity without mutating game state.
#[inline]
fn handle_machonet_noblock(
    _ctx: &ServerContext,
    _session: &mut SessionState,
) -> Option<Result<PyRep, BridgeRpcError>> {
    Some(Ok(PyRep::Bool(true)))
}

use crate::router::rpc_registry::{
    rpc_entry_with_caller, RpcBoxFuture, RpcCallerClass, RpcDispatchHandler, RpcEntry,
};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        let _ = super::macho_cluster_mgmt::record_call_if_cluster_service(ctx, service);
        if (service, method) == ("subscriptionMgr", "GetCloneGrade") {
            if let Ok(uid) = ServerContext::require_auth(session) {
                super::account_services::sync_subscription(ctx, uid);
            }
        }
        let res = handle(ctx, session, service, method, args, kwargs).await;
        if (service, method) == ("authentication", "Login")
            && res.as_ref().is_some_and(Result::is_ok)
        {
            if let Some(uid) = session.user_id {
                super::account_services::on_login(ctx, uid);
            }
        }
        res
    })
}

fn dispatch_ping(
    ctx: &ServerContext,
    _session: &mut SessionState,
    _service: &str,
    _method: &str,
    _args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    Some(Ok(PyRep::Integer(ctx.now_machonet_wallclock_filetime_ticks())))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry_with_caller("authentication", "Ping", RpcCallerClass::PreAuth, RpcDispatchHandler::Sync(dispatch_ping)),
    rpc_entry_with_caller("machoNet", "GetServiceInfo", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("machoNet", "GetTime", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("machoNet", "NoBlock", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("machoNet", "GetCachedObject", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("machoNet", "ForwardCharacterNotification", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("machoNet", "SetGlobalConfigValue", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("cache", "GetServerVersionAndBuild", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("cache", "Rowset", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("cache", "Setting", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("authentication", "Login", RpcCallerClass::PreAuth, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("authentication", "SetLanguageID", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("subscriptionMgr", "GetCloneGrade", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("loginRewardFacilities", "get_my_clone_grade", RpcCallerClass::Account, RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)] #[path = "auth_cache_tests.rs"] mod auth_cache_tests;

