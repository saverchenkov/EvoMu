//! Real server-side notification emission for mining, moon/scanner probes, cargo/ship scanners,
//! damage state, bound-object disconnects, wormhole jump cancel and remote messages.

use crate::notify_structures_clones_pi::*;
use eve_db::{AsteroidRecord, InventoryFlag};
use eve_destiny::{Ball, MovementMode, SlimItemMeta};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::sp6_lifecycle::tick_background_cluster;
use glam::DVec3;
use std::collections::HashMap;

// parity: notify:OnOreMined, notify:OnAsteroidTerminated, notify:OnNewMoonProbe
// parity: notify:OnMoonScanComplete, notify:OnRemoveMoonProbe, notify:OnScanNoMaterials
// parity: notify:OnRemoveProbe, notify:OnCargoScanComplete, notify:OnShipScanCompleted
// parity: destiny:OnDamageStateChange, notify:OnMachoObjectDisconnect
// parity: notify:OnWormholeJumpCancel, notify:OnRemoteMessage
#[tokio::test]
async fn notify_mining_probes_scanners_and_space_emission() {
    eve_testkit::attest(&[
        "notify:OnOreMined",
        "notify:OnAsteroidTerminated",
        "notify:OnNewMoonProbe",
        "notify:OnMoonScanComplete",
        "notify:OnRemoveMoonProbe",
        "notify:OnScanNoMaterials",
        "notify:OnRemoveProbe",
        "notify:OnCargoScanComplete",
        "notify:OnShipScanCompleted",
        "destiny:OnDamageStateChange",
        "notify:OnMachoObjectDisconnect",
        "notify:OnWormholeJumpCancel",
        "notify:OnRemoteMessage",
    ]);

    let ctx = new_ctx();
    let (ship_a, ship_b, pod_c) = (510_000_001_i64, 510_000_002_i64, 510_000_003_i64);
    let mut sess_a = login_in_space(&ctx, 7_101, "demo", "demo-secret", PILOT_A, ship_a, 32880, SYS_JITA, DVec3::ZERO).await;
    let mut sess_b = login_in_space(&ctx, 7_102, "other", "other-secret", PILOT_B, ship_b, 587, SYS_JITA, DVec3::new(2_000.0, 0.0, 0.0)).await;
    let mut sess_c = login_in_space(&ctx, 7_103, "third", "third-secret", PILOT_C, pod_c, 670, SYS_JITA, DVec3::new(2_500.0, 0.0, 0.0)).await;
    ctx.db.with_mut_snapshot(|snap| {
        let sk = snap.skills.entry(PILOT_A).or_default();
        for (&tid, ty) in &ctx.sde.types {
            if ty.category_id == 16 {
                sk.insert(tid, eve_db::TrainedSkillRecord { type_id: tid, level: 5, skill_points: 256_000.0 });
            }
        }
    });
    ctx.invalidate_ship_fitting(ship_a);

    // 1-2. OnOreMined (1-arg V24 dataDict) + OnAsteroidTerminated (1-arg asteroidID)
    let (miner_id, ast_id) = (710_000_101_i64, 710_000_102_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(miner_id, make_item(miner_id, 483, PILOT_A, ship_a, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(miner_id, true);
        snap.items.insert(
            ast_id,
            make_item(ast_id, 1230, 0, SYS_JITA as i64, InventoryFlag::None, 100, true),
        );
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: SYS_JITA,
                belt_id: 0,
                type_id: 1230,
                quantity: 100,
                initial_quantity: 100,
                position: (1_500.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_a);
    let jita = ctx.systems.get_or_spawn(SYS_JITA);
    let _ = jita
        .spawn_ball(Ball {
            id: ast_id,
            type_id: 1230,
            position: DVec3::new(1_500.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 100.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    lock_target(&ctx, &mut sess_a, SYS_JITA, ship_a, ast_id).await;
    rpc(&ctx, &mut sess_a, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(ship_a), PyRep::Integer(miner_id)])
        .await
        .expect("online miner");
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(miner_id), PyRep::String("miningLaser".into()), PyRep::Integer(ast_id)])
        .await
        .expect("activate miner");
    ctx.advance_secs(65);
    tick_background_cluster(&ctx).await;

    let mine_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let ore_args = find_notif(&mine_notifs, "OnOreMined");
    assert_eq!(ore_args.len(), 1);
    assert_eq!(ore_args[0].dict_get("oreType").and_then(|v| v.as_i64()), Some(1230));
    assert_eq!(ore_args[0].dict_get("quantity_added").and_then(|v| v.as_i64()), Some(100));
    assert_eq!(ore_args[0].dict_get("quantity_removed").and_then(|v| v.as_i64()), Some(100));
    assert_eq!(ore_args[0].dict_get("hasRewards").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(ore_args[0].dict_get("itemID").and_then(|v| v.as_i64()), Some(ast_id));
    assert_eq!(ore_args[0].dict_get("moduleItemID").and_then(|v| v.as_i64()), Some(miner_id));
    assert_eq!(find_notif(&mine_notifs, "OnAsteroidTerminated"), &[PyRep::Integer(ast_id)]);

    // 3-5. OnNewMoonProbe (1-arg keyval), OnMoonScanComplete (2-arg), OnRemoveMoonProbe (1-arg)
    let (moon_launcher_id, gaze_probe_id) = (710_000_111_i64, 710_000_112_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.retain(|_, it| !(it.location_id == ship_a && it.item_id != ship_a));
        snap.items.insert(moon_launcher_id, make_item(moon_launcher_id, 33272, PILOT_A, ship_a, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(moon_launcher_id, true);
        snap.items.insert(gaze_probe_id, make_item(gaze_probe_id, 18637, PILOT_A, ship_a, InventoryFlag::HiSlot0, 2, false));
    });
    ctx.invalidate_ship_fitting(ship_a);
    let moon_jita_pos = jita.get_ball_snapshot(MOON_JITA).await.unwrap().unwrap().1.position;
    let ship_near_jita_moon = moon_jita_pos - DVec3::new(10_000_000.0, 0.0, 0.0);
    if let Ok(Some((_, mut sb))) = jita.get_ball_snapshot(ship_a).await {
        sb.position = ship_near_jita_moon;
        sb.velocity = (moon_jita_pos - ship_near_jita_moon).normalize() * 100.0;
        let _ = jita.spawn_ball(sb).await;
    }
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    rpc(&ctx, &mut sess_a, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(ship_a), PyRep::Integer(moon_launcher_id)])
        .await
        .expect("online moon launcher");
    let moon_launch = rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(moon_launcher_id), PyRep::String("useMissiles".into()), PyRep::Integer(MOON_JITA)])
        .await
        .expect("launch moon probe");
    let probe_id = moon_launch.dict_get("probeID").and_then(|v| v.as_i64()).expect("probeID");
    let new_probe_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let new_probe_args = find_notif(&new_probe_notifs, "OnNewMoonProbe");
    assert_eq!(new_probe_args.len(), 1);
    assert_eq!(new_probe_args[0].dict_get("probeID").and_then(|v| v.as_i64()), Some(probe_id));
    assert_eq!(new_probe_args[0].dict_get("typeID").and_then(|v| v.as_i64()), Some(18637));
    assert_eq!(new_probe_args[0].dict_get("moonID").and_then(|v| v.as_i64()), Some(MOON_JITA));
    assert!(new_probe_args[0].dict_get("expiry").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    ctx.advance_secs(140);
    let scan_done_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let moon_scan_args = find_notif(&scan_done_notifs, "OnMoonScanComplete");
    assert_eq!(moon_scan_args.len(), 2);
    assert_eq!(moon_scan_args[0], PyRep::Integer(MOON_JITA));
    let PyRep::Dict(moon_ores) = &moon_scan_args[1] else { panic!("expected Dict for moon scan") };
    assert!(!moon_ores.is_empty());
    for (k, v) in moon_ores {
        let tid = k.as_i64().expect("ore typeID") as u32;
        let frac = v.as_f64().expect("ore fraction");
        assert!(ctx.sde.types.contains_key(&tid) && (0.0..=1.0).contains(&frac));
    }
    assert_eq!(find_notif(&scan_done_notifs, "OnRemoveMoonProbe"), &[PyRep::Integer(probe_id)]);

    // 6. OnScanNoMaterials (1-arg moonID) on Pochven moon (40001416 in Kuharah 30000021)
    let pochven = ctx.systems.get_or_spawn(SYS_POCHVEN_KUHARAH);
    let moon_poch_pos = pochven.get_ball_snapshot(MOON_POCHVEN).await.unwrap().unwrap().1.position;
    let ship_near_poch_moon = moon_poch_pos - DVec3::new(10_000_000.0, 0.0, 0.0);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) {
            ch.solar_system_id = SYS_POCHVEN_KUHARAH;
        }
        if let Some(sh) = snap.items.get_mut(&ship_a) {
            sh.location_id = SYS_POCHVEN_KUHARAH as i64;
        }
    });
    sess_a.solar_system_id = Some(SYS_POCHVEN_KUHARAH);
    let mut poch_cs = ctx.build_ship_combat_state(PILOT_A, ship_a, 32880);
    poch_cs.is_cloaked = false;
    poch_cs.gate_cloak_remaining_ticks = 0;
    poch_cs.undock_invulnerable_remaining_ticks = 0;
    let _ = pochven
        .spawn_ball_with_meta(
            Ball {
                id: ship_a, type_id: 32880, position: ship_near_poch_moon,
                velocity: (moon_poch_pos - ship_near_poch_moon).normalize() * 100.0,
                max_velocity: 300.0, inertia: 1.0, mass: 1_200_000.0, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop,
            },
            poch_cs,
            ctx.build_ship_slim_meta(PILOT_A, 32880),
        )
        .await;
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(moon_launcher_id), PyRep::String("useMissiles".into()), PyRep::Integer(MOON_POCHVEN)])
        .await
        .expect("launch Pochven moon probe");
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    ctx.advance_secs(140);
    let poch_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(find_notif(&poch_notifs, "OnScanNoMaterials"), &[PyRep::Integer(MOON_POCHVEN)]);

    // Move Pilot A back to Jita at DVec3::ZERO for scanner, probe, weapon & wormhole checks
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) {
            ch.solar_system_id = SYS_JITA;
        }
        if let Some(sh) = snap.items.get_mut(&ship_a) {
            sh.location_id = SYS_JITA as i64;
            sh.type_id = 587; // Rifter
        }
    });
    ctx.invalidate_ship_fitting(ship_a);
    sess_a.solar_system_id = Some(SYS_JITA);
    let mut jita_cs = ctx.build_ship_combat_state(PILOT_A, ship_a, 587);
    jita_cs.is_cloaked = false;
    jita_cs.gate_cloak_remaining_ticks = 0;
    jita_cs.undock_invulnerable_remaining_ticks = 0;
    let _ = jita
        .spawn_ball_with_meta(
            Ball {
                id: ship_a, type_id: 587, position: DVec3::ZERO, velocity: DVec3::ZERO,
                max_velocity: 350.0, inertia: 1.0, mass: 1_000_000.0, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop,
            },
            jita_cs,
            ctx.build_ship_slim_meta(PILOT_A, 587),
        )
        .await;

    // 7. OnRemoveProbe (1-arg probeID)
    let (core_launcher_id, core_probe_id) = (710_000_121_i64, 710_000_122_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.retain(|_, it| !(it.location_id == ship_a && it.item_id != ship_a));
        snap.items.insert(core_launcher_id, make_item(core_launcher_id, 17938, PILOT_A, ship_a, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(core_launcher_id, true);
        snap.items.insert(core_probe_id, make_item(core_probe_id, 30013, PILOT_A, ship_a, InventoryFlag::HiSlot0, 8, false));
    });
    ctx.invalidate_ship_fitting(ship_a);
    rpc(&ctx, &mut sess_a, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(ship_a), PyRep::Integer(core_launcher_id)])
        .await
        .expect("online core launcher");
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(core_launcher_id), PyRep::String("launchProbe".into())])
        .await
        .expect("launch core probes");
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    let destroy_rep = rpc(&ctx, &mut sess_a, "scanMgr", "DestroyProbe", &[]).await.expect("DestroyProbe");
    let destroyed_pid = destroy_rep.dict_get("destroyedProbeID").and_then(|v| v.as_i64()).expect("destroyedProbeID");
    let rm_probe_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(find_notif(&rm_probe_notifs, "OnRemoveProbe"), &[PyRep::Integer(destroyed_pid)]);

    // 8-9. OnCargoScanComplete (2-arg) & OnShipScanCompleted (4-arg)
    let (cargo_scan_id, ship_scan_id, trit_id, b_gun_id) = (710_000_131_i64, 710_000_132_i64, 710_000_133_i64, 710_000_134_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(cargo_scan_id, make_item(cargo_scan_id, 442, PILOT_A, ship_a, InventoryFlag::MedSlot0, 1, true));
        snap.items.insert(ship_scan_id, make_item(ship_scan_id, 443, PILOT_A, ship_a, InventoryFlag::MedSlot1, 1, true));
        snap.items.insert(trit_id, make_item(trit_id, 34, PILOT_B, ship_b, InventoryFlag::Cargo, 500, false));
        snap.items.insert(b_gun_id, make_item(b_gun_id, 2873, PILOT_B, ship_b, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(cargo_scan_id, true);
        snap.module_online_states.insert(ship_scan_id, true);
        snap.module_online_states.insert(b_gun_id, true);
    });
    ctx.invalidate_ship_fitting(ship_a);
    ctx.invalidate_ship_fitting(ship_b);
    rpc(&ctx, &mut sess_a, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(ship_a), PyRep::Integer(cargo_scan_id)])
        .await
        .expect("online cargo scanner");
    rpc(&ctx, &mut sess_a, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(ship_a), PyRep::Integer(ship_scan_id)])
        .await
        .expect("online ship scanner");
    lock_target(&ctx, &mut sess_a, SYS_JITA, ship_a, ship_b).await;
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);

    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(cargo_scan_id), PyRep::String("online".into()), PyRep::Integer(ship_b)])
        .await
        .expect("cargo scan");
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(ship_scan_id), PyRep::String("online".into()), PyRep::Integer(ship_b)])
        .await
        .expect("ship scan");
    let scan_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let cargo_args = find_notif(&scan_notifs, "OnCargoScanComplete");
    assert_eq!(cargo_args.len(), 2);
    assert_eq!(cargo_args[0], PyRep::Integer(ship_b));
    assert!(matches!(&cargo_args[1], PyRep::List(items) if items.contains(&PyRep::Tuple(vec![PyRep::Integer(34), PyRep::Integer(500)]))));
    let ship_scan_args = find_notif(&scan_notifs, "OnShipScanCompleted");
    assert_eq!(ship_scan_args.len(), 4);
    assert_eq!(ship_scan_args[0], PyRep::Integer(ship_b));
    let cap_cur = ship_scan_args[1].as_f64().expect("capacitorCharge");
    let cap_max = ship_scan_args[2].as_f64().expect("capacitorCapacity");
    assert!(cap_cur > 0.0 && cap_max >= cap_cur);
    let PyRep::List(hw) = &ship_scan_args[3] else { panic!("expected hardwareList") };
    assert!(hw.contains(&PyRep::Tuple(vec![PyRep::Integer(2873), PyRep::Integer(1)])));

    // 10-11. OnDamageStateChange (2-arg) & OnMachoObjectDisconnect (3-arg on pod death)
    let (a_gun_id, a_ammo_id) = (710_000_141_i64, 710_000_142_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(a_gun_id, make_item(a_gun_id, 2873, PILOT_A, ship_a, InventoryFlag::HiSlot1, 1, true));
        snap.items.insert(a_ammo_id, make_item(a_ammo_id, 185, PILOT_A, ship_a, InventoryFlag::HiSlot1, 100, false));
        snap.module_online_states.insert(a_gun_id, true);
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) {
            ch.war_faction_id = Some(500_002);
        }
        // Minmatar (500_002) militia is at war with Amarr (500_003), making the engagement legal in high-sec.
        if let Some(ch) = snap.characters.get_mut(&PILOT_B) {
            ch.war_faction_id = Some(500_003);
        }
        if let Some(ch) = snap.characters.get_mut(&PILOT_C) {
            ch.war_faction_id = Some(500_003);
        }
        snap.fw_system_occupations.insert(
            SYS_JITA,
            eve_db::FwSystemOccupationRecord {
                solar_system_id: SYS_JITA,
                owner_faction_id: 500_001,
                occupier_faction_id: 500_001,
                victory_points: 0,
                victory_points_threshold: 3_000,
            },
        );
    });
    ctx.invalidate_ship_fitting(ship_a);
    rpc(&ctx, &mut sess_a, "dogmaIM", "SetModuleOnline", &[PyRep::Integer(ship_a), PyRep::Integer(a_gun_id)])
        .await
        .expect("online autocannon");
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    let _ = drain_all(&ctx, &mut sess_b, PILOT_B);
    let _ = jita.drain_observer_updates(ship_a).await;
    let _ = jita.drain_observer_updates(ship_b).await;
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(a_gun_id), PyRep::String("projectileFired".into()), PyRep::Integer(ship_b)])
        .await
        .expect("fire at ship_b");
    assert_eq!(ctx.drain_notifications_for_char(PILOT_A).iter().filter(|n| n.event == "OnDamageStateChange").count(), 0);
    assert_eq!(sess_a.drain_notifications().iter().filter(|(e, _)| e == "OnDamageStateChange").count(), 0);
    let dmg_notifs_b = drain_all(&ctx, &mut sess_b, PILOT_B);
    assert_eq!(dmg_notifs_b.iter().filter(|(e, _)| e == "OnDamageStateChange").count(), 0);

    let (_, obs_a_evs, _) = jita.drain_observer_updates(ship_a).await.expect("ship_a observer updates");
    assert!(
        obs_a_evs.iter().any(|e| matches!(
            e,
            eve_destiny::DestinyEvent::OnDamageStateChange { ball_id, shield_ratio, armor_ratio, structure_ratio }
                if *ball_id == ship_b && (0.0..1.0).contains(shield_ratio) && *armor_ratio == 1.0 && *structure_ratio == 1.0
        )),
        "attacker observer must receive DestinyEvent::OnDamageStateChange for ship_b: {obs_a_evs:?}"
    );
    let (_, obs_b_evs, obs_b_updates) = jita.drain_observer_updates(ship_b).await.expect("ship_b observer updates");
    assert!(
        obs_b_evs.iter().any(|e| matches!(
            e,
            eve_destiny::DestinyEvent::OnDamageStateChange { ball_id, shield_ratio, armor_ratio, structure_ratio }
                if *ball_id == ship_b && (0.0..1.0).contains(shield_ratio) && *armor_ratio == 1.0 && *structure_ratio == 1.0
        )),
        "victim observer must receive DestinyEvent::OnDamageStateChange for ship_b: {obs_b_evs:?}"
    );
    let PyRep::List(destiny_entries) = obs_b_updates else {
        panic!("expected PyRep::List of Destiny updates, got {obs_b_updates:?}");
    };
    let dmg_args = destiny_entries
        .iter()
        .find_map(|entry| {
            let PyRep::Tuple(outer) = entry else { return None };
            let PyRep::Tuple(action) = outer.get(1)? else { return None };
            if action.first()?.as_str()? == "OnDamageStateChange" {
                let PyRep::Tuple(args) = action.get(1)? else { return None };
                Some(args.clone())
            } else {
                None
            }
        })
        .expect("expected OnDamageStateChange inside Destiny observer updates");
    assert_eq!(dmg_args.len(), 2);
    assert_eq!(dmg_args[0], PyRep::Integer(ship_b));
    let PyRep::Tuple(ds) = &dmg_args[1] else { panic!("expected damageState tuple") };
    assert_eq!(ds.len(), 3);
    let PyRep::Tuple(sh_tup) = &ds[0] else { panic!("expected shield tuple") };
    assert_eq!(sh_tup.len(), 3);
    let (sh_r, ar_r, hu_r) = (sh_tup[0].as_f64().unwrap(), ds[1].as_f64().unwrap(), ds[2].as_f64().unwrap());
    assert!((0.0..1.0).contains(&sh_r) && ar_r == 1.0 && hu_r == 1.0);

    // 11. OnMachoObjectDisconnect (3-arg) across stargate jump, dock, undock, UnBind, and podding
    async fn macho_bind(ctx: &ServerContext, sess: &mut SessionState, svc: &str, obj_id: i64) -> (u64, PyRep, PyRep) {
        let rep = ctx
            .dispatch_rpc(
                sess, svc, None, "MachoBindObject",
                &[PyRep::Tuple(vec![PyRep::Integer(obj_id), PyRep::Integer(0)]), PyRep::None],
                &HashMap::new(), Some("machoNet:26000"),
            )
            .await
            .expect("MachoBindObject");
        let PyRep::Tuple(parts) = rep else { panic!("MachoBindObject tuple") };
        let PyRep::SubStruct(sub_s) = &parts[0] else { panic!("SubStruct OID") };
        let PyRep::SubStream(sub_t) = sub_s.as_ref() else { panic!("SubStream OID") };
        let PyRep::Tuple(pair) = sub_t.as_ref() else { panic!("(oid, refID) tuple") };
        let oid_s = pair[0].as_str().expect("oid_str");
        assert!(oid_s.starts_with("N=888444:"));
        assert!(pair[1].as_i64().unwrap_or(0) > 116_444_736_000_000_000);
        let bid: u64 = oid_s.trim_start_matches("N=888444:").parse().expect("bound_id");
        (bid, pair[0].clone(), pair[1].clone())
    }
    let macho_client_b = (1_000_000_000_000_u64 + sess_b.session_id) as i64;
    ctx.advance_secs(15);
    let (jb_bid, jb_oid, jb_ref) = macho_bind(&ctx, &mut sess_b, "beyonce", SYS_JITA as i64).await;
    let (_js_bid, js_oid, js_ref) = macho_bind(&ctx, &mut sess_b, "scanMgr", SYS_JITA as i64).await;
    let jump_edge = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == SYS_JITA && ctx.sde.stations.values().any(|st| st.solar_system_id == j.to_solar_system_id))
        .expect("Jita gate to system with station")
        .clone();
    let gate_r = ctx.sde.types.get(&16).map(|t| t.radius).unwrap_or(14_051.0);
    assert!(jita.set_ball_position(ship_b, jump_edge.position + DVec3::new(gate_r + 500.0, 0.0, 0.0)).await);
    let _ = drain_all(&ctx, &mut sess_b, PILOT_B);
    ctx.dispatch_rpc(&mut sess_b, "beyonce", Some(jb_bid), "CmdStargateJump", &[PyRep::Integer(jump_edge.stargate_id)], &HashMap::new(), None)
        .await
        .expect("CmdStargateJump");
    let _ = sess_b.drain_notifications();
    let jump_disc: Vec<_> = ctx.drain_notifications_for_char(PILOT_B).into_iter().filter(|n| n.event == "OnMachoObjectDisconnect").map(|n| n.args).collect();
    assert_eq!(jump_disc.len(), 2);
    assert!(jump_disc.contains(&vec![jb_oid, PyRep::Integer(macho_client_b), jb_ref]));
    assert!(jump_disc.contains(&vec![js_oid, PyRep::Integer(macho_client_b), js_ref]));

    // Dock in destination system -> disconnects newly bound solar-system beyonce + scanMgr
    let dest_sys = jump_edge.to_solar_system_id;
    let dest_st = ctx.sde.stations.values().find(|st| st.solar_system_id == dest_sys).expect("dest station").clone();
    ctx.advance_secs(12);
    let (_db_bid, db_oid, db_ref) = macho_bind(&ctx, &mut sess_b, "beyonce", dest_sys as i64).await;
    let (_ds_bid, ds_oid, ds_ref) = macho_bind(&ctx, &mut sess_b, "scanMgr", dest_sys as i64).await;
    assert!(ctx.systems.get_or_spawn(dest_sys).set_ball_position(ship_b, dest_st.position + DVec3::new(1_000.0, 0.0, 0.0)).await);
    let _ = drain_all(&ctx, &mut sess_b, PILOT_B);
    rpc(&ctx, &mut sess_b, "stationSvc", "Dock", &[PyRep::Integer(dest_st.station_id)]).await.expect("Dock");
    let _ = sess_b.drain_notifications();
    let dock_disc: Vec<_> = ctx.drain_notifications_for_char(PILOT_B).into_iter().filter(|n| n.event == "OnMachoObjectDisconnect").map(|n| n.args).collect();
    assert!(dock_disc.contains(&vec![db_oid, PyRep::Integer(macho_client_b), db_ref]));
    assert!(dock_disc.contains(&vec![ds_oid, PyRep::Integer(macho_client_b), ds_ref]));

    // Undock from station -> disconnects station + repairSvc bound objects; UnBind -> disconnects corpRegistry
    ctx.advance_secs(12);
    let (_st_bid, st_oid, st_ref) = macho_bind(&ctx, &mut sess_b, "station", dest_st.station_id).await;
    let (_rp_bid, rp_oid, rp_ref) = macho_bind(&ctx, &mut sess_b, "repairSvc", dest_st.station_id).await;
    let _ = drain_all(&ctx, &mut sess_b, PILOT_B);
    rpc(&ctx, &mut sess_b, "stationSvc", "Undock", &[]).await.expect("Undock");
    let _ = sess_b.drain_notifications();
    let undock_disc: Vec<_> = ctx.drain_notifications_for_char(PILOT_B).into_iter().filter(|n| n.event == "OnMachoObjectDisconnect").map(|n| n.args).collect();
    assert_eq!(undock_disc.len(), 2);
    assert!(undock_disc.contains(&vec![st_oid, PyRep::Integer(macho_client_b), st_ref]));
    assert!(undock_disc.contains(&vec![rp_oid, PyRep::Integer(macho_client_b), rp_ref]));

    let corp_b = sess_b.corporation_id.unwrap_or(1_000_009);
    let (cr_bid, cr_oid, cr_ref) = macho_bind(&ctx, &mut sess_b, "corpRegistry", corp_b).await;
    let _ = drain_all(&ctx, &mut sess_b, PILOT_B);
    rpc(&ctx, &mut sess_b, "corpRegistry", "UnBind", &[PyRep::Integer(cr_bid as i64)]).await.expect("UnBind");
    let _ = sess_b.drain_notifications();
    let unbind_disc: Vec<_> = ctx.drain_notifications_for_char(PILOT_B).into_iter().filter(|n| n.event == "OnMachoObjectDisconnect").map(|n| n.args).collect();
    assert_eq!(unbind_disc, vec![vec![cr_oid, PyRep::Integer(macho_client_b), cr_ref]]);

    // Pod Pilot C via weapon fire with bound beyonce object -> 3-arg OnMachoObjectDisconnect
    let (_pc_bid, pc_oid, pc_ref) = macho_bind(&ctx, &mut sess_c, "beyonce", SYS_JITA as i64).await;
    let mut pod_cs = ctx.build_ship_combat_state(PILOT_C, pod_c, 670);
    pod_cs.is_cloaked = false;
    pod_cs.gate_cloak_remaining_ticks = 0;
    pod_cs.undock_invulnerable_remaining_ticks = 0;
    pod_cs.shield_hp = 0.0;
    pod_cs.armor_hp = 0.0;
    pod_cs.structure_hp = 1.0;
    let _ = jita
        .spawn_ball_with_meta(
            Ball {
                id: pod_c, type_id: 670, position: DVec3::new(2_500.0, 0.0, 0.0), velocity: DVec3::ZERO,
                max_velocity: 200.0, inertia: 1.0, mass: 50_000.0, radius: 25.0, speed_fraction: 0.0, mode: MovementMode::Stop,
            },
            pod_cs,
            ctx.build_ship_slim_meta(PILOT_C, 670),
        )
        .await;
    lock_target(&ctx, &mut sess_a, SYS_JITA, ship_a, pod_c).await;
    let _ = drain_all(&ctx, &mut sess_c, PILOT_C);
    let mut pod_notifs = Vec::new();
    for _ in 0..8 {
        rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(a_gun_id), PyRep::String("projectileFired".into()), PyRep::Integer(pod_c)])
            .await
            .expect("fire at pod_c");
        pod_notifs.extend(drain_all(&ctx, &mut sess_c, PILOT_C));
        if pod_notifs.iter().any(|(e, _)| e == "OnMachoObjectDisconnect") {
            break;
        }
        ctx.advance_secs(5);
    }
    let disc_args = find_notif(&pod_notifs, "OnMachoObjectDisconnect");
    let macho_client_c = (1_000_000_000_000_u64 + sess_c.session_id) as i64;
    assert_eq!(disc_args, &[pc_oid, PyRep::Integer(macho_client_c), pc_ref]);

    // 12. OnWormholeJumpCancel (0-arg) across out-of-range, no-destination, and polarized branches
    let wh_ball_id = 710_000_199_i64;
    let _ = jita
        .spawn_ball_with_meta(
            Ball {
                id: wh_ball_id,
                type_id: 26272,
                position: DVec3::new(50_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1_000_000_000.0,
                radius: 500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            Default::default(),
            SlimItemMeta {
                group_id: 988,
                category_id: 2,
                owner_id: 0,
                char_id: None,
                corp_id: -1,
                alliance_id: -1,
                security_status: 0.0,
                is_cloaked: false, ..Default::default()
            },
        )
        .await;
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    {
        let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
        let st = cw.get_or_create(PILOT_A);
        st.criminal_flag_until_unix = 0;
        st.pending_concord_arrival = None;
    }
    let wh_err = rpc(&ctx, &mut sess_a, "wormholeMgr", "WormholeJump", &[PyRep::Integer(wh_ball_id)])
        .await
        .expect_err("wormhole outside range must fail");
    assert_eq!(wh_err.code, "OutsideWormholeJumpRange");
    assert_eq!(find_notif(&drain_all(&ctx, &mut sess_a, PILOT_A), "OnWormholeJumpCancel"), &[]);

    // Move ship_a within 2500m of wormhole and test NoWormholeDestination + WormholePolarized without deadlock
    if let Ok(Some((_, mut sb))) = jita.get_ball_snapshot(ship_a).await {
        sb.position = DVec3::new(49_500.0, 0.0, 0.0);
        let _ = jita.spawn_ball(sb).await;
    }
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.system_states.get_mut(&SYS_JITA) {
            st.wormhole_destination_system_id = None;
        }
    });
    let no_dest_err = rpc(&ctx, &mut sess_a, "wormholeMgr", "WormholeJump", &[PyRep::Integer(wh_ball_id)])
        .await
        .expect_err("wormhole without destination must fail");
    assert_eq!(no_dest_err.code, "NoWormholeDestination");
    assert_eq!(find_notif(&drain_all(&ctx, &mut sess_a, PILOT_A), "OnWormholeJumpCancel"), &[]);
    assert!(ctx.db.with_snapshot(|s| s.characters.contains_key(&PILOT_A)));

    let pol_now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.entry(SYS_JITA).or_default().wormhole_destination_system_id = Some(30_000_144);
        snap.wh_polarizations.insert((PILOT_A, 30_000_144), pol_now + 300);
    });
    let pol_err = rpc(&ctx, &mut sess_a, "wormholeMgr", "WormholeJump", &[PyRep::Integer(wh_ball_id)])
        .await
        .expect_err("polarized wormhole jump must fail");
    assert_eq!(pol_err.code, "WormholePolarized");
    assert_eq!(find_notif(&drain_all(&ctx, &mut sess_a, PILOT_A), "OnWormholeJumpCancel"), &[]);
    assert!(ctx.db.with_snapshot(|s| s.characters.contains_key(&PILOT_A)));

    // 13. OnRemoteMessage (3-arg) via GM /heal slash command
    sess_a.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
    rpc(&ctx, &mut sess_a, "slash", "SlashCmd", &[PyRep::String("/heal".into())])
        .await
        .expect("GM /heal");
    let heal_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let remote_args = find_notif(&heal_notifs, "OnRemoteMessage");
    assert_eq!(remote_args.len(), 3);
    assert_eq!(remote_args[0], PyRep::String("CustomNotify".into()));
    assert!(remote_args[1].dict_get("notify").and_then(|v| v.as_str()).is_some_and(|s| !s.is_empty()));
    assert_eq!(remote_args[2], PyRep::None);
}

// parity: notify:OnMoonScanComplete, notify:OnNewMoonProbe, notify:OnRemoveMoonProbe
// parity: notify:OnScanNoMaterials
#[tokio::test]
async fn test_moon_scan_complete_wire_notification_and_pochven_no_materials() {
    eve_testkit::attest(&[
        "notify:OnMoonScanComplete",
        "notify:OnNewMoonProbe",
        "notify:OnRemoveMoonProbe",
        "notify:OnScanNoMaterials",
    ]);

    async fn wire_call(
        ctx: &ServerContext,
        sess: &mut SessionState,
        svc: &str,
        method: &str,
        args: &[PyRep],
    ) -> PyRep {
        let kw = HashMap::new();
        let mut h = eve_testkit::client_harness::ClientHarness::new(
            crate::common::SessionBorrowWireTransport {
                ctx,
                session: sess,
                preserve_char_notifications: true,
            },
        );
        h.call_ok(svc, None, method, args, &kw).await
    }

    let ctx = new_ctx();
    ctx.db
        .set_account_role("demo", eve_machonet::service_roles::ROLE_GM_DEFAULT)
        .expect("set GM role");
    let mut sess = SessionState::new(7_190);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    wire_call(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "SelectCharacterID",
        &[PyRep::Integer(PILOT_A)],
    )
    .await;

    for cmd in [
        "/giveskill 3412 5",
        "/giveskill 3551 5",
        "/giveskill 3426 5",
        "/giveskill 3413 5",
        "/giveskill 32918 5",
    ] {
        wire_call(&ctx, &mut sess, "slash", "SlashCmd", &[PyRep::String(cmd.into())]).await;
    }

    let ship_kv = wire_call(
        &ctx,
        &mut sess,
        "slash",
        "SlashCmd",
        &[PyRep::String("/giveitem 32880 1".into())],
    )
    .await;
    let ship_id = ship_kv
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("Venture itemID");
    ctx.advance_secs(12);
    wire_call(&ctx, &mut sess, "ship", "Board", &[PyRep::Integer(ship_id)]).await;
    ctx.advance_secs(12);

    let fit_kv = wire_call(
        &ctx,
        &mut sess,
        "slash",
        "SlashCmd",
        &[PyRep::String("/fit me 33272".into())],
    )
    .await;
    let moon_launcher_id = fit_kv
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("Survey Probe Launcher II itemID");

    wire_call(&ctx, &mut sess, "stationSvc", "Undock", &[]).await;
    ctx.advance_secs(12);
    wire_call(
        &ctx,
        &mut sess,
        "slash",
        "SlashCmd",
        &[PyRep::String("/giveitem 18637 4".into())],
    )
    .await;

    let jita = ctx.systems.get_or_spawn(SYS_JITA);
    let moon_jita_pos = jita.get_ball_snapshot(MOON_JITA).await.unwrap().unwrap().1.position;
    let ship_near_jita_moon = moon_jita_pos - DVec3::new(10_000_000.0, 0.0, 0.0);
    if let Ok(Some((_, mut sb))) = jita.get_ball_snapshot(ship_id).await {
        sb.position = ship_near_jita_moon;
        sb.velocity = (moon_jita_pos - ship_near_jita_moon).normalize() * 100.0;
        let _ = jita.spawn_ball(sb).await;
    }
    let _ = drain_all(&ctx, &mut sess, PILOT_A);

    let moon_launch = wire_call(
        &ctx,
        &mut sess,
        "dogmaIM",
        "Activate",
        &[
            PyRep::Integer(moon_launcher_id),
            PyRep::String("useMissiles".into()),
            PyRep::Integer(MOON_JITA),
        ],
    )
    .await;
    let probe_id = moon_launch
        .dict_get("probeID")
        .and_then(|v| v.as_i64())
        .expect("probeID");

    let new_probe_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    let new_probe_args = find_notif(&new_probe_notifs, "OnNewMoonProbe");
    assert_eq!(new_probe_args.len(), 1);
    assert_eq!(
        new_probe_args[0].dict_get("probeID").and_then(|v| v.as_i64()),
        Some(probe_id)
    );
    assert_eq!(
        new_probe_args[0].dict_get("typeID").and_then(|v| v.as_i64()),
        Some(18637)
    );
    assert_eq!(
        new_probe_args[0].dict_get("moonID").and_then(|v| v.as_i64()),
        Some(MOON_JITA)
    );
    assert!(
        new_probe_args[0]
            .dict_get("expiry")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            > 0
    );

    ctx.advance_secs(140);
    let scan_done_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    let moon_scan_args = find_notif(&scan_done_notifs, "OnMoonScanComplete");
    assert_eq!(moon_scan_args.len(), 2);
    assert_eq!(moon_scan_args[0], PyRep::Integer(MOON_JITA));
    let PyRep::Dict(moon_ores) = &moon_scan_args[1] else {
        panic!("expected Dict for OnMoonScanComplete resources");
    };
    assert!(!moon_ores.is_empty());
    let mut total_frac = 0.0;
    for (k, v) in moon_ores {
        let tid = k.as_i64().expect("ore typeID") as u32;
        let frac = v.as_f64().expect("ore fraction");
        assert!(ctx.sde.types.contains_key(&tid) && (0.0..=1.0).contains(&frac));
        total_frac += frac;
    }
    assert!(
        (total_frac - 1.0).abs() < 1e-4,
        "moon ore fractions must sum to 1.0, got {total_frac}"
    );
    assert_eq!(
        find_notif(&scan_done_notifs, "OnRemoveMoonProbe"),
        &[PyRep::Integer(probe_id)]
    );

    wire_call(
        &ctx,
        &mut sess,
        "slash",
        "SlashCmd",
        &[PyRep::String(format!("/tr {SYS_POCHVEN_KUHARAH}"))],
    )
    .await;
    let pochven = ctx.systems.get_or_spawn(SYS_POCHVEN_KUHARAH);
    let moon_poch_pos = pochven
        .get_ball_snapshot(MOON_POCHVEN)
        .await
        .unwrap()
        .unwrap()
        .1
        .position;
    let ship_near_poch_moon = moon_poch_pos - DVec3::new(10_000_000.0, 0.0, 0.0);
    if let Ok(Some((_, mut sb))) = pochven.get_ball_snapshot(ship_id).await {
        sb.position = ship_near_poch_moon;
        sb.velocity = (moon_poch_pos - ship_near_poch_moon).normalize() * 100.0;
        let _ = pochven.spawn_ball(sb).await;
    }
    ctx.advance_secs(15);
    wire_call(
        &ctx,
        &mut sess,
        "dogmaIM",
        "Activate",
        &[
            PyRep::Integer(moon_launcher_id),
            PyRep::String("useMissiles".into()),
            PyRep::Integer(MOON_POCHVEN),
        ],
    )
    .await;
    let _ = drain_all(&ctx, &mut sess, PILOT_A);
    ctx.advance_secs(140);
    let poch_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(
        find_notif(&poch_notifs, "OnScanNoMaterials"),
        &[PyRep::Integer(MOON_POCHVEN)]
    );
}
