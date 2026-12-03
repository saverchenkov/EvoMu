//! `character_gm_auth_slash` — GM moderation, economy, spawn, and teleport slash handlers
//! extracted from `auth_cache.rs` (`ECO-87`) so `foundation` cluster/cache transport stays
//! decoupled from gameplay domain mutations (`social` layer).

#![forbid(unsafe_code)]

use crate::router::notify_registry::OnSessionChanged;
use crate::router::slash_registry::{
    format_slash_help, unknown_slash_error, SlashBoxFuture, SlashInvocation,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;

fn find_account_uid_by_id_or_username(ctx: &ServerContext, target: &str) -> Option<u64> {
    let trimmed = target.trim();
    ctx.db.with_snapshot(|s| {
        if let Ok(id) = trimmed.parse::<u64>() {
            s.find_account_by_user_id(id)
                .map(|a| a.user_id)
                .or_else(|| s.accounts.get(trimmed).map(|a| a.user_id))
        } else {
            s.accounts.get(trimmed).map(|a| a.user_id)
        }
    })
}

fn evict_moderated_account_session(
    ctx: &ServerContext,
    uid: u64,
    target: &str,
    live_sess: Option<&eve_db::OnlineSessionRecord>,
    disconnect_code: &str,
    disconnect_msg: &str,
) -> String {
    let username = ctx.db.with_snapshot(|s| {
        s.find_account_by_user_id(uid)
            .map(|a| a.username.clone())
            .unwrap_or_else(|| target.to_string())
    });
    ctx.release_user_bindings(uid);
    if let Some(s) = live_sess {
        let released = ctx.db.release_online_lock(uid, s.session_id);
        ctx.disconnect_session(s.session_id, disconnect_code, disconnect_msg);
        if released {
            if let Some(char_id) = s.character_id {
                ctx.logoff_character_sync(char_id, None);
            }
        }
    }
    username
}

/// Registry dispatch target for `/help` (`#1193`).
pub(crate) fn dispatch_help_slash(
    _ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let tokens =
        crate::services::character_skills::character_gm_tools::parse_slash_tokens(inv.rest);
    let topic = tokens.split_first().map(|(first, _)| first.as_str());
    Ok(PyRep::String(format_slash_help(session.role, topic)))
}

/// Registry dispatch target for `/giveisk` (`#1193`).
pub(crate) fn dispatch_giveisk_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, cid) = ServerContext::require_character(session)?;
    let parsed = crate::router::slash_registry::GiveIskArgs::parse(cid, inv.rest)?;
    let (new_bal, _) = crate::domain::career_goals::credit_character_reward_tx(
        &ctx.db,
        "gm_giveisk",
        parsed.target_char_id,
        parsed.amount_cents,
        0.0,
        0,
        Some((
            "GMGiveIsk",
            format!("GM /giveisk by {cid}"),
            Some((
                eve_db::ledger::ref_types::PLAYER_DONATION,
                cid,
                ctx.now_unix(),
            )),
        )),
    )
    .map_err(crate::services::domain_err_to_rpc)?;
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("newBalanceISK", PyRep::Real(new_bal.to_wire_f64())),
    ]))
}

/// Registry dispatch target for `/ban` (`#1193`).
pub(crate) fn dispatch_ban_slash(
    ctx: &ServerContext,
    _session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let mut parts = inv.rest.splitn(3, ' ');
    let Some(target) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /ban <account_id> [duration_seconds] [reason]",
        ));
    };
    const PERMANENT_BAN_UNTIL_UNIX: u64 = 32_503_680_000; // Year 3000 UTC
    let (is_permanent, until_unix, reason): (bool, u64, String) =
        match parts.next().map(str::trim) {
            Some(dur_str) => {
                if let Ok(secs) = dur_str.parse::<u64>() {
                    let r = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Banned by GM")
                        .to_string();
                    if secs == 0 {
                        (true, PERMANENT_BAN_UNTIL_UNIX, r)
                    } else {
                        (false, ctx.now_unix().saturating_add(secs), r)
                    }
                } else if dur_str.eq_ignore_ascii_case("perm")
                    || dur_str.eq_ignore_ascii_case("permanent")
                    || dur_str.eq_ignore_ascii_case("forever")
                {
                    let r = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Permanently banned by GM")
                        .to_string();
                    (true, PERMANENT_BAN_UNTIL_UNIX, r)
                } else {
                    let full_reason = if let Some(r3) = parts.next() {
                        format!("{dur_str} {}", r3.trim())
                    } else {
                        dur_str.to_string()
                    };
                    (true, PERMANENT_BAN_UNTIL_UNIX, full_reason)
                }
            }
            None => (
                true,
                PERMANENT_BAN_UNTIL_UNIX,
                "Banned by GM".to_string(),
            ),
        };
    let target_uid = find_account_uid_by_id_or_username(ctx, target);
    let live_sess = target_uid.and_then(|uid| ctx.db.get_online_session(uid));
    match ctx.db.ban_account_by_id_or_username(target, until_unix, &reason) {
        Ok(uid) => {
            let disconnect_msg = format!("Account banned until unix={until_unix}: {reason}");
            let username = evict_moderated_account_session(
                ctx,
                uid,
                target,
                live_sess.as_ref(),
                "UserBanned",
                &disconnect_msg,
            );
            Ok(PyRep::keyval([
                ("command", PyRep::String(inv.raw.to_string())),
                ("username", PyRep::String(username)),
                ("userID", PyRep::Integer(uid as i64)),
                ("bannedUntilUnix", PyRep::Integer(until_unix as i64)),
                ("permanent", PyRep::Bool(is_permanent)),
                ("reason", PyRep::String(reason)),
                (
                    "kickedSessionID",
                    live_sess
                        .map(|s| PyRep::Integer(s.session_id as i64))
                        .unwrap_or(PyRep::None),
                ),
            ]))
        }
        Err(e) => Err(BridgeRpcError::new("BanFailed", e.to_string())),
    }
}

/// Registry dispatch target for `/unban` (`#1193`).
pub(crate) fn dispatch_unban_slash(
    ctx: &ServerContext,
    _session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let mut parts = inv.rest.splitn(2, ' ');
    let target = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if target.is_empty() {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /unban <username|user_id> [reason]",
        ));
    }
    match ctx.db.unban_account_by_id_or_username(target) {
        Ok((uid, uname)) => Ok(PyRep::keyval([
            ("command", PyRep::String(inv.raw.to_string())),
            ("username", PyRep::String(uname)),
            ("userID", PyRep::Integer(uid as i64)),
            ("unbanned", PyRep::Bool(true)),
        ])),
        Err(e) => Err(BridgeRpcError::new("UnbanFailed", e.to_string())),
    }
}

/// Registry dispatch target for `/suspend` (`#1193`).
pub(crate) fn dispatch_suspend_slash(
    ctx: &ServerContext,
    _session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let mut parts = inv.rest.splitn(3, ' ');
    let Some(target) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /suspend <username|user_id> <duration_seconds> [reason]",
        ));
    };
    let Some(dur_str) = parts.next().map(str::trim) else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /suspend <username|user_id> <duration_seconds> [reason]",
        ));
    };
    let Ok(duration_secs) = dur_str.parse::<u64>() else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Duration for /suspend must be a positive integer in seconds",
        ));
    };
    if duration_secs == 0 {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Duration for /suspend must be greater than zero",
        ));
    }
    let reason = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Suspended by GM");
    let until_unix = ctx.now_unix().saturating_add(duration_secs);
    let target_uid = find_account_uid_by_id_or_username(ctx, target);
    let live_sess = target_uid.and_then(|uid| ctx.db.get_online_session(uid));
    match ctx.db.suspend_account_by_id_or_username(target, until_unix, reason) {
        Ok(uid) => {
            let disconnect_msg = format!("Account suspended until unix={until_unix}: {reason}");
            let username = evict_moderated_account_session(
                ctx,
                uid,
                target,
                live_sess.as_ref(),
                "AccountSuspended",
                &disconnect_msg,
            );
            Ok(PyRep::keyval([
                ("command", PyRep::String(inv.raw.to_string())),
                ("username", PyRep::String(username)),
                ("userID", PyRep::Integer(uid as i64)),
                ("suspendedUntilUnix", PyRep::Integer(until_unix as i64)),
                ("reason", PyRep::String(reason.to_string())),
                (
                    "kickedSessionID",
                    live_sess
                        .map(|s| PyRep::Integer(s.session_id as i64))
                        .unwrap_or(PyRep::None),
                ),
            ]))
        }
        Err(e) => Err(BridgeRpcError::new("SuspendFailed", e.to_string())),
    }
}

/// Registry dispatch target for `/unsuspend` (`#1193`).
pub(crate) fn dispatch_unsuspend_slash(
    ctx: &ServerContext,
    _session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let mut parts = inv.rest.splitn(2, ' ');
    let target = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("");
    if target.is_empty() {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /unsuspend <username|user_id> [reason]",
        ));
    }
    match ctx.db.unsuspend_account_by_id_or_username(target) {
        Ok((uid, uname)) => Ok(PyRep::keyval([
            ("command", PyRep::String(inv.raw.to_string())),
            ("username", PyRep::String(uname)),
            ("userID", PyRep::Integer(uid as i64)),
            ("unsuspended", PyRep::Bool(true)),
        ])),
        Err(e) => Err(BridgeRpcError::new("UnsuspendFailed", e.to_string())),
    }
}

/// Registry dispatch target for `/role` (`#1193`).
pub(crate) fn dispatch_role_slash(
    ctx: &ServerContext,
    session: &mut SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let mut parts = inv.rest.split_whitespace();
    let Some(target) = parts.next() else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /role <username|user_id> <role_bitmask_or_name>",
        ));
    };
    let Some(role_arg) = parts.next() else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /role <username|user_id> <role_bitmask_or_name>",
        ));
    };
    let parsed_role = if let Some(hex_str) = role_arg
        .strip_prefix("0x")
        .or_else(|| role_arg.strip_prefix("0X"))
    {
        u64::from_str_radix(hex_str, 16).ok()
    } else if let Ok(v) = role_arg.parse::<u64>() {
        Some(v)
    } else {
        match role_arg.to_ascii_uppercase().as_str() {
            "PLAYER" | "ROLE_PLAYER" | "ROLE_PLAYER_DEFAULT" => {
                Some(eve_db::service_roles::ROLE_PLAYER_DEFAULT)
            }
            "GMS" | "ROLE_GMS" => {
                Some(eve_db::service_roles::ROLE_PLAYER_DEFAULT | eve_db::service_roles::ROLE_GMS)
            }
            "GML" | "ROLE_GML" => {
                Some(eve_db::service_roles::ROLE_PLAYER_DEFAULT | eve_db::service_roles::ROLE_GML)
            }
            "GMH" | "ROLE_GMH" => {
                Some(eve_db::service_roles::ROLE_PLAYER_DEFAULT | eve_db::service_roles::ROLE_GMH)
            }
            "WORLDMOD" | "ROLE_WORLDMOD" => Some(
                eve_db::service_roles::ROLE_PLAYER_DEFAULT | eve_db::service_roles::ROLE_WORLDMOD,
            ),
            "CONTENT" | "ROLE_CONTENT" => Some(
                eve_db::service_roles::ROLE_PLAYER_DEFAULT | eve_db::service_roles::ROLE_CONTENT,
            ),
            "ADMIN" | "ROLE_ADMIN" | "GM" | "ROLE_GM_DEFAULT" => {
                Some(eve_db::service_roles::ROLE_GM_DEFAULT)
            }
            _ => None,
        }
    };
    let Some(new_role) = parsed_role else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            format!("Invalid role specification '{role_arg}'"),
        ));
    };
    match ctx.db.set_account_role(target, new_role) {
        Ok((uid, uname, old_role)) => {
            if session.user_id == Some(uid) {
                session.role = new_role;
            }
            let sess_change = PyRep::Dict(vec![(
                PyRep::String("role".into()),
                PyRep::Tuple(vec![
                    PyRep::Integer(old_role as i64),
                    PyRep::Integer(new_role as i64),
                ]),
            )]);
            if let Some(online) = ctx.db.get_online_session(uid) {
                if let Some(target_cid) = online.character_id {
                    ctx.emit_typed(
                        NotificationTarget::Character(target_cid),
                        OnSessionChanged {
                            is_remote: false,
                            session: crate::router::build_character_session_state_keyval(
                                ctx, target_cid,
                            ),
                            change: sess_change.clone(),
                        },
                    );
                }
            }
            Ok(PyRep::keyval([
                ("command", PyRep::String(inv.raw.to_string())),
                ("username", PyRep::String(uname)),
                ("userID", PyRep::Integer(uid as i64)),
                ("oldRole", PyRep::Integer(old_role as i64)),
                ("role", PyRep::Integer(new_role as i64)),
                ("sessionChange", sess_change),
            ]))
        }
        Err(e) => Err(BridgeRpcError::new("RoleUpdateFailed", e.to_string())),
    }
}

/// Registry dispatch target for `/kick` (`#1193`).
pub(crate) fn dispatch_kick_slash(
    ctx: &ServerContext,
    _session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let mut parts = inv.rest.splitn(2, ' ');
    let Some(username) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(BridgeRpcError::new(
            "InvalidSlashArgument",
            "Usage: /kick <username> [reason]",
        ));
    };
    let reason = parts
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Kicked by GM");
    let Some((uid, is_admin)) = ctx.db.with_snapshot(|s| {
        s.accounts
            .get(username)
            .map(|a| (a.user_id, (a.role & eve_db::service_roles::ROLE_ADMIN) != 0))
    }) else {
        return Err(BridgeRpcError::new(
            "UnknownAccount",
            format!("Unknown account '{username}'"),
        ));
    };
    if is_admin {
        return Err(BridgeRpcError::new(
            "KickFailed",
            format!("Cannot kick administrator account '{username}'"),
        ));
    }
    let kicked_sess = ctx
        .db
        .try_kick_user(uid, reason, ctx.now_unix())
        .map_err(|e| BridgeRpcError::new("KickFailed", e.to_string()))?;
    ctx.release_user_bindings(uid);
    if let Some(ref s) = kicked_sess {
        ctx.disconnect_session(s.session_id, "SessionKicked", reason);
        if let Some(kicked_cid) = s.character_id {
            ctx.logoff_character_sync(kicked_cid, None);
        }
    }
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("username", PyRep::String(username.to_string())),
        ("userID", PyRep::Integer(uid as i64)),
        (
            "kickedSessionID",
            kicked_sess
                .map(|s| PyRep::Integer(s.session_id as i64))
                .unwrap_or(PyRep::None),
        ),
        ("reason", PyRep::String(reason.to_string())),
    ]))
}

/// Registry dispatch target for `/giveitem` and `/createitem` (`#1193`).
pub(crate) fn dispatch_giveitem_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let (_, cid) = ServerContext::require_character(session)?;
    let parsed = crate::router::slash_registry::GiveItemArgs::parse(cid, inv.rest)?;
    let resolved = ctx
        .db
        .with_snapshot(|snap| {
            parsed.resolve(&ctx.sde, |target_id| snap.characters.contains_key(&target_id))
        })
        .map_err(crate::services::domain_err_to_rpc)?;
    let granted = crate::domain::items::grant_character_item_tx(
        ctx,
        "gm_giveitem",
        resolved.target_char_id,
        resolved.type_id,
        resolved.quantity,
        crate::domain::items::ItemDeliveryPolicy::DockedHangarOrActiveShipCargo,
        crate::domain::items::ItemSingletonPolicy::AutoFromSde,
    )
    .map_err(crate::services::domain_err_to_rpc)?;
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("itemID", PyRep::Integer(granted.item.item_id)),
        ("typeID", PyRep::Integer(granted.item.type_id as i64)),
        ("quantity", PyRep::Integer(granted.item.quantity as i64)),
        ("locationID", PyRep::Integer(granted.location_id)),
    ]))
}

/// Registry dispatch target for `/setskill` and `/giveskill` (`#1193`).
pub(crate) fn dispatch_setskill_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, cid) = ServerContext::require_character(session)?;
    let parsed = crate::router::slash_registry::SetSkillArgs::parse(cid, inv.rest)?;
    let outcome = crate::domain::skills::set_character_skill_level(
        ctx,
        parsed.target_char_id,
        parsed.skill_type_id,
        parsed.level,
    )
    .map_err(crate::services::domain_err_to_rpc)?;

    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("characterID", PyRep::Integer(outcome.target_char_id)),
        ("skillID", PyRep::Integer(outcome.skill_type_id as i64)),
        ("skillName", PyRep::String(outcome.skill_name)),
        ("level", PyRep::Integer(outcome.level as i64)),
        ("skillPoints", PyRep::Real(outcome.skill_points)),
        ("characterTotalSP", PyRep::Real(outcome.character_total_sp)),
    ]))
}

/// Registry dispatch target for `/spawnnpc` (`#1193`).
pub(crate) fn dispatch_spawnnpc_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        if !inv.had_whitespace_after_head {
            return Err(unknown_slash_error(inv.raw));
        }
        let (_, cid) = ServerContext::require_character(session)?;
        let parsed = crate::router::slash_registry::parse_spawn_npc_slash_args(inv.rest)?;
        handle_slash_spawn_npc(ctx, session, cid, inv.raw, parsed).await
    })
}

/// Registry dispatch target for `/teleport`, `/tr`, `/translocate`, and `/moveme` (`#1193`).
pub(crate) fn dispatch_teleport_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        let (_, cid) = ServerContext::require_character(session)?;
        handle_slash_teleport(ctx, session, cid, inv.raw, inv.rest).await
    })
}

/// Registry dispatch target for `/heal` (`#1193`).
pub(crate) fn dispatch_heal_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        let (_, cid) = ServerContext::require_character(session)?;
        let parsed = crate::router::slash_registry::parse_heal_slash_args(inv.rest)?;
        crate::services::character_skills::character_gm_tools::execute_gm_heal_parsed(
            ctx, session, cid, inv.raw, parsed,
        )
        .await
    })
}

/// Registry dispatch target for `/createccpevent` (`#1193`).
pub(crate) fn dispatch_createccpevent_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    if !inv.had_whitespace_after_head {
        return Err(unknown_slash_error(inv.raw));
    }
    let (_, cid) = ServerContext::require_character(session)?;
    if (session.role & eve_machonet::service_roles::ROLE_GMH) == 0 {
        return Err(BridgeRpcError::insufficient_role(
            eve_machonet::service_roles::ROLE_GMH,
            session.role,
            "slash./createccpevent",
            "ROLE_GMH required for /createccpevent",
        ));
    }
    let usage =
        "Usage: /createccpevent <dateTime> <duration> <importance> <title> [| <description>]";
    let mut parts = inv.rest.splitn(4, char::is_whitespace);
    let Some(dt) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
        return Err(BridgeRpcError::new("InvalidSlashArgument", usage));
    };
    let Some(dur) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
        return Err(BridgeRpcError::new("InvalidSlashArgument", usage));
    };
    let Some(imp) = parts.next().and_then(|s| s.parse::<i64>().ok()) else {
        return Err(BridgeRpcError::new("InvalidSlashArgument", usage));
    };
    let rem = parts.next().unwrap_or("").trim();
    let (title, desc) = rem
        .split_once('|')
        .map(|(t, d)| (t.trim(), d.trim()))
        .unwrap_or((rem, ""));
    crate::services::fleet_social::create_ccp_calendar_event(ctx, cid, dt, dur, imp, title, desc)
}

/// Handles `/spawnnpc` GM slash commands (`[me|<characterID>] <typeID>`).
async fn handle_slash_spawn_npc(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
    parsed: crate::router::slash_registry::SpawnNpcSlashArgs,
) -> Result<PyRep, BridgeRpcError> {
    let (target_cid, explicit_target) = match parsed.target {
        crate::router::slash_registry::SpawnNpcTarget::Caller => (cid, false),
        crate::router::slash_registry::SpawnNpcTarget::ExplicitCharId(target_cid) => {
            if !ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&target_cid))
            {
                return Err(BridgeRpcError::new(
                    "CharacterNotFound",
                    format!("Character {target_cid} not found"),
                ));
            }
            (target_cid, true)
        }
    };
    let type_id = parsed.type_id;
    if !ctx.sde.types.contains_key(&type_id) {
        return Err(BridgeRpcError::new(
            "TypeNotFound",
            format!("NPC type ID {type_id} not found in SDE"),
        ));
    }
    let resolved_loc = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&target_cid).map(|c| {
            let ship_id = if c.station_id.is_none() && c.structure_id.is_none() {
                c.active_ship_id
            } else {
                0
            };
            (c.solar_system_id, ship_id)
        })
    });
    let (sys_id, ship_id) = if explicit_target {
        resolved_loc.ok_or_else(|| {
            BridgeRpcError::new(
                "CharacterNotFound",
                format!("Character {target_cid} not found"),
            )
        })?
    } else {
        resolved_loc
            .or_else(|| session.solar_system_id.map(|s| (s, 0)))
            .unwrap_or((0, 0))
    };
    if sys_id == 0 {
        return Err(BridgeRpcError::new(
            "NoSolarSystem",
            "Target is not in a solar system for /spawnnpc",
        ));
    }

    let handle = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "/spawnnpc")
        .await
        .map_err(|err| {
            BridgeRpcError::new(
                "SpawnFailed",
                format!("Failed to activate solar system {sys_id} for /spawnnpc: {err}"),
            )
        })?;
    let origin = if ship_id > 0 {
        handle
            .get_ball_snapshot(ship_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position)
            .unwrap_or(DVec3::ZERO)
    } else {
        DVec3::ZERO
    };
    let npc_id = ctx.db.with_mut_snapshot(|snap| snap.alloc_entity_id());
    let rng_seed = ctx
        .combat_rng_seq
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (ball, combat_state, slim_meta, entity) =
        crate::services::combat_crimewatch::combat_npc_ai::build_specialized_npc_spawn_item(
            &ctx.sde,
            sys_id,
            npc_id,
            type_id,
            "",
            0,
            origin + DVec3::new(1_000.0, 0.0, 0.0),
            rng_seed,
            &mut |_| {},
        );
    let npc_id = crate::domain::combat_ops::spawn_entity_in_ballpark(
        ctx,
        &handle,
        crate::domain::combat_ops::SpawnEntityInBallparkRequest {
            entity_id: Some(npc_id),
            db_item: None,
            ball,
            payload: crate::domain::combat_ops::SpawnBallPayload::Meta {
                combat_state,
                slim_meta,
            },
            mark_non_interactive: false,
        },
    )
    .await
    .map_err(crate::services::domain_err_to_rpc)?;
    crate::combat::npc_ai_weapons_loot::clear_extended_npc_weapon_runtime(ctx, sys_id, &[npc_id]);
    crate::services::combat_crimewatch::insert_extended_npc(ctx, sys_id, entity);

    Ok(PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("npcID", PyRep::Integer(npc_id)),
        ("typeID", PyRep::Integer(type_id as i64)),
        ("solarSystemID", PyRep::Integer(sys_id as i64)),
    ]))
}

/// Handles `/teleport`, `/tr`, `/translocate`, and `/moveme` slash commands.
///
/// Matches real V24.01 client slash syntax emitted by `menusvc.pyj`, `svc_slash.pyj`, and
/// `publicQaToolsClient.pyj` (`[me|<char_id>] <location_id> [noblock]`, as well as
/// `<location_id> me [noblock]`), resolving destinations across solar systems, NPC stations,
/// Upwell structures, stargates, SDE celestials, and live in-system balls.
async fn handle_slash_teleport(
    ctx: &ServerContext,
    session: &mut SessionState,
    cid: i64,
    cmd: &str,
    rest: &str,
) -> Result<PyRep, BridgeRpcError> {
    let parsed = crate::router::slash_registry::parse_teleport_slash_args(rest)?;
    let target_cid = match parsed.target {
        crate::router::slash_registry::TeleportSlashTarget::SelfChar => cid,
        crate::router::slash_registry::TeleportSlashTarget::CharId(parsed_cid) => {
            if parsed_cid != cid
                && !ctx.db.with_snapshot(|s| s.characters.contains_key(&parsed_cid))
            {
                return Err(BridgeRpcError::new(
                    "CharacterNotFound",
                    format!("Character {parsed_cid} not found"),
                ));
            }
            parsed_cid
        }
    };
    let target_id = parsed.location_id;

    let (old_sys_id, old_station_id, old_structure_id, ship_id, was_in_space) = ctx
        .db
        .with_snapshot(|snap| {
            snap.characters.get(&target_cid).map(|c| {
                (
                    c.solar_system_id,
                    c.station_id,
                    c.structure_id,
                    c.active_ship_id,
                    c.station_id.is_none() && c.structure_id.is_none(),
                )
            })
        })
        .or_else(|| {
            if target_cid == cid {
                session.solar_system_id.map(|s| {
                    (
                        s,
                        session.station_id,
                        session.structure_id,
                        0,
                        session.station_id.is_none() && session.structure_id.is_none(),
                    )
                })
            } else {
                None
            }
        })
        .unwrap_or((0, None, None, 0, false));

    let (dest_sys_id, explicit_pos): (u32, Option<DVec3>) = if let Some(sys_id) =
        u32::try_from(target_id)
            .ok()
            .filter(|sid| ctx.sde.solar_systems.contains_key(sid))
    {
        (sys_id, None)
    } else if let Some(st) = ctx.sde.stations.get(&target_id) {
        (st.solar_system_id, Some(st.position + DVec3::new(5_000.0, 0.0, 0.0)))
    } else if let Some(structure) =
        ctx.db.with_snapshot(|snap| snap.structures.get(&target_id).cloned())
    {
        if structure.state == "Destroyed" {
            return Err(BridgeRpcError::new(
                "StructureDestroyed",
                format!("Structure {target_id} is destroyed"),
            ));
        }
        (
            structure.solar_system_id,
            Some(DVec3::from_array(structure.position) + DVec3::new(5_000.0, 0.0, 0.0)),
        )
    } else if let Some(jump) = ctx.sde.jumps.get(&target_id) {
        (
            jump.from_solar_system_id,
            Some(jump.position + DVec3::new(2_500.0, 0.0, 0.0)),
        )
    } else if let Some(cel_sys_id) = ctx.sde.location_solar_system(target_id) {
        let cel_pos = ctx
            .sde
            .celestials_in_system(cel_sys_id)
            .into_iter()
            .find(|c| c.celestial_id == target_id)
            .map(|c| c.position + DVec3::new(c.radius.max(1_000.0) + 1_500.0, 0.0, 0.0));
        (cel_sys_id, cel_pos)
    } else if let Some(sys_handle) = (old_sys_id > 0)
        .then(|| ctx.systems.get_handle(old_sys_id))
        .flatten()
    {
        if let Ok(Some((_, ball))) = sys_handle.get_ball_snapshot(target_id).await {
            (
                old_sys_id,
                Some(ball.position + DVec3::new(ball.radius.max(500.0) + 1_500.0, 0.0, 0.0)),
            )
        } else {
            return Err(BridgeRpcError::new(
                "SolarSystemNotFound",
                format!("Solar system or location {target_id} not found"),
            ));
        }
    } else {
        return Err(BridgeRpcError::new(
            "SolarSystemNotFound",
            format!("Solar system or location {target_id} not found"),
        ));
    };

    // Release structure control before reading `active_ship_id` so relocation transfers the
    // pilot's actual ship/pod rather than treating the controlled Upwell structure ID as a ship.
    if old_structure_id.is_some()
        || ctx
            .db
            .with_snapshot(|snap| snap.structures.contains_key(&ship_id))
    {
        crate::services::structure_control_ops::release_all_structure_control_for_character(
            ctx,
            None,
            target_cid,
        );
    }
    let ship_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&target_cid).map(|c| c.active_ship_id))
        .unwrap_or(ship_id);

    let fallback_arrival_position = if !session.address.is_empty() {
        ctx.sde
            .stations
            .get(&60_003_760)
            .filter(|s| s.solar_system_id == dest_sys_id)
            .or_else(|| {
                ctx.sde
                    .stations
                    .values()
                    .find(|s| s.solar_system_id == dest_sys_id)
            })
            .map_or(DVec3::new(2_500_000_000.0, 0.0, 0.0), |s| {
                s.position + DVec3::new(1_500.0, 0.0, 0.0)
            })
    } else {
        DVec3::new(10_000.0, 0.0, 0.0)
    };
    let teleport_reason = if was_in_space && old_sys_id == dest_sys_id {
        "same_system_teleport"
    } else {
        "slash_teleport"
    };
    let old_dock = old_station_id
        .map(|id| (id, false))
        .or_else(|| old_structure_id.map(|id| (id, true)));
    let sess_target = (target_cid == cid).then_some(session);
    let outcome = Box::pin(crate::domain::transitions::relocate_character_in_space(
        ctx,
        sess_target,
        crate::domain::transitions::RelocateInSpaceRequest {
            char_id: target_cid,
            ship_id,
            old_sys_id,
            old_dock,
            dest_sys_id,
            was_in_space,
            arrival_position: explicit_pos,
            fallback_arrival_position,
            arrival_velocity: DVec3::ZERO,
            require_take_ball: false,
            take_ball_missing_code: "TeleportFailed",
            db_transition_failed_code: "TeleportFailed",
            destination_wake: crate::domain::transitions::DestinationWakePolicy::GmCommand(
                if cmd.trim().is_empty() {
                    "/tr".to_string()
                } else {
                    cmd.to_string()
                },
            ),
            transition_kind: crate::domain::transitions::SpaceTransitionKind::Teleport,
            transition_reason: teleport_reason,
            combat_state_preservation:
                crate::domain::transitions::CombatStatePreservation::Fresh,
            gate_cloak_invuln: crate::domain::transitions::GateCloakInvulnPolicy::none(),
            cleanup: crate::domain::transitions::LeaveSpaceCleanupPolicy {
                abandon_drones: was_in_space,
                abort_self_destruct: was_in_space,
                deactivate_modules: was_in_space,
                ..crate::domain::transitions::LeaveSpaceCleanupPolicy::gm_teleport()
            },
            sync_local_chat: true,
            persist_item_position: true,
            record_session_change_timer: false,
            record_solar_system_jump: false,
            bind_beyonce: false,
            push_set_state: false,
        },
    ))
    .await
    .map_err(crate::services::domain_err_to_rpc)?;
    let updated_ch = outcome.updated_ch;

    if let Some(old_sid) = old_structure_id {
        ctx.emit_typed(
            NotificationTarget::Station(old_sid),
            crate::router::notify_registry::OnCharacterLeftStructure {
                character_id: target_cid,
            },
        );
    }

    Ok(PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("solarSystemID", PyRep::Integer(dest_sys_id as i64)),
        (
            "constellationID",
            PyRep::Integer(updated_ch.constellation_id as i64),
        ),
        ("regionID", PyRep::Integer(updated_ch.region_id as i64)),
    ]))
}
