//! Pure per-system NPC runtime data model and partition invariants (`#1541` Track G3s-N2b).
//!
//! Live solar-system actors own their `Arc<SystemNpcRuntime>` partition in `SystemActorState` and
//! publish it lock-free in `SystemView`; Cold solar systems park their partitions in
//! `SystemRegistry::cold_npc_runtime`. This module holds zero locks and performs no DB access.

#![forbid(unsafe_code)]

pub use crate::system_actor::npc_tactical_state_types::SystemNpcRuntime;
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use crate::system_actor::npc_tactical_state_types::assert_partition_system_invariant;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combat::npc_ai_weapons_loot::{ExtendedNpcWeaponRuntime, NpcCombatProfile};
    use crate::services::combat_crimewatch::{EncounterWaveDirector, ExtendedNpcEntity};
    use eve_destiny::DamageVector;
    use glam::DVec3;
    use std::collections::{HashMap, HashSet};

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
