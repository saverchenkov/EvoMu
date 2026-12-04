//! Child helpers for [`super::pve_dungeon_runtime`] keeping module size bounded
//! while preserving exact deadspace & special-site warp target resolution.

#![forbid(unsafe_code)]

use super::{
    cleanup_instance_containers_in_snap, collect_all_room_gate_ids,
    collect_dungeon_event_recipients_in_snap, dist3, find_deadspace_pocket_in_snap,
    has_dungeon_runtime_store, has_unlooted_containers_in_snap, instance_is_finished,
    read_dungeon_runtime_store, record_dungeon_actor, DeadspacePocketMatch,
    DUNGEON_COMPLETION_LOOT_GRACE_SECS, POCKET_RADIUS_M,
};
use crate::router::ServerContext;
use crate::services::pve_exploration::read_pve_exploration_reg;
use eve_db::lock_rank::AnyRwLock;
use eve_db::{DungeonObjectiveStatus, DungeonTemplateId};
use eve_proto::PyRep;
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::HashMap;

fn splitmix64_mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Resolves a Drifter Hive warp target from live ballpark entity coordinates, persisted
/// `item_positions`, or deterministic celestial-anchored SDE system coordinates rather than
/// a constant `(10_000, 0, 0)` vector (`PVE-097`).
pub(crate) fn resolve_drifter_hive_warp_position(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    hive: &eve_db::DrifterHiveRecord,
) -> DVec3 {
    let mut candidate_balls: Vec<i64> = Vec::new();
    if let Some(cur_room) = hive
        .rooms
        .iter()
        .find(|r| r.room_index == hive.current_room && !r.cleared)
        .or_else(|| hive.rooms.first())
    {
        if cur_room.beacon_ball_id > 0 {
            candidate_balls.push(cur_room.beacon_ball_id);
        }
        for &bid in &cur_room.npc_ball_ids {
            if bid > 0
                && !cur_room.destroyed_npc_ball_ids.contains(&bid)
                && !candidate_balls.contains(&bid)
            {
                candidate_balls.push(bid);
            }
        }
    }
    if hive.warden_npc_ball_id > 0 && !candidate_balls.contains(&hive.warden_npc_ball_id) {
        candidate_balls.push(hive.warden_npc_ball_id);
    }
    for r in &hive.rooms {
        if r.beacon_ball_id > 0 && !candidate_balls.contains(&r.beacon_ball_id) {
            candidate_balls.push(r.beacon_ball_id);
        }
    }

    if !candidate_balls.is_empty() {
        if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
            let view = sys_handle.view();
            for &bid in &candidate_balls {
                if let Some(ball) = view.balls.get(&bid) {
                    if ball.position.is_finite() {
                        return ball.position;
                    }
                }
            }
        }
        if let Some(pos) = ctx.db.with_snapshot(|snap| {
            candidate_balls.iter().find_map(|bid| {
                snap.item_positions
                    .get(bid)
                    .copied()
                    .map(DVec3::from_array)
                    .filter(|p| p.is_finite())
            })
        }) {
            return pos;
        }
    }

    let anchor = ctx
        .sde
        .celestials_by_system
        .get(&sys_id)
        .and_then(|list| {
            list.iter()
                .find(|c| c.position.length_squared() > 1.0 && c.position.is_finite())
                .or_else(|| list.first().filter(|c| c.position.is_finite()))
                .map(|c| c.position)
        })
        .unwrap_or(DVec3::ZERO);
    let seed = splitmix64_mix(
        (u64::from(sys_id) << 32)
            ^ (u64::from(hive.dungeon_id) << 8)
            ^ u64::from(hive.current_room.max(1)),
    );
    let hx = splitmix64_mix(seed);
    let hy = splitmix64_mix(hx);
    let hz = splitmix64_mix(hy);
    let offset_axis = |h: u64, min_m: f64, span_cells: u64| -> f64 {
        let sign = if (h & 1) == 0 { 1.0 } else { -1.0 };
        let cell = ((h >> 1) % span_cells) as f64;
        sign * (min_m + cell * 250_000.0)
    };
    let offset = DVec3::new(
        offset_axis(hx, 2_500_000.0, 41),
        offset_axis(hy, 500_000.0, 17),
        offset_axis(hz, 2_500_000.0, 41),
    );
    let pos = anchor + offset;
    DVec3::new(pos.x.round(), pos.y.round(), pos.z.round())
}

pub(crate) fn resolve_fw_or_special_warp_target(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    target_id: i64,
    target_str_opt: Option<&str>,
) -> Option<DVec3> {
    resolve_fw_or_special_warp_target_inner(ctx, sys_id, target_id, target_str_opt, false)
}

/// Resolves special-site warp coordinates strictly by `DungeonTemplateId` (`dungeon_id`)
/// so `DungeonWarpTarget::Template` never matches FW gate, instance, system, or beacon IDs (`PVE-095`).
pub(super) fn resolve_special_site_warp_target_by_template(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    tpl_id: DungeonTemplateId,
) -> Option<DVec3> {
    resolve_fw_or_special_warp_target_inner(
        ctx,
        sys_id,
        i64::from(tpl_id.as_u32()),
        None,
        true,
    )
}

fn resolve_fw_or_special_warp_target_inner(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    target_id: i64,
    target_str_opt: Option<&str>,
    template_only: bool,
) -> Option<DVec3> {
    if !template_only {
        let fw_pos = ctx.db.with_snapshot(|snap| {
            let has_fw = snap
                .fw_runtime
                .fw_complexes
                .iter()
                .any(|(&gid, (csys, _, _, _, done))| gid == target_id && *csys == sys_id && !*done)
                || snap
                    .insurgency_runtime
                    .insurgency_instances
                    .iter()
                    .any(|s| s.instance_id == target_id && s.solar_system_id == sys_id && !s.completed);
            has_fw
                .then(|| {
                    snap.system_states
                        .get(&sys_id)
                        .and_then(|st| st.fw_complex_position)
                        .map(DVec3::from_array)
                })
                .flatten()
        });
        if fw_pos.is_some() {
            return fw_pos;
        }
    }
    let matched_special = crate::services::pve_special_sites::read_pve_special_reg(ctx, |reg| {
        if let Some(hf) = reg.homefront_sites.get(&sys_id).and_then(|v| {
            v.iter().find(|s| {
                !s.completed
                    && (i64::from(s.dungeon_id) == target_id
                        || (!template_only && s.instance_id == target_id))
            })
        }) {
            return (
                Some(DVec3::new(
                    10_000.0 + ((hf.instance_id % 100) as f64) * 5_000.0,
                    ((hf.instance_id % 10) as f64) * 1_000.0,
                    0.0,
                )),
                None,
            );
        }
        if let Some(tr) = reg.triglavian_sites.get(&sys_id).and_then(|v| {
            v.iter().find(|s| {
                !s.completed
                    && (i64::from(s.dungeon_id) == target_id
                        || (!template_only && s.instance_id == target_id))
            })
        }) {
            return (
                Some(crate::services::pve_special_sites::triglavian_site_position(
                    &ctx.sde, tr,
                )),
                None,
            );
        }
        for inc in reg
            .incursions
            .values()
            .filter(|i| i.state != "Ended" && i.state != "Withdrawing")
        {
            if let Some(s) = inc.sites.iter().find(|s| {
                s.solar_system_id == sys_id
                    && (i64::from(s.dungeon_id) == target_id
                        || (!template_only && target_str_opt == Some(s.site_id.as_str())))
            }) {
                return (Some(DVec3::from_array(s.position)), None);
            }
        }
        if let Some(h) = reg.drifter_hives.get(&sys_id).filter(|h| {
            !h.cleared
                && ((target_id > 0
                    && (i64::from(h.dungeon_id) == target_id
                        || (!template_only
                            && (i64::from(h.solar_system_id) == target_id
                                || h.rooms.first().is_some_and(|r| {
                                    r.beacon_ball_id > 0 && r.beacon_ball_id == target_id
                                })))))
                    || (!template_only && target_str_opt == Some(h.site_id.as_str())))
        }) {
            return (None, Some(h.clone()));
        }
        (None, None)
    });
    if let Some(pos) = matched_special.0 {
        return Some(pos);
    }
    matched_special
        .1
        .map(|hive| resolve_drifter_hive_warp_position(ctx, sys_id, &hive))
}

pub(super) fn find_active_dungeon_id_at_position(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    pos: [f64; 3],
) -> Option<u32> {
    let now_unix = ctx.now_unix();
    let runtime_did = ctx.db.with_snapshot(|snap| {
        if let Some(did) = snap.dungeon_runtime.instances.values().find_map(|inst| {
            (!instance_is_finished(inst)
                && inst.solar_system_id == sys_id
                && inst
                    .entry_gate_pos
                    .is_some_and(|ep| dist3(pos, ep) <= POCKET_RADIUS_M))
            .then_some(inst.dungeon_id)
        }) {
            return Some(did);
        }
        match find_deadspace_pocket_in_snap(snap, sys_id, pos, now_unix) {
            Some(DeadspacePocketMatch::DungeonRoom { instance_id, .. }) => snap
                .dungeon_runtime
                .instances
                .get(&instance_id)
                .map(|inst| inst.dungeon_id),
            Some(DeadspacePocketMatch::HomefrontPocket { dungeon_id, .. }) => Some(dungeon_id),
            Some(DeadspacePocketMatch::MissionPocket { template_id, .. }) => ctx
                .sde
                .missions
                .get(&template_id)
                .and_then(|t| t.dungeon_id)
                .filter(|&d| d > 0),
            None => None,
        }
    });
    if runtime_did.is_some() {
        return runtime_did;
    }

    read_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system.get(&sys_id).and_then(|sites| {
            sites
                .iter()
                .find(|s| !s.cleared && dist3(pos, s.position) <= POCKET_RADIUS_M)
                .map(|s| s.dungeon_id)
        })
    })
}

pub(crate) struct CompletedDungeonCleanup {
    pub(crate) dungeon_id: u32,
    pub(crate) recipient_char_ids: Vec<i64>,
    pub(crate) non_npc_balls_to_remove: Vec<i64>,
    pub(crate) npc_balls_to_remove: Vec<i64>,
    pub(crate) emit_completed: bool,
    pub(crate) emit_failed: bool,
    pub(crate) is_mission: bool,
}

pub(super) fn apply_complete_dungeon_instance_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    instance_id: i64,
    char_id: i64,
    force_full_despawn: bool,
    now_unix: u64,
) -> Option<CompletedDungeonCleanup> {
    apply_finish_dungeon_instance_snap(snap, instance_id, char_id, false, force_full_despawn, now_unix)
}

pub(crate) fn apply_finish_dungeon_instance_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    instance_id: i64,
    char_id: i64,
    is_fail: bool,
    force_full_despawn: bool,
    now_unix: u64,
) -> Option<CompletedDungeonCleanup> {
    let was_despawned = snap
        .dungeon_runtime
        .instances
        .get(&instance_id)
        .is_none_or(|i| i.despawned);
    if was_despawned {
        return None;
    }
    let has_loot = !is_fail
        && !force_full_despawn
        && snap
            .dungeon_runtime
            .instances
            .get(&instance_id)
            .is_some_and(|i| has_unlooted_containers_in_snap(snap, i));

    let mut non_npc_balls_to_remove = Vec::new();
    let mut npc_balls_to_remove = Vec::new();
    let mut container_cleanup_ids = Vec::new();
    let mut asteroid_cleanup_ids = Vec::new();
    let mut result = None;

    if let Some(inst) = snap.dungeon_runtime.instances.get_mut(&instance_id) {
        let was_completed = inst.completed;
        let was_finished = instance_is_finished(inst);
        let was_failed = inst.failed;
        record_dungeon_actor(inst, char_id);
        if is_fail {
            inst.failed = true;
            inst.completed = false;
        } else if !was_failed {
            inst.completed = true;
            inst.completed_unix.get_or_insert(now_unix);
        }
        for obj in &mut inst.objectives {
            if obj.status != DungeonObjectiveStatus::Completed {
                if is_fail {
                    obj.status = DungeonObjectiveStatus::Failed;
                } else if !was_failed {
                    obj.status = DungeonObjectiveStatus::Completed;
                }
            }
        }
        if let Some(eg) = inst.entry_gate_ball_id.take() {
            non_npc_balls_to_remove.push(eg);
        }
        for r in &mut inst.rooms {
            non_npc_balls_to_remove.extend(collect_all_room_gate_ids(r));
            r.gate_ball_id = None;
            for gl in &mut r.gate_links {
                gl.gate_ball_id = None;
            }
            for grp in &mut r.npc_groups {
                npc_balls_to_remove.extend(grp.npc_ball_ids.drain(..));
                grp.dead_npc_ball_ids.clear();
                grp.npc_ball_meta.clear();
                grp.npc_ball_tags.clear();
                grp.npc_ball_names.clear();
                grp.npc_ball_bounties.clear();
                if !is_fail && !was_failed {
                    grp.cleared = true;
                }
            }
            if !is_fail && !was_failed {
                r.cleared = true;
            }
            for obj in &mut r.objects {
                let is_cont_or_hack = (obj.is_container || obj.is_hackable)
                    && !crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(obj);
                let keep_for_loot = has_loot
                    && is_cont_or_hack
                    && (!obj.is_hackable || obj.hacked)
                    && obj.spawned
                    && !obj.destroyed;
                if !keep_for_loot && obj.ball_id > 0 {
                    if obj.spawned {
                        if is_cont_or_hack {
                            container_cleanup_ids.push(obj.ball_id);
                        }
                        if crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(obj) {
                            asteroid_cleanup_ids.push(obj.ball_id);
                        }
                        non_npc_balls_to_remove.push(obj.ball_id);
                    }
                    // Preserve `obj.ball_id` when `obj.destroyed` so post-`npc_death_hook`
                    // combat handlers still settle the structure once after `CompleteDungeon`
                    // or `FailDungeon` (`OWN-01`).
                    if !obj.destroyed {
                        obj.ball_id = 0;
                    }
                    obj.spawned = false;
                }
            }
        }
        if has_loot {
            inst.despawned = false;
            let grace_until = now_unix.saturating_add(DUNGEON_COMPLETION_LOOT_GRACE_SECS);
            inst.loot_grace_until_unix.get_or_insert(grace_until);
            inst.despawn_after_unix.get_or_insert(grace_until);
        } else {
            inst.despawned = true;
            inst.loot_grace_until_unix = None;
            inst.despawn_after_unix = Some(now_unix);
        }
        let emit_failed = is_fail && !was_finished;
        let emit_completed = !is_fail && !was_completed && !was_failed;
        let is_mission = inst.category == "Mission";
        result = Some(CompletedDungeonCleanup {
            dungeon_id: inst.dungeon_id,
            recipient_char_ids: Vec::new(),
            non_npc_balls_to_remove,
            npc_balls_to_remove,
            emit_completed,
            emit_failed,
            is_mission,
        });
    }
    if let (Some(ref mut done), Some(inst)) = (&mut result, snap.dungeon_runtime.instances.get(&instance_id)) {
        done.recipient_char_ids = collect_dungeon_event_recipients_in_snap(snap, inst, None, char_id);
        done.emit_failed = done.emit_failed && !done.recipient_char_ids.is_empty();
    }

    cleanup_instance_containers_in_snap(snap, &container_cleanup_ids);
    for aid in asteroid_cleanup_ids {
        snap.asteroids.remove(&aid);
        snap.item_positions.remove(&aid);
    }
    crate::services::pve_hacking_sites::purge_dungeon_hacking_games_in_snap(
        snap,
        Some(instance_id),
        &[],
        now_unix,
    );
    result
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_completed_dungeon_effects_sync(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    pending_notifications: Option<
        &dyn AnyRwLock<
            HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>,
        >,
    >,
    notify_tx: Option<
        &tokio::sync::broadcast::Sender<(
            i64,
            crate::router::cache_notifications::PendingMachoNotification,
        )>,
    >,
    sys_id: SolarSystemId,
    dungeon_id: u32,
    recipient_char_ids: &[i64],
    emit_completed: bool,
    clear_exploration_sites: bool,
    now_unix: u64,
) {
    if !emit_completed {
        return;
    }
    let mut cleared_sig_ids = Vec::new();
    if clear_exploration_sites {
        crate::services::pve_exploration::with_pve_exploration_reg_db(db, now_unix, |reg| {
            if let Some(sites) = reg.sites_by_system.get_mut(&sys_id) {
                for s in sites.iter_mut() {
                    if !s.cleared && s.dungeon_id == dungeon_id && s.site_category == "Deadspace" {
                        s.cleared = true;
                        cleared_sig_ids.push(s.site_id.clone());
                    }
                }
            }
        });
    }
    if !cleared_sig_ids.is_empty() {
        let mut collapsed_now = Vec::new();
        db.with_mut_snapshot(|snap| {
            if let Some(sigs) = snap.cosmic_signatures.get_mut(&sys_id) {
                for sig in sigs.iter_mut() {
                    if !sig.collapsed && cleared_sig_ids.contains(&sig.signature_id) {
                        sig.collapsed = true;
                        collapsed_now.push(sig.signature_id.clone());
                    }
                }
            }
        });
        if let (Some(pend), Some(tx)) = (pending_notifications, notify_tx) {
            for sig_id in &collapsed_now {
                crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_site_removed_with_db(
                    db, pend, tx, sig_id,
                );
            }
        }
    }
    for &recipient_char_id in recipient_char_ids {
        if recipient_char_id > 0 {
            crate::services::notify_emitters_ess_bounties::push_char_notification_with_db(
                db,
                pending_notifications,
                notify_tx,
                recipient_char_id,
                "OnDungeonCompleted",
                vec![PyRep::Integer(i64::from(dungeon_id))],
            );
        }
    }
}

fn collect_due_loot_grace_instances(ctx: &ServerContext, now_unix: u64) -> Vec<(SolarSystemId, i64)> {
    if !has_dungeon_runtime_store(ctx) {
        return Vec::new();
    }
    read_dungeon_runtime_store(ctx, |store| {
        store
            .instances
            .values()
            .filter(|inst| {
                (inst.completed || inst.failed)
                    && !inst.despawned
                    && inst
                        .loot_grace_until_unix
                        .or(inst.despawn_after_unix)
                        .is_some_and(|due| now_unix >= due)
            })
            .map(|inst| (inst.solar_system_id, inst.instance_id))
            .collect()
    })
}

/// Synchronously finalizes all completed/failed dungeon instances whose loot-grace deadline
/// has elapsed (called from `sp6_lifecycle::cluster_tick::on_advance_secs_internal`).
pub(crate) fn expire_due_dungeon_loot_grace_sync(ctx: &ServerContext) -> usize {
    let now_unix = ctx.db.clock().now_unix_secs();
    let due = collect_due_loot_grace_instances(ctx, now_unix);
    if due.is_empty() {
        return 0;
    }
    let mut swept = 0usize;
    for (sys_id, inst_id) in due {
        let cleanup = ctx.db.with_mut_snapshot(|snap| {
            let done = apply_complete_dungeon_instance_snap(snap, inst_id, 0, true, now_unix);
            if done.as_ref().is_some_and(|d| d.is_mission) {
                crate::services::agents_missions::agents_missions_dungeon::sync_mission_from_dungeon_in_snap(snap, inst_id);
            }
            done
        });
        if let Some(done) = cleanup {
            swept += 1;
            if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
                for bid in done
                    .non_npc_balls_to_remove
                    .iter()
                    .chain(done.npc_balls_to_remove.iter())
                {
                    sys_handle.try_remove_ball(*bid);
                }
            }
            if !done.npc_balls_to_remove.is_empty() {
                crate::services::combat_crimewatch::remove_extended_npcs(
                    ctx,
                    sys_id,
                    &done.npc_balls_to_remove,
                );
            }
            finalize_completed_dungeon_effects_sync(
                &ctx.db,
                Some(&ctx.pending_notifications),
                Some(&ctx.notify_tx),
                sys_id,
                done.dungeon_id,
                &done.recipient_char_ids,
                done.emit_completed,
                !done.is_mission,
                now_unix,
            );
        }
    }
    swept
}

/// Asynchronously finalizes all completed/failed dungeon instances whose loot-grace deadline
/// has elapsed across all solar systems (called from `tick_background_cluster_with_step_inner`).
pub(crate) async fn expire_all_due_dungeon_loot_grace(ctx: &ServerContext) -> usize {
    let now_unix = ctx.db.clock().now_unix_secs();
    let due = collect_due_loot_grace_instances(ctx, now_unix);
    let count = due.len();
    for (sys_id, inst_id) in due {
        super::actions::complete_and_flush_instance(
            super::actions::DungeonRuntimeDeps::from_ctx(ctx),
            sys_id,
            inst_id,
            0,
            true,
        )
        .await;
    }
    count
}

#[cfg(test)]
#[path = "pve_dungeon_runtime_ops_edges_tests.rs"]
mod pve_dungeon_runtime_ops_edges_tests;
