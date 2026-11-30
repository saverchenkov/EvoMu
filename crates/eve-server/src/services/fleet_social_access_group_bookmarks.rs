//! `accessGroupBookmarkMgr` — ACL-based Bookmark & Folder Service (17 RPC handlers).
//!
//! Fully implements V24.01 client expectations (`eve/client/script/ui/shared/bookmarks/bookmarkSvc.pyj`).
//!
//! Features:
//! - Strict V24 reply shapes matching `client_expectations.json`
//! - Folder creation, updates, and cascading deletion (personal <= 5, shared requires corp admin role)
//! - Subfolder management (max 5 personal, max 30 shared)
//! - Active/known shared folders subscriptions (max 3 active)
//! - Delegated bookmark operations (static location, active bookmarks, updates, delete, copy/move)
//! - Expiries, search, and notification emission

use super::fleet_social_access_group_bookmarks_ops as ops;
use super::fleet_social_bookmarks::has_corp_bookmark_admin_role;
use super::fleet_social_chat::extract_id_list;
use super::{is_bookmark_expired_in_snap, sweep_expired_bookmarks_and_notify};
use crate::router::{cache_notifications::NotificationTarget, ServerContext};
use eve_db::BookmarkFolderRecord;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::is_npc_corp_id_range;
use std::collections::HashMap;

/// Resolve a character's effective corporation and alliance IDs from live snapshot state,
/// falling back to `session` only when the character or synthetic test corp is absent from `snap`.
pub(crate) fn effective_char_corp_and_alliance(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
) -> (Option<i64>, Option<i64>) {
    let corp_id = if let Some(ch) = snap.characters.get(&char_id) {
        if !is_npc_corp_id_range(ch.corporation_id) {
            Some(ch.corporation_id)
        } else if let Some(scid) = session.corporation_id {
            if scid != ch.corporation_id
                && snap
                    .corporations
                    .get(&scid)
                    .map_or(true, |c| {
                        c.ceo_id == char_id
                            || c.members.contains(&char_id)
                            || c.member_roles.contains_key(&char_id)
                    })
            {
                Some(scid)
            } else {
                Some(ch.corporation_id)
            }
        } else {
            Some(ch.corporation_id)
        }
    } else {
        session.corporation_id
    };
    let alliance_id = corp_id
        .and_then(|cid| snap.corporations.get(&cid).map(|c| c.alliance_id))
        .unwrap_or_else(|| {
            snap.characters
                .get(&char_id)
                .and_then(|c| c.alliance_id)
                .or(session.alliance_id)
        });
    (corp_id, alliance_id)
}

/// Check if a character (or their corp/alliance) has membership in an access group.
pub(crate) fn is_in_access_group(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    group_id: i64,
) -> bool {
    let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
    let (corp_id_opt, alliance_id_opt) =
        effective_char_corp_and_alliance(snap, session, char_id);
    if let Some(grp) = ext.owner_groups.get(&group_id) {
        use crate::services::structure_acl_defense_rules::{
            is_acl_creator_active_for_corp, is_acl_role_allowed, is_acl_role_excluded,
        };
        let char_corp = corp_id_opt.unwrap_or(0);
        if let Some(&r) = grp.members.get(&char_id) {
            if is_acl_role_excluded(r) {
                return false;
            }
            if is_acl_role_allowed(r) {
                return grp.owner_corp_id == 0
                    || char_id != grp.creator_id
                    || char_corp == grp.owner_corp_id;
            }
            return false;
        }
        if is_acl_creator_active_for_corp(char_id, char_corp, grp) {
            return true;
        }
        if let Some(cid) = corp_id_opt {
            if let Some(&r) = grp.members.get(&cid) {
                if is_acl_role_excluded(r) {
                    return false;
                }
                if is_acl_role_allowed(r) {
                    return true;
                }
            }
        }
        if let Some(aid) = alliance_id_opt {
            if let Some(&r) = grp.members.get(&aid) {
                if is_acl_role_excluded(r) {
                    return false;
                }
                if is_acl_role_allowed(r) {
                    return true;
                }
            }
        }
        return false;
    }
    if let Some(members) = snap.access_groups.get(&group_id) {
        if members.contains(&char_id) {
            return true;
        }
        if let Some(cid) = corp_id_opt {
            if members.contains(&cid) {
                return true;
            }
        }
        if let Some(aid) = alliance_id_opt {
            if members.contains(&aid) {
                return true;
            }
        }
    }
    false
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("accessGroupBookmarkMgr", "BookmarkStaticLocation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "GetMyActiveBookmarks", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "UpdateBookmark", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "DeleteBookmarks", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "CopyBookmarksToFolderAndSubfolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "MoveBookmarksToFolderAndSubfolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "AddFolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "UpdateFolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "DeleteFolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "CreateSubfolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "UpdateSubfolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "DeleteSubfolder", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "AddToKnownFolders", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "UpdateKnownFolderState", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "RemoveFromKnownFolders", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "GetFolderInfo", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("accessGroupBookmarkMgr", "SearchFoldersWithAdminAccess", RpcDispatchHandler::Async(dispatch_rpc)),
];

/// Dispatches all 17 `accessGroupBookmarkMgr` RPC methods.
pub(crate) async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service != "accessGroupBookmarkMgr" {
        return None;
    }
    match method {
        // parity: rpc:accessGroupBookmarkMgr.BookmarkStaticLocation
        "BookmarkStaticLocation" => {
            Some(ops::handle_bookmark_static_location(ctx, session, args, kwargs).await)
        }

        // parity: rpc:accessGroupBookmarkMgr.GetMyActiveBookmarks
        "GetMyActiveBookmarks" => Some(ops::handle_get_my_active_bookmarks(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.UpdateBookmark
        "UpdateBookmark" => Some(ops::handle_update_bookmark(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.DeleteBookmarks
        "DeleteBookmarks" => Some(ops::handle_delete_bookmarks(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.CopyBookmarksToFolderAndSubfolder
        "CopyBookmarksToFolderAndSubfolder" => {
            Some(ops::handle_copy_move_bookmarks(ctx, session, args, false).await)
        }

        // parity: rpc:accessGroupBookmarkMgr.MoveBookmarksToFolderAndSubfolder
        "MoveBookmarksToFolderAndSubfolder" => {
            Some(ops::handle_copy_move_bookmarks(ctx, session, args, true).await)
        }

        // parity: rpc:accessGroupBookmarkMgr.AddFolder
        "AddFolder" => Some(handle_add_folder(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.UpdateFolder
        "UpdateFolder" => Some(handle_update_folder(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.DeleteFolder
        "DeleteFolder" => Some(handle_delete_folder(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.CreateSubfolder
        "CreateSubfolder" => Some(handle_create_subfolder(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.UpdateSubfolder
        "UpdateSubfolder" => Some(handle_update_subfolder(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.DeleteSubfolder
        "DeleteSubfolder" => Some(handle_delete_subfolder(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.AddToKnownFolders
        "AddToKnownFolders" => Some(handle_known_folders_state(ctx, session, args, true).await),

        // parity: rpc:accessGroupBookmarkMgr.UpdateKnownFolderState
        "UpdateKnownFolderState" => {
            Some(handle_known_folders_state(ctx, session, args, false).await)
        }

        // parity: rpc:accessGroupBookmarkMgr.RemoveFromKnownFolders
        "RemoveFromKnownFolders" => {
            Some(handle_remove_from_known_folders(ctx, session, args).await)
        }

        // parity: rpc:accessGroupBookmarkMgr.GetFolderInfo
        "GetFolderInfo" => Some(handle_get_folder_info(ctx, session, args).await),

        // parity: rpc:accessGroupBookmarkMgr.SearchFoldersWithAdminAccess
        "SearchFoldersWithAdminAccess" => {
            Some(handle_search_folders_with_admin_access(ctx, session, args).await)
        }

        _ => None,
    }
}

pub(crate) const FOLDER_UPDATED: &str = "folderUpdated";
pub(crate) const BOOKMARKS_ADDED: &str = "bookmarksAdded";
pub(crate) const BOOKMARKS_UPDATED: &str = "bookmarksUpdated";
#[allow(dead_code)]
pub(crate) const BOOKMARKS_MOVED: &str = "bookmarksMoved";
pub(crate) const BOOKMARKS_REMOVED: &str = "bookmarksRemoved";
pub(crate) const SUBFOLDER_ADDED: &str = "subfolderAdded";
pub(crate) const SUBFOLDER_UPDATED: &str = "subfolderUpdated";
pub(crate) const SUBFOLDER_REMOVED: &str = "subfolderRemoved";

/// Builds the V24 `OnSharedBookmarksFolderUpdated` `updates` list `[( (folderID,), updateType, updateArgs )]`.
pub(crate) fn acl_folder_updates_rep(
    folder_id: i64,
    update_type: &str,
    update_args: PyRep,
) -> PyRep {
    PyRep::List(vec![PyRep::Tuple(vec![
        PyRep::Tuple(vec![PyRep::Integer(folder_id)]),
        PyRep::String(update_type.to_string()),
        update_args,
    ])])
}

/// Builds the canonical 19-key V24 bookmark `KeyVal` used in `AddToKnownFolders`,
/// `CopyBookmarksToFolderAndSubfolder`, and `OnSharedBookmarksFolderUpdated` (`bookmarksAdded` / `bookmarksUpdated`).
pub(crate) fn shared_bookmark_update_keyval(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    b: &eve_db::BookmarkRecord,
    folder_id: Option<i64>,
    now_ft: i64,
) -> PyRep {
    let (root_folder_id, sfid) = match folder_id {
        Some(fid) => match snap.bookmark_subfolder_parents.get(&fid).copied() {
            Some(parent_fid) => (Some(parent_fid), Some(fid)),
            None => (
                Some(fid),
                snap.bookmark_subfolders
                    .get(&b.bookmark_id)
                    .copied()
                    .filter(|sfid| snap.bookmark_subfolder_parents.get(sfid) == Some(&fid)),
            ),
        },
        None => (None, None),
    };
    let type_id = super::fleet_social_access_group_bookmarks_ops::bookmark_type_id_in_snap(
        ctx,
        snap,
        b.solar_system_id,
        b.item_id,
    );
    let expiry = snap
        .bookmark_expiries
        .get(&b.bookmark_id)
        .copied()
        .filter(|&exp| exp > 0)
        .map(|exp| PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(exp)))
        .unwrap_or(PyRep::None);
    PyRep::keyval([
        ("bookmarkID", PyRep::Integer(b.bookmark_id)),
        ("ownerID", PyRep::Integer(b.owner_id)),
        ("creatorID", PyRep::Integer(b.owner_id)),
        ("itemID", b.item_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("locationID", PyRep::Integer(b.solar_system_id as i64)),
        ("solarSystemID", PyRep::Integer(b.solar_system_id as i64)),
        ("typeID", PyRep::Integer(type_id)),
        ("created", PyRep::Integer(now_ft)),
        ("expiry", expiry),
        (
            "folderID",
            root_folder_id.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
        ("subfolderID", sfid.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("label", PyRep::String(b.label.clone())),
        ("memo", PyRep::String(b.memo.clone())),
        ("note", PyRep::String(b.memo.clone())),
        ("flag", PyRep::Integer(0)),
        ("isShared", PyRep::Bool(b.is_shared)),
        ("x", PyRep::Real(b.x)),
        ("y", PyRep::Real(b.y)),
        ("z", PyRep::Real(b.z)),
    ])
}

/// Builds the canonical 3-key V24 subfolder `KeyVal` used in `AddToKnownFolders` and
/// `OnSharedBookmarksFolderUpdated` (`subfolderAdded`).
pub(crate) fn shared_subfolder_update_keyval(
    subfolder_id: i64,
    folder_id: i64,
    subfolder_name: &str,
) -> PyRep {
    PyRep::keyval([
        ("subfolderID", PyRep::Integer(subfolder_id)),
        ("folderID", PyRep::Integer(folder_id)),
        ("subfolderName", PyRep::String(subfolder_name.to_string())),
    ])
}

#[cfg(test)]
pub(crate) fn acl_folder_updates_arg(
    folder_id: i64,
    update_type: &str,
    update_args: PyRep,
) -> Vec<PyRep> {
    vec![acl_folder_updates_rep(folder_id, update_type, update_args)]
}

/// Emits `OnSharedBookmarksFolderUpdated` only to currently online characters who hold at
/// least `AccessLevel::View` on `folder_id` under `folder_access_level` (enforcing strict
/// ACL-group governance, `ACL_ROLE_EXCLUDED` exclusion, cross-corp ACL delivery, legacy corp
/// fallback when no groups are configured, and zero leakage to unauthorized or NPC-corp members).
pub(crate) fn emit_shared_folder_updated_to_authorized_viewers(
    ctx: &ServerContext,
    folder_id: i64,
    update_type: &str,
    update_args: PyRep,
    caller: Option<(i64, &SessionState)>,
) {
    let Some((eff_folder_id, mut recipient_ids)) = ctx.db.with_snapshot(|snap| {
        let folder = snap.bookmark_folders.get(&folder_id)?;
        let eff_folder = snap
            .bookmark_subfolder_parents
            .get(&folder_id)
            .and_then(|pid| snap.bookmark_folders.get(pid))
            .unwrap_or(folder);
        if !eff_folder.is_shared {
            return None;
        }
        let mut out = Vec::new();
        for c in snap.characters.values() {
            if !ctx.is_character_online(c.character_id, c.user_id) {
                continue;
            }
            let level = match caller {
                Some((caller_id, caller_sess)) if c.character_id == caller_id => {
                    folder_access_level(snap, caller_sess, c.character_id, eff_folder)
                }
                _ => {
                    let rec_sess = SessionState {
                        user_id: Some(c.user_id),
                        character_id: Some(c.character_id),
                        corporation_id: Some(c.corporation_id),
                        alliance_id: c.alliance_id,
                        ..Default::default()
                    };
                    folder_access_level(snap, &rec_sess, c.character_id, eff_folder)
                }
            };
            if level >= AccessLevel::View {
                out.push(c.character_id);
            }
        }
        if out.is_empty() {
            None
        } else {
            Some((eff_folder.folder_id, out))
        }
    }) else {
        return;
    };
    recipient_ids.sort_unstable();
    recipient_ids.dedup();
    let updates = acl_folder_updates_rep(eff_folder_id, update_type, update_args);
    for recipient_id in recipient_ids {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Character(recipient_id),
            "charid",
            crate::router::notify_registry::OnSharedBookmarksFolderUpdated {
                updates: updates.clone(),
            },
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum AccessLevel {
    None = 0,
    View = 1,
    Use = 2,
    Manage = 3,
    Admin = 4,
}

pub(crate) fn folder_access_level(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    f: &BookmarkFolderRecord,
) -> AccessLevel {
    // If this folder is a subfolder, resolve its access via its parent folder
    if let Some(&parent_id) = snap.bookmark_subfolder_parents.get(&f.folder_id) {
        if let Some(parent) = snap.bookmark_folders.get(&parent_id) {
            return folder_access_level(snap, session, char_id, parent);
        }
        return AccessLevel::None;
    }

    if !f.is_shared {
        return if f.owner_id == char_id {
            AccessLevel::Admin
        } else {
            AccessLevel::None
        };
    }

    let mut level = AccessLevel::None;

    if f.admin_group_id.is_some_and(|gid| is_in_access_group(snap, session, char_id, gid)) {
        level = level.max(AccessLevel::Admin);
    }
    if f.manage_group_id.is_some_and(|gid| is_in_access_group(snap, session, char_id, gid)) {
        level = level.max(AccessLevel::Manage);
    }
    if f.use_group_id.is_some_and(|gid| is_in_access_group(snap, session, char_id, gid)) {
        level = level.max(AccessLevel::Use);
    }
    if f.view_group_id.is_some_and(|gid| is_in_access_group(snap, session, char_id, gid)) {
        level = level.max(AccessLevel::View);
    }

    // If any access group was configured, access is strictly governed by groups (no corp override)
    if f.admin_group_id.is_some()
        || f.manage_group_id.is_some()
        || f.use_group_id.is_some()
        || f.view_group_id.is_some()
    {
        return level;
    }

    // Legacy folder fallback (when no access groups are configured)
    let (eff_corp_id, _) = effective_char_corp_and_alliance(snap, session, char_id);
    if let (Some(fcid), Some(scid)) = (f.corporation_id, eff_corp_id) {
        if fcid == scid {
            if has_corp_bookmark_admin_role(snap, session, char_id, scid) {
                level = level.max(AccessLevel::Admin);
            } else {
                level = level.max(AccessLevel::Use);
            }
        }
    }
    if let Some(acl) = snap.bookmark_folder_acls.get(&f.folder_id) {
        if acl.contains(&char_id) {
            level = level.max(AccessLevel::Use);
        }
    }

    level
}

/// `accessGroupBookmarkMgr.AddFolder`
async fn handle_add_folder(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;

    let (is_personal, name, description, admin_gid, manage_gid, use_gid, view_gid, legacy_acls) =
        if args.len() >= 7 {
            let is_pers = args[0].as_bool().unwrap_or(false);
            let n = args[1].as_str().unwrap_or("New Folder");
            let desc = args[2].as_str().unwrap_or("");
            let a_gid = args[3].as_i64();
            let m_gid = args[4].as_i64();
            let u_gid = args[5].as_i64();
            let v_gid = args[6].as_i64();
            (is_pers, n, desc, a_gid, m_gid, u_gid, v_gid, Vec::new())
        } else {
            match args.first() {
                Some(PyRep::Bool(is_pers)) => {
                    let n = args.get(1).and_then(|a| a.as_str()).unwrap_or("Personal Locations");
                    let desc = args.get(2).and_then(|a| a.as_str()).unwrap_or("");
                    (*is_pers, n, desc, None, None, None, None, Vec::new())
                }
                _ => {
                    let n = args.first().and_then(|a| a.as_str()).unwrap_or("New Folder");
                    let is_shared = matches!(args.get(1), Some(PyRep::Bool(true)))
                        || args.get(1).and_then(|a| a.as_i64()).is_some_and(|v| v > 0);
                    let acls = extract_id_list(args.get(2));
                    (!is_shared, n, "", None, None, None, None, acls)
                }
            }
        };

    if !is_personal {
        let db_corp_id = ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&char_id)
                .map(|c| c.corporation_id)
                .filter(|cid| snap.corporations.contains_key(cid))
        });
        if let Some(cid) = db_corp_id {
            session.corporation_id = Some(cid);
        }
        let corp_id = session.corporation_id;
        if args.len() >= 7 {
            let Some(agid) = admin_gid else {
                return Err(BridgeRpcError {
                    code: "BookmarkAccessDenied".into(),
                    message: "Shared folder requires adminGroupID".into(),
                    client_error: None,
                });
            };
            let has_admin_grp = ctx
                .db
                .with_snapshot(|snap| is_in_access_group(snap, session, char_id, agid));
            if !has_admin_grp {
                return Err(BridgeRpcError {
                    code: "BookmarkAccessDenied".into(),
                    message: "Caller lacks admin membership on adminGroupID".into(),
                    client_error: None,
                });
            }
        } else {
            let has_rights = ctx.db.with_snapshot(|snap| {
                if let Some(cid) = corp_id {
                    has_corp_bookmark_admin_role(snap, session, char_id, cid)
                } else {
                    false
                }
            });
            if !has_rights {
                return Err(BridgeRpcError {
                    code: "BookmarkAccessDenied".into(),
                    message: "Only CEO or directors can create shared corp folders".into(),
                    client_error: None,
                });
            }
        }

        let mut acl_ids = legacy_acls;
        for gid in [admin_gid, manage_gid, use_gid, view_gid].into_iter().flatten() {
            if !acl_ids.contains(&gid) {
                acl_ids.push(gid);
            }
        }

        let folder_id = ctx.db.try_with_mut_snapshot(|snap| {
            let shared_count = snap
                .bookmark_folders
                .values()
                .filter(|f| f.is_shared && (corp_id.is_none() || f.corporation_id == corp_id))
                .count();
            if shared_count >= 30 {
                return Err(BridgeRpcError {
                    code: "MaxSharedFoldersReached".into(),
                    message: "Corporation has reached the maximum of 30 shared bookmark folders".into(),
                    client_error: None,
                });
            }
            snap.next_entity_id += 1;
            let id = snap.next_entity_id;
            snap.bookmark_folders.insert(
                id,
                BookmarkFolderRecord {
                    folder_id: id,
                    owner_id: char_id,
                    folder_name: name.to_string(),
                    is_shared: true,
                    corporation_id: corp_id,
                    description: description.to_string(),
                    admin_group_id: admin_gid,
                    manage_group_id: manage_gid,
                    use_group_id: use_gid,
                    view_group_id: view_gid,
                },
            );
            if !acl_ids.is_empty() {
                snap.bookmark_folder_acls.insert(id, acl_ids.clone());
            }
            snap.bookmark_folder_known_by.insert((id, char_id), true);
            Ok(id)
        })?;

        let folder_update_args = PyRep::Tuple(vec![
            PyRep::String(name.to_string()),
            PyRep::String(description.to_string()),
        ]);
        emit_shared_folder_updated_to_authorized_viewers(
            ctx,
            folder_id,
            FOLDER_UPDATED,
            folder_update_args,
            Some((char_id, session)),
        );

        return Ok(PyRep::keyval([
            ("folderID", PyRep::Integer(folder_id)),
            ("folderName", PyRep::String(name.to_string())),
            ("description", PyRep::String(description.to_string())),
            ("ownerID", PyRep::Integer(char_id)),
            ("creatorID", PyRep::Integer(char_id)),
            ("isPersonal", PyRep::Bool(false)),
            ("isShared", PyRep::Bool(true)),
            ("isActive", PyRep::Bool(true)),
            ("accessLevel", PyRep::Integer(4)),
            ("adminGroupID", admin_gid.map(PyRep::Integer).unwrap_or(PyRep::None)),
            ("manageGroupID", manage_gid.map(PyRep::Integer).unwrap_or(PyRep::None)),
            ("useGroupID", use_gid.map(PyRep::Integer).unwrap_or(PyRep::None)),
            ("viewGroupID", view_gid.map(PyRep::Integer).unwrap_or(PyRep::None)),
            (
                "accessGroupIDs",
                PyRep::List(acl_ids.into_iter().map(PyRep::Integer).collect()),
            ),
            ("corporationID", corp_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ]));
    }

    let folder_id = ctx.db.try_with_mut_snapshot(|snap| {
        let personal_root_count = snap
            .bookmark_folders
            .values()
            .filter(|f| {
                f.owner_id == char_id
                    && !f.is_shared
                    && !snap.bookmark_subfolder_parents.contains_key(&f.folder_id)
                    && !f.folder_name.contains('/')
            })
            .count();
        let max_personal = 5;
        if personal_root_count >= max_personal {
            return Err(BridgeRpcError {
                code: "MaxPersonalFoldersReached".into(),
                message: format!("Character has reached the maximum of {max_personal} personal bookmark folders"),
                client_error: None,
            });
        }
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.bookmark_folders.insert(
            id,
            BookmarkFolderRecord {
                folder_id: id,
                owner_id: char_id,
                folder_name: name.to_string(),
                is_shared: false,
                corporation_id: None,
                description: description.to_string(),
                admin_group_id: None,
                manage_group_id: None,
                use_group_id: None,
                view_group_id: None,
            },
        );
        snap.bookmark_folder_known_by.insert((id, char_id), true);
        Ok(id)
    })?;

    Ok(PyRep::keyval([
        ("folderID", PyRep::Integer(folder_id)),
        ("folderName", PyRep::String(name.to_string())),
        ("description", PyRep::String(description.to_string())),
        ("ownerID", PyRep::Integer(char_id)),
        ("creatorID", PyRep::Integer(char_id)),
        ("isPersonal", PyRep::Bool(true)),
        ("isShared", PyRep::Bool(false)),
        ("isActive", PyRep::Bool(true)),
        ("accessLevel", PyRep::Integer(4)),
        ("adminGroupID", PyRep::None),
        ("manageGroupID", PyRep::None),
        ("useGroupID", PyRep::None),
        ("viewGroupID", PyRep::None),
        ("accessGroupIDs", PyRep::List(vec![])),
        ("corporationID", PyRep::None),
    ]))
}

/// `accessGroupBookmarkMgr.UpdateFolder`
async fn handle_update_folder(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let folder_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let new_name = args.get(1).and_then(|a| a.as_str()).unwrap_or("Updated Folder");
    let desc_arg = args.get(2).and_then(|a| a.as_str());
    let admin_gid = args.get(3).and_then(|a| a.as_i64());
    let manage_gid = args.get(4).and_then(|a| a.as_i64());
    let use_gid = args.get(5).and_then(|a| a.as_i64());
    let view_gid = args.get(6).and_then(|a| a.as_i64());

    let (is_shared, eff_desc) = ctx.db.try_with_mut_snapshot(|snap| {
        if snap.bookmark_subfolder_parents.contains_key(&folder_id) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Cannot update subfolder via UpdateFolder; use UpdateSubfolder".into(),
                client_error: None,
            });
        }
        let Some(f_clone) = snap.bookmark_folders.get(&folder_id).cloned() else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Folder {folder_id} not found"),
                client_error: None,
            });
        };
        let lvl = folder_access_level(snap, session, char_id, &f_clone);
        if lvl < AccessLevel::Admin {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Admin access-group rights required to update folder".into(),
                client_error: None,
            });
        }
        let f = snap.bookmark_folders.get_mut(&folder_id).unwrap();
        f.folder_name = new_name.to_string();
        if let Some(desc) = desc_arg {
            f.description = desc.to_string();
        }
        if args.len() >= 7 {
            f.admin_group_id = admin_gid;
            f.manage_group_id = manage_gid;
            f.use_group_id = use_gid;
            f.view_group_id = view_gid;
            let mut acl_ids = Vec::new();
            for gid in [admin_gid, manage_gid, use_gid, view_gid].into_iter().flatten() {
                if !acl_ids.contains(&gid) {
                    acl_ids.push(gid);
                }
            }
            if acl_ids.is_empty() {
                snap.bookmark_folder_acls.remove(&folder_id);
            } else {
                snap.bookmark_folder_acls.insert(folder_id, acl_ids);
            }
        } else if let Some(PyRep::List(acl_list)) = args.get(2) {
            let acl_ids: Vec<i64> = acl_list.iter().filter_map(|x| x.as_i64()).collect();
            if acl_ids.is_empty() {
                snap.bookmark_folder_acls.remove(&folder_id);
            } else {
                snap.bookmark_folder_acls.insert(folder_id, acl_ids);
            }
        }
        Ok((f.is_shared, f.description.clone()))
    })?;

    if is_shared {
        let folder_update_args = PyRep::Tuple(vec![
            PyRep::String(new_name.to_string()),
            PyRep::String(eff_desc.clone()),
        ]);
        emit_shared_folder_updated_to_authorized_viewers(
            ctx,
            folder_id,
            FOLDER_UPDATED,
            folder_update_args,
            Some((char_id, session)),
        );
    }

    let res_access = ctx.db.with_snapshot(|s| {
        s.bookmark_folders
            .get(&folder_id)
            .map(|f| folder_access_level(s, session, char_id, f) as i64)
            .unwrap_or(0)
    });

    if args.len() >= 7 {
        Ok(PyRep::Integer(res_access))
    } else {
        Ok(PyRep::keyval([
            ("folderID", PyRep::Integer(folder_id)),
            ("folderName", PyRep::String(new_name.to_string())),
            ("description", PyRep::String(eff_desc)),
            ("accessLevel", PyRep::Integer(res_access)),
        ]))
    }
}

/// `accessGroupBookmarkMgr.DeleteFolder`
async fn handle_delete_folder(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(folder_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "DeleteFolder requires folderID".into(),
            client_error: None,
        });
    };
    let corp_id_opt = ctx.db.try_with_mut_snapshot(|snap| {
        if snap.bookmark_subfolder_parents.contains_key(&folder_id) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Cannot delete subfolder via DeleteFolder; use DeleteSubfolder".into(),
                client_error: None,
            });
        }
        let Some(f) = snap.bookmark_folders.get(&folder_id).cloned() else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Folder {folder_id} not found"),
                client_error: None,
            });
        };
        let lvl = folder_access_level(snap, session, char_id, &f);
        if lvl < AccessLevel::Admin {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Admin rights required to delete folder".into(),
                client_error: None,
            });
        }
        let child_sfs: Vec<i64> = snap
            .bookmark_subfolder_parents
            .iter()
            .filter_map(|(&sfid, &pfid)| (pfid == folder_id).then_some(sfid))
            .collect();
        for sfid in &child_sfs {
            snap.bookmark_folders.remove(sfid);
            snap.bookmark_subfolder_parents.remove(sfid);
        }
        let bms_to_delete: Vec<i64> = snap
            .bookmarks
            .iter()
            .filter_map(|(&bid, bm)| {
                let in_root = bm.folder_id == Some(folder_id);
                let in_child = bm.folder_id.map_or(false, |fid| child_sfs.contains(&fid))
                    || snap.bookmark_subfolders.get(&bid).map_or(false, |sfid| child_sfs.contains(sfid));
                (in_root || in_child).then_some(bid)
            })
            .collect();
        for bid in &bms_to_delete {
            snap.bookmarks.remove(bid);
            snap.bookmark_subfolders.remove(bid);
            snap.bookmark_expiries.remove(bid);
        }
        snap.bookmark_subfolders.retain(|_, sfid| !child_sfs.contains(sfid));
        snap.bookmark_folders.remove(&folder_id);
        snap.bookmark_folder_acls.remove(&folder_id);
        snap.bookmark_folder_known_by.retain(|&(fid, _), _| fid != folder_id);
        Ok(f.corporation_id)
    })?;

    if let Some(cid) = corp_id_opt {
        ctx.emit_typed(
            NotificationTarget::Corporation(cid),
            crate::router::notify_registry::OnSharedBookmarksFolderDeleted { folder_id },
        );
    }
    Ok(PyRep::keyval([
        ("folderID", PyRep::Integer(folder_id)),
        ("deleted", PyRep::Bool(true)),
    ]))
}

/// `accessGroupBookmarkMgr.CreateSubfolder`
async fn handle_create_subfolder(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(parent_folder_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "CreateSubfolder requires parent folderID".into(),
            client_error: None,
        });
    };
    let sub_name = args.get(1).and_then(|a| a.as_str()).unwrap_or("Subfolder");

    let (id, full_name, is_shared) = ctx.db.try_with_mut_snapshot(|snap| {
        if snap.bookmark_subfolder_parents.contains_key(&parent_folder_id) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Cannot create a subfolder within a subfolder".into(),
                client_error: None,
            });
        }
        let Some(parent) = snap.bookmark_folders.get(&parent_folder_id).cloned() else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Parent folder {parent_folder_id} not found"),
                client_error: None,
            });
        };
        let lvl = folder_access_level(snap, session, char_id, &parent);
        if lvl < AccessLevel::Manage {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Manage rights required on parent folder to create subfolder".into(),
                client_error: None,
            });
        }
        let prefix = format!("{}/", parent.folder_name);
        let sub_count = snap
            .bookmark_folders
            .values()
            .filter(|f| {
                snap.bookmark_subfolder_parents.get(&f.folder_id) == Some(&parent_folder_id)
                    || (f.owner_id == char_id && f.folder_name.starts_with(&prefix))
            })
            .count();
        let max_subs = if parent.is_shared { 30 } else { 5 };
        if sub_count >= max_subs {
            return Err(BridgeRpcError {
                code: "MaxSubfoldersReached".into(),
                message: format!("Maximum of {max_subs} subfolders reached"),
                client_error: None,
            });
        }
        let full = format!("{}/{sub_name}", parent.folder_name);
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.bookmark_folders.insert(
            id,
            BookmarkFolderRecord {
                folder_id: id,
                owner_id: char_id,
                folder_name: full.clone(),
                is_shared: parent.is_shared,
                corporation_id: parent.corporation_id,
                ..Default::default()
            },
        );
        snap.bookmark_subfolder_parents.insert(id, parent_folder_id);
        Ok((id, full, parent.is_shared))
    })?;

    if is_shared {
        emit_shared_folder_updated_to_authorized_viewers(
            ctx,
            parent_folder_id,
            SUBFOLDER_ADDED,
            shared_subfolder_update_keyval(id, parent_folder_id, sub_name),
            Some((char_id, session)),
        );
    }

    Ok(PyRep::keyval([
        ("subfolderID", PyRep::Integer(id)),
        ("folderID", PyRep::Integer(id)),
        ("parentFolderID", PyRep::Integer(parent_folder_id)),
        ("subfolderName", PyRep::String(sub_name.to_string())),
        ("folderName", PyRep::String(full_name)),
    ]))
}

/// `accessGroupBookmarkMgr.UpdateSubfolder`
async fn handle_update_subfolder(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (parent_id_opt, subfolder_id, sub_name) = if args.len() >= 3 {
        (
            args[0].as_i64(),
            args[1].as_i64().unwrap_or(0),
            args[2].as_str().unwrap_or("Subfolder"),
        )
    } else {
        let first = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
        let n = args.get(1).and_then(|a| a.as_str()).unwrap_or("Subfolder");
        (None, first, n)
    };

    let (sfid, pfid, full_name, is_shared) = ctx.db.try_with_mut_snapshot(|snap| {
        let mut actual_sfid = subfolder_id;
        if parent_id_opt.is_none() && !snap.bookmark_subfolder_parents.contains_key(&actual_sfid) {
            let mut children: Vec<i64> = snap
                .bookmark_subfolder_parents
                .iter()
                .filter_map(|(&child_sf, &p)| if p == actual_sfid { Some(child_sf) } else { None })
                .collect();
            children.sort_unstable();
            if let Some(&child_sf) = children.first() {
                actual_sfid = child_sf;
            }
        }
        let pfid = snap.bookmark_subfolder_parents.get(&actual_sfid).copied().or(parent_id_opt).unwrap_or(0);
        if let Some(req_pfid) = parent_id_opt {
            if snap.bookmark_subfolder_parents.get(&actual_sfid) != Some(&req_pfid) {
                return Err(BridgeRpcError {
                    code: "UserError".into(),
                    message: "Subfolder does not belong to specified folder".into(),
                    client_error: None,
                });
            }
        } else if !snap.bookmark_subfolder_parents.contains_key(&actual_sfid) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Subfolder {actual_sfid} not found"),
                client_error: None,
            });
        }
        let Some(parent) = snap.bookmark_folders.get(&pfid).cloned() else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Parent folder {pfid} not found"),
                client_error: None,
            });
        };
        let lvl = folder_access_level(snap, session, char_id, &parent);
        if lvl < AccessLevel::Manage {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Manage rights required on parent folder to update subfolder".into(),
                client_error: None,
            });
        }
        let full = format!("{}/{sub_name}", parent.folder_name);
        if let Some(sf) = snap.bookmark_folders.get_mut(&actual_sfid) {
            sf.folder_name = full.clone();
        } else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Subfolder {actual_sfid} record not found"),
                client_error: None,
            });
        }
        Ok((actual_sfid, pfid, full, parent.is_shared))
    })?;

    if is_shared {
        emit_shared_folder_updated_to_authorized_viewers(
            ctx,
            pfid,
            SUBFOLDER_UPDATED,
            PyRep::Tuple(vec![
                PyRep::Integer(sfid),
                PyRep::String(sub_name.to_string()),
            ]),
            Some((char_id, session)),
        );
    }

    Ok(PyRep::keyval([
        ("subfolderID", PyRep::Integer(sfid)),
        ("folderID", PyRep::Integer(sfid)),
        ("parentFolderID", PyRep::Integer(pfid)),
        ("subfolderName", PyRep::String(sub_name.to_string())),
        ("folderName", PyRep::String(full_name)),
    ]))
}

/// `accessGroupBookmarkMgr.DeleteSubfolder`
async fn handle_delete_subfolder(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (parent_id_opt, subfolder_id) = if args.len() >= 2 {
        (args[0].as_i64(), args[1].as_i64().unwrap_or(0))
    } else {
        let sid = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
        (None, sid)
    };

    let (sfid, pfid, is_shared) = ctx.db.try_with_mut_snapshot(|snap| {
        let pfid = snap.bookmark_subfolder_parents.get(&subfolder_id).copied().or(parent_id_opt).unwrap_or(0);
        if let Some(req_pfid) = parent_id_opt {
            if snap.bookmark_subfolder_parents.get(&subfolder_id) != Some(&req_pfid) {
                return Err(BridgeRpcError {
                    code: "UserError".into(),
                    message: "Subfolder does not belong to specified folder".into(),
                    client_error: None,
                });
            }
        } else if !snap.bookmark_subfolder_parents.contains_key(&subfolder_id) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Subfolder {subfolder_id} not found"),
                client_error: None,
            });
        }
        let Some(parent) = snap.bookmark_folders.get(&pfid).cloned() else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Parent folder {pfid} not found"),
                client_error: None,
            });
        };
        let lvl = folder_access_level(snap, session, char_id, &parent);
        if lvl < AccessLevel::Manage {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Manage rights required on parent folder to delete subfolder".into(),
                client_error: None,
            });
        }
        snap.bookmark_folders.remove(&subfolder_id);
        snap.bookmark_subfolder_parents.remove(&subfolder_id);
        let bms_to_delete: Vec<i64> = snap
            .bookmarks
            .iter()
            .filter_map(|(&bid, bm)| {
                let in_sub = bm.folder_id == Some(subfolder_id)
                    || snap.bookmark_subfolders.get(&bid) == Some(&subfolder_id);
                in_sub.then_some(bid)
            })
            .collect();
        for bid in &bms_to_delete {
            snap.bookmarks.remove(bid);
            snap.bookmark_subfolders.remove(bid);
            snap.bookmark_expiries.remove(bid);
        }
        snap.bookmark_subfolders.retain(|_, sfid| *sfid != subfolder_id);
        Ok((subfolder_id, pfid, parent.is_shared))
    })?;

    if is_shared {
        emit_shared_folder_updated_to_authorized_viewers(
            ctx,
            pfid,
            SUBFOLDER_REMOVED,
            PyRep::Integer(sfid),
            Some((char_id, session)),
        );
    }

    Ok(PyRep::List(vec![PyRep::Integer(sfid)]))
}

/// `accessGroupBookmarkMgr.AddToKnownFolders` / `UpdateKnownFolderState`
async fn handle_known_folders_state(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    is_add: bool,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(folder_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "Known folders operation requires folderID".into(),
            client_error: None,
        });
    };
    let active = if is_add {
        args.get(1).map(|a| matches!(a, PyRep::Bool(true) | PyRep::Integer(1))).unwrap_or(true)
    } else {
        args.get(1).map(|a| matches!(a, PyRep::Bool(true) | PyRep::Integer(1))).unwrap_or(false)
    };

    let (folder_rec, access_lvl) = ctx.db.with_snapshot(|snap| {
        if snap.bookmark_subfolder_parents.contains_key(&folder_id) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Cannot add subfolder to known folders".into(),
                client_error: None,
            });
        }
        let Some(f) = snap.bookmark_folders.get(&folder_id) else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Folder {folder_id} not found"),
                client_error: None,
            });
        };
        if !is_add && !snap.bookmark_folder_known_by.contains_key(&(folder_id, char_id)) {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Folder is not in known folders".into(),
                client_error: None,
            });
        }
        let lvl = folder_access_level(snap, session, char_id, f);
        if lvl < AccessLevel::View {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Character lacks view access-group rights to subscribe to this folder".into(),
                client_error: None,
            });
        }
        Ok((f.clone(), lvl as i64))
    })?;

    let now_unix = ctx.now_unix();
    sweep_expired_bookmarks_and_notify(ctx, now_unix);
    ctx.db.try_with_mut_snapshot(|snap| {
        let current_active = snap
            .bookmark_folder_known_by
            .iter()
            .filter(|(&(fid, cid), &act)| cid == char_id && fid != folder_id && act)
            .count();
        if active && current_active >= 3 {
            return Err(BridgeRpcError {
                code: "MaxActiveSharedFoldersReached".into(),
                message: "Maximum of 3 online shared bookmark folders reached".into(),
                client_error: None,
            });
        }
        snap.bookmark_folder_known_by.insert((folder_id, char_id), active);
        Ok(())
    })?;

    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSharedBookmarksFoldersAccessChanged {
            access_changed: PyRep::Dict(vec![(
                PyRep::Integer(folder_id),
                PyRep::Integer(if active { 1 } else { 0 }),
            )]),
        },
    );
    let folder_update_args = PyRep::Tuple(vec![
        PyRep::String(folder_rec.folder_name.clone()),
        PyRep::String(folder_rec.description.clone()),
    ]);
    ctx.emit_typed_with_id_type(
        NotificationTarget::Character(char_id),
        "charid",
        crate::router::notify_registry::OnSharedBookmarksFolderUpdated {
            updates: acl_folder_updates_rep(folder_id, FOLDER_UPDATED, folder_update_args),
        },
    );

    let now_ft = crate::sp6_lifecycle::unix_to_filetime(now_unix);
    let (bms, subfolders) = ctx.db.with_snapshot(|snap| {
        let bms: Vec<PyRep> = if !active {
            Vec::new()
        } else {
            snap.bookmarks
                .values()
                .filter(|b| {
                    b.folder_id == Some(folder_id)
                        && !is_bookmark_expired_in_snap(snap, b.bookmark_id, now_unix)
                })
                .map(|b| shared_bookmark_update_keyval(ctx, snap, b, Some(folder_id), now_ft))
                .collect()
        };

        let subs: Vec<PyRep> = if !active {
            Vec::new()
        } else {
            snap.bookmark_subfolder_parents
                .iter()
                .filter_map(|(&sfid, &pfid)| {
                    if pfid == folder_id {
                        let sub_name = snap
                            .bookmark_folders
                            .get(&sfid)
                            .map(|f| {
                                let prefix = format!("{}/", folder_rec.folder_name);
                                f.folder_name
                                    .strip_prefix(&prefix)
                                    .or_else(|| f.folder_name.split_once('/').map(|(_, rest)| rest))
                                    .unwrap_or(&f.folder_name)
                                    .to_string()
                            })
                            .unwrap_or_else(|| format!("Subfolder {sfid}"));
                        Some(shared_subfolder_update_keyval(sfid, folder_id, &sub_name))
                    } else {
                        None
                    }
                })
                .collect()
        };

        (bms, subs)
    });

    let acl = ctx.db.with_snapshot(|snap| {
        snap.bookmark_folder_acls.get(&folder_id).cloned().unwrap_or_default()
    });

    let folder_obj = PyRep::keyval([
        ("folderID", PyRep::Integer(folder_id)),
        ("folderName", PyRep::String(folder_rec.folder_name)),
        ("description", PyRep::String(folder_rec.description)),
        ("ownerID", PyRep::Integer(folder_rec.owner_id)),
        ("creatorID", PyRep::Integer(folder_rec.owner_id)),
        ("isPersonal", PyRep::Bool(!folder_rec.is_shared)),
        ("isShared", PyRep::Bool(folder_rec.is_shared)),
        ("isActive", PyRep::Bool(active)),
        ("accessLevel", PyRep::Integer(access_lvl)),
        ("adminGroupID", folder_rec.admin_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("manageGroupID", folder_rec.manage_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("useGroupID", folder_rec.use_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("viewGroupID", folder_rec.view_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        (
            "accessGroupIDs",
            PyRep::List(acl.into_iter().map(PyRep::Integer).collect()),
        ),
        ("corporationID", folder_rec.corporation_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
    ]);

    Ok(PyRep::Tuple(vec![
        folder_obj,
        PyRep::List(bms),
        PyRep::List(subfolders),
    ]))
}

pub(crate) fn remove_from_known_folders_common(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    folder_id: i64,
    make_not_found: fn(i64) -> BridgeRpcError,
) -> Result<PyRep, BridgeRpcError> {
    let visible_meta = ctx.db.try_with_mut_snapshot(|snap| {
        if snap.bookmark_subfolder_parents.contains_key(&folder_id) {
            return Err(make_not_found(folder_id));
        }
        let Some(f) = snap.bookmark_folders.get(&folder_id).cloned() else {
            return Err(make_not_found(folder_id));
        };
        let was_known = snap.bookmark_folder_known_by.contains_key(&(folder_id, char_id));
        let has_view_access = folder_access_level(snap, session, char_id, &f) >= AccessLevel::View;
        if !was_known && !has_view_access {
            return Err(BridgeRpcError::with_client_error(
                "BookmarkFolderAccessDenied",
                format!("Folder {folder_id} not accessible"),
                eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
            ));
        }
        snap.bookmark_folder_known_by.remove(&(folder_id, char_id));
        Ok(has_view_access.then_some((f.folder_name, f.description)))
    })?;
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSharedBookmarksFoldersAccessLost {
            folder_ids: vec![folder_id],
        },
    );
    if let Some((folder_name, description)) = visible_meta {
        ctx.emit_typed_with_id_type(
            NotificationTarget::Character(char_id),
            "charid",
            crate::router::notify_registry::OnSharedBookmarksFolderUpdated {
                updates: acl_folder_updates_rep(
                    folder_id,
                    FOLDER_UPDATED,
                    PyRep::Tuple(vec![
                        PyRep::String(folder_name),
                        PyRep::String(description),
                    ]),
                ),
            },
        );
    }
    Ok(PyRep::keyval([
        ("folderID", PyRep::Integer(folder_id)),
        ("subscribed", PyRep::Bool(false)),
    ]))
}

/// `accessGroupBookmarkMgr.RemoveFromKnownFolders`
async fn handle_remove_from_known_folders(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(folder_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "RemoveFromKnownFolders requires folderID".into(),
            client_error: None,
        });
    };
    remove_from_known_folders_common(ctx, session, char_id, folder_id, |fid| BridgeRpcError {
        code: "UserError".into(),
        message: format!("Folder {fid} not found"),
        client_error: None,
    })
}

/// `accessGroupBookmarkMgr.GetFolderInfo`
async fn handle_get_folder_info(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(target_fid) = args.first().and_then(|a| a.as_i64()) else {
        return Err(BridgeRpcError {
            code: "UserError".into(),
            message: "GetFolderInfo requires folderID".into(),
            client_error: None,
        });
    };

    let (f, lvl) = ctx.db.with_snapshot(|snap| {
        let Some(f) = snap.bookmark_folders.get(&target_fid) else {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: format!("Folder {target_fid} not found"),
                client_error: None,
            });
        };
        let lvl = folder_access_level(snap, session, char_id, f);
        if lvl < AccessLevel::View {
            return Err(BridgeRpcError {
                code: "UserError".into(),
                message: "Folder not visible".into(),
                client_error: None,
            });
        }
        Ok((f.clone(), lvl as i64))
    })?;

    let acl = ctx.db.with_snapshot(|snap| {
        snap.bookmark_folder_acls.get(&target_fid).cloned().unwrap_or_default()
    });

    Ok(PyRep::keyval([
        ("folderID", PyRep::Integer(f.folder_id)),
        ("folderName", PyRep::String(f.folder_name)),
        ("description", PyRep::String(f.description)),
        ("creatorID", PyRep::Integer(f.owner_id)),
        ("ownerID", PyRep::Integer(f.owner_id)),
        ("isPersonal", PyRep::Bool(!f.is_shared)),
        ("isShared", PyRep::Bool(f.is_shared)),
        ("adminGroupID", f.admin_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("manageGroupID", f.manage_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("useGroupID", f.use_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("viewGroupID", f.view_group_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("accessLevel", PyRep::Integer(lvl)),
        (
            "accessGroupIDs",
            PyRep::List(acl.into_iter().map(PyRep::Integer).collect()),
        ),
        ("corporationID", f.corporation_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
    ]))
}

/// `accessGroupBookmarkMgr.SearchFoldersWithAdminAccess`
async fn handle_search_folders_with_admin_access(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let search_text = args.first().and_then(|a| a.as_str()).unwrap_or("");

    let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
        snap.bookmark_folders
            .values()
            .filter(|f| {
                f.is_shared
                    && !snap.bookmark_subfolder_parents.contains_key(&f.folder_id)
                    && (search_text.is_empty()
                        || f.folder_name.to_lowercase().contains(&search_text.to_lowercase()))
                    && folder_access_level(snap, session, char_id, f) >= AccessLevel::Admin
            })
            .map(|f| {
                let acl = snap.bookmark_folder_acls.get(&f.folder_id).cloned().unwrap_or_default();
                vec![
                    PyRep::Integer(f.folder_id),
                    PyRep::String(f.folder_name.clone()),
                    PyRep::Integer(f.owner_id),
                    PyRep::Bool(f.is_shared),
                    f.corporation_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                    PyRep::List(acl.into_iter().map(PyRep::Integer).collect()),
                    PyRep::Integer(4),
                ]
            })
            .collect()
    });

    Ok(PyRep::rowset(
        vec![
            "folderID", "folderName", "ownerID", "isShared", "corporationID",
            "accessGroupIDs", "accessLevel",
        ],
        rows,
    ))
}

#[cfg(test)] #[path = "fleet_social_access_group_bookmarks_tests.rs"]
mod fleet_social_access_group_bookmarks_tests;

