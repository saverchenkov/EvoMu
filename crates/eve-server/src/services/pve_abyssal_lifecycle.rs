//! `pve_abyssal_lifecycle` — Abyssal Deadspace 20-minute pocket collapse, 11:00 UTC downtime
//! evacuation, Void Space session expiry evacuation, and login reconciliation.

#![forbid(unsafe_code)]

use crate::router::{NotificationTarget, ServerContext};
use crate::services::abyssal_void_mgr::VOID_SPACE_SYSTEM_ID;
use crate::services::pve_abyssal_hazards::resolve_character_home_station_and_system;
use crate::services::pve_abyssal_pylons::{
    build_fitted_ship_space_ball, destroy_pod_and_respawn_faction_corvette_in_snap,
};
pub use eve_db::VoidSpaceSessionRecord;
use crate::services::pve_special_sites_abyssal::{read_abyssal_state, with_abyssal_state};
use eve_proto::PyRep;
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::{HashMap, HashSet};

type CharacterId = i64;
type ItemId = i64;

fn try_spawn_evacuated_ship_in_origin(
    ctx: &ServerContext,
    origin_sys: SolarSystemId,
    ball: eve_destiny::Ball,
    cs: eve_destiny::CombatState,
    meta: eve_destiny::SlimItemMeta,
) {
    match ctx.systems.wake_for_cluster_tick(
        origin_sys,
        crate::system_actor::ClusterTickWakeReason::ScheduledWork,
    ) {
        Ok(origin_handle) => {
            origin_handle.try_spawn_ball_with_meta(ball, cs, meta);
        }
        Err(err) => {
            tracing::warn!(
                solar_system_id = origin_sys,
                %err,
                "Failed to wake origin system during abyssal/void evacuation"
            );
        }
    }
}

pub(crate) fn random_offset_around_trace_origin(
    ctx: &ServerContext,
    origin_pos: [f64; 3],
) -> [f64; 3] {
    let u1 = ctx.mechanic_rng.try_unit_f64().unwrap_or(0.37);
    let u2 = ctx.mechanic_rng.try_unit_f64().unwrap_or(0.61);
    let u3 = ctx.mechanic_rng.try_unit_f64().unwrap_or(0.83);
    let sign = |u: f64| if u >= 0.5 { 1.0 } else { -1.0 };
    let mag = |u: f64| 500.0 + ((u * 2.0 - 1.0).abs()) * 4_500.0;
    [
        origin_pos[0] + sign(u1) * mag(u1),
        origin_pos[1] + sign(u2) * mag(u2),
        origin_pos[2] + sign(u3) * mag(u3),
    ]
}

pub fn collapse_abyssal_pocket_and_pod_pilot(
    ctx: &ServerContext,
    char_id: CharacterId,
    ship_id: ItemId,
    abyssal_sys: SolarSystemId,
) -> SolarSystemId {
    collapse_abyssal_pocket_and_pod_pilot_at(ctx, char_id, ship_id, abyssal_sys, ctx.now_unix())
}

pub fn collapse_abyssal_pocket_and_pod_pilot_at(
    ctx: &ServerContext,
    char_id: CharacterId,
    ship_id: ItemId,
    abyssal_sys: SolarSystemId,
    now_unix: u64,
) -> SolarSystemId {
    let already_origin = read_abyssal_state(ctx, |st| {
        st.pockets
            .get(&char_id)
            .filter(|p| p.collapsed_destroyed)
            .map(|p| p.origin_solar_system_id)
    });
    if let Some(origin_sys) = already_origin {
        return origin_sys;
    }
    let pocket_cleanup = with_abyssal_state(ctx, |st| {
        let (pid, pocket_sys, origin_sys, bound_tid, npcs, p_ship_id) = {
            let p = st.pockets.get_mut(&char_id)?;
            p.collapsed_destroyed = true;
            p.completed = true;
            let npcs: Vec<i64> = p
                .rooms
                .iter()
                .flat_map(|r| r.npc_ball_ids.iter().copied())
                .collect();
            (
                p.pocket_id,
                p.abyssal_solar_system_id,
                p.origin_solar_system_id,
                p.trace_ball_id,
                npcs,
                p.ship_id,
            )
        };
        let eff_ship_id = if p_ship_id > 0 { p_ship_id } else { ship_id };
        let mut coop_pilots: Vec<(CharacterId, ItemId)> = vec![(char_id, eff_ship_id)];
        for other in st.pockets.values_mut() {
            if other.pocket_id == pid
                && other.character_id != char_id
                && !other.collapsed_destroyed
                && !other.completed
            {
                other.collapsed_destroyed = true;
                other.completed = true;
                coop_pilots.push((other.character_id, other.ship_id));
            }
        }
        let any_other_alive = st
            .pockets
            .values()
            .any(|other| other.pocket_id == pid && !other.completed && !other.collapsed_destroyed);
        let mut trace_ids = Vec::new();
        if !any_other_alive {
            if bound_tid > 0 {
                trace_ids.push(bound_tid);
            }
            st.traces.retain(|&tid, t| {
                if t.pocket_id == Some(pid) || (bound_tid > 0 && tid == bound_tid) {
                    if !trace_ids.contains(&tid) {
                        trace_ids.push(tid);
                    }
                    false
                } else {
                    true
                }
            });
        }
        let markers = [
            1_895_000_000 + pid * 10 + 1,
            1_895_000_000 + pid * 10 + 2,
            1_895_000_000 + pid * 10 + 3,
        ];
        let caches = [
            1_896_000_000 + pid * 10 + 1,
            1_896_000_000 + pid * 10 + 2,
            1_896_000_000 + pid * 10 + 3,
            1_896_500_000 + pid * 10 + 1,
            1_896_500_000 + pid * 10 + 2,
            1_896_500_000 + pid * 10 + 3,
        ];
        let mut env_balls = Vec::new();
        for r in 1..=3_i64 {
            for c in 1..=3_i64 {
                env_balls.push(1_898_000_000 + pid * 100 + r * 10 + c);
            }
            for py in 1..=5_i64 {
                env_balls.push(1_899_000_000 + pid * 100 + r * 10 + py);
            }
        }
        Some((
            pocket_sys,
            origin_sys,
            any_other_alive,
            trace_ids,
            markers,
            caches,
            env_balls,
            npcs,
            coop_pilots,
        ))
    });

    let eff_pocket_sys = pocket_cleanup.as_ref().map(|c| c.0).unwrap_or(abyssal_sys);
    let handle_opt = ctx.systems.get_handle(eff_pocket_sys);
    if let Some((_, origin_sys, any_other_alive, ref trace_ids, ref markers, ref caches, ref env_balls, ref npcs, _)) =
        pocket_cleanup
    {
        if let Some(origin_handle) = ctx.systems.get_handle(origin_sys) {
            for &tid in trace_ids {
                origin_handle.try_remove_ball(tid);
            }
        }
        if !any_other_alive {
            if let Some(ref handle) = handle_opt {
                for &mid in markers {
                    handle.try_remove_ball(mid);
                }
                for &cid in caches {
                    handle.try_remove_ball(cid);
                }
                for &eid in env_balls {
                    handle.try_remove_ball(eid);
                }
                for &nid in npcs {
                    handle.try_remove_ball(nid);
                }
            }
            crate::services::combat_crimewatch::remove_extended_npcs(ctx, eff_pocket_sys, npcs);
        }
    }
    let pilots_to_pod: Vec<(CharacterId, ItemId)> = pocket_cleanup
        .as_ref()
        .map(|c| c.8.clone())
        .unwrap_or_else(|| vec![(char_id, ship_id)]);
    let mut primary_home_sys = eff_pocket_sys;
    for (idx, (pilot_cid, pilot_sid)) in pilots_to_pod.into_iter().enumerate() {
        crate::services::notify_emitters_tournaments_anomalies::emit_space_white_out_start(
            ctx,
            pilot_cid,
            eff_pocket_sys,
        );
        if let Some(ref handle) = handle_opt {
            handle.try_remove_ball(pilot_sid);
            if ship_id > 0 && ship_id != pilot_sid {
                handle.try_remove_ball(ship_id);
            }
        }
        ctx.invalidate_ship_fitting(pilot_sid);

        let (home_sys_id, _home_station_id, _corvette_id, cleared_zarzakh_gate, extra_balls_to_remove) =
            ctx.db.with_mut_snapshot(|snap| {
                snap.insurance_contracts.remove(&pilot_sid);
                snap.sp6_lifecycle.abyssal_sessions.remove(&pilot_cid);
                if idx == 0 {
                    if let Some((_, _, false, _, _, ref caches, _, _, _)) = pocket_cleanup {
                        for &cid in caches {
                            snap.items.remove(&cid);
                            snap.item_positions.remove(&cid);
                        }
                        let mut cache_child_ids: Vec<ItemId> = Vec::new();
                        for &cid in caches {
                            cache_child_ids.extend(snap.items.ids_in_location(cid));
                        }
                        for child_id in cache_child_ids {
                            snap.remove_system_cleanup_item(child_id);
                        }
                    }
                }

                let mut extra_balls: Vec<ItemId> = snap
                    .items
                    .items_in_location(eff_pocket_sys as i64)
                    .filter(|i| {
                        i.owner_id == pilot_cid
                            && (i.type_id == 670 || i.item_id == ship_id)
                            && i.item_id != pilot_sid
                    })
                    .map(|i| i.item_id)
                    .collect();
                if let Some(active_sid) = snap
                    .characters
                    .get(&pilot_cid)
                    .map(|c| c.active_ship_id)
                    .filter(|&sid| sid > 0 && sid != pilot_sid && !extra_balls.contains(&sid))
                {
                    extra_balls.push(active_sid);
                }
                for &eb in &extra_balls {
                    snap.items.remove(&eb);
                    snap.item_positions.remove(&eb);
                    snap.module_online_states.remove(&eb);
                    snap.sp6_lifecycle.ship_combat_hp.remove(&eb);
                }

                let ship_type_id = snap
                    .items
                    .get(&pilot_sid)
                    .map(|i| i.type_id)
                    .unwrap_or(606);
                let death_pos = snap
                    .item_positions
                    .remove(&pilot_sid)
                    .unwrap_or([0.0, 0.0, 0.0]);
                let base_price = ctx
                    .sde
                    .types
                    .get(&ship_type_id)
                    .map(|t| t.base_price)
                    .unwrap_or(250_000.0);

                snap.items.remove(&pilot_sid);
                snap.module_online_states.remove(&pilot_sid);
                snap.sp6_lifecycle.ship_combat_hp.remove(&pilot_sid);
                let ship_child_ids: Vec<ItemId> = snap.items.ids_in_location(pilot_sid).collect();
                for child_id in ship_child_ids {
                    snap.remove_system_cleanup_item(child_id);
                }
                let cleared_lock = snap.zarzakh_gate_locks.remove(&pilot_cid).map(|(gid, _)| gid);

                if ship_type_id != 670 {
                    snap.next_entity_id += 1;
                    let ship_kid = snap.next_entity_id;
                    snap.record_killmail(
                        eve_db::KillmailRecord {
                            kill_id: ship_kid,
                            victim_character_id: pilot_cid,
                            attacker_character_id: 0,
                            attacker_corp_id: 1_000_298,
                            solar_system_id: eff_pocket_sys,
                            ship_type_id,
                            total_value_isk: base_price,
                            ..Default::default()
                        },
                        now_unix,
                    );
                }
                let (home_station_id, home_sys_id, corvette_id, _corpse_id, _pod_kid) =
                    destroy_pod_and_respawn_faction_corvette_in_snap(
                        snap,
                        Some(&ctx.sde),
                        pilot_cid,
                        eff_pocket_sys,
                        death_pos,
                        now_unix,
                    );
                (home_sys_id, home_station_id, corvette_id, cleared_lock, extra_balls)
            });
        if let Some(ref handle) = handle_opt {
            for eb in extra_balls_to_remove {
                handle.try_remove_ball(eb);
            }
        }

        if let Some(locked_gate_id) = cleared_zarzakh_gate {
            crate::services::quasar_sov_services::publish_stargate_lock_deactivated_notice(
                &ctx.quasar_gateway,
                pilot_cid,
                30_100_000,
                locked_gate_id,
                now_unix,
            );
        }
        crate::services::space_destiny::record_session_change_timer(
            ctx,
            pilot_cid,
            now_unix,
            home_sys_id,
            0,
            "podding",
        );
        crate::services::map_service::record_solar_system_visit(ctx, pilot_cid, home_sys_id);
        if pilot_cid == char_id {
            primary_home_sys = home_sys_id;
        }
    }
    primary_home_sys
}

#[allow(clippy::type_complexity)]
pub fn evacuate_abyssal_pockets_for_downtime(ctx: &ServerContext) -> i64 {
    let (evacuated, pocket_cleanups, despawned_traces): (
        Vec<(
            CharacterId,
            ItemId,
            SolarSystemId,
            SolarSystemId,
            [f64; 3],
            u8,
        )>,
        Vec<(i64, SolarSystemId, Vec<i64>)>,
        Vec<(SolarSystemId, i64)>,
    ) = with_abyssal_state(ctx, |st| {
        let mut out = Vec::new();
        let mut seen_pids = HashSet::new();
        let mut cleanups = Vec::new();
        let mut traces = Vec::new();
        let mut bound_by_pid: HashMap<i64, (SolarSystemId, i64)> = HashMap::new();
        for p in st.pockets.values_mut() {
            if !p.completed && !p.collapsed_destroyed {
                p.completed = true;
                out.push((
                    p.character_id,
                    p.ship_id,
                    p.abyssal_solar_system_id,
                    p.origin_solar_system_id,
                    p.origin_position,
                    p.tier,
                ));
                if p.trace_ball_id > 0 {
                    bound_by_pid.insert(p.pocket_id, (p.origin_solar_system_id, p.trace_ball_id));
                    traces.push((p.origin_solar_system_id, p.trace_ball_id));
                }
                if seen_pids.insert(p.pocket_id) {
                    let npcs: Vec<i64> = p
                        .rooms
                        .iter()
                        .flat_map(|r| r.npc_ball_ids.iter().copied())
                        .collect();
                    cleanups.push((p.pocket_id, p.abyssal_solar_system_id, npcs));
                }
            }
        }
        if !seen_pids.is_empty() {
            st.traces.retain(|&tid, t| {
                let matches_evac = t.pocket_id.is_some_and(|pid| seen_pids.contains(&pid))
                    || bound_by_pid.values().any(|&(_, btid)| btid == tid);
                if matches_evac {
                    let entry = (t.origin_solar_system_id, tid);
                    if !traces.contains(&entry) {
                        traces.push(entry);
                    }
                    false
                } else {
                    true
                }
            });
        }
        (out, cleanups, traces)
    });

    for (origin_sys, tid) in despawned_traces {
        if let Some(origin_handle) = ctx.systems.get_handle(origin_sys) {
            origin_handle.try_remove_ball(tid);
        }
    }

    let closed_abyss_systems: HashSet<SolarSystemId> = evacuated
        .iter()
        .map(|(_, _, abyss_sys, _, _, _)| *abyss_sys)
        .chain(pocket_cleanups.iter().map(|(_, abyss_sys, _)| *abyss_sys))
        .collect();

    for (pid, abyss_sys, npcs) in pocket_cleanups {
        let abyss_handle_opt = ctx.systems.get_handle(abyss_sys);
        if let Some(ref abyss_handle) = abyss_handle_opt {
            for &nid in &npcs {
                abyss_handle.try_remove_ball(nid);
            }
        }
        crate::services::combat_crimewatch::remove_extended_npcs(ctx, abyss_sys, &npcs);
        for r in 1..=3_i64 {
            let marker_id = 1_895_000_000 + pid * 10 + r;
            let cache_id = 1_896_000_000 + pid * 10 + r;
            let subnode_id = cache_id + 500_000;
            if let Some(ref abyss_handle) = abyss_handle_opt {
                abyss_handle.try_remove_ball(marker_id);
                abyss_handle.try_remove_ball(cache_id);
                abyss_handle.try_remove_ball(subnode_id);
                for c in 1..=3_i64 {
                    abyss_handle.try_remove_ball(1_898_000_000 + pid * 100 + r * 10 + c);
                }
                for py in 1..=5_i64 {
                    abyss_handle.try_remove_ball(1_899_000_000 + pid * 100 + r * 10 + py);
                }
            }
            ctx.db.with_mut_snapshot(|snap| {
                snap.items.remove(&cache_id);
                snap.item_positions.remove(&cache_id);
                snap.items.remove(&subnode_id);
                snap.item_positions.remove(&subnode_id);
                let mut wrap_child_ids: Vec<ItemId> = snap.items.ids_in_location(cache_id).collect();
                wrap_child_ids.extend(snap.items.ids_in_location(subnode_id));
                for child_id in wrap_child_ids {
                    snap.remove_system_cleanup_item(child_id);
                }
            });
        }
    }

    for (cid, sid, abyss_sys, origin_sys, origin_pos, tier) in &evacuated {
        ctx.invalidate_ship_fitting(*sid);
        crate::sp6_lifecycle::clear_abyssal_session(ctx, *cid);
        let evacuated_pos = random_offset_around_trace_origin(ctx, *origin_pos);
        let abyss_handle_opt = ctx.systems.get_handle(*abyss_sys);
        if let Some(ref abyss_handle) = abyss_handle_opt {
            abyss_handle.try_remove_ball(*sid);
        }
        let mut destroyed_drones: Vec<ItemId> = Vec::new();
        let mut cross_sys_drones: Vec<(ItemId, u32)> = Vec::new();
        let char_id_val = *cid;
        let ship_id_val = *sid;
        let abyss_sys_val = *abyss_sys;
        for (_, h) in ctx.systems.active_system_handles() {
            let view = h.view();
            let has_match = view.active_drones_needs_sqlite_hydration
                || view.active_drones_in_space.values().any(|d| {
                    d.ball_id > 0
                        && (d.owner_char_id == char_id_val
                            || d.original_owner_char_id == char_id_val
                            || d.parent_ship_id == ship_id_val)
                });
            if !has_match {
                continue;
            }
            if let Ok((mut removed_ids, mut cross_ids)) = h.mutate_active_drones_sync(move |drones, _, _| {
                let mut local_destroyed = Vec::new();
                let mut local_cross = Vec::new();
                let mut dirty = false;
                drones.retain(|&did, d| {
                    if did > 0
                        && (d.owner_char_id == char_id_val
                            || d.original_owner_char_id == char_id_val
                            || d.parent_ship_id == ship_id_val)
                    {
                        local_destroyed.push(did);
                        if d.drone_item_id != did {
                            local_destroyed.push(d.drone_item_id);
                        }
                        if d.solar_system_id != abyss_sys_val {
                            local_cross.push((did, d.solar_system_id));
                        }
                        dirty = true;
                        false
                    } else {
                        true
                    }
                });
                (dirty, (local_destroyed, local_cross))
            }) {
                destroyed_drones.append(&mut removed_ids);
                cross_sys_drones.append(&mut cross_ids);
            }
        }
        if !destroyed_drones.is_empty() {
            ctx.db.with_mut_snapshot(|snap| {
                for &did in &destroyed_drones {
                    snap.combat_crimewatch_state.record_destroyed_item_id(did);
                }
            });
        }
        if let Some(ref abyss_handle) = abyss_handle_opt {
            for did in &destroyed_drones {
                abyss_handle.try_remove_ball(*did);
            }
        }
        for (did, d_sys) in cross_sys_drones {
            if let Some(h) = ctx.systems.get_handle(d_sys) {
                let _ = h.clear_drone_runtime_sync(did);
            }
        }
        let (ship_type, extra_drone_balls) = ctx.db.with_mut_snapshot(|snap| {
            let owned_pocket_drones: Vec<ItemId> = snap
                .items
                .items_in_location(*abyss_sys as i64)
                .filter(|item| {
                    item.owner_id == *cid
                        && ctx.sde.types.get(&item.type_id).is_some_and(|t| t.category_id == 18)
                })
                .map(|item| item.item_id)
                .collect();
            for did in &destroyed_drones {
                snap.combat_crimewatch_state.record_destroyed_item_id(*did);
                snap.items.remove(did);
                snap.item_positions.remove(did);
            }
            for did in &owned_pocket_drones {
                snap.items.remove(did);
                snap.item_positions.remove(did);
            }
            let _ = crate::router::apply_character_transition_in_snap(
                snap,
                &ctx.sde,
                *cid,
                crate::router::TransitionLocation::Space { solar_system_id: *origin_sys },
                Some(*sid),
                true,
                false,
            );
            snap.item_positions.insert(*sid, evacuated_pos);
            (
                snap.items.get(sid).map(|i| i.type_id).unwrap_or(621),
                owned_pocket_drones,
            )
        });
        if let Some(ref abyss_handle) = abyss_handle_opt {
            for did in extra_drone_balls {
                abyss_handle.try_remove_ball(did);
            }
        }
        let cs = ctx.build_ship_combat_state(*cid, *sid, ship_type);
        let ball = build_fitted_ship_space_ball(
            ctx,
            *cid,
            *sid,
            ship_type,
            DVec3::from_array(evacuated_pos),
        );
        let meta = ctx.build_ship_slim_meta(*cid, ship_type);
        try_spawn_evacuated_ship_in_origin(ctx, *origin_sys, ball, cs, meta);
        ctx.sync_character_local_chat(*cid, Some(*abyss_sys), *origin_sys);
        crate::services::map_service::record_solar_system_visit(ctx, *cid, *origin_sys);
        let origin_sec = ctx
            .sde
            .solar_systems
            .get(origin_sys)
            .map(|s| s.security_status)
            .unwrap_or(0.9);
        if crate::services::pve_special_sites_abyssal::evaluate_highsec_abyssal_tier_policy(
            origin_sec, *tier,
        )
        .unwrap_or(false)
        {
            let now_u = ctx.now_unix();
            ctx.crimewatch
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .trigger_suspect_flag(*cid, now_u);
            crate::services::combat_crimewatch::emit_crimewatch_timer_notifications(ctx, *cid, now_u);
        }
    }
    for abyss_sys in closed_abyss_systems {
        let any_active_in_sys = read_abyssal_state(ctx, |st| {
            st.pockets.values().any(|p| {
                p.abyssal_solar_system_id == abyss_sys && !p.completed && !p.collapsed_destroyed
            })
        });
        if any_active_in_sys {
            continue;
        }
        let abyss_handle_opt = ctx.systems.get_handle(abyss_sys);
        let mut orphaned_drone_ids: Vec<ItemId> = if let Some(ref abyss_handle) = abyss_handle_opt {
            abyss_handle
                .mutate_active_drones_sync(move |drones, _, _| {
                    let mut local_ids = Vec::new();
                    let mut dirty = false;
                    drones.retain(|&did, d| {
                        if did > 0 && d.solar_system_id == abyss_sys {
                            local_ids.push(did);
                            if d.drone_item_id != did {
                                local_ids.push(d.drone_item_id);
                            }
                            dirty = true;
                            false
                        } else {
                            true
                        }
                    });
                    (dirty, local_ids)
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        ctx.db.with_mut_snapshot(|snap| {
            let item_drone_ids: Vec<ItemId> = snap
                .items
                .items_in_location(abyss_sys as i64)
                .filter(|item| ctx.sde.types.get(&item.type_id).is_some_and(|t| t.category_id == 18))
                .map(|item| item.item_id)
                .collect();
            for iid in item_drone_ids {
                if !orphaned_drone_ids.contains(&iid) {
                    orphaned_drone_ids.push(iid);
                }
            }
            for did in &orphaned_drone_ids {
                snap.items.remove(did);
                snap.item_positions.remove(did);
            }
        });
        if let Some(ref abyss_handle) = abyss_handle_opt {
            for did in orphaned_drone_ids {
                abyss_handle.try_remove_ball(did);
            }
        }
    }
    evacuated.len() as i64
}

/// Evacuates an expired Void Space (`32_000_002`) session back to its origin solar system so no
/// pilot is ever stranded in `32_000_002` when the pocket expires.
pub fn evacuate_void_space_session_sync(
    ctx: &ServerContext,
    char_id: CharacterId,
    vs: &VoidSpaceSessionRecord,
    _now_unix: u64,
) -> SolarSystemId {
    with_abyssal_state(ctx, |st| {
        st.void_space_sessions.remove(&char_id);
    });
    crate::sp6_lifecycle::clear_abyssal_session(ctx, char_id);

    let origin_sys = vs.origin_solar_system_id;
    let exit_pos = [
        vs.origin_position[0] + 1_000.0,
        vs.origin_position[1] + 1_000.0,
        vs.origin_position[2] + 1_000.0,
    ];
    let (was_in_void, eff_ship_id, ship_type, finished_content_id) =
        ctx.db.with_mut_snapshot(|snap| {
            let cid = snap
                .abyssal_state
                .void_space_content
                .remove(&char_id)
                .unwrap_or(vs.target_id);
            let Some(ch) = snap.characters.get_mut(&char_id) else {
                return (false, vs.ship_id, 621_u32, cid);
            };
            if ch.solar_system_id != VOID_SPACE_SYSTEM_ID {
                return (false, ch.active_ship_id, 621_u32, cid);
            }
            let sid = if ch.active_ship_id > 0 {
                ch.active_ship_id
            } else {
                vs.ship_id
            };
            let _ = crate::router::apply_character_transition_in_snap(
                snap,
                &ctx.sde,
                char_id,
                crate::router::TransitionLocation::Space { solar_system_id: origin_sys },
                Some(sid),
                true,
                false,
            );
            snap.item_positions.insert(sid, exit_pos);
            let stype = snap.items.get(&sid).map(|i| i.type_id).unwrap_or(621);
            (true, sid, stype, cid)
        });

    if !was_in_void {
        return ctx
            .db
            .with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id))
            .unwrap_or(origin_sys);
    }

    if let Some(void_handle) = ctx.systems.get_handle(VOID_SPACE_SYSTEM_ID) {
        void_handle.try_remove_ball(eff_ship_id);
    }
    let cs = ctx.build_ship_combat_state(char_id, eff_ship_id, ship_type);
    let ball = build_fitted_ship_space_ball(
        ctx,
        char_id,
        eff_ship_id,
        ship_type,
        DVec3::from_array(exit_pos),
    );
    let meta = ctx.build_ship_slim_meta(char_id, ship_type);
    try_spawn_evacuated_ship_in_origin(ctx, origin_sys, ball, cs, meta);
    ctx.sync_character_local_chat(char_id, Some(VOID_SPACE_SYSTEM_ID), origin_sys);
    crate::services::map_service::record_solar_system_visit(ctx, char_id, origin_sys);

    let sess_rep = PyRep::keyval([
        ("charid", PyRep::Integer(char_id)),
        ("solarsystemid2", PyRep::Integer(origin_sys as i64)),
        ("solarsystemid", PyRep::Integer(origin_sys as i64)),
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnSessionChanged {
            is_remote: false,
            session: sess_rep,
            change: PyRep::Dict(vec![(
                PyRep::String("solarsystemid".into()),
                PyRep::Tuple(vec![
                    PyRep::Integer(VOID_SPACE_SYSTEM_ID as i64),
                    PyRep::Integer(origin_sys as i64),
                ]),
            )]),
        },
    );
    crate::services::notify_emitters_tournaments_anomalies::emit_space_white_out_start(
        ctx,
        char_id,
        VOID_SPACE_SYSTEM_ID,
    );
    // V24 `crimewatchTimers.pyj::TimerType::VoidSpaceContentExpiration = 16` (`voidSpaceContentService.pyj:109`).
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnVoidSpaceContentFinished {
            content_id: finished_content_id,
            timer_type: crate::services::abyssal_void_mgr::TIMER_TYPE_VOID_SPACE_CONTENT_EXPIRATION,
        },
    );
    origin_sys
}

/// Sweeps any expired `void_space_sessions` during cluster time progression.
pub fn sweep_expired_void_space_sessions_sync(ctx: &ServerContext, now_unix: u64) {
    if !read_abyssal_state(ctx, |st| {
        st.void_space_sessions.values().any(|vs| vs.expires_at_sec > 0 && now_unix >= vs.expires_at_sec)
    }) {
        return;
    }
    let expired: Vec<VoidSpaceSessionRecord> = with_abyssal_state(ctx, |st| {
        let due_cids: Vec<CharacterId> = st
            .void_space_sessions
            .iter()
            .filter(|(_, vs)| vs.expires_at_sec > 0 && now_unix >= vs.expires_at_sec)
            .map(|(&cid, _)| cid)
            .collect();
        due_cids
            .into_iter()
            .filter_map(|cid| st.void_space_sessions.remove(&cid))
            .collect()
    });
    for vs in expired {
        evacuate_void_space_session_sync(ctx, vs.char_id, &vs, now_unix);
    }
}

pub enum AbyssalLoginAction {
    Active(SolarSystemId),
    CollapsedDestroy {
        ship_id: ItemId,
        abyssal_sys: SolarSystemId,
    },
    EvacuatedVoid(VoidSpaceSessionRecord),
    Evacuated {
        origin_sys: SolarSystemId,
        origin_pos: [f64; 3],
    },
}

pub fn reconcile_abyssal_login(
    ctx: &ServerContext,
    char_id: CharacterId,
    cur_sys: SolarSystemId,
    ship_id: ItemId,
) -> SolarSystemId {
    if !(32_000_000..33_000_000).contains(&cur_sys) {
        return cur_sys;
    }
    let has_sp6_only = read_abyssal_state(ctx, |st| {
        !st.pockets.contains_key(&char_id)
            && !st.void_space_sessions.contains_key(&char_id)
    }) && crate::sp6_lifecycle::with_sp6_state(&ctx.db, |st| {
        st.abyssal_sessions.contains_key(&char_id)
    });
    if has_sp6_only {
        return cur_sys;
    }
    let fallback_sys = ctx.db.with_snapshot(|snap| {
        resolve_character_home_station_and_system(snap, &ctx.sde, char_id).1
    });
    let now = {
        let u = ctx.now_unix();
        if u > 0 { u } else { 1_775_000_000 }
    };
    let action = read_abyssal_state(ctx, |st| {
        if cur_sys == VOID_SPACE_SYSTEM_ID {
            if let Some(vs) = st.void_space_sessions.get(&char_id).cloned() {
                if vs.expires_at_sec == 0 || now < vs.expires_at_sec {
                    return AbyssalLoginAction::Active(VOID_SPACE_SYSTEM_ID);
                }
                return AbyssalLoginAction::EvacuatedVoid(vs);
            }
        }
        if let Some(p) = st.pockets.get(&char_id) {
            if !p.completed && !p.collapsed_destroyed && now < p.collapse_at_sec {
                return AbyssalLoginAction::Active(p.abyssal_solar_system_id);
            }
            if !p.completed && !p.collapsed_destroyed && now >= p.collapse_at_sec {
                return AbyssalLoginAction::CollapsedDestroy {
                    ship_id: p.ship_id,
                    abyssal_sys: p.abyssal_solar_system_id,
                };
            }
            return AbyssalLoginAction::Evacuated {
                origin_sys: p.origin_solar_system_id,
                origin_pos: p.origin_position,
            };
        }
        AbyssalLoginAction::Evacuated {
            origin_sys: fallback_sys,
            origin_pos: [145_000.0, -75_000.0, 42_000.0],
        }
    });
    match action {
        AbyssalLoginAction::Active(abyssal_sys) => abyssal_sys,
        AbyssalLoginAction::CollapsedDestroy {
            ship_id: sid,
            abyssal_sys,
        } => collapse_abyssal_pocket_and_pod_pilot(ctx, char_id, sid, abyssal_sys),
        AbyssalLoginAction::EvacuatedVoid(vs) => {
            evacuate_void_space_session_sync(ctx, char_id, &vs, ctx.now_unix())
        }
        AbyssalLoginAction::Evacuated {
            origin_sys,
            origin_pos,
        } => {
            ctx.invalidate_ship_fitting(ship_id);
            let rand_pos = random_offset_around_trace_origin(ctx, origin_pos);
            ctx.db.with_mut_snapshot(|snap| {
                let _ = crate::router::apply_character_transition_in_snap(
                    snap,
                    &ctx.sde,
                    char_id,
                    crate::router::TransitionLocation::Space { solar_system_id: origin_sys },
                    Some(ship_id),
                    true,
                    false,
                );
                let _ = cur_sys;
                snap.item_positions.entry(ship_id).or_insert(rand_pos);
            });
            origin_sys
        }
    }
}

#[cfg(test)]
#[path = "pve_abyssal_lifecycle_tests.rs"]
mod pve_abyssal_lifecycle_tests;

