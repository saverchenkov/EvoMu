//! `pve_dungeon_runtime` — Multi-room deadspace dungeons, acceleration gate pocket traversal,
//! data-driven MWD restrictions, and room object/NPC/trigger lifecycle (`feat:pve.deadspace-pocket-rules`, `feat:pve.dungeon-system`).

#![forbid(unsafe_code)]

#[path = "pve_dungeon_runtime_actions.rs"]
pub(crate) mod actions;
#[path = "pve_dungeon_runtime_ops.rs"]
pub(crate) mod ops;
pub(crate) use ops::apply_finish_dungeon_instance_snap;
#[path = "pve_dungeon_runtime_triggers.rs"]
pub(crate) mod triggers;

use crate::router::ServerContext;
use crate::services::notify_emitters_space_dungeons::{
    emit_dungeon_progression_notifications, emit_exiting_dungeon_on_warp_if_present,
};
use crate::services::pve_exploration::{read_pve_exploration_reg, with_pve_exploration_reg};
use crate::services::pve_special_sites::make_site_npc_ball;
use eve_db::lock_rank::AnyRwLock;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldStateSnapshot};
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::{HashMap, HashSet};

pub(crate) const POCKET_RADIUS_M: f64 = 200_000.0;
pub(crate) const GATE_ACTIVATION_RANGE_M: f64 = 2_500.0;
pub(crate) const ACCELERATION_GATE_TYPE_ID: u32 = 17831;
pub(crate) const DEFAULT_CONTAINER_TYPE_ID: u32 = 23;
pub(crate) const DUNGEON_COMPLETION_LOOT_GRACE_SECS: u64 = 1_800;
pub(crate) const COMPLETED_INSTANCE_RETENTION_SECS: u64 = 3_600;

/// Typed classification for SDE / runtime dungeon archetypes (`PVE-100`).
/// Centralizes archetype parsing and default deadspace MWD restriction rules while keeping
/// wire/persistence compatibility with `DungeonRuntimeInstance.archetype: String` until Track 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DungeonArchetype {
    Deadspace,
    Mission,
    SdeArchetype(u32),
}

impl DungeonArchetype {
    pub const fn from_sde_archetype_id(archetype_id: Option<u32>) -> Self {
        match archetype_id {
            Some(20) => Self::Mission,
            Some(id) => Self::SdeArchetype(id),
            None => Self::Deadspace,
        }
    }

    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("deadspace") {
            return Self::Deadspace;
        }
        if trimmed.eq_ignore_ascii_case("mission") {
            return Self::Mission;
        }
        if let Some(rest) = trimmed
            .strip_prefix("archetype:")
            .or_else(|| trimmed.strip_prefix("Archetype:"))
        {
            if let Ok(id) = rest.trim().parse::<u32>() {
                return Self::from_sde_archetype_id(Some(id));
            }
        }
        if let Ok(id) = trimmed.parse::<u32>() {
            return Self::from_sde_archetype_id(Some(id));
        }
        Self::Deadspace
    }

    pub const fn sde_archetype_id(self) -> Option<u32> {
        match self {
            Self::Deadspace => None,
            Self::Mission => Some(20),
            Self::SdeArchetype(id) => Some(id),
        }
    }

    pub const fn disallows_mwd_by_default(self) -> bool {
        matches!(self.sde_archetype_id(), Some(3 | 4 | 6 | 8 | 24 | 51))
    }

    pub const fn disallows_mwd_for_exploration_site(self) -> bool {
        matches!(self.sde_archetype_id(), Some(51))
    }

    pub fn as_wire_label(self) -> String {
        match self.sde_archetype_id() {
            Some(id) => format!("archetype:{id}"),
            None => "Deadspace".to_string(),
        }
    }
}

/// Typed warp-target selector disambiguating instance, room, template, escalation, and
/// exploration-site namespaces so colliding numeric IDs cannot silently resolve to the wrong
/// destination (`PVE-095`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DungeonWarpTarget<'a> {
    Instance(DungeonInstanceId),
    Room(i64),
    Template(DungeonTemplateId),
    Escalation(EscalationInstanceId),
    SiteKey(&'a str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeadspacePocketMatch {
    DungeonRoom {
        instance_id: i64,
        room_vec_idx: usize,
    },
    HomefrontPocket {
        instance_id: i64,
        dungeon_id: u32,
    },
    MissionPocket {
        mission_instance_id: i64,
        template_id: u32,
    },
}

pub use eve_db::{
    DungeonGateLink, DungeonInstanceId, DungeonNpcGroup, DungeonNpcSpawnEntry, DungeonObjective,
    DungeonObjectiveStatus, DungeonRuntimeInstance, DungeonRuntimeObject, DungeonRuntimeRoom,
    DungeonRuntimeStore, DungeonSpawnedNpcMeta, DungeonTemplateId, DungeonTrigger,
    DungeonTriggerAction, DungeonTriggerKind, EscalationInstanceId, ExplorationSiteId,
};

pub(crate) fn has_dungeon_runtime_store_db(db: &eve_db::WorldRepository) -> bool {
    db.with_snapshot(|snap| !snap.dungeon_runtime.instances.is_empty())
}

pub(crate) fn has_dungeon_runtime_store(ctx: &ServerContext) -> bool {
    has_dungeon_runtime_store_db(&ctx.db)
}

pub fn read_dungeon_runtime_store_db<R>(
    db: &eve_db::WorldRepository,
    f: impl FnOnce(&DungeonRuntimeStore) -> R,
) -> R {
    db.with_snapshot(|snap| f(&snap.dungeon_runtime))
}

pub fn read_dungeon_runtime_store<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&DungeonRuntimeStore) -> R,
) -> R {
    read_dungeon_runtime_store_db(&ctx.db, f)
}

pub fn with_dungeon_runtime_store_db<R>(
    db: &eve_db::WorldRepository,
    f: impl FnOnce(&mut DungeonRuntimeStore) -> R,
) -> R {
    db.with_mut_snapshot(|snap| f(&mut snap.dungeon_runtime))
}

pub fn with_dungeon_runtime_store<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut DungeonRuntimeStore) -> R,
) -> R {
    with_dungeon_runtime_store_db(&ctx.db, f)
}

pub(crate) fn dist3(a: [f64; 3], b: [f64; 3]) -> f64 {
    DVec3::from_array(a).distance(DVec3::from_array(b))
}

pub(crate) fn unix_to_filetime_ticks(u: u64) -> i64 {
    ((u as i64) + 11_644_473_600) * 10_000_000
}

#[inline]
pub(crate) fn instance_is_finished(inst: &DungeonRuntimeInstance) -> bool {
    inst.completed || inst.failed || inst.despawned
}

#[inline]
pub(crate) fn room_is_entered(room: &DungeonRuntimeRoom) -> bool {
    room.spawned && room.entered
}

/// Returns `true` when `room` is active for pilot position/gate resolution (`PVE-204`):
/// either the room has been physically entered, `inst.current_room_index` specifically
/// points to `room.room_index`, or `inst.current_room_index == 1` points to a 0-indexed
/// outer room (`r_idx == 0 && room.room_index == 0`) before `entered` is flagged
/// (preserving unentered sibling branches as inactive).
#[inline]
pub(crate) fn is_dungeon_room_active(
    inst: &DungeonRuntimeInstance,
    r_idx: usize,
    room: &DungeonRuntimeRoom,
) -> bool {
    room.entered
        || (inst.current_room_index > 0
            && (room.room_index == inst.current_room_index
                || (r_idx == 0 && room.room_index == 0 && inst.current_room_index == 1)))
}

pub(crate) fn record_dungeon_actor(inst: &mut DungeonRuntimeInstance, char_id: i64) {
    if char_id > 0 { inst.last_actor_char_id = char_id; }
}

pub(crate) fn record_room_actor(inst: &mut DungeonRuntimeInstance, room_vec_idx: usize, char_id: i64) {
    if char_id > 0 {
        inst.last_actor_char_id = char_id;
        if let Some(room) = inst.rooms.get_mut(room_vec_idx) { room.last_actor_char_id = char_id; }
    }
}

pub(crate) fn resolve_dungeon_recipient(inst: &DungeonRuntimeInstance, actor_char_id: i64) -> i64 {
    if actor_char_id > 0 { actor_char_id } else if inst.owner_char_id > 0 { inst.owner_char_id } else { inst.last_actor_char_id }
}

pub(crate) fn resolve_room_recipient(
    inst: &DungeonRuntimeInstance, room_vec_idx: Option<usize>, actor_char_id: i64,
) -> i64 {
    if actor_char_id > 0 { return actor_char_id; }
    if let Some(cid) = room_vec_idx.and_then(|i| inst.rooms.get(i)).map(|r| r.last_actor_char_id).filter(|&id| id > 0) {
        return cid;
    }
    resolve_dungeon_recipient(inst, 0)
}

/// Returns `true` when `char_id` is authorized to access a dungeon owned by `owner_char_id`:
/// public/unowned (`owner_char_id <= 0`), the owner themselves, or a confirmed member of the
/// owner's active fleet in `snap.fleets` (`PVE-096`).
pub(crate) fn is_owner_or_fleet_member_in_snap(
    snap: &WorldStateSnapshot,
    owner_char_id: i64,
    char_id: i64,
) -> bool {
    if owner_char_id <= 0 || owner_char_id == char_id {
        return true;
    }
    if char_id <= 0 {
        return false;
    }
    let Some(owner_fid) = snap
        .characters
        .get(&owner_char_id)
        .and_then(|c| c.fleet_id)
        .filter(|&fid| fid > 0)
    else {
        return false;
    };
    let Some(char_fid) = snap
        .characters
        .get(&char_id)
        .and_then(|c| c.fleet_id)
        .filter(|&fid| fid > 0)
    else {
        return false;
    };
    if owner_fid != char_fid {
        return false;
    }
    snap.fleets
        .get(&owner_fid)
        .is_some_and(|fl| fl.members.contains(&owner_char_id) && fl.members.contains(&char_id))
}

/// Returns all confirmed members of `char_id`'s active fleet in `snap.fleets`, or `[char_id]` if solo.
pub(crate) fn fleet_member_ids_for_char_in_snap(
    snap: &WorldStateSnapshot,
    char_id: i64,
) -> Vec<i64> {
    if char_id <= 0 {
        return Vec::new();
    }
    let mut out = vec![char_id];
    let Some(fid) = snap
        .characters
        .get(&char_id)
        .and_then(|c| c.fleet_id)
        .filter(|&fid| fid > 0)
    else {
        return out;
    };
    let Some(fl) = snap.fleets.get(&fid) else {
        return out;
    };
    if !fl.members.contains(&char_id) {
        return out;
    }
    for &member_id in &fl.members {
        if member_id > 0
            && !out.contains(&member_id)
            && snap
                .characters
                .get(&member_id)
                .is_none_or(|mc| mc.fleet_id == Some(fid))
        {
            out.push(member_id);
        }
    }
    out
}

/// Resolves deduplicated notification recipients for a dungeon progression/completion/failure event:
/// the primary actor/owner/room-actor plus any confirmed fleet members in `snap.fleets` (`PVE-211`).
pub(crate) fn collect_dungeon_event_recipients_in_snap(
    snap: &WorldStateSnapshot,
    inst: &DungeonRuntimeInstance,
    room_vec_idx: Option<usize>,
    actor_char_id: i64,
) -> Vec<i64> {
    let primary = resolve_room_recipient(inst, room_vec_idx, actor_char_id);
    let room_actor = room_vec_idx
        .and_then(|i| inst.rooms.get(i))
        .map(|r| r.last_actor_char_id)
        .unwrap_or(0);
    let mut seeds = Vec::with_capacity(4);
    for cid in [primary, actor_char_id, inst.owner_char_id, room_actor, inst.last_actor_char_id] {
        if cid > 0 && !seeds.contains(&cid) {
            seeds.push(cid);
        }
    }
    let mut recipients = Vec::new();
    for seed in seeds {
        for member_id in fleet_member_ids_for_char_in_snap(snap, seed) {
            if member_id > 0 && !recipients.contains(&member_id) {
                recipients.push(member_id);
            }
        }
    }
    recipients
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RoomGateSpec {
    pub(crate) gate_ball_id: Option<i64>,
    pub(crate) gate_position: [f64; 3],
    pub(crate) target_room_vec_idx: usize,
    pub(crate) destination_pos: Option<[f64; 3]>,
    pub(crate) locked: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RuntimeGateMatch {
    pub(crate) instance_id: i64,
    pub(crate) source_room_vec_idx: Option<usize>,
    pub(crate) target_room_vec_idx: usize,
    pub(crate) gate_position: Option<[f64; 3]>,
    pub(crate) locked: bool,
    pub(crate) gate_ball_id: i64,
    pub(crate) dest_override: Option<[f64; 3]>,
}

/// Canonical per-room exit gate descriptor (`I4` / `OWN-R5-03`), supporting branching `gate_links`
/// and linear `r_idx + 1` progression without inventing phantom gates in final rooms.
pub(crate) fn collect_room_gate_specs(inst: &DungeonRuntimeInstance, room_vec_idx: usize) -> Vec<RoomGateSpec> {
    let Some(room) = inst.rooms.get(room_vec_idx) else { return Vec::new() };
    if !room.gate_links.is_empty() {
        return room.gate_links.iter().filter(|gl| gl.target_room_index < inst.rooms.len()).map(|gl| RoomGateSpec {
            gate_ball_id: gl.gate_ball_id, gate_position: gl.gate_position, target_room_vec_idx: gl.target_room_index,
            destination_pos: (gl.destination_pos != [0.0, 0.0, 0.0]).then_some(gl.destination_pos), locked: gl.locked,
        }).collect();
    }
    if room_vec_idx + 1 < inst.rooms.len() {
        return vec![RoomGateSpec {
            gate_ball_id: room.gate_ball_id,
            gate_position: [room.position[0] + 5_000.0, room.position[1], room.position[2]],
            target_room_vec_idx: room_vec_idx + 1,
            destination_pos: None,
            locked: room.gate_locked,
        }];
    }
    Vec::new()
}

fn gate_match_from_spec(instance_id: i64, src_idx: usize, spec: RoomGateSpec, fallback_id: i64) -> RuntimeGateMatch {
    RuntimeGateMatch {
        instance_id, source_room_vec_idx: Some(src_idx), target_room_vec_idx: spec.target_room_vec_idx,
        gate_position: Some(spec.gate_position), locked: spec.locked,
        gate_ball_id: spec.gate_ball_id.unwrap_or(fallback_id), dest_override: spec.destination_pos,
    }
}

/// Single authoritative gate lookup used by unit tests (`I4`, `OWN-R5-03`).
#[cfg(test)]
pub(crate) fn resolve_runtime_gate_in_snap(
    snap: &WorldStateSnapshot, sys_id: SolarSystemId, arg_int: Option<i64>, arg_str: Option<&str>,
) -> Option<RuntimeGateMatch> {
    resolve_runtime_gate_for_ship_in_snap(snap, sys_id, arg_int, arg_str, None)
}

/// Position-aware gate lookup (`PVE-204`) so multi-pilot instances resolve `DNG-INST-<id>`
/// from the activating pilot's actual physical pocket/gate rather than a single global
/// `inst.current_room_index`.
pub(crate) fn resolve_runtime_gate_for_ship_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    arg_int: Option<i64>,
    arg_str: Option<&str>,
    ship_pos_opt: Option<[f64; 3]>,
) -> Option<RuntimeGateMatch> {
    let arg_str_trimmed = arg_str.map(str::trim).filter(|s| !s.is_empty());
    for inst in snap.dungeon_runtime.instances.values() {
        if instance_is_finished(inst) || inst.solar_system_id != sys_id || inst.category == "Flashpoint" { continue; }
        if let Some(gate_id) = arg_int {
            if inst.entry_gate_ball_id == Some(gate_id) && !inst.rooms.is_empty() {
                return Some(RuntimeGateMatch {
                    instance_id: inst.instance_id, source_room_vec_idx: None, target_room_vec_idx: 0,
                    gate_position: inst.entry_gate_pos, locked: inst.entry_gate_locked, gate_ball_id: gate_id, dest_override: None,
                });
            }
            for r_idx in 0..inst.rooms.len() {
                if let Some(spec) = collect_room_gate_specs(inst, r_idx).into_iter().find(|s| s.gate_ball_id == Some(gate_id)) {
                    return Some(gate_match_from_spec(inst.instance_id, r_idx, spec, gate_id));
                }
            }
        }
        if let Some(s) = arg_str_trimmed {
            if s == format!("DNG-INST-{}", inst.instance_id) {
                if let Some(ship_pos) = ship_pos_opt {
                    let mut best_gate: Option<(f64, RuntimeGateMatch)> = None;
                    let mut consider = |d: f64, m: RuntimeGateMatch| {
                        if best_gate.as_ref().is_none_or(|(bd, _)| d < *bd) {
                            best_gate = Some((d, m));
                        }
                    };
                    if let Some(ep) = inst.entry_gate_pos {
                        if !inst.rooms.is_empty() {
                            let d = dist3(ship_pos, ep);
                            if d <= POCKET_RADIUS_M {
                                consider(
                                    d,
                                    RuntimeGateMatch {
                                        instance_id: inst.instance_id,
                                        source_room_vec_idx: None,
                                        target_room_vec_idx: 0,
                                        gate_position: inst.entry_gate_pos,
                                        locked: inst.entry_gate_locked,
                                        gate_ball_id: inst.entry_gate_ball_id.unwrap_or(0),
                                        dest_override: None,
                                    },
                                );
                            }
                        }
                    }
                    let mut containing_room: Option<(f64, usize)> = None;
                    for (r_idx, r) in inst.rooms.iter().enumerate() {
                        if !is_dungeon_room_active(inst, r_idx, r) {
                            continue;
                        }
                        let room_d = dist3(ship_pos, r.position);
                        if room_contains_pocket_pos(inst, r_idx, r, ship_pos, POCKET_RADIUS_M)
                            && containing_room.is_none_or(|(bd, _)| room_d < bd)
                        {
                            containing_room = Some((room_d, r_idx));
                        }
                        for spec in collect_room_gate_specs(inst, r_idx) {
                            let d = dist3(ship_pos, spec.gate_position);
                            if d <= POCKET_RADIUS_M {
                                consider(d, gate_match_from_spec(inst.instance_id, r_idx, spec, 0));
                            }
                        }
                    }
                    if let Some((d, m)) = best_gate {
                        let unentered_dungeon = inst.current_room_index == 0
                            && !inst.rooms.first().is_some_and(|r| r.entered);
                        let is_closer_entry_gate = m.source_room_vec_idx.is_none()
                            && (unentered_dungeon
                                || containing_room.is_none_or(|(room_d, _)| d < room_d));
                        if d <= GATE_ACTIVATION_RANGE_M
                            || containing_room.is_none()
                            || is_closer_entry_gate
                        {
                            return Some(m);
                        }
                        let (_, r_idx) = containing_room.expect("checked is_none above");
                        let specs = collect_room_gate_specs(inst, r_idx);
                        if let Some(spec) = specs.into_iter().min_by(|a, b| {
                            dist3(ship_pos, a.gate_position)
                                .total_cmp(&dist3(ship_pos, b.gate_position))
                        }) {
                            return Some(gate_match_from_spec(inst.instance_id, r_idx, spec, 0));
                        }
                        return None;
                    }
                    if let Some((_, r_idx)) = containing_room {
                        if let Some(spec) = collect_room_gate_specs(inst, r_idx).into_iter().next() {
                            return Some(gate_match_from_spec(inst.instance_id, r_idx, spec, 0));
                        }
                        return None;
                    }
                }

                // `OWN-R5-03`: before entering (or outside 1-indexed Room 1), `DNG-INST-<id>` resolves entry gate.
                let before_entry = inst.current_room_index == 0
                    && (inst.entry_gate_pos.is_some() || inst.entry_gate_ball_id.is_some())
                    && inst.rooms.first().is_some_and(|r| !r.entered || r.room_index > 0);
                if before_entry {
                    return Some(RuntimeGateMatch {
                        instance_id: inst.instance_id, source_room_vec_idx: None, target_room_vec_idx: 0,
                        gate_position: inst.entry_gate_pos, locked: inst.entry_gate_locked,
                        gate_ball_id: inst.entry_gate_ball_id.unwrap_or(0), dest_override: None,
                    });
                }
                let cur_idx = if inst.current_room_index == 0 {
                    inst.rooms.first().filter(|r| r.room_index == 0 && (r.gate_ball_id.is_some() || !r.gate_links.is_empty() || (r.entered && inst.rooms.len() > 1))).map(|_| 0usize)
                } else {
                    inst.room_vec_index_by_room_index(inst.current_room_index)
                        .or_else(|| inst.current_room_index.checked_sub(1).filter(|&i| i < inst.rooms.len()))
                };
                if let Some(spec) = cur_idx.and_then(|r_idx| collect_room_gate_specs(inst, r_idx).into_iter().next().map(|sp| (r_idx, sp))) {
                    return Some(gate_match_from_spec(inst.instance_id, spec.0, spec.1, 0));
                }
            }
        }
    }
    None
}

/// Returns true if `gate_ball_arg` or `gate_str_arg` maps to a runtime dungeon gate or Homefront outer gate (`I4`).
pub fn has_runtime_gate_target(
    ctx: &ServerContext, sys_id: SolarSystemId, gate_ball_arg: Option<i64>, gate_str_arg: Option<&str>,
) -> bool {
    has_runtime_gate_target_for_ship(ctx, sys_id, gate_ball_arg, gate_str_arg, None)
}

/// Position-aware variant of [`has_runtime_gate_target`] (`PVE-204`) so multi-pilot instances
/// evaluate `DNG-INST-<id>` gate eligibility at the activating pilot's live coordinates.
pub fn has_runtime_gate_target_for_ship(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    gate_ball_arg: Option<i64>,
    gate_str_arg: Option<&str>,
    ship_pos_opt: Option<[f64; 3]>,
) -> bool {
    ctx.db.with_snapshot(|snap| {
        resolve_runtime_gate_for_ship_in_snap(
            snap,
            sys_id,
            gate_ball_arg,
            gate_str_arg,
            ship_pos_opt,
        )
        .is_some()
            || gate_ball_arg.is_some_and(|gate_id| {
                snap.dungeon_runtime.homefront_runtimes.values().any(|r| {
                    r.solar_system_id == sys_id
                        && r.outer_gate_ball_id == gate_id
                        && !r.completed
                        && !r.failed
                })
            })
    })
}

/// Evaluates and fires any armed delayed dungeon triggers whose `delay_secs` timer has elapsed.
pub async fn tick_due_delayed_dungeon_triggers(ctx: &ServerContext) -> usize {
    triggers::tick_due_delayed_dungeon_triggers_impl(actions::DungeonRuntimeDeps::from_ctx(ctx)).await
}

/// 1 Hz system-step sweep for subwarp `OnApproach`, `OnTimer`, `OnNpcDamaged`, delay-armed triggers, and expired loot grace.
pub async fn tick_dungeon_runtime_system_step(ctx: &ServerContext, sys_id: SolarSystemId) {
    triggers::tick_dungeon_runtime_system_step_impl(actions::DungeonRuntimeDeps::from_ctx(ctx), sys_id).await;
}

fn prune_stale_despawned_instances_except(
    store: &mut DungeonRuntimeStore,
    now_unix: u64,
    keep_ids: &HashSet<i64>,
) {
    store.instances.retain(|id, inst| {
        if !inst.despawned || keep_ids.contains(id) {
            return true;
        }
        let anchor = inst
            .despawn_after_unix
            .or(inst.completed_unix)
            .unwrap_or(inst.created_unix);
        now_unix < anchor.saturating_add(COMPLETED_INSTANCE_RETENTION_SECS)
    });
}

pub(crate) fn prune_stale_despawned_instances_in_snap(
    snap: &mut WorldStateSnapshot,
    now_unix: u64,
) {
    let keep_ids: HashSet<i64> = snap
        .missions
        .iter()
        .filter(|m| {
            matches!(
                m.state,
                eve_db::MissionState::Accepted | eve_db::MissionState::Offered
            )
        })
        .filter_map(|m| m.dungeon_instance_id)
        .collect();
    prune_stale_despawned_instances_except(&mut snap.dungeon_runtime, now_unix, &keep_ids);
}

fn is_dungeon_editor_mwd_override_in_snap(
    snap: &WorldStateSnapshot,
    dungeon_id: i64,
    room_id_opt: Option<i64>,
) -> Option<bool> {
    let store = &snap.dungeon_editor;
    if let Some(rid) = room_id_opt {
        if let Some(rooms) = store.rooms_by_dungeon.get(&dungeon_id) {
            if let Some(r) = rooms.iter().find(|r| r.room_id == rid) {
                return Some(r.disallow_mwd);
            }
        }
    }
    store.dungeon_disallow_mwd.get(&dungeon_id).copied()
}

fn is_pocket_mwd_disallowed_in_snap(
    sde: &eve_sde::SdeRegistry,
    snap: &WorldStateSnapshot,
    inst: &DungeonRuntimeInstance,
    room: &DungeonRuntimeRoom,
) -> bool {
    if let Some(flag) = room.disallow_mwd {
        return flag;
    }
    if let Some(flag) = is_dungeon_editor_mwd_override_in_snap(
        snap,
        i64::from(inst.dungeon_id),
        Some(room.room_id),
    ) {
        return flag;
    }
    if inst.disallow_mwd {
        return true;
    }
    sde.dungeons
        .get(&inst.dungeon_id)
        .is_some_and(|d| DungeonArchetype::from_sde_archetype_id(d.archetype_id).disallows_mwd_by_default())
}

#[cfg(test)]
fn is_pocket_mwd_disallowed(
    ctx: &ServerContext,
    inst: &DungeonRuntimeInstance,
    room: &DungeonRuntimeRoom,
) -> bool {
    ctx.db
        .with_snapshot(|snap| is_pocket_mwd_disallowed_in_snap(&ctx.sde, snap, inst, room))
}

/// Returns `true` if `pos` is within `radius_m` of `room`'s primary position, default
/// `gate_destination_pos`, or any incoming `gate_links.destination_pos` targeting `r_idx`.
pub(crate) fn room_contains_pocket_pos(
    inst: &DungeonRuntimeInstance,
    r_idx: usize,
    room: &DungeonRuntimeRoom,
    pos: [f64; 3],
    radius_m: f64,
) -> bool {
    if dist3(pos, room.position) <= radius_m {
        return true;
    }
    if room.gate_destination_pos != [0.0, 0.0, 0.0]
        && !inst
            .rooms
            .iter()
            .enumerate()
            .any(|(oi, o)| oi != r_idx && dist3(room.gate_destination_pos, o.position) <= radius_m)
        && dist3(pos, room.gate_destination_pos) <= radius_m
    {
        return true;
    }
    inst.rooms.iter().any(|src| {
        src.gate_links.iter().any(|gl| {
            gl.target_room_index == r_idx
                && gl.destination_pos != [0.0, 0.0, 0.0]
                && dist3(pos, gl.destination_pos) <= radius_m
        })
    })
}

fn mission_deadspace_pocket_origin_in_snap(
    snap: &WorldStateSnapshot,
    mission: &eve_db::MissionInstance,
    sys_id: SolarSystemId,
    now_unix: u64,
) -> Option<[f64; 3]> {
    if mission.state != eve_db::MissionState::Accepted || mission.solar_system_id != sys_id {
        return None;
    }
    let has_space_pocket_kind = matches!(
        mission.kind,
        eve_db::MissionKind::Encounter | eve_db::MissionKind::Mining
    ) || mission.dungeon_instance_id.is_some();
    if !has_space_pocket_kind {
        return None;
    }
    if let Some(origin) = mission
        .site_origin_f64()
        .filter(|p| p.iter().all(|v| v.is_finite()))
    {
        return Some(origin);
    }
    mission.bookmark_id.and_then(|bid| {
        if crate::services::agents_missions::agents_missions_warp::is_bookmark_expired_in_snap(
            snap, bid, now_unix,
        ) {
            return None;
        }
        snap.bookmarks
            .get(&bid)
            .filter(|bm| {
                bm.solar_system_id == sys_id
                    && bm.item_id.is_none()
                    && bm.x.is_finite()
                    && bm.y.is_finite()
                    && bm.z.is_finite()
            })
            .map(|bm| [bm.x, bm.y, bm.z])
    })
}

/// Unified read-only deadspace pocket membership predicate (`R16`):
/// covers active `DungeonRuntimeInstance` rooms, active `HomefrontRuntimeRecord` inner pockets
/// (read-only), and active `MissionInstance` deadspace pockets under one canonical radius
/// (`POCKET_RADIUS_M`).
pub(crate) fn find_deadspace_pocket_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    pos: [f64; 3],
    now_unix: u64,
) -> Option<DeadspacePocketMatch> {
    for inst in snap.dungeon_runtime.instances.values() {
        if instance_is_finished(inst) || inst.solar_system_id != sys_id {
            continue;
        }
        if let Some((r_idx, _)) = inst
            .rooms
            .iter()
            .enumerate()
            .find(|(r_idx, r)| room_contains_pocket_pos(inst, *r_idx, r, pos, POCKET_RADIUS_M))
        {
            return Some(DeadspacePocketMatch::DungeonRoom {
                instance_id: inst.instance_id,
                room_vec_idx: r_idx,
            });
        }
    }

    for hf in snap.dungeon_runtime.homefront_runtimes.values() {
        if hf.completed || hf.failed || hf.solar_system_id != sys_id {
            continue;
        }
        if dist3(pos, hf.pocket_position) <= POCKET_RADIUS_M {
            return Some(DeadspacePocketMatch::HomefrontPocket {
                instance_id: hf.instance_id,
                dungeon_id: hf.blueprint.dungeon_id,
            });
        }
    }

    for mission in snap.missions.iter() {
        if let Some(origin) = mission_deadspace_pocket_origin_in_snap(snap, mission, sys_id, now_unix) {
            if dist3(pos, origin) <= POCKET_RADIUS_M {
                return Some(DeadspacePocketMatch::MissionPocket {
                    mission_instance_id: mission.instance_id,
                    template_id: mission.template_id,
                });
            }
        }
    }

    None
}

/// Returns `true` if `ship_pos` lies inside any active deadspace pocket (runtime dungeon room,
/// Homefront inner pocket, or accepted mission deadspace pocket) within [`POCKET_RADIUS_M`] (`R16`).
pub fn is_ship_in_deadspace_pocket(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ship_pos: [f64; 3],
) -> bool {
    let now_unix = ctx.now_unix();
    ctx.db
        .with_snapshot(|snap| find_deadspace_pocket_in_snap(snap, sys_id, ship_pos, now_unix).is_some())
}

/// Checks whether activating a MicroWarpdrive is permitted at `ship_pos` in `sys_id`.
/// Refuses MWD activation (`ModuleNotAllowedInDeadspace`) when the pocket's dungeon, Homefront,
/// mission, or active editor room data disallows MicroWarpdrives (`R16`, `PVE-093`).
pub fn check_deadspace_mwd_allowed(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ship_pos: [f64; 3],
) -> Result<(), BridgeRpcError> {
    let now_unix = ctx.now_unix();
    let (pocket_result, editor_disallowed) = ctx.db.with_snapshot(|snap| {
        let pocket_res = match find_deadspace_pocket_in_snap(snap, sys_id, ship_pos, now_unix) {
            Some(DeadspacePocketMatch::DungeonRoom {
                instance_id,
                room_vec_idx,
            }) => snap
                .dungeon_runtime
                .instances
                .get(&instance_id)
                .and_then(|inst| {
                    inst.rooms
                        .get(room_vec_idx)
                        .map(|r| is_pocket_mwd_disallowed_in_snap(&ctx.sde, snap, inst, r))
                }),
            Some(DeadspacePocketMatch::HomefrontPocket { dungeon_id, .. }) => {
                let disallowed = is_dungeon_editor_mwd_override_in_snap(snap, i64::from(dungeon_id), None)
                    .unwrap_or_else(|| {
                        ctx.sde.dungeons.get(&dungeon_id).is_some_and(|d| {
                            DungeonArchetype::from_sde_archetype_id(d.archetype_id)
                                .disallows_mwd_by_default()
                        })
                    });
                Some(disallowed)
            }
            Some(DeadspacePocketMatch::MissionPocket { template_id, .. }) => {
                let dungeon_id_opt = ctx
                    .sde
                    .missions
                    .get(&template_id)
                    .and_then(|t| t.dungeon_id)
                    .filter(|&d| d > 0);
                let disallowed = dungeon_id_opt.is_some_and(|did| {
                    is_dungeon_editor_mwd_override_in_snap(snap, i64::from(did), None)
                        .unwrap_or_else(|| {
                            ctx.sde.dungeons.get(&did).is_some_and(|d| {
                                DungeonArchetype::from_sde_archetype_id(d.archetype_id)
                                    .disallows_mwd_by_default()
                            })
                        })
                });
                Some(disallowed)
            }
            None => None,
        };

        let ed = &snap.dungeon_editor;
        let editor_blocked = ed.active_editors.values().any(|st| {
            st.solar_system_id == Some(sys_id)
                && dist3(ship_pos, [0.0, 0.0, 0.0]) <= POCKET_RADIUS_M
                && st.dungeon_id.is_some_and(|did| {
                    ed.dungeon_disallow_mwd.get(&did).copied().unwrap_or(false)
                        || st.room_id.is_some_and(|rid| {
                            ed.rooms_by_dungeon
                                .get(&did)
                                .and_then(|rs| rs.iter().find(|r| r.room_id == rid))
                                .is_some_and(|r| r.disallow_mwd)
                        })
                })
        });
        (pocket_res, editor_blocked)
    });

    if let Some(disallowed) = pocket_result {
        return if disallowed {
            Err(BridgeRpcError::user_error("ModuleNotAllowedInDeadspace"))
        } else {
            Ok(())
        };
    }

    if editor_disallowed {
        return Err(BridgeRpcError::user_error("ModuleNotAllowedInDeadspace"));
    }

    let nearby_site_dungeon_ids: Vec<u32> = read_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system
            .get(&sys_id)
            .map(|sites| {
                sites
                    .iter()
                    .filter(|s| !s.cleared && dist3(ship_pos, s.position) <= POCKET_RADIUS_M)
                    .map(|s| s.dungeon_id)
                    .collect()
            })
            .unwrap_or_default()
    });
    let site_disallowed = nearby_site_dungeon_ids.into_iter().any(|did| {
        crate::services::pve_dungeon_editor::get_dungeon_or_room_mwd_override(
            ctx,
            did as i64,
            None,
        )
        .unwrap_or_else(|| {
            ctx.sde.dungeons.get(&did).is_some_and(|d| {
                DungeonArchetype::from_sde_archetype_id(d.archetype_id)
                    .disallows_mwd_for_exploration_site()
            })
        })
    });
    if site_disallowed {
        return Err(BridgeRpcError::user_error("ModuleNotAllowedInDeadspace"));
    }

    Ok(())
}

/// Checks deadspace warp rules:
/// - Warping directly into gated rooms (`room.gated == true`, e.g. Room 2+ or behind an entry gate) is impossible.
/// - Warping directly into gated Homefront inner pockets (`hf.pocket_position`) is impossible (`R16`).
/// - Warping directly between two distinct pockets of the same deadspace complex is impossible.
pub fn check_deadspace_warp_allowed(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    ship_pos: [f64; 3],
    anchor_pos: [f64; 3],
    dest_pos: [f64; 3],
) -> Result<(), BridgeRpcError> {
    let blocked = read_dungeon_runtime_store(ctx, |store| {
        for inst in store.instances.values() {
            if instance_is_finished(inst) || inst.solar_system_id != sys_id {
                continue;
            }
            let src_room_idx = inst
                .rooms
                .iter()
                .enumerate()
                .find(|(r_idx, r)| {
                    room_contains_pocket_pos(inst, *r_idx, r, ship_pos, POCKET_RADIUS_M)
                })
                .map(|(_, r)| r.room_index);
            for (r_idx, r) in inst.rooms.iter().enumerate() {
                let targets_room =
                    room_contains_pocket_pos(inst, r_idx, r, anchor_pos, POCKET_RADIUS_M)
                        || room_contains_pocket_pos(inst, r_idx, r, dest_pos, POCKET_RADIUS_M);
                if !targets_room {
                    continue;
                }
                if r.gated {
                    return true;
                }
                if let Some(src_idx) = src_room_idx {
                    if src_idx != r.room_index {
                        return true;
                    }
                }
            }
        }
        for hf in store.homefront_runtimes.values() {
            if hf.completed || hf.failed || hf.solar_system_id != sys_id {
                continue;
            }
            let pocket_distinct_from_outer =
                dist3(hf.pocket_position, hf.site_position) > POCKET_RADIUS_M;
            let targets_inner_pocket = dist3(anchor_pos, hf.pocket_position) <= POCKET_RADIUS_M
                || dist3(dest_pos, hf.pocket_position) <= POCKET_RADIUS_M;
            if pocket_distinct_from_outer && targets_inner_pocket {
                return true;
            }
        }
        false
    });
    if blocked
        || crate::services::insurgency_complex_ops::is_warp_into_outpost_raid_pocket_blocked(
            ctx, sys_id, ship_pos, anchor_pos, dest_pos,
        )
    {
        return Err(BridgeRpcError::user_error("NaturalPhenomenaDisruptingWarp"));
    }

    let blocked_site = read_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system.get(&sys_id).is_some_and(|sites| {
            sites.iter().any(|s| {
                !s.cleared
                    && s.total_rooms > 1
                    && s.current_room > 1
                    && {
                        let gated_pos = [
                            s.position[0] + ((s.current_room - 1) as f64) * 500_000.0,
                            s.position[1],
                            s.position[2],
                        ];
                        dist3(anchor_pos, gated_pos) <= POCKET_RADIUS_M
                            || dist3(dest_pos, gated_pos) <= POCKET_RADIUS_M
                    }
            })
        })
    });
    if blocked_site {
        return Err(BridgeRpcError::user_error("NaturalPhenomenaDisruptingWarp"));
    }

    Ok(())
}

fn is_unowned_runtime_dungeon_accessible(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    inst_id: i64,
    dungeon_id: u32,
) -> bool {
    let probe_site_ids: Vec<String> =
        crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
            let Some(sites) = reg.sites_by_system.get(&sys_id) else {
                return Vec::new();
            };
            let has_exact_inst = sites
                .iter()
                .any(|s| !s.cleared && s.expedition_instance_id == Some(inst_id));
            sites
                .iter()
                .filter(|s| {
                    !s.cleared
                        && s.probe_required
                        && if has_exact_inst {
                            s.expedition_instance_id == Some(inst_id)
                        } else {
                            s.dungeon_id == dungeon_id
                        }
                })
                .map(|s| s.site_id.clone())
                .collect()
        });
    if probe_site_ids.is_empty() {
        return true;
    }
    let sys_sigs = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures
            .get(&sys_id)
            .cloned()
            .unwrap_or_default()
    });
    sys_sigs.iter().any(|sig| {
        !sig.collapsed
            && probe_site_ids.iter().any(|sid| sid == &sig.signature_id)
            && ctx.effective_signature_signal_strength(char_id, sys_id, sig) >= 1.0
    })
}

fn natural_phenomena_warp_err() -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "NaturalPhenomenaDisruptingWarp",
        "Natural phenomena are disrupting warp",
        eve_proto::ClientError::CustomInfo("Natural phenomena are disrupting warp".into()),
    )
}

fn dungeon_instance_warp_outcome(inst: &DungeonRuntimeInstance) -> Result<DVec3, BridgeRpcError> {
    if let Some(entry_pos) = inst.entry_gate_pos {
        return Ok(DVec3::from_array(entry_pos));
    }
    if let Some(first_room) = inst.rooms.first() {
        if first_room.gated {
            return Err(natural_phenomena_warp_err());
        }
        return Ok(DVec3::from_array(first_room.position));
    }
    Ok(DVec3::from_array(inst.base_position))
}

fn is_candidate_instance_accessible(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    inst_id: i64,
    dungeon_id: u32,
    owner_char_id: i64,
    category: &str,
) -> bool {
    // Public/unowned runtime instances seeded for probeable DSG-* sites must stay
    // unwarpable until the character resolves their cosmic signature to >= 100%.
    if owner_char_id == 0
        && !is_unowned_runtime_dungeon_accessible(ctx, char_id, sys_id, inst_id, dungeon_id)
    {
        return false;
    }
    if owner_char_id > 0 && matches!(category, "Expedition" | "Escalation") {
        let active_esc = crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
            let now_unix = crate::services::pve_exploration::now_sec(reg);
            reg.escalations_by_char.get(&owner_char_id).is_some_and(|list| {
                list.iter().any(|e| {
                    e.destination_solar_system_id == sys_id
                        && e.expedition_dungeon_id == dungeon_id
                        && (e.expires_at_sec == 0 || e.expires_at_sec > now_unix)
                })
            })
        });
        if !active_esc {
            return false;
        }
    }
    true
}

fn resolve_escalation_warp_target(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    esc_target_id: EscalationInstanceId,
) -> Result<Option<DVec3>, BridgeRpcError> {
    let fleet_chars: Vec<i64> = ctx
        .db
        .with_snapshot(|snap| fleet_member_ids_for_char_in_snap(snap, char_id));
    let (pos_opt, matched_entry, now_unix) =
        crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
            let now_unix = crate::services::pve_exploration::now_sec(reg);
            let mut matches = Vec::new();
            for &cid in &fleet_chars {
                if let Some(list) = reg.escalations_by_char.get(&cid) {
                    matches.extend(
                        list.iter()
                            .filter(|e| EscalationInstanceId::new(e.instance_id) == esc_target_id),
                    );
                }
            }
            if matches.is_empty() {
                return (None, false, now_unix);
            }
            let pos = matches.into_iter().find_map(|esc| {
                if esc.destination_solar_system_id != sys_id {
                    return None;
                }
                if esc.expires_at_sec > 0 && esc.expires_at_sec <= now_unix {
                    return None;
                }
                let esc_key = format!("EXP-{}-{}", esc.instance_id, esc.step_index);
                let key_ref = crate::services::pve_exploration::ExplorationSiteKeyRef(&esc_key);
                reg.sites_by_system.get(&sys_id).and_then(|sites| {
                    crate::services::pve_exploration::find_site_by_canonical_key_in_reg(
                        reg, sites, key_ref, now_unix,
                    )
                    .filter(|s| {
                        !s.cleared
                            && !crate::services::pve_exploration::is_site_expired_in_reg(
                                reg, s, now_unix,
                            )
                    })
                    .map(|s| DVec3::from_array(s.position))
                })
            });
            (pos, true, now_unix)
        });
    if pos_opt.is_some() {
        return Ok(pos_opt);
    }
    if matched_entry {
        return Ok(None);
    }
    let bm_pos = ctx.db.with_snapshot(|snap| {
        snap.bookmarks
            .values()
            .find(|b| {
                b.owner_id == char_id
                    && b.solar_system_id == sys_id
                    && b.item_id == Some(esc_target_id.as_i64())
                    && !crate::services::agents_missions::agents_missions_warp::is_bookmark_expired_in_snap(
                        snap,
                        b.bookmark_id,
                        now_unix,
                    )
                    && !b.label.starts_with("Escalation:")
            })
            .map(|b| DVec3::new(b.x, b.y, b.z))
    });
    Ok(bm_pos)
}

fn resolve_exploration_site_warp_target(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    target_id: i64,
    target_str_opt: Option<&str>,
    candidate_template_id: Option<DungeonTemplateId>,
) -> Option<DVec3> {
    let fleet_chars: Vec<i64> = ctx
        .db
        .with_snapshot(|snap| fleet_member_ids_for_char_in_snap(snap, char_id));
    let candidate_sites: Vec<(String, bool, DVec3)> =
        crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
            let now_unix = crate::services::pve_exploration::now_sec(reg);
            let mut accessible_exp_ids = std::collections::HashSet::new();
            for &cid in &fleet_chars {
                if let Some(list) = reg.escalations_by_char.get(&cid) {
                    for e in list {
                        if e.expires_at_sec == 0 || e.expires_at_sec > now_unix {
                            accessible_exp_ids.insert(e.instance_id);
                        }
                    }
                }
            }
            let target_site_id = (target_id > 0).then_some(ExplorationSiteId::new(target_id));
            reg.sites_by_system
                .get(&sys_id)
                .map(|sites| {
                    sites
                        .iter()
                        .filter(|s| {
                            if s.cleared
                                || crate::services::pve_exploration::is_site_expired_in_reg(
                                    reg, s, now_unix,
                                )
                            {
                                return false;
                            }
                            let matches_key = target_str_opt.is_some_and(|k| s.site_id == k);
                            let matches_site_id = target_site_id
                                .is_some_and(|sid| reg.exploration_site_id(s) == sid);
                            let matches_tpl = candidate_template_id
                                .is_some_and(|did| DungeonTemplateId::new(s.dungeon_id) == did);
                            if !(matches_key || matches_site_id || matches_tpl) {
                                return false;
                            }
                            if s.site_category == "Expedition" {
                                match s.expedition_instance_id {
                                    Some(exp_id) if accessible_exp_ids.contains(&exp_id) => {}
                                    _ => return false,
                                }
                            }
                            true
                        })
                        .map(|s| (s.site_id.clone(), s.probe_required, DVec3::from_array(s.position)))
                        .collect()
                })
                .unwrap_or_default()
        });
    candidate_sites.into_iter().find_map(|(site_id, probe_required, pos)| {
        if !probe_required {
            return Some(pos);
        }
        let scanned = ctx.db.with_snapshot(|snap| {
            snap.cosmic_signatures
                .get(&sys_id)
                .into_iter()
                .flatten()
                .any(|sig| {
                    sig.signature_id == site_id
                        && !sig.collapsed
                        && ctx.effective_signature_signal_strength(char_id, sys_id, sig) >= 1.0
                })
        });
        scanned.then_some(pos)
    })
}

/// Typed dungeon/escalation warp-target resolver (`PVE-095`, `PVE-096`).
/// Strictly queries only the requested identifier namespace so numeric overlaps between
/// `instance_id`, `room_id`, and `dungeon_id` never resolve to the wrong destination.
pub fn resolve_typed_dungeon_warp_target(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    target: DungeonWarpTarget<'_>,
) -> Result<Option<DVec3>, BridgeRpcError> {
    match target {
        DungeonWarpTarget::Escalation(esc_id) => {
            resolve_escalation_warp_target(ctx, char_id, sys_id, esc_id)
        }
        DungeonWarpTarget::Instance(inst_id) => {
            let candidate = ctx.db.with_snapshot(|snap| {
                snap.dungeon_runtime.get_instance(inst_id).and_then(|inst| {
                    (!instance_is_finished(inst)
                        && inst.solar_system_id == sys_id
                        && is_owner_or_fleet_member_in_snap(snap, inst.owner_char_id, char_id))
                    .then(|| {
                        (
                            inst.instance_id,
                            inst.dungeon_id,
                            inst.owner_char_id,
                            inst.category.clone(),
                            dungeon_instance_warp_outcome(inst),
                        )
                    })
                })
            });
            if let Some((iid, did, owner, cat, outcome)) = candidate {
                if is_candidate_instance_accessible(ctx, char_id, sys_id, iid, did, owner, &cat) {
                    return outcome.map(Some);
                }
            }
            Ok(None)
        }
        DungeonWarpTarget::Room(room_id) => {
            if room_id <= 0 {
                return Ok(None);
            }
            let candidates: Vec<(i64, u32, i64, String, Result<DVec3, BridgeRpcError>)> = ctx
                .db
                .with_snapshot(|snap| {
                    snap.dungeon_runtime
                        .instances
                        .values()
                        .filter(|inst| {
                            !instance_is_finished(inst)
                                && inst.solar_system_id == sys_id
                                && is_owner_or_fleet_member_in_snap(
                                    snap,
                                    inst.owner_char_id,
                                    char_id,
                                )
                        })
                        .filter_map(|inst| {
                            let room = inst.rooms.iter().find(|r| r.room_id == room_id)?;
                            let outcome = if room.gated {
                                Err(natural_phenomena_warp_err())
                            } else {
                                Ok(DVec3::from_array(room.position))
                            };
                            Some((
                                inst.instance_id,
                                inst.dungeon_id,
                                inst.owner_char_id,
                                inst.category.clone(),
                                outcome,
                            ))
                        })
                        .collect()
                });
            for (iid, did, owner, cat, outcome) in candidates {
                if is_candidate_instance_accessible(ctx, char_id, sys_id, iid, did, owner, &cat) {
                    return outcome.map(Some);
                }
            }
            Ok(None)
        }
        DungeonWarpTarget::Template(tpl_id) => {
            let candidates: Vec<(i64, u32, i64, String, Result<DVec3, BridgeRpcError>)> = ctx
                .db
                .with_snapshot(|snap| {
                    snap.dungeon_runtime
                        .instances
                        .values()
                        .filter(|inst| {
                            !instance_is_finished(inst)
                                && inst.solar_system_id == sys_id
                                && inst.typed_template_id() == tpl_id
                                && is_owner_or_fleet_member_in_snap(
                                    snap,
                                    inst.owner_char_id,
                                    char_id,
                                )
                        })
                        .map(|inst| {
                            (
                                inst.instance_id,
                                inst.dungeon_id,
                                inst.owner_char_id,
                                inst.category.clone(),
                                dungeon_instance_warp_outcome(inst),
                            )
                        })
                        .collect()
                });
            for (iid, did, owner, cat, outcome) in candidates {
                if is_candidate_instance_accessible(ctx, char_id, sys_id, iid, did, owner, &cat) {
                    return outcome.map(Some);
                }
            }
            if let Some(pos) = resolve_exploration_site_warp_target(
                ctx,
                char_id,
                sys_id,
                0,
                None,
                Some(tpl_id),
            ) {
                return Ok(Some(pos));
            }
            Ok(ops::resolve_special_site_warp_target_by_template(
                ctx,
                sys_id,
                tpl_id,
            ))
        }
        DungeonWarpTarget::SiteKey(key) => {
            let trimmed = key.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if let Some(rest) = trimmed.strip_prefix("DNG-INST-") {
                if let Ok(id) = rest.parse::<i64>() {
                    if id > 0 {
                        return resolve_typed_dungeon_warp_target(
                            ctx,
                            char_id,
                            sys_id,
                            DungeonWarpTarget::Instance(DungeonInstanceId::new(id)),
                        );
                    }
                }
                return Ok(None);
            }
            if let Some(rest) = trimmed.strip_prefix("DNG-ROOM-") {
                if let Ok(id) = rest.parse::<i64>() {
                    if id > 0 {
                        return resolve_typed_dungeon_warp_target(
                            ctx,
                            char_id,
                            sys_id,
                            DungeonWarpTarget::Room(id),
                        );
                    }
                }
                return Ok(None);
            }
            if let Some(rest) = trimmed
                .strip_prefix("DNG-TPL-")
                .or_else(|| trimmed.strip_prefix("DNG-TEMPLATE-"))
            {
                if let Ok(id) = rest.parse::<u32>() {
                    if id > 0 {
                        return resolve_typed_dungeon_warp_target(
                            ctx,
                            char_id,
                            sys_id,
                            DungeonWarpTarget::Template(DungeonTemplateId::new(id)),
                        );
                    }
                }
                return Ok(None);
            }
            if let Some(pos) =
                resolve_exploration_site_warp_target(ctx, char_id, sys_id, 0, Some(trimmed), None)
            {
                return Ok(Some(pos));
            }
            Ok(ops::resolve_fw_or_special_warp_target(
                ctx,
                sys_id,
                0,
                Some(trimmed),
            ))
        }
    }
}

/// Resolves warp-in coordinates for `"dungeon"` / `"location"` / `"epinstance"` and typed
/// `"dungeon_instance"` / `"dungeon_room"` / `"dungeon_template"` stuff types (`PVE-095`, `PVE-096`).
pub fn resolve_deadspace_or_escalation_warp_target(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    stuff_type: &str,
    target_id: i64,
    target_str_opt: Option<&str>,
) -> Result<Option<DVec3>, BridgeRpcError> {
    if stuff_type == "epinstance" {
        return resolve_typed_dungeon_warp_target(
            ctx,
            char_id,
            sys_id,
            DungeonWarpTarget::Escalation(EscalationInstanceId::new(target_id)),
        );
    }
    if stuff_type == "dungeon_instance" {
        return if target_id > 0 {
            resolve_typed_dungeon_warp_target(
                ctx,
                char_id,
                sys_id,
                DungeonWarpTarget::Instance(DungeonInstanceId::new(target_id)),
            )
        } else {
            Ok(None)
        };
    }
    if stuff_type == "dungeon_room" {
        return resolve_typed_dungeon_warp_target(
            ctx,
            char_id,
            sys_id,
            DungeonWarpTarget::Room(target_id),
        );
    }
    if stuff_type == "dungeon_template" {
        return match u32::try_from(target_id).ok().filter(|&v| v > 0) {
            Some(tid) => resolve_typed_dungeon_warp_target(
                ctx,
                char_id,
                sys_id,
                DungeonWarpTarget::Template(DungeonTemplateId::new(tid)),
            ),
            None => Ok(None),
        };
    }

    if matches!(stuff_type, "dungeon" | "location") {
        // Explicit namespace-prefixed string targets bypass flat integer matching entirely (`PVE-095`).
        if let Some(trimmed) = target_str_opt.map(str::trim).filter(|s| !s.is_empty()) {
            if trimmed.starts_with("DNG-INST-")
                || trimmed.starts_with("DNG-ROOM-")
                || trimmed.starts_with("DNG-TPL-")
                || trimmed.starts_with("DNG-TEMPLATE-")
            {
                return resolve_typed_dungeon_warp_target(
                    ctx,
                    char_id,
                    sys_id,
                    DungeonWarpTarget::SiteKey(trimmed),
                );
            }
        }

        let candidate_inst_id = (target_id > 0).then_some(DungeonInstanceId::new(target_id));
        let candidate_template_id =
            u32::try_from(target_id).ok().filter(|&v| v > 0).map(DungeonTemplateId::new);

        type CandidateRow = (u8, i64, u32, i64, String, Result<DVec3, BridgeRpcError>);
        let inst_candidates: Vec<CandidateRow> = ctx.db.with_snapshot(|snap| {
            let mut candidates = Vec::new();
            let is_eligible = |inst: &DungeonRuntimeInstance| {
                !instance_is_finished(inst)
                    && inst.solar_system_id == sys_id
                    && is_owner_or_fleet_member_in_snap(snap, inst.owner_char_id, char_id)
            };

            // Namespace 1: `DungeonInstanceId`
            if let Some(req_id) = candidate_inst_id {
                if let Some(inst) = snap.dungeon_runtime.get_instance(req_id) {
                    if is_eligible(inst) {
                        candidates.push((
                            1u8,
                            inst.instance_id,
                            inst.dungeon_id,
                            inst.owner_char_id,
                            inst.category.clone(),
                            dungeon_instance_warp_outcome(inst),
                        ));
                    }
                }
            }

            // Namespace 2: Room ID
            if target_id > 0 {
                for inst in snap.dungeon_runtime.instances.values() {
                    if !is_eligible(inst) {
                        continue;
                    }
                    if let Some(room) = inst.rooms.iter().find(|r| r.room_id == target_id) {
                        let outcome = if room.gated {
                            Err(natural_phenomena_warp_err())
                        } else {
                            Ok(DVec3::from_array(room.position))
                        };
                        candidates.push((
                            2u8,
                            inst.instance_id,
                            inst.dungeon_id,
                            inst.owner_char_id,
                            inst.category.clone(),
                            outcome,
                        ));
                    }
                }
            }

            // Namespace 3: `DungeonTemplateId` (`dungeon_id`)
            if let Some(tpl_id) = candidate_template_id {
                for inst in snap.dungeon_runtime.instances.values() {
                    if !is_eligible(inst) {
                        continue;
                    }
                    if inst.typed_template_id() == tpl_id {
                        candidates.push((
                            3u8,
                            inst.instance_id,
                            inst.dungeon_id,
                            inst.owner_char_id,
                            inst.category.clone(),
                            dungeon_instance_warp_outcome(inst),
                        ));
                    }
                }
            }
            candidates
        });

        let accessible: Vec<(u8, i64, Result<DVec3, BridgeRpcError>)> = inst_candidates
            .into_iter()
            .filter(|(_, inst_id, dungeon_id, owner_char_id, category, _)| {
                is_candidate_instance_accessible(
                    ctx,
                    char_id,
                    sys_id,
                    *inst_id,
                    *dungeon_id,
                    *owner_char_id,
                    category,
                )
            })
            .map(|(ns, inst_id, _, _, _, outcome)| (ns, inst_id, outcome))
            .collect();

        if !accessible.is_empty() {
            // `PVE-095`: fail closed instead of silently picking the wrong destination when a
            // flat integer collides across distinct namespaces targeting different instances.
            let distinct_namespaces: HashSet<u8> = accessible.iter().map(|(ns, _, _)| *ns).collect();
            let distinct_instances: HashSet<i64> = accessible.iter().map(|(_, iid, _)| *iid).collect();
            if distinct_namespaces.len() > 1 && distinct_instances.len() > 1 {
                let msg = format!(
                    "Warp target {target_id} matches multiple dungeon namespaces; specify DNG-INST-{target_id}, DNG-ROOM-{target_id}, or DNG-TPL-{target_id} under stuff_type 'dungeon' or 'location'"
                );
                return Err(BridgeRpcError::with_client_error(
                    "AmbiguousDungeonWarpTarget",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                ));
            }
            if let Some((_, _, outcome)) = accessible.into_iter().next() {
                return outcome.map(Some);
            }
        }

        if let Some(site_pos) = resolve_exploration_site_warp_target(
            ctx,
            char_id,
            sys_id,
            target_id,
            target_str_opt,
            candidate_template_id,
        ) {
            return Ok(Some(site_pos));
        }
        if let Some(pos) =
            ops::resolve_fw_or_special_warp_target(ctx, sys_id, target_id, target_str_opt)
        {
            return Ok(Some(pos));
        }
    }

    Ok(None)
}

/// Finds the active dungeon ID near `pos` in `sys_id` (both `DungeonRuntimeStore` and `PveExplorationRegistry`).
pub fn find_active_dungeon_id_at_position(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    pos: [f64; 3],
) -> Option<u32> {
    ops::find_active_dungeon_id_at_position(ctx, sys_id, pos)
}

/// Called on warp initiation (`CmdWarpToStuff`) to emit `OnExitingDungeon` when leaving an active dungeon pocket.
pub fn on_warp_start_leave_dungeon_if_needed(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    origin_pos: [f64; 3],
    dest_pos: [f64; 3],
) {
    let origin_did = find_active_dungeon_id_at_position(ctx, sys_id, origin_pos);
    let dest_did = find_active_dungeon_id_at_position(ctx, sys_id, dest_pos);
    if origin_did.is_some() && origin_did != dest_did {
        emit_exiting_dungeon_on_warp_if_present(ctx, char_id, sys_id, origin_pos);
    }
}

fn resolve_site_entry_at_pos(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    landed_pos: [f64; 3],
) -> Option<(String, Option<u32>, Option<String>, String)> {
    if let Some(site) = read_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system.get(&sys_id).and_then(|sites| {
            sites
                .iter()
                .find(|s| !s.cleared && dist3(landed_pos, s.position) <= POCKET_RADIUS_M)
                .map(|s| {
                    (
                        s.site_id.clone(),
                        Some(s.dungeon_id),
                        Some(s.dungeon_name.clone()),
                        s.site_category.clone(),
                    )
                })
        })
    }) {
        return Some(site);
    }
    ctx.db.with_snapshot(|snap| {
        if let Some(anoms) = snap.cosmic_anomalies.get(&sys_id) {
            for a in anoms {
                if !a.cleared && dist3(landed_pos, a.position) <= POCKET_RADIUS_M {
                    return Some((
                        a.anomaly_id.clone(),
                        None,
                        Some(a.name.clone()),
                        a.anomaly_type.clone(),
                    ));
                }
            }
        }
        if let Some(sigs) = snap.cosmic_signatures.get(&sys_id) {
            for s in sigs {
                if s.collapsed {
                    continue;
                }
                let sig_pos = crate::services::space_destiny::space_pochven_wormholes::pochven_wormhole_ball_position(
                    &ctx.sde, s,
                )
                .to_array();
                if dist3(landed_pos, sig_pos) <= POCKET_RADIUS_M
                    && ctx.effective_signature_signal_strength(char_id, sys_id, s) >= 1.0
                {
                    return Some((
                        s.signature_id.clone(),
                        None,
                        Some(s.type_name.clone()),
                        s.sig_group.clone(),
                    ));
                }
            }
        }
        None
    })
}

fn dispatch_site_entry_career_goals(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    site_id: &str,
    dungeon_id: Option<u32>,
    dungeon_name: Option<&str>,
    site_category: &str,
) {
    crate::quasar_gateway::isolate_side_effect("pve_dungeon_runtime.warp_arrival.career_site_entry", || {
        crate::services::quasar_career_goals::record_site_entry_career_goals(
            ctx,
            char_id,
            sys_id,
            site_id,
            dungeon_id,
            dungeon_name,
            site_category,
        );
    });
}

/// Called upon warp landing (`OnWarpFinished`) to materialize room entities and emit
/// `OnEnteringDungeonRoom` + `OnDistributionDungeonEntered` / `OnEscalatingPathDungeonEntered`.
pub async fn on_warp_landed_at_dungeon_pocket_if_present(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    landed_pos: [f64; 3],
) {
    if crate::services::pve_homefront_sites::on_homefront_warp_landed(
        ctx,
        char_id,
        sys_id,
        DVec3::from_array(landed_pos),
    )
    .await
    {
        return;
    }

    // Check if landing in a DungeonRuntimeInstance room
    let runtime_entry = read_dungeon_runtime_store(ctx, |store| {
        store.instances.values().find_map(|inst| {
            if instance_is_finished(inst)
                || inst.solar_system_id != sys_id
                || inst.category == "Flashpoint"
            {
                return None;
            }
            let (room_vec_idx, room) = inst
                .rooms
                .iter()
                .enumerate()
                .find(|(r_idx, r)| {
                    room_contains_pocket_pos(inst, *r_idx, r, landed_pos, POCKET_RADIUS_M)
                        || (*r_idx == 0
                            && inst
                                .entry_gate_pos
                                .is_some_and(|ep| dist3(landed_pos, ep) <= POCKET_RADIUS_M))
                })?;
            let behind_unentered_gate = !room.entered
                && (room.gated
                    || (room_vec_idx == 0
                        && (inst.entry_gate_pos.is_some()
                            || inst.entry_gate_ball_id.is_some())));
            Some((
                inst.instance_id,
                inst.dungeon_id,
                inst.category.clone(),
                inst.dungeon_name.clone(),
                room.room_index,
                room_vec_idx,
                room.room_id,
                room.position,
                inst.rooms.len(),
                inst.created_unix,
                behind_unentered_gate,
            ))
        })
    });

    if let Some((
        inst_id,
        dungeon_id,
        category,
        dungeon_name,
        room_idx,
        room_vec_idx,
        room_id,
        room_pos,
        total_rooms,
        created_unix,
        behind_unentered_gate,
    )) = runtime_entry
    {
        if room_vec_idx > 0 && behind_unentered_gate {
            return;
        }
        let mut esc_instance_id = None;
        if matches!(category.as_str(), "Expedition" | "Escalation") {
            let (ro_esc_id, needs_mark) = read_pve_exploration_reg(ctx, |reg| {
                let mut found_id = None;
                let mut missing = false;
                if let Some(list) = reg.escalations_by_char.get(&char_id) {
                    for esc in list {
                        if esc.destination_solar_system_id == sys_id
                            && esc.expedition_dungeon_id == dungeon_id
                        {
                            found_id = Some(esc.instance_id);
                            if !esc.dungeons_entered.contains(&dungeon_id) {
                                missing = true;
                            }
                        }
                    }
                }
                (found_id, missing)
            });
            esc_instance_id = ro_esc_id;
            if needs_mark {
                with_pve_exploration_reg(ctx, |reg| {
                    if let Some(list) = reg.escalations_by_char.get_mut(&char_id) {
                        for esc in list.iter_mut() {
                            if esc.destination_solar_system_id == sys_id
                                && esc.expedition_dungeon_id == dungeon_id
                            {
                                esc_instance_id = Some(esc.instance_id);
                                if !esc.dungeons_entered.contains(&dungeon_id) {
                                    esc.dungeons_entered.push(dungeon_id);
                                }
                            }
                        }
                    }
                });
            }
        }
        if materialize_dungeon_room_entities(ctx, sys_id, inst_id, room_vec_idx)
            .await
            .is_ok()
            && !behind_unentered_gate
        {
            on_dungeon_room_entered(ctx, sys_id, inst_id, room_vec_idx, char_id).await;
        }
        let expiry_ft = unix_to_filetime_ticks(created_unix.saturating_add(86_400));
        emit_dungeon_progression_notifications(
            ctx,
            char_id,
            sys_id,
            &category,
            &dungeon_name,
            i64::from(dungeon_id),
            esc_instance_id.unwrap_or(inst_id),
            room_id,
            room_pos,
            room_idx as u8,
            total_rooms.max(1) as u8,
            false,
            expiry_ft,
        );
        if !matches!(category.as_str(), "Mission" | "Homefront") {
            let (site_id, did, dname, cat) = match resolve_site_entry_at_pos(ctx, char_id, sys_id, landed_pos) {
                Some((sid, did_opt, name_opt, sig_cat)) => {
                    let effective_cat = if category == "Deadspace" { sig_cat } else { category.clone() };
                    (sid, Some(dungeon_id).or(did_opt), Some(dungeon_name.clone()).or(name_opt), effective_cat)
                }
                None => (format!("DNG-{inst_id}"), Some(dungeon_id), Some(dungeon_name.clone()), category.clone()),
            };
            dispatch_site_entry_career_goals(ctx, char_id, sys_id, &site_id, did, dname.as_deref(), &cat);
        }
        return;
    }

    // Check if landing in a PveExplorationRegistry site pocket (read-pure unless escalation needs marking: `PVE-093`).
    let (site_entry, needs_esc_mark) = read_pve_exploration_reg(ctx, |reg| {
        let found = reg.sites_by_system.get(&sys_id).and_then(|sites| {
            sites
                .iter()
                .find(|s| !s.cleared && dist3(landed_pos, s.position) <= POCKET_RADIUS_M)
                .map(|s| {
                    (
                        s.site_id.clone(),
                        s.dungeon_id,
                        s.site_category.clone(),
                        s.dungeon_name.clone(),
                        s.position,
                        s.current_wave,
                        s.total_waves,
                        s.created_unix,
                        s.lifetime_seconds,
                        s.expedition_instance_id,
                    )
                })
        });
        let mark = found
            .as_ref()
            .is_some_and(|(_, did, _, _, _, _, _, _, _, exp_inst_opt)| {
                reg.escalations_by_char.get(&char_id).is_some_and(|list| {
                    list.iter().any(|esc| {
                        (exp_inst_opt == &Some(esc.instance_id)
                            || (esc.destination_solar_system_id == sys_id
                                && esc.expedition_dungeon_id == *did))
                            && !esc.dungeons_entered.contains(did)
                    })
                })
            });
        (found, mark)
    });
    if needs_esc_mark {
        if let Some((_, did, _, _, _, _, _, _, _, exp_inst_opt)) = &site_entry {
            with_pve_exploration_reg(ctx, |reg| {
                if let Some(list) = reg.escalations_by_char.get_mut(&char_id) {
                    for esc in list.iter_mut() {
                        if (exp_inst_opt == &Some(esc.instance_id)
                            || (esc.destination_solar_system_id == sys_id
                                && esc.expedition_dungeon_id == *did))
                            && !esc.dungeons_entered.contains(did)
                        {
                            esc.dungeons_entered.push(*did);
                        }
                    }
                }
            });
        }
    }

    if let Some((site_id, did, category, dungeon_name, site_pos, cur_wave, total_waves, created_unix, lifetime_sec, exp_inst_opt)) =
        site_entry
    {
        let life = if lifetime_sec == 0 { 86_400 } else { lifetime_sec };
        let expiry_ft = unix_to_filetime_ticks(created_unix.saturating_add(life));
        let fallback_room_id = i64::from(did.max(1)) * 100 + i64::from(cur_wave);
        emit_dungeon_progression_notifications(
            ctx,
            char_id,
            sys_id,
            &category,
            &dungeon_name,
            i64::from(did),
            exp_inst_opt.unwrap_or(fallback_room_id),
            fallback_room_id,
            site_pos,
            cur_wave,
            total_waves,
            false,
            expiry_ft,
        );
        dispatch_site_entry_career_goals(
            ctx,
            char_id,
            sys_id,
            &site_id,
            Some(did),
            Some(&dungeon_name),
            &category,
        );
        return;
    }

    if let Some((site_id, did_opt, dname_opt, cat)) = resolve_site_entry_at_pos(ctx, char_id, sys_id, landed_pos) {
        dispatch_site_entry_career_goals(
            ctx,
            char_id,
            sys_id,
            &site_id,
            did_opt,
            dname_opt.as_deref(),
            &cat,
        );
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct MaterializedDungeonRoomEntities {
    pub object_ids: Vec<i64>,
    pub npc_ids: Vec<i64>,
    pub next_gate_id: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct NpcSpawnOrder {
    pub(crate) ball_id: i64,
    pub(crate) type_id: u32,
    pub(crate) group_id: u8,
    pub(crate) pos: [f64; 3],
    pub(crate) custom_name: Option<String>,
    pub(crate) destructible: bool,
    pub(crate) bounty_isk_override: Option<i64>,
}

pub(crate) fn npc_spawn_position(
    room_pos: [f64; 3],
    grp_idx: usize,
    spawn_index: usize,
    offset_m: Option<[i64; 3]>,
) -> [f64; 3] {
    if let Some([x, y, z]) = offset_m {
        [
            room_pos[0] + x as f64,
            room_pos[1] + y as f64,
            room_pos[2] + z as f64,
        ]
    } else {
        let angle = ((grp_idx as f64) * 1.1) + ((spawn_index as f64) * 0.9);
        let dist = 8_000.0 + ((spawn_index as f64) * 1_500.0);
        [
            room_pos[0] + angle.cos() * dist,
            room_pos[1],
            room_pos[2] + angle.sin() * dist,
        ]
    }
}

pub(crate) fn plan_npc_group_spawns_in_snap(
    snap: &mut WorldStateSnapshot,
    room: &mut DungeonRuntimeRoom,
    grp_idx: usize,
    now_unix: u64,
    out_orders: &mut Vec<NpcSpawnOrder>,
) {
    let entries = room.npc_groups[grp_idx].effective_entries();
    if entries.is_empty() {
        let g = &mut room.npc_groups[grp_idx];
        g.spawned = true;
        g.cleared = true;
        return;
    }
    let total_npcs: usize = entries.iter().map(|e| e.count.max(1)).sum();
    let alloc_ids: Vec<i64> = (0..total_npcs).map(|_| snap.alloc_entity_id()).collect();
    let room_pos = room.position;
    let spawned_gid = room.npc_groups[grp_idx].group_id;
    let mut spawned_any = false;
    {
        let grp = &mut room.npc_groups[grp_idx];
        grp.spawned = true;
        grp.cleared = false;
        grp.spawn_count = grp.spawn_count.saturating_add(1);
        grp.spawn_started_unix = Some(now_unix);

        let base_spawn_idx = usize::try_from(grp.kills_recorded)
            .unwrap_or(0)
            .saturating_add(grp.npc_ball_ids.len());
        let mut id_iter = alloc_ids.into_iter();
        let mut spawn_idx = 0usize;
        for entry in entries {
            let count = entry.count.max(1);
            for sub_idx in 0..count {
                let Some(npc_id) = id_iter.next() else {
                    break;
                };
                let offset_m = entry.relative_offsets_m.get(sub_idx).copied();
                let cur_spawn_idx = base_spawn_idx + spawn_idx;
                let pos = npc_spawn_position(room_pos, grp_idx, cur_spawn_idx, offset_m);
                let destructible = entry.destructible.unwrap_or(true);
                spawn_idx += 1;
                spawned_any = true;
                grp.npc_ball_ids.push(npc_id);
                grp.npc_ball_meta.insert(
                    npc_id,
                    DungeonSpawnedNpcMeta {
                        type_id: entry.type_id,
                        offset_m,
                        custom_loot: entry.custom_loot,
                        destructible,
                        spawn_index: cur_spawn_idx,
                    },
                );
                if let Some(ref tag) = entry.tag {
                    grp.npc_ball_tags.insert(npc_id, tag.clone());
                }
                if let Some(ref name) = entry.custom_name {
                    grp.npc_ball_names.insert(npc_id, name.clone());
                }
                if let Some(bounty) = entry.bounty_isk_override {
                    grp.npc_ball_bounties.insert(npc_id, bounty);
                }
                out_orders.push(NpcSpawnOrder {
                    ball_id: npc_id,
                    type_id: entry.type_id,
                    group_id: grp.group_id,
                    pos,
                    custom_name: entry.custom_name.clone(),
                    destructible,
                    bounty_isk_override: entry.bounty_isk_override,
                });
            }
        }
    }
    if spawned_any {
        room.cleared = false;
        triggers::clear_latches_for_spawned_group(room, spawned_gid);
    }
}

fn build_object_ball(
    ball_id: i64,
    type_id: u32,
    pos: [f64; 3],
    radius: f64,
) -> (eve_destiny::Ball, u32) {
    let tid = if type_id > 0 {
        type_id
    } else {
        DEFAULT_CONTAINER_TYPE_ID
    };
    let mut ball = make_site_npc_ball(ball_id, tid, DVec3::from_array(pos));
    ball.radius = radius.max(100.0);
    (ball, tid)
}

pub(crate) async fn spawn_object_ball(
    sys_handle: &crate::system_actor::SystemHandle,
    sde: &eve_sde::SdeRegistry,
    ball_id: i64,
    type_id: u32,
    pos: [f64; 3],
    radius: f64,
    destructible: bool,
) {
    let (ball, tid) = build_object_ball(ball_id, type_id, pos, radius);
    if destructible {
        let cs = crate::services::pve_dungeon_runtime_hooks::build_destructible_object_combat_state(sde, tid);
        let _ = sys_handle.spawn_ball_with_combat(ball, cs).await;
    } else {
        let _ = sys_handle.spawn_ball(ball).await;
    }
}

pub(crate) fn spawn_object_ball_sync(
    sys_handle: &crate::system_actor::SystemHandle,
    sde: &eve_sde::SdeRegistry,
    ball_id: i64,
    type_id: u32,
    pos: [f64; 3],
    radius: f64,
    destructible: bool,
) {
    let (ball, tid) = build_object_ball(ball_id, type_id, pos, radius);
    if destructible {
        let cs = crate::services::pve_dungeon_runtime_hooks::build_destructible_object_combat_state(sde, tid);
        let _ = sys_handle.spawn_ball_with_combat_sync(ball, cs);
    } else {
        let _ = sys_handle.spawn_ball_sync(ball);
    }
}

pub(crate) async fn spawn_dungeon_object_order(
    sys_handle: &crate::system_actor::SystemHandle,
    sde: &eve_sde::SdeRegistry,
    order: &actions::ObjectSpawnOrder,
) {
    if order.is_asteroid {
        let (ast, ball) = crate::services::pve_dungeon_runtime_hooks::build_dungeon_asteroid_ball_and_state(
            sde,
            order.ball_id,
            order.type_id,
            order.position,
            order.radius,
            order.ore_initial_quantity,
            order.ore_remaining_units,
        );
        let _ = sys_handle.spawn_asteroid(ast, ball).await;
    } else {
        spawn_object_ball(
            sys_handle,
            sde,
            order.ball_id,
            order.type_id,
            order.position,
            order.radius,
            order.destructible,
        )
        .await;
    }
}

pub(crate) fn spawn_dungeon_object_order_sync(
    sys_handle: &crate::system_actor::SystemHandle,
    sde: &eve_sde::SdeRegistry,
    order: &actions::ObjectSpawnOrder,
) {
    if order.is_asteroid {
        let (ast, ball) = crate::services::pve_dungeon_runtime_hooks::build_dungeon_asteroid_ball_and_state(
            sde,
            order.ball_id,
            order.type_id,
            order.position,
            order.radius,
            order.ore_initial_quantity,
            order.ore_remaining_units,
        );
        sys_handle.try_spawn_asteroid(ast, ball);
    } else {
        spawn_object_ball_sync(
            sys_handle,
            sde,
            order.ball_id,
            order.type_id,
            order.position,
            order.radius,
            order.destructible,
        );
    }
}

fn build_gate_ball(
    ball_id: i64,
    pos: [f64; 3],
    gate_type_id: Option<u32>,
) -> eve_destiny::Ball {
    let tid = gate_type_id
        .filter(|&id| id > 0)
        .unwrap_or(ACCELERATION_GATE_TYPE_ID);
    let mut ball = make_site_npc_ball(ball_id, tid, DVec3::from_array(pos));
    ball.radius = 1_500.0;
    ball
}

pub(crate) async fn spawn_gate_ball(
    sys_handle: &crate::system_actor::SystemHandle,
    ball_id: i64,
    pos: [f64; 3],
    gate_type_id: Option<u32>,
) {
    let ball = build_gate_ball(ball_id, pos, gate_type_id);
    let _ = sys_handle.spawn_ball(ball).await;
}

pub(crate) fn spawn_gate_ball_sync(
    sys_handle: &crate::system_actor::SystemHandle,
    ball_id: i64,
    pos: [f64; 3],
    gate_type_id: Option<u32>,
) {
    let ball = build_gate_ball(ball_id, pos, gate_type_id);
    let _ = sys_handle.spawn_ball_sync(ball);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_container_and_loot_in_snap(
    snap: &mut WorldStateSnapshot,
    sys_id: SolarSystemId,
    container_ball_id: i64,
    container_type_id: u32,
    position: [f64; 3],
    loot_items: &[(u32, i32)],
    owner_char_id: i64,
    locked: bool,
) {
    let cont_owner = if owner_char_id > 0 {
        owner_char_id
    } else {
        500_010
    };
    let tid = if container_type_id > 0 {
        container_type_id
    } else {
        DEFAULT_CONTAINER_TYPE_ID
    };
    snap.item_positions.insert(container_ball_id, position);
    snap.items
        .entry(container_ball_id)
        .or_insert_with(|| InventoryItemRecord {
            item_id: container_ball_id,
            type_id: tid,
            owner_id: cont_owner,
            location_id: i64::from(sys_id),
            flag: if locked {
                InventoryFlag::Locked
            } else {
                InventoryFlag::Hangar
            },
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        });
    for &(loot_tid, loot_qty) in loot_items {
        let lid = snap.alloc_entity_id();
        snap.items.insert(
            lid,
            InventoryItemRecord {
                item_id: lid,
                type_id: loot_tid,
                owner_id: cont_owner,
                location_id: container_ball_id,
                flag: InventoryFlag::Cargo,
                quantity: loot_qty.max(1),
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    }
}

pub(crate) fn cleanup_instance_containers_in_snap(
    snap: &mut WorldStateSnapshot,
    ball_ids: &[i64],
) {
    if ball_ids.is_empty() {
        return;
    }
    let id_set: HashSet<i64> = ball_ids.iter().copied().collect();
    snap.items
        .retain(|item_id, rec| !id_set.contains(item_id) && !id_set.contains(&rec.location_id));
    for bid in &id_set {
        snap.item_positions.remove(bid);
        snap.sp6_lifecycle.space_object_meta.remove(bid);
        snap.kv_mut(eve_db::Ns::ContainerUnlockedChar)
            .clear_entity(*bid);
    }
}

pub(crate) fn has_unlooted_containers_in_snap(
    snap: &WorldStateSnapshot,
    inst: &DungeonRuntimeInstance,
) -> bool {
    let live_containers: HashSet<i64> = inst
        .rooms
        .iter()
        .flat_map(|r| r.objects.iter())
        .filter(|o| {
            (o.is_container || o.is_hackable)
                && (!o.is_hackable || o.hacked)
                && !crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(o)
                && o.spawned
                && !o.destroyed
                && o.ball_id > 0
        })
        .map(|o| o.ball_id)
        .collect();
    if live_containers.is_empty() {
        return false;
    }
    snap.items
        .values()
        .any(|it| it.quantity > 0 && live_containers.contains(&it.location_id))
}

pub(crate) fn collect_all_room_gate_ids(room: &DungeonRuntimeRoom) -> Vec<i64> {
    let mut out = Vec::new();
    if let Some(gid) = room.gate_ball_id {
        out.push(gid);
    }
    for link in &room.gate_links {
        if let Some(gid) = link.gate_ball_id {
            if !out.contains(&gid) {
                out.push(gid);
            }
        }
    }
    out
}

pub(crate) type DungeonRoomMaterializePlan = (
    Vec<(i64, [f64; 3], Option<u32>)>,
    Vec<actions::ObjectSpawnOrder>,
    Vec<NpcSpawnOrder>,
    Vec<i64>,
    Vec<i64>,
    Option<i64>,
    bool,
);

pub(crate) fn plan_materialize_dungeon_room_in_snap(
    snap: &mut WorldStateSnapshot,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
    now_unix: u64,
) -> Result<DungeonRoomMaterializePlan, BridgeRpcError> {
    let mut inst = snap
        .dungeon_runtime
        .instances
        .remove(&instance_id)
        .ok_or_else(|| BridgeRpcError::user_error("DungeonInstanceNotFound"))?;
    if instance_is_finished(&inst) {
        snap.dungeon_runtime.instances.insert(instance_id, inst);
        return Err(BridgeRpcError::user_error("DungeonAlreadyCompleted"));
    }
    if inst.rooms.get(room_vec_idx).is_none() {
        snap.dungeon_runtime.instances.insert(instance_id, inst);
        return Err(BridgeRpcError::user_error("DungeonRoomNotFound"));
    }
    let was_room_spawned = inst.rooms[room_vec_idx].spawned;
    let total_rooms = inst.rooms.len();
    let owner_char_id = inst.owner_char_id;

    let mut gate_plans: Vec<(i64, [f64; 3], Option<u32>)> = Vec::new();
    let mut obj_plans: Vec<actions::ObjectSpawnOrder> = Vec::new();
    let mut npc_plans: Vec<NpcSpawnOrder> = Vec::new();
    let mut obj_ids: Vec<i64> = Vec::new();
    let mut npc_ids: Vec<i64> = Vec::new();

    if room_vec_idx == 0 {
        if let Some(ep) = inst.entry_gate_pos {
            let first_eg = inst.entry_gate_ball_id.is_none() || !was_room_spawned;
            let eg_id = inst
                .entry_gate_ball_id
                .unwrap_or_else(|| snap.alloc_entity_id());
            inst.entry_gate_ball_id = Some(eg_id);
            if first_eg {
                gate_plans.push((eg_id, ep, None));
            }
        }
    }

    let obj_len = inst.rooms[room_vec_idx].objects.len();
    for oi in 0..obj_len {
        let (skip_obj, is_ast, needs_cont, locked, init_u, rem_u, bid, tid, pos, radius, destructible, newly_spawned, loot_items) = {
            let obj = &mut inst.rooms[room_vec_idx].objects[oi];
            if obj.destroyed || (obj.spawn_on_trigger && !obj.spawned) {
                (true, false, false, false, 0, 0, obj.ball_id, 0, [0.0; 3], 0.0, false, false, Vec::new())
            } else {
                let is_ast = crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(obj);
                if is_ast {
                    let (init_u, rem_u) =
                        crate::services::pve_dungeon_runtime_hooks::resolve_dungeon_asteroid_units(obj);
                    if rem_u == 0 {
                        obj.destroyed = true;
                        (true, true, false, false, init_u, 0, obj.ball_id, 0, [0.0; 3], 0.0, false, false, Vec::new())
                    } else {
                        if obj.ball_id <= 0 {
                            obj.ball_id = snap.alloc_entity_id();
                        }
                        obj.ore_initial_quantity = init_u;
                        let newly_spawned = !obj.spawned;
                        if newly_spawned {
                            obj.spawned = true;
                        }
                        (
                            false,
                            true,
                            false,
                            false,
                            init_u,
                            rem_u,
                            obj.ball_id,
                            obj.type_id,
                            obj.position,
                            obj.radius,
                            false,
                            newly_spawned,
                            Vec::new(),
                        )
                    }
                } else {
                    if obj.ball_id <= 0 {
                        obj.ball_id = snap.alloc_entity_id();
                    }
                    let newly_spawned = !obj.spawned;
                    if newly_spawned {
                        obj.spawned = true;
                    }
                    let is_cont = obj.is_container || obj.is_hackable;
                    (
                        false,
                        false,
                        newly_spawned && is_cont,
                        obj.is_hackable && !obj.hacked,
                        0,
                        0,
                        obj.ball_id,
                        obj.type_id,
                        obj.position,
                        obj.radius,
                        obj.destructible,
                        newly_spawned,
                        if newly_spawned && is_cont {
                            obj.loot_items.clone()
                        } else {
                            Vec::new()
                        },
                    )
                }
            }
        };
        if skip_obj {
            continue;
        }
        obj_ids.push(bid);
        if is_ast {
            if newly_spawned || !snap.asteroids.contains_key(&bid) {
                crate::services::pve_dungeon_runtime_hooks::insert_dungeon_asteroid_in_snap(
                    snap, sys_id, bid, tid, pos, radius, init_u, rem_u,
                );
            }
            if !was_room_spawned || newly_spawned {
                obj_plans.push(actions::ObjectSpawnOrder {
                    ball_id: bid,
                    type_id: tid,
                    position: pos,
                    radius,
                    destructible: false,
                    is_asteroid: true,
                    ore_initial_quantity: init_u,
                    ore_remaining_units: rem_u,
                });
            }
        } else {
            if needs_cont && !snap.items.contains_key(&bid) {
                insert_container_and_loot_in_snap(
                    snap,
                    sys_id,
                    bid,
                    tid,
                    pos,
                    &loot_items,
                    owner_char_id,
                    locked,
                );
            }
            if !was_room_spawned || newly_spawned {
                obj_plans.push(actions::ObjectSpawnOrder {
                    ball_id: bid,
                    type_id: tid,
                    position: pos,
                    radius,
                    destructible,
                    ..Default::default()
                });
            }
        }
    }

    let has_gate_links = !inst.rooms[room_vec_idx].gate_links.is_empty();
    if has_gate_links {
        let gl_len = inst.rooms[room_vec_idx].gate_links.len();
        for gi in 0..gl_len {
            let need_id = inst.rooms[room_vec_idx].gate_links[gi]
                .gate_ball_id
                .is_none();
            let allocated = need_id.then(|| snap.alloc_entity_id());
            let room = &mut inst.rooms[room_vec_idx];
            let gl = &mut room.gate_links[gi];
            if let Some(new_gid) = allocated {
                gl.gate_ball_id = Some(new_gid);
            }
            let newly_spawned = !gl.spawned;
            if newly_spawned {
                gl.spawned = true;
            }
            if room.gate_ball_id.is_none() {
                room.gate_ball_id = gl.gate_ball_id;
            }
            if newly_spawned || !was_room_spawned {
                if let Some(gid) = gl.gate_ball_id {
                    gate_plans.push((gid, gl.gate_position, gl.gate_type_id));
                }
            }
        }
    } else if room_vec_idx + 1 < total_rooms {
        let need_id = inst.rooms[room_vec_idx].gate_ball_id.is_none();
        let allocated = need_id.then(|| snap.alloc_entity_id());
        let room = &mut inst.rooms[room_vec_idx];
        if let Some(new_gid) = allocated {
            room.gate_ball_id = Some(new_gid);
        }
        if let Some(gid) = room.gate_ball_id {
            if allocated.is_some() || !was_room_spawned {
                let gate_pos = [
                    room.position[0] + 5_000.0,
                    room.position[1],
                    room.position[2],
                ];
                gate_plans.push((gid, gate_pos, None));
            }
        }
    }

    let grp_len = inst.rooms[room_vec_idx].npc_groups.len();
    for g_idx in 0..grp_len {
        let should_spawn = {
            let g = &inst.rooms[room_vec_idx].npc_groups[g_idx];
            g.spawn_immediately && !g.spawned && !g.cleared
        };
        if should_spawn {
            plan_npc_group_spawns_in_snap(
                snap,
                &mut inst.rooms[room_vec_idx],
                g_idx,
                now_unix,
                &mut npc_plans,
            );
        }
        npc_ids.extend(inst.rooms[room_vec_idx].npc_groups[g_idx].npc_ball_ids.iter().copied());
    }

    let room = &mut inst.rooms[room_vec_idx];
    room.spawned = true;
    let gate_id_opt = room
        .gate_ball_id
        .or_else(|| room.gate_links.first().and_then(|gl| gl.gate_ball_id));

    snap.dungeon_runtime.instances.insert(instance_id, inst);
    crate::services::agents_missions::agents_missions_dungeon::sync_mission_from_dungeon_in_snap(
        snap,
        instance_id,
    );

    Ok((
        gate_plans,
        obj_plans,
        npc_plans,
        obj_ids,
        npc_ids,
        gate_id_opt,
        was_room_spawned,
    ))
}

/// Materializes a room's objects, acceleration gate, and immediate NPC groups into the system ballpark.
struct PreparedRoomMaterialization {
    gate_plans: Vec<(i64, [f64; 3], Option<u32>)>,
    obj_plans: Vec<actions::ObjectSpawnOrder>,
    npc_plans: Vec<NpcSpawnOrder>,
    obj_ids: Vec<i64>,
    npc_ids: Vec<i64>,
    gate_id_opt: Option<i64>,
    already_spawned: bool,
}

fn prepare_materialize_dungeon_room_entities(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
) -> Result<PreparedRoomMaterialization, BridgeRpcError> {
    let now_unix = ctx.now_unix();
    let (gate_plans, obj_plans, npc_plans, obj_ids, npc_ids, gate_id_opt, already_spawned) =
        ctx.db.try_with_mut_snapshot(|snap| {
            plan_materialize_dungeon_room_in_snap(snap, sys_id, instance_id, room_vec_idx, now_unix)
        })?;

    Ok(PreparedRoomMaterialization {
        gate_plans,
        obj_plans,
        npc_plans,
        obj_ids,
        npc_ids,
        gate_id_opt,
        already_spawned,
    })
}

fn system_not_loaded_err(sys_id: SolarSystemId) -> BridgeRpcError {
    let msg = format!("Solar system {sys_id} is not loaded");
    BridgeRpcError::with_client_error(
        "SystemNotLoaded",
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

/// Leaves `room.entered = false` (`I1`) until `on_dungeon_room_entered` marks pilot arrival.
pub(crate) async fn materialize_dungeon_room_entities(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
) -> Result<MaterializedDungeonRoomEntities, BridgeRpcError> {
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(system_not_loaded_err(sys_id));
    };
    let prep = prepare_materialize_dungeon_room_entities(ctx, sys_id, instance_id, room_vec_idx)?;
    for (ball_id, pos, gate_type_id) in prep.gate_plans {
        spawn_gate_ball(&sys_handle, ball_id, pos, gate_type_id).await;
    }
    for order in &prep.obj_plans {
        spawn_dungeon_object_order(&sys_handle, &ctx.sde, order).await;
    }
    if !prep.npc_plans.is_empty() {
        actions::spawn_dungeon_npc_orders(
            actions::DungeonRuntimeDeps::from_ctx(ctx),
            sys_id,
            &sys_handle,
            prep.npc_plans,
        )
        .await;
    }
    if prep.already_spawned {
        let _ = reconcile_and_rematerialize_dungeon_instance(ctx, sys_id, instance_id).await;
    }

    Ok(MaterializedDungeonRoomEntities {
        object_ids: prep.obj_ids,
        npc_ids: prep.npc_ids,
        next_gate_id: prep.gate_id_opt,
    })
}

pub(crate) fn materialize_dungeon_room_entities_sync(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
) -> Result<MaterializedDungeonRoomEntities, BridgeRpcError> {
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(system_not_loaded_err(sys_id));
    };
    let prep = prepare_materialize_dungeon_room_entities(ctx, sys_id, instance_id, room_vec_idx)?;
    for (ball_id, pos, gate_type_id) in prep.gate_plans {
        spawn_gate_ball_sync(&sys_handle, ball_id, pos, gate_type_id);
    }
    for order in &prep.obj_plans {
        spawn_dungeon_object_order_sync(&sys_handle, &ctx.sde, order);
    }
    if !prep.npc_plans.is_empty() {
        actions::spawn_dungeon_npc_orders_sync(
            actions::DungeonRuntimeDeps::from_ctx(ctx),
            sys_id,
            &sys_handle,
            prep.npc_plans,
        );
    }
    if prep.already_spawned {
        let _ = reconcile_and_rematerialize_dungeon_instance_sync(ctx, sys_id, instance_id);
    }

    Ok(MaterializedDungeonRoomEntities {
        object_ids: prep.obj_ids,
        npc_ids: prep.npc_ids,
        next_gate_id: prep.gate_id_opt,
    })
}

/// Marks a dungeon room as entered (`I1`), records pilot attribution (`last_actor_char_id`),
/// and retroactively evaluates any `OnKill`/room-clear progression for NPCs destroyed prior to entry.
pub async fn on_dungeon_room_entered(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
    char_id: i64,
) {
    triggers::on_dungeon_room_entered_impl(
        actions::DungeonRuntimeDeps::from_ctx(ctx),
        sys_id,
        instance_id,
        room_vec_idx,
        char_id,
    )
    .await;
}

fn collect_rematerialize_dungeon_instance_plans(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    instance_id: i64,
    contains_ball: impl Fn(i64) -> bool,
) -> (
    Vec<(i64, [f64; 3], Option<u32>)>,
    Vec<actions::ObjectSpawnOrder>,
    Vec<NpcSpawnOrder>,
) {
    let Some(inst) = snap.dungeon_runtime.instances.get(&instance_id) else {
        return (Vec::new(), Vec::new(), Vec::new());
    };
    if inst.despawned || inst.solar_system_id != sys_id || inst.category == "Flashpoint" {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let mut gates: Vec<(i64, [f64; 3], Option<u32>)> = Vec::new();
    let mut objs = Vec::new();
    let mut npcs = Vec::new();

    if !instance_is_finished(inst) {
        if let (Some(eg_id), Some(eg_pos)) = (inst.entry_gate_ball_id, inst.entry_gate_pos) {
            if !contains_ball(eg_id) {
                gates.push((eg_id, eg_pos, None));
            }
        }
    }

    for r in &inst.rooms {
        if !r.spawned {
            continue;
        }
        if !instance_is_finished(inst) {
            if !r.gate_links.is_empty() {
                for gl in &r.gate_links {
                    if gl.spawned {
                        if let Some(gid) = gl.gate_ball_id {
                            if !contains_ball(gid) {
                                gates.push((gid, gl.gate_position, gl.gate_type_id));
                            }
                        }
                    }
                }
            } else if let Some(gid) = r.gate_ball_id {
                if !contains_ball(gid) {
                    gates.push((gid, [r.position[0] + 5_000.0, r.position[1], r.position[2]], None));
                }
            }
        }

        for o in &r.objects {
            let pos = snap.item_positions.get(&o.ball_id).copied().unwrap_or(o.position);
            let is_ast = crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(o);
            let (init_u, rem_u) = if is_ast {
                crate::services::pve_dungeon_runtime_hooks::resolve_dungeon_asteroid_units(o)
            } else {
                (0, 0)
            };
            let asteroid_alive = !is_ast || rem_u > 0;
            let needs_ball = o.spawned
                && !o.destroyed
                && o.ball_id > 0
                && asteroid_alive
                && (!instance_is_finished(inst) || o.is_container || o.is_hackable)
                && !contains_ball(o.ball_id);
            if needs_ball {
                objs.push(actions::ObjectSpawnOrder {
                    ball_id: o.ball_id,
                    type_id: o.type_id,
                    position: pos,
                    radius: o.radius,
                    destructible: !is_ast && o.destructible,
                    is_asteroid: is_ast,
                    ore_initial_quantity: init_u,
                    ore_remaining_units: rem_u,
                });
            }
        }

        if !instance_is_finished(inst) {
            for (g_idx, g) in r.npc_groups.iter().enumerate() {
                if !g.spawned || g.cleared {
                    continue;
                }
                let entries = g.effective_entries();
                let expanded: Vec<(&DungeonNpcSpawnEntry, usize)> = entries
                    .iter()
                    .flat_map(|e| (0..e.count.max(1)).map(move |sub_i| (e, sub_i)))
                    .collect();
                for (idx, &npc_id) in g.npc_ball_ids.iter().enumerate() {
                    if npc_id <= 0 || contains_ball(npc_id) {
                        continue;
                    }
                    let meta_opt = g.npc_ball_meta.get(&npc_id);
                    let pair = meta_opt
                        .is_none()
                        .then(|| expanded.get(idx).or_else(|| expanded.first()).copied())
                        .flatten();
                    let type_id = meta_opt
                        .map(|m| m.type_id)
                        .or_else(|| pair.map(|(e, _)| e.type_id))
                        .unwrap_or(16_981);
                    let (spawn_idx, offset_m, destructible) = if let Some(m) = meta_opt {
                        (m.spawn_index, m.offset_m, m.destructible)
                    } else {
                        (
                            idx,
                            pair.and_then(|(e, sub_i)| e.relative_offsets_m.get(sub_i).copied()),
                            pair.is_none_or(|(e, _)| e.destructible.unwrap_or(true)),
                        )
                    };
                    let pos = npc_spawn_position(r.position, g_idx, spawn_idx, offset_m);
                    npcs.push(NpcSpawnOrder {
                        ball_id: npc_id,
                        type_id,
                        group_id: g.group_id,
                        pos,
                        custom_name: g
                            .npc_ball_names
                            .get(&npc_id)
                            .cloned()
                            .or_else(|| pair.and_then(|(e, _)| e.custom_name.clone())),
                        destructible,
                        bounty_isk_override: g.npc_ball_bounties.get(&npc_id).copied(),
                    });
                }
            }
        }
    }
    (gates, objs, npcs)
}

pub(crate) fn on_dungeon_room_entered_sync(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
    char_id: i64,
) {
    triggers::on_dungeon_room_entered_sync_impl(
        actions::DungeonRuntimeDeps::from_ctx(ctx),
        sys_id,
        instance_id,
        room_vec_idx,
        char_id,
    );
}

/// Reconciles persisted `spawned` state with the live ballpark after restart or unload
/// and re-materializes missing gates, containers/objects (at persisted `snap.item_positions`),
/// and live NPCs without duplicating loot (`PVE-210`).
type PreparedDungeonReconcile = (
    Vec<(i64, [f64; 3], Option<u32>)>,
    Vec<actions::ObjectSpawnOrder>,
    Vec<NpcSpawnOrder>,
);

fn is_active_reconcilable_instance(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> bool {
    read_dungeon_runtime_store(ctx, |store| {
        store.instances.get(&instance_id).is_some_and(|inst| {
            !inst.despawned && inst.solar_system_id == sys_id && inst.category != "Flashpoint"
        })
    })
}

fn prepare_reconcile_dungeon_instance(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> PreparedDungeonReconcile {
    let (plan, missing_asteroids) = {
        let view = sys_handle.view();
        ctx.db.with_snapshot(|snap| {
            let plan = collect_rematerialize_dungeon_instance_plans(snap, sys_id, instance_id, |id| {
                view.contains_ball(id)
            });
            let missing_asts: Vec<actions::ObjectSpawnOrder> = plan
                .1
                .iter()
                .filter(|o| o.is_asteroid && !snap.asteroids.contains_key(&o.ball_id))
                .cloned()
                .collect();
            (plan, missing_asts)
        })
    };
    if !missing_asteroids.is_empty() {
        ctx.db.with_mut_snapshot(|snap| {
            for ast in &missing_asteroids {
                if !snap.asteroids.contains_key(&ast.ball_id) {
                    crate::services::pve_dungeon_runtime_hooks::insert_dungeon_asteroid_in_snap(
                        snap,
                        sys_id,
                        ast.ball_id,
                        ast.type_id,
                        ast.position,
                        ast.radius,
                        ast.ore_initial_quantity,
                        ast.ore_remaining_units,
                    );
                }
            }
        });
    }
    plan
}

/// Reconciles persisted `spawned` state with the live ballpark after restart or unload
/// and re-materializes missing gates, containers/objects (at persisted `snap.item_positions`),
/// and live NPCs without duplicating loot (`PVE-210`).
pub async fn reconcile_and_rematerialize_dungeon_instance(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> usize {
    if !is_active_reconcilable_instance(ctx, sys_id, instance_id) {
        return 0;
    }

    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return 0;
    };
    let (gates_to_spawn, objects_to_spawn, npcs_to_spawn) =
        prepare_reconcile_dungeon_instance(ctx, &sys_handle, sys_id, instance_id);

    let count = gates_to_spawn.len() + objects_to_spawn.len() + npcs_to_spawn.len();
    for (gid, gpos, gate_type_id) in gates_to_spawn {
        spawn_gate_ball(&sys_handle, gid, gpos, gate_type_id).await;
    }
    for order in &objects_to_spawn {
        spawn_dungeon_object_order(&sys_handle, &ctx.sde, order).await;
    }
    if !npcs_to_spawn.is_empty() {
        actions::spawn_dungeon_npc_orders(
            actions::DungeonRuntimeDeps::from_ctx(ctx),
            sys_id,
            &sys_handle,
            npcs_to_spawn,
        )
        .await;
    }
    count
}

pub(crate) fn reconcile_and_rematerialize_dungeon_instance_sync(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
) -> usize {
    if !is_active_reconcilable_instance(ctx, sys_id, instance_id) {
        return 0;
    }

    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return 0;
    };
    let (gates_to_spawn, objects_to_spawn, npcs_to_spawn) =
        prepare_reconcile_dungeon_instance(ctx, &sys_handle, sys_id, instance_id);

    let count = gates_to_spawn.len() + objects_to_spawn.len() + npcs_to_spawn.len();
    for (gid, gpos, gate_type_id) in gates_to_spawn {
        spawn_gate_ball_sync(&sys_handle, gid, gpos, gate_type_id);
    }
    for order in &objects_to_spawn {
        spawn_dungeon_object_order_sync(&sys_handle, &ctx.sde, order);
    }
    if !npcs_to_spawn.is_empty() {
        actions::spawn_dungeon_npc_orders_sync(
            actions::DungeonRuntimeDeps::from_ctx(ctx),
            sys_id,
            &sys_handle,
            npcs_to_spawn,
        );
    }
    count
}

/// Despawns all remaining dungeon objects, gates, and NPCs when a dungeon completes and emits `OnDungeonCompleted`.
pub async fn despawn_completed_dungeon(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    char_id: i64,
) {
    actions::complete_and_flush_instance(
        actions::DungeonRuntimeDeps::from_ctx(ctx),
        sys_id,
        instance_id,
        char_id,
        true,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub async fn despawn_completed_dungeon_core(
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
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
    instance_id: i64,
    char_id: i64,
) {
    complete_dungeon_instance_core(
        systems,
        db,
        pending_notifications,
        notify_tx,
        sys_id,
        instance_id,
        char_id,
        true,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn complete_dungeon_instance_core(
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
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
    instance_id: i64,
    char_id: i64,
    force_full_despawn: bool,
) {
    actions::complete_and_flush_instance(
        actions::DungeonRuntimeDeps::from_parts(
            systems,
            db,
            None,
            pending_notifications,
            notify_tx,
        ),
        sys_id,
        instance_id,
        char_id,
        force_full_despawn,
    )
    .await;
}

/// Finalizes any completed or failed dungeon instances whose `loot_grace_until_unix` has elapsed.
pub async fn expire_dungeon_loot_grace(ctx: &ServerContext, sys_id: SolarSystemId) -> usize {
    let now_unix = ctx.db.clock().now_unix_secs();
    let expired_ids: Vec<i64> = read_dungeon_runtime_store(ctx, |store| {
        store
            .instances
            .values()
            .filter(|inst| {
                inst.solar_system_id == sys_id
                    && (inst.completed || inst.failed)
                    && !inst.despawned
                    && inst
                        .loot_grace_until_unix
                        .or(inst.despawn_after_unix)
                        .is_some_and(|due| now_unix >= due)
            })
            .map(|inst| inst.instance_id)
            .collect()
    });
    for &inst_id in &expired_ids {
        actions::complete_and_flush_instance(
            actions::DungeonRuntimeDeps::from_ctx(ctx),
            sys_id,
            inst_id,
            0,
            true,
        )
        .await;
    }
    expired_ids.len()
}

#[cfg(test)]
pub(crate) async fn apply_dungeon_trigger_actions(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    instance_id: i64,
    room_vec_idx: usize,
    actions: Vec<(u32, DungeonTriggerAction)>,
    char_id: i64,
) -> usize {
    actions::apply_dungeon_trigger_actions_impl(
        actions::DungeonRuntimeDeps::from_ctx(ctx),
        sys_id,
        instance_id,
        room_vec_idx,
        actions,
        char_id,
    )
    .await
}

/// Validates hull group and mass restrictions for a `DungeonRuntimeInstance` acceleration gate.
pub fn check_dungeon_runtime_gate_ship_allowed(sde: &eve_sde::SdeRegistry, dungeon_id: u32, ship_type_id: eve_sde::TypeId, ship_mass: f64) -> Result<(), BridgeRpcError> {
    let st = sde.types.get(&ship_type_id);
    let gid = st.map(|t| t.group_id).unwrap_or(0);
    if matches!(gid, 29 | 30 | 485 | 513 | 547 | 659 | 883 | 902 | 941 | 1538) {
        return Err(BridgeRpcError::user_error("ShipRestrictedByDungeonGate"));
    }
    let rig = st.and_then(|t| t.default_attributes.get(&1547).copied()).unwrap_or(0.0);
    let mass = st.map_or(ship_mass, |t| t.mass.max(ship_mass));
    let diff = sde.dungeons.get(&dungeon_id).and_then(|d| d.difficulty);
    let disallowed = match diff {
        Some(1) => rig > 1.0 || mass > 15_000_000.0 || (gid != 0 && !matches!(gid, 25 | 28 | 237 | 324 | 380 | 420 | 541 | 830 | 831 | 834 | 893 | 1283 | 1305 | 1527)),
        Some(2..=3) => rig > 2.0 || mass > 50_000_000.0 || (gid != 0 && !matches!(gid, 25 | 26 | 28 | 237 | 324 | 358 | 380 | 420 | 541 | 830 | 831 | 832 | 833 | 834 | 893 | 894 | 906 | 963 | 1283 | 1305 | 1527 | 1972)),
        Some(4..=5) => rig > 3.0 || mass > 300_000_000.0,
        _ => rig > 3.0 || mass > 500_000_000.0,
    };
    if disallowed { return Err(BridgeRpcError::user_error("ShipRestrictedByDungeonGate")); }
    Ok(())
}

/// Evaluates `OnKill` triggers and room/dungeon completion when an NPC ball is destroyed in `sys_id`.
pub async fn on_dungeon_npc_killed(ctx: &ServerContext, sys_id: SolarSystemId, npc_ball_id: i64, killer_char_id: i64) {
    triggers::on_dungeon_npc_killed_impl(
        actions::DungeonRuntimeDeps::from_ctx(ctx),
        sys_id,
        npc_ball_id,
        killer_char_id,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub async fn on_dungeon_npc_killed_core(
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>, db: &std::sync::Arc<eve_db::WorldRepository>, sde: &eve_sde::SdeRegistry,
    pending_notifications: Option<&dyn AnyRwLock<HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>>>,
    notify_tx: Option<&tokio::sync::broadcast::Sender<(i64, crate::router::cache_notifications::PendingMachoNotification)>>,
    sys_id: SolarSystemId, npc_ball_id: i64, killer_char_id: i64,
) {
    triggers::on_dungeon_npc_killed_impl(
        actions::DungeonRuntimeDeps::from_parts(
            systems,
            db,
            Some(sde),
            pending_notifications,
            notify_tx,
        ),
        sys_id,
        npc_ball_id,
        killer_char_id,
    )
    .await;
}

pub use crate::services::pve_dungeon_runtime_hooks::{
    find_hackable_dungeon_object, find_hackable_dungeon_object_in_snap,
    is_active_dungeon_object_in_snap, is_destructible_dungeon_object, is_dungeon_object_ball,
    is_owned_destructible_dungeon_object, on_dungeon_asteroid_mined, on_dungeon_can_hacked,
    on_dungeon_container_cargo_changed, on_dungeon_structure_destroyed_sync, DungeonHackTarget,
};
pub(crate) use crate::services::pve_dungeon_runtime_hooks::{
    flush_dungeon_trigger_effects, on_dungeon_can_hacked_in_snap,
};
pub use crate::services::pve_dungeon_runtime_rpc::{
    check_dungeon_triggers, get_dungeon_instance_state, on_dungeon_approach,
    spawn_dungeon_instance, spawn_sde_dungeon_runtime_instance,
};
pub(crate) use ops::{
    expire_all_due_dungeon_loot_grace, expire_due_dungeon_loot_grace_sync,
};

/// Flushes queued escalations recorded by synchronous `OnStructureDestroyed` handlers.
pub(crate) async fn flush_pending_dungeon_escalations(ctx: &ServerContext) -> usize {
    actions::flush_pending_dungeon_escalations_impl(actions::DungeonRuntimeDeps::from_ctx(ctx)).await
}

/// Sweeps due dungeon loot-grace expiry, pending escalations, and armed delayed triggers during cluster ticks.
pub(crate) async fn tick_background_dungeon_runtime(ctx: &ServerContext) {
    let _ = expire_all_due_dungeon_loot_grace(ctx).await;
    let _ = tick_due_delayed_dungeon_triggers(ctx).await;
    let _ = flush_pending_dungeon_escalations(ctx).await;
}

/// Dispatches Homefront Operations acceleration gates first, then falls back to SDE/runtime dungeons.
pub async fn try_activate_dungeon_runtime_gate(
    ctx: &ServerContext,
    session: &mut eve_machonet::SessionState,
    sys_id: SolarSystemId,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let [arg0, ..] = args {
        if let Some(gate_id) = arg0.as_i64() {
            if let Some(res) = crate::services::pve_homefront_sites::activate_homefront_gate_by_ball_id(
                ctx, session, sys_id, gate_id,
            )
            .await
            {
                return Some(res);
            }
        }
    }
    crate::services::pve_dungeon_runtime_rpc::try_activate_dungeon_runtime_gate(
        ctx, session, sys_id, args,
    )
    .await
}

/// Forwards space-container loot / Raid delivery events to Homefront Operations and standard dungeon triggers.
pub async fn on_dungeon_item_looted(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    container_ball_id: i64,
    item_type_id: eve_sde::TypeId,
) {
    crate::services::pve_homefront_sites::on_homefront_inventory_event(
        ctx,
        char_id,
        sys_id_opt,
        container_ball_id,
        item_type_id,
    )
    .await;
    crate::services::pve_dungeon_runtime_rpc::on_dungeon_item_looted(
        ctx,
        char_id,
        sys_id_opt,
        container_ball_id,
        item_type_id,
    )
    .await;
}

#[cfg(test)]
#[path = "pve_dungeon_runtime_tests.rs"]
mod pve_dungeon_runtime_tests;

