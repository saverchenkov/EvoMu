//! Unit tests for Sansha Incursion sites, payout scaling, multi-wave destruction,
//! Mothership finale, and RPC handlers (`pve_incursion_sites`).

use super::*;
use crate::router::ServerContext;
use crate::services::pve_incursion_lifecycle::eligible_incursion_constellations;
use crate::services::pve_special_sites::with_pve_special_reg;
use eve_db::clock::VirtualServerClock;
use eve_db::{CharacterRecord, IskCents, NeuralAttributes, WorldRepository};
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "pve_incursion_rpc_handlers_tests.rs"]
mod pve_incursion_rpc_handlers_tests;

pub(super) fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed()))
        .clone()
}

pub(super) fn build_test_ctx() -> Arc<ServerContext> {
    let db = Arc::new(WorldRepository::new_empty());
    db.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    Arc::new(ServerContext::with_sde_and_repository(shared_sde(), db))
}

pub(super) fn insert_in_space_pilot(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    fleet_id: Option<i64>,
    pos: DVec3,
    sec_status: f64,
) -> i64 {
    let sys_rec = ctx.sde.solar_systems.get(&sys_id).unwrap();
    let ship_id = 500_000 + char_id;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            CharacterRecord {
                activity_status: None,
                character_id: char_id,
                user_id: char_id as u64,
                name: format!("Pilot-{char_id}"),
                corporation_id: 1_000_006,
                alliance_id: None,
                war_faction_id: None,
                station_id: None,
                structure_id: None,
                solar_system_id: sys_id,
                constellation_id: sys_rec.constellation_id,
                region_id: sys_rec.region_id,
                active_ship_id: ship_id,
                balance: IskCents::from_isk(1_000_000),
                plex_balance: 0,
                loyalty_points: HashMap::new(),
                standings: HashMap::new(),
                security_status: sec_status,
                clone_grade: 2,
                home_station_id: 60_003_760,
                race_id: 1,
                bloodline_id: 1,
                ancestry_id: 11,
                school_id: 17,
                neural: NeuralAttributes::default(),
                skill_points: 10_000_000.0,
                free_skill_points: 0.0,
                last_clone_jump_unix: 0,
                jump_fatigue_minutes: 0.0,
                jump_cooldown_until_unix: 0,
                jump_fatigue_until_unix: 0,
                description: String::new(),
                title: String::new(),
                gender: 0,
                create_date_unix: 1_700_000_000,
                fleet_id,
                autopilot_waypoints: Vec::new(),
                version: 1,
                system_epoch: 1,
            },
        );
        snap.item_positions.insert(ship_id, [pos.x, pos.y, pos.z]);
    });
    ship_id
}

#[test]
fn test_encounter_composition_payout_bands_and_overstack() {
    let ctx = build_test_ctx();

    let (ms_boss, ms_esc) = get_sansha_encounter_composition(100, 5158, "Mothership");
    assert_eq!(ms_boss, 2192);
    assert_eq!(ms_esc.len(), 9);
    assert_eq!(get_sansha_encounter_composition(100, 5175, "Headquarters").0, 2845);
    assert_eq!(get_sansha_encounter_composition(100, 5171, "Headquarters").0, 2935);
    assert_eq!(get_sansha_encounter_composition(100, 5168, "Assault").0, 3492);
    assert_eq!(get_sansha_encounter_composition(100, 5167, "Assault").0, 2933);
    assert_eq!(get_sansha_encounter_composition(100, 5165, "Vanguard").0, 2933);
    assert_eq!(get_sansha_encounter_composition(100, 5166, "Vanguard").0, 3492);
    assert_eq!(get_sansha_encounter_composition(100, 5164, "Staging").0, 3492);

    // High-sec vs Low/Null-sec payout bands
    let lowsec = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.solar_system_id < 30_100_000 && s.security_status < 0.45)
        .unwrap()
        .solar_system_id;
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, 30_000_142, "Staging"),
        (1, 5, 3_500_000, 400)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, 30_000_142, "Vanguard"),
        (5, 10, 10_395_000, 1_400)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, lowsec, "Vanguard"),
        (5, 15, 15_000_000, 2_000)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, 30_000_142, "Assault"),
        (1, 20, 18_200_000, 3_500)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, lowsec, "Assault"),
        (1, 30, 26_000_000, 5_000)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, 30_000_142, "Headquarters"),
        (20, 40, 31_500_000, 7_000)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, lowsec, "Headquarters"),
        (20, 60, 45_000_000, 10_000)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, 30_000_142, "Mothership"),
        (40, 80, 63_000_000, 14_000)
    );
    assert_eq!(
        incursion_site_payout_band(&ctx.sde, lowsec, "Mothership"),
        (40, 120, 90_000_000, 20_000)
    );

    assert_eq!(incursion_overstack_ratio(0), 1.0);
    assert_eq!(incursion_overstack_ratio(1), 0.925);
    assert_eq!(incursion_overstack_ratio(2), 0.845);
    assert_eq!(incursion_overstack_ratio(3), 0.76);
    assert_eq!(incursion_overstack_ratio(4), 0.0);

    // Derive site position in Jita and unknown system fallback
    let p0 = derive_incursion_site_position(&ctx.sde, 30_000_142, 0);
    let p1 = derive_incursion_site_position(&ctx.sde, 30_000_142, 1);
    assert_ne!(p0, p1);
    let fallback = derive_incursion_site_position(&ctx.sde, 99_999_999, 0);
    assert_eq!(fallback, DVec3::new(100_000_000.0, 50_000_000.0, -80_000_000.0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_incursion_site_completion_scaling_and_mothership_finale() {
    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let inc = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        reg.incursions[&cid].clone()
    });
    assert!(get_incursion_effects_for_system(&ctx, inc.staging_solar_system_id).is_some());

    let vg_site = inc.sites.iter().find(|s| s.tier == "Vanguard").unwrap().clone();
    let ms_site = inc
        .sites
        .iter()
        .find(|s| s.tier == "Mothership")
        .unwrap()
        .clone();

    // Mothership is locked while influence > 0.0
    let err = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_001),
        None,
        ms_site.solar_system_id,
        &ms_site.site_id,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "MothershipSiteLocked");

    // Not found error
    let err = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_001),
        None,
        vg_site.solar_system_id,
        "INC-NONE-9999",
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "IncursionSiteNotFound");

    // Vanguard site fails while wave < total_waves
    let err = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_001),
        None,
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "IncursionSiteNpcsRemaining");

    // Advance waves to 3, mark escorts destroyed, test mark_incursion_boss_destroyed
    with_pve_special_reg(&ctx, |reg| {
        reg.incursion_site_waves
            .get_mut(&vg_site.site_id)
            .unwrap()
            .current_wave = 3;
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        for e in &mut s.escort_spawns {
            e.destroyed = true;
        }
    });
    assert!(mark_incursion_boss_destroyed(
        &ctx,
        vg_site.solar_system_id,
        vg_site.boss_npc_ball_id
    ));

    // Set killer_char_id to pilot 1 and test KillerAttributionMismatch when pilot 2 calls
    with_pve_special_reg(&ctx, |reg| {
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        s.killer_char_id = Some(92_000_001);
        s.killer_fleet_id = Some(777);
    });
    let err = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_002),
        Some(888),
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "KillerAttributionMismatch");

    // Insert 5 on-grid fleet pilots + 1 off-grid fleet pilot + 1 non-fleet pilot
    let fleet_id = 777i64;
    for i in 0..5 {
        insert_in_space_pilot(
            &ctx,
            92_000_001 + i,
            vg_site.solar_system_id,
            Some(fleet_id),
            DVec3::from_array(vg_site.position) + DVec3::new(1_000.0 * (i as f64), 0.0, 0.0),
            0.0,
        );
    }
    // Off-grid pilot (> 500km away)
    insert_in_space_pilot(
        &ctx,
        92_000_050,
        vg_site.solar_system_id,
        Some(fleet_id),
        DVec3::from_array(vg_site.position) + DVec3::new(900_000.0, 0.0, 0.0),
        0.0,
    );
    // Non-fleet pilot on-grid
    insert_in_space_pilot(
        &ctx,
        92_000_051,
        vg_site.solar_system_id,
        None,
        DVec3::from_array(vg_site.position),
        0.0,
    );

    let _ = ctx.systems.get_or_spawn(vg_site.solar_system_id);
    let res = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_001),
        Some(fleet_id),
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .unwrap();
    assert_eq!(res.fleet_size, 5);
    assert_eq!(res.fleet_scale_factor, 1.0);
    assert_eq!(res.isk_per_pilot, vg_site.base_isk);
    assert_eq!(res.concord_lp_per_pilot, vg_site.base_concord_lp);
    assert!((res.influence - 0.95).abs() < 1e-6);
    assert!(!res.incursion_ended);

    // Verify off-grid & non-fleet pilots got 0 payout while fleet pilots got full payout
    ctx.db.with_snapshot(|snap| {
        let p1 = &snap.characters[&92_000_001];
        assert_eq!(p1.balance, IskCents::from_isk(1_000_000 + vg_site.base_isk));
        assert_eq!(p1.loyalty_points[&1_000_125], vg_site.base_concord_lp);
        assert_eq!(snap.characters[&92_000_050].balance, IskCents::from_isk(1_000_000));
        assert_eq!(snap.characters[&92_000_051].balance, IskCents::from_isk(1_000_000));
    });

    // Test overstack scaling (+1 pilot above max_optimal_pilots = 11 pilots -> 0.925)
    for i in 5..11 {
        insert_in_space_pilot(
            &ctx,
            92_000_001 + i,
            vg_site.solar_system_id,
            Some(fleet_id),
            DVec3::from_array(vg_site.position),
            0.0,
        );
    }
    with_pve_special_reg(&ctx, |reg| {
        reg.incursion_site_waves
            .get_mut(&vg_site.site_id)
            .unwrap()
            .current_wave = 3;
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        for e in &mut s.escort_spawns {
            e.destroyed = true;
        }
        s.boss_destroyed = true;
    });
    let over_res = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_001),
        Some(fleet_id),
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .unwrap();
    assert_eq!(over_res.fleet_size, 11);
    assert!((over_res.fleet_scale_factor - 0.925).abs() < 1e-6);

    // Drop influence to 0.03 and complete one Vanguard site -> unlocks Mothership!
    with_pve_special_reg(&ctx, |reg| {
        reg.incursions.get_mut(&cid).unwrap().influence = 0.03;
        reg.incursion_site_waves
            .get_mut(&vg_site.site_id)
            .unwrap()
            .current_wave = 3;
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        for e in &mut s.escort_spawns {
            e.destroyed = true;
        }
        s.boss_destroyed = true;
    });
    let unlock_res = process_incursion_site_completion_and_payout(
        &ctx,
        Some(92_000_001),
        Some(fleet_id),
        vg_site.solar_system_id,
        &vg_site.site_id,
        Some(&[92_000_001]),
    )
    .await
    .unwrap();
    assert_eq!(unlock_res.influence, 0.0);
    assert!(unlock_res.mothership_spawned);
    assert_eq!(unlock_res.state, "Mobilizing");
    // Under-sized 1-pilot fleet in Vanguard (min 5) gets 1/5 = 0.2 payout
    assert!((unlock_res.fleet_scale_factor - 0.2).abs() < 1e-6);

    // Now defeat Mothership HQ via on_incursion_boss_destroyed: first clear all escort waves, then boss!
    let early_boss = on_incursion_boss_destroyed(
        &ctx,
        ms_site.solar_system_id,
        ms_site.boss_npc_ball_id,
        Some(92_000_001),
    )
    .await
    .unwrap();
    assert_eq!(early_boss.unwrap_err().code, "IncursionSiteNpcsRemaining");

    let sys_handle = ctx.systems.get_or_spawn(ms_site.solar_system_id);
    let mut ms_ended = false;
    loop {
        let next_esc = with_pve_special_reg(&ctx, |reg| {
            reg.incursions[&cid]
                .sites
                .iter()
                .find(|s| s.site_id == ms_site.site_id)
                .and_then(|s| s.escort_spawns.iter().find(|e| !e.destroyed))
                .map(|e| e.npc_ball_id)
        });
        let Some(esc_bid) = next_esc else {
            break;
        };
        let _ = sys_handle.remove_ball(esc_bid).await;
        if let Some(Ok(fin)) = on_incursion_boss_destroyed(
            &ctx,
            ms_site.solar_system_id,
            esc_bid,
            Some(92_000_001),
        )
        .await
        {
            assert!(fin.incursion_ended);
            assert_eq!(fin.state, "Withdrawing");
            ms_ended = true;
            break;
        }
    }
    if !ms_ended {
        let _ = sys_handle.remove_ball(ms_site.boss_npc_ball_id).await;
        let fin = on_incursion_boss_destroyed(
            &ctx,
            ms_site.solar_system_id,
            ms_site.boss_npc_ball_id,
            Some(92_000_001),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(fin.incursion_ended);
        assert_eq!(fin.state, "Withdrawing");
    }
    with_pve_special_reg(&ctx, |reg| {
        let inc_after = &reg.incursions[&cid];
        assert!(inc_after.mothership_defeated);
        assert_eq!(inc_after.state, "Withdrawing");
    });
    // Verify security status transaction was recorded for killer 92_000_001
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.combat_crimewatch_state.sec_status_transactions[&92_000_001].is_empty());
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incursion_lp_log_reads_and_noop_updates_do_not_mutate_db() {
    let ctx = build_test_ctx();
    let cid = 92_000_099_i64;
    let kw = HashMap::new();

    let mut unauth = eve_machonet::SessionState::new(1);
    let epoch0 = ctx.db.state_epoch();
    let commits0 = ctx.db.tx_commit_count();
    assert!(
        handle_incursion_rpc(&ctx, &mut unauth, "incursion", "GetIncursionLPLog", &[], &kw)
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        handle_incursion_rpc(&ctx, &mut unauth, "incursion", "UpdateIncursionLPLog", &[], &kw)
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);

    let mut sess = eve_machonet::SessionState::new(2);
    sess.user_id = Some(99);
    sess.character_id = Some(cid);
    assert_eq!(
        handle_incursion_rpc(&ctx, &mut sess, "incursion", "GetIncursionLPLog", &[], &kw)
            .await
            .unwrap()
            .unwrap(),
        PyRep::List(Vec::new())
    );
    assert_eq!(
        handle_incursion_rpc(&ctx, &mut sess, "incursion", "UpdateIncursionLPLog", &[], &kw)
            .await
            .unwrap()
            .unwrap(),
        PyRep::None
    );
    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incursion_update_lp_log_validates_args_and_avoids_spurious_writes() {
    let ctx = build_test_ctx();
    let cid = 92_000_199_i64;
    let kw = HashMap::new();

    with_pve_special_reg(&ctx, |reg| {
        reg.incursion_lp_logs.insert(
            cid,
            vec![
                IncursionLPLogEntry {
                    log_id: 1,
                    character_id: cid,
                    site_id: "INC-20000001-5165".into(),
                    tier: "Vanguard".into(),
                    constellation_id: 20_000_001,
                    solar_system_id: 30_000_142,
                    isk_earned: 10_395_000,
                    concord_lp_earned: 1_400,
                    fleet_size: 10,
                    fleet_scale_factor: 1.0,
                    timestamp_filetime: 0,
                },
                IncursionLPLogEntry {
                    log_id: 2,
                    character_id: cid,
                    site_id: "INC-20000002-5168".into(),
                    tier: "Assault".into(),
                    constellation_id: 20_000_002,
                    solar_system_id: 30_000_144,
                    isk_earned: 18_200_000,
                    concord_lp_earned: 3_500,
                    fleet_size: 15,
                    fleet_scale_factor: 1.0,
                    timestamp_filetime: 133_000_000_000_000_000,
                },
            ],
        );
    });

    let mut unauth = eve_machonet::SessionState::new(10);
    let mut sess = eve_machonet::SessionState::new(11);
    sess.user_id = Some(199);
    sess.character_id = Some(cid);

    let epoch_before = ctx.db.state_epoch();
    let commits_before = ctx.db.tx_commit_count();

    for (svc, method) in [
        ("incursion", "GetIncursionLPLog"),
        ("incursion", "UpdateIncursionLPLog"),
        ("taleMgr", "GetGlobalWorldEventTales"),
        ("taleMgr", "get_active_tales_by_template"),
    ] {
        assert!(
            handle_incursion_rpc(&ctx, &mut unauth, svc, method, &[], &kw)
                .await
                .unwrap()
                .is_err(),
            "{svc}.{method} must reject unauthenticated callers"
        );
    }

    // Invalid constellation IDs, wrong types, empty site IDs, and extra args must fail cleanly
    for bad_args in [
        vec![PyRep::Integer(90_000_002)],
        vec![PyRep::Integer(60_003_760)],
        vec![PyRep::Integer(50_001_248)],
        vec![PyRep::Bool(true)],
        vec![PyRep::String(String::new())],
        vec![PyRep::String("   ".into())],
        vec![PyRep::Integer(20_000_002), PyRep::Integer(1)],
    ] {
        let err = handle_incursion_rpc(
            &ctx,
            &mut sess,
            "incursion",
            "UpdateIncursionLPLog",
            &bad_args,
            &kw,
        )
        .await
        .unwrap()
        .expect_err("invalid UpdateIncursionLPLog filter must fail");
        assert!(
            err.code == "InvalidConstellation" || err.code == "InvalidArgument",
            "unexpected error code {:?}",
            err.code
        );
    }

    // Filter miss and already-timestamped match must NOT trigger DB backfill write
    assert_eq!(
        handle_incursion_rpc(
            &ctx,
            &mut sess,
            "incursion",
            "UpdateIncursionLPLog",
            &[PyRep::String("INC-MISSING".into())],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::None
    );
    let PyRep::List(already_stamped) = handle_incursion_rpc(
        &ctx,
        &mut sess,
        "incursion",
        "UpdateIncursionLPLog",
        &[PyRep::Integer(20_000_002)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap() else {
        panic!("expected list for already-timestamped constellation");
    };
    assert_eq!(already_stamped.len(), 1);
    assert_eq!(ctx.db.state_epoch(), epoch_before);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);

    // Matching entry with timestamp_filetime == 0 stays strictly read-only (`PVE-149`):
    // normalizes the reply timestamp in-memory without writing to the DB.
    let PyRep::List(normalized_readonly) = handle_incursion_rpc(
        &ctx,
        &mut sess,
        "incursion",
        "UpdateIncursionLPLog",
        &[PyRep::Integer(20_000_001)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap() else {
        panic!("expected list for constellation with legacy zero timestamp");
    };
    assert_eq!(normalized_readonly.len(), 1);
    assert!(
        normalized_readonly[0]
            .dict_get("timestamp")
            .and_then(|v| v.as_i64())
            .is_some_and(|ft| ft > 0),
        "in-memory reply should normalize legacy zero timestamp"
    );
    assert_eq!(ctx.db.state_epoch(), epoch_before);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);

    // Explicit migration helper persists the backfill when intentionally invoked (`PVE-149`).
    let now_ft = ctx.now_blueos_filetime_ticks();
    let backfilled_count = with_pve_special_reg(&ctx, |reg| {
        backfill_incursion_lp_log_timestamps_in_reg(reg, now_ft)
    });
    assert_eq!(backfilled_count, 1);
    let second_pass = with_pve_special_reg(&ctx, |reg| {
        backfill_incursion_lp_log_timestamps_in_reg(reg, now_ft)
    });
    assert_eq!(second_pass, 0);

    let epoch_after = ctx.db.state_epoch();
    let commits_after = ctx.db.tx_commit_count();
    let PyRep::List(all_rows) = handle_incursion_rpc(
        &ctx,
        &mut sess,
        "incursion",
        "UpdateIncursionLPLog",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap() else {
        panic!("expected full list after backfill");
    };
    assert_eq!(all_rows.len(), 2);
    assert_eq!(ctx.db.state_epoch(), epoch_after);
    assert_eq!(ctx.db.tx_commit_count(), commits_after);
}

#[cfg(test)]
#[path = "pve_incursion_sites_extra_unit_tests.rs"]
mod pve_incursion_sites_extra_unit_tests;

#[tokio::test]
async fn incursion_mothership_unlock_leaves_cold_hq_system_cold_without_preclaiming_balls() {
    use crate::system_actor::SystemLifecycleState;

    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let (vg_site, cold_ms_sys, ms_boss_id, ms_escort_ids) = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        let inc = reg.incursions.get_mut(&cid).expect("seeded incursion");
        inc.influence = 0.03;
        let vg_sys = inc
            .sites
            .iter()
            .find(|s| s.tier == "Vanguard")
            .unwrap()
            .solar_system_id;
        let cold_ms_sys = if inc.hq_solar_system_id != vg_sys {
            inc.hq_solar_system_id
        } else {
            inc.assault_solar_system_ids
                .iter()
                .chain(inc.vanguard_solar_system_ids.iter())
                .copied()
                .find(|&id| id != vg_sys)
                .unwrap_or(30_000_144)
        };
        inc.hq_solar_system_id = cold_ms_sys;
        let vg_site_id = inc
            .sites
            .iter()
            .find(|s| s.tier == "Vanguard")
            .unwrap()
            .site_id
            .clone();
        let (ms_boss_id, ms_escort_ids) = {
            let ms = inc
                .sites
                .iter_mut()
                .find(|s| s.tier == "Mothership")
                .expect("Mothership site");
            ms.solar_system_id = cold_ms_sys;
            let esc_ids: Vec<i64> = ms.escort_spawns.iter().map(|e| e.npc_ball_id).collect();
            (ms.boss_npc_ball_id, esc_ids)
        };
        let vg = inc
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site_id)
            .expect("Vanguard site");
        for e in &mut vg.escort_spawns {
            e.destroyed = true;
        }
        vg.boss_destroyed = true;
        let vg_clone = vg.clone();
        reg.incursion_site_waves
            .get_mut(&vg_clone.site_id)
            .unwrap()
            .current_wave = 3;
        (vg_clone, cold_ms_sys, ms_boss_id, ms_escort_ids)
    });
    assert_eq!(ms_escort_ids.len(), 9, "Mothership site must seed 9 escorts");

    let fleet_id = 888_i64;
    let _ship_id = insert_in_space_pilot(
        &ctx,
        92_900_001,
        vg_site.solar_system_id,
        Some(fleet_id),
        DVec3::from_array(vg_site.position),
        0.0,
    );
    assert_ne!(cold_ms_sys, vg_site.solar_system_id);
    let vg_handle = ctx
        .systems
        .wake_for_gm_command_async(vg_site.solar_system_id, "test_setup")
        .await
        .expect("wake Vanguard system");
    let _ = vg_handle.remove_ball(vg_site.boss_npc_ball_id).await;
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_ms_sys),
        SystemLifecycleState::Cold
    );
    assert!(ctx.systems.get_handle(cold_ms_sys).is_none());

    let unlock_res = process_incursion_site_completion_and_payout_core(
        &ctx.systems,
        &ctx.db,
        &ctx.sde,
        Some(92_900_001),
        Some(fleet_id),
        vg_site.solar_system_id,
        &vg_site.site_id,
        Some(&[92_900_001]),
    )
    .await
    .expect("Vanguard completion unlocks Mothership");
    assert!(unlock_res.mothership_spawned);
    assert_eq!(
        ctx.systems.system_lifecycle_state(cold_ms_sys),
        SystemLifecycleState::Cold,
        "unlocking Mothership must leave cold HQ solar system Cold"
    );
    assert!(ctx.systems.get_handle(cold_ms_sys).is_none());
    assert!(
        !ctx.systems.is_special_site_ball_spawned(cold_ms_sys, ms_boss_id),
        "mothership boss ball must NOT be pre-claimed while HQ system was Cold"
    );
    for &esc_id in &ms_escort_ids {
        assert!(
            !ctx.systems.is_special_site_ball_spawned(cold_ms_sys, esc_id),
            "mothership escort {esc_id} must NOT be pre-claimed while HQ system was Cold"
        );
    }

    // Waking the Cold HQ system must materialize Kundalini Manifest boss + all 9 escorts.
    let ms_handle = ctx
        .systems
        .wake_for_gm_command_async(cold_ms_sys, "test_wake_hq")
        .await
        .expect("wake cold HQ system");
    assert!(
        ms_handle.get_ball_snapshot(ms_boss_id).await.unwrap().is_some(),
        "Mothership boss ball must hydrate into HQ ballpark on wake"
    );
    for &esc_id in &ms_escort_ids {
        assert!(
            ms_handle.get_ball_snapshot(esc_id).await.unwrap().is_some(),
            "Mothership escort ball {esc_id} must hydrate into HQ ballpark on wake"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_incursion_completion_rejects_ended_or_withdrawing_without_panicking_or_mutating() {
    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let inc = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        reg.incursions[&cid].clone()
    });
    let vg_site = inc.sites.iter().find(|s| s.tier == "Vanguard").unwrap().clone();
    let ms_site = inc.sites.iter().find(|s| s.tier == "Mothership").unwrap().clone();

    let pilot_id = 92_910_001_i64;
    insert_in_space_pilot(
        &ctx,
        pilot_id,
        vg_site.solar_system_id,
        None,
        DVec3::from_array(vg_site.position),
        0.0,
    );
    let _vg_handle = ctx.systems.get_or_spawn(vg_site.solar_system_id);
    let _ms_handle = ctx.systems.get_or_spawn(ms_site.solar_system_id);

    // 1. Ended / Withdrawing incursions reject cleanly without panic or wallet/LP mutation.
    with_pve_special_reg(&ctx, |reg| {
        let inc_m = reg.incursions.get_mut(&cid).unwrap();
        inc_m.state = "Withdrawing".into();
        let site = inc_m
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        site.boss_destroyed = true;
        for e in &mut site.escort_spawns {
            e.destroyed = true;
        }
        reg.incursion_site_waves
            .get_mut(&vg_site.site_id)
            .unwrap()
            .current_wave = 3;
    });
    let withdraw_err = process_incursion_site_completion_and_payout(
        &ctx,
        Some(pilot_id),
        None,
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(withdraw_err.code, "IncursionSiteNotFound");

    with_pve_special_reg(&ctx, |reg| {
        reg.incursions.get_mut(&cid).unwrap().state = "Ended".into();
    });
    let ended_err = process_incursion_site_completion_and_payout(
        &ctx,
        Some(pilot_id),
        None,
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(ended_err.code, "IncursionSiteNotFound");

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&pilot_id].balance, IskCents::from_isk(1_000_000));
        assert!(snap.wallet_journal.is_empty());
        assert!(snap.pve_special_sites.incursion_lp_logs.is_empty());
    });

    // 2. Concurrent Mothership completion attempts credit exactly once; second call fails cleanly
    //    inside commit TX (`IncursionEnded`) or pre-check (`IncursionSiteNotFound`) without double-pay.
    let ms_pilot = 92_910_002_i64;
    insert_in_space_pilot(
        &ctx,
        ms_pilot,
        ms_site.solar_system_id,
        None,
        DVec3::from_array(ms_site.position),
        0.0,
    );
    with_pve_special_reg(&ctx, |reg| {
        let inc_m = reg.incursions.get_mut(&cid).unwrap();
        inc_m.state = "Established".into();
        inc_m.influence = 0.0;
        inc_m.mothership_spawned = true;
        inc_m.lockout_until_filetime = None;
        let ms = inc_m
            .sites
            .iter_mut()
            .find(|s| s.site_id == ms_site.site_id)
            .unwrap();
        ms.boss_destroyed = true;
        for e in &mut ms.escort_spawns {
            e.destroyed = true;
        }
    });
    let (res_a, res_b) = tokio::join!(
        process_incursion_site_completion_and_payout(
            &ctx,
            Some(ms_pilot),
            None,
            ms_site.solar_system_id,
            &ms_site.site_id,
            None,
        ),
        process_incursion_site_completion_and_payout(
            &ctx,
            Some(ms_pilot),
            None,
            ms_site.solar_system_id,
            &ms_site.site_id,
            None,
        ),
    );
    let (ok_res, err_res) = match (res_a, res_b) {
        (Ok(ok), Err(e)) | (Err(e), Ok(ok)) => (ok, e),
        other => panic!("expected exactly one Ok and one Err on concurrent finale, got {other:?}"),
    };
    assert!(matches!(
        err_res.code.as_str(),
        "IncursionEnded" | "IncursionSiteNotFound"
    ));
    assert!(ok_res.isk_per_pilot > 0);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.characters[&ms_pilot].balance,
            IskCents::from_isk(1_000_000 + ok_res.isk_per_pilot)
        );
        assert_eq!(snap.wallet_journal.len(), 1);
        assert_eq!(
            snap.pve_special_sites
                .incursion_lp_logs
                .get(&ms_pilot)
                .map(|v| v.len()),
            Some(1)
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_incursion_atomic_single_tx_journal_timestamps_lp_logs_and_auto_account_change() {
    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let inc = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        reg.incursions[&cid].clone()
    });
    let vg_site = inc.sites.iter().find(|s| s.tier == "Vanguard").unwrap().clone();
    let pilot_id = 92_920_001_i64;
    let fleet_id = 888_i64;
    let ship_id = 500_000 + pilot_id;
    let site_pos = DVec3::from_array(vg_site.position);
    ctx.db
        .provision_gm_account("inc_pilot_atomic", "pw", pilot_id, "IncAtomic");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&pilot_id) {
            ch.solar_system_id = vg_site.solar_system_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.fleet_id = Some(fleet_id);
            ch.active_ship_id = ship_id;
            ch.balance = IskCents::from_isk(1_000_000);
        }
        snap.item_positions
            .insert(ship_id, [site_pos.x, site_pos.y, site_pos.z]);
    });
    let uid = ctx.db.with_snapshot(|s| s.characters[&pilot_id].user_id);
    ctx.db
        .acquire_online_lock(uid, 94_001, Some(pilot_id), true, 1_800_000_000)
        .expect("register online session for OnAccountChange");
    let _ = ctx.drain_notifications_for_char(pilot_id);

    let _vg_handle = ctx.systems.get_or_spawn(vg_site.solar_system_id);
    with_pve_special_reg(&ctx, |reg| {
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        s.boss_destroyed = true;
        for e in &mut s.escort_spawns {
            e.destroyed = true;
        }
        reg.incursion_site_waves
            .get_mut(&vg_site.site_id)
            .unwrap()
            .current_wave = 3;
        reg.incursion_site_participants
            .insert(vg_site.site_id.clone(), vec![pilot_id]);
    });

    let res = process_incursion_site_completion_and_payout(
        &ctx,
        Some(pilot_id),
        Some(fleet_id),
        vg_site.solar_system_id,
        &vg_site.site_id,
        None,
    )
    .await
    .expect("incursion site completion succeeds");
    assert!(res.isk_per_pilot > 0);
    assert!(res.concord_lp_per_pilot > 0);

    let expected_ts = ctx.db.clock().now_unix_secs();
    ctx.db.with_snapshot(|snap| {
        let ch = &snap.characters[&pilot_id];
        assert_eq!(ch.balance, IskCents::from_isk(1_000_000 + res.isk_per_pilot));
        assert_eq!(ch.loyalty_points.get(&1_000_125).copied(), Some(res.concord_lp_per_pilot));
        assert_eq!(snap.wallet_journal.len(), 1);
        let j_entry = &snap.wallet_journal[0];
        assert_eq!(j_entry.character_id, pilot_id);
        assert_eq!(j_entry.entry_type, "CorporateRewardPayout");
        assert_eq!(
            snap.wallet_journal_timestamps.get(&j_entry.entry_id).copied(),
            Some(expected_ts)
        );
        let logs = snap
            .pve_special_sites
            .incursion_lp_logs
            .get(&pilot_id)
            .expect("LP log recorded atomically");
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].isk_earned, res.isk_per_pilot);
        assert_eq!(logs[0].concord_lp_earned, res.concord_lp_per_pilot);
        assert!(
            !snap
                .pve_special_sites
                .incursion_site_participants
                .contains_key(&vg_site.site_id),
            "site participant registry must be cleared after completion"
        );
        assert!(snap.incursions.contains_key(&cid));
    });

    let notifs = ctx.drain_notifications_for_char(pilot_id);
    assert!(
        notifs.iter().any(|n| n.event == "OnAccountChange"),
        "DeltaProjection listener must deliver OnAccountChange on committed ISK credit: {notifs:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_incursion_participant_tracking_credits_contributors_and_excludes_bystanders() {
    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let inc = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        reg.incursions[&cid].clone()
    });
    let vg_site = inc.sites.iter().find(|s| s.tier == "Vanguard").unwrap().clone();
    let sys_id = vg_site.solar_system_id;
    let site_pos = DVec3::from_array(vg_site.position);
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    with_pve_special_reg(&ctx, |reg| {
        reg.incursion_site_waves
            .get_mut(&vg_site.site_id)
            .unwrap()
            .current_wave = 3;
    });

    let boss_killer = 92_930_001_i64;
    let escort_killer = 92_930_002_i64;
    let bystander = 92_930_003_i64;
    let boss_ship = insert_in_space_pilot(&ctx, boss_killer, sys_id, None, site_pos, 0.0);
    let _escort_ship = insert_in_space_pilot(&ctx, escort_killer, sys_id, None, site_pos, 0.0);
    let _bystander_ship = insert_in_space_pilot(&ctx, bystander, sys_id, None, site_pos, 0.0);

    // 1. Boss killed first by non-fleeted `boss_killer`, then `boss_killer` warps off-grid
    //    while remaining undocked in system, and `escort_killer` clears remaining escorts.
    assert_eq!(
        on_incursion_boss_destroyed(&ctx, sys_id, vg_site.boss_npc_ball_id, Some(boss_killer))
            .await
            .expect("boss kill recognized while escorts remain")
            .unwrap_err()
            .code,
        "IncursionSiteNpcsRemaining"
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.pve_special_sites
                .incursion_site_participants
                .get(&vg_site.site_id)
                .cloned(),
            Some(vec![boss_killer])
        );
    });
    ctx.db.with_mut_snapshot(|snap| {
        let off = site_pos + DVec3::new(600_000.0, 0.0, 0.0);
        snap.item_positions.insert(boss_ship, [off.x, off.y, off.z]);
    });

    let esc_count = vg_site.escort_spawns.len();
    assert!(esc_count >= 2, "Vanguard encounter has multiple escorts");
    let mut final_res = None;
    for (idx, esc) in vg_site.escort_spawns.iter().enumerate() {
        let _ = sys_handle.remove_ball(esc.npc_ball_id).await;
        let out = on_incursion_boss_destroyed(&ctx, sys_id, esc.npc_ball_id, Some(escort_killer)).await;
        if idx + 1 < esc_count {
            assert!(out.is_none());
        } else {
            final_res = Some(out.expect("last escort completes site").expect("payout ok"));
        }
    }
    let fin = final_res.expect("completion result");
    assert_eq!(fin.fleet_size, 1, "only on-grid escort contributor is eligible");
    assert!(fin.isk_per_pilot > 0);
    assert!(fin.concord_lp_per_pilot > 0);
    ctx.db.with_snapshot(|snap| {
        assert!(
            snap.characters[&escort_killer].balance > IskCents::from_isk(1_000_000),
            "on-grid escort contributor must receive payout"
        );
        assert_eq!(
            snap.characters[&boss_killer].balance,
            IskCents::from_isk(1_000_000),
            "off-grid (> 500 km) contributor must receive 0 ISK"
        );
        assert!(snap.characters[&boss_killer].loyalty_points.is_empty());
        assert_eq!(
            snap.characters[&bystander].balance,
            IskCents::from_isk(1_000_000),
            "unaffiliated bystander must receive 0 ISK"
        );
        assert!(snap.characters[&bystander].loyalty_points.is_empty());
        assert!(
            !snap
                .pve_special_sites
                .incursion_site_participants
                .contains_key(&vg_site.site_id)
        );
    });

    // 2. If all contributors warped off-grid (> 500 km) when final kill settles, the site
    //    advances/respawns cleanly with 0 ISK / 0 LP payout instead of paying off-grid pilots.
    let vg_site_2 = with_pve_special_reg(&ctx, |reg| {
        reg.incursions[&cid]
            .sites
            .iter()
            .find(|s| s.tier == "Vanguard")
            .unwrap()
            .clone()
    });
    with_pve_special_reg(&ctx, |reg| {
        reg.incursion_site_waves
            .get_mut(&vg_site_2.site_id)
            .unwrap()
            .current_wave = 3;
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site_2.site_id)
            .unwrap();
        for (i, e) in s.escort_spawns.iter_mut().enumerate() {
            if i + 1 < vg_site_2.escort_spawns.len() {
                e.destroyed = true;
            }
        }
    });
    let solo_contributor = 92_930_004_i64;
    let solo_bystander = 92_930_005_i64;
    let pos2 = DVec3::from_array(vg_site_2.position);
    let solo_ship = insert_in_space_pilot(&ctx, solo_contributor, sys_id, None, pos2, 0.0);
    let _byst_ship2 = insert_in_space_pilot(&ctx, solo_bystander, sys_id, None, pos2, 0.0);
    assert_eq!(
        on_incursion_boss_destroyed(
            &ctx,
            sys_id,
            vg_site_2.boss_npc_ball_id,
            Some(solo_contributor)
        )
        .await
        .expect("boss kill recognized while final escort remains")
        .unwrap_err()
        .code,
        "IncursionSiteNpcsRemaining"
    );
    ctx.db.with_mut_snapshot(|snap| {
        let off = pos2 + DVec3::new(650_000.0, 0.0, 0.0);
        snap.item_positions.insert(solo_ship, [off.x, off.y, off.z]);
    });
    let last_esc_2 = vg_site_2.escort_spawns.last().unwrap().npc_ball_id;
    let offgrid_fin = on_incursion_boss_destroyed(&ctx, sys_id, last_esc_2, None)
        .await
        .expect("last escort completes site")
        .expect("site advances cleanly with zero off-grid payout");
    assert_eq!(offgrid_fin.fleet_size, 0);
    assert_eq!(offgrid_fin.isk_per_pilot, 0);
    assert_eq!(offgrid_fin.concord_lp_per_pilot, 0);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.characters[&solo_contributor].balance,
            IskCents::from_isk(1_000_000),
            "off-grid contributor must receive 0 ISK"
        );
        assert!(snap.characters[&solo_contributor].loyalty_points.is_empty());
        assert_eq!(
            snap.characters[&solo_bystander].balance,
            IskCents::from_isk(1_000_000)
        );
        assert!(snap.characters[&solo_bystander].loyalty_points.is_empty());
        assert!(
            !snap
                .pve_special_sites
                .incursion_site_participants
                .contains_key(&vg_site_2.site_id)
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_incursion_stale_participants_cleared_across_mothership_end_regen_and_respawn() {
    use crate::services::pve_incursion_lifecycle::{
        advance_incursion_lifecycles, INCURSION_WITHDRAWAL_DURATION_SEC,
    };

    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let now_sec = ctx.now_unix();
    let ms_site = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        reg.sim_clock_sec = now_sec;
        seed_incursion_for_constellation(&ctx, reg, cid);
        let inc = reg.incursions.get_mut(&cid).unwrap();
        inc.influence = 0.05;
        inc.mothership_spawned = true;
        inc.mothership_defeated = false;
        let meta = reg.incursion_lifecycle.get_mut(&cid).unwrap();
        meta.last_site_completed_sec = now_sec;
        meta.last_regen_sec = now_sec;
        let ms = inc
            .sites
            .iter()
            .find(|s| s.tier == "Mothership")
            .unwrap()
            .clone();
        reg.incursion_site_participants
            .insert(ms.site_id.clone(), vec![92_940_001]);
        ms
    });

    // 1. Influence regeneration above 0.10 despawns/resets the Mothership and clears its participants.
    ctx.db.clock().advance_secs(4 * 3600);
    with_pve_special_reg(&ctx, |_| {});
    advance_incursion_lifecycles(&ctx);
    with_pve_special_reg(&ctx, |reg| {
        let inc = &reg.incursions[&cid];
        assert!(inc.influence > 0.10);
        assert!(!inc.mothership_spawned);
        assert_eq!(inc.state, "Established");
        assert!(
            !reg.incursion_site_participants.contains_key(&ms_site.site_id),
            "Mothership reset on influence regen must clear stale participants"
        );
    });

    // 2. Mothership defeat must clear stale participants across ALL sites in `inc.sites`.
    let (all_site_ids, ms_sys, ms_site_id, ms_pos) = with_pve_special_reg(&ctx, |reg| {
        let inc = reg.incursions.get_mut(&cid).unwrap();
        inc.influence = 0.0;
        inc.mothership_spawned = true;
        inc.mothership_defeated = false;
        let ids: Vec<String> = inc.sites.iter().map(|s| s.site_id.clone()).collect();
        let ms = inc
            .sites
            .iter_mut()
            .find(|s| s.tier == "Mothership")
            .unwrap();
        ms.boss_destroyed = true;
        for esc in &mut ms.escort_spawns {
            esc.destroyed = true;
        }
        let ms_sys = ms.solar_system_id;
        let ms_site_id = ms.site_id.clone();
        let ms_pos = DVec3::from_array(ms.position);
        reg.incursion_site_waves
            .get_mut(&ms_site_id)
            .unwrap()
            .current_wave = 3;
        for sid in &ids {
            reg.incursion_site_participants
                .insert(sid.clone(), vec![92_940_002]);
        }
        (ids, ms_sys, ms_site_id, ms_pos)
    });
    let _ms_handle = ctx.systems.get_or_spawn(ms_sys);
    let ms_pilot = 92_940_003_i64;
    let ms_fleet = 9_777_i64;
    let _ms_ship = insert_in_space_pilot(&ctx, ms_pilot, ms_sys, Some(ms_fleet), ms_pos, 0.0);
    let ms_res = process_incursion_site_completion_and_payout(
        &ctx,
        Some(ms_pilot),
        Some(ms_fleet),
        ms_sys,
        &ms_site_id,
        None,
    )
    .await
    .expect("Mothership completion succeeds");
    assert!(ms_res.isk_per_pilot > 0);
    with_pve_special_reg(&ctx, |reg| {
        assert_eq!(reg.incursions[&cid].state, "Withdrawing");
        for sid in &all_site_ids {
            assert!(
                !reg.incursion_site_participants.contains_key(sid),
                "Mothership defeat must clear participants for site {sid}"
            );
        }
        // 3. Re-seed stale participants during withdrawal, then advance past withdrawal timer -> Ended.
        for sid in &all_site_ids {
            reg.incursion_site_participants
                .insert(sid.clone(), vec![92_940_004]);
        }
    });

    ctx.db
        .clock()
        .advance_secs(INCURSION_WITHDRAWAL_DURATION_SEC + 60);
    with_pve_special_reg(&ctx, |_| {});
    advance_incursion_lifecycles(&ctx);
    with_pve_special_reg(&ctx, |reg| {
        assert_eq!(reg.incursions[&cid].state, "Ended");
        for sid in &all_site_ids {
            assert!(
                !reg.incursion_site_participants.contains_key(sid),
                "Incursion Withdrawing -> Ended transition must clear participants for site {sid}"
            );
        }

        // 4. Constellation respawn via `seed_incursion_for_constellation` must wipe old and new site participants.
        for sid in &all_site_ids {
            reg.incursion_site_participants
                .insert(sid.clone(), vec![92_940_005]);
        }
        seed_incursion_for_constellation(&ctx, reg, cid);
        for sid in &all_site_ids {
            assert!(!reg.incursion_site_participants.contains_key(sid));
        }
        for s in &reg.incursions[&cid].sites {
            assert!(
                !reg.incursion_site_participants.contains_key(&s.site_id),
                "Constellation respawn must clear participants for newly seeded site {}",
                s.site_id
            );
        }
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_incursion_cross_fleet_escort_kill_cannot_hijack_or_overstack_winning_fleet() {
    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;
    let vg_site = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        reg.incursions[&cid]
            .sites
            .iter()
            .find(|s| s.tier == "Vanguard")
            .unwrap()
            .clone()
    });
    let sys_id = vg_site.solar_system_id;
    let site_pos = DVec3::from_array(vg_site.position);
    let max_opt = vg_site.max_optimal_pilots;
    let base_isk = vg_site.base_isk;
    let base_lp = vg_site.base_concord_lp;
    let sys_handle = ctx.systems.get_or_spawn(sys_id);

    let win_fleet_id = 10_001_i64;
    let rival_fleet_id = 20_002_i64;
    let win_pilots: Vec<i64> = (0..max_opt).map(|i| 92_940_200 + i as i64).collect();
    let rival_pilots: Vec<i64> = (0..4).map(|i| 92_940_100 + i as i64).collect();
    for &pid in &win_pilots {
        insert_in_space_pilot(&ctx, pid, sys_id, Some(win_fleet_id), site_pos, 0.0);
    }
    for &pid in &rival_pilots {
        insert_in_space_pilot(&ctx, pid, sys_id, Some(rival_fleet_id), site_pos, 0.0);
    }

    // Rival fleet `F2` kills Wave-1 escorts (3) and 1 Wave-2 escort so 4 rival pilots enter
    // `incursion_site_participants` (enough for full 4-pilot overstack griefing if admitted).
    for (idx, esc) in vg_site.escort_spawns.iter().enumerate() {
        let _ = sys_handle.remove_ball(esc.npc_ball_id).await;
        assert!(
            on_incursion_boss_destroyed(&ctx, sys_id, esc.npc_ball_id, Some(rival_pilots[idx]))
                .await
                .is_none()
        );
    }
    let w2_escorts = with_pve_special_reg(&ctx, |reg| {
        assert_eq!(reg.incursion_site_waves[&vg_site.site_id].current_wave, 2);
        reg.incursions[&cid]
            .sites
            .iter()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap()
            .escort_spawns
            .clone()
    });
    for (idx, esc) in w2_escorts.iter().enumerate() {
        let _ = sys_handle.remove_ball(esc.npc_ball_id).await;
        let killer = if idx == 0 {
            rival_pilots[3]
        } else {
            win_pilots[0]
        };
        assert!(
            on_incursion_boss_destroyed(&ctx, sys_id, esc.npc_ball_id, Some(killer))
                .await
                .is_none()
        );
    }

    // Wave 3: winning fleet `F1` kills boss (`site.killer_fleet_id = Some(win_fleet_id)`).
    let w3_site = with_pve_special_reg(&ctx, |reg| {
        assert_eq!(reg.incursion_site_waves[&vg_site.site_id].current_wave, 3);
        let participants = &reg.incursion_site_participants[&vg_site.site_id];
        for rpid in &rival_pilots {
            assert!(participants.contains(rpid));
        }
        reg.incursions[&cid]
            .sites
            .iter()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap()
            .clone()
    });
    let _ = sys_handle.remove_ball(w3_site.boss_npc_ball_id).await;
    assert_eq!(
        on_incursion_boss_destroyed(&ctx, sys_id, w3_site.boss_npc_ball_id, Some(win_pilots[0]))
            .await
            .expect("Wave-3 boss kill stops while escorts remain")
            .unwrap_err()
            .code,
        "IncursionSiteNpcsRemaining"
    );
    let w3_len = w3_site.escort_spawns.len();
    for esc in &w3_site.escort_spawns[..w3_len - 1] {
        let _ = sys_handle.remove_ball(esc.npc_ball_id).await;
        assert!(
            on_incursion_boss_destroyed(&ctx, sys_id, esc.npc_ball_id, Some(win_pilots[0]))
                .await
                .is_none()
        );
    }

    // Temporarily mark final escort destroyed to verify rival `F2` cannot bypass
    // `KillerAttributionMismatch` via `incursion_site_participants` or `caller_fleet_id = None`.
    let last_esc = w3_site.escort_spawns.last().unwrap().npc_ball_id;
    with_pve_special_reg(&ctx, |reg| {
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        assert_eq!(s.killer_fleet_id, Some(win_fleet_id));
        s.escort_spawns.last_mut().unwrap().destroyed = true;
    });
    assert_eq!(
        process_incursion_site_completion_and_payout(
            &ctx,
            Some(rival_pilots[0]),
            Some(rival_fleet_id),
            sys_id,
            &vg_site.site_id,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "KillerAttributionMismatch"
    );
    assert_eq!(
        process_incursion_site_completion_and_payout(
            &ctx,
            Some(rival_pilots[0]),
            None,
            sys_id,
            &vg_site.site_id,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "KillerAttributionMismatch"
    );

    // Restore final escort and settle site via winning fleet `F1` kill.
    with_pve_special_reg(&ctx, |reg| {
        let s = reg
            .incursions
            .get_mut(&cid)
            .unwrap()
            .sites
            .iter_mut()
            .find(|s| s.site_id == vg_site.site_id)
            .unwrap();
        s.escort_spawns.last_mut().unwrap().destroyed = false;
    });
    let _ = sys_handle.remove_ball(last_esc).await;
    let fin = on_incursion_boss_destroyed(&ctx, sys_id, last_esc, Some(win_pilots[0]))
        .await
        .expect("final escort completes site")
        .expect("winning fleet completion succeeds");
    assert_eq!(
        fin.fleet_size, max_opt,
        "rival fleet killers must not inflate winning fleet_size"
    );
    assert_eq!(
        fin.isk_per_pilot, base_isk,
        "rival Wave-1/Wave-2 kills must not trigger 4-pilot overstack griefing"
    );
    assert_eq!(fin.concord_lp_per_pilot, base_lp);

    ctx.db.with_snapshot(|snap| {
        for &pid in &win_pilots {
            assert_eq!(
                snap.characters[&pid].balance,
                IskCents::from_isk(1_000_000 + base_isk)
            );
            assert!(!snap.characters[&pid].loyalty_points.is_empty());
        }
        for &rpid in &rival_pilots {
            assert_eq!(
                snap.characters[&rpid].balance,
                IskCents::from_isk(1_000_000),
                "rival fleet killer {rpid} must receive 0 ISK"
            );
            assert!(snap.characters[&rpid].loyalty_points.is_empty());
        }
    });
}

#[tokio::test]
async fn incursion_exact_site_id_and_small_constellation_planning_regressions() {
    let ctx = build_test_ctx();
    let cid = eligible_incursion_constellations(&ctx)[0].0;

    // PVE-067 / PVE-068: planned_incursion_sites_for_constellation handles 0/1/2-system constellations
    // without panicking on vg[0]/as_s[0] and stays consistent with seed_incursion_for_constellation.
    let empty_sde = SdeRegistry::default();
    assert!(planned_incursion_sites_for_constellation(&empty_sde, cid).is_none());

    let sample_sys = ctx.sde.solar_systems.values().next().cloned().expect("sample sys");
    let mut one_sde = SdeRegistry::default();
    let mut s1 = sample_sys.clone();
    s1.solar_system_id = 30_000_140;
    s1.constellation_id = cid;
    one_sde.solar_systems.insert(s1.solar_system_id, s1.clone());
    let (roles_1, planned_1) =
        planned_incursion_sites_for_constellation(&one_sde, cid).expect("1-system plan");
    assert_eq!(roles_1.staging, 30_000_140);
    assert_eq!(planned_1.len(), INCURSION_SITE_TEMPLATES.len());
    assert!(planned_1.iter().all(|(sys, _)| *sys == 30_000_140));

    let mut two_sde = one_sde;
    let mut s2 = sample_sys;
    s2.solar_system_id = 30_000_141;
    s2.constellation_id = cid;
    two_sde.solar_systems.insert(s2.solar_system_id, s2);
    let (roles_2, planned_2) =
        planned_incursion_sites_for_constellation(&two_sde, cid).expect("2-system plan");
    assert_eq!(roles_2.staging, 30_000_140);
    assert_eq!(roles_2.hq, 30_000_141);
    assert_eq!(planned_2.len(), INCURSION_SITE_TEMPLATES.len());
    assert!(planned_2
        .iter()
        .all(|(sys, _)| *sys == 30_000_140 || *sys == 30_000_141));

    // PVE-071: process_incursion_site_completion_and_payout requires exact canonical site_id,
    // rejecting fuzzy suffix aliases like "INC-5164" or "INC-VG-5165".
    let (vg_sid, vg_sys, vg_did) = with_pve_special_reg(&ctx, |reg| {
        reg.initialized = true;
        seed_incursion_for_constellation(&ctx, reg, cid);
        let site = reg.incursions[&cid]
            .sites
            .iter()
            .find(|s| s.tier == "Vanguard")
            .expect("vanguard site");
        (site.site_id.clone(), site.solar_system_id, site.dungeon_id)
    });
    for fuzzy in [format!("INC-{vg_did}"), format!("INC-VG-{vg_did}"), format!("{vg_did}")] {
        let err = process_incursion_site_completion_and_payout(
            &ctx,
            Some(90_000_001),
            None,
            vg_sys,
            &fuzzy,
            Some(&[90_000_001]),
        )
        .await
        .expect_err("fuzzy incursion site_id alias must be rejected");
        assert_eq!(err.code, "IncursionSiteNotFound", "fuzzy={fuzzy}");
        assert!(
            matches!(err.client_error.as_deref(), Some(eve_proto::ClientError::CustomInfo(_))),
            "PVE-085: error must carry CustomInfo"
        );
    }
    assert!(vg_sid.starts_with(&format!("INC-{cid}-")));
}
