//! `pve_homefront_lifecycle` — Activation seeding and runtime materialization helpers for
//! Homefront Operations (`#1542`).

#![forbid(unsafe_code)]

use crate::services::pve_content_providers::{
    build_default_slim_meta_from_sde, ActivationBallSink,
};
use crate::services::pve_homefront_sites::{
    allocate_next_homefront_instance_id_in_snap, build_runtime_record_in_snap,
    is_highsec_empire_system, next_available_homefront_slot_idx_in_snap,
    resolve_runtime_record_in_snap, select_homefront_site_records, HOMEFRONT_ACCEL_GATE_TYPE_ID,
    HOMEFRONT_BEACON_TYPE_ID,
};
use crate::services::pve_special_sites::PveSpecialSitesRegistry;
use crate::services::pve_special_sites_ops::{
    resolve_homefront_archetype_blueprint, resolve_sde_homefront_templates_for_system,
};
use crate::system_actor::{SystemHandle, SystemRegistry};
use eve_db::{HomefrontRuntimeRecord, HomefrontSiteRecord, WorldRepository, WorldStateSnapshot};
use eve_destiny::{Ball, CombatState, MovementMode};
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;

fn append_active_system_runtimes(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    recs: &mut Vec<HomefrontRuntimeRecord>,
) {
    for rt in snap.dungeon_runtime.homefront_runtimes.values() {
        if rt.solar_system_id == sys_id
            && !rt.completed
            && !rt.failed
            && !recs.iter().any(|existing| existing.instance_id == rt.instance_id)
        {
            recs.push(rt.clone());
        }
    }
}

pub(crate) fn seed_homefront_records_for_system_in_reg(
    sde: &SdeRegistry,
    reg: &mut PveSpecialSitesRegistry,
    sys_id: SolarSystemId,
) {
    if reg.homefront_sites.contains_key(&sys_id) {
        return;
    }
    let records = select_homefront_site_records(sde, sys_id);
    reg.homefront_sites.insert(sys_id, records);
}

/// Reseeds replacement Homefront sites in `sys_id` up to `target_count` using monotonically
/// allocated `snap.dungeon_runtime.next_instance_id` after completed/failed site cleanup.
pub(crate) fn reseed_homefront_sites_for_system_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    target_count: usize,
) -> Vec<HomefrontRuntimeRecord> {
    if !is_highsec_empire_system(sde, sys_id) {
        return Vec::new();
    }
    let templates = resolve_sde_homefront_templates_for_system(sde, sys_id);
    if templates.is_empty() {
        return Vec::new();
    }

    // Materialize surviving unmaterialized siblings before slot indices shift.
    let sibling_ids: Vec<i64> = snap
        .pve_special_sites
        .homefront_sites
        .get(&sys_id)
        .map(|list| {
            list.iter()
                .filter(|s| {
                    !s.completed
                        && !snap
                            .dungeon_runtime
                            .homefront_runtimes
                            .contains_key(&s.instance_id)
                })
                .map(|s| s.instance_id)
                .collect()
        })
        .unwrap_or_default();
    for sib_id in sibling_ids {
        let _ = resolve_runtime_record_in_snap(snap, sde, sib_id);
    }

    let active_in_sites: Vec<i64> = snap
        .pve_special_sites
        .homefront_sites
        .get(&sys_id)
        .map(|list| {
            list.iter()
                .filter(|s| {
                    !s.completed
                        && snap
                            .dungeon_runtime
                            .homefront_runtimes
                            .get(&s.instance_id)
                            .is_none_or(|rt| !rt.completed && !rt.failed)
                })
                .map(|s| s.instance_id)
                .collect()
        })
        .unwrap_or_default();
    let mut existing_dungeons: Vec<u32> = snap
        .pve_special_sites
        .homefront_sites
        .get(&sys_id)
        .map(|list| {
            list.iter()
                .filter(|s| active_in_sites.contains(&s.instance_id))
                .map(|s| s.dungeon_id)
                .collect()
        })
        .unwrap_or_default();
    let mut active_count = active_in_sites.len();
    for rt in snap.dungeon_runtime.homefront_runtimes.values() {
        if rt.solar_system_id == sys_id
            && !rt.completed
            && !rt.failed
            && !active_in_sites.contains(&rt.instance_id)
        {
            active_count += 1;
            existing_dungeons.push(rt.blueprint.dungeon_id);
        }
    }

    let mut seeded = Vec::new();
    while active_count < target_count {
        let slot_idx = next_available_homefront_slot_idx_in_snap(snap, sys_id);
        let instance_id = allocate_next_homefront_instance_id_in_snap(snap);
        let base_idx = ((sys_id as usize).wrapping_add(instance_id.unsigned_abs() as usize))
            % templates.len();
        let chosen = (0..templates.len())
            .map(|off| &templates[(base_idx + off) % templates.len()])
            .find(|t| !existing_dungeons.contains(&t.dungeon_id))
            .unwrap_or(&templates[base_idx]);
        let bp = resolve_homefront_archetype_blueprint(
            sde,
            chosen.dungeon_id,
            &chosen.dungeon_name,
            sys_id,
            chosen.difficulty,
        );
        let site_rec = HomefrontSiteRecord {
            instance_id,
            dungeon_id: chosen.dungeon_id,
            dungeon_name: chosen.dungeon_name.clone(),
            solar_system_id: sys_id,
            optimal_fleet_size: bp.optimal_fleet_size,
            base_pilot_isk: bp.base_pilot_isk,
            completed: false,
            reward_paid_isk: 0,
            boss_npc_ball_id: 1_897_700_000 + instance_id,
            boss_type_id: bp.dispatch_commander_type_id,
        };
        snap.pve_special_sites
            .homefront_sites
            .entry(sys_id)
            .or_default()
            .push(site_rec.clone());
        let rt_rec = build_runtime_record_in_snap(snap, sde, &site_rec, slot_idx);
        snap.dungeon_runtime
            .homefront_runtimes
            .insert(instance_id, rt_rec.clone());
        existing_dungeons.push(chosen.dungeon_id);
        seeded.push(rt_rec);
        active_count += 1;
    }
    seeded
}

fn outer_entry_tethered_combat_state() -> CombatState {
    CombatState {
        is_tethered: true,
        shield_hp: 100_000.0,
        max_shield_hp: 100_000.0,
        armor_hp: 100_000.0,
        max_armor_hp: 100_000.0,
        structure_hp: 100_000.0,
        max_structure_hp: 100_000.0,
        ..CombatState::default()
    }
}

pub(crate) fn seed_homefront_sites_in_activation(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &SdeRegistry,
    db: &WorldRepository,
) {
    if !target.db_read_safe() {
        return;
    }

    let sys_id = target.solar_system_id();
    let (has_unresolved, mut active_recs) = db.with_snapshot(|snap| {
        let mut has_unresolved = false;
        let mut recs: Vec<HomefrontRuntimeRecord> = Vec::new();
        if let Some(list) = snap.pve_special_sites.homefront_sites.get(&sys_id) {
            for site in list {
                if site.completed {
                    continue;
                }
                if let Some(rt) = snap.dungeon_runtime.homefront_runtimes.get(&site.instance_id) {
                    if !rt.completed && !rt.failed {
                        recs.push(rt.clone());
                    }
                } else {
                    has_unresolved = true;
                }
            }
        }
        append_active_system_runtimes(snap, sys_id, &mut recs);
        (has_unresolved, recs)
    });

    if !has_unresolved && active_recs.is_empty() {
        return;
    }

    if has_unresolved {
        active_recs = db.with_mut_snapshot(|snap| {
            let site_ids: Vec<i64> = snap
                .pve_special_sites
                .homefront_sites
                .get(&sys_id)
                .map(|list| {
                    list.iter()
                        .filter(|s| !s.completed)
                        .map(|s| s.instance_id)
                        .collect()
                })
                .unwrap_or_default();
            let mut recs = Vec::new();
            for inst_id in site_ids {
                if let Some(rec) = resolve_runtime_record_in_snap(snap, sde, inst_id) {
                    if !rec.completed && !rec.failed {
                        recs.push(rec.clone());
                    }
                }
            }
            append_active_system_runtimes(snap, sys_id, &mut recs);
            recs
        });
    }

    for rec in active_recs {
        spawn_homefront_outer_entry_in_seed_ctx(target, &rec);
    }
}

fn outer_entry_specs(rec: &HomefrontRuntimeRecord) -> [(i64, u32, DVec3, f64, f64); 2] {
    let pos = DVec3::from_array(rec.site_position);
    [
        (
            rec.outer_beacon_ball_id,
            HOMEFRONT_BEACON_TYPE_ID,
            pos,
            1_000_000.0,
            150.0,
        ),
        (
            rec.outer_gate_ball_id,
            HOMEFRONT_ACCEL_GATE_TYPE_ID,
            pos + DVec3::new(500.0, 0.0, 0.0),
            5_000_000.0,
            250.0,
        ),
    ]
}

fn spawn_homefront_outer_entry_in_seed_ctx(
    target: &mut ActivationBallSink<'_, '_>,
    rec: &HomefrontRuntimeRecord,
) {
    let cs = outer_entry_tethered_combat_state();
    for (ball_id, type_id, position, mass, radius) in outer_entry_specs(rec) {
        if !target.has_ball(ball_id) {
            target.claim_special_site_ball(ball_id);
            target.spawn_ball_with_combat(
                Ball {
                    id: ball_id,
                    type_id,
                    position,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass,
                    radius,
                    speed_fraction: 0.0,
                    mode: MovementMode::Rigid,
                },
                cs.clone(),
            );
        }
    }
}

pub(crate) fn spawn_homefront_outer_entry_into_handle(
    systems: &SystemRegistry,
    sys_h: &SystemHandle,
    sde: &SdeRegistry,
    rec: &HomefrontRuntimeRecord,
) {
    let view = sys_h.view();
    let cs = outer_entry_tethered_combat_state();
    for (ball_id, type_id, position, mass, radius) in outer_entry_specs(rec) {
        if !view.balls.contains_key(&ball_id) {
            systems.claim_special_site_ball(rec.solar_system_id, ball_id);
            sys_h.try_spawn_ball_with_meta(
                Ball {
                    id: ball_id,
                    type_id,
                    position,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass,
                    radius,
                    speed_fraction: 0.0,
                    mode: MovementMode::Rigid,
                },
                cs.clone(),
                build_default_slim_meta_from_sde(sde, type_id),
            );
        }
    }
}
