//! `pve_dungeon_editor` — GM Dungeon & Level Editor persistence, room/object CRUD, and ballpark synchronization (`feat:admin.gm-dungeon-editor`, `rpc:dungeon.DEGetRooms`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SolarSystemId;
use glam::DVec3;
use std::collections::{BTreeMap, HashMap};

pub use eve_db::{
    DungeonEditorRoom, DungeonEditorStore, DungeonRoomObject, GmActiveEditorState,
};

pub fn set_dungeon_disallow_mwd(ctx: &ServerContext, dungeon_id: i64, disallow: bool) {
    with_dungeon_editor_store(ctx, |store| {
        store.dungeon_disallow_mwd.insert(dungeon_id, disallow);
    });
}

pub fn set_room_disallow_mwd(ctx: &ServerContext, room_id: i64, disallow: bool) -> bool {
    with_dungeon_editor_store(ctx, |store| {
        for rooms in store.rooms_by_dungeon.values_mut() {
            if let Some(r) = rooms.iter_mut().find(|r| r.room_id == room_id) {
                r.disallow_mwd = disallow;
                return true;
            }
        }
        false
    })
}

pub(crate) fn get_dungeon_or_room_mwd_override_db(
    db: &eve_db::WorldRepository,
    dungeon_id: i64,
    room_id_opt: Option<i64>,
) -> Option<bool> {
    db.with_snapshot(|snap| {
        let store = &snap.dungeon_editor;
        if let Some(rid) = room_id_opt {
            if let Some(rooms) = store.rooms_by_dungeon.get(&dungeon_id) {
                if let Some(r) = rooms.iter().find(|r| r.room_id == rid) {
                    return Some(r.disallow_mwd);
                }
            }
        }
        store.dungeon_disallow_mwd.get(&dungeon_id).copied()
    })
}

pub fn get_dungeon_or_room_mwd_override(
    ctx: &ServerContext,
    dungeon_id: i64,
    room_id_opt: Option<i64>,
) -> Option<bool> {
    get_dungeon_or_room_mwd_override_db(&ctx.db, dungeon_id, room_id_opt)
}

pub(crate) fn is_dungeon_or_room_mwd_disallowed_db(
    db: &eve_db::WorldRepository,
    dungeon_id: i64,
    room_id_opt: Option<i64>,
) -> bool {
    db.with_snapshot(|snap| {
        let store = &snap.dungeon_editor;
        if store.dungeon_disallow_mwd.get(&dungeon_id).copied().unwrap_or(false) {
            return true;
        }
        if let Some(rid) = room_id_opt {
            if let Some(rooms) = store.rooms_by_dungeon.get(&dungeon_id) {
                if rooms.iter().any(|r| r.room_id == rid && r.disallow_mwd) {
                    return true;
                }
            }
        }
        false
    })
}

pub fn is_dungeon_or_room_mwd_disallowed(
    ctx: &ServerContext,
    dungeon_id: i64,
    room_id_opt: Option<i64>,
) -> bool {
    is_dungeon_or_room_mwd_disallowed_db(&ctx.db, dungeon_id, room_id_opt)
}

/// Seeds default rooms strictly from SDE `dungeon_asteroids` and `dungeon_gas_types` tables.
/// Dungeons without SDE asteroid or gas room entries start with an empty room list until rooms
/// are added via `EditRoom`.
pub fn build_default_rooms_for_sde_dungeon(
    ctx: &ServerContext,
    d: &eve_sde::DungeonTemplate,
) -> Vec<DungeonEditorRoom> {
    build_default_rooms_from_sde(&ctx.sde, d)
}

fn build_default_rooms_from_sde(
    sde: &eve_sde::SdeRegistry,
    d: &eve_sde::DungeonTemplate,
) -> Vec<DungeonEditorRoom> {
    let did = d.dungeon_id;
    if let Some(entries) = sde.dungeon_asteroids.get(&did).filter(|e| !e.is_empty()) {
        let mut by_room: BTreeMap<u32, Vec<&eve_sde::DungeonAsteroidEntry>> = BTreeMap::new();
        for e in entries {
            by_room.entry(e.room_id).or_default().push(e);
        }
        // DERIVED: Room names and deterministic grid offsets derived from SDE dungeon_asteroids entries.
        return by_room
            .into_iter()
            .enumerate()
            .map(|(r_idx, (room_id, room_entries))| {
                let objects = room_entries
                    .into_iter()
                    .enumerate()
                    .map(|(o_idx, entry)| DungeonRoomObject {
                        object_id: 1_960_000_000 + (room_id as i64) * 100 + (o_idx as i64) + 1,
                        room_id: room_id as i64,
                        type_id: entry.type_id,
                        quantity: entry.asteroid_count.max(1) as i64,
                        radius: 2_500.0,
                        x: (o_idx as f64) * 5_000.0,
                        y: 0.0,
                        z: (r_idx as f64) * 25_000.0,
                        yaw: 0.0,
                        pitch: 0.0,
                        roll: 0.0,
                    })
                    .collect();
                DungeonEditorRoom {
                    room_id: room_id as i64,
                    room_name: format!("{} - Room {}", d.name, r_idx + 1),
                    dungeon_id: did as i64,
                    objects,
                    disallow_mwd: false,
                }
            })
            .collect();
    }

    if let Some(gas_types) = sde.dungeon_gas_types.get(&did).filter(|g| !g.is_empty()) {
        // DERIVED: Single gas room and object offsets derived from SDE dungeon_gas_types entries.
        let room_id = (did as i64) * 100 + 1;
        let objects = gas_types
            .iter()
            .enumerate()
            .map(|(o_idx, &type_id)| DungeonRoomObject {
                object_id: 1_960_000_000 + room_id * 100 + (o_idx as i64) + 1,
                room_id,
                type_id,
                quantity: 1,
                radius: 2_000.0,
                x: (o_idx as f64) * 5_000.0,
                y: 0.0,
                z: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
            })
            .collect();
        return vec![DungeonEditorRoom {
            room_id,
            room_name: d.name.clone(),
            dungeon_id: did as i64,
            objects,
            disallow_mwd: false,
        }];
    }

    Vec::new()
}

fn find_unmaterialized_dungeon_for_object(
    sde: &eve_sde::SdeRegistry,
    store: &DungeonEditorStore,
    object_id: i64,
) -> Option<i64> {
    if object_id <= 1_960_000_000 {
        return None;
    }
    for (&did, entries) in &sde.dungeon_asteroids {
        let did_i64 = did as i64;
        if store.rooms_by_dungeon.contains_key(&did_i64) || !sde.dungeons.contains_key(&did) {
            continue;
        }
        let mut counts: HashMap<u32, usize> = HashMap::new();
        for e in entries {
            *counts.entry(e.room_id).or_default() += 1;
        }
        if counts.into_iter().any(|(rid, count)| {
            let base = 1_960_000_000 + (rid as i64) * 100;
            object_id > base && object_id <= base + (count as i64)
        }) {
            return Some(did_i64);
        }
    }
    for (&did, gas_types) in &sde.dungeon_gas_types {
        let did_i64 = did as i64;
        if store.rooms_by_dungeon.contains_key(&did_i64)
            || !sde.dungeons.contains_key(&did)
            || sde.dungeon_asteroids.get(&did).is_some_and(|e| !e.is_empty())
        {
            continue;
        }
        let room_id = did_i64 * 100 + 1;
        let base = 1_960_000_000 + room_id * 100;
        if object_id > base && object_id <= base + (gas_types.len() as i64) {
            return Some(did_i64);
        }
    }
    None
}

fn materialize_dungeon_if_needed_in_store(
    sde: &eve_sde::SdeRegistry,
    store: &mut DungeonEditorStore,
    dungeon_id: i64,
) -> bool {
    if store.rooms_by_dungeon.contains_key(&dungeon_id) {
        return true;
    }
    let Some(d) = u32::try_from(dungeon_id).ok().and_then(|did| sde.dungeons.get(&did)) else {
        return false;
    };
    let default_rooms = build_default_rooms_from_sde(sde, d);
    store.rooms_by_dungeon.insert(dungeon_id, default_rooms);
    true
}

fn find_dungeon_object_in_store_or_sde(
    sde: &eve_sde::SdeRegistry,
    store: &DungeonEditorStore,
    object_id: i64,
) -> Option<(i64, i64, DungeonRoomObject)> {
    for (&did, rooms) in &store.rooms_by_dungeon {
        for r in rooms {
            if let Some(obj) = r.objects.iter().find(|o| o.object_id == object_id) {
                return Some((did, r.room_id, obj.clone()));
            }
        }
    }
    let did = find_unmaterialized_dungeon_for_object(sde, store, object_id)?;
    let tmpl = u32::try_from(did).ok().and_then(|u| sde.dungeons.get(&u))?;
    let default_rooms = build_default_rooms_from_sde(sde, tmpl);
    default_rooms.into_iter().find_map(|r| {
        let rid = r.room_id;
        r.objects
            .into_iter()
            .find(|o| o.object_id == object_id)
            .map(|obj| (did, rid, obj))
    })
}

fn read_dungeon_object<R>(
    ctx: &ServerContext,
    object_id: i64,
    map: impl FnOnce(&DungeonRoomObject) -> R,
) -> Result<R, BridgeRpcError> {
    read_dungeon_editor_store(ctx, |store| {
        find_dungeon_object_in_store_or_sde(&ctx.sde, store, object_id)
            .map(|(_, _, obj)| map(&obj))
    })
    .ok_or_else(|| BridgeRpcError::user_error("ObjectNotFound"))
}

fn preview_dungeon_object_active_sys(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    object_id: i64,
) -> Result<Option<SolarSystemId>, BridgeRpcError> {
    read_dungeon_editor_store(ctx, |store| {
        let (_, rid, _) = find_dungeon_object_in_store_or_sde(&ctx.sde, store, object_id)
            .ok_or_else(|| BridgeRpcError::user_error("ObjectNotFound"))?;
        Ok(store
            .active_editors
            .get(&char_id)
            .filter(|ed| ed.room_id == Some(rid))
            .and_then(|ed| ed.solar_system_id.or(sys_id_opt)))
    })
}

fn mutate_dungeon_object(
    ctx: &ServerContext,
    char_id: i64,
    sys_id_opt: Option<SolarSystemId>,
    object_id: i64,
    mutate: impl FnOnce(&mut DungeonRoomObject),
) -> Result<(i64, DungeonRoomObject, Option<SolarSystemId>), BridgeRpcError> {
    try_with_dungeon_editor_store(ctx, |store| {
        let active_ed = store.active_editors.get(&char_id).cloned();
        let has_in_store = store
            .rooms_by_dungeon
            .values()
            .any(|rooms| rooms.iter().any(|r| r.objects.iter().any(|o| o.object_id == object_id)));
        if !has_in_store {
            if let Some(did) = find_unmaterialized_dungeon_for_object(&ctx.sde, store, object_id) {
                let _ = materialize_dungeon_if_needed_in_store(&ctx.sde, store, did);
            }
        }
        for (&did, rooms) in store.rooms_by_dungeon.iter_mut() {
            for r in rooms.iter_mut() {
                if let Some(obj) = r.objects.iter_mut().find(|o| o.object_id == object_id) {
                    mutate(obj);
                    let active_sys = active_ed
                        .filter(|ed| ed.room_id == Some(r.room_id))
                        .and_then(|ed| ed.solar_system_id.or(sys_id_opt));
                    return Ok((did, obj.clone(), active_sys));
                }
            }
        }
        Err(BridgeRpcError::user_error("ObjectNotFound"))
    })
}

pub fn read_dungeon_editor_store<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&DungeonEditorStore) -> R,
) -> R {
    ctx.db.with_snapshot(|snap| f(&snap.dungeon_editor))
}

pub fn with_dungeon_editor_store<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut DungeonEditorStore) -> R,
) -> R {
    ctx.db
        .with_mut_snapshot(|snap| f(&mut snap.dungeon_editor))
}

fn try_with_dungeon_editor_store<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut DungeonEditorStore) -> Result<R, BridgeRpcError>,
) -> Result<R, BridgeRpcError> {
    ctx.db
        .try_with_mut_snapshot(|snap| f(&mut snap.dungeon_editor))
}

pub fn resolve_dungeon_rooms_readonly(
    ctx: &ServerContext,
    d: &eve_sde::DungeonTemplate,
) -> Vec<DungeonEditorRoom> {
    if let Some(existing) = read_dungeon_editor_store(ctx, |store| {
        store.rooms_by_dungeon.get(&(d.dungeon_id as i64)).cloned()
    }) {
        return existing;
    }
    build_default_rooms_for_sde_dungeon(ctx, d)
}

fn resolve_all_mentioned_dungeon_readonly(
    ctx: &ServerContext,
    dungeon_id: i64,
) -> Option<Vec<DungeonEditorRoom>> {
    if let Some(existing) = read_dungeon_editor_store(ctx, |store| {
        store.rooms_by_dungeon.get(&dungeon_id).cloned()
    }) {
        return Some(existing);
    }
    let did = u32::try_from(dungeon_id).ok()?;
    let d = ctx.sde.dungeons.get(&did)?;
    Some(build_default_rooms_for_sde_dungeon(ctx, d))
}

pub(crate) fn materialize_dungeon_rooms_in_store(
    ctx: &ServerContext,
    dungeon_id: i64,
) -> Option<Vec<DungeonEditorRoom>> {
    if let Some(existing) = read_dungeon_editor_store(ctx, |store| {
        store.rooms_by_dungeon.get(&dungeon_id).cloned()
    }) {
        return Some(existing);
    }
    let did = u32::try_from(dungeon_id).ok()?;
    let d = ctx.sde.dungeons.get(&did)?;
    let default_rooms = build_default_rooms_for_sde_dungeon(ctx, d);
    Some(with_dungeon_editor_store(ctx, |store| {
        store
            .rooms_by_dungeon
            .entry(dungeon_id)
            .or_insert(default_rooms)
            .clone()
    }))
}

fn find_room_dungeon_id_in_store(
    sde: &eve_sde::SdeRegistry,
    store: &DungeonEditorStore,
    room_id: i64,
) -> Option<i64> {
    if let Some(did) = store.rooms_by_dungeon.iter().find_map(|(&did, rooms)| {
        rooms.iter().any(|r| r.room_id == room_id).then_some(did)
    }) {
        return Some(did);
    }
    for (&did, entries) in &sde.dungeon_asteroids {
        let did_i64 = did as i64;
        if store.rooms_by_dungeon.contains_key(&did_i64) || !sde.dungeons.contains_key(&did) {
            continue;
        }
        if entries.iter().any(|e| e.room_id as i64 == room_id) {
            return Some(did_i64);
        }
    }
    if room_id > 100 {
        if let Ok(candidate_did) = u32::try_from(room_id / 100) {
            let did_i64 = i64::from(candidate_did);
            if !store.rooms_by_dungeon.contains_key(&did_i64) {
                if let Some(d) = sde.dungeons.get(&candidate_did) {
                    let rooms = build_default_rooms_from_sde(sde, d);
                    if rooms.iter().any(|r| r.room_id == room_id) {
                        return Some(did_i64);
                    }
                }
            }
        }
    }
    None
}

fn find_room_dungeon_id(ctx: &ServerContext, room_id: i64) -> Option<i64> {
    read_dungeon_editor_store(ctx, |store| {
        find_room_dungeon_id_in_store(&ctx.sde, store, room_id)
    })
}

fn ensure_room_in_store(
    sde: &eve_sde::SdeRegistry,
    store: &mut DungeonEditorStore,
    room_id: i64,
) -> Option<(i64, usize)> {
    let dungeon_id = find_room_dungeon_id_in_store(sde, store, room_id)?;
    if !materialize_dungeon_if_needed_in_store(sde, store, dungeon_id) {
        return None;
    }
    let idx = store
        .rooms_by_dungeon
        .get(&dungeon_id)?
        .iter()
        .position(|r| r.room_id == room_id)?;
    Some((dungeon_id, idx))
}

fn with_materialized_room_in_store<R>(
    sde: &eve_sde::SdeRegistry,
    store: &mut DungeonEditorStore,
    room_id: i64,
    f: impl FnOnce(i64, &mut Vec<DungeonEditorRoom>, usize) -> R,
) -> Option<R> {
    let (dungeon_id, idx) = ensure_room_in_store(sde, store, room_id)?;
    let rooms = store.rooms_by_dungeon.get_mut(&dungeon_id)?;
    Some(f(dungeon_id, rooms, idx))
}

fn room_object_to_pyrep(ctx: &ServerContext, dungeon_id: i64, obj: &DungeonRoomObject) -> PyRep {
    let (tname, gid) = ctx
        .sde
        .types
        .get(&obj.type_id)
        .map(|t| (t.name.clone(), t.group_id as i64))
        .unwrap_or_else(|| (format!("Type {}", obj.type_id), 0));
    PyRep::keyval([
        ("objectID", PyRep::Integer(obj.object_id)),
        ("roomID", PyRep::Integer(obj.room_id)),
        ("dungeonID", PyRep::Integer(dungeon_id)),
        ("typeID", PyRep::Integer(obj.type_id as i64)),
        ("typeName", PyRep::String(tname)),
        ("groupID", PyRep::Integer(gid)),
        ("x", PyRep::Real(obj.x)),
        ("y", PyRep::Real(obj.y)),
        ("z", PyRep::Real(obj.z)),
        ("yaw", PyRep::Real(obj.yaw)),
        ("pitch", PyRep::Real(obj.pitch)),
        ("roll", PyRep::Real(obj.roll)),
        ("radius", PyRep::Real(obj.radius)),
        ("quantity", PyRep::Integer(obj.quantity)),
    ])
}

async fn wake_editor_system(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> Result<crate::system_actor::SystemHandle, BridgeRpcError> {
    ctx.systems
        .wake_for_gm_command_async(sys_id, "gm_dungeon_editor")
        .await
        .map_err(|err| {
            let msg = err.to_string();
            BridgeRpcError::with_client_error(
                "SystemUnavailable",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            )
        })
}

async fn sync_editor_room_balls(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    old_balls: &[i64],
    room: &DungeonEditorRoom,
) -> Result<(crate::system_actor::SystemHandle, Vec<i64>), BridgeRpcError> {
    let handle = wake_editor_system(ctx, sys_id).await?;
    for &bid in old_balls {
        handle.try_remove_ball(bid);
    }
    let mut spawned = Vec::with_capacity(room.objects.len());
    for obj in &room.objects {
        let mut ball = crate::services::pve_special_sites::make_site_npc_ball(
            obj.object_id,
            obj.type_id,
            DVec3::new(obj.x, obj.y, obj.z),
        );
        ball.radius = obj.radius.max(50.0);
        let _ = handle.spawn_ball(ball).await;
        spawned.push(obj.object_id);
    }
    Ok((handle, spawned))
}

fn kw_or_arg_i64(args: &[PyRep], kwargs: &HashMap<String, PyRep>, idx: usize, keys: &[&str]) -> Option<i64> {
    for k in keys {
        if let Some(v) = kwargs.get(*k).and_then(|v| v.as_i64()) {
            return Some(v);
        }
    }
    args.get(idx).and_then(|a| a.as_i64())
}

fn kw_or_arg_f64(args: &[PyRep], kwargs: &HashMap<String, PyRep>, idx: usize, keys: &[&str]) -> Option<f64> {
    for k in keys {
        if let Some(v) = kwargs.get(*k).and_then(|v| v.as_f64()) {
            return Some(v);
        }
    }
    args.get(idx).and_then(|a| a.as_f64())
}

fn kw_or_arg_str(args: &[PyRep], kwargs: &HashMap<String, PyRep>, idx: usize, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(s) = kwargs.get(*k).and_then(|v| v.as_str()) {
            return Some(s.to_string());
        }
    }
    args.get(idx).and_then(|a| a.as_str()).map(|s| s.to_string())
}

pub async fn handle_gm_dungeon_editor_op(
    ctx: &ServerContext,
    session: &mut SessionState,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role(
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            format!("dungeon.{method}"),
            format!("{method} requires GM/Content role"),
        ));
    }
    let sys_id_opt = session.solar_system_id;

    match method {
        "Bind" => {
            let st = with_dungeon_editor_store(ctx, |store| {
                let entry = store.active_editors.entry(char_id).or_default();
                if let Some(sys_id) = sys_id_opt {
                    entry.solar_system_id = Some(sys_id);
                }
                entry.clone()
            });
            Ok(PyRep::keyval([
                (
                    "solarSystemID",
                    st.solar_system_id
                        .or(sys_id_opt)
                        .map(|s| PyRep::Integer(s as i64))
                        .unwrap_or(PyRep::None),
                ),
                ("dungeonID", st.dungeon_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
                ("roomID", st.room_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
            ]))
        }
        "GetCurrentlyEditedRoomID" | "GetCurrentRoomID" | "GetEditingRoomID" => {
            let room_id = read_dungeon_editor_store(ctx, |store| {
                store.active_editors.get(&char_id).and_then(|e| e.room_id)
            });
            Ok(room_id.map(PyRep::Integer).unwrap_or(PyRep::None))
        }
        "GetEditingDungeonID" => {
            let dungeon_id = read_dungeon_editor_store(ctx, |store| {
                store.active_editors.get(&char_id).and_then(|e| e.dungeon_id)
            });
            Ok(dungeon_id.map(PyRep::Integer).unwrap_or(PyRep::None))
        }
        "EditDungeon" | "PlayDungeon" => {
            let sys_id = sys_id_opt.ok_or_else(|| BridgeRpcError::user_error("MustBeInSpace"))?;
            let dungeon_id = kw_or_arg_i64(args, kwargs, 0, &["dungeonID", "dungeonVID"])
                .filter(|&id| id > 0)
                .ok_or_else(|| BridgeRpcError::user_error("DungeonIDRequired"))?;
            let rooms = resolve_all_mentioned_dungeon_readonly(ctx, dungeon_id)
                .ok_or_else(|| BridgeRpcError::user_error("DungeonNotFound"))?;
            let requested_room_id = kw_or_arg_i64(args, kwargs, 1, &["roomID"]);
            let room = if let Some(rid) = requested_room_id {
                rooms
                    .into_iter()
                    .find(|r| r.room_id == rid)
                    .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?
            } else {
                rooms
                    .into_iter()
                    .next()
                    .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?
            };
            let godmode = kwargs
                .get("godmode")
                .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
                .unwrap_or(method == "EditDungeon");
            let old_balls = read_dungeon_editor_store(ctx, |store| {
                store
                    .active_editors
                    .get(&char_id)
                    .map(|e| e.spawned_ball_ids.clone())
                    .unwrap_or_default()
            });
            let (handle, spawned) = sync_editor_room_balls(ctx, sys_id, &old_balls, &room).await?;
            if let Some(ship_id) = session.ship_id {
                let first_z = room.objects.first().map(|o| o.z).unwrap_or(0.0);
                let _ = handle
                    .set_ball_position(ship_id, DVec3::new(0.0, 0.0, first_z - 2_500.0))
                    .await;
            }
            let _ = materialize_dungeon_rooms_in_store(ctx, dungeon_id);
            let room_pos = room
                .objects
                .first()
                .map(|o| [o.x, o.y, o.z])
                .unwrap_or([0.0, 0.0, 0.0]);
            with_dungeon_editor_store(ctx, |store| {
                store.active_editors.insert(
                    char_id,
                    GmActiveEditorState {
                        dungeon_id: Some(dungeon_id),
                        room_id: Some(room.room_id),
                        godmode,
                        selected_object_ids: Vec::new(),
                        spawned_ball_ids: spawned.clone(),
                        solar_system_id: Some(sys_id),
                    },
                );
            });
            if method == "EditDungeon" {
                crate::services::notify_emitters_space_dungeons::emit_dungeon_edit(
                    ctx,
                    char_id,
                    dungeon_id,
                    room.room_id,
                    room_pos,
                );
            }
            Ok(PyRep::keyval([
                ("dungeonID", PyRep::Integer(dungeon_id)),
                ("roomID", PyRep::Integer(room.room_id)),
                ("roomName", PyRep::String(room.room_name)),
                ("godmode", PyRep::Bool(godmode)),
                ("spawnedObjectIDs", PyRep::List(spawned.into_iter().map(PyRep::Integer).collect())),
            ]))
        }
        "GotoRoom" => {
            let sys_id = sys_id_opt.ok_or_else(|| BridgeRpcError::user_error("MustBeInSpace"))?;
            let room_id = kw_or_arg_i64(args, kwargs, 0, &["roomID"])
                .ok_or_else(|| BridgeRpcError::user_error("RoomIDRequired"))?;
            let dungeon_id = find_room_dungeon_id(ctx, room_id)
                .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?;
            let room = resolve_all_mentioned_dungeon_readonly(ctx, dungeon_id)
                .and_then(|rs| rs.into_iter().find(|r| r.room_id == room_id))
                .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?;
            let old_balls = read_dungeon_editor_store(ctx, |store| {
                store
                    .active_editors
                    .get(&char_id)
                    .map(|e| e.spawned_ball_ids.clone())
                    .unwrap_or_default()
            });
            let (_, spawned) = sync_editor_room_balls(ctx, sys_id, &old_balls, &room).await?;
            let _ = materialize_dungeon_rooms_in_store(ctx, dungeon_id);
            let room_pos = room
                .objects
                .first()
                .map(|o| [o.x, o.y, o.z])
                .unwrap_or([0.0, 0.0, 0.0]);
            let mut is_editing = false;
            with_dungeon_editor_store(ctx, |store| {
                let entry = store.active_editors.entry(char_id).or_default();
                is_editing = entry.godmode;
                entry.dungeon_id = Some(dungeon_id);
                entry.room_id = Some(room_id);
                entry.spawned_ball_ids = spawned.clone();
                entry.solar_system_id = Some(sys_id);
            });
            if is_editing {
                crate::services::notify_emitters_space_dungeons::emit_dungeon_edit(
                    ctx, char_id, dungeon_id, room_id, room_pos,
                );
            }
            Ok(PyRep::keyval([
                ("dungeonID", PyRep::Integer(dungeon_id)),
                ("roomID", PyRep::Integer(room_id)),
                ("roomName", PyRep::String(room.room_name)),
                ("spawnedObjectIDs", PyRep::List(spawned.into_iter().map(PyRep::Integer).collect())),
            ]))
        }
        "ObjectSelection" => {
            let mut ids = Vec::new();
            if let Some(PyRep::List(items) | PyRep::Tuple(items)) = kwargs.get("objects").or_else(|| args.first()) {
                for item in items {
                    if let Some(id) = item.as_i64() {
                        ids.push(id);
                    }
                }
            } else if let Some(id) = args.first().and_then(|a| a.as_i64()) {
                ids.push(id);
            }
            with_dungeon_editor_store(ctx, |store| {
                store.active_editors.entry(char_id).or_default().selected_object_ids = ids.clone();
            });
            Ok(PyRep::List(ids.into_iter().map(PyRep::Integer).collect()))
        }
        "Reset" | "ResetDungeon" => {
            let arg_did = kw_or_arg_i64(args, kwargs, 0, &["dungeonID"]);
            let old = with_dungeon_editor_store(ctx, |store| {
                let old_ed = store.active_editors.remove(&char_id);
                if let Some(did) = arg_did.or_else(|| old_ed.as_ref().and_then(|e| e.dungeon_id)) {
                    store.rooms_by_dungeon.remove(&did);
                }
                old_ed
            });
            if let Some(st) = old {
                if let Some(sys_id) = st.solar_system_id.or(sys_id_opt) {
                    if let Some(handle) = ctx.systems.get_handle(sys_id) {
                        for bid in st.spawned_ball_ids {
                            handle.try_remove_ball(bid);
                        }
                    }
                }
            }
            Ok(PyRep::Bool(true))
        }
        "SaveAllChanges" => Ok(PyRep::Bool(true)),
        "IsObjectLocked" => Ok(PyRep::Tuple(vec![PyRep::Bool(false), PyRep::String(String::new())])),
        "EditRoom" => {
            let dungeon_id = kw_or_arg_i64(args, kwargs, 0, &["dungeonID"])
                .ok_or_else(|| BridgeRpcError::user_error("DungeonIDRequired"))?;
            let _ = materialize_dungeon_rooms_in_store(ctx, dungeon_id)
                .ok_or_else(|| BridgeRpcError::user_error("DungeonNotFound"))?;
            let room_name = kw_or_arg_str(args, kwargs, 1, &["roomName", "name"])
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "New Room".to_string());
            let disallow_mwd = kwargs
                .get("disallowMWD")
                .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)))
                .unwrap_or(false);
            let new_room = with_dungeon_editor_store(ctx, |store| {
                let rid = store.next_custom_room_id;
                store.next_custom_room_id += 1;
                let room = DungeonEditorRoom {
                    room_id: rid,
                    room_name: room_name.clone(),
                    dungeon_id,
                    objects: Vec::new(),
                    disallow_mwd,
                };
                store.rooms_by_dungeon.entry(dungeon_id).or_default().push(room.clone());
                room
            });
            Ok(PyRep::keyval([
                ("roomID", PyRep::Integer(new_room.room_id)),
                ("roomName", PyRep::String(new_room.room_name)),
                ("dungeonID", PyRep::Integer(new_room.dungeon_id)),
                ("disallowMWD", PyRep::Bool(new_room.disallow_mwd)),
            ]))
        }
        "SaveRoom" => {
            let room_id = kw_or_arg_i64(args, kwargs, 0, &["roomID"])
                .ok_or_else(|| BridgeRpcError::user_error("RoomIDRequired"))?;
            let new_name = kw_or_arg_str(args, kwargs, 1, &["roomName", "newName", "name"])
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| BridgeRpcError::user_error("RoomNameRequired"))?;
            let disallow_mwd_opt = kwargs
                .get("disallowMWD")
                .and_then(|v| v.as_bool().or_else(|| v.as_i64().map(|n| n != 0)));
            let updated = try_with_dungeon_editor_store(ctx, |store| {
                with_materialized_room_in_store(&ctx.sde, store, room_id, |_did, rooms, idx| {
                    let r = &mut rooms[idx];
                    r.room_name = new_name.clone();
                    if let Some(flag) = disallow_mwd_opt {
                        r.disallow_mwd = flag;
                    }
                    r.clone()
                })
                .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))
            })?;
            Ok(PyRep::keyval([
                ("roomID", PyRep::Integer(updated.room_id)),
                ("roomName", PyRep::String(updated.room_name)),
                ("dungeonID", PyRep::Integer(updated.dungeon_id)),
                ("disallowMWD", PyRep::Bool(updated.disallow_mwd)),
            ]))
        }
        "DeleteGroup" => {
            let room_id = kw_or_arg_i64(args, kwargs, 0, &["roomID", "groupID"])
                .ok_or_else(|| BridgeRpcError::user_error("RoomIDRequired"))?;
            let (removed_objs, active_sys) = try_with_dungeon_editor_store(ctx, |store| {
                let objs = with_materialized_room_in_store(
                    &ctx.sde,
                    store,
                    room_id,
                    |_did, rooms, idx| rooms.remove(idx).objects,
                )
                .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?;
                let active_sys = store
                    .active_editors
                    .get(&char_id)
                    .filter(|ed| ed.room_id == Some(room_id))
                    .and_then(|ed| ed.solar_system_id.or(sys_id_opt));
                Ok((objs, active_sys))
            })?;
            if let Some(sys_id) = active_sys {
                if let Some(handle) = ctx.systems.get_handle(sys_id) {
                    for obj in removed_objs {
                        handle.try_remove_ball(obj.object_id);
                    }
                }
            }
            Ok(PyRep::Bool(true))
        }
        "GetDunObjects" => {
            let room_id = kw_or_arg_i64(args, kwargs, 0, &["roomID"])
                .or_else(|| {
                    read_dungeon_editor_store(ctx, |store| {
                        store.active_editors.get(&char_id).and_then(|e| e.room_id)
                    })
                })
                .ok_or_else(|| BridgeRpcError::user_error("RoomIDRequired"))?;
            let dungeon_id = find_room_dungeon_id(ctx, room_id)
                .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?;
            let objs = resolve_all_mentioned_dungeon_readonly(ctx, dungeon_id)
                .and_then(|rs| rs.into_iter().find(|r| r.room_id == room_id))
                .map(|r| r.objects)
                .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?;
            let list = objs
                .iter()
                .map(|o| room_object_to_pyrep(ctx, dungeon_id, o))
                .collect();
            Ok(PyRep::List(list))
        }
        "DropIntoDungeonRoom" => {
            let room_id = kw_or_arg_i64(args, kwargs, 0, &["roomID"])
                .or_else(|| {
                    read_dungeon_editor_store(ctx, |store| {
                        store.active_editors.get(&char_id).and_then(|e| e.room_id)
                    })
                })
                .ok_or_else(|| BridgeRpcError::user_error("RoomIDRequired"))?;
            let type_id = kw_or_arg_i64(args, kwargs, 1, &["typeID"])
                .and_then(|v| u32::try_from(v).ok())
                .filter(|tid| ctx.sde.types.contains_key(tid))
                .ok_or_else(|| BridgeRpcError::user_error("InvalidTypeID"))?;
            let x = kw_or_arg_f64(args, kwargs, 2, &["x"]).unwrap_or(0.0);
            let y = kw_or_arg_f64(args, kwargs, 3, &["y"]).unwrap_or(0.0);
            let z = kw_or_arg_f64(args, kwargs, 4, &["z"]).unwrap_or(0.0);
            let yaw = kw_or_arg_f64(args, kwargs, 5, &["yaw"]).unwrap_or(0.0);
            let pitch = kw_or_arg_f64(args, kwargs, 6, &["pitch"]).unwrap_or(0.0);
            let roll = kw_or_arg_f64(args, kwargs, 7, &["roll"]).unwrap_or(0.0);
            if !x.is_finite()
                || !y.is_finite()
                || !z.is_finite()
                || !yaw.is_finite()
                || !pitch.is_finite()
                || !roll.is_finite()
            {
                return Err(BridgeRpcError::user_error("InvalidCoordinates"));
            }
            let radius = match kw_or_arg_f64(args, kwargs, 8, &["radius"]) {
                Some(r) if !r.is_finite() => {
                    return Err(BridgeRpcError::user_error("InvalidRadius"));
                }
                Some(r) if r > 0.0 => r,
                _ => 1_500.0,
            };
            let quantity = kw_or_arg_i64(args, kwargs, 9, &["quantity"])
                .filter(|&q| q > 0)
                .unwrap_or(1);
            let pre_active_sys = read_dungeon_editor_store(ctx, |store| {
                if find_room_dungeon_id_in_store(&ctx.sde, store, room_id).is_none() {
                    return Err(BridgeRpcError::user_error("RoomNotFound"));
                }
                Ok(store
                    .active_editors
                    .get(&char_id)
                    .filter(|ed| ed.room_id == Some(room_id))
                    .and_then(|ed| ed.solar_system_id.or(sys_id_opt)))
            })?;
            let pre_handle = if let Some(sys_id) = pre_active_sys {
                Some(wake_editor_system(ctx, sys_id).await?)
            } else {
                None
            };
            let (dungeon_id, new_obj, active_sys) = try_with_dungeon_editor_store(ctx, |store| {
                let (dungeon_id, idx) = ensure_room_in_store(&ctx.sde, store, room_id)
                    .ok_or_else(|| BridgeRpcError::user_error("RoomNotFound"))?;
                let oid = store.next_custom_object_id;
                store.next_custom_object_id += 1;
                let obj = DungeonRoomObject {
                    object_id: oid,
                    room_id,
                    type_id,
                    quantity,
                    radius,
                    x,
                    y,
                    z,
                    yaw,
                    pitch,
                    roll,
                };
                if let Some(r) = store
                    .rooms_by_dungeon
                    .get_mut(&dungeon_id)
                    .and_then(|rooms| rooms.get_mut(idx))
                {
                    r.objects.push(obj.clone());
                }
                let mut active_sys = None;
                if let Some(ed) = store.active_editors.get_mut(&char_id) {
                    if ed.room_id == Some(room_id) {
                        ed.spawned_ball_ids.push(oid);
                        active_sys = ed.solar_system_id.or(sys_id_opt);
                    }
                }
                Ok((dungeon_id, obj, active_sys))
            })?;

            if let Some(sys_id) = active_sys {
                let handle_opt = match pre_handle {
                    Some(h) if pre_active_sys == Some(sys_id) => Some(h),
                    _ => ctx.systems.get_handle(sys_id),
                };
                if let Some(handle) = handle_opt {
                    let mut ball = crate::services::pve_special_sites::make_site_npc_ball(
                        new_obj.object_id,
                        new_obj.type_id,
                        DVec3::new(new_obj.x, new_obj.y, new_obj.z),
                    );
                    ball.radius = new_obj.radius.max(50.0);
                    let _ = handle.spawn_ball(ball).await;
                }
            }
            Ok(room_object_to_pyrep(ctx, dungeon_id, &new_obj))
        }
        "SetObjectPosition" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let x = kw_or_arg_f64(args, kwargs, 1, &["x"])
                .ok_or_else(|| BridgeRpcError::user_error("CoordinatesRequired"))?;
            let y = kw_or_arg_f64(args, kwargs, 2, &["y"])
                .ok_or_else(|| BridgeRpcError::user_error("CoordinatesRequired"))?;
            let z = kw_or_arg_f64(args, kwargs, 3, &["z"])
                .ok_or_else(|| BridgeRpcError::user_error("CoordinatesRequired"))?;
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return Err(BridgeRpcError::user_error("InvalidCoordinates"));
            }
            let pre_active_sys =
                preview_dungeon_object_active_sys(ctx, char_id, sys_id_opt, object_id)?;
            let pre_handle = if let Some(sys_id) = pre_active_sys {
                Some(wake_editor_system(ctx, sys_id).await?)
            } else {
                None
            };
            let (did, updated, active_sys) =
                mutate_dungeon_object(ctx, char_id, sys_id_opt, object_id, |obj| {
                    obj.x = x;
                    obj.y = y;
                    obj.z = z;
                })?;
            if let Some(sys_id) = active_sys {
                let handle_opt = match pre_handle {
                    Some(h) if pre_active_sys == Some(sys_id) => Some(h),
                    _ => ctx.systems.get_handle(sys_id),
                };
                if let Some(handle) = handle_opt {
                    let _ = handle
                        .set_ball_position(object_id, DVec3::new(x, y, z))
                        .await;
                }
            }
            Ok(room_object_to_pyrep(ctx, did, &updated))
        }
        "GetObjectPosition" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let pos = read_dungeon_object(ctx, object_id, |obj| (obj.x, obj.y, obj.z))?;
            Ok(PyRep::Tuple(vec![PyRep::Real(pos.0), PyRep::Real(pos.1), PyRep::Real(pos.2)]))
        }
        "SetObjectRotation" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let yaw = kw_or_arg_f64(args, kwargs, 1, &["yaw"]).unwrap_or(0.0);
            let pitch = kw_or_arg_f64(args, kwargs, 2, &["pitch"]).unwrap_or(0.0);
            let roll = kw_or_arg_f64(args, kwargs, 3, &["roll"]).unwrap_or(0.0);
            if !yaw.is_finite() || !pitch.is_finite() || !roll.is_finite() {
                return Err(BridgeRpcError::user_error("InvalidCoordinates"));
            }
            let (did, updated, _) =
                mutate_dungeon_object(ctx, char_id, sys_id_opt, object_id, |obj| {
                    obj.yaw = yaw;
                    obj.pitch = pitch;
                    obj.roll = roll;
                })?;
            Ok(room_object_to_pyrep(ctx, did, &updated))
        }
        "GetObjectRotation" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let rot = read_dungeon_object(ctx, object_id, |obj| (obj.yaw, obj.pitch, obj.roll))?;
            Ok(PyRep::Tuple(vec![PyRep::Real(rot.0), PyRep::Real(rot.1), PyRep::Real(rot.2)]))
        }
        "SetObjectRadius" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let radius = kw_or_arg_f64(args, kwargs, 1, &["radius"])
                .filter(|&r| r.is_finite() && r > 0.0)
                .ok_or_else(|| BridgeRpcError::user_error("InvalidRadius"))?;
            let pre_active_sys =
                preview_dungeon_object_active_sys(ctx, char_id, sys_id_opt, object_id)?;
            let pre_handle = if let Some(sys_id) = pre_active_sys {
                Some(wake_editor_system(ctx, sys_id).await?)
            } else {
                None
            };
            let (did, updated, active_sys) =
                mutate_dungeon_object(ctx, char_id, sys_id_opt, object_id, |obj| {
                    obj.radius = radius;
                })?;
            if let Some(sys_id) = active_sys {
                let handle_opt = match pre_handle {
                    Some(h) if pre_active_sys == Some(sys_id) => Some(h),
                    _ => ctx.systems.get_handle(sys_id),
                };
                if let Some(handle) = handle_opt {
                    handle.try_remove_ball(object_id);
                    let mut ball = crate::services::pve_special_sites::make_site_npc_ball(
                        updated.object_id,
                        updated.type_id,
                        DVec3::new(updated.x, updated.y, updated.z),
                    );
                    ball.radius = updated.radius.max(50.0);
                    let _ = handle.spawn_ball(ball).await;
                }
            }
            Ok(room_object_to_pyrep(ctx, did, &updated))
        }
        "GetObjectRadius" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let radius = read_dungeon_object(ctx, object_id, |obj| obj.radius)?;
            Ok(PyRep::Real(radius))
        }
        "SetObjectQuantity" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let quantity = kw_or_arg_i64(args, kwargs, 1, &["quantity", "value"])
                .filter(|&q| q > 0)
                .unwrap_or(1);
            let (did, updated, _) =
                mutate_dungeon_object(ctx, char_id, sys_id_opt, object_id, |obj| {
                    obj.quantity = quantity;
                })?;
            Ok(room_object_to_pyrep(ctx, did, &updated))
        }
        "GetObjectQuantity" => {
            let object_id = kw_or_arg_i64(args, kwargs, 0, &["objectID"])
                .ok_or_else(|| BridgeRpcError::user_error("ObjectIDRequired"))?;
            let qty = read_dungeon_object(ctx, object_id, |obj| obj.quantity)?;
            Ok(PyRep::Integer(qty))
        }
        "DeleteSelected" | "DeleteGroupObjects" => {
            let mut explicit_ids = Vec::new();
            if let Some(PyRep::List(items) | PyRep::Tuple(items)) = kwargs.get("objectIDs").or_else(|| args.first()) {
                for it in items {
                    if let Some(id) = it.as_i64() {
                        explicit_ids.push(id);
                    }
                }
            } else if let Some(id) = kw_or_arg_i64(args, kwargs, 0, &["objectID"]) {
                explicit_ids.push(id);
            }
            let (removed_ids, active_sys) = try_with_dungeon_editor_store(ctx, |store| {
                let target_ids = if !explicit_ids.is_empty() {
                    explicit_ids
                } else {
                    store
                        .active_editors
                        .get(&char_id)
                        .map(|ed| ed.selected_object_ids.clone())
                        .unwrap_or_default()
                };
                let mut removed = Vec::new();
                if !target_ids.is_empty() {
                    for &oid in &target_ids {
                        let exists = store.rooms_by_dungeon.values().any(|rooms| {
                            rooms.iter().any(|r| r.objects.iter().any(|o| o.object_id == oid))
                        });
                        if !exists {
                            if let Some(did) =
                                find_unmaterialized_dungeon_for_object(&ctx.sde, store, oid)
                            {
                                let _ = materialize_dungeon_if_needed_in_store(&ctx.sde, store, did);
                            }
                        }
                    }
                    for rooms in store.rooms_by_dungeon.values_mut() {
                        for r in rooms.iter_mut() {
                            r.objects.retain(|o| {
                                if target_ids.contains(&o.object_id) {
                                    removed.push(o.object_id);
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                    }
                }
                if removed.is_empty() {
                    return Err(BridgeRpcError::user_error("ObjectNotFound"));
                }
                let mut active_sys = None;
                if let Some(ed) = store.active_editors.get_mut(&char_id) {
                    ed.spawned_ball_ids.retain(|id| !removed.contains(id));
                    ed.selected_object_ids.retain(|id| !removed.contains(id));
                    active_sys = ed.solar_system_id.or(sys_id_opt);
                }
                Ok((removed, active_sys))
            })?;
            if let Some(sys_id) = active_sys {
                if let Some(handle) = ctx.systems.get_handle(sys_id) {
                    for oid in removed_ids {
                        handle.try_remove_ball(oid);
                    }
                }
            }
            Ok(PyRep::Bool(true))
        }
        _ => Err(BridgeRpcError::user_error("UnimplementedRPC")),
    }
}

#[cfg(test)]
#[path = "pve_dungeon_editor_tests.rs"]
mod pve_dungeon_editor_tests;
