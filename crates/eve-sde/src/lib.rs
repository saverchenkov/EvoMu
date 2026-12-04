//! `eve-sde` — Runtime-loaded EVE Online V24.01 Static Data Export (SDE) registry (`D-1`, `D-2`).
//!
//! Opens the on-disk SQLite SDE database (`data/evomu_sde.sqlite`) produced by `tools/sde-import`
//! from the V24.01 client's `.static` SQLite3 / FSD archives and `.fsdbinary` resources.

#![forbid(unsafe_code)]

use glam::DVec3;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub type TypeId = u32;
pub type GroupId = u32;
pub type CategoryId = u32;
pub type AttributeId = u16;
pub type EffectId = u16;
pub type SolarSystemId = u32;

/// Errors returned when opening or querying the on-disk SQLite SDE database (`D-2`).
#[derive(Debug, thiserror::Error)]
pub enum SdeError {
    #[error("SDE SQLite database not found at '{0}' (run `tools/sde-import/import_sde.py` first)")]
    MissingDatabase(String),
    #[error("SDE SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("SDE JSON deserialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SDE schema error: {0}")]
    InvalidSchema(String),
}

/// Well-known EVE Dogma Attribute IDs (`dgmAttributeTypes`).
pub mod attr_ids {
    use super::AttributeId;

    pub const DAMAGE: AttributeId = 3;
    pub const MASS: AttributeId = 4;
    pub const CAPACITOR_NEED: AttributeId = 6;
    pub const HP_STRUCT: AttributeId = 9;
    pub const SHIELD_CHARGE: AttributeId = 264;
    pub const ARMOR_DAMAGE: AttributeId = 266;
    pub const POWER_OUTPUT: AttributeId = 11;
    pub const LOW_SLOTS: AttributeId = 12;
    pub const MED_SLOTS: AttributeId = 13;
    pub const HI_SLOTS: AttributeId = 14;
    pub const POWER_LOAD: AttributeId = 15;
    pub const SPEED_FACTOR: AttributeId = 20;
    pub const POWER: AttributeId = 30;
    pub const MAX_VELOCITY: AttributeId = 37;
    pub const CAPACITY: AttributeId = 38;
    pub const CPU_OUTPUT: AttributeId = 48;
    pub const CPU_LOAD: AttributeId = 49;
    pub const CPU: AttributeId = 50;
    pub const SPEED: AttributeId = 51;
    pub const MAX_RANGE: AttributeId = 54;
    pub const RECHARGE_RATE: AttributeId = 55;
    pub const DAMAGE_MULTIPLIER: AttributeId = 64;
    pub const SHIELD_BONUS: AttributeId = 68;
    pub const AGILITY: AttributeId = 70; // Inertia Modifier
    pub const DURATION: AttributeId = 73;
    pub const MAX_TARGET_RANGE: AttributeId = 76;
    pub const SCAN_SPEED: AttributeId = 79;
    pub const LAUNCHER_SLOTS_LEFT: AttributeId = 101;
    pub const TURRET_SLOTS_LEFT: AttributeId = 102;
    pub const WARP_SCRAMBLE_RANGE: AttributeId = 103;
    pub const WARP_SCRAMBLE_STRENGTH: AttributeId = 105;
    pub const KINETIC_DAMAGE_RESONANCE: AttributeId = 109;
    pub const THERMAL_DAMAGE_RESONANCE: AttributeId = 110;
    pub const EXPLOSIVE_DAMAGE_RESONANCE: AttributeId = 111;
    pub const EM_DAMAGE_RESONANCE: AttributeId = 113;
    pub const EM_DAMAGE: AttributeId = 114;
    pub const EXPLOSIVE_DAMAGE: AttributeId = 116;
    pub const KINETIC_DAMAGE: AttributeId = 117;
    pub const THERMAL_DAMAGE: AttributeId = 118;
    pub const FALLOFF: AttributeId = 158;
    pub const TRACKING_SPEED: AttributeId = 160;
    pub const MAX_LOCKED_TARGETS: AttributeId = 192;
    pub const SCAN_RADAR_STRENGTH: AttributeId = 208;
    pub const SCAN_LADAR_STRENGTH: AttributeId = 209;
    pub const SCAN_MAGNETOMETRIC_STRENGTH: AttributeId = 210;
    pub const SCAN_GRAVIMETRIC_STRENGTH: AttributeId = 211;
    pub const SHIELD_CAPACITY: AttributeId = 263;
    pub const ARMOR_HP: AttributeId = 265;
    pub const ARMOR_EM_DAMAGE_RESONANCE: AttributeId = 267;
    pub const ARMOR_EXPLOSIVE_DAMAGE_RESONANCE: AttributeId = 268;
    pub const ARMOR_KINETIC_DAMAGE_RESONANCE: AttributeId = 269;
    pub const ARMOR_THERMAL_DAMAGE_RESONANCE: AttributeId = 270;
    pub const SHIELD_EM_DAMAGE_RESONANCE: AttributeId = 271;
    pub const SHIELD_EXPLOSIVE_DAMAGE_RESONANCE: AttributeId = 272;
    pub const SHIELD_KINETIC_DAMAGE_RESONANCE: AttributeId = 273;
    pub const SHIELD_THERMAL_DAMAGE_RESONANCE: AttributeId = 274;
    pub const SKILL_TIME_CONSTANT: AttributeId = 275;
    pub const DRONE_CAPACITY: AttributeId = 283;
    pub const SHIELD_RECHARGE_RATE: AttributeId = 479;
    pub const ENTITY_KILL_BOUNTY: AttributeId = 481;
    pub const CAPACITOR_CAPACITY: AttributeId = 482;
    pub const SIGNATURE_RADIUS: AttributeId = 552;
    pub const SCAN_RESOLUTION: AttributeId = 564;
    pub const WARP_SPEED_MULTIPLIER: AttributeId = 600;
    pub const REPROCESSING_SKILL_TYPE: AttributeId = 790;
    pub const MASS_ADDITION: AttributeId = 796;
    pub const QUANTITY: AttributeId = 805;
    pub const UPGRADE_CAPACITY: AttributeId = 1132;
    pub const RIG_SLOTS: AttributeId = 1137;
    pub const UPGRADE_COST: AttributeId = 1153;
    pub const HEAT_DISSIPATION_RATE_HI: AttributeId = 1179;
    pub const HEAT_DAMAGE: AttributeId = 1196;
    pub const HEAT_GENERATION_MULTIPLIER: AttributeId = 1211;
    pub const DRONE_BANDWIDTH: AttributeId = 1271;
    pub const DRONE_BANDWIDTH_USED: AttributeId = 1272;
    pub const CHARGE_SIZE: AttributeId = 128;
    pub const REQUIRED_SKILL_1: AttributeId = 182;
    pub const REQUIRED_SKILL_2: AttributeId = 183;
    pub const REQUIRED_SKILL_3: AttributeId = 184;
    pub const REQUIRED_SKILL_1_LEVEL: AttributeId = 277;
    pub const REQUIRED_SKILL_2_LEVEL: AttributeId = 278;
    pub const REQUIRED_SKILL_3_LEVEL: AttributeId = 279;
    pub const PRIMARY_ATTRIBUTE: AttributeId = 180;
    pub const SECONDARY_ATTRIBUTE: AttributeId = 181;
    pub const CHARISMA: AttributeId = 164;
    pub const INTELLIGENCE: AttributeId = 165;
    pub const MEMORY: AttributeId = 166;
    pub const PERCEPTION: AttributeId = 167;
    pub const WILLPOWER: AttributeId = 168;
    pub const CAN_FIT_SHIP_GROUP_01: AttributeId = 1298;
    pub const CAN_FIT_SHIP_GROUP_02: AttributeId = 1299;
    pub const CAN_FIT_SHIP_GROUP_03: AttributeId = 1300;
    pub const CAN_FIT_SHIP_TYPE_1: AttributeId = 1302;
    pub const CAN_FIT_SHIP_TYPE_2: AttributeId = 1303;
    pub const RIG_SIZE: AttributeId = 1547;
}

const fn default_portion_size() -> u64 {
    1
}

const fn default_has_clone_bay() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SdeResourceInfo {
    pub res_path: String,
    pub cdn_relative_path: String,
    pub md5: String,
    pub byte_size: u64,
    pub format: String,
    pub record_count: usize,
    pub spot: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryInfo {
    pub category_id: CategoryId,
    pub name: String,
    pub published: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupInfo {
    pub group_id: GroupId,
    pub category_id: CategoryId,
    pub name: String,
    pub anchorable: bool,
    pub anchored: bool,
    pub fittable_non_singleton: bool,
    pub use_base_price: bool,
    pub published: bool,
}

/// Static definition of an item type (`invTypes` / `types.fsdbinary`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvType {
    pub type_id: TypeId,
    pub group_id: GroupId,
    pub category_id: CategoryId,
    pub name: String,
    pub mass: f64,
    pub volume: f64,
    pub capacity: f64,
    pub radius: f64,
    pub base_price: f64,
    pub published: bool,
    #[serde(default = "default_portion_size")]
    pub portion_size: u64,
    #[serde(default)]
    pub market_group_id: Option<u32>,
    #[serde(default)]
    pub race_id: Option<u32>,
    #[serde(default)]
    pub faction_id: Option<u32>,
    #[serde(default)]
    pub variation_parent_type_id: Option<TypeId>,
    #[serde(default)]
    pub description_id: Option<u32>,
    #[serde(default)]
    pub icon_id: Option<u32>,
    #[serde(default)]
    pub graphic_id: Option<u32>,
    #[serde(default)]
    pub sound_id: Option<u32>,
    #[serde(default)]
    pub meta_group_id: Option<u32>,
    #[serde(default)]
    pub meta_level: Option<i64>,
    #[serde(default)]
    pub tech_level: Option<u32>,
    #[serde(default)]
    pub default_effect_id: Option<EffectId>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub effect_ids: Vec<EffectId>,
    pub default_attributes: HashMap<AttributeId, f64>,
}

/// Detailed static show-info metadata for an item type (`D-1`, `feat:ui.show-info-types`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeShowInfo {
    pub type_id: TypeId,
    pub name: String,
    pub group_id: GroupId,
    pub category_id: CategoryId,
    pub mass: f64,
    pub volume: f64,
    pub capacity: f64,
    pub portion_size: u64,
    pub base_price: f64,
    pub published: bool,
    pub market_group_id: Option<u32>,
    pub race_id: Option<u32>,
    pub faction_id: Option<u32>,
    pub variation_parent_type_id: Option<TypeId>,
    pub description_id: Option<u32>,
    pub icon_id: Option<u32>,
    pub graphic_id: Option<u32>,
    pub sound_id: Option<u32>,
    pub meta_group_id: Option<u32>,
    pub meta_level: Option<i64>,
    pub tech_level: Option<u32>,
    pub description: String,
    pub variations: Vec<TypeId>,
    pub default_attributes: HashMap<AttributeId, f64>,
    pub effect_ids: Vec<EffectId>,
}

/// Static definition of a material output row from `res:/staticdata/typematerials.fsdbinary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TypeMaterialEntry {
    pub material_type_id: TypeId,
    pub quantity: u64,
}

/// Static definition of a randomized material range (`Prismaticite`, `Unrefined *` minerals) from `typematerials.fsdbinary`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RandomizedMaterialEntry { pub material_type_id: TypeId, pub quantity_min: u64, pub quantity_max: u64 }
pub type RandomizedTypeMaterialEntry = RandomizedMaterialEntry;

/// Static definition of a Dogma attribute (`dgmAttributeTypes`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DogmaAttributeType {
    pub attribute_id: AttributeId,
    pub name: String,
    pub default_value: f64,
    pub high_is_good: bool,
    /// `false` means stacking penalties apply when modified via `PostMul` / `PostPercent`.
    pub stackable: bool,
    #[serde(default)]
    pub published: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EffectModifierSpec {
    pub domain: String,
    pub func: String,
    pub modified_attribute_id: AttributeId,
    pub modifying_attribute_id: AttributeId,
    pub operator: i32,
    #[serde(default)]
    pub group_id: Option<GroupId>,
    #[serde(default)]
    pub skill_type_id: Option<TypeId>,
    #[serde(default)]
    pub effect_id: Option<EffectId>,
}

/// Static definition of a Dogma effect (`dgmEffects`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DogmaEffectType {
    pub effect_id: EffectId,
    pub name: String,
    pub effect_category: u16,
    pub is_offensive: bool,
    pub is_assistance: bool,
    #[serde(default)]
    pub is_warp_safe: bool,
    #[serde(default)]
    pub disallow_auto_repeat: bool,
    #[serde(default)]
    pub electronic_chance: bool,
    #[serde(default)]
    pub propulsion_chance: bool,
    #[serde(default)]
    pub range_chance: bool,
    #[serde(default)]
    pub guid: Option<String>,
    #[serde(default)]
    pub published: bool,
    #[serde(default)]
    pub modifiers: Vec<EffectModifierSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaceInfo {
    pub race_id: u32,
    pub name: String,
    #[serde(default)]
    pub corvette_type_id: Option<TypeId>,
    #[serde(default)]
    pub starter_skills: HashMap<TypeId, u8>,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BloodlineInfo {
    pub bloodline_id: u32,
    pub race_id: u32,
    pub name: String,
    pub corporation_id: i64,
    #[serde(default)]
    pub ship_type_id: Option<TypeId>,
    #[serde(default)]
    pub charisma: i64,
    #[serde(default)]
    pub intelligence: i64,
    #[serde(default)]
    pub memory: i64,
    #[serde(default)]
    pub perception: i64,
    #[serde(default)]
    pub willpower: i64,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AncestryInfo {
    pub ancestry_id: u32,
    pub bloodline_id: u32,
    pub name: String,
    #[serde(default)]
    pub charisma: i64,
    #[serde(default)]
    pub intelligence: i64,
    #[serde(default)]
    pub memory: i64,
    #[serde(default)]
    pub perception: i64,
    #[serde(default)]
    pub willpower: i64,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub short_description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchoolInfo {
    pub school_id: u32,
    pub race_id: u32,
    pub corporation_id: i64,
    pub station_id: i64,
    pub solar_system_id: SolarSystemId,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegionInfo {
    pub region_id: u32,
    pub name: String,
    pub center: [f64; 3],
    pub faction_id: Option<u32>,
    pub wormhole_class_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConstellationInfo {
    pub constellation_id: u32,
    pub region_id: u32,
    pub name: String,
    pub center: [f64; 3],
    pub faction_id: Option<u32>,
    pub wormhole_class_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CelestialInfo {
    pub celestial_id: i64,
    pub solar_system_id: SolarSystemId,
    pub type_id: TypeId,
    pub group_id: GroupId,
    pub name: String,
    pub radius: f64,
    pub position: DVec3,
    pub orbit_id: Option<i64>,
    pub orbit_index: Option<i32>,
    pub celestial_index: Option<i32>,
}

/// Static definition of a solar system (`mapSolarSystems`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SolarSystem {
    pub solar_system_id: SolarSystemId,
    pub constellation_id: u32,
    pub region_id: u32,
    pub name: String,
    pub security_status: f64,
    pub radius: f64,
    #[serde(default)]
    pub galactic_pos_ly: [f64; 3],
    #[serde(default)]
    pub planet_ids: Vec<i64>,
    pub stations: Vec<StationInfo>,
    #[serde(default)]
    pub wormhole_class_id: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StationInfo {
    pub station_id: i64,
    #[serde(default)]
    pub solar_system_id: SolarSystemId,
    #[serde(default)]
    pub constellation_id: u32,
    #[serde(default)]
    pub region_id: u32,
    pub station_type_id: TypeId,
    pub name: String,
    pub position: DVec3,
    #[serde(default)]
    pub owner_corporation_id: i64,
    #[serde(default)]
    pub owner_faction_id: Option<i64>,
    #[serde(default)]
    pub operation_id: u32,
    #[serde(default)]
    pub reprocessing_efficiency: f64,
    #[serde(default)]
    pub reprocessing_stations_take: f64,
    #[serde(default)]
    pub is_conquerable: bool,
    #[serde(default)]
    pub orbit_id: Option<i64>,
    #[serde(default = "default_has_clone_bay")]
    pub has_clone_bay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StargateJump {
    pub stargate_id: i64,
    pub from_solar_system_id: SolarSystemId,
    pub to_solar_system_id: SolarSystemId,
    pub destination_stargate_id: i64,
    pub position: DVec3,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactionInfo {
    pub faction_id: u32,
    pub name: String,
    pub corporation_id: Option<i64>,
    pub militia_corporation_id: Option<i64>,
    pub solar_system_id: Option<SolarSystemId>,
    #[serde(default)]
    pub size_factor: f64,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NpcCorporationInfo {
    pub corporation_id: i64,
    pub name: String,
    pub ticker_name: String,
    pub faction_id: Option<u32>,
    pub solar_system_id: Option<SolarSystemId>,
    pub station_id: Option<i64>,
    pub tax_rate: f64,
    #[serde(default)]
    pub ceo_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub agent_id: i64,
    pub name: String,
    pub corporation_id: i64,
    pub station_id: Option<i64>,
    pub solar_system_id: Option<SolarSystemId>,
    pub level: u8,
    pub division_id: u32,
    pub agent_type_id: u32,
    pub is_locator: bool,
    #[serde(default)]
    pub research_skills: Vec<TypeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarketGroupInfo {
    pub market_group_id: u32,
    pub parent_group_id: Option<u32>,
    pub name: String,
    pub has_types: bool,
    pub icon_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanetSchematicTypeEntry {
    pub type_id: TypeId,
    pub quantity: u64,
    pub is_input: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanetSchematicInfo {
    pub schematic_id: u32,
    pub name: String,
    pub cycle_time: u64,
    pub pins: Vec<TypeId>,
    pub types: Vec<PlanetSchematicTypeEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WormholeTypeInfo {
    pub type_id: TypeId,
    pub name: String,
    pub target_system_class: i32,
    pub max_stable_time_min: f64,
    pub max_stable_mass: f64,
    pub mass_regeneration: f64,
    pub max_jump_mass: f64,
}

/// DERIVED (`sde_npc_spawn_groups`): Synthesized from V24.01 SDE Category 11 (`Entity`)
/// groups and types (`types.fsdbinary` / `groups.fsdbinary`), since server-side NPC spawn
/// tables are not distributed in client FSD static data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NpcSpawnGroupInfo {
    pub spawn_group_id: u32,
    pub faction_id: u32,
    pub ship_class: u32,
    pub group_id: GroupId,
    pub group_name: String,
    pub npc_type_ids: Vec<TypeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloneGradeInfo {
    pub grade_id: u32,
    #[serde(default)]
    pub alpha_skill_caps: HashMap<TypeId, u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueprintMaterial {
    #[serde(alias = "typeID")]
    pub type_id: TypeId,
    pub quantity: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlueprintProduct {
    #[serde(alias = "typeID")]
    pub type_id: TypeId,
    pub quantity: u64,
    #[serde(default)]
    pub probability: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlueprintSkill {
    #[serde(alias = "typeID")]
    pub type_id: TypeId,
    pub level: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BlueprintActivity {
    #[serde(default)]
    pub time: u64,
    #[serde(default)]
    pub materials: Vec<BlueprintMaterial>,
    #[serde(default)]
    pub products: Vec<BlueprintProduct>,
    #[serde(default)]
    pub skills: Vec<BlueprintSkill>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlueprintInfo {
    pub blueprint_type_id: TypeId,
    pub product_type_id: TypeId,
    pub product_quantity: u32,
    pub manufacturing_time_sec: u64,
    #[serde(default)]
    pub max_production_limit: u32,
    pub research_me_time_sec: u64,
    pub research_te_time_sec: u64,
    pub copy_time_sec: u64,
    pub invention_time_sec: u64,
    pub invention_base_probability: f64,
    pub materials: Vec<BlueprintMaterial>,
    #[serde(default)]
    pub activities: HashMap<String, BlueprintActivity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbuffGroupModifier {
    pub attribute_id: AttributeId,
    pub group_id: GroupId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbuffSkillModifier {
    pub attribute_id: AttributeId,
    pub skill_id: TypeId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbuffCollectionInfo {
    pub dbuff_id: u32,
    pub name: String,
    pub operation: String,
    pub aggregate_mode: String,
    #[serde(default)]
    pub display_name_id: Option<u32>,
    #[serde(default)]
    pub show_output_value_in_ui: Option<String>,
    #[serde(default)]
    pub item_modifiers: Vec<AttributeId>,
    #[serde(default)]
    pub location_modifiers: Vec<AttributeId>,
    #[serde(default)]
    pub location_group_modifiers: Vec<DbuffGroupModifier>,
    #[serde(default)]
    pub location_required_skill_modifiers: Vec<DbuffSkillModifier>,
    #[serde(default)]
    pub target_attribute_ids: Vec<AttributeId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FighterAbilityInfo {
    pub ability_id: u32,
    pub target_mode: String,
    pub disallow_in_high_sec: bool,
    pub disallow_in_low_sec: bool,
    pub icon_id: Option<u32>,
    pub display_name_id: Option<u32>,
    #[serde(default)]
    pub ability_name_id: Option<u32>,
    #[serde(default)]
    pub tooltip_text_id: Option<u32>,
    #[serde(default)]
    pub turret_graphic_id: Option<u32>,
    #[serde(default)]
    pub raw_json: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FighterAbilityCharges {
    pub charge_count: u32,
    pub rearm_time_seconds: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FighterAbilitySlot {
    pub slot_index: u8,
    pub ability_id: u32,
    pub cooldown_seconds: Option<f64>,
    pub charges: Option<FighterAbilityCharges>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutaplasmidInfo {
    pub mutaplasmid_type_id: TypeId,
    pub applicable_type_ids: Vec<TypeId>,
    pub resulting_type_id: TypeId,
    pub attribute_ranges: HashMap<AttributeId, [f64; 2]>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissionTemplate {
    pub mission_id: u32,
    pub title: String,
    #[serde(default)]
    pub is_courier: bool,
    #[serde(default)]
    pub lp_alpha: i64,
    #[serde(default)]
    pub lp_omega: i64,
    #[serde(default)]
    pub has_standing_rewards: bool,
    #[serde(default)]
    pub content_template: Option<String>,
    #[serde(default)]
    pub dungeon_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DungeonTemplate {
    pub dungeon_id: u32,
    pub name: String,
    #[serde(default)]
    pub archetype_id: Option<u32>,
    #[serde(default)]
    pub faction_id: Option<u32>,
    #[serde(default)]
    pub difficulty: Option<u32>,
}

/// One row of the client's `res:/staticdata/asteroidcountbytypeidroomiddungeonid.static`:
/// `asteroid_count` asteroids of `type_id` are placed in dungeon room `room_id`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DungeonAsteroidEntry {
    pub room_id: u32,
    pub type_id: TypeId,
    pub asteroid_count: u32,
}

/// A client type list (`res:/staticdata/typelist.fsdbinary`), referenced by dogma attributes such as
/// `3255` (`compressibleItemsTypeList`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TypeListInfo {
    pub type_list_id: u32,
    pub name: String,
    pub included_category_ids: Vec<CategoryId>,
    pub included_group_ids: Vec<GroupId>,
    pub included_type_ids: Vec<TypeId>,
    pub excluded_category_ids: Vec<CategoryId>,
    pub excluded_group_ids: Vec<GroupId>,
    pub excluded_type_ids: Vec<TypeId>,
}

impl TypeListInfo {
    /// Returns `true` when `ty` is matched by an inclusion rule (type, group or category) and by
    /// no exclusion rule. DERIVED: the client stores only the six include/exclude ID lists; the
    /// "union of includes minus union of excludes" evaluation is inferred from those field names.
    pub fn contains(&self, ty: &InvType) -> bool {
        let included = self.included_type_ids.contains(&ty.type_id)
            || self.included_group_ids.contains(&ty.group_id)
            || self.included_category_ids.contains(&ty.category_id);
        let excluded = self.excluded_type_ids.contains(&ty.type_id)
            || self.excluded_group_ids.contains(&ty.group_id)
            || self.excluded_category_ids.contains(&ty.category_id);
        included && !excluded
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpicArcTemplate {
    pub epic_arc_id: u32,
    pub name: String,
    #[serde(default)]
    pub faction_id: Option<u32>,
    #[serde(default)]
    pub restart_interval: Option<u32>,
    #[serde(default)]
    pub missions_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeGraphTemplate {
    pub node_graph_id: u32,
    pub name: String,
    #[serde(default)]
    pub parent_graph_id: Option<u32>,
    #[serde(default)]
    pub node_count: u32,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CareerGoalTemplate {
    pub goal_id: u32,
    pub career_path: String,
    pub name: String,
    pub target_progress: u64,
    pub sp_reward: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AchievementConditionDef {
    pub condition_index: u32,
    pub statistic: u32,
    pub target_value: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AchievementStaticDef {
    pub achievement_id: u32,
    pub name_id: u32,
    pub name: String,
    pub description_id: u32,
    pub description: String,
    pub notification_text_id: u32,
    pub notification_text: String,
    pub is_client_achievement: bool,
    pub is_enabled: bool,
    pub simple_conditions: Vec<AchievementConditionDef>,
    pub target_value: u64,
    pub primary_event_id: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AchievementEventDef {
    pub event_id: u32,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AchievementCategoryLabel {
    pub message_id: u32,
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CareerPathDef {
    pub career_path_id: u32,
    pub internal_name: String,
    pub name_id: u32,
    pub name: String,
    pub description_id: u32,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CareerGoalDefinitionDef {
    pub goal_id: u32,
    pub career_path: String,
    pub career_id: u32,
    pub career_order: u8,
    pub label: String,
    pub activity_group_key: String,
    pub activity_name: String,
    pub activity_kind: String,
    pub name: String,
    pub description: String,
    pub target_progress: u64,
    pub sp_reward: u64,
    pub name_message_id: u32,
    pub description_message_id: u32,
    pub aura_text_id: u32,
    pub aura_text: String,
    pub agency_link_text_id: u32,
    pub agency_link_text: String,
    pub sort_order: u32,
    pub goal_uuid: [u8; 16],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContributionMethodDef {
    pub method_key: String,
    pub name: String,
    pub title_id: u32,
    pub title: String,
    pub description_id: u32,
    pub description: String,
    pub progress_description_id: u32,
    pub progress_description: String,
    pub rewarding_description_id: u32,
    pub rewarding_description: String,
    pub target_value_description_id: u32,
    pub target_value_description: String,
    pub icon: String,
    pub unit: i64,
    pub content_tags: Vec<String>,
    pub parameters_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyGoalCatalogEntry {
    pub message_id: u32,
    pub full_path: String,
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StationOperationInfo {
    pub operation_id: u32,
    pub name: String,
    pub activity_id: Option<u32>,
    pub services: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StationServiceInfo {
    pub service_id: u32,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinLicenseInfo {
    pub license_type_id: TypeId,
    pub skin_id: u32,
    pub duration: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinMaterialInfo {
    pub skin_material_id: u32,
    #[serde(default)]
    pub display_name_id: Option<u32>,
    #[serde(default)]
    pub material_set_id: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinInfo {
    pub skin_id: u32,
    pub internal_name: String,
    pub skin_material_id: u32,
    pub types: Vec<TypeId>,
    #[serde(default)]
    pub allow_ccp_devs: bool,
    #[serde(default)]
    pub visible_serenity: bool,
    #[serde(default)]
    pub visible_tranquility: bool,
    #[serde(default)]
    pub is_structure_skin: bool,
    #[serde(default)]
    pub skin_description: Option<String>,
}

/// Static definition of a solar system star (`sde_stars`, `8,089` records).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StarInfo {
    pub star_id: i64,
    pub solar_system_id: SolarSystemId,
    pub type_id: TypeId,
    pub radius: i64,
    pub age: i64,
    pub luminosity: f64,
    pub temperature: i64,
    pub spectral_class: String,
}

/// SDE-derived salvage material pools partitioned from `sde_types` (`group_id` `754` & `966`)
/// and rig/subsystem manufacturing inputs in `sde_blueprints`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalvageMaterialPools {
    pub t1_standard: Vec<TypeId>,
    pub t2_intact: Vec<TypeId>,
    pub ancient: Vec<TypeId>,
}

impl SalvageMaterialPools {
    /// Builds sorted T1 standard (`group 754`), T2 intact (`group 754`), and Sleeper ancient
    /// (`group 966`) salvage material pools from `sde_types` and `sde_blueprints`.
    pub fn from_types_and_blueprints(
        types: &HashMap<TypeId, InvType>,
        blueprints: &HashMap<TypeId, BlueprintInfo>,
    ) -> Self {
        let mut t1_set = std::collections::BTreeSet::new();
        let mut t2_all_set = std::collections::BTreeSet::new();
        let mut ancient_set = std::collections::BTreeSet::new();

        for bp in blueprints.values() {
            let Some(prod) = types.get(&bp.product_type_id) else {
                continue;
            };
            let mats_iter = bp.materials.iter().chain(
                bp.activities
                    .get("manufacturing")
                    .into_iter()
                    .flat_map(|a| a.materials.iter()),
            );
            for mat in mats_iter {
                let Some(mat_type) = types.get(&mat.type_id) else {
                    continue;
                };
                if !mat_type.published {
                    continue;
                }
                if mat_type.group_id == 754 && prod.category_id == 7 {
                    if prod.tech_level == Some(2) || prod.meta_group_id == Some(2) {
                        t2_all_set.insert(mat.type_id);
                    } else if prod.tech_level == Some(1)
                        && prod.meta_group_id == Some(1)
                        && mat_type.race_id.is_none()
                    {
                        t1_set.insert(mat.type_id);
                    }
                } else if mat_type.group_id == 966 && !mat_type.default_attributes.is_empty() {
                    ancient_set.insert(mat.type_id);
                }
            }
        }

        let mut t2_intact: Vec<TypeId> = t2_all_set.difference(&t1_set).copied().collect();
        let mut t1_standard: Vec<TypeId> = t1_set.into_iter().collect();
        let mut ancient: Vec<TypeId> = ancient_set.into_iter().collect();

        // Fallback when a synthetic test SdeRegistry populates `types` without `blueprints`:
        // partition published race-neutral group-754 salvage types and group-966 ancient salvage types.
        if t1_standard.is_empty() || t2_intact.is_empty() {
            let mut all_g754: Vec<TypeId> = types
                .values()
                .filter(|t| t.published && t.group_id == 754 && t.race_id.is_none())
                .map(|t| t.type_id)
                .collect();
            all_g754.sort_unstable();
            let mid = all_g754.len() / 2;
            if t1_standard.is_empty() && mid > 0 {
                t1_standard = all_g754[..mid].to_vec();
            } else if t1_standard.is_empty() {
                t1_standard = all_g754.clone();
            }
            if t2_intact.is_empty() && mid < all_g754.len() {
                t2_intact = all_g754[mid..].to_vec();
            }
        }
        if ancient.is_empty() {
            ancient = types
                .values()
                .filter(|t| t.published && t.group_id == 966 && !t.default_attributes.is_empty())
                .map(|t| t.type_id)
                .collect();
            ancient.sort_unstable();
        }

        Self {
            t1_standard,
            t2_intact,
            ancient,
        }
    }
}

/// Serde adapter for `Arc<T>` fields on `SdeRegistry` so cloning `SdeRegistry` across threads
/// and test contexts is an $O(1)$ atomic reference count increment without requiring global `serde/rc`.
pub mod arc_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub fn serialize<T: Serialize, S: Serializer>(val: &Arc<T>, s: S) -> Result<S::Ok, S::Error> {
        val.as_ref().serialize(s)
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        d: D,
    ) -> Result<Arc<T>, D::Error> {
        T::deserialize(d).map(Arc::new)
    }
}

/// Thread-safe, read-only in-memory registry of V24.01 Static Data Export records.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SdeRegistry {
    #[serde(default)]
    pub db_path: Option<PathBuf>,
    #[serde(default)]
    pub resources: SharedMap<String, SdeResourceInfo>,
    #[serde(default)]
    pub categories: SharedMap<CategoryId, CategoryInfo>,
    #[serde(default)]
    pub groups: SharedMap<GroupId, GroupInfo>,
    pub types: SharedMap<TypeId, InvType>,
    #[serde(default)]
    pub type_isis_groups: SharedMap<TypeId, u32>,
    #[serde(default)]
    pub variations_by_parent: SharedMap<TypeId, Vec<TypeId>>,
    pub attributes: SharedMap<AttributeId, DogmaAttributeType>,
    pub effects: SharedMap<EffectId, DogmaEffectType>,
    pub races: SharedMap<u32, RaceInfo>,
    pub bloodlines: SharedMap<u32, BloodlineInfo>,
    pub ancestries: SharedMap<u32, AncestryInfo>,
    pub schools: SharedMap<u32, SchoolInfo>,
    #[serde(default, with = "arc_serde")]
    pub school_starting_stations: Arc<HashMap<u32, (u32, Vec<i64>)>>,
    #[serde(default, with = "arc_serde")]
    pub school_career_agents: Arc<HashMap<u32, (u32, Vec<i64>)>>,
    #[serde(default)]
    pub regions: SharedMap<u32, RegionInfo>,
    #[serde(default)]
    pub constellations: SharedMap<u32, ConstellationInfo>,
    pub solar_systems: SharedMap<SolarSystemId, SolarSystem>,
    #[serde(default, with = "arc_serde")]
    pub solar_system_factions: Arc<HashMap<SolarSystemId, u32>>,
    #[serde(default, with = "arc_serde")]
    pub solar_system_security_classes: Arc<HashMap<SolarSystemId, String>>,
    #[serde(default)]
    pub stations: SharedMap<i64, StationInfo>,
    pub jumps: SharedMap<i64, StargateJump>,
    #[serde(default, with = "arc_serde")]
    pub stargate_meta: Arc<HashMap<i64, (TypeId, String)>>,
    #[serde(default)]
    pub celestial_count: usize,
    #[serde(default, with = "arc_serde")]
    pub celestials_by_system: Arc<HashMap<SolarSystemId, Vec<CelestialInfo>>>,
    #[serde(default, with = "arc_serde")]
    pub celestial_system_by_id: Arc<HashMap<i64, SolarSystemId>>,
    #[serde(default, with = "arc_serde")]
    pub stars: Arc<HashMap<i64, StarInfo>>,
    #[serde(default)]
    pub factions: SharedMap<u32, FactionInfo>,
    #[serde(default)]
    pub npc_factions: SharedMap<u32, FactionInfo>,
    #[serde(default)]
    pub npc_corporations: SharedMap<i64, NpcCorporationInfo>,
    #[serde(default)]
    pub agents: SharedMap<i64, AgentInfo>,
    #[serde(default)]
    pub market_groups: SharedMap<u32, MarketGroupInfo>,
    #[serde(default)]
    pub planet_schematics: SharedMap<u32, PlanetSchematicInfo>,
    #[serde(default)]
    pub wormhole_types: SharedMap<TypeId, WormholeTypeInfo>,
    #[serde(default)]
    pub npc_spawn_groups: SharedMap<u32, NpcSpawnGroupInfo>,
    pub clone_grades: SharedMap<u32, CloneGradeInfo>,
    pub blueprints: SharedMap<TypeId, BlueprintInfo>,
    pub dbuff_collections: SharedMap<u32, DbuffCollectionInfo>,
    pub fighter_abilities: SharedMap<u32, FighterAbilityInfo>,
    #[serde(default)]
    pub fighter_abilities_by_type: SharedMap<TypeId, Vec<FighterAbilitySlot>>,
    pub wrecks: SharedMap<TypeId, TypeId>,
    #[serde(default, with = "arc_serde")]
    pub wrecks_by_group_and_race: Arc<HashMap<GroupId, HashMap<u32, TypeId>>>,
    #[serde(default, with = "arc_serde")]
    pub wreck_group_race_by_wreck_type: Arc<HashMap<TypeId, (GroupId, u32)>>,
    #[serde(default, with = "arc_serde")]
    pub salvage_pools: Arc<SalvageMaterialPools>,
    pub compressible_types: SharedMap<TypeId, TypeId>,
    #[serde(default)]
    pub type_lists: SharedMap<u32, TypeListInfo>,
    #[serde(default)]
    pub dungeon_asteroids: SharedMap<u32, Vec<DungeonAsteroidEntry>>,
    #[serde(default)]
    pub dungeon_gas_types: SharedMap<u32, Vec<TypeId>>,
    #[serde(default, with = "arc_serde")]
    pub asteroid_counts_by_belt: Arc<HashMap<i64, HashMap<TypeId, u32>>>,
    #[serde(default, with = "arc_serde")]
    pub asteroid_types_by_system: Arc<HashMap<SolarSystemId, Vec<TypeId>>>,
    #[serde(default, with = "arc_serde")]
    pub industry_activities: Arc<HashMap<u32, IndustryActivityInfo>>,
    #[serde(default, with = "arc_serde")]
    pub industry_modifier_sources: Arc<HashMap<TypeId, IndustryModifierSources>>,
    #[serde(default, with = "arc_serde")]
    pub industry_target_filters: Arc<HashMap<u32, IndustryTargetFilterInfo>>,
    #[serde(default, with = "arc_serde")]
    pub industry_assembly_lines: Arc<HashMap<u32, IndustryAssemblyLineInfo>>,
    #[serde(default, with = "arc_serde")]
    pub industry_installation_types: Arc<HashMap<TypeId, Vec<u32>>>,
    #[serde(default)]
    pub type_materials: SharedMap<TypeId, Vec<TypeMaterialEntry>>,
    #[serde(default)]
    pub randomized_type_materials: SharedMap<TypeId, Vec<RandomizedMaterialEntry>>,
    pub dynamic_item_attributes: SharedMap<TypeId, MutaplasmidInfo>,
    pub space_components_by_type: SharedMap<TypeId, Vec<String>>,
    pub missions: SharedMap<u32, MissionTemplate>,
    pub dungeons: SharedMap<u32, DungeonTemplate>,
    pub epic_arcs: SharedMap<u32, EpicArcTemplate>,
    pub node_graphs: SharedMap<u32, NodeGraphTemplate>,
    pub career_goals: SharedMap<u32, CareerGoalTemplate>,
    #[serde(default)]
    pub achievements_static: Vec<AchievementStaticDef>,
    #[serde(default)]
    pub achievement_events_static: SharedMap<u32, AchievementEventDef>,
    #[serde(default)]
    pub achievement_category_labels: Vec<AchievementCategoryLabel>,
    #[serde(default)]
    pub career_paths_static: Vec<CareerPathDef>,
    #[serde(default)]
    pub career_goal_definitions: Vec<CareerGoalDefinitionDef>,
    #[serde(default)]
    pub contribution_methods: SharedMap<String, ContributionMethodDef>,
    #[serde(default)]
    pub daily_goal_catalog: Vec<DailyGoalCatalogEntry>,
    #[serde(default)]
    pub station_operations: SharedMap<u32, StationOperationInfo>,
    #[serde(default)]
    pub station_services: SharedMap<u32, StationServiceInfo>,
    #[serde(default)]
    pub skin_licenses: SharedMap<TypeId, SkinLicenseInfo>,
    #[serde(default)]
    pub skin_materials: SharedMap<u32, SkinMaterialInfo>,
    #[serde(default)]
    pub skins: SharedMap<u32, SkinInfo>,
    #[serde(default)]
    pub graphics: SharedMap<u32, GraphicIdInfo>,
    #[serde(skip)]
    pub(crate) derived_caches: SdeDerivedCaches,
    #[serde(skip)]
    pub(crate) group_sets_cache: OnceLock<classification::SdeGroupSets>,
}

impl Clone for SdeRegistry {
    fn clone(&self) -> Self {
        Self {
            db_path: self.db_path.clone(),
            resources: self.resources.clone(),
            categories: self.categories.clone(),
            groups: self.groups.clone(),
            types: self.types.clone(),
            type_isis_groups: self.type_isis_groups.clone(),
            variations_by_parent: self.variations_by_parent.clone(),
            attributes: self.attributes.clone(),
            effects: self.effects.clone(),
            races: self.races.clone(),
            bloodlines: self.bloodlines.clone(),
            ancestries: self.ancestries.clone(),
            schools: self.schools.clone(),
            school_starting_stations: self.school_starting_stations.clone(),
            school_career_agents: self.school_career_agents.clone(),
            regions: self.regions.clone(),
            constellations: self.constellations.clone(),
            solar_systems: self.solar_systems.clone(),
            solar_system_factions: self.solar_system_factions.clone(),
            solar_system_security_classes: self.solar_system_security_classes.clone(),
            stations: self.stations.clone(),
            jumps: self.jumps.clone(),
            stargate_meta: self.stargate_meta.clone(),
            celestial_count: self.celestial_count,
            celestials_by_system: self.celestials_by_system.clone(),
            celestial_system_by_id: self.celestial_system_by_id.clone(),
            stars: self.stars.clone(),
            factions: self.factions.clone(),
            npc_factions: self.npc_factions.clone(),
            npc_corporations: self.npc_corporations.clone(),
            agents: self.agents.clone(),
            market_groups: self.market_groups.clone(),
            planet_schematics: self.planet_schematics.clone(),
            wormhole_types: self.wormhole_types.clone(),
            npc_spawn_groups: self.npc_spawn_groups.clone(),
            clone_grades: self.clone_grades.clone(),
            blueprints: self.blueprints.clone(),
            dbuff_collections: self.dbuff_collections.clone(),
            fighter_abilities: self.fighter_abilities.clone(),
            fighter_abilities_by_type: self.fighter_abilities_by_type.clone(),
            wrecks: self.wrecks.clone(),
            wrecks_by_group_and_race: self.wrecks_by_group_and_race.clone(),
            wreck_group_race_by_wreck_type: self.wreck_group_race_by_wreck_type.clone(),
            salvage_pools: self.salvage_pools.clone(),
            compressible_types: self.compressible_types.clone(),
            type_lists: self.type_lists.clone(),
            dungeon_asteroids: self.dungeon_asteroids.clone(),
            dungeon_gas_types: self.dungeon_gas_types.clone(),
            asteroid_counts_by_belt: self.asteroid_counts_by_belt.clone(),
            asteroid_types_by_system: self.asteroid_types_by_system.clone(),
            industry_activities: self.industry_activities.clone(),
            industry_modifier_sources: self.industry_modifier_sources.clone(),
            industry_target_filters: self.industry_target_filters.clone(),
            industry_assembly_lines: self.industry_assembly_lines.clone(),
            industry_installation_types: self.industry_installation_types.clone(),
            type_materials: self.type_materials.clone(),
            randomized_type_materials: self.randomized_type_materials.clone(),
            dynamic_item_attributes: self.dynamic_item_attributes.clone(),
            space_components_by_type: self.space_components_by_type.clone(),
            missions: self.missions.clone(),
            dungeons: self.dungeons.clone(),
            epic_arcs: self.epic_arcs.clone(),
            node_graphs: self.node_graphs.clone(),
            career_goals: self.career_goals.clone(),
            achievements_static: self.achievements_static.clone(),
            achievement_events_static: self.achievement_events_static.clone(),
            achievement_category_labels: self.achievement_category_labels.clone(),
            career_paths_static: self.career_paths_static.clone(),
            career_goal_definitions: self.career_goal_definitions.clone(),
            contribution_methods: self.contribution_methods.clone(),
            daily_goal_catalog: self.daily_goal_catalog.clone(),
            station_operations: self.station_operations.clone(),
            station_services: self.station_services.clone(),
            skin_licenses: self.skin_licenses.clone(),
            skin_materials: self.skin_materials.clone(),
            skins: self.skins.clone(),
            graphics: self.graphics.clone(),
            derived_caches: self.derived_caches.clone(),
            group_sets_cache: OnceLock::new(),
        }
    }
}

type DerivedExtSlot = Arc<Mutex<Option<Arc<dyn std::any::Any + Send + Sync>>>>;

/// Per-[`SdeRegistry`] derived static-data and extension caches (`#1583` Group F).
///
/// Cloning or deserializing an [`SdeRegistry`] starts with fresh empty caches so synthetic
/// or modified instances never inherit cached lookups from another registry instance.
#[derive(Default)]
pub(crate) struct SdeDerivedCaches {
    pub(crate) localized_messages_by_lang: Mutex<
        HashMap<(&'static str, Option<PathBuf>, PathBuf), Arc<HashMap<u32, String>>>,
    >,
    pub(crate) market_group_descriptions: OnceLock<HashMap<u32, String>>,
    pub(crate) secondary_suns: OnceLock<HashMap<SolarSystemId, SecondarySunInfo>>,
    pub(crate) zarzakh_deathzone: OnceLock<ZarzakhDeathzoneConfig>,
    pub(crate) dungeon_name_ids: Mutex<HashMap<(PathBuf, u64, u128), Arc<HashMap<u32, u32>>>>,
    pub(crate) undock_graphic_locations:
        OnceLock<(HashMap<u32, u32>, HashMap<u32, GraphicLocationInfo>)>,
    pub(crate) shipcaster_components: OnceLock<ShipcasterSdeComponents>,
    pub(crate) discovered_resfiles_dir: OnceLock<PathBuf>,
    extensions: Mutex<HashMap<std::any::TypeId, DerivedExtSlot>>,
    /// Server-wired runtime hooks preserved across `Arc::make_mut` / `SdeRegistry::clone` (`#1682`).
    runtime_hooks: Mutex<HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>>,
}

impl std::fmt::Debug for SdeDerivedCaches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdeDerivedCaches").finish_non_exhaustive()
    }
}

impl Clone for SdeDerivedCaches {
    fn clone(&self) -> Self {
        let cloned_hooks = self
            .runtime_hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self {
            runtime_hooks: Mutex::new(cloned_hooks),
            ..Self::default()
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct RawModifier {
    domain: Option<String>,
    func: Option<String>,
    modified_attribute_id: Option<i64>,
    modifying_attribute_id: Option<i64>,
    operator: Option<i32>,
    group_id: Option<GroupId>,
    skill_type_id: Option<TypeId>,
    effect_id: Option<i64>,
}

#[derive(Deserialize)]
pub(crate) struct RawMutaMapping {
    resulting_type_id: TypeId,
    applicable_type_ids: Vec<TypeId>,
}

#[derive(Deserialize)]
pub(crate) struct RawCloneSkillCap {
    #[serde(rename = "typeID")]
    type_id: TypeId,
    #[serde(alias = "maxTrainingLevel")]
    level: u8,
}

impl SdeRegistry {
    /// Returns SDE-derived category/group classification sets cached on this registry (`#1544`).
    pub fn group_sets(&self) -> &classification::SdeGroupSets {
        self.group_sets_cache
            .get_or_init(|| classification::SdeGroupSets::from_sde(self))
    }

    /// Returns a per-registry cached value of type `T`, lazily computing it once with `init`.
    ///
    /// Downstream callers should pass a private wrapper newtype `T` so independent caches never
    /// collide on `std::any::TypeId`. Nested calls for distinct types `T` are deadlock-free.
    pub fn get_or_init_derived<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> T,
    ) -> Arc<T> {
        self.try_get_or_init_derived(|| Some(init()))
            .expect("infallible derived cache initializer returned None")
    }

    /// Returns a per-registry cached value of type `T`, storing it only when `init` returns `Some`.
    pub fn try_get_or_init_derived<T: Send + Sync + 'static>(
        &self,
        init: impl FnOnce() -> Option<T>,
    ) -> Option<Arc<T>> {
        let tid = std::any::TypeId::of::<T>();
        let slot: DerivedExtSlot = {
            let mut map = self
                .derived_caches
                .extensions
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            Arc::clone(map.entry(tid).or_default())
        };
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            return existing.clone().downcast::<T>().ok();
        }
        let built = init()?;
        let arc_val = Arc::new(built);
        *guard = Some(Arc::clone(&arc_val) as Arc<dyn std::any::Any + Send + Sync>);
        Some(arc_val)
    }

    /// Registers a runtime hook value of type `T` on this registry, preserving it across
    /// `SdeRegistry::clone` (`Arc::make_mut`) while keeping cloned registries isolated (`#1682`).
    pub fn set_runtime_hook<T: Send + Sync + 'static>(&self, hook: T) {
        let tid = std::any::TypeId::of::<T>();
        let mut map = self
            .derived_caches
            .runtime_hooks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.entry(tid)
            .or_insert_with(|| Arc::new(hook) as Arc<dyn std::any::Any + Send + Sync>);
    }

    /// Returns the runtime hook value of type `T` registered on this registry, if any (`#1682`).
    pub fn get_runtime_hook<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let tid = std::any::TypeId::of::<T>();
        let existing = {
            let map = self
                .derived_caches
                .runtime_hooks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            map.get(&tid).cloned()
        }?;
        existing.downcast::<T>().ok()
    }

    /// Resolves the production path to `data/evomu_sde.sqlite` (overridable via `EVOMU_SDE_PATH`).
    /// Never silently falls back to any subset or fixture DB so missing SDE fails clearly
    /// with [`SdeError::MissingDatabase`] (`D-2`).
    pub fn default_db_path() -> PathBuf {
        if let Ok(env_path) = std::env::var("EVOMU_SDE_PATH") {
            if !env_path.trim().is_empty() {
                return PathBuf::from(env_path);
            }
        }
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
        if let Some(repo_root) = manifest_dir.parent().and_then(Path::parent) {
            let candidate = repo_root.join("data").join("evomu_sde.sqlite");
            if candidate.exists() {
                return candidate;
            }
        }
        PathBuf::from("data/evomu_sde.sqlite")
    }

    /// Returns the sorted list of variation `type_id`s whose `variation_parent_type_id` equals `parent_type_id` in $O(1)$.
    pub fn variations_of(&self, parent_type_id: TypeId) -> &[TypeId] {
        self.variations_by_parent.get(&parent_type_id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Resolves a solar system's faction owner ID (`500001..=500029`), falling back through
    /// constellation and region `faction_id`. Returns `None` for factionless systems (`#767`).
    pub fn solar_system_faction_id(&self, solar_system_id: SolarSystemId) -> Option<u32> {
        if let Some(&fid) = self.solar_system_factions.get(&solar_system_id).filter(|&&f| f > 0) {
            return Some(fid);
        }
        let sys = self.solar_systems.get(&solar_system_id)?;
        if let Some(fid) = self
            .constellations
            .get(&sys.constellation_id)
            .and_then(|c| c.faction_id)
            .filter(|&f| f > 0)
        {
            return Some(fid);
        }
        self.regions
            .get(&sys.region_id)
            .and_then(|r| r.faction_id)
            .filter(|&f| f > 0)
    }

    /// Returns all published type IDs assigned to `market_group_id` (`D-1`, `feat:market.market-groups`).
    pub fn types_in_market_group(&self, market_group_id: u32) -> Vec<TypeId> {
        let mut list: Vec<TypeId> = self.types.values().filter(|t| t.published && t.market_group_id == Some(market_group_id)).map(|t| t.type_id).collect();
        list.sort_unstable();
        list
    }

    /// Returns all published types that belong to any market group (`D-1`, `feat:market.market-groups`).
    pub fn published_market_types(&self) -> Vec<TypeId> {
        let mut list: Vec<TypeId> = self.types.values().filter(|t| t.published && t.market_group_id.is_some()).map(|t| t.type_id).collect();
        list.sort_unstable();
        list
    }

    /// Returns child market groups of `parent_group_id` (`D-1`, `feat:market.market-groups`).
    pub fn market_groups_for_parent(&self, parent_group_id: Option<u32>) -> Vec<&MarketGroupInfo> {
        let mut list: Vec<&MarketGroupInfo> = self.market_groups.values().filter(|mg| mg.parent_group_id == parent_group_id).collect();
        list.sort_by_key(|mg| mg.market_group_id);
        list
    }

    /// Returns show-info metadata for a type, including its SDE attributes, variations, and grouping (`D-1`, `feat:ui.show-info-types`).
    pub fn show_info_for_type(&self, type_id: TypeId) -> Option<TypeShowInfo> {
        let t = self.types.get(&type_id)?;
        let mut variations = Vec::new();
        if let Some(parent) = t.variation_parent_type_id {
            variations.push(parent);
            for &v in self.variations_of(parent) {
                if v != type_id && !variations.contains(&v) {
                    variations.push(v);
                }
            }
        } else {
            for &v in self.variations_of(type_id) {
                if !variations.contains(&v) {
                    variations.push(v);
                }
            }
        }
        variations.sort_unstable();

        Some(TypeShowInfo {
            type_id: t.type_id,
            name: t.name.clone(),
            group_id: t.group_id,
            category_id: t.category_id,
            mass: t.mass,
            volume: t.volume,
            capacity: t.capacity,
            portion_size: t.portion_size,
            base_price: t.base_price,
            published: t.published,
            market_group_id: t.market_group_id,
            race_id: t.race_id,
            faction_id: t.faction_id,
            variation_parent_type_id: t.variation_parent_type_id,
            description_id: t.description_id,
            icon_id: t.icon_id,
            graphic_id: t.graphic_id,
            sound_id: t.sound_id,
            meta_group_id: t.meta_group_id,
            meta_level: t.meta_level,
            tech_level: t.tech_level,
            description: t.description.clone(),
            variations,
            default_attributes: t.default_attributes.clone(),
            effect_ids: t.effect_ids.clone(),
        })
    }

    pub fn get_type(&self, type_id: TypeId) -> Option<&InvType> { self.types.get(&type_id) }
    pub fn type_isis_group_id(&self, type_id: TypeId) -> Option<u32> { self.type_isis_groups.get(&type_id).copied() }
    pub fn get_type_category(&self, type_id: TypeId) -> Option<CategoryId> { self.types.get(&type_id).map(|t| t.category_id) }
    pub fn group(&self, group_id: GroupId) -> Option<&GroupInfo> { self.groups.get(&group_id) }
    pub fn category(&self, category_id: CategoryId) -> Option<&CategoryInfo> { self.categories.get(&category_id) }
    pub fn dogma_attributes(&self) -> &HashMap<AttributeId, DogmaAttributeType> { &self.attributes }
    pub fn dogma_attribute(&self, attr_id: AttributeId) -> Option<&DogmaAttributeType> { self.attributes.get(&attr_id) }
    pub fn dogma_effects(&self) -> &HashMap<EffectId, DogmaEffectType> { &self.effects }
    pub fn dogma_effect(&self, effect_id: EffectId) -> Option<&DogmaEffectType> { self.effects.get(&effect_id) }
    pub fn type_materials_for(&self, type_id: TypeId) -> &[TypeMaterialEntry] { self.type_materials.get(&type_id).map(Vec::as_slice).unwrap_or(&[]) }
    pub fn randomized_type_materials_for(&self, type_id: TypeId) -> &[RandomizedMaterialEntry] { self.randomized_type_materials.get(&type_id).map(Vec::as_slice).unwrap_or(&[]) }
    pub fn blueprint(&self, bp_type_id: TypeId) -> Option<&BlueprintInfo> { self.blueprints.get(&bp_type_id) }
    pub fn solar_system(&self, solar_system_id: SolarSystemId) -> Option<&SolarSystem> { self.solar_systems.get(&solar_system_id) }
    pub fn stargates(&self) -> &HashMap<i64, StargateJump> { &self.jumps }
    pub fn stargate(&self, stargate_id: i64) -> Option<&StargateJump> { self.jumps.get(&stargate_id) }
    pub fn station(&self, station_id: i64) -> Option<&StationInfo> { self.stations.get(&station_id) }
    pub fn agent(&self, agent_id: i64) -> Option<&AgentInfo> { self.agents.get(&agent_id) }
    pub fn planet_schematic(&self, schematic_id: u32) -> Option<&PlanetSchematicInfo> { self.planet_schematics.get(&schematic_id) }
    pub fn school(&self, school_id: u32) -> Option<&SchoolInfo> { self.schools.get(&school_id) }
    pub fn race(&self, race_id: u32) -> Option<&RaceInfo> { self.races.get(&race_id) }
    pub fn bloodline(&self, bloodline_id: u32) -> Option<&BloodlineInfo> { self.bloodlines.get(&bloodline_id) }
    pub fn ancestry(&self, ancestry_id: u32) -> Option<&AncestryInfo> { self.ancestries.get(&ancestry_id) }
    pub fn faction(&self, faction_id: u32) -> Option<&FactionInfo> { self.factions.get(&faction_id) }
    pub fn npc_corporation(&self, corporation_id: i64) -> Option<&NpcCorporationInfo> { self.npc_corporations.get(&corporation_id) }

    /// Returns the zero-allocation sorted slice of celestials in `solar_system_id` from memory.
    pub fn celestials_in_system_slice(&self, solar_system_id: SolarSystemId) -> &[CelestialInfo] {
        self.celestials_by_system
            .get(&solar_system_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Looks up a single celestial (`planet`, `moon`, `asteroid belt`, `star`) by ID in $O(\log K)$
    /// without opening SQLite.
    pub fn celestial(&self, celestial_id: i64) -> Option<&CelestialInfo> {
        let &sys_id = self.celestial_system_by_id.get(&celestial_id)?;
        let list = self.celestials_by_system.get(&sys_id)?;
        list.binary_search_by_key(&celestial_id, |c| c.celestial_id)
            .ok()
            .map(|idx| &list[idx])
            .or_else(|| list.iter().find(|c| c.celestial_id == celestial_id))
    }

    /// Inserts or updates a celestial record in the in-memory `SdeRegistry` indices (used by
    /// unit tests that synthesize custom solar-system celestials).
    pub fn insert_celestial(&mut self, celestial: CelestialInfo) {
        let cid = celestial.celestial_id;
        let sys_id = celestial.solar_system_id;
        if let Some(prev_sys) = Arc::make_mut(&mut self.celestial_system_by_id).insert(cid, sys_id) {
            if prev_sys != sys_id {
                if let Some(prev_list) = Arc::make_mut(&mut self.celestials_by_system).get_mut(&prev_sys) {
                    prev_list.retain(|c| c.celestial_id != cid);
                }
            }
        } else {
            self.celestial_count += 1;
        }
        let list = Arc::make_mut(&mut self.celestials_by_system)
            .entry(sys_id)
            .or_default();
        match list.binary_search_by_key(&cid, |c| c.celestial_id) {
            Ok(idx) => list[idx] = celestial,
            Err(idx) => list.insert(idx, celestial),
        }
    }

    /// Looks up a star (`sde_stars`) by `star_id` in $O(1)$.
    pub fn star(&self, star_id: i64) -> Option<&StarInfo> {
        self.stars.get(&star_id)
    }

    /// Looks up the primary star (`sde_stars`) belonging to `solar_system_id`.
    /// Checks system celestials (`group_id == 6`) first for $O(1)$ indexed lookup, then scans
    /// `stars` as fallback for synthetic test registries populated only via `insert_star`.
    pub fn star_for_system(&self, solar_system_id: SolarSystemId) -> Option<&StarInfo> {
        self.celestials_in_system_slice(solar_system_id)
            .iter()
            .find(|c| c.group_id == 6)
            .and_then(|c| self.stars.get(&c.celestial_id))
            .or_else(|| {
                self.stars
                    .values()
                    .find(|s| s.solar_system_id == solar_system_id)
            })
    }

    /// Returns all dungeon templates matching `archetype_id` sorted deterministically by `dungeon_id`.
    pub fn dungeons_by_archetype(&self, archetype_id: u32) -> Vec<&DungeonTemplate> {
        let mut out: Vec<&DungeonTemplate> = self
            .dungeons
            .values()
            .filter(|d| d.archetype_id == Some(archetype_id))
            .collect();
        out.sort_by_key(|d| d.dungeon_id);
        out
    }

    /// Inserts or updates a star record in the in-memory `SdeRegistry` star index.
    pub fn insert_star(&mut self, star: StarInfo) {
        Arc::make_mut(&mut self.stars).insert(star.star_id, star);
    }

    /// Returns the sovereign NPC faction ID recorded on `sde_solar_systems` for `solar_system_id`.
    pub fn solar_system_faction(&self, solar_system_id: SolarSystemId) -> Option<u32> {
        self.solar_system_factions.get(&solar_system_id).copied()
    }

    /// Returns the SDE `security_class` string (e.g. `"B"`, `"G1"`) for `solar_system_id`.
    pub fn solar_system_security_class(&self, solar_system_id: SolarSystemId) -> Option<&str> {
        self.solar_system_security_classes
            .get(&solar_system_id)
            .map(String::as_str)
    }

    /// Returns `(type_id, name)` from `sde_stargates` for `stargate_id`.
    pub fn stargate_type_and_name(&self, stargate_id: i64) -> Option<(TypeId, &str)> {
        self.stargate_meta
            .get(&stargate_id)
            .map(|(tid, name)| (*tid, name.as_str()))
    }

    /// Returns the exact static `type_id -> count` map for an asteroid belt (`40,928` belts).
    pub fn belt_asteroid_counts(&self, belt_id: i64) -> Option<&HashMap<TypeId, u32>> {
        self.asteroid_counts_by_belt.get(&belt_id)
    }

    /// Returns the static sorted list of asteroid ore `type_id`s present in `solar_system_id`.
    pub fn system_asteroid_types(&self, solar_system_id: SolarSystemId) -> &[TypeId] {
        self.asteroid_types_by_system
            .get(&solar_system_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Resolves the canonical wreck `TypeId` for a destroyed ship, NPC, deployable, or structure:
    /// 1. When `race_override` is provided, checks `wrecks_by_group_and_race[(group_id, race)]` first.
    /// 2. Checks per-type `sde_types.wreck_type_id` (`self.wrecks`), preserving exact Tech II Elite
    ///    and Faction hull wrecks.
    /// 3. Falls back to `wrecks_by_group_and_race` using the hull's `race_id` (or faction race / `0`
    ///    unaligned group wreck), covering NPCs, POS modules, Sov structures, and deployables whose
    ///    `sde_types.wreck_type_id` column is `NULL`.
    pub fn resolve_wreck_type_id(
        &self,
        victim_type_id: TypeId,
        race_override: Option<u32>,
    ) -> Option<TypeId> {
        let inv = self.types.get(&victim_type_id);
        if let (Some(r), Some(t)) = (race_override.filter(|&r| r != 0), inv) {
            if let Some(&wid) = self
                .wrecks_by_group_and_race
                .get(&t.group_id)
                .and_then(|rm| rm.get(&r))
            {
                return Some(wid);
            }
        }
        if let Some(&wid) = self.wrecks.get(&victim_type_id) {
            return Some(wid);
        }
        let t = inv?;
        let race_map = self.wrecks_by_group_and_race.get(&t.group_id)?;
        let candidate_race = race_override
            .filter(|&r| r != 0)
            .or_else(|| t.race_id.filter(|&r| r != 0))
            .or_else(|| {
                match t.faction_id? {
                    500_001 => Some(1),
                    500_002 => Some(2),
                    500_003 | 500_007 | 500_016 => Some(4),
                    500_004 | 500_009 => Some(8),
                    500_010..=500_012 | 500_019 | 500_020 => Some(32),
                    500_014 => Some(128),
                    500_018 | 500_021 => Some(64),
                    500_026 => Some(135),
                    _ => None,
                }
            });
        if let Some(rid) = candidate_race {
            if let Some(&wid) = race_map.get(&rid) {
                return Some(wid);
            }
        }
        if let Some(&wid) = race_map.get(&0) {
            return Some(wid);
        }
        (race_map.len() == 1)
            .then(|| race_map.values().next().copied())
            .flatten()
    }

    /// Returns `(group_id, race_id)` from `wrecks.static` for a wreck `type_id`, if mapped.
    pub fn wreck_group_and_race(&self, wreck_type_id: TypeId) -> Option<(GroupId, u32)> {
        self.wreck_group_race_by_wreck_type
            .get(&wreck_type_id)
            .copied()
    }

    /// Selects `(salvage_type_id, quantity)` drops for `wreck_type_id` from the SDE-derived
    /// [`SalvageMaterialPools`] (`sde_types` groups `754` & `966` partitioned via `sde_blueprints`)
    /// and racial wreck mappings (`wrecks.static` + Dogma attribute `901` `accessDifficultyBonus`).
    ///
    /// DERIVED: EVE's server-side salvage loot RNG table is proprietary; we deterministically index
    /// into the authentic 19-item T1, 19-item T2, and 15-item Sleeper SDE pools by wreck tier and
    /// racial hull origin so Empire, Pirate, Rogue Drone, Tech II, and Sleeper wrecks yield
    /// lore-accurate SDE salvage materials without hardcoded item IDs.
    pub fn salvage_materials_for_wreck(
        &self,
        wreck_type_id: TypeId,
        scale_by_difficulty: bool,
    ) -> Vec<(TypeId, i32)> {
        let wreck_diff = self
            .types
            .get(&wreck_type_id)
            .and_then(|t| t.default_attributes.get(&901).copied())
            .unwrap_or(20.0);
        let race_id = self
            .wreck_group_and_race(wreck_type_id)
            .map(|(_, r)| r)
            .or_else(|| self.types.get(&wreck_type_id).and_then(|t| t.race_id))
            .unwrap_or(0);

        if (race_id == 64 || wreck_diff <= -15.0) && !self.salvage_pools.ancient.is_empty() {
            let pool = &self.salvage_pools.ancient;
            let n = pool.len();
            let i0 = (n * 2 / 3) % n;
            let i1 = (i0 + n - 1) % n;
            return if i0 == i1 {
                vec![(pool[i0], 2)]
            } else {
                vec![(pool[i0], 2), (pool[i1], 3)]
            };
        }

        if wreck_diff < 0.0 && !self.salvage_pools.t2_intact.is_empty() {
            let pool = &self.salvage_pools.t2_intact;
            let n = pool.len();
            let (s0, s1) = match race_id {
                1 => (0, 1),   // Caldari: Telemetry Processor, Intact Shield Emitter
                2 => (7, 14),  // Minmatar: Single-crystal Superalloy I-beam, Impetus Console
                4 => (9, 17),  // Amarr: Artificial Neural Network, Intact Armor Plates
                8 => (8, 9),   // Gallente: Drone Transceiver, Artificial Neural Network
                _ => (9, 15),  // Elite / Pirate / Unaligned: Artificial Neural Network, Capacitor Console
            };
            let i0 = s0 % n;
            let i1 = s1 % n;
            return if i0 == i1 {
                vec![(pool[i0], 2)]
            } else {
                vec![(pool[i0], 2), (pool[i1], 3)]
            };
        }

        let pool = &self.salvage_pools.t1_standard;
        if pool.is_empty() {
            return Vec::new();
        }
        let size_mult = if scale_by_difficulty && wreck_diff <= 10.0 {
            2
        } else {
            1
        };
        let n = pool.len();
        let (s0, s1, s2) = match race_id {
            1 => (0, 1, 12),  // Caldari: Scorched Telemetry, Shield Emitter, Burned Logic Circuit
            2 => (7, 5, 14),  // Minmatar: Alloyed Tritanium Bar, Smashed Trigger Unit, Thruster Console
            4 => (0, 17, 15), // Amarr: Scorched Telemetry, Armor Plates, Melted Capacitor Console
            8 => (8, 9, 17),  // Gallente: Broken Drone Transceiver, Damaged Neural Net, Armor Plates
            32 => (1, 7, 12), // Pirate: Shield Emitter, Alloyed Tritanium Bar, Burned Logic Circuit
            _ => (0, 7, 9),   // Rogue Drone / Unaligned: Scorched Telemetry, Alloyed Tritanium Bar, Damaged Neural Net
        };
        let mut out = Vec::with_capacity(3);
        for (slot, base_qty) in [(s0 % n, 4 * size_mult), (s1 % n, 2 * size_mult), (s2 % n, 3 * size_mult)] {
            let tid = pool[slot];
            if out.iter().all(|&(existing, _)| existing != tid) {
                out.push((tid, base_qty));
            }
        }
        out
    }

    /// Maps an EVE industry `activity_id` (`1, 3, 4, 5, 8, 9, 11`) to its canonical key in
    /// `industry_activity_modifier_sources.static`.
    pub fn industry_activity_key(&self, activity_id: u8) -> Option<&'static str> {
        let canonical = match activity_id {
            11 => 9u32,
            other => u32::from(other),
        };
        if !self.industry_activities.is_empty()
            && !self.industry_activities.contains_key(&canonical)
        {
            return None;
        }
        match canonical {
            1 => Some("manufacturing"),
            3 => Some("research_time"),
            4 => Some("research_material"),
            5 => Some("copying"),
            8 => Some("invention"),
            9 => Some("reaction"),
            _ => None,
        }
    }

    /// Evaluates whether `product_type_id` satisfies `filter_id` in
    /// `industry_activity_target_filters.static`.
    /// - `filter_id == None`: unfiltered activity modifier (e.g. Research/Copy/Invention rigs or
    ///   Upwell structure hulls) -> `true`.
    /// - `product_type_id == None`: facility-wide summary query without a target blueprint -> `true`.
    /// - Otherwise, checks `product_type`'s `category_id` and `group_id` against the SDE filter.
    pub fn industry_target_filter_matches(
        &self,
        filter_id: Option<u32>,
        product_type_id: Option<TypeId>,
    ) -> bool {
        let Some(fid) = filter_id else {
            return true;
        };
        let Some(prod_tid) = product_type_id else {
            return true;
        };
        let Some(filter) = self.industry_target_filters.get(&fid) else {
            return false;
        };
        let Some(prod) = self.types.get(&prod_tid) else {
            return false;
        };
        filter.category_ids.contains(&prod.category_id) || filter.group_ids.contains(&prod.group_id)
    }

    /// Resolves the source attribute value on `rig_type` (with optional `dynamic_attributes`
    /// override) that drives `modified_attribute_id` on the host structure via `sde_dogma_effects`.
    pub fn rig_dogma_source_attribute(
        &self,
        rig_type: &InvType,
        dynamic_attrs: Option<&HashMap<AttributeId, f64>>,
        modified_attribute_id: AttributeId,
    ) -> Option<f64> {
        let read_attr = |aid: AttributeId| -> Option<f64> {
            dynamic_attrs
                .and_then(|d| d.get(&aid).copied())
                .or_else(|| rig_type.default_attributes.get(&aid).copied())
        };
        // Direct attribute on the item itself (used by Upwell structure hulls 35825..47514).
        if let Some(v) = read_attr(modified_attribute_id) {
            return Some(v);
        }
        // Structure rigs map `modified_attribute_id` (e.g. `2546` medium-ship ME) to their own
        // `modifying_attribute_id` (e.g. `2594` `-2.0` / `-2.4`, or `2714` `-2.0` / `-2.4`) via
        // `sde_dogma_effects` modifiers on `domain == "structureID"`.
        for &eid in &rig_type.effect_ids {
            let Some(eff) = self.effects.get(&eid) else {
                continue;
            };
            for m in &eff.modifiers {
                if m.modified_attribute_id == modified_attribute_id && m.modifying_attribute_id != 0 {
                    if let Some(v) = read_attr(m.modifying_attribute_id) {
                        return Some(v);
                    }
                }
            }
        }
        None
    }

    /// Returns all [`IndustryAssemblyLineInfo`] entries supported by `installation_type_id`
    /// (such as a Standup service module or station type) for `activity_id`.
    pub fn installation_assembly_lines_for_activity(
        &self,
        installation_type_id: TypeId,
        activity_id: u32,
    ) -> Vec<&IndustryAssemblyLineInfo> {
        let Some(line_ids) = self.industry_installation_types.get(&installation_type_id) else {
            return Vec::new();
        };
        line_ids
            .iter()
            .filter_map(|id| self.industry_assembly_lines.get(id))
            .filter(|line| line.activity == activity_id)
            .collect()
    }

    /// Deterministically picks the lowest-key entry matching `pred` from an unordered map.
    ///
    /// Returns `None` if no entry satisfies `pred`. Results never depend on `HashMap` hash seed
    /// or iteration order (`#1540`).
    pub fn pick_lowest_entry<'a, K: Ord + Copy, V, S: std::hash::BuildHasher>(
        map: &'a HashMap<K, V, S>,
        mut pred: impl FnMut(&K, &V) -> bool,
    ) -> Option<(K, &'a V)> {
        let mut best: Option<(K, &'a V)> = None;
        for (k, v) in map {
            if !pred(k, v) {
                continue;
            }
            if best.is_none_or(|(best_k, _)| *k < best_k) {
                best = Some((*k, v));
            }
        }
        best
    }

    /// Returns all entries matching `pred` sorted in ascending key order (`#1540`).
    pub fn pick_lowest_entries_sorted<'a, K: Ord + Copy, V, S: std::hash::BuildHasher>(
        map: &'a HashMap<K, V, S>,
        mut pred: impl FnMut(&K, &V) -> bool,
    ) -> Vec<(K, &'a V)> {
        let mut out: Vec<(K, &'a V)> = map
            .iter()
            .filter(|(k, v)| pred(k, v))
            .map(|(k, v)| (*k, v))
            .collect();
        out.sort_by_key(|(k, _)| *k);
        out
    }

    /// Returns the lowest-ID [`InvType`] matching `pred`, independent of `HashMap` iteration order.
    pub fn lowest_matching_type(&self, mut pred: impl FnMut(&InvType) -> bool) -> Option<&InvType> {
        Self::pick_lowest_entry(&self.types, |_, t| pred(t)).map(|(_, t)| t)
    }

    /// Returns all [`InvType`] records matching `pred` sorted ascending by `type_id`.
    pub fn matching_types_sorted(&self, mut pred: impl FnMut(&InvType) -> bool) -> Vec<&InvType> {
        Self::pick_lowest_entries_sorted(&self.types, |_, t| pred(t))
            .into_iter()
            .map(|(_, t)| t)
            .collect()
    }

    /// Returns the lowest-ID [`StationInfo`] matching `pred`.
    pub fn lowest_matching_station(
        &self,
        mut pred: impl FnMut(&StationInfo) -> bool,
    ) -> Option<&StationInfo> {
        Self::pick_lowest_entry(&self.stations, |_, s| pred(s)).map(|(_, s)| s)
    }

    /// Returns the lowest-ID [`SolarSystem`] matching `pred`.
    pub fn lowest_matching_solar_system(
        &self,
        mut pred: impl FnMut(&SolarSystem) -> bool,
    ) -> Option<&SolarSystem> {
        Self::pick_lowest_entry(&self.solar_systems, |_, s| pred(s)).map(|(_, s)| s)
    }

    /// Returns the lowest-ID [`BlueprintInfo`] matching `pred`.
    pub fn lowest_matching_blueprint(
        &self,
        mut pred: impl FnMut(&BlueprintInfo) -> bool,
    ) -> Option<&BlueprintInfo> {
        Self::pick_lowest_entry(&self.blueprints, |_, b| pred(b)).map(|(_, b)| b)
    }

    /// Returns the lowest-ID [`AncestryInfo`] matching `pred`.
    pub fn lowest_matching_ancestry(
        &self,
        mut pred: impl FnMut(&AncestryInfo) -> bool,
    ) -> Option<&AncestryInfo> {
        Self::pick_lowest_entry(&self.ancestries, |_, a| pred(a)).map(|(_, a)| a)
    }

    /// Returns the lowest-ID [`SchoolInfo`] matching `pred`.
    pub fn lowest_matching_school(
        &self,
        mut pred: impl FnMut(&SchoolInfo) -> bool,
    ) -> Option<&SchoolInfo> {
        Self::pick_lowest_entry(&self.schools, |_, s| pred(s)).map(|(_, s)| s)
    }
}

pub mod cfsd_domain_loaders;
pub mod cfsd_flat_tables;
pub mod cfsd_nested_layouts;
pub mod cfsd_nested_layouts_ops;
pub mod cfsd_nested_tables;
pub mod sqlite_loader;
pub mod sqlite_loader_skins;
pub mod sqlite_queries;
pub mod belt_ores;
pub mod classification;
pub mod shared_map;
pub mod static_domain_loaders;
pub use cfsd_domain_loaders::*;
pub use cfsd_flat_tables::*;
pub use cfsd_nested_tables::*;
pub use shared_map::SharedMap;
pub use sqlite_queries::SdeCache;
pub use static_domain_loaders::*;
#[cfg(test)]
pub(crate) mod test_temp {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

    /// Returns a process- and thread-unique path under `std::env::temp_dir()`,
    /// combining `tag`, the current process ID, and a monotonic atomic counter
    /// so parallel test threads never collide on shared filenames.
    pub(crate) fn unique_temp_path(tag: &str, ext: &str) -> PathBuf {
        let seq = TEST_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = if ext.is_empty() {
            format!("evomu_{tag}_{pid}_{seq}")
        } else {
            format!("evomu_{tag}_{pid}_{seq}.{ext}")
        };
        std::env::temp_dir().join(file_name)
    }

    /// RAII guard for a unique temporary file that removes the file and any
    /// SQLite sidecar files (`-journal`, `-wal`, `-shm`) when dropped.
    pub(crate) struct TempTestFile {
        path: PathBuf,
    }

    impl TempTestFile {
        /// Allocates a unique temporary file path without creating the file on disk.
        pub(crate) fn new(tag: &str, ext: &str) -> Self {
            let path = unique_temp_path(tag, ext);
            let _ = std::fs::remove_file(&path);
            Self { path }
        }

        /// Allocates a unique temporary file and writes `bytes` to it.
        pub(crate) fn with_bytes(tag: &str, ext: &str, bytes: &[u8]) -> Self {
            let file = Self::new(tag, ext);
            std::fs::write(&file.path, bytes).expect("write temp test file");
            file
        }

        /// Returns the underlying temporary file path.
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl AsRef<Path> for TempTestFile {
        fn as_ref(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTestFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let s = self.path.to_string_lossy();
            for suffix in ["-journal", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{s}{suffix}"));
            }
        }
    }

    /// RAII guard for a unique temporary directory that creates the directory on
    /// construction and deletes its entire tree when dropped.
    pub(crate) struct TempTestDir {
        path: PathBuf,
    }

    impl TempTestDir {
        /// Allocates and creates a strictly unique temporary directory.
        pub(crate) fn new(tag: &str) -> Self {
            let path = unique_temp_path(tag, "");
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp test dir");
            Self { path }
        }

        /// Returns the underlying temporary directory path.
        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl AsRef<Path> for TempTestDir {
        fn as_ref(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_real_sde_sqlite_open_and_counts() {
        // parity: plan:D-2, plan:S-11, feat:serverops.static-data, sde:res:/staticdata/types.fsdbinary
        // 1. Missing database path must fail clearly with SdeError::MissingDatabase (D-2)
        let missing = SdeRegistry::open(test_temp::unique_temp_path("lib_missing_sde", "sqlite"));
        assert!(
            matches!(missing, Err(SdeError::MissingDatabase(_))),
            "Expected MissingDatabase error on missing path, got {missing:?}"
        );

        // Verify default_db_path() resolves to data/evomu_sde.sqlite when EVOMU_SDE_PATH is unset (D-2)
        if std::env::var("EVOMU_SDE_PATH")
            .map(|v| v.trim().is_empty())
            .unwrap_or(true)
        {
            assert!(
                SdeRegistry::default_db_path().ends_with("data/evomu_sde.sqlite"),
                "default_db_path() must resolve to data/evomu_sde.sqlite, got {:?}",
                SdeRegistry::default_db_path()
            );
        }

        // 2. Open the local full V24.01 SDE database (`data/evomu_sde.sqlite`) unconditionally
        // and fail loudly if missing (AGENTS.md & D-2)
        let full_path = SdeRegistry::default_db_path();
        let sde = SdeRegistry::open(&full_path).expect("data/evomu_sde.sqlite must open cleanly");
        assert_eq!(sde.resources.len(), 215);
        assert_eq!(sde.categories.len(), 48);
        assert_eq!(sde.groups.len(), 1633);
        assert_eq!(sde.types.len(), 53_925);
        assert_eq!(sde.dogma_attributes().len(), 2928);
        assert_eq!(sde.dogma_effects().len(), 3499);
        assert_eq!(sde.type_materials.len(), 9935);
        assert_eq!(sde.blueprints.len(), 5135);
        assert_eq!(sde.regions.len(), 114);
        assert_eq!(sde.constellations.len(), 1184);
        assert_eq!(sde.solar_systems.len(), 8490);
        assert!(sde.solar_systems.len() >= 5_000);
        assert_eq!(sde.stations.len(), 5211);
        assert_eq!(sde.stargates().len(), 13_982);
        assert_eq!(sde.celestial_count, 475_863);
        assert_eq!(sde.races.len(), 11);
        assert_eq!(sde.bloodlines.len(), 18);
        assert_eq!(sde.ancestries.len(), 43);
        assert_eq!(sde.schools.len(), 23);
        assert_eq!(sde.factions.len(), 27);
        assert_eq!(sde.npc_corporations.len(), 283);
        assert_eq!(sde.agents.len(), 10_972);
        assert_eq!(sde.market_groups.len(), 2125);
        assert_eq!(sde.planet_schematics.len(), 68);
        assert_eq!(sde.wormhole_types.len(), 132);
        assert_eq!(sde.npc_spawn_groups.len(), 405);
        assert_eq!(sde.fighter_abilities.len(), 36);
        assert_eq!(sde.dbuff_collections.len(), 373);
        assert_eq!(sde.dynamic_item_attributes.len(), 441);
        assert_eq!(sde.compressible_types.len(), 220);
        assert_eq!(sde.type_lists.len(), 477);
        assert_eq!(sde.dungeon_asteroids.values().map(|v| v.len()).sum::<usize>(), 3058);
        assert_eq!(sde.dungeon_gas_types.values().map(|v| v.len()).sum::<usize>(), 92);
        let skod = sde.dungeon_asteroids.get(&1347).expect("dungeon 1347 asteroid layout");
        assert!(skod.contains(&DungeonAsteroidEntry { room_id: 19522, type_id: 20, asteroid_count: 4 }));
        assert!(skod.contains(&DungeonAsteroidEntry { room_id: 19522, type_id: 1227, asteroid_count: 7 }));
        let tl334 = sde.type_lists.get(&334).expect("type list 334");
        assert!(tl334.contains(sde.get_type(1230).unwrap()));
        assert!(!tl334.contains(sde.get_type(11396).unwrap()));
        assert_eq!(sde.clone_grades.len(), 4);
        assert_eq!(sde.dungeons.len(), 5653);
        assert_eq!(sde.missions.len(), 2892);
        assert_eq!(sde.node_graphs.len(), 594);
        assert_eq!(sde.epic_arcs.len(), 21);
        assert!(!sde.variations_of(587).is_empty());
        assert_eq!(sde.group(25).unwrap().name, "Frigate");
        assert_eq!(sde.category(6).unwrap().name, "Ship");
        assert_eq!(sde.dogma_attribute(attr_ids::MAX_VELOCITY).unwrap().attribute_id, attr_ids::MAX_VELOCITY);
        assert_eq!(sde.dogma_effect(16).unwrap().effect_id, 16);
        assert_eq!(sde.blueprint(688).unwrap().product_type_id, 638);
        assert_eq!(sde.agent(3008416).unwrap().corporation_id, 1000002);
        assert_eq!(sde.planet_schematic(65).unwrap().schematic_id, 65);
        assert_eq!(sde.race(1).unwrap().corvette_type_id, Some(601));
        assert_eq!(sde.race(16).unwrap().corvette_type_id, None);
        assert_eq!(sde.bloodline(1).unwrap().race_id, 1);
        assert_eq!(sde.ancestry(1).unwrap().bloodline_id, 5);
        assert_eq!(sde.faction(500001).unwrap().name, "Caldari State");
        assert_eq!(sde.npc_corporation(1000035).unwrap().faction_id, Some(500001));

        // 3. Verify Rifter (587) attributes, 7 type metadata fields, and reprocessing materials on real SDE
        let rifter = sde.get_type(587).expect("Rifter type 587 must exist");
        assert_eq!(rifter.name, "Rifter");
        assert_eq!(rifter.default_attributes.get(&attr_ids::MAX_VELOCITY), Some(&365.0));
        assert_eq!(rifter.portion_size, 1);
        assert_eq!(rifter.description_id, Some(93841));
        assert_eq!(rifter.icon_id, None);
        assert_eq!(rifter.graphic_id, Some(46));
        assert_eq!(rifter.sound_id, Some(20078));
        assert_eq!(rifter.meta_group_id, Some(1));
        assert_eq!(rifter.meta_level, Some(0));
        assert_eq!(rifter.tech_level, Some(1));
        let rifter_info = sde.show_info_for_type(587).expect("Rifter show_info");
        assert_eq!(rifter_info.description_id, Some(93841));
        assert_eq!(rifter_info.graphic_id, Some(46));
        assert_eq!(rifter_info.sound_id, Some(20078));
        assert_eq!(rifter_info.meta_group_id, Some(1));
        assert_eq!(rifter_info.meta_level, Some(0));
        assert_eq!(rifter_info.tech_level, Some(1));
        assert_eq!(
            sde.type_materials_for(587),
            &[
                TypeMaterialEntry { material_type_id: 34, quantity: 13333 },
                TypeMaterialEntry { material_type_id: 35, quantity: 3333 },
                TypeMaterialEntry { material_type_id: 36, quantity: 1333 },
            ]
        );

        // 4. Verify Jita <-> Perimeter real gate pair (50001249 <-> 50002185) and O(1) station lookup (D-2)
        let jita = sde.solar_system(30000142).expect("Jita 30000142 must exist");
        assert_eq!(jita.name, "Jita");
        let jita_44 = sde.station(60003760).expect("Jita IV - Moon 4 Caldari Navy Assembly Plant (60003760) must exist");
        assert!(jita_44.has_clone_bay);
        assert_eq!(jita_44.solar_system_id, 30000142);
        assert_eq!(jita_44.constellation_id, 20000020);
        assert_eq!(jita_44.region_id, 10000002);
        assert_eq!(jita_44.operation_id, 14);
        assert_eq!(jita_44.reprocessing_efficiency, 0.5);
        assert_eq!(jita_44.reprocessing_stations_take, 0.05);
        assert!(!jita_44.is_conquerable);
        assert_eq!(jita_44.orbit_id, Some(40009087));
        assert_eq!(jita_44.owner_faction_id, Some(500001));
        assert_eq!(sde.station(60014839).unwrap().owner_faction_id, None);

        let jita_to_perim = sde.stargate(50001249).expect("Jita->Perimeter stargate 50001249 must exist");
        assert_eq!(jita_to_perim.from_solar_system_id, 30000142);
        assert_eq!(jita_to_perim.to_solar_system_id, 30000144);
        assert_eq!(jita_to_perim.destination_stargate_id, 50002185);

        let perim_to_jita = sde.stargate(50002185).expect("Perimeter->Jita stargate 50002185 must exist");
        assert_eq!(perim_to_jita.from_solar_system_id, 30000144);
        assert_eq!(perim_to_jita.to_solar_system_id, 30000142);
        assert_eq!(perim_to_jita.destination_stargate_id, 50001249);

        let jita_celestials = sde.celestials_in_system(30000142);
        assert_eq!(jita_celestials.len(), 49);
        assert_eq!(sde.celestials_in_system_slice(30000142).len(), 49);
        assert_eq!(sde.celestial_system_by_id.len(), 475_863);
        assert_eq!(sde.stars.len(), 8_089);
        let jita_star = sde.star(jita_celestials[0].celestial_id).expect("Jita star in sde.stars");
        assert_eq!(jita_star.solar_system_id, 30000142);
        assert_eq!(sde.celestial(jita_star.star_id).unwrap().solar_system_id, 30000142);
        assert_eq!(sde.career_goals.len(), 188);
        assert_eq!(sde.career_goal_definitions.len(), 188);
        assert_eq!(sde.achievements_static.len(), 68);
        assert_eq!(sde.achievement_events_static.len(), 131);
        assert_eq!(sde.achievement_category_labels.len(), 54);
        assert_eq!(sde.career_paths_static.len(), 4);
        assert_eq!(sde.contribution_methods.len(), 22);
        assert!(!sde.daily_goal_catalog.is_empty());
        assert_eq!(sde.industry_activities.len(), 6);
        assert_eq!(sde.industry_modifier_sources.len(), 220);
        assert_eq!(sde.industry_target_filters.len(), 18);
        assert_eq!(sde.industry_assembly_lines.len(), 146);
        assert_eq!(sde.industry_installation_types.len(), 102);
        assert_eq!(sde.wrecks_by_group_and_race.len(), 294);
        assert_eq!(sde.asteroid_counts_by_belt.len(), 40_928);
        assert_eq!(sde.asteroid_types_by_system.len(), 3_974);
        assert_eq!(sde.salvage_pools.t1_standard.len(), 19);
        assert_eq!(sde.salvage_pools.t2_intact.len(), 19);
        assert_eq!(sde.salvage_pools.ancient.len(), 15);

        // 5. Verify school -> race/corp mapping and all 12 starter schools (11..=22) (D-2, S-11)
        assert_eq!(sde.school(11).unwrap().race_id, 4);
        assert_eq!(sde.school(11).unwrap().corporation_id, 1000166);
        assert_eq!(sde.school(14).unwrap().race_id, 2);
        assert_eq!(sde.school(14).unwrap().corporation_id, 1000170);
        assert_eq!(sde.school(17).unwrap().race_id, 1);
        assert_eq!(sde.school(17).unwrap().corporation_id, 1000167);
        assert_eq!(sde.school(20).unwrap().race_id, 8);
        assert_eq!(sde.school(20).unwrap().corporation_id, 1000168);

        for sid in 11..=22 {
            let school = sde.school(sid).expect("Starter school 11..=22 must exist");
            assert!((30_000_001..30_005_500).contains(&school.solar_system_id));
            let st = sde.station(school.station_id).expect("School station must exist in sde.stations");
            assert_eq!(st.solar_system_id, school.solar_system_id);
        }

        // 6. Verify tracked data/sde_import_manifest.json table_counts match loaded sde (D-1, D-2)
        let manifest_path = std::env::var("CARGO_MANIFEST_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .join("data")
            .join("sde_import_manifest.json");
        let manifest_val: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&manifest_path).expect("read data/sde_import_manifest.json"),
        )
        .expect("parse data/sde_import_manifest.json");
        let tc = manifest_val.get("table_counts").expect("table_counts in sde_import_manifest.json");
        assert_eq!(tc["sde_resources"].as_u64(), Some(215));
        assert_eq!(tc["sde_categories"].as_u64(), Some(48));
        assert_eq!(tc["sde_groups"].as_u64(), Some(1633));
        assert_eq!(tc["sde_types"].as_u64(), Some(53_925));
        assert_eq!(tc["sde_dogma_attributes"].as_u64(), Some(2928));
        assert_eq!(tc["sde_dogma_effects"].as_u64(), Some(3499));
        assert_eq!(tc["sde_type_materials"].as_u64(), Some(9935));
        assert_eq!(tc["sde_blueprints"].as_u64(), Some(5135));
        assert_eq!(tc["sde_regions"].as_u64(), Some(114));
        assert_eq!(tc["sde_constellations"].as_u64(), Some(1184));
        assert_eq!(tc["sde_solar_systems"].as_u64(), Some(8490));
        assert_eq!(tc["sde_stargates"].as_u64(), Some(13_982));
        assert_eq!(tc["sde_jumps"].as_u64(), Some(6991));
        assert_eq!(tc["sde_stations"].as_u64(), Some(5211));
        assert_eq!(tc["sde_celestials"].as_u64(), Some(475_863));
        assert_eq!(tc["sde_races"].as_u64(), Some(11));
        assert_eq!(tc["sde_bloodlines"].as_u64(), Some(18));
        assert_eq!(tc["sde_ancestries"].as_u64(), Some(43));
        assert_eq!(tc["sde_schools"].as_u64(), Some(23));
        assert_eq!(tc["sde_factions"].as_u64(), Some(27));
        assert_eq!(tc["sde_npc_corporations"].as_u64(), Some(283));
        assert_eq!(tc["sde_agents"].as_u64(), Some(10_972));
        assert_eq!(tc["sde_market_groups"].as_u64(), Some(2125));
        assert_eq!(tc["sde_dungeons"].as_u64(), Some(5653));
        assert_eq!(tc["sde_missions"].as_u64(), Some(2892));
        assert_eq!(tc["sde_node_graphs"].as_u64(), Some(594));

        // 7. Directly open and decode raw client res:/staticdata/types.fsdbinary and verify all 53,925 records
        let types_res = sde
            .resources
            .get("res:/staticdata/types.fsdbinary")
            .expect("types.fsdbinary must be indexed in sde_resources");
        assert_eq!(types_res.md5, "3238db13e1322ae90344d927e7f62c92");
        assert_eq!(types_res.byte_size, 9_278_984);
        assert_eq!(types_res.record_count, 53_925);
        let (raw_len, raw_types) = sde.load_raw_types_fsdbinary().expect("open raw client types.fsdbinary");
        assert_eq!(raw_len as u64, types_res.byte_size);
        assert_eq!(raw_types.len(), 53_925);
        for (&tid, rt) in &raw_types {
            let inv = sde.get_type(tid).expect("raw types.fsdbinary record in sde.types");
            assert_eq!(inv.group_id, rt.group_id);
            assert_eq!(inv.base_price, rt.base_price);
            assert_eq!(inv.mass, rt.mass);
            assert_eq!(inv.volume, rt.volume);
            assert_eq!(inv.capacity, rt.capacity);
            assert_eq!(inv.description_id, rt.description_id);
            assert_eq!(inv.icon_id, rt.icon_id);
            assert_eq!(inv.graphic_id, rt.graphic_id);
            assert_eq!(inv.sound_id, rt.sound_id);
            assert_eq!(inv.meta_group_id, rt.meta_group_id);
            assert_eq!(inv.meta_level, rt.meta_level);
            assert_eq!(inv.tech_level, rt.tech_level);
        }
        assert_eq!(raw_types[&34].icon_id, Some(22));
        assert_eq!(raw_types[&587].graphic_id, Some(46));
        assert_eq!(raw_types[&638].graphic_id, Some(43));
        assert_eq!(raw_types[&2410].meta_group_id, Some(2));
        assert_eq!(raw_types[&2410].meta_level, Some(5));
        assert_eq!(raw_types[&2410].tech_level, Some(2));

        eve_testkit::attest(&[
            "plan:D-2",
            "plan:S-11",
            "feat:serverops.static-data",
            "sde:res:/staticdata/types.fsdbinary",
        ]);
    }

    #[test]
    fn test_cfsd_layout_constructors_json_parse_and_paths() {
        let _ = crate::cfsd_nested_layouts::a(
            "lvl",
            0,
            crate::cfsd_nested_tables::CfsdType::U32,
            1,
        );
        let o = crate::cfsd_nested_layouts::obj(8, None, &[]);
        let _ = crate::cfsd_nested_layouts::rec(
            "res:/staticdata/test.fsdbinary",
            crate::cfsd_nested_tables::CfsdType::U32,
            o,
            false,
        );
        let parsed: Vec<u32> =
            crate::sqlite_loader_skins::parse_json_col(1, "[10, 20]").unwrap();
        assert_eq!(parsed, vec![10, 20]);
        assert!(crate::sqlite_loader_skins::parse_json_col::<Vec<u32>>(2, "{bad").is_err());
        let _ = SdeRegistry::default_db_path();
        let sde = SdeCache::new().canonical_shared();
        assert!(sde.load_cfsd_table("res:/missing_flat_table.fsdbinary").is_err());
        assert!(sde.load_cfsd_nested("res:/missing_nested_table.fsdbinary").is_err());
        let lowest_ship = sde
            .lowest_matching_type(|t| t.published && t.category_id == 6 && t.group_id == 25)
            .expect("published frigate type");
        let sorted_ships = sde.matching_types_sorted(|t| t.published && t.category_id == 6 && t.group_id == 25);
        assert_eq!(lowest_ship.type_id, sorted_ships[0].type_id);
        assert!(sorted_ships.windows(2).all(|w| w[0].type_id < w[1].type_id));
        assert!(sde.lowest_matching_station(|st| st.solar_system_id == 30_000_142).is_some());
        assert!(sde.lowest_matching_solar_system(|sys| !sys.stations.is_empty()).is_some());
        assert!(sde.lowest_matching_blueprint(|bp| !bp.materials.is_empty()).is_some());
        assert!(sde.lowest_matching_school(|sc| sc.race_id == 1).is_some());
    }

    #[test]
    fn test_deterministic_lowest_id_picks_invariant_across_hash_seeds() {
        // Construct separate HashMaps (each with its own RandomState seed) and reversed insertion order.
        let mut forward: HashMap<u32, u32> = HashMap::new();
        let mut reverse: HashMap<u32, u32> = HashMap::new();
        let entries: Vec<(u32, u32)> = (100..250).map(|id| (id, id % 7)).collect();
        for &(id, tag) in &entries {
            forward.insert(id, tag);
        }
        for &(id, tag) in entries.iter().rev() {
            reverse.insert(id, tag);
        }

        for target_tag in 0..7_u32 {
            let expected = entries.iter().find(|&&(_, tag)| tag == target_tag).unwrap().0;
            for trial in 0..16_usize {
                let mut reseeded: HashMap<u32, u32> = HashMap::new();
                for &(id, tag) in entries.iter().skip(trial).chain(entries.iter().take(trial)) {
                    reseeded.insert(id, tag);
                }
                let picked_f = SdeRegistry::pick_lowest_entry(&forward, |_, &t| t == target_tag);
                let picked_r = SdeRegistry::pick_lowest_entry(&reverse, |_, &t| t == target_tag);
                let picked_s = SdeRegistry::pick_lowest_entry(&reseeded, |_, &t| t == target_tag);
                assert_eq!(picked_f.map(|(k, _)| k), Some(expected));
                assert_eq!(picked_r.map(|(k, _)| k), Some(expected));
                assert_eq!(picked_s.map(|(k, _)| k), Some(expected));
            }
            let sorted_f: Vec<u32> =
                SdeRegistry::pick_lowest_entries_sorted(&forward, |_, &t| t == target_tag)
                    .into_iter()
                    .map(|(k, _)| k)
                    .collect();
            let sorted_r: Vec<u32> =
                SdeRegistry::pick_lowest_entries_sorted(&reverse, |_, &t| t == target_tag)
                    .into_iter()
                    .map(|(k, _)| k)
                    .collect();
            assert_eq!(sorted_f, sorted_r);
            assert!(sorted_f.windows(2).all(|w| w[0] < w[1]));
        }

        assert!(SdeRegistry::pick_lowest_entry(&forward, |_, &t| t == 99).is_none());
    }

    #[test]
    fn derived_caches_are_isolated_across_registries_and_reset_on_clone() {
        struct CacheTag(u64);

        let mut sde_a = SdeRegistry::default();
        sde_a.types.insert(
            1,
            InvType {
                type_id: 1,
                group_id: 1,
                category_id: 1,
                name: "Alpha".to_string(),
                mass: 1.0,
                volume: 1.0,
                capacity: 0.0,
                radius: 1.0,
                base_price: 10.0,
                published: true,
                portion_size: 1,
                market_group_id: None,
                race_id: None,
                faction_id: None,
                variation_parent_type_id: None,
                description_id: None,
                icon_id: None,
                graphic_id: None,
                sound_id: None,
                meta_group_id: None,
                meta_level: None,
                tech_level: None,
                default_effect_id: None,
                description: String::new(),
                effect_ids: Vec::new(),
                default_attributes: HashMap::new(),
            },
        );
        let mut sde_b = SdeRegistry::default();
        sde_b.types.insert(
            2,
            InvType {
                type_id: 2,
                name: "Beta".to_string(),
                ..sde_a.types[&1].clone()
            },
        );

        let val_a1 = sde_a.get_or_init_derived(|| CacheTag(sde_a.types.keys().copied().sum::<u32>() as u64));
        let val_a2 = sde_a.get_or_init_derived(|| CacheTag(999));
        assert!(Arc::ptr_eq(&val_a1, &val_a2));
        assert_eq!(val_a1.0, 1);

        let val_b = sde_b.get_or_init_derived(|| CacheTag(sde_b.types.keys().copied().sum::<u32>() as u64));
        assert!(!Arc::ptr_eq(&val_a1, &val_b));
        assert_eq!(val_b.0, 2);

        // `try_get_or_init_derived` must not cache `None`.
        struct OptionalTag(u32);
        assert!(sde_a.try_get_or_init_derived::<OptionalTag>(|| None).is_none());
        let opt_val = sde_a
            .try_get_or_init_derived(|| Some(OptionalTag(42)))
            .expect("caches subsequent Some");
        assert_eq!(opt_val.0, 42);

        // Cloning an `SdeRegistry` must start with empty derived caches.
        let mut cloned = sde_a.clone();
        cloned.types.clear();
        let val_cloned = cloned.get_or_init_derived(|| CacheTag(777));
        assert_eq!(val_cloned.0, 777);
        assert_eq!(sde_a.get_or_init_derived(|| CacheTag(999)).0, 1);

        // Runtime hooks survive cloning (`Arc::make_mut`) while later registrations remain isolated.
        struct HookVal(u32);
        assert!(sde_a.get_runtime_hook::<HookVal>().is_none());
        sde_a.set_runtime_hook(HookVal(12));
        let mut cloned_with_hook = sde_a.clone();
        cloned_with_hook.types.clear();
        assert_eq!(cloned_with_hook.get_runtime_hook::<HookVal>().unwrap().0, 12);
        struct ChildOnlyHook(u32);
        cloned_with_hook.set_runtime_hook(ChildOnlyHook(99));
        assert_eq!(cloned_with_hook.get_runtime_hook::<ChildOnlyHook>().unwrap().0, 99);
        assert!(sde_a.get_runtime_hook::<ChildOnlyHook>().is_none());
    }
}

#[cfg(test)] mod sde_lib_extra_tests;
#[cfg(test)] mod sde_deep_extra_unit_tests;
#[cfg(test)] mod sde_cov_unit_tests;
#[cfg(test)] mod classification_tests;
#[cfg(test)]
mod cfsd_and_fsd_reader_edge_tests;


