//! `pve_exploration` — PvE Cosmic Combat Anomalies, Combat Signatures, DED Rated Complexes,
//! Escalations & Expeditions, and Wormhole Sleeper Combat Sites (`Phase 8: W-3 & W-4`).
//!
// parity: feat:pve.combat-anomalies, feat:pve.combat-signatures, feat:pve.ded-complexes
// parity: feat:pve.escalations, feat:pve.expeditions, feat:pve.wormhole-sites

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::pve_hacking_sites::handle_pve_hacking;
pub use eve_db::{
    is_lifetime_expired, DungeonInstanceId, DungeonTemplateId, EscalationInstanceId,
    ExplorationSiteId,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{SolarSystemId, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub type CharacterId = i64;
pub type ItemId = i64;

/// Canonical string identifier for a persisted `PveSiteInstance` (`"PVE-ANOM-..."`, `"DED-..."`,
/// `"EXP-..."`, etc.). Distinct from `DungeonTemplateId` and `DungeonInstanceId`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExplorationSiteKey(pub String);

/// Borrowed canonical `PveSiteInstance` string key (`&str`) preventing accidental confusion with
/// numeric/stringified `DungeonTemplateId`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExplorationSiteKeyRef<'a>(pub &'a str);

impl<'a> ExplorationSiteKeyRef<'a> {
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

mod tuple_map_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<S, K1, K2, V>(
        map: &BTreeMap<(K1, K2), V>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K1: Serialize + Copy,
        K2: Serialize + Copy,
        V: Serialize,
    {
        let entries: Vec<((K1, K2), &V)> = map.iter().map(|(&(k1, k2), v)| ((k1, k2), v)).collect();
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D, K1, K2, V>(deserializer: D) -> Result<BTreeMap<(K1, K2), V>, D::Error>
    where
        D: Deserializer<'de>,
        K1: Deserialize<'de> + Ord,
        K2: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
    {
        let entries: Vec<((K1, K2), V)> = Vec::deserialize(deserializer)?;
        Ok(entries.into_iter().collect())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PveSiteInstance {
    pub site_id: String,
    pub dungeon_id: u32,
    pub dungeon_name: String,
    pub solar_system_id: SolarSystemId,
    pub site_category: String,
    pub ded_rating: Option<u8>,
    pub wormhole_class: Option<u8>,
    pub position: [f64; 3],
    pub probe_required: bool,
    pub signal_strength: f64,
    pub current_room: u8,
    pub total_rooms: u8,
    pub current_wave: u8,
    pub total_waves: u8,
    pub active_npc_ball_ids: Vec<i64>,
    pub hackable_can_ids: Vec<ItemId>,
    pub npc_guards_spawned: bool,
    pub ghost_timer_started_at: Option<u64>,
    pub ghost_detonate_after_sec: u64,
    pub ghost_detonated: bool,
    pub sleeper_rift_stabilized: bool,
    pub sleeper_sentry_disabled: bool,
    pub sleeper_gas_cloud_active: bool,
    pub cleared: bool,
    #[serde(default)]
    pub created_unix: u64,
    #[serde(default)]
    pub lifetime_seconds: u64,
    #[serde(default)]
    pub expedition_instance_id: Option<i64>,
    /// In-space acceleration gate ball for DED complexes (`keeper.ActivateAccelerationGate(gate_item_id)`).
    #[serde(default)]
    pub gate_ball_id: Option<i64>,
    #[serde(default)]
    pub activated_at_downtime: Option<u64>,
    #[serde(default)]
    pub dread_escalation_triggers: u8,
    #[serde(default)]
    pub carrier_escalation_triggers: u8,
    #[serde(default)]
    pub active_escalation_capitals: Vec<crate::services::wormhole_pve_escalations::ActiveCapitalEscalationEntry>,
    #[serde(default)]
    pub is_shattered_resource_site: bool,
    #[serde(default)]
    pub delayed_wave_triggered: bool,
    #[serde(default)]
    pub relay_spawned: bool,
}

/// Typed exploration site classification avoiding ad-hoc ID-prefix sniffing (`PVE-155`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PveSiteKind {
    CombatAnomaly,
    CombatSignature,
    DedComplex,
    Deadspace,
    Data,
    Relic,
    Ghost,
    SleeperCache,
    WormholeCombat,
    ShatteredDebris,
    Expedition,
    Other,
}

impl PveSiteInstance {
    pub fn canonical_key(&self) -> ExplorationSiteKeyRef<'_> {
        ExplorationSiteKeyRef(&self.site_id)
    }

    pub const fn template_id(&self) -> DungeonTemplateId {
        DungeonTemplateId::new(self.dungeon_id)
    }

    pub fn site_kind(&self) -> PveSiteKind {
        match self.site_category.as_str() {
            "CombatAnomaly" | "Combat" => PveSiteKind::CombatAnomaly,
            "CombatSignature" => PveSiteKind::CombatSignature,
            "DED" | "DEDComplex" => PveSiteKind::DedComplex,
            "Deadspace" => PveSiteKind::Deadspace,
            "Data" => PveSiteKind::Data,
            "Relic" => PveSiteKind::Relic,
            "Ghost" => PveSiteKind::Ghost,
            "SleeperCache" => PveSiteKind::SleeperCache,
            "WormholeCombat" => PveSiteKind::WormholeCombat,
            "ShatteredDebris" => PveSiteKind::ShatteredDebris,
            "Expedition" => PveSiteKind::Expedition,
            _ => PveSiteKind::Other,
        }
    }
}

pub use crate::services::pve_expeditions::EscalatingPathEntry;
pub use crate::services::pve_sleeper_caches::{
    sleeper_cache_ship_restrictions, sleeper_cache_tier_for_dungeon,
    validate_sleeper_cache_passage, SleeperCacheTier,
};

/// Typed hacking target classification persisted alongside `hacking_games` (`PVE-147`, `PVE-189`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HackingTargetKind {
    ExplorationContainer,
    SeasonalRelay,
    HomefrontStructure,
    DungeonObject { instance_id: i64 },
    UpwellStructure,
}

impl HackingTargetKind {
    /// Centralized compatibility classifier used only for legacy persisted/test entries
    /// created before `hacking_target_kinds` was populated.
    pub fn from_legacy_site_id(site_id: &str) -> Self {
        if site_id.starts_with("HOMEFRONT_") {
            Self::HomefrontStructure
        } else if site_id.starts_with("STRUCTURE_") {
            Self::UpwellStructure
        } else if let Some(rest) = site_id.strip_prefix("DUNGEON_") {
            let inst_id = rest
                .split('_')
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            Self::DungeonObject {
                instance_id: inst_id,
            }
        } else if site_id.starts_with("SHK-") {
            Self::SeasonalRelay
        } else {
            Self::ExplorationContainer
        }
    }
}

/// Typed hacking session status replacing scattered `"InProgress"` / `"Won"` / `"Failed"` checks (`PVE-147`, `PVE-189`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HackingGameStatus {
    InProgress,
    Won,
    Failed,
}

impl HackingGameStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InProgress => "InProgress",
            Self::Won => "Won",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HackingNodeKind {
    Empty,
    SystemCore,
    Firewall,
    Antivirus,
    RestorationNode,
    VirusSuppressor,
    UtilitySubsystem,
    DataCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HackingUtilityKind {
    SelfRepair = 1,
    KernelRot = 2,
    PolymorphicShield = 3,
    SecondaryVector = 4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HackingTileState {
    pub tile_index: u32,
    pub revealed: bool,
    pub blocked_by_defensive: bool,
    pub kind: HackingNodeKind,
    pub coherence: i32,
    pub strength: i32,
    pub utility_drop: Option<HackingUtilityKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HackingGameSession {
    pub game_id: i64,
    pub character_id: CharacterId,
    pub solar_system_id: SolarSystemId,
    pub container_id: ItemId,
    pub site_id: String,
    pub is_relic: bool,
    pub is_ghost_site: bool,
    pub is_sleeper_cache_puzzle: bool,
    pub virus_coherence: i32,
    pub max_virus_coherence: i32,
    pub base_virus_strength: i32,
    pub polymorphic_shield_charges: u8,
    pub secondary_vector_target: Option<(u32, u8)>,
    pub utilities: Vec<Option<HackingUtilityKind>>,
    pub tiles: Vec<HackingTileState>,
    pub status: String,
}

impl HackingGameSession {
    pub fn game_status(&self) -> HackingGameStatus {
        match self.status.as_str() {
            "Won" => HackingGameStatus::Won,
            "Failed" => HackingGameStatus::Failed,
            _ => HackingGameStatus::InProgress,
        }
    }

    pub fn is_in_progress(&self, allow_legacy_active: bool) -> bool {
        self.status == HackingGameStatus::InProgress.as_str()
            || (allow_legacy_active && self.status == "active")
    }

    pub fn set_status(&mut self, status: HackingGameStatus) {
        self.status = status.as_str().to_string();
    }

    pub fn target_kind(&self, reg: &PveExplorationRegistry) -> HackingTargetKind {
        reg.hacking_target_kinds
            .get(&(self.character_id, self.container_id))
            .copied()
            .unwrap_or_else(|| HackingTargetKind::from_legacy_site_id(&self.site_id))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpewedLootCan {
    pub can_item_id: ItemId,
    pub parent_container_id: ItemId,
    pub solar_system_id: SolarSystemId,
    pub position: [f64; 3],
    pub loot_type_id: TypeId,
    pub loot_quantity: i64,
    pub spawned_at_sec: u64,
    pub despawn_at_sec: u64,
    pub scooped: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct PveExplorationRegistry {
    #[serde(skip)]
    pub db_weak: eve_db::WeakWorldRepository,
    #[serde(skip)]
    pub current_now_sec: u64,
    pub seeded_systems: BTreeMap<SolarSystemId, bool>,
    pub sites_by_system: BTreeMap<SolarSystemId, Vec<PveSiteInstance>>,
    pub escalations_by_char: BTreeMap<CharacterId, Vec<EscalatingPathEntry>>,
    #[serde(default, with = "tuple_map_serde")]
    pub hacking_games: BTreeMap<(CharacterId, ItemId), HackingGameSession>,
    #[serde(default, with = "tuple_map_serde")]
    pub hacking_target_kinds: BTreeMap<(CharacterId, ItemId), HackingTargetKind>,
    pub spewed_cans: BTreeMap<ItemId, SpewedLootCan>,
    #[serde(default)]
    pub hacked_containers: BTreeSet<(SolarSystemId, ItemId)>,
    #[serde(default, with = "tuple_map_serde")]
    pub failure_counts: BTreeMap<(SolarSystemId, ItemId), u8>,
    #[serde(default, with = "tuple_map_serde")]
    pub self_repair_turns: BTreeMap<(CharacterId, ItemId), u8>,
    #[serde(default, with = "tuple_map_serde")]
    pub structure_char_failures: BTreeMap<(CharacterId, ItemId), u8>,
    pub sim_clock_sec: u64,
    pub next_id_seq: i64,
    #[serde(default)]
    pub downtime_counter: u64,
    #[serde(default)]
    pub active_relays: BTreeMap<i64, crate::services::wormhole_pve_escalations::DecloakedRelayInfo>,
    #[serde(default)]
    pub sentry_last_fire_unix: BTreeMap<i64, f64>,
    #[serde(default)]
    pub sentry_last_fire_sim_s: BTreeMap<i64, f64>,
    /// Persistent monotonic entity IDs keyed by canonical `site_id` (`snap.alloc_entity_id()`, `PVE-213`).
    #[serde(default)]
    pub site_instance_ids: BTreeMap<String, ExplorationSiteId>,
}

impl PveExplorationRegistry {
    /// Returns the persisted typed [`ExplorationSiteId`] for `site`, falling back only for
    /// legacy pre-migration snapshots that predate `site_instance_ids`.
    pub fn exploration_site_id(&self, site: &PveSiteInstance) -> ExplorationSiteId {
        self.site_instance_ids.get(&site.site_id).copied().unwrap_or_else(|| {
            ExplorationSiteId::new(crate::services::pve_dungeon_cache::registry_instance_id(
                &site.site_id,
            ))
        })
    }

    /// Records the allocated [`ExplorationSiteId`] for canonical `site_id`.
    pub fn assign_site_instance_id(&mut self, site_id: &str, id: ExplorationSiteId) {
        self.site_instance_ids.insert(site_id.to_string(), id);
    }
}
pub type HackingSiteRegistry = PveExplorationRegistry;
pub const PVE_EXPLORATION_NOTE_ID: i64 = -8_200_000_000_000;

pub fn db_pve_key(db: &std::sync::Arc<eve_db::WorldRepository>) -> usize {
    db.identity_ptr()
}

pub fn ctx_pve_key(ctx: &ServerContext) -> usize {
    db_pve_key(&ctx.db)
}

const PVE_EXPLORATION_REG_CACHE_SLOT_KEY: &str = "pve_exploration_registry_read_cache";

struct CachedExplorationReg {
    raw_json: String,
    reg: std::sync::Arc<PveExplorationRegistry>,
}

struct ExplorationRegCacheSlot {
    cached: std::sync::Mutex<Option<CachedExplorationReg>>,
    #[cfg(test)]
    deser_count: std::sync::atomic::AtomicU64,
}

impl ExplorationRegCacheSlot {
    fn new() -> Self {
        Self {
            cached: std::sync::Mutex::new(None),
            #[cfg(test)]
            deser_count: std::sync::atomic::AtomicU64::new(0),
        }
    }
}

fn exploration_reg_cache_slot(
    db: &eve_db::WorldRepository,
) -> std::sync::Arc<ExplorationRegCacheSlot> {
    db.get_or_init_transient_runtime_slot(
        PVE_EXPLORATION_REG_CACHE_SLOT_KEY,
        ExplorationRegCacheSlot::new,
    )
}

#[cfg(test)]
pub(crate) fn pve_exploration_reg_deser_count(db: &eve_db::WorldRepository) -> u64 {
    exploration_reg_cache_slot(db)
        .deser_count
        .load(std::sync::atomic::Ordering::Relaxed)
}

fn store_cached_exploration_reg(
    slot: &ExplorationRegCacheSlot,
    raw_json: String,
    reg: std::sync::Arc<PveExplorationRegistry>,
) {
    let mut guard = slot.cached.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(CachedExplorationReg { raw_json, reg });
}

fn load_cached_exploration_reg_for_read(
    note: Option<&eve_db::OwnerNoteRecord>,
    db: &eve_db::WorldRepository,
    now_unix: u64,
) -> std::sync::Arc<PveExplorationRegistry> {
    let Some(n) = note else {
        let mut reg = PveExplorationRegistry::default();
        reg.db_weak = db.downgrade();
        reg.current_now_sec = now_unix;
        return std::sync::Arc::new(reg);
    };
    let slot = exploration_reg_cache_slot(db);
    let hit = {
        let guard = slot.cached.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|c| {
            (c.raw_json == n.note).then(|| std::sync::Arc::clone(&c.reg))
        })
    };
    if let Some(arc) = hit {
        if arc.current_now_sec == now_unix {
            return arc;
        }
        let mut updated = (*arc).clone();
        updated.db_weak = db.downgrade();
        updated.current_now_sec = now_unix;
        let updated_arc = std::sync::Arc::new(updated);
        store_cached_exploration_reg(&slot, n.note.clone(), std::sync::Arc::clone(&updated_arc));
        return updated_arc;
    }
    #[cfg(test)]
    slot.deser_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut parsed = serde_json::from_str::<PveExplorationRegistry>(&n.note).unwrap_or_default();
    parsed.db_weak = db.downgrade();
    parsed.current_now_sec = now_unix;
    let arc = std::sync::Arc::new(parsed);
    store_cached_exploration_reg(&slot, n.note.clone(), std::sync::Arc::clone(&arc));
    arc
}

fn load_cached_exploration_reg_for_write(
    note: Option<&eve_db::OwnerNoteRecord>,
    db: &std::sync::Arc<eve_db::WorldRepository>,
    now_unix: u64,
) -> (PveExplorationRegistry, String) {
    let Some(n) = note else {
        let mut reg = PveExplorationRegistry::default();
        reg.db_weak = db.downgrade();
        reg.current_now_sec = now_unix;
        return (reg, String::new());
    };
    let slot = exploration_reg_cache_slot(db);
    let hit = {
        let guard = slot.cached.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().and_then(|c| {
            (c.raw_json == n.note).then(|| (*c.reg).clone())
        })
    };
    let mut reg = match hit {
        Some(cached) => cached,
        None => {
            #[cfg(test)]
            slot.deser_count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match serde_json::from_str::<PveExplorationRegistry>(&n.note) {
                Ok(parsed) => parsed,
                Err(_) => {
                    let mut fallback = PveExplorationRegistry::default();
                    fallback.db_weak = db.downgrade();
                    fallback.current_now_sec = now_unix;
                    return (fallback, String::new());
                }
            }
        }
    };
    reg.db_weak = db.downgrade();
    reg.current_now_sec = now_unix;
    (reg, n.note.clone())
}

fn build_pve_exploration_note_if_changed(
    reg: &PveExplorationRegistry,
    orig_json: &str,
) -> Option<eve_db::OwnerNoteRecord> {
    let new_json = serde_json::to_string(reg).ok()?;
    if new_json == orig_json {
        return None;
    }
    Some(eve_db::OwnerNoteRecord {
        note_id: PVE_EXPLORATION_NOTE_ID,
        character_id: -82,
        item_id: 0,
        label: "pve_exploration_registry".into(),
        note: new_json,
        timestamp_unix: reg.sim_clock_sec,
    })
}

pub fn with_pve_exploration_reg_db<R>(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    now_unix: u64,
    f: impl FnOnce(&mut PveExplorationRegistry) -> R,
) -> R {
    let mut cache_update: Option<(String, PveExplorationRegistry)> = None;
    let out = db.with_mut_snapshot(|snap| {
        let (mut reg, orig_json) = load_cached_exploration_reg_for_write(
            snap.owner_notes.get(&PVE_EXPLORATION_NOTE_ID),
            db,
            now_unix,
        );
        let out = f(&mut reg);
        if let Some(updated_note) = build_pve_exploration_note_if_changed(&reg, &orig_json) {
            let new_json = updated_note.note.clone();
            snap.owner_notes.insert(PVE_EXPLORATION_NOTE_ID, updated_note);
            cache_update = Some((new_json, reg));
        }
        out
    });
    if let Some((raw_json, reg)) = cache_update {
        let slot = exploration_reg_cache_slot(db);
        store_cached_exploration_reg(&slot, raw_json, std::sync::Arc::new(reg));
    }
    out
}

pub fn with_pve_exploration_reg_snap_db<R>(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    now_unix: u64,
    f: impl FnOnce(&mut PveExplorationRegistry, &mut eve_db::WorldStateSnapshot) -> R,
) -> R {
    let mut cache_update: Option<(String, PveExplorationRegistry)> = None;
    let out = db.with_mut_snapshot(|snap| {
        let (mut reg, orig_json) = load_cached_exploration_reg_for_write(
            snap.owner_notes.get(&PVE_EXPLORATION_NOTE_ID),
            db,
            now_unix,
        );
        let out = f(&mut reg, snap);
        if let Some(updated_note) = build_pve_exploration_note_if_changed(&reg, &orig_json) {
            let new_json = updated_note.note.clone();
            snap.owner_notes.insert(PVE_EXPLORATION_NOTE_ID, updated_note);
            cache_update = Some((new_json, reg));
        }
        out
    });
    if let Some((raw_json, reg)) = cache_update {
        let slot = exploration_reg_cache_slot(db);
        store_cached_exploration_reg(&slot, raw_json, std::sync::Arc::new(reg));
    }
    out
}

pub fn try_with_pve_exploration_reg_db<R, E>(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    now_unix: u64,
    f: impl FnOnce(&mut PveExplorationRegistry) -> Result<R, E>,
) -> Result<R, E>
where
    E: eve_db::FromWalError,
{
    let mut cache_update: Option<(String, PveExplorationRegistry)> = None;
    let res = db.try_with_mut_snapshot(|snap| {
        let (mut reg, orig_json) = load_cached_exploration_reg_for_write(
            snap.owner_notes.get(&PVE_EXPLORATION_NOTE_ID),
            db,
            now_unix,
        );
        let out = f(&mut reg)?;
        if let Some(updated_note) = build_pve_exploration_note_if_changed(&reg, &orig_json) {
            let new_json = updated_note.note.clone();
            snap.owner_notes.insert(PVE_EXPLORATION_NOTE_ID, updated_note);
            cache_update = Some((new_json, reg));
        }
        Ok(out)
    });
    if res.is_ok() {
        if let Some((raw_json, reg)) = cache_update {
            let slot = exploration_reg_cache_slot(db);
            store_cached_exploration_reg(&slot, raw_json, std::sync::Arc::new(reg));
        }
    }
    res
}

pub fn try_with_pve_exploration_reg_snap<R, E>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut PveExplorationRegistry, &mut eve_db::WorldStateSnapshot) -> Result<R, E>,
) -> Result<R, E>
where
    E: eve_db::FromWalError,
{
    let now_unix = ctx.now_unix();
    let mut cache_update: Option<(String, PveExplorationRegistry)> = None;
    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let (mut reg, orig_json) = load_cached_exploration_reg_for_write(
            snap.owner_notes.get(&PVE_EXPLORATION_NOTE_ID),
            &ctx.db,
            now_unix,
        );
        let out = f(&mut reg, snap)?;
        if let Some(updated_note) = build_pve_exploration_note_if_changed(&reg, &orig_json) {
            let new_json = updated_note.note.clone();
            snap.owner_notes.insert(PVE_EXPLORATION_NOTE_ID, updated_note);
            cache_update = Some((new_json, reg));
        }
        Ok(out)
    });
    if res.is_ok() {
        if let Some((raw_json, reg)) = cache_update {
            let slot = exploration_reg_cache_slot(&ctx.db);
            store_cached_exploration_reg(&slot, raw_json, std::sync::Arc::new(reg));
        }
    }
    res
}

/// Reads `PveExplorationRegistry` cleanly from a DB snapshot without ever mutating `owner_notes`,
/// backed by a snapshot-verified deserialization cache to avoid redundant full-blob JSON parses (`PVE-066`).
pub fn read_pve_exploration_reg_db<R>(
    db: &eve_db::WorldRepository,
    now_unix: u64,
    f: impl FnOnce(&PveExplorationRegistry) -> R,
) -> R {
    let reg = db.with_snapshot(|snap| {
        load_cached_exploration_reg_for_read(
            snap.owner_notes.get(&PVE_EXPLORATION_NOTE_ID),
            db,
            now_unix,
        )
    });
    f(&reg)
}

pub fn read_pve_exploration_reg<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&PveExplorationRegistry) -> R,
) -> R {
    read_pve_exploration_reg_db(&ctx.db, ctx.now_unix(), f)
}

pub fn with_pve_exploration_reg<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut PveExplorationRegistry) -> R,
) -> R {
    with_pve_exploration_reg_db(&ctx.db, ctx.now_unix(), f)
}

pub fn try_with_pve_exploration_reg<R, E>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut PveExplorationRegistry) -> Result<R, E>,
) -> Result<R, E>
where
    E: eve_db::FromWalError,
{
    try_with_pve_exploration_reg_db(&ctx.db, ctx.now_unix(), f)
}

/// Single canonical expiration rule for `PveSiteInstance`: checks both its own finite positive
/// lifetime (`is_lifetime_expired`) and any linked escalation expiration in `reg`.
pub fn is_site_expired_in_reg(
    reg: &PveExplorationRegistry,
    site: &PveSiteInstance,
    now: u64,
) -> bool {
    is_lifetime_expired(site.created_unix, site.lifetime_seconds, now)
        || site.expedition_instance_id.is_some_and(|inst_id| {
            crate::services::pve_expeditions::linked_escalation_is_expired(reg, inst_id, now)
        })
}

pub(crate) struct ExpiredSitePruneResult {
    pub(crate) site_id: String,
    pub(crate) solar_system_id: SolarSystemId,
    pub(crate) drained_balls: Vec<(SolarSystemId, Vec<i64>)>,
    pub(crate) drained_can_ids: Vec<i64>,
    pub(crate) escalation_cleanup: crate::services::pve_expeditions::PrunedEscalationsCleanup,
}

/// Removes active hacking sessions, spewed loot cans, and failure/hacked markers tied to `can_ids`.
pub(crate) fn cleanup_hacking_state_for_cans_in_reg(
    reg: &mut PveExplorationRegistry,
    solar_system_id: SolarSystemId,
    can_ids: &[i64],
) {
    if can_ids.is_empty() {
        return;
    }
    reg.spewed_cans
        .retain(|_, c| !can_ids.contains(&c.parent_container_id));
    let doomed_games: Vec<(i64, i64)> = reg
        .hacking_games
        .iter()
        .filter_map(|(&k, g)| can_ids.contains(&g.container_id).then_some(k))
        .collect();
    for k in doomed_games {
        reg.hacking_games.remove(&k);
        reg.hacking_target_kinds.remove(&k);
        reg.self_repair_turns.remove(&k);
    }
    for &cid in can_ids {
        reg.hacked_containers.remove(&(solar_system_id, cid));
        reg.failure_counts.remove(&(solar_system_id, cid));
    }
}

/// Removes persisted container inventory items, contained loot, and `item_positions` for `can_ids`.
pub(crate) fn remove_hackable_cans_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    can_ids: &[i64],
) {
    for &cid in can_ids {
        let mut ids_to_remove: Vec<ItemId> = snap.items.ids_in_location(cid).collect();
        if snap.items.contains_key(&cid) && !ids_to_remove.contains(&cid) {
            ids_to_remove.push(cid);
        }
        for id in ids_to_remove {
            let _ = snap.remove_system_cleanup_item(id);
        }
        snap.item_positions.remove(&cid);
    }
}

/// Marks an expired site cleared, drains its NPC and container balls, and prunes any expired linked escalation.
pub(crate) fn expire_and_prune_site_in_reg(
    reg: &mut PveExplorationRegistry,
    solar_system_id: SolarSystemId,
    target_site_id: &str,
    now: u64,
) -> Option<ExpiredSitePruneResult> {
    let should_prune = reg
        .sites_by_system
        .get(&solar_system_id)
        .and_then(|sites| find_site_by_canonical_id(sites, target_site_id))
        .is_some_and(|site| !site.cleared && is_site_expired_in_reg(reg, site, now));
    if !should_prune {
        return None;
    }
    let (exp_inst_id, drained_can_ids, drained_balls) = {
        let sites = reg.sites_by_system.get_mut(&solar_system_id)?;
        let site = find_site_by_canonical_id_mut(sites, target_site_id)?;
        let exp_inst_id = site.expedition_instance_id;
        site.cleared = true;
        let can_ids: Vec<i64> = site.hackable_can_ids.drain(..).collect();
        let mut balls: Vec<i64> = site.active_npc_ball_ids.drain(..).collect();
        balls.extend(can_ids.iter().copied());
        let drained = if balls.is_empty() {
            Vec::new()
        } else {
            vec![(solar_system_id, balls)]
        };
        (exp_inst_id, can_ids, drained)
    };
    cleanup_hacking_state_for_cans_in_reg(reg, solar_system_id, &drained_can_ids);
    let escalation_cleanup = exp_inst_id
        .map(|inst_id| {
            crate::services::pve_expeditions::prune_expired_escalation_for_instance_in_reg(
                reg, inst_id, now,
            )
        })
        .unwrap_or_default();
    Some(ExpiredSitePruneResult {
        site_id: target_site_id.to_string(),
        solar_system_id,
        drained_balls,
        drained_can_ids,
        escalation_cleanup,
    })
}

fn apply_expired_site_prune_in_db(
    db: &eve_db::WorldRepository,
    pruned: ExpiredSitePruneResult,
) -> (
    Vec<(
        crate::services::pve_expeditions::CharacterId,
        Vec<EscalatingPathEntry>,
    )>,
    Vec<(SolarSystemId, Vec<i64>)>,
) {
    let expired_chars: Vec<(
        crate::services::pve_expeditions::CharacterId,
        Vec<EscalatingPathEntry>,
    )> = pruned
        .escalation_cleanup
        .expired_by_char
        .iter()
        .map(|(cid, entries, _)| (*cid, entries.clone()))
        .collect();
    db.with_mut_snapshot(|snap| {
        if let Some(anoms) = snap.cosmic_anomalies.get_mut(&pruned.solar_system_id) {
            for a in anoms
                .iter_mut()
                .filter(|a| a.anomaly_id == pruned.site_id && !a.cleared)
            {
                a.cleared = true;
            }
        }
        if let Some(sigs) = snap.cosmic_signatures.get_mut(&pruned.solar_system_id) {
            for s in sigs
                .iter_mut()
                .filter(|s| s.signature_id == pruned.site_id && !s.collapsed)
            {
                s.collapsed = true;
            }
        }
        remove_hackable_cans_in_snap(snap, &pruned.drained_can_ids);
    });
    let combined = crate::services::pve_expeditions::merge_despawn_ball_batches(
        pruned.escalation_cleanup.site_npc_batches,
        pruned.drained_balls,
    );
    let removed_balls = crate::services::pve_expeditions::despawn_expired_escalations_in_db(
        db,
        &pruned.escalation_cleanup.expired_by_char,
        combined,
    );
    (expired_chars, removed_balls)
}

pub(crate) async fn finalize_expired_site_prune_core(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    pruned: ExpiredSitePruneResult,
) -> Vec<(
    crate::services::pve_expeditions::CharacterId,
    Vec<EscalatingPathEntry>,
)> {
    let (expired_chars, removed_balls) = apply_expired_site_prune_in_db(db, pruned);
    if !removed_balls.is_empty() {
        crate::services::pve_expeditions::despawn_escalation_balls_in_loaded_systems(
            systems,
            removed_balls,
        )
        .await;
    }
    expired_chars
}

pub(crate) fn finalize_expired_site_prune_sync(
    ctx: &ServerContext,
    pruned: ExpiredSitePruneResult,
) -> Vec<(
    crate::services::pve_expeditions::CharacterId,
    Vec<EscalatingPathEntry>,
)> {
    let (expired_chars, removed_balls) = apply_expired_site_prune_in_db(&ctx.db, pruned);
    for (sys_id, bids) in removed_balls {
        if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
            for bid in bids {
                sys_handle.try_remove_ball(bid);
            }
        }
    }
    expired_chars
}

/// Persists expired-site pruning, despawns live balls, emits escalation change notices, and returns `SiteExpired`.
pub(crate) async fn reject_expired_site_prune(
    ctx: &ServerContext,
    pruned: ExpiredSitePruneResult,
) -> BridgeRpcError {
    let expired_sid = pruned.site_id.clone();
    let expired_chars = finalize_expired_site_prune_core(&ctx.db, &ctx.systems, pruned).await;
    crate::services::pve_expeditions::emit_pruned_escalation_notifications(ctx, &expired_chars);
    pve_custom_info_err(PveRpcErrorCode::SiteExpired, format!("PvE site {expired_sid} has expired"))
}

/// Looks up an active (`!cleared && !is_site_expired_in_reg`) site strictly by canonical
/// `ExplorationSiteKeyRef` (`s.site_id`). Never falls back to expired/cleared sites or matching
/// `dungeon_id` (`#1495`).
pub(crate) fn find_site_by_canonical_key_in_reg<'a>(
    reg: &PveExplorationRegistry,
    sites: &'a [PveSiteInstance],
    key: ExplorationSiteKeyRef<'_>,
    now: u64,
) -> Option<&'a PveSiteInstance> {
    sites
        .iter()
        .find(|s| !s.cleared && !is_site_expired_in_reg(reg, s, now) && s.canonical_key() == key)
}

/// Read-only / lifecycle metadata lookup preferring active -> uncleared -> cleared sites strictly
/// by canonical `ExplorationSiteKeyRef` (`s.site_id`). Never falls back to `dungeon_id` (`#1495`).
pub(crate) fn find_site_by_canonical_key_any_state_in_reg<'a>(
    reg: &PveExplorationRegistry,
    sites: &'a [PveSiteInstance],
    key: ExplorationSiteKeyRef<'_>,
    now: u64,
) -> Option<&'a PveSiteInstance> {
    find_site_by_canonical_key_in_reg(reg, sites, key, now)
        .or_else(|| sites.iter().find(|s| !s.cleared && s.canonical_key() == key))
        .or_else(|| sites.iter().find(|s| s.canonical_key() == key))
}

/// Looks up an active (uncleared, non-expired) exploration site strictly by `ExplorationSiteId`.
#[cfg(test)]
pub(crate) fn find_active_site_by_id_in_reg<'a>(
    reg: &PveExplorationRegistry,
    sites: &'a [PveSiteInstance],
    site_id: ExplorationSiteId,
    now: u64,
) -> Option<&'a PveSiteInstance> {
    sites.iter().find(|s| {
        !s.cleared && !is_site_expired_in_reg(reg, s, now) && reg.exploration_site_id(s) == site_id
    })
}

/// Looks up an active (uncleared, non-expired) exploration site strictly by `DungeonTemplateId`.
#[cfg(test)]
pub(crate) fn find_active_site_by_dungeon_template_in_reg<'a>(
    reg: &PveExplorationRegistry,
    sites: &'a [PveSiteInstance],
    dungeon_id: DungeonTemplateId,
    now: u64,
) -> Option<&'a PveSiteInstance> {
    sites.iter().find(|s| {
        !s.cleared && !is_site_expired_in_reg(reg, s, now) && s.template_id() == dungeon_id
    })
}

fn find_site_index_by_canonical_id(sites: &[PveSiteInstance], site_id: &str) -> Option<usize> {
    sites
        .iter()
        .position(|s| !s.cleared && s.site_id == site_id)
        .or_else(|| sites.iter().position(|s| s.site_id == site_id))
}

/// Matches strictly by canonical `site_id`, preferring uncleared entries over cleared ones.
pub(crate) fn find_site_by_canonical_id<'a>(
    sites: &'a [PveSiteInstance],
    site_id: &str,
) -> Option<&'a PveSiteInstance> {
    find_site_index_by_canonical_id(sites, site_id).map(|idx| &sites[idx])
}

/// Matches strictly by canonical `site_id`, preferring uncleared entries over cleared ones.
pub(crate) fn find_site_by_canonical_id_mut<'a>(
    sites: &'a mut [PveSiteInstance],
    site_id: &str,
) -> Option<&'a mut PveSiteInstance> {
    find_site_index_by_canonical_id(sites, site_id).map(|idx| &mut sites[idx])
}

pub fn next_pve_seq(reg: &mut PveExplorationRegistry) -> i64 {
    reg.next_id_seq += 1;
    reg.next_id_seq
}

pub fn now_sec(reg: &PveExplorationRegistry) -> u64 {
    let base = if reg.current_now_sec > 0 {
        reg.current_now_sec
    } else {
        1_775_000_000
    };
    base.max(reg.sim_clock_sec)
}

pub fn advance_pve_exploration_clock(ctx: &ServerContext, delta_sec: u64) {
    let cur_now = ctx.now_unix();
    with_pve_exploration_reg(ctx, |reg| {
        if reg.sim_clock_sec < cur_now {
            reg.sim_clock_sec = cur_now;
        }
        reg.sim_clock_sec += delta_sec;
    });
}

// parity: feat:pve.wormhole-sites
pub fn wormhole_class_for_system(solar_system_id: SolarSystemId) -> Option<u8> {
    let wh_c = crate::services::wormhole_lifecycle_ops::system_wormhole_profile(solar_system_id).0;
    match wh_c {
        1..=6 | 12..=18 => Some(wh_c),
        _ => None,
    }
}

pub use crate::services::pve_exploration_seeding::{
    anomaly_dungeons_for_system, build_wave_npc_balls, build_wave_npc_balls_in_snap,
    ded_complex_for_rating, ensure_system_pve_sites_seeded, pirate_faction_for_system,
    PirateFaction,
};
pub use crate::services::pve_exploration_sites::{
    advance_site_wave_or_complete, ded_ship_restriction_for_rating,
    handle_pve_site_npc_destruction, handle_pve_site_npc_destruction_core,
    notify_pve_destruction_events, pve_site_category_and_dungeon_id,
};
pub use crate::services::wormhole_pve_escalations::{
    drop_site_loot_into_space, drop_site_loot_into_space_core,
};

/// Typed player-facing RPC error codes shared across PvE exploration, expedition, dungeon-cache,
/// hacking, and incursion services (`PVE-084`, `PVE-085`, `#1538`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PveRpcErrorCode {
    AnomalyNotFound,
    CannotHackOwnStructure,
    CannotHackWhileCloaked,
    DestinyCommandFailed,
    DungeonNotFound,
    GateNotEntered,
    GateOutOfRange,
    HackingGameAlreadyFinished,
    HackingGameAlreadyInProgress,
    IncursionEnded,
    IncursionNotFound,
    IncursionSiteNotFound,
    IncursionSiteNpcsRemaining,
    IncursionSystemNotLoaded,
    InvalidArgument,
    InvalidArguments,
    InvalidConstellation,
    InvalidCoordinates,
    InvalidIncursionSiteClass,
    InvalidIncursionSiteSystem,
    InvalidTileIndex,
    KillerAttributionMismatch,
    MothershipSiteLocked,
    NoActiveHackingGame,
    NoActiveShip,
    NoSolarSystem,
    NotInSiteSystem,
    NotInSpace,
    OutOfRange,
    RngUnavailable,
    ShipDocked,
    ShipNotFound,
    ShipSizeRestricted,
    SignatureNotScanned,
    SiteAlreadyCleared,
    SiteContainersUnhacked,
    SiteExpired,
    SiteNotFound,
    SiteWaveChanged,
    SystemNotActive,
    TargetNotFound,
    UnknownSolarSystem,
    UserError,
    UtilitySlotEmpty,
    WaveNpcsRemaining,
}

impl PveRpcErrorCode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::AnomalyNotFound => "AnomalyNotFound",
            Self::CannotHackOwnStructure => "CannotHackOwnStructure",
            Self::CannotHackWhileCloaked => "CannotHackWhileCloaked",
            Self::DestinyCommandFailed => "DestinyCommandFailed",
            Self::DungeonNotFound => "DungeonNotFound",
            Self::GateNotEntered => "GateNotEntered",
            Self::GateOutOfRange => "GateOutOfRange",
            Self::HackingGameAlreadyFinished => "HackingGameAlreadyFinished",
            Self::HackingGameAlreadyInProgress => "HackingGameAlreadyInProgress",
            Self::IncursionEnded => "IncursionEnded",
            Self::IncursionNotFound => "IncursionNotFound",
            Self::IncursionSiteNotFound => "IncursionSiteNotFound",
            Self::IncursionSiteNpcsRemaining => "IncursionSiteNpcsRemaining",
            Self::IncursionSystemNotLoaded => "IncursionSystemNotLoaded",
            Self::InvalidArgument => "InvalidArgument",
            Self::InvalidArguments => "InvalidArguments",
            Self::InvalidConstellation => "InvalidConstellation",
            Self::InvalidCoordinates => "InvalidCoordinates",
            Self::InvalidIncursionSiteClass => "InvalidIncursionSiteClass",
            Self::InvalidIncursionSiteSystem => "InvalidIncursionSiteSystem",
            Self::InvalidTileIndex => "InvalidTileIndex",
            Self::KillerAttributionMismatch => "KillerAttributionMismatch",
            Self::MothershipSiteLocked => "MothershipSiteLocked",
            Self::NoActiveHackingGame => "NoActiveHackingGame",
            Self::NoActiveShip => "NoActiveShip",
            Self::NoSolarSystem => "NoSolarSystem",
            Self::NotInSiteSystem => "NotInSiteSystem",
            Self::NotInSpace => "NotInSpace",
            Self::OutOfRange => "OutOfRange",
            Self::RngUnavailable => "RngUnavailable",
            Self::ShipDocked => "ShipDocked",
            Self::ShipNotFound => "ShipNotFound",
            Self::ShipSizeRestricted => "ShipSizeRestricted",
            Self::SignatureNotScanned => "SignatureNotScanned",
            Self::SiteAlreadyCleared => "SiteAlreadyCleared",
            Self::SiteContainersUnhacked => "SiteContainersUnhacked",
            Self::SiteExpired => "SiteExpired",
            Self::SiteNotFound => "SiteNotFound",
            Self::SiteWaveChanged => "SiteWaveChanged",
            Self::SystemNotActive => "SystemNotActive",
            Self::TargetNotFound => "TargetNotFound",
            Self::UnknownSolarSystem => "UnknownSolarSystem",
            Self::UserError => "UserError",
            Self::UtilitySlotEmpty => "UtilitySlotEmpty",
            Self::WaveNpcsRemaining => "WaveNpcsRemaining",
        }
    }

    pub(crate) fn custom_info(self, message: impl Into<String>) -> BridgeRpcError {
        let msg = message.into();
        BridgeRpcError::with_client_error(
            self.as_str(),
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        )
    }
}

/// Shared typed builder for player-facing `BridgeRpcError` with `ClientError::CustomInfo` across PvE modules (`PVE-085`).
pub(crate) fn pve_custom_info_err(
    code: PveRpcErrorCode,
    message: impl Into<String>,
) -> BridgeRpcError {
    code.custom_info(message)
}

fn resolve_session_system_id(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<SolarSystemId, BridgeRpcError> {
    session
        .solar_system_id
        .or_else(|| {
            session.character_id.and_then(|cid| {
                ctx.db
                    .with_snapshot(|s| s.characters.get(&cid).map(|c| c.solar_system_id))
            })
        })
        .ok_or_else(|| {
            pve_custom_info_err(PveRpcErrorCode::NotInSpace,
                "Action requires an active solar system session",
            )
        })
}

fn resolve_exploration_space_context(
    ctx: &ServerContext,
    session: &SessionState,
    require_ship: bool,
) -> Result<(i64, SolarSystemId), BridgeRpcError> {
    let res = if require_ship {
        ctx.require_undocked_space_ship(
            session,
            "NotInSpace",
            "Cannot access dungeon site while docked",
            false,
            false,
        )
        .map(|(cid, sys_id, _)| (cid, sys_id))
    } else {
        ctx.require_undocked_space_system(
            session,
            "NotInSpace",
            "Cannot access dungeon site while docked",
            false,
            false,
        )
    };
    match res {
        Ok(v) => Ok(v),
        Err(e) if e.code == "NoSolarSystem" => {
            if ctx.is_session_docked_strict_policy(session, false) {
                return Err(pve_custom_info_err(PveRpcErrorCode::NotInSpace,
                    "Cannot access dungeon site while docked",
                ));
            }
            let (_, char_id) = ServerContext::require_character(session)?;
            let sys_id = resolve_session_system_id(ctx, session)?;
            if require_ship && session.ship_id.filter(|&id| id > 0).is_none() {
                return Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship"));
            }
            Ok((char_id, sys_id))
        }
        Err(e) => Err(e),
    }
}

/// Resolves whether an exact canonical `"INC-<const_id>-<dungeon_id>"` site ID belongs to an
/// eligible uninitialized incursion constellation in `sys_id`, reusing the single canonical
/// template/role planner in `pve_incursion_sites` (`PVE-067`, `PVE-068`, `PVE-071`).
fn naturally_seedable_incursion_dungeon_id(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    site_id: &str,
) -> Option<u32> {
    let const_id = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.constellation_id)?;
    let eligible = crate::services::pve_incursion_lifecycle::eligible_incursion_constellations(ctx);
    if !eligible.into_iter().take(3).any(|(cid, _)| cid == const_id) {
        return None;
    }
    let (_, planned) = crate::services::pve_incursion_sites::planned_incursion_sites_for_constellation(
        &ctx.sde,
        const_id,
    )?;
    planned.into_iter().find_map(|(expected_sys, tpl)| {
        (expected_sys == sys_id && site_id == format!("INC-{const_id}-{}", tpl.dungeon_id))
            .then_some(tpl.dungeon_id)
    })
}

#[cfg(test)]
fn is_naturally_seedable_incursion_site(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    site_id: &str,
) -> bool {
    naturally_seedable_incursion_dungeon_id(ctx, sys_id, site_id).is_some_and(|did| did != 5158)
}

pub async fn handle_pve_exploration(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(res) = Box::pin(handle_pve_hacking(ctx, session, service, method, args, kwargs)).await {
        return Some(res);
    }

    match (service, method) {
        // parity: feat:pve.combat-anomalies, feat:pve.wormhole-sites
        ("scanSvc", "GetCombatAnomalyInstances") => {
            Some(Box::pin(handle_get_combat_anomaly_instances(ctx, session, args)).await)
        }

        // parity: feat:pve.combat-anomalies, feat:pve.wormhole-sites, feat:pve.escalations, feat:pve.expeditions
        ("scanSvc", "EnterCombatAnomaly") => {
            Some(Box::pin(handle_enter_combat_anomaly(ctx, session, args)).await)
        }

        // parity: feat:pve.ded-complexes, feat:pve.sleeper-caches
        ("keeper", "GetDungeonShipRestrictions") | ("keeper", "CanEnterDungeonInCurrentShip") => {
            handle_dungeon_ship_restrictions(ctx, session, method, args)
        }

        // parity: feat:pve.ded-complexes, feat:pve.sleeper-caches
        ("keeper", "ActivateAccelerationGate")
        | ("beyonce", "ActivateAccelerationGate")
        | ("keeper", "EnterNextDungeonRoom") => {
            Box::pin(handle_activate_acceleration_gate(ctx, session, method, args)).await
        }

        // parity: feat:pve.sleeper-caches, feat:pve.ded-complexes
        ("keeper", "GetDungeonInfo") | ("keeper", "GetDungeonObjectivesData") => {
            Some(Box::pin(handle_get_dungeon_info(ctx, session, args)).await)
        }

        // parity: feat:pve.escalations, feat:pve.expeditions, rpc:dungeonExplorationMgr.GetMyEscalatingPathDetails
        ("dungeonExplorationMgr", "GetMyEscalatingPathDetails")
        | ("scanSvc", "GetMyEscalatingPathDetails")
        | ("dungeonExplorationMgr", "GetEscalations") => {
            Some(handle_get_escalating_path_details(ctx, session, args))
        }

        // parity: feat:pve.escalations, feat:pve.expeditions
        ("dungeonExplorationMgr", "GetEscalatingPathDungeonsEntered")
        | ("scanSvc", "GetEscalatingPathDungeonsEntered") => {
            Some(handle_get_escalating_path_dungeons_entered(ctx, session, service, args))
        }

        _ => None,
    }
}

enum DungeonRestrictionQuery<'a> {
    DedRating(u8),
    DungeonId(u32),
    SiteKey(&'a str),
}

enum DungeonRestrictionSpec {
    Restricted {
        dungeon_id: u32,
        dungeon_name: String,
        ded_rating: u8,
        max_mass: f64,
        description: &'static str,
        allowed_groups: &'static [u32],
    },
    Unrestricted {
        dungeon_id: u32,
        dungeon_name: String,
    },
}

const DUNGEON_ARCHETYPE_DED_COMPLEX: u32 = 8;

fn parse_dungeon_restriction_arg<'a>(
    method: &str,
    args: &'a [PyRep],
) -> Result<DungeonRestrictionQuery<'a>, BridgeRpcError> {
    if args.len() != 1 {
        return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            format!("{method} requires a single dungeon or site identifier argument"),
        ));
    }
    match &args[0] {
        PyRep::Integer(did) if *did <= 0 => Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            format!("Invalid dungeon identifier {did}"),
        )),
        PyRep::Integer(did) if *did <= 10 => Ok(DungeonRestrictionQuery::DedRating(*did as u8)),
        PyRep::Integer(did) => u32::try_from(*did)
            .map(DungeonRestrictionQuery::DungeonId)
            .map_err(|_| {
                pve_custom_info_err(PveRpcErrorCode::DungeonNotFound, format!("Dungeon {did} not found"))
            }),
        arg => match arg.as_str() {
            Some(s) if !s.trim().is_empty() => Ok(DungeonRestrictionQuery::SiteKey(s)),
            _ => Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
                format!("{method} requires a positive integer dungeonID or non-empty siteID"),
            )),
        },
    }
}

fn sde_dungeon_restriction_spec(
    ctx: &ServerContext,
    dungeon_id: u32,
    dungeon_name: String,
) -> DungeonRestrictionSpec {
    if let Some(rating) = ctx.sde.dungeons.get(&dungeon_id).and_then(|d| {
        (d.archetype_id == Some(DUNGEON_ARCHETYPE_DED_COMPLEX))
            .then_some(d.difficulty?)
            .filter(|&diff| (1..=10).contains(&diff))
            .map(|diff| diff as u8)
    }) {
        let (max_mass, description, allowed_groups) = ded_ship_restriction_for_rating(rating);
        DungeonRestrictionSpec::Restricted {
            dungeon_id,
            dungeon_name,
            ded_rating: rating,
            max_mass,
            description,
            allowed_groups,
        }
    } else {
        // Non-DED SDE dungeons have no DED ship-class gate restriction (`PVE-069`).
        DungeonRestrictionSpec::Unrestricted {
            dungeon_id,
            dungeon_name,
        }
    }
}

fn resolve_dungeon_restriction_spec(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    query: DungeonRestrictionQuery<'_>,
) -> Result<DungeonRestrictionSpec, BridgeRpcError> {
    match query {
        DungeonRestrictionQuery::DedRating(rating) => {
            let (max_mass, description, allowed_groups) = ded_ship_restriction_for_rating(rating);
            let (dungeon_id, d_name) = ded_complex_for_rating(&ctx.sde, sys_id, rating);
            Ok(DungeonRestrictionSpec::Restricted {
                dungeon_id,
                dungeon_name: d_name.to_string(),
                ded_rating: rating,
                max_mass,
                description,
                allowed_groups,
            })
        }
        DungeonRestrictionQuery::DungeonId(did) => {
            let tpl_id = DungeonTemplateId::new(did);
            if let Some(tier) = sleeper_cache_tier_for_dungeon(tpl_id.as_u32()) {
                let name = match tier {
                    SleeperCacheTier::Limited => "Limited Sleeper Cache",
                    SleeperCacheTier::Standard => "Standard Sleeper Cache",
                    SleeperCacheTier::Superior => "Superior Sleeper Cache",
                };
                let (max_mass, description, allowed_groups) = sleeper_cache_ship_restrictions(tier);
                return Ok(DungeonRestrictionSpec::Restricted {
                    dungeon_id: did,
                    dungeon_name: name.to_string(),
                    ded_rating: 0,
                    max_mass,
                    description,
                    allowed_groups,
                });
            }
            let Some(d) = ctx.sde.dungeons.get(&tpl_id.as_u32()) else {
                return Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
                    format!("Dungeon {did} not found"),
                ));
            };
            let dname = if d.name.trim().is_empty() {
                format!("Dungeon {did}")
            } else {
                d.name.trim().to_string()
            };
            Ok(sde_dungeon_restriction_spec(ctx, did, dname))
        }
        DungeonRestrictionQuery::SiteKey(sid) => {
            let key_ref = ExplorationSiteKeyRef(sid);
            read_pve_exploration_reg(ctx, |reg| {
                let now = now_sec(reg);
                let s = reg
                    .sites_by_system
                    .get(&sys_id)
                    .and_then(|sites| {
                        find_site_by_canonical_key_any_state_in_reg(reg, sites, key_ref, now)
                    })
                    .ok_or_else(|| {
                        pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
                            format!("Dungeon site {sid} not found"),
                        )
                    })?;
                if s.site_kind() == PveSiteKind::SleeperCache {
                    if let Some(tier) = sleeper_cache_tier_for_dungeon(s.dungeon_id) {
                        let (max_mass, description, allowed_groups) =
                            sleeper_cache_ship_restrictions(tier);
                        return Ok(DungeonRestrictionSpec::Restricted {
                            dungeon_id: s.dungeon_id,
                            dungeon_name: "Sleeper Cache".to_string(),
                            ded_rating: 0,
                            max_mass,
                            description,
                            allowed_groups,
                        });
                    }
                }
                if let Some(rating) = s.ded_rating.filter(|&r| (1..=10).contains(&r)) {
                    let (max_mass, description, allowed_groups) =
                        ded_ship_restriction_for_rating(rating);
                    let dname = if !s.dungeon_name.trim().is_empty() {
                        s.dungeon_name.trim().to_string()
                    } else {
                        ded_complex_for_rating(&ctx.sde, sys_id, rating).1.to_string()
                    };
                    return Ok(DungeonRestrictionSpec::Restricted {
                        dungeon_id: s.dungeon_id,
                        dungeon_name: dname,
                        ded_rating: rating,
                        max_mass,
                        description,
                        allowed_groups,
                    });
                }
                let dname = if !s.dungeon_name.trim().is_empty() {
                    s.dungeon_name.trim().to_string()
                } else if let Some(d) = ctx
                    .sde
                    .dungeons
                    .get(&s.dungeon_id)
                    .filter(|d| !d.name.trim().is_empty())
                {
                    d.name.trim().to_string()
                } else {
                    s.site_id.clone()
                };
                Ok(sde_dungeon_restriction_spec(ctx, s.dungeon_id, dname))
            })
        }
    }
}

/// Resolves the caller's real active ship `(type_id, group_id, mass)` without fabricating a Rifter
/// fallback for shipless sessions (`PVE-069`).
fn resolve_session_ship_hull(
    ctx: &ServerContext,
    session: &SessionState,
    require_ship: bool,
) -> Result<Option<(TypeId, u32, f64)>, BridgeRpcError> {
    let Some(ship_id) = session.ship_id.filter(|&id| id > 0) else {
        return if require_ship {
            Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship"))
        } else {
            Ok(None)
        };
    };
    let hull = ctx.db.with_snapshot(|snap| {
        snap.items.get(&ship_id).and_then(|item| {
            ctx.sde
                .types
                .get(&item.type_id)
                .map(|t| (item.type_id, t.group_id, t.mass))
        })
    });
    if hull.is_none() && require_ship {
        return Err(pve_custom_info_err(PveRpcErrorCode::ShipNotFound,
            format!("Active ship item {ship_id} not found"),
        ));
    }
    Ok(hull)
}

fn build_dungeon_restriction_reply(
    spec: DungeonRestrictionSpec,
    ship_hull: Option<(TypeId, u32, f64)>,
) -> PyRep {
    let (did, dname, ded_rating_val, max_mass_py, desc, allowed_py, can_enter) = match spec {
        DungeonRestrictionSpec::Restricted {
            dungeon_id,
            dungeon_name,
            ded_rating,
            max_mass,
            description,
            allowed_groups,
        } => {
            let can_enter = ship_hull
                .is_some_and(|(_, grp, mass)| allowed_groups.contains(&grp) && mass <= max_mass);
            let allowed_py = PyRep::List(
                allowed_groups
                    .iter()
                    .map(|&g| PyRep::Integer(g as i64))
                    .collect(),
            );
            (
                dungeon_id,
                dungeon_name,
                ded_rating,
                PyRep::Real(max_mass),
                description,
                allowed_py,
                can_enter,
            )
        }
        DungeonRestrictionSpec::Unrestricted {
            dungeon_id,
            dungeon_name,
        } => (
            dungeon_id,
            dungeon_name,
            0u8,
            PyRep::None,
            "No ship class restrictions",
            PyRep::List(Vec::new()),
            ship_hull.is_some(),
        ),
    };
    let (ship_type_py, ship_group_py) = match ship_hull {
        Some((tid, gid, _)) => (PyRep::Integer(tid as i64), PyRep::Integer(gid as i64)),
        None => (PyRep::None, PyRep::None),
    };
    PyRep::keyval([
        ("dungeonID", PyRep::Integer(did as i64)),
        ("dungeonName", PyRep::String(dname)),
        ("dedRating", PyRep::Integer(ded_rating_val as i64)),
        ("maxShipMass", max_mass_py),
        ("restrictionDescription", PyRep::String(desc.into())),
        ("allowedGroupIDs", allowed_py),
        ("shipTypeID", ship_type_py),
        ("shipGroupID", ship_group_py),
        ("canEnter", PyRep::Bool(can_enter)),
    ])
}

/// Evaluates ship restrictions for `keeper.GetDungeonShipRestrictions` and
/// `keeper.CanEnterDungeonInCurrentShip` without mutating `EveDb` or seeding registries (`PVE-069`, `PVE-076`).
fn handle_dungeon_ship_restrictions(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let require_ship = method == "CanEnterDungeonInCurrentShip";
    let (_, sys_id) = match resolve_exploration_space_context(ctx, session, require_ship) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let query = match parse_dungeon_restriction_arg(method, args) {
        Ok(q) => q,
        Err(e) => return Some(Err(e)),
    };
    let spec = match resolve_dungeon_restriction_spec(ctx, sys_id, query) {
        Ok(s) => s,
        Err(e) => return Some(Err(e)),
    };
    let ship_hull = match resolve_session_ship_hull(ctx, session, require_ship) {
        Ok(h) => h,
        Err(e) => return Some(Err(e)),
    };
    Some(Ok(build_dungeon_restriction_reply(spec, ship_hull)))
}

#[allow(clippy::too_many_arguments)]
fn combat_anomaly_keyval(
    site_id: String,
    dungeon_id: u32,
    dungeon_name: String,
    site_category: String,
    wormhole_class: Option<u8>,
    current_wave: Option<u8>,
    total_waves: Option<u8>,
    active_npc_ball_ids: Vec<i64>,
) -> PyRep {
    PyRep::keyval([
        ("siteID", PyRep::String(site_id)),
        ("dungeonID", PyRep::Integer(dungeon_id as i64)),
        ("dungeonName", PyRep::String(dungeon_name)),
        ("siteCategory", PyRep::String(site_category)),
        (
            "wormholeClass",
            wormhole_class
                .map(|c| PyRep::Integer(c as i64))
                .unwrap_or(PyRep::None),
        ),
        (
            "currentWave",
            current_wave
                .map(|w| PyRep::Integer(w as i64))
                .unwrap_or(PyRep::None),
        ),
        (
            "totalWaves",
            total_waves
                .map(|w| PyRep::Integer(w as i64))
                .unwrap_or(PyRep::None),
        ),
        (
            "activeNpcBallIDs",
            PyRep::List(active_npc_ball_ids.into_iter().map(PyRep::Integer).collect()),
        ),
        ("probeRequired", PyRep::Bool(false)),
        ("overviewVisible", PyRep::Bool(true)),
    ])
}

async fn handle_get_combat_anomaly_instances(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (char_id, caller_sys) = resolve_exploration_space_context(ctx, session, true)?;
    if args.len() > 1 {
        return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            "GetCombatAnomalyInstances accepts at most one solarSystemID argument",
        ));
    }
    let sys_id = match args.first() {
        None | Some(PyRep::None) => caller_sys,
        Some(PyRep::Integer(raw)) => {
            let Ok(id) = u32::try_from(*raw) else {
                return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
                    format!("Invalid solarSystemID {raw}"),
                ));
            };
            if !ctx.sde.solar_systems.contains_key(&id) {
                return Err(pve_custom_info_err(PveRpcErrorCode::UnknownSolarSystem,
                    format!("Unknown solar system {id}"),
                ));
            }
            id
        }
        Some(_) => {
            return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
                "solarSystemID must be an integer",
            ));
        }
    };
    // Remote non-GM callers cannot inspect another system's live wave counters, active NPC ball
    // IDs, or private expeditions (`PVE-073`), while single-pass cached lookup avoids double deser (`PVE-066`).
    let include_live_tactical = sys_id == caller_sys || session.has_gm_role();
    let list = read_pve_exploration_reg(ctx, |reg| {
        let is_seeded = reg.seeded_systems.get(&sys_id).copied().unwrap_or(false)
            || reg.sites_by_system.get(&sys_id).is_some_and(|s| !s.is_empty());
        if !is_seeded && sys_id != caller_sys {
            return Vec::new();
        }
        let now = now_sec(reg);
        let owned_exp_ids: std::collections::HashSet<i64> = if include_live_tactical {
            reg.escalations_by_char
                .get(&char_id)
                .map(|list| {
                    list.iter()
                        .filter(|e| {
                            !crate::services::pve_expeditions::is_escalation_entry_expired(e, now)
                        })
                        .map(|e| e.instance_id)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            std::collections::HashSet::new()
        };
        reg.sites_by_system
            .get(&sys_id)
            .map(|sites| {
                sites
                    .iter()
                    .filter(|s| {
                        !s.probe_required
                            && !s.cleared
                            && (s.site_kind() != PveSiteKind::Expedition
                                || (include_live_tactical
                                    && s.expedition_instance_id
                                        .is_some_and(|id| owned_exp_ids.contains(&id))))
                            && !is_site_expired_in_reg(reg, s, now)
                    })
                    .map(|s| {
                        let (cur_wave, tot_waves, npc_balls) = if include_live_tactical {
                            (
                                Some(s.current_wave),
                                Some(s.total_waves),
                                s.active_npc_ball_ids.clone(),
                            )
                        } else {
                            (None, None, Vec::new())
                        };
                        combat_anomaly_keyval(
                            s.site_id.clone(),
                            s.dungeon_id,
                            s.dungeon_name.clone(),
                            s.site_category.clone(),
                            s.wormhole_class,
                            cur_wave,
                            tot_waves,
                            npc_balls,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    });
    Ok(PyRep::List(list))
}

async fn handle_enter_combat_anomaly(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (char_id, sys_id) = resolve_exploration_space_context(ctx, session, true)?;
    if args.len() > 2 {
        return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            "EnterCombatAnomaly accepts at most two arguments",
        ));
    }
    let advance_wave = match args.get(1) {
        None | Some(PyRep::None) => false,
        Some(PyRep::Bool(v)) => *v,
        Some(_) => {
            return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
                "EnterCombatAnomaly second argument must be a boolean",
            ));
        }
    };
    let Some(site_id) = args
        .first()
        .and_then(|a| a.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return Err(pve_custom_info_err(PveRpcErrorCode::AnomalyNotFound,
            "Combat anomaly siteID is required",
        ));
    };
    if advance_wave {
        if let Some(ship_id) = session.ship_id {
            ctx.validate_ship_movement(
                char_id,
                ship_id,
                crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                    sys_id,
                    kind: crate::services::space_nav_movement_guard::AccelerationGateKind::DedOrExploration,
                },
            )
            .await?;
        }
    }
    let site_exists = read_pve_exploration_reg(ctx, |reg| {
        let now = now_sec(reg);
        reg.sites_by_system.get(&sys_id).is_some_and(|sites| {
            find_site_by_canonical_key_any_state_in_reg(
                reg,
                sites,
                ExplorationSiteKeyRef(&site_id),
                now,
            )
            .is_some()
        })
    });
    if !site_exists {
        return Err(pve_custom_info_err(PveRpcErrorCode::AnomalyNotFound,
            format!("Combat anomaly {site_id} not found in system {sys_id}"),
        ));
    }
    if advance_wave {
        return crate::services::pve_expeditions::validate_and_advance_pve_site_room(
            ctx, session, sys_id, &site_id,
        )
        .await;
    }
    let res = crate::services::pve_expeditions::enter_combat_anomaly_site(
        ctx, char_id, sys_id, &site_id,
    );
    if res.is_ok() {
        crate::services::wormhole_pve_escalations::step_wormhole_pve_system(
            ctx, sys_id, 1.0,
        )
        .await;
    }
    res
}

fn find_site_id_by_gate_ball(
    reg: &PveExplorationRegistry,
    sys_id: SolarSystemId,
    item_id: i64,
) -> Option<String> {
    let now = now_sec(reg);
    reg.sites_by_system.get(&sys_id).and_then(|l| {
        l.iter()
            .find(|s| {
                !s.cleared
                    && !is_site_expired_in_reg(reg, s, now)
                    && s.gate_ball_id == Some(item_id)
            })
            .or_else(|| l.iter().find(|s| !s.cleared && s.gate_ball_id == Some(item_id)))
            .or_else(|| l.iter().find(|s| s.gate_ball_id == Some(item_id)))
            .map(|s| s.site_id.clone())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpecialSiteKind {
    Homefront,
    Triglavian,
    DrifterHive,
}

impl SpecialSiteKind {
    const fn tale_category(self) -> &'static str {
        match self {
            Self::Homefront => "Homefront",
            Self::Triglavian => "Triglavian",
            Self::DrifterHive => "DrifterHive",
        }
    }
}

/// Resolves a registered special dungeon instance in `sys_id` from typed registry records instead
/// of classifying by raw numeric ranges (`710_000..720_000` / `720_000..730_000`) (`PVE-070`).
fn resolve_special_site_record_in_system(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> Option<(SpecialSiteKind, u32)> {
    crate::services::pve_special_sites::read_pve_special_reg(ctx, |reg| {
        if let Some(hf) = reg
            .homefront_sites
            .get(&sys_id)
            .and_then(|l| l.iter().find(|s| s.instance_id == instance_id))
        {
            return Some((SpecialSiteKind::Homefront, hf.dungeon_id));
        }
        if let Some(trig) = reg
            .triglavian_sites
            .get(&sys_id)
            .and_then(|l| l.iter().find(|s| s.instance_id == instance_id))
        {
            return Some((SpecialSiteKind::Triglavian, trig.dungeon_id));
        }
        if let Some(hive) = reg
            .drifter_hives
            .get(&sys_id)
            .filter(|h| i64::from(h.solar_system_id) == instance_id)
        {
            return Some((SpecialSiteKind::DrifterHive, hive.dungeon_id));
        }
        None
    })
}

async fn is_ordinary_space_item_or_ball(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    item_id: i64,
) -> bool {
    if ctx.db.with_snapshot(|snap| snap.items.contains_key(&item_id)) {
        return true;
    }
    if let Some(handle) = ctx.systems.get_handle(sys_id) {
        if handle.get_ball_snapshot(item_id).await.ok().flatten().is_some() {
            return true;
        }
    }
    false
}

/// Completes a registered Homefront/Triglavian/Drifter special dungeon instance after verifying
/// `item_id` does not collide with an ordinary in-space ball or inventory item (`PVE-070`, `PVE-076`).
async fn try_activate_special_site_gate(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    sys_id: SolarSystemId,
    item_id: i64,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !super::r6_t1_p0_helpers::is_known_special_site_instance_id(ctx, item_id) {
        return None;
    }
    if is_ordinary_space_item_or_ball(ctx, sys_id, item_id).await {
        return None;
    }
    let (site_kind, record_dungeon_id) =
        resolve_special_site_record_in_system(ctx, sys_id, item_id)?;
    let Some(ship_id) = session.ship_id else {
        return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship")));
    };
    if let Err(e) = ctx
        .validate_ship_movement(
            char_id,
            ship_id,
            crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                sys_id,
                kind: crate::services::space_nav_movement_guard::AccelerationGateKind::DedOrExploration,
            },
        )
        .await
    {
        return Some(Err(e));
    }
    let fleet_count = args
        .get(1)
        .and_then(|a| a.as_i64())
        .unwrap_or(5)
        .clamp(1, 10) as usize;
    let res = Box::pin(
        crate::services::pve_special_sites::complete_special_dungeon_instance(
            ctx,
            session,
            item_id,
            fleet_count,
        ),
    )
    .await;
    if let Ok(ref rep) = res {
        let is_done = rep
            .dict_get("completed")
            .or_else(|| rep.dict_get("cleared"))
            == Some(&PyRep::Bool(true));
        if is_done {
            let did = rep
                .dict_get("dungeonID")
                .and_then(|v| v.as_i64())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(record_dungeon_id);
            ctx.quasar_gateway
                .progression
                .extra
                .on_system_tale_encounter_completed(
                    sys_id,
                    site_kind.tale_category(),
                    did,
                    1,
                    ctx.now_unix(),
                    &ctx.quasar_gateway,
                );
        }
    }
    Some(res)
}

/// Exact-ID incursion site matching (zero fuzzy `ends_with`). `ActivateAccelerationGate` accepts
/// only exact canonical `s.site_id == site_id` (`PVE-071`). Legacy `EnterNextDungeonRoom` also
/// accepts structured 3-segment tier-code aliases (`INC-VG-<dungeon_id>`) and resolves them to the
/// canonical `site.site_id` for backwards compatibility with existing integration callers.
fn match_incursion_site_id(
    method: &str,
    site: &crate::services::pve_incursion_sites::IncursionSiteEntry,
    requested_site_id: &str,
) -> bool {
    if site.site_id == requested_site_id {
        return true;
    }
    if method != "EnterNextDungeonRoom" {
        return false;
    }
    let mut parts = requested_site_id.split('-');
    let (Some("INC"), Some(tier_code), Some(did_str), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let expected_tier = match tier_code {
        "STG" => "Staging",
        "VG" => "Vanguard",
        "AS" => "Assault",
        "HQ" => "Headquarters",
        "MS" => "Mothership",
        _ => return false,
    };
    did_str.parse::<u32>().ok() == Some(site.dungeon_id) && site.tier == expected_tier
}

/// Handles `INC-*` incursion gate activation / completion cleanly with exact ID matching,
/// unified uninitialized constellation checks, and movement validation (`PVE-067`, `PVE-071`, `PVE-076`).
async fn try_activate_incursion_site_gate(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    char_id: i64,
    ship_id: i64,
    sys_id: SolarSystemId,
    site_id: &str,
) -> Result<PyRep, BridgeRpcError> {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let (mut resolved_site_id, special_initialized, locked_reason) =
        crate::services::pve_special_sites::read_pve_special_reg(ctx, |reg| {
            let mut matched_sid: Option<String> = None;
            let mut locked: Option<(PveRpcErrorCode, String)> = None;
            for inc in reg.incursions.values() {
                if inc.state == "Ended" || inc.state == "Withdrawing" {
                    continue;
                }
                for s in &inc.sites {
                    if s.solar_system_id == sys_id && match_incursion_site_id(method, s, site_id) {
                        matched_sid = Some(s.site_id.clone());
                        if s.locked_until_low_influence {
                            if !inc.mothership_spawned || inc.influence > 0.10 {
                                locked = Some((
                                    PveRpcErrorCode::MothershipSiteLocked,
                                    format!(
                                        "Mothership HQ site {} is locked while Sansha influence ({:.2}) > 0.0",
                                        s.dungeon_name, inc.influence
                                    ),
                                ));
                            } else if inc
                                .lockout_until_filetime
                                .is_some_and(|lockout| now_ft > lockout && !inc.mothership_defeated)
                            {
                                locked = Some((
                                    PveRpcErrorCode::MothershipSiteLocked,
                                    "Mothership HQ site is locked: lockout window has expired"
                                        .into(),
                                ));
                            }
                        }
                        break;
                    }
                }
                if matched_sid.is_some() {
                    break;
                }
            }
            (matched_sid, reg.initialized, locked)
        });
    if let Some((code, msg)) = locked_reason {
        return Err(pve_custom_info_err(code, msg));
    }

    let mut spawned_for_system = false;
    if resolved_site_id.is_none() && !special_initialized {
        match naturally_seedable_incursion_dungeon_id(ctx, sys_id, site_id) {
            Some(5158) => {
                return Err(pve_custom_info_err(PveRpcErrorCode::MothershipSiteLocked,
                    format!("Mothership HQ site {site_id} is locked while Sansha influence > 0.0"),
                ));
            }
            Some(_) => {
                ctx.validate_ship_movement(
                    char_id,
                    ship_id,
                    crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                        sys_id,
                        kind: crate::services::space_nav_movement_guard::AccelerationGateKind::DedOrExploration,
                    },
                )
                .await?;
                Box::pin(
                    crate::services::pve_special_sites::ensure_special_sites_spawned_if_live_for_system(
                        ctx, sys_id,
                    ),
                )
                .await;
                spawned_for_system = true;
                resolved_site_id =
                    crate::services::pve_special_sites::read_pve_special_reg(ctx, |reg| {
                        reg.incursions.values().find_map(|inc| {
                            if inc.state == "Ended" || inc.state == "Withdrawing" {
                                return None;
                            }
                            inc.sites.iter().find_map(|s| {
                                (s.solar_system_id == sys_id
                                    && match_incursion_site_id(method, s, site_id))
                                .then(|| s.site_id.clone())
                            })
                        })
                    });
            }
            None => {}
        }
    }
    let Some(canonical_site_id) = resolved_site_id else {
        return Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
            format!("Incursion site {site_id} not found"),
        ));
    };
    if !spawned_for_system {
        ctx.validate_ship_movement(
            char_id,
            ship_id,
            crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                sys_id,
                kind: crate::services::space_nav_movement_guard::AccelerationGateKind::DedOrExploration,
            },
        )
        .await?;
        Box::pin(
            crate::services::pve_special_sites::ensure_special_sites_spawned_if_live_for_system(
                ctx, sys_id,
            ),
        )
        .await;
    }
    Box::pin(
        crate::services::pve_incursion_sites::process_incursion_site_completion_and_payout(
            ctx,
            session.character_id,
            session.fleet_id,
            sys_id,
            &canonical_site_id,
            None,
        ),
    )
    .await
    .map(|r| {
        PyRep::keyval([
            ("siteID", PyRep::String(r.site_id)),
            ("tier", PyRep::String(r.tier)),
            ("fleetSize", PyRep::Integer(r.fleet_size as i64)),
            ("fleetScaleFactor", PyRep::Real(r.fleet_scale_factor)),
            ("iskPerPilot", PyRep::Integer(r.isk_per_pilot)),
            ("concordLpPerPilot", PyRep::Integer(r.concord_lp_per_pilot)),
            ("influence", PyRep::Real(r.influence)),
            ("state", PyRep::String(r.state)),
            ("mothershipSpawned", PyRep::Bool(r.mothership_spawned)),
            ("incursionEnded", PyRep::Bool(r.incursion_ended)),
        ])
    })
}

async fn handle_activate_acceleration_gate(
    ctx: &ServerContext,
    session: &mut SessionState,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Err(e) = ServerContext::require_character(session) {
        return Some(Err(e));
    }
    if args.len() > 2 {
        return Some(Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            format!("{method} accepts at most two arguments"),
        )));
    }
    let gate_ball_arg = match args.first() {
        Some(PyRep::Integer(v)) => Some(*v),
        _ => None,
    };
    if matches!(method, "ActivateAccelerationGate" | "EnterNextDungeonRoom") {
        if let (Ok(pre_sys), Some(gate_id)) = (
            resolve_session_system_id(ctx, session),
            gate_ball_arg,
        ) {
            if let Some(res) = Box::pin(crate::services::pve_fob_observatory::try_activate_observatory_gate(
                ctx, session, pre_sys, gate_id,
            ))
            .await
            {
                return Some(res);
            }
        }
    }
    let (char_id, sys_id) = match resolve_exploration_space_context(ctx, session, false) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let gate_str_arg = args
        .first()
        .and_then(|a| a.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let has_runtime_gate = crate::services::pve_dungeon_runtime::has_runtime_gate_target(
        ctx,
        sys_id,
        gate_ball_arg,
        gate_str_arg,
    );
    if has_runtime_gate {
        if session.ship_id.is_none() {
            return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship")));
        }
        if let Some(res) = Box::pin(crate::services::pve_dungeon_runtime::try_activate_dungeon_runtime_gate(
            ctx, session, sys_id, args,
        ))
        .await
        {
            return Some(res);
        }
    }
    let mut site_id = gate_str_arg.unwrap_or("").to_string();
    let mut resolved_from_gate_ball = false;
    let special_id_arg = gate_ball_arg
        .or_else(|| super::r6_t1_p0_helpers::resolve_special_site_string_instance_id(ctx, &site_id));
    if let Some(item_id) = special_id_arg {
        // Integer argument: a DED acceleration gate ball in the pilot's system resolves to its site;
        // any other gate item belongs to special dungeon sites or downstream mission/in-space gate handlers.
        let gate_site = read_pve_exploration_reg(ctx, |reg| {
            find_site_id_by_gate_ball(reg, sys_id, item_id)
        });
        if let Some(sid) = gate_site {
            if session.ship_id.is_none() {
                return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship")));
            }
            site_id = sid;
            resolved_from_gate_ball = true;
        } else if let Some(res) =
            try_activate_special_site_gate(ctx, session, char_id, sys_id, item_id, args).await
        {
            return Some(res);
        } else if method == "EnterNextDungeonRoom" {
            if session.ship_id.is_none() {
                return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship")));
            }
            return Some(Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
                format!("Dungeon instance {item_id} not found"),
            )));
        } else {
            return None;
        }
    }
    let Some(ship_id) = session.ship_id else {
        return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship")));
    };
    if site_id.is_empty() {
        return Some(Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound, "Dungeon siteID is required")));
    }
    if site_id.starts_with("INC-") {
        return Some(
            try_activate_incursion_site_gate(ctx, session, method, char_id, ship_id, sys_id, &site_id)
                .await,
        );
    }
    if !resolved_from_gate_ball {
        let site_exists = read_pve_exploration_reg(ctx, |reg| {
            let now = now_sec(reg);
            reg.sites_by_system.get(&sys_id).is_some_and(|l| {
                find_site_by_canonical_key_any_state_in_reg(reg, l, ExplorationSiteKeyRef(&site_id), now)
                    .is_some()
            })
        });
        if !site_exists {
            return Some(Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
                format!("Dungeon site {site_id} not found"),
            )));
        }
    }
    Some(
        Box::pin(crate::services::pve_expeditions::validate_and_advance_pve_site_room(
            ctx, session, sys_id, &site_id,
        ))
        .await,
    )
}

async fn handle_get_dungeon_info(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, sys_id) = resolve_exploration_space_context(ctx, session, false)?;
    if args.len() > 1 {
        return Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            "GetDungeonInfo accepts a single siteID argument",
        ));
    }
    let Some(site_id) = args
        .first()
        .and_then(|a| a.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
            "Dungeon siteID is required",
        ));
    };
    read_pve_exploration_reg(ctx, |reg| {
        let now = now_sec(reg);
        let Some(site) = reg.sites_by_system.get(&sys_id).and_then(|l| {
            let key = ExplorationSiteKeyRef(&site_id);
            find_site_by_canonical_key_any_state_in_reg(reg, l, key, now)
        }) else {
            return Err(pve_custom_info_err(PveRpcErrorCode::DungeonNotFound,
                format!("Dungeon site {site_id} not found"),
            ));
        };
        Ok(PyRep::keyval([
            ("siteID", PyRep::String(site.site_id.clone())),
            ("dungeonID", PyRep::Integer(site.dungeon_id as i64)),
            ("dungeonName", PyRep::String(site.dungeon_name.clone())),
            ("siteCategory", PyRep::String(site.site_category.clone())),
            ("currentRoom", PyRep::Integer(site.current_room as i64)),
            ("totalRooms", PyRep::Integer(site.total_rooms as i64)),
            ("currentWave", PyRep::Integer(site.current_wave as i64)),
            ("totalWaves", PyRep::Integer(site.total_waves as i64)),
            ("sleeperRiftStabilized", PyRep::Bool(site.sleeper_rift_stabilized)),
            ("sleeperSentryDisabled", PyRep::Bool(site.sleeper_sentry_disabled)),
            ("sleeperGasCloudActive", PyRep::Bool(site.sleeper_gas_cloud_active)),
            ("cleared", PyRep::Bool(site.cleared)),
        ]))
    })
}

fn handle_get_escalating_path_details(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if !args.is_empty() {
        return Err(BridgeRpcError::user_error("InvalidArguments"));
    }
    Ok(crate::services::pve_expeditions::get_my_escalating_path_details_rowset(ctx, char_id))
}

fn handle_get_escalating_path_dungeons_entered(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let invalid_err = || {
        Err(pve_custom_info_err(PveRpcErrorCode::InvalidArguments,
            "Invalid escalation query arguments",
        ))
    };
    let instance_filter = if service == "scanSvc" {
        if !args.is_empty() {
            return invalid_err();
        }
        None
    } else {
        if args.len() > 1 {
            return invalid_err();
        }
        match args.first() {
            None | Some(PyRep::None) => None,
            Some(PyRep::Integer(id)) if *id > 0 => Some(*id),
            Some(_) => return invalid_err(),
        }
    };
    let entered = read_pve_exploration_reg(ctx, |reg| {
        if let Some(target_inst) = instance_filter {
            let now = now_sec(reg);
            let mut seen = std::collections::HashSet::new();
            reg.escalations_by_char
                .get(&char_id)
                .into_iter()
                .flatten()
                .filter(|e| {
                    e.instance_id == target_inst
                        && !crate::services::pve_expeditions::is_escalation_entry_expired(e, now)
                })
                .flat_map(|e| e.dungeons_entered.iter().copied())
                .filter(|d| seen.insert(*d))
                .map(|d| PyRep::Integer(d as i64))
                .collect()
        } else {
            crate::services::pve_expeditions::get_escalating_path_dungeons_entered(reg, char_id)
        }
    });
    Ok(PyRep::List(entered))
}

use crate::router::rpc_registry::{
    rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry, RpcSceneClass,
};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_pve_exploration(ctx, session, service, method, args, kwargs))
}

fn dispatch_activate_acceleration_gate<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a crate::router::BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(async move {
        if let Some(res) =
            handle_pve_exploration(ctx, session, service, method, args, kwargs).await
        {
            return Some(res);
        }
        if service == "keeper" {
            if let Some(res) =
                crate::services::agents_missions::agents_standings_arcs::handle_extended_with_bound(
                    ctx,
                    session,
                    bound_entry,
                    service,
                    method,
                    args,
                    kwargs,
                )
                .await
            {
                return Some(res);
            }
        }
        crate::services::fleet_social_scanning::handle_scanning_and_wormholes(
            ctx, session, service, method, args, kwargs,
        )
        .await
    })
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("beyonce", "ActivateAccelerationGate", RpcDispatchHandler::BoundAsync(dispatch_activate_acceleration_gate)),
    rpc_entry("keeper", "ActivateAccelerationGate", RpcDispatchHandler::BoundAsync(dispatch_activate_acceleration_gate)),
    rpc_entry("scanSvc", "GetCombatAnomalyInstances", RpcDispatchHandler::Async(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("scanSvc", "EnterCombatAnomaly", RpcDispatchHandler::Async(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("keeper", "GetDungeonShipRestrictions", RpcDispatchHandler::Async(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("keeper", "CanEnterDungeonInCurrentShip", RpcDispatchHandler::Async(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("keeper", "EnterNextDungeonRoom", RpcDispatchHandler::Async(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("keeper", "GetDungeonInfo", RpcDispatchHandler::Async(dispatch_rpc)).with_scene(RpcSceneClass::InSpace),
    rpc_entry("keeper", "GetDungeonObjectivesData", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonExplorationMgr", "GetMyEscalatingPathDetails", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("scanSvc", "GetMyEscalatingPathDetails", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonExplorationMgr", "GetEscalations", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonExplorationMgr", "GetEscalatingPathDungeonsEntered", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("scanSvc", "GetEscalatingPathDungeonsEntered", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)]
#[path = "pve_exploration_tests.rs"]
mod pve_exploration_tests;

#[cfg(test)]
#[path = "pve_exploration_edges_tests.rs"]
mod pve_exploration_edges_tests;
