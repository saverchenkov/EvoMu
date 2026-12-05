//! Canonical SDE-driven entity, location, system, slot, and NPC classifications (`#1544`).
//!
//! Centralizes classification rules that were previously duplicated across `eve-server` as ad-hoc
//! literal ID comparisons, range checks, and hardcoded group sets. All dynamic group sets live
//! inside [`SdeGroupSets`] and are cached per-[`SdeRegistry`] instance via
//! [`SdeRegistry::group_sets`]; this module defines zero process-global mutable or lazy state.

#![forbid(unsafe_code)]

use crate::{attr_ids, CategoryId, EffectId, GroupId, InvType, SdeRegistry, SolarSystemId, TypeId};
use std::collections::{HashMap, HashSet};

/// Well-known EVE V24.01 `invCategories` primary keys (`#1544`).
pub mod cat_ids {
    use crate::CategoryId;

    pub const SYSTEM: CategoryId = 0;
    pub const OWNER: CategoryId = 1;
    pub const CELESTIAL: CategoryId = 2;
    pub const STATION: CategoryId = 3;
    pub const MATERIAL: CategoryId = 4;
    pub const ACCESSORIES: CategoryId = 5;
    pub const SHIP: CategoryId = 6;
    pub const MODULE: CategoryId = 7;
    pub const CHARGE: CategoryId = 8;
    pub const BLUEPRINT: CategoryId = 9;
    pub const TRADING: CategoryId = 10;
    pub const ENTITY: CategoryId = 11;
    pub const BONUS: CategoryId = 14;
    pub const SKILL: CategoryId = 16;
    pub const COMMODITY: CategoryId = 17;
    pub const DRONE: CategoryId = 18;
    pub const IMPLANT: CategoryId = 20;
    pub const DEPLOYABLE: CategoryId = 22;
    pub const STARBASE: CategoryId = 23;
    pub const REACTION: CategoryId = 24;
    pub const ASTEROID: CategoryId = 25;
    pub const WORLD_SPACE: CategoryId = 26;
    pub const ABSTRACT: CategoryId = 29;
    pub const APPAREL: CategoryId = 30;
    pub const SUBSYSTEM: CategoryId = 32;
    pub const ANCIENT_RELICS: CategoryId = 34;
    pub const DECRYPTORS: CategoryId = 35;
    pub const INFRASTRUCTURE_UPGRADES: CategoryId = 39;
    pub const SOVEREIGNTY_STRUCTURES: CategoryId = 40;
    pub const PLANETARY_INDUSTRY: CategoryId = 41;
    pub const PLANETARY_RESOURCES: CategoryId = 42;
    pub const PLANETARY_COMMODITIES: CategoryId = 43;
    pub const ORBITALS: CategoryId = 46;
    pub const PLACEABLES: CategoryId = 49;
    pub const EFFECTS: CategoryId = 53;
    pub const LIGHTS: CategoryId = 54;
    pub const CELLS: CategoryId = 59;
    pub const SPECIAL_EDITION_ASSETS: CategoryId = 63;
    pub const STRUCTURE: CategoryId = 65;
    pub const STRUCTURE_MODULE: CategoryId = 66;
    pub const FIGHTER: CategoryId = 87;
    pub const SKINS: CategoryId = 91;
    pub const EXPERT_SYSTEMS: CategoryId = 2100;
    pub const MINING: CategoryId = 2107;
    pub const PERSONALIZATION: CategoryId = 2118;
    pub const COLONY_RESOURCES: CategoryId = 2143;
    pub const QA_AND_DEV_GROUPS: CategoryId = 2152;
    pub const INFANTRY: CategoryId = 350_001;

    /// Exhaustive slice of all 48 V24.01 `sde_categories` category IDs (`#1544`).
    pub const ALL: &[CategoryId] = &[
        SYSTEM,
        OWNER,
        CELESTIAL,
        STATION,
        MATERIAL,
        ACCESSORIES,
        SHIP,
        MODULE,
        CHARGE,
        BLUEPRINT,
        TRADING,
        ENTITY,
        BONUS,
        SKILL,
        COMMODITY,
        DRONE,
        IMPLANT,
        DEPLOYABLE,
        STARBASE,
        REACTION,
        ASTEROID,
        WORLD_SPACE,
        ABSTRACT,
        APPAREL,
        SUBSYSTEM,
        ANCIENT_RELICS,
        DECRYPTORS,
        INFRASTRUCTURE_UPGRADES,
        SOVEREIGNTY_STRUCTURES,
        PLANETARY_INDUSTRY,
        PLANETARY_RESOURCES,
        PLANETARY_COMMODITIES,
        ORBITALS,
        PLACEABLES,
        EFFECTS,
        LIGHTS,
        CELLS,
        SPECIAL_EDITION_ASSETS,
        STRUCTURE,
        STRUCTURE_MODULE,
        FIGHTER,
        SKINS,
        EXPERT_SYSTEMS,
        MINING,
        PERSONALIZATION,
        COLONY_RESOURCES,
        QA_AND_DEV_GROUPS,
        INFANTRY,
    ];
}

/// Well-known EVE V24.01 `invGroups` primary keys (`#1544`).
pub mod group_ids {
    use crate::GroupId;

    pub const SUN: GroupId = 6;
    pub const PLANET: GroupId = 7;
    pub const MOON: GroupId = 8;
    pub const ASTEROID_BELT: GroupId = 9;
    pub const BATTLESHIP: GroupId = 27;
    pub const TITAN: GroupId = 30;
    pub const SCIENCE: GroupId = 270;
    pub const CLOAKING_DEVICE: GroupId = 330;
    pub const DATACORES: GroupId = 333;
    pub const COMBAT_BATTLECRUISER: GroupId = 419;
    pub const SCANNER_PROBE: GroupId = 479;
    pub const SCAN_PROBE_LAUNCHER: GroupId = 481;
    pub const DREADNOUGHT: GroupId = 485;
    pub const CARRIER: GroupId = 547;
    pub const SUPERCARRIER: GroupId = 659;
    pub const BLACK_OPS: GroupId = 898;
    pub const MARAUDER: GroupId = 900;
    pub const DRIFTER_REINFORCEMENTS: GroupId = 1956;
    pub const WARP_VECTOR_DATA: GroupId = 4599;
}

/// Maximum hull mass (kg) permitted through Anomic / Burner acceleration gates.
pub const ANOMIC_BURNER_MAX_MASS_KG: f64 = 50_000_000.0;

/// Returns `true` when `group_id` is excluded from Anomic / Burner acceleration gates.
pub const fn is_anomic_burner_restricted_ship_group(group_id: GroupId) -> bool {
    matches!(
        group_id,
        group_ids::BATTLESHIP
            | group_ids::TITAN
            | group_ids::COMBAT_BATTLECRUISER
            | group_ids::DREADNOUGHT
            | group_ids::CARRIER
            | group_ids::SUPERCARRIER
            | group_ids::BLACK_OPS
            | group_ids::MARAUDER
    )
}

/// Returns `true` when a ship of `group_id` and `mass_kg` cannot enter an Anomic / Burner gate.
pub fn is_anomic_burner_restricted_ship(group_id: GroupId, mass_kg: f64) -> bool {
    is_anomic_burner_restricted_ship_group(group_id) || mass_kg >= ANOMIC_BURNER_MAX_MASS_KG
}

pub const POCHVEN_REGION_ID: u32 = 10_000_070;
pub const SOLAR_SYSTEM_ID_MIN: SolarSystemId = 30_000_000;
pub const ZARZAKH_SYSTEM_ID: SolarSystemId = 30_100_000;
pub const ABYSSAL_SYSTEM_ID_RANGE: std::ops::RangeInclusive<SolarSystemId> =
    32_000_000..=32_999_999;
pub const STATION_ID_MIN: i64 = 60_000_000;
const HIGHSEC_MIN_SECURITY: f64 = 0.45;
const STRUCTURE_ID_MIN: i64 = 1_000_000_000_000;

/// Well-known EVE Online static type IDs (`invTypes`) shared across services.
pub mod type_ids {
    use crate::TypeId;

    pub const OFFICE: TypeId = 27;
    pub const ASSET_SAFETY_WRAP: TypeId = 60;
    pub const CAPSULE: TypeId = 670;
    pub const PLASTIC_WRAP: TypeId = 3468;
    pub const SOVEREIGNTY_HUB: TypeId = 32_458;
    pub const CAPSULE_AURORAL: TypeId = 33328;

    /// Returns `true` when `type_id` is a standard or Auroral pod capsule.
    pub const fn is_capsule(type_id: TypeId) -> bool {
        matches!(type_id, CAPSULE | CAPSULE_AURORAL)
    }
}

/// Classification of an EVE owner/entity identifier (`eveowners` / CCP ID allocation ranges).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OwnerKind {
    Unknown,
    Faction,
    NpcCorporation,
    PlayerCorporation,
    Alliance,
    Character,
}

impl OwnerKind {
    /// Returns `true` for either NPC or player corporations.
    pub const fn is_corporation(self) -> bool {
        matches!(self, Self::NpcCorporation | Self::PlayerCorporation)
    }

    /// Returns `true` for player-created organizations or characters.
    pub const fn is_player_entity(self) -> bool {
        matches!(
            self,
            Self::PlayerCorporation | Self::Alliance | Self::Character
        )
    }
}

/// Returns `true` when `id` falls within CCP's static NPC corporation ID range
/// (`1_000_000..2_000_000`).
///
/// Prefer [`is_npc_corporation`] or [`classify_owner`] whenever an [`SdeRegistry`] is available so
/// custom `sde.npc_corporations` entries are honored; use this helper only in genuinely SDE-less
/// validation contexts.
pub const fn is_npc_corp_id_range(id: i64) -> bool {
    matches!(id, 1_000_000..=1_999_999)
}

/// Returns `true` when `id` falls within CCP's player corporation ID ranges
/// (`2_000_000..3_000_000` or `98_000_000..99_000_000`).
///
/// Prefer [`is_player_corporation`] or [`classify_owner`] whenever an [`SdeRegistry`] is
/// available; use this helper only in genuinely SDE-less validation contexts.
pub const fn is_player_corp_id_range(id: i64) -> bool {
    matches!(id, 2_000_000..=2_999_999 | 98_000_000..=98_999_999)
}

/// Classifies an owner ID against SDE tables (`factions`, `npc_factions`, `npc_corporations`,
/// `agents`) and canonical CCP ID ranges.
///
/// Non-positive IDs map to [`OwnerKind::Unknown`]. Consults live SDE tables before falling back
/// to numeric CCP ranges so custom or synthetic SDE entries take precedence.
pub fn classify_owner(sde: &SdeRegistry, owner_id: i64) -> OwnerKind {
    if owner_id <= 0 {
        return OwnerKind::Unknown;
    }

    if let Ok(faction_id) = u32::try_from(owner_id) {
        if sde.factions.contains_key(&faction_id)
            || sde.npc_factions.contains_key(&faction_id)
            || (500_000..=599_999).contains(&faction_id)
        {
            return OwnerKind::Faction;
        }
    }

    if sde.npc_corporations.contains_key(&owner_id) || is_npc_corp_id_range(owner_id) {
        return OwnerKind::NpcCorporation;
    }

    if sde.agents.contains_key(&owner_id) || (3_000_000..4_000_000).contains(&owner_id) {
        return OwnerKind::Character;
    }

    if (90_000_000..98_000_000).contains(&owner_id)
        || (2_100_000_000..=i64::from(i32::MAX)).contains(&owner_id)
    {
        return OwnerKind::Character;
    }

    if is_player_corp_id_range(owner_id) {
        return OwnerKind::PlayerCorporation;
    }

    if (99_000_000..100_000_000).contains(&owner_id) {
        return OwnerKind::Alliance;
    }

    OwnerKind::Unknown
}

/// Returns `true` when `corp_id` represents an NPC or sentinel corporation (`<= 0`, CCP NPC
/// range `1_000_000..2_000_000`, or present in `sde.npc_corporations`).
///
/// Semantics intentionally match `eve_db::corp_actor::is_npc_corporation` verbatim, including
/// treating sentinel non-positive IDs (`<= 0`) as non-player corporations.
pub fn is_npc_corporation(sde: &SdeRegistry, corp_id: i64) -> bool {
    corp_id <= 0
        || is_npc_corp_id_range(corp_id)
        || sde.npc_corporations.contains_key(&corp_id)
}

/// Returns `true` when `owner_id` classifies as a player corporation.
pub fn is_player_corporation(sde: &SdeRegistry, owner_id: i64) -> bool {
    classify_owner(sde, owner_id) == OwnerKind::PlayerCorporation
}

/// Returns `true` when `owner_id` classifies as an NPC faction.
pub fn is_faction(sde: &SdeRegistry, owner_id: i64) -> bool {
    classify_owner(sde, owner_id) == OwnerKind::Faction
}

/// Returns `true` when `owner_id` classifies as a player alliance.
pub fn is_alliance(sde: &SdeRegistry, owner_id: i64) -> bool {
    classify_owner(sde, owner_id) == OwnerKind::Alliance
}

/// Returns `true` when `owner_id` classifies as a character (player or NPC agent).
pub fn is_character(sde: &SdeRegistry, owner_id: i64) -> bool {
    classify_owner(sde, owner_id) == OwnerKind::Character
}

/// Classification of an EVE inventory/space `location_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LocationKind {
    Invalid,
    SolarSystem,
    Station,
    Structure,
    OtherItem,
}

/// Classifies `location_id` into invalid, NPC/outpost station, solar system, Upwell structure
/// (`>= 1_000_000_000_000`), or other item/celestial location.
pub fn classify_location(sde: &SdeRegistry, location_id: i64) -> LocationKind {
    if location_id <= 0 {
        return LocationKind::Invalid;
    }
    if is_station_id(sde, location_id) {
        return LocationKind::Station;
    }
    if is_solar_system_id(sde, location_id) {
        return LocationKind::SolarSystem;
    }
    if is_structure_id(location_id) {
        return LocationKind::Structure;
    }
    LocationKind::OtherItem
}

/// Returns `true` when `location_id` falls within CCP's static NPC station ID range
/// (`60_000_000..64_000_000`), strictly excluding conquerable outpost IDs (`64_000_000..70_000_000`).
///
/// Prefer [`is_station_id`] whenever an [`SdeRegistry`] is available and conquerable outposts or
/// custom SDE stations should be accepted; use this helper when preserving the narrower NPC-station
/// bound or in genuinely SDE-less validation contexts.
pub const fn is_npc_station_id_range(location_id: i64) -> bool {
    matches!(location_id, 60_000_000..=63_999_999)
}

/// Returns `true` when `location_id` falls within CCP's solar system ID range
/// (`30_000_000..40_000_000`).
///
/// Prefer [`is_solar_system_id`] whenever an [`SdeRegistry`] is available; use this helper only in
/// genuinely SDE-less validation contexts.
pub const fn is_solar_system_id_range(location_id: i64) -> bool {
    matches!(location_id, 30_000_000..=39_999_999)
}

/// Returns `true` when `location_id` falls within CCP's known, wormhole, or abyssal solar system
/// ranges (`30_000_000..33_000_000`), excluding Void/Sentinel systems (`>= 33_000_000`).
pub const fn is_non_void_solar_system_id_range(location_id: i64) -> bool {
    matches!(location_id, 30_000_000..=32_999_999)
}

/// Returns `true` when `solar_system_id` falls within CCP's J-space wormhole system ID range
/// (`31_000_000..32_000_000`).
///
/// Prefer [`is_wormhole_system`] or [`classify_system`] whenever an [`SdeRegistry`] is available;
/// use this helper only in genuinely SDE-less validation contexts.
pub const fn is_wormhole_system_id_range(solar_system_id: SolarSystemId) -> bool {
    matches!(solar_system_id, 31_000_000..=31_999_999)
}

/// Returns `true` when `solar_system_id` falls within CCP's Abyssal Deadspace system ID range
/// (`32_000_000..33_000_000`).
///
/// Prefer [`is_abyssal_system`] or [`classify_system`] whenever an [`SdeRegistry`] is available;
/// use this helper only in genuinely SDE-less validation contexts.
pub const fn is_abyssal_system_id_range(solar_system_id: SolarSystemId) -> bool {
    matches!(solar_system_id, 32_000_000..=32_999_999)
}

/// Returns `true` when `solar_system_id` is in CCP's non-K-space / unknown-space ID block
/// (`>= 31_000_000`, covering J-space wormholes, Abyssal Deadspace, and Void systems).
pub const fn is_unknown_space_system_id_range(solar_system_id: SolarSystemId) -> bool {
    solar_system_id >= 31_000_000
}

/// Returns `true` if `location_id` is an NPC station or conquerable outpost (`60_000_000..70_000_000`
/// or present in `sde.stations`).
pub fn is_station_id(sde: &SdeRegistry, location_id: i64) -> bool {
    location_id > 0
        && (sde.stations.contains_key(&location_id)
            || (60_000_000..70_000_000).contains(&location_id))
}

/// Returns `true` if `location_id` is in the dynamic Upwell structure / 64-bit entity ID range
/// (`>= 1_000_000_000_000`).
pub const fn is_structure_id(location_id: i64) -> bool {
    location_id >= STRUCTURE_ID_MIN
}

/// Returns `true` if `location_id` is a solar system ID (present in `sde.solar_systems` or within
/// CCP's solar system range `30_000_000..40_000_000`).
pub fn is_solar_system_id(sde: &SdeRegistry, location_id: i64) -> bool {
    let Ok(system_id) = u32::try_from(location_id) else {
        return false;
    };
    sde.solar_systems.contains_key(&system_id) || is_solar_system_id_range(location_id)
}

/// Spatial region and security classification of a solar system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SystemClass {
    HighSec,
    LowSec,
    NullSec,
    Wormhole(u8),
    Pochven,
    Abyssal,
    Void,
    Zarzakh,
    Special,
}

impl SystemClass {
    pub const fn is_high_sec(self) -> bool {
        matches!(self, Self::HighSec)
    }

    pub const fn is_low_sec(self) -> bool {
        matches!(self, Self::LowSec)
    }

    pub const fn is_null_sec(self) -> bool {
        matches!(self, Self::NullSec)
    }

    pub const fn is_wormhole(self) -> bool {
        matches!(self, Self::Wormhole(_))
    }

    pub const fn wormhole_class(self) -> Option<u8> {
        match self {
            Self::Wormhole(wh) => Some(wh),
            _ => None,
        }
    }

    pub const fn is_pochven(self) -> bool {
        matches!(self, Self::Pochven)
    }

    pub const fn is_abyssal(self) -> bool {
        matches!(self, Self::Abyssal)
    }

    pub const fn is_void(self) -> bool {
        matches!(self, Self::Void)
    }

    pub const fn is_zarzakh(self) -> bool {
        matches!(self, Self::Zarzakh)
    }

    /// Returns `true` for standard known-space security bands (HighSec, LowSec, NullSec).
    pub const fn is_kspace(self) -> bool {
        matches!(self, Self::HighSec | Self::LowSec | Self::NullSec)
    }
}

/// Classifies `solar_system_id` using SDE solar system, constellation, and region metadata with
/// deterministic ID-range fallbacks for systems absent from sparse test fixtures.
///
/// Ordering check note: Void (`34_000_000..37_000_000`, `V-001..V-200` & `GPMS-01`) is checked
/// before `wormhole_class_id` `19..=23` because V24 SDE assigns `wormhole_class_id = 19` to
/// `V-001..V-200` and `7` to `GPMS-01`.
pub fn classify_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> SystemClass {
    if solar_system_id == ZARZAKH_SYSTEM_ID {
        return SystemClass::Zarzakh;
    }
    if (34_000_000..37_000_000).contains(&solar_system_id) {
        return SystemClass::Void;
    }

    if let Some(sys) = sde.solar_systems.get(&solar_system_id) {
        let effective_wh = sys
            .wormhole_class_id
            .or_else(|| {
                sde.constellations
                    .get(&sys.constellation_id)
                    .and_then(|c| c.wormhole_class_id)
            })
            .or_else(|| {
                sde.regions
                    .get(&sys.region_id)
                    .and_then(|r| r.wormhole_class_id)
            });

        if sys.region_id == POCHVEN_REGION_ID || effective_wh == Some(25) {
            return SystemClass::Pochven;
        }
        if matches!(effective_wh, Some(19..=23))
            || is_abyssal_system_id_range(solar_system_id)
        {
            return SystemClass::Abyssal;
        }
        if let Some(wh @ (1..=6 | 12..=18)) = effective_wh {
            return SystemClass::Wormhole(wh as u8);
        }
        if is_wormhole_system_id_range(solar_system_id) {
            let class_num = effective_wh
                .and_then(|v| u8::try_from(v).ok())
                .filter(|&v| v > 0)
                .unwrap_or(1);
            return SystemClass::Wormhole(class_num);
        }
        if matches!(effective_wh, Some(10 | 11)) {
            return SystemClass::Special;
        }
        if sys.security_status >= HIGHSEC_MIN_SECURITY {
            return SystemClass::HighSec;
        }
        if sys.security_status > 0.0 {
            return SystemClass::LowSec;
        }
        return SystemClass::NullSec;
    }

    if is_abyssal_system_id_range(solar_system_id) {
        return SystemClass::Abyssal;
    }
    if is_wormhole_system_id_range(solar_system_id) {
        return SystemClass::Wormhole(1);
    }
    if (30_000_000..31_000_000).contains(&solar_system_id) {
        return SystemClass::NullSec;
    }
    SystemClass::Special
}

pub fn is_high_sec_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_high_sec()
}

pub fn is_low_sec_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_low_sec()
}

pub fn is_null_sec_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_null_sec()
}

pub fn is_wormhole_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_wormhole()
}

pub fn is_pochven_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_pochven()
}

pub fn is_abyssal_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_abyssal()
}

pub fn is_void_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_void()
}

pub fn is_zarzakh_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_zarzakh()
}

pub fn is_kspace_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> bool {
    classify_system(sde, solar_system_id).is_kspace()
}

/// Fitted/inventory slot category for an EVE `InventoryFlag` numeric ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SlotKind {
    NotFitted,
    Low,
    Med,
    High,
    Rig,
    Subsystem,
    Service,
    HiddenMod,
    ImplantsOrBoosters,
    Special,
}

impl SlotKind {
    /// Returns `true` for standard active/passive fitting rack slots (low, med, high, rig,
    /// subsystem, or structure service).
    pub const fn is_rack_slot(self) -> bool {
        matches!(
            self,
            Self::Low | Self::Med | Self::High | Self::Rig | Self::Subsystem | Self::Service
        )
    }

    /// Returns `true` for low, medium, or high module slots (`invFlags` 11..=34).
    pub const fn is_module_slot(self) -> bool {
        matches!(self, Self::Low | Self::Med | Self::High)
    }
}

/// Maps a raw inventory flag ID into a canonical [`SlotKind`].
///
/// The non-`NotFitted` variants intentionally partition the exact set accepted by
/// `eve_db::inventory::is_fitted_slot_flag` across `0..=255` (`7 | 11..=34 | 56 | 57 | 88 | 89
/// | 92..=94 | 125..=129 | 159..=163 | 164..=171 | 180`).
pub const fn classify_slot_flag(flag_id: u16) -> SlotKind {
    match flag_id {
        11..=18 => SlotKind::Low,
        19..=26 => SlotKind::Med,
        27..=34 => SlotKind::High,
        92..=94 => SlotKind::Rig,
        125..=129 => SlotKind::Subsystem,
        164..=171 => SlotKind::Service,
        88 | 89 => SlotKind::ImplantsOrBoosters,
        7 | 56 | 57 => SlotKind::HiddenMod,
        159..=163 | 180 => SlotKind::Special,
        _ => SlotKind::NotFitted,
    }
}

/// Returns `true` if `flag_id` represents any fitted slot flag (`!matches!(classify_slot_flag(flag_id), SlotKind::NotFitted)`).
///
/// Guaranteed identical to `eve_db::inventory::is_fitted_slot_flag` across `0..=255`.
pub const fn is_fitted_slot_flag_id(flag_id: u16) -> bool {
    !matches!(classify_slot_flag(flag_id), SlotKind::NotFitted)
}

/// Functional classification of a Category `11` (`Entity`) NPC or space prop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NpcKind {
    CombatPirate,
    IndustrialOrHauler,
    SentryOrFactionNavy,
    AuthoritySentry,
    ConcordOrPolice,
    NonCombatEntity,
}

impl NpcKind {
    /// Returns `true` when entities of this kind are normal attackable targets (not law
    /// enforcement, authority/allied sentries, or non-combat props).
    pub const fn is_attackable(self) -> bool {
        !matches!(
            self,
            Self::AuthoritySentry | Self::ConcordOrPolice | Self::NonCombatEntity
        )
    }
}

const ATTR_CHARGE_GROUP_1: u16 = 604;
const ATTR_CHARGE_GROUP_2: u16 = 605;
const ATTR_CHARGE_GROUP_3: u16 = 606;
const ATTR_CHARGE_GROUP_4: u16 = 609;
const ATTR_CHARGE_GROUP_5: u16 = 610;
const CHARGE_GROUP_ATTRS: [u16; 5] = [
    ATTR_CHARGE_GROUP_1,
    ATTR_CHARGE_GROUP_2,
    ATTR_CHARGE_GROUP_3,
    ATTR_CHARGE_GROUP_4,
    ATTR_CHARGE_GROUP_5,
];
const DAMAGE_ATTRS: [u16; 4] = [
    attr_ids::EM_DAMAGE,
    attr_ids::EXPLOSIVE_DAMAGE,
    attr_ids::KINETIC_DAMAGE,
    attr_ids::THERMAL_DAMAGE,
];

/// SDE-derived category/group classification sets cached once per [`SdeRegistry`].
///
/// Built from `sde.categories`, `sde.groups`, `sde.effects`, and `sde.types` without hardcoded
/// numeric group allowlists, with group/type-name fallbacks for sparse synthetic registries where
/// dogma tables are omitted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SdeGroupSets {
    pub weapons: HashSet<GroupId>,
    pub cloaks: HashSet<GroupId>,
    pub mining_modules: HashSet<GroupId>,
    pub attackable_npcs: HashSet<GroupId>,
    pub containers: HashSet<GroupId>,
    npc_kinds: HashMap<GroupId, NpcKind>,
}

impl SdeGroupSets {
    /// Derives group sets from `sde`'s dogma effects, type attributes, groups, and categories.
    pub fn from_sde(sde: &SdeRegistry) -> Self {
        let mut cloak_effect_ids = HashSet::<EffectId>::new();
        let mut mining_effect_ids = HashSet::<EffectId>::new();
        let mut direct_weapon_effect_ids = HashSet::<EffectId>::new();
        let mut offensive_effect_ids = HashSet::<EffectId>::new();
        let mut launcher_fitted_eid: Option<EffectId> = None;
        let mut use_missiles_eid: Option<EffectId> = None;

        for (&eid, eff) in sde.effects.iter() {
            if eff.is_offensive {
                offensive_effect_ids.insert(eid);
            }
            let name = eff.name.as_str();
            if matches!(name, "cloaking" | "cloakingWarpSafe" | "cloakingPrototype") {
                cloak_effect_ids.insert(eid);
            }
            if matches!(name, "mining" | "miningLaser" | "miningClouds") {
                mining_effect_ids.insert(eid);
            }
            if matches!(
                name,
                "targetAttack"
                    | "projectileFired"
                    | "empWave"
                    | "targetDisintegratorAttack"
                    | "ChainLightning"
                    | "pointDefense"
                    | "lightningWeapon"
                    | "debuffLance"
            ) || name.starts_with("doomsday")
                || name.starts_with("superWeapon")
            {
                direct_weapon_effect_ids.insert(eid);
            }
            if name == "launcherFitted" {
                launcher_fitted_eid = Some(eid);
            }
            if name == "useMissiles" {
                use_missiles_eid = Some(eid);
            }
        }

        let offensive_charge_groups =
            collect_offensive_charge_groups(sde, &offensive_effect_ids);

        let mut weapons = HashSet::new();
        let mut cloaks = HashSet::new();
        let mut mining_modules = HashSet::new();
        let mut containers = HashSet::new();

        for ty in sde.types.values() {
            if !is_module_category(ty.category_id) {
                continue;
            }
            if ty
                .effect_ids
                .iter()
                .any(|eid| cloak_effect_ids.contains(eid))
            {
                cloaks.insert(ty.group_id);
            }
            if ty
                .effect_ids
                .iter()
                .any(|eid| mining_effect_ids.contains(eid))
            {
                mining_modules.insert(ty.group_id);
            }
        }

        for ty in sde.types.values() {
            if !is_module_category(ty.category_id) {
                continue;
            }
            if sde.groups.get(&ty.group_id).is_some_and(|g| !g.published) {
                continue;
            }
            if mining_modules.contains(&ty.group_id) {
                continue;
            }
            let has_direct = ty
                .effect_ids
                .iter()
                .any(|eid| direct_weapon_effect_ids.contains(eid));
            let has_launcher = launcher_fitted_eid
                .is_some_and(|eid| ty.effect_ids.contains(&eid));
            let has_offensive_missile = use_missiles_eid
                .is_some_and(|eid| ty.effect_ids.contains(&eid))
                && has_offensive_charge_group(ty, &offensive_charge_groups);

            if has_direct || has_launcher || has_offensive_missile {
                weapons.insert(ty.group_id);
            }
        }

        // Fallback for sparse synthetic fixtures that define groups without dogma effects.
        if sde.effects.is_empty() {
            for (&gid, group) in sde.groups.iter() {
                if !is_module_category(group.category_id) {
                    continue;
                }
                let lower = group.name.to_ascii_lowercase();
                if lower.contains("cloaking") {
                    cloaks.insert(gid);
                } else if is_mining_module_group_name(&lower) {
                    mining_modules.insert(gid);
                } else if group.published && is_weapon_group_name(&lower) {
                    weapons.insert(gid);
                }
            }
        }

        for (&gid, group) in sde.groups.iter() {
            if matches!(
                group.category_id,
                cat_ids::CELESTIAL | cat_ids::ENTITY | cat_ids::DEPLOYABLE
            ) && is_container_group_name(&group.name.to_ascii_lowercase())
            {
                containers.insert(gid);
            }
        }
        if containers.is_empty() {
            for ty in sde.types.values() {
                if matches!(
                    ty.category_id,
                    cat_ids::CELESTIAL | cat_ids::ENTITY | cat_ids::DEPLOYABLE
                ) && is_container_group_name(&ty.name.to_ascii_lowercase())
                {
                    containers.insert(ty.group_id);
                }
            }
        }

        let (attackable_npcs, npc_kinds) = derive_npc_classification(sde);

        Self {
            weapons,
            cloaks,
            mining_modules,
            attackable_npcs,
            containers,
            npc_kinds,
        }
    }

    pub fn is_weapon_group(&self, group_id: GroupId) -> bool {
        self.weapons.contains(&group_id)
    }

    pub fn is_cloak_group(&self, group_id: GroupId) -> bool {
        self.cloaks.contains(&group_id)
    }

    pub fn is_mining_module_group(&self, group_id: GroupId) -> bool {
        self.mining_modules.contains(&group_id)
    }

    pub fn is_attackable_npc_group(&self, group_id: GroupId) -> bool {
        self.attackable_npcs.contains(&group_id)
    }

    pub fn is_container_group(&self, group_id: GroupId) -> bool {
        self.containers.contains(&group_id)
    }

    pub fn npc_kind_for_group(&self, group_id: GroupId) -> Option<NpcKind> {
        self.npc_kinds.get(&group_id).copied()
    }
}

pub fn is_weapon_group(sde: &SdeRegistry, group_id: GroupId) -> bool {
    sde.group_sets().is_weapon_group(group_id)
}

pub fn is_weapon_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|ty| sde.group_sets().is_weapon_group(ty.group_id))
}

pub fn is_cloak_group(sde: &SdeRegistry, group_id: GroupId) -> bool {
    sde.group_sets().is_cloak_group(group_id)
}

pub fn is_cloak_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|ty| sde.group_sets().is_cloak_group(ty.group_id))
}

pub fn is_mining_module_group(sde: &SdeRegistry, group_id: GroupId) -> bool {
    sde.group_sets().is_mining_module_group(group_id)
}

pub fn is_mining_module_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|ty| sde.group_sets().is_mining_module_group(ty.group_id))
}

pub fn is_attackable_npc_group(sde: &SdeRegistry, group_id: GroupId) -> bool {
    sde.group_sets().is_attackable_npc_group(group_id)
}

pub fn is_attackable_npc_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    classify_npc_type(sde, type_id).is_some()
        && sde
            .types
            .get(&type_id)
            .is_some_and(|ty| sde.group_sets().is_attackable_npc_group(ty.group_id))
}

pub fn is_container_group(sde: &SdeRegistry, group_id: GroupId) -> bool {
    sde.group_sets().is_container_group(group_id)
}

pub fn is_container_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|ty| sde.group_sets().is_container_group(ty.group_id))
}

/// Returns `true` when `type_id` belongs to SDE `Scanner Probe` group (`479`).
pub fn is_scanner_probe_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|ty| ty.group_id == group_ids::SCANNER_PROBE)
}

/// Returns `true` when `type_id` belongs to SDE `Scan Probe Launcher` group (`481`).
pub fn is_scan_probe_launcher_type(sde: &SdeRegistry, type_id: TypeId) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|ty| ty.group_id == group_ids::SCAN_PROBE_LAUNCHER)
}

/// Classifies a Category `11` (`Entity`) group into [`NpcKind`], returning `None` for non-`Entity`
/// or unknown `group_id`s.
pub fn classify_npc_group(sde: &SdeRegistry, group_id: GroupId) -> Option<NpcKind> {
    sde.group_sets().npc_kind_for_group(group_id)
}

/// Classifies a Category `11` (`Entity`) type into [`NpcKind`], returning `None` for non-`Entity`
/// types or unknown `type_id`s.
pub fn classify_npc_type(sde: &SdeRegistry, type_id: TypeId) -> Option<NpcKind> {
    let ty = sde.types.get(&type_id)?;
    if ty.category_id != cat_ids::ENTITY {
        return None;
    }
    if let Some(kind) = sde.group_sets().npc_kind_for_group(ty.group_id) {
        return Some(kind);
    }
    let name_lower = sde
        .groups
        .get(&ty.group_id)
        .map(|g| g.name.as_str())
        .unwrap_or(ty.name.as_str())
        .to_ascii_lowercase();
    Some(classify_npc_group_name(&name_lower))
}

fn is_module_category(category_id: CategoryId) -> bool {
    matches!(category_id, cat_ids::MODULE | cat_ids::STRUCTURE_MODULE)
}

fn collect_offensive_charge_groups(
    sde: &SdeRegistry,
    offensive_effect_ids: &HashSet<EffectId>,
) -> HashSet<GroupId> {
    let mut charge_groups = HashSet::new();
    for ty in sde.types.values() {
        if ty.category_id != cat_ids::CHARGE {
            continue;
        }
        let has_offensive_effect = ty
            .effect_ids
            .iter()
            .any(|eid| offensive_effect_ids.contains(eid));
        let has_damage_attr = DAMAGE_ATTRS
            .iter()
            .any(|aid| ty.default_attributes.get(aid).copied().unwrap_or(0.0) > 0.0);
        if has_offensive_effect || has_damage_attr {
            charge_groups.insert(ty.group_id);
        }
    }
    charge_groups
}

fn has_offensive_charge_group(ty: &InvType, offensive_charge_groups: &HashSet<GroupId>) -> bool {
    for aid in CHARGE_GROUP_ATTRS {
        if let Some(&raw_gid) = ty.default_attributes.get(&aid) {
            if raw_gid > 0.0 && offensive_charge_groups.contains(&(raw_gid as u32)) {
                return true;
            }
        }
    }
    false
}

fn is_mining_module_group_name(lower: &str) -> bool {
    !lower.contains("upgrade")
        && !lower.contains("compressor")
        && (lower.contains("mining laser")
            || lower.contains("strip miner")
            || lower.contains("ice harvester")
            || lower.contains("gas cloud"))
}

fn is_weapon_group_name(lower: &str) -> bool {
    lower.contains("weapon")
        || lower.contains("smart bomb")
        || lower.contains("smartbomb")
        || lower.contains("vorton projector")
        || lower.contains("burst projector")
        || lower.contains("doomsday")
        || lower.contains("area denial")
        || lower.contains("breacher pod")
        || lower.contains("guided bomb")
        || (lower.contains("missile launcher")
            && !lower.contains("probe")
            && !lower.contains("festival")
            && !lower.contains("interdiction")
            && !lower.contains("countermeasure"))
}

fn is_container_group_name(lower: &str) -> bool {
    lower.contains("container")
        || lower.contains("wreck")
        || lower.contains("vault")
        || lower.contains("precursor cache")
        || lower.contains("mobile depot")
        || lower.contains("mobile siphon")
        || lower.contains("mobile tractor")
}

#[derive(Default)]
struct EntityGroupStats {
    type_count: usize,
    has_any_attributes: bool,
    has_positive_hp: bool,
    fallback_type_and_name: Option<(TypeId, String)>,
}

fn derive_npc_classification(sde: &SdeRegistry) -> (HashSet<GroupId>, HashMap<GroupId, NpcKind>) {
    let mut stats_by_group: HashMap<GroupId, EntityGroupStats> = HashMap::new();
    for ty in sde.types.values() {
        if ty.category_id != cat_ids::ENTITY {
            continue;
        }
        let entry = stats_by_group.entry(ty.group_id).or_default();
        entry.type_count += 1;
        if !ty.default_attributes.is_empty() {
            entry.has_any_attributes = true;
            let hp = ty
                .default_attributes
                .get(&attr_ids::HP_STRUCT)
                .copied()
                .unwrap_or(0.0)
                + ty.default_attributes
                    .get(&attr_ids::SHIELD_CAPACITY)
                    .copied()
                    .unwrap_or(0.0)
                + ty.default_attributes
                    .get(&attr_ids::ARMOR_HP)
                    .copied()
                    .unwrap_or(0.0);
            if hp > 0.0 {
                entry.has_positive_hp = true;
            }
        }
        let take_fallback = match &entry.fallback_type_and_name {
            None => true,
            Some((prev_tid, _)) => ty.type_id < *prev_tid,
        };
        if take_fallback {
            entry.fallback_type_and_name = Some((ty.type_id, ty.name.clone()));
        }
    }

    let require_populated_group = sde.types.len() >= 100;
    let mut attackable = HashSet::new();
    let mut kinds = HashMap::new();

    let mut all_entity_groups: Vec<(GroupId, String)> = sde
        .groups
        .iter()
        .filter(|(_, g)| g.category_id == cat_ids::ENTITY)
        .map(|(&gid, g)| (gid, g.name.clone()))
        .collect();
    for (&gid, stats) in &stats_by_group {
        if !sde.groups.contains_key(&gid) {
            if let Some((_, name)) = &stats.fallback_type_and_name {
                all_entity_groups.push((gid, name.clone()));
            }
        }
    }

    for (gid, name) in all_entity_groups {
        let lower = name.to_ascii_lowercase();
        let mut kind = classify_npc_group_name(&lower);
        let stats = stats_by_group.get(&gid);
        let has_types = stats.is_some_and(|s| s.type_count > 0);
        let zero_hp_with_attrs =
            stats.is_some_and(|s| s.has_any_attributes && !s.has_positive_hp);

        if zero_hp_with_attrs || (require_populated_group && !has_types) {
            kind = match kind {
                NpcKind::ConcordOrPolice => NpcKind::ConcordOrPolice,
                NpcKind::SentryOrFactionNavy | NpcKind::AuthoritySentry => NpcKind::AuthoritySentry,
                NpcKind::CombatPirate
                | NpcKind::IndustrialOrHauler
                | NpcKind::NonCombatEntity => NpcKind::NonCombatEntity,
            };
        }

        kinds.insert(gid, kind);
        if kind.is_attackable() {
            attackable.insert(gid);
        }
    }

    (attackable, kinds)
}

fn classify_npc_group_name(lower: &str) -> NpcKind {
    if lower.contains("noncombatant")
        || lower.contains("container")
        || lower.contains("precursor cache")
        || lower.contains("billboard")
        || lower.contains("large collidable")
        || lower.contains("temporary")
        || lower.contains("capture point")
        || lower.contains("control point")
        || lower.contains("infrastructure hub")
        || lower.contains("agents in space")
        || lower.contains("structure entities")
        || lower.ends_with(" structure")
        || lower.contains("warp gate")
        || lower.contains("effect beacon")
        || lower.contains("ambient")
    {
        return NpcKind::NonCombatEntity;
    }

    if (lower.contains("concord") && !lower.contains("mission"))
        || lower.contains("police")
        || lower.contains("customs official")
    {
        return NpcKind::ConcordOrPolice;
    }

    if lower == "sentry gun" || lower == "protective sentry gun" || lower.contains("allied") {
        return NpcKind::AuthoritySentry;
    }

    if lower.contains("sentry")
        || lower.contains("navy")
        || lower.contains("imperial")
        || lower.contains("state ")
        || lower.contains("federation")
        || lower.contains("republic")
    {
        return NpcKind::SentryOrFactionNavy;
    }

    if lower.contains("hauler")
        || lower.contains("industrial")
        || lower.contains("freighter")
        || lower.contains("mining ")
        || lower.contains("convoy")
        || lower.contains("transports")
    {
        return NpcKind::IndustrialOrHauler;
    }

    NpcKind::CombatPirate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_id_constants_match_sde_inv_types() {
        let sde = SdeRegistry::open(SdeRegistry::default_db_path())
            .expect("data/evomu_sde.sqlite must open cleanly");
        assert_eq!(sde.get_type(type_ids::OFFICE).unwrap().name, "Office");
        assert_eq!(
            sde.get_type(type_ids::ASSET_SAFETY_WRAP).unwrap().name,
            "Asset Safety Wrap"
        );
        assert_eq!(sde.get_type(type_ids::CAPSULE).unwrap().name, "Capsule");
        assert_eq!(
            sde.get_type(type_ids::PLASTIC_WRAP).unwrap().name,
            "Plastic Wrap"
        );
        assert_eq!(
            sde.get_type(type_ids::SOVEREIGNTY_HUB).unwrap().name,
            "Sovereignty Hub"
        );
        assert_eq!(
            sde.get_type(type_ids::CAPSULE_AURORAL).unwrap().name,
            "Capsule - Genolution 'Auroral' 197-variant"
        );
        assert!(type_ids::is_capsule(type_ids::CAPSULE));
        assert!(type_ids::is_capsule(type_ids::CAPSULE_AURORAL));
        assert!(!type_ids::is_capsule(type_ids::PLASTIC_WRAP));
        assert!(!type_ids::is_capsule(type_ids::ASSET_SAFETY_WRAP));
        assert_eq!(
            sde.groups
                .get(&group_ids::DRIFTER_REINFORCEMENTS)
                .unwrap()
                .name,
            "Drifter Reinforcements"
        );
    }
}
