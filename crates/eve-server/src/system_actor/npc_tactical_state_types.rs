//! Pure POD tactical, sentry, and NPC runtime state types owned by `system_actor` (`#1681`).
//!
//! Moved down from upper `world-sim` modules (`tactical_modules`, `tactical_modules_probes`,
//! `combat_crimewatch`, `npc_runtime_store`, `combat::npc_ai`, and `combat::npc_ai_weapons_loot`)
//! so `system_actor` and `router` own/reference these runtime state shapes without upward
//! dependencies or lock acquisitions, while the original upper modules re-export them downward
//! for source compatibility.

#![forbid(unsafe_code)]

use super::actor_state_types::{ActiveInterdictionProbe, LauncherFireStamp};
use eve_destiny::{Ball, DamageVector, MovementMode};
use glam::DVec3;
use std::collections::{HashMap, HashSet};

// --- Tactical runtime types (moved from services::tactical_modules / tactical_modules_probes) ---

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingWubbleProbe {
    pub probe_id: i64,
    pub solar_system_id: u32,
    pub position: DVec3,
    pub radius_m: f64,
    pub remaining_arming_s: f64,
    pub duration_s: f64,
    pub velocity_multiplier: f64,
    pub detonated: bool,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ActiveWubbleDebuff {
    pub remaining_s: f64,
    pub velocity_multiplier: f64,
}

/// Per-system runtime state for launched interdiction and Stasis Webification probes plus
/// launcher firing cadence stamps, owned directly inside [`crate::system_actor::SystemActorState`].
#[derive(Debug, Clone, Default)]
pub struct TacticalSystemRuntime {
    pub pending_wubble_probes: Vec<PendingWubbleProbe>,
    pub active_wubble_debuffs: HashMap<i64, ActiveWubbleDebuff>,
    pub active_interdiction_probes: HashMap<i64, ActiveInterdictionProbe>,
    pub launcher_last_fire: HashMap<i64, LauncherFireStamp>,
}

impl TacticalSystemRuntime {
    pub fn clear(&mut self) {
        self.pending_wubble_probes.clear();
        self.active_wubble_debuffs.clear();
        self.active_interdiction_probes.clear();
        self.launcher_last_fire.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.pending_wubble_probes.is_empty()
            && self.active_wubble_debuffs.is_empty()
            && self.active_interdiction_probes.is_empty()
            && self.launcher_last_fire.is_empty()
    }
}

// --- Sentry & extended NPC types (moved from services::combat_crimewatch) ---

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SentryAggressionState {
    pub solar_system_id: u32,
    pub offender_char_id: i64,
    pub offender_ship_id: i64,
    pub sentry_origin: DVec3,
    pub active_on_grid: bool,
    pub total_sentry_damage_dealt: f64,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExtendedNpcEntity {
    pub ball_id: i64,
    pub type_id: u32,
    pub faction_id: u32,
    pub archetype: String,
    pub solar_system_id: u32,
    pub spawn_group_id: u32,
    pub target_id: Option<i64>,
    pub aggression_threat: HashMap<i64, f64>,
    pub threat_table: HashMap<i64, f64>,
    pub bounty_isk: f64,
    pub optimal_range: f64,
    pub orbit_range: f64,
    pub damage_vector: DamageVector,
    pub entropic_cycles: u32,
    pub drifter_overshield_hp: f64,
    pub drifter_doomsday_fired: bool,
    pub web_speed_factor: f64,
    pub web_range: f64,
    pub scram_strength: f64,
    pub scram_range: f64,
    pub neut_amount: f64,
    pub ecm_jammed: bool,
    pub remote_shield_rep: f64,
    pub remote_armor_rep: f64,
    pub remote_rep_range: f64,
    pub tag_drop_type_id: Option<u32>,
    pub spawn_position: DVec3,
    pub sleeper_wh_class: u8,
    pub custom_cargo_loot: Option<(u32, i64)>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EncounterWaveDirector {
    pub encounter_id: u32,
    pub solar_system_id: u32,
    pub current_wave: u32,
    pub max_waves: u32,
    pub trigger_ball_id: i64,
    pub npc_type_id: u32,
    pub active_wave_ball_ids: Vec<i64>,
    pub completed: bool,
    pub wave_npc_types: Vec<Vec<u32>>,
    pub origin_position: DVec3,
    pub next_wave_pending: bool,
}

// --- NPC combat profile & weapon runtime types (moved from combat::npc_ai_weapons_loot) ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NpcWeaponKind {
    Laser,
    Hybrid,
    Projectile,
    Missile,
    TriglavianBeam,
    Vorton,
}

impl NpcWeaponKind {
    pub fn fx_guid(self) -> &'static str {
        match self {
            Self::Laser => "effects.Laser",
            Self::Hybrid => "effects.HybridFired",
            Self::Projectile => "effects.ProjectileFired",
            Self::Missile => "effects.MissileDeployment",
            Self::TriglavianBeam => "effects.TriglavianBeam",
            Self::Vorton => "effects.AttackMode",
        }
    }
}

#[derive(Debug, Clone)]
pub struct NpcTurretProfile {
    pub kind: NpcWeaponKind,
    pub fx_guid: String,
    pub gfx_type_id: Option<u32>,
    pub shot_damage: DamageVector,
    pub cycle_duration_s: f64,
    pub optimal_range: f64,
    pub falloff_range: f64,
    pub tracking_speed: f64,
    pub signature_resolution: f64,
    pub vorton_explosion_radius: f64,
    pub vorton_explosion_velocity: f64,
    pub vorton_drf: f64,
}

impl NpcTurretProfile {
    pub(crate) fn max_effective_range(&self) -> f64 {
        if self.kind == NpcWeaponKind::Vorton {
            // Vorton Projectors apply only within optimal range.
            self.optimal_range
        } else if self.falloff_range > 0.0 {
            self.optimal_range + 3.0 * self.falloff_range
        } else {
            self.optimal_range
        }
    }
}

#[derive(Debug, Clone)]
pub struct NpcMissileProfile {
    pub missile_type_id: u32,
    pub fx_guid: String,
    pub volley_damage: DamageVector,
    pub cycle_duration_s: f64,
    pub max_flight_range: f64,
    pub explosion_radius: f64,
    pub explosion_velocity: f64,
    pub damage_reduction_factor: f64,
}

#[derive(Debug, Clone)]
pub struct NpcCombatProfile {
    pub bounty_isk: f64,
    pub max_velocity: f64,
    pub cruise_velocity: f64,
    pub orbit_range: f64,
    pub engagement_optimal_range: f64,
    pub total_nominal_dps: f64,
    pub nominal_damage_vector: DamageVector,
    pub turret: Option<NpcTurretProfile>,
    pub missile: Option<NpcMissileProfile>,
    pub is_synthetic_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct ExtendedNpcWeaponRuntime {
    pub npc_type_id: u32,
    pub profile: NpcCombatProfile,
    pub uses_synthetic_legacy: bool,
    pub baseline_damage_vector: DamageVector,
    pub baseline_optimal_range: f64,
    pub turret_cooldown_s: f64,
    pub missile_cooldown_s: f64,
}

impl ExtendedNpcWeaponRuntime {
    pub(crate) fn decay_cooldowns(&mut self, elapsed_s: f64) {
        self.turret_cooldown_s = (self.turret_cooldown_s - elapsed_s).max(0.0);
        self.missile_cooldown_s = (self.missile_cooldown_s - elapsed_s).max(0.0);
    }
}

/// Pre-collected hostility lookup metadata for EDENCOM Vorton chaining so `Ballpark` write locks
/// never inspect `ctx.db` or `npc_runtime`.
///
/// `collect` lives in `crate::combat::npc_ai_weapons_loot`.
pub struct EdencomHostilityMeta {
    pub(crate) ship_owners: HashMap<i64, (Option<i64>, HashMap<i64, f64>)>,
    pub(crate) drone_owners: HashMap<i64, (i64, Option<i64>, HashMap<i64, f64>)>,
    pub(crate) hostile_npc_ids: HashSet<i64>,
}

impl EdencomHostilityMeta {
    /// Returns whether `cand_id` is hostile to `npc` or allied/owned relative to `target_id`.
    pub(crate) fn is_candidate_hostile(
        &self,
        npc: &ExtendedNpcEntity,
        cand_id: i64,
        target_id: i64,
    ) -> bool {
        if let Some((cand_fleet_id, standings)) = self.ship_owners.get(&cand_id) {
            let standing = standings.get(&(npc.faction_id as i64)).copied().unwrap_or(0.0);
            if standing < 0.0 {
                return true;
            }
            let target_fleet_id = self.ship_owners.get(&target_id).and_then(|(fid, _)| *fid);
            if let (Some(cfid), Some(tfid)) = (cand_fleet_id, target_fleet_id) {
                if *cfid == tfid && *cfid != 0 {
                    return true;
                }
            }
            return false;
        }
        if let Some((owner_active_ship, _, standings)) = self.drone_owners.get(&cand_id) {
            if *owner_active_ship == target_id {
                return true;
            }
            let standing = standings.get(&(npc.faction_id as i64)).copied().unwrap_or(0.0);
            return standing < 0.0;
        }
        self.hostile_npc_ids.contains(&cand_id)
    }
}

// --- Per-system NPC runtime partition (moved from services::npc_runtime_store) ---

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

// --- Belt/gate NPC spawn & AI message types (moved from combat::npc_ai) ---

/// AI state machine for spawned NPC combat ships.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NpcAiState {
    Idle,
    Chase,
    Orbit,
    Attack,
}

/// In-memory runtime tracking for an active NPC combat entity in a solar system.
#[derive(Debug, Clone)]
pub struct NpcCombatEntity {
    pub ball_id: i64,
    pub type_id: u32,
    pub faction_id: u32,
    pub state: NpcAiState,
    pub spawn_group_id: u32,
    pub spawn_pos: DVec3,
    pub target_id: Option<i64>,
    pub bounty_isk: f64,
    pub optimal_range: f64,
    pub orbit_range: f64,
    pub base_dps: f64,
    pub damage_vector: DamageVector,
    pub last_attack_tick: u64,
    pub has_shield_rep: bool,
    pub has_armor_rep: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct NpcRuntimeCombatState {
    pub(crate) profile: NpcCombatProfile,
    pub(crate) uses_synthetic_legacy: bool,
    pub(crate) baseline_damage_vector: DamageVector,
    pub(crate) baseline_optimal_range: f64,
    pub(crate) turret_cooldown_s: f64,
    pub(crate) missile_cooldown_s: f64,
}

/// System-level NPC spawner and AI state container.
///
/// Pure data and POD container helpers live here; AI step, spawn, and cooldown logic
/// `impl NpcSpawnManager` methods remain in `crate::combat::npc_ai`.
#[derive(Debug, Default, Clone)]
pub struct NpcSpawnManager {
    pub entities: HashMap<i64, NpcCombatEntity>,
    /// Tracks cleared spawn groups and their respawn cooldown timestamp: `(system_id, spawn_group_id) -> respawn_after_unix`.
    pub respawn_timers: HashMap<(u32, u32), u64>,
    /// Tracks Clone Soldier respawn cooldown per low-sec solar system: `system_id -> respawn_after_unix`.
    pub clone_soldier_respawn_timers: HashMap<u32, u64>,
    /// Per-anchor respawn cooldown timestamps (`(system_id, location_slot, spawn_group_id) -> until`),
    /// keeping Belt 1/2/3 and stargate cooldowns decoupled even when locations share a group ID.
    pub(crate) belt_slot_respawn_timers: HashMap<(u32, u8, u32), u64>,
    /// Per-entity SDE combat profile & sub-tick weapon cooldown state (`#1396`).
    pub(crate) runtime: HashMap<i64, NpcRuntimeCombatState>,
}

impl NpcSpawnManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when all five internal tracking/cooldown maps are empty (`#1541`).
    pub(crate) fn is_empty(&self) -> bool {
        self.entities.is_empty()
            && self.respawn_timers.is_empty()
            && self.clone_soldier_respawn_timers.is_empty()
            && self.belt_slot_respawn_timers.is_empty()
            && self.runtime.is_empty()
    }

    /// Merges any entries from `other` that are missing in `self` (taking the later cooldown timestamp).
    pub(crate) fn merge_from(&mut self, other: NpcSpawnManager) {
        for (id, entity) in other.entities {
            self.entities.entry(id).or_insert(entity);
        }
        for (k, until) in other.respawn_timers {
            self.respawn_timers
                .entry(k)
                .and_modify(|cur| *cur = (*cur).max(until))
                .or_insert(until);
        }
        for (sys_id, until) in other.clone_soldier_respawn_timers {
            self.clone_soldier_respawn_timers
                .entry(sys_id)
                .and_modify(|cur| *cur = (*cur).max(until))
                .or_insert(until);
        }
        for (k, until) in other.belt_slot_respawn_timers {
            self.belt_slot_respawn_timers
                .entry(k)
                .and_modify(|cur| *cur = (*cur).max(until))
                .or_insert(until);
        }
        for (id, rt) in other.runtime {
            self.runtime.entry(id).or_insert(rt);
        }
    }

    /// Removes `ball_id` from both `entities` and `runtime`, returning the entity if tracked.
    pub(crate) fn remove_tracked_entity(&mut self, ball_id: i64) -> Option<NpcCombatEntity> {
        self.runtime.remove(&ball_id);
        self.entities.remove(&ball_id)
    }

    /// Removes `npc_ball_id` and records a group respawn timer if its `spawn_group_id` is now empty.
    /// Returns `None` if untracked, or `Some(faction_id.filter(|&f| f > 0))` when removed (`#1541`).
    pub(crate) fn remove_entity_and_maybe_set_group_respawn(
        &mut self,
        sys_id: u32,
        npc_ball_id: i64,
        respawn_at: u64,
    ) -> Option<Option<u32>> {
        let removed = self.remove_tracked_entity(npc_ball_id)?;
        let group_empty = !self
            .entities
            .values()
            .any(|e| e.spawn_group_id == removed.spawn_group_id);
        if group_empty {
            self.respawn_timers
                .insert((sys_id, removed.spawn_group_id), respawn_at);
        }
        Some((removed.faction_id > 0).then_some(removed.faction_id))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AiBallKinematics {
    pub(crate) position: DVec3,
    pub(crate) radius: f64,
    pub(crate) target_sig_radius: f64,
}

#[derive(Debug, Clone)]
pub struct ModeUpdate {
    pub ball_id: i64,
    pub mode: MovementMode,
    pub speed_fraction: f64,
}

#[derive(Debug, Clone)]
pub enum AiDamageAction {
    Turret {
        attacker_id: i64,
        npc_type_id: u32,
        target_id: i64,
        module_type_id: Option<u32>,
        fx_guid: String,
        cycle_duration_s: f64,
        shot_damage: DamageVector,
        optimal_range: f64,
        falloff_range: f64,
        tracking_speed: f64,
        sig_resolution: f64,
        max_effective_range: f64,
    },
    Vorton {
        attacker_id: i64,
        npc_type_id: u32,
        target_id: i64,
        module_type_id: Option<u32>,
        fx_guid: String,
        cycle_duration_s: f64,
        shot_damage: DamageVector,
        optimal_range: f64,
        explosion_radius: f64,
        explosion_velocity: f64,
        drf: f64,
    },
    Missile {
        attacker_id: i64,
        npc_type_id: u32,
        target_id: i64,
        missile_type_id: u32,
        fx_guid: String,
        cycle_duration_s: f64,
        volley_damage: DamageVector,
        max_flight_range: f64,
        explosion_radius: f64,
        explosion_velocity: f64,
        drf: f64,
    },
    Synthetic {
        attacker_id: i64,
        npc_type_id: u32,
        target_id: i64,
        dmg: DamageVector,
    },
}

#[derive(Debug, Clone, Default)]
pub struct NpcAiWorldEffectsOutput {
    pub applied_hits: Vec<(i64, u32, i64, f64, bool, f64, f64, f64)>,
    pub destroyed_balls: Vec<(i64, i64, Ball)>,
    pub damaged_target_ids: Vec<i64>,
}

pub struct AiStepPlan {
    pub(crate) to_remove: Vec<i64>,
    pub(crate) mode_updates: Vec<ModeUpdate>,
    pub(crate) dmg_actions: Vec<AiDamageAction>,
}

#[derive(Debug)]
pub struct AiActorCleanupResult {
    pub(crate) clone_soldier_cooldowns: Vec<u64>,
    pub(crate) destroyed_tracked_npcs: Vec<(usize, NpcCombatEntity)>,
}
