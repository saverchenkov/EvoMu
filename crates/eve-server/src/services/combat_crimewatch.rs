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

#[derive(Debug, Default, Clone)]
pub struct CombatRuntimeState {
    #[doc(hidden)]
    pub synced_db_epoch: u64,
    #[doc(hidden)]
    pub synced_runtime_epoch: u64,
    #[doc(hidden)]
    pub synced_ext_hash: u64,
    #[doc(hidden)]
    pub synced_baseline: Option<std::sync::Arc<eve_db::PersistedCombatCrimewatchState>>,
    pub self_destruct_countdowns: HashMap<i64, SelfDestructCountdown>,
    pub self_destruct_generations: HashMap<i64, u64>,
    pub sentry_gun_aggression: HashMap<(u32, i64), SentryAggressionState>,
    pub npc_entities: HashMap<i64, ExtendedNpcEntity>,
    pub encounter_waves: HashMap<u32, EncounterWaveDirector>,
    pub behavior_debugging_active: std::collections::HashSet<i64>,
    pub destroyed_npc_cache: HashMap<i64, ExtendedNpcEntity>,
    pub npc_scrambled_ships: HashMap<u32, std::collections::HashSet<i64>>,
    pub self_destruct_sim_remaining_secs: HashMap<i64, f64>,
    pub gm_logi_soaks: HashMap<u32, crate::services::gm_soak_commands::GmLogiSoakState>,
    pub gm_deadwarps: HashMap<i64, crate::services::gm_soak_commands::GmDeadwarpState>,
    pub(crate) extended_npc_weapon_runtime: crate::combat::npc_ai_weapons_loot::SharedExtendedNpcWeaponRuntime,
}

pub use crate::system_actor::{
    ActiveBreacherDot, DroneMiningState, DroneSpaceState, EntropicSpoolState, InFlightMissileState,
};

#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct PersistedCombatExtendedPayload {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    entropic_spools: Vec<((i64, i64), EntropicSpoolState)>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    in_flight_missiles: HashMap<i64, InFlightMissileState>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    active_breacher_dots: HashMap<i64, ActiveBreacherDot>,
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    aggression_assist_log: HashMap<i64, Vec<AssistLogEntry>>,
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    container_lifetimes: HashMap<i64, ContainerLifetimeEntry>,
    self_destruct_countdowns: HashMap<i64, SelfDestructCountdown>,
    #[serde(default)]
    self_destruct_generations: HashMap<i64, u64>,
    sentry_gun_aggression: Vec<((u32, i64), SentryAggressionState)>,
    npc_entities: HashMap<i64, ExtendedNpcEntity>,
    encounter_waves: HashMap<u32, EncounterWaveDirector>,
    behavior_debugging_active: std::collections::HashSet<i64>,
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    authorized_shipping_storage: Vec<(i64, i64)>,
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    clone_soldier_cooldown_until: HashMap<u32, u64>,
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    bounty_credited_balls: std::collections::HashSet<i64>,
    destroyed_npc_cache: HashMap<i64, ExtendedNpcEntity>,
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    ci_sentry_deployed_systems: std::collections::HashSet<u32>,
    npc_scrambled_ships: HashMap<u32, std::collections::HashSet<i64>>,
    self_destruct_sim_remaining_secs: HashMap<i64, f64>,
}

impl PersistedCombatExtendedPayload {
    fn legacy_weapon_effects_parts(
        &self,
    ) -> (
        Vec<((i64, i64), EntropicSpoolState)>,
        HashMap<i64, InFlightMissileState>,
        HashMap<i64, ActiveBreacherDot>,
    ) {
        let Self {
            entropic_spools,
            in_flight_missiles,
            active_breacher_dots,
            ..
        } = self;
        (
            entropic_spools.clone(),
            in_flight_missiles.clone(),
            active_breacher_dots.clone(),
        )
    }
}

impl CombatRuntimeState {
    pub(crate) fn ext_runtime_hash(p: &eve_db::PersistedCombatCrimewatchState) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in p.extended_runtime_json.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        if h == 0 {
            1
        } else {
            h
        }
    }

    #[cfg(test)]
    pub(crate) fn rehydrate_from_persisted_epochs(
        &mut self,
        p: &eve_db::PersistedCombatCrimewatchState,
        combat_epoch: u64,
        force_full: bool,
    ) {
        let ext_hash = Self::ext_runtime_hash(p);
        if force_full || self.synced_db_epoch == 0 || self.synced_ext_hash != ext_hash {
            self.sync_from_persisted(p);
        } else {
            self.sync_core_from_persisted(p);
        }
        self.synced_db_epoch = combat_epoch;
        self.synced_runtime_epoch = combat_epoch;
        self.synced_ext_hash = ext_hash;
        self.synced_baseline = Some(std::sync::Arc::new(p.clone()));
        crate::combat::npc_ai_weapons_loot::prune_wrt_snap(
            crate::combat::npc_ai_weapons_loot::capture_wrt_prune(&self.extended_npc_weapon_runtime, &self.npc_entities),
        );
    }

    #[inline]
    pub(crate) fn is_synced_with_db(&self, combat_epoch: u64, runtime_epoch: u64) -> bool {
        self.synced_db_epoch != 0
            && if self.synced_runtime_epoch != 0 {
                self.synced_runtime_epoch == runtime_epoch
            } else {
                self.synced_db_epoch == combat_epoch
            }
    }

    fn mark_synced_arc(
        &mut self,
        arc: &std::sync::Arc<eve_db::PersistedCombatCrimewatchState>,
        combat_epoch: u64,
        runtime_epoch: u64,
    ) {
        self.synced_db_epoch = combat_epoch;
        self.synced_runtime_epoch = runtime_epoch;
        self.synced_ext_hash = Self::ext_runtime_hash(arc);
        self.synced_baseline = Some(std::sync::Arc::clone(arc));
    }

    pub(crate) fn reconcile_with_db_persisted(
        &mut self,
        db_arc: &std::sync::Arc<eve_db::PersistedCombatCrimewatchState>,
        combat_epoch: u64,
        runtime_epoch: u64,
        force_full: bool,
    ) {
        if force_full || self.synced_db_epoch == 0 {
            self.sync_from_persisted(db_arc);
            self.mark_synced_arc(db_arc, combat_epoch, runtime_epoch);
            return;
        }
        if self.synced_runtime_epoch != 0 && self.synced_runtime_epoch == runtime_epoch {
            self.synced_db_epoch = combat_epoch;
            return;
        }
        if let Some(base_arc) = self.synced_baseline.as_ref().map(std::sync::Arc::clone) {
            if std::sync::Arc::ptr_eq(&base_arc, db_arc) || *base_arc == **db_arc {
                self.synced_db_epoch = combat_epoch;
                self.synced_runtime_epoch = runtime_epoch;
                return;
            }
            let ram = self.to_persisted_preserving(&base_arc);
            if ram == *base_arc {
                self.sync_from_persisted(db_arc);
                self.mark_synced_arc(db_arc, combat_epoch, runtime_epoch);
                return;
            }
            let merged = merge_persisted_3way(&base_arc, db_arc, &ram);
            self.sync_from_persisted(&merged);
            self.mark_synced_arc(db_arc, combat_epoch, runtime_epoch);
        } else {
            let db_ext_hash = Self::ext_runtime_hash(db_arc);
            if self.synced_ext_hash != 0 && self.synced_ext_hash == db_ext_hash {
                self.sync_core_from_persisted(db_arc);
                self.synced_db_epoch = combat_epoch;
                self.synced_runtime_epoch = runtime_epoch;
                self.synced_ext_hash = db_ext_hash;
            } else {
                let default_base = eve_db::PersistedCombatCrimewatchState::default();
                let ram = self.to_persisted_preserving(&default_base);
                let merged = merge_persisted_3way(&default_base, db_arc, &ram);
                self.sync_from_persisted(&merged);
                self.mark_synced_arc(db_arc, combat_epoch, runtime_epoch);
            }
        }
    }

    /// Returns the monotonic self-destruct generation counter for `ship_id` (`0` if never set) (`#1174`).
    pub fn self_destruct_generation(&self, ship_id: i64) -> u64 {
        self.self_destruct_generations.get(&ship_id).copied().unwrap_or(0)
    }

    /// Increments and returns the monotonic self-destruct generation counter for `ship_id` (`#1174`).
    pub fn bump_self_destruct_generation(&mut self, ship_id: i64) -> u64 {
        let next = self
            .self_destruct_generations
            .get(&ship_id)
            .copied()
            .unwrap_or(0)
            .wrapping_add(1)
            .max(1);
        self.self_destruct_generations.insert(ship_id, next);
        next
    }

    /// Core persisted crimewatch fields live directly on `WorldStateSnapshot`; no-op hook kept for incremental sync.
    pub fn sync_core_from_persisted(&mut self, _p: &eve_db::PersistedCombatCrimewatchState) {}

    pub fn sync_from_persisted(&mut self, p: &eve_db::PersistedCombatCrimewatchState) {
        self.sync_core_from_persisted(p);

        if p.extended_runtime_json.is_empty() {
            self.self_destruct_countdowns.clear();
            self.self_destruct_generations.clear();
            self.sentry_gun_aggression.clear();
            self.npc_entities.clear();
            self.encounter_waves.clear();
            self.behavior_debugging_active.clear();
            self.destroyed_npc_cache.clear();
            self.npc_scrambled_ships.clear();
            self.self_destruct_sim_remaining_secs.clear();
        } else if let Ok(ext) =
            serde_json::from_str::<PersistedCombatExtendedPayload>(&p.extended_runtime_json)
        {
            self.self_destruct_countdowns = ext.self_destruct_countdowns;
            self.self_destruct_generations = ext.self_destruct_generations;
            self.sentry_gun_aggression = ext.sentry_gun_aggression.into_iter().collect();
            self.npc_entities = ext.npc_entities;
            self.encounter_waves = ext.encounter_waves;
            self.behavior_debugging_active = ext.behavior_debugging_active;
            self.destroyed_npc_cache = ext.destroyed_npc_cache;
            self.npc_scrambled_ships = ext.npc_scrambled_ships;
            self.self_destruct_sim_remaining_secs = ext.self_destruct_sim_remaining_secs;
        }
    }

    fn has_extended_runtime_state(&self) -> bool {
        !self.self_destruct_countdowns.is_empty()
            || !self.self_destruct_generations.is_empty()
            || !self.self_destruct_sim_remaining_secs.is_empty()
            || !self.sentry_gun_aggression.is_empty()
            || !self.npc_entities.is_empty()
            || !self.encounter_waves.is_empty()
            || !self.behavior_debugging_active.is_empty()
            || !self.destroyed_npc_cache.is_empty()
            || !self.npc_scrambled_ships.is_empty()
    }

    fn encode_extended_runtime_json_preserving(&self, existing_json: &str) -> String {
        let (legacy_spools, legacy_missiles, legacy_breachers) = if existing_json.is_empty() {
            (Vec::new(), HashMap::new(), HashMap::new())
        } else if let Ok(prev) = serde_json::from_str::<PersistedCombatExtendedPayload>(existing_json)
        {
            prev.legacy_weapon_effects_parts()
        } else {
            (Vec::new(), HashMap::new(), HashMap::new())
        };
        if self.has_extended_runtime_state()
            || !legacy_spools.is_empty()
            || !legacy_missiles.is_empty()
            || !legacy_breachers.is_empty()
        {
            let mut payload = PersistedCombatExtendedPayload {
                entropic_spools: legacy_spools,
                in_flight_missiles: legacy_missiles,
                active_breacher_dots: legacy_breachers,
                self_destruct_countdowns: self.self_destruct_countdowns.clone(),
                self_destruct_generations: self.self_destruct_generations.clone(),
                sentry_gun_aggression: self
                    .sentry_gun_aggression
                    .iter()
                    .map(|(k, v)| (*k, v.clone()))
                    .collect(),
                npc_entities: self.npc_entities.clone(),
                encounter_waves: self.encounter_waves.clone(),
                behavior_debugging_active: self.behavior_debugging_active.clone(),
                destroyed_npc_cache: self.destroyed_npc_cache.clone(),
                npc_scrambled_ships: self.npc_scrambled_ships.clone(),
                self_destruct_sim_remaining_secs: self.self_destruct_sim_remaining_secs.clone(),
                ..Default::default()
            };
            payload.sentry_gun_aggression.sort_by_key(|(k, _)| *k);
            serde_json::to_string(&payload).unwrap_or_default()
        } else {
            String::new()
        }
    }

    /// Writes only fields still owned by `CombatRuntimeState` onto `dst`, preserving DB-owned fields.
    pub fn apply_runtime_fields_to_persisted(&self, dst: &mut eve_db::PersistedCombatCrimewatchState) {
        dst.extended_runtime_json =
            self.encode_extended_runtime_json_preserving(&dst.extended_runtime_json);
    }

    /// Serializes runtime-owned fields on top of `current_db` so DB-owned fields are never clobbered.
    pub fn to_persisted_preserving(
        &self,
        current_db: &eve_db::PersistedCombatCrimewatchState,
    ) -> eve_db::PersistedCombatCrimewatchState {
        let mut out = current_db.clone();
        self.apply_runtime_fields_to_persisted(&mut out);
        out
    }

    #[cfg(test)]
    pub fn to_persisted(&self) -> eve_db::PersistedCombatCrimewatchState {
        self.to_persisted_preserving(&eve_db::PersistedCombatCrimewatchState::default())
    }
}

fn merge_map_3way<K, V>(
    base: &HashMap<K, V>,
    db: &HashMap<K, V>,
    ram: &HashMap<K, V>,
) -> HashMap<K, V>
where
    K: Eq + std::hash::Hash + Clone,
    V: PartialEq + Clone,
{
    if db == base {
        return ram.clone();
    }
    if ram == base {
        return db.clone();
    }
    let mut out = db.clone();
    for (k, ram_v) in ram {
        if db.get(k) == base.get(k) {
            out.insert(k.clone(), ram_v.clone());
        }
    }
    for k in base.keys() {
        if !ram.contains_key(k) && db.get(k) == base.get(k) {
            out.remove(k);
        }
    }
    out
}

fn merge_set_3way<T>(
    base: &std::collections::HashSet<T>,
    db: &std::collections::HashSet<T>,
    ram: &std::collections::HashSet<T>,
) -> std::collections::HashSet<T>
where
    T: Eq + std::hash::Hash + Clone,
{
    if db == base {
        return ram.clone();
    }
    if ram == base {
        return db.clone();
    }
    let mut out = db.clone();
    for item in ram {
        if !base.contains(item) {
            out.insert(item.clone());
        }
    }
    for item in base {
        if !ram.contains(item) && db.contains(item) {
            out.remove(item);
        }
    }
    out
}

fn merge_pair_vec_3way<K, V>(
    base: &[(K, V)],
    db: &[(K, V)],
    ram: &[(K, V)],
) -> Vec<(K, V)>
where
    K: Eq + Ord + std::hash::Hash + Clone,
    V: PartialEq + Clone,
{
    let base_map: HashMap<K, V> = base.iter().cloned().collect();
    let db_map: HashMap<K, V> = db.iter().cloned().collect();
    let ram_map: HashMap<K, V> = ram.iter().cloned().collect();
    let mut out: Vec<(K, V)> = merge_map_3way(&base_map, &db_map, &ram_map)
        .into_iter()
        .collect();
    out.sort_by(|(a, _), (b, _)| a.cmp(b));
    out
}

fn merge_monotonic_u64_map_3way(
    base: &HashMap<i64, u64>,
    db: &HashMap<i64, u64>,
    ram: &HashMap<i64, u64>,
) -> HashMap<i64, u64> {
    let mut out = HashMap::new();
    for map in [base, db, ram] {
        for (&k, &v) in map {
            out.entry(k)
                .and_modify(|cur: &mut u64| {
                    if v > *cur {
                        *cur = v;
                    }
                })
                .or_insert(v);
        }
    }
    out
}

fn merge_self_destruct_map_by_gen_3way<V: PartialEq + Clone>(
    base_gen: &HashMap<i64, u64>,
    db_gen: &HashMap<i64, u64>,
    ram_gen: &HashMap<i64, u64>,
    base: &HashMap<i64, V>,
    db: &HashMap<i64, V>,
    ram: &HashMap<i64, V>,
) -> HashMap<i64, V> {
    let mut out = merge_map_3way(base, db, ram);
    let mut keys: std::collections::HashSet<i64> = db_gen.keys().copied().collect();
    keys.extend(ram_gen.keys().copied());
    keys.extend(base_gen.keys().copied());
    for k in keys {
        let dg = db_gen.get(&k).copied().unwrap_or(0);
        let rg = ram_gen.get(&k).copied().unwrap_or(0);
        if dg > rg {
            match db.get(&k) {
                Some(v) => {
                    out.insert(k, v.clone());
                }
                None => {
                    out.remove(&k);
                }
            }
        } else if rg > dg {
            match ram.get(&k) {
                Some(v) => {
                    out.insert(k, v.clone());
                }
                None => {
                    out.remove(&k);
                }
            }
        }
    }
    out
}

fn merge_extended_payload_3way(
    base: &PersistedCombatExtendedPayload,
    db: &PersistedCombatExtendedPayload,
    ram: &PersistedCombatExtendedPayload,
) -> PersistedCombatExtendedPayload {
    let self_destruct_generations = merge_monotonic_u64_map_3way(
        &base.self_destruct_generations,
        &db.self_destruct_generations,
        &ram.self_destruct_generations,
    );
    let self_destruct_countdowns = merge_self_destruct_map_by_gen_3way(
        &base.self_destruct_generations,
        &db.self_destruct_generations,
        &ram.self_destruct_generations,
        &base.self_destruct_countdowns,
        &db.self_destruct_countdowns,
        &ram.self_destruct_countdowns,
    );
    let self_destruct_sim_remaining_secs = merge_self_destruct_map_by_gen_3way(
        &base.self_destruct_generations,
        &db.self_destruct_generations,
        &ram.self_destruct_generations,
        &base.self_destruct_sim_remaining_secs,
        &db.self_destruct_sim_remaining_secs,
        &ram.self_destruct_sim_remaining_secs,
    );
    let (entropic_spools, in_flight_missiles, active_breacher_dots) =
        db.legacy_weapon_effects_parts();
    PersistedCombatExtendedPayload {
        entropic_spools,
        in_flight_missiles,
        active_breacher_dots,
        self_destruct_countdowns,
        self_destruct_generations,
        sentry_gun_aggression: merge_pair_vec_3way(&base.sentry_gun_aggression, &db.sentry_gun_aggression, &ram.sentry_gun_aggression),
        npc_entities: merge_map_3way(&base.npc_entities, &db.npc_entities, &ram.npc_entities),
        encounter_waves: merge_map_3way(&base.encounter_waves, &db.encounter_waves, &ram.encounter_waves),
        behavior_debugging_active: merge_set_3way(&base.behavior_debugging_active, &db.behavior_debugging_active, &ram.behavior_debugging_active),
        destroyed_npc_cache: merge_map_3way(&base.destroyed_npc_cache, &db.destroyed_npc_cache, &ram.destroyed_npc_cache),
        npc_scrambled_ships: merge_map_3way(&base.npc_scrambled_ships, &db.npc_scrambled_ships, &ram.npc_scrambled_ships),
        self_destruct_sim_remaining_secs,
        ..Default::default()
    }
}

fn merge_persisted_3way(
    base: &eve_db::PersistedCombatCrimewatchState,
    db: &eve_db::PersistedCombatCrimewatchState,
    ram: &eve_db::PersistedCombatCrimewatchState,
) -> eve_db::PersistedCombatCrimewatchState {
    let extended_runtime_json = if db.extended_runtime_json == base.extended_runtime_json {
        ram.extended_runtime_json.clone()
    } else if ram.extended_runtime_json == base.extended_runtime_json {
        db.extended_runtime_json.clone()
    } else {
        let parse_ext = |s: &str| -> PersistedCombatExtendedPayload {
            if s.is_empty() {
                PersistedCombatExtendedPayload::default()
            } else {
                serde_json::from_str(s).unwrap_or_default()
            }
        };
        let merged_ext = merge_extended_payload_3way(
            &parse_ext(&base.extended_runtime_json),
            &parse_ext(&db.extended_runtime_json),
            &parse_ext(&ram.extended_runtime_json),
        );
        if merged_ext == PersistedCombatExtendedPayload::default() {
            String::new()
        } else {
            serde_json::to_string(&merged_ext).unwrap_or_default()
        }
    };

    eve_db::PersistedCombatCrimewatchState {
        sec_status_transactions: db.sec_status_transactions.clone(),
        safety_levels: db.safety_levels.clone(),
        drone_settings: db.drone_settings.clone(),
        limited_engagements: db.limited_engagements.clone(),
        npc_timers: db.npc_timers.clone(),
        crimewatch_timer_states: db.crimewatch_timer_states.clone(),
        crimewatch_timer_triggered_at: db.crimewatch_timer_triggered_at.clone(),
        npc_sec_gain_intervals: db.npc_sec_gain_intervals.clone(),
        disapproval_flags: db.disapproval_flags.clone(),
        duel_challenges: db.duel_challenges.clone(),
        corp_aggression_settings: db.corp_aggression_settings.clone(),
        player_bounty_pool: db.player_bounty_pool.clone(),
        bounty_contributions: db.bounty_contributions.clone(),
        bounty_hunter_claimed: db.bounty_hunter_claimed.clone(),
        kill_right_expires_unix: db.kill_right_expires_unix.clone(),
        kill_right_restricted_to: db.kill_right_restricted_to.clone(),
        detailed_killmails: db.detailed_killmails.clone(),
        pending_bounty_ticks: db.pending_bounty_ticks.clone(),
        bounty_tick_next_flush_unix: db.bounty_tick_next_flush_unix.clone(),
        pending_bounty_tick_started_unix: db.pending_bounty_tick_started_unix.clone(),
        modified_system_securities: db.modified_system_securities.clone(),
        ess_reserve_unlocked_until: db.ess_reserve_unlocked_until.clone(),
        ess_reserve_bank_thefts: db.ess_reserve_bank_thefts.clone(),
        ess_main_bank_thefts: db.ess_main_bank_thefts.clone(),
        tsb_self_penalty_until: db.tsb_self_penalty_until.clone(),
        lance_caster_lock_until: db.lance_caster_lock_until.clone(),
        lance_victim_debuff_until: db.lance_victim_debuff_until.clone(),
        aggression_assist_log: db.aggression_assist_log.clone(),
        clone_soldier_cooldown_until: db.clone_soldier_cooldown_until.clone(),
        bounty_credited_balls: db.bounty_credited_balls.clone(),
        ci_sentry_deployed_systems: db.ci_sentry_deployed_systems.clone(),
        container_lifetimes: db.container_lifetimes.clone(),
        authorized_shipping_storage: db.authorized_shipping_storage.clone(),
        recently_destroyed_item_ids: db.recently_destroyed_item_ids.clone(),
        extended_runtime_json,
    }
}

/// Rehydrates [`CombatRuntimeState`] from `ctx.db` whenever `combat_crimewatch_state` changed
/// (e.g. on startup, database reload, or snapshot replacement) (`#592`, `#1238`).
pub fn sync_combat_runtime_from_db(ctx: &ServerContext) {
    let combat_epoch = ctx.db.combat_state_epoch();
    let runtime_epoch = ctx.db.combat_runtime_epoch();
    {
        let guard_read = ctx
            .combat_ephemeral
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if guard_read.is_synced_with_db(combat_epoch, runtime_epoch) {
            return;
        }
    }
    rehydrate_combat_runtime_with_mode(ctx, false);
}

/// Initializes a fresh [`CombatRuntimeState`] aligned atomically with `db`'s current epochs (`#1238`).
pub fn init_combat_runtime_state(db: &eve_db::WorldRepository) -> CombatRuntimeState {
    loop {
        let cw_before = db.combat_state_epoch();
        let rt_before = db.combat_runtime_epoch();
        let persisted_arc = db.with_snapshot(|snap| {
            std::sync::Arc::clone(snap.combat_crimewatch_state.as_arc())
        });
        if db.combat_state_epoch() == cw_before && db.combat_runtime_epoch() == rt_before {
            let mut rt = CombatRuntimeState::default();
            rt.sync_from_persisted(&persisted_arc);
            rt.mark_synced_arc(&persisted_arc, cw_before, rt_before);
            return rt;
        }
    }
}

/// Unconditionally rehydrates [`CombatRuntimeState`] from the currently published `ctx.db` snapshot.
pub fn rehydrate_combat_runtime_from_db_forced(ctx: &ServerContext) {
    rehydrate_combat_runtime_with_mode(ctx, true);
}

fn rehydrate_combat_runtime_with_mode(ctx: &ServerContext, force_full: bool) {
    rehydrate_combat_runtime_with_hook(ctx, force_full, || {});
}

pub(super) fn rehydrate_combat_runtime_with_hook(
    ctx: &ServerContext,
    force_full: bool,
    after_snapshot_hook: impl FnMut(),
) {
    rehydrate_combat_runtime_locks_with_hook(&ctx.db, &*ctx.combat_ephemeral, force_full, after_snapshot_hook);
}

pub(crate) fn rehydrate_combat_runtime_locks_with_hook(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    force_full: bool,
    mut after_snapshot_hook: impl FnMut(),
) {
    loop {
        let cw_before = db.combat_state_epoch();
        let rt_before = db.combat_runtime_epoch();
        let persisted_arc = db.with_snapshot(|s| std::sync::Arc::clone(s.combat_crimewatch_state.as_arc()));
        after_snapshot_hook();
        if db.combat_state_epoch() != cw_before || db.combat_runtime_epoch() != rt_before {
            continue;
        }
        let prune_snap = {
            let mut guard = combat_ephemeral.write().unwrap_or_else(|e| e.into_inner());
            if db.combat_state_epoch() != cw_before || db.combat_runtime_epoch() != rt_before {
                continue;
            }
            if force_full || !guard.is_synced_with_db(cw_before, rt_before) {
                guard.reconcile_with_db_persisted(&persisted_arc, cw_before, rt_before, force_full);
                Some(crate::combat::npc_ai_weapons_loot::capture_wrt_prune(&guard.extended_npc_weapon_runtime, &guard.npc_entities))
            } else { None }
        };
        if let Some(snap) = prune_snap { crate::combat::npc_ai_weapons_loot::prune_wrt_snap(snap); }
        break;
    }
}

/// Persists the current in-memory [`CombatRuntimeState`] mirror into `ctx.db` (`#592`).
pub fn flush_combat_runtime_to_db(ctx: &ServerContext) {
    flush_combat_runtime_to_db_with_hooks(ctx, || {}, || {});
}

pub(super) fn flush_combat_runtime_to_db_with_hooks(
    ctx: &ServerContext,
    after_read_hook: impl FnMut(),
    before_stamp_hook: impl FnMut(),
) {
    flush_combat_runtime_to_db_locks_with_hooks(
        &ctx.db,
        &*ctx.combat_ephemeral,
        after_read_hook,
        before_stamp_hook,
    );
}

pub(crate) fn flush_combat_runtime_to_db_locks_with_hooks(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    mut after_read_hook: impl FnMut(),
    mut before_stamp_hook: impl FnMut(),
) {
    let mut read_hook_ran = false;
    let mut fast_clean = None;
    loop {
        let cw_before = db.combat_state_epoch();
        let rt_before = db.combat_runtime_epoch();
        let clean_base = {
            let guard = combat_ephemeral
                .read()
                .unwrap_or_else(|e| e.into_inner());
            if guard.is_synced_with_db(cw_before, rt_before) {
                guard
                    .synced_baseline
                    .as_ref()
                    .filter(|b| guard.to_persisted_preserving(b) == ***b)
                    .map(std::sync::Arc::clone)
            } else {
                None
            }
        };
        let Some(base_arc) = clean_base else {
            break;
        };
        let db_matches = db.with_snapshot(|s| {
            std::sync::Arc::ptr_eq(s.combat_crimewatch_state.as_arc(), &base_arc)
                || *s.combat_crimewatch_state == *base_arc
        });
        read_hook_ran = true;
        after_read_hook();
        if db.combat_state_epoch() != cw_before || db.combat_runtime_epoch() != rt_before {
            break;
        }
        if db_matches {
            fast_clean = Some((cw_before, rt_before));
            break;
        }
        break;
    }
    if let Some((cw_expected, rt_expected)) = fast_clean {
        before_stamp_hook();
        if db.combat_state_epoch() == cw_expected && db.combat_runtime_epoch() == rt_expected {
            return;
        }
        rehydrate_combat_runtime_locks_with_hook(db, combat_ephemeral, false, || {});
        return;
    }
    if !read_hook_ran {
        after_read_hook();
    }

    let (staged_next, target_cw, target_rt, pre_db, pre_ram_p) = db.with_mut_snapshot(|s| {
        let pre_cw = db.combat_state_epoch();
        let pre_rt = db.combat_runtime_epoch();
        let mut guard_copy = {
            let guard = combat_ephemeral
                .write()
                .unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let pre_db = std::sync::Arc::clone(s.combat_crimewatch_state.as_arc());
        let pre_ram_p = guard_copy.to_persisted_preserving(&pre_db);
        guard_copy.reconcile_with_db_persisted(
            &pre_db,
            pre_cw,
            pre_rt,
            false,
        );
        let next_p = guard_copy.to_persisted_preserving(s.combat_crimewatch_state.as_arc());
        let changed = *pre_db != next_p;
        let (target_cw, target_rt, next_arc) = if changed {
            let arc = std::sync::Arc::new(next_p);
            s.combat_crimewatch_state = eve_db::CowCell::from_arc(std::sync::Arc::clone(&arc));
            (pre_cw.wrapping_add(1), pre_rt.wrapping_add(1), arc)
        } else {
            (
                pre_cw,
                pre_rt,
                std::sync::Arc::clone(s.combat_crimewatch_state.as_arc()),
            )
        };
        guard_copy.mark_synced_arc(&next_arc, target_cw, target_rt);
        (guard_copy, target_cw, target_rt, pre_db, pre_ram_p)
    });

    before_stamp_hook();
    if db.combat_state_epoch() == target_cw && db.combat_runtime_epoch() == target_rt {
        let mut guard = combat_ephemeral
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if db.combat_state_epoch() == target_cw
            && db.combat_runtime_epoch() == target_rt
            && guard.to_persisted_preserving(&pre_db) == pre_ram_p
        {
            *guard = staged_next;
            return;
        }
    }
    rehydrate_combat_runtime_locks_with_hook(db, combat_ephemeral, false, || {});
}

pub fn with_combat_runtime<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&CombatRuntimeState) -> R,
) -> R {
    with_combat_runtime_with_locks(&ctx.db, &*ctx.combat_ephemeral, f)
}

pub fn with_combat_runtime_with_locks<R>(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    f: impl FnOnce(&CombatRuntimeState) -> R,
) -> R {
    let combat_epoch = db.combat_state_epoch();
    let runtime_epoch = db.combat_runtime_epoch();
    {
        let guard = combat_ephemeral
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if guard.is_synced_with_db(combat_epoch, runtime_epoch) {
            return f(&guard);
        }
    }
    rehydrate_combat_runtime_locks_with_hook(db, combat_ephemeral, false, || {});
    let guard = combat_ephemeral
        .read()
        .unwrap_or_else(|e| e.into_inner());
    f(&guard)
}

/// Mutates persisted combat crimewatch state directly inside an open DB snapshot transaction
/// (`#1238` EP-12), keeping `ctx.combat_ephemeral` untouched until post-commit rehydration so
/// aborted or rolled-back transactions never leak partial mutations into runtime memory.
pub fn with_mut_combat_runtime_in_snap<R>(
    snap: &mut eve_db::WorldStateSnapshot,
    f: impl FnOnce(&mut CombatRuntimeState) -> R,
) -> R {
    let mut rt = CombatRuntimeState::default();
    rt.sync_from_persisted(&snap.combat_crimewatch_state);
    let out = f(&mut rt);
    rt.apply_runtime_fields_to_persisted(snap.combat_crimewatch_state.as_inner_mut());
    out
}

pub fn with_mut_combat_runtime<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut CombatRuntimeState) -> R,
) -> R {
    with_mut_combat_runtime_with_locks(&ctx.db, &*ctx.combat_ephemeral, f)
}

pub fn with_mut_combat_runtime_with_locks<R>(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    f: impl FnOnce(&mut CombatRuntimeState) -> R,
) -> R {
    with_mut_combat_runtime_tx_locks(db, combat_ephemeral, |_, rt| f(rt))
}

pub fn with_mut_combat_runtime_tx_locks<R>(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    f: impl FnOnce(&mut eve_db::WorldStateSnapshot, &mut CombatRuntimeState) -> R,
) -> R {
    let (out, staged_next, expected_rt, pre_db, pre_ram_p) = db.with_mut_snapshot(|s| {
        let pre_cw = db.combat_state_epoch();
        let pre_rt = db.combat_runtime_epoch();
        let mut guard_copy = {
            let guard = combat_ephemeral.write().unwrap_or_else(|e| e.into_inner());
            guard.clone()
        };
        let pre_db = std::sync::Arc::clone(s.combat_crimewatch_state.as_arc());
        let pre_ram_p = guard_copy.to_persisted_preserving(&pre_db);
        guard_copy.reconcile_with_db_persisted(&pre_db, pre_cw, pre_rt, false);
        let out = f(s, &mut guard_copy);
        let persisted = guard_copy.to_persisted_preserving(s.combat_crimewatch_state.as_arc());
        let rt_changed_db = *s.combat_crimewatch_state != persisted;
        let db_cw_changed = *pre_db != persisted;
        let expected_cw = if db_cw_changed { pre_cw.wrapping_add(1) } else { pre_cw };
        let (expected_rt, next_arc) = if db_cw_changed {
            if rt_changed_db {
                let arc = std::sync::Arc::new(persisted);
                s.combat_crimewatch_state = eve_db::CowCell::from_arc(std::sync::Arc::clone(&arc));
                (pre_rt.wrapping_add(1), arc)
            } else {
                (pre_rt.wrapping_add(1), std::sync::Arc::clone(s.combat_crimewatch_state.as_arc()))
            }
        } else {
            (pre_rt, std::sync::Arc::clone(s.combat_crimewatch_state.as_arc()))
        };
        guard_copy.mark_synced_arc(&next_arc, expected_cw, expected_rt);
        (out, guard_copy, expected_rt, pre_db, pre_ram_p)
    });
    if db.combat_runtime_epoch() == expected_rt {
        let maybe_prune = {
            let mut guard = combat_ephemeral.write().unwrap_or_else(|e| e.into_inner());
            if db.combat_runtime_epoch() == expected_rt
                && guard.to_persisted_preserving(&pre_db) == pre_ram_p
            {
                let mut next = staged_next;
                next.synced_db_epoch = db.combat_state_epoch();
                let snap = crate::combat::npc_ai_weapons_loot::capture_wrt_prune_if_changed(guard.synced_db_epoch == 0, &guard.npc_entities, &next.npc_entities, &next.extended_npc_weapon_runtime);
                *guard = next;
                Some(snap)
            } else { None }
        };
        if let Some(snap_opt) = maybe_prune {
            if let Some(snap) = snap_opt { crate::combat::npc_ai_weapons_loot::prune_wrt_snap(snap); }
            return out;
        }
    }
    rehydrate_combat_runtime_locks_with_hook(db, combat_ephemeral, false, || {});
    out
}

pub fn with_combat_ephemeral<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&CombatRuntimeState) -> R,
) -> R {
    with_combat_runtime(ctx, f)
}

pub fn with_mut_combat_ephemeral<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut CombatRuntimeState) -> R,
) -> R {
    with_mut_combat_runtime(ctx, f)
}

// System-keyed facade over ExtendedNpcEntity storage (temporarily backed by
// CombatRuntimeState::npc_entities until G3s-3b flips ownership into SystemActorState).
//
// Lock-ordering invariant (`#1541`): NEVER call any `*_extended_npc*` facade helper from
// inside an already-open `with_combat_runtime` or `with_mut_combat_runtime` closure; doing so
// would re-acquire `combat_ephemeral`'s `RwLock` and deadlock.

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
    let entity = scope_extended_npc_to_system(entity, solar_system_id);
    with_mut_combat_runtime(ctx, |rt| {
        rt.npc_entities.insert(entity.ball_id, entity);
    });
}

/// Inserts or replaces a batch of [`ExtendedNpcEntity`] records scoped to `solar_system_id`.
pub fn insert_extended_npcs(
    ctx: &ServerContext,
    solar_system_id: u32,
    entities: impl IntoIterator<Item = ExtendedNpcEntity>,
) {
    insert_extended_npcs_with_locks(&ctx.db, &*ctx.combat_ephemeral, solar_system_id, entities);
}

/// Lock-explicit counterpart to [`insert_extended_npcs`] for callers operating outside `&ServerContext`.
pub(crate) fn insert_extended_npcs_with_locks(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    entities: impl IntoIterator<Item = ExtendedNpcEntity>,
) {
    let mut iter = entities.into_iter().peekable();
    if iter.peek().is_none() {
        return;
    }
    with_mut_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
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
    remove_extended_npc_with_locks(&ctx.db, &*ctx.combat_ephemeral, solar_system_id, ball_id)
}

/// Lock-explicit counterpart to [`remove_extended_npc`] for callers operating outside `&ServerContext`.
pub(crate) fn remove_extended_npc_with_locks(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    with_mut_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
        if rt
            .npc_entities
            .get(&ball_id)
            .is_some_and(|e| e.solar_system_id == solar_system_id)
        {
            rt.npc_entities.remove(&ball_id)
        } else {
            None
        }
    })
}

/// Removes all [`ExtendedNpcEntity`] records matching `ball_ids` in `solar_system_id`.
pub fn remove_extended_npcs(ctx: &ServerContext, solar_system_id: u32, ball_ids: &[i64]) {
    remove_extended_npcs_with_locks(&ctx.db, &*ctx.combat_ephemeral, solar_system_id, ball_ids);
}

/// Lock-explicit counterpart to [`remove_extended_npcs`] for callers operating outside `&ServerContext`.
pub(crate) fn remove_extended_npcs_with_locks(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    ball_ids: &[i64],
) {
    if ball_ids.is_empty() {
        return;
    }
    with_mut_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
        for bid in ball_ids {
            if rt
                .npc_entities
                .get(bid)
                .is_some_and(|e| e.solar_system_id == solar_system_id)
            {
                rt.npc_entities.remove(bid);
            }
        }
    });
}

/// Returns a cloned [`ExtendedNpcEntity`] for `ball_id` in `solar_system_id`, if present.
pub fn get_extended_npc(
    ctx: &ServerContext,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    get_extended_npc_with_locks(&ctx.db, &*ctx.combat_ephemeral, solar_system_id, ball_id)
}

/// Lock-explicit counterpart to [`get_extended_npc`] for callers operating outside `&ServerContext`.
pub(crate) fn get_extended_npc_with_locks(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    with_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
        rt.npc_entities
            .get(&ball_id)
            .filter(|e| e.solar_system_id == solar_system_id)
            .cloned()
    })
}

/// Returns `true` when an [`ExtendedNpcEntity`] exists for `ball_id` in `solar_system_id`.
pub fn has_extended_npc(ctx: &ServerContext, solar_system_id: u32, ball_id: i64) -> bool {
    with_combat_runtime(ctx, |rt| {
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
    extended_npcs_in_system_with_locks(&ctx.db, &*ctx.combat_ephemeral, solar_system_id)
}

/// Lock-explicit counterpart to [`extended_npcs_in_system`] for callers operating outside `&ServerContext`.
pub(crate) fn extended_npcs_in_system_with_locks(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
) -> Vec<ExtendedNpcEntity> {
    with_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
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
    with_mut_combat_runtime(ctx, |rt| {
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
    mut keep: impl FnMut(&i64, &mut ExtendedNpcEntity) -> bool,
) {
    with_mut_combat_runtime(ctx, |rt| {
        rt.npc_entities.retain(|bid, npc| {
            if npc.solar_system_id != solar_system_id {
                return true;
            }
            keep(bid, npc)
        });
    });
}

/// Mutates all [`ExtendedNpcEntity`] records belonging to `solar_system_id` in place.
pub fn mutate_extended_npcs_in_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    mut f: impl FnMut(&mut ExtendedNpcEntity),
) {
    with_mut_combat_runtime(ctx, |rt| {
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
    with_mut_combat_runtime(ctx, |rt| {
        for dead_id in removed_ids {
            if rt
                .npc_entities
                .get(dead_id)
                .is_some_and(|e| e.solar_system_id == solar_system_id)
            {
                rt.npc_entities.remove(dead_id);
            }
        }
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
    with_combat_runtime(ctx, |rt| rt.npc_entities.values().cloned().collect())
}

/// Cluster-wide list of all tracked [`ExtendedNpcEntity`] ball IDs.
pub fn extended_npc_ball_ids(ctx: &ServerContext) -> Vec<i64> {
    with_combat_runtime(ctx, |rt| rt.npc_entities.keys().copied().collect())
}

/// Total number of tracked [`ExtendedNpcEntity`] records across all solar systems.
pub fn extended_npc_count(ctx: &ServerContext) -> usize {
    with_combat_runtime(ctx, |rt| rt.npc_entities.len())
}

/// Returns a cloned [`ExtendedNpcEntity`] for `ball_id` across any solar system (when `solar_system_id` is unavailable).
pub fn get_extended_npc_any_system(ctx: &ServerContext, ball_id: i64) -> Option<ExtendedNpcEntity> {
    with_combat_runtime(ctx, |rt| rt.npc_entities.get(&ball_id).cloned())
}

/// Returns `true` when an [`ExtendedNpcEntity`] exists for `ball_id` in any solar system.
pub fn has_extended_npc_any_system(ctx: &ServerContext, ball_id: i64) -> bool {
    with_combat_runtime(ctx, |rt| rt.npc_entities.contains_key(&ball_id))
}

/// Removes and returns the [`ExtendedNpcEntity`] for `ball_id` across any solar system, if present.
pub fn remove_extended_npc_any_system(
    ctx: &ServerContext,
    ball_id: i64,
) -> Option<ExtendedNpcEntity> {
    with_mut_combat_runtime(ctx, |rt| rt.npc_entities.remove(&ball_id))
}

/// Mutates the [`ExtendedNpcEntity`] for `ball_id` across any solar system in place if present.
pub fn mutate_extended_npc_any_system<R>(
    ctx: &ServerContext,
    ball_id: i64,
    f: impl FnOnce(&mut ExtendedNpcEntity) -> R,
) -> Option<R> {
    with_mut_combat_runtime(ctx, |rt| rt.npc_entities.get_mut(&ball_id).map(f))
}

/// Clears all tracked [`ExtendedNpcEntity`] records across all solar systems (test/testkit only).
#[cfg(any(test, feature = "testkit"))]
pub fn clear_all_extended_npcs(ctx: &ServerContext) {
    with_mut_combat_runtime(ctx, |rt| {
        rt.npc_entities.clear();
    });
}

/// Syncs `combat_ephemeral` with persisted DB state (`0` DB writes) and applies in-memory
/// insert-if-absent / removal mutations scoped to `solar_system_id` (`#1541`, `#1542`).
pub(crate) fn sync_and_update_extended_npcs_no_db_write(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    inserts: impl IntoIterator<Item = ExtendedNpcEntity>,
    removals: &[i64],
) {
    rehydrate_combat_runtime_locks_with_hook(db, combat_ephemeral, false, || {});
    let mut iter = inserts.into_iter().peekable();
    if iter.peek().is_none() && removals.is_empty() {
        return;
    }
    let mut rt = combat_ephemeral.write().unwrap_or_else(|e| e.into_inner());
    for ent in iter {
        let ent = scope_extended_npc_to_system(ent, solar_system_id);
        rt.npc_entities.entry(ent.ball_id).or_insert(ent);
    }
    for bid in removals {
        if rt
            .npc_entities
            .get(bid)
            .is_some_and(|e| e.solar_system_id == solar_system_id)
        {
            rt.npc_entities.remove(bid);
        }
    }
}

/// Decodes persisted [`ExtendedNpcEntity`] records for `solar_system_id` from `snap`.
pub(crate) fn persisted_extended_npcs_in_system_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    solar_system_id: u32,
) -> Vec<ExtendedNpcEntity> {
    let mut persisted = CombatRuntimeState::default();
    persisted.sync_from_persisted(&snap.combat_crimewatch_state);
    persisted
        .npc_entities
        .into_values()
        .filter(|e| e.solar_system_id == solar_system_id)
        .collect()
}

/// Removes persisted [`ExtendedNpcEntity`] entries matching `ball_ids` in `solar_system_id`
/// directly inside an open DB snapshot transaction (`#1541`).
pub(crate) fn remove_extended_npcs_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    solar_system_id: u32,
    ball_ids: &[i64],
) {
    if ball_ids.is_empty() {
        return;
    }
    with_mut_combat_runtime_in_snap(snap, |rt| {
        for bid in ball_ids {
            if rt
                .npc_entities
                .get(bid)
                .is_some_and(|e| e.solar_system_id == solar_system_id)
            {
                rt.npc_entities.remove(bid);
            }
        }
    });
}

/// Read-only presence check against `combat_ephemeral` without rehydrating (`#1541`).
pub(crate) fn needs_extended_npc_sync_no_rehydrate(
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    expected_present: &[i64],
    expected_absent: &[i64],
) -> bool {
    let rt = combat_ephemeral.read().unwrap_or_else(|e| e.into_inner());
    let has = |bid: &i64| {
        rt.npc_entities
            .get(bid)
            .is_some_and(|e| e.solar_system_id == solar_system_id)
    };
    expected_present.iter().any(|bid| !has(bid)) || expected_absent.iter().any(has)
}

/// System-scoped view over extended NPC entries during an atomic DB+runtime transaction (`#1541`).
pub(crate) struct SystemExtendedNpcsTx<'a> {
    solar_system_id: u32,
    npc_entities: &'a mut HashMap<i64, ExtendedNpcEntity>,
}

impl SystemExtendedNpcsTx<'_> {
    pub(crate) fn contains(&self, ball_id: i64) -> bool {
        self.npc_entities
            .get(&ball_id)
            .is_some_and(|e| e.solar_system_id == self.solar_system_id)
    }

    pub(crate) fn remove(&mut self, ball_id: i64) -> Option<ExtendedNpcEntity> {
        if self
            .npc_entities
            .get(&ball_id)
            .is_some_and(|e| e.solar_system_id == self.solar_system_id)
        {
            self.npc_entities.remove(&ball_id)
        } else {
            None
        }
    }

    pub(crate) fn insert_if_absent(&mut self, entity: ExtendedNpcEntity) {
        let entity = scope_extended_npc_to_system(entity, self.solar_system_id);
        self.npc_entities.entry(entity.ball_id).or_insert(entity);
    }
}

/// Executes `f` atomically against an open DB snapshot transaction and system-scoped extended NPCs.
pub(crate) fn with_mut_extended_npcs_tx_locks<R>(
    db: &eve_db::WorldRepository,
    combat_ephemeral: &dyn eve_db::lock_rank::AnyRwLock<CombatRuntimeState>,
    solar_system_id: u32,
    f: impl FnOnce(&mut eve_db::WorldStateSnapshot, &mut SystemExtendedNpcsTx<'_>) -> R,
) -> R {
    with_mut_combat_runtime_tx_locks(db, combat_ephemeral, |snap, rt| {
        let mut tx = SystemExtendedNpcsTx {
            solar_system_id,
            npc_entities: &mut rt.npc_entities,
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
/// peaking at ~25% shield capacity per EVE's non-linear recharge differential equation,
/// and emits `OnDamageStateChange`.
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
            if in_combat_space {
                if let Some(scene) = ctx.ballpark_scene_for_char(cid, solar_system_id) {
                    crate::services::notify_emitters_combat_ess_progression::emit_damage_state_change_in_scene(
                        ctx,
                        cid,
                        ball_id,
                        shield_ratio,
                        armor_ratio,
                        hull_ratio,
                        scene,
                    );
                }
                if hit_piloted_ship {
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
    fn extended_npc_facade_no_db_write_tx_locks_and_snap_helpers() {
        let (ctx, _session, _char_id, _ship_id, sys_a) = make_fighter_ctx_and_session();
        let sys_b = sys_a + 1;

        let mut live_a = sample_npc(301, sys_a, 17_001);
        live_a.target_id = Some(777);
        insert_extended_npc(&ctx, sys_a, live_a);
        insert_extended_npc(&ctx, sys_b, sample_npc(302, sys_b, 17_002));

        let commits_before = ctx.db.tx_commit_count();
        sync_and_update_extended_npcs_no_db_write(
            &ctx.db,
            ctx.combat_ephemeral.as_ref(),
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

        assert!(!needs_extended_npc_sync_no_rehydrate(
            ctx.combat_ephemeral.as_ref(),
            sys_a,
            &[301, 303],
            &[302],
        ));
        assert!(needs_extended_npc_sync_no_rehydrate(
            ctx.combat_ephemeral.as_ref(),
            sys_a,
            &[301, 304],
            &[],
        ));

        with_mut_extended_npcs_tx_locks(&ctx.db, ctx.combat_ephemeral.as_ref(), sys_a, |_, tx| {
            assert!(tx.contains(301));
            assert!(!tx.contains(302));
            assert_eq!(tx.remove(302), None);
            assert!(tx.remove(303).is_some());
            tx.insert_if_absent(sample_npc(304, sys_a, 17_004));
        });
        assert!(!has_extended_npc(&ctx, sys_a, 303));
        assert!(has_extended_npc(&ctx, sys_a, 304));
        assert!(has_extended_npc(&ctx, sys_b, 302));

        let snap_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
            persisted_extended_npcs_in_system_in_snap(snap, sys_a)
                .into_iter()
                .map(|e| e.ball_id)
                .collect()
        });
        assert!(snap_ids.contains(&301) && snap_ids.contains(&304));
        assert!(!snap_ids.contains(&302));

        ctx.db.with_mut_snapshot(|snap| {
            remove_extended_npcs_in_snap(snap, sys_a, &[301, 302]);
        });
        let snap_after: Vec<i64> = ctx.db.with_snapshot(|snap| {
            persisted_extended_npcs_in_system_in_snap(snap, sys_a)
                .into_iter()
                .map(|e| e.ball_id)
                .collect()
        });
        assert!(!snap_after.contains(&301));
        assert!(snap_after.contains(&304));
        assert!(has_extended_npc(&ctx, sys_b, 302));
    }

    #[test]
    fn extended_npc_facade_locks_batch_ai_step_and_any_system_helpers() {
        let (ctx, _session, _char_id, _ship_id, sys_a) = make_fighter_ctx_and_session();
        let sys_b = sys_a + 1;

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
            remove_extended_npc_with_locks(&ctx.db, ctx.combat_ephemeral.as_ref(), sys_b, 401),
            None
        );
        assert!(has_extended_npc(&ctx, sys_a, 401));
        let removed_401 =
            remove_extended_npc_with_locks(&ctx.db, ctx.combat_ephemeral.as_ref(), sys_a, 401)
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

