//! Pure `Ballpark`, `TacticalSystemRuntime`, `SdeRegistry`, and `&mut WorldStateSnapshot`
//! tactical/module/navigation helpers owned by `system_actor` (`#1681` Track 3d-4).
//!
//! Moved downward from upper `world-sim` `services/` modules (`tactical_module_mechanics`,
//! `tactical_modules_probes`, `tactical_modules_superweapon_ops`, `pve_dungeon_runtime_hooks`,
//! `space_nav_movement_guard`, `mining_phased_autotarget`, and `fitting_ewar_capital`) so
//! `system_actor/**` executes ballpark ticks, probe cleanup, thermodynamics, EWAR classification,
//! and warp checks without upward `runtime -> world-sim` dependencies, while the original
//! `services/` modules re-export these items downward for 100% source compatibility.

#![forbid(unsafe_code)]

use super::npc_tactical_state_types::{ActiveWubbleDebuff, TacticalSystemRuntime};
use super::post_unlock::{
    PostCommitBallparkOp, PostUnlockCommitCallback, PostUnlockOps, PostUnlockSnapOp,
};
use super::types::{ActiveModuleCycle, PendingCycleAction};
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository, WorldStateSnapshot};
use eve_destiny::{BallId, Ballpark};
use eve_dogma::ShipFittingEngine;
use eve_sde::classification::{cat_ids, classify_slot_flag, SlotKind};
use eve_sde::{attr_ids, InvType, SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

const TYPE_NANITE_REPAIR_PASTE: TypeId = 28_668;
pub(in crate::system_actor) const NON_COMBATANT_CONTAINER_GROUPS: [u32; 5] = [12, 186, 340, 448, 649];
const REMOTE_ASSISTANCE_GROUPS: [u32; 9] = [41, 67, 209, 290, 325, 585, 1697, 1698, 2018];

#[inline]
fn is_ship_fitting_slot_flag(flag: InventoryFlag) -> bool {
    matches!(
        classify_slot_flag(flag as u16),
        SlotKind::Low | SlotKind::Med | SlotKind::High | SlotKind::Rig | SlotKind::Subsystem
    )
}

/// Cleans up warp-bubble, probe, and active wubble-debuff tracking when `ball_id` leaves
/// `ballpark` (probe expiry/destruction, ship dock/jump/removal, or combat destruction).
pub fn on_probe_ball_removed_in_actor(
    ballpark: &mut Ballpark,
    tactical: &mut TacticalSystemRuntime,
    ball_id: BallId,
) {
    ballpark.remove_warp_bubble(ball_id);
    ballpark.active_wubble_multipliers.remove(&ball_id);
    tactical.active_wubble_debuffs.remove(&ball_id);
    tactical.active_interdiction_probes.remove(&ball_id);
    tactical
        .pending_wubble_probes
        .retain(|p| p.probe_id != ball_id);
}

/// Advances lifetimes of active interdiction probes in `ballpark` and despawns expired probes & bubbles.
pub fn step_interdiction_probes_lifetime(
    ballpark: &mut Ballpark,
    tactical: &mut TacticalSystemRuntime,
    dt: f64,
) {
    let mut expired_ids = Vec::new();
    for (&pid, probe) in tactical.active_interdiction_probes.iter_mut() {
        if probe.solar_system_id == ballpark.solar_system_id {
            probe.remaining_s -= dt;
            if probe.remaining_s <= 1e-6 {
                expired_ids.push(pid);
            }
        }
    }
    for &pid in &expired_ids {
        tactical.active_interdiction_probes.remove(&pid);
        tactical.pending_wubble_probes.retain(|p| p.probe_id != pid);
    }
    for pid in expired_ids {
        ballpark.remove_warp_bubble(pid);
        let _ = ballpark.remove_ball(pid);
    }
}

pub fn is_combatant_ship_or_entity_ball(
    sde_opt: Option<&Arc<SdeRegistry>>,
    db_opt: Option<&Arc<WorldRepository>>,
    ball_id: i64,
    ball_type_id: u32,
) -> bool {
    if (40_000_000..80_000_000).contains(&ball_id) {
        return false;
    }
    let eff_tid = if ball_type_id != 0 {
        ball_type_id
    } else {
        db_opt
            .and_then(|db| db.with_snapshot(|s| s.items.get(&ball_id).map(|i| i.type_id)))
            .unwrap_or(0)
    };
    if eff_tid != 0 {
        if let Some(t) = sde_opt.and_then(|sde| sde.types.get(&eff_tid)) {
            if NON_COMBATANT_CONTAINER_GROUPS.contains(&t.group_id) {
                return false;
            }
            return matches!(
                t.category_id,
                cat_ids::SHIP
                    | cat_ids::ENTITY
                    | cat_ids::DRONE
                    | cat_ids::STRUCTURE
                    | cat_ids::FIGHTER
            );
        }
    }
    true
}

/// Returns active Stasis Webification Probe velocity multipliers (`0.05..=1.0`) currently affecting balls in `ballpark`.
pub fn active_wubble_multipliers_for_ballpark(ballpark: &Ballpark) -> HashMap<i64, f64> {
    ballpark
        .active_wubble_multipliers
        .iter()
        .map(|(&ball_id, &mult)| (ball_id, mult))
        .collect()
}

/// Advances pending Stasis Webification Probes and active non-stacking wubble debuffs without
/// overwriting `ball.max_velocity` directly (`reconcile_tackle_and_bubbles` composes them non-destructively).
pub fn step_wubble_probes_and_debuffs(
    ballpark: &mut Ballpark,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<WorldRepository>>,
    tactical: &mut TacticalSystemRuntime,
    dt: f64,
) {
    tactical.active_wubble_debuffs.retain(|_, debuff| {
        debuff.remaining_s -= dt;
        debuff.remaining_s > 1e-6
    });

    let mut dead_or_detonated_ids = Vec::new();
    let pending = std::mem::take(&mut tactical.pending_wubble_probes);
    let mut kept_pending = Vec::with_capacity(pending.len());
    for mut probe in pending {
        if probe.solar_system_id != ballpark.solar_system_id {
            kept_pending.push(probe);
            continue;
        }
        let probe_alive = ballpark.balls.contains_key(&probe.probe_id)
            && ballpark
                .combat_states
                .get(&probe.probe_id)
                .is_none_or(|cs| cs.structure_hp > 0.0);
        if !probe_alive {
            tactical.active_interdiction_probes.remove(&probe.probe_id);
            dead_or_detonated_ids.push(probe.probe_id);
            continue;
        }
        probe.remaining_arming_s -= dt;
        if probe.remaining_arming_s <= 1e-6 {
            for (&sid, ball) in &ballpark.balls {
                if is_combatant_ship_or_entity_ball(
                    sde_opt.as_ref(),
                    db_opt.as_ref(),
                    sid,
                    ball.type_id,
                ) && (ball.position - probe.position).length() <= probe.radius_m
                {
                    tactical.active_wubble_debuffs.insert(
                        sid,
                        ActiveWubbleDebuff {
                            remaining_s: probe.duration_s,
                            velocity_multiplier: probe.velocity_multiplier,
                        },
                    );
                }
            }
            tactical.active_interdiction_probes.remove(&probe.probe_id);
            dead_or_detonated_ids.push(probe.probe_id);
        } else {
            kept_pending.push(probe);
        }
    }
    tactical.pending_wubble_probes = kept_pending;

    ballpark.active_wubble_multipliers.clear();
    for (&sid, debuff) in &tactical.active_wubble_debuffs {
        if ballpark.balls.contains_key(&sid) {
            ballpark
                .active_wubble_multipliers
                .insert(sid, debuff.velocity_multiplier);
        }
    }
    for pid in dead_or_detonated_ids {
        ballpark.remove_warp_bubble(pid);
        let _ = ballpark.remove_ball(pid);
    }
}

/// Pure snapshot predicate returning `true` when `ball_id` is a live destructible dungeon object
/// (optionally filtered to `sys_id_opt`).
pub(crate) fn has_live_destructible_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id_opt: Option<SolarSystemId>,
    ball_id: i64,
) -> bool {
    if ball_id <= 0 {
        return false;
    }
    snap.dungeon_runtime.instances.values().any(|inst| {
        let inst_finished = inst.completed || inst.failed || inst.despawned;
        !inst.despawned
            && sys_id_opt.is_none_or(|sid| inst.solar_system_id == sid)
            && inst.rooms.iter().any(|r| {
                r.objects.iter().any(|o| {
                    (!inst_finished || o.is_container || o.is_hackable)
                        && o.ball_id == ball_id
                        && o.spawned
                        && !o.destroyed
                        && o.destructible
                })
            })
    })
}

pub(crate) fn fire_lance_warmup_in_ballpark(
    ballpark: &mut Ballpark,
    cycle: &ActiveModuleCycle,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<WorldRepository>>,
    pending_cycle_actions: &mut Vec<PendingCycleAction>,
    destroyed_balls: &mut Vec<(i64, Option<i64>)>,
) {
    let Some(ship_ball) = ballpark.balls.get(&cycle.ship_id) else {
        return;
    };
    let ship_pos = ship_ball.position;
    let attacker_ship_type_id = ship_ball.type_id;
    let beam_dir = cycle.lance_beam_dir.unwrap_or(DVec3::X);
    let mod_attrs = sde_opt
        .as_ref()
        .and_then(|s| s.types.get(&cycle.module_type_id))
        .map(|t| &t.default_attributes);
    let beam_len = mod_attrs.and_then(|a| a.get(&54).copied()).unwrap_or(200_000.0);
    let beam_radius = mod_attrs.and_then(|a| a.get(&2263).copied()).unwrap_or(2_500.0);
    let dmg_sig = mod_attrs.and_then(|a| a.get(&552).copied()).unwrap_or(5_000.0).max(1.0);
    let lock_s = mod_attrs.and_then(|a| a.get(&2427).copied()).unwrap_or(300_000.0) / 1000.0;
    let candidates: Vec<(i64, u32, DVec3)> = ballpark
        .balls
        .values()
        .filter(|b| {
            b.id != cycle.ship_id
                && (is_combatant_ship_or_entity_ball(
                    sde_opt.as_ref(),
                    db_opt.as_ref(),
                    b.id,
                    b.type_id,
                ) || db_opt.as_ref().is_some_and(|db| {
                    db.with_snapshot(|snap| {
                        has_live_destructible_dungeon_object_in_snap(snap, None, b.id)
                    })
                }))
        })
        .map(|b| (b.id, b.type_id, b.position))
        .collect();
    let mut hits = Vec::new();
    for (bid, _tid, bpos) in candidates {
        let to_b = bpos - ship_pos;
        let along = to_b.dot(beam_dir);
        let perp = (to_b - beam_dir * along).length();
        if along > 0.0 && along <= beam_len && perp <= beam_radius {
            let skip_target = ballpark
                .combat_states
                .get(&bid)
                .is_some_and(|v_cs| v_cs.blocks_area_effect());
            if skip_target {
                continue;
            }
            let target_sig = ballpark
                .combat_states
                .get(&bid)
                .map(|cs| cs.signature_radius.max(1.0))
                .unwrap_or(dmg_sig);
            let sig_scale = (target_sig / dmg_sig).min(1.0);
            let scaled_dmg = cycle.damage_vector.scaled(sig_scale);
            let mut applied_dmg = 0.0;
            if let Some((app, destroyed, _)) = ballpark.apply_damage_to_ball(bid, scaled_dmg) {
                applied_dmg = app;
                if destroyed {
                    destroyed_balls.push((bid, cycle.owner_char_id));
                }
            }
            hits.push((bid, applied_dmg));
        }
    }
    if let Some(c_cs) = ballpark.combat_states.get_mut(&cycle.ship_id) {
        c_cs.lance_disrupted_remaining_s =
            c_cs.lance_disrupted_remaining_s.max((lock_s - 15.0).max(0.0));
        c_cs.is_tethered = false;
    }
    if let Some(c_ball) = ballpark.balls.get_mut(&cycle.ship_id) {
        c_ball.velocity = DVec3::ZERO;
        c_ball.speed_fraction = 0.0;
    }
    if let Some(attacker_char_id) = cycle.owner_char_id {
        pending_cycle_actions.push(PendingCycleAction::LanceBeamFired {
            attacker_char_id,
            attacker_ship_id: cycle.ship_id,
            attacker_ship_type_id,
            module_id: cycle.module_id,
            module_type_id: cycle.module_type_id,
            hits,
        });
    }
}

/// Sync check executed while holding a `Ballpark` reference (e.g. `reconnect_character_in_space_sync`).
pub(crate) fn can_warp_in_ballpark(bp: &Ballpark, ship_id: i64) -> bool {
    if bp.is_ball_scrambled(ship_id) {
        return false;
    }
    if let Some(cs) = bp.combat_states.get(&ship_id) {
        if cs.lance_disrupted_remaining_s > 0.0 {
            return false;
        }
        if cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0 && !cs.is_covert_cloak {
            return false;
        }
    }
    true
}

/// Returns `true` if `cycle` represents an offensive/hostile projection rather than friendly
/// remote assistance (remote repairers, remote cap transmitters, remote tracking/sensor links).
pub fn is_offensive_aggressor_cycle(c: &ActiveModuleCycle, sde: Option<&SdeRegistry>) -> bool {
    if c.remote_shield_amount > 0.0
        || c.remote_armor_amount > 0.0
        || c.remote_hull_amount > 0.0
        || c.remote_cap_amount > 0.0
    {
        return false;
    }
    if let Some(sde) = sde {
        if sde
            .types
            .get(&c.module_type_id)
            .is_some_and(|t| REMOTE_ASSISTANCE_GROUPS.contains(&t.group_id))
        {
            return false;
        }
        if !c.effect_name.is_empty()
            && sde
                .dogma_effects()
                .values()
                .find(|e| e.name == c.effect_name)
                .is_some_and(|e| e.is_assistance && !e.is_offensive)
        {
            return false;
        }
    }
    true
}

pub(crate) fn ewar_jamming_type(
    mod_type: &InvType,
    charge_type_id: Option<u32>,
    disables_target_mwd_mjd: bool,
    hic_bubble_radius_m: Option<f64>,
) -> Option<&'static str> {
    match mod_type.group_id {
        52 => Some(if disables_target_mwd_mjd {
            "warpScramblerMWD"
        } else {
            "warpScrambler"
        }),
        899 if hic_bubble_radius_m.is_none() => Some(if charge_type_id == Some(45010) {
            "warpScramblerMWD"
        } else {
            "focusedWarpScrambler"
        }),
        65 | 1672 => Some("webify"),
        201 => Some("electronic"),
        208 => Some("ewRemoteSensorDamp"),
        291 => Some(
            if mod_type.effect_ids.contains(&6425) || mod_type.name.contains("Guidance") {
                "ewGuidanceDisrupt"
            } else {
                "ewTrackingDisrupt"
            },
        ),
        379 => Some("ewTargetPaint"),
        71 => Some("ewEnergyNeut"),
        68 => Some("ewEnergyVampire"),
        _ => None,
    }
}

/// Deducts up to `amount` unlocked Nanite Repair Paste (`type_id == 28668`) from `InventoryFlag::Cargo`,
/// returning the exact quantity deducted (`0..=amount`) for streaming per-tick module repair.
pub(crate) fn deduct_paste_from_cargo_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
    amount: i32,
) -> i32 {
    if amount <= 0 {
        return 0;
    }
    let mut stack_ids: Vec<i64> = snap
        .items
        .items_in_location_with_flag(ship_id, InventoryFlag::Cargo)
        .filter(|i| {
            i.owner_id == char_id
                && i.type_id == TYPE_NANITE_REPAIR_PASTE
                && i.quantity > 0
                && !snap.is_item_locked_in_contract_or_job(i.item_id)
        })
        .map(|i| i.item_id)
        .collect();
    stack_ids.sort_unstable();
    let mut remaining_to_take = amount;
    let mut taken_total = 0;
    for pid in stack_ids {
        if remaining_to_take <= 0 {
            break;
        }
        let mut empty = false;
        if let Some(p_item) = snap.get_any_item_mut(pid) {
            let take = p_item.quantity.min(remaining_to_take);
            p_item.quantity -= take;
            p_item.version += 1;
            remaining_to_take -= take;
            taken_total += take;
            empty = p_item.quantity == 0;
        }
        if empty {
            snap.remove_system_cleanup_item(pid);
        }
    }
    taken_total
}

/// Computes remaining free cargo capacity (`m3`) on `ship_id` (`hull_capacity - used_cargo_m3`),
/// accounting for fitted Cargohold Expanders (`attr 38` / `attr 614`) via `ShipFittingEngine`.
pub(crate) fn ship_free_cargo_m3_in_snap(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    ship_id: i64,
) -> f64 {
    let Some(ship_item) = snap.items.get(&ship_id) else {
        return 0.0;
    };
    let mut fit = ShipFittingEngine::from_sde(ship_id, ship_item.type_id, sde);
    if let Some(sk_map) = snap.skills.get(&ship_item.owner_id) {
        for (&skill_tid, rec) in sk_map {
            fit.character_skills.insert(skill_tid, rec.level);
        }
    }
    for (&aid, &val) in &ship_item.dynamic_attributes {
        fit.ship.base_attributes.insert(aid, val);
    }
    for it in snap.items.items_in_location(ship_id) {
        let flag_u16 = it.flag as u16;
        if is_ship_fitting_slot_flag(it.flag)
            && sde
                .types
                .get(&it.type_id)
                .is_some_and(|t| matches!(t.category_id, cat_ids::MODULE | cat_ids::SUBSYSTEM))
        {
            let online = snap.module_online_states.get(&it.item_id).copied().unwrap_or(true);
            let _ = fit.fit_module_with_state(it.item_id, it.type_id, flag_u16, online, sde);
        }
    }
    fit.recalculate_stats(sde);
    let cap_m3 = fit
        .ship
        .get_attribute(38, sde)
        .max(sde.types.get(&ship_item.type_id).map(|t| t.capacity).unwrap_or(0.0));
    let used_m3: f64 = snap
        .items
        .items_in_location_with_flag(ship_id, InventoryFlag::Cargo)
        .filter(|i| i.quantity > 0)
        .map(|i| {
            let unit_vol = sde.types.get(&i.type_id).map(|t| t.volume.max(0.0)).unwrap_or(0.0);
            unit_vol * (i.quantity as f64)
        })
        .sum();
    (cap_m3 - used_m3).max(0.0)
}

/// Unconditionally restores `amount` units of Nanite Repair Paste (`type_id == 28668`) back into
/// `ship_id`'s cargo hold on transactional failure/rollback, bypassing cargo volume caps because the
/// paste was already inside cargo prior to the failed deduction (`CMB-79`).
pub(crate) fn restore_paste_to_cargo_in_snap(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
    amount: i32,
) -> i32 {
    if amount <= 0 || !snap.items.contains_key(&ship_id) {
        return 0;
    }
    let mut existing_stacks: Vec<i64> = snap
        .items
        .items_in_location_with_flag(ship_id, InventoryFlag::Cargo)
        .filter(|i| {
            i.owner_id == char_id
                && i.type_id == TYPE_NANITE_REPAIR_PASTE
                && !i.singleton
                && !snap.is_item_locked_in_contract_or_job(i.item_id)
        })
        .map(|i| i.item_id)
        .collect();
    // Sort ascending for deterministic stack restoration without risking `i32` overflow.
    existing_stacks.sort_unstable();
    let mut rem = amount;
    for pid in existing_stacks {
        if rem <= 0 {
            break;
        }
        if let Some(p_item) = snap.get_any_item_mut(pid) {
            let headroom = (i32::MAX - p_item.quantity.max(0)).min(rem);
            if headroom > 0 {
                p_item.quantity = p_item.quantity.checked_add(headroom).unwrap_or(i32::MAX);
                p_item.version += 1;
                rem -= headroom;
            }
        }
    }
    if rem > 0 {
        snap.next_entity_id += 1;
        let new_id = snap.next_entity_id;
        snap.insert_item_record(InventoryItemRecord {
            item_id: new_id,
            type_id: 28668,
            owner_id: char_id,
            location_id: ship_id,
            flag: InventoryFlag::Cargo,
            quantity: rem,
            singleton: false,
            version: 1,
            dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None,
            insured_payout_isk: 0.0,
            is_blueprint_copy: false,
            blueprint_runs_remaining: None,
        });
    }
    amount
}

/// Refunds unconsumed Nanite Repair Paste (`type_id == 28668`) back into the ship's cargo hold,
/// capping refunded quantity to remaining ship hull cargo capacity (`m3`) so cargo volume can never overflow.
pub(crate) fn refund_paste_to_cargo_capped_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    char_id: i64,
    ship_id: i64,
    amount: i32,
) -> i32 {
    if amount <= 0 {
        return 0;
    }
    let paste_vol = sde
        .types
        .get(&28668)
        .map(|t| t.volume.max(1e-6))
        .unwrap_or(0.01);
    let free_m3 = ship_free_cargo_m3_in_snap(snap, sde, ship_id);
    let max_fit = ((free_m3 + 1e-9) / paste_vol).floor().max(0.0) as i32;
    let refund_qty = amount.min(max_fit);
    restore_paste_to_cargo_in_snap(snap, char_id, ship_id, refund_qty)
}

/// Canonical ship rack heat Dogma attribute IDs: `[heatHi (1175), heatMed (1176), heatLow (1177)]`.
pub const RACK_HEAT_ATTR_IDS: [u16; 3] = [1175, 1176, 1177];

pub struct EvaluatedShipThermodynamics {
    pub heat_gen_mult: f64,
    pub diss_rates: [f64; 3],
    pub att_bases: [f64; 3],
    pub slot_ratio: f64,
}

pub fn evaluate_ship_thermodynamics(
    ship_id: BallId,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<WorldRepository>>,
) -> EvaluatedShipThermodynamics {
    let default_eval = EvaluatedShipThermodynamics {
        heat_gen_mult: 1.0,
        diss_rates: [0.01, 0.01, 0.01],
        att_bases: [0.5, 0.5, 0.5],
        slot_ratio: 1.0,
    };
    let (Some(sde), Some(db)) = (sde_opt.as_ref(), db_opt.as_ref()) else {
        return default_eval;
    };
    db.with_snapshot(|snap| {
        let Some(ship_item) = snap.items.get(&ship_id) else {
            return default_eval;
        };
        let mut fit = ShipFittingEngine::from_sde(ship_id, ship_item.type_id, sde);
        if let Some(sk_map) = snap.skills.get(&ship_item.owner_id) {
            for (&skill_tid, rec) in sk_map {
                fit.character_skills.insert(skill_tid, rec.level);
            }
        }
        for (&aid, &val) in &ship_item.dynamic_attributes {
            fit.ship.base_attributes.insert(aid, val);
        }
        let mut online_hi_mid_low = 0usize;
        for it in snap.items.items_in_location(ship_id) {
            let flag_u16 = it.flag as u16;
            if !is_ship_fitting_slot_flag(it.flag) {
                continue;
            }
            if !sde
                .types
                .get(&it.type_id)
                .is_some_and(|t| matches!(t.category_id, cat_ids::MODULE | cat_ids::SUBSYSTEM))
            {
                continue;
            }
            let online = snap.module_online_states.get(&it.item_id).copied().unwrap_or(true);
            let _ = fit.fit_module_with_state(it.item_id, it.type_id, flag_u16, online, sde);
            if online && eve_dogma::is_toggleable_module_slot_flag(flag_u16) {
                online_hi_mid_low += 1;
            }
        }
        fit.recalculate_stats(sde);
        let heat_gen_mult = fit.ship.get_attribute(1224, sde).max(0.0);
        let diss_rates = [
            fit.ship.get_attribute(1179, sde).max(0.0),
            fit.ship.get_attribute(1196, sde).max(0.0),
            fit.ship.get_attribute(1198, sde).max(0.0),
        ];
        let att_bases = [
            fit.ship.get_attribute(1259, sde).clamp(0.0, 1.0),
            fit.ship.get_attribute(1261, sde).clamp(0.0, 1.0),
            fit.ship.get_attribute(1262, sde).clamp(0.0, 1.0),
        ];
        let total_slots = (fit.ship.get_attribute(14, sde).max(0.0)
            + fit.ship.get_attribute(13, sde).max(0.0)
            + fit.ship.get_attribute(12, sde).max(0.0)
            + fit.ship.get_attribute(1137, sde).max(0.0))
        .max(1.0);
        let slot_ratio = ((online_hi_mid_low as f64) / total_slots).clamp(0.0, 1.0);
        EvaluatedShipThermodynamics {
            heat_gen_mult,
            diss_rates,
            att_bases,
            slot_ratio,
        }
    })
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RackHeatPersistDbOp {
    pub ship_id: BallId,
    pub heat_snap: [f64; 3],
    pub migrate_legacy_dyn_attrs: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OverheatModuleHit {
    pub module_id: i64,
    pub dmg_delta: f64,
    pub max_hp: f64,
    pub burned: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct OverheatModuleDamageDbOp {
    pub ship_id: BallId,
    pub updates: Vec<OverheatModuleHit>,
}

pub(crate) fn apply_rack_heat_persist_in_snap(
    snap: &mut WorldStateSnapshot,
    op: &RackHeatPersistDbOp,
) {
    if op.migrate_legacy_dyn_attrs {
        if let Some(sh) = snap.get_any_item_mut(op.ship_id) {
            for &aid in &RACK_HEAT_ATTR_IDS {
                sh.dynamic_attributes.remove(&aid);
            }
        }
    }
    let tr = snap.transient_item_attributes.entry(op.ship_id).or_default();
    for (idx, &aid) in RACK_HEAT_ATTR_IDS.iter().enumerate() {
        let val = op.heat_snap[idx].clamp(0.0, 1.0);
        if val > 0.0 {
            tr.insert(aid, val);
        } else {
            tr.remove(&aid);
        }
    }
    if tr.is_empty() {
        snap.transient_item_attributes.remove(&op.ship_id);
    }
}

impl PostUnlockSnapOp for RackHeatPersistDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        _sde_opt: Option<&SdeRegistry>,
        _post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        apply_rack_heat_persist_in_snap(snap, self);
    }
}

pub(crate) fn apply_overheat_module_damage_in_snap(
    snap: &mut WorldStateSnapshot,
    op: &OverheatModuleDamageDbOp,
) {
    for u in &op.updates {
        let mut mod_burned = u.burned;
        if let Some(m_item) = snap.get_any_item_mut(u.module_id) {
            let cur_dmg = m_item
                .dynamic_attributes
                .get(&attr_ids::DAMAGE)
                .copied()
                .unwrap_or(0.0);
            let max_hp = m_item
                .dynamic_attributes
                .get(&attr_ids::HP_STRUCT)
                .copied()
                .unwrap_or(u.max_hp);
            let next_dmg = (cur_dmg + u.dmg_delta).min(max_hp);
            m_item.dynamic_attributes.insert(attr_ids::DAMAGE, next_dmg);
            if next_dmg >= max_hp - 1e-6 {
                mod_burned = true;
            }
        }
        if mod_burned {
            snap.mark_module_burned_out(u.module_id);
            crate::router::ServerContext::clear_persisted_module_overload(
                snap,
                op.ship_id,
                u.module_id,
            );
        }
    }
}

impl PostUnlockSnapOp for OverheatModuleDamageDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        _sde_opt: Option<&SdeRegistry>,
        _post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        apply_overheat_module_damage_in_snap(snap, self);
    }
}

fn read_runtime_rack_heat_readonly(
    ship_id: BallId,
    db_opt: &Option<Arc<WorldRepository>>,
) -> ([f64; 3], bool) {
    let Some(db) = db_opt.as_ref() else {
        return ([0.0; 3], false);
    };
    db.with_snapshot(|snap| {
        let legacy_vals = snap.items.get(&ship_id).map(|sh| {
            let has_any = RACK_HEAT_ATTR_IDS
                .iter()
                .any(|aid| sh.dynamic_attributes.contains_key(aid));
            let vals = [
                sh.dynamic_attributes
                    .get(&RACK_HEAT_ATTR_IDS[0])
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
                sh.dynamic_attributes
                    .get(&RACK_HEAT_ATTR_IDS[1])
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
                sh.dynamic_attributes
                    .get(&RACK_HEAT_ATTR_IDS[2])
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
            ];
            (has_any, vals)
        });
        let (has_legacy_dyn, legacy_heat) = legacy_vals.unwrap_or((false, [0.0; 3]));
        let tr_heat = snap.transient_item_attributes.get(&ship_id).map(|tr| {
            [
                tr.get(&RACK_HEAT_ATTR_IDS[0])
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
                tr.get(&RACK_HEAT_ATTR_IDS[1])
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
                tr.get(&RACK_HEAT_ATTR_IDS[2])
                    .copied()
                    .unwrap_or(0.0)
                    .clamp(0.0, 1.0),
            ]
        });
        let heat = if let Some(tr) = tr_heat {
            if has_legacy_dyn {
                [
                    if tr[0] > 0.0 { tr[0] } else { legacy_heat[0] },
                    if tr[1] > 0.0 { tr[1] } else { legacy_heat[1] },
                    if tr[2] > 0.0 { tr[2] } else { legacy_heat[2] },
                ]
            } else {
                tr
            }
        } else if has_legacy_dyn {
            legacy_heat
        } else {
            [0.0; 3]
        };
        (heat, has_legacy_dyn)
    })
}

/// Integrates rack heat once per tick (`dt`) across all ships with active overloaded cycles or residual heat,
/// collecting DB rack-heat persistence and legacy dynamic-attribute migration into `post_unlock` (`#1170`).
pub(crate) fn step_rack_heat_per_tick_collecting(
    ship_rack_heat: &mut HashMap<BallId, [f64; 3]>,
    active_module_cycles: &[ActiveModuleCycle],
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<WorldRepository>>,
    dt: f64,
    mut rack_heat_pending: Option<(&mut HashMap<BallId, ([f64; 3], u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) {
    if dt <= 0.0 || !dt.is_finite() {
        return;
    }
    let mut ship_ids: Vec<BallId> = ship_rack_heat.keys().copied().collect();
    if let Some((sh, _)) = rack_heat_pending.as_ref() {
        for &sid in sh.keys() {
            if !ship_ids.contains(&sid) {
                ship_ids.push(sid);
            }
        }
    }
    for c in active_module_cycles.iter().filter(|c| c.is_overloaded) {
        if !ship_ids.contains(&c.ship_id) {
            ship_ids.push(c.ship_id);
        }
    }
    ship_ids.sort_unstable();
    for sid in ship_ids {
        let eval = evaluate_ship_thermodynamics(sid, sde_opt, db_opt);
        let pending_heat = rack_heat_pending
            .as_ref()
            .and_then(|(sh, _)| sh.get(&sid).map(|&(h, _)| h));
        let (runtime_heat, needs_legacy_cleanup) = if let Some(h) = pending_heat {
            let has_legacy = db_opt.as_ref().is_some_and(|db| {
                db.with_snapshot(|snap| {
                    snap.items.get(&sid).is_some_and(|sh| {
                        RACK_HEAT_ATTR_IDS
                            .iter()
                            .any(|aid| sh.dynamic_attributes.contains_key(aid))
                    })
                })
            });
            (h, has_legacy)
        } else if db_opt.is_some() {
            read_runtime_rack_heat_readonly(sid, db_opt)
        } else {
            (ship_rack_heat.get(&sid).copied().unwrap_or([0.0; 3]), false)
        };
        let racks = ship_rack_heat.entry(sid).or_insert(runtime_heat);
        if db_opt.is_some() {
            *racks = runtime_heat;
        }
        let mut rack_absorption_sum = [0.0_f64; 3];
        for c in active_module_cycles
            .iter()
            .filter(|c| c.ship_id == sid && c.is_overloaded)
        {
            let r_idx = c.rack_idx.min(2);
            let mod_abs = sde_opt
                .as_ref()
                .and_then(|sde| sde.types.get(&c.module_type_id))
                .and_then(|t| t.default_attributes.get(&1180).copied())
                .filter(|&v| v > 0.0)
                .unwrap_or(0.01);
            rack_absorption_sum[r_idx] += mod_abs;
        }
        let mut changed = false;
        for (r_idx, rack_val) in racks.iter_mut().enumerate() {
            let gen_rate = rack_absorption_sum[r_idx] * eval.heat_gen_mult;
            if gen_rate > 0.0 || *rack_val > 0.0 {
                let next = eve_dogma::thermodynamics::step_rack_heat(
                    *rack_val,
                    gen_rate,
                    eval.diss_rates[r_idx],
                    dt,
                );
                *rack_val = if next < 1e-6 && gen_rate <= 0.0 {
                    0.0
                } else {
                    next
                };
                changed = true;
            }
        }
        let heat_snap = *racks;
        if heat_snap.iter().all(|&h| h == 0.0) {
            ship_rack_heat.remove(&sid);
        }
        if (changed || needs_legacy_cleanup) && db_opt.is_some() {
            if let Some((sh, seq)) = rack_heat_pending.as_mut() {
                sh.insert(sid, (heat_snap, *seq));
            }
            post_unlock.push_custom_snap_op(RackHeatPersistDbOp {
                ship_id: sid,
                heat_snap,
                migrate_legacy_dyn_attrs: needs_legacy_cleanup,
            });
        }
    }
}

fn collect_overheat_rack_mods_from_snap(
    snap: &eve_db::WorldStateSnapshot,
    cycle: &ActiveModuleCycle,
    r_idx: usize,
    sde_opt: &Option<Arc<SdeRegistry>>,
) -> (f64, u16, Vec<(i64, u16, f64, f64)>) {
    let owner_id = snap
        .items
        .get(&cycle.ship_id)
        .map(|i| i.owner_id)
        .unwrap_or(0);
    let thermo_lvl = snap
        .skills
        .get(&owner_id)
        .and_then(|sk| sk.get(&28164))
        .map(|r| r.level)
        .unwrap_or(0);
    let eff_dmg = eve_dogma::thermodynamics::effective_heat_damage(
        cycle.heat_damage_per_cycle,
        thermo_lvl,
    );
    let active_flag = snap
        .items
        .get(&cycle.module_id)
        .map(|i| i.flag as u16)
        .unwrap_or(0);
    if eff_dmg <= 0.0 || !eve_dogma::is_toggleable_module_slot_flag(active_flag) {
        return (eff_dmg, active_flag, Vec::new());
    }
    let mut mods: Vec<(i64, u16, f64, f64)> = snap
        .items
        .items_in_location(cycle.ship_id)
        .filter(|i| {
            sde_opt
                .as_ref()
                .and_then(|sde| sde.types.get(&i.type_id))
                .map(|t| t.category_id == cat_ids::MODULE)
                .unwrap_or(true)
                && snap.module_online_states.get(&i.item_id).copied().unwrap_or(true)
                && matches!(
                    (r_idx, classify_slot_flag(i.flag as u16)),
                    (0, SlotKind::High) | (1, SlotKind::Med) | (2, SlotKind::Low)
                )
        })
        .map(|i| {
            let default_hp = sde_opt
                .as_ref()
                .and_then(|sde| sde.types.get(&i.type_id))
                .and_then(|t| t.default_attributes.get(&attr_ids::HP_STRUCT).copied())
                .unwrap_or(40.0);
            let cur_dmg = i
                .dynamic_attributes
                .get(&attr_ids::DAMAGE)
                .copied()
                .unwrap_or(0.0);
            let max_hp = i
                .dynamic_attributes
                .get(&attr_ids::HP_STRUCT)
                .copied()
                .unwrap_or(default_hp);
            (i.item_id, i.flag as u16, cur_dmg, max_hp)
        })
        .collect();
    // Sort deterministically by slot flag so seeded RNG draws are reproducible across runs.
    mods.sort_unstable_by_key(|&(mid, flag, _, _)| (flag, mid));
    (eff_dmg, active_flag, mods)
}

/// Rolls probabilistic heat damage per overloaded cycle using read-only snapshot data and
/// queues DB module damage / burnout state mutations into `post_unlock` (`#1170`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_overheat_rack_and_damage_on_cycle_collecting(
    cycle: &ActiveModuleCycle,
    ship_rack_heat: &mut HashMap<BallId, [f64; 3]>,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<WorldRepository>>,
    mechanic_rng_opt: &Option<Arc<crate::rng::MechanicRng>>,
    burned_out: &mut bool,
    burned_ship_modules: &mut Vec<(BallId, i64)>,
    local_heat_dmg: Option<&mut HashMap<i64, (f64, bool)>>,
    rack_heat_pending: Option<&HashMap<BallId, ([f64; 3], u64)>>,
    post_unlock: &mut PostUnlockOps,
) {
    apply_overheat_rack_and_damage_on_cycle_collecting_with_snap(
        cycle,
        ship_rack_heat,
        sde_opt,
        db_opt,
        None,
        mechanic_rng_opt,
        burned_out,
        burned_ship_modules,
        local_heat_dmg,
        rack_heat_pending,
        post_unlock,
    );
}

/// Snapshot-pinned variant of [`apply_overheat_rack_and_damage_on_cycle_collecting`] so multi-step
/// fast-forward loops read `base_dmg` from the same `tick_snap` that seeded `local_heat_dmg`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_overheat_rack_and_damage_on_cycle_collecting_with_snap(
    cycle: &ActiveModuleCycle,
    ship_rack_heat: &mut HashMap<BallId, [f64; 3]>,
    sde_opt: &Option<Arc<SdeRegistry>>,
    db_opt: &Option<Arc<WorldRepository>>,
    tick_snap_opt: Option<&eve_db::WorldStateSnapshot>,
    mechanic_rng_opt: &Option<Arc<crate::rng::MechanicRng>>,
    burned_out: &mut bool,
    burned_ship_modules: &mut Vec<(BallId, i64)>,
    mut local_heat_dmg: Option<&mut HashMap<i64, (f64, bool)>>,
    rack_heat_pending: Option<&HashMap<BallId, ([f64; 3], u64)>>,
    post_unlock: &mut PostUnlockOps,
) {
    let r_idx = cycle.rack_idx.min(2);
    let eval = evaluate_ship_thermodynamics(cycle.ship_id, sde_opt, db_opt);
    let pending_heat = rack_heat_pending
        .and_then(|sh| sh.get(&cycle.ship_id).map(|&(h, _)| h));
    let (runtime_heat, needs_legacy_cleanup) = if let Some(h) = pending_heat {
        (ship_rack_heat.get(&cycle.ship_id).copied().unwrap_or(h), false)
    } else if db_opt.is_some() {
        let (db_heat, has_legacy) = read_runtime_rack_heat_readonly(cycle.ship_id, db_opt);
        if db_heat.iter().all(|&h| h == 0.0) {
            ship_rack_heat.remove(&cycle.ship_id);
        } else {
            ship_rack_heat.insert(cycle.ship_id, db_heat);
        }
        (db_heat, has_legacy)
    } else {
        (ship_rack_heat.get(&cycle.ship_id).copied().unwrap_or([0.0; 3]), false)
    };
    if needs_legacy_cleanup && db_opt.is_some() {
        post_unlock.push_custom_snap_op(RackHeatPersistDbOp {
            ship_id: cycle.ship_id,
            heat_snap: ship_rack_heat.get(&cycle.ship_id).copied().unwrap_or(runtime_heat),
            migrate_legacy_dyn_attrs: true,
        });
    }
    let current_rack_heat = ship_rack_heat
        .get(&cycle.ship_id)
        .map(|r| r[r_idx])
        .unwrap_or(runtime_heat[r_idx])
        .clamp(0.0, 1.0);
    if current_rack_heat <= 0.0 {
        return;
    }
    let att_base = eval.att_bases[r_idx];
    let slot_ratio = eval.slot_ratio;

    let (eff_dmg, active_flag, rack_mods) = if let Some(snap) = tick_snap_opt {
        collect_overheat_rack_mods_from_snap(snap, cycle, r_idx, sde_opt)
    } else if let Some(db_ref) = db_opt.as_ref() {
        db_ref.with_snapshot(|snap| collect_overheat_rack_mods_from_snap(snap, cycle, r_idx, sde_opt))
    } else {
        return;
    };

    if eff_dmg <= 0.0 || !eve_dogma::is_toggleable_module_slot_flag(active_flag) || rack_mods.is_empty() {
        return;
    }

    let mut updates = Vec::new();
    for (mod_id, mod_flag, base_dmg, max_hp) in rack_mods {
        let (pending_dmg, already_burned) = local_heat_dmg
            .as_deref()
            .and_then(|m| m.get(&mod_id).copied())
            .unwrap_or((0.0, false));
        if already_burned || base_dmg + pending_dmg >= max_hp - 1e-6 {
            continue;
        }
        let slot_dist = (mod_flag as isize - active_flag as isize).unsigned_abs() as i32;
        let damage_chance =
            (current_rack_heat * slot_ratio * att_base.powi(slot_dist)).clamp(0.0, 1.0);
        let hit = damage_chance > 0.0
            && mechanic_rng_opt
                .as_ref()
                .map(|rng| rng.roll(damage_chance))
                .unwrap_or(false);
        if !hit {
            continue;
        }
        let cur_dmg = base_dmg + pending_dmg;
        let next_dmg = (cur_dmg + eff_dmg).min(max_hp);
        let applied_delta = (next_dmg - cur_dmg).max(0.0);
        let mod_burned = next_dmg >= max_hp - 1e-6;
        if let Some(m) = local_heat_dmg.as_deref_mut() {
            let entry = m.entry(mod_id).or_insert((0.0, false));
            entry.0 += applied_delta;
            entry.1 |= mod_burned;
        }
        updates.push(OverheatModuleHit {
            module_id: mod_id,
            dmg_delta: applied_delta,
            max_hp,
            burned: mod_burned,
        });
        if mod_burned {
            if mod_id == cycle.module_id {
                *burned_out = true;
            } else {
                burned_ship_modules.push((cycle.ship_id, mod_id));
            }
        }
    }

    if !updates.is_empty() {
        for u in &updates {
            post_unlock
                .overheat_dmg_deltas
                .push((u.module_id, u.dmg_delta, u.burned));
        }
        post_unlock.push_custom_snap_op(OverheatModuleDamageDbOp {
            ship_id: cycle.ship_id,
            updates,
        });
    }
}
