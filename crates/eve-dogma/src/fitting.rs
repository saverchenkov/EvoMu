use crate::*;
use eve_sde::{AttributeId, SdeRegistry, TypeId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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
        self.fit_module_with_state_and_overrides(
            module_item_id,
            module_type_id,
            flag_id,
            online,
            &HashMap::new(),
            sde,
        )
    }

    fn fit_module_with_state_and_overrides(
        &mut self,
        module_item_id: i64,
        module_type_id: TypeId,
        flag_id: u16,
        online: bool,
        dynamic_attributes: &HashMap<AttributeId, f64>,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        let mod_type = sde
            .types
            .get(&module_type_id)
            .ok_or_else(|| format!("Unknown module type {module_type_id}"))?;
        let hull_type = sde
            .types
            .get(&self.ship.type_id)
            .ok_or_else(|| format!("Unknown ship hull type {}", self.ship.type_id))?;

        if mod_type.category_id != 7 && mod_type.category_id != 32 {
            return Err(format!(
                "Item {} (type {}, category {}) is not a fittable module or subsystem",
                mod_type.name, module_type_id, mod_type.category_id
            ));
        }
        if mod_type.effect_ids.is_empty() {
            return Err(format!(
                "Module {} (type {}) has no fitting slot effect_ids defined",
                mod_type.name, module_type_id
            ));
        }

        if self
            .modules
            .values()
            .any(|m| m.flag_id == flag_id && m.item_id != module_item_id)
        {
            return Err(format!("Fitting slot {flag_id} is already occupied"));
        }

        // Validate subsystem slot (attribute 1366: subSystemSlot)
        if let Some(&req_slot_f) = mod_type.default_attributes.get(&1366) {
            let req_slot = req_slot_f as u16;
            if flag_id != req_slot {
                return Err(format!(
                    "SubsystemSlotMismatch: subsystem {} (type {}) requires slot {req_slot}, cannot fit to flag {flag_id}",
                    mod_type.name, module_type_id
                ));
            }
        }

        // Unconditionally validate module slot-type effect against target flag range
        let (req_eff, eff_name) = match flag_id {
            11..=18 => (11_u16, "loPower"),
            19..=26 => (13_u16, "medPower"),
            27..=34 => (12_u16, "hiPower"),
            92..=94 => (2663_u16, "rigSlot"),
            125..=132 => (3772_u16, "subSystem"),
            _ => return Err(format!("Invalid fitting slot flag {flag_id}")),
        };
        if !mod_type.effect_ids.contains(&req_eff) {
            return Err(format!(
                "Module {} (type {}) lacks required slot effect {} ({eff_name}) for flag {flag_id}",
                mod_type.name, module_type_id, req_eff
            ));
        }

        // Unconditionally validate slot index against ship low/med/high/rig/subsystem slot capacity on the hull
        let (slot_idx, max_slots) = match flag_id {
            11..=18 => (
                flag_id - 11,
                self.ship.get_attribute(attr_ids::LOW_SLOTS, sde).max(0.0) as u16,
            ),
            19..=26 => (
                flag_id - 19,
                self.ship.get_attribute(attr_ids::MED_SLOTS, sde).max(0.0) as u16,
            ),
            27..=34 => (
                flag_id - 27,
                self.ship.get_attribute(attr_ids::HI_SLOTS, sde).max(0.0) as u16,
            ),
            92..=94 => (
                flag_id - 92,
                self.ship.get_attribute(attr_ids::RIG_SLOTS, sde).max(0.0) as u16,
            ),
            125..=132 => (
                flag_id - 125,
                if hull_type.group_id == 963 { 4 } else { 0 },
            ),
            _ => unreachable!(),
        };
        if slot_idx >= max_slots {
            return Err(format!(
                "Slot flag {flag_id} (index {slot_idx}) exceeds hull slot capacity ({max_slots}) on {}",
                hull_type.name
            ));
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
                return Err(format!(
                    "Insufficient turret hardpoints on {}: {fitted_turrets} fitted, hull limit is {max_turrets}",
                    hull_type.name
                ));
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
                return Err(format!(
                    "Insufficient launcher hardpoints on {}: {fitted_launchers} fitted, hull limit is {max_launchers}",
                    hull_type.name
                ));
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
                return Err(format!(
                    "MaxGroupFittedExceeded: module {} (group {}) limit is {limit}, already fitted {group_fitted}",
                    mod_type.name, mod_type.group_id
                ));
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
                return Err(format!(
                    "MaxTypeFittedExceeded: module {} (type {}) limit is {limit}, already fitted {type_fitted}",
                    mod_type.name, module_type_id
                ));
            }
        }

        // Validate maxGroupOnline (attribute 978 or attribute 763 for propulsion) if online
        if online {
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
                        return Err(format!(
                            "MaxGroupOnlineExceeded: module {} (group {}) limit is {limit}",
                            mod_type.name, mod_type.group_id
                        ));
                    }
                }
            }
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
            return Err(format!(
                "Module {} (type {}) cannot be fitted to hull {} (type {}, group {}): restricted to groups {:?} or types {:?}",
                mod_type.name,
                module_type_id,
                hull_type.name,
                self.ship.type_id,
                hull_type.group_id,
                allowed_groups,
                allowed_types
            ));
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
                return Err(format!(
                    "Rig size mismatch for {}: module rigSize {mod_rig_size} != hull rigSize {hull_rig_size} on {}",
                    mod_type.name, hull_type.name
                ));
            }
        }

        // Validate required character skills only when bringing/fitting online
        if online {
            self.check_required_skills(module_type_id, &mod_type.name, &mod_type.default_attributes)?;
        }

        // Validate calibration (for rigs)
        let cal_need = dynamic_attributes
            .get(&attr_ids::UPGRADE_COST)
            .copied()
            .or_else(|| mod_type.default_attributes.get(&attr_ids::UPGRADE_COST).copied())
            .unwrap_or(0.0);
        if cal_need > 0.0 {
            let current_cal_used: f64 = self
                .modules
                .values()
                .filter(|m| m.item_id != module_item_id && (92..=94).contains(&m.flag_id))
                .filter_map(|m| {
                    m.dynamic_attribute_overrides
                        .get(&attr_ids::UPGRADE_COST)
                        .copied()
                        .or_else(|| {
                            sde.types
                                .get(&m.type_id)?
                                .default_attributes
                                .get(&attr_ids::UPGRADE_COST)
                                .copied()
                        })
                })
                .sum();
            let cal_capacity = self
                .ship
                .base_attributes
                .get(&attr_ids::UPGRADE_CAPACITY)
                .copied()
                .or_else(|| {
                    hull_type
                        .default_attributes
                        .get(&attr_ids::UPGRADE_CAPACITY)
                        .copied()
                })
                .unwrap_or(0.0);
            if current_cal_used + cal_need > cal_capacity + 1e-6 {
                return Err(format!(
                    "Insufficient Calibration: need {cal_need}, available {}",
                    cal_capacity - current_cal_used
                ));
            }
        }

        // Prevent duplicate modifiers if already fitted
        if online {
            if let Some(existing) = self.modules.get(&module_item_id) {
                if existing.max_hp > 0.0 && existing.damage_hp >= existing.max_hp - 1e-6 {
                    return Err(format!(
                        "ModuleBurnedOut: module {module_item_id} is burned out (100% heat damage) and must be repaired before onlining"
                    ));
                }
            }
        }
        let prev_entry = self.modules.remove(&module_item_id);
        let prev_pending_overload = self.pending_overload_modules.contains(&module_item_id);
        let prev_damage_hp = prev_entry.as_ref().map(|p| p.damage_hp).unwrap_or(0.0);
        let prev_max_hp = prev_entry.as_ref().map(|p| p.max_hp).unwrap_or(40.0);
        let prev_load_cpu = {
            self.recalculate_stats(sde);
            self.ship.get_attribute(attr_ids::CPU_LOAD, sde)
        };
        let prev_load_pg = self.ship.get_attribute(attr_ids::POWER_LOAD, sde);
        let cpu_avail = self.ship.get_attribute(attr_ids::CPU_OUTPUT, sde) - prev_load_cpu;
        let pg_avail = self.ship.get_attribute(attr_ids::POWER_OUTPUT, sde) - prev_load_pg;

        self.modules.insert(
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
        self.recalculate_stats(sde);

        if online {
            if let Err(err) =
                self.check_cpu_pg_load(prev_load_cpu, prev_load_pg, cpu_avail, pg_avail, sde)
            {
                self.modules.remove(&module_item_id);
                if let Some(prev) = prev_entry {
                    self.modules.insert(module_item_id, prev);
                }
                // Restore queued pre-overload state stripped by `recalculate_stats` during validation (#1387).
                if prev_pending_overload {
                    self.pending_overload_modules.insert(module_item_id);
                }
                self.recalculate_stats(sde);
                return Err(err);
            }
        }
        Ok(())
    }

    fn check_cpu_pg_load(
        &self,
        prev_load_cpu: f64,
        prev_load_pg: f64,
        cpu_avail: f64,
        pg_avail: f64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        let cpu_load = self.ship.get_attribute(attr_ids::CPU_LOAD, sde);
        let cpu_out = self.ship.get_attribute(attr_ids::CPU_OUTPUT, sde);
        if cpu_load > cpu_out + 1e-6 {
            let cpu_need = cpu_load - prev_load_cpu;
            return Err(format!("Insufficient CPU: need {cpu_need}, available {cpu_avail}"));
        }
        let pg_load = self.ship.get_attribute(attr_ids::POWER_LOAD, sde);
        let pg_out = self.ship.get_attribute(attr_ids::POWER_OUTPUT, sde);
        if pg_load > pg_out + 1e-6 {
            let pg_need = pg_load - prev_load_pg;
            return Err(format!(
                "Insufficient Powergrid: need {pg_need}, available {pg_avail}"
            ));
        }
        Ok(())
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
        self.fit_module_with_state(module_item_id, module_type_id, flag_id, true, sde)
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
        let prev_modules = self.modules.clone();
        let prev_pending_overload = self.pending_overload_modules.clone();
        let attempt = (|| -> Result<(), String> {
            self.fit_module_with_state_and_overrides(
                module_item_id,
                module_type_id,
                flag_id,
                false,
                &dynamic_attributes,
                sde,
            )?;
            if !dynamic_attributes.is_empty() {
                self.set_module_dynamic_attributes(module_item_id, dynamic_attributes.clone());
            }

            // Validate calibration against any UPGRADE_COST override in dynamic_attributes
            if (92..=94).contains(&flag_id) {
                let hull_type = sde
                    .types
                    .get(&self.ship.type_id)
                    .ok_or_else(|| format!("Unknown ship hull type {}", self.ship.type_id))?;
                let mod_type = sde
                    .types
                    .get(&module_type_id)
                    .ok_or_else(|| format!("Unknown module type {module_type_id}"))?;
                let cal_need = dynamic_attributes
                    .get(&attr_ids::UPGRADE_COST)
                    .copied()
                    .or_else(|| mod_type.default_attributes.get(&attr_ids::UPGRADE_COST).copied())
                    .unwrap_or(0.0);
                if cal_need > 0.0 {
                    let current_cal_used: f64 = self
                        .modules
                        .values()
                        .filter(|m| m.item_id != module_item_id && (92..=94).contains(&m.flag_id))
                        .filter_map(|m| {
                            m.dynamic_attribute_overrides
                                .get(&attr_ids::UPGRADE_COST)
                                .copied()
                                .or_else(|| {
                                    sde.types
                                        .get(&m.type_id)?
                                        .default_attributes
                                        .get(&attr_ids::UPGRADE_COST)
                                        .copied()
                                })
                        })
                        .sum();
                    let cal_capacity = self
                        .ship
                        .base_attributes
                        .get(&attr_ids::UPGRADE_CAPACITY)
                        .copied()
                        .or_else(|| {
                            hull_type
                                .default_attributes
                                .get(&attr_ids::UPGRADE_CAPACITY)
                                .copied()
                        })
                        .unwrap_or(0.0);
                    if current_cal_used + cal_need > cal_capacity + 1e-6 {
                        return Err(format!(
                            "Insufficient Calibration: need {cal_need}, available {}",
                            cal_capacity - current_cal_used
                        ));
                    }
                }
            }

            if online {
                self.online_fitted_slot_for_fit_or_rebuild(module_item_id, true, sde)?;
            }
            Ok(())
        })();

        if let Err(e) = attempt {
            self.modules = prev_modules;
            // Restore queued pre-overload state stripped during offline refit/onlining attempts (#1387).
            self.pending_overload_modules = prev_pending_overload;
            self.recalculate_stats(sde);
            return Err(e);
        }
        Ok(())
    }

    /// Brings an offline fitted module online, checking maxGroupOnline and CPU/PG.
    fn check_required_skills(
        &self,
        module_type_id: TypeId,
        mod_name: &str,
        default_attributes: &HashMap<u16, f64>,
    ) -> Result<(), String> {
        for (skill_attr, level_attr) in [
            (attr_ids::REQUIRED_SKILL_1, attr_ids::REQUIRED_SKILL_1_LEVEL),
            (attr_ids::REQUIRED_SKILL_2, attr_ids::REQUIRED_SKILL_2_LEVEL),
            (attr_ids::REQUIRED_SKILL_3, attr_ids::REQUIRED_SKILL_3_LEVEL),
            (1285, 1286),
            (1289, 1287),
            (1290, 1288),
        ] {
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
                        return Err(format!(
                            "Missing required skill {req_skill_id} level {req_level} (trained: {trained_level}) for module {mod_name} (type {module_type_id})"
                        ));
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
        self.check_required_skills(module_type_id, &mod_type.name, &mod_type.default_attributes)
            .is_ok()
    }

    /// Brings a fitted low/med/high rack module (`11..=34`) online, checking skills, burnout,
    /// `maxGroupOnline`, and ship CPU/PG load (`#1675`). Rejects rigs and T3C subsystems.
    pub fn set_module_online(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.set_module_online_inner(module_item_id, sde, true, false)
    }

    /// Brings a fitted low/med/high rack module (`11..=34`) online without re-checking skills
    /// while still enforcing burnout, `maxGroupOnline`, and CPU/PG (`#1675`). Rejects rigs
    /// and T3C subsystems.
    pub fn set_module_online_skip_skills(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.set_module_online_inner(module_item_id, sde, false, false)
    }

    /// Brings an already-fitted ship slot online during snapshot rebuild or item fitting,
    /// including passive rigs and T3C subsystems whose online state cannot be toggled by players.
    pub fn online_fitted_slot_for_fit_or_rebuild(
        &mut self,
        module_item_id: i64,
        check_skills: bool,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        self.set_module_online_inner(module_item_id, sde, check_skills, true)
    }

    fn set_module_online_inner(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
        check_skills: bool,
        allow_passive_slots: bool,
    ) -> Result<(), String> {
        let mod_type_id = {
            let m = self
                .modules
                .get(&module_item_id)
                .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?;
            if !allow_passive_slots && !is_toggleable_module_slot_flag(m.flag_id) {
                return Err(format!(
                    "Cannot toggle online state for module {module_item_id} in non-rack slot {}: rigs and subsystems cannot be toggled online or offline",
                    m.flag_id
                ));
            }
            if m.max_hp > 0.0 && m.damage_hp >= m.max_hp - 1e-6 {
                return Err(format!(
                    "ModuleBurnedOut: module {module_item_id} is burned out (100% heat damage) and must be repaired before onlining"
                ));
            }
            m.type_id
        };
        let mod_type = sde
            .types
            .get(&mod_type_id)
            .ok_or_else(|| format!("Unknown module type {mod_type_id}"))?;
        if check_skills {
            self.check_required_skills(mod_type_id, &mod_type.name, &mod_type.default_attributes)?;
        }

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
                    return Err(format!(
                        "MaxGroupOnlineExceeded: module {} (group {}) limit is {limit}",
                        mod_type.name, mod_type.group_id
                    ));
                }
            }
        }

        let prev_load_cpu = self.ship.get_attribute(attr_ids::CPU_LOAD, sde);
        let prev_load_pg = self.ship.get_attribute(attr_ids::POWER_LOAD, sde);
        let cpu_avail = self.ship.get_attribute(attr_ids::CPU_OUTPUT, sde) - prev_load_cpu;
        let pg_avail = self.ship.get_attribute(attr_ids::POWER_OUTPUT, sde) - prev_load_pg;

        let prev_state = self.modules.get(&module_item_id).map(|m| m.state);
        let prev_pending_overload = self.pending_overload_modules.contains(&module_item_id);
        if let Some(m) = self.modules.get_mut(&module_item_id) {
            m.state = ModuleState::Online;
        }
        self.recalculate_stats(sde);

        if let Err(err) =
            self.check_cpu_pg_load(prev_load_cpu, prev_load_pg, cpu_avail, pg_avail, sde)
        {
            if let (Some(m), Some(st)) = (self.modules.get_mut(&module_item_id), prev_state) {
                m.state = st;
            }
            // Restore queued pre-overload state stripped by `recalculate_stats` during validation (#1387).
            if prev_pending_overload {
                self.pending_overload_modules.insert(module_item_id);
            }
            self.recalculate_stats(sde);
            return Err(err);
        }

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
                forced_offline.push(victim_id);
            }
            self.recalculate_stats(sde);
        }
        forced_offline
    }

    /// Takes an online fitted low/med/high rack module (`11..=34`) offline, removing its CPU/PG
    /// and online effects. Rejects rigs and T3C subsystems (`#1675`).
    pub fn take_module_offline(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        let flag_id = self
            .modules
            .get(&module_item_id)
            .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?
            .flag_id;
        if !is_toggleable_module_slot_flag(flag_id) {
            return Err(format!(
                "Cannot take module {module_item_id} in non-rack slot {flag_id} offline: rigs and subsystems cannot be toggled online or offline"
            ));
        }
        let m = self
            .modules
            .get_mut(&module_item_id)
            .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?;
        m.state = ModuleState::Offline;
        self.pending_overload_modules.remove(&module_item_id);
        self.recalculate_stats(sde);
        let _ = self.enforce_post_unfit_or_offline_constraints(sde);
        Ok(())
    }

    /// Unfits a module from the ship and recalculates stats.
    pub fn unfit_module(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<FittedModule, String> {
        let removed = self
            .modules
            .remove(&module_item_id)
            .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?;
        let had_pending_overload = self.pending_overload_modules.remove(&module_item_id);
        self.recalculate_stats(sde);
        if (125..=129).contains(&removed.flag_id) {
            let max_lo = self.ship.get_attribute(attr_ids::LOW_SLOTS, sde).max(0.0) as u16;
            let max_med = self.ship.get_attribute(attr_ids::MED_SLOTS, sde).max(0.0) as u16;
            let max_hi = self.ship.get_attribute(attr_ids::HI_SLOTS, sde).max(0.0) as u16;
            let slot_overflow = self.modules.values().any(|m| match m.flag_id {
                11..=18 => (m.flag_id - 11) >= max_lo,
                19..=26 => (m.flag_id - 19) >= max_med,
                27..=34 => (m.flag_id - 27) >= max_hi,
                _ => false,
            });
            if slot_overflow {
                self.modules.insert(module_item_id, removed);
                if had_pending_overload {
                    self.pending_overload_modules.insert(module_item_id);
                }
                self.recalculate_stats(sde);
                return Err(
                    "SubsystemHasFittedModules: Cannot unfit subsystem while modules occupy its slots"
                        .to_string(),
                );
            }
        }
        let _ = self.enforce_post_unfit_or_offline_constraints(sde);
        Ok(removed)
    }

    /// Loads a charge or script into a fitted module and recalculates stats.
    pub fn load_charge(
        &mut self,
        module_item_id: i64,
        charge_type_id: TypeId,
        quantity: u32,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        let m = self
            .modules
            .get_mut(&module_item_id)
            .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?;
        m.charge_type_id = Some(charge_type_id);
        m.charge_quantity = quantity;
        self.recalculate_stats(sde);
        Ok(())
    }

    /// Deactivates an active/overloaded module back to `ModuleState::Online`, removing its active-only modifiers.
    pub fn deactivate_module(
        &mut self,
        module_item_id: i64,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        {
            let mod_entry = self
                .modules
                .get_mut(&module_item_id)
                .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?;
            if mod_entry.state == ModuleState::Offline {
                return Err("Module is offline".into());
            }
            mod_entry.state = ModuleState::Online;
        }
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
        {
            let mod_entry = self
                .modules
                .get_mut(&module_item_id)
                .ok_or_else(|| format!("Module {module_item_id} is not fitted"))?;
            if mod_entry.state == ModuleState::Offline {
                return Err("Cannot activate an offline module".into());
            }
            if mod_entry.damage_hp >= mod_entry.max_hp {
                return Err("Module is burned out (100% heat damage)".into());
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
        let (flag_id, rack_idx, base_heat_dmg, has_thermo_mod) = {
            let m = self
                .modules
                .get(&module_id)
                .ok_or_else(|| format!("Module {module_id} not found"))?;
            let r_idx = match m.flag_id {
                27..=34 => 0, // High
                19..=26 => 1, // Med
                11..=18 => 2, // Low
                _ => return Err(format!("Module on flag {} is not in a heat rack", m.flag_id)),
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
                module_burned = true;
            }
        }

        // 3. Roll damage to adjacent modules in the same rack with independent per-slot rolls
        let mut adjacent_reports = Vec::new();
        let other_modules: Vec<(i64, u16)> = self
            .modules
            .values()
            .filter(|m| m.item_id != module_id)
            .filter(|m| match (rack_idx, m.flag_id) {
                (0, 27..=34) => true,
                (1, 19..=26) => true,
                (2, 11..=18) => true,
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

    /// Sets the active Tactical Destroyer stance (`group_id == 1306`) without cooldown check and recalculates ship stats (`feat:ships.ship-stance`).
    pub fn set_ship_stance(
        &mut self,
        stance_type_id: TypeId,
        sde: &SdeRegistry,
    ) -> Result<(), String> {
        let hull_type = sde
            .types
            .get(&self.ship.type_id)
            .ok_or_else(|| format!("Unknown ship hull type {}", self.ship.type_id))?;
        if hull_type.group_id != 1305 {
            return Err(format!(
                "Ship {} (type {}, group {}) is not a Tactical Destroyer (group 1305)",
                hull_type.name, self.ship.type_id, hull_type.group_id
            ));
        }
        let stance_type = sde
            .types
            .get(&stance_type_id)
            .ok_or_else(|| format!("Unknown stance type {stance_type_id}"))?;
        if stance_type.group_id != 1306 {
            return Err(format!(
                "Type {} ({}, group {}) is not a Tactical Destroyer stance (group 1306)",
                stance_type.name, stance_type_id, stance_type.group_id
            ));
        }
        if !Self::t3d_stance_belongs_to_hull(self.ship.type_id, stance_type_id) {
            return Err(format!(
                "Stance {} ({stance_type_id}) does not belong to hull {} ({})",
                stance_type.name, hull_type.name, self.ship.type_id
            ));
        }
        self.active_stance_type_id = Some(stance_type_id);
        self.recalculate_stats(sde);
        Ok(())
    }

    /// Switches the active Tactical Destroyer stance (`group_id == 1306`), enforcing the hull's `stanceSwitchTime` (`1985`, 10,000 ms) cooldown (`feat:ships.ship-stance`).
    pub fn switch_ship_stance(
        &mut self,
        stance_type_id: TypeId,
        now_ms: u64,
        sde: &SdeRegistry,
    ) -> Result<TypeId, String> {
        let hull_type = sde
            .types
            .get(&self.ship.type_id)
            .ok_or_else(|| format!("Unknown ship hull type {}", self.ship.type_id))?;
        if hull_type.group_id != 1305 {
            return Err(format!(
                "Ship {} (type {}, group {}) is not a Tactical Destroyer (group 1305)",
                hull_type.name, self.ship.type_id, hull_type.group_id
            ));
        }
        let stance_type = sde
            .types
            .get(&stance_type_id)
            .ok_or_else(|| format!("Unknown stance type {stance_type_id}"))?;
        if stance_type.group_id != 1306 {
            return Err(format!(
                "Type {} ({}, group {}) is not a Tactical Destroyer stance (group 1306)",
                stance_type.name, stance_type_id, stance_type.group_id
            ));
        }
        if !Self::t3d_stance_belongs_to_hull(self.ship.type_id, stance_type_id) {
            return Err(format!(
                "Stance {} ({stance_type_id}) does not belong to hull {} ({})",
                stance_type.name, hull_type.name, self.ship.type_id
            ));
        }
        let cooldown_ms = self.ship.get_attribute(1985, sde).max(0.0) as u64;
        if self.active_stance_type_id.is_some()
            && self.active_stance_type_id != Some(stance_type_id)
        {
            if let Some(last_ms) = self.last_stance_switch_ms {
                let elapsed = now_ms.saturating_sub(last_ms);
                if elapsed < cooldown_ms {
                    return Err(format!(
                        "StanceSwitchCooldownActive: {}ms remaining before next stance switch",
                        cooldown_ms - elapsed
                    ));
                }
            }
        }
        self.active_stance_type_id = Some(stance_type_id);
        self.last_stance_switch_ms = Some(now_ms);
        self.recalculate_stats(sde);
        Ok(stance_type_id)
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
