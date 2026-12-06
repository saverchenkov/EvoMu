use crate::common::*;
use eve_db::{ServerClock, VirtualServerClock};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use eve_server::system_actor::{
    next_downtime_unix_secs, DEFAULT_BELT_RESPAWN_INTERVAL_SECS, DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

#[tokio::test]
async fn test_t7_injectable_server_clock_time_acceleration_and_pause_on_tick() {
    // parity: plan:T-7, rpc:charUnboundMgr.SelectCharacterID, rpc:industryManager.CompleteJob, rpc:industryManager.InstallJob, rpc:miningScanMgr.perform_scan, rpc:planetMgr.Flush, rpc:planetMgr.UserUpdateNetwork
    // Verify wall-anchored VirtualServerClock pause/unpause monotonicity and tick_wall_second
    let wall_clock = VirtualServerClock::new();
    let t0 = wall_clock.now_unix_secs();
    wall_clock.set_paused(true);
    assert!(wall_clock.is_paused());
    let t_paused = wall_clock.now_unix_secs();
    assert_eq!(wall_clock.tick_wall_second(), 0);
    assert_eq!(wall_clock.now_unix_secs(), t_paused);
    wall_clock.set_paused(false);
    assert!(!wall_clock.is_paused());
    let t_resumed = wall_clock.now_unix_secs();
    assert!(t_resumed >= t0 && t_resumed <= t_paused + 1);
    wall_clock.set_acceleration_multiplier(60);
    assert_eq!(wall_clock.tick_wall_second(), 60);
    assert!(wall_clock.now_unix_secs() >= t_resumed + 59);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let fixed_clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(fixed_clock.clone());

    assert_eq!(ctx.now_unix_secs(), 1_800_000_000);
    assert_eq!(ctx.db.now_unix_secs(), 1_800_000_000);

    // Verify pause-on-tick and time-acceleration multiplier on the injected ServerClock
    ctx.set_time_acceleration_multiplier(60);
    assert_eq!(ctx.time_acceleration_multiplier(), 60);
    ctx.set_pause_on_tick(true);
    assert!(ctx.pause_on_tick());
    assert!(!ctx.is_clock_paused());

    // One 10s base tick at 60x acceleration advances 600 virtual seconds and pauses automatically
    let step1 = ctx.step_clock_tick(10);
    assert_eq!(step1, 600);
    assert_eq!(ctx.now_unix_secs(), 1_800_000_600);
    assert!(ctx.is_clock_paused());

    // While paused, further ticks advance 0 seconds
    let step_while_paused = ctx.step_clock_tick(10);
    assert_eq!(step_while_paused, 0);
    assert_eq!(ctx.now_unix_secs(), 1_800_000_600);

    // Unpause and disable pause-on-tick for continuous accelerated simulation
    ctx.set_pause_on_tick(false);
    ctx.set_clock_paused(false);

    let mut session = SessionState::default();
    let empty = HashMap::new();
    login_pilot(&ctx, &mut session, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut session,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &empty,
        None,
    )
    .await
    .expect("SelectCharacterID");

    // -------------------------------------------------------------------------
    // 1. Skill training under accelerated virtual clock time
    // -------------------------------------------------------------------------
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().insert(
            3392,
            eve_db::TrainedSkillRecord {
                type_id: 3392,
                level: 0,
                skill_points: 0.0,
            },
        );
    });
    let sp_before = ctx
        .db
        .with_snapshot(|snap| snap.characters[&90_000_001].skill_points);
    let queue_res = ctx
        .dispatch_rpc(
            &mut session,
            "skillMgr2",
            None,
            "SaveSkillQueue",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(3392), // Mechanics I (rank 1, no prerequisites)
                PyRep::Integer(1),
            ])])],
            &empty,
            None,
        )
        .await
        .expect("SaveSkillQueue Mechanics I should succeed");
    let PyRep::KeyVal(qkv) = queue_res else {
        panic!("Expected KeyVal from SaveSkillQueue");
    };
    let skill_duration = qkv
        .get("durationSeconds")
        .and_then(|v| v.as_f64())
        .expect("durationSeconds");
    let skill_end_sp = qkv.get("endSP").and_then(|v| v.as_f64()).expect("endSP");
    assert!(skill_duration > 100.0);

    // Advance part of the training time via 60x accelerated clock ticks (no wall-clock sleep)
    ctx.set_time_acceleration_multiplier(60);
    let partial_advanced = ctx.step_clock_tick(2); // 120 virtual seconds
    assert_eq!(partial_advanced, 120);
    let queue_mid = ctx.db.with_snapshot(|snap| {
        snap.skill_queues
            .get(&90_000_001)
            .cloned()
            .unwrap_or_default()
    });
    assert_eq!(
        queue_mid.len(),
        1,
        "Skill should still be training mid-way through duration"
    );
    assert!(
        queue_mid[0].start_sp > 0.0 && queue_mid[0].start_sp < skill_end_sp,
        "Partial virtual clock advance must progress skill SP proportionally"
    );

    // Advance past remaining skill duration via accelerated tick
    let rem_ticks = ((skill_duration as u64) / 60) + 5;
    let _ = ctx.step_clock_tick(rem_ticks);
    let (queue_after, trained_skill, sp_after) = ctx.db.with_snapshot(|snap| {
        let q = snap
            .skill_queues
            .get(&90_000_001)
            .cloned()
            .unwrap_or_default();
        let sk = snap
            .skills
            .get(&90_000_001)
            .and_then(|m| m.get(&3392))
            .cloned();
        let sp = snap.characters[&90_000_001].skill_points;
        (q, sk, sp)
    });
    assert!(
        queue_after.is_empty(),
        "Skill queue must empty once virtual clock passes skill completion"
    );
    let trained_skill = trained_skill.expect("Mechanics must be recorded in trained skills");
    assert_eq!(trained_skill.level, 1);
    assert!((trained_skill.skill_points - skill_end_sp).abs() < 1e-6);
    assert!((sp_after - (sp_before + skill_end_sp)).abs() < 1e-6);

    // -------------------------------------------------------------------------
    // 2. Industry job installation & completion under accelerated virtual time
    // -------------------------------------------------------------------------
    let job_res = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "InstallJob",
            &[PyRep::Integer(691), PyRep::Integer(1), PyRep::Integer(1)],
            &empty,
            None,
        )
        .await
        .expect("InstallJob for Rifter BPO should succeed");
    let PyRep::KeyVal(jkv) = job_res else {
        panic!("Expected KeyVal from InstallJob");
    };
    let job_id = jkv.get("jobID").and_then(|v| v.as_i64()).expect("jobID");
    let job_dur = jkv
        .get("durationSeconds")
        .and_then(|v| v.as_i64())
        .expect("durationSeconds") as u64;
    assert!(job_dur > 0);

    // CompleteJob before clock advance must reject with JobNotYetComplete
    let early_err = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(job_id)],
            &empty,
            None,
        )
        .await
        .expect_err("CompleteJob before endTime must fail");
    assert_eq!(early_err.code, "IndustryJobNotReady");

    // Advance virtual clock past job_dur using 600x time acceleration
    ctx.set_time_acceleration_multiplier(600);
    let ticks_needed = (job_dur / 600) + 2;
    let _ = ctx.step_clock_tick(ticks_needed);

    let complete_res = ctx
        .dispatch_rpc(
            &mut session,
            "industryManager",
            None,
            "CompleteJob",
            &[PyRep::Integer(job_id)],
            &empty,
            None,
        )
        .await
        .expect("CompleteJob after virtual clock advance must succeed");
    let PyRep::KeyVal(ckv) = complete_res else {
        panic!("Expected KeyVal from CompleteJob");
    };
    assert_eq!(ckv.get("productTypeID"), Some(&PyRep::Integer(587)));
    let job_status = ctx
        .db
        .with_snapshot(|snap| snap.industry_jobs[&job_id].status.clone());
    assert_eq!(job_status, "Delivered");

    // -------------------------------------------------------------------------
    // 3. Planetary Interaction SDE raw P0 extraction cooldown under virtual time
    // -------------------------------------------------------------------------
    let jita_planet_id = ctx
        .sde
        .celestials_in_system(30_000_142)
        .into_iter()
        .find(|c| c.group_id == 7)
        .map(|c| c.celestial_id)
        .expect("Jita must have an SDE planet");

    // Client-supplied extra arguments / schematic overrides must be rejected
    let create_override_err = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "UserUpdateNetwork",
            &[PyRep::Integer(jita_planet_id), PyRep::Integer(65)],
            &empty,
            None,
        )
        .await
        .expect_err("UserUpdateNetwork with client override must fail");
    assert_eq!(create_override_err.code, "InvalidArgument");

    let ship_id = session.ship_id.unwrap_or(100_000_001);
    let prev_st = session.station_id;
    session.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = None;
        }
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(
            id,
            eve_db::InventoryItemRecord {
                item_id: id,
                type_id: 2524, // Barren Command Center (matches Jita I planet 40009077, Barren 2016)
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    ctx.dispatch_rpc(
        &mut session,
        "planetMgr",
        None,
        "UserUpdateNetwork",
        &[
            PyRep::Integer(jita_planet_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Integer(1),
                PyRep::Integer(2524),
                PyRep::Real(0.1),
                PyRep::Real(0.2),
            ])]),
        ],
        &empty,
        None,
    )
    .await
    .expect("UserUpdateNetwork on Jita planet should succeed");
    session.station_id = prev_st;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = prev_st;
        }
    });

    let flush_override_err = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "Flush",
            &[PyRep::Integer(jita_planet_id), PyRep::Integer(65)],
            &empty,
            None,
        )
        .await
        .expect_err("Flush with client schematic override must fail");
    assert_eq!(flush_override_err.code, "InvalidArgument");

    let flush1 = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "Flush",
            &[PyRep::Integer(jita_planet_id)],
            &empty,
            None,
        )
        .await
        .expect("Initial planetMgr.Flush should succeed");
    let PyRep::KeyVal(fkv1) = flush1 else {
        panic!("Expected KeyVal from Flush");
    };
    let cycle_time = fkv1
        .get("cycleTimeSeconds")
        .and_then(|v| v.as_i64())
        .expect("cycleTimeSeconds from SDE pinCycleTime (1643)") as u64;
    let produced_type_id = fkv1
        .get("producedTypeID")
        .and_then(|v| v.as_i64())
        .expect("producedTypeID") as u32;
    let first_qty = fkv1
        .get("producedQuantity")
        .and_then(|v| v.as_i64())
        .expect("producedQuantity");
    let poco_tax = fkv1
        .get("pocoExportTaxISK")
        .and_then(|v| v.as_f64())
        .expect("pocoExportTaxISK");
    assert_eq!(cycle_time, 300); // SDE pinCycleTime (attribute 1643) = 300s
    assert_eq!(produced_type_id, 2_268); // Aqueous Liquids (harvesterType 709 on Barren extractor 2409)
    assert_eq!(first_qty, 1_000); // SDE pinExtractionQuantity (attribute 1642) = 1000 units
    assert!(poco_tax.abs() < 1e-6); // Surface P0 extraction into extractor pin charges 0.0 orbital POCO export tax
    assert_eq!(
        fkv1.get("totalStoredQuantity"),
        Some(&PyRep::Integer(first_qty))
    );

    // Immediate second Flush before SDE pinCycleTime (300s) must reject
    let flush_early = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "Flush",
            &[PyRep::Integer(jita_planet_id)],
            &empty,
            None,
        )
        .await
        .expect_err("Flush before SDE pinCycleTime must fail");
    assert_eq!(flush_early.code, "CannotInstallExtractorNotReady");

    // Advance 600s via 1 accelerated clock tick (600x * 1s = 600s >= 300s pinCycleTime)
    let flush_step_secs = ctx.step_clock_tick(1);
    assert_eq!(flush_step_secs, 600);
    let flush2 = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "Flush",
            &[PyRep::Integer(jita_planet_id)],
            &empty,
            None,
        )
        .await
        .expect("Second planetMgr.Flush after SDE pinCycleTime virtual clock advance must succeed");
    let PyRep::KeyVal(fkv2) = flush2 else {
        panic!("Expected KeyVal from second Flush");
    };
    // Unified planetary depletion records `first_qty` (1000) into per-resource `colony_extraction_pressure`.
    // Over `flush_step_secs` (600s) idle without an active extractor pin window, pressure recovers by
    // 0.5^(600 / 43200) (~990.42), yielding colony_depletion = pressure / 100_000 (~0.009904) and
    // yield_scale = 1.0 - colony_depletion (~0.990096) -> 990 units produced, 1990 total stored.
    let recovered_pressure = (first_qty as f64)
        * 0.5_f64.powf(
            (flush_step_secs as f64)
                / eve_server::services::industry_pi::PI_DEPLETION_RECOVERY_HALF_LIFE_SECS,
        );
    let expected_yield_scale = (1.0 - (recovered_pressure / 100_000.0).min(0.40)).clamp(0.15, 1.0);
    let expected_second_qty = ((first_qty as f64) * expected_yield_scale)
        .round()
        .max(1.0) as i64;
    assert_eq!(expected_second_qty, 990);
    assert_eq!(
        fkv2.get("producedQuantity"),
        Some(&PyRep::Integer(expected_second_qty))
    );
    assert_eq!(
        fkv2.get("totalStoredQuantity"),
        Some(&PyRep::Integer(first_qty + expected_second_qty))
    );

    // Advance another tick and select a second valid SDE resource on the Barren planet (Noble Metals 2270, harvesterType 709 on 2435)
    let _ = ctx.step_clock_tick(1);
    let flush_noble = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "Flush",
            &[PyRep::Integer(jita_planet_id), PyRep::Integer(2_270)],
            &empty,
            None,
        )
        .await
        .expect("Flush selecting Noble Metals (2270) on Barren planet must succeed");
    let PyRep::KeyVal(fkv_noble) = flush_noble else {
        panic!("Expected KeyVal from Noble Metals Flush");
    };
    assert_eq!(fkv_noble.get("producedTypeID"), Some(&PyRep::Integer(2_270)));
    assert_eq!(fkv_noble.get("producedQuantity"), Some(&PyRep::Integer(1_000)));

    // Selecting a P0 resource not present on a Barren planet (Noble Gas 2310) must be rejected
    let _ = ctx.step_clock_tick(1);
    let wrong_biome_err = ctx
        .dispatch_rpc(
            &mut session,
            "planetMgr",
            None,
            "Flush",
            &[PyRep::Integer(jita_planet_id), PyRep::Integer(2_310)],
            &empty,
            None,
        )
        .await
        .expect_err("Selecting a P0 resource not on Barren planet must fail");
    assert_eq!(wrong_biome_err.code, "InvalidArgument");

    // -------------------------------------------------------------------------
    // 4. SDE Asteroid Belt daily downtime respawn (24h = 86,400s) under virtual time
    // -------------------------------------------------------------------------
    // Verify 0-arg miningScanMgr.perform_scan rejects docked callers with ShipDocked
    let scan_docked = ctx
        .dispatch_rpc(
            &mut session,
            "miningScanMgr",
            None,
            "perform_scan",
            &[],
            &empty,
            None,
        )
        .await
        .expect_err("miningScanMgr.perform_scan while docked must return ShipDocked");
    assert_eq!(scan_docked.code, "ShipDocked"); // rpc-lint: allow ShipDocked error code assertion

    // Per EVE wiki Asteroids_and_ore.md:67, Jita (30000142) has 0 asteroid belts in SDE,
    // while neighboring Perimeter (30000144) has 3 real SDE asteroid belts (group_id == 9).
    let jita_sys = ctx.systems.get_or_spawn(30_000_142);
    let jita_asteroids = jita_sys
        .populate_asteroid_belt_entities()
        .await
        .expect("populate Jita belts");
    assert!(
        jita_asteroids.is_empty(),
        "Jita (30000142) has 0 SDE asteroid belts"
    );

    let perimeter_sys = ctx.systems.get_or_spawn(30_000_144);
    let perimeter_asteroids = perimeter_sys
        .populate_asteroid_belt_entities()
        .await
        .expect("populate Perimeter belts");
    let perimeter_belt_ids: BTreeSet<i64> =
        perimeter_asteroids.iter().map(|a| a.belt_id).collect();
    assert_eq!(
        perimeter_belt_ids.len(),
        3,
        "Perimeter (30000144) must have 3 SDE asteroid belts (group_id == 9)"
    );
    let first_belt_id = *perimeter_belt_ids.iter().next().expect("Perimeter belt");
    assert_eq!(first_belt_id, 40_009_232);

    let belt_asteroids: Vec<_> = perimeter_asteroids
        .iter()
        .filter(|a| a.belt_id == first_belt_id)
        .cloned()
        .collect();
    assert!(
        belt_asteroids.len() >= 2,
        "Perimeter belt must contain multiple asteroids"
    );
    let target_ast = &belt_asteroids[0];
    let ast_id = target_ast.asteroid_id;
    let full_units = target_ast.initial_units;
    assert!(full_units > 0);

    // 4a. Partly mined belt: depleting only the first asteroid while others remain in the belt
    // must NOT schedule belt respawn (`Asteroids_and_ore.md:69`: respawn after downtime only if no asteroids left).
    let mined = perimeter_sys
        .mine_asteroid(ast_id, full_units, 0.0)
        .await
        .expect("mine first asteroid");
    assert!(mined.depleted);
    assert_eq!(mined.remaining_units, 0);
    assert!(
        perimeter_sys
            .mine_asteroid(ast_id, 1, 0.0)
            .await
            .is_err(),
        "mining a depleted asteroid must fail"
    );
    assert!(
        perimeter_sys
            .get_ball_snapshot(ast_id)
            .await
            .expect("get ball snapshot")
            .is_none(),
        "depleted asteroid must be removed from Ballpark"
    );
    let state_partly_mined = perimeter_sys
        .get_asteroid_state(ast_id)
        .await
        .expect("get asteroid state partly mined")
        .expect("asteroid state exists");
    assert!(state_partly_mined.depleted);
    assert_eq!(
        state_partly_mined.respawn_at_tick, None,
        "partly mined belt must not schedule respawn while other asteroids remain"
    );

    // Even after advancing a full 24h downtime interval, a partly mined belt must NOT respawn
    let _ = ctx.step_clock_tick(DEFAULT_BELT_RESPAWN_INTERVAL_SECS / 600);
    let _ = perimeter_sys
        .step_manual(1.0)
        .await
        .expect("step system after 24h partly mined");
    let state_still_partial = perimeter_sys
        .get_asteroid_state(ast_id)
        .await
        .expect("get asteroid state after 24h partial")
        .expect("asteroid state after 24h partial");
    assert!(state_still_partial.depleted);
    assert_eq!(state_still_partial.remaining_units, 0);

    // 4b. Align virtual clock to 10:50 UTC (600s BEFORE daily 11:00 UTC downtime) and empty the belt:
    // it must schedule respawn at that upcoming 11:00 UTC downtime (600s later), not 24h later.
    let upcoming_dt = next_downtime_unix_secs(
        ctx.now_unix_secs(),
        DEFAULT_BELT_RESPAWN_INTERVAL_SECS,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY,
    );
    let target_just_before_dt = if upcoming_dt.saturating_sub(ctx.now_unix_secs()) >= 600 {
        upcoming_dt - 600
    } else {
        upcoming_dt + DEFAULT_BELT_RESPAWN_INTERVAL_SECS - 600
    };
    ctx.advance_secs(target_just_before_dt - ctx.now_unix_secs());
    let expected_first_downtime = target_just_before_dt + 600;
    assert_eq!(
        expected_first_downtime % DEFAULT_BELT_RESPAWN_INTERVAL_SECS,
        DEFAULT_DOWNTIME_UTC_SECS_OF_DAY
    );

    for rem_ast in &belt_asteroids[1..] {
        let m = perimeter_sys
            .mine_asteroid(rem_ast.asteroid_id, rem_ast.initial_units, 0.0)
            .await
            .expect("deplete remaining asteroid in belt before downtime");
        assert!(m.depleted);
    }

    let state_before_dt = perimeter_sys
        .get_asteroid_state(ast_id)
        .await
        .expect("get asteroid state after belt empty before downtime")
        .expect("asteroid state exists");
    assert!(state_before_dt.depleted);
    assert_eq!(
        state_before_dt.respawn_at_tick,
        Some(expected_first_downtime),
        "belt emptied 600s before 11:00 UTC downtime must schedule respawn at that 11:00 UTC downtime"
    );

    // Advance 300s to 10:55 UTC (still 300s before 11:00 UTC downtime): belt stays depleted
    ctx.advance_secs(300);
    let _ = perimeter_sys
        .step_manual(1.0)
        .await
        .expect("step system at 10:55 UTC");
    assert!(
        perimeter_sys
            .get_asteroid_state(ast_id)
            .await
            .expect("get asteroid state at 10:55 UTC")
            .expect("asteroid state")
            .depleted
    );

    // Advance remaining 300s to reach 11:00 UTC downtime: entire belt respawns together
    ctx.advance_secs(300);
    assert_eq!(ctx.now_unix_secs(), expected_first_downtime);
    let _ = perimeter_sys
        .step_manual(1.0)
        .await
        .expect("step system at 11:00 UTC downtime");
    for belt_ast in &belt_asteroids {
        let state_at_dt = perimeter_sys
            .get_asteroid_state(belt_ast.asteroid_id)
            .await
            .expect("get asteroid state at downtime")
            .expect("asteroid state at downtime");
        assert!(!state_at_dt.depleted);
        assert_eq!(state_at_dt.remaining_units, belt_ast.initial_units);
        assert_eq!(state_at_dt.respawn_at_tick, None);
        assert!(
            perimeter_sys
                .get_ball_snapshot(belt_ast.asteroid_id)
                .await
                .expect("get ball snapshot at downtime")
                .is_some(),
            "respawned asteroid ball must be restored to Ballpark at downtime"
        );
    }

    // 4c. Advance 600s past downtime to 11:10 UTC and empty the belt again:
    // it must wait for the FOLLOWING day's 11:00 UTC downtime (85,800s later).
    let _ = ctx.step_clock_tick(1); // +600s -> 11:10 UTC
    let expected_following_downtime =
        expected_first_downtime + DEFAULT_BELT_RESPAWN_INTERVAL_SECS;
    for belt_ast in &belt_asteroids {
        let m = perimeter_sys
            .mine_asteroid(belt_ast.asteroid_id, belt_ast.initial_units, 0.0)
            .await
            .expect("deplete asteroid after downtime");
        assert!(m.depleted);
    }
    let state_after_dt_empty = perimeter_sys
        .get_asteroid_state(ast_id)
        .await
        .expect("get asteroid state emptied after downtime")
        .expect("asteroid state");
    assert!(state_after_dt_empty.depleted);
    assert_eq!(
        state_after_dt_empty.respawn_at_tick,
        Some(expected_following_downtime),
        "belt emptied at 11:10 UTC must wait for the following day's 11:00 UTC downtime"
    );

    // Advance virtual clock by 12 hours (43,200s -> 23:10 UTC): belt stays depleted
    let _ = ctx.step_clock_tick(43_200 / 600);
    let _ = perimeter_sys
        .step_manual(1.0)
        .await
        .expect("step system after 12h");
    let state_12h = perimeter_sys
        .get_asteroid_state(ast_id)
        .await
        .expect("get asteroid state 12h")
        .expect("asteroid state 12h");
    assert!(state_12h.depleted);
    assert_eq!(state_12h.remaining_units, 0);
    assert!(
        perimeter_sys
            .get_ball_snapshot(ast_id)
            .await
            .expect("get ball snapshot 12h")
            .is_none()
    );

    // Advance remaining 42,600s (71 ticks of 600s) to reach the following day's 11:00 UTC downtime: belt respawns
    let _ = ctx.step_clock_tick(42_600 / 600);
    assert_eq!(ctx.now_unix_secs(), expected_following_downtime);
    let _ = perimeter_sys
        .step_manual(1.0)
        .await
        .expect("step system at following downtime");
    for belt_ast in &belt_asteroids {
        let state_next_dt = perimeter_sys
            .get_asteroid_state(belt_ast.asteroid_id)
            .await
            .expect("get asteroid state at following downtime")
            .expect("asteroid state at following downtime");
        assert!(!state_next_dt.depleted);
        assert_eq!(state_next_dt.remaining_units, belt_ast.initial_units);
        assert_eq!(state_next_dt.respawn_at_tick, None);
        assert!(
            perimeter_sys
                .get_ball_snapshot(belt_ast.asteroid_id)
                .await
                .expect("get ball snapshot at following downtime")
                .is_some(),
            "respawned asteroid ball must be restored to Ballpark"
        );
    }
}

#[tokio::test]
async fn test_machonet_get_time_sqlite_restart_preserves_clock_offset_without_wallclock_jump() {
    use eve_testkit::client_harness::ContractValidationMode;

    let dir = std::env::temp_dir().join(format!(
        "evomu_it_clock_restart_1061_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after epoch")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("world_clock_restart.sqlite");

    let sde = Arc::new(
        eve_sde::SdeRegistry::open(&eve_sde::SdeRegistry::default_db_path())
            .expect("open default SDE"),
    );
    let kw = HashMap::new();
    let five_secs_ticks: i64 = 5 * 10_000_000;
    let char_id: i64 = 90_000_003;

    // Boot 1: pin clock, queue Mechanics I, run `/advancetime 791825` (+9.16d) via ClientHarness,
    // verify machoNet.GetTime stays anchored while skill queue completes, then run clean shutdown.
    {
        let db1 = Arc::new(
            eve_db::WorldRepository::open_sqlite(&db_path).expect("open sqlite boot 1"),
        );
        let ctx1 = Arc::new(ServerContext::with_sde_and_repository(
            Arc::clone(&sde),
            db1,
        ).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
        pin_clock(&ctx1);
        ctx1.seed_demo_world_fixtures();
        ctx1.db
            .provision_gm_account("gm_clock", "gm-clock-secret", char_id, "GM Clock");
        ctx1.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.clone_grade = 2;
                ch.skill_points = 0.0;
            }
            snap.skills.entry(char_id).or_default().insert(
                3392,
                eve_db::TrainedSkillRecord {
                    type_id: 3392,
                    level: 0,
                    skill_points: 0.0,
                },
            );
        });

        let mut harness1 = new_wire_harness(&ctx1, 99_101)
            .with_mode(ContractValidationMode::Ratcheted);
        harness1
            .call_ok(
                "authentication",
                None,
                "Login",
                &[
                    PyRep::String("gm_clock".into()),
                    PyRep::String("gm-clock-secret".into()),
                ],
                &kw,
            )
            .await;
        harness1
            .call_ok(
                "charUnboundMgr",
                None,
                "SelectCharacterID",
                &[PyRep::Integer(char_id)],
                &kw,
            )
            .await;

        let t_pinned_initial = harness1
            .call_ok("machoNet", None, "GetTime", &[], &kw)
            .await
            .as_i64()
            .expect("initial GetTime integer");
        let expected_pinned =
            ((TEST_CLOCK_BASE_UNIX as i64) + 11_644_473_600) * 10_000_000;
        assert_eq!(t_pinned_initial, expected_pinned);

        harness1
            .call_ok(
                "skillMgr2",
                None,
                "SaveSkillQueue",
                &[PyRep::List(vec![PyRep::Tuple(vec![
                    PyRep::Integer(3392),
                    PyRep::Integer(1),
                ])])],
                &kw,
            )
            .await;

        harness1
            .call_ok(
                "slash",
                None,
                "SlashCmd",
                &[PyRep::String("/advancetime 791825".into())],
                &kw,
            )
            .await;

        let t_after_advancetime = harness1
            .call_ok("machoNet", None, "GetTime", &[], &kw)
            .await
            .as_i64()
            .expect("post-/advancetime GetTime integer");
        assert_eq!(
            t_after_advancetime, expected_pinned,
            "/advancetime must not shift machoNet.GetTime away from pinned baseline"
        );
        assert_eq!(ctx1.clock().offset_secs(), 791_825);
        assert_eq!(ctx1.now_unix_secs(), TEST_CLOCK_BASE_UNIX + 791_825);
        let mechanics_lvl = ctx1.db.with_snapshot(|snap| {
            snap.skills
                .get(&char_id)
                .and_then(|m| m.get(&3392))
                .map(|s| s.level)
        });
        assert_eq!(
            mechanics_lvl,
            Some(1),
            "/advancetime 791825 must complete Mechanics I training via preserved server clock"
        );

        eve_server::sp6_lifecycle::flush_all_systems_final_checkpoints(&ctx1).await;
    }

    // Boot 2: reopen SQLite without resetting the restored clock. db.clock() keeps +791_825s
    // while machoNet.GetTime on the ClientHarness wire stays anchored to real host wallclock.
    {
        let db2 = Arc::new(
            eve_db::WorldRepository::open_sqlite(&db_path).expect("reopen sqlite boot 2"),
        );
        assert_eq!(db2.clock().offset_secs(), 791_825);
        assert_eq!(
            db2.persisted_unrebased_clock_offset_secs()
                .expect("read persisted unrebased offset"),
            791_825
        );
        let ctx2 = Arc::new(ServerContext::with_sde_and_repository(
            Arc::clone(&sde),
            db2,
        ).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
        let mut harness2 = new_wire_harness(&ctx2, 99_102)
            .with_mode(ContractValidationMode::Ratcheted);
        harness2
            .call_ok(
                "authentication",
                None,
                "Login",
                &[
                    PyRep::String("gm_clock".into()),
                    PyRep::String("gm-clock-secret".into()),
                ],
                &kw,
            )
            .await;
        harness2
            .call_ok(
                "charUnboundMgr",
                None,
                "SelectCharacterID",
                &[PyRep::Integer(char_id)],
                &kw,
            )
            .await;

        let wall_before = eve_server::router::context::host_wall_blueos_filetime_ticks();
        let t_restarted = harness2
            .call_ok("machoNet", None, "GetTime", &[], &kw)
            .await
            .as_i64()
            .expect("restarted GetTime integer");
        let wall_after = eve_server::router::context::host_wall_blueos_filetime_ticks();
        assert!(
            t_restarted >= wall_before - five_secs_ticks
                && t_restarted <= wall_after + five_secs_ticks,
            "restarted machoNet.GetTime ({t_restarted}) must stay anchored to host wallclock ({wall_before}..{wall_after}), not jump +9.16d"
        );
        assert!(
            ctx2.now_blueos_filetime_ticks() - t_restarted >= 791_800 * 10_000_000,
            "db.clock() must preserve the +791_825s offset across restart for skill queues and timers"
        );

        // Additional timeControl.AdvanceClock after restart keeps GetTime anchored while advancing db.clock().
        harness2
            .call_ok(
                "timeControl",
                None,
                "AdvanceClock",
                &[PyRep::Integer(60)],
                &kw,
            )
            .await;
        let t_after_tc = harness2
            .call_ok("machoNet", None, "GetTime", &[], &kw)
            .await
            .as_i64()
            .expect("post-AdvanceClock GetTime integer");
        let wall_after_tc = eve_server::router::context::host_wall_blueos_filetime_ticks();
        assert!(
            (t_after_tc - wall_after_tc).abs() < five_secs_ticks,
            "machoNet.GetTime ({t_after_tc}) must remain anchored to wallclock ({wall_after_tc}) after AdvanceClock"
        );
        assert_eq!(ctx2.clock().offset_secs(), 791_885);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

async fn setup_gm_in_space_harness<'a>(
    ctx: &'a Arc<ServerContext>,
    client_id: u64,
) -> (
    eve_testkit::client_harness::ClientHarness<ServerWireTransport<'a>>,
    u64,
    u32,
) {
    use eve_db::{InventoryFlag, InventoryItemRecord};
    use eve_machonet::service_roles::ROLE_GM_MASK;
    use eve_testkit::client_harness::ContractValidationMode;

    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let gun_id = 100_000_005_i64;
    ctx.seed_demo_world_fixtures();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(acc) = snap.accounts.get_mut("demo") {
            acc.role |= ROLE_GM_MASK;
        }
        snap.items.retain(|_, it| {
            !(it.location_id == ship_id && it.flag == InventoryFlag::HiSlot0 && !it.singleton)
        });
        snap.next_entity_id += 1;
        let ammo_id = snap.next_entity_id;
        snap.items.insert(
            ammo_id,
            InventoryItemRecord {
                item_id: ammo_id,
                type_id: 21_924,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 120,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(gun_id, true);
        for sk in [3300_u32, 3301_u32, 12_201_u32] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                eve_db::TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.combat_crimewatch_state.pending_bounty_ticks.clear();
    });
    ctx.invalidate_ship_fitting(ship_id);

    let kw = HashMap::new();
    let mut harness =
        new_wire_harness(ctx, client_id).with_mode(ContractValidationMode::Ratcheted);
    harness
        .call_ok(
            "authentication",
            None,
            "Login",
            &[
                PyRep::String("demo".into()),
                PyRep::String("demo-secret".into()),
            ],
            &kw,
        )
        .await;
    harness
        .call_ok(
            "charUnboundMgr",
            None,
            "SelectCharacterID",
            &[PyRep::Integer(char_id)],
            &kw,
        )
        .await;
    harness
        .call_ok("stationSvc", None, "Undock", &[], &kw)
        .await;
    let dogma_bind = harness
        .call_ok(
            "dogmaIM",
            None,
            "MachoBindObject",
            &[PyRep::Integer(ship_id), PyRep::None],
            &kw,
        )
        .await;
    let dogma_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&dogma_bind)
        .expect("dogmaIM bound id");
    let sys_id = ctx.db.with_snapshot(|s| s.characters[&char_id].solar_system_id);
    (harness, dogma_bid, sys_id)
}

#[tokio::test]
async fn test_advance_clock_completes_stationary_and_moving_locks_with_on_target_multievent() {
    use eve_destiny::{Ball, CombatState, DVec3, MovementMode};

    let ctx = Arc::new(
        ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()),
    );
    pin_clock(&ctx);
    let kw = HashMap::new();
    let (mut harness, dogma_bid, sys_id) =
        setup_gm_in_space_harness(&ctx, 98_101).await;

    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let gun_id = 100_000_005_i64;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let (_, ship_ball) = sys
        .get_ball_snapshot(ship_id)
        .await
        .expect("get_ball_snapshot")
        .expect("ship ball");

    let rock_target_id = 991_000_001_i64;
    let moving_target_id = 991_000_002_i64;
    for tid in [rock_target_id, moving_target_id] {
        sys.spawn_ball_with_combat(
            Ball {
                id: tid,
                type_id: 587,
                position: ship_ball.position + DVec3::new(3_500.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 3.2,
                mass: 1_350_000.0,
                radius: 35.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
        )
        .await
        .expect("spawn target");
    }

    // Ensure ship is explicitly stationary (MovementMode::Stop) and non-invulnerable (#1762).
    sys.set_movement_mode(ship_id, MovementMode::Stop)
        .await
        .expect("stop ship");
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = harness.drain_notifications();

    // 1. AddTarget breaks invulnerability and queues lock; verify !is_invulnerable & !locked before AdvanceClock.
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "AddTarget",
            &[PyRep::Integer(rock_target_id)],
            &kw,
        )
        .await;
    let cs_before = sys.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(
        !cs_before.is_invulnerable(),
        "AddTarget must break invulnerability before AdvanceClock reproduces #1762"
    );
    let locks_before = sys.get_target_locks(ship_id).await.unwrap();
    assert_eq!(locks_before.len(), 1);
    assert!(!locks_before[0].locked);

    harness
        .call_ok(
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(6)],
            &kw,
        )
        .await;

    let locks_after = sys.get_target_locks(ship_id).await.unwrap();
    assert_eq!(locks_after.len(), 1);
    assert!(
        locks_after[0].locked,
        "stationary non-invulnerable target lock must complete during AdvanceClock (#1762)"
    );
    let mut notes: Vec<(String, Vec<PyRep>)> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .map(|n| (n.event, n.args))
        .collect();
    notes.extend(harness.drain_notifications());
    let expected_stat_add = vec![PyRep::List(vec![PyRep::Tuple(vec![
        PyRep::Tuple(vec![
            PyRep::String("OnTarget".into()),
            PyRep::String("add".into()),
            PyRep::Integer(rock_target_id),
            PyRep::String(String::new()),
        ]),
        PyRep::Integer(0),
    ])])];
    assert!(
        notes
            .iter()
            .any(|(n, args)| n == "OnMultiEvent" && args == &expected_stat_add),
        "stationary AdvanceClock lock completion must emit OnMultiEvent OnTarget add (#1781), got: {notes:?}"
    );

    // Module activation on the newly locked target must succeed immediately (no TargetNotLocked).
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "Activate",
            &[
                PyRep::Integer(gun_id),
                PyRep::String("projectileFired".into()),
                PyRep::Integer(rock_target_id),
                PyRep::Integer(1),
            ],
            &kw,
        )
        .await;
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "Deactivate",
            &[PyRep::Integer(gun_id)],
            &kw,
        )
        .await;
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "RemoveTarget",
            &[PyRep::Integer(rock_target_id)],
            &kw,
        )
        .await;

    // 2. Moving ship (MovementMode::Follow) completing lock inside AdvanceClock (#1781 diag_ff_4s).
    sys.set_movement_mode(
        ship_id,
        MovementMode::Follow {
            target_id: moving_target_id,
            range: 1_000.0,
        },
    )
    .await
    .expect("Follow moving_target_id");
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = harness.drain_notifications();
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "AddTarget",
            &[PyRep::Integer(moving_target_id)],
            &kw,
        )
        .await;
    harness
        .call_ok(
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(5)],
            &kw,
        )
        .await;

    let locks_mov = sys.get_target_locks(ship_id).await.unwrap();
    assert_eq!(locks_mov.len(), 1);
    assert!(
        locks_mov[0].locked,
        "moving target lock must complete inside AdvanceClock"
    );
    let mut mov_notes: Vec<(String, Vec<PyRep>)> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .map(|n| (n.event, n.args))
        .collect();
    mov_notes.extend(harness.drain_notifications());
    let expected_mov_add = vec![PyRep::List(vec![PyRep::Tuple(vec![
        PyRep::Tuple(vec![
            PyRep::String("OnTarget".into()),
            PyRep::String("add".into()),
            PyRep::Integer(moving_target_id),
            PyRep::String(String::new()),
        ]),
        PyRep::Integer(0),
    ])])];
    assert!(
        mov_notes
            .iter()
            .any(|(n, args)| n == "OnMultiEvent" && args == &expected_mov_add),
        "moving AdvanceClock lock completion must emit OnMultiEvent OnTarget add (#1781), got: {mov_notes:?}"
    );
}

#[tokio::test]
async fn test_advance_clock_steps_stationary_auto_repeat_turrets_to_kill_wreck_and_bounty() {
    use eve_destiny::{Ball, DamageVector, DVec3, MovementMode};
    use eve_server::combat::npc_ai::npc_test_helpers::with_or_insert_npc_spawn_manager;
    use eve_server::combat::npc_ai::{NpcAiState, NpcCombatEntity};

    let ctx = Arc::new(
        ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()),
    );
    pin_clock(&ctx);
    let kw = HashMap::new();
    let (mut harness, dogma_bid, sys_id) =
        setup_gm_in_space_harness(&ctx, 98_102).await;

    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let t1_id = 100_000_005_i64; // Seeded 200mm AutoCannon II in HiSlot0
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .set_movement_mode(ship_id, MovementMode::Stop)
        .await
        .unwrap();
    let (_, ship_ball) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();

    // Spawn a real tracked Pithi Invader (16997) belt rat in NpcSpawnManager (#1762 Comment 1 repro).
    let npc_type_id = ctx
        .sde
        .types
        .get(&16_997)
        .map(|t| t.type_id)
        .unwrap_or_else(|| {
            ctx.sde
                .types
                .iter()
                .find(|(_, t)| {
                    t.category_id == 11 && ctx.sde.resolve_wreck_type_id(t.type_id, None).is_some()
                })
                .map(|(&tid, _)| tid)
                .expect("at least one NPC entity type in SDE")
        });
    let npc_id = 992_000_001_i64;
    let npc_pos = ship_ball.position + DVec3::new(1_200.0, 0.0, 0.0);
    sys_h
        .spawn_ball_with_combat(
            Ball {
                id: npc_id,
                type_id: npc_type_id,
                position: npc_pos,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            ctx.build_type_combat_state(npc_type_id),
        )
        .await
        .expect("spawn tracked rat ball");
    with_or_insert_npc_spawn_manager(&ctx, sys_id, |mgr| {
        mgr.entities.insert(
            npc_id,
            NpcCombatEntity {
                ball_id: npc_id,
                type_id: npc_type_id,
                faction_id: 500_010,
                state: NpcAiState::Idle,
                spawn_group_id: 0,
                spawn_pos: npc_pos,
                target_id: None,
                bounty_isk: 12_500.0,
                optimal_range: 5_000.0,
                orbit_range: 3_000.0,
                base_dps: 10.0,
                damage_vector: DamageVector::default(),
                last_attack_tick: 0,
                has_shield_rep: false,
                has_armor_rep: false,
            },
        );
    });

    let cs_npc_initial = sys_h.get_combat_state(npc_id).await.unwrap().unwrap();
    let initial_hp =
        cs_npc_initial.shield_hp + cs_npc_initial.armor_hp + cs_npc_initial.structure_hp;
    assert!(
        initial_hp > 150.0,
        "expected rat HP > 150 for multi-cycle test, got {initial_hp}"
    );

    // Lock stationary rat via AddTarget + AdvanceClock(6)
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "AddTarget",
            &[PyRep::Integer(npc_id)],
            &kw,
        )
        .await;
    harness
        .call_ok(
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(6)],
            &kw,
        )
        .await;
    assert!(sys_h.get_target_locks(ship_id).await.unwrap()[0].locked);

    let (km_before, wallet_before) = ctx
        .db
        .with_snapshot(|s| (s.killmails.len(), s.characters[&char_id].balance));
    let items_before: std::collections::HashSet<i64> =
        ctx.db.with_snapshot(|s| s.items.keys().copied().collect());

    // Activate repeating turret: deals initial t=0 volley, leaving NPC alive for AdvanceClock cycles.
    harness
        .call_ok(
            "dogmaIM",
            Some(dogma_bid),
            "Activate",
            &[
                PyRep::Integer(t1_id),
                PyRep::String("projectileFired".into()),
                PyRep::Integer(npc_id),
                PyRep::Integer(1),
            ],
            &kw,
        )
        .await;
    let cs_after_initial = sys_h
        .get_combat_state(npc_id)
        .await
        .unwrap()
        .expect("NPC must survive initial volley so auto-repeat cycles decide the kill");
    let hp_after_initial =
        cs_after_initial.shield_hp + cs_after_initial.armor_hp + cs_after_initial.structure_hp;
    assert!(
        hp_after_initial < initial_hp,
        "initial turret activation shot should damage NPC ({hp_after_initial} < {initial_hp})"
    );

    // Advance clock solely via timeControl.AdvanceClock(6) — NO step_manual or world tick!
    let mut destroyed = false;
    for _ in 0..15 {
        harness
            .call_ok(
                "timeControl",
                None,
                "AdvanceClock",
                &[PyRep::Integer(6)],
                &kw,
            )
            .await;
        if sys_h.get_ball_snapshot(npc_id).await.unwrap().is_none() {
            destroyed = true;
            break;
        }
    }
    assert!(
        destroyed,
        "stationary ship auto-repeat turret cycles must destroy NPC across AdvanceClock (#1762 Comment 1)"
    );

    let (km_after, pending_bounty, wallet_after, new_wrecks) = ctx.db.with_snapshot(|snap| {
        let km_len = snap.killmails.len();
        let pending_bounty = snap
            .combat_crimewatch_state
            .pending_bounty_ticks
            .get(&(sys_id, char_id))
            .copied()
            .unwrap_or(0.0);
        let wallet = snap.characters[&char_id].balance;
        let wrecks: Vec<i64> = snap
            .items
            .iter()
            .filter(|(id, it)| {
                !items_before.contains(id)
                    && it.location_id == i64::from(sys_id)
                    && ctx
                        .sde
                        .types
                        .get(&it.type_id)
                        .is_some_and(|t| t.group_id == 186)
            })
            .map(|(&id, _)| id)
            .collect();
        (km_len, pending_bounty, wallet, wrecks)
    });
    assert_eq!(
        km_after,
        km_before + 1,
        "NPC death inside AdvanceClock must produce a killmail (#1762 Comment 1)"
    );
    assert!(
        !new_wrecks.is_empty(),
        "NPC death inside AdvanceClock must spawn a wreck (#1762 Comment 1)"
    );
    assert!(
        pending_bounty > 0.0 || wallet_after > wallet_before,
        "NPC death inside AdvanceClock must credit or accrue bounty (pending={pending_bounty}, wallet={wallet_after:?} vs {wallet_before:?})"
    );
}

