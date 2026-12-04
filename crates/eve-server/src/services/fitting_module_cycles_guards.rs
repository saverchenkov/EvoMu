//! Space module & action cloak, gate-cloak break, and active-warp guards (`#494`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::BridgeRpcError;

/// Canonical SDE type ID for Nanite Repair Paste.
pub(crate) const TYPE_NANITE_REPAIR_PASTE: u32 = 28_668;

/// Canonical SDE `online` dogma effect ID (`const.effectOnline`).
pub(crate) const EFFECT_ONLINE: u16 = 16;

/// Canonical SDE `cloakingWarpSafe` dogma effect ID (`Covert Ops` cloaking devices).
pub(crate) const EFFECT_CLOAKING_WARP_SAFE: u16 = 980;

/// Canonical SDE `emergencyHullEnergizer` dogma effect ID (`Capital Emergency Hull Energizer`).
pub(crate) const EFFECT_EMERGENCY_HULL_ENERGIZER: u16 = 6484;

/// Canonical SDE `moduleBonusMicrowarpdrive` dogma effect ID.
pub(crate) const EFFECT_MODULE_BONUS_MWD: u16 = 6730;

/// Canonical SDE `moduleBonusAfterburner` dogma effect ID.
pub(crate) const EFFECT_MODULE_BONUS_AB: u16 = 6731;

/// Canonical SDE Micro Jump Drive (`4921`), Micro Jump Field Generator (`6208`), and Capital MJD (`12126`) effect IDs.
pub(crate) const EFFECT_MICRO_JUMP_DRIVE: u16 = 4921;
pub(crate) const EFFECT_MICRO_JUMP_PORTAL_DRIVE: u16 = 6208;
pub(crate) const EFFECT_MICRO_JUMP_PORTAL_DRIVE_CAPITAL: u16 = 12_126;

/// Canonical SDE `moduleReactivationDelay` attribute ID.
pub(crate) const ATTR_REACTIVATION_DELAY: u16 = 669;

/// Default module structural HP when neither dynamic attributes nor SDE type defaults declare `HP_STRUCT`.
pub(crate) const DEFAULT_MODULE_STRUCTURE_HP: f64 = 40.0;

/// Canonical SDE type ID range for Capital Emergency Hull Energizers (fallback for synthetic fixtures
/// without SDE `effect_ids`).
pub(crate) const CAPITAL_EMERGENCY_HULL_ENERGIZER_TYPE_IDS: std::ops::RangeInclusive<u32> =
    40_714..=40_718;

/// Returns `true` when `type_id` is a Capital Emergency Hull Energizer (checked via SDE effect `6484`
/// with canonical type range fallback for synthetic fixtures).
pub(crate) fn is_capital_emergency_hull_energizer(sde: &eve_sde::SdeRegistry, type_id: u32) -> bool {
    sde.types
        .get(&type_id)
        .is_some_and(|t| t.effect_ids.contains(&EFFECT_EMERGENCY_HULL_ENERGIZER))
        || CAPITAL_EMERGENCY_HULL_ENERGIZER_TYPE_IDS.contains(&type_id)
}

/// Centralized SDE-effect-backed module cycle classification shared across `fitting_module_cycles*`,
/// `fitting_cycles_overheat`, and `pve_ess_reserve_banks` so module behavior flags never drift.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ModuleCycleClass {
    pub(crate) group_id: u32,
    pub(crate) is_turret: bool,
    pub(crate) is_entropic: bool,
    pub(crate) is_missile_launcher: bool,
    pub(crate) is_aoe_or_bomb_launcher: bool,
    pub(crate) is_vorton: bool,
    pub(crate) is_weapon: bool,
    pub(crate) is_targeted_ewar: bool,
    pub(crate) is_burst_jammer: bool,
    pub(crate) is_smartbomb: bool,
    pub(crate) is_remote_shield_booster: bool,
    pub(crate) is_remote_armor_repairer: bool,
    pub(crate) is_remote_hull_repairer: bool,
    pub(crate) is_remote_cap_transmitter: bool,
    pub(crate) is_remote_sensor_or_tracking_link: bool,
    pub(crate) is_remote_logistics: bool,
    pub(crate) is_remote_assistance: bool,
    pub(crate) is_ancillary_shield_booster: bool,
    pub(crate) is_ancillary_armor_repairer: bool,
    pub(crate) is_structure_module: bool,
    pub(crate) is_standup_weapon: bool,
    pub(crate) is_allow_while_cloaked: bool,
    pub(crate) is_cycle_gated: bool,
    pub(crate) is_mwd: bool,
    pub(crate) is_mjd: bool,
    pub(crate) is_cyno_generator: bool,
    pub(crate) is_highsec_red_safety_aoe: bool,
    pub(crate) triggers_aoe_weapon_timer: bool,
    pub(crate) is_burst_or_scanner: bool,
    pub(crate) is_targeted_aggression: bool,
    pub(crate) is_convoy_or_container_combat_ewar: bool,
    pub(crate) is_special_weapon_route: bool,
    pub(crate) forbids_self_target: bool,
    pub(crate) requires_explicit_target_without_fof: bool,
    pub(crate) excludes_weapon_bank_linking: bool,
    pub(crate) is_non_volley_utility: bool,
    pub(crate) is_warp_safe_cloak: bool,
    pub(crate) is_cloaking_device: bool,
    pub(crate) is_interdiction_nullifier: bool,
}

/// Canonical EVE V24 `invGroups` IDs used by [`classify_module_group`] and [`classify_module_cycle`]
/// so all module-cycle classification uses named SDE group constants rather than ad-hoc literals.
mod module_group_ids {
    pub(super) const CLOAKING_DEVICE: u32 = eve_sde::classification::group_ids::CLOAKING_DEVICE;
    pub(super) const SHIELD_BOOSTER: u32 = 40;
    pub(super) const REMOTE_SHIELD_BOOSTER: u32 = 41;
    pub(super) const PROPULSION_MODULE: u32 = 46;
    pub(super) const CARGO_SCANNER: u32 = 47;
    pub(super) const SHIP_SCANNER: u32 = 48;
    pub(super) const SURVEY_SCANNER: u32 = 49;
    pub(super) const WARP_SCRAMBLER: u32 = 52;
    pub(super) const ENERGY_WEAPON: u32 = 53;
    pub(super) const PROJECTILE_WEAPON: u32 = 55;
    pub(super) const STASIS_WEB: u32 = 65;
    pub(super) const REMOTE_CAPACITOR_TRANSMITTER: u32 = 67;
    pub(super) const ENERGY_NOSFERATU: u32 = 68;
    pub(super) const ENERGY_NEUTRALIZER: u32 = 71;
    pub(super) const SMARTBOMB: u32 = 72;
    pub(super) const HYBRID_WEAPON: u32 = 74;
    pub(super) const CAPACITOR_BOOSTER: u32 = 76;
    pub(super) const BURST_JAMMER: u32 = 80;
    pub(super) const PASSIVE_TARGETING_OR_SALVAGER_SCANNER: u32 = 82;
    pub(super) const ECM: u32 = 201;
    pub(super) const SENSOR_DAMPENER: u32 = 208;
    pub(super) const REMOTE_TRACKING_COMPUTER: u32 = 209;
    pub(super) const REMOTE_SENSOR_BOOSTER: u32 = 290;
    pub(super) const WEAPON_DISRUPTOR: u32 = 291;
    pub(super) const REMOTE_ARMOR_REPAIRER: u32 = 325;
    pub(super) const ECM_BURST_LEGACY: u32 = 353;
    pub(super) const TARGET_PAINTER: u32 = 379;
    pub(super) const PROBE_LAUNCHER: u32 = 481;
    pub(super) const DEFENDER_LAUNCHER: u32 = 512;
    pub(super) const MISSILE_LAUNCHER_CRUISE: u32 = 506;
    pub(super) const MISSILE_LAUNCHER_ROCKET: u32 = 507;
    pub(super) const MISSILE_LAUNCHER_TORPEDO: u32 = 508;
    pub(super) const MISSILE_LAUNCHER_LIGHT: u32 = 509;
    pub(super) const MISSILE_LAUNCHER_HEAVY: u32 = 510;
    pub(super) const MISSILE_LAUNCHER_RAPID_LIGHT: u32 = 511;
    pub(super) const MISSILE_LAUNCHER_XL_TORPEDO: u32 = 524;
    pub(super) const MISSILE_LAUNCHER_HEAVY_ASSAULT: u32 = 771;
    pub(super) const MISSILE_LAUNCHER_RAPID_HEAVY: u32 = 1245;
    pub(super) const MISSILE_LAUNCHER_XL_CRUISE: u32 = 1674;
    pub(super) const SIEGE_MODULE: u32 = 515;
    pub(super) const DATA_RELIC_ANALYZER: u32 = 538;
    pub(super) const REMOTE_HULL_REPAIRER: u32 = 585;
    pub(super) const SUPER_WEAPON: u32 = 588;
    pub(super) const TRACTOR_BEAM: u32 = 650;
    pub(super) const CYNOSURAL_FIELD: u32 = 658;
    pub(super) const CLONE_VAT_BAY: u32 = 815;
    pub(super) const WARP_DISRUPT_FIELD_GENERATOR: u32 = 842;
    pub(super) const BOMB_LAUNCHER: u32 = 862;
    pub(super) const WARP_DISRUPT_SPHERE_OR_INTERDICTOR: u32 = 899;
    pub(super) const SCRIPT_CHARGE: u32 = 908;
    pub(super) const SALVAGER: u32 = 1122;
    pub(super) const ANCILLARY_SHIELD_BOOSTER: u32 = 1156;
    pub(super) const MICRO_JUMP_DRIVE: u32 = 1189;
    pub(super) const ANCILLARY_ARMOR_REPAIRER: u32 = 1199;
    pub(super) const ENTOSIS_LINK: u32 = 1313;
    pub(super) const STRUCTURE_SERVICE_OR_MOD_BASE: u32 = 1327;
    pub(super) const STRUCTURE_WEAPON_MISSILE: u32 = 1328;
    pub(super) const STRUCTURE_WEAPON_GUIDED_BOMB: u32 = 1330;
    pub(super) const STRUCTURE_EWAR: u32 = 1331;
    pub(super) const STRUCTURE_DOOMSDAY: u32 = 1333;
    pub(super) const MICRO_JUMP_FIELD_GENERATOR: u32 = 1533;
    pub(super) const STRUCTURE_WARP_SCRAM: u32 = 1562;
    pub(super) const STASIS_GRAPPLER: u32 = 1672;
    pub(super) const ANCILLARY_REMOTE_SHIELD_BOOSTER: u32 = 1697;
    pub(super) const ANCILLARY_REMOTE_ARMOR_REPAIRER: u32 = 1698;
    pub(super) const COMMAND_BURST: u32 = 1770;
    pub(super) const PRECURSOR_WEAPON: u32 = 1986;
    pub(super) const MASS_ENTANGLER: u32 = 2008;
    pub(super) const MUTADAPTIVE_REMOTE_ARMOR_REPAIRER: u32 = 2018;
    pub(super) const VORTON_PROJECTOR: u32 = 4060;
    pub(super) const INTERDICTION_NULLIFIER: u32 = 4117;
    pub(super) const COMPRESSOR_OR_INDUSTRIAL_UTILITY: u32 = 4174;
    pub(super) const BREACHER_POD_LAUNCHER: u32 = 4500;
    pub(super) const CAPITAL_MICRO_JUMP_DRIVE: u32 = 4769;
    pub(super) const DOT_LAUNCHER_4805: u32 = 4805;
    pub(super) const DOT_LAUNCHER_4807: u32 = 4807;
    pub(super) const TYPE_COVERT_OPS_CLOAKING_DEVICE_II: u32 = 11_578;

    pub(super) const TURRET_GROUPS: &[u32] =
        &[ENERGY_WEAPON, PROJECTILE_WEAPON, HYBRID_WEAPON, PRECURSOR_WEAPON];
    pub(super) const MISSILE_LAUNCHER_GROUPS: &[u32] = &[
        MISSILE_LAUNCHER_CRUISE,
        MISSILE_LAUNCHER_ROCKET,
        MISSILE_LAUNCHER_TORPEDO,
        MISSILE_LAUNCHER_LIGHT,
        MISSILE_LAUNCHER_HEAVY,
        MISSILE_LAUNCHER_RAPID_LIGHT,
        MISSILE_LAUNCHER_XL_TORPEDO,
        MISSILE_LAUNCHER_HEAVY_ASSAULT,
        MISSILE_LAUNCHER_RAPID_HEAVY,
        MISSILE_LAUNCHER_XL_CRUISE,
        BREACHER_POD_LAUNCHER,
        DOT_LAUNCHER_4805,
        DOT_LAUNCHER_4807,
    ];
    /// EWAR groups handled by `combat_weapons::handle_weapons_after_cloak_guard`
    /// (`52 | 65 | 201 | 208 | 291 | 379`). Excludes `68 | 71 | 1672` (Nosferatu,
    /// Neutralizer, Grappler), which must continue through `run_standard_module_cycle`.
    pub(super) const CONVOY_OR_CONTAINER_EWAR_GROUPS: &[u32] = &[
        WARP_SCRAMBLER,
        STASIS_WEB,
        ECM,
        SENSOR_DAMPENER,
        WEAPON_DISRUPTOR,
        TARGET_PAINTER,
    ];
    pub(super) const AOE_OR_BOMB_LAUNCHER_GROUPS: &[u32] = &[DEFENDER_LAUNCHER, BOMB_LAUNCHER];
    pub(super) const TARGETED_EWAR_GROUPS: &[u32] = &[
        WARP_SCRAMBLER,
        STASIS_WEB,
        ENERGY_NOSFERATU,
        ENERGY_NEUTRALIZER,
        ECM,
        SENSOR_DAMPENER,
        WEAPON_DISRUPTOR,
        TARGET_PAINTER,
        STASIS_GRAPPLER,
    ];
    pub(super) const BURST_JAMMER_GROUPS: &[u32] = &[BURST_JAMMER, ECM_BURST_LEGACY];
    pub(super) const REMOTE_SHIELD_GROUPS: &[u32] =
        &[REMOTE_SHIELD_BOOSTER, ANCILLARY_REMOTE_SHIELD_BOOSTER];
    pub(super) const REMOTE_ARMOR_GROUPS: &[u32] = &[
        REMOTE_ARMOR_REPAIRER,
        ANCILLARY_REMOTE_ARMOR_REPAIRER,
        MUTADAPTIVE_REMOTE_ARMOR_REPAIRER,
    ];
    pub(super) const REMOTE_LINK_GROUPS: &[u32] = &[REMOTE_TRACKING_COMPUTER, REMOTE_SENSOR_BOOSTER];
    pub(super) const ANCILLARY_SHIELD_GROUPS: &[u32] =
        &[ANCILLARY_SHIELD_BOOSTER, ANCILLARY_REMOTE_SHIELD_BOOSTER];
    pub(super) const ANCILLARY_ARMOR_GROUPS: &[u32] =
        &[ANCILLARY_ARMOR_REPAIRER, ANCILLARY_REMOTE_ARMOR_REPAIRER];
    pub(super) const STRUCTURE_MODULE_GROUPS: &[u32] = &[
        STRUCTURE_SERVICE_OR_MOD_BASE,
        STRUCTURE_WEAPON_MISSILE,
        STRUCTURE_WEAPON_GUIDED_BOMB,
        STRUCTURE_EWAR,
        STRUCTURE_DOOMSDAY,
        STRUCTURE_WARP_SCRAM,
    ];
    pub(super) const STANDUP_WEAPON_GROUPS: &[u32] = &[
        STRUCTURE_WEAPON_MISSILE,
        STRUCTURE_WEAPON_GUIDED_BOMB,
        STRUCTURE_DOOMSDAY,
    ];
    pub(super) const ALLOW_WHILE_CLOAKED_GROUPS: &[u32] =
        &[CLOAKING_DEVICE, PROBE_LAUNCHER, INTERDICTION_NULLIFIER];
    pub(super) const CYCLE_GATED_GROUPS: &[u32] = &[
        SHIELD_BOOSTER,
        ANCILLARY_SHIELD_BOOSTER,
        REMOTE_SHIELD_BOOSTER,
        ANCILLARY_REMOTE_SHIELD_BOOSTER,
        REMOTE_CAPACITOR_TRANSMITTER,
        ENERGY_NEUTRALIZER,
        CAPACITOR_BOOSTER,
        SMARTBOMB,
        SALVAGER,
        TRACTOR_BEAM,
        BURST_JAMMER,
        ECM,
        ECM_BURST_LEGACY,
    ];
    pub(super) const MJD_GROUPS: &[u32] = &[
        MICRO_JUMP_DRIVE,
        MICRO_JUMP_FIELD_GENERATOR,
        CAPITAL_MICRO_JUMP_DRIVE,
    ];
    pub(super) const BURST_OR_SCANNER_GROUPS: &[u32] = &[
        COMMAND_BURST,
        DATA_RELIC_ANALYZER,
        CARGO_SCANNER,
        SHIP_SCANNER,
        ENTOSIS_LINK,
        CLONE_VAT_BAY,
    ];
    pub(super) const SPECIAL_WEAPON_ROUTE_GROUPS: &[u32] = &[
        BOMB_LAUNCHER,
        PRECURSOR_WEAPON,
        VORTON_PROJECTOR,
        BREACHER_POD_LAUNCHER,
        DOT_LAUNCHER_4805,
        DOT_LAUNCHER_4807,
    ];
    pub(super) const EXTRA_EXPLICIT_TARGET_GROUPS: &[u32] = &[
        SALVAGER,
        TRACTOR_BEAM,
        PASSIVE_TARGETING_OR_SALVAGER_SCANNER,
    ];
    pub(super) const EXTRA_UNLINKABLE_GROUPS: &[u32] = &[
        CAPACITOR_BOOSTER,
        WARP_DISRUPT_SPHERE_OR_INTERDICTOR,
        MASS_ENTANGLER,
    ];
    pub(super) const NON_VOLLEY_UTILITY_GROUPS: &[u32] = &[
        WARP_DISRUPT_SPHERE_OR_INTERDICTOR,
        SIEGE_MODULE,
        COMMAND_BURST,
        COMPRESSOR_OR_INDUSTRIAL_UTILITY,
        SURVEY_SCANNER,
    ];
    pub(super) const EXTRA_TARGETED_AGGRESSION_GROUPS: &[u32] = &[
        DEFENDER_LAUNCHER,
        WARP_DISRUPT_SPHERE_OR_INTERDICTOR,
    ];
    pub(super) const TETHER_BLOCKED_EXTRA_GROUPS: &[u32] = &[SUPER_WEAPON, BOMB_LAUNCHER];
}

impl ModuleCycleClass {
    /// Returns `true` when this module or `effect_name` is an offensive/AoE weapon blocked while tethered.
    pub(crate) fn is_blocked_while_tethered(&self, effect_name: &str) -> bool {
        self.is_weapon
            || self.is_targeted_ewar
            || self.is_smartbomb
            || module_group_ids::TETHER_BLOCKED_EXTRA_GROUPS.contains(&self.group_id)
            || matches!(
                effect_name,
                "empWave" | "useMissiles" | "targetAttack" | "projectileFired"
            )
    }

    /// Returns `true` for missile launchers (`is_missile_launcher`) and AoE/bomb launchers (`512`, `862`).
    pub(crate) fn is_missile_or_bomb_group(&self) -> bool {
        self.is_missile_launcher || self.is_aoe_or_bomb_launcher
    }
}

/// Classifies a module strictly from its canonical SDE group ID when no full [`eve_sde::InvType`]
/// is available (e.g., helpers operating on `group_id` alone).
pub(crate) fn classify_module_group(group_id: u32) -> ModuleCycleClass {
    use module_group_ids as g;
    let is_entropic = group_id == g::PRECURSOR_WEAPON;
    let is_turret = g::TURRET_GROUPS.contains(&group_id);
    let is_missile_launcher = g::MISSILE_LAUNCHER_GROUPS.contains(&group_id);
    let is_aoe_or_bomb_launcher = g::AOE_OR_BOMB_LAUNCHER_GROUPS.contains(&group_id);
    let is_vorton = group_id == g::VORTON_PROJECTOR;
    let is_weapon = is_turret || is_missile_launcher || is_vorton;
    let is_targeted_ewar = g::TARGETED_EWAR_GROUPS.contains(&group_id);
    let is_burst_jammer = g::BURST_JAMMER_GROUPS.contains(&group_id);
    let is_smartbomb = group_id == g::SMARTBOMB;
    let is_remote_shield_booster = g::REMOTE_SHIELD_GROUPS.contains(&group_id);
    let is_remote_armor_repairer = g::REMOTE_ARMOR_GROUPS.contains(&group_id);
    let is_remote_hull_repairer = group_id == g::REMOTE_HULL_REPAIRER;
    let is_remote_cap_transmitter = group_id == g::REMOTE_CAPACITOR_TRANSMITTER;
    let is_remote_sensor_or_tracking_link = g::REMOTE_LINK_GROUPS.contains(&group_id);
    let is_remote_logistics = is_remote_shield_booster
        || is_remote_armor_repairer
        || is_remote_hull_repairer
        || is_remote_cap_transmitter;
    let is_remote_assistance = is_remote_logistics || is_remote_sensor_or_tracking_link;
    let is_ancillary_shield_booster = g::ANCILLARY_SHIELD_GROUPS.contains(&group_id);
    let is_ancillary_armor_repairer = g::ANCILLARY_ARMOR_GROUPS.contains(&group_id);
    let is_structure_module = g::STRUCTURE_MODULE_GROUPS.contains(&group_id);
    let is_standup_weapon = g::STANDUP_WEAPON_GROUPS.contains(&group_id);
    let is_allow_while_cloaked = g::ALLOW_WHILE_CLOAKED_GROUPS.contains(&group_id);
    let is_cycle_gated = g::CYCLE_GATED_GROUPS.contains(&group_id);
    let is_mjd = g::MJD_GROUPS.contains(&group_id);
    let is_cyno_generator = group_id == g::CYNOSURAL_FIELD;
    let is_highsec_red_safety_aoe =
        is_smartbomb || is_burst_jammer || group_id == g::WARP_DISRUPT_FIELD_GENERATOR;
    let triggers_aoe_weapon_timer =
        is_smartbomb || is_burst_jammer || group_id == g::BOMB_LAUNCHER;
    let is_burst_or_scanner = g::BURST_OR_SCANNER_GROUPS.contains(&group_id);
    let is_targeted_aggression =
        is_weapon || is_targeted_ewar || g::EXTRA_TARGETED_AGGRESSION_GROUPS.contains(&group_id);
    let is_convoy_or_container_combat_ewar = is_weapon
        || g::CONVOY_OR_CONTAINER_EWAR_GROUPS.contains(&group_id)
        || is_smartbomb
        || is_aoe_or_bomb_launcher;
    let is_special_weapon_route = g::SPECIAL_WEAPON_ROUTE_GROUPS.contains(&group_id);
    let forbids_self_target = is_remote_logistics || is_targeted_ewar;
    let requires_explicit_target_without_fof =
        g::EXTRA_EXPLICIT_TARGET_GROUPS.contains(&group_id)
            || is_targeted_ewar
            || is_remote_assistance;
    let excludes_weapon_bank_linking = is_ancillary_shield_booster
        || is_ancillary_armor_repairer
        || is_remote_logistics
        || g::EXTRA_UNLINKABLE_GROUPS.contains(&group_id);
    let is_non_volley_utility = g::NON_VOLLEY_UTILITY_GROUPS.contains(&group_id);

    ModuleCycleClass {
        group_id,
        is_turret,
        is_entropic,
        is_missile_launcher,
        is_aoe_or_bomb_launcher,
        is_vorton,
        is_weapon,
        is_targeted_ewar,
        is_burst_jammer,
        is_smartbomb,
        is_remote_shield_booster,
        is_remote_armor_repairer,
        is_remote_hull_repairer,
        is_remote_cap_transmitter,
        is_remote_sensor_or_tracking_link,
        is_remote_logistics,
        is_remote_assistance,
        is_ancillary_shield_booster,
        is_ancillary_armor_repairer,
        is_structure_module,
        is_standup_weapon,
        is_allow_while_cloaked,
        is_cycle_gated,
        is_mwd: false,
        is_mjd,
        is_cyno_generator,
        is_highsec_red_safety_aoe,
        triggers_aoe_weapon_timer,
        is_burst_or_scanner,
        is_targeted_aggression,
        is_convoy_or_container_combat_ewar,
        is_special_weapon_route,
        forbids_self_target,
        requires_explicit_target_without_fof,
        excludes_weapon_bank_linking,
        is_non_volley_utility,
        is_warp_safe_cloak: false,
        is_cloaking_device: group_id == g::CLOAKING_DEVICE,
        is_interdiction_nullifier: group_id == g::INTERDICTION_NULLIFIER,
    }
}

/// Classifies `mod_type` using SDE dogma effects (`cloakingWarpSafe`, `moduleBonusMicrowarpdrive`,
/// `microJumpDrive`/`microJumpPortalDrive*`, `is_warp_safe`) layered over the single canonical
/// group classification table — never matching on localized module names.
pub(crate) fn classify_module_cycle(
    sde: &eve_sde::SdeRegistry,
    mod_type: &eve_sde::InvType,
) -> ModuleCycleClass {
    let mut class = classify_module_group(mod_type.group_id);
    class.is_mwd = mod_type.effect_ids.contains(&EFFECT_MODULE_BONUS_MWD)
        || (mod_type.group_id == module_group_ids::PROPULSION_MODULE
            && (mod_type.default_attributes.get(&554).copied().unwrap_or(0.0) > 0.0
                || mod_type.default_attributes.get(&986).copied().unwrap_or(0.0) > 0.0));
    class.is_mjd = class.is_mjd
        || mod_type.effect_ids.iter().any(|&eid| {
            matches!(
                eid,
                EFFECT_MICRO_JUMP_DRIVE
                    | EFFECT_MICRO_JUMP_PORTAL_DRIVE
                    | EFFECT_MICRO_JUMP_PORTAL_DRIVE_CAPITAL
            )
        });
    class.is_warp_safe_cloak = mod_type.group_id == module_group_ids::CLOAKING_DEVICE
        && (mod_type.effect_ids.contains(&EFFECT_CLOAKING_WARP_SAFE)
            || mod_type
                .effect_ids
                .iter()
                .any(|eid| sde.effects.get(eid).is_some_and(|e| e.is_warp_safe))
            || mod_type.type_id == module_group_ids::TYPE_COVERT_OPS_CLOAKING_DEVICE_II);
    class
}

/// Returns `true` when `mod_type` (`group_id == 330`) is a Covert Ops warp-safe cloaking device,
/// strictly derived from SDE dogma effects (`980` `cloakingWarpSafe` / `is_warp_safe`, plus `11578`).
#[cfg(test)]
pub(crate) fn is_warp_safe_cloak_module(ctx: &ServerContext, mod_type: &eve_sde::InvType) -> bool {
    classify_module_cycle(&ctx.sde, mod_type).is_warp_safe_cloak
}

/// Returns `true` when `group_id` is a missile launcher or zero-cap launcher-branch weapon (`#1403`).
pub(crate) fn is_missile_launcher_group(group_id: u32) -> bool {
    classify_module_group(group_id).is_missile_launcher
}

/// Returns `true` when `group_id` is a weapon module routed to weapon / combat activation paths (`#1403`).
pub(crate) fn is_weapon_group(group_id: u32) -> bool {
    classify_module_group(group_id).is_weapon
}

/// Scope of ship cloaking evaluated by [`enforce_ship_not_cloaked_async`] and
/// [`enforce_ship_not_cloaked_sync`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloakGuardScope {
    /// Active non-gate cloak only (module activation, online/offline).
    ActiveModuleCloak,
    /// Any active cloak including gate/jump cloak (nanite repair, POS control, moon cycle, space container/siphon inspect).
    AnyCloakIncludingGate,
}

/// Builds the single canonical cloak-blocked RPC error (`CannotActivateCloaked` carrying
/// V24 `UserErrorKey::ShipCloaked`).
pub(crate) fn cloak_blocked_rpc_error(message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "CannotActivateCloaked",
        message,
        eve_proto::ClientError::user(eve_proto::UserErrorKey::ShipCloaked),
    )
}

fn has_active_db_cloak_module(ctx: &ServerContext, ship_id: i64) -> bool {
    ctx.db.with_snapshot(|s| {
        s.items.items_in_location(ship_id).any(|it| {
            s.module_active_states.contains(&it.item_id)
                && ctx
                    .sde
                    .types
                    .get(&it.type_id)
                    .is_some_and(|t| t.group_id == module_group_ids::CLOAKING_DEVICE)
        })
    })
}

/// Returns `true` when `ship_id` has an active non-gate cloak in `sys` or `ctx.db`.
pub(crate) async fn is_ship_actively_cloaked(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_id: i64,
) -> bool {
    sys.is_ship_actively_cloaked(ship_id).await || has_active_db_cloak_module(ctx, ship_id)
}

/// Authoritative async cloak-blocked guard querying live system-actor state + DB active cloak fallback
/// and emitting the single canonical [`cloak_blocked_rpc_error`].
pub(crate) async fn enforce_ship_not_cloaked_async(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_id: i64,
    scope: CloakGuardScope,
    message: impl Into<String>,
) -> Result<(), BridgeRpcError> {
    let blocked = match scope {
        CloakGuardScope::ActiveModuleCloak => is_ship_actively_cloaked(ctx, sys, ship_id).await,
        CloakGuardScope::AnyCloakIncludingGate => {
            let actor_cloaked = match sys.get_combat_state(ship_id).await {
                Ok(Some(cs)) => cs.is_cloaked || cs.gate_cloak_remaining_ticks > 0,
                Ok(None) => false,
                Err(_) => sys.view().is_ball_cloaked(ship_id),
            };
            actor_cloaked || has_active_db_cloak_module(ctx, ship_id)
        }
    };
    if blocked {
        return Err(cloak_blocked_rpc_error(message));
    }
    Ok(())
}

/// Synchronous cloak-blocked guard for non-async handlers (`posMgr`, space inspect) sharing the
/// single canonical [`cloak_blocked_rpc_error`] and DB active-cloak fallback.
pub(crate) fn enforce_ship_not_cloaked_sync(
    ctx: &ServerContext,
    sys_id: Option<u32>,
    ship_id: Option<i64>,
    scope: CloakGuardScope,
    message: impl Into<String>,
) -> Result<(), BridgeRpcError> {
    let Some(ship_id) = ship_id.filter(|&id| id > 0) else {
        return Ok(());
    };
    let view_cloaked = sys_id
        .and_then(|sid| ctx.systems.get_handle(sid))
        .is_some_and(|sys| {
            let view = sys.view();
            match scope {
                CloakGuardScope::ActiveModuleCloak => {
                    view.is_ball_cloaked(ship_id) && !view.is_gate_cloaked(ship_id)
                }
                CloakGuardScope::AnyCloakIncludingGate => {
                    view.is_ball_cloaked(ship_id) || view.is_gate_cloaked(ship_id)
                }
            }
        });
    if view_cloaked || has_active_db_cloak_module(ctx, ship_id) {
        return Err(cloak_blocked_rpc_error(message));
    }
    Ok(())
}

/// Rejects undocked module online/offline/deactivate calls while actively module-cloaked
/// (`CannotActivateCloaked`), excluding gate cloaks (`#1351`).
pub(crate) async fn enforce_space_active_cloak_module_guard(
    ctx: &ServerContext,
    session: &SessionState,
    ship_id: i64,
) -> Result<(), BridgeRpcError> {
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Ok(());
    }
    let sys_opt = session
        .solar_system_id
        .and_then(|sys_id| ctx.systems.get_handle(sys_id));
    for check_ship_id in std::iter::once(ship_id).chain(
        session
            .ship_id
            .filter(|&sess_ship_id| sess_ship_id != ship_id),
    ) {
        match sys_opt.as_ref() {
            Some(sys) => {
                enforce_ship_not_cloaked_async(
                    ctx,
                    sys,
                    check_ship_id,
                    CloakGuardScope::ActiveModuleCloak,
                    "Cannot change module state while cloaked",
                )
                .await?;
            }
            None => {
                if has_active_db_cloak_module(ctx, check_ship_id) {
                    return Err(cloak_blocked_rpc_error(
                        "Cannot change module state while cloaked",
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Single shared read-only warp-phase and active-cloak guard for both module and non-module space
/// actions. Fails closed on actor transport failure (`Err`) so stopped/unreachable system actors
/// never bypass warp checks.
async fn check_ball_warp_and_cloak_readonly(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_id: i64,
    warp_command: Option<eve_proto::WarpCommand>,
    allow_while_cloaked: bool,
    action_label: &str,
) -> Result<(), BridgeRpcError> {
    if let Some(cmd) = warp_command {
        match sys.get_ball_snapshot(ship_id).await {
            Ok(Some((_, ship_ball))) => {
                crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
                    Some(sys),
                    &ship_ball,
                    cmd,
                    action_label,
                    true,
                )?;
            }
            Ok(None) => {}
            Err(err) => {
                return Err(BridgeRpcError::ship_not_in_space(
                    ship_id.max(0),
                    None,
                    Some(sys.solar_system_id),
                    action_label,
                    format!("Failed to inspect ship {ship_id} warp state in space: {err}"),
                ));
            }
        }
    }

    if !allow_while_cloaked {
        enforce_ship_not_cloaked_async(
            ctx,
            sys,
            ship_id,
            CloakGuardScope::ActiveModuleCloak,
            format!("Cannot activate {action_label} while cloaked"),
        )
        .await?;
    }

    Ok(())
}

/// Validates active-warp (`CantActivateInWarp`) and non-gate cloak (`CannotActivateCloaked`)
/// read-only before activating a ship module in space (`#494`, `#1351`), leaving gate cloak intact
/// until downstream validation succeeds.
pub(crate) async fn check_space_module_cloak_and_warp_readonly(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_id: i64,
    mod_type: &eve_sde::InvType,
) -> Result<(), BridgeRpcError> {
    let class = classify_module_cycle(&ctx.sde, mod_type);
    // Interdiction Nullifiers (`4117`) validate hull eligibility first and then evaluate `ActivateNullifier`.
    let warp_cmd = (mod_type.group_id != module_group_ids::INTERDICTION_NULLIFIER).then_some(
        if class.is_warp_safe_cloak {
            eve_proto::WarpCommand::ActivateWarpSafeCloak
        } else {
            eve_proto::WarpCommand::ActivateModule
        },
    );
    check_ball_warp_and_cloak_readonly(
        ctx,
        sys,
        ship_id,
        warp_cmd,
        class.is_allow_while_cloaked,
        &mod_type.name,
    )
    .await
}

/// Atomically validates warp/cloak/cap/tackle preconditions inside the system actor, commits `cycle`,
/// breaks ship protection if `break_protection`, and emits protection-break notifications on commit (`#1486`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn commit_module_cycle_atomic_with_notifications(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    cycle: crate::system_actor::ActiveModuleCycle,
    allow_while_warping: bool,
    allow_while_cloaked: bool,
    break_protection: bool,
    break_reason: crate::system_actor::ProtectionBreakReason,
) -> Result<crate::system_actor::AtomicActivateCycleOutcome, String> {
    commit_module_cycle_atomic_with_replace_notifications(
        ctx,
        sys,
        char_id,
        ship_id,
        cycle,
        allow_while_warping,
        allow_while_cloaked,
        false,
        break_protection,
        break_reason,
    )
    .await
}

/// Variant of [`commit_module_cycle_atomic_with_notifications`] allowing atomic replacement of an
/// active cycle on `(ship_id, module_id)` inside the system actor (`#1486`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn commit_module_cycle_atomic_with_replace_notifications(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    cycle: crate::system_actor::ActiveModuleCycle,
    allow_while_warping: bool,
    allow_while_cloaked: bool,
    replace_existing_cycle: bool,
    break_protection: bool,
    break_reason: crate::system_actor::ProtectionBreakReason,
) -> Result<crate::system_actor::AtomicActivateCycleOutcome, String> {
    commit_module_cycle_atomic_with_options_notifications(
        ctx,
        sys,
        char_id,
        ship_id,
        cycle,
        allow_while_warping,
        allow_while_cloaked,
        replace_existing_cycle,
        break_protection,
        break_reason,
        true,
    )
    .await
}

/// Configurable variant of [`commit_module_cycle_atomic_with_notifications`] supporting standard
/// cycles (`require_ball_in_space = false` when no ballpark ball check is required) (`#1486`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn commit_module_cycle_atomic_with_options_notifications(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    cycle: crate::system_actor::ActiveModuleCycle,
    allow_while_warping: bool,
    allow_while_cloaked: bool,
    replace_existing_cycle: bool,
    break_protection: bool,
    break_reason: crate::system_actor::ProtectionBreakReason,
    require_ball_in_space: bool,
) -> Result<crate::system_actor::AtomicActivateCycleOutcome, String> {
    let real_now_unix = ctx.now_unix();
    let outcome = sys
        .activate_module_cycle_atomic(crate::system_actor::AtomicActivateCycleRequest {
            char_id,
            cycle,
            allow_while_warping,
            allow_while_cloaked,
            replace_existing_cycle,
            break_protection,
            break_reason,
            require_ball_in_space,
            real_now_unix,
        })
        .await?;
    if break_protection && ship_id > 0 {
        crate::services::space_destiny::emit_protection_break_notifications(
            ctx,
            char_id,
            ship_id,
            &outcome.protection_events,
        );
    }
    Ok(outcome)
}

/// Atomically verifies `ship_id` is in space, no active lance cycle exists on `(ship_id, module_id)`,
/// non-warp, non-cloak, and sufficient capacitor, deducts `cap_cost`, breaks ship protection,
/// and emits notifications on commit (`#1486`).
#[inline(never)]
pub(crate) async fn commit_lancer_activation_atomic_with_notifications(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    cap_cost: f64,
) -> Result<crate::system_actor::AtomicActivateCycleOutcome, String> {
    let real_now_unix = ctx.now_unix();
    let outcome = sys
        .commit_lancer_activation_atomic(crate::system_actor::AtomicLancerActivationRequest {
            char_id,
            ship_id,
            module_id,
            cap_cost,
            real_now_unix,
        })
        .await?;
    if ship_id > 0 {
        crate::services::space_destiny::emit_protection_break_notifications(
            ctx,
            char_id,
            ship_id,
            &outcome.protection_events,
        );
    }
    Ok(outcome)
}

/// Breaks any active gate cloak and undock invulnerability when a space action commits (`#494`, `#1351`, `#1486`).
#[inline(never)]
pub(crate) async fn break_gate_cloak_on_space_action(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
) {
    let _ = crate::services::space_destiny::break_ship_protection(
        ctx,
        sys,
        char_id,
        ship_id,
        crate::system_actor::ProtectionBreakReason::ModuleActivation,
    )
    .await;
}

/// Finishes a non-atomic space activation result, breaking gate cloak and undock invulnerability
/// iff `is_in_space && res.is_ok()` so no early error breaks protection and no committed success
/// path forgets to emit protection-break notifications.
#[inline(never)]
pub(crate) async fn finish_space_action_result(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    is_in_space: bool,
    char_id: i64,
    ship_id: i64,
    res: Result<eve_proto::PyRep, BridgeRpcError>,
) -> Result<eve_proto::PyRep, BridgeRpcError> {
    if is_in_space && res.is_ok() {
        break_gate_cloak_on_space_action(ctx, sys, char_id, ship_id).await;
    }
    res
}

/// Enforces active-warp (`CantActivateInWarp`), gate-cloak break (`gate_cloak_remaining_ticks > 0`),
/// and non-gate cloak (`CannotActivateCloaked`) checks before activating a ship module in space (`#494`).
/// Kept under `#[cfg(test)]` for existing guard unit tests while production callers use
/// `check_space_module_cloak_and_warp_readonly` + commit-time `finish_space_action_result`.
#[cfg(test)]
pub(crate) async fn enforce_space_module_cloak_and_warp_guard(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    mod_type: &eve_sde::InvType,
) -> Result<(), BridgeRpcError> {
    check_space_module_cloak_and_warp_readonly(ctx, sys, ship_id, mod_type).await?;
    break_gate_cloak_on_space_action(ctx, sys, char_id, ship_id).await;
    Ok(())
}

/// Validates active-warp (`CantActivateInWarp`) and non-gate cloak (`CannotActivateCloaked`)
/// read-only for non-module space actions (`superWeaponMgr`, `#1403`), leaving gate cloak intact
/// until the action commits.
pub(crate) async fn check_space_action_cloak_and_warp_readonly(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    ship_id: i64,
    action_label: &str,
) -> Result<(), BridgeRpcError> {
    check_ball_warp_and_cloak_readonly(
        ctx,
        sys,
        ship_id,
        Some(eve_proto::WarpCommand::ActivateModule),
        false,
        action_label,
    )
    .await
}

/// Enforces active-warp (`CantActivateInWarp`), gate-cloak break, and non-gate cloak
/// (`CannotActivateCloaked`) checks for non-module space actions (`LaunchDrones`, `CmdEngage`,
/// `superWeaponMgr`, `#494`, `#495`, `#496`). Prefer `check_space_action_cloak_and_warp_readonly`
/// plus commit-time `finish_space_action_result` for new callers so failed actions never break
/// protection before commit.
pub(crate) async fn enforce_space_action_cloak_and_warp_guard(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    action_label: &str,
) -> Result<(), BridgeRpcError> {
    check_space_action_cloak_and_warp_readonly(ctx, sys, ship_id, action_label).await?;
    break_gate_cloak_on_space_action(ctx, sys, char_id, ship_id).await;
    Ok(())
}

/// Resolves a fallback `FittedModule` from `snap.items` when `ship_id` has a raw fitted item
/// not yet hydrated in `fit.modules` (`combat_weapons`).
pub(crate) fn fallback_fitted_weapon_module(
    ctx: &ServerContext,
    ship_id: i64,
    module_id: i64,
) -> Option<eve_dogma::FittedModule> {
    ctx.db.with_snapshot(|snap| {
        let item_rec = snap
            .items
            .get(&module_id)
            .filter(|i| i.location_id == ship_id)?;
        let charge_tid = snap
            .items
            .items_in_location_with_flag(ship_id, item_rec.flag)
            .find(|i| i.item_id != module_id && i.quantity > 0)
            .map(|i| i.type_id);
        Some(eve_dogma::FittedModule {
            item_id: item_rec.item_id,
            type_id: item_rec.type_id,
            flag_id: item_rec.flag as u16,
            state: eve_dogma::ModuleState::Online,
            charge_type_id: charge_tid,
            charge_quantity: 1,
            damage_hp: 0.0,
            max_hp: DEFAULT_MODULE_STRUCTURE_HP,
            dynamic_attribute_overrides: item_rec.dynamic_attributes.clone(),
        })
    })
}

fn is_slot_loaded_charge_item_inner(
    ctx: &ServerContext,
    mod_type: &eve_sde::InvType,
    item: &eve_db::InventoryItemRecord,
    ship_id: i64,
    slot_flag_u16: u16,
    module_item_id: i64,
    allow_scripts: bool,
) -> bool {
    if item.location_id != ship_id
        || (item.flag as u16) != slot_flag_u16
        || item.item_id == module_item_id
        || item.quantity <= 0
    {
        return false;
    }
    let Some(ct) = ctx.sde.types.get(&item.type_id) else {
        return false;
    };
    if ct.category_id != eve_sde::classification::cat_ids::CHARGE
        || (!allow_scripts && ct.group_id == module_group_ids::SCRIPT_CHARGE)
    {
        return false;
    }
    let has_charge_groups = [604_u16, 605, 606, 609, 610]
        .iter()
        .any(|attr| mod_type.default_attributes.contains_key(attr));
    if has_charge_groups
        || mod_type.type_id == 28_748
        || ct.default_attributes.contains_key(&137)
    {
        return ServerContext::is_charge_compatible_with_weapon(mod_type, ct);
    }
    true
}

/// Returns `true` iff `item` is a non-script charge (`category_id == 8`, excluding scripts
/// `group_id == 908`) loaded in `(ship_id, slot_flag_u16)` for `mod_type`.
///
/// Rejects sibling modules (`category_id != 8`), excludes scripts (`group_id == 908`), and enforces
/// `ServerContext::is_charge_compatible_with_weapon` whenever `mod_type` declares `chargeGroup*`
/// or `ct` declares `launcherGroup` (`137`).
pub(crate) fn is_slot_loaded_charge_item(
    ctx: &ServerContext,
    mod_type: &eve_sde::InvType,
    item: &eve_db::InventoryItemRecord,
    ship_id: i64,
    slot_flag_u16: u16,
    module_item_id: i64,
) -> bool {
    is_slot_loaded_charge_item_inner(ctx, mod_type, item, ship_id, slot_flag_u16, module_item_id, false)
}

/// Returns `true` iff `item` is a compatible charge or script (`category_id == 8`) loaded in
/// `(ship_id, slot_flag_u16)` for `mod_type`.
pub(crate) fn is_slot_loaded_charge_or_script_item(
    ctx: &ServerContext,
    mod_type: &eve_sde::InvType,
    item: &eve_db::InventoryItemRecord,
    ship_id: i64,
    slot_flag_u16: u16,
    module_item_id: i64,
) -> bool {
    is_slot_loaded_charge_item_inner(ctx, mod_type, item, ship_id, slot_flag_u16, module_item_id, true)
}

/// Maps `SystemActor` atomic activation rejection messages to structured `BridgeRpcError`s (`#1486`).
/// Structured failure context captured around atomic module activation (`#1195`).
#[derive(Debug, Clone, Default)]
pub(crate) struct AtomicCycleErrorContext {
    pub(crate) ship_id: i64,
    pub(crate) char_id: Option<i64>,
    pub(crate) solar_system_id: Option<u32>,
    pub(crate) required_gj: Option<f64>,
    pub(crate) available_gj: Option<f64>,
    pub(crate) warp_phase: Option<eve_proto::WarpPhaseKind>,
}

fn projected_available_capacitor_gj(
    cs: &eve_destiny::CombatState,
    effective_max_capacitor: Option<f64>,
) -> f64 {
    let mut max_cap = cs.max_capacitor;
    let mut cap = cs.capacitor;
    if let Some(eff_cap_max) = effective_max_capacitor.filter(|v| v.is_finite() && *v > 0.0) {
        if !max_cap.is_finite() || max_cap <= 0.0 {
            max_cap = eff_cap_max;
        }
        if !cap.is_finite() {
            cap = eff_cap_max;
        } else if (max_cap - 250.0).abs() <= 1e-6
            && (cap - 250.0).abs() <= 1e-6
            && eff_cap_max > 250.0
        {
            cap = eff_cap_max;
        } else {
            cap = cap.min(eff_cap_max);
        }
    }
    if cap.is_finite() && cap >= 0.0 {
        cap
    } else {
        0.0
    }
}

/// Typed classification of raw `SystemActor` rejection strings so every caller
/// (`fitting_module_cycles_guards`, `nav_warp_interdiction`) interprets actor failures identically
/// without duplicated ad-hoc `contains`/`starts_with` matchers or misreporting stopped/dropped
/// actor errors as `NotEnoughCapacitor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActorRejectionKind {
    ModuleAlreadyActive,
    ShipNotInSpace,
    CannotActivateCloaked,
    CloakedCannotWarp,
    WarpScrambled,
    WarpRejection,
    NotEnoughCapacitor,
    ActorUnavailable,
    Other,
}

/// Classifies a raw `SystemActor` error message into a canonical [`ActorRejectionKind`].
pub(crate) fn classify_actor_rejection(raw_err: &str) -> ActorRejectionKind {
    let prefix = raw_err.split(':').next().unwrap_or(raw_err).trim();
    match prefix {
        "ModuleAlreadyActive" => return ActorRejectionKind::ModuleAlreadyActive,
        "ShipNotInSpace" => return ActorRejectionKind::ShipNotInSpace,
        "CannotActivateCloaked" => return ActorRejectionKind::CannotActivateCloaked,
        "CloakedCannotWarp" => return ActorRejectionKind::CloakedCannotWarp,
        "WarpScrambled" => return ActorRejectionKind::WarpScrambled,
        "CantActivateInWarp" | "ShipAlreadyInWarp" | "ShipInWarp" | "DeniedActivateInWarp" => {
            return ActorRejectionKind::WarpRejection;
        }
        "NotEnoughCapacitor" => return ActorRejectionKind::NotEnoughCapacitor,
        "SystemUnavailable" => return ActorRejectionKind::ActorUnavailable,
        _ => {}
    }
    if raw_err.contains("actor stopped")
        || raw_err.contains("actor closed")
        || raw_err.contains("reply dropped")
        || (raw_err.contains("actor dropped ") && raw_err.contains(" reply"))
        || raw_err.contains("actor timed out")
        || raw_err.contains("channel closed")
    {
        return ActorRejectionKind::ActorUnavailable;
    }
    if raw_err.contains("not in space")
        || raw_err.contains("not in system")
        || (raw_err.contains("Ball ") && raw_err.contains("not found"))
    {
        return ActorRejectionKind::ShipNotInSpace;
    }
    if raw_err.contains("ModuleAlreadyActive") {
        return ActorRejectionKind::ModuleAlreadyActive;
    }
    if raw_err.contains("CannotActivateCloaked") {
        return ActorRejectionKind::CannotActivateCloaked;
    }
    if raw_err.contains("CloakedCannotWarp") {
        return ActorRejectionKind::CloakedCannotWarp;
    }
    if raw_err.contains("WarpScrambled") {
        return ActorRejectionKind::WarpScrambled;
    }
    if eve_proto::map_actor_warp_rejection_error(
        eve_proto::WarpCommand::ActivateModule,
        None,
        "Activate",
        None,
        raw_err,
    )
    .is_some()
    {
        return ActorRejectionKind::WarpRejection;
    }
    if raw_err.contains("capacitor") || raw_err.contains("Capacitor") {
        return ActorRejectionKind::NotEnoughCapacitor;
    }
    ActorRejectionKind::Other
}

/// Maps atomic module-activation failure strings using captured ship, capacitor, and warp facts (`#1195`).
pub(crate) fn map_atomic_cycle_activation_error_with_ctx(
    ctx: &ServerContext,
    module_type_id: u32,
    err_ctx: &AtomicCycleErrorContext,
    err: String,
) -> BridgeRpcError {
    let ship_id_opt = (err_ctx.ship_id > 0).then_some(err_ctx.ship_id);
    match classify_actor_rejection(&err) {
        ActorRejectionKind::ModuleAlreadyActive => {
            super::module_already_active_rpc_error(ctx, Some(module_type_id), err)
        }
        ActorRejectionKind::ShipNotInSpace => BridgeRpcError::ship_not_in_space(
            err_ctx.ship_id.max(0),
            err_ctx.char_id,
            err_ctx.solar_system_id,
            "Activate",
            err,
        ),
        ActorRejectionKind::CannotActivateCloaked => cloak_blocked_rpc_error(err),
        ActorRejectionKind::WarpScrambled => BridgeRpcError::with_client_error(
            "WarpScrambled",
            err,
            eve_proto::ClientError::user(eve_proto::UserErrorKey::WarpScrambled),
        ),
        ActorRejectionKind::WarpRejection => {
            crate::services::nav_warp_interdiction::map_actor_warp_rejection(
                eve_proto::WarpCommand::ActivateModule,
                ship_id_opt,
                "Activate",
                err_ctx.warp_phase,
                &err,
            )
            .unwrap_or_else(|| {
                let custom = format!("ModuleActivationFailed: {err}");
                BridgeRpcError::with_client_error(
                    "ModuleActivationFailed",
                    err,
                    eve_proto::ClientError::CustomInfo(custom),
                )
            })
        }
        ActorRejectionKind::NotEnoughCapacitor => {
            let mod_name = ctx
                .sde
                .types
                .get(&module_type_id)
                .map_or("Module", |t| t.name.as_str());
            let required_gj = err_ctx
                .required_gj
                .filter(|v| v.is_finite() && *v > 0.0)
                .or_else(|| {
                    ctx.sde
                        .types
                        .get(&module_type_id)
                        .and_then(|t| {
                            t.default_attributes
                                .get(&eve_sde::attr_ids::CAPACITOR_NEED)
                                .copied()
                        })
                        .filter(|v| v.is_finite() && *v > 0.0)
                })
                .unwrap_or(0.0);
            let available_gj = err_ctx
                .available_gj
                .filter(|v| v.is_finite() && *v >= 0.0)
                .unwrap_or(0.0);
            BridgeRpcError::not_enough_capacitor(
                ship_id_opt,
                mod_name,
                required_gj,
                available_gj,
                err,
            )
        }
        ActorRejectionKind::ActorUnavailable => {
            let custom = format!("SystemUnavailable: {err}");
            BridgeRpcError::with_client_error(
                "SystemUnavailable",
                err,
                eve_proto::ClientError::CustomInfo(custom),
            )
        }
        ActorRejectionKind::CloakedCannotWarp | ActorRejectionKind::Other => {
            let custom = format!("ModuleActivationFailed: {err}");
            BridgeRpcError::with_client_error(
                "ModuleActivationFailed",
                err,
                eve_proto::ClientError::CustomInfo(custom),
            )
        }
    }
}

/// Maps atomic cycle-activation actor rejections to typed [`BridgeRpcError`]s enriched from live ship state (`#1195`).
pub(crate) async fn map_atomic_cycle_activation_error_for_ship(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_type_id: u32,
    required_gj_hint: Option<f64>,
    effective_max_capacitor: Option<f64>,
    err: String,
) -> BridgeRpcError {
    let mut err_ctx = AtomicCycleErrorContext {
        ship_id,
        char_id: (char_id > 0).then_some(char_id),
        solar_system_id: Some(sys.solar_system_id),
        required_gj: required_gj_hint,
        available_gj: None,
        warp_phase: None,
    };
    match classify_actor_rejection(&err) {
        ActorRejectionKind::WarpRejection => {
            if let Ok(Some((_, ball))) = sys.get_ball_snapshot(ship_id).await {
                err_ctx.warp_phase =
                    crate::services::nav_warp_interdiction::warp_phase_of_mode(&ball.mode);
            }
        }
        ActorRejectionKind::NotEnoughCapacitor => {
            if let Ok(Some(cs)) = sys.get_combat_state(ship_id).await {
                err_ctx.available_gj = Some(projected_available_capacitor_gj(
                    &cs,
                    effective_max_capacitor,
                ));
            }
        }
        _ => {}
    }
    map_atomic_cycle_activation_error_with_ctx(ctx, module_type_id, &err_ctx, err)
}

#[cfg(test)]
#[path = "fitting_module_cycles_guards_edges_tests.rs"]
mod fitting_module_cycles_guards_edges_tests;
