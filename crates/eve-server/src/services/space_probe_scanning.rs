//! `space_probe_scanning` — Core & Combat scanner probe launch, range/deviation math,
//! target class filtering, signature reveal thresholds, difficulty levels, and flight-time expiry.

#![forbid(unsafe_code)]

use crate::router::{BoundObjectEntry, ServerContext};
use crate::services::space_destiny::{
    compute_wormhole_stages_with_sde, derive_wormhole_buckets, ensure_system_signatures_and_anomalies,
    pochven_wormhole_ball_position, wormhole_item_id_for_signature, AU_IN_METERS,
};
use eve_db::types::{CosmicAnomalyRecord, CosmicSignatureRecord, InventoryFlag};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{classify_slot_flag, SlotKind};
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const PROBE_STATE_INACTIVE: i32 = 0; pub const PROBE_STATE_IDLE: i32 = 1; pub const PROBE_STATE_MOVING: i32 = 2;
pub const PROBE_STATE_WARPING: i32 = 3; pub const PROBE_STATE_SCANNING: i32 = 4; pub const PROBE_STATE_RETURNING: i32 = 5;
const MAX_ACTIVE_SCANNER_PROBES: usize = 8;

fn resolve_caller_solar_system(ctx: &ServerContext, session: &SessionState, char_id: i64) -> u32 {
    session
        .solar_system_id
        .or_else(|| ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id)))
        .unwrap_or(0)
}

fn probe_rpc_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    let msg = message.into();
    BridgeRpcError::with_client_error(
        code,
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

fn probe_system_unavailable_err(message: impl Into<String>) -> BridgeRpcError {
    let msg = message.into();
    BridgeRpcError::with_client_error(
        "SystemUnavailable",
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

fn resolve_probe_space_context(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<(i64, u32), BridgeRpcError> {
    match ctx.require_undocked_space_system(session, "NotInSpace", "Cannot scan probes while docked", false, false) {
        Ok(v) => Ok(v),
        Err(e) if e.code == "NoSolarSystem" => {
            if ctx.is_session_docked_strict_policy(session, false) {
                return Err(probe_rpc_err("NotInSpace", "Cannot scan probes while docked"));
            }
            let (_, char_id) = ServerContext::require_character(session)?;
            let sys_id = resolve_caller_solar_system(ctx, session, char_id);
            if sys_id == 0 {
                Err(e)
            } else {
                Ok((char_id, sys_id))
            }
        }
        Err(e) => Err(e),
    }
}

fn exact_int_arg(rep: &PyRep) -> Option<i64> {
    match rep {
        PyRep::Integer(v) => Some(*v),
        _ => None,
    }
}

fn exact_float_arg(rep: &PyRep) -> Option<f64> {
    match rep {
        PyRep::Real(v) => Some(*v),
        PyRep::Integer(v) => Some(*v as f64),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum CrossSystemScanCode {
    CrossSystemScanDenied,
    AccessDenied,
}

impl CrossSystemScanCode {
    fn into_remote_system_error(self, action: &str, req_sys: u32) -> BridgeRpcError {
        let message = format!("Cannot {action} for remote solar system {req_sys}");
        match self {
            Self::CrossSystemScanDenied => BridgeRpcError {
                code: "CrossSystemScanDenied".into(),
                message,
                client_error: None,
            },
            Self::AccessDenied => BridgeRpcError {
                code: "AccessDenied".into(),
                message,
                client_error: None,
            },
        }
    }
}

fn verify_scan_mgr_bound(
    session: &SessionState,
    char_id: i64,
    caller_sys: u32,
    bound_entry: Option<&BoundObjectEntry>,
    action: &str,
    cross_system_code: CrossSystemScanCode,
) -> Result<Option<u32>, BridgeRpcError> {
    let Some(b) = bound_entry else {
        return Ok(None);
    };
    let is_gm = session.has_gm_role();
    if b.character_id != char_id && !is_gm {
        let msg = format!("Cannot {action}: scanMgr bound object belongs to another character");
        return Err(BridgeRpcError::with_client_error(
            "AccessDenied",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    if b.object_id < 0 {
        let msg = format!("Invalid bound solar system {} for {action}", b.object_id);
        return Err(BridgeRpcError::with_client_error(
            "InvalidSolarSystem",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    if b.object_id == 0 {
        return Ok(None);
    }
    let Ok(req_sys) = u32::try_from(b.object_id) else {
        let msg = format!("Invalid bound solar system {} for {action}", b.object_id);
        return Err(BridgeRpcError::with_client_error(
            "InvalidSolarSystem",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    };
    if req_sys != caller_sys && !is_gm {
        return Err(cross_system_code.into_remote_system_error(action, req_sys));
    }
    Ok(Some(req_sys))
}

fn parse_optional_sys_arg(
    ctx: &ServerContext,
    session: &SessionState,
    caller_sys: u32,
    args: &[PyRep],
    action: &str,
    cross_system_code: CrossSystemScanCode,
) -> Result<Option<u32>, BridgeRpcError> {
    if args.len() > 1 {
        let msg = format!("{action} accepts at most 1 argument");
        return Err(BridgeRpcError::with_client_error(
            "InvalidArguments",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    let Some(arg) = args.first() else {
        return Ok(None);
    };
    if matches!(arg, PyRep::None) {
        return Ok(None);
    }
    let Some(raw_sys) = exact_int_arg(arg) else {
        let msg = format!("Invalid solar system argument for {action}");
        return Err(BridgeRpcError::with_client_error(
            "InvalidSolarSystem",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    };
    let Ok(req_sys) = u32::try_from(raw_sys) else {
        let msg = format!("Invalid solar system {raw_sys} for {action}");
        return Err(BridgeRpcError::with_client_error(
            "InvalidSolarSystem",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    };
    if req_sys == 0 {
        let msg = format!("Invalid solar system 0 for {action}");
        return Err(BridgeRpcError::with_client_error(
            "InvalidSolarSystem",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    if req_sys != caller_sys {
        if !session.has_gm_role() {
            return Err(cross_system_code.into_remote_system_error(action, req_sys));
        }
        if !ctx.sde.solar_systems.is_empty() && !ctx.sde.solar_systems.contains_key(&req_sys) {
            let msg = format!("Unknown solar system {req_sys} for {action}");
            return Err(BridgeRpcError::with_client_error(
                "InvalidSolarSystem",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        }
    }
    Ok(Some(req_sys))
}

/// Single canonical readiness predicate for `sys_id` (`AUTHZ-117`): returns `true` iff native
/// probe-scannable signatures are seeded and no non-collapsed signature is past its expiry.
/// Track 2 removes the transitional read-path fallback once `sp6_lifecycle`/`system_actor`
/// invokes [`tick_seed_and_expire_system_signatures`] directly on wake and periodic ticks.
pub(crate) fn system_signatures_ready(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    now_unix: u64,
) -> bool {
    ctx.db.with_snapshot(|snap| {
        let Some(sigs) = snap.cosmic_signatures.get(&sys_id) else {
            return false;
        };
        let has_native = sigs.iter().any(CosmicSignatureRecord::is_native_scan_signature);
        let any_expired = sigs
            .iter()
            .any(|s| !s.collapsed && !s.is_active(now_unix));
        let any_anom_expired = snap
            .cosmic_anomalies
            .get(&sys_id)
            .is_some_and(|anoms| anoms.iter().any(|a| !a.cleared && !a.is_active(now_unix)));
        has_native && !any_expired && !any_anom_expired
    })
}

/// Pure snapshot read of active (non-collapsed, unexpired) signatures and anomaly IDs for `sys_id`.
/// Never mutates DB state.
pub(crate) fn read_active_signatures_and_anomaly_ids_readonly(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    now_unix: u64,
) -> (Vec<CosmicSignatureRecord>, Vec<String>) {
    ctx.db.with_snapshot(|snap| {
        let sigs = snap
            .cosmic_signatures
            .get(&sys_id)
            .map(|list| {
                list.iter()
                    .filter(|s| s.is_active(now_unix))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let anom_ids = snap
            .cosmic_anomalies
            .get(&sys_id)
            .map(|list| list.iter().map(|a| a.anomaly_id.clone()).collect())
            .unwrap_or_default();
        (sigs, anom_ids)
    })
}

/// Dedicated tick entrypoint for seeding native system signatures and expiring elapsed sites.
/// Ready to be invoked directly from `system_actor`/`sp6_lifecycle` periodic maintenance in Track 2.
pub(crate) async fn tick_seed_and_expire_system_signatures(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> (Vec<CosmicSignatureRecord>, Vec<CosmicAnomalyRecord>) {
    ensure_system_signatures_and_anomalies(ctx, sys_id).await
}

/// Materializes missing Ballpark wormhole balls for existing active wormhole
/// signatures without mutating `EveDb`.
async fn sync_existing_wormhole_balls(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    sigs: &[CosmicSignatureRecord],
    now_unix: u64,
) {
    let has_active_wh = sigs
        .iter()
        .any(|s| s.sig_group == "Wormhole" && s.is_active(now_unix));
    if !has_active_wh {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    for sig in sigs {
        if sig.sig_group == "Wormhole" && sig.is_active(now_unix) {
            let wh_item_id = wormhole_item_id_for_signature(sys_id, &sig.signature_id);
            if sys_handle
                .get_ball_snapshot(wh_item_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                let ball_pos = pochven_wormhole_ball_position(&ctx.sde, sig);
                let _ = sys_handle
                    .spawn_ball(Ball {
                        id: wh_item_id,
                        type_id: sig.wormhole_type_id.unwrap_or(26272),
                        position: ball_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: sig.remaining_mass_kg.max(1.0),
                        radius: 1500.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Rigid,
                    })
                    .await;
            }
            let (_, wh_size, _, wh_age, _) =
                compute_wormhole_stages_with_sde(sig, now_unix, Some(&ctx.sde));
            let _ = sys_handle
                .set_ball_wormhole_stages(wh_item_id, wh_age, wh_size)
                .await;
        }
    }
}

async fn load_system_signatures_and_anomalies_readonly(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    now_unix: u64,
) -> (Vec<CosmicSignatureRecord>, Vec<CosmicAnomalyRecord>) {
    let (sigs, anoms) = ctx.db.with_snapshot(|snap| {
        let mut sigs = snap.cosmic_signatures.get(&sys_id).cloned().unwrap_or_default();
        sigs.retain(|s| s.is_active(now_unix));
        let mut anoms = snap.cosmic_anomalies.get(&sys_id).cloned().unwrap_or_default();
        anoms.retain(|a| a.is_active(now_unix));
        (sigs, anoms)
    });
    sync_existing_wormhole_balls(ctx, sys_id, &sigs, now_unix).await;
    (sigs, anoms)
}

async fn load_system_signatures_and_anomalies(
    ctx: &ServerContext,
    session: &SessionState,
    sys_id: SolarSystemId,
    now_unix: u64,
) -> (Vec<CosmicSignatureRecord>, Vec<CosmicAnomalyRecord>) {
    // Docked, shipless, or ready systems read purely from snapshot (zero DB writes).
    let is_docked_or_shipless = session.station_id.is_some()
        || session.structure_id.is_some()
        || session.ship_id.is_none();
    if is_docked_or_shipless || system_signatures_ready(ctx, sys_id, now_unix) {
        return load_system_signatures_and_anomalies_readonly(ctx, sys_id, now_unix).await;
    }
    tick_seed_and_expire_system_signatures(ctx, sys_id).await
}

#[path = "space_probe_scanning_math.rs"]
mod space_probe_scanning_math;
pub use space_probe_scanning_math::{
    compute_probe_max_deviation_au, is_combat_scanner_probe, probe_allowed_ranges_au,
    probe_base_max_deviation_au, probe_base_scan_range_au, probe_base_sensor_strength,
    probe_max_flight_time_s, signature_difficulty_level_and_min_strength,
};
pub(crate) use space_probe_scanning_math::probe_scan_started_probes_dict;
use space_probe_scanning_math::evaluate_probe_dogma_state;

// parity: feat:scanning.probe-range-deviation
pub use crate::services::r6_t1_p0_helpers::{
    expire_all_overdue_probes, expire_overdue_probes_for_char,
};

/// Checks SDE launcher charge capacity against probe volume so Core Probe Launchers (0.8 m3)
/// reject Combat Scanner Probes (1.0 m3) uniformly across Tech I/II/Faction/Storyline variants.
pub(crate) fn is_probe_compatible_with_launcher(
    sde: &eve_sde::SdeRegistry,
    launcher_type_id: u32,
    probe_type_id: u32,
) -> bool {
    if !is_combat_scanner_probe(sde, probe_type_id) {
        return true;
    }
    if matches!(launcher_type_id, 17938 | 28758 | 30651) {
        return false;
    }
    match (
        sde.types.get(&launcher_type_id).map(|t| t.capacity),
        sde.types.get(&probe_type_id).map(|t| t.volume),
    ) {
        (Some(cap), Some(vol)) if cap > 0.0 && vol > 0.0 => cap + 1e-6 >= vol,
        _ => true,
    }
}

/// Snapshot of online probe launchers and valid assembled scanner probes loaded in fitting slots.
pub(crate) struct LoadedLauncherProbes {
    pub has_online_launcher: bool,
    pub loaded_probe_type_ids: Vec<u32>,
    pub incompat_combat_in_core: bool,
    pub mod_1136: Vec<(i64, f64)>,
}

/// Collects valid assembled scanner probes loaded in online launcher fitting slots on `ship_id`.
/// Unlaunched Cargo stacks, BPCs/wrong-owner/locked items, and Combat probes inside Core-only
/// launchers are excluded (with `incompat_combat_in_core` flagged so callers fail closed).
pub(crate) fn collect_online_launcher_loaded_probes(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
) -> LoadedLauncherProbes {
    let mut result = LoadedLauncherProbes {
        has_online_launcher: false,
        loaded_probe_type_ids: Vec::new(),
        incompat_combat_in_core: false,
        mod_1136: Vec::new(),
    };
    if ship_id <= 0 {
        return result;
    }
    let mut launcher_by_flag: HashMap<u16, (i64, u32)> = HashMap::new();
    for item in snap.items.items_in_location(ship_id) {
        if !crate::domain::fitting::is_ship_fitting_slot_flag(item.flag)
            || item.quantity <= 0
            || !snap
                .module_online_states
                .get(&item.item_id)
                .copied()
                .unwrap_or(true)
        {
            continue;
        }
        if eve_sde::classification::is_scan_probe_launcher_type(&ctx.sde, item.type_id)
            && item.singleton
            && crate::services::fitting_cycles_overheat::is_valid_loaded_assembled_charge(
                snap,
                Some(char_id),
                Some(ship_id),
                item,
            )
        {
            result.has_online_launcher = true;
            launcher_by_flag
                .entry(item.flag as u16)
                .and_modify(|cur| {
                    if item.item_id < cur.0 {
                        *cur = (item.item_id, item.type_id);
                    }
                })
                .or_insert((item.item_id, item.type_id));
        }
        if let Some(b) = ctx
            .sde
            .types
            .get(&item.type_id)
            .and_then(|t| t.default_attributes.get(&1136).copied())
        {
            result.mod_1136.push((item.item_id, b));
        }
    }
    if launcher_by_flag.is_empty() {
        return result;
    }
    let mut charge_stacks: Vec<(i64, u32, i32)> = Vec::new();
    for i in snap.items.items_in_location(ship_id) {
        if i.quantity <= 0 || !eve_sde::classification::is_scanner_probe_type(&ctx.sde, i.type_id) {
            continue;
        }
        let Some(&(launcher_item_id, launcher_type_id)) = launcher_by_flag.get(&(i.flag as u16))
        else {
            continue;
        };
        if i.item_id == launcher_item_id
            || !crate::services::fitting_cycles_overheat::is_valid_loaded_assembled_charge(
                snap,
                Some(char_id),
                Some(ship_id),
                i,
            )
        {
            continue;
        }
        if !is_probe_compatible_with_launcher(&ctx.sde, launcher_type_id, i.type_id) {
            result.incompat_combat_in_core = true;
            continue;
        }
        charge_stacks.push((i.item_id, i.type_id, i.quantity));
    }
    charge_stacks.sort_by_key(|&(item_id, _, _)| item_id);
    for (_, type_id, qty) in charge_stacks {
        let remaining =
            MAX_ACTIVE_SCANNER_PROBES.saturating_sub(result.loaded_probe_type_ids.len());
        let take = (qty as usize).min(remaining);
        result
            .loaded_probe_type_ids
            .extend(std::iter::repeat_n(type_id, take));
        if result.loaded_probe_type_ids.len() >= MAX_ACTIVE_SCANNER_PROBES {
            break;
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub async fn activate_scan_probe_launcher(
    ctx: &ServerContext,
    session: &SessionState,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    sys_id: SolarSystemId,
    module_id: i64,
    module_type_id: u32,
    module_flag_id: u16,
    effect_name: &str,
    target_id_opt: Option<i64>,
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let now_unix = ctx.now_unix_secs();
    let _ = expire_overdue_probes_for_char(ctx, char_id, now_unix).await;

    let loaded_charge_opt = ctx.db.with_snapshot(|snap| -> Result<Option<(i64, u32, i32)>, BridgeRpcError> {
        if let Some(ch) = snap.characters.get(&char_id) {
            if ch.station_id.is_some()
                || ch.structure_id.is_some()
                || ch.solar_system_id != sys_id
                || ch.active_ship_id != ship_id
            {
                return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "activate_scan_probe_launcher", format!("Active ship {ship_id} is not in space in solar system {sys_id}")));
            }
        }
        Ok(snap.items.values().filter(|i| {
            i.location_id == ship_id
                && (i.flag as u16) == module_flag_id
                && i.item_id != module_id
                && i.quantity > 0
                && crate::services::fitting_cycles_overheat::is_valid_loaded_assembled_charge(snap, Some(char_id), Some(ship_id), i)
                && ctx.sde.types.get(&i.type_id).is_some_and(|t| t.group_id == 479)
        }).min_by_key(|i| i.item_id).map(|i| (i.item_id, i.type_id, i.quantity)))
    })?;
    let Some((charge_item_id, probe_type_id, loaded_qty)) = loaded_charge_opt else {
        return Err(BridgeRpcError {
            code: "NoProbesLoaded".into(),
            message: "Scan probe launcher has no scanner probes loaded".into(),
            client_error: None,
        });
    };

    if !is_probe_compatible_with_launcher(&ctx.sde, module_type_id, probe_type_id) {
        return Err(BridgeRpcError {
            code: "InvalidProbeForLauncher".into(),
            message: "Combat scanner probes require an Expanded Probe Launcher".into(),
            client_error: None,
        });
    }

    let ship_pos = sys.get_ball_snapshot(ship_id).await.ok().flatten().map(|(_, b)| b.position).unwrap_or(DVec3::ZERO);

    let requested_count = kwargs.get("probeCount").and_then(|v| v.as_i64()).unwrap_or(loaded_qty as i64) as i32;
    let reservation_ids: Vec<i64> = ctx
        .systems
        .reserve_scanner_probe_slots_for_system_sync(
            sys_id,
            char_id,
            ship_id,
            module_id,
            probe_type_id,
            requested_count,
            loaded_qty,
            Arc::clone(&ctx.next_probe_res_id),
        )
        .map_err(|(code, message)| BridgeRpcError {
            code,
            message,
            client_error: None,
        })?;

    let db_res = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get(&char_id) {
            if ch.station_id.is_some() || ch.structure_id.is_some() || ch.solar_system_id != sys_id || ch.active_ship_id != ship_id {
                return Err(BridgeRpcError::ship_not_in_space(ship_id, Some(char_id), Some(sys_id), "activate_scan_probe_launcher", format!("Active ship {ship_id} is not in space in solar system {sys_id}")));
            }
        }
        let ci = snap
            .items
            .get(&charge_item_id)
            .filter(|ci| ci.location_id == ship_id && (ci.flag as u16) == module_flag_id && ci.quantity > 0)
            .cloned()
            .ok_or_else(|| BridgeRpcError {
                code: "NoProbesLoaded".into(),
                message: "Scan probe launcher has no scanner probes loaded".into(),
                client_error: None,
            })?;
        let actual_launch = (reservation_ids.len() as i32).min(ci.quantity);
        if actual_launch <= 0 {
            return Err(BridgeRpcError {
                code: "NoProbesLoaded".into(),
                message: "Scan probe launcher has no scanner probes loaded".into(),
                client_error: None,
            });
        }
        let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(Some(char_id), ci.owner_id, eve_db::ItemClassPolicy::ExactAssembledItem);
        opts.reject_fitted = false;
        opts.active_ship_id = Some(ship_id);
        let rem = match snap.consume_exact_item_quantity(charge_item_id, actual_launch, opts) {
            Ok(Some(it)) => it.quantity,
            Ok(None) => 0,
            Err(e) => {
                return Err(BridgeRpcError {
                    code: "ItemLocked".into(),
                    message: e.to_string(),
                    client_error: None,
                });
            }
        };
        snap.module_active_states.remove(&module_id);
        let mut ids = Vec::with_capacity(actual_launch as usize);
        for _ in 0..actual_launch {
            snap.next_entity_id += 1;
            ids.push(snap.next_entity_id);
        }
        Ok((ids, rem, actual_launch, ci))
    });
    let (allocated_probe_ids, remaining_in_launcher, to_launch, pre_charge_item) = match db_res {
        Ok(v) => v,
        Err(e) => {
            if let Err(rel_err) = ctx
                .systems
                .release_scanner_probe_reservations_for_system_sync(sys_id, reservation_ids)
            {
                tracing::warn!(
                    solar_system_id = sys_id,
                    char_id,
                    ship_id,
                    error = %rel_err,
                    "failed to release scanner probe slot reservations after DB launch error"
                );
            }
            return Err(e);
        }
    };
    ctx.invalidate_ship_fitting(ship_id);

    let probe_sde = ctx.sde.types.get(&probe_type_id);
    let launch_fit_opt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok();
    let launch_probe_state = evaluate_probe_dogma_state(
        launch_fit_opt.as_ref(),
        allocated_probe_ids.first().copied().unwrap_or(0),
        probe_type_id,
        &ctx.sde,
    );
    let base_sensor_strength = probe_base_sensor_strength(&ctx.sde, probe_type_id);
    let max_flight_time_s = launch_probe_state
        .as_ref()
        .map(|ps| ps.get_attribute(281, &ctx.sde) / 1000.0)
        .filter(|&v| v > 0.0)
        .unwrap_or_else(|| probe_max_flight_time_s(&ctx.sde, probe_type_id));
    let base_scan_range_au = launch_probe_state
        .as_ref()
        .map(|ps| ps.get_attribute(1370, &ctx.sde))
        .filter(|&v| v > 0.0)
        .unwrap_or_else(|| probe_base_scan_range_au(&ctx.sde, probe_type_id));
    let base_max_deviation_au = probe_base_max_deviation_au(&ctx.sde, probe_type_id);
    let probe_max_vel = launch_probe_state
        .as_ref()
        .map(|ps| ps.get_attribute(37, &ctx.sde))
        .filter(|&v| v > 0.0)
        .or_else(|| probe_sde.and_then(|t| t.default_attributes.get(&37).copied()))
        .unwrap_or(3_000.0);
    let can_scan_ships = is_combat_scanner_probe(&ctx.sde, probe_type_id);
    let allowed_ranges = probe_allowed_ranges_au(&ctx.sde, probe_type_id);
    let range_step = kwargs.get("rangeStep").and_then(|v| v.as_i64()).unwrap_or(4).clamp(1, 8) as i32;
    let scan_range_m = base_scan_range_au * (2.0_f64.powi(range_step - 1)) * AU_IN_METERS;

    let formation_offsets: [[f64; 3]; 8] = [
        [2_500.0, 0.0, 0.0],
        [-2_500.0, 0.0, 0.0],
        [0.0, 2_500.0, 0.0],
        [0.0, -2_500.0, 0.0],
        [0.0, 0.0, 2_500.0],
        [0.0, 0.0, -2_500.0],
        [1_800.0, 1_800.0, 0.0],
        [-1_800.0, -1_800.0, 0.0],
    ];

    let mut spawned_probes: Vec<crate::router::ActiveScannerProbe> = Vec::with_capacity(allocated_probe_ids.len());
    for (idx, &probe_id) in allocated_probe_ids.iter().enumerate() {
        let off = formation_offsets[idx % formation_offsets.len()];
        let pos = DVec3::new(ship_pos.x + off[0], ship_pos.y + off[1], ship_pos.z + off[2]);
        let probe = crate::router::ActiveScannerProbe {
            probe_id,
            probe_type_id,
            owner_char_id: char_id,
            ship_id,
            launcher_module_id: module_id,
            solar_system_id: sys_id,
            position: pos.to_array(),
            destination: pos.to_array(),
            range_step,
            scan_range_m,
            base_sensor_strength,
            max_flight_time_s,
            launched_at_unix: now_unix,
            state: PROBE_STATE_IDLE,
            warp_end_ft: None,
        };
        spawned_probes.push(probe);
    }
    let commit_state = Arc::new(std::sync::atomic::AtomicU8::new(0));
    if let Err(err) = ctx.systems.commit_scanner_probe_launch_with_state_for_system_sync(
        sys_id,
        reservation_ids.clone(),
        spawned_probes.clone(),
        Arc::clone(&commit_state),
    ) {
        let aborted_before_run = commit_state
            .compare_exchange(
                0,
                3,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok();
        let rb_res = ctx.systems.rollback_scanner_probe_launch_for_system_sync(
            sys_id,
            reservation_ids,
            allocated_probe_ids.clone(),
        );
        if let Err(ref rel_err) = rb_res {
            tracing::warn!(
                solar_system_id = sys_id,
                char_id,
                ship_id,
                error = %rel_err,
                "failed to roll back scanner probe reservations/launches after commit failure"
            );
        }
        let restore_count = if aborted_before_run {
            to_launch
        } else if let Ok(removed) = rb_res {
            (removed as i32).min(to_launch)
        } else {
            0
        };
        if restore_count > 0 {
            if let Err(rb_err) = ctx.db.try_with_mut_snapshot(|snap| -> Result<(), String> {
                let _ = snap
                    .rollback_restore_consumed_stacks(&[(pre_charge_item.clone(), restore_count)]);
                Ok(())
            }) {
                tracing::warn!(
                    solar_system_id = sys_id,
                    char_id,
                    ship_id,
                    error = %rb_err,
                    "failed to roll back consumed scanner probe charge stack after commit failure"
                );
            }
        }
        ctx.invalidate_ship_fitting(ship_id);
        return Err(probe_system_unavailable_err(err));
    }
    if crate::domain::fitting::is_ship_module_or_subsystem_slot_flag(pre_charge_item.flag) {
        crate::services::inventory_fitting::fitting_module_cycles::emit_charge_sublocation_quantity_change(
            ctx,
            char_id,
            ship_id,
            pre_charge_item.flag,
            probe_type_id,
            pre_charge_item.quantity,
            remaining_in_launcher,
        );
    }
    sync_scanner_probes_to_db(ctx);

    for p in &spawned_probes {
        let ball = Ball {
            id: p.probe_id,
            type_id: probe_type_id,
            position: DVec3::from_array(p.position),
            velocity: DVec3::ZERO,
            max_velocity: probe_max_vel,
            inertia: 1.0,
            mass: probe_sde.map(|t| t.mass.max(1.0)).unwrap_or(1.0),
            radius: probe_sde.map(|t| t.radius.max(1.0)).unwrap_or(2.0),
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        };
        let _ = sys
            .spawn_ball_with_meta(
                ball,
                eve_destiny::CombatState::default(),
                eve_destiny::SlimItemMeta {
                    group_id: 479,
                    category_id: 8,
                    owner_id: char_id,
                    char_id: Some(char_id),
                    corp_id: session.corporation_id.unwrap_or(-1),
                    alliance_id: session.alliance_id.unwrap_or(-1),
                    security_status: 0.0,
                    is_cloaked: false,
                    name: probe_sde.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                    ..Default::default()
                },
            )
            .await;
    }

    if let Some(scene) =
        crate::router::notify_registry::BallparkScene::try_solar_system(sys.solar_system_id)
    {
        let _ = ctx.notify_module_effect_started(
            scene,
            char_id,
            ship_id,
            module_id,
            module_type_id,
            Some(effect_name),
            target_id_opt,
        );
    }
    let stop_eff_id = ctx
        .effect_id_for_module(module_type_id, Some(effect_name))
        .unwrap_or(101) as i32;
    let _ = ctx.notify_godma_ship_effect(
        crate::router::NotificationTarget::Character(char_id),
        module_id,
        stop_eff_id,
        false,
        0,
        0,
    );
    let expiry_ft = ctx.now_blueos_filetime_ticks().saturating_add((max_flight_time_s.round() as i64).saturating_mul(10_000_000));
    let scan_bonuses = default_probe_scan_bonuses();
    for probe in &spawned_probes {
        let probe_kv = build_probe_kv(probe, expiry_ft, &scan_bonuses);
        emit_probe_registered(ctx, char_id, probe.probe_id, probe_kv, probe.state);
    }
    ctx.persist_server_runtime_to_db();
    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("launcherID", PyRep::Integer(module_id)),
        ("probeTypeID", PyRep::Integer(probe_type_id as i64)),
        ("probeIDs", PyRep::List(allocated_probe_ids.into_iter().map(PyRep::Integer).collect())),
        ("launchedCount", PyRep::Integer(to_launch as i64)),
        ("remainingInLauncher", PyRep::Integer(remaining_in_launcher as i64)),
        ("baseSensorStrength", PyRep::Real(base_sensor_strength)),
        ("baseScanRangeAU", PyRep::Real(base_scan_range_au)),
        ("baseMaxDeviationAU", PyRep::Real(base_max_deviation_au)),
        ("canScanShips", PyRep::Bool(can_scan_ships)),
        ("maxFlightTimeS", PyRep::Real(max_flight_time_s)),
        ("allowedRangesAU", PyRep::List(allowed_ranges.into_iter().map(PyRep::Real).collect())),
    ]))
}

pub(crate) async fn handle_scan_and_wormhole_extras(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    // parity: feat:scanning.probe-launch, feat:scanning.probe-recall, feat:scanning.probe-scan-math
    // parity: feat:scanning.probe-range-deviation, feat:scanning.probe-target-classes, feat:scanning.signature-reveal-thresholds, feat:scanning.signature-strength-levels
    // parity: rpc:scanMgr.GetSystemScanMgr
    let mut persist_runtime = false;
    let res = match (service, method) {
        ("scanMgr", "GetSystemScanMgr") => {
            handle_get_system_scan_mgr(ctx, session, bound_entry, service, args).await
        }
        ("scanMgr", "GetAnomalies") => handle_get_anomalies(ctx, session, bound_entry, args).await,
        ("scanMgr", "RequestScans") => {
            handle_request_scans(ctx, session, bound_entry, args, kwargs).await
        }
        ("scanMgr", "RecoverProbes") => handle_recover_probes(ctx, session, bound_entry, args).await,
        ("scanMgr", "ReconnectToLostProbes") => {
            handle_reconnect_probes(ctx, session, bound_entry, args).await
        }
        ("scanMgr", "DestroyProbe") => handle_destroy_probe(ctx, session, bound_entry, args).await,
        ("scanMgr", "GetFullState") => handle_get_full_state(ctx, session, bound_entry, args).await,
        ("scanMgr", "QAOverrideProbeExpiry") => handle_qa_override_probe_expiry(ctx, session, args),
        ("scanMgr", "QAScanSites") => {
            persist_runtime = true;
            handle_qa_scan_sites(ctx, session, bound_entry).await
        }
        ("scanMgr", "SetActivityState") => {
            handle_set_activity_state(ctx, session, bound_entry, args)
        }
        _ => None,
    };
    if persist_runtime && matches!(res, Some(Ok(_))) {
        ctx.persist_server_runtime_to_db();
    }
    res
}

async fn handle_get_full_state(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let caller_sys = resolve_caller_solar_system(ctx, session, char_id);
    let is_gm = session.has_gm_role();
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "query GetFullState",
        CrossSystemScanCode::CrossSystemScanDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let arg_sys = match parse_optional_sys_arg(
        ctx,
        session,
        caller_sys,
        args,
        "GetFullState",
        CrossSystemScanCode::CrossSystemScanDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let sys_id = if is_gm {
        arg_sys.or(bound_sys).unwrap_or(caller_sys)
    } else {
        caller_sys
    };
    if sys_id == 0 {
        let msg = "Session has no active solar system";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoSolarSystem",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let now_unix = ctx.now_unix();
    let (sigs, mut anomalies) =
        load_system_signatures_and_anomalies_readonly(ctx, sys_id, now_unix).await;
    anomalies.retain(|a| a.is_active(now_unix));
    let anom_ids: std::collections::HashSet<String> =
        anomalies.iter().map(|a| a.anomaly_id.clone()).collect();
    let anom_id_refs: std::collections::HashSet<&str> =
        anom_ids.iter().map(String::as_str).collect();
    let anom_entries: Vec<(PyRep, PyRep)> = anomalies
        .into_iter()
        .map(|a| {
            let kv = crate::services::fleet_social::fleet_social_scanning::build_signal_tracker_anomaly_kv(&ctx.sde, &a);
            (PyRep::String(a.anomaly_id), kv)
        })
        .collect();
    let sig_entries: Vec<(PyRep, PyRep)> = sigs
        .into_iter()
        .filter(|s| {
            s.is_active(now_unix)
                && !crate::services::fleet_social::fleet_social_scanning::is_anomaly_colliding_signature(
                    s,
                    &anom_id_refs,
                )
        })
        .map(|mut s| {
            let eff_strength = if is_gm {
                1.0
            } else {
                ctx.effective_signature_signal_strength(char_id, sys_id, &s)
            };
            s.signal_strength = eff_strength;
            let kv = crate::services::fleet_social::fleet_social_scanning::build_signal_tracker_signature_kv(&ctx.sde, &s);
            (PyRep::String(s.signature_id), kv)
        })
        .collect();
    Some(Ok(PyRep::Tuple(vec![
        PyRep::Dict(anom_entries),
        PyRep::Dict(sig_entries),
        PyRep::Dict(Vec::new()),
        PyRep::Dict(Vec::new()),
    ])))
}

fn handle_qa_override_probe_expiry(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if !session.has_gm_role() {
        return Some(Err(BridgeRpcError::insufficient_role_with_code("GMRoleRequired", eve_machonet::service_roles::ROLE_GM_MASK, session.role, "scanMgr.QAOverrideProbeExpiry", "scanMgr.QAOverrideProbeExpiry requires GM/QA role")));
    }
    if args.len() > 1 {
        let msg = "scanMgr.QAOverrideProbeExpiry accepts at most 1 argument";
        return Some(Err(BridgeRpcError::with_client_error(
            "InvalidArguments",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let secs = match args.first() {
        None | Some(PyRep::None) => 60.0,
        Some(arg) => match exact_float_arg(arg).filter(|v| v.is_finite() && *v > 0.0) {
            Some(v) => v.max(1.0),
            None => {
                let msg = "Invalid probe expiry override duration";
                return Some(Err(BridgeRpcError::with_client_error(
                    "InvalidArguments",
                    msg,
                    eve_proto::ClientError::CustomInfo(msg.into()),
                )));
            }
        },
    };
    let updated_any = ctx
        .systems
        .set_scanner_probes_max_flight_time_all_sync(char_id, secs);
    if updated_any {
        sync_scanner_probes_to_db(ctx);
    }
    Some(Ok(PyRep::None))
}

async fn handle_qa_scan_sites(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let _ = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if !session.has_gm_role() {
        return Some(Err(BridgeRpcError::insufficient_role_with_code("GMRoleRequired", eve_machonet::service_roles::ROLE_GM_MASK, session.role, "scanMgr.QAScanSites", "scanMgr.QAScanSites requires GM/QA role")));
    }
    let Some(sys_id) = bound_entry
        .map(|b| b.object_id as u32)
        .filter(|&v| v > 0)
        .or(session.solar_system_id)
        .or_else(|| {
            session.character_id.and_then(|cid| {
                ctx.db.with_snapshot(|s| s.characters.get(&cid).map(|c| c.solar_system_id))
            })
        })
    else {
        return Some(Err(BridgeRpcError {
            code: "InvalidSolarSystem".into(),
            message: "scanMgr.QAScanSites requires an active solar system".into(),
            client_error: None,
        }));
    };
    let (sigs, anomalies) = ensure_system_signatures_and_anomalies(ctx, sys_id).await;
    let now_unix = ctx.now_unix();
    let anom_ids: std::collections::HashSet<String> =
        anomalies.iter().map(|a| a.anomaly_id.clone()).collect();
    let anom_id_refs: std::collections::HashSet<&str> =
        anom_ids.iter().map(String::as_str).collect();
    let mut results = format_anomalies(anomalies, now_unix);
    for s in sigs {
        if s.collapsed
            || crate::services::fleet_social::fleet_social_scanning::is_anomaly_colliding_signature(
                &s,
                &anom_id_refs,
            )
        {
            continue;
        }
        results.push(PyRep::keyval([
            ("id", PyRep::String(s.signature_id.clone())),
            ("signatureID", PyRep::String(s.signature_id)),
            ("signalStrength", PyRep::Real(1.0)),
            ("resolved", PyRep::Bool(true)),
        ]));
    }
    if results.is_empty() {
        results.push(PyRep::keyval([
            ("id", PyRep::String("ABC-123".into())),
            ("signatureID", PyRep::String("ABC-123".into())),
            ("signalStrength", PyRep::Real(1.0)),
            ("resolved", PyRep::Bool(true)),
        ]));
    }
    Some(Ok(PyRep::List(results)))
}

enum SetActivityStateMutationError {
    ProbeNotFound(i64),
    MaxProbesLaunched,
}

/// Validates target ownership and enforces EVE's 8-probe active cap before applying
/// `scanMgr.SetActivityState` transitions inside the probe map write lock.
fn apply_set_activity_state_updates(
    map: &mut HashMap<i64, crate::router::ActiveScannerProbe>,
    char_id: i64,
    sys_id: u32,
    per_probe_states: &HashMap<i64, i32>,
    bulk_state: Option<i32>,
) -> Result<Vec<(i64, i32)>, SetActivityStateMutationError> {
    let mut changed = Vec::new();
    let matches_scope = |p: &crate::router::ActiveScannerProbe| {
        p.owner_char_id == char_id && (sys_id == 0 || p.solar_system_id == sys_id)
    };

    if !per_probe_states.is_empty() {
        let mut target_pids: Vec<i64> = per_probe_states.keys().copied().collect();
        target_pids.sort_unstable();
        for &pid in &target_pids {
            let valid_target = map
                .get(&pid)
                .is_some_and(|p| p.probe_id > 0 && matches_scope(p) && p.state >= 0);
            if !valid_target {
                return Err(SetActivityStateMutationError::ProbeNotFound(pid));
            }
        }
        // Reject atomically before mutating if activating inactive (`0`) probes would exceed 8 active.
        let activating_from_inactive = target_pids.iter().any(|pid| {
            per_probe_states[pid] > PROBE_STATE_INACTIVE
                && map
                    .get(pid)
                    .is_some_and(|p| p.state == PROBE_STATE_INACTIVE)
        });
        if activating_from_inactive {
            let projected_active = map
                .values()
                .filter(|p| matches_scope(p))
                .filter(|p| {
                    per_probe_states
                        .get(&p.probe_id)
                        .copied()
                        .unwrap_or(p.state)
                        > PROBE_STATE_INACTIVE
                })
                .count();
            if projected_active > MAX_ACTIVE_SCANNER_PROBES {
                return Err(SetActivityStateMutationError::MaxProbesLaunched);
            }
        }
        for pid in target_pids {
            let st = per_probe_states[&pid];
            if let Some(p) = map.get_mut(&pid) {
                if p.state != st {
                    p.state = st;
                    changed.push((pid, st));
                }
            }
        }
    } else if let Some(st) = bulk_state {
        if st > PROBE_STATE_INACTIVE {
            // Cap bulk `0 -> >0` reactivations to remaining active slots in deterministic probe_id order
            // (matching `handle_reconnect_probes`) while still updating already-active probes.
            let existing_active = map
                .values()
                .filter(|p| matches_scope(p) && p.state > PROBE_STATE_INACTIVE)
                .count();
            let remaining_slots = MAX_ACTIVE_SCANNER_PROBES.saturating_sub(existing_active);
            let mut inactive_ids: Vec<i64> = map
                .values()
                .filter(|p| p.probe_id > 0 && matches_scope(p) && p.state == PROBE_STATE_INACTIVE)
                .map(|p| p.probe_id)
                .collect();
            inactive_ids.sort_unstable();
            inactive_ids.truncate(remaining_slots);

            for p in map.values_mut() {
                if p.probe_id > 0
                    && matches_scope(p)
                    && p.state > PROBE_STATE_INACTIVE
                    && p.state != st
                {
                    p.state = st;
                    changed.push((p.probe_id, st));
                }
            }
            for pid in inactive_ids {
                if let Some(p) = map.get_mut(&pid) {
                    p.state = st;
                    changed.push((pid, st));
                }
            }
            changed.sort_unstable_by_key(|&(pid, _)| pid);
        } else {
            for p in map.values_mut() {
                if p.probe_id <= 0 || !matches_scope(p) || p.state < 0 {
                    continue;
                }
                if p.state != st {
                    p.state = st;
                    changed.push((p.probe_id, st));
                }
            }
            changed.sort_unstable_by_key(|&(pid, _)| pid);
        }
    }
    Ok(changed)
}

fn handle_set_activity_state(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let caller_sys = resolve_caller_solar_system(ctx, session, char_id);
    if caller_sys == 0 {
        let msg = "Session has no active solar system";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoSolarSystem",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "set probe activity state",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let sys_id = bound_sys.unwrap_or(caller_sys);

    let mut per_probe_states: HashMap<i64, i32> = HashMap::new();
    let mut bulk_state: Option<i32> = None;

    let invalid_state_err = |msg: String| {
        Some(Err(BridgeRpcError {
            code: "InvalidProbeState".into(),
            message: msg,
            client_error: None,
        }))
    };

    match args {
        [PyRep::Dict(entries)] => {
            if entries.is_empty() {
                return invalid_state_err("Empty probe state dictionary".into());
            }
            for (k, v) in entries {
                let (Some(pid), Some(raw_st)) = (exact_int_arg(k), exact_int_arg(v)) else {
                    return invalid_state_err("Invalid probe state dictionary entry".into());
                };
                if pid <= 0 {
                    return invalid_state_err(format!("Invalid probe ID {pid}"));
                }
                let Ok(st) = i32::try_from(raw_st) else {
                    return invalid_state_err(format!("Invalid scanner probe state {raw_st}"));
                };
                per_probe_states.insert(pid, st);
            }
        }
        [first, second] => {
            let Some(raw_st) = exact_int_arg(second) else {
                return invalid_state_err("Invalid scanner probe state argument".into());
            };
            let Ok(st_i32) = i32::try_from(raw_st) else {
                return invalid_state_err(format!("Invalid scanner probe state {raw_st}"));
            };
            match first {
                PyRep::List(ids) | PyRep::Tuple(ids) => {
                    if ids.is_empty() {
                        return invalid_state_err("Empty probe ID list".into());
                    }
                    for id in ids {
                        let Some(pid) = exact_int_arg(id).filter(|&v| v > 0) else {
                            return invalid_state_err("Invalid probe ID in state list".into());
                        };
                        per_probe_states.insert(pid, st_i32);
                    }
                }
                _ => {
                    let Some(pid) = exact_int_arg(first).filter(|&v| v > 0) else {
                        return invalid_state_err("Invalid probe ID for SetActivityState".into());
                    };
                    per_probe_states.insert(pid, st_i32);
                }
            }
        }
        [first] => {
            let Some(raw_st) = exact_int_arg(first) else {
                return invalid_state_err("Invalid scanner probe state argument".into());
            };
            let Ok(st_i32) = i32::try_from(raw_st) else {
                return invalid_state_err(format!("Invalid scanner probe state {raw_st}"));
            };
            bulk_state = Some(st_i32);
        }
        [] => return invalid_state_err("Missing scanner probe state argument".into()),
        _ => {
            let msg = "SetActivityState accepts 1 or 2 arguments";
            return Some(Err(BridgeRpcError::with_client_error(
                "InvalidArguments",
                msg,
                eve_proto::ClientError::CustomInfo(msg.into()),
            )));
        }
    }

    let valid_state = |st: i32| {
        (PROBE_STATE_INACTIVE..=PROBE_STATE_RETURNING).contains(&st)
    };
    if let Some(st) = bulk_state {
        if !valid_state(st) {
            return Some(Err(BridgeRpcError {
                code: "InvalidProbeState".into(),
                message: format!("Invalid scanner probe state {st}"),
                client_error: None,
            }));
        }
    }
    for &st in per_probe_states.values() {
        if !valid_state(st) {
            return Some(Err(BridgeRpcError {
                code: "InvalidProbeState".into(),
                message: format!("Invalid scanner probe state {st}"),
                client_error: None,
            }));
        }
    }
    if let Err(e) = resolve_probe_space_context(ctx, session) {
        return Some(Err(e));
    }

    let states = per_probe_states.clone();
    let mutation_res = match ctx.systems.try_mutate_scanner_probes_for_system_sync(sys_id, move |map| {
        apply_set_activity_state_updates(map, char_id, sys_id, &states, bulk_state)
    }) {
        Ok(res) => res,
        Err(err) => return Some(Err(probe_system_unavailable_err(err))),
    };
    let changed = match mutation_res {
        Ok(c) => c,
        Err(SetActivityStateMutationError::ProbeNotFound(pid)) => {
            return Some(Err(probe_rpc_err(
                "ProbeNotFound",
                format!("Scanner probe {pid} not found"),
            )));
        }
        Err(SetActivityStateMutationError::MaxProbesLaunched) => {
            return Some(Err(probe_rpc_err(
                "MaxProbesLaunched",
                "Maximum of 8 active scanner probes already in space",
            )));
        }
    };
    if !changed.is_empty() {
        sync_scanner_probes_to_db(ctx);
    }
    for (pid, st) in changed {
        let _ = ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnProbeStateChanged {
                probe_id: pid,
                probe_state: i64::from(st),
            },
        );
    }
    Some(Ok(PyRep::None))
}

fn format_anomalies(anomalies: Vec<CosmicAnomalyRecord>, now_unix: u64) -> Vec<PyRep> {
    anomalies
        .into_iter()
        .filter(|a| a.is_active(now_unix))
        .map(|a| {
            PyRep::keyval([
                ("anomalyID", PyRep::String(a.anomaly_id)),
                ("name", PyRep::String(a.name)),
                ("anomalyType", PyRep::String(a.anomaly_type)),
                ("signalStrength", PyRep::Real(1.0)),
                ("resolved", PyRep::Bool(true)),
                ("warpable", PyRep::Bool(true)),
                ("x", PyRep::Real(a.position[0])),
                ("y", PyRep::Real(a.position[1])),
                ("z", PyRep::Real(a.position[2])),
            ])
        })
        .collect()
}

async fn handle_get_system_scan_mgr(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let caller_sys = resolve_caller_solar_system(ctx, session, char_id);
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "query scan manager",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let arg_sys = match parse_optional_sys_arg(
        ctx,
        session,
        caller_sys,
        args,
        "query scan manager",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let is_gm = session.has_gm_role();
    let sys_id = if is_gm {
        arg_sys.or(bound_sys).unwrap_or(caller_sys)
    } else {
        arg_sys.unwrap_or(caller_sys)
    };
    if sys_id == 0 {
        let msg = "Session has no active solar system";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoSolarSystem",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let now_unix = ctx.now_unix();
    let is_undocked_with_ship = session.station_id.is_none()
        && session.structure_id.is_none()
        && session.ship_id.is_some();
    if is_undocked_with_ship {
        let _ = expire_overdue_probes_for_char(ctx, char_id, now_unix).await;
        prune_stale_pending_scans_for_char(ctx, char_id, session.session_id, None);
    }
    let _ = load_system_signatures_and_anomalies(ctx, session, sys_id, ctx.now_unix()).await;
    let bound_id = match ctx.bind_object(session, service, sys_id as i64) {
        Ok(b) => b,
        Err(e) => return Some(Err(e)),
    };
    Some(Ok(ctx.bound_object_wire_rep(bound_id)))
}

async fn handle_get_anomalies(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let caller_sys = resolve_caller_solar_system(ctx, session, char_id);
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "query anomalies",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let arg_sys = match parse_optional_sys_arg(
        ctx,
        session,
        caller_sys,
        args,
        "query anomalies",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let sys_id = if session.has_gm_role() {
        arg_sys.or(bound_sys).unwrap_or(caller_sys)
    } else {
        caller_sys
    };
    if sys_id == 0 {
        let msg = "Session has no active solar system";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoSolarSystem",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let now_unix = ctx.now_unix();
    let (_, anomalies) = load_system_signatures_and_anomalies_readonly(ctx, sys_id, now_unix).await;
    Some(Ok(PyRep::List(format_anomalies(anomalies, now_unix))))
}

type StagedProbeScanUpdate = (i64, Option<[f64; 3]>, Option<(i32, f64)>);

/// Validates and stages `scanMgr.RequestScans` probe updates without mutating `probe_map`.
fn stage_probe_scan_updates(
    sde: &eve_sde::SdeRegistry,
    char_id: i64,
    sys_id: SolarSystemId,
    args: &[PyRep],
    override_range_step: Option<i32>,
    probe_map: &HashMap<i64, crate::router::ActiveScannerProbe>,
) -> Option<(Vec<StagedProbeScanUpdate>, Option<i32>)> {
    let mut staged_updates = Vec::new();
    let mut apply_bulk_step = None;

    if let Some(PyRep::Dict(entries)) = args.first() {
        let mut matched_owned = 0usize;
        for (k, v) in entries {
            let pid = exact_int_arg(k)?;
            if !matches!(v, PyRep::KeyVal(_) | PyRep::Dict(_)) {
                return None;
            }
            let probe_opt = match probe_map.get(&pid) {
                Some(probe) => {
                    if probe.probe_id <= 0
                        || probe.owner_char_id != char_id
                        || probe.solar_system_id != sys_id
                        || probe.state <= 0
                    {
                        return None;
                    }
                    matched_owned += 1;
                    Some(probe)
                }
                None => None,
            };
            let base_au = probe_opt
                .map(|p| probe_base_scan_range_au(sde, p.probe_type_id))
                .unwrap_or(0.25);
            let find_in_v = |key: &str| -> Option<&PyRep> {
                match v {
                    PyRep::KeyVal(kv) => kv.iter().find(|(ek, _)| *ek == key).map(|(_, ev)| ev),
                    PyRep::Dict(kv) => kv
                        .iter()
                        .find(|(ek, _)| ek.as_str() == Some(key))
                        .map(|(_, ev)| ev),
                    _ => None,
                }
            };
            let step_from_radius = |rad: f64, denom: f64| -> Option<(i32, f64)> {
                if !rad.is_finite() || rad <= 0.0 || !denom.is_finite() || denom <= 0.0 {
                    return None;
                }
                let ratio = (rad / denom).max(1.0);
                let step = if !ratio.is_finite() {
                    8
                } else {
                    (ratio.log2().round().clamp(0.0, 7.0) as i32) + 1
                };
                Some((step, base_au * AU_IN_METERS * 2.0_f64.powi(step - 1)))
            };
            let mut dest_opt: Option<[f64; 3]> = None;
            if let Some(dest_rep) = find_in_v("destination").or_else(|| find_in_v("pos")) {
                let (PyRep::Tuple(c) | PyRep::List(c)) = dest_rep else {
                    return None;
                };
                if c.len() < 3 {
                    return None;
                }
                let x = exact_float_arg(&c[0]).filter(|v| v.is_finite())?;
                let y = exact_float_arg(&c[1]).filter(|v| v.is_finite())?;
                let z = exact_float_arg(&c[2]).filter(|v| v.is_finite())?;
                dest_opt = Some([x, y, z]);
            } else if let (Some(rx), Some(ry), Some(rz)) =
                (find_in_v("x"), find_in_v("y"), find_in_v("z"))
            {
                let x = exact_float_arg(rx).filter(|v| v.is_finite())?;
                let y = exact_float_arg(ry).filter(|v| v.is_finite())?;
                let z = exact_float_arg(rz).filter(|v| v.is_finite())?;
                dest_opt = Some([x, y, z]);
            }
            let mut range_opt: Option<(i32, f64)> = None;
            if let Some(step_rep) = find_in_v("rangeStep") {
                let step = exact_int_arg(step_rep)?.clamp(1, 8) as i32;
                range_opt = Some((step, base_au * AU_IN_METERS * 2.0_f64.powi(step - 1)));
            } else if let Some(rad_rep) = find_in_v("scanRangeAU") {
                range_opt = Some(
                    exact_float_arg(rad_rep).and_then(|rad_au| step_from_radius(rad_au, base_au))?,
                );
            } else if let Some(rad_rep) = find_in_v("scanRange") {
                range_opt = Some(
                    exact_float_arg(rad_rep)
                        .and_then(|rad_m| step_from_radius(rad_m, base_au * AU_IN_METERS))?,
                );
            }
            if let Some(probe) = probe_opt {
                if dest_opt.is_some() || range_opt.is_some() {
                    staged_updates.push((probe.probe_id, dest_opt, range_opt));
                }
            }
        }
        if !entries.is_empty() && matched_owned == 0 {
            return None;
        }
    } else if let Some(PyRep::List(list)) = args.first() {
        let mut owner_probe_ids: Vec<i64> = probe_map
            .values()
            .filter(|p| {
                p.probe_id > 0
                    && p.owner_char_id == char_id
                    && p.solar_system_id == sys_id
                    && p.state > 0
            })
            .map(|p| p.probe_id)
            .collect();
        owner_probe_ids.sort_unstable();
        for (idx, item) in list.iter().enumerate() {
            let (PyRep::List(coords) | PyRep::Tuple(coords)) = item else {
                return None;
            };
            if coords.len() < 3 {
                return None;
            }
            let x = exact_float_arg(&coords[0]).filter(|v| v.is_finite())?;
            let y = exact_float_arg(&coords[1]).filter(|v| v.is_finite())?;
            let z = exact_float_arg(&coords[2]).filter(|v| v.is_finite())?;
            let step_opt = match coords.get(3) {
                None | Some(PyRep::None) => override_range_step,
                Some(a) => Some(exact_int_arg(a)?.clamp(1, 8) as i32),
            };
            if let Some(&pid) = owner_probe_ids.get(idx) {
                if let Some(probe) = probe_map.get(&pid) {
                    let base_au = probe_base_scan_range_au(sde, probe.probe_type_id);
                    let range_opt =
                        step_opt.map(|step| (step, base_au * AU_IN_METERS * 2.0_f64.powi(step - 1)));
                    staged_updates.push((pid, Some([x, y, z]), range_opt));
                }
            }
        }
    } else {
        apply_bulk_step = override_range_step;
    }

    Some((staged_updates, apply_bulk_step))
}

fn is_invalid_first_scan_arg(args: &[PyRep]) -> bool {
    !matches!(
        args.first(),
        None | Some(PyRep::None | PyRep::Dict(_) | PyRep::List(_))
    )
}

fn invalid_probe_coords_err() -> BridgeRpcError {
    BridgeRpcError::user_error("InvalidProbeCoordinates")
}

fn no_active_probes_err() -> BridgeRpcError {
    let msg = "No active scanner probes in space";
    BridgeRpcError::with_client_error(
        "NoActiveProbes",
        msg,
        eve_proto::ClientError::CustomInfo(msg.into()),
    )
}

fn validate_coords_triple(rep: &PyRep) -> Option<[f64; 3]> {
    let (PyRep::List(c) | PyRep::Tuple(c)) = rep else {
        return None;
    };
    if c.len() < 3 {
        return None;
    }
    let x = exact_float_arg(&c[0])?;
    let y = exact_float_arg(&c[1])?;
    let z = exact_float_arg(&c[2])?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

fn validate_scan_probe_entry(rep: &PyRep) -> Option<[f64; 3]> {
    if let Some(coords) = validate_coords_triple(rep) {
        return Some(coords);
    }
    if !matches!(rep, PyRep::Dict(_) | PyRep::KeyVal(_)) {
        return None;
    }
    let find_key = |key: &str| -> Option<&PyRep> {
        match rep {
            PyRep::KeyVal(kv) => kv.iter().find(|(k, _)| *k == key).map(|(_, v)| v),
            PyRep::Dict(kv) => kv
                .iter()
                .find(|(k, _)| k.as_str() == Some(key))
                .map(|(_, v)| v),
            _ => None,
        }
    };
    if let Some(pos) = find_key("pos").or_else(|| find_key("destination")) {
        return validate_coords_triple(pos);
    }
    let x = find_key("x").and_then(exact_float_arg).filter(|v| v.is_finite())?;
    let y = find_key("y").and_then(exact_float_arg).filter(|v| v.is_finite())?;
    let z = find_key("z").and_then(exact_float_arg).filter(|v| v.is_finite())?;
    Some([x, y, z])
}

/// Evaluates server-side probe sensor strength from dogma attributes/modifiers on the ship fitting
/// and SDE probe stats, avoiding any trust in client-supplied strength arguments.
#[allow(clippy::too_many_arguments)]
fn eval_probe_sensor_strength_for_ship(
    sde: &eve_sde::SdeRegistry,
    scan_fit_opt: Option<&eve_dogma::ShipFittingEngine>,
    probe_id: i64,
    probe_type_id: u32,
    astro_lvl: u8,
    real_rangefinding_lvl: u8,
    legacy_rangefinding_lvl: u8,
    fitted_scan_mods_1136: &[(i64, f64)],
) -> f64 {
    let sde_base_sensor = probe_base_sensor_strength(sde, probe_type_id);
    let eff_rf_lvl = if real_rangefinding_lvl > 0 {
        real_rangefinding_lvl
    } else {
        legacy_rangefinding_lvl
    };
    let total_1136_pct: f64 = fitted_scan_mods_1136.iter().map(|&(_, b)| b).sum();
    let fallback_mult = (1.0 + 0.05 * astro_lvl as f64)
        * (1.0 + 0.05 * eff_rf_lvl as f64)
        * (1.0 + total_1136_pct / 100.0);
    if let Some(p_state) = evaluate_probe_dogma_state(scan_fit_opt, probe_id, probe_type_id, sde) {
        if p_state.base_attributes.contains_key(&1371)
            || p_state.modifiers.iter().any(|m| m.target_attribute_id == 1371)
        {
            let mut s = p_state.get_attribute(1371, sde);
            let has_3412 = p_state
                .modifiers
                .iter()
                .any(|m| m.source_item_id == 3412 && m.target_attribute_id == 1371);
            if !has_3412 && astro_lvl > 0 {
                s *= 1.0 + 0.05 * (astro_lvl.min(5) as f64);
            }
            let has_25739 = p_state
                .modifiers
                .iter()
                .any(|m| m.source_item_id == 25739 && m.target_attribute_id == 1371);
            if !has_25739 && real_rangefinding_lvl == 0 && legacy_rangefinding_lvl > 0 {
                s *= 1.0 + 0.05 * (legacy_rangefinding_lvl.min(5) as f64);
            }
            let unapplied_1136: f64 = fitted_scan_mods_1136
                .iter()
                .filter(|&&(mid, _)| {
                    !p_state
                        .modifiers
                        .iter()
                        .any(|m| m.source_item_id == mid && m.target_attribute_id == 1371)
                })
                .map(|&(_, b)| b)
                .sum();
            if unapplied_1136.abs() > 1e-9 {
                s *= 1.0 + unapplied_1136 / 100.0;
            }
            return s;
        }
    }
    sde_base_sensor * fallback_mult
}

/// Consolidated unbound coordinate/radius `scanMgr.RequestScans` handler (formerly split in
/// `fleet_social_scanning.rs`). Uses level 0 (4 probes) when Astrometrics (`3412`) is untrained,
/// enforces `max_probes` on every probe source, derives probe strength solely from server-side
/// ship/launcher/probe dogma, preserves expired wormholes for lifecycle cleanup, and writes
/// per-character scan progress without mutating shared signature state.
async fn handle_coordinate_request_scans(
    ctx: &ServerContext,
    char_id: i64,
    ship_id_opt: Option<i64>,
    sys_id: SolarSystemId,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let invalid_coords = |msg: &'static str| {
        BridgeRpcError::with_client_error(
            "InvalidProbeCoordinates",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )
    };
    let (arg0, arg1, arg2) = match args {
        [a0, a1] => (a0, Some(a1), None),
        [a0, a1, a2] => (a0, Some(a1), Some(a2)),
        _ => {
            let msg = "RequestScans accepts at most 3 arguments";
            return Err(BridgeRpcError::with_client_error(
                "InvalidArguments",
                msg,
                eve_proto::ClientError::CustomInfo(msg.into()),
            ));
        }
    };
    let Some(r) = exact_float_arg(arg0).filter(|v| v.is_finite() && *v > 0.0) else {
        return Err(invalid_coords("Invalid scan radius argument"));
    };
    if let Some(a) = arg1.filter(|a| !matches!(a, PyRep::None)) {
        if exact_float_arg(a)
            .filter(|v| v.is_finite() && *v > 0.0)
            .is_none()
        {
            return Err(invalid_coords("Invalid probe sensor strength argument"));
        }
    }
    let scan_radius_meters = r.max(0.25 * AU_IN_METERS);

    // Validate coordinate payload syntax before touching `social_extras` so malformed
    // requests fail cleanly without side effects.
    let parsed_explicit_coords: Option<Vec<DVec3>> =
        if let Some(rep) = arg2.filter(|a| !matches!(a, PyRep::None)) {
            let (PyRep::List(list) | PyRep::Tuple(list)) = rep else {
                return Err(invalid_coords("Probe coordinates must be a list or tuple"));
            };
            let mut parsed = Vec::with_capacity(list.len());
            for item in list {
                let Some(coords) = validate_scan_probe_entry(item) else {
                    return Err(invalid_coords(
                        "Probe coordinate entry must contain 3 finite numbers",
                    ));
                };
                parsed.push(DVec3::new(coords[0], coords[1], coords[2]));
            }
            Some(parsed)
        } else {
            None
        };

    let (
        astrometrics_lvl,
        real_rf_lvl,
        legacy_rf_lvl,
        pinpointing_lvl,
        acquisition_lvl,
        ship_id_for_scan,
        loaded_probes,
    ) = ctx.db.with_snapshot(|snap| {
        let sk = snap.skills.get(&char_id);
        // Untrained Astrometrics (`3412`) defaults strictly to level 0 (base 4 probes).
        let astro = sk.and_then(|m| m.get(&3412)).map(|s| s.level).unwrap_or(0);
        let rf_real = sk.and_then(|m| m.get(&25739)).map(|s| s.level).unwrap_or(0);
        let rf_legacy = sk.and_then(|m| m.get(&25810)).map(|s| s.level).unwrap_or(0);
        let pp = sk.and_then(|m| m.get(&25811)).map(|s| s.level).unwrap_or(0);
        let acq = sk.and_then(|m| m.get(&25812)).map(|s| s.level).unwrap_or(0);
        let ship_id = ship_id_opt
            .filter(|&sid| sid > 0)
            .or_else(|| {
                snap.characters
                    .get(&char_id)
                    .map(|c| c.active_ship_id)
                    .filter(|&sid| sid > 0)
            })
            .unwrap_or(0);
        // Only valid assembled probes actually loaded in an online launcher slot qualify;
        // unlaunched Cargo probes do not satisfy hardware launch.
        let loaded = collect_online_launcher_loaded_probes(ctx, snap, char_id, ship_id);
        (astro, rf_real, rf_legacy, pp, acq, ship_id, loaded)
    });

    let max_probes = (4 + usize::from(astrometrics_lvl)).min(MAX_ACTIVE_SCANNER_PROBES);
    if let Some(coords) = &parsed_explicit_coords {
        if coords.len() > max_probes {
            return Err(BridgeRpcError::new(
                "MaxProbesExceeded",
                format!("Astrometrics skill allows at most {max_probes} active probes"),
            ));
        }
    }

    let now_unix = ctx.now_unix();
    let launched_positions: Vec<DVec3> = {
        let mut st = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
        let same_ship = st
            .active_probe_ships
            .get(&char_id)
            .is_none_or(|&sid| sid == ship_id_for_scan);
        let meta_for_char = st
            .active_probe_entry_systems
            .get(&char_id)
            .cloned()
            .unwrap_or_default();
        let meta_by_pid: HashMap<i64, (u32, u32)> = meta_for_char
            .into_iter()
            .map(|(pid, sid, ptid)| (pid, (sid, ptid)))
            .collect();
        let mut valid = Vec::new();
        let mut keep_probes = Vec::new();
        let mut keep_meta = Vec::new();
        if same_ship {
            if let Some(launched) = st.active_probes.get(&char_id) {
                for entry in launched {
                    let (pid, pos, _, exp) = *entry;
                    if exp <= now_unix {
                        continue;
                    }
                    if let Some(&(entry_sys, ptid)) = meta_by_pid.get(&pid) {
                        if entry_sys == sys_id {
                            valid.push(DVec3::new(pos[0], pos[1], pos[2]));
                            keep_probes.push(*entry);
                            keep_meta.push((pid, entry_sys, ptid));
                        }
                    }
                }
            }
        }
        // Drop expired, cross-system, or prior-ship `LaunchProbes` state for `char_id` so
        // cached probes never replay across systems or ships.
        if keep_probes.is_empty() {
            st.active_probes.remove(&char_id);
            st.active_probe_entry_systems.remove(&char_id);
            st.active_probe_ships.remove(&char_id);
        } else {
            st.active_probes.insert(char_id, keep_probes);
            st.active_probe_entry_systems.insert(char_id, keep_meta);
        }
        valid
    };

    if loaded_probes.incompat_combat_in_core {
        return Err(BridgeRpcError::new(
            "InvalidProbeForLauncher",
            "Combat scanner probes require an Expanded Probe Launcher",
        ));
    }

    // Because `LaunchProbes` does not consume probe items out of the launcher stack, bound both
    // probe counts and per-probe `type_id`s by the ship's current live loaded launcher probes.
    let live_loaded_cap = loaded_probes.loaded_probe_type_ids.len().min(max_probes);
    let available_probe_cap = if !launched_positions.is_empty() {
        launched_positions.len().min(live_loaded_cap)
    } else {
        live_loaded_cap
    };
    if !loaded_probes.has_online_launcher || available_probe_cap == 0 {
        return Err(no_active_probes_err());
    }

    let mut probes: Vec<(DVec3, u32)> = Vec::new();
    if let Some(coords) = parsed_explicit_coords {
        if coords.len() > available_probe_cap {
            return Err(BridgeRpcError::new(
                "InsufficientProbes",
                format!(
                    "Coordinate scan requested {} probes, only {available_probe_cap} launched or loaded",
                    coords.len()
                ),
            ));
        }
        for (idx, pos) in coords.into_iter().enumerate() {
            let tid = loaded_probes
                .loaded_probe_type_ids
                .get(idx)
                .copied()
                .unwrap_or(30_013);
            probes.push((pos, tid));
        }
    }

    // Use canonical readiness + lifecycle tick so expired wormhole signatures run mirror/ball
    // cleanup rather than being hard-deleted out from under `ensure_system_signatures_and_anomalies`.
    if !system_signatures_ready(ctx, sys_id, now_unix) {
        let _ = tick_seed_and_expire_system_signatures(ctx, sys_id).await;
    }

    let balls = match ctx.systems.get_handle(sys_id) {
        Some(sys_handle) => sys_handle.list_balls().await.unwrap_or_default(),
        None => Vec::new(),
    };
    let inhibitor_positions =
        crate::services::space_destiny::space_cyno_filaments::active_scan_inhibitor_positions(
            ctx, sys_id, &balls,
        );
    if let Some(cb) = balls.iter().find(|b| b.id == ship_id_for_scan) {
        if inhibitor_positions
            .iter()
            .any(|pos| cb.position.distance(*pos) <= 30_000.0)
        {
            return Ok(PyRep::List(Vec::new()));
        }
    }

    if probes.is_empty() && !launched_positions.is_empty() {
        probes = launched_positions
            .into_iter()
            .take(available_probe_cap)
            .enumerate()
            .map(|(idx, pos)| {
                let tid = loaded_probes
                    .loaded_probe_type_ids
                    .get(idx)
                    .copied()
                    .unwrap_or(30_013);
                (pos, tid)
            })
            .collect();
    }
    if probes.is_empty() {
        let center = DVec3::new(12.0 * AU_IN_METERS, 2.5 * AU_IN_METERS, -4.0 * AU_IN_METERS);
        let d = scan_radius_meters * 0.5;
        let fallback_positions = [
            center,
            center + DVec3::new(d, 0.0, 0.0),
            center + DVec3::new(-d, 0.0, 0.0),
            center + DVec3::new(0.0, d, 0.0),
            center + DVec3::new(0.0, -d, 0.0),
            center + DVec3::new(0.0, 0.0, d),
            center + DVec3::new(0.0, 0.0, -d),
            center + DVec3::new(d * 0.5, d * 0.5, d * 0.5),
        ];
        probes = fallback_positions
            .into_iter()
            .take(available_probe_cap)
            .enumerate()
            .map(|(idx, pos)| {
                let tid = loaded_probes
                    .loaded_probe_type_ids
                    .get(idx)
                    .copied()
                    .unwrap_or(30_013);
                (pos, tid)
            })
            .collect();
    }

    // Derive each probe's sensor strength strictly from server-side SDE/dogma state using its
    // own type_id (never client RPC args or promoting Core probes when 1 Sisters is loaded).
    let scan_fit_opt = (ship_id_for_scan > 0)
        .then(|| ctx.get_or_rebuild_ship_fitting(char_id, ship_id_for_scan).ok())
        .flatten();
    let mut strength_ratio_by_tid: HashMap<u32, f64> = HashMap::new();
    for &(_, tid) in &probes {
        strength_ratio_by_tid.entry(tid).or_insert_with(|| {
            let dogma_probe_strength = eval_probe_sensor_strength_for_ship(
                &ctx.sde,
                scan_fit_opt.as_ref(),
                0,
                tid,
                astrometrics_lvl,
                real_rf_lvl,
                legacy_rf_lvl,
                &loaded_probes.mod_1136,
            );
            (dogma_probe_strength / 40.0) * (1.0 + pinpointing_lvl as f64 * 0.02)
        });
    }

    let scan_time_ms = (10_000.0
        * (1.0 - 0.05 * astrometrics_lvl as f64).max(0.5)
        * (1.0 - 0.10 * acquisition_lvl as f64).max(0.5))
    .round() as i64;
    let radius_au = scan_radius_meters / AU_IN_METERS;
    let now_ft = ctx.now_system_sim_filetime(Some(sys_id));
    let probe_entries: Vec<(i64, [f64; 3])> = probes
        .iter()
        .enumerate()
        .map(|(i, (p, _))| (900_000 + i as i64, [p.x, p.y, p.z]))
        .collect();

    let results = ctx.db.with_snapshot(|snap| -> Result<Vec<_>, BridgeRpcError> {
        let anom_ids_owned: Vec<String> = snap
            .cosmic_anomalies
            .get(&sys_id)
            .map(|l| l.iter().map(|a| a.anomaly_id.clone()).collect())
            .unwrap_or_default();
        let anom_ids: HashSet<&str> = anom_ids_owned.iter().map(String::as_str).collect();
        let Some(sigs) = snap.cosmic_signatures.get(&sys_id) else {
            return Err(BridgeRpcError {
                code: "NoSignaturesInSystem".into(),
                message: format!("No cosmic signatures initialized in solar system {sys_id}"),
                client_error: None,
            });
        };
        let mut out = Vec::new();
        for sig in sigs {
            if !sig.is_active(now_unix)
                || crate::services::fleet_social::fleet_social_scanning::is_anomaly_colliding_signature(
                    sig, &anom_ids,
                )
            {
                continue;
            }
            let sig_pos = DVec3::new(sig.position[0], sig.position[1], sig.position[2]);
            let mut probes_in_range = 0;
            let mut total_probe_contrib = 0.0;
            for &(probe_pos, probe_tid) in &probes {
                let dist = probe_pos.distance(sig_pos);
                if dist <= scan_radius_meters {
                    probes_in_range += 1;
                    let dist_factor = (1.0_f64 - (dist / scan_radius_meters)).max(0.0);
                    let effective_strength_ratio = strength_ratio_by_tid
                        .get(&probe_tid)
                        .copied()
                        .unwrap_or(1.0);
                    let probe_signal =
                        dist_factor * (1.0 / radius_au) * effective_strength_ratio;
                    total_probe_contrib += probe_signal;
                }
            }
            let coverage_mult = if probes_in_range >= 4 {
                0.50
            } else if probes_in_range >= 2 {
                0.20
            } else if probes_in_range == 1 {
                0.05
            } else {
                0.0
            };
            let signal_gain = total_probe_contrib * coverage_mult;
            let prev_strength = snap
                .character_scan_progress
                .get(&(char_id, sys_id, sig.signature_id.clone()))
                .copied()
                .unwrap_or(sig.signal_strength);
            let new_strength = (prev_strength + signal_gain).clamp(0.0, 1.0);
            let resolved = new_strength >= 1.0;
            let wh_item_id = wormhole_item_id_for_signature(sys_id, &sig.signature_id);
            out.push((
                sig.signature_id.clone(),
                sig.sig_group.clone(),
                sig.type_name.clone(),
                new_strength,
                resolved,
                sig.position,
                wh_item_id,
            ));
        }
        Ok(out)
    })?;

    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSystemScanStarted {
            start_time: now_ft,
            duration_ms: scan_time_ms,
            probes: probe_scan_started_probes_dict(&probe_entries),
        },
    );
    let rows: Vec<Vec<PyRep>> = results
        .into_iter()
        .map(|(id, grp, tname, strn, resolved, pos, wh_item_id)| {
            ctx.record_character_scan_progress(char_id, sys_id, &id, strn);
            if resolved
                && ctx.mark_signature_scanned(char_id, sys_id, wh_item_id)
                && grp.eq_ignore_ascii_case("Wormhole")
            {
                crate::quasar_gateway::isolate_side_effect(
                    "space_probe_scanning.career_wormhole",
                    || {
                        crate::services::quasar_career_goals::record_career_sub_kind(
                            ctx,
                            char_id,
                            "wormholes",
                            None,
                            1,
                        );
                    },
                );
            }
            vec![
                PyRep::String(id),
                PyRep::String(if strn >= 0.25 { grp } else { "Unknown".into() }),
                PyRep::String(if resolved {
                    tname
                } else {
                    "Unidentified Signature".into()
                }),
                PyRep::Real(strn),
                PyRep::Bool(resolved),
                if resolved { PyRep::Real(pos[0]) } else { PyRep::None },
                if resolved { PyRep::Real(pos[1]) } else { PyRep::None },
                if resolved { PyRep::Real(pos[2]) } else { PyRep::None },
            ]
        })
        .collect();
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSystemScanDone {},
    );
    Ok(PyRep::rowset(
        vec![
            "signatureID",
            "group",
            "type",
            "signalStrength",
            "resolved",
            "x",
            "y",
            "z",
        ],
        rows,
    ))
}

async fn handle_request_scans(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (char_id, caller_sys) = match resolve_probe_space_context(ctx, session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let has_any_tracked_probes = ctx.systems.has_active_tracked_probes_for_char(char_id);
    if !has_any_tracked_probes && session.ship_id.is_none() {
        let msg = "Session has no active ship";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoActiveShip",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    if !has_any_tracked_probes && bound_entry.is_none() && kwargs.is_empty() {
        match args {
            [] => return Some(Err(no_active_probes_err())),
            [PyRep::Real(_)] => return Some(Err(invalid_probe_coords_err())),
            [PyRep::Real(_), _, ..] => {
                return Some(
                    handle_coordinate_request_scans(
                        ctx,
                        char_id,
                        session.ship_id,
                        caller_sys,
                        args,
                    )
                    .await,
                );
            }
            _ => {}
        }
    }

    if let Err(e) = verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "request probe scans",
        CrossSystemScanCode::AccessDenied,
    ) {
        return Some(Err(e));
    }
    if args.len() > 2 {
        let msg = "RequestScans accepts at most 2 arguments";
        return Some(Err(BridgeRpcError::with_client_error(
            "InvalidArguments",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    if is_invalid_first_scan_arg(args) {
        return Some(Err(invalid_probe_coords_err()));
    }
    let raw_range_step_arg = match args.get(1) {
        None | Some(PyRep::None) => None,
        Some(a) => match exact_int_arg(a) {
            Some(v) => Some(v),
            None => return Some(Err(invalid_probe_coords_err())),
        },
    };
    let raw_range_step_kw = match kwargs.get("rangeStep") {
        None | Some(PyRep::None) => None,
        Some(a) => match exact_int_arg(a) {
            Some(v) => Some(v),
            None => return Some(Err(invalid_probe_coords_err())),
        },
    };
    let override_range_step = raw_range_step_arg
        .or(raw_range_step_kw)
        .map(|v| v.clamp(1, 8) as i32);
    let sys_id = caller_sys;
    if let Some(err) = ctx.systems.read_scanner_probes_for_system_with(sys_id, |probe_map| {
        let has_active_before = probe_map.values().any(|p| {
            p.probe_id > 0
                && p.owner_char_id == char_id
                && p.solar_system_id == sys_id
                && p.state > 0
        });
        if !has_active_before {
            return Some(no_active_probes_err());
        }
        if stage_probe_scan_updates(&ctx.sde, char_id, sys_id, args, override_range_step, probe_map)
            .is_none()
        {
            return Some(invalid_probe_coords_err());
        }
        None
    }) {
        return Some(Err(err));
    }

    let now_unix = ctx.now_unix();
    if has_any_tracked_probes {
        let _ = expire_overdue_probes_for_char(ctx, char_id, now_unix).await;
    }
    let has_active_in_sys = ctx.systems.read_scanner_probes_for_system_with(sys_id, |probe_map| {
        probe_map.values().any(|p| {
            p.probe_id > 0
                && p.owner_char_id == char_id
                && p.solar_system_id == sys_id
                && p.state > 0
        })
    });
    if !has_active_in_sys {
        return Some(Err(no_active_probes_err()));
    }

    let sde_for_stage = Arc::clone(&ctx.sde);
    let args_owned = args.to_vec();
    let (moved_balls, probe_types_by_id, fallback_ship_id) = match ctx
        .systems
        .try_mutate_scanner_probes_for_system_sync(sys_id, move |probe_map| {
            let Some((staged_updates, apply_bulk_step)) = stage_probe_scan_updates(
                &sde_for_stage,
                char_id,
                sys_id,
                &args_owned,
                override_range_step,
                probe_map,
            ) else {
                return None;
            };
            if let Some(step) = apply_bulk_step {
                for p in probe_map.values_mut() {
                    if p.probe_id > 0
                        && p.owner_char_id == char_id
                        && p.solar_system_id == sys_id
                        && p.state > 0
                    {
                        let base_au = probe_base_scan_range_au(&sde_for_stage, p.probe_type_id);
                        p.range_step = step;
                        p.scan_range_m = base_au * AU_IN_METERS * 2.0_f64.powi(step - 1);
                    }
                }
            }
            let mut moved = Vec::new();
            for (pid, dest_opt, range_opt) in staged_updates {
                if let Some(probe) = probe_map.get_mut(&pid) {
                    if let Some(dest) = dest_opt {
                        probe.destination = dest;
                        moved.push((pid, DVec3::from_array(dest)));
                    }
                    if let Some((step, scan_range_m)) = range_opt {
                        probe.range_step = step;
                        probe.scan_range_m = scan_range_m;
                    }
                }
            }
            let probe_types: HashMap<i64, u32> = probe_map
                .values()
                .map(|p| (p.probe_id, p.probe_type_id))
                .collect();
            let first_ship = probe_map
                .values()
                .find(|p| {
                    p.probe_id > 0
                        && p.owner_char_id == char_id
                        && p.solar_system_id == sys_id
                        && p.state > 0
                })
                .map(|p| p.ship_id);
            Some((moved, probe_types, first_ship))
        }) {
        Ok(Some(res)) => res,
        Ok(None) => return Some(Err(invalid_probe_coords_err())),
        Err(err) => return Some(Err(probe_system_unavailable_err(err))),
    };
    let sys_handle_opt = ctx.systems.get_handle(sys_id);

    let scan_ship_id_for_move = session.ship_id.or(fallback_ship_id);
    let move_fit_opt = scan_ship_id_for_move
        .filter(|&sid| sid > 0)
        .and_then(|sid| ctx.get_or_rebuild_ship_fitting(char_id, sid).ok());

    let (warp_ft, wall_warp_ft) = (ctx.now_system_sim_filetime(Some(sys_id)), ctx.now_blueos_filetime_ticks());
    let mut max_warp_ms: i64 = 0;
    let mut pending_warp_updates: Vec<(i64, i64, i32)> = Vec::new();
    if let Some(ref sys_handle) = sys_handle_opt {
        for (pid, new_pos) in moved_balls {
            if let Ok(Some((_, b))) = sys_handle.get_ball_snapshot(pid).await {
                let old_pos = b.position;
                let dist = (old_pos - new_pos).length();
                if dist > 1.0 {
                    let p_tid = probe_types_by_id.get(&pid).copied().unwrap_or(30_013);
                    let p_sde = ctx.sde.types.get(&p_tid);
                    let p_dogma = evaluate_probe_dogma_state(move_fit_opt.as_ref(), pid, p_tid, &ctx.sde);
                    let warp_au: f64 = p_dogma
                        .as_ref()
                        .and_then(|ps| {
                            let w600 = ps.get_attribute(600, &ctx.sde);
                            let w1281 = Some(ps.get_attribute(1281, &ctx.sde)).filter(|&m| m > 0.0).unwrap_or(1.0);
                            (w600 > 0.0).then_some(w600 * w1281)
                        })
                        .or_else(|| {
                            p_sde.map(|t| {
                                t.default_attributes.get(&600).copied().unwrap_or(15.0)
                                    * t.default_attributes.get(&1281).copied().unwrap_or(1.0)
                            })
                        })
                        .unwrap_or(15.0)
                        .max(1.0);
                    let max_vel = p_dogma
                        .as_ref()
                        .map(|ps| ps.get_attribute(37, &ctx.sde))
                        .filter(|&v| v > 0.0)
                        .or_else(|| p_sde.and_then(|t| t.default_attributes.get(&37).copied()))
                        .unwrap_or(3_000.0)
                        .max(500.0);
                    if dist <= 150_000.0 {
                        let move_ms = ((dist / max_vel) * 1000.0).round().clamp(200.0, 5_000.0) as i64;
                        let p_end_ft = wall_warp_ft + move_ms * 10_000;
                        max_warp_ms = max_warp_ms.max(move_ms);
                        let _ = sys_handle.set_movement_mode(pid, eve_destiny::MovementMode::GotoDirection { direction: (new_pos - old_pos).normalize_or_zero() }).await;
                        let _ = sys_handle.set_speed_fraction(pid, 1.0).await;
                        let _ = ctx.emit_typed(
                            crate::router::NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnProbeStateChanged {
                                probe_id: pid,
                                probe_state: PROBE_STATE_MOVING as i64,
                            },
                        );
                        pending_warp_updates.push((pid, p_end_ft, PROBE_STATE_MOVING));
                    } else {
                        let accel_ms = 50.0 * (dist / 1_000.0).max(1.0).ln();
                        let cruise_ms = (dist / (warp_au * AU_IN_METERS)) * 1000.0;
                        let warp_ms = (accel_ms + cruise_ms).round().clamp(500.0, 30_000.0) as i64;
                        let p_end_ft = wall_warp_ft + warp_ms * 10_000;
                        max_warp_ms = max_warp_ms.max(warp_ms);
                        let _ = sys_handle.set_movement_mode(pid, eve_destiny::MovementMode::new_warp(old_pos, new_pos, warp_au)).await;
                        let from_t = PyRep::Tuple(vec![PyRep::Real(old_pos.x), PyRep::Real(old_pos.y), PyRep::Real(old_pos.z)]);
                        let to_t = PyRep::Tuple(vec![PyRep::Real(new_pos.x), PyRep::Real(new_pos.y), PyRep::Real(new_pos.z)]);
                        let _ = ctx.emit_typed(
                            crate::router::NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnProbeStateChanged {
                                probe_id: pid,
                                probe_state: PROBE_STATE_WARPING as i64,
                            },
                        );
                        let _ = ctx.emit_typed(
                            crate::router::NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnProbeWarpStart {
                                probe_id: pid,
                                from_pos: from_t,
                                to_pos: to_t,
                                start_time: warp_ft,
                                duration: warp_ms,
                            },
                        );
                        pending_warp_updates.push((pid, p_end_ft, PROBE_STATE_WARPING));
                    }
                }
            }
        }
    }

    let active_probes: Vec<crate::router::ActiveScannerProbe> = if !pending_warp_updates.is_empty() {
        match ctx.systems.try_mutate_scanner_probes_for_system_sync(sys_id, move |probe_map| {
            for (pid, p_end_ft, p_state) in pending_warp_updates {
                if let Some(p) = probe_map.get_mut(&pid) {
                    p.warp_end_ft = Some(p_end_ft);
                    p.state = p_state;
                }
            }
            probe_map
                .values()
                .filter(|p| {
                    p.probe_id > 0
                        && p.owner_char_id == char_id
                        && p.solar_system_id == sys_id
                        && p.state > 0
                })
                .cloned()
                .collect()
        }) {
            Ok(v) => v,
            Err(err) => return Some(Err(probe_system_unavailable_err(err))),
        }
    } else {
        ctx.systems.read_scanner_probes_for_system_with(sys_id, |probe_map| {
            probe_map
                .values()
                .filter(|p| {
                    p.probe_id > 0
                        && p.owner_char_id == char_id
                        && p.solar_system_id == sys_id
                        && p.state > 0
                })
                .cloned()
                .collect()
        })
    };
    if active_probes.is_empty() {
        return Some(Err(BridgeRpcError { code: "NoActiveProbes".into(), message: "No active scanner probes in space".into(), client_error: None }));
    }
    if !system_signatures_ready(ctx, sys_id, now_unix) {
        let _ = tick_seed_and_expire_system_signatures(ctx, sys_id).await;
    }
    let balls = match sys_handle_opt.as_ref() {
        Some(sys_handle) => sys_handle.list_balls().await.unwrap_or_default(),
        None => Vec::new(),
    };
    let inhibitor_positions = crate::services::space_destiny::space_cyno_filaments::active_scan_inhibitor_positions(ctx, sys_id, &balls);
    let caller_ship_id = session.ship_id.or_else(|| active_probes.first().map(|p| p.ship_id));
    if let Some(cb) = caller_ship_id.and_then(|csid| balls.iter().find(|b| b.id == csid)) {
        if inhibitor_positions.iter().any(|pos| cb.position.distance(*pos) <= 30_000.0) {
            sync_scanner_probes_to_db(ctx);
            return Some(Ok(PyRep::List(Vec::new())));
        }
    }

    let ship_id_for_scan = active_probes.first().map(|pr| pr.ship_id).or(session.ship_id).unwrap_or(0);
    let scan_fit_opt = (ship_id_for_scan > 0)
        .then(|| ctx.get_or_rebuild_ship_fitting(char_id, ship_id_for_scan).ok())
        .flatten();
    let (
        astro_lvl,
        real_rangefinding_lvl,
        legacy_rangefinding_lvl,
        real_pinpointing_lvl,
        legacy_pinpointing_lvl,
        fitted_scan_mods_1136,
    ) = ctx.db.with_snapshot(|snap| {
        let sk = snap.skills.get(&char_id);
        let a = sk.and_then(|m| m.get(&3412)).map(|s| s.level).unwrap_or(0);
        let rf_real = sk.and_then(|m| m.get(&25739)).map(|s| s.level).unwrap_or(0);
        let rf_legacy = sk.and_then(|m| m.get(&25810)).map(|s| s.level).unwrap_or(0);
        let pp_real = sk.and_then(|m| m.get(&25810)).map(|s| s.level).unwrap_or(0);
        let pp_legacy = sk.and_then(|m| m.get(&25811)).map(|s| s.level).unwrap_or(0);
        let mod_bonuses: Vec<(i64, f64)> = snap
            .items
            .values()
            .filter(|i| {
                i.location_id == ship_id_for_scan
                    && crate::domain::fitting::is_ship_fitting_slot_flag(i.flag)
                    && snap.module_online_states.get(&i.item_id).copied().unwrap_or(true)
            })
            .filter_map(|i| {
                let b = ctx.sde.types.get(&i.type_id)?.default_attributes.get(&1136).copied()?;
                Some((i.item_id, b))
            })
            .collect();
        (a, rf_real, rf_legacy, pp_real, pp_legacy, mod_bonuses)
    });
    let eff_pp_lvl = if real_pinpointing_lvl > 0 {
        real_pinpointing_lvl
    } else {
        legacy_pinpointing_lvl
    };
    let eval_probe_sensor_and_dev =
        |probe: &crate::router::ActiveScannerProbe, range_au: f64, base_au: f64| -> (f64, f64) {
            let sde_base_dev = probe_base_max_deviation_au(&ctx.sde, probe.probe_type_id);
            let sensor = eval_probe_sensor_strength_for_ship(
                &ctx.sde,
                scan_fit_opt.as_ref(),
                probe.probe_id,
                probe.probe_type_id,
                astro_lvl,
                real_rangefinding_lvl,
                legacy_rangefinding_lvl,
                &fitted_scan_mods_1136,
            );
            if let Some(p_state) = evaluate_probe_dogma_state(
                scan_fit_opt.as_ref(),
                probe.probe_id,
                probe.probe_type_id,
                &ctx.sde,
            ) {
                let dev_au = if p_state.base_attributes.contains_key(&1372)
                    || p_state.modifiers.iter().any(|m| m.target_attribute_id == 1372)
                {
                    let mut d = p_state.get_attribute(1372, &ctx.sde);
                    let has_3412_dev = p_state
                        .modifiers
                        .iter()
                        .any(|m| m.source_item_id == 3412 && m.target_attribute_id == 1372);
                    if !has_3412_dev && astro_lvl > 0 {
                        d *= 1.0 - 0.05 * (astro_lvl.min(5) as f64);
                    }
                    let has_25810_dev = p_state
                        .modifiers
                        .iter()
                        .any(|m| m.source_item_id == 25810 && m.target_attribute_id == 1372);
                    if !has_25810_dev && real_pinpointing_lvl == 0 && legacy_pinpointing_lvl > 0 {
                        d *= 1.0 - 0.05 * (legacy_pinpointing_lvl.min(5) as f64);
                    }
                    d * (range_au / base_au.max(0.01))
                } else {
                    compute_probe_max_deviation_au(
                        sde_base_dev,
                        range_au,
                        base_au,
                        astro_lvl,
                        eff_pp_lvl,
                    )
                };
                return (sensor, dev_au);
            }
            (
                sensor,
                compute_probe_max_deviation_au(sde_base_dev, range_au, base_au, astro_lvl, eff_pp_lvl),
            )
        };

    let first_probe = &active_probes[0];
    let lead_base_range_au = probe_base_scan_range_au(&ctx.sde, first_probe.probe_type_id);
    let lead_base_dev_au = probe_base_max_deviation_au(&ctx.sde, first_probe.probe_type_id);
    let lead_range_au = lead_base_range_au * 2.0_f64.powi(first_probe.range_step - 1);
    let (_, lead_max_dev_au) = eval_probe_sensor_and_dev(first_probe, lead_range_au, lead_base_range_au);
    let lead_max_dev_m = lead_max_dev_au * AU_IN_METERS;

    let scan_results = ctx.db.with_snapshot(|snap| {
        let mut out = Vec::new();
        let anom_ids: std::collections::HashSet<&str> = snap
            .cosmic_anomalies
            .get(&sys_id)
            .map(|list| list.iter().map(|a| a.anomaly_id.as_str()).collect())
            .unwrap_or_default();
        if let Some(sigs) = snap.cosmic_signatures.get(&sys_id) {
            for sig in sigs {
                if !sig.is_active(now_unix)
                    || crate::services::fleet_social::fleet_social_scanning::is_anomaly_colliding_signature(
                        sig,
                        &anom_ids,
                    )
                {
                    continue;
                }
                let (diff_level, req_min_strength) = signature_difficulty_level_and_min_strength(&ctx.sde, sys_id, sig);
                let sig_pos = DVec3::from_array(sig.position);
                let mut covering_probes = 0usize;
                let mut sum_probe_strength = 0.0;
                let mut sum_covering_dev_au = 0.0;
                let mut sum_covering_range_au = 0.0;

                for probe in &active_probes {
                    let p_pos = DVec3::from_array(probe.destination);
                    let dist = p_pos.distance(sig_pos);
                    let base_au = probe_base_scan_range_au(&ctx.sde, probe.probe_type_id);
                    let radius = probe.scan_range_m.max(base_au * AU_IN_METERS);
                    if dist <= radius {
                        covering_probes += 1;
                        let step_factor = 0.5_f64.powi(probe.range_step - 1);
                        let inner_r = 0.5 * radius;
                        let dist_factor = if dist <= inner_r {
                            1.0
                        } else {
                            (-((dist - inner_r) / inner_r).powi(2)).exp()
                        };
                        let p_range_au = base_au * 2.0_f64.powi(probe.range_step - 1);
                        let (dogma_sensor, dogma_dev_au) =
                            eval_probe_sensor_and_dev(probe, p_range_au, base_au);
                        let eff_probe_sensor = dogma_sensor * step_factor * dist_factor;
                        sum_probe_strength += eff_probe_sensor;
                        sum_covering_dev_au += dogma_dev_au;
                        sum_covering_range_au += p_range_au;
                    }
                }

                // DERIVED: 8-probe formation normalization factor (0.20 per covering probe; 5 covering probes = 1.0x single-probe strength, 8 probes = 1.6x).
                let formation_probe_strength = sum_probe_strength * 0.20;
                let (sig_max_dev_au, sig_range_au) = if covering_probes > 0 {
                    (sum_covering_dev_au / covering_probes as f64, sum_covering_range_au / covering_probes as f64)
                } else {
                    (lead_max_dev_au, lead_range_au)
                };
                let trilateration_cap: f64 = match covering_probes {
                    0 => 0.0,
                    1 => 0.24,
                    2 => 0.49,
                    3 => 0.74,
                    _ => 1.0,
                };
                let strength_cap = if formation_probe_strength + 1e-6 < req_min_strength {
                    (formation_probe_strength / req_min_strength).min(0.99)
                } else {
                    1.0
                };
                let effective_cap = trilateration_cap.min(strength_cap);
                let raw_strength = (formation_probe_strength / req_min_strength).min(effective_cap);
                let mut scanned_sig = sig.clone();
                scanned_sig.signal_strength = raw_strength.clamp(0.0, effective_cap);
                let resolved = scanned_sig.signal_strength >= 1.0;
                let wh_item_id = wormhole_item_id_for_signature(sys_id, &scanned_sig.signature_id);
                out.push((scanned_sig, wh_item_id, covering_probes, resolved, diff_level, req_min_strength, formation_probe_strength, sig_max_dev_au, sig_range_au));
            }
        }
        out
    });

    let mut rows = Vec::new();
    for (sig, wh_item_id, covering_probes, resolved, diff_level, req_min_strength, formation_strength, sig_max_dev_au, sig_range_au) in scan_results {
        ctx.record_character_scan_progress(char_id, sys_id, &sig.signature_id, sig.signal_strength);
        if resolved && ctx.mark_signature_scanned(char_id, sys_id, wh_item_id)
            && sig.sig_group.eq_ignore_ascii_case("Wormhole")
        {
            crate::quasar_gateway::isolate_side_effect("space_probe_scanning.career_wormhole", || {
                crate::services::quasar_career_goals::record_career_sub_kind(
                    ctx,
                    char_id,
                    "wormholes",
                    None,
                    1,
                );
            });
        }
        let sig_max_dev_m = sig_max_dev_au * AU_IN_METERS;
        let show_group = sig.signal_strength >= 0.25;
        let show_name = sig.signal_strength >= 0.75;
        let mut kv = vec![
            ("id", PyRep::String(sig.signature_id.clone())),
            ("signatureID", PyRep::String(sig.signature_id.clone())),
            ("itemID", PyRep::Integer(wh_item_id)),
            ("targetID", PyRep::Integer(wh_item_id)),
            ("targetClass", PyRep::String("CosmicSignature".into())),
            ("scanGroupID", PyRep::Integer(3)),
            ("groupID", PyRep::Integer(502)),
            ("strengthAttributeID", PyRep::Integer(1908)),
            ("group", PyRep::String(if show_group { sig.sig_group.clone() } else { "Unknown".into() })),
            ("groupName", if show_group { PyRep::String(sig.sig_group.clone()) } else { PyRep::None }),
            ("type", PyRep::String(if show_name { sig.type_name.clone() } else { "Unidentified Signature".into() })),
            ("siteName", if show_name { PyRep::String(sig.type_name.clone()) } else { PyRep::None }),
            ("signalStrength", PyRep::Real(sig.signal_strength)),
            ("certainty", PyRep::Real(sig.signal_strength)),
            ("warpable", PyRep::Bool(resolved)),
            ("deviation", PyRep::Real(if resolved { 0.0 } else { (1.0 - sig.signal_strength) * sig_max_dev_m })),
            ("maxDeviation", PyRep::Real(sig_max_dev_m)),
            ("maxDeviationAU", PyRep::Real(sig_max_dev_au)),
            ("scanRangeAU", PyRep::Real(sig_range_au)),
            ("baseScanRangeAU", PyRep::Real(lead_base_range_au)),
            ("baseDeviationAU", PyRep::Real(lead_base_dev_au)),
            ("coveringProbes", PyRep::Integer(covering_probes as i64)),
            ("resolved", PyRep::Bool(resolved)),
            ("x", if resolved { PyRep::Real(sig.position[0]) } else { PyRep::None }),
            ("y", if resolved { PyRep::Real(sig.position[1]) } else { PyRep::None }),
            ("z", if resolved { PyRep::Real(sig.position[2]) } else { PyRep::None }),
        ];
        if show_name {
            kv.extend([
                ("difficultyLevel", PyRep::Integer(diff_level as i64)),
                ("requiredProbeStrength", PyRep::Real(req_min_strength)),
                ("formationProbeStrength", PyRep::Real(formation_strength)),
            ]);
        }
        if resolved {
            let (mass_stage, wh_size, life_stage, wh_age, is_collapsed) = compute_wormhole_stages_with_sde(&sig, now_unix, Some(&ctx.sde));
            let buckets = derive_wormhole_buckets(&sig, now_unix, &ctx.sde);
            kv.extend([
                ("typeID", sig.wormhole_type_id.map(|t| PyRep::Integer(t as i64)).unwrap_or(PyRep::None)),
                ("massStage", PyRep::String(mass_stage.into())),
                ("wormholeSize", PyRep::Real(wh_size)),
                ("lifetimeStage", PyRep::String(life_stage.into())),
                ("wormholeAge", PyRep::Integer(wh_age)),
                ("lifetimeDescription", PyRep::String(buckets.lifetime_description.into())),
                ("massStabilityDescription", PyRep::String(buckets.mass_stability_description.into())),
                ("collapsed", PyRep::Bool(is_collapsed)),
            ]);
            if sig.sig_group == "Wormhole" && super::super::is_pochven_wormhole(&ctx.sde, &sig) {
                let (wh_pos, guard_ids) = super::super::open_pochven_wormhole_and_spawn_guards(ctx, sys_id, &sig, wh_item_id).await;
                kv.extend([
                    ("isDeadspace", PyRep::Bool(false)),
                    ("wormholeOffsetMeters", PyRep::Real(30_000.0)),
                    ("wormholePosition", PyRep::Tuple(vec![PyRep::Real(wh_pos.x), PyRep::Real(wh_pos.y), PyRep::Real(wh_pos.z)])),
                    ("guardNpcBallIDs", PyRep::List(guard_ids.into_iter().map(PyRep::Integer).collect())),
                ]);
            }
        }
        rows.push(PyRep::keyval(kv));
    }

    crate::services::mobile_deployables_ext::sync_system_deployables(ctx, sys_id).await;
    let scan_inhibitors = crate::services::mobile_deployables_ext::active_scan_inhibitor_positions(ctx, sys_id);
    if !scan_inhibitors.is_empty() && session.station_id.is_none() && session.structure_id.is_none() {
        if let (Some(sid), Some(sys_handle)) = (session.ship_id, sys_handle_opt.as_ref()) {
            if let Some(cpos) = sys_handle.get_ball_position_sync(sid) {
                if crate::services::mobile_deployables_ext::is_pos_scan_inhibited(&scan_inhibitors, cpos) {
                    sync_scanner_probes_to_db(ctx);
                    return Some(Ok(PyRep::List(Vec::new())));
                }
            }
        }
    }

    // parity: feat:scanning.probe-target-classes
    let combat_probes: Vec<&crate::router::ActiveScannerProbe> = active_probes
        .iter()
        .filter(|p| is_combat_scanner_probe(&ctx.sde, p.probe_type_id))
        .collect();
    if !combat_probes.is_empty() {
        let caller_ship = session.ship_id;
        for ball in balls {
            if Some(ball.id) == caller_ship {
                continue;
            }
            let Some(type_rec) = ctx.sde.types.get(&ball.type_id) else { continue };
            let category_id = type_rec.category_id;
            if matches!(category_id, 6 | 18 | 87)
                && inhibitor_positions
                    .iter()
                    .any(|pos| ball.position.distance(*pos) <= 30_000.0)
            {
                continue;
            }
            let Some(type_rec) = ctx.sde.types.get(&ball.type_id) else { continue };
            let group_id = type_rec.group_id;
            let category_id = type_rec.category_id;
            if group_id != 1275
                && matches!(category_id, 6 | 18 | 87)
                && crate::services::mobile_deployables_ext::is_pos_scan_inhibited(&scan_inhibitors, ball.position)
            {
                continue;
            }
            if group_id == 479
                || group_id == 186
                || matches!(group_id, 12 | 306 | 340 | 448 | 649)
                || type_rec.name.contains("Container")
                || type_rec.name.contains("Wreck")
            {
                continue;
            }
            if let Some(sys_handle) = sys_handle_opt.as_ref() {
                if let Ok(Some(cs)) = sys_handle.get_combat_state(ball.id).await {
                    if cs.is_cloaked {
                        continue;
                    }
                }
            }
            let target_class = if category_id == 6 {
                "Ship"
            } else if matches!(category_id, 18 | 87) {
                "Drone"
            } else if matches!(ball.type_id, 47_458 | 47_833 | 47_834) || group_id == 1991 {
                "AbyssalTrace"
            } else if matches!(category_id, 65 | 23 | 22) || ctx.db.with_snapshot(|s| s.structures.contains_key(&ball.id)) {
                "Structure"
            } else {
                continue;
            };

            let mut covering = 0usize;
            let mut total_s = 0.0;
            for probe in &combat_probes {
                let p_pos = DVec3::from_array(probe.destination);
                let dist = p_pos.distance(ball.position);
                let base_au = probe_base_scan_range_au(&ctx.sde, probe.probe_type_id);
                let radius = probe.scan_range_m.max(base_au * AU_IN_METERS);
                if dist <= radius {
                    covering += 1;
                    let step_factor = 0.5_f64.powi(probe.range_step - 1);
                    let dist_factor = (-(dist / radius).powi(2)).exp();
                    let p_range_au = base_au * 2.0_f64.powi(probe.range_step - 1);
                    let (dogma_sensor, _) = eval_probe_sensor_and_dev(probe, p_range_au, base_au);
                    let sde_sensor = probe_base_sensor_strength(&ctx.sde, probe.probe_type_id).max(1e-6);
                    let custom_scale = if probe.base_sensor_strength > 0.0 {
                        probe.base_sensor_strength / sde_sensor
                    } else {
                        1.0
                    };
                    total_s += dogma_sensor * custom_scale * step_factor * dist_factor * 2.0;
                }
            }
            if covering == 0 {
                continue;
            }
            let cap = match covering {
                1 => 0.24,
                2 => 0.49,
                3 => 0.74,
                _ => 1.0,
            };
            let sig_str = (total_s / 25.0).clamp(0.0, cap);
            let resolved = sig_str >= 1.0;
            let show_group = sig_str >= 0.25;
            let show_name = sig_str >= 0.75;
            let cmb_id = format!("CMB-{}", ball.id);
            let cmb_scan_group_id = match target_class {
                "Ship" => 4,
                "Structure" => 5,
                "Drone" => 6,
                "AbyssalTrace" => 14,
                _ => 3,
            };
            let mut cmb_kv = vec![
                ("id", PyRep::String(cmb_id.clone())),
                ("signatureID", PyRep::String(cmb_id)),
                ("itemID", PyRep::Integer(ball.id)),
                ("targetID", PyRep::Integer(ball.id)),
                ("targetClass", PyRep::String(if show_group { target_class.into() } else { "Unknown".into() })),
                ("scanGroupID", PyRep::Integer(cmb_scan_group_id)),
                ("group", PyRep::String(if show_group { target_class.into() } else { "Unknown".into() })),
                ("type", PyRep::String(if show_name { type_rec.name.clone() } else { "Unidentified Target".into() })),
                ("signalStrength", PyRep::Real(sig_str)),
                ("certainty", PyRep::Real(sig_str)),
                ("warpable", PyRep::Bool(resolved)),
                ("deviation", PyRep::Real(if resolved { 0.0 } else { (1.0 - sig_str) * lead_max_dev_m })),
                ("maxDeviation", PyRep::Real(lead_max_dev_m)),
                ("maxDeviationAU", PyRep::Real(lead_max_dev_au)),
                ("coveringProbes", PyRep::Integer(covering as i64)),
                ("resolved", PyRep::Bool(resolved)),
                ("x", if resolved { PyRep::Real(ball.position.x) } else { PyRep::None }),
                ("y", if resolved { PyRep::Real(ball.position.y) } else { PyRep::None }),
                ("z", if resolved { PyRep::Real(ball.position.z) } else { PyRep::None }),
            ];
            if show_group {
                cmb_kv.extend([
                    ("groupID", PyRep::Integer(group_id as i64)),
                    ("categoryID", PyRep::Integer(category_id as i64)),
                ]);
            }
            if show_name {
                cmb_kv.push(("typeID", PyRep::Integer(ball.type_id as i64)));
            }
            rows.push(PyRep::keyval(cmb_kv));
        }
    }

    let scan_probe_ids: Vec<PyRep> = active_probes.iter().map(|p| PyRep::Integer(p.probe_id)).collect();
    let scan_probe_positions: Vec<(i64, [f64; 3])> = active_probes.iter().map(|p| (p.probe_id, p.destination)).collect();
    let idle_probes: Vec<PyRep> = active_probes.iter().map(|p| PyRep::keyval([("probeID", PyRep::Integer(p.probe_id)), ("destination", PyRep::Tuple(vec![PyRep::Real(p.destination[0]), PyRep::Real(p.destination[1]), PyRep::Real(p.destination[2])]))])).collect();
    let scan_ms = ctx.db.with_snapshot(|s| {
        let sk = s.skills.get(&char_id);
        let a_lvl = sk.and_then(|m| m.get(&3412)).map(|x| x.level.min(5)).unwrap_or(0) as f64;
        let acq_lvl = sk.and_then(|m| m.get(&25811)).map(|x| x.level.min(5)).unwrap_or(0) as f64;
        let base_ms = 10_000.0_f64;
        let ship_id = caller_ship_id.unwrap_or(0);
        let mod_mult: f64 = s.items.values().filter(|i| {
            i.location_id == ship_id && crate::domain::fitting::is_ship_fitting_slot_flag(i.flag) && s.module_online_states.get(&i.item_id).copied().unwrap_or(true)
        }).filter_map(|i| ctx.sde.types.get(&i.type_id)?.default_attributes.get(&1906).copied()).fold(1.0, |acc, pct| acc * (1.0 + pct / 100.0).clamp(0.5, 1.5));
        (base_ms * (1.0 - 0.05 * a_lvl) * (1.0 - 0.10 * acq_lvl) * mod_mult).round().clamp(1_500.0, 20_000.0) as i64
    });
    let scan_end_ft = wall_warp_ft + (max_warp_ms + scan_ms) * 10_000;
    if max_warp_ms == 0 {
        let scan_ids: Vec<i64> = active_probes.iter().map(|p| p.probe_id).collect();
        if let Err(err) = ctx.systems.try_mutate_scanner_probes_for_system_sync(sys_id, move |pm| {
            for pid in scan_ids {
                if let Some(mp) = pm.get_mut(&pid) {
                    mp.state = PROBE_STATE_SCANNING;
                }
            }
        }) {
            return Some(Err(probe_system_unavailable_err(err)));
        }
        for p in &active_probes {
            let _ = ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnProbeStateChanged {
                    probe_id: p.probe_id,
                    probe_state: PROBE_STATE_SCANNING as i64,
                },
            );
        }
    }
    sync_scanner_probes_to_db(ctx);
    let _ = ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSystemScanStarted {
            start_time: warp_ft.saturating_add_ms(max_warp_ms.max(0) as u64),
            duration_ms: scan_ms,
            probes: probe_scan_started_probes_dict(&scan_probe_positions),
        },
    );
    let p_ids: Vec<i64> = active_probes.iter().map(|p| p.probe_id).collect();
    let scan_ctx = ctx.db.with_mut_snapshot(|snap| {
        let ch_st = char_space_session_state(snap, char_id);
        let ctx_rec = ActiveProbeScanContext {
            probe_ids: p_ids.clone(),
            sys_id,
            ship_id: caller_ship_id
                .or_else(|| ch_st.as_ref().map(|s| s.active_ship_id))
                .unwrap_or(0),
            system_epoch: ch_st.as_ref().map(|s| s.system_epoch).unwrap_or(0),
            online_session_id: ch_st.and_then(|s| s.online_session_id),
            rpc_session_id: session.session_id,
        };
        snap.fleet_and_social_ops.pending_probe_scans.push((
            char_id,
            p_ids,
            scan_probe_ids,
            rows.clone(),
            idle_probes,
            scan_end_ft,
        ));
        ctx_rec
    });
    record_active_probe_scan_context(ctx, char_id, scan_ctx);
    ctx.persist_server_runtime_to_db();
    Some(Ok(PyRep::List(rows)))
}

async fn handle_recover_probes(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (char_id, caller_sys) = match resolve_probe_space_context(ctx, session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "recover probes",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let sys_id = bound_sys.unwrap_or(caller_sys);

    if args.len() > 1 {
        let msg = "RecoverProbes accepts at most 1 argument";
        return Some(Err(BridgeRpcError::with_client_error(
            "InvalidArguments",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let mut target_probe_ids: Vec<i64> = Vec::new();
    let mut explicit_empty_list = false;
    match args.first() {
        None | Some(PyRep::None) => {}
        Some(PyRep::List(list) | PyRep::Tuple(list)) => {
            for item in list {
                let Some(pid) = exact_int_arg(item).filter(|&v| v > 0) else {
                    let msg = "Invalid probe ID in RecoverProbes list";
                    return Some(Err(BridgeRpcError::with_client_error(
                        "InvalidArguments",
                        msg,
                        eve_proto::ClientError::CustomInfo(msg.into()),
                    )));
                };
                target_probe_ids.push(pid);
            }
            if list.is_empty() {
                explicit_empty_list = true;
            } else if let Some(not_found_pid) = target_probe_ids.iter().copied().find(|&pid| {
                ctx.systems.get_scanner_probe(pid).is_some_and(|p| {
                    p.owner_char_id != char_id || p.solar_system_id != sys_id || p.state <= 0
                })
            }) {
                let msg = format!("Scanner probe {not_found_pid} not found");
                return Some(Err(BridgeRpcError::with_client_error(
                    "ProbeNotFound",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                )));
            }
        }
        Some(other) => {
            let Some(pid) = exact_int_arg(other).filter(|&v| v > 0) else {
                let msg = "Invalid probe ID argument for RecoverProbes";
                return Some(Err(BridgeRpcError::with_client_error(
                    "InvalidArguments",
                    msg,
                    eve_proto::ClientError::CustomInfo(msg.into()),
                )));
            };
            let found_owned = ctx.systems.read_scanner_probes_for_system_with(sys_id, |map| {
                map.get(&pid)
                    .is_some_and(|p| p.owner_char_id == char_id && p.solar_system_id == sys_id && p.state > 0)
            });
            if !found_owned {
                let msg = format!("Scanner probe {pid} not found");
                return Some(Err(BridgeRpcError::with_client_error(
                    "ProbeNotFound",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                )));
            }
            target_probe_ids.push(pid);
        }
    }

    let now_unix = ctx.now_unix();
    if !explicit_empty_list {
        let _ = expire_overdue_probes_for_char(ctx, char_id, now_unix).await;
    }

    let candidate_probes: Vec<crate::router::ActiveScannerProbe> = if explicit_empty_list {
        Vec::new()
    } else {
        let target_ids = target_probe_ids.clone();
        match ctx.systems.try_mutate_scanner_probes_for_system_sync(sys_id, move |map| {
            let mut ids: Vec<i64> = map
                .values()
                .filter(|p| {
                    p.probe_id > 0
                        && p.owner_char_id == char_id
                        && p.solar_system_id == sys_id
                        && p.state > 0
                        && (target_ids.is_empty() || target_ids.contains(&p.probe_id))
                })
                .map(|p| p.probe_id)
                .collect();
            // Sort probe IDs before removal so recovery order, notifications, and clip/cargo placement are deterministic across HashMap bucket layouts.
            ids.sort_unstable();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        }) {
            Ok(v) => v,
            Err(err) => return Some(Err(probe_system_unavailable_err(err))),
        }
    };

    let ship_id_opt = session.ship_id.or_else(|| candidate_probes.first().map(|p| p.ship_id));
    let ship_cargo_cap = ship_id_opt
        .and_then(|sid| {
            ctx.get_or_rebuild_ship_fitting(char_id, sid)
                .ok()
                .map(|fs| fs.ship.get_attribute(eve_sde::attr_ids::CAPACITY, &ctx.sde))
                .filter(|&c| c > 0.0)
                .or_else(|| ctx.db.with_snapshot(|s| s.items.get(&sid).and_then(|it| ctx.sde.types.get(&it.type_id).map(|t| t.capacity))))
        })
        .unwrap_or(400.0);

    let (recovered_probes, unrecovered_probes, item_diffs) = if !candidate_probes.is_empty() {
        ctx.db.with_mut_snapshot(|snap| {
            let (mut rec, mut unrec) = (Vec::new(), Vec::new());
            let mut touched_pre: HashMap<i64, Option<eve_db::InventoryItemRecord>> = HashMap::new();
            let mut add_stack = |items: &mut eve_db::IndexedItemTable, next_id: &mut i64, ship_id: i64, flag: InventoryFlag, p_type_id: u32, qty: i32, exclude_id: i64| {
                let existing_id = items
                    .values()
                    .find(|i| i.owner_id == char_id && i.location_id == ship_id && i.flag == flag && i.item_id != exclude_id && i.type_id == p_type_id)
                    .map(|i| i.item_id);
                if let Some(st) = existing_id.and_then(|id| items.get_mut(&id)) {
                    touched_pre.entry(st.item_id).or_insert_with(|| Some(st.clone()));
                    st.quantity += qty;
                    st.version += 1;
                } else {
                    *next_id += 1;
                    let new_id = *next_id;
                    touched_pre.insert(new_id, None);
                    items.insert(new_id, eve_db::InventoryItemRecord {
                        item_id: new_id, type_id: p_type_id, owner_id: char_id, location_id: ship_id,
                        flag, quantity: qty, singleton: false, version: 1, ..Default::default()
                    });
                }
            };
            let mut used_cargo_vol: f64 = ship_id_opt.map(|ship_id| {
                snap.items.values()
                    .filter(|i| i.location_id == ship_id && i.flag == InventoryFlag::Cargo)
                    .map(|i| ctx.sde.types.get(&i.type_id).map(|t| t.volume).unwrap_or(0.1) * (i.quantity.max(1) as f64))
                    .sum()
            }).unwrap_or(0.0);
            for p in candidate_probes {
                let (p_type_id, ship_id, launcher_id) = (p.probe_type_id, ship_id_opt.unwrap_or(p.ship_id), p.launcher_module_id);
                let mut placed_in_launcher = false;
                if let Some(li) = snap
                    .items
                    .get(&launcher_id)
                    .cloned()
                    .filter(|i| i.location_id == ship_id && classify_slot_flag(i.flag as u16) == SlotKind::High)
                {
                    let cur_clip: i32 = snap.items.values()
                        .filter(|i| i.owner_id == char_id && i.location_id == ship_id && i.flag == li.flag && i.item_id != launcher_id)
                        .map(|i| i.quantity)
                        .sum();
                    let matching_clip = snap.items.values()
                        .any(|i| i.owner_id == char_id && i.location_id == ship_id && i.flag == li.flag && i.item_id != launcher_id && i.type_id == p_type_id);
                    if cur_clip == 0 || (cur_clip < 8 && matching_clip) {
                        add_stack(&mut snap.items, &mut snap.next_entity_id, ship_id, li.flag, p_type_id, 1, launcher_id);
                        placed_in_launcher = true;
                    }
                }
                if placed_in_launcher {
                    rec.push(p);
                } else {
                    let probe_vol = ctx.sde.types.get(&p_type_id).map(|t| t.volume).filter(|&v| v > 0.0).unwrap_or(0.1);
                    if ship_cargo_cap <= 0.0 || used_cargo_vol + probe_vol <= ship_cargo_cap + 1e-6 {
                        add_stack(&mut snap.items, &mut snap.next_entity_id, ship_id, InventoryFlag::Cargo, p_type_id, 1, 0);
                        used_cargo_vol += probe_vol;
                        rec.push(p);
                    } else {
                        unrec.push(p);
                    }
                }
            }
            let mut diffs: Vec<(Option<eve_db::InventoryItemRecord>, eve_db::InventoryItemRecord)> = touched_pre
                .into_iter()
                .filter_map(|(iid, pre_opt)| snap.items.get(&iid).cloned().map(|post| (pre_opt, post)))
                .collect();
            diffs.sort_by_key(|(_, post)| post.item_id);
            (rec, unrec, diffs)
        })
    } else {
        (Vec::new(), Vec::new(), Vec::new())
    };
    let mut recovered_into_launcher = false;
    if let Some(sid) = ship_id_opt {
        if !recovered_probes.is_empty() {
            ctx.invalidate_ship_fitting(sid);
        }
    }
    for (pre_opt, post) in &item_diffs {
        if crate::domain::fitting::is_ship_module_or_subsystem_slot_flag(post.flag)
            && post.quantity > 0
            && ctx.sde.types.get(&post.type_id).is_some_and(|t| t.category_id == 8)
        {
            if let Some(pre) = pre_opt {
                crate::services::inventory_fitting::fitting_module_cycles::emit_charge_sublocation_quantity_change(
                    ctx,
                    char_id,
                    post.location_id,
                    post.flag,
                    post.type_id,
                    pre.quantity,
                    post.quantity,
                );
            } else {
                crate::services::inventory_fitting::fitting_module_cycles::emit_godma_charge_sublocation_prime(
                    ctx,
                    char_id,
                    post.location_id,
                    post,
                );
                crate::services::inventory_fitting::fitting_module_cycles::emit_charge_sublocation_quantity_change(
                    ctx,
                    char_id,
                    post.location_id,
                    post.flag,
                    post.type_id,
                    0,
                    post.quantity,
                );
                recovered_into_launcher = true;
            }
        }
    }
    if recovered_into_launcher {
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnChargeLoadedToModule {},
        );
    }

    if !unrecovered_probes.is_empty() {
        ctx.systems
            .reinsert_scanner_probes_by_system_sync(unrecovered_probes);
    }
    if !recovered_probes.is_empty() {
        let recovered_ids: Vec<i64> = recovered_probes.iter().map(|p| p.probe_id).collect();
        prune_probe_ids_from_pending_scans(ctx, char_id, &recovered_ids);
        sync_scanner_probes_to_db(ctx);
    }
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        for p in &recovered_probes {
            let _ = sys_handle.remove_ball(p.probe_id).await;
        }
    }

    let rec_ids: Vec<PyRep> = recovered_probes.iter().map(|p| PyRep::Integer(p.probe_id)).collect();
    for p in &recovered_probes {
        let _ = ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnProbeStateChanged {
                probe_id: p.probe_id,
                probe_state: PROBE_STATE_RETURNING as i64,
            },
        );
    }
    if !recovered_probes.is_empty() {
        let idle_kvs: Vec<PyRep> = recovered_probes.iter().map(|p| PyRep::keyval([("probeID", PyRep::Integer(p.probe_id)), ("destination", PyRep::Tuple(vec![PyRep::Real(p.destination[0]), PyRep::Real(p.destination[1]), PyRep::Real(p.destination[2])]))])).collect();
        let _ = ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnProbesIdle { probes: idle_kvs },
        );
    }
    Some(Ok(PyRep::List(rec_ids)))
}

fn default_probe_scan_bonuses() -> PyRep {
    PyRep::Dict(vec![
        (
            PyRep::String("strength".into()),
            PyRep::Dict(vec![
                (PyRep::String("modules".into()), PyRep::Real(0.0)),
                (PyRep::String("ship".into()), PyRep::Real(0.0)),
            ]),
        ),
        (
            PyRep::String("deviation".into()),
            PyRep::Dict(vec![
                (PyRep::String("modules".into()), PyRep::Real(0.0)),
                (PyRep::String("ship".into()), PyRep::Real(0.0)),
            ]),
        ),
    ])
}

fn build_probe_kv(probe: &crate::router::ActiveScannerProbe, expiry_ft: i64, scan_bonuses: &PyRep) -> PyRep {
    let pos_tuple = PyRep::Tuple(vec![
        PyRep::Real(probe.position[0]),
        PyRep::Real(probe.position[1]),
        PyRep::Real(probe.position[2]),
    ]);
    let dest_tuple = PyRep::Tuple(vec![
        PyRep::Real(probe.destination[0]),
        PyRep::Real(probe.destination[1]),
        PyRep::Real(probe.destination[2]),
    ]);
    PyRep::keyval([
        ("probeID", PyRep::Integer(probe.probe_id)),
        ("typeID", PyRep::Integer(probe.probe_type_id as i64)),
        ("scanRange", PyRep::Real(probe.scan_range_m)),
        ("expiry", PyRep::Integer(expiry_ft)),
        ("pos", pos_tuple),
        ("destination", dest_tuple),
        ("state", PyRep::Integer(i64::from(probe.state))),
        ("scanBonuses", scan_bonuses.clone()),
    ])
}

/// Emits `OnNewProbe` strictly before `OnProbeStateChanged` so V24.02 `scanSvc.probeTracker.AddProbe`
/// populates `probeData` before `UpdateProbeState` processes the state transition (GH #1121).
fn emit_probe_registered(ctx: &ServerContext, char_id: i64, probe_id: i64, probe_kv: PyRep, state: i32) {
    let _ = ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnNewProbe { probe: probe_kv },
    );
    let _ = ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnProbeStateChanged {
            probe_id,
            probe_state: i64::from(state),
        },
    );
}

async fn handle_reconnect_probes(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (char_id, caller_sys) = match resolve_probe_space_context(ctx, session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "reconnect lost probes",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if !(args.is_empty() || matches!(args, [PyRep::None])) {
        let msg = "ReconnectToLostProbes does not accept arguments";
        return Some(Err(BridgeRpcError::with_client_error(
            "InvalidArguments",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    // Unbound or synthetic `object_id <= 0` calls fall back to the caller's active solar system.
    let sys_id = bound_sys.unwrap_or(caller_sys);
    let now_unix = ctx.now_unix();
    let (auto_returned, expired_lost) = expire_overdue_probes_for_char(ctx, char_id, now_unix).await;
    let ship_id = session.ship_id.unwrap_or(0);
    let reconnected_probes = match ctx.systems.try_mutate_scanner_probes_for_system_sync(sys_id, move |map| {
        let existing_active = map
            .values()
            .filter(|p| {
                p.owner_char_id == char_id
                    && p.solar_system_id == sys_id
                    && p.state > 0
                    && (ship_id == 0 || p.ship_id == ship_id)
            })
            .count();
        // Enforce EVE's 8-probe active deployment cap after counting probes already bound to this ship.
        let remaining_slots = 8usize.saturating_sub(existing_active);
        let mut candidate_ids: Vec<i64> = map
            .values()
            .filter(|p| {
                p.probe_id > 0
                    && p.owner_char_id == char_id
                    && p.solar_system_id == sys_id
                    && (p.state == PROBE_STATE_INACTIVE
                        || (ship_id != 0 && p.ship_id != ship_id && p.state > 0))
            })
            .map(|p| p.probe_id)
            .collect();
        candidate_ids.sort_unstable();
        candidate_ids.truncate(remaining_slots);
        let mut reconnected = Vec::with_capacity(candidate_ids.len());
        for pid in candidate_ids {
            if let Some(p) = map.get_mut(&pid) {
                p.state = PROBE_STATE_IDLE;
                // Clear any stale in-flight warp timer so reconnected probes remain idle until next scan.
                p.warp_end_ft = None;
                if ship_id != 0 { p.ship_id = ship_id; }
                reconnected.push(p.clone());
            }
        }
        reconnected
    }) {
        Ok(v) => v,
        Err(err) => return Some(Err(probe_system_unavailable_err(err))),
    };
    if !reconnected_probes.is_empty() {
        sync_scanner_probes_to_db(ctx);
    }
    let now_ft = ctx.now_blueos_filetime_ticks();
    let scan_bonuses = default_probe_scan_bonuses();
    for probe in &reconnected_probes {
        let remaining_s = probe
            .launched_at_unix
            .saturating_add(probe.max_flight_time_s.round().max(0.0) as u64)
            .saturating_sub(now_unix);
        let expiry_ft = now_ft.saturating_add(
            i64::try_from(remaining_s)
                .unwrap_or(i64::MAX)
                .saturating_mul(10_000_000),
        );
        let probe_kv = build_probe_kv(probe, expiry_ft, &scan_bonuses);
        emit_probe_registered(ctx, char_id, probe.probe_id, probe_kv, PROBE_STATE_IDLE);
    }
    let reconnected_ids: Vec<i64> = reconnected_probes.iter().map(|p| p.probe_id).collect();
    let reconnected_set: HashSet<i64> = reconnected_ids.iter().copied().collect();
    prune_stale_pending_scans_for_char(
        ctx,
        char_id,
        session.session_id,
        (!reconnected_set.is_empty()).then_some(&reconnected_set),
    );
    let count = reconnected_ids.len() as i64;
    Some(Ok(PyRep::keyval([
        ("reconnectedProbeIDs", PyRep::List(reconnected_ids.into_iter().map(PyRep::Integer).collect())),
        ("reconnectedCount", PyRep::Integer(count)),
        ("expiredReturnedToCargoProbeIDs", PyRep::List(auto_returned.into_iter().map(PyRep::Integer).collect())),
        ("expiredLostProbeIDs", PyRep::List(expired_lost.into_iter().map(PyRep::Integer).collect())),
    ])))
}

async fn handle_destroy_probe(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (char_id, caller_sys) = match resolve_probe_space_context(ctx, session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let bound_sys = match verify_scan_mgr_bound(
        session,
        char_id,
        caller_sys,
        bound_entry,
        "destroy scanner probe",
        CrossSystemScanCode::AccessDenied,
    ) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if args.len() > 1 {
        let msg = "DestroyProbe accepts at most 1 argument";
        return Some(Err(BridgeRpcError::with_client_error(
            "InvalidArguments",
            msg,
            eve_proto::ClientError::CustomInfo(msg.into()),
        )));
    }
    let target_pid = match args.first() {
        None | Some(PyRep::None) => None,
        Some(arg) => match exact_int_arg(arg).filter(|&v| v > 0) {
            Some(pid) => Some(pid),
            None => {
                let msg = "Invalid probe ID argument for DestroyProbe";
                return Some(Err(BridgeRpcError::with_client_error(
                    "InvalidArguments",
                    msg,
                    eve_proto::ClientError::CustomInfo(msg.into()),
                )));
            }
        },
    };
    let sys_id = bound_sys.unwrap_or(caller_sys);
    if let Some(pid) = target_pid {
        enum ProbeTargetCheck {
            OwnedDestroyable,
            // Owned cargo/in-hangar sentinel (`state < 0`) must stay an idempotent 0-destroyed no-op (preserve cargo).
            OwnedCargoSentinel,
            RejectNotFound,
            NotInTracker,
        }
        let check = match ctx.systems.get_scanner_probe(pid) {
            Some(p) if p.owner_char_id == char_id && p.solar_system_id == sys_id => {
                if p.state >= 0 {
                    ProbeTargetCheck::OwnedDestroyable
                } else {
                    ProbeTargetCheck::OwnedCargoSentinel
                }
            }
            Some(_) => ProbeTargetCheck::RejectNotFound,
            None => ProbeTargetCheck::NotInTracker,
        };
        match check {
            ProbeTargetCheck::OwnedDestroyable | ProbeTargetCheck::OwnedCargoSentinel => {}
            ProbeTargetCheck::RejectNotFound => {
                let msg = format!("Scanner probe {pid} not found");
                return Some(Err(BridgeRpcError::with_client_error(
                    "ProbeNotFound",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                )));
            }
            ProbeTargetCheck::NotInTracker => {
                // Reject known non-probe entities while keeping already-expired/returned probe IDs idempotent.
                let is_non_probe_entity = ctx.db.with_snapshot(|snap| {
                    snap.characters.get(&pid).is_some()
                        || snap.corporations.get(&pid).is_some()
                        || snap.structures.get(&pid).is_some()
                        || snap.items.get(&pid).is_some_and(|it| {
                            ctx.sde.types.get(&it.type_id).is_none_or(|t| t.group_id != 479)
                        })
                }) || ctx.sde.stations.contains_key(&pid)
                    || ctx.sde.stargate_meta.contains_key(&pid)
                    || u32::try_from(pid)
                        .is_ok_and(|id| ctx.sde.solar_systems.contains_key(&id));
                if is_non_probe_entity {
                    let msg = format!("Scanner probe {pid} not found");
                    return Some(Err(BridgeRpcError::with_client_error(
                        "ProbeNotFound",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    )));
                }
            }
        }
    }
    let destroyed_probes: Vec<crate::router::ActiveScannerProbe> = match ctx
        .systems
        .try_mutate_scanner_probes_for_system_sync(sys_id, move |map| {
            let ids: Vec<i64> = map
                .values()
                .filter(|p| {
                    p.probe_id > 0
                        && p.owner_char_id == char_id
                        && p.solar_system_id == sys_id
                        && p.state >= 0
                        && (target_pid.is_none() || target_pid == Some(p.probe_id))
                })
                .map(|p| p.probe_id)
                .collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        }) {
        Ok(v) => v,
        Err(err) => return Some(Err(probe_system_unavailable_err(err))),
    };
    if !destroyed_probes.is_empty() {
        let sys_handle_opt = ctx.systems.get_handle(sys_id);
        for p in &destroyed_probes {
            if let Some(ref sys_handle) = sys_handle_opt {
                let _ = sys_handle.remove_ball(p.probe_id).await;
            }
            let _ = ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnRemoveProbe { probe_id: p.probe_id },
            );
        }
        let destroyed_ids: Vec<i64> = destroyed_probes.iter().map(|p| p.probe_id).collect();
        prune_probe_ids_from_pending_scans(ctx, char_id, &destroyed_ids);
        sync_scanner_probes_to_db(ctx);
        let any_left = ctx.systems.read_scanner_probes_for_system_with(sys_id, |map| {
            map.values().any(|p| {
                p.probe_id > 0 && p.owner_char_id == char_id && p.solar_system_id == sys_id && p.state >= 0
            })
        });
        if !any_left {
            let _ = ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnScannerInfoRemoved {},
            );
        }
    }
    Some(Ok(PyRep::keyval([
        ("destroyedProbeID", destroyed_probes.first().map(|p| PyRep::Integer(p.probe_id)).unwrap_or(PyRep::None)),
        ("destroyedCount", PyRep::Integer(destroyed_probes.len() as i64)),
        ("destroyed", PyRep::Bool(!destroyed_probes.is_empty())),
    ])))
}

/// Emits `OnProbeWarpEnd`, `OnProbeStateChanged`, and `OnSystemScanStopped` as probe timers elapse.
#[derive(Clone, Debug)]
pub struct ActiveProbeScanContext {
    pub(crate) probe_ids: Vec<i64>,
    pub(crate) sys_id: u32,
    pub(crate) ship_id: i64,
    pub(crate) system_epoch: u64,
    pub(crate) online_session_id: Option<u64>,
    pub(crate) rpc_session_id: u64,
}

#[derive(Clone, Debug)]
pub struct CharSpaceSessionState {
    pub(crate) in_space: bool,
    pub(crate) solar_system_id: u32,
    pub(crate) active_ship_id: i64,
    pub(crate) system_epoch: u64,
    pub(crate) online_session_id: Option<u64>,
}

pub(crate) fn char_space_session_state(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> Option<CharSpaceSessionState> {
    let ch = snap.characters.get(&char_id)?;
    let online_session_id = snap
        .sessions
        .values()
        .find(|rec| rec.character_id == Some(char_id))
        .map(|rec| rec.session_id);
    Some(CharSpaceSessionState {
        in_space: ch.station_id.is_none() && ch.structure_id.is_none(),
        solar_system_id: ch.solar_system_id,
        active_ship_id: ch.active_ship_id,
        system_epoch: ch.system_epoch,
        online_session_id,
    })
}

pub(crate) fn is_scan_context_valid_for_state(
    scan_ctx: &ActiveProbeScanContext,
    st: Option<&CharSpaceSessionState>,
) -> bool {
    let Some(st) = st else {
        return false;
    };
    st.in_space
        && st.solar_system_id == scan_ctx.sys_id
        && st.system_epoch == scan_ctx.system_epoch
        && (scan_ctx.ship_id == 0
            || st.active_ship_id == 0
            || st.active_ship_id == scan_ctx.ship_id)
        && st.online_session_id == scan_ctx.online_session_id
}

fn extract_probe_id_from_pyrep(rep: &PyRep) -> Option<i64> {
    rep.as_i64().or_else(|| match rep {
        PyRep::KeyVal(kv) => kv
            .iter()
            .find(|(k, _)| *k == "probeID")
            .and_then(|(_, v)| v.as_i64()),
        PyRep::Dict(kv) => kv
            .iter()
            .find(|(k, _)| k.as_str() == Some("probeID"))
            .and_then(|(_, v)| v.as_i64()),
        _ => None,
    })
}

fn record_active_probe_scan_context(
    ctx: &ServerContext,
    char_id: i64,
    scan_ctx: ActiveProbeScanContext,
) {
    ctx.systems
        .push_probe_scan_context_for_system_sync(scan_ctx.sys_id, char_id, scan_ctx);
}

fn take_matching_scan_context(
    ctx: &ServerContext,
    char_id: i64,
    p_ids: &[i64],
) -> Option<ActiveProbeScanContext> {
    ctx.systems
        .take_matching_probe_scan_context_sync(char_id, p_ids)
}

fn prune_probe_ids_from_pending_scans(ctx: &ServerContext, char_id: i64, removed_ids: &[i64]) {
    if removed_ids.is_empty() {
        return;
    }
    ctx.systems
        .prune_probe_ids_from_scan_contexts_sync(char_id, removed_ids);
    let removed_set: HashSet<i64> = removed_ids.iter().copied().collect();
    ctx.db.with_mut_snapshot(|snap| {
        let scans = &mut snap.fleet_and_social_ops.pending_probe_scans;
        for (cid, p_ids, scan_probe_ids, _rows, idle_probes, _end_ft) in scans.iter_mut() {
            if *cid != char_id {
                continue;
            }
            p_ids.retain(|id| !removed_set.contains(id));
            scan_probe_ids.retain(|rep| {
                !extract_probe_id_from_pyrep(rep).is_some_and(|id| removed_set.contains(&id))
            });
            idle_probes.retain(|rep| {
                !extract_probe_id_from_pyrep(rep).is_some_and(|id| removed_set.contains(&id))
            });
        }
        scans.retain(|(cid, p_ids, ..)| *cid != char_id || !p_ids.is_empty());
    });
}

fn prune_stale_pending_scans_for_char(
    ctx: &ServerContext,
    char_id: i64,
    session_id: u64,
    clear_overlapping_ids: Option<&HashSet<i64>>,
) {
    let cur_state = ctx
        .db
        .with_snapshot(|snap| char_space_session_state(snap, char_id));
    let has_db_scans = ctx.db.with_snapshot(|snap| {
        snap.fleet_and_social_ops
            .pending_probe_scans
            .iter()
            .any(|(cid, ..)| *cid == char_id)
    });
    let has_ctx_scans = !ctx
        .systems
        .snapshot_probe_scan_contexts_for_chars(&HashSet::from([char_id]))
        .is_empty();
    if !has_db_scans && !has_ctx_scans {
        return;
    }

    let live_probe_ids: HashSet<i64> = ctx
        .systems
        .active_scanner_probes_for_char(char_id)
        .into_iter()
        .filter(|p| is_probe_live_for_space_state(p, cur_state.as_ref()))
        .map(|p| p.probe_id)
        .collect();

    let (_, valid_scan_probe_sets) = ctx.systems.reconcile_probe_scan_contexts_sync(
        char_id,
        session_id,
        clear_overlapping_ids,
        &live_probe_ids,
        cur_state.as_ref(),
    );

    let mut pruned_probe_ids: HashSet<i64> = HashSet::new();
    if has_db_scans {
        ctx.db.with_mut_snapshot(|snap| {
            let mut remaining_valid = valid_scan_probe_sets;
            snap.fleet_and_social_ops
                .pending_probe_scans
                .retain(|(cid, p_ids, ..)| {
                    if *cid != char_id {
                        return true;
                    }
                    let overlaps_cleared = clear_overlapping_ids
                        .is_some_and(|ids| p_ids.iter().any(|pid| ids.contains(pid)));
                    if !overlaps_cleared {
                        if let Some(pos) = remaining_valid.iter().position(|vp| vp == p_ids) {
                            remaining_valid.remove(pos);
                            return true;
                        }
                    }
                    pruned_probe_ids.extend(p_ids.iter().copied());
                    false
                });
        });
    }

    if !pruned_probe_ids.is_empty() {
        let mut pids_by_sys: HashMap<SolarSystemId, Vec<i64>> = HashMap::new();
        for pid in pruned_probe_ids {
            if let Some(p) = ctx.systems.get_scanner_probe(pid) {
                pids_by_sys.entry(p.solar_system_id).or_default().push(pid);
            }
        }
        let mut changed = false;
        for (probe_sys_id, sys_pids) in pids_by_sys {
            changed |= ctx.systems.mutate_scanner_probes_for_system_sync(probe_sys_id, move |probe_map| {
                let mut sys_changed = false;
                for pid in sys_pids {
                    if let Some(p) = probe_map.get_mut(&pid) {
                        if p.owner_char_id == char_id {
                            if p.warp_end_ft.take().is_some() {
                                sys_changed = true;
                            }
                            if matches!(
                                p.state,
                                PROBE_STATE_SCANNING | PROBE_STATE_WARPING | PROBE_STATE_MOVING
                            ) {
                                p.position = p.destination;
                                p.state = PROBE_STATE_IDLE;
                                sys_changed = true;
                            }
                        }
                    }
                }
                sys_changed
            });
        }
        if changed {
            sync_scanner_probes_to_db(ctx);
        }
    }
}

/// Returns true if `p` is in an active in-space state belonging to the owner's current ship/system.
fn is_probe_live_for_space_state(
    p: &crate::router::ActiveScannerProbe,
    st_opt: Option<&CharSpaceSessionState>,
) -> bool {
    matches!(
        p.state,
        PROBE_STATE_IDLE | PROBE_STATE_MOVING | PROBE_STATE_WARPING | PROBE_STATE_SCANNING
    ) && st_opt.is_some_and(|st| {
        st.in_space
            && p.solar_system_id == st.solar_system_id
            && (p.ship_id == 0 || st.active_ship_id == 0 || st.active_ship_id == p.ship_id)
    })
}

/// Transitions due warping/moving probes whose owner is still in space in the same session,
/// while silently clearing stale `warp_end_ft` timers for detached/inactive probes.
fn process_due_probe_arrivals(ctx: &ServerContext, now_ft: i64) -> bool {
    let arrival_char_ids = ctx.systems.scanner_probe_owners_with_due_arrival(now_ft);
    if arrival_char_ids.is_empty() {
        return false;
    }

    let char_states: HashMap<i64, CharSpaceSessionState> = ctx.db.with_snapshot(|snap| {
        arrival_char_ids
            .iter()
            .filter_map(|&cid| char_space_session_state(snap, cid).map(|st| (cid, st)))
            .collect()
    });
    let scan_ctxs_by_char = ctx
        .systems
        .snapshot_probe_scan_contexts_for_chars(&arrival_char_ids);

    let per_sys_outcomes = ctx
        .systems
        .mutate_scanner_probes_across_systems_sync(move |_, probe_map| {
            let mut sys_due_arrivals = Vec::new();
            let mut sys_cleared_any_warp_end = false;
            for p in probe_map.values_mut() {
                if p.probe_id <= 0 || !p.warp_end_ft.is_some_and(|end_ft| now_ft >= end_ft) {
                    continue;
                }
                p.warp_end_ft = None;
                sys_cleared_any_warp_end = true;
                let st_opt = char_states.get(&p.owner_char_id);
                let in_active_space = is_probe_live_for_space_state(p, st_opt);
                let ctx_allows = match scan_ctxs_by_char.get(&p.owner_char_id) {
                    Some(ctxs) => {
                        let matching: Vec<&ActiveProbeScanContext> = ctxs
                            .iter()
                            .filter(|sc| sc.probe_ids.contains(&p.probe_id))
                            .collect();
                        matching.is_empty()
                            || matching
                                .into_iter()
                                .any(|sc| is_scan_context_valid_for_state(sc, st_opt))
                    }
                    None => true,
                };
                if in_active_space && ctx_allows {
                    let was_warping = p.state == PROBE_STATE_WARPING;
                    p.position = p.destination;
                    p.state = PROBE_STATE_SCANNING;
                    sys_due_arrivals.push((
                        p.owner_char_id,
                        p.solar_system_id,
                        p.probe_id,
                        p.destination,
                        was_warping,
                    ));
                }
            }
            (sys_cleared_any_warp_end, sys_due_arrivals)
        });
    let mut cleared_any_warp_end = false;
    let mut due_arrivals = Vec::new();
    for (_, (sys_cleared, sys_arrivals)) in per_sys_outcomes {
        cleared_any_warp_end |= sys_cleared;
        due_arrivals.extend(sys_arrivals);
    }

    for (char_id, sys_id, pid, dest, was_warping) in due_arrivals {
        if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
            sys_h.try_set_ball_position(pid, DVec3::from_array(dest));
            sys_h.try_stop_ball(pid);
        }
        if was_warping {
            crate::services::notify_emitters_tournaments_anomalies::emit_probe_warp_end(
                ctx, char_id, pid,
            );
        }
        let _ = ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnProbeStateChanged {
                probe_id: pid,
                probe_state: PROBE_STATE_SCANNING as i64,
            },
        );
    }
    cleared_any_warp_end
}

fn ensure_scan_result_wire_fields(rep: PyRep) -> PyRep {
    let PyRep::KeyVal(mut entries) = rep else {
        return rep;
    };
    entries
        .entry("groupID".to_string())
        .or_insert(PyRep::Integer(502));
    entries
        .entry("typeID".to_string())
        .or_insert(PyRep::None);
    if matches!(entries.get("data"), None | Some(PyRep::None)) {
        let coord = |k: &str| match entries.get(k) {
            Some(PyRep::Real(v)) => *v,
            Some(PyRep::Integer(v)) => *v as f64,
            _ => 0.0,
        };
        entries.insert(
            "data".to_string(),
            PyRep::Tuple(vec![
                PyRep::Real(coord("x")),
                PyRep::Real(coord("y")),
                PyRep::Real(coord("z")),
            ]),
        );
    }
    PyRep::KeyVal(entries)
}

/// Finalizes due `pending_probe_scans`, suppressing client notifications when the scan originated
/// from a prior server instance, system, epoch, or client session (#1334).
fn process_due_probe_scans(ctx: &ServerContext, now_ft: i64) -> bool {
    let has_due_scans = ctx.db.with_snapshot(|snap| {
        snap.fleet_and_social_ops
            .pending_probe_scans
            .iter()
            .any(|(_, _, _, _, _, end_ft)| now_ft >= *end_ft)
    });
    if !has_due_scans {
        return false;
    }

    let due_scans = ctx.db.with_mut_snapshot(|snap| {
        let all = std::mem::take(&mut snap.fleet_and_social_ops.pending_probe_scans);
        let (done, rem): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|(_, _, _, _, _, end_ft)| now_ft >= *end_ft);
        snap.fleet_and_social_ops.pending_probe_scans = rem;
        done
    });
    if due_scans.is_empty() {
        return false;
    }

    let due_char_ids: HashSet<i64> = due_scans.iter().map(|(cid, ..)| *cid).collect();
    let char_states: HashMap<i64, CharSpaceSessionState> = ctx.db.with_snapshot(|snap| {
        due_char_ids
            .iter()
            .filter_map(|&cid| char_space_session_state(snap, cid).map(|st| (cid, st)))
            .collect()
    });
    for (char_id, p_ids, scan_probe_ids, rows, idle_probes, _) in due_scans {
        let scan_ctx_opt = take_matching_scan_context(ctx, char_id, &p_ids);
        let st_opt = char_states.get(&char_id);
        let session_valid = scan_ctx_opt
            .as_ref()
            .is_some_and(|sc| is_scan_context_valid_for_state(sc, st_opt));

        let mut p_ids_by_sys: HashMap<SolarSystemId, Vec<i64>> = HashMap::new();
        for &pid in &p_ids {
            if let Some(p) = ctx.systems.get_scanner_probe(pid) {
                p_ids_by_sys.entry(p.solar_system_id).or_default().push(pid);
            }
        }
        let mut live_set_acc: HashSet<i64> = HashSet::new();
        for (probe_sys_id, sys_p_ids) in p_ids_by_sys {
            let st_cloned = st_opt.cloned();
            let sys_live = ctx
                .systems
                .mutate_scanner_probes_for_system_sync(probe_sys_id, move |probe_map| {
                    let mut live = Vec::new();
                    for pid in sys_p_ids {
                        if let Some(p) = probe_map.get_mut(&pid) {
                            let probe_still_live = session_valid
                                && p.owner_char_id == char_id
                                && is_probe_live_for_space_state(p, st_cloned.as_ref());
                            if probe_still_live {
                                live.push(pid);
                            }
                            p.warp_end_ft = None;
                            p.position = p.destination;
                            if matches!(
                                p.state,
                                PROBE_STATE_SCANNING | PROBE_STATE_WARPING | PROBE_STATE_MOVING
                            ) {
                                p.state = PROBE_STATE_IDLE;
                            }
                        }
                    }
                    live
                });
            live_set_acc.extend(sys_live);
        }
        let live_p_ids: Vec<i64> = p_ids
            .iter()
            .copied()
            .filter(|pid| live_set_acc.contains(pid))
            .collect();

        if live_p_ids.is_empty() {
            continue;
        }
        let live_set: HashSet<i64> = live_p_ids.iter().copied().collect();
        let filtered_scan_probe_ids: Vec<PyRep> = scan_probe_ids
            .into_iter()
            .filter(|rep| {
                extract_probe_id_from_pyrep(rep).is_some_and(|id| live_set.contains(&id))
            })
            .collect();
        let filtered_idle_probes: Vec<PyRep> = idle_probes
            .into_iter()
            .filter(|rep| {
                extract_probe_id_from_pyrep(rep).is_some_and(|id| live_set.contains(&id))
            })
            .collect();

        for pid in live_p_ids {
            let _ = ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnProbeStateChanged {
                    probe_id: pid,
                    probe_state: PROBE_STATE_IDLE as i64,
                },
            );
        }

        let wire_results: Vec<PyRep> = rows
            .into_iter()
            .map(ensure_scan_result_wire_fields)
            .collect();
        let _ = ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnSystemScanStopped {
                probes: filtered_scan_probe_ids,
                results: wire_results,
                absent_targets: Vec::new(),
            },
        );
        if !filtered_idle_probes.is_empty() {
            let _ = ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnProbesIdle {
                    probes: filtered_idle_probes,
                },
            );
        }
    }
    true
}

pub fn tick_probe_warp_end(ctx: &ServerContext) {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let had_arrivals = process_due_probe_arrivals(ctx, now_ft);
    let had_due_scans = process_due_probe_scans(ctx, now_ft);
    if had_arrivals || had_due_scans {
        sync_scanner_probes_to_db(ctx);
    }
}

/// Applies `live_map` (captured at `snap_seq`) into `Sp6PersistedState` when quiescent and not superseded.
/// Returns `(applied, db_changed)` under `ctx.db` write lock.
pub(crate) fn apply_scanner_probe_snapshot_to_sp6_state(
    ctx: &ServerContext,
    snap_seq: u64,
    quiescent: bool,
    live_map: HashMap<i64, crate::router::ActiveScannerProbe>,
) -> (bool, bool) {
    let filtered: HashMap<i64, crate::router::ActiveScannerProbe> =
        live_map.into_iter().filter(|(_, p)| p.probe_id > 0 && p.state >= 0).collect();
    crate::sp6_lifecycle::with_mut_sp6_state(&ctx.db, |st| {
        let prev = ctx.systems.last_persisted_scanner_probe_seq.load(std::sync::atomic::Ordering::Acquire);
        if !quiescent || snap_seq < prev {
            return (false, false);
        }
        let changed = st.active_scanner_probes.len() != filtered.len()
            || filtered.iter().any(|(id, p)| st.active_scanner_probes.get(id) != Some(p));
        if changed {
            st.active_scanner_probes = filtered.into();
        }
        ctx.systems.last_persisted_scanner_probe_seq.store(snap_seq, std::sync::atomic::Ordering::Release);
        (true, changed)
    })
}

/// Persists non-expired tracked scanner probes (`state >= 0`, `probe_id > 0`) into `Sp6PersistedState`.
pub(crate) fn sync_scanner_probes_into_sp6_state(ctx: &ServerContext) -> bool {
    let mut any_changed = false;
    for _ in 0..8 {
        let (snap_seq, quiescent, live_map) = ctx.systems.snapshot_all_scanner_probes_with_seq();
        if !quiescent {
            continue;
        }
        let probes_differ = ctx.db.with_snapshot(|snap| {
            let p = &snap.sp6_lifecycle.active_scanner_probes;
            let live_count = live_map.values().filter(|pr| pr.probe_id > 0 && pr.state >= 0).count();
            p.len() != live_count || live_map.iter().filter(|(_, pr)| pr.probe_id > 0 && pr.state >= 0).any(|(id, pr)| p.get(id) != Some(pr))
        });
        let prev_seq = ctx.systems.last_persisted_scanner_probe_seq.load(std::sync::atomic::Ordering::Acquire);
        if probes_differ || snap_seq > prev_seq {
            let (applied, changed) = apply_scanner_probe_snapshot_to_sp6_state(ctx, snap_seq, quiescent, live_map);
            any_changed |= changed;
            if applied && ctx.systems.scanner_probe_mutation_seq.load(std::sync::atomic::Ordering::SeqCst) == snap_seq {
                return any_changed;
            }
        } else if ctx.systems.scanner_probe_mutation_seq.load(std::sync::atomic::Ordering::SeqCst) == snap_seq {
            return any_changed;
        }
    }
    any_changed
}

/// Persists non-expired tracked scanner probes (`state >= 0`) to `Sp6PersistedState`.
/// Snapshots actor/Cold probe state outside `db` locks to preserve `systems (10) -> db (40)` rank order.
pub(crate) fn sync_scanner_probes_to_db(ctx: &ServerContext) {
    if sync_scanner_probes_into_sp6_state(ctx) {
        ctx.persist_server_runtime_to_db();
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry, RpcSceneClass};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_scan_and_wormhole_extras(
        ctx,
        session,
        bound_entry,
        service,
        method,
        args,
        kwargs,
    ))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("scanMgr", "RequestScans", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("scanMgr", "GetSystemScanMgr", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("scanMgr", "GetAnomalies", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("scanMgr", "RecoverProbes", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("scanMgr", "ReconnectToLostProbes", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("scanMgr", "DestroyProbe", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("scanMgr", "GetFullState", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("scanMgr", "QAOverrideProbeExpiry", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("scanMgr", "QAScanSites", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("scanMgr", "SetActivityState", RpcDispatchHandler::BoundAsync(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
];

#[cfg(test)]
#[path = "space_probe_scanning_edges2_tests.rs"]
mod space_probe_scanning_edges2_tests;
