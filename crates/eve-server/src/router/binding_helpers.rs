//! Pure snapshot, SDE, constants, and state helpers decoupled from `services/` and `domain/`
//! for `router::binding` and `router::binding_auth` (`#1681` Track 3c).
//!
//! Every helper here operates solely on `eve_db`, `eve_sde`, `eve_proto`, `eve_machonet`,
//! `eve_dogma`, `router`, and `system_actor` (`runtime` layer) with zero upward `services/` or
//! `domain/` dependencies.

#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    emit_typed_target_to_char_with_id_type, push_typed_session_notification, OnEwarEnd,
    OnInfluenceUpdate, OnRelinquishStructureControl, OnSessionChanged, OnTaleRemove,
};
use crate::router::session_transition::{
    apply_character_transition_in_snap, build_session_state_keyval,
    check_session_change_timer_active, SessionTransitionSpec, TransitionKind, TransitionLocation,
};
use crate::router::{NotificationTarget, ServerContext};
use crate::system_actor::space_hazard_actor_ops::find_attr_id_by_name;
use crate::system_actor::{ModuleEwarFlushSnapshot, ProjectedRemoteAssistance, SystemHandle};
use eve_db::clock::WallFileTime;
use eve_db::snapshot_ext::{
    entity_matches_war_owner, is_ally_neg_active_at, resolve_entity_alliance_id,
};
use eve_db::{
    AbyssalWeatherKind, CrabBeaconPhase, InventoryFlag, InventoryItemRecord, Ns,
    ShipAccessConfigRecord, StructureDefenseSettings, WorldStateSnapshot,
};
use eve_destiny::{Ball, CombatState, DestinyEvent, MovementMode, SlimItemMeta, WarpPhase};
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, PyRep, UserErrorKey, WarpCommand, WarpPhaseKind,
    WarpPhaseOutcome, WarpPhaseToleranceContext,
};
use eve_sde::classification::{
    cat_ids, classify_slot_flag, is_abyssal_system, is_player_corp_id_range,
    is_solar_system_id_range, is_structure_id, type_ids, SlotKind,
};
use eve_sde::{AttributeId, SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

// ---------------------------------------------------------------------------
// Skill Cap & Subscription Expiry Helpers
// ---------------------------------------------------------------------------

/// Returns the maximum skill level trainable/usable by an Alpha clone of `race_id` for
/// `skill_type_id`, falling back to the maximum Alpha cap across all clone grades.
pub fn alpha_skill_cap_for_character(
    sde: &SdeRegistry,
    race_id: u32,
    skill_type_id: TypeId,
) -> u8 {
    sde.clone_grades
        .get(&race_id)
        .and_then(|cg| cg.alpha_skill_caps.get(&skill_type_id).copied())
        .or_else(|| {
            sde.clone_grades
                .values()
                .filter_map(|cg| cg.alpha_skill_caps.get(&skill_type_id).copied())
                .max()
        })
        .unwrap_or(0)
}

/// Reads the recorded Omega subscription expiry timestamp for `uid` from typed runtime storage.
pub fn subscription_expiry_for_user(snap: &WorldStateSnapshot, uid: u64) -> Option<u64> {
    snap.cluster_and_runtime
        .omega_subscriptions
        .get(&uid)
        .copied()
}

// ---------------------------------------------------------------------------
// Direct Station Trade Session Helpers
// ---------------------------------------------------------------------------

/// Persistent JSON state for an active station direct trade session (`trademgr`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TradeSessionState {
    pub trade_id: i64,
    pub station_id: i64,
    pub char_a: i64,
    pub char_b: i64,
    pub items_a: Vec<(i64, i32)>,
    pub items_b: Vec<(i64, i32)>,
    pub money_a_cents: i64,
    pub money_b_cents: i64,
    pub accept_a: bool,
    pub accept_b: bool,
    pub completed: bool,
    pub cancelled: bool,
}

/// Maps `trade_id` to its negative `owner_notes` key.
pub(crate) fn trade_note_id(trade_id: i64) -> i64 {
    -(7_300_000_000_000_i64.saturating_add(trade_id.abs()))
}

/// Returns `true` if `session`'s character participates in open station trade `trade_id`.
pub fn is_active_trade_participant(
    ctx: &ServerContext,
    session: &SessionState,
    trade_id: i64,
) -> bool {
    let Some(char_id) = session.character_id else {
        return false;
    };
    ctx.db.with_snapshot(|snap| {
        snap.owner_notes
            .get(&trade_note_id(trade_id))
            .and_then(|n| serde_json::from_str::<TradeSessionState>(&n.note).ok())
            .is_some_and(|t| {
                !t.completed && !t.cancelled && (t.char_a == char_id || t.char_b == char_id)
            })
    })
}

// ---------------------------------------------------------------------------
// War Participation Helpers
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn effective_alliance_id(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    alliance_hint: Option<i64>,
) -> Option<i64> {
    alliance_hint
        .filter(|&a| a > 0 && snap.alliances.contains_key(&a))
        .or_else(|| resolve_entity_alliance_id(snap, entity_id))
}

/// Returns `true` when `entity_id` (or `alliance_hint`) is a party to `war_id` at `now_unix`:
/// direct aggressor/defender, member of aggressor/defender alliance, or an active defender ally
/// honoring `[effective_unix, ally_expires_unix)`.
pub fn is_war_participant(
    snap: &WorldStateSnapshot,
    war_id: i64,
    entity_id: i64,
    alliance_hint: Option<i64>,
    now_unix: u64,
) -> bool {
    let Some(w) = snap.wars.get(&war_id) else {
        return false;
    };
    let eff_all = effective_alliance_id(snap, entity_id, alliance_hint);
    if entity_id <= 0 && eff_all.is_none() {
        return false;
    }
    if entity_id > 0 && (entity_id == w.aggressor_corp_id || entity_id == w.defender_corp_id) {
        return true;
    }
    if eff_all.is_some()
        && (eff_all == Some(w.aggressor_corp_id)
            || eff_all == Some(w.defender_corp_id)
            || eff_all == resolve_entity_alliance_id(snap, w.aggressor_corp_id)
            || eff_all == resolve_entity_alliance_id(snap, w.defender_corp_id))
    {
        return true;
    }
    snap.war_state.negotiations.iter().any(|n| {
        n.war_id == war_id
            && is_ally_neg_active_at(n, now_unix)
            && entity_matches_war_owner(snap, entity_id, alliance_hint, n.from_corp)
    })
}

// ---------------------------------------------------------------------------
// Container, Corp Office & Ship Bay Constants and Access Helpers
// ---------------------------------------------------------------------------

pub const GROUP_MOBILE_DEPOT: u32 = 1246;
pub const GROUP_CRAB_BEACON: u32 = 4137;
pub(crate) const TYPE_CARGO_CONTAINER_JETCAN: TypeId = 23;
pub(crate) const TYPE_CORP_OFFICE: TypeId = 27;
pub(crate) const GROUP_CARGO_CONTAINER: u32 = 12;
pub(crate) const GROUP_WRECK: u32 = 186;
pub(crate) const GROUP_SECURE_CARGO_CONTAINER: u32 = 340;
pub(crate) const GROUP_AUDIT_LOG_SECURE_CONTAINER: u32 = 448;
pub(crate) const GROUP_FREIGHT_CONTAINER: u32 = 649;
pub(crate) const GROUP_MOBILE_SIPHON_UNIT: u32 = 1247;
pub(crate) const ATTR_SHIP_MAINTENANCE_BAY_CAPACITY: u16 = 908;
pub(crate) const ATTR_FLEET_HANGAR_CAPACITY: u16 = 912;
pub(crate) const MAX_IN_SPACE_CONTAINER_RANGE_M: f64 = 2_500.0;
pub(crate) const MAX_SHIPPING_STORAGE_RANGE_M: f64 = 5_000.0;

/// Semantic classification of container item groups (`AUTHZ-20`, `AUTHZ-34`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainerKind {
    /// Any inventory container or deployable storage item (`12, 340, 448, 649, 1247`,
    /// Mobile Depot, CRAB beacon, or Jetcan type `23`).
    AnyInventoryContainer,
    /// Inspectable cargo/secure/ALSC/freight container (`12, 340, 448, 649`).
    InspectableCargoContainer,
    /// Password- and ALSC-capable secure container (`340, 448`).
    PasswordCapableSecureContainer,
}

/// Authoritative container-group predicate with explicit semantic variant (`AUTHZ-20`, `AUTHZ-34`).
pub(crate) fn matches_container_kind(
    group_id: u32,
    type_id: TypeId,
    kind: ContainerKind,
) -> bool {
    match kind {
        ContainerKind::PasswordCapableSecureContainer => {
            group_id == GROUP_SECURE_CARGO_CONTAINER
                || group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
        }
        ContainerKind::InspectableCargoContainer => {
            group_id == GROUP_CARGO_CONTAINER
                || group_id == GROUP_SECURE_CARGO_CONTAINER
                || group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
                || group_id == GROUP_FREIGHT_CONTAINER
        }
        ContainerKind::AnyInventoryContainer => {
            type_id == TYPE_CARGO_CONTAINER_JETCAN
                || group_id == GROUP_CARGO_CONTAINER
                || group_id == GROUP_SECURE_CARGO_CONTAINER
                || group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
                || group_id == GROUP_FREIGHT_CONTAINER
                || group_id == GROUP_MOBILE_SIPHON_UNIT
                || group_id == GROUP_MOBILE_DEPOT
                || group_id == GROUP_CRAB_BEACON
        }
    }
}

pub(crate) fn is_container_group(group_id: u32, type_id: TypeId) -> bool {
    matches_container_kind(group_id, type_id, ContainerKind::AnyInventoryContainer)
}

#[inline]
pub(crate) fn is_container_unlocked_snap(
    snap: &WorldStateSnapshot,
    target_id: i64,
    char_id: i64,
) -> bool {
    snap.kv(Ns::ContainerUnlockedChar)
        .get::<bool>(target_id, &char_id.to_string())
        .unwrap_or(false)
}

#[inline]
pub(crate) fn ship_access_config_snap(
    snap: &WorldStateSnapshot,
    ship_id: i64,
) -> ShipAccessConfigRecord {
    snap.kv(Ns::ShipAccessConfig)
        .get::<ShipAccessConfigRecord>(ship_id, "")
        .unwrap_or_default()
}

pub(crate) fn can_character_access_ship_bay_with_password_snap(
    snap: &WorldStateSnapshot,
    char_id: i64,
    host_ship_id: i64,
    host_owner_id: i64,
    is_sma: bool,
    supplied_password: Option<&str>,
) -> bool {
    if char_id == host_owner_id {
        return true;
    }
    let cfg = ship_access_config_snap(snap, host_ship_id);
    let c1 = snap.characters.get(&char_id).map(|c| c.corporation_id);
    let c2 = snap
        .characters
        .get(&host_owner_id)
        .map(|c| c.corporation_id)
        .or_else(|| {
            snap.corporations
                .contains_key(&host_owner_id)
                .then_some(host_owner_id)
        });
    let in_same_fleet = crate::router::binding_auth::are_characters_in_same_fleet_in_snap(
        snap,
        char_id,
        host_owner_id,
    );
    let same_corp = c1.is_some_and(|cid| cid > 0 && (cid == host_owner_id || c2 == Some(cid)));
    let base_allowed = if is_sma {
        (in_same_fleet && cfg.allow_fleet_smb) || (same_corp && cfg.allow_corp_smb)
    } else {
        (in_same_fleet && cfg.allow_fleet_hangar) || (same_corp && cfg.allow_corp_hangar)
    };
    if !base_allowed {
        return false;
    }
    let req_pw = cfg.password.as_deref().filter(|s| !s.is_empty());
    if let Some(req) = req_pw {
        let already_unlocked = is_container_unlocked_snap(snap, host_ship_id, char_id);
        if !already_unlocked && supplied_password != Some(req) {
            return false;
        }
    }
    true
}

/// Computes surface-to-surface edge distance in space between `ship_id` and `target_id`.
pub(crate) fn edge_distance_in_space_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    sys_id: u32,
    ship_id: i64,
    target_id: i64,
    target_type_id: TypeId,
) -> Option<f64> {
    let sys_h = ctx.systems.get_handle(sys_id);
    let pos = |id: i64| {
        sys_h
            .as_ref()
            .and_then(|h| h.get_ball_position_sync(id))
            .or_else(|| snap.item_positions.get(&id).copied().map(glam::DVec3::from))
    };
    let (s, u) = pos(ship_id).zip(pos(target_id))?;
    let ship_r = snap
        .items
        .get(&ship_id)
        .and_then(|si| ctx.sde.types.get(&si.type_id))
        .map(|t| t.radius)
        .unwrap_or(0.0);
    let target_r = ctx
        .sde
        .types
        .get(&target_type_id)
        .map(|t| t.radius)
        .unwrap_or(0.0);
    Some((s.distance(u) - ship_r - target_r).max(0.0))
}

// ---------------------------------------------------------------------------
// World Entity ID Liveness & Destroyed Dynamic Ship Stub Lookup
// ---------------------------------------------------------------------------

/// Checks extra live-entity collections on `WorldStateSnapshot` not yet included in
/// `WorldStateSnapshot::is_entity_id_referenced` (`AUTHZ-31`).
fn snapshot_contains_extra_live_world_entity_id(snap: &WorldStateSnapshot, id: i64) -> bool {
    if id <= 0 {
        return false;
    }
    snap.moon_extractions.contains_key(&id)
        || snap
            .moon_extractions
            .values()
            .any(|m| m.event_id == id || m.spawned_asteroid_ids.contains(&id))
        || snap.auto_moon_miners.contains_key(&id)
        || snap.observer_mining_ledger.contains_key(&id)
        || snap.crab_beacons.beacons.contains_key(&id)
        || snap
            .crab_beacons
            .beacons
            .values()
            .any(|b| b.open_container_id == Some(id))
        || snap.starbase_settings.contains_key(&id)
        || snap.corp_vote_cases.contains_key(&id)
        || snap
            .corp_vote_ballots
            .keys()
            .any(|&(case_id, _)| case_id == id)
        || snap
            .planetary_colonies
            .keys()
            .any(|&(_, planet_id)| planet_id == id)
        || snap
            .planetary_colony_layouts
            .keys()
            .any(|&(_, planet_id)| planet_id == id)
        || snap.deployable_state.deployables.contains_key(&id)
        || snap
            .corp_customs_offices
            .values()
            .any(|offices| offices.iter().any(|o| o.office_id == id))
        || snap.tourney_state.matches.contains_key(&id)
        || snap.tourney_state.tournaments.contains_key(&id)
        || snap.tourney_state.arena_systems.contains_key(&id)
        || snap.sp6_lifecycle.safe_logoffs.contains_key(&id)
        || snap.sp6_lifecycle.abyssal_sessions.contains_key(&id)
        || snap.sp6_lifecycle.active_scanner_probes.contains_key(&id)
        || snap.abyssal_state.pockets.contains_key(&id)
        || snap.abyssal_state.traces.contains_key(&id)
        || snap.abyssal_state.void_space_sessions.contains_key(&id)
        || snap.abyssal_state.active_clouds.contains_key(&id)
        || snap.dungeon_runtime.instances.contains_key(&id)
        || snap.dungeon_runtime.homefront_runtimes.contains_key(&id)
        || snap.fob_observatory_state.observatory_sites.contains_key(&id)
        || snap.fob_observatory_state.fob_combatants.contains_key(&id)
        || snap.fob_observatory_state.fob_factions.contains_key(&id)
        || snap.fob_observatory_state.fob_defense_triggered.contains(&id)
        || snap
            .mining_and_ess_state
            .moon_fractured_fields
            .iter()
            .any(|(st_id, _, _, roids)| *st_id == id || roids.contains(&id))
        || snap.pvp_filament_state.active_matches.contains_key(&id)
        || snap.pvp_filament_state.match_teams.contains_key(&id)
        || snap.pvp_filament_state.match_eliminated.contains_key(&id)
        || snap.pvp_filament_state.queue_tickets.contains_key(&id)
        || snap.orbital_provision_types.contains_key(&id)
        || snap.sov_campaign_scores.contains_key(&id)
        || snap.war_lifecycle_meta.contains_key(&id)
        || snap.alliance_lifecycle_meta.contains_key(&id)
        || snap.bookmark_subfolder_parents.contains_key(&id)
        || snap.bookmark_folder_acls.contains_key(&id)
}

/// Residual per-item / per-ship lifecycle and metadata maps excluded from
/// [`snapshot_contains_live_entity_id`] so non-purged destruction records never mask
/// GH #803 destroyed-ship teardown stubs, while still blocking simulated stub-ID allocation
/// collisions (`AUTHZ-31`, `R2-01`).
fn snapshot_contains_residual_or_meta_entity_id(snap: &WorldStateSnapshot, id: i64) -> bool {
    if id <= 0 {
        return false;
    }
    snap.insurance_contracts.contains_key(&id)
        || snap.deployable_state.damaged_items.contains_key(&id)
        || snap.deployable_state.observatory_pings_done.contains_key(&id)
        || snap.deployable_state.cloak_activated_unix.contains_key(&id)
        || snap.deployable_state.mmju_spools.contains_key(&id)
        || snap.deployable_state.siphon_last_cycle_unix.contains_key(&id)
        || snap.sp6_lifecycle.disconnected_ships.contains_key(&id)
        || snap.sp6_lifecycle.self_destructs.contains_key(&id)
        || snap.sp6_lifecycle.self_destruct_generations.contains_key(&id)
        || snap.sp6_lifecycle.ship_combat_hp.contains_key(&id)
        || snap.sp6_lifecycle.space_object_meta.contains_key(&id)
        || snap.sp6_lifecycle.item_velocities.contains_key(&id)
        || snap.sp6_lifecycle.session_change_timers.contains_key(&id)
        || snap.abyssal_state.boundary_ticks.contains_key(&id)
        || snap.abyssal_state.deathzone_active_ships.contains(&id)
        || snap.mining_and_ess_state.belt_respawn_due_unix.contains_key(&id)
        || snap.station_office_rental_costs.contains_key(&id)
        || snap.transient_item_attributes.contains_key(&id)
        || snap.module_online_states.contains_key(&id)
        || snap.module_active_charges.contains_key(&id)
        || snap.ship_fit_inputs.contains_key(&id)
        || snap.weapon_banks.contains_key(&id)
        || snap.killmail_details.contains_key(&id)
        || snap.market_order_meta.contains_key(&id)
        || snap.wallet_journal_timestamps.contains_key(&id)
}

/// Authoritative registry check returning `true` when `id` identifies any live or referenced world
/// entity across all `WorldStateSnapshot::is_entity_id_referenced` tables and supplementary snapshot
/// collections (`AUTHZ-31`, used for simulated stub-ID collision avoidance).
pub(crate) fn snapshot_contains_entity_id(snap: &WorldStateSnapshot, id: i64) -> bool {
    snap.is_entity_id_referenced(id)
        || snapshot_contains_extra_live_world_entity_id(snap, id)
        || snapshot_contains_residual_or_meta_entity_id(snap, id)
}

/// Checks whether `id` identifies a currently live world entity (excluding auxiliary per-item
/// metadata and unpurged destruction tables). Used by GH #803 destroyed-ship teardown stub lookup.
pub(crate) fn snapshot_contains_live_entity_id(snap: &WorldStateSnapshot, id: i64) -> bool {
    if id <= 0 {
        return false;
    }
    snap.characters.contains_key(&id)
        || snap.items.contains_key(&id)
        || snap.transient_items.contains_key(&id)
        || snap.structures.contains_key(&id)
        || snap.saved_fittings.contains_key(&id)
        || snap.market_orders.contains_key(&id)
        || snap.contracts.contains_key(&id)
        || snap.industry_jobs.contains_key(&id)
        || snap.bookmarks.contains_key(&id)
        || snap.bookmark_folders.contains_key(&id)
        || snap.bookmark_subfolders.contains_key(&id)
        || snap.mailing_lists.contains_key(&id)
        || snap.calendar_events.contains_key(&id)
        || snap.fleets.contains_key(&id)
        || snap.wars.contains_key(&id)
        || snap.corp_projects.contains_key(&id)
        || snap.killmails.contains_key(&id)
        || snap.kill_rights.contains_key(&id)
        || snap.market_transactions.contains_key(&id)
        || snap.asteroids.contains_key(&id)
        || snap.corporations.contains_key(&id)
        || snap.alliances.contains_key(&id)
        || snap.access_groups.contains_key(&id)
        || snap.owner_notes.contains_key(&id)
        || (-7_900_000_000_000_i64)
            .checked_sub(id)
            .is_some_and(|k| snap.owner_notes.contains_key(&k))
        || 780_000_000_i64
            .checked_add(id)
            .is_some_and(|k| snap.owner_notes.contains_key(&k))
        || snap.mails.contains_id(id)
        || snap.wallet_journal.contains_id(id)
        || snap.char_lp_logs.contains_log_id(id)
        || snap.missions.contains_instance_id(id)
        || snap.missions.contains_history_id(id)
        || snap.missions.contains_spawned_npc_id(id)
        || snap.missions.contains_asteroid_entity_id(id)
        || snapshot_contains_extra_live_world_entity_id(snap, id)
}

/// Resolves a fallback ship `type_id` (from the character's most recent killmail or `670` Capsule)
/// when an authenticated session queries `invbroker.GetInventoryFromId` / `GetSelfInvItem` for a
/// dynamically spawned ship entity (`200_000_000..1_000_000_000_000`) that was just destroyed in
/// combat (`OnSessionChanged` / `OnCapacityChange` teardown race, GH `#803`).
pub(crate) fn resolve_missing_dynamic_ship_stub_type_id(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
) -> Option<u32> {
    if item_id < 200_000_000 || is_structure_id(item_id) || char_id <= 0 {
        return None;
    }
    ctx.db.with_snapshot(|snap| {
        if snapshot_contains_live_entity_id(snap, item_id) {
            return None;
        }
        snap.killmails
            .values()
            .filter(|km| km.victim_character_id == char_id && km.ship_type_id > 0)
            .max_by_key(|km| (km.killed_unix, km.kill_id))
            .map(|km| km.ship_type_id)
            .or(Some(670))
    })
}

// ---------------------------------------------------------------------------
// Space Containers, Shipping Storage, & Foreign Ship Bay Reachability
// ---------------------------------------------------------------------------

/// Returns `true` when `it` is a locked container floating in solar-system space.
pub(crate) fn is_locked_space_container_item(it: &InventoryItemRecord) -> bool {
    it.flag == InventoryFlag::Locked && is_solar_system_id_range(it.location_id)
}

/// Builds a typed `ContainerLocked` error for locked in-space containers.
pub(crate) fn locked_space_container_err(item_id: i64) -> BridgeRpcError {
    let msg = format!(
        "Container {item_id} is locked and must be unlocked or hacked before viewing contents"
    );
    BridgeRpcError::with_client_error("ContainerLocked", msg.clone(), ClientError::CustomInfo(msg))
}

/// Builds a typed `FakeItemNotFound` error for missing or invalid simulated/inventory targets.
pub(crate) fn fake_item_not_found_err(message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "FakeItemNotFound",
        message,
        ClientError::Internal("FakeItemNotFound".to_owned()),
    )
}

/// Authoritative shipping-storage range & ownership check shared by `inventory_bound` and
/// `router::binding_auth` (`AUTHZ-52`, `AUTHZ-54`).
pub(crate) fn is_authorized_shipping_storage_in_space(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    let Some(sys_id) = session.solar_system_id else {
        return false;
    };
    let (authorized, has_cap, owner_ok) = ctx.db.with_snapshot(|snap| {
        let authorized = snap
            .combat_crimewatch_state
            .authorized_shipping_storage
            .contains(&(object_id, char_id));
        if !authorized {
            return (false, false, false);
        }
        let it = snap.items.get(&object_id);
        let has_cap = it
            .and_then(|item| ctx.sde.types.get(&item.type_id))
            .is_some_and(|t| t.capacity > 0.0);
        let owner = it.map(|i| i.owner_id).unwrap_or(0);
        let auth = session.has_gm_role()
            || owner == char_id
            || owner == 0
            || crate::router::binding_auth::are_characters_in_same_fleet_in_snap(
                snap, char_id, owner,
            );
        (true, has_cap, auth)
    });
    if !(authorized && has_cap && owner_ok) {
        return false;
    }
    let ship_id = session.ship_id.unwrap_or(0);
    ctx.systems
        .get_handle(sys_id)
        .and_then(|sys_handle| {
            let ship_pos = sys_handle.get_ball_position_sync(ship_id)?;
            let unit_pos = sys_handle.get_ball_position_sync(object_id)?;
            Some(ship_pos.distance(unit_pos) <= MAX_SHIPPING_STORAGE_RANGE_M)
        })
        .unwrap_or(false)
}

/// Checks whether an ownerless in-space cargo container (`type_id == 23`, `owner_id == 0`) is in
/// the caller's solar system and within `MAX_IN_SPACE_CONTAINER_RANGE_M` (`2,500m`, `AUTHZ-53`).
pub(crate) fn is_open_space_jetcan_in_range_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    session: &SessionState,
    it: &InventoryItemRecord,
    docked: Option<i64>,
) -> bool {
    if docked.is_some() || it.type_id != TYPE_CARGO_CONTAINER_JETCAN || it.owner_id != 0 {
        return false;
    }
    let Some(sys_id) = session.solar_system_id else {
        return false;
    };
    if it.location_id != i64::from(sys_id) {
        return false;
    }
    let Some(caller_ship) = session.ship_id.filter(|&id| id > 0) else {
        return false;
    };
    edge_distance_in_space_snap(ctx, snap, sys_id, caller_ship, it.item_id, it.type_id)
        .is_some_and(|dist| dist <= MAX_IN_SPACE_CONTAINER_RANGE_M)
}

/// Walks up to 8 container hops from `(start_loc, start_flag)` until hitting a ship (`cat_ids::SHIP`).
/// Returns `Some((ship_record, bay_entry_flag))` iff the chain enters that ship through a shared bay (`90 | 138 | 155`).
pub(crate) fn find_ship_bay_ancestor_in_snap<'a>(
    ctx: &ServerContext,
    snap: &'a WorldStateSnapshot,
    start_loc: i64,
    start_flag: u16,
) -> Option<(&'a InventoryItemRecord, u16)> {
    let mut cur_loc = start_loc;
    let mut cur_flag = start_flag;
    for _ in 0..8 {
        let node = snap.items.get(&cur_loc)?;
        if ctx
            .sde
            .types
            .get(&node.type_id)
            .is_some_and(|t| t.category_id == cat_ids::SHIP)
        {
            return matches!(cur_flag, 90 | 138 | 155).then_some((node, cur_flag));
        }
        cur_flag = node.flag as u16;
        cur_loc = node.location_id;
    }
    None
}

fn resolve_foreign_ship_bay_ball_target_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    item_id: i64,
) -> Option<i64> {
    let it = snap.items.get(&item_id)?;
    let t = ctx.sde.types.get(&it.type_id)?;
    if t.category_id == cat_ids::SHIP && it.owner_id != char_id {
        return Some(it.item_id);
    }
    if is_container_group(t.group_id, it.type_id) {
        let (host, _) = find_ship_bay_ancestor_in_snap(ctx, snap, it.location_id, it.flag as u16)?;
        if host.owner_id != char_id {
            return Some(host.item_id);
        }
    }
    None
}

/// Resolves `(caller_ship_pos, foreign_host_ship_pos)` in the active solar system (`AUTHZ-50`).
pub(crate) fn resolve_foreign_ship_bay_pos_pair(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> Option<(glam::DVec3, glam::DVec3)> {
    let sys_id = session.solar_system_id?;
    let caller_ship = session.ship_id.unwrap_or(0);
    let ball_target = ctx
        .db
        .with_snapshot(|snap| {
            resolve_foreign_ship_bay_ball_target_in_snap(ctx, snap, char_id, object_id)
        })
        .unwrap_or(object_id);
    ctx.systems
        .get_handle(sys_id)
        .and_then(|sys_handle| {
            sys_handle
                .get_ball_position_sync(caller_ship)
                .zip(sys_handle.get_ball_position_sync(ball_target))
        })
}

/// Single authoritative foreign ship bay (SMA / Fleet Hangar) and nested container reachability
/// check shared by `inventory_bound` and `router::binding_auth` (`AUTHZ-46`, `AUTHZ-50`, `AUTHZ-52`, `AUTHZ-54`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn is_foreign_ship_bay_or_nested_container_reachable_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    it: &InventoryItemRecord,
    docked: Option<i64>,
    at_location: bool,
    hangar_loc_id: i64,
    foreign_ship_pos_pair: Option<(glam::DVec3, glam::DVec3)>,
    allow_departed_location: bool,
) -> bool {
    let Some(t) = ctx.sde.types.get(&it.type_id) else {
        return false;
    };
    let (host_ship, host_type, check_sma, check_fh) =
        if t.category_id == cat_ids::SHIP && it.owner_id != char_id {
            let has_sma = t
                .default_attributes
                .get(&ATTR_SHIP_MAINTENANCE_BAY_CAPACITY)
                .copied()
                .unwrap_or(0.0)
                > 0.0;
            let has_fh = t
                .default_attributes
                .get(&ATTR_FLEET_HANGAR_CAPACITY)
                .copied()
                .unwrap_or(0.0)
                > 0.0;
            if !has_sma && !has_fh {
                return false;
            }
            (it, t, has_sma, has_fh)
        } else if is_container_group(t.group_id, it.type_id) {
            let Some((host, entry_flag)) =
                find_ship_bay_ancestor_in_snap(ctx, snap, it.location_id, it.flag as u16)
            else {
                return false;
            };
            if host.owner_id == char_id {
                return false;
            }
            let Some(ht) = ctx.sde.types.get(&host.type_id) else {
                return false;
            };
            let is_sma = entry_flag == InventoryFlag::ShipHangar as u16
                || entry_flag == InventoryFlag::SpecializedShipHold as u16;
            let is_fh = entry_flag == InventoryFlag::FleetHangar as u16;
            let has_sma = is_sma
                && ht
                    .default_attributes
                    .get(&ATTR_SHIP_MAINTENANCE_BAY_CAPACITY)
                    .copied()
                    .unwrap_or(0.0)
                    > 0.0;
            let has_fh = is_fh
                && ht
                    .default_attributes
                    .get(&ATTR_FLEET_HANGAR_CAPACITY)
                    .copied()
                    .unwrap_or(0.0)
                    > 0.0;
            if !has_sma && !has_fh {
                return false;
            }
            (host, ht, has_sma, has_fh)
        } else {
            return false;
        };

    let acl_ok = session.has_gm_role()
        || (check_sma
            && can_character_access_ship_bay_with_password_snap(
                snap,
                char_id,
                host_ship.item_id,
                host_ship.owner_id,
                true,
                None,
            ))
        || (check_fh
            && can_character_access_ship_bay_with_password_snap(
                snap,
                char_id,
                host_ship.item_id,
                host_ship.owner_id,
                false,
                None,
            ))
        || (it.item_id == host_ship.item_id && {
            let cfg = ship_access_config_snap(snap, host_ship.item_id);
            cfg.password.as_deref().is_some_and(|p| !p.is_empty()) && {
                let in_same_fleet =
                    crate::router::binding_auth::are_characters_in_same_fleet_in_snap(
                        snap,
                        char_id,
                        host_ship.owner_id,
                    );
                let c1 = snap.characters.get(&char_id).map(|c| c.corporation_id);
                let c2 = snap
                    .characters
                    .get(&host_ship.owner_id)
                    .map(|c| c.corporation_id)
                    .or_else(|| {
                        snap.corporations
                            .contains_key(&host_ship.owner_id)
                            .then_some(host_ship.owner_id)
                    });
                let same_corp =
                    c1.is_some_and(|cid| cid > 0 && (cid == host_ship.owner_id || c2 == Some(cid)));
                (check_sma
                    && ((in_same_fleet && cfg.allow_fleet_smb)
                        || (same_corp && cfg.allow_corp_smb)))
                    || (check_fh
                        && ((in_same_fleet && cfg.allow_fleet_hangar)
                            || (same_corp && cfg.allow_corp_hangar)))
            }
        });
    if !acl_ok {
        return false;
    }
    if allow_departed_location {
        return true;
    }
    if docked.is_some() {
        at_location && host_ship.location_id == hangar_loc_id
    } else if let Some(sys_id) = session.solar_system_id {
        if !at_location || host_ship.location_id != i64::from(sys_id) {
            return false;
        }
        let caller_ship = session.ship_id.unwrap_or(0);
        let ship_r = host_type.radius.max(0.0);
        let caller_r = snap
            .items
            .get(&caller_ship)
            .and_then(|s| ctx.sde.types.get(&s.type_id))
            .map(|ct| ct.radius.max(0.0))
            .unwrap_or(0.0);
        let pos_pair = foreign_ship_pos_pair.or_else(|| {
            snap.item_positions
                .get(&caller_ship)
                .zip(snap.item_positions.get(&host_ship.item_id))
                .map(|(&a, &b)| (glam::DVec3::from(a), glam::DVec3::from(b)))
        });
        pos_pair
            .map(|(a, b)| {
                (a.distance(b) - ship_r - caller_r).max(0.0) <= MAX_IN_SPACE_CONTAINER_RANGE_M
            })
            .unwrap_or(false)
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Simulated Fitting Ship/Structure Stubs Registry (`GH #1631`)
// ---------------------------------------------------------------------------

const SIMULATED_SHIP_STUBS_SLOT_KEY: &str = "invbroker_simulated_ship_stubs";
pub(crate) const SIMULATED_STUB_ID_MIN: i64 = 85_000_000;
const SIMULATED_STUB_ID_SPAN: u64 = 5_000_000;
pub(crate) const MAX_SIMULATED_STUBS_PER_SESSION: usize = 128;
const MAX_SIMULATED_STUB_SESSIONS: usize = 4_096;

/// Registered read-only synthetic ship/structure inventory handle (`GH #1631`).
#[derive(Debug, Clone)]
struct SimulatedShipStubEntry {
    stub_id: i64,
    user_id: u64,
    char_id: i64,
    bound_location_id: i64,
    is_docked: bool,
    type_id: u32,
    canonical_key: String,
}

#[derive(Default)]
struct SimulatedShipStubState {
    sessions: HashMap<u64, VecDeque<SimulatedShipStubEntry>>,
    active_ids: HashSet<i64>,
    last_touch_seq: HashMap<u64, u64>,
    touch_counter: u64,
}

impl SimulatedShipStubState {
    fn touch_session(&mut self, session_id: u64) {
        self.touch_counter = self.touch_counter.saturating_add(1);
        let seq = self.touch_counter;
        self.last_touch_seq.insert(session_id, seq);
    }

    fn remove_session_bucket(&mut self, session_id: u64) -> Vec<(u64, i64)> {
        self.last_touch_seq.remove(&session_id);
        let Some(bucket) = self.sessions.remove(&session_id) else {
            return Vec::new();
        };
        let mut removed = Vec::with_capacity(bucket.len());
        for entry in bucket {
            self.active_ids.remove(&entry.stub_id);
            removed.push((session_id, entry.stub_id));
        }
        removed
    }

    fn remove_entries(&mut self, targets: &[(u64, i64)]) {
        for &(session_id, stub_id) in targets {
            let mut drop_empty = false;
            if let Some(bucket) = self.sessions.get_mut(&session_id) {
                let before = bucket.len();
                bucket.retain(|e| e.stub_id != stub_id);
                if bucket.len() != before {
                    self.active_ids.remove(&stub_id);
                }
                drop_empty = bucket.is_empty();
            }
            if drop_empty {
                self.sessions.remove(&session_id);
                self.last_touch_seq.remove(&session_id);
            }
        }
    }

    fn prune_where(&mut self, mut should_remove: impl FnMut(&SimulatedShipStubEntry) -> bool) {
        let mut empty_sessions = Vec::new();
        let mut removed_ids = Vec::new();
        for (&sid, bucket) in &mut self.sessions {
            bucket.retain(|e| {
                let drop_entry = should_remove(e);
                if drop_entry {
                    removed_ids.push(e.stub_id);
                }
                !drop_entry
            });
            if bucket.is_empty() {
                empty_sessions.push(sid);
            }
        }
        for sid in empty_sessions {
            self.sessions.remove(&sid);
            self.last_touch_seq.remove(&sid);
        }
        for id in removed_ids {
            self.active_ids.remove(&id);
        }
    }
}

/// Bounded per-session registry of synthetic simulated inventory stubs (`GH #1631`).
#[derive(Default)]
struct SimulatedShipStubRegistry {
    next_offset: AtomicU64,
    state: RwLock<SimulatedShipStubState>,
}

fn simulated_ship_stub_registry(ctx: &ServerContext) -> Arc<SimulatedShipStubRegistry> {
    ctx.db.get_or_init_transient_runtime_slot(
        SIMULATED_SHIP_STUBS_SLOT_KEY,
        SimulatedShipStubRegistry::default,
    )
}

fn existing_simulated_ship_stub_registry(
    ctx: &ServerContext,
) -> Option<Arc<SimulatedShipStubRegistry>> {
    ctx.db
        .get_transient_runtime_slot::<SimulatedShipStubRegistry>(SIMULATED_SHIP_STUBS_SLOT_KEY)
        .flatten()
}

/// Returns `true` when `item_id` falls within the synthetic simulated ship/structure stub range
/// `[85_000_000, 90_000_000)` (`GH #1631`).
#[cfg(test)]
pub(crate) fn is_simulated_ship_stub_id(item_id: i64) -> bool {
    const SIMULATED_STUB_ID_MAX_EXCLUSIVE: i64 =
        SIMULATED_STUB_ID_MIN + (SIMULATED_STUB_ID_SPAN as i64);
    (SIMULATED_STUB_ID_MIN..SIMULATED_STUB_ID_MAX_EXCLUSIVE).contains(&item_id)
}

pub(crate) fn current_effective_inventory_location(session: &SessionState) -> Option<i64> {
    session
        .station_id
        .or(session.structure_id)
        .or_else(|| session.solar_system_id.map(i64::from))
        .filter(|&id| id > 0)
}

fn is_stub_id_free_in_world_snap(snap: &WorldStateSnapshot, item_id: i64) -> bool {
    !snapshot_contains_entity_id(snap, item_id)
        && snap.items.ids_in_location(item_id).next().is_none()
}

pub(crate) fn is_stub_candidate_free_in_snap(ctx: &ServerContext, cand: i64) -> bool {
    let in_sde = ctx.sde.stations.contains_key(&cand)
        || ctx.sde.celestial_system_by_id.contains_key(&cand)
        || ctx.sde.stars.contains_key(&cand)
        || ctx.sde.jumps.contains_key(&cand)
        || ctx.sde.npc_corporations.contains_key(&cand)
        || ctx.sde.agents.contains_key(&cand)
        || u32::try_from(cand).ok().is_some_and(|id| {
            ctx.sde.solar_systems.contains_key(&id)
                || ctx.sde.constellations.contains_key(&id)
                || ctx.sde.regions.contains_key(&id)
        });
    if in_sde {
        return false;
    }
    ctx.db
        .with_snapshot(|snap| is_stub_id_free_in_world_snap(snap, cand))
}

/// Allocates or reuses a bounded per-session read-only simulated fitting stub ID (`GH #1631`).
pub(crate) fn register_or_reuse_simulated_ship_stub(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    bound_location_id: i64,
    type_id: u32,
    canonical_key: &str,
) -> Result<i64, BridgeRpcError> {
    let user_id = ServerContext::require_auth(session)?;
    let is_docked = session.station_id.or(session.structure_id).is_some();
    let reg = simulated_ship_stub_registry(ctx);
    let existing_opt = {
        let guard = reg.state.read().unwrap_or_else(|e| e.into_inner());
        guard.sessions.get(&session.session_id).and_then(|bucket| {
            bucket
                .iter()
                .rev()
                .find(|e| {
                    e.user_id == user_id
                        && e.char_id == char_id
                        && e.bound_location_id == bound_location_id
                        && e.is_docked == is_docked
                        && e.canonical_key == canonical_key
                })
                .map(|e| e.stub_id)
        })
    };
    let mut collided_id: Option<i64> = None;
    if let Some(existing_id) = existing_opt {
        if is_stub_candidate_free_in_snap(ctx, existing_id) {
            return Ok(existing_id);
        }
        collided_id = Some(existing_id);
    }

    for _ in 0..8_192 {
        let offset = reg.next_offset.fetch_add(1, Ordering::Relaxed) % SIMULATED_STUB_ID_SPAN;
        let cand = SIMULATED_STUB_ID_MIN + (offset as i64);
        if !is_stub_candidate_free_in_snap(ctx, cand) {
            continue;
        }
        let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
        let race_existing_opt = guard.sessions.get(&session.session_id).and_then(|bucket| {
            bucket
                .iter()
                .rev()
                .find(|e| {
                    e.user_id == user_id
                        && e.char_id == char_id
                        && e.bound_location_id == bound_location_id
                        && e.is_docked == is_docked
                        && e.canonical_key == canonical_key
                })
                .map(|e| e.stub_id)
        });
        if let Some(existing_id) = race_existing_opt {
            if Some(existing_id) != collided_id {
                drop(guard);
                if is_stub_candidate_free_in_snap(ctx, existing_id) {
                    return Ok(existing_id);
                }
                collided_id = Some(existing_id);
                continue;
            }
        }
        if guard.active_ids.contains(&cand) {
            continue;
        }
        let mut evicted_bindings: Vec<(u64, i64)> = Vec::new();
        if let Some(bad_id) = collided_id {
            guard.remove_entries(&[(session.session_id, bad_id)]);
            evicted_bindings.push((session.session_id, bad_id));
        }
        if !guard.sessions.contains_key(&session.session_id)
            && guard.sessions.len() >= MAX_SIMULATED_STUB_SESSIONS
        {
            if let Some(oldest_sid) = guard
                .sessions
                .keys()
                .copied()
                .filter(|&sid| sid != session.session_id)
                .min_by_key(|sid| guard.last_touch_seq.get(sid).copied().unwrap_or(0))
            {
                evicted_bindings.extend(guard.remove_session_bucket(oldest_sid));
            }
        }
        guard.touch_session(session.session_id);
        let mut bucket_evicted = Vec::new();
        {
            let bucket = guard.sessions.entry(session.session_id).or_default();
            while bucket.len() >= MAX_SIMULATED_STUBS_PER_SESSION {
                if let Some(evicted) = bucket.pop_front() {
                    bucket_evicted.push(evicted.stub_id);
                }
            }
            bucket.push_back(SimulatedShipStubEntry {
                stub_id: cand,
                user_id,
                char_id,
                bound_location_id,
                is_docked,
                type_id,
                canonical_key: canonical_key.to_owned(),
            });
        }
        for old_id in bucket_evicted {
            guard.active_ids.remove(&old_id);
            evicted_bindings.push((session.session_id, old_id));
        }
        guard.active_ids.insert(cand);
        // Drop registry lock before purging evicted bindings from `ctx.bound_objects`.
        drop(guard);
        if !evicted_bindings.is_empty() {
            ctx.release_invbroker_bindings_by_session_and_object(&evicted_bindings);
        }
        return Ok(cand);
    }

    Err(fake_item_not_found_err(format!(
        "No synthetic stub inventory slot available for `{canonical_key}`"
    )))
}

/// Returns `(is_docked, bound_location_id)` for an active simulated stub owned by
/// `(session_id, char_id)`, or `None` if absent or shadowed by a world entity (`GH #1631`).
pub(crate) fn simulated_ship_stub_residency(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    item_id: i64,
) -> Option<(bool, i64)> {
    let reg = existing_simulated_ship_stub_registry(ctx)?;
    let residency_opt = {
        let guard = reg.state.read().unwrap_or_else(|e| e.into_inner());
        if !guard.active_ids.contains(&item_id) {
            None
        } else {
            guard.sessions.get(&session_id).and_then(|bucket| {
                bucket
                    .iter()
                    .rev()
                    .find(|e| e.stub_id == item_id && e.char_id == char_id)
                    .map(|e| (e.is_docked, e.bound_location_id))
            })
        }
    };
    // Snapshot guard runs only after dropping `reg.state` to avoid nested lock orders.
    residency_opt.filter(|_| {
        ctx.db
            .with_snapshot(|snap| is_stub_id_free_in_world_snap(snap, item_id))
    })
}

/// Removes all simulated fitting inventory stubs owned by `session_id` (called on disconnect /
/// session teardown, `GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_session(ctx: &ServerContext, session_id: u64) {
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    let _ = guard.remove_session_bucket(session_id);
}

/// Removes all simulated fitting inventory stubs owned by `user_id`, even if their `bound_objects`
/// handles were already released via `OID-` (`GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_user(ctx: &ServerContext, user_id: u64) {
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    guard.prune_where(|e| e.user_id == user_id);
}

/// Directly prunes simulated fitting stubs for `char_id` whose residency or transition reason is
/// invalidated by `(system_id, active_dock_id, reason)`, regardless of whether `bound_objects`
/// still holds a live entry (`OID-` safe, `GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_transition(
    ctx: &ServerContext,
    char_id: i64,
    system_id: u32,
    active_dock_id: Option<i64>,
    reason: &str,
) {
    if crate::router::binding_transition_policy::classify_invbroker_transition(reason)
        == crate::router::binding_transition_policy::InvbrokerTransitionDecision::KeepAlways
    {
        return;
    }
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    guard.prune_where(|e| {
        e.char_id == char_id
            && crate::router::binding_transition_policy::should_invalidate_simulated_stub_on_transition(
                e.is_docked,
                e.bound_location_id,
                system_id,
                active_dock_id,
                reason,
            )
    });
}

/// Removes specific `(session_id, stub_id)` simulated fitting inventory stubs (called on `OID-` /
/// single bound-object release, `GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_entries(ctx: &ServerContext, entries: &[(u64, i64)]) {
    if entries.is_empty() {
        return;
    }
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    guard.remove_entries(entries);
}

/// Resolves a simulated stub hull `type_id` pinned to `(session_id, char_id, is_docked, bound_location_id)`
/// for transition-invalidation test assertions (`GH #1631`).
#[cfg(test)]
pub(crate) fn resolve_simulated_ship_stub_type_id_for_session_location(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    item_id: i64,
    is_docked: bool,
    bound_location_id: i64,
) -> Option<u32> {
    lookup_simulated_ship_stub_type_id(
        ctx,
        char_id,
        item_id,
        is_docked,
        Some((session_id, bound_location_id)),
    )
}

pub(crate) fn lookup_simulated_ship_stub_type_id(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
    is_docked: bool,
    session_loc_filter: Option<(u64, i64)>,
) -> Option<u32> {
    let reg = existing_simulated_ship_stub_registry(ctx)?;
    let stub_type_opt = {
        let guard = reg.state.read().unwrap_or_else(|e| e.into_inner());
        if !guard.active_ids.contains(&item_id) {
            None
        } else {
            let matches_entry = |e: &SimulatedShipStubEntry| {
                e.stub_id == item_id && e.char_id == char_id && e.is_docked == is_docked
            };
            match session_loc_filter {
                Some((sid, loc)) => guard.sessions.get(&sid).and_then(|bucket| {
                    bucket
                        .iter()
                        .rev()
                        .find(|e| matches_entry(e) && e.bound_location_id == loc)
                        .map(|e| e.type_id)
                }),
                None => guard
                    .sessions
                    .values()
                    .flat_map(|bucket| bucket.iter().rev())
                    .find(|e| matches_entry(e))
                    .map(|e| e.type_id),
            }
        }
    };
    // Snapshot guard runs only after dropping `reg.state` to avoid nested lock orders.
    stub_type_opt.filter(|_| {
        ctx.db
            .with_snapshot(|snap| is_stub_id_free_in_world_snap(snap, item_id))
    })
}

pub(crate) fn lookup_simulated_ship_stub_type_id_for_session(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    item_id: i64,
) -> Option<u32> {
    if session.user_id.is_none() || Some(char_id) != session.character_id {
        return None;
    }
    let effective_loc = current_effective_inventory_location(session)?;
    let is_docked = session.station_id.or(session.structure_id).is_some();
    lookup_simulated_ship_stub_type_id(
        ctx,
        char_id,
        item_id,
        is_docked,
        Some((session.session_id, effective_loc)),
    )
}

/// Returns `true` when `item_id` is a live simulated ship/structure stub for `session` and `char_id`.
pub(crate) fn is_live_simulated_ship_stub_for_session(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    item_id: i64,
) -> bool {
    lookup_simulated_ship_stub_type_id_for_session(ctx, session, char_id, item_id).is_some()
}

/// Resolves a stub ship `type_id` for a missing ship inventory handle (`GH #803` dynamically
/// spawned destroyed ships and `GH #1631` V24 simulated fitting stubs; hardcoded demo starter ship
/// fabrication removed per `AUTHZ-29`).
#[cfg(test)]
pub(crate) fn resolve_missing_ship_stub_type_id(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
    authenticated: bool,
    is_docked: bool,
    _active_ship_id: Option<i64>,
) -> Option<u32> {
    if let Some(tid) = resolve_missing_dynamic_ship_stub_type_id(ctx, char_id, item_id) {
        return Some(tid);
    }
    if !authenticated {
        return None;
    }
    lookup_simulated_ship_stub_type_id(ctx, char_id, item_id, is_docked, None)
}

// ---------------------------------------------------------------------------
// CRAB Beacon Loot Access Helpers
// ---------------------------------------------------------------------------

pub const TYPE_CRAB_BEACON: TypeId = 60_244;
pub const TYPE_CARRIER_CRAB_BEACON: TypeId = 92_183;

/// Returns `true` if `type_id` is a CRAB beacon hull/deployable type.
pub fn is_crab_beacon_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    matches!(type_id, TYPE_CRAB_BEACON | TYPE_CARRIER_CRAB_BEACON)
        || sde
            .types
            .get(&type_id)
            .is_some_and(|t| t.group_id == GROUP_CRAB_BEACON)
}

/// Pure read-only evaluation of CRAB beacon loot access against `snap` using the caller's single
/// server clock `now` (`AUTHZ-49`).
///
/// Returns `Ok(None)` if `container_id` is not a CRAB beacon, `Ok(Some(true))` if `char_id` is
/// permitted to loot/bind the beacon, or `Err(...)` if the scan is not finished, the 2-minute
/// deployer window is restricted to another pilot, or the beacon has self-destructed.
pub(crate) fn check_crab_loot_access_in_snap(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    container_id: i64,
    char_id: i64,
    is_gm: bool,
    now: u64,
) -> Result<Option<bool>, BridgeRpcError> {
    let is_beacon = snap
        .items
        .get(&container_id)
        .is_some_and(|it| is_crab_beacon_type(sde, it.type_id))
        || snap.crab_beacons.beacons.contains_key(&container_id);
    if !is_beacon {
        return Ok(None);
    }
    let Some(rec) = snap.crab_beacons.beacons.get(&container_id) else {
        return Err(BridgeRpcError::with_client_error(
            "CrabScanInProgress",
            "CrabScanInProgress",
            ClientError::CustomInfo("CrabScanInProgress".to_owned()),
        ));
    };
    match rec.phase {
        CrabBeaconPhase::Idle | CrabBeaconPhase::Linking | CrabBeaconPhase::Scanning => {
            Err(BridgeRpcError::with_client_error(
                "CrabScanInProgress",
                "CrabScanInProgress",
                ClientError::CustomInfo("CrabScanInProgress".to_owned()),
            ))
        }
        CrabBeaconPhase::LootRestricted if now < rec.self_destruct_at_sec => {
            if is_gm || char_id == rec.deployer_char_id {
                Ok(Some(true))
            } else {
                Err(BridgeRpcError::with_client_error(
                    "LootOwnershipRestricted",
                    "LootOwnershipRestricted",
                    ClientError::CustomInfo("LootOwnershipRestricted".to_owned()),
                ))
            }
        }
        CrabBeaconPhase::LootRestricted | CrabBeaconPhase::SelfDestructed => {
            Err(BridgeRpcError::from_user_key(UserErrorKey::ItemNotFound))
        }
    }
}

// ---------------------------------------------------------------------------
// Module EWAR Flush & Space/Dungeon PvE Hook Port
// ---------------------------------------------------------------------------

const GROUP_WARP_SCRAMBLER: u32 = 52;

/// World-sim runtime hook ports inverted from `pve` (`pve_content_providers`) into
/// `runtime` / `platform` via [`register_space_dungeon_pve_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct SpaceDungeonPveHooks {
    pub register_dynamic_cosmic_anomaly:
        fn(&ServerContext, u32, u32, u64) -> (String, i64, String),
    pub find_active_dungeon_id_for_exit: fn(&ServerContext, u32, [f64; 3]) -> Option<u32>,
    pub ewar_jamming_type:
        fn(&eve_sde::InvType, Option<u32>, bool, Option<f64>) -> Option<&'static str>,
    pub remove_projected_remote_assistance: fn(&ServerContext, i64, i64),
}

/// Registers space/dungeon runtime hooks onto `sde` during `ServerContext` initialization.
pub fn register_space_dungeon_pve_hooks(sde: &SdeRegistry, hooks: SpaceDungeonPveHooks) {
    sde.set_runtime_hook(hooks);
}

pub(crate) fn try_space_dungeon_pve_hooks(sde: &SdeRegistry) -> Option<Arc<SpaceDungeonPveHooks>> {
    sde.get_runtime_hook::<SpaceDungeonPveHooks>()
}

/// Applies post-flush projected EWAR/remote-assistance cache cleanup and emits `OnEwarEnd`.
pub(crate) fn finish_flushed_module_ewar(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
    module_id: i64,
    snap: ModuleEwarFlushSnapshot,
) -> Vec<i64> {
    let ewar_targets: Vec<(i64, &'static str)> = if !snap.started_targets.is_empty() {
        snap.started_targets
    } else {
        snap.projected_targets
            .into_iter()
            .map(|target| {
                let disables_mwd = ctx
                    .sde
                    .types
                    .get(&target.source_module_type_id)
                    .is_some_and(|t| t.group_id == GROUP_WARP_SCRAMBLER)
                    && eve_dogma::eval_warp_scrambler_effects(
                        &[&target.effective_module],
                        &[0.0],
                        &ctx.sde,
                    )
                    .blocks_mwd;
                let space_hooks = try_space_dungeon_pve_hooks(&ctx.sde);
                let jamming_type = ctx
                    .sde
                    .types
                    .get(&target.source_module_type_id)
                    .and_then(|mod_type| {
                        space_hooks.as_ref().and_then(|hooks| {
                            (hooks.ewar_jamming_type)(
                                mod_type,
                                target.charge_type_id,
                                disables_mwd,
                                None,
                            )
                        })
                    })
                    .unwrap_or("electronic");
                (target.target_ship_id, jamming_type)
            })
            .collect()
    };
    if !snap.affected_ships.is_empty() {
        {
            let mut fit_guard = ctx.ship_fittings.write().unwrap_or_else(|e| e.into_inner());
            for &sid in &snap.affected_ships {
                if let Some(fit) = fit_guard.get_mut(&sid) {
                    fit.remove_projected_ewar(module_id, &ctx.sde);
                }
            }
        }
        for &sid in &snap.affected_ships {
            ctx.push_fit_projection_for_ship(sid);
        }
    }
    if !snap.remote_assistance_affected_ships.is_empty() {
        let can_push = eve_db::lock_rank::held_lock_ranks().is_empty();
        for &sid in &snap.remote_assistance_affected_ships {
            if can_push {
                ctx.invalidate_and_push_fit(sid);
            } else {
                ctx.invalidate_ship_fitting_cache_only(sid);
            }
        }
    }
    for (target_sid, jamming_type) in ewar_targets {
        let mut notified = false;
        if char_id > 0 {
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                OnEwarEnd {
                    source_ball_id: ship_id,
                    module_id,
                    target_ball_id: target_sid,
                    jamming_type: jamming_type.into(),
                },
            );
            notified = true;
        }
        let target_owner = ctx
            .db
            .with_snapshot(|db_snap| db_snap.items.get(&target_sid).map(|i| i.owner_id))
            .unwrap_or(0);
        if target_owner > 0 && target_owner != char_id {
            ctx.emit_typed(
                NotificationTarget::Character(target_owner),
                OnEwarEnd {
                    source_ball_id: ship_id,
                    module_id,
                    target_ball_id: target_sid,
                    jamming_type: jamming_type.into(),
                },
            );
            notified = true;
        }
        if !notified {
            if let Some(sys_id) = solar_system_id {
                ctx.emit_typed_with_id_type(
                    NotificationTarget::SolarSystem(sys_id),
                    "solarsystemid",
                    OnEwarEnd {
                        source_ball_id: ship_id,
                        module_id,
                        target_ball_id: target_sid,
                        jamming_type: jamming_type.into(),
                    },
                );
            }
        }
    }
    snap.affected_ships
}

/// Removes active/projected EWAR state for `(ship_id, module_id)` and emits
/// `OnEwarEnd(sourceBallID, moduleID, targetBallID, jammingType)` without purging
/// a still-fitted module from `godma.StateManager.invitems`.
pub fn flush_module_ewar_end(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
    module_id: i64,
) -> Vec<i64> {
    let allow_db_source_fallback = ctx.db.with_snapshot(|s| {
        s.items
            .get(&module_id)
            .is_some_and(|i| i.location_id == ship_id)
    });

    let mut merged = ModuleEwarFlushSnapshot::default();
    for (sid, handle) in ctx.systems.active_system_handles() {
        let view = handle.view();
        let may_hold_state = solar_system_id == Some(sid)
            || view.ewar.active_ewar_starts.contains_key(&(ship_id, module_id))
            || view
                .ewar
                .projected_ewar_sources
                .get(&module_id)
                .copied()
                .is_some_and(|src| src == ship_id)
            || (allow_db_source_fallback
                && view
                    .ewar
                    .projected_ewar
                    .values()
                    .any(|list| list.iter().any(|e| e.source_module_id == module_id)))
            || view.ewar.remote_assistance.values().any(|list| {
                list.iter()
                    .any(|e| e.source_ship_id == ship_id && e.module_id == module_id)
            });
        if !may_hold_state {
            continue;
        }
        if let Ok(snap) = handle.flush_module_ewar_sync(ship_id, module_id, allow_db_source_fallback)
        {
            merged.started_targets.extend(snap.started_targets);
            merged.projected_targets.extend(snap.projected_targets);
            for aff_sid in snap.affected_ships {
                if !merged.affected_ships.contains(&aff_sid) {
                    merged.affected_ships.push(aff_sid);
                }
            }
            for aff_sid in snap.remote_assistance_affected_ships {
                if !merged.remote_assistance_affected_ships.contains(&aff_sid) {
                    merged.remote_assistance_affected_ships.push(aff_sid);
                }
            }
        }
    }
    finish_flushed_module_ewar(ctx, char_id, solar_system_id, ship_id, module_id, merged)
}

/// Flushes all active EWAR projections and remote assistance originating from OR targeting `ship_id`,
/// emitting `OnEwarEnd` to both attacker and victim.
pub fn flush_ship_all_ewar_sync(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: Option<u32>,
    ship_id: i64,
) -> Vec<(i64, i64)> {
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    let mut unresolved: Vec<i64> = Vec::new();
    for (_, handle) in ctx.systems.active_system_handles() {
        let view = handle.view();
        for (&(src_sid, mod_id), targets) in &view.ewar.active_ewar_starts {
            if (src_sid == ship_id || targets.iter().any(|&(tid, _)| tid == ship_id))
                && !pairs.contains(&(src_sid, mod_id))
            {
                pairs.push((src_sid, mod_id));
            }
        }
        for (&mod_id, &src_sid) in &view.ewar.projected_ewar_sources {
            if src_sid == ship_id && !pairs.contains(&(src_sid, mod_id)) {
                pairs.push((src_sid, mod_id));
            }
        }
        if let Some(list) = view.ewar.projected_ewar.get(&ship_id) {
            for eff in list {
                let mod_id = eff.source_module_id;
                if let Some(&src_sid) = view.ewar.projected_ewar_sources.get(&mod_id) {
                    if src_sid > 0 && !pairs.contains(&(src_sid, mod_id)) {
                        pairs.push((src_sid, mod_id));
                    }
                } else if !unresolved.contains(&mod_id) {
                    unresolved.push(mod_id);
                }
            }
        }
        for (&tgt_sid, list) in &view.ewar.remote_assistance {
            for entry in list {
                if (entry.source_ship_id == ship_id || tgt_sid == ship_id)
                    && entry.source_ship_id > 0
                    && !pairs.contains(&(entry.source_ship_id, entry.module_id))
                {
                    pairs.push((entry.source_ship_id, entry.module_id));
                }
            }
        }
    }
    if !unresolved.is_empty() {
        ctx.db.with_snapshot(|s| {
            for mod_id in unresolved {
                if let Some(src_sid) = s
                    .items
                    .get(&mod_id)
                    .map(|i| i.location_id)
                    .filter(|&sid| sid > 0)
                {
                    if !pairs.contains(&(src_sid, mod_id)) {
                        pairs.push((src_sid, mod_id));
                    }
                }
            }
        });
    }
    let space_hooks = try_space_dungeon_pve_hooks(&ctx.sde);
    for &(src_sid, mod_id) in &pairs {
        let src_char = if src_sid == ship_id && char_id > 0 {
            char_id
        } else {
            ctx.db
                .with_snapshot(|s| s.items.get(&src_sid).map(|i| i.owner_id))
                .unwrap_or(0)
        };
        let _ = flush_module_ewar_end(ctx, src_char, solar_system_id, src_sid, mod_id);
        if let Some(hooks) = space_hooks.as_ref() {
            (hooks.remove_projected_remote_assistance)(ctx, src_sid, mod_id);
        }
    }
    pairs
}

// ---------------------------------------------------------------------------
// Incursion & Abyssal System Effect Helpers (`#1681` Track 3f)
// ---------------------------------------------------------------------------

/// Summary returned after completing a Sansha Incursion site and paying out fleet ISK/LP.
#[derive(Debug, Clone)]
pub struct IncursionCompletionResult {
    pub site_id: String,
    pub tier: String,
    pub fleet_size: usize,
    pub fleet_scale_factor: f64,
    pub isk_per_pilot: i64,
    pub concord_lp_per_pilot: i64,
    pub influence: f64,
    pub state: String,
    pub mothership_spawned: bool,
    pub incursion_ended: bool,
}

/// Sansha Incursion tale template identifier (`5158`, matching the client dungeon ID of the Sansha
/// mothership encounter in `talecommon/const.pyj` `INCURSION_INFO_BY_DUNGEONID`) used in `taleMgr`
/// results and tale notices.
pub const INCURSION_TALE_TEMPLATE_ID: u64 = 5158;

/// Emits `OnInfluenceUpdate` and `OnTaleRemove` notifications across online constellation pilots
/// after an Incursion site completes.
pub fn emit_incursion_completion_combat_notifications(
    db: &Arc<eve_db::WorldRepository>,
    sde: &SdeRegistry,
    pending_notifications: Option<
        &dyn eve_db::lock_rank::AnyRwLock<
            HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>,
        >,
    >,
    notify_tx: Option<
        &tokio::sync::broadcast::Sender<(
            i64,
            crate::router::cache_notifications::PendingMachoNotification,
        )>,
    >,
    result: &IncursionCompletionResult,
) {
    let info = db.with_snapshot(|snap| {
        snap.pve_special_sites
            .incursions
            .values()
            .find(|inc| inc.sites.iter().any(|s| s.site_id == result.site_id))
            .map(|inc| (inc.constellation_id, inc.tale_id))
    });
    let Some((cid, tale_id)) = info else {
        return;
    };
    let now_ft = db.clock().now_blueos_filetime_ticks();
    let payload = PyRep::keyval([
        ("influence", PyRep::Real(result.influence)),
        ("lastUpdated", PyRep::Integer(now_ft)),
    ]);

    let online_chars: Vec<(i64, u64)> = db
        .online_sessions_snapshot()
        .into_iter()
        .filter_map(|(uid, _)| {
            db.get_online_session(uid)
                .and_then(|os| os.character_id.map(|char_id| (char_id, uid)))
        })
        .collect();
    let chars = db.with_snapshot(|snap| {
        online_chars
            .into_iter()
            .filter_map(|(char_id, uid)| {
                let c = snap.characters.get(&char_id)?;
                let in_constellation = sde
                    .solar_systems
                    .get(&c.solar_system_id)
                    .is_some_and(|sys| sys.constellation_id == cid);
                (c.user_id == uid && in_constellation).then_some((c.character_id, Some(uid)))
            })
            .collect::<Vec<_>>()
    });

    for (target_char_id, target_user_id) in chars {
        emit_typed_target_to_char_with_id_type(
            crate::router::cache_notifications::dispatch_scope_from_db(db),
            db.next_notification_seq_id(),
            pending_notifications,
            notify_tx,
            target_char_id,
            target_user_id,
            "solarsystemid",
            now_ft,
            OnInfluenceUpdate {
                tale_id,
                new_influence_data: payload.clone(),
            },
        );

        if result.incursion_ended {
            emit_typed_target_to_char_with_id_type(
                crate::router::cache_notifications::dispatch_scope_from_db(db),
                db.next_notification_seq_id(),
                pending_notifications,
                notify_tx,
                target_char_id,
                target_user_id,
                "solarsystemid",
                now_ft,
                OnTaleRemove {
                    tale_id,
                    template_class_id: 1,
                    template_id: INCURSION_TALE_TEMPLATE_ID as i64,
                },
            );
        }
    }
}

pub const INCURSION_EFFECT_BEACON_VANGUARD: u32 = 3069;
pub const INCURSION_EFFECT_BEACON_ASSAULT: u32 = 3493;
pub const INCURSION_EFFECT_BEACON_HQ: u32 = 3494;

const GROUP_EFFECT_BEACON: u32 = 920;
const GROUP_METALIMINAL_STORM: u32 = 1975;
const GROUP_RIG_CARGO: u32 = 782;
const GROUP_ENTOSIS_LINK: u32 = 1313;
const GROUP_CAPSULE: u32 = 29;

/// Evaluated Sansha Incursion system-wide penalties and cyno-jam status for a solar system.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncursionSystemEffects {
    pub constellation_id: u32,
    pub effect_type_id: u32,
    pub influence: f64,
    pub cyno_jammed: bool,
    pub shield_penalty: f64,
    pub armor_penalty: f64,
    pub capacitor_penalty: f64,
    pub damage_penalty: f64,
    pub resistance_penalty: f64,
    pub bounty_penalty: f64,
    pub lp_penalty: f64,
}

/// Lock-free computation of active Sansha Incursion system effects directly from `snap`.
pub(crate) fn compute_incursion_system_effects_in_snap(
    sde: &SdeRegistry,
    snap: &WorldStateSnapshot,
    solar_system_id: SolarSystemId,
) -> Option<IncursionSystemEffects> {
    let const_id = sde
        .solar_systems
        .get(&solar_system_id)
        .map(|s| s.constellation_id)?;
    let inc = snap.pve_special_sites.incursions.get(&const_id)?;
    if inc.influence <= 0.0
        || inc.mothership_defeated
        || inc.state == "Ended"
        || inc.state == "Withdrawing"
    {
        return None;
    }
    let (effect_type_id, base_mag) = if solar_system_id == inc.hq_solar_system_id {
        (INCURSION_EFFECT_BEACON_HQ, 0.50)
    } else if inc.assault_solar_system_ids.contains(&solar_system_id) {
        (INCURSION_EFFECT_BEACON_ASSAULT, 0.25)
    } else if inc.vanguard_solar_system_ids.contains(&solar_system_id)
        || solar_system_id == inc.staging_solar_system_id
    {
        (INCURSION_EFFECT_BEACON_VANGUARD, 0.10)
    } else {
        return None;
    };
    let inf = inc.influence.clamp(0.0, 1.0);
    let mag = base_mag * inf;
    Some(IncursionSystemEffects {
        constellation_id: const_id,
        effect_type_id,
        influence: inf,
        // Drop Sansha cyno suppression while the Mothership encounter is mobilized (influence <= 0.10)
        // so fleets can cyno in capitals even if slight influence regeneration occurs before engagement.
        cyno_jammed: inf > 0.0 && ((!inc.mothership_spawned && inc.state != "Mobilizing") || inf > 0.10),
        shield_penalty: mag,
        armor_penalty: mag,
        capacitor_penalty: mag,
        damage_penalty: mag,
        resistance_penalty: mag,
        bounty_penalty: mag,
        lp_penalty: mag,
    })
}

/// Computes active Sansha Incursion system effects for `solar_system_id`, scaled by influence.
/// Returns `None` if no incursion is active or once the incursion enters `Withdrawing` / `Ended`.
pub fn compute_incursion_system_effects(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
) -> Option<IncursionSystemEffects> {
    ctx.db.with_snapshot(|snap| {
        compute_incursion_system_effects_in_snap(&ctx.sde, snap, solar_system_id)
    })
}

/// Returns the active Sansha system-wide dbuffs `(dbuff_id, value)` for `solar_system_id`,
/// scaled by influence. Returns an empty vector when the incursion withdraws or ends.
pub fn get_incursion_system_wide_dbuffs(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
) -> Vec<(u32, f64)> {
    let Some(eff) = compute_incursion_system_effects(ctx, solar_system_id) else {
        return Vec::new();
    };
    let pct = eff.resistance_penalty * 100.0;
    // dbuff 10 = Shield Resistance PostPercent (`[271, 272, 273, 274]`)
    // dbuff 13 = Armor Resistance PostPercent (`[267, 268, 269, 270]`)
    vec![(10, pct), (13, pct)]
}

/// Declaratively applies Abyssal weather modifiers to an evaluated ship attribute map without mutating persisted
/// item snapshots.
pub fn apply_abyssal_weather_to_ship_attrs(
    weather: AbyssalWeatherKind,
    penalty_pct: f64,
    bonus_pct: f64,
    attrs: &mut HashMap<AttributeId, f64>,
) {
    let pen = penalty_pct / 100.0;
    let bon = bonus_pct / 100.0;
    let range_mult = (1.0 - pen).max(0.1);
    let mut modify_attr = |aid: AttributeId, mult: f64, is_res_pen: bool| {
        if let Some(val) = attrs.get_mut(&aid) {
            *val = if is_res_pen {
                (*val * (1.0 + pen)).clamp(0.0, 1.0)
            } else {
                *val * mult
            };
        }
    };
    match weather {
        AbyssalWeatherKind::Electrical => {
            modify_attr(271, 1.0, true);
            modify_attr(267, 1.0, true);
            modify_attr(113, 1.0, true);
            modify_attr(55, (1.0 - bon).max(0.1), false);
        }
        AbyssalWeatherKind::Dark => {
            modify_attr(37, 1.0 + bon, false);
            modify_attr(54, range_mult, false);
            modify_attr(158, range_mult, false);
        }
        AbyssalWeatherKind::Exotic => {
            modify_attr(273, 1.0, true);
            modify_attr(269, 1.0, true);
            modify_attr(109, 1.0, true);
            modify_attr(564, 1.0 + bon, false);
        }
        AbyssalWeatherKind::Firestorm => {
            modify_attr(265, 1.0 + bon, false);
            modify_attr(274, 1.0, true);
            modify_attr(270, 1.0, true);
            modify_attr(110, 1.0, true);
        }
        AbyssalWeatherKind::Gamma => {
            modify_attr(263, 1.0 + bon, false);
            modify_attr(272, 1.0, true);
            modify_attr(268, 1.0, true);
            modify_attr(111, 1.0, true);
        }
    }
}

// ---------------------------------------------------------------------------
// Tactical Module Remote Assistance & Ship Attribute Helpers (`#1681` Track 3f)
// ---------------------------------------------------------------------------

/// Removes any projected Remote Sensor Booster / Remote Tracking Computer entry from `(source_ship_id, source_module_id)`.
pub fn remove_projected_remote_assistance(
    ctx: &ServerContext,
    source_ship_id: i64,
    source_module_id: i64,
) {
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

/// Applies V24 Bastion, Siege, Triage, CEHE, TSB, Entosis, Cargohold Rig, Wubble, and Remote Assistance Impedance attributes.
pub fn apply_tactical_module_ship_attributes(
    ctx: &ServerContext,
    ship_id: i64,
    attrs: &mut HashMap<u16, f64>,
) {
    let now_unix = ctx.now_unix_secs();
    let (owner_id, ship_type_id, active_mod_tids, online_mod_tids, tsb_penalty_active) =
        ctx.db.with_snapshot(|snap| {
            let Some(ship) = snap.items.get(&ship_id) else {
                return (0, 0, Vec::new(), Vec::new(), false);
            };
            let mut act = Vec::new();
            let mut onl = Vec::new();
            for item in snap.items.items_in_location(ship_id) {
                if matches!(
                    classify_slot_flag(item.flag as u16),
                    SlotKind::Low | SlotKind::Med | SlotKind::High | SlotKind::Rig
                ) {
                    if snap
                        .module_online_states
                        .get(&item.item_id)
                        .copied()
                        .unwrap_or(true)
                    {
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

    let cargo_rig_count = online_mod_tids
        .iter()
        .filter(|&&tid| {
            ctx.sde
                .types
                .get(&tid)
                .is_some_and(|t| t.group_id == GROUP_RIG_CARGO)
        })
        .count();
    if cargo_rig_count > 0 {
        if let Some(vel) = attrs.get_mut(&37) {
            *vel *= 0.90_f64.powi(cargo_rig_count as i32);
        }
    }

    if online_mod_tids.iter().any(|&tid| {
        ctx.sde
            .types
            .get(&tid)
            .is_some_and(|t| t.group_id == GROUP_ENTOSIS_LINK)
    }) {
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
        let base_targets = ctx
            .sde
            .types
            .get(&ship_type_id)
            .and_then(|t| t.default_attributes.get(&192).copied())
            .unwrap_or(7.0);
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
            let mut bonuses: Vec<f64> = proj_list
                .iter()
                .map(|p| extract(p) * assist_mult)
                .filter(|&v| v.abs() > 1e-6)
                .collect();
            bonuses.sort_by(|a, b| b.abs().partial_cmp(&a.abs()).unwrap_or(std::cmp::Ordering::Equal));
            for (i, bonus) in bonuses.into_iter().enumerate() {
                if let Some(v) = attrs.get_mut(&aid) {
                    *v *= 1.0 + (bonus * eve_dogma::stacking_penalty_factor(i)) / 100.0;
                }
            }
        }
        let mut sensor_bonuses: Vec<f64> = proj_list
            .iter()
            .map(|p| p.sensor_strength_bonus_pct * assist_mult)
            .filter(|&v| v.abs() > 1e-6)
            .collect();
        sensor_bonuses
            .sort_by(|a, b| b.abs().partial_cmp(&a.abs()).unwrap_or(std::cmp::Ordering::Equal));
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

// ---------------------------------------------------------------------------
// Ship Dbuff & System-Wide Effect Helpers (`#1681` Track 3f)
// ---------------------------------------------------------------------------

/// Canonical V24 `dbuffCollectionID` representing Upwell structure tether invulnerability (`CMB-74`).
pub(crate) const DBUFF_TETHER_INVULNERABILITY_ID: i64 = 60;
/// Sliding TTL (`1 hour`) reported for persistent system-wide / tether dbuff entries (`CMB-74`).
pub(crate) const SYSTEM_EFFECT_DBUFF_TTL_SECS: u64 = 3_600;

/// Computes aggregated active `dbuff` values for `ship_id` at `now_unix`, pruning expired entries.
pub(crate) fn get_aggregated_ship_dbuffs(
    ctx: &ServerContext,
    ship_id: i64,
    now_unix: u64,
) -> HashMap<u32, (f64, u64)> {
    let mut by_id: HashMap<u32, (Vec<f64>, u64)> = HashMap::new();
    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        if let Some(entries) = dbuffs.get_mut(&ship_id) {
            entries.retain(|e| e.expires_at_unix > now_unix);
            for e in entries.iter() {
                let slot = by_id.entry(e.dbuff_id).or_insert_with(|| (Vec::new(), 0));
                slot.0.push(e.value);
                slot.1 = slot.1.max(e.expires_at_unix);
            }
        }
    });
    // Include system-wide weather/storm (`group_id == 1975` / `920`) `warfareBuff*` dbuffs in the ship's solar system
    let sys_id_opt: Option<u32> = ctx.db.with_snapshot(|snap| {
        let ship = snap.items.get(&ship_id)?;
        u32::try_from(ship.location_id)
            .ok()
            .filter(|s| ctx.sde.solar_systems.contains_key(s))
            .or_else(|| snap.characters.get(&ship.owner_id).map(|c| c.solar_system_id))
    });
    if let Some(sys_id) = sys_id_opt {
        for (dbuff_id, val) in get_incursion_system_wide_dbuffs(ctx, sys_id) {
            if val.abs() > 1e-9 {
                let exp = now_unix + SYSTEM_EFFECT_DBUFF_TTL_SECS;
                let slot = by_id.entry(dbuff_id).or_insert_with(|| (Vec::new(), exp));
                slot.0.push(val);
                slot.1 = slot.1.max(exp);
            }
        }
    }
    let space_sys_and_tids: Option<(u32, Vec<u32>)> = ctx.db.with_snapshot(|snap| {
        let ship = snap.items.get(&ship_id)?;
        let sys_id = u32::try_from(ship.location_id)
            .ok()
            .filter(|s| ctx.sde.solar_systems.contains_key(s))?;
        let tids: Vec<u32> = snap
            .items
            .items_in_location(i64::from(sys_id))
            .filter(|i| {
                ctx.sde.types.get(&i.type_id).is_some_and(|t| {
                    matches!(t.group_id, GROUP_EFFECT_BEACON | GROUP_METALIMINAL_STORM)
                })
            })
            .map(|i| i.type_id)
            .collect();
        Some((sys_id, tids))
    });
    let sys_tids: Vec<u32> = match space_sys_and_tids {
        Some((sys_id, mut tids)) => {
            let (eff_opt, eff_list) = ctx.systems.get_system_wide_effects(sys_id);
            if let Some(eff_tid) = eff_opt {
                if !tids.contains(&eff_tid) {
                    tids.push(eff_tid);
                }
            }
            for eff_tid in eff_list {
                if !tids.contains(&eff_tid) {
                    tids.push(eff_tid);
                }
            }
            tids
        }
        None => Vec::new(),
    };
    for tid in sys_tids {
        if let Some(t) = ctx.sde.types.get(&tid) {
            for (id_attr, val_attr) in [(2468u16, 2469u16), (2470, 2471), (2472, 2473), (2536, 2537)] {
                let dbuff_id = t.default_attributes.get(&id_attr).copied().unwrap_or(0.0) as u32;
                let val = t.default_attributes.get(&val_attr).copied().unwrap_or(0.0);
                if dbuff_id > 0 && val.abs() > 1e-9 {
                    let exp = now_unix + SYSTEM_EFFECT_DBUFF_TTL_SECS;
                    let slot = by_id.entry(dbuff_id).or_insert_with(|| (Vec::new(), exp));
                    slot.0.push(val);
                    slot.1 = slot.1.max(exp);
                }
            }
        }
    }
    let mut out = HashMap::with_capacity(by_id.len());
    for (dbuff_id, (vals, max_exp)) in by_id {
        let mode = ctx
            .sde
            .dbuff_collections
            .get(&dbuff_id)
            .map(|c| c.aggregate_mode.as_str())
            .unwrap_or("Maximum");
        let agg = eve_dogma::aggregate_dbuff_values(mode, &vals);
        out.insert(dbuff_id, (agg, max_exp));
    }
    out
}

/// Removes all `ship_dbuffs` entries originating from `source_module_id` (plus expired entries)
/// in `ctx`, returning the sorted affected ship IDs.
pub(crate) fn clear_ship_dbuffs_by_source_module(
    ctx: &ServerContext,
    source_module_id: i64,
) -> Vec<i64> {
    ctx.scanners_superweapons
        .retain_ship_dbuffs(ctx.now_unix_secs(), |e| e.source_module_id != source_module_id)
}

/// Collects the effective `(dbuffCollectionID, value, expiryFiletime)` list for `DestinyEvent::OnDbuffUpdated`,
/// preserving ship tether invulnerability (`60`) if currently tethered in `sys_opt`.
pub(crate) fn collect_ship_destiny_dbuffs(
    ctx: &ServerContext,
    sys_opt: Option<&SystemHandle>,
    ship_id: i64,
    now_unix: u64,
) -> Vec<(i64, f64, i64)> {
    let agg = get_aggregated_ship_dbuffs(ctx, ship_id, now_unix);
    let mut dbuffs: Vec<(i64, f64, i64)> = agg
        .into_iter()
        .map(|(id, (val, exp_unix))| {
            (
                i64::from(id),
                val,
                WallFileTime::from_unix_secs_saturating(exp_unix).as_ticks(),
            )
        })
        .collect();
    if let Some(sys) = sys_opt {
        let tethered = sys.view().is_ball_tethered(ship_id);
        if tethered
            && !dbuffs
                .iter()
                .any(|&(id, _, _)| id == DBUFF_TETHER_INVULNERABILITY_ID)
        {
            dbuffs.push((
                DBUFF_TETHER_INVULNERABILITY_ID,
                1.0,
                WallFileTime::from_unix_secs_saturating(now_unix + SYSTEM_EFFECT_DBUFF_TTL_SECS)
                    .as_ticks(),
            ));
        }
    }
    dbuffs.sort_unstable_by_key(|&(id, _, _)| id);
    dbuffs
}

fn resolve_ship_system_handle_sync(ctx: &ServerContext, ship_id: i64) -> Option<SystemHandle> {
    ctx.systems
        .find_ball_system_sync(ship_id)
        .or_else(|| {
            ctx.db.with_snapshot(|snap| {
                snap.items
                    .get(&ship_id)
                    .and_then(|i| u32::try_from(i.location_id).ok())
                    .filter(|s| {
                        ctx.sde.solar_systems.contains_key(s)
                            || is_abyssal_system(&ctx.sde, *s)
                    })
            })
        })
        .and_then(|sys_id| ctx.systems.get_handle(sys_id))
}

/// Pushes refreshed fittings and non-blocking `DestinyEvent::OnDbuffUpdated` state to affected ships.
pub(crate) fn sync_ship_dbuffs_and_destiny_sync(
    ctx: &ServerContext,
    ship_ids: &[i64],
    now_unix: u64,
) {
    for &ship_id in ship_ids {
        ctx.invalidate_and_push_fit(ship_id);
        if let Some(sys) = resolve_ship_system_handle_sync(ctx, ship_id) {
            let dbuffs = collect_ship_destiny_dbuffs(ctx, Some(&sys), ship_id, now_unix);
            let _ = sys.enqueue_destiny_event(
                ship_id,
                DestinyEvent::OnDbuffUpdated {
                    ball_id: ship_id,
                    dbuffs,
                },
            );
        }
    }
}

pub fn apply_active_dbuffs_and_system_effects_to_ship_attrs(
    ctx: &ServerContext,
    ship_id: i64,
    attrs: &mut HashMap<u16, f64>,
) {
    apply_active_dbuffs_and_system_effects_to_ship_attrs_excluding(ctx, ship_id, &[], attrs);
}

/// Applies active `dbuff` modifiers (skipping `excluded_dbuff_ids` already evaluated in `ShipFittingEngine::gang_bursts`)
/// and system-wide wormhole/storm modifiers to a ship's attribute map.
pub(crate) fn apply_active_dbuffs_and_system_effects_to_ship_attrs_excluding(
    ctx: &ServerContext,
    ship_id: i64,
    excluded_dbuff_ids: &[u32],
    attrs: &mut HashMap<u16, f64>,
) {
    let now_unix = ctx.now_unix_secs();
    let agg_dbuffs = get_aggregated_ship_dbuffs(ctx, ship_id, now_unix);
    for (dbuff_id, (val, _)) in agg_dbuffs {
        if excluded_dbuff_ids.contains(&dbuff_id) {
            continue;
        }
        if let Some(coll) = ctx.sde.dbuff_collections.get(&dbuff_id) {
            let mut target_aids = coll.item_modifiers.clone();
            for &aid in &coll.location_modifiers {
                if !target_aids.contains(&aid) {
                    target_aids.push(aid);
                }
            }
            for &aid in &target_aids {
                let base = attrs.get(&aid).copied().unwrap_or(1.0);
                let modified = match coll.operation.as_str() {
                    "PostMul" => base * val,
                    "ModAdd" => base + val,
                    "PostAssignment" => val,
                    _ => base * (1.0 + val / 100.0), // PostPercent
                };
                attrs.insert(aid, modified);
            }
        }
    }

    let sys_id_opt = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&ship_id)
            .and_then(|i| {
                u32::try_from(i.location_id)
                    .ok()
                    .filter(|s| {
                        ctx.sde.solar_systems.contains_key(s)
                            || is_abyssal_system(&ctx.sde, *s)
                    })
            })
            .or_else(|| {
                let owner_id = snap.items.get(&ship_id).map(|i| i.owner_id)?;
                snap.characters.get(&owner_id).map(|c| c.solar_system_id)
            })
            .or_else(|| {
                snap.characters
                    .character_by_active_ship(ship_id)
                    .map(|c| c.solar_system_id)
            })
    });
    if let Some(sys_id) = sys_id_opt {
        let in_abyssal_sys = is_abyssal_system(&ctx.sde, sys_id);
        let pocket_weather = ctx.db.with_snapshot(|snap| {
            let st = &snap.abyssal_state;
            st.pockets
                .values()
                .find(|p| {
                    !p.completed
                        && !p.collapsed_destroyed
                        && (p.ship_id == ship_id || p.fleet_ship_ids.contains(&ship_id))
                })
                .or_else(|| {
                    in_abyssal_sys.then(|| {
                        st.pockets.values().find(|p| {
                            !p.completed
                                && !p.collapsed_destroyed
                                && p.abyssal_solar_system_id == sys_id
                        })
                    })?
                })
                .map(|p| (p.weather, p.weather_penalty_pct, p.weather_bonus_pct))
        });
        if let Some((w, pen, bon)) = pocket_weather {
            apply_abyssal_weather_to_ship_attrs(w, pen, bon, attrs);
        }
        if let Some(inc_eff) = compute_incursion_system_effects(ctx, sys_id) {
            if let Some(v) = attrs.get_mut(&263) {
                *v *= (1.0 - inc_eff.shield_penalty).max(0.01);
            }
            if let Some(v) = attrs.get_mut(&265) {
                *v *= (1.0 - inc_eff.armor_penalty).max(0.01);
            }
            if let Some(v) = attrs.get_mut(&482) {
                *v *= (1.0 - inc_eff.capacitor_penalty).max(0.01);
            }
            let cur_dmg = attrs.get(&64).copied().unwrap_or(1.0);
            attrs.insert(64, cur_dmg * (1.0 - inc_eff.damage_penalty).max(0.01));
        }
        let mut snap_eff_items: Vec<(i64, TypeId)> = ctx.db.with_snapshot(|snap| {
            snap.items
                .items_in_location(sys_id as i64)
                .filter(|i| {
                    matches!(i.type_id, 47378..=47392)
                        || ctx
                            .sde
                            .types
                            .get(&i.type_id)
                            .is_some_and(|t| t.group_id == GROUP_EFFECT_BEACON)
                })
                .map(|i| (i.item_id, i.type_id))
                .collect()
        });
        snap_eff_items.sort_unstable_by_key(|&(iid, _)| iid);
        let eff_tids: Vec<TypeId> = if !snap_eff_items.is_empty() {
            snap_eff_items.into_iter().map(|(_, tid)| tid).collect()
        } else {
            let (eff_opt, eff_list) = ctx.systems.get_system_wide_effects(sys_id);
            let filtered_list: Vec<TypeId> = eff_list
                .into_iter()
                .filter(|&t| !(47378..=47392).contains(&t))
                .collect();
            if !filtered_list.is_empty() {
                filtered_list
            } else if let Some(eff_tid) = eff_opt.filter(|&t| !(47378..=47392).contains(&t)) {
                vec![eff_tid]
            } else {
                eve_dogma::resolve_system_wormhole_phenomenon(&ctx.sde, sys_id, None)
                    .map(|(_, _, _, eff_tid)| vec![eff_tid])
                    .unwrap_or_default()
            }
        };
        if !eff_tids.is_empty() {
            let (target_cat_id, is_npc_or_sleeper, ship_type_id_opt) =
                ctx.db.with_snapshot(|snap| {
                    snap.items
                        .get(&ship_id)
                        .map(|item| {
                            let cat = ctx
                                .sde
                                .types
                                .get(&item.type_id)
                                .map(|t| t.category_id)
                                .unwrap_or(cat_ids::SHIP);
                            (
                                cat,
                                cat == cat_ids::ENTITY
                                    || (item.owner_id > 0 && item.owner_id < 10_000),
                                Some(item.type_id),
                            )
                        })
                        .unwrap_or((cat_ids::SHIP, false, None))
                });
            if target_cat_id == cat_ids::SHIP && !is_npc_or_sleeper {
                if let Some(ship_type) = ship_type_id_opt.and_then(|tid| ctx.sde.types.get(&tid)) {
                    for (&aid, &val) in &ship_type.default_attributes {
                        attrs.entry(aid).or_insert(val);
                    }
                }
            }
            for eff_tid in eff_tids {
                eve_dogma::apply_wormhole_phenomenon_to_attributes(
                    &ctx.sde,
                    eff_tid,
                    target_cat_id,
                    is_npc_or_sleeper,
                    attrs,
                );
            }
        }
    }
    apply_tactical_module_ship_attributes(ctx, ship_id, attrs);
}

// ---------------------------------------------------------------------------
// Upwell Extended-State Control View & Structure Control Release (`#1681` Track 3f)
// ---------------------------------------------------------------------------

const STRUCT_EXT_STATE_KEY: i64 = -7_700_001;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StructureControlExtView {
    active_pilot_by_structure: HashMap<i64, i64>,
    previous_ship_by_structure: HashMap<i64, i64>,
}

fn load_structure_control_ext_view(snap: &WorldStateSnapshot) -> StructureControlExtView {
    snap.item_custom_names
        .get(&STRUCT_EXT_STATE_KEY)
        .and_then(|raw| serde_json::from_str::<StructureControlExtView>(raw).ok())
        .unwrap_or_default()
}

/// Returns the structure ID currently controlled by `char_id` in `snap`, if any.
pub(crate) fn controlled_structure_for_pilot_in_snap(
    snap: &WorldStateSnapshot,
    char_id: i64,
) -> Option<i64> {
    load_structure_control_ext_view(snap)
        .active_pilot_by_structure
        .iter()
        .find_map(|(&sid, &pid)| (pid == char_id).then_some(sid))
}

fn controlled_structures_for_pilot_in_snap(snap: &WorldStateSnapshot, char_id: i64) -> Vec<i64> {
    load_structure_control_ext_view(snap)
        .active_pilot_by_structure
        .iter()
        .filter_map(|(&sid, &pid)| (pid == char_id).then_some(sid))
        .collect()
}

fn previous_ship_for_structure_in_snap(snap: &WorldStateSnapshot, structure_id: i64) -> i64 {
    load_structure_control_ext_view(snap)
        .previous_ship_by_structure
        .get(&structure_id)
        .copied()
        .unwrap_or(0)
}

fn remove_structure_control_from_ext_state(snap: &mut WorldStateSnapshot, structure_id: i64) {
    let Some(raw) = snap.item_custom_names.get(&STRUCT_EXT_STATE_KEY).cloned() else {
        return;
    };
    let Ok(mut root) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(obj) = root.as_object_mut() else {
        return;
    };
    let sid_key = structure_id.to_string();
    let mut changed = false;
    for field in ["active_pilot_by_structure", "previous_ship_by_structure"] {
        if let Some(map) = obj.get_mut(field).and_then(|v| v.as_object_mut()) {
            if map.remove(&sid_key).is_some() {
                changed = true;
            }
        }
    }
    if changed {
        if let Ok(json) = serde_json::to_string(&root) {
            snap.item_custom_names.insert(STRUCT_EXT_STATE_KEY, json);
        }
    }
}

pub(crate) fn clear_forced_ship_sync(ctx: &ServerContext, char_id: i64) {
    let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
    s.forced_session_ship_sync.remove(&char_id);
}

pub(crate) fn emit_ship_session_change(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    old_ship: Option<i64>,
    new_ship: Option<i64>,
) {
    let old_py = old_ship
        .filter(|&s| s > 0)
        .map(PyRep::Integer)
        .unwrap_or(PyRep::None);
    let new_ship_norm = new_ship.filter(|&s| s > 0);
    let new_py = new_ship_norm.map(PyRep::Integer).unwrap_or(PyRep::None);
    if session.ship_id != new_ship_norm {
        session.ship_id = new_ship_norm;
    }
    let sess_rep = build_session_state_keyval(session, char_id);
    let change_rep = PyRep::Dict(vec![(
        PyRep::String("shipid".into()),
        PyRep::Tuple(vec![old_py, new_py]),
    )]);
    let notif = OnSessionChanged {
        is_remote: false,
        session: sess_rep,
        change: change_rep,
    };
    push_typed_session_notification(session, notif.clone());
    ctx.emit_typed(NotificationTarget::Character(char_id), notif);
}

pub(crate) fn precheck_saved_in_space_ball(
    ctx: &ServerContext,
    explicit_structure_id: Option<i64>,
    char_id: i64,
) -> Option<bool> {
    let query = ctx.db.with_snapshot(|snap| {
        let ext = load_structure_control_ext_view(snap);
        let sid = explicit_structure_id.or_else(|| {
            ext.active_pilot_by_structure
                .iter()
                .find_map(|(&s, &p)| (p == char_id).then_some(s))
        })?;
        if snap
            .characters
            .get(&char_id)
            .is_none_or(|c| c.structure_id == Some(sid) || c.station_id.is_some())
        {
            return None;
        }
        let sys_id = snap
            .structures
            .get(&sid)
            .map(|s| s.solar_system_id)
            .unwrap_or(0);
        let saved_prev = ext.previous_ship_by_structure.get(&sid).copied().unwrap_or(0);
        (sys_id > 0 && saved_prev > 0).then_some((sys_id, saved_prev))
    });
    query.and_then(|(sys_id, saved_prev)| {
        ctx.systems
            .get_handle(sys_id)
            .map(|h| h.get_ball_position_sync(saved_prev).is_some())
    })
}

#[allow(clippy::too_many_arguments)]
fn is_valid_pilot_fallback_ship(
    ctx: Option<&ServerContext>,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    sys_id: u32,
    char_id: i64,
    is_docked: bool,
    in_space_ball_alive: Option<bool>,
    item: &InventoryItemRecord,
) -> bool {
    item.owner_id == char_id
        && item.singleton
        && item.item_id != structure_id
        && !snap.structures.contains_key(&item.item_id)
        && !snap.is_item_locked_in_contract_or_job(item.item_id)
        && !matches!(item.flag, InventoryFlag::Locked | InventoryFlag::Deliveries)
        && ctx.map_or(true, |c| {
            c.sde
                .types
                .get(&item.type_id)
                .is_some_and(|t| t.category_id == cat_ids::SHIP)
        })
        && if is_docked {
            item.location_id == structure_id && item.flag == InventoryFlag::Hangar
        } else {
            sys_id > 0 && item.location_id == i64::from(sys_id) && in_space_ball_alive.unwrap_or(true)
        }
}

pub(crate) fn find_valid_pilot_fallback_ship_by_prev(
    ctx: Option<&ServerContext>,
    snap: &WorldStateSnapshot,
    saved_prev: i64,
    structure_id: i64,
    char_id: i64,
    in_space_ball_alive: Option<bool>,
) -> Option<i64> {
    let sys_id = snap
        .structures
        .get(&structure_id)
        .map(|s| s.solar_system_id)
        .unwrap_or(0);
    let is_docked = snap
        .characters
        .get(&char_id)
        .is_none_or(|c| c.structure_id == Some(structure_id) || c.station_id.is_some());
    if saved_prev > 0
        && snap.items.get(&saved_prev).is_some_and(|it| {
            is_valid_pilot_fallback_ship(
                ctx,
                snap,
                structure_id,
                sys_id,
                char_id,
                is_docked,
                in_space_ball_alive,
                it,
            )
        })
    {
        return Some(saved_prev);
    }
    if !is_docked {
        return None;
    }
    snap.items
        .items_in_location(structure_id)
        .filter(|it| {
            is_valid_pilot_fallback_ship(
                ctx,
                snap,
                structure_id,
                sys_id,
                char_id,
                true,
                None,
                it,
            )
        })
        .min_by_key(|it| (it.type_id == type_ids::CAPSULE, it.item_id))
        .map(|it| it.item_id)
}

fn provision_pilot_capsule_in_snap(
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
) -> i64 {
    let (sys_id, st_pos) = snap
        .structures
        .get(&structure_id)
        .map(|s| (s.solar_system_id, DVec3::from_array(s.position)))
        .unwrap_or((0, DVec3::ZERO));
    let is_docked = snap
        .characters
        .get(&char_id)
        .is_none_or(|c| c.structure_id == Some(structure_id) || c.station_id.is_some());
    if is_docked {
        if let Some(cid) = snap
            .items
            .items_in_location(structure_id)
            .filter(|i| {
                i.owner_id == char_id
                    && i.type_id == type_ids::CAPSULE
                    && i.singleton
                    && i.flag == InventoryFlag::Hangar
                    && !snap.is_item_locked_in_contract_or_job(i.item_id)
            })
            .min_by_key(|i| i.item_id)
            .map(|i| i.item_id)
        {
            return cid;
        }
    }
    snap.next_entity_id += 1;
    let cid = snap.next_entity_id;
    let (location_id, flag) = if is_docked {
        (structure_id, InventoryFlag::Hangar)
    } else {
        let pod_pos = st_pos + DVec3::new(150.0, 0.0, 0.0);
        snap.item_positions.insert(cid, pod_pos.to_array());
        (i64::from(sys_id), InventoryFlag::None)
    };
    snap.insert_item_record(InventoryItemRecord {
        item_id: cid,
        type_id: type_ids::CAPSULE,
        owner_id: char_id,
        location_id,
        flag,
        quantity: 1,
        singleton: true,
        version: 1,
        ..Default::default()
    });
    cid
}

pub(crate) fn ensure_in_space_capsule_ball_spawned(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
) {
    if sys_id == 0 || ship_id <= 0 {
        return;
    }
    let pod_info = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id)?;
        let it = snap.items.get(&ship_id)?;
        if ch.station_id.is_some()
            || ch.structure_id.is_some()
            || it.type_id != type_ids::CAPSULE
            || it.location_id != i64::from(sys_id)
        {
            return None;
        }
        let pos = snap
            .item_positions
            .get(&ship_id)
            .copied()
            .map(DVec3::from_array)
            .unwrap_or(DVec3::ZERO);
        let all_id = ch
            .alliance_id
            .or_else(|| snap.corporations.get(&ch.corporation_id).and_then(|co| co.alliance_id))
            .unwrap_or(-1);
        Some((pos, ch.corporation_id, all_id, ch.security_status))
    });
    let Some((pos, corp_id, alliance_id, sec_status)) = pod_info else {
        return;
    };
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let combat_state = ctx.build_ship_combat_state(char_id, ship_id, type_ids::CAPSULE);
    if sys_handle.get_ball_position_sync(ship_id).is_none() {
        let cap_sde = ctx.sde.types.get(&type_ids::CAPSULE);
        sys_handle.try_spawn_ball_with_meta(
            Ball {
                id: ship_id,
                type_id: type_ids::CAPSULE,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: cap_sde
                    .and_then(|t| t.default_attributes.get(&37).copied())
                    .unwrap_or(335.0),
                inertia: cap_sde
                    .and_then(|t| t.default_attributes.get(&70).copied())
                    .unwrap_or(0.25),
                mass: cap_sde.map(|t| t.mass.max(1_000.0)).unwrap_or(16_000.0),
                radius: cap_sde.map(|t| t.radius.max(15.0)).unwrap_or(15.0),
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            combat_state,
            SlimItemMeta {
                group_id: cap_sde.map(|t| t.group_id).unwrap_or(GROUP_CAPSULE),
                category_id: cat_ids::SHIP,
                owner_id: char_id,
                char_id: Some(char_id),
                corp_id,
                alliance_id,
                security_status: sec_status,
                is_cloaked: false,
                name: cap_sde.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                ..Default::default()
            },
        );
    }
}

pub(crate) fn sync_released_ship_on_session(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    structure_id: i64,
    restored_ship: i64,
) {
    let old_ship = session.ship_id;
    clear_forced_ship_sync(ctx, char_id);
    let relinquished = if restored_ship > 0 {
        let _ = ctx.execute_session_transition_sync(
            Some(session),
            SessionTransitionSpec::for_kind(
                char_id,
                TransitionKind::BoardShip {
                    ship_id: restored_ship,
                },
                "structure_control_release",
            )
            .with_apply_db(false)
            .with_emit_on_session_changed(false),
        );
        emit_ship_session_change(ctx, session, char_id, old_ship, Some(restored_ship));
        true
    } else if session.ship_id == Some(structure_id) {
        session.ship_id = None;
        emit_ship_session_change(ctx, session, char_id, old_ship, None);
        true
    } else {
        false
    };
    if relinquished {
        let relinquish_notif = OnRelinquishStructureControl {
            char_id: None,
            item_id: None,
        };
        push_typed_session_notification(session, relinquish_notif.clone());
        ctx.emit_typed(NotificationTarget::Character(char_id), relinquish_notif);
    }
}

pub(crate) fn disengage_structure_control_in_snap_inner(
    ctx: Option<&ServerContext>,
    snap: &mut WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    in_space_ball_alive: Option<bool>,
    on_no_ctx_restore: impl FnOnce(&mut WorldStateSnapshot, i64, i64),
) -> (u32, i64) {
    let sys_id = snap
        .structures
        .get(&structure_id)
        .map(|s| s.solar_system_id)
        .unwrap_or(0);
    let saved_prev = previous_ship_for_structure_in_snap(snap, structure_id);
    let existing_active = snap
        .characters
        .get(&char_id)
        .map(|c| c.active_ship_id)
        .filter(|&sid| {
            sid > 0
                && sid != structure_id
                && !snap.structures.contains_key(&sid)
                && snap.items.get(&sid).is_some_and(|i| {
                    i.owner_id == char_id
                        && i.singleton
                        && !snap.is_item_locked_in_contract_or_job(sid)
                        && !matches!(i.flag, InventoryFlag::Locked | InventoryFlag::Deliveries)
                })
        });
    let fallback_ship = existing_active
        .or_else(|| {
            find_valid_pilot_fallback_ship_by_prev(
                ctx,
                snap,
                saved_prev,
                structure_id,
                char_id,
                in_space_ball_alive,
            )
        })
        .unwrap_or_else(|| provision_pilot_capsule_in_snap(snap, structure_id, char_id));
    remove_structure_control_from_ext_state(snap, structure_id);
    let restored = if existing_active.is_none() {
        if let Some(ctx_ref) = ctx {
            let _ = apply_character_transition_in_snap(
                snap,
                &ctx_ref.sde,
                char_id,
                TransitionLocation::KeepCurrent,
                Some(fallback_ship),
                false,
                false,
            );
        } else {
            on_no_ctx_restore(snap, char_id, fallback_ship);
        }
        snap.characters
            .get(&char_id)
            .map(|c| c.active_ship_id)
            .unwrap_or(fallback_ship)
    } else {
        snap.characters
            .get(&char_id)
            .map(|c| c.active_ship_id)
            .unwrap_or(fallback_ship)
    };
    (sys_id, restored)
}

/// Releases all structure control held by `char_id` (used on logout, disconnect, character switch,
/// or character login reconciliation) and restores `ch.active_ship_id` to the pilot's previous ship.
pub fn release_all_structure_control_for_character(
    ctx: &ServerContext,
    mut session: Option<&mut SessionState>,
    char_id: i64,
) -> Vec<(i64, u32, i64)> {
    let controlled_ids = ctx
        .db
        .with_snapshot(|snap| controlled_structures_for_pilot_in_snap(snap, char_id));
    let ball_checks: HashMap<i64, Option<bool>> = controlled_ids
        .into_iter()
        .map(|sid| (sid, precheck_saved_in_space_ball(ctx, Some(sid), char_id)))
        .collect();
    let released: Vec<(i64, u32, i64)> = ctx.db.with_mut_snapshot(|snap| {
        let controlled = controlled_structures_for_pilot_in_snap(snap, char_id);
        controlled
            .into_iter()
            .map(|sid| {
                let (sys_id, restored) = disengage_structure_control_in_snap_inner(
                    Some(ctx),
                    snap,
                    sid,
                    char_id,
                    ball_checks.get(&sid).copied().flatten(),
                    |_, _, _| {},
                );
                (sid, sys_id, restored)
            })
            .collect()
    });
    for &(structure_id, sys_id, restored_ship) in &released {
        ensure_in_space_capsule_ball_spawned(ctx, sys_id, char_id, restored_ship);
        if let Some(sess) = session.as_deref_mut() {
            sync_released_ship_on_session(ctx, sess, char_id, structure_id, restored_ship);
        }
    }
    released
}

// ---------------------------------------------------------------------------
// Persisted Ship HP Restoration, Docking ACL, Navigation Locks & Warp Settle
// ---------------------------------------------------------------------------

/// Restores persisted shield/armor/hull HP from `snap.sp6_lifecycle.ship_combat_hp` (falling back
/// to item `DAMAGE`/`ARMOR_DAMAGE` attributes if needed) onto `cs`.
pub fn apply_persisted_hp_to_combat_state(
    ctx: &ServerContext,
    ship_id: i64,
    cs: &mut CombatState,
) {
    ctx.db.with_snapshot(|snap| {
        if let Some(hp) = snap.sp6_lifecycle.ship_combat_hp.get(&ship_id) {
            cs.shield_hp = hp.shield_hp.clamp(0.0, cs.max_shield_hp);
            cs.armor_hp = hp.armor_hp.clamp(0.0, cs.max_armor_hp);
            if hp.hull_hp > 0.0 {
                cs.structure_hp = hp.hull_hp.clamp(0.0, cs.max_structure_hp);
            }
        } else if let Some(it) = snap.items.get(&ship_id) {
            if let Some(&ad) = it.dynamic_attributes.get(&eve_sde::attr_ids::ARMOR_DAMAGE) {
                if ad > 0.0 {
                    cs.armor_hp = (cs.max_armor_hp - ad).clamp(0.0, cs.max_armor_hp);
                }
            }
            if let Some(&hd) = it.dynamic_attributes.get(&eve_sde::attr_ids::DAMAGE) {
                if hd > 0.0 {
                    cs.structure_hp = (cs.max_structure_hp - hd).clamp(0.0, cs.max_structure_hp);
                }
            }
        }
        if ship_id > 0 {
            if let Some(meta) = snap.sp6_lifecycle.ship_combat_hp.get(&(-ship_id)) {
                if meta.shield_hp >= 1.0 {
                    let cap = (meta.shield_hp - 1.0).max(0.0);
                    cs.capacitor = cap.clamp(0.0, cs.max_capacitor);
                }
            }
        }
    });
}

// ---- Structure Access Group / Profile ACL Evaluation ----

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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AccessGroupRecord {
    pub group_id: i64,
    pub creator_id: i64,
    pub owner_corp_id: i64,
    pub name: String,
    pub description: String,
    pub members: HashMap<i64, i64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureAccessProfile {
    pub profile_id: i64,
    pub owner_corp_id: i64,
    pub name: String,
    pub description: String,
    pub access_group_ids: HashSet<i64>,
    pub blocked_characters: HashSet<i64>,
    pub allowed_characters: HashSet<i64>,
    pub blocked_corporations: HashSet<i64>,
    pub allowed_corporations: HashSet<i64>,
    pub blocked_alliances: HashSet<i64>,
    pub allowed_alliances: HashSet<i64>,
    pub corp_only: bool,
    pub service_settings: HashMap<i64, i64>,
    pub general_settings: HashMap<i64, bool>,
    #[serde(default)]
    pub defense_group_ids: HashSet<i64>,
    #[serde(default)]
    pub defense_allowed_characters: HashSet<i64>,
    #[serde(default)]
    pub defense_blocked_characters: HashSet<i64>,
    #[serde(default)]
    pub defense_settings: Option<StructureDefenseSettings>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub service_acl_rules: HashMap<i64, Vec<(i64, i64)>>,
    #[serde(default)]
    pub service_acl_groups: HashMap<i64, HashSet<i64>>,
    #[serde(default)]
    pub has_defense_config: bool,
    #[serde(default = "default_true")]
    pub auto_defense_enabled: bool,
    #[serde(default = "default_true")]
    pub auto_target_attackers: bool,
    #[serde(default = "default_true")]
    pub auto_target_war_targets: bool,
    #[serde(default)]
    pub defense_standing_threshold: f64,
    #[serde(default = "default_true")]
    pub target_blocked_acl: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct StructureDockingAclExtView {
    access_profiles: HashMap<i64, StructureAccessProfile>,
    profiles_by_id: HashMap<i64, StructureAccessProfile>,
    owner_groups: HashMap<i64, AccessGroupRecord>,
    pending_profile_applications: HashMap<i64, (i64, u64)>,
}

/// Resolves the active `StructureAccessProfile` for `structure_id` from extended-state maps,
/// honoring due delayed `ChangeProfiles` transitions at `now_unix_opt`.
pub fn effective_profile_for_structure_maps<'a>(
    access_profiles: &'a HashMap<i64, StructureAccessProfile>,
    profiles_by_id: &'a HashMap<i64, StructureAccessProfile>,
    pending_profile_applications: &HashMap<i64, (i64, u64)>,
    structure_id: i64,
    now_unix_opt: Option<u64>,
) -> Option<&'a StructureAccessProfile> {
    now_unix_opt
        .and_then(|now| {
            pending_profile_applications
                .get(&structure_id)
                .filter(|&&(_, apply_at)| now >= apply_at)
                .and_then(|&(pid, _)| profiles_by_id.get(&pid))
        })
        .or_else(|| access_profiles.get(&structure_id))
}

/// Shared Upwell structure docking ACL evaluation against pre-loaded profile/group maps.
pub fn evaluate_character_structure_access_with_maps(
    snap: &WorldStateSnapshot,
    access_profiles: &HashMap<i64, StructureAccessProfile>,
    profiles_by_id: &HashMap<i64, StructureAccessProfile>,
    owner_groups: &HashMap<i64, AccessGroupRecord>,
    pending_profile_applications: &HashMap<i64, (i64, u64)>,
    structure_id: i64,
    char_id: i64,
    now_unix_opt: Option<u64>,
) -> bool {
    if snap
        .structure_docking_acl_denied
        .get(&structure_id)
        .is_some_and(|s| s.contains(&char_id))
    {
        return false;
    }
    let (char_corp, char_ally) = snap
        .characters
        .get(&char_id)
        .map(|c| (c.corporation_id, c.alliance_id.unwrap_or(0)))
        .unwrap_or((0, 0));
    let owner_corp = snap
        .structures
        .get(&structure_id)
        .map(|s| s.owner_corp_id)
        .unwrap_or(0);
    let effective_prof = effective_profile_for_structure_maps(
        access_profiles,
        profiles_by_id,
        pending_profile_applications,
        structure_id,
        now_unix_opt,
    );
    if let Some(prof) = effective_prof {
        if prof.blocked_characters.contains(&char_id)
            || prof.blocked_corporations.contains(&char_corp)
            || (char_ally > 0 && prof.blocked_alliances.contains(&char_ally))
        {
            return false;
        }
        for &gid in &prof.access_group_ids {
            if let Some(grp) = owner_groups.get(&gid) {
                if grp.members.get(&char_id).copied().is_some_and(is_acl_role_excluded)
                    || grp
                        .members
                        .get(&char_corp)
                        .copied()
                        .is_some_and(is_acl_role_excluded)
                    || (char_ally > 0
                        && grp
                            .members
                            .get(&char_ally)
                            .copied()
                            .is_some_and(is_acl_role_excluded))
                {
                    return false;
                }
            }
        }
        if prof.corp_only && owner_corp != 0 && char_corp != owner_corp {
            return false;
        }
        let has_group_allows = prof.access_group_ids.iter().any(|gid| {
            owner_groups
                .get(gid)
                .is_some_and(|g| g.members.values().copied().any(is_acl_role_allowed))
        });
        let in_group = prof.access_group_ids.iter().any(|gid| {
            owner_groups.get(gid).is_some_and(|g| {
                g.members.get(&char_id).copied().is_some_and(is_acl_role_allowed)
                    || g.members.get(&char_corp).copied().is_some_and(is_acl_role_allowed)
                    || (char_ally > 0
                        && g.members.get(&char_ally).copied().is_some_and(is_acl_role_allowed))
            })
        });
        let has_allow = !prof.allowed_characters.is_empty()
            || !prof.allowed_corporations.is_empty()
            || !prof.allowed_alliances.is_empty()
            || has_group_allows;
        if has_allow
            && char_corp != owner_corp
            && !prof.allowed_characters.contains(&char_id)
            && !prof.allowed_corporations.contains(&char_corp)
            && (char_ally <= 0 || !prof.allowed_alliances.contains(&char_ally))
            && !in_group
        {
            return false;
        }
        return true;
    }
    let is_player_corp = is_player_corp_id_range(owner_corp)
        || snap
            .corporations
            .get(&owner_corp)
            .is_some_and(|c| c.ceo_id != 0 || !c.members.is_empty());
    !is_player_corp || owner_corp == char_corp
}

/// Evaluates structure docking ACL directly from `snap` at `now_unix_opt`.
pub fn evaluate_character_structure_access_in_snap_at(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix_opt: Option<u64>,
) -> bool {
    let ext = snap
        .item_custom_names
        .get(&STRUCT_EXT_STATE_KEY)
        .and_then(|raw| serde_json::from_str::<StructureDockingAclExtView>(raw).ok())
        .unwrap_or_default();
    evaluate_character_structure_access_with_maps(
        snap,
        &ext.access_profiles,
        &ext.profiles_by_id,
        &ext.owner_groups,
        &ext.pending_profile_applications,
        structure_id,
        char_id,
        now_unix_opt,
    )
}

// ---- Navigation Lock, Immobilizing Module & Crimewatch Action Predicates ----

/// Returns `true` when `ship_id` refers to an anchored Upwell structure rather than a ship.
pub fn is_structure_vessel(ctx: &ServerContext, ship_id: i64) -> bool {
    ctx.db.with_snapshot(|snap| snap.structures.contains_key(&ship_id))
}

/// Returns `true` while `ship_id` has an active 10-minute Skyhook Reagent Silo link (`SkyhookLinkActive`).
pub fn is_ship_skyhook_linked(ctx: &ServerContext, ship_id: i64, now_unix: u64) -> bool {
    ctx.db.with_snapshot(|snap| {
        snap.sov_runtime
            .skyhook_silo_links
            .values()
            .any(|&(_, sid, completes_at, _)| sid == ship_id && now_unix < completes_at)
    })
}

/// Returns `true` while `ship_id` has an active 4-minute CRAB beacon link (disallowing warp, cloak, and tether).
pub fn is_ship_crab_linked(ctx: &ServerContext, ship_id: i64, now_unix: u64) -> bool {
    let has_any = ctx.db.with_snapshot(|snap| !snap.crab_beacons.beacons.is_empty());
    if !has_any {
        return false;
    }
    let effective_now = now_unix.max(ctx.now_unix());
    ctx.db.with_snapshot(|snap| {
        let now = effective_now
            .max(snap.pve_special_sites.sim_clock_sec)
            .max(1_775_000_000);
        snap.crab_beacons.beacons.values().any(|b| {
            b.phase == CrabBeaconPhase::Linking
                && b.linked_ship_id == Some(ship_id)
                && now < b.link_completes_at_sec
        })
    })
}

/// Read-only check for an unexpired cynosural beacon or jump bridge tied to `ship_id`.
pub(crate) fn is_ship_cyno_active_no_sweep(
    ctx: &ServerContext,
    ship_id: i64,
    now_unix: u64,
) -> bool {
    if let Ok(state) = ctx.cyno_portal_state.state.read() {
        for b in state.beacons.values() {
            if b.ship_id == ship_id && b.expires_at_unix > now_unix {
                return true;
            }
        }
        for br in state.bridges.values() {
            if br.bridger_ship_id == ship_id && br.expires_at_unix > now_unix {
                return true;
            }
        }
    }
    false
}

/// Typed navigation lock reason evaluated by [`find_ship_navigation_lock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShipNavigationLockReason {
    ControllingStructure,
    LanceCasterLock { remaining_secs: u64 },
    LanceVictimDebuff { remaining_secs: u64 },
    EntosisLink { remaining_secs: u64 },
    CynoActive,
    SkyhookLinked,
    CrabLinked,
}

/// Checks all ship navigation locks (structure control, lance locks/debuffs, entosis, cyno,
/// skyhook silo link, and CRAB beacon link), optionally invoking `on_before_cyno` prior to the
/// cyno state check.
pub(crate) fn find_ship_navigation_lock(
    ctx: &ServerContext,
    ship_id: i64,
    on_before_cyno: Option<fn(&ServerContext)>,
) -> Option<ShipNavigationLockReason> {
    if is_structure_vessel(ctx, ship_id) {
        return Some(ShipNavigationLockReason::ControllingStructure);
    }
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
            return Some(ShipNavigationLockReason::LanceCasterLock {
                remaining_secs: until - now_unix,
            });
        }
    }
    if let Some(until) = victim_until {
        if now_unix < until {
            return Some(ShipNavigationLockReason::LanceVictimDebuff {
                remaining_secs: until - now_unix,
            });
        }
    }
    if let Some(expires_unix) = entosis_expires {
        if now_unix < expires_unix {
            return Some(ShipNavigationLockReason::EntosisLink {
                remaining_secs: expires_unix - now_unix,
            });
        }
    }
    if let Some(hook) = on_before_cyno {
        hook(ctx);
    }
    if is_ship_cyno_active_no_sweep(ctx, ship_id, now_unix) {
        return Some(ShipNavigationLockReason::CynoActive);
    }
    if is_ship_skyhook_linked(ctx, ship_id, now_unix) {
        return Some(ShipNavigationLockReason::SkyhookLinked);
    }
    if is_ship_crab_linked(ctx, ship_id, now_unix) {
        return Some(ShipNavigationLockReason::CrabLinked);
    }
    None
}

#[derive(Clone, Copy)]
pub(crate) struct NavDogmaAttrIds {
    pub disallow_docking: Option<u16>,
    pub disallow_tethering: Option<u16>,
    pub siege_warp_status: Option<u16>,
    pub disallow_drive_jump: Option<u16>,
    pub cloaking_targeting_delay: Option<u16>,
    pub covert_ops_stealth_bomber_delay: Option<u16>,
    pub max_velocity_modifier: Option<u16>,
}

pub(crate) fn nav_attr_ids(sde: &SdeRegistry) -> NavDogmaAttrIds {
    NavDogmaAttrIds {
        disallow_docking: find_attr_id_by_name(sde, "disallowDocking"),
        disallow_tethering: find_attr_id_by_name(sde, "disallowTethering"),
        siege_warp_status: find_attr_id_by_name(sde, "siegeModeWarpStatus"),
        disallow_drive_jump: find_attr_id_by_name(sde, "disallowDriveJumping"),
        cloaking_targeting_delay: find_attr_id_by_name(sde, "cloakingTargetingDelay")
            .or_else(|| find_attr_id_by_name(sde, "decloakTargetingDelay")),
        covert_ops_stealth_bomber_delay: find_attr_id_by_name(
            sde,
            "covertOpsStealthBomberTargettingDelay",
        ),
        max_velocity_modifier: find_attr_id_by_name(sde, "maxVelocityModifier")
            .or_else(|| find_attr_id_by_name(sde, "maxVelocityCloaked")),
    }
}

/// Returns the `type_id` of any active immobilizing module (Bastion, Siege, Industrial Core, Triage)
/// fitted on `ship_id` that restricts `action`.
pub(crate) fn find_immobilizing_module_for_action(
    ctx: &ServerContext,
    ship_id: i64,
    action: &str,
) -> Option<i64> {
    let ids = nav_attr_ids(&ctx.sde);
    ctx.db.with_snapshot(|snap| {
        snap.items.items_in_location(ship_id).find_map(|it| {
            let is_fitted_slot = matches!(
                classify_slot_flag(it.flag as u16),
                SlotKind::Low | SlotKind::Med | SlotKind::High | SlotKind::Subsystem
            );
            let is_match = is_fitted_slot
                && snap.is_module_active_state(it.item_id)
                && ctx
                    .sde
                    .types
                    .get(&it.type_id)
                    .map(|t| {
                        let has_attr = |aid_opt: Option<u16>| {
                            aid_opt
                                .and_then(|aid| t.default_attributes.get(&aid).copied())
                                .unwrap_or(0.0)
                                != 0.0
                        };
                        let is_siege_immobilized = has_attr(ids.siege_warp_status);
                        match action {
                            "dock" => is_siege_immobilized || has_attr(ids.disallow_docking),
                            "tether" => is_siege_immobilized || has_attr(ids.disallow_tethering),
                            "warp" => is_siege_immobilized,
                            "jump" => {
                                is_siege_immobilized
                                    || has_attr(ids.disallow_docking)
                                    || has_attr(ids.disallow_drive_jump)
                            }
                            _ => is_siege_immobilized,
                        }
                    })
                    .unwrap_or(false);
            is_match.then_some(it.type_id as i64)
        })
    })
}

/// Typed Crimewatch timer restriction classification evaluated by [`classify_crimewatch_action_restriction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrimewatchActionRestriction {
    WormholeCriminalOrConcord,
    HighsecCriminalWarp,
    HighsecCriminalAction,
    WeaponsTimerBlocked,
    PvpTimerBlocksFilament,
    PvpTimerBlocksSafeLogoff,
}

/// Evaluates whether an active Weapons, PvP, or High-Sec Criminal timer restricts `action`.
pub(crate) fn classify_crimewatch_action_restriction(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    solar_system_id: u32,
    action: &str,
    now_unix: u64,
) -> Option<CrimewatchActionRestriction> {
    let sys_sec = ctx
        .sde
        .solar_systems
        .get(&solar_system_id)
        .map(|s| s.security_status)
        .unwrap_or(0.0);
    let is_capsule = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&ship_id)
            .map(|i| i.type_id == type_ids::CAPSULE)
            .unwrap_or(false)
    });
    let st = ctx.crimewatch.state_of(char_id).unwrap_or_default();
    let has_pending_concord = st.pending_concord_arrival.is_some();
    let has_weapon_timer = st.is_weapon_timer_active(now_unix);
    let has_pvp_timer = st.is_pvp_active(now_unix);
    let has_criminal_timer = st.is_criminal(now_unix);

    if matches!(action, "wormhole_jump" | "wh_jump")
        && !is_capsule
        && (has_pending_concord || (has_criminal_timer && sys_sec >= 0.45))
    {
        return Some(CrimewatchActionRestriction::WormholeCriminalOrConcord);
    }

    if has_criminal_timer && sys_sec >= 0.45 {
        if action == "warp" && !is_capsule {
            return Some(CrimewatchActionRestriction::HighsecCriminalWarp);
        }
        if matches!(
            action,
            "eject"
                | "stargate_jump"
                | "dock"
                | "store_ship"
                | "switch_ship"
                | "wormhole_jump"
                | "wh_jump"
                | "jump_drive"
                | "jump_bridge"
                | "jump_portal"
        ) && !is_capsule
        {
            return Some(CrimewatchActionRestriction::HighsecCriminalAction);
        }
    }

    if has_weapon_timer {
        // Cosmic wormhole jumping IS allowed under a weapons/PvP timer (unless criminal in high-sec above).
        if matches!(action, "wormhole_jump" | "wh_jump") {
            return None;
        }
        if matches!(
            action,
            "stargate_jump"
                | "jump_drive"
                | "jump_bridge"
                | "jump_portal"
                | "dock"
                | "acceleration_gate"
                | "eject"
                | "store_ship"
                | "refit"
                | "refit_in_space"
                | "switch_ship"
                | "tether"
                | "filament"
                | "activate_filament"
        ) {
            return Some(CrimewatchActionRestriction::WeaponsTimerBlocked);
        }
    }

    if has_pvp_timer && matches!(action, "activate_filament" | "filament") {
        return Some(CrimewatchActionRestriction::PvpTimerBlocksFilament);
    }

    if has_pvp_timer && action == "safe_logoff" {
        return Some(CrimewatchActionRestriction::PvpTimerBlocksSafeLogoff);
    }

    None
}

// ---- Warp Phase Tolerance, Physical Radius, Perimeter & Dock-Warp Settle ----

/// Client/server warp-exit deceleration skew tolerance (`4.0 s`), matching `#1001` / `#1439`.
pub(crate) const WARP_EXIT_APPROACH_HORIZON_SECS: f64 = 4.0;

/// Maps destiny's internal [`WarpPhase`] to proto [`WarpPhaseKind`] (`#1454`).
pub(crate) const fn warp_phase_kind(phase: WarpPhase) -> WarpPhaseKind {
    match phase {
        WarpPhase::Aligning => WarpPhaseKind::Aligning,
        WarpPhase::Accelerating => WarpPhaseKind::Accelerating,
        WarpPhase::Cruising => WarpPhaseKind::Cruising,
        WarpPhase::Decelerating => WarpPhaseKind::Decelerating,
    }
}

/// Extracts [`WarpPhaseKind`] from a [`MovementMode`], returning `None` for non-warp modes.
pub(crate) const fn warp_phase_of_mode(mode: &MovementMode) -> Option<WarpPhaseKind> {
    match mode {
        MovementMode::Warp { phase, .. } => Some(warp_phase_kind(*phase)),
        _ => None,
    }
}

/// Builds a full [`WarpPhaseToleranceContext`] from a live [`Ball`] snapshot (`#1454`).
pub(crate) fn warp_phase_context_for_ball(
    ball: &Ball,
    within_align_entry_1_tick: bool,
    target_at_warp_destination: bool,
    ship_within_target_perimeter: bool,
    speed_fraction_nonzero: bool,
) -> WarpPhaseToleranceContext {
    let phase = warp_phase_of_mode(&ball.mode);
    let (within_warp_exit_1_tick, within_warp_exit_decel_lead) =
        if phase == Some(WarpPhaseKind::Decelerating) {
            (
                eve_destiny::physics::is_warp_finishing_within_1s(ball),
                eve_destiny::physics::is_warp_finishing_within(
                    ball,
                    WARP_EXIT_APPROACH_HORIZON_SECS,
                ),
            )
        } else {
            (false, false)
        };
    WarpPhaseToleranceContext {
        phase,
        within_align_entry_1_tick,
        within_warp_exit_1_tick,
        within_warp_exit_decel_lead,
        target_at_warp_destination,
        ship_within_target_perimeter,
        speed_fraction_nonzero,
    }
}

const SURFACE_PERIMETER_METERS: f64 = 2_500.0;
const DOGMA_ATTR_RADIUS: AttributeId = 162;
pub const DEFAULT_PHYSICAL_RADIUS_METERS: f64 = 15_000.0;

/// Provenance of a resolved entity physical radius in meters (`#1088`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RadiusSource {
    ItemPhysicalRadius,
    TypePhysicalRadius,
    ItemRadius,
    TypeRadius,
    InteractionRadius,
    FallbackDefault,
}

impl RadiusSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ItemPhysicalRadius => "item.physicalRadius",
            Self::TypePhysicalRadius => "type.physicalRadius",
            Self::ItemRadius => "item.radius",
            Self::TypeRadius => "type.radius",
            Self::InteractionRadius => "interactionRadius",
            Self::FallbackDefault => "default_15000m",
        }
    }
}

/// Ordered candidate radii evaluated by [`physical_radius`] (`#1088`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PhysicalRadiusInput {
    pub item_physical_radius: Option<f64>,
    pub type_physical_radius: Option<f64>,
    pub item_radius: Option<f64>,
    pub type_radius: Option<f64>,
    pub interaction_radius: Option<f64>,
}

/// Resolves an entity's physical radius in meters using the priority chain:
/// `item.physicalRadius -> type.physicalRadius -> item.radius -> type.radius -> interactionRadius -> 15_000.0`.
pub fn physical_radius(input: &PhysicalRadiusInput) -> (f64, RadiusSource) {
    let valid = |opt: Option<f64>| opt.filter(|&r| r.is_finite() && r > 0.0);
    if let Some(r) = valid(input.item_physical_radius) {
        return (r, RadiusSource::ItemPhysicalRadius);
    }
    if let Some(r) = valid(input.type_physical_radius) {
        return (r, RadiusSource::TypePhysicalRadius);
    }
    if let Some(r) = valid(input.item_radius) {
        return (r, RadiusSource::ItemRadius);
    }
    if let Some(r) = valid(input.type_radius) {
        return (r, RadiusSource::TypeRadius);
    }
    if let Some(r) = valid(input.interaction_radius) {
        return (r, RadiusSource::InteractionRadius);
    }
    (DEFAULT_PHYSICAL_RADIUS_METERS, RadiusSource::FallbackDefault)
}

/// Resolves physical radius from `sde` type metadata + caller-supplied item/ball inputs.
pub(crate) fn resolve_physical_radius_from_sde(
    sde: &SdeRegistry,
    type_id: Option<u32>,
    input: PhysicalRadiusInput,
) -> (f64, RadiusSource) {
    let type_rec = type_id.and_then(|tid| sde.types.get(&tid));
    let sde_type_radius = type_rec.and_then(|t| {
        if t.radius.is_finite() && t.radius > 0.0 {
            Some(t.radius)
        } else {
            t.default_attributes
                .get(&DOGMA_ATTR_RADIUS)
                .copied()
                .filter(|&r| r.is_finite() && r > 0.0)
        }
    });
    physical_radius(&PhysicalRadiusInput {
        type_radius: input.type_radius.or(sde_type_radius),
        ..input
    })
}

fn warn_fallback_radius(type_id: Option<u32>, item_id: Option<i64>, source: RadiusSource) {
    tracing::warn!(
        target: "eve_server::physical_radius",
        type_id = ?type_id,
        item_id = ?item_id,
        source = source.as_str(),
        fallback_m = DEFAULT_PHYSICAL_RADIUS_METERS,
        "physical_radius hit 15,000 m fallback for type without item/type/interaction radius"
    );
}

/// Ensures a ship `Ball` used in surface-perimeter checks has a positive resolved radius (`#1072`, `#1088`),
/// invoking `on_fallback` if the `15,000 m` fallback default is reached.
pub(crate) fn resolve_ship_ball_for_perimeter_with<F>(
    sde: &SdeRegistry,
    ball: &Ball,
    on_fallback: F,
) -> Ball
where
    F: FnOnce(Option<u32>, Option<i64>, RadiusSource),
{
    if ball.radius.is_finite() && ball.radius > 0.0 {
        return ball.clone();
    }
    let tid = (ball.type_id > 0).then_some(ball.type_id);
    let (ship_r, src) =
        resolve_physical_radius_from_sde(sde, tid, PhysicalRadiusInput::default());
    if src == RadiusSource::FallbackDefault {
        on_fallback(tid, Some(ball.id), src);
    }
    let mut updated = ball.clone();
    updated.radius = ship_r;
    updated
}

/// Returns the maximum center-to-center distance (`target_radius + ball.radius + 2,500 m`)
/// corresponding to a `2,500 m` ball-to-ball surface perimeter.
#[inline]
pub(crate) fn max_center_dist_for_perimeter(ball: &Ball, target_radius: f64) -> f64 {
    target_radius.max(0.0) + ball.radius.max(0.0) + SURFACE_PERIMETER_METERS
}

/// Evaluates whether `ball` is inside the `2,500 m` ball-to-ball surface perimeter around
/// `(target_pos, target_radius)`, including arriving `MovementMode::Warp` within `<= 4.0 s`
/// of deceleration (`#1001`).
pub(crate) fn evaluate_surface_perimeter(
    command: WarpCommand,
    action: &str,
    warp_rejection_msg: &str,
    ball: &Ball,
    target_pos: DVec3,
    target_radius: f64,
    on_outside: impl FnOnce(f64, f64, f64) -> BridgeRpcError,
) -> Result<bool, BridgeRpcError> {
    let target_r = target_radius.max(0.0);
    let ship_r = ball.radius.max(0.0);
    let max_dist = max_center_dist_for_perimeter(ball, target_r);
    let dist = ball.position.distance(target_pos);
    match ball.mode {
        MovementMode::Warp {
            destination,
            phase,
            ..
        } => {
            let ctx = warp_phase_context_for_ball(
                ball,
                false,
                destination.distance(target_pos) <= max_dist,
                dist <= max_dist,
                true,
            );
            match eve_proto::evaluate_warp_command_policy(command, ctx) {
                WarpPhaseOutcome::Accept
                | WarpPhaseOutcome::NoopSuccess
                | WarpPhaseOutcome::DeferUntilWarpEnd => Ok(true),
                WarpPhaseOutcome::Reject(kind) => Err(kind.into_bridge_error(
                    Some(ball.id),
                    action,
                    warp_phase_kind(phase),
                    warp_rejection_msg,
                )),
            }
        }
        _ => {
            if dist > max_dist {
                let surface_dist = (dist - ship_r - target_r).max(0.0);
                Err(on_outside(dist, max_dist, surface_dist))
            } else {
                Ok(false)
            }
        }
    }
}

/// Evaluates the unconditional `gate_radius + ball.radius + 2,500 m` EVE stargate jump
/// perimeter (`surface_dist <= 2,500 m`), mirroring `evaluate_dock_perimeter`.
pub(crate) fn evaluate_stargate_jump_perimeter(
    ball: &Ball,
    gate_pos: DVec3,
    gate_radius: f64,
) -> Result<bool, BridgeRpcError> {
    evaluate_surface_perimeter(
        WarpCommand::StargateJump,
        "stargate_jump",
        "Cannot jump stargate while ship is still in warp",
        ball,
        gate_pos,
        gate_radius,
        |dist, max_dist, surface_dist| {
            BridgeRpcError::not_close_enough_to_jump(
                surface_dist,
                dist,
                max_dist,
                SURFACE_PERIMETER_METERS,
            )
        },
    )
}

/// Evaluates the unconditional `target_radius + ball.radius + 2,500 m` EVE docking perimeter
/// (`surface_dist <= 2,500 m`, `SP-4`) across `beyonce.CmdDock`, `stationSvc.Dock`, and
/// `structureDocking.Dock`.
pub(crate) fn evaluate_dock_perimeter(
    ball: &Ball,
    target_pos: DVec3,
    target_radius: f64,
) -> Result<bool, BridgeRpcError> {
    evaluate_surface_perimeter(
        WarpCommand::Dock,
        "dock",
        "Cannot dock while ship is still in warp",
        ball,
        target_pos,
        target_radius,
        |dist, max_dock_dist, _surface_dist| {
            BridgeRpcError::outside_docking_perimeter(dist, max_dock_dist)
        },
    )
}

/// Delay between flushing warp-stop Destiny updates and completing dock session change so
/// V24 `Warp.WarpLoop` deceleration (`OnWarpDecelerate` + `blue.synchro.SleepSim(500)`) exits
/// before `OnReleaseBallpark`, including when `stationSvc.Dock` arrives ~2.6s after `AdvanceClock`.
pub const WARP_DOCK_SETTLE_DURATION: std::time::Duration =
    std::time::Duration::from_millis(3_500);

pub(crate) struct DockWarpSettlePlan {
    pub sys_id: SolarSystemId,
    pub ship_id: eve_destiny::BallId,
    pub stopped_now: bool,
    pub settle_deadline: tokio::time::Instant,
}

/// Terminates an arriving warp before docking and clears actor warp tracking, snapping the ball to
/// the verified warp landing point when `is_warp_finishing_within(ball, 4.0)` accepted it outside
/// the static `target_radius + ball.radius + 2,500 m` shell so post-settle perimeter checks
/// remain valid.
pub(crate) fn stop_arriving_warp_for_dock(
    _ctx: &ServerContext,
    handle: &SystemHandle,
    ball: &Ball,
    target_pos: DVec3,
    target_radius: f64,
) {
    let max_dock_dist = max_center_dist_for_perimeter(ball, target_radius);
    let landing_pos = match ball.mode {
        MovementMode::Warp { destination, .. }
            if ball.position.distance(target_pos) > max_dock_dist && destination.is_finite() =>
        {
            Some(destination)
        }
        _ => None,
    };
    let _ = handle.finish_warp_for_dock(ball.id, landing_pos);
    handle.clear_warp_tracking(ball.id);
}

fn resolve_dock_target_for_settle(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    service: &str,
    method: &str,
    target_id: i64,
) -> Option<(DVec3, Option<u32>, bool)> {
    let station_target = || {
        let st = ctx.sde.stations.get(&target_id)?;
        if st.solar_system_id != sys_id {
            return None;
        }
        let pos = DVec3::new(st.position.x, st.position.y, st.position.z);
        Some((pos, Some(st.station_type_id), false))
    };
    let structure_target = || {
        ctx.db.with_snapshot(|snap| {
            let st = snap.structures.get(&target_id)?;
            if st.solar_system_id != sys_id || st.state == "Destroyed" || st.state == "Anchoring" {
                return None;
            }
            let pos = DVec3::from_array(st.position);
            Some((pos, Some(st.type_id), true))
        })
    };
    match (service, method) {
        ("stationSvc", "Dock") => station_target(),
        ("structureDocking", "Dock") => structure_target(),
        ("beyonce", "CmdDock") => station_target().or_else(structure_target),
        _ => None,
    }
}

/// Evaluates on the live TCP path whether a valid dock request needs a `DoDestinyUpdate(Stop)`
/// flush and `WARP_DOCK_SETTLE_DURATION` wait before completing `OnReleaseBallpark`.
///
/// The V24 client's `Warp.WarpLoop` tasklet (`eve/client/script/environment/effects/Warp.py`)
/// polls `ball.mode == DSTBALL_WARP` every `blue.synchro.SleepSim(500)` and invokes
/// `LocationArrivalIndicationService.on_warp_finished` after loop exit; delaying the dock
/// session transition until `Stop` has been delivered and settled prevents `OnReleaseBallpark`
/// (`michelle.__bp = None`) from racing ahead of `on_warp_finished`.
pub(crate) async fn prepare_dock_warp_settle(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    call_args: &[PyRep],
) -> Option<DockWarpSettlePlan> {
    let is_turbo = match (service, method) {
        ("stationSvc", "Dock") | ("structureDocking", "Dock") | ("beyonce", "CmdDock") => false,
        ("beyonce", "CmdTurboDock") => true,
        _ => return None,
    };
    let char_id = session.character_id?;
    let sys_id = session.solar_system_id?;
    let ship_id = session.ship_id?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return None;
    }
    let (target_arg, ship_arg) = match call_args {
        [] => (None, None),
        [first] => (Some(first), None),
        [first, second, ..] => (Some(first), Some(second)),
    };
    if !is_turbo
        && ship_arg
            .and_then(|a| a.as_i64())
            .is_some_and(|req| req > 0 && req != ship_id)
    {
        return None;
    }
    if find_ship_navigation_lock(ctx, ship_id, None).is_some()
        || find_immobilizing_module_for_action(ctx, ship_id, "dock").is_some()
    {
        return None;
    }

    let target_id = target_arg.and_then(|a| a.as_i64()).unwrap_or(0);
    let handle = ctx.systems.get_handle(sys_id)?;
    let (cur_tick, ball) = handle.get_ball_snapshot(ship_id).await.ok().flatten()?;

    let stopped_now = if is_turbo {
        if !session.has_gm_role() {
            return None;
        }
        let target_exists = ctx.sde.stations.contains_key(&target_id)
            || ctx.db.with_snapshot(|snap| snap.structures.contains_key(&target_id));
        if !target_exists {
            return None;
        }
        if matches!(ball.mode, MovementMode::Warp { .. }) {
            let _ = handle.force_stop_warp(ship_id);
            handle.clear_warp_tracking(ship_id);
            true
        } else {
            false
        }
    } else {
        let now_unix = ctx.now_unix();
        if check_session_change_timer_active(ctx, char_id, now_unix, Some((sys_id, cur_tick)))
            .is_some()
        {
            return None;
        }
        let (target_pos, target_type_id, is_structure) =
            resolve_dock_target_for_settle(ctx, sys_id, service, method, target_id)?;
        let target_ball_radius = handle
            .get_ball_snapshot(target_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.radius);
        let (target_radius, src) = resolve_physical_radius_from_sde(
            &ctx.sde,
            target_type_id,
            PhysicalRadiusInput {
                item_radius: target_ball_radius,
                ..Default::default()
            },
        );
        if src == RadiusSource::FallbackDefault {
            warn_fallback_radius(target_type_id, Some(target_id), src);
        }
        let effective_ball = resolve_ship_ball_for_perimeter_with(
            &ctx.sde,
            &ball,
            warn_fallback_radius,
        );
        let arrived_at_warp_dest =
            evaluate_dock_perimeter(&effective_ball, target_pos, target_radius).ok()?;
        if classify_crimewatch_action_restriction(ctx, char_id, ship_id, sys_id, "dock", now_unix)
            .is_some()
        {
            return None;
        }
        if is_structure {
            let acl_ok = ctx.db.with_snapshot(|snap| {
                evaluate_character_structure_access_in_snap_at(
                    snap,
                    target_id,
                    char_id,
                    Some(now_unix),
                )
            });
            if !acl_ok || handle.is_ball_scrambled(ship_id).await.unwrap_or(false) {
                return None;
            }
        }
        if arrived_at_warp_dest {
            stop_arriving_warp_for_dock(ctx, &handle, &ball, target_pos, target_radius);
            true
        } else {
            false
        }
    };

    let settle_deadline = handle.warp_stop_settle_deadline(ship_id, WARP_DOCK_SETTLE_DURATION)?;
    Some(DockWarpSettlePlan {
        sys_id,
        ship_id,
        stopped_now,
        settle_deadline,
    })
}

#[cfg(test)]
mod structure_control_ext_state_tests {
    use super::*;

    #[test]
    fn controlled_structure_for_pilot_reads_ext_state_safely() {
        let mut snap = WorldStateSnapshot::default();
        assert_eq!(controlled_structure_for_pilot_in_snap(&snap, 90_000_001), None);

        snap.item_custom_names
            .insert(STRUCT_EXT_STATE_KEY, "{not-valid-json".to_owned());
        assert_eq!(controlled_structure_for_pilot_in_snap(&snap, 90_000_001), None);

        snap.item_custom_names.insert(
            STRUCT_EXT_STATE_KEY,
            serde_json::json!({
                "active_pilot_by_structure": {
                    "1000000000001": 90_000_001,
                    "1000000000002": 90_000_002
                },
                "descriptions": {
                    "1000000000001": "Fortizar Alpha"
                }
            })
            .to_string(),
        );
        assert_eq!(
            controlled_structure_for_pilot_in_snap(&snap, 90_000_001),
            Some(1_000_000_000_001)
        );
        assert_eq!(
            controlled_structure_for_pilot_in_snap(&snap, 90_000_002),
            Some(1_000_000_000_002)
        );
        assert_eq!(controlled_structure_for_pilot_in_snap(&snap, 90_000_099), None);
    }

    #[test]
    fn remove_structure_control_preserves_other_ext_state_fields() {
        let mut snap = WorldStateSnapshot::default();
        let sentinel = "  {  }  ";
        snap.item_custom_names
            .insert(STRUCT_EXT_STATE_KEY, sentinel.to_owned());
        remove_structure_control_from_ext_state(&mut snap, 1_000_000_000_001);
        assert_eq!(
            snap.item_custom_names.get(&STRUCT_EXT_STATE_KEY).map(String::as_str),
            Some(sentinel)
        );

        snap.item_custom_names.insert(
            STRUCT_EXT_STATE_KEY,
            serde_json::json!({
                "active_pilot_by_structure": {
                    "1000000000001": 90_000_001,
                    "1000000000002": 90_000_002
                },
                "previous_ship_by_structure": {
                    "1000000000001": 700_001,
                    "1000000000002": 700_002
                },
                "descriptions": {
                    "1000000000001": "Keep me intact"
                },
                "war_hq_structures": [1_000_000_000_001_i64]
            })
            .to_string(),
        );

        remove_structure_control_from_ext_state(&mut snap, 1_000_000_000_001);

        assert_eq!(controlled_structure_for_pilot_in_snap(&snap, 90_000_001), None);
        assert_eq!(
            controlled_structure_for_pilot_in_snap(&snap, 90_000_002),
            Some(1_000_000_000_002)
        );
        assert_eq!(previous_ship_for_structure_in_snap(&snap, 1_000_000_000_001), 0);
        assert_eq!(previous_ship_for_structure_in_snap(&snap, 1_000_000_000_002), 700_002);
        let val: serde_json::Value =
            serde_json::from_str(&snap.item_custom_names[&STRUCT_EXT_STATE_KEY]).unwrap();
        assert_eq!(val["descriptions"]["1000000000001"], "Keep me intact");
        assert_eq!(val["war_hq_structures"][0], 1_000_000_000_001_i64);
    }
}
