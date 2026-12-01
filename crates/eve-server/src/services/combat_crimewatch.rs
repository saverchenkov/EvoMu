//! `combat_crimewatch` — Domain 6: Weapons, EWAR, Drones/Fighters, NPC AI, CrimeWatch 2.0, CONCORD, Killmails, & DBS/ESS (`§3.6`).
//!
// parity: feat:dogma.signature-radius, feat:dogma.shield-recharge, feat:dogma.resistances, feat:dogma.weapon-timer
// parity: feat:modules.turret-hybrid, feat:modules.turret-projectile, feat:modules.turret-laser, feat:modules.turret-hit-chance
// parity: feat:modules.turret-precursor, feat:modules.vorton-projector, feat:modules.missile-launchers, feat:modules.missile-application
// parity: feat:modules.missile-defender, feat:modules.missile-fof, feat:modules.smartbomb, feat:modules.bomb-launcher
// parity: feat:modules.capital-weapons, feat:modules.breacher-pods, feat:combat.missile-flight-physics-destruction
// parity: feat:combat.bomb-damage-void-lockbreaker, feat:combat.damage-pipeline, feat:combat.damage-log
// parity: feat:combat.ship-destruction, feat:combat.pod-destruction, feat:combat.wreck-loot, feat:combat.loot-all
// parity: feat:combat.wreck-lifetime, feat:combat.killmail-generate, feat:combat.killmail-view, feat:combat.killmail-esi-hash
// parity: feat:combat.killmail-assist-timeout-ewar, feat:combat.capsule-ejection-items, feat:combat.self-destruct-pod
// parity: feat:combat.aggression-tracking, feat:crimewatch.security-status, feat:crimewatch.sec-status-loss
// parity: feat:crimewatch.sec-status-gain, feat:crimewatch.sec-status-tags, feat:crimewatch.sec-status-transactions
// parity: feat:crimewatch.suspect-flag, feat:crimewatch.criminal-flag, feat:crimewatch.concord-response
// parity: feat:crimewatch.faction-police, feat:crimewatch.safety-settings, feat:crimewatch.limited-engagements
// parity: feat:crimewatch.logi-timers, feat:crimewatch.pod-timer, feat:crimewatch.npc-timers, feat:crimewatch.legal-timers
// parity: feat:crimewatch.kill-rights-gain, feat:crimewatch.kill-rights-sell, feat:crimewatch.duels
// parity: feat:crimewatch.crimewatch-states, feat:crimewatch.disapproval-flag, feat:crimewatch.suspects-list
// parity: feat:crimewatch.highsec-restrictions, feat:crimewatch.security-bands, feat:crimewatch.weapon-timer-scope
// parity: feat:crimewatch.pvp-logoff-timer-renewal, feat:crimewatch.highsec-criminal-restrictions
// parity: feat:crimewatch.third-party-assistance-legality, feat:crimewatch.criminal-wreck-auto-abandon
// parity: feat:crimewatch.lowsec-suspect-vs-criminal, feat:crimewatch.faction-police-thresholds
// parity: feat:crimewatch.outlaw-status, feat:crimewatch.sec-status-gain-caps, feat:crimewatch.sec-tag-tier-bands
// parity: feat:crimewatch.weapon-timer-tether-filament-block, feat:npc.sentry-gun-grid-aggression
// parity: feat:modules.salvager, feat:combat.wreck-size-salvage-difficulty, feat:modules.tractor-beam
// parity: feat:drones.launch-drones, feat:drones.recall-drones, feat:drones.return-orbit, feat:drones.engage-target
// parity: feat:drones.assist-guard, feat:drones.aggressive-passive, feat:drones.abandon-scoop, feat:drones.reconnect-drones
// parity: feat:drones.drone-bandwidth, feat:drones.drone-control-range, feat:drones.salvage-drones, feat:drones.logistic-drones
// parity: feat:drones.ewar-drones, feat:drones.sentry-drones, feat:drones.drone-hp-loss, feat:drones.sentry-drone-scoop-distance
// parity: feat:drones.gecko-augmented-mutated-drones, feat:drones.gecko-subverted-bandwidth
// parity: feat:combat.bounty-payout-npc, feat:npc.belt-rats, feat:npc.npc-ai-targeting, feat:npc.npc-damage-types
// parity: feat:npc.npc-loot, feat:npc.sentry-guns, feat:npc.drifters, feat:npc.triglavians, feat:npc.sleepers
// parity: feat:npc.edencom-npc, feat:npc.rogue-drones, feat:npc.incursion-npc, feat:npc.navy-npc, feat:npc.npc-hauler
// parity: feat:npc.npc-spawn-encounter, feat:npc.npc-standings-aggression, feat:npc.officer-npc, feat:npc.npc-ewar-application
// parity: feat:npc.npc-remote-repair, feat:npc.npc-target-switching, feat:npc.clone-soldier-spawns
// parity: feat:drones.fighter-load-tubes, feat:drones.fighter-launch-recall, feat:drones.fighter-movement
// parity: feat:drones.fighter-abilities, feat:drones.fighter-abandon, feat:drones.fighter-squadron-losses
// parity: feat:combat.insurance-quote, feat:combat.insurance-buy, feat:combat.insurance-payout
// parity: feat:combat.insurance-contracts, feat:ships.ship-insurance-link
// parity: feat:combat.player-bounties, feat:combat.bounty-leaderboards, feat:admin.gm-bounty-tools
// parity: rpc:bountyProxy.GetBountiesAndKillRights
// parity: feat:pve.ess, feat:pve.ess-reserve, feat:pve.dynamic-bounty

#![forbid(unsafe_code)]

use crate::formulas::{
    breacher_pod_tick_damage, compute_insurance_levels, compute_insurance_quote,
    compute_ship_insurance_reference_value, missile_damage_factor, turret_chance_to_hit_with_res,
    turret_shot_damage,
};
use crate::router::{NotificationTarget, ServerContext};
pub use crate::router::RpcArgs;
use crate::services::npc_runtime_store::{self, NpcRuntimeLock, NpcRuntimeState};
use eve_db::{
    InventoryFlag, InventoryItemRecord, IskCents, KillRightRecord, KillmailRecord,
    SystemDynamicState,
};
use eve_destiny::DamageVector;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;
use std::collections::HashMap;

#[path = "combat_crimewatch_engagements.rs"]
pub mod combat_crimewatch_engagements;
#[path = "combat_fighters.rs"]
pub mod combat_fighters;
#[path = "combat_fighters_abilities.rs"]
pub mod combat_fighters_abilities;
#[path = "combat_legacy_ess.rs"]
pub mod combat_legacy_ess;
#[path = "combat_missiles_aoe.rs"]
pub mod combat_missiles_aoe;
#[path = "combat_npc_ai.rs"]
pub mod combat_npc_ai;
#[path = "combat_npc_encounters.rs"]
pub mod combat_npc_encounters;
#[path = "combat_npc_police.rs"]
pub mod combat_npc_police;
#[path = "combat_npcs_drones.rs"]
pub mod combat_npcs_drones;
#[path = "combat_weapons.rs"]
pub mod combat_weapons;
#[path = "combat_weapons_spool.rs"]
pub mod combat_weapons_spool;
#[path = "combat_weapons_targeting.rs"]
pub mod combat_weapons_targeting;
#[path = "combat_wrecks_killmails.rs"]
pub mod combat_wrecks_killmails;
#[path = "crimewatch_bounty.rs"]
pub mod crimewatch_bounty;
#[path = "crimewatch_scene_notify.rs"]
mod crimewatch_scene_notify;
#[path = "crimewatch_timers.rs"]
pub mod crimewatch_timers;

pub use combat_crimewatch_engagements::*;
pub use combat_fighters::*;
pub(crate) use combat_fighters_abilities::*;
pub use combat_legacy_ess::*;
pub use combat_missiles_aoe::*;
pub use combat_npc_ai::*;
pub use combat_npc_encounters::*;
pub use combat_npc_police::*;
pub use combat_npcs_drones::*;
pub use combat_weapons::*;
pub use combat_weapons_spool::*;
pub use combat_wrecks_killmails::*;
pub use crimewatch_bounty::*;
pub(crate) use crimewatch_scene_notify::emit_combat_log_and_damage_state;
pub use crimewatch_timers::*;

/// Wreck lifetime in seconds (2 hours = 7,200s per EVE wiki `Wrecks.md`).
pub const WRECK_DECAY_LIFETIME_SECS: u64 = 7_200;

/// Jettisoned cargo container (jetcan) lifetime in seconds (1 hour = 3,600s).
pub const JETCAN_DECAY_LIFETIME_SECS: u64 = 3_600;

/// Killmail assist window in seconds (15 minutes = 900s).
pub const KILLMAIL_ASSIST_WINDOW_SECS: u64 = 900;

/// Self-destruct countdown duration in seconds (2 minutes = 120s).
pub const SELF_DESTRUCT_COUNTDOWN_SECS: u64 = 120;

/// Schedules a high-security CONCORD response if `char_id` enters high-sec space (`>= 0.45`)
/// while flagged Criminal in a non-capsule ship and CONCORD is not suppressed in `sys_id` (#559).
pub fn schedule_highsec_criminal_concord_if_needed(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    now_unix: u64,
) {
    let sys_sec = ctx
        .db
        .with_snapshot(|s| s.combat_crimewatch_state.modified_system_securities.get(&sys_id).copied())
        .unwrap_or_else(|| {
            ctx.sde
                .solar_systems
                .get(&sys_id)
                .map(|s| s.security_status)
                .unwrap_or(0.0)
        });
    if sys_sec < 0.45 || is_concord_suppressed_in_system(ctx, sys_id) {
        return;
    }
    let is_capsule = ctx.db.with_snapshot(|s| {
        s.items.get(&ship_id).is_some_and(|i| {
            i.type_id == 670
                || ctx.sde.types.get(&i.type_id).is_some_and(|t| t.group_id == 29)
        })
    });
    if is_capsule {
        return;
    }
    let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
    let st = cw.get_or_create(char_id);
    if st.is_criminal(now_unix) {
        let needs_schedule = match st.pending_concord_arrival {
            None => true,
            Some((prev_sys, _, prev_ship, _)) => prev_sys != sys_id || prev_ship != ship_id,
        };
        if needs_schedule {
            let delay_sec = crate::combat::crimewatch::concord_delay_for_security(sys_sec);
            st.pending_concord_arrival = Some((
                sys_id,
                now_unix.saturating_add(delay_sec.ceil() as u64),
                ship_id,
                0,
            ));
        }
    }
}

pub use eve_db::durable_domain_types::PersistedAssistLogEntry as AssistLogEntry;

pub use eve_db::{DetailedKillmail, KillmailAttackerEntry, KillmailItemEntry};

pub use eve_db::durable_domain_types::PersistedContainerLifetimeEntry as ContainerLifetimeEntry;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SelfDestructCountdown {
    pub ship_id: i64,
    pub char_id: i64,
    pub solar_system_id: u32,
    pub started_unix: u64,
    pub detonate_at_unix: u64,
}

pub use eve_db::PersistedSecStatusTransaction as SecStatusTransaction;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SentryAggressionState {
    pub solar_system_id: u32,
    pub offender_char_id: i64,
    pub offender_ship_id: i64,
    pub sentry_origin: DVec3,
    pub active_on_grid: bool,
    pub total_sentry_damage_dealt: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum SafetyLevel {
    Red = 0,
    Yellow = 1,
    #[default]
    Green = 2,
}

impl SafetyLevel {
    /// Converts a persisted integer safety-level representation into [`SafetyLevel`],
    /// defaulting unknown values to [`SafetyLevel::Green`] to match runtime lookups.
    #[inline]
    pub const fn from_persisted_i32(raw: i32) -> Self {
        match raw {
            0 => Self::Red,
            1 => Self::Yellow,
            _ => Self::Green,
        }
    }
}

/// Returns a character's persisted [`SafetyLevel`] from `snap` if explicitly set.
#[inline]
pub fn char_safety_level_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> Option<SafetyLevel> {
    snap.combat_crimewatch_state
        .safety_levels
        .get(&char_id)
        .copied()
        .map(SafetyLevel::from_persisted_i32)
}

/// Sets a character's persisted [`SafetyLevel`] directly inside `snap`.
#[inline]
pub fn set_char_safety_level_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    level: SafetyLevel,
) {
    snap.combat_crimewatch_state
        .safety_levels
        .insert(char_id, level as i32);
}

/// Returns a character's persisted [`SafetyLevel`] from SQLite snapshot storage if explicitly set.
#[inline]
pub fn char_safety_level(ctx: &ServerContext, char_id: i64) -> Option<SafetyLevel> {
    ctx.db
        .with_snapshot(|snap| char_safety_level_in_snap(snap, char_id))
}

/// Persists a character's [`SafetyLevel`] directly in SQLite snapshot storage.
#[inline]
pub fn set_char_safety_level(ctx: &ServerContext, char_id: i64, level: SafetyLevel) {
    ctx.db
        .with_mut_snapshot(|snap| set_char_safety_level_in_snap(snap, char_id, level));
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DroneBehaviorSettings {
    pub aggressive: bool,
    pub focus_fire: bool,
}

impl Default for DroneBehaviorSettings {
    fn default() -> Self {
        Self { aggressive: true, focus_fire: true }
    }
}

/// Returns a character's persisted [`DroneBehaviorSettings`] from SQLite snapshot storage.
#[inline]
pub fn char_drone_settings(ctx: &ServerContext, char_id: i64) -> DroneBehaviorSettings {
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .drone_settings
            .get(&char_id)
            .map(|&(aggressive, focus_fire)| DroneBehaviorSettings { aggressive, focus_fire })
            .unwrap_or_default()
    })
}

/// Persists a character's [`DroneBehaviorSettings`] directly in SQLite snapshot storage.
#[inline]
pub fn set_char_drone_settings(ctx: &ServerContext, char_id: i64, settings: DroneBehaviorSettings) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .drone_settings
            .insert(char_id, (settings.aggressive, settings.focus_fire));
    });
}

/// Returns a character's persisted NPC aggression timer expiry (`unix_secs`), if set.
#[inline]
pub fn npc_timer_until(ctx: &ServerContext, char_id: i64) -> Option<u64> {
    ctx.db
        .with_snapshot(|snap| snap.combat_crimewatch_state.npc_timers.get(&char_id).copied())
}

/// Returns `true` when `char_id` has an active NPC aggression timer (`now_unix < exp`) in DB state.
#[inline]
pub fn is_npc_timer_active(ctx: &ServerContext, char_id: i64, now_unix: u64) -> bool {
    npc_timer_until(ctx, char_id).is_some_and(|exp| now_unix < exp)
}

/// Sets or refreshes `char_id`'s 300s NPC aggression timer directly in SQLite snapshot storage.
#[inline]
pub fn trigger_npc_timer(ctx: &ServerContext, char_id: i64, now_unix: u64) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .npc_timers
            .insert(char_id, now_unix.saturating_add(300));
    });
}

/// Returns a character's persisted disapproval expiration (`unix_secs`) from SQLite snapshot storage, if set.
#[inline]
pub fn char_disapproval_flag_until(ctx: &ServerContext, char_id: i64) -> Option<u64> {
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .disapproval_flags
            .get(&char_id)
            .copied()
    })
}

/// Returns `true` when `char_id` has an active disapproval flag (`now_unix < exp`) in DB state.
#[inline]
pub fn is_disapproval_flag_active(ctx: &ServerContext, char_id: i64, now_unix: u64) -> bool {
    char_disapproval_flag_until(ctx, char_id).is_some_and(|exp| now_unix < exp)
}

/// Sets `char_id`'s disapproval expiration (`expires_unix`) directly in SQLite snapshot storage.
#[inline]
pub fn set_char_disapproval_flag(ctx: &ServerContext, char_id: i64, expires_unix: u64) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .disapproval_flags
            .insert(char_id, expires_unix);
    });
}

/// Updates `char_id`'s `security_status` to `tx.new_sec` and records `tx` in
/// `snap.combat_crimewatch_state` within the same snapshot mutation.
#[inline]
pub fn record_sec_status_change_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    tx: SecStatusTransaction,
) {
    if let Some(ch) = snap.characters.get_mut(&char_id) {
        ch.security_status = tx.new_sec;
    }
    snap.combat_crimewatch_state
        .as_inner_mut()
        .sec_status_transactions
        .entry(char_id)
        .or_default()
        .push(tx);
}

/// Returns a character's persisted [`SecStatusTransaction`] log entries from SQLite snapshot storage.
#[inline]
pub fn char_sec_status_transactions(
    ctx: &ServerContext,
    char_id: i64,
) -> Vec<SecStatusTransaction> {
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .sec_status_transactions
            .get(&char_id)
            .cloned()
            .unwrap_or_default()
    })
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

pub use crate::system_actor::{
    ActiveBreacherDot, DroneMiningState, DroneSpaceState, EntropicSpoolState, InFlightMissileState,
};

/// Returns the monotonic self-destruct generation counter for `ship_id` (`0` if never set) (`#1174`, `#1541`).
pub fn self_destruct_generation_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> u64 {
    snap.sp6_lifecycle
        .self_destruct_generations
        .get(&ship_id)
        .copied()
        .unwrap_or(0)
}

/// Increments and returns the monotonic self-destruct generation counter for `ship_id` (`#1174`, `#1541`).
pub fn bump_self_destruct_generation_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> u64 {
    let gens = &mut snap.sp6_lifecycle.as_inner_mut().self_destruct_generations;
    let next = gens
        .get(&ship_id)
        .copied()
        .unwrap_or(0)
        .wrapping_add(1)
        .max(1);
    gens.insert(ship_id, next);
    next
}

// System-keyed facade over `ExtendedNpcEntity` storage in `SystemRegistry::npc_runtime`.
//
// Lock-ordering invariant (`#1541`): NEVER call any `*_extended_npc*` facade helper from
// inside an already-open `npc_runtime_store::{read, mutate, with_mut_world_and_npc_runtime}`
// closure; doing so would re-acquire `npc_runtime`'s `RwLock` and deadlock.

#[inline]
fn scope_extended_npc_to_system(
    entity: ExtendedNpcEntity,
    solar_system_id: u32,
) -> ExtendedNpcEntity {
    if entity.solar_system_id == solar_system_id {
        entity
    } else {
        ExtendedNpcEntity {
            solar_system_id,
            ..entity
        }
    }
}

/// Inserts or replaces an [`ExtendedNpcEntity`] scoped to `solar_system_id`.
pub fn insert_extended_npc(
    ctx: &ServerContext,
    solar_system_id: u32,
    entity: ExtendedNpcEntity,
) {
    insert_extended_npcs(ctx, solar_system_id, std::iter::once(entity));
}

/// Inserts or replaces a batch of [`ExtendedNpcEntity`] records scoped to `solar_system_id`.
pub fn insert_extended_npcs(
    ctx: &ServerContext,
    solar_system_id: u32,
    entities: impl IntoIterator<Item = ExtendedNpcEntity>,
) {
    insert_extended_npcs_with_locks(&ctx.systems.npc_runtime_lock(), solar_system_id, entities);
}

/// Lock-explicit counterpart to [`insert_extended_npcs`] for callers operating outside `&ServerContext`.
pub(crate) fn insert_extended_npcs_with_locks(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    entities: impl IntoIterator<Item = ExtendedNpcEntity>,
) {
    let mut iter = entities.into_iter().peekable();
    if iter.peek().is_none() {
        return;
    }
    npc_runtime_store::mutate(npc_runtime, |rt| {
        for entity in iter {
            let entity = scope_extended_npc_to_system(entity, solar_system_id);
            rt.npc_entities.insert(entity.ball_id, entity);
        }
    });
}

/// Removes and returns the [`ExtendedNpcEntity`] for `ball_id` in `solar_system_id`, if present.
pub fn remove_extended_npc(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    remove_extended_npc_with_locks(&ctx.systems.npc_runtime_lock(), solar_system_id, ball_id)
}

/// Lock-explicit counterpart to [`remove_extended_npc`] for callers operating outside `&ServerContext`.
pub(crate) fn remove_extended_npc_with_locks(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    npc_runtime_store::mutate(npc_runtime, |rt| {
        rt.remove_npc_entity_in_system(solar_system_id, ball_id)
    })
}

/// Removes all [`ExtendedNpcEntity`] records matching `ball_ids` in `solar_system_id`.
pub fn remove_extended_npcs(ctx: &ServerContext, solar_system_id: u32, ball_ids: &[i64]) {
    remove_extended_npcs_with_locks(&ctx.systems.npc_runtime_lock(), solar_system_id, ball_ids);
}

/// Lock-explicit counterpart to [`remove_extended_npcs`] for callers operating outside `&ServerContext`.
pub(crate) fn remove_extended_npcs_with_locks(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    ball_ids: &[i64],
) {
    if ball_ids.is_empty() {
        return;
    }
    npc_runtime_store::mutate(npc_runtime, |rt| {
        let _ = rt.remove_npc_entities_in_system(solar_system_id, ball_ids.iter().copied());
    });
}

/// Returns a cloned [`ExtendedNpcEntity`] for `ball_id` in `solar_system_id`, if present.
pub fn get_extended_npc(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    get_extended_npc_with_locks(&ctx.systems.npc_runtime_lock(), solar_system_id, ball_id)
}

/// Lock-explicit counterpart to [`get_extended_npc`] for callers operating outside `&ServerContext`.
pub(crate) fn get_extended_npc_with_locks(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    npc_runtime_store::read(npc_runtime, |rt| {
        rt.npc_entities
            .get(&ball_id)
            .filter(|e| e.solar_system_id == solar_system_id)
            .cloned()
    })
}

/// Returns `true` when an [`ExtendedNpcEntity`] exists for `ball_id` in `solar_system_id`.
pub fn has_extended_npc(ctx: &ServerContext, solar_system_id: u32, ball_id: i64) -> bool {
    npc_runtime_store::read(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities
            .get(&ball_id)
            .is_some_and(|e| e.solar_system_id == solar_system_id)
    })
}

/// Returns cloned [`ExtendedNpcEntity`] records belonging to `solar_system_id`.
pub fn extended_npcs_in_system(
    ctx: &ServerContext,
    solar_system_id: u32,
) -> Vec<ExtendedNpcEntity> {
    extended_npcs_in_system_with_locks(&ctx.systems.npc_runtime_lock(), solar_system_id)
}

/// Lock-explicit counterpart to [`extended_npcs_in_system`] for callers operating outside `&ServerContext`.
pub(crate) fn extended_npcs_in_system_with_locks(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
) -> Vec<ExtendedNpcEntity> {
    npc_runtime_store::read(npc_runtime, |rt| {
        rt.npc_entities
            .values()
            .filter(|e| e.solar_system_id == solar_system_id)
            .cloned()
            .collect()
    })
}

/// Mutates the [`ExtendedNpcEntity`] for `ball_id` in `solar_system_id` in place if present.
pub fn mutate_extended_npc<R>(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
    f: impl FnOnce(&mut ExtendedNpcEntity) -> R,
) -> Option<R> {
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities
            .get_mut(&ball_id)
            .filter(|e| e.solar_system_id == solar_system_id)
            .map(f)
    })
}

/// Retains only [`ExtendedNpcEntity`] records in `solar_system_id` satisfying `keep`, leaving
/// entities in all other solar systems untouched.
pub fn retain_extended_npcs_in_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    keep: impl FnMut(&i64, &mut ExtendedNpcEntity) -> bool,
) {
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.retain_npc_entities_in_system(solar_system_id, keep);
    });
}

/// Mutates all [`ExtendedNpcEntity`] records belonging to `solar_system_id` in place.
pub fn mutate_extended_npcs_in_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    mut f: impl FnMut(&mut ExtendedNpcEntity),
) {
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        for npc in rt.npc_entities.values_mut() {
            if npc.solar_system_id == solar_system_id {
                f(npc);
            }
        }
    });
}

/// Applies end-of-AI-step removals and updates for `solar_system_id` (`#1541`), preserving
/// concurrent removals by overwriting `nid` only when still present in `solar_system_id`.
pub fn commit_extended_npc_ai_step(
    ctx: &ServerContext,
    solar_system_id: u32,
    removed_ids: &[i64],
    updated: impl IntoIterator<Item = (i64, ExtendedNpcEntity)>,
) {
    let mut iter = updated.into_iter().peekable();
    if removed_ids.is_empty() && iter.peek().is_none() {
        return;
    }
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        let _ = rt.remove_npc_entities_in_system(solar_system_id, removed_ids.iter().copied());
        for (nid, npc) in iter {
            let npc = scope_extended_npc_to_system(npc, solar_system_id);
            if rt
                .npc_entities
                .get(&nid)
                .is_some_and(|e| e.solar_system_id == solar_system_id)
            {
                rt.npc_entities.insert(nid, npc);
            }
        }
    });
}

/// Cluster-wide snapshot of all [`ExtendedNpcEntity`] records (for cross-system telemetry/ticks).
pub fn all_extended_npcs(ctx: &ServerContext) -> Vec<ExtendedNpcEntity> {
    npc_runtime_store::read(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities.values().cloned().collect()
    })
}

/// Cluster-wide list of all tracked [`ExtendedNpcEntity`] ball IDs.
pub fn extended_npc_ball_ids(ctx: &ServerContext) -> Vec<i64> {
    npc_runtime_store::read(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities.keys().copied().collect()
    })
}

/// Total number of tracked [`ExtendedNpcEntity`] records across all solar systems.
pub fn extended_npc_count(ctx: &ServerContext) -> usize {
    npc_runtime_store::read(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities.len()
    })
}

/// Returns a cloned [`ExtendedNpcEntity`] for `ball_id` across any solar system (when `solar_system_id` is unavailable).
pub fn get_extended_npc_any_system(ctx: &ServerContext, ball_id: i64) -> Option<ExtendedNpcEntity> {
    npc_runtime_store::read(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities.get(&ball_id).cloned()
    })
}

/// Returns `true` when an [`ExtendedNpcEntity`] exists for `ball_id` in any solar system.
pub fn has_extended_npc_any_system(ctx: &ServerContext, ball_id: i64) -> bool {
    npc_runtime_store::read(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities.contains_key(&ball_id)
    })
}

/// Removes and returns the [`ExtendedNpcEntity`] for `ball_id` across any solar system, if present.
pub fn remove_extended_npc_any_system(
    ctx: &ServerContext,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.remove_npc_entity(ball_id)
    })
}

/// Mutates the [`ExtendedNpcEntity`] for `ball_id` across any solar system in place if present.
pub fn mutate_extended_npc_any_system<R>(
    ctx: &ServerContext,
    ball_id: i64,
    f: impl FnOnce(&mut ExtendedNpcEntity) -> R,
) -> Option<R> {
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.npc_entities.get_mut(&ball_id).map(f)
    })
}

/// Clears all tracked [`ExtendedNpcEntity`] records across all solar systems (test/testkit only).
#[cfg(any(test, feature = "testkit"))]
pub fn clear_all_extended_npcs(ctx: &ServerContext) {
    npc_runtime_store::mutate(&ctx.systems.npc_runtime_lock(), |rt| {
        rt.clear_all_npc_entities();
    });
}

/// Applies insert-if-absent and removal mutations to `npc_runtime` scoped to `solar_system_id`
/// without touching the world repository (`#1541`, `#1542`).
pub(crate) fn apply_extended_npc_updates_in_system(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    inserts: impl IntoIterator<Item = ExtendedNpcEntity>,
    removals: &[i64],
) {
    let mut iter = inserts.into_iter().peekable();
    if iter.peek().is_none() && removals.is_empty() {
        return;
    }
    npc_runtime_store::mutate(npc_runtime, |rt| {
        for ent in iter {
            let ent = scope_extended_npc_to_system(ent, solar_system_id);
            rt.npc_entities.entry(ent.ball_id).or_insert(ent);
        }
        let _ = rt.remove_npc_entities_in_system(solar_system_id, removals.iter().copied());
    });
}

/// Read-only presence check against `npc_runtime` (`#1541`).
pub(crate) fn extended_npc_state_differs(
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    expected_present: &[i64],
    expected_absent: &[i64],
) -> bool {
    npc_runtime_store::read(npc_runtime, |rt| {
        let has = |bid: &i64| {
            rt.npc_entities
                .get(bid)
                .is_some_and(|e| e.solar_system_id == solar_system_id)
        };
        expected_present.iter().any(|bid| !has(bid)) || expected_absent.iter().any(has)
    })
}

/// System-scoped view over extended NPC entries during an atomic DB+runtime transaction (`#1541`).
pub(crate) struct SystemExtendedNpcsTx<'a> {
    solar_system_id: u32,
    rt: &'a mut NpcRuntimeState,
}

impl SystemExtendedNpcsTx<'_> {
    pub(crate) fn contains(&self, ball_id: i64) -> bool {
        self.rt
            .npc_entities
            .get(&ball_id)
            .is_some_and(|e| e.solar_system_id == self.solar_system_id)
    }

    pub(crate) fn remove(&mut self, ball_id: i64) -> Option<ExtendedNpcEntity> {
        self.rt
            .remove_npc_entity_in_system(self.solar_system_id, ball_id)
    }

    pub(crate) fn insert_if_absent(&mut self, entity: ExtendedNpcEntity) {
        let entity = scope_extended_npc_to_system(entity, self.solar_system_id);
        self.rt.npc_entities.entry(entity.ball_id).or_insert(entity);
    }
}

/// Executes `f` atomically against an open DB snapshot transaction and system-scoped extended NPCs.
pub(crate) fn with_mut_system_extended_npcs<R>(
    db: &eve_db::WorldRepository,
    npc_runtime: &NpcRuntimeLock,
    solar_system_id: u32,
    f: impl FnOnce(&mut eve_db::WorldStateSnapshot, &mut SystemExtendedNpcsTx<'_>) -> R,
) -> R {
    npc_runtime_store::with_mut_world_and_npc_runtime(db, npc_runtime, |snap, rt| {
        let mut tx = SystemExtendedNpcsTx {
            solar_system_id,
            rt,
        };
        f(snap, &mut tx)
    })
}

/// Evaluates the effective signature radius of a ship in space (`feat:dogma.signature-radius`),
/// combining base hull signature radius (`attr 552`), active Microwarpdrive bloom (`attr 554`),
/// shield extender bonuses, and projected Target Painter effects (`group_id == 379`).
pub async fn evaluate_effective_signature_radius(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    solar_system_id: u32,
) -> f64 {
    let tp_mult = ctx.effective_target_painter_multiplier(ship_id);
    let base_sig = if let Ok(fit) = ctx.get_or_rebuild_ship_fitting(char_id, ship_id) {
        let eval_ctx = fit.evaluated_context(&ctx.sde);
        let sig = eval_ctx.ship.get_attribute(eve_sde::attr_ids::SIGNATURE_RADIUS, &ctx.sde);
        let fitted_sig = if sig > 0.0 {
            sig
        } else {
            fit.ship
                .get_attribute(eve_sde::attr_ids::SIGNATURE_RADIUS, &ctx.sde)
                .max(35.0)
        };
        if tp_mult > 1.0 + 1e-6 {
            fitted_sig / tp_mult
        } else {
            fitted_sig
        }
    } else {
        ctx.db
            .with_snapshot(|snap| {
                snap.items
                    .get(&ship_id)
                    .and_then(|it| ctx.sde.types.get(&it.type_id))
                    .and_then(|t| {
                        t.default_attributes
                            .get(&eve_sde::attr_ids::SIGNATURE_RADIUS)
                            .copied()
                    })
            })
            .unwrap_or(35.0)
    };

    let mwd_bloom_mult = ctx.db.with_snapshot(|snap| {
        let mut mult = 1.0;
        for it in snap.items.values() {
            if it.location_id == ship_id && snap.module_active_states.contains(&it.item_id) {
                if let Some(t) = ctx.sde.types.get(&it.type_id) {
                    if t.group_id == 46 {
                        let bonus = t.default_attributes.get(&554).copied().unwrap_or(0.0);
                        if bonus > 0.0 {
                            mult *= 1.0 + bonus / 100.0;
                        }
                    }
                }
            }
        }
        mult
    });
    let unbloomed_sig = base_sig;
    let bloom_mult = if mwd_bloom_mult > 1.0 && unbloomed_sig < 150.0 {
        mwd_bloom_mult
    } else {
        1.0
    };
    let effective_sig = unbloomed_sig * bloom_mult * tp_mult;
    let tp_sig_mult = (tp_mult > 1.0 + 1e-6).then_some(tp_mult);
    let ext_sig_mult = (bloom_mult > 1.0).then_some(bloom_mult);

    // Sync ballpark signature radius only if the solar system actor is currently loaded.
    if let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) {
        if let Ok(Some((_, ball))) = sys_handle.get_ball_snapshot(ship_id).await {
            if let Ok(Some(cs)) = sys_handle.get_combat_state(ship_id).await {
                let cs_mismatch = (cs.tp_sig_multiplier.unwrap_or(1.0) - tp_mult).abs() > 1e-6
                    || (cs.external_sig_multiplier.unwrap_or(1.0) - bloom_mult).abs() > 1e-6
                    || cs
                        .base_signature_radius
                        .is_some_and(|b| (b - unbloomed_sig).abs() > 1e-3);
                if (ball.radius - effective_sig).abs() > 1e-3 || cs_mismatch {
                    let _ = sys_handle
                        .modify_combat_state(ship_id, move |live_cs| {
                            live_cs.base_signature_radius = Some(unbloomed_sig);
                            live_cs.tp_sig_multiplier = tp_sig_mult;
                            live_cs.external_sig_multiplier = ext_sig_mult;
                            live_cs.signature_radius = effective_sig;
                        })
                        .await;
                }
            }
        }
    }
    effective_sig
}

/// Computes combat probe scan signal strength (`0.0..=1.0`) as a function of target signature radius,
/// probe sensor strength, and scan range (`feat:dogma.signature-radius`).
pub fn compute_probe_scan_signal_strength(
    probe_sensor_strength: f64,
    target_signature_radius: f64,
    scan_range_au: f64,
) -> f64 {
    let base_range_factor = (0.25 / scan_range_au.max(0.25)).clamp(0.01, 4.0);
    let sig_factor = (target_signature_radius.max(1.0) / 40.0).clamp(0.05, 20.0);
    ((probe_sensor_strength / 40.0) * sig_factor * base_range_factor).clamp(0.0, 1.0)
}

/// Steps passive shield recharge on `ball_id` over `dt` seconds (`feat:dogma.shield-recharge`),
/// peaking at ~25% shield capacity per EVE's non-linear recharge differential equation.
pub async fn step_passive_shield_recharge(
    ctx: &ServerContext,
    solar_system_id: u32,
    char_id_opt: Option<i64>,
    ball_id: i64,
    recharge_time_s: f64,
    dt: f64,
) -> Option<(f64, f64)> {
    let sys_handle = ctx.systems.get_handle(solar_system_id)?;
    let mut cs = sys_handle.get_combat_state(ball_id).await.ok().flatten()?;
    if cs.max_shield_hp <= 0.0 {
        return None;
    }
    let before = cs.shield_hp;
    let seed_hp = if before <= 0.0 && dt > 0.0 {
        (cs.max_shield_hp * 1e-4).max(0.01)
    } else {
        before
    };
    let rate = eve_dogma::compute_passive_recharge_rate(
        seed_hp,
        cs.max_shield_hp,
        recharge_time_s.max(1.0),
    );
    let after = (seed_hp + rate * dt).min(cs.max_shield_hp);
    let delta = (after - before).max(0.0);
    cs.shield_hp = after;
    let shield_ratio = (cs.shield_hp / cs.max_shield_hp.max(1.0)).clamp(0.0, 1.0);
    let armor_ratio = (cs.armor_hp / cs.max_armor_hp.max(1.0)).clamp(0.0, 1.0);
    let hull_ratio = (cs.structure_hp / cs.max_structure_hp.max(1.0)).clamp(0.0, 1.0);
    let _ = sys_handle
        .modify_combat_state(ball_id, move |live_cs| {
            live_cs.shield_hp = after;
        })
        .await;
    if delta > 0.0 {
        if let Some(cid) = char_id_opt {
            let (in_combat_space, hit_piloted_ship) = ctx.db.with_snapshot(|snap| {
                let in_sys = ctx.space_char_sys_in_snapshot(snap, cid) == Some(solar_system_id);
                let piloted = in_sys
                    && snap
                        .characters
                        .get(&cid)
                        .is_some_and(|ch| ball_id == ch.active_ship_id || ball_id == ch.character_id);
                (in_sys, piloted)
            });
            if in_combat_space && hit_piloted_ship {
                crate::services::fleet_social::stream_fleet_watchlist_damage(
                    ctx,
                    cid,
                    shield_ratio,
                    armor_ratio,
                    hull_ratio,
                );
            }
        }
    }
    Some((after, delta))
}

/// Instantaneous passive shield recharge rate in HP/s at `current_shield` out of `max_shield`
/// with time constant `recharge_time_s` (`feat:dogma.shield-recharge`).
pub fn passive_shield_recharge_rate_hps(current_shield: f64, max_shield: f64, recharge_time_s: f64) -> f64 {
    eve_dogma::compute_passive_recharge_rate(current_shield, max_shield, recharge_time_s)
}

pub fn is_legal_war_or_suspect_target(
    snap: &eve_db::WorldStateSnapshot,
    attacker_char_id: i64,
    victim_char_id: i64,
    now_unix: u64,
) -> bool {
    if let Some(vic) = snap.characters.get(&victim_char_id) {
        if vic.security_status <= -4.95 {
            return true;
        }
    }
    let (Some(att), Some(vic)) = (
        snap.characters.get(&attacker_char_id),
        snap.characters.get(&victim_char_id),
    ) else {
        return false;
    };
    if let (Some(af), Some(vf)) = (att.war_faction_id, vic.war_faction_id) {
        if af != vf && (snap.fw_wars.iter().any(|&(f1, f2)| (f1 == af && f2 == vf) || (f1 == vf && f2 == af))
            || crate::services::fw_services::fw_opposing_faction(af) == Some(vf)) {
            return true;
        }
    }
    crate::domain::wars::active_war_between_with_hints(
        snap,
        att.corporation_id,
        att.alliance_id,
        vic.corporation_id,
        vic.alliance_id,
        now_unix,
    )
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if (service, method) == ("dynamicBountyMgr", "GetOutputForClientSolarSystem") {
        // `dynamicResourceSvc.GetDynamicBountySettingForCurrentSystem`
        // (`eve/client/script/ui/shared/dynamicResource/dynamicResourceSvc.pyj:105-115`)
        // unpacks `output, dbsIsActive = sm.RemoteSvc('dynamicBountyMgr').GetOutputForClientSolarSystem()`.
        let _ = match ServerContext::require_character(session) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let Some(sys_id) = session.solar_system_id else {
            return Some(Err(BridgeRpcError {
                code: "NoSolarSystem".into(),
                message: "Session has no active solar system".into(),
                client_error: None,
            }));
        };
        let sec = ctx
            .sde
            .solar_systems
            .get(&sys_id)
            .map(|s| s.security_status)
            .unwrap_or(1.0);
        let dbs_active = sec <= 0.0 && sys_id < 31_000_000;
        let output = ctx.db.with_snapshot(|snap| {
            snap.system_states
                .get(&sys_id)
                .map(|s| s.dbs_multiplier)
                .unwrap_or(if dbs_active { 1.35 } else { 1.0 })
        });
        return Some(Ok(PyRep::Tuple(vec![
            PyRep::Real(output),
            PyRep::Bool(dbs_active),
        ])));
    }
    if let Some(res) = handle_legacy_and_ess(ctx, session, service, method, args, kwargs).await {
        return Some(res);
    }
    if let Some(res) = handle_fighters(ctx, session, service, method, args, kwargs).await {
        return Some(res);
    }
    if let Some(res) = handle_weapons(ctx, session, service, method, args, kwargs).await {
        return Some(res);
    }
    if let Some(res) = handle_wrecks_killmails(ctx, session, service, method, args, kwargs).await {
        return Some(res);
    }
    if let Some(res) = handle_crimewatch(ctx, session, service, method, args, kwargs).await {
        return Some(res);
    }
    if let Some(res) = handle_npcs_drones(ctx, session, service, method, args, kwargs).await {
        return Some(res);
    }
    None
}

pub(crate) fn extract_id_collection(rep: Option<&PyRep>) -> Vec<i64> {
    let Some(rep) = rep else {
        return Vec::new();
    };
    match rep {
        PyRep::List(items) | PyRep::Tuple(items) | PyRep::PySet(items) | PyRep::Set(items) => {
            items.iter().filter_map(|v| v.as_i64()).collect()
        }
        PyRep::ObjectEx { header, list, .. } => {
            let mut out: Vec<i64> = list.iter().filter_map(|v| v.as_i64()).collect();
            if let PyRep::Tuple(h) = header.as_ref() {
                if let Some(PyRep::Tuple(ctor_args)) = h.get(1) {
                    if let Some(
                        PyRep::List(items)
                        | PyRep::Tuple(items)
                        | PyRep::PySet(items)
                        | PyRep::Set(items),
                    ) = ctor_args.first()
                    {
                        out.extend(items.iter().filter_map(|v| v.as_i64()));
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

pub(crate) fn handle_get_bounties_and_kill_rights(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let bounty_ids = extract_id_collection(args.first());
    let target_ids = extract_id_collection(args.get(1));
    let now_unix = ctx.now_unix();
    let (bounties, kill_rights) = ctx.db.with_snapshot(|snap| {
        let rt = &snap.combat_crimewatch_state;
        let mut list = Vec::new();
        if !bounty_ids.is_empty() {
            for &tid in &bounty_ids {
                let amt = rt.player_bounty_pool.get(&tid).copied().unwrap_or(0.0);
                list.push(PyRep::Tuple(vec![
                    PyRep::Integer(tid),
                    PyRep::keyval([
                        ("targetID", PyRep::Integer(tid)),
                        ("bountyISK", PyRep::Real(amt)),
                        ("bounty", PyRep::Real(amt)),
                    ]),
                ]));
            }
        } else {
            for (&tid, &amt) in &rt.player_bounty_pool {
                if amt > 0.0 {
                    list.push(PyRep::Tuple(vec![
                        PyRep::Integer(tid),
                        PyRep::keyval([
                            ("targetID", PyRep::Integer(tid)),
                            ("bountyISK", PyRep::Real(amt)),
                            ("bounty", PyRep::Real(amt)),
                        ]),
                    ]));
                }
            }
        }
        let kill_rights = snap
            .kill_rights
            .values()
            .filter(|kr| {
                let exp = rt.kill_right_expires_unix.get(&kr.kill_right_id).copied().unwrap_or(0);
                if exp > 0 && now_unix >= exp {
                    return false;
                }
                if target_ids.is_empty() {
                    kr.owner_id == char_id || kr.target_id == char_id
                } else {
                    target_ids.contains(&kr.target_id)
                }
            })
            .map(|kr| {
                let exp = rt.kill_right_expires_unix.get(&kr.kill_right_id).copied().unwrap_or(0);
                let restr_rep = match rt.kill_right_restricted_to.get(&kr.kill_right_id).copied() {
                    Some(id) if id > 0 => PyRep::Integer(id),
                    _ => PyRep::None,
                };
                PyRep::keyval([
                    ("killRightID", PyRep::Integer(kr.kill_right_id)), ("fromID", PyRep::Integer(kr.owner_id)),
                    ("toID", PyRep::Integer(kr.target_id)), ("price", PyRep::Real(kr.activation_fee.to_wire_f64())),
                    ("activeSuspect", PyRep::Bool(kr.is_active_suspect)), ("expiryTime", PyRep::Integer(exp as i64)),
                    ("restrictedTo", restr_rep),
                ])
            })
            .collect::<Vec<_>>();
        (list, kill_rights)
    });
    Ok(PyRep::Tuple(vec![PyRep::List(bounties), PyRep::List(kill_rights)]))
}

/// Dispatches a combat/crimewatch RPC directly to `combat_crimewatch::handle` (or falls back to `ctx.dispatch_rpc`)
/// and flushes any newly queued character notifications onto `session`.
pub async fn dispatch_combat_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let pre_seq = session
        .character_id
        .map(|cid| ctx.latest_notification_seq_for_char(cid))
        .unwrap_or(0);

    if let Some(res) = handle(ctx, session, service, method, args, kwargs).await {
        if !session.live_notify_listener {
            if let Some(cid) = session.character_id {
                if let Some(notifs) = ctx.pending_notifications.read().ok().and_then(|q| q.get(&cid).cloned()) {
                    for notif in notifs.into_iter().filter(|n| n.seq_id > pre_seq) {
                        crate::router::notify_registry::push_pending_session_notification(
                            session,
                            notif,
                        );
                    }
                }
            }
        }
        return res;
    }

    ctx.dispatch_rpc(session, service, None, method, args, kwargs, None)
        .await
}

/// Claims up to 20% of the destroyed ship's reference value from the victim's (and corp/alliance)
/// Claims up to 20% of `victim_ship_type_id`'s insurance reference value directly inside an open
/// DB snapshot transaction (`#1238` EP-12).
pub fn claim_player_bounty_on_kill_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    killer_char_id: i64,
    victim_char_id: i64,
    victim_ship_type_id: u32,
) -> (f64, Option<f64>) {
    if killer_char_id <= 0 || victim_char_id <= 0 || killer_char_id == victim_char_id {
        return (0.0, None);
    }
    let vic_corp = snap
        .characters
        .get(&victim_char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    let vic_all = snap
        .corporations
        .get(&vic_corp)
        .and_then(|co| co.alliance_id)
        .or_else(|| snap.characters.get(&victim_char_id).and_then(|c| c.alliance_id))
        .unwrap_or(0);
    let kil_corp = snap
        .characters
        .get(&killer_char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    let kil_all = snap
        .corporations
        .get(&kil_corp)
        .and_then(|co| co.alliance_id)
        .or_else(|| snap.characters.get(&killer_char_id).and_then(|c| c.alliance_id))
        .unwrap_or(0);
    let ref_val = compute_ship_insurance_reference_value(sde, victim_ship_type_id).max(250_000.0);
    let max_claim = 0.20 * ref_val;
    let mut remaining_cap = max_claim;
    let mut claimed = 0.0;
    let rt = &mut snap.combat_crimewatch_state;
    for tid in [victim_char_id, vic_corp, vic_all] {
        if tid <= 0 || remaining_cap <= 0.0 {
            continue;
        }
        if let Some(pool) = rt.player_bounty_pool.get_mut(&tid) {
            let take = (*pool).min(remaining_cap);
            if take > 0.0 {
                *pool -= take;
                remaining_cap -= take;
                claimed += take;
            }
            if *pool <= 1e-6 {
                rt.player_bounty_pool.remove(&tid);
            }
        }
    }
    if claimed > 0.0 {
        *rt.bounty_hunter_claimed.entry(killer_char_id).or_insert(0.0) += claimed;
        if kil_corp > 0 {
            *rt.bounty_hunter_claimed.entry(kil_corp).or_insert(0.0) += claimed;
        }
        if kil_all > 0 {
            *rt.bounty_hunter_claimed.entry(kil_all).or_insert(0.0) += claimed;
        }
    }
    let bal = if claimed > 0.0 {
        if let Some(ch) = snap.characters.get_mut(&killer_char_id) {
            let add = IskCents::from_f64_isk(claimed);
            ch.balance = ch.balance.checked_add(add).unwrap_or(ch.balance);
            Some(ch.balance.to_wire_f64())
        } else {
            None
        }
    } else {
        None
    };
    (claimed, bal)
}

/// bounty pool and credits the final-blow killer (`feat:combat.player-bounties`, `feat:combat.bounty-leaderboards`).
pub fn claim_player_bounty_on_kill(
    ctx: &ServerContext,
    killer_char_id: i64,
    victim_char_id: i64,
    victim_ship_type_id: u32,
) -> f64 {
    if killer_char_id <= 0 || victim_char_id <= 0 || killer_char_id == victim_char_id {
        return 0.0;
    }
    let (claimed_isk, _new_bal) = ctx.db.with_mut_snapshot(|snap| {
        claim_player_bounty_on_kill_in_snap(snap, &ctx.sde, killer_char_id, victim_char_id, victim_ship_type_id)
    });
    if claimed_isk > 0.0 {
        let now_ft = ctx.now_blueos_filetime_ticks();
        ctx.emit_typed(
            NotificationTarget::Character(killer_char_id),
            crate::router::notify_registry::OnBountyAddedToPayout {
                data_dict: PyRep::Dict(vec![
                    (PyRep::String("amount".into()), PyRep::Real(claimed_isk)),
                    (PyRep::String("payoutTime".into()), PyRep::Integer(now_ft)),
                    (PyRep::String("enemyTypeID".into()), PyRep::Integer(i64::from(victim_ship_type_id))),
                    (PyRep::String("isModified".into()), PyRep::Bool(false)),
                ]),
            },
        );
    }
    claimed_isk
}

/// GM/Admin bounty manipulation tool (`set`, `clear`, `reimburse`) (`feat:admin.gm-bounty-tools`).
pub fn gm_admin_bounty_action(
    ctx: &ServerContext,
    session: &SessionState,
    action: &str,
    target_id: i64,
    amount_isk: f64,
) -> Result<f64, BridgeRpcError> {
    let required_role_mask =
        eve_machonet::service_roles::ROLE_GM_MASK | eve_machonet::service_roles::ROLE_QA;
    if (session.role & required_role_mask) == 0 {
        return Err(BridgeRpcError::insufficient_role(
            required_role_mask,
            session.role,
            "gm_admin_bounty_action",
            "GM bounty tools require a GM/Admin/QA role",
        ));
    }
    match action {
        "set" => {
            if !amount_isk.is_finite() || amount_isk < 0.0 {
                return Err(BridgeRpcError {
                    code: "InvalidBountyAmount".into(),
                    message: "Bounty amount must be non-negative finite number".into(),
                    client_error: None,
                });
            }
            let val = amount_isk;
            ctx.db.with_mut_snapshot(|snap| {
                let cw = snap.combat_crimewatch_state.as_inner_mut();
                if val > 0.0 {
                    cw.player_bounty_pool.insert(target_id, val);
                } else {
                    cw.player_bounty_pool.remove(&target_id);
                }
            });
            Ok(val)
        }
        "clear" => {
            let prev = ctx.db.with_mut_snapshot(|snap| {
                let cw = snap.combat_crimewatch_state.as_inner_mut();
                if target_id > 0 {
                    cw.bounty_contributions.remove(&target_id);
                    cw.player_bounty_pool.remove(&target_id).unwrap_or(0.0)
                } else {
                    let sum: f64 = cw.player_bounty_pool.values().sum();
                    cw.player_bounty_pool.clear();
                    cw.bounty_contributions.clear();
                    sum
                }
            });
            Ok(prev)
        }
        "reimburse" => {
            // Atomize GM bounty pool clearing and contributor wallet refunds under a single database
            // snapshot commit so a crash or persistence failure never leaves money movement half-applied.
            let total_reimbursed = ctx.db.with_mut_snapshot(|snap| {
                gm_admin_bounty_reimburse_in_snap(snap, target_id)
            });
            Ok(total_reimbursed)
        }
        _ => Err(BridgeRpcError {
            code: "InvalidGmBountyAction".into(),
            message: format!("Unknown GM bounty action '{action}'"),
            client_error: None,
        }),
    }
}

/// Atomically reimburses `target_id` (or all targets when `target_id <= 0`) pro-rata directly
/// inside an open DB snapshot transaction (`#1238` EP-12).
pub fn gm_admin_bounty_reimburse_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    target_id: i64,
) -> f64 {
    let (remaining_pool, refunds) = if target_id > 0 {
        let pool = snap
            .combat_crimewatch_state
            .player_bounty_pool
            .remove(&target_id)
            .unwrap_or(0.0);
        let contribs = snap
            .combat_crimewatch_state
            .bounty_contributions
            .remove(&target_id)
            .unwrap_or_default();
        (pool, contribs)
    } else {
        let pool: f64 = snap.combat_crimewatch_state.player_bounty_pool.values().sum();
        snap.combat_crimewatch_state.player_bounty_pool.clear();
        let all = std::mem::take(&mut snap.combat_crimewatch_state.bounty_contributions);
        (pool, all.into_values().flatten().collect())
    };
    let total_contrib: f64 = refunds.iter().map(|(_, a)| *a).sum();
    let scale = if total_contrib > 0.0 && remaining_pool < total_contrib {
        (remaining_pool / total_contrib).max(0.0)
    } else {
        1.0
    };
    let mut sum = 0.0;
    for (cid, amt) in refunds {
        let refund_amt = amt * scale;
        if refund_amt > 0.0 {
            let mut entry = None;
            if let Some(ch) = snap.characters.get_mut(&cid) {
                let add = IskCents::from_f64_isk(refund_amt);
                ch.balance = ch.balance.checked_add(add).unwrap_or(ch.balance);
                entry = Some((add, ch.balance));
                sum += refund_amt;
            }
            if let Some((add, bal)) = entry {
                snap.append_journal(
                    cid,
                    "bounty_reimbursement",
                    add,
                    bal,
                    "bounty_reimbursement",
                );
            }
        }
    }
    sum
}

/// Creates a kill right directly inside an open DB snapshot transaction (`#1238` EP-12).
pub fn create_kill_right_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    kr_id: i64,
    owner_id: i64,
    target_id: i64,
    fee_isk: f64,
    expires_unix: u64,
) {
    snap.combat_crimewatch_state
        .kill_right_expires_unix
        .insert(kr_id, expires_unix);
    snap.kill_rights.insert(
        kr_id,
        KillRightRecord {
            kill_right_id: kr_id,
            owner_id,
            target_id,
            activation_fee: IskCents::from_f64_isk(fee_isk.max(0.0)),
            is_active_suspect: false,
        },
    );
}

/// Creates a kill right from `owner_id` against `target_id` and emits `OnKillRightCreated`.
pub fn create_kill_right(ctx: &ServerContext, kr_id: i64, owner_id: i64, target_id: i64, fee_isk: f64) {
    let expiry_ft = ctx.now_machonet_wall_filetime().saturating_add_secs(30 * 86_400);
    let expires_unix = ctx.now_unix().saturating_add(30 * 86_400);
    ctx.db.with_mut_snapshot(|snap| {
        create_kill_right_in_snap(snap, kr_id, owner_id, target_id, fee_isk, expires_unix);
    });
    let kr_notif = crate::router::notify_registry::OnKillRightCreated {
        kill_right_id: kr_id,
        from_id: owner_id,
        to_id: target_id,
        expiry_time: expiry_ft,
    };
    ctx.emit_typed(NotificationTarget::Character(owner_id), kr_notif.clone());
    ctx.emit_typed(NotificationTarget::Character(target_id), kr_notif);
}

pub(crate) fn validate_kill_right_live_preconditions(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    kr_id: i64,
    caller_id: i64,
    target_id: i64,
) -> Result<(), BridgeRpcError> {
    let expired = match snap.combat_crimewatch_state.kill_right_expires_unix.get(&kr_id).copied() {
        Some(exp) => ctx.now_unix() >= exp,
        None => !snap.kill_rights.contains_key(&kr_id),
    };
    if expired {
        return Err(BridgeRpcError { code: "KillRightExpired".into(), message: format!("Kill right {kr_id} has expired (30-day lifetime)"), client_error: None });
    }
    let Some(caller) = snap.characters.get(&caller_id) else {
        return Err(BridgeRpcError { code: "CharacterNotFound".into(), message: format!("Character {caller_id} not found"), client_error: None });
    };
    if caller.station_id.is_some() || caller.structure_id.is_some() {
        return Err(BridgeRpcError { code: "KillRightCannotActivateDocked".into(), message: "Cannot activate or buy a kill right while docked".into(), client_error: None });
    }
    let Some(target) = snap.characters.get(&target_id) else {
        return Err(BridgeRpcError { code: "TargetNotFound".into(), message: format!("Kill right target {target_id} not found"), client_error: None });
    };
    if target.station_id.is_some() || target.structure_id.is_some() || caller.solar_system_id != target.solar_system_id {
        return Err(BridgeRpcError { code: "KillRightTargetNotInSystem".into(), message: "Target pilot must be undocked in the same solar system".into(), client_error: None });
    }
    let sys_id = caller.solar_system_id;
    let c_pos = ctx.systems.get_ball_position_sync(sys_id, caller.active_ship_id);
    let t_pos = ctx.systems.get_ball_position_sync(sys_id, target.active_ship_id);
    if let (Some(cp), Some(tp)) = (c_pos, t_pos) {
        if (cp - tp).length() > 8_000_000.0 {
            return Err(BridgeRpcError { code: "KillRightTargetNotOnGrid".into(), message: "Target pilot is not on grid with caller".into(), client_error: None });
        }
    }
    Ok(())
}

/// Resolves `(victim_char_id, resolved_ball_id)` for CrimeWatch/PvP checks, excluding Upwell
/// structures and owned destructible dungeon objects (`OWN-DIFF-P1-02`) even when
/// `is_container: true` registers them in `snap.items` under `owner_char_id`.
pub(crate) fn resolve_pvp_target_info_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sys_id_opt: Option<eve_sde::SolarSystemId>,
    ball_id: i64,
    allow_direct_char: bool,
    include_item_corp_ceo: bool,
) -> Option<(i64, i64)> {
    if snap.structures.contains_key(&ball_id) {
        return None;
    }
    let is_dungeon_obj = match sys_id_opt {
        Some(sys_id) => crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_in_snap(
            snap, sys_id, ball_id,
        ),
        None => crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_any_sys_in_snap(
            snap, ball_id,
        ),
    };
    if is_dungeon_obj {
        return None;
    }
    if allow_direct_char {
        if let Some(ch) = snap.characters.get(&ball_id) {
            return Some((ch.character_id, ch.active_ship_id));
        }
    }
    if let Some(ch) = snap
        .characters
        .values()
        .find(|c| c.active_ship_id == ball_id)
    {
        return Some((ch.character_id, ch.active_ship_id));
    }
    let it = snap.items.get(&ball_id)?;
    snap.characters
        .get(&it.owner_id)
        .map(|c| (c.character_id, ball_id))
        .or_else(|| {
            include_item_corp_ceo
                .then(|| {
                    snap.corporations
                        .get(&it.owner_id)
                        .and_then(|corp| snap.characters.get(&corp.ceo_id))
                        .map(|c| (c.character_id, ball_id))
                })
                .flatten()
        })
}

/// Emits limited engagement timeout start/stop and end notifications to `char_id`.
pub fn update_crimewatch_engagement_timers(ctx: &ServerContext, char_id: i64, other_char_id: i64) {
    let timeout_ft = ctx.now_machonet_wall_filetime().saturating_add_secs(300);
    let t = NotificationTarget::Character(char_id);
    ctx.emit_typed(t.clone(), crate::router::notify_registry::OnCrimewatchEngagementStartTimeout { other_char_id, timeout: timeout_ft });
    ctx.emit_typed(t.clone(), crate::router::notify_registry::OnCrimewatchEngagementStopTimeout { other_char_id });
    ctx.db.with_mut_snapshot(|snap| {
        if snap
            .combat_crimewatch_state
            .limited_engagements
            .get(&char_id)
            .is_some_and(|m| m.contains_key(&other_char_id))
        {
            let le = &mut snap
                .combat_crimewatch_state
                .as_inner_mut()
                .limited_engagements;
            if let Some(m) = le.get_mut(&char_id) {
                m.remove(&other_char_id);
                if m.is_empty() {
                    le.remove(&char_id);
                }
            }
        }
    });
    ctx.emit_typed(t, crate::router::notify_registry::OnCrimewatchEngagementEnded { other_char_id });
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[rpc_entry(
    "dynamicBountyMgr",
    "GetOutputForClientSolarSystem",
    RpcDispatchHandler::Async(dispatch_rpc),
)];

#[cfg(test)]
#[path = "combat_crimewatch_tests.rs"] mod combat_crimewatch_tests;
#[cfg(test)]
#[path = "combat_crimewatch_edges_tests.rs"] mod combat_crimewatch_edges_tests;

#[cfg(test)]
mod extended_npc_facade_tests {
    use super::*;
    use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::make_fighter_ctx_and_session;

    fn sample_npc(ball_id: i64, solar_system_id: u32, type_id: u32) -> ExtendedNpcEntity {
        ExtendedNpcEntity {
            ball_id,
            type_id,
            faction_id: 500_010,
            archetype: "Pirate".into(),
            solar_system_id,
            spawn_group_id: 1,
            target_id: None,
            aggression_threat: HashMap::new(),
            threat_table: HashMap::new(),
            bounty_isk: 1_000.0,
            optimal_range: 15_000.0,
            orbit_range: 5_000.0,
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

    #[test]
    fn extended_npc_facade_crud_system_scoping_and_retain() {
        let (ctx, _session, _char_id, _ship_id, sys_a) = make_fighter_ctx_and_session();
        let sys_b = sys_a + 1;

        assert!(!has_extended_npc(&ctx, sys_a, 101));
        assert_eq!(get_extended_npc(&ctx, sys_a, 101), None);
        assert!(extended_npcs_in_system(&ctx, sys_a).is_empty());

        insert_extended_npc(&ctx, sys_a, sample_npc(101, sys_a, 16_981));
        insert_extended_npcs(
            &ctx,
            sys_a,
            [sample_npc(102, sys_a, 16_982), sample_npc(103, sys_a, 16_983)],
        );
        insert_extended_npcs(&ctx, sys_a, Vec::new());
        insert_extended_npc(&ctx, sys_b, sample_npc(201, sys_b, 16_984));

        assert!(has_extended_npc(&ctx, sys_a, 101));
        assert!(!has_extended_npc(&ctx, sys_b, 101));
        assert!(has_extended_npc(&ctx, sys_b, 201));
        assert_eq!(
            get_extended_npc(&ctx, sys_a, 102).map(|e| e.type_id),
            Some(16_982)
        );
        assert_eq!(get_extended_npc(&ctx, sys_b, 102), None);
        assert_eq!(extended_npcs_in_system(&ctx, sys_a).len(), 3);
        assert_eq!(extended_npcs_in_system(&ctx, sys_b).len(), 1);

        let mutated = mutate_extended_npc(&ctx, sys_a, 101, |npc| {
            npc.target_id = Some(999);
            npc.type_id
        });
        assert_eq!(mutated, Some(16_981));
        assert_eq!(
            mutate_extended_npc(&ctx, sys_b, 101, |npc| npc.target_id = Some(888)),
            None
        );
        assert_eq!(
            get_extended_npc(&ctx, sys_a, 101).and_then(|e| e.target_id),
            Some(999)
        );

        retain_extended_npcs_in_system(&ctx, sys_a, |&bid, _| bid != 103);
        assert!(!has_extended_npc(&ctx, sys_a, 103));
        assert!(has_extended_npc(&ctx, sys_b, 201));

        assert_eq!(remove_extended_npc(&ctx, sys_b, 101), None);
        let removed_101 = remove_extended_npc(&ctx, sys_a, 101).expect("removed 101 from sys_a");
        assert_eq!(removed_101.ball_id, 101);
        assert!(!has_extended_npc(&ctx, sys_a, 101));

        remove_extended_npcs(&ctx, sys_b, &[102]);
        assert!(has_extended_npc(&ctx, sys_a, 102));
        remove_extended_npcs(&ctx, sys_a, &[102]);
        assert!(extended_npcs_in_system(&ctx, sys_a).is_empty());
        assert_eq!(extended_npcs_in_system(&ctx, sys_b).len(), 1);
    }

    #[test]
    fn extended_npc_facade_updates_diff_and_tx_locks() {
        let (ctx, _session, _char_id, _ship_id, sys_a) = make_fighter_ctx_and_session();
        let sys_b = sys_a + 1;
        let lock = ctx.systems.npc_runtime_lock();

        let mut live_a = sample_npc(301, sys_a, 17_001);
        live_a.target_id = Some(777);
        insert_extended_npc(&ctx, sys_a, live_a);
        insert_extended_npc(&ctx, sys_b, sample_npc(302, sys_b, 17_002));

        let commits_before = ctx.db.tx_commit_count();
        apply_extended_npc_updates_in_system(
            &lock,
            sys_a,
            [sample_npc(301, sys_a, 99_999), sample_npc(303, sys_a, 17_003)],
            &[302],
        );
        assert_eq!(ctx.db.tx_commit_count(), commits_before);
        // `or_insert` preserves live 301 while inserting 303 and leaving sys_b's 302 untouched.
        assert_eq!(
            get_extended_npc(&ctx, sys_a, 301).map(|e| (e.type_id, e.target_id)),
            Some((17_001, Some(777)))
        );
        assert!(has_extended_npc(&ctx, sys_a, 303));
        assert!(has_extended_npc(&ctx, sys_b, 302));

        assert!(!extended_npc_state_differs(
            &lock,
            sys_a,
            &[301, 303],
            &[302],
        ));
        assert!(extended_npc_state_differs(
            &lock,
            sys_a,
            &[301, 304],
            &[],
        ));

        with_mut_system_extended_npcs(&ctx.db, &lock, sys_a, |_, tx| {
            assert!(tx.contains(301));
            assert!(!tx.contains(302));
            assert_eq!(tx.remove(302), None);
            assert!(tx.remove(303).is_some());
            tx.insert_if_absent(sample_npc(304, sys_a, 17_004));
        });
        assert!(!has_extended_npc(&ctx, sys_a, 303));
        assert!(has_extended_npc(&ctx, sys_a, 304));
        assert!(has_extended_npc(&ctx, sys_b, 302));
    }

    #[test]
    fn extended_npc_facade_locks_batch_ai_step_and_any_system_helpers() {
        let (ctx, _session, _char_id, _ship_id, sys_a) = make_fighter_ctx_and_session();
        let sys_b = sys_a + 1;
        let lock = ctx.systems.npc_runtime_lock();

        insert_extended_npc(&ctx, sys_a, sample_npc(401, sys_a, 18_001));
        insert_extended_npc(&ctx, sys_a, sample_npc(402, sys_a, 18_002));
        insert_extended_npc(&ctx, sys_a, sample_npc(403, sys_a, 18_003));
        insert_extended_npc(&ctx, sys_b, sample_npc(501, sys_b, 18_004));

        assert_eq!(extended_npc_count(&ctx), 4);
        let all_ids = extended_npc_ball_ids(&ctx);
        assert_eq!(all_ids.len(), 4);
        assert!(all_ids.contains(&401) && all_ids.contains(&501));
        assert_eq!(all_extended_npcs(&ctx).len(), 4);

        // `remove_extended_npc_with_locks` enforces system scoping.
        assert_eq!(
            remove_extended_npc_with_locks(&lock, sys_b, 401),
            None
        );
        assert!(has_extended_npc(&ctx, sys_a, 401));
        let removed_401 =
            remove_extended_npc_with_locks(&lock, sys_a, 401)
                .expect("removed 401 in sys_a");
        assert_eq!(removed_401.ball_id, 401);
        assert!(!has_extended_npc(&ctx, sys_a, 401));

        // `mutate_extended_npcs_in_system` touches only `sys_a`, leaving `sys_b` unchanged.
        mutate_extended_npcs_in_system(&ctx, sys_a, |npc| {
            npc.bounty_isk += 500.0;
        });
        assert_eq!(get_extended_npc(&ctx, sys_a, 402).unwrap().bounty_isk, 1_500.0);
        assert_eq!(get_extended_npc(&ctx, sys_b, 501).unwrap().bounty_isk, 1_000.0);

        // `commit_extended_npc_ai_step`: removes 402 in sys_a (ignoring cross-sys 501),
        // updates 403 in sys_a, and skips missing/removed/cross-sys entries without re-inserting.
        let mut updated_403 = get_extended_npc(&ctx, sys_a, 403).unwrap();
        updated_403.target_id = Some(888_001);
        let mut updated_402 = sample_npc(402, sys_a, 18_002);
        updated_402.target_id = Some(888_002);
        let mut updated_501 = get_extended_npc(&ctx, sys_b, 501).unwrap();
        updated_501.target_id = Some(888_003);
        let mut absent_404 = sample_npc(404, sys_a, 18_005);
        absent_404.target_id = Some(888_004);

        commit_extended_npc_ai_step(
            &ctx,
            sys_a,
            &[402, 501],
            [
                (403, updated_403),
                (402, updated_402),
                (501, updated_501),
                (404, absent_404),
            ],
        );
        assert!(!has_extended_npc(&ctx, sys_a, 402));
        assert!(!has_extended_npc(&ctx, sys_a, 404));
        assert_eq!(
            get_extended_npc(&ctx, sys_a, 403).and_then(|e| e.target_id),
            Some(888_001)
        );
        assert_eq!(
            get_extended_npc(&ctx, sys_b, 501).and_then(|e| e.target_id),
            None
        );

        // Any-system helpers.
        assert!(has_extended_npc_any_system(&ctx, 501));
        assert!(!has_extended_npc_any_system(&ctx, 999_999));
        assert_eq!(
            get_extended_npc_any_system(&ctx, 501).map(|e| e.solar_system_id),
            Some(sys_b)
        );
        assert_eq!(
            mutate_extended_npc_any_system(&ctx, 501, |npc| {
                npc.ecm_jammed = true;
                npc.type_id
            }),
            Some(18_004)
        );
        assert_eq!(
            mutate_extended_npc_any_system(&ctx, 999_999, |npc| npc.type_id),
            None
        );
        assert!(get_extended_npc_any_system(&ctx, 501).unwrap().ecm_jammed);
        let removed_501 = remove_extended_npc_any_system(&ctx, 501).expect("removed 501");
        assert_eq!(removed_501.ball_id, 501);
        assert!(!has_extended_npc_any_system(&ctx, 501));

        clear_all_extended_npcs(&ctx);
        assert_eq!(extended_npc_count(&ctx), 0);
        assert!(all_extended_npcs(&ctx).is_empty());
        assert!(extended_npc_ball_ids(&ctx).is_empty());
    }
}

