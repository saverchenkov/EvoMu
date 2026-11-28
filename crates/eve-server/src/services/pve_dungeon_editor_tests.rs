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

#[test]
fn dungeon_mwd_override_hierarchy_and_default_room_seeding() {
    let sys_id: SolarSystemId = 30_000_142;
    let (ctx, _) = setup_gm_editor_ctx(sys_id, 90_040_001, true);
    let template = ctx
        .sde
        .dungeon_asteroids
        .keys()
        .chain(ctx.sde.dungeon_gas_types.keys())
        .filter_map(|did| ctx.sde.dungeons.get(did))
        .next()
        .cloned()
        .expect("SDE has at least one dungeon with seeded rooms");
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
    let any_did = *ctx
        .sde
        .dungeon_asteroids
        .keys()
        .chain(ctx.sde.dungeon_gas_types.keys())
        .next()
        .expect("SDE dungeon with rooms") as i64;
    let any_tid = *ctx.sde.types.keys().next().expect("SDE type") as i64;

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

    let (&did, tmpl) = ctx
        .sde
        .dungeons
        .iter()
        .find(|(_, d)| {
            resolve_dungeon_rooms_readonly(&ctx, d)
                .iter()
                .any(|r| !r.objects.is_empty())
        })
        .expect("SDE dungeon with rooms and default objects");
    let rooms = resolve_dungeon_rooms_readonly(&ctx, tmpl);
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

    let (&did, tmpl) = ctx
        .sde
        .dungeons
        .iter()
        .find(|(_, d)| {
            resolve_dungeon_rooms_readonly(&ctx, d)
                .iter()
                .any(|r| !r.objects.is_empty())
        })
        .expect("SDE dungeon with rooms and default objects");
    let rooms = resolve_dungeon_rooms_readonly(&ctx, tmpl);
    let room = rooms.iter().find(|r| !r.objects.is_empty()).expect("room with objects");
    let valid_type_id = i64::from(room.objects[0].type_id);

    let (e0, c0) = (ctx.db.state_epoch(), ctx.db.tx_commit_count());
    let next_oid_0 = read_dungeon_editor_store(&ctx, |s| s.next_custom_object_id);

    // 1. Mutating or deleting nonexistent objects returns ObjectNotFound with zero DB commits.
    let bogus_oid = 9_999_999_991_i64;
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
    if let Some((&both_did, _gas)) = ctx.sde.dungeon_asteroids.iter().find(|(d, entries)| {
        !entries.is_empty()
            && ctx.sde.dungeons.contains_key(d)
            && ctx.sde.dungeon_gas_types.get(d).is_some_and(|g| !g.is_empty())
    }) {
        let shadowed_gas_oid = 1_960_000_000 + (i64::from(both_did) * 100 + 1) * 100 + 1;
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
    let bogus_room_id = i64::from(did) * 100 + 99;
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

    // 3. Delete an SDE room, then verify DropIntoDungeonRoom / EditGroupName / DeleteGroup / GetDunObjects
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
        "EditGroupName",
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
async fn non_finite_coordinates_and_radius_are_rejected_without_state_change() {
    let (ctx, mut session) = setup_gm_editor_ctx(30_000_142, 90_040_005, true);
    let empty_kw = HashMap::new();

    let (&did, tmpl) = ctx
        .sde
        .dungeons
        .iter()
        .find(|(_, d)| {
            resolve_dungeon_rooms_readonly(&ctx, d)
                .iter()
                .any(|r| !r.objects.is_empty())
        })
        .expect("SDE dungeon with rooms and default objects");
    let rooms = resolve_dungeon_rooms_readonly(&ctx, tmpl);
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
