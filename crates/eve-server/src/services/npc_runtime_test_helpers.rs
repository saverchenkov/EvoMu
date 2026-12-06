//! Canonical test-only façade over ephemeral combat, container-lifetime, self-destruct,
//! and GM soak/deadwarp runtime state (`#1541` Track E2a).
//!
//! Compiled under `#[cfg(any(test, feature = "testkit"))]` so both unit tests (`--lib`) and
//! integration tests (`--test it`) access per-entity ephemeral state via value-based helpers
//! without touching `SystemNpcRuntime` directly, allowing Track N2 to re-point this single
//! module to `SystemActor` / `SystemRegistry`.

#![forbid(unsafe_code)]

use crate::router::service_runtime_state::SelfDestructCountdown;
use crate::router::ServerContext;
use crate::system_actor::actor_state_types::{GmDeadwarpState, GmLogiSoakState};
use crate::system_actor::npc_tactical_state_types::SentryAggressionState;
use eve_db::durable_domain_types::{
    PersistedAssistLogEntry as AssistLogEntry,
    PersistedContainerLifetimeEntry as ContainerLifetimeEntry,
};

/// Replaces the recorded aggression assist log entries for `ship_id`.
pub fn seed_assist_log(ctx: &ServerContext, ship_id: i64, entries: Vec<AssistLogEntry>) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .aggression_assist_log
            .insert(ship_id, entries);
    });
}

/// Appends a single aggression assist log entry for `ship_id`.
pub fn push_assist_log(ctx: &ServerContext, ship_id: i64, entry: AssistLogEntry) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .aggression_assist_log
            .entry(ship_id)
            .or_default()
            .push(entry);
    });
}

/// Returns a cloned snapshot of aggression assist log entries recorded for `ship_id`.
pub fn assist_log_for_ship(ctx: &ServerContext, ship_id: i64) -> Vec<AssistLogEntry> {
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .aggression_assist_log
            .get(&ship_id)
            .cloned()
            .unwrap_or_default()
    })
}

/// Inserts or replaces the container lifetime tracking record for `item_id`.
pub fn seed_container_lifetime(
    ctx: &ServerContext,
    item_id: i64,
    entry: ContainerLifetimeEntry,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .container_lifetimes
            .insert(item_id, entry);
    });
}

/// Returns a cloned snapshot of the container lifetime record for `item_id`, if present.
pub fn get_container_lifetime(
    ctx: &ServerContext,
    item_id: i64,
) -> Option<ContainerLifetimeEntry> {
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .container_lifetimes
            .get(&item_id)
            .cloned()
    })
}

/// Returns `true` if a container lifetime record is currently tracked for `item_id`.
pub fn contains_container_lifetime(ctx: &ServerContext, item_id: i64) -> bool {
    ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .container_lifetimes
            .contains_key(&item_id)
    })
}

/// Removes and returns the container lifetime record for `item_id`, if present.
pub fn remove_container_lifetime(
    ctx: &ServerContext,
    item_id: i64,
) -> Option<ContainerLifetimeEntry> {
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .container_lifetimes
            .remove(&item_id)
    })
}

/// Inserts or replaces the active self-destruct countdown for `ship_id`.
pub fn seed_self_destruct(ctx: &ServerContext, ship_id: i64, cd: SelfDestructCountdown) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.sp6_lifecycle.as_inner_mut().self_destructs.insert(
            ship_id,
            eve_db::SelfDestructPersistedEntry {
                ship_id: cd.ship_id,
                char_id: cd.char_id,
                solar_system_id: cd.solar_system_id,
                started_unix: cd.started_unix,
                detonate_at_unix: cd.detonate_at_unix,
                sim_remaining_secs: None,
            },
        );
    });
}

/// Returns a cloned snapshot of the active self-destruct countdown for `ship_id`, if present.
pub fn get_self_destruct(ctx: &ServerContext, ship_id: i64) -> Option<SelfDestructCountdown> {
    ctx.db.with_snapshot(|snap| {
        snap.sp6_lifecycle
            .self_destructs
            .get(&ship_id)
            .map(|e| SelfDestructCountdown {
                ship_id: e.ship_id,
                char_id: e.char_id,
                solar_system_id: e.solar_system_id,
                started_unix: e.started_unix,
                detonate_at_unix: e.detonate_at_unix,
            })
    })
}

/// Mutates the active self-destruct countdown for `ship_id` in place if present,
/// returning `true` when an entry existed and `f` ran.
pub fn mutate_self_destruct(
    ctx: &ServerContext,
    ship_id: i64,
    f: impl FnOnce(&mut SelfDestructCountdown),
) -> bool {
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(entry) = snap.sp6_lifecycle.as_inner_mut().self_destructs.get_mut(&ship_id) {
            let mut cd = SelfDestructCountdown {
                ship_id: entry.ship_id,
                char_id: entry.char_id,
                solar_system_id: entry.solar_system_id,
                started_unix: entry.started_unix,
                detonate_at_unix: entry.detonate_at_unix,
            };
            f(&mut cd);
            *entry = eve_db::SelfDestructPersistedEntry {
                ship_id: cd.ship_id,
                char_id: cd.char_id,
                solar_system_id: cd.solar_system_id,
                started_unix: cd.started_unix,
                detonate_at_unix: cd.detonate_at_unix,
                sim_remaining_secs: entry.sim_remaining_secs,
            };
            true
        } else {
            false
        }
    })
}

/// Returns `true` if `ship_id` currently has an active self-destruct countdown.
pub fn contains_self_destruct(ctx: &ServerContext, ship_id: i64) -> bool {
    ctx.db
        .with_snapshot(|snap| snap.sp6_lifecycle.self_destructs.contains_key(&ship_id))
}

/// Returns the total number of active self-destruct countdowns currently tracked.
pub fn self_destruct_count(ctx: &ServerContext) -> usize {
    ctx.db
        .with_snapshot(|snap| snap.sp6_lifecycle.self_destructs.len())
}

/// Inserts or replaces the `/soak logi` state for live solar system `sys_id`.
/// Panics without spawning if `sys_id` has no live system actor.
pub fn seed_gm_logi_soak(ctx: &ServerContext, sys_id: u32, mut state: GmLogiSoakState) {
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        panic!("seed_gm_logi_soak: solar system {sys_id} actor is not live");
    };
    handle
        .try_test_with_actor_state_mut(move |st| {
            if state.soak_id == 0 {
                state.soak_id = st.allocate_gm_logi_soak_id();
            }
            st.gm_logi_soak = Some(state);
        })
        .unwrap_or_else(|| panic!("seed_gm_logi_soak: solar system {sys_id} actor stopped"));
}

/// Returns a cloned snapshot of the `/soak logi` state for `sys_id`, if present on a live actor.
pub fn get_gm_logi_soak(ctx: &ServerContext, sys_id: u32) -> Option<GmLogiSoakState> {
    ctx.systems
        .get_handle(sys_id)
        .and_then(|handle| handle.try_test_with_actor_state(|st| st.gm_logi_soak.clone()))
        .flatten()
}

/// Inserts or replaces the `/deadwarp` state for `ship_id` on its live owning system actor.
/// Panics without spawning if `state.solar_system_id` has no live system actor.
pub fn seed_gm_deadwarp(ctx: &ServerContext, ship_id: i64, mut state: GmDeadwarpState) {
    let sys_id = state.solar_system_id;
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        panic!("seed_gm_deadwarp: solar system {sys_id} actor is not live");
    };
    handle
        .try_test_with_actor_state_mut(move |st| {
            if state.deadwarp_id == 0 {
                state.deadwarp_id = st.allocate_gm_deadwarp_id();
            }
            st.gm_deadwarps.insert(ship_id, state);
        })
        .unwrap_or_else(|| panic!("seed_gm_deadwarp: solar system {sys_id} actor stopped"));
}

/// Returns a cloned snapshot of the `/deadwarp` state for `ship_id` across live systems, if present.
pub fn get_gm_deadwarp(ctx: &ServerContext, ship_id: i64) -> Option<GmDeadwarpState> {
    for (_sys_id, handle) in ctx.systems.active_system_handles() {
        if let Some(Some(dw)) =
            handle.try_test_with_actor_state(move |st| st.gm_deadwarps.get(&ship_id).cloned())
        {
            return Some(dw);
        }
    }
    None
}

/// Inserts or replaces the sentry gun aggression state for `ship_id` on live `sys_id`.
/// Panics without spawning if `sys_id` has no live system actor.
pub fn seed_sentry_gun_aggression(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    state: SentryAggressionState,
) {
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        panic!("seed_sentry_gun_aggression: solar system {sys_id} actor is not live");
    };
    handle
        .try_test_with_actor_state_mut(move |st| {
            st.sentry_gun_aggression.insert(ship_id, state);
        })
        .unwrap_or_else(|| {
            panic!("seed_sentry_gun_aggression: solar system {sys_id} actor stopped")
        });
}

/// Returns a cloned snapshot of sentry gun aggression for `(sys_id, ship_id)`, if present on a live actor.
pub fn get_sentry_gun_aggression(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
) -> Option<SentryAggressionState> {
    ctx.systems
        .get_handle(sys_id)
        .and_then(|handle| {
            handle.try_test_with_actor_state(move |st| {
                st.sentry_gun_aggression.get(&ship_id).cloned()
            })
        })
        .flatten()
}

/// Mutates sentry gun aggression for `(sys_id, ship_id)` in place on a live actor if present,
/// returning `true` when the actor was live, the entry existed, and `f` ran.
pub fn mutate_sentry_gun_aggression(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    f: impl FnOnce(&mut SentryAggressionState) + Send + 'static,
) -> bool {
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return false;
    };
    handle
        .try_test_with_actor_state_mut(move |st| {
            if let Some(entry) = st.sentry_gun_aggression.get_mut(&ship_id) {
                f(entry);
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
}

/// Returns total active sentry gun aggression entries across all live system actors.
pub fn sentry_gun_aggression_count(ctx: &ServerContext) -> usize {
    ctx.systems
        .active_system_handles()
        .into_iter()
        .map(|(_sys_id, handle)| {
            handle
                .try_test_with_actor_state(|st| st.sentry_gun_aggression.len())
                .unwrap_or(0)
        })
        .sum()
}
