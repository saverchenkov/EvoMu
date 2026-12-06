//! Per-`ServerContext` runtime state containers shared between `router` and `services`.
//!
//! Houses the pure data structs, lock-ranked interior containers, and SDE/DB initialization helpers
//! referenced directly by `ServerContext` and `ServerContextWeak` so the runtime layer never
//! depends upward on `crate::services::*` (`#1678`, `#1681`).

#![forbid(unsafe_code)]

use eve_db::lock_rank::{RankedMutex, RankedRwLock, RANK_LEAF};
use eve_db::{
    FleetRole, FleetSetupRecord, IskCents, OfferedLoadSlot, PendingZarzakhTollQuote,
    PersistedLandingPadRecord, PersistedLauncherRecord, PersistedStarterLauncherRecord,
    SavedFittingRecord, WorldRepository, ZarzakhHorizonSiegeState,
};
use eve_proto::PyRep;
use eve_sde::{SdeRegistry, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

// ============================================================================
// 1. Active Fuel Reserve Tracker (`tactical_modules`)
// ============================================================================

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

// ============================================================================
// 2. Fleet Extras State (`fleet_social_fleets`)
// ============================================================================

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FleetAdvertState {
    pub fleet_id: i64,
    pub leader_id: i64,
    pub fleet_name: String,
    pub description: String,
    pub solar_system_id: u32,
    pub invite_scope: u8,
    pub auto_join: bool,
    pub min_standing: f64,
    pub min_security: f64,
    pub allowed_entities: HashSet<i64>,
    pub _created_unix: u64,
}

#[derive(Clone, Debug, Default)]
pub struct FleetExtrasState {
    pub fleet_names: HashMap<i64, String>,
    pub max_sizes: HashMap<i64, u16>,
    pub auto_join_squads: HashMap<i64, Option<i64>>,
    /// `(fleetID, inviteeID)` -> `(wingID, squadID, role, inviterID)`.
    pub invite_details: HashMap<(i64, i64), (i64, i64, FleetRole, i64)>,
    /// `(fleetID, inviteeID)` -> `invited_at_unix`.
    pub invite_timestamps: HashMap<(i64, i64), u64>,
    /// `character_id` -> `disconnected_at_unix`.
    pub disconnected_members: HashMap<i64, u64>,
    pub adverts: HashMap<i64, FleetAdvertState>,
    pub watchlist: HashMap<i64, HashSet<i64>>,
    pub target_tags: HashMap<i64, HashMap<i64, String>>,
    pub options: HashMap<i64, PyRep>,
    pub wing_squad_hierarchy: HashMap<i64, (Vec<i64>, Vec<i64>)>,
    pub join_requests: HashMap<i64, HashSet<i64>>,
    pub voice_enabled: HashMap<i64, bool>,
    pub loot_logging: HashMap<i64, bool>,
    pub watchlist_loaded: bool,
    pub saved_setups: HashMap<i64, HashMap<String, FleetSetupRecord>>,
    pub stored_formations: HashMap<i64, (i64, f64, f64)>,
    pub broadcast_filters: HashMap<i64, HashSet<String>>,
    pub last_broadcast: HashMap<i64, (u64, String, i64, i64, Option<i64>)>,
    pub broadcast_history: HashMap<i64, Vec<(u64, i64, String, i64, Option<i64>, Option<i64>)>>,
}

// ============================================================================
// 3. Social Extras & Mail Header Runtime State (`fleet_social_persistence`, `mail_notify`)
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct MailHeaderMeta {
    pub to_corp_or_alliance_id: Option<i64>,
    pub to_list_id: Option<i64>,
    pub to_character_ids: Vec<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct MailingListState {
    pub list_id: i64,
    pub name: String,
    pub owner_id: i64,
    pub default_access: i64,
    pub default_role: i64,
    pub cost: i64,
    pub members: HashMap<i64, i64>,
    pub entity_access: HashMap<i64, i64>,
    pub welcome_mail: Option<(String, String)>,
    pub mail_ids: HashSet<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct CalendarEventState {
    pub event_id: i64,
    pub owner_id: i64,
    pub creator_id: i64,
    pub event_date_time: i64,
    pub duration: i64,
    pub importance: i64,
    pub title: String,
    pub description: String,
    pub _scope: String,
    pub responses: HashMap<i64, i64>,
    pub is_deleted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SocialExtrasState {
    pub next_id: i64,
    pub mailing_lists_seeded: bool,
    pub cspa_charges: HashMap<i64, IskCents>,
    pub trashed_mails: HashSet<(i64, i64)>,
    pub mailing_lists: HashMap<i64, MailingListState>,
    pub mail_headers_meta: HashMap<i64, MailHeaderMeta>,
    pub contacts: HashMap<i64, HashMap<i64, (f64, bool, u64)>>,
    pub blocked: HashMap<i64, HashSet<i64>>,
    pub char_notes: HashMap<(i64, i64), String>,
    pub calendar_events: HashMap<i64, CalendarEventState>,
    pub muted_in_channel: HashMap<(String, i64), (u64, String)>,
    pub blocked_in_channel: HashMap<String, HashSet<i64>>,
    pub delayed_local_speakers: HashMap<String, HashSet<i64>>,
    pub chat_rate_window: HashMap<i64, (u64, u32)>,
    pub active_probes: HashMap<i64, Vec<(i64, [f64; 3], f64, u64)>>,
    /// Per-probe `(probe_id, solar_system_id, probe_type_id)` metadata preventing cross-system replay.
    pub active_probe_entry_systems: HashMap<i64, Vec<(i64, u32, u32)>>,
    /// Active `ship_id` that performed `LaunchProbes` so same-system ship swaps invalidate cached positions.
    pub active_probe_ships: HashMap<i64, i64>,
    pub forced_session_corp_sync: HashMap<i64, (i64, Option<i64>, u64)>,
    pub forced_session_corp_sync_db_baseline: HashMap<i64, (i64, Option<i64>, u64)>,
    pub forced_war_faction_sync_db_baseline: HashMap<i64, Option<i64>>,
    pub forced_session_ship_sync: HashMap<i64, (i64, Option<i64>)>,
}

impl SocialExtrasState {
    pub fn new() -> Self {
        Self {
            next_id: 700_000,
            ..Default::default()
        }
    }
}

// ============================================================================
// 4. Cluster Misc & Shipcaster Runtime State (`cluster_macho_misc_services`)
// ============================================================================

/// Dynamic Faction Warfare Landing Pad (Shipcaster Beacon / Constructor) record.
/// Constructed in-space from SDE `underConstruction` (`75932..=75935`) into `builtLandingPad` (`75928..=75931`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LandingPadRecord {
    pub item_id: i64,
    pub type_id: u32,
    #[serde(default)]
    pub built_type_id: u32,
    pub solar_system_id: u32,
    pub faction_id: i32,
    pub is_built: bool,
    pub link_timestamp: i64,
    pub is_disrupted: bool,
    pub position: glam::DVec3,
    #[serde(default)]
    pub required_materials: BTreeMap<u32, u32>,
    #[serde(default)]
    pub contributed_materials: BTreeMap<u32, u32>,
}

impl LandingPadRecord {
    pub fn to_keyval(&self) -> PyRep {
        let is_linked = self.is_built && !self.is_disrupted && self.link_timestamp > 0;
        let can_be_linked = self.is_built && !self.is_disrupted;
        PyRep::keyval([
            ("itemID", PyRep::Integer(self.item_id)),
            ("typeID", PyRep::Integer(self.type_id as i64)),
            ("solarSystemID", PyRep::Integer(self.solar_system_id as i64)),
            ("factionID", PyRep::Integer(self.faction_id as i64)),
            ("isBuilt", PyRep::Bool(self.is_built)),
            ("linkTimestamp", PyRep::Integer(self.link_timestamp)),
            ("isDisrupted", PyRep::Bool(self.is_disrupted)),
            ("isLinked", PyRep::Bool(is_linked)),
            ("canBeLinked", PyRep::Bool(can_be_linked)),
        ])
    }
}

/// SDE-backed Interstellar Shipcaster Launcher (`76465..=76468` in Empire War HQ systems, `79018` in Zarzakh).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LauncherRecord {
    pub item_id: i64,
    pub type_id: u32,
    pub solar_system_id: u32,
    pub faction_id: i32,
    pub linked_pad_ids: Vec<i64>,
    pub position: glam::DVec3,
}

/// SDE-backed Rookie Starter Shipcaster (`93968`, `93980`, `93984`, `94018`) across school starter,
/// career-agent, and Exordium embassy solar systems.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StarterLauncherRecord {
    pub item_id: i64,
    pub type_id: u32,
    pub solar_system_id: u32,
    pub faction_id: i32,
    pub staging_system_id: u32,
    #[serde(default)]
    pub staging_station_id: i64,
    pub position: glam::DVec3,
}

/// DERIVED: Zarzakh Horizon Siege state machine timing constants (`feat:navigation.zarzakh-local-horizon-siege`,
/// `Zarzakh.md:39`, `auditor_rows.json:6968-6974`).
pub const HORIZON_SIEGE_WARNING_SECS: u64 = 300;
pub const HORIZON_SIEGE_ACTIVE_SECS: u64 = 3_600;
pub const HORIZON_SIEGE_COOLDOWN_SECS: u64 = 7_200;

fn dvec3_from_arr(a: [f64; 3]) -> glam::DVec3 {
    glam::DVec3::new(a[0], a[1], a[2])
}

fn arr_from_dvec3(v: glam::DVec3) -> [f64; 3] {
    [v.x, v.y, v.z]
}

pub(crate) fn pad_from_db(p: PersistedLandingPadRecord) -> LandingPadRecord {
    LandingPadRecord {
        item_id: p.item_id,
        type_id: p.type_id,
        built_type_id: p.built_type_id,
        solar_system_id: p.solar_system_id,
        faction_id: p.faction_id,
        is_built: p.is_built,
        link_timestamp: p.link_timestamp,
        is_disrupted: p.is_disrupted,
        position: dvec3_from_arr(p.position),
        required_materials: p.required_materials,
        contributed_materials: p.contributed_materials,
    }
}

pub(crate) fn pad_to_db(p: &LandingPadRecord) -> PersistedLandingPadRecord {
    PersistedLandingPadRecord {
        item_id: p.item_id,
        type_id: p.type_id,
        built_type_id: p.built_type_id,
        solar_system_id: p.solar_system_id,
        faction_id: p.faction_id,
        is_built: p.is_built,
        link_timestamp: p.link_timestamp,
        is_disrupted: p.is_disrupted,
        position: arr_from_dvec3(p.position),
        required_materials: p.required_materials.clone(),
        contributed_materials: p.contributed_materials.clone(),
    }
}

pub(crate) fn launcher_from_db(l: PersistedLauncherRecord) -> LauncherRecord {
    LauncherRecord {
        item_id: l.item_id,
        type_id: l.type_id,
        solar_system_id: l.solar_system_id,
        faction_id: l.faction_id,
        linked_pad_ids: l.linked_pad_ids,
        position: dvec3_from_arr(l.position),
    }
}

pub(crate) fn launcher_to_db(l: &LauncherRecord) -> PersistedLauncherRecord {
    PersistedLauncherRecord {
        item_id: l.item_id,
        type_id: l.type_id,
        solar_system_id: l.solar_system_id,
        faction_id: l.faction_id,
        linked_pad_ids: l.linked_pad_ids.clone(),
        position: arr_from_dvec3(l.position),
    }
}

pub(crate) fn starter_launcher_from_db(
    l: PersistedStarterLauncherRecord,
) -> StarterLauncherRecord {
    StarterLauncherRecord {
        item_id: l.item_id,
        type_id: l.type_id,
        solar_system_id: l.solar_system_id,
        faction_id: l.faction_id,
        staging_system_id: l.staging_system_id,
        staging_station_id: l.staging_station_id,
        position: dvec3_from_arr(l.position),
    }
}

pub(crate) fn starter_launcher_to_db(l: &StarterLauncherRecord) -> PersistedStarterLauncherRecord {
    PersistedStarterLauncherRecord {
        item_id: l.item_id,
        type_id: l.type_id,
        solar_system_id: l.solar_system_id,
        faction_id: l.faction_id,
        staging_system_id: l.staging_system_id,
        staging_station_id: l.staging_station_id,
        position: arr_from_dvec3(l.position),
    }
}

/// Options controlling `CreateCharacterWithDoll` behavior (`#1583`, `#1682`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StarterCharOptions {
    pub grant_default_starter_plex: bool,
}

impl Default for StarterCharOptions {
    fn default() -> Self {
        Self {
            grant_default_starter_plex: true,
        }
    }
}

#[derive(Default)]
pub struct ClusterMiscRuntimeState {
    pub sde_initialized: bool,
    pub char_settings: HashMap<i64, BTreeMap<String, PyRep>>,
    /// Tracks which active `session_id` has fetched/cached `seasonManager` client state per character.
    /// Cleared on `SelectCharacterID` and `reload_fsd_data` so tick expiry does not emit `OnChallengeExpired`
    /// while V24 `SeasonService.current_user_progress` is uninitialized (`None`) or mid-reload.
    pub season_initialized_sessions: HashMap<i64, u64>,
    pub landing_pads: Vec<LandingPadRecord>,
    pub launchers: Vec<LauncherRecord>,
    pub starter_launchers: Vec<StarterLauncherRecord>,
    pub used_starter_shipcaster_chars: BTreeSet<i64>,
    pub offered_load_slots: HashMap<i64, OfferedLoadSlot>,
    pub system_population_caps: HashMap<u32, usize>,
    pub target_cooldowns: HashMap<i64, u64>,
    pub target_charges: HashMap<i64, u32>,
    pub zarzakh_toll_quotes: HashMap<i64, PendingZarzakhTollQuote>,
    pub zarzakh_horizon_siege: ZarzakhHorizonSiegeState,
    /// Monotonic counter allocating distinct synthetic session IDs for in-flight
    /// `starter_characters::provision_starter_characters` dispatches so concurrent startup
    /// or test sessions sharing `session_id == 0` never collide on `starter_char_options`
    /// or share a single RPC rate-limit bucket.
    pub(crate) next_starter_provision_session_id: u64,
    /// In-flight startup character provisioning options keyed by `(session_id, user_id)` so
    /// `starter_characters::provision_starter_characters` can dispatch through
    /// `charUnboundMgr.CreateCharacterWithDoll` without process-global ambient state (`#1583`)
    /// or client-controllable kwargs (`#1682`).
    pub(crate) starter_char_options: HashMap<(u64, u64), StarterCharOptions>,
}

/// Pirate Insurgency Forward Operating Base landing pads linked to the Zarzakh Deathless Shipcaster.
/// Empire FW landing pads (`500001..=500004`) start empty and must be dynamically deployed, constructed, and linked.
pub fn default_pirate_fob_pads(now_unix: u64) -> Vec<LandingPadRecord> {
    let link_ts = now_unix.max(1) as i64;
    vec![
        LandingPadRecord {
            item_id: 104_000_020,
            type_id: 78260,
            built_type_id: 78260,
            solar_system_id: 30002056,
            faction_id: 500010,
            is_built: true,
            link_timestamp: link_ts,
            is_disrupted: false,
            position: glam::DVec3::new(120_000.0, 0.0, 0.0),
            required_materials: BTreeMap::new(),
            contributed_materials: BTreeMap::new(),
        },
        LandingPadRecord {
            item_id: 104_000_021,
            type_id: 79172,
            built_type_id: 79172,
            solar_system_id: 30002811,
            faction_id: 500011,
            is_built: true,
            link_timestamp: link_ts,
            is_disrupted: false,
            position: glam::DVec3::new(120_000.0, 0.0, 0.0),
            required_materials: BTreeMap::new(),
            contributed_materials: BTreeMap::new(),
        },
        // DERIVED: Zarzakh (`30_100_000`) and SDE type `79018` (`Deathless Interstellar Shipcaster`)
        // are authoritative SDE IDs; landing-pad item ID `104_000_030` and coordinates are server-side placements (`feat:navigation.deathless-shipcaster-zarzakh`).
        LandingPadRecord {
            item_id: 104_000_030,
            type_id: 79018, // Deathless Interstellar Shipcaster
            built_type_id: 79018,
            solar_system_id: 30_100_000, // Zarzakh
            faction_id: 0,
            is_built: true,
            link_timestamp: link_ts,
            is_disrupted: false,
            position: glam::DVec3::new(250_000.0, 0.0, 0.0),
            required_materials: BTreeMap::new(),
            contributed_materials: BTreeMap::new(),
        },
    ]
}

pub(crate) fn starter_type_and_faction_for_race(race_id: u32) -> Option<(u32, i32)> {
    match race_id {
        1 => Some((93980, 500_001)), // Caldari State Rookie Shipcaster
        2 => Some((94018, 500_002)), // Minmatar Republic Rookie Shipcaster
        4 => Some((93968, 500_003)), // Amarr Imperial Rookie Shipcaster
        8 => Some((93984, 500_004)), // Gallente Federation Rookie Shipcaster
        _ => None,
    }
}

struct CachedSdeLaunchers(Vec<LauncherRecord>);
struct CachedSdeStarterLaunchers(Vec<StarterLauncherRecord>);

/// Builds the 4 Empire War HQ Interstellar Shipcasters (`Mehatoor`, `Onnamon`, `Intaki`, `Amo`)
/// and the Zarzakh Deathless Interstellar Shipcaster directly from V24.01 SDE components.
pub fn sde_launchers(sde: &SdeRegistry) -> Vec<LauncherRecord> {
    sde.get_or_init_derived::<CachedSdeLaunchers>(|| CachedSdeLaunchers(build_sde_launchers(sde)))
        .0
        .clone()
}

fn build_sde_launchers(sde: &SdeRegistry) -> Vec<LauncherRecord> {
    let Ok(comps) = sde.shipcaster_sde_components() else {
        return Vec::new();
    };
    let mut war_hq_by_faction: HashMap<u32, (u32, i64)> = HashMap::new();
    for &race_id in &[1_u32, 2, 4, 8] {
        if let Some((starter_tid, faction_id)) = starter_type_and_faction_for_race(race_id) {
            if let Some(&(dest_sys, dest_station)) = comps.starter_shipcasters.get(&starter_tid) {
                war_hq_by_faction.insert(faction_id as u32, (dest_sys, dest_station));
            }
        }
    }
    let mut out = Vec::new();
    for (&launcher_tid, &faction_u32) in &comps.launcher_factions {
        if faction_u32 == 500_029 {
            out.push(LauncherRecord {
                item_id: 105_000_010,
                type_id: launcher_tid,
                solar_system_id: 30_100_000,
                faction_id: faction_u32 as i32,
                linked_pad_ids: vec![104_000_020, 104_000_021],
                position: glam::DVec3::new(250_000.0, 0.0, 0.0),
            });
        } else if let Some(&(war_hq_sys, war_hq_station)) = war_hq_by_faction.get(&faction_u32) {
            let anchor_pos = sde
                .stations
                .get(&war_hq_station)
                .map(|st| st.position + glam::DVec3::new(50_000.0, 0.0, 0.0))
                .unwrap_or_else(|| glam::DVec3::new(200_000.0, 0.0, 0.0));
            out.push(LauncherRecord {
                item_id: 105_000_000 + i64::from(launcher_tid),
                type_id: launcher_tid,
                solar_system_id: war_hq_sys,
                faction_id: faction_u32 as i32,
                linked_pad_ids: Vec::new(),
                position: anchor_pos,
            });
        }
    }
    for (item_id, solar_system_id) in default_deathless_zarzakh_entry_beacons() {
        out.push(LauncherRecord {
            item_id,
            type_id: 79018,
            solar_system_id,
            faction_id: 0,
            linked_pad_ids: vec![104_000_030],
            position: glam::DVec3::new(250_000.0, 0.0, 0.0),
        });
    }
    out.sort_by_key(|l| l.faction_id);
    out
}

fn default_deathless_zarzakh_entry_beacons() -> [(i64, u32); 4] {
    [
        (105_000_011_i64, 30_002_086_u32), // Turnur
        (105_000_012_i64, 30_002_538_u32), // Vard
        (105_000_013_i64, 30_003_841_u32), // Alsavoinon
        (105_000_014_i64, 30_045_338_u32), // Hikkoken
    ]
}

/// Builds Rookie Starter Shipcaster launchers across all 12 `sde_schools` starter & career-agent
/// solar systems and the 4 Exordium embassy systems from V24.01 SDE components.
pub fn sde_starter_launchers(sde: &SdeRegistry) -> Vec<StarterLauncherRecord> {
    sde.get_or_init_derived::<CachedSdeStarterLaunchers>(|| {
        CachedSdeStarterLaunchers(build_sde_starter_launchers(sde))
    })
    .0
    .clone()
}

fn build_sde_starter_launchers(sde: &SdeRegistry) -> Vec<StarterLauncherRecord> {
    let Ok(comps) = sde.shipcaster_sde_components() else {
        return Vec::new();
    };
    let systems_by_race = sde.starter_shipcaster_systems_by_race();
    let mut out = Vec::new();
    for (sys_id, (race_id, station_opt)) in systems_by_race {
        let Some((starter_tid, faction_id)) = starter_type_and_faction_for_race(race_id) else {
            continue;
        };
        let Some(&(dest_sys, dest_station)) = comps.starter_shipcasters.get(&starter_tid) else {
            continue;
        };
        let position = station_opt
            .and_then(|st_id| sde.stations.get(&st_id))
            .map(|st| st.position + glam::DVec3::new(30_000.0, 0.0, 0.0))
            .unwrap_or_else(|| glam::DVec3::new(300_000.0, 0.0, 0.0));
        out.push(StarterLauncherRecord {
            item_id: 105_100_000 + i64::from(sys_id.saturating_sub(30_000_000)),
            type_id: starter_tid,
            solar_system_id: sys_id,
            faction_id,
            staging_system_id: dest_sys,
            staging_station_id: dest_station,
            position,
        });
    }
    out
}

impl ClusterMiscRuntimeState {
    /// Allocates a synthetic session ID strictly outside normal client/test ranges
    /// (`[1 << 62, (1 << 63) - 1]`, non-zero and positive as `i64`) for startup provisioning.
    pub(crate) fn alloc_starter_provision_session_id(&mut self) -> u64 {
        const STARTER_PROVISION_SESSION_ID_BASE: u64 = 1_u64 << 62;
        const STARTER_PROVISION_SESSION_ID_MASK: u64 = (1_u64 << 62) - 1;
        let seq = self.next_starter_provision_session_id;
        self.next_starter_provision_session_id = seq.wrapping_add(1);
        STARTER_PROVISION_SESSION_ID_BASE | (seq & STARTER_PROVISION_SESSION_ID_MASK)
    }

    /// Deserializes previously persisted cluster miscellaneous settings from the world repository snapshot.
    pub fn from_db(db: &Arc<WorldRepository>) -> Self {
        let mut st = Self {
            sde_initialized: false,
            char_settings: HashMap::new(),
            season_initialized_sessions: HashMap::new(),
            landing_pads: default_pirate_fob_pads(db.clock().now_unix_secs()),
            launchers: Vec::new(),
            starter_launchers: Vec::new(),
            used_starter_shipcaster_chars: BTreeSet::new(),
            offered_load_slots: HashMap::new(),
            system_population_caps: HashMap::new(),
            target_cooldowns: HashMap::new(),
            target_charges: HashMap::new(),
            zarzakh_toll_quotes: HashMap::new(),
            zarzakh_horizon_siege: ZarzakhHorizonSiegeState::default(),
            next_starter_provision_session_id: 0,
            starter_char_options: HashMap::new(),
        };
        let persisted = db.with_snapshot(|snap| snap.cluster_and_runtime.cluster_misc_state.clone());
        if let Some(p) = persisted {
            st.char_settings = p.char_settings;
            st.used_starter_shipcaster_chars = p.used_starter_shipcaster_chars;
            st.offered_load_slots = p.offered_load_slots;
            st.target_cooldowns = p.target_cooldowns;
            st.target_charges = p.target_charges;
            st.zarzakh_toll_quotes = p.zarzakh_toll_quotes;
            st.zarzakh_horizon_siege = p.zarzakh_horizon_siege;
            if p.persisted_shipcaster_state {
                st.landing_pads = p.landing_pads.into_iter().map(pad_from_db).collect();
                st.launchers = p.launchers.into_iter().map(launcher_from_db).collect();
                st.starter_launchers = p
                    .starter_launchers
                    .into_iter()
                    .map(starter_launcher_from_db)
                    .collect();
                st.sde_initialized = !st.launchers.is_empty() && !st.starter_launchers.is_empty();
            }
        }
        if !st.launchers.iter().any(|l| l.item_id == 105_000_010) {
            st.launchers.push(LauncherRecord {
                item_id: 105_000_010,
                type_id: 79018,
                solar_system_id: 30_100_000,
                faction_id: 500_029,
                linked_pad_ids: vec![104_000_020, 104_000_021],
                position: glam::DVec3::new(250_000.0, 0.0, 0.0),
            });
        }
        for (item_id, solar_system_id) in default_deathless_zarzakh_entry_beacons() {
            if !st.launchers.iter().any(|l| l.item_id == item_id) {
                st.launchers.push(LauncherRecord {
                    item_id,
                    type_id: 79018,
                    solar_system_id,
                    faction_id: 0,
                    linked_pad_ids: vec![104_000_030],
                    position: glam::DVec3::new(250_000.0, 0.0, 0.0),
                });
            }
        }
        st
    }

    pub fn ensure_sde_initialized(&mut self, sde: &SdeRegistry) {
        if self.sde_initialized {
            return;
        }
        if !self.launchers.iter().any(|l| matches!(l.faction_id, 500_001..=500_004)) {
            for l in sde_launchers(sde) {
                if !self.launchers.iter().any(|existing| existing.item_id == l.item_id) {
                    self.launchers.push(l);
                }
            }
            self.launchers.sort_by_key(|l| l.faction_id);
        }
        if self.starter_launchers.is_empty() {
            self.starter_launchers = sde_starter_launchers(sde);
        }
        self.sde_initialized = true;
    }
}

// ============================================================================
// 5. Macho Cluster Runtime State (`macho_cluster_mgmt`)
// ============================================================================

/// Cluster management and shutdown state tracked on `ServerContext`.
#[derive(Debug, Clone)]
pub struct MachoClusterState {
    pub shutdown_in_progress: bool,
    pub shutdown_reason: Option<String>,
    pub shutdown_timeout_seconds: Option<i64>,
    pub shutdown_graceful: Option<bool>,
    pub origin_node_id: Option<i64>,
    pub shutdown_complete_nodes: Vec<i64>,
    pub clients_terminated: bool,
    pub termination_reason: Option<String>,
    pub connection_properties: HashMap<String, PyRep>,
    pub cluster_mode: String,
    pub cluster_name: String,
    pub polaris_address: String,
    pub node_addresses: HashMap<String, i64>,
    pub calls_received: HashMap<String, i64>,
    pub calls_sent: HashMap<String, i64>,
    pub notifications_received: HashMap<String, i64>,
    pub notifications_sent: HashMap<String, i64>,
}

impl Default for MachoClusterState {
    fn default() -> Self {
        let mut props = HashMap::new();
        props.insert("internaladdress".to_string(), PyRep::String("127.0.0.1:26000".into()));
        props.insert("vipMode".to_string(), PyRep::Bool(false));

        let mut node_addresses = HashMap::new();
        node_addresses.insert("127.0.0.1:26000".to_string(), 1);
        node_addresses.insert("127.0.0.1".to_string(), 1);
        node_addresses.insert("localhost:26000".to_string(), 1);
        node_addresses.insert("localhost".to_string(), 1);
        node_addresses.insert("127.0.0.1:26001".to_string(), 2);

        let mut calls_received = HashMap::new();
        calls_received.insert("machoNet".to_string(), 1);
        let mut calls_sent = HashMap::new();
        calls_sent.insert("machoNet".to_string(), 1);
        let mut notifications_received = HashMap::new();
        notifications_received.insert("machoNet".to_string(), 1);
        let mut notifications_sent = HashMap::new();
        notifications_sent.insert("machoNet".to_string(), 1);

        Self {
            shutdown_in_progress: false,
            shutdown_reason: None,
            shutdown_timeout_seconds: None,
            shutdown_graceful: None,
            origin_node_id: None,
            shutdown_complete_nodes: Vec::new(),
            clients_terminated: false,
            termination_reason: None,
            connection_properties: props,
            cluster_mode: "LIVE".to_string(),
            cluster_name: "TRANQUILITY".to_string(),
            polaris_address: "127.0.0.1".to_string(),
            node_addresses,
            calls_received,
            calls_sent,
            notifications_received,
            notifications_sent,
        }
    }
}

// ============================================================================
// 6. Alert Telemetry Runtime State (`client_login`)
// ============================================================================

/// Per-`ServerContext` alert telemetry state (`stackIDHash -> (errorID, logMode)` and `errorID -> count`).
pub struct AlertTelemetryState {
    pub stack_traces: HashMap<i64, (i64, &'static str)>,
    pub bean_counts: HashMap<i64, i64>,
    pub next_error_id: i64,
}

impl Default for AlertTelemetryState {
    fn default() -> Self {
        Self {
            stack_traces: HashMap::new(),
            bean_counts: HashMap::new(),
            next_error_id: 1,
        }
    }
}

// ============================================================================
// 7. Scanners & Superweapons Runtime State (`fitting_scanners_superweapons`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ActiveDbuffEntry {
    pub dbuff_id: u32,
    pub value: f64,
    pub expires_at_unix: u64,
    pub source_module_id: i64,
}

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct HackingSessionState {
    pub container_id: i64,
    pub analyzer_module_id: i64,
    pub virus_coherence: f64,
    pub virus_strength: f64,
    pub core_hp_remaining: f64,
    pub unlocked: bool,
}

/// Per-`ServerContext` runtime state for active hacking sessions (`#1583` Track 2).
#[derive(Debug, Default)]
pub struct HackingRuntimeState {
    /// Active hacking minigame state per target `container_id`.
    pub hacking_states: HashMap<i64, HackingSessionState>,
    /// Active hacking target `container_id` per `character_id`.
    pub active_hacking_target_by_char: HashMap<i64, i64>,
}

/// Per-`ServerContext` runtime state for active ship debuffs (`ship_dbuffs`) and active
/// hacking sessions (`#1583` Track 2).
#[derive(Debug, Default)]
pub struct ScannersSuperweaponsRuntime {
    ship_dbuffs: RankedRwLock<HashMap<i64, Vec<ActiveDbuffEntry>>, RANK_LEAF>,
    hacking: RankedRwLock<HackingRuntimeState, RANK_LEAF>,
}

impl ScannersSuperweaponsRuntime {
    /// Creates an empty per-context scanner/superweapon runtime state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads per-ship debuffs under a short `RANK_LEAF` guard. Never nest DB or actor locks inside `f`.
    pub fn with_ship_dbuffs<R>(&self, f: impl FnOnce(&HashMap<i64, Vec<ActiveDbuffEntry>>) -> R) -> R {
        let guard = self.ship_dbuffs.read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    /// Mutates per-ship debuffs under a short `RANK_LEAF` guard. Never nest DB or actor locks inside `f`.
    pub fn with_ship_dbuffs_mut<R>(
        &self,
        f: impl FnOnce(&mut HashMap<i64, Vec<ActiveDbuffEntry>>) -> R,
    ) -> R {
        let mut guard = self.ship_dbuffs.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Reads active hacking session maps under a short `RANK_LEAF` guard.
    pub fn with_hacking<R>(&self, f: impl FnOnce(&HackingRuntimeState) -> R) -> R {
        let guard = self.hacking.read().unwrap_or_else(|e| e.into_inner());
        f(&guard)
    }

    /// Mutates active hacking session maps under a short `RANK_LEAF` guard.
    pub fn with_hacking_mut<R>(&self, f: impl FnOnce(&mut HackingRuntimeState) -> R) -> R {
        let mut guard = self.hacking.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    /// Clears `char_id`'s active hacking target and reclaims orphaned `hacking_states` on session
    /// teardown or disconnect (`#1190`, `#1583` Track 2).
    pub fn clear_hacking_session_for_char(&self, char_id: i64) {
        let mut guard = self.hacking.write().unwrap_or_else(|e| e.into_inner());
        if let Some(target_id) = guard.active_hacking_target_by_char.remove(&char_id) {
            let still_targeted = guard
                .active_hacking_target_by_char
                .values()
                .any(|&tid| tid == target_id);
            if !still_targeted {
                guard.hacking_states.remove(&target_id);
            }
        }
    }

    pub(crate) fn retain_ship_dbuffs(
        &self,
        now_unix: u64,
        mut keep_entry: impl FnMut(&ActiveDbuffEntry) -> bool,
    ) -> Vec<i64> {
        let mut guard = self.ship_dbuffs.write().unwrap_or_else(|e| e.into_inner());
        let mut affected = Vec::new();
        guard.retain(|&ship_id, entries| {
            let before = entries.len();
            entries.retain(|e| e.expires_at_unix > now_unix && keep_entry(e));
            if entries.len() != before {
                affected.push(ship_id);
            }
            !entries.is_empty()
        });
        affected.sort_unstable();
        affected.dedup();
        affected
    }

    /// Collects active `ship_dbuffs` for `ship_id` at `now_unix` (pruning expired entries) as
    /// [`eve_dogma::GangBurstEffect`]s.
    pub(crate) fn active_ship_dbuff_gang_bursts(
        &self,
        ship_id: i64,
        now_unix: u64,
    ) -> Vec<eve_dogma::GangBurstEffect> {
        self.with_ship_dbuffs_mut(|dbuffs| {
            let Some(entries) = dbuffs.get_mut(&ship_id) else {
                return Vec::new();
            };
            entries.retain(|e| e.expires_at_unix > now_unix);
            entries
                .iter()
                .map(|e| eve_dogma::GangBurstEffect {
                    source_item_id: e.source_module_id,
                    source_type_id: None,
                    dbuff_id: Some(e.dbuff_id),
                    value: e.value,
                    modifiers: Vec::new(),
                })
                .collect()
        })
    }
}

// ============================================================================
// 8. Cyno Portal Runtime State (`fitting_cyno_portal`)
// ============================================================================

/// An active cynosural field lit by a fleet member's module (`OnFleetJumpBeaconModuleChange`).
#[derive(Debug, Clone)]
pub(crate) struct FleetModuleBeacon {
    pub beacon_id: i64,
    pub char_id: i64,
    pub ship_id: i64,
    pub beacon_type_id: eve_sde::TypeId,
    pub solar_system_id: u32,
    pub position: glam::DVec3,
    pub expires_at_unix: u64,
}

/// An open jump portal (bridge) from a Titan / Black Ops / Rorqual to a fleet module beacon.
#[derive(Debug, Clone)]
pub(crate) struct ActiveJumpBridge {
    pub bridger_char_id: i64,
    pub bridger_ship_id: i64,
    pub portal_module_id: i64,
    pub portal_module_type_id: eve_sde::TypeId,
    pub origin_system_id: u32,
    pub beacon: FleetModuleBeacon,
    pub distance_ly: f64,
    pub expires_at_unix: u64,
    pub portal_ball_id: i64,
}

#[derive(Default)]
pub(crate) struct CynoPortalSlot {
    pub(crate) state: RwLock<CynoPortalState>,
}

#[derive(Default)]
pub(crate) struct CynoPortalState {
    pub(crate) beacons: HashMap<i64, FleetModuleBeacon>,
    pub(crate) destroyed_beacons: HashMap<i64, FleetModuleBeacon>,
    pub(crate) bridges: HashMap<i64, ActiveJumpBridge>,
    pub(crate) beacon_cycles: HashMap<i64, (u32, i64)>,
}

const CYNO_PORTAL_STATE_SLOT_KEY: &str = "fitting_cyno_portal_state";

pub(crate) fn init_cyno_portal_slot(db: &WorldRepository) -> Arc<CynoPortalSlot> {
    db.get_or_init_transient_runtime_slot(CYNO_PORTAL_STATE_SLOT_KEY, CynoPortalSlot::default)
}

// ============================================================================
// 9. Stargate Jump Test Hooks (`space_warp_jump`)
// ============================================================================

#[cfg(any(test, feature = "testkit"))]
pub type PreTakeBallHook = Box<
    dyn FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + 'static,
>;

#[cfg(any(test, feature = "testkit"))]
#[derive(Default)]
pub(crate) struct StargateJumpTestHooks {
    pub(crate) pre_take_ball: std::sync::Mutex<HashMap<i64, PreTakeBallHook>>,
    pub(crate) post_dest_spawn: std::sync::Mutex<HashMap<i64, PreTakeBallHook>>,
}

impl crate::router::ServerContext {
    /// Returns a shared handle to `fleet_extras` for sibling service-layer crates (`#1682`).
    #[inline]
    pub fn fleet_extras(
        &self,
    ) -> &std::sync::Arc<eve_db::lock_rank::RankedMutex<FleetExtrasState, { eve_db::lock_rank::RANK_LEAF }>>
    {
        &self.fleet_extras
    }

    /// Returns a shared handle to `social_extras` for sibling service-layer crates (`#1682`).
    #[inline]
    pub fn social_extras(
        &self,
    ) -> &std::sync::Arc<
        eve_db::lock_rank::RankedMutex<SocialExtrasState, { eve_db::lock_rank::RANK_LEAF }>,
    > {
        &self.social_extras
    }

    /// Invalidates cached fit state and pushes a fresh fit revision to listeners (`#1682`).
    #[inline]
    pub fn invalidate_and_push_ship_fit(&self, ship_id: i64) -> Option<eve_dogma::FitRev> {
        self.invalidate_and_push_fit(ship_id)
    }
}

// ============================================================================
// 10. Space Destiny UpdateState Rate-Limit & View-Outside Helpers (`space_destiny`)
// ============================================================================

/// Atomically takes any pending structure View Outside `SetState` target for `(session_id, char_id)`.
pub(crate) fn take_pending_structure_set_state(
    ctx: &crate::router::ServerContext,
    session_id: u64,
    char_id: i64,
) -> Option<i64> {
    ctx.take_pending_structure_view_outside_set_state(session_id, char_id)
}

/// Clears any per-session `beyonce.UpdateStateRequest` cooldown for `(session_id, char_id)` so a
/// lag-resync or re-attachment immediately delivers a fresh `SetState` snapshot (`#1169`).
pub(crate) fn reset_update_state_rate_limit(
    ctx: &crate::router::ServerContext,
    session_id: u64,
    char_id: i64,
) {
    ctx.systems.clear_explicit_update_state_guard(session_id, char_id);
    ctx.clear_pending_structure_view_outside_set_state(session_id, char_id);
}

// ============================================================================
// 11. Ship Fitting DNA Serialization Helpers (`inventory_fitting` / `fitting_saved_apply`)
// ============================================================================

/// Encodes a ship fitting into an EVE DNA fitting string (`INV-3`):
/// `<ship_type_id>:<type_id_1>;<qty_1>:<type_id_2>;<qty_2>:...::`
pub fn fitting_to_dna(ship_type_id: TypeId, items: &[(TypeId, i32)]) -> String {
    let mut counts: HashMap<TypeId, i32> = HashMap::new();
    let mut order: Vec<TypeId> = Vec::new();
    for &(type_id, qty) in items {
        if qty <= 0 {
            continue;
        }
        if !counts.contains_key(&type_id) {
            order.push(type_id);
        }
        *counts.entry(type_id).or_insert(0) += qty;
    }
    let mut out = format!("{ship_type_id}:");
    for type_id in order {
        let qty = counts[&type_id];
        out.push_str(&format!("{type_id};{qty}:"));
    }
    out.push(':');
    out
}

/// Encodes a `SavedFittingRecord` into an EVE DNA fitting string (`INV-3`).
pub fn saved_fitting_to_dna(fitting: &SavedFittingRecord) -> String {
    let items: Vec<(TypeId, i32)> = fitting.items.iter().map(|&(t, _, q)| (t, q)).collect();
    fitting_to_dna(fitting.ship_type_id, &items)
}

/// Decodes an EVE DNA fitting string into `(ship_type_id, Vec<(TypeId, i32)>)` (`INV-3`).
/// Supports standard format `<ship_type_id>:<type_id_1>;<qty_1>:<type_id_2>;<qty_2>:...::`
pub fn dna_to_fitting(dna: &str) -> Result<(TypeId, Vec<(TypeId, i32)>), String> {
    let trimmed = dna.trim();
    if trimmed.is_empty() {
        return Err("Empty DNA string".into());
    }
    let mut parts = trimmed.split(':');
    let ship_str = parts.next().ok_or("Missing ship type ID")?;
    let ship_type_id = ship_str
        .parse::<TypeId>()
        .map_err(|e| format!("Invalid ship type ID '{ship_str}': {e}"))?;

    let mut items = Vec::new();
    for part in parts {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        let (type_str, qty_str) = match token.split_once(';') {
            Some((t, q)) => (t.trim(), q.trim()),
            None => (token, "1"),
        };
        let type_id = type_str
            .parse::<TypeId>()
            .map_err(|e| format!("Invalid item type ID '{type_str}': {e}"))?;
        let qty = qty_str
            .parse::<i32>()
            .map_err(|e| format!("Invalid quantity '{qty_str}': {e}"))?;
        if qty > 0 {
            items.push((type_id, qty));
        }
    }
    Ok((ship_type_id, items))
}

// ============================================================================
// 12. Test-Only Mining Site Seeding Hook (`dispatch_test_helpers`, `#1681`)
// ============================================================================

#[cfg(any(test, feature = "testkit"))]
pub(crate) type SeedMiningSitesHook = for<'a> fn(
    &'a crate::router::ServerContext,
    u32,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>>;

#[cfg(any(test, feature = "testkit"))]
#[derive(Default)]
struct SeedMiningSitesTestHookSlot {
    hook: std::sync::OnceLock<SeedMiningSitesHook>,
}

#[cfg(any(test, feature = "testkit"))]
const SEED_MINING_SITES_TEST_HOOK_SLOT_KEY: &str = "router_seed_mining_sites_test_hook";

/// Registers the test-only `seed_system_mining_sites_from_sde` implementation for `db` (idempotent).
#[cfg(any(test, feature = "testkit"))]
pub(crate) fn register_seed_mining_sites_test_hook(
    db: &WorldRepository,
    hook: SeedMiningSitesHook,
) {
    let slot = db.get_or_init_transient_runtime_slot(
        SEED_MINING_SITES_TEST_HOOK_SLOT_KEY,
        SeedMiningSitesTestHookSlot::default,
    );
    let _ = slot.hook.set(hook);
}

/// Invokes the registered test-only `seed_system_mining_sites_from_sde` hook for `ctx`.
#[cfg(any(test, feature = "testkit"))]
pub(crate) async fn invoke_seed_mining_sites_test_hook(
    ctx: &crate::router::ServerContext,
    sys_id: u32,
) {
    let slot = ctx
        .db
        .get_transient_runtime_slot::<SeedMiningSitesTestHookSlot>(
            SEED_MINING_SITES_TEST_HOOK_SLOT_KEY,
        )
        .flatten()
        .expect("seed_system_mining_sites_from_sde test hook slot not initialized on WorldRepository");
    let hook = slot
        .hook
        .get()
        .copied()
        .expect("seed_system_mining_sites_from_sde test hook not registered");
    hook(ctx, sys_id).await;
}

// ============================================================================
// 13. Ship Self-Destruct Countdown State (`combat_crimewatch`, `#1682`)
// ============================================================================

/// Active per-ship self-destruct countdown metadata shared between `combat_crimewatch`
/// and runtime/test helpers without upward `platform -> world-sim` imports (`#1682`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelfDestructCountdown {
    pub ship_id: i64,
    pub char_id: i64,
    pub solar_system_id: u32,
    pub started_unix: u64,
    pub detonate_at_unix: u64,
}

// ============================================================================
// 14. Per-Connection XMPP Stream Auth State (`fleet_social_chat`, `#1682`)
// ============================================================================

/// Per-connection XMPP authentication & resource-bind identity tracked by the XMPP TCP loop (`#940`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XmppStreamAuth {
    pub user_id: Option<u64>,
    pub character_id: Option<i64>,
    pub bound_jid: Option<String>,
    pub sasl_authenticated: bool,
}
