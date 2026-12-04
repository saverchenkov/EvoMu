//! `combat_weapons_targeting` — Weapon Attribute Queries, Signature Resolution,
//! and Vorton Arc Chaining (`#1541` Track G1b split to keep `combat_weapons.rs < 2,500L`).

#![forbid(unsafe_code)]

use super::{
    char_safety_level, evaluate_effective_signature_radius, has_limited_engagement_in_snap,
    is_legal_war_or_suspect_target, record_killmail_assist_action, SafetyLevel,
};
use crate::formulas::missile_damage_factor;
use crate::router::ServerContext;
use eve_destiny::DamageVector;
use std::collections::HashMap;

const ATTR_AOE_VELOCITY: u16 = 653;
const ATTR_AOE_CLOUD_SIZE: u16 = 654;
const ATTR_AOE_DAMAGE_REDUCTION_FACTOR: u16 = 1353;
const ATTR_LEGACY_MAX_BOUNCE: u16 = 2104;
const ATTR_EMP_WAVE_RANGE: u16 = 3036;
const ATTR_MAX_TARGET_BOUNCE: u16 = 3037;

const VORTON_DEFAULT_ARC_RANGE_M: f64 = 10_000.0;
const VORTON_DEFAULT_MAX_SECONDARY_TARGETS: usize = 9;
const VORTON_DEFAULT_TOTAL_TARGETS_FALLBACK: f64 = 10.0;
const VORTON_DEFAULT_EXPLOSION_VELOCITY: f64 = 190.0;
const VORTON_DEFAULT_EXPLOSION_RADIUS: f64 = 43.0;
const VORTON_DEFAULT_DAMAGE_REDUCTION_FACTOR: f64 = 0.40;
const VORTON_MIN_TARGET_SIG_RADIUS: f64 = 35.0;
const VORTON_MOBILE_STRUCTURE_EFFECTIVE_SEC: f64 = 0.40;
const VORTON_PVP_AGG_DURATION_SECS: u64 = 900;

pub(crate) struct VortonArcShot<'a> {
    pub(crate) ctx: &'a ServerContext,
    pub(crate) char_id: i64,
    pub(crate) ship_id: i64,
    pub(crate) sys_id: u32,
    pub(crate) sys_handle: &'a crate::system_actor::SystemHandle,
    pub(crate) attacker_ball: &'a eve_destiny::Ball,
    pub(crate) m: &'a eve_dogma::FittedModule,
    pub(crate) mod_type: &'a eve_sde::InvType,
    pub(crate) mod_state: &'a eve_dogma::DogmaItemState,
    pub(crate) target_ball_id: i64,
    pub(crate) target_ball: &'a eve_destiny::Ball,
    pub(crate) target_sig: f64,
    pub(crate) base_dmg: DamageVector,
    pub(crate) cycle_secs: f64,
    pub(crate) now_unix: u64,
    pub(crate) sys_sec: f64,
}

pub(crate) fn weapon_mod_has_attr(
    mod_state: &eve_dogma::DogmaItemState,
    mod_type: &eve_sde::InvType,
    aid: u16,
) -> bool {
    mod_state.base_attributes.contains_key(&aid)
        || mod_type.default_attributes.contains_key(&aid)
        || mod_state.modifiers.iter().any(|m| m.target_attribute_id == aid)
}

pub(crate) fn weapon_mod_attr_nonneg(
    mod_state: &eve_dogma::DogmaItemState,
    mod_type: &eve_sde::InvType,
    sde: &eve_sde::SdeRegistry,
    aid: u16,
    fallback: f64,
) -> f64 {
    if weapon_mod_has_attr(mod_state, mod_type, aid) {
        if mod_state.base_attributes.contains_key(&aid) {
            return mod_state.get_attribute(aid, sde).max(0.0);
        }
        if let Some(&v) = mod_type.default_attributes.get(&aid) {
            return v.max(0.0);
        }
        return mod_state.get_attribute(aid, sde).max(0.0);
    }
    fallback
}

pub(crate) fn weapon_mod_attr_pos(
    mod_state: &eve_dogma::DogmaItemState,
    mod_type: &eve_sde::InvType,
    sde: &eve_sde::SdeRegistry,
    aid: u16,
    fallback: f64,
) -> f64 {
    if weapon_mod_has_attr(mod_state, mod_type, aid) {
        let v = mod_state.get_attribute(aid, sde);
        if v > 0.0 {
            return v;
        }
    }
    mod_type
        .default_attributes
        .get(&aid)
        .copied()
        .filter(|&v| v > 0.0)
        .unwrap_or(fallback)
}

pub(crate) async fn resolve_target_effective_signature(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: u32,
    target_ball_id: i64,
    target_ball: &eve_destiny::Ball,
    player_target_info: Option<(i64, i64)>,
) -> f64 {
    let raw_sig = if let Some((vcid, _)) = player_target_info {
        evaluate_effective_signature_radius(ctx, vcid, target_ball_id, sys_id).await
    } else if let Ok(Some(t_cs)) = sys_handle.get_combat_state(target_ball_id).await {
        t_cs.base_signature_radius.unwrap_or(if t_cs.signature_radius > 0.0 {
            t_cs.signature_radius
        } else {
            target_ball.radius.max(VORTON_MIN_TARGET_SIG_RADIUS)
        })
    } else {
        target_ball.radius.max(VORTON_MIN_TARGET_SIG_RADIUS)
    };
    ctx.effective_target_signature_radius(target_ball_id, raw_sig)
}

pub(crate) async fn apply_vorton_arc_secondary_hits(
    shot: VortonArcShot<'_>,
) -> (Vec<i64>, DamageVector) {
    let VortonArcShot {
        ctx,
        char_id,
        ship_id,
        sys_id,
        sys_handle,
        attacker_ball,
        m,
        mod_type,
        mod_state,
        target_ball_id,
        target_ball,
        target_sig,
        base_dmg,
        cycle_secs,
        now_unix,
        sys_sec,
    } = shot;
    let mut vorton_secondary_targets = Vec::new();
    let final_dmg = {
        let arc_range = weapon_mod_attr_nonneg(
            mod_state,
            mod_type,
            &ctx.sde,
            ATTR_EMP_WAVE_RANGE,
            VORTON_DEFAULT_ARC_RANGE_M,
        );
        let max_secondary = if weapon_mod_has_attr(mod_state, mod_type, ATTR_MAX_TARGET_BOUNCE) {
            let total = weapon_mod_attr_nonneg(
                mod_state,
                mod_type,
                &ctx.sde,
                ATTR_MAX_TARGET_BOUNCE,
                VORTON_DEFAULT_TOTAL_TARGETS_FALLBACK,
            ) as usize;
            total.saturating_sub(1)
        } else if weapon_mod_has_attr(mod_state, mod_type, ATTR_LEGACY_MAX_BOUNCE) {
            weapon_mod_attr_nonneg(
                mod_state,
                mod_type,
                &ctx.sde,
                ATTR_LEGACY_MAX_BOUNCE,
                VORTON_DEFAULT_MAX_SECONDARY_TARGETS as f64,
            ) as usize
        } else {
            VORTON_DEFAULT_MAX_SECONDARY_TARGETS
        };
        let exp_vel = weapon_mod_attr_pos(
            mod_state,
            mod_type,
            &ctx.sde,
            ATTR_AOE_VELOCITY,
            VORTON_DEFAULT_EXPLOSION_VELOCITY,
        );
        let exp_rad = weapon_mod_attr_pos(
            mod_state,
            mod_type,
            &ctx.sde,
            ATTR_AOE_CLOUD_SIZE,
            VORTON_DEFAULT_EXPLOSION_RADIUS,
        );
        let drf = weapon_mod_attr_pos(
            mod_state,
            mod_type,
            &ctx.sde,
            ATTR_AOE_DAMAGE_REDUCTION_FACTOR,
            VORTON_DEFAULT_DAMAGE_REDUCTION_FACTOR,
        );
        let mut balls_by_id: HashMap<i64, eve_destiny::Ball> = HashMap::new();
        let hits = if max_secondary == 0 {
            Vec::new()
        } else {
            // Single actor snapshot read to index candidate balls by ID and avoid per-arc
            // `get_ball_snapshot` round-trips inside the secondary-hit loop. We intentionally
            // read `list_balls` rather than `list_balls_in_bubble` because observer visibility
            // hides raw `is_cloaked` flags before `blocks_targeted_effect()` checks whether an
            // expired jump cloak has already lapsed.
            let candidate_balls = sys_handle.list_balls().await.unwrap_or_default();
            let mut candidate_distances: Vec<(i64, f64)> = Vec::new();
            for b in candidate_balls {
                if b.id != ship_id
                    && b.id != target_ball_id
                    && super::combat_missiles_aoe::is_combatant_ship_or_entity_ball(
                        ctx, b.id, b.type_id,
                    )
                {
                    candidate_distances.push((b.id, target_ball.surface_distance(&b)));
                    balls_by_id.insert(b.id, b);
                }
            }
            crate::formulas::vorton_arc_targets_from_distances(
                target_ball_id,
                &candidate_distances,
                arc_range,
                max_secondary,
            )
        };
        let safety = char_safety_level(ctx, char_id).unwrap_or(SafetyLevel::Red);
        let c_stage =
            crate::services::insurgency_services::insurgency_system_corruption_stage(ctx, sys_id);
        let mut had_secondary_pvp_hit = false;
        for arc_id in hits.into_iter().skip(1) {
            if sys_handle
                .get_combat_state(arc_id)
                .await
                .ok()
                .flatten()
                .is_some_and(|cs| cs.blocks_targeted_effect())
            {
                continue;
            }
            if let Some(arc_ball) = balls_by_id.get(&arc_id) {
                let (arc_type_id, arc_pos, arc_radius, arc_speed) = (
                    arc_ball.type_id,
                    arc_ball.position,
                    arc_ball.radius,
                    arc_ball.velocity.length(),
                );
                let arc_vic_opt = ctx.db.with_snapshot(|snap| {
                    super::resolve_pvp_target_info_in_snap(snap, Some(sys_id), arc_id, true, false)
                        .map(|(vcid, _)| vcid)
                });
                if let Some(vcid) = arc_vic_opt {
                    if vcid != char_id {
                        let is_legal = ctx.db.with_snapshot(|snap| {
                            is_legal_war_or_suspect_target(snap, char_id, vcid, now_unix)
                                || has_limited_engagement_in_snap(snap, vcid, char_id, now_unix)
                        }) || {
                            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                            let vst = cw.get_or_create(vcid);
                            vst.is_suspect(now_unix) || vst.is_criminal(now_unix)
                        };
                        if !is_legal {
                            let is_pod = eve_sde::classification::type_ids::is_capsule(arc_type_id);
                            let concord_suppressed = !is_pod
                                && crate::services::combat_npc_police::is_concord_suppressed_in_system(
                                    ctx, sys_id,
                                );
                            let would_be_crim =
                                (sys_sec >= 0.45 && !concord_suppressed) || (sys_sec > 0.0 && is_pod);
                            let would_be_susp = !would_be_crim && sys_sec > 0.0;
                            if (safety == SafetyLevel::Green && (would_be_crim || would_be_susp))
                                || (safety == SafetyLevel::Yellow && would_be_crim)
                            {
                                continue;
                            }
                        }
                    }
                }
                let arc_factor = missile_damage_factor(
                    arc_radius.max(VORTON_MIN_TARGET_SIG_RADIUS),
                    arc_speed,
                    exp_rad,
                    exp_vel,
                    drf,
                );
                if let Some((arc_app, arc_destroyed, _)) =
                    crate::services::station_structure::structure_lifecycle_rpc::apply_damage_structure_or_ball(
                        ctx,
                        sys_handle,
                        sys_id,
                        char_id,
                        arc_id,
                        base_dmg.scaled(arc_factor),
                        cycle_secs,
                        now_unix,
                    )
                    .await
                    .ok()
                    .flatten()
                {
                    vorton_secondary_targets.push(arc_id);
                    record_killmail_assist_action(
                        ctx,
                        arc_id,
                        char_id,
                        attacker_ball.type_id,
                        m.type_id,
                        arc_app,
                        false,
                        now_unix,
                    );
                    if let Some(vcid) = arc_vic_opt.filter(|&v| v != char_id) {
                        record_killmail_assist_action(
                            ctx,
                            vcid,
                            char_id,
                            attacker_ball.type_id,
                            m.type_id,
                            arc_app,
                            false,
                            now_unix,
                        );
                        let is_legal = ctx.db.with_snapshot(|snap| {
                            is_legal_war_or_suspect_target(snap, char_id, vcid, now_unix)
                                || has_limited_engagement_in_snap(snap, vcid, char_id, now_unix)
                        }) || {
                            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                            let vst = cw.get_or_create(vcid);
                            vst.is_suspect(now_unix) || vst.is_criminal(now_unix)
                        };
                        let is_arc_pod = eve_sde::classification::type_ids::is_capsule(arc_type_id);
                        let is_arc_mobile =
                            crate::services::mobile_deployables::is_mobile_structure(
                                &ctx.sde,
                                arc_type_id,
                            );
                        let is_new_agg = ctx
                            .crimewatch
                            .read()
                            .map(|cw| cw.get_aggression(char_id, vcid, now_unix).is_none())
                            .unwrap_or(true);
                        {
                            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                            cw.system_corruption_stages.insert(sys_id, c_stage);
                            let eff_sec = if is_arc_mobile {
                                sys_sec.min(VORTON_MOBILE_STRUCTURE_EFFECTIVE_SEC)
                            } else {
                                sys_sec
                            };
                            let _ = cw.handle_combat_aggression_with_pod(
                                char_id, vcid, ship_id, sys_id, eff_sec, is_legal, is_arc_pod,
                                now_unix,
                            );
                            cw.get_or_create(char_id).pvp_timer_until_unix =
                                now_unix.saturating_add(VORTON_PVP_AGG_DURATION_SECS);
                            cw.get_or_create(vcid).pvp_timer_until_unix =
                                now_unix.saturating_add(VORTON_PVP_AGG_DURATION_SECS);
                        }
                        if !is_legal && sys_sec > 0.0 && !is_arc_mobile && is_new_agg {
                            crate::services::combat_crimewatch::crimewatch_timers::apply_illegal_pvp_sec_status_loss(
                                ctx, char_id, vcid, sys_id, sys_sec, is_arc_pod, now_unix,
                            );
                        }
                        crate::sp6_lifecycle::record_pvp_aggression_and_renew_logoff_timer(
                            ctx, char_id, vcid, now_unix,
                        );
                        had_secondary_pvp_hit = true;
                    }
                    if arc_destroyed {
                        super::combat_missiles_aoe::handle_destroyed_ball_from_missile_or_aoe(
                            ctx,
                            sys_id,
                            char_id,
                            arc_id,
                            arc_type_id,
                            arc_pos,
                            now_unix,
                        )
                        .await;
                    }
                }
            }
        }
        if had_secondary_pvp_hit {
            crate::services::combat_crimewatch::emit_crimewatch_timer_notifications(
                ctx, char_id, now_unix,
            );
        }
        let p_factor = missile_damage_factor(
            target_sig,
            target_ball.velocity.length(),
            exp_rad,
            exp_vel,
            drf,
        );
        base_dmg.scaled(p_factor)
    };
    (vorton_secondary_targets, final_dmg)
}
