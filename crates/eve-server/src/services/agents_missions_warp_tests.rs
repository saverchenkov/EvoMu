use super::super::{
    find_accepted_mission_for_warp, mission_site_origin_for_instance, parse_agent_warp_args,
    resolve_agent_warp_target, AgentWarpError, MissionLocationRef, WarpTarget,
};
use super::test_ctx;
use crate::router::BoundObjectEntry;
use crate::services::mission_fixture::{self, MissionFixture};
use eve_db::BookmarkRecord;
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn warp_target_enum_replaces_loc_lt_64_heuristics_and_resolves_typed_variants() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 91_002_001_i64;
    let ship_id = 91_200_001_i64;
    let mission_id = 42_u32; // Intentionally < 64 to prove MissionOrAgentId no longer collides with ordinal < 64 guesses.
    let agent = ctx
        .sde
        .agents
        .values()
        .find(|a| a.solar_system_id == Some(sys_id) && a.station_id.is_some())
        .expect("Jita must have stationed SDE agent");
    let st_id = agent.station_id.expect("stationed agent");
    let kw = HashMap::new();

    // Seed 66 mission pocket bookmarks so ordinal index 65 (>= 64!) is valid while 66 is out-of-range.
    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_character(snap, char_id);
        let template_ch = snap.characters.values().next().unwrap().clone();
        let mut ch = template_ch;
        ch.character_id = char_id;
        ch.active_ship_id = ship_id;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        snap.characters.insert(char_id, ch);

        for idx in 0_i64..66_i64 {
            let bmid = 990_000 + idx;
            snap.bookmarks.insert(
                bmid,
                BookmarkRecord {
                    bookmark_id: bmid,
                    owner_id: char_id,
                    solar_system_id: sys_id,
                    label: format!("Pocket #{idx}"),
                    x: 20_000_000.0 + (idx as f64) * 50_000.0,
                    y: 0.0,
                    z: 0.0,
                    item_id: None,
                    memo: "Mission Pocket".into(),
                    folder_id: None,
                    is_shared: false,
                },
            );
        }
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_id, mission_id, agent.agent_id, sys_id)
                .current_room_id(1)
                .bookmark_id(Some(990_000)),
        );
    });

    // 1. Spoofed personal bookmarks whose memo contains "Mission Pocket" must NOT be exposed as
    //    journal ordinals: only the mission's linked `bookmark_id` (`990_000`) resolves at ordinal 0.
    let sel_0 = find_accepted_mission_for_warp(&ctx, char_id, None, Some(0), Some(agent.agent_id), &kw)
        .expect("ordinal 0 must resolve linked mission bookmark");
    assert_eq!(sel_0.matched_by, MissionLocationRef::JournalOrdinal { index: 0 });
    assert_eq!(sel_0.bookmark_id, Some(990_000));
    assert!(
        find_accepted_mission_for_warp(&ctx, char_id, None, Some(1), Some(agent.agent_id), &kw)
            .is_none(),
        "unlinked bookmark with Mission Pocket memo must not match ordinal 1"
    );
    assert!(
        find_accepted_mission_for_warp(&ctx, char_id, None, Some(65), Some(agent.agent_id), &kw)
            .is_none()
    );
    assert!(
        find_accepted_mission_for_warp(&ctx, char_id, None, Some(66), Some(agent.agent_id), &kw)
            .is_none()
    );

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let sess = SessionState {
        user_id: Some(91_002_001),
        character_id: Some(char_id),
        corporation_id: Some(1_000_009),
        solar_system_id: Some(sys_id),
        station_id: None,
        ship_id: Some(ship_id),
        ..Default::default()
    };

    // Resolve `WarpTarget::Dungeon` for linked ordinal 0, while unlinked ordinal 65 fails closed.
    let dungeon_args = [
        PyRep::String("dungeon".into()),
        PyRep::Integer(0),
        PyRep::Real(0.0),
        PyRep::Bool(false),
        PyRep::Integer(agent.agent_id),
    ];
    let parsed_dungeon = parse_agent_warp_args("WarpToLocation", &dungeon_args, &kw).unwrap();
    let target_dungeon =
        resolve_agent_warp_target(&ctx, &sess, &sys_handle, char_id, sys_id, None, "WarpToLocation", &parsed_dungeon, &kw)
            .await
            .unwrap();
    assert_eq!(
        target_dungeon,
        WarpTarget::Dungeon {
            mission_id,
            bookmark_id: Some(990_000),
            solar_system_id: sys_id,
            anchor_pos: DVec3::new(20_000_000.0, 0.0, 0.0),
        }
    );
    let spoof_args = [
        PyRep::String("dungeon".into()),
        PyRep::Integer(65),
        PyRep::Real(0.0),
        PyRep::Bool(false),
        PyRep::Integer(agent.agent_id),
    ];
    let parsed_spoof = parse_agent_warp_args("WarpToLocation", &spoof_args, &kw).unwrap();
    let err_spoof = resolve_agent_warp_target(
        &ctx,
        &sess,
        &sys_handle,
        char_id,
        sys_id,
        None,
        "WarpToLocation",
        &parsed_spoof,
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err_spoof.code, "InvalidMissionLocation");

    // 2. Selector `42` matches `MissionLocationRef::MissionOrAgentId { id: 42 }` cleanly!
    let sel_mid = find_accepted_mission_for_warp(&ctx, char_id, None, Some(42), None, &kw)
        .expect("mission_id=42 must match by MissionOrAgentId");
    assert_eq!(sel_mid.matched_by, MissionLocationRef::MissionOrAgentId { id: 42 });

    // And bare numeric WarpToLocation(42) resolves `WarpTarget::Dungeon` for mission 42.
    let bare_mid_args = [PyRep::Integer(42)];
    let parsed_bare = parse_agent_warp_args("WarpToLocation", &bare_mid_args, &kw).unwrap();
    let target_bare =
        resolve_agent_warp_target(&ctx, &sess, &sys_handle, char_id, sys_id, None, "WarpToLocation", &parsed_bare, &kw)
            .await
            .unwrap();
    assert!(matches!(target_bare, WarpTarget::Dungeon { mission_id: 42, .. }));

    // Per-instance dungeon fallback still places anchor in Jita outside station grids when bookmark is absent.
    let mission_iid = ctx
        .db
        .with_snapshot(|snap| snap.missions.get_by_character_template(char_id, mission_id).unwrap().instance_id);
    let fallback_origin = mission_site_origin_for_instance(&ctx, sys_id, mission_iid);
    assert!(fallback_origin.length() > 150_000.0);

    // 3. Explicit bookmark (`WarpTarget::Bookmark`), station (`WarpTarget::StationOrCelestial`), and agent-in-space (`WarpTarget::AgentInSpace`).
    let custom_bm_id = 990_777_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(
            custom_bm_id,
            BookmarkRecord {
                bookmark_id: custom_bm_id,
                owner_id: char_id,
                solar_system_id: sys_id,
                label: "Safe Spot".into(),
                x: 88_000_000.0,
                y: 12_000_000.0,
                z: -4_000_000.0,
                item_id: None,
                memo: "Safe".into(),
                folder_id: None,
                is_shared: false,
            },
        );
    });
    let bm_args = [PyRep::String("bookmark".into()), PyRep::Integer(custom_bm_id)];
    let parsed_bm = parse_agent_warp_args("WarpToLocation", &bm_args, &kw).unwrap();
    let target_bm =
        resolve_agent_warp_target(&ctx, &sess, &sys_handle, char_id, sys_id, None, "WarpToLocation", &parsed_bm, &kw)
            .await
            .unwrap();
    assert_eq!(
        target_bm,
        WarpTarget::Bookmark {
            bookmark_id: custom_bm_id,
            solar_system_id: sys_id,
            anchor_pos: DVec3::new(88_000_000.0, 12_000_000.0, -4_000_000.0),
        }
    );
    assert_eq!(target_bm.solar_system_id(), sys_id);

    let st_args = [PyRep::String("agenthomebase".into()), PyRep::Integer(agent.agent_id)];
    let parsed_st = parse_agent_warp_args("WarpToLocation", &st_args, &kw).unwrap();
    let target_st =
        resolve_agent_warp_target(&ctx, &sess, &sys_handle, char_id, sys_id, None, "WarpToLocation", &parsed_st, &kw)
            .await
            .unwrap();
    assert!(matches!(
        target_st,
        WarpTarget::StationOrCelestial { location_id, solar_system_id, .. } if location_id == st_id && solar_system_id == sys_id
    ));
    let st_land = target_st.landing_position(&ctx, DVec3::ZERO);
    assert!(st_land.is_finite());

    if let Some(space_ag) = ctx
        .sde
        .agents
        .values()
        .filter(|a| a.station_id.is_none() && a.solar_system_id.is_some())
        .min_by_key(|a| a.agent_id)
    {
        let ag_sys = space_ag.solar_system_id.unwrap();
        let ag_sess = SessionState {
            user_id: Some(91_002_001),
            character_id: Some(char_id),
            solar_system_id: Some(ag_sys),
            ship_id: Some(ship_id),
            ..Default::default()
        };
        let ag_handle = ctx.systems.get_or_spawn(ag_sys);
        let ag_pos = DVec3::new(42_000_000.0, 1_000_000.0, 0.0);
        let _ = ag_handle
            .spawn_ball(Ball {
                id: space_ag.agent_id,
                type_id: 24,
                position: ag_pos,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 200.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
        let bound = BoundObjectEntry {
            bound_id: 1,
            session_id: 1,
            user_id: 91_002_001,
            character_id: char_id,
            service: "agentMgr".into(),
            object_id: space_ag.agent_id,
            oid_str: format!("N=1:{}", space_ag.agent_id),
            ref_id: 1,
            is_simulated_stub: false,
        };
        // Non-canonical aliases must be rejected with InvalidMissionLocation.
        for bad_loc_type in [
            "mission",
            "site",
            "pocket",
            "encounter",
            "destination",
            "courier",
            "dropoff",
            "station",
            "agent",
        ] {
            let bad_args = [PyRep::String(bad_loc_type.into()), PyRep::Integer(0)];
            let parsed_bad = parse_agent_warp_args("WarpToLocation", &bad_args, &kw).unwrap();
            let err_bad = resolve_agent_warp_target(
                &ctx,
                &ag_sess,
                &ag_handle,
                char_id,
                ag_sys,
                Some(&bound),
                "WarpToLocation",
                &parsed_bad,
                &kw,
            )
            .await
            .unwrap_err();
            assert_eq!(
                err_bad.code, "InvalidMissionLocation",
                "non-V24 locationType {bad_loc_type:?} must be rejected"
            );
        }

        let ag_args = [PyRep::String("agenthomebase".into())];
        let parsed_ag = parse_agent_warp_args("WarpToLocation", &ag_args, &kw).unwrap();
        let target_ag = resolve_agent_warp_target(
            &ctx,
            &ag_sess,
            &ag_handle,
            char_id,
            ag_sys,
            Some(&bound),
            "WarpToLocation",
            &parsed_ag,
            &kw,
        )
        .await
        .unwrap();
        assert_eq!(
            target_ag,
            WarpTarget::AgentInSpace {
                agent_id: space_ag.agent_id,
                solar_system_id: ag_sys,
                anchor_pos: ag_pos,
            }
        );

        // Cross-system query resolves `WarpTarget::SpacePoint` with agent's system ID so handler emits CrossSystemWarp.
        let other_sys = if ag_sys == 30_000_142 { 30_000_144 } else { 30_000_142 };
        let other_handle = ctx.systems.get_or_spawn(other_sys);
        let target_cross = resolve_agent_warp_target(
            &ctx,
            &ag_sess,
            &other_handle,
            char_id,
            other_sys,
            Some(&bound),
            "WarpToLocation",
            &parsed_ag,
            &kw,
        )
        .await
        .unwrap();
        assert!(matches!(
            target_cross,
            WarpTarget::SpacePoint { solar_system_id, .. } if solar_system_id == ag_sys
        ));
    }

    // Typed UserErrorKey + RejectionFacts mapping on AgentWarpError::into_rpc.
    for (variant, expected_key) in [
        (AgentWarpError::InvalidMissionLocation, eve_proto::UserErrorKey::WarpDestinationGone),
        (AgentWarpError::NoActiveShip, eve_proto::UserErrorKey::CantShipNotPresent),
        (AgentWarpError::ShipDocked, eve_proto::UserErrorKey::CantShipNotPresent),
        (AgentWarpError::ShipNotInSpace, eve_proto::UserErrorKey::CantShipNotPresent),
        (AgentWarpError::CrossSystemWarp, eve_proto::UserErrorKey::WarpDestinationGone),
        (AgentWarpError::BookmarkExpired, eve_proto::UserErrorKey::WarpDestinationGone),
        (AgentWarpError::BookmarkNotFound, eve_proto::UserErrorKey::WarpDestinationGone),
    ] {
        let rpc_err = variant.into_rpc("rejected");
        assert!(matches!(
            rpc_err.client_error.as_deref(),
            Some(eve_proto::ClientError::Rejected { key, .. }) if *key == expected_key
        ));
        assert!(rpc_err.rejection_facts().is_some());
    }
}
