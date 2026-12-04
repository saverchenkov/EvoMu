//! Unit and integration tests for `pve_dungeon_editor`.

use super::*;
use crate::router::ServerContext;
use eve_db::clock::VirtualServerClock;
use eve_db::WorldRepository;
use eve_machonet::{service_roles, SessionState};
use eve_sde::{SdeRegistry, SolarSystemId};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn setup_gm_editor_ctx(sys_id: SolarSystemId, char_id: i64, is_gm: bool) -> (ServerContext, SessionState) {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::new_empty());
    db.provision_gm_account("dun_gm", "pw", char_id, "DungeonGM");
    db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
        }
    });
    let ctx = ServerContext::with_sde_and_repository(sde, db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_300_000)));

    let mut session = SessionState::new(401);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.solar_system_id = Some(sys_id);
    if is_gm {
        session.role = service_roles::ROLE_GM_MASK;
    }
    (ctx, session)
}

fn first_sde_dungeon_with_seeded_rooms(ctx: &ServerContext) -> eve_sde::DungeonTemplate {
    ctx.sde
        .dungeon_asteroids
        .iter()
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(&did, _)| did)
        .chain(
            ctx.sde
                .dungeon_gas_types
                .iter()
                .filter(|(_, gas)| !gas.is_empty())
                .map(|(&did, _)| did),
        )
        .filter_map(|did| ctx.sde.dungeons.get(&did))
        .min_by_key(|d| d.dungeon_id)
        .cloned()
        .expect("SDE has at least one dungeon with seeded rooms")
}

fn first_sde_dungeon_with_default_objects(ctx: &ServerContext) -> (u32, eve_sde::DungeonTemplate) {
    let (&did, tmpl) = ctx
        .sde
        .dungeons
        .iter()
        .filter(|(_, d)| {
            resolve_dungeon_rooms_readonly(ctx, d)
                .iter()
                .any(|r| !r.objects.is_empty())
        })
        .min_by_key(|(&id, _)| id)
        .expect("SDE dungeon with rooms and default objects");
    (did, tmpl.clone())
}

fn guaranteed_nonexistent_room_id(ctx: &ServerContext) -> i64 {
    let max_asteroid_room_id = ctx
        .sde
        .dungeon_asteroids
        .values()
        .flat_map(|entries| entries.iter().map(|e| i64::from(e.room_id)))
        .max()
        .unwrap_or(0);
    let max_gas_room_id = ctx
        .sde
        .dungeon_gas_types
        .keys()
        .map(|&did| i64::from(did) * 100 + 1)
        .max()
        .unwrap_or(0);
    let max_dungeon_namespace = ctx
        .sde
        .dungeons
        .keys()
        .map(|&did| i64::from(did) * 100 + 99)
        .max()
        .unwrap_or(0);
    let max_resolved_room_id = ctx
        .sde
        .dungeons
        .values()
        .flat_map(|d| resolve_dungeon_rooms_readonly(ctx, d))
        .map(|r| r.room_id)
        .max()
        .unwrap_or(0);
    let max_store_room_id = read_dungeon_editor_store(ctx, |s| {
        s.rooms_by_dungeon
            .values()
            .flat_map(|rooms| rooms.iter().map(|r| r.room_id))
            .max()
            .unwrap_or(0)
            .max(s.next_custom_room_id)
    });
    let bogus_room_id = max_asteroid_room_id
        .max(max_gas_room_id)
        .max(max_dungeon_namespace)
        .max(max_resolved_room_id)
        .max(max_store_room_id)
        + 100_000;
    assert!(
        !ctx.sde
            .dungeon_asteroids
            .values()
            .any(|entries| entries.iter().any(|e| i64::from(e.room_id) == bogus_room_id)),
        "bogus_room_id {bogus_room_id} must not collide with any SDE asteroid room"
    );
    assert!(
        !ctx.sde
            .dungeons
            .values()
            .any(|d| resolve_dungeon_rooms_readonly(ctx, d).iter().any(|r| r.room_id == bogus_room_id)),
        "bogus_room_id {bogus_room_id} must not collide with any resolved SDE dungeon room"
    );
    assert!(
        find_room_dungeon_id(ctx, bogus_room_id).is_none(),
        "bogus_room_id {bogus_room_id} must not resolve to any dungeon"
    );
    bogus_room_id
}

fn guaranteed_nonexistent_object_id(ctx: &ServerContext) -> i64 {
    let max_sde_oid = ctx
        .sde
        .dungeons
        .values()
        .flat_map(|d| resolve_dungeon_rooms_readonly(ctx, d))
        .flat_map(|r| r.objects.into_iter().map(|o| o.object_id))
        .max()
        .unwrap_or(1_960_000_000);
    let max_store_oid = read_dungeon_editor_store(ctx, |s| {
        s.rooms_by_dungeon
            .values()
            .flat_map(|rooms| rooms.iter().flat_map(|r| r.objects.iter().map(|o| o.object_id)))
            .max()
            .unwrap_or(0)
            .max(s.next_custom_object_id)
    });
    let bogus_oid = max_sde_oid.max(max_store_oid).max(1_960_000_000) + 100_000;
    assert!(
        !ctx.sde.dungeons.values().any(|d| {
            resolve_dungeon_rooms_readonly(ctx, d)
                .iter()
                .any(|r| r.objects.iter().any(|o| o.object_id == bogus_oid))
        }),
        "bogus_oid {bogus_oid} must not collide with any resolved SDE dungeon object"
    );
    assert!(
        read_dungeon_editor_store(ctx, |s| {
            find_dungeon_object_in_store_or_sde(&ctx.sde, s, bogus_oid).is_none()
        }),
        "bogus_oid {bogus_oid} must not resolve to any dungeon object"
    );
    bogus_oid
}

#[test]
fn dungeon_mwd_override_hierarchy_and_default_room_seeding() {
    let sys_id: SolarSystemId = 30_000_142;
    let (ctx, _) = setup_gm_editor_ctx(sys_id, 90_040_001, true);
    let template = first_sde_dungeon_with_seeded_rooms(&ctx);
    let did = template.dungeon_id as i64;

    // Pure read resolves default rooms with 0 DB writes; materialization populates store on demand
    let commits_before = ctx.db.tx_commit_count();
    let rooms = resolve_dungeon_rooms_readonly(&ctx, &template);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);
    assert!(!rooms.is_empty());
    let first_rid = rooms[0].room_id;
    assert_eq!(
        get_dungeon_or_room_mwd_override(&ctx, did, Some(first_rid)),
        None
    );
    let _ = materialize_dungeon_rooms_in_store(&ctx, did);
    let baseline = is_dungeon_or_room_mwd_disallowed(&ctx, did, Some(first_rid));
    assert_eq!(
        get_dungeon_or_room_mwd_override(&ctx, did, Some(first_rid)),
        Some(baseline)
    );

    // Room-level override takes precedence over dungeon-level override
    set_dungeon_disallow_mwd(&ctx, did, false);
    assert!(set_room_disallow_mwd(&ctx, first_rid, true));
    assert!(is_dungeon_or_room_mwd_disallowed(&ctx, did, Some(first_rid)));
    assert!(!set_room_disallow_mwd(&ctx, -999_999, true));
    assert!(!set_room_disallow_mwd(&ctx, guaranteed_nonexistent_room_id(&ctx), true));

    // When no room matches, dungeon override applies
    assert!(!is_dungeon_or_room_mwd_disallowed(&ctx, did, None));
    set_dungeon_disallow_mwd(&ctx, did, true);
    assert!(is_dungeon_or_room_mwd_disallowed(&ctx, did, None));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gm_dungeon_editor_lifecycle_and_object_crud() {
    let sys_id: SolarSystemId = 30_000_142;
    let char_id: i64 = 90_040_002;
    let empty_kw = HashMap::new();

    // Non-GM session is rejected
    let (ctx_non_gm, mut non_gm_session) = setup_gm_editor_ctx(sys_id, char_id, false);
    let denied = handle_gm_dungeon_editor_op(&ctx_non_gm, &mut non_gm_session, "Bind", &[], &empty_kw).await;
    assert_eq!(denied.unwrap_err().code, "InsufficientRole");

    // GM session full workflow
    let (ctx, mut session) = setup_gm_editor_ctx(sys_id, char_id, true);
    let any_did = first_sde_dungeon_with_seeded_rooms(&ctx).dungeon_id as i64;
    let any_tid = *ctx.sde.types.keys().min().expect("SDE type") as i64;

    let bound = handle_gm_dungeon_editor_op(&ctx, &mut session, "Bind", &[], &empty_kw)
        .await
        .expect("Bind succeeds");
    assert!(!matches!(bound, PyRep::None));

    // EditDungeon & PlayDungeon
    let edited = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "EditDungeon",
        &[PyRep::Integer(any_did)],
        &empty_kw,
    )
    .await
    .expect("EditDungeon succeeds");
    assert!(!matches!(edited, PyRep::None));

    let cur_did = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetEditingDungeonID", &[], &empty_kw)
        .await
        .expect("GetEditingDungeonID");
    assert_eq!(cur_did, PyRep::Integer(any_did));

    // EditRoom (create custom room) & GotoRoom & SaveRoom
    let new_room = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "EditRoom",
        &[PyRep::Integer(any_did), PyRep::String("Vault Room".into())],
        &empty_kw,
    )
    .await
    .expect("EditRoom");
    assert!(!matches!(new_room, PyRep::None));

    let custom_rid = with_dungeon_editor_store(&ctx, |store| {
        store
            .rooms_by_dungeon
            .get(&any_did)
            .and_then(|rs| rs.last().map(|r| r.room_id))
            .expect("created room")
    });

    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "GotoRoom",
        &[PyRep::Integer(custom_rid)],
        &empty_kw,
    )
    .await
    .expect("GotoRoom");
    assert_eq!(
        handle_gm_dungeon_editor_op(&ctx, &mut session, "GetCurrentlyEditedRoomID", &[], &empty_kw)
            .await
            .expect("GetCurrentlyEditedRoomID"),
        PyRep::Integer(custom_rid)
    );

    let saved = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SaveRoom",
        &[PyRep::Integer(custom_rid), PyRep::String("Vault Renamed".into())],
        &empty_kw,
    )
    .await
    .expect("SaveRoom");
    assert!(!matches!(saved, PyRep::None));

    // DropIntoDungeonRoom & object property get/set
    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DropIntoDungeonRoom",
        &[
            PyRep::Integer(custom_rid),
            PyRep::Integer(any_tid),
            PyRep::Real(100.0),
            PyRep::Real(200.0),
            PyRep::Real(300.0),
        ],
        &empty_kw,
    )
    .await
    .expect("DropIntoDungeonRoom");

    let oid = with_dungeon_editor_store(&ctx, |store| {
        store
            .rooms_by_dungeon
            .get(&any_did)
            .and_then(|rs| rs.iter().find(|r| r.room_id == custom_rid))
            .and_then(|r| r.objects.first().map(|o| o.object_id))
            .expect("dropped object")
    });

    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SetObjectPosition",
        &[
            PyRep::Integer(oid),
            PyRep::Real(10.0),
            PyRep::Real(20.0),
            PyRep::Real(30.0),
        ],
        &empty_kw,
    )
    .await
    .expect("SetObjectPosition");
    let pos = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "GetObjectPosition",
        &[PyRep::Integer(oid)],
        &empty_kw,
    )
    .await
    .expect("GetObjectPosition");
    assert_eq!(
        pos,
        PyRep::Tuple(vec![PyRep::Real(10.0), PyRep::Real(20.0), PyRep::Real(30.0)])
    );

    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SetObjectRotation",
        &[PyRep::Integer(oid), PyRep::Real(1.0), PyRep::Real(0.5), PyRep::Real(0.25)],
        &empty_kw,
    )
    .await
    .expect("SetObjectRotation");
    assert!(matches!(
        handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectRotation", &[PyRep::Integer(oid)], &empty_kw)
            .await
            .expect("GetObjectRotation"),
        PyRep::Tuple(_)
    ));

    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SetObjectRadius",
        &[PyRep::Integer(oid), PyRep::Real(750.0)],
        &empty_kw,
    )
    .await
    .expect("SetObjectRadius");
    assert_eq!(
        handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectRadius", &[PyRep::Integer(oid)], &empty_kw)
            .await
            .expect("GetObjectRadius"),
        PyRep::Real(750.0)
    );

    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SetObjectQuantity",
        &[PyRep::Integer(oid), PyRep::Integer(4)],
        &empty_kw,
    )
    .await
    .expect("SetObjectQuantity");
    assert_eq!(
        handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectQuantity", &[PyRep::Integer(oid)], &empty_kw)
            .await
            .expect("GetObjectQuantity"),
        PyRep::Integer(4)
    );

    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "ObjectSelection",
        &[PyRep::Integer(oid)],
        &empty_kw,
    )
    .await
    .expect("ObjectSelection");
    let _ = handle_gm_dungeon_editor_op(&ctx, &mut session, "SaveAllChanges", &[], &empty_kw)
        .await
        .expect("SaveAllChanges");
    let _ = handle_gm_dungeon_editor_op(&ctx, &mut session, "IsObjectLocked", &[PyRep::Integer(oid)], &empty_kw)
        .await
        .expect("IsObjectLocked");
    let objs = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetDunObjects", &[], &empty_kw)
        .await
        .expect("GetDunObjects");
    assert!(matches!(objs, PyRep::List(ref items) if !items.is_empty()));

    let _ = handle_gm_dungeon_editor_op(&ctx, &mut session, "DeleteSelected", &[], &empty_kw)
        .await
        .expect("DeleteSelected");
    let _ = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DeleteGroup",
        &[PyRep::Integer(custom_rid)],
        &empty_kw,
    )
    .await
    .expect("DeleteGroup");
    let _ = handle_gm_dungeon_editor_op(&ctx, &mut session, "Reset", &[], &empty_kw)
        .await
        .expect("Reset");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sde_default_object_getters_are_cold_read_pure_and_setters_materialize_once() {
    let (ctx, mut session) = setup_gm_editor_ctx(30_000_142, 90_040_003, true);
    let empty_kw = HashMap::new();

    let (did, tmpl) = first_sde_dungeon_with_default_objects(&ctx);
    let rooms = resolve_dungeon_rooms_readonly(&ctx, &tmpl);
    let room = rooms.iter().find(|r| !r.objects.is_empty()).expect("room with objects");
    let obj = &room.objects[0];
    let oid = obj.object_id;

    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());

    let listed_rooms = crate::services::pve_dungeon_cache::handle(
        &ctx,
        &mut session,
        "dungeon",
        "DEGetRooms",
        &[PyRep::Integer(i64::from(did))],
        &empty_kw,
    )
    .await
    .expect("handled DEGetRooms")
    .expect("DEGetRooms");
    assert!(matches!(listed_rooms, PyRep::Rowset { ref rows, .. } if !rows.is_empty()));

    let listed_objs = crate::services::pve_dungeon_cache::handle(
        &ctx,
        &mut session,
        "keeper",
        "GetDunObjects",
        &[PyRep::Integer(room.room_id)],
        &empty_kw,
    )
    .await
    .expect("handled GetDunObjects")
    .expect("GetDunObjects");
    assert!(matches!(listed_objs, PyRep::List(ref o) if !o.is_empty()));

    let pos = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectPosition", &[PyRep::Integer(oid)], &empty_kw)
        .await
        .expect("GetObjectPosition cold default");
    assert_eq!(pos, PyRep::Tuple(vec![PyRep::Real(obj.x), PyRep::Real(obj.y), PyRep::Real(obj.z)]));

    let rot = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectRotation", &[PyRep::Integer(oid)], &empty_kw)
        .await
        .expect("GetObjectRotation cold default");
    assert_eq!(rot, PyRep::Tuple(vec![PyRep::Real(obj.yaw), PyRep::Real(obj.pitch), PyRep::Real(obj.roll)]));

    let rad = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectRadius", &[PyRep::Integer(oid)], &empty_kw)
        .await
        .expect("GetObjectRadius cold default");
    assert_eq!(rad, PyRep::Real(obj.radius));

    let qty = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectQuantity", &[PyRep::Integer(oid)], &empty_kw)
        .await
        .expect("GetObjectQuantity cold default");
    assert_eq!(qty, PyRep::Integer(obj.quantity));

    assert_eq!(ctx.db.state_epoch(), e0, "editor cold getters must not bump state_epoch");
    assert_eq!(ctx.db.tx_commit_count(), c0, "editor cold getters must not write DB");
    read_dungeon_editor_store(&ctx, |store| {
        assert!(!store.rooms_by_dungeon.contains_key(&i64::from(did)));
    });

    // Mutating an SDE default object materializes cleanly without ObjectNotFound.
    handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SetObjectRotation",
        &[PyRep::Integer(oid), PyRep::Real(0.5), PyRep::Real(0.25), PyRep::Real(0.1)],
        &empty_kw,
    )
    .await
    .expect("SetObjectRotation materializes SDE default object");
    assert_eq!(
        handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectRotation", &[PyRep::Integer(oid)], &empty_kw)
            .await
            .expect("GetObjectRotation post-set"),
        PyRep::Tuple(vec![PyRep::Real(0.5), PyRep::Real(0.25), PyRep::Real(0.1)])
    );

    // Deleting the materialized object must NOT fall back to the SDE default.
    handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DeleteGroupObjects",
        &[PyRep::List(vec![PyRep::Integer(oid)])],
        &empty_kw,
    )
    .await
    .expect("DeleteGroupObjects");
    let deleted_err = handle_gm_dungeon_editor_op(&ctx, &mut session, "GetObjectRadius", &[PyRep::Integer(oid)], &empty_kw)
        .await
        .expect_err("deleted materialized object must not resurrect from SDE defaults");
    assert_eq!(deleted_err.code, "ObjectNotFound");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutation_failures_rollback_atomically_without_materialization_or_counter_leak() {
    let (ctx, mut session) = setup_gm_editor_ctx(30_000_142, 90_040_004, true);
    let empty_kw = HashMap::new();

    let (did, tmpl) = first_sde_dungeon_with_default_objects(&ctx);
    let rooms = resolve_dungeon_rooms_readonly(&ctx, &tmpl);
    let room = rooms.iter().find(|r| !r.objects.is_empty()).expect("room with objects");
    let valid_type_id = i64::from(room.objects[0].type_id);
    let bogus_oid = guaranteed_nonexistent_object_id(&ctx);
    let bogus_room_id = guaranteed_nonexistent_room_id(&ctx);

    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let next_oid_0 = read_dungeon_editor_store(&ctx, |s| s.next_custom_object_id);

    // 1. Mutating or deleting nonexistent objects returns ObjectNotFound with zero DB commits.
    for (method, args) in [
        (
            "SetObjectPosition",
            vec![
                PyRep::Integer(bogus_oid),
                PyRep::Real(10.0),
                PyRep::Real(20.0),
                PyRep::Real(30.0),
            ],
        ),
        (
            "SetObjectRotation",
            vec![
                PyRep::Integer(bogus_oid),
                PyRep::Real(0.1),
                PyRep::Real(0.2),
                PyRep::Real(0.3),
            ],
        ),
        ("SetObjectRadius", vec![PyRep::Integer(bogus_oid), PyRep::Real(500.0)]),
        ("SetObjectQuantity", vec![PyRep::Integer(bogus_oid), PyRep::Integer(2)]),
        ("DeleteSelected", vec![PyRep::List(vec![PyRep::Integer(bogus_oid)])]),
        ("DeleteGroupObjects", vec![PyRep::Integer(bogus_oid)]),
    ] {
        let err = handle_gm_dungeon_editor_op(&ctx, &mut session, method, &args, &empty_kw)
            .await
            .expect_err("bogus object must fail");
        assert_eq!(err.code, "ObjectNotFound", "{method}");
    }

    // Also verify asteroid-shadowed gas room synthetic ID is not mistakenly materialized.
    if let Some((&both_did, _)) = ctx
        .sde
        .dungeon_asteroids
        .iter()
        .filter(|(d, entries)| {
            !entries.is_empty()
                && ctx.sde.dungeons.contains_key(d)
                && ctx.sde.dungeon_gas_types.get(d).is_some_and(|g| !g.is_empty())
        })
        .min_by_key(|(&d, _)| d)
    {
        let shadowed_gas_oid = 1_960_000_000 + (i64::from(both_did) * 100 + 1) * 100 + 1;
        assert!(
            read_dungeon_editor_store(&ctx, |s| {
                find_dungeon_object_in_store_or_sde(&ctx.sde, s, shadowed_gas_oid).is_none()
            }),
            "shadowed gas ID {shadowed_gas_oid} must not resolve in SDE"
        );
        let err = handle_gm_dungeon_editor_op(
            &ctx,
            &mut session,
            "SetObjectRadius",
            &[PyRep::Integer(shadowed_gas_oid), PyRep::Real(500.0)],
            &empty_kw,
        )
        .await
        .expect_err("shadowed gas ID must fail without materializing dungeon");
        assert_eq!(err.code, "ObjectNotFound");
        read_dungeon_editor_store(&ctx, |s| {
            assert!(!s.rooms_by_dungeon.contains_key(&i64::from(both_did)));
        });
    }

    // 2. DropIntoDungeonRoom into nonexistent room fails RoomNotFound with zero leaks.
    let err = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DropIntoDungeonRoom",
        &[PyRep::Integer(bogus_room_id), PyRep::Integer(valid_type_id)],
        &empty_kw,
    )
    .await
    .expect_err("DropIntoDungeonRoom nonexistent room must fail");
    assert_eq!(err.code, "RoomNotFound");

    assert_eq!(ctx.db.state_epoch(), e0);
    assert_eq!(ctx.db.tx_commit_count(), c0);
    read_dungeon_editor_store(&ctx, |s| {
        assert_eq!(s.next_custom_object_id, next_oid_0);
        assert!(!s.rooms_by_dungeon.contains_key(&i64::from(did)));
    });

    // 3. Delete an SDE room, then verify DropIntoDungeonRoom / SaveRoom / DeleteGroup / GetDunObjects
    //    reject the deleted room with RoomNotFound and do NOT increment next_custom_object_id or resurrect it.
    handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DeleteGroup",
        &[PyRep::Integer(room.room_id)],
        &empty_kw,
    )
    .await
    .expect("DeleteGroup on default SDE room");
    let (e1, c1) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let oid1 = read_dungeon_editor_store(&ctx, |s| s.next_custom_object_id);

    let err_drop = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DropIntoDungeonRoom",
        &[PyRep::Integer(room.room_id), PyRep::Integer(valid_type_id)],
        &empty_kw,
    )
    .await
    .expect_err("deleted SDE room must not accept dropped objects");
    assert_eq!(err_drop.code, "RoomNotFound");

    let err_rename = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "SaveRoom",
        &[PyRep::Integer(room.room_id), PyRep::String("Ghost".to_string())],
        &empty_kw,
    )
    .await
    .expect_err("deleted SDE room must not rename");
    assert_eq!(err_rename.code, "RoomNotFound");

    let err_del_again = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DeleteGroup",
        &[PyRep::Integer(room.room_id)],
        &empty_kw,
    )
    .await
    .expect_err("deleted SDE room must not delete twice");
    assert_eq!(err_del_again.code, "RoomNotFound");

    let err_get_objs = crate::services::pve_dungeon_cache::handle(
        &ctx,
        &mut session,
        "keeper",
        "GetDunObjects",
        &[PyRep::Integer(room.room_id)],
        &empty_kw,
    )
    .await
    .expect("handled GetDunObjects")
    .expect_err("deleted SDE room must return RoomNotFound");
    assert_eq!(err_get_objs.code, "RoomNotFound");

    assert_eq!(ctx.db.state_epoch(), e1);
    assert_eq!(ctx.db.tx_commit_count(), c1);
    read_dungeon_editor_store(&ctx, |s| {
        assert_eq!(s.next_custom_object_id, oid1);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dungeon_239_bogus_room_id_does_not_collide_with_sde_room_23999() {
    let (ctx, mut session) = setup_gm_editor_ctx(30_000_142, 90_040_006, true);
    let empty_kw = HashMap::new();

    // Regression: naive `did * 100 + 99` for did=239 yields 23_999, which collides with
    // real SDE asteroid room 23_999 in dungeon 5496.
    let tmpl_239 = ctx
        .sde
        .dungeons
        .get(&239)
        .expect("canonical SDE contains dungeon 239");
    let rooms_239 = resolve_dungeon_rooms_readonly(&ctx, tmpl_239);
    let room_239 = rooms_239
        .iter()
        .find(|r| !r.objects.is_empty())
        .expect("dungeon 239 has default objects");
    let valid_type_id = i64::from(room_239.objects[0].type_id);

    assert_eq!(find_room_dungeon_id(&ctx, 23_999), Some(5_496));

    let bogus_room_id = guaranteed_nonexistent_room_id(&ctx);
    assert_ne!(bogus_room_id, 23_999);

    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let next_oid_0 = read_dungeon_editor_store(&ctx, |s| s.next_custom_object_id);

    let err = handle_gm_dungeon_editor_op(
        &ctx,
        &mut session,
        "DropIntoDungeonRoom",
        &[PyRep::Integer(bogus_room_id), PyRep::Integer(valid_type_id)],
        &empty_kw,
    )
    .await
    .expect_err("DropIntoDungeonRoom nonexistent room must fail");
    assert_eq!(err.code, "RoomNotFound");
    assert_eq!(ctx.db.state_epoch(), e0);
    assert_eq!(ctx.db.tx_commit_count(), c0);
    read_dungeon_editor_store(&ctx, |s| {
        assert_eq!(s.next_custom_object_id, next_oid_0);
        assert!(!s.rooms_by_dungeon.contains_key(&239));
        assert!(!s.rooms_by_dungeon.contains_key(&5_496));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_finite_coordinates_and_radius_are_rejected_without_state_change() {
    let (ctx, mut session) = setup_gm_editor_ctx(30_000_142, 90_040_005, true);
    let empty_kw = HashMap::new();

    let (did, tmpl) = first_sde_dungeon_with_default_objects(&ctx);
    let rooms = resolve_dungeon_rooms_readonly(&ctx, &tmpl);
    let room = rooms.iter().find(|r| !r.objects.is_empty()).expect("room with objects");
    let obj = &room.objects[0];
    let oid = obj.object_id;
    let valid_type_id = i64::from(obj.type_id);

    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let next_oid_0 = read_dungeon_editor_store(&ctx, |s| s.next_custom_object_id);

    for (method, args, expected_code) in [
        (
            "DropIntoDungeonRoom",
            vec![
                PyRep::Integer(room.room_id),
                PyRep::Integer(valid_type_id),
                PyRep::Real(f64::NAN),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
            ],
            "InvalidCoordinates",
        ),
        (
            "DropIntoDungeonRoom",
            vec![
                PyRep::Integer(room.room_id),
                PyRep::Integer(valid_type_id),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(f64::INFINITY),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
            ],
            "InvalidCoordinates",
        ),
        (
            "DropIntoDungeonRoom",
            vec![
                PyRep::Integer(room.room_id),
                PyRep::Integer(valid_type_id),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(f64::NAN),
            ],
            "InvalidRadius",
        ),
        (
            "DropIntoDungeonRoom",
            vec![
                PyRep::Integer(room.room_id),
                PyRep::Integer(valid_type_id),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(0.0),
                PyRep::Real(f64::INFINITY),
            ],
            "InvalidRadius",
        ),
        (
            "SetObjectPosition",
            vec![
                PyRep::Integer(oid),
                PyRep::Real(0.0),
                PyRep::Real(f64::NEG_INFINITY),
                PyRep::Real(0.0),
            ],
            "InvalidCoordinates",
        ),
        (
            "SetObjectRotation",
            vec![
                PyRep::Integer(oid),
                PyRep::Real(0.0),
                PyRep::Real(f64::NAN),
                PyRep::Real(0.0),
            ],
            "InvalidCoordinates",
        ),
        (
            "SetObjectRadius",
            vec![PyRep::Integer(oid), PyRep::Real(f64::NAN)],
            "InvalidRadius",
        ),
        (
            "SetObjectRadius",
            vec![PyRep::Integer(oid), PyRep::Real(f64::INFINITY)],
            "InvalidRadius",
        ),
    ] {
        let err = handle_gm_dungeon_editor_op(&ctx, &mut session, method, &args, &empty_kw)
            .await
            .expect_err("non-finite numeric input must fail");
        assert_eq!(err.code, expected_code, "{method}");
    }

    assert_eq!(ctx.db.state_epoch(), e0);
    assert_eq!(ctx.db.tx_commit_count(), c0);
    read_dungeon_editor_store(&ctx, |s| {
        assert_eq!(s.next_custom_object_id, next_oid_0);
        assert!(!s.rooms_by_dungeon.contains_key(&i64::from(did)));
    });
}

#[tokio::test]
async fn gm_dungeon_editor_gm_wakes_cold_systems_fails_closed_and_keeps_cleanup_cold() {
    use crate::system_actor::{
        SystemContentProvider, SystemContentSeedContext, SystemLifecycleState, SystemWakeReason,
    };
    use eve_db::GmActiveEditorState;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailEditorWakeProvider(SolarSystemId, Arc<AtomicBool>);
    impl SystemContentProvider for FailEditorWakeProvider {
        fn name(&self) -> &'static str {
            "test_fail_editor_wake"
        }

        fn seed(&self, sctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            if sctx.solar_system_id == self.0 && self.1.load(Ordering::Acquire) {
                return Err("injected dungeon editor wake failure".into());
            }
            Ok(())
        }
    }

    let sys_id: SolarSystemId = 30_000_142;
    let empty_kw: HashMap<String, PyRep> = HashMap::new();
    let (template_ctx, _) = setup_gm_editor_ctx(sys_id, 90_040_900, true);
    let mut template_ids: Vec<u32> = template_ctx.sde.dungeons.keys().copied().collect();
    template_ids.sort_unstable();
    let (did, room_id, oid, valid_type_id, sample_obj) = template_ids
        .into_iter()
        .filter_map(|id| template_ctx.sde.dungeons.get(&id))
        .find_map(|d| {
            let rooms = resolve_dungeon_rooms_readonly(&template_ctx, d);
            let r = rooms.first()?;
            let o = r.objects.first()?;
            Some((
                d.dungeon_id as i64,
                r.room_id,
                o.object_id,
                i64::from(o.type_id),
                o.clone(),
            ))
        })
        .expect("SDE must contain a dungeon room with at least one object");

    // 1. Wake failures fail closed with SystemUnavailable and zero DB mutations.
    let fail_char_id = 90_040_901;
    let (ctx_fail, mut sess_fail) = setup_gm_editor_ctx(sys_id, fail_char_id, true);
    let next_oid_0 = read_dungeon_editor_store(&ctx_fail, |s| s.next_custom_object_id);
    ctx_fail
        .systems
        .register_content_provider(Arc::new(FailEditorWakeProvider(
            sys_id,
            Arc::new(AtomicBool::new(true)),
        )))
        .expect("register fail wake provider");

    for (method, args) in [
        ("EditDungeon", vec![PyRep::Integer(did), PyRep::Integer(room_id)]),
        ("PlayDungeon", vec![PyRep::Integer(did), PyRep::Integer(room_id)]),
        ("GotoRoom", vec![PyRep::Integer(room_id)]),
    ] {
        let err = handle_gm_dungeon_editor_op(&ctx_fail, &mut sess_fail, method, &args, &empty_kw)
            .await
            .expect_err("failed GM wake must fail closed");
        assert_eq!(err.code, "SystemUnavailable", "{method} must fail with SystemUnavailable");
        assert_eq!(ctx_fail.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
        assert!(ctx_fail.systems.get_handle(sys_id).is_none());
        read_dungeon_editor_store(&ctx_fail, |s| {
            assert!(!s.rooms_by_dungeon.contains_key(&did));
            assert!(!s.active_editors.contains_key(&fail_char_id));
            assert_eq!(s.next_custom_object_id, next_oid_0);
        });
    }

    // Materialize metadata and simulate an active editor whose target system is cold/unavailable:
    // DropIntoDungeonRoom, SetObjectPosition, and SetObjectRadius must fail closed BEFORE
    // allocating custom objects or mutating object coordinates/radius.
    let _ = materialize_dungeon_rooms_in_store(&ctx_fail, did);
    with_dungeon_editor_store(&ctx_fail, |s| {
        s.active_editors.insert(
            fail_char_id,
            GmActiveEditorState {
                dungeon_id: Some(did),
                room_id: Some(room_id),
                godmode: true,
                selected_object_ids: Vec::new(),
                spawned_ball_ids: Vec::new(),
                solar_system_id: Some(sys_id),
            },
        );
    });
    let orig_obj_count = read_dungeon_editor_store(&ctx_fail, |s| {
        s.rooms_by_dungeon[&did]
            .iter()
            .find(|r| r.room_id == room_id)
            .unwrap()
            .objects
            .len()
    });
    let orig_pos = (sample_obj.x, sample_obj.y, sample_obj.z, sample_obj.radius);

    let err_drop = handle_gm_dungeon_editor_op(
        &ctx_fail,
        &mut sess_fail,
        "DropIntoDungeonRoom",
        &[
            PyRep::Integer(room_id),
            PyRep::Integer(valid_type_id),
            PyRep::Real(100.0),
            PyRep::Real(200.0),
            PyRep::Real(300.0),
        ],
        &empty_kw,
    )
    .await
    .expect_err("DropIntoDungeonRoom must fail closed when wake fails");
    assert_eq!(err_drop.code, "SystemUnavailable");

    let err_pos = handle_gm_dungeon_editor_op(
        &ctx_fail,
        &mut sess_fail,
        "SetObjectPosition",
        &[
            PyRep::Integer(oid),
            PyRep::Real(9_999.0),
            PyRep::Real(8_888.0),
            PyRep::Real(7_777.0),
        ],
        &empty_kw,
    )
    .await
    .expect_err("SetObjectPosition must fail closed when wake fails");
    assert_eq!(err_pos.code, "SystemUnavailable");

    let err_rad = handle_gm_dungeon_editor_op(
        &ctx_fail,
        &mut sess_fail,
        "SetObjectRadius",
        &[PyRep::Integer(oid), PyRep::Real(12_345.0)],
        &empty_kw,
    )
    .await
    .expect_err("SetObjectRadius must fail closed when wake fails");
    assert_eq!(err_rad.code, "SystemUnavailable");

    assert_eq!(ctx_fail.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
    read_dungeon_editor_store(&ctx_fail, |s| {
        assert_eq!(s.next_custom_object_id, next_oid_0);
        let r = s
            .rooms_by_dungeon
            .get(&did)
            .and_then(|rs| rs.iter().find(|r| r.room_id == room_id))
            .expect("room remains in store");
        assert_eq!(r.objects.len(), orig_obj_count);
        let obj = r
            .objects
            .iter()
            .find(|o| o.object_id == oid)
            .expect("object remains in store");
        assert_eq!((obj.x, obj.y, obj.z, obj.radius), orig_pos);
    });

    // 2. Each waking GM editor operation wakes a fresh Cold system with GmCommand("gm_dungeon_editor").
    let wake_cases: [(&str, Vec<PyRep>, bool); 6] = [
        ("EditDungeon", vec![PyRep::Integer(did), PyRep::Integer(room_id)], false),
        ("PlayDungeon", vec![PyRep::Integer(did), PyRep::Integer(room_id)], false),
        ("GotoRoom", vec![PyRep::Integer(room_id)], false),
        (
            "DropIntoDungeonRoom",
            vec![
                PyRep::Integer(room_id),
                PyRep::Integer(valid_type_id),
                PyRep::Real(100.0),
                PyRep::Real(200.0),
                PyRep::Real(300.0),
            ],
            true,
        ),
        (
            "SetObjectPosition",
            vec![
                PyRep::Integer(oid),
                PyRep::Real(11.0),
                PyRep::Real(22.0),
                PyRep::Real(33.0),
            ],
            true,
        ),
        ("SetObjectRadius", vec![PyRep::Integer(oid), PyRep::Real(750.0)], true),
    ];
    for (idx, (method, args, needs_active_editor)) in wake_cases.into_iter().enumerate() {
        let cid = 90_040_910 + i64::try_from(idx).unwrap();
        let (ctx_w, mut sess_w) = setup_gm_editor_ctx(sys_id, cid, true);
        assert_eq!(ctx_w.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
        if needs_active_editor {
            with_dungeon_editor_store(&ctx_w, |s| {
                s.active_editors.insert(
                    cid,
                    GmActiveEditorState {
                        dungeon_id: Some(did),
                        room_id: Some(room_id),
                        godmode: true,
                        selected_object_ids: Vec::new(),
                        spawned_ball_ids: Vec::new(),
                        solar_system_id: Some(sys_id),
                    },
                );
            });
        }
        handle_gm_dungeon_editor_op(&ctx_w, &mut sess_w, method, &args, &empty_kw)
            .await
            .unwrap_or_else(|e| panic!("{method} failed unexpectedly: {:?}", e));
        assert!(ctx_w.systems.system_lifecycle_state(sys_id).is_loaded());
        assert!(ctx_w.systems.get_handle(sys_id).is_some());
        assert_eq!(
            ctx_w.systems.last_wake_reason(sys_id),
            Some(SystemWakeReason::GmCommand("gm_dungeon_editor".to_string())),
            "{method} must record GmCommand(gm_dungeon_editor) wake reason"
        );
    }

    // 3. Cleanup operations on a Cold system never wake it.
    let clean_cid = 90_040_920;
    let (ctx_c, mut sess_c) = setup_gm_editor_ctx(sys_id, clean_cid, true);
    let _ = materialize_dungeon_rooms_in_store(&ctx_c, did);
    let extra_oid = 9_888_002_i64;
    with_dungeon_editor_store(&ctx_c, |s| {
        if let Some(rooms) = s.rooms_by_dungeon.get_mut(&did) {
            if let Some(r) = rooms.iter_mut().find(|r| r.room_id == room_id) {
                let mut cloned = sample_obj.clone();
                cloned.object_id = extra_oid;
                r.objects.push(cloned);
            }
        }
        s.active_editors.insert(
            clean_cid,
            GmActiveEditorState {
                dungeon_id: Some(did),
                room_id: Some(room_id),
                godmode: true,
                selected_object_ids: vec![oid],
                spawned_ball_ids: vec![oid, extra_oid],
                solar_system_id: Some(sys_id),
            },
        );
    });
    assert_eq!(ctx_c.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);

    for (method, args) in [
        ("DeleteSelected", vec![PyRep::List(vec![PyRep::Integer(oid)])]),
        ("DeleteGroupObjects", vec![PyRep::Integer(extra_oid)]),
        ("DeleteGroup", vec![PyRep::Integer(room_id)]),
        ("ResetDungeon", vec![PyRep::Integer(did)]),
        ("Reset", Vec::new()),
    ] {
        handle_gm_dungeon_editor_op(&ctx_c, &mut sess_c, method, &args, &empty_kw)
            .await
            .unwrap_or_else(|e| panic!("cold {method} failed: {:?}", e));
        assert_eq!(
            ctx_c.systems.system_lifecycle_state(sys_id),
            SystemLifecycleState::Cold,
            "{method} must keep cold system Cold"
        );
        assert!(ctx_c.systems.get_handle(sys_id).is_none());
    }
}
