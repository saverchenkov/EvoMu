//! Pure snapshot, SDE, constants, and state helpers decoupled from `services/` and `domain/`
//! for `router::binding` and `router::binding_auth` (`#1681` Track 3c).
//!
//! Every helper here operates solely on `eve_db`, `eve_sde`, `eve_proto`, `eve_machonet`,
//! `eve_dogma`, `router`, and `system_actor` (`runtime` layer) with zero upward `services/` or
//! `domain/` dependencies.

#![forbid(unsafe_code)]

use crate::router::notify_registry::OnEwarEnd;
use crate::router::{NotificationTarget, ServerContext};
use crate::system_actor::ModuleEwarFlushSnapshot;
use eve_db::snapshot_ext::{
    entity_matches_war_owner, is_ally_neg_active_at, resolve_entity_alliance_id,
};
use eve_db::{
    CrabBeaconPhase, InventoryFlag, InventoryItemRecord, Ns, ShipAccessConfigRecord,
    WorldStateSnapshot,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ClientError, UserErrorKey};
use eve_sde::classification::{cat_ids, is_solar_system_id_range, is_structure_id};
use eve_sde::{SdeRegistry, TypeId};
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
