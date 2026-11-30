//! `structure_acl_defense_rules` — Structure Access Lists (ACLs), Docking Access Control,
//! Structure Boarding/Eject, Auto-Defense Targeting Settings, Anchor Restrictions,
//! EWAR Immunity, Fitting State Locks, and Mobile Cynosural Inhibitors (`feat:structures.*`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::WorldStateSnapshot;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ItemQty, PyRep};
use eve_sde::classification::{is_player_corporation, is_structure_id};
use glam::DVec3;
use std::collections::HashMap;

use super::station_structure::structure_lifecycle as life;
use super::station_structure::structure_upwell_ops::{
    self as ops, load_ext_state, save_ext_state,
};

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

fn arg_i64(args: &[PyRep], idx: usize) -> Option<i64> {
    args.get(idx).and_then(|a| match a {
        PyRep::Integer(i) => Some(*i),
        _ => None,
    })
}

// ============================================================================
// 1. Structure Access Lists (`feat:structures.access-lists`)
// ============================================================================

pub const ACL_ROLE_NONE: i64 = -1;
pub const ACL_ROLE_MEMBER: i64 = 0;
pub const ACL_ROLE_MANAGER: i64 = 1;
pub const ACL_ROLE_ADMIN: i64 = 2;
pub const ACL_ROLE_EXCLUDED: i64 = 3;
pub const ACL_ROLE_BLOCKED: i64 = ACL_ROLE_EXCLUDED;

#[inline]
pub fn is_acl_role_excluded(role: i64) -> bool {
    role == ACL_ROLE_EXCLUDED || role < 0
}

#[inline]
pub fn is_acl_role_allowed(role: i64) -> bool {
    matches!(role, ACL_ROLE_MEMBER | ACL_ROLE_MANAGER | ACL_ROLE_ADMIN)
}

#[inline]
pub fn normalize_acl_role_value(raw: i64) -> Result<i64, BridgeRpcError> {
    match raw {
        -1 | ACL_ROLE_EXCLUDED => Ok(ACL_ROLE_EXCLUDED),
        ACL_ROLE_MEMBER | ACL_ROLE_MANAGER | ACL_ROLE_ADMIN => Ok(raw),
        other => Err(err(
            "InvalidAclRole",
            format!("Role {other} is not a valid V24 ACL membershipType (0=Member, 1=Manager, 2=Admin, 3=Excluded)"),
        )),
    }
}

pub fn is_acl_creator_active_for_corp(
    char_id: i64,
    char_corp: i64,
    grp: &ops::AccessGroupRecord,
) -> bool {
    grp.creator_id == char_id
        && (grp.owner_corp_id == 0 || char_corp == grp.owner_corp_id)
        && !grp
            .members
            .get(&char_id)
            .copied()
            .is_some_and(is_acl_role_excluded)
}

pub fn is_acl_admin(char_id: i64, char_corp: i64, grp: &ops::AccessGroupRecord) -> bool {
    is_acl_creator_active_for_corp(char_id, char_corp, grp)
        || (grp.members.get(&char_id).copied() == Some(ACL_ROLE_ADMIN)
            && (grp.owner_corp_id == 0 || char_id != grp.creator_id || char_corp == grp.owner_corp_id))
}

pub fn is_acl_manager_or_admin(char_id: i64, char_corp: i64, grp: &ops::AccessGroupRecord) -> bool {
    is_acl_admin(char_id, char_corp, grp)
        || (grp.members.get(&char_id).copied() == Some(ACL_ROLE_MANAGER)
            && (grp.owner_corp_id == 0 || char_id != grp.creator_id || char_corp == grp.owner_corp_id))
}

/// Synchronizes docking `allowed_*` / `blocked_*` sets on `pid` after modifying `entity_id`
/// inside `group_id`, preserving cross-group exclusions/grants and ignoring defense-only groups.
pub(crate) fn sync_profile_docking_entity_after_group_edit(
    ext: &mut ops::StructureExtendedState,
    pid: i64,
    group_id: i64,
    entity_id: i64,
    is_ally: bool,
    is_corp: bool,
    new_role: Option<i64>,
) {
    if entity_id == 0 {
        return;
    }
    let Some(attached_gids) = ext
        .profiles_by_id
        .get(&pid)
        .filter(|p| p.access_group_ids.contains(&group_id))
        .map(|p| p.access_group_ids.iter().copied().collect::<Vec<_>>())
    else {
        return;
    };
    let still_excluded_in_other = attached_gids.iter().any(|&gid| {
        gid != group_id
            && ext
                .owner_groups
                .get(&gid)
                .and_then(|g| g.members.get(&entity_id))
                .copied()
                .is_some_and(is_acl_role_excluded)
    });
    let still_allowed_in_other = attached_gids.iter().any(|&gid| {
        gid != group_id
            && ext
                .owner_groups
                .get(&gid)
                .and_then(|g| g.members.get(&entity_id))
                .copied()
                .is_some_and(is_acl_role_allowed)
    });
    let Some(prof) = ext.profiles_by_id.get_mut(&pid) else {
        return;
    };
    match new_role {
        Some(role) if is_acl_role_excluded(role) => {
            ops::apply_entity_to_profile(prof, entity_id, is_ally, is_corp, true, true);
            if !still_allowed_in_other {
                ops::apply_entity_to_profile(prof, entity_id, is_ally, is_corp, false, false);
            }
        }
        Some(_) => {
            ops::apply_entity_to_profile(prof, entity_id, is_ally, is_corp, false, true);
            if !still_excluded_in_other {
                ops::apply_entity_to_profile(prof, entity_id, is_ally, is_corp, true, false);
            }
        }
        None => {
            if !still_allowed_in_other {
                ops::apply_entity_to_profile(prof, entity_id, is_ally, is_corp, false, false);
            }
            if !still_excluded_in_other {
                ops::apply_entity_to_profile(prof, entity_id, is_ally, is_corp, true, false);
            }
        }
    }
}

/// Handles `ownerGroupManager.UpdateMembershipTypes(groupID, memberIDs, membershipType)`
/// (`eve/client/script/ui/structure/accessGroups/accessGroupsController.pyj`).
pub fn handle_set_member_role(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let group_id = arg_i64(args, 0).ok_or_else(|| err("MissingGroupId", "UpdateMembershipTypes requires groupID"))?;
    let default_role = arg_i64(args, 2).unwrap_or(ACL_ROLE_MEMBER);
    let raw_updates: Vec<(i64, i64)> = match args.get(1) {
        Some(PyRep::List(items)) | Some(PyRep::Tuple(items)) => {
            let ids: Vec<i64> = items.iter().filter_map(|v| v.as_i64()).collect();
            if ids.is_empty() {
                return Err(err("MissingEntityId", "UpdateMembershipTypes requires memberIDs"));
            }
            ids.into_iter().map(|id| (id, default_role)).collect()
        }
        Some(PyRep::Dict(entries)) => {
            let pairs: Vec<(i64, i64)> = entries
                .iter()
                .filter_map(|(k, v)| Some((k.as_i64()?, v.as_i64().unwrap_or(default_role))))
                .collect();
            if pairs.is_empty() {
                return Err(err("MissingEntityId", "UpdateMembershipTypes requires memberIDs"));
            }
            pairs
        }
        _ => {
            let eid = arg_i64(args, 1).ok_or_else(|| err("MissingEntityId", "UpdateMembershipTypes requires memberIDs"))?;
            vec![(eid, default_role)]
        }
    };
    let mut updates = Vec::with_capacity(raw_updates.len());
    for (eid, raw_role) in raw_updates {
        updates.push((eid, normalize_acl_role_value(raw_role)?));
    }

    let (notify_corp, released) = ctx.db.try_with_mut_snapshot(|snap| {
        let mut classified = Vec::with_capacity(updates.len());
        for &(entity_id, role) in &updates {
            let (is_ally, is_corp, _) = ops::validate_and_classify_entity(snap, entity_id)?;
            classified.push((entity_id, role, is_ally, is_corp));
        }
        let mut ext = load_ext_state(snap);
        let grp = ext.owner_groups.get(&group_id).ok_or_else(|| err("AccessGroupNotFound", format!("Group {group_id} not found")))?;

        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .or(session.corporation_id)
            .unwrap_or(0);
        let is_active_corp_dir = grp.owner_corp_id != 0
            && ops::require_corp_profile_manager(snap, session, char_id, grp.owner_corp_id).is_ok();
        let is_admin_or_dir = is_acl_admin(char_id, caller_corp, grp)
            || is_active_corp_dir
            || session.has_gm_role();
        if !is_admin_or_dir && !is_acl_manager_or_admin(char_id, caller_corp, grp) {
            return Err(err("InsufficientCorpRoles", "Caller lacks manager permissions in this access group"));
        }
        let creator_in_owner_corp = grp.owner_corp_id != 0
            && snap
                .characters
                .get(&grp.creator_id)
                .is_some_and(|c| c.corporation_id == grp.owner_corp_id);
        let can_override_creator = session.has_gm_role()
            || (is_active_corp_dir && (char_id != grp.creator_id || !creator_in_owner_corp));
        for &(entity_id, role, _, _) in &classified {
            let target_existing_role = grp.members.get(&entity_id).copied().unwrap_or(0);
            if entity_id == grp.creator_id && role != ACL_ROLE_ADMIN && !can_override_creator {
                return Err(err("InsufficientCorpRoles", "Cannot demote or block access group creator"));
            }
            if (matches!(role, ACL_ROLE_ADMIN | ACL_ROLE_MANAGER)
                || entity_id == grp.creator_id
                || matches!(target_existing_role, ACL_ROLE_ADMIN | ACL_ROLE_MANAGER))
                && !is_admin_or_dir
            {
                return Err(err("InsufficientCorpRoles", "Modifying admin or manager role requires ACL Admin or Director"));
            }
        }

        let owner_corp = grp.owner_corp_id;
        if let Some(grp_mut) = ext.owner_groups.get_mut(&group_id) {
            for &(entity_id, role, _, _) in &classified {
                grp_mut.members.insert(entity_id, role);
            }
        }

        let linked_pids: Vec<i64> = ext
            .profiles_by_id
            .values()
            .filter(|p| {
                p.access_group_ids.contains(&group_id)
                    || p.defense_group_ids.contains(&group_id)
                    || p.service_acl_rules.values().any(|rows| rows.iter().any(|&(gid, _)| gid == group_id))
            })
            .map(|p| p.profile_id)
            .collect();

        for pid in linked_pids {
            for &(entity_id, role, is_ally, is_corp) in &classified {
                sync_profile_docking_entity_after_group_edit(&mut ext, pid, group_id, entity_id, is_ally, is_corp, Some(role));
            }
            ops::sync_assigned_structures_for_profile(&mut ext, pid);
        }

        save_ext_state(snap, &ext);
        let released = crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(snap);
        Ok((owner_corp, released))
    })?;

    crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    if notify_corp > 0 {
        ctx.emit_typed(
            crate::router::NotificationTarget::Corporation(notify_corp),
            crate::router::notify_registry::OnOwnerGroupsUpdated {
                changed_groups: PyRep::Dict(vec![(PyRep::Integer(group_id), PyRep::Integer(1))]),
            },
        );
    }
    Ok(PyRep::Bool(true))
}

pub fn handle_edit_group(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let group_id = arg_i64(args, 0).ok_or_else(|| err("MissingGroupId", "EditGroup requires groupID"))?;
    let name = args.get(1).and_then(|a| a.as_str()).map(str::to_string);
    let desc = args.get(2).and_then(|a| a.as_str()).map(str::to_string);

    ctx.db.try_with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let grp = ext.owner_groups.get(&group_id).ok_or_else(|| err("AccessGroupNotFound", format!("Group {group_id} not found")))?;
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .or(session.corporation_id)
            .unwrap_or(0);
        let is_admin_or_dir = is_acl_admin(char_id, caller_corp, grp)
            || (grp.owner_corp_id != 0 && ops::require_corp_profile_manager(snap, session, char_id, grp.owner_corp_id).is_ok())
            || session.has_gm_role();

        if !is_admin_or_dir {
            return Err(err("InsufficientCorpRoles", "Editing access group requires ACL Admin or Director"));
        }
        if let Some(grp_mut) = ext.owner_groups.get_mut(&group_id) {
            if let Some(n) = name {
                grp_mut.name = n;
            }
            if let Some(d) = desc {
                grp_mut.description = d;
            }
        }
        save_ext_state(snap, &ext);
        Ok(())
    })?;
    Ok(PyRep::Bool(true))
}

fn can_view_owner_group(
    char_id: i64,
    caller_corp: i64,
    caller_alliance: i64,
    grp: &ops::AccessGroupRecord,
) -> bool {
    let explicitly_excluded = grp
        .members
        .get(&char_id)
        .copied()
        .is_some_and(is_acl_role_excluded);
    !explicitly_excluded
        && (is_acl_creator_active_for_corp(char_id, caller_corp, grp)
            || (grp.members.get(&char_id).copied().is_some_and(is_acl_role_allowed)
                && (grp.owner_corp_id == 0 || char_id != grp.creator_id || grp.owner_corp_id == caller_corp))
            || (caller_corp != 0 && grp.members.get(&caller_corp).copied().is_some_and(is_acl_role_allowed))
            || (caller_alliance != 0 && grp.members.get(&caller_alliance).copied().is_some_and(is_acl_role_allowed))
            || (grp.owner_corp_id != 0 && grp.owner_corp_id == caller_corp))
}

fn can_view_owner_group_or_public(
    char_id: i64,
    caller_corp: i64,
    caller_alliance: i64,
    is_gm: bool,
    grp: &ops::AccessGroupRecord,
) -> bool {
    if is_gm {
        return true;
    }
    let explicitly_excluded = grp
        .members
        .get(&char_id)
        .copied()
        .is_some_and(is_acl_role_excluded);
    if explicitly_excluded {
        return false;
    }
    can_view_owner_group(char_id, caller_corp, caller_alliance, grp)
        || grp.members.get(&0).copied().is_some_and(is_acl_role_allowed)
}

fn caller_group_membership_type(
    char_id: i64,
    caller_corp: i64,
    caller_alliance: i64,
    grp: &ops::AccessGroupRecord,
) -> i64 {
    if grp.members.get(&char_id).copied().is_some_and(is_acl_role_excluded) {
        return ACL_ROLE_EXCLUDED;
    }
    if is_acl_admin(char_id, caller_corp, grp) {
        return ACL_ROLE_ADMIN;
    }
    if is_acl_manager_or_admin(char_id, caller_corp, grp) {
        return ACL_ROLE_MANAGER;
    }
    if let Some(&role) = grp.members.get(&char_id).filter(|&&r| is_acl_role_allowed(r)) {
        return role;
    }
    let best_org = [caller_corp, caller_alliance]
        .into_iter()
        .filter(|&id| id != 0)
        .filter_map(|id| grp.members.get(&id).copied().filter(|&r| is_acl_role_allowed(r)))
        .max();
    if let Some(role) = best_org {
        return role;
    }
    if grp.owner_corp_id != 0 && grp.owner_corp_id == caller_corp {
        return ACL_ROLE_MEMBER;
    }
    ACL_ROLE_NONE
}

/// Builds the V24 `ownerGroupManager` `KeyVal` entry shared by `GetGroup`, `GetGroupsMany`, and `GetMyGroups`.
fn build_owner_group_keyval(
    grp: &ops::AccessGroupRecord,
    char_id: i64,
    caller_corp: i64,
    caller_alliance: i64,
) -> PyRep {
    let mut admin_ids = std::collections::BTreeSet::new();
    if grp.creator_id > 0 && !grp.members.get(&grp.creator_id).copied().is_some_and(is_acl_role_excluded) {
        admin_ids.insert(grp.creator_id);
    }
    for (&eid, &role) in &grp.members {
        if role == ACL_ROLE_ADMIN {
            admin_ids.insert(eid);
        }
    }
    let membership_type = caller_group_membership_type(char_id, caller_corp, caller_alliance, grp);
    PyRep::keyval([
        ("groupID", PyRep::Integer(grp.group_id)),
        ("name", PyRep::String(grp.name.clone())),
        ("description", PyRep::String(grp.description.clone())),
        ("creatorID", PyRep::Integer(grp.creator_id)),
        ("ownerCorpID", PyRep::Integer(grp.owner_corp_id)),
        ("memberCount", PyRep::Integer(grp.members.len() as i64)),
        ("membershipType", PyRep::Integer(membership_type)),
        ("admins", PyRep::List(admin_ids.into_iter().map(PyRep::Integer).collect())),
    ])
}

/// Builds the synthetic V24 `KeyVal` for `groupID = 0` (`PUBLIC_MEMBER_ID` / `NO_GROUP_ID`)
/// requested by `accessGroupsController.PopulatePublicGroupInfo`.
fn build_public_placeholder_group_keyval() -> PyRep {
    PyRep::keyval([
        ("groupID", PyRep::Integer(0)),
        ("name", PyRep::String("Public".into())),
        ("description", PyRep::String("Public access".into())),
        ("creatorID", PyRep::Integer(1)),
        ("ownerCorpID", PyRep::Integer(0)),
        ("memberCount", PyRep::Integer(0)),
        ("membershipType", PyRep::Integer(ACL_ROLE_NONE)),
        ("admins", PyRep::List(Vec::new())),
    ])
}

fn caller_corp_and_alliance(snap: &WorldStateSnapshot, session: &SessionState, char_id: i64) -> (i64, i64) {
    let corp_id = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .or(session.corporation_id)
        .unwrap_or(0);
    let alliance_id = snap
        .corporations
        .get(&corp_id)
        .and_then(|c| c.alliance_id)
        .or(session.alliance_id)
        .unwrap_or(0);
    (corp_id, alliance_id)
}

pub fn handle_get_group(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let group_id = arg_i64(args, 0).ok_or_else(|| err("MissingGroupId", "GetGroup requires groupID"))?;
    ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        let grp = ext
            .owner_groups
            .get(&group_id)
            .ok_or_else(|| err("AccessGroupNotFound", format!("Group {group_id} not found")))?;
        let (caller_corp, caller_alliance) = caller_corp_and_alliance(snap, session, char_id);
        let can_view = can_view_owner_group_or_public(
            char_id,
            caller_corp,
            caller_alliance,
            session.has_gm_role(),
            grp,
        );
        if !can_view {
            return Err(err(
                "AccessGroupAccessDenied",
                "Caller does not have access to view this access group",
            ));
        }
        Ok(build_owner_group_keyval(grp, char_id, caller_corp, caller_alliance))
    })
}

fn parse_group_ids_arg(args: &[PyRep]) -> Result<Vec<i64>, BridgeRpcError> {
    let raw = match args.first() {
        Some(PyRep::List(items))
        | Some(PyRep::Tuple(items))
        | Some(PyRep::PySet(items))
        | Some(PyRep::Set(items)) => items.iter().filter_map(PyRep::as_i64).collect(),
        Some(PyRep::Integer(id)) => vec![*id],
        _ => return Err(err("MissingGroupId", "GetGroupsMany requires groupIDs")),
    };
    let mut seen = std::collections::HashSet::with_capacity(raw.len());
    let mut deduped = Vec::with_capacity(raw.len());
    for gid in raw {
        if seen.insert(gid) {
            deduped.push(gid);
        }
    }
    Ok(deduped)
}

/// Resolves a batch of access group IDs (`ownerGroupManager.GetGroupsMany(groupIDs)`)
/// for `accessGroupsController.PopulatePublicGroupInfo`, returning V24 `KeyVal` entries
/// for accessible/public groups and `groupID = 0` (`PUBLIC_MEMBER_ID` / `NO_GROUP_ID`)
/// while omitting unknown or inaccessible group IDs.
pub fn handle_get_groups_many(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let group_ids = parse_group_ids_arg(args)?;
    if group_ids.is_empty() {
        return Ok(PyRep::List(Vec::new()));
    }
    let is_gm = session.has_gm_role();
    ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        let (caller_corp, caller_alliance) = caller_corp_and_alliance(snap, session, char_id);
        let mut out = Vec::with_capacity(group_ids.len());
        for gid in group_ids {
            if let Some(grp) = ext.owner_groups.get(&gid) {
                if can_view_owner_group_or_public(char_id, caller_corp, caller_alliance, is_gm, grp) {
                    out.push(build_owner_group_keyval(grp, char_id, caller_corp, caller_alliance));
                }
            } else if gid == 0 {
                out.push(build_public_placeholder_group_keyval());
            }
        }
        Ok(PyRep::List(out))
    })
}

/// Returns all access groups visible to the calling character (`ownerGroupManager.GetMyGroups`).
pub fn handle_get_my_groups(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        let (caller_corp, caller_alliance) = caller_corp_and_alliance(snap, session, char_id);
        let mut groups: Vec<&ops::AccessGroupRecord> = ext
            .owner_groups
            .values()
            .filter(|grp| can_view_owner_group(char_id, caller_corp, caller_alliance, grp))
            .collect();
        groups.sort_by_key(|grp| grp.group_id);
        Ok(PyRep::List(
            groups
                .into_iter()
                .map(|grp| build_owner_group_keyval(grp, char_id, caller_corp, caller_alliance))
                .collect(),
        ))
    })
}

pub fn handle_get_members(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let group_id = arg_i64(args, 0).ok_or_else(|| err("MissingGroupId", "GetMembers requires groupID"))?;
    ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        let grp = ext.owner_groups.get(&group_id).ok_or_else(|| err("AccessGroupNotFound", format!("Group {group_id} not found")))?;
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .or(session.corporation_id)
            .unwrap_or(0);
        let explicitly_excluded = grp
            .members
            .get(&char_id)
            .copied()
            .is_some_and(is_acl_role_excluded);
        let can_view = !explicitly_excluded
            && (is_acl_creator_active_for_corp(char_id, caller_corp, grp)
                || (grp.members.get(&char_id).copied().is_some_and(is_acl_role_allowed)
                    && (grp.owner_corp_id == 0 || char_id != grp.creator_id || grp.owner_corp_id == caller_corp))
                || (grp.owner_corp_id != 0 && grp.owner_corp_id == caller_corp))
            || session.has_gm_role();
        if !can_view {
            return Err(err("AccessGroupAccessDenied", "Caller does not have access to view this access group's members"));
        }
        let mut entries = Vec::new();
        for (&eid, &role) in &grp.members {
            entries.push((PyRep::Integer(eid), PyRep::Integer(role)));
        }
        Ok(PyRep::Dict(entries))
    })
}

// ============================================================================
// 2. Docking ACL Verification (`feat:structures.docking-acl`)
// ============================================================================

pub fn apply_pending_profile_applications(ctx: &ServerContext) {
    ops::sync_pending_profiles_in_ctx(ctx);
}

pub fn verify_structure_docking_acl(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    if !ops::evaluate_character_structure_access(ctx, snap, structure_id, char_id) {
        return Err(err(
            "StructureDockingAccessDenied",
            format!("Character {char_id} is denied docking access by structure {structure_id} ACL"),
        ));
    }
    Ok(())
}

// ============================================================================
// 4. Structure Auto-Defense Settings (`feat:structures.defense-settings`)
// ============================================================================

/// Active aggressor retention window (`15 minutes = 900 s`) for Upwell structure auto-defense.
pub use eve_db::{StructureDefenseSettings, STRUCTURE_ATTACKER_TTL_SECS};

pub fn defense_blob_key(structure_id: i64) -> String {
    format!("structure_defense:{structure_id}")
}

pub fn load_defense_settings(snap: &WorldStateSnapshot, structure_id: i64) -> StructureDefenseSettings {
    snap.cluster_and_runtime
        .structure_defense
        .get(&structure_id)
        .cloned()
        .unwrap_or_else(|| StructureDefenseSettings {
            structure_id,
            ..Default::default()
        })
}

pub fn save_defense_settings(snap: &mut WorldStateSnapshot, settings: &StructureDefenseSettings) {
    let mut sanitized = settings.clone();
    if !sanitized.standing_threshold.is_finite() {
        sanitized.standing_threshold = 0.0;
    }
    snap.cluster_and_runtime
        .structure_defense
        .insert(sanitized.structure_id, sanitized);
}

fn resolve_owner_standing_toward_pilot(
    snap: &WorldStateSnapshot,
    owner_corp_id: i64,
    owner_ally_id: i64,
    pilot_id: i64,
    pilot_corp: i64,
    pilot_ally: i64,
) -> f64 {
    if let Some(list) = snap.corp_contacts.get(&owner_corp_id) {
        for target in [pilot_id, pilot_corp, pilot_ally] {
            if target > 0 {
                if let Some(c) = list.iter().find(|c| c.contact_id == target) {
                    return c.standing;
                }
            }
        }
    }
    if owner_ally_id > 0 {
        if let Some(list) = snap.alliance_contacts.get(&owner_ally_id) {
            for target in [pilot_id, pilot_corp, pilot_ally] {
                if target > 0 {
                    if let Some(c) = list.iter().find(|c| c.contact_id == target) {
                        return c.standing;
                    }
                }
            }
        }
    }
    0.0
}

pub fn evaluate_auto_defense_target(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    pilot_id: i64,
) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return false;
    };
    if !crate::services::structure_control_ops::is_structure_combat_operational(Some(ctx), st) {
        return false;
    }
    let ext = load_ext_state(snap);
    let legacy = load_defense_settings(snap, structure_id);
    let eff_prof = crate::services::structure_profile_services::effective_profile_for_structure(
        &ext,
        structure_id,
        Some(ctx.now_unix()),
    );
    let (enabled, tgt_att, tgt_war, thresh, tgt_blk) =
        if let Some(ds) = eff_prof.and_then(|p| p.defense_settings.as_ref()) {
            (
                ds.auto_defense_enabled,
                ds.auto_target_attackers,
                ds.auto_target_war_targets,
                ds.standing_threshold,
                ds.target_blocked_acl,
            )
        } else if let Some(prof) = eff_prof.filter(|p| p.has_defense_config) {
            (
                prof.auto_defense_enabled,
                prof.auto_target_attackers,
                prof.auto_target_war_targets,
                prof.defense_standing_threshold,
                prof.target_blocked_acl,
            )
        } else {
            (
                legacy.auto_defense_enabled,
                legacy.auto_target_attackers,
                legacy.auto_target_war_targets,
                legacy.standing_threshold,
                legacy.target_blocked_acl,
            )
        };
    if !enabled {
        return false;
    }

    let (pilot_corp, pilot_ally) = snap
        .characters
        .get(&pilot_id)
        .map(|c| (c.corporation_id, c.alliance_id.unwrap_or(0)))
        .unwrap_or((0, 0));
    let owner_ally = snap
        .corporations
        .get(&st.owner_corp_id)
        .and_then(|c| c.alliance_id)
        .unwrap_or(0);

    // Friendly exemption: owning corp and alliance members are never auto-targeted.
    if pilot_corp == st.owner_corp_id || (owner_ally > 0 && pilot_ally == owner_ally) {
        return false;
    }

    let now_unix = ctx.now_unix();
    if tgt_att && legacy.is_active_attacker(pilot_id, now_unix) {
        return true;
    }
    if tgt_war && are_corps_at_war_in_snap(snap, pilot_corp, st.owner_corp_id, now_unix) {
        return true;
    }

    // In high-security space (>= 0.45), automated targeting of non-attackers/non-wartargets
    // via standing or ACL is disabled by CONCORD safety rules.
    let sys_sec = ctx
        .sde
        .solar_systems
        .get(&st.solar_system_id)
        .map(|s| s.security_status)
        .unwrap_or(0.0);
    if sys_sec >= 0.45 && st.solar_system_id < 31_000_000 {
        return false;
    }

    let standing = resolve_owner_standing_toward_pilot(
        snap,
        st.owner_corp_id,
        owner_ally,
        pilot_id,
        pilot_corp,
        pilot_ally,
    );
    if standing < thresh {
        return true;
    }
    if tgt_blk {
        if let Some(p) = ext.access_profiles.get(&structure_id) {
            let grp_blk = p.access_group_ids.iter().chain(&p.defense_group_ids).any(|gid| {
                ext.owner_groups.get(gid).is_some_and(|g| {
                    g.members.get(&pilot_id).copied().is_some_and(is_acl_role_excluded)
                        || (pilot_corp > 0 && g.members.get(&pilot_corp).copied().is_some_and(is_acl_role_excluded))
                        || (pilot_ally > 0 && g.members.get(&pilot_ally).copied().is_some_and(is_acl_role_excluded))
                })
            });
            if grp_blk
                || p.blocked_characters.contains(&pilot_id)
                || p.defense_blocked_characters.contains(&pilot_id)
                || p.blocked_corporations.contains(&pilot_corp)
                || (pilot_ally > 0 && p.blocked_alliances.contains(&pilot_ally))
            {
                return true;
            }
        }
    }
    false
}

pub async fn trigger_structure_auto_defense_on_grid(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: u32,
    structure_id: i64,
    attacker_char_id: Option<i64>,
    now_unix: u64,
) {
    crate::services::structure_weapons_ops::trigger_structure_auto_defense_on_grid(
        ctx,
        sys_handle,
        sys_id,
        structure_id,
        attacker_char_id,
        now_unix,
    )
    .await;
}

pub async fn trigger_system_structures_auto_defense(ctx: &ServerContext, sys_id: u32) {
    crate::services::structure_weapons_ops::trigger_system_structures_auto_defense(ctx, sys_id).await;
}
// ============================================================================
// 5. Anchoring Restrictions (`feat:structures.anchor-restrictions`)
// ============================================================================

pub fn validate_anchoring_restrictions(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    profile: &life::StructureProfile,
    sys_id: u32,
    pos: DVec3,
) -> Result<(), BridgeRpcError> {
    life::check_anchor_position(ctx, snap, profile, sys_id, pos)
}

// ============================================================================
// 6. EWAR Immunity (`feat:structures.ewar-immunity`)
// ============================================================================

pub fn is_structure_immune_to_ewar(snap: &WorldStateSnapshot, target_id: i64) -> bool {
    snap.structures.contains_key(&target_id)
}

// ============================================================================
// 7. Fitting State Locks (`feat:structures.fitting-state-locks`)
// ============================================================================

pub fn validate_structure_fitting_state(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    ext: &ops::StructureExtendedState,
    structure_id: i64,
    now: u64,
) -> Result<(eve_db::UpwellStructureRecord, life::StructureProfile), BridgeRpcError> {
    life::validate_structure_refit(ctx, snap, ext, structure_id, now)
}

// ============================================================================
// 8. Mobile Cynosural Inhibitor (`feat:structures.mobile-cyno-inhibitor`)
// ============================================================================

pub const TYPE_MOBILE_CYNO_INHIBITOR: u32 = 33476;
pub const GROUP_MOBILE_CYNO_INHIBITOR: u32 = 1249;
pub const MOBILE_CYNO_INHIBITOR_RANGE_M: f64 = 100_000.0; // 100 km

pub fn is_cyno_inhibited(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    sys_id: u32,
    pos: Option<DVec3>,
) -> bool {
    let now_unix = ctx.now_unix();
    let deployables = crate::services::mobile_deployables::read_deployable_state_snap(snap);
    snap.items.values().any(|i| {
        if i.location_id != sys_id as i64 {
            return false;
        }
        let is_inhibitor = i.type_id == TYPE_MOBILE_CYNO_INHIBITOR
            || ctx
                .sde
                .types
                .get(&i.type_id)
                .map(|t| t.group_id)
                .unwrap_or(0)
                == GROUP_MOBILE_CYNO_INHIBITOR;
        if !is_inhibitor {
            return false;
        }
        if let Some(rec) = deployables.deployables.get(&i.item_id) {
            if rec.is_unanchored {
                return false;
            }
            let ready_unix = rec.anchor_start_unix.saturating_add(rec.anchor_duration_secs);
            if now_unix < ready_unix {
                return false;
            }
            if rec.expires_at_unix > 0 && now_unix >= rec.expires_at_unix {
                return false;
            }
        }
        if let Some(test_pos) = pos {
            let live_or_snap_pos = ctx
                .systems
                .get_handle(sys_id)
                .and_then(|h| h.get_ball_position_sync(i.item_id))
                .or_else(|| snap.item_positions.get(&i.item_id).map(|p| DVec3::from_array(*p)));
            if let Some(inhibitor_pos) = live_or_snap_pos {
                return test_pos.distance(inhibitor_pos) <= MOBILE_CYNO_INHIBITOR_RANGE_M;
            }
        }
        true
    })
}

// ============================================================================
// 9. Fuel Bay, Startup Fuel, Quantum Core Ship-Fitting Gate & Alliance War Rules
// ============================================================================

pub fn are_corps_at_war_in_snap(
    snap: &WorldStateSnapshot,
    corp_a: i64,
    corp_b: i64,
    now_unix: u64,
) -> bool {
    crate::domain::wars::active_war_between(snap, corp_a, corp_b, now_unix)
}

pub fn has_structure_fuel_bay_role(
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    corp_id: i64,
) -> bool {
    use eve_db::corp_roles::{
        ROLE_DIRECTOR, ROLE_STARBASE_CONFIG, ROLE_STARBASE_OPERATOR, ROLE_STATION_MANAGER,
    };
    const FUEL_ROLES: u64 =
        ROLE_DIRECTOR | ROLE_STATION_MANAGER | ROLE_STARBASE_OPERATOR | ROLE_STARBASE_CONFIG;
    let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, 0);
    session.has_gm_role()
        || is_ceo
        || (eff_roles & FUEL_ROLES) != 0
}

pub fn is_fuel_block_type(ctx: &ServerContext, type_id: u32) -> bool {
    ctx.sde
        .types
        .get(&type_id)
        .is_some_and(|t| life::service_fuel_groups(ctx).contains(&t.group_id))
}

#[inline]
pub fn is_structure_fuel_flag(flag: eve_db::InventoryFlag) -> bool {
    flag == eve_db::InventoryFlag::SpecializedFuelBay
        || flag == eve_db::InventoryFlag::StructureFuel
        || flag as u16 == 172
}

pub fn is_valid_structure_fuel_bay_item(ctx: &ServerContext, type_id: u32) -> bool {
    is_fuel_block_type(ctx, type_id)
        || type_id == 16273
        || ctx.sde.types.get(&type_id).is_some_and(|t| t.group_id == 4729)
}

pub fn service_module_fuel_multiplier(ctx: &ServerContext, st_type_id: u32, mod_type_id: u32) -> f64 {
    let Some(profile) = life::structure_profile(ctx, st_type_id) else {
        return 1.0;
    };
    if life::service_family_for_module(ctx, mod_type_id) != life::structure_family(profile.group_id) {
        return 1.0;
    }
    if profile.fuel_bonus_pct < 0.0 {
        (1.0 + profile.fuel_bonus_pct / 100.0).clamp(0.1, 1.0)
    } else if profile.fuel_bonus_pct > 0.0 {
        (1.0 - profile.fuel_bonus_pct / 100.0).clamp(0.1, 1.0)
    } else {
        1.0
    }
}

pub fn service_module_online_fuel_cost(ctx: &ServerContext, st_type_id: u32, mod_type_id: u32) -> u32 {
    let raw = ctx
        .sde
        .types
        .get(&mod_type_id)
        .and_then(|t| t.default_attributes.get(&life::ATTR_SERVICE_FUEL_ONLINE))
        .copied()
        .unwrap_or(0.0);
    if raw <= 0.0 {
        return 0;
    }
    (raw * service_module_fuel_multiplier(ctx, st_type_id, mod_type_id))
        .round()
        .max(1.0) as u32
}

pub fn sync_seeded_structure_fuel_bay(
    _ctx: &ServerContext,
    _snap: &mut WorldStateSnapshot,
    _structure_id: i64,
) {
    // Automatic refill removed per R-P0-METENOX-FUEL-DUP: fuel bay items and st.fuel_blocks
    // are kept in sync on deposits, withdrawals, and consumption.
}

fn is_bay_fuel_block_item(
    ctx: &ServerContext,
    structure_id: i64,
    i: &eve_db::InventoryItemRecord,
) -> bool {
    i.location_id == structure_id
        && is_structure_fuel_flag(i.flag)
        && i.quantity > 0
        && is_fuel_block_type(ctx, i.type_id)
}

fn is_eligible_fuel_block_stack(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    st_owner_corp: i64,
    structure_id: i64,
    i: &eve_db::InventoryItemRecord,
) -> bool {
    let expected_owner = if st_owner_corp != 0 {
        st_owner_corp
    } else {
        i.owner_id
    };
    is_bay_fuel_block_item(ctx, structure_id, i)
        && snap
            .validate_item_for_consumption(
                i,
                &eve_db::ConsumeExactOptions::for_owner_exact(
                    None,
                    expected_owner,
                    eve_db::ItemClassPolicy::StackableCommodity,
                ),
            )
            .is_ok()
}

pub(crate) fn collect_structure_fuel_block_state(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> (bool, u32, Vec<i64>) {
    let (st_owner_corp, st_blocks) = snap
        .structures
        .get(&structure_id)
        .map(|s| (s.owner_corp_id, s.fuel_blocks))
        .unwrap_or((0, 0));
    let mut has_any_bay_stack = false;
    let mut eligible_bay_blocks: u32 = 0;
    let mut item_ids: Vec<i64> = Vec::new();
    for i in snap.items.values() {
        if is_bay_fuel_block_item(ctx, structure_id, i) {
            has_any_bay_stack = true;
            if is_eligible_fuel_block_stack(ctx, snap, st_owner_corp, structure_id, i) {
                eligible_bay_blocks =
                    eligible_bay_blocks.saturating_add(u32::try_from(i.quantity).unwrap_or(0));
                item_ids.push(i.item_id);
            }
        }
    }
    let avail = if has_any_bay_stack { eligible_bay_blocks } else { st_blocks };
    (has_any_bay_stack, avail, item_ids)
}

pub fn available_structure_fuel_blocks(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> u32 {
    collect_structure_fuel_block_state(ctx, snap, structure_id).1
}

pub fn consume_structure_fuel_blocks(
    ctx: &ServerContext,
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    amount: u32,
) -> bool {
    let st_owner_corp = snap
        .structures
        .get(&structure_id)
        .map(|s| s.owner_corp_id)
        .unwrap_or(0);
    let (has_any_bay_stack, avail, mut item_ids) =
        collect_structure_fuel_block_state(ctx, snap, structure_id);
    if avail < amount {
        return false;
    }
    if amount == 0 {
        return true;
    }
    let mut rem = amount;
    if has_any_bay_stack {
        item_ids.sort_unstable();
        for iid in item_ids {
            if rem == 0 {
                break;
            }
            let Some((it_owner, avail)) = snap
                .items
                .get(&iid)
                .map(|it| (it.owner_id, u32::try_from(it.quantity).unwrap_or(0)))
            else {
                continue;
            };
            let take = rem.min(avail);
            let Ok(take_i32) =
                ItemQty::try_from_u32(take).and_then(ItemQty::try_into_stack_i32)
            else {
                continue;
            };
            let fuel_owner = if st_owner_corp != 0 {
                st_owner_corp
            } else {
                it_owner
            };
            let fuel_opts = eve_db::ConsumeExactOptions::for_owner_exact(
                None,
                fuel_owner,
                eve_db::ItemClassPolicy::StackableCommodity,
            );
            if snap.consume_exact_item_quantity(iid, take_i32, fuel_opts).is_ok() {
                rem -= take;
            }
        }
        if rem > 0 {
            return false;
        }
        let rem_bay: u32 = snap
            .items
            .values()
            .filter(|i| is_eligible_fuel_block_stack(ctx, snap, st_owner_corp, structure_id, i))
            .filter_map(|i| u32::try_from(i.quantity).ok())
            .fold(0u32, u32::saturating_add);
        if let Some(st) = snap.structures.get_mut(&structure_id) {
            st.fuel_blocks = rem_bay;
        }
    } else if let Some(st) = snap.structures.get_mut(&structure_id) {
        st.fuel_blocks = st.fuel_blocks.saturating_sub(amount);
    }
    true
}

pub fn materialize_structure_fuel_for_disposal(
    ctx: &ServerContext,
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
) {
    let backed_blocks: u32 = snap
        .items
        .values()
        .filter(|i| {
            i.location_id == structure_id
                && is_structure_fuel_flag(i.flag)
                && i.quantity > 0
                && is_fuel_block_type(ctx, i.type_id)
        })
        .filter_map(|i| u32::try_from(i.quantity).ok())
        .fold(0u32, u32::saturating_add);
    let Some((total_blocks, owner_corp)) = snap.structures.get_mut(&structure_id).map(|st| {
        let fb = st.fuel_blocks;
        st.fuel_blocks = 0;
        (fb, st.owner_corp_id)
    }) else {
        return;
    };
    if total_blocks > backed_blocks {
        let unbacked = ItemQty::try_from_u32(total_blocks - backed_blocks)
            .and_then(ItemQty::try_into_stack_i32)
            .unwrap_or(i32::MAX);
        snap.next_entity_id += 1;
        let new_id = snap.next_entity_id;
        snap.items.insert(
            new_id,
            eve_db::InventoryItemRecord {
                item_id: new_id,
                type_id: 4247,
                owner_id: owner_corp,
                location_id: structure_id,
                flag: eve_db::InventoryFlag::SpecializedFuelBay,
                quantity: unbacked,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    }
}

pub fn snapshot_system_balls_for_inventory(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
) -> HashMap<i64, (DVec3, f64)> {
    let sys_id = session
        .solar_system_id
        .or_else(|| {
            ctx.db.with_snapshot(|s| {
                s.characters
                    .get(&char_id)
                    .map(|c| c.solar_system_id)
                    .filter(|&id| id > 0)
            })
        })
        .unwrap_or(0);
    if sys_id == 0 {
        return HashMap::new();
    }
    let Some(sys_h) = ctx.systems.get_handle(sys_id) else {
        return HashMap::new();
    };
    sys_h
        .view()
        .balls
        .iter()
        .map(|(&id, b)| (id, (b.position, b.radius)))
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub fn validate_structure_fuel_bay_transfer(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    structure_id: i64,
    item_type_id: u32,
    is_deposit: bool,
    ch_dock: i64,
    ch_sys: i64,
    caller_ship_id: i64,
    pre_balls: &HashMap<i64, (DVec3, f64)>,
) -> Result<(), BridgeRpcError> {
    let st = snap.structures.get(&structure_id).ok_or_else(|| {
        err("StructureNotFound", format!("Structure {structure_id} not found"))
    })?;
    if st.state == life::STATE_DESTROYED {
        return Err(err("StructureDestroyed", format!("Structure {structure_id} is destroyed")));
    }
    if st.state == "Unanchored" {
        return Err(err(
            "StructureNotOperational",
            format!("Structure {structure_id} fuel bay is unavailable in state {}", st.state),
        ));
    }
    let reachable = if ch_dock == structure_id {
        true
    } else if i64::from(st.solar_system_id) == ch_sys && caller_ship_id > 0 {
        let ship_pr = pre_balls.get(&caller_ship_id).copied().or_else(|| {
            snap.item_positions
                .get(&caller_ship_id)
                .map(|&p| (DVec3::from_array(p), 50.0))
        });
        let st_rad = ctx.sde.types.get(&st.type_id).map(|t| t.radius).unwrap_or(5_000.0);
        let st_pr = pre_balls
            .get(&structure_id)
            .copied()
            .unwrap_or((DVec3::from_array(st.position), st_rad));
        ship_pr.is_some_and(|(sp, sr)| (sp.distance(st_pr.0) - sr - st_pr.1).max(0.0) <= 5_000.0)
    } else {
        false
    };
    if !reachable {
        let code = if is_deposit { "DestinationAccessDenied" } else { "ItemOwnershipViolation" };
        return Err(err(code, format!("Structure {structure_id} fuel bay is out of 5,000 m range")));
    }
    if is_deposit && !is_valid_structure_fuel_bay_item(ctx, item_type_id) {
        return Err(err(
            "InvalidInventoryFlag",
            format!("Item {item_type_id} is not valid structure fuel or reagent for SpecializedFuelBay"),
        ));
    }
    let caller_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .or(session.corporation_id)
        .unwrap_or(0);
    if is_player_corporation(&ctx.sde, st.owner_corp_id)
        || snap.corporations.contains_key(&st.owner_corp_id)
        || !is_deposit
    {
        if caller_corp != st.owner_corp_id {
            return Err(err(
                "StructureOwnershipViolation",
                format!("Character {char_id} does not belong to structure owning corp {}", st.owner_corp_id),
            ));
        }
        if !has_structure_fuel_bay_role(snap, session, char_id, caller_corp) {
            return Err(err(
                "CorpRoleDenied",
                "Accessing the structure fuel bay requires Director, Station Manager, or Fuel Technician role",
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn finalize_fuel_bay_move_in_snap(
    ctx: &ServerContext,
    snap: &mut WorldStateSnapshot,
    moved_item_id: i64,
    old_loc: i64,
    old_flag: eve_db::InventoryFlag,
    new_loc: i64,
    new_flag: eve_db::InventoryFlag,
    char_id: i64,
    caller_corp: i64,
) -> (Option<eve_db::InventoryItemRecord>, Option<u32>) {
    let from_fuel = is_structure_fuel_flag(old_flag)
        && snap.structures.contains_key(&old_loc);
    let to_fuel = is_structure_fuel_flag(new_flag)
        && snap.structures.contains_key(&new_loc);
    if !from_fuel && !to_fuel {
        if let Some(owner_id) = snap.items.get(&moved_item_id).map(|i| i.owner_id) {
            snap.set_owner_recursive(moved_item_id, owner_id);
        }
        return (snap.items.get(&moved_item_id).cloned(), None);
    }
    let Some(moving) = snap.items.get(&moved_item_id).cloned() else {
        return (None, None);
    };
    let same_bay = from_fuel && to_fuel && old_loc == new_loc;
    let qty_u32 = u32::try_from(moving.quantity).unwrap_or(0);
    let is_block = is_fuel_block_type(ctx, moving.type_id);
    if from_fuel && !same_bay {
        if is_block {
            if let Some(st) = snap.structures.get_mut(&old_loc) {
                st.fuel_blocks = st.fuel_blocks.saturating_sub(qty_u32);
            }
        }
        if !to_fuel {
            let new_owner = if eve_db::is_corp_hangar_flag(new_flag) && caller_corp > 0 {
                caller_corp
            } else {
                char_id
            };
            snap.set_owner_recursive(moved_item_id, new_owner);
        }
    }
    if to_fuel {
        let owner_corp = snap.structures.get(&new_loc).map(|s| s.owner_corp_id).unwrap_or(caller_corp);
        snap.set_owner_recursive(moved_item_id, owner_corp);
        if !same_bay && is_block {
            if let Some(st) = snap.structures.get_mut(&new_loc) {
                st.fuel_blocks = st.fuel_blocks.saturating_add(qty_u32);
            }
        }
        if !moving.singleton && !moving.is_blueprint_copy && moving.dynamic_attributes.is_empty() {
            let merge_target = snap
                .items
                .values()
                .find(|i| {
                    i.item_id != moved_item_id
                        && i.location_id == new_loc
                        && is_structure_fuel_flag(i.flag)
                        && i.type_id == moving.type_id
                        && !i.singleton
                        && !i.is_blueprint_copy
                        && i.dynamic_attributes.is_empty()
                })
                .map(|i| i.item_id);
            if let Some(tid) = merge_target {
                if let Some(new_q) = snap.items.get(&tid).and_then(|t| t.quantity.checked_add(moving.quantity)) {
                    snap.remove_system_cleanup_item(moved_item_id);
                    if let Some(t) = snap.items.get_mut(&tid) {
                        t.owner_id = owner_corp;
                        t.quantity = new_q;
                        t.version += 1;
                    }
                    let fb = snap.structures.get(&new_loc).map(|s| s.fuel_blocks);
                    return (snap.items.get(&tid).cloned(), fb);
                }
            }
        }
        let fb = snap.structures.get(&new_loc).map(|s| s.fuel_blocks);
        return (snap.items.get(&moved_item_id).cloned(), fb);
    }
    let fb = snap.structures.get(&old_loc).map(|s| s.fuel_blocks);
    (snap.items.get(&moved_item_id).cloned(), fb)
}

pub fn validate_docked_ship_fitting_facility_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    dock_id: i64,
) -> Result<(), BridgeRpcError> {
    if dock_id <= 0 {
        return Ok(());
    }
    if !is_structure_id(dock_id) {
        if !crate::services::station_structure::npc_station_offers_service(&ctx.sde, dock_id, 17) {
            return Err(err(
                "StationServiceUnavailable",
                format!("Station {dock_id} does not offer fitting facilities"),
            ));
        }
        return Ok(());
    }
    if let Some(st) = snap.structures.get(&dock_id) {
        if st.state == life::STATE_DESTROYED {
            return Err(err("StructureDestroyed", format!("Structure {dock_id} is destroyed")));
        }
        if matches!(st.state.as_str(), "Unanchored" | "AnchorVulnerable" | "Anchoring") {
            return Err(err(
                "StructureNotOperational",
                format!("Structure {dock_id} is in state '{}' and cannot service ship fitting", st.state),
            ));
        }
        if (!st.quantum_core_installed || matches!(st.state.as_str(), "NoCore" | "Onlining"))
            && life::structure_profile(ctx, st.type_id).is_some_and(|p| p.core_type_id.is_some())
        {
            return Err(BridgeRpcError::quantum_core_required_fitting(
                dock_id,
                &st.name,
                format!("Ship fitting service is disabled at structure {dock_id} until its Quantum Core is online"),
            ));
        }
        use crate::services::structure_profile_services as prof_svc;
        let ext = load_ext_state(snap);
        if let Some(prof) =
            prof_svc::effective_profile_for_structure(&ext, dock_id, Some(ctx.now_unix()))
        {
            if prof.general_settings.get(&prof_svc::SERVICE_FITTING) == Some(&false)
                || prof.general_settings.get(&prof_svc::SETTING_HOUSING_CAN_DOCK) == Some(&false)
            {
                return Err(BridgeRpcError::structure_service_access_denied(
                    dock_id,
                    0,
                    &st.name,
                    "fitting",
                    "profile_setting_disabled",
                    format!(
                        "Ship fitting service on structure {dock_id} is disabled by profile settings"
                    ),
                ));
            }
        }
    }
    Ok(())
}

// ============================================================================
// RPC Dispatcher
// ============================================================================

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("ownerGroupManager", "UpdateMembershipTypes") => Some(handle_set_member_role(ctx, session, args)),
        ("ownerGroupManager", "EditGroup") | ("ownerGroupManager", "UpdateGroup") => {
            Some(handle_edit_group(ctx, session, args))
        }
        ("ownerGroupManager", "GetGroup") => Some(handle_get_group(ctx, session, args)),
        ("ownerGroupManager", "GetGroupsMany") => Some(handle_get_groups_many(ctx, session, args)),
        ("ownerGroupManager", "GetMyGroups") => Some(handle_get_my_groups(ctx, session)),
        ("ownerGroupManager", "GetMembers") | ("ownerGroupManager", "GetGroupMembers") => {
            Some(handle_get_members(ctx, session, args))
        }
        _ => None,
    }
}

const DEFAULT_STRUCTURE_SERVICE_TAX_BPS: i64 = 100;

fn parse_struct_svc_args(session: &SessionState, args: &[PyRep], m: &str) -> Result<(i64, i64), BridgeRpcError> {
    if args.len() >= 2 {
        Ok((arg_i64(args, 0).ok_or_else(|| err("MissingStructureId", m))?, arg_i64(args, 1).ok_or_else(|| err("MissingServiceId", m))?))
    } else if args.len() == 1 {
        Ok((session.structure_id.ok_or_else(|| err("MissingStructureId", m))?, arg_i64(args, 0).ok_or_else(|| err("MissingServiceId", m))?))
    } else {
        Err(err("MissingArguments", m))
    }
}

pub(crate) fn handle_character_get_services(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    use crate::services::structure_profile_services as prof_svc;

    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = arg_i64(args, 0).or(session.structure_id).ok_or_else(|| err("MissingStructureId", "CharacterGetServices requires structureID"))?;
    ops::sync_pending_profiles_in_ctx(ctx);
    ctx.db.with_snapshot(|snap| {
        let st = snap.structures.get(&structure_id).ok_or_else(|| err("StructureNotFound", format!("Structure {structure_id} not found")))?;
        if !life::is_operational(&st.state) {
            return Ok(PyRep::Dict(Vec::new()));
        }
        let mut entries: Vec<(PyRep, PyRep)> = Vec::new();
        let mut push_if_accessible = |svc_id: i64| {
            if entries.iter().any(|(k, _)| k == &PyRep::Integer(svc_id)) {
                return;
            }
            if let Some(bps) = prof_svc::evaluate_character_service_bps(
                ctx, snap, structure_id, char_id, svc_id, DEFAULT_STRUCTURE_SERVICE_TAX_BPS,
            ) {
                entries.push((PyRep::Integer(svc_id), PyRep::Real(bps as f64 / 10_000.0)));
            }
        };
        for svc_id in [
            prof_svc::SERVICE_DOCKING,
            prof_svc::SERVICE_FITTING,
            prof_svc::SERVICE_OFFICES,
            prof_svc::SERVICE_REPAIR,
            prof_svc::SERVICE_JUMP_BRIDGE,
            prof_svc::SERVICE_CYNO_BEACON,
            prof_svc::SERVICE_AUTOMOONMINING,
        ] {
            push_if_accessible(svc_id);
        }
        for tid in life::online_service_type_ids(ctx, snap, structure_id) {
            if let Some(svc_id) = ops::service_id_for_module_type(tid) {
                push_if_accessible(svc_id);
            }
        }
        Ok(PyRep::Dict(entries))
    })
}

pub(crate) fn handle_character_has_service(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (structure_id, service_id) = parse_struct_svc_args(session, args, "CharacterHasService")?;
    ops::sync_pending_profiles_in_ctx(ctx);
    ctx.db.with_snapshot(|snap| {
        Ok(PyRep::Bool(
            crate::services::structure_profile_services::evaluate_character_service_bps(
                ctx, snap, structure_id, char_id, service_id, DEFAULT_STRUCTURE_SERVICE_TAX_BPS,
            )
            .is_some(),
        ))
    })
}

pub(crate) fn handle_character_check_service(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (structure_id, service_id) = parse_struct_svc_args(session, args, "CharacterCheckService")?;
    ops::sync_pending_profiles_in_ctx(ctx);
    ctx.db.with_snapshot(|snap| {
        let Some(st) = snap.structures.get(&structure_id) else {
            return Err(err("StructureNotFound", format!("Structure {structure_id} not found")));
        };
        if crate::services::structure_profile_services::evaluate_character_service_bps(
            ctx, snap, structure_id, char_id, service_id, DEFAULT_STRUCTURE_SERVICE_TAX_BPS,
        )
        .is_none()
        {
            use crate::services::structure_profile_services as prof_svc;
            let service_name = match service_id {
                prof_svc::SERVICE_DOCKING => "docking",
                prof_svc::SERVICE_FITTING => "fitting",
                prof_svc::SERVICE_OFFICES => "offices",
                prof_svc::SERVICE_REPROCESSING => "reprocessing",
                prof_svc::SERVICE_MARKET => "market",
                prof_svc::SERVICE_MEDICAL => "medical",
                prof_svc::SERVICE_REPAIR => "repair",
                prof_svc::SERVICE_JUMP_CLONE => "jump_clone",
                prof_svc::SERVICE_MOONMINING => "moonmining",
                prof_svc::SERVICE_JUMP_BRIDGE => "jump_bridge",
                prof_svc::SERVICE_CYNO_BEACON => "cyno_beacon",
                prof_svc::SERVICE_AUTOMOONMINING => "automoonmining",
                prof_svc::SERVICE_INDUSTRY..=prof_svc::SERVICE_REACTIONS_HYBRID => "industry",
                _ => "service",
            };
            return Err(BridgeRpcError::structure_service_access_denied(
                structure_id,
                char_id,
                &st.name,
                service_name,
                "service_access_denied",
                "Character is denied structure service access",
            ));
        }
        Ok(PyRep::None)
    })
}

pub(crate) fn handle_character_get_service(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (structure_id, service_id) = parse_struct_svc_args(session, args, "CharacterGetService")?;
    ops::sync_pending_profiles_in_ctx(ctx);
    ctx.db.with_snapshot(|snap| {
        Ok(crate::services::structure_profile_services::evaluate_character_service_bps(
            ctx, snap, structure_id, char_id, service_id, DEFAULT_STRUCTURE_SERVICE_TAX_BPS,
        )
        .map_or(PyRep::None, |bps| PyRep::Real(bps as f64 / 10_000.0)))
    })
}

pub(crate) fn handle_character_has_setting(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (structure_id, setting_id) = parse_struct_svc_args(session, args, "CharacterHasSetting")?;
    ops::sync_pending_profiles_in_ctx(ctx);
    ctx.db.with_snapshot(|snap| {
        Ok(PyRep::Bool(crate::services::structure_profile_services::evaluate_character_setting(
            ctx, snap, structure_id, char_id, setting_id,
        )))
    })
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
    rpc_entry("ownerGroupManager", "UpdateMembershipTypes", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "EditGroup", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "UpdateGroup", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "GetGroup", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "GetGroupsMany", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "GetMyGroups", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "GetMembers", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("ownerGroupManager", "GetGroupMembers", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)]
#[path = "structure_acl_defense_rules_tests.rs"]
mod structure_acl_defense_rules_tests;

#[cfg(test)]
#[path = "structure_acl_defense_rules_edges2_tests.rs"]
mod structure_acl_defense_rules_edges2_tests;
