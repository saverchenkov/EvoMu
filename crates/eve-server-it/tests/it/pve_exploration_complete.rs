//! Phase 8 (`W-3` & `W-4`) Complete PvE Exploration:
//! Combat Anomalies, Escalations, DED Complexes, Sansha Incursions,
//! Homefront Operations, Metaliminal Storms, Drifter Hives & Triglavian Sites.

use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, DamageVector, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::services::pve_exploration::with_pve_exploration_reg;
use eve_server::services::pve_special_sites::{
    advance_pve_special_clock, ensure_special_sites_spawned, record_system_interference_activity,
};
use glam::DVec3;
use std::collections::HashMap;

async fn clear_site_wave_npcs(ctx: &ServerContext, solar_system_id: u32, site_id: &str) {
    let ball_ids = with_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system.get(&solar_system_id).and_then(|l| l.iter().find(|s| s.site_id == site_id)).map(|s| s.active_npc_ball_ids.clone()).unwrap_or_default()
    });
    let sys_handle = ctx.systems.get_or_spawn(solar_system_id);
    for bid in ball_ids {
        let _ = sys_handle.apply_damage(bid, DamageVector { em: 50_000.0, thermal: 50_000.0, kinetic: 50_000.0, explosive: 50_000.0 }).await;
    }
}

async fn kill_site_wave_npcs(ctx: &ServerContext, solar_system_id: u32, site_id: &str) {
    let ball_ids = with_pve_exploration_reg(ctx, |reg| {
        reg.sites_by_system.get(&solar_system_id).and_then(|l| l.iter().find(|s| s.site_id == site_id)).map(|s| s.active_npc_ball_ids.clone()).unwrap_or_default()
    });
    let sys_handle = ctx.systems.get_or_spawn(solar_system_id);
    for bid in ball_ids {
        let _ = sys_handle.apply_damage_with_attacker(bid, DamageVector { em: 1.0e7, thermal: 1.0e7, kinetic: 1.0e7, explosive: 1.0e7 }, Some(90_000_001)).await;
    }
}

async fn create_in_space_session(
    ctx: &ServerContext,
    session_id: u64,
    solar_system_id: u32,
    ship_id: i64,
    ship_type_id: u32,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    ctx.dispatch_rpc(&mut sess, "authentication", None, "Login", &[PyRep::String("demo".into()), PyRep::String("demo-secret".into())], &kw, None).await.expect("Login");
    ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(90_000_001)], &kw, None).await.expect("SelectCharacterID");

    sess.solar_system_id = Some(solar_system_id);
    sess.station_id = None;
    sess.structure_id = None;
    sess.ship_id = Some(ship_id);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = None; ch.structure_id = None; ch.solar_system_id = solar_system_id; ch.active_ship_id = ship_id;
        }
        snap.items.insert(ship_id, InventoryItemRecord {
            item_id: ship_id, type_id: ship_type_id, owner_id: 90_000_001, location_id: solar_system_id as i64,
            flag: InventoryFlag::Hangar, quantity: 1, singleton: true, ..Default::default()
        });
    });

    let sys_handle = ctx.systems.get_or_spawn(solar_system_id);
    let _ = sys_handle.spawn_ball(Ball {
        id: ship_id, type_id: ship_type_id, position: DVec3::ZERO, velocity: DVec3::ZERO,
        max_velocity: 365.0, inertia: 1.0, mass: 1_067_000.0, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop,
    }).await;
    sess
}

// ============================================================================
// 1. Combat Anomalies (True-Sec Tiers & Faction Waves), Escalations & Expeditions
// ============================================================================
#[tokio::test]
async fn test_pve_combat_anomalies_waves_and_escalations() {
    // parity: feat:pve.combat-anomalies, rpc:dungeonExplorationMgr.GetMyEscalatingPathDetails
    eve_testkit::attest(&["feat:pve.combat-anomalies"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let kw = HashMap::new();
    let mut sess = create_in_space_session(&ctx, 8101, 30_000_142, 710_001_001, 587).await;

    // 1. Verify regional pirate faction anomalies across 4 empires
    for (sys, expected_kw) in [(30_000_142_u32, "Guristas"), (30_002_187, "Blood"), (30_002_659, "Serpentis"), (30_002_510, "Angel")] {
        if sys != 30_000_142 {
            // PVE-081: remote unseeded systems must return empty read-only without fabricating fake sites.
            let unseeded_rep = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "GetCombatAnomalyInstances", &[PyRep::Integer(sys as i64)], &kw, None).await.expect("GetCombatAnomalyInstances unseeded remote");
            assert!(matches!(unseeded_rep, PyRep::List(ref l) if l.is_empty()), "Unseeded remote system {sys} must return empty anomalies");
            eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, sys).await;
        } else {
            eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, sys).await;
        }
        let rep = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "GetCombatAnomalyInstances", &[PyRep::Integer(sys as i64)], &kw, None).await.expect("GetCombatAnomalyInstances");
        let PyRep::List(list) = &rep else { panic!("Expected List") };
        assert!(!list.is_empty(), "Must spawn anomalies for system {sys}");
        let names: Vec<&str> = list.iter().filter_map(|x| x.dict_get("dungeonName").and_then(|v| v.as_str())).collect();
        assert!(names.iter().any(|n| n.contains(expected_kw)), "System {sys} must spawn {expected_kw} anomalies: {names:?}");
    }

    // 2. True-sec combat anomaly tiers: High-Sec (Hideaway), Low-Sec (Vigil/Haven), Null-Sec (Sanctum)
    eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, 30_002_813).await;
    let ls_rep = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "GetCombatAnomalyInstances", &[PyRep::Integer(30_002_813)], &kw, None).await.expect("Low-sec combat anomalies");
    let PyRep::List(ls_list) = &ls_rep else { panic!("Expected List") };
    let ls_names: Vec<&str> = ls_list.iter().filter_map(|x| x.dict_get("dungeonName").and_then(|v| v.as_str())).collect();
    assert!(ls_names.iter().any(|n| n.contains("Vigil") || n.contains("Haven")), "Low-sec must spawn Vigil/Haven: {ls_names:?}");

    eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, 30_002_904).await;
    let ns_rep = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "GetCombatAnomalyInstances", &[PyRep::Integer(30_002_904)], &kw, None).await.expect("Null-sec combat anomalies");
    let PyRep::List(ns_list) = &ns_rep else { panic!("Expected List") };
    let ns_names: Vec<&str> = ns_list.iter().filter_map(|x| x.dict_get("dungeonName").and_then(|v| v.as_str())).collect();
    assert!(ns_names.iter().any(|n| n.contains("Sanctum")), "Null-sec must spawn Sanctum: {ns_names:?}");

    // 3. Enter High-Sec Guristas Hideaway: Wave 1 -> Wave 2 -> Complete + Escalate
    let site_id = "PVE-ANOM-30000142-1";
    let anom_pos = eve_server::services::pve_exploration::with_pve_exploration_reg(&ctx, |reg| {
        reg.sites_by_system.get(&30_000_142).and_then(|l| l.iter().find(|s| s.site_id == site_id)).map(|s| s.position).unwrap_or([0.0; 3])
    });
    let _ = ctx.systems.get_or_spawn(30_000_142).set_ball_position(710_001_001, DVec3::from_array(anom_pos) + DVec3::new(500.0, 0.0, 0.0)).await;
    let alive_err = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "EnterCombatAnomaly", &[PyRep::String(site_id.into()), PyRep::Bool(true)], &kw, None).await.expect_err("Cannot advance wave while NPCs are alive");
    assert_eq!(alive_err.code, "WaveNpcsRemaining");

    clear_site_wave_npcs(&ctx, 30_000_142, site_id).await;
    let wave2_rep = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "EnterCombatAnomaly", &[PyRep::String(site_id.into()), PyRep::Bool(true)], &kw, None).await.expect("Advance to Wave 2");
    assert_eq!(wave2_rep.dict_get("currentWave").and_then(|v| v.as_i64()), Some(2));
    assert_eq!(wave2_rep.dict_get("completed").and_then(|v| v.as_bool()), Some(false));

    clear_site_wave_npcs(&ctx, 30_000_142, site_id).await;
    // Seed 3 gives SplitMix64 first draw 0.1135 < 0.20 (natural 20% escalation roll)
    ctx.set_mechanic_rng_seed(Some(3));
    let done_rep = ctx.dispatch_rpc(&mut sess, "scanSvc", None, "EnterCombatAnomaly", &[PyRep::String(site_id.into()), PyRep::Bool(true)], &kw, None).await.expect("Clear final Wave 2");
    assert_eq!(done_rep.dict_get("completed").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(done_rep.dict_get("escalated").and_then(|v| v.as_bool()), Some(true));

    // Verify OnCosmicAnomalyRemoved and OnEscalatingPathMessage notifications were pushed
    let notifs = sess.drain_notifications();
    assert!(notifs.iter().any(|n| n.0 == "OnCosmicAnomalyRemoved"));
    assert!(notifs.iter().any(|n| n.0 == "OnEscalatingPathMessage"));

    // 4. Query dungeonExplorationMgr.GetMyEscalatingPathDetails & GetEscalatingPathDungeonsEntered
    let esc_rep = ctx.dispatch_rpc(&mut sess, "dungeonExplorationMgr", None, "GetMyEscalatingPathDetails", &[], &kw, None).await.expect("GetMyEscalatingPathDetails");
    let PyRep::Rowset { columns: esc_cols, rows: esc_rows } = &esc_rep else { panic!("Expected Rowset from GetMyEscalatingPathDetails") };
    assert!(!esc_rows.is_empty(), "Active escalation must be returned in journal");
    let first_esc = &esc_rows[0];
    let dest_sys_idx = esc_cols.iter().position(|c| c == "destinationSolarSystemID").unwrap();
    let step_idx = esc_cols.iter().position(|c| c == "stepIndex").unwrap();
    assert!(matches!(first_esc[dest_sys_idx], PyRep::Integer(_)));
    assert_eq!(first_esc[step_idx].as_i64(), Some(1));

    let entered_rep = ctx.dispatch_rpc(&mut sess, "dungeonExplorationMgr", None, "GetEscalatingPathDungeonsEntered", &[], &kw, None).await.expect("GetEscalatingPathDungeonsEntered");
    let PyRep::List(entered_list) = &entered_rep else { panic!("Expected List") };
    assert!(!entered_list.is_empty(), "Source dungeon must be recorded in entered dungeons");
}

// ============================================================================
// 2. Combat Signatures, DED Complexes, Ship Restrictions & Faction Loot
// ============================================================================
#[tokio::test]
async fn test_pve_combat_signatures_and_ded_complexes_restrictions_and_loot() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ensure_special_sites_spawned(&ctx).await;
    let kw = HashMap::new();
    let mut sess = create_in_space_session(&ctx, 8102, 30_000_142, 710_001_002, 587).await;

    // 1. Verify seeded DED 3/10 complex names across regional pirate factions
    for (sys, exp_name) in [(30_000_142_u32, "Guristas Guerilla Grounds"), (30_002_187, "Blood Raider Human Farm"), (30_002_659, "Serpentis Narcotic Warehouses"), (30_002_510, "Angel Creo-Corp Mining")] {
        eve_server::services::pve_exploration::ensure_system_pve_sites_seeded(&ctx, sys).await;
        let ded_sig_id = format!("DED-{sys}-3");
        let name = with_pve_exploration_reg(&ctx, |reg| reg.sites_by_system[&sys].iter().find(|s| s.site_id == ded_sig_id).map(|s| s.dungeon_name.clone()));
        assert_eq!(name.as_deref(), Some(exp_name));
    }
    assert_eq!(eve_server::services::pve_exploration::ded_complex_for_rating(&ctx.sde, 30_002_510, 8), (5203, "Angel Naval Shipyard"));

    // 2. Verify DED 1/10..10/10 ship size gate restrictions (`keeper.CanEnterDungeonInCurrentShip` & `EnterNextDungeonRoom`)
    let can_frigate = ctx.dispatch_rpc(&mut sess, "keeper", None, "CanEnterDungeonInCurrentShip", &[PyRep::Integer(1)], &kw, None).await.expect("CanEnterDungeonInCurrentShip Rifter in 1/10");
    assert_eq!(can_frigate.dict_get("canEnter").and_then(|v| v.as_bool()), Some(true));

    // Switch pilot into a Raven Battleship (type_id 638) -> rejected by DED 3/10 gate!
    let raven_ship_id = 710_001_099_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.active_ship_id = raven_ship_id; }
        snap.items.insert(raven_ship_id, InventoryItemRecord {
            item_id: raven_ship_id, type_id: 638, owner_id: 90_000_001,
            location_id: 30_000_142, flag: InventoryFlag::Hangar, quantity: 1, singleton: true, ..Default::default()
        });
    });
    sess.ship_id = Some(raven_ship_id);
    let gate_err = ctx.dispatch_rpc(&mut sess, "keeper", None, "EnterNextDungeonRoom", &[PyRep::String("DED-30000142-3".into())], &kw, None).await.expect_err("Battleship must be rejected by DED 3/10 gate");
    assert_eq!(gate_err.code, "ShipSizeRestricted");

    // Switch back to Rifter (587) at the gate; rooms advance by gate, and the final-room overseer kill
    // (in-space damage pipeline) drops the Overseer wreck holding SDE Overseer's Personal Effects
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.active_ship_id = 710_001_002; }
    });
    sess.ship_id = Some(710_001_002);
    let ded_pos = with_pve_exploration_reg(&ctx, |reg| reg.sites_by_system[&30_000_142].iter().find(|s| s.site_id == "DED-30000142-3").unwrap().position);
    let _ = ctx.systems.get_or_spawn(30_000_142).spawn_ball(Ball {
        id: 710_001_002, type_id: 587, position: DVec3::from_array(ded_pos), velocity: DVec3::ZERO,
        max_velocity: 365.0, inertia: 1.0, mass: 1_067_000.0, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop,
    }).await;
    for wave in 1..=3 {
        kill_site_wave_npcs(&ctx, 30_000_142, "DED-30000142-3").await;
        if wave < 3 {
            let step_rep = ctx.dispatch_rpc(&mut sess, "keeper", None, "EnterNextDungeonRoom", &[PyRep::String("DED-30000142-3".into())], &kw, None).await.expect("EnterNextDungeonRoom in Rifter");
            assert_eq!(step_rep.dict_get("currentWave").and_then(|v| v.as_i64()), Some(wave + 1));
        }
    }
    let (ope_tid, _) = eve_server::services::pve_exploration_sites::overseer_effects_for_rating(&ctx.sde, 3).expect("OPE");
    let has_ope = ctx.db.with_snapshot(|snap| snap.items.values().any(|i| i.type_id == ope_tid && snap.items.get(&i.location_id).is_some_and(|w| w.type_id == 26473)));
    assert!(has_ope, "Overseer wreck must hold the SDE Overseer's Personal Effects");
}


// ============================================================================
// 4. Homefront Ops, Storms, Drifter Hives, Triglavian Sites & Interference
// ============================================================================
#[tokio::test]
async fn test_pve_homefront_storms_drifter_hives_triglavian_and_interference() {
    // parity: feat:pve.metaliminal-storms, feat:pve.interference, rpc:map.GetAllRoamingWeatherSystems, rpc:solarsystemInterferenceMgr.GetLocalInterferenceState
    eve_testkit::attest(&["feat:pve.metaliminal-storms", "feat:pve.interference"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ensure_special_sites_spawned(&ctx).await;
    let kw = HashMap::new();
    let mut sess = create_in_space_session(&ctx, 8107, 30_000_142, 710_001_007, 587).await;

    // 1. Homefront Operations
    let hf_init = ctx.dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetHomefrontSiteInstances", &[PyRep::Integer(30_000_142)], &kw, None).await.expect("GetHomefrontSiteInstances initial");
    let PyRep::Dict(hf_dict) = &hf_init else { panic!("Expected Dict") };
    let dungeons = hf_dict.iter().find(|(k, _)| k.as_i64() == Some(30_000_142)).and_then(|(_, v)| match v { PyRep::List(d) => Some(d), _ => None }).expect("Jita sites");
    assert!(!dungeons.is_empty(), "Jita must list seeded Homefront sites");

    let hf_st = eve_server::services::pve_homefront_sites::spawn_homefront_site_for_dungeon(&ctx, 30_000_142, 10_387).expect("spawn Homefront 10_387");
    let hf_inst_id = hf_st.instance_id;
    let ship_id = sess.ship_id.expect("pilot ship id");
    let miner_mod_id = 710_999_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().insert(3386, eve_db::TrainedSkillRecord { type_id: 3386, level: 5, skill_points: 256_000.0 });
        snap.items.insert(miner_mod_id, InventoryItemRecord {
            item_id: miner_mod_id, type_id: 483, owner_id: 90_000_001,
            location_id: ship_id, flag: InventoryFlag::HiSlot0, quantity: 1, singleton: true, ..Default::default()
        });
        snap.module_online_states.insert(miner_mod_id, true);
    });
    ctx.invalidate_ship_fitting(ship_id);

    let jita_sys = ctx.systems.get_or_spawn(30_000_142);
    jita_sys.set_ball_position(ship_id, hf_st.site_position + DVec3::new(500.0, 0.0, 0.0)).await;
    let bound_jita = ctx.dispatch_rpc(&mut sess, "beyonce", None, "MachoBindObject", &[PyRep::Integer(30_000_142), PyRep::None], &kw, None).await.expect("bind beyonce");
    let jita_beyonce = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&bound_jita).expect("jita beyonce bound id");
    ctx.dispatch_rpc(&mut sess, "beyonce", Some(jita_beyonce), "ActivateAccelerationGate", &[PyRep::Integer(hf_st.outer_gate_ball_id)], &kw, None).await.expect("ActivateAccelerationGate in Rifter");

    let rock_id = match eve_server::services::pve_homefront_sites::get_homefront_runtime_state(&ctx, hf_inst_id).unwrap().progress {
        eve_server::services::pve_homefront_sites::HomefrontArchetypeProgress::MetaliminalMeteoroid { meteoroid_ball_id, .. } => meteoroid_ball_id,
        other => panic!("expected MetaliminalMeteoroid, got {other:?}"),
    };
    let rock_pos = jita_sys.get_ball_snapshot(rock_id).await.unwrap().expect("rock ball").1.position;
    jita_sys.set_ball_position(ship_id, rock_pos + DVec3::new(1_000.0, 0.0, 0.0)).await;

    let init_bal = ctx.db.with_snapshot(|s| s.characters[&90_000_001].balance.0);
    let _ = ctx.drain_notifications_for_char(90_000_001);
    ctx.dispatch_rpc(&mut sess, "dogmaIM", None, "Mine", &[PyRep::Integer(rock_id)], &kw, None).await.expect("dogmaIM.Mine");
    let rem = match eve_server::services::pve_homefront_sites::get_homefront_runtime_state(&ctx, hf_inst_id).unwrap().progress {
        eve_server::services::pve_homefront_sites::HomefrontArchetypeProgress::MetaliminalMeteoroid { remaining_units, .. } => remaining_units,
        _ => unreachable!(),
    };
    if rem > 0 {
        eve_server::services::pve_homefront_sites::metaliminal_mine_mutanite(&ctx, &sess, hf_inst_id, rem, 0).unwrap();
    }
    if !eve_server::services::pve_homefront_sites::get_homefront_runtime_state(&ctx, hf_inst_id).unwrap().completed {
        eve_server::services::pve_homefront_sites::complete_homefront_operation_and_pay(&ctx, &sess, hf_inst_id).await.expect("complete_homefront_operation_and_pay");
    }

    let after_bal = ctx.db.with_snapshot(|s| s.characters[&90_000_001].balance.0);
    assert!(after_bal > init_bal, "Homefront completion must pay ISK to pilot");
    assert!(ctx.db.with_snapshot(|s| s.wallet_journal.iter().any(|j| j.character_id == 90_000_001 && j.reason.contains("Homefront Operation Payout"))));
    assert!(ctx.drain_notifications_for_char(90_000_001).iter().any(|n| n.event == "OnAccountChange"));

    let hf_rep = ctx.dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetHomefrontSiteInstances", &[PyRep::Integer(30_000_142)], &kw, None).await.expect("GetHomefrontSiteInstances after completion");
    let PyRep::Dict(hf_after_dict) = &hf_rep else { panic!("Expected Dict") };
    let dungeons_after = hf_after_dict.iter().find(|(k, _)| k.as_i64() == Some(30_000_142)).and_then(|(_, v)| match v { PyRep::List(d) => Some(d), _ => None }).expect("Jita sites after");
    let after_instances: Vec<i64> = dungeons_after.iter().filter_map(|e| e.dict_get("instanceID").and_then(|v| v.as_i64())).collect();
    assert!(!after_instances.contains(&hf_inst_id), "Completed Homefront instance must not be returned");

    // 2. Metaliminal Roaming Storms
    let storms_before = ctx.dispatch_rpc(&mut sess, "map", None, "GetAllRoamingWeatherSystems", &[], &kw, None).await.expect("GetAllRoamingWeatherSystems initial");
    let PyRep::List(sb_list) = &storms_before else { panic!("Expected List") };
    assert!(!sb_list.is_empty(), "Must return roaming weather systems");
    let loc_before = sb_list[0].dict_get("locationID").and_then(|v| v.as_i64()).expect("locationID");
    let scene_type = sb_list[0].dict_get("sceneType").and_then(|v| v.as_i64()).expect("sceneType");
    assert!(scene_type == 1 || scene_type == 4, "sceneType must match client expectations (1 or 4)");
    advance_pve_special_clock(&ctx, 48 * 3_600);
    let storms_after = ctx.dispatch_rpc(&mut sess, "map", None, "GetAllRoamingWeatherSystems", &[], &kw, None).await.expect("GetAllRoamingWeatherSystems after clock step");
    let PyRep::List(sa_list) = &storms_after else { panic!("Expected List") };
    let loc_after = sa_list[0].dict_get("locationID").and_then(|v| v.as_i64()).expect("locationID after");
    assert_ne!(loc_before, loc_after, "Roaming Metaliminal storm systems must move");

    // 3. Wormhole Drifter Hives (Barbican)
    let hive_reg = eve_server::services::pve_special_sites::get_drifter_hive_for_system(&ctx, 31_000_001).expect("Barbican Hive");
    assert_eq!(hive_reg.dungeon_name, "Barbican Hive");
    assert_eq!(hive_reg.element_type_id, 34_557);
    let trig_wh = ctx.dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetTriglavianSiteInstances", &[PyRep::Integer(31_000_001)], &kw, None).await.expect("GetTriglavianSiteInstances for Drifter Hive system");
    let PyRep::Dict(trig_wh_dict) = &trig_wh else { panic!("Expected Dict") };
    let PyRep::List(trig_wh_dng) = &trig_wh_dict[0].1 else { panic!("Expected inner List") };
    assert!(trig_wh_dng.is_empty(), "Drifter Hive wormhole systems must not return fake Triglavian sites");

    // 4. Triglavian Minor Victory Systems query & dynamic site completion
    let vic_systems = ctx.dispatch_rpc(&mut sess, "map", None, "GetTriglavianMinorVictorySystems", &[], &kw, None).await.expect("GetTriglavianMinorVictorySystems");
    let PyRep::List(v_list) = &vic_systems else { panic!("Expected List") };
    assert_eq!(v_list.len(), 28, "All 28 authentic Triglavian Minor Victory systems returned");
    assert!(v_list.contains(&PyRep::Integer(30_003_076)), "Gammel is seeded as permanent Triglavian Minor Victory system");
    // No sentinel NPC ball (type 10962) is placed at the star origin of site systems
    let jita_balls = ctx.systems.get_or_spawn(30_000_142).list_balls().await.expect("Jita balls");
    assert!(!jita_balls.iter().any(|b| b.type_id == 10_962 && b.position.length() == 0.0), "No sentinel marker ball at the star");

    // Pure read query in Jita returns empty without fabricating sites
    let jita_trig_rep = ctx.dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetTriglavianSiteInstances", &[PyRep::Integer(30_000_142)], &kw, None).await.expect("GetTriglavianSiteInstances for Jita");
    let PyRep::Dict(jita_trig_dict) = &jita_trig_rep else { panic!("Expected Dict") };
    let PyRep::List(jita_trig_dng) = &jita_trig_dict[0].1 else { panic!("Expected inner List") };
    assert!(jita_trig_dng.is_empty(), "Jita must not fabricate Triglavian sites on read query");

    // Gammel (30003076) automatically contains 2 Triglavian site instances without fixture injection
    let gammel_sys = ctx.systems.get_or_spawn(30_003_076);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.solar_system_id = 30_003_076; }
    });
    sess.solar_system_id = Some(30_003_076);

    let gammel_trig = ctx.dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetTriglavianSiteInstances", &[PyRep::Integer(30_003_076)], &kw, None).await.expect("GetTriglavianSiteInstances in Gammel");
    let PyRep::Dict(gammel_dict) = &gammel_trig else { panic!("Expected Dict") };
    let PyRep::List(gammel_dng) = &gammel_dict[0].1 else { panic!("Expected inner List") };
    assert_eq!(gammel_dng.len(), 2, "Gammel minor victory system automatically contains 2 Triglavian site instances");
    let (trig_inst_id, trig_boss_bid) = eve_server::services::pve_special_sites::with_pve_special_reg(&ctx, |reg| {
        let s = &reg.triglavian_sites[&30_003_076][0];
        (s.instance_id, s.boss_npc_ball_id)
    });

    // Boss is auto-spawned per-system on the cache query; in-space kill with attribution completes the site
    assert!(gammel_sys.get_ball_snapshot(trig_boss_bid).await.unwrap().is_some(), "Gammel boss must be spawned without manual spawn_ball");
    let _ = gammel_sys.apply_damage_with_attacker(trig_boss_bid, DamageVector { em: 50_000.0, thermal: 50_000.0, kinetic: 50_000.0, explosive: 50_000.0 }, Some(90_000_001)).await;
    let again = ctx.dispatch_rpc(&mut sess, "keeper", None, "EnterNextDungeonRoom", &[PyRep::Integer(trig_inst_id)], &kw, None).await;
    assert!(again.is_err(), "Site completed by in-space kill must reject a second completion");
    let trig_after = ctx.dispatch_rpc(&mut sess, "dungeonInstanceCacheMgr", None, "GetTriglavianSiteInstances", &[PyRep::Integer(30_003_076)], &kw, None).await.expect("GetTriglavianSiteInstances after completion");
    let PyRep::Dict(trig_after_dict) = &trig_after else { panic!("Expected Dict") };
    let PyRep::List(trig_after_dng) = &trig_after_dict[0].1 else { panic!("Expected inner List") };
    assert_eq!(trig_after_dng.len(), 1, "Completed site instance removed from active instances");

    let (trig_standing, edencom_standing) = ctx.db.with_snapshot(|snap| {
        let ch = &snap.characters[&90_000_001];
        (ch.standings.get(&500_026).copied().unwrap_or(0.0), ch.standings.get(&500_027).copied().unwrap_or(0.0))
    });
    assert!(edencom_standing > 0.0 && trig_standing < 0.0);

    // 5. Solar System Interference
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.solar_system_id = 30_000_142; }
    });
    sess.solar_system_id = Some(30_000_142);
    let int_low = ctx.dispatch_rpc(&mut sess, "solarsystemInterferenceMgr", None, "GetLocalInterferenceState", &[PyRep::Integer(30_000_142)], &kw, None).await.expect("GetLocalInterferenceState initial Low");
    assert_eq!(int_low.dict_get("interferenceBand").and_then(|v| v.as_i64()), Some(1));

    record_system_interference_activity(&ctx, &mut sess, 30_000_142, 0.75);
    let int_high = ctx.dispatch_rpc(&mut sess, "solarsystemInterferenceMgr", None, "GetLocalInterferenceState", &[PyRep::Integer(30_000_142)], &kw, None).await.expect("GetLocalInterferenceState after activity");
    assert_eq!(int_high.dict_get("interferenceBand").and_then(|v| v.as_i64()), Some(3));
    assert_eq!(int_high.dict_get("bandLabel").and_then(|v| v.as_str()), Some("High"));
    let notifs = sess.drain_notifications();
    assert!(notifs.iter().any(|n| n.0 == "OnSolarsystemInterferenceChanged"));
}
