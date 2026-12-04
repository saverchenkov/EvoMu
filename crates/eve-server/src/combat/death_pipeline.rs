//! `death_pipeline` — Canonical ship destruction, wreck spawning, 50% loot drop, pod ejection, insurance payout, and killmail generation (`C-3`).

#![forbid(unsafe_code)]

use crate::router::notify_registry::{BallparkScene, OnDroneControlLost, OnDroneStateChange};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::{InventoryFlag, InventoryItemRecord, KillmailRecord};
use eve_destiny::{Ball, MovementMode, SlimItemMeta};
use eve_sde::attr_ids::{AGILITY, MAX_VELOCITY};
use eve_sde::classification::{cat_ids, group_ids, is_structure_id, type_ids, ZARZAKH_SYSTEM_ID};
use glam::DVec3;
use std::collections::{HashMap, HashSet};

const CAPSULE_GROUP_ID: u32 = 29;
const CAPSULE_CORPSE_TYPE_ID: u32 = 25;
const CORPSE_DEFAULT_GROUP_ID: u32 = 14;
const SHIP_WRECK_FALLBACK_TYPE_ID: u32 = 26557;
const WRECK_GROUP_ID: u32 = 186;
const ESCAPE_BAY_CAPACITY_ATTR_ID: u16 = 3020;
const DEFAULT_NPC_CORP_ID: i64 = 1_000_009;
const CONCORD_OWNER_CORP_ID: i64 = 1_000_125;
const PEND_INSURANCE_CORP_ID: i64 = 1_000_132;
const MIN_PLAYER_CHARACTER_ID: i64 = 90_000_000;
const GODMA_EFFECT_ONLINE_SLOT: i32 = 10;
const KILL_RIGHT_DURATION_SECS: u64 = 30 * 86_400;
const FALLBACK_SHIP_BASE_ISK: f64 = 230_000.0;
const FALLBACK_POD_BASE_ISK: f64 = 1_000.0;
const UNPRICED_MODULE_BASE_ISK: f64 = 100.0;
const PENDING_BALL_OP_CAP_PER_SYSTEM: usize = 1024;
const ESCAPE_BAY_FRIGATE_GROUPS: &[u32] = &[25, 324, 830, 831, 834, 893, 1283, 1527, 2001];

/// Deferred ballpark mutation recorded when a post-death actor command fails or hits a
/// lock-held async fallback, replayed on the next `step_wreck_and_jetcan_decay` tick.
#[derive(Debug, Clone)]
pub(crate) enum PendingDeathBallOp {
    RemoveDestroyedBall {
        ball_id: i64,
    },
    SpawnBall {
        ball: Ball,
        combat_state: eve_destiny::CombatState,
        slim_meta: SlimItemMeta,
    },
    HandoffObserver {
        old_ball_id: i64,
        new_ball_id: i64,
        added_ball_ids: Vec<i64>,
    },
}

pub(crate) fn enqueue_pending_death_ball_op(
    ctx: &ServerContext,
    sys_id: u32,
    op: PendingDeathBallOp,
) {
    let mut guard = ctx
        .pending_death_ball_ops
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let queue = guard.entry(sys_id).or_default();
    if queue.len() < PENDING_BALL_OP_CAP_PER_SYSTEM {
        queue.push(op);
    }
}

/// Replays queued death ballpark mutations and prunes stale destroyed balls still in grid view.
pub(crate) async fn reconcile_pending_death_ball_ops(
    ctx: &ServerContext,
    sys_id: u32,
) {
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let queued = {
        let mut guard = ctx
            .pending_death_ball_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.remove(&sys_id).unwrap_or_default()
    };

    let mut remaining = Vec::new();
    for op in queued {
        match op {
            PendingDeathBallOp::RemoveDestroyedBall { ball_id } => {
                if !sys_handle.view().balls.contains_key(&ball_id) {
                    continue;
                }
                sys_handle.try_remove_destroyed_ball(ball_id);
                if sys_handle.view().balls.contains_key(&ball_id) {
                    let _ = sys_handle.remove_ball(ball_id).await;
                }
                if sys_handle.view().balls.contains_key(&ball_id) {
                    tracing::warn!(sys_id, ball_id, "Failed to reconcile destroyed ball removal");
                    remaining.push(PendingDeathBallOp::RemoveDestroyedBall { ball_id });
                }
            }
            PendingDeathBallOp::SpawnBall {
                ball,
                combat_state,
                slim_meta,
            } => {
                let bid = ball.id;
                let still_in_sys = ctx.db.with_snapshot(|snap| {
                    snap.items
                        .get(&bid)
                        .is_some_and(|it| it.location_id == i64::from(sys_id))
                });
                if !still_in_sys || sys_handle.view().balls.contains_key(&bid) {
                    continue;
                }
                if let Err(err) = sys_handle
                    .spawn_ball_with_meta(ball.clone(), combat_state.clone(), slim_meta.clone())
                    .await
                {
                    tracing::warn!(sys_id, ball_id = bid, error = %err, "Failed to reconcile post-death ball spawn");
                    remaining.push(PendingDeathBallOp::SpawnBall {
                        ball,
                        combat_state,
                        slim_meta,
                    });
                }
            }
            PendingDeathBallOp::HandoffObserver {
                old_ball_id,
                new_ball_id,
                added_ball_ids,
            } => {
                let still_in_sys = ctx.db.with_snapshot(|snap| {
                    snap.items
                        .get(&new_ball_id)
                        .is_some_and(|it| it.location_id == i64::from(sys_id))
                });
                if !still_in_sys {
                    continue;
                }
                if !sys_handle.view().balls.contains_key(&new_ball_id) {
                    tracing::warn!(
                        sys_id,
                        old_ball_id,
                        new_ball_id,
                        "Observer handoff waiting for new ball spawn; requeuing"
                    );
                    remaining.push(PendingDeathBallOp::HandoffObserver {
                        old_ball_id,
                        new_ball_id,
                        added_ball_ids,
                    });
                } else if !sys_handle.try_handoff_in_space_observer(
                    old_ball_id,
                    new_ball_id,
                    &added_ball_ids,
                ) {
                    tracing::warn!(
                        sys_id,
                        old_ball_id,
                        new_ball_id,
                        "Observer handoff retry failed; requeuing"
                    );
                    remaining.push(PendingDeathBallOp::HandoffObserver {
                        old_ball_id,
                        new_ball_id,
                        added_ball_ids,
                    });
                }
            }
        }
    }

    if !remaining.is_empty() {
        let mut guard = ctx
            .pending_death_ball_ops
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(sys_id).or_default();
        for op in remaining {
            if entry.len() < PENDING_BALL_OP_CAP_PER_SYSTEM {
                entry.push(op);
            }
        }
    }

    // Reconcile any destroyed balls still visible on the grid despite DB deletion (e.g. mailbox
    // drop under transient load or actor restart recovery).
    let view = sys_handle.view();
    if !view.balls.is_empty() {
        let stale_balls: Vec<i64> = ctx.db.with_snapshot(|snap| {
            view.balls
                .keys()
                .copied()
                .filter(|bid| {
                    snap.combat_crimewatch_state
                        .recently_destroyed_item_ids
                        .contains(bid)
                        && !snap.items.contains_key(bid)
                })
                .collect()
        });
        for bid in stale_balls {
            let _ = sys_handle.remove_ball(bid).await;
            if sys_handle.view().balls.contains_key(&bid) {
                tracing::warn!(sys_id, ball_id = bid, "Failed to prune stale destroyed ball");
            }
        }
    }
}

#[inline]
const fn is_non_dropping_fit_slot(flag: InventoryFlag) -> bool {
    matches!(
        flag,
        InventoryFlag::Implant
            | InventoryFlag::RigSlot0
            | InventoryFlag::RigSlot1
            | InventoryFlag::RigSlot2
            | InventoryFlag::SubSystemSlot0
            | InventoryFlag::SubSystemSlot1
            | InventoryFlag::SubSystemSlot2
            | InventoryFlag::SubSystemSlot3
            | InventoryFlag::SubSystemSlot4
    )
}

#[inline]
const fn is_escape_bay_flag(flag: InventoryFlag) -> bool {
    matches!(
        flag,
        InventoryFlag::FrigateEscapeBay | InventoryFlag::SpecializedMobileDepotHold
    )
}

/// Result summary of the completed death pipeline execution.
#[derive(Debug, Clone)]
pub struct DeathPipelineResult {
    pub wreck_item_id: i64,
    pub wreck_type_id: u32,
    pub loot_dropped_item_ids: Vec<i64>,
    pub loot_destroyed_item_ids: Vec<i64>,
    pub ejected_capsule_id: Option<i64>,
    pub insurance_payout_isk: f64,
    pub killmail_id: i64,
}

#[derive(Debug, Default)]
pub(crate) struct DestroyedShipLootOutcome {
    pub dropped_ids: Vec<i64>,
    pub destroyed_ids: Vec<i64>,
    pub dropped_km: Vec<eve_db::KillmailItemEntry>,
    pub destroyed_km: Vec<eve_db::KillmailItemEntry>,
    pub items_isk: f64,
    pub fw_items_isk: f64,
}

#[derive(Default)]
struct DestroyedShipCleanupCapture {
    active_mod_ids: Vec<i64>,
}

/// Collects all item IDs rooted at `root_id` via `snap.items`'s location index and
/// `snap.transient_items`, stopping safely at cycles.
fn collect_subtree_ids_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    root_id: i64,
) -> HashSet<i64> {
    let mut visited = HashSet::new();
    let mut queue = Vec::new();
    for iid in snap.items.ids_in_location(root_id) {
        if visited.insert(iid) {
            queue.push(iid);
        }
    }
    if !snap.transient_items.is_empty() {
        for it in snap.transient_items.values() {
            if it.location_id == root_id && visited.insert(it.item_id) {
                queue.push(it.item_id);
            }
        }
    }
    let mut idx = 0usize;
    while idx < queue.len() {
        let parent_id = queue[idx];
        idx += 1;
        for cid in snap.items.ids_in_location(parent_id) {
            if visited.insert(cid) {
                queue.push(cid);
            }
        }
        if !snap.transient_items.is_empty() {
            for it in snap.transient_items.values() {
                if it.location_id == parent_id && visited.insert(it.item_id) {
                    queue.push(it.item_id);
                }
            }
        }
    }
    visited
}

pub(crate) fn is_item_descendant_of_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    item_id: i64,
    ancestor_id: i64,
) -> bool {
    let mut cur = item_id;
    for _ in 0..8 {
        let Some(it) = snap.items.get(&cur) else {
            return false;
        };
        if it.location_id == ancestor_id {
            return true;
        }
        if it.location_id <= 0 || it.location_id == cur {
            return false;
        }
        cur = it.location_id;
    }
    false
}

pub(crate) fn drain_nested_ship_fittings(
    ctx: &ServerContext,
    root_ship_id: i64,
    exclude_escape_bay: bool,
) -> Vec<(i64, i64, u32, u16)> {
    let nested_ship_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut out_ids = Vec::new();
        let mut seen = HashSet::new();
        let mut queue = Vec::new();
        for it in snap.items.items_in_location(root_ship_id) {
            if exclude_escape_bay && is_escape_bay_flag(it.flag) {
                continue;
            }
            if seen.insert(it.item_id) {
                queue.push((it.item_id, it.type_id));
            }
        }
        let mut idx = 0usize;
        while idx < queue.len() {
            let (iid, tid) = queue[idx];
            idx += 1;
            if ctx.sde.types.get(&tid).is_some_and(|t| t.category_id == cat_ids::SHIP) {
                out_ids.push(iid);
            }
            for child in snap.items.items_in_location(iid) {
                if seen.insert(child.item_id) {
                    queue.push((child.item_id, child.type_id));
                }
            }
        }
        out_ids
    });
    if nested_ship_ids.is_empty() {
        return Vec::new();
    }
    let mut guard = ctx.ship_fittings.write().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for sid in nested_ship_ids {
        if let Some(fit) = guard.remove(&sid) {
            for m in fit.modules.values() {
                out.push((sid, m.item_id, m.type_id, m.flag_id));
            }
        }
    }
    out
}

pub(crate) fn resolve_destroyed_ship_contents_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    ship_id: i64,
    wreck_id: i64,
    override_owner_id: Option<i64>,
    escape_frigate_id: Option<i64>,
    is_pod: bool,
    drop_threshold: f64,
    direct_child_filter: impl Fn(&InventoryItemRecord) -> bool,
    mut roll_fn: impl FnMut(i64) -> f64,
) -> DestroyedShipLootOutcome {
    // Gather direct children and the ship's subtree via `snap.items`'s location index
    // (`O(subtree)`) instead of walking the full world `items` table.
    let mut root_children: Vec<i64> = snap
        .items
        .items_in_location(ship_id)
        .chain(
            snap.transient_items
                .values()
                .filter(|i| i.location_id == ship_id),
        )
        .filter(|i| Some(i.item_id) != escape_frigate_id && direct_child_filter(i))
        .map(|i| i.item_id)
        .collect();
    root_children.sort_unstable();
    root_children.dedup();

    let mut children_by_parent: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut bfs_queue: Vec<i64> = root_children.clone();
    let mut queued: HashSet<i64> = root_children.iter().copied().collect();
    let mut idx = 0usize;
    while idx < bfs_queue.len() {
        let pid = bfs_queue[idx];
        idx += 1;
        let mut kids: Vec<i64> = snap.items.ids_in_location(pid).collect();
        if !snap.transient_items.is_empty() {
            kids.extend(
                snap.transient_items
                    .values()
                    .filter(|it| it.location_id == pid)
                    .map(|it| it.item_id),
            );
        }
        kids.retain(|&cid| Some(cid) != escape_frigate_id);
        kids.sort_unstable();
        kids.dedup();
        for &cid in &kids {
            if queued.insert(cid) {
                bfs_queue.push(cid);
            }
        }
        if !kids.is_empty() {
            children_by_parent.insert(pid, kids);
        }
    }

    struct LootVisitCtx<'a> {
        sde: &'a eve_sde::SdeRegistry,
        children_by_parent: &'a HashMap<i64, Vec<i64>>,
        visited: HashSet<i64>,
        wreck_id: i64,
        override_owner_id: Option<i64>,
        is_pod: bool,
        drop_threshold: f64,
        roll_fn: &'a mut dyn FnMut(i64) -> f64,
        out: DestroyedShipLootOutcome,
    }

    fn visit_item(
        vctx: &mut LootVisitCtx<'_>,
        snap: &mut eve_db::WorldStateSnapshot,
        iid: i64,
        survive_loc_id: i64,
        force_cargo_flag: bool,
        parent_survived: bool,
    ) {
        if !vctx.visited.insert(iid) {
            return;
        }
        let Some(item_snap) = snap.get_any_item(iid).cloned() else {
            return;
        };
        if item_snap.type_id == type_ids::PLASTIC_WRAP {
            snap.items.remove(&iid);
            snap.transient_items.remove(&iid);
            if let Some(kids) = vctx.children_by_parent.get(&iid) {
                for &cid in kids {
                    visit_item(vctx, snap, cid, survive_loc_id, true, parent_survived);
                }
            }
            return;
        }
        let sde_isk = vctx
            .sde
            .types
            .get(&item_snap.type_id)
            .map(|t| t.base_price.max(0.0))
            .unwrap_or(0.0);
        let qty_f = item_snap.quantity.max(1) as f64;
        vctx.out.fw_items_isk += sde_isk * qty_f;
        let unit_isk = if sde_isk > 0.0 {
            sde_isk
        } else {
            UNPRICED_MODULE_BASE_ISK
        };
        vctx.out.items_isk += unit_isk * qty_f;

        let survives = parent_survived
            && vctx.wreck_id > 0
            && !vctx.is_pod
            && !is_non_dropping_fit_slot(item_snap.flag)
            && (vctx.roll_fn)(iid) < vctx.drop_threshold;

        if survives {
            let was_transient = snap.is_transient_item(iid);
            if let Some(it_mut) = snap.materialize_transient_item(iid) {
                it_mut.location_id = survive_loc_id;
                if force_cargo_flag {
                    it_mut.flag = InventoryFlag::Cargo;
                }
                if let Some(oid) = vctx.override_owner_id {
                    it_mut.owner_id = oid;
                }
                if !was_transient {
                    it_mut.version += 1;
                }
            }
            vctx.out.dropped_ids.push(iid);
            vctx.out.dropped_km.push(eve_db::KillmailItemEntry {
                type_id: item_snap.type_id,
                flag: item_snap.flag as u16,
                qty_dropped: item_snap.quantity,
                qty_destroyed: 0,
                singleton: item_snap.singleton,
            });
            if let Some(kids) = vctx.children_by_parent.get(&iid) {
                for &cid in kids {
                    visit_item(vctx, snap, cid, iid, false, true);
                }
            }
        } else {
            snap.items.remove(&iid);
            snap.transient_items.remove(&iid);
            if let Some(kids) = vctx.children_by_parent.get(&iid) {
                for &cid in kids {
                    visit_item(vctx, snap, cid, survive_loc_id, false, false);
                }
            }
            vctx.out.destroyed_ids.push(iid);
            vctx.out.destroyed_km.push(eve_db::KillmailItemEntry {
                type_id: item_snap.type_id,
                flag: item_snap.flag as u16,
                qty_dropped: 0,
                qty_destroyed: item_snap.quantity,
                singleton: item_snap.singleton,
            });
        }
    }

    let mut vctx = LootVisitCtx {
        sde,
        children_by_parent: &children_by_parent,
        visited: HashSet::new(),
        wreck_id,
        override_owner_id,
        is_pod,
        drop_threshold,
        roll_fn: &mut roll_fn,
        out: DestroyedShipLootOutcome::default(),
    };
    for iid in root_children {
        visit_item(&mut vctx, snap, iid, wreck_id, true, true);
    }
    vctx.out
}

/// Synchronously executes the canonical EVE death pipeline (DB mutations, drone/fighter
/// abandonment, disconnected-ship state cleanup, session-change timer/notification, and
/// non-blocking `SystemHandle` ball updates).
pub fn execute_death_pipeline_sync(
    ctx: &ServerContext,
    sys_id: u32,
    victim_char_id: i64,
    victim_ship_id: i64,
    attacker_char_id: i64,
    victim_pos: DVec3,
    rng_seed: u64,
) -> Result<DeathPipelineResult, String> {
    execute_death_pipeline_sync_inner(
        ctx,
        sys_id,
        victim_char_id,
        victim_ship_id,
        attacker_char_id,
        victim_pos,
        rng_seed,
        false,
    )
}

#[derive(Debug, Clone, Copy)]
struct PodRespawnOutcome {
    solar_system_id: u32,
    dock_id: Option<i64>,
    cleared_zarzakh_gate: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LiveSelfDestructGuard {
    pub sys_id: u32,
    pub char_id: i64,
    pub now_unix: u64,
    pub expected_generation: Option<u64>,
    pub require_active_countdown: bool,
}

enum LiveSelfDestructCheck {
    Proceed,
    AbortNoTouch,
    PruneOrphanedCountdown,
}

fn check_live_self_destruct_guard_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    victim_ship_id: i64,
    ship: Option<&InventoryItemRecord>,
    guard: LiveSelfDestructGuard,
) -> LiveSelfDestructCheck {
    if guard.require_active_countdown {
        let current_gen = crate::services::combat_crimewatch::self_destruct_generation_in_snap(
            snap,
            victim_ship_id,
        );
        if let Some(exp_gen) = guard.expected_generation {
            if current_gen != exp_gen {
                return LiveSelfDestructCheck::AbortNoTouch;
            }
        }
        let Some(sp6_cd) = snap.sp6_lifecycle.self_destructs.get(&victim_ship_id) else {
            return LiveSelfDestructCheck::AbortNoTouch;
        };
        if sp6_cd.char_id != guard.char_id
            || sp6_cd.solar_system_id != guard.sys_id
            || guard.now_unix < sp6_cd.detonate_at_unix
        {
            return LiveSelfDestructCheck::AbortNoTouch;
        }
    }

    let in_space_valid = ship.is_some_and(|s| {
        s.owner_id == guard.char_id
            && s.location_id == i64::from(guard.sys_id)
            && snap.characters.get(&guard.char_id).is_some_and(|ch| {
                ch.solar_system_id == guard.sys_id
                    && ch.station_id.is_none()
                    && ch.structure_id.is_none()
                    && ch.active_ship_id == victim_ship_id
            })
    });
    if !in_space_valid {
        return if guard.require_active_countdown {
            LiveSelfDestructCheck::PruneOrphanedCountdown
        } else {
            LiveSelfDestructCheck::AbortNoTouch
        };
    }
    LiveSelfDestructCheck::Proceed
}

fn prune_orphaned_self_destruct_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    victim_ship_id: i64,
) {
    snap.sp6_lifecycle.self_destructs.remove(&victim_ship_id);
    let _ = crate::services::combat_crimewatch::bump_self_destruct_generation_in_snap(
        snap,
        victim_ship_id,
    );
}

pub fn execute_death_pipeline_sync_inner(
    ctx: &ServerContext,
    sys_id: u32,
    victim_char_id: i64,
    victim_ship_id: i64,
    attacker_char_id: i64,
    victim_pos: DVec3,
    rng_seed: u64,
    is_self_destruct: bool,
) -> Result<DeathPipelineResult, String> {
    execute_death_pipeline_core(
        ctx,
        DeathExecutionRequest {
            sys_id,
            victim_char_id,
            victim_ship_id,
            attacker_char_id,
            victim_pos,
            rng_seed,
            is_self_destruct,
            live_sd_guard: None,
        },
    )?
    .ok_or_else(|| format!("Ship {victim_ship_id} self-destruct guard unexpectedly skipped death pipeline"))
}

#[derive(Debug, Clone, Copy)]
struct DeathExecutionRequest {
    sys_id: u32,
    victim_char_id: i64,
    victim_ship_id: i64,
    attacker_char_id: i64,
    victim_pos: DVec3,
    rng_seed: u64,
    is_self_destruct: bool,
    live_sd_guard: Option<LiveSelfDestructGuard>,
}

struct DeathPlan {
    req: DeathExecutionRequest,
    victim_char_id: i64,
    victim_corp_owner_id: Option<i64>,
    wreck_owner_id: i64,
    victim_ship_type_id: u32,
    hull_base_isk: f64,
    is_pod: bool,
    wreck_type_id: u32,
    wreck_lifetime_secs: u64,
    now_unix: u64,
    now_filetime: eve_db::clock::WallFileTime,
    is_criminal: bool,
    drop_threshold: f64,
    loot_rng_seed: u64,
    km_hash: String,
    sys_sec: f64,
    vic_cw_suspect_or_criminal: bool,
    is_new_pvp_aggression: bool,
    corr_stage5: bool,
    active_fighter_item_ids: Vec<i64>,
}

struct CommittedDeath {
    wreck_item_id: i64,
    dropped_ids: Vec<i64>,
    destroyed_ids: Vec<i64>,
    total_value_isk: f64,
    victim_damage_taken: f64,
    ejected_cap_id: Option<i64>,
    killmail_id: i64,
    vic_all: Option<i64>,
    calculated_insurance_payout: f64,
    ins_notify: Option<(bool, i64, f64, Option<i64>, String)>,
    bounty_claimed_isk: f64,
    sec_status_updated: Option<f64>,
    kill_right_created: Option<(i64, eve_db::clock::WallFileTime)>,
    victim_piloting_ship: bool,
    nested_ship_ids: Vec<i64>,
    respawn_outcome: Option<PodRespawnOutcome>,
    cleanup_capture: DestroyedShipCleanupCapture,
}

/// Core orchestrated death pipeline decomposed into `plan` -> `commit_in_snapshot` ->
/// `apply_to_ballpark` -> `notify`.
fn execute_death_pipeline_core(
    ctx: &ServerContext,
    req: DeathExecutionRequest,
) -> Result<Option<DeathPipelineResult>, String> {
    let Some(plan) = plan_ship_death(ctx, req)? else {
        return Ok(None);
    };
    let Some(committed) = commit_ship_death_in_snap(ctx, &plan)? else {
        return Ok(None);
    };
    let cycled_mod_ids = apply_ship_death_to_ballpark(ctx, &plan, &committed);
    notify_ship_death(ctx, &plan, &committed, &cycled_mod_ids);
    Ok(Some(DeathPipelineResult {
        wreck_item_id: committed.wreck_item_id,
        wreck_type_id: plan.wreck_type_id,
        loot_dropped_item_ids: committed.dropped_ids,
        loot_destroyed_item_ids: committed.destroyed_ids,
        ejected_capsule_id: committed.ejected_cap_id,
        insurance_payout_isk: committed.calculated_insurance_payout,
        killmail_id: committed.killmail_id,
    }))
}

/// Draws one server RNG seed per ship destruction when caller omitted an explicit deterministic
/// test seed, avoiding same-second timestamp collisions across concurrent kills.
fn draw_death_loot_seed(ctx: &ServerContext, explicit_seed: u64, victim_ship_id: i64) -> u64 {
    if explicit_seed != 0 {
        return explicit_seed;
    }
    if let Some(draw) = ctx.mechanic_rng.try_next_u64() {
        let mixed = draw ^ (victim_ship_id as u64).rotate_left(17);
        if mixed != 0 {
            return mixed;
        }
    }
    let seq = ctx
        .combat_rng_seq
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let fallback = (seq ^ (victim_ship_id as u64)).wrapping_mul(6364136223846793005);
    fallback.max(1)
}

#[inline]
fn deterministic_loot_roll(loot_seed: u64, item_id: i64) -> f64 {
    let mixed = (loot_seed ^ (item_id as u64)).wrapping_mul(6364136223846793005);
    ((mixed ^ (mixed >> 32)) >> 32) as f64 / 4294967296.0
}

fn plan_ship_death(
    ctx: &ServerContext,
    req: DeathExecutionRequest,
) -> Result<Option<DeathPlan>, String> {
    enum DeathPrecheckErr {
        User(String),
        CancelledNoDestruct,
        PruneOrphanedOnly(LiveSelfDestructGuard),
    }

    let precheck = ctx.db.with_snapshot(|snap| {
        let ship_opt = snap.items.get(&req.victim_ship_id);
        if let Some(guard) = req.live_sd_guard {
            match check_live_self_destruct_guard_in_snap(
                snap,
                req.victim_ship_id,
                ship_opt,
                guard,
            ) {
                LiveSelfDestructCheck::Proceed => {}
                LiveSelfDestructCheck::AbortNoTouch => {
                    return Err(DeathPrecheckErr::CancelledNoDestruct);
                }
                LiveSelfDestructCheck::PruneOrphanedCountdown => {
                    return Err(DeathPrecheckErr::PruneOrphanedOnly(guard));
                }
            }
        }
        let Some(ship) = ship_opt else {
            if req.live_sd_guard.is_some() {
                return Err(DeathPrecheckErr::CancelledNoDestruct);
            }
            return Err(DeathPrecheckErr::User(format!(
                "Ship {} not found in world repository",
                req.victim_ship_id
            )));
        };
        let cat_id = ctx
            .sde
            .types
            .get(&ship.type_id)
            .map(|t| t.category_id)
            .unwrap_or(cat_ids::SHIP);
        if cat_id != cat_ids::SHIP {
            return Err(DeathPrecheckErr::User(format!(
                "Item {} (type {}, category {cat_id}) is not a ship",
                req.victim_ship_id, ship.type_id
            )));
        }
        let base = ctx
            .sde
            .types
            .get(&ship.type_id)
            .map(|t| t.base_price)
            .unwrap_or(FALLBACK_SHIP_BASE_ISK);
        let resolved_pilot = snap
            .characters
            .character_by_active_ship(req.victim_ship_id)
            .map(|c| c.character_id)
            .or_else(|| {
                snap.sp6_lifecycle
                    .disconnected_ships
                    .values()
                    .find(|d| d.ship_id == req.victim_ship_id)
                    .map(|d| d.char_id)
            });
        let corp_owner_id = if resolved_pilot.is_none()
            && !snap.characters.contains_key(&ship.owner_id)
            && snap.corporations.contains_key(&ship.owner_id)
        {
            Some(ship.owner_id)
        } else {
            None
        };
        let resolved_vic = if corp_owner_id.is_some() {
            0
        } else if req.victim_char_id > 0 {
            req.victim_char_id
        } else {
            resolved_pilot.unwrap_or(ship.owner_id)
        };
        let needs_structure_sync = corp_owner_id.is_none()
            && snap.characters.get(&resolved_vic).is_some_and(|c| {
                is_structure_id(c.home_station_id)
                    && (c.active_ship_id == req.victim_ship_id
                        || snap
                            .sp6_lifecycle
                            .disconnected_ships
                            .get(&resolved_vic)
                            .is_some_and(|d| d.ship_id == req.victim_ship_id))
            });
        Ok::<_, DeathPrecheckErr>((
            ship.type_id,
            base,
            resolved_vic,
            corp_owner_id,
            needs_structure_sync,
        ))
    });

    let (victim_ship_type_id, base_price, victim_char_id, victim_corp_owner_id, needs_structure_sync) =
        match precheck {
            Ok(v) => v,
            Err(DeathPrecheckErr::CancelledNoDestruct) => return Ok(None),
            Err(DeathPrecheckErr::PruneOrphanedOnly(guard)) => {
                ctx.db
                    .tx("prune_orphaned_self_destruct", |wtx| {
                        let ship_opt = wtx.snap.items.get(&req.victim_ship_id).cloned();
                        if matches!(
                            check_live_self_destruct_guard_in_snap(
                                wtx.snap,
                                req.victim_ship_id,
                                ship_opt.as_ref(),
                                guard,
                            ),
                            LiveSelfDestructCheck::PruneOrphanedCountdown
                        ) {
                            prune_orphaned_self_destruct_in_snap(wtx.snap, req.victim_ship_id);
                        }
                        Ok::<_, eve_db::TxError>(())
                    })
                    .map_err(|e| format!("orphaned self-destruct prune tx failed: {e:?}"))?;
                return Ok(None);
            }
            Err(DeathPrecheckErr::User(e)) => return Err(e),
        };

    let wreck_owner_id = victim_corp_owner_id.unwrap_or(victim_char_id);
    let is_pod = type_ids::is_capsule(victim_ship_type_id)
        || ctx
            .sde
            .types
            .get(&victim_ship_type_id)
            .is_some_and(|t| t.group_id == CAPSULE_GROUP_ID);
    if is_pod && needs_structure_sync {
        crate::services::station_structure::structure_lifecycle::sync_all_structures(ctx);
    }
    let wreck_type_id = if is_pod {
        CAPSULE_CORPSE_TYPE_ID
    } else {
        ctx.sde
            .resolve_wreck_type_id(victim_ship_type_id, None)
            .unwrap_or(SHIP_WRECK_FALLBACK_TYPE_ID)
    };
    let wreck_lifetime_secs =
        crate::services::combat_crimewatch::combat_wrecks_killmails::compute_container_lifetime_secs(
            ctx,
            req.sys_id,
            wreck_type_id,
        );

    let now_unix = ctx.now_unix();
    let now_filetime = ctx.now_machonet_wall_filetime();
    // Read crimewatch state strictly before entering the DB write tx to uphold lock hierarchy.
    let (is_criminal, vic_cw_suspect_or_criminal, is_new_pvp_aggression) = {
        let cw = ctx.crimewatch.read().unwrap_or_else(|e| e.into_inner());
        let vic_st = (victim_char_id > 0)
            .then(|| cw.states.get(&victim_char_id))
            .flatten();
        let is_crim = vic_st.is_some_and(|s| s.is_criminal(now_unix));
        let is_susp_or_crim =
            vic_st.is_some_and(|s| s.is_suspect(now_unix) || s.is_criminal(now_unix));
        let is_new_agg = if !req.is_self_destruct
            && req.attacker_char_id > 0
            && victim_char_id > 0
            && req.attacker_char_id != victim_char_id
            && req.attacker_char_id != CONCORD_OWNER_CORP_ID
        {
            cw.get_aggression(req.attacker_char_id, victim_char_id, now_unix)
                .is_none_or(|r| is_pod && !r.is_pod)
        } else {
            false
        };
        (is_crim, is_susp_or_crim, is_new_agg)
    };

    let sys_sec = ctx
        .sde
        .solar_systems
        .get(&req.sys_id)
        .map(|s| s.security_status)
        .unwrap_or(1.0);
    let corr_stage5 = sys_sec > 0.0
        && sys_sec < 0.45
        && crate::services::insurgency_services::insurgency_system_corruption_stage(
            ctx, req.sys_id,
        ) >= 5;

    let hull_base_isk = if base_price > 0.0 {
        base_price
    } else if is_pod {
        FALLBACK_POD_BASE_ISK
    } else {
        FALLBACK_SHIP_BASE_ISK
    };
    let drop_threshold = if req.is_self_destruct {
        0.0
    } else {
        crate::services::security_mgr::insurgency_pvp_loot_drop_threshold(
            ctx,
            req.sys_id,
            req.attacker_char_id,
            victim_char_id,
            req.is_self_destruct,
        )
    };
    let active_fighter_item_ids: Vec<i64> = ctx
        .systems
        .snapshot_fighters_for_system(req.sys_id)
        .active_fighters
        .values()
        .filter(|f| {
            ((victim_char_id > 0 && f.owner_char_id == victim_char_id)
                || f.parent_ship_id == req.victim_ship_id)
                && !f.is_abandoned
        })
        .map(|f| f.item_id)
        .collect();
    let loot_rng_seed = draw_death_loot_seed(ctx, req.rng_seed, req.victim_ship_id);
    let km_hash = crate::services::combat_crimewatch::compute_killmail_esi_hash(
        victim_char_id,
        req.attacker_char_id,
        victim_ship_type_id,
        now_unix,
    );

    Ok(Some(DeathPlan {
        req,
        victim_char_id,
        victim_corp_owner_id,
        wreck_owner_id,
        victim_ship_type_id,
        hull_base_isk,
        is_pod,
        wreck_type_id,
        wreck_lifetime_secs,
        now_unix,
        now_filetime,
        is_criminal,
        drop_threshold,
        loot_rng_seed,
        km_hash,
        sys_sec,
        vic_cw_suspect_or_criminal,
        is_new_pvp_aggression,
        corr_stage5,
        active_fighter_item_ids,
    }))
}

fn commit_ship_death_in_snap(
    ctx: &ServerContext,
    plan: &DeathPlan,
) -> Result<Option<CommittedDeath>, String> {
    enum DeathTxOutcome<T> {
        Committed(T),
        OrphanedPruned,
    }
    enum DeathTxErr {
        User(String),
        CancelledNoDestruct,
        Tx(eve_db::TxError),
    }
    impl From<String> for DeathTxErr {
        fn from(err: String) -> Self {
            Self::User(err)
        }
    }
    impl eve_db::FromTxError for DeathTxErr {
        fn from_tx_error(err: eve_db::TxError) -> Self {
            Self::Tx(err)
        }
    }

    let req = plan.req;
    let tx_outcome = ctx.db.tx("execute_death_pipeline_sync", |wtx| {
        let snap = &mut *wtx.snap;
        let ship_opt = snap.items.get(&req.victim_ship_id).cloned();
        if let Some(guard) = req.live_sd_guard {
            match check_live_self_destruct_guard_in_snap(
                snap,
                req.victim_ship_id,
                ship_opt.as_ref(),
                guard,
            ) {
                LiveSelfDestructCheck::Proceed => {}
                LiveSelfDestructCheck::AbortNoTouch => {
                    return Err(DeathTxErr::CancelledNoDestruct);
                }
                LiveSelfDestructCheck::PruneOrphanedCountdown => {
                    prune_orphaned_self_destruct_in_snap(snap, req.victim_ship_id);
                    return Ok(DeathTxOutcome::OrphanedPruned);
                }
            }
        }
        let Some(ship) = ship_opt else {
            if req.live_sd_guard.is_some() {
                return Err(DeathTxErr::CancelledNoDestruct);
            }
            return Err(DeathTxErr::User(format!(
                "Ship {} not found in world repository",
                req.victim_ship_id
            )));
        };
        let cat_id = ctx
            .sde
            .types
            .get(&ship.type_id)
            .map(|t| t.category_id)
            .unwrap_or(cat_ids::SHIP);
        if cat_id != cat_ids::SHIP {
            return Err(DeathTxErr::User(format!(
                "Item {} (type {}, category {cat_id}) is not a ship",
                req.victim_ship_id, ship.type_id
            )));
        }
        let ins_settlement =
            crate::services::combat_crimewatch::combat_wrecks_killmails::settle_ship_insurance_payout_in_snap(
                snap,
                &ctx.sde,
                plan.victim_char_id,
                req.victim_ship_id,
                ship.type_id,
                plan.is_pod
                    || plan.is_criminal
                    || req.is_self_destruct
                    || req.attacker_char_id == CONCORD_OWNER_CORP_ID,
                true,
                plan.now_unix,
            );

        let victim_piloting_ship = plan.victim_corp_owner_id.is_none()
            && (snap
                .characters
                .get(&plan.victim_char_id)
                .is_some_and(|v| {
                    v.active_ship_id == req.victim_ship_id
                        && !snap.structures.contains_key(&v.active_ship_id)
                })
                || snap
                    .sp6_lifecycle
                    .disconnected_ships
                    .get(&plan.victim_char_id)
                    .is_some_and(|d| d.ship_id == req.victim_ship_id));

        for &fighter_iid in &plan.active_fighter_item_ids {
            if let Some(fit_it) = snap.items.get_mut(&fighter_iid) {
                if fit_it.location_id == req.victim_ship_id {
                    fit_it.location_id = i64::from(req.sys_id);
                    fit_it.flag = InventoryFlag::None;
                }
            }
        }

        // Single indexed subtree pass covers courier failure detection, active-module cleanup,
        // transient attribute cleanup, and nested-ship fitting eviction.
        let subtree_ids = collect_subtree_ids_in_snap(snap, req.victim_ship_id);
        let courier_cids: Vec<i64> = snap
            .contracts
            .values()
            .filter(|c| {
                c.contract_type == "Courier"
                    && c.status == "InProgress"
                    && c.item_ids.iter().any(|iid| subtree_ids.contains(iid))
            })
            .map(|c| c.contract_id)
            .collect();
        for cid in courier_cids {
            snap.fail_courier_contract(cid, plan.now_unix);
        }

        let wrap_ids: Vec<i64> = snap
            .items
            .items_in_location(req.victim_ship_id)
            .filter(|i| i.type_id == type_ids::PLASTIC_WRAP)
            .map(|i| i.item_id)
            .collect();
        for wid in wrap_ids {
            let nested_ids: Vec<i64> = snap.items.ids_in_location(wid).collect();
            for nid in nested_ids {
                if let Some(nit) = snap.items.get_mut(&nid) {
                    nit.location_id = req.victim_ship_id;
                    nit.owner_id = plan.wreck_owner_id;
                    nit.flag = InventoryFlag::Cargo;
                }
            }
            snap.items.remove(&wid);
        }

        let escape_frigate_id: Option<i64> = if !plan.is_pod
            && victim_piloting_ship
            && snap.characters.contains_key(&plan.victim_char_id)
        {
            let has_feb = ctx
                .sde
                .types
                .get(&plan.victim_ship_type_id)
                .is_some_and(|t| {
                    t.default_attributes
                        .get(&ESCAPE_BAY_CAPACITY_ATTR_ID)
                        .copied()
                        .unwrap_or(0.0)
                        > 0.0
                        || matches!(
                            t.group_id,
                            group_ids::BATTLESHIP | group_ids::BLACK_OPS | group_ids::MARAUDER
                        )
                });
            if has_feb {
                snap.items
                    .items_in_location(req.victim_ship_id)
                    .find(|i| {
                        i.singleton
                            && is_escape_bay_flag(i.flag)
                            && ctx.sde.types.get(&i.type_id).is_some_and(|t| {
                                ESCAPE_BAY_FRIGATE_GROUPS.contains(&t.group_id)
                            })
                    })
                    .map(|i| i.item_id)
            } else {
                None
            }
        } else {
            None
        };

        let mut nested_ship_ids: Vec<i64> = Vec::new();
        let mut active_mod_ids: Vec<i64> = Vec::new();
        for &iid in &subtree_ids {
            if Some(iid) != escape_frigate_id {
                if let Some(it) = snap.items.get(&iid) {
                    if ctx
                        .sde
                        .types
                        .get(&it.type_id)
                        .is_some_and(|t| t.category_id == cat_ids::SHIP)
                    {
                        nested_ship_ids.push(iid);
                    }
                    if it.location_id == req.victim_ship_id
                        && snap.module_active_states.contains(&iid)
                    {
                        active_mod_ids.push(iid);
                    }
                }
            }
            snap.module_active_charges.remove(&iid);
            snap.transient_item_attributes.remove(&iid);
        }
        active_mod_ids.sort_unstable();
        for mid in &active_mod_ids {
            snap.module_active_states.remove(mid);
        }
        snap.transient_item_attributes.remove(&req.victim_ship_id);

        let wreck_id = snap.alloc_entity_id();
        // Space objects (both ship wrecks and pod corpses) always use `InventoryFlag::None`.
        snap.items.insert(
            wreck_id,
            InventoryItemRecord {
                item_id: wreck_id,
                type_id: plan.wreck_type_id,
                owner_id: plan.wreck_owner_id,
                location_id: i64::from(req.sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.item_positions
            .insert(wreck_id, [req.victim_pos.x, req.victim_pos.y, req.victim_pos.z]);
        crate::services::combat_crimewatch::combat_wrecks_killmails::register_container_lifetime_in_snap(
            snap,
            crate::services::combat_crimewatch::combat_wrecks_killmails::ContainerLifetimeRegistration {
                item_id: wreck_id,
                solar_system_id: req.sys_id,
                type_id: plan.wreck_type_id,
                owner_id: plan.wreck_owner_id,
                created_unix: plan.now_unix,
                lifetime_secs: plan.wreck_lifetime_secs,
                is_abandoned: plan.is_criminal,
                is_npc_wreck: false,
            },
        );

        // Process ALL remaining ship-located items regardless of inventory flag so custom holds
        // or flags above 185 are never left orphaned pointing at the deleted ship hull.
        let loot_out = resolve_destroyed_ship_contents_in_snap(
            snap,
            &ctx.sde,
            req.victim_ship_id,
            wreck_id,
            plan.victim_corp_owner_id,
            escape_frigate_id,
            plan.is_pod,
            plan.drop_threshold,
            |_| true,
            |iid| deterministic_loot_roll(plan.loot_rng_seed, iid),
        );
        let dropped = loot_out.dropped_ids;
        let destroyed = loot_out.destroyed_ids;
        let mut dropped_km = loot_out.dropped_km;
        let mut destroyed_km = loot_out.destroyed_km;
        let mut items_isk = loot_out.items_isk;
        if let Some(esc_id) = escape_frigate_id {
            if let Some(esc_item) = snap.items.get(&esc_id) {
                dropped_km.push(eve_db::KillmailItemEntry {
                    type_id: esc_item.type_id,
                    flag: esc_item.flag as u16,
                    qty_dropped: 0,
                    qty_destroyed: 0,
                    singleton: true,
                });
            }
        }
        if plan.is_pod && victim_piloting_ship {
            let char_booster_items: Vec<i64> = snap
                .items
                .ids_in_location_with_flag(plan.victim_char_id, InventoryFlag::Booster)
                .collect();
            for bid in char_booster_items {
                snap.items.remove(&bid);
            }
            let mut imp_tids: Vec<u32> = snap
                .active_implants
                .remove(&plan.victim_char_id)
                .unwrap_or_default();
            let char_imp_items: Vec<(i64, u32)> = snap
                .items
                .items_in_location_with_flag(plan.victim_char_id, InventoryFlag::Implant)
                .map(|i| (i.item_id, i.type_id))
                .collect();
            for (iid, tid) in char_imp_items {
                snap.items.remove(&iid);
                if !imp_tids.contains(&tid) {
                    imp_tids.push(tid);
                }
            }
            for imp_tid in imp_tids {
                let imp_isk = ctx
                    .sde
                    .types
                    .get(&imp_tid)
                    .map(|t| t.base_price)
                    .filter(|&p| p > 0.0)
                    .unwrap_or(FALLBACK_POD_BASE_ISK);
                items_isk += imp_isk;
                destroyed_km.push(eve_db::KillmailItemEntry {
                    type_id: imp_tid,
                    flag: InventoryFlag::Implant as u16,
                    qty_dropped: 0,
                    qty_destroyed: 1,
                    singleton: true,
                });
            }
        }

        snap.items.remove(&req.victim_ship_id);
        snap.transient_items.remove(&req.victim_ship_id);
        snap.item_positions.remove(&req.victim_ship_id);
        snap.insurance_contracts.remove(&req.victim_ship_id);
        snap.sp6_lifecycle.space_object_meta.remove(&req.victim_ship_id);
        snap.sp6_lifecycle.ship_combat_hp.remove(&req.victim_ship_id);
        snap.sp6_lifecycle.self_destructs.remove(&req.victim_ship_id);
        let _ = crate::services::combat_crimewatch::bump_self_destruct_generation_in_snap(
            snap,
            req.victim_ship_id,
        );

        let (cap_id, respawn_outcome) = if !plan.is_pod && victim_piloting_ship {
            if snap.characters.contains_key(&plan.victim_char_id) {
                let cid = if let Some(esc_id) = escape_frigate_id {
                    if let Some(esc_item) = snap.items.get_mut(&esc_id) {
                        esc_item.location_id = i64::from(req.sys_id);
                        esc_item.flag = InventoryFlag::None;
                        esc_item.owner_id = plan.victim_char_id;
                        esc_item.version += 1;
                    }
                    snap.item_positions
                        .insert(esc_id, [req.victim_pos.x, req.victim_pos.y, req.victim_pos.z]);
                    crate::router::apply_character_transition_in_snap(
                        snap,
                        &ctx.sde,
                        plan.victim_char_id,
                        crate::router::TransitionLocation::KeepCurrent,
                        Some(esc_id),
                        false,
                        false,
                    )
                    .map_err(|e| {
                        DeathTxErr::User(format!(
                            "Failed to transition character {} into escape frigate {esc_id}: {e}",
                            plan.victim_char_id
                        ))
                    })?;
                    esc_id
                } else {
                    let cid = snap.alloc_entity_id();
                    snap.items.insert(
                        cid,
                        InventoryItemRecord {
                            item_id: cid,
                            type_id: type_ids::CAPSULE,
                            owner_id: plan.victim_char_id,
                            location_id: i64::from(req.sys_id),
                            flag: InventoryFlag::None,
                            quantity: 1,
                            singleton: true,
                            version: 1,
                            dynamic_attributes: HashMap::new(),
                            source_mutaplasmid_id: None,
                            insured_payout_isk: 0.0,
                            is_blueprint_copy: false,
                            blueprint_runs_remaining: None,
                        },
                    );
                    snap.item_positions
                        .insert(cid, [req.victim_pos.x, req.victim_pos.y, req.victim_pos.z]);
                    crate::router::apply_character_transition_in_snap(
                        snap,
                        &ctx.sde,
                        plan.victim_char_id,
                        crate::router::TransitionLocation::KeepCurrent,
                        Some(cid),
                        false,
                        false,
                    )
                    .map_err(|e| {
                        DeathTxErr::User(format!(
                            "Failed to transition character {} into ejected capsule {cid}: {e}",
                            plan.victim_char_id
                        ))
                    })?;
                    cid
                };
                let esc_tid = snap
                    .items
                    .get(&cid)
                    .map(|i| i.type_id)
                    .unwrap_or(type_ids::CAPSULE);
                if let Some(disc) = snap
                    .sp6_lifecycle
                    .disconnected_ships
                    .get_mut(&plan.victim_char_id)
                {
                    if disc.ship_id == req.victim_ship_id {
                        disc.ship_id = cid;
                        disc.ship_type_id = esc_tid;
                        disc.emergency_warp_dest = None;
                    }
                }
                (Some(cid), None)
            } else {
                // Orphaned disconnected non-pod ship without a surviving character row: skip
                // escape/pod ejection and clear stale disconnected tracking so hull destruction
                // still commits atomically.
                tracing::warn!(
                    victim_char_id = plan.victim_char_id,
                    ship_id = req.victim_ship_id,
                    "Non-pod ship death for missing character record; skipping capsule ejection"
                );
                snap.sp6_lifecycle
                    .disconnected_ships
                    .remove(&plan.victim_char_id);
                (None, None)
            }
        } else if plan.is_pod && victim_piloting_ship {
            if let Some(home_id) = snap
                .characters
                .get(&plan.victim_char_id)
                .map(|c| c.home_station_id)
            {
                if is_structure_id(home_id)
                    && crate::services::station_structure::structure_lifecycle::validate_home_station_structure(
                        ctx,
                        snap,
                        plan.victim_char_id,
                        home_id,
                    )
                    .is_err()
                {
                    if let Some(ch) = snap.characters.get_mut(&plan.victim_char_id) {
                        ch.home_station_id = 0;
                    }
                }
            }
            let cleared_zarzakh_gate = snap
                .zarzakh_gate_locks
                .remove(&plan.victim_char_id)
                .map(|(gid, _)| gid);
            snap.sp6_lifecycle
                .disconnected_ships
                .remove(&plan.victim_char_id);
            if snap.characters.contains_key(&plan.victim_char_id) {
                let (respawned_char, _respawn_capsule) =
                    eve_db::characters::respawn_character_at_home_station_in_snap(
                        snap,
                        plan.victim_char_id,
                        req.victim_ship_id,
                        &ctx.sde,
                    )
                    .map_err(|e| {
                        format!(
                            "Failed to respawn character {} at home station: {e}",
                            plan.victim_char_id
                        )
                    })?;
                (
                    None,
                    Some(PodRespawnOutcome {
                        solar_system_id: respawned_char.solar_system_id,
                        dock_id: respawned_char.station_id.or(respawned_char.structure_id),
                        cleared_zarzakh_gate,
                    }),
                )
            } else {
                // Orphaned disconnected pod without a surviving character row: still allow
                // pod cleanup to commit so no 0-HP pod stays in space.
                tracing::warn!(
                    victim_char_id = plan.victim_char_id,
                    pod_id = req.victim_ship_id,
                    "Pod death for missing character record; skipping clone respawn"
                );
                (None, None)
            }
        } else {
            (None, None)
        };

        let ins_notify = if ins_settlement.payout_isk > 0.0 {
            Some((
                ins_settlement.is_corp,
                ins_settlement.credited_owner_id,
                ins_settlement.balance_after_isk,
                ins_settlement.mail_id,
                ins_settlement.mail_subject,
            ))
        } else {
            None
        };

        // Bounty claim, security-status penalty, kill right, and detailed killmail commit
        // atomically alongside hull removal and wreck creation.
        let mut bounty_claimed_isk = 0.0;
        let mut sec_status_updated = None;
        let mut kill_right_created = None;
        if !req.is_self_destruct
            && req.attacker_char_id > 0
            && plan.victim_char_id > 0
            && req.attacker_char_id != plan.victim_char_id
        {
            bounty_claimed_isk =
                crate::services::combat_crimewatch::claim_player_bounty_on_kill_in_snap(
                    snap,
                    &ctx.sde,
                    req.attacker_char_id,
                    plan.victim_char_id,
                    plan.victim_ship_type_id,
                )
                .0;
            if req.attacker_char_id != CONCORD_OWNER_CORP_ID && plan.sys_sec > 0.0 {
                let is_legal = plan.vic_cw_suspect_or_criminal
                    || crate::services::combat_crimewatch::is_legal_war_or_suspect_target(
                        snap,
                        req.attacker_char_id,
                        plan.victim_char_id,
                        plan.now_unix,
                    )
                    || crate::services::combat_crimewatch::has_limited_engagement_in_snap(
                        snap,
                        plan.victim_char_id,
                        req.attacker_char_id,
                        plan.now_unix,
                    );
                if !is_legal && !(plan.is_pod && plan.corr_stage5) {
                    if plan.is_new_pvp_aggression {
                        let old_sec = snap
                            .characters
                            .get(&req.attacker_char_id)
                            .map(|c| c.security_status)
                            .unwrap_or(0.0);
                        let target_sec = snap
                            .characters
                            .get(&plan.victim_char_id)
                            .map(|c| c.security_status)
                            .unwrap_or(0.0);
                        let loss = crate::combat::crimewatch::compute_sec_status_loss(
                            old_sec,
                            target_sec,
                            plan.is_pod,
                            plan.sys_sec,
                        );
                        let new_sec = (old_sec - loss).clamp(-10.0, 10.0);
                        crate::services::combat_crimewatch::record_sec_status_change_in_snap(
                            snap,
                            req.attacker_char_id,
                            crate::services::combat_crimewatch::SecStatusTransaction {
                                timestamp_unix: plan.now_unix,
                                old_sec,
                                new_sec,
                                delta: new_sec - old_sec,
                                reason: if plan.is_pod {
                                    "Illegal Capsule Aggression".into()
                                } else {
                                    "Illegal Ship Aggression".into()
                                },
                                solar_system_id: req.sys_id,
                                event_type_id:
                                    crate::services::combat_crimewatch::crimewatch_timers::EVENT_SEC_STATUS_ILLEGAL_AGGRESSION,
                                other_owner_id: Some(plan.victim_char_id),
                                other_type_id: None,
                            },
                        );
                        sec_status_updated = Some(new_sec);
                    }
                    if plan.sys_sec >= 0.45 || plan.is_pod {
                        let has_kr = snap.kill_rights.values().any(|kr| {
                            kr.owner_id == plan.victim_char_id
                                && kr.target_id == req.attacker_char_id
                                && !kr.is_active_suspect
                                && snap
                                    .combat_crimewatch_state
                                    .kill_right_expires_unix
                                    .get(&kr.kill_right_id)
                                    .is_some_and(|&exp| exp > plan.now_unix)
                        });
                        if !has_kr {
                            let kr_id = snap.alloc_entity_id();
                            let expires_unix = plan
                                .now_unix
                                .saturating_add(KILL_RIGHT_DURATION_SECS);
                            crate::services::combat_crimewatch::create_kill_right_in_snap(
                                snap,
                                kr_id,
                                plan.victim_char_id,
                                req.attacker_char_id,
                                0.0,
                                expires_unix,
                            );
                            let expiry_ft = plan
                                .now_filetime
                                .saturating_add_secs(KILL_RIGHT_DURATION_SECS as i64);
                            kill_right_created = Some((kr_id, expiry_ft));
                        }
                    }
                }
            }
        }

        let total_val = plan.hull_base_isk + items_isk;
        let (vic_c, vic_a) = if let Some(corp_id) = plan.victim_corp_owner_id {
            (corp_id, snap.alliances.alliance_of_corp(corp_id))
        } else {
            snap.characters
                .get(&plan.victim_char_id)
                .map(|c| {
                    (
                        c.corporation_id,
                        snap.alliances.alliance_of_corp(c.corporation_id),
                    )
                })
                .unwrap_or((DEFAULT_NPC_CORP_ID, None))
        };
        let (att_c, att_a, att_stid, att_sec) = snap
            .characters
            .get(&req.attacker_char_id)
            .map(|c| {
                let st = snap
                    .items
                    .get(&c.active_ship_id)
                    .map(|i| i.type_id)
                    .unwrap_or(0);
                (
                    c.corporation_id,
                    snap.alliances.alliance_of_corp(c.corporation_id),
                    st,
                    c.security_status,
                )
            })
            .unwrap_or_else(|| {
                let c = if req.attacker_char_id == CONCORD_OWNER_CORP_ID {
                    CONCORD_OWNER_CORP_ID
                } else if snap.corporations.contains_key(&req.attacker_char_id) {
                    req.attacker_char_id
                } else {
                    0
                };
                let a = if c > 0 {
                    snap.alliances.alliance_of_corp(c)
                } else {
                    None
                };
                (c, a, 0, 0.0)
            });

        let kid = snap.alloc_entity_id();
        snap.record_killmail(
            KillmailRecord {
                kill_id: kid,
                victim_character_id: plan.victim_char_id,
                attacker_character_id: req.attacker_char_id,
                solar_system_id: req.sys_id,
                ship_type_id: plan.victim_ship_type_id,
                total_value_isk: total_val,
                victim_corp_id: vic_c,
                victim_alliance_id: vic_a,
                ..Default::default()
            },
            plan.now_unix,
        );

        let assist_keys: &[i64] = if plan.victim_char_id > 0 {
            &[req.victim_ship_id, plan.victim_char_id]
        } else {
            &[req.victim_ship_id]
        };
        let mut raw_assists = Vec::new();
        {
            let cw = snap.combat_crimewatch_state.as_inner_mut();
            for &key in assist_keys {
                if let Some(list) = cw.aggression_assist_log.remove(&key) {
                    raw_assists.extend(list);
                }
            }
        }
        let mut km_attackers: Vec<eve_db::KillmailAttackerEntry> = Vec::new();
        for a in raw_assists {
            if plan.now_unix.saturating_sub(a.last_action_unix)
                <= crate::services::combat_crimewatch::KILLMAIL_ASSIST_WINDOW_SECS
                && !km_attackers
                    .iter()
                    .any(|x| x.character_id == a.attacker_char_id)
            {
                let a_sec = snap
                    .characters
                    .get(&a.attacker_char_id)
                    .map(|c| c.security_status)
                    .unwrap_or(0.0);
                km_attackers.push(eve_db::KillmailAttackerEntry {
                    character_id: a.attacker_char_id,
                    corporation_id: a.corporation_id,
                    alliance_id: a.alliance_id,
                    ship_type_id: a.ship_type_id,
                    weapon_type_id: a.weapon_type_id,
                    damage_done: a.damage_done,
                    final_blow: a.attacker_char_id == req.attacker_char_id,
                    security_status: a_sec,
                });
            }
        }
        if !km_attackers
            .iter()
            .any(|a| a.character_id == req.attacker_char_id)
        {
            km_attackers.push(eve_db::KillmailAttackerEntry {
                character_id: req.attacker_char_id,
                corporation_id: att_c,
                alliance_id: att_a,
                ship_type_id: att_stid,
                weapon_type_id: 0,
                damage_done: 0.0,
                final_blow: true,
                security_status: att_sec,
            });
        }
        let assist_dmg: f64 = km_attackers.iter().map(|a| a.damage_done).sum();
        snap.combat_crimewatch_state
            .as_inner_mut()
            .detailed_killmails
            .insert(
                kid,
                eve_db::DetailedKillmail {
                    kill_id: kid,
                    kill_time_unix: plan.now_unix,
                    solar_system_id: req.sys_id,
                    victim_character_id: plan.victim_char_id,
                    victim_corporation_id: vic_c,
                    victim_alliance_id: vic_a,
                    victim_ship_type_id: plan.victim_ship_type_id,
                    victim_damage_taken: assist_dmg,
                    victim_position: [req.victim_pos.x, req.victim_pos.y, req.victim_pos.z],
                    attackers: km_attackers,
                    dropped_items: dropped_km,
                    destroyed_items: destroyed_km,
                    total_value_isk: total_val,
                    killmail_hash: plan.km_hash.clone(),
                },
            );

        let cleanup_capture = DestroyedShipCleanupCapture { active_mod_ids };

        #[cfg(test)]
        if let Some(fault) = take_post_insurance_tx_fault() {
            match fault {
                PostInsuranceTxFault::Err => {
                    return Err(DeathTxErr::User(
                        "injected post-insurance death tx failure".into(),
                    ));
                }
                PostInsuranceTxFault::Panic => {
                    panic!("injected post-insurance death tx panic");
                }
            }
        }
        snap.combat_crimewatch_state
            .record_destroyed_item_id(req.victim_ship_id);
        wtx.effects.on_commit(|_| {});
        Ok::<_, DeathTxErr>(DeathTxOutcome::Committed(CommittedDeath {
            wreck_item_id: wreck_id,
            dropped_ids: dropped,
            destroyed_ids: destroyed,
            total_value_isk: total_val,
            victim_damage_taken: assist_dmg,
            ejected_cap_id: cap_id,
            killmail_id: kid,
            vic_all: vic_a,
            calculated_insurance_payout: ins_settlement.payout_isk,
            ins_notify,
            bounty_claimed_isk,
            sec_status_updated,
            kill_right_created,
            victim_piloting_ship,
            nested_ship_ids,
            respawn_outcome,
            cleanup_capture,
        }))
    });

    match tx_outcome {
        Ok(DeathTxOutcome::Committed(committed)) => Ok(Some(committed)),
        Ok(DeathTxOutcome::OrphanedPruned) => Ok(None),
        Err(DeathTxErr::CancelledNoDestruct) => Ok(None),
        Err(DeathTxErr::User(msg)) => Err(msg),
        Err(DeathTxErr::Tx(tx)) => Err(format!("death transaction failed: {tx:?}")),
    }
}

fn apply_ship_death_to_ballpark(
    ctx: &ServerContext,
    plan: &DeathPlan,
    committed: &CommittedDeath,
) -> HashSet<i64> {
    let req = plan.req;
    {
        let mut fittings = ctx
            .ship_fittings
            .write()
            .unwrap_or_else(|e| e.into_inner());
        fittings.remove(&req.victim_ship_id);
        for nsid in &committed.nested_ship_ids {
            if Some(*nsid) != committed.ejected_cap_id {
                fittings.remove(nsid);
            }
        }
    }
    if plan.victim_char_id > 0 {
        let _ = crate::services::notify_emitters_space_dungeons::flush_ship_all_ewar_sync(
            ctx,
            plan.victim_char_id,
            Some(req.sys_id),
            req.victim_ship_id,
        );
    }
    crate::services::notify_emitters_fleet_combat::clear_destroyed_target_tag(
        ctx,
        req.victim_ship_id,
    );
    if plan.victim_char_id > 0 {
        crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
            ctx,
            plan.victim_char_id,
            req.victim_ship_id,
            req.sys_id,
        );
    }
    crate::services::inventory_fitting::fitting_cyno_portal::on_cyno_ship_destroyed(
        ctx,
        req.victim_ship_id,
    );
    crate::services::doomsday_aoe_ops::cancel_aoe_superweapon_cycles_for_ship(
        ctx,
        req.victim_ship_id,
    );

    // Commit ballpark state BEFORE emitting notifications (`ctx.notify` wakes `macho_listener`).
    crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(
        &ctx.db,
        &[req.victim_ship_id],
    );
    crate::services::notify_emitters_seasons_tactical::on_deployable_deactivated(
        ctx,
        None,
        req.victim_ship_id,
    );
    let (wreck_grp, wreck_cat) = if plan.is_pod {
        ctx.sde
            .types
            .get(&CAPSULE_CORPSE_TYPE_ID)
            .map(|t| (t.group_id, t.category_id))
            .unwrap_or((CORPSE_DEFAULT_GROUP_ID, cat_ids::CELESTIAL))
    } else {
        (WRECK_GROUP_ID, cat_ids::CELESTIAL)
    };
    let Some(sys_handle) = ctx.systems.get_handle(req.sys_id) else {
        return HashSet::new();
    };
    apply_ballpark_death_ops_with_handle(ctx, &sys_handle, plan, committed, wreck_grp, wreck_cat)
}

fn apply_ballpark_death_ops_with_handle(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    plan: &DeathPlan,
    committed: &CommittedDeath,
    wreck_grp: u32,
    wreck_cat: u32,
) -> HashSet<i64> {
    let req = plan.req;
    let ids: HashSet<i64> = sys_handle
        .active_cycle_module_ids_for_ship(req.victim_ship_id)
        .into_iter()
        .collect();
    sys_handle.try_remove_destroyed_ball(req.victim_ship_id);

    let wreck_ball = Ball {
        id: committed.wreck_item_id,
        type_id: plan.wreck_type_id,
        position: req.victim_pos,
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: if plan.is_pod { 80.0 } else { 10_000.0 },
        radius: if plan.is_pod { 5.0 } else { 50.0 },
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let wreck_cs = eve_destiny::CombatState {
        shield_hp: 0.0,
        max_shield_hp: 0.0,
        armor_hp: 0.0,
        max_armor_hp: 0.0,
        structure_hp: 500.0,
        max_structure_hp: 500.0,
        ..eve_destiny::CombatState::default()
    };
    let wreck_slim = SlimItemMeta {
        group_id: wreck_grp,
        category_id: wreck_cat,
        owner_id: plan.wreck_owner_id,
        char_id: None,
        corp_id: plan.victim_corp_owner_id.unwrap_or(-1),
        alliance_id: if plan.victim_corp_owner_id.is_some() {
            committed.vic_all.unwrap_or(-1)
        } else {
            -1
        },
        security_status: 0.0,
        is_cloaked: false,
        name: ctx
            .sde
            .types
            .get(&plan.wreck_type_id)
            .map(|t| t.name.clone()),
        ..Default::default()
    };
    sys_handle.try_spawn_ball_with_meta(wreck_ball.clone(), wreck_cs.clone(), wreck_slim.clone());

    let pod_spawn_payload = committed.ejected_cap_id.map(|cid| {
        let esc_type_id = ctx
            .db
            .with_snapshot(|s| s.items.get(&cid).map(|i| i.type_id))
            .unwrap_or(type_ids::CAPSULE);
        let esc_sde = ctx.sde.types.get(&esc_type_id);
        let esc_slim = ctx.build_ship_slim_meta(plan.victim_char_id, esc_type_id);
        let pod_ball = Ball {
            id: cid,
            type_id: esc_type_id,
            position: req.victim_pos,
            velocity: DVec3::ZERO,
            max_velocity: esc_sde
                .and_then(|t| t.default_attributes.get(&MAX_VELOCITY).copied())
                .unwrap_or(335.0),
            inertia: esc_sde
                .and_then(|t| t.default_attributes.get(&AGILITY).copied())
                .unwrap_or(0.25),
            mass: esc_sde.map(|t| t.mass.max(1_000.0)).unwrap_or(16_000.0),
            radius: esc_sde.map(|t| t.radius.max(15.0)).unwrap_or(15.0),
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        };
        let pod_cs = ctx.build_ship_combat_state(plan.victim_char_id, cid, esc_type_id);
        sys_handle.try_spawn_ball_with_meta(pod_ball.clone(), pod_cs.clone(), esc_slim.clone());
        let handoff_ok = sys_handle.try_handoff_in_space_observer(
            req.victim_ship_id,
            cid,
            &[committed.wreck_item_id, cid],
        );
        (cid, pod_ball, pod_cs, esc_slim, handoff_ok)
    });

    // Verify ballpark view after fire-or-sync commands; queue retries if actor mailbox was
    // congested, closed, or deferred due to caller locks.
    let post_view = sys_handle.view();
    if post_view.balls.contains_key(&req.victim_ship_id) {
        tracing::warn!(
            sys_id = req.sys_id,
            ship_id = req.victim_ship_id,
            "Destroyed ship ball still in ballpark view after removal; queueing tick reconciliation"
        );
        enqueue_pending_death_ball_op(
            ctx,
            req.sys_id,
            PendingDeathBallOp::RemoveDestroyedBall {
                ball_id: req.victim_ship_id,
            },
        );
    }
    if !post_view.balls.contains_key(&committed.wreck_item_id) {
        tracing::warn!(
            sys_id = req.sys_id,
            wreck_id = committed.wreck_item_id,
            "Wreck ball missing from ballpark view after death spawn; queueing tick reconciliation"
        );
        enqueue_pending_death_ball_op(
            ctx,
            req.sys_id,
            PendingDeathBallOp::SpawnBall {
                ball: wreck_ball,
                combat_state: wreck_cs,
                slim_meta: wreck_slim,
            },
        );
    }
    if let Some((cid, pod_ball, pod_cs, pod_slim, handoff_ok)) = pod_spawn_payload {
        if !post_view.balls.contains_key(&cid) {
            tracing::warn!(
                sys_id = req.sys_id,
                capsule_id = cid,
                "Ejected pod/escape ball missing from ballpark view; queueing tick reconciliation"
            );
            enqueue_pending_death_ball_op(
                ctx,
                req.sys_id,
                PendingDeathBallOp::SpawnBall {
                    ball: pod_ball,
                    combat_state: pod_cs,
                    slim_meta: pod_slim,
                },
            );
        }
        // Queue `HandoffObserver` whenever the synchronous handoff did not complete, even if
        // combat damage already removed `victim_ship_id` from `ballpark.balls` beforehand.
        if !handoff_ok {
            enqueue_pending_death_ball_op(
                ctx,
                req.sys_id,
                PendingDeathBallOp::HandoffObserver {
                    old_ball_id: req.victim_ship_id,
                    new_ball_id: cid,
                    added_ball_ids: vec![committed.wreck_item_id, cid],
                },
            );
        }
    }
    ids
}

fn notify_ship_death(
    ctx: &ServerContext,
    plan: &DeathPlan,
    committed: &CommittedDeath,
    cycled_mod_ids: &HashSet<i64>,
) {
    let req = plan.req;
    if let Some((is_corp, owner_id, _bal_wire, Some(mid), subject)) = &committed.ins_notify {
        let mail_recipient_id = if !*is_corp && *owner_id > 0 {
            *owner_id
        } else {
            plan.victim_char_id
        };
        if mail_recipient_id > 0 {
            let recipients = [mail_recipient_id];
            let sent = crate::services::notify_emitters_channel_events::SentMail {
                message_id: *mid,
                sender_id: PEND_INSURANCE_CORP_ID,
                to_character_ids: &recipients,
                to_list_id: None,
                to_corp_or_alliance_id: None,
                title: subject,
                status_mask: crate::services::notify_emitters_channel_events::MAIL_STATUS_AUTOMATED,
            };
            crate::services::notify_emitters_channel_events::emit_mail_sent(ctx, &sent, &recipients);
        }
    }
    if committed.bounty_claimed_isk > 0.0 {
        let now_ft = ctx.now_blueos_filetime_ticks();
        ctx.emit_typed(
            NotificationTarget::Character(req.attacker_char_id),
            crate::router::notify_registry::OnBountyAddedToPayout {
                data_dict: eve_proto::PyRep::Dict(vec![
                    (
                        eve_proto::PyRep::String("amount".into()),
                        eve_proto::PyRep::Real(committed.bounty_claimed_isk),
                    ),
                    (
                        eve_proto::PyRep::String("payoutTime".into()),
                        eve_proto::PyRep::Integer(now_ft),
                    ),
                    (
                        eve_proto::PyRep::String("enemyTypeID".into()),
                        eve_proto::PyRep::Integer(i64::from(plan.victim_ship_type_id)),
                    ),
                    (
                        eve_proto::PyRep::String("isModified".into()),
                        eve_proto::PyRep::Bool(false),
                    ),
                ]),
            },
        );
    }
    if let Some(new_sec) = committed.sec_status_updated {
        ctx.emit_typed(
            NotificationTarget::Character(req.attacker_char_id),
            crate::router::notify_registry::OnSecurityStatusUpdate {
                new_security_status: new_sec,
            },
        );
    }
    if let Some((kr_id, expiry_ft)) = committed.kill_right_created {
        let kr_notif = crate::router::notify_registry::OnKillRightCreated {
            kill_right_id: kr_id,
            from_id: plan.victim_char_id,
            to_id: req.attacker_char_id,
            expiry_time: expiry_ft,
        };
        ctx.emit_typed(NotificationTarget::Character(plan.victim_char_id), kr_notif.clone());
        ctx.emit_typed(NotificationTarget::Character(req.attacker_char_id), kr_notif);
    }

    crate::services::notify_emitters_combat_ess_progression::emit_kill_notification(
        ctx,
        plan.victim_char_id,
    );
    crate::services::notify_emitters_combat_ess_progression::emit_kill_notification(
        ctx,
        req.attacker_char_id,
    );
    if !plan.is_pod {
        crate::services::notify_emitters_fleet_combat::emit_ship_death(ctx, plan.victim_char_id);
    }

    if let Some(respawn) = committed.respawn_outcome {
        let _ = crate::services::structure_control_ops::release_all_structure_control_for_character(
            ctx,
            None,
            plan.victim_char_id,
        );
        crate::services::notify_emitters_combat_ess_progression::emit_pod_death(
            ctx,
            plan.victim_char_id,
        );
        crate::services::notify_emitters_combat_ess_progression::emit_player_pod_death(
            ctx,
            plan.victim_char_id,
        );
        crate::services::notify_emitters_combat_ess_progression::emit_pod_killed(
            ctx,
            plan.victim_char_id,
            req.victim_ship_id,
        );
        if let Some(locked_gate_id) = respawn.cleared_zarzakh_gate {
            crate::services::quasar_sov_services::publish_stargate_lock_deactivated_notice(
                &ctx.quasar_gateway,
                plan.victim_char_id,
                ZARZAKH_SYSTEM_ID,
                locked_gate_id,
                plan.now_unix,
            );
        }
        crate::services::notify_emitters_combat_ess_progression::emit_player_pod_respawn(
            ctx,
            plan.victim_char_id,
        );
    }

    if let Some(cid) = committed.ejected_cap_id {
        ctx.invalidate_ship_fitting(cid);
    }

    for mid in &committed.cleanup_capture.active_mod_ids {
        crate::services::tactical_modules::remove_projected_remote_assistance(
            ctx,
            req.victim_ship_id,
            *mid,
        );
        if !cycled_mod_ids.contains(mid)
            && plan.victim_char_id > 0
            && committed.victim_piloting_ship
        {
            let _ = crate::services::notify_emitters_space_dungeons::flush_module_ewar_end(
                ctx,
                plan.victim_char_id,
                Some(req.sys_id),
                req.victim_ship_id,
                *mid,
            );
            ctx.notify_godma_ship_effect(
                NotificationTarget::Character(plan.victim_char_id),
                *mid,
                GODMA_EFFECT_ONLINE_SLOT,
                false,
                0,
                0,
            );
        }
    }

    if committed.victim_piloting_ship {
        let (new_sys_id, new_dock_id) = committed
            .respawn_outcome
            .map(|r| (r.solar_system_id, r.dock_id))
            .unwrap_or_else(|| {
                ctx.db
                    .with_snapshot(|s| {
                        s.characters
                            .get(&plan.victim_char_id)
                            .map(|c| (c.solar_system_id, c.station_id.or(c.structure_id)))
                    })
                    .unwrap_or((req.sys_id, None))
            });
        let death_reason = if plan.is_pod { "podding" } else { "ship_loss" };
        crate::services::space_destiny::record_session_change_timer(
            ctx,
            plan.victim_char_id,
            plan.now_unix,
            new_sys_id,
            0,
            death_reason,
        );
        ctx.invalidate_bound_objects_for_session_transition(
            ctx_victim_for_invalidation(plan.victim_char_id),
            new_sys_id,
            new_dock_id,
            death_reason,
        );

        if plan.is_pod {
            crate::services::map_service::record_solar_system_visit(
                ctx,
                plan.victim_char_id,
                new_sys_id,
            );
        }
    }

    if plan.victim_char_id > 0 {
        crate::services::pvp_filament_mgr::record_proving_grounds_combat_result_if_queued(
            ctx,
            req.attacker_char_id,
            plan.victim_char_id,
            req.sys_id,
            committed.victim_damage_taken,
        );
        let fw_net_isk = if plan.is_pod {
            0.0
        } else {
            (committed.total_value_isk - committed.calculated_insurance_payout).max(0.0)
        };
        crate::services::fw_gameplay::on_player_ship_destroyed_in_combat_detailed(
            ctx,
            req.sys_id,
            req.attacker_char_id,
            plan.victim_char_id,
            plan.victim_ship_type_id,
            fw_net_isk,
            committed.killmail_id,
        );
        if !plan.is_pod
            && req.attacker_char_id > 0
            && req.attacker_char_id != plan.victim_char_id
        {
            crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
                ctx,
                req.attacker_char_id,
                &["DestroyCapsuleerShips"],
                1,
                Some(i64::from(req.sys_id)),
            );
        }
    }
}

#[inline]
const fn ctx_victim_for_invalidation(victim_char_id: i64) -> i64 {
    victim_char_id
}

/// Resolves the victim character ID for a capsuleer ship or pod (`category_id == 6`)
/// from an active pilot, disconnected ship entry, or unpiloted character owner (`#835`).
/// Excludes MTO site balls (NPC-owned hulls tracked in `mto_site_balls`) and non-character owners.
pub(crate) fn resolve_capsuleer_ship_char_in_snap(
    snap: &eve_db::snapshot_ext::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    ball_id: i64,
) -> Option<i64> {
    // MTO site balls use a `category_id == 6` hull (`type_id == 24_690`) owned by
    // NPC faction `500_010` and tracked in `mto_site_balls`, not a capsuleer ship.
    if snap.sov_runtime.mto_site_balls.contains_key(&ball_id) {
        return None;
    }
    let item = snap.items.get(&ball_id)?;
    let is_ship = sde
        .types
        .get(&item.type_id)
        .is_some_and(|t| t.category_id == cat_ids::SHIP);
    if !is_ship {
        return None;
    }
    snap.characters
        .character_by_active_ship(ball_id)
        .map(|c| c.character_id)
        .or_else(|| {
            snap.sp6_lifecycle
                .disconnected_ships
                .values()
                .find(|d| d.ship_id == ball_id)
                .map(|d| d.char_id)
        })
        .or_else(|| {
            snap.characters
                .contains_key(&item.owner_id)
                .then_some(item.owner_id)
        })
}

/// Resolves the owning corporation ID for an unpiloted corporation-owned ship (`category_id == 6`),
/// returning `None` for MTO site balls, piloted/disconnected/character-owned ships, and NPC hulls.
pub(crate) fn resolve_corp_ship_owner_in_snap(
    snap: &eve_db::snapshot_ext::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    ball_id: i64,
) -> Option<i64> {
    if snap.sov_runtime.mto_site_balls.contains_key(&ball_id) {
        return None;
    }
    if resolve_capsuleer_ship_char_in_snap(snap, sde, ball_id).is_some() {
        return None;
    }
    let item = snap.items.get(&ball_id)?;
    let is_ship = sde
        .types
        .get(&item.type_id)
        .is_some_and(|t| t.category_id == cat_ids::SHIP);
    if !is_ship {
        return None;
    }
    snap.corporations
        .contains_key(&item.owner_id)
        .then_some(item.owner_id)
}

/// Canonical unified ball destruction router (`#918`, `#835`, `#858`).
///
/// Routes any ball reaching 0 structure HP — whether from a weapon/turret module cycle,
/// missile/smartbomb/bomb/doomsday impact, or NPC AI tick — through one entry point:
/// 1. Active player drones in space (`SystemActor` `active_drones_in_space`) -> cleaned up without ship death.
/// 2. Extended NPC entities (`rt.npc_entities`) -> cleaned up without player ship death.
/// 3. Capsuleer ships (`category_id == 6` in `snap.items`, piloted, disconnected, or unpiloted
///    character-owned) -> routed through `execute_death_pipeline_sync` (producing wreck, loot roll,
///    insurance payout, and killmail; only piloted/disconnected ships spawn a capsule or transition
///    the character).
/// 4. MTO site balls (`snap.sov_runtime.mto_site_balls`) -> completed via
///    `sov_gameplay::on_space_entity_destroyed` and removed from ballpark without ship death.
/// 5. Non-ship space objects (fighters, wrecks, jetcans, deployables, POCOs) -> cleaned up via
///    `cleanup_destroyed_non_ship_ball_sync`.
pub fn on_ball_destroyed_sync(
    ctx: &ServerContext,
    sys_id: u32,
    ball_id: i64,
    killer_id_opt: Option<i64>,
    fallback_pos: DVec3,
) -> Result<Option<DeathPipelineResult>, String> {
    if ctx.db.with_snapshot(|s| s.structures.contains_key(&ball_id)) {
        return Ok(None);
    }
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let pos = sys_handle_opt
        .as_ref()
        .and_then(|h| h.get_ball_position_sync(ball_id))
        .or_else(|| {
            ctx.db
                .with_snapshot(|s| s.item_positions.get(&ball_id).copied())
                .map(DVec3::from_array)
        })
        .unwrap_or(fallback_pos);

    // 1. Active player drone in space
    if let Some(ref sys_handle) = sys_handle_opt {
        if cleanup_destroyed_player_drone_sync(ctx, sys_handle, ball_id) {
            return Ok(None);
        }
    }

    // 2. Extended NPC entity (lock-free view fast-path avoids actor mutation on non-NPC deaths)
    let removed_ext_npc =
        if crate::services::combat_crimewatch::has_extended_npc(ctx, sys_id, ball_id) {
            crate::services::combat_crimewatch::remove_extended_npc(ctx, sys_id, ball_id)
        } else {
            None
        };
    if let Some(ext_npc) = removed_ext_npc {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state.record_destroyed_item_id(ball_id);
            snap.items.remove(&ball_id);
            snap.item_positions.remove(&ball_id);
            snap.sp6_lifecycle.space_object_meta.remove(&ball_id);
        });
        if let Some(ref sys_handle) = sys_handle_opt {
            sys_handle.try_remove_ball(ball_id);
        }
        if let Some(killer_id) = killer_id_opt {
            crate::services::agents_missions::agents_standings_arcs::apply_npc_kill_faction_standing_loss(
                ctx,
                sys_id,
                killer_id,
                ext_npc.type_id,
                (ext_npc.faction_id > 0).then_some(ext_npc.faction_id),
                None,
                ctx.now_unix(),
            );
        }
        return Ok(None);
    }

    // 3. Capsuleer or unpiloted corporation ship (`category_id == 6` in `snap.items`)
    let now_unix = ctx.now_unix();
    let (ship_victim_and_fb_opt, mto_entity_opt, mto_killer_opt, resolved_killer_opt) = ctx.db.with_snapshot(|snap| {
        let resolved_killer = killer_id_opt.map(|kid| {
            snap.characters
                .get(&kid)
                .map(|c| c.character_id)
                .or_else(|| {
                    snap.characters
                        .character_by_active_ship(kid)
                        .map(|c| c.character_id)
                })
                .unwrap_or(kid)
        });
        if snap.sov_runtime.mto_site_balls.contains_key(&ball_id) {
            let mto_type_id = snap.items.get(&ball_id).map(|it| it.type_id).unwrap_or(0);
            let mto_killer = resolved_killer.filter(|k| snap.characters.contains_key(k));
            return (None, Some(mto_type_id), mto_killer, resolved_killer);
        }
        let victim_opt = resolve_capsuleer_ship_char_in_snap(snap, &ctx.sde, ball_id)
            .or_else(|| resolve_corp_ship_owner_in_snap(snap, &ctx.sde, ball_id).map(|_| 0));
        if let Some(vic) = victim_opt {
            let assist_fb = latest_assist_aggressor_in_snap(snap, ball_id, vic, now_unix, false);
            return (Some((vic, resolved_killer, assist_fb)), None, None, resolved_killer);
        }
        (None, None, None, resolved_killer)
    });

    if let Some((victim_char_id, resolved_killer_opt, assist_fb_opt)) = ship_victim_and_fb_opt {
        let direct_player_killer = resolved_killer_opt.filter(|&k| {
            k >= MIN_PLAYER_CHARACTER_ID
                && !crate::services::combat_crimewatch::has_extended_npc(ctx, sys_id, k)
        });
        let final_blow_id = direct_player_killer
            .or(assist_fb_opt)
            .unwrap_or_else(|| resolved_killer_opt.unwrap_or(0));

        let death_res = execute_death_pipeline_sync(
            ctx,
            sys_id,
            victim_char_id,
            ball_id,
            final_blow_id,
            pos,
            0,
        )?;
        return Ok(Some(death_res));
    }

    // 4. MTO site ball (`snap.sov_runtime.mto_site_balls`): remove physical/inventory state BEFORE
    // calling `on_space_entity_destroyed` so `record_rat_kill_military_index` sees no remaining
    // `category_id == 6` player item and credits the kill.
    if let Some(mto_type_id) = mto_entity_opt {
        remove_destroyed_space_item_and_ball_sync(ctx, sys_handle_opt.as_ref(), ball_id);
        crate::services::sov_gameplay::on_space_entity_destroyed(
            ctx,
            sys_id,
            mto_killer_opt,
            ball_id,
            mto_type_id,
        );
        return Ok(None);
    }

    // 5. Non-ship space object (fighter, wreck, jetcan, deployable, POCO, or NPC structure)
    if crate::services::pve_dungeon_runtime_hooks::on_dungeon_structure_destroyed_with_optional_actor_sync(
        ctx,
        sys_handle_opt.as_ref(),
        sys_id,
        ball_id,
        resolved_killer_opt.unwrap_or(0),
    ) || crate::services::pve_dungeon_runtime_hooks::is_dungeon_object_ball(ctx, sys_id, ball_id)
      || crate::services::pve_dungeon_runtime_hooks::is_owned_destructible_dungeon_object(ctx, sys_id, ball_id)
    {
        return Ok(None);
    }
    let destroyed_npc_item_meta: Option<(u32, i64)> = if killer_id_opt.is_some() {
        ctx.db.with_snapshot(|snap| {
            snap.items.get(&ball_id).and_then(|it| {
                (it.location_id == i64::from(sys_id)
                    && ctx
                        .sde
                        .types
                        .get(&it.type_id)
                        .is_some_and(|t| t.category_id == cat_ids::ENTITY))
                .then_some((it.type_id, it.owner_id))
            })
        })
    } else {
        None
    };
    cleanup_destroyed_non_ship_ball_sync(ctx, sys_id, ball_id);
    if let (Some(killer_id), Some((npc_type_id, npc_owner_id))) =
        (killer_id_opt, destroyed_npc_item_meta)
    {
        crate::services::agents_missions::agents_standings_arcs::apply_npc_kill_faction_standing_loss(
            ctx,
            sys_id,
            killer_id,
            npc_type_id,
            None,
            Some(npc_owner_id),
            ctx.now_unix(),
        );
    }
    Ok(None)
}

/// Async counterpart of [`on_ball_destroyed_sync`] (`#918`, `#835`, `#858`).
pub async fn on_ball_destroyed(
    ctx: &ServerContext,
    sys_id: u32,
    ball_id: i64,
    killer_id_opt: Option<i64>,
    fallback_pos: DVec3,
) -> Result<Option<DeathPipelineResult>, String> {
    let pos = if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        sys_handle
            .get_ball_snapshot(ball_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position)
    } else {
        None
    }
    .unwrap_or(fallback_pos);
    let res = on_ball_destroyed_sync(ctx, sys_id, ball_id, killer_id_opt, pos);
    let _ = crate::services::pve_dungeon_runtime::flush_pending_dungeon_escalations(ctx).await;
    res
}

/// Synchronous cleanup of a destroyed non-ship ball (fighter, wreck, jetcan, deployable, POCO).
/// Cleans up a destroyed player drone from runtime combat state, inventory, and the
/// solar system `Ballpark`, and emits V24 destruction notifications (`OnItemChange`
/// tombstone, `OnDroneStateChange(0, 0, 0, ...)`, `OnDroneActivityChange(0, None)`,
/// and `OnDroneControlLost`) so the client removes the drone from `michelle.stateByDroneID`,
/// `DronesWindow`, and `TargetInBar` (`#1008`, `#1020`).
pub(crate) fn cleanup_destroyed_player_drone_sync(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    ball_id: i64,
) -> bool {
    let Some(d) = sys_handle.remove_active_drone_sync(ball_id).ok().flatten() else {
        return false;
    };
    let still_in_space = ctx.db.with_mut_snapshot(|snap| {
        if snap.items.get(&d.drone_item_id).is_some_and(|it| {
            it.location_id != i64::from(sys_handle.solar_system_id)
                || it.flag != eve_db::InventoryFlag::None
        }) {
            return false;
        }
        snap.combat_crimewatch_state
            .record_destroyed_item_id(d.ball_id);
        snap.combat_crimewatch_state
            .record_destroyed_item_id(d.drone_item_id);
        snap.items.remove(&d.drone_item_id);
        snap.item_positions.remove(&d.ball_id);
        snap.sp6_lifecycle.space_object_meta.remove(&d.ball_id);
        if d.drone_item_id != d.ball_id {
            snap.sp6_lifecycle.space_object_meta.remove(&d.drone_item_id);
        }
        true
    });
    if !still_in_space {
        // Scoop already committed this item to a bay/hangar; abort DB deletion, tombstoning, and control-lost alerts.
        return true;
    }
    let _ = sys_handle.clear_drone_runtime_sync(ball_id);
    sys_handle.try_remove_ball(ball_id);
    if d.owner_char_id > 0 {
        if let Some(scene) = BallparkScene::try_solar_system(sys_handle.solar_system_id) {
            ctx.emit_typed(
                NotificationTarget::Character(d.owner_char_id),
                OnDroneStateChange {
                    scene,
                    drone_id: d.drone_item_id,
                    owner_id: 0,
                    controller_id: 0,
                    activity_state: 0,
                    drone_type_id: d.type_id as i64,
                    controller_owner_id: 0,
                    target_id: None,
                },
            );
        }
        crate::services::notify_emitters_space_dungeons::emit_drone_activity_change(
            ctx,
            d.owner_char_id,
            d.drone_item_id,
            0,
            None,
        );
        ctx.emit_typed(
            NotificationTarget::Character(d.owner_char_id),
            OnDroneControlLost {
                drone_id: d.drone_item_id,
            },
        );
    }
    true
}

pub fn cleanup_destroyed_non_ship_ball_sync(ctx: &ServerContext, sys_id: u32, ball_id: i64) {
    let sys_handle_opt = ctx.systems.get_handle(sys_id);

    if let Some(ref sys_handle) = sys_handle_opt {
        if cleanup_destroyed_player_drone_sync(ctx, sys_handle, ball_id) {
            return;
        }

        let _ = ctx.systems.ensure_live_fighters_hydrated_sync(sys_id, sys_handle);
        if let Some(f) = sys_handle.cleanup_destroyed_fighter_sync(ball_id) {
            ctx.db.with_mut_snapshot(|snap| {
                snap.combat_crimewatch_state
                    .record_destroyed_item_id(f.ball_id);
                snap.combat_crimewatch_state
                    .record_destroyed_item_id(f.item_id);
                snap.items.remove(&f.item_id);
                snap.item_positions.remove(&f.ball_id);
                snap.sp6_lifecycle.space_object_meta.remove(&f.ball_id);
                snap.sp6_lifecycle.space_object_meta.remove(&f.item_id);
            });
            sys_handle.try_remove_ball(ball_id);
            ctx.systems.flush_system_fighter_checkpoint_sync(sys_id);
            return;
        }
    }

    let is_poco = ctx.db.with_snapshot(|snap| {
        snap.corp_customs_offices
            .values()
            .any(|v| v.iter().any(|o| o.office_id == ball_id))
    });
    if is_poco {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .record_destroyed_item_id(ball_id);
            for v in snap.corp_customs_offices.values_mut() {
                v.retain(|o| o.office_id != ball_id);
            }
            snap.items.remove(&ball_id);
            snap.item_positions.remove(&ball_id);
            snap.sp6_lifecycle.space_object_meta.remove(&ball_id);
        });
        if let Some(ref sys_handle) = sys_handle_opt {
            sys_handle.try_remove_ball(ball_id);
        }
        return;
    }

    let is_destroyable_space_item = ctx.db.with_snapshot(|snap| {
        snap.items.get(&ball_id).is_some_and(|it| {
            it.location_id == i64::from(sys_id)
                && resolve_capsuleer_ship_char_in_snap(snap, &ctx.sde, ball_id).is_none()
                && resolve_corp_ship_owner_in_snap(snap, &ctx.sde, ball_id).is_none()
        })
    });
    if is_destroyable_space_item {
        remove_destroyed_space_item_and_ball_sync(ctx, sys_handle_opt.as_ref(), ball_id);
    }
}

/// Recursively removes `root_ball_id` and any nested child items in `snap.items`, fails any
/// `InProgress` courier contracts referencing removed items, and clears space-object metadata
/// (`P2-3` shared between `combat_missiles_aoe` and `pve_dungeon_runtime_hooks`).
pub(crate) fn cleanup_destroyed_item_tree_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    root_ball_id: i64,
    require_root_item: bool,
    now_unix: u64,
) {
    snap.combat_crimewatch_state
        .record_destroyed_item_id(root_ball_id);
    snap.sp6_lifecycle.space_object_meta.remove(&root_ball_id);
    snap.sp6_lifecycle.ship_combat_hp.remove(&root_ball_id);

    let has_root = snap.items.contains_key(&root_ball_id);
    if require_root_item && !has_root {
        return;
    }

    let mut to_visit = vec![root_ball_id];
    let mut to_remove: Vec<i64> = if has_root { vec![root_ball_id] } else { Vec::new() };
    let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::from([root_ball_id]);
    while let Some(parent_id) = to_visit.pop() {
        let children: Vec<i64> = snap
            .items
            .ids_in_location(parent_id)
            .filter(|&cid| cid != parent_id)
            .collect();
        for cid in children {
            if seen.insert(cid) {
                to_remove.push(cid);
                to_visit.push(cid);
            }
        }
    }
    if to_remove.is_empty() {
        return;
    }
    let removed_set: std::collections::HashSet<i64> = to_remove.iter().copied().collect();
    let courier_cids: Vec<i64> = snap
        .contracts
        .values()
        .filter(|c| {
            c.contract_type == "Courier"
                && c.status == "InProgress"
                && c.item_ids.iter().any(|iid| removed_set.contains(iid))
        })
        .map(|c| c.contract_id)
        .collect();
    for cid in courier_cids {
        snap.fail_courier_contract(cid, now_unix);
    }
    for rid in to_remove {
        snap.remove_system_cleanup_item(rid);
        snap.sp6_lifecycle.space_object_meta.remove(&rid);
        snap.sp6_lifecycle.ship_combat_hp.remove(&rid);
    }
}

/// Removes a destroyed non-capsuleer space object (deployable, container, MTO site ball, or NPC hull)
/// from combat runtime tracking, inventory snapshot state (`items`, `item_positions`,
/// `space_object_meta`, `ship_combat_hp`, and direct child items), and the `Ballpark`.
fn remove_destroyed_space_item_and_ball_sync(
    ctx: &ServerContext,
    sys_handle: Option<&crate::system_actor::SystemHandle>,
    ball_id: i64,
) {
    crate::services::notify_emitters_fleet_combat::clear_destroyed_target_tag(
        ctx,
        ball_id,
    );
    crate::services::notify_emitters_seasons_tactical::on_deployable_deactivated(
        ctx,
        None,
        ball_id,
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .as_inner_mut()
            .container_lifetimes
            .remove(&ball_id);
        snap.combat_crimewatch_state
            .record_destroyed_item_id(ball_id);
        let child_ids: Vec<i64> = snap.items.ids_in_location(ball_id).collect();
        for cid in child_ids {
            snap.items.remove(&cid);
            snap.item_positions.remove(&cid);
            snap.sp6_lifecycle.space_object_meta.remove(&cid);
            snap.sp6_lifecycle.ship_combat_hp.remove(&cid);
        }
        snap.items.remove(&ball_id);
        snap.item_positions.remove(&ball_id);
        snap.sp6_lifecycle.space_object_meta.remove(&ball_id);
        snap.sp6_lifecycle.ship_combat_hp.remove(&ball_id);
    });
    if let Some(sys_handle) = sys_handle {
        sys_handle.try_remove_ball(ball_id);
    }
}

/// Executes the full EVE death pipeline when a ship's structure HP reaches 0:
/// 1. SDE wreck type resolution (`ctx.sde.wrecks` or fallback 26557).
/// 2. 50% loot drop / destroyed roll for all fitted and cargo items.
/// 3. Capsule/pod ejection with session ship update (or clone respawn if pod was destroyed).
/// 4. Insurance payout calculation and wallet balance crediting.
/// 5. Killmail generation and persistence.
/// 6. Physical wreck and capsule ball spawning in the solar system Ballpark.
pub async fn execute_death_pipeline(
    ctx: &ServerContext,
    sys_id: u32,
    victim_char_id: i64,
    victim_ship_id: i64,
    attacker_char_id: i64,
    victim_pos: DVec3,
    rng_seed: u64,
) -> Result<DeathPipelineResult, String> {
    execute_death_pipeline_sync(
        ctx,
        sys_id,
        victim_char_id,
        victim_ship_id,
        attacker_char_id,
        victim_pos,
        rng_seed,
    )
}

/// Triggers self-destruct for a ship or capsule in space, executing the canonical death pipeline
/// Finds the latest assist-log aggressor inside `KILLMAIL_ASSIST_WINDOW_SECS`, excluding `victim_char_id`.
fn latest_assist_aggressor_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    victim_char_id: i64,
    now_unix: u64,
    require_positive_attacker: bool,
) -> Option<i64> {
    let mut latest: Option<(u64, i64)> = None;
    let keys: &[i64] = if victim_char_id > 0 {
        &[ship_id, victim_char_id]
    } else {
        &[ship_id]
    };
    for &key in keys {
        if let Some(list) = snap.combat_crimewatch_state.aggression_assist_log.get(&key) {
            for e in list {
                if now_unix.saturating_sub(e.last_action_unix)
                    <= crate::services::combat_crimewatch::KILLMAIL_ASSIST_WINDOW_SECS
                    && (!require_positive_attacker || e.attacker_char_id > 0)
                    && e.attacker_char_id != victim_char_id
                    && latest.is_none_or(|(ts, _)| e.last_action_unix >= ts)
                {
                    latest = Some((e.last_action_unix, e.attacker_char_id));
                }
            }
        }
    }
    latest.map(|(_, cid)| cid)
}

#[derive(Debug, Clone, Copy)]
struct SelfDestructExecRequest {
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    pos: DVec3,
    rng_seed: u64,
    live_sd_guard: Option<LiveSelfDestructGuard>,
}

/// Captures pre-detonation hull type and online grid observers before executing `run`,
/// emitting V24 `SelfDestructImmediate` / `SelfDestructImmediateOther` notices only when detonation commits.
fn run_self_destruct_with_immediate_notices(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    run: impl FnOnce() -> Result<Option<DeathPipelineResult>, String>,
) -> Result<Option<DeathPipelineResult>, String> {
    let (ship_type_id, pre_detonate_observers) =
        crate::services::combat_crimewatch::combat_wrecks_killmails::collect_self_destruct_observer_context(
            ctx, ship_id, char_id,
        );
    let res = run()?;
    if res.is_some() {
        crate::services::combat_crimewatch::combat_wrecks_killmails::emit_self_destruct_immediate_notices(
            ctx,
            char_id,
            ship_type_id,
            &pre_detonate_observers,
        );
    }
    Ok(res)
}

/// Canonical unified self-destruct executor: all RPC, timer, and test entry points share one
/// semantics rule (`is_self_destruct = true`, positive recent assist aggressor attribution,
/// server RNG seeding when `rng_seed == 0`).
fn execute_unified_self_destruct_sync(
    ctx: &ServerContext,
    req: SelfDestructExecRequest,
    now_unix: u64,
) -> Result<Option<DeathPipelineResult>, String> {
    let final_blow_char_id = ctx
        .db
        .with_snapshot(|snap| {
            latest_assist_aggressor_in_snap(snap, req.ship_id, req.char_id, now_unix, true)
        })
        .unwrap_or(req.char_id);
    run_self_destruct_with_immediate_notices(ctx, req.char_id, req.ship_id, || {
        execute_death_pipeline_core(
            ctx,
            DeathExecutionRequest {
                sys_id: req.sys_id,
                victim_char_id: req.char_id,
                victim_ship_id: req.ship_id,
                attacker_char_id: final_blow_char_id,
                victim_pos: req.pos,
                rng_seed: req.rng_seed,
                is_self_destruct: true,
                live_sd_guard: req.live_sd_guard,
            },
        )
    })
}

pub async fn execute_self_destruct(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    pos: DVec3,
    rng_seed: u64,
) -> Result<DeathPipelineResult, String> {
    let now_unix = ctx.now_unix();
    execute_unified_self_destruct_sync(
        ctx,
        SelfDestructExecRequest {
            sys_id,
            char_id,
            ship_id,
            pos,
            rng_seed,
            live_sd_guard: None,
        },
        now_unix,
    )?
    .ok_or_else(|| "Self-destruct did not commit".to_string())
}

pub(crate) fn execute_self_destruct_guarded(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    pos: DVec3,
    rng_seed: u64,
    now_unix: u64,
    expected_generation: Option<u64>,
) -> Result<Option<DeathPipelineResult>, String> {
    execute_unified_self_destruct_sync(
        ctx,
        SelfDestructExecRequest {
            sys_id,
            char_id,
            ship_id,
            pos,
            rng_seed,
            live_sd_guard: Some(LiveSelfDestructGuard {
                sys_id,
                char_id,
                now_unix,
                expected_generation,
                require_active_countdown: true,
            }),
        },
        now_unix,
    )
}

/// Validates live ship ownership, active ship, undocked state, and system presence before
/// executing a scheduled self-destruct while crediting positive recent PvP aggressors (`#539`, `#1174`).
pub fn execute_live_self_destruct_sync(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    pos: DVec3,
    now_unix: u64,
) -> Result<Option<DeathPipelineResult>, String> {
    execute_guarded_self_destruct_sync(ctx, sys_id, char_id, ship_id, pos, now_unix, None, false)
}

/// Atomically verifies live ship in-space state, active countdown, and monotonic generation
/// inside the death commit transaction before executing scheduled self-destruct (`#1174`).
pub(crate) fn execute_guarded_self_destruct_sync(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    pos: DVec3,
    now_unix: u64,
    expected_generation: Option<u64>,
    require_active_countdown: bool,
) -> Result<Option<DeathPipelineResult>, String> {
    execute_unified_self_destruct_sync(
        ctx,
        SelfDestructExecRequest {
            sys_id,
            char_id,
            ship_id,
            pos,
            rng_seed: 0,
            live_sd_guard: Some(LiveSelfDestructGuard {
                sys_id,
                char_id,
                now_unix,
                expected_generation,
                require_active_countdown,
            }),
        },
        now_unix,
    )
}

/// Tracks 2-minute self-destruct countdown timers and cancellations (`feat:ships.self-destruct`).
#[derive(Debug, Default, Clone)]
pub struct SelfDestructManager {
    /// Active self-destruct sequences: `ship_id -> (character_id, system_id, detonation_unix)`
    pub active_timers: HashMap<i64, (i64, u32, u64)>,
}

impl SelfDestructManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Initiates a 2-minute (120s) self-destruct sequence on a ship.
    pub fn start_self_destruct(
        &mut self,
        ship_id: i64,
        char_id: i64,
        sys_id: u32,
        now_unix: u64,
    ) -> u64 {
        let detonation_time = now_unix.saturating_add(120);
        self.active_timers.insert(ship_id, (char_id, sys_id, detonation_time));
        detonation_time
    }

    /// Cancels an active self-destruct sequence (`AbortSelfDestruct`). Returns true if a timer was cancelled.
    pub fn abort_self_destruct(&mut self, ship_id: i64) -> bool {
        self.active_timers.remove(&ship_id).is_some()
    }

    /// Returns true if the ship is currently counting down to self-destruct.
    pub fn is_self_destructing(&self, ship_id: i64) -> bool {
        self.active_timers.contains_key(&ship_id)
    }

    /// Returns remaining seconds until detonation, if self-destruct is active.
    pub fn remaining_seconds(&self, ship_id: i64, now_unix: u64) -> Option<u64> {
        self.active_timers
            .get(&ship_id)
            .map(|&(_, _, det)| det.saturating_sub(now_unix))
    }

    /// Detonates any ships whose self-destruct timer has expired.
    pub async fn step_timers(
        &mut self,
        ctx: &ServerContext,
        now_unix: u64,
        rng_seed: u64,
    ) -> Vec<(i64, Result<DeathPipelineResult, String>)> {
        let mut ready = Vec::new();
        self.active_timers.retain(|&ship_id, &mut (char_id, sys_id, det_unix)| {
            if now_unix >= det_unix {
                ready.push((ship_id, char_id, sys_id));
                false
            } else {
                true
            }
        });

        let mut results = Vec::new();
        for (ship_id, char_id, sys_id) in ready {
            let pos = if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
                sys_handle
                    .get_ball_snapshot(ship_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(_, b)| b.position)
            } else {
                None
            }
            .or_else(|| {
                ctx.db
                    .with_snapshot(|s| s.item_positions.get(&ship_id).copied())
                    .map(DVec3::from_array)
            })
            .unwrap_or(DVec3::ZERO);
            let res = execute_self_destruct(ctx, sys_id, char_id, ship_id, pos, rng_seed).await;
            results.push((ship_id, res));
        }
        results
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(super) enum PostInsuranceTxFault {
    Err,
    Panic,
}

#[cfg(test)]
thread_local! {
    static POST_INSURANCE_TX_FAULT: std::cell::Cell<Option<PostInsuranceTxFault>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn set_post_insurance_tx_fault(fault: Option<PostInsuranceTxFault>) {
    POST_INSURANCE_TX_FAULT.with(|cell| cell.set(fault));
}

#[cfg(test)]
fn take_post_insurance_tx_fault() -> Option<PostInsuranceTxFault> {
    POST_INSURANCE_TX_FAULT.with(|cell| cell.take())
}

#[cfg(test)] #[path = "death_pipeline_unit_tests.rs"]
mod death_pipeline_unit_tests;


