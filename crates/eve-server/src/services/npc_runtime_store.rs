//! Single-copy NPC runtime state owned by `SystemRegistry` (`#1541`).
//!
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

/// Single-copy in-memory runtime store for specialized/PvE NPCs and encounter waves.
///
/// Only `npc_entities` and `encounter_waves` are checkpointed across restarts; the remaining
/// four maps are runtime-only and start empty on restart or checkpoint clear.
#[derive(Debug, Default)]
pub struct NpcRuntimeState {
    pub npc_entities: HashMap<i64, ExtendedNpcEntity>,
    pub encounter_waves: HashMap<u32, EncounterWaveDirector>,
    pub behavior_debugging_active: HashSet<i64>,
    pub destroyed_npc_cache: HashMap<i64, ExtendedNpcEntity>,
    pub npc_scrambled_ships: HashMap<u32, HashSet<i64>>,
    pub extended_npc_weapon_runtime: HashMap<(u32, i64), ExtendedNpcWeaponRuntime>,
}

impl NpcRuntimeState {
    /// Removes an NPC entity from `npc_entities` by `ball_id` and cleans its `(system, ball_id)`
    /// weapon-runtime entry when present.
    pub fn remove_npc_entity(&mut self, ball_id: i64) -> Option<ExtendedNpcEntity> {
        let removed = self.npc_entities.remove(&ball_id);
        if let Some(ref npc) = removed {
            self.extended_npc_weapon_runtime
                .remove(&(npc.solar_system_id, ball_id));
        }
        removed
    }

    /// Removes `ball_id` from `npc_entities` only if it belongs to `solar_system_id`, and drops
    /// any `(solar_system_id, ball_id)` weapon-runtime entry without disturbing other systems.
    pub fn remove_npc_entity_in_system(
        &mut self,
        solar_system_id: u32,
        ball_id: i64,
    ) -> Option<ExtendedNpcEntity> {
        let matches_system = self
            .npc_entities
            .get(&ball_id)
            .is_some_and(|e| e.solar_system_id == solar_system_id);
        let removed = if matches_system {
            self.npc_entities.remove(&ball_id)
        } else {
            None
        };
        self.extended_npc_weapon_runtime
            .remove(&(solar_system_id, ball_id));
        removed
    }

    /// Removes each `ball_id` scoped to `solar_system_id` and cleans corresponding weapon-runtime
    /// entries.
    pub fn remove_npc_entities_in_system<I>(
        &mut self,
        solar_system_id: u32,
        ball_ids: I,
    ) -> Vec<ExtendedNpcEntity>
    where
        I: IntoIterator<Item = i64>,
    {
        let mut removed = Vec::new();
        for ball_id in ball_ids {
            if let Some(ent) = self.remove_npc_entity_in_system(solar_system_id, ball_id) {
                removed.push(ent);
            }
        }
        removed
    }

    /// Retains only NPC entities in `solar_system_id` for which `keep` returns `true` (entities in
    /// other systems stay untouched) and removes `(solar_system_id, ball_id)` weapon-runtime entries
    /// for pruned NPCs.
    pub fn retain_npc_entities_in_system(
        &mut self,
        solar_system_id: u32,
        mut keep: impl FnMut(&i64, &mut ExtendedNpcEntity) -> bool,
    ) {
        let mut removed_ids = Vec::new();
        self.npc_entities.retain(|bid, entity| {
            if entity.solar_system_id != solar_system_id {
                return true;
            }
            if keep(bid, entity) {
                true
            } else {
                removed_ids.push(*bid);
                false
            }
        });
        for ball_id in removed_ids {
            self.extended_npc_weapon_runtime
                .remove(&(solar_system_id, ball_id));
        }
    }

    /// Clears every entry from `npc_entities` and `extended_npc_weapon_runtime`.
    pub fn clear_all_npc_entities(&mut self) {
        self.npc_entities.clear();
        self.extended_npc_weapon_runtime.clear();
    }
}

/// Executes a read-only closure under the NPC runtime store read lock.
pub fn read<R>(store: &NpcRuntimeLock, f: impl FnOnce(&NpcRuntimeState) -> R) -> R {
    let guard = store.read().unwrap_or_else(|e| e.into_inner());
    f(&guard)
}

/// Executes a mutating closure under the NPC runtime store write lock without opening a world
/// transaction, cloning state, or serializing JSON.
pub fn mutate<R>(store: &NpcRuntimeLock, f: impl FnOnce(&mut NpcRuntimeState) -> R) -> R {
    let mut guard = store.write().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Executes an infallible closure with both `&mut WorldStateSnapshot` and `&mut NpcRuntimeState`
/// inside `db.with_mut_snapshot`, acquiring the NPC store write lock after the world writer
/// (`RANK_WORLD_INNER` -> `RANK_LEAF`).
pub fn with_mut_world_and_npc_runtime<R>(
    db: &WorldRepository,
    store: &NpcRuntimeLock,
    f: impl FnOnce(&mut WorldStateSnapshot, &mut NpcRuntimeState) -> R,
) -> R {
    db.with_mut_snapshot(|snap| {
        let mut guard = store.write().unwrap_or_else(|e| e.into_inner());
        f(snap, &mut guard)
    })
}
