//! `pve_dungeon_runtime_rpc` — Acceleration Gate Pocket Traversal & Keeper/DungeonInstanceCacheMgr
//! RPC Handlers (`feat:pve.deadspace-pocket-rules`, `feat:pve.dungeon-system`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::notify_emitters_space_dungeons::emit_dungeon_progression_notifications;
use crate::services::pve_dungeon_runtime::{
    actions::DungeonRuntimeDeps, dist3, instance_is_finished, materialize_dungeon_room_entities,
    on_dungeon_room_entered, prune_stale_despawned_instances_in_snap, read_dungeon_runtime_store,
    record_dungeon_actor, resolve_runtime_gate_for_ship_in_snap, triggers, unix_to_filetime_ticks,
    DungeonArchetype, DungeonGateLink, DungeonInstanceId, DungeonNpcGroup, DungeonNpcSpawnEntry,
    DungeonObjective, DungeonObjectiveStatus, DungeonRuntimeInstance, DungeonRuntimeObject,
    DungeonRuntimeRoom, DungeonTemplateId, DungeonTrigger, DungeonTriggerAction,
    DungeonTriggerKind, MaterializedDungeonRoomEntities, RuntimeGateMatch,
    DEFAULT_CONTAINER_TYPE_ID, GATE_ACTIVATION_RANGE_M, POCKET_RADIUS_M,
};
use eve_db::lock_rank::AnyRwLock;
use eve_destiny::MovementMode;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::HashMap;

fn select_active_objective_id(
    objectives: &[DungeonObjective],
    room_index: usize,
    fallback_obj_id: i64,
) -> i64 {
    objectives
        .iter()
        .find(|o| o.status == DungeonObjectiveStatus::Active && o.room_index == Some(room_index))
        .or_else(|| {
            objectives
                .iter()
                .find(|o| o.status == DungeonObjectiveStatus::Active && o.room_index.is_none())
        })
        .or_else(|| {
            objectives
                .iter()
                .find(|o| o.status == DungeonObjectiveStatus::Active)
        })
        .or_else(|| objectives.first())
        .map(|o| o.objective_id)
        .unwrap_or(fallback_obj_id)
}

/// Checks whether `args[0]` targets a `DungeonRuntimeInstance` acceleration gate and executes pocket transition.
pub async fn try_activate_dungeon_runtime_gate(
    ctx: &ServerContext,
    session: &mut SessionState,
    sys_id: SolarSystemId,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let arg_int = args.first().and_then(|a| a.as_i64());
    let arg_str = args.first().and_then(|a| a.as_str()).map(str::trim);

    let caller_ship_pos_opt = if arg_int.is_none()
        && arg_str.is_some_and(|s| s.starts_with("DNG-INST-"))
    {
        if let (Some(ship_id), Some(sys_handle)) = (session.ship_id, ctx.systems.get_handle(sys_id))
        {
            sys_handle
                .get_ball_snapshot(ship_id)
                .await
                .ok()
                .flatten()
                .map(|(_, b)| b.position.to_array())
        } else {
            None
        }
    } else {
        None
    };

    let RuntimeGateMatch {
        instance_id,
        source_room_vec_idx: _,
        target_room_vec_idx: target_room_idx,
        gate_position: gate_pos_opt,
        locked: gate_locked,
        gate_ball_id: gate_id,
        dest_override,
    } = ctx.db.with_snapshot(|snap| {
        resolve_runtime_gate_for_ship_in_snap(snap, sys_id, arg_int, arg_str, caller_ship_pos_opt)
    })?;

    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Some(Err(BridgeRpcError::user_error("NotInSpace")));
    }
    let Some(ship_id) = session.ship_id else {
        return Some(Err(BridgeRpcError::user_error("NoActiveShip")));
    };

    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "dungeon_gate_activate",
            "Active ship is not spawned in space",
        )));
    };
    let Some((_, ship_ball)) = sys_handle.get_ball_snapshot(ship_id).await.ok().flatten() else {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "dungeon_gate_activate",
            "Active ship is not spawned in space",
        )));
    };
    if let Err(e) = ctx
        .validate_ship_movement(
            char_id,
            ship_id,
            crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                sys_id,
                kind: crate::services::space_nav_movement_guard::AccelerationGateKind::Dungeon,
            },
        )
        .await
    {
        return Some(Err(e));
    }

    // Verify proximity <= 2,500m to the acceleration gate; fail closed if no physical gate exists.
    let gate_pos = if gate_id > 0 {
        sys_handle
            .get_ball_snapshot(gate_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position)
            .or_else(|| gate_pos_opt.map(DVec3::from_array))
    } else {
        gate_pos_opt.map(DVec3::from_array)
    };
    let Some(gp) = gate_pos else {
        let msg = "Acceleration gate is not present in space".to_string();
        return Some(Err(BridgeRpcError::with_client_error(
            "GateNotFound",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        )));
    };
    let dist = ship_ball.position.distance(gp);
    if dist > GATE_ACTIVATION_RANGE_M {
        return Some(Err(BridgeRpcError {
            code: "OutsideGateActivationRange".into(),
            message: format!("Ship is {dist:.1} m from gate (must be <= 2500 m)"),
            client_error: None,
        }));
    }

    if gate_locked {
        return Some(Err(BridgeRpcError {
            code: "GateLocked".into(),
            message: "Acceleration gate is locked until room objectives are completed".into(),
            client_error: None,
        }));
    }

    let (dungeon_id, item_mass) = ctx.db.with_snapshot(|snap| {
        let did = snap
            .dungeon_runtime
            .instances
            .get(&instance_id)
            .map(|i| i.dungeon_id)
            .unwrap_or(0);
        let mass = snap
            .items
            .get(&ship_id)
            .and_then(|it| ctx.sde.types.get(&it.type_id))
            .map(|t| t.mass)
            .unwrap_or(ship_ball.mass);
        (did, mass)
    });
    let effective_mass = item_mass.max(ship_ball.mass);
    if let Err(e) = crate::services::pve_dungeon_runtime::check_dungeon_runtime_gate_ship_allowed(
        &ctx.sde,
        dungeon_id,
        ship_ball.type_id,
        effective_mass,
    ) {
        return Some(Err(e));
    }

    // Materialize target room entities
    let MaterializedDungeonRoomEntities {
        object_ids: obj_ids,
        npc_ids,
        next_gate_id,
    } = match materialize_dungeon_room_entities(ctx, sys_id, instance_id, target_room_idx).await {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    // Read landing destination first so DB state is only mutated if the live ballpark transition succeeds (`PVE-204`).
    let room_info = read_dungeon_runtime_store(ctx, |store| {
        let inst = store.instances.get(&instance_id)?;
        if instance_is_finished(inst) {
            return None;
        }
        let room = inst.rooms.get(target_room_idx)?;
        let next_room_index = if room.room_index > 0 {
            room.room_index
        } else if inst
            .rooms
            .iter()
            .enumerate()
            .any(|(i, r)| i != target_room_idx && r.room_index == target_room_idx + 1)
        {
            room.room_index
        } else {
            target_room_idx + 1
        };
        let room_obj_id =
            select_active_objective_id(&inst.objectives, room.room_index, room.room_id * 10 + 1);
        Some((
            inst.dungeon_id,
            inst.category.clone(),
            inst.dungeon_name.clone(),
            room.room_id,
            room.room_index,
            next_room_index,
            dest_override.unwrap_or(room.gate_destination_pos),
            inst.rooms.len(),
            inst.created_unix,
            room.disallow_mwd.unwrap_or(inst.disallow_mwd),
            room_obj_id,
            inst.last_completed_task_id,
        ))
    });
    let Some((
        dungeon_id,
        category,
        dungeon_name,
        room_id,
        room_index,
        next_room_index,
        dest_pos,
        total_rooms,
        created_unix,
        room_disallow_mwd,
        room_obj_id,
        last_completed_task_id,
    )) = room_info
    else {
        return Some(Err(BridgeRpcError::user_error("DungeonRoomNotFound")));
    };

    // Move ship ball to the acceleration gate's landing destination and propagate transition errors (`PVE-204`).
    let prev_ship_pos = ship_ball.position;
    let dest_vec = DVec3::from_array(dest_pos);
    if !sys_handle.set_ball_position(ship_id, dest_vec).await {
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "dungeon_gate_activate",
            "Active ship is no longer spawned in space during acceleration gate transition",
        )));
    }
    if sys_handle
        .set_movement_mode(ship_id, MovementMode::Stop)
        .await
        .is_err()
    {
        let _ = sys_handle.set_ball_position(ship_id, prev_ship_pos).await;
        return Some(Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "dungeon_gate_activate",
            "Active ship movement state could not be stopped during acceleration gate transition",
        )));
    }
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(inst) = snap.dungeon_runtime.instances.get_mut(&instance_id) {
            if !instance_is_finished(inst) {
                record_dungeon_actor(inst, char_id);
                if next_room_index >= inst.current_room_index {
                    inst.active_objective_id = room_obj_id;
                }
                inst.current_room_index = inst.current_room_index.max(next_room_index);
            }
        }
        snap.item_positions.insert(ship_id, dest_pos);
        crate::services::agents_missions::agents_missions_dungeon::sync_mission_from_dungeon_in_snap(
            snap,
            instance_id,
        );
    });

    let expiry_ft = unix_to_filetime_ticks(created_unix.saturating_add(86_400));
    emit_dungeon_progression_notifications(
        ctx,
        char_id,
        sys_id,
        &category,
        &dungeon_name,
        i64::from(dungeon_id),
        instance_id,
        room_id,
        dest_pos,
        room_index as u8,
        total_rooms.max(1) as u8,
        false,
        expiry_ft,
    );
    if target_room_idx > 0 {
        if let Some(last_tid) = last_completed_task_id {
            crate::services::notify_emitters_ess_bounties::emit_progression_advanced(
                ctx,
                char_id,
                room_obj_id,
                last_tid,
            );
        }
    }
    on_dungeon_room_entered(ctx, sys_id, instance_id, target_room_idx, char_id).await;

    Some(Ok(PyRep::keyval([
        ("success", PyRep::Bool(true)),
        ("instanceID", PyRep::Integer(instance_id)),
        ("gateID", PyRep::Integer(gate_id)),
        ("dungeonID", PyRep::Integer(i64::from(dungeon_id))),
        ("roomID", PyRep::Integer(room_id)),
        ("roomIndex", PyRep::Integer(room_index as i64)),
        ("totalRooms", PyRep::Integer(total_rooms as i64)),
        ("disallowMWD", PyRep::Bool(room_disallow_mwd)),
        ("destinationX", PyRep::Real(dest_pos[0])),
        ("destinationY", PyRep::Real(dest_pos[1])),
        ("destinationZ", PyRep::Real(dest_pos[2])),
        (
            "nextGateBallID",
            next_gate_id.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
        (
            "objectBallIDs",
            PyRep::List(obj_ids.into_iter().map(PyRep::Integer).collect()),
        ),
        (
            "npcBallIDs",
            PyRep::List(npc_ids.into_iter().map(PyRep::Integer).collect()),
        ),
    ])))
}

const MAX_DUNGEON_COORD_M: f64 = 1.0e15;

fn invalid_dungeon_def(msg: impl Into<String>) -> BridgeRpcError {
    let message = msg.into();
    BridgeRpcError::with_client_error(
        "InvalidDungeonDefinition",
        message.clone(),
        eve_proto::ClientError::CustomInfo(message),
    )
}

fn parse_strict_finite_vec3(
    rep_opt: Option<&PyRep>,
    default: [f64; 3],
    field: &str,
) -> Result<[f64; 3], BridgeRpcError> {
    match rep_opt {
        None | Some(PyRep::None) => Ok(default),
        Some(PyRep::List(v) | PyRep::Tuple(v)) if v.len() == 3 => {
            let mut out = [0.0; 3];
            for (idx, item) in v.iter().enumerate() {
                let Some(val) = item.as_f64() else {
                    return Err(invalid_dungeon_def(format!(
                        "{field}[{idx}] must be a numeric coordinate"
                    )));
                };
                if !val.is_finite() {
                    return Err(invalid_dungeon_def(format!(
                        "{field}[{idx}] must be finite"
                    )));
                }
                out[idx] = val.clamp(-MAX_DUNGEON_COORD_M, MAX_DUNGEON_COORD_M);
            }
            Ok(out)
        }
        Some(_) => Err(invalid_dungeon_def(format!(
            "{field} must be a 3-element numeric vector"
        ))),
    }
}

fn parse_strict_finite_radius(
    rep_opt: Option<&PyRep>,
    default: f64,
    field: &str,
) -> Result<f64, BridgeRpcError> {
    match rep_opt {
        None | Some(PyRep::None) => Ok(default),
        Some(rep) => {
            let Some(val) = rep.as_f64() else {
                return Err(invalid_dungeon_def(format!("{field} must be numeric")));
            };
            if !val.is_finite() || val <= 0.0 {
                return Err(invalid_dungeon_def(format!(
                    "{field} must be finite and positive"
                )));
            }
            Ok(val.min(1_000_000.0))
        }
    }
}

fn parse_strict_opt_u8(rep_opt: Option<&PyRep>, field: &str) -> Result<Option<u8>, BridgeRpcError> {
    match rep_opt {
        None | Some(PyRep::None) => Ok(None),
        Some(rep) => {
            let Some(raw) = rep.as_i64() else {
                return Err(invalid_dungeon_def(format!("{field} must be an integer")));
            };
            u8::try_from(raw).map(Some).map_err(|_| {
                invalid_dungeon_def(format!("{field}={raw} out of u8 range (0..=255)"))
            })
        }
    }
}

fn parse_strict_opt_u64(
    rep_opt: Option<&PyRep>,
    field: &str,
) -> Result<Option<u64>, BridgeRpcError> {
    match rep_opt {
        None | Some(PyRep::None) => Ok(None),
        Some(rep) => {
            let Some(raw) = rep.as_i64() else {
                return Err(invalid_dungeon_def(format!("{field} must be an integer")));
            };
            u64::try_from(raw)
                .map(Some)
                .map_err(|_| invalid_dungeon_def(format!("{field}={raw} must be non-negative")))
        }
    }
}

fn parse_strict_opt_nonneg_index(
    rep_opt: Option<&PyRep>,
    field: &str,
) -> Result<Option<usize>, BridgeRpcError> {
    match rep_opt {
        None | Some(PyRep::None) => Ok(None),
        Some(rep) => {
            let Some(raw) = rep.as_i64() else {
                return Err(invalid_dungeon_def(format!("{field} must be an integer")));
            };
            usize::try_from(raw)
                .map(Some)
                .map_err(|_| invalid_dungeon_def(format!("{field}={raw} must be non-negative")))
        }
    }
}

fn parse_strict_opt_object_index(
    rep_opt: Option<&PyRep>,
    obj_len: usize,
    field: &str,
) -> Result<Option<usize>, BridgeRpcError> {
    let Some(idx) = parse_strict_opt_nonneg_index(rep_opt, field)? else {
        return Ok(None);
    };
    if idx >= obj_len {
        return Err(invalid_dungeon_def(format!(
            "{field}={idx} out of bounds for room with {obj_len} object(s)"
        )));
    }
    Ok(Some(idx))
}

fn parse_dungeon_trigger_action(
    spec: &PyRep,
    fallback: &PyRep,
    allow_omitted_default: bool,
) -> Result<DungeonTriggerAction, BridgeRpcError> {
    let action_str: &str = if let Some(s) = spec.as_str() {
        s
    } else {
        match spec.dict_get("action") {
            Some(PyRep::None) | None if allow_omitted_default => "UnlockGate",
            Some(v) => v.as_str().ok_or_else(|| {
                invalid_dungeon_def("trigger action must be a non-empty string")
            })?,
            None => {
                return Err(invalid_dungeon_def(
                    "trigger action entry must specify an action name",
                ));
            }
        }
    };
    let src = if spec.as_str().is_some() { fallback } else { spec };
    let is_standalone_action_dict = !std::ptr::eq(src, fallback);
    let action_grp = parse_strict_opt_u8(src.dict_get("actionGroup"), "actionGroup")?.unwrap_or(2);
    match action_str {
        "UnlockGate" => Ok(DungeonTriggerAction::UnlockGate),
        "LockGate" => Ok(DungeonTriggerAction::LockGate),
        "UnlockEntryGate" => Ok(DungeonTriggerAction::UnlockEntryGate),
        "SpawnNpcGroup" => Ok(DungeonTriggerAction::SpawnNpcGroup(action_grp)),
        "DespawnNpcGroup" => Ok(DungeonTriggerAction::DespawnNpcGroup(action_grp)),
        "SpawnObject" => {
            // Never read trigger condition `targetObjectIndex` from the enclosing trigger wrapper
            // dict; only fall back to `targetObjectIndex` on standalone `extraActions` dicts.
            let obj_idx_rep = src.dict_get("actionObjectIndex").or_else(|| {
                is_standalone_action_dict
                    .then(|| src.dict_get("targetObjectIndex"))
                    .flatten()
            });
            let object_index =
                parse_strict_opt_nonneg_index(obj_idx_rep, "actionObjectIndex")?.unwrap_or(0);
            Ok(DungeonTriggerAction::SpawnObject { object_index })
        }
        "GrantLoot" => {
            let items = match src.dict_get("items") {
                Some(PyRep::List(list) | PyRep::Tuple(list)) => list
                    .iter()
                    .take(32)
                    .filter_map(|e| match e {
                        PyRep::List(p) | PyRep::Tuple(p) if p.len() >= 2 => Some((
                            u32::try_from(p[0].as_i64()?).ok()?,
                            i32::try_from(p[1].as_i64()?).ok()?,
                        )),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let target_object_index = parse_strict_opt_nonneg_index(
                src.dict_get("actionObjectIndex")
                    .or_else(|| src.dict_get("targetObjectIndex")),
                "targetObjectIndex",
            )?;
            Ok(DungeonTriggerAction::GrantLoot {
                items,
                target_object_index,
            })
        }
        "GrantReward" => Ok(DungeonTriggerAction::GrantReward {
            isk: src.dict_get("isk").and_then(|v| v.as_i64()).unwrap_or(0),
            lp: src.dict_get("lp").and_then(|v| v.as_i64()).unwrap_or(0),
            corp_id: src.dict_get("corpID").or_else(|| src.dict_get("corpId")).and_then(|v| v.as_i64()).and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
            faction_id: src.dict_get("factionID").or_else(|| src.dict_get("factionId")).and_then(|v| v.as_i64()).and_then(|v| u32::try_from(v).ok()).unwrap_or(0),
            standing_milli: src.dict_get("standingMilli").and_then(|v| v.as_i64()).and_then(|v| i32::try_from(v).ok()).unwrap_or(0),
        }),
        "CompleteDungeon" => Ok(DungeonTriggerAction::CompleteDungeon),
        "FailDungeon" => Ok(DungeonTriggerAction::FailDungeon {
            reason: src.dict_get("reason").and_then(|v| v.as_str()).unwrap_or("DungeonFailed").to_string(),
        }),
        "StartTimer" => Ok(DungeonTriggerAction::StartTimer {
            timer_id: src
                .dict_get("timerID")
                .or_else(|| src.dict_get("timerId"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty() && !s.starts_with("__"))
                .unwrap_or("")
                .to_string(),
            delay_secs: parse_strict_opt_u64(src.dict_get("delaySecs"), "delaySecs")?.unwrap_or(0),
        }),
        "SetObjective" => Ok(DungeonTriggerAction::SetObjective {
            objective_id: src.dict_get("objectiveID").or_else(|| src.dict_get("objectiveId")).and_then(|v| v.as_i64()).unwrap_or(0),
            objective_key: src.dict_get("objectiveKey").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            title: src.dict_get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            completed: src.dict_get("completed").and_then(|v| v.as_bool()).unwrap_or(false),
        }),
        "StartEscalation" => Ok(DungeonTriggerAction::StartEscalation {
            target_dungeon_id: src.dict_get("targetDungeonID").or_else(|| src.dict_get("targetDungeonId")).and_then(|v| v.as_i64()).and_then(|v| u32::try_from(v).ok()),
            chance_bps: src.dict_get("chanceBps").and_then(|v| v.as_i64()).map(|v| v.clamp(0, 10_000) as u16).unwrap_or(10_000),
            target_title: src.dict_get("targetTitle").and_then(|v| v.as_str()).map(str::to_string),
        }),
        "TriggerMessage" => Ok(DungeonTriggerAction::TriggerMessage {
            message_type: src.dict_get("messageType").and_then(|v| v.as_i64()).unwrap_or(1),
            message_id: src.dict_get("messageID").or_else(|| src.dict_get("messageId")).and_then(|v| v.as_i64()).unwrap_or(0),
        }),
        "CameraInterest" => Ok(DungeonTriggerAction::CameraInterest {
            item_id: src.dict_get("itemID").or_else(|| src.dict_get("itemId")).and_then(|v| v.as_i64()).unwrap_or(0),
            speed_bits: src.dict_get("speed").and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(1.0).to_bits(),
            duration_bits: src.dict_get("duration").and_then(|v| v.as_f64()).filter(|v| v.is_finite()).unwrap_or(3.0).to_bits(),
        }),
        "TriggerAmbientSound" => Ok(DungeonTriggerAction::TriggerAmbientSound {
            sound_id: src.dict_get("soundID").or_else(|| src.dict_get("soundId")).and_then(|v| v.as_i64()).unwrap_or(0),
            entity_item_id: src.dict_get("entityItemID").or_else(|| src.dict_get("entityItemId")).and_then(|v| v.as_i64()).unwrap_or(0),
            emitter_id: src.dict_get("emitterID").or_else(|| src.dict_get("emitterId")).and_then(|v| v.as_i64()).unwrap_or(0),
        }),
        "TriggerAudio" => Ok(DungeonTriggerAction::TriggerAudio {
            audio_url: src.dict_get("audioUrl").or_else(|| src.dict_get("audioURL")).and_then(|v| v.as_str()).unwrap_or("").to_string(),
        }),
        "TriggerMusic" => Ok(DungeonTriggerAction::TriggerMusic {
            music_trigger_id: src.dict_get("musicTriggerID").or_else(|| src.dict_get("musicTriggerId")).and_then(|v| v.as_i64()).unwrap_or(0),
        }),
        unknown => Err(invalid_dungeon_def(format!(
            "Unknown dungeon trigger action '{unknown}'"
        ))),
    }
}

pub(crate) fn parse_rooms_and_objectives_from_pyrep(
    ctx: &ServerContext,
    sys_id: u32,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
    rooms_arg: Option<&PyRep>,
) -> Result<(Vec<DungeonRuntimeRoom>, Vec<DungeonObjective>), BridgeRpcError> {
    if let Some(PyRep::List(room_list) | PyRep::Tuple(room_list)) = rooms_arg {
        let mut parsed = Vec::new();
        for (idx, r_rep) in room_list.iter().take(16).enumerate() {
            let r_idx = idx + 1;
            let room_pos = [
                base_pos[0] + (idx as f64) * 500_000.0,
                base_pos[1],
                base_pos[2],
            ];
            let gate_dest = [room_pos[0] - 10_000.0, room_pos[1], room_pos[2]];
            let r_name = r_rep
                .dict_get("roomName")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("{dungeon_name} - Room {r_idx}"));
            let r_disallow_mwd = r_rep.dict_get("disallowMWD").and_then(|v| v.as_bool());
            let gate_locked = r_rep
                .dict_get("gateLocked")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            let mut objects = Vec::new();
            if let Some(PyRep::List(objs) | PyRep::Tuple(objs)) = r_rep.dict_get("objects") {
                for (o_i, o_rep) in objs.iter().take(64).enumerate() {
                    let tid = o_rep
                        .dict_get("typeID")
                        .and_then(|v| v.as_i64())
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(DEFAULT_CONTAINER_TYPE_ID);
                    let oname = o_rep
                        .dict_get("name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .or_else(|| ctx.sde.types.get(&tid).map(|t| t.name.clone()))
                        .unwrap_or_else(|| format!("Dungeon Object {}", o_i + 1));
                    let offset = parse_strict_finite_vec3(
                        o_rep.dict_get("offset"),
                        [(o_i as f64 + 1.0) * 3_500.0, 0.0, 2_000.0],
                        "object.offset",
                    )?;
                    let radius = parse_strict_finite_radius(
                        o_rep.dict_get("radius"),
                        300.0,
                        "object.radius",
                    )?;
                    let is_container = o_rep
                        .dict_get("isContainer")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let mut loot_items = Vec::new();
                    if let Some(PyRep::List(loots) | PyRep::Tuple(loots)) = o_rep.dict_get("lootItems") {
                        for l_rep in loots.iter().take(64) {
                            if let PyRep::List(pair) | PyRep::Tuple(pair) = l_rep {
                                if pair.len() >= 2 {
                                    if let (Some(ltid), Some(lqty)) = (
                                        pair[0].as_i64().and_then(|v| u32::try_from(v).ok()),
                                        pair[1]
                                            .as_i64()
                                            .and_then(|v| i32::try_from(v).ok())
                                            .filter(|&q| q > 0),
                                    ) {
                                        loot_items.push((ltid, lqty));
                                    }
                                }
                            }
                        }
                    }
                    let is_hackable = o_rep
                        .dict_get("isHackable")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let hack_is_relic = o_rep
                        .dict_get("hackIsRelic")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let ore_initial_quantity = o_rep
                        .dict_get("oreInitialQuantity")
                        .and_then(|v| v.as_i64())
                        .and_then(|v| u64::try_from(v).ok())
                        .unwrap_or(0);
                    let is_asteroid = o_rep
                        .dict_get("isAsteroid")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                        || ore_initial_quantity > 0;
                    objects.push(DungeonRuntimeObject {
                        ball_id: 0,
                        type_id: tid,
                        name: oname,
                        position: [
                            room_pos[0] + offset[0],
                            room_pos[1] + offset[1],
                            room_pos[2] + offset[2],
                        ],
                        radius,
                        is_container: (is_container || is_hackable) && !is_asteroid,
                        is_hackable: is_hackable && !is_asteroid,
                        hack_is_relic: is_hackable && !is_asteroid && hack_is_relic,
                        is_asteroid,
                        ore_initial_quantity,
                        loot_items,
                        spawned: false,
                        spawn_on_trigger: o_rep
                            .dict_get("spawnOnTrigger")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        destructible: !is_asteroid
                            && o_rep
                                .dict_get("destructible")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                        tag: o_rep
                            .dict_get("tag")
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        ..Default::default()
                    });
                }
            }

            let mut npc_groups = Vec::new();
            if let Some(PyRep::List(grps) | PyRep::Tuple(grps)) = r_rep.dict_get("npcGroups") {
                for (g_i, g_rep) in grps.iter().take(32).enumerate() {
                    let group_id = parse_strict_opt_u8(g_rep.dict_get("groupID"), "groupID")?
                        .unwrap_or_else(|| u8::try_from(g_i + 1).unwrap_or(u8::MAX));
                    let wave = parse_strict_opt_u8(g_rep.dict_get("wave"), "wave")?.unwrap_or(1);
                    let spawn_immediately = g_rep
                        .dict_get("spawnImmediately")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(wave == 1);
                    let mut npc_specs = Vec::new();
                    if let Some(PyRep::List(npcs) | PyRep::Tuple(npcs)) = g_rep.dict_get("npcs") {
                        for n_rep in npcs.iter().take(32) {
                            let (PyRep::List(pair) | PyRep::Tuple(pair)) = n_rep else {
                                return Err(invalid_dungeon_def(
                                    "npcGroups.npcs entry must be a [typeID, count] pair",
                                ));
                            };
                            if pair.len() < 2 {
                                return Err(invalid_dungeon_def(
                                    "npcGroups.npcs entry must contain [typeID, count]",
                                ));
                            }
                            let ntid = pair[0]
                                .as_i64()
                                .and_then(|v| u32::try_from(v).ok())
                                .filter(|&t| t > 0)
                                .ok_or_else(|| {
                                    invalid_dungeon_def("npcGroups.npcs typeID must be a positive u32")
                                })?;
                            let ncnt = pair[1]
                                .as_i64()
                                .and_then(|v| usize::try_from(v).ok())
                                .filter(|&c| c > 0)
                                .map(|c| c.clamp(1, 500))
                                .ok_or_else(|| {
                                    invalid_dungeon_def("npcGroups.npcs count must be a positive integer")
                                })?;
                            npc_specs.push((ntid, ncnt));
                        }
                    }
                    let mut npc_entries = Vec::new();
                    if let Some(PyRep::List(ents) | PyRep::Tuple(ents)) = g_rep.dict_get("npcEntries") {
                        for e_rep in ents.iter().take(32) {
                            let ntid = e_rep
                                .dict_get("typeID")
                                .or_else(|| e_rep.dict_get("typeId"))
                                .and_then(|v| v.as_i64())
                                .and_then(|v| u32::try_from(v).ok())
                                .filter(|&t| t > 0)
                                .ok_or_else(|| {
                                    invalid_dungeon_def(
                                        "npcGroups.npcEntries typeID must be a positive u32",
                                    )
                                })?;
                            let count = match e_rep.dict_get("count") {
                                None | Some(PyRep::None) => 1usize,
                                Some(v) => v
                                    .as_i64()
                                    .and_then(|n| usize::try_from(n).ok())
                                    .filter(|&c| c > 0)
                                    .map(|c| c.clamp(1, 500))
                                    .ok_or_else(|| {
                                        invalid_dungeon_def(
                                            "npcGroups.npcEntries count must be a positive integer",
                                        )
                                    })?,
                            };
                            npc_entries.push(DungeonNpcSpawnEntry {
                                type_id: ntid,
                                count,
                                tag: e_rep.dict_get("tag").and_then(|v| v.as_str()).map(str::to_string),
                                custom_name: e_rep.dict_get("customName").and_then(|v| v.as_str()).map(str::to_string),
                                destructible: e_rep.dict_get("destructible").and_then(|v| v.as_bool()),
                                ..Default::default()
                            });
                        }
                    }
                    if npc_specs.is_empty() && npc_entries.is_empty() {
                        return Err(invalid_dungeon_def(format!(
                            "Room {r_idx} npcGroup {group_id} must specify at least one NPC in npcs or npcEntries"
                        )));
                    }
                    npc_groups.push(DungeonNpcGroup {
                        group_id,
                        wave,
                        npc_specs,
                        npc_entries,
                        npc_ball_ids: Vec::new(),
                        spawn_immediately,
                        spawned: false,
                        cleared: false,
                        repeatable: g_rep
                            .dict_get("repeatable")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        ..Default::default()
                    });
                }
            }

            let mut triggers = Vec::new();
            if let Some(PyRep::List(trigs) | PyRep::Tuple(trigs)) = r_rep.dict_get("triggers") {
                for (t_i, t_rep) in trigs.iter().take(64).enumerate() {
                    let action = parse_dungeon_trigger_action(t_rep, t_rep, true)?;
                    let mut extra_uses_wrapper_start_timer_delay = false;
                    let mut extra_actions = Vec::new();
                    if let Some(PyRep::List(list) | PyRep::Tuple(list)) = t_rep.dict_get("extraActions") {
                        for a_rep in list.iter().take(16) {
                            let parsed_act = parse_dungeon_trigger_action(a_rep, t_rep, false)?;
                            if matches!(parsed_act, DungeonTriggerAction::StartTimer { .. })
                                && a_rep.as_str().is_some()
                            {
                                extra_uses_wrapper_start_timer_delay = true;
                            }
                            extra_actions.push(parsed_act);
                        }
                    }
                    let kind = parse_dungeon_trigger_kind(t_rep, &objects, room_pos, 0)?;
                    let delay_consumed_by_payload = matches!(kind, DungeonTriggerKind::OnTimer { .. })
                        || matches!(action, DungeonTriggerAction::StartTimer { .. })
                        || extra_uses_wrapper_start_timer_delay;
                    let target_room_consumed_by_kind = matches!(kind, DungeonTriggerKind::OnRoomEntered { .. });
                    let delay_secs = parse_strict_opt_u64(
                        t_rep.dict_get("triggerDelaySecs").or_else(|| {
                            (!delay_consumed_by_payload)
                                .then(|| t_rep.dict_get("delaySecs"))
                                .flatten()
                        }),
                        "delaySecs",
                    )?
                    .unwrap_or(0);
                    let (target_room_rep, target_room_field) =
                        if let Some(r) = t_rep.dict_get("actionTargetRoomIndex") {
                            (Some(r), "actionTargetRoomIndex")
                        } else if !target_room_consumed_by_kind {
                            (t_rep.dict_get("targetRoomIndex"), "targetRoomIndex")
                        } else {
                            (None, "targetRoomIndex")
                        };
                    let target_room_index =
                        parse_strict_opt_nonneg_index(target_room_rep, target_room_field)?;
                    triggers.push(DungeonTrigger {
                        trigger_id: u32::try_from(t_i + 1).unwrap_or(u32::MAX),
                        kind,
                        action,
                        extra_actions,
                        fired: false,
                        repeatable: t_rep
                            .dict_get("repeatable")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        delay_secs,
                        target_room_index,
                        ..Default::default()
                    });
                }
            }

            let mut gate_links = Vec::new();
            if let Some(PyRep::List(links) | PyRep::Tuple(links)) = r_rep.dict_get("gateLinks") {
                for l_rep in links.iter().take(16) {
                    if let Some(target_room_index) = l_rep
                        .dict_get("targetRoomIndex")
                        .and_then(|v| v.as_i64())
                        .and_then(|v| usize::try_from(v).ok())
                    {
                        let gpos = parse_strict_finite_vec3(
                            l_rep.dict_get("gatePosition"),
                            [room_pos[0] + 5_000.0, room_pos[1], room_pos[2]],
                            "gateLink.gatePosition",
                        )?;
                        let dpos = parse_strict_finite_vec3(
                            l_rep.dict_get("destinationPos"),
                            [
                                base_pos[0] + (target_room_index as f64) * 500_000.0 - 10_000.0,
                                base_pos[1],
                                base_pos[2],
                            ],
                            "gateLink.destinationPos",
                        )?;
                        gate_links.push(DungeonGateLink {
                            target_room_index,
                            gate_position: gpos,
                            destination_pos: dpos,
                            locked: l_rep
                                .dict_get("locked")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(gate_locked),
                            label: l_rep
                                .dict_get("label")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            ..Default::default()
                        });
                    }
                }
            }

            parsed.push(DungeonRuntimeRoom {
                room_index: r_idx,
                room_id: i64::from(dungeon_id) * 100 + (r_idx as i64),
                room_name: r_name,
                position: room_pos,
                gate_destination_pos: gate_dest,
                gated: r_idx > 1 || has_entry_gate,
                disallow_mwd: r_disallow_mwd,
                gate_ball_id: None,
                gate_locked,
                objects,
                npc_groups,
                triggers,
                spawned: false,
                cleared: false,
                gate_links,
                ..Default::default()
            });
        }
        if !parsed.is_empty() {
            // Validate every room-targeted trigger clause against the full parsed room count
            // once all rooms are loaded so forward and compound references fail fast at parse
            // time instead of becoming silent runtime no-ops.
            fn validate_trigger_kind_room_bounds(
                kind: &DungeonTriggerKind,
                src_r_idx: usize,
                room_count: usize,
            ) -> Result<(), BridgeRpcError> {
                match kind {
                    DungeonTriggerKind::OnRoomEntered {
                        target_room_index: Some(tri),
                    } if *tri >= room_count => Err(invalid_dungeon_def(format!(
                        "Room {src_r_idx} OnRoomEntered targetRoomIndex={tri} out of bounds for dungeon with {room_count} room(s)"
                    ))),
                    DungeonTriggerKind::CompoundAnd { clauses }
                    | DungeonTriggerKind::CompoundOr { clauses } => {
                        for clause in clauses {
                            validate_trigger_kind_room_bounds(clause, src_r_idx, room_count)?;
                        }
                        Ok(())
                    }
                    _ => Ok(()),
                }
            }
            let room_count = parsed.len();
            let room_obj_lens: Vec<usize> = parsed.iter().map(|r| r.objects.len()).collect();
            for (src_r_idx, room) in parsed.iter_mut().enumerate() {
                room.gate_links.retain(|gl| gl.target_room_index < room_count);
                for trig in &room.triggers {
                    validate_trigger_kind_room_bounds(&trig.kind, src_r_idx, room_count)?;
                    if let Some(tri) = trig.target_room_index {
                        if tri >= room_count {
                            return Err(invalid_dungeon_def(format!(
                                "Room {src_r_idx} trigger actionTargetRoomIndex={tri} out of bounds for dungeon with {room_count} room(s)"
                            )));
                        }
                    }
                    let target_r_idx = trig.target_room_index.unwrap_or(src_r_idx);
                    let target_obj_len = room_obj_lens[target_r_idx];
                    let validate_action_obj_bounds = |act: &DungeonTriggerAction| -> Result<(), BridgeRpcError> {
                        match act {
                            DungeonTriggerAction::SpawnObject { object_index }
                                if *object_index >= target_obj_len =>
                            {
                                Err(invalid_dungeon_def(format!(
                                    "SpawnObject actionObjectIndex={object_index} out of bounds for target room {target_r_idx} with {target_obj_len} object(s)"
                                )))
                            }
                            DungeonTriggerAction::GrantLoot {
                                target_object_index: Some(idx),
                                ..
                            } if *idx >= target_obj_len => Err(invalid_dungeon_def(format!(
                                "GrantLoot targetObjectIndex={idx} out of bounds for target room {target_r_idx} with {target_obj_len} object(s)"
                            ))),
                            _ => Ok(()),
                        }
                    };
                    validate_action_obj_bounds(&trig.action)?;
                    for extra in &trig.extra_actions {
                        validate_action_obj_bounds(extra)?;
                    }
                }
            }
            return Ok((parsed, Vec::new()));
        }
    }

    Ok(resolve_rooms_and_objectives_with_content_fallback(
        ctx,
        sys_id,
        dungeon_id,
        dungeon_name,
        base_pos,
        has_entry_gate,
    ))
}

/// Resolves dungeon rooms and authored objectives from loaded wiki PvE runtime content first
/// (`pve_dungeon_content`), falling back cleanly to `build_sde_deadspace_rooms_db` with empty
/// objectives when no authored wiki entry exists.
pub(crate) fn resolve_rooms_and_objectives_with_content_fallback_db(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    mechanic_rng: &crate::rng::MechanicRng,
    sys_id: u32,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
) -> (Vec<DungeonRuntimeRoom>, Vec<DungeonObjective>) {
    if let Some(built) = crate::services::pve_dungeon_content::build_wiki_deadspace_rooms_db(
        sde,
        db,
        mechanic_rng,
        sys_id,
        DungeonTemplateId::new(dungeon_id),
        dungeon_name,
        base_pos,
        has_entry_gate,
    ) {
        return (built.rooms, built.objectives);
    }
    tracing::debug!(
        source = "SDE synthetic fallback (no authored wiki entry matched)",
        dungeon_id,
        dungeon_name = %dungeon_name,
        "Using synthetic SDE deadspace dungeon template"
    );
    (
        build_sde_deadspace_rooms_db(sde, db, sys_id, dungeon_id, dungeon_name, base_pos, has_entry_gate),
        Vec::new(),
    )
}

/// Resolves dungeon rooms and authored objectives from loaded wiki PvE runtime content first
/// (`pve_dungeon_content`), falling back cleanly to `build_sde_deadspace_rooms` with empty
/// objectives when no authored wiki entry exists.
pub(crate) fn resolve_rooms_and_objectives_with_content_fallback(
    ctx: &ServerContext,
    sys_id: u32,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
) -> (Vec<DungeonRuntimeRoom>, Vec<DungeonObjective>) {
    resolve_rooms_and_objectives_with_content_fallback_db(
        &ctx.sde,
        &ctx.db,
        &ctx.mechanic_rng,
        sys_id,
        dungeon_id,
        dungeon_name,
        base_pos,
        has_entry_gate,
    )
}

/// Resolves dungeon rooms from loaded wiki PvE runtime content first (`pve_dungeon_content`),
/// falling back cleanly to `build_sde_deadspace_rooms` when no authored wiki entry exists.
#[cfg(test)]
pub(crate) fn resolve_rooms_with_content_fallback(
    ctx: &ServerContext,
    sys_id: u32,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
) -> Vec<DungeonRuntimeRoom> {
    resolve_rooms_and_objectives_with_content_fallback(
        ctx,
        sys_id,
        dungeon_id,
        dungeon_name,
        base_pos,
        has_entry_gate,
    )
    .0
}

/// Resolves faction Deadspace NPC ship `TypeId`s (`(frigate_tid, cruiser_tid, commander_tid)`) from
/// `sde.npc_spawn_groups` (`62..=86`), matching `sde.dungeons[dungeon_id].faction_id` or regional pirate faction.
fn resolve_dungeon_faction_npc_types(
    sde: &eve_sde::SdeRegistry,
    sys_id: u32,
    dungeon_id: u32,
) -> (u32, u32, u32) {
    let faction_id = sde
        .dungeons
        .get(&dungeon_id)
        .and_then(|d| d.faction_id)
        .unwrap_or_else(|| {
            match crate::services::pve_exploration_seeding::pirate_faction_for_system(sde, sys_id) {
                crate::services::pve_exploration_seeding::PirateFaction::AngelCartel => 500_011,
                crate::services::pve_exploration_seeding::PirateFaction::BloodRaiders => 500_012,
                crate::services::pve_exploration_seeding::PirateFaction::Sansha => 500_019,
                crate::services::pve_exploration_seeding::PirateFaction::Serpentis => 500_020,
                crate::services::pve_exploration_seeding::PirateFaction::Guristas => 500_010,
            }
        });
    let (frig_sg, cruiser_sg, bs_sg) = match faction_id {
        500_011 => (66u32, 64u32, 63u32), // Angel Cartel
        500_012 => (71, 69, 68),          // Blood Raiders
        500_019 => (81, 79, 78),          // Sansha's Nation
        500_020 => (86, 84, 83),          // Serpentis
        _ => (76, 74, 73),                // Guristas
    };
    let pick = |sg_id: u32, fallback: u32| -> u32 {
        sde.npc_spawn_groups
            .get(&sg_id)
            .and_then(|g| g.npc_type_ids.first().copied())
            .unwrap_or(fallback)
    };
    let difficulty = sde
        .dungeons
        .get(&dungeon_id)
        .and_then(|d| d.difficulty)
        .unwrap_or(3);
    let frig_tid = pick(frig_sg, 16_981);
    let cruiser_tid = pick(cruiser_sg, 16_980);
    let boss_tid = if difficulty >= 4 {
        pick(bs_sg, cruiser_tid)
    } else {
        cruiser_tid
    };
    (frig_tid, cruiser_tid, boss_tid)
}

const GOLDEN_ANGLE_RAD: f64 = 2.399_963_229_728_653;
const DEFAULT_SDE_GAS_CLOUD_UNITS: u64 = 2_000;

fn sde_asteroid_radius_m(sde: &eve_sde::SdeRegistry, type_id: u32, ore_units: u64) -> f64 {
    let (base_radius, unit_vol) = sde
        .types
        .get(&type_id)
        .map(|t| (t.radius, t.volume))
        .unwrap_or((1.0, 0.1));
    if base_radius > 50.0 && base_radius.is_finite() {
        return base_radius;
    }
    let total_vol = (ore_units.max(1) as f64) * unit_vol.max(0.01);
    let equiv_r = ((3.0 * total_vol) / (4.0 * std::f64::consts::PI)).cbrt();
    (base_radius.max(1.0) * equiv_r * 18.0).clamp(120.0, 2_500.0)
}

fn sde_gas_cloud_radius_m(sde: &eve_sde::SdeRegistry, gas_type_id: u32) -> f64 {
    sde.types
        .get(&gas_type_id)
        .map(|t| {
            let base = if t.radius.is_finite() && t.radius > 0.0 {
                t.radius
            } else {
                100.0
            };
            (base * 15.0).clamp(500.0, 3_000.0)
        })
        .unwrap_or(1_500.0)
}

/// Appends SDE-authored asteroid rocks (`sde.dungeon_asteroids`) and harvestable gas clouds
/// (`sde.dungeon_gas_types`) into their corresponding rooms (`PVE-099`, `PVE-206`), honoring full
/// SDE `asteroid_count`s, exact SDE `room_id` assignments without 2-room folding, and SDE-derived
/// radii while preserving index `0` beacon/container objects.
/// DERIVED: golden-angle spiral placement offsets, `ore_units = 5_000`, `DEFAULT_SDE_GAS_CLOUD_UNITS = 2_000`,
/// and `* 18.0` / `* 15.0` visual radius scaling are server-derived geometry approximations over SDE type fields.
fn append_sde_dungeon_environmental_objects(
    sde: &eve_sde::SdeRegistry,
    dungeon_id: u32,
    sde_rooms: &[u32],
    room_positions: &[[f64; 3]],
    room_objects: &mut [Vec<DungeonRuntimeObject>],
) {
    if let Some(entries) = sde.dungeon_asteroids.get(&dungeon_id).filter(|v| !v.is_empty()) {
        let mut rock_indices = vec![0usize; room_objects.len()];
        for entry in entries {
            let room_slot = sde_rooms
                .iter()
                .position(|&rid| rid == entry.room_id)
                .unwrap_or(0)
                .min(room_objects.len().saturating_sub(1));
            let anchor = room_positions[room_slot];
            let target = &mut room_objects[room_slot];
            let idx_ref = &mut rock_indices[room_slot];
            let base_name = sde
                .types
                .get(&entry.type_id)
                .map(|t| t.name.clone())
                .unwrap_or_else(|| format!("Asteroid {}", entry.type_id));
            let ore_units = 5_000u64;
            let radius = sde_asteroid_radius_m(sde, entry.type_id, ore_units);
            let count = usize::try_from(entry.asteroid_count.max(1)).unwrap_or(1);
            for _ in 0..count {
                let idx_f = *idx_ref as f64;
                let angle = idx_f * GOLDEN_ANGLE_RAD;
                let dist = 3_200.0 + idx_f.sqrt() * 1_100.0;
                let y_off = (idx_f * 1.7).sin() * 450.0;
                *idx_ref += 1;
                target.push(DungeonRuntimeObject {
                    ball_id: 0,
                    type_id: entry.type_id,
                    name: base_name.clone(),
                    position: [
                        anchor[0] + angle.cos() * dist,
                        anchor[1] + y_off,
                        anchor[2] + angle.sin() * dist,
                    ],
                    radius,
                    is_container: false,
                    is_asteroid: true,
                    ore_initial_quantity: ore_units,
                    loot_items: Vec::new(),
                    spawned: false,
                    ..Default::default()
                });
            }
        }
    }

    if let Some(gas_types) = sde.dungeon_gas_types.get(&dungeon_id).filter(|v| !v.is_empty()) {
        if let (Some(r1_pos), Some(r1_objects)) = (room_positions.first().copied(), room_objects.first_mut()) {
            for (idx, &gas_tid) in gas_types.iter().enumerate() {
                let angle = (idx as f64) * GOLDEN_ANGLE_RAD;
                let dist = 4_500.0 + (idx as f64) * 900.0;
                let name = sde
                    .types
                    .get(&gas_tid)
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| format!("Gas Cloud {gas_tid}"));
                let radius = sde_gas_cloud_radius_m(sde, gas_tid);
                r1_objects.push(DungeonRuntimeObject {
                    ball_id: 0,
                    type_id: gas_tid,
                    name,
                    position: [
                        r1_pos[0] + angle.cos() * dist,
                        r1_pos[1],
                        r1_pos[2] + angle.sin() * dist,
                    ],
                    radius,
                    is_container: false,
                    is_asteroid: true,
                    ore_initial_quantity: DEFAULT_SDE_GAS_CLOUD_UNITS,
                    loot_items: Vec::new(),
                    spawned: false,
                    ..Default::default()
                });
            }
        }
    }
}

// DERIVED: Server-side Deadspace pocket & trigger topology synthesized from `sde.dungeons`
// (`name`, `archetype_id`, `faction_id`, `difficulty`), `sde_dungeon_asteroid_counts`,
// `sde_dungeon_gas_types`, and `sde.npc_spawn_groups` (`62..=86`), since CCP Tranquility FSD
// omits server-authored room trigger graphs and wave scripts. Honors real multi-room SDE room
// layouts (`sde.dungeon_asteroids`) when >= 3 rooms exist (`PVE-099`).
pub(crate) fn build_sde_deadspace_rooms_db(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    sys_id: u32,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
) -> Vec<DungeonRuntimeRoom> {
    let (frig_tid, cruiser_tid, boss_tid) =
        resolve_dungeon_faction_npc_types(sde, sys_id, dungeon_id);
    let (loot_tid, _) = if sys_id > 0 {
        crate::services::pve_exploration_seeding::pirate_commander_loot_for_system(sde, sys_id)
    } else {
        (19_419, "Overseer's Personal Effects")
    };
    let mut sde_rooms: Vec<u32> = sde
        .dungeon_asteroids
        .get(&dungeon_id)
        .map(|entries| entries.iter().map(|e| e.room_id).collect())
        .unwrap_or_default();
    sde_rooms.sort_unstable();
    sde_rooms.dedup();
    let room_count = sde_rooms.len().max(2);

    let r1_pos = if has_entry_gate {
        [base_pos[0] + 600_000.0, base_pos[1], base_pos[2]]
    } else {
        base_pos
    };
    let room_positions: Vec<[f64; 3]> = (0..room_count)
        .map(|idx| [r1_pos[0] + (idx as f64) * 600_000.0, r1_pos[1], r1_pos[2]])
        .collect();
    let mut room_objects: Vec<Vec<DungeonRuntimeObject>> = (0..room_count)
        .map(|idx| {
            let pos = room_positions[idx];
            if idx + 1 == room_count {
                vec![DungeonRuntimeObject {
                    ball_id: 0,
                    type_id: 23,
                    name: "Overseer Strongbox".into(),
                    position: [pos[0] + 1_500.0, pos[1], pos[2]],
                    radius: 400.0,
                    is_container: true,
                    loot_items: vec![(loot_tid, 1)],
                    spawned: false,
                    ..Default::default()
                }]
            } else {
                vec![DungeonRuntimeObject {
                    ball_id: 0,
                    type_id: 23,
                    name: "Deadspace Relay Beacon".into(),
                    position: [pos[0] + 2_200.0, pos[1], pos[2]],
                    radius: 250.0,
                    is_container: false,
                    loot_items: Vec::new(),
                    spawned: false,
                    ..Default::default()
                }]
            }
        })
        .collect();
    append_sde_dungeon_environmental_objects(
        sde,
        dungeon_id,
        &sde_rooms,
        &room_positions,
        &mut room_objects,
    );

    let use_sde_room_ids = sde_rooms.len() > 2;
    let mut rooms = Vec::with_capacity(room_count);
    for (idx, objects) in room_objects.into_iter().enumerate() {
        let r_idx = idx + 1;
        let is_final = idx + 1 == room_count;
        let pos = room_positions[idx];
        let synthetic_room_id = i64::from(dungeon_id) * 100 + (r_idx as i64);
        let room_id = if use_sde_room_ids {
            sde_rooms
                .get(idx)
                .map(|&rid| i64::from(rid))
                .unwrap_or(synthetic_room_id)
        } else {
            synthetic_room_id
        };
        let mwd_override = crate::services::pve_dungeon_editor::get_dungeon_or_room_mwd_override_db(
            db,
            i64::from(dungeon_id),
            Some(room_id),
        )
        .or_else(|| {
            (room_id != synthetic_room_id).then(|| {
                crate::services::pve_dungeon_editor::get_dungeon_or_room_mwd_override_db(
                    db,
                    i64::from(dungeon_id),
                    Some(synthetic_room_id),
                )
            }).flatten()
        });
        let (npc_groups, triggers, gate_locked) = if is_final {
            (
                vec![
                    DungeonNpcGroup {
                        group_id: 1,
                        wave: 1,
                        npc_specs: vec![(boss_tid, 1)],
                        npc_ball_ids: Vec::new(),
                        spawn_immediately: true,
                        spawned: false,
                        cleared: false,
                        ..Default::default()
                    },
                    DungeonNpcGroup {
                        group_id: 2,
                        wave: 2,
                        npc_specs: vec![(frig_tid, 1)],
                        npc_ball_ids: Vec::new(),
                        spawn_immediately: false,
                        spawned: false,
                        cleared: false,
                        ..Default::default()
                    },
                ],
                vec![
                    DungeonTrigger {
                        trigger_id: 1,
                        kind: DungeonTriggerKind::OnLoot {
                            container_ball_id: None,
                            target_object_index: Some(0),
                            item_type_id: None,
                        },
                        action: DungeonTriggerAction::SpawnNpcGroup(2),
                        fired: false,
                        ..Default::default()
                    },
                    DungeonTrigger {
                        trigger_id: 2,
                        kind: DungeonTriggerKind::OnKill {
                            target_npc_group: Some(1),
                            target_ball_id: None,
                        },
                        action: DungeonTriggerAction::CompleteDungeon,
                        fired: false,
                        ..Default::default()
                    },
                ],
                false,
            )
        } else {
            let relay_pos = objects
                .first()
                .map(|o| o.position)
                .unwrap_or([pos[0] + 2_200.0, pos[1], pos[2]]);
            (
                vec![
                    DungeonNpcGroup {
                        group_id: 1,
                        wave: 1,
                        npc_specs: vec![(frig_tid, 2)],
                        npc_ball_ids: Vec::new(),
                        spawn_immediately: true,
                        spawned: false,
                        cleared: false,
                        ..Default::default()
                    },
                    DungeonNpcGroup {
                        group_id: 2,
                        wave: 2,
                        npc_specs: vec![(cruiser_tid, 1)],
                        npc_ball_ids: Vec::new(),
                        spawn_immediately: false,
                        spawned: false,
                        cleared: false,
                        ..Default::default()
                    },
                ],
                vec![
                    DungeonTrigger {
                        trigger_id: 1,
                        kind: DungeonTriggerKind::OnApproach {
                            target_ball_id: None,
                            target_object_index: Some(0),
                            anchor_pos: relay_pos,
                            radius_m: 3_500.0,
                        },
                        action: DungeonTriggerAction::SpawnNpcGroup(2),
                        fired: false,
                        ..Default::default()
                    },
                    DungeonTrigger {
                        trigger_id: 2,
                        kind: DungeonTriggerKind::OnKill {
                            target_npc_group: Some(1),
                            target_ball_id: None,
                        },
                        action: DungeonTriggerAction::UnlockGate,
                        fired: false,
                        ..Default::default()
                    },
                ],
                true,
            )
        };
        rooms.push(DungeonRuntimeRoom {
            room_index: r_idx,
            room_id,
            room_name: format!("{dungeon_name} - Room {r_idx}"),
            position: pos,
            gate_destination_pos: [pos[0] - 10_000.0, pos[1], pos[2]],
            gated: idx > 0 || has_entry_gate,
            disallow_mwd: mwd_override,
            gate_ball_id: None,
            gate_locked,
            objects,
            npc_groups,
            triggers,
            spawned: false,
            cleared: false,
            ..Default::default()
        });
    }
    rooms
}

#[cfg(test)]
pub(crate) fn build_sde_deadspace_rooms(
    ctx: &ServerContext,
    sys_id: u32,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
) -> Vec<DungeonRuntimeRoom> {
    build_sde_deadspace_rooms_db(&ctx.sde, &ctx.db, sys_id, dungeon_id, dungeon_name, base_pos, has_entry_gate)
}

fn sde_dungeon_archetype_label(sde_dungeon: Option<&eve_sde::DungeonTemplate>) -> String {
    DungeonArchetype::from_sde_archetype_id(sde_dungeon.and_then(|d| d.archetype_id))
        .as_wire_label()
}

fn instance_to_pyrep(
    inst: &DungeonRuntimeInstance,
    sde: Option<&eve_sde::SdeRegistry>,
) -> PyRep {
    let sde_dungeon = sde.and_then(|s| s.dungeons.get(&inst.dungeon_id));
    let rooms_py: Vec<PyRep> = inst
        .rooms
        .iter()
        .map(|r| {
            PyRep::keyval([
                ("roomID", PyRep::Integer(r.room_id)),
                ("roomIndex", PyRep::Integer(r.room_index as i64)),
                ("roomName", PyRep::String(r.room_name.clone())),
                ("gated", PyRep::Bool(r.gated)),
                ("gateLocked", PyRep::Bool(r.gate_locked)),
                ("spawned", PyRep::Bool(r.spawned)),
                ("entered", PyRep::Bool(r.entered)),
                ("cleared", PyRep::Bool(r.cleared)),
                (
                    "disallowMWD",
                    PyRep::Bool(r.disallow_mwd.unwrap_or(inst.disallow_mwd)),
                ),
                (
                    "gateBallID",
                    r.gate_ball_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                ),
                (
                    "position",
                    PyRep::Tuple(vec![
                        PyRep::Real(r.position[0]),
                        PyRep::Real(r.position[1]),
                        PyRep::Real(r.position[2]),
                    ]),
                ),
                (
                    "gateDestinationPos",
                    PyRep::Tuple(vec![
                        PyRep::Real(r.gate_destination_pos[0]),
                        PyRep::Real(r.gate_destination_pos[1]),
                        PyRep::Real(r.gate_destination_pos[2]),
                    ]),
                ),
                (
                    "objectBallIDs",
                    PyRep::List(
                        r.objects
                            .iter()
                            .filter(|o| o.ball_id > 0)
                            .map(|o| PyRep::Integer(o.ball_id))
                            .collect(),
                    ),
                ),
                (
                    "objectTypeIDs",
                    PyRep::List(
                        r.objects
                            .iter()
                            .filter(|o| o.ball_id > 0)
                            .map(|o| PyRep::Integer(i64::from(o.type_id)))
                            .collect(),
                    ),
                ),
                (
                    "npcBallIDs",
                    PyRep::List(
                        r.npc_groups
                            .iter()
                            .flat_map(|g| g.npc_ball_ids.iter().copied())
                            .map(PyRep::Integer)
                            .collect(),
                    ),
                ),
                (
                    "triggersFired",
                    PyRep::Integer(r.triggers.iter().filter(|t| t.fired).count() as i64),
                ),
                (
                    "gateLinks",
                    PyRep::List(
                        r.gate_links
                            .iter()
                            .map(|gl| {
                                PyRep::keyval([
                                    (
                                        "gateBallID",
                                        gl.gate_ball_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                                    ),
                                    (
                                        "targetRoomIndex",
                                        PyRep::Integer(gl.target_room_index as i64),
                                    ),
                                    ("locked", PyRep::Bool(gl.locked)),
                                    ("label", PyRep::String(gl.label.clone())),
                                ])
                            })
                            .collect(),
                    ),
                ),
            ])
        })
        .collect();

    let objectives_py: Vec<PyRep> = inst
        .objectives
        .iter()
        .map(|o| {
            let status_str = match o.status {
                DungeonObjectiveStatus::Active => "active",
                DungeonObjectiveStatus::Completed => "completed",
                DungeonObjectiveStatus::Failed => "failed",
            };
            PyRep::keyval([
                ("objectiveID", PyRep::Integer(o.objective_id)),
                ("key", PyRep::String(o.key.clone())),
                ("title", PyRep::String(o.title.clone())),
                ("kind", PyRep::String(o.kind.clone())),
                ("status", PyRep::String(status_str.to_string())),
            ])
        })
        .collect();

    PyRep::keyval([
        ("instanceID", PyRep::Integer(inst.instance_id)),
        ("dungeonID", PyRep::Integer(i64::from(inst.dungeon_id))),
        ("dungeonName", PyRep::String(inst.dungeon_name.clone())),
        ("category", PyRep::String(inst.category.clone())),
        ("archetype", PyRep::String(inst.archetype.clone())),
        (
            "archetypeID",
            sde_dungeon
                .and_then(|d| d.archetype_id)
                .map(|v| PyRep::Integer(i64::from(v)))
                .unwrap_or(PyRep::None),
        ),
        (
            "factionID",
            sde_dungeon
                .and_then(|d| d.faction_id)
                .map(|v| PyRep::Integer(i64::from(v)))
                .unwrap_or(PyRep::None),
        ),
        (
            "difficulty",
            sde_dungeon
                .and_then(|d| d.difficulty)
                .map(|v| PyRep::Integer(i64::from(v)))
                .unwrap_or(PyRep::None),
        ),
        ("solarSystemID", PyRep::Integer(i64::from(inst.solar_system_id))),
        ("disallowMWD", PyRep::Bool(inst.disallow_mwd)),
        (
            "entryGateBallID",
            inst.entry_gate_ball_id
                .map(PyRep::Integer)
                .unwrap_or(PyRep::None),
        ),
        ("currentRoomIndex", PyRep::Integer(inst.current_room_index as i64)),
        ("activeObjectiveID", PyRep::Integer(inst.active_objective_id)),
        (
            "lastCompletedTaskID",
            inst.last_completed_task_id
                .map(PyRep::Integer)
                .unwrap_or(PyRep::None),
        ),
        (
            "completedTaskIDs",
            PyRep::List(inst.completed_task_ids.iter().copied().map(PyRep::Integer).collect()),
        ),
        ("completed", PyRep::Bool(inst.completed)),
        ("failed", PyRep::Bool(inst.failed)),
        ("despawned", PyRep::Bool(inst.despawned)),
        (
            "lootGraceUntilUnix",
            inst.loot_grace_until_unix
                .map(|v| PyRep::Integer(v as i64))
                .unwrap_or(PyRep::None),
        ),
        (
            "despawnAfterUnix",
            inst.despawn_after_unix
                .map(|v| PyRep::Integer(v as i64))
                .unwrap_or(PyRep::None),
        ),
        ("objectives", PyRep::List(objectives_py)),
        ("rooms", PyRep::List(rooms_py)),
    ])
}

pub async fn spawn_sde_dungeon_runtime_instance(
    ctx: &ServerContext,
    owner_char_id: i64,
    sys_id: u32,
    dungeon_id: u32,
    category: &str,
    base_pos: [f64; 3],
    has_entry_gate: bool,
) -> Result<i64, BridgeRpcError> {
    let existing = read_dungeon_runtime_store(ctx, |store| {
        store.instances.values().find_map(|inst| {
            (!instance_is_finished(inst)
                && inst.solar_system_id == sys_id
                && inst.dungeon_id == dungeon_id
                && inst.base_position == base_pos)
                .then_some(inst.instance_id)
        })
    });
    if let Some(inst_id) = existing {
        return Ok(inst_id);
    }

    let sde_dungeon = ctx.sde.dungeons.get(&dungeon_id);
    let dungeon_name = sde_dungeon
        .map(|d| d.name.trim().to_string())
        .unwrap_or_else(|| format!("Deadspace Dungeon {dungeon_id}"));
    let editor_disallow = crate::services::pve_dungeon_editor::is_dungeon_or_room_mwd_disallowed(
        ctx,
        i64::from(dungeon_id),
        None,
    );
    let sde_disallow = sde_dungeon.is_some_and(|d| {
        DungeonArchetype::from_sde_archetype_id(d.archetype_id).disallows_mwd_by_default()
    });
    let disallow_mwd = editor_disallow || sde_disallow;
    let (rooms, objectives) = resolve_rooms_and_objectives_with_content_fallback(
        ctx,
        sys_id,
        dungeon_id,
        &dungeon_name,
        base_pos,
        has_entry_gate,
    );
    let now = ctx.now_unix();
    let first_room_index = rooms.first().map(|r| r.room_index).unwrap_or(1);
    let fallback_obj_id = rooms.first().map(|r| r.room_id * 10 + 1).unwrap_or(0);
    let init_obj_id = select_active_objective_id(&objectives, first_room_index, fallback_obj_id);
    let inst_id = ctx.db.with_mut_snapshot(|snap| {
        let id = DungeonInstanceId::new(snap.alloc_entity_id()).as_i64();
        prune_stale_despawned_instances_in_snap(snap, now);
        let entry_gate_pos = has_entry_gate.then_some(base_pos);
        snap.dungeon_runtime.insert_instance(DungeonRuntimeInstance {
            instance_id: id,
            dungeon_id,
            dungeon_name: dungeon_name.clone(),
            category: category.to_string(),
            archetype: sde_dungeon_archetype_label(sde_dungeon),
            solar_system_id: sys_id,
            owner_char_id,
            base_position: base_pos,
            disallow_mwd,
            entry_gate_ball_id: None,
            entry_gate_pos,
            entry_gate_locked: false,
            current_room_index: if has_entry_gate { 0 } else { 1 },
            rooms,
            objectives,
            completed: false,
            despawned: false,
            active_objective_id: init_obj_id,
            last_completed_task_id: None,
            completed_task_ids: Vec::new(),
            created_unix: now,
            ..Default::default()
        });
        id
    });
    if ctx.systems.get_handle(sys_id).is_some() {
        materialize_dungeon_room_entities(ctx, sys_id, inst_id, 0).await?;
        if !has_entry_gate && !matches!(category, "Expedition" | "Escalation") {
            on_dungeon_room_entered(ctx, sys_id, inst_id, 0, owner_char_id).await;
        }
    }
    Ok(inst_id)
}

pub async fn spawn_dungeon_instance(
    ctx: &ServerContext,
    char_id: i64,
    default_sys_id: Option<u32>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let sys_id = kwargs
        .get("solarSystemID")
        .and_then(|v| v.as_i64())
        .and_then(|v| u32::try_from(v).ok())
        .or(default_sys_id)
        .ok_or_else(|| BridgeRpcError::user_error("MustBeInSpace"))?;
    let dungeon_id = kwargs
        .get("dungeonID")
        .and_then(|v| v.as_i64())
        .or_else(|| args.first().and_then(|a| a.as_i64()))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(2001);
    let sde_dungeon = ctx.sde.dungeons.get(&dungeon_id);
    let dungeon_name = kwargs
        .get("dungeonName")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| sde_dungeon.map(|d| d.name.clone()))
        .unwrap_or_else(|| format!("Deadspace Dungeon {dungeon_id}"));
    let category = kwargs
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("Deadspace")
        .to_string();
    let base_pos = parse_strict_finite_vec3(
        kwargs.get("position"),
        [120_000_000.0, 0.0, 80_000_000.0],
        "position",
    )?;
    let has_entry_gate = kwargs
        .get("hasEntryGate")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let editor_disallow = crate::services::pve_dungeon_editor::is_dungeon_or_room_mwd_disallowed(
        ctx,
        i64::from(dungeon_id),
        None,
    );
    let sde_disallow = sde_dungeon.is_some_and(|d| {
        DungeonArchetype::from_sde_archetype_id(d.archetype_id)
            .disallows_mwd_for_exploration_site()
    });
    let disallow_mwd = kwargs
        .get("disallowMWD")
        .and_then(|v| v.as_bool())
        .unwrap_or(editor_disallow || sde_disallow);

    let (rooms, objectives) = parse_rooms_and_objectives_from_pyrep(
        ctx,
        sys_id,
        dungeon_id,
        &dungeon_name,
        base_pos,
        has_entry_gate,
        kwargs.get("rooms").or_else(|| args.get(1)),
    )?;
    let now = ctx.now_unix();
    let first_room_index = rooms.first().map(|r| r.room_index).unwrap_or(1);
    let fallback_obj_id = rooms.first().map(|r| r.room_id * 10 + 1).unwrap_or(0);
    let init_obj_id = select_active_objective_id(&objectives, first_room_index, fallback_obj_id);
    let inst_id = ctx.db.with_mut_snapshot(|snap| {
        let id = DungeonInstanceId::new(snap.alloc_entity_id()).as_i64();
        prune_stale_despawned_instances_in_snap(snap, now);
        let entry_gate_pos = has_entry_gate.then_some([
            base_pos[0] - 25_000.0,
            base_pos[1],
            base_pos[2],
        ]);
        snap.dungeon_runtime.insert_instance(DungeonRuntimeInstance {
            instance_id: id,
            dungeon_id,
            dungeon_name: dungeon_name.clone(),
            category: category.clone(),
            archetype: sde_dungeon_archetype_label(sde_dungeon),
            solar_system_id: sys_id,
            owner_char_id: char_id,
            base_position: base_pos,
            disallow_mwd,
            entry_gate_ball_id: None,
            entry_gate_pos,
            entry_gate_locked: false,
            current_room_index: if has_entry_gate { 0 } else { 1 },
            rooms,
            objectives,
            completed: false,
            despawned: false,
            active_objective_id: init_obj_id,
            last_completed_task_id: None,
            completed_task_ids: Vec::new(),
            created_unix: now,
            ..Default::default()
        });
        id
    });

    if ctx.systems.get_handle(sys_id).is_some() {
        materialize_dungeon_room_entities(ctx, sys_id, inst_id, 0).await?;
        if !has_entry_gate {
            on_dungeon_room_entered(ctx, sys_id, inst_id, 0, char_id).await;
        }
    }

    let rep = read_dungeon_runtime_store(ctx, |store| {
        store
            .get_instance(DungeonInstanceId::new(inst_id))
            .map(|inst| instance_to_pyrep(inst, Some(&ctx.sde)))
            .unwrap_or(PyRep::None)
    });
    Ok(rep)
}

pub fn get_dungeon_instance_state(ctx: &ServerContext, inst_id: i64) -> Result<PyRep, BridgeRpcError> {
    read_dungeon_runtime_store(ctx, |store| {
        store
            .get_instance(DungeonInstanceId::new(inst_id))
            .map(|inst| instance_to_pyrep(inst, Some(&ctx.sde)))
            .ok_or_else(|| BridgeRpcError::user_error("DungeonInstanceNotFound"))
    })
}

pub async fn check_dungeon_triggers(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    ship_id: i64,
) -> usize {
    on_dungeon_approach(ctx, char_id, sys_id, ship_id, None).await
}

const MAX_TRIGGER_COMPOUND_DEPTH: usize = 4;

pub(crate) fn parse_dungeon_trigger_kind(
    t_rep: &PyRep,
    objects: &[DungeonRuntimeObject],
    room_pos: [f64; 3],
    depth: usize,
) -> Result<DungeonTriggerKind, BridgeRpcError> {
    let raw_kind = t_rep
        .dict_get("kind")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid_dungeon_def("trigger must specify a non-empty string 'kind'"))?;
    let kind_str = raw_kind.to_ascii_lowercase();
    match kind_str.as_str() {
        "kill" | "onkill" | "on_kill" => Ok(DungeonTriggerKind::OnKill {
            target_npc_group: parse_strict_opt_u8(t_rep.dict_get("targetGroup"), "targetGroup")?,
            target_ball_id: t_rep
                .dict_get("targetBallID")
                .or_else(|| t_rep.dict_get("targetBallId"))
                .and_then(|v| v.as_i64())
                .filter(|&b| b > 0),
        }),
        "approach" | "onapproach" | "on_approach" => {
            let target_obj_idx = parse_strict_opt_object_index(
                t_rep.dict_get("targetObjectIndex"),
                objects.len(),
                "targetObjectIndex",
            )?;
            let radius_m = parse_strict_finite_radius(
                t_rep.dict_get("radius"),
                5_000.0,
                "trigger.radius",
            )?;
            let anchor = target_obj_idx
                .and_then(|oi| objects.get(oi))
                .map(|o| o.position)
                .unwrap_or(room_pos);
            Ok(DungeonTriggerKind::OnApproach {
                target_ball_id: None,
                target_object_index: target_obj_idx,
                anchor_pos: anchor,
                radius_m,
            })
        }
        "loot" | "onloot" | "on_loot" => Ok(DungeonTriggerKind::OnLoot {
            container_ball_id: None,
            target_object_index: parse_strict_opt_object_index(
                t_rep.dict_get("targetObjectIndex"),
                objects.len(),
                "targetObjectIndex",
            )?,
            item_type_id: t_rep
                .dict_get("itemTypeID")
                .or_else(|| t_rep.dict_get("itemTypeId"))
                .and_then(|v| v.as_i64())
                .and_then(|v| u32::try_from(v).ok()),
        }),
        "cargo_delivered" | "oncargodelivered" | "on_cargo_delivered" | "deliver_cargo" => {
            Ok(DungeonTriggerKind::OnCargoDelivered {
                container_ball_id: None,
                target_object_index: parse_strict_opt_object_index(
                    t_rep.dict_get("targetObjectIndex"),
                    objects.len(),
                    "targetObjectIndex",
                )?,
                target_object_tag: t_rep
                    .dict_get("targetTag")
                    .or_else(|| t_rep.dict_get("targetObjectTag"))
                    .or_else(|| t_rep.dict_get("tag"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                item_type_id: t_rep
                    .dict_get("itemTypeID")
                    .or_else(|| t_rep.dict_get("itemTypeId"))
                    .and_then(|v| v.as_i64())
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&id| id > 0),
                required_quantity: t_rep
                    .dict_get("requiredQuantity")
                    .and_then(|v| v.as_i64())
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(1)
                    .max(1),
            })
        }
        "can_hacked" | "oncanhacked" | "on_can_hacked" | "hack_can" | "container_hacked" => {
            Ok(DungeonTriggerKind::OnCanHacked {
                target_object_index: parse_strict_opt_object_index(
                    t_rep.dict_get("targetObjectIndex"),
                    objects.len(),
                    "targetObjectIndex",
                )?,
                target_object_tag: t_rep
                    .dict_get("targetTag")
                    .or_else(|| t_rep.dict_get("targetObjectTag"))
                    .or_else(|| t_rep.dict_get("tag"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                container_ball_id: t_rep
                    .dict_get("containerBallID")
                    .or_else(|| t_rep.dict_get("containerBallId"))
                    .and_then(|v| v.as_i64())
                    .filter(|&id| id > 0),
            })
        }
        "ore_depleted" | "onoredepleted" | "on_ore_depleted" | "mine_ore" | "asteroid_depleted"
        | "mining_complete" => {
            let required_units = t_rep
                .dict_get("requiredUnits")
                .and_then(|v| v.as_i64())
                .and_then(|v| u64::try_from(v).ok())
                .filter(|&u| u > 0);
            let require_full_depletion = t_rep
                .dict_get("requireFullDepletion")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| required_units.is_none());
            Ok(DungeonTriggerKind::OnOreDepleted {
                target_object_index: parse_strict_opt_object_index(
                    t_rep.dict_get("targetObjectIndex"),
                    objects.len(),
                    "targetObjectIndex",
                )?,
                target_object_tag: t_rep
                    .dict_get("targetTag")
                    .or_else(|| t_rep.dict_get("targetObjectTag"))
                    .or_else(|| t_rep.dict_get("tag"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                asteroid_ball_id: t_rep
                    .dict_get("asteroidBallID")
                    .or_else(|| t_rep.dict_get("asteroidBallId"))
                    .and_then(|v| v.as_i64())
                    .filter(|&id| id > 0),
                ore_type_id: t_rep
                    .dict_get("oreTypeID")
                    .or_else(|| t_rep.dict_get("oreTypeId"))
                    .and_then(|v| v.as_i64())
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&id| id > 0),
                required_units,
                require_full_depletion,
            })
        }
        "structure_destroyed" | "onstructuredestroyed" | "on_structure_destroyed"
        | "destroy_structure" | "object_destroyed" => {
            Ok(DungeonTriggerKind::OnStructureDestroyed {
                target_ball_id: None,
                target_object_index: parse_strict_opt_object_index(
                    t_rep.dict_get("targetObjectIndex"),
                    objects.len(),
                    "targetObjectIndex",
                )?,
                target_tag: t_rep
                    .dict_get("targetTag")
                    .or_else(|| t_rep.dict_get("tag"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                target_type_id: t_rep
                    .dict_get("targetTypeID")
                    .or_else(|| t_rep.dict_get("targetTypeId"))
                    .and_then(|v| v.as_i64())
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|&id| id > 0),
            })
        }
        "kill_tagged" | "onkilltagged" | "killtagged" => Ok(DungeonTriggerKind::OnKillTagged {
            target_tag: t_rep
                .dict_get("targetTag")
                .or_else(|| t_rep.dict_get("tag"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            required_kills: t_rep
                .dict_get("requiredKills")
                .and_then(|v| v.as_i64())
                .and_then(|v| u32::try_from(v).ok())
                .map(|n| n.max(1)),
            type_ids: match t_rep
                .dict_get("typeIDs")
                .or_else(|| t_rep.dict_get("typeIds"))
            {
                Some(PyRep::List(list) | PyRep::Tuple(list)) => list
                    .iter()
                    .take(32)
                    .filter_map(|e| e.as_i64().and_then(|v| u32::try_from(v).ok()))
                    .collect(),
                _ => Vec::new(),
            },
        }),
        "kill_count" | "onkillcount" | "killcount" => Ok(DungeonTriggerKind::OnKillCount {
            target_npc_group: parse_strict_opt_u8(t_rep.dict_get("targetGroup"), "targetGroup")?,
            required_kills: t_rep
                .dict_get("requiredKills")
                .and_then(|v| v.as_i64())
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(1)
                .max(1),
        }),
        "timer" | "ontimer" | "on_timer" => Ok(DungeonTriggerKind::OnTimer {
            delay_secs: parse_strict_opt_u64(t_rep.dict_get("delaySecs"), "delaySecs")?.unwrap_or(0),
            timer_id: t_rep
                .dict_get("timerID")
                .or_else(|| t_rep.dict_get("timerId"))
                .and_then(|v| v.as_str())
                .map(|s| {
                    if s.is_empty() || s.starts_with("__") {
                        String::new()
                    } else {
                        s.to_string()
                    }
                }),
            after_group_cleared: parse_strict_opt_u8(
                t_rep.dict_get("afterGroupCleared"),
                "afterGroupCleared",
            )?,
        }),
        "room_entered" | "onroomentered" | "roomentered" | "enter" => {
            Ok(DungeonTriggerKind::OnRoomEntered {
                target_room_index: parse_strict_opt_nonneg_index(
                    t_rep.dict_get("targetRoomIndex"),
                    "targetRoomIndex",
                )?,
            })
        }
        "npc_damaged" | "onnpcdamaged" | "npcdamaged" | "damaged" => {
            let hull_or_shield_below_pct = match t_rep
                .dict_get("belowPct")
                .or_else(|| t_rep.dict_get("hullOrShieldBelowPct"))
            {
                None | Some(PyRep::None) => 50u8,
                Some(v) => {
                    let raw = v.as_i64().ok_or_else(|| {
                        invalid_dungeon_def("belowPct/hullOrShieldBelowPct must be an integer")
                    })?;
                    if !(0..=100).contains(&raw) {
                        return Err(invalid_dungeon_def(format!(
                            "belowPct={raw} must be within 0..=100"
                        )));
                    }
                    raw as u8
                }
            };
            Ok(DungeonTriggerKind::OnNpcDamaged {
                target_npc_group: parse_strict_opt_u8(t_rep.dict_get("targetGroup"), "targetGroup")?,
                target_tag: t_rep
                    .dict_get("targetTag")
                    .or_else(|| t_rep.dict_get("tag"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                target_ball_id: t_rep
                    .dict_get("targetBallID")
                    .or_else(|| t_rep.dict_get("targetBallId"))
                    .and_then(|v| v.as_i64())
                    .filter(|&b| b > 0),
                hull_or_shield_below_pct,
                on_first_attack: t_rep
                    .dict_get("onFirstAttack")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })
        }
        "and" | "compound_and" | "compoundand" => {
            if depth >= MAX_TRIGGER_COMPOUND_DEPTH {
                return Err(invalid_dungeon_def(format!(
                    "Compound trigger nesting exceeds max depth {MAX_TRIGGER_COMPOUND_DEPTH}"
                )));
            }
            let mut clauses = Vec::new();
            if let Some(PyRep::List(list) | PyRep::Tuple(list)) = t_rep.dict_get("clauses") {
                for c in list.iter().take(16) {
                    clauses.push(parse_dungeon_trigger_kind(c, objects, room_pos, depth + 1)?);
                }
            }
            if clauses.is_empty() {
                return Err(invalid_dungeon_def(
                    "CompoundAnd trigger must declare at least one clause",
                ));
            }
            Ok(DungeonTriggerKind::CompoundAnd { clauses })
        }
        "or" | "compound_or" | "compoundor" => {
            if depth >= MAX_TRIGGER_COMPOUND_DEPTH {
                return Err(invalid_dungeon_def(format!(
                    "Compound trigger nesting exceeds max depth {MAX_TRIGGER_COMPOUND_DEPTH}"
                )));
            }
            let mut clauses = Vec::new();
            if let Some(PyRep::List(list) | PyRep::Tuple(list)) = t_rep.dict_get("clauses") {
                for c in list.iter().take(16) {
                    clauses.push(parse_dungeon_trigger_kind(c, objects, room_pos, depth + 1)?);
                }
            }
            if clauses.is_empty() {
                return Err(invalid_dungeon_def(
                    "CompoundOr trigger must declare at least one clause",
                ));
            }
            Ok(DungeonTriggerKind::CompoundOr { clauses })
        }
        _ => Err(invalid_dungeon_def(format!(
            "Unknown dungeon trigger kind '{raw_kind}'"
        ))),
    }
}

/// Evaluates `OnApproach` triggers via [`triggers::on_dungeon_approach_impl`] (`OWN-R5-01`, `PVE-212`).
pub async fn on_dungeon_approach(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    ship_id: i64,
    target_id_opt: Option<i64>,
) -> usize {
    triggers::on_dungeon_approach_impl(DungeonRuntimeDeps::from_ctx(ctx), char_id, sys_id, ship_id, target_id_opt).await
}

/// Evaluates `OnLoot` triggers and post-completion loot-grace expiry via [`triggers::on_dungeon_item_looted_impl`] (`PVE-207`).
pub async fn on_dungeon_item_looted(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    container_ball_id: i64,
    item_type_id: TypeId,
) {
    triggers::on_dungeon_item_looted_impl(DungeonRuntimeDeps::from_ctx(ctx), char_id, sys_id_opt, container_ball_id, item_type_id).await;
}

pub fn record_dungeon_progression_events(
    inst: &mut DungeonRuntimeInstance,
    events: &[(i64, i64)],
) {
    for &(task_id, next_obj_id) in events {
        if !inst.completed_task_ids.contains(&task_id) {
            inst.completed_task_ids.push(task_id);
        }
        inst.last_completed_task_id = Some(task_id);
        inst.active_objective_id = next_obj_id;
    }
}

pub fn dispatch_dungeon_notify_actions(
    db: &eve_db::WorldRepository,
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
    char_id: i64,
    progression_events: &[(i64, i64)],
) {
    for &(task_id, objective_id) in progression_events {
        crate::services::notify_emitters_ess_bounties::emit_progression_task_completed_with_db(
            db,
            pending_notifications,
            notify_tx,
            char_id,
            task_id,
        );
        crate::services::notify_emitters_ess_bounties::emit_progression_advanced_with_db(
            db,
            pending_notifications,
            notify_tx,
            char_id,
            objective_id,
            task_id,
        );
    }
}

fn room_contains_ship_pos(
    inst: &DungeonRuntimeInstance,
    r_idx: usize,
    room: &DungeonRuntimeRoom,
    ship_pos: DVec3,
) -> bool {
    super::pve_dungeon_runtime::room_contains_pocket_pos(
        inst,
        r_idx,
        room,
        [ship_pos.x, ship_pos.y, ship_pos.z],
        POCKET_RADIUS_M,
    )
}

/// Resolves the active pocket room containing `ship_pos` (`PVE-204`).
/// Evaluates every entered/active room in `inst.rooms` by the pilot's physical coordinates
/// rather than relying solely on the instance-wide `current_room_index`, so two pilots in
/// different rooms of the same dungeon each receive their own room's MWD policy.
fn resolve_current_pocket_room_at_pos(
    inst: &DungeonRuntimeInstance,
    ship_pos: DVec3,
) -> Option<&DungeonRuntimeRoom> {
    let ship_arr = ship_pos.to_array();
    inst.rooms
        .iter()
        .enumerate()
        .filter(|&(idx, r)| {
            super::pve_dungeon_runtime::is_dungeon_room_active(inst, idx, r)
                && room_contains_ship_pos(inst, idx, r, ship_pos)
        })
        .min_by(|(_, a), (_, b)| {
            dist3(ship_arr, a.position).total_cmp(&dist3(ship_arr, b.position))
        })
        .map(|(_, r)| r)
}

/// Returns `true` if `ship_pos` in `sys_id` is inside an active deadspace dungeon pocket whose
/// dungeon or room data disallows Microwarpdrive activation (`feat:pve.deadspace-pocket-rules`).
pub fn is_ship_in_mwd_disallowed_dungeon_pocket(
    ctx: &ServerContext,
    sys_id: u32,
    ship_pos: DVec3,
) -> bool {
    read_dungeon_runtime_store(ctx, |store| {
        for inst in store.instances.values() {
            if instance_is_finished(inst) || inst.solar_system_id != sys_id {
                continue;
            }
            if let Some(room) = resolve_current_pocket_room_at_pos(inst, ship_pos) {
                return room.disallow_mwd.unwrap_or(inst.disallow_mwd);
            }
        }
        false
    })
}

/// Refuses direct `CmdWarpToStuff` into a gated deadspace dungeon room or Homefront inner pocket
/// that must be entered via its acceleration gate (`feat:pve.deadspace-pocket-rules`, `R16`).
pub fn check_warp_target_blocked_by_gated_dungeon_room(
    ctx: &ServerContext,
    sys_id: u32,
    target_pos: DVec3,
    target_ball_id: Option<i64>,
) -> Result<(), BridgeRpcError> {
    let target_arr = [target_pos.x, target_pos.y, target_pos.z];
    let blocked = read_dungeon_runtime_store(ctx, |store| {
        for inst in store.instances.values() {
            if instance_is_finished(inst) || inst.solar_system_id != sys_id {
                continue;
            }
            for (r_idx, room) in inst.rooms.iter().enumerate() {
                let is_gated = r_idx > 0
                    || room.gated
                    || inst.entry_gate_pos.is_some()
                    || inst.entry_gate_ball_id.is_some();
                if !is_gated {
                    continue;
                }
                let matches_ball = target_ball_id.is_some_and(|tid| {
                    room.objects.iter().any(|o| o.ball_id == tid)
                        || room.gate_ball_id == Some(tid)
                        || room.gate_links.iter().any(|gl| gl.gate_ball_id == Some(tid))
                });
                let matches_pos = super::pve_dungeon_runtime::room_contains_pocket_pos(
                    inst,
                    r_idx,
                    room,
                    target_arr,
                    POCKET_RADIUS_M,
                );
                if matches_ball || matches_pos {
                    return true;
                }
            }
        }
        for hf in store.homefront_runtimes.values() {
            if hf.completed || hf.failed || hf.solar_system_id != sys_id {
                continue;
            }
            let pocket_distinct_from_outer =
                dist3(hf.pocket_position, hf.site_position) > POCKET_RADIUS_M;
            let matches_pos =
                pocket_distinct_from_outer && dist3(target_arr, hf.pocket_position) <= POCKET_RADIUS_M;
            if matches_pos {
                return true;
            }
        }
        false
    });

    if blocked {
        return Err(BridgeRpcError {
            code: "WarpBlockedByDeadspacePocket".into(),
            message: "Cannot warp directly into a gated deadspace pocket; use the acceleration gate".into(),
            client_error: None,
        });
    }
    Ok(())
}

/// Checks if `ship_id` in `sys_id` is inside a deadspace pocket that disallows MWD activation.
pub async fn check_deadspace_mwd_disallowed(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    sys_id: u32,
    ship_id: i64,
) -> Result<(), BridgeRpcError> {
    let ship_pos = sys
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
        .map(|(_, b)| b.position)
        .unwrap_or(DVec3::ZERO);
    if is_ship_in_mwd_disallowed_dungeon_pocket(ctx, sys_id, ship_pos) {
        let has_explicit_room_flag = read_dungeon_runtime_store(ctx, |st| {
            st.instances.values().any(|i| {
                !instance_is_finished(i)
                    && i.solar_system_id == sys_id
                    && resolve_current_pocket_room_at_pos(i, ship_pos)
                        .is_some_and(|r| r.disallow_mwd == Some(true))
            })
        });
        if !has_explicit_room_flag {
            return crate::services::pve_dungeon_runtime::check_deadspace_mwd_allowed(ctx, sys_id, ship_pos.to_array());
        }
        return Err(BridgeRpcError {
            code: "MicroWarpdriveDisallowedInDeadspace".into(),
            message: "Microwarpdrive activation is disallowed in this deadspace pocket".into(),
            client_error: None,
        });
    }
    Ok(())
}

pub fn register_sde_operation_dungeon_instance(
    ctx: &ServerContext,
    owner_char_id: i64,
    sys_id: u32,
    dungeon_id: u32,
) -> i64 {
    let base_pos = [0.0, 0.0, 0.0];
    let existing = read_dungeon_runtime_store(ctx, |store| {
        store.instances.values().find_map(|inst| {
            (!instance_is_finished(inst)
                && inst.solar_system_id == sys_id
                && inst.dungeon_id == dungeon_id)
                .then_some(inst.instance_id)
        })
    });
    if let Some(inst_id) = existing {
        return inst_id;
    }
    let sde_dungeon = ctx.sde.dungeons.get(&dungeon_id);
    let dungeon_name = sde_dungeon
        .map(|d| d.name.trim().to_string())
        .unwrap_or_else(|| format!("Operation Dungeon {dungeon_id}"));
    let disallow_mwd = sde_dungeon.is_some_and(|d| {
        DungeonArchetype::from_sde_archetype_id(d.archetype_id).disallows_mwd_by_default()
    });
    let (mut rooms, objectives) = resolve_rooms_and_objectives_with_content_fallback(
        ctx,
        sys_id,
        dungeon_id,
        &dungeon_name,
        base_pos,
        false,
    );
    let now = ctx.now_unix();
    if let Some(r0) = rooms.first_mut() {
        r0.entered = true;
        r0.entered_unix = Some(now);
    }
    let total_rooms = rooms.len().max(1) as u8;
    let first_room_index = rooms.first().map(|r| r.room_index).unwrap_or(1);
    let room_id = rooms.first().map(|r| r.room_id).unwrap_or(i64::from(dungeon_id) * 100 + 1);
    let init_obj_id = select_active_objective_id(&objectives, first_room_index, 0);
    let inst_id = ctx.db.with_mut_snapshot(|snap| {
        let id = DungeonInstanceId::new(snap.alloc_entity_id()).as_i64();
        prune_stale_despawned_instances_in_snap(snap, now);
        snap.dungeon_runtime.insert_instance(DungeonRuntimeInstance {
            instance_id: id,
            dungeon_id,
            dungeon_name: dungeon_name.clone(),
            category: "Operation".to_string(),
            archetype: sde_dungeon_archetype_label(sde_dungeon),
            solar_system_id: sys_id,
            owner_char_id,
            base_position: base_pos,
            disallow_mwd,
            entry_gate_ball_id: None,
            entry_gate_pos: None,
            entry_gate_locked: false,
            current_room_index: 1,
            rooms,
            objectives,
            completed: false,
            despawned: false,
            created_unix: now,
            active_objective_id: init_obj_id,
            completed_task_ids: Vec::new(),
            last_completed_task_id: None,
            ..Default::default()
        });
        id
    });
    let expiry_ft = unix_to_filetime_ticks(now.saturating_add(86_400));
    emit_dungeon_progression_notifications(
        ctx, owner_char_id, sys_id, "Operation", &dungeon_name, i64::from(dungeon_id),
        inst_id, room_id, base_pos, 1, total_rooms, false, expiry_ft,
    );
    inst_id
}

#[cfg(test)]
#[path = "pve_dungeon_runtime_rpc_tests.rs"]
mod pve_dungeon_runtime_rpc_tests;

