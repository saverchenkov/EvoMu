//! Industry job query handlers, job monitor subscriptions, job formatting, and completion notifications.

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};
use crate::router::{RpcArgs, ServerContext};
use eve_db::IndustryJobRecord;
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, InternalFaultKind, PyRep, RpcFault, UserErrorArg, UserErrorKey,
};
use eve_sde::TypeId;
use std::collections::{HashMap, HashSet, VecDeque};

use super::industry_facilities_bps::{
    compute_industry_job_pause_transition, load_job_cost_meta,
    resolve_facility_modifiers_and_system, IndustryJobCostMeta,
};
use super::pi_helpers;

pub fn solar_system_jump_distance(ctx: &ServerContext, from_sys: u32, to_sys: u32) -> Option<u32> {
    if from_sys == to_sys {
        return Some(0);
    }
    let mut visited = HashSet::from([from_sys]);
    let mut queue = VecDeque::from([(from_sys, 0_u32)]);
    while let Some((curr, dist)) = queue.pop_front() {
        if dist >= 35 {
            continue;
        }
        for jump in ctx.sde.jumps.values() {
            let neighbor_opt = if jump.from_solar_system_id == curr {
                Some(jump.to_solar_system_id)
            } else if jump.to_solar_system_id == curr {
                Some(jump.from_solar_system_id)
            } else {
                None
            };
            if let Some(neighbor) = neighbor_opt {
                if neighbor == to_sys {
                    return Some(dist + 1);
                }
                if visited.insert(neighbor) {
                    queue.push_back((neighbor, dist + 1));
                }
            }
        }
    }
    None
}

pub(crate) fn resolve_decryptor_modifiers_fault(
    ctx: &ServerContext,
    decryptor_type_id: TypeId,
) -> Result<(f64, f64, f64, i32), RpcFault> {
    let Some(dtype) = ctx.sde.types.get(&decryptor_type_id) else {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Decryptor type {decryptor_type_id} not found in SDE"),
        ));
    };
    const GROUP_DECRYPTORS: u32 = 1304;
    if dtype.group_id != GROUP_DECRYPTORS {
        let group_name = ctx
            .sde
            .groups
            .get(&dtype.group_id)
            .map(|g| g.name.clone())
            .unwrap_or_else(|| format!("Group {}", dtype.group_id));
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::RamInventionWrongDecryptor,
            [("groupName", UserErrorArg::Str(group_name))],
        )));
    }
    let prob_mult = dtype
        .default_attributes
        .get(&1112)
        .copied()
        .filter(|&v| v > 0.0)
        .unwrap_or(1.0);
    let me_mod = dtype.default_attributes.get(&1113).copied().unwrap_or(0.0);
    let te_mod = dtype.default_attributes.get(&1114).copied().unwrap_or(0.0);
    let runs_mod = dtype
        .default_attributes
        .get(&1124)
        .copied()
        .unwrap_or(0.0)
        .round() as i32;
    Ok((prob_mult, me_mod, te_mod, runs_mod))
}

pub fn resolve_decryptor_modifiers(
    ctx: &ServerContext,
    decryptor_type_id: TypeId,
) -> Result<(f64, f64, f64, i32), BridgeRpcError> {
    resolve_decryptor_modifiers_fault(ctx, decryptor_type_id)
        .map_err(RpcFault::into_bridge_rpc_error)
}

pub fn format_industry_job_pyrep(j: &IndustryJobRecord, meta: &IndustryJobCostMeta) -> PyRep {
    format_industry_job_pyrep_at(j, meta, None, 0)
}

/// Serializes an [`IndustryJobRecord`] for `industryManager.GetJob` / `GetJobsByOwner`.
///
/// When `now_unix` is supplied, active jobs whose `end_unix` has elapsed (or paused jobs
/// paused at or after `end_unix`) are promoted to `"Ready"` (`STATUS_READY = 3`) to match
/// V24.01 `eve/common/script/util/industryCommon.pyj:JobStatus`, and `startDate` / `endDate` /
/// `pauseDate` FILETIMEs subtract `unrebased_offset_secs` (`/advancetime` lead) so dates stay
/// aligned with the client's `blue.os.GetWallclockTime()` baseline.
pub fn format_industry_job_pyrep_at(
    j: &IndustryJobRecord,
    meta: &IndustryJobCostMeta,
    now_unix: Option<u64>,
    unrebased_offset_secs: u64,
) -> PyRep {
    format_industry_job_pyrep_with_system(j, meta, now_unix, unrebased_offset_secs, None)
}

/// Resolves a character's corporation ID from the authoritative DB snapshot before falling back
/// to the session state.
fn caller_corp_id_db_first(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
) -> i64 {
    snap.characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .filter(|&id| id > 0)
        .or(session.corporation_id)
        .unwrap_or(0)
}

/// Returns `true` when `job`/`meta` represent a corporation-owned industry job.
fn is_corp_industry_job(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    job: &IndustryJobRecord,
    meta: &IndustryJobCostMeta,
) -> bool {
    meta.use_corp
        || (meta.owner_id > 0
            && meta.owner_id != job.installer_id
            && (eve_db::is_npc_corporation(&ctx.sde, meta.owner_id)
                || snap.corporations.contains_key(&meta.owner_id)))
}

/// Verifies that `char_id` is a member of player corporation `target_corp_id` and holds CEO,
/// `ROLE_DIRECTOR`, or `ROLE_FACTORY_MANAGER` to inspect its corporation industry jobs.
fn verify_corp_industry_job_read_access_fault(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    target_corp_id: i64,
    now_unix: u64,
) -> Result<(), RpcFault> {
    if eve_db::is_npc_corporation(&ctx.sde, target_corp_id) {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::IndustryJobAccessDenied,
        )));
    }
    if caller_corp_id_db_first(snap, session, char_id) != target_corp_id {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::IndustryJobAccessDenied,
        )));
    }
    let Some(corp) = snap.corporations.get(&target_corp_id) else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::IndustryJobAccessDenied,
        )));
    };
    if !corp.members.is_empty() && !corp.members.contains(&char_id) {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::IndustryJobAccessDenied,
        )));
    }
    let (is_ceo, eff_roles) =
        snap.effective_corp_roles_at_db(target_corp_id, char_id, None, now_unix);
    let has_factory_access = is_ceo
        || eve_db::corp_roles::has_role(eff_roles, eve_db::corp_roles::ROLE_FACTORY_MANAGER);
    if !has_factory_access {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::IndustryJobAccessDenied,
        )));
    }
    Ok(())
}

/// Returns `true` when `char_id` is an active member of player corporation `target_corp_id`
/// in `snap` and holds CEO status or any role bit in `required_roles` from authoritative DB state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn has_corp_monitor_access_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: Option<&SessionState>,
    char_id: i64,
    target_corp_id: i64,
    location_id: Option<i64>,
    required_roles: u64,
    now_unix: u64,
) -> bool {
    if eve_db::is_npc_corporation(&ctx.sde, target_corp_id) {
        return false;
    }
    let char_corp = match session {
        Some(sess) => caller_corp_id_db_first(snap, sess, char_id),
        None => snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0),
    };
    if char_corp != target_corp_id {
        return false;
    }
    let Some(corp) = snap.corporations.get(&target_corp_id) else {
        return false;
    };
    if corp.ceo_id != char_id && !corp.members.is_empty() && !corp.members.contains(&char_id) {
        return false;
    }
    let (is_ceo, caller_roles) =
        snap.effective_corp_roles_at_db(target_corp_id, char_id, location_id, now_unix);
    is_ceo || (caller_roles & required_roles) != 0
}

/// Returns `true` when `char_id` is an active member of player corporation `target_corp_id`
/// and holds CEO status or any role bit in `required_roles` from authoritative DB state.
#[allow(clippy::too_many_arguments)]
fn has_corp_monitor_access(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    target_corp_id: i64,
    location_id: Option<i64>,
    required_roles: u64,
    now_unix: u64,
) -> bool {
    has_corp_monitor_access_in_snap(
        ctx,
        snap,
        Some(session),
        char_id,
        target_corp_id,
        location_id,
        required_roles,
        now_unix,
    )
}

/// Computes a read-only effective job and pause-metadata view at `now_unix` using the canonical
/// pause/resume transition shared with job lifecycle synchronization.
fn effective_industry_job_view(
    snap: &eve_db::WorldStateSnapshot,
    job: &IndustryJobRecord,
    meta: &IndustryJobCostMeta,
    now_unix: u64,
) -> (IndustryJobRecord, IndustryJobCostMeta) {
    let transition = compute_industry_job_pause_transition(snap, job, meta, now_unix, false);
    (transition.job, transition.meta)
}

fn format_industry_job_pyrep_with_system(
    j: &IndustryJobRecord,
    meta: &IndustryJobCostMeta,
    now_unix: Option<u64>,
    unrebased_offset_secs: u64,
    solar_system_id: Option<u32>,
) -> PyRep {
    let owner_id = if meta.owner_id > 0 { meta.owner_id } else { j.installer_id };
    let end_unix = j.start_unix.saturating_add(j.duration_seconds);
    let to_ft = |u: u64| {
        ((u.saturating_sub(unrebased_offset_secs) as i64).saturating_add(11_644_473_600))
            .saturating_mul(10_000_000)
    };
    // Emit V24.01 `industryCommon.JobStatus` integer codes natively so wire replies
    // need no router translation (`Refs #933`). Failed invention jobs emit
    // `STATUS_DELIVERED` (`101`) with `successfulRuns = 0` per V24 `mixins.pyj:GetJobStateLabel`
    // and never fall into `_ => 1` or get promoted to `STATUS_READY` (`3`).
    let is_failed = j.status.eq_ignore_ascii_case("failed");
    let raw_status_int = match j.status.to_ascii_lowercase().as_str() {
        "unsubmitted" => 0_i64,
        "active" | "installed" => 1,
        "paused" => 2,
        "ready" | "completed" => 3,
        "delivered" | "failed" => 101,
        "cancelled" => 102,
        "reverted" => 103,
        _ => 1,
    };
    let status_int = if raw_status_int == 1 && now_unix.is_some_and(|now| now >= end_unix) {
        3
    } else if raw_status_int == 2 && meta.paused_at_unix.is_some_and(|paused_at| paused_at >= end_unix) {
        3
    } else {
        raw_status_int
    };
    let bp_loc_id = if j.blueprint_location_id > 0 {
        j.blueprint_location_id
    } else {
        j.facility_id
    };
    let out_loc_id = if j.output_location_id > 0 {
        j.output_location_id
    } else {
        j.facility_id
    };
    let completed_char_rep = j
        .completed_character_id
        .map(PyRep::Integer)
        .unwrap_or_else(|| {
            if status_int == 101 {
                PyRep::Integer(j.installer_id)
            } else {
                PyRep::None
            }
        });
    let prob = j.probability.map(f64::from).unwrap_or(1.0);
    let job_cost = j.cost.unwrap_or(meta.total_cost_isk);
    let lic_runs = j.licensed_runs.unwrap_or(j.runs) as i64;
    let successful_runs = if is_failed { 0 } else { j.runs as i64 };
    let solar_system_rep = solar_system_id
        .map(|sid| PyRep::Integer(i64::from(sid)))
        .unwrap_or(PyRep::None);
    PyRep::keyval([
        ("jobID", PyRep::Integer(j.job_id)),
        ("installerID", PyRep::Integer(j.installer_id)),
        ("ownerID", PyRep::Integer(owner_id)),
        ("facilityID", PyRep::Integer(j.facility_id)),
        ("stationID", PyRep::Integer(j.facility_id)),
        ("solarSystemID", solar_system_rep),
        ("blueprintID", PyRep::Integer(j.blueprint_item_id)),
        ("blueprintItemID", PyRep::Integer(j.blueprint_item_id)),
        ("blueprintTypeID", PyRep::Integer(j.blueprint_type_id as i64)),
        ("blueprintCopy", PyRep::Integer(0)),
        ("blueprintLocationID", PyRep::Integer(bp_loc_id)),
        ("blueprintLocationFlagID", PyRep::Integer(4)),
        ("activityID", PyRep::Integer(j.activity_id as i64)),
        ("runs", PyRep::Integer(j.runs as i64)),
        ("licensedRuns", PyRep::Integer(lic_runs)),
        ("successfulRuns", PyRep::Integer(successful_runs)),
        ("productTypeID", PyRep::Integer(j.product_type_id as i64)),
        ("optionalTypeID", PyRep::None),
        ("optionalTypeID2", PyRep::None),
        ("outputLocationID", PyRep::Integer(out_loc_id)),
        ("outputFlagID", PyRep::Integer(4)),
        ("completedCharacterID", completed_char_rep),
        ("status", PyRep::Integer(status_int)),
        ("durationSeconds", PyRep::Integer(j.duration_seconds as i64)),
        ("timeInSeconds", PyRep::Integer(j.duration_seconds as i64)),
        ("startUnix", PyRep::Integer(j.start_unix as i64)),
        ("endUnix", PyRep::Integer(end_unix as i64)),
        ("pauseUnix", meta.paused_at_unix.map(|p| PyRep::Integer(p as i64)).unwrap_or(PyRep::None)),
        ("startDate", PyRep::Integer(to_ft(j.start_unix))),
        ("endDate", PyRep::Integer(to_ft(end_unix))),
        ("pauseDate", meta.paused_at_unix.map(|p| PyRep::Integer(to_ft(p))).unwrap_or(PyRep::None)),
        ("cost", PyRep::Real(job_cost)),
        ("probability", PyRep::Real(prob)),
        ("estimatedItemValueISK", PyRep::Real(meta.eiv_isk)),
        ("baseJobCost", PyRep::Real(meta.base_job_cost_isk)),
        ("facilityTaxISK", PyRep::Real(meta.facility_tax_isk)),
        ("sccSurchargeISK", PyRep::Real(meta.scc_surcharge_isk)),
        ("alphaCloneTaxISK", PyRep::Real(meta.alpha_clone_tax_isk)),
        ("totalJobCostISK", PyRep::Real(meta.total_cost_isk)),
    ])
}

/// Resolves the authoritative solar system ID for an industry job's facility from SDE
/// stations/celestials, player Upwell structures, or deployed facility items.
pub(crate) fn resolve_industry_job_solar_system_id(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    facility_id: i64,
) -> Option<u32> {
    let mut cur = facility_id;
    // Evaluate `facility_id` plus up to 4 item-container hops before failing closed.
    for _ in 0..=4 {
        if cur <= 0 {
            return None;
        }
        if let Some(st) = ctx.sde.stations.get(&cur) {
            return Some(st.solar_system_id);
        }
        if let Some(st) = snap.structures.get(&cur) {
            return (st.solar_system_id > 0).then_some(st.solar_system_id);
        }
        if let Some(sys_id) = u32::try_from(cur)
            .ok()
            .filter(|id| ctx.sde.solar_systems.contains_key(id))
        {
            return Some(sys_id);
        }
        if let Some(sys_id) = ctx.sde.location_solar_system(cur) {
            return Some(sys_id);
        }
        let Some(it) = snap.items.get(&cur) else {
            return None;
        };
        if it.location_id == cur {
            return None;
        }
        cur = it.location_id;
    }
    None
}

/// Serializes an industry job consistently for both `GetJob` and `GetJobsByOwner`,
/// preserving the job row with `solarSystemID = None` when the facility location cannot resolve
/// so players never see active/owned jobs silently vanish from the list.
fn format_effective_job_pyrep(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    j: &IndustryJobRecord,
    meta: &IndustryJobCostMeta,
    now_unix: u64,
    unrebased_offset_secs: u64,
) -> PyRep {
    let sys_id_opt = resolve_industry_job_solar_system_id(ctx, snap, j.facility_id);
    if sys_id_opt.is_none() {
        tracing::warn!(
            job_id = j.job_id,
            facility_id = j.facility_id,
            "industry job facility solar system unresolvable; returning solarSystemID=None"
        );
    }
    let (j_view, meta_view) = effective_industry_job_view(snap, j, meta, now_unix);
    format_industry_job_pyrep_with_system(
        &j_view,
        &meta_view,
        Some(now_unix),
        unrebased_offset_secs,
        sys_id_opt,
    )
}

pub(crate) fn restore_blueprint_flag(
    bp_owner_id: i64,
    meta: &IndustryJobCostMeta,
) -> eve_db::InventoryFlag {
    use eve_db::InventoryFlag;
    match meta.blueprint_original_flag {
        Some(f) if f != InventoryFlag::Locked && f != InventoryFlag::None => f,
        _ if meta.use_corp && bp_owner_id == meta.owner_id => InventoryFlag::CorpSAG1,
        _ => InventoryFlag::Hangar,
    }
}

pub(crate) fn emit_industry_job(
    ctx: &ServerContext,
    char_id: i64,
    owner_id: i64,
    job_id: i64,
    bp_iid: i64,
    status: i64,
    runs: i64,
) {
    use crate::router::NotificationTarget;
    let eff_owner = if owner_id > 0 { owner_id } else { char_id };
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnIndustryJob {
            job_id,
            owner_id: eff_owner,
            blueprint_id: bp_iid,
            installer_id: char_id,
            status,
            successful_runs: runs,
        },
    );
    if status == 1 {
        let fac_sys = ctx.db.with_snapshot(|snap| {
            snap.industry_jobs.get(&job_id).and_then(|j| {
                resolve_facility_modifiers_and_system(ctx, snap, j.facility_id)
                    .map(|fac| fac.solar_system_id)
            })
        });
        if let Some(sys_id) = fac_sys {
            crate::services::notify_emitters_tournaments_anomalies::emit_system_activity_updated(
                ctx, sys_id,
            );
        }
    }
}

pub(crate) fn handle_industry_job_queries(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle_industry_job_queries_fault(ctx, session, service, method, args, kwargs)
        .map(|res| res.map_err(RpcFault::into_bridge_rpc_error))
}

pub(crate) fn handle_industry_job_queries_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, RpcFault>> {
    match (service, method) {
        ("industryManager", "GetJobCounts") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let counts = ctx.db.with_snapshot(|snap| {
                let char_skills = snap.skills.get(&char_id);
                let skill_lvl = |sid: TypeId| -> u8 {
                    char_skills.and_then(|m| m.get(&sid)).map(|s| s.level).unwrap_or(0)
                };
                let mfg_max = 1 + (skill_lvl(3387) as i64) + (skill_lvl(24625) as i64);
                let sci_max = 1 + (skill_lvl(3406) as i64) + (skill_lvl(24624) as i64);
                let react_max = 1 + (skill_lvl(45748) as i64) + (skill_lvl(45749) as i64);
                let mfg_used = snap
                    .industry_jobs
                    .values()
                    .filter(|j| {
                        j.installer_id == char_id
                            && matches!(j.status.as_str(), "Active" | "Paused" | "Ready")
                            && j.activity_id == 1
                    })
                    .count() as i64;
                let sci_used = snap
                    .industry_jobs
                    .values()
                    .filter(|j| {
                        j.installer_id == char_id
                            && matches!(j.status.as_str(), "Active" | "Paused" | "Ready")
                            && matches!(j.activity_id, 3 | 4 | 5 | 8)
                    })
                    .count() as i64;
                let react_used = snap
                    .industry_jobs
                    .values()
                    .filter(|j| {
                        j.installer_id == char_id
                            && matches!(j.status.as_str(), "Active" | "Paused" | "Ready")
                            && j.activity_id == 9
                    })
                    .count() as i64;
                PyRep::keyval([
                    ("manufacturingUsed", PyRep::Integer(mfg_used)),
                    ("manufacturingMax", PyRep::Integer(mfg_max)),
                    ("researchUsed", PyRep::Integer(sci_used)),
                    ("researchMax", PyRep::Integer(sci_max)),
                    ("reactionsUsed", PyRep::Integer(react_used)),
                    ("reactionsMax", PyRep::Integer(react_max)),
                ])
            });
            Some(Ok(counts))
        }

        ("industryManager", "GetJob") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = RpcArgs::new(args, kwargs);
            let job_id = rpc.get_raw(0, "jobID").and_then(PyRep::as_i64).unwrap_or(0);
            let now_unix = ctx.now_unix();
            let unrebased_offset_secs = ctx.unrebased_clock_offset_secs();
            let res = ctx.db.with_snapshot(|snap| {
                let Some(j) = snap.industry_jobs.get(&job_id) else {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::IndustryJobNotFound,
                    )));
                };
                let meta = load_job_cost_meta(snap, j.job_id).unwrap_or_default();
                if !session.has_gm_role() {
                    if is_corp_industry_job(ctx, snap, j, &meta) {
                        verify_corp_industry_job_read_access_fault(
                            ctx,
                            snap,
                            session,
                            char_id,
                            meta.owner_id,
                            now_unix,
                        )?;
                    } else if j.installer_id != char_id
                        || (meta.owner_id > 0 && meta.owner_id != char_id)
                    {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::IndustryJobAccessDenied,
                        )));
                    }
                }
                Ok(format_effective_job_pyrep(
                    ctx,
                    snap,
                    j,
                    &meta,
                    now_unix,
                    unrebased_offset_secs,
                ))
            });
            Some(res)
        }

        ("industryManager", "GetJobsByOwner") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = RpcArgs::new(args, kwargs);
            let req_owner_id = rpc
                .get_raw(0, "ownerID")
                .and_then(PyRep::as_i64)
                .unwrap_or(char_id);
            let now_unix = ctx.now_unix();
            let unrebased_offset_secs = ctx.unrebased_clock_offset_secs();
            let res = ctx.db.with_snapshot(|snap| {
                if !session.has_gm_role() && req_owner_id != char_id {
                    verify_corp_industry_job_read_access_fault(
                        ctx,
                        snap,
                        session,
                        char_id,
                        req_owner_id,
                        now_unix,
                    )?;
                }
                let jobs = snap
                    .industry_jobs
                    .values()
                    .filter(|j| {
                        let meta = load_job_cost_meta(snap, j.job_id).unwrap_or_default();
                        if is_corp_industry_job(ctx, snap, j, &meta) {
                            meta.owner_id == req_owner_id
                        } else if meta.owner_id > 0 {
                            meta.owner_id == req_owner_id && j.installer_id == req_owner_id
                        } else {
                            j.installer_id == req_owner_id
                        }
                    })
                    .map(|j| {
                        let meta = load_job_cost_meta(snap, j.job_id).unwrap_or_default();
                        format_effective_job_pyrep(
                            ctx,
                            snap,
                            j,
                            &meta,
                            now_unix,
                            unrebased_offset_secs,
                        )
                    })
                    .collect::<Vec<_>>();
                Ok(PyRep::List(jobs))
            });
            Some(res)
        }

        ("industryMonitor", "ConnectJob") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let [job_arg] = args else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "ConnectJob expects 1 argument (job)",
                )));
            };
            let res = pi_helpers::try_pi_mut_snapshot(&ctx.db, |snap| {
                let char_corp = caller_corp_id_db_first(snap, session, char_id);
                let input_loc = job_arg.dict_get("inputLocation");
                let explicit_loc = job_arg
                    .dict_get("inputLocationID")
                    .and_then(|v| v.as_i64())
                    .filter(|&id| id > 0)
                    .or_else(|| {
                        job_arg
                            .dict_get("locationID")
                            .and_then(|v| v.as_i64())
                            .filter(|&id| id > 0)
                    })
                    .or_else(|| {
                        input_loc
                            .and_then(|loc| loc.dict_get("itemID"))
                            .and_then(|v| v.as_i64())
                            .filter(|&id| id > 0)
                    })
                    .or_else(|| {
                        job_arg
                            .dict_get("facilityID")
                            .and_then(|v| v.as_i64())
                            .filter(|&id| id > 0)
                    });
                let (owner_id, location_id, flag_id) = if let Some(loc_id) = explicit_loc {
                    let flg_id = job_arg
                        .dict_get("inputFlagID")
                        .and_then(|v| v.as_i64())
                        .filter(|&f| f > 0)
                        .or_else(|| {
                            job_arg
                                .dict_get("inputFlag")
                                .and_then(|v| v.as_i64())
                                .filter(|&f| f > 0)
                        })
                        .or_else(|| {
                            job_arg
                                .dict_get("flagID")
                                .and_then(|v| v.as_i64())
                                .filter(|&f| f > 0)
                        })
                        .or_else(|| {
                            job_arg
                                .dict_get("flag")
                                .and_then(|v| v.as_i64())
                                .filter(|&f| f > 0)
                        })
                        .or_else(|| {
                            input_loc
                                .and_then(|loc| loc.dict_get("flagID"))
                                .and_then(|v| v.as_i64())
                                .filter(|&f| f > 0)
                        })
                        .unwrap_or(eve_db::InventoryFlag::Hangar as i64);
                    let oid = job_arg
                        .dict_get("ownerID")
                        .and_then(|v| v.as_i64())
                        .filter(|&o| o > 0)
                        .or_else(|| {
                            input_loc
                                .and_then(|loc| loc.dict_get("ownerID"))
                                .and_then(|v| v.as_i64())
                                .filter(|&o| o > 0)
                        })
                        .unwrap_or_else(|| {
                            if eve_db::is_corp_hangar_flag_id(flg_id) {
                                char_corp
                            } else {
                                char_id
                            }
                        });
                    (oid, loc_id, flg_id)
                } else if let Some(job_id) = job_arg
                    .as_i64()
                    .or_else(|| job_arg.dict_get("jobID").and_then(|v| v.as_i64()))
                {
                    let Some(j) = snap.industry_jobs.get(&job_id) else {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::IndustryJobNotFound,
                        )));
                    };
                    let meta = load_job_cost_meta(snap, job_id).unwrap_or_default();
                    let oid = if meta.use_corp && meta.owner_id > 0 {
                        meta.owner_id
                    } else {
                        j.installer_id
                    };
                    let flg_id = if meta.use_corp {
                        eve_db::InventoryFlag::CorpSAG1 as i64
                    } else {
                        eve_db::InventoryFlag::Hangar as i64
                    };
                    (oid, j.facility_id, flg_id)
                } else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::InvalidArgument,
                        "ConnectJob requires a job KeyVal/Object with locationID/inputLocationID or a valid jobID",
                    ));
                };

                if owner_id != char_id && !session.has_gm_role() {
                    let div_bits = if let Some(div_idx) = eve_db::corp_division_from_flag_id(flag_id) {
                        eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx]
                            | eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[div_idx]
                    } else {
                        0
                    };
                    let required_roles = eve_db::corp_roles::ROLE_DIRECTOR
                        | eve_db::corp_roles::ROLE_FACTORY_MANAGER
                        | div_bits;
                    if !has_corp_monitor_access(
                        ctx,
                        snap,
                        session,
                        char_id,
                        owner_id,
                        Some(location_id).filter(|&id| id > 0),
                        required_roles,
                        ctx.now_unix(),
                    ) {
                        return Err(RpcFault::client(ClientError::user_with_args(
                            UserErrorKey::CrpAccessDenied,
                            [(
                                "reason",
                                UserErrorArg::Str(format!(
                                    "Caller {char_id} lacks permission to monitor hangar ({owner_id}, {location_id}, {flag_id})"
                                )),
                            )],
                        )));
                    }
                }

                snap.next_entity_id += 1;
                let monitor_id = snap.next_entity_id;
                let mut monitors =
                    crate::services::notify_emitters_character_services::load_industry_material_monitors(snap);
                monitors.insert(
                    monitor_id,
                    crate::services::notify_emitters_character_services::IndustryMaterialMonitorSub {
                        char_id,
                        owner_id,
                        location_id,
                        flag_id,
                    },
                );
                crate::services::notify_emitters_character_services::save_industry_material_monitors(
                    snap, &monitors,
                );
                if let Some(jid) = job_arg
                    .as_i64()
                    .or_else(|| job_arg.dict_get("jobID").and_then(|v| v.as_i64()))
                {
                    let nid = -8_950_000_000_000_i64 - char_id;
                    let mut set: std::collections::BTreeSet<i64> = snap
                        .owner_notes
                        .get(&nid)
                        .and_then(|n| serde_json::from_str(&n.note).ok())
                        .unwrap_or_default();
                    set.insert(jid);
                    snap.owner_notes.insert(
                        nid,
                        eve_db::OwnerNoteRecord {
                            note_id: nid,
                            character_id: char_id,
                            item_id: jid,
                            label: "industry_monitor".into(),
                            note: serde_json::to_string(&set).unwrap_or_default(),
                            timestamp_unix: 0,
                        },
                    );
                }

                let avail_entries: Vec<(PyRep, PyRep)> =
                    crate::services::notify_emitters_character_services::collect_available_monitor_materials(
                        snap,
                        owner_id,
                        location_id,
                        flag_id,
                    )
                    .into_iter()
                    .map(|(tid, qty)| (PyRep::Integer(i64::from(tid)), PyRep::Integer(qty)))
                    .collect();
                Ok(PyRep::Tuple(vec![
                    PyRep::Integer(monitor_id),
                    PyRep::Dict(avail_entries),
                ]))
            });
            Some(res)
        }

        ("industryMonitor", "DisconnectJob") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = RpcArgs::new(args, kwargs);
            let job_id_opt = rpc
                .get_raw(0, "jobID")
                .and_then(|arg| {
                    arg.as_i64()
                        .or_else(|| arg.dict_get("jobID").and_then(PyRep::as_i64))
                })
                .filter(|&id| id > 0);
            let res = pi_helpers::try_pi_mut_snapshot(&ctx.db, |snap| {
                    let mut monitors = crate::services::notify_emitters_character_services::load_industry_material_monitors(snap);
                    let Some(job_id) = job_id_opt else {
                        let before_len = monitors.len();
                        monitors.retain(|_, sub| sub.char_id != char_id);
                        if monitors.len() != before_len {
                            crate::services::notify_emitters_character_services::save_industry_material_monitors(snap, &monitors);
                        }
                        let nid = -8_950_000_000_000_i64 - char_id;
                        snap.owner_notes.remove(&nid);
                        return Ok((PyRep::None, Some(None)));
                    };
                    if let Some(sub) = monitors.get(&job_id) {
                        if sub.char_id != char_id && !session.has_gm_role() {
                            return Err(RpcFault::client(ClientError::user_with_args(
                                UserErrorKey::CrpAccessDenied,
                                [(
                                    "reason",
                                    UserErrorArg::Str(format!(
                                        "Monitor {job_id} belongs to another character"
                                    )),
                                )],
                            )));
                        }
                        monitors.remove(&job_id);
                        crate::services::notify_emitters_character_services::save_industry_material_monitors(snap, &monitors);
                        return Ok((PyRep::Bool(true), Some(Some(job_id))));
                    }
                    let Some(j) = snap.industry_jobs.get(&job_id) else {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::IndustryJobNotFound,
                        )));
                    };
                    let meta = load_job_cost_meta(snap, job_id).unwrap_or_default();
                    if j.installer_id != char_id && !session.has_gm_role() {
                        let required_roles = eve_db::corp_roles::ROLE_DIRECTOR
                            | eve_db::corp_roles::ROLE_FACTORY_MANAGER;
                        let allowed = meta.use_corp
                            && has_corp_monitor_access(
                                ctx,
                                snap,
                                session,
                                char_id,
                                meta.owner_id,
                                Some(j.facility_id).filter(|&id| id > 0),
                                required_roles,
                                ctx.now_unix(),
                            );
                        if !allowed {
                            return Err(RpcFault::client(ClientError::user_with_args(
                                UserErrorKey::CrpAccessDenied,
                                [(
                                    "reason",
                                    UserErrorArg::Str(format!(
                                        "Industry job {job_id} does not belong to character {char_id} or caller lacks Director/Factory Manager role"
                                    )),
                                )],
                            )));
                        }
                    }
                    let nid = -8_950_000_000_000_i64 - char_id;
                    let mut set: std::collections::BTreeSet<i64> = snap.owner_notes.get(&nid).and_then(|n| serde_json::from_str(&n.note).ok()).unwrap_or_default();
                    let was_subscribed = set.remove(&job_id);
                    snap.owner_notes.insert(nid, eve_db::OwnerNoteRecord {
                        note_id: nid, character_id: char_id, item_id: job_id, label: "industry_monitor".into(),
                        note: serde_json::to_string(&set).unwrap_or_default(), timestamp_unix: 0,
                    });
                    Ok((
                        PyRep::keyval([
                            ("jobID", PyRep::Integer(j.job_id)),
                            ("connected", PyRep::Bool(false)),
                            ("unsubscribed", PyRep::Bool(was_subscribed)),
                            ("subscriberCharID", PyRep::Integer(char_id)),
                        ]),
                        None,
                    ))
                })
                .map(|(reply, clear_target)| {
                    match clear_target {
                        Some(None) => crate::router::delta_commit_listener::clear_covered_monitors_for_char(ctx, char_id),
                        Some(Some(monitor_id)) => crate::router::delta_commit_listener::clear_covered_monitor_by_id(ctx, monitor_id),
                        None => {}
                    }
                    reply
                });
            Some(res)
        }

        _ => None,
    }
}

/// Authoritative V24.01 FW I-Hub tier facility tax/broker-fee multiplier from
/// `eve/common/script/util/facwarCommon.pyj` (`BENEFITS_BY_LEVEL` `BENEFIT_MARKETREDUCTION` /
/// `BENEFIT_INDUSTRYCOST` = `[0, 10, 20, 30, 40, 50]`%, `GetAdjustedFeePercentage = fee * (1 - 0.1 * level)`).
pub fn compute_facility_tax_bonus_for_tier(base_fee: f64, tier: u8) -> f64 {
    let discount = (f64::from(tier) * 0.10).min(0.50);
    base_fee * (1.0 - discount)
}

pub fn finalize_completed_industry_job_response(
    ctx: &ServerContext,
    char_id: i64,
    method: &str,
    job_id: i64,
    prod_item_id: i64,
    prod_type: TypeId,
    job: &IndustryJobRecord,
) -> Result<PyRep, BridgeRpcError> {
    finalize_completed_industry_job_response_fault(
        ctx,
        char_id,
        method,
        job_id,
        prod_item_id,
        prod_type,
        job,
    )
    .map_err(RpcFault::into_bridge_rpc_error)
}

pub(crate) fn finalize_completed_industry_job_response_fault(
    ctx: &ServerContext,
    char_id: i64,
    method: &str,
    job_id: i64,
    prod_item_id: i64,
    prod_type: TypeId,
    job: &IndustryJobRecord,
) -> Result<PyRep, RpcFault> {
    let bp_owner_id = ctx.db.with_snapshot(|snap| {
        load_job_cost_meta(snap, job_id)
            .filter(|m| m.use_corp && m.owner_id > 0)
            .map(|m| m.owner_id)
            .unwrap_or(char_id)
    });
    emit_industry_job(
        ctx,
        char_id,
        bp_owner_id,
        job_id,
        job.blueprint_item_id,
        101,
        job.runs as i64,
    );
    if job.activity_id == 1 {
        crate::quasar_gateway::isolate_side_effect("industry_pi.job_delivery_progression", || {
            crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
                ctx,
                char_id,
                &["ManufactureItems"],
                job.runs.max(1) as u64,
                Some(job.product_type_id as i64),
            );
            ctx.quasar_gateway.progression.daily_goals.on_gameplay_event(char_id as u32, 5, 1, &ctx.quasar_gateway);
            let prod_group_id = ctx.sde.types.get(&job.product_type_id).map(|t| t.group_id);
            ctx.quasar_gateway.progression.career_goals.on_career_gameplay_event(
                char_id as u32,
                crate::services::quasar_career_goals::CareerGameplayEvent {
                    activity_kind: "manufacturing",
                    type_id: Some(job.product_type_id),
                    group_id: prod_group_id,
                    ..Default::default()
                },
                1,
                &ctx.quasar_gateway,
            );
            ctx.quasar_gateway.progression.extra.on_campaign_gameplay_event(
                char_id as u32,
                crate::services::quasar_campaign_state::CampaignEvent {
                    method: "ManufactureItem",
                    type_id: Some(job.product_type_id),
                    solar_system_id: None,
                    faction_id: None,
                },
                1,
                ctx.now_unix(),
                &ctx.quasar_gateway,
            );
            ctx.quasar_gateway.progression.achievements.on_gameplay_event_by_name(
                char_id as u32,
                &["industryManufacturingJobDeliveredCount", "typeManufacturedCount"],
                1,
                ctx.now_unix(),
                &ctx.quasar_gateway,
            );
        });
    }
    if method == "CompleteJob" && job.activity_id == 8 && prod_item_id == 0 {
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::RamInventionJobFailed,
            [(
                "info",
                UserErrorArg::Str("Invention roll failed to produce a tech II blueprint".to_owned()),
            )],
        )));
    }
    Ok(PyRep::keyval([
        ("jobID", PyRep::Integer(job_id)),
        ("deliveredItemID", if prod_item_id > 0 { PyRep::Integer(prod_item_id) } else { PyRep::None }),
        ("createdBpcItemID", if prod_item_id > 0 { PyRep::Integer(prod_item_id) } else { PyRep::None }),
        ("productTypeID", PyRep::Integer(prod_type as i64)),
        ("inventionSucceeded", PyRep::Bool(job.activity_id == 8 && prod_item_id > 0)),
    ]))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("industryManager", "GetJobCounts", RpcDispatchHandler::Sync(handle_industry_job_queries)),
    rpc_entry("industryManager", "GetJob", RpcDispatchHandler::Sync(handle_industry_job_queries)),
    rpc_entry("industryManager", "GetJobsByOwner", RpcDispatchHandler::Sync(handle_industry_job_queries)),
    rpc_entry("industryMonitor", "ConnectJob", RpcDispatchHandler::Sync(handle_industry_job_queries)),
    rpc_entry("industryMonitor", "DisconnectJob", RpcDispatchHandler::Sync(handle_industry_job_queries)),
];
