//! `eve-db` — Durable transactional persistence layer and domain repositories for `EvoMu` (`M1`–`M8`).
//!
//! Encapsulates all account, character, skill queue, clone, inventory, fitting, market, wallet,
//! contract, industry, planetary interaction, agent/mission, NPE, social, corporation, fleet,
//! CrimeWatch, Upwell structure, sovereignty, Faction Warfare, and dynamic system state behind
//! atomic repository operations with entity versioning, fixed-point ISK currency (`IskCents`),
//! per-character idempotency keys, and durable JSON snapshot save/load.

#![forbid(unsafe_code)]

pub mod accounts;
pub mod characters;
pub mod corp_actor;
pub mod clock;
pub mod cow;
pub mod cow_collections;
pub mod durable_domain_types;
pub use durable_domain_types as d6_types;
pub mod fw_seed;
pub mod gateway_tokens;
pub mod indexed_tables;
pub mod inventory;
pub mod ledger;
pub mod lock_rank;
pub mod missions;
pub mod persistence;
pub mod seed;
pub mod service_domains;
pub mod snapshot_ext;
pub mod sqlite_store;
pub mod tx_engine;
pub mod types;

pub use service_domains::*;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod accounts_sso_session_tests;
#[cfg(test)]
mod characters_inventory_ledger_tests;
#[cfg(test)]
mod sqlite_persistence_roundtrip_tests;
#[cfg(test)]
mod world_snapshot_sync_rollback_tests;
#[cfg(test)]
mod world_snapshot_extended_sync_tests;
#[cfg(test)]
mod world_snapshot_extended_sync_roundtrip_tests;
#[cfg(test)]
mod runtime_states_sync_and_helpers_tests;
#[cfg(test)]
mod domain_edges_and_persistence_tests;
#[cfg(test)]
mod sqlite_reload_and_contract_edges_tests;
#[cfg(test)]
mod sqlite_error_and_wal_delta_tests;

pub use accounts::service_roles;
pub use accounts::{base64url_decode_no_pad, base64url_encode_no_pad, SessionRevocation};
pub use clock::{
    DestinyStamp, ServerClock, SimDilatedMs, SimFileTime, SolarSystemSimClock, VirtualServerClock,
    WallFileTime, WallUnixMs,
};
#[cfg(any(test, feature = "testkit"))]
pub use persistence::WorldTablesSnapshot;
pub use cow::{
    cow_full_touch_by_site, cow_full_touch_total, reset_cow_full_touch_for_test, CowCell,
    CowDiffItem, CowDiffIter, CowIdVec, CowIdVecIter, CowInlineDiffItem, CowInlineDiffIter,
    CowLpLogs, CowMap, CowMapInline, CowVecDiff, HasEntityId, IMBL_ORD_CHUNK_SIZE,
};
pub use durable_domain_types::{PersistedNegKind, PersistedNegStatus};
pub use indexed_tables::{
    IndexedAllianceTable, IndexedCharacterTable, IndexedItemTable, IndexedKillmailTable,
};
pub use missions::*;
pub use fw_seed::DEFAULT_FW_WARZONE_SYSTEMS;
pub use gateway_tokens::QuasarVerifiedToken;
pub use inventory::{ConsumeExactOptions, ItemClassPolicy, MintItemSpec, TransferItemSpec};
pub use ledger::{JournalEntryInput, JournalMeta};
pub use persistence::{
    generate_non_zero_u64_id, persist_failures_total, tx_panics_total, SessionOfflineListener,
    WeakWorldRepository, WorldRepository,
};
pub use tx_engine::{
    ChangeSet, ColdDomainDiff, DispatchTxScope, Effects, EntityIdAllocator, FromTxError,
    PostCommitListener, RowChange, TxError, TxFaultPlan, TxNotificationEffect,
    TxNotificationTarget, WorldTx, DEFAULT_MAX_ROW_JSON_BYTES, ENTITY_ID_BLOCK_SIZE,
};
pub use sqlite_store::{
    clear_quarantine_unreadable_override, default_quarantine_unreadable, list_quarantined_rows,
    parse_cli_quarantine_unreadable, set_quarantine_unreadable, QuarantinedRow,
};
pub use corp_actor::{
    corp_role_breakdown, corp_role_breakdown_at, effective_corp_roles_at_db, esi_corp_role_mask,
    is_excluded_corp_member, is_npc_corporation, wire_session_corp_role, CorpActor,
    CorpActorDenied, CorpRoleBreakdown,
};
pub use snapshot_ext::{
    CalendarEventRecord, ChatChannelAclRecord, CorpVoteBallotRecord, CorpVoteCaseRecord,
    LpRewardLogEntry, MailingListRecord, MarketDailySummary, MarketHistoryDayRecord,
    PersistedInsuranceContractRecord, ShipFitInputsRecord, SkillQueueMap, SocialContactRecord,
    StarbaseDetailSettings,
};
pub use durable_domain_types::{
    ActiveEntosisLinkRecord, DetailedKillmail, KillmailAttackerEntry, KillmailItemEntry,
    PersistedFwStatEvent, SessionChangeTimerRecord, SocialContactNotificationRecord,
};
pub use types::*;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SafeLogoffEntry {
    pub char_id: i64,
    pub ship_id: i64,
    pub solar_system_id: u32,
    pub started_unix: u64,
    pub complete_at_unix: u64,
    pub completed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisconnectedShipEntry {
    pub char_id: i64,
    pub ship_id: i64,
    pub ship_type_id: u32,
    pub solar_system_id: u32,
    pub disconnected_at_unix: u64,
    pub remove_at_unix: u64,
    pub emergency_warp_dest: Option<[f64; 3]>,
    pub last_position: [f64; 3],
    #[serde(default)]
    pub last_velocity: [f64; 3],
    pub removed_from_space: bool,
    #[serde(default)]
    pub pre_warp_position: Option<[f64; 3]>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelfDestructPersistedEntry {
    pub ship_id: i64,
    pub char_id: i64,
    pub solar_system_id: u32,
    pub started_unix: u64,
    pub detonate_at_unix: u64,
    /// Time-dilation-scaled remaining seconds (`None` means not computed yet).
    #[serde(default)]
    pub sim_remaining_secs: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AbyssalPersistedSession {
    pub char_id: i64,
    pub ship_id: i64,
    pub pocket_system_id: u32,
    pub origin_system_id: u32,
    pub entered_unix: u64,
    pub collapse_at_unix: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PersistedCombatHp {
    pub shield_hp: f64,
    pub armor_hp: f64,
    pub hull_hp: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PersistedSpaceObjectMeta {
    #[serde(default)]
    pub created_unix: Option<u64>,
    #[serde(default)]
    pub is_npc_wreck: bool,
    #[serde(default)]
    pub anchor_start_unix: Option<u64>,
    #[serde(default)]
    pub anchoring_delay_secs: f64,
    #[serde(default)]
    pub anchor_completed: bool,
    #[serde(default)]
    pub bubble_radius_m: Option<f64>,
    #[serde(default)]
    pub drone_ball_id: Option<i64>,
    #[serde(default)]
    pub planet_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PersistedScannerProbe {
    pub probe_id: i64,
    pub probe_type_id: u32,
    pub owner_char_id: i64,
    pub ship_id: i64,
    pub launcher_module_id: i64,
    pub solar_system_id: u32,
    pub position: [f64; 3],
    pub destination: [f64; 3],
    pub range_step: i32,
    pub scan_range_m: f64,
    pub base_sensor_strength: f64,
    pub max_flight_time_s: f64,
    pub launched_at_unix: u64,
    pub state: i32,
    #[serde(default)]
    pub warp_end_ft: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Sp6PersistedState {
    #[serde(default)]
    pub safe_logoffs: CowMap<i64, SafeLogoffEntry>,
    #[serde(default)]
    pub disconnected_ships: CowMap<i64, DisconnectedShipEntry>,
    #[serde(default)]
    pub self_destructs: CowMap<i64, SelfDestructPersistedEntry>,
    #[serde(default)]
    pub self_destruct_generations: CowMap<i64, u64>,
    #[serde(default)]
    pub abyssal_sessions: CowMap<i64, AbyssalPersistedSession>,
    #[serde(default)]
    pub pvp_timers_until: CowMap<i64, u64>,
    #[serde(default)]
    pub npc_timers_until: CowMap<i64, u64>,
    #[serde(default)]
    pub weapon_timers_until: CowMap<i64, u64>,
    #[serde(default)]
    pub criminal_timers_until: CowMap<i64, u64>,
    #[serde(default)]
    pub last_downtime_day_idx: Option<u64>,
    #[serde(default)]
    pub ship_combat_hp: CowMap<i64, PersistedCombatHp>,
    #[serde(default)]
    pub space_object_meta: CowMap<i64, PersistedSpaceObjectMeta>,
    #[serde(default)]
    pub active_scanner_probes: CowMap<i64, PersistedScannerProbe>,
    #[serde(default)]
    pub item_velocities: CowMap<i64, [f64; 3]>,
    #[serde(default)]
    pub session_change_timers: CowMap<i64, SessionChangeTimerRecord>,
    #[serde(skip)]
    pub nanite_paste_shortfall: CowMap<(i64, i64), i32>,
    #[serde(skip)]
    pub post_unlock_committed_seq: CowMap<SolarSystemId, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_runtime_json: Option<String>,
}

#[cfg(test)]
pub(crate) mod test_env_lock {
    static TEST_ENV_RW: std::sync::RwLock<()> = std::sync::RwLock::new(());
    thread_local! {
        static TEST_ENV_WRITE_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        static TEST_ENV_READ_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(crate) struct TestEnvWriteGuard(Option<std::sync::RwLockWriteGuard<'static, ()>>);
    impl Drop for TestEnvWriteGuard {
        fn drop(&mut self) {
            self.0.take();
            TEST_ENV_WRITE_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }

    pub(crate) struct TestEnvReadGuard(Option<std::sync::RwLockReadGuard<'static, ()>>);
    impl Drop for TestEnvReadGuard {
        fn drop(&mut self) {
            self.0.take();
            TEST_ENV_READ_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
        }
    }

    pub(crate) fn lock_test_env_write() -> TestEnvWriteGuard {
        let depth = TEST_ENV_WRITE_DEPTH.with(|d| d.get());
        let g = (depth == 0).then(|| TEST_ENV_RW.write().unwrap_or_else(|e| e.into_inner()));
        TEST_ENV_WRITE_DEPTH.with(|d| d.set(depth + 1));
        TestEnvWriteGuard(g)
    }

    pub(crate) fn lock_test_env_read() -> TestEnvReadGuard {
        let w_depth = TEST_ENV_WRITE_DEPTH.with(|d| d.get());
        let r_depth = TEST_ENV_READ_DEPTH.with(|d| d.get());
        let g = (w_depth == 0 && r_depth == 0)
            .then(|| TEST_ENV_RW.read().unwrap_or_else(|e| e.into_inner()));
        TEST_ENV_READ_DEPTH.with(|d| d.set(r_depth + 1));
        TestEnvReadGuard(g)
    }
}

#[cfg(test)]
pub(crate) use test_env_lock::{lock_test_env_read, lock_test_env_write};

#[cfg(test)]
thread_local! {
    static FORCE_MISSING_DEFAULT_SDE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn default_sde_suppressed_for_test() -> bool {
    FORCE_MISSING_DEFAULT_SDE.with(|f| f.get())
}

#[cfg(test)]
pub(crate) fn without_default_sde<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FORCE_MISSING_DEFAULT_SDE.with(|flag| flag.set(self.0));
        }
    }

    let prev = FORCE_MISSING_DEFAULT_SDE.with(|flag| {
        let old = flag.get();
        flag.set(true);
        old
    });
    let _restore = Restore(prev);
    f()
}

#[cfg(test)] mod db_lib_extra_tests;
#[cfg(test)] mod db_deep_extra_unit_tests;
#[cfg(test)]
mod gateway_tokens_cov_unit_tests;
#[cfg(test)]
mod gateway_and_inventory_edge_tests;
#[cfg(test)]
mod pkce_and_sso_edge_tests;

