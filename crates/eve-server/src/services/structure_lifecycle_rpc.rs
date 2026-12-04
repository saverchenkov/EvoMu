//! `structure_lifecycle_rpc` — client-facing entry points of the Upwell lifecycle
//! (`structureDeployment.Anchor`, structure fitting, fuel bay jettison, and live combat integration),
//! built on top of [`super::structure_lifecycle`].
#![forbid(unsafe_code)]
use super::structure_lifecycle::{self as life, STATE_ANCHOR_VULNERABLE};
use super::structure_upwell_ops::{load_ext_state, save_ext_state};
use crate::router::notify_registry::{
    OnCorporationStructuresUpdated, OnCurrentStructureStateChanged, OnCynoJammerChanged,
    OnStructureAdded, OnStructureServiceChanged, OnStructureStateChanged,
};
use crate::router::ServerContext;
use crate::services::notify_emitters_character_services::{
    load_job_cost_meta, save_job_cost_meta, IndustryJobCostMeta,
};
use eve_db::{InventoryFlag, UpwellStructureRecord};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{classify_slot_flag, is_player_corporation, is_structure_id, SlotKind};
use glam::DVec3;

/// Checks whether an Upwell structure's industry/reaction service is online and fueled (`feat:industry.job-pause-on-service-offline`, `feat:structures.service-industry`).
pub fn is_structure_industry_service_online(
    snap: &eve_db::WorldStateSnapshot,
    facility_id: i64,
    activity_id: u8,
) -> bool {
    let Some(st) = snap.structures.get(&facility_id) else {
        return true;
    };
    if st.state == "Destroyed" || !st.quantum_core_installed || st.fuel_blocks == 0 {
        return false;
    }
    snap.items.items_in_location(facility_id).any(|it| {
        it.flag.is_service_slot()
            && match activity_id {
                1 => matches!(it.type_id, 35878 | 35881 | 35877),
                3..=5 => matches!(it.type_id, 35891 | 45550 | 35879 | 35880),
                8 => matches!(it.type_id, 35886 | 35879 | 35880),
                9 | 11 => matches!(it.type_id, 45537..=45539 | 35882..=35884 | 35894..=35896),
                _ => matches!(it.type_id, 35879 | 35880 | 35891 | 35886),
            }
            && snap.module_online_states.get(&it.item_id).copied().unwrap_or(true)
            && it.dynamic_attributes.get(&2).copied().unwrap_or(1.0) > 0.0
    })
}

pub fn resolve_facility_offline_moment_opt(
    snap: &eve_db::WorldStateSnapshot,
    facility_id: i64,
) -> Option<u64> {
    load_ext_state(snap)
        .lifecycle
        .get(&facility_id)
        .and_then(|l| l.low_power_since_unix)
}

/// Result of projecting or synchronizing an industry job's pause/resume state against
/// its hosting facility's current online state and offline timestamp.
pub(crate) struct IndustryJobPauseTransition {
    pub(crate) job: eve_db::IndustryJobRecord,
    pub(crate) meta: IndustryJobCostMeta,
    pub(crate) job_changed: bool,
    pub(crate) meta_changed: bool,
}

/// Computes the canonical pause/resume state transition for an active or paused industry job.
/// Shared between mutating lifecycle sync (`sync_industry_job_pause_states_at`) and read-only
/// job views (`effective_industry_job_view`) so UI reads match completion accounting.
pub(crate) fn compute_industry_job_pause_transition(
    snap: &eve_db::WorldStateSnapshot,
    job: &eve_db::IndustryJobRecord,
    meta: &IndustryJobCostMeta,
    now_unix: u64,
    offline_is_now: bool,
) -> IndustryJobPauseTransition {
    let mut j_out = job.clone();
    let mut meta_out = meta.clone();
    let mut job_changed = false;
    let mut meta_changed = false;
    if job.status != "Active" && job.status != "Paused" {
        return IndustryJobPauseTransition {
            job: j_out,
            meta: meta_out,
            job_changed,
            meta_changed,
        };
    }
    let online = is_structure_industry_service_online(snap, job.facility_id, job.activity_id);
    if !online && job.status == "Active" {
        if !meta.ready_before_offline {
            let ready_at = job.start_unix.saturating_add(job.duration_seconds);
            let offline_opt = resolve_facility_offline_moment_opt(snap, job.facility_id)
                .or(offline_is_now.then_some(now_unix));
            if offline_opt.is_some_and(|m| ready_at <= m) {
                meta_out.ready_before_offline = true;
                meta_changed = true;
            } else {
                let pause_ts = offline_opt.unwrap_or(now_unix).max(job.start_unix);
                j_out.status = "Paused".into();
                job_changed = true;
                if meta_out.paused_at_unix.is_none() {
                    meta_out.paused_at_unix = Some(pause_ts);
                    meta_changed = true;
                }
            }
        }
    } else if online && job.status == "Paused" {
        let pause_start = meta_out.paused_at_unix.unwrap_or(now_unix);
        let paused_secs = now_unix.saturating_sub(pause_start);
        j_out.duration_seconds = j_out.duration_seconds.saturating_add(paused_secs);
        j_out.status = "Active".into();
        meta_out.paused_at_unix = None;
        job_changed = true;
        meta_changed = true;
    } else if !online && job.status == "Paused" && meta_out.paused_at_unix.is_none() {
        let pause_ts = resolve_facility_offline_moment_opt(snap, job.facility_id)
            .unwrap_or(now_unix)
            .max(job.start_unix);
        meta_out.paused_at_unix = Some(pause_ts);
        meta_changed = true;
    }
    IndustryJobPauseTransition {
        job: j_out,
        meta: meta_out,
        job_changed,
        meta_changed,
    }
}

pub(crate) fn sync_industry_job_pause_states_at(
    snap: &mut eve_db::WorldStateSnapshot,
    now_unix: u64,
    offline_is_now: bool,
) {
    let job_ids: Vec<i64> = snap.industry_jobs.keys().copied().collect();
    for jid in job_ids {
        let Some(job_snapshot) = snap.industry_jobs.get(&jid).cloned() else {
            continue;
        };
        if job_snapshot.status != "Active" && job_snapshot.status != "Paused" {
            continue;
        }
        let meta = load_job_cost_meta(snap, jid).unwrap_or_default();
        let transition = compute_industry_job_pause_transition(
            snap,
            &job_snapshot,
            &meta,
            now_unix,
            offline_is_now,
        );
        if transition.job_changed {
            snap.industry_jobs.insert(jid, transition.job);
        }
        if transition.meta_changed {
            save_job_cost_meta(snap, jid, &transition.meta);
        }
    }
}

/// Synchronizes active/paused industry jobs when a host structure loses or regains fuel/service (`feat:industry.job-pause-on-service-offline`, `feat:lifecycle.industry-pause-and-many`).
pub fn sync_industry_job_pause_states(snap: &mut eve_db::WorldStateSnapshot, now_unix: u64) {
    sync_industry_job_pause_states_at(snap, now_unix, false);
}

/// Runs the sync at the exact moment a service module is offlined/onlined: jobs finished by then stay deliverable.
pub fn sync_industry_job_pause_states_on_service_change(
    snap: &mut eve_db::WorldStateSnapshot,
    now_unix: u64,
) {
    sync_industry_job_pause_states_at(snap, now_unix, true);
}

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError { code: code.into(), message: message.into(), client_error: None }
}

pub(crate) fn has_structure_manager_role(snap: &eve_db::WorldStateSnapshot, session: &SessionState, char_id: i64, corp_id: i64) -> bool {
    let req_roles = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
    let (is_ceo, eff_roles) =
        snap.effective_corp_roles_at_db(corp_id, char_id, None, 0);
    session.has_gm_role()
        || is_ceo
        || (eff_roles & req_roles) != 0
}

/// `structureDeployment.Anchor(typeID, name)`: deploys the structure at the anchoring ship's
/// position. The structure starts in the 15-minute hull-only anchoring timer; the quantum core
/// is NOT consumed here — it is inserted after the 24 h anchoring reinforcement.
pub async fn handle_anchor(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err("ShipDocked", "Must be undocked in space to anchor an Upwell structure"));
    }
    let ship_id = session.ship_id.ok_or_else(|| err("NoActiveShip", "Anchoring requires an active ship in space"))?;
    let first_arg = args.first().and_then(|a| a.as_i64()).ok_or_else(|| err("InvalidStructureType", "Anchor requires a structure itemID or typeID"))?;
    let (cargo_item_id_opt, type_id) = ctx.db.with_snapshot(|snap| {
        let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        if let Some(item) = snap.items.get(&first_arg) {
            if item.owner_id != char_id && item.owner_id != corp_id {
                return Err(err("ItemOwnershipViolation", format!("Character {char_id} does not own structure item {first_arg}")));
            }
            if item.location_id != ship_id || item.flag != InventoryFlag::Cargo {
                return Err(err("ItemNotInCargo", format!("Item {first_arg} is not in active ship {ship_id} cargo")));
            }
            Ok((Some(first_arg), item.type_id))
        } else if let Ok(u_tid) = u32::try_from(first_arg) {
            Ok((None, u_tid))
        } else {
            Err(err("ItemNotFound", format!("Item or structure type {first_arg} not found")))
        }
    })?;
    if type_id == crate::services::sov_gameplay::TYPE_MERCENARY_DEN {
        return crate::services::sov_gameplay::handle_anchor_mercenary_den_rpc(ctx, session, args).await;
    }
    if type_id == crate::services::sov_services::TYPE_ORBITAL_SKYHOOK {
        return crate::services::sov_gameplay::handle_anchor_skyhook_rpc(ctx, session, args).await;
    }
    if type_id == crate::services::sov_services::TYPE_SOVEREIGNTY_HUB {
        return crate::services::sov_gameplay::handle_anchor_sov_hub_rpc(ctx, session, args).await;
    }
    if ctx.sde.types.get(&type_id).is_some_and(|t| t.category_id == 22 || t.group_id == 361 || t.effect_ids.contains(&649)) {
        if let Some(res) = Box::pin(crate::services::station_structure::handle(
            ctx, session, "posMgr", "AnchorStructure", args, &std::collections::HashMap::new(),
        )).await {
            return res;
        }
    }
    if type_id == 40340 {
        let palatine_exists = ctx.db.with_snapshot(|snap| snap.structures.values().any(|s| s.type_id == 40340 && s.state != "Destroyed"));
        if palatine_exists {
            return Err(err("PalatineKeepstarLimitReached", "Only one Upwell Palatine Keepstar (type 40340) can exist in the universe"));
        }
    }
    let sys_id = session.solar_system_id.ok_or_else(|| err("NoSolarSystem", "Session has no active solarSystemID"))?;
    let profile = life::structure_profile(ctx, type_id).ok_or_else(|| err("InvalidStructureType", format!("Type {type_id} is not an anchorable Upwell structure (category {})", life::CATEGORY_STRUCTURE)))?;
    let (_, is_thera, is_shattered, _) = crate::services::space_destiny::system_wormhole_profile(sys_id);
    if is_thera || is_shattered {
        return Err(err("AnchoringDisallowedInTheraOrShattered", format!("Anchoring structures or starbases is disallowed in Thera or shattered wormhole system {sys_id}")));
    }
    if sys_id == 30_100_000 {
        return Err(err("AnchoringDisallowedInZarzakh", "Capsuleer structure anchoring is prohibited in Zarzakh"));
    }
    if ctx.sde.solar_systems.get(&sys_id).map(|s| s.region_id) == Some(10_000_070) {
        return Err(err("AnchoringDisallowedInPochven", "Upwell structures cannot be anchored in Pochven"));
    }
    let sys_sec = ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(1.0);
    let is_sov_flex = profile.hull_class == life::HullClass::Flex && profile.group_id != 4744 && profile.type_id != 81_826;
    if is_sov_flex && (sys_sec >= 0.0 || sys_id >= 31_000_000) {
        return Err(err("CannotAnchorFlexOutsideSovNull", format!("FLEX structure type {type_id} can only be anchored in sovereign K-space null-security space (system {sys_id})")));
    }
    if matches!(type_id, 35840 | 35841 | crate::services::sov_gameplay::TYPE_TENEBREX_CYNO_JAMMER) {
        crate::services::sov_gameplay::require_flex_sov_upgrade_online(ctx, sys_id, type_id)?;
    }
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let ship_ball_opt = match sys_handle_opt {
        Some(ref sys_handle) => sys_handle
            .get_ball_snapshot(ship_id)
            .await
            .map_err(|e| err("DestinyQueryFailed", e))?,
        None => None,
    };
    let Some((_, ship_ball)) = ship_ball_opt else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "structure_deployment",
            format!("Active ship {ship_id} is not spawned in space in system {sys_id}"),
        ));
    };
    crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
        sys_handle_opt.as_ref(),
        &ship_ball,
        eve_proto::WarpCommand::AnchorStructureOrOrbital,
        "AnchorStructure",
        true,
    )?;
    // Parse both V24 `StructureDeployment.ConfirmDeployment` 10-positional-arg calls
    // `(itemID, x, z, yaw, profileID, structureName, bio, reinforceWeekday, reinforceHour, extraVars)`
    // (`client_expectations.json:101420-101446`, as well as `(..., reinforceWeekday, reinforceHour, name, description, extraVars)`)
    // and `(itemID_or_typeID, [x, y, z], ...)` / `(itemID_or_typeID, name, ...)` forms.
    let (explicit_pos, profile_id_arg, reinforce_window, name, description_opt) = match args.get(1) {
        Some(PyRep::List(coords)) | Some(PyRep::Tuple(coords)) if coords.len() >= 3 => {
            let (Some(x), Some(y), Some(z)) = (coords[0].as_f64(), coords[1].as_f64(), coords[2].as_f64()) else {
                return Err(err("InvalidAnchorCoordinates", "Anchoring coordinates must be valid numbers"));
            };
            let prof_arg = args.get(2).and_then(|a| a.as_i64()).filter(|&p| p > 0);
            let rw = match args.get(3) {
                Some(PyRep::Tuple(seq)) | Some(PyRep::List(seq)) if seq.len() >= 2 => {
                    let a = seq[0].as_i64().unwrap_or(-1);
                    let b = seq[1].as_i64().unwrap_or(-1);
                    if (0..24).contains(&a) && (0..7).contains(&b) {
                        Some((a as u64, b as u64))
                    } else if (0..7).contains(&a) && (0..24).contains(&b) {
                        Some((b as u64, a as u64))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            let nm = args.iter().skip(1).filter_map(|a| a.as_str()).map(str::trim).find(|s| !s.is_empty()).unwrap_or("Upwell Structure").to_string();
            (Some(DVec3::new(x, y, z)), prof_arg, rw, nm, None)
        }
        _ if args.len() >= 8 && !matches!(args.get(1), Some(PyRep::String(_))) => {
            let pos_opt = match (args.get(1), args.get(2)) {
                (Some(PyRep::None), Some(PyRep::None)) | (None, None) => None,
                (Some(ax), Some(az)) => {
                    let (Some(x), Some(z)) = (ax.as_f64(), az.as_f64()) else {
                        return Err(err("InvalidAnchorCoordinates", "Anchoring coordinates must be valid numbers"));
                    };
                    Some(ship_ball.position + DVec3::new(x, 0.0, z))
                }
                _ => return Err(err("InvalidAnchorCoordinates", "Anchoring coordinates must be valid numbers")),
            };
            let prof_arg = args.get(4).and_then(|a| a.as_i64()).filter(|&p| p > 0);
            if matches!(args.get(5), Some(PyRep::String(_))) {
                let nm = args.get(5).and_then(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Upwell Structure").to_string();
                let desc = args.get(6).and_then(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                let rw = match (args.get(8).and_then(|a| a.as_i64()), args.get(7).and_then(|a| a.as_i64())) {
                    (Some(h), Some(d)) if (0..24).contains(&h) && (0..7).contains(&d) => Some((h as u64, d as u64)),
                    _ => None,
                };
                (pos_opt, prof_arg, rw, nm, desc)
            } else {
                let rw = match (args.get(6).and_then(|a| a.as_i64()), args.get(5).and_then(|a| a.as_i64())) {
                    (Some(h), Some(d)) if (0..24).contains(&h) && (0..7).contains(&d) => Some((h as u64, d as u64)),
                    _ => None,
                };
                let nm = args.get(7).and_then(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Upwell Structure").to_string();
                let desc = args.get(8).and_then(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
                (pos_opt, prof_arg, rw, nm, desc)
            }
        }
        _ => {
            let nm = args.iter().skip(1).filter_map(|a| a.as_str()).map(str::trim).find(|s| !s.is_empty()).unwrap_or("Upwell Structure").to_string();
            (None, None, None, nm, None)
        }
    };
    let ansiblex_dest_sys: Option<u32> = if type_id == super::structure_ansiblex_navigation::ANSIBLEX_TYPE_ID {
        let raw_dest = args.iter().skip(1).find_map(|arg| match arg {
            PyRep::Dict(entries) => entries.iter().find_map(|(k, v)| {
                matches!(k.as_str(), Some("destinationSolarsystemID" | "destinationSolarSystemID"))
                    .then(|| v.as_i64())
                    .flatten()
            }),
            PyRep::KeyVal(entries) => ["destinationSolarsystemID", "destinationSolarSystemID"]
                .iter()
                .find_map(|&k| entries.get(k).and_then(|v| v.as_i64())),
            _ => None,
        });
        if let Some(raw) = raw_dest.filter(|&v| v > 0) {
            let dest_sys = u32::try_from(raw)
                .map_err(|_| err("InvalidLinkTarget", format!("Invalid destinationSolarsystemID {raw}")))?;
            if dest_sys == sys_id {
                return Err(err("InvalidLinkTarget", "Cannot link an Ansiblex Jump Gate to the same solar system"));
            }
            if !super::structure_ansiblex_navigation::is_sovereign_nullsec_for_ansiblex(&ctx.sde, sys_id)
                || !super::structure_ansiblex_navigation::is_sovereign_nullsec_for_ansiblex(&ctx.sde, dest_sys)
            {
                return Err(err(
                    "JumpBridgeRequiresSovNull",
                    "Ansiblex Jump Gates can only link between sovereign null-security systems",
                ));
            }
            let dist_ly = crate::services::space_destiny::space_nav_travel::distance_ly(ctx, sys_id, dest_sys);
            if dist_ly > super::structure_ansiblex_navigation::ANSIBLEX_MAX_RANGE_LY {
                return Err(err(
                    "JumpBridgeOutOfRange",
                    format!(
                        "Ansiblex link distance ({dist_ly:.2} LY) exceeds {:.1} LY maximum",
                        super::structure_ansiblex_navigation::ANSIBLEX_MAX_RANGE_LY
                    ),
                ));
            }
            Some(dest_sys)
        } else {
            None
        }
    } else {
        None
    };
    let now = ctx.now_unix();
    let (structure_id, owner_corp_id) = ctx.db.try_with_mut_snapshot(|snap| {
        if type_id == 40340 && snap.structures.values().any(|s| s.type_id == 40340 && s.state != "Destroyed") {
            return Err(err("PalatineKeepstarLimitReached", "Only one Upwell Palatine Keepstar (type 40340) can exist in the universe"));
        }
        let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        if !is_player_corporation(&ctx.sde, corp_id) || !snap.corporations.contains_key(&corp_id) {
            return Err(err("NpcCorpCannotAnchorStructure", format!("Character {char_id} is in NPC corporation {corp_id}; only player corporations may anchor Upwell structures")));
        }
        if !has_structure_manager_role(snap, session, char_id, corp_id) {
            return Err(err("InsufficientCorpRoles", "Anchoring an Upwell structure requires Director or Station Manager role"));
        }
        let (anchor_pos, anchoring_duration_secs) = crate::services::structure_anchoring_rules::validate_and_resolve_anchor(
            ctx,
            snap,
            &profile,
            sys_id,
            corp_id,
            ship_ball.position,
            explicit_pos,
            now,
        )?;
        let ext_pre = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        let explicit_pid = profile_id_arg.filter(|&pid| !(pid == 1 && !ext_pre.profiles_by_id.contains_key(&1)));
        let resolved_profile = if let Some(pid) = explicit_pid {
            let p = ext_pre.profiles_by_id.get(&pid).cloned().ok_or_else(|| {
                err("StructureOwnershipViolation", format!("Structure profile {pid} does not exist or is not owned by corporation {corp_id}"))
            })?;
            if p.owner_corp_id != corp_id {
                return Err(err(
                    "StructureOwnershipViolation",
                    format!(
                        "Cannot attach profile {pid} owned by corporation {} to structure anchored by corporation {corp_id}",
                        p.owner_corp_id
                    ),
                ));
            }
            Some((pid, p))
        } else {
            ext_pre
                .profiles_by_id
                .iter()
                .filter(|(_, p)| p.owner_corp_id == corp_id && p.is_default)
                .min_by_key(|(&pid, _)| pid)
                .map(|(&pid, p)| (pid, p.clone()))
        };
        let item_id = if let Some(cid) = cargo_item_id_opt {
            let item = snap.items.get(&cid).ok_or_else(|| err("MissingStructureItem", format!("Cargo item {cid} not found")))?;
            if (item.owner_id != char_id && item.owner_id != corp_id) || item.location_id != ship_id || item.quantity < 1 || snap.is_item_or_ancestor_locked_or_impounded(cid) {
                return Err(err("MissingStructureItem", format!("Cargo item {cid} not available in cargo")));
            }
            cid
        } else {
            snap.items
                .values()
                .filter(|i| {
                    (i.owner_id == char_id || i.owner_id == corp_id)
                        && i.location_id == ship_id
                        && i.type_id == type_id
                        && i.quantity >= 1
                        && snap
                            .validate_item_for_consumption(
                                i,
                                &eve_db::ConsumeExactOptions {
                                    active_ship_id: Some(ship_id),
                                    ..eve_db::ConsumeExactOptions::for_owner_exact(
                                        Some(char_id),
                                        i.owner_id,
                                        eve_db::ItemClassPolicy::ExactAssembledItem,
                                    )
                                },
                            )
                            .is_ok()
                })
                .map(|i| i.item_id)
                .min()
                .ok_or_else(|| err("MissingStructureItem", format!("Anchoring requires structure type {type_id} in active ship {ship_id} cargo")))?
        };
        if let Some(pre_owner) = snap.items.get(&item_id).map(|i| i.owner_id) {
            let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                Some(char_id),
                pre_owner,
                eve_db::ItemClassPolicy::ExactAssembledItem,
            );
            opts.active_ship_id = Some(ship_id);
            let _ = snap.consume_exact_item_quantity(item_id, 1, opts)
                .map_err(|e| err("ItemLocked", e.to_string()))?;
        }
        let has_prefit_core = ctx
            .sde
            .types
            .get(&type_id)
            .is_some_and(|t| t.default_attributes.get(&5701).copied().unwrap_or(0.0) > 0.0);
        snap.next_entity_id += 1;
        let id = 1_000_000_000_000 + snap.next_entity_id;
        snap.structures.insert(
            id,
            UpwellStructureRecord {
                structure_id: id,
                type_id,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: name.clone(),
                position: anchor_pos.to_array(),
                state: STATE_ANCHOR_VULNERABLE.into(),
                quantum_core_installed: has_prefit_core,
                fuel_blocks: 0,
                // Vulnerability.md: a freshly deployed structure has only structure (hull) HP.
                shield_hp: 0.0,
                armor_hp: 0.0,
                hull_hp: profile.hull_hp,
                reinforced_until_unix: now + life::ANCHOR_VULNERABLE_SECS,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
        let default_hour = snap
            .corp_governance
            .get(&corp_id)
            .map(|g| u64::from(g.reinforce_hour))
            .unwrap_or((now / 3_600) % 24);
        let default_day = snap
            .corp_governance
            .get(&corp_id)
            .map(|g| u64::from(g.reinforce_weekday))
            .unwrap_or(((now / 86_400) + 4) % 7);
        let vuln = reinforce_window.unwrap_or((default_hour, default_day));
        snap.structure_vulnerability_windows.insert(id, vuln);
        let mut ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        ext.lifecycle.entry(id).or_default().anchoring_duration_secs = Some(anchoring_duration_secs);
        if let Some(desc) = description_opt {
            ext.descriptions.insert(id, desc);
        }
        let mut applied_defense = None;
        if let Some((pid, p)) = resolved_profile {
            applied_defense = p.defense_settings.clone();
            ext.access_profiles.insert(id, p);
            ext.structure_profile_id.insert(id, pid);
        }
        if let Some(dest_sys) = ansiblex_dest_sys {
            ext.jump_bridge_desired_dest.insert(id, dest_sys);
            let from_ally = snap.corporations.get(&corp_id).and_then(|c| c.alliance_id);
            if let Some(partner_id) = snap
                .structures
                .values()
                .filter(|s| {
                    if s.structure_id == id
                        || s.type_id != super::structure_ansiblex_navigation::ANSIBLEX_TYPE_ID
                        || s.state == life::STATE_DESTROYED
                        || s.solar_system_id != dest_sys
                    {
                        return false;
                    }
                    let to_ally = snap.corporations.get(&s.owner_corp_id).and_then(|c| c.alliance_id);
                    let same_owner = s.owner_corp_id == corp_id
                        || (from_ally.is_some() && from_ally == to_ally);
                    let reciprocal = ext.jump_bridge_desired_dest.get(&s.structure_id) == Some(&sys_id);
                    let partner_busy = ext.jump_bridge_links.get(&s.structure_id).is_some_and(|pid| {
                        *pid != id
                            && snap
                                .structures
                                .get(pid)
                                .is_some_and(|ps| ps.state != life::STATE_DESTROYED)
                    });
                    same_owner && reciprocal && !partner_busy
                })
                .map(|s| s.structure_id)
                .min()
            {
                ext.jump_bridge_links.insert(id, partner_id);
                ext.jump_bridge_links.insert(partner_id, id);
            }
        }
        crate::services::station_structure::structure_upwell_ops::save_ext_state(snap, &ext);
        if let Some(mut ds) = applied_defense {
            ds.structure_id = id;
            crate::services::structure_acl_defense_rules::save_defense_settings(snap, &ds);
        }
        Ok((id, corp_id))
    })?;
    ensure_structure_ball_in_space(ctx, sys_id, structure_id).await;
    if let Some(st_rec) = ctx.db.with_snapshot(|snap| snap.structures.get(&structure_id).cloned()) {
        crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_structure_delta(ctx, sys_id, &[st_rec], &[]);
    }
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(sys_id),
        OnStructureAdded {
            solar_system_id: i64::from(sys_id),
            structure_id,
        },
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::Corporation(owner_corp_id),
        OnCorporationStructuresUpdated,
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(sys_id),
        OnStructureStateChanged {
            solar_system_id: i64::from(sys_id),
            structure_id,
            state: STATE_ANCHOR_VULNERABLE.into(),
        },
    );
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(sys_id),
        OnCurrentStructureStateChanged {
            solar_system_id: i64::from(sys_id),
            structure_id,
            state: STATE_ANCHOR_VULNERABLE.into(),
        },
    );
    let prefit_core_type = ctx
        .sde
        .types
        .get(&type_id)
        .and_then(|t| t.default_attributes.get(&5701).copied())
        .filter(|&v| v > 0.0)
        .map(|v| v as u32);
    let core_type_id = profile.core_type_id.or(prefit_core_type);
    Ok(PyRep::keyval([
        ("structureID", PyRep::Integer(structure_id)),
        ("state", PyRep::String(STATE_ANCHOR_VULNERABLE.into())),
        ("stateTimerEndUnix", PyRep::Integer((now + life::ANCHOR_VULNERABLE_SECS) as i64)),
        ("quantumCoreInstalled", PyRep::Bool(prefit_core_type.is_some())),
        ("quantumCoreTypeID", core_type_id.map(|c| PyRep::Integer(i64::from(c))).unwrap_or(PyRep::None)),
        ("hullHP", PyRep::Real(profile.hull_hp)),
        ("fuelBlocks", PyRep::Integer(0)),
    ]))
}

/// Validates whether `target_ball_id` is an Upwell structure and, if so, whether `attacker_char_id`
/// may legally apply weapon damage to it right now (`Ok(false)` when `target_ball_id` is not an Upwell structure).
pub fn validate_upwell_structure_attack_precheck(
    ctx: &ServerContext,
    sys_id: u32,
    attacker_char_id: i64,
    target_ball_id: i64,
    now_unix: u64,
) -> Result<bool, BridgeRpcError> {
    if !is_structure_id(target_ball_id)
        && ctx.db.with_snapshot(|snap| !snap.structures.contains_key(&target_ball_id))
    {
        return Ok(false);
    }
    life::sync_all_structures(ctx);
    let sys_sec = ctx
        .db
        .with_snapshot(|s| {
            s.combat_crimewatch_state
                .modified_system_securities
                .get(&sys_id)
                .copied()
        })
        .unwrap_or_else(|| ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(0.0));
    ctx.db.with_snapshot(|snap| {
        let Some(st) = snap.structures.get(&target_ball_id) else {
            return Ok(false);
        };
        if st.solar_system_id != sys_id {
            return Err(err(
                "StructureWrongSystem",
                format!("Structure {target_ball_id} is in system {}, not {sys_id}", st.solar_system_id),
            ));
        }
        if st.state == life::STATE_DESTROYED {
            return Err(err(
                "StructureAlreadyDestroyed",
                format!("Structure {target_ball_id} is already destroyed"),
            ));
        }
        if st.type_id == crate::services::sov_gameplay::TYPE_MERCENARY_DEN {
            let (reinf, _vuln_end, _) = snap.sov_runtime.mercenary_den_reinforcement.get(&target_ball_id).copied().unwrap_or((0, 0, 100));
            if reinf > 0 && now_unix < reinf {
                return Err(err("MercenaryDenReinforced", format!("Mercenary Den {target_ball_id} is reinforced until {reinf}")));
            }
            // If now_unix >= vuln_end, the 6h vulnerability window expired without den destruction;
            // weapon attacks are permitted and cycle the den back to ShieldVulnerable in apply_mercenary_den_weapon_damage.
            return Ok(true);
        }
        if st.type_id == crate::services::sov_services::TYPE_ORBITAL_SKYHOOK {
            if st.state == "ArmorReinforced" && now_unix < st.reinforced_until_unix {
                return Err(err("StructureInvulnerable", format!("Orbital Skyhook {target_ball_id} is reinforced")));
            }
            return Ok(true);
        }
        if matches!(
            st.type_id,
            crate::services::pve_fob_observatory::FOB_GURISTAS_TYPE_ID
                | crate::services::pve_fob_observatory::FOB_BLOOD_RAIDER_TYPE_ID
        ) {
            return Ok(true);
        }
        if matches!(st.type_id, 79172 | 78260) || ctx.sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 4644) {
            let camp_id = snap.insurgency_runtime.campaigns.iter().find(|(_, c)| c.systems.contains(&sys_id)).map(|(&id, _)| id).unwrap_or(0);
            if let Some(camp) = snap.insurgency_runtime.campaigns.get(&camp_id) {
                let (phase, _) = crate::services::insurgency_services::get_campaign_phase_and_timer(camp, now_unix);
                if phase != crate::services::insurgency_services::PHASE_ACTIVE {
                    return Err(err("FobInvulnerableInPhase", format!("Pirate FOB is invulnerable during {phase} phase")));
                }
                let emp_mod = snap.insurgency_runtime.empire_ambition_modifier.get(&camp.pirate_faction_id).copied().unwrap_or(0).min(5);
                let supp_goal = usize::from(5 + emp_mod);
                let s5 = camp.systems.iter().filter(|sys| camp.suppression_points.get(sys).copied().unwrap_or(0) >= 1_000).count();
                let existing_reinf = snap.insurgency_runtime.fob_armor_reinforced_until.get(&camp_id).copied();
                if existing_reinf.is_none() && s5 < supp_goal {
                    return Err(err("SuppressionGoalNotReached", format!("Pirate FOB {target_ball_id} requires {supp_goal} Stage-5 suppressed systems before attack (currently {s5})")));
                }
                if let Some(until) = existing_reinf {
                    if now_unix < until {
                        return Err(err("FobArmorReinforced", format!("Pirate FOB {target_ball_id} armor reinforced until {until}")));
                    }
                }
            }
            if st.state == "ArmorReinforced" && now_unix < st.reinforced_until_unix {
                return Err(err("FobArmorReinforced", format!("Pirate FOB {target_ball_id} armor reinforced until {}", st.reinforced_until_unix)));
            }
            return Ok(true);
        }
        if let Some((_, _, site_fac)) = snap.fw_runtime.supply_sites.get(&target_ball_id).cloned() {
            let att_fac = snap.characters.get(&attacker_char_id).and_then(|c| c.war_faction_id).ok_or_else(|| err("NotEnlistedInMilitia", "Only militia-enlisted pilots can attack FW Supply Caches/Depots"))?;
            if att_fac == site_fac {
                return Err(err("CannotAttackFriendlyStructure", "Cannot attack your own militia's Supply Cache/Depot"));
            }
            return Ok(true);
        }
        if st.type_id == crate::services::fw_gameplay::TYPE_FW_IHUB {
            let occ = snap.fw_system_occupations.get(&sys_id).ok_or_else(|| err("SystemNotWarzone", format!("System {sys_id} is not an FW warzone system")))?;
            // Invulnerability is reported before militia eligibility (same order as the I-Hub damage handler).
            let surr_vuln = snap.insurgency_runtime.surrender_ihub_vulnerable_unix.get(&sys_id).copied().is_some_and(|ts| now_unix >= ts);
            let contested_100 = snap.fw_runtime.ihub_vulnerable.get(&sys_id).copied().unwrap_or(false) || snap.system_states.get(&sys_id).is_some_and(|ss| ss.fw_contested_pct >= 100.0);
            if !contested_100 && !surr_vuln {
                return Err(err("IHubInvulnerable", format!("FW I-Hub in system {sys_id} is invulnerable until the system is 100% contested or in surrender vulnerability")));
            }
            let att_fac = snap.characters.get(&attacker_char_id).and_then(|c| c.war_faction_id).ok_or_else(|| err("NotEnlistedInOpposingMilitia", "Only opposing militia pilots can attack an FW Infrastructure Hub"))?;
            if crate::services::fw_services::fw_opposing_faction(occ.occupier_faction_id) != Some(att_fac) {
                return Err(err("NotEnlistedInOpposingMilitia", format!("Pilot faction {att_fac} is not the opposing militia for occupier {}", occ.occupier_faction_id)));
            }
            return Ok(true);
        }
        if !matches!(
            st.state.as_str(),
            life::STATE_SHIELD_VULNERABLE
                | life::STATE_ARMOR_VULNERABLE
                | life::STATE_HULL_VULNERABLE
                | life::STATE_ANCHOR_VULNERABLE
                | life::STATE_NO_CORE
                | life::STATE_ONLINING
        ) {
            return Err(err(
                "StructureReinforcedInvulnerable",
                format!(
                    "Structure {target_ball_id} is invulnerable ({}) until {}",
                    st.state, st.reinforced_until_unix
                ),
            ));
        }
        if attacker_char_id > 0 {
            if let Some(ch) = snap.characters.get(&attacker_char_id) {
                let caller_corp = ch.corporation_id;
                if st.owner_corp_id == caller_corp {
                    return Err(err(
                        "CannotAttackFriendlyStructure",
                        "Cannot attack an Upwell structure owned by your own corporation",
                    ));
                }
                if sys_sec >= 0.45
                    && !crate::services::structure_acl_defense_rules::are_corps_at_war_in_snap(
                        snap,
                        caller_corp,
                        st.owner_corp_id,
                        now_unix,
                    )
                {
                    return Err(err(
                        "IllegalHighSecStructureAttack",
                        "Cannot attack an Upwell structure in high-security space without an active war declaration (24h warmup complete)",
                    ));
                }
            }
        }
        Ok(true)
    })
}

/// Result of applying live combat damage against an Upwell structure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UpwellCombatDamageOutcome {
    pub applied_damage: f64,
    pub destroyed: bool,
    pub shield_ratio: f64,
    pub armor_ratio: f64,
    pub hull_ratio: f64,
    pub became_invulnerable: bool,
}

/// Routes live weapon, missile, fighter, drone, or superweapon damage against an Upwell structure
/// through [`life::apply_structure_damage_typed`], syncing ballpark `CombatState` and returning
/// [`UpwellCombatDamageOutcome`].
pub async fn apply_live_combat_damage_to_upwell_structure(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: u32,
    attacker_char_id: i64,
    target_ball_id: i64,
    dmg: eve_destiny::DamageVector,
    cycle_secs: f64,
    now_unix: u64,
) -> Result<Option<UpwellCombatDamageOutcome>, BridgeRpcError> {
    if !validate_upwell_structure_attack_precheck(ctx, sys_id, attacker_char_id, target_ball_id, now_unix)? {
        return Ok(None);
    }
    let (st_type, is_fw_site) = ctx.db.with_snapshot(|snap| {
        let st_type = snap.structures.get(&target_ball_id).map(|s| s.type_id);
        let is_fw_site = snap.fw_runtime.supply_sites.contains_key(&target_ball_id);
        (st_type, is_fw_site)
    });
    if st_type == Some(crate::services::sov_gameplay::TYPE_MERCENARY_DEN) {
        let _ = crate::services::sov_gameplay::apply_mercenary_den_weapon_damage(ctx, target_ball_id, dmg.total()).await?;
        let (dest, s_r, a_r, h_r) = ctx.db.with_snapshot(|snap| {
            if let Some(st) = snap.structures.get(&target_ball_id) {
                let dest = st.state == "Destroyed";
                let s_r = (st.shield_hp / 5_000.0).clamp(0.0, 1.0);
                let a_r = 1.0;
                let h_r = (st.hull_hp / 5_000.0).clamp(0.0, 1.0);
                (dest, s_r, a_r, h_r)
            } else {
                (true, 0.0, 0.0, 0.0)
            }
        });
        return Ok(Some(UpwellCombatDamageOutcome {
            applied_damage: dmg.total(),
            destroyed: dest,
            shield_ratio: s_r,
            armor_ratio: a_r,
            hull_ratio: h_r,
            became_invulnerable: dest,
        }));
    }
    if st_type == Some(crate::services::sov_services::TYPE_ORBITAL_SKYHOOK) {
        let rep = crate::services::sov_gameplay::sov_gameplay_skyhook::apply_skyhook_weapon_damage_with_attacker(
            ctx,
            target_ball_id,
            dmg.em,
            dmg.thermal,
            dmg.kinetic,
            dmg.explosive,
            attacker_char_id,
        )?;
        let applied = rep
            .dict_get("appliedDamage")
            .and_then(eve_proto::PyRep::as_f64)
            .unwrap_or(0.0);
        let (dest, s_r, a_r, h_r, inv, s_hp, a_hp, h_hp) = ctx.db.with_snapshot(|snap| {
            if let Some(st) = snap.structures.get(&target_ball_id) {
                let dest = st.state.eq_ignore_ascii_case("destroyed");
                let inv = dest || st.state == "ArmorReinforced";
                let s_r = (st.shield_hp
                    / crate::services::sov_gameplay::sov_gameplay_skyhook::SKYHOOK_BASE_SHIELD_HP)
                    .clamp(0.0, 1.0);
                let a_r = (st.armor_hp
                    / crate::services::sov_gameplay::sov_gameplay_skyhook::SKYHOOK_BASE_ARMOR_HP)
                    .clamp(0.0, 1.0);
                let h_r = (st.hull_hp
                    / crate::services::sov_gameplay::sov_gameplay_skyhook::SKYHOOK_BASE_HULL_HP)
                    .clamp(0.0, 1.0);
                (dest, s_r, a_r, h_r, inv, st.shield_hp, st.armor_hp, st.hull_hp)
            } else {
                (true, 0.0, 0.0, 0.0, true, 0.0, 0.0, 0.0)
            }
        });
        if !dest {
            if let Err(err) = sys_handle
                .set_combat_state_hp_bounds(
                    target_ball_id,
                    s_hp,
                    crate::services::sov_gameplay::sov_gameplay_skyhook::SKYHOOK_BASE_SHIELD_HP,
                    a_hp,
                    crate::services::sov_gameplay::sov_gameplay_skyhook::SKYHOOK_BASE_ARMOR_HP,
                    h_hp,
                    crate::services::sov_gameplay::sov_gameplay_skyhook::SKYHOOK_BASE_HULL_HP,
                )
                .await
            {
                tracing::warn!(
                    solar_system_id = sys_id,
                    ball_id = target_ball_id,
                    error = %err,
                    "apply_live_combat_damage_to_upwell_structure: skyhook combat_state sync failed"
                );
            }
        }
        return Ok(Some(UpwellCombatDamageOutcome {
            applied_damage: applied,
            destroyed: dest,
            shield_ratio: s_r,
            armor_ratio: a_r,
            hull_ratio: h_r,
            became_invulnerable: inv,
        }));
    }
    if matches!(
        st_type,
        Some(
            crate::services::pve_fob_observatory::FOB_GURISTAS_TYPE_ID
                | crate::services::pve_fob_observatory::FOB_BLOOD_RAIDER_TYPE_ID
        )
    ) {
        let out = crate::services::pve_fob_observatory::apply_live_combat_damage_to_pirate_fob(
            ctx,
            sys_id,
            &sys_handle,
            attacker_char_id,
            target_ball_id,
            dmg.total(),
        )
        .await;
        return Ok(Some(UpwellCombatDamageOutcome {
            applied_damage: out.applied_damage,
            destroyed: out.destroyed,
            shield_ratio: out.shield_ratio,
            armor_ratio: out.armor_ratio,
            hull_ratio: out.hull_ratio,
            became_invulnerable: out.invulnerable,
        }));
    }
    if is_fw_site
        || matches!(
            st_type,
            Some(
                crate::services::insurgency_services::PIRATE_STRONGHOLD_ANGEL_TYPE
                    | crate::services::insurgency_services::PIRATE_STRONGHOLD_GURISTAS_TYPE
                    | crate::services::fw_gameplay::TYPE_FW_IHUB
            )
        )
    {
        let _ = crate::services::fw_gameplay::apply_fw_or_insurgency_structure_damage(ctx, attacker_char_id, target_ball_id, dmg.total()).await?;
        let (dest, s_r, a_r, h_r, inv) = ctx.db.with_snapshot(|snap| {
            if let Some(st) = snap.structures.get(&target_ball_id) {
                let dest = st.state == "Destroyed";
                let inv = dest || st.state == "ArmorReinforced";
                let s_r = (st.shield_hp / 1_000_000.0).clamp(0.0, 1.0);
                let a_r = (st.armor_hp / 1_000_000.0).clamp(0.0, 1.0);
                let h_r = (st.hull_hp / 1_000_000.0).clamp(0.0, 1.0);
                (dest, s_r, a_r, h_r, inv)
            } else {
                (true, 0.0, 0.0, 0.0, true)
            }
        });
        return Ok(Some(UpwellCombatDamageOutcome {
            applied_damage: dmg.total(),
            destroyed: dest,
            shield_ratio: s_r,
            armor_ratio: a_r,
            hull_ratio: h_r,
            became_invulnerable: inv,
        }));
    }
    let (out, sr, ar, hr) = ctx.db.try_with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        let out = life::apply_structure_damage_typed(
            ctx,
            snap,
            &mut ext,
            target_ball_id,
            dmg.em,
            dmg.thermal,
            dmg.kinetic,
            dmg.explosive,
            cycle_secs,
            attacker_char_id,
            now_unix,
        )?;
        let st_opt = snap.structures.get(&target_ball_id).cloned();
        let (max_s, max_a, max_h) = if let Some(st) = &st_opt {
            if let Some(p) = life::structure_profile(ctx, st.type_id) {
                let pwr = life::power_state(ctx, snap, &ext, st, now_unix);
                (
                    life::effective_max_shield(ctx, snap, &p, target_ball_id, pwr).max(1.0),
                    p.armor_hp.max(1.0),
                    p.hull_hp.max(1.0),
                )
            } else {
                (1.0, 1.0, 1.0)
            }
        } else {
            (1.0, 1.0, 1.0)
        };
        save_ext_state(snap, &ext);
        if attacker_char_id > 0 && dmg.total() > 0.0 {
            let mut ds = crate::services::structure_acl_defense_rules::load_defense_settings(snap, target_ball_id);
            ds.record_attacker(attacker_char_id, now_unix);
            crate::services::structure_acl_defense_rules::save_defense_settings(snap, &ds);
        }
        Ok((
            out.clone(),
            (out.shield_hp / max_s).clamp(0.0, 1.0),
            (out.armor_hp / max_a).clamp(0.0, 1.0),
            (out.hull_hp / max_h).clamp(0.0, 1.0),
        ))
    })?;
    if let Some(ref destr) = out.destruction {
        crate::services::fleet_social::fleet_social_scanning::dispatch_signal_tracker_notifications(ctx, destr.pending_signal_tracker_notifs.clone());
        life::flush_disposal_quasar_notices(ctx, destr, now_unix);
    }
    let destroyed = out.state == life::STATE_DESTROYED;
    let became_invuln = destroyed
        || matches!(
            out.state.as_str(),
            life::STATE_ANCHORING | life::STATE_ARMOR_REINFORCED | life::STATE_HULL_REINFORCED
        );
    let st_type_id = ctx.db.with_snapshot(|snap| snap.structures.get(&target_ball_id).map(|s| s.type_id)).unwrap_or(0);
    if st_type_id == crate::services::sov_services::TYPE_TENEBREX_CYNO_JAMMER
        && matches!(
            out.state.as_str(),
            life::STATE_ARMOR_VULNERABLE | life::STATE_ARMOR_REINFORCED | life::STATE_HULL_REINFORCED | life::STATE_DESTROYED
        )
    {
        ctx.emit_typed(
            crate::router::NotificationTarget::SolarSystem(sys_id),
            OnCynoJammerChanged {
                solar_system_id: sys_id as i64,
                status: 0,
            },
        );
    }
    if !destroyed {
        if let Err(err) = sys_handle
            .set_combat_state_hp_bounds(
                target_ball_id,
                out.shield_hp,
                (out.shield_hp / sr.max(1e-6)).max(out.shield_hp).max(1.0),
                out.armor_hp,
                (out.armor_hp / ar.max(1e-6)).max(out.armor_hp).max(1.0),
                out.hull_hp,
                (out.hull_hp / hr.max(1e-6)).max(out.hull_hp).max(1.0),
            )
            .await
        {
            tracing::warn!(
                solar_system_id = sys_id,
                ball_id = target_ball_id,
                error = %err,
                "apply_live_combat_damage_to_upwell_structure: structure combat_state sync failed"
            );
        }
        crate::services::structure_weapons_ops::trigger_structure_auto_defense_on_grid(ctx, sys_handle, sys_id, target_ball_id, Some(attacker_char_id), now_unix).await;
    }
    Ok(Some(UpwellCombatDamageOutcome {
        applied_damage: out.applied_damage,
        destroyed,
        shield_ratio: sr,
        armor_ratio: ar,
        hull_ratio: hr,
        became_invulnerable: became_invuln,
    }))
}

/// Applies live combat damage to `target_ball_id`, routing Upwell structures through
/// [`apply_live_combat_damage_to_upwell_structure`] and other balls through `apply_damage_with_attacker`.
pub async fn apply_damage_structure_or_ball(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: u32,
    attacker_char_id: i64,
    target_ball_id: i64,
    dmg: eve_destiny::DamageVector,
    cycle_secs: f64,
    now_unix: u64,
) -> Result<Option<(f64, bool, bool)>, BridgeRpcError> {
    if let Some(outcome) = apply_live_combat_damage_to_upwell_structure(
        ctx,
        sys_handle,
        sys_id,
        attacker_char_id,
        target_ball_id,
        dmg,
        cycle_secs,
        now_unix,
    )
    .await?
    {
        return Ok(Some((outcome.applied_damage, outcome.destroyed, outcome.became_invulnerable)));
    }
    if crate::services::insurgency_services::is_insurgency_stronghold_invulnerable(ctx, sys_id, target_ball_id) {
        return Ok(Some((0.0, false, false)));
    }
    let att_opt = (attacker_char_id > 0).then_some(attacker_char_id);
    ctx.systems.ensure_live_fighters_hydrated_if_unlocked_async(sys_id, sys_handle).await;
    let was_fighter = sys_handle
        .view()
        .fighters
        .active_fighters
        .contains_key(&target_ball_id);
    let mut hit = sys_handle
        .apply_damage_with_attacker(target_ball_id, dmg, att_opt)
        .await
        .ok()
        .flatten()
        .map(|(a, d, _)| (a, d, d));
    if was_fighter && dmg.total() > 0.0 {
        let (_, _, wiped) =
            crate::services::combat_crimewatch::apply_damage_to_fighter_squadron(ctx, sys_id, target_ball_id, dmg).await;
        if let Some((a, d, d2)) = hit.as_mut() {
            *d = *d || wiped;
            *d2 = *d2 || wiped;
            let _ = a;
        } else if wiped {
            hit = Some((dmg.total(), true, true));
        }
    }
    if let Some((applied, _, _)) = hit {
        record_ship_damage_progression(ctx, sys_id, attacker_char_id, target_ball_id, applied);
    }
    Ok(hit)
}

/// Records server-observed ship damage toward corporation `DamageShips` projects and,
/// when `target_ball_id` is another capsuleer's ship (`category_id == 6` piloted or owned
/// by a real character in `s.characters` other than `attacker_char_id`), daily goal category `7`.
pub(crate) fn record_ship_damage_progression(
    ctx: &ServerContext,
    sys_id: u32,
    attacker_char_id: i64,
    target_ball_id: i64,
    applied_dmg: f64,
) {
    let dmg_units = applied_dmg.round() as u64;
    if applied_dmg < 1.0 || dmg_units == 0 || attacker_char_id <= 0 {
        return;
    }
    let (is_ship, is_other_capsuleer_ship) = ctx.db.with_snapshot(|s| {
        if !s.characters.contains_key(&attacker_char_id) {
            return (false, false);
        }
        s.items.get(&target_ball_id).map_or((false, false), |i| {
            let ship_type = ctx.sde.types.get(&i.type_id).is_some_and(|t| t.category_id == 6);
            let victim_char_opt = s
                .characters
                .values()
                .find(|c| c.active_ship_id == target_ball_id)
                .map(|c| c.character_id)
                .or_else(|| s.characters.contains_key(&i.owner_id).then_some(i.owner_id));
            let other_capsuleer =
                ship_type && victim_char_opt.is_some_and(|vcid| vcid != attacker_char_id);
            (ship_type, other_capsuleer)
        })
    });
    if is_ship {
        crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
            ctx,
            attacker_char_id,
            &["DamageShips"],
            dmg_units,
            Some(sys_id as i64),
        );
    }
    if is_other_capsuleer_ship {
        ctx.quasar_gateway.progression.daily_goals.on_gameplay_event(
            attacker_char_id as u32,
            7,
            dmg_units,
            &ctx.quasar_gateway,
        );
    }
}


const CAN_FIT_SHIP_GROUP_ATTRS: [u16; 20] = [
    1298, 1299, 1300, 1301, 1872, 1879, 1880, 1881, 2065, 2396,
    2476, 2477, 2478, 2479, 2480, 2481, 2482, 2483, 2484, 2485,
];
const CAN_FIT_SHIP_TYPE_ATTRS: [u16; 11] = [
    1302, 1303, 1304, 1305, 1944, 2103, 2463, 2486, 2487, 2488, 2758,
];

/// Ensures an anchored Upwell structure has an `ewar_immune: true` ball in its solar system (`feat:structures.ewar-immunity`).
pub async fn ensure_structure_ball_in_space(ctx: &ServerContext, sys_id: u32, structure_id: i64) {
    let Some(sys) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    if sys.get_ball_snapshot(structure_id).await.ok().flatten().is_some() {
        return;
    }
    let Some(st) = ctx.db.with_snapshot(|snap| snap.structures.get(&structure_id).cloned()) else {
        return;
    };
    if st.solar_system_id != sys_id || st.state == life::STATE_DESTROYED {
        return;
    }
    let st_type = ctx.sde.types.get(&st.type_id);
    let radius = st_type.map(|t| t.radius).unwrap_or(10_000.0).max(1_000.0);
    let mass = st_type.map(|t| t.mass).unwrap_or(1e11).max(1e9);
    let ball = eve_destiny::Ball {
        id: st.structure_id,
        type_id: st.type_id,
        position: DVec3::from_array(st.position),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 0.0,
        mass,
        radius,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Rigid,
    };
    let mut cs = eve_destiny::CombatState::new();
    cs.shield_hp = st.shield_hp.max(1.0);
    cs.max_shield_hp = st.shield_hp.max(1.0);
    cs.armor_hp = st.armor_hp.max(1.0);
    cs.max_armor_hp = st.armor_hp.max(1.0);
    cs.structure_hp = st.hull_hp.max(1.0);
    cs.max_structure_hp = st.hull_hp.max(1.0);
    let meta = eve_destiny::SlimItemMeta {
        owner_id: st.owner_corp_id,
        char_id: None,
        corp_id: st.owner_corp_id,
        alliance_id: -1,
        group_id: st_type.map(|t| t.group_id).unwrap_or(1657),
        category_id: life::CATEGORY_STRUCTURE,
        security_status: 0.0,
        is_cloaked: false,
        name: (!st.name.is_empty())
            .then(|| st.name.clone())
            .or_else(|| st_type.map(|t| t.name.clone()).filter(|n| !n.is_empty())),
        ..Default::default()
    };
    let _ = sys.spawn_ball_with_meta(ball, cs, meta).await;
}

fn check_module_fits_structure(mod_type: &eve_sde::InvType, st_type_id: u32, st_group_id: u32, profile: &life::StructureProfile, flag_u16: u16) -> Result<(), BridgeRpcError> {
    let allowed_types: Vec<u32> = CAN_FIT_SHIP_TYPE_ATTRS
        .iter()
        .filter_map(|a| mod_type.default_attributes.get(a).copied())
        .filter(|v| *v > 0.0)
        .map(|v| v as u32)
        .collect();
    let allowed_groups: Vec<u32> = CAN_FIT_SHIP_GROUP_ATTRS
        .iter()
        .filter_map(|a| mod_type.default_attributes.get(a).copied())
        .filter(|v| *v > 0.0)
        .map(|v| v as u32)
        .collect();
    if (!allowed_types.is_empty() || !allowed_groups.is_empty())
        && !allowed_types.contains(&st_type_id)
        && !allowed_groups.contains(&st_group_id)
    {
        return Err(err("ModuleCannotFitStructureType", format!("Module type {} cannot be fitted to structure type {st_type_id} (group {st_group_id})", mod_type.type_id)));
    }
    let ok_slot = match classify_slot_flag(flag_u16) {
        SlotKind::Low => u32::from(flag_u16 - (InventoryFlag::LoSlot0 as u16)) < profile.low_slots,
        SlotKind::Med => u32::from(flag_u16 - (InventoryFlag::MedSlot0 as u16)) < profile.mid_slots,
        SlotKind::High => u32::from(flag_u16 - (InventoryFlag::HiSlot0 as u16)) < profile.high_slots,
        SlotKind::Rig => {
            if let Some(&rig_size) = mod_type.default_attributes.get(&life::ATTR_RIG_SIZE) {
                let want = match profile.hull_class {
                    life::HullClass::Medium => 2,
                    life::HullClass::Large => 3,
                    life::HullClass::XLarge => 4,
                    life::HullClass::Flex => 0,
                };
                if rig_size as i64 != want {
                    return Err(err("RigSizeMismatch", format!("Rig type {} has rigSize {} but structure requires {want}", mod_type.type_id, rig_size as i64)));
                }
            }
            u32::from(flag_u16 - (InventoryFlag::RigSlot0 as u16)) < profile.rig_slots
        }
        SlotKind::Service => {
            u32::from(flag_u16 - (InventoryFlag::ServiceSlot0 as u16)) < profile.service_slots
        }
        _ => false,
    };
    if !ok_slot {
        return Err(err("InvalidStructureFittingSlot", format!("Structure type {st_type_id} does not have slot flag {flag_u16}")));
    }
    Ok(())
}

fn consume_service_online_fuel_or_err(
    ctx: &ServerContext,
    snap: &mut eve_db::WorldStateSnapshot,
    structure_id: i64,
    online_fuel: u32,
) -> Result<(), BridgeRpcError> {
    use crate::services::structure_acl_defense_rules as rules;
    if rules::consume_structure_fuel_blocks(ctx, snap, structure_id, online_fuel) {
        return Ok(());
    }
    let cur = rules::available_structure_fuel_blocks(ctx, snap, structure_id);
    Err(err(
        "InsufficientStructureFuelToOnline",
        format!("Onlining service module requires {online_fuel} fuel blocks (bay has {cur})"),
    ))
}

/// Handles fitting or unfitting a module/rig on an Upwell structure (`feat:structures.structure-fitting`,
/// `feat:structures.fitting-state-locks`, `feat:structures.service-modules`).
pub fn handle_structure_fit_move(ctx: &ServerContext, session: &mut SessionState, item_id: i64, new_loc: i64, flag: InventoryFlag, explicit_online: Option<bool>) -> Result<PyRep, BridgeRpcError> {
    let online = explicit_online.unwrap_or(true);
    let (_, char_id) = ServerContext::require_character(session)?;
    life::sync_all_structures(ctx);
    let now = ctx.now_unix();
    let flag_u16 = flag as u16;
    let is_target_fit_slot = crate::domain::fitting::is_structure_fitting_slot_flag(flag);
    let res = ctx.db.tx("structure_fit_move", |tx| -> Result<_, BridgeRpcError> {
        let snap = &mut *tx.snap;
        let src = snap.items.get(&item_id).cloned().ok_or_else(|| err("ItemNotFound", format!("Item {item_id} not found")))?;
        let structure_id = if snap.structures.contains_key(&new_loc) && is_target_fit_slot {
            new_loc
        } else if snap.structures.contains_key(&src.location_id)
            && crate::domain::fitting::is_structure_fitting_slot_flag(src.flag)
        {
            src.location_id
        } else {
            return Err(err("StructureNotFound", "Target or source is not a structure fitting slot"));
        };
        let st_pre = snap.structures.get(&structure_id).ok_or_else(|| err("StructureNotFound", format!("Structure {structure_id} not found")))?;
        let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        if st_pre.owner_corp_id != caller_corp {
            return Err(err("StructureOwnershipViolation", format!("Character {char_id} does not belong to owning corp {} of structure {structure_id}", st_pre.owner_corp_id)));
        }
        if !has_structure_manager_role(snap, session, char_id, caller_corp) {
            return Err(err("InsufficientCorpRoles", "Fitting or unfitting structure modules requires Director or Station Manager role"));
        }
        let mut ext = load_ext_state(snap);
        let (docked_here, controlling_here) =
            structure_lifecycle_cargo_fuel::is_pilot_docked_or_controlling_structure(snap, &ext, session, char_id, structure_id);
        if !docked_here && !controlling_here {
            return Err(err("NotAtStructure", format!("Character {char_id} must be docked in or actively controlling structure {structure_id} to modify its fitting")));
        }
        let allowed_ship_loc = if docked_here {
            session.ship_id.filter(|&sid| sid != structure_id)
        } else {
            ext.previous_ship_by_structure
                .get(&structure_id)
                .copied()
                .filter(|&sid| snap.items.get(&sid).is_some_and(|sh| sh.location_id == i64::from(st_pre.solar_system_id)))
        };
        let mut released = Vec::new();
        let (st, profile) = life::validate_structure_refit(ctx, snap, &ext, structure_id, now)?;
        if !is_target_fit_slot {
            // Unfitting from structure
            if new_loc != structure_id && allowed_ship_loc != Some(new_loc) {
                return Err(err("InvalidItemLocation", format!("Cannot unfit module into location {new_loc}")));
            }
            if classify_slot_flag(src.flag as u16) == SlotKind::Rig {
                snap.remove_system_cleanup_item(item_id);
                // Rigs are destroyed on removal; explicit in-tx `loc=10, flag=147` (`#931` G4).
                ServerContext::push_tx_fitted_item_trashed(
                    tx.effects,
                    &ctx.sde,
                    char_id,
                    item_id,
                    i64::from(src.type_id),
                    1,
                    structure_id,
                    src.flag as i64,
                );
                return Ok((structure_id, item_id, src.type_id, src.flag as i64, true, false, false, released));
            }
            let was_service = src.flag.is_service_slot();
            let unfit_actor = if src.owner_id == char_id { Some(char_id) } else { None };
            let mut unfit_spec = eve_db::TransferItemSpec::move_whole(
                unfit_actor,
                None,
                None,
                new_loc,
                flag,
            );
            unfit_spec.reject_fitted = false;
            snap.transfer_inventory_item(item_id, unfit_spec)
                .map_err(|e| err("InventoryError", e.to_string()))?;
            snap.module_online_states.remove(&item_id);
            if was_service {
                if let Some(lf) = ext.lifecycle.get_mut(&structure_id) {
                    lf.online_modules.retain(|&id| id != item_id);
                }
                life::sync_structure_with_released(ctx, snap, &mut ext, structure_id, now, &mut released);
                if let Some(st_after) = snap.structures.get(&structure_id).cloned() {
                    let power_after = life::power_state(ctx, snap, &ext, &st_after, now);
                    let max_after = life::effective_max_shield(ctx, snap, &profile, structure_id, power_after);
                    if let Some(s) = snap.structures.get_mut(&structure_id) {
                        s.shield_hp = s.shield_hp.min(max_after);
                    }
                }
                save_ext_state(snap, &ext);
                sync_industry_job_pause_states_on_service_change(snap, now);
            }
            return Ok((structure_id, item_id, src.type_id, src.flag as i64, false, false, was_service, released));
        }
        if classify_slot_flag(src.flag as u16) == SlotKind::Rig && src.location_id == structure_id && flag != src.flag {
            return Err(err("CannotMoveFittedRig", "Fitted structure rigs cannot be moved between slots without being destroyed"));
        }
        // Fitting into structure slot
        if src.owner_id != char_id && src.owner_id != st.owner_corp_id {
            return Err(err("ItemOwnershipViolation", format!("Character {char_id} does not own module {item_id}")));
        }
        if src.owner_id == st.owner_corp_id
            && !crate::services::mining_advanced::mining_compression::caller_can_take_corp_hangar_item(
                snap,
                char_id,
                caller_corp,
                src.flag,
            )
        {
            return Err(err("CrpAccessDenied", "Caller lacks corporate hangar division take permission for this module"));
        }
        if src.location_id != structure_id && allowed_ship_loc != Some(src.location_id) {
            return Err(err("InvalidItemLocation", format!("Module {item_id} must be in structure {structure_id} or docked/adjacent ship cargo")));
        }
        if src.quantity < 1 || src.flag == InventoryFlag::Locked || snap.is_item_locked_in_contract_or_job(item_id) {
            return Err(err("ItemLocked", format!("Module {item_id} is locked and cannot be fitted")));
        }
        let mod_type = ctx.sde.types.get(&src.type_id).ok_or_else(|| err("UnknownType", format!("Type {} not in SDE", src.type_id)))?;
        if mod_type.category_id == 8 && eve_dogma::is_toggleable_module_slot_flag(flag_u16) {
            let has_weapon = snap.items.values().any(|i| {
                i.item_id != item_id
                    && i.location_id == structure_id
                    && i.flag == flag
                    && ctx.sde.types.get(&i.type_id).is_some_and(|wt| wt.category_id != 8)
            });
            if !has_weapon {
                return Err(err("NoWeaponFitted", format!("Structure {structure_id} slot {flag_u16} has no weapon for charge")));
            }
            if snap.items.values().any(|i| {
                i.item_id != item_id
                    && i.location_id == structure_id
                    && i.flag == flag
                    && ctx.sde.types.get(&i.type_id).is_some_and(|ct| ct.category_id == 8)
            }) {
                return Err(err("SlotAlreadyOccupied", format!("Structure {structure_id} slot {flag_u16} already has charges loaded")));
            }
            let fit_actor = if src.owner_id == char_id { Some(char_id) } else { None };
            let mut charge_spec = eve_db::TransferItemSpec::move_whole(
                fit_actor,
                None,
                Some(st.owner_corp_id),
                structure_id,
                flag,
            );
            charge_spec.reject_fitted = false;
            snap.transfer_inventory_item(item_id, charge_spec)
                .map_err(|e| err("InventoryError", e.to_string()))?;
            return Ok((structure_id, item_id, src.type_id, src.flag as i64, false, true, false, released));
        }
        check_module_fits_structure(mod_type, st.type_id, profile.group_id, &profile, flag_u16)?;
        if snap.items.values().any(|i| i.item_id != item_id && i.location_id == structure_id && i.flag == flag) {
            return Err(err("SlotAlreadyOccupied", format!("Structure {structure_id} slot {flag_u16} is already occupied")));
        }
        let is_service = flag.is_service_slot();
        use crate::services::structure_acl_defense_rules as rules;
        if is_service {
            rules::sync_seeded_structure_fuel_bay(ctx, snap, structure_id);
        }
        let avail_fuel = rules::available_structure_fuel_blocks(ctx, snap, structure_id);
        let online_fuel = rules::service_module_online_fuel_cost(ctx, st.type_id, src.type_id);
        if is_service && explicit_online == Some(true) {
            if profile.core_type_id.is_some() && !st.quantum_core_installed {
                return Err(BridgeRpcError::quantum_core_required_service(
                    structure_id,
                    &st.name,
                    "service modules",
                    format!("Structure {structure_id} requires an installed Quantum Core to online service modules"),
                ));
            }
            if avail_fuel < online_fuel {
                return Err(err("InsufficientStructureFuelToOnline", format!("Onlining service module requires {online_fuel} fuel blocks (bay has {avail_fuel})")));
            }
        }
        let mut will_online = if online && is_service {
            (profile.core_type_id.is_none() || st.quantum_core_installed) && avail_fuel >= online_fuel
        } else {
            online && classify_slot_flag(flag_u16) != SlotKind::Rig
        };
        let fit_actor = if src.owner_id == char_id { Some(char_id) } else { None };
        let fitted_id = if src.quantity > 1 {
            snap.consume_exact_item_quantity(
                item_id,
                1,
                eve_db::ConsumeExactOptions::for_owner_exact(
                    fit_actor,
                    src.owner_id,
                    eve_db::ItemClassPolicy::StackableCommodity,
                ),
            )
            .map_err(|e| err("InventoryError", e.to_string()))?;
            snap.next_entity_id += 1;
            let new_id = snap.next_entity_id;
            snap.items.insert(
                new_id,
                eve_db::InventoryItemRecord {
                    item_id: new_id,
                    type_id: src.type_id,
                    owner_id: src.owner_id,
                    location_id: structure_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            new_id
        } else {
            let mut fit_spec = eve_db::TransferItemSpec::move_whole(
                fit_actor,
                Some(src.owner_id),
                None,
                structure_id,
                flag,
            );
            fit_spec.reject_fitted = false;
            snap.transfer_inventory_item(item_id, fit_spec)
                .map_err(|e| err("InventoryError", e.to_string()))?;
            if let Some(it) = snap.items.get_mut(&item_id) {
                it.singleton = true;
            }
            item_id
        };
        snap.module_online_states.insert(fitted_id, will_online);
        if is_service {
            if will_online {
                let consumed = if explicit_online == Some(true) {
                    consume_service_online_fuel_or_err(ctx, snap, structure_id, online_fuel)?;
                    true
                } else {
                    rules::consume_structure_fuel_blocks(ctx, snap, structure_id, online_fuel)
                };
                if consumed {
                    let lf = ext.lifecycle.entry(structure_id).or_default();
                    lf.last_fuel_tick_unix.get_or_insert(now);
                    if !lf.online_modules.contains(&fitted_id) {
                        lf.online_modules.push(fitted_id);
                    }
                } else {
                    will_online = false;
                    snap.module_online_states.insert(fitted_id, false);
                }
            }
            let max_before = life::effective_max_shield(ctx, snap, &profile, structure_id, life::PowerState::LowPower);
            life::sync_structure_with_released(ctx, snap, &mut ext, structure_id, now, &mut released);
            let st_after = snap.structures.get(&structure_id).cloned().unwrap_or(st.clone());
            let power_now = life::power_state(ctx, snap, &ext, &st_after, now);
            let max_after = life::effective_max_shield(ctx, snap, &profile, structure_id, power_now);
            if let Some(s) = snap.structures.get_mut(&structure_id) {
                if will_online && st.shield_hp + 1e-3 >= max_before {
                    s.shield_hp = max_after;
                } else {
                    s.shield_hp = s.shield_hp.min(max_after);
                }
            }
            save_ext_state(snap, &ext);
            sync_industry_job_pause_states_on_service_change(snap, now);
        }
        Ok((structure_id, fitted_id, src.type_id, src.flag as i64, false, will_online, is_service, released))
    })?;
    let (structure_id, fitted_id, type_id, _old_flag, destroyed, is_online, service_changed, released) = res;
    crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    if service_changed {
        ctx.emit_typed(
            crate::router::NotificationTarget::Station(structure_id),
            OnStructureServiceChanged { structure_id },
        );
    }
    if destroyed {
        // `OnItemChange` (`loc=10, flag=147`) was declared in-tx via `Effects` (`#931` G4).
        return Ok(PyRep::keyval([("itemID", PyRep::Integer(fitted_id)), ("destroyed", PyRep::Bool(true))]));
    }
    Ok(PyRep::keyval([
        ("itemID", PyRep::Integer(fitted_id)),
        ("typeID", PyRep::Integer(i64::from(type_id))),
        ("locationID", PyRep::Integer(new_loc)),
        ("flagID", PyRep::Integer(flag as i64)),
        ("online", PyRep::Bool(is_online)),
    ]))
}

/// Onlines or offlines a module fitted to an Upwell structure (`feat:structures.service-modules`).
pub fn handle_structure_module_online(ctx: &ServerContext, session: &mut SessionState, structure_id: i64, module_id: i64, set_online: bool) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    life::sync_all_structures(ctx);
    let now = ctx.now_unix();
    let (_type_id, is_service, released) = ctx.db.try_with_mut_snapshot(|snap| {
        if set_online {
            if let Some(st0) = snap.structures.get(&structure_id) {
                let is_svc0 = snap.items.get(&module_id).is_some_and(|i| i.location_id == structure_id && i.flag.is_service_slot());
                if is_svc0 && !st0.quantum_core_installed && life::structure_profile(ctx, st0.type_id).is_some_and(|p| p.core_type_id.is_some()) {
                    return Err(BridgeRpcError::quantum_core_required_service(
                        structure_id,
                        &st0.name,
                        "service modules",
                        format!("Structure {structure_id} requires an installed Quantum Core to online service modules"),
                    ));
                }
            }
        }
        let mut ext = load_ext_state(snap);
        let mut released = Vec::new();
        let (st, profile) = life::validate_structure_refit(ctx, snap, &ext, structure_id, now)?;
        let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        if st.owner_corp_id != caller_corp {
            return Err(err("StructureOwnershipViolation", format!("Character {char_id} does not belong to owning corp {} of structure {structure_id}", st.owner_corp_id)));
        }
        if !has_structure_manager_role(snap, session, char_id, caller_corp) {
            return Err(err("InsufficientCorpRoles", "Onlining or offlining structure modules requires Director or Station Manager role"));
        }
        let (docked_here, controlling_here) =
            structure_lifecycle_cargo_fuel::is_pilot_docked_or_controlling_structure(snap, &ext, session, char_id, structure_id);
        if !docked_here && !controlling_here {
            return Err(err("NotAtStructure", format!("Character {char_id} must be docked in or actively controlling structure {structure_id} to online/offline modules")));
        }
        let item = snap.items.get(&module_id).cloned().filter(|i| i.location_id == structure_id).ok_or_else(|| {
            BridgeRpcError::module_not_found(
                module_id,
                Some(structure_id),
                None,
                false,
                format!("Module {module_id} not fitted to structure {structure_id}"),
            )
        })?;
        let is_service = item.flag.is_service_slot();
        use crate::services::structure_acl_defense_rules as rules;
        let was_online = snap.module_online_states.get(&module_id).copied().unwrap_or(false)
            && ext.lifecycle.get(&structure_id).is_some_and(|l| l.online_modules.contains(&module_id));
        if set_online && is_service {
            if profile.core_type_id.is_some() && !st.quantum_core_installed {
                return Err(BridgeRpcError::quantum_core_required_service(
                    structure_id,
                    &st.name,
                    "service modules",
                    format!("Structure {structure_id} requires an installed Quantum Core to online service modules"),
                ));
            }
            if !was_online {
                rules::sync_seeded_structure_fuel_bay(ctx, snap, structure_id);
                let online_fuel = rules::service_module_online_fuel_cost(ctx, st.type_id, item.type_id);
                consume_service_online_fuel_or_err(ctx, snap, structure_id, online_fuel)?;
                let lf = ext.lifecycle.entry(structure_id).or_default();
                lf.last_fuel_tick_unix.get_or_insert(now);
                lf.online_modules.push(module_id);
            }
        } else if !set_online && is_service {
            if let Some(lf) = ext.lifecycle.get_mut(&structure_id) {
                lf.online_modules.retain(|&id| id != module_id);
            }
        }
        let max_before = life::effective_max_shield(ctx, snap, &profile, structure_id, life::power_state(ctx, snap, &ext, &st, now));
        snap.module_online_states.insert(module_id, set_online);
        life::sync_structure_with_released(ctx, snap, &mut ext, structure_id, now, &mut released);
        let st_after = snap.structures.get(&structure_id).cloned().unwrap_or(st.clone());
        let power_after = life::power_state(ctx, snap, &ext, &st_after, now);
        let max_after = life::effective_max_shield(ctx, snap, &profile, structure_id, power_after);
        if let Some(s) = snap.structures.get_mut(&structure_id) {
            if set_online && st.shield_hp + 1e-3 >= max_before {
                s.shield_hp = max_after;
            } else {
                s.shield_hp = s.shield_hp.min(max_after);
            }
        }
        save_ext_state(snap, &ext);
        if is_service {
            sync_industry_job_pause_states_on_service_change(snap, now);
        }
        Ok((item.type_id, is_service, released))
    })?;
    crate::services::structure_control_ops::notify_released_structure_controllers(ctx, &released);
    if is_service {
        ctx.emit_typed(
            crate::router::NotificationTarget::Station(structure_id),
            OnStructureServiceChanged { structure_id },
        );
    }
    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("structureID", PyRep::Integer(structure_id)),
        ("online", PyRep::Bool(set_online)),
    ]))
}

#[path = "structure_lifecycle_cargo_fuel.rs"]
mod structure_lifecycle_cargo_fuel;
pub use structure_lifecycle_cargo_fuel::*;

pub(crate) use super::structure_ansiblex_navigation::*;
pub(crate) use crate::services::station_structure_handlers::{handle_get_structure_info, handle_get_structures};
#[cfg(test)] #[path = "structure_lifecycle_rpc_tests.rs"]
mod structure_lifecycle_rpc_tests;
#[cfg(test)] #[path = "structure_lifecycle_rpc_edges2_tests.rs"]
mod structure_lifecycle_rpc_edges2_tests;
