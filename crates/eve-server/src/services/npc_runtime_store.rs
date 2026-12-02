//! Pure per-system NPC runtime data model and partition invariants (`#1541` Track G3s-N2b).
//!
//! Live solar-system actors own their `Arc<SystemNpcRuntime>` partition in `SystemActorState` and
//! publish it lock-free in `SystemView`; Cold solar systems park their partitions in
//! `SystemRegistry::cold_npc_runtime`. This module holds zero locks and performs no DB access.

#![forbid(unsafe_code)]

use crate::combat::npc_ai_weapons_loot::ExtendedNpcWeaponRuntime;
use crate::services::combat_crimewatch::{EncounterWaveDirector, ExtendedNpcEntity};
use std::collections::{HashMap, HashSet};

/// Per-solar-system partition of in-memory runtime state for specialized/PvE NPCs and encounter
/// waves (`#1541` Track G3s-N2b).
///
/// Only `npc_entities` and `encounter_waves` are checkpointed across restarts; the remaining
/// four parts are runtime-only and start empty on restart or checkpoint clear.
#[derive(Debug, Default, Clone)]
pub struct SystemNpcRuntime {
    pub npc_entities: HashMap<i64, ExtendedNpcEntity>,
    pub encounter_waves: HashMap<u32, EncounterWaveDirector>,
    pub behavior_debugging_active: HashSet<i64>,
    pub destroyed_npc_cache: HashMap<i64, ExtendedNpcEntity>,
    pub npc_scrambled_ships: HashSet<i64>,
    pub extended_npc_weapon_runtime: HashMap<i64, ExtendedNpcWeaponRuntime>,
}

impl SystemNpcRuntime {
    /// Returns `true` when all six runtime collections in this solar-system partition are empty.
    pub fn is_empty(&self) -> bool {
        self.npc_entities.is_empty()
            && self.encounter_waves.is_empty()
            && self.behavior_debugging_active.is_empty()
            && self.destroyed_npc_cache.is_empty()
            && self.npc_scrambled_ships.is_empty()
            && self.extended_npc_weapon_runtime.is_empty()
    }

    /// Inserts or replaces an [`ExtendedNpcEntity`] in this system partition, asserting that
    /// `entity.solar_system_id == solar_system_id`.
    pub fn insert_npc_entity(&mut self, solar_system_id: u32, entity: ExtendedNpcEntity) {
        debug_assert_eq!(
            entity.solar_system_id, solar_system_id,
            "ExtendedNpcEntity {} inserted into partition {solar_system_id} has solar_system_id {}",
            entity.ball_id, entity.solar_system_id
        );
        self.npc_entities.insert(entity.ball_id, entity);
    }

    /// Inserts or replaces an [`EncounterWaveDirector`] in this system partition, asserting that
    /// `encounter.solar_system_id == solar_system_id`.
    pub fn insert_encounter_wave(
        &mut self,
        solar_system_id: u32,
        encounter: EncounterWaveDirector,
    ) {
        debug_assert_eq!(
            encounter.solar_system_id, solar_system_id,
            "EncounterWaveDirector {} inserted into partition {solar_system_id} has solar_system_id {}",
            encounter.encounter_id, encounter.solar_system_id
        );
        self.encounter_waves.insert(encounter.encounter_id, encounter);
    }

    /// Removes `ball_id` from `npc_entities` in this partition and drops any corresponding
    /// `extended_npc_weapon_runtime` entry.
    pub fn remove_npc_entity(&mut self, ball_id: i64) -> Option<ExtendedNpcEntity> {
        let removed = self.npc_entities.remove(&ball_id);
        self.extended_npc_weapon_runtime.remove(&ball_id);
        removed
    }

    /// Removes each `ball_id` in this partition and cleans corresponding weapon-runtime entries.
    pub fn remove_npc_entities<I>(&mut self, ball_ids: I) -> Vec<ExtendedNpcEntity>
    where
        I: IntoIterator<Item = i64>,
    {
        let mut removed = Vec::new();
        for ball_id in ball_ids {
            if let Some(ent) = self.remove_npc_entity(ball_id) {
                removed.push(ent);
            }
        }
        removed
    }

    /// Retains only NPC entities in this partition for which `keep` returns `true`, removes
    /// `extended_npc_weapon_runtime` entries for pruned NPCs, and returns the pruned ball IDs.
    pub fn retain_npc_entities(
        &mut self,
        mut keep: impl FnMut(&i64, &mut ExtendedNpcEntity) -> bool,
    ) -> Vec<i64> {
        let mut removed_ids = Vec::new();
        self.npc_entities.retain(|bid, entity| {
            if keep(bid, entity) {
                true
            } else {
                removed_ids.push(*bid);
                false
            }
        });
        for &ball_id in &removed_ids {
            self.extended_npc_weapon_runtime.remove(&ball_id);
        }
        removed_ids
    }

    /// Merges older Cold entries into `self` without clobbering concurrent live mutations made
    /// prior to Cold -> Live adoption (`#1541` Track G3s-N2b).
    ///
    /// For map collections, Cold entries are inserted only where `self` does not already hold
    /// that key. For set collections (`behavior_debugging_active`, `npc_scrambled_ships`), entries
    /// are unioned so neither live nor Cold entries are lost.
    pub(crate) fn merge_from_cold(&mut self, older_cold: &SystemNpcRuntime) {
        for (&k, v) in &older_cold.npc_entities {
            self.npc_entities.entry(k).or_insert_with(|| v.clone());
        }
        for (&k, v) in &older_cold.encounter_waves {
            self.encounter_waves.entry(k).or_insert_with(|| v.clone());
        }
        self.behavior_debugging_active
            .extend(older_cold.behavior_debugging_active.iter().copied());
        for (&k, v) in &older_cold.destroyed_npc_cache {
            self.destroyed_npc_cache
                .entry(k)
                .or_insert_with(|| v.clone());
        }
        self.npc_scrambled_ships
            .extend(older_cold.npc_scrambled_ships.iter().copied());
        for (&k, v) in &older_cold.extended_npc_weapon_runtime {
            self.extended_npc_weapon_runtime
                .entry(k)
                .or_insert_with(|| v.clone());
        }
    }
}

/// Asserts that every system-tagged entry in `part` belongs to `solar_system_id`.
pub(crate) fn assert_partition_system_invariant(solar_system_id: u32, part: &SystemNpcRuntime) {
    debug_assert!(
        part.npc_entities
            .values()
            .all(|e| e.solar_system_id == solar_system_id),
        "npc_entities partition {solar_system_id} contains entity from another solar system"
    );
    debug_assert!(
        part.encounter_waves
            .values()
            .all(|w| w.solar_system_id == solar_system_id),
        "encounter_waves partition {solar_system_id} contains encounter from another solar system"
    );
    debug_assert!(
        part.destroyed_npc_cache
            .values()
            .all(|e| e.solar_system_id == solar_system_id),
        "destroyed_npc_cache partition {solar_system_id} contains destroyed NPC from another solar system"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combat::npc_ai_weapons_loot::NpcCombatProfile;
    use eve_destiny::DamageVector;
    use glam::DVec3;

    fn make_npc(
        ball_id: i64,
        solar_system_id: u32,
        type_id: u32,
        bounty_isk: f64,
    ) -> ExtendedNpcEntity {
        ExtendedNpcEntity {
            ball_id,
            type_id,
            faction_id: 500_010,
            archetype: "Pirate".to_string(),
            solar_system_id,
            spawn_group_id: 1,
            target_id: None,
            aggression_threat: HashMap::new(),
            threat_table: HashMap::new(),
            bounty_isk,
            optimal_range: 5_000.0,
            orbit_range: 2_500.0,
            damage_vector: DamageVector::default(),
            entropic_cycles: 0,
            drifter_overshield_hp: 0.0,
            drifter_doomsday_fired: false,
            web_speed_factor: 0.0,
            web_range: 0.0,
            scram_strength: 0.0,
            scram_range: 0.0,
            neut_amount: 0.0,
            ecm_jammed: false,
            remote_shield_rep: 0.0,
            remote_armor_rep: 0.0,
            remote_rep_range: 0.0,
            tag_drop_type_id: None,
            spawn_position: DVec3::ZERO,
            sleeper_wh_class: 0,
            custom_cargo_loot: None,
        }
    }

    fn make_encounter(
        encounter_id: u32,
        solar_system_id: u32,
        current_wave: u32,
        trigger_ball_id: i64,
    ) -> EncounterWaveDirector {
        EncounterWaveDirector {
            encounter_id,
            solar_system_id,
            current_wave,
            max_waves: 3,
            trigger_ball_id,
            npc_type_id: 10_001,
            active_wave_ball_ids: vec![trigger_ball_id],
            completed: false,
            wave_npc_types: vec![vec![10_001]],
            origin_position: DVec3::ZERO,
            next_wave_pending: false,
        }
    }

    fn make_weapon_runtime(npc_type_id: u32, turret_cooldown_s: f64) -> ExtendedNpcWeaponRuntime {
        ExtendedNpcWeaponRuntime {
            npc_type_id,
            profile: NpcCombatProfile {
                bounty_isk: 0.0,
                max_velocity: 0.0,
                cruise_velocity: 0.0,
                orbit_range: 0.0,
                engagement_optimal_range: 0.0,
                total_nominal_dps: 0.0,
                nominal_damage_vector: DamageVector::default(),
                turret: None,
                missile: None,
                is_synthetic_fallback: true,
            },
            uses_synthetic_legacy: true,
            baseline_damage_vector: DamageVector::default(),
            baseline_optimal_range: 0.0,
            turret_cooldown_s,
            missile_cooldown_s: 0.0,
        }
    }

    #[test]
    fn merge_from_cold_preserves_live_mutations_and_unions_sets() {
        let sys_id = 30_000_142_u32;
        let mut live = SystemNpcRuntime::default();
        live.insert_npc_entity(sys_id, make_npc(100, sys_id, 10_001, 99_999.0));
        live.insert_encounter_wave(sys_id, make_encounter(1, sys_id, 2, 100));
        live.behavior_debugging_active.insert(10);
        live.destroyed_npc_cache
            .insert(200, make_npc(200, sys_id, 10_002, 55_555.0));
        live.npc_scrambled_ships.insert(300);
        live.extended_npc_weapon_runtime
            .insert(100, make_weapon_runtime(10_001, 7.5));

        let mut cold = SystemNpcRuntime::default();
        // Conflicting keys (must NOT overwrite live) + cold-only keys (MUST be adopted).
        cold.insert_npc_entity(sys_id, make_npc(100, sys_id, 10_001, 1_111.0));
        cold.insert_npc_entity(sys_id, make_npc(101, sys_id, 10_003, 2_222.0));
        cold.insert_encounter_wave(sys_id, make_encounter(1, sys_id, 1, 100));
        cold.insert_encounter_wave(sys_id, make_encounter(2, sys_id, 1, 101));
        cold.behavior_debugging_active.insert(11);
        cold.destroyed_npc_cache
            .insert(200, make_npc(200, sys_id, 10_002, 1_234.0));
        cold.destroyed_npc_cache
            .insert(201, make_npc(201, sys_id, 10_004, 3_333.0));
        cold.npc_scrambled_ships.insert(301);
        cold.extended_npc_weapon_runtime
            .insert(100, make_weapon_runtime(10_001, 1.0));
        cold.extended_npc_weapon_runtime
            .insert(101, make_weapon_runtime(10_003, 4.0));

        live.merge_from_cold(&cold);
        assert_partition_system_invariant(sys_id, &live);

        assert_eq!(live.npc_entities[&100].bounty_isk, 99_999.0);
        assert_eq!(live.npc_entities[&101].bounty_isk, 2_222.0);
        assert_eq!(live.encounter_waves[&1].current_wave, 2);
        assert_eq!(live.encounter_waves[&2].current_wave, 1);
        assert_eq!(live.behavior_debugging_active, HashSet::from([10, 11]));
        assert_eq!(live.destroyed_npc_cache[&200].bounty_isk, 55_555.0);
        assert_eq!(live.destroyed_npc_cache[&201].bounty_isk, 3_333.0);
        assert_eq!(live.npc_scrambled_ships, HashSet::from([300, 301]));
        assert_eq!(live.extended_npc_weapon_runtime[&100].turret_cooldown_s, 7.5);
        assert_eq!(live.extended_npc_weapon_runtime[&101].turret_cooldown_s, 4.0);
    }

    #[test]
    fn retain_and_remove_npc_entities_clean_weapon_runtime_and_return_removed_ids() {
        let sys_id = 30_000_142_u32;
        let mut part = SystemNpcRuntime::default();
        assert!(part.is_empty());

        for bid in [1_i64, 2, 3] {
            part.insert_npc_entity(sys_id, make_npc(bid, sys_id, 10_001, 100.0));
            part.extended_npc_weapon_runtime
                .insert(bid, make_weapon_runtime(10_001, 2.0));
        }
        assert!(!part.is_empty());

        let mut pruned = part.retain_npc_entities(|&bid, _| bid == 2);
        pruned.sort_unstable();
        assert_eq!(pruned, vec![1, 3]);
        assert!(!part.extended_npc_weapon_runtime.contains_key(&1));
        assert!(part.extended_npc_weapon_runtime.contains_key(&2));
        assert!(!part.extended_npc_weapon_runtime.contains_key(&3));

        assert!(part.remove_npc_entity(2).is_some());
        assert!(part.is_empty());
    }
}
