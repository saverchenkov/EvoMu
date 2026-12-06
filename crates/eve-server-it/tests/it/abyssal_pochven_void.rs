//! Integration tests for Void Space and Pochven Travel mechanics.
//!
//! Note: Void space content (pockets, nebulas, transfer gates) is server-side live event content.
//! Corresponding parity row `feat:navigation.filament-void` is verified below.

#![forbid(unsafe_code)]

use crate::common;
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_testkit::client_harness::extract_bound_id_from_wire_rep;
use glam::DVec3;
use std::collections::HashMap;

const POCHVEN_SYS_ID: u32 = 30_000_157; // Otela (Pochven)
const KINO_SYS_ID: u32 = 30_001_372;    // Kino (Pochven Home System)
const JITA_SYS_ID: u32 = 30_000_142;    // Jita (Empire K-space)
const VOID_SPACE_SYS_ID: u32 = 32_000_002; // Void Space pocket
const TRIGLAVIAN_FACTION_ID: i64 = 500_026;

// parity: feat:navigation.filament-void
#[tokio::test]
async fn test_void_space_player_jump_and_gate_activation() {
    eve_testkit::attest(&["feat:navigation.filament-void"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_601_i64;
    let filament_item_id = 200_000_601_i64;

    let mut sess = SessionState::new(886_001);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
        .await;
    ctx.advance_secs(11);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = JITA_SYS_ID;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 621, // Caracal cruiser
                owner_id: char_id,
                location_id: JITA_SYS_ID as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            100_000_690,
            eve_db::InventoryItemRecord {
                item_id: 100_000_690,
                type_id: 2_605, // Nanofiber Internal Structure II (+maxVelocity, -agility)
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::LoSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_id);
    let _ = ctx.get_or_rebuild_ship_fitting(char_id, ship_id);
    ctx.sync_character_local_chat(char_id, None, JITA_SYS_ID);
    assert!(
        ctx.db.with_snapshot(|s| s.chat_channels["solarsystemid2:30000142"].members.contains(&char_id)),
        "Pilot starts in Jita Local chat before Void Space jump"
    );
    sess.station_id = None;
    sess.structure_id = None;
    sess.solar_system_id = Some(JITA_SYS_ID);
    sess.ship_id = Some(ship_id);

    // 1. Missing arguments rejected
    let missing_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("voidSpaceMgr", None, "VoidSpacePlayerJump", &[], &kw)
        .await
        .expect_err("VoidSpacePlayerJump with no args must fail");
    assert_eq!(missing_err.code, "MissingRequiredArgument");

    // 2. Docked pilot rejected
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(60_003_760);
        }
    });
    sess.station_id = Some(60_003_760);
    let docked_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "voidSpaceMgr",
            None,
            "VoidSpacePlayerJump",
            &[PyRep::Integer(filament_item_id)],
            &kw,
        )
        .await
        .expect_err("VoidSpacePlayerJump while docked must fail");
    assert_eq!(docked_err.code, "ShipDocked");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
        }
    });
    sess.station_id = None;

    // 3. Undocked pilot setup
    let jita_handle = ctx.systems.get_or_spawn(JITA_SYS_ID);
    let _ = jita_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 250.0,
            inertia: 0.5,
        })
        .await;

    // 4. Invalid target / own ship rejected
    let self_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "voidSpaceMgr",
            None,
            "VoidSpacePlayerJump",
            &[PyRep::Integer(ship_id)],
            &kw,
        )
        .await
        .expect_err("Targeting own ship must fail");
    assert_eq!(self_err.code, "InvalidTarget");

    // 4b. BF-05: Non-Void Space filaments (Needlejack 50057/53977, Pochven 56068/56065, Proving 56725/53965, Abyssal 47763) and Abyssal Trace (47458) rejected
    for (idx, non_void_tid) in [50_057_u32, 53_977, 56_068, 56_065, 56_725, 53_965, 47_763].into_iter().enumerate() {
        let bad_iid = 200_000_700 + idx as i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(bad_iid, eve_db::InventoryItemRecord {
                item_id: bad_iid,
                type_id: non_void_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                ..Default::default()
            });
        });
        let err = common::borrow_wire_harness(&ctx, &mut sess)
            .call("voidSpaceMgr", None, "VoidSpacePlayerJump", &[PyRep::Integer(bad_iid)], &kw)
            .await
            .expect_err("Non-Void filament must be rejected by VoidSpacePlayerJump");
        assert_eq!(err.code, "InvalidTarget", "type {non_void_tid} rejected");
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&bad_iid);
        });
    }
    let _ = jita_handle
        .spawn_ball(Ball {
            id: 200_000_750,
            type_id: 47_458, // Abyssal Trace
            position: DVec3::new(500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 0.0,
            inertia: 1.0,
        })
        .await;
    let trace_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("voidSpaceMgr", None, "VoidSpacePlayerJump", &[PyRep::Integer(200_000_750)], &kw)
        .await
        .expect_err("Abyssal Trace must be rejected by VoidSpacePlayerJump");
    assert_eq!(trace_err.code, "InvalidTarget");
    jita_handle.try_remove_ball(200_000_750);

    // 5. Seed Warp Matrix Filament (62_448, SDE group 4145) and enforce < 1,000 km station & stargate ProximityRestriction
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            filament_item_id,
            eve_db::InventoryItemRecord {
                item_id: filament_item_id,
                type_id: 62_448, // QA Void Filament (SDE group 4145 Warp Matrix Filaments)
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let stn_pos = ctx.sde.stations[&60_003_760].position;
    let _ = jita_handle.set_ball_position(ship_id, stn_pos + DVec3::new(500_000.0, 0.0, 0.0)).await;
    let stn_prox = common::borrow_wire_harness(&ctx, &mut sess)
        .call("voidSpaceMgr", None, "VoidSpacePlayerJump", &[PyRep::Integer(filament_item_id)], &kw)
        .await
        .expect_err("VoidSpacePlayerJump <1000km from station must fail");
    assert_eq!(stn_prox.code, "ProximityRestriction");
    let gate_pos = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == JITA_SYS_ID)
        .expect("Jita stargate")
        .position;
    let _ = jita_handle.set_ball_position(ship_id, gate_pos + DVec3::new(500_000.0, 0.0, 0.0)).await;
    let gate_prox = common::borrow_wire_harness(&ctx, &mut sess)
        .call("voidSpaceMgr", None, "VoidSpacePlayerJump", &[PyRep::Integer(filament_item_id)], &kw)
        .await
        .expect_err("VoidSpacePlayerJump <1000km from stargate must fail");
    assert_eq!(gate_prox.code, "ProximityRestriction");
    assert!(ctx.db.with_snapshot(|s| s.items.contains_key(&filament_item_id)), "Proximity refusal must not consume filament");

    // Move >1,000 km from Jita stations/stargates and jump
    let _ = jita_handle.set_ball_position(ship_id, DVec3::new(0.0, 2.0e9, 0.0)).await;

    let jump_out = common::borrow_wire_harness(&ctx, &mut sess)
        .call_exchange(
            "voidSpaceMgr",
            None,
            "VoidSpacePlayerJump",
            &[PyRep::Integer(filament_item_id), PyRep::Integer(5001)],
            &kw,
        )
        .await;
    let jump_rep = jump_out.result.expect("VoidSpacePlayerJump via cargo filament");

    assert_eq!(
        jump_rep.dict_get("solarSystemID"),
        Some(&PyRep::Integer(VOID_SPACE_SYS_ID as i64))
    );
    assert_eq!(
        jump_rep.dict_get("originSolarSystemID"),
        Some(&PyRep::Integer(JITA_SYS_ID as i64))
    );
    assert_eq!(
        jump_rep.dict_get("voidSpaceJump"),
        Some(&PyRep::Bool(true))
    );
    assert_eq!(
        jump_rep.dict_get("contentID"),
        Some(&PyRep::Integer(filament_item_id))
    );

    // Verify OnVoidSpaceEntered notification
    let (_, entered_args) = jump_out
        .notifications
        .iter()
        .find(|(ev, _)| ev == "OnVoidSpaceEntered")
        .expect("OnVoidSpaceEntered notification must be emitted");
    assert_eq!(entered_args.len(), 1);
    assert_eq!(
        entered_args[0].dict_get("content_id"),
        Some(&PyRep::Integer(filament_item_id))
    );
    assert_eq!(
        entered_args[0].dict_get("nebula_graphic_id"),
        Some(&PyRep::Integer(25_126))
    );

    // Verify filament consumed from cargo
    assert!(
        ctx.db.with_snapshot(|snap| !snap.items.contains_key(&filament_item_id)),
        "Filament must be consumed on jump"
    );

    // Verify session updated, Jita Local chat membership removed, and fitted Dogma kinematics preserved on Void Space ball
    assert_eq!(sess.solar_system_id, Some(VOID_SPACE_SYS_ID));
    ctx.db.with_snapshot(|s| {
        assert!(!s.chat_channels.get("solarsystemid2:30000142").is_some_and(|c| c.members.contains(&char_id)), "Removed from Jita Local on Void Space entry");
        assert!(!s.chat_channels.contains_key("solarsystemid2:32000002"), "Void Space has no Local chat channel");
    });
    let raw_vel = ctx.sde.types[&621].default_attributes[&37];
    let raw_in = ctx.sde.types[&621].default_attributes[&70];
    let fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).expect("fitted Caracal");
    let (fit_vel, fit_in) = (fit.ship.get_attribute(37, &ctx.sde), fit.ship.get_attribute(70, &ctx.sde));
    assert!((fit_vel - raw_vel).abs() > 1.0 && (fit_in - raw_in).abs() > 0.01, "Nanofiber II modifies maxVelocity & agility from raw hull");

    let void_handle = ctx.systems.get_or_spawn(VOID_SPACE_SYS_ID);
    let (_, vb) = void_handle
        .get_ball_snapshot(ship_id)
        .await
        .expect("get void ship snapshot")
        .expect("Ship ball must exist in Void Space");
    assert!((vb.max_velocity - fit_vel).abs() < 1e-3 && (vb.inertia - fit_in).abs() < 1e-4, "Void Space ball preserves fitted Dogma kinematics");
    assert!(
        void_handle
            .get_ball_snapshot(888_001)
            .await
            .expect("get exit gate snapshot")
            .is_some(),
        "Exit gate 888001 must exist in Void Space"
    );

    // 6. ClientIsReady RPC & R-VOID-BOUNDARY-02: Void Space ship at 100 km from [0,0,0] takes 0 Abyssal boundary damage
    let ready_rep = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("voidSpaceMgr", None, "ClientIsReady", &[], &kw)
        .await;
    assert_eq!(ready_rep.dict_get("ready"), Some(&PyRep::Bool(true)));
    let _ = void_handle.set_ball_position(ship_id, DVec3::new(100_000.0, 0.0, 0.0)).await;
    let pre_void_hp = void_handle
        .get_combat_state(ship_id)
        .await
        .expect("get void combat state")
        .expect("void combat state present")
        .structure_hp;
    for _ in 0..5 {
        let sde = ctx.sde.clone();
        let db = ctx.db.clone();
        void_handle
            .test_with_ballpark_mut_async(move |bp| {
                eve_server::services::pve_special_sites_abyssal::step_abyssal_hazards_and_pylons_in_ballpark(bp, Some(&sde), Some(&db), VOID_SPACE_SYS_ID);
            })
            .await;
    }
    assert_eq!(
        void_handle
            .get_combat_state(ship_id)
            .await
            .expect("get void combat state")
            .expect("void combat state present")
            .structure_hp,
        pre_void_hp,
        "Void Space ship at 100km takes 0 Abyssal boundary damage"
    );
    let _ = void_handle.set_ball_position(ship_id, DVec3::ZERO).await;

    // 7. Exit gate activation returns to origin solar system, restores Local chat, and preserves fitted Dogma kinematics
    let exit_rep = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("voidSpaceMgr", None, "VoidSpaceEndGateActivation", &[PyRep::Integer(888_001)], &kw)
        .await;
    assert_eq!(exit_rep.dict_get("solarSystemID"), Some(&PyRep::Integer(JITA_SYS_ID as i64)));
    assert_eq!(sess.solar_system_id, Some(JITA_SYS_ID));
    assert!(ctx.db.with_snapshot(|s| s.chat_channels["solarsystemid2:30000142"].members.contains(&char_id)), "Restored to Jita Local chat on Void Space exit");
    let (_, jb) = jita_handle
        .get_ball_snapshot(ship_id)
        .await
        .expect("get Jita ship snapshot")
        .expect("Ship ball restored in Jita");
    assert!((jb.max_velocity - fit_vel).abs() < 1e-3 && (jb.inertia - fit_in).abs() < 1e-4, "Returned Jita ball preserves fitted Dogma kinematics");

    // 8. Verify V24 Warp Matrix / Void filament 62_448 (group 4145) vs Needlejack 53_977 (group 4041), and verify Void Space expiry evacuates cleanly without stranding
    assert_eq!(ctx.sde.types.get(&62_448).map(|t| t.group_id), Some(4145), "QA Void Filament 62448 is SDE group 4145 (Warp Matrix Filaments)");
    assert_eq!(ctx.sde.types.get(&53_977).map(|t| t.group_id), Some(4041), "Noise-5 53977 is SDE group 4041 (Jump Filaments), not Void Space");
    let void_fil_iid = 200_000_602_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(void_fil_iid, eve_db::InventoryItemRecord {
            item_id: void_fil_iid, type_id: 62_448, owner_id: char_id, location_id: ship_id, flag: eve_db::InventoryFlag::Cargo, quantity: 2, singleton: false, ..Default::default()
        });
    });
    let _ = jita_handle.set_ball_position(ship_id, DVec3::new(0.0, 2.0e9, 0.0)).await;
    let jump_rep2 = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("voidSpaceMgr", None, "VoidSpacePlayerJump", &[PyRep::Integer(void_fil_iid), PyRep::Integer(5002)], &kw)
        .await;
    assert_eq!(jump_rep2.dict_get("solarSystemID"), Some(&PyRep::Integer(VOID_SPACE_SYS_ID as i64)));
    assert_eq!(sess.solar_system_id, Some(VOID_SPACE_SYS_ID));
    eve_server::services::pve_special_sites::with_abyssal_state(&ctx, |st| {
        if let Some(vs) = st.void_space_sessions.get_mut(&char_id) {
            vs.expires_at_sec = ctx.now_unix().saturating_sub(1);
        }
    });
    let exp_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("voidSpaceMgr", None, "VoidSpaceEndGateActivation", &[PyRep::Integer(888_001)], &kw)
        .await
        .expect_err("Expired Void Space gate returns PocketCollapsed");
    assert_eq!(exp_err.code, "PocketCollapsed");
    assert_eq!(sess.solar_system_id, Some(JITA_SYS_ID), "Expired Void Space gate evacuates session back to Jita (not stranded in 32000002)");
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&char_id].solar_system_id), JITA_SYS_ID, "DB solar_system_id evacuated to Jita");
    assert!(
        jita_handle
            .get_ball_snapshot(ship_id)
            .await
            .expect("get Jita ship snapshot")
            .is_some(),
        "Evacuated ship ball spawned in Jita"
    );

    let _ = jita_handle.set_ball_position(ship_id, DVec3::new(0.0, 2.0e9, 0.0)).await;
    ctx.advance_secs(15);
    let _ = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("voidSpaceMgr", None, "VoidSpacePlayerJump", &[PyRep::Integer(void_fil_iid)], &kw)
        .await;
    ctx.advance_secs(1_205); // at 20m (< 30m ENCOUNTER_LIFE_TIME = 1800s), Void Space session is still active
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&char_id].solar_system_id), VOID_SPACE_SYS_ID, "Void Space session remains active before 1800s ENCOUNTER_LIFE_TIME");
    ctx.advance_secs(600); // past 1800s ENCOUNTER_LIFE_TIME, background cluster tick expiry sweep evacuates pilot cleanly to Jita
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&char_id].solar_system_id), JITA_SYS_ID, "Background Void Space expiry sweep evacuates pilot to Jita");
    assert!(
        jita_handle
            .get_ball_snapshot(ship_id)
            .await
            .expect("get Jita ship snapshot")
            .is_some(),
        "Background Void Space expiry spawns ship ball in Jita"
    );
    let _ = common::borrow_wire_harness(&ctx, &mut sess)
        .call("voidSpaceMgr", None, "VoidSpaceEndGateActivation", &[PyRep::Integer(888_001)], &kw)
        .await
        .expect_err("Post-sweep VoidSpaceEndGateActivation syncs stale session");
    assert_eq!(sess.solar_system_id, Some(JITA_SYS_ID), "Stale session synced back to Jita");
}

#[tokio::test]
async fn test_pochven_travel_conduits_filaments_and_gates() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_602_i64;

    let mut sess = SessionState::new(886_002);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
        .await;
    ctx.advance_secs(11);

    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("pilot character");
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = POCHVEN_SYS_ID;
        ch.active_ship_id = ship_id;
        ch.standings.insert(TRIGLAVIAN_FACTION_ID, 0.5); // Low standing < 1.0
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 621,
                owner_id: char_id,
                location_id: POCHVEN_SYS_ID as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    sess.station_id = None;
    sess.structure_id = None;
    sess.solar_system_id = Some(POCHVEN_SYS_ID);
    sess.ship_id = Some(ship_id);

    let poch_handle = ctx.systems.get_or_spawn(POCHVEN_SYS_ID);
    let _ = poch_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 250.0,
            inertia: 0.5,
        })
        .await;

    // 1. Capital ship cannot jump Pochven stargate
    let dread_ship_id = 100_000_603_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            dread_ship_id,
            eve_db::InventoryItemRecord {
                item_id: dread_ship_id,
                type_id: 19720,
                owner_id: char_id,
                location_id: POCHVEN_SYS_ID as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = dread_ship_id;
        }
    });
    sess.ship_id = Some(dread_ship_id);
    let _ = poch_handle
        .spawn_ball(Ball {
            id: dread_ship_id,
            type_id: 19720, // Revelation Dreadnought (group 485 capital)
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            radius: 500.0,
            mass: 1_200_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 100.0,
            inertia: 0.1,
        })
        .await;
    let poch_bind = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("beyonce", None, "MachoBindObject", &[PyRep::Integer(POCHVEN_SYS_ID as i64), PyRep::None], &kw)
        .await;
    let poch_beyonce = extract_bound_id_from_wire_rep(&poch_bind).expect("beyonce bound id");
    let cap_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "beyonce",
            Some(poch_beyonce),
            "CmdStargateJump",
            &[PyRep::Integer(50_016_520)],
            &kw,
        )
        .await
        .expect_err("Capital ship jumping Pochven gate must fail");
    assert_eq!(cap_err.code, "CapitalShipCannotJumpStargate");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
        }
    });
    sess.ship_id = Some(ship_id);

    // 2. Pochven Border / Internal conduit jump allowed with low standing
    let gate_nalvula = 50_016_518_i64; // Otela -> Nalvula (30001445)
    let gpos = ctx.sde.jumps.get(&gate_nalvula).map(|j| j.position).unwrap_or(DVec3::ZERO);
    let _ = poch_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: gpos + DVec3::new(100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 250.0,
            inertia: 0.5,
        })
        .await;
    ctx.advance_secs(15);
    let jump_rep = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok(
            "beyonce",
            Some(poch_beyonce),
            "CmdStargateJump",
            &[PyRep::Integer(gate_nalvula)],
            &kw,
        )
        .await;
    assert_eq!(
        jump_rep.dict_get("solarSystemID").and_then(|v| v.as_i64()),
        Some(30_001_445)
    );

    // 3. Clade Home gate jump requires standing >= 6.0
    // Move ship back near Kino gate in Otela
    let home_gate = 50_016_520_i64; // Otela -> Kino (30001372)
    let hpos = ctx.sde.jumps.get(&home_gate).map(|j| j.position).unwrap_or(DVec3::ZERO);
    let return_pos = hpos + DVec3::new(100.0, 0.0, 0.0);
    if let Some(nalvula_h) = ctx.systems.get_handle(30_001_445) {
        let _ = nalvula_h.remove_ball(ship_id).await;
    }
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = POCHVEN_SYS_ID;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.location_id = POCHVEN_SYS_ID as i64;
        }
        snap.item_positions.insert(ship_id, return_pos.to_array());
    });
    sess.solar_system_id = Some(POCHVEN_SYS_ID);
    let _ = poch_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: return_pos,
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 250.0,
            inertia: 0.5,
        })
        .await;
    let poch_rebind = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("beyonce", None, "MachoBindObject", &[PyRep::Integer(POCHVEN_SYS_ID as i64), PyRep::None], &kw)
        .await;
    let poch_beyonce = extract_bound_id_from_wire_rep(&poch_rebind)
        .expect("rebind beyonce in Otela after manual return");
    ctx.advance_secs(15);
    let low_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call(
            "beyonce",
            Some(poch_beyonce),
            "CmdStargateJump",
            &[PyRep::Integer(home_gate)],
            &kw,
        )
        .await
        .expect_err("Pochven home gate jump with standing < 6.0 must fail");
    assert_eq!(low_err.code, "SystemCheck_JumpFailed_StandingsTooLow");

    // Grant standing >= 6.0 and verify jump succeeds into Kino
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters
            .get_mut(&char_id)
            .expect("pilot character")
            .standings
            .insert(TRIGLAVIAN_FACTION_ID, 7.0);
    });
    ctx.advance_secs(15);
    let home_rep = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok(
            "beyonce",
            Some(poch_beyonce),
            "CmdStargateJump",
            &[PyRep::Integer(home_gate)],
            &kw,
        )
        .await;
    assert_eq!(
        home_rep.dict_get("solarSystemID").and_then(|v| v.as_i64()),
        Some(KINO_SYS_ID as i64)
    );

    // 4. Pochven filament rules: exit filament from Pochven to Empire
    let exit_fil_id = 200_000_602_i64;
    let fleet_id = 888_002_i64;
    if let Some(kino_h) = ctx.systems.get_handle(KINO_SYS_ID) {
        let _ = kino_h.remove_ball(ship_id).await;
    }
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = POCHVEN_SYS_ID;
        }
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            sh.location_id = POCHVEN_SYS_ID as i64;
        }
        snap.item_positions.insert(ship_id, [50_000_000.0, 50_000_000.0, 50_000_000.0]);
        snap.fleets.insert(
            fleet_id,
            eve_db::FleetRecord {
                fleet_id,
                boss_id: char_id,
                members: vec![char_id],
                ..Default::default()
            },
        );
        snap.items.insert(
            exit_fil_id,
            eve_db::InventoryItemRecord {
                item_id: exit_fil_id,
                type_id: 56_065, // Devana Pochven K-space Exit Filament
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    sess.solar_system_id = Some(POCHVEN_SYS_ID);
    let _ = poch_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: DVec3::new(50_000_000.0, 50_000_000.0, 50_000_000.0),
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 250.0,
            inertia: 0.5,
        })
        .await;
    let _ = poch_handle.set_movement_mode(ship_id, MovementMode::Stop).await;
    let _ = poch_handle
        .set_ball_position(ship_id, DVec3::new(50_000_000.0, 50_000_000.0, 50_000_000.0))
        .await;
    ctx.advance_secs(11);
    let fil_res = common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok(
            "randomJumpMgr",
            None,
            "ActivateRandomJumpFilament",
            &[PyRep::Integer(exit_fil_id)],
            &kw,
        )
        .await;
    let exit_dest = fil_res
        .dict_get("solarSystemID")
        .and_then(|v| v.as_i64())
        .expect("exit solarSystemID");
    let exit_reg = ctx
        .sde
        .solar_systems
        .get(&(exit_dest as u32))
        .map(|s| s.region_id)
        .expect("exit solar system region");
    assert_ne!(exit_reg, 10_000_070, "Exit filament must take pilot out of Pochven");
}


pub(crate) mod warp_vector_bookmarks {
    #[allow(unused_imports)]
    use super::*;

// Integration tests for Warp Vector mechanics.


use crate::common;
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use glam::DVec3;
use std::collections::HashMap;

const JITA_SYS_ID: u32 = 30_000_142; // Jita (Empire K-space)

#[tokio::test]
async fn test_warp_vector_mechanics_and_celestial_bookmark_targets() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_604_i64;
    let vector_beacon_id = 700_000_801_i64;
    let other_ship_id = 700_000_802_i64;
    let far_beacon_id = 700_000_803_i64;

    let mut sess = SessionState::new(886_003);
    common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    common::borrow_wire_harness(&ctx, &mut sess)
        .call_ok("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
        .await;
    ctx.advance_secs(11);

    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).expect("pilot character");
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = JITA_SYS_ID;
        ch.active_ship_id = ship_id;
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter frigate
                owner_id: char_id,
                location_id: JITA_SYS_ID as i64,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    sess.station_id = None;
    sess.structure_id = None;
    sess.solar_system_id = Some(JITA_SYS_ID);
    sess.ship_id = Some(ship_id);

    // 1. Docked check
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(60_003_760);
        }
    });
    sess.station_id = Some(60_003_760);
    let docked_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("warpVectorMgr", None, "UseVector", &[PyRep::Integer(1)], &kw)
        .await
        .expect_err("UseVector while docked must fail");
    assert_eq!(docked_err.code, "ShipDocked");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
        }
    });
    sess.station_id = None;

    // 2. Spawn ship ball in Jita
    let jita_handle = ctx.systems.get_or_spawn(JITA_SYS_ID);
    let _ = jita_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            radius: 30.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 300.0,
            inertia: 1.0,
        })
        .await;

    // 3. Own ship target rejected
    let self_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("warpVectorMgr", None, "UseVector", &[PyRep::Integer(ship_id)], &kw)
        .await
        .expect_err("Targeting own ship must fail");
    assert_eq!(self_err.code, "InvalidArgument");

    // 4. Warp scrambled rejected
    jita_handle.try_add_mobile_warp_disruptor(999_001, DVec3::ZERO, 20_000.0);
    let scram_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("warpVectorMgr", None, "UseVector", &[PyRep::Integer(123)], &kw)
        .await
        .expect_err("UseVector while scrambled must fail");
    assert_eq!(scram_err.code, "WarpScrambled");
    jita_handle.try_remove_warp_bubble(999_001);

    // 5. Non-inventory / space ball IDs (missing ID, ship ball, container ball) rejected with InvalidVectorItem
    let missing_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("warpVectorMgr", None, "UseVector", &[PyRep::Integer(999_999_999)], &kw)
        .await
        .expect_err("Non-existent vector item must fail");
    assert_eq!(missing_err.code, "InvalidVectorItem");

    let _ = jita_handle
        .spawn_ball(Ball {
            id: other_ship_id,
            type_id: 587, // Rifter (category 6)
            position: DVec3::new(5_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            radius: 30.0,
            mass: 1_000_000.0,
            mode: MovementMode::Stop,
            speed_fraction: 0.0,
            max_velocity: 300.0,
            inertia: 1.0,
        })
        .await;
    let ship_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("warpVectorMgr", None, "UseVector", &[PyRep::Integer(other_ship_id)], &kw)
        .await
        .expect_err("Space ship ball must fail with InvalidVectorItem");
    assert_eq!(ship_err.code, "InvalidVectorItem");

    let _ = jita_handle
        .spawn_ball(Ball {
            id: far_beacon_id,
            type_id: 23,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            radius: 50.0,
            mass: 1_000.0,
            mode: MovementMode::Rigid,
            speed_fraction: 0.0,
            max_velocity: 0.0,
            inertia: 1.0,
        })
        .await;
    let ball_err = common::borrow_wire_harness(&ctx, &mut sess)
        .call("warpVectorMgr", None, "UseVector", &[PyRep::Integer(far_beacon_id)], &kw)
        .await
        .expect_err("Non-inventory space ball must fail with InvalidVectorItem");
    assert_eq!(ball_err.code, "InvalidVectorItem");

    // 6. Valid Warp Vector Data item (77_825) in ship cargo initiates authentic warp relative to star
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            vector_beacon_id,
            eve_db::InventoryItemRecord {
                item_id: vector_beacon_id,
                type_id: 77_825, // Warp Vector Data (group 4599)
                owner_id: char_id,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
    });

    let vec_out = common::borrow_wire_harness(&ctx, &mut sess)
        .call_exchange("warpVectorMgr", None, "UseVector", &[PyRep::Integer(vector_beacon_id)], &kw)
        .await;
    let vec_res = vec_out.result.expect("UseVector with cargo Warp Vector Data");
    assert_eq!(vec_res.dict_get("vectorItemID"), Some(&PyRep::Integer(vector_beacon_id)));
    assert_eq!(vec_res.dict_get("shipID"), Some(&PyRep::Integer(ship_id)));
    assert_eq!(vec_res.dict_get("consumed"), Some(&PyRep::Bool(true)));

    // Verify ship ball entered authentic warp movement mode without instant teleport
    let (_, ball_after_vec) = jita_handle
        .get_ball_snapshot(ship_id)
        .await
        .expect("get Jita ship snapshot")
        .expect("ship ball present");
    assert_eq!(
        ball_after_vec.position,
        DVec3::ZERO,
        "Ship must not instantly teleport to destination"
    );
    match ball_after_vec.mode {
        MovementMode::Warp { destination, .. } => {
            assert!(
                destination.length() >= 150_000.0,
                "Ship warp destination must be at least 150 km from ship"
            );
        }
        ref other => panic!("Ship ball must be in Warp movement mode, got: {other:?}"),
    }

    // OnWarpStarted is client_local and must not be emitted by the server
    assert!(
        !vec_out.notifications.iter().any(|(ev, _)| ev == "OnWarpStarted"),
        "OnWarpStarted is client_local and must not be emitted by server"
    );
}
}
