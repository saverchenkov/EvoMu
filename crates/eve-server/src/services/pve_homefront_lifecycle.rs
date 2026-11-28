//! `pve_homefront_lifecycle` — Activation seeding and runtime materialization helpers for
//! Homefront Operations (`#1542`).

#![forbid(unsafe_code)]

use crate::services::pve_content_providers::{
    build_default_slim_meta_from_sde, ActivationBallSink,
};
use crate::services::pve_homefront_sites::{
    resolve_runtime_record_in_snap, select_homefront_site_records, HOMEFRONT_ACCEL_GATE_TYPE_ID,
    HOMEFRONT_BEACON_TYPE_ID, HOMEFRONT_SYSTEMS,
};
use crate::services::pve_special_sites::PveSpecialSitesRegistry;
use crate::services::pve_special_sites_ops::is_homefront_exordium_system;
use crate::system_actor::{SystemHandle, SystemRegistry};
use eve_db::{HomefrontRuntimeRecord, WorldRepository};
use eve_destiny::{Ball, CombatState, MovementMode};
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;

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
    let eligible_for_new_seed =
        HOMEFRONT_SYSTEMS.contains(&sys_id) || is_homefront_exordium_system(sde, sys_id);
    let candidate_records = if eligible_for_new_seed {
        select_homefront_site_records(sde, sys_id)
    } else {
        Vec::new()
    };

    let (needs_reg_insert, has_unresolved, mut active_recs) = db.with_snapshot(|snap| {
        let needs_reg_insert = eligible_for_new_seed
            && !snap.pve_special_sites.homefront_sites.contains_key(&sys_id)
            && !candidate_records.is_empty();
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
        for rt in snap.dungeon_runtime.homefront_runtimes.values() {
            if rt.solar_system_id == sys_id
                && !rt.completed
                && !rt.failed
                && !recs.iter().any(|existing| existing.instance_id == rt.instance_id)
            {
                recs.push(rt.clone());
            }
        }
        (needs_reg_insert, has_unresolved, recs)
    });

    if needs_reg_insert || has_unresolved {
        active_recs = db.with_mut_snapshot(|snap| {
            if eligible_for_new_seed && !snap.pve_special_sites.homefront_sites.contains_key(&sys_id) {
                seed_homefront_records_for_system_in_reg(
                    sde,
                    &mut snap.pve_special_sites,
                    sys_id,
                );
            }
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
            for rt in snap.dungeon_runtime.homefront_runtimes.values() {
                if rt.solar_system_id == sys_id
                    && !rt.completed
                    && !rt.failed
                    && !recs.iter().any(|existing| existing.instance_id == rt.instance_id)
                {
                    recs.push(rt.clone());
                }
            }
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
