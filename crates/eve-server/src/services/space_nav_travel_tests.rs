//! Unit tests for `space_nav_travel` (structure tethering, jump drive planning/fuel/fatigue, jump timers, destiny movement commands, and cloak/MJFG sync).

#![forbid(unsafe_code)]

use super::*;
use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::types::UpwellStructureRecord;
use eve_db::{BookmarkRecord, InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn put_item(
    snap: &mut eve_db::WorldStateSnapshot,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) -> i64 {
    snap.items.insert(
        item_id,
        InventoryItemRecord {
            item_id,
            type_id,
            owner_id,
            location_id,
            flag,
            quantity,
            singleton,
            version: 1,
            ..Default::default()
        },
    );
    item_id
}

fn clone_type_with(
    sde: &mut Arc<SdeRegistry>,
    base_tid: u32,
    new_tid: u32,
    group_id: u32,
    category_id: u32,
    volume: f64,
    capacity: f64,
    attrs: &[(u16, f64)],
) {
    let reg = Arc::make_mut(sde);
    let mut rec: InvType = reg.types.values().next().cloned().expect("base sde type");
    if let Some(b) = reg.types.get(&base_tid) {
        rec = b.clone();
    }
    rec.type_id = new_tid;
    rec.group_id = group_id;
    rec.category_id = category_id;
    rec.name = format!("TestType_{new_tid}");
    rec.volume = volume;
    rec.capacity = capacity;
    rec.default_attributes.clear();
    for &(k, v) in attrs {
        rec.default_attributes.insert(k, v);
    }
    reg.types.insert(new_tid, rec);
}

fn make_session(char_id: i64, corp_id: i64, sys_id: Option<u32>, ship_id: Option<i64>) -> SessionState {
    let mut s = SessionState::new(740);
    s.user_id = Some(50);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = sys_id;
    s.ship_id = ship_id;
    s
}

fn bound_sys(sys_id: u32) -> BoundObjectEntry {
    BoundObjectEntry {
        bound_id: 1,
        session_id: 740,
        user_id: 50,
        character_id: 96_201,
        service: "beyonce".to_string(),
        object_id: sys_id as i64,
        oid_str: format!("N=1:{sys_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    }
}

fn make_ship_ball(ship_id: i64, type_id: u32, _corp_id: i64, pos: DVec3) -> Ball {
    Ball {
        id: ship_id,
        type_id,
        position: pos,
        velocity: DVec3::new(50.0, 0.0, 0.0),
        max_velocity: 300.0,
        inertia: 2.0,
        mass: 1_200_000.0,
        radius: 40.0,
        speed_fraction: 0.5,
        mode: MovementMode::Stop,
    }
}

#[tokio::test]
async fn sync_tether_repairs_ship_and_breaks_on_pvp_or_scram_or_range() {
    let mut ctx = test_ctx();
    let sys_id = 30000142;
    let corp_id = 98_333_001;
    let char_id = 96_201;
    let ship_id = 78_201;
    let struct_id = 1_040_333_001;
    let struct_tid = 35832;

    if let Some(tid) = attr_id_by_name(&ctx, "tetheringRange") {
        clone_type_with(&mut ctx.sde, struct_tid, struct_tid, 1657, 65, 800_000.0, 0.0, &[(tid, 15_000.0)]);
    }

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.corporation_id = corp_id;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        put_item(snap, ship_id, 588, char_id, i64::from(sys_id), InventoryFlag::Hangar, 1, true);
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: struct_tid,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Astrahus".to_string(),
                state: "ShieldVulnerable".to_string(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                position: [0.0, 0.0, 0.0],
                shield_hp: 500_000.0,
                armor_hp: 500_000.0,
                hull_hp: 500_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let ball = make_ship_ball(ship_id, 588, corp_id, DVec3::new(3_000.0, 0.0, 0.0));
    let _ = sys_h.spawn_ball(ball).await;
    if let Ok(Some(mut cs)) = sys_h.get_combat_state(ship_id).await {
        cs.shield_hp = 200.0;
        cs.max_shield_hp = 1000.0;
        cs.armor_hp = 200.0;
        cs.max_armor_hp = 1000.0;
        cs.structure_hp = 200.0;
        cs.max_structure_hp = 1000.0;
        cs.capacitor = 100.0;
        cs.max_capacitor = 400.0;
        let _ = sys_h.set_combat_state(ship_id, cs).await;
    }

    // 1. Eligible tether heals 25% of each HP pool
    sync_tether(&ctx, char_id, sys_id, ship_id).await;
    let healed = sys_h.get_combat_state(ship_id).await.expect("snap").expect("cs");
    assert!(healed.is_tethered);
    assert!((healed.shield_hp - 450.0).abs() < 1e-3);
    assert!((healed.armor_hp - 450.0).abs() < 1e-3);
    assert!((healed.structure_hp - 450.0).abs() < 1e-3);
    assert!((healed.capacitor - 200.0).abs() < 1e-3);

    // 2. Active jump cooldown timer breaks tether
    let now_u = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().jump_cooldown_until_unix = now_u + 45;
    });
    sync_tether(&ctx, char_id, sys_id, ship_id).await;
    let unteth = sys_h.get_combat_state(ship_id).await.expect("snap").expect("cs");
    assert!(!unteth.is_tethered);

    // Clear jump timer, move out of range -> untethered
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().jump_cooldown_until_unix = 0;
    });
    sys_h.try_remove_ball(ship_id);
    let _ = sys_h
        .spawn_ball_with_combat(
            make_ship_ball(ship_id, 588, corp_id, DVec3::new(500_000.0, 0.0, 0.0)),
            healed,
        )
        .await;
    sync_tether(&ctx, char_id, sys_id, ship_id).await;
    let unteth2 = sys_h.get_combat_state(ship_id).await.expect("snap").expect("cs");
    assert!(!unteth2.is_tethered);
}

#[test]
fn jump_drive_planning_fuel_fatigue_and_timers() {
    let mut ctx = test_ctx();
    let mut low_systems: Vec<u32> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.security_status < 0.45 && s.solar_system_id < 31_000_000 && s.region_id != 10_000_070)
        .map(|s| s.solar_system_id)
        .collect();
    low_systems.sort_unstable();
    let cur_sys = low_systems[0];
    let dst_sys = low_systems
        .iter()
        .copied()
        .find(|&sid| sid != cur_sys && distance_ly(&ctx, cur_sys, sid) > 0.2 && distance_ly(&ctx, cur_sys, sid) <= 6.0)
        .expect("nearby lowsec system");
    let high_sys = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.security_status >= HIGH_SEC_THRESHOLD && s.solar_system_id < 31_000_000)
        .map(|s| s.solar_system_id)
        .expect("highsec system");

    let iso_tid = 17887;
    let blops_tid = 99_801;
    let jf_tid = 99_802;
    let carrier_tid = 99_803;
    let can_jump = attr_id_by_name(&ctx, "canJump").unwrap_or(866);
    let jd_range = attr_id_by_name(&ctx, "jumpDriveRange").unwrap_or(868);
    let jd_amount = attr_id_by_name(&ctx, "jumpDriveConsumptionAmount").unwrap_or(869);
    let jd_type = attr_id_by_name(&ctx, "jumpDriveConsumptionType").unwrap_or(867);
    let no_high = attr_id_by_name(&ctx, "disallowInHighSec").unwrap_or(1228);

    clone_type_with(
        &mut ctx.sde,
        22474,
        blops_tid,
        898,
        6,
        15_000.0,
        500.0,
        &[
            (can_jump, 1.0),
            (jd_range, 8.0),
            (jd_amount, 20.0),
            (jd_type, f64::from(iso_tid)),
            (no_high, 1.0),
        ],
    );
    clone_type_with(
        &mut ctx.sde,
        28844,
        jf_tid,
        902,
        6,
        500_000.0,
        50_000.0,
        &[(can_jump, 1.0), (jd_range, 10.0), (jd_amount, 50.0), (jd_type, f64::from(iso_tid))],
    );
    clone_type_with(
        &mut ctx.sde,
        23757,
        carrier_tid,
        547,
        6,
        1_000_000.0,
        10_000.0,
        &[(can_jump, 1.0), (jd_range, 7.0), (jd_amount, 100.0), (jd_type, f64::from(iso_tid))],
    );
    clone_type_with(&mut ctx.sde, 34, iso_tid, 423, 4, 0.05, 0.0, &[]);

    assert!((ship_fatigue_reduction_bonus(&ctx, blops_tid) - 0.75).abs() < 1e-6);
    assert!((ship_fatigue_reduction_bonus(&ctx, jf_tid) - 0.90).abs() < 1e-6);
    assert!((ship_fatigue_reduction_bonus(&ctx, carrier_tid) - 0.0).abs() < 1e-6);

    let char_id = 96_301;
    let ship_id = 78_301;

    // Wormhole & Zarzakh & HighSec & NoJumpDrive checks
    assert_eq!(plan_jump_drive(&ctx, char_id, blops_tid, cur_sys, 31000001).unwrap_err().code, "JumpDriveForbiddenInWormholeSpace");
    assert_eq!(plan_jump_drive(&ctx, char_id, blops_tid, cur_sys, 30100000).unwrap_err().code, "JumpDriveForbiddenInZarzakh");
    assert_eq!(plan_jump_drive(&ctx, char_id, 588, cur_sys, dst_sys).unwrap_err().code, "ShipHasNoJumpDrive");
    assert_eq!(plan_jump_drive(&ctx, char_id, blops_tid, cur_sys, high_sys).unwrap_err().code, "JumpDriveHighSecForbidden");

    // Valid jump plan & fuel consumption
    let plan = plan_jump_drive(&ctx, char_id, blops_tid, cur_sys, dst_sys).expect("plan ok");
    assert!(plan.fuel_units > 0);
    assert!((plan.fatigue_multiplier - 0.25).abs() < 1e-6);

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        put_item(snap, ship_id, blops_tid, char_id, i64::from(cur_sys), InventoryFlag::Hangar, 1, true);
        put_item(
            snap,
            78_302,
            iso_tid,
            char_id,
            ship_id,
            InventoryFlag::SpecializedFuelBay,
            plan.fuel_units + 50,
            false,
        );
    });
    consume_jump_fuel(&ctx, ship_id, &plan).expect("fuel consumed");
    let rem_fuel: i32 = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.location_id == ship_id && i.type_id == iso_tid)
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(rem_fuel, 50);

    // Fatigue & timers RPC
    assert!(check_jump_activation(&ctx, char_id).is_ok());
    let (cd, fat) = apply_jump_fatigue(&ctx, char_id, plan.distance_ly);
    assert!(cd > 0.0 && fat >= cd);
    assert!(check_jump_activation(&ctx, char_id).is_err());

    let sess = make_session(char_id, 98000001, Some(cur_sys), Some(ship_id));
    let timers = handle_get_jump_timers(&ctx, &sess, &[PyRep::Integer(char_id)]).expect("timers ok");
    let PyRep::Tuple(parts) = timers else {
        panic!("expected 3-Tuple");
    };
    assert_eq!(parts.len(), 3);
    assert!(parts[0].as_i64().is_some_and(|t| t > 0));
    assert!(parts[1].as_i64().is_some_and(|t| t > 0));
    assert!(parts[2].as_i64().is_some_and(|t| t > 0));
}

#[tokio::test]
async fn destiny_movement_commands_update_ball_state_and_resolve_targets() {
    let ctx = test_ctx();
    let sys_id = 30000142;
    let char_id = 96_401;
    let ship_id = 78_401;
    let target_id = 78_402;
    let bm_id = 5_001;

    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(
            bm_id,
            BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_id,
                label: "SafeSpot".into(),
                solar_system_id: sys_id,
                x: 12_000.0,
                y: -4_000.0,
                z: 8_000.0,
                item_id: None,
                memo: "SafeSpot".into(),
                folder_id: None,
                is_shared: false,
            },
        );
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball(make_ship_ball(ship_id, 588, 98000001, DVec3::ZERO))
        .await;
    let _ = sys_h
        .spawn_ball(make_ship_ball(
            target_id,
            588,
            98000001,
            DVec3::new(30_000.0, 0.0, 0.0),
        ))
        .await;

    let bm_pos = resolve_system_target_position(&ctx, sys_id, char_id, bm_id)
        .await
        .expect("bookmark position resolved");
    assert!((bm_pos.x - 12_000.0).abs() < 1e-6);

    let sess = make_session(char_id, 98000001, Some(sys_id), Some(ship_id));
    let bound = bound_sys(sys_id);

    handle_cmd_goto_point(&ctx, &sess, Some(&bound), &[PyRep::Real(1000.0), PyRep::Real(2000.0), PyRep::Real(3000.0)])
        .await
        .expect("goto point ok");
    handle_cmd_goto_direction(&ctx, &sess, Some(&bound), &[PyRep::Real(0.0), PyRep::Real(1.0), PyRep::Real(0.0)])
        .await
        .expect("goto direction ok");
    handle_cmd_set_speed_fraction(&ctx, &sess, Some(&bound), &[PyRep::Real(0.75)])
        .await
        .expect("set speed ok");
    handle_cmd_orbit_or_follow(&ctx, &sess, Some(&bound), "CmdOrbit", &[PyRep::Integer(target_id), PyRep::Real(2500.0)])
        .await
        .expect("orbit ok");
    handle_cmd_orbit_or_follow(&ctx, &sess, Some(&bound), "CmdFollowBall", &[PyRep::Integer(target_id), PyRep::Real(500.0)])
        .await
        .expect("follow ok");
    handle_cmd_align_to(&ctx, &sess, Some(&bound), &[PyRep::Integer(target_id)], &HashMap::new())
        .await
        .expect("align ok");
    handle_cmd_stop(&ctx, &sess, Some(&bound))
        .await
        .expect("stop ok");

    let (_, final_ball) = sys_h.get_ball_snapshot(ship_id).await.expect("snap").expect("ball");
    assert!(matches!(final_ball.mode, MovementMode::Stop));
}

#[tokio::test]
async fn sync_ship_cloak_and_mjfg_from_fitting_updates_stealth_and_spool() {
    let mut ctx = test_ctx();
    let sys_id = 30000142;
    let char_id = 96_501;
    let ship_id = 78_501;
    let covert_cloak_tid = 11_578;
    let mjfg_tid = 83_485;

    clone_type_with(
        &mut ctx.sde,
        11_578,
        covert_cloak_tid,
        330,
        7,
        5.0,
        0.0,
        &[(20, 1.0), (1034, 1.0)], // covert ops cloak
    );
    clone_type_with(
        &mut ctx.sde,
        37_792,
        mjfg_tid,
        1533,
        7,
        10.0,
        0.0,
        &[(2066, 150.0)], // signatureRadiusBonus = +150% (2.5x)
    );

    let (cloak_item_id, mjfg_item_id) = ctx.db.with_mut_snapshot(|snap| {
        put_item(snap, ship_id, 588, char_id, i64::from(sys_id), InventoryFlag::Hangar, 1, true);
        let c_id = put_item(
            snap,
            78_502,
            covert_cloak_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot0,
            1,
            true,
        );
        let m_id = put_item(
            snap,
            78_503,
            mjfg_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot1,
            1,
            true,
        );
        snap.module_active_states.insert(c_id);
        snap.module_active_states.insert(m_id);
        (c_id, m_id)
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball(make_ship_ball(ship_id, 588, 98000001, DVec3::ZERO))
        .await;

    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, sys_id, ship_id).await;
    let cs = sys_h
        .get_combat_state(ship_id)
        .await
        .expect("ok")
        .expect("state");
    assert!(cs.is_cloaked);
    assert!(cs.mjfg_spool_remaining_s > 1.0);
    assert!(cs.signature_radius > 1.0);

    // Abyssal force-decloak clears active cloak state
    let abyss_sys = 32_000_001;
    let abyss_h = ctx.systems.get_or_spawn(abyss_sys);
    let _ = abyss_h
        .spawn_ball(make_ship_ball(ship_id, 588, 98000001, DVec3::ZERO))
        .await;
    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, abyss_sys, ship_id).await;
    let still_active = ctx.db.with_snapshot(|snap| {
        snap.module_active_states.contains(&cloak_item_id)
    });
    assert!(!still_active);
    let _ = mjfg_item_id;
}

#[tokio::test]
async fn cmd_stop_omits_duplicate_do_destiny_updates_on_live_tcp_session_only() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let char_id = 96_801;
    let ship_id = 78_801;

    let uid = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        let uid = ch.user_id;
        ch.character_id = char_id;
        ch.corporation_id = 98_000_001;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        put_item(
            snap,
            ship_id,
            587,
            char_id,
            i64::from(sys_id),
            InventoryFlag::None,
            1,
            true,
        );
        uid
    });
    ctx.db
        .acquire_online_lock(uid, 740, Some(char_id), false, ctx.now_unix())
        .expect("acquire_online_lock");
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball(make_ship_ball(ship_id, 587, 98_000_001, DVec3::ZERO))
        .await;
    let _ = sys_h.drain_observer_updates(ship_id).await;
    let _ = ctx.drain_notifications_for_char(char_id);

    let bound = bound_sys(sys_id);

    // 1. Live TCP session (`!session.address.is_empty()`): zero queued `DoDestinyUpdates` notifications,
    //    leaving the single authoritative `Stop` event in `observer_events` for `macho_listener`.
    let mut tcp_sess = make_session(char_id, 98_000_001, Some(sys_id), Some(ship_id));
    tcp_sess.user_id = Some(uid);
    tcp_sess.address = "127.0.0.1:54123".to_string();
    let _ = sys_h
        .set_movement_mode(
            ship_id,
            MovementMode::GotoDirection {
                direction: DVec3::X,
            },
        )
        .await;
    let _ = sys_h.drain_observer_updates(ship_id).await;

    handle_cmd_stop(&ctx, &tcp_sess, Some(&bound))
        .await
        .expect("CmdStop on TCP session");
    let tcp_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        !tcp_notifs.iter().any(|n| n.event == "DoDestinyUpdates"),
        "live TCP session must not emit duplicate DoDestinyUpdates alongside DoDestinyUpdate: {tcp_notifs:?}"
    );
    let (_, obs_evs, _) = sys_h.drain_observer_updates(ship_id).await.unwrap();
    assert!(obs_evs
        .iter()
        .any(|e| matches!(e, eve_destiny::DestinyEvent::Stop { ball_id } if *ball_id == ship_id)));

    // 2. Direct in-memory RPC session (`session.address.is_empty()`):
    //    - Repeating `CmdStop` while already stopped emits nothing (`#1078`).
    let mut direct_sess = make_session(char_id, 98_000_001, Some(sys_id), Some(ship_id));
    direct_sess.user_id = Some(uid);
    handle_cmd_stop(&ctx, &direct_sess, Some(&bound))
        .await
        .expect("idle CmdStop on direct session");
    let idle_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        !idle_notifs.iter().any(|n| n.event == "DoDestinyUpdates"),
        "CmdStop while already stopped must emit no DoDestinyUpdates: {idle_notifs:?}"
    );
    let (_, idle_obs_evs, _) = sys_h.drain_observer_updates(ship_id).await.unwrap();
    assert!(
        idle_obs_evs.is_empty(),
        "CmdStop while already stopped must emit no observer events: {idle_obs_evs:?}"
    );

    //    - Moving ship calling `CmdStop` on direct session emits `[SetSpeedFraction, Stop, SetBallVelocity]`.
    let _ = sys_h.set_speed_fraction(ship_id, 1.0).await;
    let _ = sys_h
        .set_movement_mode(
            ship_id,
            MovementMode::GotoDirection {
                direction: DVec3::X,
            },
        )
        .await;
    let _ = sys_h.drain_observer_updates(ship_id).await;
    handle_cmd_stop(&ctx, &direct_sess, Some(&bound))
        .await
        .expect("CmdStop on direct session while moving");
    let direct_notifs = ctx.drain_notifications_for_char(char_id);
    let stop_notif = direct_notifs
        .iter()
        .find(|n| n.event == "DoDestinyUpdates")
        .expect("direct session while moving emits DoDestinyUpdates");
    let Some(PyRep::List(batches)) = stop_notif.args.first() else {
        panic!("DoDestinyUpdates args[0] must be List: {:?}", stop_notif.args);
    };
    assert_eq!(
        batches.len(),
        1,
        "expected single (updates_list, wait_for_bubble) batch, got {batches:?}"
    );
    let PyRep::Tuple(batch_pair) = &batches[0] else {
        panic!("expected (updates_list, wait_for_bubble) tuple, got {:?}", batches[0]);
    };
    assert_eq!(batch_pair.len(), 2);
    assert_eq!(batch_pair[1], PyRep::Bool(false));
    let PyRep::List(entries) = &batch_pair[0] else {
        panic!("expected updates_list List, got {:?}", batch_pair[0]);
    };
    assert_eq!(
        entries.len(),
        3,
        "expected [SetSpeedFraction, Stop, SetBallVelocity], got {entries:?}"
    );
    let mut actions = Vec::new();
    let mut stamps = Vec::new();
    for entry in entries {
        let PyRep::Tuple(outer) = entry else {
            panic!("expected (stamp, action) tuple, got {entry:?}");
        };
        stamps.push(outer[0].as_i64().expect("integer stamp"));
        let PyRep::Tuple(act) = &outer[1] else {
            panic!("expected (name, args) tuple, got {:?}", outer[1]);
        };
        actions.push(act[0].as_str().expect("action string").to_string());
        let PyRep::Tuple(act_args) = &act[1] else {
            panic!("expected args tuple, got {:?}", act[1]);
        };
        assert_eq!(act_args[0].as_i64(), Some(ship_id));
        if act[0].as_str() == Some("SetSpeedFraction") {
            assert_eq!(act_args[1].as_f64(), Some(0.0));
        }
    }
    assert_eq!(actions, vec!["SetSpeedFraction", "Stop", "SetBallVelocity"]);
    assert!(
        stamps.windows(2).all(|w| w[0] == w[1]),
        "stop triple must share one stamp: {stamps:?}"
    );
}

#[tokio::test]
async fn sync_ship_cloak_from_fitting_preserves_combat_state_and_locks_without_spawn_ball() {
    let mut ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let char_id = 96_601i64;
    let ship_id = 78_601i64;
    let enemy_id = 78_602i64;
    let observer_id = 78_603i64;
    let cloak_tid = 99_871u32;

    let vel_attr = crate::services::space_navigation_advanced::max_velocity_cloak_attr_id(&ctx.sde)
        .unwrap_or(306);
    clone_type_with(
        &mut ctx.sde,
        11_370,
        cloak_tid,
        330,
        7,
        5.0,
        0.0,
        &[(vel_attr, 0.25), (560, 5.0)], // non-covert cloak: 0.25x speed, 5s recalibration
    );

    let cloak_item_id = ctx.db.with_mut_snapshot(|snap| {
        put_item(snap, ship_id, 588, char_id, i64::from(sys_id), InventoryFlag::Hangar, 1, true);
        let c_id = put_item(
            snap,
            78_610,
            cloak_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot0,
            1,
            true,
        );
        snap.module_active_states.insert(c_id);
        c_id
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let mut ship_b = make_ship_ball(ship_id, 588, 98_000_001, DVec3::ZERO);
    ship_b.max_velocity = 400.0;
    let _ = sys_h
        .spawn_ball_with_combat(
            ship_b,
            eve_destiny::CombatState {
                shield_hp: 123.0,
                max_shield_hp: 500.0,
                armor_hp: 210.0,
                max_armor_hp: 400.0,
                structure_hp: 290.0,
                max_structure_hp: 350.0,
                capacitor: 85.0,
                max_capacitor: 250.0,
                base_max_velocity: Some(400.0),
                ..eve_destiny::CombatState::default()
            },
        )
        .await;
    let _ = sys_h
        .spawn_ball(make_ship_ball(enemy_id, 588, 98_000_002, DVec3::new(3_000.0, 0.0, 0.0)))
        .await;
    let _ = sys_h
        .spawn_ball(make_ship_ball(observer_id, 588, 98_000_003, DVec3::new(1_000.0, 0.0, 0.0)))
        .await;

    // Seed active incoming/outgoing target locks before sync_ship_cloak_and_mjfg_from_fitting runs.
    sys_h
        .test_with_ballpark_mut_async(move |bp| {
            bp.target_locks.entry(ship_id).or_default().push(eve_destiny::TargetLock {
                target_id: enemy_id,
                lock_time_ms: 2_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            });
            bp.target_locks.entry(observer_id).or_default().push(eve_destiny::TargetLock {
                target_id: ship_id,
                lock_time_ms: 2_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            });
        })
        .await;
    let _ = sys_h.drain_observer_updates(observer_id).await;

    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, sys_id, ship_id).await;

    let (_, b_after) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let cs_after = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!((b_after.max_velocity - 100.0).abs() < 1e-6);
    assert!((cs_after.shield_hp - 123.0).abs() < 1e-6);
    assert!((cs_after.armor_hp - 210.0).abs() < 1e-6);
    assert!((cs_after.structure_hp - 290.0).abs() < 1e-6);
    assert!((cs_after.capacitor - 85.0).abs() < 1e-6);
    assert!(cs_after.is_cloaked);

    {
        let (outgoing_locked, incoming_locked) = sys_h
            .test_with_ballpark_async(move |bp| {
                (
                    bp.target_locks
                        .get(&ship_id)
                        .is_some_and(|l| l.iter().any(|t| t.target_id == enemy_id && t.locked)),
                    bp.target_locks
                        .get(&observer_id)
                        .is_some_and(|l| l.iter().any(|t| t.target_id == ship_id && t.locked)),
                )
            })
            .await;
        assert!(
            outgoing_locked,
            "outgoing target lock must survive cloak speed sync"
        );
        assert!(
            incoming_locked,
            "incoming target lock must survive cloak speed sync"
        );
    }

    let (_tick, obs_events, _) = sys_h.drain_observer_updates(observer_id).await.unwrap();
    assert!(
        obs_events.iter().any(|e| matches!(
            e,
            eve_destiny::DestinyEvent::SetMaxSpeed { ball_id, max_speed }
            if *ball_id == ship_id && (*max_speed - 100.0).abs() < 1e-6
        )),
        "cloak speed sync must emit SetMaxSpeed rather than RemoveBall+AddBalls2"
    );
    assert!(
        !obs_events.iter().any(|e| matches!(
            e,
            eve_destiny::DestinyEvent::RemoveBalls { ball_ids } if ball_ids.contains(&ship_id)
        )),
        "cloak speed sync must NOT emit RemoveBalls via spawn_ball"
    );

    // Deactivate cloak and verify baseline speed restored with SetMaxSpeed and damage still intact.
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.remove(&cloak_item_id);
    });
    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, sys_id, ship_id).await;
    let (_, b_decloaked) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let cs_decloaked = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!((b_decloaked.max_velocity - 400.0).abs() < 1e-6);
    assert!((cs_decloaked.shield_hp - 123.0).abs() < 1e-6);
    let (_tick, obs_events2, _) = sys_h.drain_observer_updates(observer_id).await.unwrap();
    assert!(obs_events2.iter().any(|e| matches!(
        e,
        eve_destiny::DestinyEvent::SetMaxSpeed { ball_id, max_speed }
        if *ball_id == ship_id && (*max_speed - 400.0).abs() < 1e-6
    )));
}

#[tokio::test]
async fn sync_ship_cloak_abyssal_force_decloak_pushes_updated_fit_projection_to_actor() {
    let mut ctx = test_ctx();
    let abyss_sys = 32_000_001;
    let char_id = 96_510;
    let ship_id = 78_510;
    let covert_cloak_tid = 11_578;

    clone_type_with(
        &mut ctx.sde,
        11_578,
        covert_cloak_tid,
        330,
        7,
        5.0,
        0.0,
        &[(20, 1.0), (1034, 1.0)],
    );

    let cloak_item_id = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .values()
            .next()
            .cloned()
            .expect("demo seed character");
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = abyss_sys;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        put_item(
            snap,
            ship_id,
            588,
            char_id,
            i64::from(abyss_sys),
            InventoryFlag::None,
            1,
            true,
        );
        let c_id = put_item(
            snap,
            78_511,
            covert_cloak_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot0,
            1,
            true,
        );
        snap.module_active_states.insert(c_id);
        c_id
    });

    let abyss_h = ctx.systems.get_or_spawn(abyss_sys);
    abyss_h
        .spawn_ball_with_combat(
            make_ship_ball(ship_id, 588, 98_000_001, DVec3::ZERO),
            eve_destiny::CombatState {
                is_cloaked: true,
                ..eve_destiny::CombatState::default()
            },
        )
        .await
        .expect("spawn ball");

    let rev_before = ctx
        .invalidate_and_push_fit(ship_id)
        .expect("initial cloak FitProjection pushed");
    let _ = abyss_h.get_ball_snapshot(ship_id).await;
    let proj_before = abyss_h
        .latest_fit_projection(ship_id)
        .expect("initial FitProjection stored in actor");
    assert_eq!(
        proj_before.modules.get(&cloak_item_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Active)
    );

    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, abyss_sys, ship_id).await;
    let _ = abyss_h.get_ball_snapshot(ship_id).await;

    assert!(!ctx
        .db
        .with_snapshot(|snap| snap.module_active_states.contains(&cloak_item_id)));
    let rev_after = ctx.current_fit_rev(ship_id);
    assert!(
        rev_after.0 > rev_before.0,
        "abyssal cloak strip must advance FitRev (before={}, after={})",
        rev_before.0,
        rev_after.0
    );
    let proj_after = abyss_h
        .latest_fit_projection(ship_id)
        .expect("abyssal cloak strip must push updated FitProjection to actor");
    assert_eq!(proj_after.rev, rev_after);
    assert!(
        !matches!(
            proj_after.modules.get(&cloak_item_id).map(|m| m.state),
            Some(eve_dogma::ModuleState::Active | eve_dogma::ModuleState::Overloaded)
        ),
        "stripped cloak must no longer be Active in actor FitProjection"
    );

    // Second pass when no active cloak exists in DB must be a no-op for FitRev.
    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, abyss_sys, ship_id).await;
    assert_eq!(
        ctx.current_fit_rev(ship_id),
        rev_after,
        "subsequent sync without active cloak strip must not churn FitRev"
    );
}

#[tokio::test]
async fn autopilot_warp_exit_speed_fraction_and_follow_noop_without_breaking_warp_or_validations() {
    let ctx = test_ctx();
    let sys_id = 30000142;
    let char_id = 96_520;
    let corp_id = 98_000_001;
    let ship_id = 78_520;
    let target_id = 78_521;

    let origin = DVec3::ZERO;
    let dest = DVec3::new(10_000_000.0, 0.0, 0.0);
    let target_pos = dest + DVec3::new(10_000.0, 0.0, 0.0);
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .spawn_ball(make_ship_ball(target_id, 588, corp_id, target_pos))
        .await
        .expect("spawn target");

    let sess = make_session(char_id, corp_id, Some(sys_id), Some(ship_id));
    let mut bound = bound_sys(sys_id);
    bound.character_id = char_id;

    // 1. Early WarpPhase::Decelerating (> 4.0 s remaining) still rejects both RPCs with ShipAlreadyInWarp.
    let mut early_ball = make_ship_ball(ship_id, 588, corp_id, dest - DVec3::new(1_000_000.0, 0.0, 0.0));
    early_ball.velocity = DVec3::new(1_000_000.0, 0.0, 0.0);
    early_ball.speed_fraction = 0.0;
    early_ball.mode = MovementMode::Warp {
        origin,
        destination: dest,
        warp_speed_au_s: 3.0,
        total_distance: dest.x,
        phase: eve_destiny::WarpPhase::Decelerating,
        elapsed_warp_time: 10.0,
    };
    sys_h.spawn_ball(early_ball).await.expect("spawn early decel ship");

    assert_eq!(
        handle_cmd_set_speed_fraction(&ctx, &sess, Some(&bound), &[PyRep::Real(1.0)])
            .await
            .unwrap_err()
            .code,
        "ShipAlreadyInWarp"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(
            &ctx,
            &sess,
            Some(&bound),
            "CmdFollowBall",
            &[PyRep::Integer(target_id), PyRep::Real(0.0)],
        )
        .await
        .unwrap_err()
        .code,
        "ShipAlreadyInWarp"
    );

    // 2. Final <= 4.0 s WarpPhase::Decelerating tail (client-vs-server warp-exit skew, #1439):
    //    V24 autopilot.py:559-562 calls CmdSetSpeedFraction(1.0) + CmdFollowBall(dest, 0.0).
    //    Both must succeed as pure no-ops without mutating active warp state, while bad args,
    //    CmdOrbit, and CmdStop remain strictly rejected.
    let tail_pos = dest - DVec3::new(300.0, 0.0, 0.0);
    let tail_vel = DVec3::new(300.0, 0.0, 0.0);
    let mut tail_ball = make_ship_ball(ship_id, 588, corp_id, tail_pos);
    tail_ball.velocity = tail_vel;
    tail_ball.speed_fraction = 0.0;
    tail_ball.mode = MovementMode::Warp {
        origin,
        destination: dest,
        warp_speed_au_s: 3.0,
        total_distance: dest.x,
        phase: eve_destiny::WarpPhase::Decelerating,
        elapsed_warp_time: 18.0,
    };
    sys_h.spawn_ball(tail_ball).await.expect("spawn tail decel ship");

    let sf_rep = handle_cmd_set_speed_fraction(&ctx, &sess, Some(&bound), &[PyRep::Real(1.0)])
        .await
        .expect("CmdSetSpeedFraction(1.0) must not throw ShipAlreadyInWarp during <= 4s warp-exit tail");
    assert!(matches!(sf_rep, PyRep::Integer(_)));

    let fb_rep = handle_cmd_orbit_or_follow(
        &ctx,
        &sess,
        Some(&bound),
        "CmdFollowBall",
        &[PyRep::Integer(target_id), PyRep::Real(0.0)],
    )
    .await
    .expect("CmdFollowBall must not throw ShipAlreadyInWarp during <= 4s warp-exit tail");
    assert!(matches!(fb_rep, PyRep::Integer(_)));

    // Warp state, position, velocity, and speed_fraction must remain completely untouched.
    let (_, after_noop) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(matches!(
        after_noop.mode,
        MovementMode::Warp {
            phase: eve_destiny::WarpPhase::Decelerating,
            ..
        }
    ));
    assert_eq!(after_noop.position, tail_pos);
    assert_eq!(after_noop.velocity, tail_vel);
    assert_eq!(after_noop.speed_fraction, 0.0);

    // Invalid inputs and non-approach RPCs remain rejected during the warp-exit tail.
    assert_eq!(
        handle_cmd_set_speed_fraction(&ctx, &sess, Some(&bound), &[PyRep::Real(-0.5)])
            .await
            .unwrap_err()
            .code,
        "InvalidSpeedFraction"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(
            &ctx,
            &sess,
            Some(&bound),
            "CmdFollowBall",
            &[PyRep::Integer(999_999_999), PyRep::Real(0.0)],
        )
        .await
        .unwrap_err()
        .code,
        "TargetNotFound"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(
            &ctx,
            &sess,
            Some(&bound),
            "CmdFollowBall",
            &[PyRep::Integer(target_id), PyRep::Real(-10.0)],
        )
        .await
        .unwrap_err()
        .code,
        "InvalidRange"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(
            &ctx,
            &sess,
            Some(&bound),
            "CmdOrbit",
            &[PyRep::Integer(target_id), PyRep::Real(2_500.0)],
        )
        .await
        .unwrap_err()
        .code,
        "ShipAlreadyInWarp"
    );
    assert_eq!(
        handle_cmd_stop(&ctx, &sess, Some(&bound))
            .await
            .unwrap_err()
            .code,
        "ShipAlreadyInWarp"
    );

    // 3. Once the server naturally completes WarpPhase::Decelerating -> Stop, the next
    //    autopilot cycle executes CmdSetSpeedFraction(1.0) + CmdFollowBall normally.
    for _ in 0..8 {
        sys_h.step_manual(1.0).await.unwrap();
        let (_, b) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if b.mode == MovementMode::Stop {
            break;
        }
    }
    let (_, landed) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(landed.mode, MovementMode::Stop, "warp must finish naturally to Stop");

    handle_cmd_set_speed_fraction(&ctx, &sess, Some(&bound), &[PyRep::Real(1.0)])
        .await
        .expect("post-warp CmdSetSpeedFraction ok");
    handle_cmd_orbit_or_follow(
        &ctx,
        &sess,
        Some(&bound),
        "CmdFollowBall",
        &[PyRep::Integer(target_id), PyRep::Real(0.0)],
    )
    .await
    .expect("post-warp CmdFollowBall ok");
    let (_, following) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(following.speed_fraction, 1.0);
    assert_eq!(
        following.mode,
        MovementMode::Follow {
            target_id,
            range: 0.0,
        }
    );
}

#[tokio::test]
async fn sync_tether_and_cloak_preserve_concurrent_combat_state_and_decloak_delay() {
    let mut ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 1_000_770_001_i64;
    let cloak_mod_id = 1_000_770_002_i64;
    let struct_tid = 35832_u32;
    if let Some(tid) = attr_id_by_name(&ctx, "tetheringRange") {
        clone_type_with(&mut ctx.sde, struct_tid, struct_tid, 1657, 65, 800_000.0, 0.0, &[(tid, 15_000.0)]);
    }
    let non_covert_cloak_tid = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| {
            t.group_id == 330
                && !t.effect_ids.iter().any(|&eid| {
                    ctx.sde
                        .effects
                        .get(&eid)
                        .is_some_and(|e| e.name == "cloakingWarpSafe" || e.is_warp_safe)
                })
        })
        .map(|(&tid, _)| tid)
        .expect("SDE must include a non-covert cloak type");
    let ship_tid = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| t.category_id == 6 && t.published)
        .map(|(&tid, _)| tid)
        .unwrap_or(587);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 98_000_001;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        put_item(
            snap,
            ship_id,
            ship_tid,
            char_id,
            i64::from(sys_id),
            InventoryFlag::None,
            1,
            true,
        );
        put_item(
            snap,
            cloak_mod_id,
            non_covert_cloak_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot0,
            1,
            true,
        );
        snap.module_active_states.insert(cloak_mod_id);
        snap.structures.insert(
            1_050_000_001,
            UpwellStructureRecord {
                structure_id: 1_050_000_001,
                name: "Tether Citadel".into(),
                type_id: struct_tid,
                solar_system_id: sys_id,
                owner_corp_id: 98_000_001,
                state: "ShieldVulnerable".to_string(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                position: [0.0, 0.0, 0.0],
                shield_hp: 500_000.0,
                armor_hp: 500_000.0,
                hull_hp: 500_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: ship_tid,
                position: DVec3::new(1_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 320.0,
                inertia: 2.0,
                mass: 1_200_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            eve_destiny::CombatState {
                shield_hp: 100.0,
                max_shield_hp: 400.0,
                armor_hp: 200.0,
                max_armor_hp: 400.0,
                structure_hp: 400.0,
                max_structure_hp: 400.0,
                capacitor: 100.0,
                max_capacitor: 400.0,
                is_cloaked: false,
                decloak_targeting_delay_remaining_s: 3.5,
                undock_invulnerable_remaining_ticks: 15,
                ..Default::default()
            },
        )
        .await
        .expect("spawn ship inside tether range after proximity decloak");

    sync_ship_cloak_and_mjfg_after_movement(&ctx, char_id, sys_id, ship_id).await;
    let cs = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    // Stale `module_active_states` must not re-cloak a ship in active post-decloak targeting delay,
    // and must be cleared so expiration of the targeting delay does not re-cloak later (`RT-80`).
    assert!(!cs.is_cloaked);
    assert!((cs.decloak_targeting_delay_remaining_s - 3.5).abs() < 1e-6);
    assert!(
        !ctx.db.with_snapshot(|snap| snap.module_active_states.contains(&cloak_mod_id)),
        "stale active cloak state must be cleared once actor post-decloak state is observed"
    );
    // Atomic `modify_combat_state` preserves unrelated timers (`undock_invulnerable_remaining_ticks`) while applying tether repair.
    assert!(cs.is_tethered);
    assert_eq!(cs.undock_invulnerable_remaining_ticks, 15);
    assert!((cs.shield_hp - 200.0).abs() < 1e-6);
}

#[tokio::test]
async fn rejected_subwarp_cmd_goto_point_leaves_unsynced_cloak_untouched() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 1_000_770_010_i64;
    let cloak_mod_id = 1_000_770_011_i64;
    let cloak_tid = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| t.group_id == 330)
        .map(|(&tid, _)| tid)
        .expect("SDE must include a cloak module");
    let ship_tid = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| t.category_id == 6 && t.published)
        .map(|(&tid, _)| tid)
        .unwrap_or(587);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 98_000_001;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        put_item(
            snap,
            ship_id,
            ship_tid,
            char_id,
            i64::from(sys_id),
            InventoryFlag::None,
            1,
            true,
        );
        put_item(
            snap,
            cloak_mod_id,
            cloak_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot0,
            1,
            true,
        );
        snap.module_active_states.insert(cloak_mod_id);
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: ship_tid,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 320.0,
                inertia: 2.0,
                mass: 1_200_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            eve_destiny::CombatState {
                is_cloaked: false,
                mjfg_spool_remaining_s: 5.0,
                ..Default::default()
            },
        )
        .await
        .expect("spawn MJD-spooling ship");

    let sess = make_session(char_id, 98_000_001, Some(sys_id), Some(ship_id));
    let mut bound = bound_sys(sys_id);
    bound.character_id = char_id;
    let err = handle_cmd_goto_point(
        &ctx,
        &sess,
        Some(&bound),
        &[PyRep::Real(1_000.0), PyRep::Real(0.0), PyRep::Real(0.0)],
    )
    .await
    .expect_err("MJD spooling must reject CmdGotoPoint");
    assert!(!err.code.is_empty());

    let cs_after = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(
        !cs_after.is_cloaked,
        "rejected subwarp command must not sync DB cloak state into actor"
    );
}

#[tokio::test]
async fn dogma_activate_recloak_during_decloak_targeting_delay_succeeds_without_split_brain() {
    let mut ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let ship_id = 1_000_770_901_i64;
    let cloak_mod_id = 1_000_770_902_i64;
    // Pin Prototype Cloaking Device I (`11370`) and Rifter (`587`) instead of unordered `sde.types.iter().find`,
    // avoiding random selection of stealth bomber / black ops hulls whose `1035` attribute zeroes decloak delay.
    let base_cloak_tid = 11_370_u32;
    {
        let base_cloak = ctx
            .sde
            .types
            .get(&base_cloak_tid)
            .expect("SDE must include Prototype Cloaking Device I (11370)");
        assert_eq!(base_cloak.group_id, 330);
        assert!(base_cloak.published);
        assert_eq!(base_cloak.default_attributes.get(&560).copied(), Some(30_000.0));
        assert!(!base_cloak.effect_ids.iter().any(|&eid| {
            ctx.sde
                .effects
                .get(&eid)
                .is_some_and(|e| e.name == "cloakingWarpSafe" || e.is_warp_safe)
        }));
    }
    let cloak_tid = 999_330_u32;
    {
        let reg = Arc::make_mut(&mut ctx.sde);
        let mut cloak = reg.types[&base_cloak_tid].clone();
        cloak.type_id = cloak_tid;
        // Zero CPU (50), PG (30), and moduleReactivationDelay (669) while retaining nonzero targeting
        // delay (560) so Activate -> Deactivate -> Activate triggers inside `decloak_targeting_delay_remaining_s > 0.0`.
        cloak.default_attributes.insert(50, 0.0);
        cloak.default_attributes.insert(30, 0.0);
        cloak.default_attributes.insert(669, 0.0);
        cloak.default_attributes.insert(560, 15_000.0);
        reg.types.insert(cloak_tid, cloak);
    }

    let ship_tid = 587_u32;
    {
        let ship = ctx
            .sde
            .types
            .get(&ship_tid)
            .expect("SDE must include Rifter (587)");
        assert_eq!(ship.category_id, 6);
        assert!(ship.published);
        assert_eq!(ship.default_attributes.get(&14).copied(), Some(3.0));
        assert_eq!(ship.default_attributes.get(&1035).copied(), None);
    }

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 98_000_001;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        snap.skills
            .entry(char_id)
            .or_default()
            .entry(11579)
            .or_insert(eve_db::TrainedSkillRecord {
                type_id: 11579,
                level: 5,
                skill_points: 256_000.0,
            });
        put_item(
            snap,
            ship_id,
            ship_tid,
            char_id,
            i64::from(sys_id),
            InventoryFlag::None,
            1,
            true,
        );
        put_item(
            snap,
            cloak_mod_id,
            cloak_tid,
            char_id,
            ship_id,
            InventoryFlag::HiSlot0,
            1,
            true,
        );
    });
    ctx.invalidate_ship_fitting(ship_id);

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .spawn_ball_with_combat(
            make_ship_ball(ship_id, ship_tid, 98_000_001, DVec3::ZERO),
            eve_destiny::CombatState::default(),
        )
        .await
        .expect("spawn ship");

    let mut sess = make_session(char_id, 98_000_001, Some(sys_id), Some(ship_id));
    sess.user_id = Some(1);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix())
        .expect("acquire online lock for dispatch_rpc");
    let kw = HashMap::new();

    // 1. Activate cloak -> cs.is_cloaked == true and DB module_active_states records cloak.
    let act1 = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[PyRep::Integer(cloak_mod_id)],
            &kw,
            None,
        )
        .await
        .expect("first Activate succeeds");
    assert!(
        matches!(&act1, PyRep::KeyVal(kv) if matches!(kv.get("active"), Some(PyRep::Bool(true)))),
        "dogmaIM.Activate returns KeyVal with active=true, got {act1:?}"
    );
    let cs1 = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(cs1.is_cloaked, "first Activate must cloak the ship");
    assert!(
        ctx.db
            .with_snapshot(|snap| snap.module_active_states.contains(&cloak_mod_id))
    );

    // 2. Deactivate cloak -> enters decloak_targeting_delay_remaining_s > 0.0 with multiplier cleared.
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Deactivate",
            &[PyRep::Integer(cloak_mod_id)],
            &kw,
            None,
        )
        .await
        .expect("Deactivate succeeds");
    let cs2 = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(!cs2.is_cloaked);
    assert!(
        cs2.decloak_targeting_delay_remaining_s > 0.0,
        "Deactivate must leave active decloak targeting delay"
    );
    assert!(cs2.cloak_velocity_multiplier.is_none());

    // 3. Immediately re-activate cloak while `decloak_targeting_delay_remaining_s > 0.0` (`F-OWN-1`).
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[PyRep::Integer(cloak_mod_id)],
            &kw,
            None,
        )
        .await
        .expect("re-Activate during decloak targeting delay must succeed");
    let cs3 = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(
        cs3.is_cloaked,
        "explicit dogmaIM.Activate during decloak_targeting_delay_remaining_s > 0 must cloak ship"
    );
    assert!(
        ctx.db
            .with_snapshot(|snap| snap.module_active_states.contains(&cloak_mod_id)),
        "explicit re-Activate must retain cloak_mod_id in snap.module_active_states"
    );
}
