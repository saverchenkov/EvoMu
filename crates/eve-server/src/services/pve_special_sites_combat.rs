//! `pve_special_sites_combat` — Special-Site NPC Destruction Handlers (Homefront Operations,
//! Triglavian Sites, Drifter Hives, Abyssal Bioadaptive Caches, and CRAB Rogue Drone Waves).
//!
// parity: feat:pve.homefront-ops, feat:pve.drifter-hives, feat:pve.triglavian-sites

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::pve_incursion_sites::make_site_npc_ball;
#[cfg(any(test, feature = "testkit"))]
use crate::services::pve_special_sites::clear_quasar_domain_blobs;
use crate::services::pve_special_sites::{
    build_special_site_npc_combat_state, deposit_loot_allocating_in_snapshot,
    iter_quasar_domain_blobs, quasar_blob_key, record_triglavian_destroyed_escort,
    resolve_triglavian_loot_types, triglavian_site_position, with_pve_special_reg,
    with_pve_special_reg_db, DrifterHiveRecord,
};
use eve_db::{IskCents, WorldRepository};
use eve_sde::SolarSystemId;
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(any(test, feature = "testkit"))]
use std::collections::HashMap;
use std::sync::Arc;
#[cfg(any(test, feature = "testkit"))]
use std::sync::Weak;

type CharacterId = i64;

const LEGACY_SEASONAL_DETAILS_NOTE_ID: i64 = -8_300_000_000_001;
const LEGACY_SEASONAL_COOLDOWN_NOTE_ID: i64 = -8_300_000_000_002;
const SEASONAL_DETAILS_DOMAIN: &str = "seasonal_site_details";
const SEASONAL_COOLDOWN_DOMAIN: &str = "seasonal_site_cooldown";
pub const SEASONAL_RESPAWN_COOLDOWN_SECS: u64 = 1_800;

pub(crate) const LEGACY_FIXED_SEASONAL_SITE_POSITION: [f64; 3] = [1.5e11, 2.0e10, -1.0e11];

pub(crate) fn is_unmigrated_seasonal_site_position(pos: [f64; 3]) -> bool {
    !pos.iter().all(|v| v.is_finite())
        || pos == [0.0, 0.0, 0.0]
        || pos == LEGACY_FIXED_SEASONAL_SITE_POSITION
}

pub(crate) fn find_seasonal_anomaly_position_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sys_id: SolarSystemId,
    dungeon_id: u32,
    instance_id: i64,
) -> Option<[f64; 3]> {
    let anom_id = format!("dng-{dungeon_id}-{instance_id}");
    snap.cosmic_anomalies
        .get(&sys_id)
        .and_then(|list| list.iter().find(|a| a.anomaly_id == anom_id))
        .map(|a| a.position)
}

pub(crate) fn derive_fallback_seasonal_site_position(
    sde: &eve_sde::SdeRegistry,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> [f64; 3] {
    let slot = (instance_id.unsigned_abs() % 1_000) as usize;
    let au_scale = 0.35 + 0.15 * ((slot % 3) as f64);
    crate::services::sov_fw_insurgency::derive_system_site_position(sde, sys_id, slot, au_scale)
}

pub(crate) fn resolve_canonical_seasonal_site_position(
    sde: &eve_sde::SdeRegistry,
    sys_id: SolarSystemId,
    instance_id: i64,
    details: Option<&SeasonalSiteDetails>,
    anom_position: Option<[f64; 3]>,
) -> [f64; 3] {
    details
        .map(|d| d.site_position)
        .filter(|pos| !is_unmigrated_seasonal_site_position(*pos))
        .or_else(|| anom_position.filter(|pos| !is_unmigrated_seasonal_site_position(*pos)))
        .unwrap_or_else(|| derive_fallback_seasonal_site_position(sde, sys_id, instance_id))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SeasonalSiteDetails {
    pub instance_id: i64,
    pub season_theme: String,
    pub dungeon_id: u32,
    pub dungeon_name: String,
    #[serde(default)]
    pub faction_id: u32,
    pub boss_type_id: u32,
    pub escort_type_id: u32,
    pub relay_ball_id: i64,
    pub relay_type_id: u32,
    pub relay_hacked: bool,
    pub exploration_site_id: String,
    pub crate_type_id: u32,
    pub crate_loot_pool: Vec<(u32, i64)>,
    #[serde(default)]
    pub boss_defeated: bool,
    #[serde(default)]
    pub defeated_escort_ball_ids: Vec<i64>,
    #[serde(default)]
    pub site_position: [f64; 3],
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct SeasonalSystemCooldown {
    #[serde(default)]
    pub(crate) until_sec: u64,
    #[serde(default)]
    pub(crate) spawn_seq: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub(crate) struct SeasonalCooldownStore {
    #[serde(default)]
    pub(crate) until_by_system: BTreeMap<SolarSystemId, u64>,
    #[serde(default)]
    pub(crate) spawn_seq_by_system: BTreeMap<SolarSystemId, usize>,
}

fn try_load_legacy_seasonal_cooldown_store(
    snap: &eve_db::WorldStateSnapshot,
) -> Result<Option<SeasonalCooldownStore>, String> {
    crate::services::pve_special_sites::try_load_json_owner_note(
        snap,
        LEGACY_SEASONAL_COOLDOWN_NOTE_ID,
    )
}

pub(crate) fn try_load_seasonal_system_cooldown(
    snap: &eve_db::WorldStateSnapshot,
    sys_id: SolarSystemId,
) -> Result<SeasonalSystemCooldown, String> {
    if let Some(raw) = snap
        .quasar_state_blobs
        .get(&quasar_blob_key(SEASONAL_COOLDOWN_DOMAIN, &sys_id))
    {
        return serde_json::from_str::<SeasonalSystemCooldown>(raw)
            .map_err(|err| format!("corrupt seasonal cooldown for system {sys_id}: {err}"));
    }
    if let Some(legacy) = try_load_legacy_seasonal_cooldown_store(snap)? {
        let until_sec = legacy.until_by_system.get(&sys_id).copied().unwrap_or(0);
        let spawn_seq = legacy.spawn_seq_by_system.get(&sys_id).copied().unwrap_or(0);
        if until_sec > 0 || spawn_seq > 0 {
            return Ok(SeasonalSystemCooldown {
                until_sec,
                spawn_seq,
            });
        }
    }
    Ok(SeasonalSystemCooldown::default())
}

pub(crate) fn try_save_seasonal_system_cooldown(
    snap: &mut eve_db::WorldStateSnapshot,
    sys_id: SolarSystemId,
    entry: &SeasonalSystemCooldown,
) -> Result<(), String> {
    let key = quasar_blob_key(SEASONAL_COOLDOWN_DOMAIN, &sys_id);
    let entry_json = if entry.until_sec == 0 && entry.spawn_seq == 0 {
        None
    } else {
        Some(serde_json::to_string(entry).map_err(|err| {
            format!("failed serializing seasonal cooldown for system {sys_id}: {err}")
        })?)
    };

    // Parse and serialize any legacy owner_note siblings BEFORE mutating `snap.quasar_state_blobs`.
    let mut migrated_siblings: Vec<(String, String)> = Vec::new();
    let has_legacy_note = snap.owner_notes.contains_key(&LEGACY_SEASONAL_COOLDOWN_NOTE_ID);
    if has_legacy_note {
        if let Some(legacy) = try_load_legacy_seasonal_cooldown_store(snap)? {
            let mut systems: Vec<SolarSystemId> = legacy
                .until_by_system
                .keys()
                .chain(legacy.spawn_seq_by_system.keys())
                .copied()
                .filter(|&rem_sys| rem_sys != sys_id)
                .collect();
            systems.sort_unstable();
            systems.dedup();
            for rem_sys in systems {
                let rem_key = quasar_blob_key(SEASONAL_COOLDOWN_DOMAIN, &rem_sys);
                if snap.quasar_state_blobs.contains_key(&rem_key) {
                    continue;
                }
                let rem_entry = SeasonalSystemCooldown {
                    until_sec: legacy.until_by_system.get(&rem_sys).copied().unwrap_or(0),
                    spawn_seq: legacy.spawn_seq_by_system.get(&rem_sys).copied().unwrap_or(0),
                };
                if rem_entry.until_sec > 0 || rem_entry.spawn_seq > 0 {
                    let rem_json = serde_json::to_string(&rem_entry).map_err(|err| {
                        format!("failed migrating seasonal cooldown for system {rem_sys}: {err}")
                    })?;
                    migrated_siblings.push((rem_key, rem_json));
                }
            }
        }
    }

    match entry_json {
        Some(json) => {
            snap.quasar_state_blobs.insert(key, json);
        }
        None => {
            snap.quasar_state_blobs.remove(&key);
        }
    }
    if has_legacy_note {
        snap.owner_notes.remove(&LEGACY_SEASONAL_COOLDOWN_NOTE_ID);
        for (sib_key, sib_json) in migrated_siblings {
            snap.quasar_state_blobs.entry(sib_key).or_insert(sib_json);
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn load_seasonal_cooldown_store(
    snap: &eve_db::WorldStateSnapshot,
) -> SeasonalCooldownStore {
    let mut store = match try_load_legacy_seasonal_cooldown_store(snap) {
        Ok(Some(legacy)) => legacy,
        Ok(None) => SeasonalCooldownStore::default(),
        Err(err) => {
            tracing::error!(error = %err, "Failed decoding legacy seasonal cooldown note");
            SeasonalCooldownStore::default()
        }
    };
    for (key, raw) in iter_quasar_domain_blobs(snap, SEASONAL_COOLDOWN_DOMAIN) {
        let Ok(sys_id) = key.parse::<SolarSystemId>() else {
            continue;
        };
        match serde_json::from_str::<SeasonalSystemCooldown>(raw) {
            Ok(entry) => {
                if entry.until_sec > 0 {
                    store.until_by_system.insert(sys_id, entry.until_sec);
                } else {
                    store.until_by_system.remove(&sys_id);
                }
                if entry.spawn_seq > 0 {
                    store.spawn_seq_by_system.insert(sys_id, entry.spawn_seq);
                } else {
                    store.spawn_seq_by_system.remove(&sys_id);
                }
            }
            Err(err) => {
                tracing::error!(system_id = sys_id, error = %err, "Failed decoding seasonal cooldown row");
            }
        }
    }
    store
}

#[cfg(test)]
pub(crate) fn save_seasonal_cooldown_store(
    snap: &mut eve_db::WorldStateSnapshot,
    store: &SeasonalCooldownStore,
) {
    snap.owner_notes.remove(&LEGACY_SEASONAL_COOLDOWN_NOTE_ID);
    clear_quasar_domain_blobs(snap, SEASONAL_COOLDOWN_DOMAIN);
    let mut systems: Vec<SolarSystemId> = store
        .until_by_system
        .keys()
        .chain(store.spawn_seq_by_system.keys())
        .copied()
        .collect();
    systems.sort_unstable();
    systems.dedup();
    for sys_id in systems {
        let entry = SeasonalSystemCooldown {
            until_sec: store.until_by_system.get(&sys_id).copied().unwrap_or(0),
            spawn_seq: store.spawn_seq_by_system.get(&sys_id).copied().unwrap_or(0),
        };
        if let Err(err) = try_save_seasonal_system_cooldown(snap, sys_id, &entry) {
            tracing::error!(system_id = sys_id, error = %err, "Failed saving seasonal cooldown row");
        }
    }
}

pub(crate) fn try_load_seasonal_site_detail(
    snap: &eve_db::WorldStateSnapshot,
    instance_id: i64,
) -> Result<Option<SeasonalSiteDetails>, String> {
    if let Some(raw) = snap
        .quasar_state_blobs
        .get(&quasar_blob_key(SEASONAL_DETAILS_DOMAIN, &instance_id))
    {
        return serde_json::from_str::<SeasonalSiteDetails>(raw)
            .map(Some)
            .map_err(|err| format!("corrupt seasonal details for instance {instance_id}: {err}"));
    }
    if let Some(legacy) = crate::services::pve_special_sites::try_load_json_owner_note::<
        BTreeMap<i64, SeasonalSiteDetails>,
    >(snap, LEGACY_SEASONAL_DETAILS_NOTE_ID)?
    {
        return Ok(legacy.get(&instance_id).cloned());
    }
    Ok(None)
}

fn prepare_legacy_seasonal_details_migration(
    snap: &eve_db::WorldStateSnapshot,
    exclude_instance_id: Option<i64>,
) -> Result<(bool, Vec<(String, String)>), String> {
    if !snap.owner_notes.contains_key(&LEGACY_SEASONAL_DETAILS_NOTE_ID) {
        return Ok((false, Vec::new()));
    }
    let Some(legacy) = crate::services::pve_special_sites::try_load_json_owner_note::<
        BTreeMap<i64, SeasonalSiteDetails>,
    >(snap, LEGACY_SEASONAL_DETAILS_NOTE_ID)?
    else {
        return Ok((true, Vec::new()));
    };
    let mut migrated = Vec::new();
    for (map_key, d) in &legacy {
        if exclude_instance_id == Some(*map_key) {
            continue;
        }
        let sib_key = quasar_blob_key(SEASONAL_DETAILS_DOMAIN, map_key);
        // Never overwrite newer per-site quasar_state_blobs rows with older legacy owner_notes entries.
        if !snap.quasar_state_blobs.contains_key(&sib_key) {
            let sib_json = serde_json::to_string(d).map_err(|err| {
                format!("failed migrating seasonal details for instance {map_key}: {err}")
            })?;
            migrated.push((sib_key, sib_json));
        }
    }
    Ok((true, migrated))
}

pub(crate) fn try_save_seasonal_site_detail(
    snap: &mut eve_db::WorldStateSnapshot,
    details: &SeasonalSiteDetails,
) -> Result<(), String> {
    let json = serde_json::to_string(details).map_err(|err| {
        format!(
            "failed serializing seasonal details for instance {}: {err}",
            details.instance_id
        )
    })?;
    let (has_legacy, migrated) =
        prepare_legacy_seasonal_details_migration(snap, Some(details.instance_id))?;
    if has_legacy {
        snap.owner_notes.remove(&LEGACY_SEASONAL_DETAILS_NOTE_ID);
        for (sib_key, sib_json) in migrated {
            snap.quasar_state_blobs.entry(sib_key).or_insert(sib_json);
        }
    }
    snap.quasar_state_blobs.insert(
        quasar_blob_key(SEASONAL_DETAILS_DOMAIN, &details.instance_id),
        json,
    );
    Ok(())
}

pub(crate) fn remove_seasonal_site_detail(
    snap: &mut eve_db::WorldStateSnapshot,
    instance_id: i64,
) -> Result<Option<SeasonalSiteDetails>, String> {
    let existing = try_load_seasonal_site_detail(snap, instance_id)?;
    let (has_legacy, migrated) =
        prepare_legacy_seasonal_details_migration(snap, Some(instance_id))?;
    snap.quasar_state_blobs
        .remove(&quasar_blob_key(SEASONAL_DETAILS_DOMAIN, &instance_id));
    if has_legacy {
        snap.owner_notes.remove(&LEGACY_SEASONAL_DETAILS_NOTE_ID);
        for (sib_key, sib_json) in migrated {
            snap.quasar_state_blobs.entry(sib_key).or_insert(sib_json);
        }
    }
    Ok(existing)
}

#[cfg(test)]
pub(crate) fn try_load_seasonal_site_details_map(
    snap: &eve_db::WorldStateSnapshot,
) -> Result<BTreeMap<i64, SeasonalSiteDetails>, String> {
    let mut map = crate::services::pve_special_sites::try_load_json_owner_note::<
        BTreeMap<i64, SeasonalSiteDetails>,
    >(snap, LEGACY_SEASONAL_DETAILS_NOTE_ID)?
    .unwrap_or_default();
    for (key, raw) in iter_quasar_domain_blobs(snap, SEASONAL_DETAILS_DOMAIN) {
        let iid = key
            .parse::<i64>()
            .map_err(|err| format!("invalid seasonal details key '{key}': {err}"))?;
        let details = serde_json::from_str::<SeasonalSiteDetails>(raw)
            .map_err(|err| format!("corrupt seasonal details for instance {iid}: {err}"))?;
        map.insert(iid, details);
    }
    Ok(map)
}

pub fn load_seasonal_site_details_map(
    snap: &eve_db::WorldStateSnapshot,
) -> BTreeMap<i64, SeasonalSiteDetails> {
    let mut map = match crate::services::pve_special_sites::try_load_json_owner_note::<
        BTreeMap<i64, SeasonalSiteDetails>,
    >(snap, LEGACY_SEASONAL_DETAILS_NOTE_ID)
    {
        Ok(Some(legacy)) => legacy,
        Ok(None) => BTreeMap::new(),
        Err(err) => {
            tracing::error!(error = %err, "Failed decoding legacy seasonal details note");
            BTreeMap::new()
        }
    };
    for (key, raw) in iter_quasar_domain_blobs(snap, SEASONAL_DETAILS_DOMAIN) {
        let Ok(iid) = key.parse::<i64>() else {
            continue;
        };
        match serde_json::from_str::<SeasonalSiteDetails>(raw) {
            Ok(details) => {
                map.insert(iid, details);
            }
            Err(err) => {
                tracing::error!(instance_id = iid, error = %err, "Failed decoding seasonal site details row");
            }
        }
    }
    map
}

#[cfg(any(test, feature = "testkit"))]
pub fn save_seasonal_site_details_map(
    snap: &mut eve_db::WorldStateSnapshot,
    map: &BTreeMap<i64, SeasonalSiteDetails>,
) {
    snap.owner_notes.remove(&LEGACY_SEASONAL_DETAILS_NOTE_ID);
    clear_quasar_domain_blobs(snap, SEASONAL_DETAILS_DOMAIN);
    for details in map.values() {
        if let Err(err) = try_save_seasonal_site_detail(snap, details) {
            tracing::error!(
                instance_id = details.instance_id,
                error = %err,
                "Failed saving seasonal site details row"
            );
        }
    }
}

pub fn get_seasonal_site_details(
    ctx: &ServerContext,
    instance_id: i64,
) -> Option<SeasonalSiteDetails> {
    ctx.db.with_snapshot(|snap| {
        match try_load_seasonal_site_detail(snap, instance_id) {
            Ok(opt) => opt,
            Err(err) => {
                tracing::error!(instance_id, error = %err, "Failed loading seasonal site details");
                None
            }
        }
    })
}

pub(crate) fn mutate_seasonal_exploration_reg_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    now_sec: u64,
    f: impl FnOnce(&mut crate::services::pve_exploration::PveExplorationRegistry) -> bool,
) -> Result<(), String> {
    use crate::services::pve_exploration::{PveExplorationRegistry, PVE_EXPLORATION_NOTE_ID};

    if let Some(note) = snap.owner_notes.get_mut(&PVE_EXPLORATION_NOTE_ID) {
        let mut exp_reg = serde_json::from_str::<PveExplorationRegistry>(&note.note)
            .map_err(|e| format!("failed to parse exploration registry: {e}"))?;
        if f(&mut exp_reg) {
            note.note = serde_json::to_string(&exp_reg)
                .map_err(|e| format!("failed to serialize exploration registry: {e}"))?;
            note.timestamp_unix = now_sec;
        }
    } else {
        let mut exp_reg = PveExplorationRegistry::default();
        if f(&mut exp_reg) {
            let new_json = serde_json::to_string(&exp_reg)
                .map_err(|e| format!("failed to serialize exploration registry: {e}"))?;
            snap.owner_notes.insert(
                PVE_EXPLORATION_NOTE_ID,
                eve_db::OwnerNoteRecord {
                    note_id: PVE_EXPLORATION_NOTE_ID,
                    character_id: -82,
                    item_id: 0,
                    label: "pve_exploration_registry".into(),
                    note: new_json,
                    timestamp_unix: now_sec,
                },
            );
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "testkit"))]
const SEASONAL_SYSTEM_LOCKS_SLOT_KEY: &str = "pve_special_sites_seasonal_system_locks";

#[cfg(any(test, feature = "testkit"))]
struct SeasonalSystemLocksSlot {
    locks: std::sync::Mutex<HashMap<SolarSystemId, Weak<tokio::sync::Mutex<()>>>>,
}

#[cfg(any(test, feature = "testkit"))]
impl SeasonalSystemLocksSlot {
    fn new() -> Self {
        Self {
            locks: std::sync::Mutex::new(HashMap::new()),
        }
    }
}

#[cfg(any(test, feature = "testkit"))]
pub(crate) fn seasonal_system_lock(
    db: &Arc<WorldRepository>,
    sys_id: SolarSystemId,
) -> Arc<tokio::sync::Mutex<()>> {
    let slot = db.get_or_init_transient_runtime_slot(
        SEASONAL_SYSTEM_LOCKS_SLOT_KEY,
        SeasonalSystemLocksSlot::new,
    );
    let mut guard = slot.locks.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(arc) = guard.get(&sys_id).and_then(Weak::upgrade) {
        return arc;
    }
    if guard.len() > 256 {
        guard.retain(|_, lock| lock.strong_count() > 0);
    }
    let arc = Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(sys_id, Arc::downgrade(&arc));
    arc
}

pub fn seasonal_site_valid_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sys_id: SolarSystemId,
    site: &crate::services::pve_special_sites::SeasonalEventSiteRecord,
    active_season_id: Option<i64>,
    now_ft: i64,
    now_sec: u64,
) -> bool {
    if site.completed
        || !active_season_id.is_some_and(|sid| site.season_id == sid)
        || now_ft < site.window_start_ft
        || now_ft > site.window_end_ft
    {
        return false;
    }
    let anom_id = format!("dng-{}-{}", site.dungeon_id, site.instance_id);
    snap.cosmic_anomalies.get(&sys_id).is_some_and(|anoms| {
        anoms.iter().any(|a| {
            a.anomaly_id == anom_id
                && a.anomaly_type == "SeasonalEventSite"
                && !a.cleared
                && now_sec < a.created_unix.saturating_add(a.lifetime_seconds)
        })
    })
}

pub(crate) fn remove_seasonal_exploration_sites_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sys_id: SolarSystemId,
    now_sec: u64,
    exp_ids: &[String],
    extra_can_ids: &[i64],
) -> Result<(), String> {
    if exp_ids.is_empty() && extra_can_ids.is_empty() {
        return Ok(());
    }
    mutate_seasonal_exploration_reg_in_snap(snap, now_sec, |reg| {
        let mut changed = false;
        let mut can_ids: std::collections::BTreeSet<i64> =
            extra_can_ids.iter().copied().filter(|&id| id != 0).collect();
        if let Some(sites) = reg.sites_by_system.get_mut(&sys_id) {
            let before = sites.len();
            for s in sites.iter() {
                if exp_ids.contains(&s.site_id) {
                    can_ids.extend(s.hackable_can_ids.iter().copied().filter(|&id| id != 0));
                }
            }
            sites.retain(|s| !exp_ids.contains(&s.site_id));
            if sites.len() != before {
                changed = true;
            }
        }
        if !can_ids.is_empty() || !exp_ids.is_empty() {
            let before_hacked = reg.hacked_containers.len();
            reg.hacked_containers
                .retain(|&(s_id, cid)| !(s_id == sys_id && can_ids.contains(&cid)));
            let before_fail = reg.failure_counts.len();
            reg.failure_counts
                .retain(|&(s_id, cid), _| !(s_id == sys_id && can_ids.contains(&cid)));
            let before_games = reg.hacking_games.len();
            reg.hacking_games.retain(|&(_, cid), sess| {
                !can_ids.contains(&cid)
                    && !(sess.solar_system_id == sys_id && exp_ids.contains(&sess.site_id))
            });
            let before_repair = reg.self_repair_turns.len();
            reg.self_repair_turns
                .retain(|&(_, cid), _| !can_ids.contains(&cid));
            if reg.hacked_containers.len() != before_hacked
                || reg.failure_counts.len() != before_fail
                || reg.hacking_games.len() != before_games
                || reg.self_repair_turns.len() != before_repair
            {
                changed = true;
            }
        }
        changed
    })
}

// DERIVED: Theme classification and SDE keyword mapping when FSD season metadata provides only
// season_id and season_name.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeasonTheme {
    CrimsonHarvest,
    WinterNexus,
    GuardiansGala,
    LiberationDay,
}

impl SeasonTheme {
    fn from_season(season: &eve_db::SeasonConfig) -> Self {
        let lower = season.season_name.to_lowercase();
        if lower.contains("winter") || lower.contains("wightstorm") || season.season_id == 2 {
            Self::WinterNexus
        } else if lower.contains("gala") || lower.contains("guardian") {
            Self::GuardiansGala
        } else if lower.contains("liberation") || lower.contains("minmatar") {
            Self::LiberationDay
        } else {
            Self::CrimsonHarvest
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CrimsonHarvest => "Crimson Harvest",
            Self::WinterNexus => "Winter Nexus",
            Self::GuardiansGala => "Guardian's Gala",
            Self::LiberationDay => "Liberation Day",
        }
    }

    fn dungeon_keywords(self) -> &'static [&'static str] {
        match self {
            Self::CrimsonHarvest => &["crimson", "tetrimon"],
            Self::WinterNexus => &["wightstorm", "winter"],
            Self::GuardiansGala => &["gala"],
            Self::LiberationDay => &["liberation"],
        }
    }

    fn crate_keywords(self) -> &'static [&'static str] {
        match self {
            Self::CrimsonHarvest => &["crimson", "tetrimon", "halloween", "headhunter"],
            Self::WinterNexus => &["winter", "wightstorm", "yoiul", "chilling"],
            Self::GuardiansGala => &["gala"],
            Self::LiberationDay => &["liberation", "minmatar"],
        }
    }

    fn npc_keywords_for_dungeon(
        self,
        dungeon_name: &str,
    ) -> (&'static [&'static str], &'static [&'static str]) {
        let lower_dname = dungeon_name.to_lowercase();
        match self {
            Self::CrimsonHarvest if lower_dname.contains("tetrimon") => {
                (&["tetrimon"], &["tetrimon"])
            }
            Self::CrimsonHarvest => (&["harvest", "blood raider", "tetrimon"], &["crimson harvest", "tetrimon"]),
            Self::WinterNexus => (&["direwight", "frostwight", "wightstorm", "sansha"], &["wightstorm"]),
            Self::GuardiansGala => (&["gala", "guardian angels"], &["gala"]),
            Self::LiberationDay => (&["republic ", "minmatar", "tetrimon"], &["network node", "com tower", "data"]),
        }
    }
}

pub(crate) struct ResolvedSeasonalSpec {
    pub(crate) theme: SeasonTheme,
    pub(crate) dungeon_id: u32,
    pub(crate) dungeon_name: String,
    pub(crate) faction_id: u32,
    pub(crate) boss_type_id: u32,
    pub(crate) escort_type_id: u32,
    pub(crate) relay_type_id: u32,
    pub(crate) crate_type_id: u32,
    pub(crate) crate_loot_pool: Vec<(u32, i64)>,
    pub(crate) reward_isk: i64,
    pub(crate) reward_points: i64,
}

fn first_known_type(sde: &eve_sde::SdeRegistry, candidates: &[u32]) -> Option<u32> {
    candidates
        .iter()
        .copied()
        .find(|tid| sde.types.contains_key(tid))
}

fn find_sde_npc_by_keywords_and_groups(
    sde: &eve_sde::SdeRegistry,
    keywords: &[&str],
    group_tiers: &[u32],
    exclude_keywords: &[&str],
) -> Option<u32> {
    for &gid in group_tiers {
        let mut best: Option<u32> = None;
        for t in sde.types.values() {
            if t.category_id != 11 || t.group_id != gid {
                continue;
            }
            let lower = t.name.to_lowercase();
            if exclude_keywords.iter().any(|ex| lower.contains(ex)) {
                continue;
            }
            if keywords.is_empty() || keywords.iter().any(|kw| lower.contains(kw)) {
                best = Some(best.map_or(t.type_id, |prev| prev.min(t.type_id)));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

fn find_sde_relay_type(sde: &eve_sde::SdeRegistry, keywords: &[&str]) -> Option<u32> {
    for allow_any_name in [false, true] {
        let mut best: Option<u32> = None;
        for t in sde.types.values() {
            if t.category_id != 11 || !matches!(t.group_id, 306 | 1207) {
                continue;
            }
            let lower = t.name.to_lowercase();
            if lower.contains("old content") {
                continue;
            }
            if allow_any_name || keywords.iter().any(|kw| lower.contains(kw)) {
                best = Some(best.map_or(t.type_id, |prev| prev.min(t.type_id)));
            }
        }
        if best.is_some() {
            return best;
        }
    }
    None
}

// DERIVED: Priority tiers for seasonal booster selection (theme/cerebral > combat drugs >
// any published group_id=303 booster) when crate loot tables lack tagged seasonal boosters.
fn resolve_seasonal_booster_type_id(
    sde: &eve_sde::SdeRegistry,
    season_theme: &str,
) -> Option<u32> {
    let lower_theme = season_theme.to_lowercase();
    let theme_terms: &[&str] = if lower_theme.contains("winter") {
        &["winter", "wightstorm", "yoiul", "cerebral"]
    } else if lower_theme.contains("gala") {
        &["gala", "cerebral"]
    } else if lower_theme.contains("liberation") {
        &["liberation", "cerebral"]
    } else {
        &["crimson", "tetrimon", "cerebral"]
    };
    let is_valid_booster = |t: &eve_sde::InvType| -> bool {
        if t.group_id != 303 || !t.published {
            return false;
        }
        let lower = t.name.to_lowercase();
        !lower.contains("expired") && !lower.contains("qa ") && !lower.contains("serenity")
    };
    let mut theme_preferred: Option<u32> = None;
    let mut combat_preferred: Option<u32> = None;
    let mut fallback: Option<u32> = None;
    for t in sde.types.values() {
        if !is_valid_booster(t) {
            continue;
        }
        fallback = Some(fallback.map_or(t.type_id, |prev| prev.min(t.type_id)));
        let lower = t.name.to_lowercase();
        if theme_terms.iter().any(|kw| lower.contains(kw)) {
            theme_preferred = Some(theme_preferred.map_or(t.type_id, |prev| prev.min(t.type_id)));
        } else if lower.contains("pyrolancea") || lower.contains("blue pill") {
            combat_preferred = Some(combat_preferred.map_or(t.type_id, |prev| prev.min(t.type_id)));
        }
    }
    theme_preferred.or(combat_preferred).or(fallback)
}

pub(crate) fn resolve_loot_container_type_id(sde: &eve_sde::SdeRegistry) -> u32 {
    if let Some(tid) = sde
        .types
        .values()
        .filter(|t| {
            t.group_id == 12
                && t.category_id == 2
                && t.name.to_lowercase().contains("cargo container")
        })
        .map(|t| t.type_id)
        .min()
    {
        return tid;
    }
    first_known_type(sde, &[23, 3293]).unwrap_or(23)
}

pub(crate) fn resolve_seasonal_event_spec(
    sde: &eve_sde::SdeRegistry,
    season: &eve_db::SeasonConfig,
    sys_id: SolarSystemId,
) -> ResolvedSeasonalSpec {
    let theme = SeasonTheme::from_season(season);
    let dng_keywords = theme.dungeon_keywords();
    let mut matching_dungeons: Vec<(u32, String, Option<u32>, Option<u32>, Option<u32>)> = sde
        .dungeons
        .values()
        .filter(|d| {
            if !d.archetype_id.is_some_and(|a| matches!(a, 24 | 31 | 45)) {
                return false;
            }
            let lower = d.name.to_lowercase();
            let excluded = lower.contains("do not translate")
                || lower.contains("spawner")
                || lower.contains("arena")
                || lower.contains("proving")
                || lower.contains("supply depot")
                || lower.contains("drudge")
                || lower.contains("anchorage")
                || lower.contains("hub");
            !excluded && dng_keywords.iter().any(|kw| lower.contains(kw))
        })
        .map(|d| {
            (
                d.dungeon_id,
                d.name.trim().to_string(),
                d.faction_id,
                d.difficulty,
                d.archetype_id,
            )
        })
        .collect();
    if matching_dungeons.is_empty() {
        matching_dungeons = sde
            .dungeons
            .values()
            .filter(|d| d.archetype_id == Some(45))
            .map(|d| {
                (
                    d.dungeon_id,
                    d.name.trim().to_string(),
                    d.faction_id,
                    d.difficulty,
                    d.archetype_id,
                )
            })
            .collect();
    }
    matching_dungeons.sort_by_key(|(did, _, _, _, _)| *did);

    let (dungeon_id, dungeon_name, dungeon_faction_id, dungeon_difficulty, dungeon_archetype) =
        if !matching_dungeons.is_empty() {
            let pick_idx = (sys_id as usize + season.season_id.unsigned_abs() as usize)
                % matching_dungeons.len();
            matching_dungeons[pick_idx].clone()
        } else {
            (
                8_923,
                format!("{} Site", theme.label()),
                None,
                Some(3),
                Some(24),
            )
        };

    let (npc_keywords, relay_keywords) = theme.npc_keywords_for_dungeon(&dungeon_name);
    let npc_exclude = &["relay", "node", "array", "tower", "databank", "hub", "can", "sentry", "spawn"];
    let boss_type_id = find_sde_npc_by_keywords_and_groups(
        sde,
        npc_keywords,
        &[1667, 1666, 553, 552],
        npc_exclude,
    )
    .or_else(|| find_sde_npc_by_keywords_and_groups(sde, &[], &[1667, 553, 552], npc_exclude))
    .unwrap_or(56_676);

    let escort_type_id = find_sde_npc_by_keywords_and_groups(
        sde,
        npc_keywords,
        &[1568, 1664, 1665, 1666, 550, 551, 552],
        npc_exclude,
    )
    .or_else(|| find_sde_npc_by_keywords_and_groups(sde, &[], &[1568, 1664, 550, 551], npc_exclude))
    .unwrap_or(boss_type_id);

    let relay_type_id = find_sde_relay_type(sde, relay_keywords)
        .unwrap_or_else(|| first_known_type(sde, &[23]).unwrap_or(23));

    let crate_tables = crate::services::season_fsd::fsd_crate_loot_tables(sde);
    let crate_kws = theme.crate_keywords();
    let picked_crate = crate_tables
        .keys()
        .copied()
        .find(|tid| {
            sde.types.get(tid).is_some_and(|t| {
                let lower = t.name.to_lowercase();
                t.published
                    && !lower.contains("expired")
                    && crate_kws.iter().any(|kw| lower.contains(kw))
            })
        })
        .or_else(|| crate_tables.keys().copied().next())
        .or_else(|| {
            sde.types
                .values()
                .filter(|t| {
                    t.published
                        && t.group_id == 1194
                        && !t.name.to_lowercase().contains("expired")
                })
                .map(|t| t.type_id)
                .min()
        })
        .or_else(|| first_known_type(sde, &[2048, 34]))
        .unwrap_or(34);
    let crate_loot_pool: Vec<(u32, i64)> = crate_tables
        .get(&picked_crate)
        .map(|entries| {
            entries
                .iter()
                .filter(|(tid, qty, _)| *qty > 0 && sde.types.contains_key(tid))
                .take(2)
                .map(|(tid, qty, _)| (*tid, *qty))
                .collect()
        })
        .unwrap_or_default();
    let fsd_defs = crate::services::season_fsd::fsd_challenge_definitions(sde);
    let did_i64 = i64::from(dungeon_id);
    let reward_points = fsd_defs
        .iter()
        .find(|d| {
            d.points > 0
                && d.event_conditions
                    .values()
                    .any(|vals| vals.contains(&did_i64))
        })
        .or_else(|| {
            fsd_defs.iter().find(|d| {
                !d.is_dormant
                    && d.points > 0
                    && matches!(d.event_type.as_str(), "destroyHostileNPC" | "completeDungeon")
            })
        })
        .or_else(|| fsd_defs.iter().find(|d| !d.is_dormant && d.points > 0))
        .map(|d| d.points)
        .unwrap_or(30);
    let crate_type_id = picked_crate;

    // DERIVED: Integer security-band multipliers (highsec 1x, lowsec 3/2x, null/WH 2x),
    // baseline completion ISK payout (1.5M + difficulty * 250k ISK), archetype difficulty
    // fallbacks, and pirate faction fallbacks when SDE dungeon rows omit them.
    let sec = sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.security_status)
        .unwrap_or(0.5);
    let (sec_num, sec_den): (i64, i64) = if sec >= 0.45 {
        (1, 1)
    } else if sec > 0.0 {
        (3, 2)
    } else {
        (2, 1)
    };
    let difficulty = dungeon_difficulty
        .unwrap_or(match dungeon_archetype {
            Some(31) => 4,
            Some(45) => 2,
            _ => 3,
        })
        .clamp(1, 5);
    let base_isk: i64 = 1_500_000 + i64::from(difficulty) * 250_000;
    let reward_isk = base_isk * sec_num / sec_den;
    let faction_id = dungeon_faction_id.unwrap_or(match theme {
        SeasonTheme::CrimsonHarvest => 500_012,
        SeasonTheme::WinterNexus => 500_019,
        SeasonTheme::GuardiansGala => 500_020,
        SeasonTheme::LiberationDay => 500_011,
    });

    ResolvedSeasonalSpec {
        theme,
        dungeon_id,
        dungeon_name,
        faction_id,
        boss_type_id,
        escort_type_id,
        relay_type_id,
        crate_type_id,
        crate_loot_pool,
        reward_isk,
        reward_points,
    }
}

pub fn get_drifter_hive_for_system(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> Option<DrifterHiveRecord> {
    with_pve_special_reg(ctx, |reg| reg.drifter_hives.get(&sys_id).cloned())
}

pub fn get_all_drifter_hives(ctx: &ServerContext) -> Vec<DrifterHiveRecord> {
    with_pve_special_reg(ctx, |reg| reg.drifter_hives.values().cloned().collect())
}

pub async fn on_special_site_npc_destroyed_core(
    _systems: &Arc<crate::system_actor::SystemRegistry>,
    db: &Arc<WorldRepository>,
    _sde: &Arc<eve_sde::SdeRegistry>,
    solar_system_id: SolarSystemId,
    npc_ball_id: i64,
    killer_char_id: Option<CharacterId>,
) -> Vec<(CharacterId, f64)> {
    let now_sec = db.clock().now_unix_secs();
    let now_ft = db.clock().now_blueos_filetime_ticks();
    let mut acct_changes = Vec::new();

    // 0. Delegate Homefront Operations entities & structures (even when killer_char_id is None,
    //    e.g., protectee/smuggler/dread destruction or NPC/environment deaths).
    if let Some(hf_accts) = crate::services::pve_homefront_sites::on_homefront_entity_destroyed_core(
        _systems,
        db,
        _sde,
        solar_system_id,
        npc_ball_id,
        killer_char_id,
    )
    .await
    {
        return hf_accts;
    }

    // 1. Check Triglavian sites
    let mut trig_escorts_to_remove = Vec::new();
    let trig_res = db.with_mut_snapshot(|snap| {
        if snap.pve_special_sites.sim_clock_sec < now_sec {
            snap.pve_special_sites.sim_clock_sec = now_sec;
        }
        let mut found = None;
        let mut completed_escorts_to_prune = Vec::new();
        let mut killed_escort_id = None;
        if let Some(list) = snap.pve_special_sites.triglavian_sites.get_mut(&solar_system_id) {
            for site in list.iter_mut() {
                if site.boss_npc_ball_id == npc_ball_id && !site.completed {
                    site.completed = true;
                    trig_escorts_to_remove = site.escort_ball_ids.clone();
                    completed_escorts_to_prune = site.escort_ball_ids.clone();
                    let (g_fac, l_fac) = if site.faction_owner_id == 500_027 {
                        (500_026_i64, 500_027_i64)
                    } else {
                        (500_027_i64, 500_026_i64)
                    };
                    found = Some((
                        site.instance_id,
                        site.base_isk,
                        site.survey_db_drop,
                        g_fac,
                        l_fac,
                        triglavian_site_position(_sde, site),
                    ));
                    break;
                }
            }
            if found.is_none()
                && list
                    .iter()
                    .any(|site| !site.completed && site.escort_ball_ids.contains(&npc_ball_id))
            {
                killed_escort_id = Some(npc_ball_id);
            }
        }
        if !completed_escorts_to_prune.is_empty() {
            crate::services::pve_special_sites::prune_triglavian_destroyed_escorts(
                snap,
                &completed_escorts_to_prune,
            );
        } else if let Some(esc_id) = killed_escort_id {
            record_triglavian_destroyed_escort(snap, esc_id);
        }
        found
    });

    if let Some((_inst_id, base_isk, db_drop, g_fac, l_fac, site_pos)) = trig_res {
        if !trig_escorts_to_remove.is_empty() {
            if let Some(sys_handle) = _systems.get_handle(solar_system_id) {
                for ebid in trig_escorts_to_remove {
                    sys_handle.try_remove_ball(ebid);
                }
            }
        }
        if let Some(cid) = killer_char_id {
            let spawned_cont = db.with_mut_snapshot(|snap| {
                let (new_bal_opt, _) =
                    crate::services::pve_special_sites_ops::apply_triglavian_standings_and_isk(
                        snap,
                        cid,
                        g_fac,
                        l_fac,
                        base_isk,
                        "Triglavian Site Payout",
                    );
                if let Some(nb) = new_bal_opt {
                    acct_changes.push((cid, nb));
                }
                let ship_id = snap
                    .characters
                    .get(&cid)
                    .map(|c| c.active_ship_id)
                    .unwrap_or(0);
                let (survey_tid_opt, nexus_tid_opt) = resolve_triglavian_loot_types(_sde);
                let mut loot_entries = Vec::new();
                if let Some(survey_tid) = survey_tid_opt {
                    loot_entries.push((survey_tid, db_drop as i32));
                }
                if let Some(nexus_tid) = nexus_tid_opt {
                    loot_entries.push((nexus_tid, 2));
                }
                if loot_entries.is_empty() {
                    None
                } else {
                    let (cont_opt, cont_type, _) = deposit_loot_allocating_in_snapshot(
                        snap,
                        _sde,
                        cid,
                        solar_system_id,
                        ship_id,
                        &loot_entries,
                    );
                    cont_opt.map(|cont_id| (cont_id, cont_type))
                }
            });
            if let Some((container_id, cont_type)) = spawned_cont {
                if let Some(sys_handle) = _systems.get_handle(solar_system_id) {
                    if let Err(err) = sys_handle
                        .spawn_ball(make_site_npc_ball(
                            container_id,
                            cont_type,
                            site_pos + DVec3::new(500.0, 0.0, 0.0),
                        ))
                        .await
                    {
                        tracing::warn!(
                            system_id = solar_system_id,
                            container_id,
                            error = %err,
                            "Failed spawning Triglavian site loot container ball"
                        );
                    }
                }
            }
        }
        return acct_changes;
    }

    // 2. Check Drifter Hives
    let drifter_res = with_pve_special_reg_db(db, now_sec, |reg| {
        let mut spawn_next = None;
        let mut hive_loot = None;
        if let Some(hive) = reg.drifter_hives.get_mut(&solar_system_id) {
            if hive.warden_npc_ball_id == npc_ball_id && !hive.cleared {
                hive.cleared = true;
                hive.current_room = hive.total_rooms;
                if let Some(r) = hive.rooms.iter_mut().find(|r| r.room_index == hive.total_rooms) {
                    r.cleared = true;
                    if !r.destroyed_npc_ball_ids.contains(&npc_ball_id) {
                        r.destroyed_npc_ball_ids.push(npc_ball_id);
                    }
                }
                hive_loot = Some(hive.element_type_id);
            } else if !hive.cleared {
                let cur_room_idx = hive.current_room;
                if let Some(r) = hive
                    .rooms
                    .iter_mut()
                    .find(|r| r.room_index == cur_room_idx && !r.cleared)
                {
                    if r.npc_ball_ids.contains(&npc_ball_id) {
                        if !r.destroyed_npc_ball_ids.contains(&npc_ball_id) {
                            r.destroyed_npc_ball_ids.push(npc_ball_id);
                        }
                        let wave_cleared = r
                            .npc_ball_ids
                            .iter()
                            .all(|bid| r.destroyed_npc_ball_ids.contains(bid));
                        if wave_cleared {
                            r.cleared = true;
                            hive.current_room += 1;
                            let next_room_idx = hive.current_room;
                            if let Some(next_r) = hive
                                .rooms
                                .iter()
                                .find(|nr| nr.room_index == next_room_idx)
                                .cloned()
                            {
                                spawn_next = Some(next_r);
                            }
                        }
                    }
                }
            }
        }
        (spawn_next, hive_loot)
    });

    // Abyssal Bioadaptive Cache destroyed: wreck + loot transfer
    crate::services::pve_special_sites_abyssal::on_abyssal_cache_destroyed_core(
        _systems,
        db,
        solar_system_id,
        npc_ball_id,
        killer_char_id,
    )
    .await;
    // CRAB Rogue Drone wave NPC destroyed: advance next wave if cleared early
    crate::services::pve_crab_beacons::on_crab_wave_npc_destroyed(
        _systems,
        db,
        _sde,
        solar_system_id,
        npc_ball_id,
    )
    .await;

    let (spawn_next, hive_loot_elem) = drifter_res;
    if let Some(next_room) = spawn_next {
        if let Some(sys_handle) = _systems.get_handle(solar_system_id) {
            for (&bid, &tid) in next_room.npc_ball_ids.iter().zip(&next_room.npc_type_ids) {
                let Some(spawn_guard) = _systems
                    .begin_special_site_ball_spawn(solar_system_id, bid)
                    .await
                else {
                    continue;
                };
                let cs = build_special_site_npc_combat_state(_sde, tid);
                match sys_handle
                    .spawn_ball_with_combat(
                        make_site_npc_ball(bid, tid, DVec3::new(10_000.0, 0.0, 0.0)),
                        cs,
                    )
                    .await
                {
                    Ok(_) => spawn_guard.confirm(),
                    Err(err) => tracing::warn!(
                        system_id = solar_system_id,
                        ball_id = bid,
                        error = %err,
                        "Failed spawning next Drifter Hive wave NPC ball"
                    ),
                }
            }
            if next_room.beacon_ball_id != 0 {
                if let Some(spawn_guard) = _systems
                    .begin_special_site_ball_spawn(solar_system_id, next_room.beacon_ball_id)
                    .await
                {
                    let mut beacon = make_site_npc_ball(
                        next_room.beacon_ball_id,
                        42_538,
                        DVec3::new(12_000.0, 0.0, 0.0),
                    );
                    beacon.mode = eve_destiny::MovementMode::Rigid;
                    match sys_handle.spawn_ball(beacon).await
                    {
                        Ok(_) => spawn_guard.confirm(),
                        Err(err) => tracing::warn!(
                            system_id = solar_system_id,
                            ball_id = next_room.beacon_ball_id,
                            error = %err,
                            "Failed spawning next Drifter Hive wave beacon ball"
                        ),
                    }
                }
            }
        }
    }

    if let Some(elem_tid) = hive_loot_elem {
        if let Some(cid) = killer_char_id {
            let spawned_cont = db.with_mut_snapshot(|snap| {
                let ship_id = snap
                    .characters
                    .get(&cid)
                    .map(|c| c.active_ship_id)
                    .unwrap_or(0);
                let entries =
                    crate::services::pve_special_sites_ops::drifter_hive_bonus_loot_entries(
                        _sde, elem_tid,
                    );
                let (cont_opt, cont_type, _) = deposit_loot_allocating_in_snapshot(
                    snap,
                    _sde,
                    cid,
                    solar_system_id,
                    ship_id,
                    &entries,
                );
                cont_opt.map(|cont_id| (cont_id, cont_type))
            });
            if let Some((container_id, cont_type)) = spawned_cont {
                if let Some(sys_handle) = _systems.get_handle(solar_system_id) {
                    if let Err(err) = sys_handle
                        .spawn_ball(make_site_npc_ball(
                            container_id,
                            cont_type,
                            DVec3::new(10_500.0, 0.0, 0.0),
                        ))
                        .await
                    {
                        tracing::warn!(
                            system_id = solar_system_id,
                            container_id,
                            error = %err,
                            "Failed spawning Drifter Hive bonus loot container ball"
                        );
                    }
                }
            }
        }
    }

    // 3. Check Seasonal Event sites (single atomic snapshot transaction for expiry/window
    //    validation, objective progress, completion claim, cooldown arming, exploration/anomaly
    //    cleanup, #1032 tracking, and reward payout).
    enum SeasonalKillOutcome {
        PartialProgress,
        ExpiredCleanup {
            balls_to_remove: Vec<i64>,
        },
        Completed {
            acct_change: Option<(CharacterId, f64)>,
            relay_ball_to_remove: Option<i64>,
            container_info: Option<(i64, u32, [f64; 3], CharacterId)>,
        },
    }

    let seasonal_tx: Result<Option<SeasonalKillOutcome>, String> = db.try_with_mut_snapshot(|snap| {
        if snap.pve_special_sites.sim_clock_sec < now_sec {
            snap.pve_special_sites.sim_clock_sec = now_sec;
        }
        let mut matched_idx = None;
        if let Some(list) = snap.pve_special_sites.seasonal_event_sites.get(&solar_system_id) {
            for (idx, site) in list.iter().enumerate() {
                if !site.completed
                    && (site.boss_npc_ball_id == npc_ball_id
                        || site.escort_ball_ids.contains(&npc_ball_id))
                {
                    matched_idx = Some(idx);
                    break;
                }
            }
        }
        let Some(idx) = matched_idx else {
            return Ok(None);
        };

        let active_season_id = active_season_in_snapshot(snap, now_ft).map(|s| s.season_id);
        let site_valid = {
            let site_ref = &snap
                .pve_special_sites
                .seasonal_event_sites
                .get(&solar_system_id)
                .ok_or_else(|| "missing seasonal site list".to_string())?[idx];
            seasonal_site_valid_in_snap(
                snap,
                solar_system_id,
                site_ref,
                active_season_id,
                now_ft,
                now_sec,
            )
        };
        if !site_valid {
            let stale_site = snap
                .pve_special_sites
                .seasonal_event_sites
                .get_mut(&solar_system_id)
                .ok_or_else(|| "missing seasonal site list".to_string())?
                .remove(idx);
            let mut balls_to_remove = vec![stale_site.boss_npc_ball_id];
            balls_to_remove.extend_from_slice(&stale_site.escort_ball_ids);
            let mut exp_ids = vec![format!("SHK-{}-{}", stale_site.dungeon_id, stale_site.instance_id)];
            let mut extra_cans = Vec::new();
            if let Some(stale_details) = remove_seasonal_site_detail(snap, stale_site.instance_id)? {
                if stale_details.relay_ball_id != 0 {
                    balls_to_remove.push(stale_details.relay_ball_id);
                    extra_cans.push(stale_details.relay_ball_id);
                    snap.transient_items.remove(&stale_details.relay_ball_id);
                    snap.item_positions.remove(&stale_details.relay_ball_id);
                }
                if !stale_details.exploration_site_id.is_empty()
                    && !exp_ids.contains(&stale_details.exploration_site_id)
                {
                    exp_ids.push(stale_details.exploration_site_id);
                }
            }
            remove_seasonal_exploration_sites_in_snap(
                snap,
                solar_system_id,
                now_sec,
                &exp_ids,
                &extra_cans,
            )?;
            let anom_key = format!("dng-{}-{}", stale_site.dungeon_id, stale_site.instance_id);
            if let Some(list) = snap.cosmic_anomalies.get_mut(&solar_system_id) {
                list.retain(|a| a.anomaly_id != anom_key);
            }
            snap.combat_crimewatch_state
                .as_inner_mut()
                .record_destroyed_item_id(npc_ball_id);
            crate::services::combat_crimewatch::combat_npc_encounters::record_bounty_credited_ball_in_snap(
                snap,
                npc_ball_id,
            );
            return Ok(Some(SeasonalKillOutcome::ExpiredCleanup { balls_to_remove }));
        }

        let (site_iid, site_did) = {
            let site_ref = &snap
                .pve_special_sites
                .seasonal_event_sites
                .get(&solar_system_id)
                .ok_or_else(|| "missing seasonal site list".to_string())?[idx];
            (site_ref.instance_id, site_ref.dungeon_id)
        };
        let anom_pos = find_seasonal_anomaly_position_in_snap(
            snap,
            solar_system_id,
            site_did,
            site_iid,
        );
        let existing_details = try_load_seasonal_site_detail(snap, site_iid)?;
        let canonical_site_pos = resolve_canonical_seasonal_site_position(
            _sde,
            solar_system_id,
            site_iid,
            existing_details.as_ref(),
            anom_pos,
        );
        let site = &mut snap
            .pve_special_sites
            .seasonal_event_sites
            .get_mut(&solar_system_id)
            .ok_or_else(|| "missing seasonal site list".to_string())?[idx];
        let mut details = existing_details.unwrap_or_else(|| SeasonalSiteDetails {
            instance_id: site.instance_id,
            dungeon_id: site.dungeon_id,
            dungeon_name: site.dungeon_name.clone(),
            boss_type_id: site.boss_type_id,
            crate_type_id: site.loot_type_id,
            site_position: canonical_site_pos,
            ..Default::default()
        });
        if details.site_position != canonical_site_pos {
            details.site_position = canonical_site_pos;
        }

        if site.boss_npc_ball_id == npc_ball_id {
            if details.boss_defeated {
                return Ok(None);
            }
            details.boss_defeated = true;
        } else if site.escort_ball_ids.contains(&npc_ball_id) {
            if details.defeated_escort_ball_ids.contains(&npc_ball_id) {
                return Ok(None);
            }
            details.defeated_escort_ball_ids.push(npc_ball_id);
        }

        let all_escorts_defeated = site
            .escort_ball_ids
            .iter()
            .all(|ebid| details.defeated_escort_ball_ids.contains(ebid));
        if !(details.boss_defeated && all_escorts_defeated) {
            try_save_seasonal_site_detail(snap, &details)?;
            snap.combat_crimewatch_state
                .as_inner_mut()
                .record_destroyed_item_id(npc_ball_id);
            crate::services::combat_crimewatch::combat_npc_encounters::record_bounty_credited_ball_in_snap(
                snap,
                npc_ball_id,
            );
            return Ok(Some(SeasonalKillOutcome::PartialProgress));
        }

        // Full objective completion: claim completion, arm per-system cooldown, clear registries,
        // and disburse all ISK, season points, crate, pool, and booster inside this transaction.
        let did = site.dungeon_id;
        let iid = site.instance_id;
        let dname = site.dungeon_name.clone();
        let reward_isk = site.reward_isk.max(0);
        let reward_points = site.reward_points.max(0);
        let loot_tid = site.loot_type_id;
        let site_position = canonical_site_pos;
        site.completed = true;

        let mut sys_cd = try_load_seasonal_system_cooldown(snap, solar_system_id)?;
        sys_cd.until_sec = now_sec.saturating_add(SEASONAL_RESPAWN_COOLDOWN_SECS);
        try_save_seasonal_system_cooldown(snap, solar_system_id, &sys_cd)?;
        let _ = remove_seasonal_site_detail(snap, iid)?;
        snap.combat_crimewatch_state
            .as_inner_mut()
            .record_destroyed_item_id(npc_ball_id);
        crate::services::combat_crimewatch::combat_npc_encounters::record_bounty_credited_ball_in_snap(
            snap,
            npc_ball_id,
        );

        let mut completed_exp_ids = vec![format!("SHK-{did}-{iid}")];
        if !details.exploration_site_id.is_empty()
            && !completed_exp_ids.contains(&details.exploration_site_id)
        {
            completed_exp_ids.push(details.exploration_site_id.clone());
        }
        let completed_can_ids = if details.relay_ball_id != 0 {
            vec![details.relay_ball_id]
        } else {
            Vec::new()
        };
        remove_seasonal_exploration_sites_in_snap(
            snap,
            solar_system_id,
            now_sec,
            &completed_exp_ids,
            &completed_can_ids,
        )?;

        let anom_key = format!("dng-{did}-{iid}");
        if let Some(list) = snap.cosmic_anomalies.get_mut(&solar_system_id) {
            for a in list.iter_mut() {
                if a.anomaly_id == anom_key {
                    a.cleared = true;
                }
            }
        }
        let relay_ball_to_remove = if details.relay_ball_id != 0 {
            snap.transient_items.remove(&details.relay_ball_id);
            snap.item_positions.remove(&details.relay_ball_id);
            Some(details.relay_ball_id)
        } else {
            None
        };

        let resolved_killer_cid = killer_char_id.filter(|&kid| kid > 0).and_then(|kid| {
            if snap.characters.contains_key(&kid) {
                Some(kid)
            } else {
                snap.characters
                    .values()
                    .find(|c| c.active_ship_id == kid)
                    .map(|c| c.character_id)
            }
        });

        let mut acct_change = None;
        let container_info = if let Some(cid) = resolved_killer_cid {
            let add_cents = IskCents::from_isk(reward_isk);
            let ch = snap
                .characters
                .get_mut(&cid)
                .ok_or_else(|| format!("missing killer character {cid}"))?;
            ch.balance = ch
                .balance
                .checked_add(add_cents)
                .ok_or_else(|| "seasonal completion ISK balance overflow".to_string())?;
            let new_bal = ch.balance;
            let ship_id = ch.active_ship_id;
            acct_change = Some((cid, new_bal.to_wire_f64()));
            snap.append_journal(
                cid,
                "BountyPrizes",
                add_cents,
                new_bal,
                format!("Seasonal Event Site Completion ({dname})"),
            );

            let mut st = crate::services::season_manager::load_season_state_from_blobs(snap, cid);
            st.season_points = st.season_points.saturating_add(reward_points);
            crate::services::season_manager::save_season_state_to_blobs(snap, cid, &st);

            let mut loot_entries = Vec::new();
            if loot_tid != 0 && _sde.types.contains_key(&loot_tid) {
                loot_entries.push((loot_tid, 1));
            }
            if details.relay_hacked {
                for &(ptid, pqty) in &details.crate_loot_pool {
                    if ptid != loot_tid && pqty > 0 && _sde.types.contains_key(&ptid) {
                        let qty = pqty.clamp(1, i64::from(i32::MAX)) as i32;
                        loot_entries.push((ptid, qty));
                    }
                }
            }
            let theme_hint = if details.season_theme.is_empty() {
                dname.as_str()
            } else {
                details.season_theme.as_str()
            };
            if let Some(booster_tid) = resolve_seasonal_booster_type_id(_sde, theme_hint) {
                if booster_tid != loot_tid {
                    loot_entries.push((booster_tid, 1));
                }
            }
            if !loot_entries.is_empty() {
                let (container_opt, cont_type, _) = deposit_loot_allocating_in_snapshot(
                    snap,
                    _sde,
                    cid,
                    solar_system_id,
                    ship_id,
                    &loot_entries,
                );
                let drop_pos = [
                    site_position[0] + 500.0,
                    site_position[1],
                    site_position[2],
                ];
                if let Some(cid_container) = container_opt {
                    if let Some(cont_item) = snap.get_any_item_mut(cid_container) {
                        cont_item.flag = eve_db::InventoryFlag::None;
                    }
                    snap.item_positions.insert(cid_container, drop_pos);
                    crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(
                        snap,
                        cid_container,
                        now_sec,
                        false,
                    );
                }
                container_opt.map(|cid_container| (cid_container, cont_type, drop_pos, cid))
            } else {
                None
            }
        } else {
            None
        };

        Ok(Some(SeasonalKillOutcome::Completed {
            acct_change,
            relay_ball_to_remove,
            container_info,
        }))
    });

    match seasonal_tx {
        Ok(Some(SeasonalKillOutcome::ExpiredCleanup { balls_to_remove })) => {
            // Preserve `npc_ball_id` in `npc_entities` so the subsequent
            // `combat_npc_encounters::handle_npc_destroyed_in_space_with_ctx` hook
            // (`router/context.rs:761`) still finds `npc` for `destroyed_npc_cache`,
            // faction standing loss, and Drifter/Sleeper loot, while purging expired siblings.
            let to_remove: Vec<i64> = balls_to_remove
                .iter()
                .copied()
                .filter(|&bid| bid != npc_ball_id)
                .collect();
            if !to_remove.is_empty() {
                _systems.mutate_npc_runtime_for_system_sync(solar_system_id, move |part| {
                    let _ = part.remove_npc_entities(to_remove);
                });
            }
            if let Some(sys_handle) = _systems.get_handle(solar_system_id) {
                for bid in balls_to_remove {
                    sys_handle.try_remove_ball(bid);
                }
            }
        }
        Ok(Some(SeasonalKillOutcome::Completed {
            acct_change,
            relay_ball_to_remove,
            container_info,
        })) => {
            if let Some(chg) = acct_change {
                acct_changes.push(chg);
            }
            if let Some(sys_handle) = _systems.get_handle(solar_system_id) {
                if let Some(relay_bid) = relay_ball_to_remove {
                    sys_handle.try_remove_ball(relay_bid);
                }
                if let Some((cid_container, cont_type, drop_pos, owner_cid)) = container_info {
                    let (group_id, category_id, mass, radius, type_name) = _sde
                        .types
                        .get(&cont_type)
                        .map(|t| {
                            (
                                t.group_id,
                                t.category_id,
                                t.mass.max(100.0),
                                t.radius.max(10.0),
                                (!t.name.is_empty()).then(|| t.name.clone()),
                            )
                        })
                        .unwrap_or((12, 2, 1_000.0, 20.0, None));
                    let cont_ball = eve_destiny::Ball {
                        id: cid_container,
                        type_id: cont_type,
                        position: DVec3::from_array(drop_pos),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass,
                        radius,
                        speed_fraction: 0.0,
                        mode: eve_destiny::MovementMode::Stop,
                    };
                    let cont_meta = eve_destiny::SlimItemMeta {
                        group_id,
                        category_id,
                        owner_id: owner_cid,
                        char_id: None,
                        corp_id: -1,
                        alliance_id: -1,
                        security_status: 0.0,
                        is_cloaked: false,
                        name: type_name,
                        ..Default::default()
                    };
                    let mut cont_cs =
                        crate::services::pve_exploration_seeding::build_type_combat_state_from_sde(
                            _sde,
                            cont_type,
                        );
                    cont_cs.base_max_velocity = None;
                    let _ = sys_handle
                        .spawn_ball_with_meta(cont_ball, cont_cs, cont_meta)
                        .await;
                }
            }
        }
        Ok(Some(SeasonalKillOutcome::PartialProgress)) | Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                solar_system_id,
                npc_ball_id,
                error = %err,
                "Seasonal site atomic completion transaction rolled back"
            );
        }
    }

    acct_changes
}

/// Live `hackingMgr` win callback for seasonal `SHK-*` Data relays.
/// Validates `char_id` in-system in space, marks `relay_hacked = true` once per valid, non-expired
/// seasonal site inside an atomic transaction, and suppresses boss `shield_hp` directly (~45%)
/// without EM-resistance distortion or unattributed damage events.
pub(crate) async fn on_seasonal_relay_hacked(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    site_id: &str,
    char_id: CharacterId,
) {
    if char_id <= 0 {
        return;
    }
    let now_ft = ctx.now_blueos_filetime_ticks();
    let now_sec = ctx.now_unix();
    let hack_res = ctx.db.try_with_mut_snapshot(|snap| -> Result<Option<(i64, bool)>, String> {
        let Some(hacker) = snap.characters.get(&char_id) else {
            return Ok(None);
        };
        if hacker.solar_system_id != sys_id || hacker.station_id.is_some() || hacker.structure_id.is_some() {
            return Ok(None);
        }
        let active_season_id = active_season_in_snapshot(snap, now_ft).map(|s| s.season_id);
        let site_ids: Vec<(i64, i64)> = snap
            .pve_special_sites
            .seasonal_event_sites
            .get(&sys_id)
            .into_iter()
            .flatten()
            .filter(|s| {
                seasonal_site_valid_in_snap(snap, sys_id, s, active_season_id, now_ft, now_sec)
            })
            .map(|s| (s.instance_id, s.boss_npc_ball_id))
            .collect();
        for (iid, boss_bid) in site_ids {
            if let Some(mut details) = try_load_seasonal_site_detail(snap, iid)? {
                if details.exploration_site_id == site_id && !details.relay_hacked {
                    details.relay_hacked = true;
                    try_save_seasonal_site_detail(snap, &details)?;
                    return Ok(Some((boss_bid, details.boss_defeated)));
                }
            }
        }
        Ok(None)
    });
    let Ok(Some((boss_bid, boss_defeated))) = hack_res else {
        if let Err(err) = hack_res {
            tracing::error!(system_id = sys_id, site_id, char_id, error = %err, "Failed recording seasonal relay hack");
        }
        return;
    };
    if boss_defeated {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let shield_lowered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&shield_lowered);
    if let Ok(Some(updated)) = sys_handle
        .modify_combat_state(boss_bid, move |cs| {
            if cs.shield_hp > 20.0 {
                cs.shield_hp = (cs.shield_hp * 0.55).max(1.0);
                flag.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        })
        .await
    {
        if shield_lowered.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = sys_handle
                .emit_destiny_event(
                    boss_bid,
                    eve_destiny::DestinyEvent::OnDamageStateChange {
                        ball_id: boss_bid,
                        shield_ratio: (updated.shield_hp / updated.max_shield_hp.max(1.0))
                            .clamp(0.0, 1.0),
                        armor_ratio: (updated.armor_hp / updated.max_armor_hp.max(1.0))
                            .clamp(0.0, 1.0),
                        structure_ratio: (updated.structure_hp
                            / updated.max_structure_hp.max(1.0))
                            .clamp(0.0, 1.0),
                    },
                )
                .await;
        }
    }
}

pub fn active_season_in_snapshot(
    snap: &eve_db::WorldStateSnapshot,
    now_ft: i64,
) -> Option<crate::services::season_fsd::SeasonConfig> {
    if let Some(cfg) = snap.seasons_and_campaigns.season_configuration.clone() {
        (now_ft >= cfg.start_time_ft && now_ft <= cfg.end_time_ft).then_some(cfg)
    } else if !snap.seasons_and_campaigns.seasons_catalog.is_empty() {
        snap.seasons_and_campaigns
            .seasons_catalog
            .values()
            .find(|s| now_ft >= s.start_time_ft && now_ft <= s.end_time_ft)
            .cloned()
    } else {
        None
    }
}

pub(crate) use crate::services::pve_special_sites_seasonal::{
    active_seasonal_anomaly_instances_readonly, sync_seasonal_event_sites_in_seed_ctx,
};
#[cfg(test)]
pub(crate) use crate::services::pve_special_sites_seasonal::ensure_seasonal_event_sites_if_live_for_system;
#[cfg(any(test, feature = "testkit"))]
pub use crate::services::pve_special_sites_seasonal::ensure_seasonal_event_sites_for_system;

#[cfg(test)]
#[path = "pve_special_sites_combat_tests.rs"]
mod pve_special_sites_combat_tests;
#[cfg(test)]
#[path = "pve_special_sites_combat_edges_tests.rs"]
mod pve_special_sites_combat_edges_tests;

