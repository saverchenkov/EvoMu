use super::*;
use crate::services::combat_crimewatch::combat_fighters::combat_fighters_tests::make_fighter_ctx_and_session;

#[cfg(test)]
#[path = "wormhole_pve_seeding_extra_unit_tests.rs"]
mod wormhole_pve_seeding_extra_unit_tests;

#[tokio::test]
async fn test_wormhole_pve_seeding_sentries_loot_and_special_systems() {
    let (ctx, _session, char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();

    // Test sentry type classification and capital group helpers
    assert_eq!(sleeper_sentry_type_for_class(1), 30_460);
    assert_eq!(sleeper_sentry_type_for_class(2), 30_460);
    assert_eq!(sleeper_sentry_type_for_class(3), 30_461);
    assert_eq!(sleeper_sentry_type_for_class(4), 30_461);
    assert_eq!(sleeper_sentry_type_for_class(5), 30_462);
    assert_eq!(sleeper_sentry_type_for_class(6), 30_462);
    assert!(is_sleeper_sentry_type(30_460));
    assert!(is_sleeper_sentry_type(30_461));
    assert!(is_sleeper_sentry_type(30_462));
    assert!(!is_sleeper_sentry_type(34));

    assert_eq!(capital_escalation_class_for_group(485), Some(true));
    assert_eq!(capital_escalation_class_for_group(4594), Some(true));
    assert_eq!(capital_escalation_class_for_group(547), Some(false));
    assert_eq!(capital_escalation_class_for_group(1538), Some(false));
    assert_eq!(capital_escalation_class_for_group(25), None);
    for g in [485, 4594, 547, 1538, 30, 659] {
        assert!(is_any_capital_group(g));
    }
    assert!(!is_any_capital_group(25));

    // Test spawn_sleeper_sentry_tower and can_sentry_fire_and_record
    let _ = ctx.systems.get_or_spawn(sys_id);
    let sbid = spawn_sleeper_sentry_tower(&ctx, sys_id, 4, DVec3::ZERO).await;
    assert!(sbid > 0);
    assert!(can_sentry_fire_and_record(&ctx, sbid, 10.0, 100.0));
    assert!(!can_sentry_fire_and_record(&ctx, sbid, 10.0, 105.0));
    assert!(can_sentry_fire_and_record(&ctx, sbid, 10.0, 111.0));

    // Test drop_site_loot_into_space
    let loot_id = drop_site_loot_into_space(&ctx, sys_id, char_id, [100.0, 200.0, 300.0], 34, 50).await;
    assert!(loot_id > 0);

    // Test seed_special_wormhole_pve_sites for Drifter system (31_000_001), C13 system (31_002_585),
    // and standard shattered system (31_002_510), plus non-special K-space system (false)
    assert!(!seed_special_wormhole_pve_sites(&ctx, sys_id).await);
    assert!(seed_special_wormhole_pve_sites(&ctx, 31_000_001).await);
    let _ = ctx.systems.get_or_spawn(31_002_585);
    assert!(seed_special_wormhole_pve_sites(&ctx, 31_002_585).await);
    let _ = ctx.systems.get_or_spawn(31_002_510);
    assert!(seed_special_wormhole_pve_sites(&ctx, 31_002_510).await);

    // Verify Shattered Debris Field and Shattered Ice Field were seeded in 31_002_510
    let has_debris_and_ice = ctx.db.with_snapshot(|snap| {
        let anoms = snap.cosmic_anomalies.get(&31_002_510).cloned().unwrap_or_default();
        anoms.iter().any(|a| a.name == "Shattered Debris Field")
            && anoms.iter().any(|a| a.name == "Shattered Ice Field")
    });
    assert!(has_debris_and_ice);

    // Test build_specialized_npc_components across archetypes
    for arch in [
        "SleeperSentry",
        "TransmissionRelay",
        "Sleeper",
        "PochvenHypnosianSleeper",
        "Drifter",
        "Triglavian",
        "EDENCOM",
        "CloneSoldier",
        "Pirate",
    ] {
        let (ball, cs, ent) = build_specialized_npc_components(
            &ctx,
            sys_id,
            880_001,
            34,
            arch,
            500_010,
            DVec3::ZERO,
        );
        assert_eq!(ball.id, 880_001);
        assert!(cs.max_structure_hp > 0.0);
        assert_eq!(ent.archetype, arch);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn special_wh_seeded_hackable_containers_persist_positions_spawn_balls_and_rehydrate_gh1777() {
    use crate::services::pve_exploration::read_pve_exploration_reg;
    use crate::system_actor::SessionArrivalWakeReason;

    // Covers both C13 (31_002_585) and standard shattered WH (31_002_510) seeding + reactivation.
    for sys_id in [31_002_585_u32, 31_002_510_u32] {
        let ctx = ServerContext::new();
        let h1 = ctx.systems.get_or_spawn(sys_id);
        assert!(seed_special_wormhole_pve_sites(&ctx, sys_id).await);

        let sites_with_cans: Vec<(String, [f64; 3], Vec<i64>)> = read_pve_exploration_reg(&ctx, |reg| {
            reg.sites_by_system
                .get(&sys_id)
                .expect("special wh sites")
                .iter()
                .filter(|s| !s.hackable_can_ids.is_empty())
                .map(|s| (s.site_id.clone(), s.position, s.hackable_can_ids.clone()))
                .collect()
        });
        assert!(!sites_with_cans.is_empty(), "special WH {sys_id} must seed hackable Data/Relic sites");

        let mut expected_cans = Vec::new();
        for (site_id, site_pos, can_ids) in &sites_with_cans {
            assert_eq!(can_ids.len(), 3, "special WH {sys_id}/{site_id} must allocate 3 cans");
            let site_v = DVec3::from_array(*site_pos);
            for &cid in can_ids {
                let (item, pos) = ctx.db.with_snapshot(|snap| {
                    (
                        snap.items.get(&cid).cloned(),
                        snap.item_positions.get(&cid).copied(),
                    )
                });
                let item = item.unwrap_or_else(|| panic!("special WH {sys_id} missing DB item {cid}"));
                let pos = pos.unwrap_or_else(|| panic!("special WH {sys_id} missing item_positions {cid}"));
                let pos_v = DVec3::from_array(pos);
                let dist = pos_v.distance(site_v);
                assert!(
                    (100.0..=3_000.0).contains(&dist),
                    "special WH can {cid} in {site_id} must cluster around site pos (dist={dist}m)"
                );

                let (_, ball) = h1
                    .get_ball_snapshot(cid)
                    .await
                    .expect("can ball query")
                    .unwrap_or_else(|| panic!("special WH {sys_id} missing live Ballpark ball for can {cid}"));
                assert_eq!(ball.type_id, item.type_id);
                assert_eq!(ball.position, pos_v);
                let ball_type_id = ball.type_id;

                let (group_id, category_id) = h1
                    .test_with_ballpark_async(move |bp| {
                        let meta = eve_destiny::wire::resolve_slim_item_meta(Some(bp), &ball);
                        (meta.group_id, meta.category_id)
                    })
                    .await;
                let sde_ty = ctx
                    .sde
                    .types
                    .get(&ball_type_id)
                    .unwrap_or_else(|| panic!("special WH can {cid} type {ball_type_id} must exist in SDE"));
                assert!(
                    eve_sde::classification::is_container_type(&ctx.sde, ball_type_id),
                    "special WH can {cid} type {ball_type_id} must belong to an SDE container group"
                );
                assert_eq!(group_id, sde_ty.group_id);
                assert_eq!(category_id, sde_ty.category_id);
                expected_cans.push((cid, item.type_id, pos_v));
            }
        }

        // Stop system and verify rehydration restores all special WH hackable container balls.
        assert!(ctx.systems.stop_system(sys_id).await);
        let h2 = ctx
            .systems
            .wake_for_session_arrival_async(sys_id, SessionArrivalWakeReason::Undock)
            .await
            .expect("reactivate special WH");
        for (cid, tid, expected_pos) in expected_cans {
            let (_, ball) = h2
                .get_ball_snapshot(cid)
                .await
                .expect("rehydrated can ball query")
                .unwrap_or_else(|| panic!("special WH {sys_id} missing rehydrated can ball {cid}"));
            assert_eq!(ball.type_id, tid);
            assert_eq!(ball.position, expected_pos);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn special_wh_duplicate_site_guard_skips_allocating_duplicate_cans_and_balls() {
    use crate::services::pve_exploration::with_pve_exploration_reg;

    let sys_id = 31_002_510_u32;
    let ctx = ServerContext::new();
    let h = ctx.systems.get_or_spawn(sys_id);
    assert!(seed_special_wormhole_pve_sites(&ctx, sys_id).await);

    let (items_before, pos_before, ast_before, balls_before, cans_before) = {
        let (items_n, pos_n, ast_n) = ctx.db.with_snapshot(|snap| {
            (snap.items.len(), snap.item_positions.len(), snap.asteroids.len())
        });
        let balls_n = h.view().balls.len();
        let cans = with_pve_exploration_reg(&ctx, |reg| {
            reg.seeded_systems.remove(&sys_id);
            reg.sites_by_system[&sys_id]
                .iter()
                .flat_map(|s| s.hackable_can_ids.iter().copied())
                .collect::<Vec<_>>()
        });
        (items_n, pos_n, ast_n, balls_n, cans)
    };
    assert_eq!(cans_before.len(), 6);

    assert!(seed_special_wormhole_pve_sites(&ctx, sys_id).await);

    let (items_after, pos_after, ast_after) = ctx.db.with_snapshot(|snap| {
        (snap.items.len(), snap.item_positions.len(), snap.asteroids.len())
    });
    assert_eq!(
        items_after, items_before,
        "duplicate special WH seed must not insert orphaned container items"
    );
    assert_eq!(
        pos_after, pos_before,
        "duplicate special WH seed must not insert orphaned container item_positions"
    );
    assert_eq!(
        ast_after, ast_before,
        "duplicate special WH seed must not insert duplicate shattered asteroids"
    );
    assert_eq!(
        h.view().balls.len(),
        balls_before,
        "duplicate special WH seed must not spawn duplicate container balls"
    );
    let cans_after = with_pve_exploration_reg(&ctx, |reg| {
        reg.sites_by_system[&sys_id]
            .iter()
            .flat_map(|s| s.hackable_can_ids.iter().copied())
            .collect::<Vec<_>>()
    });
    assert_eq!(cans_after, cans_before);
}
