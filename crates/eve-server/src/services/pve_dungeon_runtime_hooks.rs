//! Track 2c-1 trigger hooks & gameplay-path orchestration for [`super::pve_dungeon_runtime`]:
//! - `OnCargoDelivered` (`on_dungeon_container_cargo_changed`, net delta accounting)
//! - `OnStructureDestroyed` (`on_dungeon_structure_destroyed_sync`, 100% synchronous / zero `block_on`)

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::combat_crimewatch::with_mut_combat_runtime;
use crate::services::pve_dungeon_runtime::actions::{
    finalize_terminal_in_snap, flush_trigger_effects, flush_trigger_effects_sync, merge_effects,
    queue_pending_escalations_in_snap, DungeonRuntimeDeps, TriggerTxEffects,
};
use crate::services::pve_dungeon_runtime::triggers::{
    evaluate_room_triggers_in_inst, DungeonEvent,
};
use crate::services::pve_dungeon_runtime::{
    has_dungeon_runtime_store, instance_is_finished, record_room_actor, room_is_entered,
    DEFAULT_CONTAINER_TYPE_ID,
};
use crate::services::pve_exploration_seeding::build_type_combat_state_from_sde;
use crate::services::pve_special_sites::make_site_npc_ball;
use eve_db::{AsteroidRecord, DungeonRuntimeObject, WorldStateSnapshot};
use eve_destiny::{Ball, CombatState};
use eve_proto::BridgeRpcError;
use eve_sde::{SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::HashMap;

pub(crate) fn build_destructible_object_combat_state(
    sde: &eve_sde::SdeRegistry,
    type_id: u32,
) -> CombatState {
    let tid = if type_id > 0 {
        type_id
    } else {
        DEFAULT_CONTAINER_TYPE_ID
    };
    let mut cs = build_type_combat_state_from_sde(sde, tid);
    if cs.structure_hp <= 0.0 {
        cs.structure_hp = 1_000.0;
    }
    if cs.max_structure_hp < cs.structure_hp {
        cs.max_structure_hp = cs.structure_hp;
    }
    if cs.shield_hp < 0.0 {
        cs.shield_hp = 0.0;
    }
    if cs.armor_hp < 0.0 {
        cs.armor_hp = 0.0;
    }
    cs.is_tethered = false;
    cs
}

fn has_live_destructible_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id_opt: Option<SolarSystemId>,
    ball_id: i64,
) -> bool {
    if ball_id <= 0 {
        return false;
    }
    snap.dungeon_runtime.instances.values().any(|inst| {
        !inst.despawned
            && sys_id_opt.is_none_or(|sid| inst.solar_system_id == sid)
            && inst.rooms.iter().any(|r| {
                r.objects.iter().any(|o| {
                    (!instance_is_finished(inst) || o.is_container || o.is_hackable)
                        && o.ball_id == ball_id
                        && o.spawned
                        && !o.destroyed
                        && o.destructible
                })
            })
    })
}

pub fn is_destructible_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> bool {
    has_live_destructible_dungeon_object_in_snap(snap, Some(sys_id), ball_id)
}

/// System-agnostic sibling of [`is_destructible_dungeon_object_in_snap`] for AoE targeting predicates
/// that inspect balls without a `SolarSystemId` parameter (`P2-NEW-01`).
pub fn is_live_destructible_dungeon_object_any_sys_in_snap(
    snap: &WorldStateSnapshot,
    ball_id: i64,
) -> bool {
    has_live_destructible_dungeon_object_in_snap(snap, None, ball_id)
}

pub fn is_destructible_dungeon_object(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> bool {
    if ball_id <= 0 || !has_dungeon_runtime_store(ctx) {
        return false;
    }
    ctx.db
        .with_snapshot(|snap| is_destructible_dungeon_object_in_snap(snap, sys_id, ball_id))
}

fn is_owned_dungeon_object_matching_in_snap(
    snap: &WorldStateSnapshot,
    sys_id_opt: Option<SolarSystemId>,
    ball_id: i64,
    require_destructible: bool,
) -> bool {
    if ball_id <= 0 {
        return false;
    }
    snap.dungeon_runtime.instances.values().any(|inst| {
        sys_id_opt.is_none_or(|sid| inst.solar_system_id == sid)
            && inst.rooms.iter().any(|r| {
                r.objects.iter().any(|o| {
                    o.ball_id == ball_id
                        && (o.spawned || o.destroyed)
                        && if require_destructible {
                            o.destructible
                        } else {
                            o.is_container
                                || o.is_hackable
                                || o.destructible
                                || is_dungeon_asteroid_obj(o)
                        }
                })
            })
    })
}

/// Returns `true` if `ball_id` belongs to a spawned or destroyed destructible dungeon object in
/// `sys_id` regardless of whether `o.destroyed` or instance completion/despawn already transitioned
/// (`BF-1` / `OWN-01` post-`npc_death_hook` combat-handler guard).
pub fn is_owned_destructible_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> bool {
    is_owned_dungeon_object_matching_in_snap(snap, Some(sys_id), ball_id, true)
}

pub fn is_owned_destructible_dungeon_object(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> bool {
    if ball_id <= 0 || !has_dungeon_runtime_store(ctx) {
        return false;
    }
    ctx.db
        .with_snapshot(|snap| is_owned_destructible_dungeon_object_in_snap(snap, sys_id, ball_id))
}

/// Returns `true` if `ball_id` belongs to any spawned or destroyed dungeon container/destructible
/// object in `sys_id` (`P2-NOTE-01` PvP/CrimeWatch exemption for non-destructible cans too).
pub fn is_owned_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> bool {
    is_owned_dungeon_object_matching_in_snap(snap, Some(sys_id), ball_id, false)
}

/// System-agnostic sibling of [`is_owned_dungeon_object_in_snap`] for CrimeWatch paths without a
/// `SolarSystemId` (`OWN-DIFF-P1-02`, `P2-NOTE-01`).
pub fn is_owned_dungeon_object_any_sys_in_snap(
    snap: &WorldStateSnapshot,
    ball_id: i64,
) -> bool {
    is_owned_dungeon_object_matching_in_snap(snap, None, ball_id, false)
}

/// Returns `true` if `ball_id` belongs to any live (`spawned && !destroyed`) dungeon object in any
/// solar system, including indestructible non-container dungeon props (`P2-NEW-04`).
pub fn is_any_live_dungeon_object_any_sys_in_snap(
    snap: &WorldStateSnapshot,
    ball_id: i64,
) -> bool {
    ball_id > 0
        && snap.dungeon_runtime.instances.values().any(|inst| {
            !inst.despawned
                && inst.rooms.iter().any(|r| {
                    r.objects
                        .iter()
                        .any(|o| o.ball_id == ball_id && o.spawned && !o.destroyed)
                })
        })
}

pub fn is_dungeon_object_ball(ctx: &ServerContext, sys_id: SolarSystemId, ball_id: i64) -> bool {
    if ball_id <= 0 || !has_dungeon_runtime_store(ctx) {
        return false;
    }
    ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime.instances.values().any(|inst| {
            !inst.despawned
                && inst.solar_system_id == sys_id
                && inst.rooms.iter().any(|r| {
                    r.objects.iter().any(|o| {
                        (!instance_is_finished(inst) || o.is_container || o.is_hackable)
                            && o.ball_id == ball_id
                            && o.spawned
                            && !o.destroyed
                            && (o.destructible
                                || o.is_container
                                || o.is_hackable
                                || is_dungeon_asteroid_obj(o)
                                || !ctx
                                    .sde
                                    .types
                                    .get(&o.type_id)
                                    .is_some_and(|t| t.category_id == 11))
                    })
                })
        })
    })
}

pub fn is_active_dungeon_object_in_snap(snap: &WorldStateSnapshot, ball_id: i64) -> bool {
    ball_id > 0
        && snap.dungeon_runtime.instances.values().any(|inst| {
            !inst.despawned
                && inst.rooms.iter().any(|r| {
                    r.objects.iter().any(|o| {
                        (!instance_is_finished(inst) || o.is_container || o.is_hackable)
                            && o.ball_id == ball_id
                            && o.spawned
                            && !o.destroyed
                    })
                })
        })
}

pub(crate) fn is_dungeon_asteroid_obj(obj: &DungeonRuntimeObject) -> bool {
    obj.is_asteroid || obj.ore_initial_quantity > 0
}

pub(crate) fn resolve_dungeon_asteroid_units(obj: &DungeonRuntimeObject) -> (u64, u64) {
    let init_units = if obj.ore_initial_quantity > 0 {
        obj.ore_initial_quantity
    } else {
        5_000
    };
    let rem_units = if obj.destroyed {
        0
    } else {
        init_units.saturating_sub(obj.ore_mined_total)
    };
    (init_units, rem_units)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_dungeon_asteroid_in_snap(
    snap: &mut WorldStateSnapshot,
    sys_id: SolarSystemId,
    asteroid_id: i64,
    type_id: u32,
    pos: [f64; 3],
    radius: f64,
    initial_units: u64,
    remaining_units: u64,
) {
    let tid = if type_id > 0 { type_id } else { 1230 };
    snap.item_positions.insert(asteroid_id, pos);
    snap.asteroids.insert(
        asteroid_id,
        AsteroidRecord {
            asteroid_id,
            belt_id: 0,
            type_id: tid,
            solar_system_id: sys_id,
            position: (pos[0], pos[1], pos[2]),
            quantity: i64::try_from(remaining_units).unwrap_or(i64::MAX),
            initial_quantity: i64::try_from(initial_units).unwrap_or(i64::MAX),
            radius: if radius > 0.0 { radius } else { 350.0 },
        },
    );
}

pub(crate) fn build_dungeon_asteroid_ball_and_state(
    sde: &eve_sde::SdeRegistry,
    ball_id: i64,
    type_id: u32,
    pos: [f64; 3],
    radius: f64,
    initial_units: u64,
    remaining_units: u64,
) -> (crate::system_actor::AsteroidState, Ball) {
    let tid = if type_id > 0 { type_id } else { 1230 };
    let eff_radius = if radius > 0.0 {
        radius
    } else {
        sde.types
            .get(&tid)
            .map(|t| t.radius)
            .filter(|&r| r > 0.0)
            .unwrap_or(350.0)
    };
    let mut ball = make_site_npc_ball(ball_id, tid, DVec3::from_array(pos));
    ball.radius = eff_radius.max(100.0);
    let unit_volume = sde
        .types
        .get(&tid)
        .map(|t| t.volume)
        .filter(|&v| v > 0.0)
        .unwrap_or(0.1);
    let init_u = initial_units.max(1);
    let rem_u = remaining_units.min(init_u);
    let state = crate::system_actor::AsteroidState {
        asteroid_id: ball_id,
        belt_id: 0,
        type_id: tid,
        initial_units: init_u,
        remaining_units: rem_u,
        unit_volume,
        depleted: rem_u == 0,
        respawn_at_tick: None,
    };
    (state, ball)
}

/// Tracks net cargo additions/withdrawals in dungeon containers for `OnCargoDelivered` (`R3-P1-2`).
/// Uses read-only snapshot pre-check so non-dungeon item moves perform zero DB write transactions.
pub async fn on_dungeon_container_cargo_changed(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    src_loc_id: i64,
    dst_loc_id: i64,
    item_type_id: TypeId,
    moved_qty: i64,
) {
    if moved_qty <= 0
        || src_loc_id == dst_loc_id
        || item_type_id == 0
        || !has_dungeon_runtime_store(ctx)
    {
        return;
    }
    let matched_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut ids = Vec::new();
        for inst in snap.dungeon_runtime.instances.values() {
            if instance_is_finished(inst)
                || sys_id_opt.is_some_and(|sid| inst.solar_system_id != sid)
            {
                continue;
            }
            let hits = inst.rooms.iter().any(|r| {
                room_is_entered(r)
                    && r.objects.iter().any(|o| {
                        (o.is_container || o.is_hackable)
                            && !is_dungeon_asteroid_obj(o)
                            && o.spawned
                            && !o.destroyed
                            && o.ball_id > 0
                            && (o.ball_id == src_loc_id || o.ball_id == dst_loc_id)
                    })
            });
            if hits {
                ids.push(inst.instance_id);
            }
        }
        ids
    });
    if matched_ids.is_empty() {
        return;
    }

    let now_unix = ctx.db.clock().now_unix_secs();
    let mut effects_by_sys: HashMap<SolarSystemId, TriggerTxEffects> = HashMap::new();
    ctx.db.with_mut_snapshot(|snap| {
        for inst_id in matched_ids {
            let Some(mut inst) = snap.dungeon_runtime.instances.remove(&inst_id) else {
                continue;
            };
            if instance_is_finished(&inst)
                || sys_id_opt.is_some_and(|sid| inst.solar_system_id != sid)
            {
                snap.dungeon_runtime.instances.insert(inst_id, inst);
                continue;
            }
            let inst_sys = inst.solar_system_id;
            let mut ie = TriggerTxEffects::default();
            // Process all source withdrawal debits across rooms before destination deposits (`P2-NEW-02`)
            // so cross-room transfers conserve net counts even when `dst_room_idx < src_room_idx`.
            for (cont_ball_id, is_deposit) in [(src_loc_id, false), (dst_loc_id, true)] {
                if cont_ball_id <= 0 {
                    continue;
                }
                for r_idx in 0..inst.rooms.len() {
                    if ie.fail_reason.is_some() || ie.complete_now {
                        break;
                    }
                    if !room_is_entered(&inst.rooms[r_idx]) {
                        continue;
                    }
                    if !inst.rooms[r_idx].objects.iter().any(|o| {
                        (o.is_container || o.is_hackable)
                            && !is_dungeon_asteroid_obj(o)
                            && o.spawned
                            && !o.destroyed
                            && o.ball_id == cont_ball_id
                    }) {
                        continue;
                    }
                    let key = format!("{cont_ball_id}:{item_type_id}");
                    let cur = inst.rooms[r_idx]
                        .cargo_delivered_net
                        .get(&key)
                        .copied()
                        .unwrap_or(0);
                    let next = if is_deposit {
                        cur.saturating_add(moved_qty)
                    } else {
                        cur.saturating_sub(moved_qty)
                    };
                    if next == 0 {
                        inst.rooms[r_idx].cargo_delivered_net.remove(&key);
                    } else {
                        inst.rooms[r_idx].cargo_delivered_net.insert(key, next);
                    }
                    let ev = DungeonEvent::CargoDelivered {
                        container_ball_id: cont_ball_id,
                        item_type_id,
                        is_deposit,
                    };
                    let _ = evaluate_room_triggers_in_inst(
                        snap,
                        inst_sys,
                        &mut inst,
                        Some(&ctx.sde),
                        r_idx,
                        &ev,
                        char_id,
                        now_unix,
                        false,
                        false,
                        &mut ie,
                    );
                }
            }
            finalize_terminal_in_snap(snap, inst, char_id, now_unix, &mut ie);
            merge_effects(effects_by_sys.entry(inst_sys).or_default(), ie);
        }
    });
    let deps = DungeonRuntimeDeps::from_ctx(ctx);
    for (sid, eff) in effects_by_sys {
        flush_trigger_effects(deps, sid, eff).await;
    }
}

/// Synchronously handles destruction of any destructible dungeon object (`R3-P1-5`),
/// returning `true` if `ball_id` was an owned destructible dungeon structure/container.
/// Executes DB state update + trigger actions in one tx and flushes ballpark/notifications
/// strictly without `block_on` or nested Tokio runtimes.
pub fn on_dungeon_structure_destroyed_sync(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: SolarSystemId,
    ball_id: i64,
    killer_char_id: i64,
) -> bool {
    on_dungeon_structure_destroyed_with_optional_actor_sync(
        ctx,
        Some(sys_handle),
        sys_id,
        ball_id,
        killer_char_id,
    )
}

pub(crate) fn on_dungeon_structure_destroyed_with_optional_actor_sync(
    ctx: &ServerContext,
    sys_handle: Option<&crate::system_actor::SystemHandle>,
    sys_id: SolarSystemId,
    ball_id: i64,
    killer_char_id: i64,
) -> bool {
    if ball_id <= 0 || !has_dungeon_runtime_store(ctx) {
        return false;
    }
    if !ctx
        .db
        .with_snapshot(|snap| is_destructible_dungeon_object_in_snap(snap, sys_id, ball_id))
    {
        return false;
    }

    let now_unix = ctx.db.clock().now_unix_secs();
    let matched_effects: Option<TriggerTxEffects> = ctx.db.with_mut_snapshot(|snap| {
        let candidate_ids: Vec<i64> = snap
            .dungeon_runtime
            .instances
            .values()
            .filter(|inst| {
                !inst.despawned
                    && inst.solar_system_id == sys_id
                    && inst.rooms.iter().any(|r| {
                        r.objects.iter().any(|o| {
                            (!instance_is_finished(inst) || o.is_container || o.is_hackable)
                                && o.ball_id == ball_id
                                && o.spawned
                                && !o.destroyed
                                && o.destructible
                        })
                    })
            })
            .map(|inst| inst.instance_id)
            .collect();
        if candidate_ids.is_empty() {
            return None;
        }
        let mut total_effects = TriggerTxEffects::default();
        let mut handled_any = false;
        for inst_id in candidate_ids {
            let Some(mut inst) = snap.dungeon_runtime.instances.remove(&inst_id) else {
                continue;
            };
            if inst.despawned || inst.solar_system_id != sys_id {
                snap.dungeon_runtime.instances.insert(inst_id, inst);
                continue;
            }
            let inst_finished = instance_is_finished(&inst);
            let mut ie = TriggerTxEffects::default();
            for r_idx in 0..inst.rooms.len() {
                if ie.fail_reason.is_some() || ie.complete_now {
                    break;
                }
                let Some(obj_idx) = inst.rooms[r_idx].objects.iter().position(|o| {
                    (!inst_finished || o.is_container || o.is_hackable)
                        && o.ball_id == ball_id
                        && o.spawned
                        && !o.destroyed
                        && o.destructible
                }) else {
                    continue;
                };
                handled_any = true;
                let (obj_tag, obj_type_id, obj_was_hackable) = {
                    let obj = &mut inst.rooms[r_idx].objects[obj_idx];
                    obj.destroyed = true;
                    if inst_finished {
                        obj.spawned = false;
                    }
                    (obj.tag.clone(), obj.type_id, obj.is_hackable)
                };
                if obj_was_hackable {
                    crate::services::pve_hacking_sites::purge_dungeon_hacking_games_in_snap(
                        snap,
                        None,
                        &[ball_id],
                        now_unix,
                    );
                }
                crate::combat::death_pipeline::cleanup_destroyed_item_tree_in_snap(
                    snap, ball_id, false, now_unix,
                );
                ie.despawn_other_balls.push(ball_id);

                if !inst_finished {
                    if room_is_entered(&inst.rooms[r_idx]) {
                        let ev = DungeonEvent::StructureDestroyed {
                            target_ball_id: ball_id,
                            object_index: obj_idx,
                            object_tag: obj_tag.as_deref(),
                            object_type_id: obj_type_id,
                        };
                        let _ = evaluate_room_triggers_in_inst(
                            snap,
                            sys_id,
                            &mut inst,
                            Some(&ctx.sde),
                            r_idx,
                            &ev,
                            killer_char_id,
                            now_unix,
                            false,
                            false,
                            &mut ie,
                        );
                    } else {
                        let tag_str = obj_tag.as_deref().unwrap_or("");
                        inst.rooms[r_idx].armed_timers.insert(
                            format!(
                                "__pre_struct_destroy:{r_idx}:{obj_idx}:{ball_id}:{obj_type_id}:{tag_str}"
                            ),
                            now_unix,
                        );
                    }
                }
            }
            if inst_finished {
                snap.dungeon_runtime.instances.insert(inst_id, inst);
            } else {
                finalize_terminal_in_snap(snap, inst, killer_char_id, now_unix, &mut ie);
            }
            merge_effects(&mut total_effects, ie);
        }
        if !handled_any {
            return None;
        }
        total_effects.cancel_dead_spawns();
        queue_pending_escalations_in_snap(snap, sys_id, &mut total_effects.escalation_requests);
        Some(total_effects)
    });

    let Some(effects) = matched_effects else {
        return false;
    };
    with_mut_combat_runtime(ctx, |rt| {
        rt.container_lifetimes.remove(&ball_id);
    });
    if let Some(sys_handle) = sys_handle {
        let _ = sys_handle.remove_ball_sync(ball_id);
    }
    flush_trigger_effects_sync(DungeonRuntimeDeps::from_ctx(ctx), sys_id, effects);
    true
}

#[derive(Clone, Debug, PartialEq)]
pub struct DungeonHackTarget {
    pub instance_id: i64,
    pub room_vec_idx: usize,
    pub object_index: usize,
    pub hack_is_relic: bool,
    pub already_hacked: bool,
    pub room_entered: bool,
    pub position: [f64; 3],
}

pub fn find_hackable_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    container_id: i64,
) -> Option<DungeonHackTarget> {
    if container_id <= 0 {
        return None;
    }
    for inst in snap.dungeon_runtime.instances.values() {
        if instance_is_finished(inst) || inst.solar_system_id != sys_id {
            continue;
        }
        for (r_idx, room) in inst.rooms.iter().enumerate() {
            for (o_idx, obj) in room.objects.iter().enumerate() {
                if obj.is_hackable && obj.spawned && !obj.destroyed && obj.ball_id == container_id {
                    let position = snap
                        .item_positions
                        .get(&container_id)
                        .copied()
                        .unwrap_or(obj.position);
                    return Some(DungeonHackTarget {
                        instance_id: inst.instance_id,
                        room_vec_idx: r_idx,
                        object_index: o_idx,
                        hack_is_relic: obj.hack_is_relic,
                        already_hacked: obj.hacked,
                        room_entered: room_is_entered(room),
                        position,
                    });
                }
            }
        }
    }
    None
}

pub fn find_hackable_dungeon_object(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    container_id: i64,
) -> Option<DungeonHackTarget> {
    if container_id <= 0 || !has_dungeon_runtime_store(ctx) {
        return None;
    }
    ctx.db
        .with_snapshot(|snap| find_hackable_dungeon_object_in_snap(snap, sys_id, container_id))
}

/// Atomically unlocks the hacked dungeon container (`Locked -> Hangar`), records `obj.hacked = true`,
/// evaluates `OnCanHacked` triggers + actions in the same DB transaction (`PVE-201`), and returns
/// post-transaction ballpark/notification effects to flush after releasing the DB lock.
/// Returns `Ok(None)` when the instance is finished (`I2`), room is not entered (`I1`), or the can
/// was already hacked (`I3`).
pub(crate) fn on_dungeon_can_hacked_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    char_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
    now_unix: u64,
) -> Result<Option<TriggerTxEffects>, BridgeRpcError> {
    if container_id <= 0 || snap.dungeon_runtime.instances.is_empty() {
        return Ok(None);
    }
    let Some((inst_id, r_idx, o_idx, obj_tag)) = snap
        .dungeon_runtime
        .instances
        .values()
        .find_map(|inst| {
            if instance_is_finished(inst) || inst.solar_system_id != sys_id {
                return None;
            }
            for (r_idx, r) in inst.rooms.iter().enumerate() {
                if !room_is_entered(r) {
                    continue;
                }
                for (o_idx, o) in r.objects.iter().enumerate() {
                    if o.is_hackable
                        && !o.hacked
                        && o.spawned
                        && !o.destroyed
                        && o.ball_id == container_id
                    {
                        return Some((inst.instance_id, r_idx, o_idx, o.tag.clone()));
                    }
                }
            }
            None
        })
    else {
        return Ok(None);
    };

    crate::services::inventory_fitting::fitting_scanners_superweapons::unlock_hacking_container_state_in_snap(
        snap,
        char_id,
        container_id,
        now_unix,
    )?;
    let Some(mut inst) = snap.dungeon_runtime.instances.remove(&inst_id) else {
        return Ok(None);
    };
    if let Some(obj) = inst.rooms.get_mut(r_idx).and_then(|r| r.objects.get_mut(o_idx)) {
        obj.hacked = true;
    }
    record_room_actor(&mut inst, r_idx, char_id);

    let mut effects = TriggerTxEffects::default();
    let ev = DungeonEvent::CanHacked {
        container_ball_id: container_id,
        object_index: o_idx,
        object_tag: obj_tag.as_deref(),
    };
    let _ = evaluate_room_triggers_in_inst(
        snap,
        sys_id,
        &mut inst,
        Some(sde),
        r_idx,
        &ev,
        char_id,
        now_unix,
        false,
        false,
        &mut effects,
    );
    finalize_terminal_in_snap(snap, inst, char_id, now_unix, &mut effects);
    effects.cancel_dead_spawns();
    queue_pending_escalations_in_snap(snap, sys_id, &mut effects.escalation_requests);
    Ok(Some(effects))
}

pub(crate) async fn flush_dungeon_trigger_effects(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    effects: TriggerTxEffects,
) {
    flush_trigger_effects(DungeonRuntimeDeps::from_ctx(ctx), sys_id, effects).await;
}

pub async fn on_dungeon_can_hacked(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
) -> Result<bool, BridgeRpcError> {
    if container_id <= 0 || !has_dungeon_runtime_store(ctx) {
        return Ok(false);
    }
    let now_unix = ctx.db.clock().now_unix_secs();
    let effects_opt = ctx.db.try_with_mut_snapshot(|snap| {
        on_dungeon_can_hacked_in_snap(snap, &ctx.sde, char_id, sys_id, container_id, now_unix)
    })?;
    let Some(effects) = effects_opt else {
        return Ok(false);
    };
    flush_dungeon_trigger_effects(ctx, sys_id, effects).await;
    Ok(true)
}

/// Tracks mined/wasted units on dungeon asteroids (`is_asteroid`) across turret, direct, and
/// drone mining paths, evaluating `OnOreDepleted` atomically in DB and enforcing `I1`/`I2`/`I3`.
pub async fn on_dungeon_asteroid_mined(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    asteroid_id: i64,
    ore_type_id: TypeId,
    mined_units: u64,
    depleted: bool,
) -> bool {
    if asteroid_id <= 0 || (mined_units == 0 && !depleted) || !has_dungeon_runtime_store(ctx) {
        return false;
    }
    let matched_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        snap.dungeon_runtime
            .instances
            .values()
            .filter(|inst| {
                !instance_is_finished(inst)
                    && inst.solar_system_id == sys_id
                    && inst.rooms.iter().any(|r| {
                        r.objects.iter().any(|o| {
                            is_dungeon_asteroid_obj(o)
                                && o.spawned
                                && !o.destroyed
                                && o.ball_id == asteroid_id
                        })
                    })
            })
            .map(|inst| inst.instance_id)
            .collect()
    });
    if matched_ids.is_empty() {
        return false;
    }

    let now_unix = ctx.db.clock().now_unix_secs();
    let total_effects = ctx.db.with_mut_snapshot(|snap| {
        let mut total = TriggerTxEffects::default();
        let mut handled_any = false;
        for inst_id in matched_ids {
            let Some(mut inst) = snap.dungeon_runtime.instances.remove(&inst_id) else {
                continue;
            };
            if instance_is_finished(&inst) || inst.solar_system_id != sys_id {
                snap.dungeon_runtime.instances.insert(inst_id, inst);
                continue;
            }
            let mut ie = TriggerTxEffects::default();
            for r_idx in 0..inst.rooms.len() {
                if ie.fail_reason.is_some() || ie.complete_now {
                    break;
                }
                let Some(o_idx) = inst.rooms[r_idx].objects.iter().position(|o| {
                    is_dungeon_asteroid_obj(o)
                        && o.spawned
                        && !o.destroyed
                        && o.ball_id == asteroid_id
                }) else {
                    continue;
                };
                handled_any = true;
                let (obj_tag, eff_tid, cumulative, eff_depleted, rem_u) = {
                    let obj = &mut inst.rooms[r_idx].objects[o_idx];
                    let (init_u, _) = resolve_dungeon_asteroid_units(obj);
                    obj.ore_initial_quantity = init_u;
                    obj.ore_mined_total = obj.ore_mined_total.saturating_add(mined_units);
                    let eff_dep = depleted || obj.ore_mined_total >= init_u;
                    let rem = if eff_dep {
                        obj.destroyed = true;
                        0
                    } else {
                        init_u.saturating_sub(obj.ore_mined_total)
                    };
                    let tid = if ore_type_id > 0 {
                        ore_type_id
                    } else if obj.type_id > 0 {
                        obj.type_id
                    } else {
                        1230
                    };
                    (obj.tag.clone(), tid, obj.ore_mined_total, eff_dep, rem)
                };
                if eff_depleted {
                    snap.asteroids.remove(&asteroid_id);
                    snap.item_positions.remove(&asteroid_id);
                    ie.despawn_other_balls.push(asteroid_id);
                } else if let Some(ast_rec) = snap.asteroids.get_mut(&asteroid_id) {
                    ast_rec.quantity = i64::try_from(rem_u).unwrap_or(i64::MAX);
                }

                if room_is_entered(&inst.rooms[r_idx]) {
                    record_room_actor(&mut inst, r_idx, char_id);
                    let ev = DungeonEvent::OreDepleted {
                        asteroid_ball_id: asteroid_id,
                        object_index: o_idx,
                        object_tag: obj_tag.as_deref(),
                        ore_type_id: eff_tid,
                        cumulative_mined: cumulative,
                        depleted: eff_depleted,
                    };
                    let _ = evaluate_room_triggers_in_inst(
                        snap,
                        sys_id,
                        &mut inst,
                        Some(&ctx.sde),
                        r_idx,
                        &ev,
                        char_id,
                        now_unix,
                        false,
                        false,
                        &mut ie,
                    );
                } else {
                    let tag_str = obj_tag.as_deref().unwrap_or("");
                    inst.rooms[r_idx].armed_timers.insert(
                        format!("__pre_ore_mined:{r_idx}:{o_idx}:{asteroid_id}:{eff_tid}:{tag_str}"),
                        now_unix,
                    );
                }
            }
            finalize_terminal_in_snap(snap, inst, char_id, now_unix, &mut ie);
            merge_effects(&mut total, ie);
        }
        if !handled_any {
            return None;
        }
        total.cancel_dead_spawns();
        queue_pending_escalations_in_snap(snap, sys_id, &mut total.escalation_requests);
        Some(total)
    });
    let Some(effects) = total_effects else {
        return false;
    };
    flush_trigger_effects(DungeonRuntimeDeps::from_ctx(ctx), sys_id, effects).await;
    true
}

#[cfg(test)]
#[path = "pve_dungeon_runtime_trigger_hooks_tests.rs"]
mod pve_dungeon_runtime_trigger_hooks_tests;
