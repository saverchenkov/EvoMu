//! `tactical_modules` — Dogma and Combat Tactical Modules (`§3.12`, `DG-4`..`DG-6`, `feat:modules.*`).

#![forbid(unsafe_code)]

use crate::router::notify_registry::OnDbuffUpdated;
use crate::router::{NotificationTarget, ServerContext};
use crate::services::inventory_fitting::ActiveDbuffEntry;
use crate::system_actor::SystemHandle;
use eve_db::lock_rank::{RankedMutex, RANK_LEAF};
use eve_destiny::{Ball, DVec3, TargetLock};
use eve_dogma::{DogmaItemState, ShipFittingEngine};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{attr_ids, InvType, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub use super::tactical_modules_probes::*;
pub use crate::system_actor::ProjectedRemoteAssistance;

pub use eve_db::ActiveEntosisLinkRecord as ActiveEntosisLinkState;

/// Returns `true` when `target_char_id` is within `booster_char_id`'s Command Burst fleet
/// boost hierarchy (`FleetCommander` -> whole fleet, `WingCommander` -> same wing,
/// `SquadCommander` -> same squad, `SquadMember` -> self only).
pub(crate) fn is_in_fleet_boost_scope(
    fleet: &eve_db::FleetRecord,
    booster_char_id: i64,
    target_char_id: i64,
) -> bool {
    if booster_char_id == target_char_id {
        return true;
    }
    let Some(booster) = fleet.member_details.get(&booster_char_id) else {
        return false;
    };
    let Some(target) = fleet.member_details.get(&target_char_id) else {
        return false;
    };
    match booster.role {
        eve_db::FleetRole::FleetCommander => true,
        eve_db::FleetRole::WingCommander => {
            booster.wing_id.is_some() && booster.wing_id == target.wing_id
        }
        eve_db::FleetRole::SquadCommander => {
            booster.squad_id.is_some() && booster.squad_id == target.squad_id
        }
        eve_db::FleetRole::SquadMember => false,
    }
}

#[derive(Debug, Default)]
struct ActiveFuelReserveEntry {
    in_flight_reserves: usize,
    exposed_seq: u64,
}

#[derive(Debug, Default)]
struct ActiveFuelReserveMap {
    next_exposed_seq: u64,
    by_item: HashMap<i64, ActiveFuelReserveEntry>,
}

/// Leaf lock rank strictly above `RANK_WORLD_INNER` (40), `RANK_LEAF` (60), and
/// `RANK_TRANSITION_GRACE` (65), and strictly below `RANK_CLOCK` (70), with zero inner locks
/// acquired while held so `notify_inner` can observe exposure even when a caller holds a `RANK_LEAF` lock.
const RANK_FUEL_RESERVE: u16 = RANK_LEAF + 6;

/// Bounded, refcounted tracker of currently in-flight silent fuel reservations
/// (`BF-1486-2B-R8-01`, `BF-1486-2B-R8-02`). Tracks only item IDs with at least one
/// active reservation so steady-state `OnItemChange` traffic performs a single atomic load
/// with zero DB snapshot reads or mutex/map work.
#[derive(Debug)]
pub struct ActiveFuelReserveTracker {
    active_reserve_count: AtomicUsize,
    inner: RankedMutex<ActiveFuelReserveMap, RANK_FUEL_RESERVE>,
}

impl Default for ActiveFuelReserveTracker {
    fn default() -> Self {
        Self {
            active_reserve_count: AtomicUsize::new(0),
            inner: RankedMutex::new(ActiveFuelReserveMap::default()),
        }
    }
}

/// RAII guard for one active silent fuel reservation across pre-commit async awaits and rollback.
pub struct ActiveFuelReserveGuard {
    tracker: Arc<ActiveFuelReserveTracker>,
    item_seqs: Vec<(i64, u64)>,
}

fn item_row_id(row: &PyRep) -> Option<i64> {
    match row {
        PyRep::DBRow { columns, .. } => columns
            .iter()
            .find(|(name, _)| name == "itemID")
            .and_then(|(_, v)| v.as_i64()),
        PyRep::KeyVal(map) => map.get("itemID").and_then(PyRep::as_i64),
        PyRep::Dict(entries) => entries.iter().find_map(|(k, v)| match k {
            PyRep::String(s) | PyRep::Token(s) if s == "itemID" => v.as_i64(),
            _ => None,
        }),
        _ => None,
    }
}

impl ActiveFuelReserveTracker {
    pub fn begin_reserve(
        self: &Arc<Self>,
        item_ids: impl IntoIterator<Item = i64>,
    ) -> ActiveFuelReserveGuard {
        let mut unique_ids: Vec<i64> = item_ids.into_iter().collect();
        unique_ids.sort_unstable();
        unique_ids.dedup();
        if unique_ids.is_empty() {
            return ActiveFuelReserveGuard {
                tracker: Arc::clone(self),
                item_seqs: Vec::new(),
            };
        }
        let mut item_seqs = Vec::with_capacity(unique_ids.len());
        {
            let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            for item_id in unique_ids {
                let entry = map.by_item.entry(item_id).or_default();
                entry.in_flight_reserves += 1;
                item_seqs.push((item_id, entry.exposed_seq));
            }
            self.active_reserve_count
                .fetch_add(item_seqs.len(), Ordering::Release);
        }
        ActiveFuelReserveGuard {
            tracker: Arc::clone(self),
            item_seqs,
        }
    }

    fn bump_item(map: &mut ActiveFuelReserveMap, item_id: i64) {
        let Some(entry) = map.by_item.get_mut(&item_id) else {
            return;
        };
        map.next_exposed_seq = map.next_exposed_seq.saturating_add(1);
        entry.exposed_seq = map.next_exposed_seq;
    }

    /// Bumps `exposed_seq` for any currently tracked active-reservation item IDs present in
    /// `"OnItemChange"` / `"OnMultipleItemChange"` BEFORE notification dispatch/staging.
    pub fn observe_pre_emit_event(&self, event: &str, payload_args: &[PyRep]) {
        if self.active_reserve_count.load(Ordering::Acquire) == 0 {
            return;
        }
        if !matches!(event, "OnItemChange" | "OnMultipleItemChange") {
            return;
        }
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.by_item.is_empty() {
            return;
        }
        match event {
            "OnItemChange" => {
                if let [row, ..] = payload_args {
                    if let Some(id) = item_row_id(row) {
                        Self::bump_item(&mut map, id);
                    }
                }
            }
            "OnMultipleItemChange" => {
                if let [PyRep::List(rows) | PyRep::Tuple(rows), ..] = payload_args {
                    for entry in rows {
                        let id_opt = match entry {
                            PyRep::Tuple(pair) | PyRep::List(pair) => {
                                if let [row, ..] = pair.as_slice() {
                                    item_row_id(row)
                                } else {
                                    None
                                }
                            }
                            other => item_row_id(other),
                        };
                        if let Some(id) = id_opt {
                            Self::bump_item(&mut map, id);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn has_exposed_since(&self, guard: &ActiveFuelReserveGuard, item_id: i64) -> bool {
        let Some(&(_, reserve_seq)) = guard.item_seqs.iter().find(|&&(id, _)| id == item_id) else {
            return false;
        };
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.by_item
            .get(&item_id)
            .is_some_and(|entry| entry.exposed_seq > reserve_seq)
    }

    /// Returns `true` when `item_id` currently holds at least one active fuel reserve guard.
    pub fn is_item_reserved(&self, item_id: i64) -> bool {
        if self.active_reserve_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.by_item
            .get(&item_id)
            .is_some_and(|entry| entry.in_flight_reserves > 0)
    }

    pub fn active_item_count(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).by_item.len()
    }

    pub fn active_reserve_count(&self) -> usize {
        self.active_reserve_count.load(Ordering::Acquire)
    }
}

impl Drop for ActiveFuelReserveGuard {
    fn drop(&mut self) {
        if self.item_seqs.is_empty() {
            return;
        }
        let mut map = self.tracker.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut decremented = 0usize;
        for &(item_id, _) in &self.item_seqs {
            if let std::collections::hash_map::Entry::Occupied(mut occ) =
                map.by_item.entry(item_id)
            {
                decremented += 1;
                let entry = occ.get_mut();
                if entry.in_flight_reserves <= 1 {
                    occ.remove();
                } else {
                    entry.in_flight_reserves -= 1;
                }
            }
        }
        if decremented > 0 {
            self.tracker
                .active_reserve_count
                .fetch_sub(decremented, Ordering::Release);
        }
    }
}

/// Per-system runtime state for launched interdiction and Stasis Webification probes plus
/// launcher firing cadence stamps, owned directly inside [`crate::system_actor::SystemActorState`].
#[derive(Debug, Clone, Default)]
pub struct TacticalSystemRuntime {
    pub pending_wubble_probes: Vec<PendingWubbleProbe>,
    pub active_wubble_debuffs: HashMap<i64, ActiveWubbleDebuff>,
    pub active_interdiction_probes:
        HashMap<i64, super::tactical_module_mechanics::ActiveInterdictionProbe>,
    pub launcher_last_fire: HashMap<i64, super::tactical_module_mechanics::LauncherFireStamp>,
}

impl TacticalSystemRuntime {
    pub fn clear(&mut self) {
        self.pending_wubble_probes.clear();
        self.active_wubble_debuffs.clear();
        self.active_interdiction_probes.clear();
        self.launcher_last_fire.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.pending_wubble_probes.is_empty()
            && self.active_wubble_debuffs.is_empty()
            && self.active_interdiction_probes.is_empty()
            && self.launcher_last_fire.is_empty()
    }
}

/// EVE `invGroups` ID for Capital Industrial Ships (Rorqual).
const GROUP_CAPITAL_INDUSTRIAL_SHIP: u32 = 883;
/// EVE `invGroups` ID for Command Burst modules.
const GROUP_COMMAND_BURST: u32 = 1770;

/// Returns `true` iff `host_ship_id` is a Titan (`30`) or Rorqual (`883`) with a currently active Clone Vat Bay cycle.
pub fn is_ship_clone_vat_bay_active(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    host_ship_id: i64,
    now_unix: u64,
) -> bool {
    let valid_hull = snap
        .items
        .get(&host_ship_id)
        .and_then(|s| ctx.sde.types.get(&s.type_id))
        .is_some_and(|t| {
            matches!(
                t.group_id,
                eve_sde::classification::group_ids::TITAN | GROUP_CAPITAL_INDUSTRIAL_SHIP
            )
        });
    if !valid_hull {
        return false;
    }
    if let Some(&(mod_id, until_unix)) = snap
        .cluster_and_runtime
        .clone_vat_bay_state
        .active_by_ship
        .get(&host_ship_id)
    {
        return now_unix < until_unix
            && snap.module_online_states.get(&mod_id).copied().unwrap_or(true)
            && snap.is_module_active_state(mod_id);
    }
    false
}

/// Returns `true` if `ship_id` has an active Clone Vat Bay cycle at `now_unix` recorded in `WorldStateSnapshot`.
pub fn is_clone_vat_bay_active_at(ctx: &ServerContext, ship_id: i64, now_unix: u64) -> bool {
    ctx.db
        .with_snapshot(|snap| is_ship_clone_vat_bay_active(ctx, snap, ship_id, now_unix))
}

/// Returns `true` if `ship_id` has an active Clone Vat Bay cycle at the current server time.
pub fn is_clone_vat_bay_active_required(ctx: &ServerContext, ship_id: i64) -> bool {
    is_clone_vat_bay_active_at(ctx, ship_id, ctx.now_unix())
}

/// Returns the latest Unix expiry timestamp of any active navigation-locking effect or link on `ship_id`.
pub fn ship_navigation_lock_expiry_unix(ctx: &ServerContext, ship_id: i64) -> u64 {
    let db_exp = ctx.db.with_snapshot(|snap| {
        let lance_caster_exp = snap
            .combat_crimewatch_state
            .lance_caster_lock_until
            .get(&ship_id)
            .copied()
            .unwrap_or(0);
        let lance_victim_exp = snap
            .combat_crimewatch_state
            .lance_victim_debuff_until
            .get(&ship_id)
            .copied()
            .unwrap_or(0);
        let ent_exp = snap
            .sov_runtime
            .entosis_active_links
            .get(&ship_id)
            .map_or(0, |ent| ent.expires_unix);
        let skyhook_exp = snap
            .sov_runtime
            .skyhook_silo_links
            .values()
            .filter(|&&(_, sid, _, _)| sid == ship_id)
            .map(|&(_, _, completes_at, _)| completes_at)
            .max()
            .unwrap_or(0);
        lance_caster_exp
            .max(lance_victim_exp)
            .max(ent_exp)
            .max(skyhook_exp)
    });
    db_exp.max(crate::services::pve_crab_beacons::ship_crab_link_expiry_unix(ctx, ship_id))
}

pub fn has_lance_caster_lock(ctx: &ServerContext, ship_id: i64) -> bool {
    let now_unix = ctx.now_unix_secs();
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .lance_caster_lock_until
            .get(&ship_id)
            .is_some_and(|&until| now_unix < until)
    })
}

/// Returns `Err` if `ship_id` is an anchored Upwell structure or is under a Disruptive Lance 300s caster lock, 60s victim debuff, or active Entosis Link cycle.
pub fn check_ship_navigation_lock(ctx: &ServerContext, ship_id: i64, action: &str) -> Result<(), BridgeRpcError> {
    crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, action)?;
    let now_unix = ctx.now_unix_secs();
    let (caster_until, victim_until, entosis_expires) = ctx.db.with_snapshot(|snap| {
        (
            snap.combat_crimewatch_state
                .lance_caster_lock_until
                .get(&ship_id)
                .copied(),
            snap.combat_crimewatch_state
                .lance_victim_debuff_until
                .get(&ship_id)
                .copied(),
            snap.sov_runtime
                .entosis_active_links
                .get(&ship_id)
                .map(|ent| ent.expires_unix),
        )
    });
    if let Some(until) = caster_until {
        if now_unix < until {
            return Err(BridgeRpcError { code: "LanceFiringLockActive".into(), message: format!("Cannot {action} while Disruptive Lance 5-minute firing lock is active ({}s remaining)", until - now_unix), client_error: None });
        }
    }
    if let Some(until) = victim_until {
        if now_unix < until {
            return Err(BridgeRpcError { code: "DisruptiveLanceDebuffActive".into(), message: format!("Cannot {action} while Disruptive Lance debuff is active ({}s remaining)", until - now_unix), client_error: None });
        }
    }
    if let Some(expires_unix) = entosis_expires {
        if now_unix < expires_unix {
            return Err(BridgeRpcError { code: "EntosisLinkActive".into(), message: format!("Cannot {action} while Entosis Link cycle is active ({}s remaining)", expires_unix - now_unix), client_error: None });
        }
    }
    if crate::services::inventory_fitting::fitting_cyno_portal::is_ship_cyno_active(ctx, ship_id) {
        return Err(BridgeRpcError { code: "CynosuralFieldActive".into(), message: format!("Cannot {action} while Cynosural Field Generator is active"), client_error: None });
    }
    if crate::services::sov_gameplay::is_ship_skyhook_linked(ctx, ship_id, now_unix) {
        return Err(BridgeRpcError { code: "SkyhookLinkActive".into(), message: format!("Cannot {action} while linked to an Orbital Skyhook Reagent Silo"), client_error: None });
    }
    if crate::services::pve_crab_beacons::is_ship_crab_linked(ctx, ship_id, now_unix) {
        return Err(BridgeRpcError { code: "CrabLinkActive".into(), message: format!("Cannot {action} while linked to a CONCORD Rogue Analysis Beacon"), client_error: None });
    }
    Ok(())
}

/// Returns the incoming remote repair multiplier for `target_ship_id` (`0.50` when under a Disruptive Lance victim debuff, `1.0` otherwise).
pub fn incoming_remote_repair_multiplier(ctx: &ServerContext, target_ship_id: i64) -> f64 {
    let now_unix = ctx.now_unix_secs();
    let debuff_active = ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .lance_victim_debuff_until
            .get(&target_ship_id)
            .is_some_and(|&u| now_unix < u)
    });
    if debuff_active { 0.50 } else { 1.0 }
}

/// Clears Entosis Link warm-up state when `ship_id` unlocks `target_id` (or all targets when `target_id_opt` is `None`).
pub fn clear_entosis_warmup_on_unlock(ctx: &ServerContext, ship_id: i64, target_id_opt: Option<i64>) {
    let needs_clear = ctx.db.with_snapshot(|snap| {
        if let Some(tid) = target_id_opt {
            snap.sov_runtime.entosis_target_cycles.contains_key(&(tid, ship_id))
                || snap
                    .sov_runtime
                    .entosis_active_links
                    .get(&ship_id)
                    .is_some_and(|e| e.target_id == tid)
        } else {
            snap.sov_runtime.entosis_active_links.contains_key(&ship_id)
                || snap
                    .sov_runtime
                    .entosis_target_cycles
                    .keys()
                    .any(|&(_, sid)| sid == ship_id)
        }
    });
    if !needs_clear {
        return;
    }
    let removed_module_id = ctx.db.with_mut_snapshot(|snap| {
        if let Some(tid) = target_id_opt {
            snap.sov_runtime.entosis_target_cycles.remove(&(tid, ship_id));
            if snap
                .sov_runtime
                .entosis_active_links
                .get(&ship_id)
                .is_some_and(|e| e.target_id == tid)
            {
                snap.sov_runtime
                    .entosis_active_links
                    .remove(&ship_id)
                    .map(|l| l.module_id)
            } else {
                None
            }
        } else {
            snap.sov_runtime
                .entosis_target_cycles
                .retain(|&(_, sid), _| sid != ship_id);
            snap.sov_runtime
                .entosis_active_links
                .remove(&ship_id)
                .map(|l| l.module_id)
        }
    });
    if let Some(module_id) = removed_module_id {
        ctx.systems
            .unregister_external_active_module_in_loaded_systems(ship_id, module_id);
    }
}

/// Removes any projected Remote Sensor Booster / Remote Tracking Computer entry from `(source_ship_id, source_module_id)`.
pub fn remove_projected_remote_assistance(ctx: &ServerContext, source_ship_id: i64, source_module_id: i64) {
    let mut affected = Vec::new();
    for (_, handle) in ctx.systems.active_system_handles() {
        let may_match = handle
            .view()
            .ewar
            .remote_assistance
            .values()
            .any(|list| {
                list.iter()
                    .any(|e| e.source_ship_id == source_ship_id && e.module_id == source_module_id)
            });
        if may_match {
            if let Ok(ships) =
                handle.remove_remote_assistance_by_module_sync(source_ship_id, source_module_id)
            {
                for tid in ships {
                    if !affected.contains(&tid) {
                        affected.push(tid);
                    }
                }
            }
        }
    }
    for tid in affected {
        ctx.invalidate_and_push_fit(tid);
    }
}

/// Read-only character resolution and safety check for projected remote assistance (`209 | 290`) (`#1486`).
pub(crate) fn precheck_projected_remote_assistance_safety(
    ctx: &ServerContext,
    char_id: i64,
    target_id: i64,
) -> Result<u32, BridgeRpcError> {
    let sys_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.solar_system_id))
        .ok_or_else(|| BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character {char_id} not found for remote assistance"),
            client_error: None,
        })?;
    crate::services::combat_crimewatch::crimewatch_timers::can_perform_remote_assistance_in_safety(
        ctx, char_id, sys_id, target_id,
    )?;
    Ok(sys_id)
}

/// Validates and projects a Remote Sensor Booster (`group 290`) or Remote Tracking Computer (`group 209`) onto `target_id`.
#[allow(clippy::too_many_arguments)]
pub fn apply_projected_remote_assistance(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    mod_type: &InvType,
    mod_state: &DogmaItemState,
    target_id_opt: Option<i64>,
    dist_m: f64,
) -> Result<(), BridgeRpcError> {
    let Some(target_id) = target_id_opt else {
        return Err(BridgeRpcError {
            code: "TargetRequired".into(),
            message: format!("{} requires a locked target", mod_type.name),
            client_error: None,
        });
    };
    let optimal = mod_state.get_attribute(54, &ctx.sde);
    let falloff = mod_state.get_attribute(2044, &ctx.sde);
    if optimal > 0.0 && dist_m > optimal + 2.0 * falloff + 1.0 {
        return Err(BridgeRpcError {
            code: "OutOfRange".into(),
            message: format!("{} target at {dist_m:.1}m exceeds optimal ({optimal:.1}m) + 2*falloff ({falloff:.1}m)", mod_type.name),
            client_error: None,
        });
    }
    let falloff_mult = if optimal <= 0.0 || dist_m <= optimal || falloff <= 0.0 {
        1.0
    } else {
        0.5_f64.powf(((dist_m - optimal) / falloff).powi(2))
    };

    // Enforce read-only safety level & resolve live system handle before any stateful mutations.
    let sys_id = precheck_projected_remote_assistance_safety(ctx, char_id, target_id)?;
    let Some(handle) = ctx
        .systems
        .find_ship_live_handle(target_id)
        .or_else(|| ctx.systems.find_ship_live_handle(ship_id))
        .or_else(|| ctx.systems.get_handle(sys_id))
    else {
        return Err(BridgeRpcError::from_client_error(
            eve_proto::ClientError::Internal(format!(
                "solar system {sys_id} actor unavailable for projected remote assistance"
            )),
        ));
    };

    let entry = if mod_type.group_id == 290 {
        ProjectedRemoteAssistance {
            source_ship_id: ship_id,
            module_id,
            module_type_id: mod_type.type_id,
            max_target_range_bonus_pct: mod_state.get_attribute(309, &ctx.sde) * falloff_mult,
            scan_resolution_bonus_pct: mod_state.get_attribute(566, &ctx.sde) * falloff_mult,
            sensor_strength_bonus_pct: mod_state.get_attribute(1027, &ctx.sde).max(mod_state.get_attribute(1028, &ctx.sde)) * falloff_mult,
            optimal_range_bonus_pct: 0.0,
            falloff_bonus_pct: 0.0,
            tracking_speed_bonus_pct: 0.0,
        }
    } else {
        ProjectedRemoteAssistance {
            source_ship_id: ship_id,
            module_id,
            module_type_id: mod_type.type_id,
            max_target_range_bonus_pct: 0.0,
            scan_resolution_bonus_pct: 0.0,
            sensor_strength_bonus_pct: 0.0,
            optimal_range_bonus_pct: mod_state.get_attribute(351, &ctx.sde) * falloff_mult,
            falloff_bonus_pct: mod_state.get_attribute(349, &ctx.sde) * falloff_mult,
            tracking_speed_bonus_pct: mod_state.get_attribute(767, &ctx.sde) * falloff_mult,
        }
    };
    if let Err(err) = handle.upsert_remote_assistance_sync(target_id, entry) {
        tracing::warn!(
            target_id,
            source_ship_id = ship_id,
            module_id,
            error = %err,
            "failed to upsert projected remote assistance in system actor"
        );
        return Err(BridgeRpcError::from_client_error(
            eve_proto::ClientError::Internal(err),
        ));
    }
    if let Err(err) = crate::services::combat_crimewatch::crimewatch_timers::evaluate_and_record_remote_assistance(
        ctx,
        char_id,
        ship_id,
        sys_id,
        target_id,
    ) {
        let _ = handle.remove_remote_assistance_by_module_sync(ship_id, module_id);
        return Err(err);
    }
    ctx.invalidate_and_push_fit(target_id);
    Ok(())
}

/// Applies V24 Bastion, Siege, Triage, CEHE, TSB, Entosis, Cargohold Rig, Wubble, and Remote Assistance Impedance attributes.
pub fn apply_tactical_module_ship_attributes(ctx: &ServerContext, ship_id: i64, attrs: &mut HashMap<u16, f64>) {
    let now_unix = ctx.now_unix_secs();
    let (owner_id, ship_type_id, active_mod_tids, online_mod_tids, tsb_penalty_active) = ctx.db.with_snapshot(|snap| {
        let Some(ship) = snap.items.get(&ship_id) else {
            return (0, 0, Vec::new(), Vec::new(), false);
        };
        let mut act = Vec::new();
        let mut onl = Vec::new();
        for item in snap.items.items_in_location(ship_id) {
            if matches!(item.flag as u16, 11..=34 | 92..=94) {
                if snap.module_online_states.get(&item.item_id).copied().unwrap_or(true) {
                    onl.push(item.type_id);
                    if snap.is_module_active_state(item.item_id) {
                        act.push(item.type_id);
                    }
                }
            }
        }
        let tsb_active = snap
            .combat_crimewatch_state
            .tsb_self_penalty_until
            .get(&ship_id)
            .is_some_and(|&u| now_unix < u);
        (ship.owner_id, ship.type_id, act, onl, tsb_active)
    });
    if ship_type_id == 0 {
        return;
    }

    if owner_id > 0 {
        if let Ok(fit) = ctx.get_or_rebuild_ship_fitting(owner_id, ship_id) {
            let eval_ctx = fit.evaluated_context(&ctx.sde);
            let dcd = eval_ctx.character.get_attribute(458, &ctx.sde);
            if dcd > 0.0 {
                attrs.insert(458, dcd);
            }
        }
    }

    let cargo_rig_count = online_mod_tids.iter().filter(|&&tid| ctx.sde.types.get(&tid).is_some_and(|t| t.group_id == 782)).count();
    if cargo_rig_count > 0 {
        if let Some(vel) = attrs.get_mut(&37) {
            *vel *= 0.90_f64.powi(cargo_rig_count as i32);
        }
    }

    if online_mod_tids.iter().any(|&tid| ctx.sde.types.get(&tid).is_some_and(|t| t.group_id == 1313)) {
        if let Some(vel) = attrs.get_mut(&37) {
            if *vel > 4_000.0 {
                *vel = 4_000.0;
            }
        }
    }

    for &mod_tid in active_mod_tids.iter() {
        if let Some(m_type) = ctx.sde.types.get(&mod_tid) {
            if m_type.effect_ids.contains(&6484) || matches!(mod_tid, 40714..=40718) {
                if let Some(&em) = m_type.default_attributes.get(&974) {
                    attrs.insert(113, em);
                }
                if let Some(&exp) = m_type.default_attributes.get(&975) {
                    attrs.insert(111, exp);
                }
                if let Some(&kin) = m_type.default_attributes.get(&976) {
                    attrs.insert(109, kin);
                }
                if let Some(&therm) = m_type.default_attributes.get(&977) {
                    attrs.insert(110, therm);
                }
            }
        }
    }

    if tsb_penalty_active {
        if let Some(sr) = attrs.get_mut(&564) {
            *sr *= 0.75;
        }
        for s_aid in 208..=211 {
            if let Some(v) = attrs.get_mut(&s_aid) {
                *v *= 0.75;
            }
        }
    }

    let has_bastion = active_mod_tids.contains(&33400);
    let has_siege_t1 = active_mod_tids.contains(&20280);
    let has_siege_t2 = active_mod_tids.contains(&4292);
    let has_triage_t1 = active_mod_tids.contains(&27951);
    let has_triage_t2 = active_mod_tids.contains(&4294);

    if has_bastion {
        attrs.insert(2135, 0.05);
        attrs.insert(2045, 0.0);
        attrs.insert(2112, 1.0);
        attrs.insert(2113, 1.0);
        attrs.insert(2115, 1.0);
    } else if has_siege_t1 || has_siege_t2 {
        let ew_res = if has_siege_t2 { 0.30 } else { 0.40 };
        attrs.insert(2135, 0.20);
        attrs.insert(2045, 0.0);
        attrs.insert(2112, ew_res);
        attrs.insert(2113, ew_res);
        attrs.insert(2114, 1.0);
        attrs.insert(1795, 0.0);
        if let Some(ship_t) = ctx.sde.types.get(&ship_type_id) {
            attrs.insert(4, ship_t.mass * 10.0);
        }
    } else if has_triage_t1 || has_triage_t2 {
        let ew_res = if has_triage_t2 { 0.30 } else { 0.40 };
        attrs.insert(2135, 0.20);
        attrs.insert(2045, 0.0);
        attrs.insert(2112, ew_res);
        attrs.insert(2113, ew_res);
        attrs.insert(1795, 0.0);
        attrs.insert(1271, 0.0);
        let bonus_targets = if has_triage_t2 { 5.0 } else { 4.0 };
        let base_targets = ctx.sde.types.get(&ship_type_id).and_then(|t| t.default_attributes.get(&192).copied()).unwrap_or(7.0);
        let cur_targets = attrs.get(&192).copied().unwrap_or(base_targets);
        if cur_targets < base_targets + bonus_targets {
            attrs.insert(192, base_targets + bonus_targets);
        }
        if let Some(ship_t) = ctx.sde.types.get(&ship_type_id) {
            attrs.insert(4, ship_t.mass * 10.0);
        }
    }

    let assist_mult = attrs.get(&2135).copied().unwrap_or(1.0);
    let proj_list = ctx.systems.ship_remote_assistance(ship_id);
    if !proj_list.is_empty() {
        let rs_extractors: [(u16, fn(&ProjectedRemoteAssistance) -> f64); 2] = [
            (76u16, |p: &ProjectedRemoteAssistance| p.max_target_range_bonus_pct),
            (564u16, |p: &ProjectedRemoteAssistance| p.scan_resolution_bonus_pct),
        ];
        for (aid, extract) in rs_extractors {
            let mut bonuses: Vec<f64> = proj_list.iter().map(|p| extract(p) * assist_mult).filter(|&v| v.abs() > 1e-6).collect();
            bonuses.sort_by(|a, b| b.abs().partial_cmp(&a.abs()).unwrap_or(std::cmp::Ordering::Equal));
            for (i, bonus) in bonuses.into_iter().enumerate() {
                if let Some(v) = attrs.get_mut(&aid) {
                    *v *= 1.0 + (bonus * eve_dogma::stacking_penalty_factor(i)) / 100.0;
                }
            }
        }
        let mut sensor_bonuses: Vec<f64> = proj_list.iter().map(|p| p.sensor_strength_bonus_pct * assist_mult).filter(|&v| v.abs() > 1e-6).collect();
        sensor_bonuses.sort_by(|a, b| b.abs().partial_cmp(&a.abs()).unwrap_or(std::cmp::Ordering::Equal));
        for (i, bonus) in sensor_bonuses.into_iter().enumerate() {
            let pen = eve_dogma::stacking_penalty_factor(i);
            for s_aid in 208..=211 {
                if let Some(v) = attrs.get_mut(&s_aid) {
                    *v *= 1.0 + (bonus * pen) / 100.0;
                }
            }
        }
    }

    if let Some(debuff) = ctx.systems.active_wubble_debuff_for_ship(ship_id) {
        if debuff.remaining_s > 0.0 {
            if let Some(v) = attrs.get_mut(&37) {
                *v *= debuff.velocity_multiplier;
            }
        }
    }
}

/// Applies projected Remote Tracking Computer bonuses (with stacking penalty and `remoteAssistanceImpedance`) to module attributes.
pub fn apply_projected_rtc_to_module_attrs(ctx: &ServerContext, ship_id: i64, mod_attrs: &mut HashMap<u16, f64>) {
    let proj_list = ctx.systems.ship_remote_assistance(ship_id);
    if proj_list.is_empty() {
        return;
    }
    let active_mod_tids: Vec<u32> = ctx.db.with_snapshot(|snap| {
        snap.items
            .items_in_location(ship_id)
            .filter(|i| snap.module_active_states.contains(&i.item_id))
            .map(|i| i.type_id)
            .collect()
    });
    let assist_mult = if active_mod_tids.contains(&33400) {
        0.05
    } else if active_mod_tids.iter().any(|&tid| matches!(tid, 20280 | 4292 | 27951 | 4294)) {
        0.20
    } else {
        1.0
    };
    let rtc_extractors: [(u16, fn(&ProjectedRemoteAssistance) -> f64); 3] = [
        (54u16, |p: &ProjectedRemoteAssistance| p.optimal_range_bonus_pct),
        (158u16, |p: &ProjectedRemoteAssistance| p.falloff_bonus_pct),
        (160u16, |p: &ProjectedRemoteAssistance| p.tracking_speed_bonus_pct),
    ];
    for (aid, extract) in rtc_extractors {
        let mut bonuses: Vec<f64> = proj_list.iter().map(|p| extract(p) * assist_mult).filter(|&v| v.abs() > 1e-6).collect();
        bonuses.sort_by(|a, b| b.abs().partial_cmp(&a.abs()).unwrap_or(std::cmp::Ordering::Equal));
        for (i, bonus) in bonuses.into_iter().enumerate() {
            if let Some(v) = mod_attrs.get_mut(&aid) {
                *v *= 1.0 + (bonus * eve_dogma::stacking_penalty_factor(i)) / 100.0;
            }
        }
    }
}

/// Activates a Target Spectrum Breaker / Signature Radius Suppressor (`group_id == 1154`, e.g. `4409`).
pub async fn activate_target_spectrum_breaker(
    ctx: &ServerContext,
    sys: &SystemHandle,
    _char_id: i64,
    ship_id: i64,
    module_id: i64,
    mod_type: &InvType,
    mod_state: &DogmaItemState,
) -> Result<PyRep, BridgeRpcError> {
    let cap_need = mod_state.get_attribute(6, &ctx.sde);
    let duration_s = (mod_state.get_attribute(3115, &ctx.sde).max(mod_state.get_attribute(73, &ctx.sde)) / 1000.0).max(12.0);
    let react_delay_s = (mod_state.get_attribute(669, &ctx.sde) / 1000.0).max(150.0);

    if let Ok(Some(cs)) = sys.get_combat_state(ship_id).await {
        if cs.capacitor + 1e-4 < cap_need {
            return Err(BridgeRpcError::not_enough_capacitor(
                Some(ship_id),
                &mod_type.name,
                cap_need,
                cs.capacitor,
                format!("Insufficient capacitor for {}: need {cap_need:.1} GJ", mod_type.name),
            ));
        }
        let _ = sys.set_capacitor(ship_id, (cs.capacitor - cap_need).max(0.0)).await;
    }

    let all_balls = sys.list_balls().await.unwrap_or_default();
    let mut locking_ships: Vec<(i64, f64)> = Vec::new();
    for b in &all_balls {
        if b.id != ship_id && is_combatant_ship_or_entity_ball(Some(&ctx.sde), Some(&ctx.db), b.id, b.type_id) {
            let locks = sys.get_target_locks(b.id).await.unwrap_or_default();
            if locks.iter().any(|l| l.target_id == ship_id) {
                let sensor_str = ctx.db.with_snapshot(|snap| {
                    snap.items.get(&b.id).and_then(|it| ctx.sde.types.get(&it.type_id)).map(|t| {
                        (208u16..=211).filter_map(|aid| t.default_attributes.get(&aid).copied()).fold(20.0_f64, f64::max)
                    }).unwrap_or(20.0)
                });
                locking_ships.push((b.id, sensor_str));
            }
        }
    }

    let num_locking = locking_ships.len();
    let sig_mult = mod_state.get_attribute(3114, &ctx.sde).clamp(0.1, 0.95);
    let base_mod_strength = (1.0 - sig_mult) * 25.0;
    let effective_mod_strength = base_mod_strength * (num_locking.max(1) as f64);

    let mut broken_ship_ids = Vec::new();
    let mut max_prob = 0.0_f64;
    for (locker_id, sensor_str) in locking_ships {
        let prob = effective_mod_strength / (effective_mod_strength + sensor_str.max(1.0));
        max_prob = max_prob.max(prob);
        if prob >= 0.50 {
            let _ = sys.remove_target_lock(locker_id, ship_id).await;
            broken_ship_ids.push(locker_id);
        }
    }

    let now_unix = ctx.now_unix_secs();
    let penalty_until = now_unix + (duration_s.round() as u64).max(12);
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .tsb_self_penalty_until
            .insert(ship_id, penalty_until);
        set_module_active_in_snap(snap, module_id, true);
    });
    ctx.record_module_reactivation_delay(ship_id, module_id, react_delay_s);
    ctx.invalidate_and_push_fit(ship_id);

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("active", PyRep::Bool(true)),
        ("lockingShipCount", PyRep::Integer(num_locking as i64)),
        ("lockbreakProbability", PyRep::Real(max_prob)),
        ("brokenLocks", PyRep::Integer(broken_ship_ids.len() as i64)),
        ("brokenLockShipIDs", PyRep::List(broken_ship_ids.into_iter().map(PyRep::Integer).collect())),
        ("selfSensorMultiplier", PyRep::Real(0.75)),
        ("sigRadiusMultiplier", PyRep::Real(sig_mult)),
    ]))
}

/// Activates an Automated Targeting System (`group_id == 96`, e.g. `1182` / `1436`).
#[allow(clippy::too_many_arguments)]
pub async fn activate_auto_targeting_system(
    ctx: &ServerContext,
    sys: &SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    _mod_type: &InvType,
    mod_state: &DogmaItemState,
    fit: &ShipFittingEngine,
) -> Result<PyRep, BridgeRpcError> {
    let hostile_range = mod_state.get_attribute(143, &ctx.sde).max(50_000.0);

    let ship_max = fit.ship.get_attribute(attr_ids::MAX_LOCKED_TARGETS, &ctx.sde).max(1.0) as usize;
    let skills = ctx.character_skill_levels(char_id);
    let tm_lvl = skills.get(&3429).copied().unwrap_or(0);
    let atm_lvl = skills.get(&3430).copied().unwrap_or(0);
    let max_locked = eve_dogma::compute_effective_max_locked_targets(ship_max, tm_lvl, atm_lvl);
    let max_range = fit.ship.get_attribute(attr_ids::MAX_TARGET_RANGE, &ctx.sde).min(hostile_range);
    let scan_res = fit.ship.get_attribute(attr_ids::SCAN_RESOLUTION, &ctx.sde).max(1.0);

    let all_balls = sys.list_balls().await.unwrap_or_default();
    let ship_pos = all_balls.iter().find(|b| b.id == ship_id).map(|b| b.position).unwrap_or(DVec3::ZERO);
    let current_locks = sys.get_target_locks(ship_id).await.unwrap_or_default();
    let mut locked_count = current_locks.len();

    let fleet_members: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut mems = vec![char_id];
        for fl in snap.fleets.values() {
            if fl.members.contains(&char_id) {
                mems.extend(fl.members.iter().copied());
            }
        }
        mems
    });

    let active_aggressors = sys.active_offensive_aggressors_on_sync(ship_id, Some(&ctx.sde));
    let mut candidates: Vec<(i64, f64, f64)> = Vec::new();
    for b in &all_balls {
        if b.id == ship_id || current_locks.iter().any(|l| l.target_id == b.id) {
            continue;
        }
        let dist = (b.position - ship_pos).length();
        if dist > max_range {
            continue;
        }
        if super::mining_phased_autotarget::is_auto_target_hostile_ball(ctx, sys, char_id, ship_id, b, &fleet_members, &active_aggressors).await {
            let sig = sys
                .get_combat_state(b.id)
                .await
                .ok()
                .flatten()
                .map(|cs| cs.signature_radius)
                .filter(|&s| s > 0.0)
                .or_else(|| {
                    ctx.sde
                        .types
                        .get(&b.type_id)
                        .and_then(|t| t.default_attributes.get(&552).copied())
                        .filter(|&s| s > 0.0)
                })
                .unwrap_or(b.radius);
            candidates.push((b.id, dist, sig));
        }
    }
    candidates.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));

    let mut auto_locked = Vec::new();
    for (tid, _dist, sig) in candidates {
        if locked_count >= max_locked { break; }
        let lock_time_ms = eve_destiny::combat::compute_lock_time_seconds(scan_res, sig) * 1000.0;
        if sys.add_target_lock(ship_id, TargetLock {
            target_id: tid,
            lock_time_ms,
            remaining_lock_ms: lock_time_ms,
            locked: false,
            max_range_m: Some(max_range),
        }).await.is_ok() {
            locked_count += 1;
            auto_locked.push((tid, lock_time_ms));
        }
    }
    set_module_active_in_db(ctx, module_id, true);
    let _ = ctx.invalidate_and_push_fit(ship_id);
    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("active", PyRep::Bool(true)),
        ("maxLockedTargets", PyRep::Integer(max_locked as i64)),
        ("lockingCount", PyRep::Integer(auto_locked.len() as i64)),
        ("autoLockingTargetIDs", PyRep::List(auto_locked.iter().map(|&(id, _)| PyRep::Integer(id)).collect())),
        ("lockTimesMs", PyRep::List(auto_locked.iter().map(|&(_, ms)| PyRep::Real(ms)).collect())),
    ]))
}

/// Validates wormhole jump eligibility for `ship_id` (blocking Bastion and other immobilizing modules).
pub async fn prepare_ship_for_wormhole_jump(
    ctx: &ServerContext,
    _old_handle: &SystemHandle,
    _char_id: i64,
    ship_id: i64,
    _current_ball: &mut Ball,
) -> Result<bool, BridgeRpcError> {
    check_ship_navigation_lock(ctx, ship_id, "jump wormhole")?;

    let blocking_mod = ctx.db.with_snapshot(|snap| {
        let mut blocking = None;
        for item in snap.items.items_in_location(ship_id) {
            if snap.module_active_states.contains(&item.item_id) {
                if matches!(item.type_id, 33400 | 20280 | 4292 | 27951 | 4294 | 28583 | 42890 | 58945 | 58950 | 62590 | 62591 | 34593 | 34595) {
                    blocking = Some(item.type_id);
                    break;
                }
            }
        }
        blocking
    });

    if let Some(block_tid) = blocking_mod {
        return Err(BridgeRpcError { code: "CannotJumpWormholeWhileImmobilized".into(), message: format!("Cannot jump wormhole while immobilizing module (type {block_tid}) is active"), client_error: None });
    }
    Ok(false)
}

#[path = "tactical_modules_superweapon_ops.rs"]
mod superweapon_ops;
pub use superweapon_ops::*;

/// Handles Entosis Link (`group 1313`) activation, warm-up cycle, and contest rules.
pub async fn handle_entosis_link_activation(
    ctx: &ServerContext,
    sys: &SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    mod_type: &InvType,
    target_id_opt: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    let Some(target_id) = target_id_opt else {
        return Err(BridgeRpcError { code: "TargetRequired".into(), message: "Entosis Link requires a locked target sovereignty structure or node".into(), client_error: None });
    };

    let (ship_group_id, side_id, is_vulnerable, adm, stront_avail_id, existing_link) = ctx.db.with_snapshot(|snap| {
        let sg = snap.items.get(&ship_id).and_then(|s| ctx.sde.types.get(&s.type_id)).map(|t| t.group_id).unwrap_or(0);
        let ch = snap.characters.get(&char_id);
        let side = ch.and_then(|c| c.alliance_id).or_else(|| ch.map(|c| c.corporation_id)).unwrap_or(char_id);
        let sys_id = ch.map(|c| c.solar_system_id).unwrap_or(0);
        let adm_val = snap.system_states.get(&sys_id).map(|st| crate::services::sov_services::calculate_adm(st.military_index, st.industrial_index, st.strategic_index)).unwrap_or(1.0);
        let vuln_item = snap.items.get(&target_id).and_then(|i| i.dynamic_attributes.get(&2110).copied()).unwrap_or(1.0) > 0.0;
        let vuln_struct = snap.structures.get(&target_id).map(|s| !matches!(s.state.as_str(), "ShieldReinforced" | "ArmorReinforced" | "Invulnerable")).unwrap_or(true);
        let stront_opts = eve_db::ConsumeExactOptions {
            policy: eve_db::ItemClassPolicy::StackableCommodity,
            active_ship_id: Some(ship_id),
            ..eve_db::ConsumeExactOptions::for_character_stack(char_id)
        };
        let stront_id = snap
            .items
            .items_in_location(ship_id)
            .filter(|i| {
                i.type_id == 16275
                    && i.quantity >= 1
                    && snap.validate_item_for_consumption(i, &stront_opts).is_ok()
            })
            .map(|i| i.item_id)
            .min();
        let existing = snap
            .sov_runtime
            .entosis_active_links
            .get(&ship_id)
            .map(|e| (e.module_id, e.expires_unix));
        (sg, side, vuln_item && vuln_struct, adm_val, stront_id, existing)
    });

    if ship_group_id == 831 {
        return Err(BridgeRpcError { code: "InterceptorCannotActivateEntosis".into(), message: "Interceptors (group 831) cannot activate Entosis Links".into(), client_error: None });
    }
    if !is_vulnerable {
        return Err(BridgeRpcError { code: "TargetNotVulnerable".into(), message: format!("Target {target_id} is outside its vulnerability window"), client_error: None });
    }

    let now_unix = ctx.now_unix_secs();
    if let Some((existing_module_id, existing_expires_unix)) = existing_link {
        if now_unix < existing_expires_unix {
            if existing_module_id != module_id {
                return Err(BridgeRpcError { code: "MaxGroupActiveExceeded".into(), message: "Only 1 Entosis Link can be active per ship".into(), client_error: None });
            }
            return Err(BridgeRpcError { code: "ModuleAlreadyActive".into(), message: "Entosis Link is already cycling".into(), client_error: None });
        }
    }

    let Some(stront_item_id) = stront_avail_id else {
        return Err(BridgeRpcError { code: "InsufficientFuel".into(), message: "Entosis Link requires 1 Strontium Clathrates (16275) per cycle".into(), client_error: None });
    };
    ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(owner) = snap.items.get(&stront_item_id).map(|i| i.owner_id) {
            snap.consume_exact_item_quantity(
                stront_item_id,
                1,
                eve_db::ConsumeExactOptions {
                    policy: eve_db::ItemClassPolicy::StackableCommodity,
                    active_ship_id: Some(ship_id),
                    ..eve_db::ConsumeExactOptions::for_character_stack(char_id)
                },
            )
            .map_err(|e| BridgeRpcError {
                code: "InsufficientFuel".into(),
                message: e.to_string(),
                client_error: None,
            })?;
            let _ = owner;
        }
        snap.module_active_states.insert(module_id);
        Ok::<(), BridgeRpcError>(())
    })?;

    let is_capital = matches!(ship_group_id, 30 | 485 | 547 | 659 | 883 | 1538 | 4594);
    let base_cycle_s = mod_type.default_attributes.get(&73).copied().unwrap_or(300_000.0) / 1000.0;
    let cycle_duration_s = if is_capital { base_cycle_s * 5.0 } else { base_cycle_s };
    let entosis_vel_cap = mod_type.default_attributes.get(&2033).copied().filter(|&v| v > 0.0).unwrap_or(4_000.0);

    let _ = sys
        .modify_combat_state(ship_id, move |cs| {
            cs.warp_scramble_strength = cs.warp_scramble_strength.max(100);
            cs.max_velocity_cap = Some(
                cs.max_velocity_cap
                    .map_or(entosis_vel_cap, |c| c.min(entosis_vel_cap)),
            );
            if is_capital {
                cs.disallow_assistance = true;
            }
        })
        .await;
    if let Ok(Some((_, ball))) = sys.get_ball_snapshot(ship_id).await {
        if ball.max_velocity > entosis_vel_cap {
            let _ = sys.set_ball_max_velocity(ship_id, entosis_vel_cap).await;
        }
    }

    let (cycle_index, is_warmup, is_paused, capture_rate, capture_time_s, replaced_module_id) =
        ctx.db.with_mut_snapshot(|snap| {
            let c_idx = snap
                .sov_runtime
                .entosis_target_cycles
                .entry((target_id, ship_id))
                .and_modify(|c| *c += 1)
                .or_insert(1);
            let cycle_index = *c_idx;
            let is_warmup = cycle_index == 1;
            let expires_unix = now_unix + (cycle_duration_s.round() as u64);
            let replaced_module_id = snap
                .sov_runtime
                .entosis_active_links
                .insert(
                    ship_id,
                    ActiveEntosisLinkState {
                        ship_id,
                        char_id,
                        side_id,
                        module_id,
                        target_id,
                        cycle_index,
                        cycle_duration_s,
                        started_unix: now_unix,
                        expires_unix,
                        is_capital,
                    },
                )
                .map(|old| old.module_id)
                .filter(|&old_id| old_id != module_id);
            let mut active_sides = Vec::new();
            for link in snap.sov_runtime.entosis_active_links.values() {
                if link.target_id == target_id
                    && link.cycle_index >= 2
                    && now_unix < link.expires_unix
                    && !active_sides.contains(&link.side_id)
                {
                    active_sides.push(link.side_id);
                }
            }
            let paused = active_sides.len() > 1;
            let rate = if is_warmup || paused { 0.0 } else { 1.0 };
            (cycle_index, is_warmup, paused, rate, 600.0 * adm, replaced_module_id)
        });
    if let Some(old_mod_id) = replaced_module_id {
        sys.unregister_external_active_module_sync(ship_id, old_mod_id);
        set_module_active_in_db(ctx, old_mod_id, false);
    }
    sys.register_external_active_module_sync(ship_id, module_id);

    let _ = ctx.invalidate_and_push_fit(ship_id);
    ctx.persist_server_runtime_to_db();

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)), ("targetID", PyRep::Integer(target_id)), ("active", PyRep::Bool(true)),
        ("strontiumConsumed", PyRep::Integer(1)), ("cycleDurationSeconds", PyRep::Real(cycle_duration_s)),
        ("maxVelocityCap", PyRep::Real(4_000.0)), ("disallowAssistance", PyRep::Bool(is_capital)),
        ("cannotWarp", PyRep::Bool(true)), ("cannotCloak", PyRep::Bool(true)), ("cannotDockOrJump", PyRep::Bool(true)),
        ("cycleIndex", PyRep::Integer(cycle_index as i64)), ("isWarmupCycle", PyRep::Bool(is_warmup)),
        ("isWarmup", PyRep::Bool(is_warmup)), ("progressDelta", PyRep::Real(capture_rate)),
        ("structureContested", PyRep::Bool(!is_warmup)), ("isPaused", PyRep::Bool(is_paused)), ("contested", PyRep::Bool(is_paused)),
        ("remoteAssistanceImpedance", PyRep::Real(if is_capital { 0.15 } else { 1.0 })),
        ("captureRateMultiplier", PyRep::Real(capture_rate)), ("captureTimeSeconds", PyRep::Real(capture_time_s)),
    ]))
}

fn set_module_active_in_snap(snap: &mut eve_db::WorldStateSnapshot, module_id: i64, active: bool) {
    if active {
        snap.module_active_states.insert(module_id);
    } else {
        snap.module_active_states.remove(&module_id);
    }
}

fn set_module_active_in_db(ctx: &ServerContext, module_id: i64, active: bool) {
    ctx.db
        .with_mut_snapshot(|snap| set_module_active_in_snap(snap, module_id, active));
}

/// Applies Command Burst (`group_id == 1770`) fleet `dbuffs` with V24 range, strength, duration, reload, Omega clone, and Industrial Core bonuses.
#[allow(clippy::too_many_arguments)]
pub async fn activate_command_burst(
    ctx: &ServerContext, sys: &SystemHandle, char_id: i64, ship_id: i64, sys_id: u32,
    module_id: i64, mod_type: &InvType, mod_state: &DogmaItemState, charge_tid_opt: Option<TypeId>, fit: &ShipFittingEngine,
) -> Result<PyRep, BridgeRpcError> {
    let (clone_grade, ship_type_id, ship_group_id, active_burst_count, cmd_rig_bonus, active_ind_core_tid) = ctx.db.with_snapshot(|snap| {
        let cg = snap.characters.get(&char_id).map(|c| c.clone_grade).unwrap_or(1);
        let s_tid = snap.items.get(&ship_id).map(|s| s.type_id).unwrap_or(0);
        let s_grp = ctx.sde.types.get(&s_tid).map(|t| t.group_id).unwrap_or(0);
        let (mut act_bursts, mut rig_bonus, mut ind_core) = (0usize, 0usize, None);
        for item in snap
            .items
            .items_in_location(ship_id)
            .filter(|i| snap.module_online_states.get(&i.item_id).copied().unwrap_or(true))
        {
            if let Some(t) = ctx.sde.types.get(&item.type_id) {
                if t.effect_ids.contains(&6766) { rig_bonus += t.default_attributes.get(&2542).copied().unwrap_or(1.0).round() as usize; }
                if snap.module_active_states.contains(&item.item_id) {
                    if t.group_id == 1770 && item.item_id != module_id { act_bursts += 1; }
                    if matches!(item.type_id, 28583 | 42890 | 58945 | 58950 | 62590 | 62591) { ind_core = Some(item.type_id); }
                }
            }
        }
        (cg, s_tid, s_grp, act_bursts, rig_bonus, ind_core)
    });

    if clone_grade == 0 { return Err(BridgeRpcError { code: "OmegaRequiredForCommandBurst".into(), message: "Alpha clones cannot activate Command Burst modules".into(), client_error: None }); }
    super::mining_phased_autotarget::ensure_command_burst_hull_allowed(&ctx.sde, mod_type, ship_type_id)?;
    let max_active_allowed = 2 + cmd_rig_bonus;
    if active_burst_count >= max_active_allowed { return Err(BridgeRpcError { code: "MaxGroupActiveExceeded".into(), message: format!("Cannot activate more than {max_active_allowed} Command Burst module(s) without additional Command Processor rigs"), client_error: None }); }

    let allowed_charge_groups: Vec<u32> = [604u16, 605, 606, 609, 610]
        .into_iter().filter_map(|aid| mod_type.default_attributes.get(&aid).map(|&v| v as u32)).filter(|&g| g > 0).collect();
    let is_valid_charge_type = |tid: TypeId| {
        ctx.sde.types.get(&tid).is_some_and(|t| {
            if allowed_charge_groups.is_empty() { matches!(t.group_id, 1769 | 1771 | 1772 | 1773 | 1774 | 4905) } else { allowed_charge_groups.contains(&t.group_id) }
        })
    };
    let (charge_tid, charge_item_id_opt) = ctx.db.with_snapshot(|snap| {
        let mod_flag = snap.items.get(&module_id).map(|i| i.flag);
        let is_slot_burst_charge = |i: &eve_db::InventoryItemRecord| {
            let opts = eve_db::ConsumeExactOptions {
                reject_fitted: false,
                active_ship_id: Some(ship_id),
                ..eve_db::ConsumeExactOptions::for_owner_exact(
                    Some(char_id),
                    i.owner_id,
                    eve_db::ItemClassPolicy::ExactAssembledItem,
                )
            };
            i.location_id == ship_id
                && i.item_id != module_id
                && Some(i.flag) == mod_flag
                && i.quantity > 0
                && is_valid_charge_type(i.type_id)
                && snap.validate_item_for_consumption(i, &opts).is_ok()
        };
        // Prefer an exact match with `charge_tid_opt`, falling back to any compatible burst charge
        // physically loaded in the module's slot if `charge_tid_opt` held a stale cached type ID.
        if let Some(mf) = mod_flag {
            if let Some(found) = snap
                .items
                .items_in_location_with_flag(ship_id, mf)
                .filter(|i| is_slot_burst_charge(i) && charge_tid_opt.is_none_or(|req| i.type_id == req))
                .min_by_key(|i| i.item_id)
                .or_else(|| {
                    snap.items
                        .items_in_location_with_flag(ship_id, mf)
                        .filter(|i| is_slot_burst_charge(i))
                        .min_by_key(|i| i.item_id)
                })
            {
                (Some(found.type_id), Some(found.item_id))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        }
    });
    let Some(c_tid) = charge_tid else {
        let has_wrong_group_in_slot = ctx.db.with_snapshot(|snap| {
            snap.items.get(&module_id).map(|i| i.flag).is_some_and(|mf| {
                snap.items
                    .items_in_location_with_flag(ship_id, mf)
                    .any(|i| i.item_id != module_id && i.quantity > 0)
            })
        });
        if has_wrong_group_in_slot {
            return Err(BridgeRpcError { code: "InvalidChargeGroup".into(), message: format!("Loaded charge is incompatible with {}", mod_type.name), client_error: None });
        }
        return Err(BridgeRpcError::no_charges_loaded(
            mod_type.type_id as i64,
            "Command Burst module requires a loaded Command Burst charge",
        ));
    };
    if !is_valid_charge_type(c_tid) {
        return Err(BridgeRpcError { code: "InvalidChargeGroup".into(), message: format!("Charge {c_tid} is incompatible with {}", mod_type.name), client_error: None });
    }

    let skills = &fit.character_skills;
    let is_t2_module = mod_type.default_attributes.get(&422).copied().unwrap_or(1.0) >= 2.0;
    let is_mining_burst = matches!(mod_type.type_id, 42528 | 43551) || mod_type.name.contains("Mining Foreman");

    let (command_skill_id, specialist_skill_id) = if is_mining_burst { (22536u32, 22552u32) }
        else if matches!(mod_type.type_id, 42526 | 43555) || mod_type.name.contains("Shield") { (3350, 3351) }
        else if matches!(mod_type.type_id, 42525 | 43553) || mod_type.name.contains("Armor") { (3352, 3353) }
        else if matches!(mod_type.type_id, 42529 | 43556) || mod_type.name.contains("Skirmish") { (3349, 3355) }
        else { (20494, 20495) };
    let command_lvl = skills.get(&command_skill_id).copied().unwrap_or(0).min(5);
    let specialist_lvl = skills.get(&specialist_skill_id).copied()
        .or_else(|| mod_type.default_attributes.get(&184).and_then(|&sid| skills.get(&(sid as u32)).copied()))
        .unwrap_or(0).min(5);
    if is_t2_module && specialist_lvl == 0 {
        return Err(BridgeRpcError { code: "SkillMissing".into(), message: format!("Tech II Command Burst {} requires Specialist skill {specialist_skill_id}", mod_type.name), client_error: None });
    }

    let wing_cmd_lvl = skills.get(&11574).or_else(|| skills.get(&11572)).copied().unwrap_or(0).min(5);
    let fleet_cmd_lvl = skills.get(&24764).or_else(|| skills.get(&3354)).copied().unwrap_or(0).min(5);
    let ind_cmd_lvl = skills.get(&29637).copied().unwrap_or(0).min(5) as f64;
    let cap_ind_lvl = skills.get(&28374).copied().unwrap_or(0).min(5) as f64;
    let ship_range_mult = match ship_group_id {
        30 | 547 | 659 | 1538 => 3.00, 540 => 2.00,
        883 => 1.50 * if is_mining_burst { 1.0 + 0.05 * cap_ind_lvl } else { 1.0 },
        941 if ship_type_id == 28606 => 2.00 * if is_mining_burst { 1.0 + 0.05 * ind_cmd_lvl } else { 1.0 },
        941 => 1.50 * if is_mining_burst { 1.0 + 0.05 * ind_cmd_lvl } else { 1.0 },
        419 | 963 => 1.50, _ => 1.0,
    };
    let ind_core_range_bonus = match active_ind_core_tid {
        Some(62590) => 0.45, Some(62591) => 0.60, Some(58945) => 0.75, Some(58950) => 1.00, Some(28583) => 2.00, Some(42890) => 2.50, _ => 0.0,
    };
    let aoe_range = 15_000.0 * ship_range_mult * (1.0 + 0.10 * (wing_cmd_lvl as f64)) * (1.0 + 0.05 * (fleet_cmd_lvl as f64)) * (1.0 + ind_core_range_bonus);
    let cycle_duration_s = 15.0 * (1.0 + 0.10 * (command_lvl as f64));

    let mod_strength_bonus = if is_t2_module { 0.25 } else { 0.0 };
    let ship_strength_bonus = match ship_group_id {
        540 => 0.04 * (skills.get(&33095).copied().unwrap_or(0).min(5) as f64),
        1534 => 0.02 * (skills.get(&37615).copied().unwrap_or(0).min(5) as f64),
        883 if is_mining_burst => 0.05 * cap_ind_lvl,
        941 if is_mining_burst && ship_type_id == 28606 => 0.03 * ind_cmd_lvl,
        941 if is_mining_burst => 0.02 * ind_cmd_lvl,
        _ => 0.0,
    };
    let has_mindlink = fit.implants.iter().any(|&imp_tid| ctx.sde.types.get(&imp_tid).is_some_and(|t| t.name.contains("Mindlink")));
    let mindlink_strength_bonus = if has_mindlink { 0.25 } else { 0.0 };
    let ind_core_strength_bonus = if is_mining_burst {
        match active_ind_core_tid {
            Some(62590) => 0.05, Some(62591) => 0.075, Some(58945) => 0.10, Some(58950) => 0.15, Some(28583) => 0.30, Some(42890) => 0.35, _ => 0.0,
        }
    } else { 0.0 };
    let total_strength_mult = (1.0 + 0.10 * (specialist_lvl as f64)) * (1.0 + mod_strength_bonus) * (1.0 + ship_strength_bonus) * (1.0 + mindlink_strength_bonus) * (1.0 + ind_core_strength_bonus);
    let buff_duration_s = 60.0 * (1.0 + 0.10 * (command_lvl as f64)) * (1.0 + if has_mindlink { 0.25 } else { 0.0 });
    let cbs_lvl = skills.get(&3354).or_else(|| skills.get(&43728)).copied().unwrap_or(0).min(5);
    let reload_time_s = 60.0 * (1.0 - 0.10 * (cbs_lvl as f64));
    let now_unix = ctx.now_unix_secs();
    let expires_at_unix = now_unix + (buff_duration_s.round() as u64);

    let mut raw_buffs: Vec<(u32, f64)> = Vec::new();
    if let Some(c_type) = ctx.sde.types.get(&c_tid) {
        for (id_attr, mult_attr, mod_val_attr) in [(2468u16, 2596u16, 2469u16), (2470, 2597, 2471), (2472, 2598, 2473), (2536, 2599, 2537)] {
            let dbuff_id = c_type.default_attributes.get(&id_attr).copied().unwrap_or(0.0) as u32;
            if dbuff_id > 0 {
                let mod_val = mod_state.get_attribute(mod_val_attr, &ctx.sde);
                let mult = c_type.default_attributes.get(&mult_attr).copied().unwrap_or(0.0);
                let val = if mod_val < 0.0 { mod_val } else { mult * total_strength_mult };
                raw_buffs.push((dbuff_id, val));
            }
        }
    }
    let primary_buff_strength = raw_buffs.first().map(|&(_, v)| v).unwrap_or(0.0);
    let candidate_ship_ids: Vec<(i64, i64)> = ctx.db.with_snapshot(|snap| {
        let mut fleet_chars = vec![char_id];
        for fl in snap.fleets.values().filter(|fl| fl.members.contains(&char_id)) {
            for &m_id in &fl.members {
                if !fleet_chars.contains(&m_id) && (fl.member_details.is_empty() || is_in_fleet_boost_scope(fl, char_id, m_id)) {
                    fleet_chars.push(m_id);
                }
            }
        }
        let mut ships: Vec<(i64, i64)> = fleet_chars.into_iter().filter_map(|cid| {
            let ch = snap.characters.get(&cid)?;
            (ch.solar_system_id == sys_id && ch.station_id.is_none() && ch.structure_id.is_none() && ch.active_ship_id > 0).then_some((cid, ch.active_ship_id))
        }).collect();
        if !ships.iter().any(|&(_, sid)| sid == ship_id) { ships.push((char_id, ship_id)); }
        ships
    });
    let sys_sec = ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(0.0);
    let now_unix_burst = ctx.now_unix();
    let safety = crate::services::combat_crimewatch::char_safety_level(ctx, char_id)
        .unwrap_or(crate::services::combat_crimewatch::SafetyLevel::Green);
    let mut trigger_suspect = false;
    let mut criminal_beneficiary: Option<i64> = None;
    let booster_pos = sys.get_ball_snapshot(ship_id).await.ok().flatten().map(|(_, b)| b.position).unwrap_or(DVec3::ZERO);
    let mut affected_ships = Vec::new();
    for (member_char_id, member_ship_id) in candidate_ship_ids {
        if affected_ships.len() >= 256 { break; }
        let in_range = if member_ship_id == ship_id { true }
            else if let Ok(Some((_, m_ball))) = sys.get_ball_snapshot(member_ship_id).await { (m_ball.position - booster_pos).length() <= aoe_range }
            else { false };
        if !in_range { continue; }
        if sys_sec > 0.0 && member_char_id != char_id {
            let (m_crim, m_susp) = {
                let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                let st = cw.get_or_create(member_char_id);
                (st.is_criminal(now_unix_burst), st.is_suspect(now_unix_burst))
            };
            let has_pvp_timer = crate::sp6_lifecycle::has_active_pvp_timer(ctx, member_char_id, now_unix_burst);
            let (has_unshared_le, same_corp_or_alliance, is_outlaw) = ctx.db.with_snapshot(|snap| {
                let unshared = has_pvp_timer
                    && crate::services::combat_crimewatch::has_unshared_limited_engagement_in_snap(
                        snap,
                        char_id,
                        member_char_id,
                        now_unix_burst,
                    );
                let b = snap.characters.get(&char_id);
                let m = snap.characters.get(&member_char_id);
                let same = b.zip(m).is_some_and(|(b, m)| b.corporation_id == m.corporation_id || (b.alliance_id.is_some() && b.alliance_id == m.alliance_id));
                (unshared, same, m.is_some_and(|rec| rec.security_status <= -4.95))
            });
            let war_interference = !same_corp_or_alliance && crate::services::combat_crimewatch::crimewatch_timers::is_war_interference_assistance(ctx, char_id, member_char_id, now_unix_burst);
            if m_crim {
                if safety != crate::services::combat_crimewatch::SafetyLevel::Red { continue; }
                criminal_beneficiary.get_or_insert(member_char_id);
            } else if sys_sec >= 0.45 && (has_unshared_le || war_interference) {
                continue; // High-sec Command Bursts exclude unshared LE/war-engaged fleetmates without blocking
            } else if m_susp || (sys_sec >= 0.45 && is_outlaw) || (sys_sec < 0.45 && (has_unshared_le || war_interference)) {
                if safety == crate::services::combat_crimewatch::SafetyLevel::Green { continue; }
                trigger_suspect = true;
            }
        }
        affected_ships.push((member_char_id, member_ship_id));
    }
    ctx.db.try_with_mut_snapshot(|snap| {
        let exhausted = if let Some(cid) = charge_item_id_opt {
            let owner = snap.items.get(&cid).map(|ci| ci.owner_id).ok_or_else(|| {
                BridgeRpcError::no_charges_loaded(
                    mod_type.type_id as i64,
                    "Command Burst module charge is missing",
                )
            })?;
            let opts = eve_db::ConsumeExactOptions {
                reject_fitted: false,
                active_ship_id: Some(ship_id),
                ..eve_db::ConsumeExactOptions::for_owner_exact(
                    Some(char_id),
                    owner,
                    eve_db::ItemClassPolicy::ExactAssembledItem,
                )
            };
            snap.consume_exact_item_quantity(cid, 1, opts)
                .map_err(|e| BridgeRpcError::no_charges_loaded(mod_type.type_id as i64, e.to_string()))?
                .is_none()
        } else {
            true
        };
        snap.module_active_states.insert(module_id);
        if exhausted { snap.module_active_charges.remove(&module_id); } else { snap.module_active_charges.insert(module_id, c_tid); }
        Ok(())
    })?;
    let concord_suppressed = crate::services::combat_npc_police::is_concord_suppressed_in_system(ctx, sys_id);
    {
        let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
        cw.trigger_weapon_timer(char_id, now_unix_burst);
        if let Some(beneficiary_id) = criminal_beneficiary {
            let eff_sec = if concord_suppressed { 0.0 } else { f64::from(sys_sec) };
            let _ = cw.handle_criminal_remote_assistance(char_id, beneficiary_id, ship_id, sys_id, eff_sec, now_unix_burst);
        } else if trigger_suspect {
            cw.trigger_suspect_flag(char_id, now_unix_burst);
            let st = cw.get_or_create(char_id);
            st.pvp_timer_until_unix = st.pvp_timer_until_unix.max(now_unix_burst.saturating_add(900));
        }
    }
    crate::services::combat_crimewatch::crimewatch_timers::emit_crimewatch_timer_notifications(ctx, char_id, now_unix_burst);
    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        for &(_, target_sid) in &affected_ships {
            let list = dbuffs.entry(target_sid).or_default();
            for &(dbuff_id, val) in &raw_buffs {
                list.retain(|e| !(e.dbuff_id == dbuff_id && e.source_module_id == module_id));
                list.push(ActiveDbuffEntry { dbuff_id, value: val, expires_at_unix, source_module_id: module_id });
            }
        }
    });
    let dbuff_id_reps: Vec<PyRep> = raw_buffs.iter().map(|&(id, _)| PyRep::Integer(id as i64)).collect();
    let affected_ship_reps: Vec<PyRep> = affected_ships.iter().map(|&(_, sid)| PyRep::Integer(sid)).collect();
    let affected_member_reps: Vec<PyRep> = affected_ships.iter().map(|&(cid, _)| PyRep::Integer(cid)).collect();
    for &(member_cid, member_sid) in &affected_ships {
        let _ = ctx.invalidate_and_push_fit(member_sid);
        ctx.emit_typed(
            NotificationTarget::Character(member_cid),
            OnDbuffUpdated {
                ship_id: member_sid,
            },
        );
    }
    crate::services::notify_emitters_space_dungeons::emit_fleet_boosted(ctx, char_id, mod_type.type_id, affected_ships.len());

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)), ("active", PyRep::Bool(true)), ("chargeTypeID", PyRep::Integer(c_tid as i64)),
        ("dbuffIDs", PyRep::List(dbuff_id_reps)), ("affectedShipIDs", PyRep::List(affected_ship_reps)), ("affectedMemberIDs", PyRep::List(affected_member_reps)),
        ("buffStrength", PyRep::Real(primary_buff_strength)), ("buffStrengthMultiplier", PyRep::Real(total_strength_mult)), ("burstStrengthMultiplier", PyRep::Real(total_strength_mult)),
        ("buffDurationSeconds", PyRep::Real(buff_duration_s)), ("durationSeconds", PyRep::Real(cycle_duration_s)), ("cycleDurationSeconds", PyRep::Real(cycle_duration_s)),
        ("reloadTimeSeconds", PyRep::Real(reload_time_s)), ("expiresAtUnix", PyRep::Integer(expires_at_unix as i64)),
        ("aoeRangeMeters", PyRep::Real(aoe_range)), ("aoeRange", PyRep::Real(aoe_range)),
    ]))
}

/// Secure fallback handler for fleet Command Burst (`group 1770`) `dogmaIM.Activate` / `Deactivate`
/// when the active ship ball is spawned in space without a full hull `InventoryItemRecord` (`#477`).
///
/// `in_boost_scope` checks whether a fleetmate falls within the booster's command hierarchy scope
/// and is evaluated only for `"Activate"`; `"Deactivate"` never projects fleet boosts.
pub(in crate::services) async fn handle_fleet_burst_fallback_with_scope<F>(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    in_boost_scope: F,
) -> Option<Result<PyRep, BridgeRpcError>>
where
    F: Fn(&eve_db::FleetRecord, i64, i64) -> bool,
{
    if service != "dogmaIM"
        || !matches!(method, "Activate" | "Deactivate")
        || session.fleet_id.is_none()
    {
        return None;
    }
    let module_id = crate::router::RpcArgs::positional(args)
        .get_raw(0, "")
        .and_then(|a| a.as_i64())
        .filter(|&id| id > 0)?;
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    let active_ship_opt = session.ship_id.filter(|&id| id > 0);
    if let Some(sid) = active_ship_opt {
        if ctx.db.with_snapshot(|s| s.structures.contains_key(&sid))
            || ctx.get_or_rebuild_ship_fitting(char_id, sid).is_ok()
        {
            // Defer to full Upwell / tactical_modules / fitting_module_cycles handling.
            return None;
        }
    }

    let is_burst_module = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&module_id)
            .and_then(|it| ctx.sde.types.get(&it.type_id))
            .is_some_and(|t| t.group_id == GROUP_COMMAND_BURST)
    });
    if !is_burst_module {
        return None;
    }

    if session.station_id.is_some() || session.structure_id.is_some() {
        let msg = "Cannot activate or deactivate command burst modules while docked";
        return Some(Err(BridgeRpcError::with_client_error(
            "ShipDocked",
            msg,
            eve_proto::ClientError::CustomInfo(format!("ShipDocked: {msg}")),
        )));
    }
    let Some(active_ship_id) = active_ship_opt else {
        let msg = "Session has no active ship";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoActiveShip",
            msg,
            eve_proto::ClientError::CustomInfo(format!("NoActiveShip: {msg}")),
        )));
    };
    let Some(sys_id) = session.solar_system_id.filter(|&id| id > 0) else {
        let msg = "Session has no active solarSystemID";
        return Some(Err(BridgeRpcError::with_client_error(
            "NoSolarSystem",
            msg,
            eve_proto::ClientError::CustomInfo(format!("NoSolarSystem: {msg}")),
        )));
    };

    let burst_check = ctx.db.with_snapshot(|snap| -> Result<(Option<u32>, f64), BridgeRpcError> {
        if let Some(ship_item) = snap.items.get(&active_ship_id) {
            if ship_item.owner_id != char_id {
                let msg = "Active ship does not belong to caller";
                return Err(BridgeRpcError::with_client_error(
                    "ShipOwnershipViolation",
                    msg,
                    eve_proto::ClientError::CustomInfo(format!("ShipOwnershipViolation: {msg}")),
                ));
            }
        }
        let Some(mod_item) = snap.items.get(&module_id) else {
            return Err(BridgeRpcError::module_not_found(
                module_id,
                Some(active_ship_id),
                None,
                false,
                "Command burst module not found",
            ));
        };
        if mod_item.owner_id != char_id || mod_item.location_id != active_ship_id {
            let msg = "Command burst module is not owned by caller and fitted to active ship";
            return Err(BridgeRpcError::with_client_error(
                "ModuleNotOwnedByShip",
                msg,
                eve_proto::ClientError::CustomInfo(format!("ModuleNotOwnedByShip: {msg}")),
            ));
        }
        if snap.is_item_locked_in_contract_or_job(module_id)
            || !eve_sde::classification::classify_slot_flag(mod_item.flag as u16).is_module_slot()
        {
            let msg = "Command burst module must be fitted in a high, medium, or low rack slot";
            return Err(BridgeRpcError::with_client_error(
                "ModuleNotFitted",
                msg,
                eve_proto::ClientError::CustomInfo(format!("ModuleNotFitted: {msg}")),
            ));
        }
        if method == "Activate"
            && !snap
                .module_online_states
                .get(&module_id)
                .copied()
                .unwrap_or(true)
        {
            let msg = "Command burst module must be online to activate";
            return Err(BridgeRpcError::with_client_error(
                "ModuleOffline",
                msg,
                eve_proto::ClientError::CustomInfo(format!("ModuleOffline: {msg}")),
            ));
        }
        let Some(mod_type) = ctx.sde.types.get(&mod_item.type_id) else {
            return Err(BridgeRpcError::module_not_found(
                module_id,
                Some(active_ship_id),
                Some(i64::from(mod_item.type_id)),
                false,
                "Command burst module SDE type unknown",
            ));
        };
        let charge_tid = snap
            .items
            .items_in_location(active_ship_id)
            .find(|i| {
                i.owner_id == char_id
                    && i.item_id != module_id
                    && i.flag == mod_item.flag
                    && i.quantity > 0
            })
            .map(|i| i.type_id);
        let aoe_range = mod_type
            .default_attributes
            .get(&54)
            .copied()
            .unwrap_or(15_000.0)
            .max(15_000.0);
        Ok((charge_tid, aoe_range))
    });

    let (charge_tid_opt, aoe_range) = match burst_check {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    let Some(sys) = ctx.systems.get_handle(sys_id) else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            active_ship_id,
            Some(char_id),
            Some(sys_id),
            "command_burst",
            "Active ship ball is not spawned in space",
        )));
    };
    let Some((_, booster_ball)) = sys.get_ball_snapshot(active_ship_id).await.ok().flatten() else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            active_ship_id,
            Some(char_id),
            Some(sys_id),
            "command_burst",
            "Active ship ball is not spawned in space",
        )));
    };

    if method == "Deactivate" {
        ctx.db.with_mut_snapshot(|snap| {
            snap.clear_module_active_state(module_id);
        });
        return Some(Ok(PyRep::keyval([
            ("moduleID", PyRep::Integer(module_id)),
            ("active", PyRep::Bool(false)),
        ])));
    }

    let fid = session.fleet_id.unwrap_or(0);
    let candidates: Vec<(i64, i64)> = ctx.db.with_snapshot(|snap| {
        let mut out = vec![(char_id, active_ship_id)];
        if let Some(fl) = snap.fleets.get(&fid).filter(|fl| fl.members.contains(&char_id)) {
            for &m_id in &fl.members {
                if m_id != char_id && in_boost_scope(fl, char_id, m_id) {
                    if let Some(ch) = snap.characters.get(&m_id) {
                        if ch.solar_system_id == sys_id
                            && ch.station_id.is_none()
                            && ch.structure_id.is_none()
                            && ch.active_ship_id > 0
                        {
                            out.push((m_id, ch.active_ship_id));
                        }
                    }
                }
            }
        }
        out
    });

    let booster_pos = booster_ball.position;
    let mut affected_members = Vec::new();
    let mut affected_ships = Vec::new();
    for (mcid, msid) in candidates {
        let in_range = if msid == active_ship_id {
            true
        } else if let Ok(Some((_, mb))) = sys.get_ball_snapshot(msid).await {
            (mb.position - booster_pos).length() <= aoe_range
        } else {
            false
        };
        if in_range {
            affected_members.push(PyRep::Integer(mcid));
            affected_ships.push(PyRep::Integer(msid));
        }
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.insert(module_id);
        if let Some(ctid) = charge_tid_opt {
            snap.module_active_charges.insert(module_id, ctid);
        }
    });

    Some(Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("active", PyRep::Bool(true)),
        (
            "chargeTypeID",
            charge_tid_opt
                .map(|c| PyRep::Integer(c as i64))
                .unwrap_or(PyRep::None),
        ),
        ("affectedMemberIDs", PyRep::List(affected_members)),
        ("affectedShipIDs", PyRep::List(affected_ships)),
    ])))
}

/// Deactivate-only Command Burst fallback entrypoint for space fitting dispatchers that never
/// project fleet boosts (so they carry zero dependency on social fleet scope helpers).
pub(in crate::services) async fn handle_fleet_burst_deactivate_fallback(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle_fleet_burst_fallback_with_scope(
        ctx,
        session,
        "dogmaIM",
        "Deactivate",
        args,
        |_, _, _| false,
    )
    .await
}

/// Overlays cycle-transient item attributes (RAH/ADC/EHE resonances, mutadaptive spool, rack heat) onto `ItemGetInfo` attributes.
pub fn apply_transient_item_attrs(ctx: &ServerContext, item_id: i64, merged_attrs: &mut HashMap<u16, f64>) {
    ctx.db.with_snapshot(|snap| if let Some(tr_attrs) = snap.transient_item_attributes.get(&item_id) { merged_attrs.extend(tr_attrs.iter().map(|(&k, &v)| (k, v))); });
}

#[cfg(any(test, feature = "testkit"))]
pub mod tactical_test_helpers {
    //! Test-only façade over tactical module runtime state (`#1541` Track G2a/G2a-2).

    use super::{ActiveEntosisLinkState, ActiveFuelReserveGuard};
    #[cfg(test)]
    use super::{
        fire_lance_warmup_in_ballpark, ActiveWubbleDebuff, ProjectedRemoteAssistance,
    };
    use crate::router::ServerContext;
    #[cfg(test)]
    use std::sync::Arc;

    /// Key scope used by persistence re-key tests (`tag 1` = `instance_id`, `tag 0` = database identity (legacy tag 0)).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum TacticalKeyScope {
        Instance,
        Db,
    }

    /// Sets the Disruptive Lance caster navigation lock expiry timestamp for `ship_id` under `scope`.
    pub fn set_lance_caster_lock_until_for_scope(
        ctx: &ServerContext,
        _scope: TacticalKeyScope,
        ship_id: i64,
        until_unix: u64,
    ) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .lance_caster_lock_until
                .insert(ship_id, until_unix);
        });
    }

    /// Sets the Disruptive Lance caster navigation lock expiry timestamp for `ship_id`.
    pub fn set_lance_caster_lock_until(ctx: &ServerContext, ship_id: i64, until_unix: u64) {
        set_lance_caster_lock_until_for_scope(ctx, TacticalKeyScope::Db, ship_id, until_unix);
    }

    /// Returns the stored Disruptive Lance caster lock expiry timestamp for `ship_id` under `scope`.
    #[cfg(test)]
    pub(crate) fn get_lance_caster_lock_until_for_scope(
        ctx: &ServerContext,
        _scope: TacticalKeyScope,
        ship_id: i64,
    ) -> Option<u64> {
        ctx.db.with_snapshot(|snap| {
            snap.combat_crimewatch_state
                .lance_caster_lock_until
                .get(&ship_id)
                .copied()
        })
    }

    /// Clears any Disruptive Lance caster lock on `ship_id`.
    pub fn clear_lance_caster_lock(ctx: &ServerContext, ship_id: i64) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .lance_caster_lock_until
                .remove(&ship_id);
        });
    }

    /// Clears all Disruptive Lance caster navigation locks on `ctx`.
    pub fn clear_all_lance_caster_locks(ctx: &ServerContext) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .lance_caster_lock_until
                .clear();
        });
    }

    /// Sets the Disruptive Lance victim debuff expiry timestamp for `ship_id` under `scope`.
    pub fn set_lance_victim_debuff_until_for_scope(
        ctx: &ServerContext,
        _scope: TacticalKeyScope,
        ship_id: i64,
        until_unix: u64,
    ) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .lance_victim_debuff_until
                .insert(ship_id, until_unix);
        });
    }

    /// Sets the Disruptive Lance victim debuff expiry timestamp for `ship_id`.
    pub fn set_lance_victim_debuff_until(ctx: &ServerContext, ship_id: i64, until_unix: u64) {
        set_lance_victim_debuff_until_for_scope(ctx, TacticalKeyScope::Db, ship_id, until_unix);
    }

    /// Returns the stored Disruptive Lance victim debuff expiry timestamp for `ship_id` under `scope`.
    #[cfg(test)]
    pub(crate) fn get_lance_victim_debuff_until_for_scope(
        ctx: &ServerContext,
        _scope: TacticalKeyScope,
        ship_id: i64,
    ) -> Option<u64> {
        ctx.db.with_snapshot(|snap| {
            snap.combat_crimewatch_state
                .lance_victim_debuff_until
                .get(&ship_id)
                .copied()
        })
    }

    /// Clears any Disruptive Lance victim debuff on `ship_id`.
    pub fn clear_lance_victim_debuff(ctx: &ServerContext, ship_id: i64) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .lance_victim_debuff_until
                .remove(&ship_id);
        });
    }

    /// Sets the Target Spectrum Breaker self sensor-penalty expiry timestamp for `ship_id`.
    #[cfg(test)]
    pub(crate) fn set_tsb_self_penalty_until(ctx: &ServerContext, ship_id: i64, until_unix: u64) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .tsb_self_penalty_until
                .insert(ship_id, until_unix);
        });
    }

    /// Returns the stored Target Spectrum Breaker self penalty expiry timestamp for `ship_id`.
    #[cfg(test)]
    pub(crate) fn get_tsb_self_penalty_until(ctx: &ServerContext, ship_id: i64) -> Option<u64> {
        ctx.db.with_snapshot(|snap| {
            snap.combat_crimewatch_state
                .tsb_self_penalty_until
                .get(&ship_id)
                .copied()
        })
    }

    /// Replaces the projected remote assistance list for `ship_id`.
    #[cfg(test)]
    pub(crate) fn set_projected_remote_assistance(
        ctx: &ServerContext,
        ship_id: i64,
        entries: Vec<ProjectedRemoteAssistance>,
    ) {
        let handle = ctx.systems.find_ship_live_handle(ship_id).unwrap_or_else(|| {
            let sys_id = ctx
                .resolve_ship_system_opt(ship_id)
                .or_else(|| {
                    ctx.db.with_snapshot(|snap| {
                        snap.items.get(&ship_id).and_then(|it| {
                            snap.characters
                                .get(&it.owner_id)
                                .map(|c| c.solar_system_id)
                                .filter(|&sid| sid > 0)
                        })
                    })
                })
                .unwrap_or(30_000_142);
            ctx.systems.get_or_spawn(sys_id)
        });
        let _ = handle.set_remote_assistance_for_target_sync(ship_id, entries);
    }

    /// Returns `true` if any projected remote assistance entry on `ctx` originates from `source_ship_id`.
    #[cfg(test)]
    pub(crate) fn has_projected_remote_assistance_from_source(ctx: &ServerContext, source_ship_id: i64) -> bool {
        ctx.systems.active_system_handles().into_iter().any(|(_, h)| {
            h.view()
                .ewar
                .remote_assistance
                .values()
                .flatten()
                .any(|e| e.source_ship_id == source_ship_id)
        })
    }

    /// Inserts or replaces an active Entosis Link entry for `ship_id`.
    pub fn insert_active_entosis_link(
        ctx: &ServerContext,
        ship_id: i64,
        state: ActiveEntosisLinkState,
    ) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime.entosis_active_links.insert(ship_id, state);
        });
    }

    /// Removes any active Entosis Link entry for `ship_id`.
    pub fn remove_active_entosis_link(ctx: &ServerContext, ship_id: i64) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime.entosis_active_links.remove(&ship_id);
        });
    }

    /// Clears all active Entosis Link entries on `ctx`.
    pub fn clear_active_entosis_links(ctx: &ServerContext) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime.entosis_active_links.clear();
        });
    }

    /// Updates `expires_unix` on an existing active Entosis Link entry for `ship_id`.
    #[cfg(test)]
    pub(crate) fn set_active_entosis_link_expires_unix(
        ctx: &ServerContext,
        ship_id: i64,
        expires_unix: u64,
    ) {
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(link) = snap.sov_runtime.entosis_active_links.get_mut(&ship_id) {
                link.expires_unix = expires_unix;
            }
        });
    }

    /// Returns `true` if `ship_id` currently has an active Entosis Link entry on `ctx`.
    #[cfg(test)]
    pub(crate) fn has_active_entosis_link(ctx: &ServerContext, ship_id: i64) -> bool {
        ctx.db
            .with_snapshot(|snap| snap.sov_runtime.entosis_active_links.contains_key(&ship_id))
    }

    /// Sets the Entosis cycle count for `(target_id, ship_id)`.
    #[cfg(test)]
    pub(crate) fn set_entosis_target_cycles(
        ctx: &ServerContext,
        target_id: i64,
        ship_id: i64,
        cycles: u32,
    ) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.sov_runtime
                .entosis_target_cycles
                .insert((target_id, ship_id), cycles);
        });
    }

    /// Returns `true` if `(target_id, ship_id)` has a recorded Entosis cycle count.
    #[cfg(test)]
    pub(crate) fn has_entosis_target_cycles(
        ctx: &ServerContext,
        target_id: i64,
        ship_id: i64,
    ) -> bool {
        ctx.db.with_snapshot(|snap| {
            snap.sov_runtime
                .entosis_target_cycles
                .contains_key(&(target_id, ship_id))
        })
    }

    /// Returns `true` if any Entosis target cycle entries exist in `ctx`.
    #[cfg(test)]
    pub(crate) fn has_any_entosis_target_cycles(ctx: &ServerContext) -> bool {
        ctx.db
            .with_snapshot(|snap| !snap.sov_runtime.entosis_target_cycles.is_empty())
    }

    /// Inserts an active Stasis Webification Probe debuff for `ship_id`.
    #[cfg(test)]
    pub(crate) fn insert_active_wubble_debuff(
        ctx: &ServerContext,
        ship_id: i64,
        debuff: ActiveWubbleDebuff,
    ) {
        let handle = ctx.systems.find_ship_live_handle(ship_id).unwrap_or_else(|| {
            let sys_id = ctx
                .resolve_ship_system_opt(ship_id)
                .or_else(|| {
                    ctx.db.with_snapshot(|snap| {
                        snap.items.get(&ship_id).and_then(|it| {
                            snap.characters
                                .get(&it.owner_id)
                                .map(|c| c.solar_system_id)
                                .filter(|&sid| sid > 0)
                        })
                    })
                })
                .unwrap_or(30_000_142);
            ctx.systems.get_or_spawn(sys_id)
        });
        let _ = handle.insert_active_wubble_debuff_sync(ship_id, debuff);
    }

    /// Executes Disruptive Lance warmup beam damage in `ballpark`.
    #[cfg(test)]
    pub(crate) fn fire_lance_warmup_in_ballpark_for_ctx(
        ctx: &ServerContext,
        ballpark: &mut eve_destiny::Ballpark,
        cycle: &crate::system_actor::ActiveModuleCycle,
        sde_opt: &Option<Arc<eve_sde::SdeRegistry>>,
        db_opt: &Option<Arc<eve_db::WorldRepository>>,
        pending_cycle_actions: &mut Vec<crate::system_actor::PendingCycleAction>,
        destroyed_balls: &mut Vec<(i64, Option<i64>)>,
    ) {
        let _ = ctx;
        fire_lance_warmup_in_ballpark(
            ballpark,
            cycle,
            sde_opt,
            db_opt,
            pending_cycle_actions,
            destroyed_balls,
        );
    }

    /// Returns `true` if any in-flight superweapon guard is active on `ctx`.
    #[cfg(test)]
    pub(crate) fn has_in_flight_superweapons(ctx: &ServerContext) -> bool {
        ctx.systems.has_in_flight_superweapons()
    }

    /// Begins a test silent fuel reservation guard for `item_ids` on `ctx`.
    pub fn begin_active_fuel_reserve(
        ctx: &ServerContext,
        item_ids: impl IntoIterator<Item = i64>,
    ) -> ActiveFuelReserveGuard {
        ctx.active_fuel_reserves.begin_reserve(item_ids)
    }

    /// Returns the number of distinct item stacks currently holding active fuel reserves.
    pub fn active_fuel_reserve_item_count(ctx: &ServerContext) -> usize {
        ctx.active_fuel_reserves.active_item_count()
    }

    /// Returns the total active silent fuel reserve guard count on `ctx`.
    pub fn active_fuel_reserve_count(ctx: &ServerContext) -> usize {
        ctx.active_fuel_reserves.active_reserve_count()
    }
}

#[cfg(test)]
#[path = "tactical_modules_tests.rs"]
mod tactical_modules_tests;

#[cfg(test)]
mod r3_command_burst_policy_tests {
    use super::*;
    use eve_destiny::{MovementMode, SlimItemMeta};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn command_burst_rejects_bpc_charge_without_applying_dbuffs_and_skips_lower_id_bpc() {
        let mut ctx = ServerContext::new();
        let mod_tid = 999_895_u32;
        let charge_tid = 999_896_u32;
        {
            let sde = Arc::make_mut(&mut ctx.sde);
            let mut m = sde.types.values().next().unwrap().clone();
            m.type_id = mod_tid;
            m.group_id = 1770;
            m.category_id = 7;
            m.name = "Shield Command Burst I".into();
            m.default_attributes.clear();
            m.default_attributes.insert(604, 1769.0);
            sde.types.insert(mod_tid, m);

            let mut c = sde.types.values().next().unwrap().clone();
            c.type_id = charge_tid;
            c.group_id = 1769;
            c.category_id = 8;
            c.name = "Shield Extension Charge".into();
            c.default_attributes.clear();
            c.default_attributes.insert(2468, 1001.0);
            c.default_attributes.insert(2596, 10.0);
            sde.types.insert(charge_tid, c);
        }

        let char_id = 90_000_001_i64;
        let sys_id = 30_000_142_u32;
        let ship_id = 1_990_001_i64;
        let mod_id = 1_990_002_i64;
        let bpc_charge_id = 1_990_003_i64;
        let good_charge_id = 1_990_004_i64;

        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                *ch = eve_db::CharacterRecord {
                    solar_system_id: sys_id,
                    station_id: None,
                    structure_id: None,
                    active_ship_id: ship_id,
                    clone_grade: 2,
                    ..ch.clone()
                };
            }
            for (sk, lvl) in [(3350_u32, 5_u8), (3351, 4)] {
                snap.skills.entry(char_id).or_default().insert(
                    sk,
                    eve_db::TrainedSkillRecord {
                        type_id: sk,
                        level: lvl,
                        skill_points: 256_000.0,
                    },
                );
            }
            snap.items.insert(
                ship_id,
                eve_db::InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 587,
                    owner_id: char_id,
                    location_id: i64::from(sys_id),
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.items.insert(
                mod_id,
                eve_db::InventoryItemRecord {
                    item_id: mod_id,
                    type_id: mod_tid,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: eve_db::InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.items.insert(
                bpc_charge_id,
                eve_db::InventoryItemRecord {
                    item_id: bpc_charge_id,
                    type_id: charge_tid,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: eve_db::InventoryFlag::HiSlot0,
                    quantity: 5,
                    singleton: false,
                    is_blueprint_copy: true,
                    version: 1,
                    ..Default::default()
                },
            );
        });

        let sys = ctx.systems.get_or_spawn(sys_id);
        let _ = sys
            .spawn_ball_with_meta(
                Ball {
                    id: ship_id,
                    type_id: 587,
                    position: DVec3::ZERO,
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 100.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                eve_destiny::CombatState::new(),
                SlimItemMeta::default(),
            )
            .await;

        let fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).expect("fit");
        let mod_type = ctx.sde.types.get(&mod_tid).unwrap().clone();
        let mod_state = DogmaItemState::from_sde(char_id, mod_tid, &ctx.sde);

        let err = activate_command_burst(
            &ctx,
            &sys,
            char_id,
            ship_id,
            sys_id,
            mod_id,
            &mod_type,
            &mod_state,
            Some(charge_tid),
            &fit,
        )
        .await
        .expect_err("BPC-only command burst charge must fail before dbuffs");
        assert!(
            ctx.scanners_superweapons
                .with_ship_dbuffs(|db| db.get(&ship_id).is_none_or(Vec::is_empty)),
            "failed burst charge must apply zero dbuffs (err={err:?})"
        );
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.items[&bpc_charge_id].quantity, 5);
            assert!(!snap.module_active_states.contains(&mod_id));
        });

        // Adding valid sibling allows burst while leaving lower-ID BPC untouched.
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                good_charge_id,
                eve_db::InventoryItemRecord {
                    item_id: good_charge_id,
                    type_id: charge_tid,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: eve_db::InventoryFlag::HiSlot0,
                    quantity: 3,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        activate_command_burst(
            &ctx,
            &sys,
            char_id,
            ship_id,
            sys_id,
            mod_id,
            &mod_type,
            &mod_state,
            Some(charge_tid),
            &fit,
        )
        .await
        .expect("valid higher-ID burst charge activates cleanly");
        assert!(ctx
            .scanners_superweapons
            .with_ship_dbuffs(|db| db.get(&ship_id).is_some_and(|v| !v.is_empty())));
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.items[&bpc_charge_id].quantity, 5);
            assert_eq!(snap.items[&good_charge_id].quantity, 2);
        });
    }
}

