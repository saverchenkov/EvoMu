//! Runtime-layer social hook table and SP6 disconnect query (`#1681`).
//!
//! Keeps `router/dispatch.rs` (`runtime`) and `sp6_lifecycle/cluster_tick_downtime.rs`
//! (`world-sim`) free of upward `-> social` and `-> world-sim` edges while preserving
//! full social-service semantics via [`DispatchSocialHooks`] registered on each
//! [`WorldRepository`] during `ServerContext` social hydration.

#![forbid(unsafe_code)]

use std::sync::{Arc, OnceLock};

use eve_db::WorldRepository;
use eve_machonet::SessionState;

use crate::router::ServerContext;

const DISPATCH_SOCIAL_HOOKS_SLOT_KEY: &str = "router_dispatch_social_hooks";

/// Service-registered callbacks invoked by `router/dispatch` (`runtime`) and
/// `sp6_lifecycle/cluster_tick_downtime` (`world-sim`) without upward `-> social` edges.
#[derive(Clone, Copy)]
pub struct DispatchSocialHooks {
    pub execute_pending_auto_kicks_for_docked_char: fn(&ServerContext, &mut SessionState, i64),
    pub execute_pending_auto_kicks_on_downtime: fn(&ServerContext) -> usize,
    pub sync_session_fleet: fn(&ServerContext, &mut SessionState, i64),
}

#[derive(Default)]
struct DispatchSocialHooksSlot {
    hooks: OnceLock<DispatchSocialHooks>,
}

/// Registers the social-layer dispatch callbacks for `db` (idempotent per repository).
pub fn register_dispatch_social_hooks(db: &WorldRepository, hooks: DispatchSocialHooks) {
    let slot = db.get_or_init_transient_runtime_slot(
        DISPATCH_SOCIAL_HOOKS_SLOT_KEY,
        DispatchSocialHooksSlot::default,
    );
    let _ = slot.hooks.set(hooks);
}

fn load_hooks(db: &WorldRepository) -> Option<DispatchSocialHooks> {
    let slot = db
        .get_transient_runtime_slot::<DispatchSocialHooksSlot>(DISPATCH_SOCIAL_HOOKS_SLOT_KEY)??;
    slot.hooks.get().copied()
}

/// Executes any pending corporation auto-kick for `char_id` when they dock (`#1681`).
pub(crate) fn execute_pending_auto_kicks_for_docked_char(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
) {
    if let Some(hooks) = load_hooks(&ctx.db) {
        (hooks.execute_pending_auto_kicks_for_docked_char)(ctx, session, char_id);
    } else {
        tracing::warn!(
            char_id,
            "dispatch social hooks not registered for execute_pending_auto_kicks_for_docked_char"
        );
    }
}

/// Executes all queued corporation `pending_auto_kicks` at daily downtime (`#1681`).
pub(crate) fn execute_pending_auto_kicks_on_downtime(ctx: &ServerContext) -> usize {
    if let Some(hooks) = load_hooks(&ctx.db) {
        (hooks.execute_pending_auto_kicks_on_downtime)(ctx)
    } else {
        tracing::warn!("dispatch social hooks not registered for execute_pending_auto_kicks_on_downtime");
        0
    }
}

/// Synchronizes `session.fleet_id` before each RPC dispatch (`#1681`).
pub(crate) fn sync_session_fleet(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
) {
    if let Some(hooks) = load_hooks(&ctx.db) {
        (hooks.sync_session_fleet)(ctx, session, char_id);
    } else {
        tracing::warn!(
            char_id,
            "dispatch social hooks not registered for sync_session_fleet"
        );
    }
}

/// Returns `true` if `char_id` already has a persisted in-space `DisconnectedShipEntry` (`#851` / `B13`).
pub fn has_active_disconnected_ship(db: &Arc<WorldRepository>, char_id: i64) -> bool {
    db.with_snapshot(|snap| snap.sp6_lifecycle.disconnected_ships.contains_key(&char_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use eve_db::{CorporationRecord, DisconnectedShipEntry};

    #[test]
    fn has_active_disconnected_ship_reads_sp6_state() {
        let db = Arc::new(WorldRepository::with_demo_seed());
        let char_id = 90_000_001;
        assert!(!has_active_disconnected_ship(&db, char_id));

        db.with_mut_snapshot(|snap| {
            snap.sp6_lifecycle.as_inner_mut().disconnected_ships.insert(
                char_id,
                DisconnectedShipEntry {
                    char_id,
                    ship_id: 100_000_001,
                    ship_type_id: 606,
                    solar_system_id: 30_000_142,
                    disconnected_at_unix: 1_800_000_000,
                    remove_at_unix: 1_800_000_060,
                    emergency_warp_dest: None,
                    last_position: [0.0, 0.0, 0.0],
                    last_velocity: [0.0, 0.0, 0.0],
                    removed_from_space: false,
                    pre_warp_position: None,
                },
            );
        });
        assert!(has_active_disconnected_ship(&db, char_id));
        assert!(!has_active_disconnected_ship(&db, 90_000_002));
    }

    #[test]
    fn dispatch_social_hooks_registered_on_server_context_execute_kicks_and_fleet_sync() {
        let ctx = ServerContext::with_repository(Arc::new(WorldRepository::with_demo_seed()));
        let corp_id = 98_099_111_i64;
        let docked_char = 90_000_001_i64;
        let downtime_char = 90_000_002_i64;
        let now = ctx.now_unix();

        ctx.db.with_mut_snapshot(|snap| {
            let mut corp = CorporationRecord::new(corp_id, "AutoKick Hook Corp", "AKHK", docked_char);
            corp.members.insert(docked_char);
            corp.members.insert(downtime_char);
            corp.hq_station_id = Some(60_003_760);
            snap.corporations.insert(corp_id, corp);
            for cid in [docked_char, downtime_char] {
                if let Some(ch) = snap.characters.get_mut(&cid) {
                    ch.corporation_id = corp_id;
                    ch.station_id = Some(60_003_760);
                    ch.structure_id = None;
                }
            }
            let gov = snap.corp_governance.entry(corp_id).or_default();
            gov.pending_auto_kicks.insert(docked_char, now);
            gov.pending_auto_kicks.insert(downtime_char, now);
        });

        let mut sess = SessionState::new(77_001);
        sess.user_id = Some(1);
        sess.character_id = Some(docked_char);
        sess.corporation_id = Some(corp_id);
        sess.station_id = Some(60_003_760);
        sess.solar_system_id = Some(30_000_142);

        // 1. Docked auto-kick executes through router hook without direct -> social ref.
        execute_pending_auto_kicks_for_docked_char(&ctx, &mut sess, docked_char);
        assert_ne!(sess.corporation_id, Some(corp_id));
        ctx.db.with_snapshot(|snap| {
            assert!(!snap
                .corporations
                .get(&corp_id)
                .unwrap()
                .members
                .contains(&docked_char));
            assert!(snap
                .corp_governance
                .get(&corp_id)
                .unwrap()
                .pending_auto_kicks
                .contains_key(&downtime_char));
        });

        // 2. Downtime auto-kick executes remaining queued member.
        let dt_kicked = execute_pending_auto_kicks_on_downtime(&ctx);
        assert_eq!(dt_kicked, 1);
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.corporations.contains_key(&corp_id));
            assert_ne!(snap.characters[&downtime_char].corporation_id, corp_id);
        });

        // 3. Stale session fleet_id is cleared by sync_session_fleet hook.
        sess.fleet_id = Some(99_888_777);
        sync_session_fleet(&ctx, &mut sess, docked_char);
        assert_eq!(sess.fleet_id, None);
    }
}
