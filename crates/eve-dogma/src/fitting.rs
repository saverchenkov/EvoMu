use crate::*;
use eve_sde::{AttributeId, SdeRegistry, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::ops::RangeInclusive;

/// Low-power rack fitting slot flag range (`LoSlot0..=LoSlot7`).
pub const LOW_SLOT_FLAG_RANGE: RangeInclusive<u16> = 11..=18;
/// Medium-power rack fitting slot flag range (`MedSlot0..=MedSlot7`).
pub const MED_SLOT_FLAG_RANGE: RangeInclusive<u16> = 19..=26;
/// High-power rack fitting slot flag range (`HiSlot0..=HiSlot7`).
pub const HIGH_SLOT_FLAG_RANGE: RangeInclusive<u16> = 27..=34;
/// Ship rig fitting slot flag range (`RigSlot0..=RigSlot2`).
pub const RIG_SLOT_FLAG_RANGE: RangeInclusive<u16> = 92..=94;
/// Tech 3 Strategic Cruiser subsystem slot flag range (`SubSystem0..=SubSystem7`, `CMB-59`).
pub const SUBSYSTEM_SLOT_FLAG_RANGE: RangeInclusive<u16> = 125..=132;
/// Default module structural hitpoints when no prior module entry supplies `max_hp` (`CMB-59`).
pub const DEFAULT_MODULE_MAX_HP: f64 = 40.0;
/// EVE Dogma attribute ID for `subSystemSlot` (`1366`).
pub const ATTR_SUBSYSTEM_SLOT: AttributeId = 1366;
/// EVE Dogma attribute ID for `stanceSwitchTime` (`1985`).
pub const ATTR_STANCE_SWITCH_TIME: AttributeId = 1985;
/// SDE group ID for Tech 3 Strategic Cruisers (`963`).
pub const GROUP_STRATEGIC_CRUISER: u32 = 963;
/// SDE group ID for Tactical Destroyers (`1305`).
pub const GROUP_TACTICAL_DESTROYER: u32 = 1305;
/// SDE group ID for Tactical Destroyer stances (`1306`).
pub const GROUP_TACTICAL_DESTROYER_STANCE: u32 = 1306;

/// Typed outcome returned by [`ShipFittingEngine::unfit_module_typed`] (`CMB-59`).
#[derive(Debug, Clone, PartialEq)]
pub struct UnfitModuleOutcome {
    /// The unfitted module entry that was removed from the ship.
    pub removed: FittedModule,
    /// Item IDs of any remaining online modules automatically forced offline due to
    /// post-unfit CPU or Powergrid shortfalls.
    pub forced_offline: Vec<i64>,
}

/// Typed fitting and module state-machine validation error (`CMB-58`).
#[derive(Debug, Clone, PartialEq)]
pub enum FittingError {
    UnknownModuleType {
        type_id: TypeId,
    },
    UnknownShipHullType {
        type_id: TypeId,
    },
    NotFittable {
        name: String,
        type_id: TypeId,
        category_id: u32,
    },
    NoFittingSlotEffects {
        name: String,
        type_id: TypeId,
    },
    SlotOccupied {
        flag_id: u16,
    },
    SubsystemSlotMismatch {
        name: String,
        type_id: TypeId,
        required_flag: u16,
        actual_flag: u16,
    },
    InvalidSlotFlag {
        flag_id: u16,
    },
    MissingSlotEffect {
        name: String,
        type_id: TypeId,
        required_effect_id: u16,
        effect_name: &'static str,
        flag_id: u16,
    },
    SlotCapacityExceeded {
        flag_id: u16,
        slot_index: u16,
        max_slots: u16,
        hull_name: String,
    },
    InsufficientTurretHardpoints {
        hull_name: String,
        fitted: usize,
        limit: usize,
    },
    InsufficientLauncherHardpoints {
        hull_name: String,
        fitted: usize,
        limit: usize,
    },
    MaxGroupFittedExceeded {
        name: String,
        group_id: u32,
        limit: usize,
        fitted: usize,
    },
    MaxTypeFittedExceeded {
        name: String,
        type_id: TypeId,
        limit: usize,
        fitted: usize,
    },
    MaxGroupOnlineExceeded {
        name: String,
        group_id: u32,
        limit: f64,
    },
    ShipHullRestriction {
        name: String,
        type_id: TypeId,
        hull_name: String,
        hull_type_id: TypeId,
        hull_group_id: u32,
        allowed_groups: Vec<u32>,
        allowed_types: Vec<TypeId>,
    },
    RigSizeMismatch {
        name: String,
        module_rig_size: u32,
        hull_rig_size: u32,
        hull_name: String,
    },
    MissingRequiredSkill {
        skill_type_id: TypeId,
        required_level: u8,
        trained_level: u8,
        module_name: String,
        module_type_id: TypeId,
    },
    InsufficientCalibration {
        need: f64,
        available: f64,
    },
    InsufficientCpu {
        need: f64,
        available: f64,
    },
    InsufficientPowergrid {
        need: f64,
        available: f64,
    },
    ModuleBurnedOut {
        item_id: i64,
    },
    ModuleNotFitted {
        item_id: i64,
    },
    NonToggleableSlot {
        item_id: i64,
        flag_id: u16,
        taking_offline: bool,
    },
    SubsystemHasFittedModules,
    ModuleOffline {
        activating: bool,
    },
    NotInHeatRack {
        flag_id: u16,
    },
    NotTacticalDestroyer {
        hull_name: String,
        type_id: TypeId,
        group_id: u32,
    },
    UnknownStanceType {
        stance_type_id: TypeId,
    },
    NotTacticalDestroyerStance {
        name: String,
        stance_type_id: TypeId,
        group_id: u32,
    },
    StanceHullMismatch {
        stance_name: String,
        stance_type_id: TypeId,
        hull_name: String,
        hull_type_id: TypeId,
    },
    StanceSwitchCooldownActive {
        remaining_ms: u64,
    },
}

impl FittingError {
    /// Returns a stable canonical machine-readable error code for RPC / `UserErrorKey` mapping (`CMB-58`).
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::UnknownModuleType { .. } => "UnknownModuleType",
            Self::UnknownShipHullType { .. } => "UnknownShipHullType",
            Self::NotFittable { .. } => "ItemNotFittable",
            Self::NoFittingSlotEffects { .. } => "NoFittingSlotEffects",
            Self::SlotOccupied { .. } => "SlotAlreadyOccupied",
            Self::SubsystemSlotMismatch { .. } => "SubsystemSlotMismatch",
            Self::InvalidSlotFlag { .. } => "InvalidSlotFlag",
            Self::MissingSlotEffect { .. } => "MissingSlotEffect",
            Self::SlotCapacityExceeded { .. } => "NotEnoughSlots",
            Self::InsufficientTurretHardpoints { .. } => "NotEnoughTurretSlots",
            Self::InsufficientLauncherHardpoints { .. } => "NotEnoughLauncherSlots",
            Self::MaxGroupFittedExceeded { .. } => "MaxGroupFittedExceeded",
            Self::MaxTypeFittedExceeded { .. } => "MaxTypeFittedExceeded",
            Self::MaxGroupOnlineExceeded { .. } => "MaxGroupOnlineExceeded",
            Self::ShipHullRestriction { .. } => "CantFitToShip",
            Self::RigSizeMismatch { .. } => "RigWrongSize",
            Self::MissingRequiredSkill { .. } => "MissingRequiredSkill",
            Self::InsufficientCalibration { .. } => "NotEnoughUpgradeCapacity",
            Self::InsufficientCpu { .. } => "NotEnoughCpu",
            Self::InsufficientPowergrid { .. } => "NotEnoughPower",
            Self::ModuleBurnedOut { .. } => "ModuleBurnedOut",
            Self::ModuleNotFitted { .. } => "ModuleNotFitted",
            Self::NonToggleableSlot { .. } => "NonToggleableSlot",
            Self::SubsystemHasFittedModules => "SubsystemHasFittedModules",
            Self::ModuleOffline { .. } => "ModuleIsOffline",
            Self::NotInHeatRack { .. } => "NotInHeatRack",
            Self::NotTacticalDestroyer { .. } => "NotTacticalDestroyer",
            Self::UnknownStanceType { .. } => "UnknownStanceType",
            Self::NotTacticalDestroyerStance { .. } => "NotTacticalDestroyerStance",
            Self::StanceHullMismatch { .. } => "StanceHullMismatch",
            Self::StanceSwitchCooldownActive { .. } => "StanceSwitchCooldownActive",
        }
    }
}

impl fmt::Display for FittingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModuleType { type_id } => write!(f, "Unknown module type {type_id}"),
            Self::UnknownShipHullType { type_id } => write!(f, "Unknown ship hull type {type_id}"),
            Self::NotFittable {
                name,
                type_id,
                category_id,
            } => write!(
                f,
                "Item {name} (type {type_id}, category {category_id}) is not a fittable module or subsystem"
            ),
            Self::NoFittingSlotEffects { name, type_id } => {
                write!(f, "Module {name} (type {type_id}) has no fitting slot effect_ids defined")
            }
            Self::SlotOccupied { flag_id } => {
                write!(f, "Fitting slot {flag_id} is already occupied")
            }
            Self::SubsystemSlotMismatch {
                name,
                type_id,
                required_flag,
                actual_flag,
            } => write!(
                f,
                "SubsystemSlotMismatch: subsystem {name} (type {type_id}) requires slot {required_flag}, cannot fit to flag {actual_flag}"
            ),
            Self::InvalidSlotFlag { flag_id } => write!(f, "Invalid fitting slot flag {flag_id}"),
            Self::MissingSlotEffect {
                name,
                type_id,
                required_effect_id,
                effect_name,
                flag_id,
            } => write!(
                f,
                "Module {name} (type {type_id}) lacks required slot effect {required_effect_id} ({effect_name}) for flag {flag_id}"
            ),
            Self::SlotCapacityExceeded {
                flag_id,
                slot_index,
                max_slots,
                hull_name,
            } => write!(
                f,
                "Slot flag {flag_id} (index {slot_index}) exceeds hull slot capacity ({max_slots}) on {hull_name}"
            ),
            Self::InsufficientTurretHardpoints {
                hull_name,
                fitted,
                limit,
            } => write!(
                f,
                "Insufficient turret hardpoints on {hull_name}: {fitted} fitted, hull limit is {limit}"
            ),
            Self::InsufficientLauncherHardpoints {
                hull_name,
                fitted,
                limit,
            } => write!(
                f,
                "Insufficient launcher hardpoints on {hull_name}: {fitted} fitted, hull limit is {limit}"
            ),
            Self::MaxGroupFittedExceeded {
                name,
                group_id,
                limit,
                fitted,
            } => write!(
                f,
                "MaxGroupFittedExceeded: module {name} (group {group_id}) limit is {limit}, already fitted {fitted}"
            ),
            Self::MaxTypeFittedExceeded {
                name,
                type_id,
                limit,
                fitted,
            } => write!(
                f,
                "MaxTypeFittedExceeded: module {name} (type {type_id}) limit is {limit}, already fitted {fitted}"
            ),
            Self::MaxGroupOnlineExceeded {
                name,
                group_id,
                limit,
            } => write!(
                f,
                "MaxGroupOnlineExceeded: module {name} (group {group_id}) limit is {limit}"
            ),
            Self::ShipHullRestriction {
                name,
                type_id,
                hull_name,
                hull_type_id,
                hull_group_id,
                allowed_groups,
                allowed_types,
            } => write!(
                f,
                "Module {name} (type {type_id}) cannot be fitted to hull {hull_name} (type {hull_type_id}, group {hull_group_id}): restricted to groups {allowed_groups:?} or types {allowed_types:?}"
            ),
            Self::RigSizeMismatch {
                name,
                module_rig_size,
                hull_rig_size,
                hull_name,
            } => write!(
                f,
                "Rig size mismatch for {name}: module rigSize {module_rig_size} != hull rigSize {hull_rig_size} on {hull_name}"
            ),
            Self::MissingRequiredSkill {
                skill_type_id,
                required_level,
                trained_level,
                module_name,
                module_type_id,
            } => write!(
                f,
                "Missing required skill {skill_type_id} level {required_level} (trained: {trained_level}) for module {module_name} (type {module_type_id})"
            ),
            Self::InsufficientCalibration { need, available } => {
                write!(f, "Insufficient Calibration: need {need}, available {available}")
            }
            Self::InsufficientCpu { need, available } => {
                write!(f, "Insufficient CPU: need {need}, available {available}")
            }
            Self::InsufficientPowergrid { need, available } => {
                write!(f, "Insufficient Powergrid: need {need}, available {available}")
            }
            Self::ModuleBurnedOut { item_id } => write!(
                f,
                "ModuleBurnedOut: module {item_id} is burned out (100% heat damage) and must be repaired before onlining"
            ),
            Self::ModuleNotFitted { item_id } => write!(f, "Module {item_id} is not fitted"),
            Self::NonToggleableSlot {
                item_id,
                flag_id,
                taking_offline: true,
            } => write!(
                f,
                "Cannot take module {item_id} in non-rack slot {flag_id} offline: rigs and subsystems cannot be toggled online or offline"
            ),
            Self::NonToggleableSlot {
                item_id,
                flag_id,
                taking_offline: false,
            } => write!(
                f,
                "Cannot toggle online state for module {item_id} in non-rack slot {flag_id}: rigs and subsystems cannot be toggled online or offline"
            ),
            Self::SubsystemHasFittedModules => f.write_str(
                "SubsystemHasFittedModules: Cannot unfit subsystem while modules occupy its slots",
            ),
            Self::ModuleOffline { activating: true } => {
                f.write_str("Cannot activate an offline module")
            }
            Self::ModuleOffline { activating: false } => f.write_str("Module is offline"),
            Self::NotInHeatRack { flag_id } => {
                write!(f, "Module on flag {flag_id} is not in a heat rack")
            }
            Self::NotTacticalDestroyer {
                hull_name,
                type_id,
                group_id,
            } => write!(
                f,
                "Ship {hull_name} (type {type_id}, group {group_id}) is not a Tactical Destroyer (group 1305)"
            ),
            Self::UnknownStanceType { stance_type_id } => {
                write!(f, "Unknown stance type {stance_type_id}")
            }
            Self::NotTacticalDestroyerStance {
                name,
                stance_type_id,
                group_id,
            } => write!(
                f,
                "Type {name} ({stance_type_id}, group {group_id}) is not a Tactical Destroyer stance (group 1306)"
            ),
            Self::StanceHullMismatch {
                stance_name,
                stance_type_id,
                hull_name,
                hull_type_id,
            } => write!(
                f,
                "Stance {stance_name} ({stance_type_id}) does not belong to hull {hull_name} ({hull_type_id})"
            ),
            Self::StanceSwitchCooldownActive { remaining_ms } => write!(
                f,
                "StanceSwitchCooldownActive: {remaining_ms}ms remaining before next stance switch"
            ),
        }
    }
}

impl std::error::Error for FittingError {}

/// Returns `true` iff `flag_id` is a low/med/high rack module slot (`11..=34`) that
/// supports online/offline toggling (`#1675`). Rigs (`92..=99`), T3C subsystems
/// (`125..=132`), and structure service slots (`164..=171`) cannot be toggled via
/// ship online/offline APIs.
pub const fn is_toggleable_module_slot_flag(flag_id: u16) -> bool {
    matches!(
        eve_sde::classification::classify_slot_flag(flag_id),
        eve_sde::classification::SlotKind::Low
            | eve_sde::classification::SlotKind::Med
            | eve_sde::classification::SlotKind::High
    )
}

impl ShipFittingEngine {
    /// Evaluates `(available_calibration, incoming_cal_need)` for fitting `module_item_id`
    /// (`CMB-81`), matching EVE's `upgradeLoad <= upgradeCapacity` rule:
    ///
    /// 1. Evaluates total ship `UPGRADE_CAPACITY` with all effect-`2663` (`rigSlot`) `ModSub`
    ///    modifiers stripped (`(base + mod_add) * post_mul`) while reusing `self.ship` only when
    ///    `has_fresh_evaluation()` holds or no evaluation has ever run (`has_never_evaluated()`).
    /// 2. Evaluates all other fitted rigs (online or offline) and the incoming candidate rig
    ///    (with its `dynamic_attributes`, in `ModuleState::Online`) through Dogma on a trial clone
    ///    so every `UPGRADE_COST` reflects active Dogma modifiers.
    /// 3. Returns `(total_capacity - other_rigs_evaluated_load, incoming_evaluated_cal_need)`.
    fn evaluated_calibration_budget_and_cost(
        &self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        dynamic_attributes: &HashMap<AttributeId, f64>,
        sde: &SdeRegistry,
    ) -> (f64, f64) {
        let manual_pre_eval_ship = self.has_never_evaluated() && !self.ship.modifiers.is_empty();

        let mut cal_ship = if !manual_pre_eval_ship && self.modules.contains_key(&module_item_id) {
            let mut excl_trial = self.clone_for_trial();
            excl_trial.modules.remove(&module_item_id);
            excl_trial.evaluated_context(sde).ship
        } else if self.has_fresh_evaluation() || manual_pre_eval_ship {
            self.ship.clone()
        } else {
            self.evaluated_context(sde).ship
        };

        // Strip all effect-2663 (`rigSlot`) `ModSub` modifiers so `total_capacity` computes
        // `(base + mod_add) * post_mul` independently of rig count or fitting order.
        cal_ship.modifiers.retain(|md| {
            !(md.target_attribute_id == attr_ids::UPGRADE_CAPACITY
                && md.effect_id == Some(2663)
                && md.operator == ModifierOperator::ModSub)
        });
        let total_capacity = cal_ship.get_attribute(attr_ids::UPGRADE_CAPACITY, sde);

        // Evaluate Dogma `UPGRADE_COST` for all other fitted rigs (promoting offline rigs to
        // `Online`) AND for the incoming candidate rig with its `dynamic_attributes`.
        let mut cost_trial = self.clone_for_trial();
        let other_rig_ids: Vec<i64> = cost_trial
            .modules
            .values()
            .filter(|m| m.item_id != module_item_id && RIG_SLOT_FLAG_RANGE.contains(&m.flag_id))
            .map(|m| m.item_id)
            .collect();
        for &rid in &other_rig_ids {
            if let Some(m) = cost_trial.modules.get_mut(&rid) {
                m.state = ModuleState::Online;
            }
        }
        cost_trial.modules.insert(
            module_item_id,
            FittedModule {
                item_id: module_item_id,
                type_id: module_type_id,
                flag_id,
                state: ModuleState::Online,
                damage_hp: 0.0,
                max_hp: DEFAULT_MODULE_MAX_HP,
                charge_type_id: None,
                charge_quantity: 0,
                dynamic_attribute_overrides: dynamic_attributes.clone(),
            },
        );
        let cost_ctx = cost_trial.evaluated_context(sde);

        let mut other_rig_load = 0.0_f64;
        let mut incoming_cal_need = 0.0_f64;
        for item in &cost_ctx.ship_located_items {
            if item.item_id == module_item_id {
                incoming_cal_need = item.get_attribute(attr_ids::UPGRADE_COST, sde);
            } else if other_rig_ids.contains(&item.item_id) {
                other_rig_load += item.get_attribute(attr_ids::UPGRADE_COST, sde);
            }
        }

        (total_capacity - other_rig_load, incoming_cal_need)
    }

    /// Typed counterpart to [`Self::fit_module_with_state`] returning [`FittingError`] (`CMB-58`).
    pub fn fit_module_with_state_typed(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        online: bool,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.fit_module_with_state_and_overrides_typed(
            module_item_id,
            module_type_id,
            flag_id,
            online,
            &HashMap::new(),
            sde,
        )
    }

    /// Fits a module into a slot with the specified online state (`online == true` checks CPU & PG,
    /// `online == false` fits into `ModuleState::Offline` without CPU/PG checks).
    pub fn fit_module_with_state(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        online: bool,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.fit_module_with_state_typed(module_item_id, module_type_id, flag_id, online, sde)
            .map_err(|e| e.to_string())
    }

    fn fit_module_with_state_and_overrides_typed(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        online: bool,
        dynamic_attributes: &HashMap<AttributeId, f64>,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        let mod_type = sde
            .types
            .get(&module_type_id)
            .ok_or(FittingError::UnknownModuleType {
                type_id: module_type_id,
            })?;
        let hull_type = sde
            .types
            .get(&self.ship.type_id)
            .ok_or(FittingError::UnknownShipHullType {
                type_id: self.ship.type_id,
            })?;

        if mod_type.category_id != 7 && mod_type.category_id != 32 {
            return Err(FittingError::NotFittable {
                name: mod_type.name.clone(),
                type_id: module_type_id,
                category_id: mod_type.category_id,
            });
        }
        if mod_type.effect_ids.is_empty() {
            return Err(FittingError::NoFittingSlotEffects {
                name: mod_type.name.clone(),
                type_id: module_type_id,
            });
        }

        if self
            .modules
            .values()
            .any(|m| m.flag_id == flag_id && m.item_id != module_item_id)
        {
            return Err(FittingError::SlotOccupied { flag_id });
        }

        // Validate subsystem slot (attribute 1366: subSystemSlot)
        if let Some(&req_slot_f) = mod_type.default_attributes.get(&ATTR_SUBSYSTEM_SLOT) {
            let req_slot = req_slot_f as u16;
            if flag_id != req_slot {
                return Err(FittingError::SubsystemSlotMismatch {
                    name: mod_type.name.clone(),
                    type_id: module_type_id,
                    required_flag: req_slot,
                    actual_flag: flag_id,
                });
            }
        }

        // Unconditionally validate module slot-type effect against target flag range
        let (req_eff, eff_name) = if LOW_SLOT_FLAG_RANGE.contains(&flag_id) {
            (11_u16, "loPower")
        } else if MED_SLOT_FLAG_RANGE.contains(&flag_id) {
            (13_u16, "medPower")
        } else if HIGH_SLOT_FLAG_RANGE.contains(&flag_id) {
            (12_u16, "hiPower")
        } else if RIG_SLOT_FLAG_RANGE.contains(&flag_id) {
            (2663_u16, "rigSlot")
        } else if SUBSYSTEM_SLOT_FLAG_RANGE.contains(&flag_id) {
            (3772_u16, "subSystem")
        } else {
            return Err(FittingError::InvalidSlotFlag { flag_id });
        };
        if !mod_type.effect_ids.contains(&req_eff) {
            return Err(FittingError::MissingSlotEffect {
                name: mod_type.name.clone(),
                type_id: module_type_id,
                required_effect_id: req_eff,
                effect_name: eff_name,
                flag_id,
            });
        }

        // Unconditionally validate slot index against ship low/med/high/rig/subsystem slot capacity on the hull
        let (slot_idx, max_slots) = if LOW_SLOT_FLAG_RANGE.contains(&flag_id) {
            (
                flag_id - *LOW_SLOT_FLAG_RANGE.start(),
                self.ship.get_attribute(attr_ids::LOW_SLOTS, sde).max(0.0) as u16,
            )
        } else if MED_SLOT_FLAG_RANGE.contains(&flag_id) {
            (
                flag_id - *MED_SLOT_FLAG_RANGE.start(),
                self.ship.get_attribute(attr_ids::MED_SLOTS, sde).max(0.0) as u16,
            )
        } else if HIGH_SLOT_FLAG_RANGE.contains(&flag_id) {
            (
                flag_id - *HIGH_SLOT_FLAG_RANGE.start(),
                self.ship.get_attribute(attr_ids::HI_SLOTS, sde).max(0.0) as u16,
            )
        } else if RIG_SLOT_FLAG_RANGE.contains(&flag_id) {
            (
                flag_id - *RIG_SLOT_FLAG_RANGE.start(),
                self.ship.get_attribute(attr_ids::RIG_SLOTS, sde).max(0.0) as u16,
            )
        } else {
            (
                flag_id - *SUBSYSTEM_SLOT_FLAG_RANGE.start(),
                if hull_type.group_id == GROUP_STRATEGIC_CRUISER {
                    4
                } else {
                    0
                },
            )
        };
        if slot_idx >= max_slots {
            return Err(FittingError::SlotCapacityExceeded {
                flag_id,
                slot_index: slot_idx,
                max_slots,
                hull_name: hull_type.name.clone(),
            });
        }

        // Unconditionally validate turret (effect 42) and launcher (effect 40) hardpoint limits on the ship hull
        if mod_type.effect_ids.contains(&42) {
            let max_turrets = self
                .ship
                .get_attribute(attr_ids::TURRET_SLOTS_LEFT, sde)
                .max(0.0) as usize;
            let fitted_turrets = self
                .modules
                .values()
                .filter(|m| {
                    m.item_id != module_item_id
                        && sde
                            .types
                            .get(&m.type_id)
                            .map(|t| t.effect_ids.contains(&42))
                            .unwrap_or(false)
                })
                .count();
            if fitted_turrets >= max_turrets {
                return Err(FittingError::InsufficientTurretHardpoints {
                    hull_name: hull_type.name.clone(),
                    fitted: fitted_turrets,
                    limit: max_turrets,
                });
            }
        }
        if mod_type.effect_ids.contains(&40) {
            let max_launchers = self
                .ship
                .get_attribute(attr_ids::LAUNCHER_SLOTS_LEFT, sde)
                .max(0.0) as usize;
            let fitted_launchers = self
                .modules
                .values()
                .filter(|m| {
                    m.item_id != module_item_id
                        && sde
                            .types
                            .get(&m.type_id)
                            .map(|t| t.effect_ids.contains(&40))
                            .unwrap_or(false)
                })
                .count();
            if fitted_launchers >= max_launchers {
                return Err(FittingError::InsufficientLauncherHardpoints {
                    hull_name: hull_type.name.clone(),
                    fitted: fitted_launchers,
                    limit: max_launchers,
                });
            }
        }

        // Validate maxGroupFitted (attribute 1548 or 1544)
        if let Some(&limit_f) = mod_type
            .default_attributes
            .get(&1548)
            .or_else(|| mod_type.default_attributes.get(&1544))
        {
            let limit = limit_f as usize;
            let group_fitted = self
                .modules
                .values()
                .filter(|m| m.item_id != module_item_id)
                .filter(|m| {
                    sde.types
                        .get(&m.type_id)
                        .map(|t| t.group_id == mod_type.group_id)
                        .unwrap_or(false)
                })
                .count();
            if group_fitted >= limit {
                return Err(FittingError::MaxGroupFittedExceeded {
                    name: mod_type.name.clone(),
                    group_id: mod_type.group_id,
                    limit,
                    fitted: group_fitted,
                });
            }
        }

        // Validate maxTypeFitted (attribute 2431 or 1544)
        if let Some(&limit_f) = mod_type
            .default_attributes
            .get(&2431)
            .or_else(|| {
                if mod_type.default_attributes.contains_key(&1548) {
                    mod_type.default_attributes.get(&1544)
                } else {
                    None
                }
            })
        {
            let limit = limit_f as usize;
            let type_fitted = self
                .modules
                .values()
                .filter(|m| m.item_id != module_item_id && m.type_id == module_type_id)
                .count();
            if type_fitted >= limit {
                return Err(FittingError::MaxTypeFittedExceeded {
                    name: mod_type.name.clone(),
                    type_id: module_type_id,
                    limit,
                    fitted: type_fitted,
                });
            }
        }

        // Validate maxGroupOnline (attribute 978 or attribute 763 for propulsion) if online
        if online {
            self.check_max_group_online_typed(module_item_id, mod_type, sde)?;
        }

        // Validate hull group/type restrictions (canFitShipGroup01..20, canFitShipType1..12)
        let group_attrs = [
            1298_u16, 1299, 1300, 1301, 1872, 1879, 1880, 1881, 2065, 2396, 2476, 2477, 2478,
            2479, 2480, 2481, 2482, 2483, 2484, 2485,
        ];
        let type_attrs = [
            1302_u16, 1303, 1304, 1305, 1380, 1944, 2103, 2463, 2486, 2487, 2488, 2758, 5948,
        ];
        let allowed_groups: Vec<u32> = group_attrs
            .into_iter()
            .filter_map(|aid| mod_type.default_attributes.get(&aid).copied())
            .filter(|&v| v > 0.0)
            .map(|v| v as u32)
            .collect();
        let allowed_types: Vec<TypeId> = type_attrs
            .into_iter()
            .filter_map(|aid| mod_type.default_attributes.get(&aid).copied())
            .filter(|&v| v > 0.0)
            .map(|v| v as TypeId)
            .collect();
        if (!allowed_groups.is_empty() || !allowed_types.is_empty())
            && !allowed_groups.contains(&hull_type.group_id)
            && !allowed_types.contains(&self.ship.type_id)
        {
            return Err(FittingError::ShipHullRestriction {
                name: mod_type.name.clone(),
                type_id: module_type_id,
                hull_name: hull_type.name.clone(),
                hull_type_id: self.ship.type_id,
                hull_group_id: hull_type.group_id,
                allowed_groups,
                allowed_types,
            });
        }

        // Validate rigSize (1547) on rigs against hull rigSize
        let hull_rig_size = self.ship.get_attribute(attr_ids::RIG_SIZE, sde).max(0.0) as u32;
        if mod_type.effect_ids.contains(&2663)
            || mod_type.default_attributes.contains_key(&attr_ids::RIG_SIZE)
        {
            let mod_rig_size = mod_type
                .default_attributes
                .get(&attr_ids::RIG_SIZE)
                .copied()
                .unwrap_or(0.0) as u32;
            if mod_rig_size == 0 || mod_rig_size != hull_rig_size {
                return Err(FittingError::RigSizeMismatch {
                    name: mod_type.name.clone(),
                    module_rig_size: mod_rig_size,
                    hull_rig_size,
                    hull_name: hull_type.name.clone(),
                });
            }
        }

        // Validate required character skills only when bringing/fitting online
        if online {
            self.check_required_skills_typed(
                module_type_id,
                &mod_type.name,
                &mod_type.default_attributes,
            )?;
        }

        // Validate calibration (for rigs) using evaluated UPGRADE_CAPACITY and Dogma-evaluated UPGRADE_COST (`CMB-81`)
        let check_calibration = RIG_SLOT_FLAG_RANGE.contains(&flag_id)
            || mod_type.effect_ids.contains(&2663)
            || dynamic_attributes.contains_key(&attr_ids::UPGRADE_COST)
            || mod_type.default_attributes.contains_key(&attr_ids::UPGRADE_COST);
        if check_calibration {
            let (available, cal_need) = self.evaluated_calibration_budget_and_cost(
                module_item_id,
                module_type_id,
                flag_id,
                dynamic_attributes,
                sde,
            );
            if cal_need > 0.0 && cal_need > available + 1e-6 {
                return Err(FittingError::InsufficientCalibration {
                    need: cal_need,
                    available,
                });
            }
        }

        // Reject onlining burned-out fitted modules before mutating
        if online {
            if let Some(existing) = self.modules.get(&module_item_id) {
                if existing.max_hp > 0.0 && existing.damage_hp >= existing.max_hp - 1e-6 {
                    return Err(FittingError::ModuleBurnedOut {
                        item_id: module_item_id,
                    });
                }
            }
        }

        // Atomic trial-clone & swap validation (`CMB-57`): failed CPU/PG checks never mutate `self`.
        let mut trial = self.clone_for_trial();
        let prev_entry = trial.modules.remove(&module_item_id);
        trial.pending_overload_modules.remove(&module_item_id);
        let prev_damage_hp = prev_entry.as_ref().map(|p| p.damage_hp).unwrap_or(0.0);
        let prev_max_hp = prev_entry
            .as_ref()
            .map(|p| p.max_hp)
            .unwrap_or(DEFAULT_MODULE_MAX_HP);
        trial.recalculate_stats(sde);
        let prev_load_cpu = trial.ship.get_attribute(attr_ids::CPU_LOAD, sde);
        let prev_load_pg = trial.ship.get_attribute(attr_ids::POWER_LOAD, sde);
        let cpu_avail = trial.ship.get_attribute(attr_ids::CPU_OUTPUT, sde) - prev_load_cpu;
        let pg_avail = trial.ship.get_attribute(attr_ids::POWER_OUTPUT, sde) - prev_load_pg;

        trial.modules.insert(
            module_item_id,
            FittedModule {
                item_id: module_item_id,
                type_id: module_type_id,
                flag_id,
                state: if online {
                    ModuleState::Online
                } else {
                    ModuleState::Offline
                },
                damage_hp: prev_damage_hp,
                max_hp: prev_max_hp,
                charge_type_id: None,
                charge_quantity: 0,
                dynamic_attribute_overrides: dynamic_attributes.clone(),
            },
        );
        trial.recalculate_stats(sde);

        if online {
            trial.check_cpu_pg_load_typed(prev_load_cpu, prev_load_pg, cpu_avail, pg_avail, sde)?;
        }
        *self = trial;
        Ok(())
    }

    fn check_max_group_online_typed(
        &self,
        module_item_id: i64,
        mod_type: &eve_sde::InvType,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        let mut max_group_online = mod_type
            .default_attributes
            .get(&978)
            .copied()
            .or_else(|| {
                if mod_type.group_id == 46 {
                    mod_type.default_attributes.get(&763).copied().or(Some(1.0))
                } else {
                    None
                }
            })
            .filter(|&limit| limit > 0.0);
        if mod_type.group_id == 1770 {
            if let Some(ref mut limit) = max_group_online {
                let rig_bonus: f64 = self
                    .modules
                    .values()
                    .filter(|m| m.item_id != module_item_id && m.state != ModuleState::Offline)
                    .filter_map(|m| sde.types.get(&m.type_id))
                    .filter(|t| t.effect_ids.contains(&6766))
                    .map(|t| t.default_attributes.get(&2542).copied().unwrap_or(1.0))
                    .sum();
                *limit += rig_bonus;
            }
        }
        if let Some(limit) = max_group_online {
            if limit > 0.0 {
                let online_count = self
                    .modules
                    .values()
                    .filter(|m| m.item_id != module_item_id && m.state != ModuleState::Offline)
                    .filter(|m| {
                        sde.types
                            .get(&m.type_id)
                            .map(|t| t.group_id == mod_type.group_id)
                            .unwrap_or(false)
                    })
                    .count();
                if (online_count as f64) >= limit {
                    return Err(FittingError::MaxGroupOnlineExceeded {
                        name: mod_type.name.clone(),
                        group_id: mod_type.group_id,
                        limit,
                    });
                }
            }
        }
        Ok(())
    }

    fn check_cpu_pg_load_typed(
        &self,
        prev_load_cpu: f64,
        prev_load_pg: f64,
        cpu_avail: f64,
        pg_avail: f64,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        let cpu_load = self.ship.get_attribute(attr_ids::CPU_LOAD, sde);
        let cpu_out = self.ship.get_attribute(attr_ids::CPU_OUTPUT, sde);
        if cpu_load > cpu_out + 1e-6 {
            let cpu_need = cpu_load - prev_load_cpu;
            return Err(FittingError::InsufficientCpu {
                need: cpu_need,
                available: cpu_avail,
            });
        }
        let pg_load = self.ship.get_attribute(attr_ids::POWER_LOAD, sde);
        let pg_out = self.ship.get_attribute(attr_ids::POWER_OUTPUT, sde);
        if pg_load > pg_out + 1e-6 {
            let pg_need = pg_load - prev_load_pg;
            return Err(FittingError::InsufficientPowergrid {
                need: pg_need,
                available: pg_avail,
            });
        }
        Ok(())
    }

    /// Typed counterpart to [`Self::fit_and_online_module`] returning [`FittingError`] (`CMB-58`).
    pub fn fit_and_online_module_typed(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.fit_module_with_state_typed(module_item_id, module_type_id, flag_id, true, sde)
    }

    /// Fits and brings a module online, validating slot effects, hull slot counts, turret/launcher
    /// hardpoints, hull/group restrictions, rig/charge size classes, character skills, and CPU/PG/Calibration.
    pub fn fit_and_online_module(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.fit_and_online_module_typed(module_item_id, module_type_id, flag_id, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed alias for [`Self::fit_and_online_module_typed`] (`CMB-58`).
    pub fn fit_module_typed(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.fit_and_online_module_typed(module_item_id, module_type_id, flag_id, sde)
    }

    /// Alias for `fit_and_online_module`.
    pub fn fit_module(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.fit_and_online_module(module_item_id, module_type_id, flag_id, sde)
    }

    /// Typed counterpart to [`Self::fit_module_with_dynamic_attributes`] returning [`FittingError`] (`CMB-57`, `CMB-58`).
    pub fn fit_module_with_dynamic_attributes_typed(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        online: bool,
        dynamic_attributes: HashMap<AttributeId, f64>,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.fit_module_with_state_and_overrides_typed(
            module_item_id,
            module_type_id,
            flag_id,
            online,
            &dynamic_attributes,
            sde,
        )
    }

    /// Fits a module with dynamic attributes (e.g. Abyssal Mutaplasmid roll) and brings it online,
    /// validating slot effects, hull restrictions, CPU/PG, and calibration against mutated attributes.
    pub fn fit_module_with_dynamic_attributes(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        online: bool,
        dynamic_attributes: HashMap<AttributeId, f64>,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.fit_module_with_dynamic_attributes_typed(
            module_item_id,
            module_type_id,
            flag_id,
            online,
            dynamic_attributes,
            sde,
        )
        .map_err(|e| e.to_string())
    }

    /// Validates required character skills (`requiredSkill1..6`) for fitting/onlining a module.
    fn check_required_skills_typed(
        &self,
        module_type_id: TypeId,
        mod_name: &str,
        default_attributes: &HashMap<u16, f64>,
    ) -> Result<(), FittingError> {
        for i in 0..REQUIRED_SKILL_ATTR_IDS.len() {
            let skill_attr = REQUIRED_SKILL_ATTR_IDS[i];
            let level_attr = REQUIRED_SKILL_LEVEL_ATTR_IDS[i];
            if let Some(&req_skill_f) = default_attributes.get(&skill_attr) {
                let req_skill_id = req_skill_f as TypeId;
                if req_skill_id > 0 {
                    let req_level = default_attributes
                        .get(&level_attr)
                        .copied()
                        .unwrap_or(1.0)
                        .max(1.0) as u8;
                    let trained_level = self
                        .character_skills
                        .get(&req_skill_id)
                        .copied()
                        .unwrap_or(0);
                    if trained_level < req_level {
                        return Err(FittingError::MissingRequiredSkill {
                            skill_type_id: req_skill_id,
                            required_level: req_level,
                            trained_level,
                            module_name: mod_name.to_string(),
                            module_type_id,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns true if the pilot satisfies `requiredSkill1..6` on `module_type_id`.
    pub fn has_required_skills_for_type(&self, module_type_id: TypeId, sde: &SdeRegistry) -> bool {
        let Some(mod_type) = sde.types.get(&module_type_id) else {
            return false;
        };
        self.check_required_skills_typed(
            module_type_id,
            &mod_type.name,
            &mod_type.default_attributes,
        )
        .is_ok()
    }

    /// Typed counterpart to [`Self::set_module_online`] returning [`FittingError`] (`CMB-58`).
    pub fn set_module_online_typed(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.set_module_online_inner_typed(module_item_id, sde, true, false)
    }

    /// Brings a fitted low/med/high rack module (`11..=34`) online, checking skills, burnout,
    /// `maxGroupOnline`, and ship CPU/PG load (`#1675`). Rejects rigs and T3C subsystems.
    pub fn set_module_online(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.set_module_online_typed(module_item_id, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::set_module_online_skip_skills`] returning [`FittingError`] (`CMB-58`).
    pub fn set_module_online_skip_skills_typed(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.set_module_online_inner_typed(module_item_id, sde, false, false)
    }

    /// Brings a fitted low/med/high rack module (`11..=34`) online without re-checking skills
    /// while still enforcing burnout, `maxGroupOnline`, and CPU/PG (`#1675`). Rejects rigs
    /// and T3C subsystems.
    pub fn set_module_online_skip_skills(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.set_module_online_skip_skills_typed(module_item_id, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::online_fitted_slot_for_fit_or_rebuild`] returning [`FittingError`] (`CMB-58`).
    pub fn online_fitted_slot_for_fit_or_rebuild_typed(
        &mut self,
        module_item_id: i64,
        check_skills: bool,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.set_module_online_inner_typed(module_item_id, sde, check_skills, true)
    }

    /// Brings an already-fitted ship slot online during snapshot rebuild or item fitting,
    /// including passive rigs and T3C subsystems whose online state cannot be toggled by players.
    pub fn online_fitted_slot_for_fit_or_rebuild(
        &mut self,
        module_item_id: i64,
        check_skills: bool,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.online_fitted_slot_for_fit_or_rebuild_typed(module_item_id, check_skills, sde)
            .map_err(|e| e.to_string())
    }

    fn set_module_online_inner_typed(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
        check_skills: bool,
        allow_passive_slots: bool,
    ) -> Result<(), FittingError> {
        let mod_type_id = {
            let m = self
                .modules
                .get(&module_item_id)
                .ok_or(FittingError::ModuleNotFitted {
                    item_id: module_item_id,
                })?;
            if !allow_passive_slots && !is_toggleable_module_slot_flag(m.flag_id) {
                return Err(FittingError::NonToggleableSlot {
                    item_id: module_item_id,
                    flag_id: m.flag_id,
                    taking_offline: false,
                });
            }
            if m.max_hp > 0.0 && m.damage_hp >= m.max_hp - 1e-6 {
                return Err(FittingError::ModuleBurnedOut {
                    item_id: module_item_id,
                });
            }
            m.type_id
        };
        let mod_type = sde
            .types
            .get(&mod_type_id)
            .ok_or(FittingError::UnknownModuleType {
                type_id: mod_type_id,
            })?;
        if check_skills {
            self.check_required_skills_typed(
                mod_type_id,
                &mod_type.name,
                &mod_type.default_attributes,
            )?;
        }
        self.check_max_group_online_typed(module_item_id, mod_type, sde)?;

        let prev_load_cpu = self.ship.get_attribute(attr_ids::CPU_LOAD, sde);
        let prev_load_pg = self.ship.get_attribute(attr_ids::POWER_LOAD, sde);
        let cpu_avail = self.ship.get_attribute(attr_ids::CPU_OUTPUT, sde) - prev_load_cpu;
        let pg_avail = self.ship.get_attribute(attr_ids::POWER_OUTPUT, sde) - prev_load_pg;

        // Atomic trial-clone & swap validation (`CMB-57`).
        let mut trial = self.clone_for_trial();
        if let Some(m) = trial.modules.get_mut(&module_item_id) {
            m.state = ModuleState::Online;
        }
        trial.pending_overload_modules.remove(&module_item_id);
        trial.recalculate_stats(sde);
        trial.check_cpu_pg_load_typed(prev_load_cpu, prev_load_pg, cpu_avail, pg_avail, sde)?;
        *self = trial;
        Ok(())
    }

    /// Automatically forces excess online modules offline when CPU or Powergrid usage exceeds output
    /// (e.g., after offlining or unfitting a Co-Processor, RCU, ACR rig, or T3C Subsystem).
    /// Returns the item IDs of any modules that were forced offline.
    pub fn enforce_post_unfit_or_offline_constraints(&mut self, sde: &SdeRegistry) -> Vec<i64> {
        let mut forced_offline = Vec::new();
        while self.ship.get_attribute(attr_ids::CPU_LOAD, sde)
            > self.ship.get_attribute(attr_ids::CPU_OUTPUT, sde) + 1e-4
            || self.ship.get_attribute(attr_ids::POWER_LOAD, sde)
                > self.ship.get_attribute(attr_ids::POWER_OUTPUT, sde) + 1e-4
        {
            // Prefer offlining high/med slot modules (19..=34) with the highest CPU+PG load first,
            // then low slot modules (11..=18). Never offline rigs (92..=99) or subsystems (125..=132).
            let mut candidates: Vec<(i64, u8, f64)> = self
                .modules
                .values()
                .filter(|m| {
                    m.state != ModuleState::Offline && is_toggleable_module_slot_flag(m.flag_id)
                })
                .map(|m| {
                    let priority = if (27..=34).contains(&m.flag_id) {
                        0u8
                    } else if (19..=26).contains(&m.flag_id) {
                        1u8
                    } else {
                        2u8
                    };
                    let (cpu, pg) = sde
                        .types
                        .get(&m.type_id)
                        .map(|t| {
                            (
                                t.default_attributes.get(&attr_ids::CPU).copied().unwrap_or(0.0),
                                t.default_attributes.get(&attr_ids::POWER).copied().unwrap_or(0.0),
                            )
                        })
                        .unwrap_or((0.0, 0.0));
                    (m.item_id, priority, cpu + pg)
                })
                .collect();
            if candidates.is_empty() {
                break;
            }
            candidates.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal))
                    .then_with(|| b.0.cmp(&a.0))
            });
            let victim_id = candidates[0].0;
            if let Some(m) = self.modules.get_mut(&victim_id) {
                m.state = ModuleState::Offline;
                self.pending_overload_modules.remove(&victim_id);
                forced_offline.push(victim_id);
            }
            self.recalculate_stats(sde);
        }
        forced_offline
    }

    /// Typed counterpart to [`Self::take_module_offline`] returning the item IDs of any
    /// additional online modules forced offline due to post-offline CPU/PG shortfalls (`CMB-58`, `CMB-59`).
    pub fn take_module_offline_typed(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<Vec<i64>, FittingError> {
        let flag_id = self
            .modules
            .get(&module_item_id)
            .ok_or(FittingError::ModuleNotFitted {
                item_id: module_item_id,
            })?
            .flag_id;
        if !is_toggleable_module_slot_flag(flag_id) {
            return Err(FittingError::NonToggleableSlot {
                item_id: module_item_id,
                flag_id,
                taking_offline: true,
            });
        }
        let m = self
            .modules
            .get_mut(&module_item_id)
            .ok_or(FittingError::ModuleNotFitted {
                item_id: module_item_id,
            })?;
        m.state = ModuleState::Offline;
        self.pending_overload_modules.remove(&module_item_id);
        self.recalculate_stats(sde);
        Ok(self.enforce_post_unfit_or_offline_constraints(sde))
    }

    /// Takes an online fitted low/med/high rack module (`11..=34`) offline, removing its CPU/PG
    /// and online effects. Rejects rigs and T3C subsystems (`#1675`).
    pub fn take_module_offline(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.take_module_offline_typed(module_item_id, sde)
            .map(|_forced_offline| ())
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::unfit_module`] using atomic trial-clone & swap validation
    /// (`CMB-57`, `CMB-58`, `CMB-59`) and returning both the removed module and any modules forced
    /// offline due to post-unfit CPU/PG shortfalls.
    pub fn unfit_module_typed(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<UnfitModuleOutcome, FittingError> {
        if !self.modules.contains_key(&module_item_id) {
            return Err(FittingError::ModuleNotFitted {
                item_id: module_item_id,
            });
        }
        let mut trial = self.clone_for_trial();
        let removed = trial
            .modules
            .remove(&module_item_id)
            .ok_or(FittingError::ModuleNotFitted {
                item_id: module_item_id,
            })?;
        trial.pending_overload_modules.remove(&module_item_id);
        trial.recalculate_stats(sde);
        if SUBSYSTEM_SLOT_FLAG_RANGE.contains(&removed.flag_id) {
            let max_lo = trial.ship.get_attribute(attr_ids::LOW_SLOTS, sde).max(0.0) as u16;
            let max_med = trial.ship.get_attribute(attr_ids::MED_SLOTS, sde).max(0.0) as u16;
            let max_hi = trial.ship.get_attribute(attr_ids::HI_SLOTS, sde).max(0.0) as u16;
            let slot_overflow = trial.modules.values().any(|m| {
                if LOW_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                    (m.flag_id - *LOW_SLOT_FLAG_RANGE.start()) >= max_lo
                } else if MED_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                    (m.flag_id - *MED_SLOT_FLAG_RANGE.start()) >= max_med
                } else if HIGH_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                    (m.flag_id - *HIGH_SLOT_FLAG_RANGE.start()) >= max_hi
                } else {
                    false
                }
            });
            if slot_overflow {
                return Err(FittingError::SubsystemHasFittedModules);
            }
        }
        let forced_offline = trial.enforce_post_unfit_or_offline_constraints(sde);
        *self = trial;
        Ok(UnfitModuleOutcome {
            removed,
            forced_offline,
        })
    }

    /// Unfits a module from the ship and recalculates stats.
    pub fn unfit_module(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<FittedModule, String> {
        self.unfit_module_typed(module_item_id, sde)
            .map(|outcome| outcome.removed)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::load_charge`] returning [`FittingError`] (`CMB-58`).
    pub fn load_charge_typed(
        &mut self,
        module_item_id: i64,
        charge_type_id: TypeId,
        quantity: u32,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        let m = self
            .modules
            .get_mut(&module_item_id)
            .ok_or(FittingError::ModuleNotFitted {
                item_id: module_item_id,
            })?;
        m.charge_type_id = Some(charge_type_id);
        m.charge_quantity = quantity;
        self.recalculate_stats(sde);
        Ok(())
    }

    /// Loads a charge or script into a fitted module and recalculates stats.
    pub fn load_charge(
        &mut self,
        module_item_id: i64,
        charge_type_id: TypeId,
        quantity: u32,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.load_charge_typed(module_item_id, charge_type_id, quantity, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::deactivate_module`] returning [`FittingError`] (`CMB-58`).
    pub fn deactivate_module_typed(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        {
            let mod_entry = self
                .modules
                .get_mut(&module_item_id)
                .ok_or(FittingError::ModuleNotFitted {
                    item_id: module_item_id,
                })?;
            if mod_entry.state == ModuleState::Offline {
                return Err(FittingError::ModuleOffline { activating: false });
            }
            mod_entry.state = ModuleState::Online;
        }
        self.pending_overload_modules.remove(&module_item_id);
        self.recalculate_stats(sde);
        Ok(())
    }

    /// Deactivates an active/overloaded module back to `ModuleState::Online`, removing its active-only modifiers.
    pub fn deactivate_module(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.deactivate_module_typed(module_item_id, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::activate_module`] returning [`FittingError`] (`CMB-58`).
    pub fn activate_module_typed(
        &mut self,
        module_item_id: i64,
        overload: bool,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        {
            let mod_entry = self
                .modules
                .get_mut(&module_item_id)
                .ok_or(FittingError::ModuleNotFitted {
                    item_id: module_item_id,
                })?;
            if mod_entry.state == ModuleState::Offline {
                return Err(FittingError::ModuleOffline { activating: true });
            }
            if mod_entry.damage_hp >= mod_entry.max_hp {
                return Err(FittingError::ModuleBurnedOut {
                    item_id: module_item_id,
                });
            }
            mod_entry.state = if overload {
                ModuleState::Overloaded
            } else {
                ModuleState::Active
            };
        }
        // Clear any queued pre-overload marker once the module is explicitly activated.
        self.pending_overload_modules.remove(&module_item_id);
        self.recalculate_stats(sde);
        Ok(())
    }

    /// Activates or overloads an online module (e.g. 1MN Afterburner II), applying its active modifiers
    /// idempotently without stacking duplicates if called repeatedly.
    pub fn activate_module(
        &mut self,
        module_item_id: i64,
        overload: bool,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.activate_module_typed(module_item_id, overload, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::apply_heat_cycle`] returning [`FittingError`] (`CMB-58`).
    pub fn apply_heat_cycle_typed(
        &mut self,
        module_id: i64,
        heat_gen_rate: f64,
        dissipation_rate: f64,
        cycle_duration_s: f64,
        roll_u: f64,
        sde: &SdeRegistry,
    ) -> Result<HeatDamageReport, FittingError> {
        let (flag_id, rack_idx, base_heat_dmg, has_thermo_mod) = {
            let m = self
                .modules
                .get(&module_id)
                .ok_or(FittingError::ModuleNotFitted { item_id: module_id })?;
            let r_idx = if HIGH_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                0 // High
            } else if MED_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                1 // Med
            } else if LOW_SLOT_FLAG_RANGE.contains(&m.flag_id) {
                2 // Low
            } else {
                return Err(FittingError::NotInHeatRack { flag_id: m.flag_id });
            };
            let mod_state = self.module_state(module_id, sde).unwrap_or_else(|| {
                let mut st = DogmaItemState::from_sde(module_id, m.type_id, sde);
                for (&aid, &val) in &m.dynamic_attribute_overrides {
                    st.base_attributes.insert(aid, val);
                }
                st
            });
            let has_thermo = mod_state
                .modifiers
                .iter()
                .any(|md| md.source_item_id == 28164 && md.target_attribute_id == 1211);
            let eval_heat_dmg = if mod_state.base_attributes.contains_key(&1211) || has_thermo {
                mod_state.get_attribute(1211, sde)
            } else {
                5.0
            };
            (m.flag_id, r_idx, eval_heat_dmg, has_thermo)
        };

        // 1. Advance rack heat
        self.rack_heat[rack_idx] = thermodynamics::step_rack_heat(
            self.rack_heat[rack_idx],
            heat_gen_rate,
            dissipation_rate,
            cycle_duration_s,
        );
        let current_rack_heat = self.rack_heat[rack_idx];

        // 2. Compute effective heat damage to active module (avoid double-applying Thermodynamics)
        let thermo_lvl = self.character_skills.get(&28164).copied().unwrap_or(0); // 28164 = Thermodynamics
        let applied_mod_dmg = if has_thermo_mod {
            base_heat_dmg
        } else {
            thermodynamics::effective_heat_damage(base_heat_dmg, thermo_lvl)
        };

        let mut module_burned = false;
        if let Some(m) = self.modules.get_mut(&module_id) {
            m.damage_hp += applied_mod_dmg;
            if m.damage_hp >= m.max_hp {
                m.damage_hp = m.max_hp;
                m.state = ModuleState::Offline;
                self.pending_overload_modules.remove(&module_id);
                module_burned = true;
            }
        }

        // 3. Roll damage to adjacent modules in the same rack with independent per-slot rolls
        let mut adjacent_reports = Vec::new();
        let other_modules: Vec<(i64, u16)> = self
            .modules
            .values()
            .filter(|m| m.item_id != module_id)
            .filter(|m| match rack_idx {
                0 => HIGH_SLOT_FLAG_RANGE.contains(&m.flag_id),
                1 => MED_SLOT_FLAG_RANGE.contains(&m.flag_id),
                2 => LOW_SLOT_FLAG_RANGE.contains(&m.flag_id),
                _ => false,
            })
            .map(|m| (m.item_id, m.flag_id))
            .collect();

        for (adj_id, adj_flag) in other_modules {
            let slot_dist = (adj_flag as isize - flag_id as isize).unsigned_abs();
            let prob = thermodynamics::heat_damage_probability(current_rack_heat, slot_dist, 0.5);
            let slot_roll = thermodynamics::per_slot_heat_roll(roll_u, adj_id);
            if slot_roll < prob {
                let adj_dmg = thermodynamics::effective_heat_damage(base_heat_dmg * 0.5, thermo_lvl);
                let mut adj_burned = false;
                if let Some(am) = self.modules.get_mut(&adj_id) {
                    am.damage_hp += adj_dmg;
                    if am.damage_hp >= am.max_hp {
                        am.damage_hp = am.max_hp;
                        am.state = ModuleState::Offline;
                        self.pending_overload_modules.remove(&adj_id);
                        adj_burned = true;
                    }
                }
                adjacent_reports.push((adj_id, adj_dmg, adj_burned));
            }
        }

        self.recalculate_stats(sde);

        Ok(HeatDamageReport {
            rack_heat: current_rack_heat,
            module_damage: applied_mod_dmg,
            module_burned,
            adjacent_damaged_modules: adjacent_reports,
        })
    }

    /// Steps thermodynamics for an overloaded module cycle in a rack (`0 = High, 1 = Med, 2 = Low`).
    /// Generates heat, applies heat damage to the module, rolls damage probability to adjacent modules
    /// in the same rack, and sets burned modules to `ModuleState::Offline` (`feat:fitting.overheat`, `DG-4`).
    pub fn apply_heat_cycle(
        &mut self,
        module_id: i64,
        heat_gen_rate: f64,
        dissipation_rate: f64,
        cycle_duration_s: f64,
        roll_u: f64,
        sde: &SdeRegistry,
    ) -> Result<HeatDamageReport, String> {
        self.apply_heat_cycle_typed(
            module_id,
            heat_gen_rate,
            dissipation_rate,
            cycle_duration_s,
            roll_u,
            sde,
        )
        .map_err(|e| e.to_string())
    }
}

/// Report returned when applying heat cycle damage to a rack and its fitted modules (`feat:fitting.overheat`, `DG-4`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeatDamageReport {
    pub rack_heat: f64,
    pub module_damage: f64,
    pub module_burned: bool,
    pub adjacent_damaged_modules: Vec<(i64, f64, bool)>,
}

/// Thermodynamics formulas (`#29`–`#34`):
/// Rack heat generation, dissipation, slot-distance attenuation $e^{-d}$, and nanite repair paste cost.
pub mod thermodynamics {
    /// Computes rack heat level after `dt_sec` given active heat generation rate and dissipation rate (`#29`–`#30`).
    pub fn step_rack_heat(current_heat: f64, heat_gen_rate: f64, dissipation_rate: f64, dt_sec: f64) -> f64 {
        let target = if heat_gen_rate > 0.0 { 1.0 } else { 0.0 };
        let rate = if heat_gen_rate > 0.0 {
            heat_gen_rate
        } else {
            dissipation_rate
        };
        let next = target + (current_heat - target) * (-rate * dt_sec).exp();
        next.clamp(0.0, 1.0)
    }

    /// Computes slot-distance heat attenuation factor $A(d) = e^{-d_{\text{slots}} \cdot f_{\text{attenuation}}}$ (`#31`).
    pub fn heat_distance_attenuation(slot_distance: usize, attenuation_factor: f64) -> f64 {
        (-(slot_distance as f64) * attenuation_factor).exp()
    }

    /// Computes heat damage probability for a module at slot distance `d` when rack heat is `rack_heat` (`#32`).
    pub fn heat_damage_probability(rack_heat: f64, slot_distance: usize, attenuation_factor: f64) -> f64 {
        (rack_heat * heat_distance_attenuation(slot_distance, attenuation_factor)).clamp(0.0, 1.0)
    }

    /// Computes effective heat damage per cycle after Thermodynamics skill level (`5%` reduction/level, `#33`).
    pub fn effective_heat_damage(base_heat_damage: f64, thermodynamics_level: u8) -> f64 {
        base_heat_damage * (1.0 - 0.05 * (thermodynamics_level.min(5) as f64))
    }

    /// Derives an independent deterministic per-slot roll from a base uniform roll and slot item ID.
    pub fn per_slot_heat_roll(roll_u: f64, slot_item_id: i64) -> f64 {
        let mut h = (slot_item_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        h ^= h >> 30;
        h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        h ^= h >> 27;
        let jitter = (((h & 0xFFFF) as f64) / 65536.0 - 0.5) * 0.08;
        (roll_u + jitter).clamp(0.0, 1.0 - f64::EPSILON)
    }

    /// Computes Nanite Repair Paste quantity required to repair `damaged_hp` on a module (`#34`).
    pub fn nanite_paste_required(damaged_hp: f64, paste_per_hp: f64) -> u32 {
        (damaged_hp.max(0.0) * paste_per_hp).ceil() as u32
    }
}

/// Combat Booster Side-Effect Formulas (`#35`–`#36`):
/// Neurotoxin Control reduces side-effect chance (`5%/lvl`); Neurotoxin Recovery reduces severity (`5%/lvl`).
pub fn evaluate_booster_side_effect(
    base_chance: f64,
    base_penalty_pct: f64,
    neurotoxin_control_level: u8,
    neurotoxin_recovery_level: u8,
    deterministic_roll: f64,
) -> Option<f64> {
    let effective_chance = base_chance * (1.0 - 0.05 * (neurotoxin_control_level.min(5) as f64));
    if deterministic_roll < effective_chance {
        let effective_penalty =
            base_penalty_pct * (1.0 - 0.05 * (neurotoxin_recovery_level.min(5) as f64));
        Some(effective_penalty)
    } else {
        None
    }
}

/// Command Burst `dbuff` Aggregation (`#37`): aggregates multiple active `dbuff` values by `Maximum`, `Minimum`, or `Additive`.
pub fn aggregate_dbuff_values(mode: &str, values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    match mode {
        "Minimum" => values
            .iter()
            .copied()
            .min_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or(0.0),
        "Additive" => values.iter().sum(),
        _ => values
            .iter()
            .copied()
            .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
            .unwrap_or(0.0),
    }
}

/// Abyssal Dynamic Item (`mutaplasmid`) Attribute Rolling (`#38`):
/// Applies linear interpolation $A_{\text{rolled}} = A_{\text{base}} \cdot (M_{\min} + u \cdot (M_{\max} - M_{\min}))$.
pub fn roll_abyssal_attributes(
    base_attributes: &HashMap<AttributeId, f64>,
    ranges: &HashMap<AttributeId, [f64; 2]>,
    unit_rolls: &HashMap<AttributeId, f64>,
) -> HashMap<AttributeId, f64> {
    let mut out = base_attributes.clone();
    for (&attr_id, &[min_mult, max_mult]) in ranges {
        if let Some(&base_val) = base_attributes.get(&attr_id) {
            let u = unit_rolls.get(&attr_id).copied().unwrap_or(0.5).clamp(0.0, 1.0);
            let mult = min_mult + u * (max_mult - min_mult);
            out.insert(attr_id, base_val * mult);
        }
    }
    out
}

impl ShipFittingEngine {
    /// Sets a dynamic attribute override on a fitted module (e.g. Abyssal Mutaplasmid roll) (`feat:dogma.mutaplasmids`, `T-12`).
    pub fn set_module_dynamic_attribute(&mut self, module_item_id: i64, attr_id: AttributeId, value: f64) {
        if let Some(m) = self.modules.get_mut(&module_item_id) {
            m.dynamic_attribute_overrides.insert(attr_id, value);
        }
    }

    /// Sets a dynamic attribute override and recalculates stats (`feat:dogma.mutaplasmids`, `T-12`).
    pub fn set_module_dynamic_attribute_and_recalculate(
        &mut self,
        module_item_id: i64,
        attr_id: AttributeId,
        value: f64,
        sde: &SdeRegistry,
    ) {
        self.set_module_dynamic_attribute(module_item_id, attr_id, value);
        self.recalculate_stats(sde);
    }

    /// Sets multiple dynamic attribute overrides on a fitted module (`feat:dogma.mutaplasmids`, `T-12`).
    pub fn set_module_dynamic_attributes(&mut self, module_item_id: i64, overrides: HashMap<AttributeId, f64>) {
        if let Some(m) = self.modules.get_mut(&module_item_id) {
            m.dynamic_attribute_overrides.extend(overrides);
        }
    }

    /// Sets multiple dynamic attribute overrides and recalculates stats (`feat:dogma.mutaplasmids`, `T-12`).
    pub fn set_module_dynamic_attributes_and_recalculate(
        &mut self,
        module_item_id: i64,
        overrides: HashMap<AttributeId, f64>,
        sde: &SdeRegistry,
    ) {
        self.set_module_dynamic_attributes(module_item_id, overrides);
        self.recalculate_stats(sde);
    }

    /// Adds an active gang burst / command burst effect to this ship (`feat:dogma.gang-bursts`, `T-12`).
    pub fn add_gang_burst(&mut self, burst: GangBurstEffect) {
        self.gang_bursts.push(burst);
    }

    /// Adds an active gang burst effect and recalculates stats (`feat:dogma.gang-bursts`, `T-12`).
    pub fn add_gang_burst_and_recalculate(&mut self, burst: GangBurstEffect, sde: &SdeRegistry) {
        self.gang_bursts.push(burst);
        self.recalculate_stats(sde);
    }

    /// Adds an active gang burst effect and recalculates stats (`feat:dogma.gang-bursts`, `T-12`).
    pub fn apply_gang_burst(&mut self, burst: GangBurstEffect, sde: &SdeRegistry) {
        self.gang_bursts.push(burst);
        self.recalculate_stats(sde);
    }

    /// V24.01 `shipmode/data.pyj` Tactical Destroyer stance mapping:
    /// 1-based stance keys `1 = shipStanceDefense`, `2 = shipStanceSpeed` (Propulsion),
    /// `3 = shipStanceSniper` (Sharpshooter) -> `(hull_type_id, [Defense, Propulsion, Sharpshooter])`.
    const T3D_STANCE_TABLE: &'static [(TypeId, [TypeId; 3])] = &[
        (34317, [34319, 34323, 34321]), // Confessor: Defense, Propulsion, Sharpshooter
        (34562, [34564, 34566, 34570]), // Svipul: Defense, Propulsion, Sharpshooter
        (34828, [35676, 35677, 35678]), // Jackdaw: Defense, Propulsion, Sharpshooter
        (35683, [35686, 35687, 35688]), // Hecate: Defense, Propulsion, Sharpshooter
    ];

    /// Returns the default Tactical Destroyer stance (`group_id == 1306`) for a given T3D hull (`group_id == 1305`) (`feat:ships.ship-stance`).
    pub fn default_t3d_stance_type_id(ship_type_id: TypeId) -> Option<TypeId> {
        Self::T3D_STANCE_TABLE
            .iter()
            .find(|(hull, _)| *hull == ship_type_id)
            .map(|(_, stances)| stances[0])
    }

    /// Returns true if `stance_type_id` (`group_id == 1306`) belongs to the specified Tactical Destroyer `ship_type_id`.
    pub fn t3d_stance_belongs_to_hull(ship_type_id: TypeId, stance_type_id: TypeId) -> bool {
        match Self::T3D_STANCE_TABLE
            .iter()
            .find(|(hull, _)| *hull == ship_type_id)
        {
            Some((_, stances)) => stances.contains(&stance_type_id),
            None => true,
        }
    }

    /// Resolves a V24 `shipStanceMgr.SetShipStance` argument (`1 | 2 | 3` stance key from
    /// `shipmode/data.pyj`, or a direct group-1306 stance `type_id` for internal/compat callers)
    /// into the hull-specific stance `TypeId`. Returns `None` for non-positive/out-of-range
    /// values or when a `1..=3` stance key is requested for a non-T3D hull.
    pub fn resolve_t3d_stance_type_id(
        ship_type_id: TypeId,
        stance_id_or_type_id: i64,
    ) -> Option<TypeId> {
        if stance_id_or_type_id <= 0 {
            return None;
        }
        if (1..=3).contains(&stance_id_or_type_id) {
            return Self::T3D_STANCE_TABLE
                .iter()
                .find(|(hull, _)| *hull == ship_type_id)
                .map(|(_, stances)| stances[(stance_id_or_type_id - 1) as usize]);
        }
        u32::try_from(stance_id_or_type_id).ok()
    }

    /// Returns the V24 `shipmode/data.pyj` 1-based stance key (`1 = Defense`, `2 = Propulsion`,
    /// `3 = Sharpshooter`) for `(ship_type_id, stance_type_id)`, as expected by `OnStanceActive`.
    pub fn t3d_stance_key(ship_type_id: TypeId, stance_type_id: TypeId) -> Option<u8> {
        Self::T3D_STANCE_TABLE
            .iter()
            .find(|(hull, _)| *hull == ship_type_id)
            .and_then(|(_, stances)| {
                stances
                    .iter()
                    .position(|&tid| tid == stance_type_id)
                    .map(|idx| (idx + 1) as u8)
            })
    }

    fn validate_t3d_stance_typed(
        &self,
        stance_type_id: TypeId,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        let hull_type = sde
            .types
            .get(&self.ship.type_id)
            .ok_or(FittingError::UnknownShipHullType {
                type_id: self.ship.type_id,
            })?;
        if hull_type.group_id != GROUP_TACTICAL_DESTROYER {
            return Err(FittingError::NotTacticalDestroyer {
                hull_name: hull_type.name.clone(),
                type_id: self.ship.type_id,
                group_id: hull_type.group_id,
            });
        }
        let stance_type = sde
            .types
            .get(&stance_type_id)
            .ok_or(FittingError::UnknownStanceType { stance_type_id })?;
        if stance_type.group_id != GROUP_TACTICAL_DESTROYER_STANCE {
            return Err(FittingError::NotTacticalDestroyerStance {
                name: stance_type.name.clone(),
                stance_type_id,
                group_id: stance_type.group_id,
            });
        }
        if !Self::t3d_stance_belongs_to_hull(self.ship.type_id, stance_type_id) {
            return Err(FittingError::StanceHullMismatch {
                stance_name: stance_type.name.clone(),
                stance_type_id,
                hull_name: hull_type.name.clone(),
                hull_type_id: self.ship.type_id,
            });
        }
        Ok(())
    }

    /// Typed counterpart to [`Self::set_ship_stance`] returning [`FittingError`] (`CMB-58`).
    pub fn set_ship_stance_typed(
        &mut self,
        stance_type_id: TypeId,
        sde: &SdeRegistry,
    ) -> Result<(), FittingError> {
        self.validate_t3d_stance_typed(stance_type_id, sde)?;
        self.active_stance_type_id = Some(stance_type_id);
        self.recalculate_stats(sde);
        Ok(())
    }

    /// Sets the active Tactical Destroyer stance (`group_id == 1306`) without cooldown check and recalculates ship stats (`feat:ships.ship-stance`).
    pub fn set_ship_stance(
        &mut self,
        stance_type_id: TypeId,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.set_ship_stance_typed(stance_type_id, sde)
            .map_err(|e| e.to_string())
    }

    /// Typed counterpart to [`Self::switch_ship_stance`] returning [`FittingError`] (`CMB-58`).
    pub fn switch_ship_stance_typed(
        &mut self,
        stance_type_id: TypeId,
        now_ms: u64,
        sde: &SdeRegistry,
    ) -> Result<TypeId, FittingError> {
        self.validate_t3d_stance_typed(stance_type_id, sde)?;
        let cooldown_ms = self.ship.get_attribute(ATTR_STANCE_SWITCH_TIME, sde).max(0.0) as u64;
        if self.active_stance_type_id.is_some()
            && self.active_stance_type_id != Some(stance_type_id)
        {
            if let Some(last_ms) = self.last_stance_switch_ms {
                let elapsed = now_ms.saturating_sub(last_ms);
                if elapsed < cooldown_ms {
                    return Err(FittingError::StanceSwitchCooldownActive {
                        remaining_ms: cooldown_ms - elapsed,
                    });
                }
            }
        }
        self.active_stance_type_id = Some(stance_type_id);
        self.last_stance_switch_ms = Some(now_ms);
        self.recalculate_stats(sde);
        Ok(stance_type_id)
    }

    /// Switches the active Tactical Destroyer stance (`group_id == 1306`), enforcing the hull's `stanceSwitchTime` (`1985`, 10,000 ms) cooldown (`feat:ships.ship-stance`).
    pub fn switch_ship_stance(
        &mut self,
        stance_type_id: TypeId,
        now_ms: u64,
        sde: &SdeRegistry,
    ) -> Result<TypeId, String> {
        self.switch_ship_stance_typed(stance_type_id, now_ms, sde)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fit_module_with_dynamic_attributes_atomic_rollback() {
        let sde = SdeRegistry::with_canonical_seed();
        let mut engine = ShipFittingEngine::from_sde(100, 587, &sde);
        engine.set_character_skills(HashMap::from([(3394, 5)])); // Hull Upgrades V for 1236
        assert!(engine.modules.is_empty());

        // 1. Excessive mutated CPU
        let mut dyn_cpu = HashMap::new();
        dyn_cpu.insert(attr_ids::CPU, 9999.0);
        let res_cpu = engine.fit_module_with_dynamic_attributes(101, 1236, 11, true, dyn_cpu, &sde);
        assert!(res_cpu.is_err());
        assert!(engine.modules.is_empty(), "Modules map must remain empty on CPU failure");

        // 2. Excessive mutated PG
        let mut dyn_pg = HashMap::new();
        dyn_pg.insert(attr_ids::POWER, 9999.0);
        let res_pg = engine.fit_module_with_dynamic_attributes(102, 1236, 11, true, dyn_pg, &sde);
        assert!(res_pg.is_err());
        assert!(engine.modules.is_empty(), "Modules map must remain empty on PG failure");

        // 3. Excessive mutated calibration
        let mut dyn_cal = HashMap::new();
        dyn_cal.insert(attr_ids::UPGRADE_COST, 9999.0);
        let res_cal = engine.fit_module_with_dynamic_attributes(103, 30987, 92, false, dyn_cal, &sde);
        assert!(res_cal.is_err());
        assert!(engine.modules.is_empty(), "Modules map must remain empty on calibration failure");

        // 4. Re-fitting an existing item_id with invalid CPU override preserves the original fitted module
        let res_initial_cpu = engine.fit_module_with_state(201, 1236, 11, true, &sde);
        assert!(res_initial_cpu.is_ok(), "Initial fit of module 201 must succeed");
        assert_eq!(
            engine.modules.get(&201).map(|m| m.state),
            Some(ModuleState::Online)
        );
        let count_before_invalid_cpu = engine.modules.len();

        let mut invalid_cpu = HashMap::new();
        invalid_cpu.insert(attr_ids::CPU, 99999.0);
        let res_refit_cpu =
            engine.fit_module_with_dynamic_attributes(201, 1236, 11, true, invalid_cpu, &sde);
        assert!(res_refit_cpu.is_err(), "Refit with excessive CPU must fail");
        assert_eq!(
            engine.modules.len(),
            count_before_invalid_cpu,
            "Modules count must be preserved after failed refit"
        );
        let preserved_mod = engine
            .modules
            .get(&201)
            .expect("Original module 201 must still be present");
        assert_eq!(preserved_mod.type_id, 1236);
        assert_eq!(preserved_mod.state, ModuleState::Online);

        // 5. Re-fitting an existing item_id with invalid calibration override preserves the original fitted rig
        let res_initial_rig = engine.fit_module_with_state(202, 30987, 92, false, &sde);
        assert!(res_initial_rig.is_ok(), "Initial fit of rig 202 must succeed");
        let count_before_invalid_cal = engine.modules.len();

        let mut invalid_cal = HashMap::new();
        invalid_cal.insert(attr_ids::UPGRADE_COST, 99999.0);
        let res_refit_cal =
            engine.fit_module_with_dynamic_attributes(202, 30987, 92, false, invalid_cal, &sde);
        assert!(res_refit_cal.is_err(), "Refit with excessive calibration must fail");
        assert_eq!(
            engine.modules.len(),
            count_before_invalid_cal,
            "Modules count must be preserved after failed calibration refit"
        );
        let preserved_rig = engine
            .modules
            .get(&202)
            .expect("Original rig 202 must still be present");
        assert_eq!(preserved_rig.type_id, 30987);

        // 6. Fitting a rig whose dynamic UPGRADE_COST override is reduced below default succeeds
        // Rifter (587) has UPGRADE_CAPACITY = 400.0.
        // Rig 202 (30987) uses 50.0 calibration, remaining: 350.0.
        // Fit rig 301 (31686, default UPGRADE_COST = 300.0) in slot 93 -> remaining calibration: 50.0.
        let res_rig301 = engine.fit_module_with_state(301, 31686, 93, false, &sde);
        assert!(res_rig301.is_ok(), "Fitting first 300-cal rig must succeed");

        // Rig 302 of type 31686 has default UPGRADE_COST = 300.0 > remaining 50.0 calibration.
        // Fitting at default cost fails:
        let res_fail_default = engine.fit_module_with_state(302, 31686, 94, false, &sde);
        assert!(
            res_fail_default.is_err(),
            "Fitting second 300-cal rig at default cost must fail"
        );

        // Fitting with dynamic override reducing UPGRADE_COST to 40.0 (< 50.0 available) succeeds:
        let mut reduced_cal = HashMap::new();
        reduced_cal.insert(attr_ids::UPGRADE_COST, 40.0);
        let res_reduced_cal =
            engine.fit_module_with_dynamic_attributes(302, 31686, 94, false, reduced_cal, &sde);
        assert!(
            res_reduced_cal.is_ok(),
            "Fitting rig with reduced calibration override must succeed"
        );
        assert!(engine.modules.contains_key(&302));
        assert_eq!(
            engine
                .modules
                .get(&302)
                .unwrap()
                .dynamic_attribute_overrides
                .get(&attr_ids::UPGRADE_COST),
            Some(&40.0)
        );
    }

    #[test]
    fn cmb57_recalculate_stats_is_pure_on_pending_overload_and_unfit_rolls_back_atomically() {
        let mut sde = SdeRegistry::with_canonical_seed();
        let template = sde.types.get(&587).unwrap().clone();
        let make_t = |tid: u32, gid: u32, cid: u32, attrs: &[(u16, f64)], effs: &[u16]| {
            let mut t = template.clone();
            t.type_id = tid;
            t.group_id = gid;
            t.category_id = cid;
            t.name = format!("TestType{tid}");
            t.default_attributes = attrs.iter().copied().collect();
            t.effect_ids = effs.to_vec();
            t
        };
        // T3C hull (group 963) + subsystem granting 2 high slots + high-slot module
        sde.types.insert(
            99_100,
            make_t(
                99_100,
                GROUP_STRATEGIC_CRUISER,
                6,
                &[
                    (attr_ids::CPU_OUTPUT, 500.0),
                    (attr_ids::POWER_OUTPUT, 500.0),
                ],
                &[],
            ),
        );
        sde.types.insert(
            99_101,
            make_t(
                99_101,
                956,
                32,
                &[(ATTR_SUBSYSTEM_SLOT, 125.0), (1374, 2.0)],
                &[3772],
            ),
        );
        sde.types.insert(
            99_102,
            make_t(
                99_102,
                55,
                7,
                &[(attr_ids::CPU, 10.0), (attr_ids::POWER, 10.0)],
                &[16, 12],
            ),
        );

        let mut eng = ShipFittingEngine::from_sde(1, 99_100, &sde);
        eng.fit_and_online_module_typed(10, 99_101, 125, &sde).unwrap();
        eng.fit_and_online_module_typed(11, 99_102, 27, &sde).unwrap();
        assert_eq!(eng.modules[&11].max_hp, DEFAULT_MODULE_MAX_HP);

        // Queue pre-overload on module 11 and add a sentinel ID; recalculate_stats must NOT mutate pending_overload_modules.
        eng.modules.get_mut(&11).unwrap().state = ModuleState::Overloaded;
        eng.pending_overload_modules.insert(11);
        eng.pending_overload_modules.insert(999_999);
        eng.recalculate_stats(&sde);
        assert!(eng.pending_overload_modules.contains(&11));
        assert!(eng.pending_overload_modules.contains(&999_999));

        // Unfitting subsystem 10 while module 11 occupies its high slot must fail with typed SubsystemHasFittedModules
        // and leave the entire engine state (including pending_overload_modules and subsystem 10) untouched.
        let err = eng.unfit_module_typed(10, &sde).unwrap_err();
        assert_eq!(err, FittingError::SubsystemHasFittedModules);
        assert_eq!(err.error_code(), "SubsystemHasFittedModules");
        assert!(eng.modules.contains_key(&10));
        assert!(eng.pending_overload_modules.contains(&11));
        assert!(eng.pending_overload_modules.contains(&999_999));
    }

    #[test]
    fn cmb58_cmb59_typed_fitting_errors_and_forced_offline_reporting() {
        let mut sde = SdeRegistry::with_canonical_seed();
        let template = sde.types.get(&587).unwrap().clone();
        let make_t = |tid: u32, gid: u32, cid: u32, attrs: &[(u16, f64)], effs: &[u16]| {
            let mut t = template.clone();
            t.type_id = tid;
            t.group_id = gid;
            t.category_id = cid;
            t.name = format!("TestType{tid}");
            t.default_attributes = attrs.iter().copied().collect();
            t.effect_ids = effs.to_vec();
            t
        };
        let cpu_boost_eff = 9981_u16;
        sde.effects.insert(
            cpu_boost_eff,
            eve_sde::DogmaEffectType {
                effect_id: cpu_boost_eff,
                name: "testCpuOutputBoost".into(),
                effect_category: 4,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::CPU_OUTPUT,
                    modifying_attribute_id: 202,
                    operator: 6,
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(cpu_boost_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        sde.types.insert(
            99_200,
            make_t(
                99_200,
                25,
                6,
                &[
                    (attr_ids::LOW_SLOTS, 2.0),
                    (attr_ids::HI_SLOTS, 2.0),
                    (attr_ids::CPU_OUTPUT, 100.0),
                    (attr_ids::POWER_OUTPUT, 100.0),
                ],
                &[],
            ),
        );
        sde.types.insert(
            99_201,
            make_t(
                99_201,
                765,
                7,
                &[(attr_ids::CPU, 0.0), (attr_ids::POWER, 1.0), (202, 50.0)],
                &[16, 11, cpu_boost_eff],
            ),
        );
        sde.types.insert(
            99_202,
            make_t(
                99_202,
                55,
                7,
                &[(attr_ids::CPU, 120.0), (attr_ids::POWER, 10.0)],
                &[16, 12],
            ),
        );

        let mut eng = ShipFittingEngine::from_sde(1, 99_200, &sde);
        // Without co-processor, 120 CPU > 100 output -> typed InsufficientCpu error
        let cpu_err = eng.fit_module_typed(202, 99_202, 27, &sde).unwrap_err();
        assert!(matches!(cpu_err, FittingError::InsufficientCpu { .. }));
        assert_eq!(cpu_err.error_code(), "NotEnoughCpu");
        assert!(cpu_err.to_string().contains("Insufficient CPU"));

        // Fit co-processor (+50% CPU => 150 CPU), then fit 120 CPU high-slot module
        eng.fit_module_typed(201, 99_201, 11, &sde).unwrap();
        eng.fit_module_typed(202, 99_202, 27, &sde).unwrap();

        // Offlining co-processor forces module 202 offline and returns its ID (CMB-59)
        let forced = eng.take_module_offline_typed(201, &sde).unwrap();
        assert_eq!(forced, vec![202]);
        assert_eq!(eng.modules[&202].state, ModuleState::Offline);

        // Bring both back online, then unfit co-processor -> UnfitModuleOutcome reports forced_offline
        eng.set_module_online_typed(201, &sde).unwrap();
        eng.set_module_online_typed(202, &sde).unwrap();
        let outcome = eng.unfit_module_typed(201, &sde).unwrap();
        assert_eq!(outcome.removed.item_id, 201);
        assert_eq!(outcome.forced_offline, vec![202]);
        assert_eq!(eng.modules[&202].state, ModuleState::Offline);
    }

    #[test]
    fn cmb81_rig_calibration_uses_evaluated_upgrade_capacity() {
        let mut sde = SdeRegistry::with_canonical_seed();
        let template = sde.types.get(&587).unwrap().clone();
        let make_t = |tid: u32, gid: u32, cid: u32, attrs: &[(u16, f64)], effs: &[u16]| {
            let mut t = template.clone();
            t.type_id = tid;
            t.group_id = gid;
            t.category_id = cid;
            t.name = format!("TestType{tid}");
            t.default_attributes = attrs.iter().copied().collect();
            t.effect_ids = effs.to_vec();
            t
        };
        let cal_boost_eff = 9982_u16;
        sde.effects.insert(
            cal_boost_eff,
            eve_sde::DogmaEffectType {
                effect_id: cal_boost_eff,
                name: "testCalibrationBonus".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::UPGRADE_CAPACITY,
                    modifying_attribute_id: 9983,
                    operator: 2, // ModAdd
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(cal_boost_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        // Hull has base UPGRADE_CAPACITY = 300, passive effect adds +150 => evaluated 450
        sde.types.insert(
            99_300,
            make_t(
                99_300,
                25,
                6,
                &[
                    (attr_ids::RIG_SLOTS, 3.0),
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_CAPACITY, 300.0),
                    (9983, 150.0),
                ],
                &[cal_boost_eff],
            ),
        );
        sde.types.insert(
            99_301,
            make_t(
                99_301,
                773,
                7,
                &[
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_COST, 400.0),
                ],
                &[2663],
            ),
        );
        sde.types.insert(
            99_302,
            make_t(
                99_302,
                773,
                7,
                &[
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_COST, 100.0),
                ],
                &[2663],
            ),
        );

        sde.types.insert(
            99_303,
            make_t(
                99_303,
                773,
                7,
                &[
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_COST, 40.0),
                ],
                &[2663],
            ),
        );

        let mut eng = ShipFittingEngine::from_sde(1, 99_300, &sde);
        // 400 calibration exceeds base 300, but fits within evaluated 450!
        eng.fit_module_with_state_typed(301, 99_301, 92, true, &sde)
            .expect("rig must fit within evaluated UPGRADE_CAPACITY (450)");
        // Fitting a second online 40-cal rig fits in remaining 50 without double-counting rig 301!
        eng.fit_module_with_state_typed(303, 99_303, 93, true, &sde)
            .expect("second rig must fit in remaining 50 calibration");

        // Adding another 100 calibration exceeds remaining 10 -> typed InsufficientCalibration
        let err = eng
            .fit_module_with_state_typed(302, 99_302, 94, true, &sde)
            .unwrap_err();
        assert_eq!(
            err,
            FittingError::InsufficientCalibration {
                need: 100.0,
                available: 10.0,
            }
        );
        assert_eq!(err.error_code(), "NotEnoughUpgradeCapacity");
    }

    #[test]
    fn cmb81_calibration_refreshes_after_skill_implant_booster_and_gang_burst_updates() {
        let mut sde = SdeRegistry::with_canonical_seed();
        let template = sde.types.get(&587).unwrap().clone();
        let make_t = |tid: u32, gid: u32, cid: u32, attrs: &[(u16, f64)], effs: &[u16]| {
            let mut t = template.clone();
            t.type_id = tid;
            t.group_id = gid;
            t.category_id = cid;
            t.name = format!("TestCalFresh{tid}");
            t.default_attributes = attrs.iter().copied().collect();
            t.effect_ids = effs.to_vec();
            t
        };

        // Passive hull effect on CPU_OUTPUT ensures `eng.ship.modifiers` is non-empty after initial `recalculate_stats`.
        let hull_cpu_eff = 9983_u16;
        let cal_add_eff = 9984_u16;
        sde.effects.insert(
            hull_cpu_eff,
            eve_sde::DogmaEffectType {
                effect_id: hull_cpu_eff,
                name: "testHullCpuMod".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::CPU_OUTPUT,
                    modifying_attribute_id: 202,
                    operator: 2, // ModAdd
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(hull_cpu_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        sde.effects.insert(
            cal_add_eff,
            eve_sde::DogmaEffectType {
                effect_id: cal_add_eff,
                name: "testCalAddBonus".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::UPGRADE_CAPACITY,
                    modifying_attribute_id: 202,
                    operator: 2, // ModAdd
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(cal_add_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        let dbuff_id = 99_384_u32;
        sde.dbuff_collections.insert(
            dbuff_id,
            eve_sde::DbuffCollectionInfo {
                dbuff_id,
                name: "testCalAddDbuff".into(),
                operation: "ModAdd".into(),
                aggregate_mode: "Maximum".into(),
                display_name_id: None,
                show_output_value_in_ui: None,
                item_modifiers: vec![attr_ids::UPGRADE_CAPACITY],
                location_modifiers: Vec::new(),
                location_group_modifiers: Vec::new(),
                location_required_skill_modifiers: Vec::new(),
                target_attribute_ids: vec![attr_ids::UPGRADE_CAPACITY],
            },
        );

        sde.types.insert(
            99_310,
            make_t(
                99_310,
                25,
                6,
                &[
                    (attr_ids::RIG_SLOTS, 3.0),
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_CAPACITY, 300.0),
                    (attr_ids::CPU_OUTPUT, 100.0),
                    (attr_ids::POWER_OUTPUT, 100.0),
                    (202, 10.0),
                ],
                &[hull_cpu_eff],
            ),
        );
        // Skill (+50 cal), Implant (+50 cal), Booster (+50 cal)
        sde.types.insert(99_311, make_t(99_311, 255, 16, &[(202, 50.0)], &[cal_add_eff]));
        sde.types.insert(99_312, make_t(99_312, 300, 20, &[(202, 50.0)], &[cal_add_eff]));
        sde.types.insert(99_313, make_t(99_313, 303, 20, &[(202, 50.0)], &[cal_add_eff]));
        // Parameterized rig using dynamic UPGRADE_COST overrides
        sde.types.insert(
            99_314,
            make_t(
                99_314,
                773,
                7,
                &[(attr_ids::RIG_SIZE, 1.0), (attr_ids::UPGRADE_COST, 100.0)],
                &[2663],
            ),
        );

        let mut eng = ShipFittingEngine::from_sde(1, 99_310, &sde);
        eng.recalculate_stats(&sde);
        assert!(
            !eng.ship.modifiers.is_empty(),
            "precondition: ship.modifiers must be populated to guard against stale-cache regression"
        );
        // Baseline 300 -> 340 fails with available 300
        let err0 = eng
            .fit_module_with_dynamic_attributes_typed(
                401,
                99_314,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 340.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err0,
            FittingError::InsufficientCalibration {
                need: 340.0,
                available: 300.0,
            }
        );

        // 1. Update skills AFTER initial recalculate_stats (no manual recalculate_stats call) -> 350 available
        eng.set_character_skills(HashMap::from([(99_311, 1)]));
        eng.fit_module_with_dynamic_attributes_typed(
            401,
            99_314,
            92,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 340.0)]),
            &sde,
        )
        .expect("skill bonus (+50 cal) must refresh stale ship evaluation");
        eng.unfit_module_typed(401, &sde).unwrap();

        // 2. Update implants AFTER recalculate_stats -> 400 available
        eng.set_implants(vec![99_312]);
        eng.fit_module_with_dynamic_attributes_typed(
            401,
            99_314,
            92,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 390.0)]),
            &sde,
        )
        .expect("implant bonus (+50 cal) must refresh stale ship evaluation");
        eng.unfit_module_typed(401, &sde).unwrap();

        // 3. Update boosters AFTER recalculate_stats -> 450 available
        eng.set_boosters(vec![99_313]);
        eng.fit_module_with_dynamic_attributes_typed(
            401,
            99_314,
            92,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 440.0)]),
            &sde,
        )
        .expect("booster bonus (+50 cal) must refresh stale ship evaluation");
        eng.unfit_module_typed(401, &sde).unwrap();

        // 4. Add gang burst (dbuff) AFTER recalculate_stats -> 500 available
        eng.add_gang_burst(GangBurstEffect {
            source_item_id: 8001,
            source_type_id: None,
            dbuff_id: Some(dbuff_id),
            value: 50.0,
            modifiers: Vec::new(),
        });
        eng.fit_module_with_dynamic_attributes_typed(
            401,
            99_314,
            92,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 490.0)]),
            &sde,
        )
        .expect("gang burst dbuff (+50 cal) must refresh stale ship evaluation");
        eng.unfit_module_typed(401, &sde).unwrap();

        let err_over = eng
            .fit_module_with_dynamic_attributes_typed(
                401,
                99_314,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 510.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_over,
            FittingError::InsufficientCalibration {
                need: 510.0,
                available: 500.0,
            }
        );
    }

    #[test]
    fn cmb81_post_percent_calibration_preserves_dogma_operator_order_on_refit_and_offline_rigs() {
        let mut sde = SdeRegistry::with_canonical_seed();
        let template = sde.types.get(&587).unwrap().clone();
        let make_t = |tid: u32, gid: u32, cid: u32, attrs: &[(u16, f64)], effs: &[u16]| {
            let mut t = template.clone();
            t.type_id = tid;
            t.group_id = gid;
            t.category_id = cid;
            t.name = format!("TestCalPct{tid}");
            t.default_attributes = attrs.iter().copied().collect();
            t.effect_ids = effs.to_vec();
            t
        };

        // PostPercent +50% on UPGRADE_CAPACITY (operator 6)
        let cal_pct_eff = 9985_u16;
        sde.effects.insert(
            cal_pct_eff,
            eve_sde::DogmaEffectType {
                effect_id: cal_pct_eff,
                name: "testCalPostPercent".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::UPGRADE_CAPACITY,
                    modifying_attribute_id: 202,
                    operator: 6, // PostPercent
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(cal_pct_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        // Skill giving -20% UPGRADE_COST on group 773 rigs (LocationGroupModifier, PostPercent)
        let rig_cost_discount_eff = 9986_u16;
        sde.effects.insert(
            rig_cost_discount_eff,
            eve_sde::DogmaEffectType {
                effect_id: rig_cost_discount_eff,
                name: "testRigCostDiscount".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "LocationGroupModifier".into(),
                    modified_attribute_id: attr_ids::UPGRADE_COST,
                    modifying_attribute_id: 202,
                    operator: 6, // PostPercent
                    group_id: Some(773),
                    skill_type_id: None,
                    effect_id: Some(rig_cost_discount_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );

        sde.types.insert(
            99_320,
            make_t(
                99_320,
                25,
                6,
                &[
                    (attr_ids::RIG_SLOTS, 3.0),
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_CAPACITY, 300.0),
                    (attr_ids::CPU_OUTPUT, 100.0),
                    (attr_ids::POWER_OUTPUT, 100.0),
                    (202, 50.0), // +50% PostPercent -> 450.0 without rigs
                ],
                &[cal_pct_eff],
            ),
        );
        sde.types.insert(
            99_321,
            make_t(99_321, 255, 16, &[(202, -20.0)], &[rig_cost_discount_eff]),
        );
        sde.types.insert(
            99_322,
            make_t(
                99_322,
                773,
                7,
                &[(attr_ids::RIG_SIZE, 1.0), (attr_ids::UPGRADE_COST, 100.0)],
                &[2663],
            ),
        );
        sde.types.insert(
            99_323,
            make_t(
                99_323,
                774,
                7,
                &[(attr_ids::RIG_SIZE, 1.0), (attr_ids::UPGRADE_COST, 100.0)],
                &[2663],
            ),
        );

        // Hull with -50% PostPercent on UPGRADE_CAPACITY -> total evaluated capacity 150.0
        sde.types.insert(
            99_324,
            make_t(
                99_324,
                25,
                6,
                &[
                    (attr_ids::RIG_SLOTS, 3.0),
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_CAPACITY, 300.0),
                    (attr_ids::CPU_OUTPUT, 100.0),
                    (attr_ids::POWER_OUTPUT, 100.0),
                    (202, -50.0), // -50% PostPercent -> 150.0 total capacity
                ],
                &[cal_pct_eff],
            ),
        );
        // Plain hull with base UPGRADE_CAPACITY = 300.0 (no ship PostPercent)
        sde.types.insert(
            99_325,
            make_t(
                99_325,
                25,
                6,
                &[
                    (attr_ids::RIG_SLOTS, 3.0),
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_CAPACITY, 300.0),
                    (attr_ids::CPU_OUTPUT, 100.0),
                    (attr_ids::POWER_OUTPUT, 100.0),
                ],
                &[],
            ),
        );
        // Skill giving +25% UPGRADE_COST penalty on group 773 rigs
        sde.types.insert(
            99_326,
            make_t(99_326, 255, 16, &[(202, 25.0)], &[rig_cost_discount_eff]),
        );

        // Part A: Under PostPercent +50% on base 300.0 (total capacity = 450.0), fitting two 200-cal
        // rigs succeeds order-independently (400 <= 450), leaving exact 50.0 available, and in-place
        // refitting either rig sees exact remaining 250.0.
        let mut eng = ShipFittingEngine::from_sde(1, 99_320, &sde);
        eng.fit_module_with_dynamic_attributes_typed(
            501,
            99_322,
            92,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 200.0)]),
            &sde,
        )
        .expect("first 200-cal rig fits in 450.0");
        eng.fit_module_with_dynamic_attributes_typed(
            502,
            99_322,
            93,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 200.0)]),
            &sde,
        )
        .expect("second 200-cal rig must fit in remaining 250.0 (200 + 200 <= 450)");
        let err_third = eng
            .fit_module_with_dynamic_attributes_typed(
                503,
                99_322,
                94,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 60.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_third,
            FittingError::InsufficientCalibration {
                need: 60.0,
                available: 50.0,
            }
        );
        // In-place refit of rig 501 while rig 502 (200 cal) is fitted sees exact 250.0 available.
        let err_refit = eng
            .fit_module_with_dynamic_attributes_typed(
                501,
                99_322,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 260.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_refit,
            FittingError::InsufficientCalibration {
                need: 260.0,
                available: 250.0,
            }
        );
        eng.fit_module_with_dynamic_attributes_typed(
            501,
            99_322,
            92,
            true,
            HashMap::from([(attr_ids::UPGRADE_COST, 250.0)]),
            &sde,
        )
        .expect("in-place refit to 250.0 fits exact remaining 250.0");

        // Part B: Under PostPercent -50% on base 300.0 (total capacity = 150.0), calibration is
        // strictly capped at 150.0 (150 + 75 fails, and 75 + 75 + 37.5 fails).
        let mut eng_neg = ShipFittingEngine::from_sde(2, 99_324, &sde);
        eng_neg
            .fit_module_with_dynamic_attributes_typed(
                510,
                99_322,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 150.0)]),
                &sde,
            )
            .expect("150-cal rig fits exact 150.0 cap");
        let err_neg_over = eng_neg
            .fit_module_with_dynamic_attributes_typed(
                511,
                99_322,
                93,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 75.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_neg_over,
            FittingError::InsufficientCalibration {
                need: 75.0,
                available: 0.0,
            }
        );

        let mut eng_neg2 = ShipFittingEngine::from_sde(3, 99_324, &sde);
        eng_neg2
            .fit_module_with_dynamic_attributes_typed(
                512,
                99_322,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 75.0)]),
                &sde,
            )
            .expect("first 75-cal rig fits");
        eng_neg2
            .fit_module_with_dynamic_attributes_typed(
                513,
                99_322,
                93,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 75.0)]),
                &sde,
            )
            .expect("second 75-cal rig hits exact 150.0 cap");
        let err_neg2_third = eng_neg2
            .fit_module_with_dynamic_attributes_typed(
                514,
                99_322,
                94,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 37.5)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_neg2_third,
            FittingError::InsufficientCalibration {
                need: 37.5,
                available: 0.0,
            }
        );

        // Part C: Incoming rig's UPGRADE_COST is Dogma-evaluated (both discount and penalty).
        // Discount (-20%): raw 350.0 -> evaluated 280.0 <= 300.0 fits; next raw 30.0 -> evaluated 24.0 > 20.0 fails.
        let mut eng_disc = ShipFittingEngine::from_sde(4, 99_325, &sde);
        eng_disc.set_character_skills(HashMap::from([(99_321, 1)]));
        eng_disc
            .fit_module_with_dynamic_attributes_typed(
                520,
                99_322,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 350.0)]),
                &sde,
            )
            .expect("raw 350.0 discounted by -20% to 280.0 must fit within 300.0");
        let err_disc_next = eng_disc
            .fit_module_with_dynamic_attributes_typed(
                521,
                99_322,
                93,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 30.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_disc_next,
            FittingError::InsufficientCalibration {
                need: 24.0,
                available: 20.0,
            }
        );

        // Penalty (+25%): raw 260.0 <= 300.0 -> evaluated 325.0 > 300.0 must be rejected.
        let mut eng_pen = ShipFittingEngine::from_sde(5, 99_325, &sde);
        eng_pen.set_character_skills(HashMap::from([(99_326, 1)]));
        let err_pen = eng_pen
            .fit_module_with_dynamic_attributes_typed(
                522,
                99_322,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 260.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_pen,
            FittingError::InsufficientCalibration {
                need: 325.0,
                available: 300.0,
            }
        );

        // Part D: Offline rig deducts Dogma-evaluated UPGRADE_COST (100 * 0.8 = 80.0) from
        // evaluated UPGRADE_CAPACITY (300 * 1.5 = 450.0) => available = 370.0.
        let mut eng_off = ShipFittingEngine::from_sde(6, 99_320, &sde);
        eng_off.set_character_skills(HashMap::from([(99_321, 1)]));
        eng_off
            .fit_module_with_state_typed(530, 99_322, 92, false, &sde)
            .expect("offline 100-cal rig fits");

        let err_offline = eng_off
            .fit_module_with_dynamic_attributes_typed(
                531,
                99_323,
                93,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 375.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_offline,
            FittingError::InsufficientCalibration {
                need: 375.0,
                available: 370.0,
            }
        );
        eng_off
            .fit_module_with_dynamic_attributes_typed(
                531,
                99_323,
                93,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 365.0)]),
                &sde,
            )
            .expect("365 cal rig must fit within 450 - 80 = 370.0 available");
    }

    #[test]
    fn cmb81_serde_roundtrip_preserves_has_evaluated_and_refreshes_calibration() {
        let mut sde = SdeRegistry::with_canonical_seed();
        let template = sde.types.get(&587).unwrap().clone();
        let make_t = |tid: u32, gid: u32, cid: u32, attrs: &[(u16, f64)], effs: &[u16]| {
            let mut t = template.clone();
            t.type_id = tid;
            t.group_id = gid;
            t.category_id = cid;
            t.name = format!("TestCalSerde{tid}");
            t.default_attributes = attrs.iter().copied().collect();
            t.effect_ids = effs.to_vec();
            t
        };

        let hull_cpu_eff = 9987_u16;
        let cal_add_eff = 9988_u16;
        sde.effects.insert(
            hull_cpu_eff,
            eve_sde::DogmaEffectType {
                effect_id: hull_cpu_eff,
                name: "testSerdeHullCpuMod".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::CPU_OUTPUT,
                    modifying_attribute_id: 202,
                    operator: 2,
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(hull_cpu_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        sde.effects.insert(
            cal_add_eff,
            eve_sde::DogmaEffectType {
                effect_id: cal_add_eff,
                name: "testSerdeCalAdd".into(),
                effect_category: 0,
                modifiers: vec![EffectModifierSpec {
                    domain: "shipID".into(),
                    func: "ItemModifier".into(),
                    modified_attribute_id: attr_ids::UPGRADE_CAPACITY,
                    modifying_attribute_id: 202,
                    operator: 2,
                    group_id: None,
                    skill_type_id: None,
                    effect_id: Some(cal_add_eff),
                }],
                ..eve_sde::DogmaEffectType::default()
            },
        );
        sde.types.insert(
            99_330,
            make_t(
                99_330,
                25,
                6,
                &[
                    (attr_ids::RIG_SLOTS, 3.0),
                    (attr_ids::RIG_SIZE, 1.0),
                    (attr_ids::UPGRADE_CAPACITY, 300.0),
                    (attr_ids::CPU_OUTPUT, 100.0),
                    (attr_ids::POWER_OUTPUT, 100.0),
                    (202, 10.0),
                ],
                &[hull_cpu_eff],
            ),
        );
        sde.types.insert(99_331, make_t(99_331, 255, 16, &[(202, 50.0)], &[cal_add_eff]));
        sde.types.insert(99_332, make_t(99_332, 300, 20, &[(202, 50.0)], &[cal_add_eff]));
        sde.types.insert(99_333, make_t(99_333, 303, 20, &[(202, 50.0)], &[cal_add_eff]));
        sde.types.insert(
            99_334,
            make_t(
                99_334,
                773,
                7,
                &[(attr_ids::RIG_SIZE, 1.0), (attr_ids::UPGRADE_COST, 100.0)],
                &[2663],
            ),
        );

        // Fit an initial 100-cal rig and run recalculate_stats so `ship.modifiers` is populated.
        let mut eng = ShipFittingEngine::from_sde(10, 99_330, &sde);
        eng.fit_module_with_state_typed(601, 99_334, 92, true, &sde).unwrap();
        assert!(!eng.ship.modifiers.is_empty());
        assert!(!eng.has_never_evaluated());

        // Round-trip through serde_json: skipped caches reset to None, `has_evaluated` persists as true.
        let json = serde_json::to_string(&eng).expect("serialize ShipFittingEngine");
        let mut restored: ShipFittingEngine =
            serde_json::from_str(&json).expect("deserialize ShipFittingEngine");
        assert!(restored.evaluated_context_cache.is_none());
        assert!(!restored.ship.modifiers.is_empty());
        assert!(
            !restored.has_never_evaluated(),
            "deserialized evaluated engine must NOT report has_never_evaluated() == true"
        );

        // Post-deserialization skill + implant + booster updates (+150 cal => 450 total, 350 free)
        // must trigger fresh calibration evaluation without calling recalculate_stats.
        restored.set_character_skills(HashMap::from([(99_331, 1)]));
        restored.set_implants(vec![99_332]);
        restored.set_boosters(vec![99_333]);
        restored
            .fit_module_with_dynamic_attributes_typed(
                602,
                99_334,
                93,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 340.0)]),
                &sde,
            )
            .expect("post-deserialization skill/implant/booster bonuses must refresh calibration");

        // Second round-trip followed by removing bonuses and refitting rig 601 in place:
        // must re-evaluate down to 300 total (already using 340 on rig 602 -> -40 available),
        // rejecting even a 10-cal in-place refit of rig 601.
        let json2 = serde_json::to_string(&restored).expect("serialize restored engine");
        let mut restored2: ShipFittingEngine =
            serde_json::from_str(&json2).expect("deserialize restored engine");
        restored2.set_character_skills(HashMap::new());
        restored2.set_implants(Vec::new());
        restored2.set_boosters(Vec::new());
        let err_refit_after_serde = restored2
            .fit_module_with_dynamic_attributes_typed(
                601,
                99_334,
                92,
                true,
                HashMap::from([(attr_ids::UPGRADE_COST, 10.0)]),
                &sde,
            )
            .unwrap_err();
        assert_eq!(
            err_refit_after_serde,
            FittingError::InsufficientCalibration {
                need: 10.0,
                available: -40.0,
            }
        );
    }
}

#[cfg(test)]
#[path = "fitting_unit_tests.rs"]
mod fitting_unit_tests;
#[cfg(test)]
#[path = "fitting_edges_tests.rs"]
mod fitting_edges_tests;
#[cfg(test)]
#[path = "fitting_edges_b4_tests.rs"]
mod fitting_edges_b4_tests;
