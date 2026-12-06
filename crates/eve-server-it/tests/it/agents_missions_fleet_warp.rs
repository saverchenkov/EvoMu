//! Cross-layer agent, mission bookmark, and fleet-warp integration tests.

#![forbid(unsafe_code)]

use eve_db::{
    BookmarkRecord, FleetMemberRecord, FleetRecord, FleetRole, InventoryFlag,
    InventoryItemRecord, WorldRepository,
};
use eve_destiny::{Ball, CombatState, DVec3, MovementMode};
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use eve_server::router::{BoundObjectEntry, ServerContext};
use eve_server::services::agents_missions::{handle, handle_with_bound};
use eve_server::services::mission_fixture::{self, MissionFixture};
use eve_server::system_actor::SystemHandle;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn test_ctx() -> ServerContext {
    ServerContext::with_sde_and_repository(shared_sde(), Arc::new(WorldRepository::with_demo_seed()))
        .with_seeded_rng(eve_server::rng::TEST_MODE_DEFAULT_SEED)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle())
}

async fn wire_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    bound_id: Option<u64>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let mut harness = crate::common::borrow_wire_harness(ctx, sess)
        .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly);
    harness.transport_mut().preserve_char_notifications = true;
    harness
        .call_exchange(service, bound_id, method, args, kwargs)
        .await
        .result
        .map_err(|err| eve_proto::BridgeRpcError {
            code: err.code,
            message: err.message,
            client_error: None,
        })
}


fn bound_agent(char_id: i64, agent_id: i64) -> BoundObjectEntry {
    BoundObjectEntry::new(
        1,
        1,
        1,
        char_id,
        "agentMgr".into(),
        agent_id,
        format!("N=1:{agent_id}"),
        1,
    )
}

fn docked_session(char_id: i64, sys_id: u32, station_id: Option<i64>) -> SessionState {
    let mut sess = SessionState::new(1);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(1_000_009);
    sess.solar_system_id = Some(sys_id);
    sess.station_id = station_id;
    sess.ship_id = Some(100_000_001);
    sess.role = service_roles::ROLE_PLAYER;
    sess
}

fn spawn_ship_in_space(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    type_id: u32,
    sys_id: u32,
    pos: DVec3,
) {
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let handle_sys = ctx.systems.get_or_spawn(sys_id);
    handle_sys.try_spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState {
            shield_hp: 500.0,
            max_shield_hp: 500.0,
            armor_hp: 500.0,
            max_armor_hp: 500.0,
            structure_hp: 500.0,
            max_structure_hp: 500.0,
            capacitor: 250.0,
            max_capacitor: 250.0,
            ..Default::default()
        },
    );
}

fn mark_char_online(ctx: &ServerContext, sess: &mut SessionState, char_id: i64) {
    let char_uid = ctx.db.with_mut_snapshot(|snap| {
        snap.characters
            .get(&char_id)
            .map(|c| c.user_id)
            .filter(|uid| snap.accounts.values().any(|a| a.user_id == *uid))
            .unwrap_or_else(|| {
                let demo_uid = snap.accounts.values().next().map(|a| a.user_id).unwrap_or(1);
                if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.user_id = demo_uid;
                }
                demo_uid
            })
    });
    sess.user_id = Some(char_uid);
    ctx.db
        .acquire_online_lock(
            char_uid,
            sess.session_id,
            Some(char_id),
            true,
            ctx.now_unix_secs(),
        )
        .expect("acquire online lock for character notification delivery");
}


#[tokio::test]
async fn v24_warp_to_location_ordinal_bookmark_referring_agent_fleet_and_p2_fixes() {
    const LOC_DUNGEON: &str = "dungeon";
    const LOC_BOOKMARK: &str = "bookmark";

    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_fc = 90_000_001_i64;
    let char_wing_yes = 90_000_202_i64;
    let char_wing_no = 90_000_203_i64;
    let ship_fc = 951_300_001_i64;
    let ship_yes = 951_300_002_i64;
    let ship_no = 951_300_003_i64;
    let bm0_id = 951_300_010_i64;
    let bm1_id = 951_300_011_i64;
    let zero_st_bm_id = 951_300_012_i64;
    let mission_id = 1_910_u32;
    let kw = HashMap::new();

    let agent = ctx
        .sde
        .agents
        .values()
        .find(|a| {
            a.solar_system_id == Some(sys_id)
                && a.station_id
                    .and_then(|st_id| ctx.sde.stations.get(&st_id))
                    .is_some()
        })
        .expect("system must have at least one SDE station agent");
    let st_id = agent.station_id.expect("agent station verified");
    let st_pos = ctx.sde.stations.get(&st_id).expect("SDE station").position;
    let start_pos = st_pos + glam::DVec3::new(-2_000_000.0, 0.0, 0.0);
    let bm0_pos = start_pos + glam::DVec3::new(0.0, 600_000.0, 0.0);
    let bm1_pos = start_pos + glam::DVec3::new(0.0, 0.0, 900_000.0);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_fc);
        let template_ch = snap.characters[&char_fc].clone();
        for (cid, sid) in [
            (char_fc, ship_fc),
            (char_wing_yes, ship_yes),
            (char_wing_no, ship_no),
        ] {
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = snap
                .characters
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| template_ch.clone());
            ch.character_id = cid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        snap.bookmarks.insert(
            bm0_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm0_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Pocket 0".into(),
                x: bm0_pos.x,
                y: bm0_pos.y,
                z: bm0_pos.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        snap.bookmarks.insert(
            bm1_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm1_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Pocket 1".into(),
                x: bm1_pos.x,
                y: bm1_pos.y,
                z: bm1_pos.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        // Zeroed station bookmark to verify SDE station coordinate fallback (Minor P2 note 2).
        snap.bookmarks.insert(
            zero_st_bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: zero_st_bm_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Zeroed Station BM".into(),
                x: 0.0,
                y: 0.0,
                z: 0.0,
                item_id: Some(st_id),
                memo: "Station".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_fc, mission_id, agent.agent_id, sys_id)
                .current_room_id(1)
                .bookmark_id(Some(bm0_id)),
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_yes, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        (ship_no, glam::DVec3::new(2_000.0, 0.0, 0.0)),
    ] {
        sys_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: start_pos + offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                eve_destiny::CombatState::default(),
            )
            .await
            .unwrap();
    }

    let mut sess = docked_session(char_fc, sys_id, None);
    sess.ship_id = Some(ship_fc);
    let bound = bound_agent(char_fc, agent.agent_id);

    // 1. GetMyJournalDetails emits only the mission's linked `bookmark_id` (`bm0_id`) at ordinal 0;
    //    unlinked personal bookmarks whose memo contains "Mission Pocket" (`bm1_id`) are ignored.
    let journal = handle_with_bound(
        &ctx,
        &mut sess,
        Some(&bound),
        "agentMgr",
        "GetMyJournalDetails",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::Tuple(j_parts) = journal else {
        panic!("expected journal tuple");
    };
    let PyRep::List(m_rows) = &j_parts[0] else {
        panic!("expected mission list");
    };
    assert_eq!(m_rows.len(), 1);
    let PyRep::Tuple(m_tuple) = &m_rows[0] else {
        panic!("expected mission tuple");
    };
    let PyRep::List(bm_rows) = &m_tuple[6] else {
        panic!("expected bookmark list");
    };
    assert_eq!(bm_rows.len(), 1);
    assert_eq!(
        bm_rows[0].dict_get("bookmarkID").and_then(|v| v.as_i64()),
        Some(bm0_id)
    );
    assert_eq!(
        bm_rows[0].dict_get("locationNumber").and_then(|v| v.as_i64()),
        Some(0)
    );

    // 2. V24 5-arg WarpToLocation("dungeon", 1, ...) must reject unlinked memo-spoofed bookmark #1,
    //    while locationNumber=0 warps to the mission's linked bookmark `bm0_pos`.
    let err_spoof = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_DUNGEON.into()),
            PyRep::Integer(1),
            PyRep::Real(0.0),
            PyRep::Bool(false),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_spoof.code, "InvalidMissionLocation");

    let res_ref = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_DUNGEON.into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(false),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_ref, PyRep::Bool(true));
    let (_, ball0) = sys_handle.get_ball_snapshot(ship_fc).await.unwrap().unwrap();
    match ball0.mode {
        eve_destiny::MovementMode::Warp { destination, .. } => {
            assert!(
                destination.distance(bm0_pos) < 1.0,
                "locationNumber=0 must warp to bm0 ({bm0_pos:?}), got {destination:?}"
            );
        }
        other => panic!("expected Warp to bm0, got {other:?}"),
    }

    // 3. Bound agent moniker with locationNumber=0 also resolves linked bookmark #0.
    let _ = sys_handle
        .set_movement_mode(ship_fc, eve_destiny::MovementMode::Stop)
        .await;
    let res_bound = handle_with_bound(
        &ctx,
        &mut sess,
        Some(&bound),
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_DUNGEON.into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(false),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_bound, PyRep::Bool(true));

    // 4. Truthy args[3] (`fleet = true`) rejects NotInFleet when solo, and fleet-warps eligible members when FC.
    let _ = sys_handle
        .set_movement_mode(ship_fc, eve_destiny::MovementMode::Stop)
        .await;
    let err_no_fleet = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_DUNGEON.into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(true),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(err_no_fleet.code, "NotInFleet");

    let fleet_id = 777_901_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing_yes,
            eve_db::FleetMemberRecord {
                character_id: char_wing_yes,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing_no,
            eve_db::FleetMemberRecord {
                character_id: char_wing_no,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: false,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing_yes, char_wing_no],
                member_details,
                ..Default::default()
            },
        );
    });
    sess.fleet_id = Some(fleet_id);
    let res_fleet = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_DUNGEON.into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(true),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_fleet, PyRep::Bool(true));
    let (_, fc_ball) = sys_handle.get_ball_snapshot(ship_fc).await.unwrap().unwrap();
    let (_, yes_ball) = sys_handle
        .get_ball_snapshot(ship_yes)
        .await
        .unwrap()
        .unwrap();
    let (_, no_ball) = sys_handle
        .get_ball_snapshot(ship_no)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(fc_ball.mode, eve_destiny::MovementMode::Warp { .. }));
    assert!(matches!(yes_ball.mode, eve_destiny::MovementMode::Warp { .. }));
    assert!(matches!(no_ball.mode, eve_destiny::MovementMode::Stop));

    // 5. Zeroed station bookmark falls back to SDE station coordinates (Minor P2 note 2).
    sess.fleet_id = None;
    let _ = sys_handle
        .set_movement_mode(ship_fc, eve_destiny::MovementMode::Stop)
        .await;
    let res_st_bm = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_BOOKMARK.into()),
            PyRep::Integer(zero_st_bm_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_st_bm, PyRep::Bool(true));
    let (_, st_ball) = sys_handle.get_ball_snapshot(ship_fc).await.unwrap().unwrap();
    match st_ball.mode {
        eve_destiny::MovementMode::Warp { destination, .. } => {
            assert!(
                destination.distance(st_pos) < 100_000.0,
                "zeroed station bookmark must fall back to SDE station coords ({st_pos:?}), got {destination:?}"
            );
        }
        other => panic!("expected Warp to station coords, got {other:?}"),
    }

    // 6. Capacitor-shortened warp staying inside the same dungeon pocket passes adjusted dest_pos
    //    to `on_warp_start_leave_dungeon_if_needed` and does NOT emit `OnExitingDungeon` (Minor P2 note 1).
    let entry_pos = glam::DVec3::new(840_000.0, 0.0, 0.0);
    let room1_pos = glam::DVec3::new(1_000_000.0, 0.0, 0.0);
    let far_out_bm_id = 951_300_013_i64;
    eve_server::services::pve_dungeon_runtime::with_dungeon_runtime_store(&ctx, |store| {
        store.instances.insert(
            958_001,
            eve_db::DungeonRuntimeInstance {
                instance_id: 958_001,
                dungeon_id: 9_801,
                dungeon_name: "CapClamp Pocket".into(),
                category: "Combat".into(),
                archetype: "Deadspace".into(),
                solar_system_id: sys_id,
                owner_char_id: char_fc,
                base_position: room1_pos.to_array(),
                disallow_mwd: false,
                entry_gate_ball_id: None,
                entry_gate_pos: Some(entry_pos.to_array()),
                entry_gate_locked: false,
                current_room_index: 1,
                rooms: vec![eve_db::DungeonRuntimeRoom {
                    room_index: 1,
                    room_id: 9_801_01,
                    room_name: "Room 1".into(),
                    position: room1_pos.to_array(),
                    gate_destination_pos: room1_pos.to_array(),
                    gated: false,
                    disallow_mwd: None,
                    gate_ball_id: None,
                    gate_locked: false,
                    objects: Vec::new(),
                    npc_groups: Vec::new(),
                    triggers: Vec::new(),
                    spawned: false,
                    cleared: false,
                    ..Default::default()
                }],
                completed: false,
                despawned: false,
                active_objective_id: 0,
                last_completed_task_id: None,
                completed_task_ids: Vec::new(),
                created_unix: ctx.now_unix(),
                ..Default::default()
            },
        );
    });
    let base_wcn = ctx
        .sde
        .types
        .get(&587)
        .and_then(|t| t.default_attributes.get(&153).copied())
        .unwrap_or(1.24e-6);
    let wdo_lvl = ctx.db.with_snapshot(|snap| {
        snap.skills
            .get(&char_fc)
            .and_then(|m| m.get(&3455))
            .map(|s| s.level.min(5))
            .unwrap_or(0)
    });
    let eff_wcn = base_wcn * (1.0 - 0.10 * (wdo_lvl as f64));
    let cap_for_160km = (eff_wcn * 1_000_000.0 / 149_597_870_700.0) * 160_000.0;
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(
            far_out_bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: far_out_bm_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Far Outside".into(),
                x: 10_000_000.0,
                y: 0.0,
                z: 0.0,
                item_id: None,
                memo: String::new(),
                folder_id: None,
                is_shared: false,
            },
        );
    });
    sys_handle.try_remove_ball(ship_fc);
    let mut low_cap_cs = eve_destiny::CombatState::default();
    low_cap_cs.max_capacitor = 500.0;
    low_cap_cs.capacitor = cap_for_160km;
    sys_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_fc,
                type_id: 587,
                position: entry_pos,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            low_cap_cs,
        )
        .await
        .unwrap();
    let _ = ctx.drain_notifications_for_char(char_fc);
    let res_cap_clamp = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String(LOC_BOOKMARK.into()),
            PyRep::Integer(far_out_bm_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_cap_clamp, PyRep::Bool(true));
    let notes = ctx.drain_notifications_for_char(char_fc);
    assert!(
        !notes.iter().any(|n| n.event == "OnExitingDungeon"),
        "capacitor-clamped warp landing inside same dungeon must not emit OnExitingDungeon"
    );
}


#[tokio::test]
async fn agent_fleet_warp_zero_warped_skips_wave_and_partial_warped_runs_hooks_only_for_warped() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_fc = 90_000_201_i64;
    let char_wing = 90_000_202_i64;
    let ship_fc = 952_100_001_i64;
    let ship_wing = 952_100_002_i64;
    let fleet_id = 777_950_i64;
    let mission_id = 95_201_u32;
    let bm_id = 952_200_001_i64;
    let kw = HashMap::new();

    let agent = ctx
        .sde
        .agents
        .values()
        .find(|a| a.solar_system_id == Some(sys_id))
        .expect("system must have SDE agent");
    let start_pos = glam::DVec3::new(1_000_000.0, 0.0, 0.0);
    let pocket_pos = glam::DVec3::new(10_000_000.0, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_fc);
        let template_ch = snap.characters.values().next().unwrap().clone();
        let template_acc = snap.accounts.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
            let uid = 952_001 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("fleet_warp_user_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = snap.characters.get(&cid).cloned().unwrap_or_else(|| template_ch.clone());
            ch.character_id = cid;
            ch.user_id = uid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        snap.bookmarks.insert(
            bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Pocket Objective".into(),
                x: pocket_pos.x,
                y: pocket_pos.y,
                z: pocket_pos.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_fc, mission_id, agent.agent_id, sys_id)
                .current_room_id(1)
                .npcs_remaining(2)
                .bookmark_id(Some(bm_id)),
        );
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing,
            eve_db::FleetMemberRecord {
                character_id: char_wing,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing],
                member_details,
                ..Default::default()
            },
        );
    });

    eve_server::services::pve_dungeon_runtime::with_dungeon_runtime_store(&ctx, |store| {
        for (inst_id, owner) in [(958_201_i64, char_fc), (958_202_i64, char_wing)] {
            store.instances.insert(
                inst_id,
                eve_db::DungeonRuntimeInstance {
                    instance_id: inst_id,
                    dungeon_id: 9_821,
                    dungeon_name: "Fleet Pocket Exit".into(),
                    category: "Combat".into(),
                    archetype: "Deadspace".into(),
                    solar_system_id: sys_id,
                    owner_char_id: owner,
                    base_position: start_pos.to_array(),
                    disallow_mwd: false,
                    entry_gate_ball_id: None,
                    entry_gate_pos: None,
                    entry_gate_locked: false,
                    current_room_index: 0,
                    rooms: vec![eve_db::DungeonRuntimeRoom {
                        room_index: 0,
                        room_id: 9_821_00,
                        room_name: "Entry".into(),
                        position: start_pos.to_array(),
                        gate_destination_pos: start_pos.to_array(),
                        gated: false,
                        disallow_mwd: None,
                        gate_ball_id: None,
                        gate_locked: false,
                        objects: Vec::new(),
                        npc_groups: Vec::new(),
                        triggers: Vec::new(),
                        spawned: false,
                        cleared: false,
                        ..Default::default()
                    }],
                    completed: false,
                    despawned: false,
                    active_objective_id: 0,
                    last_completed_task_id: None,
                    completed_task_ids: Vec::new(),
                    created_unix: ctx.now_unix(),
                    ..Default::default()
                },
            );
        }
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ] {
        let mut cs = eve_destiny::CombatState::default();
        cs.capacitor = 0.0;
        sys_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: start_pos + offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
    }

    let now = ctx.now_unix();
    for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
        ctx.db
            .acquire_online_lock(952_001 + idx as u64, 952_500 + idx as u64, Some(cid), true, now)
            .expect("online lock");
        let _ = sys_handle
            .modify_combat_state(sid, |cs| {
                cs.undock_invulnerable_remaining_ticks = 60;
            })
            .await;
        eve_server::sp6_lifecycle::with_mut_sp6_state(&ctx.db, |st| {
            st.safe_logoffs.insert(
                cid,
                eve_db::SafeLogoffEntry {
                    char_id: cid,
                    ship_id: sid,
                    solar_system_id: sys_id,
                    started_unix: now,
                    complete_at_unix: now + 30,
                    completed: false,
                },
            );
        });
    }
    let _ = ctx.drain_notifications_for_char(char_fc);
    let _ = ctx.drain_notifications_for_char(char_wing);

    let mut sess = docked_session(char_fc, sys_id, None);
    sess.ship_id = Some(ship_fc);
    sess.fleet_id = Some(fleet_id);

    // 1. Both ships have 0 GJ cap -> 0 ships warp -> returns false, no wave spawned, hooks skipped.
    let res_zero = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String("dungeon".into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(true),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_zero, PyRep::Bool(false));
    ctx.db.with_snapshot(|snap| {
        assert!(mission_fixture::get(snap, char_fc, mission_id).unwrap().spawned_npc_ball_ids.is_empty());
        assert!(snap.sp6_lifecycle.safe_logoffs.contains_key(&char_fc));
        assert!(snap.sp6_lifecycle.safe_logoffs.contains_key(&char_wing));
    });
    assert_eq!(
        sys_handle
            .get_combat_state(ship_fc)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        60
    );
    assert_eq!(
        sys_handle
            .get_combat_state(ship_wing)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        60
    );

    // 2. Restore wingmate capacitor only -> FC skipped, wingmate warps -> wave spawns and ONLY
    //    warped wingmate runs `on_warp_initiated_hooks` & `on_warp_start_leave_dungeon_if_needed`.
    sys_handle.set_capacitor(ship_wing, 250.0).await.unwrap();
    let res_partial = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String("dungeon".into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(true),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res_partial, PyRep::Bool(true));

    let (_, fc_b) = sys_handle.get_ball_snapshot(ship_fc).await.unwrap().unwrap();
    let (_, wing_b) = sys_handle.get_ball_snapshot(ship_wing).await.unwrap().unwrap();
    assert!(matches!(fc_b.mode, eve_destiny::MovementMode::Stop));
    assert!(matches!(wing_b.mode, eve_destiny::MovementMode::Warp { .. }));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(mission_fixture::get(snap, char_fc, mission_id).unwrap().spawned_npc_ball_ids.len(), 2);
        assert!(snap.sp6_lifecycle.safe_logoffs.contains_key(&char_fc));
        assert!(!snap.sp6_lifecycle.safe_logoffs.contains_key(&char_wing));
    });
    assert_eq!(
        sys_handle
            .get_combat_state(ship_fc)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        60
    );
    assert_eq!(
        sys_handle
            .get_combat_state(ship_wing)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        0
    );

    let fc_notes = ctx.drain_notifications_for_char(char_fc);
    let wing_notes = ctx.drain_notifications_for_char(char_wing);
    assert!(!fc_notes.iter().any(|n| n.event == "OnExitingDungeon"));
    assert!(wing_notes.iter().any(|n| n.event == "OnExitingDungeon"));
}


#[tokio::test]
async fn agent_fleet_warp_deduplicates_invuln_cancel_and_enforces_destination_bubble_interception() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let sys_id = 30_000_142_u32;
    let char_fc = 90_000_981_i64;
    let char_wing = 90_000_982_i64;
    let ship_fc = 959_100_001_i64;
    let ship_wing = 959_100_002_i64;
    let fleet_id = 959_001_i64;
    let mission_id = 95_901_u32;
    let bm_id = 959_200_001_i64;

    let agent = ctx
        .sde
        .agents
        .values()
        .find(|a| a.solar_system_id == Some(sys_id))
        .expect("system must have SDE agent");
    let start_pos = glam::DVec3::new(1_000_000.0, 0.0, 0.0);
    let pocket_pos = glam::DVec3::new(20_000_000.0, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_fc);
        let template_ch = snap.characters.values().next().unwrap().clone();
        let template_acc = snap.accounts.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
            let uid = 959_001 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("agent_fleet_parity_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = template_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        snap.bookmarks.insert(
            bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Pocket Objective".into(),
                x: pocket_pos.x,
                y: pocket_pos.y,
                z: pocket_pos.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_fc, mission_id, agent.agent_id, sys_id)
                .current_room_id(1)
                .npcs_remaining(2)
                .bookmark_id(Some(bm_id)),
        );
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing,
            eve_db::FleetMemberRecord {
                character_id: char_wing,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing],
                member_details,
                ..Default::default()
            },
        );
    });

    eve_server::services::pve_dungeon_runtime::with_dungeon_runtime_store(&ctx, |store| {
        for (inst_id, owner) in [(959_301_i64, char_fc), (959_302_i64, char_wing)] {
            store.instances.insert(
                inst_id,
                eve_db::DungeonRuntimeInstance {
                    instance_id: inst_id,
                    dungeon_id: 9_921,
                    dungeon_name: "Agent Fleet Parity Pocket".into(),
                    category: "Deadspace".into(),
                    archetype: "Deadspace".into(),
                    solar_system_id: sys_id,
                    owner_char_id: owner,
                    base_position: start_pos.to_array(),
                    disallow_mwd: false,
                    entry_gate_ball_id: None,
                    entry_gate_pos: None,
                    entry_gate_locked: false,
                    current_room_index: 0,
                    rooms: vec![eve_db::DungeonRuntimeRoom {
                        room_index: 0,
                        room_id: 9_921_00,
                        room_name: "Entry".into(),
                        position: start_pos.to_array(),
                        gate_destination_pos: start_pos.to_array(),
                        gated: false,
                        disallow_mwd: None,
                        gate_ball_id: None,
                        gate_locked: false,
                        objects: Vec::new(),
                        npc_groups: Vec::new(),
                        triggers: Vec::new(),
                        spawned: false,
                        cleared: false,
                        ..Default::default()
                    }],
                    completed: false,
                    despawned: false,
                    active_objective_id: 0,
                    last_completed_task_id: None,
                    completed_task_ids: Vec::new(),
                    created_unix: ctx.now_unix(),
                    ..Default::default()
                },
            );
        }
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ] {
        let mut cs = eve_destiny::CombatState::default();
        cs.undock_invulnerable_remaining_ticks = 20;
        sys_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: start_pos + offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
    }
    sys_handle
        .add_warp_bubble(959_401, pocket_pos - glam::DVec3::new(100_000.0, 0.0, 0.0), 20_000.0)
        .await
        .unwrap();

    let now = ctx.now_unix();
    for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
        ctx.db
            .acquire_online_lock(959_001 + idx as u64, 959_500 + idx as u64, Some(cid), true, now)
            .expect("online lock");
        let _ = sys_handle
            .modify_combat_state(sid, |cs| {
                cs.undock_invulnerable_remaining_ticks = 60;
            })
            .await;
    }
    let _ = ctx.drain_notifications_for_char(char_fc);
    let _ = ctx.drain_notifications_for_char(char_wing);

    let mut sess = docked_session(char_fc, sys_id, None);
    sess.user_id = Some(959_001);
    sess.session_id = 959_500;
    sess.ship_id = Some(ship_fc);
    sess.fleet_id = Some(fleet_id);

    let res = handle(
        &ctx,
        &mut sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String("dungeon".into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(true),
            PyRep::Integer(agent.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res, PyRep::Bool(true));

    // Destination catch bubble intercepted both fleetmates before pocket_pos.
    for sid in [ship_fc, ship_wing] {
        let (_, b) = sys_handle.get_ball_snapshot(sid).await.unwrap().unwrap();
        match b.mode {
            eve_destiny::MovementMode::Warp { destination, .. } => {
                assert!(
                    destination.x < pocket_pos.x - 50_000.0,
                    "ship {sid} must be caught by destination warp bubble, got {destination:?}"
                );
            }
            other => panic!("expected Warp mode for ship {sid}, got {other:?}"),
        }
    }

    // Both OnInvulnCancelled and OnExitingDungeon fire strictly once per warped member.
    for cid in [char_fc, char_wing] {
        let notes = ctx.drain_notifications_for_char(cid);
        assert_eq!(
            notes.iter().filter(|n| n.event == "OnInvulnCancelled").count(),
            1,
            "char {cid} must receive exactly one OnInvulnCancelled"
        );
        assert_eq!(
            notes.iter().filter(|n| n.event == "OnExitingDungeon").count(),
            1,
            "char {cid} must receive exactly one OnExitingDungeon"
        );
    }
}


#[tokio::test]
async fn fleet_agent_warp_dungeon_and_bookmark_respect_200km_landing_radius() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let mut jita_agents: Vec<i64> = ctx.sde.agents.keys().copied().collect();
    jita_agents.sort_unstable();
    let ag_enc = jita_agents[0];
    let ag_mine = jita_agents[1];
    let ag_enc2 = jita_agents[2];
    let ag_mine2 = jita_agents[3];
    let char_fc = 959_601_i64;
    let char_wing = 959_602_i64;
    let ship_fc = 959_611_i64;
    let ship_wing = 959_612_i64;
    let fleet_id = 959_620_i64;
    let bm_enc_id = 959_630_i64;
    let mid_enc = 98_404_u32;
    let bm_mine_id = 959_631_i64;
    let ast_id = 959_632_i64;
    let mid_mine = 98_405_u32;
    let bm_enc2_id = 959_633_i64;
    let mid_enc2 = 98_406_u32;
    let bm_mine2_id = 959_634_i64;
    let ast2_id = 959_635_i64;
    let mid_mine2 = 98_407_u32;
    let bubble_enc_id = 959_640_i64;
    let bubble_mine_id = 959_641_i64;
    let pocket_enc_pos = glam::DVec3::new(5.0e12, 0.0, 0.0);
    let pocket_mine_pos = glam::DVec3::new(5.5e12, 0.0, 0.0);
    let pocket_enc2_pos = glam::DVec3::new(6.0e12, 0.0, 0.0);
    let pocket_mine2_pos = glam::DVec3::new(6.5e12, 0.0, 0.0);
    let start_pos = glam::DVec3::ZERO;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let template_acc = snap.accounts.values().next().unwrap().clone();
        let template_ch = snap.characters.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
            let uid = 959_650 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("fleet_warp_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = template_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        for (bid, m_id, ag_id, origin) in [
            (bm_enc_id, mid_enc, ag_enc, pocket_enc_pos),
            (bm_enc2_id, mid_enc2, ag_enc2, pocket_enc2_pos),
        ] {
            snap.bookmarks.insert(
                bid,
                eve_db::BookmarkRecord {
                    bookmark_id: bid,
                    owner_id: char_fc,
                    solar_system_id: sys_id,
                    label: format!("OWN1 Fleet Enc {m_id}"),
                    x: origin.x,
                    y: origin.y,
                    z: origin.z,
                    item_id: None,
                    memo: "Mission Pocket".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
            mission_fixture::insert(
                snap,
                MissionFixture::accepted(char_fc, m_id, ag_id, sys_id)
                    .bookmark_id(Some(bid))
                    .site_origin_m(Some([origin.x as i64, 0, 0]))
                    .npcs_remaining(2)
                    .initial_wave_count(Some(2))
                    .initial_wave_types(Some(vec![34_155])),
            );
        }
        for (bid, aid, m_id, ag_id, origin) in [
            (bm_mine_id, ast_id, mid_mine, ag_mine, pocket_mine_pos),
            (bm_mine2_id, ast2_id, mid_mine2, ag_mine2, pocket_mine2_pos),
        ] {
            snap.bookmarks.insert(
                bid,
                eve_db::BookmarkRecord {
                    bookmark_id: bid,
                    owner_id: char_fc,
                    solar_system_id: sys_id,
                    label: format!("OWN1 Fleet Mine {m_id}"),
                    x: origin.x,
                    y: origin.y,
                    z: origin.z,
                    item_id: None,
                    memo: "Mission Pocket".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
            snap.asteroids.insert(
                aid,
                eve_db::AsteroidRecord {
                    asteroid_id: aid,
                    solar_system_id: sys_id,
                    belt_id: 0,
                    type_id: 1230,
                    quantity: 5_000,
                    initial_quantity: 5_000,
                    position: (origin.x + 8_000.0, origin.y, origin.z),
                    radius: 50.0,
                },
            );
            mission_fixture::insert(
                snap,
                MissionFixture::accepted(char_fc, m_id, ag_id, sys_id)
                    .bookmark_id(Some(bid))
                    .site_origin_m(Some([origin.x as i64, 0, 0]))
                    .asteroid_entity_id(Some(aid))
                    .required_delivery_type_id(Some(1230))
                    .required_delivery_qty(100),
            );
            snap.missions
                .update_by_character_template(char_fc, m_id, |m| {
                    m.kind = eve_db::MissionKind::Mining;
                })
                .unwrap();
        }
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing,
            eve_db::FleetMemberRecord {
                character_id: char_wing,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing],
                member_details,
                ..Default::default()
            },
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ] {
        let mut cs = ctx.build_type_combat_state(587);
        cs.capacitor = 250.0;
        cs.max_capacitor = 250.0;
        sys_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: start_pos + offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 350.0,
                    inertia: 2.0,
                    mass: 1_067_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
    }
    let now = ctx.now_unix();
    for (idx, cid) in [char_fc, char_wing].into_iter().enumerate() {
        ctx.db
            .acquire_online_lock(959_650 + idx as u64, 959_670 + idx as u64, Some(cid), true, now)
            .expect("online lock");
    }

    let mut sess = docked_session(char_fc, sys_id, None);
    sess.user_id = Some(959_650);
    sess.session_id = 959_670;
    sess.ship_id = Some(ship_fc);
    sess.fleet_id = Some(fleet_id);

    // 1. Bubble > 200 km short intercepts all fleetmates -> neither "dungeon" nor "bookmark" spawns.
    sys_handle
        .add_warp_bubble(bubble_enc_id, pocket_enc_pos - glam::DVec3::new(500_000.0, 0.0, 0.0), 20_000.0)
        .await
        .unwrap();
    sys_handle
        .add_warp_bubble(bubble_mine_id, pocket_mine_pos - glam::DVec3::new(500_000.0, 0.0, 0.0), 20_000.0)
        .await
        .unwrap();
    for (loc_type, loc_num, ag_id, is_enc) in [
        ("dungeon", i64::from(mid_enc), ag_enc, true),
        ("bookmark", bm_enc_id, ag_enc, true),
        ("dungeon", i64::from(mid_mine), ag_mine, false),
        ("bookmark", bm_mine_id, ag_mine, false),
    ] {
        for (sid, offset) in [
            (ship_fc, glam::DVec3::ZERO),
            (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        ] {
            let _ = sys_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
            let _ = sys_handle.set_ball_position(sid, start_pos + offset).await;
            sys_handle.try_update_combat_state(sid, |cs| {
                cs.capacitor = 250.0;
                cs.max_capacitor = 250.0;
            });
        }
        let r = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "WarpToLocation",
            &[
                PyRep::String(loc_type.into()),
                PyRep::Integer(loc_num),
                PyRep::Real(0.0),
                PyRep::Bool(true),
                PyRep::Integer(ag_id),
            ],
            &kw,
        )
        .await
        .unwrap()
        .expect("bubbled fleet warp succeeds");
        assert_eq!(r, PyRep::Bool(true));
        if is_enc {
            ctx.db.with_snapshot(|snap| {
                assert!(
                    mission_fixture::get(snap, char_fc, mid_enc).unwrap().spawned_npc_ball_ids.is_empty(),
                    "bubbled fleet {loc_type} warp must not spawn NPCs"
                );
            });
        } else {
            assert!(sys_handle.get_ball_snapshot(ast_id).await.unwrap().is_none());
        }
    }

    // 2. Remove bubbles; cap-truncate all fleetmates -> fleet "dungeon" still skips spawning.
    assert!(sys_handle.remove_warp_bubble(bubble_enc_id).await.unwrap());
    assert!(sys_handle.remove_warp_bubble(bubble_mine_id).await.unwrap());
    for (loc_num, ag_id, is_enc) in [
        (i64::from(mid_enc), ag_enc, true),
        (i64::from(mid_mine), ag_mine, false),
    ] {
        for (sid, offset) in [
            (ship_fc, glam::DVec3::ZERO),
            (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        ] {
            let _ = sys_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
            let _ = sys_handle.set_ball_position(sid, start_pos + offset).await;
            sys_handle.try_update_combat_state(sid, |cs| {
                cs.capacitor = 10.0;
                cs.max_capacitor = 250.0;
            });
        }
        let truncated_ok = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "WarpToLocation",
            &[
                PyRep::String("dungeon".into()),
                PyRep::Integer(loc_num),
                PyRep::Real(0.0),
                PyRep::Bool(true),
                PyRep::Integer(ag_id),
            ],
            &kw,
        )
        .await
        .unwrap()
        .expect("low-cap fleet warp initiates");
        assert_eq!(truncated_ok, PyRep::Bool(true));
        if is_enc {
            ctx.db.with_snapshot(|snap| {
                assert!(mission_fixture::get(snap, char_fc, mid_enc).unwrap().spawned_npc_ball_ids.is_empty());
            });
        } else {
            assert!(sys_handle.get_ball_snapshot(ast_id).await.unwrap().is_none());
        }
    }

    // 3. Wingmate has full cap and lands on grid while FC stops short -> BOTH "dungeon" and "bookmark" materialize.
    for (loc_type, loc_num, ag_id, enc_mid_opt, ast_opt) in [
        ("dungeon", i64::from(mid_enc), ag_enc, Some(mid_enc), None),
        ("dungeon", i64::from(mid_mine), ag_mine, None, Some(ast_id)),
        ("bookmark", bm_enc2_id, ag_enc2, Some(mid_enc2), None),
        ("bookmark", bm_mine2_id, ag_mine2, None, Some(ast2_id)),
    ] {
        for (sid, offset, cap) in [
            (ship_fc, glam::DVec3::ZERO, 10.0),
            (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0), 250.0),
        ] {
            let _ = sys_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
            let _ = sys_handle.set_ball_position(sid, start_pos + offset).await;
            sys_handle.try_update_combat_state(sid, move |cs| {
                cs.capacitor = cap;
                cs.max_capacitor = 250.0;
            });
        }
        let ok = handle(
            &ctx,
            &mut sess,
            "agentMgr",
            "WarpToLocation",
            &[
                PyRep::String(loc_type.into()),
                PyRep::Integer(loc_num),
                PyRep::Real(0.0),
                PyRep::Bool(true),
                PyRep::Integer(ag_id),
            ],
            &kw,
        )
        .await
        .unwrap()
        .expect("partial fleet arrival succeeds");
        assert_eq!(ok, PyRep::Bool(true));
        if let Some(m_check) = enc_mid_opt {
            ctx.db.with_snapshot(|snap| {
                assert_eq!(
                    mission_fixture::get(snap, char_fc, m_check).unwrap().spawned_npc_ball_ids.len(),
                    2,
                    "fleet {loc_type} warp with wingmate landing must spawn NPCs"
                );
            });
        }
        if let Some(aid_check) = ast_opt {
            assert!(
                sys_handle.get_ball_snapshot(aid_check).await.unwrap().is_some(),
                "fleet {loc_type} warp with wingmate landing must spawn asteroid"
            );
        }
    }
}


#[tokio::test]
async fn cmd_warp_to_stuff_fleet_bookmark_materializes_pockets() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let kw = HashMap::new();
    let mut all_agents: Vec<i64> = ctx.sde.agents.keys().copied().collect();
    all_agents.sort_unstable();
    assert!(all_agents.len() >= 5);
    let ag_fleet_enc = all_agents[2];
    let ag_fleet_mine = all_agents[3];
    let ag_fleet_direct = all_agents[4];
    let solo_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = &solo_handle;
    // Part 2: beyonce.CmdWarpToStuff("bookmark", bm_id, {"fleet": True}) + direct handle_fleet_warp([bm_id])
    // materialize encounter NPCs and mining asteroids via landingPositions while staying bubble-safe & idempotent.
    let char_fc = 959_801_i64;
    let char_wing = 959_802_i64;
    let ship_fc = 959_811_i64;
    let ship_wing = 959_812_i64;
    let fleet_id = 959_820_i64;
    let bm_f_enc = 959_830_i64;
    let mid_f_enc = 98_422_u32;
    let bm_f_mine = 959_831_i64;
    let ast_f_mine = 959_832_i64;
    let mid_f_mine = 98_423_u32;
    let bm_f_direct = 959_833_i64;
    let ast_f_direct = 959_834_i64;
    let mid_f_direct = 98_424_u32;
    let pos_f_enc = glam::DVec3::new(7.0e12, 0.0, 0.0);
    let pos_f_mine = glam::DVec3::new(7.5e12, 0.0, 0.0);
    let pos_f_direct = glam::DVec3::new(8.0e12, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        let template_acc = snap.accounts.values().next().unwrap().clone();
        let template_ch = snap.characters.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
            let uid = 959_850 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("fleet_cmd_warp_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = template_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        snap.bookmarks.insert(
            bm_f_enc,
            eve_db::BookmarkRecord {
                bookmark_id: bm_f_enc,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "OWN R3 Fleet Enc".into(),
                x: pos_f_enc.x,
                y: pos_f_enc.y,
                z: pos_f_enc.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_fc, mid_f_enc, ag_fleet_enc, sys_id)
                .bookmark_id(Some(bm_f_enc))
                .site_origin_m(Some([pos_f_enc.x as i64, 0, 0]))
                .npcs_remaining(2)
                .initial_wave_count(Some(2))
                .initial_wave_types(Some(vec![34_155])),
        );
        for (bid, aid, mid_m, ag_id, origin) in [
            (bm_f_mine, ast_f_mine, mid_f_mine, ag_fleet_mine, pos_f_mine),
            (bm_f_direct, ast_f_direct, mid_f_direct, ag_fleet_direct, pos_f_direct),
        ] {
            snap.bookmarks.insert(
                bid,
                eve_db::BookmarkRecord {
                    bookmark_id: bid,
                    owner_id: char_fc,
                    solar_system_id: sys_id,
                    label: format!("OWN R3 Fleet Mine {mid_m}"),
                    x: origin.x,
                    y: origin.y,
                    z: origin.z,
                    item_id: None,
                    memo: "Mission Pocket".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
            snap.asteroids.insert(
                aid,
                eve_db::AsteroidRecord {
                    asteroid_id: aid,
                    solar_system_id: sys_id,
                    belt_id: 0,
                    type_id: 1230,
                    quantity: 5_000,
                    initial_quantity: 5_000,
                    position: (origin.x + 8_000.0, origin.y, origin.z),
                    radius: 50.0,
                },
            );
            mission_fixture::insert(
                snap,
                MissionFixture::accepted(char_fc, mid_m, ag_id, sys_id)
                    .bookmark_id(Some(bid))
                    .site_origin_m(Some([origin.x as i64, 0, 0]))
                    .asteroid_entity_id(Some(aid))
                    .required_delivery_type_id(Some(1230))
                    .required_delivery_qty(100),
            );
            snap.missions
                .update_by_character_template(char_fc, mid_m, |m| {
                    m.kind = eve_db::MissionKind::Mining;
                })
                .unwrap();
        }
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing,
            eve_db::FleetMemberRecord {
                character_id: char_wing,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing],
                member_details,
                ..Default::default()
            },
        );
    });

    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ] {
        let mut cs = ctx.build_type_combat_state(587);
        cs.capacitor = 250.0;
        cs.max_capacitor = 250.0;
        solo_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 350.0,
                    inertia: 2.0,
                    mass: 1_067_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
    }
    let now = ctx.now_unix();
    for (idx, cid) in [char_fc, char_wing].into_iter().enumerate() {
        ctx.db
            .acquire_online_lock(959_850 + idx as u64, 959_870 + idx as u64, Some(cid), true, now)
            .expect("online lock");
    }

    let mut f_sess = docked_session(char_fc, sys_id, None);
    f_sess.user_id = Some(959_850);
    f_sess.session_id = 959_870;
    f_sess.ship_id = Some(ship_fc);
    f_sess.fleet_id = Some(fleet_id);
    let mut fleet_kw = HashMap::new();
    fleet_kw.insert("fleet".into(), PyRep::Bool(true));

    let fb_enc_id = 959_840_i64;
    let fb_mine_id = 959_841_i64;
    solo_handle
        .add_warp_bubble(fb_enc_id, pos_f_enc - glam::DVec3::new(500_000.0, 0.0, 0.0), 20_000.0)
        .await
        .unwrap();
    solo_handle
        .add_warp_bubble(fb_mine_id, pos_f_mine - glam::DVec3::new(500_000.0, 0.0, 0.0), 20_000.0)
        .await
        .unwrap();
    for (bid, is_enc) in [(bm_f_enc, true), (bm_f_mine, false)] {
        for (sid, offset) in [
            (ship_fc, glam::DVec3::ZERO),
            (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        ] {
            let _ = solo_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
            let _ = solo_handle.set_ball_position(sid, offset).await;
            solo_handle.try_update_combat_state(sid, |cs| {
                cs.capacitor = 250.0;
                cs.max_capacitor = 250.0;
            });
        }
        let _ = wire_rpc(&ctx, &mut f_sess, "beyonce", None, "CmdWarpToStuff", &[
                    PyRep::String("bookmark".into()),
                    PyRep::Integer(bid),
                    PyRep::Real(0.0),
                ], &fleet_kw)
            .await
            .expect("bubbled fleet CmdWarpToStuff succeeds");
        if is_enc {
            ctx.db.with_snapshot(|snap| {
                assert!(mission_fixture::get(snap, char_fc, mid_f_enc).unwrap().spawned_npc_ball_ids.is_empty());
            });
        } else {
            assert!(solo_handle.get_ball_snapshot(ast_f_mine).await.unwrap().is_none());
        }
    }

    assert!(solo_handle.remove_warp_bubble(fb_enc_id).await.unwrap());
    assert!(solo_handle.remove_warp_bubble(fb_mine_id).await.unwrap());
    let mut enc_first_bids = Vec::new();
    for (run_idx, (bid, is_enc)) in [
        (bm_f_enc, true),
        (bm_f_enc, true), // verify idempotence on repeat fleet bookmark warp
        (bm_f_mine, false),
    ]
    .into_iter()
    .enumerate()
    {
        for (sid, offset, cap) in [
            (ship_fc, glam::DVec3::ZERO, 10.0),
            (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0), 250.0),
        ] {
            let _ = solo_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
            let _ = solo_handle.set_ball_position(sid, offset).await;
            solo_handle.try_update_combat_state(sid, move |cs| {
                cs.capacitor = cap;
                cs.max_capacitor = 250.0;
            });
        }
        let _ = wire_rpc(&ctx, &mut f_sess, "beyonce", None, "CmdWarpToStuff", &[
                    PyRep::String("bookmark".into()),
                    PyRep::Integer(bid),
                    PyRep::Real(0.0),
                ], &fleet_kw)
            .await
            .expect("fleet CmdWarpToStuff(bookmark) succeeds");
        if is_enc {
            let bids = ctx.db.with_snapshot(|snap| {
                mission_fixture::get(snap, char_fc, mid_f_enc).unwrap().spawned_npc_ball_ids
            });
            assert_eq!(bids.len(), 2);
            if run_idx == 0 {
                enc_first_bids = bids;
            } else {
                assert_eq!(bids, enc_first_bids);
            }
        } else {
            assert!(solo_handle.get_ball_snapshot(ast_f_mine).await.unwrap().is_some());
        }
    }

    // Direct handle_fleet_warp([bm_f_direct]) path must also materialize mission pocket.
    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ] {
        let _ = solo_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
        let _ = solo_handle.set_ball_position(sid, offset).await;
        solo_handle.try_update_combat_state(sid, |cs| {
            cs.capacitor = 250.0;
            cs.max_capacitor = 250.0;
        });
    }
    let _ = wire_rpc(&ctx, &mut f_sess, "fleetMgr", None, "FleetWarp", &[PyRep::Integer(bm_f_direct)], &kw)
        .await
        .expect("direct fleetMgr.FleetWarp(bm) succeeds");
    assert!(solo_handle.get_ball_snapshot(ast_f_direct).await.unwrap().is_some());

}


#[tokio::test]
async fn zarzakh_mission_fleet_warp_rejected() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let agent_id = *ctx.sde.agents.keys().min().expect("SDE agent exists");
    let zz_sys = 30_100_000_u32;
    let zz_ship_id = 995_819_i64;
    let zz_bm = 995_821_i64;
    let zz_mid = 98_431_u32;
    let jita_zz_mid = 98_432_u32;
    let zz_fleet_id = 995_822_i64;
    let now = ctx.now_unix();
    let zz_handle = ctx.systems.get_or_spawn(zz_sys);
    zz_handle
        .spawn_ball_with_combat(
            Ball {
                id: zz_ship_id,
                type_id: 587,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_067_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            ctx.build_type_combat_state(587),
        )
        .await
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = zz_sys;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = zz_ship_id;
        }
        snap.items.insert(
            zz_ship_id,
            eve_db::InventoryItemRecord {
                item_id: zz_ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(zz_sys),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.bookmarks.insert(
            zz_bm,
            eve_db::BookmarkRecord {
                bookmark_id: zz_bm,
                owner_id: char_id,
                solar_system_id: zz_sys,
                label: "Zarzakh Mission BM".into(),
                x: 5.0e12,
                y: 0.0,
                z: 0.0,
                item_id: None,
                memo: "Zarzakh".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_id, zz_mid, agent_id, zz_sys).bookmark_id(Some(zz_bm)),
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_id, jita_zz_mid, agent_id, sys_id).bookmark_id(Some(zz_bm)),
        );
        let mut member_details = HashMap::new();
        member_details.insert(
            char_id,
            eve_db::FleetMemberRecord {
                character_id: char_id,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            zz_fleet_id,
            eve_db::FleetRecord {
                fleet_id: zz_fleet_id,
                boss_id: char_id,
                members: vec![char_id],
                member_details,
                ..Default::default()
            },
        );
    });
    ctx.db
        .acquire_online_lock(1, 995_820, Some(char_id), true, now)
        .expect("online lock");
    let mut zz_sess = docked_session(char_id, zz_sys, None);
    zz_sess.session_id = 995_820;
    zz_sess.ship_id = Some(zz_ship_id);
    zz_sess.fleet_id = Some(zz_fleet_id);
    let mut fleet_kw = HashMap::new();
    fleet_kw.insert("fleet".into(), PyRep::Bool(true));
    let zz_fleet_err = wire_rpc(&ctx, &mut zz_sess, "beyonce", None, "CmdWarpToStuff", &[PyRep::String("mission".into()), PyRep::Integer(i64::from(zz_mid))], &fleet_kw)
        .await
        .unwrap_err();
    assert_eq!(zz_fleet_err.code, "DunBlacklistCannotWarp");
}


#[tokio::test]
async fn agent_warp_to_location_fleet_bookmark_materializes_wingmate_pocket() {
    let ctx = test_ctx();
    let now = ctx.now_unix();
    let sys_id = 30_000_142_u32;
    let kw = HashMap::new();
    let mut agents: Vec<i64> = ctx.sde.agents.keys().copied().collect();
    agents.sort_unstable();
    assert!(agents.len() >= 2);

    let corp_id = 98_959_001_i64;
    let folder_id = 959_910_i64;
    let char_fc = 959_901_i64;
    let char_wing = 959_902_i64;
    let ship_fc = 959_911_i64;
    let ship_wing = 959_912_i64;
    let fleet_id = 959_920_i64;
    let bm_wing_enc = 959_930_i64;
    let bm_wing_mine = 959_931_i64;
    let ast_wing_id = 959_932_i64;
    let mid_wing_enc = 98_510_u32;
    let mid_wing_mine = 98_511_u32;
    let pos_wing_enc = glam::DVec3::new(9.5e12, 0.0, 0.0);
    let pos_wing_mine = glam::DVec3::new(9.8e12, 0.0, 0.0);

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        let template_acc = snap.accounts.values().next().unwrap().clone();
        let template_ch = snap.characters.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)].into_iter().enumerate() {
            let uid = 959_950 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("wing_bm_fleet_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = template_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.corporation_id = corp_id;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
            mission_fixture::clear_character(snap, cid);
        }
        snap.bookmark_folders.insert(
            folder_id,
            eve_db::BookmarkFolderRecord {
                folder_id,
                owner_id: char_wing,
                folder_name: "Wing Shared".into(),
                is_shared: true,
                corporation_id: Some(corp_id),
                ..Default::default()
            },
        );
        snap.bookmark_folder_acls.insert(folder_id, vec![char_fc, char_wing]);
        snap.bookmarks.insert(
            bm_wing_enc,
            eve_db::BookmarkRecord {
                bookmark_id: bm_wing_enc,
                owner_id: char_wing,
                solar_system_id: sys_id,
                label: "Wingmate Shared Encounter".into(),
                x: pos_wing_enc.x,
                y: pos_wing_enc.y,
                z: pos_wing_enc.z,
                item_id: None,
                memo: "Wing Enc".into(),
                folder_id: Some(folder_id),
                is_shared: true,
            },
        );
        snap.bookmarks.insert(
            bm_wing_mine,
            eve_db::BookmarkRecord {
                bookmark_id: bm_wing_mine,
                owner_id: char_wing,
                solar_system_id: sys_id,
                label: "Wingmate Shared Mining".into(),
                x: pos_wing_mine.x,
                y: pos_wing_mine.y,
                z: pos_wing_mine.z,
                item_id: None,
                memo: "Wing Mine".into(),
                folder_id: Some(folder_id),
                is_shared: true,
            },
        );
        snap.asteroids.insert(
            ast_wing_id,
            eve_db::AsteroidRecord {
                asteroid_id: ast_wing_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (pos_wing_mine.x + 8_000.0, pos_wing_mine.y, pos_wing_mine.z),
                radius: 50.0,
            },
        );
        // Only the wingmate holds missions; the FC holds zero missions.
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_wing, mid_wing_enc, agents[0], sys_id)
                .bookmark_id(Some(bm_wing_enc))
                .site_origin_m(Some([pos_wing_enc.x as i64, 0, 0]))
                .npcs_remaining(2)
                .initial_wave_count(Some(2))
                .initial_wave_types(Some(vec![34_155])),
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_wing, mid_wing_mine, agents[1], sys_id)
                .bookmark_id(Some(bm_wing_mine))
                .site_origin_m(Some([pos_wing_mine.x as i64, 0, 0]))
                .asteroid_entity_id(Some(ast_wing_id))
                .required_delivery_type_id(Some(1230))
                .required_delivery_qty(100),
        );
        snap.missions
            .update_by_character_template(char_wing, mid_wing_mine, |m| {
                m.kind = eve_db::MissionKind::Mining;
            })
            .unwrap();
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing,
            eve_db::FleetMemberRecord {
                character_id: char_wing,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing],
                member_details,
                ..Default::default()
            },
        );
    });

    for (idx, (cid, sid, offset)) in [
        (char_fc, ship_fc, glam::DVec3::ZERO),
        (char_wing, ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut cs = ctx.build_type_combat_state(587);
        cs.capacitor = 250.0;
        cs.max_capacitor = 250.0;
        sys_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 350.0,
                    inertia: 2.0,
                    mass: 1_067_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
        ctx.db
            .acquire_online_lock(959_950 + idx as u64, 959_970 + idx as u64, Some(cid), true, now)
            .expect("online lock");
    }

    let mut fc_sess = docked_session(char_fc, sys_id, None);
    fc_sess.user_id = Some(959_950);
    fc_sess.session_id = 959_970;
    fc_sess.corporation_id = Some(corp_id);
    fc_sess.ship_id = Some(ship_fc);
    fc_sess.fleet_id = Some(fleet_id);

    for (bm_id, is_enc) in [(bm_wing_enc, true), (bm_wing_mine, false)] {
        for (sid, offset) in [
            (ship_fc, glam::DVec3::ZERO),
            (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
        ] {
            let _ = sys_handle.set_movement_mode(sid, eve_destiny::MovementMode::Stop).await;
            let _ = sys_handle.set_ball_position(sid, offset).await;
            sys_handle.try_update_combat_state(sid, |cs| {
                cs.capacitor = 250.0;
                cs.max_capacitor = 250.0;
            });
        }
        let res = wire_rpc(&ctx, &mut fc_sess, "agentMgr", None, "WarpToLocation", &[
                    PyRep::String("bookmark".into()),
                    PyRep::Integer(bm_id),
                    PyRep::Real(0.0),
                    PyRep::Bool(true),
                ], &kw)
            .await
            .expect("agentMgr.WarpToLocation fleet bookmark succeeds");
        assert_eq!(res, PyRep::Bool(true));
        if is_enc {
            let bids = ctx.db.with_snapshot(|snap| {
                mission_fixture::get(snap, char_wing, mid_wing_enc)
                    .unwrap()
                    .spawned_npc_ball_ids
            });
            assert_eq!(
                bids.len(),
                2,
                "agentMgr.WarpToLocation fleet bookmark must materialize wingmate's NPCs"
            );
            for &bid in &bids {
                let (_, b) = sys_handle.get_ball_snapshot(bid).await.unwrap().expect("wingmate NPC ball spawned");
                assert!((b.position.distance(pos_wing_enc) - 4_500.0).abs() < 1.0);
            }
        } else {
            assert!(
                sys_handle.get_ball_snapshot(ast_wing_id).await.unwrap().is_some(),
                "agentMgr.WarpToLocation fleet bookmark must materialize wingmate's mining asteroid"
            );
        }
    }
}


#[allow(dead_code)]
struct SharedMissionBookmarkFixture {
    ctx: ServerContext,
    sys_id: u32,
    pilot_a: i64,
    pilot_b: i64,
    ship_a: i64,
    ship_b: i64,
    bm_enc: i64,
    bm_mine: i64,
    ast_id: i64,
    mid_enc: u32,
    mid_mine: u32,
    pos_enc: glam::DVec3,
    pos_mine: glam::DVec3,
    fleet_id: i64,
    sess_a: SessionState,
}

async fn setup_shared_mission_bookmark_fixture(
    takes_fleet_warp_b: bool,
    dock_b: bool,
) -> SharedMissionBookmarkFixture {
    let ctx = test_ctx();
    let now = ctx.now_unix();
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let mut agents: Vec<i64> = ctx.sde.agents.keys().copied().collect();
    agents.sort_unstable();
    let (corp_id, folder_id) = (98_960_001_i64, 960_010_i64);
    let (pilot_a, pilot_b) = (960_001_i64, 960_002_i64);
    let (ship_a, ship_b) = (960_011_i64, 960_012_i64);
    let (fleet_id, bm_enc, bm_mine, ast_id) = (960_020_i64, 960_030_i64, 960_031_i64, 960_032_i64);
    let (mid_enc, mid_mine) = (98_520_u32, 98_521_u32);
    let pos_enc = glam::DVec3::new(9.6e12, 0.0, 0.0);
    let pos_mine = glam::DVec3::new(9.9e12, 0.0, 0.0);
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        let tpl_acc = snap.accounts.values().next().unwrap().clone();
        let tpl_ch = snap.characters.values().next().unwrap().clone();
        for (idx, (cid, sid, docked)) in
            [(pilot_a, ship_a, false), (pilot_b, ship_b, dock_b)].into_iter().enumerate()
        {
            let uid = 960_050 + idx as u64;
            let mut acc = tpl_acc.clone();
            acc.user_id = uid;
            acc.username = format!("shared_bm_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: if docked { station_id } else { i64::from(sys_id) },
                    flag: if docked { eve_db::InventoryFlag::Hangar } else { eve_db::InventoryFlag::None },
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = tpl_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.corporation_id = corp_id;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = docked.then_some(station_id);
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
            mission_fixture::clear_character(snap, cid);
        }
        snap.bookmark_folders.insert(
            folder_id,
            eve_db::BookmarkFolderRecord {
                folder_id,
                owner_id: pilot_b,
                folder_name: "ACL Shared".into(),
                is_shared: true,
                corporation_id: Some(corp_id),
                ..Default::default()
            },
        );
        snap.bookmark_folder_acls.insert(folder_id, vec![pilot_a, pilot_b]);
        for (bid, label, pos) in [(bm_enc, "Shared Enc", pos_enc), (bm_mine, "Shared Mine", pos_mine)] {
            snap.bookmarks.insert(
                bid,
                eve_db::BookmarkRecord {
                    bookmark_id: bid,
                    owner_id: pilot_b,
                    solar_system_id: sys_id,
                    label: label.into(),
                    x: pos.x,
                    y: pos.y,
                    z: pos.z,
                    item_id: None,
                    memo: label.into(),
                    folder_id: Some(folder_id),
                    is_shared: true,
                },
            );
        }
        snap.asteroids.insert(
            ast_id,
            eve_db::AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: 1230,
                quantity: 5_000,
                initial_quantity: 5_000,
                position: (pos_mine.x + 8_000.0, pos_mine.y, pos_mine.z),
                radius: 50.0,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(pilot_b, mid_enc, agents[0], sys_id)
                .bookmark_id(Some(bm_enc))
                .site_origin_m(Some([pos_enc.x as i64, 0, 0]))
                .npcs_remaining(2)
                .initial_wave_count(Some(2))
                .initial_wave_types(Some(vec![34_155])),
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(pilot_b, mid_mine, agents[1], sys_id)
                .bookmark_id(Some(bm_mine))
                .site_origin_m(Some([pos_mine.x as i64, 0, 0]))
                .asteroid_entity_id(Some(ast_id))
                .required_delivery_type_id(Some(1230))
                .required_delivery_qty(100),
        );
        snap.missions
            .update_by_character_template(pilot_b, mid_mine, |m| m.kind = eve_db::MissionKind::Mining)
            .unwrap();
        let mut member_details = HashMap::new();
        member_details.insert(pilot_a, eve_db::FleetMemberRecord { character_id: pilot_a, role: eve_db::FleetRole::FleetCommander, takes_fleet_warp: true, ..Default::default() });
        member_details.insert(pilot_b, eve_db::FleetMemberRecord { character_id: pilot_b, role: eve_db::FleetRole::SquadMember, takes_fleet_warp: takes_fleet_warp_b, ..Default::default() });
        snap.fleets.insert(fleet_id, eve_db::FleetRecord { fleet_id, boss_id: pilot_a, members: vec![pilot_a, pilot_b], member_details, ..Default::default() });
    });
    for (idx, (cid, sid, spawn_ball)) in
        [(pilot_a, ship_a, true), (pilot_b, ship_b, !dock_b)].into_iter().enumerate()
    {
        if spawn_ball {
            let mut cs = ctx.build_type_combat_state(587);
            cs.capacitor = 250.0;
            cs.max_capacitor = 250.0;
            sys_handle
                .spawn_ball_with_combat(
                    eve_destiny::Ball { id: sid, type_id: 587, position: glam::DVec3::new((idx as f64) * 1_000.0, 0.0, 0.0), velocity: glam::DVec3::ZERO, max_velocity: 350.0, inertia: 2.0, mass: 1_067_000.0, radius: 40.0, speed_fraction: 0.0, mode: eve_destiny::MovementMode::Stop },
                    cs,
                )
                .await
                .unwrap();
        }
        ctx.db.acquire_online_lock(960_050 + idx as u64, 960_070 + idx as u64, Some(cid), true, now).unwrap();
    }
    let mut sess_a = docked_session(pilot_a, sys_id, None);
    sess_a.user_id = Some(960_050);
    sess_a.session_id = 960_070;
    sess_a.corporation_id = Some(corp_id);
    sess_a.ship_id = Some(ship_a);
    sess_a.fleet_id = Some(fleet_id);
    SharedMissionBookmarkFixture { ctx, sys_id, pilot_a, pilot_b, ship_a, ship_b, bm_enc, bm_mine, ast_id, mid_enc, mid_mine, pos_enc, pos_mine, fleet_id, sess_a }
}


#[tokio::test]
async fn solo_copied_bookmark_warp_materializes_source_mission_pocket() {
    let mut f = setup_shared_mission_bookmark_fixture(true, false).await;
    let kw = HashMap::new();
    let h = f.ctx.systems.get_or_spawn(f.sys_id);
    let copied = wire_rpc(&f.ctx, &mut f.sess_a, "bookmark", None, "CopyBookmarksToFolderAndSubfolder", &[PyRep::List(vec![PyRep::Integer(f.bm_enc)]), PyRep::None], &kw).await.expect("copy shared bookmark");
    let bm_copy = match copied { PyRep::KeyVal(kv) => kv.get("bookmarkIDs").and_then(|v| match v { PyRep::List(l) => l.first().and_then(PyRep::as_i64), _ => None }).unwrap(), _ => panic!("expected KeyVal") };
    f.ctx.db.with_snapshot(|s| assert_eq!(s.bookmarks.get(&bm_copy).unwrap().owner_id, f.pilot_a));
    assert_ne!(bm_copy, f.bm_enc);
    let _ = wire_rpc(&f.ctx, &mut f.sess_a, "beyonce", None, "CmdWarpToStuff", &[PyRep::String("bookmark".into()), PyRep::Integer(bm_copy)], &kw).await.expect("solo warp to copied bookmark");
    let bids = f.ctx.db.with_snapshot(|s| mission_fixture::get(s, f.pilot_b, f.mid_enc).unwrap().spawned_npc_ball_ids);
    assert_eq!(bids.len(), 2);
    assert!(h.get_ball_snapshot(bids[0]).await.unwrap().unwrap().1.position.distance(f.pos_enc) <= 5_000.0);
}


#[tokio::test]
async fn fleet_bookmark_warp_owner_exempt_or_docked_still_materializes_pocket() {
    let mut f = setup_shared_mission_bookmark_fixture(false, false).await;
    let kw = HashMap::new();
    let h = f.ctx.systems.get_or_spawn(f.sys_id);
    wire_rpc(&f.ctx, &mut f.sess_a, "fleetMgr", None, "FleetWarp", &[PyRep::Integer(f.bm_enc), PyRep::Real(0.0)], &kw).await.expect("FleetWarp with takes_fleet_warp=false owner");
    let bids = f.ctx.db.with_snapshot(|s| mission_fixture::get(s, f.pilot_b, f.mid_enc).unwrap().spawned_npc_ball_ids);
    assert_eq!(bids.len(), 2);
    assert!(h.get_ball_snapshot(bids[0]).await.unwrap().is_some());
    let _ = f.ship_b;

    let mut f_docked = setup_shared_mission_bookmark_fixture(true, true).await;
    let mut fleet_kw = HashMap::new();
    fleet_kw.insert("fleet".into(), PyRep::Bool(true));
    let _ = wire_rpc(&f_docked.ctx, &mut f_docked.sess_a, "beyonce", None, "CmdWarpToStuff", &[PyRep::String("bookmark".into()), PyRep::Integer(f_docked.bm_mine)], &fleet_kw).await.expect("fleet CmdWarpToStuff with docked owner");
    assert!(f_docked.ctx.systems.get_or_spawn(f_docked.sys_id).get_ball_snapshot(f_docked.ast_id).await.unwrap().is_some());
    assert_eq!(f_docked.fleet_id, 960_020);
}


#[tokio::test]
async fn agent_fleet_warp_dispatches_via_fleet_mgr_propagating_errors_zero_warp_and_success() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_fc = 91_050_201_i64;
    let char_wing = 91_050_202_i64;
    let ship_fc = 962_100_001_i64;
    let ship_wing = 962_100_002_i64;
    let fleet_id = 788_950_i64;
    let mission_id = 96_201_u32;
    let bm_id = 962_200_001_i64;
    let kw = HashMap::new();

    let agent_id = ctx
        .sde
        .agents
        .values()
        .find(|a| a.solar_system_id == Some(sys_id))
        .expect("Jita must have an SDE agent")
        .agent_id;
    let start_pos = glam::DVec3::new(1_000_000.0, 0.0, 0.0);
    let pocket_pos = glam::DVec3::new(10_000_000.0, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_fc);
        let template_ch = snap.characters.values().next().unwrap().clone();
        let template_acc = snap.accounts.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)]
            .into_iter()
            .enumerate()
        {
            let uid = 962_001 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("agent_fleet_rpc_disp_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                eve_db::InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = template_ch.clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        snap.bookmarks.insert(
            bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Fleet Dispatch Pocket".into(),
                x: pocket_pos.x,
                y: pocket_pos.y,
                z: pocket_pos.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_fc, mission_id, agent_id, sys_id)
                .current_room_id(1)
                .bookmark_id(Some(bm_id)),
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (sid, offset) in [
        (ship_fc, glam::DVec3::ZERO),
        (ship_wing, glam::DVec3::new(1_000.0, 0.0, 0.0)),
    ] {
        let mut cs = ctx.build_type_combat_state(587);
        cs.capacitor = 0.0;
        cs.max_capacitor = 250.0;
        cs.undock_invulnerable_remaining_ticks = 60;
        sys_handle
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: sid,
                    type_id: 587,
                    position: start_pos + offset,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
    }

    let now = ctx.now_unix();
    for (idx, cid) in [char_fc, char_wing].into_iter().enumerate() {
        ctx.db
            .acquire_online_lock(962_001 + idx as u64, 962_500 + idx as u64, Some(cid), true, now)
            .expect("online lock");
    }

    let mut sess = SessionState::new(962_500);
    sess.user_id = Some(962_001);
    sess.character_id = Some(char_fc);
    sess.corporation_id = Some(1_000_009);
    sess.solar_system_id = Some(sys_id);
    sess.station_id = None;
    sess.ship_id = Some(ship_fc);
    sess.fleet_id = None;
    let warp_args = [
        PyRep::String("dungeon".into()),
        PyRep::Integer(0),
        PyRep::Real(0.0),
        PyRep::Bool(true),
        PyRep::Integer(agent_id),
    ];

    // 1. Not in fleet -> propagates `NotInFleet` from `fleetMgr.FleetWarp`.
    let err_no_fleet = wire_rpc(&ctx, &mut sess, "agentMgr", None, "WarpToLocation", &warp_args, &kw)
        .await
        .expect_err("caller outside fleet must get NotInFleet");
    assert_eq!(err_no_fleet.code, "NotInFleet");

    // 2. SquadMember (non-boss) -> propagates `FleetPermissionDenied` from `fleetMgr.FleetWarp`.
    ctx.db.with_mut_snapshot(|snap| {
        let mut member_details = HashMap::new();
        member_details.insert(
            char_wing,
            eve_db::FleetMemberRecord {
                character_id: char_wing,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_fc,
            eve_db::FleetMemberRecord {
                character_id: char_fc,
                role: eve_db::FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_wing,
                members: vec![char_wing, char_fc],
                member_details,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_fc) {
            ch.fleet_id = Some(fleet_id);
        }
        if let Some(ch) = snap.characters.get_mut(&char_wing) {
            ch.fleet_id = Some(fleet_id);
        }
    });
    sess.fleet_id = Some(fleet_id);
    let err_denied = wire_rpc(&ctx, &mut sess, "agentMgr", None, "WarpToLocation", &warp_args, &kw)
        .await
        .expect_err("SquadMember caller must get FleetPermissionDenied");
    assert_eq!(err_denied.code, "FleetPermissionDenied");

    // 3. Promote caller to FleetCommander with 0 GJ cap on both ships -> `Ok(PyRep::Bool(false))`.
    ctx.db.with_mut_snapshot(|snap| {
        let f = snap.fleets.get_mut(&fleet_id).unwrap();
        f.boss_id = char_fc;
        f.member_details.get_mut(&char_fc).unwrap().role = eve_db::FleetRole::FleetCommander;
        f.member_details.get_mut(&char_wing).unwrap().role = eve_db::FleetRole::SquadMember;
    });
    let res_zero = wire_rpc(&ctx, &mut sess, "agentMgr", None, "WarpToLocation", &warp_args, &kw)
        .await
        .expect("zero-warped fleet warp succeeds with Bool(false)");
    assert_eq!(res_zero, PyRep::Bool(false));

    // 4. Restore capacitor -> `Ok(PyRep::Bool(true))`, both ships warp, and `OnInvulnCancelled`
    //    is delivered strictly once on `sess.notifications` (no nested dispatch duplication).
    sys_handle.set_capacitor(ship_fc, 250.0).await.unwrap();
    sys_handle.set_capacitor(ship_wing, 250.0).await.unwrap();
    sess.notifications.clear();
    let _ = ctx.drain_notifications_for_char(char_fc);

    let res_ok = wire_rpc(&ctx, &mut sess, "agentMgr", None, "WarpToLocation", &warp_args, &kw)
        .await
        .expect("fleet commander agent warp succeeds");
    assert_eq!(res_ok, PyRep::Bool(true));

    let (_, fc_ball) = sys_handle.get_ball_snapshot(ship_fc).await.unwrap().unwrap();
    let (_, wing_ball) = sys_handle.get_ball_snapshot(ship_wing).await.unwrap().unwrap();
    assert!(matches!(fc_ball.mode, eve_destiny::MovementMode::Warp { .. }));
    assert!(matches!(wing_ball.mode, eve_destiny::MovementMode::Warp { .. }));
    let invuln_notifs = sess
        .notifications
        .iter()
        .filter(|(ev, _)| ev == "OnInvulnCancelled")
        .count();
    assert_eq!(
        invuln_notifs, 1,
        "nested fleetMgr.FleetWarp dispatch must not duplicate session notifications"
    );
    let wing_invuln_notifs = ctx
        .drain_notifications_for_char(char_wing)
        .into_iter()
        .filter(|n| n.event == "OnInvulnCancelled")
        .count();
    assert_eq!(wing_invuln_notifs, 1);
}


struct AgentFleetWarpFixture {
    ctx: ServerContext,
    sys_handle: SystemHandle,
    agent_id: i64,
    char_fc: i64,
    ship_fc: i64,
    char_wing: i64,
    ship_wing: i64,
    sess: SessionState,
}

async fn setup_agent_fleet_warp_fixture(seed_base: i64) -> AgentFleetWarpFixture {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_fc = seed_base;
    let char_wing = seed_base + 1;
    let ship_fc = seed_base * 10 + 1;
    let ship_wing = seed_base * 10 + 2;
    let fleet_id = seed_base * 100 + 7;
    let mission_id = (seed_base % 100_000) as u32 + 90_000;
    let bm_id = seed_base * 100 + 99;

    let agent_id = ctx
        .sde
        .agents
        .values()
        .find(|a| a.solar_system_id == Some(sys_id))
        .expect("Jita must have an SDE agent")
        .agent_id;
    let start_pos = DVec3::new(1_000_000.0, 0.0, 0.0);
    let pocket_pos = DVec3::new(10_000_000.0, 0.0, 0.0);

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_fc);
        let template_ch = snap.characters.values().next().unwrap().clone();
        let template_acc = snap.accounts.values().next().unwrap().clone();
        for (idx, (cid, sid)) in [(char_fc, ship_fc), (char_wing, ship_wing)]
            .into_iter()
            .enumerate()
        {
            let uid = seed_base as u64 + 500 + idx as u64;
            let mut acc = template_acc.clone();
            acc.user_id = uid;
            acc.username = format!("agent_warp_1493_{seed_base}_{idx}");
            snap.accounts.insert(acc.username.clone(), acc);
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            let mut ch = snap
                .characters
                .get(&cid)
                .cloned()
                .unwrap_or_else(|| template_ch.clone());
            ch.character_id = cid;
            ch.user_id = uid;
            ch.active_ship_id = sid;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            snap.characters.insert(cid, ch);
        }
        snap.bookmarks.insert(
            bm_id,
            BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_fc,
                solar_system_id: sys_id,
                label: "Mission Site".into(),
                x: pocket_pos.x,
                y: pocket_pos.y,
                z: pocket_pos.z,
                item_id: None,
                memo: "Mission Pocket".into(),
                folder_id: None,
                is_shared: false,
            },
        );
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_fc, mission_id, agent_id, sys_id)
                .current_room_id(1)
                .bookmark_id(Some(bm_id)),
        );
        let mut member_details = HashMap::new();
        member_details.insert(
            char_fc,
            FleetMemberRecord {
                character_id: char_fc,
                role: FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            char_wing,
            FleetMemberRecord {
                character_id: char_wing,
                role: FleetRole::SquadMember,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            FleetRecord {
                fleet_id,
                boss_id: char_fc,
                members: vec![char_fc, char_wing],
                member_details,
                ..Default::default()
            },
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for (sid, offset) in [(ship_fc, DVec3::ZERO), (ship_wing, DVec3::new(1_000.0, 0.0, 0.0))] {
        let mut cs = CombatState::default();
        cs.capacitor = 250.0;
        cs.max_capacitor = 250.0;
        sys_handle
            .spawn_ball_with_combat(
                Ball {
                    id: sid,
                    type_id: 587,
                    position: start_pos + offset,
                    velocity: DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                cs,
            )
            .await
            .unwrap();
    }

    let mut sess = SessionState::new(0);
    sess.user_id = Some(seed_base as u64 + 500);
    sess.character_id = Some(char_fc);
    sess.corporation_id = Some(1_000_009);
    sess.solar_system_id = Some(sys_id);
    sess.station_id = None;
    sess.ship_id = Some(ship_fc);
    sess.fleet_id = Some(fleet_id);

    AgentFleetWarpFixture {
        ctx,
        sys_handle,
        agent_id,
        char_fc,
        ship_fc,
        char_wing,
        ship_wing,
        sess,
    }
}


async fn call_agent_fleet_warp(fx: &mut AgentFleetWarpFixture) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let kw = HashMap::new();
    handle(
        &fx.ctx,
        &mut fx.sess,
        "agentMgr",
        "WarpToLocation",
        &[
            PyRep::String("dungeon".into()),
            PyRep::Integer(0),
            PyRep::Real(0.0),
            PyRep::Bool(true),
            PyRep::Integer(fx.agent_id),
        ],
        &kw,
    )
    .await
    .unwrap()
}


#[tokio::test]
async fn agent_fleet_warp_rejects_docked_cloaked_scrambled_and_too_close_members() {
    // 1. Docked caller -> ShipDocked; docked wingmate is skipped cleanly while FC warps.
    {
        let mut fx = setup_agent_fleet_warp_fixture(91_001_100).await;
        fx.sess.station_id = Some(60_003_760);
        assert_eq!(call_agent_fleet_warp(&mut fx).await.unwrap_err().code, "ShipDocked");
        fx.sess.station_id = None;

        fx.ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&fx.char_wing).unwrap().station_id = Some(60_003_760);
        });
        assert_eq!(call_agent_fleet_warp(&mut fx).await.unwrap(), PyRep::Bool(true));
        let (_, fc_b) = fx.sys_handle.get_ball_snapshot(fx.ship_fc).await.unwrap().unwrap();
        let (_, wing_b) = fx.sys_handle.get_ball_snapshot(fx.ship_wing).await.unwrap().unwrap();
        assert!(matches!(fc_b.mode, MovementMode::Warp { .. }));
        assert!(matches!(wing_b.mode, MovementMode::Stop));
    }

    // 2. Non-covert cloaked wingmate (both CombatState and DB module) skipped cleanly while FC warps.
    {
        let mut fx = setup_agent_fleet_warp_fixture(91_001_200).await;
        fx.sys_handle
            .modify_combat_state(fx.ship_wing, |cs| {
                cs.is_cloaked = true;
                cs.is_covert_cloak = false;
            })
            .await
            .unwrap();
        assert_eq!(call_agent_fleet_warp(&mut fx).await.unwrap(), PyRep::Bool(true));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_fc).await.unwrap().unwrap().1.mode,
            MovementMode::Warp { .. }
        ));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_wing).await.unwrap().unwrap().1.mode,
            MovementMode::Stop
        ));
        assert!(fx.sys_handle.get_combat_state(fx.ship_wing).await.unwrap().unwrap().is_cloaked);
    }

    // 3. Active DB non-covert cloak module on FC + scrambled wingmate -> 0 warped -> Bool(false).
    {
        let mut fx = setup_agent_fleet_warp_fixture(91_001_300).await;
        let cloak_id = 91_880_001_i64;
        fx.ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                cloak_id,
                InventoryItemRecord {
                    item_id: cloak_id,
                    type_id: 11370,
                    owner_id: fx.char_fc,
                    location_id: fx.ship_fc,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.module_active_states.insert(cloak_id);
        });
        fx.sys_handle.set_warp_scramble_strength(fx.ship_wing, 1).await.unwrap();

        assert_eq!(call_agent_fleet_warp(&mut fx).await.unwrap(), PyRep::Bool(false));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_fc).await.unwrap().unwrap().1.mode,
            MovementMode::Stop
        ));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_wing).await.unwrap().unwrap().1.mode,
            MovementMode::Stop
        ));
    }

    // 4. Too-close wingmate (< 150 km from pocket, while within 8,000 km grid of FC) skipped cleanly while FC warps.
    {
        let mut fx = setup_agent_fleet_warp_fixture(91_001_400).await;
        fx.sys_handle
            .set_ball_position(fx.ship_fc, DVec3::new(9_500_000.0, 0.0, 0.0))
            .await;
        fx.sys_handle
            .set_ball_position(fx.ship_wing, DVec3::new(9_900_000.0, 0.0, 0.0))
            .await;
        assert_eq!(call_agent_fleet_warp(&mut fx).await.unwrap(), PyRep::Bool(true));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_fc).await.unwrap().unwrap().1.mode,
            MovementMode::Warp { .. }
        ));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_wing).await.unwrap().unwrap().1.mode,
            MovementMode::Stop
        ));
    }

    // 5. All members inside origin warp bubble (blocked in `validate_ship_movement`) -> 0 warped -> Bool(false).
    {
        let mut fx = setup_agent_fleet_warp_fixture(91_001_500).await;
        fx.sys_handle
            .add_warp_bubble(91_770_001, DVec3::new(1_000_500.0, 0.0, 0.0), 20_000.0)
            .await
            .unwrap();
        assert_eq!(call_agent_fleet_warp(&mut fx).await.unwrap(), PyRep::Bool(false));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_fc).await.unwrap().unwrap().1.mode,
            MovementMode::Stop
        ));
        assert!(matches!(
            fx.sys_handle.get_ball_snapshot(fx.ship_wing).await.unwrap().unwrap().1.mode,
            MovementMode::Stop
        ));
    }
}


#[tokio::test]
async fn fleet_warp_skips_caller_and_tourney_restrictions_preserve_invuln_and_safelogoff_gh_1351() {
    let ctx = test_ctx();
    let fc_char_id = 90_000_001_i64;
    let fc_ship_id = 100_000_001_i64;
    let mate_char_id = 90_000_002_i64;
    let mate_ship_id = 100_000_002_i64;
    let fleet_id = 700_001_i64;
    let sys_id = 30_000_142_u32;
    spawn_ship_in_space(&ctx, fc_char_id, fc_ship_id, 587, sys_id, DVec3::ZERO);
    spawn_ship_in_space(
        &ctx,
        mate_char_id,
        mate_ship_id,
        588,
        sys_id,
        DVec3::new(15_000.0, 0.0, 0.0),
    );
    ctx.db.with_mut_snapshot(|snap| {
        let mut member_details = HashMap::new();
        member_details.insert(
            fc_char_id,
            eve_db::FleetMemberRecord {
                character_id: fc_char_id,
                role: eve_db::FleetRole::FleetCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        member_details.insert(
            mate_char_id,
            eve_db::FleetMemberRecord {
                character_id: mate_char_id,
                role: eve_db::FleetRole::WingCommander,
                takes_fleet_warp: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: fc_char_id,
                members: vec![fc_char_id, mate_char_id],
                member_details,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&fc_char_id) {
            ch.fleet_id = Some(fleet_id);
        }
        if let Some(ch) = snap.characters.get_mut(&mate_char_id) {
            ch.fleet_id = Some(fleet_id);
        }
    });
    let mut fc_sess = SessionState::new(1);
    fc_sess.character_id = Some(fc_char_id);
    fc_sess.corporation_id = Some(98_000_001);
    fc_sess.solar_system_id = Some(sys_id);
    fc_sess.ship_id = Some(fc_ship_id);
    fc_sess.fleet_id = Some(fleet_id);
    mark_char_online(&ctx, &mut fc_sess, fc_char_id);
    let beyonce_id = ctx
        .bind_object(&mut fc_sess, "beyonce", sys_id as i64)
        .expect("bind beyonce for FC");
    let st_id = ctx
        .sde
        .stations
        .iter()
        .find(|(_, st)| st.solar_system_id == sys_id && st.position.length() > 1_000_000.0)
        .map(|(&id, _)| id)
        .expect("distant station in Jita");

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let arm_fc_timers = || {
        let now = ctx.now_unix();
        sys_handle.try_update_combat_state(fc_ship_id, |cs| {
            cs.undock_invulnerable_remaining_ticks = 25;
        });
        eve_server::sp6_lifecycle::with_mut_sp6_state(&ctx.db, |st| {
            st.safe_logoffs.insert(
                fc_char_id,
                eve_db::SafeLogoffEntry {
                    char_id: fc_char_id,
                    ship_id: fc_ship_id,
                    solar_system_id: sys_id,
                    started_unix: now,
                    complete_at_unix: now + 30,
                    completed: false,
                },
            );
        });
    };
    arm_fc_timers();
    let _ = ctx.drain_notifications_for_char(fc_char_id);

    // 1. Scramble FC (`100_000_001`) while fleetmate (`100_000_002`) warps:
    //    `handle_fleet_warp` returns Ok(keyval) excluding `fc_char_id` from `warpedMemberIDs`,
    //    so FC must keep arrival/undock invuln and SafeLogoffEntry.
    sys_handle.try_update_combat_state(fc_ship_id, |cs| {
        cs.warp_scramble_strength = 1;
    });
    let mut fleet_kw = HashMap::new();
    fleet_kw.insert("fleet".to_string(), PyRep::Bool(true));
    let fw_res = wire_rpc(&ctx, &mut fc_sess, "beyonce", Some(beyonce_id), "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(st_id)], &fleet_kw)
        .await
        .expect("fleet warp skipping scrambled FC must still succeed for fleetmate");
    let warped_ids: Vec<i64> = fw_res
        .dict_get("warpedMemberIDs")
        .and_then(|v| match v {
            PyRep::List(items) => Some(items.iter().filter_map(PyRep::as_i64).collect()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        !warped_ids.contains(&fc_char_id),
        "scrambled FC must be excluded from warpedMemberIDs: {warped_ids:?}"
    );
    assert!(
        !warped_ids.is_empty(),
        "unscrambled fleetmate should still fleet-warp: {warped_ids:?}"
    );
    assert_eq!(
        sys_handle
            .get_combat_state(fc_ship_id)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        25,
        "FC excluded from warpedMemberIDs must keep arrival/undock invuln"
    );
    assert!(
        ctx.db
            .with_snapshot(|s| s.sp6_lifecycle.safe_logoffs.contains_key(&fc_char_id)),
        "FC excluded from warpedMemberIDs must keep active safe_logoff"
    );
    let skipped_notifs = ctx.drain_notifications_for_char(fc_char_id);
    assert!(
        !skipped_notifs
            .iter()
            .any(|n| n.event == "OnInvulnCancelled" || n.event == "OnSafeLogoffAborted"),
        "FC excluded from warpedMemberIDs must not receive cancellation notices: {skipped_notifs:?}"
    );

    // 2. Tourney `move_restrict` and `warp_restrict` reject both solo & fleet CmdWarpToStuff
    //    WITHOUT breaking FC arrival/undock invuln or safe_logoff.
    sys_handle.try_update_combat_state(fc_ship_id, |cs| {
        cs.warp_scramble_strength = 0;
    });
    ctx.db.with_mut_snapshot(|snap| {
        let mut tm = eve_db::TourneyMatch::new(9_101, 1, i64::from(sys_id), 100, 600, 120, 1);
        tm.state = eve_db::TourneyMatchState::InProgress;
        tm.move_restrict = true;
        tm.warp_restrict = false;
        tm.red_players.push(eve_db::TourneyPilot {
            character_id: fc_char_id,
            ship_type_id: 587,
            ship_id: fc_ship_id,
            points: 10,
        });
        snap.tourney_state.matches.insert(9_101, tm);
    });
    for (kw_ref, label) in [(&HashMap::new(), "solo"), (&fleet_kw, "fleet")] {
        let err = wire_rpc(&ctx, &mut fc_sess, "beyonce", Some(beyonce_id), "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(st_id)], kw_ref)
            .await
            .expect_err(&format!("{label} CmdWarpToStuff must reject MoveRestrictedInTourney"));
        assert_eq!(err.code, "MoveRestrictedInTourney");
        assert_eq!(
            sys_handle
                .get_combat_state(fc_ship_id)
                .await
                .unwrap()
                .unwrap()
                .undock_invulnerable_remaining_ticks,
            25
        );
        assert!(ctx
            .db
            .with_snapshot(|s| s.sp6_lifecycle.safe_logoffs.contains_key(&fc_char_id)));
    }
    ctx.db.with_mut_snapshot(|snap| {
        snap.tourney_state.matches.get_mut(&9_101).unwrap().warp_restrict = true;
    });
    let warp_err = wire_rpc(&ctx, &mut fc_sess, "beyonce", Some(beyonce_id), "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(st_id)], &fleet_kw)
        .await
        .expect_err("fleet CmdWarpToStuff must reject WarpRestrictedInTourney before handle_fleet_warp");
    assert_eq!(warp_err.code, "WarpRestrictedInTourney");
    assert_eq!(
        sys_handle
            .get_combat_state(fc_ship_id)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        25
    );
    assert!(ctx
        .db
        .with_snapshot(|s| s.sp6_lifecycle.safe_logoffs.contains_key(&fc_char_id)));

    // 3. Clear tourney match: fleet warp including `fc_char_id` clears both invuln and safe logoff.
    ctx.db.with_mut_snapshot(|snap| {
        snap.tourney_state.matches.remove(&9_101);
    });
    let fw_ok = wire_rpc(&ctx, &mut fc_sess, "beyonce", Some(beyonce_id), "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(st_id)], &fleet_kw)
        .await
        .expect("unrestricted fleet warp including FC must succeed");
    let warped_ok_ids: Vec<i64> = fw_ok
        .dict_get("warpedMemberIDs")
        .and_then(|v| match v {
            PyRep::List(items) => Some(items.iter().filter_map(PyRep::as_i64).collect()),
            _ => None,
        })
        .unwrap_or_default();
    assert!(
        warped_ok_ids.contains(&fc_char_id),
        "unscrambled FC must appear in warpedMemberIDs: {warped_ok_ids:?}"
    );
    assert_eq!(
        sys_handle
            .get_combat_state(fc_ship_id)
            .await
            .unwrap()
            .unwrap()
            .undock_invulnerable_remaining_ticks,
        0,
        "fleet warp including FC must break arrival/undock invuln"
    );
    assert!(
        !ctx.db
            .with_snapshot(|s| s.sp6_lifecycle.safe_logoffs.contains_key(&fc_char_id)),
        "fleet warp including FC must abort active safe_logoff"
    );
    let fw_notifs = ctx.drain_notifications_for_char(fc_char_id);
    assert!(
        fw_notifs.iter().any(|n| n.event == "OnInvulnCancelled"),
        "fleet warp including FC must emit OnInvulnCancelled: {fw_notifs:?}"
    );
    assert!(
        fw_notifs.iter().any(|n| n.event == "OnSafeLogoffAborted"),
        "fleet warp including FC must emit OnSafeLogoffAborted: {fw_notifs:?}"
    );
}

