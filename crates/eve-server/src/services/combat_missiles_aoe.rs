//! `combat_missiles_aoe` — In-flight Missile Physics, DRF, Smartbombs, Bombs, Defender Missiles & Breacher Pods (`C-2`).

#![forbid(unsafe_code)]

use super::{
    char_safety_level, emit_combat_log_and_damage_state, emit_crimewatch_timer_notifications,
    ensure_mutual_limited_engagement_if, has_extended_npc, has_limited_engagement_in_snap,
    is_legal_war_or_suspect_target, record_killmail_assist_action, ActiveBreacherDot,
    InFlightMissileState, SafetyLevel,
};
use crate::formulas::{breacher_pod_tick_damage, missile_damage_factor};
use crate::router::{NotificationTarget, ServerContext};
use eve_destiny::DamageVector;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;
use std::collections::HashMap;

pub(crate) fn is_combatant_ship_or_entity_ball(ctx: &ServerContext, ball_id: i64, ball_type_id: u32) -> bool {
    if !(40_000_000..80_000_000).contains(&ball_id)
        && crate::services::pve_dungeon_runtime::has_dungeon_runtime_store(ctx)
        && ctx.db.with_snapshot(|snap| {
            crate::services::pve_dungeon_runtime_hooks::is_live_destructible_dungeon_object_any_sys_in_snap(
                snap,
                ball_id,
            )
        })
    {
        return true;
    }
    crate::services::tactical_modules::is_combatant_ship_or_entity_ball(
        Some(&ctx.sde),
        Some(&ctx.db),
        ball_id,
        ball_type_id,
    ) || (1_895_000_000..1_900_000_000).contains(&ball_id)
}

/// Returns `Some(char_id)` if `ball_id` is a capsuleer ship (`category_id == 6`), resolving
/// the active pilot, disconnected pilot, or character hull owner (for unpiloted ships in space, `#835`).
/// MTO site balls and non-capsuleer/non-ship balls (drones, wrecks, jetcans, corpses, NPCs) return `None`.
pub(crate) fn active_ship_victim_char_id(
    ctx: &ServerContext,
    sys_id: u32,
    ball_id: i64,
) -> Option<i64> {
    if has_extended_npc(ctx, sys_id, ball_id) {
        return None;
    }
    ctx.db.with_snapshot(|snap| {
        crate::combat::death_pipeline::resolve_capsuleer_ship_char_in_snap(
            snap,
            &ctx.sde,
            ball_id,
        )
    })
}

/// Returns `true` if `ball_id` is an unpiloted player-corporation ship (`category_id == 6`)
/// tracked in `snap.items` and owned by a corporation in `snap.corporations`.
pub(crate) fn is_corp_owned_ship_ball(ctx: &ServerContext, sys_id: u32, ball_id: i64) -> bool {
    if has_extended_npc(ctx, sys_id, ball_id) {
        return false;
    }
    ctx.db.with_snapshot(|snap| {
        crate::combat::death_pipeline::resolve_corp_ship_owner_in_snap(
            snap,
            &ctx.sde,
            ball_id,
        )
        .is_some()
    })
}

/// Cleans up a destroyed non-ship ball in space (drone, wreck, jetcan, container, or corpse)
/// without invoking the capsuleer ship death pipeline, failing any courier contracts inside
/// and deleting all nested descendant items so no orphans remain (`feat:lifecycle.courier-package-destroyed`).
pub(crate) async fn cleanup_destroyed_non_ship_ball(
    ctx: &ServerContext,
    sys_id: u32,
    ball_id: i64,
) {
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    crate::services::notify_emitters_fleet_combat::clear_destroyed_target_tag(ctx, ball_id);
    if ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .container_lifetimes
            .contains_key(&ball_id)
    }) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .container_lifetimes
                .remove(&ball_id);
        });
    }
    if let Some(ref sys_handle) = sys_handle_opt {
        if crate::combat::death_pipeline::cleanup_destroyed_player_drone_sync(ctx, sys_handle, ball_id) {
            let _ = sys_handle.remove_ball(ball_id).await;
            return;
        }
        let _ = sys_handle.remove_ball(ball_id).await;
    }
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if snap.items.get(&ball_id).is_some_and(|it| {
            it.location_id != i64::from(sys_id)
                || (ctx
                    .sde
                    .types
                    .get(&it.type_id)
                    .is_some_and(|t| t.category_id == 18)
                    && it.flag != eve_db::InventoryFlag::None)
        }) {
            return;
        }
        crate::combat::death_pipeline::cleanup_destroyed_item_tree_in_snap(
            snap, ball_id, true, now_unix,
        );
    });
}

/// Routes a ball destroyed by missile, smartbomb, or bomb to the capsuleer death pipeline,
/// the NPC destruction & bounty pipeline, or non-ship space object cleanup.
pub async fn handle_destroyed_ball_from_missile_or_aoe(
    ctx: &ServerContext,
    sys_id: u32,
    attacker_char_id: i64,
    ball_id: i64,
    ball_type_id: u32,
    ball_pos: DVec3,
    _now_unix: u64,
) {
    if ctx.db.with_snapshot(|s| s.structures.contains_key(&ball_id)) {
        return;
    }
    if crate::services::pve_dungeon_runtime_hooks::is_owned_destructible_dungeon_object(ctx, sys_id, ball_id)
    {
        if let Err(err) = crate::combat::death_pipeline::on_ball_destroyed(
            ctx,
            sys_id,
            ball_id,
            (attacker_char_id > 0).then_some(attacker_char_id),
            ball_pos,
        )
        .await
        {
            tracing::warn!(
                sys_id,
                ball_id,
                attacker_char_id,
                error = %err,
                "death pipeline failed for destroyed dungeon object"
            );
        }
        return;
    }
    if active_ship_victim_char_id(ctx, sys_id, ball_id).is_some()
        || is_corp_owned_ship_ball(ctx, sys_id, ball_id)
    {
        if let Err(err) = crate::combat::death_pipeline::on_ball_destroyed(
            ctx,
            sys_id,
            ball_id,
            Some(attacker_char_id),
            ball_pos,
        )
        .await
        {
            tracing::warn!(
                sys_id,
                ball_id,
                attacker_char_id,
                error = %err,
                "death pipeline failed for destroyed ship ball"
            );
        }
    } else if ctx.systems.read_npc_runtime_for_system_with(sys_id, |part| {
        part.npc_entities.contains_key(&ball_id)
            || part.destroyed_npc_cache.contains_key(&ball_id)
    }) || ctx.living_world.get_convoy(ball_id).is_some()
        || ctx
            .sde
            .types
            .get(&ball_type_id)
            .is_some_and(|t| t.category_id == eve_sde::classification::cat_ids::ENTITY)
    {
        let _ = super::combat_npc_ai::destroy_specialized_npc_with_hint(
            ctx,
            sys_id,
            ball_id,
            attacker_char_id,
            Some((ball_type_id, ball_pos)),
        )
        .await;
    } else {
        // Remove non-ship / MTO ball & item state BEFORE calling `on_space_entity_destroyed` so
        // `record_rat_kill_military_index` sees no remaining `category_id == 6` item and credits
        // the MTO kill.
        cleanup_destroyed_non_ship_ball(ctx, sys_id, ball_id).await;
        let killer_opt = (attacker_char_id > 0).then_some(attacker_char_id);
        crate::services::sov_gameplay::on_space_entity_destroyed(
            ctx,
            sys_id,
            killer_opt,
            ball_id,
            ball_type_id,
        );
    }
}

/// Actor-tick step entry point replacing per-tick `step_system_entropic_spools` in `system_step_hook`:
/// skips actor mailbox asks and SQLite writes when `SystemView` shows no active weapon effects/hydration
/// and no self-destruct countdowns are pending for `solar_system_id`, and never wakes cold systems.
pub async fn step_system_weapon_effects_from_actor(
    ctx: &ServerContext,
    solar_system_id: u32,
    dt_sim: f64,
) {
    crate::services::combat_crimewatch::combat_npc_encounters::finalize_cycle_destroyed_npcs(
        ctx,
        solar_system_id,
    )
    .await;
    if !(dt_sim > 0.0 && dt_sim.is_finite()) {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    let view = sys_handle.view();
    let has_sd = crate::sp6_lifecycle::with_sp6_state(&ctx.db, |st| {
        st.self_destructs
            .values()
            .any(|sd| sd.solar_system_id == solar_system_id)
    });
    if !view.has_active_weapon_effects && !view.weapon_effects_needs_sqlite_hydration && !has_sd {
        return;
    }
    crate::services::combat_weapons_spool::step_system_entropic_spools_with_handle(
        ctx,
        &sys_handle,
        solar_system_id,
        dt_sim,
    )
    .await;
    let _ = step_missiles_and_breachers(ctx, solar_system_id, dt_sim).await;
}

/// (`feat:combat.missile-flight-physics-destruction`, `feat:modules.breacher-pods`).
pub async fn step_combat_system(
    ctx: &ServerContext,
    solar_system_id: u32,
    dt: f64,
) -> Vec<InFlightMissileState> {
    let tidi = crate::services::serverops_cluster::get_system_tidi_factor(ctx, solar_system_id);
    let dt_sim = (dt * tidi).max(0.0);
    crate::services::combat_weapons_spool::step_system_entropic_spools(ctx, solar_system_id, dt_sim).await;
    step_missiles_and_breachers(ctx, solar_system_id, dt_sim).await
}

pub async fn step_missiles_and_breachers(
    ctx: &ServerContext,
    solar_system_id: u32,
    dt: f64,
) -> Vec<InFlightMissileState> {
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return Vec::new();
    };
    let has_sd = crate::sp6_lifecycle::with_sp6_state(&ctx.db, |st| {
        st.self_destructs
            .values()
            .any(|sd| sd.solar_system_id == solar_system_id)
    });
    let view = sys_handle.view();
    if !view.has_active_weapon_effects && !view.weapon_effects_needs_sqlite_hydration && !has_sd {
        return Vec::new();
    }
    let missiles = sys_handle.step_active_missiles_snapshot().await;

    let mut completed = Vec::new();
    for mstate in missiles {
        let mid = mstate.missile_ball_id;
        let mut mstate = Box::new(mstate);

        // Check if missile ball was destroyed in Ballpark
        let missile_pos_opt = sys_handle
            .get_ball_snapshot(mid)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position);
        let missile_destroyed_in_cs = sys_handle
            .get_combat_state(mid)
            .await
            .ok()
            .flatten()
            .is_some_and(|cs| cs.structure_hp <= 0.0);
        if missile_pos_opt.is_none() || missile_destroyed_in_cs {
            mstate.destroyed = true;
            mstate.applied_damage = 0.0;
            let _ = sys_handle.remove_ball(mid).await;
            let _ = sys_handle.upsert_in_flight_missile((*mstate).clone()).await;
            completed.push(*mstate);
            continue;
        }
        let mut m_pos = missile_pos_opt.unwrap();
        let Some((t_pos, t_type_id, t_radius, t_vel, t_max_speed_fallback)) = sys_handle
            .get_ball_snapshot(mstate.target_ball_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| (b.position, b.type_id, b.radius, b.velocity, b.max_velocity * b.speed_fraction))
        else {
            mstate.expired = true;
            let _ = sys_handle.remove_ball(mid).await;
            let _ = sys_handle.upsert_in_flight_missile((*mstate).clone()).await;
            completed.push(*mstate);
            continue;
        };

        let to_target = t_pos - m_pos;
        let raw_len = to_target.length();
        // Why: Measure remaining missile flight to target hull surface across all target ID ranges (#1247).
        let dist = (raw_len - t_radius.max(0.0)).max(0.0);
        let dir = if raw_len > 1e-3 {
            to_target / raw_len
        } else {
            DVec3::X
        };
        let target_radial_vel = t_vel.dot(dir).max(0.0);
        let closing_speed = (mstate.max_velocity - target_radial_vel).max(0.0);
        let step_time = dt.min(mstate.remaining_flight_s);
        let dist_covered = closing_speed * step_time;

        if dist <= dist_covered && closing_speed > 0.0 {
            // Missile impacts target within this step!
            mstate.impacted = true;
            mstate.remaining_flight_s = (mstate.remaining_flight_s - (dist / closing_speed)).max(0.0);
            let _ = sys_handle.remove_ball(mid).await;

            let raw_sig = if let Ok(Some(t_cs)) = sys_handle.get_combat_state(mstate.target_ball_id).await {
                t_cs.base_signature_radius.unwrap_or(if t_cs.signature_radius > 0.0 { t_cs.signature_radius } else { t_radius.max(35.0) })
            } else {
                t_radius.max(35.0)
            };
            let target_sig = ctx.effective_target_signature_radius(mstate.target_ball_id, raw_sig);
            let target_speed = if t_vel.length() > 0.0 {
                t_vel.length()
            } else {
                t_max_speed_fallback
            };
            let factor = missile_damage_factor(
                target_sig,
                target_speed,
                mstate.explosion_radius,
                mstate.explosion_velocity,
                mstate.drf,
            );
            let scaled = mstate.base_damage.scaled(factor);
            if let Ok(Some((applied, destroyed, _))) = crate::services::station_structure::structure_lifecycle_rpc::apply_damage_structure_or_ball(ctx, &sys_handle, mstate.solar_system_id, mstate.attacker_char_id, mstate.target_ball_id, scaled, mstate.flight_time_s.max(1.0), ctx.now_unix()).await {
                mstate.applied_damage = applied;
                let victim_char_opt = ctx.db.with_snapshot(|snap| {
                    super::resolve_pvp_target_info_in_snap(
                        snap, Some(mstate.solar_system_id), mstate.target_ball_id, false, false,
                    )
                    .map(|(vcid, _)| vcid)
                });
                let now_unix = ctx.now_unix();
                if applied > 0.0 {
                    if let Some(vcid) = victim_char_opt.filter(|&v| v != mstate.attacker_char_id) {
                        crate::sp6_lifecycle::record_pvp_aggression_and_renew_logoff_timer(
                            ctx,
                            mstate.attacker_char_id,
                            vcid,
                            now_unix,
                        );
                    } else if mstate.attacker_char_id > 0 {
                        crate::sp6_lifecycle::record_npc_aggression_timer(ctx, mstate.attacker_char_id, now_unix);
                    }
                    super::combat_npc_ai::record_npc_threat_event_with_attacker_char(
                        ctx,
                        mstate.target_ball_id,
                        mstate.attacker_ship_id,
                        (mstate.attacker_char_id > 0).then_some(mstate.attacker_char_id),
                        applied,
                        false,
                        false,
                    );
                }
                if let Ok(Some(t_cs)) = sys_handle.get_combat_state(mstate.target_ball_id).await {
                    let sr = (t_cs.shield_hp / t_cs.max_shield_hp.max(1.0)).clamp(0.0, 1.0);
                    let ar = (t_cs.armor_hp / t_cs.max_armor_hp.max(1.0)).clamp(0.0, 1.0);
                    let hr = (t_cs.structure_hp / t_cs.max_structure_hp.max(1.0)).clamp(0.0, 1.0);
                    emit_combat_log_and_damage_state(
                        ctx,
                        mstate.attacker_char_id,
                        None,
                        mstate.attacker_ship_id,
                        mstate.target_ball_id,
                        mstate.missile_type_id,
                        applied,
                        false,
                        sr,
                        ar,
                        hr,
                        Some(mstate.solar_system_id),
                    );
                }
                if destroyed {
                    handle_destroyed_ball_from_missile_or_aoe(
                        ctx,
                        mstate.solar_system_id,
                        mstate.attacker_char_id,
                        mstate.target_ball_id,
                        t_type_id,
                        t_pos,
                        now_unix,
                    )
                    .await;
                } else if mstate.is_breacher_pod && mstate.breacher_dot_duration_s > 0.0 {
                    let total_target_hp = if let Ok(Some(t_cs)) =
                        sys_handle.get_combat_state(mstate.target_ball_id).await
                    {
                        (t_cs.max_shield_hp + t_cs.max_armor_hp + t_cs.max_structure_hp).max(1.0)
                    } else {
                        10_000.0
                    };
                    let tick_dps = breacher_pod_tick_damage(
                        mstate.breacher_flat_cap,
                        mstate.breacher_pct_cap,
                        total_target_hp,
                    );
                    let _ = sys_handle
                        .upsert_active_breacher_dot(ActiveBreacherDot {
                            target_ball_id: mstate.target_ball_id,
                            solar_system_id: mstate.solar_system_id,
                            source_char_id: mstate.attacker_char_id,
                            source_ship_id: mstate.attacker_ship_id,
                            weapon_type_id: mstate.launcher_type_id,
                            charge_type_id: mstate.missile_type_id,
                            flat_cap_dps: mstate.breacher_flat_cap,
                            pct_cap_fraction: mstate.breacher_pct_cap,
                            remaining_s: mstate.breacher_dot_duration_s,
                            tick_damage: tick_dps,
                        })
                        .await;
                }
            }
            let _ = sys_handle.upsert_in_flight_missile((*mstate).clone()).await;
            completed.push(*mstate);
        } else {
            m_pos += dir * (mstate.max_velocity * step_time);
            let _ = sys_handle.set_ball_position(mid, m_pos).await;
            mstate.remaining_flight_s -= step_time;
            if mstate.remaining_flight_s <= 1e-6 {
                // Missile ran out of flight time before reaching target (outrun/out of range) -> 0 damage!
                mstate.expired = true;
                mstate.applied_damage = 0.0;
                let _ = sys_handle.remove_ball(mid).await;
                let _ = sys_handle.upsert_in_flight_missile((*mstate).clone()).await;
                completed.push(*mstate);
            } else {
                let _ = sys_handle.upsert_in_flight_missile((*mstate).clone()).await;
            }
        }
    }

    // Step active Breacher Pod DoTs (non-stacking per target) ONLY for targets in `solar_system_id` (#208)
    crate::services::r6_t1_p1_helpers::step_active_breacher_dots(ctx, &sys_handle, solar_system_id, dt).await;

    // Complete any self-destruct countdowns in `solar_system_id` whose sim-clock timer has elapsed (`feat:ships.self-destruct-countdown`, `#1081`, `#1174`)
    let now_unix = ctx.now_unix();
    let tidi = crate::services::serverops_cluster::get_system_tidi_factor(ctx, solar_system_id)
        .clamp(0.10, 1.0);
    let due_countdowns: Vec<crate::sp6_lifecycle::DueSelfDestructEntry> =
        ctx.db.with_mut_snapshot(|snap| {
            step_system_self_destructs_in_snap(snap, solar_system_id, now_unix, tidi, dt);
            crate::sp6_lifecycle::collect_due_self_destructs_in_tx(
                snap,
                Some(solar_system_id),
                now_unix,
            )
        });
    for due in due_countdowns {
        let pos = sys_handle
            .get_ball_snapshot(due.entry.ship_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position)
            .unwrap_or(DVec3::ZERO);
        if let Err(err) = crate::combat::death_pipeline::execute_guarded_self_destruct_sync(
            ctx,
            solar_system_id,
            due.entry.char_id,
            due.entry.ship_id,
            pos,
            now_unix,
            Some(due.expected_generation),
            true,
        ) {
            tracing::warn!(
                solar_system_id,
                char_id = due.entry.char_id,
                ship_id = due.entry.ship_id,
                error = %err,
                "guarded self-destruct tick failed"
            );
        }
    }

    completed
}

fn step_system_self_destructs_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    solar_system_id: u32,
    now_unix: u64,
    tidi: f64,
    dt: f64,
) {
    if !snap
        .sp6_lifecycle
        .self_destructs
        .values()
        .any(|cd| cd.solar_system_id == solar_system_id)
    {
        return;
    }
    for cd in snap
        .sp6_lifecycle
        .as_inner_mut()
        .self_destructs
        .values_mut()
    {
        if cd.solar_system_id != solar_system_id {
            continue;
        }
        // Respect deadlines already due (e.g., wall-clock completion or direct test override)
        // instead of pushing `detonate_at_unix` forward into the future.
        if cd.detonate_at_unix <= now_unix {
            cd.sim_remaining_secs = None;
        } else if dt > 0.0 {
            let rem = cd.sim_remaining_secs.get_or_insert_with(|| {
                ((cd.detonate_at_unix.saturating_sub(now_unix) as f64) * tidi)
                    .min(crate::services::combat_crimewatch::SELF_DESTRUCT_COUNTDOWN_SECS as f64)
            });
            *rem -= dt;
            if *rem <= 1e-6 {
                cd.detonate_at_unix = now_unix;
                cd.sim_remaining_secs = None;
            } else {
                cd.detonate_at_unix =
                    now_unix.saturating_add((*rem / tidi).ceil().max(1.0) as u64);
            }
        }
    }
}


pub(crate) fn check_bomb_launcher_preconditions(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    sys_sec: f64,
) -> Result<(), BridgeRpcError> {
    if sys_sec >= 0.45 {
        return Err(BridgeRpcError {
            code: "BombDisallowedInHighSec".into(),
            message: format!(
                "Bomb launchers cannot be activated in high-security space (system {sys_id} security {sys_sec:.2})"
            ),
            client_error: None,
        });
    }
    let safety = char_safety_level(ctx, char_id).unwrap_or(SafetyLevel::Red);
    let corr_stage5 =
        crate::services::insurgency_services::insurgency_system_corruption_stage(ctx, sys_id) >= 5;
    if sys_sec > 0.0 && !corr_stage5 && safety == SafetyLevel::Green {
        return Err(BridgeRpcError::user_error("CantDoInCurrentSafetyLevel"));
    }
    Ok(())
}

pub(crate) fn find_loaded_aoe_launcher_charge(
    ctx: &ServerContext,
    ship_id: i64,
    module_id: i64,
    flag_id: u16,
    allowed_charge_groups: &[u32],
) -> Option<(i64, u32)> {
    ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .find(|i| {
                i.location_id == ship_id
                    && (i.flag as u16) == flag_id
                    && i.item_id != module_id
                    && i.quantity > 0
                    && ctx
                        .sde
                        .types
                        .get(&i.type_id)
                        .is_some_and(|t| allowed_charge_groups.contains(&t.group_id))
            })
            .map(|i| (i.item_id, i.type_id))
    })
}

fn resolve_and_consume_aoe_launcher_charge(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    mod_type: &eve_sde::InvType,
    flag_id: u16,
    allowed_charge_groups: &[u32],
    no_ammo_message: &str,
) -> Result<(i64, u32), BridgeRpcError> {
    let Some((charge_item_id, charge_type_id)) =
        find_loaded_aoe_launcher_charge(ctx, ship_id, module_id, flag_id, allowed_charge_groups)
    else {
        return Err(
            super::combat_weapons::weapon_no_ammo_loaded_error(
                Some(module_id),
                mod_type,
                allowed_charge_groups.first().copied(),
                no_ammo_message,
            ),
        );
    };
    crate::services::combat_crimewatch::combat_weapons::consume_one_weapon_round_and_emit(
        ctx,
        char_id,
        ship_id,
        module_id,
        charge_item_id,
    );
    Ok((charge_item_id, charge_type_id))
}

/// Inventory groups whose activation in space is blocked while gated-cloaked or warping
/// (Smartbomb, ECM Burst, Doomsday, Bomb/Defender/Interdiction-related modules covered here).
const AOE_SPACE_ACTION_GUARD_GROUPS: &[u32] = &[72, 80, 353, 842, 1154];

pub(crate) struct AoeModuleRequest<'a> {
    pub(crate) ctx: &'a ServerContext,
    pub(crate) char_id: i64,
    pub(crate) ship_id: i64,
    pub(crate) sys_id: u32,
    pub(crate) sys_sec: f64,
    pub(crate) now_unix: u64,
    pub(crate) module_id: i64,
    pub(crate) m: &'a eve_dogma::FittedModule,
    pub(crate) mod_type: &'a eve_sde::InvType,
    pub(crate) attacker_ball: &'a eve_destiny::Ball,
    pub(crate) target_id_opt: Option<i64>,
    pub(crate) kwargs: &'a HashMap<String, PyRep>,
}

#[derive(Clone, Copy)]
pub(crate) struct AoeActivationOptions {
    pub(crate) deduct_capacitor: bool,
    pub(crate) commit_space_break: bool,
}

#[allow(clippy::too_many_arguments)]
pub async fn activate_aoe_or_defender_module(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    sys_sec: f64,
    now_unix: u64,
    module_id: i64,
    m: &eve_dogma::FittedModule,
    mod_type: &eve_sde::InvType,
    attacker_ball: &eve_destiny::Ball,
    target_id_opt: Option<i64>,
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    activate_aoe_or_defender_core(
        AoeModuleRequest {
            ctx,
            char_id,
            ship_id,
            sys_id,
            sys_sec,
            now_unix,
            module_id,
            m,
            mod_type,
            attacker_ball,
            target_id_opt,
            kwargs,
        },
        AoeActivationOptions {
            deduct_capacitor: true,
            commit_space_break: true,
        },
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn activate_aoe_or_defender_module_with_cap(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    sys_sec: f64,
    now_unix: u64,
    module_id: i64,
    m: &eve_dogma::FittedModule,
    mod_type: &eve_sde::InvType,
    attacker_ball: &eve_destiny::Ball,
    target_id_opt: Option<i64>,
    kwargs: &HashMap<String, PyRep>,
    deduct_capacitor: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    activate_aoe_or_defender_core(
        AoeModuleRequest {
            ctx,
            char_id,
            ship_id,
            sys_id,
            sys_sec,
            now_unix,
            module_id,
            m,
            mod_type,
            attacker_ball,
            target_id_opt,
            kwargs,
        },
        AoeActivationOptions {
            deduct_capacitor,
            commit_space_break: true,
        },
    )
    .await
}

/// Evaluates Smartbomb (`72`), Bomb Launcher (`862`), or Defender Launcher (`512`) activation.
///
/// When called as an internal pre-notify pulse helper from `fitting_module_cycles` (which already
/// deducted capacitor in `add_module_cycle` and owns the single post-commit
/// `break_gate_cloak_on_space_action` call), callers pass `deduct_capacitor = false`
/// and `commit_space_break = false` so `OnInvulnCancelled` is never emitted twice (`#1441`).
#[allow(clippy::too_many_arguments)]
pub async fn activate_aoe_or_defender_module_with_options(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    sys_sec: f64,
    now_unix: u64,
    module_id: i64,
    m: &eve_dogma::FittedModule,
    mod_type: &eve_sde::InvType,
    attacker_ball: &eve_destiny::Ball,
    target_id_opt: Option<i64>,
    kwargs: &HashMap<String, PyRep>,
    deduct_capacitor: bool,
    commit_space_break: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    activate_aoe_or_defender_core(
        AoeModuleRequest {
            ctx,
            char_id,
            ship_id,
            sys_id,
            sys_sec,
            now_unix,
            module_id,
            m,
            mod_type,
            attacker_ball,
            target_id_opt,
            kwargs,
        },
        AoeActivationOptions {
            deduct_capacitor,
            commit_space_break,
        },
    )
    .await
}

pub(crate) async fn activate_aoe_or_defender_core(
    req: AoeModuleRequest<'_>,
    opts: AoeActivationOptions,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let Some(sys_handle) = req.ctx.systems.get_handle(req.sys_id) else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            req.ship_id,
            Some(req.char_id),
            Some(req.sys_id),
            "missile_aoe",
            "Active ship is not spawned in space",
        )));
    };
    let needs_space_guard = AOE_SPACE_ACTION_GUARD_GROUPS.contains(&req.mod_type.group_id);
    if needs_space_guard {
        if let Err(e) = crate::services::inventory_fitting::fitting_module_cycles::check_space_module_cloak_and_warp_readonly(
            req.ctx, &sys_handle, req.ship_id, req.mod_type,
        )
        .await
        {
            return Some(Err(e));
        }
    }
    let res = activate_aoe_or_defender_module_with_cap_inner(
        &sys_handle,
        &req,
        opts.deduct_capacitor,
    )
    .await;
    if opts.commit_space_break && needs_space_guard && matches!(res, Some(Ok(_))) {
        crate::services::inventory_fitting::fitting_module_cycles::break_gate_cloak_on_space_action(
            req.ctx, &sys_handle, req.char_id, req.ship_id,
        )
        .await;
    }
    res
}

async fn activate_aoe_or_defender_module_with_cap_inner(
    sys_handle: &crate::system_actor::SystemHandle,
    req: &AoeModuleRequest<'_>,
    deduct_capacitor: bool,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let AoeModuleRequest {
        ctx,
        char_id,
        ship_id,
        sys_id,
        sys_sec,
        now_unix,
        module_id,
        m,
        mod_type,
        attacker_ball,
        target_id_opt,
        kwargs: _kwargs,
    } = *req;
            // 2. Smartbomb (`group_id == 72`, `feat:modules.smartbomb`, `feat:combat.smartbomb-aoe-damage`)
            // parity: feat:crimewatch.safety-setting-action-block, feat:crimewatch.limited-engagement-duel
            if mod_type.group_id == 72 {
                let safety = char_safety_level(ctx, char_id).unwrap_or(SafetyLevel::Red);
                if sys_sec > 0.0 && safety != SafetyLevel::Red {
                    return Some(Err(BridgeRpcError::user_error("CantDoInCurrentSafetyLevel")));
                }
                let (emp_range, sb_dmg, cap_need) = {
                    let is_overloaded = m.state == eve_dogma::ModuleState::Overloaded;
                    let fit_opt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok();
                    let mod_state_opt = fit_opt.as_ref().map(|f| {
                        f.build_effective_module_state(module_id, m.type_id, is_overloaded, &ctx.sde)
                    });
                    let emp_range = mod_state_opt
                        .as_ref()
                        .map(|st| st.get_attribute(99, &ctx.sde))
                        .filter(|&r| r > 0.0)
                        .unwrap_or_else(|| mod_type.default_attributes.get(&99).copied().unwrap_or(3_000.0));
                    let sb_dmg = mod_state_opt
                        .as_ref()
                        .map(|st| DamageVector {
                            em: st.get_attribute(114, &ctx.sde),
                            explosive: st.get_attribute(116, &ctx.sde),
                            kinetic: st.get_attribute(117, &ctx.sde),
                            thermal: st.get_attribute(118, &ctx.sde),
                        })
                        .filter(|d| d.total() > 0.0)
                        .unwrap_or_else(|| DamageVector {
                            em: mod_type.default_attributes.get(&114).copied().unwrap_or(0.0),
                            explosive: mod_type.default_attributes.get(&116).copied().unwrap_or(0.0),
                            kinetic: mod_type.default_attributes.get(&117).copied().unwrap_or(0.0),
                            thermal: mod_type.default_attributes.get(&118).copied().unwrap_or(0.0),
                        });
                    let cap_need = mod_state_opt
                        .as_ref()
                        .map(|st| st.get_attribute(6, &ctx.sde))
                        .filter(|&c| c > 0.0)
                        .unwrap_or_else(|| mod_type.default_attributes.get(&6).copied().unwrap_or(30.0));
                    (emp_range, sb_dmg, cap_need)
                };
                if deduct_capacitor {
                    if let Ok(Some(mut cs)) = sys_handle.get_combat_state(ship_id).await {
                        if cs.capacitor < cap_need {
                            return Some(Err(BridgeRpcError::not_enough_capacitor(
                                Some(ship_id),
                                "smartbomb",
                                cap_need,
                                cs.capacitor,
                                format!("Smartbomb requires {cap_need:.1} GJ capacitor (have {:.1} GJ)", cs.capacitor),
                            )));
                        }
                        cs.capacitor -= cap_need;
                        let new_cap = cs.capacitor;
                        let _ = sys_handle.set_capacitor(ship_id, new_cap).await;
                    }
                }

                // Destroy/damage any in-flight missiles, scanner probes, and drones within smartbomb range (`feat:combat.smartbomb-aoe-damage`)
                let mut destroyed_missile_ids = Vec::new();
                let mut destroyed_probe_ids = Vec::new();
                let mut destroyed_drone_ids = Vec::new();
                let in_flight_ids: Vec<i64> = sys_handle
                    .step_active_missiles_snapshot()
                    .await
                    .into_iter()
                    .map(|m| m.missile_ball_id)
                    .collect();
                for mid in in_flight_ids {
                    if let Ok(Some((_, m_ball))) = sys_handle.get_ball_snapshot(mid).await {
                        if attacker_ball.position.distance(m_ball.position) <= emp_range {
                            let destroyed_now = sys_handle
                                .damage_in_flight_missile(mid, sb_dmg.total())
                                .await
                                .ok()
                                .flatten()
                                .unwrap_or(false);
                            if destroyed_now {
                                let _ = sys_handle.remove_ball(mid).await;
                                destroyed_missile_ids.push(mid);
                            }
                        }
                    }
                }
                // Apply AoE damage to all uncloaked dynamic ship/NPC/drone/probe balls within emp_range (including fleetmates!)
                ctx.systems.ensure_live_fighters_hydrated_if_unlocked_async(sys_id, &sys_handle).await;
                let all_balls = sys_handle.list_balls().await.unwrap_or_default();
                let mut hit_ball_ids = Vec::new();
                let mut illegal_capsuleer_hits: Vec<(i64, bool)> = Vec::new();
                for b in all_balls {
                    let is_probe_b = ctx.sde.types.get(&b.type_id).is_some_and(|t| matches!(t.group_id, 479 | 492 | 548 | 4088));
                    let is_drone_b = ctx.sde.types.get(&b.type_id).and_then(|t| ctx.sde.groups.get(&t.group_id)).is_some_and(|g| g.category_id == 18);
                    let is_targetable = is_combatant_ship_or_entity_ball(ctx, b.id, b.type_id) || is_drone_b || is_probe_b;
                    if b.id == ship_id || !is_targetable || destroyed_missile_ids.contains(&b.id) {
                        continue;
                    }
                    if attacker_ball.position.distance(b.position) <= emp_range {
                        if sys_handle
                            .get_combat_state(b.id)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|cs| cs.blocks_area_effect())
                        {
                            continue;
                        }
                        let victim_char_opt = ctx.db.with_snapshot(|snap| {
                            super::resolve_pvp_target_info_in_snap(snap, Some(sys_id), b.id, false, false)
                                .map(|(vcid, _)| vcid)
                        })
                        .or_else(|| sys_handle.active_drone(b.id).map(|d| d.owner_char_id))
                        .or_else(|| sys_handle.view().fighters.active_fighters.get(&b.id).map(|f| f.owner_char_id))
                        .or_else(|| sys_handle.view().active_scanner_probes.get(&b.id).map(|p| p.owner_char_id));
                        if let Ok(Some((applied, destroyed, _))) = crate::services::station_structure::structure_lifecycle_rpc::apply_damage_structure_or_ball(ctx, &sys_handle, sys_id, char_id, b.id, sb_dmg, 5.0, now_unix).await {
                            hit_ball_ids.push(b.id);
                            record_killmail_assist_action(ctx, b.id, char_id, attacker_ball.type_id, m.type_id, applied, false, now_unix);
                            if destroyed {
                                if is_probe_b && !destroyed_probe_ids.contains(&b.id) {
                                    destroyed_probe_ids.push(b.id);
                                }
                                if is_drone_b {
                                    destroyed_drone_ids.push(b.id);
                                }
                            }
                            if let Some(vcid) = victim_char_opt.filter(|&v| v != char_id) {
                                record_killmail_assist_action(ctx, vcid, char_id, attacker_ball.type_id, m.type_id, applied, false, now_unix);
                                if applied > 0.0 {
                                    crate::sp6_lifecycle::record_pvp_aggression_and_renew_logoff_timer(ctx, char_id, vcid, now_unix);
                                    let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                                    cw.get_or_create(char_id).pvp_timer_until_unix = now_unix.saturating_add(900);
                                    cw.get_or_create(vcid).pvp_timer_until_unix = now_unix.saturating_add(900);
                                }
                                let v_suspect_or_crim = {
                                    let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                                    let st = cw.get_or_create(vcid);
                                    st.is_suspect(now_unix) || st.is_criminal(now_unix)
                                };
                                let is_legal = ctx.db.with_snapshot(|snap| {
                                    is_legal_war_or_suspect_target(snap, char_id, vcid, now_unix)
                                        || has_limited_engagement_in_snap(snap, vcid, char_id, now_unix)
                                }) || v_suspect_or_crim;
                                ensure_mutual_limited_engagement_if(ctx, char_id, vcid, v_suspect_or_crim, now_unix);
                                if !is_legal {
                                    illegal_capsuleer_hits.push((
                                        vcid,
                                        eve_sde::classification::type_ids::is_capsule(b.type_id),
                                    ));
                                }
                            }
                            if let Ok(Some(t_cs)) = sys_handle.get_combat_state(b.id).await {
                                emit_combat_log_and_damage_state(
                                    ctx, char_id, victim_char_opt, ship_id, b.id, m.type_id, applied, false,
                                    (t_cs.shield_hp / t_cs.max_shield_hp.max(1.0)).clamp(0.0, 1.0),
                                    (t_cs.armor_hp / t_cs.max_armor_hp.max(1.0)).clamp(0.0, 1.0),
                                    (t_cs.structure_hp / t_cs.max_structure_hp.max(1.0)).clamp(0.0, 1.0),
                                    Some(sys_id),
                                );
                            }
                            if applied > 0.0 {
                                super::combat_npc_ai::record_npc_threat_event_with_attacker_char(
                                    ctx,
                                    b.id,
                                    ship_id,
                                    (char_id > 0).then_some(char_id),
                                    applied,
                                    false,
                                    false,
                                );
                            }
                            if destroyed {
                                handle_destroyed_ball_from_missile_or_aoe(ctx, sys_id, char_id, b.id, b.type_id, b.position, now_unix).await;
                            }
                        }
                    }
                }

                ctx.crimewatch
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .trigger_weapon_timer(char_id, now_unix);
                let mut concord_triggered = false;
                for (vcid, is_pod) in illegal_capsuleer_hits {
                    if sys_sec > 0.0 {
                        let is_new_agg = crate::services::combat_crimewatch::crimewatch_timers::is_new_pvp_aggression(ctx, char_id, vcid, is_pod, now_unix);
                        {
                            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                            cw.system_corruption_stages.insert(sys_id, crate::services::insurgency_services::insurgency_system_corruption_stage(ctx, sys_id));
                            let eval = cw.handle_combat_aggression_with_pod(
                                char_id, vcid, ship_id, sys_id, sys_sec, false, is_pod, now_unix,
                            );
                            if sys_sec >= 0.45
                                && matches!(eval, crate::combat::crimewatch::AggressionEvaluation::CriminalFlagTriggered { .. })
                            {
                                concord_triggered = true;
                            }
                            if sys_sec < 0.45 && is_pod {
                                let st = cw.get_or_create(char_id);
                                st.criminal_flag_until_unix = now_unix.saturating_add(900);
                                st.suspect_flag_until_unix = 0;
                            }
                        }
                        emit_crimewatch_timer_notifications(ctx, char_id, now_unix);
                        crate::services::combat_crimewatch::crimewatch_timers::record_illegal_pvp_penalties_if_new(
                            ctx, char_id, vcid, sys_id, sys_sec, is_pod, is_new_agg, now_unix,
                        );
                    }
                }

                return Some(Ok(PyRep::keyval([
                    ("moduleID", PyRep::Integer(module_id)),
                    ("empFieldRange", PyRep::Real(emp_range)),
                    (
                        "hitBallIDs",
                        PyRep::List(hit_ball_ids.into_iter().map(PyRep::Integer).collect()),
                    ),
                    (
                        "destroyedMissileIDs",
                        PyRep::List(destroyed_missile_ids.into_iter().map(PyRep::Integer).collect()),
                    ),
                    (
                        "destroyedProbeIDs",
                        PyRep::List(destroyed_probe_ids.into_iter().map(PyRep::Integer).collect()),
                    ),
                    (
                        "destroyedDroneIDs",
                        PyRep::List(destroyed_drone_ids.into_iter().map(PyRep::Integer).collect()),
                    ),
                    ("concordTriggered", PyRep::Bool(concord_triggered)),
                ])));
            }

            // 3. Bomb Launcher (`group_id == 862`, `feat:modules.bomb-launcher`, `feat:combat.bomb-damage-void-lockbreaker`)
            if mod_type.group_id == 862 {
                if let Err(e) = check_bomb_launcher_preconditions(ctx, char_id, sys_id, sys_sec) {
                    return Some(Err(e));
                }

                let (_bomb_item_id, bomb_type_id) = match resolve_and_consume_aoe_launcher_charge(
                    ctx,
                    char_id,
                    ship_id,
                    module_id,
                    mod_type,
                    m.flag_id,
                    &[90, 863, 864],
                    "Bomb Launcher has no bomb charge loaded",
                ) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };

                let bomb_sde = &ctx.sde.types[&bomb_type_id];
                let bomb_vel = bomb_sde.default_attributes.get(&37).copied().unwrap_or(2_500.0);
                let bomb_delay_s =
                    bomb_sde.default_attributes.get(&281).copied().unwrap_or(12_000.0) / 1_000.0;
                let flight_dist = bomb_vel * bomb_delay_s; // 30,000 m (30 km)
                let exp_radius = bomb_sde.default_attributes.get(&654).copied().unwrap_or(400.0).max(1.0);
                let raw_blast_radius = bomb_sde.default_attributes.get(&99).copied().unwrap_or(15_000.0);
                let blast_radius = raw_blast_radius.max(exp_radius);
                let bomb_dmg = DamageVector {
                    em: bomb_sde.default_attributes.get(&114).copied().unwrap_or(0.0),
                    explosive: bomb_sde.default_attributes.get(&116).copied().unwrap_or(0.0),
                    kinetic: bomb_sde.default_attributes.get(&117).copied().unwrap_or(0.0),
                    thermal: bomb_sde.default_attributes.get(&118).copied().unwrap_or(0.0),
                };
                let neut_amount_base = bomb_sde.default_attributes.get(&97).copied().unwrap_or(0.0);
                let is_lockbreaker = bomb_sde.group_id == 863;

                let dir = if attacker_ball.velocity.length() > 1e-3 {
                    attacker_ball.velocity.normalize()
                } else if let Some(tid) = target_id_opt {
                    if let Ok(Some((_, tb))) = sys_handle.get_ball_snapshot(tid).await {
                        let d = tb.position - attacker_ball.position;
                        if d.length() > 1e-3 {
                            d.normalize()
                        } else {
                            DVec3::X
                        }
                    } else {
                        DVec3::X
                    }
                } else {
                    DVec3::X
                };
                let detonation_pos = attacker_ball.position + dir * flight_dist;

                ctx.systems.ensure_live_fighters_hydrated_if_unlocked_async(sys_id, &sys_handle).await;
                let all_balls = sys_handle.list_balls().await.unwrap_or_default();
                let mut hit_targets = Vec::new();
                let mut total_dmg_applied = 0.0;
                let mut total_cap_neutralized = 0.0;
                let mut locks_broken_targets = Vec::new();

                for b in all_balls {
                    if !is_combatant_ship_or_entity_ball(ctx, b.id, b.type_id) {
                        continue;
                    }
                    if b.position.distance(detonation_pos) <= blast_radius {
                        let bomb_vic = ctx.db.with_snapshot(|snap| {
                            super::resolve_pvp_target_info_in_snap(snap, Some(sys_id), b.id, false, false)
                                .map(|(vcid, _)| vcid)
                        })
                        .or_else(|| sys_handle.view().fighters.active_fighters.get(&b.id).map(|f| f.owner_char_id));
                        if sys_handle
                            .get_combat_state(b.id)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|cs| cs.blocks_area_effect())
                        {
                            continue;
                        }
                        let target_sig = if let Ok(Some(cs)) = sys_handle.get_combat_state(b.id).await {
                            if cs.signature_radius > 0.0 {
                                cs.signature_radius
                            } else {
                                b.radius.max(35.0)
                            }
                        } else {
                            b.radius.max(35.0)
                        };
                        let sig_factor = (target_sig / exp_radius).min(1.0);
                        let scaled_dmg = bomb_dmg.scaled(sig_factor);
                        if scaled_dmg.total() > 0.0 {
                            if let Ok(Some((app, destroyed, _))) = crate::services::station_structure::structure_lifecycle_rpc::apply_damage_structure_or_ball(ctx, &sys_handle, sys_id, char_id, b.id, scaled_dmg, 12.0, now_unix).await {
                                total_dmg_applied += app;
                                hit_targets.push(b.id);
                                record_killmail_assist_action(
                                    ctx,
                                    b.id,
                                    char_id,
                                    attacker_ball.type_id,
                                    bomb_type_id,
                                    app,
                                    false,
                                    now_unix,
                                );
                                if app > 0.0 {
                                    if let Some(vcid) = bomb_vic.filter(|&v| v != char_id) {
                                        record_killmail_assist_action(
                                            ctx,
                                            vcid,
                                            char_id,
                                            attacker_ball.type_id,
                                            bomb_type_id,
                                            app,
                                            false,
                                            now_unix,
                                        );
                                        crate::sp6_lifecycle::record_pvp_aggression_and_renew_logoff_timer(ctx, char_id, vcid, now_unix);
                                        {
                                            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                                            cw.get_or_create(char_id).pvp_timer_until_unix = now_unix.saturating_add(900);
                                            cw.get_or_create(vcid).pvp_timer_until_unix = now_unix.saturating_add(900);
                                        }
                                        let v_suspect_or_crim = {
                                            let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                                            let st = cw.get_or_create(vcid);
                                            st.is_suspect(now_unix) || st.is_criminal(now_unix)
                                        };
                                        let is_legal = ctx.db.with_snapshot(|snap| {
                                            is_legal_war_or_suspect_target(snap, char_id, vcid, now_unix)
                                                || has_limited_engagement_in_snap(snap, vcid, char_id, now_unix)
                                        }) || v_suspect_or_crim;
                                        ensure_mutual_limited_engagement_if(ctx, char_id, vcid, v_suspect_or_crim, now_unix);
                                        if !is_legal && sys_sec > 0.0 {
                                            let is_pod = b.type_id == 670;
                                            let is_new_agg = crate::services::combat_crimewatch::crimewatch_timers::is_new_pvp_aggression(ctx, char_id, vcid, is_pod, now_unix);
                                            {
                                                let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
                                                let _ = cw.handle_combat_aggression_with_pod(
                                                    char_id, vcid, ship_id, sys_id, sys_sec, false, is_pod, now_unix,
                                                );
                                                if sys_sec < 0.45 && is_pod {
                                                    let st = cw.get_or_create(char_id);
                                                    st.criminal_flag_until_unix = now_unix.saturating_add(900);
                                                    st.suspect_flag_until_unix = 0;
                                                }
                                            }
                                            crate::services::combat_crimewatch::crimewatch_timers::record_illegal_pvp_penalties_if_new(
                                                ctx, char_id, vcid, sys_id, sys_sec, is_pod, is_new_agg, now_unix,
                                            );
                                        }
                                    }
                                }
                                if let Ok(Some(t_cs)) = sys_handle.get_combat_state(b.id).await {
                                    emit_combat_log_and_damage_state(
                                        ctx,
                                        char_id,
                                        bomb_vic,
                                        ship_id,
                                        b.id,
                                        bomb_type_id,
                                        app,
                                        false,
                                        (t_cs.shield_hp / t_cs.max_shield_hp.max(1.0)).clamp(0.0, 1.0),
                                        (t_cs.armor_hp / t_cs.max_armor_hp.max(1.0)).clamp(0.0, 1.0),
                                        (t_cs.structure_hp / t_cs.max_structure_hp.max(1.0)).clamp(0.0, 1.0),
                                        Some(sys_id),
                                    );
                                }
                                if app > 0.0 {
                                    super::combat_npc_ai::record_npc_threat_event_with_attacker_char(
                                        ctx,
                                        b.id,
                                        ship_id,
                                        (char_id > 0).then_some(char_id),
                                        app,
                                        false,
                                        false,
                                    );
                                }
                                if destroyed {
                                    handle_destroyed_ball_from_missile_or_aoe(
                                        ctx,
                                        sys_id,
                                        char_id,
                                        b.id,
                                        b.type_id,
                                        b.position,
                                        ctx.now_unix(),
                                    )
                                    .await;
                                }
                            }
                        }
                        if neut_amount_base > 0.0 {
                            if let Ok(Some(cs)) = sys_handle.get_combat_state(b.id).await {
                                let drain = (neut_amount_base * sig_factor).min(cs.capacitor);
                                let new_cap = (cs.capacitor - drain).max(0.0);
                                total_cap_neutralized += drain;
                                let _ = sys_handle.set_capacitor(b.id, new_cap).await;
                            }
                        }
                        if is_lockbreaker {
                            let cleared = sys_handle.clear_target_locks(b.id).await.unwrap_or(0);
                            if cleared > 0 {
                                locks_broken_targets.push(b.id);
                            }
                            if let Some(vcid) = ctx.db.with_snapshot(|snap| {
                                snap.characters
                                    .values()
                                    .find(|c| c.active_ship_id == b.id)
                                    .map(|c| c.character_id)
                            }) {
                                ctx.emit_typed(
                                    NotificationTarget::Character(vcid),
                                    crate::router::notify_registry::OnTargetClear {
                                        targets_to_skip: Vec::new(),
                                    },
                                );
                            }
                        }
                    }
                }

                ctx.crimewatch
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .trigger_weapon_timer(char_id, now_unix);
                return Some(Ok(PyRep::keyval([
                    ("moduleID", PyRep::Integer(module_id)),
                    ("bombTypeID", PyRep::Integer(bomb_type_id as i64)),
                    ("flightDistanceMeters", PyRep::Real(flight_dist)),
                    ("blastRadiusMeters", PyRep::Real(blast_radius)),
                    ("explosionRadiusMeters", PyRep::Real(exp_radius)),
                    ("totalDamageApplied", PyRep::Real(total_dmg_applied)),
                    ("totalCapNeutralized", PyRep::Real(total_cap_neutralized)),
                    (
                        "hitTargetIDs",
                        PyRep::List(hit_targets.into_iter().map(PyRep::Integer).collect()),
                    ),
                    (
                        "locksBrokenTargetIDs",
                        PyRep::List(locks_broken_targets.into_iter().map(PyRep::Integer).collect()),
                    ),
                ])));
            }

            // 4. Defender Launcher (`group_id == 512`, `feat:modules.missile-defender`, `feat:combat.missile-flight-physics-destruction`)
            if mod_type.group_id == 512 {
                let (_def_item_id, def_type_id) = match resolve_and_consume_aoe_launcher_charge(
                    ctx,
                    char_id,
                    ship_id,
                    module_id,
                    mod_type,
                    m.flag_id,
                    &[88],
                    "Defender Launcher has no Defender Missile loaded",
                ) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                let intercepted_missile_id = sys_handle
                    .intercept_in_flight_missile(target_id_opt)
                    .await
                    .ok()
                    .flatten();
                if let Some(mid) = intercepted_missile_id {
                    let _ = sys_handle.remove_ball(mid).await;
                }
                return Some(Ok(PyRep::keyval([
                    ("moduleID", PyRep::Integer(module_id)),
                    ("defenderTypeID", PyRep::Integer(def_type_id as i64)),
                    (
                        "interceptedMissileID",
                        intercepted_missile_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                    ),
                ])));
            }

    None
}

/// Computes `(max_velocity_ms, flight_time_s, max_flight_range_m)` for a missile or breacher launcher charge (#1247).
#[inline]
pub(crate) fn compute_missile_flight_kinematics(
    fit: &eve_dogma::ShipFittingEngine,
    module_id: i64,
    charge_type: Option<&eve_sde::InvType>,
    sde: &eve_sde::SdeRegistry,
) -> (f64, f64, f64) {
    let missile_vel = {
        let v = fit.get_charge_effective_attribute(module_id, 37, sde);
        if v > 0.0 {
            v
        } else {
            charge_type
                .and_then(|ct| ct.default_attributes.get(&37).copied())
                .unwrap_or(3_750.0)
        }
    };
    let flight_time_s = {
        let v = fit.get_charge_effective_attribute(module_id, 281, sde);
        let ms = if v > 0.0 {
            v
        } else {
            charge_type
                .and_then(|ct| ct.default_attributes.get(&281).copied())
                .unwrap_or(5_000.0)
        };
        ms / 1_000.0
    };
    (missile_vel, flight_time_s, missile_vel * flight_time_s)
}

/// Computes the hull-surface launch position on `attacker_ball` toward `target_ball`,
/// clamping forward offset so overlapping hulls never spawn a missile past the target's surface (#1247).
#[inline]
pub(crate) fn compute_missile_surface_spawn_pos(
    attacker_ball: &eve_destiny::Ball,
    target_ball: Option<&eve_destiny::Ball>,
) -> DVec3 {
    let Some(tb) = target_ball else {
        return attacker_ball.position;
    };
    let delta = tb.position - attacker_ball.position;
    let center_dist = delta.length();
    let aim_dir = if center_dist > 1e-6 {
        delta / center_dist
    } else {
        DVec3::X
    };
    let forward_offset = attacker_ball
        .radius
        .max(0.0)
        .min((center_dist - tb.radius.max(0.0)).max(0.0));
    attacker_ball.position + aim_dir * forward_offset
}

#[allow(clippy::too_many_arguments)]
pub async fn activate_missile_or_breacher_launcher(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    now_unix: u64,
    module_id: i64,
    m: &eve_dogma::FittedModule,
    fit: &eve_dogma::ShipFittingEngine,
    charge_type_id: u32,
    charge_type: &eve_sde::InvType,
    attacker_ball: &eve_destiny::Ball,
    target_ball_id: i64,
    base_dmg: DamageVector,
    is_fof_missile: bool,
    is_breacher_pod: bool,
    has_explicit_target: bool,
) -> Result<PyRep, BridgeRpcError> {
    let sys_handle = ctx
        .systems
        .try_wake_for_weapon_effects_seed(sys_id)
        .map_err(|err| {
            eve_proto::BridgeRpcError::from_client_error(eve_proto::ClientError::Internal(
                err.to_string(),
            ))
        })?;
    activate_missile_or_breacher_launcher_on_handle(
        ctx, &sys_handle, char_id, ship_id, sys_id, now_unix, module_id, m, fit, charge_type_id,
        charge_type, attacker_ball, target_ball_id, base_dmg, is_fof_missile, is_breacher_pod,
        has_explicit_target,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn activate_missile_or_breacher_launcher_on_handle(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    now_unix: u64,
    module_id: i64,
    m: &eve_dogma::FittedModule,
    fit: &eve_dogma::ShipFittingEngine,
    charge_type_id: u32,
    charge_type: &eve_sde::InvType,
    attacker_ball: &eve_destiny::Ball,
    target_ball_id: i64,
    base_dmg: DamageVector,
    is_fof_missile: bool,
    is_breacher_pod: bool,
    has_explicit_target: bool,
) -> Result<PyRep, BridgeRpcError> {
                let (missile_vel, flight_time_s, _) =
                    compute_missile_flight_kinematics(fit, module_id, Some(charge_type), &ctx.sde);
                let missile_hp = charge_type.default_attributes.get(&9).copied().unwrap_or(60.0);
                let exp_vel = {
                    let v = fit.get_charge_effective_attribute(module_id, 653, &ctx.sde);
                    if v > 0.0 { v } else { charge_type.default_attributes.get(&653).copied().unwrap_or(170.0) }
                };
                let exp_rad = {
                    let v = fit.get_charge_effective_attribute(module_id, 654, &ctx.sde);
                    if v > 0.0 { v } else { charge_type.default_attributes.get(&654).copied().unwrap_or(40.0) }
                };
                let drf = {
                    let v = fit.get_charge_effective_attribute(module_id, 1353, &ctx.sde);
                    if v > 0.0 { v } else { charge_type.default_attributes.get(&1353).copied().unwrap_or(0.604) }
                };
                let dot_dur_s = charge_type.default_attributes.get(&5735).copied().unwrap_or(40_000.0) / 1_000.0;
                let dot_flat = charge_type.default_attributes.get(&5736).copied().unwrap_or(200.0);
                let dot_pct = charge_type.default_attributes.get(&5737).copied().unwrap_or(0.6) / 100.0;

                let spawn_pos = {
                    let target_ball_opt = sys_handle
                        .get_ball_snapshot(target_ball_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|(_, b)| b);
                    compute_missile_surface_spawn_pos(attacker_ball, target_ball_opt.as_ref())
                };

                let missile_ball_id = ctx.db.with_mut_snapshot(|snap| {
                    snap.next_entity_id += 1;
                    snap.next_entity_id
                });
                sys_handle
                    .spawn_ball_with_combat(
                        eve_destiny::Ball {
                            id: missile_ball_id,
                            type_id: charge_type_id,
                            position: spawn_pos,
                            velocity: DVec3::ZERO,
                            max_velocity: missile_vel,
                            inertia: 0.1,
                            mass: charge_type.mass.max(1.0),
                            radius: 5.0,
                            speed_fraction: 1.0,
                            mode: eve_destiny::MovementMode::Follow {
                                target_id: target_ball_id,
                                range: 0.0,
                            },
                        },
                        eve_destiny::CombatState {
                            shield_hp: 0.0,
                            max_shield_hp: 0.0,
                            armor_hp: 0.0,
                            max_armor_hp: 0.0,
                            structure_hp: missile_hp,
                            max_structure_hp: missile_hp,
                            signature_radius: 5.0,
                            ..eve_destiny::CombatState::default()
                        },
                    )
                    .await
                    .map_err(|err| {
                        eve_proto::BridgeRpcError::from_client_error(
                            eve_proto::ClientError::Internal(err),
                        )
                    })?;

                let in_flight = InFlightMissileState {
                    missile_ball_id,
                    solar_system_id: sys_id,
                    attacker_char_id: char_id,
                    attacker_ship_id: ship_id,
                    launcher_module_id: module_id,
                    launcher_type_id: m.type_id,
                    missile_type_id: charge_type_id,
                    target_ball_id,
                    max_velocity: missile_vel,
                    flight_time_s,
                    remaining_flight_s: flight_time_s,
                    hp: missile_hp,
                    max_hp: missile_hp,
                    base_damage: base_dmg,
                    explosion_radius: exp_rad,
                    explosion_velocity: exp_vel,
                    drf,
                    is_fof: is_fof_missile,
                    is_breacher_pod,
                    breacher_dot_duration_s: dot_dur_s,
                    breacher_flat_cap: dot_flat,
                    breacher_pct_cap: dot_pct,
                    destroyed: false,
                    expired: false,
                    impacted: false,
                    applied_damage: 0.0,
                };
                if let Err(err) = sys_handle.upsert_in_flight_missile(in_flight).await {
                    let _ = sys_handle.remove_ball(missile_ball_id).await;
                    return Err(eve_proto::BridgeRpcError::from_client_error(
                        eve_proto::ClientError::Internal(err),
                    ));
                }

                let victim_char_opt = ctx.db.with_snapshot(|snap| {
                    super::resolve_pvp_target_info_in_snap(
                        snap, Some(sys_id), target_ball_id, true, false,
                    )
                    .map(|(vcid, _)| vcid)
                });
                if let Some(vcid) = victim_char_opt.filter(|&v| v != char_id) {
                    ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner()).trigger_weapon_timer(char_id, now_unix);
                    crate::sp6_lifecycle::record_pvp_aggression_and_renew_logoff_timer(ctx, char_id, vcid, now_unix);
                } else {
                    crate::sp6_lifecycle::record_npc_aggression_timer(ctx, char_id, now_unix);
                }
                let defer_impact = is_fof_missile && has_explicit_target;
                if defer_impact {
                    return Ok(PyRep::keyval([
                        ("moduleID", PyRep::Integer(module_id)),
                        ("missileBallID", PyRep::Integer(missile_ball_id)),
                        ("missileTypeID", PyRep::Integer(charge_type_id as i64)),
                        ("targetID", PyRep::Integer(target_ball_id)),
                        ("maxVelocity", PyRep::Real(missile_vel)),
                        ("flightTimeSeconds", PyRep::Real(flight_time_s)),
                        ("missileHP", PyRep::Real(missile_hp)),
                        ("inFlight", PyRep::Bool(true)),
                    ]));
                }

                // Simulate full missile flight immediately when deferImpact is false
                let completed = step_missiles_and_breachers(ctx, sys_id, flight_time_s + 0.01).await;
                let resolved_ms = completed
                    .into_iter()
                    .find(|m| m.missile_ball_id == missile_ball_id)
                    .or_else(|| sys_handle.in_flight_missile(missile_ball_id));
                let resolved_ms = match resolved_ms {
                    Some(ms) => ms,
                    None => sys_handle
                        .get_in_flight_missile(missile_ball_id)
                        .await
                        .ok_or_else(|| {
                            eve_proto::BridgeRpcError::from_client_error(
                                eve_proto::ClientError::Internal(format!(
                                    "In-flight missile {missile_ball_id} unavailable after flight resolution"
                                )),
                            )
                        })?,
                };

                let mut dot_tick_applied = 0.0;
                if is_breacher_pod && resolved_ms.impacted {
                    let _ = step_missiles_and_breachers(ctx, sys_id, 1.0).await;
                    dot_tick_applied = sys_handle
                        .get_active_breacher_dot(target_ball_id)
                        .await
                        .map(|d| d.tick_damage)
                        .unwrap_or(0.0);
                }

                let total_applied = resolved_ms.applied_damage + dot_tick_applied;
                record_killmail_assist_action(
                    ctx,
                    target_ball_id,
                    char_id,
                    attacker_ball.type_id,
                    m.type_id,
                    total_applied,
                    false,
                    now_unix,
                );
                return Ok(PyRep::keyval([
                    ("moduleID", PyRep::Integer(module_id)),
                    ("targetID", PyRep::Integer(target_ball_id)),
                    ("missileBallID", PyRep::Integer(missile_ball_id)),
                    ("missileTypeID", PyRep::Integer(charge_type_id as i64)),
                    ("appliedDamage", PyRep::Real(total_applied)),
                    ("impacted", PyRep::Bool(resolved_ms.impacted)),
                    ("expired", PyRep::Bool(resolved_ms.expired)),
                    ("destroyedInFlight", PyRep::Bool(resolved_ms.destroyed)),
                    ("isFoF", PyRep::Bool(is_fof_missile)),
                    ("isBreacherPod", PyRep::Bool(is_breacher_pod)),
                    ("breacherTickDPS", PyRep::Real(dot_tick_applied)),
                ]));
}

#[cfg(test)]
#[path = "combat_missiles_aoe_tests.rs"]
mod combat_missiles_aoe_tests;
