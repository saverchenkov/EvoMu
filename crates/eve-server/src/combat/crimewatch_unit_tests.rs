//! Unit and mutation-killing tests for `combat::crimewatch`.

use super::*;
use crate::router::ServerContext;
use eve_db::{
    InventoryFlag, InventoryItemRecord, PersistedInsurgencyCampaign,
};
use eve_destiny::{Ball, MovementMode};
use eve_sde::SdeRegistry;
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

fn spawn_ship(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    owner_id: i64,
    type_id: u32,
    pos: DVec3,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id,
                owner_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 100_000.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        snap.item_positions.insert(ship_id, [pos.x, pos.y, pos.z]);
        if let Some(ch) = snap.characters.get_mut(&owner_id) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let mut cs = ctx.build_ship_combat_state(owner_id, ship_id, type_id);
    cs.capacitor = 200.0;
    sys_handle.try_spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_100_000.0,
            radius: 40.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        },
        cs,
    );
}

#[test]
fn sec_status_loss_and_concord_delay_exact_boundaries() {
    // Boundary at current_sec <= -10.0
    assert_eq!(compute_sec_status_loss(-10.0, 5.0, false, 1.0), 0.0);
    assert_eq!(compute_sec_status_loss(-10.5, 5.0, true, 1.0), 0.0);
    assert!(compute_sec_status_loss(-9.99, 5.0, false, 1.0) > 0.0);

    // Exact arithmetic verification for ship (0.025) vs pod (0.25)
    // current_sec = 2.0, target_sec = 7.0, sys_sec = 0.8:
    // standing_factor = 1.0 + (7.0 - 2.0) / 100.0 = 1.05
    // ship mod_pct = 0.025 * 0.8 * 1.05 = 0.021 -> (10.0 - 2.0) * 0.021 = 0.168
    let ship_loss = compute_sec_status_loss(2.0, 7.0, false, 0.8);
    assert!((ship_loss - 0.168).abs() < 1e-12);
    let pod_loss = compute_sec_status_loss(2.0, 7.0, true, 0.8);
    assert!((pod_loss - 1.68).abs() < 1e-12);

    // Negative sys_sec clamped to 0.0; extreme negative target_sec clamped to 0.0; current_sec > 10.0 clamped to 0.0
    assert_eq!(compute_sec_status_loss(0.0, 0.0, false, -0.3), 0.0);
    assert_eq!(compute_sec_status_loss(5.0, -150.0, true, 1.0), 0.0);
    assert_eq!(compute_sec_status_loss(10.5, 5.0, true, 1.0), 0.0);

    // concord_delay_for_security across all high-sec bands and low-sec fallback
    assert_eq!(concord_delay_for_security(1.0), 6.0);
    assert_eq!(concord_delay_for_security(0.9), 6.0);
    assert_eq!(concord_delay_for_security(0.85), 6.0);
    assert_eq!(concord_delay_for_security(0.8), 8.0);
    assert_eq!(concord_delay_for_security(0.7), 11.0);
    assert_eq!(concord_delay_for_security(0.6), 14.0);
    assert_eq!(concord_delay_for_security(0.5), 19.0);
    assert_eq!(
        concord_delay_for_security(0.4),
        crate::formulas::concord_response_delay_sec(0.4)
    );
}

#[test]
fn aggression_manager_and_director_exact_timer_and_security_boundaries() {
    let mut mgr = AggressionManager::new();
    let rec = mgr.record_aggression(101, 202, 30_000_142, true, true, 1_000);
    assert_eq!(rec.aggressor_char_id, 101);
    assert_eq!(rec.victim_char_id, 202);
    assert_eq!(rec.system_id, 30_000_142);
    assert_eq!(rec.started_unix, 1_000);
    assert_eq!(rec.expires_unix, 1_900);
    assert!(rec.is_legal);
    assert!(rec.is_pod);

    assert!(mgr.get_aggression(101, 202, 1_899).is_some());
    assert!(mgr.get_aggression(101, 202, 1_900).is_none());
    assert!(!mgr.is_aggressor_against(202, 101, 1_500));

    mgr.record_aggression(103, 202, 30_000_142, false, false, 1_100);
    mgr.record_aggression(104, 999, 30_000_142, false, false, 1_100);
    assert_eq!(mgr.list_active_aggressors_for_victim(202, 1_900), vec![103]);
    assert!(mgr.list_active_aggressors_for_victim(202, 2_000).is_empty());

    let mut dir = CrimeWatchDirector::new();
    let now = 10_000;
    dir.trigger_weapon_timer(501, now);
    assert_eq!(dir.states[&501].weapon_timer_until_unix, now + 60);
    dir.trigger_suspect_flag(501, now);
    assert_eq!(dir.states[&501].suspect_flag_until_unix, now + 900);
    assert!(dir.is_suspect(501, now + 899));
    assert!(!dir.is_suspect(501, now + 900));
    assert!(!dir.is_suspect(999_999, now));

    // Remote assistance at 0.45 (high-sec boundary) vs 0.44 (low-sec boundary)
    let rem_hi = dir.handle_criminal_remote_assistance(502, 503, 9_001, 30_000_142, 0.45, now);
    assert_eq!(
        rem_hi,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 19.0,
            arrival_unix: now + 19,
        }
    );
    assert_eq!(dir.states[&502].weapon_timer_until_unix, now + 60);
    assert_eq!(dir.states[&502].pvp_timer_until_unix, now + 900);
    assert_eq!(dir.states[&502].criminal_flag_until_unix, now + 900);
    assert_eq!(
        dir.states[&502].pending_concord_arrival,
        Some((30_000_142, now + 19, 9_001, 0))
    );

    let rem_lo = dir.handle_criminal_remote_assistance(504, 503, 9_002, 30_002_000, 0.44, now);
    assert_eq!(
        rem_lo,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 0.0,
            arrival_unix: now,
        }
    );
    assert!(dir.states[&504].pending_concord_arrival.is_none());

    // Corruption stage 4 vs 5 at sys_sec == 0.45
    let sys_id = 30_000_142;
    dir.system_corruption_stages.insert(sys_id, 4);
    let stg4_eval =
        dir.handle_combat_aggression_with_pod(601, 602, 8_001, sys_id, 0.45, false, false, now);
    assert_eq!(
        stg4_eval,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 19.0,
            arrival_unix: now + 19,
        }
    );

    dir.system_corruption_stages.insert(sys_id, 5);
    let stg5_ship =
        dir.handle_combat_aggression_with_pod(603, 602, 8_002, sys_id, 0.45, false, false, now);
    assert_eq!(stg5_ship, AggressionEvaluation::SuspectFlagTriggered);
    assert_eq!(dir.states[&603].suspect_flag_until_unix, now + 900);
    assert!(dir.states[&603].pending_concord_arrival.is_none());

    // Low-sec boundary: 0.44 vs 0.01 vs 0.0 (null-sec)
    let lo_ship =
        dir.handle_combat_aggression_with_pod(604, 602, 8_003, 30_002_001, 0.01, false, false, now);
    assert_eq!(lo_ship, AggressionEvaluation::SuspectFlagTriggered);
    let lo_pod =
        dir.handle_combat_aggression_with_pod(604, 602, 8_003, 30_002_001, 0.01, false, true, now);
    assert_eq!(
        lo_pod,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 0.0,
            arrival_unix: now,
        }
    );
    assert_eq!(dir.states[&604].suspect_flag_until_unix, 0);
    assert_eq!(dir.states[&604].criminal_flag_until_unix, now + 900);

    let null_pod =
        dir.handle_combat_aggression_with_pod(605, 602, 8_004, 30_003_001, 0.0, false, true, now);
    assert_eq!(null_pod, AggressionEvaluation::LegalEngagement);
    let wh_ship =
        dir.handle_combat_aggression_with_pod(606, 602, 8_005, 31_000_001, -1.0, false, false, now);
    assert_eq!(wh_ship, AggressionEvaluation::LegalEngagement);
}

#[test]
fn crimewatch_lock_corruption_campaigns_and_report_ring_buffer() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_800_000_000)));
    let now = ctx.now_unix();
    let sys_active = 30_000_142;
    let sys_future = 30_000_144;
    let sys_expired = 30_002_187;

    ctx.db.with_mut_snapshot(|snap| {
        // Active at exact boundary now == forecasting_end_unix
        snap.insurgency_runtime.campaigns.insert(
            1,
            PersistedInsurgencyCampaign {
                campaign_id: 1,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                fob_solar_system_id: sys_active,
                systems: vec![sys_active, 30_000_145],
                created_at_unix: now.saturating_sub(100),
                forecasting_end_unix: now,
                active_end_unix: now + 100,
                winddown_end_unix: now + 200,
                corruption_points: HashMap::from([(sys_active, 100), (30_000_145, 100_000)]),
                suppression_points: HashMap::new(),
            },
        );
        // System state has higher stage (4) than campaign 1 (stage 1) on sys_active
        snap.system_states
            .entry(sys_active)
            .or_default()
            .insurgency_corruption_stage = 4;
        // Future campaign (now < forecasting_end_unix) -> ignored
        snap.insurgency_runtime.campaigns.insert(
            2,
            PersistedInsurgencyCampaign {
                campaign_id: 2,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                fob_solar_system_id: sys_future,
                systems: vec![sys_future],
                created_at_unix: now,
                forecasting_end_unix: now + 1,
                active_end_unix: now + 100,
                winddown_end_unix: now + 200,
                corruption_points: HashMap::from([(sys_future, 100_000)]),
                suppression_points: HashMap::new(),
            },
        );
        // Expired campaign (now == winddown_end_unix) -> ignored
        snap.insurgency_runtime.campaigns.insert(
            3,
            PersistedInsurgencyCampaign {
                campaign_id: 3,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                fob_solar_system_id: sys_expired,
                systems: vec![sys_expired],
                created_at_unix: now.saturating_sub(500),
                forecasting_end_unix: now.saturating_sub(400),
                active_end_unix: now.saturating_sub(100),
                winddown_end_unix: now,
                corruption_points: HashMap::from([(sys_expired, 100_000)]),
                suppression_points: HashMap::new(),
            },
        );
    });

    let lock = CrimeWatchLock::new(Arc::clone(&ctx.db));
    let (stage_active, stage_camp) = lock.with_crimewatch(|dir| {
        assert!(!dir.system_corruption_stages.contains_key(&sys_future));
        assert!(!dir.system_corruption_stages.contains_key(&sys_expired));
        (
            dir.system_corruption_stages.get(&sys_active).copied(),
            dir.system_corruption_stages.get(&30_000_145).copied(),
        )
    });
    assert_eq!(stage_active, Some(4));
    assert_eq!(stage_camp, Some(5));
    lock.with_mut_crimewatch(|dir| {
        dir.system_corruption_stages.insert(sys_active, 5);
    });
    assert_eq!(
        ctx.db.with_snapshot(|s| s.system_states[&sys_active].insurgency_corruption_stage),
        5
    );
    ctx.advance_secs(1);
    lock.with_crimewatch(|dir| {
        assert_eq!(dir.system_corruption_stages.get(&sys_future).copied(), Some(5));
        assert!(!dir.system_corruption_stages.contains_key(&sys_expired));
    });

    // Empty push is no-op; 32 reports kept; 33rd evicts 1st
    lock.push_concord_reports(&[]);
    assert!(lock.concord_reports().is_empty());
    let rep_32: Vec<ConcordExecutionReport> = (1..=32)
        .map(|i| ConcordExecutionReport {
            criminal_char_id: i,
            victim_char_id: 0,
            concord_ball_id: i,
            kill_right_id: 0,
            webbed_speed_fraction: 0.0,
            warp_scramble_strength: 100,
            capacitor_after_neut: 0.0,
            ecm_jammed: true,
            locks_cleared: 0,
            death_result: Err("test".into()),
        })
        .collect();
    lock.push_concord_reports(&rep_32);
    assert_eq!(lock.concord_reports().len(), 32);
    assert_eq!(lock.concord_reports()[0].criminal_char_id, 1);

    lock.push_concord_reports(&[ConcordExecutionReport {
        criminal_char_id: 33,
        victim_char_id: 0,
        concord_ball_id: 33,
        kill_right_id: 0,
        webbed_speed_fraction: 0.0,
        warp_scramble_strength: 100,
        capacitor_after_neut: 0.0,
        ecm_jammed: true,
        locks_cleared: 0,
        death_result: Err("test".into()),
    }]);
    let after = lock.concord_reports();
    assert_eq!(after.len(), 32);
    assert_eq!(after[0].criminal_char_id, 2);
    assert_eq!(after[31].criminal_char_id, 33);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_concord_arrival_boundary_and_bounty_sec_gain_intervals() {
    let ctx = test_ctx();
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142;
    let crim = 90_000_001;
    let victim = 90_000_002;
    let ship_id = 100_110_001;
    spawn_ship(&ctx, sys_id, ship_id, crim, 587, DVec3::new(500.0, 0.0, 0.0));

    let now = ctx.now_unix();
    let mut cw = CrimeWatchDirector::new();
    let eval = cw.handle_combat_aggression(crim, victim, ship_id, sys_id, 1.0, false, now);
    let arrival = match eval {
        AggressionEvaluation::CriminalFlagTriggered { arrival_unix, .. } => arrival_unix,
        other => panic!("expected CriminalFlagTriggered, got {other:?}"),
    };

    // At arrival - 1, CONCORD does not fire yet
    let early = cw.step_concord(&ctx, arrival - 1, 7).await;
    assert!(early.is_empty());
    assert!(cw.states[&crim].pending_concord_arrival.is_some());

    // Pre-create an active KillRight so step_concord reuses existing_kr
    crate::services::combat_crimewatch::create_kill_right(&ctx, 77_889, victim, crim, 0.0);

    let fired = cw.step_concord(&ctx, arrival, 7).await;
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].kill_right_id, 77_889);

    // Non-positive bounty or killer_char_id returns early
    let char_id = 90_000_002;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.security_status = 1.0;
        }
    });
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_001, char_id, 0.0);
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_002, char_id, -50.0);
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_003, 0, 100_000.0);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.characters[&char_id].security_status),
        1.0
    );

    // 1st kill in 900s interval gains sec status; 2nd kill with smaller bounty does not; 3rd kill with larger bounty gains incremental difference
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_010, char_id, 100_000.0);
    let sec1 = ctx.db.with_snapshot(|s| s.characters[&char_id].security_status);
    assert!(sec1 > 1.0);

    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_011, char_id, 80_000.0);
    let sec2 = ctx.db.with_snapshot(|s| s.characters[&char_id].security_status);
    assert!((sec2 - sec1).abs() < 1e-12);

    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_012, char_id, 300_000.0);
    let sec3 = ctx.db.with_snapshot(|s| s.characters[&char_id].security_status);
    assert!(sec3 > sec2);

    // Advance 900s -> interval resets and smaller bounty now grants gain again
    ctx.advance_secs(900);
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_013, char_id, 50_000.0);
    let sec4 = ctx.db.with_snapshot(|s| s.characters[&char_id].security_status);
    assert!(sec4 > sec3);

    // At security_status == 5.0, no further gain is applied
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.characters.get_mut(&char_id) {
            c.security_status = 5.0;
        }
    });
    ctx.advance_secs(900);
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 900_014, char_id, 500_000.0);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.characters[&char_id].security_status),
        5.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crimewatch_stage5_pod_override_skip_guards_lock_drop_tick_and_bounty_dedup() {
    // 1. Stage 5 corruption overrides non-pod aggression to Suspect, NEVER pod aggression in highsec;
    //    is_legal=true yields LegalEngagement; director.get_aggression honors expires_unix boundary.
    let mut dir = CrimeWatchDirector::new();
    let sys_id = 30_000_142;
    let now = 20_000;
    dir.system_corruption_stages.insert(sys_id, 5);

    let legal = dir.handle_combat_aggression(701, 702, 7_001, sys_id, 0.9, true, now);
    assert_eq!(legal, AggressionEvaluation::LegalEngagement);
    assert_eq!(dir.states[&701].criminal_flag_until_unix, 0);
    assert_eq!(dir.states[&701].suspect_flag_until_unix, 0);
    assert!(dir.get_aggression(701, 702, now + 899).is_some());
    assert!(dir.get_aggression(701, 702, now + 900).is_none());

    let pod_in_stage5 =
        dir.handle_combat_aggression_with_pod(703, 702, 7_002, sys_id, 0.9, false, true, now);
    assert_eq!(
        pod_in_stage5,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 6.0,
            arrival_unix: now + 6,
        }
    );
    assert!(dir.states[&703].pending_concord_arrival.is_some());

    // 2. step_concord expiry + invalid target skip guards (expired flag, docked, wrong system, mismatched ship, capsule, off-grid)
    let ctx = test_ctx();
    let t_now = ctx.now_unix();
    let crim_docked = 90_000_001;
    let crim_capsule = 90_000_002;
    let crim_live = 90_000_003;
    let victim = 90_000_004;
    let pod_id = 1_000_991_001;
    let live_ship_id = 1_000_991_002;

    spawn_ship(&ctx, sys_id, live_ship_id, crim_live, 587, DVec3::new(10_000.0, 0.0, 0.0));
    spawn_ship(&ctx, sys_id, pod_id, crim_capsule, 670, DVec3::new(15_000.0, 0.0, 0.0));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&crim_docked) {
            ch.station_id = Some(60_003_760);
            ch.active_ship_id = 1_000_991_099;
        }
        if !snap.characters.contains_key(&crim_live) {
            let mut c = snap.characters.values().next().cloned().unwrap();
            c.character_id = crim_live;
            c.station_id = None;
            c.structure_id = None;
            c.solar_system_id = sys_id;
            c.active_ship_id = live_ship_id;
            snap.characters.insert(crim_live, c);
        }
    });

    let mut cw = CrimeWatchDirector::new();
    // Expired criminal flag (now >= criminal_flag_until_unix) cleared cleanly without spawning
    let st_expired = cw.get_or_create(990_001);
    st_expired.criminal_flag_until_unix = t_now;
    st_expired.pending_concord_arrival = Some((sys_id, t_now, 1_000_991_098, victim));
    // Docked, capsule, wrong ship, and missing ball criminals are skipped cleanly
    cw.get_or_create(crim_docked).pending_concord_arrival = Some((sys_id, t_now, 1_000_991_099, victim));
    cw.get_or_create(crim_capsule).pending_concord_arrival = Some((sys_id, t_now, pod_id, victim));
    cw.get_or_create(crim_live).pending_concord_arrival = Some((sys_id, t_now, live_ship_id + 999, victim));
    let skipped = cw.step_concord(&ctx, t_now, 11).await;
    assert!(skipped.is_empty());
    assert_eq!(cw.states[&990_001].criminal_flag_until_unix, 0);
    assert!(cw.states[&990_001].pending_concord_arrival.is_none());

    // 3. CrimeWatchLock::write persistence + tick_concord_responses arrival dispatch & transient ball despawn boundary
    {
        let mut guard = ctx.crimewatch.write().unwrap();
        let eval = guard.handle_combat_aggression(crim_live, victim, live_ship_id, sys_id, 0.9, false, t_now);
        assert!(matches!(eval, AggressionEvaluation::CriminalFlagTriggered { .. }));
    }
    {
        let read_guard = ctx.crimewatch.read().unwrap();
        assert!(read_guard.states.contains_key(&crim_live));
        assert!(read_guard.get_aggression(crim_live, victim, t_now).is_some());
    }

    let arrival_unix = t_now + 6;
    tick_concord_responses(&ctx, arrival_unix).await;
    let reports = ctx.crimewatch.concord_reports();
    assert_eq!(reports.len(), 1);
    let concord_ball_id = reports[0].concord_ball_id;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    assert!(sys_handle.get_ball_snapshot(concord_ball_id).await.unwrap().is_some());

    // Before CONCORD_ON_GRID_DURATION_SECS elapses -> commander stays on grid; at exact boundary -> despawned
    tick_concord_responses(&ctx, arrival_unix + CONCORD_ON_GRID_DURATION_SECS - 1).await;
    assert!(sys_handle.get_ball_snapshot(concord_ball_id).await.unwrap().is_some());
    tick_concord_responses(&ctx, arrival_unix + CONCORD_ON_GRID_DURATION_SECS).await;
    assert!(sys_handle.get_ball_snapshot(concord_ball_id).await.unwrap().is_none());

    // 4. credit_specialized_npc_bounty_and_sec_status deduplicates identical npc_ball_id
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state.pending_bounty_ticks.clear();
    });
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 955_001, crim_live, 125_000.0);
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 955_001, crim_live, 125_000.0);
    let credited_total = ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .pending_bounty_ticks
            .get(&(sys_id, crim_live))
            .copied()
            .unwrap_or(0.0)
    });
    assert!((credited_total - 125_000.0).abs() < 1e-6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tick_concord_responses_and_step_concord_edge_guards() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let crim = 90_000_001;
    let victim = 90_000_002;
    let ship_id = 100_210_001;
    spawn_ship(&ctx, sys_id, ship_id, crim, 587, DVec3::new(900.0, 0.0, 0.0));

    let now = ctx.now_unix();
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    // Spawn a dummy ball to verify pending_concord_despawns persistence across CrimeWatchWriteGuard Drop and tick_concord_responses
    let dummy_concord_ball = 100_210_999;
    sys_handle.try_spawn_ball_with_combat(
        Ball {
            id: dummy_concord_ball,
            type_id: 11957,
            position: DVec3::new(100.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 1_200.0,
            inertia: 0.1,
            mass: 10_000_000.0,
            radius: 120.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        },
        ctx.build_type_combat_state(11957),
    );

    let arrival = {
        let mut cw = ctx.crimewatch.write().expect("crimewatch write lock");
        cw.pending_concord_despawns
            .push((sys_id, dummy_concord_ball, now + 30));
        match cw.handle_combat_aggression(crim, victim, ship_id, sys_id, 1.0, false, now) {
            AggressionEvaluation::CriminalFlagTriggered { arrival_unix, .. } => arrival_unix,
            other => panic!("expected CriminalFlagTriggered, got {other:?}"),
        }
    };

    // Before arrival: dummy ball remains in ballpark
    tick_concord_responses(&ctx, arrival - 1).await;
    assert!(sys_handle.get_ball_snapshot(dummy_concord_ball).await.unwrap().is_some());
    assert!(ctx.crimewatch.concord_reports().is_empty());

    // At arrival: CONCORD executes criminal ship and schedules CONCORD Commander despawn
    tick_concord_responses(&ctx, arrival).await;
    let reports = ctx.crimewatch.concord_reports();
    assert_eq!(reports.len(), 1);
    let concord_ball_id = reports[0].concord_ball_id;
    assert!(reports[0].death_result.is_ok());
    assert!(sys_handle.get_ball_snapshot(concord_ball_id).await.unwrap().is_some());

    // Before CONCORD_ON_GRID_DURATION_SECS elapses: CONCORD ball remains on grid, dummy ball at now+30 despawns
    tick_concord_responses(&ctx, now + 30).await;
    assert!(sys_handle.get_ball_snapshot(dummy_concord_ball).await.unwrap().is_none());
    assert!(sys_handle.get_ball_snapshot(concord_ball_id).await.unwrap().is_some());

    // After CONCORD_ON_GRID_DURATION_SECS elapses: CONCORD Commander ball is removed from grid
    tick_concord_responses(&ctx, arrival + CONCORD_ON_GRID_DURATION_SECS).await;
    assert!(sys_handle.get_ball_snapshot(concord_ball_id).await.unwrap().is_none());

    // Direct step_concord edge guards:
    // 1. Remaining pending despawn (now < remove_at), expired criminal flag, missing char, docked char,
    //    wrong ship_id, missing ship item, and missing ball in ballpark.
    let mut dir = CrimeWatchDirector::new();
    dir.pending_concord_despawns.push((sys_id, 888_777, now + 500));

    // Expired criminal flag clears pending arrival
    dir.states.insert(
        90_999_001,
        CharacterCrimeWatchState {
            character_id: 90_999_001,
            criminal_flag_until_unix: now + 5,
            pending_concord_arrival: Some((sys_id, now + 10, 100_000_001, victim)),
            ..Default::default()
        },
    );
    // Missing character in DB
    dir.states.insert(
        90_999_002,
        CharacterCrimeWatchState {
            character_id: 90_999_002,
            criminal_flag_until_unix: now + 900,
            pending_concord_arrival: Some((sys_id, now, 100_000_001, victim)),
            ..Default::default()
        },
    );
    // Docked character (station_id = Some)
    let docked_char = 90_999_003;
    let wrong_ship_char = 90_999_004;
    let missing_item_char = 90_999_005;
    let missing_ball_char = 90_999_006;
    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap.characters[&crim].clone();

        let mut c3 = base_ch.clone();
        c3.character_id = docked_char;
        c3.station_id = Some(60_003_760);
        c3.solar_system_id = sys_id;
        c3.active_ship_id = 100_220_003;
        snap.characters.insert(docked_char, c3);

        let mut c4 = base_ch.clone();
        c4.character_id = wrong_ship_char;
        c4.station_id = None;
        c4.structure_id = None;
        c4.solar_system_id = sys_id;
        c4.active_ship_id = 100_220_004;
        snap.characters.insert(wrong_ship_char, c4);

        let mut c5 = base_ch.clone();
        c5.character_id = missing_item_char;
        c5.station_id = None;
        c5.structure_id = None;
        c5.solar_system_id = sys_id;
        c5.active_ship_id = 100_220_005; // not in snap.items
        snap.characters.insert(missing_item_char, c5);

        let mut c6 = base_ch;
        c6.character_id = missing_ball_char;
        c6.station_id = None;
        c6.structure_id = None;
        c6.solar_system_id = sys_id;
        c6.active_ship_id = 100_220_006;
        snap.characters.insert(missing_ball_char, c6);
        snap.items.insert(
            100_220_006,
            InventoryItemRecord {
                item_id: 100_220_006,
                type_id: 587,
                owner_id: missing_ball_char,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
    });
    for (cid, sid) in [
        (docked_char, 100_220_003),
        (wrong_ship_char, 100_999_999),
        (missing_item_char, 100_220_005),
        (missing_ball_char, 100_220_006),
    ] {
        dir.states.insert(
            cid,
            CharacterCrimeWatchState {
                character_id: cid,
                criminal_flag_until_unix: now + 900,
                pending_concord_arrival: Some((sys_id, now, sid, victim)),
                ..Default::default()
            },
        );
    }

    let edge_reports = dir.step_concord(&ctx, now + 10, 99).await;
    assert!(edge_reports.is_empty());
    assert_eq!(dir.pending_concord_despawns, vec![(sys_id, 888_777, now + 500)]);
    assert_eq!(dir.states[&90_999_001].criminal_flag_until_unix, 0);
    assert!(dir.states[&90_999_001].pending_concord_arrival.is_none());

    // 2. victim_char_id == 0 -> kill_right_id == 0, plus pre-logged sec_status_transaction skips duplicate sec penalty
    let ship_id_2 = 100_210_002;
    spawn_ship(&ctx, sys_id, ship_id_2, crim, 587, DVec3::new(1200.0, 0.0, 0.0));
    crate::combat::crimewatch_tail_test_helpers::push_sec_status_tx(
        &ctx,
        crim,
        crate::services::combat_crimewatch::SecStatusTransaction {
            timestamp_unix: ctx.now_unix(),
            old_sec: -0.5,
            new_sec: -1.0,
            delta: -0.5,
            reason: "recent".into(),
            solar_system_id: sys_id,
            event_type_id: 0,
            other_owner_id: None,
            other_type_id: None,
        },
    );
    let mut dir2 = CrimeWatchDirector::new();
    dir2.states.insert(
        crim,
        CharacterCrimeWatchState {
            character_id: crim,
            criminal_flag_until_unix: ctx.now_unix() + 900,
            pending_concord_arrival: Some((sys_id, ctx.now_unix(), ship_id_2, 0)),
            ..Default::default()
        },
    );
    let rep2 = dir2.step_concord(&ctx, ctx.now_unix(), 11).await;
    assert_eq!(rep2.len(), 1);
    assert_eq!(rep2[0].kill_right_id, 0);

    // 3. Kill right expiry present only in snap.combat_crimewatch_state (not in runtime map) is reused
    let ship_id_3 = 100_210_003;
    spawn_ship(&ctx, sys_id, ship_id_3, crim, 587, DVec3::new(1500.0, 0.0, 0.0));
    let db_kr_id = 88_991;
    let now3 = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.kill_rights.clear();
        snap.kill_rights.insert(
            db_kr_id,
            eve_db::KillRightRecord {
                kill_right_id: db_kr_id,
                owner_id: victim,
                target_id: crim,
                activation_fee: eve_db::IskCents(0),
                is_active_suspect: false,
            },
        );
        snap.combat_crimewatch_state
            .kill_right_expires_unix
            .clear();
        snap.combat_crimewatch_state
            .kill_right_expires_unix
            .insert(db_kr_id, now3 + 86_400);
    });
    let mut dir3 = CrimeWatchDirector::new();
    dir3.states.insert(
        crim,
        CharacterCrimeWatchState {
            character_id: crim,
            criminal_flag_until_unix: now3 + 900,
            pending_concord_arrival: Some((sys_id, now3, ship_id_3, victim)),
            ..Default::default()
        },
    );
    let rep3 = dir3.step_concord(&ctx, now3, 12).await;
    assert_eq!(rep3.len(), 1);
    assert_eq!(rep3[0].kill_right_id, db_kr_id);
}

#[test]
fn crimewatch_lock_guards_try_with_mut_and_director_edge_branches() {
    // 1. Exact sec-status loss boundaries at current_sec == 10.0 and standing_factor == 0.0
    assert_eq!(compute_sec_status_loss(10.0, 10.0, false, 1.0), 0.0);
    assert_eq!(compute_sec_status_loss(0.0, -100.0, true, 1.0), 0.0);
    assert!(compute_sec_status_loss(0.0, -99.0, true, 1.0) > 0.0);

    // 2. AggressionManager overwrite and exact expiry boundary
    let mut mgr = AggressionManager::new();
    let r1 = mgr.record_aggression(10, 20, 30_000_142, false, false, 1_000);
    assert_eq!(r1.expires_unix, 1_900);
    assert!(mgr.is_aggressor_against(10, 20, 1_899));
    assert!(!mgr.is_aggressor_against(10, 20, 1_900));
    let r2 = mgr.record_aggression(10, 20, 30_000_142, true, true, 1_500);
    assert_eq!(r2.expires_unix, 2_400);
    assert!(r2.is_legal);
    assert!(r2.is_pod);

    // 3. Legal engagement & Stage-5 high-sec pod attack
    let mut dir = CrimeWatchDirector::new();
    let now = 50_000;
    let legal = dir.handle_combat_aggression(10, 20, 1001, 30_000_142, 1.0, true, now);
    assert_eq!(legal, AggressionEvaluation::LegalEngagement);
    assert_eq!(dir.states[&10].weapon_timer_until_unix, now + 60);
    assert_eq!(dir.states[&10].pvp_timer_until_unix, now + 900);
    assert_eq!(dir.states[&10].criminal_flag_until_unix, 0);
    assert_eq!(dir.states[&10].suspect_flag_until_unix, 0);
    assert!(dir.get_aggression(10, 20, now).is_some());

    dir.system_corruption_stages.insert(30_000_142, 5);
    let pod_at_stg5 =
        dir.handle_combat_aggression_with_pod(11, 20, 1002, 30_000_142, 0.9, false, true, now);
    assert_eq!(
        pod_at_stg5,
        AggressionEvaluation::CriminalFlagTriggered {
            concord_delay_sec: 6.0,
            arrival_unix: now + 6,
        }
    );
    assert!(dir.states[&11].pending_concord_arrival.is_some());

    // 4. CrimeWatchLock::read(), write() (no-op drop + mutated drop), try_with_mut_crimewatch (Ok + Err)
    let ctx = test_ctx();
    let lock = CrimeWatchLock::new(Arc::clone(&ctx.db));
    {
        let rg = lock.read().unwrap();
        assert!(rg.states.is_empty());
    }
    {
        let wg_noop = lock.write().unwrap();
        assert!(wg_noop.states.is_empty());
    }
    let commits_before = ctx.db.tx_commit_count();
    {
        let mut wg = lock.write().unwrap();
        wg.trigger_suspect_flag(90_000_001, now);
        wg.pending_concord_despawns.push((30_000_142, 999, now + 10));
    }
    assert!(ctx.db.tx_commit_count() > commits_before);
    assert!(lock.with_crimewatch(|d| d.is_suspect(90_000_001, now + 10)));
    assert_eq!(lock.with_crimewatch(|d| d.pending_concord_despawns.len()), 1);

    // Write guard drop when only aggression_mgr.records changes vs when system_corruption_stages changes
    {
        let mut wg_agg = lock.write().unwrap();
        wg_agg.aggression_mgr.record_aggression(90_000_001, 90_000_002, 30_000_142, false, false, now);
    }
    assert!(ctx.db.with_snapshot(|s| !s.crimewatch_aggressions.is_empty()));
    {
        let mut wg_stg = lock.write().unwrap();
        wg_stg.system_corruption_stages.insert(30_000_142, 2);
    }
    assert_eq!(
        ctx.db.with_snapshot(|s| s.system_states.get(&30_000_142).map(|st| st.insurgency_corruption_stage)),
        Some(2)
    );

    // with_mut_crimewatch with stages_changed == false vs true
    lock.with_mut_crimewatch(|d| {
        d.trigger_weapon_timer(90_000_001, now);
    });
    assert!(ctx.db.with_snapshot(|s| s.crimewatch_states.contains_key(&90_000_001)));
    lock.with_mut_crimewatch(|d| {
        d.system_corruption_stages.insert(30_000_142, 4);
    });
    assert_eq!(
        ctx.db.with_snapshot(|s| s.system_states.get(&30_000_142).map(|st| st.insurgency_corruption_stage)),
        Some(4)
    );

    // try_with_mut_crimewatch with stages_changed == false vs true
    let ok_no_stg: Result<(), String> = lock.try_with_mut_crimewatch(|d| {
        d.trigger_weapon_timer(90_000_002, now - 10);
        Ok(())
    });
    assert!(ok_no_stg.is_ok());

    let ok_res: Result<i32, String> = lock.try_with_mut_crimewatch(|d| {
        d.trigger_weapon_timer(90_000_002, now);
        d.system_corruption_stages.insert(30_000_142, 3);
        Ok(42)
    });
    assert_eq!(ok_res.unwrap(), 42);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.system_states.get(&30_000_142).map(|st| st.insurgency_corruption_stage)),
        Some(3)
    );
    assert_eq!(
        lock.with_crimewatch(|d| d.states[&90_000_002].weapon_timer_until_unix),
        now + 60
    );
    // CrimeWatchLock::state_of(char_id) found vs missing char_id without full-map clone
    assert!(lock.state_of(999_888_777).is_none());
    let st_found = lock.state_of(90_000_002).expect("state_of found");
    assert_eq!(st_found.character_id, 90_000_002);
    assert_eq!(st_found.weapon_timer_until_unix, now + 60);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.system_states[&30_000_142].insurgency_corruption_stage),
        3
    );

    let err_res: Result<(), String> = lock.try_with_mut_crimewatch(|_| Err("boom".to_string()));
    assert_eq!(err_res.unwrap_err(), "boom");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_concord_validation_despawns_kill_rights_and_tick_concord_responses() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let now = ctx.now_unix();
    let crim = 90_000_001;
    let victim = 90_000_002;

    // 1. Validation skip cases in step_concord:
    // (a) unknown char, (b) docked char, (c) wrong active_ship_id, (d) capsule, (e) missing ballpark ball, (f) expired criminal flag
    let ship_docked = 100_120_001;
    let ship_capsule = 100_120_002;
    let ship_no_ball = 100_120_003;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_capsule,
            InventoryItemRecord {
                item_id: ship_capsule,
                type_id: 670,
                owner_id: crim,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship_no_ball,
            InventoryItemRecord {
                item_id: ship_no_ball,
                type_id: 587,
                owner_id: crim,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut cw = CrimeWatchDirector::new();
    // (a) unknown character
    cw.states.insert(
        888_888_001,
        CharacterCrimeWatchState {
            character_id: 888_888_001,
            criminal_flag_until_unix: now + 900,
            pending_concord_arrival: Some((sys_id, now, 111, victim)),
            ..Default::default()
        },
    );
    // (b) expired criminal flag
    cw.states.insert(
        888_888_002,
        CharacterCrimeWatchState {
            character_id: 888_888_002,
            criminal_flag_until_unix: now,
            pending_concord_arrival: Some((sys_id, now, 112, victim)),
            ..Default::default()
        },
    );
    assert!(cw.step_concord(&ctx, now, 1).await.is_empty());
    assert_eq!(cw.states[&888_888_002].criminal_flag_until_unix, 0);
    assert!(cw.states[&888_888_002].pending_concord_arrival.is_none());

    // (c) docked character
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&crim) {
            ch.station_id = Some(60_003_760);
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_docked;
        }
    });
    cw.states.insert(
        crim,
        CharacterCrimeWatchState {
            character_id: crim,
            criminal_flag_until_unix: now + 900,
            pending_concord_arrival: Some((sys_id, now, ship_docked, victim)),
            ..Default::default()
        },
    );
    assert!(cw.step_concord(&ctx, now, 1).await.is_empty());

    // (d) capsule in space -> skipped
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&crim) {
            ch.station_id = None;
            ch.active_ship_id = ship_capsule;
        }
    });
    cw.states.get_mut(&crim).unwrap().pending_concord_arrival =
        Some((sys_id, now, ship_capsule, victim));
    assert!(cw.step_concord(&ctx, now, 1).await.is_empty());

    // (e) non-capsule ship in DB but NOT in ballpark -> skipped
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&crim) {
            ch.active_ship_id = ship_no_ball;
        }
    });
    cw.states.get_mut(&crim).unwrap().pending_concord_arrival =
        Some((sys_id, now, ship_no_ball, victim));
    assert!(cw.step_concord(&ctx, now, 1).await.is_empty());

    // 2. Full CONCORD execution with target locks, new KillRight creation, sec loss, and pending_concord_despawns
    let live_ship = 100_120_010;
    spawn_ship(&ctx, sys_id, live_ship, crim, 587, DVec3::new(1_000.0, 0.0, 0.0));
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .add_target_lock(
            live_ship,
            eve_destiny::TargetLock {
                target_id: 99_999,
                lock_time_ms: 1000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            },
        )
        .await
        .unwrap();

    // Non-due despawn stays in queue
    let dummy_concord_ball = 100_120_099;
    sys_handle
        .spawn_ball(Ball {
            id: dummy_concord_ball,
            type_id: 11957,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 1_200.0,
            inertia: 0.1,
            mass: 10_000_000.0,
            radius: 120.0,
            speed_fraction: 1.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
    cw.pending_concord_despawns
        .push((sys_id, dummy_concord_ball, now + 50));
    cw.states.get_mut(&crim).unwrap().pending_concord_arrival =
        Some((sys_id, now, live_ship, victim));

    let execs = cw.step_concord(&ctx, now, 17).await;
    assert_eq!(execs.len(), 1);
    let rep = &execs[0];
    assert_eq!(rep.locks_cleared, 1);
    assert!((rep.webbed_speed_fraction - 0.0).abs() < 1e-9);
    assert_eq!(rep.warp_scramble_strength, 100);
    assert!((rep.capacitor_after_neut - 0.0).abs() < 1e-9);
    assert!(rep.ecm_jammed);
    assert!(rep.death_result.is_ok());
    assert!(rep.kill_right_id > 0);
    assert_eq!(cw.pending_concord_despawns.len(), 2);

    // Due despawn removes dummy_concord_ball
    let _ = cw.step_concord(&ctx, now + 50, 17).await;
    assert!(sys_handle.get_ball_snapshot(dummy_concord_ball).await.unwrap().is_none());
    assert_eq!(cw.pending_concord_despawns.len(), 1);

    // 3. tick_concord_responses via ctx.crimewatch (with victim_char_id == 0 -> kill_right_id == 0, and already_logged_sec == true)
    let live_ship2 = 100_120_020;
    spawn_ship(&ctx, sys_id, live_ship2, crim, 587, DVec3::new(2_000.0, 0.0, 0.0));
    let arrival2 = {
        let mut lock_w = ctx.crimewatch.write().unwrap();
        let eval = lock_w.handle_criminal_remote_assistance(crim, victim, live_ship2, sys_id, 1.0, now);
        match eval {
            AggressionEvaluation::CriminalFlagTriggered { arrival_unix, .. } => arrival_unix,
            other => panic!("unexpected {other:?}"),
        }
    };
    tick_concord_responses(&ctx, arrival2).await;
    let reports = ctx.crimewatch.concord_reports();
    let last_rep = reports.last().expect("tick_concord_responses pushed report");
    assert_eq!(last_rep.victim_char_id, 0);
    assert_eq!(last_rep.kill_right_id, 0);
    assert!(last_rep.death_result.is_ok());
    let concord_ball_to_despawn = last_rep.concord_ball_id;
    assert!(sys_handle
        .get_ball_snapshot(concord_ball_to_despawn)
        .await
        .unwrap()
        .is_some());

    // Advance past CONCORD_ON_GRID_DURATION_SECS and tick again -> CONCORD ball despawns
    tick_concord_responses(&ctx, arrival2 + CONCORD_ON_GRID_DURATION_SECS).await;
    assert!(sys_handle
        .get_ball_snapshot(concord_ball_to_despawn)
        .await
        .unwrap()
        .is_none());

    // 4. Duplicate npc_ball_id & unknown killer_char_id in credit_specialized_npc_bounty_and_sec_status
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 910_001, 90_000_002, 100_000.0);
    let pending_before = ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state.pending_bounty_ticks[&(sys_id, 90_000_002)]
    });
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 910_001, 90_000_002, 100_000.0);
    let pending_after = ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state.pending_bounty_ticks[&(sys_id, 90_000_002)]
    });
    assert!((pending_after - pending_before).abs() < 1e-6);

    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, 910_002, 777_666_555, 50_000.0);
    let unknown_pending = ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .pending_bounty_ticks
            .get(&(sys_id, 777_666_555))
            .copied()
    });
    assert_eq!(unknown_pending, Some(50_000.0));
}

#[test]
fn crimewatch_lock_ranks_and_unmutated_drop_fast_path() {
    let ctx = test_ctx();
    let now = ctx.now_unix();
    let lock = CrimeWatchLock::new(Arc::clone(&ctx.db));

    // Read-only use of a write guard leaves `mutated == false` and skips DB snapshot reads/compares on Drop.
    {
        let wg_readonly = lock.write().unwrap();
        assert!(wg_readonly.states.is_empty());
        // Acquire a RANK_LEAF lock (30 < 60 is valid), then drop `wg_readonly` first.
        // Without `!self.mutated`, Drop would acquire RANK_WORLD_INNER (40) under RANK_LEAF (60) and panic.
        let _leaf = ctx.pending_notifications.read().unwrap();
        drop(wg_readonly);
    }
    assert!(eve_db::lock_rank::held_lock_ranks().is_empty());

    // Mutating through DerefMut sets `mutated = true` and still persists cleanly on Drop.
    let commits_before_mut = ctx.db.tx_commit_count();
    {
        let mut wg_mut = lock.write().unwrap();
        wg_mut.trigger_suspect_flag(90_000_001, now);
    }
    assert!(ctx.db.tx_commit_count() > commits_before_mut);

    // Holding RANK_CRIMEWATCH (30) permits reading RANK_LEAF (60) clock, whereas the inverse panics.
    let ts_inside = lock.with_crimewatch(|_| ctx.now_unix());
    assert!(ts_inside >= now);
    if cfg!(any(debug_assertions, feature = "lock-rank")) {
        let _leaf = ctx.pending_notifications.read().unwrap();
        let inv = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = lock.read();
        }));
        assert!(inv.is_err(), "acquiring CrimeWatchLock under RANK_LEAF must panic");
    }
    assert!(eve_db::lock_rank::held_lock_ranks().is_empty());
}

#[test]
fn crimewatch_mut_helpers_preserve_cow_arcs_and_roll_back_pending_despawns_on_err() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let target_id = 90_000_002_i64;
    let sys_id = 30_000_142_u32;

    ctx.crimewatch.with_mut_crimewatch(|dir| {
        dir.trigger_suspect_flag(char_id, 1_000);
        dir.pending_concord_despawns.push((sys_id, 777_001, 1_120));
    });

    let (states_before, aggs_before) = ctx.db.with_snapshot(|s| {
        (s.crimewatch_states.clone(), s.crimewatch_aggressions.clone())
    });
    let commits_before = ctx.db.tx_commit_count();

    // No-op mutation leaves CowCells Arc::ptr_eq intact and avoids committing a transaction.
    ctx.crimewatch.with_mut_crimewatch(|dir| {
        assert!(dir.is_suspect(char_id, 1_010));
    });
    assert_eq!(ctx.db.tx_commit_count(), commits_before);
    ctx.db.with_snapshot(|s| {
        assert!(states_before.ptr_eq(&s.crimewatch_states));
        assert!(aggs_before.ptr_eq(&s.crimewatch_aggressions));
    });

    // Mutating only `states` preserves `crimewatch_aggressions` Arc identity.
    ctx.crimewatch.with_mut_crimewatch(|dir| {
        dir.trigger_weapon_timer(char_id, 1_050);
    });
    let states_mid = ctx.db.with_snapshot(|s| {
        assert!(!states_before.ptr_eq(&s.crimewatch_states));
        assert!(aggs_before.ptr_eq(&s.crimewatch_aggressions));
        s.crimewatch_states.clone()
    });
    let commits_mid = ctx.db.tx_commit_count();

    // Returning Err rolls back states, aggressions, and pending_concord_despawns.
    let err: Result<(), String> = ctx.crimewatch.try_with_mut_crimewatch(|dir| {
        dir.states.clear();
        dir.aggression_mgr
            .record_aggression(char_id, target_id, sys_id, false, false, 1_060);
        dir.pending_concord_despawns.push((sys_id, 888_002, 2_000));
        Err("abort crimewatch tx".to_string())
    });
    assert!(err.is_err());
    assert_eq!(ctx.db.tx_commit_count(), commits_mid);
    ctx.db.with_snapshot(|s| {
        assert!(states_mid.ptr_eq(&s.crimewatch_states));
        assert!(aggs_before.ptr_eq(&s.crimewatch_aggressions));
    });
    ctx.crimewatch.with_crimewatch(|dir| {
        assert!(dir.is_suspect(char_id, 1_060));
        assert_eq!(dir.states[&char_id].weapon_timer_until_unix, 1_110);
        assert!(dir.get_aggression(char_id, target_id, 1_060).is_none());
        assert_eq!(dir.pending_concord_despawns, vec![(sys_id, 777_001, 1_120)]);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concord_does_not_apply_sec_status_loss_twice_within_30_seconds() {
    let ctx = test_ctx();
    let t0 = 1_750_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(t0)));
    let sys_id = 30_000_142;
    let crim = 90_000_001;
    let victim = 90_000_002;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&crim) {
            ch.security_status = 2.0;
        }
        if let Some(vch) = snap.characters.get_mut(&victim) {
            vch.security_status = 0.0;
        }
    });

    let ship_1 = 100_230_001;
    spawn_ship(&ctx, sys_id, ship_1, crim, 587, DVec3::new(900.0, 0.0, 0.0));
    let mut dir = CrimeWatchDirector::new();
    dir.states.insert(
        crim,
        CharacterCrimeWatchState {
            character_id: crim,
            criminal_flag_until_unix: t0 + 900,
            pending_concord_arrival: Some((sys_id, t0, ship_1, victim)),
            ..Default::default()
        },
    );
    let rep1 = dir.step_concord(&ctx, t0, 1).await;
    assert_eq!(rep1.len(), 1);
    let sec_after_1 = ctx.db.with_snapshot(|s| s.characters[&crim].security_status);
    assert!(
        sec_after_1 < 2.0,
        "first CONCORD execution must apply illegal PvP security status loss"
    );
    let txs1 = crate::combat::crimewatch_tail_test_helpers::sec_status_txs(&ctx, crim);
    assert_eq!(txs1.len(), 1);
    assert!(txs1[0].delta < 0.0);
    assert_eq!(txs1[0].solar_system_id, sys_id);

    // Second CONCORD execution within 30s (at +20s) must NOT apply a second sec-status penalty.
    ctx.clock().advance_secs(20);
    let t1 = t0 + 20;
    let ship_2 = 100_230_002;
    spawn_ship(&ctx, sys_id, ship_2, crim, 587, DVec3::new(1_000.0, 0.0, 0.0));
    dir.states.insert(
        crim,
        CharacterCrimeWatchState {
            character_id: crim,
            criminal_flag_until_unix: t1 + 900,
            pending_concord_arrival: Some((sys_id, t1, ship_2, victim)),
            ..Default::default()
        },
    );
    let rep2 = dir.step_concord(&ctx, t1, 2).await;
    assert_eq!(rep2.len(), 1);
    let sec_after_2 = ctx.db.with_snapshot(|s| s.characters[&crim].security_status);
    assert!(
        (sec_after_2 - sec_after_1).abs() < 1e-12,
        "CONCORD must not apply sec-status loss twice within 30s (before={sec_after_1}, after={sec_after_2})"
    );
    assert_eq!(
        crate::combat::crimewatch_tail_test_helpers::sec_status_txs(&ctx, crim).len(),
        1
    );

    // Once > 30s have elapsed (at +31s), a new CONCORD execution applies sec-status loss again.
    ctx.clock().advance_secs(11);
    let t2 = t0 + 31;
    let ship_3 = 100_230_003;
    spawn_ship(&ctx, sys_id, ship_3, crim, 587, DVec3::new(1_100.0, 0.0, 0.0));
    dir.states.insert(
        crim,
        CharacterCrimeWatchState {
            character_id: crim,
            criminal_flag_until_unix: t2 + 900,
            pending_concord_arrival: Some((sys_id, t2, ship_3, victim)),
            ..Default::default()
        },
    );
    let rep3 = dir.step_concord(&ctx, t2, 3).await;
    assert_eq!(rep3.len(), 1);
    let sec_after_3 = ctx.db.with_snapshot(|s| s.characters[&crim].security_status);
    assert!(
        sec_after_3 < sec_after_1,
        "CONCORD after >30s window must apply sec-status loss again"
    );
    assert_eq!(
        crate::combat::crimewatch_tail_test_helpers::sec_status_txs(&ctx, crim).len(),
        2
    );
}

#[test]
fn credit_specialized_npc_bounty_bounds_credited_balls_and_corruption_initializes_dbs_135() {
    use crate::services::combat_crimewatch::combat_npc_encounters::{
        BOUNTY_CREDITED_BALLS_TRIM_TARGET, MAX_BOUNTY_CREDITED_BALLS,
    };

    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let low_fresh_ball = 420_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let set = &mut snap.combat_crimewatch_state.as_inner_mut().bounty_credited_balls;
        set.clear();
        for i in 0..MAX_BOUNTY_CREDITED_BALLS as i64 {
            set.insert(20_000_000 + i);
        }
        snap.system_states.remove(&sys_id);

        let mut orig_stages = HashMap::new();
        orig_stages.insert(sys_id, 0);
        let mut new_stages = HashMap::new();
        new_stages.insert(sys_id, 3);
        persist_corruption_stage_diffs(snap, &orig_stages, &new_stages);
    });

    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, low_fresh_ball, char_id, 75_000.0);
    credit_specialized_npc_bounty_and_sec_status(&ctx, sys_id, low_fresh_ball, char_id, 75_000.0);

    ctx.db.with_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        assert_eq!(cw.bounty_credited_balls.len(), BOUNTY_CREDITED_BALLS_TRIM_TARGET);
        assert!(cw.bounty_credited_balls.contains(&low_fresh_ball));
        assert!(!cw.bounty_credited_balls.contains(&20_000_000));
        assert_eq!(
            cw.pending_bounty_ticks.get(&(sys_id, char_id)).copied(),
            Some(75_000.0)
        );
        let st = snap
            .system_states
            .get(&sys_id)
            .expect("corruption stage diff creates system_states entry");
        assert_eq!(st.solar_system_id, sys_id);
        assert_eq!(st.insurgency_corruption_stage, 3);
        assert!((st.dbs_multiplier - 1.35).abs() < 1e-9);
    });
}
const JITA_SYSTEM_ID: u32 = 30_000_142;

fn g3s2b_sample_soak(sys_id: u32, char_id: i64, ship_id: i64) -> crate::system_actor::actor_state_types::GmLogiSoakState {
    crate::system_actor::actor_state_types::GmLogiSoakState {
        soak_id: 0,
        solar_system_id: sys_id,
        target_char_id: char_id,
        target_ship_id: ship_id,
        npc_type_id: 29_768,
        npc_ids: vec![901_001],
        seed: 7,
        cycle_count: 1,
        cycle_interval_ticks: 2,
        last_cycle_tick: 10,
        started_unix: 1_000,
        last_cycle_unix: 1_010,
        total_shield_repaired: 120.0,
        total_armor_repaired: 80.0,
    }
}

fn g3s2b_sample_deadwarp(sys_id: u32, char_id: i64, ship_id: i64) -> crate::system_actor::actor_state_types::GmDeadwarpState {
    crate::system_actor::actor_state_types::GmDeadwarpState {
        deadwarp_id: 0,
        char_id,
        solar_system_id: sys_id,
        ship_id,
        origin_pos: [0.0, 0.0, 0.0],
        anchor_pos: [300_000_000.0, 0.0, 0.0],
        warp_speed_au_s: 3.0,
        phase: crate::system_actor::actor_state_types::DeadwarpPhase::Outbound,
        started_unix: 1_000,
        reached_anchor_unix: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_view_reflects_every_sentry_soak_and_deadwarp_write_before_return() {
    use crate::system_actor::{LogiSoakCycleActorInput, StepDeadwarpsActorInput, SystemActorState};
    use crate::services::npc_runtime_test_helpers::{
        mutate_sentry_gun_aggression, seed_gm_deadwarp, seed_gm_logi_soak,
    };
    use crate::system_actor::actor_state_types::DeadwarpPhase;

    // 0. Per-actor ID allocators start at 1 and skip 0 on u64::MAX wrap.
    let mut alloc_st = SystemActorState::default();
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), 1);
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), 2);
    alloc_st.next_gm_logi_soak_id = u64::MAX;
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), u64::MAX);
    assert_eq!(alloc_st.allocate_gm_logi_soak_id(), 1);
    assert_eq!(alloc_st.allocate_gm_deadwarp_id(), 1);
    alloc_st.next_gm_deadwarp_id = u64::MAX;
    assert_eq!(alloc_st.allocate_gm_deadwarp_id(), u64::MAX);
    assert_eq!(alloc_st.allocate_gm_deadwarp_id(), 1);

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let sys_id = JITA_SYSTEM_ID;
    let h = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_view")
        .await
        .expect("wake sys_id");

    // 1. Sentry gun aggression ops + TestAccessOp mutate immediately reflect in h.view().
    let origin = glam::DVec3::new(10.0, 20.0, 30.0);
    h.spawn_ball_with_combat_sync(
        eve_destiny::Ball {
            id: 1001,
            type_id: 587,
            position: origin,
            velocity: glam::DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        },
        eve_destiny::CombatState::new(),
    )
    .expect("spawn sentry offender ship ball");
    let (post_active, applied) = h
        .apply_sentry_gun_aggression_step(
            sys_id,
            90_000_001,
            1001,
            origin,
            500_000.0,
            true,
            eve_destiny::DamageVector::new(25.0, 25.0, 25.0, 25.0),
        )
        .await
        .expect("apply_sentry_gun_aggression_step on live actor");
    assert!(post_active);
    assert!(applied > 0.0);
    let view_s1 = h.view();
    let s1 = view_s1
        .sentry_gun_aggression
        .get(&1001)
        .expect("sentry entry in view immediately after apply_sentry_gun_aggression_step");
    assert!(s1.active_on_grid);
    assert!((s1.total_sentry_damage_dealt - applied).abs() < 1e-9);
    assert_eq!(s1.sentry_origin, origin);

    assert!(h.deactivate_sentry_gun_aggression_sync(Some(vec![1001])));
    assert!(!h.view().sentry_gun_aggression[&1001].active_on_grid);

    assert!(mutate_sentry_gun_aggression(&ctx, sys_id, 1001, |s| {
        s.active_on_grid = true;
    }));
    assert!(h.view().sentry_gun_aggression[&1001].active_on_grid);

    assert!(h.deactivate_sentry_gun_aggression_sync(None));
    assert!(!h.view().sentry_gun_aggression[&1001].active_on_grid);

    // 2. GM logi soak ops + atomic StepLogiSoakCycle + TestAccessOp seed immediately reflect in h.view().
    let soak1 = g3s2b_sample_soak(sys_id, 90_000_001, 1001);
    let soak_id = h
        .set_gm_logi_soak(soak1.clone())
        .await
        .expect("set_gm_logi_soak returns assigned soak_id");
    assert_eq!(soak_id, 1);
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.soak_id),
        Some(soak_id)
    );

    assert!(!h.update_gm_logi_soak_npc_ids_sync(soak_id + 99, vec![9999]));
    assert!(h.update_gm_logi_soak_npc_ids_sync(soak_id, vec![9001, 9002]));
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| &s.npc_ids),
        Some(&vec![9001, 9002])
    );

    // Mismatched expected_soak_id must return Ok(None) without mutating soak state.
    assert_eq!(
        h.step_logi_soak_cycle_sync(LogiSoakCycleActorInput {
            expected_soak_id: soak_id + 99,
            eligible_npcs: vec![9001],
            live_ids: vec![9001],
            target_ship_id: 1001,
            orbit_range_m: 12_000.0,
            shield_total: 100.0,
            armor_total: 100.0,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 12,
            cycle_unix: 1_020,
        })
        .expect("mismatched soak step reply"),
        None
    );
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.cycle_count),
        Some(1)
    );

    assert!(h
        .step_logi_soak_cycle_sync(LogiSoakCycleActorInput {
            expected_soak_id: soak_id,
            eligible_npcs: vec![9001],
            live_ids: vec![9001, 9002],
            target_ship_id: 1001,
            orbit_range_m: 12_000.0,
            shield_total: 100.0,
            armor_total: 100.0,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 12,
            cycle_unix: 1_020,
        })
        .expect("matching soak step reply")
        .is_some());
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.cycle_count),
        Some(2)
    );

    assert!(h.take_gm_logi_soak(Some(soak_id + 99)).await.is_none());
    assert!(h.view().gm_logi_soak.is_some());
    assert_eq!(
        h.take_gm_logi_soak(Some(soak_id)).await.map(|s| s.soak_id),
        Some(soak_id)
    );
    assert!(h.view().gm_logi_soak.is_none());

    seed_gm_logi_soak(&ctx, sys_id, soak1.clone());
    assert_eq!(
        h.view().gm_logi_soak.as_ref().as_ref().map(|s| s.soak_id),
        Some(2)
    );
    assert_eq!(h.take_gm_logi_soak_sync(None).map(|s| s.soak_id), Some(2));
    assert!(h.view().gm_logi_soak.is_none());

    // 3. GM deadwarp ops + atomic StepDeadwarps + TestAccessOp seed immediately reflect in h.view().
    let dw_ship_id = 2001_i64;
    let dw_ball = eve_destiny::Ball {
        id: dw_ship_id,
        type_id: 587,
        position: glam::DVec3::new(300_000_000.0, 0.0, 0.0),
        velocity: glam::DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    h.spawn_ball_sync(dw_ball).expect("spawn deadwarp ship ball");

    let dw1 = g3s2b_sample_deadwarp(sys_id, 90_000_001, dw_ship_id);
    let dw_id = h
        .insert_gm_deadwarp(dw_ship_id, dw1.clone())
        .await
        .expect("insert_gm_deadwarp returns assigned deadwarp_id");
    assert_eq!(dw_id, 1);
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.deadwarp_id),
        Some(dw_id)
    );

    // Mismatched deadwarp_id must not mutate entry.
    let stale_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: vec![(dw_ship_id, dw_id + 99, 1234)],
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        })
        .expect("stale step_deadwarps_sync");
    assert!(!stale_out.applied);
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.phase),
        Some(DeadwarpPhase::Outbound)
    );

    let delay_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: vec![(dw_ship_id, dw_id, 1234)],
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        })
        .expect("delay step_deadwarps_sync");
    assert!(delay_out.applied);
    let dw_delay = h
        .view()
        .gm_deadwarps
        .get(&dw_ship_id)
        .cloned()
        .expect("deadwarp after delay");
    assert_eq!(dw_delay.phase, DeadwarpPhase::AtAnchorDelay);
    assert_eq!(dw_delay.reached_anchor_unix, Some(1234));

    let ret_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: Vec::new(),
            launch_returns: vec![(
                dw_ship_id,
                dw_id,
                90_000_001,
                glam::DVec3::new(300_000_000.0, 0.0, 0.0),
                glam::DVec3::ZERO,
                3.0,
            )],
            to_remove: Vec::new(),
        })
        .expect("launch_returns step_deadwarps_sync");
    assert_eq!(ret_out.returned_ok, vec![dw_ship_id]);
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.phase),
        Some(DeadwarpPhase::Returning)
    );

    let rem_out = h
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: Vec::new(),
            launch_returns: Vec::new(),
            to_remove: vec![(dw_ship_id, dw_id, DeadwarpPhase::Returning, Some([0.0; 3]))],
        })
        .expect("remove step_deadwarps_sync");
    assert_eq!(rem_out.committed_arrivals.len(), 1);
    assert!(!h.view().gm_deadwarps.contains_key(&dw_ship_id));

    seed_gm_deadwarp(&ctx, dw_ship_id, dw1.clone());
    assert_eq!(
        h.view().gm_deadwarps.get(&dw_ship_id).map(|d| d.deadwarp_id),
        Some(2)
    );
    assert_eq!(
        h.remove_gm_deadwarp(dw_ship_id, None).await.map(|d| d.deadwarp_id),
        Some(2)
    );
    assert!(h.view().gm_deadwarps.is_empty());

    drop(h);
    assert!(ctx.systems.stop_system(sys_id).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_stopped_actor_and_cold_system_return_none_or_false_without_spawning() {
    use crate::system_actor::{LogiSoakCycleActorInput, StepDeadwarpsActorInput, SystemLifecycleState};
    use crate::services::npc_runtime_test_helpers::{
        get_gm_deadwarp, get_gm_logi_soak, get_sentry_gun_aggression, mutate_sentry_gun_aggression,
        sentry_gun_aggression_count,
    };

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let stopped_sys = JITA_SYSTEM_ID;
    let cold_sys: u32 = 30_000_144;
    let h = ctx
        .systems
        .wake_for_gm_command_async(stopped_sys, "test_g3s2b_stopped")
        .await
        .expect("wake stopped_sys");
    let stopped_handle = h.clone();
    drop(h);
    assert!(ctx.systems.stop_system(stopped_sys).await);
    assert_eq!(ctx.systems.system_lifecycle_state(stopped_sys), SystemLifecycleState::Cold);
    assert_eq!(ctx.systems.system_lifecycle_state(cold_sys), SystemLifecycleState::Cold);

    let soak = g3s2b_sample_soak(stopped_sys, 90_000_001, 1001);
    let dw = g3s2b_sample_deadwarp(stopped_sys, 90_000_001, 2001);

    // Every mutating / taking actor op on a stopped SystemHandle returns None / false / Err promptly.
    assert!(stopped_handle
        .apply_sentry_gun_aggression_step(
            stopped_sys,
            90_000_001,
            1001,
            glam::DVec3::ZERO,
            500_000.0,
            true,
            eve_destiny::DamageVector::new(10.0, 0.0, 0.0, 0.0),
        )
        .await
        .is_none());
    assert!(!stopped_handle.deactivate_sentry_gun_aggression_sync(None));
    assert!(stopped_handle.set_gm_logi_soak(soak).await.is_none());
    assert!(stopped_handle.take_gm_logi_soak(None).await.is_none());
    assert!(stopped_handle.take_gm_logi_soak_sync(None).is_none());
    assert!(!stopped_handle.update_gm_logi_soak_npc_ids_sync(1, vec![9001]));
    assert!(stopped_handle
        .step_logi_soak_cycle_sync(LogiSoakCycleActorInput {
            expected_soak_id: 1,
            eligible_npcs: vec![9001],
            live_ids: vec![9001],
            target_ship_id: 1001,
            orbit_range_m: 12_000.0,
            shield_total: 100.0,
            armor_total: 100.0,
            mod_type_ids: [3_596, 11_357],
            fx_duration_ms: 2_000.0,
            fx_parity: 0,
            wire_dbuffs: vec![],
            cycle_tick: 1,
            cycle_unix: 1,
        })
        .is_err());
    assert!(stopped_handle.insert_gm_deadwarp(2001, dw).await.is_none());
    assert!(stopped_handle.remove_gm_deadwarp(2001, Some(90_000_001)).await.is_none());
    assert!(stopped_handle
        .step_deadwarps_sync(StepDeadwarpsActorInput {
            to_delay: vec![(2001, 1, 10)],
            launch_returns: Vec::new(),
            to_remove: Vec::new(),
        })
        .is_err());

    // Every service / registry / test-helper path on cold systems returns promptly without spawning.
    for &sys in &[stopped_sys, cold_sys] {
        assert_eq!(
            crate::services::combat_crimewatch::crimewatch_timers::step_sentry_gun_grid_aggression(
                &ctx,
                sys,
                90_000_001,
                1001,
                glam::DVec3::ZERO,
                true,
            )
            .await,
            (false, 0.0)
        );
        crate::services::security_mgr::sync_corruption_security_status_change(&ctx, sys, 4, 5);
        assert!(get_sentry_gun_aggression(&ctx, sys, 1001).is_none());
        assert!(!mutate_sentry_gun_aggression(&ctx, sys, 1001, |_| {}));
        assert!(get_gm_logi_soak(&ctx, sys).is_none());
        assert_eq!(ctx.systems.system_lifecycle_state(sys), SystemLifecycleState::Cold);
        assert!(ctx.systems.get_handle(sys).is_none());
        assert!(!ctx.systems.is_system_loaded(sys));
    }
    assert!(ctx.systems.find_live_gm_deadwarp_for_ship_or_char(2001, 90_000_001).is_none());
    assert!(get_gm_deadwarp(&ctx, 2001).is_none());
    assert_eq!(sentry_gun_aggression_count(&ctx), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn g3s2b_eviction_drops_all_three_and_rewake_starts_empty() {
    use crate::system_actor::SystemLifecycleState;
    use crate::system_actor::npc_tactical_state_types::SentryAggressionState;
    use crate::services::npc_runtime_test_helpers::{
        get_gm_deadwarp, get_gm_logi_soak, get_sentry_gun_aggression, seed_gm_deadwarp,
        seed_gm_logi_soak, seed_sentry_gun_aggression, sentry_gun_aggression_count,
    };

    let ctx = crate::router::ServerContext::with_repository(Arc::new(
        eve_db::WorldRepository::with_demo_seed_in_memory(),
    ));
    let sys_id = JITA_SYSTEM_ID;
    let char_id = 90_000_001_i64;
    let ship_id = 1001_i64;
    let dw_ship_id = 2001_i64;

    let h1 = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_evict")
        .await
        .expect("wake gen 1");
    seed_sentry_gun_aggression(
        &ctx,
        sys_id,
        ship_id,
        SentryAggressionState {
            solar_system_id: sys_id,
            offender_char_id: char_id,
            offender_ship_id: ship_id,
            sentry_origin: glam::DVec3::ZERO,
            active_on_grid: true,
            total_sentry_damage_dealt: 99.0,
        },
    );
    seed_gm_logi_soak(&ctx, sys_id, g3s2b_sample_soak(sys_id, char_id, ship_id));
    seed_gm_deadwarp(&ctx, dw_ship_id, g3s2b_sample_deadwarp(sys_id, char_id, dw_ship_id));

    let v1 = h1.view();
    assert_eq!(v1.sentry_gun_aggression.len(), 1);
    assert!(v1.gm_logi_soak.is_some());
    assert_eq!(v1.gm_deadwarps.len(), 1);
    assert_eq!(sentry_gun_aggression_count(&ctx), 1);

    drop(h1);
    let evicted = ctx.systems.evict_idle_systems(0).await;
    assert_eq!(evicted, vec![sys_id]);
    assert_eq!(ctx.systems.system_lifecycle_state(sys_id), SystemLifecycleState::Cold);
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert!(get_sentry_gun_aggression(&ctx, sys_id, ship_id).is_none());
    assert!(get_gm_logi_soak(&ctx, sys_id).is_none());
    assert!(get_gm_deadwarp(&ctx, dw_ship_id).is_none());
    assert_eq!(sentry_gun_aggression_count(&ctx), 0);

    let h2 = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_g3s2b_rewake")
        .await
        .expect("wake gen 2");
    let v2 = h2.view();
    assert!(v2.sentry_gun_aggression.is_empty());
    assert!(v2.gm_logi_soak.is_none());
    assert!(v2.gm_deadwarps.is_empty());
    assert!(get_sentry_gun_aggression(&ctx, sys_id, ship_id).is_none());
    assert!(get_gm_logi_soak(&ctx, sys_id).is_none());
    assert!(get_gm_deadwarp(&ctx, dw_ship_id).is_none());
    assert_eq!(sentry_gun_aggression_count(&ctx), 0);

    drop(h2);
    assert!(ctx.systems.stop_system(sys_id).await);
}
