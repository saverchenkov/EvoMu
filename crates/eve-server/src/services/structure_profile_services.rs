//! `structure_profile_services` — Per-service ACL group bindings, per-ACL-group tax resolution,
//! and V24 `structures/services.pyj` & `structures/settings.pyj` enforcement (`feat:structures.profiles`).

#![forbid(unsafe_code)]

use std::collections::HashMap;

use eve_db::WorldStateSnapshot;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

use crate::router::ServerContext;
use crate::services::station_structure::{
    structure_lifecycle as life,
    structure_upwell_ops::{
        self as ops, err, load_ext_state, save_ext_state, validate_and_classify_entity,
        StructureAccessProfile, StructureExtendedState,
    },
};

pub use crate::domain::structure_acl::{
    effective_profile_for_structure, evaluate_domain_acl_on_profile,
    is_v24_or_legacy_service_online, is_v24_or_legacy_service_online_at,
    StructureServiceKind, CATEGORY_HULL_DEFENSE, NO_GROUP_ID, SERVICE_AUTOMOONMINING,
    SERVICE_CYNO_BEACON, SERVICE_DOCKING, SERVICE_FITTING, SERVICE_INDUSTRY,
    SERVICE_JUMP_BRIDGE, SERVICE_JUMP_CLONE, SERVICE_LABORATORY,
    SERVICE_LABORATORY_COPYING, SERVICE_LABORATORY_INVENTION,
    SERVICE_LABORATORY_RESEARCH_MATERIAL, SERVICE_LABORATORY_RESEARCH_TIME,
    SERVICE_MANUFACTURING, SERVICE_MANUFACTURING_BASIC, SERVICE_MANUFACTURING_CAPITAL,
    SERVICE_MANUFACTURING_SUPERCAPITAL, SERVICE_MARKET, SERVICE_MEDICAL, SERVICE_MOONMINING,
    SERVICE_OFFICES, SERVICE_REACTIONS, SERVICE_REACTIONS_BIOCHEMICAL,
    SERVICE_REACTIONS_COMPOSITE, SERVICE_REACTIONS_HYBRID, SERVICE_REPAIR,
    SERVICE_REPROCESSING, SETTING_AUTOMOONMINING, SETTING_CLONINGBAY_TAX,
    SETTING_CORP_RENT_OFFICE, SETTING_CYNO_BEACON, SETTING_DEFENSE_CAN_CONTROL_STRUCTURE,
    SETTING_HOUSING_CAN_DOCK, SETTING_INDUSTRY_TAX, SETTING_INVENTION_TAX,
    SETTING_JUMP_BRIDGE_ACTIVATION, SETTING_MANUFACTURING_CAPITAL_TAX,
    SETTING_MANUFACTURING_SUPERCAPITAL_TAX, SETTING_MANUFACTURING_TAX, SETTING_MARKET_TAX,
    SETTING_REACTION_BIOCHEMICAL_TAX, SETTING_REACTION_COMPOSITE_TAX,
    SETTING_REACTION_HYBRID_TAX, SETTING_REPROCESSING_TAX, SETTING_RESEARCH_TAX,
};
pub(crate) use crate::domain::structure_acl::is_structure_market_online;
#[cfg(test)]
pub(crate) use crate::domain::structure_acl::resolve_structure_broker_rate;

fn structure_access_err_to_rpc(err: crate::domain::structure_acl::StructureServiceAccessError) -> BridgeRpcError {
    match err {
        crate::domain::structure_acl::StructureServiceAccessError::Plain(de) => {
            BridgeRpcError::new(de.code, de.message)
        }
        crate::domain::structure_acl::StructureServiceAccessError::ServiceAccessDenied {
            structure_id,
            char_id,
            structure_name,
            service,
            reason,
            message,
        } => BridgeRpcError::structure_service_access_denied(
            structure_id,
            char_id,
            &structure_name,
            service,
            reason,
            message,
        ),
        crate::domain::structure_acl::StructureServiceAccessError::QuantumCoreRequiredRepair {
            structure_id,
            structure_name,
            message,
        } => BridgeRpcError::quantum_core_required_repair(
            structure_id,
            &structure_name,
            message,
        ),
    }
}

/// Validates and encodes a profile service setting rate/fee into `1/10_000` basis units.
/// Percentage tax settings require a finite rate in `0.0..=1.0`; flat-ISK settings (`20`, `23`, `34`, `35894`)
/// accept finite non-negative ISK values up to `1_000_000_000_000.0`.
pub fn encode_service_setting_bps(setting_id: i64, raw: f64) -> Result<i64, BridgeRpcError> {
    let allows_flat_isk = matches!(
        setting_id,
        SETTING_CORP_RENT_OFFICE | SETTING_CLONINGBAY_TAX | SETTING_JUMP_BRIDGE_ACTIVATION | 35_894 | 15
    );
    let max_allowed = if allows_flat_isk { 1_000_000_000_000.0 } else { 1.0 };
    if !raw.is_finite() || raw < 0.0 || raw > max_allowed {
        return Err(err(
            "InvalidStructureTaxRate",
            "Structure service tax rate must be a finite number in valid range",
        ));
    }
    Ok((raw * 10_000.0).round() as i64)
}

/// Validates all ACL group IDs referenced by `service_acl_updates` against `ext.owner_groups`
/// and corporation ownership (`owner_corp`).
pub fn validate_service_acl_groups(
    ext: &StructureExtendedState,
    session: &SessionState,
    char_id: i64,
    owner_corp: i64,
    service_acl_updates: &HashMap<i64, Vec<(i64, f64)>>,
) -> Result<HashMap<i64, Vec<(i64, i64)>>, BridgeRpcError> {
    let mut encoded: HashMap<i64, Vec<(i64, i64)>> = HashMap::with_capacity(service_acl_updates.len());
    for (&sid, rows) in service_acl_updates {
        let mut out_rows = Vec::with_capacity(rows.len());
        for &(gid, raw_val) in rows {
            if gid < 0 {
                return Err(err("AccessGroupNotFound", format!("Invalid negative access group {gid}")));
            }
            if gid > 0 {
                let grp = ext
                    .owner_groups
                    .get(&gid)
                    .ok_or_else(|| err("AccessGroupNotFound", format!("Access group {gid} not found")))?;
                if grp.owner_corp_id != 0 && owner_corp != 0 && grp.owner_corp_id != owner_corp {
                    return Err(err(
                        "StructureOwnershipViolation",
                        "Cannot attach an access group owned by another corporation",
                    ));
                }
                if grp.owner_corp_id == 0 && grp.creator_id != char_id && !session.has_gm_role() {
                    return Err(err(
                        "StructureOwnershipViolation",
                        "Cannot attach an access group owned by another character",
                    ));
                }
            }
            let bps = encode_service_setting_bps(sid, raw_val)?;
            out_rows.push((gid, bps));
        }
        encoded.insert(sid, out_rows);
    }
    Ok(encoded)
}

/// Applies validated `encoded_service_acls` to `prof`, keeping legacy `service_settings` synced with
/// the minimum configured rate for flat-fallback callers while never mutating Docking ACLs.
pub fn apply_service_acls_to_profile(
    prof: &mut StructureAccessProfile,
    encoded_service_acls: HashMap<i64, Vec<(i64, i64)>>,
) {
    for (sid, rows) in encoded_service_acls {
        if let Some(min_bps) = rows.iter().map(|&(_, bps)| bps).min() {
            prof.service_settings.insert(sid, min_bps);
        }
        prof.service_acl_rules.insert(sid, rows);
    }
}

pub use crate::domain::structure_acl::check_service_domain_acl_and_tax_domain;

fn candidate_settings_for_service_query(
    _ctx: &ServerContext,
    _snap: &WorldStateSnapshot,
    _prof: &StructureAccessProfile,
    _structure_id: i64,
    service_id: i64,
) -> (Vec<i64>, bool, &'static [i64]) {
    match service_id {
        SERVICE_DOCKING | SERVICE_FITTING => (vec![SETTING_HOUSING_CAN_DOCK], false, &[SETTING_HOUSING_CAN_DOCK]),
        SERVICE_OFFICES => (vec![SETTING_CORP_RENT_OFFICE], false, &[SETTING_CORP_RENT_OFFICE]),
        SERVICE_REPROCESSING => (vec![SETTING_REPROCESSING_TAX], false, &[SETTING_REPROCESSING_TAX]),
        SERVICE_MARKET => (vec![SETTING_MARKET_TAX], false, &[SETTING_MARKET_TAX]),
        SERVICE_MEDICAL | SERVICE_JUMP_CLONE => (vec![SETTING_CLONINGBAY_TAX], false, &[SETTING_CLONINGBAY_TAX]),
        SERVICE_REPAIR => (vec![SERVICE_REPAIR], false, &[SERVICE_REPAIR]),
        SERVICE_MOONMINING => (vec![SERVICE_MOONMINING], false, &[SERVICE_MOONMINING]),
        SERVICE_JUMP_BRIDGE => (vec![SETTING_JUMP_BRIDGE_ACTIVATION], false, &[SETTING_JUMP_BRIDGE_ACTIVATION]),
        SERVICE_CYNO_BEACON => (vec![SETTING_CYNO_BEACON], false, &[SETTING_CYNO_BEACON]),
        SERVICE_AUTOMOONMINING => (vec![SETTING_AUTOMOONMINING], false, &[SETTING_AUTOMOONMINING]),
        SERVICE_INDUSTRY => (
            vec![
                SETTING_MANUFACTURING_TAX,
                SETTING_MANUFACTURING_CAPITAL_TAX,
                SETTING_MANUFACTURING_SUPERCAPITAL_TAX,
                SETTING_RESEARCH_TAX,
                SETTING_INVENTION_TAX,
                SETTING_REACTION_COMPOSITE_TAX,
                SETTING_REACTION_BIOCHEMICAL_TAX,
                SETTING_REACTION_HYBRID_TAX,
                SETTING_INDUSTRY_TAX,
            ],
            true,
            &[SETTING_INDUSTRY_TAX, SETTING_MANUFACTURING_TAX],
        ),
        SERVICE_MANUFACTURING => (
            vec![
                SETTING_MANUFACTURING_TAX,
                SETTING_MANUFACTURING_CAPITAL_TAX,
                SETTING_MANUFACTURING_SUPERCAPITAL_TAX,
                SETTING_INDUSTRY_TAX,
            ],
            true,
            &[SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_MANUFACTURING_BASIC => (
            vec![SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_MANUFACTURING_CAPITAL => (
            vec![SETTING_MANUFACTURING_CAPITAL_TAX, SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_MANUFACTURING_CAPITAL_TAX, SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_MANUFACTURING_SUPERCAPITAL => (
            vec![SETTING_MANUFACTURING_SUPERCAPITAL_TAX, SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_MANUFACTURING_SUPERCAPITAL_TAX, SETTING_MANUFACTURING_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_LABORATORY => (
            vec![SETTING_RESEARCH_TAX, SETTING_INVENTION_TAX, SETTING_INDUSTRY_TAX],
            true,
            &[SETTING_RESEARCH_TAX, SETTING_INVENTION_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_LABORATORY_RESEARCH_TIME | SERVICE_LABORATORY_RESEARCH_MATERIAL | SERVICE_LABORATORY_COPYING => {
            (vec![SETTING_RESEARCH_TAX, SETTING_INDUSTRY_TAX], false, &[SETTING_RESEARCH_TAX, SETTING_INDUSTRY_TAX])
        }
        SERVICE_LABORATORY_INVENTION => (
            vec![SETTING_INVENTION_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_INVENTION_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_REACTIONS => (
            vec![
                SETTING_REACTION_COMPOSITE_TAX,
                SETTING_REACTION_BIOCHEMICAL_TAX,
                SETTING_REACTION_HYBRID_TAX,
                SETTING_INDUSTRY_TAX,
            ],
            true,
            &[
                SETTING_REACTION_COMPOSITE_TAX,
                SETTING_REACTION_BIOCHEMICAL_TAX,
                SETTING_REACTION_HYBRID_TAX,
                SETTING_INDUSTRY_TAX,
            ],
        ),
        SERVICE_REACTIONS_COMPOSITE => (
            vec![SETTING_REACTION_COMPOSITE_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_REACTION_COMPOSITE_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_REACTIONS_BIOCHEMICAL => (
            vec![SETTING_REACTION_BIOCHEMICAL_TAX, SETTING_REACTION_COMPOSITE_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_REACTION_BIOCHEMICAL_TAX, SETTING_REACTION_COMPOSITE_TAX, SETTING_INDUSTRY_TAX],
        ),
        SERVICE_REACTIONS_HYBRID => (
            vec![SETTING_REACTION_HYBRID_TAX, SETTING_REACTION_COMPOSITE_TAX, SETTING_INDUSTRY_TAX],
            false,
            &[SETTING_REACTION_HYBRID_TAX, SETTING_REACTION_COMPOSITE_TAX, SETTING_INDUSTRY_TAX],
        ),
        other => (vec![other], false, &[]),
    }
}

/// Evaluates whether `char_id` can use `service_id` on `structure_id` at `ctx.now_unix()` and
/// returns `Some(bps)` (basis points / encoded fee) if allowed, or `None` if offline or denied by
/// Docking or Service ACL.
pub fn evaluate_character_service_bps(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    service_id: i64,
    default_bps: i64,
) -> Option<i64> {
    evaluate_character_service_bps_at(
        ctx,
        snap,
        structure_id,
        char_id,
        service_id,
        default_bps,
        None,
    )
}

/// Evaluates whether `char_id` can use `service_id` on `structure_id` at `now_unix_opt`
/// (defaulting to `ctx.now_unix()`) and returns `Some(bps)` if allowed, or `None` if offline or
/// denied by Docking, PowerState (`Abandoned` for `SERVICE_REPAIR | 13`), or Service ACL.
pub fn evaluate_character_service_bps_at(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    service_id: i64,
    default_bps: i64,
    now_unix_opt: Option<u64>,
) -> Option<i64> {
    let now = now_unix_opt.unwrap_or_else(|| ctx.now_unix());
    let st = snap.structures.get(&structure_id)?;
    if !life::is_operational(&st.state) {
        return None;
    }
    let is_external_flex = matches!(service_id, SERVICE_JUMP_BRIDGE | SERVICE_CYNO_BEACON | 9 | 35_913)
        && matches!(st.type_id, 35_840 | 35_841);
    if !is_external_flex
        && !ops::evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(now))
    {
        return None;
    }
    if !is_v24_or_legacy_service_online_at(ctx, snap, structure_id, service_id, Some(now)) {
        return None;
    }
    let ext = load_ext_state(snap);
    if let Some(prof) = effective_profile_for_structure(&ext, structure_id, Some(now)) {
        // `StructureAccessProfile` setting maps are keyed by `settingID` (`structures/settings.pyj`),
        // not `serviceID` (`structures/services.pyj`): resolve disablement and flat fees only via mapped setting IDs.
        let (cands, any_of, flat_keys) =
            candidate_settings_for_service_query(ctx, snap, prof, structure_id, service_id);
        let specific_cands: Vec<i64> = cands
            .iter()
            .copied()
            .filter(|&sid| sid != SETTING_INDUSTRY_TAX)
            .collect();
        let setting_disabled = if any_of {
            cands
                .iter()
                .all(|sid| prof.general_settings.get(sid) == Some(&false))
                || (!specific_cands.is_empty()
                    && specific_cands
                        .iter()
                        .all(|sid| prof.general_settings.get(sid) == Some(&false)))
                || (cands.contains(&SETTING_INDUSTRY_TAX)
                    && prof.general_settings.get(&SETTING_INDUSTRY_TAX) == Some(&false)
                    && !specific_cands
                        .iter()
                        .any(|sid| prof.general_settings.get(sid) == Some(&true)))
        } else {
            cands
                .iter()
                .find_map(|sid| prof.general_settings.get(sid).copied())
                == Some(false)
        };
        if setting_disabled
            || (service_id == SERVICE_FITTING
                && prof.general_settings.get(&SERVICE_FITTING) == Some(&false))
        {
            return None;
        }
        match evaluate_domain_acl_on_profile(snap, &ext, prof, char_id, &cands, any_of) {
            Some(Ok(bps)) => return Some(bps),
            Some(Err(())) => return None,
            None => {}
        }
        for &fk in flat_keys {
            if let Some(&bps) = prof.service_settings.get(&fk) {
                return Some(bps);
            }
        }
        // Align domain 20 (Corporation Offices) with `resolve_upwell_office_access_and_quote_in_snap`
        // and `evaluate_character_setting`: deny when a profile is explicitly attached with
        // domain 20 unconfigured (neither ACL rules, flat fee, nor `general_settings[&20] = true`).
        if service_id == SERVICE_OFFICES
            && prof.general_settings.get(&SETTING_CORP_RENT_OFFICE) != Some(&true)
        {
            return None;
        }
    } else if is_external_flex
        && !ops::evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(now))
    {
        return None;
    }
    Some(default_bps)
}

/// Evaluates `CharacterHasSetting(structure_id, setting_id)` against both `general_settings` and
/// `service_acl_rules` (including delayed `ChangeProfiles` transitions).
pub fn evaluate_character_setting(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    setting_id: i64,
) -> bool {
    let now = ctx.now_unix();
    if !snap.structures.contains_key(&structure_id) {
        return false;
    }
    let is_external = matches!(setting_id, SETTING_JUMP_BRIDGE_ACTIVATION | SETTING_CYNO_BEACON);
    if !is_external
        && !ops::evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(now))
    {
        return false;
    }
    let ext = load_ext_state(snap);
    if let Some(prof) = effective_profile_for_structure(&ext, structure_id, Some(now)) {
        if setting_id == SETTING_DEFENSE_CAN_CONTROL_STRUCTURE {
            return snap
                .structures
                .get(&structure_id)
                .is_some_and(|st| crate::services::structure_control_ops::can_character_control_structure_with_profile(snap, &ext, st, Some(prof), char_id));
        }
        if let Some(res) = evaluate_domain_acl_on_profile(snap, &ext, prof, char_id, &[setting_id], false) {
            return res.is_ok();
        }
        if let Some(&granted) = prof.general_settings.get(&setting_id) {
            return granted;
        }
    } else if setting_id == SETTING_DEFENSE_CAN_CONTROL_STRUCTURE {
        return snap
            .structures
            .get(&structure_id)
            .is_some_and(|st| crate::services::structure_control_ops::can_character_control_structure_with_profile(snap, &ext, st, None, char_id));
    } else if is_external
        && !ops::evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(now))
    {
        return false;
    }
    matches!(setting_id, 1 | 2 | SETTING_HOUSING_CAN_DOCK)
}

/// Domain helper for Reprocessing, Clone Bay, Repair, Industry, and Jump Bridge handlers:
/// checks per-service ACL (plus delayed profile apply) and returns `Ok(Some(bps))` when a service
/// ACL rule matched, `Ok(None)` when no per-service ACL was configured, or `Err(BridgeRpcError)` when denied.
pub fn check_service_domain_acl_and_tax(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    candidate_setting_ids: &[i64],
    any_of_candidates: bool,
    now_unix_opt: Option<u64>,
    err_code: &str,
    service_label: &'static str,
) -> Result<Option<i64>, BridgeRpcError> {
    check_service_domain_acl_and_tax_domain(
        snap,
        structure_id,
        char_id,
        candidate_setting_ids,
        any_of_candidates,
        now_unix_opt,
        err_code,
        service_label,
    )
    .map_err(structure_access_err_to_rpc)
}

/// Evaluates unified Upwell structure lifecycle, online service module, access list, per-service
/// ACL profile, and corp-role guards at `now_unix`. Returns `Ok(Some(bps))` when a service-level
/// ACL/setting tax rate (in basis points) applies, `Ok(None)` when allowed without a basis-points rate,
/// or `Err(BridgeRpcError)` when denied.
pub fn require_structure_service_access_in_snap(
    ctx: Option<&ServerContext>,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    service_kind: StructureServiceKind,
    now_unix: u64,
) -> Result<Option<i64>, BridgeRpcError> {
    crate::domain::structure_acl::require_structure_service_access_domain_in_snap(
        ctx,
        snap,
        structure_id,
        char_id,
        service_kind,
        now_unix,
    )
    .map_err(structure_access_err_to_rpc)
}

/// Evaluates [`require_structure_service_access_in_snap`] using `ctx` and `ctx.now_unix()`.
pub fn require_structure_service_access(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    service_kind: StructureServiceKind,
) -> Result<Option<i64>, BridgeRpcError> {
    require_structure_service_access_in_snap(
        Some(ctx),
        snap,
        structure_id,
        char_id,
        service_kind,
        ctx.now_unix(),
    )
}

/// Evaluates Industry activity service ACL (`1` Manufacturing, `3|4|5` Research/Copying, `8` Invention, `9|11` Reactions)
/// and returns `Ok(Some(tax_rate_fraction))` when a per-ACL-group rate applies.
pub fn check_industry_activity_acl_and_tax(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    activity_id: u8,
    now_unix: u64,
) -> Result<Option<f64>, BridgeRpcError> {
    let bps_opt = require_structure_service_access_in_snap(
        None,
        snap,
        structure_id,
        char_id,
        StructureServiceKind::Industry { activity_id },
        now_unix,
    )?;
    Ok(bps_opt.map(|bps| (bps.max(0) as f64 / 10_000.0).clamp(0.0, 1.0)))
}

/// Evaluates Jump Bridge (`35841` Ansiblex) access for `char_id` at `now_unix`, honoring
/// `SETTING_JUMP_BRIDGE_ACTIVATION` (`34`) per-service ACLs when configured, or general structure
/// access otherwise.
pub fn can_character_use_jump_bridge(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix: u64,
) -> bool {
    require_structure_service_access_in_snap(
        None,
        snap,
        structure_id,
        char_id,
        StructureServiceKind::JumpBridge,
        now_unix,
    )
    .is_ok()
}

/// Checks whether `structure_id` (if it is an Upwell structure in `snap.structures`) has an online
/// market service, allows `char_id` structure & `SETTING_MARKET_TAX` (`4`) service ACL access at
/// `now_unix`, and returns `Ok(Some((owner_corp_id, broker_rate, pilot_bps)))` for Upwell structures
/// or `Ok(None)` for NPC stations / unknown IDs.
pub fn check_upwell_market_access_and_rate(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix: u64,
    offline_err_code: &str,
) -> Result<Option<(i64, f64, Option<i64>)>, BridgeRpcError> {
    crate::domain::structure_acl::check_upwell_market_access_and_rate_domain(
        ctx,
        snap,
        structure_id,
        char_id,
        now_unix,
        offline_err_code,
    )
    .map_err(structure_access_err_to_rpc)
}

/// Applies any due delayed structure profile transitions in `snap` and runs `check_upwell_market_access_and_rate`.
pub fn apply_due_profiles_and_check_upwell_market(
    ctx: &ServerContext,
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix: u64,
    offline_err_code: &str,
) -> Result<Option<(i64, f64, Option<i64>)>, BridgeRpcError> {
    if snap.structures.contains_key(&structure_id) {
        let mut ext = load_ext_state(snap);
        if ext.pending_profile_applications.values().any(|&(_, apply_at)| now_unix >= apply_at) {
            let released = ops::apply_pending_profile_applications_with_snap(snap, &mut ext, now_unix);
            if !released.is_empty() {
                crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
            }
        }
    }
    check_upwell_market_access_and_rate(ctx, snap, structure_id, char_id, now_unix, offline_err_code)
}

/// Validates and classifies an entity ID for `ownerGroupManager`, also permitting `0` (`PUBLIC_MEMBER_ID`).
pub fn validate_group_member_entity(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    is_blocked: bool,
) -> Result<(bool, bool, bool), BridgeRpcError> {
    if entity_id == 0 && !is_blocked {
        return Ok((false, false, false));
    }
    validate_and_classify_entity(snap, entity_id)
}

pub fn handle_create_owner_group(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let name = args
        .first()
        .and_then(|a| a.as_str())
        .unwrap_or("Access Group")
        .to_string();
    let description = args
        .get(1)
        .and_then(|a| a.as_str())
        .unwrap_or("")
        .to_string();
    let corp_owned = args
        .get(2)
        .map(|a| matches!(a, PyRep::Bool(true) | PyRep::Integer(1)))
        .unwrap_or(true);
    ctx.db.try_with_mut_snapshot(|snap| {
        let corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if corp_owned {
            ops::require_corp_profile_manager(snap, session, char_id, corp_id)?;
        }
        let mut ext = load_ext_state(snap);
        let group_id = ext.owner_groups.keys().copied().max().unwrap_or(80_000_000) + 1;
        ext.owner_groups.insert(
            group_id,
            ops::AccessGroupRecord {
                group_id,
                creator_id: char_id,
                owner_corp_id: if corp_owned { corp_id } else { 0 },
                name: name.clone(),
                description: description.clone(),
                members: HashMap::new(),
            },
        );
        save_ext_state(snap, &ext);
        Ok(PyRep::keyval([
            ("groupID", PyRep::Integer(group_id)),
            ("name", PyRep::String(name)),
            ("description", PyRep::String(description)),
            ("creatorID", PyRep::Integer(char_id)),
            ("corpOwned", PyRep::Bool(corp_owned)),
        ]))
    })
}

pub fn apply_group_member_batch(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    is_add: bool,
) -> Result<PyRep, BridgeRpcError> {
    use crate::services::structure_acl_defense_rules::{
        is_acl_admin, is_acl_manager_or_admin, is_acl_role_excluded, normalize_acl_role_value,
        sync_profile_docking_entity_after_group_edit, ACL_ROLE_ADMIN, ACL_ROLE_EXCLUDED,
        ACL_ROLE_MANAGER, ACL_ROLE_MEMBER,
    };
    let (_, char_id) = ServerContext::require_character(session)?;
    let group_or_struct_id = ops::arg_i64(args, 0)
        .or(session.structure_id)
        .ok_or_else(|| err("MissingGroupId", "ownerGroupManager requires groupID"))?;
    let explicit_role = match args.get(2) {
        Some(PyRep::Bool(b)) => Some(if *b { ACL_ROLE_EXCLUDED } else { ACL_ROLE_MEMBER }),
        Some(PyRep::Integer(i)) => Some(normalize_acl_role_value(*i)?),
        _ => None,
    };
    let default_role = explicit_role.unwrap_or(ACL_ROLE_MEMBER);
    let members: Vec<(i64, i64)> = match args.get(1) {
        Some(PyRep::Dict(d)) => {
            let mut out = Vec::with_capacity(d.len());
            for (k, v) in d {
                let Some(eid) = k.as_i64() else { continue };
                let role = if let Some(er) = explicit_role {
                    er
                } else {
                    match v {
                        PyRep::Bool(b) => if *b { ACL_ROLE_MEMBER } else { ACL_ROLE_EXCLUDED },
                        PyRep::Integer(i) => normalize_acl_role_value(*i)?,
                        _ => default_role,
                    }
                };
                out.push((eid, role));
            }
            out
        }
        Some(PyRep::List(xs) | PyRep::Tuple(xs)) => {
            let mut out = Vec::with_capacity(xs.len());
            for x in xs {
                match x {
                    PyRep::Integer(eid) => out.push((*eid, default_role)),
                    PyRep::Tuple(pair) | PyRep::List(pair) if !pair.is_empty() => {
                        let Some(eid) = pair[0].as_i64() else { continue };
                        let role = if let Some(er) = explicit_role {
                            er
                        } else if let Some(v) = pair.get(1) {
                            match v {
                                PyRep::Bool(b) => if *b { ACL_ROLE_MEMBER } else { ACL_ROLE_EXCLUDED },
                                PyRep::Integer(i) => normalize_acl_role_value(*i)?,
                                _ => default_role,
                            }
                        } else {
                            default_role
                        };
                        out.push((eid, role));
                    }
                    _ => {}
                }
            }
            out
        }
        Some(PyRep::Integer(eid)) => vec![(*eid, default_role)],
        _ => return Err(err("MissingEntityId", "ownerGroupManager requires memberIDs")),
    };
    let (notify_corp, released) = ctx.db.try_with_mut_snapshot(|snap| {
        let classified: Vec<(i64, i64, (bool, bool, bool))> = members
            .iter()
            .map(|&(eid, role)| {
                let blk = is_acl_role_excluded(role);
                Ok((eid, role, validate_group_member_entity(snap, eid, blk)?))
            })
            .collect::<Result<_, BridgeRpcError>>()?;
        let mut ext = load_ext_state(snap);
        if let Some(grp) = ext.owner_groups.get(&group_or_struct_id) {
            let caller_corp = snap
                .characters
                .get(&char_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0);
            let is_active_corp_dir = grp.owner_corp_id != 0
                && ops::require_corp_profile_manager(snap, session, char_id, grp.owner_corp_id)
                    .is_ok();
            let is_admin_or_dir = is_acl_admin(char_id, caller_corp, grp)
                || is_active_corp_dir
                || session.has_gm_role();
            let is_mgr = is_admin_or_dir || is_acl_manager_or_admin(char_id, caller_corp, grp);
            if !is_mgr {
                return Err(err(
                    "InsufficientCorpRoles",
                    "Caller is not a manager or admin of this access group",
                ));
            }
            let creator_in_owner_corp = grp.owner_corp_id != 0
                && snap
                    .characters
                    .get(&grp.creator_id)
                    .is_some_and(|c| c.corporation_id == grp.owner_corp_id);
            let can_override_creator = session.has_gm_role()
                || (is_active_corp_dir && (char_id != grp.creator_id || !creator_in_owner_corp));
            for &(eid, role, _) in &classified {
                if eid == grp.creator_id && (!is_add || role != ACL_ROLE_ADMIN) && !can_override_creator {
                    return Err(err(
                        "InsufficientCorpRoles",
                        "Cannot remove, demote, or block access group creator",
                    ));
                }
                if !is_admin_or_dir
                    && (eid == grp.creator_id
                        || (is_add && matches!(role, ACL_ROLE_MANAGER | ACL_ROLE_ADMIN))
                        || matches!(grp.members.get(&eid).copied(), Some(ACL_ROLE_MANAGER | ACL_ROLE_ADMIN)))
                {
                    return Err(err(
                        "InsufficientCorpRoles",
                        "ACL Managers cannot grant, overwrite, or remove Admins or Managers",
                    ));
                }
            }
            let owner_corp = grp.owner_corp_id;
            if let Some(grp_mut) = ext.owner_groups.get_mut(&group_or_struct_id) {
                for &(eid, role, _) in &classified {
                    if is_add {
                        grp_mut.members.insert(eid, role);
                    } else {
                        grp_mut.members.remove(&eid);
                    }
                }
            }
            let linked_pids: Vec<i64> = ext
                .profiles_by_id
                .values()
                .filter(|p| {
                    p.access_group_ids.contains(&group_or_struct_id)
                        || p.defense_group_ids.contains(&group_or_struct_id)
                        || p.service_acl_rules
                            .values()
                            .any(|rows| rows.iter().any(|&(gid, _)| gid == group_or_struct_id))
                })
                .map(|p| p.profile_id)
                .collect();
            for pid in linked_pids {
                for &(eid, role, (is_ally, is_corp, _)) in &classified {
                    sync_profile_docking_entity_after_group_edit(
                        &mut ext,
                        pid,
                        group_or_struct_id,
                        eid,
                        is_ally,
                        is_corp,
                        is_add.then_some(role),
                    );
                }
                ops::sync_assigned_structures_for_profile(&mut ext, pid);
            }
            save_ext_state(snap, &ext);
            let released =
                crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(
                    snap,
                );
            Ok((owner_corp, released))
        } else {
            let st = ops::require_structure_corp_manager(snap, session, char_id, group_or_struct_id)?;
            let prof = ext.access_profiles.entry(group_or_struct_id).or_default();
            for (eid, role, (is_ally, is_corp, _)) in classified {
                if eid == 0 {
                    continue;
                }
                let blk = is_acl_role_excluded(role);
                ops::apply_entity_to_profile(prof, eid, is_ally, is_corp, blk, is_add);
                if !is_add && explicit_role.is_none() {
                    ops::apply_entity_to_profile(prof, eid, is_ally, is_corp, !blk, false);
                }
            }
            save_ext_state(snap, &ext);
            let released =
                crate::services::structure_control_ops::release_unauthorized_structure_controllers_in_snap(
                    snap,
                );
            Ok((st.owner_corp_id, released))
        }
    })?;
    crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    if notify_corp > 0 {
        ctx.emit_typed(
            crate::router::NotificationTarget::Corporation(notify_corp),
            crate::router::notify_registry::OnOwnerGroupsUpdated {
                changed_groups: PyRep::Dict(vec![(
                    PyRep::Integer(group_or_struct_id),
                    PyRep::Integer(if is_add { 1 } else { 2 }),
                )]),
            },
        );
    }
    Ok(PyRep::List(Vec::new()))
}

#[cfg(test)] #[path = "structure_profile_services_tests.rs"]
mod structure_profile_services_tests;

