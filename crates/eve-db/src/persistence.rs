//! Durable transactional snapshot persistence, SQLite relational storage, and legacy JSON test backend.

use crate::cow::{CowCell, CowMap};
#[cfg(test)]
use crate::cow_collections::CowVecDiff;
use crate::cow_collections::CowIdVec;
#[cfg(any(test, feature = "legacy-json-snapshot"))]
use crate::lock_rank::RANK_WAL_LOCK;
use crate::lock_rank::{
    RankedMutex, RankedRwLock, RANK_CLOCK, RANK_LEAF, RANK_TRANSITION_GRACE, RANK_WORLD_INNER,
};
use crate::sqlite_store;
use crate::tx_engine::{
    apply_changeset_to_sqlite, validate_changeset, ChangeSet, DispatchTxScope, Effects,
    EntityIdAllocator, PostCommitListener, TxError, TxFaultPlan, TxSqlExecutor, WorldTx,
    DEFAULT_MAX_ROW_JSON_BYTES,
};
use crate::types::AuthRuntimeState;
use crate::types::*;
#[cfg(any(test, feature = "legacy-json-snapshot"))]
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

#[cfg(any(test, feature = "legacy-json-snapshot"))]
pub(crate) const WAL_CHECKPOINT_INTERVAL: usize = 64;

#[cfg(test)]
thread_local! {
    static THREAD_COLD_DOMAIN_SYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_thread_cold_domain_syncs_for_test() {
    THREAD_COLD_DOMAIN_SYNCS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn thread_cold_domain_syncs_for_test() -> usize {
    THREAD_COLD_DOMAIN_SYNCS.with(|c| c.get())
}

/// Incremental Write-Ahead Log (WAL) delta record for hot-path mutations (`OF-06` / `OF-23` / `R21-P1-5`).
#[cfg(any(test, feature = "legacy-json-snapshot"))]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorldStateWalDelta {
    #[serde(skip)]
    pub(crate) dirty: bool,
    #[serde(default)]
    pub(crate) seq: u64,
    pub(crate) next_entity_id: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_characters: Vec<CharacterRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_skills: Vec<(i64, TrainedSkillRecord)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_skill_queues: Vec<(i64, Vec<SkillQueueEntry>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_items: Vec<InventoryItemRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed_items: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_market_orders: Vec<MarketOrderRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) removed_market_orders: Vec<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) appended_wallet_journal: Vec<WalletJournalEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_contracts: Vec<ContractRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) upserted_system_states: Vec<SystemDynamicState>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) added_idempotency_keys: Vec<(i64, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) full_snapshot: Option<Box<WorldStateSnapshot>>,
}

#[cfg(any(test, feature = "legacy-json-snapshot"))]
impl WorldStateWalDelta {
    #[cfg(test)]
    pub(crate) fn from_diff(old: &WorldStateSnapshot, new: &WorldStateSnapshot) -> Self {
        let skills_only_upserted = (old.skills.ptr_eq(&new.skills)
            || old.skills.diff(&new.skills).all(|d| match d {
                CowDiffItem::Remove(..) => false,
                CowDiffItem::Add(..) => true,
                CowDiffItem::Update {
                    old: (_, old_m),
                    new: (_, new_m),
                } => old_m.keys().all(|tid| new_m.contains_key(tid)),
            }))
            && (old.skill_queues.ptr_eq(&new.skill_queues)
                || !old
                    .skill_queues
                    .diff(&new.skill_queues)
                    .any(|d| matches!(d, CowDiffItem::Remove(..))));
        let cold_equal_top = old.markets_seeded == new.markets_seeded
            && old.accounts == new.accounts
            && skills_only_upserted
            && old.jump_clones == new.jump_clones
            && old.active_implants == new.active_implants
            && old.saved_fittings == new.saved_fittings
            && old.industry_jobs == new.industry_jobs
            && old.planetary_colonies == new.planetary_colonies
            && old.missions == new.missions
            && old.mission_tally == new.mission_tally
            && old.standing_transactions == new.standing_transactions
            && old.npe_progress == new.npe_progress
            && old.bookmarks == new.bookmarks
            && old.mails == new.mails
            && old.fleets == new.fleets
            && old.corporations == new.corporations
            && old.alliances == new.alliances
            && old.wars == new.wars
            && old.corp_projects == new.corp_projects
            && old.killmails == new.killmails
            && old.kill_rights == new.kill_rights
            && old.structures == new.structures
            && old.licensed_skins == new.licensed_skins
            && old.applied_ship_skins == new.applied_ship_skins
            && old.module_online_states == new.module_online_states
            && old.module_active_states == new.module_active_states
            && old.module_active_charges == new.module_active_charges
            && old.ship_fit_inputs == new.ship_fit_inputs
            && old.weapon_banks == new.weapon_banks
            && old.asteroids == new.asteroids
            && old.owner_notes == new.owner_notes
            && old.paused_skill_queues == new.paused_skill_queues
            && old.character_last_jump_unix == new.character_last_jump_unix
            && old.character_cspa_charges == new.character_cspa_charges
            && old.mail_timestamps == new.mail_timestamps
            && old.character_login_stats == new.character_login_stats
            && old.item_custom_names == new.item_custom_names
            && old.item_positions == new.item_positions
            && old.structure_vulnerability_windows == new.structure_vulnerability_windows
            && old.skill_history == new.skill_history
            && old.character_doll_info == new.character_doll_info
            && old.wallet_journal_meta == new.wallet_journal_meta
            && old.market_transactions == new.market_transactions
            && old.account_plex_vault == new.account_plex_vault
            && old.corp_lp_balances == new.corp_lp_balances
            && old.char_lp_logs == new.char_lp_logs
            && old.next_alliance_id == new.next_alliance_id
            && old.next_corporation_id == new.next_corporation_id
            && old.next_notification_id == new.next_notification_id
            && old.next_report_id == new.next_report_id
            && old.read_mails == new.read_mails
            && old.deleted_mails == new.deleted_mails
            && old.trashed_mails == new.trashed_mails
            && old.mail_labels == new.mail_labels
            && old.mail_assigned_labels == new.mail_assigned_labels
            && old.mailing_lists == new.mailing_lists
            && old.calendar_events == new.calendar_events
            && old.bookmark_folders == new.bookmark_folders
            && old.bookmark_subfolders == new.bookmark_subfolders
            && old.bookmark_expiries == new.bookmark_expiries
            && old.bookmark_folder_acls == new.bookmark_folder_acls
            && old.access_groups == new.access_groups
            && old.bookmark_folder_known_by == new.bookmark_folder_known_by
            && old.chat_channels == new.chat_channels
            && old.chat_channel_acl == new.chat_channel_acl
            && old.char_contacts == new.char_contacts
            && old.char_contact_notifications == new.char_contact_notifications
            && old.char_contact_labels == new.char_contact_labels
            && old.corp_contacts == new.corp_contacts
            && old.corp_contact_labels == new.corp_contact_labels
            && old.alliance_contacts == new.alliance_contacts
            && old.alliance_contact_labels == new.alliance_contact_labels
            && old.char_notes == new.char_notes
            && old.moon_extractions == new.moon_extractions
            && old.auto_moon_miners == new.auto_moon_miners
            && old.observer_mining_ledger == new.observer_mining_ledger
            && old.mining_ledger == new.mining_ledger
            && old.char_research_agents == new.char_research_agents
            && old.planetary_colony_layouts == new.planetary_colony_layouts
            && old.corp_customs_offices == new.corp_customs_offices
            && old.orbital_provision_types == new.orbital_provision_types
            && old.wallet_journal_timestamps == new.wallet_journal_timestamps
            && old.char_wallet_transactions == new.char_wallet_transactions
            && old.corp_wallet_journals == new.corp_wallet_journals
            && old.corp_wallet_transactions == new.corp_wallet_transactions
            && old.market_order_meta == new.market_order_meta
            && old.market_history == new.market_history
            && old.cosmic_signatures == new.cosmic_signatures
            && old.scanned_signatures == new.scanned_signatures
            && old.character_scan_progress == new.character_scan_progress
            && old.cosmic_anomalies == new.cosmic_anomalies
            && old.incursions == new.incursions
            && old.last_mission_decline_times == new.last_mission_decline_times
            && old.wh_polarizations == new.wh_polarizations
            && old.starbase_settings == new.starbase_settings
            && old.corp_container_logs == new.corp_container_logs
            && old.corp_vote_cases == new.corp_vote_cases
            && old.corp_vote_ballots == new.corp_vote_ballots
            && old.corp_governance == new.corp_governance
            && old.service_state_blobs == new.service_state_blobs
            && old.quasar_state_blobs == new.quasar_state_blobs
            && old.sov_prospecting_levels == new.sov_prospecting_levels
            && old.system_jump_events == new.system_jump_events
            && old.system_kill_events == new.system_kill_events
            && old.sov_campaign_scores == new.sov_campaign_scores
            && old.fw_character_stats == new.fw_character_stats
            && old.fw_corp_enlisted_on == new.fw_corp_enlisted_on
            && old.fw_system_occupations == new.fw_system_occupations
            && old.fw_wars == new.fw_wars
            && old.war_lifecycle_meta == new.war_lifecycle_meta
            && old.killmail_details == new.killmail_details
            && old.station_office_rental_costs == new.station_office_rental_costs
            && old.alliance_lifecycle_meta == new.alliance_lifecycle_meta
            && old.corp_hangar_divisions == new.corp_hangar_divisions
            && old.structure_esi_timer_meta == new.structure_esi_timer_meta
            && old.corp_alliance_history == new.corp_alliance_history
            && old.corp_medals == new.corp_medals
            && old.corp_issued_medals == new.corp_issued_medals
            && old.corp_member_limits == new.corp_member_limits
            && old.corp_titles == new.corp_titles
            && old.corp_member_titles == new.corp_member_titles
            && old.corp_role_assignments == new.corp_role_assignments
            && old.corp_role_history == new.corp_role_history
            && old.corp_shareholders == new.corp_shareholders
            && old.corp_project_contributors == new.corp_project_contributors
            && old.char_medals == new.char_medals
            && old.char_scoped_roles == new.char_scoped_roles
            && old.loyalty_store_offers == new.loyalty_store_offers
            && old.employment_history == new.employment_history
            && old.alliance_war_state == new.alliance_war_state
            && old.war_state == new.war_state
            && old.fw_runtime == new.fw_runtime
            && old.sov_runtime == new.sov_runtime
            && old.insurgency_runtime == new.insurgency_runtime
            && old.crimewatch_states == new.crimewatch_states
            && old.crimewatch_aggressions == new.crimewatch_aggressions
            && old.combat_crimewatch_state == new.combat_crimewatch_state
            && old.zarzakh_gate_locks == new.zarzakh_gate_locks
            && old.structure_docking_acl_denied == new.structure_docking_acl_denied
            && old.sp6_lifecycle == new.sp6_lifecycle
            && old.pve_special_sites == new.pve_special_sites
            && old.crab_beacons == new.crab_beacons
            && old.abyssal_state == new.abyssal_state
            && old.dungeon_runtime == new.dungeon_runtime
            && old.dungeon_editor == new.dungeon_editor
            && old.fob_observatory_state == new.fob_observatory_state
            && old.mining_and_ess_state == new.mining_and_ess_state
            && old.pvp_filament_state == new.pvp_filament_state
            && old.tourney_state == new.tourney_state
            && old.deployable_state == new.deployable_state
            && old.superweapon_runtime == new.superweapon_runtime
            && old.insurgency_complex_ops == new.insurgency_complex_ops
            && old.node_graph_state == new.node_graph_state
            && old.seasons_and_campaigns == new.seasons_and_campaigns
            && old.quasar_commerce == new.quasar_commerce
            && old.fleet_and_social_ops == new.fleet_and_social_ops
            && old.cluster_and_runtime == new.cluster_and_runtime
            && old.entity_kv == new.entity_kv
            && old.bookmark_subfolder_parents == new.bookmark_subfolder_parents;

        let wallet_diff = old.wallet_journal.classify_diff(&new.wallet_journal);
        let cold_equal = cold_equal_top
            && !matches!(wallet_diff, CowVecDiff::Rewritten)
            && (old.characters.ptr_eq(&new.characters)
                || !old
                    .characters
                    .diff(&new.characters)
                    .any(|d| matches!(d, CowDiffItem::Remove(..))))
            && (old.contracts.ptr_eq(&new.contracts)
                || old.contracts.keys().all(|k| new.contracts.contains_key(k)))
            && (old.system_states.ptr_eq(&new.system_states)
                || old
                    .system_states
                    .keys()
                    .all(|k| new.system_states.contains_key(k)))
            && (old
                .committed_idempotency_keys
                .ptr_eq(&new.committed_idempotency_keys)
                || old
                    .committed_idempotency_keys
                    .iter()
                    .all(|k| new.committed_idempotency_keys.contains(k)));

        if !cold_equal {
            return Self {
                dirty: true,
                seq: new.wal_seq,
                next_entity_id: new.next_entity_id,
                full_snapshot: Some(Box::new(new.clone())),
                ..Default::default()
            };
        }

        let hot_persisted_dirty = old.next_entity_id != new.next_entity_id
            || old.wal_seq != new.wal_seq
            || old.service_state_blobs != new.service_state_blobs
            || old.characters != new.characters
            || old.skills != new.skills
            || old.skill_queues != new.skill_queues
            || old.items != new.items
            || old.market_orders != new.market_orders
            || old.wallet_journal != new.wallet_journal
            || old.contracts != new.contracts
            || old.system_states != new.system_states
            || old.committed_idempotency_keys != new.committed_idempotency_keys;

        let mut delta = Self {
            dirty: hot_persisted_dirty,
            seq: new.wal_seq,
            next_entity_id: new.next_entity_id,
            ..Default::default()
        };
        for item in old.characters.diff(&new.characters) {
            if let Some(ch) = item.after_val() {
                delta.upserted_characters.push(ch.clone());
            }
        }
        for item in old.skills.diff(&new.skills) {
            let cid = *item.key();
            if let Some(new_m) = item.after_val() {
                let old_m = item.before_val();
                for (tid, sk) in new_m {
                    if old_m.and_then(|m| m.get(tid)) != Some(sk) {
                        delta.upserted_skills.push((cid, sk.clone()));
                    }
                }
            }
        }
        for item in old.skill_queues.diff(&new.skill_queues) {
            if let Some(new_q) = item.after_val() {
                delta.upserted_skill_queues.push((*item.key(), new_q.clone()));
            }
        }
        for item in old.items.diff(&new.items) {
            match item {
                CowDiffItem::Add(_, v) | CowDiffItem::Update { new: (_, v), .. } => {
                    delta.upserted_items.push((**v).clone());
                }
                CowDiffItem::Remove(&id, _) => {
                    delta.removed_items.push(id);
                }
            }
        }
        for item in old.market_orders.diff(&new.market_orders) {
            match item {
                CowDiffItem::Add(_, v) | CowDiffItem::Update { new: (_, v), .. } => {
                    delta.upserted_market_orders.push((**v).clone());
                }
                CowDiffItem::Remove(&id, _) => {
                    delta.removed_market_orders.push(id);
                }
            }
        }
        if let CowVecDiff::AppendOnly { old_len } = wallet_diff {
            delta.appended_wallet_journal.extend(
                new.wallet_journal
                    .iter_from(old_len)
                    .map(|(_, e)| e.clone()),
            );
        }
        if !old.contracts.ptr_eq(&new.contracts) {
            for (id, c) in &new.contracts {
                if old.contracts.get(id) != Some(c) {
                    delta.upserted_contracts.push(c.clone());
                }
            }
        }
        if !old.system_states.ptr_eq(&new.system_states) {
            for (id, st) in &new.system_states {
                if old.system_states.get(id) != Some(st) {
                    let mut norm = st.clone();
                    norm.solar_system_id = *id;
                    delta.upserted_system_states.push(norm);
                }
            }
        }
        if !old
            .committed_idempotency_keys
            .ptr_eq(&new.committed_idempotency_keys)
        {
            for k in &new.committed_idempotency_keys {
                if !old.committed_idempotency_keys.contains(k) {
                    delta.added_idempotency_keys.push(k.clone());
                }
            }
        }
        delta
    }

    fn apply_to(self, snap: &mut WorldStateSnapshot) {
        if let Some(mut full) = self.full_snapshot {
            full.wal_seq = full.wal_seq.max(self.seq);
            *snap = *full;
            return;
        }
        snap.wal_seq = snap.wal_seq.max(self.seq);
        snap.next_entity_id = self.next_entity_id;
        for ch in self.upserted_characters {
            snap.characters.insert(ch.character_id, ch);
        }
        for (cid, sk) in self.upserted_skills {
            snap.skills.entry(cid).or_default().insert(sk.type_id, sk);
        }
        for (cid, q) in self.upserted_skill_queues {
            snap.skill_queues.0.insert(cid, q);
        }
        for id in self.removed_items {
            snap.items.remove(&id);
        }
        for item in self.upserted_items {
            snap.items.insert(item.item_id, item);
        }
        for id in self.removed_market_orders {
            snap.market_orders.remove(&id);
        }
        for ord in self.upserted_market_orders {
            snap.market_orders.insert(ord.order_id, ord);
        }
        snap.wallet_journal.extend(self.appended_wallet_journal);
        for c in self.upserted_contracts {
            snap.contracts.insert(c.contract_id, c);
        }
        for st in self.upserted_system_states {
            snap.system_states.insert(st.solar_system_id, st);
        }
        for k in self.added_idempotency_keys {
            snap.committed_idempotency_keys.insert(k);
        }
    }
}

thread_local! {
    static DB_WRITE_LOCK_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct DbWriteLockDepthGuard;

impl DbWriteLockDepthGuard {
    #[inline]
    fn enter() -> Self {
        DB_WRITE_LOCK_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        Self
    }
}

impl Drop for DbWriteLockDepthGuard {
    #[inline]
    fn drop(&mut self) {
        DB_WRITE_LOCK_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

#[inline]
fn splitmix64_mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Generates a non-zero random `u64` identifier from OS entropy (`getrandom`) with a
/// non-panicking SplitMix64 fallback over wallclock time and stack/heap addresses,
/// without any process-global `static` or `thread_local!` state (`#1583`).
pub fn generate_non_zero_u64_id() -> u64 {
    let mut buf = [0u8; 8];
    let mut attempts = 0usize;
    while attempts < 16 {
        match getrandom::getrandom(&mut buf) {
            Ok(()) => {
                let id = u64::from_le_bytes(buf);
                if id != 0 {
                    return id;
                }
            }
            Err(_) => break,
        }
        attempts += 1;
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let stack_byte = 0u8;
    let stack_addr = (&stack_byte as *const u8) as usize as u64;
    let heap_byte = Box::new(0u8);
    let heap_addr = (&*heap_byte as *const u8) as usize as u64;
    let lo = nanos as u64;
    let hi = (nanos >> 64) as u64;
    let mut mixed = splitmix64_mix(lo ^ stack_addr.rotate_left(13) ^ 0x9E37_79B9_7F4A_7C15);
    mixed = splitmix64_mix(mixed ^ hi ^ heap_addr.rotate_left(29) ^ 0xA076_1D64_78BD_642F);
    if mixed == 0 {
        1
    } else {
        mixed
    }
}

static PERSIST_FAILURES_TOTAL: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

static PERSIST_TX_PANICS_TOTAL: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Returns the cumulative count of durable SQLite/WAL persistence or rollback failures (`#903` / `#833`).
pub fn persist_failures_total() -> u64 {
    PERSIST_FAILURES_TOTAL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Returns the cumulative count of panics caught inside `run_mut_snapshot_tx` write closures (`#904` / `#833`).
pub fn tx_panics_total() -> u64 {
    PERSIST_TX_PANICS_TOTAL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Transaction error/poison hook accessors are per-`WorldRepository` instance (`#1583`).

fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

fn persist_tx_clock_offsets(
    sql_tx: &rusqlite::Transaction<'_>,
    clock_offset_secs: Option<u64>,
    unrebased_clock_offset_secs: Option<u64>,
) -> Result<(), TxError> {
    if let Some(offset_secs) = clock_offset_secs {
        sqlite_store::system_checkpoint::persist_clock_offset_secs_in_tx(sql_tx, offset_secs)
            .map_err(TxError::Persist)?;
    }
    if let Some(unrebased_secs) = unrebased_clock_offset_secs {
        sqlite_store::system_checkpoint::persist_unrebased_clock_offset_secs_in_tx(
            sql_tx,
            unrebased_secs,
        )
        .map_err(TxError::Persist)?;
    }
    Ok(())
}

pub(crate) struct WorldWriter {
    pub(crate) working: WorldStateSnapshot,
    pub(crate) conn: rusqlite::Connection,
    pub(crate) seq: u64,
}

/// Callback invoked after a committed transaction terminates or replaces a character session.
pub type SessionOfflineListener = std::sync::Arc<dyn Fn(&[i64]) + Send + Sync>;

/// Shared transactional state owned by [`WorldRepository`] (`#1583`).
pub(crate) struct WorldRepositoryInner {
    pub(crate) instance_id: u64,
    pub(crate) published: std::sync::RwLock<std::sync::Arc<WorldStateSnapshot>>,
    pub(crate) writer: RankedMutex<WorldWriter, RANK_WORLD_INNER>,
    pub(crate) entity_ids: std::sync::Arc<EntityIdAllocator>,
    pub(crate) sqlite_path: Option<std::path::PathBuf>,
    pub(crate) auth_runtime: RankedRwLock<AuthRuntimeState, RANK_LEAF>,
    pub(crate) session_scene_epochs: RankedRwLock<HashMap<u64, u64>, RANK_TRANSITION_GRACE>,
    pub(crate) clock: RankedRwLock<std::sync::Arc<dyn crate::clock::ServerClock>, RANK_CLOCK>,
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub(crate) wal_lock: RankedMutex<(), RANK_WAL_LOCK>,
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub(crate) snapshot_path: Option<std::path::PathBuf>,
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub(crate) pending_wal_records: std::sync::atomic::AtomicUsize,
    pub(crate) state_epoch: std::sync::atomic::AtomicU64,
    pub(crate) tx_commit_count: std::sync::atomic::AtomicU64,
    pub(crate) post_commit_listeners: std::sync::Mutex<Vec<(u64, PostCommitListener)>>,
    pub(crate) session_offline_listeners: std::sync::Mutex<Vec<(u64, SessionOfflineListener)>>,
    pub(crate) next_listener_id: std::sync::atomic::AtomicU64,
    pub(crate) fault_plan: std::sync::atomic::AtomicU64,
    pub(crate) next_system_lifecycle_generation: std::sync::atomic::AtomicU64,
    pub(crate) next_notification_seq_id: std::sync::atomic::AtomicU64,
    /// Explicit per-repository gate controlling lazy host-local wiki PvE catalog autoloading (`#1583`).
    pub(crate) host_wiki_pve_catalog_autoload: std::sync::atomic::AtomicBool,
    /// Ephemeral per-repository runtime slots (not persisted across snapshots/SQLite).
    pub(crate) transient_runtime_slots: RankedRwLock<
        HashMap<&'static str, Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>>,
        RANK_LEAF,
    >,
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) writer_waiters: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "legacy-json-snapshot"))]
impl WorldRepositoryInner {
    pub(crate) fn wal_path_for(path: &Path) -> std::path::PathBuf {
        path.with_extension("json.wal")
    }

    fn save_snapshot_locked(&self, target: &Path, snap: &WorldStateSnapshot) -> Result<(), String> {
        use std::io::Write as _;
        let bytes = serde_json::to_vec(snap).map_err(|e| e.to_string())?;
        let tmp_path = target.with_extension("json.tmp");
        {
            let mut tmp_file = std::fs::File::create(&tmp_path).map_err(|e| e.to_string())?;
            tmp_file.write_all(&bytes).map_err(|e| e.to_string())?;
            tmp_file.sync_all().map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp_path, target).map_err(|e| e.to_string())?;
        let wal_path = Self::wal_path_for(target);
        if wal_path.exists() {
            let wal_tmp = target.with_extension("json.wal.tmp");
            if let Ok(empty_wal) = std::fs::File::create(&wal_tmp) {
                let _ = empty_wal.sync_all();
                let _ = std::fs::rename(&wal_tmp, &wal_path);
            }
            let _ = std::fs::remove_file(&wal_path);
        }
        self.pending_wal_records
            .store(0, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

#[cfg(any(test, feature = "legacy-json-snapshot"))]
impl Drop for WorldRepositoryInner {
    fn drop(&mut self) {
        if let Some(ref p) = self.snapshot_path {
            if self
                .pending_wal_records
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
            {
                let working = self.writer.get_mut().map(|w| w.working.clone());
                if let Ok(snap) = working {
                    let _ = self.save_snapshot_locked(p, &snap);
                }
            }
        }
    }
}

/// Non-owning weak handle to a [`WorldRepository`]'s shared backing store (`#1583`).
///
/// Downgrades the shared `Arc<WorldRepositoryInner>` rather than a per-RPC scoped
/// `Arc<WorldRepository>`, and upgrades to an unscoped `WorldRepository` (`dispatch_scope: None`).
#[derive(Clone, Default)]
pub struct WeakWorldRepository {
    inner: std::sync::Weak<WorldRepositoryInner>,
}

impl WeakWorldRepository {
    /// Upgrades to an unscoped [`WorldRepository`] if the shared backing repository is still alive.
    pub fn upgrade(&self) -> Option<std::sync::Arc<WorldRepository>> {
        self.inner.upgrade().map(|inner| {
            std::sync::Arc::new(WorldRepository {
                inner,
                dispatch_scope: None,
            })
        })
    }
}

/// Encapsulated transactional world repository backed by SQLite (`D-3`, `D-4`, `RFC-2 §3.2`).
pub struct WorldRepository {
    pub(crate) inner: std::sync::Arc<WorldRepositoryInner>,
    dispatch_scope: Option<std::sync::Arc<dyn DispatchTxScope>>,
}

impl Default for WorldRepository {
    fn default() -> Self {
        Self::new_empty()
    }
}

impl WorldRepository {
    pub(crate) fn from_parts(
        mut working: WorldStateSnapshot,
        conn: rusqlite::Connection,
        entity_block: i64,
        sqlite_path: Option<std::path::PathBuf>,
        auth_runtime: AuthRuntimeState,
    ) -> Self {
        let floor = entity_block.max(working.next_entity_id).max(200_000_000);
        let initial_seq = working.wal_seq;
        let entity_ids = std::sync::Arc::new(EntityIdAllocator::new(floor, entity_block));
        entity_ids.replace_referenced_ids(working.collect_referenced_entity_ids());
        working.settle_secondary_indexes();
        let published = std::sync::Arc::new(working.clone());
        Self {
            inner: std::sync::Arc::new(WorldRepositoryInner {
                instance_id: Self::next_instance_id(),
                published: std::sync::RwLock::new(published),
                writer: RankedMutex::new(WorldWriter {
                    working,
                    conn,
                    seq: initial_seq,
                }),
                entity_ids,
                sqlite_path,
                auth_runtime: RankedRwLock::new(auth_runtime),
                session_scene_epochs: RankedRwLock::new(HashMap::new()),
                clock: RankedRwLock::new(std::sync::Arc::new(
                    crate::clock::VirtualServerClock::new(),
                )),
                #[cfg(any(test, feature = "legacy-json-snapshot"))]
                wal_lock: RankedMutex::new(()),
                #[cfg(any(test, feature = "legacy-json-snapshot"))]
                snapshot_path: None,
                #[cfg(any(test, feature = "legacy-json-snapshot"))]
                pending_wal_records: std::sync::atomic::AtomicUsize::new(0),
                state_epoch: std::sync::atomic::AtomicU64::new(1),
                tx_commit_count: std::sync::atomic::AtomicU64::new(0),
                post_commit_listeners: std::sync::Mutex::new(Vec::new()),
                session_offline_listeners: std::sync::Mutex::new(Vec::new()),
                next_listener_id: std::sync::atomic::AtomicU64::new(1),
                fault_plan: std::sync::atomic::AtomicU64::new(0),
                next_system_lifecycle_generation: std::sync::atomic::AtomicU64::new(1),
                next_notification_seq_id: std::sync::atomic::AtomicU64::new(1),
                host_wiki_pve_catalog_autoload: std::sync::atomic::AtomicBool::new(false),
                transient_runtime_slots: RankedRwLock::new(HashMap::new()),
                #[cfg(any(test, feature = "testkit"))]
                writer_waiters: std::sync::atomic::AtomicUsize::new(0),
            }),
            dispatch_scope: None,
        }
    }

    /// Returns a scoped [`WorldRepository`] handle sharing `self.inner` with `scope` attached (`#1583`).
    pub fn with_dispatch_scope(&self, scope: std::sync::Arc<dyn DispatchTxScope>) -> Self {
        Self {
            inner: std::sync::Arc::clone(&self.inner),
            dispatch_scope: Some(scope),
        }
    }

    /// Returns the attached [`DispatchTxScope`], if this handle is scoped to an active dispatch (`#1583`).
    pub fn dispatch_scope(&self) -> Option<&std::sync::Arc<dyn DispatchTxScope>> {
        self.dispatch_scope.as_ref()
    }

    /// Downgrades the shared backing store into an unscoped [`WeakWorldRepository`] (`#1583`).
    pub fn downgrade(&self) -> WeakWorldRepository {
        WeakWorldRepository {
            inner: std::sync::Arc::downgrade(&self.inner),
        }
    }

    /// Returns a stable process-local identity key for the backing repository across unscoped and
    /// per-RPC scoped handles (`#1583`).
    pub fn identity_ptr(&self) -> usize {
        std::sync::Arc::as_ptr(&self.inner) as usize
    }

    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub(crate) fn set_snapshot_path_on_init(&mut self, snapshot_path: Option<std::path::PathBuf>) {
        std::sync::Arc::get_mut(&mut self.inner)
            .expect("unique WorldRepositoryInner during initialization")
            .snapshot_path = snapshot_path;
    }

    #[inline]
    pub(crate) fn record_tx_error(&self, err: &TxError) {
        if let Some(scope) = self.dispatch_scope.as_deref() {
            scope.record_tx_error(err);
        }
    }

    #[inline]
    pub(crate) fn check_tx_poison(&self) -> Option<String> {
        self.dispatch_scope
            .as_deref()
            .and_then(|scope| scope.check_tx_poisoned())
    }

    pub(crate) fn next_instance_id() -> u64 {
        generate_non_zero_u64_id()
    }

    /// Returns the non-zero random instance ID of this [`WorldRepository`].
    pub fn instance_id(&self) -> u64 {
        self.inner.instance_id
    }

    /// Updates the cached live scene epoch for `session_id` (`#1190`).
    pub fn set_session_scene_epoch(&self, session_id: u64, epoch: u64) {
        if session_id == 0 {
            return;
        }
        let mut epochs = self
            .inner
            .session_scene_epochs
            .write()
            .unwrap_or_else(|e| e.into_inner());
        epochs
            .entry(session_id)
            .and_modify(|cur| *cur = (*cur).max(epoch))
            .or_insert(epoch);
    }

    /// Removes cached live scene epoch tracking when `session_id` disconnects (`#1190`).
    pub fn clear_session_scene_epoch(&self, session_id: u64) {
        if session_id == 0 {
            return;
        }
        let mut epochs = self
            .inner
            .session_scene_epochs
            .write()
            .unwrap_or_else(|e| e.into_inner());
        epochs.remove(&session_id);
    }

    /// Returns the cached live scene epoch for `session_id` (0 if unset) (`#1190`).
    pub fn session_scene_epoch(&self, session_id: u64) -> u64 {
        if session_id == 0 {
            return 0;
        }
        let epochs = self
            .inner
            .session_scene_epochs
            .read()
            .unwrap_or_else(|e| e.into_inner());
        epochs.get(&session_id).copied().unwrap_or(0)
    }

    /// Returns `char_id`'s active session `scene_epoch` for `user_id` if currently logged into `char_id`.
    /// Callers must NOT hold `RANK_LEAF` or higher except inside callers permitted for `get_online_session` (`#1190`).
    pub fn active_scene_epoch_for_char_and_user(&self, char_id: i64, user_id: u64) -> Option<u64> {
        let os = self.get_online_session(user_id)?;
        (os.character_id == Some(char_id)).then(|| self.session_scene_epoch(os.session_id))
    }

    /// Returns whether this repository may lazily load host-local wiki PvE content files (`#1583`).
    pub fn host_wiki_pve_catalog_autoload(&self) -> bool {
        self.inner
            .host_wiki_pve_catalog_autoload
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Enables or disables lazy host-local wiki PvE content loading scoped to this repository (`#1583`).
    pub fn set_host_wiki_pve_catalog_autoload(&self, enabled: bool) {
        self.inner
            .host_wiki_pve_catalog_autoload
            .store(enabled, std::sync::atomic::Ordering::Release);
    }

    /// Reads an ephemeral per-repository runtime slot by key (`None` if unset, `Some(None)` if
    /// explicitly marked disabled/absent, `Some(Some(arc))` if populated with `T`).
    pub fn get_transient_runtime_slot<T: Send + Sync + 'static>(
        &self,
        key: &'static str,
    ) -> Option<Option<std::sync::Arc<T>>> {
        let guard = self
            .inner
            .transient_runtime_slots
            .read()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.get(key)?;
        match entry {
            None => Some(None),
            Some(any_arc) => match std::sync::Arc::clone(any_arc).downcast::<T>() {
                Ok(typed) => Some(Some(typed)),
                Err(_) => {
                    debug_assert!(
                        false,
                        "transient runtime slot '{key}' downcast failed: mismatched value type"
                    );
                    None
                }
            },
        }
    }

    /// Stores an ephemeral per-repository runtime slot (`Some(val)` or explicit absent `None`).
    pub fn set_transient_runtime_slot<T: Send + Sync + 'static>(
        &self,
        key: &'static str,
        val: Option<std::sync::Arc<T>>,
    ) {
        let boxed = val.map(|arc| -> std::sync::Arc<dyn std::any::Any + Send + Sync> { arc });
        let mut guard = self
            .inner
            .transient_runtime_slots
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.insert(key, boxed);
    }

    /// Clears an ephemeral per-repository runtime slot back to unset.
    pub fn clear_transient_runtime_slot(&self, key: &'static str) {
        let mut guard = self
            .inner
            .transient_runtime_slots
            .write()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(key);
    }

    /// Returns the ephemeral per-repository runtime slot for `key`, initializing it on first use.
    pub fn get_or_init_transient_runtime_slot<T: Send + Sync + 'static>(
        &self,
        key: &'static str,
        init: impl FnOnce() -> T,
    ) -> std::sync::Arc<T> {
        if let Some(Some(existing)) = self.get_transient_runtime_slot::<T>(key) {
            return existing;
        }
        let candidate = std::sync::Arc::new(init());
        let any_arc: std::sync::Arc<dyn std::any::Any + Send + Sync> =
            std::sync::Arc::clone(&candidate) as std::sync::Arc<dyn std::any::Any + Send + Sync>;
        let mut guard = self
            .inner
            .transient_runtime_slots
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(Some(existing_any)) = guard.get(key) {
            match std::sync::Arc::clone(existing_any).downcast::<T>() {
                Ok(existing) => return existing,
                Err(_) => {
                    debug_assert!(
                        false,
                        "transient runtime slot '{key}' downcast failed: mismatched value type"
                    );
                }
            }
        }
        guard.insert(key, Some(any_arc));
        candidate
    }

    /// Allocates a monotonically increasing, non-zero lifecycle generation scoped to this repository.
    pub fn allocate_system_lifecycle_generation(&self) -> u64 {
        self.inner
            .next_system_lifecycle_generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns a monotonically increasing sequence ID for `PendingMachoNotification` scoped to this repository (`#1583`).
    pub fn next_notification_seq_id(&self) -> u64 {
        self.inner
            .next_notification_seq_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns a monotonic state epoch incremented on every snapshot commit or load (`#592`).
    pub fn state_epoch(&self) -> u64 {
        self.inner
            .state_epoch
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns the total number of non-empty transactions committed by [`Self::tx`].
    pub fn tx_commit_count(&self) -> u64 {
        self.inner
            .tx_commit_count
            .load(std::sync::atomic::Ordering::Acquire)
    }

    /// Returns the number of uncompacted WAL delta records pending snapshot checkpoint.
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub fn pending_wal_records_count(&self) -> usize {
        self.inner
            .pending_wal_records
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Registers a post-commit listener invoked inside the writer critical section in commit order.
    pub fn register_post_commit_listener(&self, listener: PostCommitListener) -> u64 {
        let id = self
            .inner
            .next_listener_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut guard = self
            .inner
            .post_commit_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.push((id, listener));
        id
    }

    /// Unregisters a previously registered post-commit listener.
    pub fn remove_post_commit_listener(&self, id: u64) {
        let mut guard = self
            .inner
            .post_commit_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|(entry_id, _)| *entry_id != id);
    }

    /// Registers a listener notified when a committed transaction removes or replaces a character session.
    pub fn register_session_offline_listener(&self, listener: SessionOfflineListener) -> u64 {
        let id = self
            .inner
            .next_listener_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut guard = self
            .inner
            .session_offline_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.push((id, listener));
        id
    }

    /// Unregisters a previously registered session-offline listener.
    pub fn remove_session_offline_listener(&self, id: u64) {
        let mut guard = self
            .inner
            .session_offline_listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.retain(|(entry_id, _)| *entry_id != id);
    }

    /// Returns a reference to the external block-persisted [`EntityIdAllocator`].
    pub fn entity_id_allocator(&self) -> &EntityIdAllocator {
        &self.inner.entity_ids
    }

    /// Runs `f` with a shared reference to the backing SQLite connection if the writer mutex is uncontended.
    pub fn try_with_sqlite_conn<R>(&self, f: impl FnOnce(&rusqlite::Connection) -> R) -> Option<R> {
        self.inner.writer.try_lock().ok().map(|w| f(&w.conn))
    }

    /// Runs `f` with exclusive access to the backing SQLite connection if the writer mutex is uncontended.
    pub fn try_with_sqlite_conn_mut<R>(
        &self,
        f: impl FnOnce(&mut rusqlite::Connection) -> R,
    ) -> Option<R> {
        self.inner.writer.try_lock().ok().map(|mut w| f(&mut w.conn))
    }

    /// Runs `f` with exclusive access to the backing SQLite connection under the writer lock.
    pub fn with_sqlite_conn<R>(&self, f: impl FnOnce(&mut rusqlite::Connection) -> R) -> R {
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut writer.conn)
    }

    /// Runs `f` with exclusive access to the backing SQLite connection when the current thread
    /// does not already hold the repository write lock, preventing same-thread re-entrant
    /// deadlocks during nested post-commit / checkpoint flushes.
    pub fn with_sqlite_conn_if_unlocked<R>(
        &self,
        f: impl FnOnce(&mut rusqlite::Connection) -> R,
    ) -> Option<R> {
        if DB_WRITE_LOCK_DEPTH.with(|d| d.get() > 0) {
            return None;
        }
        Some(self.with_sqlite_conn(f))
    }

    /// Configures a single-use [`TxFaultPlan`] injected on the next non-empty commit (`#915`).
    #[doc(hidden)]
    pub fn set_fault_plan_for_test(&self, plan: TxFaultPlan) {
        self.inner
            .fault_plan
            .store(plan.encode(), std::sync::atomic::Ordering::SeqCst);
    }

    #[inline]
    pub(crate) fn bump_state_epoch(&self) {
        self.inner
            .state_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// Returns `true` when this repository is an ephemeral `:memory:` instance with no backing SQLite or snapshot file.
    pub fn is_ephemeral_in_memory(&self) -> bool {
        #[cfg(any(test, feature = "legacy-json-snapshot"))]
        {
            self.inner.sqlite_path.is_none() && self.inner.snapshot_path.is_none()
        }
        #[cfg(not(any(test, feature = "legacy-json-snapshot")))]
        {
            self.inner.sqlite_path.is_none()
        }
    }

    /// Returns the shared [`crate::clock::ServerClock`] for this repository (`T-7`).
    pub fn clock(&self) -> std::sync::Arc<dyn crate::clock::ServerClock> {
        self.inner
            .clock
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Replaces the [`crate::clock::ServerClock`] used by this repository (`T-7`).
    pub fn set_clock(&self, clock: std::sync::Arc<dyn crate::clock::ServerClock>) {
        *self.inner.clock.write().unwrap_or_else(|e| e.into_inner()) = clock;
    }

    /// Returns the current server Unix timestamp in seconds from the injected [`crate::clock::ServerClock`] (`T-7`).
    pub fn now_unix_secs(&self) -> u64 {
        self.clock().now_unix_secs()
    }

    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub(crate) fn wal_path_for(path: &Path) -> std::path::PathBuf {
        WorldRepositoryInner::wal_path_for(path)
    }

    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    fn is_sqlite_extension(path: &Path) -> bool {
        matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("sqlite" | "sqlite3" | "db")
        )
    }

    /// Opens or initializes a durable relational SQLite world database at `path`, applies schema
    /// migrations (`schema_migrations`), and loads the persisted world state (`D-3`).
    pub fn open_sqlite(path: impl AsRef<Path>) -> Result<Self, String> {
        Self::open_sqlite_with_options(path, sqlite_store::default_quarantine_unreadable())
    }

    /// Opens or initializes a durable relational SQLite world database at `path` with explicit
    /// `quarantine_unreadable` behavior (`#906` / `#856`).
    ///
    /// When `quarantine_unreadable` is `false` (the default), any unreadable or corrupt row in any
    /// SQLite table fails closed with an error naming the table and primary key. When `true`,
    /// unreadable rows are moved into `quarantine_rows` inside a transaction and deleted from the
    /// source table before startup proceeds.
    pub fn open_sqlite_with_options(
        path: impl AsRef<Path>,
        quarantine_unreadable: bool,
    ) -> Result<Self, String> {
        let target = path.as_ref();
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
        }
        let conn = rusqlite::Connection::open(target).map_err(|e| e.to_string())?;
        sqlite_store::apply_migrations(&conn)?;
        let snap =
            sqlite_store::load_snapshot_from_sqlite_with_options(&conn, quarantine_unreadable)?;
        let entity_block = sqlite_store::load_entity_block_from_sqlite(&conn)?;
        let jwt_secret =
            sqlite_store::load_or_init_jwt_secret(&conn, Self::generate_random_secret_32)?;
        let auth_runtime = sqlite_store::load_auth_runtime_from_sqlite(&conn, jwt_secret)?;
        let clock_offset_secs = sqlite_store::system_checkpoint::load_clock_offset_secs(&conn)?;
        let repo = Self::from_parts(
            snap,
            conn,
            entity_block,
            Some(target.to_path_buf()),
            auth_runtime,
        );
        repo.clock().restore_offset_secs(clock_offset_secs);
        Ok(repo)
    }

    /// Returns all rows quarantined into `quarantine_rows` in the backing SQLite database (`#906`).
    pub fn quarantined_rows(&self) -> Result<Vec<sqlite_store::QuarantinedRow>, String> {
        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        sqlite_store::list_quarantined_rows(&writer.conn)
    }

    /// Appends a GM slash-command audit record directly to the append-only SQLite `gm_audit_log` table (`ECO-86`).
    ///
    /// Writes outside `WorldStateSnapshot` so slash commands never trigger hot-snapshot WAL churn
    /// or truncate historical audit entries at a fixed cap.
    pub fn append_gm_audit_entry(
        &self,
        char_id: i64,
        cmd: &str,
        ts_unix: u64,
        ok: bool,
    ) -> Result<i64, String> {
        self.with_sqlite_conn(|conn| {
            conn.execute(
                "INSERT INTO gm_audit_log (char_id, cmd, ts_unix, ok) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![char_id, cmd, ts_unix as i64, i64::from(ok)],
            )
            .map_err(|e| format!("gm_audit_log insert failed: {e}"))?;
            Ok(conn.last_insert_rowid())
        })
    }

    /// Returns all append-only GM slash-command audit entries in insertion order (`ECO-86`).
    pub fn list_gm_audit_log(&self) -> Result<Vec<crate::types::GmAuditEntry>, String> {
        self.with_sqlite_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, char_id, cmd, ts_unix, ok FROM gm_audit_log ORDER BY id ASC",
                )
                .map_err(|e| format!("gm_audit_log prepare failed: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    let ts_raw: i64 = row.get(3)?;
                    let ok_raw: i64 = row.get(4)?;
                    Ok(crate::types::GmAuditEntry {
                        id: row.get(0)?,
                        char_id: row.get(1)?,
                        cmd: row.get(2)?,
                        ts_unix: ts_raw.max(0) as u64,
                        ok: ok_raw != 0,
                    })
                })
                .map_err(|e| format!("gm_audit_log query failed: {e}"))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("gm_audit_log row decode failed: {e}"))
        })
    }

    /// Returns the file path of the backing SQLite database if opened via [`Self::open_sqlite`].
    pub fn sqlite_path(&self) -> Option<&Path> {
        self.inner.sqlite_path.as_deref()
    }

    /// Returns the persisted `world_meta.unrebased_clock_offset_secs` from the backing SQLite database (`#1061`).
    pub fn persisted_unrebased_clock_offset_secs(&self) -> Result<u64, String> {
        self.with_sqlite_conn(|conn| {
            sqlite_store::system_checkpoint::load_unrebased_clock_offset_secs(conn)
        })
    }

    /// Saves the current snapshot state directly into a SQLite database at `path`, including
    /// durable `AuthRuntimeState` (`jwt_signing_secret`, `revoked_jtis`, `kicked_users`, and
    /// SHA-256-digested `refresh_tokens`) (`#540`).
    pub fn save_to_sqlite(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let repo = Self::open_sqlite(path)?;
        let snap = self.read_state();
        let offset_secs = self.clock().offset_secs();
        let unrebased_offset_secs = self.persisted_unrebased_clock_offset_secs()?;
        let auth_rt = self
            .inner
            .auth_runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let audit_entries = self.list_gm_audit_log()?;
        let mut writer = repo.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        sqlite_store::replace_sqlite_from_snapshot(&mut writer.conn, &snap)?;
        sqlite_store::system_checkpoint::persist_clock_offset_secs(&writer.conn, offset_secs)?;
        sqlite_store::system_checkpoint::persist_unrebased_clock_offset_secs(
            &writer.conn,
            unrebased_offset_secs,
        )?;
        sqlite_store::save_jwt_secret(&writer.conn, &auth_rt.jwt_signing_secret)?;
        sqlite_store::replace_auth_runtime_in_sqlite(&mut writer.conn, &auth_rt)?;
        {
            let tx = writer
                .conn
                .transaction()
                .map_err(|e| format!("gm_audit_log save transaction failed: {e}"))?;
            tx.execute("DELETE FROM gm_audit_log", [])
                .map_err(|e| format!("gm_audit_log clear failed: {e}"))?;
            let seq_exists: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_sequence')",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| format!("sqlite_sequence lookup failed: {e}"))?;
            if seq_exists {
                tx.execute(
                    "DELETE FROM sqlite_sequence WHERE name = 'gm_audit_log'",
                    [],
                )
                .map_err(|e| format!("gm_audit_log sequence clear failed: {e}"))?;
            }
            for entry in &audit_entries {
                tx.execute(
                    "INSERT INTO gm_audit_log (id, char_id, cmd, ts_unix, ok) VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        entry.id,
                        entry.char_id,
                        &entry.cmd,
                        entry.ts_unix as i64,
                        i64::from(entry.ok),
                    ],
                )
                .map_err(|e| format!("gm_audit_log copy failed: {e}"))?;
            }
            tx.commit()
                .map_err(|e| format!("gm_audit_log commit failed: {e}"))?;
        }
        Ok(())
    }

    /// Prunes expired `revoked_jtis` and expired `refresh_tokens` from both in-memory
    /// `AuthRuntimeState` and SQLite storage relative to `now_unix` (`#540`).
    pub fn prune_expired_auth_runtime(&self, now_unix: u64) -> usize {
        let (mem_pruned, cutoff) = {
            let mut rt = self
                .inner
                .auth_runtime
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let mem_pruned = sqlite_store::prune_auth_runtime_locked(&mut rt, now_unix);
            (mem_pruned, rt.last_auth_now_unix)
        };
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _ = sqlite_store::persist_prune_expired(&mut writer.conn, cutoff);
        mem_pruned
    }

    /// Creates a production `WorldRepository` with an empty account, character, and player item table
    /// prior to loading `EVOMU_DB_PATH` (`R22-P1-5`, `R23-P0-1`, `R24-P1-1`, `D-3`).
    pub fn new_empty() -> Self {
        let db_path = {
            #[cfg(test)]
            let _env_guard = crate::lock_test_env_read();
            std::env::var("EVOMU_DB_PATH")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(std::path::PathBuf::from)
        };
        if let Some(p) = db_path {
            return Self::open_sqlite(p)
                .expect("Failed to load or initialize persisted WorldRepository SQLite database");
        }
        Self::new_in_memory()
            .expect("Failed to initialize in-memory WorldRepository database")
    }

    /// Creates an ephemeral in-memory `WorldRepository` backed by an empty `:memory:` SQLite store.
    pub fn new_in_memory() -> Result<Self, String> {
        let market_orders = CowMap::new();
        let system_states = CowCell::new(HashMap::new());
        let mut initial_snap = WorldStateSnapshot {
            next_entity_id: 200_000_000,
            wal_seq: 0,
            markets_seeded: false,
            accounts: CowCell::new(HashMap::new()),
            characters: crate::indexed_tables::IndexedCharacterTable::new(),
            skills: CowMap::new(),
            skill_queues: SkillQueueMap::new(),
            jump_clones: CowCell::new(HashMap::new()),
            active_implants: CowCell::new(HashMap::new()),
            items: crate::indexed_tables::IndexedItemTable::new(),
            saved_fittings: CowCell::new(HashMap::new()),
            market_orders,
            wallet_journal: CowIdVec::new(),
            contracts: CowCell::new(HashMap::new()),
            industry_jobs: CowCell::new(HashMap::new()),
            planetary_colonies: CowCell::new(HashMap::new()),
            missions: crate::missions::MissionInstanceStore::new(),
            mission_tally: CowCell::new(HashMap::new()),
            standing_transactions: CowCell::new(HashMap::new()),
            npe_progress: CowCell::new(HashMap::new()),
            bookmarks: CowCell::new(HashMap::new()),
            mails: CowIdVec::new(),
            fleets: CowCell::new(HashMap::new()),
            corporations: CowCell::new(HashMap::new()),
            alliances: crate::indexed_tables::IndexedAllianceTable::new(),
            wars: CowCell::new(HashMap::new()),
            corp_projects: CowCell::new(HashMap::new()),
            killmails: crate::indexed_tables::IndexedKillmailTable::new(),
            kill_rights: CowCell::new(HashMap::new()),
            structures: CowMap::new(),
            system_states,
            committed_idempotency_keys: CowCell::new(HashSet::new()),
            licensed_skins: CowCell::new(HashMap::new()),
            applied_ship_skins: CowCell::new(HashMap::new()),
            chat_channels: CowCell::new(HashMap::new()),
            cosmic_signatures: CowCell::new(HashMap::new()),
            scanned_signatures: CowCell::new(HashSet::new()),
            character_scan_progress: CowCell::new(HashMap::new()),
            read_mails: CowCell::new(HashSet::new()),
            deleted_mails: CowCell::new(HashSet::new()),
            mail_labels: CowCell::new(HashMap::new()),
            mail_assigned_labels: CowCell::new(HashMap::new()),
            bookmark_folders: CowCell::new(HashMap::new()),
            wh_polarizations: CowCell::new(HashMap::new()),
            mining_ledger: CowCell::new(Vec::new()),
            module_online_states: CowCell::new(HashMap::new()),
            module_active_states: CowCell::new(HashSet::new()),
            module_active_charges: CowCell::new(HashMap::new()),
            ship_fit_inputs: CowCell::new(HashMap::new()),
            weapon_banks: CowCell::new(HashMap::new()),
            asteroids: CowCell::new(HashMap::new()),
            moon_extractions: CowCell::new(HashMap::new()),
            auto_moon_miners: CowCell::new(HashMap::new()),
            observer_mining_ledger: CowCell::new(HashMap::new()),
            paused_skill_queues: CowCell::new(HashSet::new()),
            cosmic_anomalies: CowCell::new(HashMap::new()),
            sov_prospecting_levels: CowCell::new(HashMap::new()),
            last_mission_decline_times: CowCell::new(HashMap::new()),
            character_last_jump_unix: CowCell::new(HashMap::new()),
            character_cspa_charges: CowCell::new(HashMap::new()),
            mail_timestamps: CowMap::new(),
            character_login_stats: CowCell::new(HashMap::new()),
            item_custom_names: CowMap::new(),
            item_positions: CowCell::new(HashMap::new()),
            structure_vulnerability_windows: CowCell::new(HashMap::new()),
            skill_history: CowCell::new(HashMap::new()),
            character_doll_info: CowCell::new(HashMap::new()),
            ..Default::default()
        };
        initial_snap.fold_legacy_plex_balances();
        initial_snap.reconcile_id_counters();
        initial_snap.backfill_fw_system_occupations();
        let mut conn = rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?;
        sqlite_store::apply_migrations(&conn)?;
        sqlite_store::replace_sqlite_from_snapshot(&mut conn, &initial_snap)?;
        let jwt_secret =
            sqlite_store::load_or_init_jwt_secret(&conn, Self::generate_random_secret_32)?;
        let entity_block = initial_snap.next_entity_id.max(200_000_000);

        Ok(Self::from_parts(
            initial_snap,
            conn,
            entity_block,
            None,
            AuthRuntimeState::new(jwt_secret),
        ))
    }

    /// Creates a `WorldRepository` with an empty player state, then loads `snapshot_path`
    /// if it already exists on disk without clearing any loaded accounts, characters, skills, or items.
    /// When `snapshot_path` has a `.sqlite`/`.sqlite3`/`.db` extension, opens the relational SQLite
    /// store directly via [`Self::open_sqlite`] (`D-3`).
    /// Returns `Err` if loading or initializing fails, refusing to start with an empty world over an
    /// unreadable save (`R23-P0-1`, `R24-P1-1`, `S-5`, `D-3`).
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub fn new_empty_with_snapshot_path(
        snapshot_path: Option<std::path::PathBuf>,
    ) -> Result<Self, String> {
        if let Some(ref p) = snapshot_path {
            if Self::is_sqlite_extension(p) {
                return Self::open_sqlite(p);
            }
        }

        let mut repo = Self::new_in_memory()?;
        if let Some(ref p) = snapshot_path {
            if p.exists() {
                repo.load_snapshot_from_file(p)?;
            } else {
                repo.save_snapshot_to_file(p)?;
            }
            repo.set_snapshot_path_on_init(snapshot_path);
        }
        Ok(repo)
    }
    /// Serializes and atomically flushes the in-memory world snapshot to disk.
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    fn save_snapshot_locked(&self, target: &Path, snap: &WorldStateSnapshot) -> Result<(), String> {
        self.inner.save_snapshot_locked(target, snap)
    }

    /// Saves a compact checkpoint of the complete transactional world state to a JSON snapshot file
    /// (`M1` durable persistence) under `inner` + `wal_lock`, using an atomic temp-file write + `fsync` +
    /// rename and atomic `.json.wal` checkpoint rotation (`R21-P1-5`).
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub fn save_snapshot_to_file(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _wal_guard = self.inner.wal_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.save_snapshot_locked(path.as_ref(), &writer.working)
    }

    /// Appends a single compact JSONL delta record to `<path>.json.wal` with `sync_data()` (`fsync`)
    /// while holding `inner` and `wal_lock`, truncating any uncleaned partial tail before appending,
    /// performing best-effort `set_len(prev_len)` + `sync_all()` rollback on write/sync error, and
    /// treating periodic post-sync checkpoint compaction as retryable (`R21-P1-5`, `R25-P1-1`).
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub(crate) fn append_wal_delta_locked(
        &self,
        path: &Path,
        snap: &WorldStateSnapshot,
        delta: &WorldStateWalDelta,
    ) -> Result<(), String> {
        use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
        if !path.exists() {
            return self.save_snapshot_locked(path, snap);
        }
        let wal_path = Self::wal_path_for(path);
        let mut line = serde_json::to_vec(delta).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&wal_path)
            .map_err(|e| e.to_string())?;

        // Find the byte offset of the last newline boundary so any uncleaned partial write at the
        // tail of `.json.wal` is truncated before appending without re-parsing prior records (`R25-P1-1`).
        let mut existing = Vec::new();
        file.read_to_end(&mut existing).map_err(|e| e.to_string())?;
        let prev_len: u64 = if existing.ends_with(b"\n") {
            existing.len() as u64
        } else {
            existing
                .iter()
                .rposition(|&b| b == b'\n')
                .map(|idx| (idx + 1) as u64)
                .unwrap_or(0)
        };
        if existing.len() as u64 != prev_len {
            file.set_len(prev_len).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        }
        file.seek(SeekFrom::Start(prev_len))
            .map_err(|e| e.to_string())?;

        let write_and_sync = (|| -> Result<(), String> {
            file.write_all(&line).map_err(|e| e.to_string())?;
            file.sync_data().map_err(|e| e.to_string())?;
            Ok(())
        })();

        if let Err(mut err) = write_and_sync {
            if let Err(trunc_err) = file.set_len(prev_len).and_then(|()| file.sync_all()) {
                err = format!("{err}; rollback set_len/sync_all also failed: {trunc_err}");
            }
            return Err(err);
        }

        let count = self
            .inner
            .pending_wal_records
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        if count >= WAL_CHECKPOINT_INTERVAL && count % WAL_CHECKPOINT_INTERVAL == 0 {
            // Once the WAL line is durably written and synced, treat checkpoint compaction as a
            // retryable background operation once per interval (`R25-P1-1`).
            let _ = self.save_snapshot_locked(path, snap);
        }
        Ok(())
    }

    /// Restores the transactional world state from a JSON snapshot file and replays any
    /// uncompacted incremental `.json.wal` delta records in strict monotonic `seq` order,
    /// tolerating and healing a truncated/torn trailing WAL record from a prior crash and
    /// rejecting duplicate sequence numbers (`R21-P1-5`, `R24-P1-1`, `R25-P1-1`).
    #[cfg(any(test, feature = "legacy-json-snapshot"))]
    pub fn load_snapshot_from_file(&self, path: impl AsRef<Path>) -> Result<(), String> {
        use std::io::Write as _;
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        let _wal_guard = self.inner.wal_lock.lock().unwrap_or_else(|e| e.into_inner());
        let target = path.as_ref();
        let json = std::fs::read_to_string(target).map_err(|e| e.to_string())?;
        let mut snap: WorldStateSnapshot =
            serde_json::from_str(&json).map_err(|e| e.to_string())?;
        let wal_path = Self::wal_path_for(target);
        if wal_path.exists() {
            let wal_text = std::fs::read_to_string(&wal_path).map_err(|e| e.to_string())?;
            let non_empty_lines: Vec<&str> = wal_text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            let mut deltas: Vec<WorldStateWalDelta> = Vec::new();
            let mut seen_seqs: HashSet<u64> = HashSet::new();
            let mut had_torn_tail = false;
            for (idx, line) in non_empty_lines.iter().enumerate() {
                match serde_json::from_str::<WorldStateWalDelta>(line) {
                    Ok(delta) => {
                        if delta.seq == 0 || !seen_seqs.insert(delta.seq) {
                            return Err(format!(
                                "Duplicate or invalid WAL record sequence number {} at line {}",
                                delta.seq,
                                idx + 1
                            ));
                        }
                        deltas.push(delta);
                    }
                    Err(e) => {
                        if idx + 1 == non_empty_lines.len() {
                            had_torn_tail = true;
                            break;
                        }
                        return Err(format!(
                            "Corrupt non-trailing WAL record at line {}: {}",
                            idx + 1,
                            e
                        ));
                    }
                }
            }
            if had_torn_tail {
                let wal_tmp = target.with_extension("json.wal.tmp");
                let mut healed = std::fs::File::create(&wal_tmp).map_err(|e| e.to_string())?;
                for d in &deltas {
                    let mut line = serde_json::to_vec(d).map_err(|e| e.to_string())?;
                    line.push(b'\n');
                    healed.write_all(&line).map_err(|e| e.to_string())?;
                }
                healed.sync_all().map_err(|e| e.to_string())?;
                std::fs::rename(&wal_tmp, &wal_path).map_err(|e| e.to_string())?;
            }
            deltas.sort_by_key(|d| d.seq);
            let valid_count = deltas.len();
            for delta in deltas {
                if delta.seq != 0 && delta.seq <= snap.wal_seq {
                    continue;
                }
                delta.apply_to(&mut snap);
            }
            self.inner
                .pending_wal_records
                .store(valid_count, std::sync::atomic::Ordering::SeqCst);
        }
        snap.fold_legacy_plex_balances();
        snap.migrate_legacy_service_state();
        snap.reconcile_id_counters();
        snap.backfill_fw_system_occupations();
        for (&sid, st) in &mut snap.system_states {
            st.solar_system_id = sid;
        }
        sqlite_store::replace_sqlite_from_snapshot(&mut writer.conn, &snap)?;
        writer
            .conn
            .execute(
                "INSERT OR REPLACE INTO world_meta (meta_key, meta_value) VALUES ('next_entity_block', ?1)",
                rusqlite::params![snap.next_entity_id.max(200_000_000)],
            )
            .map_err(|e| e.to_string())?;
        self.inner
            .entity_ids
            .reset_from_load(snap.next_entity_id, snap.next_entity_id);
        self.inner
            .entity_ids
            .replace_referenced_ids(snap.collect_referenced_entity_ids());
        writer.seq = snap.wal_seq;
        snap.settle_secondary_indexes();
        writer.working = snap;
        *self.inner.published.write().unwrap_or_else(|e| e.into_inner()) =
            std::sync::Arc::new(writer.working.clone());
        self.bump_state_epoch();
        Ok(())
    }

    #[track_caller]
    pub(crate) fn read_state(&self) -> std::sync::Arc<WorldStateSnapshot> {
        if !self.is_write_locked_by_current_thread() {
            crate::lock_rank::assert_locks_below(RANK_WORLD_INNER);
        }
        let snap = std::sync::Arc::clone(
            &self.inner.published.read().unwrap_or_else(|e| e.into_inner()),
        );
        #[cfg(any(test, debug_assertions))]
        snap.assert_secondary_indexes_settled();
        snap
    }

    #[track_caller]
    pub(crate) fn try_read_state(&self) -> Option<std::sync::Arc<WorldStateSnapshot>> {
        if !self.is_write_locked_by_current_thread() {
            crate::lock_rank::assert_locks_below(RANK_WORLD_INNER);
        }
        let snap = self
            .inner
            .published
            .try_read()
            .ok()
            .map(|g| std::sync::Arc::clone(&g));
        #[cfg(any(test, debug_assertions))]
        if let Some(ref s) = snap {
            s.assert_secondary_indexes_settled();
        }
        snap
    }

    #[track_caller]
    fn run_read_snapshot(&self, f: &mut dyn FnMut(&WorldStateSnapshot)) {
        let guard = self.read_state();
        f(&guard);
    }

    #[track_caller]
    fn run_try_read_snapshot(&self, f: &mut dyn FnMut(&WorldStateSnapshot)) -> bool {
        if let Some(guard) = self.try_read_state() {
            f(&guard);
            true
        } else {
            false
        }
    }

    /// Executes a single-writer Copy-on-Write transaction against the authoritative working
    /// snapshot and durable SQLite database (`RFC-2 §3.2–§3.4`, `#915`).
    #[track_caller]
    pub fn tx<T, E>(&self, label: &'static str, f: impl FnOnce(&mut WorldTx<'_>) -> Result<T, E>) -> Result<T, E>
    where
        E: crate::tx_engine::FromTxError,
    {
        if let Some(prev_err) = self.check_tx_poison() {
            return Err(E::from_tx_error(TxError::Persist(format!(
                "dispatch transaction aborted due to earlier persistence failure: {prev_err}"
            ))));
        }

        #[cfg(any(test, feature = "testkit"))]
        struct WriterWaiterGuard<'a>(&'a std::sync::atomic::AtomicUsize);
        #[cfg(any(test, feature = "testkit"))]
        impl Drop for WriterWaiterGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, std::sync::atomic::Ordering::Release);
            }
        }
        #[cfg(any(test, feature = "testkit"))]
        self.inner
            .writer_waiters
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        #[cfg(any(test, feature = "testkit"))]
        let writer_waiter_guard = WriterWaiterGuard(&self.inner.writer_waiters);
        let mut writer_guard = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(any(test, feature = "testkit"))]
        drop(writer_waiter_guard);
        let writer: &mut WorldWriter = &mut *writer_guard;
        let _write_depth_guard = DbWriteLockDepthGuard::enter();

        writer.working.next_entity_id =
            writer.working.next_entity_id.max(self.inner.entity_ids.current());
        writer.working.settle_secondary_indexes();
        let before = writer.working.clone();
        let pre_alloc_snap_id = writer.working.next_entity_id;

        let mut effects = Effects::default();
        let closure_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut wtx = WorldTx {
                snap: &mut writer.working,
                effects: &mut effects,
                entity_ids: &self.inner.entity_ids,
                conn: &writer.conn,
                clock_offset_secs: None,
                unrebased_clock_offset_secs: None,
            };
            f(&mut wtx).map(|v| {
                (
                    v,
                    wtx.clock_offset_secs,
                    wtx.unrebased_clock_offset_secs,
                )
            })
        }));

        let (val, clock_offset_secs, unrebased_clock_offset_secs) = match closure_res {
            Err(panic_payload) => {
                let msg = panic_payload_message(&*panic_payload);
                PERSIST_TX_PANICS_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                tracing::error!("WorldRepository::tx `{label}` panicked (restoring pre-tx snapshot): {msg}");
                    if writer.working.next_entity_id > pre_alloc_snap_id {
                        let _ = self
                            .inner
                            .entity_ids
                            .advance_to(&writer.conn, writer.working.next_entity_id);
                    }
                    writer.working = before;
                    writer.working.next_entity_id =
                        writer.working.next_entity_id.max(self.inner.entity_ids.current());
                    drop(effects);
                    let tx_err = TxError::Panicked { label, msg };
                    self.record_tx_error(&tx_err);
                    return Err(E::from_tx_error(tx_err));
                }
                Ok(Err(err)) => {
                    if writer.working.next_entity_id > pre_alloc_snap_id {
                        let _ = self
                            .inner
                            .entity_ids
                            .advance_to(&writer.conn, writer.working.next_entity_id);
                    }
                    writer.working = before;
                    writer.working.next_entity_id =
                        writer.working.next_entity_id.max(self.inner.entity_ids.current());
                    drop(effects);
                    return Err(err);
                }
                Ok(Ok(val)) => val,
            };

            if writer.working.next_entity_id > pre_alloc_snap_id {
                if let Err(err) = self
                    .inner
                    .entity_ids
                    .advance_to(&writer.conn, writer.working.next_entity_id)
                {
                    PERSIST_FAILURES_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    writer.working = before;
                    writer.working.next_entity_id =
                        writer.working.next_entity_id.max(self.inner.entity_ids.current());
                    drop(effects);
                    let tx_err = TxError::Persist(err);
                    self.record_tx_error(&tx_err);
                    return Err(E::from_tx_error(tx_err));
                }
            }

        writer.working.wallet_journal.reconcile_indexes();
        writer.working.mails.reconcile_indexes();
        writer.working.char_lp_logs.reconcile_id_index();

        if !before.system_states.ptr_eq(&writer.working.system_states) {
            for (&sid, st) in &mut writer.working.system_states {
                if st.solar_system_id != sid {
                    st.solar_system_id = sid;
                }
            }
        }

        let mut changes = ChangeSet::diff(writer.seq.saturating_add(1), &before, &writer.working);
        let did_mutate = !changes.is_empty();
        let has_clock_offset =
            clock_offset_secs.is_some() || unrebased_clock_offset_secs.is_some();
        let ephemeral_changed =
            before.transient_item_attributes != writer.working.transient_item_attributes
                || before.sessions != writer.working.sessions
                || before.transient_items != writer.working.transient_items
                || before.sp6_lifecycle.nanite_paste_shortfall
                    != writer.working.sp6_lifecycle.nanite_paste_shortfall
                || before.sp6_lifecycle.post_unlock_committed_seq
                    != writer.working.sp6_lifecycle.post_unlock_committed_seq;

        if did_mutate || has_clock_offset {
            #[cfg(any(test, feature = "legacy-json-snapshot"))]
            let mut need_wal_delta = false;

            if did_mutate {
                if let Err(val_err) =
                    validate_changeset(&changes, &before, &writer.working, DEFAULT_MAX_ROW_JSON_BYTES)
                {
                    writer.working = before;
                    writer.working.next_entity_id =
                        writer.working.next_entity_id.max(self.inner.entity_ids.current());
                    drop(effects);
                    self.record_tx_error(&val_err);
                    return Err(E::from_tx_error(val_err));
                }

                let prev_wal_seq = before.wal_seq;
                if writer.working.wal_seq <= prev_wal_seq {
                    writer.working.wal_seq = prev_wal_seq.saturating_add(1);
                    changes.wal_seq = writer.working.wal_seq;
                    changes.meta_changed = true;
                }

                #[cfg(any(test, feature = "legacy-json-snapshot"))]
                {
                    need_wal_delta =
                        self.inner.snapshot_path.is_some() && self.inner.sqlite_path.is_none();
                }

                // Cold domains are synced directly via `ChangeSet::cold_domains` in `apply_changeset_to_sqlite`
                // (#915 / #921); hot CowMap and domain_rows mutations skip cold domain syncs completely.
                #[cfg(test)]
                if changes.cold_domains.any() {
                    THREAD_COLD_DOMAIN_SYNCS.with(|c| c.set(c.get().saturating_add(1)));
                }
            }
            let fault_plan = TxFaultPlan::decode(
                self.inner
                    .fault_plan
                    .swap(0, std::sync::atomic::Ordering::SeqCst),
            );

            let persist_res = (|| -> Result<(), TxError> {
                let WorldWriter {
                    ref working,
                    ref mut conn,
                    ..
                } = *writer;
                let sql_tx = conn
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(|e| TxError::Persist(e.to_string()))?;
                let mut exec = TxSqlExecutor::new(&sql_tx, fault_plan);
                if did_mutate {
                    #[cfg(any(test, feature = "legacy-json-snapshot"))]
                    let mut delta = apply_changeset_to_sqlite(
                        &mut exec,
                        &before,
                        working,
                        &changes,
                        need_wal_delta,
                    )?;
                    #[cfg(not(any(test, feature = "legacy-json-snapshot")))]
                    apply_changeset_to_sqlite(&mut exec, &before, working, &changes)?;
                    persist_tx_clock_offsets(
                        &sql_tx,
                        clock_offset_secs,
                        unrebased_clock_offset_secs,
                    )?;
                    exec.check_commit_fault()?;
                    #[cfg(any(test, feature = "legacy-json-snapshot"))]
                    if need_wal_delta {
                        if let Some(ref p) = self.inner.snapshot_path {
                            let _wal_guard =
                                self.inner.wal_lock.lock().unwrap_or_else(|e| e.into_inner());
                            delta.seq = working.wal_seq;
                            self.append_wal_delta_locked(p, working, &delta)
                                .map_err(TxError::Persist)?;
                        }
                    }
                } else {
                    persist_tx_clock_offsets(
                        &sql_tx,
                        clock_offset_secs,
                        unrebased_clock_offset_secs,
                    )?;
                    exec.check_commit_fault()?;
                }
                sql_tx.commit().map_err(|e| TxError::Persist(e.to_string()))?;
                Ok(())
            })();

            match persist_res {
                Ok(()) => {
                    if did_mutate {
                        writer.seq = changes.seq;
                        writer.working.settle_secondary_indexes();
                        *self.inner.published.write().unwrap_or_else(|e| e.into_inner()) =
                            std::sync::Arc::new(writer.working.clone());
                        self.inner
                            .tx_commit_count
                            .fetch_add(1, std::sync::atomic::Ordering::Release);
                        self.bump_state_epoch();
                        if !changes.characters.is_empty() || changes.cold_domains.part1_cold {
                            let _ = self
                                .inner
                                .entity_ids
                                .commit_counter_sync(&writer.conn, writer.working.next_entity_id);
                        }
                    } else if ephemeral_changed {
                        writer.working.settle_secondary_indexes();
                        *self.inner.published.write().unwrap_or_else(|e| e.into_inner()) =
                            std::sync::Arc::new(writer.working.clone());
                    }
                }
                Err(persist_err) => {
                    PERSIST_FAILURES_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    tracing::error!(
                        "WorldRepository::tx `{label}` SQLite commit aborted (restoring pre-tx snapshot): {persist_err}"
                    );
                    writer.working = before;
                    writer.working.next_entity_id =
                        writer.working.next_entity_id.max(self.inner.entity_ids.current());
                    drop(effects);
                    self.record_tx_error(&persist_err);
                    return Err(E::from_tx_error(persist_err));
                }
            }
        } else if ephemeral_changed {
            writer.working.settle_secondary_indexes();
            *self.inner.published.write().unwrap_or_else(|e| e.into_inner()) =
                std::sync::Arc::new(writer.working.clone());
        }

        if did_mutate || !effects.is_empty() {
            let listeners: Vec<PostCommitListener> = self
                .inner
                .post_commit_listeners
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .iter()
                .map(|(_, l)| std::sync::Arc::clone(l))
                .collect();
            let scope_opt = self.dispatch_scope.as_deref();
            for listener in listeners {
                listener(&writer.working, &changes, &effects, scope_opt);
            }
            if !effects.is_empty() {
                effects.run_callbacks(&changes);
            }
        }

        if before.sessions != writer.working.sessions {
            let offline_chars: Vec<i64> = before
                .sessions
                .iter()
                .filter_map(|(&uid, prev)| {
                    let cid = prev.character_id?;
                    let stays_online = writer.working.sessions.get(&uid).is_some_and(|next| {
                        next.character_id == Some(cid) && next.session_id == prev.session_id
                    });
                    (!stays_online).then_some(cid)
                })
                .collect();
            if !offline_chars.is_empty() {
                let listeners: Vec<SessionOfflineListener> = self
                    .inner
                    .session_offline_listeners
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .iter()
                    .map(|(_, l)| std::sync::Arc::clone(l))
                    .collect();
                for listener in listeners {
                    listener(&offline_chars);
                }
            }
        }

        Ok(val)
    }

    #[track_caller]
    pub fn published_snapshot_arc(&self) -> std::sync::Arc<WorldStateSnapshot> {
        self.read_state()
    }

    #[track_caller]
    pub fn with_snapshot<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&WorldStateSnapshot) -> R,
    {
        let mut f_opt = Some(f);
        let mut out: Option<R> = None;
        self.run_read_snapshot(&mut |snap| {
            if let Some(cb) = f_opt.take() {
                out = Some(cb(snap));
            }
        });
        out.expect("with_snapshot closure must run")
    }

    #[track_caller]
    pub fn try_with_snapshot<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&WorldStateSnapshot) -> R,
    {
        let mut f_opt = Some(f);
        let mut out: Option<R> = None;
        if self.run_try_read_snapshot(&mut |snap| {
            if let Some(cb) = f_opt.take() {
                out = Some(cb(snap));
            }
        }) {
            out
        } else {
            None
        }
    }

    /// Thin wrapper over [`Self::tx`] for infallible callers.
    /// Panics if the closure itself panics or if durable validation/SQLite commit fails.
    #[track_caller]
    pub fn with_mut_snapshot<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut WorldStateSnapshot) -> R,
    {
        match self.tx("with_mut_snapshot", |wtx| Ok::<R, TxError>(f(wtx.snap))) {
            Ok(val) => val,
            Err(err) => panic!("{err}"),
        }
    }

    /// Mutates the in-memory `WorldStateSnapshot` directly without running a SQLite/WAL commit,
    /// allowing unit tests to inject corrupted in-memory state (such as `NaN` or `Infinity` floats
    /// that `FiniteFloatChecker` rejects at SQLite commit time) to test defensive RPC guards.
    #[doc(hidden)]
    pub fn corrupt_in_memory_snapshot_for_test<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut WorldStateSnapshot) -> R,
    {
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        let out = f(&mut writer.working);
        writer.working.settle_secondary_indexes();
        *self.inner.published.write().unwrap_or_else(|e| e.into_inner()) =
            std::sync::Arc::new(writer.working.clone());
        out
    }

    /// Returns `true` if the current thread currently holds the `WorldRepository` write lock
    /// (inside `tx` / `with_mut_snapshot` / `try_with_mut_snapshot`). Used to prevent re-entrant
    /// same-thread deadlocks from synchronous callbacks such as `SystemHandle::try_remove_ball`.
    pub fn is_write_locked_by_current_thread(&self) -> bool {
        DB_WRITE_LOCK_DEPTH.with(|d| d.get() > 0)
    }

    /// Synchronously commits the current entity ID counter and block high-water mark to SQLite
    /// `world_meta` (`#1087`).
    pub fn commit_entity_counter_sync(&self) -> Result<i64, String> {
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        let floor = writer
            .working
            .next_entity_id
            .max(self.inner.entity_ids.current())
            .max(200_000_000);
        let committed = self.inner.entity_ids.commit_counter_sync(&writer.conn, floor)?;
        writer.working.next_entity_id = writer.working.next_entity_id.max(committed);
        Ok(committed)
    }

    /// Thin wrapper over [`Self::tx`] preserving [`FromWalError`] compatibility for existing
    /// domain callers (`RFC-2 §3.2`).
    #[track_caller]
    pub fn try_with_mut_snapshot<F, T, E>(&self, f: F) -> Result<T, E>
    where
        F: FnOnce(&mut WorldStateSnapshot) -> Result<T, E>,
        E: FromWalError,
    {
        enum AdapterErr<E> {
            User(E),
            Tx(TxError),
        }
        impl<E> crate::tx_engine::FromTxError for AdapterErr<E> {
            fn from_tx_error(err: TxError) -> Self {
                Self::Tx(err)
            }
        }
        match self.tx("try_with_mut_snapshot", |wtx| {
            f(wtx.snap).map_err(AdapterErr::User)
        }) {
            Ok(val) => Ok(val),
            Err(AdapterErr::User(e)) => Err(e),
            Err(AdapterErr::Tx(tx_err)) => Err(E::from_wal_error(tx_err.to_string())),
        }
    }

    pub fn get_asteroid(&self, asteroid_id: i64) -> Option<AsteroidRecord> {
        self.with_snapshot(|snap| snap.asteroids.get(&asteroid_id).cloned())
    }

    pub fn get_asteroids_in_system(&self, solar_system_id: u32) -> Vec<AsteroidRecord> {
        self.with_snapshot(|snap| {
            snap.asteroids
                .values()
                .filter(|a| a.solar_system_id == solar_system_id)
                .cloned()
                .collect()
        })
    }

    pub fn spawn_asteroid(&self, record: AsteroidRecord) {
        self.with_mut_snapshot(|snap| {
            snap.asteroids.insert(record.asteroid_id, record);
        });
    }

    /// Captures a complete logical snapshot of all `WorldRepository` tables for negative-test
    /// assertions ("no rows changed") and deterministic rollback (`restore`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn snapshot_tables(&self) -> WorldTablesSnapshot {
        let snapshot = self.with_snapshot(|s| s.clone());
        let tx_commit_count = self
            .inner
            .tx_commit_count
            .load(std::sync::atomic::Ordering::SeqCst);
        WorldTablesSnapshot {
            snapshot,
            tx_commit_count,
        }
    }

    /// Restores the repository's in-memory snapshot and SQLite relational
    /// tables back to a previously captured [`WorldTablesSnapshot`].
    #[cfg(any(test, feature = "testkit"))]
    pub fn restore(&self, saved: &WorldTablesSnapshot) -> Result<(), String> {
        let mut writer = self.inner.writer.lock().unwrap_or_else(|e| e.into_inner());
        sqlite_store::replace_sqlite_from_snapshot(&mut writer.conn, &saved.snapshot)?;
        writer.working = saved.snapshot.clone();
        writer.working.settle_secondary_indexes();
        writer.seq = saved.snapshot.wal_seq;
        *self.inner.published.write().unwrap_or_else(|e| e.into_inner()) =
            std::sync::Arc::new(writer.working.clone());
        self.inner
            .tx_commit_count
            .store(saved.tx_commit_count, std::sync::atomic::Ordering::SeqCst);
        #[cfg(any(test, feature = "legacy-json-snapshot"))]
        self.inner
            .pending_wal_records
            .store(0, std::sync::atomic::Ordering::SeqCst);
        self.bump_state_epoch();
        Ok(())
    }

    /// Holds `published.write()` to deterministically test non-blocking `try_with_snapshot` contention (`#1170`).
    #[cfg(any(test, feature = "testkit"))]
    pub fn hold_published_write_for_test(
        &self,
    ) -> std::sync::RwLockWriteGuard<'_, std::sync::Arc<WorldStateSnapshot>> {
        self.inner.published.write().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns the number of callers currently blocked waiting to acquire `WorldRepository::writer` in `tx()`.
    #[cfg(any(test, feature = "testkit"))]
    pub fn writer_waiter_count_for_test(&self) -> usize {
        self.inner
            .writer_waiters
            .load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Captured snapshot of every domain table in [`WorldRepository`] for negative-test diffing and
/// rollback (`#[cfg(any(test, feature = "testkit"))]`).
#[cfg(any(test, feature = "testkit"))]
#[derive(Debug, Clone, PartialEq)]
pub struct WorldTablesSnapshot {
    pub snapshot: WorldStateSnapshot,
    pub tx_commit_count: u64,
}

#[cfg(any(test, feature = "testkit"))]
impl WorldTablesSnapshot {
    /// Returns the sorted list of top-level `WorldStateSnapshot` table/field names that differ
    /// between `self` and `other`.
    pub fn changed_tables(&self, other: &Self) -> Vec<String> {
        if self.snapshot == other.snapshot {
            return Vec::new();
        }
        let lhs = serde_json::to_value(&self.snapshot).unwrap_or(serde_json::Value::Null);
        let rhs = serde_json::to_value(&other.snapshot).unwrap_or(serde_json::Value::Null);
        match (lhs, rhs) {
            (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
                let mut changed: Vec<String> = a
                    .iter()
                    .filter_map(|(k, v)| (b.get(k) != Some(v)).then(|| k.clone()))
                    .collect();
                for k in b.keys() {
                    if !a.contains_key(k) {
                        changed.push(k.clone());
                    }
                }
                changed.sort();
                changed
            }
            _ => vec!["<root>".to_string()],
        }
    }

    /// Asserts that no domain table/field changed between `self` (before) and `after`.
    pub fn assert_unchanged(&self, after: &Self, context: &str) {
        let changed = self.changed_tables(after);
        assert!(
            changed.is_empty(),
            "{context}: expected no database tables to change, but modified: {:?}",
            changed
        );
    }
}

#[cfg(test)]
mod r4_persistence_tests {
    use super::*;

    #[test]
    fn test_r4_198_wal_delta_cold_equal_detects_blobs_and_corp_maps() {
        let old = WorldStateSnapshot::default();

        let mut new_svc = old.clone();
        new_svc.service_state_blobs.insert("cache_setting:test:k".into(), "10000".into());
        let delta_svc = WorldStateWalDelta::from_diff(&old, &new_svc);
        assert!(delta_svc.full_snapshot.is_some(), "service_state_blobs change must trigger full_snapshot");

        let mut new_domain = old.clone();
        new_domain.fleet_and_social_ops.contract_deposits.insert(1, 10_000);
        let delta_domain = WorldStateWalDelta::from_diff(&old, &new_domain);
        assert!(delta_domain.full_snapshot.is_some(), "typed domain field change must trigger full_snapshot");

        let mut new_quasar = old.clone();
        new_quasar.quasar_state_blobs.insert("entitlement_ledger".into(), "{}".into());
        let delta_quasar = WorldStateWalDelta::from_diff(&old, &new_quasar);
        assert!(delta_quasar.full_snapshot.is_some(), "quasar_state_blobs change must trigger full_snapshot");

        let mut new_limits = old.clone();
        new_limits.corp_member_limits.insert(98_000_001, 50);
        let delta_limits = WorldStateWalDelta::from_diff(&old, &new_limits);
        assert!(delta_limits.full_snapshot.is_some(), "corp_member_limits change must trigger full_snapshot");
    }

    #[test]
    fn test_system_states_rollback_preserves_solar_system_id() {
        let tmp_path = std::env::temp_dir().join(format!("evomu_db01_rollback_{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&tmp_path);
        let repo = WorldRepository::open_sqlite(&tmp_path).expect("open_sqlite");
        let sys_id = 30_045_329u32;
        repo.with_mut_snapshot(|snap| {
            // Even when inserted via `or_default()` (`solar_system_id: 0`), commit hydrates `solar_system_id`.
            let st = snap.system_states.entry(sys_id).or_default();
            st.insurgency_corruption_stage = 3;
        });
        assert_eq!(
            repo.with_snapshot(|s| s.system_states[&sys_id].solar_system_id),
            sys_id
        );

        let err_res: Result<(), String> = repo.try_with_mut_snapshot(|snap| {
            let st = snap.system_states.get_mut(&sys_id).unwrap();
            st.solar_system_id = 0;
            st.insurgency_corruption_stage = 5;
            Err("simulated transaction failure".into())
        });
        assert!(err_res.is_err());

        repo.with_snapshot(|snap| {
            let st = &snap.system_states[&sys_id];
            assert_eq!(
                st.solar_system_id, sys_id,
                "aborted transaction must preserve pre-transaction solar_system_id"
            );
            assert_eq!(st.insurgency_corruption_stage, 3);
        });
        drop(repo);
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn test_prune_expired_auth_runtime_respects_lock_ranks() {
        let repo = WorldRepository::new_empty();
        assert_eq!(repo.prune_expired_auth_runtime(1_000), 0);
        assert!(crate::lock_rank::held_lock_ranks().is_empty());

        let _leaf = repo.inner.auth_runtime.read().unwrap();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            repo.with_snapshot(|_| ());
        }));
        assert!(
            res.is_err(),
            "world transaction entry while holding RANK_LEAF must panic"
        );
    }

    #[test]
    fn test_snapshot_tables_diff_and_restore_roundtrip() {
        let tmp_path = std::env::temp_dir().join(format!(
            "evomu_snapshot_restore_{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp_path);
        let repo = WorldRepository::open_sqlite(&tmp_path).expect("open_sqlite");
        let before = repo.snapshot_tables();
        assert!(before.changed_tables(&repo.snapshot_tables()).is_empty());

        repo.with_mut_snapshot(|snap| {
            snap.next_entity_id += 5;
            snap.service_state_blobs
                .insert("test:restore".into(), "mutated".into());
        });
        let after_mut = repo.snapshot_tables();
        let changed = before.changed_tables(&after_mut);
        assert!(changed.contains(&"next_entity_id".to_string()));
        assert!(changed.contains(&"service_state_blobs".to_string()));

        repo.restore(&before).expect("restore snapshot");
        let restored = repo.snapshot_tables();
        before.assert_unchanged(&restored, "after WorldRepository::restore");

        drop(repo);
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn test_gm_audit_log_unbounded_sqlite_persistence_and_no_snapshot_churn() {
        let tmp_path = std::env::temp_dir().join(format!(
            "evomu_gm_audit_unbounded_{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&tmp_path);
        {
            let repo = WorldRepository::open_sqlite(&tmp_path).expect("open_sqlite");
            let before_snap = repo.snapshot_tables();
            let before_commits = repo.tx_commit_count();
            for i in 0..320_u64 {
                repo.append_gm_audit_entry(90_000_001, &format!("/cmd_{i}"), 1_700_000_000 + i, i % 2 == 0)
                    .expect("append_gm_audit_entry");
            }
            assert_eq!(repo.tx_commit_count(), before_commits);
            before_snap.assert_unchanged(&repo.snapshot_tables(), "gm_audit_log must not dirty WorldStateSnapshot");
            let listed = repo.list_gm_audit_log().expect("list_gm_audit_log");
            assert_eq!(listed.len(), 320);
            assert_eq!(listed.first().unwrap().cmd, "/cmd_0");
            assert_eq!(listed.last().unwrap().cmd, "/cmd_319");
        }
        let reopened = WorldRepository::open_sqlite(&tmp_path).expect("reopen sqlite");
        let reloaded = reopened.list_gm_audit_log().expect("list_gm_audit_log after reopen");
        assert_eq!(reloaded.len(), 320);
        assert_eq!(reloaded.first().unwrap().cmd, "/cmd_0");
        assert_eq!(reloaded[319].ok, false);
        drop(reopened);
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn test_save_to_sqlite_gm_audit_log_repeat_save_and_empty_overwrite() {
        let pid = std::process::id();
        let src_path = std::env::temp_dir().join(format!("evomu_gm_audit_save_src_{pid}.sqlite"));
        let dst_path = std::env::temp_dir().join(format!("evomu_gm_audit_save_dst_{pid}.sqlite"));
        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&dst_path);

        let src_repo = WorldRepository::open_sqlite(&src_path).expect("open src sqlite");
        src_repo
            .append_gm_audit_entry(90_000_001, "/heal", 1_700_000_010, true)
            .expect("append 1");
        src_repo
            .append_gm_audit_entry(90_000_001, "/giveisk 500", 1_700_000_020, true)
            .expect("append 2");

        // Saving twice to the same destination must succeed without UNIQUE constraint violations.
        src_repo.save_to_sqlite(&dst_path).expect("first save_to_sqlite");
        src_repo.save_to_sqlite(&dst_path).expect("repeat save_to_sqlite");

        {
            let dst_repo = WorldRepository::open_sqlite(&dst_path).expect("open dst after repeat save");
            let entries = dst_repo.list_gm_audit_log().expect("list dst entries");
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].cmd, "/heal");
            assert_eq!(entries[1].cmd, "/giveisk 500");
        }

        // Overwriting the populated destination from a repo with an empty audit log must clear stale rows.
        let empty_repo = WorldRepository::new_empty();
        empty_repo
            .save_to_sqlite(&dst_path)
            .expect("empty save_to_sqlite overwrite");
        {
            let dst_repo = WorldRepository::open_sqlite(&dst_path).expect("open dst after empty save");
            let entries = dst_repo.list_gm_audit_log().expect("list cleared dst entries");
            assert!(entries.is_empty(), "stale gm_audit_log rows must be cleared on empty save");
            let next_id = dst_repo
                .append_gm_audit_entry(90_000_002, "/online", 1_700_000_030, true)
                .expect("append after empty overwrite");
            assert_eq!(next_id, 1, "sqlite_sequence should reset cleanly after empty overwrite");
        }

        drop(src_repo);
        let _ = std::fs::remove_file(&src_path);
        let _ = std::fs::remove_file(&dst_path);
    }
}
#[cfg(test)] #[path = "persistence_unit_tests.rs"] mod persistence_unit_tests;
#[cfg(test)] #[path = "persistence_edges_tests.rs"] mod persistence_edges_tests;


