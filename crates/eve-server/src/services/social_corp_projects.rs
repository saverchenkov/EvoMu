//! `social_corp_projects` — Canonical Corporation Projects & Freelance Ledger (`SO-3`, `Q-4`, `Q-5`).
//!
//! Re-exports the canonical Quasar/DB project ledger from [`crate::services::quasar_social_corp::corp_projects`]
//! and implements the MachoNet `corpmgr.EditProject` RPC handler.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::quasar_goal_tale_notices as notices;
use eve_db::corp_roles;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

pub use crate::services::quasar_social_corp::corp_projects::{
    close_or_delete_canonical_project, corp_goal_uuid, create_canonical_project, freelance_uuid,
    freelance_uuid_to_project_id, goal_uuid_to_project_id, parse_goal_contribution_config,
    parse_goal_create_options, record_server_project_activity,
    record_server_project_activity_in_db, record_server_project_activity_in_snap,
    redeem_all_corp_goal_rewards_for_char, redeem_corp_goal_reward_for_char,
    redeem_freelance_reward_for_char, sweep_expired_corp_projects,
    sweep_expired_corp_projects_in_snap, CanonicalProjectSpec, ParsedGoalCreateOptions,
    HANGAR_DIV_MASK, SERVER_TRACKED_MATCHERS,
};

#[cfg(test)]
use crate::quasar_gateway::{STATUS_BAD_REQUEST, STATUS_NOT_FOUND, STATUS_PRECONDITION_FAILED};
#[cfg(test)]
use crate::services::quasar_social_corp::corp_projects::{
    emit_expired_quasar_notices, extract_first_positive_id_in_msg, has_contribution_period,
    parse_isk_value, read_synced_corp_wallet_balance, sync_corp_project_contributors,
};
#[cfg(test)]
use eve_db::{IskCents, PersistedProjectDetails};
#[cfg(test)]
use eve_proto::quasar::{DynamicQuasarMessage, DynamicValue};

pub fn handle_edit_project(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let pid = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let new_name_opt = args.get(1).and_then(|a| a.as_str()).map(String::from);
    let new_expires_opt = args.get(2).and_then(|a| a.as_i64()).filter(|&v| v > 0).map(|v| v as u64);
    let new_cap_opt = args.get(3).and_then(|a| a.as_i64()).filter(|&v| v > 0).map(|v| v as u64);
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(proj) = snap.corp_projects.get(&pid) else {
            return Err(BridgeRpcError {
                code: "ProjectNotFound".into(),
                message: format!("Corporation project {pid} not found"),
                client_error: None,
            });
        };
        let proj_corp_id = proj.corporation_id;
        let actor = eve_db::CorpActor::resolve(snap, &ctx.sde, char_id, ctx.now_unix());
        let corp_id = actor.corp_id;
        if proj_corp_id != corp_id {
            return Err(BridgeRpcError {
                code: "AccessDenied".into(),
                message: "Cannot edit a project belonging to another corporation".into(),
                client_error: None,
            });
        }
        let is_gm = session.has_gm_role();
        if !is_gm && !actor.is_director_or(corp_roles::ROLE_PROJECT_MANAGER) {
            return Err(BridgeRpcError {
                code: "CorpRoleDenied".into(),
                message: "Editing corporation projects requires Project Manager or Director role".into(),
                client_error: None,
            });
        }
        if let Some(new_name) = &new_name_opt {
            if let Some(p) = snap.corp_projects.get_mut(&pid) {
                p.name = new_name.clone();
            }
        }
        let det = snap
            .alliance_war_state
            .project_details
            .entry(pid)
            .or_default();
        if let Some(exp) = new_expires_opt {
            det.expires_unix = Some(exp);
        }
        if let Some(cap) = new_cap_opt {
            det.max_per_character = Some(cap);
        }
        Ok((
            snap.corp_projects.get(&pid).map(|p| p.name.clone()).unwrap_or_default(),
            det.creator_id,
            corp_id,
        ))
    });
    match res {
        Ok((updated_name, creator_id, corp_id)) => {
            if new_name_opt.is_some() {
                let uuid = corp_goal_uuid(pid);
                let _ = ctx.quasar_gateway.publish_notice(
                    notices::goal_scope((corp_id > 0).then_some(corp_id as u32), creator_id.max(0) as u32),
                    notices::goal_name_changed(&uuid, &updated_name),
                    ctx.now_unix(),
                );
            }
            Some(Ok(PyRep::keyval([
                ("projectID", PyRep::Integer(pid)),
                ("name", PyRep::String(updated_name)),
                ("updated", PyRep::Bool(true)),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

#[cfg(test)]
#[path = "social_corp_projects_tests.rs"]
mod social_corp_projects_tests;

#[path = "social_corp_projects_cov_unit_tests.rs"]
#[cfg(test)]
mod social_corp_projects_cov_unit_tests;
