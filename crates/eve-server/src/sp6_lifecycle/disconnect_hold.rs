//! Disconnect emergency-warp gating, active module/cyno hold timers, and ship removal cleanup (`#498`).

#![forbid(unsafe_code)]

use super::{with_mut_sp6_state, with_sp6_state, DisconnectedShipEntry, NPC_TIMER_SECS};
use crate::router::ServerContext;
use crate::system_actor::SystemHandle;

/// Returns `true` if `ship_id` has active navigation-locking effects or immobilizing modules
/// that must block emergency warp on ungraceful disconnect (`#498`).
#[cfg(test)]
pub(super) fn is_disconnect_emergency_warp_blocked(
    ctx: &ServerContext,
    sys_handle: &SystemHandle,
    ship_id: i64,
) -> bool {
    is_disconnect_emergency_warp_blocked_opt(ctx, Some(sys_handle), ship_id)
}

pub(super) fn is_disconnect_emergency_warp_blocked_opt(
    ctx: &ServerContext,
    sys_handle: Option<&SystemHandle>,
    ship_id: i64,
) -> bool {
    if crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "emergency warp")
        .is_err()
        || crate::services::tactical_modules::is_clone_vat_bay_active_required(ctx, ship_id)
        || crate::services::space_navigation_advanced::check_immobilizing_module_active(
            ctx, ship_id, "warp",
        )
        .is_err()
    {
        return true;
    }
    sys_handle.is_some_and(|h| h.view().has_immobilize_or_no_assist_module(ship_id))
}

/// Returns `true` if `ship_id` has any non-standard active link, cyno, bridge, or immobilizer
/// that counts as active combat/tactical engagement at disconnect.
pub(super) fn has_tactical_engagement_on_disconnect(ctx: &ServerContext, ship_id: i64) -> bool {
    crate::services::tactical_modules::check_ship_navigation_lock(ctx, ship_id, "disconnect")
        .is_err()
        || crate::services::tactical_modules::is_clone_vat_bay_active_required(ctx, ship_id)
        || crate::services::space_navigation_advanced::check_immobilizing_module_active(
            ctx, ship_id, "warp",
        )
        .is_err()
}

/// Computes the minimum Unix timestamp until which `ship_id` must remain in space while
/// active module cycles, cyno beacons/bridges, or navigation locks remain active (`#498`).
pub(super) fn compute_disconnect_hold_until_unix(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    now_unix: u64,
) -> u64 {
    let cyno_exp =
        crate::services::inventory_fitting::fitting_cyno_portal::ship_cyno_activity_expiry_unix(
            ctx, ship_id,
        );
    let nav_exp =
        crate::services::tactical_modules::ship_navigation_lock_expiry_unix(ctx, ship_id);
    let cycle_exp = ctx
        .systems
        .max_active_module_cycle_expiry_unix_sync(sys_id, ship_id, cyno_exp, now_unix);
    let immobilize_hold = if crate::services::tactical_modules::is_clone_vat_bay_active_at(
        ctx, ship_id, now_unix,
    ) || crate::services::space_navigation_advanced::check_immobilizing_module_active(
        ctx, ship_id, "warp",
    )
    .is_err()
    {
        now_unix.saturating_add(NPC_TIMER_SECS)
    } else {
        0
    };
    cyno_exp.max(nav_exp).max(cycle_exp).max(immobilize_hold)
}

/// Extends active disconnect timers for any ship still under an active cycle, cyno beacon,
/// or navigation lock, and returns the disconnected ships whose hold timer has now expired.
pub(super) fn collect_expired_disconnected_ships_filtered(
    ctx: &ServerContext,
    now_unix: u64,
    only_non_warping: bool,
) -> Vec<DisconnectedShipEntry> {
    let active: Vec<DisconnectedShipEntry> = with_sp6_state(&ctx.db, |st| {
        st.disconnected_ships
            .values()
            .filter(|d| {
                !d.removed_from_space && (!only_non_warping || d.emergency_warp_dest.is_none())
            })
            .cloned()
            .collect()
    });
    let mut extensions: Vec<(i64, u32, i64, u64, u64)> = Vec::new();
    let mut expired: Vec<DisconnectedShipEntry> = Vec::new();
    for mut disc in active {
        let hold_until =
            compute_disconnect_hold_until_unix(ctx, disc.solar_system_id, disc.ship_id, now_unix);
        let eff_remove = disc.remove_at_unix.max(hold_until);
        if eff_remove > disc.remove_at_unix {
            extensions.push((
                disc.char_id,
                disc.solar_system_id,
                disc.ship_id,
                disc.disconnected_at_unix,
                eff_remove,
            ));
            disc.remove_at_unix = eff_remove;
        }
        if now_unix >= eff_remove {
            expired.push(disc);
        }
    }
    if !extensions.is_empty() {
        with_mut_sp6_state(&ctx.db, |st| {
            for (cid, sys_id, sid, disconnected_at, eff_remove) in extensions {
                if let Some(d) = st.disconnected_ships.get_mut(&cid) {
                    if d.solar_system_id == sys_id
                        && d.ship_id == sid
                        && d.disconnected_at_unix == disconnected_at
                    {
                        d.remove_at_unix = d.remove_at_unix.max(eff_remove);
                    }
                }
            }
        });
    }
    expired
}

pub(super) fn collect_expired_disconnected_ships(
    ctx: &ServerContext,
    now_unix: u64,
) -> Vec<DisconnectedShipEntry> {
    collect_expired_disconnected_ships_filtered(ctx, now_unix, false)
}

/// Deactivates active ship modules and clears any cyno beacons or jump bridges when `ship_id`
/// leaves space on logoff completion.
pub(super) fn cleanup_ship_modules_and_cyno_on_despawn(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
) {
    crate::services::space_destiny::space_warp_jump::deactivate_ship_modules_on_leave_space(
        ctx, char_id, ship_id,
    );
    crate::services::inventory_fitting::fitting_cyno_portal::on_cyno_ship_destroyed(ctx, ship_id);
}

/// Returns `true` if a `disconnected_ships` record for `cid` is still backed by an offline
/// pilot undocked in the recorded solar system aboard `disc.ship_id` (`RT-95`).
///
/// `prelogoff_session` carries the `(session_id, connected_at_unix)` snapshot recorded at
/// `build_disconnected_ship_entry_sync` time while a disconnecting session lock is still held
/// prior to router teardown (`account_services` / pre-release RPC paths).
/// `reconnecting_session` carries the `session_id` of a `SelectCharacterID` reconnect currently in
/// flight so `reconnect_character_in_space_sync`'s internal `on_advance_secs(0)` does not prune a
/// hold whose return-warp state it is about to consume.
#[allow(clippy::too_many_arguments)]
pub(super) fn is_disconnected_ship_valid(
    has_ship_item: bool,
    char_rec: Option<&eve_db::CharacterRecord>,
    sessions: &std::collections::HashMap<u64, eve_db::OnlineSessionRecord>,
    online_check: Option<&ServerContext>,
    prelogoff_session: Option<(u64, u64)>,
    reconnecting_session: Option<u64>,
    reconnect_hold_ctx: Option<&ServerContext>,
    cid: i64,
    disc: &DisconnectedShipEntry,
) -> bool {
    let pilot_ok = |c: &eve_db::CharacterRecord| {
        let runtime_os = online_check
            .and_then(|ctx| ctx.db.get_online_session(c.user_id))
            .filter(|os| os.character_id == Some(cid));
        let snap_os = sessions
            .get(&c.user_id)
            .filter(|os| os.character_id == Some(cid));
        // Read `reconnect_hold_session(cid)` AFTER observing `online_sessions`/`snap.sessions`
        // so `SelectCharacterID` (`ReconnectHoldGuard::acquire` -> `acquire_online_lock`)
        // cannot be torn by an inverted pre-snapshot read (`BF-R6-02`).
        let effective_reconnect = if runtime_os.is_some() || snap_os.is_some() {
            reconnect_hold_ctx
                .and_then(|ctx| ctx.reconnect_hold_session(cid))
                .or(reconnecting_session)
        } else {
            reconnecting_session
        };
        let is_hold_exempt_session = |os: &eve_db::OnlineSessionRecord| {
            prelogoff_session == Some((os.session_id, os.connected_at_unix))
                || effective_reconnect == Some(os.session_id)
        };
        let runtime_online = runtime_os.is_some_and(|os| !is_hold_exempt_session(&os));
        let snap_online = snap_os.is_some_and(|os| !is_hold_exempt_session(os));
        c.active_ship_id == disc.ship_id
            && c.station_id.is_none()
            && c.structure_id.is_none()
            && c.solar_system_id == disc.solar_system_id
            && !runtime_online
            && !snap_online
    };
    has_ship_item && char_rec.is_some_and(pilot_ok)
}

fn disc_entry_matches(d: &DisconnectedShipEntry, disc: &DisconnectedShipEntry) -> bool {
    d.solar_system_id == disc.solar_system_id
        && d.ship_id == disc.ship_id
        && d.disconnected_at_unix == disc.disconnected_at_unix
}

enum DespawnClaim {
    AlreadyConsumedOrMismatch,
    ExtendedHold,
    HeldForReconnect,
    PrunedStale(Option<(u64, u64)>),
    Claimed {
        prelogoff_session: Option<(u64, u64)>,
        solar_system_id: Option<u32>,
        deact: crate::services::space_navigation_advanced::DeactivatedShipModules,
        claim_epoch: u64,
    },
}

/// Atomically verifies `disc` (including disconnect session identity, expiration timestamp, and
/// active cycle/cyno/nav holds) in one DB transaction, marks `removed_from_space = true` plus
/// `leave_space_in_snap` and `deactivate_ship_modules_in_snap`, and fences actor ball and
/// post-claim cleanup against concurrent reconnect using `ship_despawn_epochs` and
/// `ship_space_entry_epoch` (`RT-94`).
pub(super) fn finalize_expired_disconnected_ship(
    ctx: &ServerContext,
    disc: DisconnectedShipEntry,
) {
    // Capture live actor epoch, position, combat state, and active hold extensions BEFORE entering
    // the DB write transaction (lock hierarchy: Systems -> Ballpark -> DB).
    let now_unix = ctx.now_unix();
    let handle_opt = ctx.systems.get_handle(disc.solar_system_id);
    let pre_despawn_epoch = handle_opt
        .as_ref()
        .map(|h| h.get_ship_despawn_epoch_sync(disc.ship_id))
        .unwrap_or(0);
    let hold_until =
        compute_disconnect_hold_until_unix(ctx, disc.solar_system_id, disc.ship_id, now_unix);
    let final_pos = handle_opt
        .as_ref()
        .and_then(|h| h.get_ball_position_sync(disc.ship_id))
        .map(|v| [v.x, v.y, v.z])
        .unwrap_or(disc.last_position);
    let final_cs = handle_opt
        .as_ref()
        .and_then(|h| h.view().combat_state(disc.ship_id).cloned());

    let claim = ctx.db.try_with_mut_snapshot(|snap| -> Result<DespawnClaim, String> {
        let Some(existing) = snap.sp6_lifecycle.disconnected_ships.get(&disc.char_id).cloned() else {
            return Ok(DespawnClaim::AlreadyConsumedOrMismatch);
        };
        if !disc_entry_matches(&existing, &disc) || existing.removed_from_space {
            return Ok(DespawnClaim::AlreadyConsumedOrMismatch);
        }
        let prelogoff_session = ctx.prelogoff_hold_session(disc.char_id);
        let reconnecting_session = ctx.reconnect_hold_session(disc.char_id);
        let still_valid = is_disconnected_ship_valid(
            snap.items.contains_key(&disc.ship_id),
            snap.characters.get(&disc.char_id),
            &*snap.sessions,
            Some(ctx),
            prelogoff_session,
            reconnecting_session,
            Some(ctx),
            disc.char_id,
            &existing,
        );
        if !still_valid {
            snap.sp6_lifecycle
                .as_inner_mut()
                .disconnected_ships
                .remove(&disc.char_id);
            return Ok(DespawnClaim::PrunedStale(prelogoff_session));
        }
        if reconnecting_session.is_some() || ctx.reconnect_hold_session(disc.char_id).is_some() {
            return Ok(DespawnClaim::HeldForReconnect);
        }
        let eff_remove = existing.remove_at_unix.max(hold_until);
        if eff_remove > existing.remove_at_unix {
            if let Some(d) = snap
                .sp6_lifecycle
                .as_inner_mut()
                .disconnected_ships
                .get_mut(&disc.char_id)
            {
                d.remove_at_unix = d.remove_at_unix.max(eff_remove);
            }
        }
        if now_unix < eff_remove {
            return Ok(DespawnClaim::ExtendedHold);
        }
        let solar_system_id = snap.characters.get(&disc.char_id).map(|c| c.solar_system_id);
        let st = snap.sp6_lifecycle.as_inner_mut();
        if let Some(d) = st.disconnected_ships.get_mut(&disc.char_id) {
            d.last_position = final_pos;
            d.removed_from_space = true;
        }
        let claim_epoch = super::leave_space_in_snap(
            snap,
            disc.ship_id,
            final_cs.as_ref(),
            None,
            Some(final_pos),
        );
        let deact = crate::services::space_navigation_advanced::deactivate_ship_modules_in_snap(
            snap,
            disc.ship_id,
        );
        Ok(DespawnClaim::Claimed {
            prelogoff_session,
            solar_system_id,
            deact,
            claim_epoch,
        })
    });

    match claim {
        Ok(DespawnClaim::Claimed {
            prelogoff_session,
            solar_system_id,
            deact,
            claim_epoch,
        }) => {
            let actor_epoch_ok = handle_opt.as_ref().is_none_or(|handle| {
                handle.try_remove_ball_if_despawn_epoch_sync(disc.ship_id, pre_despawn_epoch)
            });
            let db_epoch_unchanged =
                super::current_ship_space_entry_epoch(&ctx.db, disc.ship_id) == claim_epoch;
            if actor_epoch_ok && db_epoch_unchanged {
                crate::services::space_navigation_advanced::finish_deactivate_ship_modules_effects(
                    ctx,
                    disc.char_id,
                    solar_system_id,
                    disc.ship_id,
                    deact.active_mods,
                    deact.cleared_overloads,
                    true,
                );
                crate::services::inventory_fitting::fitting_cyno_portal::on_cyno_ship_destroyed(
                    ctx,
                    disc.ship_id,
                );
                crate::router::clear_ship_cloak_and_warp_settle_for_ship(
                    ctx,
                    disc.solar_system_id,
                    disc.ship_id,
                );
            } else {
                // Concurrent reconnect landed post-claim: still invalidate the fitting cache so
                // `ctx.fit()` cannot serve stale active/overloaded bonuses, and clean per-module
                // phenomena/EWAR/godma side effects for pre-despawn modules not re-activated (`RT-94`).
                if !deact.active_mods.is_empty() || deact.cleared_overloads {
                    ctx.invalidate_ship_fitting_cache_only(disc.ship_id);
                }
                if !deact.active_mods.is_empty() {
                    let mut live_actor_mods: std::collections::HashSet<i64> =
                        std::collections::HashSet::new();
                    for (_, handle) in ctx.systems.active_system_handles() {
                        for c in handle
                            .view()
                            .active_module_cycles()
                            .iter()
                            .filter(|c| c.ship_id == disc.ship_id)
                        {
                            live_actor_mods.insert(c.module_id);
                        }
                    }
                    let stale_mods: Vec<i64> = ctx.db.with_snapshot(|snap| {
                        deact
                            .active_mods
                            .iter()
                            .copied()
                            .filter(|mid| {
                                !live_actor_mods.contains(mid) && !snap.is_module_active_state(*mid)
                            })
                            .collect()
                    });
                    crate::services::space_navigation_advanced::cleanup_deactivated_module_effects(
                        ctx,
                        disc.char_id,
                        solar_system_id,
                        disc.ship_id,
                        &stale_mods,
                    );
                }
            }
            if let Some(pair) = prelogoff_session {
                ctx.clear_prelogoff_hold_session_if_matches(disc.char_id, pair);
            }
        }
        Ok(DespawnClaim::PrunedStale(Some(pair))) => {
            ctx.clear_prelogoff_hold_session_if_matches(disc.char_id, pair);
        }
        Ok(
            DespawnClaim::AlreadyConsumedOrMismatch
            | DespawnClaim::ExtendedHold
            | DespawnClaim::HeldForReconnect
            | DespawnClaim::PrunedStale(None),
        )
        | Err(_) => {}
    }
}

/// Evaluates logoff hold timers and emergency-warp vs mid-tunnel-warp preservation for an ungraceful disconnect (`#851` / `B13`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_disconnected_ship_entry_sync(
    ctx: &ServerContext,
    sys_handle: Option<&SystemHandle>,
    char_id: i64,
    ship_id: i64,
    ship_type_id: u32,
    sys_id: u32,
    current_pos: glam::DVec3,
    warp_speed_au_s: f64,
    now_unix: u64,
) -> DisconnectedShipEntry {
    let (weap_until, npc_until, pvp_until, crim_until) =
        super::active_timers_for_char(ctx, char_id, now_unix);
    let sys_view = sys_handle.map(|h| h.view());
    let has_target_locks = sys_view.as_ref().is_some_and(|view| {
        view.target_locks
            .get(&ship_id)
            .is_some_and(|l| !l.is_empty())
    });
    let has_active_combat_engagement = sys_handle
        .is_some_and(|h| h.has_active_modules_or_cloak_sync(ship_id))
        || has_target_locks
        || has_tactical_engagement_on_disconnect(ctx, ship_id);
    let base_remove_secs = if has_active_combat_engagement {
        NPC_TIMER_SECS
    } else {
        super::UNAGGRESSED_LOGOFF_REMOVE_SECS
    };
    let hold_until = compute_disconnect_hold_until_unix(ctx, sys_id, ship_id, now_unix);
    let remove_at_unix = pvp_until
        .max(crim_until)
        .max(npc_until)
        .max(weap_until)
        .max(hold_until)
        .max(now_unix.saturating_add(base_remove_secs));

    let sys_sec = ctx
        .db
        .with_snapshot(|s| {
            s.combat_crimewatch_state
                .modified_system_securities
                .get(&sys_id)
                .copied()
        })
        .unwrap_or_else(|| {
        ctx.sde
            .solar_systems
            .get(&sys_id)
            .map(|s| s.security_status)
            .unwrap_or(0.5)
    });
    let in_abyssal = (32_000_000..=32_999_999).contains(&sys_id);
    let is_ball_scrambled = sys_view
        .as_ref()
        .is_some_and(|view| view.is_ball_scrambled(ship_id))
        || ctx.systems.is_ball_scrambled_sync(sys_id, ship_id);
    let is_scrambled =
        in_abyssal || is_ball_scrambled || (sys_sec >= 0.45 && crim_until > now_unix);

    let committed_warp_dest = sys_handle.and_then(|h| h.committed_warp_destination_sync(ship_id));
    if committed_warp_dest.is_none() {
        if let Some(handle) = sys_handle {
            crate::services::space_destiny::clear_warp_tracking(handle, ship_id);
        }
    }

    let (emergency_warp_dest, pre_warp_position) = if let Some(committed_dest) = committed_warp_dest
    {
        (
            Some([committed_dest.x, committed_dest.y, committed_dest.z]),
            None,
        )
    } else if !is_scrambled
        && weap_until <= now_unix
        && !is_disconnect_emergency_warp_blocked_opt(ctx, sys_handle, ship_id)
    {
        let raw_dest = super::compute_emergency_warp_destination(current_pos, char_id, ship_id);
        let mut dir = (raw_dest - current_pos).normalize_or_zero();
        if let Some(view) = sys_view.as_ref() {
            let ship_r = view.ball(ship_id).map(|b| b.radius).unwrap_or(50.0);
            for (&bid, b) in &view.balls {
                let is_immobile = view.is_static_ball(bid)
                    || match view.slim_meta(bid) {
                        Some(m) => matches!(m.category_id, 2 | 3 | 22 | 23 | 40 | 46 | 65),
                        None => b.max_velocity <= 0.0,
                    };
                if bid != ship_id && is_immobile {
                    let to_ship = current_pos - b.position;
                    let dist = to_ship.length();
                    if dist <= b.radius + ship_r + 2_500.0 && dist > 1.0 {
                        let outward = to_ship / dist;
                        let into_wall = dir.dot(outward);
                        if into_wall < 0.1 {
                            dir = (dir - outward * (2.0 * into_wall)).normalize_or_zero();
                        }
                    }
                }
            }
        }
        let dest = if dir.length_squared() > 0.5 {
            current_pos + dir * super::EMERGENCY_WARP_DISTANCE_M
        } else {
            raw_dest
        };
        if let Some(h) = sys_handle {
            if let Err(err) = h.start_disconnected_emergency_warp_sync(
                ship_id,
                current_pos,
                dest,
                warp_speed_au_s,
            ) {
                tracing::warn!(
                    char_id,
                    ship_id,
                    solar_system_id = sys_id,
                    error = %err,
                    "build_disconnected_ship_entry_sync: StartDisconnectedEmergencyWarp failed"
                );
            }
        }
        (
            Some([dest.x, dest.y, dest.z]),
            Some([current_pos.x, current_pos.y, current_pos.z]),
        )
    } else {
        if let Some(h) = sys_handle {
            if h.is_ball_aligning_warp_sync(ship_id) {
                h.try_stop_ball(ship_id);
            }
        }
        (None, None)
    };

    let last_velocity = sys_handle
        .and_then(|h| h.get_ball_velocity_sync(ship_id))
        .unwrap_or([0.0, 0.0, 0.0]);

    let prelogoff_session = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.user_id))
        .and_then(|uid| ctx.db.get_online_session(uid))
        .filter(|os| os.character_id == Some(char_id))
        .map(|os| (os.session_id, os.connected_at_unix));
    ctx.record_prelogoff_hold_session(char_id, prelogoff_session);

    DisconnectedShipEntry {
        char_id,
        ship_id,
        ship_type_id,
        solar_system_id: sys_id,
        disconnected_at_unix: now_unix,
        remove_at_unix,
        emergency_warp_dest,
        last_position: [current_pos.x, current_pos.y, current_pos.z],
        last_velocity,
        removed_from_space: false,
        pre_warp_position,
    }
}

/// Evaluates logoff hold timers and emergency-warp vs mid-tunnel-warp preservation for an ungraceful disconnect.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) async fn build_disconnected_ship_entry(
    ctx: &ServerContext,
    sys_handle: &SystemHandle,
    char_id: i64,
    ship_id: i64,
    ship_type_id: u32,
    sys_id: u32,
    current_pos: glam::DVec3,
    warp_speed_au_s: f64,
    now_unix: u64,
) -> DisconnectedShipEntry {
    build_disconnected_ship_entry_sync(
        ctx,
        Some(sys_handle),
        char_id,
        ship_id,
        ship_type_id,
        sys_id,
        current_pos,
        warp_speed_au_s,
        now_unix,
    )
}

#[cfg(test)]
#[path = "disconnect_hold_edges_tests.rs"]
mod disconnect_hold_edges_tests;
