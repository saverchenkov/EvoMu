//! Single-copy NPC runtime state owned by `SystemRegistry` (`#1541`).
//!
//! Partitioned per `solar_system_id` (`SystemNpcRuntime`) behind one `RankedRwLock`.
//! Lock rule: while the store lock is held, a closure must not start a world write transaction,
//! call a `SystemHandle`, or call another store helper.

#![forbid(unsafe_code)]

use crate::combat::npc_ai_weapons_loot::ExtendedNpcWeaponRuntime;
use crate::services::combat_crimewatch::{EncounterWaveDirector, ExtendedNpcEntity};
use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};
use eve_db::{WorldRepository, WorldStateSnapshot};
use std::collections::{HashMap, HashSet};

/// Ranked lock guarding [`NpcRuntimeState`] on `SystemRegistry`.
pub type NpcRuntimeLock = RankedRwLock<NpcRuntimeState, RANK_LEAF>;

/// Per-solar-system partition of in-memory runtime state for specialized/PvE NPCs and encounter
/// waves (`#1541` Track G3s-N2a).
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

    /// Retains only NPC entities in this partition for which `keep` returns `true` and removes
    /// `extended_npc_weapon_runtime` entries for pruned NPCs.
    pub fn retain_npc_entities(
        &mut self,
        mut keep: impl FnMut(&i64, &mut ExtendedNpcEntity) -> bool,
    ) {
        let mut removed_ids = Vec::new();
        self.npc_entities.retain(|bid, entity| {
            if keep(bid, entity) {
                true
            } else {
                removed_ids.push(*bid);
                false
            }
        });
        for ball_id in removed_ids {
            self.extended_npc_weapon_runtime.remove(&ball_id);
        }
    }
}

/// Single-copy in-memory runtime store partitioned by `solar_system_id` (`#1541`).
///
/// Invariant: only non-empty [`SystemNpcRuntime`] partitions are stored; removing the last entry
/// from a system partition immediately prunes its key.
#[derive(Debug, Default)]
pub struct NpcRuntimeState {
    systems: HashMap<u32, SystemNpcRuntime>,
}

fn prune_if_empty(systems: &mut HashMap<u32, SystemNpcRuntime>, solar_system_id: u32) {
    if systems
        .get(&solar_system_id)
        .is_some_and(SystemNpcRuntime::is_empty)
    {
        systems.remove(&solar_system_id);
    }
}

struct PruneEmptyPartitionGuard<'a> {
    systems: &'a mut HashMap<u32, SystemNpcRuntime>,
    solar_system_id: u32,
}

impl Drop for PruneEmptyPartitionGuard<'_> {
    fn drop(&mut self) {
        prune_if_empty(self.systems, self.solar_system_id);
    }
}

fn read<R>(store: &NpcRuntimeLock, f: impl FnOnce(&NpcRuntimeState) -> R) -> R {
    let guard = store.read().unwrap_or_else(|e| e.into_inner());
    f(&guard)
}

fn mutate<R>(store: &NpcRuntimeLock, f: impl FnOnce(&mut NpcRuntimeState) -> R) -> R {
    let mut guard = store.write().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn assert_partition_system_invariant(solar_system_id: u32, part: &SystemNpcRuntime) {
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

/// Executes a read-only closure over `solar_system_id`'s partition under the store read lock.
/// Absent partitions read as empty without inserting into the store.
pub fn read_system<R>(
    store: &NpcRuntimeLock,
    solar_system_id: u32,
    f: impl FnOnce(&SystemNpcRuntime) -> R,
) -> R {
    read(store, |rt| {
        if let Some(part) = rt.systems.get(&solar_system_id) {
            f(part)
        } else {
            let empty = SystemNpcRuntime::default();
            f(&empty)
        }
    })
}

/// Executes a mutating closure over `solar_system_id`'s partition under the store write lock
/// without opening a world transaction, cloning state, or serializing JSON.
///
/// Creates the partition on demand and prunes it immediately afterward if empty.
pub fn mutate_system<R>(
    store: &NpcRuntimeLock,
    solar_system_id: u32,
    f: impl FnOnce(&mut SystemNpcRuntime) -> R,
) -> R {
    mutate(store, |rt| {
        let _prune = PruneEmptyPartitionGuard {
            systems: &mut rt.systems,
            solar_system_id,
        };
        let part = _prune.systems.entry(solar_system_id).or_default();
        let out = f(part);
        assert_partition_system_invariant(solar_system_id, part);
        out
    })
}

/// Executes an infallible closure with both `&mut WorldStateSnapshot` and `solar_system_id`'s
/// `&mut SystemNpcRuntime` inside `db.with_mut_snapshot`, acquiring the NPC store write lock after
/// the world writer (`RANK_WORLD_INNER` -> `RANK_LEAF`) and pruning empty partitions afterward.
pub fn with_mut_world_and_system_npc_runtime<R>(
    db: &WorldRepository,
    store: &NpcRuntimeLock,
    solar_system_id: u32,
    f: impl FnOnce(&mut WorldStateSnapshot, &mut SystemNpcRuntime) -> R,
) -> R {
    db.with_mut_snapshot(|snap| {
        mutate_system(store, solar_system_id, |part| f(snap, part))
    })
}

/// Cross-system R4 helper: finds the `solar_system_id` partition holding `ball_id` in
/// `npc_entities`, if any.
pub fn find_npc_system_id(store: &NpcRuntimeLock, ball_id: i64) -> Option<u32> {
    read(store, |rt| {
        rt.systems
            .iter()
            .find_map(|(&sys_id, part)| part.npc_entities.contains_key(&ball_id).then_some(sys_id))
    })
}

/// Cross-system R4 helper: mutates the [`ExtendedNpcEntity`] for `ball_id` in whichever system
/// partition owns it, returning `None` if absent.
pub fn mutate_npc_any_system<R>(
    store: &NpcRuntimeLock,
    ball_id: i64,
    f: impl FnOnce(&mut ExtendedNpcEntity) -> R,
) -> Option<R> {
    mutate(store, |rt| {
        for (&sys_id, part) in &mut rt.systems {
            if let Some(npc) = part.npc_entities.get_mut(&ball_id) {
                let out = f(npc);
                debug_assert_eq!(npc.solar_system_id, sys_id);
                return Some(out);
            }
        }
        None
    })
}

/// Cross-system R4 helper: removes the [`ExtendedNpcEntity`] for `ball_id` (and its weapon
/// runtime) from whichever system partition owns it, pruning that partition if it becomes empty.
pub fn remove_npc_any_system(store: &NpcRuntimeLock, ball_id: i64) -> Option<ExtendedNpcEntity> {
    mutate(store, |rt| {
        let target_sys = rt.systems.iter().find_map(|(&sys_id, part)| {
            part.npc_entities.contains_key(&ball_id).then_some(sys_id)
        })?;
        let removed = rt
            .systems
            .get_mut(&target_sys)
            .and_then(|part| part.remove_npc_entity(ball_id));
        prune_if_empty(&mut rt.systems, target_sys);
        removed
    })
}

/// Cross-system R4 helper: visits every stored non-empty `(solar_system_id, &SystemNpcRuntime)`
/// partition once under the store read lock.
pub fn visit_all_partitions(
    store: &NpcRuntimeLock,
    mut visitor: impl FnMut(u32, &SystemNpcRuntime),
) {
    read(store, |rt| {
        for (&sys_id, part) in &rt.systems {
            debug_assert!(!part.is_empty(), "empty partition {sys_id} stored in NpcRuntimeState");
            visitor(sys_id, part);
        }
    });
}

/// Cross-system R4 helper: replaces all partitions atomically (checkpoint load), skipping empty
/// partitions and validating per-system invariants.
pub fn replace_all_partitions(
    store: &NpcRuntimeLock,
    partitions: impl IntoIterator<Item = (u32, SystemNpcRuntime)>,
) {
    mutate(store, |rt| {
        rt.systems.clear();
        for (sys_id, part) in partitions {
            if part.is_empty() {
                continue;
            }
            assert_partition_system_invariant(sys_id, &part);
            rt.systems.insert(sys_id, part);
        }
    });
}

/// Cross-system R4 helper: clears all partitions from the store.
pub fn clear_all_partitions(store: &NpcRuntimeLock) {
    mutate(store, |rt| {
        rt.systems.clear();
    });
}

/// Cross-system R4 helper: removes `entity_id` from `behavior_debugging_active` across all system
/// partitions (pruning any partition that becomes empty) and returns whether `caller_system_id`'s
/// partition still has active debugging entries (`false` when `caller_system_id` is `None`).
pub fn remove_behavior_debugging_any_system(
    store: &NpcRuntimeLock,
    entity_id: i64,
    caller_system_id: Option<u32>,
) -> bool {
    mutate(store, |rt| {
        rt.systems.retain(|_, part| {
            part.behavior_debugging_active.remove(&entity_id);
            !part.is_empty()
        });
        caller_system_id
            .and_then(|sys_id| rt.systems.get(&sys_id))
            .is_some_and(|part| !part.behavior_debugging_active.is_empty())
    })
}

#[cfg(test)]
pub(crate) fn has_partition(store: &NpcRuntimeLock, solar_system_id: u32) -> bool {
    read(store, |rt| rt.systems.contains_key(&solar_system_id))
}

#[cfg(test)]
pub(crate) fn partition_count(store: &NpcRuntimeLock) -> usize {
    read(store, |rt| rt.systems.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::combat::npc_ai_weapons_loot::NpcCombatProfile;
    use eve_destiny::DamageVector;
    use glam::DVec3;

    fn make_npc(ball_id: i64, solar_system_id: u32, type_id: u32, bounty_isk: f64) -> ExtendedNpcEntity {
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
    fn t1_partition_isolation_across_all_six_parts_with_identical_ids() {
        let lock: NpcRuntimeLock = RankedRwLock::new(NpcRuntimeState::default());
        let sys_a = 30_000_142_u32;
        let sys_b = 30_000_144_u32;
        let shared_ball = 7_777_001_i64;
        let shared_enc = 42_u32;
        let shared_debug = 8_888_001_i64;
        let shared_ship = 9_999_001_i64;

        mutate_system(&lock, sys_a, |part| {
            part.insert_npc_entity(sys_a, make_npc(shared_ball, sys_a, 10_001, 11_111.0));
            part.insert_encounter_wave(sys_a, make_encounter(shared_enc, sys_a, 1, shared_ball));
            part.behavior_debugging_active.insert(shared_debug);
            part.destroyed_npc_cache
                .insert(shared_ball, make_npc(shared_ball, sys_a, 10_002, 22_222.0));
            part.npc_scrambled_ships.insert(shared_ship);
            part.extended_npc_weapon_runtime
                .insert(shared_ball, make_weapon_runtime(10_001, 4.5));
        });

        mutate_system(&lock, sys_b, |part| {
            part.insert_npc_entity(sys_b, make_npc(shared_ball, sys_b, 20_001, 33_333.0));
            part.insert_encounter_wave(sys_b, make_encounter(shared_enc, sys_b, 2, shared_ball + 1));
            part.behavior_debugging_active.insert(shared_debug);
            part.destroyed_npc_cache
                .insert(shared_ball, make_npc(shared_ball, sys_b, 20_002, 44_444.0));
            part.npc_scrambled_ships.insert(shared_ship);
            part.extended_npc_weapon_runtime
                .insert(shared_ball, make_weapon_runtime(20_001, 9.25));
        });

        assert_eq!(partition_count(&lock), 2);
        // Reading an unpopulated system returns default empty without creating a partition.
        let unpopulated = read_system(&lock, 30_999_999, |part| part.is_empty());
        assert!(unpopulated);
        assert!(!has_partition(&lock, 30_999_999));

        // Mutate & clear all six parts in sys_a; sys_b must remain completely intact.
        mutate_system(&lock, sys_a, |part| {
            assert_eq!(
                part.extended_npc_weapon_runtime.remove(&shared_ball).unwrap().npc_type_id,
                10_001
            );
            assert_eq!(part.remove_npc_entity(shared_ball).unwrap().solar_system_id, sys_a);
            assert_eq!(part.encounter_waves.remove(&shared_enc).unwrap().current_wave, 1);
            assert!(part.behavior_debugging_active.remove(&shared_debug));
            assert_eq!(part.destroyed_npc_cache.remove(&shared_ball).unwrap().type_id, 10_002);
            assert!(part.npc_scrambled_ships.remove(&shared_ship));
        });
        assert!(!has_partition(&lock, sys_a));
        assert_eq!(partition_count(&lock), 1);

        read_system(&lock, sys_b, |part| {
            let npc = part.npc_entities.get(&shared_ball).expect("sys_b npc");
            assert_eq!(npc.type_id, 20_001);
            assert_eq!(npc.bounty_isk, 33_333.0);
            assert_eq!(part.encounter_waves[&shared_enc].current_wave, 2);
            assert!(part.behavior_debugging_active.contains(&shared_debug));
            assert_eq!(part.destroyed_npc_cache[&shared_ball].type_id, 20_002);
            assert!(part.npc_scrambled_ships.contains(&shared_ship));
            assert_eq!(part.extended_npc_weapon_runtime[&shared_ball].turret_cooldown_s, 9.25);
        });
    }

    #[test]
    fn t3_empty_partition_pruning_on_all_mutation_and_removal_paths() {
        let lock: NpcRuntimeLock = RankedRwLock::new(NpcRuntimeState::default());
        let sys_a = 30_000_142_u32;
        let sys_b = 30_000_144_u32;

        // Empty mutate_system closure creates no partition.
        mutate_system(&lock, sys_a, |_part| {});
        assert!(!has_partition(&lock, sys_a));

        // Each of the 6 part types creates and then prunes when emptied.
        mutate_system(&lock, sys_a, |part| {
            part.insert_npc_entity(sys_a, make_npc(1, sys_a, 10_001, 0.0));
            part.insert_npc_entity(sys_a, make_npc(2, sys_a, 10_001, 0.0));
        });
        mutate_system(&lock, sys_a, |part| {
            let _ = part.remove_npc_entity(1);
        });
        assert!(has_partition(&lock, sys_a));
        mutate_system(&lock, sys_a, |part| {
            let _ = part.remove_npc_entities([2]);
        });
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.insert_npc_entity(sys_a, make_npc(3, sys_a, 10_001, 0.0));
        });
        mutate_system(&lock, sys_a, |part| {
            part.retain_npc_entities(|_, _| false);
        });
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.insert_encounter_wave(sys_a, make_encounter(10, sys_a, 1, 3));
        });
        mutate_system(&lock, sys_a, |part| {
            part.encounter_waves.remove(&10);
        });
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.behavior_debugging_active.insert(50);
        });
        mutate_system(&lock, sys_a, |part| {
            part.behavior_debugging_active.remove(&50);
        });
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.destroyed_npc_cache.insert(60, make_npc(60, sys_a, 10_001, 0.0));
        });
        mutate_system(&lock, sys_a, |part| {
            part.destroyed_npc_cache.remove(&60);
        });
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.npc_scrambled_ships.insert(70);
        });
        mutate_system(&lock, sys_a, |part| {
            part.npc_scrambled_ships.remove(&70);
        });
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.extended_npc_weapon_runtime
                .insert(80, make_weapon_runtime(10_001, 1.0));
        });
        mutate_system(&lock, sys_a, |part| {
            part.extended_npc_weapon_runtime.remove(&80);
        });
        assert!(!has_partition(&lock, sys_a));

        // Combined world + system NPC mutation prunes when emptied, and no-op creates no partition.
        let db = WorldRepository::with_demo_seed_in_memory();
        with_mut_world_and_system_npc_runtime(&db, &lock, sys_a, |snap, _part| {
            snap.next_entity_id += 1;
        });
        assert!(!has_partition(&lock, sys_a));
        with_mut_world_and_system_npc_runtime(&db, &lock, sys_a, |_snap, part| {
            part.insert_npc_entity(sys_a, make_npc(90, sys_a, 10_001, 0.0));
        });
        assert!(has_partition(&lock, sys_a));
        with_mut_world_and_system_npc_runtime(&db, &lock, sys_a, |_snap, part| {
            let _ = part.remove_npc_entity(90);
        });
        assert!(!has_partition(&lock, sys_a));

        // remove_npc_any_system & remove_behavior_debugging_any_system prune emptied partitions.
        mutate_system(&lock, sys_a, |part| {
            part.insert_npc_entity(sys_a, make_npc(101, sys_a, 10_001, 0.0));
        });
        assert!(remove_npc_any_system(&lock, 101).is_some());
        assert!(!has_partition(&lock, sys_a));

        mutate_system(&lock, sys_a, |part| {
            part.behavior_debugging_active.insert(555);
        });
        mutate_system(&lock, sys_b, |part| {
            part.behavior_debugging_active.insert(555);
            part.behavior_debugging_active.insert(556);
        });
        assert!(remove_behavior_debugging_any_system(&lock, 555, Some(sys_b)));
        assert!(!has_partition(&lock, sys_a));
        assert!(has_partition(&lock, sys_b));
        assert!(!remove_behavior_debugging_any_system(&lock, 556, Some(sys_b)));
        assert!(!has_partition(&lock, sys_b));

        // replace_all_partitions drops empty partitions.
        let mut nonempty = SystemNpcRuntime::default();
        nonempty.npc_scrambled_ships.insert(1);
        replace_all_partitions(
            &lock,
            [(sys_a, SystemNpcRuntime::default()), (sys_b, nonempty)],
        );
        assert!(!has_partition(&lock, sys_a));
        assert!(has_partition(&lock, sys_b));
        clear_all_partitions(&lock);
        assert_eq!(partition_count(&lock), 0);
    }

    #[test]
    fn t4_cross_system_helpers_locate_mutate_remove_and_visit_partitions() {
        let lock: NpcRuntimeLock = RankedRwLock::new(NpcRuntimeState::default());
        let (s1, s2, s3) = (30_000_142_u32, 30_000_144_u32, 31_000_005_u32);
        mutate_system(&lock, s1, |p| p.insert_npc_entity(s1, make_npc(1_001, s1, 10_001, 100.0)));
        mutate_system(&lock, s2, |p| p.insert_npc_entity(s2, make_npc(2_002, s2, 10_002, 200.0)));
        mutate_system(&lock, s3, |p| p.insert_npc_entity(s3, make_npc(3_003, s3, 10_003, 300.0)));

        assert_eq!(find_npc_system_id(&lock, 1_001), Some(s1));
        assert_eq!(find_npc_system_id(&lock, 2_002), Some(s2));
        assert_eq!(find_npc_system_id(&lock, 3_003), Some(s3));
        assert_eq!(find_npc_system_id(&lock, 9_999), None);

        let updated = mutate_npc_any_system(&lock, 2_002, |npc| {
            npc.ecm_jammed = true;
            npc.bounty_isk
        });
        assert_eq!(updated, Some(200.0));
        assert!(read_system(&lock, s2, |p| p.npc_entities[&2_002].ecm_jammed));

        let mut seen = Vec::new();
        visit_all_partitions(&lock, |sid, part| seen.push((sid, part.npc_entities.len())));
        seen.sort_by_key(|&(sid, _)| sid);
        assert_eq!(seen, vec![(s1, 1), (s2, 1), (s3, 1)]);

        assert_eq!(remove_npc_any_system(&lock, 2_002).unwrap().solar_system_id, s2);
        assert!(!has_partition(&lock, s2));

        let mut seen_after = Vec::new();
        visit_all_partitions(&lock, |sid, _| seen_after.push(sid));
        seen_after.sort();
        assert_eq!(seen_after, vec![s1, s3]);
    }
}
