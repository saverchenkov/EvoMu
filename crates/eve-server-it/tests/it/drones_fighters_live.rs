//! Live carrier fighter suite driven only through client RPCs (`fighterMgr`, `dogmaIM`, `beyonce`,
//! `invbroker`) plus GM slash commands for seeding, with real system ticks / clock advances:
//! - Heavy long-range bombs (Ametat I), Space Superiority (Equite I) and tube refuel / rearm / repair.
//! - Support fighters (Scarab I, Siren I, Dromi I, Cenobite I) EWAR scaling with surviving squadron size.

#![forbid(unsafe_code)]

use crate::common::{self, LivePilot};
use eve_db::types::InventoryFlag;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use eve_server::system_actor::SystemHandle;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

const HIGHSEC: u32 = 30_000_144; // Perimeter (0.9)
const NULLSEC: u32 = 30_000_021; // Kuharah (-1.0)
const FIGHTER_BAY: i64 = InventoryFlag::FighterBay as i64;

const AEON: u32 = 23919;
const ARCHON: u32 = 23757;
const THANATOS: u32 = 23911;
const VEXOR: u32 = 626;
const AMETAT: u32 = 40362;
const EQUITE: u32 = 40358;
const SCARAB: u32 = 40345;
const SIREN: u32 = 40346;
const DROMI: u32 = 40347;
const CENOBITE: u32 = 37599;

fn paused_ctx() -> ServerContext {
    let sde = Arc::new(eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path()).expect("sde"));
    let ctx = ServerContext::with_sde_and_repository(sde, Arc::new(eve_db::WorldRepository::with_demo_seed())).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.set_clock_paused(true);
    ctx
}

fn pt(p: DVec3) -> PyRep {
    PyRep::Tuple(vec![PyRep::Real(p.x), PyRep::Real(p.y), PyRep::Real(p.z)])
}

fn ilist(vals: &[i64]) -> PyRep {
    PyRep::List(vals.iter().copied().map(PyRep::Integer).collect())
}

async fn call(ctx: &ServerContext, p: &mut LivePilot, svc: &str, method: &str, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    ctx.dispatch_rpc(&mut p.sess, svc, None, method, args, &HashMap::new(), None).await
}

async fn ok(ctx: &ServerContext, p: &mut LivePilot, svc: &str, method: &str, args: &[PyRep]) -> PyRep {
    call(ctx, p, svc, method, args).await.unwrap_or_else(|e| panic!("{svc}.{method} failed: {e:?}"))
}

/// `fighterMgr.CmdActivateAbilitySlots(fighterID, slotID[, target])`.
async fn ability(ctx: &ServerContext, p: &mut LivePilot, ball: i64, slot: i64, target: Option<PyRep>) -> Result<PyRep, BridgeRpcError> {
    let mut args = vec![PyRep::Integer(ball), PyRep::Integer(slot)];
    args.extend(target);
    call(ctx, p, "fighterMgr", "CmdActivateAbilitySlots", &args).await
}

/// `fighterMgr.ActivateAbilitySlotsAtPoint(fighterID, slotID, (x, y, z))`.
async fn ability_at_point(ctx: &ServerContext, p: &mut LivePilot, ball: i64, slot: i64, point: DVec3) -> Result<PyRep, BridgeRpcError> {
    call(ctx, p, "fighterMgr", "ActivateAbilitySlotsAtPoint", &[PyRep::Integer(ball), PyRep::Integer(slot), pt(point)]).await
}

fn drain(ctx: &ServerContext, p: &mut LivePilot) -> Vec<(String, Vec<PyRep>)> {
    let mut out = p.sess.drain_notifications();
    for n in ctx.drain_notifications_for_char(p.char_id) {
        if !out.iter().any(|(e, a)| e == &n.event && a == &n.args) {
            out.push((n.event, n.args));
        }
    }
    out
}

async fn load_and_launch(ctx: &ServerContext, p: &mut LivePilot, tube: i64, item: i64) -> i64 {
    let load = ok(ctx, p, "fighterMgr", "LoadFightersToTube", &[PyRep::Integer(tube), PyRep::Integer(item)]).await;
    assert_eq!(load.dict_get("success"), Some(&PyRep::Bool(true)));
    let PyRep::List(ids) = ok(ctx, p, "fighterMgr", "LaunchFightersFromTubes", &[ilist(&[tube])]).await else { panic!("launch list") };
    ids[0].as_i64().expect("fighter ball id")
}

async fn recall_and_unload(ctx: &ServerContext, p: &mut LivePilot, tube: i64) {
    ok(ctx, p, "fighterMgr", "RecallFightersToTubes", &[ilist(&[tube])]).await;
    ctx.advance_secs(25);
    ok(ctx, p, "fighterMgr", "UnloadTubeToFighterBay", &[PyRep::Integer(tube)]).await;
}

async fn lock(ctx: &ServerContext, sys: &SystemHandle, p: &mut LivePilot, target: i64) {
    let ship = p.ship_id;
    ok(ctx, p, "dogmaIM", "AddTargetOBO", &[PyRep::Integer(ship), PyRep::Integer(target)]).await;
    for _ in 0..60 {
        sys.step_manual(1.0).await.unwrap();
    }
}

async fn shield(sys: &SystemHandle, id: i64) -> f64 {
    sys.get_combat_state(id).await.unwrap().expect("combat state").shield_hp
}

async fn attr(ctx: &ServerContext, p: &mut LivePilot, attr_id: i64) -> f64 {
    let ship = p.ship_id;
    ok(ctx, p, "dogmaIM", "QueryAttributeValue", &[PyRep::Integer(ship), PyRep::Integer(attr_id)]).await.as_f64().expect("attr value")
}

/// `fighterMgr.ExecuteMovementCommandOnFighters([fighter], "FOLLOW", target, 3000)` and tick until within 5 km.
async fn fighters_follow(ctx: &ServerContext, sys: &SystemHandle, p: &mut LivePilot, fighter: i64, target: i64) {
    let args = [ilist(&[fighter]), PyRep::String("FOLLOW".into()), PyRep::Integer(target), PyRep::Real(3_000.0)];
    ok(ctx, p, "fighterMgr", "ExecuteMovementCommandOnFighters", &args).await;
    for _ in 0..120 {
        sys.step_manual(1.0).await.unwrap();
        let f = sys.get_ball_snapshot(fighter).await.unwrap().expect("fighter ball").1.position;
        if f.distance(sys.get_ball_snapshot(target).await.unwrap().expect("target ball").1.position) < 5_000.0 {
            break;
        }
    }
}

fn ewar(res: &PyRep) -> f64 {
    res.dict_get("ewarStrength").and_then(|v| v.as_f64()).expect("ewarStrength")
}

// parity: feat:drones.fighter-heavy-long-range-bomb, feat:drones.fighter-refuel-rearm-repair
// parity: feat:drones.light-fighter-space-superiority
#[tokio::test]
async fn test_live_heavy_bombs_space_superiority_and_tube_rearm() {
    eve_testkit::attest(&[
        "feat:drones.fighter-heavy-long-range-bomb",
        "feat:drones.fighter-refuel-rearm-repair",
        "feat:drones.light-fighter-space-superiority",
    ]);
    let ctx = paused_ctx();

    // 1. High-sec: the Ametat point bomb is refused (SDE ability 7 disallowInHighSec) via ActivateAbilitySlotsAtPoint.
    let mut hs = common::gm_pilot_in_space(&ctx, 1, 91_100_001, AEON, HIGHSEC).await;
    let hs_stack = common::stock_ship_bay(&ctx, &mut hs, AMETAT, 6, FIGHTER_BAY).await;
    let hs_ball = load_and_launch(&ctx, &mut hs, 0, hs_stack).await;
    let hs_pos = ctx.systems.get_or_spawn(HIGHSEC).get_ball_snapshot(hs_ball).await.unwrap().unwrap().1.position;
    let hs_err = ability_at_point(&ctx, &mut hs, hs_ball, 2, hs_pos + DVec3::X * 5_000.0).await.expect_err("high-sec bomb");
    assert_eq!(hs_err.code, "BombForbiddenInHighSec");

    // 2. Null-sec grid: Aeon + Archon at the landing point, Thanatos victim 5 km out, Vexor 40 km out.
    let mut aeon = common::gm_pilot_in_space(&ctx, 2, 91_100_002, AEON, NULLSEC).await;
    let mut archon = common::gm_pilot_in_space(&ctx, 3, 91_100_003, ARCHON, NULLSEC).await;
    let mut victim = common::gm_pilot_in_space(&ctx, 4, 91_100_004, THANATOS, NULLSEC).await;
    let mut far = common::gm_pilot_in_space(&ctx, 5, 91_100_005, VEXOR, NULLSEC).await;
    let sys = ctx.systems.get_or_spawn(NULLSEC);
    let origin = sys.get_ball_snapshot(aeon.ship_id).await.unwrap().unwrap().1.position;
    sys.set_ball_position(archon.ship_id, origin + DVec3::Y * 8_000.0).await;
    sys.set_ball_position(victim.ship_id, origin + DVec3::X * 7_000.0).await;
    sys.set_ball_position(far.ship_id, origin + DVec3::X * 20_000.0).await;
    let v_pos = common::fly_to(&ctx, &mut victim, origin + DVec3::X * 7_500.0).await;
    let f_pos = common::fly_to(&ctx, &mut far, v_pos + DVec3::X * 40_000.0).await;
    let bomb_point = v_pos + DVec3::X * 12_000.0;
    assert!(bomb_point.distance(origin) > 16_000.0 && bomb_point.distance(origin) < 90_000.0, "carriers outside blast: {v_pos:?}");
    assert!(f_pos.distance(bomb_point) > 16_000.0, "far ship outside blast: {f_pos:?}");

    let ametat_stack = common::stock_ship_bay(&ctx, &mut aeon, AMETAT, 12, FIGHTER_BAY).await;
    let ametat = load_and_launch(&ctx, &mut aeon, 0, ametat_stack).await;
    let range_err = ability_at_point(&ctx, &mut aeon, ametat, 2, origin + DVec3::X * 150_000.0).await.expect_err("> 100 km bomb");
    assert_eq!(range_err.code, "TargetOutOfRange");

    let (v0, f0) = (shield(&sys, victim.ship_id).await, shield(&sys, far.ship_id).await);
    let bomb1 = ability_at_point(&ctx, &mut aeon, ametat, 2, bomb_point).await.expect("bomb 1");
    assert_eq!(bomb1.dict_get("remainingCharges"), Some(&PyRep::Integer(2)));
    let b1_dmg = v0 - shield(&sys, victim.ship_id).await;
    assert!((b1_dmg - 3_840.0).abs() < 1.0, "6 Ametat x 640 EM (Micro Electron Bomb SDE) expected, got {b1_dmg}");
    assert!((shield(&sys, far.ship_id).await - f0).abs() < 1e-6, "ship outside the 15 km blast must be untouched");
    let cd_err = ability_at_point(&ctx, &mut aeon, ametat, 2, bomb_point).await.expect_err("bomb cooldown");
    assert_eq!(cd_err.code, "AbilityOnCooldown");

    // 3. Equite I: Evasive Maneuvers (speed/sig from SDE 2224/2225) + cooldown, then anti-fighter missiles.
    let eq_stack = common::stock_ship_bay(&ctx, &mut archon, EQUITE, 12, FIGHTER_BAY).await;
    let equite = load_and_launch(&ctx, &mut archon, 0, eq_stack).await;
    let vel0 = sys.get_ball_snapshot(equite).await.unwrap().unwrap().1.max_velocity;
    let sig0 = sys.get_combat_state(equite).await.unwrap().unwrap().signature_radius;
    ability(&ctx, &mut archon, equite, 1, None).await.expect("Evasive Maneuvers");
    assert!(sys.get_ball_snapshot(equite).await.unwrap().unwrap().1.max_velocity > vel0 * 2.5);
    assert!(sys.get_combat_state(equite).await.unwrap().unwrap().signature_radius < sig0 * 0.5);
    assert_eq!(ability(&ctx, &mut archon, equite, 1, None).await.expect_err("evasive cooldown").code, "AbilityOnCooldown");

    lock(&ctx, &sys, &mut archon, victim.ship_id).await;
    lock(&ctx, &sys, &mut archon, ametat).await;
    fighters_follow(&ctx, &sys, &mut archon, equite, victim.ship_id).await;
    let pre_ship = shield(&sys, victim.ship_id).await;
    ability(&ctx, &mut archon, equite, 2, Some(PyRep::Integer(victim.ship_id))).await.expect("Equite vs ship");
    let ship_dmg = pre_ship - shield(&sys, victim.ship_id).await;
    assert!((ship_dmg - 456.0).abs() < 1.0, "Equite volley vs ship expected 456 EM, got {ship_dmg}");
    ctx.advance_secs(12);
    fighters_follow(&ctx, &sys, &mut archon, equite, ametat).await;

    let _ = drain(&ctx, &mut aeon);
    for i in 0..5 {
        let pre = shield(&sys, ametat).await;
        ability(&ctx, &mut archon, equite, 2, Some(PyRep::Integer(ametat))).await.expect("Equite vs fighters");
        if i == 0 {
            let dmg = pre - shield(&sys, ametat).await;
            assert!((dmg - 912.0).abs() < 1.0, "Space superiority missiles deal 2x (912 EM) vs fighters, got {dmg}");
        }
        ctx.advance_secs(12);
    }
    assert!(
        drain(&ctx, &mut aeon).iter().any(|(ev, a)| ev == "OnInSpaceSquadronSizeChanged" && a.get(1) == Some(&PyRep::Integer(5))),
        "anti-fighter volleys must kill one Ametat and emit OnInSpaceSquadronSizeChanged(5)"
    );

    // 4. Surviving 5-unit squadron: bomb damage scales (5 x 640), last charge, then 0-charge rejection.
    let pre_b2 = shield(&sys, victim.ship_id).await;
    let bomb2 = ability(&ctx, &mut aeon, ametat, 2, Some(pt(bomb_point))).await.expect("bomb 2");
    assert_eq!(bomb2.dict_get("remainingCharges"), Some(&PyRep::Integer(1)));
    let b2_dmg = pre_b2 - shield(&sys, victim.ship_id).await;
    assert!((b2_dmg - 3_200.0).abs() < 1.0, "5-unit Ametat bomb must deal 3200 EM, got {b2_dmg}");
    ctx.advance_secs(61);
    let bomb3 = ability_at_point(&ctx, &mut aeon, ametat, 2, bomb_point).await.expect("bomb 3");
    assert_eq!(bomb3.dict_get("remainingCharges"), Some(&PyRep::Integer(0)));
    ctx.advance_secs(61);
    let empty = ability_at_point(&ctx, &mut aeon, ametat, 2, bomb_point).await.expect_err("no bombs left");
    assert_eq!(empty.code, "OutOfCharges");

    // 5. Recall: refuel + per-charge bomb rearm + unit replacement timer blocks relaunch until it elapses.
    let _ = drain(&ctx, &mut aeon);
    ok(&ctx, &mut aeon, "fighterMgr", "RecallFightersToTubes", &[ilist(&[0])]).await;
    let task_ticks = drain(&ctx, &mut aeon)
        .iter()
        .find(|(ev, _)| ev == "OnFighterTubeTaskStatus")
        .map(|(_, a)| a.get(3).and_then(|v| v.as_i64()).unwrap_or(0) - a.get(2).and_then(|v| v.as_i64()).unwrap_or(0))
        .expect("OnFighterTubeTaskStatus on recall");
    assert!(task_ticks >= 120_000_000, "refuel + 3 bomb reloads + 1 replacement must exceed 12 s, got {task_ticks} ticks");
    ctx.advance_secs(10);
    let rearming = call(&ctx, &mut aeon, "fighterMgr", "LaunchFightersFromTubes", &[ilist(&[0])]).await.expect_err("still rearming");
    assert_eq!(rearming.code, "TubeRearming");

    ctx.advance_secs(15);
    let PyRep::List(re_ids) = ok(&ctx, &mut aeon, "fighterMgr", "LaunchFightersFromTubes", &[ilist(&[0])]).await else { panic!("relaunch") };
    let relaunched = re_ids[0].as_i64().unwrap();
    let aeon_ship = aeon.ship_id;
    let reserve: i32 = ctx.db.with_snapshot(|s| {
        s.items.values()
            .filter(|i| i.location_id == aeon_ship && i.flag == InventoryFlag::FighterBay && i.type_id == AMETAT && i.item_id != ametat_stack)
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(reserve, 5, "one replacement Ametat must be drawn from the FighterBay reserve");
    let re_bomb = ability_at_point(&ctx, &mut aeon, relaunched, 2, bomb_point).await.expect("rearmed bomb");
    assert_eq!(re_bomb.dict_get("remainingCharges"), Some(&PyRep::Integer(2)), "rearmed squadron carries 3 fresh bombs");
}

// parity: feat:drones.fighter-support-cenotaph-scarab, feat:drones.support-fighter-abilities
#[tokio::test]
async fn test_live_support_fighter_ewar_scales_with_surviving_squadron() {
    eve_testkit::attest(&["feat:drones.fighter-support-cenotaph-scarab", "feat:drones.support-fighter-abilities"]);
    let ctx = paused_ctx();
    let mut aeon = common::gm_pilot_in_space(&ctx, 11, 91_100_011, AEON, NULLSEC).await;
    let mut archon = common::gm_pilot_in_space(&ctx, 12, 91_100_012, ARCHON, NULLSEC).await;
    let mut vexor = common::gm_pilot_in_space(&ctx, 13, 91_100_013, VEXOR, NULLSEC).await;
    let sys = ctx.systems.get_or_spawn(NULLSEC);
    let (archon_ship, vexor_ship) = (archon.ship_id, vexor.ship_id);

    let mut bay = HashMap::new();
    for ty in [SCARAB, SIREN, DROMI, CENOBITE] {
        bay.insert(ty, common::stock_ship_bay(&ctx, &mut archon, ty, 3, FIGHTER_BAY).await);
    }
    let eq_stack = common::stock_ship_bay(&ctx, &mut aeon, EQUITE, 12, FIGHTER_BAY).await;
    lock(&ctx, &sys, &mut vexor, archon_ship).await;
    lock(&ctx, &sys, &mut archon, vexor_ship).await;

    // 1. Full 3-unit Scarab I: 3 x 2.4 = 7.2 jam strength >= Vexor threshold (16 magnetometric x 0.4).
    let scarab = load_and_launch(&ctx, &mut archon, 1, bay[&SCARAB]).await;
    let dromi = load_and_launch(&ctx, &mut archon, 2, bay[&DROMI]).await;
    let jam_full = ability(&ctx, &mut archon, scarab, 0, Some(PyRep::Integer(vexor_ship))).await.expect("Scarab ECM");
    assert!((ewar(&jam_full) - 7.2).abs() < 1e-6);
    assert!(sys.get_target_locks(vexor_ship).await.unwrap().is_empty(), "Scarab jam must break the victim's locks");
    let jammed = call(&ctx, &mut vexor, "dogmaIM", "AddTargetOBO", &[PyRep::Integer(vexor_ship), PyRep::Integer(archon_ship)]).await;
    assert_eq!(jammed.unwrap_err().code, "ShipJammed");

    // 2. Real anti-fighter combat kills one Scarab (8 x 912 > 6800 HP): 2 survivors -> 4.8 < 6.4, no jam.
    lock(&ctx, &sys, &mut aeon, scarab).await;
    let equite = load_and_launch(&ctx, &mut aeon, 0, eq_stack).await;
    let _ = drain(&ctx, &mut archon);
    for _ in 0..8 {
        ability(&ctx, &mut aeon, equite, 2, Some(PyRep::Integer(scarab))).await.expect("Equite vs Scarab");
        ctx.advance_secs(12);
    }
    assert!(drain(&ctx, &mut archon).iter().any(|(ev, a)| ev == "OnInSpaceSquadronSizeChanged" && a.get(1) == Some(&PyRep::Integer(2))));
    lock(&ctx, &sys, &mut vexor, archon_ship).await;
    let jam_reduced = ability(&ctx, &mut archon, scarab, 0, Some(PyRep::Integer(vexor_ship))).await.expect("reduced Scarab ECM");
    assert!((ewar(&jam_reduced) - 4.8).abs() < 1e-6);
    assert_eq!(sys.get_target_locks(vexor_ship).await.unwrap().len(), 1, "2-unit Scarab (4.8 < 6.4) must not jam the Vexor");

    // 3. Dromi I web: 3 x 10% (SDE 2184) applied to Destiny speed and dogma maxVelocity.
    let base_vel = attr(&ctx, &mut vexor, 37).await;
    ctx.dispatch_rpc(&mut vexor.sess, "beyonce", Some(vexor.beyonce), "CmdSetSpeedFraction", &[PyRep::Real(1.0)], &HashMap::new(), None)
        .await
        .expect("CmdSetSpeedFraction");
    let web = ability(&ctx, &mut archon, dromi, 0, Some(PyRep::Integer(vexor_ship))).await.expect("Dromi web");
    assert!((ewar(&web) - 0.30).abs() < 1e-6);
    let webbed_vel = attr(&ctx, &mut vexor, 37).await;
    let frac = sys.get_ball_snapshot(vexor_ship).await.unwrap().unwrap().1.speed_fraction;
    assert!((frac - 0.70).abs() < 0.02 && webbed_vel < base_vel * 0.75, "web: fraction {frac}, velocity {base_vel} -> {webbed_vel}");

    // 4. Swap tubes through recall/unload: Siren I scram (3 x 1 point) and Cenobite I neut (3 x 70 GJ, SDE 2211).
    recall_and_unload(&ctx, &mut archon, 1).await;
    let siren = load_and_launch(&ctx, &mut archon, 1, bay[&SIREN]).await;
    let scram = ability(&ctx, &mut archon, siren, 0, Some(PyRep::Integer(vexor_ship))).await.expect("Siren scram");
    assert!((ewar(&scram) - 3.0).abs() < 1e-6);
    assert_eq!(sys.get_combat_state(vexor_ship).await.unwrap().unwrap().warp_scramble_strength, 3);

    recall_and_unload(&ctx, &mut archon, 2).await;
    let ceno = load_and_launch(&ctx, &mut archon, 2, bay[&CENOBITE]).await;
    let cap0 = sys.get_combat_state(vexor_ship).await.unwrap().unwrap().capacitor;
    let neut = ability(&ctx, &mut archon, ceno, 0, Some(PyRep::Integer(vexor_ship))).await.expect("Cenobite neut");
    let cap1 = sys.get_combat_state(vexor_ship).await.unwrap().unwrap().capacitor;
    assert!((ewar(&neut) - 210.0).abs() < 1e-6);
    assert!((cap0 - cap1 - 210.0).abs() < 1.0, "3-unit Cenobite must neut 210 GJ, got {}", cap0 - cap1);
}

#[tokio::test]
async fn launch_drones_state_change_tuple_values_and_detach_rules() {
    // parity: rpc:ship.LaunchDrones, rpc:entity.CmdAbandonDrone, rpc:entity.CmdReconnectToDrones
    // parity: notify:OnDroneStateChange, feat:drones.launch-drones, feat:drones.abandon-scoop
    // parity: feat:drones.reconnect-drones, feat:drones.drone-bandwidth
    eve_testkit::attest(&[
        "rpc:ship.LaunchDrones",
        "rpc:entity.CmdAbandonDrone",
        "rpc:entity.CmdReconnectToDrones",
        "notify:OnDroneStateChange",
        "feat:drones.launch-drones",
        "feat:drones.abandon-scoop",
        "feat:drones.reconnect-drones",
        "feat:drones.drone-bandwidth",
    ]);

    const HOBGOBLIN_I: u32 = 2454;
    const OGRE_I: u32 = 2444;
    const DRONE_BAY: i64 = InventoryFlag::DroneBay as i64;

    let ctx = paused_ctx();
    let mut vexor = common::gm_pilot_in_space(&ctx, 101, 91_200_001, VEXOR, NULLSEC).await;
    ok(
        &ctx,
        &mut vexor,
        "slash",
        "SlashCmd",
        &[PyRep::String("/giveskill 3436 5".into())],
    )
    .await;
    ctx.invalidate_ship_fitting(vexor.ship_id);

    let hob_stack = common::stock_ship_bay(&ctx, &mut vexor, HOBGOBLIN_I, 5, DRONE_BAY).await;
    let ogre_stack = common::stock_ship_bay(&ctx, &mut vexor, OGRE_I, 3, DRONE_BAY).await;
    let _ = drain(&ctx, &mut vexor);

    // 1. Launch 2x Hobgoblin I (5 Mbit/s each = 10 Mbit/s) and assert exact 7-tuple OnDroneStateChange values
    let launch_rep = ok(
        &ctx,
        &mut vexor,
        "ship",
        "LaunchDrones",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(hob_stack),
            PyRep::Integer(2),
        ])])],
    )
    .await;
    let hob_reply_ids: Vec<i64> = match &launch_rep {
        PyRep::Dict(entries) => {
            assert_eq!(entries.len(), 1, "LaunchDrones must return 1 entry: {launch_rep:?}");
            assert_eq!(entries[0].0, PyRep::Integer(hob_stack));
            match &entries[0].1 {
                PyRep::List(vals) => vals
                    .iter()
                    .map(|v| v.as_i64().expect("launched drone entry must be integer ball ID"))
                    .collect(),
                other => panic!("expected List of launched drone IDs for hob_stack, got {other:?}"),
            }
        }
        other => panic!("expected Dict from V24 LaunchDrones, got {other:?}"),
    };
    assert_eq!(hob_reply_ids.len(), 2, "LaunchDrones must return 2 drone IDs: {hob_reply_ids:?}");

    let notes = drain(&ctx, &mut vexor);
    let state_changes: Vec<Vec<PyRep>> = notes
        .into_iter()
        .filter_map(|(ev, args)| (ev == "OnDroneStateChange").then_some(args))
        .collect();
    assert_eq!(state_changes.len(), 2, "Launching 2 drones must emit 2 OnDroneStateChange notifications");

    let mut launched_ids = Vec::with_capacity(2);
    for args in &state_changes {
        assert_eq!(args.len(), 7, "OnDroneStateChange must have 7 fields: {args:?}");
        let drone_id = args[0].as_i64().unwrap_or(0);
        assert!(drone_id > 0, "launched droneID must be positive");
        assert_eq!(args[1], PyRep::Integer(vexor.char_id), "ownerID must match charID");
        assert_eq!(args[2], PyRep::Integer(vexor.ship_id), "controllerID must match shipID");
        assert_eq!(args[3], PyRep::Integer(0), "initial activityState must be 0 (idle)");
        assert_eq!(args[4], PyRep::Integer(i64::from(HOBGOBLIN_I)), "typeID must match Hobgoblin I");
        assert_eq!(args[5], PyRep::Integer(vexor.char_id), "controllerOwnerID must match charID");
        assert_eq!(args[6], PyRep::None, "idle drone targetID must be None");
        launched_ids.push(drone_id);
    }
    let d1 = launched_ids[0];
    assert_ne!(launched_ids[0], launched_ids[1], "each launched drone gets a unique ball ID");
    assert_eq!(hob_reply_ids, launched_ids, "LaunchDrones returned IDs must match OnDroneStateChange IDs");

    // 2. Negative variant: launching 3x Ogre I (25 Mbit/s each = 75 Mbit/s) over 10 Mbit/s partially
    // launches 2x Ogre I (60/75 Mbit/s, 4 <= 5 active drones) with ('MaxBandwidthExceeded',) per-item marker,
    // and launching 1 more Ogre I (60 + 25 = 85 > 75 Mbit/s) fails top-level with MaxBandwidthExceeded.
    let partial_bw_rep = ok(
        &ctx,
        &mut vexor,
        "ship",
        "LaunchDrones",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(ogre_stack),
            PyRep::Integer(3),
        ])])],
    )
    .await;
    match &partial_bw_rep {
        PyRep::Dict(entries) => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].0, PyRep::Integer(ogre_stack));
            match &entries[0].1 {
                PyRep::List(vals) => {
                    assert_eq!(vals.len(), 3, "expected 2 launched Ogres + 1 error marker: {vals:?}");
                    assert!(vals[0].as_i64().unwrap_or(0) > 0);
                    assert!(vals[1].as_i64().unwrap_or(0) > 0);
                    assert_eq!(
                        vals[2],
                        PyRep::Tuple(vec![PyRep::String("MaxBandwidthExceeded".to_string())])
                    );
                }
                other => panic!("expected List for ogre_stack partial launch, got {other:?}"),
            }
        }
        other => panic!("expected Dict for V24 partial LaunchDrones, got {other:?}"),
    }

    let bw_err = call(
        &ctx,
        &mut vexor,
        "ship",
        "LaunchDrones",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(ogre_stack),
            PyRep::Integer(1),
        ])])],
    )
    .await
    .expect_err("60 + 25 = 85 Mbit/s total on 75 Mbit/s Vexor must fail with MaxBandwidthExceeded");
    assert_eq!(bw_err.code, "MaxBandwidthExceeded");

    // 3. Detach rule: CmdAbandonDrone sets owner=0, controller=0, emits OnDroneControlLost, and frees bandwidth
    let _ = drain(&ctx, &mut vexor);
    let ab_res = ok(
        &ctx,
        &mut vexor,
        "entity",
        "CmdAbandonDrone",
        &[PyRep::List(vec![PyRep::Integer(d1)])],
    )
    .await;
    assert_eq!(ab_res, PyRep::Dict(Vec::new()));
    let ab_notes = drain(&ctx, &mut vexor);
    assert!(
        ab_notes
            .iter()
            .any(|(ev, args)| ev == "OnDroneControlLost" && args == &vec![PyRep::Integer(d1)]),
        "CmdAbandonDrone must emit OnDroneControlLost({d1}): {ab_notes:?}"
    );
    {
        let st = eve_server::services::drone_test_helpers::active_drone(&ctx, d1)
            .expect("abandoned drone still in space");
        assert!(st.is_abandoned);
        assert_eq!(st.owner_char_id, 0);
        assert_eq!(st.parent_ship_id, 0);
    }

    // 4. Reconnect to abandoned drone and scoop it back into DroneBay
    let reconn = ok(
        &ctx,
        &mut vexor,
        "entity",
        "CmdReconnectToDrones",
        &[PyRep::List(vec![PyRep::Integer(d1)])],
    )
    .await;
    assert_eq!(reconn, PyRep::Dict(Vec::new()));
    {
        let st = eve_server::services::drone_test_helpers::active_drone(&ctx, d1)
            .expect("reconnected drone active");
        assert!(!st.is_abandoned);
        assert_eq!(st.owner_char_id, vexor.char_id);
        assert_eq!(st.parent_ship_id, vexor.ship_id);
    }

    let scoop = ok(
        &ctx,
        &mut vexor,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(d1)],
    )
    .await;
    assert!(
        scoop.dict_get("scoopedDroneItemID").and_then(|v| v.as_i64()).unwrap_or(0) > 0,
        "ScoopToDroneBay must return scoopedDroneItemID: {scoop:?}"
    );
    let hobs_in_bay: i32 = ctx.db.with_snapshot(|s| {
        s.items
            .values()
            .filter(|i| {
                i.location_id == vexor.ship_id
                    && i.flag == InventoryFlag::DroneBay
                    && i.type_id == HOBGOBLIN_I
            })
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(hobs_in_bay, 4, "4 Hobgoblin I must be in DroneBay after launching 2 and scooping 1");

    // 5. Negative variant: foreign pilot cannot steal another pilot's controlled drone via reconnect or scoop
    let mut outsider = common::gm_pilot_in_space(&ctx, 102, 91_200_002, VEXOR, NULLSEC).await;
    let d2 = launched_ids[1];
    let alien_reconn = ok(
        &ctx,
        &mut outsider,
        "entity",
        "CmdReconnectToDrones",
        &[PyRep::List(vec![PyRep::Integer(d2)])],
    )
    .await;
    assert_eq!(alien_reconn, PyRep::Dict(Vec::new()));
    {
        let st = eve_server::services::drone_test_helpers::active_drone(&ctx, d2)
            .expect("d2 still active");
        assert!(!st.is_abandoned);
        assert_eq!(st.owner_char_id, vexor.char_id);
        assert_eq!(st.parent_ship_id, vexor.ship_id);
    }

    let scoop_err = call(
        &ctx,
        &mut outsider,
        "ship",
        "ScoopToDroneBay",
        &[PyRep::Integer(d2)],
    )
    .await
    .expect_err("foreign pilot scoop of controlled drone must fail with DroneOwnedByOther");
    assert_eq!(scoop_err.code, "DroneOwnedByOther");
}
