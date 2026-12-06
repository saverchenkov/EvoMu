#![forbid(unsafe_code)]
#[allow(unused_imports)]
use super::*;

// parity: notify:OnFighterTubeContentUpdate, notify:OnFighterTubeContentEmpty, notify:OnFighterTubeTaskStatus
// parity: notify:OnFighterAddedToController, notify:OnFighterAbilitySlotActivated, notify:OnFighterAbilitySlotDeactivated
// parity: notify:OnInSpaceSquadronSizeChanged, notify:OnFighterRemovedFromController, notify:OnSystemWideEffectStart, notify:OnUpdateSystemWideEffectsInfo
// parity: notify:OnEwarStart, notify:OnMutualWarsUpdated_Remote, notify:OnItemsChanged
// parity: notify:OnSignalTrackerSignatureUpdate, notify:OnSignalTrackerAnomalyUpdate, notify:OnSignalTrackerStructureUpdate
#[tokio::test]
async fn notify_batch2_fighters_ewar_mutual_wars_strip_and_tracker() {
    eve_testkit::attest(&[
        "notify:OnFighterTubeContentUpdate",
        "notify:OnFighterTubeContentEmpty",
        "notify:OnFighterTubeTaskStatus",
        "notify:OnFighterAddedToController",
        "notify:OnFighterAbilitySlotActivated",
        "notify:OnFighterAbilitySlotDeactivated",
        "notify:OnInSpaceSquadronSizeChanged",
        "notify:OnFighterRemovedFromController",
        "notify:OnSystemWideEffectStart",
        "notify:OnUpdateSystemWideEffectsInfo",
        "notify:OnEwarStart",
        "notify:OnMutualWarsUpdated_Remote",
        "notify:OnItemsChanged",
        "notify:OnSignalTrackerSignatureUpdate",
        "notify:OnSignalTrackerAnomalyUpdate",
        "notify:OnSignalTrackerStructureUpdate",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let sys_lowsec = 30_002_537_u32;
    let (carrier_id, target_ship_id) = (610_000_001_i64, 610_000_002_i64);
    let mut sess_a = login_in_space(&ctx, 8_201, "demo", "demo-secret", PILOT_A, carrier_id, 23_913, sys_lowsec, DVec3::ZERO).await;
    let mut sess_b = login_in_space(&ctx, 8_202, "other", "other-secret", PILOT_B, target_ship_id, 24_692, sys_lowsec, DVec3::new(300.0, 0.0, 0.0)).await;
    ctx.advance_secs(65);

    assert!(rpc(&ctx, &mut sess_a, "fighterMgr", "UnloadTubeToFighterBay", &[PyRep::Integer(99)]).await.is_err());

    let (fighter_item_id, bomber_item_id, smartbomb_id, scram_id, ecm_id, neut_id) = (
        610_000_010_i64, 610_000_011_i64, 610_000_020_i64, 610_000_021_i64, 610_000_022_i64, 610_000_023_i64,
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(fighter_item_id, make_item(fighter_item_id, 23_057, PILOT_A, carrier_id, InventoryFlag::FighterBay, 6, false));
        snap.items.insert(bomber_item_id, make_item(bomber_item_id, 40_362, PILOT_A, carrier_id, InventoryFlag::FighterBay, 6, false));
        snap.items.insert(smartbomb_id, make_item(smartbomb_id, 14_550, PILOT_B, target_ship_id, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(smartbomb_id, true);
        snap.items.insert(scram_id, make_item(scram_id, 447, PILOT_A, carrier_id, InventoryFlag::MedSlot0, 1, true));
        snap.module_online_states.insert(scram_id, true);
        snap.items.insert(ecm_id, make_item(ecm_id, 1_957, PILOT_A, carrier_id, InventoryFlag::MedSlot1, 1, true));
        snap.module_online_states.insert(ecm_id, true);
        snap.items.insert(neut_id, make_item(neut_id, 533, PILOT_A, carrier_id, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(neut_id, true);
        for (sid, lvl) in [(3_432, 5), (3_363, 5), (40_535, 5), (40_537, 5), (32_339, 5), (3_426, 5), (3_427, 5)] {
            snap.skills.entry(PILOT_A).or_default().insert(sid, TrainedSkillRecord { type_id: sid, level: lvl, skill_points: 256_000.0 });
        }
        snap.skills.entry(PILOT_B).or_default().insert(3_363, TrainedSkillRecord { type_id: 3_363, level: 5, skill_points: 256_000.0 });
        snap.skills.entry(PILOT_B).or_default().insert(3_424, TrainedSkillRecord { type_id: 3_424, level: 5, skill_points: 256_000.0 });
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) { ch.balance = IskCents::from_isk(500_000_000); }
        if let Some(ch) = snap.characters.get_mut(&PILOT_B) { ch.balance = IskCents::from_isk(500_000_000); }
    });
    ctx.invalidate_ship_fitting(carrier_id);
    ctx.invalidate_ship_fitting(target_ship_id);

    // 1-2. Tube load & unload
    rpc(&ctx, &mut sess_a, "fighterMgr", "LoadFightersToTube", &[PyRep::Integer(0), PyRep::Integer(fighter_item_id)]).await.expect("Load");
    let load_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(find_notif(&load_notifs, "OnFighterTubeContentUpdate"), &[PyRep::Integer(159), PyRep::Integer(fighter_item_id), PyRep::Integer(23_057), PyRep::Integer(6)]);

    let unload_rep = rpc(&ctx, &mut sess_a, "fighterMgr", "UnloadTubeToFighterBay", &[PyRep::Integer(0)]).await.expect("Unload");
    assert_eq!(unload_rep, PyRep::Bool(true));
    let unload_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(find_notif(&unload_notifs, "OnFighterTubeContentEmpty"), &[PyRep::Integer(159)]);

    // 3. Reload light & heavy bomber squadrons and launch
    rpc(&ctx, &mut sess_a, "fighterMgr", "LoadFightersToTube", &[PyRep::Integer(0), PyRep::Integer(fighter_item_id)]).await.expect("Reload 0");
    rpc(&ctx, &mut sess_a, "fighterMgr", "LoadFightersToTube", &[PyRep::Integer(1), PyRep::Integer(bomber_item_id)]).await.expect("Load 1");
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    let launch_rep = rpc(&ctx, &mut sess_a, "fighterMgr", "LaunchFightersFromTubes", &[PyRep::List(vec![PyRep::Integer(0), PyRep::Integer(1)])]).await.expect("Launch");
    let PyRep::List(ref launched_balls) = launch_rep else { panic!("expected ball list") };
    let fighter_ball_id = launched_balls[0].as_i64().expect("fighter_ball_id");
    let bomber_ball_id = launched_balls[1].as_i64().expect("bomber_ball_id");
    let launch_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let task_args = find_notif(&launch_notifs, "OnFighterTubeTaskStatus");
    assert_eq!((task_args.len(), &task_args[0], &task_args[1], &task_args[4]), (5, &PyRep::Integer(159), &PyRep::String("INSPACE".into()), &PyRep::None));
    assert_eq!(
        find_notif(&launch_notifs, "OnFighterAddedToController"),
        &[PyRep::Integer(fighter_ball_id), PyRep::Integer(23_057), PyRep::Integer(159), PyRep::Integer(6), PyRep::Dict(vec![])]
    );

    // 4. Ability slot activate (unit + point-targeted bomb) & deactivate
    rpc(&ctx, &mut sess_a, "fighterMgr", "CmdActivateAbilitySlots", &[PyRep::List(vec![PyRep::Integer(fighter_ball_id)]), PyRep::Integer(1)]).await.expect("Activate slot 1");
    let act_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let act_args = find_notif(&act_notifs, "OnFighterAbilitySlotActivated");
    assert_eq!((act_args.len(), &act_args[0], &act_args[1]), (6, &PyRep::Integer(fighter_ball_id), &PyRep::Integer(1)));

    rpc(&ctx, &mut sess_a, "fighterMgr", "CmdActivateAbilitySlots", &[PyRep::Integer(bomber_ball_id), PyRep::Integer(2), PyRep::Tuple(vec![PyRep::Real(5_000.0), PyRep::Real(0.0), PyRep::Real(0.0)])]).await.expect("Activate point bomb");
    let pt_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let pt_args = find_notif(&pt_notifs, "OnFighterAbilitySlotActivated");
    assert_eq!((pt_args.len(), &pt_args[0], &pt_args[1]), (6, &PyRep::Integer(bomber_ball_id), &PyRep::Integer(2)));

    rpc(&ctx, &mut sess_a, "fighterMgr", "CmdDeactivateAbilitySlots", &[PyRep::List(vec![PyRep::Integer(fighter_ball_id)]), PyRep::Integer(1)]).await.expect("Deactivate slot 1");
    let deact_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(find_notif(&deact_notifs, "OnFighterAbilitySlotDeactivated"), &[PyRep::Integer(fighter_ball_id), PyRep::Integer(1), PyRep::None]);

    // 5. Offensive EWAR negative gates (0 cap + Safety Green against non-suspect pilot in lowsec)
    let sys_handle = ctx.systems.get_or_spawn(sys_lowsec);
    let _ = sys_handle
        .add_target_lock(carrier_id, TargetLock { target_id: target_ship_id, lock_time_ms: 100.0, remaining_lock_ms: 0.0, locked: true, max_range_m: None })
        .await;
    let _ = sys_handle.set_capacitor(carrier_id, 0.0).await;
    assert!(rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(scram_id), PyRep::String("warpScrambler".into()), PyRep::Integer(target_ship_id), PyRep::Integer(0)]).await.is_err());
    assert!(!drain_all(&ctx, &mut sess_a, PILOT_A).iter().any(|(e, _)| e == "OnEwarStart"));

    let _ = sys_handle.set_capacitor(carrier_id, 50_000.0).await;
    rpc(&ctx, &mut sess_a, "crimewatch", "SetSafetyLevel", &[PyRep::Integer(2)]).await.expect("SetSafetyLevel Green");
    assert!(rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(scram_id), PyRep::String("warpScrambler".into()), PyRep::Integer(target_ship_id), PyRep::Integer(0)]).await.is_err());
    assert!(!drain_all(&ctx, &mut sess_a, PILOT_A).iter().any(|(e, _)| e == "OnEwarStart"));

    // 6-7. Partial squadron loss via Smartbomb AoE + RecallFightersToTubes
    if let Ok(Some((_, fb))) = sys_handle.get_ball_snapshot(fighter_ball_id).await {
        let _ = sys_handle.set_ball_position(target_ship_id, fb.position + DVec3::new(100.0, 0.0, 0.0)).await;
    }
    rpc(&ctx, &mut sess_b, "crimewatch", "SetSafetyLevel", &[PyRep::Integer(0)]).await.expect("SetSafetyLevel Red");
    for _ in 0..6 {
        rpc(&ctx, &mut sess_b, "dogmaIM", "Activate", &[PyRep::Integer(smartbomb_id)]).await.expect("Smartbomb Activate");
        ctx.advance_secs(11);
    }
    let dmg_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let sq_args = dmg_notifs
        .iter()
        .find(|(e, a)| e == "OnInSpaceSquadronSizeChanged" && a.first() == Some(&PyRep::Integer(fighter_ball_id)))
        .map(|(_, a)| a.as_slice())
        .expect("missing OnInSpaceSquadronSizeChanged for fighter_ball_id");
    assert!((1..6).contains(&sq_args[1].as_i64().unwrap_or(0)));

    rpc(&ctx, &mut sess_a, "fighterMgr", "RecallFightersToTubes", &[PyRep::List(vec![PyRep::Integer(fighter_ball_id), PyRep::Integer(bomber_ball_id)])]).await.expect("Recall");
    let recall_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert!(recall_notifs.iter().any(|(e, a)| e == "OnFighterRemovedFromController" && a.as_slice() == [PyRep::Integer(fighter_ball_id), PyRep::Integer(159)]));

    // 8. Positive offensive EWAR (scram, ECM, neut) + Phenomena Generator
    rpc(&ctx, &mut sess_a, "crimewatch", "SetSafetyLevel", &[PyRep::Integer(0)]).await.expect("SetSafetyLevel Red");
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(scram_id), PyRep::String("warpScrambler".into()), PyRep::Integer(target_ship_id), PyRep::Integer(0)]).await.expect("Scram");
    assert_eq!(
        find_notif(&drain_all(&ctx, &mut sess_a, PILOT_A), "OnEwarStart"),
        &[PyRep::Integer(carrier_id), PyRep::Integer(scram_id), PyRep::Integer(target_ship_id), PyRep::String("warpScramblerMWD".into())]
    );
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(ecm_id), PyRep::String("targetHostile".into()), PyRep::Integer(target_ship_id), PyRep::Integer(0)]).await.expect("ECM");
    assert_eq!(
        find_notif(&drain_all(&ctx, &mut sess_a, PILOT_A), "OnEwarStart"),
        &[PyRep::Integer(carrier_id), PyRep::Integer(ecm_id), PyRep::Integer(target_ship_id), PyRep::String("electronic".into())]
    );
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(neut_id), PyRep::String("energyNeutralizerFalloff".into()), PyRep::Integer(target_ship_id), PyRep::Integer(0)]).await.expect("Neut");
    assert_eq!(
        find_notif(&drain_all(&ctx, &mut sess_a, PILOT_A), "OnEwarStart"),
        &[PyRep::Integer(carrier_id), PyRep::Integer(neut_id), PyRep::Integer(target_ship_id), PyRep::String("ewEnergyNeut".into())]
    );

    let (phenom_id, fuel_id) = (710_000_022_i64, 710_000_023_i64);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(s) = snap.items.get_mut(&carrier_id) { s.type_id = 11_567; }
        snap.items.insert(phenom_id, make_item(phenom_id, 43_658, PILOT_A, carrier_id, InventoryFlag::HiSlot1, 1, true));
        snap.module_online_states.insert(phenom_id, true);
        snap.items.insert(fuel_id, make_item(fuel_id, 16_274, PILOT_A, carrier_id, InventoryFlag::Cargo, 40_000, false));
    });
    ctx.invalidate_ship_fitting(carrier_id);
    let sys_handle = ctx.systems.get_or_spawn(sys_lowsec);
    let _ = sys_handle
        .test_with_ballpark_mut_async(|bp| std::mem::take(&mut bp.pending_events))
        .await;
    rpc(&ctx, &mut sess_a, "dogmaIM", "Activate", &[PyRep::Integer(phenom_id), PyRep::String("TitanPhenomenaGenerator".into()), PyRep::None, PyRep::Integer(1)]).await.expect("Phenomena");
    let phenom_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert!(
        !phenom_notifs.iter().any(|(e, _)| e == "OnSystemWideEffectStart"),
        "Phenomena Generators (43658) must not emit OnSystemWideEffectStart: {phenom_notifs:?}"
    );
    let phenom_destiny = sys_handle
        .test_with_ballpark_mut_async(|bp| std::mem::take(&mut bp.pending_events))
        .await;
    assert!(
        phenom_destiny.iter().any(|ev| matches!(
            ev,
            eve_destiny::DestinyEvent::OnDbuffUpdated { ball_id, dbuffs }
                if *ball_id == carrier_id && !dbuffs.is_empty()
        )),
        "Phenomena activation must emit non-empty Destiny OnDbuffUpdated on BuffBar: {phenom_destiny:?}"
    );
    rpc(&ctx, &mut sess_a, "dogmaIM", "Deactivate", &[PyRep::Integer(phenom_id), PyRep::String("TitanPhenomenaGenerator".into())]).await.expect("Deactivate Phenomena");
    let phenom_clear_destiny = sys_handle
        .test_with_ballpark_mut_async(|bp| std::mem::take(&mut bp.pending_events))
        .await;
    assert!(
        phenom_clear_destiny.iter().any(|ev| matches!(
            ev,
            eve_destiny::DestinyEvent::OnDbuffUpdated { ball_id, dbuffs }
                if *ball_id == carrier_id && dbuffs.is_empty()
        )),
        "Phenomena deactivation must emit cleared Destiny OnDbuffUpdated: {phenom_clear_destiny:?}"
    );
    assert!(
        !eve_server::services::notify_emitters_tournaments_anomalies::emit_system_wide_effect_start(
            &ctx, sys_lowsec, Some(PILOT_A), 6753, phenom_id, 43_658,
        )
    );
    assert!(
        eve_server::services::notify_emitters_tournaments_anomalies::emit_system_wide_effect_start(
            &ctx, sys_lowsec, Some(PILOT_A), 6753, i64::from(sys_lowsec), 30_844,
        )
    );
    let sw_drained = drain_all(&ctx, &mut sess_a, PILOT_A);
    let sw_args = find_notif(&sw_drained, "OnSystemWideEffectStart");
    assert_eq!((sw_args.len(), &sw_args[1], &sw_args[2]), (3, &PyRep::Integer(i64::from(sys_lowsec)), &PyRep::Integer(30_844)));

    // #1122: OnSessionChanged syncs systemWideEffectsOnShip via `OnUpdateSystemWideEffectsInfo`
    // and `GetAllInfo` exposes only `infoBubbles`-backed system-wide effects.
    let mut sess_sync = sess_a.clone();
    let snap_sync = sess_sync.clone();
    eve_server::router::emit_on_session_changed(
        &ctx,
        Some(&mut sess_sync),
        &snap_sync,
        PILOT_A,
        &std::collections::HashMap::from([(
            "solarsystemid".to_string(),
            (PyRep::Integer(31_000_001), PyRep::Integer(i64::from(sys_lowsec))),
        )]),
    );
    let sw_sync_drained = drain_all(&ctx, &mut sess_a, PILOT_A);
    let sw_sync_args = find_notif(&sw_sync_drained, "OnUpdateSystemWideEffectsInfo");
    assert_eq!(sw_sync_args, &[PyRep::Dict(Vec::new())]);
    let all_info = rpc(&ctx, &mut sess_a, "dogmaIM", "GetAllInfo", &[PyRep::Bool(false), PyRep::Bool(false), PyRep::Bool(false)]).await.expect("GetAllInfo");
    assert_eq!(all_info.dict_get("systemWideEffectsOnShip"), Some(&PyRep::Dict(Vec::new())));

    // 9. SignalTrackerRegister (zero initial spam) + real signature/anomaly/structure delta updates
    rpc(&ctx, &mut sess_a, "scanMgr", "SignalTrackerRegister", &[]).await.expect("SignalTrackerRegister");
    let reg_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert!(!reg_notifs.iter().any(|(e, _)| matches!(
        e.as_str(),
        "OnSignalTrackerSignatureUpdate" | "OnSignalTrackerAnomalyUpdate" | "OnSignalTrackerStructureUpdate"
    )));

    ctx.db.with_mut_snapshot(|s| {
        if let Some(anoms) = s.cosmic_anomalies.get_mut(&sys_lowsec) {
            anoms.pop();
        }
    });
    eve_server::services::pve_exploration::with_pve_exploration_reg(&ctx, |reg| {
        reg.seeded_systems.remove(&sys_lowsec);
    });
    eve_server::services::pve_exploration_seeding::ensure_system_pve_sites_seeded(&ctx, sys_lowsec).await;
    let seed_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let anom_add = find_notif(&seed_notifs, "OnSignalTrackerAnomalyUpdate");
    assert_eq!(anom_add[0], PyRep::Integer(sys_lowsec as i64));
    assert!(matches!(&anom_add[1], PyRep::Dict(d) if !d.is_empty() && d[0].1.dict_get("instanceID").is_some()));
    if let PyRep::Dict(entries) = &anom_add[1] {
        for (_, akv) in entries {
            assert!(
                akv.dict_get("dungeonID").and_then(|v| v.as_i64()).is_some_and(|id| id > 0),
                "OnSignalTrackerAnomalyUpdate must carry positive integer dungeonID (#747)"
            );
            assert!(
                akv.dict_get("archetypeID").and_then(|v| v.as_i64()).is_some_and(|id| id > 0),
                "OnSignalTrackerAnomalyUpdate must carry positive integer archetypeID (#747)"
            );
            assert!(
                akv.dict_get("factionID").and_then(|v| v.as_i64()).is_some_and(|id| id > 0),
                "OnSignalTrackerAnomalyUpdate must carry positive integer factionID (#747)"
            );
            assert!(
                akv.dict_get("scanStrengthAttribute").and_then(|v| v.as_i64()).is_some_and(|id| id > 0),
                "OnSignalTrackerAnomalyUpdate must carry positive integer scanStrengthAttribute (#747)"
            );
        }
    }

    ctx.db.with_mut_snapshot(|s| { let mut d = s.cosmic_signatures[&sys_lowsec][0].clone(); d.signature_id = "STA-100".into(); if let Some(wh) = eve_server::services::space_destiny::build_static_replacement_wormhole(&ctx, sys_lowsec, &d, ctx.now_unix(), 1) { s.cosmic_signatures.get_mut(&sys_lowsec).unwrap().push(wh); } });
    ctx.advance_secs(90_000);
    rpc(&ctx, &mut sess_a, "scanMgr", "GetSignatures", &[PyRep::Integer(sys_lowsec as i64)]).await.expect("GetSignatures");
    let exp_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let sig_upd = find_notif(&exp_notifs, "OnSignalTrackerSignatureUpdate");
    assert_eq!(sig_upd[0], PyRep::Integer(sys_lowsec as i64));
    let PyRep::Dict(ref sig_dict) = sig_upd[1] else { panic!("expected dict") };
    let sig_kv = sig_dict
        .iter()
        .map(|(_, v)| v)
        .find(|v| v.dict_get("targetID").is_some())
        .expect("expected added signature with targetID");
    let dev = sig_kv.dict_get("deviation").and_then(|v| v.as_f64()).unwrap_or(0.0);
    assert!(dev > 0.0, "unscanned signature must report positive deviation");
    let reported_pos = match sig_kv.dict_get("position") {
        Some(PyRep::Tuple(t)) => [t[0].as_f64().unwrap(), t[1].as_f64().unwrap(), t[2].as_f64().unwrap()],
        _ => panic!("expected position tuple"),
    };
    let target_id = sig_kv.dict_get("targetID").and_then(|v| v.as_str()).unwrap();
    let sig_rec = ctx.db.with_snapshot(|s| s.cosmic_signatures.get(&sys_lowsec).and_then(|sigs| sigs.iter().find(|r| r.signature_id == target_id).cloned())).unwrap();
    let true_pos = sig_rec.position;
    let dist = ((reported_pos[0] - true_pos[0]).powi(2) + (reported_pos[1] - true_pos[1]).powi(2) + (reported_pos[2] - true_pos[2]).powi(2)).sqrt();
    assert!(dist <= dev + 1.0, "offset distance {dist} must be <= deviation {dev}");
    assert!(dist >= 0.05 * dev, "offset distance {dist} must be non-zero");
    // Verify offset cannot be reversed from public targetID + deviation alone
    let h = target_id.bytes().fold(14695981039346656037_u64, |a, b| (a ^ (b as u64)).wrapping_mul(1099511628211));
    let naive_x = reported_pos[0] - (((h & 0xFFFF) as f64 / 65535.0) * 2.0 - 1.0) * dev * 0.75;
    assert_ne!(naive_x, true_pos[0], "true position must not be derivable from targetID and deviation");
    // Verify CSPRNG non-determinism across draws:
    let kv2 = eve_server::services::fleet_social_scanning::build_signal_tracker_signature_kv(&ctx.sde, &sig_rec);
    let pos2 = match kv2.dict_get("position") {
        Some(PyRep::Tuple(t)) => [t[0].as_f64().unwrap(), t[1].as_f64().unwrap(), t[2].as_f64().unwrap()],
        _ => panic!("expected position tuple"),
    };
    let dist2 = ((pos2[0] - true_pos[0]).powi(2) + (pos2[1] - true_pos[1]).powi(2) + (pos2[2] - true_pos[2]).powi(2)).sqrt();
    assert!(dist2 <= dev + 1.0, "second draw distance {dist2} must be <= deviation {dev}");
    assert_ne!(reported_pos, pos2, "subsequent reports must draw unpredictable CSPRNG offsets");
    assert!(matches!(&sig_upd[2], PyRep::List(l) if !l.is_empty()));
    let anom_rem = find_notif(&exp_notifs, "OnSignalTrackerAnomalyUpdate");
    assert!(matches!(&anom_rem[2], PyRep::List(l) if !l.is_empty()));

    // 10. Player corp creation, Upwell structure Anchor + Unanchor SignalTrackerStructureUpdate, StripFitting, and SendInviteByPlayer
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) { ch.station_id = Some(JITA_STATION); }
        if let Some(ch) = snap.characters.get_mut(&PILOT_B) { ch.station_id = Some(JITA_STATION); }
        if let Some(sh) = snap.items.get_mut(&carrier_id) { sh.location_id = JITA_STATION; sh.flag = InventoryFlag::Hangar; }
    });
    sess_a.station_id = Some(JITA_STATION);
    sess_b.station_id = Some(JITA_STATION);

    rpc(&ctx, &mut sess_a, "ship", "StripFitting", &[PyRep::Integer(carrier_id)]).await.expect("StripFitting");
    let strip_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert!(
        !strip_notifs.iter().any(|(e, _)| e == "OnModuleUnfitted"),
        "StripFitting must not push server-side OnModuleUnfitted: {strip_notifs:?}"
    );
    assert!(
        !strip_notifs.iter().any(|(e, _)| e == "OnItemChange"),
        "StripFitting must not emit duplicate singular OnItemChange: {strip_notifs:?}"
    );
    let items_changed_events: Vec<&[PyRep]> = strip_notifs.iter().filter(|(e, _)| e == "OnItemsChanged").map(|(_, a)| a.as_slice()).collect();
    assert!(items_changed_events.len() >= 3, "expected per-slot OnItemsChanged groups, got {}", items_changed_events.len());
    let mut seen_flags = Vec::new();
    for ev_args in &items_changed_events {
        assert_eq!((ev_args.len(), &ev_args[2]), (3, &PyRep::None));
        let PyRep::List(ref rows) = ev_args[0] else { panic!("expected item list") };
        assert!(!rows.is_empty(), "expected non-empty OnItemsChanged row list");
        for row in rows {
            let PyRep::DBRow { header, .. } = row else {
                panic!("expected DBRow item in OnItemsChanged, got {row:?}");
            };
            let desc = eve_proto::DBRowDescriptor::from_pyrep(header).expect("DBRowDescriptor");
            assert_eq!(desc, eve_proto::DBRowDescriptor::inv_item_header());
            assert_eq!(row.dict_get("categoryID"), Some(&PyRep::Integer(7)));
            assert!(row.dict_get("groupID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);
            // `inv_item_header` encodes `singleton == 1` and `stacksize == 1` via `quantity == -1`.
            assert_eq!(row.dict_get("quantity"), Some(&PyRep::Integer(-1)));
            assert!(row.dict_get("customInfo").is_some());
        }
        let PyRep::Dict(ref chg) = ev_args[1] else { panic!("expected change dict") };
        let prev_flag = chg.iter().find(|(k, _)| k == &PyRep::Integer(4)).and_then(|(_, v)| v.as_i64()).expect("ixFlag");
        seen_flags.push(prev_flag);
    }
    assert!(seen_flags.contains(&19) && seen_flags.contains(&27), "expected MedSlot0(19) and HiSlot0(27), got {seen_flags:?}");

    ctx.advance_secs(12);
    rpc(&ctx, &mut sess_a, "corpRegistry", "AddCorporation", &[PyRep::String("Mutual Corp A".into()), PyRep::String("MWCA".into()), PyRep::Real(0.05)]).await.expect("AddCorporation A");
    rpc(&ctx, &mut sess_b, "corpRegistry", "AddCorporation", &[PyRep::String("Mutual Corp B".into()), PyRep::String("MWCB".into()), PyRep::Real(0.05)]).await.expect("AddCorporation B");
    ctx.advance_secs(7 * 86_400);
    let (corp_a, corp_b) = (sess_a.corporation_id.expect("corp_a"), sess_b.corporation_id.expect("corp_b"));

    // Return PILOT_A to space in sys_lowsec far from celestials to anchor, core, & unanchor an Astrahus
    let open_pos = DVec3::new(0.0, 5.0e9, 0.0);
    let (citadel_item_id, core_item_id) = (710_000_090_i64, 710_000_091_i64);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) { ch.station_id = None; ch.solar_system_id = sys_lowsec; }
        if let Some(sh) = snap.items.get_mut(&carrier_id) { sh.type_id = 650; sh.location_id = sys_lowsec as i64; sh.flag = InventoryFlag::None; }
        snap.items.insert(citadel_item_id, make_item(citadel_item_id, 35_832, PILOT_A, carrier_id, InventoryFlag::Cargo, 1, false));
        snap.items.insert(core_item_id, make_item(core_item_id, 56_201, PILOT_A, carrier_id, InventoryFlag::Cargo, 1, false));
    });
    ctx.invalidate_ship_fitting(carrier_id);
    sess_a.station_id = None;
    sess_a.solar_system_id = Some(sys_lowsec);
    let _ = sys_handle.set_ball_position(carrier_id, open_pos).await;
    let _ = sys_handle.remove_module_cycle(carrier_id, phenom_id).await;
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);

    let anchor_rep = rpc(&ctx, &mut sess_a, "structureDeployment", "Anchor", &[PyRep::Integer(35_832), PyRep::String("Tracker Citadel".into())]).await.expect("Anchor");
    let structure_id = anchor_rep.dict_get("structureID").and_then(|v| v.as_i64()).expect("structureID");
    let anchor_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    let st_add = find_notif(&anchor_notifs, "OnSignalTrackerStructureUpdate");
    assert_eq!((&st_add[0], &st_add[2]), (&PyRep::Integer(sys_lowsec as i64), &PyRep::List(vec![])));
    assert!(matches!(&st_add[1], PyRep::Dict(d) if d.len() == 1 && d[0].0 == PyRep::Integer(structure_id) && d[0].1.dict_get("categoryID") == Some(&PyRep::Integer(65))));

    ctx.advance_secs(25 * 3_600);
    let _ = sys_handle.set_ball_position(carrier_id, open_pos + DVec3::new(60_000.0, 0.0, 0.0)).await;
    rpc(&ctx, &mut sess_a, "structureDocking", "Dock", &[PyRep::Integer(structure_id)]).await.expect("Dock Citadel");
    rpc(&ctx, &mut sess_a, "invbroker", "Add", &[PyRep::Integer(core_item_id), PyRep::Integer(structure_id), PyRep::Integer(172)]).await.expect("Insert Core");
    ctx.advance_secs(12);
    rpc(&ctx, &mut sess_a, "structureDocking", "Undock", &[]).await.expect("Undock Citadel");
    ctx.advance_secs(1_800);
    let _ = rpc(&ctx, &mut sess_a, "structureDirectory", "GetStructures", &[]).await;
    rpc(&ctx, &mut sess_a, "structureDeployment", "Unanchor", &[PyRep::Integer(structure_id)]).await.expect("Unanchor");
    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    ctx.advance_secs(7 * 86_400 + 60);
    let _ = rpc(&ctx, &mut sess_a, "structureDirectory", "GetStructures", &[]).await;
    let unanchor_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(
        find_notif(&unanchor_notifs, "OnSignalTrackerStructureUpdate"),
        &[PyRep::Integer(sys_lowsec as i64), PyRep::Dict(vec![]), PyRep::List(vec![PyRep::Integer(structure_id)])]
    );

    let _ = drain_all(&ctx, &mut sess_a, PILOT_A);
    rpc(&ctx, &mut sess_a, "mutualWarInviteMgr", "SendInviteByPlayer", &[PyRep::Integer(corp_b)]).await.expect("SendInviteByPlayer");
    let war_notifs = drain_all(&ctx, &mut sess_a, PILOT_A);
    assert_eq!(find_notif(&war_notifs, "OnMutualWarsUpdated_Remote"), &[]);
    assert!(ctx.db.with_snapshot(|s| s.war_state.mutual_invites.contains_key(&(corp_a, corp_b))));
}

// parity: notify:OnProbesIdle, notify:OnScannerInfoRemoved
// parity: notify:OnAddExpiryDurationForAbyssalContent, notify:OnAbyssalLocationExited
// parity: notify:OnAddExpiryDurationForVoidSpaceContent
#[tokio::test]
async fn notify_batch2_probe_scanning_abyssal_and_void_space() {
    eve_testkit::attest(&[
        "notify:OnProbesIdle",
        "notify:OnScannerInfoRemoved",
        "notify:OnAddExpiryDurationForAbyssalContent",
        "notify:OnAbyssalLocationExited",
        "notify:OnAddExpiryDurationForVoidSpaceContent",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let jita_dock_pos = ctx.sde.stations[&JITA_STATION].position + DVec3::new(500.0, 0.0, 0.0);
    let (ship_id, launcher_id, probe_stack_id, fil_id) = (620_000_001_i64, 620_000_010_i64, 620_000_011_i64, 620_000_020_i64);
    let mut sess = login_in_space(&ctx, 8_301, "demo", "demo-secret", PILOT_A, ship_id, 621, SYS_JITA, jita_dock_pos).await;

    let now_u = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(launcher_id, make_item(launcher_id, 17_901, PILOT_A, ship_id, InventoryFlag::HiSlot0, 1, true));
        snap.module_online_states.insert(launcher_id, true);
        snap.items.insert(probe_stack_id, make_item(probe_stack_id, 30_013, PILOT_A, ship_id, InventoryFlag::HiSlot0, 8, false));
        snap.items.insert(fil_id, make_item(fil_id, FILAMENT_TYPE_ID, PILOT_A, ship_id, InventoryFlag::Cargo, 4, false));
        snap.cosmic_signatures.entry(SYS_JITA).or_default().push(CosmicSignatureRecord {
            signature_id: "B2-SIG".into(), solar_system_id: SYS_JITA, sig_group: "Relic Site".into(),
            type_name: "Desolate Collapsed Conduit".into(), signal_strength: 0.0, position: [250_000.0, 0.0, 0.0],
            wormhole_type_id: None, destination_system_id: None, remaining_mass_kg: 0.0, max_mass_kg: 0.0,
            max_jump_mass_kg: 0.0, created_unix: now_u, lifetime_seconds: 86_400, collapsed: false,
        });
    });
    ctx.invalidate_ship_fitting(ship_id);

    // 1-4. Launch probes, RequestScans, Dock+Undock disconnect -> ReconnectToLostProbes, DestroyProbe
    rpc(&ctx, &mut sess, "dogmaIM", "Activate", &[PyRep::Integer(launcher_id), PyRep::String("launchProbe".into())]).await.expect("Launch probes");
    let launch_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert!(find_notif(&launch_notifs, "OnNewProbe")[0].dict_get("probeID").and_then(|v| v.as_i64()).unwrap_or(0) > 0);

    let coords = PyRep::List((0..8).map(|i| PyRep::List(vec![PyRep::Real(250_000.0 + (i as f64) * 500.0), PyRep::Real(1_000.0), PyRep::Real(0.0), PyRep::Integer(2)])).collect());
    rpc(&ctx, &mut sess, "scanMgr", "RequestScans", &[coords]).await.expect("RequestScans");
    let scan_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&scan_notifs, "OnProbeWarpStart").len(), 5);
    assert!(!scan_notifs.iter().any(|(e, _)| e == "OnProbeWarpEnd"));
    assert!(!scan_notifs.iter().any(|(e, _)| e == "OnSystemScanStopped"));
    let started_args = find_notif(&scan_notifs, "OnSystemScanStarted");
    assert_eq!(started_args.len(), 3);
    assert!(matches!(
        &started_args[2],
        PyRep::Dict(entries)
            if entries.len() == 8
                && entries.iter().all(|(_, v)| {
                    v.dict_get("state") == Some(&PyRep::Integer(4))
                        && matches!(
                            v.dict_get("pos"),
                            Some(PyRep::Tuple(pos))
                                if matches!(
                                    pos.as_slice(),
                                    [PyRep::Real(x), PyRep::Real(y), PyRep::Real(z)]
                                        if *x >= 250_000.0 && (*y - 1_000.0).abs() < 1e-6 && z.abs() < 1e-6
                                )
                        )
                })
    ));
    ctx.advance_secs(15);
    let post_scan_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(post_scan_notifs.iter().filter(|(e, _)| e == "OnProbeWarpEnd").count(), 8);
    assert!(post_scan_notifs.iter().any(|(e, _)| e == "OnProbeStateChanged"));
    let stopped_args = find_notif(&post_scan_notifs, "OnSystemScanStopped");
    assert!(matches!(stopped_args[0], PyRep::List(ref l) if l.len() == 8));
    let idle_args = find_notif(&post_scan_notifs, "OnProbesIdle");
    assert!(matches!(idle_args[0], PyRep::List(ref l) if l.len() == 8 && l[0].dict_get("probeID").is_some()));

    // Already-connected probes must NOT emit OnProbeStateChanged on ReconnectToLostProbes
    let noop_recon = rpc(&ctx, &mut sess, "scanMgr", "ReconnectToLostProbes", &[]).await.expect("Noop Reconnect");
    assert_eq!(noop_recon.dict_get("reconnectedCount"), Some(&PyRep::Integer(0)));
    assert!(!drain_all(&ctx, &mut sess, PILOT_A).iter().any(|(e, _)| e == "OnProbeStateChanged"));

    // Dock disconnects active probes; Undock + ReconnectToLostProbes reconnects them
    ctx.advance_secs(12);
    rpc(&ctx, &mut sess, "stationSvc", "Dock", &[PyRep::Integer(JITA_STATION)]).await.expect("Dock");
    ctx.advance_secs(12);
    rpc(&ctx, &mut sess, "stationSvc", "Undock", &[]).await.expect("Undock");
    let _ = drain_all(&ctx, &mut sess, PILOT_A);

    let recon_rep = rpc(&ctx, &mut sess, "scanMgr", "ReconnectToLostProbes", &[]).await.expect("ReconnectToLostProbes");
    assert_eq!(recon_rep.dict_get("reconnectedCount"), Some(&PyRep::Integer(8)));
    let recon_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    let state_args = find_notif(&recon_notifs, "OnProbeStateChanged");
    assert_eq!((state_args.len(), &state_args[1]), (2, &PyRep::Integer(1)));

    let destroy_rep = rpc(&ctx, &mut sess, "scanMgr", "DestroyProbe", &[]).await.expect("DestroyProbe");
    assert_eq!(destroy_rep.dict_get("destroyedCount").and_then(|v| v.as_i64()), Some(8));
    let destroy_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&destroy_notifs, "OnScannerInfoRemoved"), &[]);

    // 5. Abyssal Deadspace entry + room clears + exit (away from station proximity)
    let _ = ctx.systems.get_or_spawn(SYS_JITA).set_ball_position(ship_id, DVec3::new(0.0, 2.0e9, 0.0)).await;
    ctx.advance_secs(12);
    let deploy_rep = rpc(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceDeployment", &[PyRep::Integer(fil_id)]).await.expect("Deploy");
    let trace_id = deploy_rep.dict_get("traceBallID").and_then(|v| v.as_i64()).expect("traceBallID");
    let _ = drain_all(&ctx, &mut sess, PILOT_A);

    let enter_rep = rpc(&ctx, &mut sess, "abyssalMgr", "AbyssalEntranceGateActivation", &[PyRep::Integer(trace_id)]).await.expect("Enter Abyss");
    let pocket_id = enter_rep.dict_get("pocketID").and_then(|v| v.as_i64()).expect("pocketID");
    let abyss_in_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&abyss_in_notifs, "OnAbyssalLocationEntered")[0].dict_get("content_id").and_then(|v| v.as_i64()), Some(pocket_id));
    assert!(find_notif(&abyss_in_notifs, "OnAddExpiryDurationForAbyssalContent")[0].as_i64().unwrap_or(0) > 0);

    crate::abyssal_room_combat::destroy_room_npcs_via_damage(&ctx, PILOT_A, 0).await;
    rpc(&ctx, &mut sess, "abyssalMgr", "AbyssalGateActivation", &[PyRep::Integer(1_895_000_000 + pocket_id * 10 + 1)]).await.expect("R1->R2");
    crate::abyssal_room_combat::destroy_room_npcs_via_damage(&ctx, PILOT_A, 1).await;
    rpc(&ctx, &mut sess, "abyssalMgr", "AbyssalGateActivation", &[PyRep::Integer(1_895_000_000 + pocket_id * 10 + 2)]).await.expect("R2->R3");
    crate::abyssal_room_combat::destroy_room_npcs_via_damage(&ctx, PILOT_A, 2).await;
    let _ = drain_all(&ctx, &mut sess, PILOT_A);

    rpc(&ctx, &mut sess, "abyssalMgr", "AbyssalEndGateActivation", &[PyRep::Integer(1_895_000_000 + pocket_id * 10 + 3)]).await.expect("Exit Abyss");
    let abyss_out_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&abyss_out_notifs, "OnAbyssalContentFinished"), &[PyRep::Integer(pocket_id), PyRep::Integer(11)]);
    assert_eq!(find_notif(&abyss_out_notifs, "OnAbyssalLocationExited"), &[]);

    // 6. Void Space jump + relog ClientIsReady preserves effective_content_id (fil_id)
    ctx.db.with_mut_snapshot(|s| s.items.get_mut(&fil_id).unwrap().type_id = 62_448); ctx.advance_secs(12);
    rpc(&ctx, &mut sess, "voidSpaceMgr", "VoidSpacePlayerJump", &[PyRep::Integer(fil_id), PyRep::Integer(777_001)]).await.expect("VoidSpacePlayerJump");
    let void_in_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&void_in_notifs, "OnVoidSpaceEntered")[0].dict_get("content_id").and_then(|v| v.as_i64()), Some(fil_id));
    assert!(find_notif(&void_in_notifs, "OnAddExpiryDurationForVoidSpaceContent")[0].as_i64().unwrap_or(0) > 0);

    rpc(&ctx, &mut sess, "voidSpaceMgr", "ClientIsReady", &[]).await.expect("voidSpaceMgr.ClientIsReady");
    let relog_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    let relog_args = find_notif(&relog_notifs, "OnVoidSpaceRelog");
    assert_eq!(relog_args[0].dict_get("content_id").and_then(|v| v.as_i64()), Some(fil_id));
    assert!(relog_args[0].dict_get("end_time").and_then(|v| v.as_i64()).unwrap_or(0) > 0);
}

// parity: notify:OnSeasonSelected, notify:OnChallengeProgressUpdate, notify:OnChallengeCompleted
// parity: notify:OnChallengeRewardsGranted, notify:OnSeasonalPointsUpdated, notify:OnSeasonsFsdDataChanged
// parity: notify:OnExpertSystemsUpdated
#[tokio::test]
async fn notify_batch2_void_exit_seasons_expert_systems_and_node_graphs() {
    eve_testkit::attest(&[
        "notify:OnSeasonSelected",
        "notify:OnChallengeProgressUpdate",
        "notify:OnChallengeCompleted",
        "notify:OnChallengeRewardsGranted",
        "notify:OnSeasonalPointsUpdated",
        "notify:OnSeasonsFsdDataChanged",
        "notify:OnExpertSystemsUpdated",
    ]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    let (ship_id, ship_b_id, fil_id, es_item_id) = (630_000_001_i64, 630_000_002_i64, 630_000_010_i64, 630_000_020_i64);
    let mut sess = login_in_space(&ctx, 8_401, "demo", "demo-secret", PILOT_A, ship_id, 621, SYS_JITA, DVec3::ZERO).await;
    let mut sess_b = login_in_space(&ctx, 8_402, "other", "other-secret", PILOT_B, ship_b_id, 621, SYS_JITA, DVec3::new(1_000.0, 0.0, 0.0)).await;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) { ch.clone_grade = 2; }
        if let Some(ch) = snap.characters.get_mut(&PILOT_B) { ch.clone_grade = 1; ch.station_id = Some(JITA_STATION); }
        snap.items.insert(fil_id, make_item(fil_id, 62_448, PILOT_A, ship_id, InventoryFlag::Cargo, 2, false));
        snap.items.insert(es_item_id, make_item(es_item_id, EXPERT_SYSTEM_TYPE_ID, PILOT_A, JITA_STATION, InventoryFlag::Hangar, 1, false));
        let mut defs = eve_server::services::season_manager::default_seasonal_challenge_definitions();
        defs.insert(0, SeasonalChallengeDef {
            challenge_id: 1_005, season_id: 1, event_type: "ui_onboarding_step".into(),
            title: "Onboarding".into(), description: "Complete two client onboarding steps".into(),
            points: 20, max_progress: 2, client_event_driven: true, reward_type_id: 0, reward_quantity: 0, is_dormant: false, ..Default::default()
        });
        snap.seasons_and_campaigns.challenge_definitions = defs;
        snap.npe_progress.insert(PILOT_A, eve_db::NpeProgressRecord {
            character_id: PILOT_A, node_graph_id: 473, current_node_id: 1, completed: false,
            career_goal_progress: Default::default(), claimed_goals: Default::default(),
        });
    });
    sess_b.station_id = Some(JITA_STATION);

    // 1. Void Space jump (target fil_id) + exit conduit preserves effective_content_id (fil_id)
    rpc(&ctx, &mut sess, "voidSpaceMgr", "VoidSpacePlayerJump", &[PyRep::Integer(fil_id), PyRep::Integer(777_002)]).await.expect("VoidSpacePlayerJump");
    let _ = drain_all(&ctx, &mut sess, PILOT_A);
    ctx.advance_secs(12);
    rpc(&ctx, &mut sess, "voidSpaceMgr", "VoidSpaceEndGateActivation", &[PyRep::Integer(888_001)]).await.expect("VoidSpaceEndGateActivation");
    let void_out_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&void_out_notifs, "OnVoidSpaceContentFinished"), &[PyRep::Integer(fil_id), PyRep::Integer(16)]);
    assert_eq!(sess.solar_system_id, Some(SYS_JITA));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_A) {
            ch.station_id = Some(JITA_STATION);
        }
    });
    sess.station_id = Some(JITA_STATION);

    // 2. Season selection + challenge progress/completion + Omega vs Alpha reward claim + GM FSD reload
    assert!(rpc(&ctx, &mut sess, "seasonManager", "process_client_event", &[PyRep::Integer(1_001), PyRep::Integer(1)]).await.is_err());

    rpc(&ctx, &mut sess, "seasonManager", "select_season", &[PyRep::Integer(1)]).await.expect("select_season");
    let sel_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert!(!sel_notifs.iter().any(|(e, _)| e == "OnSeasonSelectionUpdated"));
    let sel_args = find_notif(&sel_notifs, "OnSeasonSelected");
    assert_eq!((sel_args.len(), &sel_args[0]), (3, &PyRep::Integer(PILOT_A)));

    rpc(&ctx, &mut sess, "seasonManager", "process_client_event", &[PyRep::Integer(1_005), PyRep::Integer(1)]).await.expect("step 1");
    let prog1_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&prog1_notifs, "OnChallengeProgressUpdate"), &[PyRep::Integer(1_005), PyRep::Integer(1)]);
    assert!(!prog1_notifs.iter().any(|(e, _)| e == "OnChallengeCompleted"));

    rpc(&ctx, &mut sess, "seasonManager", "process_client_event", &[PyRep::Integer(1_005), PyRep::Integer(1)]).await.expect("step 2");
    let prog2_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&prog2_notifs, "OnChallengeProgressUpdate"), &[PyRep::Integer(1_005), PyRep::Integer(2)]);
    assert_eq!(find_notif(&prog2_notifs, "OnChallengeCompleted"), &[PyRep::Integer(1_005)]);

    rpc(&ctx, &mut sess, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(1_005)]).await.expect("claim_challenge_rewards");
    let claim_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&claim_notifs, "OnChallengeRewardsGranted"), &[PyRep::Integer(1_005)]);
    assert_eq!(find_notif(&claim_notifs, "OnSeasonalPointsUpdated"), &[PyRep::Integer(1), PyRep::Integer(20)]);
    let goal_args = find_notif(&claim_notifs, "OnSeasonalGoalCompleted");
    assert_eq!((&goal_args[0], goal_args[1].dict_get("completed")), (&PyRep::Integer(0), Some(&PyRep::Bool(true))));
    assert_eq!(find_notif(&claim_notifs, "OnSeasonOmegaRewardsClaimed"), &[PyRep::List(vec![PyRep::Integer(0), PyRep::Integer(1)])]);

    // Alpha clone PILOT_B claims challenge -> does NOT receive OnSeasonOmegaRewardsClaimed
    rpc(&ctx, &mut sess_b, "seasonManager", "select_season", &[PyRep::Integer(1)]).await.expect("select_season B");
    rpc(&ctx, &mut sess_b, "seasonManager", "process_client_event", &[PyRep::Integer(1_005)]).await.expect("B step 1");
    rpc(&ctx, &mut sess_b, "seasonManager", "process_client_event", &[PyRep::Integer(1_005)]).await.expect("B step 2");
    let _ = drain_all(&ctx, &mut sess_b, PILOT_B);
    rpc(&ctx, &mut sess_b, "seasonManager", "claim_challenge_rewards", &[PyRep::Integer(1_005)]).await.expect("B claim");
    let b_claim_notifs = drain_all(&ctx, &mut sess_b, PILOT_B);
    assert!(b_claim_notifs.iter().any(|(e, _)| e == "OnSeasonalGoalCompleted"));
    assert!(!b_claim_notifs.iter().any(|(e, _)| e == "OnSeasonOmegaRewardsClaimed"));

    assert!(rpc(&ctx, &mut sess, "seasonManager", "reload_fsd_data", &[]).await.is_err());
    sess.role = ROLE_GM_DEFAULT;
    rpc(&ctx, &mut sess, "seasonManager", "reload_fsd_data", &[]).await.expect("reload_fsd_data");
    let fsd_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&fsd_notifs, "OnSeasonsFsdDataChanged"), &[]);

    // 3. ConsumeExpertSystem & RemoveMyExpertSystem
    rpc(&ctx, &mut sess, "expertSystemMgr", "ConsumeExpertSystem", &[PyRep::Integer(es_item_id)]).await.expect("ConsumeExpertSystem");
    let es_add_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    let es_add_args = find_notif(&es_add_notifs, "OnExpertSystemsUpdated");
    assert_eq!((es_add_args.len(), &es_add_args[1], &es_add_args[2]), (3, &PyRep::Bool(true), &PyRep::Integer(EXPERT_SYSTEM_TYPE_ID as i64)));

    rpc(&ctx, &mut sess, "expertSystemMgr", "RemoveMyExpertSystem", &[PyRep::Integer(EXPERT_SYSTEM_TYPE_ID as i64)]).await.expect("RemoveMyExpertSystem");
    let es_rem_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert_eq!(find_notif(&es_rem_notifs, "OnExpertSystemsUpdated"), &[PyRep::Dict(vec![]), PyRep::Bool(false), PyRep::Integer(EXPERT_SYSTEM_TYPE_ID as i64)]);

    // 4. Node Graph lifecycle via operationsManager, node_graph, and air_npe
    // Under DATA GAP, client node graph instance protocol is Tranquility server-only;
    // RPCs complete without emitting notifications with guessed IDs.
    rpc(&ctx, &mut sess, "operationsManager", "activate_operation_in_solar_system", &[PyRep::Integer(157), PyRep::Integer(SYS_JITA as i64), PyRep::Integer(31)]).await.expect("activate op");
    let ng_start_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert!(!ng_start_notifs.iter().any(|(e, _)| e == "OnStartClientNodeGraph"));

    rpc(&ctx, &mut sess, "node_graph", "process_client_graph_message", &[PyRep::Integer(1), PyRep::Integer(1), PyRep::String("client_action".into()), PyRep::Integer(42)]).await.expect("update");
    let ng_upd_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert!(!ng_upd_notifs.iter().any(|(e, _)| e == "OnClientNodeGraphUpdate"));

    rpc(&ctx, &mut sess, "operationsManager", "complete_category_for_character", &[PyRep::Integer(PILOT_A), PyRep::Integer(31)]).await.expect("complete category");
    let ng_stop_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert!(!ng_stop_notifs.iter().any(|(e, _)| e == "OnStopClientNodeGraph"));

    rpc(&ctx, &mut sess, "air_npe", "skip_air_npe", &[]).await.expect("skip_air_npe");
    let npe_stop_notifs = drain_all(&ctx, &mut sess, PILOT_A);
    assert!(!npe_stop_notifs.iter().any(|(e, _)| e == "OnStopClientNodeGraphById"));
}
