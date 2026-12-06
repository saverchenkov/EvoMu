//! `system_actor` — Bounded Actor Mailbox and Subscription Handle for Solar System `Ballpark`s.

#![forbid(unsafe_code)]

mod celestials;
pub use celestials::*;
mod belts;
pub use belts::*;
mod cycles;
pub(crate) use cycles::*;
mod cycles_tackle;
#[cfg_attr(not(test), allow(unused_imports))]
pub(crate) use cycles_tackle::*;
mod disruptors;
pub(crate) use disruptors::*;
mod missiles;
pub(crate) use missiles::*;
pub(crate) mod post_unlock;
#[cfg(test)]
mod post_unlock_test_shims;
mod protection;
mod activation_ops;
mod ball_ops;
pub use ball_ops::*;
mod drones; pub use drones::*;
mod weapon_effects; pub use weapon_effects::*;
#[cfg(any(test, feature = "testkit"))]
mod test_seam;
mod fighters; pub use fighters::*;
mod fighters_persistence; pub(crate) use fighters_persistence::*;
mod module_cooldowns;
mod ewar_cooldowns;
pub use ewar_cooldowns::*;
#[cfg(test)]
pub(crate) use activation_ops::{
    apply_fit_projection_in_actor, apply_fit_projection_with_cycles_in_actor,
};
pub mod tidi_autoscaler;
pub use tidi_autoscaler::*;
pub mod lifecycle;
pub use lifecycle::{
    ClusterTickWakeReason, LifecycleTransitionRecord, SessionArrivalWakeReason,
    SystemActivationError, SystemContentMaintenanceContext, SystemContentProvider,
    SystemContentProviderMetadata, SystemContentSeedContext, SystemLifecycleState,
    SystemWakeReason,
};
mod lifecycle_sm;
pub mod actor_state_types;
pub(crate) mod deployables_actor_ops;
pub(crate) mod npc_actor_combat_ops;
pub(crate) mod npc_tactical_state_types;
pub(crate) mod space_hazard_actor_ops;
pub(crate) mod tactical_ballpark_helpers;
mod types;
pub use types::*;
mod commands;
pub use commands::*;
mod handle_cmds;
mod npc_runtime;
mod view;
pub use view::*;

pub(in crate::system_actor) use belts::{build_tick_broadcast, ensure_default_slim_meta};
pub(in crate::system_actor) use eve_db::lock_rank::{
    held_lock_ranks, AnyRwLock, RankedMutex, RankedRwLock, RANK_LEAF, RANK_SERVICE_STATE,
    RANK_SYSTEM_REGISTRY,
};
use eve_destiny::wire::{encode_set_state_payload_at, encode_set_state_update_at};
pub(in crate::system_actor) use eve_destiny::{Ball, BallId, Ballpark, DestinyEvent, SlimItemMeta};
pub(in crate::system_actor) use eve_proto::PyRep;
pub(in crate::system_actor) use eve_sde::{SdeRegistry, SolarSystemId};
pub(in crate::system_actor) use glam::DVec3;
pub(in crate::system_actor) use std::collections::{HashMap, HashSet};
pub(in crate::system_actor) use std::sync::Arc;
pub(in crate::system_actor) use tokio::sync::{broadcast, mpsc};

// parity: plan:P-7, plan:SP-1, plan:SP-2, plan:SP-4, plan:SP-5
// parity: feat:navigation.celestials-balls, feat:navigation.bubbles-grid
// parity: feat:navigation.destiny-updates, feat:serverops.server-tick
// parity: notify:DoDestinyUpdate
// parity: destiny:AddBalls2, destiny:RemoveBalls, destiny:RemoveBall, destiny:OnSlimItemChange

/// Bounded mailbox capacity per solar system actor.
pub const SYSTEM_MAILBOX_CAPACITY: usize = 256;

fn drain_observer_updates_in_actor(
    ballpark: &mut Ballpark,
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    observer_ball_id: BallId,
    min_stamp: Option<u32>,
    last_visible_stamp_actor: &std::sync::atomic::AtomicU64,
    last_fx_stamp_actor: &std::sync::atomic::AtomicU64,
    broadcast_seq_gate: &std::sync::Mutex<u64>,
) -> (u64, Vec<DestinyEvent>, PyRep, u64, bool) {
    let slim_changed = sync_player_slim_items(ballpark, db_opt);
    let events = ballpark.drain_observer_events(observer_ball_id);
    // `#1169`: `Ballpark::current_tick` increments exclusively inside `Ballpark::step` when `1.0 s`
    // of simulated physics is integrated — never inside `DrainObserverUpdates`.
    let tick_stamp = ballpark.current_tick as u32;
    let stamp = tick_stamp.max(min_stamp.unwrap_or(0));
    let fx_floor = last_visible_stamp_actor
        .load(std::sync::atomic::Ordering::Acquire)
        .max(last_fx_stamp_actor.load(std::sync::atomic::Ordering::Acquire))
        as u32;
    let pyrep = belts::encode_destiny_updates_with_fx_floor(
        stamp,
        fx_floor,
        &events,
        Some(ballpark),
        // Never leak per-session `min_stamp` into shared `last_fx_stamp_actor`; update below
        // using the un-floored system stamp only.
        None,
    );
    let has_set_state = events
        .iter()
        .any(|ev| matches!(ev, DestinyEvent::SetState { .. }));
    let effective_stamp = if has_set_state {
        stamp
    } else {
        stamp.max(fx_floor)
    };
    if !events.is_empty() {
        if ballpark.balls.contains_key(&observer_ball_id) {
            ballpark.record_observer_add_stamps(
                observer_ball_id,
                u64::from(effective_stamp),
                &events,
            );
        }
        if events
            .iter()
            .any(|ev| matches!(ev, DestinyEvent::OnSpecialFX { .. }))
        {
            let system_fx_stamp = if has_set_state {
                tick_stamp
            } else {
                tick_stamp.max(fx_floor)
            };
            last_fx_stamp_actor.fetch_max(
                u64::from(system_fx_stamp),
                std::sync::atomic::Ordering::AcqRel,
            );
        }
        if !has_set_state {
            last_visible_stamp_actor.fetch_max(
                u64::from(tick_stamp.max(fx_floor)),
                std::sync::atomic::Ordering::AcqRel,
            );
        }
    }
    let return_tick = if min_stamp.is_some() || has_set_state {
        u64::from(effective_stamp)
    } else {
        ballpark.current_tick
    };
    let broadcast_seq = *broadcast_seq_gate
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    (return_tick, events, pyrep, broadcast_seq, slim_changed)
}

/// Builds a `SetState` payload + `DoDestinyUpdate` list for `observer_ball_id` and snapshots the
/// actor's current `TickBroadcast.broadcast_seq` watermark (`#1461`).
fn get_set_state_in_actor(
    ballpark: &Ballpark,
    solar_system_id: SolarSystemId,
    observer_ball_id: BallId,
    min_stamp: Option<u32>,
    last_visible_stamp_actor: &std::sync::atomic::AtomicU64,
    broadcast_seq_gate: &std::sync::Mutex<u64>,
) -> Result<(u64, PyRep, PyRep, u64), String> {
    if ballpark.balls.contains_key(&observer_ball_id) {
        last_visible_stamp_actor.fetch_max(
            ballpark.current_tick,
            std::sync::atomic::Ordering::AcqRel,
        );
        let stamp = (ballpark.current_tick as u32).max(min_stamp.unwrap_or(0));
        let payload = encode_set_state_payload_at(ballpark, observer_ball_id, stamp);
        let update_list = PyRep::List(vec![encode_set_state_update_at(
            ballpark,
            observer_ball_id,
            stamp,
        )]);
        let broadcast_seq = *broadcast_seq_gate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        Ok((u64::from(stamp), payload, update_list, broadcast_seq))
    } else {
        Err(format!(
            "Observer ball {observer_ball_id} not in system {solar_system_id}"
        ))
    }
}

/// DERIVED default maintenance/downtime belt respawn period in seconds (86,400s = 1 day),
/// configurable via `ServerConfig::belt_respawn_interval_secs` (`D-5`, `MN-03`).
/// Per EVE wiki `Asteroids_and_ore.md:69`, belts respawn after downtime only if there are no asteroids left in the belt.
pub const DEFAULT_BELT_RESPAWN_INTERVAL_SECS: u64 = 86_400;

/// Default daily server downtime UTC time of day in seconds (11:00 UTC = 39,600s per EVE wiki `Evergreen_Daily_Login_Rewards.md:21`, `Skillbook_Program.md:43`),
/// configurable via `ServerConfig::downtime_utc_secs_of_day` (`D-5`, `MN-03`).
pub const DEFAULT_DOWNTIME_UTC_SECS_OF_DAY: u64 = 39_600;

/// Computes the strictly next downtime Unix timestamp (`> now_unix`) aligned to `downtime_utc_secs_of_day`.
pub fn next_downtime_unix_secs(now_unix: u64, interval_secs: u64, downtime_utc_secs_of_day: u64) -> u64 {
    let period = interval_secs.max(1);
    let phase = downtime_utc_secs_of_day % period;
    let rem = now_unix % period;
    let delta = if rem < phase { phase - rem } else { period - (rem - phase) };
    now_unix.saturating_add(delta)
}

/// Returns MachoNet wall-clock 100ns FILETIME ticks (subtracting un-rebased `/advancetime` lead) (`#1080`).
pub(crate) fn machonet_wallclock_filetime_ticks(
    clock: &dyn eve_db::ServerClock,
    unrebased_clock_offset_secs: &std::sync::atomic::AtomicU64,
) -> i64 {
    let unrebased_secs = unrebased_clock_offset_secs.load(std::sync::atomic::Ordering::Acquire);
    let unrebased_ticks = i64::try_from(unrebased_secs)
        .unwrap_or(i64::MAX)
        .saturating_mul(10_000_000);
    clock
        .now_blueos_filetime_ticks()
        .saturating_sub(unrebased_ticks)
}

/// Returns wall-clock milliseconds derived from [`machonet_wallclock_filetime_ticks`] (`#1080`).
pub(crate) fn machonet_wallclock_ms(
    clock: &dyn eve_db::ServerClock,
    unrebased_clock_offset_secs: &std::sync::atomic::AtomicU64,
) -> u64 {
    (machonet_wallclock_filetime_ticks(clock, unrebased_clock_offset_secs) / 10_000).max(0) as u64
}

pub(in crate::system_actor) enum StepReply {
    Full(tokio::sync::oneshot::Sender<StepOutput>),
    TickOnly(tokio::sync::oneshot::Sender<StepOutput>),
}

pub(in crate::system_actor) enum PendingActorDelivery {
    Step(StepReply, StepOutput),
    Volley(
        tokio::sync::oneshot::Sender<WeaponVolleyOutput>,
        WeaponVolleyOutput,
    ),
    FastForward(
        tokio::sync::oneshot::Sender<FastForwardOutput>,
        FastForwardOutput,
    ),
}

#[inline]
pub(in crate::system_actor) fn defer_reply<T: Send + 'static>(
    deferred: &mut Vec<Box<dyn FnOnce() + Send>>,
    reply: tokio::sync::oneshot::Sender<T>,
    value: T,
) {
    deferred.push(Box::new(move || {
        let _ = reply.send(value);
    }));
}

#[inline]
pub(in crate::system_actor) fn defer_cmd_reply<T: Send + 'static>(
    exec_ctx: &mut ActorExecCtx<'_>,
    reply: tokio::sync::oneshot::Sender<T>,
    value: T,
) {
    let target: &mut Vec<Box<dyn FnOnce() + Send>> = if exec_ctx.post_unlock_ops.is_empty() {
        &mut *exec_ctx.deferred_replies
    } else {
        &mut *exec_ctx.deferred_db_replies
    };
    defer_reply(target, reply, value);
}

/// Routes barrier / state-transition replies unconditionally through `deferred_db_replies`
/// so they flush through `post_unlock_tx` in FIFO order even when `post_unlock_ops` is empty (`W4`, `BF-3`).
#[inline]
pub(in crate::system_actor) fn defer_barrier_cmd_reply<T: Send + 'static>(
    exec_ctx: &mut ActorExecCtx<'_>,
    reply: tokio::sync::oneshot::Sender<T>,
    value: T,
) {
    defer_reply(exec_ctx.deferred_db_replies, reply, value);
}

pub(in crate::system_actor) struct ActorExecCtx<'a> {
    pub(in crate::system_actor) solar_system_id: SolarSystemId,
    pub(in crate::system_actor) ballpark: &'a mut Ballpark,
    pub(in crate::system_actor) actor_st: &'a mut SystemActorState,
    pub(in crate::system_actor) ball_spawn_tokens: &'a mut HashMap<BallId, u64>,
    pub(in crate::system_actor) last_active_totals: &'a mut HashMap<BallId, (Option<i32>, Option<i32>)>,
    pub(in crate::system_actor) deferred_replies: &'a mut Vec<Box<dyn FnOnce() + Send>>,
    pub(in crate::system_actor) deferred_db_replies: &'a mut Vec<Box<dyn FnOnce() + Send>>,
    pub(in crate::system_actor) post_unlock_ops: &'a mut post_unlock::PostUnlockOps,
    pub(in crate::system_actor) spawned_checkpoint_ball: &'a mut Option<BallId>,
    pub(in crate::system_actor) removed_checkpoint_ball: &'a mut Option<BallId>,
    pub(in crate::system_actor) ball_positions_actor: &'a Arc<BallPositionSyncCache>,
    pub(in crate::system_actor) scrambled_balls_actor: &'a Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    pub(in crate::system_actor) warp_stopped_at_actor: &'a Arc<RankedRwLock<HashMap<BallId, tokio::time::Instant>, RANK_LEAF>>,
    pub(in crate::system_actor) active_module_ships_actor: &'a Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    pub(in crate::system_actor) module_deactivation_hook_actor: &'a Arc<RankedRwLock<Option<ModuleDeactivationHook>, RANK_LEAF>>,
    pub(in crate::system_actor) raw_deact_hook: &'a Option<ModuleDeactivationHook>,
    pub(in crate::system_actor) post_deact_hook: &'a Option<PairedModuleDeactivationPostUnlockHook>,
    pub(in crate::system_actor) deactivation_sink_hook: &'a Option<ModuleDeactivationHook>,
    pub(in crate::system_actor) cmd_tx_weak: &'a tokio::sync::mpsc::WeakSender<SystemCommand>,
    pub(in crate::system_actor) handled_view_and_deact: bool,
    pub(in crate::system_actor) target_lock_completed_hook_actor: &'a Arc<RankedRwLock<Option<TargetLockCompletedHook>, RANK_LEAF>>,
    pub(in crate::system_actor) tidi_factor_bits_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::system_actor) sim_elapsed_secs_bits_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::system_actor) last_visible_stamp_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::system_actor) last_fx_stamp_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::system_actor) broadcast_seq_gate_actor: &'a Arc<std::sync::Mutex<u64>>,
    pub(in crate::system_actor) event_tx_actor: &'a broadcast::Sender<TickBroadcast>,
    pub(in crate::system_actor) view_tx_actor: &'a Arc<tokio::sync::watch::Sender<Arc<SystemView>>>,
    pub(in crate::system_actor) pending_destroyed_actor: &'a PendingDestroyedOutbox,
    pub(in crate::system_actor) unrebased_clock_offset_secs_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::system_actor) explicit_update_state_guards_actor:
        &'a Arc<RankedMutex<HashMap<(u64, i64), types::ExplicitUpdateStateGuard>, RANK_LEAF>>,
    pub(in crate::system_actor) cooldown_persist_gate_actor: &'a Arc<CooldownPersistGate>,
    pub(in crate::system_actor) mechanic_rng: &'a Arc<crate::rng::MechanicRng>,
    pub(in crate::system_actor) post_unlock_in_flight_actor: &'a std::sync::atomic::AtomicUsize,
    pub(in crate::system_actor) completed_post_unlock_seq_actor: &'a std::sync::atomic::AtomicU64,
}

fn build_next_system_view(
    ballpark: &Ballpark,
    actor_st: &SystemActorState,
    tidi_factor_bits: &std::sync::atomic::AtomicU64,
) -> SystemView {
    let cur_tidi = celestials::clamp_tidi_factor_bits(tidi_factor_bits);
    SystemView::from_ballpark(ballpark, Some(actor_st), cur_tidi, None)
}

#[allow(clippy::too_many_arguments)]
fn finalize_reader_facing_end_of_command(
    solar_system_id: SolarSystemId,
    ballpark: &Ballpark,
    actor_st: &mut SystemActorState,
    cmd_post_unlock_ops: &mut post_unlock::PostUnlockOps,
    raw_hook_cmd: Option<ModuleDeactivationHook>,
    post_hook_cmd: Option<PairedModuleDeactivationPostUnlockHook>,
    cooldown_persist_gate: &Arc<CooldownPersistGate>,
    cmd_tx_weak: &tokio::sync::mpsc::WeakSender<SystemCommand>,
    tidi_factor_bits: &std::sync::atomic::AtomicU64,
    always_build_view: bool,
) -> (bool, Option<SystemView>) {
    let post_tidi_cmd = celestials::clamp_tidi_factor_bits(tidi_factor_bits);
    let had_deact_hook = cmd_post_unlock_ops.has_deactivation_hook();
    let mut_flag = ewar_cooldowns::finalize_post_unlock_ops_deactivations_in_actor(
        solar_system_id,
        actor_st,
        cmd_post_unlock_ops,
        raw_hook_cmd,
        post_hook_cmd,
        cooldown_persist_gate,
        Some(cmd_tx_weak),
        post_tidi_cmd,
    );
    let view_opt = (always_build_view || mut_flag || had_deact_hook)
        .then(|| build_next_system_view(ballpark, actor_st, tidi_factor_bits));
    (mut_flag, view_opt)
}

#[allow(clippy::too_many_arguments)]
fn recover_reader_facing_state_after_panic(
    solar_system_id: SolarSystemId,
    ballpark: &Ballpark,
    actor_st: &mut SystemActorState,
    ball_positions_actor: &Arc<celestials::BallPositionSyncCache>,
    scrambled_balls_actor: &Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    active_module_ships_actor: &Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    raw_hook_cmd: Option<ModuleDeactivationHook>,
    post_hook_cmd: Option<PairedModuleDeactivationPostUnlockHook>,
    cooldown_persist_gate: &Arc<CooldownPersistGate>,
    cmd_tx_weak: &tokio::sync::mpsc::WeakSender<SystemCommand>,
    tidi_factor_bits: &std::sync::atomic::AtomicU64,
    sim_elapsed_secs_bits_actor: &std::sync::atomic::AtomicU64,
    view_tx: &tokio::sync::watch::Sender<Arc<SystemView>>,
    active_subscribers: usize,
) {
    let next_view = {
        celestials::sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
        protection::sync_active_module_ships_cache(
            &actor_st.active_module_cycles,
            &actor_st.external_active_modules,
            active_module_ships_actor,
        );
        protection::sync_all_protection_registry_in_actor(ballpark, actor_st);
        celestials::update_system_hibernation_flag(actor_st, ballpark, active_subscribers);
        sim_elapsed_secs_bits_actor.store(
            actor_st.sim_elapsed_secs.to_bits(),
            std::sync::atomic::Ordering::Release,
        );
        let mut dropped_ops = post_unlock::PostUnlockOps::default();
        finalize_reader_facing_end_of_command(
            solar_system_id,
            ballpark,
            actor_st,
            &mut dropped_ops,
            raw_hook_cmd,
            post_hook_cmd,
            cooldown_persist_gate,
            cmd_tx_weak,
            tidi_factor_bits,
            true,
        )
        .1
        .expect("always_build_view=true must produce a SystemView")
    };
    celestials::send_view_preserving_atomic_tidi(
        view_tx,
        tidi_factor_bits,
        actor_st.pending_cold_probes.as_deref(),
        next_view,
    );
}

#[derive(Clone, Debug)]
enum SpecialSiteBallSpawnState {
    Spawning(Arc<tokio::sync::Notify>),
    Spawned,
}

type SpecialSiteBallSpawnMap =
    Arc<RankedMutex<HashMap<(SolarSystemId, i64), SpecialSiteBallSpawnState>, RANK_LEAF>>;

/// RAII reservation for spawning a PvE special-site ball once.
/// Dropping without calling [`Self::confirm`] rolls back the in-flight `Spawning` entry and
/// wakes concurrent waiters so transient errors or dropped futures remain recoverable.
pub struct SpecialSiteBallSpawnGuard {
    table: SpecialSiteBallSpawnMap,
    solar_system_id: SolarSystemId,
    ball_id: i64,
    notify: Arc<tokio::sync::Notify>,
    confirmed: bool,
}

impl SpecialSiteBallSpawnGuard {
    /// Marks `(solar_system_id, ball_id)` as `Spawned` and notifies any concurrent waiters.
    pub fn confirm(mut self) {
        self.confirmed = true;
        {
            let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(
                (self.solar_system_id, self.ball_id),
                SpecialSiteBallSpawnState::Spawned,
            );
        }
        self.notify.notify_waiters();
    }
}

impl Drop for SpecialSiteBallSpawnGuard {
    fn drop(&mut self) {
        if !self.confirmed {
            {
                let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
                if matches!(
                    guard.get(&(self.solar_system_id, self.ball_id)),
                    Some(SpecialSiteBallSpawnState::Spawning(n)) if Arc::ptr_eq(n, &self.notify)
                ) {
                    guard.remove(&(self.solar_system_id, self.ball_id));
                }
            }
            self.notify.notify_waiters();
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct ColdProbeStore<V> {
    pub(crate) by_system: HashMap<SolarSystemId, V>,
    pub(crate) system_epochs: HashMap<SolarSystemId, u64>,
}

#[derive(Clone, Debug)]
pub(in crate::system_actor) struct ScannerProbeSeqRefs {
    seq: Arc<std::sync::atomic::AtomicU64>,
    in_flight: Arc<std::sync::atomic::AtomicUsize>,
}

pub(in crate::system_actor) struct ScannerProbeMutationGuard<'a> {
    seq: &'a std::sync::atomic::AtomicU64,
    in_flight: &'a std::sync::atomic::AtomicUsize,
}

impl ScannerProbeSeqRefs {
    pub(in crate::system_actor) fn enter(&self) -> ScannerProbeMutationGuard<'_> {
        ScannerProbeMutationGuard::begin(&self.seq, &self.in_flight)
    }
}

impl<'a> ScannerProbeMutationGuard<'a> {
    fn begin(seq: &'a std::sync::atomic::AtomicU64, in_flight: &'a std::sync::atomic::AtomicUsize) -> Self {
        in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self { seq, in_flight }
    }
}

impl Drop for ScannerProbeMutationGuard<'_> {
    fn drop(&mut self) {
        self.seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

pub struct SystemRegistry {
    pub(crate) systems: Arc<
        RankedRwLock<HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>, RANK_SYSTEM_REGISTRY>,
    >,
    sde: Option<Arc<SdeRegistry>>,
    pub db: Option<Arc<eve_db::WorldRepository>>,
    belt_respawn_interval_secs: Arc<std::sync::atomic::AtomicU64>,
    downtime_utc_secs_of_day: Arc<std::sync::atomic::AtomicU64>,
    /// Game-mechanic RNG (seeded test RNG): OS CSPRNG by default, shared with `ServerContext::mechanic_rng`.
    mechanic_rng: Arc<crate::rng::MechanicRng>,
    pub(crate) npc_death_hook: Arc<RankedRwLock<Option<NpcDeathHook>, RANK_LEAF>>,
    pub(crate) module_deactivation_hook: Arc<RankedRwLock<Option<ModuleDeactivationHook>, RANK_LEAF>>,
    pub(crate) module_deactivation_post_unlock_hook:
        Arc<RankedRwLock<Option<PairedModuleDeactivationPostUnlockHook>, RANK_LEAF>>,
    pub(crate) target_lock_completed_hook: Arc<RankedRwLock<Option<TargetLockCompletedHook>, RANK_LEAF>>,
    pub(crate) system_step_hook: Arc<RankedRwLock<Option<SystemStepHook>, RANK_LEAF>>,
    cooldown_persist_gates:
        RankedRwLock<HashMap<SolarSystemId, Arc<CooldownPersistGate>>, RANK_SERVICE_STATE>,
    /// PvE special-site balls (system, ball id) in-flight or already spawned into this registry's
    /// ballparks. Runtime-only (lives and dies with the ballparks), so no sentinel ball is needed.
    special_site_spawned_balls: SpecialSiteBallSpawnMap,
    /// Wormhole ore anomalies (system, anomaly_id) whose initial Sleeper guard wave has been hydrated
    /// in this registry's ballparks, preventing player scan RPCs from respawning killed guards.
    hydrated_wh_ore_anomalies: RankedMutex<std::collections::HashSet<(SolarSystemId, String)>, RANK_LEAF>,
    /// Durable per-solar-system simulation time snapshots (`KIND_SYSTEM_SIM_TIME`, `#1541`).
    pub(crate) persisted_system_sim_times_s: Arc<RankedRwLock<HashMap<SolarSystemId, f64>, RANK_LEAF>>,
    /// Cold probe map + per-system epoch paired under one `RANK_LEAF` lock (`#1541`).
    pub(crate) cold_scanner_probes: Arc<
        RankedRwLock<ColdProbeStore<HashMap<i64, crate::router::ActiveScannerProbe>>, RANK_LEAF>,
    >,
    /// Moon survey probes parked for currently-Cold (or non-live) solar systems (`#1541`, `#1542`).
    pub(crate) cold_moon_probes:
        Arc<RankedRwLock<ColdProbeStore<Vec<crate::router::ActiveMoonSurveyProbe>>, RANK_LEAF>>,
    /// Ephemeral (`crash-lost`) probe scan contexts parked while a system stays Cold (`#1541`, `#1542`).
    pub(crate) cold_probe_scan_contexts: Arc<
        RankedRwLock<
            HashMap<
                SolarSystemId,
                HashMap<i64, Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>>,
            >,
            RANK_LEAF,
        >,
    >,
    /// Non-empty [`crate::system_actor::npc_tactical_state_types::NpcSpawnManager`] state parked across Cold periods (`G3r`, `#1541`).
    pub(crate) parked_npc_spawns:
        Arc<RankedRwLock<HashMap<SolarSystemId, crate::system_actor::npc_tactical_state_types::NpcSpawnManager>, RANK_LEAF>>,
    /// Monotonic bulk-replacement epoch for scanner probes (`#1541`).
    pub(in crate::system_actor) scanner_probe_replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Committed Cold map epoch for scanner probes (`#1541`).
    pub(in crate::system_actor) cold_scanner_probe_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Monotonic bulk-replacement epoch for moon probes (`#1541`).
    pub(in crate::system_actor) moon_probe_replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Committed Cold map epoch for moon probes (`#1541`).
    pub(in crate::system_actor) cold_moon_probe_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Monotonic mutation sequence & in-flight writer counter for scanner probe DB sync (`#1541`).
    pub(crate) scanner_probe_mutation_seq: Arc<std::sync::atomic::AtomicU64>,
    pub(in crate::system_actor) scanner_probe_writers_in_flight: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) last_persisted_scanner_probe_seq: std::sync::atomic::AtomicU64,
    pending_notifications_opt: Option<Arc<RankedRwLock<HashMap<i64, Vec<crate::router::PendingMachoNotification>>, RANK_LEAF>>>,
    notify_tx_opt: Option<broadcast::Sender<(i64, crate::router::PendingMachoNotification)>>,
    pub cluster_nodes: Arc<RankedRwLock<ClusterNodeRegistry, RANK_SERVICE_STATE>>,
    pub(in crate::system_actor) fighter_persist: Arc<fighters_persistence::FighterPersistCoord>,
    /// When true, stargates whose destination solar system is not yet loaded start as `CLOSED (0)`
    /// (`#1080`) and transition `CLOSED -> ACTIVATING -> OPEN` once destination loads.
    lazy_stargate_activation: Arc<std::sync::atomic::AtomicBool>,
    /// Shared `/advancetime` un-rebased clock offset in seconds so gate activation deadlines match MachoNet wallclock (`#1080`).
    unrebased_clock_offset_secs: Arc<std::sync::atomic::AtomicU64>,
    /// Per-system in-flight physics-step atomic flags preventing a wedged system from accumulating overlapping ticks (`#1208`).
    physics_step_flags: RankedMutex<HashMap<SolarSystemId, Arc<std::sync::atomic::AtomicBool>>, RANK_LEAF>,
    /// Per-session `beyonce.UpdateStateRequest` cooldown guards owned by this `ServerContext` (`#1169`).
    pub(crate) explicit_update_state_guards:
        Arc<RankedMutex<HashMap<(u64, i64), types::ExplicitUpdateStateGuard>, RANK_LEAF>>,
    pub(crate) content_providers: lifecycle::LifecycleContentProviders,
    pub(crate) next_lifecycle_generation: std::sync::atomic::AtomicU64,
    pub(crate) lifecycle_telemetry:
        RankedRwLock<lifecycle_sm::LifecycleTelemetryStore, RANK_LEAF>,
    pub(crate) discarded_stale_completions: std::sync::atomic::AtomicU64,
    #[cfg(test)]
    pub(crate) lifecycle_test_hooks: lifecycle_sm::LifecycleTestHooks,
    #[cfg(any(test, feature = "testkit"))]
    pub(crate) pre_undock_dispatch_hooks: std::sync::Mutex<
        HashMap<(i64, bool), crate::macho_listener::PreUndockDispatchHook>,
    >,
    /// Per-solar-system environment effect overrides owned by this `SystemRegistry` (`#1583` Track 2).
    pub system_wide_effects: RankedRwLock<view::SystemWideEffectsState, RANK_LEAF>,
    pub(crate) drone_rt_state: drones::RegistryDroneRuntimeState,
    /// NPC runtime partitions parked for currently-Cold (or non-live) solar systems (`G3s-N2b`, `#1541`).
    pub(in crate::system_actor) cold_npc_runtime: Arc<
        RankedRwLock<
            ColdProbeStore<Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>>,
            RANK_LEAF,
        >,
    >,
    /// Monotonic bulk-replacement epoch for NPC runtime partitions (`G3s-N2b`, `#1541`).
    pub(in crate::system_actor) npc_runtime_replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Committed Cold map epoch for NPC runtime partitions (`G3s-N2b`, `#1541`).
    pub(in crate::system_actor) cold_npc_runtime_epoch: Arc<std::sync::atomic::AtomicU64>,
    runtime_handle: RankedRwLock<Option<tokio::runtime::Handle>, RANK_LEAF>,
    ct_actor_driver: std::sync::Mutex<Option<Arc<CtActorDriver>>>,
}

/// Registry-owned multi-thread runtime driver for actors spawned from `RuntimeFlavor::CurrentThread`
/// (`#1342` Track 4D-2). Created and dropped on its dedicated OS thread so async `Drop` never panics.
pub(in crate::system_actor) struct CtActorDriver {
    rt_handle: tokio::runtime::Handle,
    shutdown_tx: Option<std::sync::mpsc::SyncSender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    post_unlock_worker_thread_ids: std::sync::Mutex<
        Vec<(
            Arc<std::sync::OnceLock<std::thread::ThreadId>>,
            Arc<std::sync::atomic::AtomicBool>,
        )>,
    >,
    fallback_coordinators: std::sync::Mutex<Vec<std::sync::Weak<post_unlock::FallbackCoordinator>>>,
}

impl CtActorDriver {
    fn new() -> Self {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<tokio::runtime::Handle>(1);
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let thread = std::thread::Builder::new()
            .name("evomu-ct-actor-driver".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("build CurrentThread actor driver runtime");
                let _ = ready_tx.send(rt.handle().clone());
                let _ = shutdown_rx.recv();
                drop(rt);
            })
            .expect("spawn CurrentThread actor driver thread");
        let rt_handle = ready_rx
            .recv()
            .expect("receive CurrentThread actor driver runtime handle");
        Self {
            rt_handle,
            shutdown_tx: Some(shutdown_tx),
            thread: Some(thread),
            post_unlock_worker_thread_ids: std::sync::Mutex::new(Vec::new()),
            fallback_coordinators: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub(in crate::system_actor) fn rt_handle(&self) -> &tokio::runtime::Handle {
        &self.rt_handle
    }

    pub(in crate::system_actor) fn register_post_unlock_worker_thread_id(
        &self,
        worker_thread_id: Arc<std::sync::OnceLock<std::thread::ThreadId>>,
        worker_exited: Arc<std::sync::atomic::AtomicBool>,
    ) {
        let mut ids = self
            .post_unlock_worker_thread_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        ids.retain(|(_, exited)| !exited.load(std::sync::atomic::Ordering::Acquire));
        ids.push((worker_thread_id, worker_exited));
    }

    pub(in crate::system_actor) fn register_fallback_coordinator(
        &self,
        fallback: &Arc<post_unlock::FallbackCoordinator>,
    ) {
        let mut coords = self
            .fallback_coordinators
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        coords.retain(|w| w.strong_count() > 0);
        coords.push(Arc::downgrade(fallback));
    }
}

impl Drop for CtActorDriver {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.try_send(());
        }
        let cur_tid = std::thread::current().id();
        let on_driver_runtime = tokio::runtime::Handle::try_current()
            .ok()
            .is_some_and(|cur| cur.id() == self.rt_handle.id());
        let on_own_post_unlock_worker = self
            .post_unlock_worker_thread_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(id, _)| id.get() == Some(&cur_tid));
        let on_own_fallback_thread = self
            .fallback_coordinators
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .any(|fb| fb.is_current_thread_owner());
        if let Some(thread) = self.thread.take() {
            if !on_driver_runtime
                && !on_own_post_unlock_worker
                && !on_own_fallback_thread
                && thread.thread().id() != cur_tid
            {
                let _ = thread.join();
            }
        }
    }
}

struct CtSentinelGuard {
    rt_alive_tx: Option<tokio::sync::oneshot::Sender<()>>,
    actor_exited: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl Drop for CtSentinelGuard {
    fn drop(&mut self) {
        drop(self.rt_alive_tx.take());
        if held_lock_ranks().is_empty() {
            let (lock, cvar) = &*self.actor_exited;
            let mut exited = lock.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
            while !*exited {
                let rem = deadline.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    break;
                }
                let (next, res) = cvar
                    .wait_timeout(exited, rem)
                    .unwrap_or_else(|e| e.into_inner());
                exited = next;
                if res.timed_out() && !*exited {
                    break;
                }
            }
        }
    }
}

struct ActorExitGuard(
    Option<(
        tokio::sync::oneshot::Sender<()>,
        Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    )>,
);

impl Drop for ActorExitGuard {
    fn drop(&mut self) {
        if let Some((done_tx, actor_exited)) = self.0.take() {
            let (lock, cvar) = &*actor_exited;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cvar.notify_all();
            drop(done_tx);
        }
    }
}

struct ActorCallbackState<'a> {
    solar_system_id: SolarSystemId,
    ball_positions_actor: &'a Arc<celestials::BallPositionSyncCache>,
    scrambled_balls_actor: &'a Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    active_module_ships_actor: &'a Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    view_tx_actor: &'a Arc<tokio::sync::watch::Sender<Arc<SystemView>>>,
    pending_cold_probes_actor: &'a Arc<std::sync::Mutex<types::ColdProbeHandoffState>>,
    tidi_factor_bits_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    sim_elapsed_secs_bits_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    module_deactivation_hook_actor: &'a Arc<RankedRwLock<Option<ModuleDeactivationHook>, RANK_LEAF>>,
    module_deactivation_post_unlock_hook_actor:
        &'a Arc<RankedRwLock<Option<PairedModuleDeactivationPostUnlockHook>, RANK_LEAF>>,
    cooldown_persist_gate_actor: &'a Arc<CooldownPersistGate>,
    cmd_tx_weak_actor: &'a tokio::sync::mpsc::WeakSender<SystemCommand>,
    event_tx_actor: &'a broadcast::Sender<TickBroadcast>,
    command_panics_actor: &'a Arc<std::sync::atomic::AtomicU64>,
}

impl<'a> ActorCallbackState<'a> {
    fn with_isolated_actor_state<R>(
        &self,
        ballpark: &mut Ballpark,
        actor_st: &mut SystemActorState,
        f: impl FnOnce(&mut Ballpark, &mut SystemActorState, f64) -> R,
    ) -> Option<R> {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let cur_tidi = celestials::clamp_tidi_factor_bits(self.tidi_factor_bits_actor);
            f(ballpark, actor_st, cur_tidi)
        }));
        match res {
            Ok(val) => Some(val),
            Err(panic_payload) => {
                let (raw_hook, post_hook) = ewar_cooldowns::read_deactivation_hooks(
                    self.module_deactivation_hook_actor,
                    self.module_deactivation_post_unlock_hook_actor,
                );
                recover_reader_facing_state_after_panic(
                    self.solar_system_id,
                    ballpark,
                    actor_st,
                    self.ball_positions_actor,
                    self.scrambled_balls_actor,
                    self.active_module_ships_actor,
                    raw_hook,
                    post_hook,
                    self.cooldown_persist_gate_actor,
                    self.cmd_tx_weak_actor,
                    self.tidi_factor_bits_actor,
                    self.sim_elapsed_secs_bits_actor,
                    self.view_tx_actor,
                    self.event_tx_actor.receiver_count(),
                );
                let panic_count = self
                    .command_panics_actor
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                let msg = panic_payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                tracing::warn!(
                    solar_system_id = self.solar_system_id,
                    panic_count,
                    panic = %msg,
                    "SystemActor caught panic while executing post-unlock callback; continuing actor loop"
                );
                None
            }
        }
    }

    fn run_callback(
        &self,
        cb: post_unlock::PostUnlockActorCallback,
        ballpark: &mut Ballpark,
        actor_st: &mut SystemActorState,
    ) {
        use post_unlock::PostUnlockActorCallback;
        match cb {
            PostUnlockActorCallback::FinalizeDeactivations {
                ops,
                raw,
                post_pair,
                reply,
            } => {
                if let Some(res) = self.finalize_deactivations(ballpark, actor_st, ops, raw, post_pair) {
                    let _ = reply.send(res);
                }
            }
            PostUnlockActorCallback::ClearWeaponEffectsDirty { reply } => {
                if let Some(()) = self.clear_weapon_effects_dirty(ballpark, actor_st) {
                    let _ = reply.send(());
                }
            }
            PostUnlockActorCallback::ApplyPostCommitBallparkOps {
                local_ops,
                raw_hook,
                post_pair,
                reply,
            } => {
                if let Some(cleanup_ops) =
                    self.apply_post_commit_ballpark_ops(ballpark, actor_st, local_ops, raw_hook, post_pair)
                {
                    let _ = reply.send(cleanup_ops);
                }
            }
            PostUnlockActorCallback::ExtendPendingCycleActions {
                extra_actions,
                reply,
            } => {
                if let Some(()) = self.extend_pending_cycle_actions(ballpark, actor_st, extra_actions) {
                    let _ = reply.send(());
                }
            }
            PostUnlockActorCallback::ActorCmd(_) => {
                debug_assert!(false, "ActorCmd must be dispatched by execute_actor_cmd_batch");
            }
        }
    }
}

impl<'a> ActorCallbackState<'a> {
    fn finalize_deactivations(
        &self,
        ballpark: &mut Ballpark,
        actor_st: &mut SystemActorState,
        mut ops: post_unlock::PostUnlockOps,
        raw: Option<ModuleDeactivationHook>,
        post_pair: Option<PairedModuleDeactivationPostUnlockHook>,
    ) -> Option<Vec<Box<post_unlock::DeferredCooldownDeactOp>>> {
        let (mutated, next_view_opt, cooldown_hooks) =
            self.with_isolated_actor_state(ballpark, actor_st, |bp, actor_st, cur_tidi| {
                let mutated = ewar_cooldowns::finalize_post_unlock_ops_deactivations_in_actor(
                    self.solar_system_id,
                    actor_st,
                    &mut ops,
                    raw,
                    post_pair,
                    self.cooldown_persist_gate_actor,
                    Some(self.cmd_tx_weak_actor),
                    cur_tidi,
                );
                let next_view_opt = mutated.then(|| {
                    build_next_system_view(bp, actor_st, self.tidi_factor_bits_actor)
                });
                let cooldown_hooks = ops
                    .intents
                    .into_iter()
                    .filter_map(|intent| match intent {
                        post_unlock::PostUnlockIntent::CooldownDeactivation(op) => Some(op),
                        _ => None,
                    })
                    .collect();
                (mutated, next_view_opt, cooldown_hooks)
            })?;
        if mutated {
            if let Some(next_view) = next_view_opt {
                celestials::send_view_preserving_atomic_tidi(
                    self.view_tx_actor,
                    self.tidi_factor_bits_actor,
                    Some(self.pending_cold_probes_actor),
                    next_view,
                );
            }
        }
        Some(cooldown_hooks)
    }

    fn clear_weapon_effects_dirty(
        &self,
        ballpark: &mut Ballpark,
        actor_st: &mut SystemActorState,
    ) -> Option<()> {
        let next_view = self.with_isolated_actor_state(ballpark, actor_st, |bp, actor_st, _cur_tidi| {
            let flushed = actor_st
                .weapon_effects_coord
                .flushed_seq
                .load(std::sync::atomic::Ordering::Acquire);
            let retry = actor_st
                .weapon_effects_coord
                .retry_needed
                .load(std::sync::atomic::Ordering::Acquire);
            if actor_st.weapon_effects_dirty
                && !retry
                && flushed >= actor_st.weapon_effects_seq
            {
                actor_st.weapon_effects_dirty = false;
                actor_st
                    .weapon_effects_coord
                    .dirty
                    .store(false, std::sync::atomic::Ordering::Release);
            }
            celestials::update_system_hibernation_flag(
                actor_st,
                bp,
                self.event_tx_actor.receiver_count(),
            );
            build_next_system_view(bp, actor_st, self.tidi_factor_bits_actor)
        })?;
        celestials::send_view_preserving_atomic_tidi(
            self.view_tx_actor,
            self.tidi_factor_bits_actor,
            Some(self.pending_cold_probes_actor),
            next_view,
        );
        Some(())
    }

    fn apply_post_commit_ballpark_ops(
        &self,
        ballpark: &mut Ballpark,
        actor_st: &mut SystemActorState,
        local_ops: Vec<post_unlock::PostCommitBallparkOp>,
        raw_hook: Option<ModuleDeactivationHook>,
        post_pair: Option<PairedModuleDeactivationPostUnlockHook>,
    ) -> Option<post_unlock::PostUnlockOps> {
        let (cleanup_ops, next_view) = self.with_isolated_actor_state(ballpark, actor_st, |bp, actor_st, cur_tidi| {
            let mut cleanup_ops = post_unlock::PostUnlockOps::default();
            for op in local_ops {
                match op {
                    post_unlock::PostCommitBallparkOp::RemoveBall { ball_id } => {
                        let _ = ball_ops::remove_ball_for_post_commit(
                            self.solar_system_id,
                            bp,
                            actor_st,
                            self.ball_positions_actor,
                            self.scrambled_balls_actor,
                            self.module_deactivation_hook_actor,
                            Some(self.cooldown_persist_gate_actor),
                            cur_tidi,
                            &mut cleanup_ops,
                            ball_id,
                        );
                    }
                    other => post_unlock::apply_post_commit_op_to_ballpark(bp, other),
                }
            }
            if !cleanup_ops.is_empty() {
                let _ = ewar_cooldowns::finalize_post_unlock_ops_deactivations_in_actor(
                    self.solar_system_id,
                    actor_st,
                    &mut cleanup_ops,
                    raw_hook,
                    post_pair,
                    self.cooldown_persist_gate_actor,
                    Some(self.cmd_tx_weak_actor),
                    cur_tidi,
                );
            }
            sync_ball_positions(bp, self.ball_positions_actor, self.scrambled_balls_actor);
            protection::sync_all_protection_registry_in_actor(bp, actor_st);
            celestials::update_system_hibernation_flag(
                actor_st,
                bp,
                self.event_tx_actor.receiver_count(),
            );
            let next_view = build_next_system_view(bp, actor_st, self.tidi_factor_bits_actor);
            (cleanup_ops, next_view)
        })?;
        celestials::send_view_preserving_atomic_tidi(
            self.view_tx_actor,
            self.tidi_factor_bits_actor,
            Some(self.pending_cold_probes_actor),
            next_view,
        );
        Some(cleanup_ops)
    }

    fn extend_pending_cycle_actions(
        &self,
        ballpark: &mut Ballpark,
        actor_st: &mut SystemActorState,
        extra_actions: Vec<PendingCycleAction>,
    ) -> Option<()> {
        if extra_actions.is_empty() {
            return Some(());
        }
        self.with_isolated_actor_state(ballpark, actor_st, |_bp, actor_st, _cur_tidi| {
            actor_st.pending_cycle_actions.extend(extra_actions);
        })
    }
}


struct ActorCmdExecEnv<'a> {
    solar_system_id: SolarSystemId,
    ballpark_actor: &'a mut Ballpark,
    actor_state_actor: &'a mut SystemActorState,
    view_tx_actor: &'a Arc<tokio::sync::watch::Sender<Arc<SystemView>>>,
    pending_cold_probes_actor: &'a Arc<std::sync::Mutex<types::ColdProbeHandoffState>>,
    tidi_factor_bits_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    sim_elapsed_secs_bits_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    last_visible_stamp_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    last_fx_stamp_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    broadcast_seq_gate_actor: &'a Arc<std::sync::Mutex<u64>>,
    event_tx_actor: &'a broadcast::Sender<TickBroadcast>,
    ball_positions_actor: &'a Arc<BallPositionSyncCache>,
    scrambled_balls_actor: &'a Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    warp_stopped_at_actor: &'a Arc<RankedRwLock<HashMap<BallId, tokio::time::Instant>, RANK_LEAF>>,
    active_module_ships_actor: &'a Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>>,
    pending_destroyed_actor: &'a PendingDestroyedOutbox,
    unrebased_clock_offset_secs_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    explicit_update_state_guards_actor:
        &'a Arc<RankedMutex<HashMap<(u64, i64), types::ExplicitUpdateStateGuard>, RANK_LEAF>>,
    cooldown_persist_gate_actor: &'a Arc<CooldownPersistGate>,
    mechanic_rng: &'a Arc<crate::rng::MechanicRng>,
    belt_interval_atomic: &'a Arc<std::sync::atomic::AtomicU64>,
    downtime_utc_atomic: &'a Arc<std::sync::atomic::AtomicU64>,
    db_opt_actor: &'a Option<Arc<eve_db::WorldRepository>>,
    drone_hydration_actor: &'a drones::ActiveDronesSharedCtx,
    module_deactivation_hook_actor: &'a Arc<RankedRwLock<Option<ModuleDeactivationHook>, RANK_LEAF>>,
    module_deactivation_post_unlock_hook_actor:
        &'a Arc<RankedRwLock<Option<PairedModuleDeactivationPostUnlockHook>, RANK_LEAF>>,
    target_lock_completed_hook_actor: &'a Arc<RankedRwLock<Option<TargetLockCompletedHook>, RANK_LEAF>>,
    cmd_tx_weak_actor: &'a tokio::sync::mpsc::WeakSender<SystemCommand>,
    post_unlock_in_flight_actor: &'a Arc<std::sync::atomic::AtomicUsize>,
    completed_post_unlock_seq_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    post_unlock_actions_actor: &'a Arc<RankedMutex<Vec<PostUnlockHookAction>, RANK_LEAF>>,
    post_unlock_actions_in_flight_actor: &'a Arc<std::sync::atomic::AtomicUsize>,
    post_unlock_fallback_actor: &'a Arc<post_unlock::FallbackCoordinator>,
    post_commit_targets_actor: &'a post_unlock::PostCommitActorTargets,
    command_panics_actor: &'a Arc<std::sync::atomic::AtomicU64>,
    actor_rt_handle_actor: &'a tokio::runtime::Handle,
    ball_spawn_tokens: &'a mut HashMap<BallId, u64>,
    last_active_totals: &'a mut HashMap<BallId, (Option<i32>, Option<i32>)>,
    #[cfg(any(test, feature = "testkit"))]
    panic_next_command_actor: &'a Arc<std::sync::atomic::AtomicBool>,
    #[cfg(any(test, feature = "testkit"))]
    panic_on_command_countdown_actor: &'a Arc<std::sync::atomic::AtomicUsize>,
    #[cfg(test)]
    panic_after_destruction_actor: &'a Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    panic_after_command_guards_actor: &'a Arc<std::sync::atomic::AtomicBool>,
    #[cfg(test)]
    before_step_reply_hook_actor:
        &'a Arc<RankedMutex<Option<Box<dyn FnOnce() + Send>>, RANK_LEAF>>,
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn flush_actor_active_drones_with(
    solar_system_id: SolarSystemId,
    drone_hydration_actor: &drones::ActiveDronesSharedCtx,
    ballpark: &Ballpark,
    actor_st: &mut SystemActorState,
    view_tx_actor: &Arc<tokio::sync::watch::Sender<Arc<SystemView>>>,
    tidi_factor_bits_actor: &Arc<std::sync::atomic::AtomicU64>,
    event_tx_actor: &broadcast::Sender<TickBroadcast>,
    blocking: bool,
) {
    if !eve_db::lock_rank::held_lock_ranks().is_empty() {
        return;
    }
    let (mut dirty, needs) = drones::active_drone_flush_flags(drone_hydration_actor);
    if !dirty && !needs {
        return;
    }
    if needs {
        let Some(h) =
            drones::read_sqlite_for_shared(drone_hydration_actor, solar_system_id, blocking)
        else {
            return;
        };
        dirty |= drones::hydrate_in_actor_and_refresh(
            solar_system_id,
            ballpark,
            actor_st,
            view_tx_actor,
            tidi_factor_bits_actor,
            event_tx_actor.receiver_count(),
            h,
        );
    }
    if !dirty {
        return;
    }
    let batch = drones::capture_dirty_active_drones_snapshot(actor_st);
    if let Some((seq, _, entries)) = batch {
        if drones::write_sqlite_for_shared(
            drone_hydration_actor,
            solar_system_id,
            seq,
            &entries,
            blocking,
        )
        .is_persisted()
        {
            drones::finish_flush_in_actor(ballpark, actor_st, event_tx_actor.receiver_count(), seq);
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn handle_remaining_actor_command(
    exec_ctx: &mut ActorExecCtx<'_>,
    cmd: SystemCommand,
    belt_interval_atomic: &std::sync::atomic::AtomicU64,
    downtime_utc_atomic: &std::sync::atomic::AtomicU64,
    cmd_slim_changed: &mut bool,
    pending_step: &mut Option<(f64, StepReply)>,
    pending_volley: &mut Option<(
        tokio::sync::oneshot::Sender<WeaponVolleyOutput>,
        WeaponVolleyOutput,
    )>,
    pending_fast_forward: &mut Option<(
        tokio::sync::oneshot::Sender<FastForwardOutput>,
        FastForwardOutput,
    )>,
    flush_checkpoint_reply: &mut Option<tokio::sync::oneshot::Sender<usize>>,
) -> bool {
    if let SystemCommand::FastForwardClock {
        ship_id,
        secs,
        reply,
    } = cmd
    {
        let pre_sim_elapsed = exec_ctx.actor_st.sim_elapsed_secs;
        let was_warping = matches!(
            exec_ctx.ballpark.balls.get(&ship_id).map(|b| &b.mode),
            Some(eve_destiny::MovementMode::Warp { .. })
        );
        celestials::fast_forward_clock_in_exec_ctx(exec_ctx, ship_id, secs);
        let stepped_dt = (exec_ctx.actor_st.sim_elapsed_secs - pre_sim_elapsed).max(0.0);
        protection::sync_all_protection_registry_in_actor(exec_ctx.ballpark, exec_ctx.actor_st);
        exec_ctx.sim_elapsed_secs_bits_actor.store(
            exec_ctx.actor_st.sim_elapsed_secs.to_bits(),
            std::sync::atomic::Ordering::Release,
        );
        let now_warping = matches!(
            exec_ctx.ballpark.balls.get(&ship_id).map(|b| &b.mode),
            Some(eve_destiny::MovementMode::Warp { .. })
        );
        if was_warping && !now_warping {
            exec_ctx
                .warp_stopped_at_actor
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .insert(ship_id, tokio::time::Instant::now());
        }
        let (destroyed_balls, destroyed_lease) =
            exec_ctx.pending_destroyed_actor.checkout_for_step();
        let has_post_unlock_work = !exec_ctx.post_unlock_ops.is_empty();
        *pending_fast_forward = Some((
            reply,
            FastForwardOutput {
                stepped_dt,
                destroyed_balls,
                destroyed_lease,
                has_post_unlock_work,
            },
        ));
        return false;
    }
    let solar_system_id = exec_ctx.solar_system_id;
                            let mut sync_protection_ball: Option<BallId> = None;
                            {
                                let ballpark = &mut *exec_ctx.ballpark;
                                let deferred_replies = &mut *exec_ctx.deferred_replies;
                                let deferred_db_replies = &mut *exec_ctx.deferred_db_replies;
                                let post_unlock_ops = &mut *exec_ctx.post_unlock_ops;
                                let ball_spawn_tokens = &mut *exec_ctx.ball_spawn_tokens;
                                let spawned_checkpoint_ball = &mut *exec_ctx.spawned_checkpoint_ball;
                                let ball_positions_actor = exec_ctx.ball_positions_actor;
                                let scrambled_balls_actor = exec_ctx.scrambled_balls_actor;
                                let deactivation_sink_hook = exec_ctx.deactivation_sink_hook;
                                let last_visible_stamp_actor = exec_ctx.last_visible_stamp_actor;
                                let last_fx_stamp_actor = exec_ctx.last_fx_stamp_actor;
                                let broadcast_seq_gate_actor = exec_ctx.broadcast_seq_gate_actor;
                                let event_tx_actor = exec_ctx.event_tx_actor;
                                let pending_destroyed_actor = exec_ctx.pending_destroyed_actor;
                                let mechanic_rng = exec_ctx.mechanic_rng;
                                let sim_elapsed_secs_bits_actor = exec_ctx.sim_elapsed_secs_bits_actor;
                                let SystemActorState {
                                    active_module_cycles,
                                    active_nanite_repairs,
                                    rah_incoming_damage,
                                    base_scramble_strengths,
                                    base_core_strengths,
                                    asteroids,
                                    asteroid_templates,
                                    sde_opt,
                                    db_opt,
                                    tactical,
                                    sim_elapsed_secs,
                                    module_cooldowns,
                                    pending_notifications_opt,
                                    notify_tx_opt,
                                    weapon_cycle_start_modules,
                                    pending_missile_launches,
                                    warp_state,
                                    external_active_modules,
                                    mining_cycles,
                                    protection_registry,
                                    active_drone_miners,
                                    drone_next_ready_unix,
                                    weapon_effects, weapon_effects_needs_sqlite_hydration,
                                    weapon_effects_removed_pre_hydration, weapon_effects_seq,
                                    weapon_effects_dirty, weapon_effects_coord,
                                    ship_despawn_epochs,
                                    next_ship_despawn_epoch,
                                    combat_baseline_provenance,
                                    next_post_unlock_seq,
                                    post_unlock_shadows,
                                    ..
                                } = &mut *exec_ctx.actor_st;
                                match cmd {
                            SystemCommand::SpawnBall { ball, reply } => {
                                let ball_id = ball.id;
                                ball_spawn_tokens.remove(&ball_id);
                                combat_baseline_provenance.remove(&ball_id);
                                ball_ops::bump_ship_despawn_epoch(
                                    next_ship_despawn_epoch,
                                    ship_despawn_epochs,
                                    ball_id,
                                );
                                let was_warping = matches!(
                                    ballpark.balls.get(&ball_id).map(|b| &b.mode),
                                    Some(eve_destiny::MovementMode::Warp { .. })
                                );
                                let is_warp = matches!(ball.mode, eve_destiny::MovementMode::Warp { .. });
                                let existing_meta = ballpark.ball_slim_meta.get(&ball_id).cloned();
                                if ballpark.balls.contains_key(&ball_id) {
                                    let _ = ballpark.remove_ball(ball_id);
                                }
                                if let Some(meta) = existing_meta {
                                    ballpark.set_ball_slim_meta(ball_id, meta);
                                } else {
                                    ensure_default_slim_meta(ballpark, &ball, sde_opt);
                                }
                                if should_pin_stationary_ball(&ball, ballpark.ball_slim_meta.get(&ball_id)) {
                                    ballpark.mark_ball_non_free(ball_id, false);
                                }
                                ballpark.add_ball(ball);
                                warp_state.pending_post_warp_actions.remove(&ball_id);
                                if was_warping && !is_warp {
                                    warp_state.clear_ball(ball_id, true);
                                }
                                sync_protection_ball = Some(ball_id);
                                *spawned_checkpoint_ball = Some(ball_id);
                                sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
                                defer_reply(deferred_replies, reply, Ok(ballpark.current_tick));
                            }
                            SystemCommand::SetBallMaxVelocity { ball_id, max_velocity, reply } => {
                                defer_reply(deferred_replies, reply, ballpark.set_ball_max_velocity(ball_id, max_velocity));
                            }
                            SystemCommand::SetBallMaxVelocityCap { ball_id, cap, reply } => {
                                defer_reply(deferred_replies, reply, ballpark.set_ball_max_velocity_cap(ball_id, cap));
                            }
                            SystemCommand::ChangeSlimItem {
                                ball_id,
                                slim_meta,
                                reply,
                            } => {
                                let changed = ballpark.change_slim_item(ball_id, slim_meta);
                                if changed {
                                    sync_protection_ball = Some(ball_id);
                                    *spawned_checkpoint_ball = Some(ball_id);
                                }
                                defer_reply(deferred_replies, reply, changed);
                            }
                            SystemCommand::SetBallWormholeStages {
                                ball_id,
                                wormhole_age,
                                wormhole_size,
                                reply,
                            } => {
                                let changed = ballpark.set_ball_wormhole_stages(
                                    ball_id,
                                    wormhole_age,
                                    wormhole_size,
                                );
                                defer_reply(deferred_replies, reply, changed);
                            }
                            SystemCommand::GetBallSlimItem { ball_id, reply } => {
                                let slim = ballpark.balls.get(&ball_id).map(|b| {
                                    let meta = eve_destiny::wire::resolve_slim_item_meta(
                                        Some(ballpark),
                                        b,
                                    );
                                    eve_destiny::wire::encode_slim_item_with_park(
                                        Some(ballpark),
                                        b,
                                        &meta,
                                    )
                                });
                                defer_reply(deferred_replies, reply, slim);
                            }
                            SystemCommand::SpawnAsteroid { asteroid, ball, reply } => {
                                let ball_id = asteroid.asteroid_id;
                                if asteroids.contains_key(&ball_id) {
                                    defer_reply(deferred_db_replies, reply, Ok(ball_id));
                                    return true;
                                }
                                let mut ast_ball = ball;
                                SystemHandle::spawn_asteroid_ball_in_ballpark(
                                    ballpark,
                                    &sde_opt,
                                    &mut ast_ball,
                                );
                                if db_opt.is_some() {
                                    post_unlock_ops.push(
                                        post_unlock::PostUnlockIntent::BeltAsteroidInsertIfAbsent(
                                            eve_db::AsteroidRecord {
                                                asteroid_id: ball_id,
                                                belt_id: asteroid.belt_id,
                                                type_id: ast_ball.type_id,
                                                solar_system_id,
                                                position: (
                                                    ast_ball.position.x,
                                                    ast_ball.position.y,
                                                    ast_ball.position.z,
                                                ),
                                                quantity: i64::try_from(asteroid.remaining_units)
                                                    .unwrap_or(i64::MAX),
                                                initial_quantity: i64::try_from(
                                                    asteroid.initial_units,
                                                )
                                                .unwrap_or(i64::MAX),
                                                radius: ast_ball.radius,
                                            },
                                        ),
                                    );
                                }
                                if asteroid.belt_id > 0 {
                                    asteroid_templates.insert(ball_id, (asteroid.clone(), ast_ball));
                                }
                                asteroids.insert(ball_id, asteroid);
                                sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
                                defer_reply(deferred_db_replies, reply, Ok(ball_id));
                            }
                            SystemCommand::MineAsteroid {
                                asteroid_id,
                                requested_units,
                                waste_probability,
                                persist_db,
                                reply,
                            } => {
                                let res = belts::handle_mine_asteroid_collecting(
                                    solar_system_id,
                                    asteroid_id,
                                    requested_units,
                                    waste_probability,
                                    persist_db,
                                    ballpark,
                                    asteroids,
                                    mechanic_rng,
                                    db_opt,
                                    &belt_interval_atomic,
                                    &downtime_utc_atomic,
                                    post_unlock_ops,
                                );
                                sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
                                defer_reply(deferred_db_replies, reply, res);
                            }
                            SystemCommand::GetAsteroidState { asteroid_id, reply } => {
                                defer_reply(deferred_replies, reply, asteroids.get(&asteroid_id).cloned());
                            }
                            SystemCommand::PopulateAsteroids { reply } => {
                                let first_sde_belt_ast_id =
                                    crate::system_actor::belts::belt_asteroid_base_id(solar_system_id);
                                let mut populated = if !asteroid_templates.contains_key(&first_sde_belt_ast_id) {
                                    if let Some(sde) = &sde_opt {
                                        let spawned = populate_asteroid_belt_entities(ballpark, solar_system_id, sde);
                                        let reconciled = belts::reconcile_spawned_belt_asteroids_collecting(
                                            ballpark,
                                            solar_system_id,
                                            spawned,
                                            asteroids,
                                            asteroid_templates,
                                            db_opt,
                                            belt_interval_atomic.load(std::sync::atomic::Ordering::Relaxed),
                                            downtime_utc_atomic.load(std::sync::atomic::Ordering::Relaxed),
                                            post_unlock_ops,
                                        );
                                        let newly_added_balls: Vec<Ball> = reconciled
                                            .iter()
                                            .filter(|a| !a.depleted)
                                            .filter_map(|a| ballpark.balls.get(&a.asteroid_id).cloned())
                                            .collect();
                                        if !newly_added_balls.is_empty() {
                                            ballpark.queue_event_for_all_grid_observers(
                                                None,
                                                &DestinyEvent::AddBalls2 {
                                                    balls: newly_added_balls,
                                                },
                                            );
                                        }
                                        reconciled
                                    } else {
                                        Vec::new()
                                    }
                                } else {
                                    Vec::new()
                                };
                                for ast in asteroids.values() {
                                    if !populated.iter().any(|p| p.asteroid_id == ast.asteroid_id) {
                                        populated.push(ast.clone());
                                    }
                                }
                                populated.sort_by_key(|a| a.asteroid_id);
                                sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
                                defer_reply(deferred_db_replies, reply, populated);
                            }
                            SystemCommand::GetSetState {
                                observer_ball_id,
                                reply,
                            } => {
                                let res = get_set_state_in_actor(
                                    ballpark,
                                    solar_system_id,
                                    observer_ball_id,
                                    None,
                                    last_visible_stamp_actor,
                                    broadcast_seq_gate_actor,
                                )
                                .map(|(tick, payload, update_list, _seq)| {
                                    (tick, payload, update_list)
                                });
                                defer_reply(deferred_replies, reply, res);
                            }
                            SystemCommand::GetSetStateWithSeq {
                                observer_ball_id,
                                min_stamp,
                                reply,
                            } => {
                                let res = get_set_state_in_actor(
                                    ballpark,
                                    solar_system_id,
                                    observer_ball_id,
                                    min_stamp,
                                    last_visible_stamp_actor,
                                    broadcast_seq_gate_actor,
                                );
                                defer_reply(deferred_replies, reply, res);
                            }
                            SystemCommand::DrainObserverUpdates {
                                observer_ball_id,
                                reply,
                            } => {
                                let (tick, events, pyrep, _seq, slim_changed) =
                                    drain_observer_updates_in_actor(
                                        ballpark,
                                        db_opt,
                                        observer_ball_id,
                                        None,
                                        last_visible_stamp_actor,
                                        last_fx_stamp_actor,
                                        broadcast_seq_gate_actor,
                                    );
                                *cmd_slim_changed |= slim_changed;
                                defer_reply(deferred_replies, reply, (tick, events, pyrep));
                            }
                            SystemCommand::DrainObserverUpdatesWithSeq {
                                observer_ball_id,
                                min_stamp,
                                reply,
                            } => {
                                let (tick, events, pyrep, seq, slim_changed) =
                                    drain_observer_updates_in_actor(
                                        ballpark,
                                        db_opt,
                                        observer_ball_id,
                                        min_stamp,
                                        last_visible_stamp_actor,
                                        last_fx_stamp_actor,
                                        broadcast_seq_gate_actor,
                                    );
                                *cmd_slim_changed |= slim_changed;
                                defer_reply(deferred_replies, reply, (tick, events, pyrep, seq));
                            }
                            SystemCommand::StepManual { dt, reply } => {
                                *pending_step = Some((dt, StepReply::Full(reply)));
                            }
                            SystemCommand::StepManualTickOnly { dt, reply } => {
                                *pending_step = Some((dt, StepReply::TickOnly(reply)));
                            }
                            SystemCommand::FlushConditionCheckpoint { reply } => {
                                *flush_checkpoint_reply = Some(reply);
                            }
                            SystemCommand::SetCapacitor { ball_id, capacitor, reply } => {
                                if !ballpark.balls.contains_key(&ball_id) {
                                    defer_reply(deferred_replies, reply, Err(format!("Ball {ball_id} is not in space")));
                                    return true;
                                }
                                let Some(cs) = ballpark.combat_states.get_mut(&ball_id) else {
                                    defer_reply(deferred_replies, reply, Err(format!("Ball {ball_id} has no combat state")));
                                    return true;
                                };
                                cs.capacitor = capacitor;
                                if db_opt.is_some() {
                                    post_unlock_ops.push_ship_combat_hp(post_unlock::CombatHpDbUpdate {
                                        ball_id,
                                        combat_state: cs.clone(),
                                        expected_system: Some(solar_system_id),
                                        require_persisted_entity: true,
                                    });
                                }
                                defer_reply(deferred_db_replies, reply, Ok(()));
                            }
                            SystemCommand::HealCombatState { ball_id, reply } => {
                                if !ballpark.balls.contains_key(&ball_id) {
                                    defer_reply(deferred_replies, reply, Err(format!("Ball {ball_id} is not in space")));
                                    return true;
                                }
                                let grid_id = ballpark.ball_grid_ids.get(&ball_id).copied();
                                let Some(cs) = ballpark.combat_states.get_mut(&ball_id) else {
                                    defer_reply(deferred_replies, reply, Err(format!("Ball {ball_id} has no combat state")));
                                    return true;
                                };
                                cs.shield_hp = cs.max_shield_hp;
                                cs.armor_hp = cs.max_armor_hp;
                                cs.structure_hp = cs.max_structure_hp;
                                cs.capacitor = cs.max_capacitor;
                                let cloned = cs.clone();
                                // Queue authoritative Destiny `OnDamageStateChange` / `OnFleetDamageStateChange`
                                // (`[1.0, 1.0, 1.0]`) in the ballpark so V24 in-space clients receive `DoDestinyUpdate`
                                // when `/heal` restores ship HP (standalone MachoNet `OnDamageStateChange` is suppressed).
                                ballpark.emit_damage_and_destruction_events(
                                    ball_id, grid_id, 1.0, 1.0, 1.0, false,
                                );
                                if db_opt.is_some() {
                                    post_unlock_ops.push_ship_combat_hp(post_unlock::CombatHpDbUpdate {
                                        ball_id,
                                        combat_state: cloned.clone(),
                                        expected_system: Some(solar_system_id),
                                        require_persisted_entity: false,
                                    });
                                }
                                defer_reply(deferred_db_replies, reply, Ok(cloned));
                            }
                            SystemCommand::RepairCombatState {
                                ball_id,
                                hull_heal,
                                armor_heal,
                                shield_heal,
                                reply,
                            } => {
                                let updated = apply_repair_combat_state_in_ballpark(
                                    ballpark,
                                    ball_id,
                                    hull_heal,
                                    armor_heal,
                                    shield_heal,
                                );
                                if updated.is_some() {
                                    sync_ball_positions(
                                        ballpark,
                                        ball_positions_actor,
                                        scrambled_balls_actor,
                                    );
                                }
                                if let (true, Some(ref ucs)) = (db_opt.is_some(), &updated) {
                                    post_unlock_ops.push_ship_combat_hp(post_unlock::CombatHpDbUpdate {
                                        ball_id,
                                        combat_state: ucs.clone(),
                                        expected_system: Some(solar_system_id),
                                        require_persisted_entity: true,
                                    });
                                }
                                defer_reply(deferred_db_replies, reply, updated);
                            }
                            SystemCommand::FireWeaponCycleVolley { ship_id, module_id, reply } => {
                                let mut volley_destroyed = Vec::new();
                                let mut volley_actions = Vec::new();
                                if let Some(cycle) = active_module_cycles
                                    .iter()
                                    .find(|c| c.ship_id == ship_id && c.module_id == module_id)
                                    .cloned()
                                {
                                    weapon_cycle_start_modules.insert((ship_id, module_id));
                                    if cycle.weapon_is_guided_missile {
                                        missiles::enqueue_missile_launches_for_cycle(
                                            &cycle,
                                            ballpark,
                                            db_opt,
                                            pending_missile_launches,
                                        );
                                    } else {
                                        let next_pu_seq = next_post_unlock_seq.saturating_add(1);
                                        cycles::apply_weapon_cycle_damage_collecting(
                                            solar_system_id,
                                            &cycle,
                                            ballpark,
                                            rah_incoming_damage,
                                            sde_opt,
                                            db_opt,
                                            &mut volley_actions,
                                            &mut volley_destroyed,
                                            Some(pending_destroyed_actor),
                                            Some((&mut post_unlock_shadows.depot_reinforced_until, next_pu_seq)),
                                            post_unlock_ops,
                                        );
                                    }
                                    cycles::flush_pending_cycle_damage_notifications_with_ballpark(
                                        ballpark,
                                        sde_opt.as_deref(),
                                        db_opt.as_ref(),
                                        pending_notifications_opt.as_deref().map(|r| r as &dyn AnyRwLock<_>),
                                        notify_tx_opt.as_ref(),
                                        &mut volley_actions,
                                    );
                                    if !volley_destroyed.is_empty() {
                                        let dead_ids: Vec<BallId> =
                                            volley_destroyed.iter().map(|&(bid, _)| bid).collect();
                                        let deact_guard = deactivation_sink_hook.as_ref();
                                        cycles::teardown_attacker_locks_and_cycles_for_destroyed_balls_collecting(
                                            solar_system_id, ballpark,
                                            active_module_cycles,
                                            base_scramble_strengths,
                                            base_core_strengths,
                                            db_opt,
                                            pending_notifications_opt
                                                .as_deref()
                                                .map(|r| r as &dyn AnyRwLock<_>),
                                            notify_tx_opt.as_ref(),
                                            deact_guard,
                                            &dead_ids,
                                            post_unlock_ops,
                                        );
                                        for &dead_id in &dead_ids {
                                            external_active_modules.retain(|&(sid, _)| sid != dead_id);
                                            mining_cycles.retain(|_, c| c.ship_id != dead_id);
                                            protection_registry.remove(&dead_id);
                                            active_drone_miners.remove(&dead_id);
                                            drone_next_ready_unix.remove(&dead_id);
                                            weapon_effects::clear_removed_ball_weapon_effects_fields(
                                                weapon_effects, *weapon_effects_needs_sqlite_hydration,
                                                weapon_effects_removed_pre_hydration, weapon_effects_seq,
                                                weapon_effects_dirty, weapon_effects_coord, dead_id,
                                            );
                                        }
                                        ballpark.pending_events.retain(|ev| match ev {
                                            DestinyEvent::TargetLockFailed { target_id, .. } => {
                                                !dead_ids.contains(target_id)
                                            }
                                            DestinyEvent::OnTarget { mode, target_id, .. }
                                                if mode == "lost" =>
                                            {
                                                !dead_ids.contains(target_id)
                                            }
                                            _ => true,
                                        });
                                    }
                                    for &(target_ball_id, _) in &volley_destroyed {
                                        tactical_ballpark_helpers::on_probe_ball_removed_in_actor(
                                            ballpark,
                                            tactical,
                                            target_ball_id,
                                        );
                                        if let Some(db) = db_opt.as_ref() {
                                            space_hazard_actor_ops::on_abyssal_room_npc_destroyed_in_ballpark_collecting(
                                                ballpark, db, solar_system_id, target_ball_id, &mut *post_unlock_ops,
                                            );
                                        }
                                    }
                                    sync_ball_positions(ballpark, ball_positions_actor, scrambled_balls_actor);
                                }
                                let (checked_out_destroyed, destroyed_lease) =
                                    pending_destroyed_actor.checkout_entries(&volley_destroyed);
                                let has_post_unlock_work = !post_unlock_ops.is_empty();
                                *pending_volley = Some((
                                    reply,
                                    WeaponVolleyOutput {
                                        destroyed: checked_out_destroyed,
                                        destroyed_lease,
                                        actions: volley_actions,
                                        has_post_unlock_work,
                                    },
                                ));
                            }
                            SystemCommand::StartNaniteRepair { repair, reply } => {
                                if !active_nanite_repairs.iter().any(|r| r.ship_id == repair.ship_id && r.module_id == repair.module_id) {
                                    active_nanite_repairs.push(repair);
                                }
                                defer_reply(deferred_replies, reply, ());
                            }
                            SystemCommand::StopNaniteRepair { ship_id, module_id, reply } => {
                                let mut rem = None;
                                if let Some(pos) = active_nanite_repairs.iter().position(|r| r.ship_id == ship_id && r.module_id == module_id) {
                                    let r = active_nanite_repairs.remove(pos);
                                    let frac = (r.elapsed_s / r.duration_s.max(0.001)).clamp(0.0, 1.0);
                                    let rem_dmg = (r.initial_damage_hp * (1.0 - frac)).max(0.0);
                                    let used_units = if r.elapsed_s <= 1e-6 {
                                        0
                                    } else {
                                        ((r.paste_total_needed.max(1) as f64) * frac - 1e-9)
                                            .ceil()
                                            .clamp(0.0, r.paste_consumed_so_far as f64) as i32
                                    };
                                    let paste_refund = r.paste_consumed_so_far.saturating_sub(used_units);
                                    rem = Some((rem_dmg, paste_refund));
                                }
                                defer_reply(deferred_db_replies, reply, rem);
                            }
                            SystemCommand::CancelShipNaniteRepairs { ship_id, refund_paste } => {
                                SystemHandle::drain_ship_nanite_repairs_collecting(
                                    active_nanite_repairs,
                                    ship_id,
                                    refund_paste,
                                    post_unlock_ops,
                                );
                            }
                            SystemCommand::RecordIncomingArmorDamage { ship_id, damage, reply } => {
                                let entry = rah_incoming_damage.entry(ship_id).or_insert([0.0; 4]);
                                for (dst, src) in entry.iter_mut().zip(damage.iter()) {
                                    *dst += *src;
                                }
                                defer_reply(deferred_replies, reply, ());
                            }
                            SystemCommand::FlushPeerObserverUpdates {
                                exclude_ball_id,
                                reply,
                            } => {
                                let mut flushed = 0usize;
                                if event_tx_actor.receiver_count() > 0 {
                                    *cmd_slim_changed |= sync_player_slim_items(ballpark, db_opt);
                                    let stamp = ballpark.current_tick as u32;
                                    let ready_obs_ids: Vec<BallId> = ballpark
                                        .observer_events
                                        .iter()
                                        .filter_map(|(&obs_id, evs)| {
                                            if Some(obs_id) == exclude_ball_id
                                                || evs.is_empty()
                                                || ballpark
                                                    .pending_handoff_observers
                                                    .contains(&obs_id)
                                            {
                                                return None;
                                            }
                                            if evs
                                                .iter()
                                                .any(|ev| matches!(ev, DestinyEvent::SetState { .. }))
                                            {
                                                return None;
                                            }
                                            Some(obs_id)
                                        })
                                        .collect();
                                    if !ready_obs_ids.is_empty() {
                                        let mut observer_events = std::collections::BTreeMap::new();
                                        let mut observer_updates_pyrep =
                                            std::collections::BTreeMap::new();
                                        let mut flushed_max_stamp = u64::from(stamp);
                                        for obs_id in ready_obs_ids {
                                            let obs_evs = ballpark.drain_observer_events(obs_id);
                                            if !obs_evs.is_empty() {
                                                let fx_floor = last_visible_stamp_actor
                                                    .load(std::sync::atomic::Ordering::Acquire)
                                                    .max(last_fx_stamp_actor.load(std::sync::atomic::Ordering::Acquire))
                                                    as u32;
                                                let effective_stamp = stamp.max(fx_floor);
                                                if ballpark.balls.contains_key(&obs_id) {
                                                    ballpark.record_observer_add_stamps(
                                                        obs_id,
                                                        u64::from(effective_stamp),
                                                        &obs_evs,
                                                    );
                                                }
                                                flushed_max_stamp =
                                                    flushed_max_stamp.max(u64::from(effective_stamp));
                                                observer_updates_pyrep.insert(
                                                    obs_id,
                                                    belts::encode_destiny_updates_with_fx_floor(
                                                        stamp,
                                                        fx_floor,
                                                        &obs_evs,
                                                        Some(ballpark),
                                                        Some(last_fx_stamp_actor),
                                                    ),
                                                );
                                                observer_events.insert(obs_id, obs_evs);
                                            }
                                        }
                                        flushed = observer_events.len();
                                        if flushed > 0 {
                                            last_visible_stamp_actor.fetch_max(
                                                flushed_max_stamp,
                                                std::sync::atomic::Ordering::AcqRel,
                                            );
                                            send_tick_broadcast_sequenced_owned(
                                                event_tx_actor,
                                                broadcast_seq_gate_actor,
                                                TickBroadcast {
                                                    solar_system_id,
                                                    tick: ballpark.current_tick,
                                                    broadcast_seq: 0,
                                                    events: Vec::new(),
                                                    observer_events,
                                                    observer_updates_pyrep,
                                                },
                                            );
                                        }
                                    }
                                }
                                defer_reply(deferred_replies, reply, flushed);
                            }
                            SystemCommand::GetInterdictionLauncherLastFire { module_id, reply } => {
                                defer_reply(
                                    deferred_replies,
                                    reply,
                                    Ok(tactical.launcher_last_fire.get(&module_id).copied()),
                                );
                            }
                            SystemCommand::RecordInterdictionProbeLaunch {
                                module_id,
                                mut stamp,
                                probe,
                                pending_wubble,
                                reply,
                            } => {
                                stamp.fired_sim_s = stamp.fired_sim_s.max(*sim_elapsed_secs);
                                tactical.launcher_last_fire.insert(module_id, stamp);
                                tactical
                                    .active_interdiction_probes
                                    .insert(probe.probe_id, probe);
                                if let Some(wp) = pending_wubble {
                                    tactical.pending_wubble_probes.push(wp);
                                }
                                defer_reply(deferred_replies, reply, Ok(()));
                            }
                            SystemCommand::ClearTacticalRuntime { reply } => {
                                tactical.clear();
                                ballpark.active_wubble_multipliers.clear();
                                defer_reply(deferred_replies, reply, Ok(()));
                            }
                            SystemCommand::AdvanceSimElapsedSecs { sim_s, reply } => {
                                if advance_sim_elapsed_secs_parts(
                                    sim_elapsed_secs,
                                    module_cooldowns,
                                    tactical,
                                    sim_s,
                                ) {
                                    sim_elapsed_secs_bits_actor.store(
                                        (*sim_elapsed_secs).to_bits(),
                                        std::sync::atomic::Ordering::Release,
                                    );
                                }
                                defer_reply(deferred_replies, reply, Ok(()));
                            }
                            #[cfg(test)]
                            SystemCommand::InsertActiveWubbleDebuff {
                                ship_id,
                                debuff,
                                reply,
                            } => {
                                tactical.active_wubble_debuffs.insert(ship_id, debuff);
                                defer_reply(deferred_replies, reply, Ok(()));
                            }
                            _ => unreachable!("handled by system_actor command submodules"),
                                }
                            }
                            if let Some(bid) = sync_protection_ball {
                                protection::sync_ball_protection_in_actor(
                                    exec_ctx.ballpark,
                                    exec_ctx.actor_st,
                                    bid,
                                );
                            }
    false
}

pub(in crate::system_actor) fn advance_sim_elapsed_secs_parts(
    sim_elapsed_secs: &mut f64,
    module_cooldowns: &mut module_cooldowns::ActorModuleCooldownState,
    tactical: &mut crate::system_actor::npc_tactical_state_types::TacticalSystemRuntime,
    sim_s: f64,
) -> bool {
    if !(sim_s.is_finite() && sim_s > *sim_elapsed_secs) {
        return false;
    }
    let delta = sim_s - *sim_elapsed_secs;
    *sim_elapsed_secs = sim_s;
    for entry in module_cooldowns.reactivation_cooldowns.values_mut() {
        if entry.recorded_sys_sim_s.is_finite() {
            entry.recorded_sys_sim_s += delta;
        }
    }
    for deadline in module_cooldowns.reload_sim_deadlines.values_mut() {
        if deadline.sim_start_s.is_finite() {
            deadline.sim_start_s += delta;
        }
        if deadline.sim_deadline_s.is_finite() {
            deadline.sim_deadline_s += delta;
        }
    }
    for stamp in tactical.launcher_last_fire.values_mut() {
        if stamp.fired_sim_s.is_finite() {
            stamp.fired_sim_s += delta;
        }
    }
    true
}

pub(in crate::system_actor) fn advance_sim_elapsed_secs_in_state(
    actor_st: &mut SystemActorState,
    sim_s: f64,
) -> bool {
    advance_sim_elapsed_secs_parts(
        &mut actor_st.sim_elapsed_secs,
        &mut actor_st.module_cooldowns,
        &mut actor_st.tactical,
        sim_s,
    )
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn execute_one_actor_command(
    env: &mut ActorCmdExecEnv<'_>,
    post_unlock_tx_ref: Option<&tokio::sync::mpsc::UnboundedSender<post_unlock::PostUnlockMsg>>,
    mut cmd: SystemCommand,
    from_post_unlock_callback: bool,
    batch_view_dirty: &mut bool,
    batch_deferred_replies: &mut Vec<Box<dyn FnOnce() + Send>>,
    batch_deferred_db_replies: &mut Vec<Box<dyn FnOnce() + Send>>,
    batch_unsent_direct_items: &mut Vec<post_unlock::PostUnlockWorkItem>,
    batch_deliveries: &mut Vec<(PendingActorDelivery, Option<commands::ParkedActorReply>)>,
) {
    let solar_system_id = env.solar_system_id;
    let parked_reply = cmd.park_reply_for_unwind();
    let cmd_may_mutate_view = cmd.may_mutate_system_view();
    let (raw_hook_cmd, post_hook_cmd) = ewar_cooldowns::read_deactivation_hooks(
        env.module_deactivation_hook_actor,
        env.module_deactivation_post_unlock_hook_actor,
    );
    let deactivation_sink_hook =
        ewar_cooldowns::active_sink_hook(raw_hook_cmd.as_ref(), post_hook_cmd.as_ref());
    let cur_tidi_cmd = celestials::clamp_tidi_factor_bits(env.tidi_factor_bits_actor);
    let mut deferred_replies: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    let mut deferred_db_replies: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    let cmd_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        #[cfg(any(test, feature = "testkit"))]
        let countdown_hit = {
            let rem = env
                .panic_on_command_countdown_actor
                .load(std::sync::atomic::Ordering::SeqCst);
            if rem > 0 {
                env.panic_on_command_countdown_actor
                    .store(rem - 1, std::sync::atomic::Ordering::SeqCst);
            }
            rem == 1
        };
        #[cfg(any(test, feature = "testkit"))]
        let should_panic = env
            .panic_next_command_actor
            .swap(false, std::sync::atomic::Ordering::SeqCst)
            || countdown_hit;
        #[cfg(any(test, feature = "testkit"))]
        if should_panic {
            panic!("injected SystemActor command panic for #841 supervision test");
        }
        #[cfg(any(test, feature = "testkit"))]
        let testkit_panic =
            std::mem::take(&mut env.actor_state_actor.panic_next_command_for_testkit);
        #[cfg(not(any(test, feature = "testkit")))]
        let testkit_panic = false;
        if testkit_panic {
            panic!("injected SystemActor command panic for testkit transition rollback test");
        }
        let mut cmd_post_unlock_ops = post_unlock::PostUnlockOps::default();
        let mut cmd_slim_changed = false;
        let (
            deact_mutated_actor,
            handled_view_and_deact_actor,
            actor_delivery_out,
            unsent_for_db_waiter,
        ): (
            bool,
            bool,
            Option<PendingActorDelivery>,
            Option<post_unlock::PostUnlockWorkItem>,
        ) = {
            let ballpark = &mut *env.ballpark_actor;
            let actor_st = &mut *env.actor_state_actor;
            post_unlock::prune_actor_shadows_for_cmd(
                solar_system_id,
                actor_st,
                env.completed_post_unlock_seq_actor,
            );
            if cur_tidi_cmd < 0.999_999 {
                env.cooldown_persist_gate_actor.mark_tidi_history();
                actor_st.has_tidi_history = true;
            } else if env.cooldown_persist_gate_actor.has_tidi_history() {
                actor_st.has_tidi_history = true;
            }
            let mut handled_view_and_deact_actor = false;
            let out = (|| -> Option<PendingActorDelivery> {
                let mut pending_step: Option<(f64, StepReply)> = None;
                let mut pending_volley: Option<(
                    tokio::sync::oneshot::Sender<WeaponVolleyOutput>,
                    WeaponVolleyOutput,
                )> = None;
                let mut pending_fast_forward: Option<(
                    tokio::sync::oneshot::Sender<FastForwardOutput>,
                    FastForwardOutput,
                )> = None;
                let mut spawned_checkpoint_ball: Option<BallId> = None;
                let mut removed_checkpoint_ball: Option<BallId> = None;
                let mut flush_checkpoint_reply: Option<tokio::sync::oneshot::Sender<usize>> = None;
                let mut exec_ctx = ActorExecCtx {
                    solar_system_id,
                    ballpark,
                    actor_st,
                    ball_spawn_tokens: &mut *env.ball_spawn_tokens,
                    last_active_totals: &mut *env.last_active_totals,
                    deferred_replies: &mut deferred_replies,
                    deferred_db_replies: &mut deferred_db_replies,
                    post_unlock_ops: &mut cmd_post_unlock_ops,
                    spawned_checkpoint_ball: &mut spawned_checkpoint_ball,
                    removed_checkpoint_ball: &mut removed_checkpoint_ball,
                    ball_positions_actor: env.ball_positions_actor,
                    scrambled_balls_actor: env.scrambled_balls_actor,
                    warp_stopped_at_actor: env.warp_stopped_at_actor,
                    active_module_ships_actor: env.active_module_ships_actor,
                    module_deactivation_hook_actor: env.module_deactivation_hook_actor,
                    raw_deact_hook: &raw_hook_cmd,
                    post_deact_hook: &post_hook_cmd,
                    deactivation_sink_hook: &deactivation_sink_hook,
                    cmd_tx_weak: env.cmd_tx_weak_actor,
                    handled_view_and_deact: false,
                    target_lock_completed_hook_actor: env.target_lock_completed_hook_actor,
                    tidi_factor_bits_actor: env.tidi_factor_bits_actor,
                    sim_elapsed_secs_bits_actor: env.sim_elapsed_secs_bits_actor,
                    last_visible_stamp_actor: env.last_visible_stamp_actor,
                    last_fx_stamp_actor: env.last_fx_stamp_actor,
                    broadcast_seq_gate_actor: env.broadcast_seq_gate_actor,
                    event_tx_actor: env.event_tx_actor,
                    view_tx_actor: env.view_tx_actor,
                    pending_destroyed_actor: env.pending_destroyed_actor,
                    unrebased_clock_offset_secs_actor: env.unrebased_clock_offset_secs_actor,
                    explicit_update_state_guards_actor: env.explicit_update_state_guards_actor,
                    cooldown_persist_gate_actor: env.cooldown_persist_gate_actor,
                    mechanic_rng: env.mechanic_rng,
                    post_unlock_in_flight_actor: env.post_unlock_in_flight_actor,
                    completed_post_unlock_seq_actor: env.completed_post_unlock_seq_actor,
                };
                let cmd_opt = Some(cmd)
                    .and_then(|c| protection::handle_protection_or_lifecycle_command(&mut exec_ctx, c))
                    .and_then(|c| activation_ops::handle_activation_and_movement_command(&mut exec_ctx, c))
                    .and_then(|c| cycles_tackle::handle_tackle_or_damage_command(&mut exec_ctx, c))
                    .and_then(|c| ball_ops::handle_ball_ops_command(&mut exec_ctx, c))
                    .and_then(|c| drones::handle_drone_runtime_command(&mut exec_ctx, c))
                    .and_then(|c| fighters::handle_fighter_runtime_command(&mut exec_ctx, c))
                    .and_then(|c| ewar_cooldowns::handle_ewar_and_cooldown_command(&mut exec_ctx, c))
                    .and_then(|c| weapon_effects::handle_weapon_effects_command(&mut exec_ctx, c))
                    .and_then(|c| handle_cmds::handle_sync_handle_command(&mut exec_ctx, c))
                    .and_then(|c| {
                        #[cfg(any(test, feature = "testkit"))]
                        {
                            test_seam::handle_test_access_command(&mut exec_ctx, c)
                        }
                        #[cfg(not(any(test, feature = "testkit")))]
                        {
                            Some(c)
                        }
                    });
                if let Some(cmd) = cmd_opt {
                    if handle_remaining_actor_command(
                        &mut exec_ctx,
                        cmd,
                        env.belt_interval_atomic,
                        env.downtime_utc_atomic,
                        &mut cmd_slim_changed,
                        &mut pending_step,
                        &mut pending_volley,
                        &mut pending_fast_forward,
                        &mut flush_checkpoint_reply,
                    ) {
                        return None;
                    }
                }
                #[cfg(test)]
                if env
                    .panic_after_command_guards_actor
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    panic!("injected SystemActor command panic while write guards held for #1173 test");
                }
                if let Some((dt, step_reply)) = pending_step {
                    Some(cycles_tackle::execute_pending_step_in_actor(
                        &mut exec_ctx,
                        dt,
                        step_reply,
                    ))
                } else {
                    if cmd_may_mutate_view {
                        protection::sync_active_module_ships_cache(
                            &exec_ctx.actor_st.active_module_cycles,
                            &exec_ctx.actor_st.external_active_modules,
                            exec_ctx.active_module_ships_actor,
                        );
                        if let Some(bid) = *exec_ctx.spawned_checkpoint_ball {
                            celestials::record_spawned_ball_checkpoint_baseline(
                                exec_ctx.actor_st,
                                exec_ctx.ballpark,
                                bid,
                            );
                        }
                        if let Some(bid) = *exec_ctx.removed_checkpoint_ball {
                            celestials::remove_ball_checkpoint_tracking(exec_ctx.actor_st, bid);
                        }
                    }
                    if let Some(reply) = flush_checkpoint_reply {
                        let entries = celestials::collect_all_condition_checkpoint_entries(
                            exec_ctx.actor_st,
                            exec_ctx.ballpark,
                        );
                        if !entries.is_empty() && exec_ctx.actor_st.db_opt.is_some() {
                            let written =
                                std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                            let written_reply = std::sync::Arc::clone(&written);
                            exec_ctx.post_unlock_ops.push(
                                post_unlock::PostUnlockIntent::ConditionCheckpoint {
                                    solar_system_id,
                                    entries,
                                    written_out: Some(written),
                                },
                            );
                            exec_ctx.deferred_db_replies.push(Box::new(move || {
                                let _ = reply
                                    .send(written_reply.load(std::sync::atomic::Ordering::Acquire));
                            }));
                        } else {
                            defer_reply(exec_ctx.deferred_db_replies, reply, 0);
                        }
                    }
                    if cmd_may_mutate_view && !exec_ctx.handled_view_and_deact {
                        celestials::update_system_hibernation_flag(
                            exec_ctx.actor_st,
                            exec_ctx.ballpark,
                            exec_ctx.event_tx_actor.receiver_count(),
                        );
                    }
                    handled_view_and_deact_actor = exec_ctx.handled_view_and_deact;
                    pending_volley
                        .map(|(reply, volley_out)| PendingActorDelivery::Volley(reply, volley_out))
                        .or_else(|| {
                            pending_fast_forward
                                .map(|(reply, ff_out)| PendingActorDelivery::FastForward(reply, ff_out))
                        })
                }
            })();
            let deact_mutated = if handled_view_and_deact_actor {
                false
            } else {
                let (mut_flag, next_view_opt) = finalize_reader_facing_end_of_command(
                    solar_system_id,
                    ballpark,
                    actor_st,
                    &mut cmd_post_unlock_ops,
                    raw_hook_cmd.clone(),
                    post_hook_cmd.clone(),
                    env.cooldown_persist_gate_actor,
                    env.cmd_tx_weak_actor,
                    env.tidi_factor_bits_actor,
                    false,
                );
                if let Some(next_view) = next_view_opt {
                    celestials::send_view_preserving_atomic_tidi(
                        env.view_tx_actor,
                        env.tidi_factor_bits_actor,
                        Some(env.pending_cold_probes_actor),
                        next_view,
                    );
                }
                mut_flag
            };
            let unsent_for_db_waiter = post_unlock::enqueue_actor_cmd_post_unlock_ops(
                actor_st,
                post_unlock_tx_ref,
                env.post_unlock_in_flight_actor,
                cmd_post_unlock_ops,
                !deferred_db_replies.is_empty(),
            );
            (
                deact_mutated,
                handled_view_and_deact_actor,
                out,
                unsent_for_db_waiter,
            )
        };
        (
            cmd_slim_changed,
            deact_mutated_actor,
            handled_view_and_deact_actor,
            unsent_for_db_waiter,
            actor_delivery_out,
        )
    }));
    match cmd_outcome {
        Ok((
            cmd_slim_changed,
            deact_mutated_actor,
            handled_view_and_deact_actor,
            unsent_for_db_waiter,
            actor_delivery_out,
        )) => {
            if handled_view_and_deact_actor {
                *batch_view_dirty = false;
            } else if cmd_may_mutate_view || cmd_slim_changed || deact_mutated_actor {
                *batch_view_dirty = true;
            }
            if let Some(delivery) = actor_delivery_out {
                batch_deliveries.push((delivery, parked_reply));
            } else if from_post_unlock_callback {
                batch_deferred_replies.extend(deferred_replies);
                batch_deferred_replies.extend(deferred_db_replies);
                if let Some(parked) = parked_reply {
                    batch_deferred_replies
                        .push(Box::new(move || parked.forward(solar_system_id)));
                }
            } else {
                if !deferred_db_replies.is_empty() {
                    if let Some(parked) = parked_reply {
                        deferred_db_replies
                            .push(Box::new(move || parked.forward(solar_system_id)));
                    }
                } else if let Some(parked) = parked_reply {
                    deferred_replies.push(Box::new(move || parked.forward(solar_system_id)));
                }
                batch_deferred_replies.extend(deferred_replies);
                batch_deferred_db_replies.extend(deferred_db_replies);
            }
            batch_unsent_direct_items.extend(unsent_for_db_waiter);
        }
        Err(panic_payload) => {
            recover_reader_facing_state_after_panic(
                solar_system_id,
                env.ballpark_actor,
                env.actor_state_actor,
                env.ball_positions_actor,
                env.scrambled_balls_actor,
                env.active_module_ships_actor,
                raw_hook_cmd,
                post_hook_cmd,
                env.cooldown_persist_gate_actor,
                env.cmd_tx_weak_actor,
                env.tidi_factor_bits_actor,
                env.sim_elapsed_secs_bits_actor,
                env.view_tx_actor,
                env.event_tx_actor.receiver_count(),
            );
            *batch_view_dirty = false;
            let panic_count = env
                .command_panics_actor
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                + 1;
            let msg = panic_payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("non-string panic payload");
            tracing::error!(
                solar_system_id,
                panic_count,
                panic = %msg,
                "SystemActor caught panic while handling command; continuing actor loop"
            );
            drop(deferred_replies);
            drop(deferred_db_replies);
            drop(parked_reply);
        }
    }
}

#[inline(never)]
fn execute_actor_cmd_batch(
    env: &mut ActorCmdExecEnv<'_>,
    post_unlock_tx_ref: Option<&tokio::sync::mpsc::UnboundedSender<post_unlock::PostUnlockMsg>>,
    cmd_batch: Vec<SystemCommand>,
    from_post_unlock_callback: bool,
) -> Option<tokio::sync::oneshot::Sender<()>> {
    let solar_system_id = env.solar_system_id;
    let mut batch_shutdown_reply = None;
    let mut batch_view_dirty = false;
    let mut batch_deferred_replies: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    let mut batch_deferred_db_replies: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    let mut batch_unsent_direct_items: Vec<post_unlock::PostUnlockWorkItem> = Vec::new();
    let mut batch_deliveries: Vec<(PendingActorDelivery, Option<commands::ParkedActorReply>)> =
        Vec::new();
    for cmd in cmd_batch {
        if let SystemCommand::ShutdownActor { reply } = cmd {
            batch_shutdown_reply = Some(reply);
            break;
        }
        if cmd.is_cancelled_spawn_with_meta() {
            continue;
        }
        execute_one_actor_command(
            env,
            post_unlock_tx_ref,
            cmd,
            from_post_unlock_callback,
            &mut batch_view_dirty,
            &mut batch_deferred_replies,
            &mut batch_deferred_db_replies,
            &mut batch_unsent_direct_items,
            &mut batch_deliveries,
        );
    }
    if batch_view_dirty {
        let next_view = build_next_system_view(
            env.ballpark_actor,
            env.actor_state_actor,
            env.tidi_factor_bits_actor,
        );
        celestials::send_view_preserving_atomic_tidi(
            env.view_tx_actor,
            env.tidi_factor_bits_actor,
            Some(env.pending_cold_probes_actor),
            next_view,
        );
    }
    weapon_effects::flush_actor_weapon_effects(
        solar_system_id,
        env.ballpark_actor,
        env.actor_state_actor,
        env.view_tx_actor,
        env.tidi_factor_bits_actor,
        env.event_tx_actor.receiver_count(),
        env.db_opt_actor.as_deref(),
        post_unlock_tx_ref.map(|tx| (tx, env.post_unlock_in_flight_actor)),
        false,
    );
    flush_actor_active_drones_with(
        solar_system_id,
        env.drone_hydration_actor,
        env.ballpark_actor,
        env.actor_state_actor,
        env.view_tx_actor,
        env.tidi_factor_bits_actor,
        env.event_tx_actor,
        false,
    );
    if !from_post_unlock_callback && !batch_deferred_replies.is_empty() {
        let has_pending_actions = !env
            .post_unlock_actions_actor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            || env
                .post_unlock_actions_in_flight_actor
                .load(std::sync::atomic::Ordering::SeqCst)
                > 0
            || env.post_unlock_fallback_actor.has_pending_work();
        if has_pending_actions {
            batch_deferred_db_replies.append(&mut batch_deferred_replies);
        }
    }
    for send_reply in batch_deferred_replies {
        send_reply();
    }
    if !batch_unsent_direct_items.is_empty() {
        env.post_unlock_fallback_actor.enqueue_unsent_or_barrier(
            post_unlock::UnsentFallbackCtx {
                post_commit_targets: env.post_commit_targets_actor.clone(),
                completed_post_unlock_seq: Arc::clone(env.completed_post_unlock_seq_actor),
                deact_lock: Arc::clone(env.module_deactivation_hook_actor),
                lock_lock: Arc::clone(env.target_lock_completed_hook_actor),
                actor_rt_handle: Some(env.actor_rt_handle_actor.clone()),
            },
            Arc::clone(env.post_unlock_actions_actor),
            Arc::clone(env.post_unlock_actions_in_flight_actor),
            Arc::clone(env.command_panics_actor),
            batch_unsent_direct_items,
            batch_deferred_db_replies,
        );
    } else if !batch_deferred_db_replies.is_empty() {
        let barrier_item = post_unlock::PostUnlockWorkItem {
            db_opt: None,
            sde_opt: None,
            ops: post_unlock::PostUnlockOps::default(),
            replies: batch_deferred_db_replies,
            in_flight_guard: None,
            work_seq: 0,
        };
        let unsent_opt = match post_unlock_tx_ref {
            Some(tx) => post_unlock::send_post_unlock_item(
                tx,
                env.post_unlock_in_flight_actor,
                barrier_item,
            )
            .err(),
            None => Some(barrier_item),
        };
        if let Some(unsent) = unsent_opt {
            if let Some(immediate_replies) = env.post_unlock_fallback_actor.enqueue_barrier_if_busy(
                post_unlock::UnsentFallbackCtx {
                    post_commit_targets: env.post_commit_targets_actor.clone(),
                    completed_post_unlock_seq: Arc::clone(env.completed_post_unlock_seq_actor),
                    deact_lock: Arc::clone(env.module_deactivation_hook_actor),
                    lock_lock: Arc::clone(env.target_lock_completed_hook_actor),
                    actor_rt_handle: Some(env.actor_rt_handle_actor.clone()),
                },
                Arc::clone(env.post_unlock_actions_actor),
                Arc::clone(env.post_unlock_actions_in_flight_actor),
                Arc::clone(env.command_panics_actor),
                unsent.replies,
            ) {
                for send_reply in immediate_replies {
                    send_reply();
                }
            }
        }
    }
    for (actor_delivery, parked_reply) in batch_deliveries {
        let delivery_outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            if env
                .panic_after_destruction_actor
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                panic!("injected post-destruction SystemActor step panic for #1168 test");
            }
            #[cfg(test)]
            {
                let hook = env
                    .before_step_reply_hook_actor
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            match actor_delivery {
                PendingActorDelivery::Step(step_reply, step_out) => match step_reply {
                    StepReply::Full(reply) | StepReply::TickOnly(reply) => {
                        if let Err(unsent_step_out) = reply.send(step_out) {
                            let retained_count = unsent_step_out.destroyed_balls.len();
                            let step_tick = unsent_step_out.tick;
                            drop(unsent_step_out);
                            if retained_count > 0 {
                                tracing::warn!(
                                    solar_system_id,
                                    tick = step_tick,
                                    retained_destroyed_balls = retained_count,
                                    "SystemActor step reply receiver dropped; destroyed_balls lease rolled back to pending outbox"
                                );
                            }
                        }
                    }
                },
                PendingActorDelivery::Volley(reply, volley_out) => {
                    if let Err(unsent_volley_out) = reply.send(volley_out) {
                        let retained_count = unsent_volley_out.destroyed.len();
                        drop(unsent_volley_out);
                        if retained_count > 0 {
                            tracing::warn!(
                                solar_system_id,
                                retained_destroyed_balls = retained_count,
                                "SystemActor volley reply receiver dropped; destroyed_balls lease rolled back to pending outbox"
                            );
                        }
                    }
                }
                PendingActorDelivery::FastForward(reply, ff_out) => {
                    if let Err(unsent_ff_out) = reply.send(ff_out) {
                        let retained_count = unsent_ff_out.destroyed_balls.len();
                        drop(unsent_ff_out);
                        if retained_count > 0 {
                            tracing::warn!(
                                solar_system_id,
                                retained_destroyed_balls = retained_count,
                                "SystemActor fast_forward reply receiver dropped; destroyed_balls lease rolled back to pending outbox"
                            );
                        }
                    }
                }
            }
        }));
        match delivery_outcome {
            Ok(()) => {
                if let Some(parked) = parked_reply {
                    parked.forward(solar_system_id);
                }
            }
            Err(panic_payload) => {
                let panic_count = env
                    .command_panics_actor
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                    + 1;
                let msg = panic_payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic_payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("non-string panic payload");
                tracing::error!(
                    solar_system_id,
                    panic_count,
                    panic = %msg,
                    "SystemActor caught panic while delivering reply; continuing actor loop"
                );
                drop(parked_reply);
            }
        }
    }
    flush_actor_active_drones_with(
        solar_system_id,
        env.drone_hydration_actor,
        env.ballpark_actor,
        env.actor_state_actor,
        env.view_tx_actor,
        env.tidi_factor_bits_actor,
        env.event_tx_actor,
        false,
    );
    batch_shutdown_reply
}

/// Lock-free RAII guard releasing a system's in-flight physics-step slot upon completion or panic.
pub(crate) struct PhysicsStepGuard(Arc<std::sync::atomic::AtomicBool>);

impl Drop for PhysicsStepGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

pub(in crate::system_actor) use lifecycle_sm::PreparedSystemActivation;

#[allow(clippy::too_many_arguments)]
fn write_non_live_cold_probes<V>(
    sys_guard: &lifecycle_sm::SystemsReadGuard<'_>,
    cold_lock: &RankedRwLock<ColdProbeStore<V>, RANK_LEAF>,
    epoch_atomic: &std::sync::atomic::AtomicU64,
    cold_epoch_atomic: &std::sync::atomic::AtomicU64,
    seq_refs: Option<&ScannerProbeSeqRefs>,
    replace_epoch: u64,
    dispatched_live: &HashMap<SolarSystemId, u64>,
    by_sys: HashMap<SolarSystemId, V>,
    is_empty_fn: fn(&V) -> bool,
) {
    let _seq_guard = seq_refs.map(ScannerProbeSeqRefs::enter);
    let mut cold = cold_lock.write().unwrap_or_else(|e| e.into_inner());
    if epoch_atomic.load(std::sync::atomic::Ordering::Acquire) != replace_epoch {
        return;
    }
    let is_slot_live = |sys_id| {
        sys_guard
            .get(&sys_id)
            .is_some_and(|s| matches!(s.probe_slot_access(), lifecycle_sm::ProbeSlotAccess::Live(_)))
    };
    cold.by_system
        .retain(|&sys_id, _| dispatched_live.contains_key(&sys_id) || is_slot_live(sys_id));
    for (sys_id, sys_probes) in by_sys {
        if !is_empty_fn(&sys_probes) && !dispatched_live.contains_key(&sys_id) && !is_slot_live(sys_id) {
            cold.by_system.insert(sys_id, sys_probes);
        }
    }
    let prev_global = cold_epoch_atomic.load(std::sync::atomic::Ordering::Acquire);
    cold.system_epochs.retain(|&sys_id, ep| {
        *ep > replace_epoch || dispatched_live.contains_key(&sys_id) || is_slot_live(sys_id)
    });
    for &sys_id in dispatched_live
        .keys()
        .chain(sys_guard.keys().filter(|&&id| is_slot_live(id)))
    {
        let prev_eff = cold.system_epochs.get(&sys_id).copied().unwrap_or(prev_global);
        if prev_eff < replace_epoch {
            cold.system_epochs
                .insert(sys_id, prev_eff.min(replace_epoch.saturating_sub(1)));
        }
    }
    cold_epoch_atomic.store(replace_epoch, std::sync::atomic::Ordering::Release);
}

#[allow(clippy::too_many_arguments)]
fn recover_closed_probe_replace_cmd<V: Send + 'static>(
    sys_id: SolarSystemId,
    systems_weak: std::sync::Weak<RankedRwLock<HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>, RANK_SYSTEM_REGISTRY>>,
    cold_map: Arc<RankedRwLock<ColdProbeStore<V>, RANK_LEAF>>,
    replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    cold_epoch_atomic: Arc<std::sync::atomic::AtomicU64>,
    seq_refs: Option<ScannerProbeSeqRefs>,
    mut probes: V,
    cmd_epoch: u64,
    mut hops_left: u8,
    is_empty_fn: fn(&V) -> bool,
    make_cmd: fn(V, u64) -> SystemCommand,
    extract_cmd: fn(SystemCommand) -> Option<V>,
    make_recovery: fn(
        SolarSystemId,
        std::sync::Weak<RankedRwLock<HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>, RANK_SYSTEM_REGISTRY>>,
        Arc<RankedRwLock<ColdProbeStore<V>, RANK_LEAF>>,
        Arc<std::sync::atomic::AtomicU64>,
        Arc<std::sync::atomic::AtomicU64>,
        Option<ScannerProbeSeqRefs>,
        u8,
    ) -> Box<dyn FnOnce(SystemCommand) + Send + 'static>,
) {
    loop {
        if replace_epoch.load(std::sync::atomic::Ordering::Acquire) != cmd_epoch {
            return;
        }
        let Some(systems) = systems_weak.upgrade() else {
            return;
        };
        let sys_guard = lifecycle_sm::read_systems_slot_map_from(&systems);
        if replace_epoch.load(std::sync::atomic::Ordering::Acquire) != cmd_epoch {
            return;
        }
        if let Some(lifecycle_sm::ProbeSlotAccess::Live(handle)) =
            sys_guard.get(&sys_id).map(|s| s.probe_slot_access())
        {
            let live_handle = handle.clone();
            drop(sys_guard);
            drop(systems);
            let cmd = make_cmd(probes, cmd_epoch);
            match live_handle.try_send_actor_cmd(cmd) {
                Ok(()) => return,
                Err(tokio::sync::mpsc::error::TrySendError::Closed(ret_cmd)) => {
                    let Some(p) = extract_cmd(ret_cmd) else {
                        return;
                    };
                    probes = p;
                    if hops_left == 0 {
                        return;
                    }
                    hops_left -= 1;
                    continue;
                }
                Err(tokio::sync::mpsc::error::TrySendError::Full(ret_cmd)) => {
                    if hops_left == 0 {
                        return;
                    }
                    let on_closed = make_recovery(
                        sys_id,
                        systems_weak,
                        cold_map,
                        replace_epoch,
                        cold_epoch_atomic,
                        seq_refs,
                        hops_left - 1,
                    );
                    if let Some(rt) = live_handle
                        .actor_rt_handle
                        .clone()
                        .or_else(|| tokio::runtime::Handle::try_current().ok())
                    {
                        let tx = live_handle.cmd_tx.clone();
                        rt.spawn(async move {
                            if let Err(tokio::sync::mpsc::error::SendError(cmd)) =
                                tx.send(ret_cmd).await
                            {
                                on_closed(cmd);
                            }
                        });
                        return;
                    }
                    let held = held_lock_ranks();
                    if held.iter().any(|&r| r >= RANK_LEAF) {
                        return;
                    }
                    let tx = live_handle.cmd_tx.clone();
                    live_handle.enqueue_post_unlock_action(Box::new(move || {
                        if let Ok(rt) = tokio::runtime::Handle::try_current() {
                            rt.spawn(async move {
                                if let Err(tokio::sync::mpsc::error::SendError(cmd)) =
                                    tx.send(ret_cmd).await
                                {
                                    on_closed(cmd);
                                }
                            });
                        } else if let Err(tokio::sync::mpsc::error::SendError(cmd)) =
                            tx.blocking_send(ret_cmd)
                        {
                            on_closed(cmd);
                        }
                    }));
                    return;
                }
            }
        }
        let pending_gate = match sys_guard.get(&sys_id) {
            Some(lifecycle_sm::SystemLifecycleSlot::Loading { gate, .. })
            | Some(lifecycle_sm::SystemLifecycleSlot::Publishing { gate, .. })
                if gate.is_pending() =>
            {
                Some(Arc::clone(gate))
            }
            Some(slot) => match slot.probe_slot_access() {
                lifecycle_sm::ProbeSlotAccess::Flushing(gate) => Some(Arc::clone(gate)),
                _ => None,
            },
            None => None,
        };
        if let Some(pending_gate) = pending_gate {
            drop(sys_guard);
            drop(systems);
            if hops_left == 0 {
                return;
            }
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let on_settled = make_recovery(
                    sys_id, systems_weak, cold_map, replace_epoch, cold_epoch_atomic, seq_refs, hops_left - 1,
                );
                rt.spawn(async move {
                    let _ = pending_gate.wait_async_with_timeout(sys_id, std::time::Duration::from_secs(5)).await;
                    on_settled(make_cmd(probes, cmd_epoch));
                });
                return;
            }
            if held_lock_ranks().is_empty() {
                let _ = pending_gate.wait_for_slot_with_timeout(sys_id, std::time::Duration::from_secs(5));
                hops_left -= 1;
                continue;
            }
            return;
        }
        let _seq_guard = seq_refs.as_ref().map(ScannerProbeSeqRefs::enter);
        let mut cold = cold_map.write().unwrap_or_else(|e| e.into_inner());
        let sys_ep = cold.system_epochs.get(&sys_id).copied()
            .unwrap_or_else(|| cold_epoch_atomic.load(std::sync::atomic::Ordering::Acquire));
        if replace_epoch.load(std::sync::atomic::Ordering::Acquire) == cmd_epoch && cmd_epoch > sys_ep {
            cold.system_epochs.insert(sys_id, cmd_epoch);
            if is_empty_fn(&probes) {
                cold.by_system.remove(&sys_id);
            } else {
                cold.by_system.insert(sys_id, probes);
            }
        }
        return;
    }
}

fn make_scanner_probe_replace_cmd(
    probes: HashMap<i64, crate::router::ActiveScannerProbe>,
    epoch: u64,
) -> SystemCommand {
    let (reply, _) = tokio::sync::oneshot::channel();
    SystemCommand::ReplaceScannerProbes { probes, epoch, recover_on_late_shutdown: true, reply }
}

fn extract_scanner_probe_replace_cmd(
    cmd: SystemCommand,
) -> Option<HashMap<i64, crate::router::ActiveScannerProbe>> {
    match cmd {
        SystemCommand::ReplaceScannerProbes { probes, .. } => Some(probes),
        _ => None,
    }
}

fn make_scanner_probe_replace_recovery(
    sys_id: SolarSystemId,
    systems_weak: std::sync::Weak<RankedRwLock<HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>, RANK_SYSTEM_REGISTRY>>,
    cold_scanner_probes: Arc<RankedRwLock<ColdProbeStore<HashMap<i64, crate::router::ActiveScannerProbe>>, RANK_LEAF>>,
    replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    cold_epoch_atomic: Arc<std::sync::atomic::AtomicU64>,
    seq_refs: Option<ScannerProbeSeqRefs>,
    hops_left: u8,
) -> Box<dyn FnOnce(SystemCommand) + Send + 'static> {
    Box::new(move |cmd| {
        if let SystemCommand::ReplaceScannerProbes { probes, epoch, .. } = cmd {
            recover_closed_probe_replace_cmd(
                sys_id, systems_weak, cold_scanner_probes, replace_epoch, cold_epoch_atomic,
                seq_refs, probes, epoch, hops_left, HashMap::is_empty,
                make_scanner_probe_replace_cmd, extract_scanner_probe_replace_cmd,
                make_scanner_probe_replace_recovery,
            );
        }
    })
}

fn make_moon_probe_replace_cmd(probes: Vec<crate::router::ActiveMoonSurveyProbe>, epoch: u64) -> SystemCommand {
    let (reply, _) = tokio::sync::oneshot::channel();
    SystemCommand::ReplaceMoonProbes { probes, epoch, recover_on_late_shutdown: true, reply }
}

fn extract_moon_probe_replace_cmd(cmd: SystemCommand) -> Option<Vec<crate::router::ActiveMoonSurveyProbe>> {
    match cmd { SystemCommand::ReplaceMoonProbes { probes, .. } => Some(probes), _ => None }
}

fn make_moon_probe_replace_recovery(
    sys_id: SolarSystemId,
    systems_weak: std::sync::Weak<RankedRwLock<HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>, RANK_SYSTEM_REGISTRY>>,
    cold_moon_probes: Arc<RankedRwLock<ColdProbeStore<Vec<crate::router::ActiveMoonSurveyProbe>>, RANK_LEAF>>,
    replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    cold_epoch_atomic: Arc<std::sync::atomic::AtomicU64>,
    seq_refs: Option<ScannerProbeSeqRefs>,
    hops_left: u8,
) -> Box<dyn FnOnce(SystemCommand) + Send + 'static> {
    Box::new(move |cmd| {
        if let SystemCommand::ReplaceMoonProbes { probes, epoch, .. } = cmd {
            recover_closed_probe_replace_cmd(
                sys_id, systems_weak, cold_moon_probes, replace_epoch, cold_epoch_atomic,
                seq_refs, probes, epoch, hops_left, Vec::is_empty,
                make_moon_probe_replace_cmd, extract_moon_probe_replace_cmd,
                make_moon_probe_replace_recovery,
            );
        }
    })
}

pub(in crate::system_actor) fn npc_runtime_arc_is_empty(
    v: &Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>,
) -> bool {
    v.is_empty()
}

fn make_npc_runtime_replace_cmd(
    state: Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>,
    epoch: u64,
) -> SystemCommand {
    let (reply, _) = tokio::sync::oneshot::channel();
    SystemCommand::ReplaceNpcRuntime {
        state,
        epoch,
        recover_on_late_shutdown: true,
        reply,
    }
}

fn extract_npc_runtime_replace_cmd(
    cmd: SystemCommand,
) -> Option<Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>> {
    match cmd {
        SystemCommand::ReplaceNpcRuntime { state, .. } => Some(state),
        _ => None,
    }
}

pub(in crate::system_actor) fn make_npc_runtime_replace_recovery(
    sys_id: SolarSystemId,
    systems_weak: std::sync::Weak<
        RankedRwLock<HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>, RANK_SYSTEM_REGISTRY>,
    >,
    cold_npc_runtime: Arc<
        RankedRwLock<
            ColdProbeStore<Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>>,
            RANK_LEAF,
        >,
    >,
    replace_epoch: Arc<std::sync::atomic::AtomicU64>,
    cold_epoch_atomic: Arc<std::sync::atomic::AtomicU64>,
    seq_refs: Option<ScannerProbeSeqRefs>,
    hops_left: u8,
) -> Box<dyn FnOnce(SystemCommand) + Send + 'static> {
    Box::new(move |cmd| {
        if let SystemCommand::ReplaceNpcRuntime { state, epoch, .. } = cmd {
            recover_closed_probe_replace_cmd(
                sys_id,
                systems_weak,
                cold_npc_runtime,
                replace_epoch,
                cold_epoch_atomic,
                seq_refs,
                state,
                epoch,
                hops_left,
                npc_runtime_arc_is_empty,
                make_npc_runtime_replace_cmd,
                extract_npc_runtime_replace_cmd,
                make_npc_runtime_replace_recovery,
            );
        }
    })
}

impl Default for SystemRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemRegistry {
    pub fn new() -> Self {
        Self {
            systems: Arc::new(RankedRwLock::new(HashMap::new())),
            sde: None,
            db: None,
            belt_respawn_interval_secs: Arc::new(std::sync::atomic::AtomicU64::new(DEFAULT_BELT_RESPAWN_INTERVAL_SECS)),
            downtime_utc_secs_of_day: Arc::new(std::sync::atomic::AtomicU64::new(DEFAULT_DOWNTIME_UTC_SECS_OF_DAY)),
            mechanic_rng: Arc::new(crate::rng::MechanicRng::os()),
            npc_death_hook: Arc::new(RankedRwLock::new(None)),
            module_deactivation_hook: Arc::new(RankedRwLock::new(None)),
            module_deactivation_post_unlock_hook: Arc::new(RankedRwLock::new(None)),
            target_lock_completed_hook: Arc::new(RankedRwLock::new(None)),
            system_step_hook: Arc::new(RankedRwLock::new(None)),
            cooldown_persist_gates: RankedRwLock::new(HashMap::new()),
            special_site_spawned_balls: Arc::new(RankedMutex::new(HashMap::new())),
            hydrated_wh_ore_anomalies: RankedMutex::new(std::collections::HashSet::new()),
            persisted_system_sim_times_s: Arc::new(RankedRwLock::new(HashMap::new())),
            cold_scanner_probes: Arc::new(RankedRwLock::new(ColdProbeStore::default())),
            cold_moon_probes: Arc::new(RankedRwLock::new(ColdProbeStore::default())),
            cold_probe_scan_contexts: Arc::new(RankedRwLock::new(HashMap::new())),
            parked_npc_spawns: Arc::new(RankedRwLock::new(HashMap::new())),
            scanner_probe_replace_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cold_scanner_probe_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            moon_probe_replace_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cold_moon_probe_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            scanner_probe_mutation_seq: Arc::new(std::sync::atomic::AtomicU64::new(1)),
            scanner_probe_writers_in_flight: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            last_persisted_scanner_probe_seq: std::sync::atomic::AtomicU64::new(0),
            pending_notifications_opt: None,
            notify_tx_opt: None,
            cluster_nodes: Arc::new(RankedRwLock::new(ClusterNodeRegistry::default())),
            fighter_persist: Arc::new(fighters_persistence::FighterPersistCoord::default()),
            lazy_stargate_activation: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            unrebased_clock_offset_secs: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            physics_step_flags: RankedMutex::new(HashMap::new()),
            explicit_update_state_guards: Arc::new(RankedMutex::new(HashMap::new())),
            content_providers: lifecycle::LifecycleContentProviders::default(),
            next_lifecycle_generation: std::sync::atomic::AtomicU64::new(1),
            lifecycle_telemetry: lifecycle_sm::new_lifecycle_telemetry(),
            discarded_stale_completions: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            lifecycle_test_hooks: Default::default(),
            #[cfg(any(test, feature = "testkit"))]
            pre_undock_dispatch_hooks: std::sync::Mutex::new(HashMap::new()),
            system_wide_effects: RankedRwLock::new(view::SystemWideEffectsState::default()),
            drone_rt_state: drones::RegistryDroneRuntimeState::default(),
            cold_npc_runtime: Arc::new(RankedRwLock::new(ColdProbeStore::default())),
            npc_runtime_replace_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            cold_npc_runtime_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            runtime_handle: RankedRwLock::new(None),
            ct_actor_driver: std::sync::Mutex::new(None),
        }
    }

    fn get_or_init_ct_driver(&self) -> Arc<CtActorDriver> {
        let mut guard = self
            .ct_actor_driver
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(ref existing) = *guard {
            return Arc::clone(existing);
        }
        let created = Arc::new(CtActorDriver::new());
        *guard = Some(Arc::clone(&created));
        created
    }

    pub fn runtime_handle(&self) -> Option<tokio::runtime::Handle> { self.runtime_handle.read().ok().and_then(|g| g.clone()) }

    pub(crate) fn sde(&self) -> Option<&Arc<SdeRegistry>> {
        self.sde.as_ref()
    }

    /// Reads any explicit system-wide effect override and overlapping list for `solar_system_id`
    /// without blocking on or spawning a solar system actor (`#1583` Track 2).
    pub fn get_system_wide_effects(&self, solar_system_id: SolarSystemId) -> (Option<u32>, Vec<u32>) {
        let guard = self.system_wide_effects.read().unwrap_or_else(|e| e.into_inner());
        (
            guard.effects.get(&solar_system_id).copied(),
            guard.effect_lists.get(&solar_system_id).cloned().unwrap_or_default(),
        )
    }

    /// Sets the explicit system-wide effect `type_id` override for `solar_system_id`, returning any
    /// previous override (`#1583` Track 2).
    pub fn set_system_wide_effect(&self, solar_system_id: SolarSystemId, effect_type_id: u32) -> Option<u32> {
        self.system_wide_effects
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .effects
            .insert(solar_system_id, effect_type_id)
    }

    /// Clears any explicit system-wide effect override and overlapping list for `solar_system_id`,
    /// returning the previous primary override (`#1583` Track 2).
    pub fn clear_system_wide_effect(&self, solar_system_id: SolarSystemId) -> Option<u32> {
        let mut guard = self.system_wide_effects.write().unwrap_or_else(|e| e.into_inner());
        guard.effect_lists.remove(&solar_system_id);
        guard.effects.remove(&solar_system_id)
    }

    /// Executes `f` with mutable access to this registry's `SystemWideEffectsState` (`#1583` Track 2).
    pub fn with_system_wide_effects_mut<R>(
        &self,
        f: impl FnOnce(&mut view::SystemWideEffectsState) -> R,
    ) -> R {
        let mut guard = self.system_wide_effects.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    pub fn clear_explicit_update_state_guard(&self, session_id: u64, char_id: i64) {
        self.explicit_update_state_guards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(session_id, char_id));
    }

    pub fn clear_explicit_update_state_guards_for_session(&self, session_id: u64) {
        self.explicit_update_state_guards
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(sid, _), _| *sid != session_id);
    }

    pub(crate) fn active_system_ticks(&self) -> HashMap<SolarSystemId, u64> {
        self.active_system_handles()
            .into_iter()
            .filter_map(|(sid, h)| (!h.cmd_tx.is_closed()).then(|| (sid, h.view().current_tick)))
            .collect()
    }

    /// Acquires the exclusive per-system physics-step slot if no prior step for `solar_system_id` is still in flight.
    pub(crate) fn try_begin_physics_step(&self, solar_system_id: SolarSystemId) -> Option<PhysicsStepGuard> {
        let flag = {
            let mut flags = self.physics_step_flags.lock().unwrap_or_else(|e| e.into_inner());
            flags
                .entry(solar_system_id)
                .or_insert_with(|| Arc::new(std::sync::atomic::AtomicBool::new(false)))
                .clone()
        };
        if flag
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
        {
            Some(PhysicsStepGuard(flag))
        } else {
            None
        }
    }

    /// Returns whether lazy stargate activation (`CLOSED -> ACTIVATING -> OPEN`) is enabled (`#1080`).
    pub fn lazy_stargate_activation(&self) -> bool {
        self.lazy_stargate_activation
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Enables or disables lazy stargate activation (`#1080`), updating already-loaded systems' gates.
    pub fn set_lazy_stargate_activation(&self, enabled: bool) {
        self.lazy_stargate_activation
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
        let handles = self.active_system_handles();
        let loaded_systems: std::collections::HashSet<SolarSystemId> = handles
            .iter()
            .filter_map(|&(sys_id, ref h)| (!h.cmd_tx.is_closed()).then_some(sys_id))
            .collect();
        for &(_, ref handle) in &handles {
            handle.refresh_stargate_activation_sync(enabled, loaded_systems.clone());
        }
    }

    /// Returns `true` if a live `SystemActor` for `solar_system_id` is currently loaded (`#1080`).
    pub fn is_system_loaded(&self, solar_system_id: SolarSystemId) -> bool {
        let is_live = |guard: &HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>| {
            guard
                .get(&solar_system_id)
                .and_then(lifecycle_sm::SystemLifecycleSlot::live_handle)
                .is_some()
        };
        if held_lock_ranks().iter().any(|&r| r >= RANK_SYSTEM_REGISTRY) {
            let guard = self.systems.read_unranked().unwrap_or_else(|e| e.into_inner());
            is_live(&guard)
        } else {
            let guard = self.systems.read().unwrap_or_else(|e| e.into_inner());
            is_live(&guard)
        }
    }

    /// Refreshes stargate activation states across currently loaded systems when `loaded_sys_id` loads (`#1080`).
    pub(crate) fn on_system_loaded_refresh_stargates(
        &self,
        loaded_sys_id: SolarSystemId,
        now_ms: u64,
    ) {
        if !self.lazy_stargate_activation()
            || held_lock_ranks()
                .iter()
                .any(|&r| r >= RANK_SYSTEM_REGISTRY)
        {
            return;
        }
        let handles = self.active_system_handles();
        for (sys_id, handle) in handles {
            if sys_id == loaded_sys_id {
                continue;
            }
            handle.activate_stargate_transition_for_dest_sync(loaded_sys_id, now_ms);
        }
    }

    /// Lazily loads `dest_sys_id` if needed and begins transitioning the pointing gate from
    /// `CLOSED` -> `ACTIVATING` (`STARGATE_ACTIVATION_TRANSITION_MS`) (`#1080`).
    pub fn ensure_stargate_destination_loaded_for_intent(
        &self,
        source_sys_id: SolarSystemId,
        gate_id: BallId,
        now_ms: u64,
    ) -> Option<SolarSystemId> {
        let sde = self.sde.as_ref()?;
        let jump = sde.jumps.get(&gate_id)?;
        if jump.from_solar_system_id != source_sys_id {
            return None;
        }
        let dest_sys_id = jump.to_solar_system_id;
        if !self.lazy_stargate_activation() {
            return Some(dest_sys_id);
        }
        let was_loaded = self.is_system_loaded(dest_sys_id);
        let _dest_handle = match self
            .wake_for_session_arrival(dest_sys_id, SessionArrivalWakeReason::Jump)
        {
            Ok(handle) => handle,
            Err(err) => {
                tracing::warn!(
                    source_sys_id,
                    dest_sys_id,
                    gate_id,
                    %err,
                    "failed to wake stargate destination system"
                );
                return None;
            }
        };
        if let Some(src_handle) = self.get_handle(source_sys_id) {
            if !was_loaded {
                src_handle.activate_stargate_transition(
                    gate_id,
                    eve_destiny::STARGATE_ACTIVATION_TRANSITION_MS,
                    (now_ms > 0).then_some(now_ms),
                );
            }
        }
        Some(dest_sys_id)
    }

    pub fn with_sde(sde: Arc<SdeRegistry>) -> Self {
        Self { sde: Some(sde), ..Self::new() }
    }

    pub fn with_sde_and_db(sde: Arc<SdeRegistry>, db: Arc<eve_db::WorldRepository>) -> Self {
        Self { sde: Some(sde), db: Some(db), ..Self::new() }
    }

    pub fn with_notifications(
        mut self,
        pending_notifications: Arc<RankedRwLock<HashMap<i64, Vec<crate::router::PendingMachoNotification>>, RANK_LEAF>>,
        notify_tx: broadcast::Sender<(i64, crate::router::PendingMachoNotification)>,
    ) -> Self {
        self.pending_notifications_opt = Some(pending_notifications);
        self.notify_tx_opt = Some(notify_tx);
        self
    }

    pub(crate) fn pending_notifications_opt(
        &self,
    ) -> Option<&Arc<RankedRwLock<HashMap<i64, Vec<crate::router::PendingMachoNotification>>, RANK_LEAF>>> {
        self.pending_notifications_opt.as_ref()
    }

    pub(crate) fn notify_tx_opt(
        &self,
    ) -> Option<&broadcast::Sender<(i64, crate::router::PendingMachoNotification)>> {
        self.notify_tx_opt.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn arm_force_publish_wouldblock_for_test(&self) {
        self.lifecycle_test_hooks
            .force_publish_wouldblock
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn persisted_system_sim_time_s(&self, sys_id: SolarSystemId) -> f64 {
        let live_s = self
            .get_handle(sys_id)
            .map(|h| h.sim_elapsed_secs())
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let persisted_s = self
            .persisted_system_sim_times_s
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&sys_id)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        live_s.max(persisted_s)
    }

    pub fn snapshot_system_sim_times_s(&self) -> Vec<(SolarSystemId, f64)> {
        let handles = self.active_system_handles();
        let mut merged: HashMap<SolarSystemId, f64> = {
            let guard = self
                .persisted_system_sim_times_s
                .read()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .filter_map(|(&sys_id, &sim_s)| {
                    (sim_s.is_finite() && sim_s > 0.0).then_some((sys_id, sim_s))
                })
                .collect()
        };
        for (sys_id, handle) in handles {
            let sim_s = handle.sim_elapsed_secs();
            if sim_s.is_finite() && sim_s > 0.0 {
                merged
                    .entry(sys_id)
                    .and_modify(|prev| *prev = prev.max(sim_s))
                    .or_insert(sim_s);
            }
        }
        let mut out: Vec<(SolarSystemId, f64)> = merged.into_iter().collect();
        out.sort_unstable_by_key(|&(sys_id, _)| sys_id);
        out
    }

    pub(crate) fn record_handle_sim_time_monotonic(
        &self,
        solar_system_id: SolarSystemId,
        handle: &SystemHandle,
    ) {
        if solar_system_id == 0 {
            return;
        }
        let sim_s = handle.sim_elapsed_secs();
        if sim_s.is_finite() && sim_s > 0.0 {
            let mut guard = self
                .persisted_system_sim_times_s
                .write()
                .unwrap_or_else(|e| e.into_inner());
            guard
                .entry(solar_system_id)
                .and_modify(|prev| *prev = prev.max(sim_s))
                .or_insert(sim_s);
        }
    }

    pub fn set_persisted_system_sim_time_s(&self, sys_id: SolarSystemId, sim_s: f64) {
        let clean_s = if sim_s.is_finite() && sim_s > 0.0 {
            sim_s
        } else {
            0.0
        };
        {
            let mut guard = self
                .persisted_system_sim_times_s
                .write()
                .unwrap_or_else(|e| e.into_inner());
            if clean_s > 0.0 {
                guard
                    .entry(sys_id)
                    .and_modify(|prev| *prev = prev.max(clean_s))
                    .or_insert(clean_s);
            } else {
                guard.remove(&sys_id);
            }
        }
        if clean_s > 0.0 {
            if let Some(handle) = self.get_handle(sys_id) {
                if handle.sim_elapsed_secs() < clean_s {
                    let _ = handle.advance_sim_elapsed_secs_sync(clean_s);
                }
            }
        }
    }

    pub fn replace_persisted_system_sim_times_s(&self, entries: HashMap<SolarSystemId, f64>) {
        let clean: HashMap<SolarSystemId, f64> = entries
            .into_iter()
            .filter(|&(_, s)| s.is_finite() && s > 0.0)
            .collect();
        {
            let mut guard = self
                .persisted_system_sim_times_s
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *guard = clean.clone();
        }
        if !clean.is_empty() {
            for (sys_id, handle) in self.active_system_handles() {
                if let Some(&sim_s) = clean.get(&sys_id) {
                    if handle.sim_elapsed_secs() < sim_s {
                        let _ = handle.advance_sim_elapsed_secs_sync(sim_s);
                    }
                }
            }
        }
    }

    pub fn clear_all_tactical_runtime_sync(&self) {
        for (_, handle) in self.active_system_handles() {
            if !handle.view().tactical.is_empty() {
                let _ = handle.clear_tactical_runtime_sync();
            }
        }
    }

    pub fn active_wubble_debuff_for_ship(
        &self,
        ship_id: i64,
    ) -> Option<crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff> {
        if let Some(handle) = self.find_ship_live_handle(ship_id) {
            return handle.view().tactical.active_wubble_debuffs.get(&ship_id).copied();
        }
        for (_, handle) in self.active_system_handles() {
            if let Some(&debuff) = handle.view().tactical.active_wubble_debuffs.get(&ship_id) {
                return Some(debuff);
            }
        }
        None
    }

    pub fn get_mining_cycle(
        &self,
        module_id: i64,
    ) -> Option<crate::system_actor::actor_state_types::ActiveMiningCycle> {
        for (_, handle) in self.active_system_handles() {
            if let Some(cycle) = handle.view().mining_cycles.get(&module_id) {
                return Some(cycle.clone());
            }
        }
        None
    }

    pub fn all_mining_cycles(&self) -> Vec<crate::system_actor::actor_state_types::ActiveMiningCycle> {
        let mut out = Vec::new();
        for (_, handle) in self.active_system_handles() {
            out.extend(handle.view().mining_cycles.values().cloned());
        }
        out
    }

    pub fn active_mining_cycles_for_ship(
        &self,
        ship_id: i64,
    ) -> HashMap<i64, crate::system_actor::actor_state_types::ActiveMiningCycle> {
        if let Some(handle) = self.find_ship_live_handle(ship_id) {
            return handle
                .view()
                .mining_cycles
                .iter()
                .filter(|(_, c)| c.ship_id == ship_id)
                .map(|(&mid, c)| (mid, c.clone()))
                .collect();
        }
        let mut out = HashMap::new();
        for (_, handle) in self.active_system_handles() {
            for (&mid, c) in &handle.view().mining_cycles {
                if c.ship_id == ship_id {
                    out.insert(mid, c.clone());
                }
            }
        }
        out
    }

    pub fn clear_all_mining_cycles_sync(&self) {
        for (_, handle) in self.active_system_handles() {
            if !handle.view().mining_cycles.is_empty() {
                handle.clear_mining_cycles_sync();
            }
        }
    }

    fn visit_effective_probes<V, R>(
        &self,
        cold_lock: &RankedRwLock<ColdProbeStore<V>, RANK_LEAF>,
        cold_epoch: &std::sync::atomic::AtomicU64,
        view_parts: impl Fn(&SystemView) -> (u64, &V),
        is_empty: impl Fn(&V) -> bool,
        mut f: impl FnMut(SolarSystemId, &V) -> std::ops::ControlFlow<R>,
    ) -> Option<R> {
        self.with_probe_slot_views(|views| {
            let (_g_unranked, _g_ranked);
            let cold: &ColdProbeStore<V> = if held_lock_ranks().iter().any(|&r| r >= RANK_LEAF) {
                _g_unranked = cold_lock.read_unranked().unwrap_or_else(|e| e.into_inner());
                &_g_unranked
            } else {
                _g_ranked = cold_lock.read().unwrap_or_else(|e| e.into_inner());
                &_g_ranked
            };
            let global_ep = cold_epoch.load(std::sync::atomic::Ordering::Acquire);
            let mut skip_cold = HashSet::with_capacity(views.len());
            for (sys_id, is_live, view) in views {
                let (view_ep, view_probes) = view_parts(view);
                let cold_ep = cold.system_epochs.get(sys_id).copied().unwrap_or(global_ep);
                if *is_live || view_ep > cold_ep || (view_ep == cold_ep && !is_empty(view_probes)) {
                    skip_cold.insert(*sys_id);
                    if !is_empty(view_probes) {
                        if let std::ops::ControlFlow::Break(res) = f(*sys_id, view_probes) {
                            return Some(res);
                        }
                    }
                }
            }
            for (&sys_id, sys_probes) in &cold.by_system {
                if !skip_cold.contains(&sys_id) {
                    if let std::ops::ControlFlow::Break(res) = f(sys_id, sys_probes) {
                        return Some(res);
                    }
                }
            }
            None
        })
    }

    fn for_each_effective_scanner_probe_map<R>(
        &self,
        f: impl FnMut(SolarSystemId, &HashMap<i64, crate::router::ActiveScannerProbe>) -> std::ops::ControlFlow<R>,
    ) -> Option<R> {
        self.visit_effective_probes(&self.cold_scanner_probes, &self.cold_scanner_probe_epoch, |v| (v.scanner_probe_epoch, &v.active_scanner_probes), HashMap::is_empty, f)
    }

    fn for_each_effective_moon_probes<R>(
        &self,
        f: impl FnMut(SolarSystemId, &Vec<crate::router::ActiveMoonSurveyProbe>) -> std::ops::ControlFlow<R>,
    ) -> Option<R> {
        self.visit_effective_probes(&self.cold_moon_probes, &self.cold_moon_probe_epoch, |v| (v.moon_probe_epoch, &v.active_moon_probes), Vec::is_empty, f)
    }

    fn read_cold_scan_contexts_with<R>(
        &self,
        f: impl FnOnce(&HashMap<SolarSystemId, HashMap<i64, Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>>>) -> R,
    ) -> R {
        if held_lock_ranks().iter().any(|&r| r >= RANK_LEAF) {
            f(&self.cold_probe_scan_contexts.read_unranked().unwrap_or_else(|e| e.into_inner()))
        } else { f(&self.cold_probe_scan_contexts.read().unwrap_or_else(|e| e.into_inner())) }
    }

    fn scanner_probe_seq_refs(&self) -> ScannerProbeSeqRefs {
        ScannerProbeSeqRefs {
            seq: Arc::clone(&self.scanner_probe_mutation_seq),
            in_flight: Arc::clone(&self.scanner_probe_writers_in_flight),
        }
    }

    pub(in crate::system_actor) fn enter_scanner_probe_mutation_guard(&self) -> ScannerProbeMutationGuard<'_> {
        ScannerProbeMutationGuard::begin(&self.scanner_probe_mutation_seq, &self.scanner_probe_writers_in_flight)
    }

    fn write_cold_scanner_probes_with<R>(
        &self,
        f: impl FnOnce(&mut ColdProbeStore<HashMap<i64, crate::router::ActiveScannerProbe>>) -> R,
    ) -> R {
        let _seq_guard = self.enter_scanner_probe_mutation_guard();
        let mut guard = self.cold_scanner_probes.write().unwrap_or_else(|e| e.into_inner());
        f(&mut guard)
    }

    fn mutate_cold_scanner_probes_for_system<R>(
        &self,
        solar_system_id: SolarSystemId,
        f: impl FnOnce(&mut HashMap<i64, crate::router::ActiveScannerProbe>) -> R,
    ) -> R {
        self.write_cold_scanner_probes_with(|cold| {
            let mut map = cold.by_system.remove(&solar_system_id).unwrap_or_default();
            let res = f(&mut map);
            if !map.is_empty() {
                cold.by_system.insert(solar_system_id, map);
            }
            res
        })
    }

    fn mutate_cold_scan_contexts_for_system<R>(
        &self,
        solar_system_id: SolarSystemId,
        f: impl FnOnce(
            &mut HashMap<i64, Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>>,
        ) -> R,
    ) -> R {
        let mut guard = self
            .cold_probe_scan_contexts
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let mut map = guard.remove(&solar_system_id).unwrap_or_default();
        let res = f(&mut map);
        if !map.is_empty() {
            guard.insert(solar_system_id, map);
        }
        res
    }

    pub(in crate::system_actor) fn drain_cold_probes_for_publish(
        &self,
        solar_system_id: SolarSystemId,
    ) -> (
        HashMap<i64, crate::router::ActiveScannerProbe>,
        Vec<crate::router::ActiveMoonSurveyProbe>,
        HashMap<i64, Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>>,
        Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>,
        u64,
        u64,
        u64,
    ) {
        let (scanner, scanner_epoch) = {
            let mut guard = self.cold_scanner_probes.write().unwrap_or_else(|e| e.into_inner());
            let ep = guard.system_epochs.get(&solar_system_id).copied()
                .unwrap_or_else(|| self.cold_scanner_probe_epoch.load(std::sync::atomic::Ordering::Acquire));
            (guard.by_system.remove(&solar_system_id).unwrap_or_default(), ep)
        };
        let (moon, moon_epoch) = {
            let mut guard = self.cold_moon_probes.write().unwrap_or_else(|e| e.into_inner());
            let ep = guard.system_epochs.get(&solar_system_id).copied()
                .unwrap_or_else(|| self.cold_moon_probe_epoch.load(std::sync::atomic::Ordering::Acquire));
            (guard.by_system.remove(&solar_system_id).unwrap_or_default(), ep)
        };
        let scan_contexts = self
            .cold_probe_scan_contexts
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&solar_system_id)
            .unwrap_or_default();
        let (npc_runtime, npc_runtime_epoch) = {
            let mut guard = self.cold_npc_runtime.write().unwrap_or_else(|e| e.into_inner());
            let ep = guard.system_epochs.get(&solar_system_id).copied()
                .unwrap_or_else(|| self.cold_npc_runtime_epoch.load(std::sync::atomic::Ordering::Acquire));
            (guard.by_system.remove(&solar_system_id).unwrap_or_default(), ep)
        };
        (
            scanner,
            moon,
            scan_contexts,
            npc_runtime,
            scanner_epoch,
            moon_epoch,
            npc_runtime_epoch,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::system_actor) fn restore_cold_probes_after_closed_publish(
        &self,
        solar_system_id: SolarSystemId,
        mut scanner: HashMap<i64, crate::router::ActiveScannerProbe>,
        moon: Vec<crate::router::ActiveMoonSurveyProbe>,
        scan_contexts: HashMap<
            i64,
            Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>,
        >,
        npc_runtime: Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>,
        scanner_epoch: u64,
        moon_epoch: u64,
        npc_runtime_epoch: u64,
    ) {
        scanner.retain(|&pid, _| pid > 0);
        if !scanner.is_empty() {
            self.write_cold_scanner_probes_with(|guard| {
                let cur = guard.system_epochs.get(&solar_system_id).copied()
                    .unwrap_or_else(|| self.cold_scanner_probe_epoch.load(std::sync::atomic::Ordering::Acquire));
                if scanner_epoch == cur {
                    guard.system_epochs.insert(solar_system_id, scanner_epoch);
                    guard.by_system.entry(solar_system_id).or_default().extend(scanner);
                }
            });
        }
        if !moon.is_empty() {
            let mut guard = self.cold_moon_probes.write().unwrap_or_else(|e| e.into_inner());
            let cur = guard.system_epochs.get(&solar_system_id).copied()
                .unwrap_or_else(|| self.cold_moon_probe_epoch.load(std::sync::atomic::Ordering::Acquire));
            if moon_epoch == cur {
                guard.system_epochs.insert(solar_system_id, moon_epoch);
                let entry = guard.by_system.entry(solar_system_id).or_default();
                for mp in moon {
                    if !entry.iter().any(|existing| existing.probe_id == mp.probe_id) {
                        entry.push(mp);
                    }
                }
            }
        }
        if !scan_contexts.is_empty() {
            let mut guard = self
                .cold_probe_scan_contexts
                .write()
                .unwrap_or_else(|e| e.into_inner());
            let entry = guard.entry(solar_system_id).or_default();
            for (cid, ctxs) in scan_contexts {
                entry.entry(cid).or_default().extend(ctxs);
            }
        }
        if !npc_runtime.is_empty() {
            let mut guard = self.cold_npc_runtime.write().unwrap_or_else(|e| e.into_inner());
            let cur = guard.system_epochs.get(&solar_system_id).copied()
                .unwrap_or_else(|| self.cold_npc_runtime_epoch.load(std::sync::atomic::Ordering::Acquire));
            if npc_runtime_epoch == cur {
                guard.system_epochs.insert(solar_system_id, npc_runtime_epoch);
                match guard.by_system.entry(solar_system_id) {
                    std::collections::hash_map::Entry::Vacant(v) => {
                        v.insert(npc_runtime);
                    }
                    std::collections::hash_map::Entry::Occupied(mut o) => {
                        Arc::make_mut(o.get_mut()).merge_from_cold(&npc_runtime);
                    }
                }
            }
        }
    }

    pub(in crate::system_actor) fn drain_parked_npc_spawns_for_publish(
        &self,
        solar_system_id: SolarSystemId,
    ) -> Option<crate::system_actor::npc_tactical_state_types::NpcSpawnManager> {
        self.parked_npc_spawns
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&solar_system_id)
    }

    pub(in crate::system_actor) fn restore_parked_npc_spawns_after_closed_publish(
        &self,
        solar_system_id: SolarSystemId,
        npc_spawns: Option<crate::system_actor::npc_tactical_state_types::NpcSpawnManager>,
    ) {
        if let Some(mgr) = npc_spawns.filter(|m| !m.is_empty()) {
            let mut guard = self
                .parked_npc_spawns
                .write()
                .unwrap_or_else(|e| e.into_inner());
            match guard.get_mut(&solar_system_id) {
                Some(existing) => existing.merge_from(mgr),
                None => {
                    guard.insert(solar_system_id, mgr);
                }
            }
        }
    }

    fn with_parked_npc_spawns_read<R>(
        &self,
        f: impl FnOnce(&HashMap<SolarSystemId, crate::system_actor::npc_tactical_state_types::NpcSpawnManager>) -> R,
    ) -> R {
        if held_lock_ranks().iter().any(|&r| r >= RANK_LEAF) {
            let guard = self
                .parked_npc_spawns
                .read_unranked()
                .unwrap_or_else(|e| e.into_inner());
            f(&guard)
        } else {
            let guard = self
                .parked_npc_spawns
                .read()
                .unwrap_or_else(|e| e.into_inner());
            f(&guard)
        }
    }

    /// Returns `true` if `ball_id` is currently tracked as a belt/special NPC in `solar_system_id`,
    /// reading live system views and parked cold managers without waking Cold systems (`R3`).
    pub fn npc_spawn_entity_tracked(&self, solar_system_id: SolarSystemId, ball_id: i64) -> bool {
        self.with_probe_slot_views(|views| {
            let mut live_covered = false;
            for (sys_id, is_live, view) in views {
                if *sys_id != solar_system_id {
                    continue;
                }
                if view.npc_spawn_entity_ids.contains(&ball_id) {
                    return true;
                }
                if *is_live {
                    live_covered = true;
                }
            }
            if live_covered {
                return false;
            }
            self.with_parked_npc_spawns_read(|parked| {
                parked
                    .get(&solar_system_id)
                    .is_some_and(|mgr| mgr.entities.contains_key(&ball_id))
            })
        })
    }

    /// Returns all currently tracked belt/special NPC ball IDs across live views and parked cold
    /// managers without waking Cold systems (`R3`).
    pub fn all_npc_spawn_entity_ids(&self) -> HashSet<i64> {
        self.with_probe_slot_views(|views| {
            let mut ids = HashSet::new();
            let mut live_systems = HashSet::new();
            for (sys_id, is_live, view) in views {
                ids.extend(view.npc_spawn_entity_ids.iter().copied());
                if *is_live {
                    live_systems.insert(*sys_id);
                }
            }
            self.with_parked_npc_spawns_read(|parked| {
                for (&sys_id, mgr) in parked.iter() {
                    if !live_systems.contains(&sys_id) {
                        ids.extend(mgr.entities.keys().copied());
                    }
                }
            });
            ids
        })
    }

    fn collect_live_probe_targets_and_stopping_gates(
        sys_guard: &lifecycle_sm::SystemsReadGuard<'_>,
        visited_live: &HashMap<SolarSystemId, u64>,
    ) -> (
        Vec<(SolarSystemId, u64, SystemHandle)>,
        Vec<(SolarSystemId, Arc<lifecycle_sm::LifecycleGate>)>,
    ) {
        let mut targets = Vec::new();
        let mut stopping_gates = Vec::new();
        for (&sys_id, slot) in sys_guard.iter() {
            if visited_live.contains_key(&sys_id) {
                continue;
            }
            match slot.probe_slot_access() {
                lifecycle_sm::ProbeSlotAccess::Live(handle) => {
                    targets.push((sys_id, slot.generation(), handle.clone()));
                }
                lifecycle_sm::ProbeSlotAccess::Flushing(gate) => {
                    stopping_gates.push((sys_id, Arc::clone(gate)));
                }
                lifecycle_sm::ProbeSlotAccess::ColdReady => {}
            }
        }
        (targets, stopping_gates)
    }

    fn wait_pending_stopping_probe_gates(
        &self,
        mut stopping_gates: Vec<(SolarSystemId, Arc<lifecycle_sm::LifecycleGate>)>,
    ) -> bool {
        if stopping_gates.is_empty() || !held_lock_ranks().is_empty() {
            return false;
        }
        stopping_gates.sort_by_key(|(sys_id, _)| *sys_id);
        for (sys_id, gate) in stopping_gates {
            let _ = self.wait_fighter_gate_sync(sys_id, &gate);
        }
        true
    }

    fn with_probe_slot_views<R>(
        &self,
        f: impl FnOnce(&[(SolarSystemId, bool, Arc<SystemView>)]) -> R,
    ) -> R {
        let slot_guard = self.read_systems_slot_map();
        let mut views = Vec::new();
        for (&sys_id, slot) in slot_guard.iter() {
            if let Some(rx) = slot.probe_view_rx() {
                #[cfg(test)]
                {
                    let cb = self.lifecycle_test_hooks.before_probe_view_borrow_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(cb) = cb { cb(sys_id); }
                }
                let view = Arc::clone(&*rx.borrow());
                let is_live =
                    matches!(slot.probe_slot_access(), lifecycle_sm::ProbeSlotAccess::Live(_));
                views.push((sys_id, is_live, view));
            }
        }
        f(&views)
    }

    fn settle_pending_probe_gates(&self) {
        for (sys_id, gate) in self.collect_pending_probe_transition_gates() {
            let _ = self.wait_fighter_gate_sync(sys_id, &gate);
        }
    }

    fn run_across_live_and_cold_probe_systems<S>(
        &self,
        state: &mut S,
        mut live_op: impl FnMut(
            &mut S,
            SolarSystemId,
            &SystemHandle,
        ) -> handle_cmds::ActorProbeDispatch<std::ops::ControlFlow<()>, ()>,
        cold_op: impl FnOnce(
            &mut S,
            &lifecycle_sm::SystemsReadGuard<'_>,
            &HashMap<SolarSystemId, u64>,
        ),
    ) {
        self.settle_pending_probe_gates();
        let mut visited_live: HashMap<SolarSystemId, u64> = HashMap::new();
        for _ in 0..8 {
            let sys_guard = self.read_systems_slot_map();
            let (mut targets, stopping_gates) =
                Self::collect_live_probe_targets_and_stopping_gates(&sys_guard, &visited_live);
            if targets.is_empty() {
                if !stopping_gates.is_empty() && held_lock_ranks().is_empty() {
                    drop(sys_guard);
                    let _ = self.wait_pending_stopping_probe_gates(stopping_gates);
                    continue;
                }
                cold_op(state, &sys_guard, &visited_live);
                return;
            }
            drop(sys_guard);
            targets.sort_by_key(|(sys_id, _, _)| *sys_id);
            let mut saw_closed = false;
            for (sys_id, generation, handle) in targets {
                match live_op(state, sys_id, &handle) {
                    handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Break(())) => {
                        visited_live.insert(sys_id, generation);
                        return;
                    }
                    handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    | handle_cmds::ActorProbeDispatch::FailedOrTimedOut(_) => {
                        visited_live.insert(sys_id, generation);
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        saw_closed = true;
                    }
                }
            }
            if saw_closed {
                self.settle_pending_probe_gates();
            }
        }
        let sys_guard = self.read_systems_slot_map();
        cold_op(state, &sys_guard, &visited_live);
    }

    #[inline]
    fn can_visit_cold_probe_system(
        sys_guard: &lifecycle_sm::SystemsReadGuard<'_>,
        visited_live: &HashMap<SolarSystemId, u64>,
        sys_id: SolarSystemId,
    ) -> bool {
        sys_guard
            .get(&sys_id)
            .is_none_or(|s| matches!(s.probe_slot_access(), lifecycle_sm::ProbeSlotAccess::ColdReady))
            && !visited_live.contains_key(&sys_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_all_probes_in_registry<V: Clone + Send + 'static>(
        &self,
        by_sys: HashMap<SolarSystemId, V>,
        cold_lock: &Arc<RankedRwLock<ColdProbeStore<V>, RANK_LEAF>>,
        epoch_atomic: &Arc<std::sync::atomic::AtomicU64>,
        cold_epoch_atomic: &Arc<std::sync::atomic::AtomicU64>,
        seq_refs: Option<ScannerProbeSeqRefs>,
        empty_val: fn() -> V,
        is_empty_fn: fn(&V) -> bool,
        make_recovery: fn(
            SolarSystemId,
            std::sync::Weak<
                RankedRwLock<
                    HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>,
                    RANK_SYSTEM_REGISTRY,
                >,
            >,
            Arc<RankedRwLock<ColdProbeStore<V>, RANK_LEAF>>,
            Arc<std::sync::atomic::AtomicU64>,
            Arc<std::sync::atomic::AtomicU64>,
            Option<ScannerProbeSeqRefs>,
            u8,
        ) -> Box<dyn FnOnce(SystemCommand) + Send + 'static>,
        dispatch_live: fn(
            &SystemHandle,
            V,
            u64,
            Option<Box<dyn FnOnce(SystemCommand) + Send + 'static>>,
        ) -> bool,
    ) {
        self.settle_pending_probe_gates();
        let orig_by_sys = by_sys;
        let replace_epoch = epoch_atomic.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let mut dispatched_live: HashMap<SolarSystemId, u64> = HashMap::new();
        for _ in 0..8 {
            let sys_guard = self.read_systems_slot_map();
            let (mut targets, stopping_gates) =
                Self::collect_live_probe_targets_and_stopping_gates(&sys_guard, &dispatched_live);
            if targets.is_empty() {
                if !stopping_gates.is_empty() && held_lock_ranks().is_empty() {
                    drop(sys_guard);
                    let _ = self.wait_pending_stopping_probe_gates(stopping_gates);
                    continue;
                }
                write_non_live_cold_probes(
                    &sys_guard,
                    cold_lock,
                    epoch_atomic,
                    cold_epoch_atomic,
                    seq_refs.as_ref(),
                    replace_epoch,
                    &dispatched_live,
                    orig_by_sys,
                    is_empty_fn,
                );
                return;
            }
            drop(sys_guard);
            targets.sort_by_key(|(sys_id, _, _)| *sys_id);
            let mut settle_needed = false;
            for (sys_id, generation, handle) in targets {
                let replacement = orig_by_sys.get(&sys_id).cloned().unwrap_or_else(empty_val);
                let on_closed = make_recovery(
                    sys_id,
                    Arc::downgrade(&self.systems),
                    Arc::clone(cold_lock),
                    Arc::clone(epoch_atomic),
                    Arc::clone(cold_epoch_atomic),
                    seq_refs.clone(),
                    8,
                );
                if dispatch_live(&handle, replacement, replace_epoch, Some(on_closed)) {
                    dispatched_live.insert(sys_id, generation);
                } else {
                    settle_needed = true;
                }
            }
            if settle_needed {
                self.settle_pending_probe_gates();
            }
        }
        let sys_guard = self.read_systems_slot_map();
        write_non_live_cold_probes(
            &sys_guard,
            cold_lock,
            epoch_atomic,
            cold_epoch_atomic,
            seq_refs.as_ref(),
            replace_epoch,
            &dispatched_live,
            orig_by_sys,
            is_empty_fn,
        );
    }

    pub(in crate::system_actor) fn execute_on_probe_system<P, R>(
        &self,
        solar_system_id: SolarSystemId,
        mut payload: P,
        mut live_fn: impl FnMut(&SystemHandle, P) -> handle_cmds::ActorProbeDispatch<R, P>,
        cold_fn: impl FnOnce(P) -> R,
    ) -> Result<R, String> {
        for _ in 0..8 {
            match self.probe_system_cold_or_live_for_probes(solar_system_id) {
                lifecycle_sm::ProbeColdOrLive::Live(handle) => {
                    match live_fn(&handle, payload) {
                        handle_cmds::ActorProbeDispatch::Done(res) => return Ok(res),
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(returned) => {
                            payload = returned;
                            continue;
                        }
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(err) => {
                            return Err(err);
                        }
                    }
                }
                lifecycle_sm::ProbeColdOrLive::WaitGate(gate) => {
                    if !self.wait_fighter_gate_sync(solar_system_id, &gate) {
                        return Err(format!(
                            "system {solar_system_id} lifecycle gate timed out"
                        ));
                    }
                }
                lifecycle_sm::ProbeColdOrLive::ColdReady(_sys_guard)
                | lifecycle_sm::ProbeColdOrLive::PendingWhileLockedLoadingOrPublishing(_sys_guard) =>
                {
                    return Ok(cold_fn(payload));
                }
                lifecycle_sm::ProbeColdOrLive::PendingWhileLockedStopping => {
                    return Err(format!(
                        "system {solar_system_id} is Stopping while caller holds locks"
                    ));
                }
            }
        }
        Err(format!(
            "system {solar_system_id} lifecycle did not settle after retries"
        ))
    }

    /// Snapshots all live and Cold scanner probes across systems without waking any Cold system (`#1541`).
    pub fn snapshot_all_scanner_probes(&self) -> HashMap<i64, crate::router::ActiveScannerProbe> {
        let mut out = HashMap::new();
        self.for_each_effective_scanner_probe_map(|_, m| {
            out.extend(m.iter().map(|(&pid, p)| (pid, p.clone())));
            std::ops::ControlFlow::<()>::Continue(())
        });
        out
    }

    /// Snapshots all scanner probes alongside a lock-free writer sequence number (`#1541`).
    pub fn snapshot_all_scanner_probes_with_seq(&self) -> (u64, bool, HashMap<i64, crate::router::ActiveScannerProbe>) {
        use std::sync::atomic::Ordering::SeqCst;
        for attempt in 0..128 {
            let in_before = self.scanner_probe_writers_in_flight.load(SeqCst);
            let s1 = self.scanner_probe_mutation_seq.load(SeqCst);
            let probes = self.snapshot_all_scanner_probes();
            let s2 = self.scanner_probe_mutation_seq.load(SeqCst);
            let in_after = self.scanner_probe_writers_in_flight.load(SeqCst);
            if in_before == 0 && in_after == 0 && s1 == s2 {
                return (s1, true, probes);
            }
            if attempt < 64 {
                if attempt % 4 == 3 { std::thread::yield_now(); }
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        (0, false, self.snapshot_all_scanner_probes())
    }

    /// Returns all active (`state >= 0`) scanner probes owned by `char_id` without waking Cold systems (`#1541`).
    pub fn active_scanner_probes_for_char(&self, char_id: i64) -> Vec<crate::router::ActiveScannerProbe> {
        let mut out = Vec::new();
        self.for_each_effective_scanner_probe_map(|_, m| {
            out.extend(m.values().filter(|p| p.probe_id > 0 && p.owner_char_id == char_id && p.state >= 0).cloned());
            std::ops::ControlFlow::<()>::Continue(())
        });
        out
    }

    /// Returns a cloned scanner probe by `probe_id` across live and Cold systems without waking Cold systems (`#1541`).
    pub fn get_scanner_probe(&self, probe_id: i64) -> Option<crate::router::ActiveScannerProbe> {
        if probe_id <= 0 { return None; }
        self.for_each_effective_scanner_probe_map(|_, m| {
            m.get(&probe_id).cloned().map_or(std::ops::ControlFlow::Continue(()), std::ops::ControlFlow::Break)
        })
    }

    /// Returns `true` if any live or Cold scanner probe belongs to `char_id` or `ship_id` (`#1541`).
    pub fn has_scanner_probes_for_char_or_ship(&self, char_id: i64, ship_id: Option<i64>) -> bool {
        self.for_each_effective_scanner_probe_map(|_, m| {
            if m.values().any(|p| p.probe_id > 0 && (p.owner_char_id == char_id || ship_id.is_some_and(|sid| p.ship_id == sid))) {
                std::ops::ControlFlow::Break(())
            } else { std::ops::ControlFlow::Continue(()) }
        }).is_some()
    }

    /// Reads the scanner probe map for `solar_system_id` from live `SystemView` or Cold map without waking Cold systems (`#1541`).
    pub fn read_scanner_probes_for_system_with<R>(
        &self,
        solar_system_id: SolarSystemId,
        f: impl FnOnce(&HashMap<i64, crate::router::ActiveScannerProbe>) -> R,
    ) -> R {
        let mut cb = Some(f);
        self.for_each_effective_scanner_probe_map(|sys_id, m| {
            if sys_id == solar_system_id { std::ops::ControlFlow::Break(cb.take().unwrap()(m)) }
            else { std::ops::ControlFlow::Continue(()) }
        }).unwrap_or_else(|| cb.take().unwrap()(&HashMap::new()))
    }

    /// Returns `true` if `char_id` has any non-expired (`state >= 0`) tracked scanner probe across live or Cold systems (`#1541`).
    pub fn has_active_tracked_probes_for_char(&self, char_id: i64) -> bool {
        self.for_each_effective_scanner_probe_map(|_, m| {
            if m.values().any(|p| p.probe_id > 0 && p.owner_char_id == char_id && p.state >= 0) {
                std::ops::ControlFlow::Break(())
            } else { std::ops::ControlFlow::Continue(()) }
        }).is_some()
    }

    /// Returns distinct owner character IDs for probes whose `warp_end_ft <= now_ft` (`#1541`).
    pub fn scanner_probe_owners_with_due_arrival(&self, now_ft: i64) -> HashSet<i64> {
        let mut owners = HashSet::new();
        self.for_each_effective_scanner_probe_map(|_, m| {
            for p in m.values() {
                if p.probe_id > 0 && p.warp_end_ft.is_some_and(|end_ft| now_ft >= end_ft) {
                    owners.insert(p.owner_char_id);
                }
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        owners
    }

    /// Atomically mutates scanner probes for `solar_system_id`, returning `Err` on live-actor timeout
    /// without panicking or corrupting Cold maps (`#1541`).
    pub fn try_mutate_scanner_probes_for_system_sync<R: Send + 'static>(
        &self,
        solar_system_id: SolarSystemId,
        f: impl FnOnce(&mut HashMap<i64, crate::router::ActiveScannerProbe>) -> R + Send + 'static,
    ) -> Result<R, String> {
        let result_slot: Arc<std::sync::Mutex<Option<R>>> = Arc::new(std::sync::Mutex::new(None));
        let result_cb = Arc::clone(&result_slot);
        let op = ScannerProbeMutOp::new(move |probes| {
            let val = f(probes);
            *result_cb.lock().unwrap_or_else(|e| e.into_inner()) = Some(val);
        });
        self.execute_on_probe_system(
            solar_system_id,
            op,
            |handle, op| handle.try_mutate_scanner_probes_op_sync(op),
            |op| {
                self.mutate_cold_scanner_probes_for_system(solar_system_id, |cold_map| {
                    op.run(cold_map);
                });
            },
        )?;
        let out = result_slot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or_else(|| format!("scanner probe mutator for system {solar_system_id} produced no result"));
        out
    }

    /// Atomically mutates scanner probes for `solar_system_id`, routing to a live actor or Cold map (`#1541`).
    pub fn mutate_scanner_probes_for_system_sync<R: Send + Default + 'static>(
        &self,
        solar_system_id: SolarSystemId,
        f: impl FnOnce(&mut HashMap<i64, crate::router::ActiveScannerProbe>) -> R + Send + 'static,
    ) -> R {
        self.try_mutate_scanner_probes_for_system_sync(solar_system_id, f)
            .unwrap_or_default()
    }

    /// Mutates scanner probes across all live systems and non-live Cold maps without waking Cold systems (`#1541`).
    pub fn mutate_scanner_probes_across_systems_sync<T: Send + 'static>(
        &self,
        f: impl Fn(Option<SolarSystemId>, &mut HashMap<i64, crate::router::ActiveScannerProbe>) -> T
            + Send
            + Sync
            + Clone
            + 'static,
    ) -> Vec<(SolarSystemId, T)> {
        let mut results = Vec::new();
        self.run_across_live_and_cold_probe_systems(
            &mut results,
            |results, sys_id, handle| {
                let f_live = f.clone();
                match handle
                    .try_mutate_scanner_probes_fn_sync(move |probes| f_live(Some(sys_id), probes))
                {
                    handle_cmds::ActorProbeDispatch::Done(res) => {
                        results.push((sys_id, res));
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |results, sys_guard, visited_live| {
                self.write_cold_scanner_probes_with(|cold| {
                    let mut cold_sys_ids: Vec<SolarSystemId> = cold
                        .by_system
                        .keys()
                        .copied()
                        .filter(|&id| Self::can_visit_cold_probe_system(sys_guard, visited_live, id))
                        .collect();
                    cold_sys_ids.sort_unstable();
                    for sys_id in cold_sys_ids {
                        if let Some(mut sys_map) = cold.by_system.remove(&sys_id) {
                            let res = f(Some(sys_id), &mut sys_map);
                            if !sys_map.is_empty() {
                                cold.by_system.insert(sys_id, sys_map);
                            }
                            results.push((sys_id, res));
                        }
                    }
                });
            },
        );
        results
    }

    /// Atomically reserves up to 8 launch slots in `solar_system_id` without waking Cold systems (`#1541`).
    pub fn reserve_scanner_probe_slots_for_system_sync(
        &self,
        solar_system_id: SolarSystemId,
        char_id: i64,
        ship_id: i64,
        launcher_module_id: i64,
        probe_type_id: u32,
        requested_count: i32,
        loaded_qty: i32,
        next_probe_res_id: Arc<std::sync::atomic::AtomicI64>,
    ) -> Result<Vec<i64>, (String, String)> {
        self.try_mutate_scanner_probes_for_system_sync(solar_system_id, move |probes| {
            handle_cmds::reserve_scanner_probe_slots_in_map(
                probes,
                char_id,
                ship_id,
                launcher_module_id,
                probe_type_id,
                solar_system_id,
                requested_count,
                loaded_qty,
                &next_probe_res_id,
            )
        })
        .unwrap_or_else(|err| Err(("SystemUnavailable".into(), err)))
    }

    /// Commits launched probes and drops reservation IDs with atomic state tracking for rollback (`#1541`).
    pub fn commit_scanner_probe_launch_with_state_for_system_sync(
        &self,
        solar_system_id: SolarSystemId,
        rollback_res_ids: Vec<i64>,
        new_probes: Vec<crate::router::ActiveScannerProbe>,
        state: Arc<std::sync::atomic::AtomicU8>,
    ) -> Result<(), String> {
        self.try_mutate_scanner_probes_for_system_sync(solar_system_id, move |probes| {
            if state
                .compare_exchange(
                    0,
                    1,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_err()
            {
                for id in &rollback_res_ids {
                    probes.remove(id);
                }
                return;
            }
            handle_cmds::commit_scanner_probe_launch_in_map(probes, &rollback_res_ids, new_probes);
            state.store(2, std::sync::atomic::Ordering::Release);
        })
    }

    /// Commits launched probes and drops reservation IDs for `solar_system_id` (`#1541`).
    pub fn commit_scanner_probe_launch_for_system_sync(
        &self,
        solar_system_id: SolarSystemId,
        rollback_res_ids: Vec<i64>,
        new_probes: Vec<crate::router::ActiveScannerProbe>,
    ) -> Result<(), String> {
        self.commit_scanner_probe_launch_with_state_for_system_sync(
            solar_system_id,
            rollback_res_ids,
            new_probes,
            Arc::new(std::sync::atomic::AtomicU8::new(0)),
        )
    }

    /// Rolls back scanner probe slot reservations AND any positive `allocated_probe_ids` for `solar_system_id`,
    /// returning how many `allocated_probe_ids` were removed (`#1541`).
    pub fn rollback_scanner_probe_launch_for_system_sync(
        &self,
        solar_system_id: SolarSystemId,
        rollback_res_ids: Vec<i64>,
        allocated_probe_ids: Vec<i64>,
    ) -> Result<usize, String> {
        self.try_mutate_scanner_probes_for_system_sync(solar_system_id, move |probes| {
            for id in &rollback_res_ids {
                probes.remove(id);
            }
            let mut removed = 0_usize;
            for pid in &allocated_probe_ids {
                if probes.remove(pid).is_some() {
                    removed += 1;
                }
            }
            removed
        })
    }

    /// Rolls back scanner probe slot reservations for `solar_system_id` (`#1541`).
    pub fn release_scanner_probe_reservations_for_system_sync(
        &self,
        solar_system_id: SolarSystemId,
        rollback_res_ids: Vec<i64>,
    ) -> Result<(), String> {
        self.rollback_scanner_probe_launch_for_system_sync(
            solar_system_id,
            rollback_res_ids,
            Vec::new(),
        )
        .map(|_| ())
    }

    /// Replaces all scanner probes across live actors and Cold maps without waking Cold systems (`#1541`).
    pub fn replace_all_scanner_probes_sync(
        &self,
        probes: HashMap<i64, crate::router::ActiveScannerProbe>,
    ) {
        self.scanner_probe_mutation_seq
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let mut by_sys: HashMap<SolarSystemId, HashMap<i64, crate::router::ActiveScannerProbe>> =
            HashMap::new();
        for (pid, probe) in probes {
            by_sys.entry(probe.solar_system_id).or_default().insert(pid, probe);
        }
        self.replace_all_probes_in_registry(
            by_sys,
            &self.cold_scanner_probes,
            &self.scanner_probe_replace_epoch,
            &self.cold_scanner_probe_epoch,
            Some(self.scanner_probe_seq_refs()),
            HashMap::new,
            HashMap::is_empty,
            make_scanner_probe_replace_recovery,
            SystemHandle::replace_scanner_probes_sync_with_epoch_recover,
        );
    }

    /// Removes and returns every live and Cold scanner probe without waking Cold systems (`#1541`).
    pub fn take_all_scanner_probes_sync(&self) -> Vec<crate::router::ActiveScannerProbe> {
        let mut taken = Vec::new();
        self.run_across_live_and_cold_probe_systems(
            &mut taken,
            |taken, _, handle| {
                match handle.try_mutate_scanner_probes_fn_sync(|probes| {
                    probes
                        .drain()
                        .filter_map(|(_, p)| (p.probe_id > 0).then_some(p))
                        .collect::<Vec<_>>()
                }) {
                    handle_cmds::ActorProbeDispatch::Done(list) => {
                        taken.extend(list);
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |taken, sys_guard, visited_live| {
                self.write_cold_scanner_probes_with(|cold| {
                    let cold_keys: Vec<SolarSystemId> = cold
                        .by_system
                        .keys()
                        .copied()
                        .filter(|&sys_id| {
                            Self::can_visit_cold_probe_system(sys_guard, visited_live, sys_id)
                        })
                        .collect();
                    for sys_id in cold_keys {
                        if let Some(sys_map) = cold.by_system.remove(&sys_id) {
                            taken.extend(sys_map.into_values().filter(|p| p.probe_id > 0));
                        }
                    }
                });
            },
        );
        taken
    }

    /// Reinserts scanner probes into their respective live actors or Cold maps without waking Cold systems (`#1541`).
    pub fn reinsert_scanner_probes_by_system_sync(
        &self,
        probes: Vec<crate::router::ActiveScannerProbe>,
    ) {
        let mut by_sys: HashMap<SolarSystemId, Vec<crate::router::ActiveScannerProbe>> =
            HashMap::new();
        for probe in probes {
            by_sys.entry(probe.solar_system_id).or_default().push(probe);
        }
        for (sys_id, batch) in by_sys {
            self.mutate_scanner_probes_for_system_sync(sys_id, move |map| {
                for probe in batch {
                    map.insert(probe.probe_id, probe);
                }
            });
        }
    }

    /// Clears all live and Cold scanner probes without waking Cold systems (`#1541`).
    pub fn clear_all_scanner_probes_sync(&self) {
        let _ = self.take_all_scanner_probes_sync();
    }

    /// Returns distinct owner character IDs with overdue live or Cold scanner probes (`#1541`).
    pub fn overdue_scanner_probe_owners(&self, now_unix: u64) -> Vec<i64> {
        let mut owners = HashSet::new();
        self.for_each_effective_scanner_probe_map(|_, m| {
            for probe in m.values() {
                if probe.probe_id > 0
                    && probe.state >= 0
                    && now_unix
                        >= probe
                            .launched_at_unix
                            .saturating_add(probe.max_flight_time_s.max(0.0) as u64)
                {
                    owners.insert(probe.owner_char_id);
                }
            }
            std::ops::ControlFlow::<()>::Continue(())
        });
        let mut out: Vec<i64> = owners.into_iter().collect();
        out.sort_unstable();
        out
    }

    /// Atomically claims overdue scanner probes (`state = -1`) for `char_id` across live and Cold systems (`#1541`).
    pub fn claim_overdue_scanner_probes_for_char_sync(
        &self,
        char_id: i64,
        now_unix: u64,
    ) -> Vec<crate::router::ActiveScannerProbe> {
        let mut claimed = Vec::new();
        self.run_across_live_and_cold_probe_systems(
            &mut claimed,
            |claimed, _, handle| {
                match handle.try_mutate_scanner_probes_fn_sync(move |probes| {
                    handle_cmds::claim_overdue_scanner_probes_in_map(probes, char_id, now_unix)
                }) {
                    handle_cmds::ActorProbeDispatch::Done(list) => {
                        claimed.extend(list);
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |claimed, sys_guard, visited_live| {
                self.write_cold_scanner_probes_with(|cold| {
                    for (&sys_id, sys_map) in cold.by_system.iter_mut() {
                        if Self::can_visit_cold_probe_system(sys_guard, visited_live, sys_id) {
                            claimed.extend(handle_cmds::claim_overdue_scanner_probes_in_map(
                                sys_map, char_id, now_unix,
                            ));
                        }
                    }
                });
            },
        );
        claimed
    }

    /// Marks scanner probes in `lost_ids` as lost (`state = -2`) across live and Cold systems (`#1541`).
    pub fn mark_lost_scanner_probes_sync(&self, lost_ids: &[i64]) {
        if lost_ids.is_empty() {
            return;
        }
        self.run_across_live_and_cold_probe_systems(
            &mut (),
            |(), _, handle| {
                let ids = lost_ids.to_vec();
                match handle.try_mutate_scanner_probes_fn_sync(move |probes| {
                    handle_cmds::mark_lost_scanner_probes_in_map(probes, &ids);
                }) {
                    handle_cmds::ActorProbeDispatch::Done(()) => {
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |(), sys_guard, visited_live| {
                self.write_cold_scanner_probes_with(|cold| {
                    for (&sys_id, sys_map) in cold.by_system.iter_mut() {
                        if Self::can_visit_cold_probe_system(sys_guard, visited_live, sys_id) {
                            handle_cmds::mark_lost_scanner_probes_in_map(sys_map, lost_ids);
                        }
                    }
                });
            },
        );
    }

    /// Sets `max_flight_time_s` for all probes owned by `char_id` across live and Cold systems (`#1541`).
    pub fn set_scanner_probes_max_flight_time_all_sync(&self, char_id: i64, secs: f64) -> bool {
        let mut updated = false;
        self.run_across_live_and_cold_probe_systems(
            &mut updated,
            |updated, _, handle| {
                match handle.try_mutate_scanner_probes_fn_sync(move |probes| {
                    handle_cmds::set_scanner_probes_max_flight_time_in_map(probes, char_id, secs)
                }) {
                    handle_cmds::ActorProbeDispatch::Done(changed) => {
                        *updated |= changed;
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |updated, sys_guard, visited_live| {
                self.write_cold_scanner_probes_with(|cold| {
                    for (&sys_id, sys_map) in cold.by_system.iter_mut() {
                        if Self::can_visit_cold_probe_system(sys_guard, visited_live, sys_id) {
                            *updated |= handle_cmds::set_scanner_probes_max_flight_time_in_map(
                                sys_map, char_id, secs,
                            );
                        }
                    }
                });
            },
        );
        updated
    }

    /// Disconnects (`state = 0`) all active probes of `char_id` in `sys_id` without waking Cold systems (`#1541`).
    pub fn disconnect_char_probes_in_system_sync(
        &self,
        sys_id: SolarSystemId,
        char_id: i64,
    ) -> bool {
        self.mutate_scanner_probes_for_system_sync(sys_id, move |probes| {
            let mut changed = false;
            for p in probes.values_mut() {
                if p.probe_id > 0
                    && p.owner_char_id == char_id
                    && p.solar_system_id == sys_id
                    && p.state > 0
                {
                    p.state = 0;
                    changed = true;
                }
            }
            changed
        })
    }

    /// Pushes an ephemeral probe scan context onto a live actor or Cold system without waking Cold systems (`#1541`).
    pub(crate) fn push_probe_scan_context_for_system_sync(
        &self,
        sys_id: SolarSystemId,
        char_id: i64,
        scan_ctx: crate::system_actor::actor_state_types::ActiveProbeScanContext,
    ) {
        let _ = self.execute_on_probe_system(
            sys_id,
            (char_id, scan_ctx),
            |handle, (cid, ctx)| handle.try_push_probe_scan_context_sync(cid, ctx),
            |(cid, ctx)| {
                self.mutate_cold_scan_contexts_for_system(sys_id, |map| {
                    handle_cmds::push_probe_scan_context_in_map(map, cid, ctx);
                });
            },
        );
    }

    /// Takes the first matching ephemeral scan context for `char_id` across live and Cold systems (`#1541`).
    pub(crate) fn take_matching_probe_scan_context_sync(
        &self,
        char_id: i64,
        p_ids: &[i64],
    ) -> Option<crate::system_actor::actor_state_types::ActiveProbeScanContext> {
        let mut matched = None;
        self.run_across_live_and_cold_probe_systems(
            &mut matched,
            |matched, _, handle| {
                match handle.try_take_matching_probe_scan_context_sync(char_id, p_ids.to_vec()) {
                    handle_cmds::ActorProbeDispatch::Done(Some(found)) => {
                        *matched = Some(found);
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Break(()))
                    }
                    handle_cmds::ActorProbeDispatch::Done(None) => {
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |matched, sys_guard, visited_live| {
                let mut cold = self
                    .cold_probe_scan_contexts
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let mut cold_keys: Vec<SolarSystemId> = cold
                    .keys()
                    .copied()
                    .filter(|&id| Self::can_visit_cold_probe_system(sys_guard, visited_live, id))
                    .collect();
                cold_keys.sort_unstable();
                for sys_id in cold_keys {
                    if let Some(mut sys_map) = cold.remove(&sys_id) {
                        if matched.is_none() {
                            *matched = handle_cmds::take_matching_probe_scan_context_in_map(
                                &mut sys_map,
                                char_id,
                                p_ids,
                            );
                        }
                        if !sys_map.is_empty() {
                            cold.insert(sys_id, sys_map);
                        }
                        if matched.is_some() {
                            break;
                        }
                    }
                }
            },
        );
        matched
    }

    /// Prunes `removed_ids` from ephemeral scan contexts for `char_id` across live and Cold systems (`#1541`).
    pub fn prune_probe_ids_from_scan_contexts_sync(&self, char_id: i64, removed_ids: &[i64]) {
        if removed_ids.is_empty() {
            return;
        }
        self.run_across_live_and_cold_probe_systems(
            &mut (),
            |(), _, handle| {
                match handle
                    .try_prune_probe_ids_from_scan_contexts_sync(char_id, removed_ids.to_vec())
                {
                    handle_cmds::ActorProbeDispatch::Done(()) => {
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |(), sys_guard, visited_live| {
                let mut cold = self
                    .cold_probe_scan_contexts
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let cold_keys: Vec<SolarSystemId> = cold
                    .keys()
                    .copied()
                    .filter(|&id| Self::can_visit_cold_probe_system(sys_guard, visited_live, id))
                    .collect();
                for sys_id in cold_keys {
                    if let Some(mut sys_map) = cold.remove(&sys_id) {
                        handle_cmds::prune_probe_ids_from_scan_contexts_in_map(
                            &mut sys_map,
                            char_id,
                            removed_ids,
                        );
                        if !sys_map.is_empty() {
                            cold.insert(sys_id, sys_map);
                        }
                    }
                }
            },
        );
    }

    /// Reconciles ephemeral scan contexts for `char_id` across live and Cold systems (`#1541`).
    pub(crate) fn reconcile_probe_scan_contexts_sync(
        &self,
        char_id: i64,
        session_id: u64,
        clear_overlapping_ids: Option<&HashSet<i64>>,
        live_probe_ids: &HashSet<i64>,
        cur_state: Option<&crate::system_actor::actor_state_types::CharSpaceSessionState>,
    ) -> (bool, Vec<Vec<i64>>) {
        let mut out = (false, Vec::new());
        self.run_across_live_and_cold_probe_systems(
            &mut out,
            |(any_had_ctx, valid_scan_probe_sets), _, handle| {
                match handle.try_reconcile_probe_scan_contexts_sync(
                    char_id,
                    session_id,
                    clear_overlapping_ids.cloned(),
                    live_probe_ids.clone(),
                    cur_state.cloned(),
                ) {
                    handle_cmds::ActorProbeDispatch::Done((had_ctx, sets)) => {
                        *any_had_ctx |= had_ctx;
                        valid_scan_probe_sets.extend(sets);
                        handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                    }
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                        handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                    }
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                        handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                    }
                }
            },
            |(any_had_ctx, valid_scan_probe_sets), sys_guard, visited_live| {
                let mut cold = self
                    .cold_probe_scan_contexts
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let cold_keys: Vec<SolarSystemId> = cold
                    .keys()
                    .copied()
                    .filter(|&id| Self::can_visit_cold_probe_system(sys_guard, visited_live, id))
                    .collect();
                for sys_id in cold_keys {
                    if let Some(mut sys_map) = cold.remove(&sys_id) {
                        let (had_ctx, sets) = handle_cmds::reconcile_probe_scan_contexts_in_map(
                            &mut sys_map,
                            char_id,
                            session_id,
                            clear_overlapping_ids,
                            live_probe_ids,
                            cur_state,
                        );
                        *any_had_ctx |= had_ctx;
                        valid_scan_probe_sets.extend(sets);
                        if !sys_map.is_empty() {
                            cold.insert(sys_id, sys_map);
                        }
                    }
                }
            },
        );
        out
    }

    /// Clears all ephemeral probe scan contexts across live system actors and Cold fallback (`#1541`).
    pub fn clear_all_probe_scan_contexts_sync(&self) {
        self.settle_pending_probe_gates();
        let mut dispatched_live: HashMap<SolarSystemId, u64> = HashMap::new();
        for _ in 0..8 {
            let sys_guard = self.read_systems_slot_map();
            let (mut targets, stopping_gates) =
                Self::collect_live_probe_targets_and_stopping_gates(&sys_guard, &dispatched_live);
            if targets.is_empty() {
                if !stopping_gates.is_empty() && held_lock_ranks().is_empty() {
                    drop(sys_guard);
                    let _ = self.wait_pending_stopping_probe_gates(stopping_gates);
                    continue;
                }
                self.cold_probe_scan_contexts
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .clear();
                return;
            }
            drop(sys_guard);
            targets.sort_by_key(|(sys_id, _, _)| *sys_id);
            let mut settle_needed = false;
            for (sys_id, generation, handle) in targets {
                if handle.clear_probe_scan_contexts_sync() {
                    dispatched_live.insert(sys_id, generation);
                } else {
                    settle_needed = true;
                }
            }
            if settle_needed {
                self.settle_pending_probe_gates();
            }
        }
        let _sys_guard = self.read_systems_slot_map();
        self.cold_probe_scan_contexts
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Snapshots ephemeral probe scan contexts for `char_ids` from live `SystemView`s and Cold fallback (`#1541`).
    pub(crate) fn snapshot_probe_scan_contexts_for_chars(
        &self,
        char_ids: &HashSet<i64>,
    ) -> HashMap<i64, Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>>
    {
        self.with_probe_slot_views(|views| {
            let mut out: HashMap<
                i64,
                Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>,
            > = HashMap::new();
            let mut skip_cold = HashSet::with_capacity(views.len());
            for (sys_id, is_live, view) in views {
                if *is_live || !view.active_probe_scan_contexts.is_empty() {
                    skip_cold.insert(*sys_id);
                    for &cid in char_ids {
                        if let Some(list) = view.active_probe_scan_contexts.get(&cid) {
                            out.entry(cid).or_default().extend(list.iter().cloned());
                        }
                    }
                }
            }
            self.read_cold_scan_contexts_with(|cold| {
                for (&sys_id, sys_map) in cold {
                    if !skip_cold.contains(&sys_id) {
                        for &cid in char_ids {
                            if let Some(list) = sys_map.get(&cid) {
                                out.entry(cid).or_default().extend(list.iter().cloned());
                            }
                        }
                    }
                }
            });
            out
        })
    }

    /// Snapshots all live and Cold moon survey probes without waking Cold systems (`#1541`).
    pub fn snapshot_all_moon_probes(&self) -> Vec<crate::router::ActiveMoonSurveyProbe> {
        let mut out = Vec::new();
        self.for_each_effective_moon_probes(|_, probes| {
            out.extend(probes.iter().cloned());
            std::ops::ControlFlow::<()>::Continue(())
        });
        out
    }

    /// Returns `true` if any live or Cold moon survey probe belongs to `char_id` (`#1541`).
    pub fn has_moon_probes_for_char(&self, char_id: i64) -> bool {
        self.for_each_effective_moon_probes(|_, probes| {
            if probes.iter().any(|p| p.owner_char_id == char_id) {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        })
        .is_some()
    }

    /// Appends a moon survey probe to its live system actor or Cold map (`#1541`).
    pub fn push_moon_probe_for_system_sync(&self, probe: crate::router::ActiveMoonSurveyProbe) {
        let sys_id = probe.solar_system_id;
        let _ = self.execute_on_probe_system(
            sys_id,
            probe,
            |handle, p| handle.try_push_moon_probe_sync(p),
            |p| {
                self.cold_moon_probes
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .by_system
                    .entry(sys_id)
                    .or_default()
                    .push(p);
            },
        );
    }

    /// Replaces all moon survey probes across live actors and Cold maps without waking Cold systems (`#1541`).
    pub fn replace_all_moon_probes_sync(&self, probes: Vec<crate::router::ActiveMoonSurveyProbe>) {
        let mut by_sys: HashMap<SolarSystemId, Vec<crate::router::ActiveMoonSurveyProbe>> =
            HashMap::new();
        for probe in probes {
            by_sys.entry(probe.solar_system_id).or_default().push(probe);
        }
        self.replace_all_probes_in_registry(
            by_sys,
            &self.cold_moon_probes,
            &self.moon_probe_replace_epoch,
            &self.cold_moon_probe_epoch,
            None,
            Vec::new,
            Vec::is_empty,
            make_moon_probe_replace_recovery,
            SystemHandle::replace_moon_probes_sync_with_epoch_recover,
        );
    }

    /// Drains arrived (`arrival_unix_secs <= now_unix`) moon survey probes across live and Cold systems (`#1541`).
    pub fn drain_all_arrived_moon_probes_sync(
        &self,
        now_unix: u64,
    ) -> Vec<crate::router::ActiveMoonSurveyProbe> {
        let mut arrived = Vec::new();
        self.run_across_live_and_cold_probe_systems(
            &mut arrived,
            |arrived, _, handle| match handle.try_drain_arrived_moon_probes_sync(now_unix) {
                handle_cmds::ActorProbeDispatch::Done(list) => {
                    arrived.extend(list);
                    handle_cmds::ActorProbeDispatch::Done(std::ops::ControlFlow::Continue(()))
                }
                handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e) => {
                    handle_cmds::ActorProbeDispatch::FailedOrTimedOut(e)
                }
                handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(()) => {
                    handle_cmds::ActorProbeDispatch::ClosedBeforeEnqueue(())
                }
            },
            |arrived, sys_guard, visited_live| {
                let mut cold = self
                    .cold_moon_probes
                    .write()
                    .unwrap_or_else(|e| e.into_inner());
                let mut empty_keys = Vec::new();
                for (&sys_id, sys_probes) in cold.by_system.iter_mut() {
                    if Self::can_visit_cold_probe_system(sys_guard, visited_live, sys_id) {
                        arrived.extend(handle_cmds::drain_arrived_moon_probes_in_vec(
                            sys_probes, now_unix,
                        ));
                        if sys_probes.is_empty() {
                            empty_keys.push(sys_id);
                        }
                    }
                }
                for sys_id in empty_keys {
                    cold.by_system.remove(&sys_id);
                }
            },
        );
        arrived
    }

    pub fn set_npc_death_hook(&self, hook: NpcDeathHook) {
        *self.npc_death_hook.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Invokes the registered `npc_death_hook` for an NPC ball destroyed outside
    /// standard damage ticks (e.g., GM `/kill <npc_ball_id>`, `#1003`).
    pub async fn invoke_npc_death_hook(
        &self,
        solar_system_id: u32,
        npc_ball_id: i64,
        killer_char_id: Option<i64>,
    ) {
        let hook = self
            .npc_death_hook
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(h) = hook {
            h(solar_system_id, npc_ball_id, killer_char_id).await;
        }
    }

    pub fn set_module_deactivation_hook(&self, hook: ModuleDeactivationHook) {
        *self
            .module_deactivation_post_unlock_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = None;
        *self.module_deactivation_hook.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn set_module_deactivation_post_unlock_hook(
        &self,
        hook: PairedModuleDeactivationPostUnlockHook,
    ) {
        *self
            .module_deactivation_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&hook.0));
        *self
            .module_deactivation_post_unlock_hook
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn set_target_lock_completed_hook(&self, hook: TargetLockCompletedHook) {
        *self.target_lock_completed_hook.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn set_system_step_hook(&self, hook: SystemStepHook) {
        *self.system_step_hook.write().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Shares `rng` as this registry's game-mechanic RNG (seeded test RNG).
    pub fn with_mechanic_rng(mut self, rng: Arc<crate::rng::MechanicRng>) -> Self {
        self.mechanic_rng = rng;
        self
    }

    /// Shares the server's `/advancetime` un-rebased clock offset atomic with [`SystemRegistry`] (`#1080`).
    pub fn with_unrebased_clock_offset_secs(
        mut self,
        unrebased_clock_offset_secs: Arc<std::sync::atomic::AtomicU64>,
    ) -> Self {
        self.unrebased_clock_offset_secs = unrebased_clock_offset_secs;
        self
    }

    pub fn belt_respawn_interval_secs(&self) -> u64 {
        self.belt_respawn_interval_secs
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_belt_respawn_interval_secs(&self, secs: u64) {
        self.belt_respawn_interval_secs
            .store(secs.clamp(1, 604_800), std::sync::atomic::Ordering::Relaxed);
    }

    pub fn downtime_utc_secs_of_day(&self) -> u64 {
        self.downtime_utc_secs_of_day
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_downtime_utc_secs_of_day(&self, secs: u64) {
        self.downtime_utc_secs_of_day
            .store(secs % 86_400, std::sync::atomic::Ordering::Relaxed);
    }
}

impl SystemRegistry {
    pub fn get_ball_position_sync(
        &self,
        solar_system_id: SolarSystemId,
        ball_id: BallId,
    ) -> Option<DVec3> {
        self.get_handle(solar_system_id)
            .and_then(|h| h.get_ball_position_sync(ball_id))
    }

    pub fn is_ball_scrambled_sync(
        &self,
        solar_system_id: SolarSystemId,
        ball_id: BallId,
    ) -> bool {
        self.get_handle(solar_system_id)
            .is_some_and(|h| h.is_ball_scrambled_sync(ball_id))
    }

    pub fn is_ball_tethered_sync(&self, solar_system_id: SolarSystemId, ball_id: BallId) -> bool {
        self.get_handle(solar_system_id).is_some_and(|h| h.is_ball_tethered_sync(ball_id))
    }

    pub fn has_active_modules_or_cloak_sync(&self, solar_system_id: SolarSystemId, ball_id: BallId) -> bool {
        self.get_handle(solar_system_id).is_some_and(|h| h.has_active_modules_or_cloak_sync(ball_id))
    }

    pub fn find_ball_position_sync(&self, ball_id: BallId) -> Option<DVec3> {
        for (_, handle) in self.active_system_handles() {
            if let Some(pos) = handle.get_ball_position_sync(ball_id) {
                return Some(pos);
            }
        }
        None
    }

    pub fn find_ball_system_sync(&self, ball_id: BallId) -> Option<SolarSystemId> {
        for (sys_id, handle) in self.active_system_handles() {
            if handle.get_ball_position_sync(ball_id).is_some() {
                return Some(sys_id);
            }
        }
        None
    }

    pub fn get_system_sim_elapsed(&self, solar_system_id: SolarSystemId) -> f64 {
        self.get_handle(solar_system_id)
            .map(|h| h.sim_elapsed_secs())
            .unwrap_or(0.0)
    }

    pub fn get_system_tidi_factor(&self, solar_system_id: SolarSystemId) -> f64 {
        self.get_handle(solar_system_id)
            .map(|h| h.tidi_factor())
            .unwrap_or(1.0)
    }

    pub fn take_pending_cycle_actions(&self, solar_system_id: SolarSystemId) -> Vec<PendingCycleAction> {
        self.get_handle(solar_system_id)
            .map(|h| h.take_pending_cycle_actions())
            .unwrap_or_default()
    }

    pub fn active_systems_count(&self) -> usize {
        let count_live = |guard: &HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>| {
            guard
                .values()
                .filter(|slot| slot.live_handle().is_some())
                .count()
        };
        if held_lock_ranks().iter().any(|&r| r >= RANK_SYSTEM_REGISTRY) {
            let guard = self.systems.read_unranked().unwrap_or_else(|e| e.into_inner());
            count_live(&guard)
        } else {
            let guard = self.systems.read().unwrap_or_else(|e| e.into_inner());
            count_live(&guard)
        }
    }

    pub fn get_handle(&self, solar_system_id: SolarSystemId) -> Option<SystemHandle> {
        if held_lock_ranks().iter().any(|&r| r >= RANK_SYSTEM_REGISTRY) {
            let guard = self.systems.read_unranked().unwrap_or_else(|e| e.into_inner());
            guard
                .get(&solar_system_id)
                .and_then(lifecycle_sm::SystemLifecycleSlot::live_handle)
                .cloned()
        } else {
            let guard = self.systems.read().unwrap_or_else(|e| e.into_inner());
            guard
                .get(&solar_system_id)
                .and_then(lifecycle_sm::SystemLifecycleSlot::live_handle)
                .cloned()
        }
    }

    pub fn active_system_handles(&self) -> Vec<(SolarSystemId, SystemHandle)> {
        let collect_live = |guard: &HashMap<SolarSystemId, lifecycle_sm::SystemLifecycleSlot>| {
            guard
                .iter()
                .filter_map(|(&id, slot)| slot.live_handle().map(|h| (id, h.clone())))
                .collect::<Vec<_>>()
        };
        let mut handles: Vec<(SolarSystemId, SystemHandle)> =
            if held_lock_ranks().iter().any(|&r| r >= RANK_SYSTEM_REGISTRY) {
                let guard = self.systems.read_unranked().unwrap_or_else(|e| e.into_inner());
                collect_live(&guard)
            } else {
                let guard = self.systems.read().unwrap_or_else(|e| e.into_inner());
                collect_live(&guard)
            };
        handles.sort_by_key(|(id, _)| *id);
        handles
    }

    pub fn cancel_nanite_repairs_for_ship_sync(&self, ship_id: BallId) -> Vec<ActiveNaniteRepair> {
        self.active_system_handles()
            .into_iter()
            .flat_map(|(_, h)| h.cancel_nanite_repairs_for_ship_sync(ship_id))
            .collect()
    }

    /// Finds a live `/deadwarp` entry matching `ship_id` first, or any entry for `char_id` across
    /// live systems' published views without waking any cold system (`G3s-2b`, `#1541`).
    pub fn find_live_gm_deadwarp_for_ship_or_char(
        &self,
        ship_id: i64,
        char_id: i64,
    ) -> Option<(SolarSystemId, crate::system_actor::actor_state_types::GmDeadwarpState)> {
        let handles = self.active_system_handles();
        if ship_id > 0 {
            for (sys_id, handle) in &handles {
                if let Some(st) = handle.view().gm_deadwarps.get(&ship_id) {
                    return Some((*sys_id, st.clone()));
                }
            }
        }
        for (sys_id, handle) in handles {
            if let Some(st) = handle
                .view()
                .gm_deadwarps
                .values()
                .find(|d| d.char_id == char_id)
            {
                return Some((sys_id, st.clone()));
            }
        }
        None
    }

    /// Records that PvE special-site ball `ball_id` has been spawned in `solar_system_id`.
    /// Returns `true` only the first time, so destroyed site NPCs are never re-spawned.
    pub fn claim_special_site_ball(&self, solar_system_id: SolarSystemId, ball_id: i64) -> bool {
        use std::collections::hash_map::Entry;
        let mut guard = self
            .special_site_spawned_balls
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match guard.entry((solar_system_id, ball_id)) {
            Entry::Vacant(entry) => {
                entry.insert(SpecialSiteBallSpawnState::Spawned);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// Returns `true` when `(solar_system_id, ball_id)` has reached confirmed `Spawned` state.
    pub fn is_special_site_ball_spawned(&self, solar_system_id: SolarSystemId, ball_id: i64) -> bool {
        matches!(
            self.special_site_spawned_balls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&(solar_system_id, ball_id)),
            Some(SpecialSiteBallSpawnState::Spawned)
        )
    }

    /// Acquires an exclusive RAII spawn slot for `(solar_system_id, ball_id)`.
    /// Concurrent callers wait until any in-flight spawner confirms or drops; returns `None` once
    /// the ball is already `Spawned`.
    pub async fn begin_special_site_ball_spawn(
        &self,
        solar_system_id: SolarSystemId,
        ball_id: i64,
    ) -> Option<SpecialSiteBallSpawnGuard> {
        use std::collections::hash_map::Entry;
        loop {
            let notify = {
                let mut guard = self
                    .special_site_spawned_balls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                match guard.entry((solar_system_id, ball_id)) {
                    Entry::Occupied(entry) => match entry.get() {
                        SpecialSiteBallSpawnState::Spawned => return None,
                        SpecialSiteBallSpawnState::Spawning(notify) => Arc::clone(notify),
                    },
                    Entry::Vacant(entry) => {
                        let notify = Arc::new(tokio::sync::Notify::new());
                        entry.insert(SpecialSiteBallSpawnState::Spawning(Arc::clone(&notify)));
                        return Some(SpecialSiteBallSpawnGuard {
                            table: Arc::clone(&self.special_site_spawned_balls),
                            solar_system_id,
                            ball_id,
                            notify,
                            confirmed: false,
                        });
                    }
                }
            };
            // Pin and register on `Notify` before re-checking the map under the mutex so a
            // concurrent `confirm()` or `Drop` cannot fire `notify_waiters()` in between.
            let notified = notify.notified();
            tokio::pin!(notified);
            let _registered = notified.as_mut().enable();
            let still_waiting = {
                let guard = self
                    .special_site_spawned_balls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                matches!(
                    guard.get(&(solar_system_id, ball_id)),
                    Some(SpecialSiteBallSpawnState::Spawning(current))
                        if Arc::ptr_eq(current, &notify)
                )
            };
            if still_waiting {
                notified.await;
            }
        }
    }

    /// Marks wormhole ore `anomaly_id` in `solar_system_id` as hydrated for this ballpark registry.
    /// Returns `true` only on first hydration so player scan RPCs never respawn killed Sleeper guards.
    pub fn claim_wh_ore_anomaly_hydration(&self, solar_system_id: SolarSystemId, anomaly_id: &str) -> bool {
        self.hydrated_wh_ore_anomalies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((solar_system_id, anomaly_id.to_string()))
    }

    /// Returns `true` when wormhole ore `anomaly_id` in `solar_system_id` is already hydrated.
    pub fn is_wh_ore_anomaly_hydrated(&self, solar_system_id: SolarSystemId, anomaly_id: &str) -> bool {
        self.hydrated_wh_ore_anomalies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|(sid, aid)| *sid == solar_system_id && aid == anomaly_id)
    }

    pub(crate) fn reclaim_transient_items_in_db(&self, solar_system_id: SolarSystemId) {
        if let Some(ref db) = self.db {
            if !db.is_write_locked_by_current_thread() {
                let _ = db.tx("reclaim_transient_items", |wtx| {
                    wtx.snap.reclaim_transient_items_in_system(solar_system_id);
                    Ok::<_, eve_db::TxError>(())
                });
            }
        }
    }

    /// Synchronously flushes dirty condition checkpoints across all active systems to `self.db`
    /// (`RFC-1 E-4`, `T-2`, `T-5`, `#919`).
    pub fn flush_all_condition_checkpoints_to_db(&self) -> usize {
        let Some(ref db) = self.db else {
            return 0;
        };
        if db.is_write_locked_by_current_thread() {
            return 0;
        }
        let mut total = 0usize;
        for (_, handle) in self.active_system_handles() {
            total += handle.flush_dirty_condition_checkpoint_sync();
            drones::flush_from_handle(&handle);
            weapon_effects::flush_from_handle(&handle);
        }
        total
    }

    /// Retrieves a running Solar System Actor handle, or spawns one only when a Tokio runtime
    /// reactor is currently active (`None` on headless non-Tokio teardown/unit threads).
    pub fn get_or_spawn_if_runtime(&self, solar_system_id: SolarSystemId) -> Option<SystemHandle> {
        self.legacy_activate_system_if_runtime(solar_system_id)
    }

    /// Spawns or retrieves a running Solar System Actor for `solar_system_id`.
    /// Populates static SDE celestials, stargates, and stations (`SP-1`), re-materializes persisted
    /// space objects (`SP-7`), and hibernates (`LOD 0`) with zero timer wakes until dynamic balls exist.
    pub fn get_or_spawn(&self, solar_system_id: SolarSystemId) -> SystemHandle {
        self.legacy_activate_system(solar_system_id)
    }

    pub(crate) fn prepare_system_activation(
        &self,
        solar_system_id: SolarSystemId,
        generation: u64,
        wake_reason: &SystemWakeReason,
    ) -> Result<PreparedSystemActivation, SystemActivationError> {
        let sde_opt = self.sde.clone();
        let db_opt = self.db.clone();
        let belt_interval_atomic = self.belt_respawn_interval_secs.clone();
        let downtime_utc_atomic = self.downtime_utc_secs_of_day.clone();
        let mechanic_rng = self.mechanic_rng.clone();
        let mut initial_ballpark = Ballpark::new(solar_system_id);
        if let Some(sde) = &sde_opt {
            populate_system_celestials(&mut initial_ballpark, solar_system_id, sde);
        }
        let lazy_gates = self.lazy_stargate_activation();
        let gate_dests: Vec<(BallId, SolarSystemId)> = initial_ballpark
            .ball_slim_meta
            .iter()
            .filter_map(|(&bid, meta)| {
                (meta.group_id == 10)
                    .then_some(meta.jump_target.map(|(_, dest_sys)| (bid, dest_sys)))
                    .flatten()
            })
            .collect();
        for (gate_id, dest_sys) in gate_dests {
            let state = if !lazy_gates || self.is_system_loaded(dest_sys) {
                eve_destiny::STARGATE_ACTIVATION_STATE_OPEN
            } else {
                eve_destiny::STARGATE_ACTIVATION_STATE_CLOSED
            };
            initial_ballpark.init_stargate_activation_state(gate_id, state);
        }
        let db_read_safe = db_opt.is_some()
            && !held_lock_ranks().iter().any(|&r| r >= eve_db::lock_rank::RANK_WORLD_INNER);
        if db_read_safe {
            belts::populate_shipcaster_balls_from_db(
                solar_system_id,
                &mut initial_ballpark,
                db_opt.as_ref(),
            );
        }
        let mut initial_asteroids = HashMap::new();
        let mut initial_asteroid_templates = HashMap::new();
        let mut initial_warp_state = types::ActorWarpState::default();
        let mut initial_post_unlock_ops = post_unlock::PostUnlockOps::default();
        let initial_pending_disruptors = if let (Some(sde), Some(db)) = (&sde_opt, &db_opt) {
            if db_read_safe {
                let first_sde_belt_ast_id =
                    crate::system_actor::belts::belt_asteroid_base_id(solar_system_id);
                let has_persisted_belt_asteroids =
                    db.with_snapshot(|s| s.asteroids.contains_key(&first_sde_belt_ast_id));
                if has_persisted_belt_asteroids {
                    let spawned = populate_asteroid_belt_entities(&mut initial_ballpark, solar_system_id, sde);
                    let _ = belts::reconcile_spawned_belt_asteroids_collecting(
                        &mut initial_ballpark,
                        solar_system_id,
                        spawned,
                        &mut initial_asteroids,
                        &mut initial_asteroid_templates,
                        &db_opt,
                        belt_interval_atomic.load(std::sync::atomic::Ordering::Relaxed),
                        downtime_utc_atomic.load(std::sync::atomic::Ordering::Relaxed),
                        &mut initial_post_unlock_ops,
                    );
                }
                let pending = crate::sp6_lifecycle::populate_persisted_space_objects_with_warps(
                    &mut initial_ballpark,
                    solar_system_id,
                    sde,
                    db,
                    &mut initial_warp_state,
                );
                belts::populate_shipcaster_balls_with_sde(
                    solar_system_id,
                    &mut initial_ballpark,
                    Some(sde),
                    Some(db),
                );
                pending
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        let scrambled_balls: Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>> =
            Arc::new(RankedRwLock::new(std::collections::HashSet::new()));
        let tethered_balls: Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>> =
            Arc::new(RankedRwLock::new(std::collections::HashSet::new()));
        let committed_warp_balls: Arc<RankedRwLock<HashMap<BallId, DVec3>, RANK_LEAF>> =
            Arc::new(RankedRwLock::new(HashMap::new()));
        let ball_positions = Arc::new(BallPositionSyncCache::new(
            Arc::clone(&committed_warp_balls), Arc::clone(&tethered_balls)));
        let warp_stopped_at: Arc<RankedRwLock<HashMap<BallId, tokio::time::Instant>, RANK_LEAF>> =
            Arc::new(RankedRwLock::new(HashMap::new()));
        let active_module_ships: Arc<RankedRwLock<std::collections::HashSet<BallId>, RANK_LEAF>> =
            Arc::new(RankedRwLock::new(std::collections::HashSet::new()));
        let hibernated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hibernated_since_unix = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let idle_ticks = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let dynamic_ball_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pending_destroyed_balls = PendingDestroyedOutbox::default();
        let initial_post_unlock_seq = db_opt.as_ref().map(|db| db.published_snapshot_arc().sp6_lifecycle.post_unlock_committed_seq.get(&solar_system_id).copied().unwrap_or(0)).unwrap_or(0);
        let (initial_fighters, initial_fighters_needs_hydration) = self.prepare_initial_fighters_for_activation(solar_system_id, generation, db_read_safe, db_opt.as_ref(), &initial_ballpark, sde_opt.as_deref())?;
        let initial_sim_s = self
            .persisted_system_sim_times_s
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&solar_system_id)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(0.0);
        let (initial_tidi, mut has_tidi_history) =
            self.resolve_effective_tidi_mode(solar_system_id, db_read_safe);
        let persist_gate = self.cooldown_persist_gate(solar_system_id);
        let (persist_epoch, initial_cooldowns, loaded_cooldowns_cleanly) = {
            let mut gate_guard = persist_gate.inner.lock().unwrap_or_else(|e| e.into_inner());
            let persist_epoch = persist_gate.bump_epoch();
            if has_tidi_history {
                persist_gate.mark_tidi_history();
            } else if persist_gate.has_tidi_history() {
                has_tidi_history = true;
            }
            let boot_loaded_opt = if db_read_safe {
                db_opt.as_ref().and_then(|db| {
                    ewar_cooldowns::load_active_system_module_cooldowns_for_boot_nonblocking(
                        db, solar_system_id, initial_tidi, has_tidi_history, 0.0, initial_sim_s,
                    )
                })
            } else {
                None
            };
            let loaded_cleanly = boot_loaded_opt.is_some();
            if let Some((_, ref raw_boot_map)) = boot_loaded_opt {
                gate_guard.boot_raw_cooldowns = raw_boot_map.clone();
            } else {
                gate_guard.boot_raw_cooldowns.clear();
            }
            (persist_epoch, boot_loaded_opt.map(|(a, _)| a).unwrap_or_default(), loaded_cleanly)
        };
        let mut initial_actor_state = SystemActorState {
            asteroids: initial_asteroids,
            asteroid_templates: initial_asteroid_templates,
            pending_anchoring_disruptors: initial_pending_disruptors,
            sde_opt,
            db_opt: db_opt.clone(),
            mechanic_rng_opt: Some(mechanic_rng.clone()),
            sim_elapsed_secs: initial_sim_s,
            module_cooldowns: ActorModuleCooldownState {
                reactivation_cooldowns: initial_cooldowns,
                boot_db_pending_merge: db_opt.is_some() && !loaded_cooldowns_cleanly,
                ..Default::default()
            },
            module_cooldown_persist_epoch: persist_epoch,
            has_tidi_history,
            pending_notifications_opt: self.pending_notifications_opt.clone(),
            notify_tx_opt: self.notify_tx_opt.clone(),
            hibernated: Arc::clone(&hibernated),
            hibernated_since_unix: Arc::clone(&hibernated_since_unix),
            idle_ticks: Arc::clone(&idle_ticks),
            dynamic_ball_count: Arc::clone(&dynamic_ball_count),
            pending_destroyed_balls: pending_destroyed_balls.clone(),
            warp_state: initial_warp_state,
            next_post_unlock_seq: initial_post_unlock_seq,
            fighters: initial_fighters, fighters_lifecycle_gen: generation, fighters_needs_sqlite_hydration: initial_fighters_needs_hydration, fighters_persist: Arc::clone(&self.fighter_persist),
            ..Default::default()
        };
        drones::init_actor_active_drones(&mut initial_actor_state, self, solar_system_id, db_read_safe);
        weapon_effects::init_actor_weapon_effects(&mut initial_actor_state, self, solar_system_id, db_read_safe, &mut initial_post_unlock_ops);
        let broadcast_seq_gate_actor = Arc::clone(&initial_actor_state.broadcast_seq_gate);
        if db_read_safe {
            let dyn_ids: Vec<BallId> = initial_ballpark.balls.keys().copied().filter(|&bid| !initial_ballpark.is_static_ball(bid)).collect();
            for bid in dyn_ids {
                celestials::record_spawned_ball_checkpoint_baseline(&mut initial_actor_state, &initial_ballpark, bid);
            }
        }
        let (staged_claims, staged_post_commit_callbacks) = {
            let mut seed_ctx = SystemContentSeedContext {
                solar_system_id,
                wake_reason,
                registry: self,
                ballpark: &mut initial_ballpark,
                actor_state: &mut initial_actor_state,
                sde: self.sde.as_ref(),
                db: self.db.as_ref(),
                db_read_safe,
                belt_respawn_interval_secs: belt_interval_atomic
                    .load(std::sync::atomic::Ordering::Relaxed),
                downtime_utc_secs_of_day: downtime_utc_atomic
                    .load(std::sync::atomic::Ordering::Relaxed),
                mechanic_rng: &mechanic_rng,
                staged_special_site_balls: std::collections::HashSet::new(),
                staged_wh_ore_anomalies: std::collections::HashSet::new(),
                staged_post_unlock_ops: &mut initial_post_unlock_ops,
                staged_post_commit_callbacks: Vec::new(),
            };
            self.content_providers.seed_all(&mut seed_ctx)?;
            (
                lifecycle_sm::StagedSeedClaims {
                    special_site_balls: seed_ctx.staged_special_site_balls,
                    wh_ore_anomalies: seed_ctx.staged_wh_ore_anomalies,
                },
                seed_ctx.staged_post_commit_callbacks,
            )
        };
        sync_ball_positions(&initial_ballpark, &ball_positions, &scrambled_balls);
        for (&bid, cs) in &initial_ballpark.combat_states {
            if !initial_actor_state
                .combat_baseline_provenance
                .contains_key(&bid)
            {
                activation_ops::init_provenance_for_spawn_combat_state(
                    &mut initial_actor_state.combat_baseline_provenance,
                    bid,
                    cs,
                );
            }
        }
        celestials::update_system_hibernation_flag(&initial_actor_state, &initial_ballpark, 0);
        protection::sync_all_protection_registry_in_actor(&initial_ballpark, &mut initial_actor_state);
        let initial_view = SystemView::from_ballpark(
            &initial_ballpark,
            Some(&initial_actor_state),
            initial_tidi,
            None,
        );
        let (view_tx, view_rx) = tokio::sync::watch::channel(Arc::new(initial_view));
        let view_tx = Arc::new(view_tx);
        let tidi_factor_bits = Arc::new(std::sync::atomic::AtomicU64::new(initial_tidi.to_bits()));
        let fighters_needs_sqlite_hydration = initial_actor_state.fighters_needs_sqlite_hydration;
        let fighters_dirty_stamp = Arc::clone(&initial_actor_state.fighters_dirty_stamp);
        Ok(PreparedSystemActivation {
            solar_system_id,
            lazy_gates,
            ball_positions,
            scrambled_balls,
            tethered_balls,
            committed_warp_balls,
            warp_stopped_at,
            active_module_ships,
            hibernated,
            hibernated_since_unix,
            idle_ticks,
            dynamic_ball_count,
            pending_destroyed_balls,
            broadcast_seq_gate_actor,
            tidi_factor_bits,
            view_tx,
            view_rx,
            ballpark: initial_ballpark,
            actor_state: initial_actor_state,
            fighters_needs_sqlite_hydration,
            fighters_dirty_stamp,
            initial_post_unlock_ops,
            staged_claims,
            staged_post_commit_callbacks,
        })
    }

    pub(crate) fn spawn_prepared_system_actor(
        &self,
        rt_handle: &tokio::runtime::Handle,
        prepared: PreparedSystemActivation,
    ) -> (SystemHandle, bool) {
        let PreparedSystemActivation {
            solar_system_id, lazy_gates, ball_positions, scrambled_balls, tethered_balls,
            committed_warp_balls, warp_stopped_at, active_module_ships, hibernated,
            hibernated_since_unix, idle_ticks, dynamic_ball_count, pending_destroyed_balls,
            broadcast_seq_gate_actor, tidi_factor_bits, view_tx, view_rx,
            ballpark, mut actor_state,
            fighters_needs_sqlite_hydration, fighters_dirty_stamp,
            initial_post_unlock_ops, staged_claims: _,
            staged_post_commit_callbacks: _,
        } = prepared;
        let (ct_driver, actor_rt_handle, ct_sentinel) = match rt_handle.runtime_flavor() {
            tokio::runtime::RuntimeFlavor::CurrentThread => {
                let driver = self.get_or_init_ct_driver();
                let driver_rt = driver.rt_handle().clone();
                let (rt_alive_tx, rt_alive_rx) = tokio::sync::oneshot::channel::<()>();
                let (actor_done_tx, actor_done_rx) = tokio::sync::oneshot::channel::<()>();
                let actor_exited =
                    Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
                let sentinel_guard = CtSentinelGuard {
                    rt_alive_tx: Some(rt_alive_tx),
                    actor_exited: Arc::clone(&actor_exited),
                };
                rt_handle.spawn(async move {
                    let _guard = sentinel_guard;
                    let _ = actor_done_rx.await;
                });
                (
                    Some(driver),
                    driver_rt,
                    Some((rt_alive_rx, actor_done_tx, actor_exited)),
                )
            }
            _ => (None, rt_handle.clone(), None),
        };
        let (cmd_tx, cmd_rx) = mpsc::channel::<SystemCommand>(SYSTEM_MAILBOX_CAPACITY);
        if let Ok(mut g) = self.runtime_handle.write() { *g = Some(actor_rt_handle.clone()); }
        let cmd_tx_weak_actor = cmd_tx.downgrade();
        let (event_tx, _) = broadcast::channel::<TickBroadcast>(4096);
        let event_tx_actor = event_tx.clone();
        let belt_interval_atomic = self.belt_respawn_interval_secs.clone();
        let downtime_utc_atomic = self.downtime_utc_secs_of_day.clone();
        let mechanic_rng = self.mechanic_rng.clone();
        let module_deactivation_hook_actor = self.module_deactivation_hook.clone();
        let module_deactivation_post_unlock_hook_actor =
            self.module_deactivation_post_unlock_hook.clone();
        let target_lock_completed_hook_actor = self.target_lock_completed_hook.clone();
        let db_opt_actor = self.db.clone();
        let post_unlock_actions_actor: Arc<RankedMutex<Vec<PostUnlockHookAction>, RANK_LEAF>> =
            Arc::new(RankedMutex::new(Vec::new()));
        let post_unlock_actions_in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let post_unlock_actions_in_flight_actor = Arc::clone(&post_unlock_actions_in_flight);
        let post_unlock_fallback = Arc::new(post_unlock::FallbackCoordinator::new());
        let post_unlock_fallback_actor = Arc::clone(&post_unlock_fallback);
        let actor_shutting_down = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let actor_shutting_down_actor = Arc::clone(&actor_shutting_down);
        let probes_flushed_gate = Arc::new(lifecycle_sm::LifecycleGate::new_stopping());
        let probes_flushed_gate_actor = Arc::clone(&probes_flushed_gate);
        let cooldown_persist_gate_actor = self.cooldown_persist_gate(solar_system_id);
        let post_unlock_actions_for_handle = Arc::clone(&post_unlock_actions_actor);
        let published_live = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let published_live_actor = Arc::clone(&published_live);
        let persisted_sim_times_actor = Arc::clone(&self.persisted_system_sim_times_s);
        let cold_scanner_probes_actor = Arc::clone(&self.cold_scanner_probes);
        let cold_moon_probes_actor = Arc::clone(&self.cold_moon_probes);
        let cold_npc_runtime_actor = Arc::clone(&self.cold_npc_runtime);
        let cold_probe_scan_contexts_actor = Arc::clone(&self.cold_probe_scan_contexts);
        let parked_npc_spawns_actor = Arc::clone(&self.parked_npc_spawns);
        let scanner_probe_replace_epoch_actor = Arc::clone(&self.scanner_probe_replace_epoch);
        let cold_scanner_probe_epoch_actor = Arc::clone(&self.cold_scanner_probe_epoch);
        let moon_probe_replace_epoch_actor = Arc::clone(&self.moon_probe_replace_epoch);
        let cold_moon_probe_epoch_actor = Arc::clone(&self.cold_moon_probe_epoch);
        let npc_runtime_replace_epoch_actor = Arc::clone(&self.npc_runtime_replace_epoch);
        let cold_npc_runtime_epoch_actor = Arc::clone(&self.cold_npc_runtime_epoch);
        let scanner_probe_seq_refs_actor = self.scanner_probe_seq_refs();
        let scanner_probe_seq_refs_for_meta = scanner_probe_seq_refs_actor.clone();
        let scanner_probe_seq_refs_shutdown = scanner_probe_seq_refs_actor.clone();
        let systems_weak_actor = Arc::downgrade(&self.systems);
        let cold_scanner_probes_shutdown = Arc::clone(&self.cold_scanner_probes);
        let cold_moon_probes_shutdown = Arc::clone(&self.cold_moon_probes);
        let cold_npc_runtime_shutdown = Arc::clone(&self.cold_npc_runtime);
        let scanner_probe_replace_epoch_shutdown = Arc::clone(&self.scanner_probe_replace_epoch);
        let cold_scanner_probe_epoch_shutdown = Arc::clone(&self.cold_scanner_probe_epoch);
        let moon_probe_replace_epoch_shutdown = Arc::clone(&self.moon_probe_replace_epoch);
        let cold_moon_probe_epoch_shutdown = Arc::clone(&self.cold_moon_probe_epoch);
        let npc_runtime_replace_epoch_shutdown = Arc::clone(&self.npc_runtime_replace_epoch);
        let cold_npc_runtime_epoch_shutdown = Arc::clone(&self.cold_npc_runtime_epoch);
        let pending_cold_probes =
            Arc::new(std::sync::Mutex::new(types::ColdProbeHandoffState::default()));
        let pending_cold_probes_actor = Arc::clone(&pending_cold_probes);
        let pending_cold_probes_for_handle = Arc::clone(&pending_cold_probes);
        actor_state.pending_cold_probes = Some(Arc::clone(&pending_cold_probes));
        let cluster_nodes_actor = Arc::clone(&self.cluster_nodes);
        let cooldown_persist_gate_for_handle = Arc::clone(&cooldown_persist_gate_actor);
        let ball_positions_actor = ball_positions.clone();
        let scrambled_balls_actor = scrambled_balls.clone();
        let warp_stopped_at_actor = warp_stopped_at.clone();
        let active_module_ships_actor = active_module_ships.clone();
        let pending_destroyed_actor = pending_destroyed_balls.clone();
        let view_tx_actor = Arc::clone(&view_tx);
        let tidi_factor_bits_actor = tidi_factor_bits.clone();
        let handle_ref_token = Arc::new(());
        let actor_ref_token = Arc::clone(&handle_ref_token);
        let drone_hydration_for_handle = actor_state.drone_hydration.clone();
        let drone_hydration_actor = actor_state.drone_hydration.clone();
        let last_auto_stepped_unix = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let sim_elapsed_secs_bits = Arc::new(std::sync::atomic::AtomicU64::new(
            view_rx.borrow().sim_elapsed_secs.to_bits(),
        ));
        let sim_elapsed_secs_bits_actor = sim_elapsed_secs_bits.clone();
        let last_visible_stamp = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last_visible_stamp_actor = last_visible_stamp.clone();
        let last_fx_stamp = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last_fx_stamp_actor = last_fx_stamp.clone();
        let unrebased_clock_offset_secs_actor = Arc::clone(&self.unrebased_clock_offset_secs);
        let explicit_update_state_guards_actor = Arc::clone(&self.explicit_update_state_guards);
        let command_panics = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let command_panics_actor = command_panics.clone();
        #[cfg(any(test, feature = "testkit"))]
        let panic_next_command_for_test = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(any(test, feature = "testkit"))]
        let panic_next_command_actor = panic_next_command_for_test.clone();
        #[cfg(any(test, feature = "testkit"))]
        let panic_on_command_countdown_for_test = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        #[cfg(test)]
        let after_shutdown_view_clear_hook = Arc::clone(&self.lifecycle_test_hooks.after_shutdown_view_clear_hook);
        #[cfg(any(test, feature = "testkit"))]
        let panic_on_command_countdown_actor = panic_on_command_countdown_for_test.clone();
        #[cfg(test)]
        let panic_after_destruction_for_test = Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(test)]
        let panic_after_destruction_actor = panic_after_destruction_for_test.clone();
        #[cfg(test)]
        let panic_after_command_guards_for_test =
            Arc::new(std::sync::atomic::AtomicBool::new(false));
        #[cfg(test)]
        let panic_after_command_guards_actor = panic_after_command_guards_for_test.clone();
        #[cfg(test)]
        let before_step_reply_hook_for_test: Arc<
            RankedMutex<Option<Box<dyn FnOnce() + Send>>, RANK_LEAF>,
        > = Arc::new(RankedMutex::new(None));
        #[cfg(test)]
        let before_step_reply_hook_actor = before_step_reply_hook_for_test.clone();

        struct ShutdownReplyGuard(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for ShutdownReplyGuard {
            fn drop(&mut self) {
                if let Some(reply) = self.0.take() {
                    let _ = reply.send(());
                }
            }
        }

        let post_unlock_worker_thread_id = Arc::new(std::sync::OnceLock::new());
        let post_unlock_worker_exited = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Some(ref driver) = ct_driver {
            driver.register_post_unlock_worker_thread_id(
                Arc::clone(&post_unlock_worker_thread_id),
                Arc::clone(&post_unlock_worker_exited),
            );
            driver.register_fallback_coordinator(&post_unlock_fallback);
        }
        let post_unlock_in_flight = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let post_unlock_in_flight_actor = Arc::clone(&post_unlock_in_flight);
        let completed_post_unlock_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let completed_post_unlock_seq_actor = Arc::clone(&completed_post_unlock_seq);
        let (worker_cb_tx, mut worker_cb_rx) =
            mpsc::unbounded_channel::<post_unlock::PostUnlockActorCallback>();
        let worker_cb_tx_handle = worker_cb_tx.clone();
        let post_commit_targets = post_unlock::PostCommitActorTargets {
            solar_system_id,
            worker_cb_tx,
            module_deactivation_hook: Arc::clone(&self.module_deactivation_hook),
            module_deactivation_post_unlock_hook: Arc::clone(&self.module_deactivation_post_unlock_hook),
        };
        let post_commit_targets_actor = post_commit_targets.clone();
        let (post_unlock_tx, post_unlock_worker_join) =
            post_unlock::spawn_post_unlock_worker(
                solar_system_id,
                post_unlock_worker_thread_id.clone(),
                post_unlock_worker_exited,
                Arc::clone(&completed_post_unlock_seq),
                module_deactivation_hook_actor.clone(),
                target_lock_completed_hook_actor.clone(),
                post_unlock_actions_actor.clone(),
                Arc::clone(&post_unlock_actions_in_flight),
                Arc::clone(&post_unlock_fallback),
                Arc::clone(&command_panics),
                post_commit_targets,
                Some(actor_rt_handle.clone()),
            );
        if !initial_post_unlock_ops.is_empty() {
            let _ = post_unlock::send_post_unlock_item(
                &post_unlock_tx,
                &post_unlock_in_flight_actor,
                post_unlock::PostUnlockWorkItem {
                    db_opt: self.db.clone(),
                    sde_opt: self.sde.clone(),
                    ops: initial_post_unlock_ops,
                    replies: Vec::new(),
                    in_flight_guard: None,
                    work_seq: 0,
                },
            );
        }
        let post_unlock_tx_handle = post_unlock_tx.clone();
        // Wrap BEFORE `spawn` so `Runtime::drop()` before first poll still sends `PostUnlockMsg::Shutdown`
        // and releases `CtSentinelGuard` without waiting on the condvar timeout.
        let post_unlock_shutdown = post_unlock::PostUnlockShutdownGuard(Some(post_unlock_tx));
        let (mut rt_alive_rx_opt, actor_exit_guard) = match ct_sentinel {
            Some((rx, done_tx, exited)) => (Some(rx), ActorExitGuard(Some((done_tx, exited)))),
            None => (None, ActorExitGuard(None)),
        };
        struct ActorShutdownCooldownMeta {
            solar_system_id: SolarSystemId,
            published_live: Arc<std::sync::atomic::AtomicBool>,
            tidi_factor_bits_actor: Arc<std::sync::atomic::AtomicU64>,
            cooldown_persist_gate_actor: Arc<CooldownPersistGate>,
            cluster_nodes_actor: Arc<RankedRwLock<ClusterNodeRegistry, RANK_SERVICE_STATE>>,
        }

        struct ActorShutdownProbesMeta {
            solar_system_id: SolarSystemId,
            published_live: Arc<std::sync::atomic::AtomicBool>,
            actor_shutting_down: Arc<std::sync::atomic::AtomicBool>,
            probes_flushed_gate: Arc<lifecycle_sm::LifecycleGate>,
            cold_scanner_probes: Arc<
                RankedRwLock<
                    ColdProbeStore<HashMap<i64, crate::router::ActiveScannerProbe>>,
                    RANK_LEAF,
                >,
            >,
            cold_moon_probes: Arc<
                RankedRwLock<ColdProbeStore<Vec<crate::router::ActiveMoonSurveyProbe>>, RANK_LEAF>,
            >,
            cold_npc_runtime: Arc<
                RankedRwLock<
                    ColdProbeStore<Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>>,
                    RANK_LEAF,
                >,
            >,
            cold_probe_scan_contexts: Arc<
                RankedRwLock<
                    HashMap<
                        SolarSystemId,
                        HashMap<
                            i64,
                            Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>,
                        >,
                    >,
                    RANK_LEAF,
                >,
            >,
            parked_npc_spawns: Arc<
                RankedRwLock<HashMap<SolarSystemId, crate::system_actor::npc_tactical_state_types::NpcSpawnManager>, RANK_LEAF>,
            >,
            scanner_probe_replace_epoch: Arc<std::sync::atomic::AtomicU64>,
            cold_scanner_probe_epoch: Arc<std::sync::atomic::AtomicU64>,
            moon_probe_replace_epoch: Arc<std::sync::atomic::AtomicU64>,
            cold_moon_probe_epoch: Arc<std::sync::atomic::AtomicU64>,
            npc_runtime_replace_epoch: Arc<std::sync::atomic::AtomicU64>,
            cold_npc_runtime_epoch: Arc<std::sync::atomic::AtomicU64>,
            scanner_probe_seq_refs: ScannerProbeSeqRefs,
            pending_cold_probes: Arc<std::sync::Mutex<types::ColdProbeHandoffState>>,
            view_tx: Arc<tokio::sync::watch::Sender<Arc<SystemView>>>,
            #[cfg(test)]
            after_shutdown_view_clear_hook: Arc<RankedMutex<Option<Arc<dyn Fn(SolarSystemId) + Send + Sync>>, RANK_LEAF>>,
        }

        fn merge_adopted_cold_probes(
            actor_state: &mut SystemActorState,
            adopted: types::AdoptedColdProbes,
        ) {
            for (pid, probe) in adopted.scanner {
                actor_state
                    .active_scanner_probes
                    .entry(pid)
                    .or_insert(probe);
            }
            for mp in adopted.moon {
                if !actor_state
                    .active_moon_probes
                    .iter()
                    .any(|existing| existing.probe_id == mp.probe_id)
                {
                    actor_state.active_moon_probes.push(mp);
                }
            }
            for (cid, ctxs) in adopted.scan_contexts {
                actor_state
                    .active_probe_scan_contexts
                    .entry(cid)
                    .or_default()
                    .extend(ctxs);
            }
            actor_state.scanner_probe_epoch =
                actor_state.scanner_probe_epoch.max(adopted.scanner_epoch);
            actor_state.moon_probe_epoch =
                actor_state.moon_probe_epoch.max(adopted.moon_epoch);
            if !adopted.npc_runtime.is_empty() {
                if actor_state.npc_runtime.is_empty() {
                    actor_state.npc_runtime = adopted.npc_runtime;
                } else {
                    Arc::make_mut(&mut actor_state.npc_runtime)
                        .merge_from_cold(&adopted.npc_runtime);
                }
            }
            actor_state.npc_runtime_epoch =
                actor_state.npc_runtime_epoch.max(adopted.npc_runtime_epoch);
            if let Some(adopted_npcs) = adopted.npc_spawns {
                if !actor_state.npc_spawns_initialized {
                    actor_state.npc_spawns = adopted_npcs;
                    actor_state.npc_spawns_initialized = true;
                } else {
                    actor_state.npc_spawns.merge_from(adopted_npcs);
                }
            }
        }

        fn adopt_pending_cold_probes(
            actor_state: &mut SystemActorState,
            handoff: &std::sync::Mutex<types::ColdProbeHandoffState>,
            seq_refs: &ScannerProbeSeqRefs,
        ) {
            let adopted_opt = {
                let mut guard = handoff.lock().unwrap_or_else(|e| e.into_inner());
                match std::mem::replace(&mut *guard, types::ColdProbeHandoffState::Adopted) {
                    types::ColdProbeHandoffState::PendingAdoption(adopted) => Some(adopted),
                    other @ (types::ColdProbeHandoffState::AwaitingPublish
                    | types::ColdProbeHandoffState::Adopted
                    | types::ColdProbeHandoffState::Closed) => {
                        *guard = other;
                        None
                    }
                }
            };
            if let Some(adopted) = adopted_opt {
                let _seq_guard = (!adopted.scanner.is_empty()).then(|| seq_refs.enter());
                merge_adopted_cold_probes(actor_state, adopted);
            }
        }

        struct ActorOwnedState {
            ballpark: Ballpark,
            actor_state: SystemActorState,
            shutdown_cooldown: Option<ActorShutdownCooldownMeta>,
            shutdown_probes: Option<ActorShutdownProbesMeta>,
        }

        impl ActorOwnedState {
            fn flush_shutdown_probes(&mut self) {
                let Some(meta) = self.shutdown_probes.take() else {
                    return;
                };
                meta.actor_shutting_down.store(true, std::sync::atomic::Ordering::SeqCst);
                // Close the Cold -> Live handoff slot before checking `published_live` or touching Cold/view locks.
                let prev_handoff = {
                    let mut guard = meta
                        .pending_cold_probes
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    std::mem::replace(&mut *guard, types::ColdProbeHandoffState::Closed)
                };
                // Early-return drop cases (skipping both Cold probe parking and `parked_npc_spawns`
                // writeback):
                // 1. `solar_system_id == 0`: synthetic test/dummy handle with no registry slot.
                // 2. `!published_live`: actor exited before `publish_loading_slot` marked it Live;
                //    any drained cold state remains owned by `publish_loading_slot`.
                // 3. `prev_handoff == AwaitingPublish`: actor closed `pending_cold_probes` before
                //    `publish_loading_slot` acquired it, so either cold state was never drained
                //    or `publish_loading_slot` observes the closed state and restores it directly.
                // 4. `held_lock_ranks >= RANK_LEAF`: unwinding while already holding a leaf-rank
                //    lock; skip acquiring `RANK_LEAF` maps so lock-rank inversion cannot occur.
                if meta.solar_system_id == 0
                    || !meta.published_live.load(std::sync::atomic::Ordering::Acquire)
                    || matches!(prev_handoff, types::ColdProbeHandoffState::AwaitingPublish)
                    || held_lock_ranks()
                        .iter()
                        .any(|&r| r >= eve_db::lock_rank::RANK_LEAF)
                {
                    meta.probes_flushed_gate.resolve(lifecycle_sm::GateResolution::SettledToCold);
                    return;
                }
                let _probe_seq_guard = meta.scanner_probe_seq_refs.enter();
                if let types::ColdProbeHandoffState::PendingAdoption(adopted) = prev_handoff {
                    merge_adopted_cold_probes(&mut self.actor_state, adopted);
                }
                let npc_spawns = std::mem::take(&mut self.actor_state.npc_spawns);
                self.actor_state.npc_spawns_initialized = false;
                {
                    let mut guard = meta
                        .parked_npc_spawns
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    if npc_spawns.is_empty() {
                        guard.remove(&meta.solar_system_id);
                    } else {
                        guard.insert(meta.solar_system_id, npc_spawns);
                    }
                }
                self.actor_state.active_probe_scan_contexts.clear();
                let mut scanner = std::mem::take(&mut self.actor_state.active_scanner_probes);
                // Strip negative launch-reservation IDs on shutdown.
                scanner.retain(|&pid, _| pid > 0);
                {
                    let mut guard = meta.cold_scanner_probes.write().unwrap_or_else(|e| e.into_inner());
                    let actor_ep = self.actor_state.scanner_probe_epoch;
                    let replace_ep = meta.scanner_probe_replace_epoch.load(std::sync::atomic::Ordering::Acquire);
                    let sys_ep = guard.system_epochs.get(&meta.solar_system_id).copied()
                        .unwrap_or_else(|| meta.cold_scanner_probe_epoch.load(std::sync::atomic::Ordering::Acquire));
                    if actor_ep >= replace_ep && actor_ep >= sys_ep {
                        guard.system_epochs.insert(meta.solar_system_id, actor_ep);
                        if scanner.is_empty() { guard.by_system.remove(&meta.solar_system_id); }
                        else { guard.by_system.insert(meta.solar_system_id, scanner); }
                    }
                }
                let moon = std::mem::take(&mut self.actor_state.active_moon_probes);
                {
                    let mut guard = meta.cold_moon_probes.write().unwrap_or_else(|e| e.into_inner());
                    let actor_ep = self.actor_state.moon_probe_epoch;
                    let replace_ep = meta.moon_probe_replace_epoch.load(std::sync::atomic::Ordering::Acquire);
                    let sys_ep = guard.system_epochs.get(&meta.solar_system_id).copied()
                        .unwrap_or_else(|| meta.cold_moon_probe_epoch.load(std::sync::atomic::Ordering::Acquire));
                    if actor_ep >= replace_ep && actor_ep >= sys_ep {
                        guard.system_epochs.insert(meta.solar_system_id, actor_ep);
                        if moon.is_empty() { guard.by_system.remove(&meta.solar_system_id); }
                        else { guard.by_system.insert(meta.solar_system_id, moon); }
                    }
                }
                let npc_runtime = std::mem::take(&mut self.actor_state.npc_runtime);
                {
                    let mut guard = meta.cold_npc_runtime.write().unwrap_or_else(|e| e.into_inner());
                    let actor_ep = self.actor_state.npc_runtime_epoch;
                    let replace_ep = meta.npc_runtime_replace_epoch.load(std::sync::atomic::Ordering::Acquire);
                    let sys_ep = guard.system_epochs.get(&meta.solar_system_id).copied()
                        .unwrap_or_else(|| meta.cold_npc_runtime_epoch.load(std::sync::atomic::Ordering::Acquire));
                    if actor_ep >= replace_ep && actor_ep >= sys_ep {
                        guard.system_epochs.insert(meta.solar_system_id, actor_ep);
                        if npc_runtime.is_empty() { guard.by_system.remove(&meta.solar_system_id); }
                        else { guard.by_system.insert(meta.solar_system_id, npc_runtime); }
                    }
                }
                // Eviction/stop discards ephemeral scan contexts cleanly without leaving Cold entries.
                meta.cold_probe_scan_contexts
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&meta.solar_system_id);
                meta.view_tx.send_modify(|v| {
                    let view = Arc::make_mut(v);
                    view.active_scanner_probes.clear();
                    view.scanner_probe_epoch = 0;
                    view.active_probe_scan_contexts.clear();
                    view.active_moon_probes.clear();
                    view.moon_probe_epoch = 0;
                    view.npc_runtime = Arc::default();
                    view.npc_runtime_epoch = 0;
                    view.npc_spawn_entity_ids = Arc::default();
                    view.sentry_gun_aggression = Arc::default();
                    view.gm_logi_soak = Arc::default();
                    view.gm_deadwarps = Arc::default();
                });
                #[cfg(test)]
                {
                    let cb = meta.after_shutdown_view_clear_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(cb) = cb { cb(meta.solar_system_id); }
                }
                meta.probes_flushed_gate.resolve(lifecycle_sm::GateResolution::SettledToCold);
            }

            fn flush_shutdown_cooldowns(&mut self) {
                let Some(meta) = self.shutdown_cooldown.take() else {
                    return;
                };
                if meta.solar_system_id == 0
                    || !meta.published_live.load(std::sync::atomic::Ordering::Acquire)
                    || !module_cooldowns::can_write_sqlite_safely()
                    || held_lock_ranks()
                        .iter()
                        .any(|&r| r >= eve_db::lock_rank::RANK_WORLD_INNER)
                {
                    return;
                }
                let captured_tidi =
                    celestials::clamp_tidi_factor_bits(&meta.tidi_factor_bits_actor);
                let payload_opt = module_cooldowns::take_stopped_cooldown_persist_payload_in_state(
                    &mut self.actor_state,
                    meta.solar_system_id,
                    &meta.cooldown_persist_gate_actor,
                    &meta.cluster_nodes_actor,
                    captured_tidi,
                );
                if let Some(payload) = payload_opt {
                    let _ = module_cooldowns::persist_cooldown_payload_with_gate_in_db(
                        meta.solar_system_id,
                        &meta.cooldown_persist_gate_actor,
                        payload,
                    );
                }
            }
        }

        impl Drop for ActorOwnedState {
            fn drop(&mut self) {
                self.flush_shutdown_cooldowns();
                self.flush_shutdown_probes();
            }
        }

        struct ActorSimTimeExitGuard {
            solar_system_id: SolarSystemId,
            published_live: Arc<std::sync::atomic::AtomicBool>,
            sim_elapsed_secs_bits: Arc<std::sync::atomic::AtomicU64>,
            persisted_system_sim_times_s: Arc<RankedRwLock<HashMap<SolarSystemId, f64>, RANK_LEAF>>,
            recorded: bool,
        }

        impl ActorSimTimeExitGuard {
            fn record_now(&mut self) {
                if self.recorded {
                    return;
                }
                self.recorded = true;
                if self.solar_system_id == 0
                    || !self
                        .published_live
                        .load(std::sync::atomic::Ordering::Acquire)
                    || held_lock_ranks().iter().any(|&r| r >= RANK_LEAF)
                {
                    return;
                }
                let final_sim_s = f64::from_bits(
                    self.sim_elapsed_secs_bits
                        .load(std::sync::atomic::Ordering::Acquire),
                );
                if final_sim_s.is_finite() && final_sim_s > 0.0 {
                    let mut guard = self
                        .persisted_system_sim_times_s
                        .write()
                        .unwrap_or_else(|e| e.into_inner());
                    guard
                        .entry(self.solar_system_id)
                        .and_modify(|prev| *prev = prev.max(final_sim_s))
                        .or_insert(final_sim_s);
                }
            }
        }

        impl Drop for ActorSimTimeExitGuard {
            fn drop(&mut self) {
                self.record_now();
            }
        }

        let sim_time_exit_guard = ActorSimTimeExitGuard {
            solar_system_id,
            published_live: Arc::clone(&published_live_actor),
            sim_elapsed_secs_bits: Arc::clone(&sim_elapsed_secs_bits_actor),
            persisted_system_sim_times_s: persisted_sim_times_actor,
            recorded: false,
        };
        let owned_state = ActorOwnedState {
            ballpark,
            actor_state,
            shutdown_cooldown: Some(ActorShutdownCooldownMeta {
                solar_system_id,
                published_live: Arc::clone(&published_live_actor),
                tidi_factor_bits_actor: Arc::clone(&tidi_factor_bits_actor),
                cooldown_persist_gate_actor: Arc::clone(&cooldown_persist_gate_actor),
                cluster_nodes_actor,
            }),
            shutdown_probes: Some(ActorShutdownProbesMeta {
                solar_system_id,
                published_live: published_live_actor,
                actor_shutting_down: Arc::clone(&actor_shutting_down_actor),
                probes_flushed_gate: probes_flushed_gate_actor,
                cold_scanner_probes: cold_scanner_probes_actor,
                cold_moon_probes: cold_moon_probes_actor,
                cold_npc_runtime: cold_npc_runtime_actor,
                cold_probe_scan_contexts: cold_probe_scan_contexts_actor,
                parked_npc_spawns: parked_npc_spawns_actor,
                scanner_probe_replace_epoch: Arc::clone(&scanner_probe_replace_epoch_actor),
                cold_scanner_probe_epoch: cold_scanner_probe_epoch_actor,
                moon_probe_replace_epoch: Arc::clone(&moon_probe_replace_epoch_actor),
                cold_moon_probe_epoch: cold_moon_probe_epoch_actor,
                npc_runtime_replace_epoch: Arc::clone(&npc_runtime_replace_epoch_actor),
                cold_npc_runtime_epoch: cold_npc_runtime_epoch_actor,
                scanner_probe_seq_refs: scanner_probe_seq_refs_for_meta,
                pending_cold_probes: Arc::clone(&pending_cold_probes_actor),
                view_tx: Arc::clone(&view_tx_actor),
                #[cfg(test)]
                after_shutdown_view_clear_hook,
            }),
        };
        let actor_rt_handle_actor = actor_rt_handle.clone();
        actor_rt_handle.spawn(async move {
            let _actor_exit_guard = actor_exit_guard;
            // Drop actor resources and `actor_ref_token` before closing `cmd_rx` and sending `shutdown_reply` (`#1542` R1 P2).
            let mut post_unlock_tx_opt = post_unlock_shutdown;
            let mut shutdown_reply = ShutdownReplyGuard(None);
            let mut cmd_rx = cmd_rx;
            let mut sim_time_exit_guard = sim_time_exit_guard;
            let (mut owned_state, actor_ref_token, view_tx_actor, ball_positions_actor, scrambled_balls_actor, warp_stopped_at_actor, active_module_ships_actor, pending_destroyed_actor, event_tx_actor) =
                (owned_state, actor_ref_token, view_tx_actor, ball_positions_actor, scrambled_balls_actor, warp_stopped_at_actor, active_module_ships_actor, pending_destroyed_actor, event_tx_actor);
            let mut last_active_totals: HashMap<BallId, (Option<i32>, Option<i32>)> = HashMap::new();
            let mut ball_spawn_tokens: HashMap<BallId, u64> = HashMap::new();
            adopt_pending_cold_probes(&mut owned_state.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
            flush_actor_active_drones_with(
                solar_system_id,
                &drone_hydration_actor,
                &owned_state.ballpark,
                &mut owned_state.actor_state,
                &view_tx_actor,
                &tidi_factor_bits_actor,
                &event_tx_actor,
                false,
            );
            adopt_pending_cold_probes(&mut owned_state.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
            weapon_effects::flush_actor_weapon_effects(
                solar_system_id,
                &owned_state.ballpark,
                &mut owned_state.actor_state,
                &view_tx_actor,
                &tidi_factor_bits_actor,
                event_tx_actor.receiver_count(),
                db_opt_actor.as_deref(),
                post_unlock_tx_opt.0.as_ref().map(|tx| (tx, &post_unlock_in_flight_actor)),
                false,
            );
            let actor_cb_state = ActorCallbackState {
                solar_system_id,
                ball_positions_actor: &ball_positions_actor,
                scrambled_balls_actor: &scrambled_balls_actor,
                active_module_ships_actor: &active_module_ships_actor,
                view_tx_actor: &view_tx_actor,
                pending_cold_probes_actor: &pending_cold_probes_actor,
                tidi_factor_bits_actor: &tidi_factor_bits_actor,
                sim_elapsed_secs_bits_actor: &sim_elapsed_secs_bits_actor,
                module_deactivation_hook_actor: &module_deactivation_hook_actor,
                module_deactivation_post_unlock_hook_actor: &module_deactivation_post_unlock_hook_actor,
                cooldown_persist_gate_actor: &cooldown_persist_gate_actor,
                cmd_tx_weak_actor: &cmd_tx_weak_actor,
                event_tx_actor: &event_tx_actor,
                command_panics_actor: &command_panics_actor,
            };
            let mut worker_cb_open = true;
            macro_rules! run_actor_batch {
                ($tx:expr, $batch:expr, $from_cb:expr) => {{
                    let batch = $batch;
                    let has_probe_cmd = batch.iter().any(|c| matches!(c, SystemCommand::MutateScannerProbes { .. } | SystemCommand::ReplaceScannerProbes { .. }));
                    let _probe_seq_guard = has_probe_cmd.then(|| scanner_probe_seq_refs_actor.enter());
                    adopt_pending_cold_probes(&mut owned_state.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                    let mut exec_env = ActorCmdExecEnv {
                        solar_system_id,
                        ballpark_actor: &mut owned_state.ballpark,
                        actor_state_actor: &mut owned_state.actor_state,
                        view_tx_actor: &view_tx_actor,
                        pending_cold_probes_actor: &pending_cold_probes_actor,
                        tidi_factor_bits_actor: &tidi_factor_bits_actor,
                        sim_elapsed_secs_bits_actor: &sim_elapsed_secs_bits_actor,
                        last_visible_stamp_actor: &last_visible_stamp_actor,
                        last_fx_stamp_actor: &last_fx_stamp_actor,
                        broadcast_seq_gate_actor: &broadcast_seq_gate_actor,
                        event_tx_actor: &event_tx_actor,
                        ball_positions_actor: &ball_positions_actor,
                        scrambled_balls_actor: &scrambled_balls_actor,
                        warp_stopped_at_actor: &warp_stopped_at_actor,
                        active_module_ships_actor: &active_module_ships_actor,
                        pending_destroyed_actor: &pending_destroyed_actor,
                        unrebased_clock_offset_secs_actor: &unrebased_clock_offset_secs_actor,
                        explicit_update_state_guards_actor: &explicit_update_state_guards_actor,
                        cooldown_persist_gate_actor: &cooldown_persist_gate_actor,
                        mechanic_rng: &mechanic_rng,
                        belt_interval_atomic: &belt_interval_atomic,
                        downtime_utc_atomic: &downtime_utc_atomic,
                        db_opt_actor: &db_opt_actor,
                        drone_hydration_actor: &drone_hydration_actor,
                        module_deactivation_hook_actor: &module_deactivation_hook_actor,
                        module_deactivation_post_unlock_hook_actor:
                            &module_deactivation_post_unlock_hook_actor,
                        target_lock_completed_hook_actor: &target_lock_completed_hook_actor,
                        cmd_tx_weak_actor: &cmd_tx_weak_actor,
                        post_unlock_in_flight_actor: &post_unlock_in_flight_actor,
                        completed_post_unlock_seq_actor: &completed_post_unlock_seq_actor,
                        post_unlock_actions_actor: &post_unlock_actions_actor,
                        post_unlock_actions_in_flight_actor: &post_unlock_actions_in_flight_actor,
                        post_unlock_fallback_actor: &post_unlock_fallback_actor,
                        post_commit_targets_actor: &post_commit_targets_actor,
                        command_panics_actor: &command_panics_actor,
                        actor_rt_handle_actor: &actor_rt_handle_actor,
                        ball_spawn_tokens: &mut ball_spawn_tokens,
                        last_active_totals: &mut last_active_totals,
                        #[cfg(any(test, feature = "testkit"))]
                        panic_next_command_actor: &panic_next_command_actor,
                        #[cfg(any(test, feature = "testkit"))]
                        panic_on_command_countdown_actor: &panic_on_command_countdown_actor,
                        #[cfg(test)]
                        panic_after_destruction_actor: &panic_after_destruction_actor,
                        #[cfg(test)]
                        panic_after_command_guards_actor: &panic_after_command_guards_actor,
                        #[cfg(test)]
                        before_step_reply_hook_actor: &before_step_reply_hook_actor,
                    };
                    execute_actor_cmd_batch(&mut exec_env, $tx, batch, $from_cb)
                }};
            }
            loop {
                let (cmd_batch, shutdown_requested, from_post_unlock_callback) =
                    tokio::select! {
                        biased;
                        cb_opt = worker_cb_rx.recv(), if worker_cb_open => {
                            match cb_opt {
                                Some(post_unlock::PostUnlockActorCallback::ActorCmd(cmd)) => {
                                    (vec![*cmd], false, true)
                                }
                                Some(cb) => {
                                    adopt_pending_cold_probes(&mut owned_state.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                                    actor_cb_state.run_callback(cb, &mut owned_state.ballpark, &mut owned_state.actor_state);
                                    continue;
                                }
                                None => {
                                    worker_cb_open = false;
                                    continue;
                                }
                            }
                        }
                        _ = async {
                            if let Some(rx) = rt_alive_rx_opt.as_mut() {
                                let _ = rx.await;
                            }
                        }, if rt_alive_rx_opt.is_some() => {
                            let _ = rt_alive_rx_opt.take();
                            break;
                        }
                        batch_opt = post_unlock::next_actor_cmd_batch(&mut cmd_rx, &mut shutdown_reply.0) => {
                            let Some((cmd_batch, shutdown_requested)) = batch_opt else {
                                break;
                            };
                            (cmd_batch, shutdown_requested, false)
                        }
                    };
                if let Some(reply) = run_actor_batch!(
                    post_unlock_tx_opt.0.as_ref(),
                    cmd_batch,
                    from_post_unlock_callback
                ) {
                    shutdown_reply.0 = Some(reply);
                    break;
                }
                if shutdown_requested {
                    break;
                }
            }
            actor_shutting_down_actor.store(true, std::sync::atomic::Ordering::SeqCst);
            let apply_shutdown_probe_cmd = |cmd: SystemCommand, owned: &mut ActorOwnedState| match cmd {
                SystemCommand::ReplaceScannerProbes { probes, epoch, reply, .. } => {
                    let _probe_seq_guard = scanner_probe_seq_refs_actor.enter();
                    adopt_pending_cold_probes(&mut owned.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                    let cur_replace_ep = scanner_probe_replace_epoch_actor.load(std::sync::atomic::Ordering::Acquire);
                    if ((epoch > 0 && epoch >= cur_replace_ep) || (epoch == 0 && owned.actor_state.scanner_probe_epoch >= cur_replace_ep))
                        && handle_cmds::apply_replace_scanner_probes_in_state(&mut owned.actor_state, probes, epoch)
                    {
                        view_tx_actor.send_modify(|v| {
                            let view = Arc::make_mut(v);
                            view.active_scanner_probes = owned.actor_state.active_scanner_probes.clone();
                            view.scanner_probe_epoch = owned.actor_state.scanner_probe_epoch;
                        });
                    }
                    let _ = reply.send(());
                }
                SystemCommand::ReplaceMoonProbes { probes, epoch, reply, .. } => {
                    adopt_pending_cold_probes(&mut owned.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                    let cur_replace_ep = moon_probe_replace_epoch_actor.load(std::sync::atomic::Ordering::Acquire);
                    if ((epoch > 0 && epoch >= cur_replace_ep) || (epoch == 0 && owned.actor_state.moon_probe_epoch >= cur_replace_ep))
                        && handle_cmds::apply_replace_moon_probes_in_state(&mut owned.actor_state, probes, epoch)
                    {
                        view_tx_actor.send_modify(|v| {
                            let view = Arc::make_mut(v);
                            view.active_moon_probes = owned.actor_state.active_moon_probes.clone();
                            view.moon_probe_epoch = owned.actor_state.moon_probe_epoch;
                        });
                    }
                    let _ = reply.send(());
                }
                SystemCommand::ReplaceNpcRuntime { state, epoch, reply, .. } => {
                    adopt_pending_cold_probes(&mut owned.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                    let cur_replace_ep = npc_runtime_replace_epoch_actor.load(std::sync::atomic::Ordering::Acquire);
                    if ((epoch > 0 && epoch >= cur_replace_ep) || (epoch == 0 && owned.actor_state.npc_runtime_epoch >= cur_replace_ep))
                        && handle_cmds::apply_replace_npc_runtime_in_state(&mut owned.actor_state, solar_system_id, state, epoch)
                    {
                        view_tx_actor.send_modify(|v| {
                            let view = Arc::make_mut(v);
                            view.npc_runtime = Arc::clone(&owned.actor_state.npc_runtime);
                            view.npc_runtime_epoch = owned.actor_state.npc_runtime_epoch;
                        });
                    }
                    let _ = reply.send(());
                }
                _ => {}
            };
            while let Ok(cmd) = cmd_rx.try_recv() {
                apply_shutdown_probe_cmd(cmd, &mut owned_state);
            }
            post_unlock_tx_opt.send_shutdown();
            let shutdown_deadline = tokio::time::sleep(std::time::Duration::from_secs(5));
            tokio::pin!(shutdown_deadline);
            tokio::pin!(post_unlock_worker_join);
            let mut worker_joined = false;
            let mut cmd_rx_open = true;
            while !worker_joined {
                tokio::select! {
                    biased;
                    cb_opt = worker_cb_rx.recv(), if worker_cb_open => {
                        match cb_opt {
                            Some(post_unlock::PostUnlockActorCallback::ActorCmd(cmd)) => {
                                let _ = run_actor_batch!(None, vec![*cmd], true);
                            }
                            Some(cb) => {
                                adopt_pending_cold_probes(&mut owned_state.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                                actor_cb_state.run_callback(cb, &mut owned_state.ballpark, &mut owned_state.actor_state);
                            }
                            None => { worker_cb_open = false; }
                        }
                    }
                    cmd_opt = cmd_rx.recv(), if cmd_rx_open => {
                        match cmd_opt {
                            Some(cmd) => apply_shutdown_probe_cmd(cmd, &mut owned_state),
                            None => cmd_rx_open = false,
                        }
                    }
                    res = &mut post_unlock_worker_join => {
                        let _ = res;
                        worker_joined = true;
                    }
                    _ = &mut shutdown_deadline => {
                        tracing::warn!(solar_system_id, "SystemActor timed out waiting for post_unlock_worker shutdown");
                        break;
                    }
                }
            }
            worker_cb_rx.close();
            while let Ok(cmd) = cmd_rx.try_recv() {
                apply_shutdown_probe_cmd(cmd, &mut owned_state);
            }
            while let Ok(cb) = worker_cb_rx.try_recv() {
                if worker_joined {
                    match cb {
                        post_unlock::PostUnlockActorCallback::ActorCmd(cmd) => {
                            let _ = run_actor_batch!(None, vec![*cmd], true);
                        }
                        other => {
                            adopt_pending_cold_probes(&mut owned_state.actor_state, &pending_cold_probes_actor, &scanner_probe_seq_refs_actor);
                            actor_cb_state.run_callback(other, &mut owned_state.ballpark, &mut owned_state.actor_state);
                        }
                    }
                } else {
                    drop(cb);
                }
            }
            drop(actor_cb_state);
            if let Some(ref db) = db_opt_actor {
                let (nh, dirty, sde, coord, lg, dirty_stamp) = (
                    owned_state.actor_state.fighters_needs_sqlite_hydration,
                    owned_state.actor_state.is_fighters_dirty(),
                    owned_state.actor_state.sde_opt.clone(),
                    Arc::clone(&owned_state.actor_state.fighters_persist),
                    owned_state.actor_state.fighters_lifecycle_gen,
                    Arc::clone(&owned_state.actor_state.fighters_dirty_stamp),
                );
                let ok_to_flush = if !nh || !dirty {
                    true
                } else {
                    match fighters_persistence::load_fighters_for_shutdown_sync(db, solar_system_id, sde.as_deref(), &coord, lg) {
                        Ok(Some(loaded)) => { let _ = fighters::merge_missing_fighter_entries(&mut owned_state.actor_state, loaded, false, true); true }
                        Ok(None) => false,
                        Err(err) => { tracing::warn!(solar_system_id, error = %err, "SystemActor failed to hydrate fighters on shutdown; preserving dirty state"); false }
                    }
                };
                if ok_to_flush {
                    if let Some(snap) = owned_state.actor_state.take_fighter_checkpoint_snapshot() {
                        if let Err(err) = fighters_persistence::persist_live_fighter_snapshot_sync(db, solar_system_id, &coord, &snap, &dirty_stamp, true) {
                            tracing::warn!(solar_system_id, error = %err, "SystemActor failed to flush fighter checkpoint on shutdown; keeping dirty flag");
                        }
                    }
                }
                weapon_effects::flush_actor_weapon_effects(
                    solar_system_id,
                    &owned_state.ballpark,
                    &mut owned_state.actor_state,
                    &view_tx_actor,
                    &tidi_factor_bits_actor,
                    event_tx_actor.receiver_count(),
                    Some(db),
                    None,
                    true,
                );
            }
            flush_actor_active_drones_with(
                solar_system_id,
                &drone_hydration_actor,
                &owned_state.ballpark,
                &mut owned_state.actor_state,
                &view_tx_actor,
                &tidi_factor_bits_actor,
                &event_tx_actor,
                true,
            );
            let _ = tokio::task::spawn_blocking({
                let fallback = Arc::clone(&post_unlock_fallback_actor);
                let actions = Arc::clone(&post_unlock_actions_actor);
                let in_flight = Arc::clone(&post_unlock_actions_in_flight_actor);
                let command_panics = Arc::clone(&command_panics_actor);
                move || {
                    fallback.drain_synchronously_on_shutdown(
                        solar_system_id,
                        &actions,
                        &in_flight,
                        &command_panics,
                        worker_joined,
                    );
                }
            })
            .await;
            while let Ok(cmd) = cmd_rx.try_recv() {
                apply_shutdown_probe_cmd(cmd, &mut owned_state);
            }
            owned_state.flush_shutdown_cooldowns();
            while let Ok(cmd) = cmd_rx.try_recv() {
                apply_shutdown_probe_cmd(cmd, &mut owned_state);
            }
            owned_state.flush_shutdown_probes();
            let leftover_post_unlock_actions = {
                let mut actions = post_unlock_actions_actor.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut *actions)
            };
            drop(leftover_post_unlock_actions);
            drop((
                owned_state,
                actor_ref_token,
                view_tx_actor,
                ball_positions_actor,
                scrambled_balls_actor,
                warp_stopped_at_actor,
                active_module_ships_actor,
                pending_destroyed_actor,
                event_tx_actor,
            ));
            sim_time_exit_guard.record_now();
            cmd_rx.close();
            while let Ok(late_cmd) = cmd_rx.try_recv() {
                match late_cmd {
                    cmd @ SystemCommand::ReplaceScannerProbes { recover_on_late_shutdown: true, .. } => {
                        make_scanner_probe_replace_recovery(
                            solar_system_id,
                            systems_weak_actor.clone(),
                            Arc::clone(&cold_scanner_probes_shutdown),
                            Arc::clone(&scanner_probe_replace_epoch_shutdown),
                            Arc::clone(&cold_scanner_probe_epoch_shutdown),
                            Some(scanner_probe_seq_refs_shutdown.clone()),
                            8,
                        )(cmd);
                    }
                    cmd @ SystemCommand::ReplaceMoonProbes { recover_on_late_shutdown: true, .. } => {
                        make_moon_probe_replace_recovery(
                            solar_system_id,
                            systems_weak_actor.clone(),
                            Arc::clone(&cold_moon_probes_shutdown),
                            Arc::clone(&moon_probe_replace_epoch_shutdown),
                            Arc::clone(&cold_moon_probe_epoch_shutdown),
                            None,
                            8,
                        )(cmd);
                    }
                    cmd @ SystemCommand::ReplaceNpcRuntime { recover_on_late_shutdown: true, .. } => {
                        make_npc_runtime_replace_recovery(
                            solar_system_id,
                            systems_weak_actor.clone(),
                            Arc::clone(&cold_npc_runtime_shutdown),
                            Arc::clone(&npc_runtime_replace_epoch_shutdown),
                            Arc::clone(&cold_npc_runtime_epoch_shutdown),
                            None,
                            8,
                        )(cmd);
                    }
                    _ => {}
                }
            }
            drop((cmd_rx, shutdown_reply));
        });

        let fighters_needs_hydration =
            Arc::new(std::sync::atomic::AtomicBool::new(fighters_needs_sqlite_hydration));
        let fighter_ctx = Arc::new(fighters_persistence::FighterHandleCtx {
            dirty_stamp: fighters_dirty_stamp, persist: Arc::clone(&self.fighter_persist), db_opt: self.db.clone(),
        });
        let handle = SystemHandle {
            solar_system_id, cmd_tx,
            post_unlock_tx: post_unlock_tx_handle, worker_cb_tx: worker_cb_tx_handle,
            ct_driver, actor_rt_handle: Some(actor_rt_handle), post_unlock_worker_thread_id,
            post_unlock_in_flight, completed_post_unlock_seq,
            fighters_needs_hydration, fighter_ctx, event_tx,
            ball_positions, scrambled_balls, tethered_balls, committed_warp_balls, warp_stopped_at, active_module_ships,
            handle_ref_token, drone_hydration: drone_hydration_for_handle, view_tx, view_rx,
            last_auto_stepped_unix, tidi_factor_bits, sim_elapsed_secs_bits, last_visible_stamp, last_fx_stamp,
            command_panics, pending_destroyed_balls, pending_cold_probes: pending_cold_probes_for_handle, hibernated, hibernated_since_unix, idle_ticks, dynamic_ball_count,
            #[cfg(any(test, feature = "testkit"))] panic_next_command_for_test,
            #[cfg(any(test, feature = "testkit"))] panic_on_command_countdown_for_test,
            #[cfg(test)] panic_after_destruction_for_test,
            #[cfg(test)] panic_after_command_guards_for_test,
            #[cfg(test)] before_step_reply_hook_for_test,
            npc_death_hook: Arc::clone(&self.npc_death_hook),
            module_deactivation_hook: Arc::clone(&self.module_deactivation_hook),
            module_deactivation_post_unlock_hook: Arc::clone(&self.module_deactivation_post_unlock_hook),
            target_lock_completed_hook: Arc::clone(&self.target_lock_completed_hook),
            system_step_hook: Arc::clone(&self.system_step_hook),
            post_unlock_actions: post_unlock_actions_for_handle,
            post_unlock_actions_in_flight,
            post_unlock_fallback,
            actor_shutting_down,
            probes_flushed_gate,
            published_live,
            cooldown_persist_gate: cooldown_persist_gate_for_handle,
        };
        (handle, lazy_gates)
    }
}

#[cfg(test)] #[path = "system_actor_tests.rs"] mod system_actor_tests;
#[cfg(test)] #[path = "system_actor_extra_tests.rs"] mod system_actor_extra_tests;
#[cfg(test)] #[path = "system_actor/cycles_extra_unit_tests.rs"] mod cycles_extra_unit_tests;
#[cfg(test)] #[path = "system_actor/lifecycle_tests.rs"] mod lifecycle_tests;
#[cfg(test)] #[path = "system_actor/drones_tests.rs"] mod drones_tests;
#[cfg(test)] #[path = "system_actor_combat_ai_deep_extra_unit_tests.rs"] mod system_actor_combat_ai_deep_extra_unit_tests;

