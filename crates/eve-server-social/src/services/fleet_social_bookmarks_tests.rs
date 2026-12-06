//! Unit tests for `fleet_social_bookmarks` creation, retrieval, updates, and deletion.

#[cfg(test)]
#[path = "fleet_social_bookmarks_folders_tests.rs"]
mod fleet_social_bookmarks_folders_tests;

use super::*;
use crate::services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests::{
    clone_char_with, seed_multi_member_fleet, test_ctx_with_clock,
};
use eve_db::{corp_roles, BookmarkFolderRecord, UpwellStructureRecord};
use eve_machonet::SessionState;
use std::collections::HashMap;

#[test]
fn bookmark_helper_functions_check_shared_corp_and_admin_roles() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmark_folders.insert(
            810_001,
            BookmarkFolderRecord {
                folder_id: 810_001,
                owner_id: 90_000_002,
                folder_name: "Corp Shared".into(),
                is_shared: true,
                corporation_id: Some(98_000_001),
                ..Default::default()
            },
        );
        let npc_char = clone_char_with(snap, 90_000_010, "NPC Pilot", 1_000_035, 30_000_142, 100_000_010);
        snap.characters.insert(90_000_010, npc_char);
        let dir_char = clone_char_with(snap, 90_000_011, "Dir Pilot", 98_000_001, 30_000_142, 100_000_011);
        snap.characters.insert(90_000_011, dir_char);
        snap.corporations.entry(98_000_001).or_default().member_roles.insert(90_000_011, corp_roles::ROLE_DIRECTOR);

        let bm_folder = BookmarkRecord {
            bookmark_id: 1,
            owner_id: 90_000_011,
            label: "F".into(),
            solar_system_id: 30_000_142,
            x: 0.0,
            y: 0.0,
            z: 0.0,
            item_id: None,
            memo: String::new(),
            folder_id: Some(810_001),
            is_shared: true,
        };
        assert_eq!(shared_bookmark_corp_id(snap, &bm_folder), Some(98_000_001));

        let bm_unknown = BookmarkRecord {
            owner_id: 99_999_999,
            folder_id: None,
            ..bm_folder.clone()
        };
        assert_eq!(shared_bookmark_corp_id(snap, &bm_unknown), None);

        let mut sess = SessionState::new(1);
        sess.user_id = Some(90_000_011);
        sess.character_id = Some(90_000_011);
        sess.corporation_id = Some(98_000_001);
        sess.corp_role = corp_roles::ROLE_DIRECTOR;
        assert!(has_corp_bookmark_admin_role(snap, &sess, 90_000_011, 98_000_001));
        assert!(!has_corp_bookmark_admin_role(snap, &sess, 90_000_099, 98_000_001));
        let mut non_dir = sess.clone();
        non_dir.corp_role = 0;
        assert!(!has_corp_bookmark_admin_role(snap, &non_dir, 90_000_099, 98_000_999));
    });
}

#[tokio::test]
async fn bookmark_location_get_update_delete_and_expiry_sweep() {
    let ctx = test_ctx_with_clock(1_800_001_000);
    let (_fleet_id, mut session) = seed_multi_member_fleet(&ctx).await;
    let kw = HashMap::new();

    // Unauthenticated & missing label & EVE system errors
    let mut unauth = SessionState::new(2);
    assert_eq!(
        handle_bookmarks(&ctx, &mut unauth, "bookmark", "BookmarkLocation", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "Unauthorized"
    );
    assert_eq!(
        handle_bookmarks(
            &ctx,
            &mut session,
            "bookmark",
            "BookmarkLocation",
            &[PyRep::String("   ".into())],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidBookmarkLabel"
    );
    let mut eve_sess = session.clone();
    eve_sess.solar_system_id = Some(30_100_000);
    assert_eq!(
        handle_bookmarks(
            &ctx,
            &mut eve_sess,
            "bookmark",
            "BookmarkLocation",
            &[PyRep::String("Origin".into())],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CantbookmarkEveSystem"
    );

    // Bookmark entity ball (100_000_002) via `bookmark` service with 2h expiry
    let bm1_res = handle_bookmarks(
        &ctx,
        &mut session,
        "bookmark",
        "BookmarkLocation",
        &[
            PyRep::String("Wingmate Spot".into()),
            PyRep::Integer(100_000_002),
            PyRep::String("on grid 15km".into()),
            PyRep::None,
            PyRep::None,
            PyRep::Integer(2),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::KeyVal(bm1_kv) = bm1_res else { panic!() };
    let bm1_id = bm1_kv.get("bookmarkID").unwrap().as_i64().unwrap();
    assert_eq!(bm1_kv.get("label").unwrap().as_str().unwrap(), "Wingmate Spot");
    assert!((bm1_kv.get("x").unwrap().as_f64().unwrap() - 15_000.0).abs() < 1e-6);

    // Bookmark current ship via `beyonce` service with itemID-first arg format & Upwell structure
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            1_000_000_123_456,
            UpwellStructureRecord {
                structure_id: 1_000_000_123_456,
                type_id: 35_832,
                owner_corp_id: 98_000_001,
                solar_system_id: 30_000_142,
                name: "Test Astrahus".into(),
                position: [50_000.0, 10_000.0, -25_000.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 1_000_000.0,
                armor_hp: 1_000_000.0,
                hull_hp: 1_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let bm2_res = handle_bookmarks(
        &ctx,
        &mut session,
        "beyonce",
        "BookmarkLocation",
        &[
            PyRep::Integer(1_000_000_123_456),
            PyRep::None,
            PyRep::String("Test Astrahus".into()),
            PyRep::String("fortizar dock".into()),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::Tuple(bm2_tup) = bm2_res else { panic!() };
    let bm2_id = bm2_tup[0].as_i64().unwrap();
    assert_eq!(bm2_tup[2].as_i64(), Some(35_832));
    assert_eq!(bm2_tup[3].as_f64(), Some(50_000.0));
    assert_eq!(bm2_tup[4].as_f64(), Some(10_000.0));
    assert_eq!(bm2_tup[5].as_f64(), Some(-25_000.0));

    // GetBookmarks returns both active bookmarks
    let PyRep::Rowset { rows: rows_before, .. } =
        handle_bookmarks(&ctx, &mut session, "bookmark", "GetBookmarks", &[], &kw)
            .await
            .unwrap()
            .unwrap()
    else {
        panic!()
    };
    assert_eq!(rows_before.len(), 2);

    // UpdateBookmark renames bm2 and updates memo
    let upd_res = handle_bookmarks(
        &ctx,
        &mut session,
        "bookmark",
        "UpdateBookmark",
        &[
            PyRep::Integer(bm2_id),
            PyRep::String("Renamed Astrahus".into()),
            PyRep::String("updated note".into()),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::KeyVal(upd_kv) = upd_res else { panic!() };
    assert_eq!(upd_kv.get("updated").unwrap(), &PyRep::Bool(true));
    assert_eq!(
        ctx.db.with_snapshot(|s| s.bookmarks[&bm2_id].label.clone()),
        "Renamed Astrahus"
    );

    // Non-owner cannot UpdateBookmark on private bookmark
    let mut other_sess = SessionState::new(3);
    other_sess.user_id = Some(90_000_004);
    other_sess.character_id = Some(90_000_004);
    other_sess.corporation_id = Some(98_000_001);
    assert_eq!(
        handle_bookmarks(
            &ctx,
            &mut other_sess,
            "bookmark",
            "UpdateBookmark",
            &[PyRep::Integer(bm2_id), PyRep::String("Hack".into())],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "AccessDenied"
    );

    // Advance clock past 2h expiry (7201s) -> GetBookmarks sweeps expired bm1 while keeping bm2
    ctx.advance_secs(7_201);
    let PyRep::Rowset { rows: rows_after_exp, .. } =
        handle_bookmarks(&ctx, &mut session, "bookmark", "GetBookmarks", &[], &kw)
            .await
            .unwrap()
            .unwrap()
    else {
        panic!()
    };
    assert_eq!(rows_after_exp.len(), 1);
    assert!(ctx.db.with_snapshot(|s| !s.bookmarks.contains_key(&bm1_id)));

    // DeleteBookmarks removes bm2
    let del_res = handle_bookmarks(
        &ctx,
        &mut session,
        "bookmark",
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bm2_id)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::KeyVal(del_kv) = del_res else { panic!() };
    assert_eq!(del_kv.get("deleted").unwrap(), &PyRep::Bool(true));
    assert!(ctx.db.with_snapshot(|s| !s.bookmarks.contains_key(&bm2_id)));
}

#[tokio::test]
async fn active_bookmarks_and_get_bookmarks_populate_v24_creator_owner_dates_and_type_fields() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let char_id = 90_000_717_i64;
    let corp_id = 98_000_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 100_000_717_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "BookmarkV24Pilot", corp_id, sys_id, ship_id);
        ch.station_id = None;
        ch.structure_id = None;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .spawn_ball(eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: glam::DVec3::new(1000.0, 2000.0, 3000.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        })
        .await
        .unwrap();

    let mut session = SessionState::new(1);
    session.user_id = Some(char_id as u64);
    session.character_id = Some(char_id);
    session.corporation_id = Some(corp_id);
    session.solar_system_id = Some(sys_id);
    session.ship_id = Some(ship_id);

    // Create one timed bookmark (3 hours) and one permanent bookmark
    handle_bookmarks(
        &ctx,
        &mut session,
        "bookmark",
        "BookmarkLocation",
        &[
            PyRep::Integer(sys_id as i64),
            PyRep::None,
            PyRep::String("Timed Spot".into()),
            PyRep::String("check creatorID".into()),
            PyRep::None,
            PyRep::Integer(3),
        ],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();

    for (svc, method) in [
        ("bookmark", "GetMyActiveBookmarks"),
        ("accessGroupBookmarkMgr", "GetMyActiveBookmarks"),
    ] {
        let rep = if svc == "bookmark" {
            handle_bookmarks(&ctx, &mut session, svc, method, &[], &kw)
                .await
                .unwrap()
                .unwrap()
        } else {
            crate::services::fleet_social::fleet_social_access_group_bookmarks::handle(
                &ctx, &mut session, svc, method, &[], &kw,
            )
            .await
            .unwrap()
            .unwrap()
        };
        let PyRep::Tuple(parts) = rep else {
            panic!("{svc}.{method}: expected 3-tuple, got {rep:?}");
        };
        let PyRep::List(bms) = &parts[1] else {
            panic!("{svc}.{method}: expected bookmarks list");
        };
        assert_eq!(bms.len(), 1);
        let bm = &bms[0];
        assert_eq!(bm.dict_get("creatorID"), Some(&PyRep::Integer(char_id)));
        assert_eq!(bm.dict_get("ownerID"), Some(&PyRep::Integer(char_id)));
        assert_eq!(bm.dict_get("locationID"), Some(&PyRep::Integer(sys_id as i64)));
        assert_eq!(bm.dict_get("typeID"), Some(&PyRep::Integer(5)));
        assert_eq!(bm.dict_get("note"), Some(&PyRep::String("check creatorID".into())));
        assert_eq!(bm.dict_get("flag"), Some(&PyRep::Integer(0)));
        assert!(bm.dict_get("created").and_then(|v| v.as_i64()).unwrap_or(0) >= 116_444_736_000_000_000);
        assert!(bm.dict_get("expiry").and_then(|v| v.as_i64()).unwrap_or(0) > 116_444_736_000_000_000);
    }

    let PyRep::Rowset { columns, rows } =
        handle_bookmarks(&ctx, &mut session, "bookmark", "GetBookmarks", &[], &kw)
            .await
            .unwrap()
            .unwrap()
    else {
        panic!("expected Rowset from bookmark.GetBookmarks");
    };
    assert_eq!(rows.len(), 1);
    for req_col in ["creatorID", "ownerID", "created", "expiry", "typeID", "note", "flag", "locationID"] {
        assert!(
            columns.iter().any(|c| c == req_col),
            "GetBookmarks rowset missing column {req_col}: {columns:?}"
        );
    }
}

#[tokio::test]
async fn cold_system_bookmark_location_docked_and_in_space_do_not_wake_system() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let cold_sys = 30_000_142_u32;
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    let st = ctx
        .sde
        .solar_systems
        .get(&cold_sys)
        .and_then(|s| s.stations.first())
        .expect("Jita must have SDE stations")
        .clone();
    let char_id = 90_000_901_i64;
    let corp_id = 98_000_001_i64;
    let ship_id = 100_000_901_i64;
    let struct_id = 1_090_000_999_i64;
    let struct_pos = [12_345.0, -6_789.0, 98_765.0];
    let jump = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == cold_sys && j.position.length_squared() > 0.0)
        .expect("Jita must have stargates with non-zero coordinates")
        .clone();
    let cel = ctx
        .sde
        .celestials_in_system(cold_sys)
        .into_iter()
        .find(|c| c.position.length_squared() > 0.0)
        .expect("Jita must have celestials with non-zero coordinates");
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "ColdBookmarkPilot", corp_id, cold_sys, ship_id);
        ch.station_id = Some(st.station_id);
        snap.characters.insert(char_id, ch);
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: cold_sys,
                name: "Cold Structure".into(),
                state: "ShieldVulnerable".into(),
                position: struct_pos,
                ..Default::default()
            },
        );
    });

    let kw = HashMap::new();
    let mut docked_sess = SessionState::new(10);
    docked_sess.user_id = Some(char_id as u64);
    docked_sess.character_id = Some(char_id);
    docked_sess.corporation_id = Some(corp_id);
    docked_sess.solar_system_id = Some(cold_sys);
    docked_sess.station_id = Some(st.station_id);
    docked_sess.ship_id = Some(ship_id);

    for (label, ent_id, exp) in [
        ("Cold Station Spot", st.station_id, (st.position.x, st.position.y, st.position.z)),
        ("Cold Stargate Spot", jump.stargate_id, (jump.position.x, jump.position.y, jump.position.z)),
        ("Cold Celestial Spot", cel.celestial_id, (cel.position.x, cel.position.y, cel.position.z)),
        ("Cold Structure Spot", struct_id, (struct_pos[0], struct_pos[1], struct_pos[2])),
    ] {
        let bm = handle_bookmarks(
            &ctx,
            &mut docked_sess,
            "bookmark",
            "BookmarkLocation",
            &[
                PyRep::String(label.into()),
                PyRep::Integer(ent_id),
                PyRep::String("cold static".into()),
            ],
            &kw,
        )
        .await
        .unwrap()
        .unwrap();
        let PyRep::KeyVal(kv) = bm else {
            panic!("expected KeyVal from docked BookmarkLocation for {label}");
        };
        assert_eq!(kv.get("label"), Some(&PyRep::String(label.into())));
        let bx = kv.get("x").and_then(|v| v.as_f64()).unwrap();
        let by = kv.get("y").and_then(|v| v.as_f64()).unwrap();
        let bz = kv.get("z").and_then(|v| v.as_f64()).unwrap();
        assert!((bx - exp.0).abs() < 1e-3 && (by - exp.1).abs() < 1e-3 && (bz - exp.2).abs() < 1e-3);
        assert!(bx != 0.0 || by != 0.0 || bz != 0.0);
        assert!(ctx.systems.get_handle(cold_sys).is_none());
    }

    let mut space_sess = SessionState::new(11);
    space_sess.user_id = Some(char_id as u64);
    space_sess.character_id = Some(char_id);
    space_sess.corporation_id = Some(corp_id);
    space_sess.solar_system_id = Some(cold_sys);
    space_sess.ship_id = Some(ship_id);
    let space_err = handle_bookmarks(
        &ctx,
        &mut space_sess,
        "bookmark",
        "BookmarkLocation",
        &[PyRep::String("Cold Space Spot".into())],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(space_err.code, "ShipNotInSpace");
    let explicit_ship_err = handle_bookmarks(
        &ctx,
        &mut space_sess,
        "bookmark",
        "BookmarkLocation",
        &[PyRep::String("Cold Explicit Ship".into()), PyRep::Integer(ship_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(explicit_ship_err.code, "ShipNotInSpace");
    assert!(ctx.systems.get_handle(cold_sys).is_none());
}

#[tokio::test]
async fn cold_system_fw_insurgency_skyhook_and_structure_ticks_stay_cold() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let now = ctx.now_unix();
    let cold_sys = 30_000_144_u32;
    let char_id = 90_000_902_i64;
    let ship_id = 100_000_902_i64;
    let corp_id = 98_000_001_i64;
    let skyhook_id = 1_090_000_901_i64;
    let def_struct_id = 1_090_000_902_i64;
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = clone_char_with(snap, char_id, "ColdTickPilot", corp_id, cold_sys, ship_id);
        ch.war_faction_id = Some(500_001);
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(cold_sys),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.fw_runtime
            .fw_complexes
            .insert(910_001, (cold_sys, "Novice".into(), 500_001, 0.0, false));
        snap.fw_runtime
            .complex_occupants
            .insert(910_001, vec![(char_id, ship_id)]);
        snap.fw_runtime
            .supply_sites
            .insert(910_002, (cold_sys, "SupplyCache".into(), 500_001));
        snap.structures.insert(
            910_002,
            UpwellStructureRecord {
                structure_id: 910_002,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: cold_sys,
                name: "Cold Supply".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.fw_runtime
            .battlefield_instances
            .push(eve_db::d6_types::PersistedBattlefieldRecord {
                instance_id: 910_003,
                solar_system_id: cold_sys,
                faction_id: 500_001,
                name: "Cold BF".into(),
                capture_progress: 0.0,
                completed: false,
            });
        snap.insurgency_complex_ops.mining_ambushes.insert(
            cold_sys,
            eve_db::MiningAmbushInstance {
                campaign_id: 77,
                solar_system_id: cold_sys,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                beacon_id: 910_010,
                rorqual_ball_id: 910_011,
                last_step_unix: now,
                ..Default::default()
            },
        );
        snap.insurgency_complex_ops.outpost_raids.insert(
            910_020,
            eve_db::OutpostRaidInstance {
                gate_id: 910_020,
                beacon_id: 910_021,
                campaign_id: 77,
                solar_system_id: cold_sys,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                occupants: vec![(char_id, ship_id)],
                last_step_unix: now,
                ..Default::default()
            },
        );
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: crate::services::sov_services::TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: cold_sys,
                name: "Cold Skyhook".into(),
                state: "ShieldVulnerable".into(),
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                ..Default::default()
            },
        );
        snap.sov_runtime
            .skyhook_silo_links
            .insert(skyhook_id, (char_id, ship_id, now + 600, 300.0));
        snap.structures.insert(
            def_struct_id,
            UpwellStructureRecord {
                structure_id: def_struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: cold_sys,
                name: "Cold Defense".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        crate::services::structure_acl_defense_rules::save_defense_settings(
            snap,
            &eve_db::StructureDefenseSettings {
                structure_id: def_struct_id,
                auto_defense_enabled: true,
                ..Default::default()
            },
        );
        let st = snap.system_states.entry(cold_sys).or_default();
        st.solar_system_id = cold_sys;
        st.fw_complex_position = Some([100_000.0, 0.0, 0.0]);
    });

    crate::services::fw_gameplay::tick_fw_gameplay(&ctx, now).await;
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    crate::services::insurgency_complex_ops::tick_insurgency_complex_ops(&ctx, now).await;
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    crate::services::sov_gameplay::tick_skyhooks(&ctx, now).await;
    assert!(ctx.systems.get_handle(cold_sys).is_none());
    assert!(ctx
        .db
        .with_snapshot(|s| !s.sov_runtime.skyhook_silo_links.contains_key(&skyhook_id)));

    crate::services::structure_control_ops::step_structure_auto_defense(&ctx, cold_sys, 1.0).await;
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    let stepped = crate::services::insurgency_services::step_system_insurgency_capture_tick(
        &ctx, cold_sys, ship_id, 500_001,
    )
    .await;
    assert!(!stepped);
    assert!(ctx.systems.get_handle(cold_sys).is_none());
}

#[tokio::test]
async fn cold_system_drone_salvage_sov_and_structure_rpcs_stay_cold() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let cold_sys = 30_000_144_u32;
    let (cold_null_sys, planet_id) = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .filter(|&sid| crate::services::sov_gameplay::is_claimable_nullsec_system(&ctx.sde, sid))
        .find_map(|sid| {
            ctx.sde
                .celestials_in_system(sid)
                .into_iter()
                .find(|c| c.group_id == 7)
                .map(|c| (sid, c.celestial_id))
        })
        .expect("canonical SDE must contain a claimable nullsec system with a planet");

    let char_id = 90_000_903_i64;
    let corp_id = 98_000_903_i64;
    let alliance_id = 99_000_903_i64;
    let ship_id = 100_000_903_i64;
    let cargo_item_id = 100_000_904_i64;
    let struct_id = 1_090_000_903_i64;
    let den_id = 1_090_000_904_i64;
    let skyhook_id = 1_090_000_905_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::new(corp_id, "Cold Test Corp", "CTC", char_id);
        corp.alliance_id = Some(alliance_id);
        corp.members.insert(char_id);
        corp.member_roles.insert(char_id, corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);
        let mut ch = clone_char_with(snap, char_id, "ColdRpcPilot", corp_id, cold_sys, ship_id);
        ch.alliance_id = Some(alliance_id);
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(cold_sys),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            cargo_item_id,
            eve_db::InventoryItemRecord {
                item_id: cargo_item_id,
                type_id: 34,
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 10,
                ..Default::default()
            },
        );
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: cold_sys,
                name: "Cold Dropoff Struct".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: crate::services::sov_gameplay::TYPE_MERCENARY_DEN,
                owner_corp_id: corp_id,
                solar_system_id: cold_null_sys,
                name: "Cold Den".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: crate::services::sov_services::TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: cold_null_sys,
                name: "Cold Null Skyhook".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
    });
    assert!(ctx.systems.get_handle(cold_sys).is_none());
    assert!(ctx.systems.get_handle(cold_null_sys).is_none());

    let mut dc = crate::combat::drones_salvage_tractor::DroneController::new();
    let launch_err = dc
        .launch_drones(&ctx, cold_sys, char_id, ship_id, &[999_001])
        .await
        .unwrap_err();
    assert!(launch_err.contains("is not active"));
    let engaged = dc.engage_target(&ctx, cold_sys, 999_002).await.unwrap();
    assert_eq!(engaged, 0);
    let salvage_err = crate::combat::drones_salvage_tractor::attempt_salvage_wreck(
        &ctx, cold_sys, char_id, ship_id, 999_003, 0.3, 0.0,
    )
    .await
    .unwrap_err();
    assert!(salvage_err.contains("not found in space"));
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    let mut sess = SessionState::new(12);
    sess.user_id = Some(char_id as u64);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.alliance_id = Some(alliance_id);
    sess.solar_system_id = Some(cold_sys);
    sess.ship_id = Some(ship_id);
    sess.corp_role = corp_roles::ROLE_DIRECTOR;

    let anchor_err = crate::services::station_structure::structure_lifecycle_rpc::handle_anchor(
        &ctx,
        &mut sess,
        &[PyRep::Integer(35_832), PyRep::String("Cold Astrahus".into())],
    )
    .await
    .unwrap_err();
    assert_eq!(anchor_err.code, "ShipNotInSpace");

    let dropoff_err =
        crate::services::station_structure::structure_lifecycle_rpc::handle_cargo_dropoff(
            &ctx,
            &mut sess,
            &[
                PyRep::Integer(cargo_item_id),
                PyRep::Integer(ship_id),
                PyRep::Integer(struct_id),
            ],
        )
        .await
        .unwrap_err();
    assert_eq!(dropoff_err.code, "ShipNotInSpace");
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    let mut null_sess = sess.clone();
    null_sess.solar_system_id = Some(cold_null_sys);
    assert_eq!(
        crate::services::sov_gameplay::handle_anchor_mercenary_den_rpc(&ctx, &mut null_sess, &[])
            .await
            .unwrap_err()
            .code,
        "ShipNotInSpace"
    );
    assert_eq!(
        crate::services::sov_gameplay::handle_mercden_component_call(
            &ctx,
            &null_sess,
            cold_null_sys,
            char_id,
            ship_id,
            den_id,
            "mercenaryDen",
            "ExtractInfomorphsToShip",
            &[],
        )
        .await
        .unwrap_err()
        .code,
        "ShipNotInSpace"
    );
    assert_eq!(
        crate::services::sov_gameplay::apply_mercenary_den_shield_repair(
            &ctx,
            cold_null_sys,
            ship_id,
            den_id,
            100.0,
        )
        .await
        .unwrap_err()
        .code,
        "ShipNotInSpace"
    );
    assert_eq!(
        crate::services::sov_gameplay::handle_anchor_sov_hub_rpc(&ctx, &mut null_sess, &[])
            .await
            .unwrap_err()
            .code,
        "ShipNotInSpace"
    );
    assert_eq!(
        crate::services::sov_gameplay::handle_anchor_skyhook_rpc(
            &ctx,
            &mut null_sess,
            &[PyRep::Integer(planet_id)],
        )
        .await
        .unwrap_err()
        .code,
        "ShipNotInSpace"
    );
    assert_eq!(
        crate::services::sov_gameplay::handle_skyhook_component_call(
            &ctx,
            &null_sess,
            cold_null_sys,
            char_id,
            ship_id,
            skyhook_id,
            "orbitalSkyhook",
            "linkWithShip",
            &[],
        )
        .await
        .unwrap_err()
        .code,
        "ShipNotInSpace"
    );
    assert!(ctx.systems.get_handle(cold_null_sys).is_none());
}

#[cfg(test)]
#[path = "fleet_social_bookmarks_extra_unit_tests.rs"]
mod fleet_social_bookmarks_extra_unit_tests;
