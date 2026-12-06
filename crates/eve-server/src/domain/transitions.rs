//! Protocol-agnostic solar-system space relocation domain operations (`#1193`, `#1542`).
//!
//! Shared across GM relocation commands (`/tr`, `/teleport`, `/translocate`, `/moveme`) and
//! live gameplay cross-system jumps (Starter Shipcaster, Wormhole jumps) so departure cleanup,
//! `#1542` non-waking origin lookups (`get_handle`), DB transition with `restore_ball` rollback,
//! arrival ball spawning, combat-state preservation, gate-cloak/invulnerability policy, and
//! `execute_session_transition_sync` converge on one canonical path.

#![forbid(unsafe_code)]

use crate::domain::world_sim_hooks::world_sim_domain_hooks;
use crate::domain::DomainError;
use crate::router::session_transition::{
    record_session_change_timer, SessionTransitionSpec, TransitionKind,
};
use crate::router::ServerContext;
use crate::system_actor::{SessionArrivalWakeReason, SystemHandle};
use eve_db::CharacterRecord;
use eve_destiny::{Ball, CombatState, MovementMode};
use eve_machonet::SessionState;
use glam::DVec3;

const DEFAULT_SHIP_MAX_VELOCITY: f64 = 300.0;
const DEFAULT_SHIP_INERTIA: f64 = 0.5;
const DEFAULT_SHIP_MASS: f64 = 1_000_000.0;
const DEFAULT_SHIP_RADIUS: f64 = 50.0;

/// Policy governing how the destination solar system actor is woken after validation (`#1542`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DestinationWakePolicy {
    /// Wake as a live gameplay session arrival (e.g. jump, shipcaster, wormhole).
    SessionArrival(SessionArrivalWakeReason),
    /// Wake on behalf of an explicit GM/QA slash command.
    GmCommand(String),
}

/// Session-level transition variant passed to `execute_session_transition_sync`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceTransitionKind {
    /// GM relocation (`/tr`, `/teleport`, `/translocate`, `/moveme`).
    Teleport,
    /// Gameplay space jump (`shipcaster`, `wormhole_jump`, etc.).
    JumpSystem,
}

/// Policy determining how destination ship hull/armor/shield/capacitor state is initialized.
#[derive(Debug, Clone)]
pub enum CombatStatePreservation {
    /// Build a fresh combat state from persisted DB/SDE attributes.
    Fresh,
    /// Preserve ratios via `apply_preserved_combat_state` (used by wormhole jumps).
    PreserveNormalized { fallback: Option<CombatState> },
    /// Preserve exact shield/armor/hull/capacitor values clamped to destination maxes (shipcaster).
    PreserveClamped { fallback: Option<CombatState> },
}

impl CombatStatePreservation {
    fn fallback_combat_state(&self) -> Option<&CombatState> {
        match self {
            Self::Fresh => None,
            Self::PreserveNormalized { fallback } | Self::PreserveClamped { fallback } => {
                fallback.as_ref()
            }
        }
    }
}

/// Arrival gate-cloak and post-jump invulnerability policy applied to the spawned ball.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateCloakInvulnPolicy {
    pub gate_cloak_ticks: u32,
    pub undock_invuln_ticks: u32,
    pub sync_invuln_with_undock_timer: bool,
    pub slim_meta_cloaked: bool,
}

impl GateCloakInvulnPolicy {
    /// No arrival gate cloak or jump invulnerability (GM `/tr`, `/moveme`).
    pub fn none() -> Self {
        Self {
            gate_cloak_ticks: 0,
            undock_invuln_ticks: 0,
            sync_invuln_with_undock_timer: false,
            slim_meta_cloaked: false,
        }
    }

    /// Standard 60-tick post-jump gate cloak and invulnerability timer.
    pub fn standard_jump_cloak() -> Self {
        Self {
            gate_cloak_ticks: 60,
            undock_invuln_ticks: 60,
            sync_invuln_with_undock_timer: true,
            slim_meta_cloaked: true,
        }
    }
}

/// Controls whether `leave_space_in_snap` is recorded on departure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaveSpaceSnapMode {
    Never,
    OnlyIfTakenBall,
    Always,
}

/// Cleanup flags executed when leaving the departing space scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaveSpaceCleanupPolicy {
    pub abandon_drones: bool,
    pub abort_self_destruct: bool,
    pub deactivate_modules: bool,
    pub leave_space_in_snap: LeaveSpaceSnapMode,
    pub stop_and_flush_warp_on_cross_system: bool,
}

impl LeaveSpaceCleanupPolicy {
    /// Cleanup policy for GM `/tr` / `/moveme` relocations (`#1193`, `#1542`).
    pub fn gm_teleport() -> Self {
        Self {
            abandon_drones: true,
            abort_self_destruct: true,
            deactivate_modules: true,
            leave_space_in_snap: LeaveSpaceSnapMode::Always,
            stop_and_flush_warp_on_cross_system: true,
        }
    }

    /// Full gameplay cross-system space departure cleanup policy.
    pub fn gameplay_jump() -> Self {
        Self {
            abandon_drones: true,
            abort_self_destruct: true,
            deactivate_modules: true,
            leave_space_in_snap: LeaveSpaceSnapMode::Always,
            stop_and_flush_warp_on_cross_system: false,
        }
    }
}

/// Parameters for [`relocate_character_in_space`].
#[derive(Debug, Clone)]
pub struct RelocateInSpaceRequest {
    pub char_id: i64,
    pub ship_id: i64,
    pub old_sys_id: u32,
    pub old_dock: Option<(i64, bool)>,
    pub dest_sys_id: u32,
    pub was_in_space: bool,
    /// Explicit destination position; when `None`, cross-system or undock arrival spawns use
    /// `fallback_arrival_position`, while same-system in-space keeps the current ball position.
    pub arrival_position: Option<DVec3>,
    pub fallback_arrival_position: DVec3,
    pub arrival_velocity: DVec3,
    pub require_take_ball: bool,
    pub take_ball_missing_code: &'static str,
    pub db_transition_failed_code: &'static str,
    pub destination_wake: DestinationWakePolicy,
    pub transition_kind: SpaceTransitionKind,
    pub transition_reason: &'static str,
    pub combat_state_preservation: CombatStatePreservation,
    pub gate_cloak_invuln: GateCloakInvulnPolicy,
    pub cleanup: LeaveSpaceCleanupPolicy,
    pub sync_local_chat: bool,
    pub persist_item_position: bool,
    pub record_session_change_timer: bool,
    pub record_solar_system_jump: bool,
    pub bind_beyonce: bool,
    pub push_set_state: bool,
}

/// Outcome returned by [`relocate_character_in_space`].
#[derive(Clone)]
pub struct RelocateInSpaceOutcome {
    pub updated_ch: CharacterRecord,
    pub dest_handle: SystemHandle,
    pub dest_tick: u64,
    pub ship_type_id: u32,
    pub same_system_in_space: bool,
    pub stopped_mid_warp: bool,
    pub arrival_position: Option<DVec3>,
}

impl std::fmt::Debug for RelocateInSpaceOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelocateInSpaceOutcome")
            .field("character_id", &self.updated_ch.character_id)
            .field("solar_system_id", &self.updated_ch.solar_system_id)
            .field("dest_tick", &self.dest_tick)
            .field("ship_type_id", &self.ship_type_id)
            .field("same_system_in_space", &self.same_system_in_space)
            .field("stopped_mid_warp", &self.stopped_mid_warp)
            .field("arrival_position", &self.arrival_position)
            .finish()
    }
}

async fn wake_destination_handle(
    ctx: &ServerContext,
    dest_sys_id: u32,
    policy: &DestinationWakePolicy,
) -> Result<SystemHandle, DomainError> {
    let res = match policy {
        DestinationWakePolicy::SessionArrival(reason) => {
            ctx.systems
                .wake_for_session_arrival_async(dest_sys_id, *reason)
                .await
        }
        DestinationWakePolicy::GmCommand(cmd) => {
            ctx.systems
                .wake_for_gm_command_async(dest_sys_id, cmd.as_str())
                .await
        }
    };
    res.map_err(|e| {
        DomainError::internal(
            "SystemTransitionFailed",
            format!("Failed to wake solar system {dest_sys_id}: {e}"),
        )
    })
}

struct TransitionDbRollbackSnapshot {
    db: eve_db::characters::SpaceTransitionDbRollbackSnapshot,
    prev_ship_fitting: Option<eve_dogma::ShipFittingEngine>,
    deactivated: bool,
}

fn capture_transition_db_rollback(
    ctx: &ServerContext,
    req: &RelocateInSpaceRequest,
) -> TransitionDbRollbackSnapshot {
    let db = ctx.db.capture_space_transition_rollback(
        req.char_id,
        req.ship_id,
        req.old_sys_id,
        &ctx.sde,
    );
    let prev_ship_fitting = (db.effective_ship_id > 0)
        .then(|| {
            ctx.ship_fittings
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get(&db.effective_ship_id)
                .cloned()
        })
        .flatten();
    TransitionDbRollbackSnapshot {
        db,
        prev_ship_fitting,
        deactivated: false,
    }
}

async fn rollback_failed_destination(
    ctx: &ServerContext,
    req: &RelocateInSpaceRequest,
    rollback_opt: Option<&TransitionDbRollbackSnapshot>,
    old_handle: Option<&SystemHandle>,
    taken: Option<crate::system_actor::TakenBall>,
) {
    let _ = ctx.db.rollback_space_transition(
        req.char_id,
        req.ship_id,
        req.old_sys_id,
        req.old_dock,
        rollback_opt.map(|rb| &rb.db),
        &ctx.sde,
    );
    if let Some(rb) = rollback_opt {
        if rb.db.effective_ship_id > 0 {
            match &rb.prev_ship_fitting {
                Some(prev_fit) => ctx.store_ship_fitting(rb.db.effective_ship_id, prev_fit.clone()),
                None => ctx.invalidate_ship_fitting_cache_only(rb.db.effective_ship_id),
            }
        }
    }
    if let (Some(oh), Some(ball)) = (old_handle, taken) {
        let _ = oh.restore_ball(ball).await;
    }
}

/// Clears all active, reconnect-return, deferred-finish, and actor warp provenance tracking for
/// `ship_id` (`#1175`, `#1541`).
pub fn clear_warp_tracking(sys_handle: &SystemHandle, ship_id: i64) {
    sys_handle.clear_warp_tracking(ship_id);
}

/// Applies captured pre-jump ship combat state onto the newly spawned destination state (`#368`).
pub(crate) fn apply_preserved_combat_state(dest: &mut CombatState, prev_opt: Option<CombatState>) {
    let Some(prev) = prev_opt else {
        return;
    };
    let s_frac = (prev.shield_hp / prev.max_shield_hp.max(1.0)).clamp(0.0, 1.0);
    let a_frac = (prev.armor_hp / prev.max_armor_hp.max(1.0)).clamp(0.0, 1.0);
    let h_frac = (prev.structure_hp / prev.max_structure_hp.max(1.0)).clamp(0.0, 1.0);
    let c_frac = (prev.capacitor / prev.max_capacitor.max(1.0)).clamp(0.0, 1.0);
    dest.shield_hp = (dest.max_shield_hp * s_frac).min(dest.max_shield_hp);
    dest.armor_hp = (dest.max_armor_hp * a_frac).min(dest.max_armor_hp);
    dest.structure_hp = (dest.max_structure_hp * h_frac).min(dest.max_structure_hp);
    dest.capacitor = (dest.max_capacitor * c_frac).min(dest.max_capacitor);
    dest.active_breacher_dot = prev.active_breacher_dot;
    dest.entropic_spool_cycles = prev.entropic_spool_cycles;
}

/// Snapshot of active module IDs, active charges, and fit inputs cleared when leaving space.
#[derive(Debug, Clone, Default)]
pub(crate) struct DeactivatedShipModules {
    pub active_mods: Vec<i64>,
    pub cleared_overloads: bool,
    pub prev_active_charges: Vec<(i64, u32)>,
    pub prev_ship_fit_inputs: Option<eve_db::ShipFitInputsRecord>,
}

/// Clears persisted module active states, active charges, and overloads for `ship_id` in `snap`.
pub(crate) fn deactivate_ship_modules_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> DeactivatedShipModules {
    let active_mods: Vec<i64> = snap
        .items
        .items_in_location(ship_id)
        .filter(|it| snap.is_module_active_state(it.item_id))
        .map(|it| it.item_id)
        .collect();
    let mut prev_active_charges = Vec::new();
    for &mid in &active_mods {
        if let Some(charge_tid) = snap.module_active_charges.get(&mid).copied() {
            prev_active_charges.push((mid, charge_tid));
        }
        snap.clear_module_active_state(mid);
    }
    let prev_ship_fit_inputs = snap.ship_fit_inputs.get(&ship_id).cloned();
    let cleared_overloads = ServerContext::clear_all_persisted_ship_overloads(snap, ship_id);
    DeactivatedShipModules {
        active_mods,
        cleared_overloads,
        prev_active_charges,
        prev_ship_fit_inputs,
    }
}

async fn detect_and_stop_warp(handle: &SystemHandle, ship_id: i64, flush_peers: bool) -> bool {
    let tracked_warp = handle.is_active_warp(ship_id) || handle.is_return_warp(ship_id);
    let ball_warping = handle
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|(_, ball)| matches!(ball.mode, MovementMode::Warp { .. }));
    if !tracked_warp && !ball_warping {
        return false;
    }
    let _ = handle.force_stop_warp(ship_id);
    clear_warp_tracking(handle, ship_id);
    if flush_peers {
        let _ = handle.flush_peer_observer_updates(None).await;
    }
    true
}

fn lookup_ship_type_id(ctx: &ServerContext, ship_id: i64) -> u32 {
    ctx.db
        .with_snapshot(|snap| snap.items.get(&ship_id).map(|i| i.type_id))
        .unwrap_or(587)
}

fn apply_arrival_combat_and_cloak_policy(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    ship_type_id: u32,
    taken_cs: Option<CombatState>,
    preservation: &CombatStatePreservation,
    cloak_policy: &GateCloakInvulnPolicy,
) -> (CombatState, eve_destiny::SlimItemMeta) {
    let mut combat_state = ctx.build_ship_combat_state(char_id, ship_id, ship_type_id);
    match preservation {
        CombatStatePreservation::Fresh => {}
        CombatStatePreservation::PreserveNormalized { fallback } => {
            apply_preserved_combat_state(
                &mut combat_state,
                taken_cs.or_else(|| fallback.clone()),
            );
        }
        CombatStatePreservation::PreserveClamped { fallback } => {
            if let Some(prev) = taken_cs.or_else(|| fallback.clone()) {
                if prev.shield_hp.is_finite() {
                    combat_state.shield_hp =
                        prev.shield_hp.clamp(0.0, combat_state.max_shield_hp.max(0.0));
                }
                if prev.armor_hp.is_finite() {
                    combat_state.armor_hp =
                        prev.armor_hp.clamp(0.0, combat_state.max_armor_hp.max(0.0));
                }
                if prev.structure_hp.is_finite() && prev.structure_hp > 0.0 {
                    combat_state.structure_hp =
                        prev.structure_hp.clamp(1e-6, combat_state.max_structure_hp.max(1e-6));
                }
                if prev.capacitor.is_finite() {
                    combat_state.capacitor =
                        prev.capacitor.clamp(0.0, combat_state.max_capacitor.max(0.0));
                }
            }
        }
    }

    if cloak_policy.gate_cloak_ticks > 0 {
        combat_state.is_cloaked = true;
        combat_state.gate_cloak_remaining_ticks = cloak_policy.gate_cloak_ticks;
    }
    if cloak_policy.undock_invuln_ticks > 0 {
        combat_state.undock_invulnerable_remaining_ticks = cloak_policy.undock_invuln_ticks;
        combat_state.sync_invuln_with_undock_timer = cloak_policy.sync_invuln_with_undock_timer;
    }

    let mut slim_meta = ctx.build_ship_slim_meta(char_id, ship_type_id);
    if cloak_policy.slim_meta_cloaked {
        slim_meta.is_cloaked = true;
    }
    (combat_state, slim_meta)
}

async fn spawn_arrival_ship_ball(
    ctx: &ServerContext,
    dest_handle: &SystemHandle,
    req: &RelocateInSpaceRequest,
    ship_id: i64,
    arrival_pos: DVec3,
    taken: Option<&crate::system_actor::TakenBall>,
) -> Result<(u64, u32), DomainError> {
    if ship_id <= 0 {
        return Ok((0, 0));
    }
    let (mut new_ball, ship_type_id, taken_cs) = if let Some(t) = taken {
        let tid = t.ball.type_id;
        (t.ball.clone(), tid, t.combat_state.clone())
    } else {
        let tid = lookup_ship_type_id(ctx, ship_id);
        let ball = Ball {
            id: ship_id,
            type_id: tid,
            position: arrival_pos,
            velocity: req.arrival_velocity,
            max_velocity: DEFAULT_SHIP_MAX_VELOCITY,
            inertia: DEFAULT_SHIP_INERTIA,
            mass: DEFAULT_SHIP_MASS,
            radius: DEFAULT_SHIP_RADIUS,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        };
        (ball, tid, None)
    };
    new_ball.position = arrival_pos;
    new_ball.velocity = req.arrival_velocity;
    new_ball.speed_fraction = 0.0;
    new_ball.mode = MovementMode::Stop;

    let (combat_state, slim_meta) = apply_arrival_combat_and_cloak_policy(
        ctx,
        req.char_id,
        ship_id,
        ship_type_id,
        taken_cs,
        &req.combat_state_preservation,
        &req.gate_cloak_invuln,
    );
    let dest_tick = dest_handle
        .spawn_ball_with_meta(new_ball, combat_state, slim_meta)
        .await
        .map_err(|msg| {
            DomainError::internal(
                req.db_transition_failed_code,
                format!(
                    "Failed to spawn ship ball {ship_id} in solar system {}: {msg}",
                    req.dest_sys_id
                ),
            )
        })?;
    Ok((dest_tick, ship_type_id))
}

fn finish_session_and_post_hooks(
    ctx: &ServerContext,
    mut session: Option<&mut SessionState>,
    req: &RelocateInSpaceRequest,
    dest_tick: u64,
) {
    if req.record_session_change_timer {
        record_session_change_timer(
            ctx,
            req.char_id,
            ctx.now_unix(),
            req.dest_sys_id,
            dest_tick,
            req.transition_reason,
        );
    }
    let transition_kind = match req.transition_kind {
        SpaceTransitionKind::Teleport => TransitionKind::Teleport {
            solar_system_id: req.dest_sys_id,
            dock_id: None,
            ship_id: None,
        },
        SpaceTransitionKind::JumpSystem => TransitionKind::JumpSystem {
            solar_system_id: req.dest_sys_id,
        },
    };
    let _ = ctx.execute_session_transition_sync(
        session.as_deref_mut(),
        SessionTransitionSpec::for_kind(req.char_id, transition_kind, req.transition_reason)
            .with_apply_db(false)
            .with_cleanup_departing_space(false)
            .with_sync_local_chat(false)
            .with_emit_on_session_changed(false),
    );
    if req.record_solar_system_jump {
        world_sim_domain_hooks(&ctx.sde).record_solar_system_jump(ctx, req.char_id, req.dest_sys_id);
    }
    if req.bind_beyonce {
        if let Some(sess) = session {
            let _ = ctx.bind_object(sess, "beyonce", i64::from(req.dest_sys_id));
        }
    }
}

/// Shared space relocation operation for GM `/tr` / `/moveme` and gameplay cross-system jumps.
///
/// Cold origin system actors are never woken (`#1542`): departure looks up `old_sys_id` with
/// `ctx.systems.get_handle(old_sys_id)`. On DB persistence, destination-wake, or arrival-spawn
/// failure after `take_ball`, character location and the removed ball are rolled back.
pub async fn relocate_character_in_space(
    ctx: &ServerContext,
    session: Option<&mut SessionState>,
    req: RelocateInSpaceRequest,
) -> Result<RelocateInSpaceOutcome, DomainError> {
    let (outcome, ()) = Box::pin(relocate_character_in_space_with_pre_spawn(
        ctx,
        session,
        req,
        || (),
    ))
    .await?;
    Ok(outcome)
}

/// Variant of [`relocate_character_in_space`] invoking `pre_spawn_hook` after rollbackable
/// pre-spawn DB preparation (`deactivate_ship_modules_in_snap`, `leave_space_in_snap`, and
/// `item_positions`) and immediately before destination `spawn_arrival_ship_ball` /
/// `build_ship_combat_state` so `space_entry_epoch`, persisted ship HP, and fitting heat/damage
/// stay synced. Non-DB external departure mutations (`abort_self_destruct_for_ship`,
/// drone/probe abandonment, and runtime EWAR cleanup) run only after spawn succeeds.
pub async fn relocate_character_in_space_with_pre_spawn<F, T>(
    ctx: &ServerContext,
    mut session: Option<&mut SessionState>,
    req: RelocateInSpaceRequest,
    pre_spawn_hook: F,
) -> Result<(RelocateInSpaceOutcome, T), DomainError>
where
    F: FnOnce() -> T + Send,
{
    if req.dest_sys_id == 0 {
        return Err(DomainError::not_found(
            "SolarSystemNotFound",
            "Destination solar system 0 is invalid",
        ));
    }

    let same_system = req.old_sys_id > 0 && req.old_sys_id == req.dest_sys_id;
    let same_system_in_space = req.was_in_space && same_system && !req.require_take_ball;
    let old_handle = (req.was_in_space && req.old_sys_id > 0)
        .then(|| ctx.systems.get_handle(req.old_sys_id))
        .flatten();

    if same_system && !req.require_take_ball {
        let stopped_mid_warp = if same_system_in_space && req.ship_id > 0 {
            if let Some(ref pre_handle) = old_handle {
                detect_and_stop_warp(pre_handle, req.ship_id, false).await
            } else {
                false
            }
        } else {
            false
        };

        let db_rollback = capture_transition_db_rollback(ctx, &req);
        let updated_ch = ctx
            .db
            .set_character_solar_system(req.char_id, req.dest_sys_id, &ctx.sde)
            .map_err(|e| {
                DomainError::internal(
                    req.db_transition_failed_code,
                    format!("Failed to update character solar system: {e:?}"),
                )
            })?;
        let effective_ship_id = if updated_ch.active_ship_id > 0 {
            updated_ch.active_ship_id
        } else {
            req.ship_id
        };

        let dest_handle =
            match wake_destination_handle(ctx, req.dest_sys_id, &req.destination_wake).await {
                Ok(h) => h,
                Err(err) => {
                    rollback_failed_destination(ctx, &req, Some(&db_rollback), None, None).await;
                    return Err(err);
                }
            };
        let hook_out = pre_spawn_hook();
        let (dest_tick, ship_type_id, persisted_pos) = if effective_ship_id > 0 {
            let needs_space_entry = !same_system_in_space
                || ctx.db.with_snapshot(|snap| {
                    snap.sp6_lifecycle
                        .ship_combat_hp
                        .get(&(-effective_ship_id))
                        .is_some_and(|m| {
                            m.armor_hp < 0.0
                                || (m.armor_hp > 0.0
                                    && (m.armor_hp.round() as u32) != req.dest_sys_id)
                        })
                });
            if !needs_space_entry
                && dest_handle
                    .get_ball_snapshot(effective_ship_id)
                    .await
                    .ok()
                    .flatten()
                    .is_some()
            {
                if !stopped_mid_warp {
                    let _ = dest_handle.force_stop_warp(effective_ship_id);
                }
                if let Some(pos) = req.arrival_position {
                    let _ = dest_handle.set_ball_position(effective_ship_id, pos).await;
                }
                (0, lookup_ship_type_id(ctx, effective_ship_id), req.arrival_position)
            } else {
                // Record space entry before `spawn_arrival_ship_ball` so `-ship_id` clears docked
                // (`-1.0`) / stale-system markers and `record_spawned_ball_checkpoint_baseline`
                // caches the matching `space_entry_epoch` (`T2E-R4-01`).
                let hooks = world_sim_domain_hooks(&ctx.sde);
                ctx.db.with_mut_snapshot(|snap| {
                    hooks.enter_space_in_snap(
                        snap,
                        effective_ship_id,
                        req.dest_sys_id,
                    );
                });
                let spawn_pos = req.arrival_position.unwrap_or(req.fallback_arrival_position);
                let (tick, tid) = match spawn_arrival_ship_ball(
                    ctx,
                    &dest_handle,
                    &req,
                    effective_ship_id,
                    spawn_pos,
                    None,
                )
                .await
                {
                    Ok(v) => v,
                    Err(err) => {
                        rollback_failed_destination(ctx, &req, Some(&db_rollback), None, None)
                            .await;
                        return Err(err);
                    }
                };
                (tick, tid, Some(spawn_pos))
            }
        } else {
            (0, 0, None)
        };

        if effective_ship_id > 0 && req.persist_item_position {
            if let Some(pos) = persisted_pos {
                ctx.db.with_mut_snapshot(|snap| {
                    snap.item_positions
                        .insert(effective_ship_id, [pos.x, pos.y, pos.z]);
                });
            }
        }

        if !req.was_in_space && req.sync_local_chat {
            ctx.sync_character_local_chat(
                req.char_id,
                (req.old_sys_id > 0).then_some(req.old_sys_id),
                req.dest_sys_id,
            );
        }

        finish_session_and_post_hooks(ctx, session.as_deref_mut(), &req, dest_tick);
        return Ok((
            RelocateInSpaceOutcome {
                updated_ch,
                dest_handle,
                dest_tick,
                ship_type_id,
                same_system_in_space,
                stopped_mid_warp,
                arrival_position: persisted_pos,
            },
            hook_out,
        ));
    }

    let mut stopped_mid_warp = false;
    let taken = if req.ship_id > 0 {
        if let Some(ref oh) = old_handle {
            if req.cleanup.stop_and_flush_warp_on_cross_system {
                stopped_mid_warp = detect_and_stop_warp(oh, req.ship_id, true).await;
            }
            let ball = if req.cleanup.deactivate_modules {
                oh.take_ball_preserving_db(req.ship_id).await
            } else {
                oh.take_ball(req.ship_id).await
            };
            if req.require_take_ball && ball.is_none() {
                return Err(DomainError::precondition_failed(
                    req.take_ball_missing_code,
                    format!(
                        "Ship ball {} not found in solar system {}",
                        req.ship_id, req.old_sys_id
                    ),
                ));
            }
            ball
        } else if req.require_take_ball {
            return Err(DomainError::precondition_failed(
                req.take_ball_missing_code,
                format!(
                    "Origin solar system {} has no active actor for ship {}",
                    req.old_sys_id, req.ship_id
                ),
            ));
        } else {
            None
        }
    } else if req.require_take_ball {
        return Err(DomainError::precondition_failed(
            req.take_ball_missing_code,
            "Active ship is required for space transition",
        ));
    } else {
        None
    };

    let mut db_rollback = capture_transition_db_rollback(ctx, &req);
    let updated_ch = match ctx
        .db
        .set_character_solar_system(req.char_id, req.dest_sys_id, &ctx.sde)
    {
        Ok(ch) => ch,
        Err(e) => {
            if let (Some(oh), Some(ball)) = (&old_handle, taken) {
                let _ = oh.restore_ball(ball).await;
            }
            return Err(DomainError::internal(
                req.db_transition_failed_code,
                format!("Failed to transition character to system {}: {e:?}", req.dest_sys_id),
            ));
        }
    };

    let dest_handle =
        match wake_destination_handle(ctx, req.dest_sys_id, &req.destination_wake).await {
            Ok(h) => h,
            Err(err) => {
                rollback_failed_destination(
                    ctx,
                    &req,
                    Some(&db_rollback),
                    old_handle.as_ref(),
                    taken,
                )
                .await;
                return Err(err);
            }
        };

    let effective_ship_id = if updated_ch.active_ship_id > 0 {
        updated_ch.active_ship_id
    } else {
        req.ship_id
    };
    let spawn_pos = req.arrival_position.unwrap_or(req.fallback_arrival_position);

    if effective_ship_id > 0 && req.cleanup.deactivate_modules {
        let deact = ctx.db.with_mut_snapshot(|snap| {
            deactivate_ship_modules_in_snap(snap, effective_ship_id)
        });
        if !deact.active_mods.is_empty() || deact.cleared_overloads {
            ctx.invalidate_ship_fitting_cache_only(effective_ship_id);
        }
        db_rollback.db.prev_active_mods = deact.active_mods;
        db_rollback.db.prev_active_charges = deact.prev_active_charges;
        db_rollback.db.prev_ship_fit_inputs = deact.prev_ship_fit_inputs;
        db_rollback.db.cleared_overloads = deact.cleared_overloads;
        db_rollback.deactivated = true;
    }

    // Record `leave_space_in_snap` (advancing `space_entry_epoch`) and `item_positions` BEFORE
    // `spawn_arrival_ship_ball` so `record_spawned_ball_checkpoint_baseline` caches the new epoch
    // and `build_ship_combat_state` observes `taken.combat_state` (`T2E-R3-01`). All snapshot writes
    // here are rolled back atomically by `rollback_failed_destination` if spawn fails.
    if effective_ship_id > 0 {
        let should_leave_space = match req.cleanup.leave_space_in_snap {
            LeaveSpaceSnapMode::Never => false,
            LeaveSpaceSnapMode::OnlyIfTakenBall => taken.is_some(),
            LeaveSpaceSnapMode::Always => true,
        };
        let persist_pos = req
            .persist_item_position
            .then_some([spawn_pos.x, spawn_pos.y, spawn_pos.z]);
        if should_leave_space || persist_pos.is_some() {
            let cs_for_snap = taken
                .as_ref()
                .and_then(|t| t.combat_state.clone())
                .or_else(|| req.combat_state_preservation.fallback_combat_state().cloned());
            let hooks = world_sim_domain_hooks(&ctx.sde);
            ctx.db.with_mut_snapshot(|snap| {
                if should_leave_space {
                    hooks.leave_space_in_snap(
                        snap,
                        effective_ship_id,
                        cs_for_snap.as_ref(),
                        Some(req.dest_sys_id),
                        persist_pos,
                    );
                } else if let Some(pos) = persist_pos {
                    snap.item_positions.insert(effective_ship_id, pos);
                }
            });
        }
    }

    let hook_out = pre_spawn_hook();

    let (dest_tick, ship_type_id) = if effective_ship_id > 0 {
        match spawn_arrival_ship_ball(
            ctx,
            &dest_handle,
            &req,
            effective_ship_id,
            spawn_pos,
            taken.as_ref(),
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                rollback_failed_destination(
                    ctx,
                    &req,
                    Some(&db_rollback),
                    old_handle.as_ref(),
                    taken,
                )
                .await;
                return Err(err);
            }
        }
    } else {
        (0, 0)
    };

    if effective_ship_id > 0 {
        let hooks = world_sim_domain_hooks(&ctx.sde);
        if req.cleanup.abort_self_destruct && req.was_in_space {
            hooks.abort_self_destruct_for_ship(ctx, effective_ship_id);
        }
        if req.cleanup.abandon_drones && req.was_in_space && req.old_sys_id > 0 {
            hooks.abandon_drones_and_fighters_without_wake_sync(
                ctx,
                req.char_id,
                effective_ship_id,
                req.old_sys_id,
            );
        }
        if db_rollback.deactivated {
            let active_mods = std::mem::take(&mut db_rollback.db.prev_active_mods);
            let deact_touched = !active_mods.is_empty() || db_rollback.db.cleared_overloads;
            hooks.finish_deactivate_ship_modules_effects(
                ctx,
                req.char_id,
                (req.old_sys_id > 0).then_some(req.old_sys_id),
                effective_ship_id,
                active_mods,
                db_rollback.db.cleared_overloads,
                false,
            );
            if deact_touched {
                let _ = ctx.push_fit_projection_for_ship(effective_ship_id);
            }
        }
    }
    drop(taken);

    if req.sync_local_chat && req.old_sys_id > 0 {
        ctx.sync_character_local_chat(req.char_id, Some(req.old_sys_id), req.dest_sys_id);
    }

    if req.push_set_state && effective_ship_id > 0 {
        let _ = dest_handle.push_set_state(effective_ship_id).await;
    }

    finish_session_and_post_hooks(ctx, session.as_deref_mut(), &req, dest_tick);

    Ok((
        RelocateInSpaceOutcome {
            updated_ch,
            dest_handle,
            dest_tick,
            ship_type_id,
            same_system_in_space: false,
            stopped_mid_warp,
            arrival_position: (effective_ship_id > 0).then_some(spawn_pos),
        },
        hook_out,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eve_db::{InventoryFlag, InventoryItemRecord};

    const JITA: u32 = 30_000_142;
    const PERIMETER: u32 = 30_000_144;
    const MAURASI: u32 = 30_000_140;

    fn make_session(cid: i64, corp_id: i64, sys_id: u32) -> SessionState {
        let mut s = SessionState::new(1);
        s.user_id = Some(1);
        s.character_id = Some(cid);
        s.corporation_id = Some(corp_id);
        s.solar_system_id = Some(sys_id);
        s
    }

    fn seed_test_pilot(ctx: &ServerContext, cid: i64, ship_id: i64, sys_id: u32) {
        let mut ch = CharacterRecord::default();
        ch.character_id = cid;
        ch.name = format!("Pilot_{cid}");
        ch.corporation_id = 1_000_167;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        ch.station_id = None;
        ch.structure_id = None;
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.insert(cid, ch);
            let mut ship = InventoryItemRecord::default();
            ship.item_id = ship_id;
            ship.type_id = 587;
            ship.owner_id = cid;
            ship.location_id = i64::from(sys_id);
            snap.items.insert(ship_id, ship);
        });
    }

    #[tokio::test]
    async fn cold_origin_system_stays_cold_and_dest_is_woken() {
        let ctx = ServerContext::new();
        let cid = 90_991_001_i64;
        let ship_id = 91_991_001_i64;
        seed_test_pilot(&ctx, cid, ship_id, MAURASI);
        assert!(ctx.systems.get_handle(MAURASI).is_none());
        assert!(ctx.systems.get_handle(PERIMETER).is_none());

        let mut sess = make_session(cid, 1_000_167, MAURASI);
        let outcome = relocate_character_in_space(
            &ctx,
            Some(&mut sess),
            RelocateInSpaceRequest {
                char_id: cid,
                ship_id,
                old_sys_id: MAURASI,
                old_dock: None,
                dest_sys_id: PERIMETER,
                was_in_space: true,
                arrival_position: Some(DVec3::new(1_000.0, 2_000.0, 3_000.0)),
                fallback_arrival_position: DVec3::new(10_000.0, 0.0, 0.0),
                arrival_velocity: DVec3::ZERO,
                require_take_ball: false,
                take_ball_missing_code: "SystemTransitionFailed",
                db_transition_failed_code: "TeleportFailed",
                destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
        )
        .await
        .expect("cold origin relocation succeeds");

        assert_eq!(outcome.updated_ch.solar_system_id, PERIMETER);
        assert_eq!(sess.solar_system_id, Some(PERIMETER));
        assert!(
            ctx.systems.get_handle(MAURASI).is_none(),
            "cold origin solar system must not be spawned"
        );
        assert!(
            ctx.systems.get_handle(PERIMETER).is_some(),
            "destination solar system must be woken"
        );
        let (_, ball) = outcome
            .dest_handle
            .get_ball_snapshot(ship_id)
            .await
            .expect("dest snapshot")
            .expect("ship spawned at dest");
        assert!((ball.position - DVec3::new(1_000.0, 2_000.0, 3_000.0)).length() < 1e-6);
    }

    #[tokio::test]
    async fn db_failure_restores_taken_ball_to_origin_system() {
        let ctx = ServerContext::new();
        let missing_cid = 90_991_999_i64;
        let ship_id = 91_991_999_i64;
        let origin_handle = ctx
            .systems
            .wake_for_session_arrival_async(JITA, SessionArrivalWakeReason::Undock)
            .await
            .expect("wake jita");
        origin_handle
            .spawn_ball_with_meta(
                Ball {
                    id: ship_id,
                    type_id: 587,
                    position: DVec3::new(500.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 0.5,
                    mass: 1_000_000.0,
                    radius: 50.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                CombatState {
                    shield_hp: 150.0,
                    max_shield_hp: 500.0,
                    armor_hp: 120.0,
                    max_armor_hp: 400.0,
                    structure_hp: 90.0,
                    max_structure_hp: 350.0,
                    capacitor: 45.0,
                    max_capacitor: 200.0,
                    ..CombatState::default()
                },
                ctx.build_ship_slim_meta(missing_cid, 587),
            )
            .await
            .expect("spawn origin ball");

        let mut sess = make_session(missing_cid, 1_000_167, JITA);
        let err = relocate_character_in_space(
            &ctx,
            Some(&mut sess),
            RelocateInSpaceRequest {
                char_id: missing_cid,
                ship_id,
                old_sys_id: JITA,
                old_dock: None,
                dest_sys_id: PERIMETER,
                was_in_space: true,
                arrival_position: Some(DVec3::ZERO),
                fallback_arrival_position: DVec3::ZERO,
                arrival_velocity: DVec3::ZERO,
                require_take_ball: true,
                take_ball_missing_code: "SystemTransitionFailed",
                db_transition_failed_code: "SystemTransitionFailed",
                destination_wake: DestinationWakePolicy::SessionArrival(
                    SessionArrivalWakeReason::Jump,
                ),
                transition_kind: SpaceTransitionKind::JumpSystem,
                transition_reason: "shipcaster",
                combat_state_preservation: CombatStatePreservation::PreserveClamped {
                    fallback: None,
                },
                gate_cloak_invuln: GateCloakInvulnPolicy::standard_jump_cloak(),
                cleanup: LeaveSpaceCleanupPolicy::gameplay_jump(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: true,
                record_solar_system_jump: true,
                bind_beyonce: true,
                push_set_state: true,
            },
        )
        .await
        .expect_err("missing character must fail DB transition and roll back ball");

        assert_eq!(err.code, "SystemTransitionFailed");
        assert!(
            origin_handle
                .get_ball_snapshot(ship_id)
                .await
                .expect("origin snapshot")
                .is_some(),
            "taken ball must be restored to origin system on DB transition failure"
        );
    }

    #[tokio::test]
    async fn destination_wake_failure_rolls_back_db_and_restores_ball() {
        let ctx = ServerContext::new();
        let cid = 90_991_888_i64;
        let ship_id = 91_991_888_i64;
        seed_test_pilot(&ctx, cid, ship_id, JITA);
        let origin_handle = ctx
            .systems
            .wake_for_session_arrival_async(JITA, SessionArrivalWakeReason::Undock)
            .await
            .expect("wake jita");
        origin_handle
            .spawn_ball_with_meta(
                Ball {
                    id: ship_id,
                    type_id: 587,
                    position: DVec3::new(750.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 0.5,
                    mass: 1_000_000.0,
                    radius: 50.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                CombatState {
                    shield_hp: 150.0,
                    max_shield_hp: 500.0,
                    armor_hp: 120.0,
                    max_armor_hp: 400.0,
                    structure_hp: 90.0,
                    max_structure_hp: 350.0,
                    capacitor: 45.0,
                    max_capacitor: 200.0,
                    ..CombatState::default()
                },
                ctx.build_ship_slim_meta(cid, 587),
            )
            .await
            .expect("spawn origin ball");

        let mut sess = make_session(cid, 1_000_167, JITA);
        // Empty GM command string rejects inside `wake_for_gm_command_async` AFTER `take_ball` and
        // DB transition, exercising destination-wake rollback (`P2`).
        let err = relocate_character_in_space(
            &ctx,
            Some(&mut sess),
            RelocateInSpaceRequest {
                char_id: cid,
                ship_id,
                old_sys_id: JITA,
                old_dock: None,
                dest_sys_id: PERIMETER,
                was_in_space: true,
                arrival_position: Some(DVec3::ZERO),
                fallback_arrival_position: DVec3::ZERO,
                arrival_velocity: DVec3::ZERO,
                require_take_ball: true,
                take_ball_missing_code: "SystemTransitionFailed",
                db_transition_failed_code: "SystemTransitionFailed",
                destination_wake: DestinationWakePolicy::GmCommand(String::new()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
        )
        .await
        .expect_err("destination wake failure must return Err and roll back");

        assert_eq!(err.code, "SystemTransitionFailed");
        assert_eq!(sess.solar_system_id, Some(JITA));
        assert!(ctx.systems.get_handle(PERIMETER).is_none());
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.characters[&cid].solar_system_id, JITA);
            assert_eq!(snap.items[&ship_id].location_id, i64::from(JITA));
        });
        let (_, restored) = origin_handle
            .get_ball_snapshot(ship_id)
            .await
            .expect("origin snapshot")
            .expect("taken ball must be restored to origin on wake failure");
        assert!((restored.position - DVec3::new(750.0, 0.0, 0.0)).length() < 1e-6);
    }

    #[tokio::test]
    async fn cross_system_npc_station_and_upwell_structure_rollbacks_restore_system_and_dock() {
        let ctx = ServerContext::new();
        let old_sys = JITA;
        let (orig_const, orig_reg) = ctx
            .sde
            .solar_systems
            .get(&old_sys)
            .map(|s| (s.constellation_id, s.region_id))
            .expect("Jita in SDE");
        let dest_sys = ctx
            .sde
            .solar_systems
            .values()
            .find(|s| s.solar_system_id != old_sys && s.region_id != orig_reg)
            .map(|s| s.solar_system_id)
            .expect("cross-region system in SDE");

        // 1. NPC station wake failure atomically restores solar_system_id, constellation_id,
        //    region_id, station_id, and ship.location_id/flag (`T2E-R2-01`).
        let cid_npc = 90_992_001_i64;
        let ship_npc = 91_992_001_i64;
        let station_id = 60_003_760_i64;
        seed_test_pilot(&ctx, cid_npc, ship_npc, old_sys);
        ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&cid_npc).unwrap();
            ch.constellation_id = orig_const;
            ch.region_id = orig_reg;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            let ship = snap.items.get_mut(&ship_npc).unwrap();
            ship.location_id = station_id;
            ship.flag = InventoryFlag::Hangar;
        });

        let npc_err = relocate_character_in_space(
            &ctx,
            None,
            RelocateInSpaceRequest {
                char_id: cid_npc,
                ship_id: ship_npc,
                old_sys_id: old_sys,
                old_dock: Some((station_id, false)),
                dest_sys_id: dest_sys,
                was_in_space: false,
                arrival_position: Some(DVec3::ZERO),
                fallback_arrival_position: DVec3::ZERO,
                arrival_velocity: DVec3::ZERO,
                require_take_ball: false,
                take_ball_missing_code: "TeleportFailed",
                db_transition_failed_code: "TeleportFailed",
                destination_wake: DestinationWakePolicy::GmCommand(String::new()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "slash_teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
        )
        .await
        .expect_err("empty GM wake command must reject and roll back NPC station");
        assert_eq!(npc_err.code, "SystemTransitionFailed");
        ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&cid_npc];
            assert_eq!(ch.solar_system_id, old_sys);
            assert_eq!(ch.constellation_id, orig_const);
            assert_eq!(ch.region_id, orig_reg);
            assert_eq!(ch.station_id, Some(station_id));
            assert_eq!(ch.structure_id, None);
            assert_eq!(snap.items[&ship_npc].location_id, station_id);
            assert_eq!(snap.items[&ship_npc].flag, InventoryFlag::Hangar);
        });

        // 2. Upwell structure wake failure AND spawn failure must atomically restore
        //    solar_system_id, constellation_id, region_id, structure_id, and Hangar ship (`T2E-R2-01`).
        let cid_st = 90_992_002_i64;
        let ship_st = 91_992_002_i64;
        let struct_id = 1_000_992_002_i64;
        seed_test_pilot(&ctx, cid_st, ship_st, old_sys);
        ctx.db.with_mut_snapshot(|snap| {
            snap.structures.insert(
                struct_id,
                eve_db::UpwellStructureRecord {
                    structure_id: struct_id,
                    type_id: 35_832,
                    owner_corp_id: 1_000_167,
                    solar_system_id: old_sys,
                    name: "Rollback Astrahus".into(),
                    position: [1_000.0, 0.0, 0.0],
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    shield_hp: 1.0,
                    armor_hp: 1.0,
                    hull_hp: 1.0,
                    reinforced_until_unix: 0,
                    last_damage_tick: 0,
                    last_damage_unix: 0,
                    self_destruct_at_unix: None,
                },
            );
            let ch = snap.characters.get_mut(&cid_st).unwrap();
            ch.constellation_id = orig_const;
            ch.region_id = orig_reg;
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
            let ship = snap.items.get_mut(&ship_st).unwrap();
            ship.location_id = struct_id;
            ship.flag = InventoryFlag::Hangar;
        });

        // 2a. Destination wake failure on Upwell structure dock.
        let st_wake_err = relocate_character_in_space(
            &ctx,
            None,
            RelocateInSpaceRequest {
                char_id: cid_st,
                ship_id: ship_st,
                old_sys_id: old_sys,
                old_dock: Some((struct_id, true)),
                dest_sys_id: dest_sys,
                was_in_space: false,
                arrival_position: Some(DVec3::ZERO),
                fallback_arrival_position: DVec3::ZERO,
                arrival_velocity: DVec3::ZERO,
                require_take_ball: false,
                take_ball_missing_code: "TeleportFailed",
                db_transition_failed_code: "TeleportFailed",
                destination_wake: DestinationWakePolicy::GmCommand(String::new()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "slash_teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
        )
        .await
        .expect_err("empty GM wake command must reject and roll back structure dock");
        assert_eq!(st_wake_err.code, "SystemTransitionFailed");
        ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&cid_st];
            assert_eq!(ch.solar_system_id, old_sys);
            assert_eq!(ch.constellation_id, orig_const);
            assert_eq!(ch.region_id, orig_reg);
            assert_eq!(ch.station_id, None);
            assert_eq!(ch.structure_id, Some(struct_id));
            assert_eq!(snap.items[&ship_st].location_id, struct_id);
            assert_eq!(snap.items[&ship_st].flag, InventoryFlag::Hangar);
        });

        // 2b. Destination spawn_ball_with_meta failure on Upwell structure dock.
        let dest_handle = ctx
            .systems
            .wake_for_gm_command_async(dest_sys, "/tr")
            .await
            .expect("wake dest");
        dest_handle
            .panic_next_command_for_test
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let st_spawn_err = relocate_character_in_space(
            &ctx,
            None,
            RelocateInSpaceRequest {
                char_id: cid_st,
                ship_id: ship_st,
                old_sys_id: old_sys,
                old_dock: Some((struct_id, true)),
                dest_sys_id: dest_sys,
                was_in_space: false,
                arrival_position: Some(DVec3::ZERO),
                fallback_arrival_position: DVec3::ZERO,
                arrival_velocity: DVec3::ZERO,
                require_take_ball: false,
                take_ball_missing_code: "TeleportFailed",
                db_transition_failed_code: "TeleportFailed",
                destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "slash_teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
        )
        .await
        .expect_err("spawn_arrival_ship_ball failure must roll back structure dock");
        assert_eq!(st_spawn_err.code, "TeleportFailed");
        ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&cid_st];
            assert_eq!(ch.solar_system_id, old_sys);
            assert_eq!(ch.constellation_id, orig_const);
            assert_eq!(ch.region_id, orig_reg);
            assert_eq!(ch.station_id, None);
            assert_eq!(ch.structure_id, Some(struct_id));
            assert_eq!(snap.items[&ship_st].location_id, struct_id);
            assert_eq!(snap.items[&ship_st].flag, InventoryFlag::Hangar);
        });
    }

    #[tokio::test]
    async fn spawn_arrival_ship_ball_failure_rolls_back_cleanups_modules_damage_and_fit_cache() {
        let ctx = ServerContext::new();
        let cid = 90_993_001_i64;
        let ship_id = 91_993_001_i64;
        let mod_id = 92_993_001_i64;
        let drone_id = 100_993_001_i64;
        let probe_id = 555_993_001_i64;
        let mod_type_id = 440_u32;
        let old_pos = DVec3::new(1_250.0, -50.0, 25.0);
        let old_saved_pos = [old_pos.x, old_pos.y, old_pos.z];
        let old_saved_hp = eve_db::PersistedCombatHp {
            shield_hp: 210.0,
            armor_hp: 190.0,
            hull_hp: 170.0,
        };

        seed_test_pilot(&ctx, cid, ship_id, JITA);
        ctx.db.with_mut_snapshot(|snap| {
            let ship_mut = snap.items.get_mut(&ship_id).unwrap();
            ship_mut
                .dynamic_attributes
                .insert(eve_sde::attr_ids::ARMOR_DAMAGE, 11.0);
            ship_mut
                .dynamic_attributes
                .insert(eve_sde::attr_ids::DAMAGE, 22.0);

            let mut module = InventoryItemRecord::default();
            module.item_id = mod_id;
            module.type_id = mod_type_id;
            module.owner_id = cid;
            module.location_id = ship_id;
            module.flag = InventoryFlag::MedSlot0;
            module.quantity = 1;
            module.singleton = true;
            snap.items.insert(mod_id, module);

            for tid in [587_u32, mod_type_id] {
                for (sk_tid, _) in ctx.sde.required_skills_for_type(tid) {
                    snap.skills.entry(cid).or_default().insert(
                        sk_tid,
                        eve_db::TrainedSkillRecord {
                            type_id: sk_tid,
                            level: 5,
                            skill_points: 256_000.0,
                        },
                    );
                }
            }

            snap.module_online_states.insert(mod_id, true);
            snap.module_active_states.insert(mod_id);
            snap.module_active_charges.insert(mod_id, 185);
            snap.ship_fit_inputs.insert(
                ship_id,
                eve_db::ShipFitInputsRecord {
                    active_stance_type_id: None,
                    last_stance_switch_ms: None,
                    overloaded_modules: std::collections::BTreeSet::from([mod_id]),
                },
            );
            snap.item_positions.insert(ship_id, old_saved_pos);
            snap.sp6_lifecycle
                .ship_combat_hp
                .insert(ship_id, old_saved_hp);
            snap.sp6_lifecycle.ship_combat_hp.insert(
                -ship_id,
                eve_db::PersistedCombatHp {
                    shield_hp: 0.0,
                    armor_hp: f64::from(JITA),
                    hull_hp: 3.0,
                },
            );
        });
        crate::sp6_lifecycle::register_self_destruct_countdown(
            &ctx,
            ship_id,
            cid,
            JITA,
            ctx.now_unix(),
            ctx.now_unix() + 120,
        );

        let mut primed = ctx.fit(cid, ship_id).expect("prime fit");
        primed.rack_heat = [14.0, 0.0, 0.0];
        primed
            .modules
            .get_mut(&mod_id)
            .expect("module fitted")
            .damage_hp = 22.5;
        ctx.ship_fittings.write().unwrap().insert(ship_id, primed);
        assert!(ctx.db.with_snapshot(|s| s.module_active_states.contains(&mod_id)));

        let origin_handle = ctx
            .systems
            .wake_for_session_arrival_async(JITA, SessionArrivalWakeReason::Undock)
            .await
            .expect("wake jita");
        origin_handle
            .spawn_ball_with_meta(
                Ball {
                    id: ship_id,
                    type_id: 587,
                    position: old_pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 0.5,
                    mass: 1_000_000.0,
                    radius: 50.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                CombatState {
                    shield_hp: 150.0,
                    max_shield_hp: 500.0,
                    armor_hp: 120.0,
                    max_armor_hp: 400.0,
                    structure_hp: 90.0,
                    max_structure_hp: 350.0,
                    capacitor: 45.0,
                    max_capacitor: 200.0,
                    ..CombatState::default()
                },
                ctx.build_ship_slim_meta(cid, 587),
            )
            .await
            .expect("spawn ship in origin");

        crate::services::drone_test_helpers::seed_active_drones(
            &ctx,
            [crate::system_actor::DroneSpaceState {
                ball_id: drone_id,
                drone_item_id: drone_id,
                type_id: 2454,
                group_id: 100,
                owner_char_id: cid,
                original_owner_char_id: cid,
                parent_ship_id: ship_id,
                solar_system_id: JITA,
                target_id: None,
                activity_state: 1,
                assist_char_id: None,
                guard_char_id: None,
                is_abandoned: false,
                is_sentry: false,
                bandwidth_used: 5.0,
                max_velocity: 1_500.0,
                optimal_range: 5_000.0,
                damage_vector: eve_destiny::DamageVector::default(),
                shield_repair_amount: 0.0,
                armor_repair_amount: 0.0,
                hull_repair_amount: 0.0,
                web_speed_factor: 1.0,
                neut_amount: 0.0,
                ecm_strength: 0.0,
                tp_sig_bonus_pct: 0.0,
            }],
        );
        crate::probe_test_helpers::seed_probe(
            &ctx,
            crate::router::ActiveScannerProbe {
                probe_id,
                probe_type_id: 30013,
                owner_char_id: cid,
                ship_id,
                launcher_module_id: 555_993_000,
                solar_system_id: JITA,
                position: [0.0; 3],
                destination: [0.0; 3],
                range_step: 2,
                scan_range_m: 1_000_000.0,
                base_sensor_strength: 10.0,
                max_flight_time_s: 300.0,
                launched_at_unix: 1_000,
                state: 1,
                warp_end_ft: None,
            },
        );

        let dest_handle = ctx
            .systems
            .wake_for_session_arrival_async(PERIMETER, SessionArrivalWakeReason::Jump)
            .await
            .expect("wake perimeter");
        dest_handle
            .panic_next_command_for_test
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let mut sess = make_session(cid, 1_000_167, JITA);
        let err = relocate_character_in_space_with_pre_spawn(
            &ctx,
            Some(&mut sess),
            RelocateInSpaceRequest {
                char_id: cid,
                ship_id,
                old_sys_id: JITA,
                old_dock: None,
                dest_sys_id: PERIMETER,
                was_in_space: true,
                arrival_position: Some(DVec3::new(9_000.0, 9_000.0, 0.0)),
                fallback_arrival_position: DVec3::new(9_000.0, 9_000.0, 0.0),
                arrival_velocity: DVec3::ZERO,
                require_take_ball: true,
                take_ball_missing_code: "SystemTransitionFailed",
                db_transition_failed_code: "SystemTransitionFailed",
                destination_wake: DestinationWakePolicy::SessionArrival(
                    SessionArrivalWakeReason::Jump,
                ),
                transition_kind: SpaceTransitionKind::JumpSystem,
                transition_reason: "shipcaster",
                combat_state_preservation: CombatStatePreservation::PreserveClamped {
                    fallback: None,
                },
                gate_cloak_invuln: GateCloakInvulnPolicy::standard_jump_cloak(),
                cleanup: LeaveSpaceCleanupPolicy::gameplay_jump(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: true,
                record_solar_system_jump: true,
                bind_beyonce: true,
                push_set_state: false,
            },
            || {
                ctx.db.with_mut_snapshot(|snap| {
                    snap.items
                        .get_mut(&mod_id)
                        .unwrap()
                        .dynamic_attributes
                        .insert(eve_sde::attr_ids::DAMAGE, 22.5);
                });
                ctx.invalidate_ship_fitting_cache_only(ship_id);
                ctx.update_ship_rack_heat(cid, ship_id, [14.0, 0.0, 0.0], false);
            },
        )
        .await
        .expect_err("spawn_arrival_ship_ball failure must return Err and roll back");

        assert_eq!(err.code, "SystemTransitionFailed");
        assert_eq!(sess.solar_system_id, Some(JITA));
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.characters[&cid].solar_system_id, JITA);
            assert_eq!(snap.items[&ship_id].location_id, i64::from(JITA));
            assert_eq!(
                snap.items[&ship_id]
                    .dynamic_attributes
                    .get(&eve_sde::attr_ids::ARMOR_DAMAGE)
                    .copied(),
                Some(11.0)
            );
            assert_eq!(
                snap.items[&ship_id]
                    .dynamic_attributes
                    .get(&eve_sde::attr_ids::DAMAGE)
                    .copied(),
                Some(22.0)
            );
            assert_eq!(snap.item_positions.get(&ship_id), Some(&old_saved_pos));
            assert_eq!(
                snap.sp6_lifecycle.ship_combat_hp.get(&ship_id).copied(),
                Some(old_saved_hp),
                "ship_combat_hp[ship_id] must roll back on spawn failure (`T2E-R3-01`)"
            );
            let meta = snap
                .sp6_lifecycle
                .ship_combat_hp
                .get(&(-ship_id))
                .expect("ship_combat_hp meta must stay intact");
            assert_eq!(meta.armor_hp.round() as u32, JITA);
            assert_eq!(meta.hull_hp.round() as u64, 3);
            assert!(snap.sp6_lifecycle.self_destructs.contains_key(&ship_id));
            assert!(snap.module_active_states.contains(&mod_id));
            assert_eq!(snap.module_active_charges.get(&mod_id), Some(&185));
            assert!(snap.ship_fit_inputs[&ship_id]
                .overloaded_modules
                .contains(&mod_id));
            assert!(snap.items[&mod_id]
                .dynamic_attributes
                .get(&eve_sde::attr_ids::DAMAGE)
                .is_none());
        });
        assert!(
            !crate::services::drone_test_helpers::active_drone(&ctx, drone_id)
                .unwrap()
                .is_abandoned
        );
        assert_eq!(
            crate::probe_test_helpers::get_probe(&ctx, probe_id)
                .unwrap()
                .state,
            1
        );
        let restored_fit = ctx
            .ship_fittings
            .read()
            .unwrap()
            .get(&ship_id)
            .cloned()
            .expect("cached ship_fittings restored");
        assert_eq!(restored_fit.rack_heat, [14.0, 0.0, 0.0]);
        assert_eq!(
            restored_fit.modules.get(&mod_id).map(|m| m.damage_hp),
            Some(22.5)
        );
        let (_, restored_ball) = origin_handle
            .get_ball_snapshot(ship_id)
            .await
            .unwrap()
            .expect("origin ship ball restored");
        assert!((restored_ball.position - old_pos).length() < 1e-6);
    }

    #[tokio::test]
    async fn cross_system_destroyed_upwell_structure_rollback_places_ship_in_space() {
        let ctx = ServerContext::new();
        let old_sys = JITA;
        let (orig_const, orig_reg) = ctx
            .sde
            .solar_systems
            .get(&old_sys)
            .map(|s| (s.constellation_id, s.region_id))
            .expect("Jita in SDE");
        let cid = 90_994_001_i64;
        let ship_id = 91_994_001_i64;
        let struct_id = 1_000_994_001_i64;
        seed_test_pilot(&ctx, cid, ship_id, old_sys);
        ctx.db.with_mut_snapshot(|snap| {
            snap.structures.insert(
                struct_id,
                eve_db::UpwellStructureRecord {
                    structure_id: struct_id,
                    type_id: 35_832,
                    owner_corp_id: 1_000_167,
                    solar_system_id: old_sys,
                    name: "Doomed Astrahus".into(),
                    position: [1_000.0, 0.0, 0.0],
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    shield_hp: 1.0,
                    armor_hp: 1.0,
                    hull_hp: 1.0,
                    reinforced_until_unix: 0,
                    last_damage_tick: 0,
                    last_damage_unix: 0,
                    self_destruct_at_unix: None,
                },
            );
            let ch = snap.characters.get_mut(&cid).unwrap();
            ch.constellation_id = orig_const;
            ch.region_id = orig_reg;
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
            let ship = snap.items.get_mut(&ship_id).unwrap();
            ship.location_id = struct_id;
            ship.flag = InventoryFlag::Hangar;
        });

        let dest_handle = ctx
            .systems
            .wake_for_gm_command_async(PERIMETER, "/tr")
            .await
            .expect("wake perimeter");
        dest_handle
            .panic_next_command_for_test
            .store(true, std::sync::atomic::Ordering::SeqCst);

        let err = relocate_character_in_space_with_pre_spawn(
            &ctx,
            None,
            RelocateInSpaceRequest {
                char_id: cid,
                ship_id,
                old_sys_id: old_sys,
                old_dock: Some((struct_id, true)),
                dest_sys_id: PERIMETER,
                was_in_space: false,
                arrival_position: Some(DVec3::ZERO),
                fallback_arrival_position: DVec3::ZERO,
                arrival_velocity: DVec3::ZERO,
                require_take_ball: false,
                take_ball_missing_code: "TeleportFailed",
                db_transition_failed_code: "TeleportFailed",
                destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "slash_teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
            || {
                // Concurrently destroy the origin Upwell structure before spawn fails and rolls back.
                ctx.db.with_mut_snapshot(|snap| {
                    snap.structures.get_mut(&struct_id).unwrap().state = "Destroyed".into();
                });
            },
        )
        .await
        .expect_err("spawn failure after structure destruction must fail and roll back");
        assert_eq!(err.code, "TeleportFailed");
        ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&cid];
            assert_eq!(ch.solar_system_id, old_sys);
            assert_eq!(ch.constellation_id, orig_const);
            assert_eq!(ch.region_id, orig_reg);
            assert_eq!(ch.station_id, None);
            assert_eq!(ch.structure_id, None);
            assert_eq!(
                snap.items[&ship_id].location_id,
                i64::from(old_sys),
                "ship must not remain stranded inside destroyed structure (`T2E-R3-02`)"
            );
            assert_eq!(snap.items[&ship_id].flag, InventoryFlag::None);
        });
    }

    #[tokio::test]
    async fn post_relocation_epoch_and_fresh_hp_stay_synced_for_checkpoints_and_positions() {
        let ctx = ServerContext::new();
        let cid = 90_995_001_i64;
        let ship_id = 91_995_001_i64;
        seed_test_pilot(&ctx, cid, ship_id, JITA);
        let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
            crate::sp6_lifecycle::leave_space_in_snap(snap, ship_id, None, Some(JITA), None)
        });

        let origin_handle = ctx
            .systems
            .wake_for_session_arrival_async(JITA, SessionArrivalWakeReason::Undock)
            .await
            .expect("wake jita");
        origin_handle
            .spawn_ball_with_meta(
                Ball {
                    id: ship_id,
                    type_id: 587,
                    position: DVec3::new(200.0, 0.0, 0.0),
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 0.5,
                    mass: 1_000_000.0,
                    radius: 50.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                CombatState {
                    shield_hp: 150.0,
                    max_shield_hp: 500.0,
                    armor_hp: 120.0,
                    max_armor_hp: 400.0,
                    structure_hp: 90.0,
                    max_structure_hp: 350.0,
                    capacitor: 65.0,
                    max_capacitor: 250.0,
                    ..CombatState::default()
                },
                ctx.build_ship_slim_meta(cid, 587),
            )
            .await
            .expect("spawn origin ball");

        let mut sess = make_session(cid, 1_000_167, JITA);
        let outcome = relocate_character_in_space(
            &ctx,
            Some(&mut sess),
            RelocateInSpaceRequest {
                char_id: cid,
                ship_id,
                old_sys_id: JITA,
                old_dock: None,
                dest_sys_id: PERIMETER,
                was_in_space: true,
                arrival_position: Some(DVec3::new(10_000.0, 0.0, 0.0)),
                fallback_arrival_position: DVec3::new(10_000.0, 0.0, 0.0),
                arrival_velocity: DVec3::ZERO,
                require_take_ball: false,
                take_ball_missing_code: "TeleportFailed",
                db_transition_failed_code: "TeleportFailed",
                destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
                transition_kind: SpaceTransitionKind::Teleport,
                transition_reason: "slash_teleport",
                combat_state_preservation: CombatStatePreservation::Fresh,
                gate_cloak_invuln: GateCloakInvulnPolicy::none(),
                cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
                sync_local_chat: true,
                persist_item_position: true,
                record_session_change_timer: false,
                record_solar_system_jump: false,
                bind_beyonce: false,
                push_set_state: false,
            },
        )
        .await
        .expect("relocate across systems");

        assert_eq!(
            crate::sp6_lifecycle::current_ship_space_entry_epoch(&ctx.db, ship_id),
            pre_epoch + 1
        );
        let arrived_cs = outcome
            .dest_handle
            .get_combat_state(ship_id)
            .await
            .unwrap()
            .expect("arrived combat state");
        assert!(
            (arrived_cs.shield_hp - 150.0).abs() < 1e-3
                && (arrived_cs.armor_hp - 120.0).abs() < 1e-3
                && (arrived_cs.capacitor - 65.0).abs() < 1e-3,
            "CombatStatePreservation::Fresh must reflect live taken combat state written by leave_space_in_snap (`T2E-R3-01`)"
        );

        let moved_pos = DVec3::new(42_000.0, -750.0, 325.0);
        assert!(outcome.dest_handle.set_ball_position(ship_id, moved_pos).await);
        outcome
            .dest_handle
            .apply_true_damage(ship_id, 15.0)
            .await
            .expect("apply_true_damage");
        let written = outcome
            .dest_handle
            .flush_condition_checkpoint()
            .await
            .expect("flush_condition_checkpoint");
        assert_eq!(
            written, 1,
            "post-relocation ConditionCheckpoint must commit with synced space_entry_epoch (`T2E-R3-01`)"
        );
        ctx.db.with_snapshot(|snap| {
            let persisted_pos = snap
                .item_positions
                .get(&ship_id)
                .copied()
                .expect("item_positions updated by destination checkpoint");
            assert!((DVec3::from_array(persisted_pos) - moved_pos).length() < 1e-3);
            let hp = snap
                .sp6_lifecycle
                .ship_combat_hp
                .get(&ship_id)
                .expect("ship_combat_hp updated by destination checkpoint");
            assert!((hp.shield_hp - 135.0).abs() < 1e-3);
        });
    }

    fn build_gm_teleport_test_request(
        char_id: i64,
        ship_id: i64,
        old_sys_id: u32,
        old_dock: Option<(i64, bool)>,
        dest_sys_id: u32,
        was_in_space: bool,
        arrival_pos: DVec3,
    ) -> RelocateInSpaceRequest {
        RelocateInSpaceRequest {
            char_id,
            ship_id,
            old_sys_id,
            old_dock,
            dest_sys_id,
            was_in_space,
            arrival_position: Some(arrival_pos),
            fallback_arrival_position: arrival_pos,
            arrival_velocity: DVec3::ZERO,
            require_take_ball: false,
            take_ball_missing_code: "TeleportFailed",
            db_transition_failed_code: "TeleportFailed",
            destination_wake: DestinationWakePolicy::GmCommand("/tr".to_string()),
            transition_kind: SpaceTransitionKind::Teleport,
            transition_reason: "slash_teleport",
            combat_state_preservation: CombatStatePreservation::Fresh,
            gate_cloak_invuln: GateCloakInvulnPolicy::none(),
            cleanup: LeaveSpaceCleanupPolicy::gm_teleport(),
            sync_local_chat: true,
            persist_item_position: true,
            record_session_change_timer: false,
            record_solar_system_jump: false,
            bind_beyonce: false,
            push_set_state: false,
        }
    }

    async fn assert_dest_checkpoint_persists_after_gm_teleport(
        ctx: &ServerContext,
        dest_handle: &SystemHandle,
        ship_id: i64,
        dest_sys_id: u32,
        expected_epoch: u64,
    ) {
        assert_eq!(
            crate::sp6_lifecycle::current_ship_space_entry_epoch(&ctx.db, ship_id),
            expected_epoch,
            "destination space_entry_epoch must advance synchronously (`T2E-R4-01`)"
        );
        ctx.db.with_snapshot(|snap| {
            let meta = snap
                .sp6_lifecycle
                .ship_combat_hp
                .get(&(-ship_id))
                .expect("ship meta combat hp entry");
            assert_eq!(
                meta.armor_hp, dest_sys_id as f64,
                "ship meta armor_hp must record destination solar system (`T2E-R4-01`)"
            );
        });
        let arrived_cs = dest_handle
            .get_combat_state(ship_id)
            .await
            .unwrap()
            .expect("arrived combat state");
        assert!(
            arrived_cs.shield_hp >= 20.0,
            "expected positive starting shield_hp, got {}",
            arrived_cs.shield_hp
        );
        let moved_pos = DVec3::new(33_000.0, -500.0, 250.0);
        assert!(dest_handle.set_ball_position(ship_id, moved_pos).await);
        dest_handle
            .apply_true_damage(ship_id, 15.0)
            .await
            .expect("apply_true_damage");
        let written = dest_handle
            .flush_condition_checkpoint()
            .await
            .expect("flush_condition_checkpoint");
        assert_eq!(
            written, 1,
            "post-relocation ConditionCheckpoint must not be dropped as stale (`T2E-R4-01`)"
        );
        ctx.db.with_snapshot(|snap| {
            let persisted_pos = snap
                .item_positions
                .get(&ship_id)
                .copied()
                .expect("item_positions updated by destination checkpoint");
            assert!((DVec3::from_array(persisted_pos) - moved_pos).length() < 1e-3);
            let hp = snap
                .sp6_lifecycle
                .ship_combat_hp
                .get(&ship_id)
                .expect("ship_combat_hp updated by destination checkpoint");
            assert!(
                (hp.shield_hp - (arrived_cs.shield_hp - 15.0)).abs() < 1e-3,
                "expected persisted shield_hp {}, got {}",
                arrived_cs.shield_hp - 15.0,
                hp.shield_hp
            );
        });
    }

    #[tokio::test]
    async fn docked_cross_system_gm_teleport_clears_dock_marker_and_persists_dest_checkpoints() {
        let ctx = ServerContext::new();
        let cid = 90_996_001_i64;
        let ship_id = 91_996_001_i64;
        let station_id = 60_003_760_i64;
        seed_test_pilot(&ctx, cid, ship_id, JITA);
        let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&cid).unwrap();
            ch.station_id = Some(station_id);
            let ship = snap.items.get_mut(&ship_id).unwrap();
            ship.location_id = station_id;
            ship.flag = InventoryFlag::Hangar;
            crate::sp6_lifecycle::leave_space_in_snap(snap, ship_id, None, None, None)
        });
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.sp6_lifecycle.ship_combat_hp[&(-ship_id)].armor_hp, -1.0);
        });

        let mut sess = make_session(cid, 1_000_167, JITA);
        let req = build_gm_teleport_test_request(
            cid,
            ship_id,
            JITA,
            Some((station_id, false)),
            PERIMETER,
            false,
            DVec3::new(12_000.0, 0.0, 0.0),
        );
        let outcome = relocate_character_in_space(&ctx, Some(&mut sess), req)
            .await
            .expect("docked cross-system /tr succeeds");
        assert!(ctx.systems.get_handle(JITA).is_none());
        assert_dest_checkpoint_persists_after_gm_teleport(
            &ctx,
            &outcome.dest_handle,
            ship_id,
            PERIMETER,
            pre_epoch + 1,
        )
        .await;
    }

    #[tokio::test]
    async fn docked_same_system_gm_teleport_clears_dock_marker_and_persists_dest_checkpoints() {
        let ctx = ServerContext::new();
        let cid = 90_996_002_i64;
        let ship_id = 91_996_002_i64;
        let station_id = 60_003_760_i64;
        seed_test_pilot(&ctx, cid, ship_id, JITA);
        let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
            let ch = snap.characters.get_mut(&cid).unwrap();
            ch.station_id = Some(station_id);
            let ship = snap.items.get_mut(&ship_id).unwrap();
            ship.location_id = station_id;
            ship.flag = InventoryFlag::Hangar;
            crate::sp6_lifecycle::leave_space_in_snap(snap, ship_id, None, None, None)
        });
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.sp6_lifecycle.ship_combat_hp[&(-ship_id)].armor_hp, -1.0);
        });

        let mut sess = make_session(cid, 1_000_167, JITA);
        let req = build_gm_teleport_test_request(
            cid,
            ship_id,
            JITA,
            Some((station_id, false)),
            JITA,
            false,
            DVec3::new(15_000.0, 500.0, -200.0),
        );
        let outcome = relocate_character_in_space(&ctx, Some(&mut sess), req)
            .await
            .expect("docked same-system /tr succeeds");
        assert_dest_checkpoint_persists_after_gm_teleport(
            &ctx,
            &outcome.dest_handle,
            ship_id,
            JITA,
            pre_epoch + 1,
        )
        .await;
    }

    #[tokio::test]
    async fn cold_origin_in_space_gm_teleport_updates_dest_system_epoch_and_persists_checkpoints() {
        let ctx = ServerContext::new();
        let cid = 90_996_003_i64;
        let ship_id = 91_996_003_i64;
        seed_test_pilot(&ctx, cid, ship_id, MAURASI);
        let pre_epoch = ctx.db.with_mut_snapshot(|snap| {
            crate::sp6_lifecycle::leave_space_in_snap(snap, ship_id, None, Some(MAURASI), None)
        });
        assert!(ctx.systems.get_handle(MAURASI).is_none());

        let mut sess = make_session(cid, 1_000_167, MAURASI);
        let req = build_gm_teleport_test_request(
            cid,
            ship_id,
            MAURASI,
            None,
            PERIMETER,
            true,
            DVec3::new(8_000.0, 1_000.0, 0.0),
        );
        let outcome = relocate_character_in_space(&ctx, Some(&mut sess), req)
            .await
            .expect("cold-origin in-space /tr succeeds");
        assert!(
            ctx.systems.get_handle(MAURASI).is_none(),
            "cold origin solar system must stay unspawned (`#1542`)"
        );
        assert_dest_checkpoint_persists_after_gm_teleport(
            &ctx,
            &outcome.dest_handle,
            ship_id,
            PERIMETER,
            pre_epoch + 1,
        )
        .await;
    }
}
