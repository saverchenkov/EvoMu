//! Pure in-actor NPC combat, EWAR, weapon hit/FX, and world-effect helpers owned by
//! `system_actor` (`#1681` Track 3d-5).
//!
//! Moved downward from `combat::{npc_ai, npc_ai_weapons_loot}` and
//! `services::{combat_npc_ai, security_mgr}` so `system_actor/ball_ops.rs` executes NPC
//! combat steps without upward `runtime -> world-sim` or `runtime -> platform` references,
//! while the original upper-layer modules re-export these items for source compatibility.

#![forbid(unsafe_code)]

use super::npc_tactical_state_types::{
    AiDamageAction, EdencomHostilityMeta, ExtendedNpcEntity, ExtendedNpcWeaponRuntime, ModeUpdate,
    NpcAiWorldEffectsOutput, NpcWeaponKind,
};
use super::tactical_ballpark_helpers::NON_COMBATANT_CONTAINER_GROUPS;
use crate::rng::MechanicRng;
use eve_destiny::{Ball, Ballpark, DamageVector, DestinyEvent, MovementMode, SpecialFxWireMeta};
use eve_sde::classification::{cat_ids, group_ids};
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::{HashMap, HashSet};

const TYPE_ZARZAKH_GATE_GUN: u32 = 79_183;
const TYPE_COUNTER_INSURGENCY_SENTRY: u32 = 79_507;
const TYPE_EDENCOM_EXCLUDED_NON_COMBATANT: u32 = 26_468;

/// Shared SDE-driven Target Painter (`attr 2524` range, `attr 554` sig boost) + ECM
/// (`attr 2532` range, `attr 2822` duration) application for gate/counter-insurgency sentries.
fn apply_sde_tp_and_ecm_ewar(
    sde: &SdeRegistry,
    primary_type_id: u32,
    fallback_type_id: Option<u32>,
    default_ecm_ms: f64,
    min_ecm_dur_s: f64,
    bp: &mut Ballpark,
    target_id: i64,
    target_radius: f64,
    dist: f64,
) {
    let gun_type = sde
        .types
        .get(&primary_type_id)
        .or_else(|| fallback_type_id.and_then(|fid| sde.types.get(&fid)));
    let attr = |aid: u16, def: f64| {
        gun_type
            .and_then(|t| t.default_attributes.get(&aid).copied())
            .unwrap_or(def)
    };
    let tp_range = attr(2524, 250_000.0);
    let tp_sig_pct = attr(554, 50.0);
    let ecm_range = attr(2532, 75_000.0);
    let ecm_dur_s = (attr(2822, default_ecm_ms) / 1_000.0).max(min_ecm_dur_s);
    if dist <= tp_range {
        if let Some(t_cs) = bp.combat_states.get_mut(&target_id) {
            if t_cs.base_signature_radius.is_none() {
                t_cs.base_signature_radius = Some(if t_cs.signature_radius > 0.0 {
                    t_cs.signature_radius
                } else {
                    target_radius.max(35.0)
                });
            }
            t_cs.tp_sig_multiplier = Some(1.0 + tp_sig_pct / 100.0);
        }
        bp.recompute_ball_attributes(target_id);
    }
    if dist <= ecm_range && ecm_dur_s > 0.0 {
        bp.apply_ecm_jam(target_id, ecm_dur_s);
        bp.clear_target_locks(target_id);
    }
}

/// Applies Zarzakh gate gun Target Painter and ECM EWAR directly in `Ballpark`.
pub(crate) fn apply_zarzakh_gate_gun_ewar(
    sde: &SdeRegistry,
    npc_type_id: u32,
    bp: &mut Ballpark,
    target_id: i64,
    target_radius: f64,
    dist: f64,
) {
    apply_sde_tp_and_ecm_ewar(
        sde,
        npc_type_id,
        Some(TYPE_ZARZAKH_GATE_GUN),
        15_000.0,
        5.0,
        bp,
        target_id,
        target_radius,
        dist,
    );
}

/// Applies SDE-driven Target Painter (`250 km`, `+50%` sig) and ECM (`75 km`, `5.0 s`) from a live `79_507` sentry ball.
pub fn apply_counter_insurgency_sentry_ewar(
    sde: &SdeRegistry,
    bp: &mut Ballpark,
    target_id: i64,
    target_radius: f64,
    dist: f64,
) {
    apply_sde_tp_and_ecm_ewar(
        sde,
        TYPE_COUNTER_INSURGENCY_SENTRY,
        None,
        5_000.0,
        0.0,
        bp,
        target_id,
        target_radius,
        dist,
    );
}

/// Returns whether `type_id` is an eligible combatant target for EDENCOM Vorton arc chaining.
pub(crate) fn is_edencom_arc_combatant_type(sde: &SdeRegistry, type_id: u32) -> bool {
    if type_id == TYPE_EDENCOM_EXCLUDED_NON_COMBATANT {
        return false;
    }
    sde.types.get(&type_id).is_none_or(|t| {
        !NON_COMBATANT_CONTAINER_GROUPS.contains(&t.group_id)
            && matches!(
                t.category_id,
                cat_ids::SHIP | cat_ids::ENTITY | cat_ids::DRONE | cat_ids::STRUCTURE | cat_ids::FIGHTER
            )
    })
}

/// Records wire metadata and emits an active `OnSpecialFX` destiny event for an NPC attack.
pub(crate) fn emit_npc_special_fx(
    bp: &mut Ballpark,
    attacker_id: i64,
    target_id: i64,
    module_type_id: Option<u32>,
    other_type_id: Option<u32>,
    fx_guid: String,
    cycle_duration_s: f64,
) {
    bp.insert_special_fx_meta(
        (attacker_id, None, fx_guid.clone()),
        SpecialFxWireMeta {
            module_type_id,
            target_id: Some(target_id),
            other_type_id,
            is_offensive: true,
            duration_ms: Some(cycle_duration_s * 1000.0),
            repeat: Some(1),
        },
    );
    bp.emit_event(
        Some(attacker_id),
        DestinyEvent::OnSpecialFX {
            ball_id: attacker_id,
            module_id: None,
            guid: fx_guid,
            is_active: true,
        },
    );
}

/// Resolves live target signature radius, respecting active Target Painter/cloud overrides.
pub(crate) fn resolve_live_target_sig_radius(
    bp: &Ballpark,
    target_sig_radii: &HashMap<i64, f64>,
    target_id: i64,
    tgt_ball: &Ball,
) -> f64 {
    if let Some(cs) = bp.combat_states.get(&target_id) {
        if (cs.base_signature_radius.is_some() || cs.tp_sig_multiplier.is_some())
            && cs.signature_radius > 0.0
        {
            return cs.signature_radius.max(1.0);
        }
    }
    target_sig_radii
        .get(&target_id)
        .copied()
        .filter(|&s| s > 0.0)
        .or_else(|| {
            bp.combat_states
                .get(&target_id)
                .map(|cs| cs.signature_radius)
                .filter(|&s| s > 0.0)
        })
        .unwrap_or_else(|| tgt_ball.radius.max(25.0))
}

/// Evaluates an NPC turret shot in `Ballpark` using live velocities, tracking, signature, and `mechanic_rng`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_npc_turret_shot_with_rng(
    mechanic_rng: &MechanicRng,
    bp: &Ballpark,
    target_sig_radii: &HashMap<i64, f64>,
    attacker_id: i64,
    target_id: i64,
    shot_damage: DamageVector,
    optimal_range: f64,
    falloff_range: f64,
    tracking_speed: f64,
    sig_resolution: f64,
    max_effective_range: f64,
) -> Option<(DamageVector, bool)> {
    let (atk_ball, tgt_ball) = (bp.balls.get(&attacker_id)?, bp.balls.get(&target_id)?);
    let surface_dist = atk_ball.surface_distance(tgt_ball);
    if surface_dist > max_effective_range {
        return None;
    }
    let omega = crate::formulas::turret_angular_velocity(
        atk_ball.position,
        atk_ball.velocity,
        tgt_ball.position,
        tgt_ball.velocity,
    );
    let tracking_mult = bp
        .combat_states
        .get(&attacker_id)
        .map(|cs| cs.tracking_speed_multiplier)
        .filter(|&m| m > 0.0)
        .unwrap_or(1.0);
    let target_sig = resolve_live_target_sig_radius(bp, target_sig_radii, target_id, tgt_ball);
    let p_hit = crate::formulas::turret_chance_to_hit_with_res(
        omega,
        (tracking_speed * tracking_mult).max(1e-6),
        sig_resolution,
        target_sig,
        surface_dist,
        optimal_range,
        falloff_range,
    );
    let roll_u = mechanic_rng.try_unit_f64().unwrap_or(0.5);
    Some(crate::formulas::turret_shot_damage(
        shot_damage,
        p_hit,
        roll_u,
    ))
}

/// Evaluates an NPC missile or Vorton projector hit in `Ballpark` using target signature and speed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_npc_missile_or_vorton_hit(
    bp: &Ballpark,
    target_sig_radii: &HashMap<i64, f64>,
    attacker_id: i64,
    target_id: i64,
    base_damage: DamageVector,
    max_range: f64,
    explosion_radius: f64,
    explosion_velocity: f64,
    drf: f64,
) -> Option<DamageVector> {
    let (atk_ball, tgt_ball) = (bp.balls.get(&attacker_id)?, bp.balls.get(&target_id)?);
    if atk_ball.surface_distance(tgt_ball) > max_range {
        return None;
    }
    let target_sig = resolve_live_target_sig_radius(bp, target_sig_radii, target_id, tgt_ball);
    let factor = crate::formulas::missile_damage_factor(
        target_sig,
        tgt_ball.velocity.length(),
        explosion_radius,
        explosion_velocity,
        drf,
    );
    Some(base_damage.scaled(factor))
}

fn combat_state_ratios(bp: &Ballpark, tid: i64) -> (f64, f64, f64) {
    bp.combat_states
        .get(&tid)
        .map(|cs| {
            (
                (cs.shield_hp / cs.max_shield_hp.max(1.0)).clamp(0.0, 1.0),
                (cs.armor_hp / cs.max_armor_hp.max(1.0)).clamp(0.0, 1.0),
                (cs.structure_hp / cs.max_structure_hp.max(1.0)).clamp(0.0, 1.0),
            )
        })
        .unwrap_or((0.0, 0.0, 0.0))
}

/// Applies pre-planned NPC movement mode updates and damage actions directly inside `Ballpark`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_npc_ai_world_effects_in_actor(
    bp: &mut Ballpark,
    mechanic_rng: &MechanicRng,
    target_sigs: &HashMap<i64, f64>,
    mode_updates: Vec<ModeUpdate>,
    dmg_actions: Vec<AiDamageAction>,
) -> NpcAiWorldEffectsOutput {
    let mut damaged_target_ids: Vec<i64> = Vec::with_capacity(dmg_actions.len());
    let mut destroyed_balls: Vec<(i64, i64, Ball)> = Vec::new();
    let mut applied_hits: Vec<(i64, u32, i64, f64, bool, f64, f64, f64)> = Vec::new();

    for upd in mode_updates {
        if matches!(upd.mode, MovementMode::Follow { .. })
            && upd.speed_fraction > 0.0
            && !bp.is_immobile_structure_or_static(upd.ball_id)
        {
            if let Some(b) = bp.balls.get_mut(&upd.ball_id) {
                b.speed_fraction = upd.speed_fraction.clamp(0.0, 1.0);
            }
        }
        let _ = bp.set_mode(upd.ball_id, upd.mode);
        let needs_speed_update = bp
            .balls
            .get(&upd.ball_id)
            .is_some_and(|b| (b.speed_fraction - upd.speed_fraction).abs() >= 1e-6);
        if needs_speed_update {
            let _ = bp.set_speed_fraction(upd.ball_id, upd.speed_fraction);
        }
    }
    for action in dmg_actions {
        let (
            attacker_id,
            npc_type_id,
            tid,
            module_type_id,
            other_type_id,
            fx_guid,
            cycle_duration_s,
            resolved_dmg,
            is_wrecking,
        ) = match action {
            AiDamageAction::Synthetic {
                attacker_id,
                npc_type_id,
                target_id,
                dmg,
            } => {
                if !bp.balls.contains_key(&attacker_id) || !bp.balls.contains_key(&target_id) {
                    continue;
                }
                (
                    attacker_id,
                    npc_type_id,
                    target_id,
                    None,
                    None,
                    NpcWeaponKind::Laser.fx_guid().to_string(),
                    2.0,
                    dmg,
                    false,
                )
            }
            AiDamageAction::Turret {
                attacker_id,
                npc_type_id,
                target_id,
                module_type_id,
                fx_guid,
                cycle_duration_s,
                shot_damage,
                optimal_range,
                falloff_range,
                tracking_speed,
                sig_resolution,
                max_effective_range,
            } => {
                let Some((dmg, wreck)) = evaluate_npc_turret_shot_with_rng(
                    mechanic_rng,
                    bp,
                    target_sigs,
                    attacker_id,
                    target_id,
                    shot_damage,
                    optimal_range,
                    falloff_range,
                    tracking_speed,
                    sig_resolution,
                    max_effective_range,
                ) else {
                    continue;
                };
                (
                    attacker_id,
                    npc_type_id,
                    target_id,
                    module_type_id,
                    None,
                    fx_guid,
                    cycle_duration_s,
                    dmg,
                    wreck,
                )
            }
            AiDamageAction::Vorton {
                attacker_id,
                npc_type_id,
                target_id,
                module_type_id,
                fx_guid,
                cycle_duration_s,
                shot_damage,
                optimal_range,
                explosion_radius,
                explosion_velocity,
                drf,
            } => {
                let Some(dmg) = evaluate_npc_missile_or_vorton_hit(
                    bp,
                    target_sigs,
                    attacker_id,
                    target_id,
                    shot_damage,
                    optimal_range,
                    explosion_radius,
                    explosion_velocity,
                    drf,
                ) else {
                    continue;
                };
                (
                    attacker_id,
                    npc_type_id,
                    target_id,
                    module_type_id,
                    None,
                    fx_guid,
                    cycle_duration_s,
                    dmg,
                    false,
                )
            }
            AiDamageAction::Missile {
                attacker_id,
                npc_type_id,
                target_id,
                missile_type_id,
                fx_guid,
                cycle_duration_s,
                volley_damage,
                max_flight_range,
                explosion_radius,
                explosion_velocity,
                drf,
            } => {
                let Some(dmg) = evaluate_npc_missile_or_vorton_hit(
                    bp,
                    target_sigs,
                    attacker_id,
                    target_id,
                    volley_damage,
                    max_flight_range,
                    explosion_radius,
                    explosion_velocity,
                    drf,
                ) else {
                    continue;
                };
                (
                    attacker_id,
                    npc_type_id,
                    target_id,
                    None,
                    Some(missile_type_id),
                    fx_guid,
                    cycle_duration_s,
                    dmg,
                    false,
                )
            }
        };

        damaged_target_ids.push(tid);
        emit_npc_special_fx(
            bp,
            attacker_id,
            tid,
            module_type_id,
            other_type_id,
            fx_guid,
            cycle_duration_s,
        );
        if resolved_dmg.total() > 0.0 {
            if let Some((applied, destroyed, dead_ball_opt)) =
                bp.apply_damage_to_ball(tid, resolved_dmg)
            {
                let (s_r, a_r, h_r) = combat_state_ratios(bp, tid);
                applied_hits.push((
                    attacker_id,
                    npc_type_id,
                    tid,
                    applied,
                    is_wrecking,
                    s_r,
                    a_r,
                    h_r,
                ));
                if destroyed {
                    if let Some(dead_ball) = dead_ball_opt {
                        destroyed_balls.push((attacker_id, tid, dead_ball));
                    }
                }
            }
        } else {
            let (s_r, a_r, h_r) = combat_state_ratios(bp, tid);
            applied_hits.push((attacker_id, npc_type_id, tid, 0.0, false, s_r, a_r, h_r));
        }
    }

    NpcAiWorldEffectsOutput {
        applied_hits,
        destroyed_balls,
        damaged_target_ids,
    }
}

fn apply_extended_damage_to_ball(
    bp: &mut Ballpark,
    npc_ball_id: i64,
    target_id: i64,
    dmg: DamageVector,
    destroyed_in_tick: &mut Vec<(i64, i64, Ball)>,
    homefront_damage_events: &mut Vec<(i64, i64, f64)>,
) {
    if dmg.total() <= 0.0 {
        return;
    }
    if let Some((applied, destroyed, dead_opt)) = bp.apply_damage_to_ball(target_id, dmg) {
        if applied > 0.0 {
            homefront_damage_events.push((npc_ball_id, target_id, applied));
        }
        if destroyed {
            if let Some(dead_ball) = dead_opt {
                destroyed_in_tick.push((npc_ball_id, target_id, dead_ball));
            }
        }
    }
}

fn collect_edencom_arc_hits(
    sde: &SdeRegistry,
    edencom_meta: Option<&EdencomHostilityMeta>,
    npc: &ExtendedNpcEntity,
    bp: &Ballpark,
    target_id: i64,
    target_pos: DVec3,
    destroyed_in_call: &HashSet<i64>,
) -> Vec<i64> {
    let candidates: Vec<(i64, DVec3)> = bp
        .balls
        .iter()
        .filter(|(&other_id, other_ball)| {
            other_id != npc.ball_id
                && other_id != target_id
                && !destroyed_in_call.contains(&other_id)
                && is_edencom_arc_combatant_type(sde, other_ball.type_id)
                && !matches!(other_ball.mode, MovementMode::Warp { .. })
                && bp.combat_states.get(&other_id).is_some_and(|cs| {
                    cs.structure_hp > 0.0 && !cs.blocks_targeted_effect()
                })
                && (npc.threat_table.contains_key(&other_id)
                    || edencom_meta
                        .is_some_and(|meta| meta.is_candidate_hostile(npc, other_id, target_id)))
        })
        .map(|(&other_id, other_ball)| (other_id, other_ball.position))
        .collect();
    crate::formulas::vorton_arc_targets_with_cap(target_id, target_pos, &candidates, 10_000.0, 5)
}

/// Executes an extended NPC weapon attack tick (Drifter doomsday, Sleeper sentry, Triglavian spool,
/// EDENCOM Vorton arc, turrets, and missiles) directly inside `Ballpark`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_extended_npc_attack_with_sde_and_rng(
    sde: &SdeRegistry,
    mechanic_rng: &MechanicRng,
    bp: &mut Ballpark,
    npc: &mut ExtendedNpcEntity,
    weapon_rt: &mut ExtendedNpcWeaponRuntime,
    target_id: i64,
    target_sig_radii: &HashMap<i64, f64>,
    is_capital_target: bool,
    sleeper_sentry_can_fire: bool,
    edencom_meta: Option<&EdencomHostilityMeta>,
    destroyed_in_call: &HashSet<i64>,
    destroyed_in_tick: &mut Vec<(i64, i64, Ball)>,
    homefront_damage_events: &mut Vec<(i64, i64, f64)>,
) -> bool {
    let nid = npc.ball_id;
    // Standard Drifter battleships fire boss doomsday once overshield depletes;
    // Drifter Reinforcements cruisers (Circadian Seekers, group 1956) do not.
    let is_doomsday_drifter_variant = sde
        .types
        .get(&npc.type_id)
        .is_none_or(|t| t.group_id != group_ids::DRIFTER_REINFORCEMENTS);
    if npc.archetype == "Drifter" && npc.drifter_overshield_hp > 0.0 {
        if let Some(ncs) = bp.combat_states.get(&nid) {
            let lost = (ncs.max_shield_hp - ncs.shield_hp).max(0.0)
                + (ncs.max_armor_hp - ncs.armor_hp).max(0.0)
                + (ncs.max_structure_hp - ncs.structure_hp).max(0.0);
            if lost >= npc.drifter_overshield_hp {
                npc.drifter_overshield_hp = 0.0;
            }
        }
    }

    if !bp.balls.contains_key(&nid) || !bp.balls.contains_key(&target_id) {
        weapon_rt.decay_cooldowns(1.0);
        return false;
    }

    let drifter_doomsday = npc.archetype == "Drifter"
        && is_doomsday_drifter_variant
        && npc.drifter_overshield_hp <= 0.0
        && !npc.drifter_doomsday_fired;
    if drifter_doomsday {
        npc.drifter_doomsday_fired = true;
        weapon_rt.decay_cooldowns(1.0);
        let fx_guid = weapon_rt
            .profile
            .turret
            .as_ref()
            .map(|t| t.fx_guid.clone())
            .unwrap_or_else(|| NpcWeaponKind::Laser.fx_guid().to_string());
        emit_npc_special_fx(bp, nid, target_id, None, None, fx_guid, 5.0);
        apply_extended_damage_to_ball(
            bp,
            nid,
            target_id,
            DamageVector::new(2_500.0, 2_500.0, 2_500.0, 2_500.0),
            destroyed_in_tick,
            homefront_damage_events,
        );
        return true;
    }

    if npc.archetype == "SleeperSentry" && !sleeper_sentry_can_fire {
        weapon_rt.decay_cooldowns(1.0);
        return false;
    }

    if weapon_rt.uses_synthetic_legacy {
        weapon_rt.decay_cooldowns(1.0);
        let mut cycle_dmg = npc.damage_vector;
        if npc.archetype == "Triglavian" {
            let mult = 1.0 + (npc.entropic_cycles as f64 * 0.10).min(1.50);
            cycle_dmg = cycle_dmg.scaled(mult);
            npc.entropic_cycles = npc.entropic_cycles.saturating_add(1);
        } else if npc.archetype == "Sleeper" && is_capital_target {
            cycle_dmg = cycle_dmg.scaled(2.5);
        } else if npc.archetype.eq_ignore_ascii_case("Edencom") {
            if let Some(target_pos) = bp.balls.get(&target_id).map(|b| b.position) {
                let hits = collect_edencom_arc_hits(
                    sde,
                    edencom_meta,
                    npc,
                    bp,
                    target_id,
                    target_pos,
                    destroyed_in_call,
                );
                for arc_id in hits.into_iter().skip(1) {
                    apply_extended_damage_to_ball(
                        bp,
                        nid,
                        arc_id,
                        npc.damage_vector.scaled(0.5),
                        destroyed_in_tick,
                        homefront_damage_events,
                    );
                }
            }
        }
        let fx_guid = match npc.archetype.as_str() {
            "Triglavian" => NpcWeaponKind::TriglavianBeam.fx_guid(),
            "EDENCOM" | "Edencom" => NpcWeaponKind::Vorton.fx_guid(),
            _ => NpcWeaponKind::Laser.fx_guid(),
        };
        emit_npc_special_fx(bp, nid, target_id, None, None, fx_guid.to_string(), 2.0);
        apply_extended_damage_to_ball(
            bp,
            nid,
            target_id,
            cycle_dmg,
            destroyed_in_tick,
            homefront_damage_events,
        );
        return true;
    }

    let Some(surface_dist) = bp
        .balls
        .get(&nid)
        .zip(bp.balls.get(&target_id))
        .map(|(a, b)| a.surface_distance(b))
    else {
        weapon_rt.decay_cooldowns(1.0);
        return false;
    };

    if npc.archetype == "SleeperSentry" {
        weapon_rt.turret_cooldown_s = 0.0;
        weapon_rt.missile_cooldown_s = 0.0;
    }

    let mut dmg_mult = if npc.archetype == "Triglavian" {
        1.0 + (npc.entropic_cycles as f64 * 0.10).min(1.50)
    } else {
        1.0
    };
    if npc.archetype == "Sleeper" && is_capital_target {
        dmg_mult *= 2.5;
    }

    let mut fired = false;

    if let Some(turret) = &weapon_rt.profile.turret {
        let max_r = turret.max_effective_range();
        if surface_dist <= max_r && turret.shot_damage.total() > 0.0 {
            let mut shots = 0_u32;
            while weapon_rt.turret_cooldown_s <= 1e-9 && shots < 16 {
                if !bp.balls.contains_key(&target_id) {
                    break;
                }
                shots += 1;
                weapon_rt.turret_cooldown_s += turret.cycle_duration_s;
                fired = true;
                emit_npc_special_fx(
                    bp,
                    nid,
                    target_id,
                    turret.gfx_type_id,
                    None,
                    turret.fx_guid.clone(),
                    turret.cycle_duration_s,
                );
                if turret.kind == NpcWeaponKind::Vorton {
                    let target_pos = bp.balls.get(&target_id).map(|b| b.position);
                    if let Some(primary_dmg) = evaluate_npc_missile_or_vorton_hit(
                        bp,
                        target_sig_radii,
                        nid,
                        target_id,
                        turret.shot_damage.scaled(dmg_mult),
                        turret.optimal_range,
                        turret.vorton_explosion_radius,
                        turret.vorton_explosion_velocity,
                        turret.vorton_drf,
                    ) {
                        apply_extended_damage_to_ball(
                            bp,
                            nid,
                            target_id,
                            primary_dmg,
                            destroyed_in_tick,
                            homefront_damage_events,
                        );
                    }
                    if npc.archetype.eq_ignore_ascii_case("Edencom") {
                        if let Some(tpos) = target_pos {
                            let hits = collect_edencom_arc_hits(
                                sde,
                                edencom_meta,
                                npc,
                                bp,
                                target_id,
                                tpos,
                                destroyed_in_call,
                            );
                            for arc_id in hits.into_iter().skip(1) {
                                if let Some(arc_dmg) = evaluate_npc_missile_or_vorton_hit(
                                    bp,
                                    target_sig_radii,
                                    nid,
                                    arc_id,
                                    turret.shot_damage.scaled(dmg_mult * 0.5),
                                    f64::INFINITY,
                                    turret.vorton_explosion_radius,
                                    turret.vorton_explosion_velocity,
                                    turret.vorton_drf,
                                ) {
                                    apply_extended_damage_to_ball(
                                        bp,
                                        nid,
                                        arc_id,
                                        arc_dmg,
                                        destroyed_in_tick,
                                        homefront_damage_events,
                                    );
                                }
                            }
                        }
                    }
                } else if let Some((shot_dmg, _wreck)) = evaluate_npc_turret_shot_with_rng(
                    mechanic_rng,
                    bp,
                    target_sig_radii,
                    nid,
                    target_id,
                    turret.shot_damage.scaled(dmg_mult),
                    turret.optimal_range,
                    turret.falloff_range,
                    turret.tracking_speed,
                    turret.signature_resolution,
                    max_r,
                ) {
                    apply_extended_damage_to_ball(
                        bp,
                        nid,
                        target_id,
                        shot_dmg,
                        destroyed_in_tick,
                        homefront_damage_events,
                    );
                }
            }
            if bp.balls.contains_key(&target_id) {
                weapon_rt.turret_cooldown_s -= 1.0;
            } else {
                weapon_rt.turret_cooldown_s = (weapon_rt.turret_cooldown_s - 1.0).max(0.0);
            }
        } else {
            weapon_rt.turret_cooldown_s = (weapon_rt.turret_cooldown_s - 1.0).max(0.0);
        }
    }

    if let Some(missile) = &weapon_rt.profile.missile {
        if bp.balls.contains_key(&target_id)
            && surface_dist <= missile.max_flight_range
            && missile.volley_damage.total() > 0.0
        {
            let mut volleys = 0_u32;
            while weapon_rt.missile_cooldown_s <= 1e-9 && volleys < 16 {
                if !bp.balls.contains_key(&target_id) {
                    break;
                }
                volleys += 1;
                weapon_rt.missile_cooldown_s += missile.cycle_duration_s;
                fired = true;
                emit_npc_special_fx(
                    bp,
                    nid,
                    target_id,
                    None,
                    Some(missile.missile_type_id),
                    missile.fx_guid.clone(),
                    missile.cycle_duration_s,
                );
                if let Some(m_dmg) = evaluate_npc_missile_or_vorton_hit(
                    bp,
                    target_sig_radii,
                    nid,
                    target_id,
                    missile.volley_damage.scaled(dmg_mult),
                    missile.max_flight_range,
                    missile.explosion_radius,
                    missile.explosion_velocity,
                    missile.damage_reduction_factor,
                ) {
                    apply_extended_damage_to_ball(
                        bp,
                        nid,
                        target_id,
                        m_dmg,
                        destroyed_in_tick,
                        homefront_damage_events,
                    );
                }
            }
            if bp.balls.contains_key(&target_id) {
                weapon_rt.missile_cooldown_s -= 1.0;
            } else {
                weapon_rt.missile_cooldown_s = (weapon_rt.missile_cooldown_s - 1.0).max(0.0);
            }
        } else {
            weapon_rt.missile_cooldown_s = (weapon_rt.missile_cooldown_s - 1.0).max(0.0);
        }
    }

    if fired && npc.archetype == "Triglavian" {
        npc.entropic_cycles = npc.entropic_cycles.saturating_add(1);
    }

    fired
}
