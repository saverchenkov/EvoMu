//! Protocol-agnostic Upwell structure lifecycle, extended state, ACL profiles, and
//! service-availability domain rules (`#593`, `#1682`).
//!
//! Pure `WorldStateSnapshot` / `SdeRegistry` / `ServerContext` evaluation shared across
//! `domain::market_acl`, `station_structure`, `structure_profile_services`, `structure_control_ops`,
//! `mining_compression`, `market_trading`, and `industry_facilities_bps` without coupling `domain`
//! to upper service layers or MachoNet wire errors.

#![forbid(unsafe_code)]

use crate::domain::DomainError;
use crate::router::ServerContext;
use eve_db::{StructureDefenseSettings, UpwellStructureRecord, WorldStateSnapshot};
use eve_sde::classification::{
    cat_ids, classify_slot_flag, is_npc_corp_id_range, is_player_corp_id_range,
};
use eve_sde::SdeRegistry;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub(crate) const STRUCT_EXT_STATE_KEY: i64 = -7_700_001;

// ---- Upwell structure SDE dogma attributes & lifecycle state constants ----
pub const ATTR_HP: u16 = 9;
pub const ATTR_LOW_SLOTS: u16 = 12;
pub const ATTR_MED_SLOTS: u16 = 13;
pub const ATTR_HI_SLOTS: u16 = 14;
pub const ATTR_SHIELD_CAPACITY: u16 = 263;
pub const ATTR_ARMOR_HP: u16 = 265;
pub const ATTR_RIG_SLOTS: u16 = 1137;
pub const ATTR_RIG_SIZE: u16 = 1547;
pub const ATTR_DISALLOW_IN_HIGHSEC: u16 = 1970;
pub const ATTR_SHIELD_DAMAGE_LIMIT: u16 = 2034;
pub const ATTR_ARMOR_DAMAGE_LIMIT: u16 = 2035;
pub const ATTR_STRUCTURE_DAMAGE_LIMIT: u16 = 2036;
pub const ATTR_SERVICE_SLOTS: u16 = 2056;
pub const ATTR_SERVICE_FUEL_GROUP: u16 = 2108;
pub const ATTR_SERVICE_FUEL_PER_HOUR: u16 = 2109;
pub const ATTR_SERVICE_FUEL_ONLINE: u16 = 2110;
pub const ATTR_STRUCTURE_FULL_POWER_HP_MULT: u16 = 2743;
pub const ATTR_SERVICE_FULL_POWER_HP_MULT: u16 = 2744;
pub const ATTR_REQUIRES_DEED_TYPE: u16 = 3101;
pub const ATTR_PAUSE_SHIELD_REPAIR_DPS: u16 = 3354;
pub const ATTR_PAUSE_ARMOR_REPAIR_DPS: u16 = 3355;
pub const ATTR_PAUSE_HULL_REPAIR_DPS: u16 = 3356;
pub const ATTR_STRUCTURE_ROLE_BONUS: u16 = 2333;
pub const ATTR_SERVICE_ROLE_BONUS: u16 = 2339;
pub const ATTR_ENG_MAT_BONUS: u16 = 2600;
pub const ATTR_ENG_COST_BONUS: u16 = 2601;
pub const ATTR_ENG_TIME_BONUS: u16 = 2602;
pub const ATTR_REACTION_TIME_MULT: u16 = 2721;
pub const ATTR_REFINING_YIELD_BONUS: u16 = 2722;
pub const ATTR_TETHERING_RANGE: u16 = 2268;

/// DERIVED (Vulnerability.md "Structures in abandoned state (no fuel used for 7 days)").
pub const ABANDON_AFTER_LOW_POWER_SECS: u64 = 7 * 86_400;

pub const STATE_UNANCHORED: &str = "Unanchored";
pub const STATE_ANCHOR_VULNERABLE: &str = "AnchorVulnerable";
pub const STATE_ANCHORING: &str = "Anchoring";
pub const STATE_ONLINE_DEPRECATED: &str = "OnlineDeprecated";
pub const STATE_NO_CORE: &str = "NoCore";
pub const STATE_ONLINING: &str = "Onlining";
pub const STATE_SHIELD_VULNERABLE: &str = "ShieldVulnerable";
pub const STATE_ARMOR_REINFORCED: &str = "ArmorReinforced";
pub const STATE_ARMOR_VULNERABLE: &str = "ArmorVulnerable";
pub const STATE_HULL_REINFORCED: &str = "HullReinforced";
pub const STATE_HULL_VULNERABLE: &str = "HullVulnerable";
pub const STATE_DEPLOY_VULNERABLE: &str = "DeployVulnerable";
pub const STATE_FOB_INVULNERABLE: &str = "FobInvulnerable";
pub const STATE_DESTROYED: &str = "Destroyed";

// ---- Named structure & service module SDE IDs ----
const TYPE_CUSTOMS_OFFICE: u32 = 2_233;
const TYPE_CUSTOMS_OFFICE_GANTRY: u32 = 3_962;
const TYPE_PHAROLUX_CYNO_BEACON: u32 = 35_840;
const TYPE_ANSIBLEX_JUMP_BRIDGE: u32 = 35_841;
const TYPE_STANDUP_MANUFACTURING_PLANT_I: u32 = 35_878;
const TYPE_STANDUP_INVENTION_LAB_I: u32 = 35_886;
const TYPE_STANDUP_HYASYODA_LAB: u32 = 35_891;
const TYPE_STANDUP_MARKET_HUB_I: u32 = 35_892;
const TYPE_STANDUP_CLONING_CENTER_I: u32 = 35_894;
const TYPE_STANDUP_REPROCESSING_FACILITY_I: u32 = 35_899;
const TYPE_STANDUP_COAXIAL_PROJECTOR: u32 = 35_913;
const TYPE_STANDUP_MOON_DRILL_I: u32 = 45_009;
const TYPE_STANDUP_COMPOSITE_REACTOR_I: u32 = 45_537;
const TYPE_STANDUP_BIOCHEMICAL_REACTOR_I: u32 = 45_538;
const TYPE_STANDUP_HYBRID_REACTOR_I: u32 = 45_539;
const TYPE_METENOX_MOON_DRILL: u32 = 81_826;
const GROUP_METENOX_MOON_DRILL: u32 = 4_744;
const UPWELL_DOCKABLE_GROUP_IDS: [u32; 3] = [1_404, 1_406, 1_657];

// ---- ACL role constants ----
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

// ---- V24 `structures/settings.pyj` & `ownergroups/ownergroupConst.pyj` IDs ----
pub const NO_GROUP_ID: i64 = 0;
pub const CATEGORY_HULL_DEFENSE: i64 = 1003;
pub const SETTING_REPROCESSING_TAX: i64 = 3;
pub const SETTING_MARKET_TAX: i64 = 4;
pub const SETTING_DEFENSE_CAN_CONTROL_STRUCTURE: i64 = 17;
pub const SETTING_HOUSING_CAN_DOCK: i64 = 19;
pub const SETTING_CORP_RENT_OFFICE: i64 = 20;
pub const SETTING_CLONINGBAY_TAX: i64 = 23;
pub const SETTING_INDUSTRY_TAX: i64 = 24;
pub const SETTING_REACTION_BIOCHEMICAL_TAX: i64 = 26;
pub const SETTING_REACTION_HYBRID_TAX: i64 = 27;
pub const SETTING_REACTION_COMPOSITE_TAX: i64 = 28;
pub const SETTING_MANUFACTURING_TAX: i64 = 29;
pub const SETTING_MANUFACTURING_CAPITAL_TAX: i64 = 30;
pub const SETTING_MANUFACTURING_SUPERCAPITAL_TAX: i64 = 31;
pub const SETTING_RESEARCH_TAX: i64 = 32;
pub const SETTING_INVENTION_TAX: i64 = 33;
pub const SETTING_JUMP_BRIDGE_ACTIVATION: i64 = 34;
pub const SETTING_CYNO_BEACON: i64 = 35;
pub const SETTING_AUTOMOONMINING: i64 = 36;

// ---- V24 `structures/services.pyj` service IDs ----
pub const SERVICE_DOCKING: i64 = 1;
pub const SERVICE_FITTING: i64 = 2;
pub const SERVICE_OFFICES: i64 = 3;
pub const SERVICE_REPROCESSING: i64 = 4;
pub const SERVICE_MARKET: i64 = 5;
pub const SERVICE_MEDICAL: i64 = 6;
pub const SERVICE_REPAIR: i64 = 8;
pub const SERVICE_JUMP_CLONE: i64 = 10;
pub const SERVICE_MOONMINING: i64 = 14;
pub const SERVICE_JUMP_BRIDGE: i64 = 15;
pub const SERVICE_CYNO_BEACON: i64 = 16;
pub const SERVICE_AUTOMOONMINING: i64 = 18;
pub const SERVICE_INDUSTRY: i64 = 20;
pub const SERVICE_MANUFACTURING: i64 = 21;
pub const SERVICE_MANUFACTURING_BASIC: i64 = 22;
pub const SERVICE_MANUFACTURING_CAPITAL: i64 = 23;
pub const SERVICE_MANUFACTURING_SUPERCAPITAL: i64 = 24;
pub const SERVICE_LABORATORY: i64 = 30;
pub const SERVICE_LABORATORY_RESEARCH_TIME: i64 = 31;
pub const SERVICE_LABORATORY_RESEARCH_MATERIAL: i64 = 32;
pub const SERVICE_LABORATORY_COPYING: i64 = 33;
pub const SERVICE_LABORATORY_INVENTION: i64 = 34;
pub const SERVICE_REACTIONS: i64 = 40;
pub const SERVICE_REACTIONS_COMPOSITE: i64 = 41;
pub const SERVICE_REACTIONS_BIOCHEMICAL: i64 = 42;
pub const SERVICE_REACTIONS_HYBRID: i64 = 43;

// ---- Extended Structure Persistence State (`STRUCT_EXT_STATE_KEY`) ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetSafetyWrapRecord {
    pub wrap_id: i64,
    pub owner_id: i64,
    pub is_corp: bool,
    pub source_structure_id: i64,
    pub source_structure_name: String,
    pub solar_system_id: u32,
    pub created_unix: u64,
    pub deliverable_after_unix: u64,
    pub delivered_to_id: Option<i64>,
    pub item_ids: Vec<i64>,
    /// DERIVED: sum of SDE `basePrice * quantity`; the live server uses market estimates.
    pub estimated_value_isk: f64,
    #[serde(default)]
    pub nearest_npc_station_id: Option<i64>,
    #[serde(default)]
    pub auto_delivered: bool,
    #[serde(default)]
    pub retrieval_fee_paid: bool,
}

/// Per-structure lifecycle bookkeeping used by `structure_lifecycle`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureLifecycleState {
    pub repair_until_unix: Option<u64>,
    pub fight_started_unix: Option<u64>,
    pub reinforce_jitter_secs: i64,
    pub last_fuel_tick_unix: Option<u64>,
    pub low_power_since_unix: Option<u64>,
    pub online_modules: Vec<i64>,
    #[serde(default)]
    pub unjittered_reinforce_exit_unix: Option<u64>,
    #[serde(default)]
    pub shield_fight_started_unix: Option<u64>,
    #[serde(default)]
    pub armor_reinforce_secs_applied: Option<u64>,
    #[serde(default)]
    pub anchoring_duration_secs: Option<u64>,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InFlightGuidedBombRecord {
    pub bomb_id: i64,
    pub structure_id: i64,
    pub structure_corp_id: i64,
    pub gunner_char_id: i64,
    pub solar_system_id: u32,
    pub target_id: i64,
    pub bomb_type_id: u32,
    pub remaining_flight_s: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StructureExtendedState {
    pub unanchoring_until_unix: HashMap<i64, u64>,
    pub descriptions: HashMap<i64, String>,
    pub active_pilot_by_structure: HashMap<i64, i64>,
    pub pending_reinforce_schedule: HashMap<i64, (u8, u8, u64)>,
    pub asset_safety_wraps: HashMap<i64, AssetSafetyWrapRecord>,
    pub lifecycle: HashMap<i64, StructureLifecycleState>,
    pub war_hq_structures: HashSet<i64>,
    pub jump_bridge_links: HashMap<i64, i64>,
    pub access_profiles: HashMap<i64, StructureAccessProfile>,
    pub profiles_by_id: HashMap<i64, StructureAccessProfile>,
    pub structure_profile_id: HashMap<i64, i64>,
    pub owner_groups: HashMap<i64, AccessGroupRecord>,
    #[serde(default)]
    pub hacked_reinforce_reveals: HashMap<i64, HashSet<i64>>,
    #[serde(default)]
    pub pending_profile_applications: HashMap<i64, (i64, u64)>,
    #[serde(default)]
    pub previous_ship_by_structure: HashMap<i64, i64>,
    #[serde(default)]
    pub standup_module_cycle_until_unix: HashMap<i64, u64>,
    #[serde(default)]
    pub gunner_immobilized_until_unix: HashMap<i64, u64>,
    #[serde(default)]
    pub in_flight_guided_bombs: HashMap<i64, InFlightGuidedBombRecord>,
    #[serde(default)]
    pub weapon_cooldowns: HashMap<i64, f64>,
    #[serde(default)]
    pub default_profile_by_corp: HashMap<i64, i64>,
    #[serde(default)]
    pub structure_auto_targets: HashMap<i64, Vec<i64>>,
    #[serde(default)]
    pub vorton_tether_until_unix: HashMap<i64, u64>,
    #[serde(default)]
    pub structure_cap_state: HashMap<i64, (f64, u64)>,
    #[serde(default)]
    pub structure_auto_shot_cursor: HashMap<i64, usize>,
    #[serde(default)]
    pub jump_bridge_desired_dest: HashMap<i64, u32>,
}

/// Loads persisted extended structure state (`access_profiles`, `owner_groups`, `lifecycle`, etc.)
/// from `snap.item_custom_names`.
pub fn load_ext_state(snap: &WorldStateSnapshot) -> StructureExtendedState {
    snap.item_custom_names
        .get(&STRUCT_EXT_STATE_KEY)
        .and_then(|raw| serde_json::from_str::<StructureExtendedState>(raw).ok())
        .unwrap_or_default()
}

/// Persists `state` into `snap.item_custom_names` if modified relative to existing state.
pub fn save_ext_state(snap: &mut WorldStateSnapshot, state: &StructureExtendedState) {
    if snap.item_custom_names.contains_key(&STRUCT_EXT_STATE_KEY) {
        if load_ext_state(snap) == *state {
            return;
        }
    } else if *state == StructureExtendedState::default() {
        return;
    }
    if let Ok(json) = serde_json::to_string(state) {
        snap.item_custom_names.insert(STRUCT_EXT_STATE_KEY, json);
    }
}

// ---- Structure Hull Profiles, Power States, and Online Service Predicates ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HullClass {
    Medium,
    Large,
    XLarge,
    Flex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerState {
    /// Anchoring / no core / onlining: services cannot run yet.
    NotOperational,
    FullPower,
    LowPower,
    Abandoned,
}

impl PowerState {
    pub fn as_str(self) -> &'static str {
        match self {
            PowerState::NotOperational => "NotOperational",
            PowerState::FullPower => "FullPower",
            PowerState::LowPower => "LowPower",
            PowerState::Abandoned => "Abandoned",
        }
    }
}

/// Hull profile read from the SDE dogma attributes of a category-65 type.
#[derive(Debug, Clone, PartialEq)]
pub struct StructureProfile {
    pub type_id: u32,
    pub group_id: u32,
    pub hull_class: HullClass,
    pub shield_hp: f64,
    pub armor_hp: f64,
    pub hull_hp: f64,
    pub shield_damage_cap: f64,
    pub armor_damage_cap: f64,
    pub hull_damage_cap: f64,
    pub pause_shield_dps: f64,
    pub pause_armor_dps: f64,
    pub pause_hull_dps: f64,
    pub core_type_id: Option<u32>,
    pub disallow_in_highsec: bool,
    pub high_slots: u32,
    pub mid_slots: u32,
    pub low_slots: u32,
    pub service_slots: u32,
    pub rig_slots: u32,
    pub full_power_hp_mult: f64,
    pub fuel_bonus_pct: f64,
    pub eng_mat_bonus_pct: f64,
    pub eng_cost_bonus_pct: f64,
    pub eng_time_bonus_pct: f64,
    pub reaction_time_mult: f64,
    pub refining_yield_bonus: f64,
}

/// Returns whether a structure record state represents a structure currently deployed in space.
#[inline]
pub fn is_in_space_structure_state(state: &str) -> bool {
    !state.eq_ignore_ascii_case(STATE_DESTROYED) && !state.eq_ignore_ascii_case(STATE_UNANCHORED)
}

#[inline]
pub fn is_operational(state: &str) -> bool {
    is_in_space_structure_state(state)
        && !matches!(
            state,
            STATE_ANCHOR_VULNERABLE | STATE_ANCHORING | STATE_NO_CORE | STATE_ONLINING
        )
}

pub fn structure_profile(ctx: &ServerContext, type_id: u32) -> Option<StructureProfile> {
    let t = ctx.sde.types.get(&type_id).filter(|t| {
        t.category_id == cat_ids::STRUCTURE
            || matches!(type_id, TYPE_CUSTOMS_OFFICE | TYPE_CUSTOMS_OFFICE_GANTRY)
    })?;
    let a = |id: u16| t.default_attributes.get(&id).copied();
    // The Upwell hull class follows the SDE rig size (2 = medium, 3 = large, 4 = capital/XL);
    // types without rig slots (FLEX structures) have no rig size. Orbitals (2233/3962) use Medium
    // single-shield-reinforcement profile (`feat:pi.customs-office-gantry-deploy-reinforce`).
    let hull_class = match a(ATTR_RIG_SIZE).map(|v| v as i64) {
        Some(2) => HullClass::Medium,
        Some(3) => HullClass::Large,
        Some(4) => HullClass::XLarge,
        _ if matches!(type_id, TYPE_CUSTOMS_OFFICE | TYPE_CUSTOMS_OFFICE_GANTRY) => HullClass::Medium,
        _ => HullClass::Flex,
    };
    Some(StructureProfile {
        type_id,
        group_id: t.group_id,
        hull_class,
        shield_hp: a(ATTR_SHIELD_CAPACITY).unwrap_or(0.0),
        armor_hp: a(ATTR_ARMOR_HP).unwrap_or(0.0),
        hull_hp: a(ATTR_HP).unwrap_or(0.0),
        shield_damage_cap: a(ATTR_SHIELD_DAMAGE_LIMIT).unwrap_or(f64::INFINITY),
        armor_damage_cap: a(ATTR_ARMOR_DAMAGE_LIMIT).unwrap_or(f64::INFINITY),
        hull_damage_cap: a(ATTR_STRUCTURE_DAMAGE_LIMIT).unwrap_or(f64::INFINITY),
        pause_shield_dps: a(ATTR_PAUSE_SHIELD_REPAIR_DPS).unwrap_or(0.0),
        pause_armor_dps: a(ATTR_PAUSE_ARMOR_REPAIR_DPS).unwrap_or(0.0),
        pause_hull_dps: a(ATTR_PAUSE_HULL_REPAIR_DPS).unwrap_or(0.0),
        core_type_id: a(ATTR_REQUIRES_DEED_TYPE)
            .or_else(|| a(5701))
            .or_else(|| {
                (type_id == TYPE_METENOX_MOON_DRILL || t.group_id == GROUP_METENOX_MOON_DRILL)
                    .then_some(81_920.0)
            })
            .filter(|v| *v > 0.0)
            .map(|v| v as u32),
        disallow_in_highsec: a(ATTR_DISALLOW_IN_HIGHSEC).unwrap_or(0.0) > 0.0,
        high_slots: a(ATTR_HI_SLOTS).unwrap_or(0.0) as u32,
        mid_slots: a(ATTR_MED_SLOTS).unwrap_or(0.0) as u32,
        low_slots: a(ATTR_LOW_SLOTS).unwrap_or(0.0) as u32,
        service_slots: a(ATTR_SERVICE_SLOTS).unwrap_or(0.0) as u32,
        rig_slots: a(ATTR_RIG_SLOTS).unwrap_or(0.0) as u32,
        full_power_hp_mult: a(ATTR_STRUCTURE_FULL_POWER_HP_MULT).unwrap_or(1.0),
        fuel_bonus_pct: a(ATTR_SERVICE_ROLE_BONUS)
            .or_else(|| a(ATTR_STRUCTURE_ROLE_BONUS))
            .unwrap_or(0.0),
        eng_mat_bonus_pct: a(ATTR_ENG_MAT_BONUS).map(|v| (v - 1.0) * 100.0).unwrap_or(0.0),
        eng_cost_bonus_pct: a(ATTR_ENG_COST_BONUS).map(|v| (v - 1.0) * 100.0).unwrap_or(0.0),
        eng_time_bonus_pct: a(ATTR_ENG_TIME_BONUS).map(|v| (v - 1.0) * 100.0).unwrap_or(0.0),
        reaction_time_mult: a(ATTR_REACTION_TIME_MULT).unwrap_or(1.0),
        refining_yield_bonus: a(ATTR_REFINING_YIELD_BONUS).unwrap_or(0.0),
    })
}

/// Service modules fitted to the structure: `(item_id, type_id, fuel/hour, online fuel, full-power HP mult)`.
fn fitted_service_modules(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> Vec<(i64, u32, u32, u32, f64)> {
    let mut out: Vec<_> = snap
        .items
        .items_in_location(structure_id)
        .filter(|i| i.flag.is_service_slot())
        .filter_map(|i| {
            let t = ctx.sde.types.get(&i.type_id)?;
            let per_hour = *t.default_attributes.get(&ATTR_SERVICE_FUEL_PER_HOUR)?;
            let online = t.default_attributes.get(&ATTR_SERVICE_FUEL_ONLINE).copied().unwrap_or(0.0);
            let mult = t
                .default_attributes
                .get(&ATTR_SERVICE_FULL_POWER_HP_MULT)
                .copied()
                .unwrap_or(1.0);
            Some((i.item_id, i.type_id, per_hour as u32, online as u32, mult))
        })
        .collect();
    out.sort_by_key(|m| m.0);
    out
}

pub(crate) fn online_service_modules(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> Vec<(i64, u32, u32, u32, f64)> {
    if snap.structures.get(&structure_id).is_some_and(|st| {
        !st.quantum_core_installed
            && structure_profile(ctx, st.type_id).is_some_and(|p| p.core_type_id.is_some())
    }) {
        return Vec::new();
    }
    fitted_service_modules(ctx, snap, structure_id)
        .into_iter()
        .filter(|m| snap.module_online_states.get(&m.0).copied().unwrap_or(false))
        .collect()
}

/// Online service module type IDs fitted to `structure_id`.
pub fn online_service_type_ids(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> Vec<u32> {
    online_service_modules(ctx, snap, structure_id)
        .into_iter()
        .map(|(_, tid, _, _, _)| tid)
        .collect()
}

/// Power state: full power with at least one online service module, low power otherwise,
/// abandoned after [`ABANDON_AFTER_LOW_POWER_SECS`] continuously in low power (except Faction
/// Fortizars `47512..=47516`, which never enter the Abandoned state per `Asset_safety.md:68`).
pub fn power_state(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    ext: &StructureExtendedState,
    st: &UpwellStructureRecord,
    now: u64,
) -> PowerState {
    if !is_operational(&st.state) {
        return PowerState::NotOperational;
    }
    if !online_service_modules(ctx, snap, st.structure_id).is_empty() {
        return PowerState::FullPower;
    }
    if matches!(st.type_id, 47512..=47516) {
        return PowerState::LowPower;
    }
    let since = ext.lifecycle.get(&st.structure_id).and_then(|l| l.low_power_since_unix);
    match since {
        Some(t) if now >= t.saturating_add(ABANDON_AFTER_LOW_POWER_SECS) => PowerState::Abandoned,
        _ => PowerState::LowPower,
    }
}

/// Maps SDE service module `type_id` to V24 structure service IDs (`structures/services.pyj`).
pub fn service_id_for_module_type(type_id: u32) -> Option<i64> {
    match type_id {
        TYPE_STANDUP_MARKET_HUB_I => Some(SERVICE_MARKET),
        TYPE_STANDUP_CLONING_CENTER_I => Some(SERVICE_JUMP_CLONE),
        TYPE_STANDUP_REPROCESSING_FACILITY_I => Some(SERVICE_REPROCESSING),
        TYPE_STANDUP_MANUFACTURING_PLANT_I => Some(SERVICE_MANUFACTURING_BASIC),
        TYPE_STANDUP_HYASYODA_LAB => Some(SERVICE_LABORATORY_RESEARCH_TIME),
        TYPE_STANDUP_INVENTION_LAB_I => Some(SERVICE_LABORATORY_INVENTION),
        TYPE_STANDUP_COMPOSITE_REACTOR_I => Some(SERVICE_REACTIONS_COMPOSITE),
        TYPE_STANDUP_BIOCHEMICAL_REACTOR_I => Some(SERVICE_REACTIONS_BIOCHEMICAL),
        TYPE_STANDUP_HYBRID_REACTOR_I => Some(SERVICE_REACTIONS_HYBRID),
        TYPE_STANDUP_MOON_DRILL_I => Some(SERVICE_MOONMINING),
        TYPE_STANDUP_COAXIAL_PROJECTOR => Some(SERVICE_JUMP_BRIDGE),
        _ => None,
    }
}

pub(crate) fn is_structure_service_online(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    service_id: i64,
) -> bool {
    let online = online_service_type_ids(ctx, snap, structure_id);
    online
        .iter()
        .any(|&tid| i64::from(tid) == service_id || service_id_for_module_type(tid) == Some(service_id))
}

/// Returns whether an Upwell structure has an operational, cored, fueled, online Standup Market Hub I
/// service module (`35892`); non-structure IDs (NPC stations) return `true`.
pub fn is_structure_market_online(snap: &WorldStateSnapshot, structure_id: i64) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return true;
    };
    if !is_operational(&st.state)
        || st.state == STATE_HULL_REINFORCED
        || !st.quantum_core_installed
        || st.fuel_blocks == 0
    {
        return false;
    }
    if !matches!(
        st.type_id,
        35826 | 35827 | 35833 | 35834 | 35836 | 40340 | 47512..=47516
    ) {
        return false;
    }
    snap.items.items_in_location(structure_id).any(|item| {
        item.type_id == TYPE_STANDUP_MARKET_HUB_I
            && item.flag.is_service_slot()
            && snap
                .module_online_states
                .get(&item.item_id)
                .copied()
                .unwrap_or(true)
            && item.dynamic_attributes.get(&2).copied().unwrap_or(1.0) > 0.0
    })
}

/// Checks whether an Upwell structure's industry/reaction service is online and fueled (`feat:industry.job-pause-on-service-offline`, `feat:structures.service-industry`).
pub fn is_structure_industry_service_online(
    snap: &WorldStateSnapshot,
    facility_id: i64,
    activity_id: u8,
) -> bool {
    let Some(st) = snap.structures.get(&facility_id) else {
        return true;
    };
    if st.state == STATE_DESTROYED || !st.quantum_core_installed || st.fuel_blocks == 0 {
        return false;
    }
    snap.items.items_in_location(facility_id).any(|it| {
        it.flag.is_service_slot()
            && match activity_id {
                1 => matches!(it.type_id, 35878 | 35881 | 35877),
                3..=5 => matches!(it.type_id, 35891 | 45550 | 35879 | 35880),
                8 => matches!(it.type_id, 35886 | 35879 | 35880),
                9 | 11 => matches!(it.type_id, 45537..=45539 | 35882..=35884 | 35894..=35896),
                _ => matches!(it.type_id, 35879 | 35880 | 35891 | 35886),
            }
            && snap.module_online_states.get(&it.item_id).copied().unwrap_or(true)
            && it.dynamic_attributes.get(&2).copied().unwrap_or(1.0) > 0.0
    })
}

/// Checks whether an Upwell structure is operational, cored, fueled, and has an online
/// Standup Reprocessing Facility I (`35899`) fitted in a service or module slot.
pub fn structure_has_online_reprocessing_service(
    _sde: &SdeRegistry,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    _st_type_id: eve_sde::TypeId,
) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return false;
    };
    if !is_operational(&st.state)
        || matches!(
            st.state.as_str(),
            "HullReinforce" | "HullReinforced" | "Unanchored" | "Offline"
        )
        || !st.quantum_core_installed
        || st.fuel_blocks == 0
    {
        return false;
    }
    snap.items.items_in_location(structure_id).any(|it| {
        it.type_id == TYPE_STANDUP_REPROCESSING_FACILITY_I
            && (it.flag.is_service_slot() || classify_slot_flag(it.flag as u16).is_module_slot())
            && snap.module_online_states.get(&it.item_id).copied().unwrap_or(false)
    })
}

/// Checks whether a structure allows market order placement (`feat:structures.service-market`).
pub fn structure_allows_market_orders(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return false;
    };
    if !is_operational(&st.state)
        || st.state == STATE_HULL_REINFORCED
        || !st.quantum_core_installed
        || st.fuel_blocks == 0
    {
        return false;
    }
    let Some(profile) = structure_profile(ctx, st.type_id) else {
        return false;
    };
    !matches!(profile.hull_class, HullClass::Medium | HullClass::Flex)
        && snap.items.items_in_location(structure_id).any(|i| {
            i.type_id == TYPE_STANDUP_MARKET_HUB_I
                && i.flag.is_service_slot()
                && snap.module_online_states.get(&i.item_id).copied().unwrap_or(true)
                && i.dynamic_attributes.get(&2).copied().unwrap_or(1.0) > 0.0
        })
}

fn is_dockable_upwell_hull(ctx: &ServerContext, st: &UpwellStructureRecord) -> bool {
    !matches!(
        st.type_id,
        TYPE_PHAROLUX_CYNO_BEACON
            | TYPE_ANSIBLEX_JUMP_BRIDGE
            | 37_534
            | TYPE_METENOX_MOON_DRILL
            | TYPE_CUSTOMS_OFFICE
            | TYPE_CUSTOMS_OFFICE_GANTRY
            | 46_363
            | 46_364
            | 32_226
    ) && ctx.sde.types.get(&st.type_id).is_some_and(|t| {
        t.category_id == cat_ids::STRUCTURE && UPWELL_DOCKABLE_GROUP_IDS.contains(&t.group_id)
    })
}

/// Checks whether `service_id` (supporting both V24 `structures/services.pyj` constants and EvoMu
/// module/legacy IDs) is online at `structure_id` using `ctx.now_unix()`.
pub fn is_v24_or_legacy_service_online(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    service_id: i64,
) -> bool {
    is_v24_or_legacy_service_online_at(ctx, snap, structure_id, service_id, None)
}

/// Checks whether `service_id` (supporting both V24 `structures/services.pyj` constants and EvoMu
/// module/legacy IDs) is online at `structure_id` at `now_unix_opt` (defaulting to `ctx.now_unix()`).
pub fn is_v24_or_legacy_service_online_at(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    service_id: i64,
    now_unix_opt: Option<u64>,
) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return false;
    };
    if !is_operational(&st.state) {
        return false;
    }
    if matches!(service_id, SERVICE_REPAIR | 13) {
        if !st.quantum_core_installed || !is_dockable_upwell_hull(ctx, st) {
            return false;
        }
        let now_unix = now_unix_opt.unwrap_or_else(|| ctx.now_unix());
        let ext = load_ext_state(snap);
        return !matches!(
            power_state(ctx, snap, &ext, st, now_unix),
            PowerState::Abandoned | PowerState::NotOperational
        );
    }
    if is_structure_service_online(ctx, snap, structure_id, service_id) {
        return true;
    }
    let online = online_service_type_ids(ctx, snap, structure_id);
    match service_id {
        SERVICE_DOCKING => is_dockable_upwell_hull(ctx, st),
        SERVICE_FITTING | SERVICE_OFFICES => {
            st.quantum_core_installed && is_dockable_upwell_hull(ctx, st)
        }
        SERVICE_MARKET => online.contains(&TYPE_STANDUP_MARKET_HUB_I),
        SERVICE_REPROCESSING => online.contains(&TYPE_STANDUP_REPROCESSING_FACILITY_I),
        SERVICE_MEDICAL | SERVICE_JUMP_CLONE => online.contains(&TYPE_STANDUP_CLONING_CENTER_I),
        SERVICE_MOONMINING => online.contains(&TYPE_STANDUP_MOON_DRILL_I),
        SERVICE_JUMP_BRIDGE => {
            (st.type_id == TYPE_ANSIBLEX_JUMP_BRIDGE
                && st.quantum_core_installed
                && st.fuel_blocks > 0)
                || online.contains(&TYPE_STANDUP_COAXIAL_PROJECTOR)
        }
        SERVICE_CYNO_BEACON => {
            st.type_id == TYPE_PHAROLUX_CYNO_BEACON
                && st.quantum_core_installed
                && st.fuel_blocks > 0
        }
        SERVICE_AUTOMOONMINING => {
            st.type_id == TYPE_METENOX_MOON_DRILL && st.quantum_core_installed && st.fuel_blocks > 0
        }
        SERVICE_INDUSTRY => online.iter().any(|&t| {
            matches!(
                t,
                TYPE_STANDUP_MANUFACTURING_PLANT_I
                    | TYPE_STANDUP_HYASYODA_LAB
                    | TYPE_STANDUP_INVENTION_LAB_I
                    | TYPE_STANDUP_COMPOSITE_REACTOR_I..=TYPE_STANDUP_HYBRID_REACTOR_I
            )
        }),
        SERVICE_MANUFACTURING
        | SERVICE_MANUFACTURING_BASIC
        | SERVICE_MANUFACTURING_CAPITAL
        | SERVICE_MANUFACTURING_SUPERCAPITAL => online.contains(&TYPE_STANDUP_MANUFACTURING_PLANT_I),
        SERVICE_LABORATORY => online
            .iter()
            .any(|&t| matches!(t, TYPE_STANDUP_HYASYODA_LAB | TYPE_STANDUP_INVENTION_LAB_I)),
        SERVICE_LABORATORY_RESEARCH_TIME
        | SERVICE_LABORATORY_RESEARCH_MATERIAL
        | SERVICE_LABORATORY_COPYING => online.contains(&TYPE_STANDUP_HYASYODA_LAB),
        SERVICE_LABORATORY_INVENTION => online.contains(&TYPE_STANDUP_INVENTION_LAB_I),
        SERVICE_REACTIONS
        | SERVICE_REACTIONS_COMPOSITE
        | SERVICE_REACTIONS_BIOCHEMICAL
        | SERVICE_REACTIONS_HYBRID => online
            .iter()
            .any(|&t| (TYPE_STANDUP_COMPOSITE_REACTOR_I..=TYPE_STANDUP_HYBRID_REACTOR_I).contains(&t)),
        _ => false,
    }
}

// ---- Profile ACL & Structure Access Evaluation ----

/// Resolves the active `StructureAccessProfile` for `structure_id`, honoring due delayed
/// `ChangeProfiles` transitions (`pending_profile_applications`) at `now_unix_opt`.
pub fn effective_profile_for_structure<'a>(
    ext: &'a StructureExtendedState,
    structure_id: i64,
    now_unix_opt: Option<u64>,
) -> Option<&'a StructureAccessProfile> {
    now_unix_opt
        .and_then(|now| {
            ext.pending_profile_applications
                .get(&structure_id)
                .filter(|&&(_, apply_at)| now >= apply_at)
                .and_then(|&(pid, _)| ext.profiles_by_id.get(&pid))
        })
        .or_else(|| ext.access_profiles.get(&structure_id))
}

pub fn evaluate_character_structure_access(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
) -> bool {
    evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(ctx.now_unix()))
}

pub fn evaluate_character_structure_access_in_snap(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
) -> bool {
    evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, None)
}

pub fn evaluate_character_structure_access_in_snap_at(
    snap: &WorldStateSnapshot,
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
    let ext = load_ext_state(snap);
    let effective_prof = effective_profile_for_structure(&ext, structure_id, now_unix_opt);
    if let Some(prof) = effective_prof {
        if prof.blocked_characters.contains(&char_id)
            || prof.blocked_corporations.contains(&char_corp)
            || (char_ally > 0 && prof.blocked_alliances.contains(&char_ally))
        {
            return false;
        }
        for &gid in &prof.access_group_ids {
            if let Some(grp) = ext.owner_groups.get(&gid) {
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
            ext.owner_groups
                .get(gid)
                .is_some_and(|g| g.members.values().copied().any(is_acl_role_allowed))
        });
        let in_group = prof.access_group_ids.iter().any(|gid| {
            ext.owner_groups.get(gid).is_some_and(|g| {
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

/// Evaluates `(char_id, char_corp, char_ally)` against a single `rules: &[(group_id, value_bps)]` slice.
/// Returns `None` if blocked or no ACL group matches; returns `Some(min_value_bps)` if allowed.
fn evaluate_rule_slice(
    ext: &StructureExtendedState,
    rules: &[(i64, i64)],
    char_id: i64,
    char_corp: i64,
    char_ally: i64,
) -> Option<i64> {
    if rules.is_empty() {
        return None;
    }
    for &(gid, _) in rules {
        if gid > 0 {
            if let Some(grp) = ext.owner_groups.get(&gid) {
                if grp.members.get(&char_id).copied().is_some_and(is_acl_role_excluded)
                    || (char_corp > 0
                        && grp
                            .members
                            .get(&char_corp)
                            .copied()
                            .is_some_and(is_acl_role_excluded))
                    || (char_ally > 0
                        && grp
                            .members
                            .get(&char_ally)
                            .copied()
                            .is_some_and(is_acl_role_excluded))
                {
                    return None;
                }
            }
        }
    }
    let mut best_bps: Option<i64> = None;
    for &(gid, bps) in rules {
        let matched = if gid == 0 {
            true
        } else if let Some(grp) = ext.owner_groups.get(&gid) {
            grp.members.get(&0).copied().is_some_and(is_acl_role_allowed)
                || grp.members.get(&char_id).copied().is_some_and(is_acl_role_allowed)
                || (char_corp > 0
                    && grp
                        .members
                        .get(&char_corp)
                        .copied()
                        .is_some_and(is_acl_role_allowed))
                || (char_ally > 0
                    && grp
                        .members
                        .get(&char_ally)
                        .copied()
                        .is_some_and(is_acl_role_allowed))
        } else {
            false
        };
        if matched {
            best_bps = Some(best_bps.map_or(bps, |cur| cur.min(bps)));
        }
    }
    best_bps
}

fn pilot_corp_and_ally(snap: &WorldStateSnapshot, char_id: i64) -> (i64, i64) {
    snap.characters
        .get(&char_id)
        .map(|c| {
            let corp = c.corporation_id;
            let ally = c
                .alliance_id
                .or_else(|| snap.corporations.get(&corp).and_then(|cr| cr.alliance_id))
                .unwrap_or(0);
            (corp, ally)
        })
        .unwrap_or((0, 0))
}

/// Evaluates pilot access + minimum ACL-group tax/fee across `candidate_setting_ids` on `prof`.
/// - Returns `Some(Ok(bps))` when at least one candidate setting has `service_acl_rules` configured and grants access.
/// - Returns `Some(Err(()))` when `service_acl_rules` is configured for this service domain and denies `char_id`.
/// - Returns `None` when NO per-service ACL rules were configured for this service domain (caller falls back to legacy flat `service_settings`).
pub fn evaluate_domain_acl_on_profile(
    snap: &WorldStateSnapshot,
    ext: &StructureExtendedState,
    prof: &StructureAccessProfile,
    char_id: i64,
    candidate_setting_ids: &[i64],
    any_of_candidates: bool,
) -> Option<Result<i64, ()>> {
    let (char_corp, char_ally) = pilot_corp_and_ally(snap, char_id);
    if any_of_candidates {
        let mut saw_configured = false;
        let mut best: Option<i64> = None;
        for &cid in candidate_setting_ids {
            if let Some(rules) = prof.service_acl_rules.get(&cid) {
                saw_configured = true;
                if let Some(bps) = evaluate_rule_slice(ext, rules, char_id, char_corp, char_ally) {
                    best = Some(best.map_or(bps, |cur| cur.min(bps)));
                }
            }
        }
        if !saw_configured {
            return None;
        }
        return Some(best.ok_or(()));
    }
    for &cid in candidate_setting_ids {
        if let Some(rules) = prof.service_acl_rules.get(&cid) {
            return Some(evaluate_rule_slice(ext, rules, char_id, char_corp, char_ally).ok_or(()));
        }
    }
    None
}

// ---- Structure Control / Defense ACL Evaluation ----

pub(crate) fn is_structure_combat_operational(
    ctx_opt: Option<&ServerContext>,
    st: &UpwellStructureRecord,
) -> bool {
    if !matches!(
        st.state.as_str(),
        "ShieldVulnerable" | "ArmorReinforced" | "ArmorVulnerable" | "HullReinforced" | "HullVulnerable"
    ) {
        return false;
    }
    if st.quantum_core_installed {
        return true;
    }
    if let Some(ctx) = ctx_opt {
        structure_profile(ctx, st.type_id)
            .is_some_and(|p| p.hull_class == HullClass::Flex && p.core_type_id.is_none())
    } else {
        matches!(st.type_id, 35_840 | 35_841 | 37_534 | 81_826)
    }
}

pub(crate) fn structure_control_role_denial_reason(
    snap: &WorldStateSnapshot,
    char_id: i64,
    st: &UpwellStructureRecord,
    now_unix: u64,
) -> Option<String> {
    if st.owner_corp_id <= 0 || is_npc_corp_id_range(st.owner_corp_id) {
        return Some(format!(
            "Structure {} has no registered player owner corporation",
            st.structure_id
        ));
    }
    let Some(corp) = snap.corporations.get(&st.owner_corp_id) else {
        return Some(format!(
            "Structure {} owner corporation {} is not registered",
            st.structure_id, st.owner_corp_id
        ));
    };
    let is_member = snap.characters.get(&char_id).is_some_and(|ch| {
        ch.corporation_id == st.owner_corp_id
            && !eve_db::corp_actor::is_excluded_corp_member(corp, char_id)
    });
    if !is_member {
        return Some(format!(
            "Character {char_id} lacks membership in structure {} owner corporation {}",
            st.structure_id, st.owner_corp_id
        ));
    }
    let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(
        st.owner_corp_id,
        char_id,
        Some(st.structure_id),
        now_unix,
    );
    const CTRL_ROLES: u64 = eve_db::corp_roles::ROLE_DIRECTOR
        | eve_db::corp_roles::ROLE_STATION_MANAGER
        | eve_db::corp_roles::ROLE_STARBASE_OPERATOR
        | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
    if !(corp.ceo_id == char_id || is_ceo) && (eff_roles & CTRL_ROLES) == 0 {
        return Some(format!(
            "Character {char_id} lacks structure defense/control role for structure {}",
            st.structure_id
        ));
    }
    None
}

fn resolve_verified_defense_acl_corp_and_alliance(
    snap: &WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    char_id: i64,
) -> (i64, i64) {
    if let Some(sde) = sde_opt {
        let actor = eve_db::CorpActor::resolve(snap, sde, char_id, 0);
        return if actor.is_player_corp_member() {
            (actor.corp_id, actor.alliance_id.unwrap_or(0))
        } else {
            (0, 0)
        };
    }
    let Some(ch) = snap.characters.get(&char_id) else {
        return (0, 0);
    };
    let corp_id = ch.corporation_id;
    if corp_id <= 0 || is_npc_corp_id_range(corp_id) {
        return (0, 0);
    }
    let Some(corp) = snap.corporations.get(&corp_id) else {
        return (0, 0);
    };
    if eve_db::is_excluded_corp_member(corp, char_id) {
        return (0, 0);
    }
    let ally = snap.alliances.alliance_of_corp(corp_id).unwrap_or(0);
    (corp_id, ally)
}

pub(crate) fn has_defense_acl_permission_with_sde_domain(
    snap: &WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    ext: &StructureExtendedState,
    prof_opt: Option<&StructureAccessProfile>,
    char_id: i64,
) -> Result<bool, DomainError> {
    let Some(p) = prof_opt else {
        return Ok(false);
    };
    let raw_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    let (verified_corp, verified_ally) =
        resolve_verified_defense_acl_corp_and_alliance(snap, sde_opt, char_id);
    if p.blocked_characters.contains(&char_id)
        || p.defense_blocked_characters.contains(&char_id)
        || (raw_corp > 0 && p.blocked_corporations.contains(&raw_corp))
        || (verified_ally > 0 && p.blocked_alliances.contains(&verified_ally))
    {
        return Err(DomainError::forbidden(
            "DefenseAccessDenied",
            format!(
                "Character {char_id} (corp {raw_corp}, alliance {verified_ally}) is blocked by structure profile"
            ),
        ));
    }
    for &gid in &p.defense_group_ids {
        if let Some(grp) = ext.owner_groups.get(&gid) {
            if grp.members.get(&char_id).copied().is_some_and(is_acl_role_excluded)
                || (raw_corp > 0
                    && grp
                        .members
                        .get(&raw_corp)
                        .copied()
                        .is_some_and(is_acl_role_excluded))
                || (verified_ally > 0
                    && grp
                        .members
                        .get(&verified_ally)
                        .copied()
                        .is_some_and(is_acl_role_excluded))
            {
                return Err(DomainError::forbidden(
                    "DefenseAccessDenied",
                    format!("Character {char_id} is blocked in defense access group {gid}"),
                ));
            }
        }
    }
    Ok(p.defense_allowed_characters.contains(&char_id)
        || p.defense_group_ids.iter().any(|gid| {
            ext.owner_groups.get(gid).is_some_and(|g| {
                g.members.get(&0).copied().is_some_and(is_acl_role_allowed)
                    || g.members.get(&char_id).copied().is_some_and(is_acl_role_allowed)
                    || (verified_corp > 0
                        && g.members
                            .get(&verified_corp)
                            .copied()
                            .is_some_and(is_acl_role_allowed))
                    || (verified_ally > 0
                        && g.members
                            .get(&verified_ally)
                            .copied()
                            .is_some_and(is_acl_role_allowed))
            })
        }))
}

pub(crate) fn verify_control_acl_or_role_with_profile_at_domain(
    snap: &WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    ext: &StructureExtendedState,
    st: &UpwellStructureRecord,
    prof_opt: Option<&StructureAccessProfile>,
    char_id: i64,
    now_unix: u64,
) -> Result<(), DomainError> {
    if !has_defense_acl_permission_with_sde_domain(snap, sde_opt, ext, prof_opt, char_id)? {
        let caller_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if st.owner_corp_id != caller_corp {
            return Err(DomainError::forbidden(
                "DefenseAccessDenied",
                format!(
                    "Character {char_id} does not belong to owning corp {} of structure {} and has no defense ACL permission",
                    st.owner_corp_id, st.structure_id
                ),
            ));
        }
        if let Some(reason) = structure_control_role_denial_reason(snap, char_id, st, now_unix) {
            return Err(DomainError::forbidden("CorpRoleDenied", reason));
        }
    }
    Ok(())
}

// ---- Unified Service Access & Market Broker Rate Domain Checks ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructureServiceKind {
    Docking,
    Market,
    Reprocessing,
    CloneBay,
    Repair,
    Industry { activity_id: u8 },
    JumpBridge,
    StructureControl,
    CorpManagement,
}

/// Protocol-agnostic rejection produced by [`require_structure_service_access_domain_in_snap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructureServiceAccessError {
    Plain(DomainError),
    ServiceAccessDenied {
        structure_id: i64,
        char_id: i64,
        structure_name: String,
        service: &'static str,
        reason: &'static str,
        message: String,
    },
    QuantumCoreRequiredRepair {
        structure_id: i64,
        structure_name: String,
        message: String,
    },
}

impl From<DomainError> for StructureServiceAccessError {
    fn from(err: DomainError) -> Self {
        Self::Plain(err)
    }
}

/// Domain helper for Reprocessing, Clone Bay, Repair, Industry, Market, and Jump Bridge handlers:
/// checks per-service ACL (plus delayed profile apply) and returns `Ok(Some(bps))` when a service
/// ACL rule matched, `Ok(None)` when no per-service ACL was configured, or `Err` when denied.
fn check_service_domain_acl_and_tax_inner(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    candidate_setting_ids: &[i64],
    any_of_candidates: bool,
    now_unix_opt: Option<u64>,
) -> Result<Option<i64>, ()> {
    let ext = load_ext_state(snap);
    if let Some(prof) = effective_profile_for_structure(&ext, structure_id, now_unix_opt) {
        if let Some(res) = evaluate_domain_acl_on_profile(
            snap,
            &ext,
            prof,
            char_id,
            candidate_setting_ids,
            any_of_candidates,
        ) {
            return res.map(Some);
        }
    }
    Ok(None)
}

fn service_acl_denied_err(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    service_label: &'static str,
) -> StructureServiceAccessError {
    let st_name = snap
        .structures
        .get(&structure_id)
        .map(|s| s.name.clone())
        .unwrap_or_default();
    StructureServiceAccessError::ServiceAccessDenied {
        structure_id,
        char_id,
        structure_name: st_name,
        service: service_label,
        reason: "service_access_profile",
        message: format!(
            "Character {char_id} is denied {service_label} service on structure {structure_id} by service access profile"
        ),
    }
}

/// Evaluates whether `char_id` is authorized by corp/alliance/standing/war/deny ACL rules to
/// view or dock at `st`.
pub fn character_has_structure_acl_access(
    snap: &WorldStateSnapshot,
    char_id: i64,
    st: &UpwellStructureRecord,
) -> bool {
    character_has_structure_acl_access_at(snap, char_id, st, None)
}

/// Evaluates whether `char_id` is authorized by corp/alliance/standing/war/deny ACL rules to
/// view or dock at `st`, checking active war/ally windows at `now_unix_opt`.
pub fn character_has_structure_acl_access_at(
    snap: &WorldStateSnapshot,
    char_id: i64,
    st: &UpwellStructureRecord,
    now_unix_opt: Option<u64>,
) -> bool {
    if st.state == STATE_DESTROYED {
        return false;
    }
    if snap
        .structure_docking_acl_denied
        .get(&st.structure_id)
        .is_some_and(|set| set.contains(&char_id))
    {
        return false;
    }
    let Some(ch) = snap.characters.get(&char_id) else {
        return false;
    };
    if ch.corporation_id == st.owner_corp_id {
        return true;
    }
    if ch.alliance_id.is_some()
        && snap
            .corporations
            .get(&st.owner_corp_id)
            .and_then(|c| c.alliance_id)
            == ch.alliance_id
    {
        return true;
    }
    let standing = ch.standings.get(&st.owner_corp_id).copied().unwrap_or(0.0);
    if standing < 0.0 {
        return false;
    }
    !crate::domain::wars::active_war_between_opt(
        snap,
        ch.corporation_id,
        ch.alliance_id,
        st.owner_corp_id,
        None,
        now_unix_opt,
    )
}

pub fn check_service_domain_acl_and_tax_domain(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    candidate_setting_ids: &[i64],
    any_of_candidates: bool,
    now_unix_opt: Option<u64>,
    err_code: &str,
    service_label: &'static str,
) -> Result<Option<i64>, StructureServiceAccessError> {
    check_service_domain_acl_and_tax_inner(
        snap,
        structure_id,
        char_id,
        candidate_setting_ids,
        any_of_candidates,
        now_unix_opt,
    )
    .map_err(|()| {
        if err_code == "StructureServiceAccessDenied" {
            service_acl_denied_err(snap, structure_id, char_id, service_label)
        } else {
            StructureServiceAccessError::Plain(DomainError::forbidden(
                err_code,
                format!(
                    "Character {char_id} is denied {service_label} service on structure {structure_id} by service access profile"
                ),
            ))
        }
    })
}

/// Evaluates unified Upwell structure lifecycle, online service module, access list, per-service
/// ACL profile, and corp-role guards at `now_unix`. Returns `Ok(Some(bps))` when a service-level
/// ACL/setting tax rate (in basis points) applies, `Ok(None)` when allowed without a basis-points rate,
/// or `Err(StructureServiceAccessError)` when denied.
pub fn require_structure_service_access_domain_in_snap(
    ctx: Option<&ServerContext>,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    service_kind: StructureServiceKind,
    now_unix: u64,
) -> Result<Option<i64>, StructureServiceAccessError> {
    let Some(st) = snap.structures.get(&structure_id) else {
        if service_kind == StructureServiceKind::CloneBay {
            return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                "StructureAccessDenied",
                format!("Access to structure {structure_id} clone bay is denied by access list"),
            )));
        }
        return Err(StructureServiceAccessError::Plain(DomainError::not_found(
            "StructureNotFound",
            format!("Structure {structure_id} not found"),
        )));
    };

    if st.state == STATE_DESTROYED {
        return Err(match service_kind {
            StructureServiceKind::Market => StructureServiceAccessError::Plain(
                DomainError::precondition_failed(
                    "StructureMarketOffline",
                    format!(
                        "Standup Market Hub I service module at structure {structure_id} is offline"
                    ),
                ),
            ),
            StructureServiceKind::Reprocessing => StructureServiceAccessError::Plain(
                DomainError::precondition_failed(
                    "ReprocessingServiceOffline",
                    format!(
                        "Structure {structure_id} does not have an online Reprocessing service"
                    ),
                ),
            ),
            StructureServiceKind::Repair => StructureServiceAccessError::Plain(
                DomainError::precondition_failed(
                    "StructureNotOperational",
                    format!("Structure {structure_id} is not operational for repairs"),
                ),
            ),
            StructureServiceKind::CloneBay => StructureServiceAccessError::Plain(
                DomainError::forbidden(
                    "StructureAccessDenied",
                    format!("Access to structure {structure_id} clone bay is denied by access list"),
                ),
            ),
            StructureServiceKind::StructureControl | StructureServiceKind::CorpManagement => {
                StructureServiceAccessError::Plain(DomainError::not_found(
                    "StructureDestroyed",
                    format!("Structure {structure_id} has been destroyed"),
                ))
            }
            kind => {
                let service = match kind {
                    StructureServiceKind::Docking => "docking",
                    StructureServiceKind::Industry { .. } => "industry",
                    StructureServiceKind::JumpBridge => "jump_bridge",
                    _ => "service",
                };
                StructureServiceAccessError::ServiceAccessDenied {
                    structure_id,
                    char_id,
                    structure_name: st.name.clone(),
                    service,
                    reason: "structure_destroyed",
                    message: format!("Structure {structure_id} has been destroyed"),
                }
            }
        });
    }

    let now_opt = (now_unix > 0).then_some(now_unix);

    match service_kind {
        StructureServiceKind::Docking => {
            if !evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, now_opt)
            {
                return Err(StructureServiceAccessError::ServiceAccessDenied {
                    structure_id,
                    char_id,
                    structure_name: st.name.clone(),
                    service: "docking",
                    reason: "docking_acl_denied",
                    message: format!(
                        "Character {char_id} is denied docking access to structure {structure_id}"
                    ),
                });
            }
            Ok(None)
        }
        StructureServiceKind::Market => {
            let market_online = is_structure_market_online(snap, structure_id)
                && ctx.is_none_or(|c| structure_allows_market_orders(c, snap, structure_id));
            if !market_online {
                return Err(StructureServiceAccessError::Plain(
                    DomainError::precondition_failed(
                        "StructureMarketOffline",
                        format!(
                            "Standup Market Hub I service module at structure {structure_id} is offline"
                        ),
                    ),
                ));
            }
            if !evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, now_opt)
                || (char_id > 0
                    && snap.characters.contains_key(&char_id)
                    && !character_has_structure_acl_access_at(snap, char_id, st, now_opt))
            {
                return Err(StructureServiceAccessError::ServiceAccessDenied {
                    structure_id,
                    char_id,
                    structure_name: st.name.clone(),
                    service: "market",
                    reason: "acl_excluded",
                    message: format!(
                        "Character {char_id} is excluded by structure {structure_id} access list"
                    ),
                });
            }
            let ext = load_ext_state(snap);
            if let Some(prof) = effective_profile_for_structure(&ext, structure_id, now_opt) {
                if prof.general_settings.get(&SETTING_MARKET_TAX) == Some(&false) {
                    return Err(StructureServiceAccessError::ServiceAccessDenied {
                        structure_id,
                        char_id,
                        structure_name: st.name.clone(),
                        service: "market",
                        reason: "profile_setting_disabled",
                        message: format!(
                            "Character {char_id} is denied market service on structure {structure_id} by service access profile"
                        ),
                    });
                }
            }
            check_service_domain_acl_and_tax_inner(
                snap,
                structure_id,
                char_id,
                &[SETTING_MARKET_TAX],
                false,
                now_opt,
            )
            .map_err(|()| service_acl_denied_err(snap, structure_id, char_id, "market"))
        }
        StructureServiceKind::Reprocessing => {
            if st.fuel_blocks == 0
                || ctx.is_some_and(|c| {
                    !structure_has_online_reprocessing_service(&c.sde, snap, structure_id, st.type_id)
                })
            {
                return Err(StructureServiceAccessError::Plain(
                    DomainError::precondition_failed(
                        "ReprocessingServiceOffline",
                        format!(
                            "Structure {structure_id} does not have an online Reprocessing service"
                        ),
                    ),
                ));
            }
            if !evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, now_opt)
            {
                return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                    "AccessDenied",
                    format!(
                        "Character {char_id} is denied access to structure {structure_id} by its access profile"
                    ),
                )));
            }
            check_service_domain_acl_and_tax_domain(
                snap,
                structure_id,
                char_id,
                &[SETTING_REPROCESSING_TAX, 35_899],
                false,
                now_opt,
                "AccessDenied",
                "reprocessing",
            )
        }
        StructureServiceKind::CloneBay => {
            if !evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, now_opt)
            {
                return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                    "StructureAccessDenied",
                    format!("Access to structure {structure_id} clone bay is denied by access list"),
                )));
            }
            let ext = load_ext_state(snap);
            if let Some(prof) = effective_profile_for_structure(&ext, structure_id, now_opt) {
                if prof.general_settings.get(&SETTING_CLONINGBAY_TAX) == Some(&false)
                    || prof.general_settings.get(&35_894) == Some(&false)
                {
                    return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                        "StructureAccessDenied",
                        format!(
                            "Clone bay service on structure {structure_id} is denied by profile settings"
                        ),
                    )));
                }
            }
            if let Some(bps) = check_service_domain_acl_and_tax_domain(
                snap,
                structure_id,
                char_id,
                &[SETTING_CLONINGBAY_TAX, 35_894],
                false,
                now_opt,
                "StructureAccessDenied",
                "clone bay",
            )? {
                return Ok(Some(bps));
            }
            if let Some(prof) = effective_profile_for_structure(&ext, structure_id, now_opt) {
                if let Some(&bps) = prof.service_settings.get(&SETTING_CLONINGBAY_TAX) {
                    return Ok(Some(bps.max(0)));
                }
            }
            Ok(None)
        }
        StructureServiceKind::Repair => {
            if !is_operational(&st.state) {
                return Err(StructureServiceAccessError::Plain(
                    DomainError::precondition_failed(
                        "StructureNotOperational",
                        format!("Structure {structure_id} is not operational for repairs"),
                    ),
                ));
            }
            if let Some(ctx) = ctx {
                let requires_core = structure_profile(ctx, st.type_id)
                    .map(|p| p.core_type_id.is_some())
                    .unwrap_or(true);
                if requires_core && !st.quantum_core_installed {
                    return Err(StructureServiceAccessError::QuantumCoreRequiredRepair {
                        structure_id,
                        structure_name: st.name.clone(),
                        message: format!(
                            "Structure {structure_id} requires a quantum core for repairs"
                        ),
                    });
                }
            } else if !st.quantum_core_installed {
                return Err(StructureServiceAccessError::QuantumCoreRequiredRepair {
                    structure_id,
                    structure_name: st.name.clone(),
                    message: format!("Structure {structure_id} requires a quantum core for repairs"),
                });
            }
            let ext = load_ext_state(snap);
            if let Some(ctx) = ctx {
                match power_state(ctx, snap, &ext, st, now_unix) {
                    PowerState::FullPower | PowerState::LowPower => {}
                    PowerState::Abandoned => {
                        return Err(StructureServiceAccessError::Plain(
                            DomainError::precondition_failed(
                                "StructureAbandoned",
                                format!(
                                    "Abandoned structure {structure_id} does not offer repair services"
                                ),
                            ),
                        ));
                    }
                    PowerState::NotOperational => {
                        return Err(StructureServiceAccessError::Plain(
                            DomainError::precondition_failed(
                                "StructureNotOperational",
                                format!(
                                    "Structure {structure_id} is not operational and cannot offer repair services"
                                ),
                            ),
                        ));
                    }
                }
            }
            let caller_corp = snap
                .characters
                .get(&char_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0);
            if caller_corp != st.owner_corp_id
                && !evaluate_character_structure_access_in_snap_at(
                    snap,
                    structure_id,
                    char_id,
                    Some(now_unix),
                )
            {
                return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                    "StructureRepairAccessDenied",
                    format!(
                        "Character {char_id} lacks ACL access to repair at structure {structure_id}"
                    ),
                )));
            }
            if let Some(bps) = check_service_domain_acl_and_tax_domain(
                snap,
                structure_id,
                char_id,
                &[13, 8],
                false,
                Some(now_unix),
                "StructureRepairAccessDenied",
                "repair",
            )? {
                return Ok(Some(bps.max(0)));
            }
            let default_bps = effective_profile_for_structure(&ext, structure_id, Some(now_unix))
                .and_then(|p| {
                    p.service_settings
                        .get(&13)
                        .or_else(|| p.service_settings.get(&0))
                        .copied()
                })
                .unwrap_or(0)
                .max(0);
            Ok(Some(default_bps))
        }
        StructureServiceKind::Industry { activity_id } => {
            if !evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, now_opt)
            {
                return Err(StructureServiceAccessError::ServiceAccessDenied {
                    structure_id,
                    char_id,
                    structure_name: st.name.clone(),
                    service: "industry",
                    reason: "acl_denied",
                    message: format!("Character {char_id} is denied access to structure {structure_id}"),
                });
            }
            let (cands, any_of): (&[i64], bool) = match activity_id {
                1 => (&[29, 30, 31, 24, 35_878], false),
                3..=5 => (&[32, 24, 35_891], false),
                8 => (&[33, 24, 35_886], false),
                9 | 11 => (&[28, 26, 27, 24, 45_537, 45_538, 45_539, 7], true),
                _ => (&[24, 29], true),
            };
            check_service_domain_acl_and_tax_inner(
                snap,
                structure_id,
                char_id,
                cands,
                any_of,
                now_opt,
            )
            .map_err(|()| service_acl_denied_err(snap, structure_id, char_id, "industry"))
        }
        StructureServiceKind::JumpBridge => {
            let has_jb_service = if let Some(c) = ctx {
                is_v24_or_legacy_service_online(c, snap, structure_id, SERVICE_JUMP_BRIDGE)
            } else {
                is_operational(&st.state)
                    && ((st.type_id == TYPE_ANSIBLEX_JUMP_BRIDGE
                        && st.quantum_core_installed
                        && st.fuel_blocks > 0)
                        || (st.quantum_core_installed
                            && snap.items.items_in_location(structure_id).any(|it| {
                                it.type_id == TYPE_STANDUP_COAXIAL_PROJECTOR
                                    && it.quantity > 0
                                    && it.flag.is_service_slot()
                                    && snap
                                        .module_online_states
                                        .get(&it.item_id)
                                        .copied()
                                        .unwrap_or(false)
                            })))
            };
            if !has_jb_service {
                return Err(StructureServiceAccessError::ServiceAccessDenied {
                    structure_id,
                    char_id,
                    structure_name: st.name.clone(),
                    service: "jump_bridge",
                    reason: "service_offline",
                    message: format!(
                        "Structure {structure_id} does not have an online jump bridge service"
                    ),
                });
            }
            let ext = load_ext_state(snap);
            if let Some(prof) = effective_profile_for_structure(&ext, structure_id, now_opt) {
                if prof.blocked_characters.contains(&char_id) {
                    return Err(StructureServiceAccessError::ServiceAccessDenied {
                        structure_id,
                        char_id,
                        structure_name: st.name.clone(),
                        service: "jump_bridge",
                        reason: "character_blocked",
                        message: format!("Character {char_id} is blocked from jump bridge {structure_id}"),
                    });
                }
                let (char_corp, char_ally) = pilot_corp_and_ally(snap, char_id);
                if (char_corp > 0 && prof.blocked_corporations.contains(&char_corp))
                    || (char_ally > 0 && prof.blocked_alliances.contains(&char_ally))
                {
                    return Err(StructureServiceAccessError::ServiceAccessDenied {
                        structure_id,
                        char_id,
                        structure_name: st.name.clone(),
                        service: "jump_bridge",
                        reason: "corp_or_alliance_blocked",
                        message: format!("Character {char_id} is blocked from jump bridge {structure_id}"),
                    });
                }
                if let Some(res) = evaluate_domain_acl_on_profile(
                    snap,
                    &ext,
                    prof,
                    char_id,
                    &[
                        SETTING_JUMP_BRIDGE_ACTIVATION,
                        35_913,
                        35_841,
                        SERVICE_JUMP_BRIDGE,
                        9,
                    ],
                    false,
                ) {
                    return match res {
                        Ok(bps) => Ok(Some(bps)),
                        Err(()) => Err(StructureServiceAccessError::ServiceAccessDenied {
                            structure_id,
                            char_id,
                            structure_name: st.name.clone(),
                            service: "jump_bridge",
                            reason: "service_access_profile",
                            message: format!("Character {char_id} is denied jump bridge {structure_id}"),
                        }),
                    };
                }
            }
            if !evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, now_opt)
            {
                return Err(StructureServiceAccessError::ServiceAccessDenied {
                    structure_id,
                    char_id,
                    structure_name: st.name.clone(),
                    service: "jump_bridge",
                    reason: "acl_denied",
                    message: format!("Character {char_id} is denied jump bridge {structure_id}"),
                });
            }
            Ok(None)
        }
        StructureServiceKind::StructureControl => {
            if !is_structure_combat_operational(ctx, st) {
                return Err(StructureServiceAccessError::Plain(
                    DomainError::precondition_failed(
                        "StructureNotOperational",
                        format!(
                            "Structure {structure_id} is in state '{}' (cored={}) and cannot be controlled",
                            st.state, st.quantum_core_installed
                        ),
                    ),
                ));
            }
            let ext = load_ext_state(snap);
            let prof_opt = effective_profile_for_structure(&ext, structure_id, now_opt);
            verify_control_acl_or_role_with_profile_at_domain(
                snap,
                ctx.map(|c| &*c.sde),
                &ext,
                st,
                prof_opt,
                char_id,
                now_unix,
            )?;
            Ok(None)
        }
        StructureServiceKind::CorpManagement => {
            let char_corp = snap
                .characters
                .get(&char_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0);
            // Reject unowned (`owner_corp_id <= 0`) structures rather than treating missing ownership as open access.
            if st.owner_corp_id <= 0 || char_corp != st.owner_corp_id {
                return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                    "StructureOwnershipViolation",
                    "Caller does not belong to the owning corporation",
                )));
            }
            let req = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
            let (is_ceo, roles) = snap.effective_corp_roles_at_db(
                st.owner_corp_id,
                char_id,
                Some(structure_id),
                now_unix,
            );
            if !is_ceo && (roles & req) == 0 {
                return Err(StructureServiceAccessError::Plain(DomainError::forbidden(
                    "InsufficientCorpRoles",
                    "Structure profile and ACL configuration requires Director or Station Manager role",
                )));
            }
            Ok(None)
        }
    }
}

/// Resolves the fallback broker fee rate (`0.005` SCC surcharge + structure owner tax) for
/// `structure_id` from persisted owner notes or structure profile `SETTING_MARKET_TAX`, defaulting
/// to `1.5%` (`0.015`).
pub fn resolve_structure_broker_rate(snap: &WorldStateSnapshot, structure_id: i64) -> f64 {
    let nid = -(1_000_000_000_000_i64.saturating_add(structure_id.abs()));
    if let Some(note) = snap.owner_notes.get(&nid) {
        if let Ok(map) = serde_json::from_str::<HashMap<u8, f64>>(&note.note) {
            if let Some(&owner_rate) = map.get(&0) {
                if owner_rate.is_finite() && owner_rate >= 0.0 {
                    return 0.005 + owner_rate.clamp(0.0, 1.0);
                }
            }
        }
    }
    if let Some(&bps) = load_ext_state(snap)
        .access_profiles
        .get(&structure_id)
        .and_then(|p| p.service_settings.get(&SETTING_MARKET_TAX))
    {
        return 0.005 + (bps.max(0) as f64 / 10_000.0).clamp(0.0, 1.0);
    }
    0.015
}

/// Checks whether `structure_id` (if it is an Upwell structure in `snap.structures`) has an online
/// market service, allows `char_id` structure & `SETTING_MARKET_TAX` (`4`) service ACL access at
/// `now_unix`, and returns `Ok(Some((owner_corp_id, broker_rate, pilot_bps)))` for Upwell structures
/// or `Ok(None)` for NPC stations / unknown IDs.
pub fn check_upwell_market_access_and_rate_domain(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix: u64,
    offline_err_code: &str,
) -> Result<Option<(i64, f64, Option<i64>)>, StructureServiceAccessError> {
    let Some(st) = snap.structures.get(&structure_id) else {
        return Ok(None);
    };
    let pilot_bps = require_structure_service_access_domain_in_snap(
        Some(ctx),
        snap,
        structure_id,
        char_id,
        StructureServiceKind::Market,
        now_unix,
    )
    .map_err(|mut e| {
        if let StructureServiceAccessError::Plain(ref mut de) = e {
            if de.code == "StructureMarketOffline" {
                de.code = offline_err_code.into();
            }
        }
        e
    })?;
    let broker_rate = pilot_bps
        .map(|bps| 0.005 + (bps.max(0) as f64 / 10_000.0).clamp(0.0, 1.0))
        .unwrap_or_else(|| resolve_structure_broker_rate(snap, structure_id));
    Ok(Some((st.owner_corp_id, broker_rate, pilot_bps)))
}
