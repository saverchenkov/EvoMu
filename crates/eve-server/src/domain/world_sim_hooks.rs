//! Downward world-simulation hook contract owned by `domain` (`platform` layer, `#1682`).
//!
//! Defines [`WorldSimDomainHooks`] plus plain POD request/outcome types so `domain` operations
//! (`combat_ops`, `transitions`) delegate into `world-sim` (`combat`, `sp6_lifecycle`, and
//! `services/*`) through dependency inversion without any upward module edges or process globals.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::system_actor::SystemHandle;
use eve_db::WorldStateSnapshot;
use eve_destiny::CombatState;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// Plain POD snapshot of unified ship HP/damage across ballpark, SP6, and item attributes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnifiedShipDamageSnapshot {
    pub max_shield: f64,
    pub shield_hp: f64,
    pub shield_damage: f64,
    pub max_armor: f64,
    pub armor_damage: f64,
    pub max_hull: f64,
    pub hull_damage: f64,
}

/// Request arguments for executing the canonical ship death pipeline via [`WorldSimDomainHooks`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeathPipelineHookRequest {
    pub sys_id: u32,
    pub victim_char_id: i64,
    pub victim_ship_id: i64,
    pub attacker_char_id: i64,
    pub victim_pos: DVec3,
    pub rng_seed: u64,
}

/// Plain POD summary returned by [`WorldSimDomainHooks::execute_death_pipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeathPipelineHookOutcome {
    pub wreck_item_id: i64,
    pub killmail_id: i64,
    pub ejected_capsule_id: Option<i64>,
}

/// Plain POD summary returned by [`WorldSimDomainHooks::finalize_tracked_npc_destruction`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackedNpcDeathOutcome {
    pub bounty_isk: f64,
    pub wreck_id: i64,
    pub wreck_type_id: u32,
    pub wreck_pos: DVec3,
    pub killmail_id: i64,
}

/// Inversion port implemented by `world-sim` (`crate::combat::domain_hooks`) and attached to
/// [`SdeRegistry`] during [`ServerContext`] initialization.
pub trait WorldSimDomainHooks: Send + Sync {
    /// Clears persisted hull/armor/shield/capacitor damage state for `ship_id` in `snap`.
    fn clear_ship_combat_damage_in_snap(&self, snap: &mut WorldStateSnapshot, ship_id: i64);

    /// Applies active dbuffs and system-wide effects onto `attrs` for `ship_id`.
    fn apply_active_dbuffs_and_system_effects_to_ship_attrs(
        &self,
        ctx: &ServerContext,
        ship_id: i64,
        attrs: &mut HashMap<u16, f64>,
    );

    /// Reconciles live ballpark combat HP with persisted SP6 and item damage attributes.
    fn read_unified_ship_damage_state(
        &self,
        ctx: &ServerContext,
        snap: &WorldStateSnapshot,
        ship_id: i64,
        type_id: u32,
        fallback_maxes_hull_armor_shield: Option<(f64, f64, f64)>,
    ) -> UnifiedShipDamageSnapshot;

    /// Executes the canonical ship death pipeline (`wreck`, `killmail`, `capsule`, `loot`, `insurance`).
    fn execute_death_pipeline<'a>(
        &'a self,
        ctx: &'a ServerContext,
        req: DeathPipelineHookRequest,
    ) -> Pin<Box<dyn Future<Output = Result<DeathPipelineHookOutcome, String>> + Send + 'a>>;

    /// Dispatches FW/space entity destruction side effects for a destroyed non-player ball.
    fn on_space_entity_destroyed<'a>(
        &'a self,
        ctx: &'a ServerContext,
        sys_id: u32,
        killer_char_id: Option<i64>,
        target_ball_id: i64,
        target_type_id: u32,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

    /// Inserts an NPC wreck and its loot items into `snap`, returning the minted wreck item ID.
    #[allow(clippy::too_many_arguments)]
    fn spawn_npc_wreck_and_loot_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        solar_system_id: u32,
        owner_char_id: i64,
        pos: DVec3,
        now_unix: u64,
        wreck_type_id: u32,
        loot_entries: &[(u32, i32, bool)],
    ) -> i64;

    /// Removes a tracked NPC from `handle`'s spawn manager (recording clone soldier cooldowns) and
    /// finalizes its wreck/bounty/killmail side effects; returns `None` when not tracked.
    #[allow(clippy::too_many_arguments)]
    fn finalize_tracked_npc_destruction<'a>(
        &'a self,
        ctx: &'a ServerContext,
        handle: &'a SystemHandle,
        sys_id: u32,
        npc_id: i64,
        killer_char_id: i64,
        now_unix: u64,
        victim_pos: DVec3,
    ) -> Pin<Box<dyn Future<Output = Option<Result<TrackedNpcDeathOutcome, String>>> + Send + 'a>>;

    /// Records a character solar-system visit and timestamped jump event for starmap and ESI history.
    fn record_solar_system_jump(&self, ctx: &ServerContext, char_id: i64, dest_sys_id: u32);

    /// Marks `ship_id` as in-space in `solar_system_id` and advances `space_entry_epoch`.
    fn enter_space_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        ship_id: i64,
        solar_system_id: u32,
    ) -> u64;

    /// Records departing space state (`CombatState`, destination system, position) in `snap`.
    fn leave_space_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        ship_id: i64,
        cs: Option<&CombatState>,
        dest_in_space_system: Option<u32>,
        persist_position: Option<[f64; 3]>,
    ) -> u64;

    /// Aborts any active self-destruct countdown for `ship_id`.
    fn abort_self_destruct_for_ship(&self, ctx: &ServerContext, ship_id: i64) -> bool;

    /// Abandons active drones, fighters, and probes in `sys_id` without waking a cold system actor.
    fn abandon_drones_and_fighters_without_wake_sync(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        ship_id: i64,
        sys_id: u32,
    );

    /// Completes runtime cleanup for deactivated modules (AOE cycles, nanites, EWAR, godma notices).
    #[allow(clippy::too_many_arguments)]
    fn finish_deactivate_ship_modules_effects(
        &self,
        ctx: &ServerContext,
        char_id: i64,
        solar_system_id: Option<u32>,
        ship_id: i64,
        active_mods: Vec<i64>,
        cleared_overloads: bool,
        invalidate_cache: bool,
    );
}

#[derive(Clone)]
struct RegisteredWorldSimDomainHooks(Arc<dyn WorldSimDomainHooks>);

/// Attaches the [`WorldSimDomainHooks`] implementation onto `sde` (idempotent first-registration wins).
pub(crate) fn register_world_sim_domain_hooks(
    sde: &SdeRegistry,
    hooks: Arc<dyn WorldSimDomainHooks>,
) {
    sde.set_runtime_hook(RegisteredWorldSimDomainHooks(hooks));
}

/// Returns the [`WorldSimDomainHooks`] attached to `sde`, if registered.
pub(crate) fn try_world_sim_domain_hooks(
    sde: &SdeRegistry,
) -> Option<Arc<dyn WorldSimDomainHooks>> {
    sde.get_runtime_hook::<RegisteredWorldSimDomainHooks>()
        .map(|slot| Arc::clone(&slot.0))
}

/// Returns the [`WorldSimDomainHooks`] attached to `sde`, panicking if `ServerContext`
/// initialization has not registered them yet.
pub(crate) fn world_sim_domain_hooks(sde: &SdeRegistry) -> Arc<dyn WorldSimDomainHooks> {
    try_world_sim_domain_hooks(sde).expect(
        "WorldSimDomainHooks must be registered on SdeRegistry during ServerContext initialization",
    )
}
