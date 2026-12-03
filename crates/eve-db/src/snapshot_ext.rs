//! `WorldStateSnapshot` container and dynamic world/ESI event and campaign records (`ESI-3`).

pub use crate::cow::*;
pub use crate::durable_domain_types::*;
use crate::indexed_tables::{
    IndexedAllianceTable, IndexedCharacterTable, IndexedItemTable, IndexedKillmailTable,
};
use crate::types::*;
use eve_sde::{SolarSystemId, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

/// 24-hour warm-up / cooldown window (seconds) for war start, surrender, ally entry, and retraction.
pub const WAR_TIMER_SECS: u64 = 86_400;

/// Derived in-memory `war_id -> sorted kill_ids` index (`AUTHZ-69`).
///
/// Maintained at killmail creation (`record_killmail`), war lifecycle edits (`refresh_war_kills_for_war`),
/// and snapshot load (`rebuild_war_kills_index`). Equality is always `true` because this is strictly a
/// cache derived from `wars`, `war_state`, `alliances`, and `killmails`.
#[derive(Debug, Clone, Default)]
pub struct WarKillIndex(CowCell<HashMap<i64, BTreeSet<i64>>>);

impl PartialEq for WarKillIndex {
    #[inline]
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for WarKillIndex {}

impl WarKillIndex {
    #[inline]
    pub fn get(&self, war_id: &i64) -> Option<&BTreeSet<i64>> {
        self.0.get(war_id)
    }

    #[inline]
    pub fn insert(&mut self, war_id: i64, kill_id: i64) {
        self.0.entry(war_id).or_default().insert(kill_id);
    }

    #[inline]
    pub fn replace_war(&mut self, war_id: i64, kills: BTreeSet<i64>) {
        if kills.is_empty() {
            self.0.remove(&war_id);
        } else {
            self.0.insert(war_id, kills);
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

/// Returns the combat-start Unix timestamp for `w`: `started_unix` when `w.mutual` is `true`,
/// otherwise `started_unix + WAR_TIMER_SECS`.
#[inline]
pub fn war_started_unix(w: &WarRecord) -> u64 {
    if w.mutual {
        w.started_unix
    } else {
        w.started_unix.saturating_add(WAR_TIMER_SECS)
    }
}

/// Returns `true` when `[effective_unix, expires_unix)` covers `at_unix`.
#[inline]
pub fn is_ally_window_active_at(
    effective_unix: u64,
    expires_unix: Option<u64>,
    at_unix: u64,
) -> bool {
    at_unix >= effective_unix && expires_unix.is_none_or(|exp| at_unix < exp)
}

/// Returns `true` when accepted ally negotiation `n` is active at `at_unix`
/// (`at_unix >= effective_unix` and not past `n.expires_unix`).
#[inline]
pub fn is_ally_neg_active_at(n: &PersistedWarNegotiation, at_unix: u64) -> bool {
    n.kind == PersistedNegKind::Ally
        && n.status == PersistedNegStatus::Accepted
        && is_ally_window_active_at(n.effective_unix.unwrap_or(0), n.expires_unix, at_unix)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemJumpEvent {
    pub solar_system_id: SolarSystemId,
    pub character_id: i64,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemKillEvent {
    pub solar_system_id: SolarSystemId,
    pub ship_kills: u32,
    pub npc_kills: u32,
    pub pod_kills: u32,
    pub timestamp_unix: u64,
}

/// Read-only wrapper around per-character skill queues enforcing the non-empty map-entry invariant
/// across crates (`ECO-100`). Mutations outside `eve-db` must go through
/// [`WorldStateSnapshot::set_skill_queue`], [`WorldStateSnapshot::clear_skill_queue`], or
/// [`WorldStateSnapshot::mutate_skill_queue`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SkillQueueMap(pub(crate) CowMap<i64, Vec<SkillQueueEntry>>);

impl SkillQueueMap {
    /// Creates an empty `SkillQueueMap`.
    pub fn new() -> Self {
        Self(CowMap::new())
    }
}

impl std::ops::Deref for SkillQueueMap {
    type Target = CowMap<i64, Vec<SkillQueueEntry>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IncursionRecord {
    pub constellation_id: u32,
    pub staging_solar_system_id: SolarSystemId,
    pub infested_solar_systems: Vec<SolarSystemId>,
    pub faction_id: i64,
    pub has_boss: bool,
    pub influence: f64,
    pub state: String,
    pub incursion_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SovCampaignScoreRecord {
    pub structure_id: i64,
    pub attackers_score: f64,
    pub defender_score: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FwWindowedStat {
    pub yesterday: i64,
    pub last_week: i64,
    pub total: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShipFitInputsRecord {
    pub active_stance_type_id: Option<TypeId>,
    pub last_stance_switch_ms: Option<u64>,
    pub overloaded_modules: std::collections::BTreeSet<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FwCharacterStatsRecord {
    pub character_id: i64,
    pub faction_id: Option<i64>,
    pub enlisted_on_unix: Option<u64>,
    pub current_rank: i64,
    pub highest_rank: i64,
    pub kills: FwWindowedStat,
    pub victory_points: FwWindowedStat,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FwSystemOccupationRecord {
    pub solar_system_id: SolarSystemId,
    pub owner_faction_id: i64,
    pub occupier_faction_id: i64,
    pub victory_points: i64,
    pub victory_points_threshold: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WarAllyRecord {
    pub corporation_id: Option<i64>,
    pub alliance_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WarLifecycleMeta {
    pub declared_unix: Option<u64>,
    pub started_unix: Option<u64>,
    pub retracted_unix: Option<u64>,
    pub finished_unix: Option<u64>,
    pub open_for_allies: Option<bool>,
    pub allies: Vec<WarAllyRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillmailAttackerDetail {
    pub character_id: i64,
    pub corporation_id: i64,
    pub alliance_id: Option<i64>,
    pub ship_type_id: TypeId,
    pub weapon_type_id: TypeId,
    pub damage_done: i64,
    pub final_blow: bool,
    pub security_status: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KillmailDetailRecord {
    pub kill_id: i64,
    pub killmail_time_unix: u64,
    pub damage_taken: i64,
    pub victim_position: Option<[f64; 3]>,
    pub attackers: Vec<KillmailAttackerDetail>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AllianceLifecycleMeta {
    pub creator_id: i64,
    pub creator_corporation_id: i64,
    pub date_founded_unix: u64,
    pub faction_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureEsiTimerMeta {
    pub profile_id: i64,
    pub fuel_expires_unix: Option<u64>,
    pub state_timer_start_unix: Option<u64>,
    pub state_timer_end_unix: Option<u64>,
    pub unanchors_at_unix: Option<u64>,
    pub next_reinforce_hour: Option<i64>,
    pub next_reinforce_apply_unix: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpAllianceHistoryEntry {
    pub record_id: i64,
    pub alliance_id: Option<i64>,
    pub start_date_unix: u64,
    pub is_deleted: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpContainerLogEntry {
    pub logged_at_unix: u64,
    pub container_id: i64,
    pub container_type_id: i32,
    pub character_id: i64,
    pub location_id: i64,
    pub location_flag: String,
    pub action: String,
    pub password_type: Option<String>,
    pub type_id: Option<i32>,
    pub quantity: Option<i32>,
    pub old_config_bitmask: Option<i32>,
    pub new_config_bitmask: Option<i32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpMedalEntry {
    pub medal_id: i64,
    pub title: String,
    pub description: String,
    pub creator_id: i64,
    pub created_at_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpIssuedMedalEntry {
    pub medal_id: i64,
    pub character_id: i64,
    pub reason: String,
    pub status: String,
    pub issuer_id: i64,
    pub issued_at_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpTitleEntry {
    pub title_id: i64,
    pub name: String,
    pub roles: Vec<String>,
    pub grantable_roles: Vec<String>,
    pub roles_at_hq: Vec<String>,
    pub grantable_roles_at_hq: Vec<String>,
    pub roles_at_base: Vec<String>,
    pub grantable_roles_at_base: Vec<String>,
    pub roles_at_other: Vec<String>,
    pub grantable_roles_at_other: Vec<String>,
}

/// Maps a corporation `titleID` to its `titleMask` bit (`#787`).
///
/// V24.01 `bco_titles.pyj` and `corp_ui_member_titles.pyj` use power-of-two `titleID` bitmasks
/// (`1, 2, 4, 8, 16, 32, ..., 32768`, i.e. `1i64 << i` for `i in 0..16`). Non-power-of-two
/// legacy 1-based ordinal IDs (`3, 5, ... <= 64`) fall back to `1u64 << (title_id - 1)`.
pub fn title_id_to_bit(title_id: i64) -> u64 {
    if title_id <= 0 {
        0
    } else if (title_id as u64).is_power_of_two() {
        title_id as u64
    } else if (1..=64).contains(&title_id) {
        1u64 << ((title_id - 1) as u32)
    } else {
        0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpMemberRoleAssignment {
    pub character_id: i64,
    pub roles: u64,
    pub grantable_roles: u64,
    pub roles_at_hq: u64,
    pub grantable_roles_at_hq: u64,
    pub roles_at_base: u64,
    pub grantable_roles_at_base: u64,
    pub roles_at_other: u64,
    pub grantable_roles_at_other: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpRoleHistoryEntry {
    pub character_id: i64,
    pub changed_at_unix: u64,
    pub issuer_id: i64,
    pub role_type: String,
    pub old_roles: Vec<String>,
    pub new_roles: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpShareholderEntry {
    pub shareholder_id: i64,
    pub shareholder_type: String,
    pub share_count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StarbaseDetailSettings {
    pub allow_corporation_members: bool,
    pub allow_alliance_members: bool,
    pub use_alliance_standings: bool,
    pub attack_if_other_security_status_dropping: bool,
    pub attack_if_at_war: bool,
    pub fuel_bay_view: String,
    pub fuel_bay_take: String,
    pub anchor: String,
    pub unanchor: String,
    pub online: String,
    pub offline: String,
    pub attack_standing_threshold: Option<f64>,
    pub attack_security_status_threshold: Option<f64>,
    #[serde(default)]
    pub active_controller_id: Option<i64>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub notify_fuel: bool,
    #[serde(default)]
    pub notify_calendar: bool,
    #[serde(default)]
    pub notify_shield: Option<f64>,
    #[serde(default)]
    pub notify_armor: Option<f64>,
    #[serde(default)]
    pub notify_structure: Option<f64>,
    #[serde(default)]
    pub linked_resources: Vec<i64>,
    #[serde(default)]
    pub last_moon_process_unix: u64,
}

impl Default for StarbaseDetailSettings {
    fn default() -> Self {
        Self {
            allow_corporation_members: true,
            allow_alliance_members: true,
            use_alliance_standings: false,
            attack_if_other_security_status_dropping: false,
            attack_if_at_war: true,
            fuel_bay_view: "corp".into(),
            fuel_bay_take: "corp".into(),
            anchor: "corp".into(),
            unanchor: "corp".into(),
            online: "corp".into(),
            offline: "corp".into(),
            attack_standing_threshold: None,
            attack_security_status_threshold: None,
            active_controller_id: None,
            password: None,
            notify_fuel: false,
            notify_calendar: false,
            notify_shield: None,
            notify_armor: None,
            notify_structure: None,
            linked_resources: Vec::new(),
            last_moon_process_unix: 0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpVoteCaseRecord {
    pub case_id: i64,
    pub corporation_id: i64,
    pub vote_type: i64,
    pub text: String,
    pub description: String,
    pub parameter: i64,
    pub start_ts: u64,
    pub end_ts: u64,
    pub executed: bool,
    #[serde(default)]
    pub options: Vec<(i64, String, i64)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpVoteBallotRecord {
    pub case_id: i64,
    pub voter_id: i64,
    pub option_id: i64,
    pub weight: i64,
    pub voted_at_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpProjectContributorEntry {
    pub character_id: i64,
    pub contributed_quantity: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterResearchAgentRecord {
    pub agent_id: i64,
    pub skill_type_id: TypeId,
    pub started_at_unix: u64,
    pub points_per_day: f64,
    pub remainder_points: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterMedalGraphicRecord {
    pub part: i64,
    pub layer: i64,
    pub graphic: String,
    pub color: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterMedalRecord {
    pub medal_id: i64,
    pub title: String,
    pub description: String,
    pub corporation_id: i64,
    pub issuer_id: i64,
    pub date_unix: u64,
    pub reason: String,
    pub status: String,
    pub graphics: Vec<CharacterMedalGraphicRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterScopedRolesRecord {
    pub roles: Vec<String>,
    pub roles_at_hq: Vec<String>,
    pub roles_at_base: Vec<String>,
    pub roles_at_other: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoyaltyStoreOfferItemRecord {
    pub type_id: TypeId,
    pub quantity: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoyaltyStoreOfferRecord {
    pub offer_id: i64,
    pub type_id: TypeId,
    pub quantity: i64,
    pub lp_cost: i64,
    pub isk_cost: i64,
    #[serde(default)]
    pub ak_cost: Option<i64>,
    #[serde(default)]
    pub required_items: Vec<LoyaltyStoreOfferItemRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WalletTransactionRecord {
    pub transaction_id: i64,
    pub date_unix: u64,
    pub location_id: i64,
    pub type_id: TypeId,
    pub unit_price: f64,
    pub quantity: i64,
    pub client_id: i64,
    pub is_buy: bool,
    pub is_personal: bool,
    pub journal_ref_id: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CorpWalletJournalRecord {
    pub id: i64,
    pub date_unix: u64,
    pub ref_type: String,
    pub description: String,
    pub amount: f64,
    pub balance: f64,
    #[serde(default)]
    pub first_party_id: Option<i64>,
    #[serde(default)]
    pub second_party_id: Option<i64>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarketOrderMeta {
    pub issued_unix: u64,
    pub duration_days: i64,
    pub range: String,
    #[serde(default)]
    pub issued_by: Option<i64>,
    #[serde(default)]
    pub wallet_division: Option<i64>,
    #[serde(default)]
    pub is_corporation: bool,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MarketHistoryDayRecord {
    pub date: String,
    pub average: f64,
    pub highest: f64,
    pub lowest: f64,
    pub order_count: i64,
    pub volume: i64,
    #[serde(default)]
    pub open_price: Option<f64>,
    #[serde(default)]
    pub close_price: Option<f64>,
}

pub type MarketDailySummary = MarketHistoryDayRecord;

impl MarketHistoryDayRecord {
    pub fn open_isk(&self) -> f64 { self.open_price.unwrap_or(self.average) }
    pub fn high_isk(&self) -> f64 { self.highest }
    pub fn low_isk(&self) -> f64 { self.lowest }
    pub fn close_isk(&self) -> f64 { self.close_price.unwrap_or(self.average) }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryPinContentRecord {
    pub type_id: TypeId,
    pub amount: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryPinRecord {
    pub pin_id: i64,
    pub type_id: TypeId,
    pub latitude: f64,
    pub longitude: f64,
    #[serde(default)]
    pub schematic_id: Option<i64>,
    #[serde(default)]
    pub install_time_unix: Option<u64>,
    #[serde(default)]
    pub expiry_time_unix: Option<u64>,
    #[serde(default)]
    pub last_cycle_start_unix: Option<u64>,
    #[serde(default)]
    pub contents: Vec<PlanetaryPinContentRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryLinkRecord {
    pub source_pin_id: i64,
    pub destination_pin_id: i64,
    pub link_level: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryRouteRecord {
    pub route_id: i64,
    pub source_pin_id: i64,
    pub destination_pin_id: i64,
    pub content_type_id: TypeId,
    pub quantity: i64,
    #[serde(default)]
    pub waypoints: Vec<i64>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanetaryColonyLayoutRecord {
    pub pins: Vec<PlanetaryPinRecord>,
    pub links: Vec<PlanetaryLinkRecord>,
    pub routes: Vec<PlanetaryRouteRecord>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomsOfficeRecord {
    pub office_id: i64,
    pub system_id: SolarSystemId,
    pub reinforce_exit_start: i64,
    pub reinforce_exit_end: i64,
    pub allow_alliance_access: bool,
    pub allow_access_with_standings: bool,
    #[serde(default)]
    pub standing_level: Option<String>,
    #[serde(default)]
    pub corporation_tax_rate: Option<f64>,
    #[serde(default)]
    pub alliance_tax_rate: Option<f64>,
    #[serde(default)]
    pub excellent_standing_tax_rate: Option<f64>,
    #[serde(default)]
    pub good_standing_tax_rate: Option<f64>,
    #[serde(default)]
    pub neutral_standing_tax_rate: Option<f64>,
    #[serde(default)]
    pub bad_standing_tax_rate: Option<f64>,
    #[serde(default)]
    pub terrible_standing_tax_rate: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SocialContactRecord {
    pub contact_id: i64,
    pub contact_type: String,
    pub standing: f64,
    pub is_watched: bool,
    pub is_blocked: bool,
    #[serde(default)]
    pub label_ids: Vec<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailingListRecord {
    pub list_id: i64,
    pub name: String,
    pub owner_id: i64,
    pub default_access: i64,
    pub default_role: i64,
    pub cost: i64,
    pub members: HashMap<i64, i64>,
    #[serde(default)]
    pub entity_access: HashMap<i64, i64>,
    #[serde(default)]
    pub welcome_mail: Option<(String, String)>,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub mail_ids: HashSet<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CalendarEventRecord {
    pub event_id: i64,
    pub owner_id: i64,
    pub creator_id: i64,
    pub event_date_time: i64,
    pub duration: i64,
    pub importance: i64,
    pub title: String,
    pub description: String,
    pub scope: String,
    pub responses: HashMap<i64, i64>,
    #[serde(default)]
    pub is_deleted: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChatChannelAclRecord {
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub allow_list: HashSet<i64>,
    #[serde(default, with = "crate::durable_domain_types::sorted_set_serde")]
    pub deny_list: HashSet<i64>,
    #[serde(default)]
    pub muted_until: HashMap<i64, (u64, String)>,
}
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldStateSnapshot {
    pub next_entity_id: i64,
    #[serde(default)]
    pub wal_seq: u64,
    #[serde(default)]
    pub markets_seeded: bool,
    #[serde(default)]
    pub service_state_blobs: CowCell<HashMap<String, String>>,
    #[serde(skip, default)]
    pub sessions: CowCell<HashMap<u64, OnlineSessionRecord>>,
    pub accounts: CowCell<HashMap<String, AccountRecord>>,
    pub characters: IndexedCharacterTable,
    pub skills: CowMap<i64, HashMap<TypeId, TrainedSkillRecord>>,
    pub skill_queues: SkillQueueMap,
    pub jump_clones: CowCell<HashMap<i64, Vec<JumpCloneRecord>>>,
    pub active_implants: CowCell<HashMap<i64, Vec<TypeId>>>,
    pub items: IndexedItemTable,
    #[serde(skip, default)] pub transient_items: CowMap<i64, InventoryItemRecord>,
    #[serde(skip, default)] pub transient_item_attributes: HashMap<i64, HashMap<AttributeId, f64>>,
    pub saved_fittings: CowCell<HashMap<i64, SavedFittingRecord>>,
    pub market_orders: CowMap<i64, MarketOrderRecord>,
    pub wallet_journal: CowIdVec<WalletJournalEntry>,
    pub contracts: CowCell<HashMap<i64, ContractRecord>>,
    pub industry_jobs: CowCell<HashMap<i64, IndustryJobRecord>>,
    #[serde(with = "cow_cell_tuple_map_serde")]
    pub planetary_colonies: CowCell<HashMap<(i64, i64), PlanetaryColonyRecord>>,
    #[serde(default)]
    pub missions: crate::missions::MissionInstanceStore,
    pub mission_tally: CowCell<HashMap<i64, u32>>,
    #[serde(default)]
    pub standing_transactions: CowCell<HashMap<i64, Vec<StandingTransactionRecord>>>,
    pub npe_progress: CowCell<HashMap<i64, NpeProgressRecord>>,
    pub bookmarks: CowCell<HashMap<i64, BookmarkRecord>>,
    pub mails: CowIdVec<MailRecord>,
    pub fleets: CowCell<HashMap<i64, FleetRecord>>,
    pub corporations: CowCell<HashMap<i64, CorporationRecord>>,
    #[serde(default)]
    pub quasar_state_blobs: CowCell<HashMap<String, String>>,
    #[serde(default)]
    pub alliances: IndexedAllianceTable,
    #[serde(default)]
    pub wars: CowCell<HashMap<i64, WarRecord>>,
    pub corp_projects: CowCell<HashMap<i64, CorpProjectRecord>>,
    pub killmails: IndexedKillmailTable,
    pub kill_rights: CowCell<HashMap<i64, KillRightRecord>>,
    pub structures: CowMap<i64, UpwellStructureRecord>,
    pub system_states: CowCell<HashMap<SolarSystemId, SystemDynamicState>>,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub committed_idempotency_keys: CowCell<HashSet<(i64, String)>>,
    #[serde(default)]
    pub licensed_skins: CowCell<HashMap<i64, Vec<u32>>>,
    #[serde(default)]
    pub applied_ship_skins: CowCell<HashMap<i64, u32>>,
    #[serde(default)]
    pub chat_channels: CowCell<HashMap<String, ChatChannelRecord>>,
    #[serde(default)]
    pub cosmic_signatures: CowCell<HashMap<SolarSystemId, Vec<CosmicSignatureRecord>>>,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub scanned_signatures: CowCell<HashSet<(i64, SolarSystemId, i64)>>,
    #[serde(default, with = "cow_cell_tuple3_map_serde")]
    pub character_scan_progress: CowCell<HashMap<(i64, SolarSystemId, String), f64>>,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub read_mails: CowCell<HashSet<(i64, i64)>>,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub deleted_mails: CowCell<HashSet<(i64, i64)>>,
    #[serde(default)]
    pub mail_labels: CowCell<HashMap<i64, Vec<MailLabelRecord>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub mail_assigned_labels: CowCell<HashMap<(i64, i64), Vec<i64>>>,
    #[serde(default)]
    pub bookmark_folders: CowCell<HashMap<i64, BookmarkFolderRecord>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub wh_polarizations: CowCell<HashMap<(i64, i64), u64>>,
    #[serde(default)]
    pub mining_ledger: CowCell<Vec<MiningLedgerRecord>>,
    pub module_online_states: CowCell<HashMap<i64, bool>>,
    /// Fitted modules currently cycling, set by `dogmaIM.Activate` and cleared by `dogmaIM.Deactivate`.
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub module_active_states: CowCell<HashSet<i64>>,
    /// Charge type loaded into an active burst module when it was activated (`dogmaIM.Activate`).
    #[serde(default)]
    pub module_active_charges: CowCell<HashMap<i64, u32>>,
    #[serde(default)]
    pub ship_fit_inputs: CowCell<HashMap<i64, ShipFitInputsRecord>>,
    #[serde(default)]
    pub weapon_banks: CowCell<HashMap<i64, HashMap<i64, Vec<i64>>>>,
    #[serde(default)]
    pub asteroids: CowCell<HashMap<i64, AsteroidRecord>>,
    #[serde(default)]
    pub moon_extractions: CowCell<HashMap<i64, MoonExtractionRecord>>,
    #[serde(default)]
    pub auto_moon_miners: CowCell<HashMap<i64, AutoMoonMinerRecord>>,
    #[serde(default)]
    pub observer_mining_ledger: CowCell<HashMap<i64, Vec<ObserverMiningRecord>>>,
    #[serde(default)]
    pub owner_notes: crate::cow::CowMap<i64, OwnerNoteRecord>,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub paused_skill_queues: CowCell<HashSet<i64>>,
    #[serde(default)]
    pub cosmic_anomalies: CowCell<HashMap<SolarSystemId, Vec<CosmicAnomalyRecord>>>,
    #[serde(default)]
    pub sov_prospecting_levels: CowCell<HashMap<SolarSystemId, u32>>,
    #[serde(default)]
    pub last_mission_decline_times: CowCell<HashMap<i64, u64>>,
    #[serde(default)]
    pub character_last_jump_unix: CowCell<HashMap<i64, u64>>,
    #[serde(default)]
    pub character_cspa_charges: CowCell<HashMap<i64, IskCents>>,
    #[serde(default)]
    pub mail_timestamps: CowMap<i64, u64>,
    #[serde(default)]
    pub character_login_stats: CowCell<HashMap<i64, CharacterLoginStats>>,
    #[serde(default)]
    pub item_custom_names: CowMap<i64, String>,
    #[serde(default)]
    pub item_positions: CowCell<HashMap<i64, [f64; 3]>>,
    #[serde(default)]
    pub structure_vulnerability_windows: CowCell<HashMap<i64, (u64, u64)>>,
    #[serde(default)]
    pub skill_history: CowCell<HashMap<i64, Vec<SkillHistoryEntry>>>,
    #[serde(default)]
    pub character_doll_info: CowCell<HashMap<i64, (String, String)>>,
    #[serde(default)]
    pub system_jump_events: CowCell<Vec<SystemJumpEvent>>,
    #[serde(default)]
    pub system_kill_events: CowCell<Vec<SystemKillEvent>>,
    #[serde(default)]
    pub incursions: CowCell<HashMap<u32, IncursionRecord>>,
    #[serde(default)]
    pub sov_campaign_scores: CowCell<HashMap<i64, SovCampaignScoreRecord>>,
    #[serde(default)]
    pub fw_character_stats: CowCell<HashMap<i64, FwCharacterStatsRecord>>,
    #[serde(default)]
    pub fw_corp_enlisted_on: CowCell<HashMap<i64, u64>>,
    #[serde(default)]
    pub fw_system_occupations: CowCell<HashMap<SolarSystemId, FwSystemOccupationRecord>>,
    #[serde(default)]
    pub fw_wars: CowCell<Vec<(i64, i64)>>,
    #[serde(default)]
    pub war_lifecycle_meta: CowCell<HashMap<i64, WarLifecycleMeta>>,
    #[serde(default)]
    pub killmail_details: CowCell<HashMap<i64, KillmailDetailRecord>>,
    #[serde(default)]
    pub station_office_rental_costs: CowCell<HashMap<i64, f64>>,
    #[serde(default)]
    pub alliance_lifecycle_meta: CowCell<HashMap<i64, AllianceLifecycleMeta>>,
    #[serde(default)]
    pub corp_hangar_divisions: CowCell<HashMap<i64, HashMap<u8, String>>>,
    #[serde(default)]
    pub structure_esi_timer_meta: CowCell<HashMap<i64, StructureEsiTimerMeta>>,
    #[serde(default)]
    pub corp_alliance_history: CowCell<HashMap<i64, Vec<CorpAllianceHistoryEntry>>>,
    #[serde(default)]
    pub corp_container_logs: CowCell<HashMap<i64, Vec<CorpContainerLogEntry>>>,
    #[serde(default)]
    pub corp_medals: CowCell<HashMap<i64, Vec<CorpMedalEntry>>>,
    #[serde(default)]
    pub corp_issued_medals: CowCell<HashMap<i64, Vec<CorpIssuedMedalEntry>>>,
    #[serde(default)]
    pub corp_member_limits: CowCell<HashMap<i64, i64>>,
    #[serde(default)]
    pub corp_titles: CowCell<HashMap<i64, Vec<CorpTitleEntry>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub corp_member_titles: CowCell<HashMap<(i64, i64), Vec<i64>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub corp_role_assignments: CowCell<HashMap<(i64, i64), CorpMemberRoleAssignment>>,
    #[serde(default)]
    pub corp_role_history: CowCell<HashMap<i64, Vec<CorpRoleHistoryEntry>>>,
    #[serde(default)]
    pub corp_shareholders: CowCell<HashMap<i64, Vec<CorpShareholderEntry>>>,
    #[serde(default)]
    pub starbase_settings: CowCell<HashMap<i64, StarbaseDetailSettings>>,
    #[serde(default)]
    pub corp_project_contributors: CowCell<HashMap<i64, Vec<CorpProjectContributorEntry>>>,
    #[serde(default)]
    pub char_research_agents: CowCell<HashMap<i64, Vec<CharacterResearchAgentRecord>>>,
    #[serde(default)]
    pub char_medals: CowCell<HashMap<i64, Vec<CharacterMedalRecord>>>,
    #[serde(default)]
    pub char_scoped_roles: CowCell<HashMap<i64, CharacterScopedRolesRecord>>,
    #[serde(default)]
    pub loyalty_store_offers: CowCell<HashMap<i64, Vec<LoyaltyStoreOfferRecord>>>,
    #[serde(default)]
    pub wallet_journal_timestamps: CowMap<i64, u64>,
    #[serde(default)]
    pub char_wallet_transactions: CowCell<HashMap<i64, Vec<WalletTransactionRecord>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub corp_wallet_journals: CowCell<HashMap<(i64, i64), Vec<CorpWalletJournalRecord>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub corp_wallet_transactions: CowCell<HashMap<(i64, i64), Vec<WalletTransactionRecord>>>,
    #[serde(default)]
    pub market_order_meta: CowCell<HashMap<i64, MarketOrderMeta>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub market_history: CowCell<HashMap<(u32, TypeId), Vec<MarketHistoryDayRecord>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub planetary_colony_layouts: CowCell<HashMap<(i64, i64), PlanetaryColonyLayoutRecord>>,
    #[serde(default)]
    pub corp_customs_offices: CowCell<HashMap<i64, Vec<CustomsOfficeRecord>>>,
    /// Journal parties/context metadata keyed by journal entry ID (`crate::ledger`).
    #[serde(default)]
    pub wallet_journal_meta: crate::cow::CowMap<i64, crate::ledger::JournalMeta>,
    /// Market fills recorded at fill time (`crate::ledger`).
    #[serde(default, with = "market_transactions_cow_serde")]
    pub market_transactions: crate::cow::CowMap<i64, crate::ledger::MarketTransactionRecord>,
    /// Account-wide PLEX Vault balances keyed by `user_id`.
    #[serde(default)]
    pub account_plex_vault: crate::cow::CowMap<u64, i64>,
    #[serde(default)]
    pub corp_vote_cases: CowCell<HashMap<i64, CorpVoteCaseRecord>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub corp_vote_ballots: CowCell<HashMap<(i64, i64), CorpVoteBallotRecord>>,
    #[serde(default)]
    pub orbital_provision_types: CowCell<HashMap<i64, i64>>,
    #[serde(default, with = "crate::durable_domain_types::cow_tuple_map_serde")]
    pub corp_lp_balances: crate::cow::CowMap<(i64, i64), i64>,
    #[serde(default)]
    pub char_lp_logs: CowLpLogs,
    #[serde(default)]
    pub next_alliance_id: i64,
    #[serde(default)]
    pub next_corporation_id: i64,
    #[serde(default)]
    pub next_notification_id: i64,
    #[serde(default)]
    pub next_report_id: i64,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_set_serde")]
    pub trashed_mails: CowCell<HashSet<(i64, i64)>>,
    #[serde(default)]
    pub mailing_lists: CowCell<HashMap<i64, MailingListRecord>>,
    #[serde(default)]
    pub calendar_events: CowCell<HashMap<i64, CalendarEventRecord>>,
    #[serde(default)]
    pub char_contacts: CowCell<HashMap<i64, Vec<SocialContactRecord>>>,
    #[serde(default)]
    pub char_contact_notifications: CowCell<HashMap<i64, Vec<crate::durable_domain_types::SocialContactNotificationRecord>>>,
    #[serde(default)]
    pub char_contact_labels: CowCell<HashMap<i64, Vec<(i64, String)>>>,
    #[serde(default)]
    pub corp_contacts: CowCell<HashMap<i64, Vec<SocialContactRecord>>>,
    #[serde(default)]
    pub corp_contact_labels: CowCell<HashMap<i64, Vec<(i64, String, u32)>>>,
    #[serde(default)]
    pub alliance_contacts: CowCell<HashMap<i64, Vec<SocialContactRecord>>>,
    #[serde(default)]
    pub alliance_contact_labels: CowCell<HashMap<i64, Vec<(i64, String)>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub char_notes: CowCell<HashMap<(i64, i64), String>>,
    #[serde(default)]
    pub bookmark_subfolders: CowCell<HashMap<i64, i64>>,
    #[serde(default)]
    pub bookmark_subfolder_parents: CowCell<HashMap<i64, i64>>,
    #[serde(default)]
    pub bookmark_expiries: CowCell<HashMap<i64, u64>>,
    #[serde(default)]
    pub bookmark_folder_acls: CowCell<HashMap<i64, Vec<i64>>>,
    #[serde(default)]
    pub access_groups: CowCell<HashMap<i64, Vec<i64>>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub bookmark_folder_known_by: CowCell<HashMap<(i64, i64), bool>>,
    #[serde(default)]
    pub chat_channel_acl: CowCell<HashMap<String, ChatChannelAclRecord>>,
    #[serde(default)]
    pub corp_governance: CowCell<HashMap<i64, CorpGovState>>,
    #[serde(default)]
    pub employment_history: CowCell<HashMap<i64, Vec<(i64, u64, Option<u64>)>>>,
    #[serde(default)]
    pub alliance_war_state: CowCell<PersistedAllianceWarState>,
    #[serde(default)]
    pub war_state: CowCell<PersistedWarState>,
    #[serde(default)]
    pub fw_runtime: CowCell<PersistedFwState>,
    #[serde(default)]
    pub sov_runtime: CowCell<PersistedSovState>,
    #[serde(default)]
    pub insurgency_runtime: CowCell<PersistedInsurgencyState>,
    #[serde(default)]
    pub crimewatch_states: CowCell<HashMap<i64, PersistedCrimeWatchState>>,
    #[serde(default, with = "cow_cell_tuple_map_serde")]
    pub crimewatch_aggressions: CowCell<HashMap<(i64, i64), PersistedAggressionRecord>>,
    #[serde(default)]
    pub combat_crimewatch_state: CowCell<PersistedCombatCrimewatchState>,
    #[serde(default)]
    pub zarzakh_gate_locks: CowCell<HashMap<i64, (i64, u64)>>,
    #[serde(default, with = "crate::durable_domain_types::cow_cell_sorted_map_of_sets_serde")]
    pub structure_docking_acl_denied: CowCell<HashMap<i64, HashSet<i64>>>,
    #[serde(default)]
    pub sp6_lifecycle: CowCell<Sp6PersistedState>,
    #[serde(default)]
    pub pve_special_sites: CowCell<crate::service_domains::PveSpecialSitesState>,
    #[serde(default)]
    pub crab_beacons: CowCell<crate::service_domains::CrabBeaconStore>,
    #[serde(default)]
    pub abyssal_state: CowCell<crate::service_domains::AbyssalRuntimeStore>,
    #[serde(default)]
    pub dungeon_runtime: CowCell<crate::service_domains::DungeonRuntimeStore>,
    #[serde(default)]
    pub dungeon_editor: CowCell<crate::service_domains::DungeonEditorStore>,
    #[serde(default)]
    pub fob_observatory_state: CowCell<crate::service_domains::FobObservatoryStore>,
    #[serde(default)]
    pub mining_and_ess_state: CowCell<crate::service_domains::MiningAndEssRuntimeStore>,
    #[serde(default)]
    pub pvp_filament_state: CowCell<crate::service_domains::PvpFilamentStore>,
    #[serde(default)]
    pub tourney_state: CowCell<crate::service_domains::TourneyStore>,
    #[serde(default)]
    pub deployable_state: CowCell<crate::service_domains::MobileDeployableRuntimeState>,
    #[serde(default)]
    pub superweapon_runtime: CowCell<crate::service_domains::PersistedSuperweaponRuntime>,
    #[serde(default)]
    pub insurgency_complex_ops: CowCell<crate::service_domains::InsurgencyComplexOpsState>,
    #[serde(default)]
    pub node_graph_state: CowCell<crate::service_domains::NodeGraphAndProgressionStore>,
    #[serde(default)]
    pub seasons_and_campaigns: CowCell<crate::service_domains::SeasonsAndCampaignsStore>,
    #[serde(default)]
    pub quasar_commerce: CowCell<crate::service_domains::QuasarCommerceStore>,
    #[serde(default)]
    pub fleet_and_social_ops: CowCell<crate::service_domains::FleetAndSocialOpsStore>,
    #[serde(default)]
    pub cluster_and_runtime: CowCell<crate::service_domains::ClusterAndRuntimeStore>,
    #[serde(default, with = "crate::durable_domain_types::cow_map_entity_kv_serde")]
    pub entity_kv: crate::cow::CowMap<
        crate::service_domains::EntityKvKey,
        crate::service_domains::EntityKvRow,
    >,
    #[serde(default)]
    pub insurance_contracts: CowCell<HashMap<i64, PersistedInsuranceContractRecord>>,
    #[serde(skip, default)]
    pub war_kills_index: WarKillIndex,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct PersistedInsuranceContractRecord {
    pub ship_id: i64,
    pub ship_type_id: TypeId,
    pub owner_id: i64,
    pub level_name: String,
    pub level_fraction: f64,
    pub cost_isk: f64,
    pub payout_isk: f64,
    pub start_unix: u64,
    pub end_unix: u64,
}

pub use crate::{
    AbyssalPersistedSession, DisconnectedShipEntry, PersistedCombatHp, PersistedSpaceObjectMeta,
    SafeLogoffEntry, SelfDestructPersistedEntry, Sp6PersistedState,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LpRewardLogEntry {
    pub log_id: i64,
    pub corp_id: i64,
    pub amount: i64,
    pub reason: String,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CharacterLoginStats {
    pub last_login_unix: u64,
    pub last_logout_unix: u64,
    pub logins_count: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillHistoryEntry {
    pub log_date_ft: i64,
    pub event_type_id: i64,
    pub skill_type_id: TypeId,
    pub skill_level: u8,
    pub absolute_points: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MiningLedgerRecord {
    pub character_id: i64,
    pub solar_system_id: u32,
    pub type_id: u32,
    pub quantity: i64,
    pub date: String,
    pub timestamp_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MoonExtractionRecord {
    pub structure_id: i64,
    pub moon_id: i64,
    pub extraction_start_unix: u64,
    pub chunk_arrival_unix: u64,
    pub natural_decay_unix: u64,
    pub status: String, // "Started", "Ready", "Fractured", "Cancelled"
    pub auto_fracture: bool,
    #[serde(default)]
    pub event_id: i64,
    #[serde(default)]
    pub moon_ores: Vec<(TypeId, f64)>,
    #[serde(default)]
    pub spawned_asteroid_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoMoonMinerRecord {
    pub structure_id: i64,
    pub fuel_units_remaining: u32,
    pub magmatic_gas_remaining: u32,
    pub efficiency: f64,
    pub cycle_duration_seconds: u64,
    pub last_cycle_unix: u64,
    pub ore_type_id: TypeId,
    pub hourly_yield: u64,
    pub status: String, // "Active", "OutOfFuel", "Idle"
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObserverMiningRecord {
    pub observer_id: i64,
    pub character_id: i64,
    pub recorded_corporation_id: i64,
    pub type_id: TypeId,
    pub quantity: i64,
    pub last_updated_date: String,
    pub timestamp_unix: u64,
}

mod market_transactions_cow_serde {
    use crate::cow::CowMap;
    use crate::ledger::MarketTransactionRecord;
    use serde::de::{MapAccess, SeqAccess, Visitor};
    use serde::ser::SerializeSeq;
    use serde::{Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S: Serializer>(
        map: &CowMap<i64, MarketTransactionRecord>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(map.len()))?;
        for rec in map.values() {
            seq.serialize_element(rec)?;
        }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<CowMap<i64, MarketTransactionRecord>, D::Error> {
        struct MarketTxVisitor;

        impl<'de> Visitor<'de> for MarketTxVisitor {
            type Value = CowMap<i64, MarketTransactionRecord>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a sequence or map of MarketTransactionRecord")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut map = CowMap::new();
                while let Some(rec) = seq.next_element::<MarketTransactionRecord>()? {
                    map.insert(rec.transaction_id, rec);
                }
                Ok(map)
            }

            fn visit_map<M: MapAccess<'de>>(self, mut access: M) -> Result<Self::Value, M::Error> {
                let mut map = CowMap::new();
                while let Some((k, rec)) = access.next_entry::<i64, MarketTransactionRecord>()? {
                    map.insert(k, rec);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_any(MarketTxVisitor)
    }
}

mod cow_cell_tuple3_map_serde {
    use crate::cow::CowCell;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::HashMap;
    use std::hash::Hash;

    pub fn serialize<S, K1, K2, K3, V>(
        cell: &CowCell<HashMap<(K1, K2, K3), V>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        K1: Serialize + Clone + Ord,
        K2: Serialize + Clone + Ord,
        K3: Serialize + Clone + Ord,
        V: Serialize,
    {
        let mut entries: Vec<(&(K1, K2, K3), &V)> = cell.as_inner().iter().collect();
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));
        entries.serialize(serializer)
    }

    pub fn deserialize<'de, D, K1, K2, K3, V>(
        deserializer: D,
    ) -> Result<CowCell<HashMap<(K1, K2, K3), V>>, D::Error>
    where
        D: Deserializer<'de>,
        K1: Deserialize<'de> + Eq + Hash,
        K2: Deserialize<'de> + Eq + Hash,
        K3: Deserialize<'de> + Eq + Hash,
        V: Deserialize<'de>,
    {
        let entries: Vec<((K1, K2, K3), V)> = Vec::deserialize(deserializer)?;
        Ok(CowCell::new(entries.into_iter().collect()))
    }
}

/// Resolves the positive alliance ID for an alliance ID (`snap.alliances`) or a member
/// corporation (`snap.alliances.alliance_of_corp`) using the single authoritative alliance
/// membership table (`O(log A)`, zero corporation table scans).
#[inline]
pub fn resolve_entity_alliance_id(snap: &WorldStateSnapshot, entity_id: i64) -> Option<i64> {
    if entity_id <= 0 {
        return None;
    }
    if snap.alliances.contains_key(&entity_id) {
        return Some(entity_id);
    }
    snap.alliances.alliance_of_corp(entity_id)
}

#[inline]
fn effective_alliance_id(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    alliance_hint: Option<i64>,
) -> Option<i64> {
    alliance_hint
        .filter(|&a| a > 0 && snap.alliances.contains_key(&a))
        .or_else(|| resolve_entity_alliance_id(snap, entity_id))
}

/// Returns `true` if `entity_id` matches war owner/ally `owner_id` directly, or belongs to
/// alliance `owner_id` (when `owner_id` is an alliance entity rather than a corporation).
pub fn entity_matches_war_owner(
    snap: &WorldStateSnapshot,
    entity_id: i64,
    entity_alliance_hint: Option<i64>,
    owner_id: i64,
) -> bool {
    if owner_id <= 0 {
        return false;
    }
    if entity_id > 0 && entity_id == owner_id {
        return true;
    }
    let resolved_alliance = effective_alliance_id(snap, entity_id, entity_alliance_hint);
    !snap.corporations.contains_key(&owner_id) && resolved_alliance == Some(owner_id)
}

/// Matches a killmail party `(entity_corp, recorded_alliance)` against war owner/ally `owner_id`.
/// When `allow_alliance_fallback` is `false` (stamped kill-time affiliations), `recorded_alliance == None`
/// means solo / no alliance at kill time and never falls back to current `snap.alliances` (`F-01`).
pub fn killmail_entity_matches_war_owner_strict(
    snap: &WorldStateSnapshot,
    entity_corp: i64,
    recorded_alliance: Option<i64>,
    allow_alliance_fallback: bool,
    owner_id: i64,
) -> bool {
    if owner_id <= 0 {
        return false;
    }
    if entity_corp > 0 && entity_corp == owner_id {
        return true;
    }
    let resolved_alliance = recorded_alliance.filter(|&a| a > 0).or_else(|| {
        if allow_alliance_fallback {
            resolve_entity_alliance_id(snap, entity_corp)
        } else {
            None
        }
    });
    !snap.corporations.contains_key(&owner_id) && resolved_alliance == Some(owner_id)
}

/// Returns `true` if a killmail party (`entity_corp`, historical `recorded_alliance`) matches
/// war owner/ally `owner_id`, falling back to `resolve_entity_alliance_id` when `recorded_alliance`
/// is `None` (legacy/unstamped records).
pub fn killmail_entity_matches_war_owner(
    snap: &WorldStateSnapshot,
    entity_corp: i64,
    recorded_alliance: Option<i64>,
    owner_id: i64,
) -> bool {
    killmail_entity_matches_war_owner_strict(
        snap,
        entity_corp,
        recorded_alliance,
        true,
        owner_id,
    )
}

fn is_war_defender_or_ally_for_killmail(
    snap: &WorldStateSnapshot,
    war_id: i64,
    defender_id: i64,
    entity_corp: i64,
    entity_alliance: Option<i64>,
    kill_time_unix: u64,
    allow_alliance_fallback: bool,
) -> bool {
    killmail_entity_matches_war_owner_strict(
        snap,
        entity_corp,
        entity_alliance,
        allow_alliance_fallback,
        defender_id,
    ) || snap.war_state.negotiations.iter().any(|n| {
        n.war_id == war_id
            && is_ally_neg_active_at(n, kill_time_unix)
            && killmail_entity_matches_war_owner_strict(
                snap,
                entity_corp,
                entity_alliance,
                allow_alliance_fallback,
                n.from_corp,
            )
    })
}

/// Evaluates whether `w` covers a killmail (`victim` vs `attackers`) at `kill_time_unix` with explicit
/// control over whether `None` recorded alliances may fall back to current `resolve_entity_alliance_id`.
pub fn war_matches_killmail_with_fallback(
    snap: &WorldStateSnapshot,
    war_id: i64,
    w: &WarRecord,
    vic_corp: i64,
    vic_alliance: Option<i64>,
    attackers: &[(i64, Option<i64>)],
    kill_time_unix: u64,
    allow_alliance_fallback: bool,
) -> bool {
    if kill_time_unix == 0 || kill_time_unix < war_started_unix(w) {
        return false;
    }
    if snap
        .war_state
        .wars
        .get(&war_id)
        .and_then(|m| m.finish_at_unix)
        .is_some_and(|fin| kill_time_unix > fin)
    {
        return false;
    }
    let vic_is_agg = killmail_entity_matches_war_owner_strict(
        snap,
        vic_corp,
        vic_alliance,
        allow_alliance_fallback,
        w.aggressor_corp_id,
    );
    let vic_is_def = is_war_defender_or_ally_for_killmail(
        snap,
        war_id,
        w.defender_corp_id,
        vic_corp,
        vic_alliance,
        kill_time_unix,
        allow_alliance_fallback,
    );
    attackers.iter().any(|&(att_corp, att_alliance)| {
        let att_is_agg = killmail_entity_matches_war_owner_strict(
            snap,
            att_corp,
            att_alliance,
            allow_alliance_fallback,
            w.aggressor_corp_id,
        );
        let att_is_def = is_war_defender_or_ally_for_killmail(
            snap,
            war_id,
            w.defender_corp_id,
            att_corp,
            att_alliance,
            kill_time_unix,
            allow_alliance_fallback,
        );
        (att_is_agg && !att_is_def && vic_is_def && !vic_is_agg)
            || (att_is_def && !att_is_agg && vic_is_agg && !vic_is_def)
    })
}

/// Returns `true` when `w` covers a killmail (`victim` vs `attackers`) at `kill_time_unix`,
/// enforcing known kill time (`> 0`), 24h warmup (`war_started_unix(w)`), finish time,
/// alliance wars, and active accepted ally windows.
pub fn war_matches_killmail(
    snap: &WorldStateSnapshot,
    war_id: i64,
    w: &WarRecord,
    vic_corp: i64,
    vic_alliance: Option<i64>,
    attackers: &[(i64, Option<i64>)],
    kill_time_unix: u64,
) -> bool {
    war_matches_killmail_with_fallback(
        snap,
        war_id,
        w,
        vic_corp,
        vic_alliance,
        attackers,
        kill_time_unix,
        true,
    )
}

impl WorldStateSnapshot {
    /// Updates corporation->alliance membership with `self.alliances` as the single authoritative
    /// owner (`AllianceRecord::member_corp_ids`), deriving `CorporationRecord::alliance_id` and
    /// updating listed corporation members' `CharacterRecord::alliance_id` to match.
    pub fn set_corporation_alliance(&mut self, corp_id: i64, alliance_id: Option<i64>) {
        if corp_id <= 0 {
            return;
        }
        // Reject invalid or nonexistent target alliances without disturbing the corp's current owner.
        let target_aid = match alliance_id {
            Some(aid) if aid <= 0 || !self.alliances.contains_key(&aid) => return,
            other => other,
        };
        let prev_aid = self.alliances.alliance_of_corp(corp_id);
        if let Some(old_aid) = prev_aid {
            if Some(old_aid) != target_aid {
                if let Some(prev_al) = self.alliances.get_mut(&old_aid) {
                    prev_al.member_corp_ids.remove(&corp_id);
                }
            }
        }
        if let Some(new_aid) = target_aid {
            if let Some(new_al) = self.alliances.get_mut(&new_aid) {
                new_al.member_corp_ids.insert(corp_id);
            }
        }
        let mut members = Vec::new();
        if let Some(corp) = self.corporations.get_mut(&corp_id) {
            corp.alliance_id = target_aid;
            members.extend(corp.members.iter().copied());
            if corp.ceo_id > 0 && !corp.members.contains(&corp.ceo_id) {
                members.push(corp.ceo_id);
            }
        }
        for mid in members {
            if let Some(ch) = self.characters.get_mut(&mid) {
                if ch.corporation_id == corp_id {
                    ch.alliance_id = target_aid;
                }
            }
        }
        if prev_aid != target_aid {
            // Leaving, disbanding, or switching alliances also scrubs stale
            // `ch.alliance_id == Some(old_aid)` left on excluded characters who claim `corp_id`
            // without roster membership.
            if let Some(old_aid) = prev_aid {
                let corp_cids: Vec<i64> = self.characters.ids_by_corporation(corp_id).collect();
                for cid in corp_cids {
                    if let Some(ch) = self.characters.get_mut(&cid) {
                        if ch.alliance_id == Some(old_aid)
                            && (target_aid.is_none()
                                || self
                                    .corporations
                                    .get(&corp_id)
                                    .is_some_and(|corp| crate::is_excluded_corp_member(corp, cid)))
                        {
                            ch.alliance_id = None;
                        }
                    }
                }
            }
        }
        if prev_aid != target_aid {
            let changed: Vec<i64> = [prev_aid, target_aid].into_iter().flatten().collect();
            let affected_wars: Vec<i64> = self
                .wars
                .iter()
                .filter(|(&war_id, w)| {
                    changed.contains(&w.aggressor_corp_id)
                        || changed.contains(&w.defender_corp_id)
                        || self.war_state.negotiations.iter().any(|n| {
                            n.war_id == war_id
                                && n.kind == PersistedNegKind::Ally
                                && changed.contains(&n.from_corp)
                        })
                        || self.war_lifecycle_meta.get(&war_id).is_some_and(|m| {
                            m.allies.iter().any(|a| {
                                a.alliance_id.is_some_and(|aid| changed.contains(&aid))
                            })
                        })
                })
                .map(|(&war_id, _)| war_id)
                .collect();
            for war_id in affected_wars {
                self.refresh_war_kills_for_war(war_id);
            }
        }
    }

    #[inline]
    fn resolve_killmail_corps_and_alliances(
        &self,
        km: &KillmailRecord,
    ) -> ((i64, Option<i64>), (i64, Option<i64>)) {
        let vc = if km.victim_corp_id > 0 {
            km.victim_corp_id
        } else {
            self.characters
                .get(&km.victim_character_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0)
        };
        let ac = if km.attacker_corp_id > 0 {
            km.attacker_corp_id
        } else {
            self.characters
                .get(&km.attacker_character_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0)
        };
        let allow_fallback = !km.affiliations_stamped;
        let va = km
            .victim_alliance_id
            .filter(|&id| id > 0)
            .or_else(|| allow_fallback.then(|| resolve_entity_alliance_id(self, vc)).flatten());
        let aa = km
            .attacker_alliance_id
            .filter(|&id| id > 0)
            .or_else(|| allow_fallback.then(|| resolve_entity_alliance_id(self, ac)).flatten());
        ((vc, va), (ac, aa))
    }

    /// Evaluates whether a stored `KillmailRecord` matches `war_id` (`w`) using its recorded
    /// timestamp and sides (falling back to character corp lookup only when `*_corp_id == 0`,
    /// and never falling back to current alliance when `km.affiliations_stamped` is `true`).
    pub fn war_matches_killmail_record(
        &self,
        war_id: i64,
        w: &WarRecord,
        km: &KillmailRecord,
    ) -> bool {
        let ((vc, va), (ac, aa)) = self.resolve_killmail_corps_and_alliances(km);
        war_matches_killmail_with_fallback(
            self,
            war_id,
            w,
            vc,
            va,
            &[(ac, aa)],
            km.killed_unix,
            !km.affiliations_stamped,
        )
    }

    fn collect_matching_war_ids_for_killmail(&self, km: &KillmailRecord) -> Vec<i64> {
        if km.killed_unix == 0 {
            return Vec::new();
        }
        let ((vc, va), (ac, aa)) = self.resolve_killmail_corps_and_alliances(km);
        let allow_fallback = !km.affiliations_stamped;
        let mut out = Vec::new();
        for (&war_id, w) in self.wars.iter() {
            if war_matches_killmail_with_fallback(
                self,
                war_id,
                w,
                vc,
                va,
                &[(ac, aa)],
                km.killed_unix,
                allow_fallback,
            ) {
                out.push(war_id);
            }
        }
        out
    }

    fn candidate_kill_ids_for_aggressor(&self, aggressor_id: i64) -> BTreeSet<i64> {
        let mut candidates = BTreeSet::new();
        candidates.extend(self.killmails.ids_for_entity(aggressor_id));
        if let Some(al) = self.alliances.get(&aggressor_id) {
            for &member_corp in &al.member_corp_ids {
                candidates.extend(self.killmails.ids_for_entity(member_corp));
            }
        }
        candidates.extend(self.killmails.zero_corp_ids());
        candidates.extend(self.killmails.raw_war_unindexed());
        candidates
    }

    /// Recomputes `war_kills_index` for a single `war_id` from `IndexedKillmailTable` in
    /// `O(|aggressor_kills| + |raw_unindexed|)` time after war dates or allies change.
    pub fn refresh_war_kills_for_war(&mut self, war_id: i64) {
        let Some(w) = self.wars.get(&war_id).cloned() else {
            self.war_kills_index.replace_war(war_id, BTreeSet::new());
            return;
        };
        let candidates = self.candidate_kill_ids_for_aggressor(w.aggressor_corp_id);
        let mut matched = BTreeSet::new();
        for kill_id in candidates {
            if let Some(km) = self.killmails.get(&kill_id) {
                if self.war_matches_killmail_record(war_id, &w, km) {
                    matched.insert(kill_id);
                }
            }
        }
        self.war_kills_index.replace_war(war_id, matched);
    }

    /// Rebuilds the entire `war_kills_index` across loaded wars using indexed aggressor lookups
    /// and clears raw-unindexed killmail markers once all existing killmails are indexed.
    pub fn rebuild_war_kills_index(&mut self) {
        self.war_kills_index.clear();
        let war_ids: Vec<i64> = self.wars.keys().copied().collect();
        for war_id in war_ids {
            self.refresh_war_kills_for_war(war_id);
        }
        self.killmails.clear_raw_war_unindexed();
    }

    fn resolve_party_affiliation_for_stamp(
        &self,
        char_id: i64,
        corp_id: i64,
        existing_alliance_id: Option<i64>,
    ) -> (i64, Option<i64>) {
        if let Some(c) = self.characters.get(&char_id) {
            return (c.corporation_id, self.alliances.alliance_of_corp(c.corporation_id));
        }
        let indexed_alliance = (corp_id > 0)
            .then(|| self.alliances.alliance_of_corp(corp_id))
            .flatten();
        if corp_id > 0 && (self.corporations.contains_key(&corp_id) || indexed_alliance.is_some()) {
            return (corp_id, indexed_alliance);
        }
        (corp_id, existing_alliance_id)
    }

    /// Persists a killmail stamped with the kill time and the victim's and final-blow attacker's
    /// corporation/alliance as they are at the moment of the kill. For non-character parties
    /// (e.g., Upwell structures or unpiloted corp ships), corporations known to `self.corporations`
    /// or indexed in `self.alliances` normalize their alliance via `self.alliances.alliance_of_corp`,
    /// while synthetic pre-populated affiliations on unknown corps are preserved.
    pub fn record_killmail(&mut self, mut km: KillmailRecord, killed_unix: u64) {
        km.killed_unix = killed_unix;
        km.affiliations_stamped = true;
        let (vc, va) = self.resolve_party_affiliation_for_stamp(
            km.victim_character_id,
            km.victim_corp_id,
            km.victim_alliance_id,
        );
        km.victim_corp_id = vc;
        km.victim_alliance_id = va;
        let (ac, aa) = self.resolve_party_affiliation_for_stamp(
            km.attacker_character_id,
            km.attacker_corp_id,
            km.attacker_alliance_id,
        );
        km.attacker_corp_id = ac;
        km.attacker_alliance_id = aa;
        let kill_id = km.kill_id;
        let matching_wars = self.collect_matching_war_ids_for_killmail(&km);
        self.killmails.insert_war_indexed(kill_id, km);
        for war_id in matching_wars {
            self.war_kills_index.insert(war_id, kill_id);
        }
    }

    pub fn record_system_jump(
        &mut self,
        solar_system_id: SolarSystemId,
        character_id: i64,
        timestamp_unix: u64,
    ) {
        self.system_jump_events
            .retain(|e| timestamp_unix.saturating_sub(e.timestamp_unix) <= 86_400);
        self.system_jump_events.push(SystemJumpEvent {
            solar_system_id,
            character_id,
            timestamp_unix,
        });
    }

    pub fn record_system_kill(
        &mut self,
        solar_system_id: SolarSystemId,
        ship_kills: u32,
        npc_kills: u32,
        pod_kills: u32,
        timestamp_unix: u64,
    ) {
        self.system_kill_events
            .retain(|e| timestamp_unix.saturating_sub(e.timestamp_unix) <= 86_400);
        self.system_kill_events.push(SystemKillEvent {
            solar_system_id,
            ship_kills,
            npc_kills,
            pod_kills,
            timestamp_unix,
        });
    }

    /// Computes `(is_ceo, effective_roles)` for `char_id` in `corp_id` at `location_id` and `now_unix`
    /// purely from DB snapshot state without any `session_roles` fallback.
    pub fn effective_corp_roles_at_db(
        &self,
        corp_id: i64,
        char_id: i64,
        location_id: Option<i64>,
        now_unix: u64,
    ) -> (bool, u64) {
        crate::corp_actor::effective_corp_roles_at_db(self, corp_id, char_id, location_id, now_unix)
    }

    /// Computes `(roles_at_hq, roles_at_base, roles_at_other)` for `char_id` in `corp_id` at
    /// `now_unix` purely from DB snapshot state, including matured `pending_scoped_role_grants`.
    pub fn effective_scoped_corp_roles_db(
        &self,
        corp_id: i64,
        char_id: i64,
        now_unix: u64,
    ) -> (u64, u64, u64) {
        crate::corp_actor::effective_scoped_corp_roles_db(self, corp_id, char_id, now_unix)
    }

    /// Ensures the 16 canonical V24 power-of-two corporation title slots (`1i64 << i` for `i in 0..16`,
    /// i.e. `1, 2, 4, 8, ..., 32768`) exist in `corp_governance[corp_id].titles` and `corp_titles[corp_id]`.
    pub fn seed_default_corp_titles(&mut self, corp_id: i64) {
        let state = self.corp_governance.entry(corp_id).or_default();
        let entries = self.corp_titles.entry(corp_id).or_default();
        for i in 0..16u32 {
            let tid = 1i64 << i;
            state
                .titles
                .entry(tid)
                .or_insert_with(|| (String::new(), 0));
            if !entries.iter().any(|t| t.title_id == tid) {
                entries.push(CorpTitleEntry {
                    title_id: tid,
                    name: String::new(),
                    ..Default::default()
                });
            }
        }
        entries.sort_by_key(|t| t.title_id);
    }

    /// Returns `true` if `char_id` is within the 24-hour (`86_400s`) role-drop stasis window in `corp_id`.
    pub fn is_in_role_drop_stasis(&self, corp_id: i64, char_id: i64, now_unix: u64) -> bool {
        self.corp_governance
            .get(&corp_id)
            .and_then(|g| g.role_drop_timestamps.get(&char_id).copied())
            .is_some_and(|drop_ts| now_unix < drop_ts.saturating_add(86_400))
    }

    /// Returns `true` if `item_id` is escrowed in an active contract, industry job, direct trade, or HyperNet raffle.
    pub fn is_item_locked_in_contract_or_job(&self, item_id: i64) -> bool {
        self.is_item_locked_excluding_trade(item_id, None)
    }

    pub(crate) fn collect_escrow_ancestor_chain(&self, item_id: i64) -> Vec<i64> {
        let mut chain = Vec::with_capacity(9);
        let mut cur_id = item_id;
        for _ in 0..=8 {
            chain.push(cur_id);
            let Some(item) = self.items.get(&cur_id) else {
                break;
            };
            let next_id = item.location_id;
            if next_id <= 0 || chain.contains(&next_id) || self.structures.contains_key(&next_id) {
                break;
            }
            cur_id = next_id;
        }
        chain
    }

    fn visit_direct_escrow_locks(
        &self,
        exempt_trade_id: Option<i64>,
        mut on_id: impl FnMut(i64) -> bool,
    ) -> bool {
        #[derive(serde::Deserialize)]
        struct TradeRef {
            #[serde(default)]
            trade_id: i64,
            #[serde(default)]
            char_a: i64,
            #[serde(default)]
            char_b: i64,
            #[serde(default)]
            station_id: i64,
            #[serde(default)]
            items_a: Vec<(i64, i32)>,
            #[serde(default)]
            items_b: Vec<(i64, i32)>,
            #[serde(default)]
            completed: bool,
            #[serde(default)]
            cancelled: bool,
        }
        #[derive(serde::Deserialize)]
        struct RaffleRef {
            item_id: i64,
            #[serde(default)]
            winner_id: Option<i64>,
            #[serde(default)]
            expired: bool,
        }
        for c in self.contracts.values() {
            if matches!(c.status.as_str(), "Outstanding" | "InProgress") {
                for &id in &c.item_ids {
                    if on_id(id) {
                        return true;
                    }
                }
            }
        }
        for j in self.industry_jobs.values() {
            if matches!(j.status.as_str(), "Active" | "Paused") && on_id(j.blueprint_item_id) {
                return true;
            }
        }
        for n in self.owner_notes.values() {
            match n.character_id {
                -73 => {
                    if let Ok(t) = serde_json::from_str::<TradeRef>(&n.note) {
                        let both_docked = t.station_id <= 0
                            || (self
                                .characters
                                .get(&t.char_a)
                                .is_none_or(|c| {
                                    c.station_id.or(c.structure_id) == Some(t.station_id)
                                })
                                && self.characters.get(&t.char_b).is_none_or(|c| {
                                    c.station_id.or(c.structure_id) == Some(t.station_id)
                                }));
                        if exempt_trade_id != Some(t.trade_id)
                            && !t.completed
                            && !t.cancelled
                            && both_docked
                        {
                            for &(id, _) in &t.items_a {
                                if on_id(id) {
                                    return true;
                                }
                            }
                            for &(id, _) in &t.items_b {
                                if on_id(id) {
                                    return true;
                                }
                            }
                        }
                    }
                }
                -74 => {
                    if let Ok(r) = serde_json::from_str::<RaffleRef>(&n.note) {
                        if !r.expired && r.winner_id.is_none() && on_id(r.item_id) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// Collects all item IDs directly escrowed in active contracts, industry jobs,
    /// direct trades (optionally excluding `exempt_trade_id`), or HyperNet raffles in one pass.
    pub fn direct_escrow_locked_item_ids(&self, exempt_trade_id: Option<i64>) -> HashSet<i64> {
        let mut locked = HashSet::new();
        self.visit_direct_escrow_locks(exempt_trade_id, |id| {
            locked.insert(id);
            false
        });
        locked
    }

    /// Returns `true` if `item_id` (or an ancestor container up to 8 hops) is escrowed in an active contract, industry job, direct trade (optionally excluding `exempt_trade_id`), or HyperNet raffle.
    pub fn is_item_locked_excluding_trade(&self, item_id: i64, exempt_trade_id: Option<i64>) -> bool {
        let chain = self.collect_escrow_ancestor_chain(item_id);
        self.visit_direct_escrow_locks(exempt_trade_id, |id| chain.contains(&id))
    }

    /// Returns `true` if `item_id` is saved in `StructureExtendedState.previous_ship_by_structure`
    /// (`item_custom_names[-7_700_001]`) for a structure currently controlled in `active_pilot_by_structure`.
    pub fn is_structure_controller_saved_ship(&self, item_id: i64) -> bool {
        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct CtrlShips { active_pilot_by_structure: std::collections::HashMap<i64, i64>, previous_ship_by_structure: std::collections::HashMap<i64, i64> }
        item_id > 0 && self.item_custom_names.get(&-7_700_001)
            .and_then(|raw| serde_json::from_str::<CtrlShips>(raw).ok())
            .is_some_and(|st| st.previous_ship_by_structure.iter().any(|(sid, &sh)| sh == item_id && st.active_pilot_by_structure.contains_key(sid)))
    }

    /// Returns `true` if `item_id` is `char_id`'s `active_ship_id`, matches `session_ship_id`, or is saved in `previous_ship_by_structure`.
    pub fn is_character_boarded_or_saved_ship(&self, char_id: i64, session_ship_id: Option<i64>, item_id: i64) -> bool {
        item_id > 0 && (session_ship_id == Some(item_id)
            || self.characters.get(&char_id).is_some_and(|c| c.active_ship_id == item_id)
            || self.is_structure_controller_saved_ship(item_id))
    }

    /// Verifies that `ship_id` exists, is owned by `char_id`, and is physically co-located with the character
    /// (in `station_or_struct_id` when docked, or in `ch.solar_system_id` when in space).
    pub fn is_ship_colocated_with_character(
        &self,
        char_id: i64,
        ship_id: i64,
        station_or_struct_id: Option<i64>,
    ) -> bool {
        let Some(ship) = self.items.get(&ship_id) else {
            return false;
        };
        if ship.owner_id != char_id {
            return false;
        }
        if let Some(dock_id) = station_or_struct_id {
            ship.location_id == dock_id
        } else if let Some(ch) = self.characters.get(&char_id) {
            ship.location_id == ch.solar_system_id as i64
        } else {
            false
        }
    }

    /// Shared predicate verifying that `item` is owned by `char_id`, is unlocked and un-impounded
    /// across its entire ancestor chain, is not the character's currently boarded or structure-controlled
    /// ship, is not fitted, is not a non-empty container, is not escrowed in an active contract/job/trade,
    /// and is physically located in the caller's current docked Hangar or co-located active ship Cargo.
    pub fn is_item_consumable_by(
        &self,
        item: &InventoryItemRecord,
        char_id: i64,
        station_or_struct_id: Option<i64>,
        active_ship_id: Option<i64>,
    ) -> bool {
        self.is_item_consumable_by_inner(item, char_id, station_or_struct_id, active_ship_id, true)
    }

    pub fn is_item_consumable_by_ignoring_contents(
        &self,
        item: &InventoryItemRecord,
        char_id: i64,
        station_or_struct_id: Option<i64>,
        active_ship_id: Option<i64>,
    ) -> bool {
        self.is_item_consumable_by_inner(item, char_id, station_or_struct_id, active_ship_id, false)
    }

    fn is_item_consumable_by_inner(
        &self,
        item: &InventoryItemRecord,
        char_id: i64,
        station_or_struct_id: Option<i64>,
        active_ship_id: Option<i64>,
        require_empty: bool,
    ) -> bool {
        if item.owner_id != char_id || item.quantity <= 0 {
            return false;
        }
        if self.is_item_or_ancestor_locked_or_impounded(item.item_id) {
            return false;
        }
        if Self::is_fitted_slot_flag(item.flag)
            || (require_empty && self.is_container_non_empty(item.item_id))
        {
            return false;
        }
        if self.is_character_boarded_or_saved_ship(char_id, active_ship_id, item.item_id)
            || self.is_structure_controller_saved_ship(item.item_id)
        {
            return false;
        }
        if let Some(loc_id) = station_or_struct_id {
            if !self.has_structure_acl_access(loc_id, char_id) {
                return false;
            }
        }
        let at_dock_hangar = station_or_struct_id.is_some()
            && Some(item.location_id) == station_or_struct_id
            && item.flag == InventoryFlag::Hangar;
        let in_ship_cargo = active_ship_id
            .filter(|&sid| {
                !self.is_item_locked_in_contract_or_job(sid)
                    && !self.is_item_or_ancestor_locked_or_impounded(sid)
                    && self.is_ship_colocated_with_character(char_id, sid, station_or_struct_id)
            })
            .is_some()
            && Some(item.location_id) == active_ship_id
            && item.flag == InventoryFlag::Cargo;
        at_dock_hangar || in_ship_cargo
    }

    /// Returns originating corporate wallet division (`1..=7`) recorded at contract creation.
    pub fn contract_issuer_division(&self, contract_id: i64) -> u8 {
        self.kv(crate::service_domains::Ns::ContractOrigFlag)
            .get::<u16>(contract_id, "issuer_div")
            .map(|d| d as u8)
            .filter(|&d| (1..=7).contains(&d))
            .unwrap_or(1)
    }

    /// Removes per-contract originating and bid wallet division metadata on terminal resolution.
    pub fn clear_contract_divisions(&mut self, contract_id: i64) {
        self.kv_mut(crate::service_domains::Ns::ContractOrigFlag).clear_entity(contract_id);
        self.kv_mut(crate::service_domains::Ns::ContractBidDiv).clear_entity(contract_id);
    }

    /// Removes and returns an escrowed public contract deposit (checking typed storage and legacy blobs).
    pub fn take_contract_deposit(&mut self, contract_id: i64) -> Option<IskCents> {
        self.fleet_and_social_ops.contract_deposits.remove(&contract_id).or_else(|| {
            self.service_state_blobs
                .remove(&format!("contract_deposit:{contract_id}"))
                .and_then(|s| s.parse::<i64>().ok())
        }).filter(|&raw| raw > 0).map(IskCents)
    }

    /// Records a contract wallet journal entry on the owner's personal or corporate division wallet.
    #[allow(clippy::too_many_arguments)]
    pub fn record_contract_journal(
        &mut self, owner_id: i64, div: u8, entry_type: &str, ref_type_id: i32,
        first_party_id: i64, second_party_id: i64, contract_id: i64,
        signed_amount: IskCents, now_unix: u64, reason: impl Into<String>,
    ) {
        if signed_amount.0 == 0 || owner_id <= 0 { return; }
        let (balance_after, account_key) = if let Some(corp) = self.corporations.get(&owner_id) {
            let d = div.clamp(1, 7);
            (corp.division_balance(d), 999 + i32::from(d))
        } else if let Some(ch) = self.characters.get(&owner_id) {
            (ch.balance, crate::ledger::ACCOUNTING_KEY_CASH)
        } else {
            return;
        };
        let meta = crate::ledger::JournalMeta::new(ref_type_id, first_party_id, second_party_id, now_unix)
            .with_context(crate::ledger::JournalContext::Contract, contract_id)
            .with_account_key(account_key);
        self.append_journal_entry(crate::ledger::JournalEntryInput {
            owner_id, entry_type, amount: signed_amount, balance_after, reason: reason.into(), meta,
        });
    }

    /// Checked version of [`Self::credit_contract_issuer_with_journal`] that fails instead of
    /// silently dropping the credit if a character or corporate division wallet would overflow.
    #[allow(clippy::too_many_arguments)]
    pub fn try_credit_contract_issuer_with_journal(
        &mut self,
        c: &ContractRecord,
        amount: IskCents,
        entry_type: &str,
        ref_type_id: i32,
        first_party_id: i64,
        now_unix: u64,
        reason: impl Into<String>,
    ) -> Result<(), &'static str> {
        if amount.0 <= 0 {
            return Ok(());
        }
        self.try_credit_contract_issuer(c, amount)?;
        let issuer_entity_id = if c.for_corp && c.issuer_corp_id != 0 {
            c.issuer_corp_id
        } else {
            c.issuer_id
        };
        let issuer_div = if c.for_corp {
            self.contract_issuer_division(c.contract_id)
        } else {
            1
        };
        self.record_contract_journal(
            issuer_entity_id,
            issuer_div,
            entry_type,
            ref_type_id,
            first_party_id,
            issuer_entity_id,
            c.contract_id,
            amount,
            now_unix,
            reason,
        );
        Ok(())
    }

    /// Credits the contract issuer (personal wallet or originating corporate division) and logs a journal entry.
    #[allow(clippy::too_many_arguments)]
    pub fn credit_contract_issuer_with_journal(
        &mut self, c: &ContractRecord, amount: IskCents, entry_type: &str,
        ref_type_id: i32, first_party_id: i64, now_unix: u64, reason: impl Into<String>,
    ) {
        let _ = self.try_credit_contract_issuer_with_journal(
            c,
            amount,
            entry_type,
            ref_type_id,
            first_party_id,
            now_unix,
            reason,
        );
    }

    /// Refunds and journals any escrowed deposit back to the contract issuer's originating wallet.
    pub fn refund_contract_deposit(&mut self, c: &ContractRecord, now_unix: u64, label: &str) {
        if let Some(dep) = self.take_contract_deposit(c.contract_id) {
            self.credit_contract_issuer_with_journal(
                c, dep, "ContractDepositRefund", crate::ledger::ref_types::CONTRACT_BROKERS_FEE,
                c.contract_id, now_unix, format!("Deposit refund on {label} contract {}", c.contract_id),
            );
        }
    }

    /// Checked variant of [`Self::credit_contract_issuer`].
    pub fn try_credit_contract_issuer(&mut self, c: &ContractRecord, amount: IskCents) -> Result<(), &'static str> {
        if amount.0 <= 0 {
            return Ok(());
        }
        if c.for_corp {
            let div = self.contract_issuer_division(c.contract_id);
            if let Some(corp) = self.corporations.get_mut(&c.issuer_corp_id) {
                let cur = corp.division_balance(div);
                let next = cur
                    .checked_add(amount)
                    .ok_or("Contract issuer corporate wallet overflow")?;
                corp.set_division_balance(div, next);
                return Ok(());
            }
        }
        if let Some(issuer) = self.characters.get_mut(&c.issuer_id) {
            issuer.balance = issuer
                .balance
                .checked_add(amount)
                .ok_or("Contract issuer wallet overflow")?;
        }
        Ok(())
    }

    /// Credits a contract issuer (originating corporate division when `c.for_corp`,
    /// or character wallet when `!c.for_corp`) (`feat:lifecycle.corp-contract-wallet`, `plan:E-3`).
    pub fn credit_contract_issuer(&mut self, c: &ContractRecord, amount: IskCents) {
        let _ = self.try_credit_contract_issuer(c, amount);
    }

    /// Collects all descendant item IDs contained inside `root_id` (excluding `root_id` itself)
    /// in breadth-first deterministic order with cycle protection.
    pub fn collect_item_descendants(&self, root_id: i64) -> Vec<i64> {
        self.collect_item_descendants_many(&[root_id])
    }

    /// Collects all descendant item IDs nested under any item in `root_ids` (excluding the roots
    /// themselves), in breadth-first deterministic order with cycle protection using the `by_location` index.
    pub fn collect_item_descendants_many(&self, root_ids: &[i64]) -> Vec<i64> {
        if root_ids.is_empty() {
            return Vec::new();
        }
        let mut result = Vec::new();
        let mut visited: HashSet<i64> = root_ids.iter().copied().collect();
        let mut queue: std::collections::VecDeque<i64> = root_ids.iter().copied().collect();
        while let Some(parent_id) = queue.pop_front() {
            for cid in self.items.ids_in_location(parent_id) {
                if cid != parent_id && visited.insert(cid) {
                    result.push(cid);
                    queue.push_back(cid);
                }
            }
        }
        result
    }

    /// Transfers ownership of all nested descendants of `root_ids` to `target_owner_id` without
    /// altering their `location_id` or `flag`, clearing any armed self-destruct timers and
    /// returning every descendant ID whose `owner_id` changed.
    pub fn transfer_descendant_item_ownership(
        &mut self,
        root_ids: &[i64],
        target_owner_id: i64,
    ) -> Vec<i64> {
        let descendants = self.collect_item_descendants_many(root_ids);
        let mut transferred = Vec::new();
        for child_id in descendants {
            self.sp6_lifecycle.self_destructs.remove(&child_id);
            if let Some(child) = self.items.get_mut(&child_id) {
                if child.owner_id != target_owner_id {
                    transferred.push(child_id);
                }
                child.owner_id = target_owner_id;
                child.version += 1;
            }
        }
        transferred
    }

    /// Completes escrow settlement of `item_ids` (plus any orphaned items directly at
    /// `contract_id` when `include_contract_location_orphans` is true): moves top-level roots to
    /// `target_location_id` with `target_flag` (or restores each root's saved `ContractOrigFlag`
    /// defaulting to `CorpDeliveries` for corporations or `Hangar` otherwise when `target_flag`
    /// is `None`), transfers ownership of both top-level roots and all nested descendants to
    /// `target_owner_id`, clears `ContractOrigFlag` entries and `self_destructs`, and returns every
    /// item ID whose `owner_id` changed.
    pub fn settle_contract_escrow_items(
        &mut self,
        contract_id: i64,
        item_ids: &[i64],
        target_owner_id: i64,
        target_location_id: i64,
        target_flag: Option<InventoryFlag>,
        include_contract_location_orphans: bool,
    ) -> Vec<i64> {
        let mut roots: Vec<i64> = item_ids.to_vec();
        if include_contract_location_orphans {
            let mut extra_ids: Vec<i64> = self
                .items
                .values()
                .filter(|item| item.location_id == contract_id && !roots.contains(&item.item_id))
                .map(|item| item.item_id)
                .collect();
            extra_ids.sort_unstable();
            roots.extend(extra_ids);
        }
        let descendants = self.collect_item_descendants_many(&roots);
        let default_flag = if self.corporations.contains_key(&target_owner_id) {
            InventoryFlag::CorpDeliveries
        } else {
            InventoryFlag::Hangar
        };
        let mut transferred_ids = Vec::new();
        for &iid in &roots {
            let iid_sub = iid.to_string();
            let kv_flag = self
                .kv(crate::service_domains::Ns::ContractOrigFlag)
                .get::<u16>(contract_id, &iid_sub);
            self.kv_mut(crate::service_domains::Ns::ContractOrigFlag)
                .remove(contract_id, &iid_sub);
            let blob_flag = self
                .service_state_blobs
                .remove(&format!("contract_orig_flag:{contract_id}:{iid}"))
                .and_then(|s| s.parse::<u16>().ok());
            let resolved_flag = target_flag.unwrap_or_else(|| {
                kv_flag
                    .or(blob_flag)
                    .map(InventoryFlag::from_u16)
                    .filter(|f| *f != InventoryFlag::Locked)
                    .unwrap_or(default_flag)
            });
            self.sp6_lifecycle.self_destructs.remove(&iid);
            if let Some(item) = self.items.get_mut(&iid) {
                if item.owner_id != target_owner_id {
                    transferred_ids.push(iid);
                }
                item.owner_id = target_owner_id;
                item.location_id = target_location_id;
                item.flag = resolved_flag;
                item.version += 1;
            }
        }
        for &child_id in &descendants {
            self.sp6_lifecycle.self_destructs.remove(&child_id);
            if let Some(child) = self.items.get_mut(&child_id) {
                if child.owner_id != target_owner_id {
                    transferred_ids.push(child_id);
                }
                child.owner_id = target_owner_id;
                child.version += 1;
            }
        }
        transferred_ids
    }

    /// Resolves an expired `Outstanding` or `InProgress` contract in-place.
    pub fn resolve_expired_contract(
        &mut self,
        contract_id: i64,
        now_unix: u64,
    ) -> Option<&'static str> {
        let c = self.contracts.get(&contract_id)?.clone();
        if c.expiration_unix == 0 || now_unix < c.expiration_unix {
            return None;
        }
        let issuer_entity_id = if c.for_corp && c.issuer_corp_id != 0 {
            c.issuer_corp_id
        } else {
            c.issuer_id
        };
        match c.status.as_str() {
            "Outstanding" => {
                if c.contract_type == "Auction" {
                    if let Some(winner_id) = c
                        .current_bidder_id
                        .or(c.acceptor_id)
                        .filter(|&id| id > 0 && c.current_bid.0 > 0)
                    {
                        self.credit_contract_issuer_with_journal(
                            &c, c.current_bid, "ContractAuctionSold", crate::ledger::ref_types::CONTRACT_PRICE,
                            winner_id, now_unix, format!("Auction contract {contract_id} expired/sold to {winner_id}"),
                        );
                        self.refund_contract_deposit(&c, now_unix, "sold auction");
                        let winner_flag = if self.corporations.contains_key(&winner_id) {
                            InventoryFlag::CorpDeliveries
                        } else {
                            InventoryFlag::Hangar
                        };
                        let transferred_ids = self.settle_contract_escrow_items(
                            contract_id, &c.item_ids, winner_id, c.start_station_id, Some(winner_flag), true,
                        );
                        self.clear_contract_divisions(contract_id);
                        self.strip_ship_cosmetics(&transferred_ids);
                        if let Some(c_mut) = self.contracts.get_mut(&contract_id) {
                            c_mut.acceptor_id = Some(winner_id);
                            c_mut.status = "Completed".into();
                        }
                        return Some("Completed");
                    }
                }
                self.credit_contract_issuer_with_journal(
                    &c, c.reward, "ContractRewardRefund", crate::ledger::ref_types::CONTRACT_REWARD,
                    contract_id, now_unix, format!("Reward refunded on expired contract {contract_id}"),
                );
                self.refund_contract_deposit(&c, now_unix, "expired");
                let transferred_ids = self.settle_contract_escrow_items(
                    contract_id, &c.item_ids, issuer_entity_id, c.start_station_id, None, true,
                );
                if !transferred_ids.is_empty() {
                    self.strip_ship_cosmetics(&transferred_ids);
                }
                self.clear_contract_divisions(contract_id);
                if let Some(c_mut) = self.contracts.get_mut(&contract_id) {
                    c_mut.status = "Expired".into();
                }
                Some("Expired")
            }
            "InProgress" => {
                self.fail_courier_contract(contract_id, now_unix);
                Some("Failed")
            }
            _ => None,
        }
    }

    /// Appends an entry to the wallet journal with auto-incrementing ID.
    pub fn append_journal(
        &mut self,
        character_id: i64,
        entry_type: impl Into<String>,
        amount: IskCents,
        balance_after: IskCents,
        reason: impl Into<String>,
    ) -> i64 {
        let entry_id = self.alloc_entity_id();
        self.wallet_journal.push(WalletJournalEntry {
            entry_id,
            character_id,
            entry_type: entry_type.into(),
            amount,
            balance_after,
            reason: reason.into(),
        });
        entry_id
    }

    /// Fails an active in-progress courier contract, paying collateral + reward to issuer
    /// and unwrapping the goods in-place for the acceptor without teleporting them (`feat:lifecycle.courier-package-destroyed`).
    pub fn fail_courier_contract(&mut self, contract_id: i64, now_unix: u64) -> bool {
        let Some(c) = self.contracts.get(&contract_id).cloned() else { return false };
        if c.contract_type != "Courier" || c.status != "InProgress" {
            return false;
        }
        let issuer_entity_id = if c.for_corp && c.issuer_corp_id != 0 { c.issuer_corp_id } else { c.issuer_id };
        self.credit_contract_issuer_with_journal(
            &c, c.collateral, "ContractCollateral", crate::ledger::ref_types::CONTRACT_COLLATERAL,
            c.acceptor_id.unwrap_or(contract_id), now_unix,
            format!("Collateral forfeited on failed courier contract {contract_id}"),
        );
        self.credit_contract_issuer_with_journal(
            &c, c.reward, "ContractRewardRefund", crate::ledger::ref_types::CONTRACT_REWARD,
            contract_id, now_unix, format!("Reward refunded on failed courier contract {contract_id}"),
        );
        self.refund_contract_deposit(&c, now_unix, "failed courier");
        let target_owner = c.acceptor_id.unwrap_or(issuer_entity_id);
        let mut transferred_ids = self.transfer_descendant_item_ownership(&c.item_ids, target_owner);
        let mut wraps_to_remove = Vec::new();
        for iid in &c.item_ids {
            let parent_loc = self.items.get(iid).map(|it| it.location_id).unwrap_or(0);
            if let Some(wloc) = self.items.get(&parent_loc).filter(|p| p.type_id == 3468).map(|p| p.location_id) {
                wraps_to_remove.push(parent_loc);
                if let Some(item) = self.items.get_mut(iid) {
                    item.location_id = wloc;
                }
            }
            let in_ship_container = self.items.get(iid).is_some_and(|item| self.items.contains_key(&item.location_id));
            if let Some(item) = self.items.get_mut(iid) {
                if item.owner_id != target_owner {
                    transferred_ids.push(*iid);
                }
                item.owner_id = target_owner;
                item.flag = if in_ship_container {
                    InventoryFlag::Cargo
                } else if self.corporations.contains_key(&target_owner) {
                    InventoryFlag::CorpDeliveries
                } else {
                    InventoryFlag::Hangar
                };
                item.version += 1;
            }
        }
        if !transferred_ids.is_empty() {
            self.strip_ship_cosmetics(&transferred_ids);
        }
        for wid in wraps_to_remove {
            self.items.remove(&wid);
        }
        self.clear_contract_divisions(contract_id);
        if let Some(c_mut) = self.contracts.get_mut(&contract_id) {
            c_mut.status = "Failed".into();
        }
        true
    }

    /// Returns `true` if `candidate` is already referenced in any ID-bearing collection on this
    /// snapshot (`#1087`).
    pub fn is_entity_id_referenced(&self, candidate: i64) -> bool {
        if candidate <= 0 {
            return false;
        }
        if self.characters.contains_key(&candidate)
            || self.items.contains_key(&candidate)
            || self.transient_items.contains_key(&candidate)
            || self.structures.contains_key(&candidate)
            || self.saved_fittings.contains_key(&candidate)
            || self.market_orders.contains_key(&candidate)
            || self.contracts.contains_key(&candidate)
            || self.industry_jobs.contains_key(&candidate)
            || self.bookmarks.contains_key(&candidate)
            || self.bookmark_folders.contains_key(&candidate)
            || self.mailing_lists.contains_key(&candidate)
            || self.calendar_events.contains_key(&candidate)
            || self.fleets.contains_key(&candidate)
            || self.wars.contains_key(&candidate)
            || self.corp_projects.contains_key(&candidate)
            || self.killmails.contains_key(&candidate)
            || self.kill_rights.contains_key(&candidate)
            || self.market_transactions.contains_key(&candidate)
            || self.wallet_journal_meta.contains_key(&candidate)
            || self.asteroids.contains_key(&candidate)
            || self.corporations.contains_key(&candidate)
            || self.alliances.contains_key(&candidate)
            || self.access_groups.contains_key(&candidate)
            || self.mail_timestamps.contains_key(&candidate)
            || self.structure_vulnerability_windows.contains_key(&candidate)
            || self.bookmark_expiries.contains_key(&candidate)
            || self.bookmark_subfolders.contains_key(&candidate)
            || self.item_positions.contains_key(&candidate)
            || self.item_custom_names.contains_key(&candidate)
            || self.applied_ship_skins.contains_key(&candidate)
            || self.owner_notes.contains_key(&candidate)
        {
            return true;
        }
        if let Some(notif_key) = (-7_900_000_000_000_i64).checked_sub(candidate) {
            if self.owner_notes.contains_key(&notif_key) {
                return true;
            }
        }
        if let Some(report_key) = 780_000_000_i64.checked_add(candidate) {
            if self.owner_notes.contains_key(&report_key) {
                return true;
            }
        }
        self.mails.contains_id(candidate)
            || self.wallet_journal.contains_id(candidate)
            || self.char_lp_logs.contains_log_id(candidate)
            || self.missions.contains_instance_id(candidate)
            || self.missions.contains_history_id(candidate)
            || self.missions.contains_spawned_npc_id(candidate)
            || self.missions.contains_asteroid_entity_id(candidate)
            || crate::service_domains::entity_kv::Ns::ALL.iter().any(|&ns| {
                self.entity_kv
                    .range(crate::service_domains::entity_kv::EntityKvKey {
                        ns,
                        entity_id: candidate,
                        sub_key: String::new(),
                    }..)
                    .next()
                    .is_some_and(|(k, _)| k.ns == ns && k.entity_id == candidate)
            })
    }

    fn entity_id_sources(&self) -> impl Iterator<Item = i64> + '_ {
        self.characters
            .keys()
            .copied()
            .chain(self.items.keys().copied())
            .chain(self.transient_items.keys().copied())
            .chain(self.structures.keys().copied())
            .chain(self.saved_fittings.keys().copied())
            .chain(self.market_orders.keys().copied())
            .chain(self.wallet_journal.iter().map(|e| e.entry_id))
            .chain(self.contracts.keys().copied())
            .chain(self.industry_jobs.keys().copied())
            .chain(self.bookmarks.keys().copied())
            .chain(self.bookmark_folders.keys().copied())
            .chain(self.mailing_lists.keys().copied())
            .chain(self.calendar_events.keys().copied())
            .chain(self.mails.iter().map(|m| m.message_id))
            .chain(self.fleets.keys().copied())
            .chain(self.wars.keys().copied())
            .chain(self.corp_projects.keys().copied())
            .chain(self.killmails.keys().copied())
            .chain(self.kill_rights.keys().copied())
            .chain(self.market_transactions.keys().copied())
            .chain(self.wallet_journal_meta.keys().copied())
            .chain(self.asteroids.keys().copied())
            .chain(self.corporations.keys().copied())
            .chain(self.alliances.keys().copied())
            .chain(self.access_groups.keys().copied())
            .chain(self.mail_timestamps.keys().copied())
            .chain(self.structure_vulnerability_windows.keys().copied())
            .chain(self.bookmark_expiries.keys().copied())
            .chain(self.bookmark_subfolders.keys().copied())
            .chain(self.item_positions.keys().copied())
            .chain(self.item_custom_names.keys().copied())
            .chain(self.applied_ship_skins.keys().copied())
            .chain(self.entity_kv.keys().map(|k| k.entity_id))
            .chain(self.char_lp_logs.values().flatten().map(|l| l.log_id))
            .chain(self.missions.keys())
            .chain(self.missions.history_keys())
            .chain(self.missions.spawned_npc_ball_ids())
            .chain(self.missions.asteroid_entity_ids())
            .chain(self.owner_notes.values().filter_map(decode_owner_note_entity_id))
    }

    /// Collects all positive entity IDs referenced across all ID-bearing tables in this snapshot (`#1087`).
    pub fn collect_referenced_entity_ids(&self) -> HashSet<i64> {
        let mut ids: HashSet<i64> = self.entity_id_sources().filter(|&id| id > 0).collect();
        // Also retain raw note_id when positive (even for -78 sentinel records).
        for n in self.owner_notes.values() {
            if n.note_id > 0 {
                ids.insert(n.note_id);
            }
        }
        ids
    }

    /// Allocates a strictly monotonic dynamic entity/ball ID from `self.next_entity_id`
    /// persisted in `world_meta`, skipping any candidate still referenced in any ID-bearing table
    /// (`feat:invariant.ids-monotonic-across-restart`, `#1087`).
    pub fn alloc_entity_id(&mut self) -> i64 {
        if self.char_lp_logs.is_dirty_ids() {
            self.char_lp_logs.reconcile_id_index();
        }
        let mut next = self.next_entity_id.max(200_000_000).saturating_add(1);
        while self.is_entity_id_referenced(next) {
            next = next.saturating_add(1);
        }
        self.next_entity_id = next;
        next
    }

    /// Allocates a strictly monotonic alliance ID persisted in `self.next_alliance_id` and `world_meta`,
    /// guaranteed strictly greater than any existing alliance in `self.alliances` (`feat:invariant.ids-monotonic-across-restart`).
    pub fn allocate_alliance_id(&mut self) -> i64 {
        self.next_entity_id += 1;
        let max_existing = self.alliances.keys().copied().max().unwrap_or(99_000_000);
        let next = self.next_alliance_id.max(99_000_000).max(max_existing) + 1;
        self.next_alliance_id = next;
        next
    }

    /// Allocates a strictly monotonic corporation ID persisted in `self.next_corporation_id` and `world_meta`,
    /// guaranteed strictly greater than any existing corporation in `self.corporations` (`feat:invariant.ids-monotonic-across-restart`).
    pub fn allocate_corporation_id(&mut self) -> i64 {
        self.next_entity_id += 1;
        let max_existing = self.corporations.keys().copied().max().unwrap_or(98_000_000);
        let next = self
            .next_corporation_id
            .max(98_100_000)
            .max(max_existing)
            + 1;
        self.next_corporation_id = next;
        next
    }

    /// Allocates a strictly monotonic notification ID persisted in `self.next_notification_id` and `world_meta`.
    pub fn allocate_notification_id(&mut self) -> i64 {
        self.allocate_notification_id_above(500_000)
    }

    /// Allocates a strictly monotonic notification ID above `floor` persisted in `self.next_notification_id` and `world_meta`.
    pub fn allocate_notification_id_above(&mut self, floor: i64) -> i64 {
        self.next_entity_id += 1;
        let max_existing = self
            .owner_notes
            .values()
            .filter(|n| n.character_id == -79 && n.note_id < -7_900_000_000_000)
            .map(|n| (-n.note_id) - 7_900_000_000_000)
            .max()
            .unwrap_or(500_000);
        let next = self
            .next_notification_id
            .max(500_000)
            .max(floor)
            .max(max_existing)
            + 1;
        self.next_notification_id = next;
        next
    }

    /// Returns `char_id`'s queued skills when present.
    pub fn skill_queue(&self, char_id: i64) -> Option<&Vec<SkillQueueEntry>> {
        self.skill_queues.0.get(&char_id)
    }

    /// Returns `true` when any character holds a non-empty skill queue.
    pub fn has_non_empty_skill_queues(&self) -> bool {
        self.skill_queues.0.values().any(|q| !q.is_empty())
    }

    /// Sets `char_id`'s skill queue, removing both the map entry and any stale
    /// `paused_skill_queues` flag when `queue` is empty (`ECO-100`, `ECO-104`).
    pub fn set_skill_queue(
        &mut self,
        char_id: i64,
        queue: Vec<SkillQueueEntry>,
    ) -> Option<Vec<SkillQueueEntry>> {
        if queue.is_empty() {
            self.paused_skill_queues.remove(&char_id);
            self.skill_queues.0.remove(&char_id)
        } else {
            self.skill_queues.0.insert(char_id, queue)
        }
    }

    /// Removes `char_id`'s skill queue and clears any stale `paused_skill_queues` flag (`ECO-100`, `ECO-104`).
    pub fn clear_skill_queue(&mut self, char_id: i64) -> Option<Vec<SkillQueueEntry>> {
        self.set_skill_queue(char_id, Vec::new())
    }

    /// Mutates `char_id`'s existing skill queue in place, removing the map entry and clearing any
    /// stale `paused_skill_queues` flag if the closure leaves the queue empty (`ECO-100`, `ECO-104`).
    pub fn mutate_skill_queue<R>(
        &mut self,
        char_id: i64,
        f: impl FnOnce(&mut Vec<SkillQueueEntry>) -> R,
    ) -> Option<R> {
        let out = self.skill_queues.0.get_mut(&char_id).map(f);
        if self
            .skill_queues
            .0
            .get(&char_id)
            .is_some_and(Vec::is_empty)
        {
            self.paused_skill_queues.remove(&char_id);
            self.skill_queues.0.remove(&char_id);
        }
        out
    }

    /// Test-only helper to seed a corrupted/legacy empty `Vec` map entry so self-healing can be verified.
    #[cfg(any(test, feature = "testkit"))]
    #[doc(hidden)]
    pub fn seed_raw_empty_skill_queue_for_test(&mut self, char_id: i64) {
        self.skill_queues.0.insert(char_id, Vec::new());
    }

    /// Allocates a strictly monotonic in-game report ID persisted in `self.next_report_id` and `world_meta`,
    /// guaranteed strictly greater than any existing report in `self.owner_notes`.
    pub fn allocate_report_id(&mut self) -> i64 {
        self.next_entity_id += 1;
        let max_existing = self
            .owner_notes
            .values()
            .filter(|n| n.character_id == -78 && n.note_id > 780_000_000)
            .map(|n| n.note_id - 780_000_000)
            .max()
            .unwrap_or(700_000);
        let next = self.next_report_id.max(700_000).max(max_existing) + 1;
        self.next_report_id = next;
        next
    }

    /// Reconciles all ID counters on load so every counter is at least the maximum ID present across
    /// all persisted entity tables (`feat:invariant.ids-monotonic-across-restart`, `#1087`).
    pub fn reconcile_id_counters(&mut self) {
        let max_entity = self
            .entity_id_sources()
            .filter(|&id| id > 0 && id < 900_000_000)
            .max()
            .unwrap_or(200_000_000);
        self.next_entity_id = self.next_entity_id.max(200_000_000).max(max_entity);

        if let Some(max_aid) = self.alliances.keys().copied().max() {
            self.next_alliance_id = self.next_alliance_id.max(99_000_000).max(max_aid);
        }
        if let Some(max_cid) = self.corporations.keys().copied().max() {
            if max_cid > 98_000_000 {
                self.next_corporation_id = self.next_corporation_id.max(max_cid);
            }
        }
        if let Some(max_nid) = self
            .owner_notes
            .values()
            .filter(|n| n.character_id == -79 && n.note_id < -7_900_000_000_000)
            .map(|n| (-n.note_id) - 7_900_000_000_000)
            .max()
        {
            self.next_notification_id = self.next_notification_id.max(500_000).max(max_nid);
        }
        if let Some(max_rid) = self
            .owner_notes
            .values()
            .filter(|n| n.character_id == -78 && n.note_id > 780_000_000)
            .map(|n| n.note_id - 780_000_000)
            .max()
        {
            self.next_report_id = self.next_report_id.max(700_000).max(max_rid);
        }
    }
    /// Removes any applied 1st-party SKINs, 3rd-party SKINs, and ship logos for `ship_ids`
    /// stored in this snapshot (used on ship repackage, destruction, or ownership change).
    pub fn strip_ship_cosmetics(&mut self, ship_ids: &[i64]) {
        if ship_ids.is_empty() {
            return;
        }
        for id in ship_ids {
            self.applied_ship_skins.remove(id);
        }
        let ship_u64s: Vec<String> = ship_ids
            .iter()
            .filter_map(|&id| u64::try_from(id).ok().map(|u| u.to_string()))
            .collect();
        if ship_u64s.is_empty() {
            return;
        }
        if let Some(raw) = self.quasar_state_blobs.get("quasar_cosmetics_skinr").cloned() {
            if let Ok(mut root) = serde_json::from_str::<serde_json::Value>(&raw) {
                let mut changed = false;
                if let Some(map) = root
                    .get_mut("applied_thirdparty_skins")
                    .and_then(|v| v.as_object_mut())
                {
                    for key in &ship_u64s {
                        changed |= map.remove(key).is_some();
                    }
                }
                if changed {
                    if let Ok(json) = serde_json::to_string(&root) {
                        self.quasar_state_blobs
                            .insert("quasar_cosmetics_skinr".into(), json);
                    }
                }
            }
        }
        if let Some(raw) = self.quasar_state_blobs.get("quasar_cosmetics_live").cloned() {
            if let Ok(mut root) = serde_json::from_str::<serde_json::Value>(&raw) {
                let mut changed = false;
                if let Some(map) = root
                    .get_mut("ship_logos")
                    .and_then(|v| v.as_object_mut())
                {
                    for key in &ship_u64s {
                        changed |= map.remove(key).is_some();
                    }
                }
                if changed {
                    if let Ok(json) = serde_json::to_string(&root) {
                        self.quasar_state_blobs
                            .insert("quasar_cosmetics_live".into(), json);
                    }
                }
            }
        }
    }

    /// Validates that `service_state_blobs` strictly holds bounded small opaque metadata.
    pub fn validate_service_state_blobs(&self) -> Result<(), String> {
        crate::service_domains::validate_service_state_blobs(&self.service_state_blobs)
    }

    /// Inserts an opaque metadata key-value entry into `service_state_blobs`, enforcing configured
    /// key-count and payload-size limits.
    pub fn set_service_state_blob(&mut self, key: String, value: String) -> Result<(), String> {
        if let Err(err) = crate::service_domains::validate_service_state_blob_write(
            &self.service_state_blobs,
            &key,
            &value,
        ) {
            crate::service_domains::record_service_state_blob_limit_violation(&err);
            return Err(err);
        }
        self.service_state_blobs.insert(key, value);
        Ok(())
    }

    /// Migrates legacy JSON-encoded `service_state_blobs` and sentinel `owner_notes` entries onto
    /// the typed domain fields on `WorldStateSnapshot`.
    pub fn migrate_legacy_service_state(&mut self) {
        crate::service_domains::migrate_legacy_service_state(self);
    }

    /// Returns a read-only handle to the `entity_kv` namespace `ns` (`#913`).
    #[inline]
    pub fn kv(&self, ns: crate::service_domains::Ns) -> crate::service_domains::EntityKvReader<'_> {
        crate::service_domains::EntityKvReader::new(self, ns)
    }

    /// Returns a mutable handle to the `entity_kv` namespace `ns` (`#913`).
    #[inline]
    pub fn kv_mut(
        &mut self,
        ns: crate::service_domains::Ns,
    ) -> crate::service_domains::EntityKvWriter<'_> {
        crate::service_domains::EntityKvWriter::new(self, ns)
    }

    /// Cascade-deletes all `entity_kv` rows belonging to `(scope, entity_id)` across all namespaces
    /// with `cascade_on_owner_delete == true` (`#913`).
    pub fn cascade_delete_entity_kv(
        &mut self,
        scope: crate::service_domains::EntityKvScope,
        entity_id: i64,
    ) -> usize {
        crate::service_domains::cascade_delete_entity_kv(self, scope, entity_id)
    }

    /// Inserts an item into the non-persisted transient item namespace (`#1087`).
    ///
    /// Items stored here are excluded from JSON snapshots, `ChangeSet::diff`, WAL deltas,
    /// and SQLite persistence unless explicitly materialized via [`Self::materialize_transient_item`].
    #[inline]
    pub fn insert_transient_item(&mut self, item: InventoryItemRecord) -> Option<InventoryItemRecord> {
        self.transient_items.insert(item.item_id, item)
    }

    /// Returns `true` if `item_id` is currently stored in the transient item namespace (`#1087`).
    #[inline]
    pub fn is_transient_item(&self, item_id: i64) -> bool {
        self.transient_items.contains_key(&item_id)
    }

    /// Looks up an item across persistent `items` and non-persisted `transient_items` (`#1087`).
    #[inline]
    pub fn get_any_item(&self, item_id: i64) -> Option<&InventoryItemRecord> {
        self.items
            .get(&item_id)
            .or_else(|| self.transient_items.get(&item_id))
    }

    /// Settles any pending single-row secondary-index re-index on `items` and `characters`
    /// and ensures both indexes are materialized before cloning or publishing a snapshot (`D7`).
    #[inline]
    pub(crate) fn settle_secondary_indexes(&mut self) {
        self.items.settle_and_ensure_index();
        self.characters.settle_and_ensure_index();
        self.alliances.settle_and_ensure_index();
        self.killmails.settle_and_ensure_index();
        debug_assert!(self.items.is_settled_with_index());
        debug_assert!(self.characters.is_settled_with_index());
        debug_assert!(self.alliances.is_settled_with_index());
        debug_assert!(self.killmails.is_settled_with_index());
    }

    #[cfg(any(test, debug_assertions))]
    #[inline]
    pub(crate) fn assert_secondary_indexes_settled(&self) {
        debug_assert!(
            self.items.is_settled_with_index(),
            "published/before WorldStateSnapshot has pending or unindexed items"
        );
        debug_assert!(
            self.characters.is_settled_with_index(),
            "published/before WorldStateSnapshot has pending or unindexed characters"
        );
        debug_assert!(
            self.alliances.is_settled_with_index(),
            "published/before WorldStateSnapshot has pending or unindexed alliances"
        );
        debug_assert!(
            self.killmails.is_settled_with_index(),
            "published/before WorldStateSnapshot has pending or unindexed killmails"
        );
    }

    /// Returns `true` when `corp_id` has an active rented office folder (`type_id == 27`) at `station_id`.
    #[inline]
    pub fn corp_has_office_at(&self, corp_id: i64, station_id: i64) -> bool {
        self.items.corp_has_office_at(corp_id, station_id)
    }

    /// Returns the `office_id` item ID for `(corp_id, station_id)` if rented.
    #[inline]
    pub fn corp_office_id_at(&self, corp_id: i64, station_id: i64) -> Option<i64> {
        self.items.corp_office_id_at(corp_id, station_id)
    }

    /// Returns `(station_id, office_item_id)` pairs for every office rented by `corp_id` (`O(log N + k)`).
    pub fn corp_offices(&self, corp_id: i64) -> Vec<(i64, i64)> {
        self.items
            .corp_office_ids_for_corp(corp_id)
            .filter_map(|office_id| {
                self.items
                    .get(&office_id)
                    .map(|it| (it.location_id, it.item_id))
            })
            .collect()
    }

    /// Resolves the hosting station/structure ID for a corp office folder ID (`type_id == 27`).
    #[inline]
    pub fn corp_office_station_id(&self, office_id: i64) -> Option<i64> {
        self.items
            .get(&office_id)
            .filter(|it| it.type_id == 27 && it.location_id > 0)
            .map(|it| it.location_id)
    }

    /// Inserts or replaces the canonical corp office item (`type_id == 27`) in `self.items`.
    pub fn upsert_corp_office(&mut self, corp_id: i64, station_id: i64, office_id: i64) {
        self.items.insert(
            office_id,
            InventoryItemRecord {
                item_id: office_id,
                type_id: 27,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    }

    /// Returns `(item_walks, character_walks)` accumulated on the per-instance counters of
    /// [`Self::items`] and [`Self::characters`] (`#1543`).
    #[cfg(any(test, feature = "testkit"))]
    #[inline]
    pub fn full_table_walk_counts(&self) -> (u64, u64) {
        (
            self.items.full_table_walk_count(),
            self.characters.full_table_walk_count(),
        )
    }

    /// Resets the per-instance full-table-walk counters on [`Self::items`] and [`Self::characters`]
    /// to `0` (`#1543`).
    #[cfg(any(test, feature = "testkit"))]
    #[inline]
    pub fn reset_full_table_walk_counts(&self) {
        self.items.reset_full_table_walk_count();
        self.characters.reset_full_table_walk_count();
    }

    /// Detaches [`Self::items`] and [`Self::characters`] onto fresh zeroed walk counters so
    /// subsequent walks on this snapshot and its clones are isolated from earlier snapshots (`#1543`).
    #[cfg(any(test, feature = "testkit"))]
    #[inline]
    pub fn detach_full_table_walk_counters(&mut self) {
        self.items.detach_full_table_walk_counter();
        self.characters.detach_full_table_walk_counter();
    }

    /// Mutably looks up an item across persistent `items` and non-persisted `transient_items` (`#1087`).
    #[inline]
    pub fn get_any_item_mut(&mut self, item_id: i64) -> Option<&mut InventoryItemRecord> {
        if self.items.contains_key(&item_id) {
            self.items.get_mut(&item_id)
        } else {
            self.transient_items.get_mut(&item_id)
        }
    }

    /// Clears persisted module active state and active charge tracking for `module_id` (`#1170`).
    #[inline]
    pub fn clear_module_active_state(&mut self, module_id: i64) {
        self.module_active_states.remove(&module_id);
        self.module_active_charges.remove(&module_id);
    }

    /// Clears persisted module active states and active charges for all persistent items
    /// directly fitted on or contained inside `ship_id` (`#1170`).
    pub fn clear_ship_active_module_states(&mut self, ship_id: i64) {
        let mod_ids: Vec<i64> = self
            .items
            .values()
            .filter(|it| it.location_id == ship_id)
            .map(|it| it.item_id)
            .collect();
        for mid in mod_ids {
            self.clear_module_active_state(mid);
        }
    }

    /// Returns `true` if `module_id` currently has persisted active state.
    #[inline]
    pub fn is_module_active_state(&self, module_id: i64) -> bool {
        self.module_active_states.contains(&module_id)
    }

    /// Returns `true` if `ship_id` has any persistent item with active state or active charge (`#1170`).
    #[inline]
    pub fn ship_has_any_active_module_or_charge(&self, ship_id: i64) -> bool {
        (!self.module_active_states.is_empty() || !self.module_active_charges.is_empty())
            && self.items.values().any(|it| it.location_id == ship_id && (self.module_active_states.contains(&it.item_id) || self.module_active_charges.contains_key(&it.item_id)))
    }

    /// Marks `module_id` offline and clears its active state upon thermal burnout (`#1170`).
    pub fn mark_module_burned_out(&mut self, module_id: i64) {
        self.module_online_states.insert(module_id, false);
        self.module_active_states.remove(&module_id);
    }

    /// Inserts a newly loaded module charge stack into `self.items` (`#1170`).
    pub fn insert_loaded_charge_item(&mut self, item: InventoryItemRecord) {
        self.items.insert(item.item_id, item);
    }

    /// Decrements persisted charge quantity on `item_id` by `qty`, removing the row when depleted.
    /// Returns `true` if the stack reached 0 and was removed.
    pub fn decrement_or_remove_charge_item(&mut self, item_id: i64, qty: i32) -> bool {
        let mut depleted = false;
        if let Some(ci) = self.items.get_mut(&item_id) {
            ci.quantity = ci.quantity.saturating_sub(qty);
            if ci.quantity == 0 {
                depleted = true;
            }
        }
        if depleted {
            self.items.remove(&item_id);
        }
        depleted
    }

    /// Deducts `total_needed` charges from a ship cargo ammo stack during auto-reload (`#1170`).
    pub fn deduct_cargo_ammo_for_reload(&mut self, stack_id: i64, total_needed: i32) {
        let mut remove_stack = false;
        if let Some(st) = self.items.get_mut(&stack_id) {
            if st.quantity > total_needed {
                st.quantity -= total_needed;
                st.version += 1;
            } else {
                remove_stack = true;
            }
        }
        if remove_stack {
            self.items.remove(&stack_id);
        }
    }

    /// Applies one volatility damage tick to a loaded crystal stack, consuming one crystal unit
    /// when damage reaches `1.0` and removing the item when the last unit shatters.
    /// Returns `true` if the entire stack shattered and was removed.
    pub fn step_volatile_crystal_charge(
        &mut self,
        item_id: i64,
        dmg_step: f64,
        attr_damage: u16,
        attr_hp: u16,
    ) -> bool {
        let mut destroy_stack = false;
        if let Some(c_item) = self.items.get_mut(&item_id) {
            let cur_dmg = c_item
                .dynamic_attributes
                .get(&attr_damage)
                .copied()
                .unwrap_or(0.0);
            let max_hp = 1.0_f64;
            let next_dmg = cur_dmg + dmg_step;
            if next_dmg >= max_hp - 1e-6 {
                if c_item.quantity > 1 {
                    c_item.quantity -= 1;
                    c_item.dynamic_attributes.insert(attr_damage, 0.0);
                    c_item.dynamic_attributes.insert(attr_hp, 1.0);
                } else {
                    destroy_stack = true;
                }
            } else {
                c_item.dynamic_attributes.insert(attr_damage, next_dmg);
                c_item
                    .dynamic_attributes
                    .insert(attr_hp, (max_hp - next_dmg).max(0.0));
            }
        }
        if destroy_stack {
            self.items.remove(&item_id);
        }
        destroy_stack
    }

    /// Materializes a transient item into a persistent row in `self.items` (`#1087`).
    ///
    /// Intended for the death/loot pipeline when surviving NPC or scene items become persistent drops.
    /// Returns `None` if `item_id` was not present in `self.transient_items` (or if already in `self.items`,
    /// returns `self.items.get_mut(&item_id)`).
    pub fn materialize_transient_item(&mut self, item_id: i64) -> Option<&mut InventoryItemRecord> {
        if let Some(mut item) = self.transient_items.remove(&item_id) {
            item.version = item.version.saturating_add(1);
            self.items.insert(item_id, item);
            return self.items.get_mut(&item_id);
        }
        self.items.get_mut(&item_id)
    }

    fn persistent_location_in_system(&self, mut loc_id: i64, solar_system_id: SolarSystemId) -> bool {
        let sys_loc = i64::from(solar_system_id);
        for _ in 0..16 {
            if loc_id == sys_loc {
                return true;
            }
            if self
                .structures
                .get(&loc_id)
                .is_some_and(|st| st.solar_system_id == solar_system_id)
            {
                return true;
            }
            if let Some(parent_item) = self.items.get(&loc_id) {
                if parent_item.location_id == loc_id {
                    break;
                }
                loc_id = parent_item.location_id;
            } else {
                break;
            }
        }
        false
    }

    /// Reclaims all transient items located in `solar_system_id` (direct, parented by a
    /// persistent item/structure in `solar_system_id`, and their transient descendants)
    /// when a system scene unloads (`#1087`).
    pub fn reclaim_transient_items_in_system(&mut self, solar_system_id: SolarSystemId) -> usize {
        if self.transient_items.is_empty() {
            return 0;
        }
        let sys_loc = i64::from(solar_system_id);
        let mut by_parent: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut non_transient_parents: Vec<(i64, i64)> = Vec::new();
        for (&iid, item) in self.transient_items.iter() {
            if item.location_id == sys_loc {
                non_transient_parents.push((iid, sys_loc));
            } else {
                by_parent.entry(item.location_id).or_default().push(iid);
                if !self.transient_items.contains_key(&item.location_id) {
                    non_transient_parents.push((iid, item.location_id));
                }
            }
        }
        let mut queue: Vec<i64> = non_transient_parents
            .into_iter()
            .filter_map(|(iid, parent_id)| {
                (parent_id == sys_loc
                    || self.persistent_location_in_system(parent_id, solar_system_id))
                .then_some(iid)
            })
            .collect();
        let mut to_remove: HashSet<i64> = HashSet::with_capacity(queue.len());
        while let Some(iid) = queue.pop() {
            if !to_remove.insert(iid) {
                continue;
            }
            if let Some(children) = by_parent.remove(&iid) {
                queue.extend(children);
            }
        }
        for &iid in &to_remove {
            self.transient_items.remove(&iid);
            self.transient_item_attributes.remove(&iid);
            self.item_positions.remove(&iid);
        }
        to_remove.len()
    }

    /// Inserts a persistent item record into `self.items` via the indexed table API.
    #[inline]
    pub fn insert_item_record(&mut self, item: InventoryItemRecord) -> Option<InventoryItemRecord> {
        self.items.insert(item.item_id, item)
    }

    /// Returns `true` if any existing character matches `name` case-insensitively.
    #[inline]
    pub fn has_character_name_ci(&self, name: &str) -> bool {
        self.characters
            .values()
            .any(|ch| ch.name.eq_ignore_ascii_case(name))
    }

    /// Looks up an account record by numeric `user_id`.
    #[inline]
    pub fn find_account_by_user_id(&self, user_id: u64) -> Option<&AccountRecord> {
        self.accounts.values().find(|acc| acc.user_id == user_id)
    }
}

/// Decodes an entity ID stored inside an [`OwnerNoteRecord`], reversing `-79` notification
/// and `-78` combat report sentinel encodings (`#1087`).
#[inline]
pub fn decode_owner_note_entity_id(note: &OwnerNoteRecord) -> Option<i64> {
    if note.character_id == -79 && note.note_id < -7_900_000_000_000 {
        note.note_id
            .checked_neg()
            .and_then(|neg| neg.checked_sub(7_900_000_000_000))
    } else if note.character_id == -78 && note.note_id > 780_000_000 {
        note.note_id.checked_sub(780_000_000)
    } else if note.note_id > 0 {
        Some(note.note_id)
    } else {
        None
    }
}

/// Converts a unix timestamp in seconds to an ISO date string "YYYY-MM-DD".
pub fn unix_secs_to_date_string(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}
#[cfg(test)] #[path = "snapshot_ext_unit_tests.rs"] mod snapshot_ext_unit_tests;
#[cfg(test)] #[path = "snapshot_ext_edges_tests.rs"] mod snapshot_ext_edges_tests;

