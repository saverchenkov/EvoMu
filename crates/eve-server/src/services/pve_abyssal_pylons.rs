//! `pve_abyssal_pylons` — Abyssal automated pylons (V24 SDE Suppressors & Multibody Tracking Pylons),
//! per-ship spherical 75 km room boundary enforcement, full capsule destruction, and fitted ship kinematics.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::pve_abyssal_hazards::{
    ABYSSAL_ROOM_BOUNDARY_RADIUS_M, AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID,
    AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID, AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID,
    MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID, MULTIBODY_TRACKING_PYLON_TYPE_ID,
};
use crate::services::pve_special_sites::read_abyssal_state;
use crate::system_actor::post_unlock::{
    execute_post_unlock_ops_for_standalone, PostUnlockOps,
};
pub use crate::system_actor::space_hazard_actor_ops::{
    destroy_pod_and_respawn_faction_corvette_in_snap, is_suppressor_target_type,
    is_tracking_pylon_beneficiary, suppressor_pulse_damage, suppressor_radius_m,
    tracking_pylon_radius_and_mult,
};
#[allow(unused_imports)]
pub(crate) use crate::system_actor::space_hazard_actor_ops::{
    apply_abyssal_pylons_in_snap, spawn_faction_corvette_in_snap,
    step_abyssal_hazards_and_pylons_in_ballpark_for_tick_collecting,
    step_abyssal_hazards_and_pylons_in_ballpark_with_options, AbyssalPylonsDbOp,
};
use eve_sde::{attr_ids, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::HashMap;

type CharacterId = i64;
type ItemId = i64;

/// Builds a space `Ball` for `ship_id` using fitted Dogma kinematics (`maxVelocity` `37`, `agility` `70`,
/// `mass` `4`, `radius` `162`) with V24 SDE hull fallbacks.
pub fn build_fitted_ship_space_ball(
    ctx: &ServerContext,
    char_id: CharacterId,
    ship_id: ItemId,
    ship_type_id: TypeId,
    position: DVec3,
) -> eve_destiny::Ball {
    let sde_type = ctx.sde.types.get(&ship_type_id);
    let fit_opt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok();
    let mut eff_attrs: HashMap<u16, f64> = [
        (
            attr_ids::MAX_VELOCITY,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(attr_ids::MAX_VELOCITY, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| {
                    sde_type
                        .and_then(|t| t.default_attributes.get(&attr_ids::MAX_VELOCITY).copied())
                        .filter(|&v| v > 0.0)
                })
                .unwrap_or(250.0),
        ),
        (
            attr_ids::AGILITY,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(attr_ids::AGILITY, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| {
                    sde_type
                        .and_then(|t| t.default_attributes.get(&attr_ids::AGILITY).copied())
                        .filter(|&v| v > 0.0)
                })
                .unwrap_or(0.5),
        ),
        (
            attr_ids::MASS,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(attr_ids::MASS, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| sde_type.map(|t| t.mass).filter(|&m| m > 0.0))
                .unwrap_or(1_000_000.0),
        ),
        (
            162,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(162, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| sde_type.map(|t| t.radius).filter(|&r| r > 0.0))
                .unwrap_or(50.0),
        ),
    ]
    .into_iter()
    .collect();
    crate::services::inventory_fitting::fitting_scanners_superweapons::apply_active_dbuffs_and_system_effects_to_ship_attrs(ctx, ship_id, &mut eff_attrs);
    let max_velocity = eff_attrs[&attr_ids::MAX_VELOCITY];
    let inertia = eff_attrs[&attr_ids::AGILITY];
    let mass = eff_attrs[&attr_ids::MASS];
    let radius = eff_attrs[&162];
    eve_destiny::Ball {
        id: ship_id,
        type_id: ship_type_id,
        position,
        velocity: DVec3::ZERO,
        max_velocity,
        inertia,
        mass,
        radius,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    }
}

/// Resolves V24 SDE `maxRange` (`attr 54`) for Deviant Automata Suppressors (`47437` = 15 km, `47438` = 40 km, `48254` = 40 km),
/// with auditor 25 km Medium fallback when requested or when SDE is omitted.
/// Samples a seeded/varied subset of spatial hazard clouds (`1..=2` of `3`) and automated pylons
/// (`1..=2` of `5`) per Abyssal room so rooms do not unconditionally spawn all 8 hazards.
pub fn sample_abyssal_room_hazards(
    ctx: &ServerContext,
    pocket_id: i64,
    room: u8,
) -> ([bool; 3], [bool; 5]) {
    let mut state = ctx
        .mechanic_rng
        .try_next_u64()
        .unwrap_or((pocket_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add((room as u64).wrapping_mul(0x517C_C1B7_2722_0A95));
    let draw = crate::rng::splitmix64_next(&mut state);
    let cloud_count = 1 + ((draw & 1) as usize);
    let c_start = ((draw >> 2) as usize) % 3;
    let c_step = 1 + (((draw >> 5) as usize) % 2);
    let mut clouds = [false; 3];
    for k in 0..cloud_count {
        clouds[(c_start + k * c_step) % 3] = true;
    }
    let pylon_count = 1 + (((draw >> 8) as usize) % 2);
    let p_start = ((draw >> 11) as usize) % 5;
    let p_step = 1 + (((draw >> 15) as usize) % 4);
    let mut pylons = [false; 5];
    for k in 0..pylon_count {
        pylons[(p_start + k * p_step) % 5] = true;
    }
    (clouds, pylons)
}

/// Pulses automated pylons in `sys_id`, applying V24 SDE Automata Suppressor AoE damage and Multibody Tracking Pylon aura.
pub async fn pulse_abyssal_automated_pylons(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> (usize, usize) {
    let pocket_by_ship: HashMap<i64, i64> = read_abyssal_state(ctx, |st| {
        let mut map = HashMap::new();
        for p in st.pockets.values().filter(|p| !p.completed && !p.collapsed_destroyed) {
            map.insert(p.ship_id, p.pocket_id);
            for &sid in &p.fleet_ship_ids {
                map.insert(sid, p.pocket_id);
            }
            for r in &p.rooms {
                for &nid in &r.npc_ball_ids {
                    map.insert(nid, p.pocket_id);
                }
            }
        }
        map
    });
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return (0, 0);
    };
    let balls = sys_handle.list_balls().await.unwrap_or_default();
    let mut suppressors: Vec<(Option<i64>, DVec3, f64, eve_destiny::DamageVector)> = Vec::new();
    let mut tracking_pylons: Vec<(Option<i64>, DVec3, f64, f64)> = Vec::new();
    for b in &balls {
        let is_alive = sys_handle
            .get_combat_state(b.id)
            .await
            .ok()
            .flatten()
            .map(|cs| cs.structure_hp > 0.0)
            .unwrap_or(true);
        if !is_alive {
            continue;
        }
        let py_pocket = (b.id >= 1_899_000_000).then_some((b.id - 1_899_000_000) / 100);
        if matches!(
            b.type_id,
            AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID | AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID | AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID
        ) {
            let s_range = suppressor_radius_m(Some(&ctx.sde), b.type_id, b.radius);
            let s_dmg = suppressor_pulse_damage(Some(&ctx.sde), b.type_id);
            suppressors.push((py_pocket, b.position, s_range, s_dmg));
        } else if matches!(
            b.type_id,
            MULTIBODY_TRACKING_PYLON_TYPE_ID | MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID
        ) {
            let (p_range, p_mult) = tracking_pylon_radius_and_mult(Some(&ctx.sde), b.type_id, b.radius);
            tracking_pylons.push((py_pocket, b.position, p_range, p_mult));
        }
    }

    let mut damaged_count = 0usize;
    let mut tracking_buffed_count = 0usize;
    let mut killed_targets = Vec::new();
    for b in &balls {
        let Some(t) = ctx.sde.types.get(&b.type_id) else { continue };
        let b_pocket = pocket_by_ship
            .get(&b.id)
            .copied()
            .or_else(|| (60_000_000..100_000_000).contains(&b.id).then_some(b.id / 100));
        if is_suppressor_target_type(t) {
            for &(spocket, spos, srange, sdmg) in &suppressors {
                if (spocket.is_none() || b_pocket.is_none() || spocket == b_pocket) && b.position.distance(spos) <= srange {
                    if let Ok(Some((_, destroyed, _))) = sys_handle.apply_damage(b.id, sdmg).await {
                        if destroyed {
                            killed_targets.push(b.id);
                        }
                    }
                    damaged_count += 1;
                    if killed_targets.last() == Some(&b.id) {
                        break;
                    }
                }
            }
        }

        if is_tracking_pylon_beneficiary(t) && !killed_targets.contains(&b.id) {
            let mut desired_mult = 1.0_f64;
            for &(ppocket, ppos, prange, pmult) in &tracking_pylons {
                if (ppocket.is_none() || b_pocket.is_none() || ppocket == b_pocket)
                    && b.position.distance(ppos) <= prange
                    && pmult > desired_mult
                {
                    desired_mult = pmult;
                }
            }
            if let Ok(Some(mut cs)) = sys_handle.get_combat_state(b.id).await {
                if (cs.tracking_speed_multiplier - desired_mult).abs() > 1e-6 {
                    cs.tracking_speed_multiplier = desired_mult;
                    let _ = sys_handle.set_combat_state(b.id, cs).await;
                }
            }
            if desired_mult > 1.0 {
                tracking_buffed_count += 1;
            }
        }
    }
    if !killed_targets.is_empty() {
        crate::services::combat_crimewatch::remove_extended_npcs(ctx, sys_id, &killed_targets);
        let drone_kill_ids = killed_targets.clone();
        let _ = sys_handle
            .mutate_active_drones(move |drones, _, _| {
                let mut dirty = false;
                for kid in drone_kill_ids {
                    if drones.remove(&kid).is_some() && kid > 0 {
                        dirty = true;
                    }
                }
                (dirty, ())
            })
            .await;
        for kid in killed_targets {
            let _ = crate::services::pve_special_sites_abyssal::on_abyssal_room_npc_destroyed_core(
                &ctx.systems,
                &ctx.db,
                sys_id,
                kid,
            )
            .await;
        }
    }
    (damaged_count, tracking_buffed_count)
}

/// Removes active scanner probes that have strayed beyond their owner's 75 km Abyssal room boundary.
pub fn prune_out_of_bounds_abyssal_probes(ctx: &ServerContext, sys_id: SolarSystemId) {
    if !(32_000_001..=32_999_999).contains(&sys_id) {
        return;
    }
    let room_centers: HashMap<CharacterId, DVec3> = read_abyssal_state(ctx, |st| {
        st.pockets
            .values()
            .filter(|p| !p.completed && !p.collapsed_destroyed)
            .map(|p| {
                let z = (p.current_room.saturating_sub(1) as f64) * 50_000.0;
                (p.character_id, DVec3::from_array(p.grid_offset) + DVec3::new(0.0, 0.0, z))
            })
            .collect()
    });
    let removed_probes: Vec<i64> = ctx.systems.mutate_scanner_probes_for_system_sync(sys_id, move |probes| {
        let mut removed = Vec::new();
        probes.retain(|&pid, pr| {
            if pid <= 0 || pr.solar_system_id != sys_id {
                return true;
            }
            let center = room_centers.get(&pr.owner_char_id).copied().unwrap_or(DVec3::ZERO);
            let outside = DVec3::from_array(pr.position).distance(center) > ABYSSAL_ROOM_BOUNDARY_RADIUS_M;
            if outside {
                removed.push(pid);
            }
            !outside
        });
        removed
    });
    if !removed_probes.is_empty() {
        crate::services::space_probe_scanning::sync_scanner_probes_to_db(ctx);
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            for pid in removed_probes {
                handle.try_remove_ball(pid);
            }
        }
    }
}

/// Real-time 1 Hz tick evaluation of Abyssal hazard clouds, automated pylons, force-decloak, and per-ship 75 km boundary damage.
/// Returns any ball IDs destroyed by Deviant Automata Suppressors (or Abyssal boundaries when stepped) during this tick.
/// Standalone/test wrapper that executes collected post-unlock ops immediately (`assert_no_actor_locks_before_db_tx`).
pub fn step_abyssal_hazards_and_pylons_in_ballpark(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
) -> Vec<i64> {
    let mut ops = PostUnlockOps::default();
    let res = step_abyssal_hazards_and_pylons_in_ballpark_with_options(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        false,
        None,
        None,
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        sde_opt,
        ops,
        Some(ballpark),
        None,
    );
    res
}

#[cfg(test)]
pub(crate) fn step_abyssal_hazards_and_pylons_in_ballpark_for_tick(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
) -> Vec<i64> {
    let mut ops = PostUnlockOps::default();
    let res = step_abyssal_hazards_and_pylons_in_ballpark_for_tick_collecting(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        None,
        None,
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        sde_opt,
        ops,
        Some(ballpark),
        None,
    );
    res
}

pub(crate) fn on_abyssal_boundary_death_hook(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    victim_char_id: CharacterId,
    destroyed_ship_id: i64,
    ejected_capsule_id: Option<i64>,
) {
    if victim_char_id <= 0 {
        return;
    }
    let mut final_cleanup: Option<(SolarSystemId, Vec<i64>, Vec<i64>)> = None;
    ctx.db.with_mut_snapshot(|snap| {
        let carried_tick = snap.abyssal_state.boundary_ticks.remove(&-destroyed_ship_id);
        if let (Some(t_count), Some(cap_id)) = (carried_tick, ejected_capsule_id) {
            snap.abyssal_state.boundary_ticks.insert(cap_id, t_count);
        }

        let Some(existing_room) = snap
            .abyssal_state
            .pockets
            .get(&victim_char_id)
            .filter(|p| !p.completed && !p.collapsed_destroyed && p.abyssal_solar_system_id == solar_system_id)
            .map(|p| (p.pocket_id, p.current_room))
        else {
            return;
        };

        if let Some(cap_id) = ejected_capsule_id {
            let (pid, rnum) = existing_room;
            if let Some(p) = snap.abyssal_state.pockets.get_mut(&victim_char_id) {
                p.ship_id = cap_id;
                if !p.fleet_ship_ids.contains(&cap_id) {
                    p.fleet_ship_ids.push(cap_id);
                }
            }
            for other in snap.abyssal_state.pockets.values_mut().filter(|o| o.pocket_id == pid) {
                other.ship_room.remove(&destroyed_ship_id);
                other.ship_room.insert(cap_id, rnum);
            }
        } else {
            snap.sp6_lifecycle.abyssal_sessions.remove(&victim_char_id);
            let p_info = snap.abyssal_state.pockets.get_mut(&victim_char_id).map(|p| {
                p.collapsed_destroyed = true;
                p.completed = true;
                let npcs: Vec<i64> = p
                    .rooms
                    .iter()
                    .flat_map(|r| r.npc_ball_ids.iter().copied())
                    .collect();
                (p.pocket_id, p.origin_solar_system_id, p.trace_ball_id, npcs)
            });
            let mut caches_to_purge: Vec<i64> = Vec::new();
            if let Some((pid, origin_sys, bound_tid, npcs)) = p_info {
                let any_other_alive = snap.abyssal_state.pockets.values().any(|other| {
                    other.pocket_id == pid && !other.completed && !other.collapsed_destroyed
                });
                if !any_other_alive {
                    let mut trace_ids = Vec::new();
                    if bound_tid > 0 {
                        trace_ids.push(bound_tid);
                    }
                    snap.abyssal_state.traces.retain(|&tid, t| {
                        if t.pocket_id == Some(pid) || (bound_tid > 0 && tid == bound_tid) {
                            if !trace_ids.contains(&tid) {
                                trace_ids.push(tid);
                            }
                            false
                        } else {
                            true
                        }
                    });
                    let mut room_balls = npcs;
                    for r in 1..=3_i64 {
                        let mid = 1_895_000_000 + pid * 10 + r;
                        let cid_b = 1_896_000_000 + pid * 10 + r;
                        let sid_b = cid_b + 500_000;
                        room_balls.extend([mid, cid_b, sid_b]);
                        caches_to_purge.extend([cid_b, sid_b]);
                        for c in 1..=3_i64 {
                            room_balls.push(1_898_000_000 + pid * 100 + r * 10 + c);
                        }
                        for py in 1..=5_i64 {
                            room_balls.push(1_899_000_000 + pid * 100 + r * 10 + py);
                        }
                    }
                    final_cleanup = Some((origin_sys, trace_ids, room_balls));
                }
            }
            if !caches_to_purge.is_empty() {
                for &c_id in &caches_to_purge {
                    snap.items.remove(&c_id);
                    snap.item_positions.remove(&c_id);
                }
                snap.items.retain(|_, it| !caches_to_purge.contains(&it.location_id));
            }
            if let Some((dock_id, race_id, active_ship_id, sys_now)) = snap
                .characters
                .get(&victim_char_id)
                .and_then(|ch| {
                    ch.station_id
                        .or(ch.structure_id)
                        .map(|did| (did, ch.race_id, ch.active_ship_id, ch.solar_system_id))
                })
            {
                let respawned_in_pod = !(32_000_000..=32_999_999).contains(&sys_now)
                    && snap
                        .items
                        .get(&active_ship_id)
                        .is_some_and(|ship| ship.type_id == 670 && ship.location_id == dock_id);
                if respawned_in_pod {
                    let corvette_id = spawn_faction_corvette_in_snap(
                        snap,
                        Some(&ctx.sde),
                        victim_char_id,
                        dock_id,
                        race_id,
                    );
                    let _ = crate::router::apply_character_transition_in_snap(
                        snap,
                        &ctx.sde,
                        victim_char_id,
                        crate::router::TransitionLocation::KeepCurrent,
                        Some(corvette_id),
                        false,
                        false,
                    );
                }
            }
        }
    });

    if let Some((origin_sys, trace_ids, room_balls)) = final_cleanup {
        if let Some(sys_h) = ctx.systems.get_handle(solar_system_id) {
            for rbid in room_balls {
                let _ = sys_h.remove_ball_sync(rbid);
            }
        }
        if origin_sys != solar_system_id {
            if let Some(origin_h) = ctx.systems.get_handle(origin_sys) {
                for tid in trace_ids {
                    let _ = origin_h.remove_ball_sync(tid);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "pve_abyssal_pylons_tests.rs"]
mod pve_abyssal_pylons_tests;
