//! Integration tests for domain NPC destruction, corp project payouts, and NPC runtime cache
//! cleanup across `combat::npc_ai`, `combat_npc_encounters`, and `social_corp_projects`.

#![forbid(unsafe_code)]

use eve_db::IskCents;
use eve_destiny::{Ball, DamageVector, MovementMode};
use eve_server::combat::npc_ai::npc_test_helpers::{
    with_npc_spawn_manager, with_or_insert_npc_spawn_manager,
};
use eve_server::combat::npc_ai::{NpcAiState, NpcCombatEntity};
use eve_server::domain::combat_ops::{destroy_entity_in_system, DestroyEntityRequest};
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::combat_npc_ai::spawn_npc_entity_from_sde;
use eve_server::services::combat_npc_encounters::finalize_cycle_destroyed_npcs;
use eve_server::services::quasar_progression_extra::{uuid_to_hex, GenericGoalRecord};
use eve_server::services::social_corp_projects::{
    create_canonical_project, CanonicalProjectSpec,
};
use glam::DVec3;

#[tokio::test]
async fn destroy_entity_tracked_npc_uses_unified_spawn_manager_path() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let npc_id = 950_888_001_i64;
    let npc_type_id = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| {
            t.category_id == 11 && ctx.sde.resolve_wreck_type_id(t.type_id, None).is_some()
        })
        .map(|(&tid, _)| tid)
        .unwrap_or(16_997);
    let npc_pos = DVec3::new(3_000.0, 0.0, 0.0);
    let handle = ctx.systems.get_or_spawn(sys_id);
    handle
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
        .unwrap();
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

    let pre_sec = ctx.db.with_snapshot(|s| s.characters[&cid].security_status);
    let out = destroy_entity_in_system(
        &ctx,
        DestroyEntityRequest {
            target_id: npc_id,
            victim_char_id: cid,
            victim_ship_id: npc_id,
            sys_id,
            killer_char_id: cid,
            in_db_items: false,
        },
    )
    .await
    .expect("tracked NPC destroy succeeds");
    assert!(out.wreck_id > 0);
    assert!(out.killmail_id > 0);
    assert!(
        with_npc_spawn_manager(&ctx, sys_id, |m| !m.entities.contains_key(&npc_id)).unwrap_or(true)
    );
    assert!(handle.get_ball_snapshot(npc_id).await.unwrap().is_none());
    assert!(handle.get_ball_snapshot(out.wreck_id).await.unwrap().is_some());
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items.contains_key(&out.wreck_id));
        assert!(snap.killmails.contains_key(&out.killmail_id));
        assert!(snap.characters[&cid].security_status >= pre_sec);
    });
}

#[tokio::test]
async fn destroy_entity_tracked_npc_credits_corp_project_payout_and_achievement_once() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let npc_id = 950_888_002_i64;
    let npc_type_id = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| {
            t.category_id == 11 && ctx.sde.resolve_wreck_type_id(t.type_id, None).is_some()
        })
        .map(|(&tid, _)| tid)
        .unwrap_or(16_997);
    let spawn_pos = DVec3::new(3_000.0, 0.0, 0.0);
    let live_pos = DVec3::new(4_200.0, 1_100.0, -500.0);

    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let corp_id = snap.characters[&cid].corporation_id;
        let corp = snap.corporations.entry(corp_id).or_insert_with(|| {
            let mut rec = eve_db::CorporationRecord::default();
            rec.corporation_id = corp_id;
            rec.name = "Test Corp".into();
            rec.ticker = "TSTC".into();
            rec.ceo_id = cid;
            rec
        });
        corp.ensure_wallet_divisions();
        corp.set_division_balance(1, IskCents::from_isk(1_000_000));
        corp_id
    });
    let (pid, goal_uuid) = create_canonical_project(
        &ctx.db,
        CanonicalProjectSpec {
            corp_id,
            creator_id: cid,
            name: "Single NPC Kill Payout".into(),
            description: "Verify destroy_entity_in_system credits +1 once".into(),
            target_quantity: 5,
            initial_quantity: 0,
            escrow: IskCents::from_isk(50_000),
            isk_per_unit: IskCents::from_isk(10_000),
            wallet_division: 1,
            matcher_type: "DestroyNPCShips".into(),
            is_freelance: false,
            auto_payout_on_contribution: true,
            max_per_character: None,
            expires_unix: None,
            filter_id: None,
            batch_size: 1,
            now_unix: ctx.now_unix(),
            min_project_id: 9_100,
        },
    )
    .expect("create DestroyNPCShips corp project");
    let goal_hex = uuid_to_hex(&goal_uuid);
    {
        let mut ggoals = ctx
            .quasar_gateway
            .progression
            .extra
            .generic_goals
            .write()
            .unwrap();
        ggoals.insert(
            goal_hex.clone(),
            GenericGoalRecord {
                uuid: goal_uuid,
                creator_id: cid as u32,
                name: "Single NPC Kill Payout".into(),
                description: "Verify destroy_entity_in_system credits +1 once".into(),
                desired_progress: 5,
                current_progress: 0,
                closed: false,
                matcher_type: "DestroyNPCShips".into(),
                created_unix: ctx.now_unix(),
                ..Default::default()
            },
        );
    }
    let mut sub_sess = eve_machonet::SessionState::new(99_101);
    sub_sess.user_id = Some(1);
    sub_sess.character_id = Some(cid);
    sub_sess.corporation_id = Some(corp_id);
    let _notice_rx = ctx
        .quasar_gateway
        .subscribe_session(&sub_sess, Vec::new(), ctx.now_unix());

    let handle = ctx.systems.get_or_spawn(sys_id);
    handle
        .spawn_ball_with_combat(
            Ball {
                id: npc_id,
                type_id: npc_type_id,
                position: live_pos,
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
        .unwrap();
    with_or_insert_npc_spawn_manager(&ctx, sys_id, |mgr| {
        mgr.entities.insert(
            npc_id,
            NpcCombatEntity {
                ball_id: npc_id,
                type_id: npc_type_id,
                faction_id: 500_010,
                state: NpcAiState::Idle,
                spawn_group_id: 0,
                spawn_pos,
                target_id: None,
                bounty_isk: 0.0,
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

    let conds_for = |ev: &str| -> Vec<(u32, u32)> {
        ctx.quasar_gateway
            .progression
            .achievements
            .definitions
            .iter()
            .flat_map(|d| {
                d.conditions
                    .iter()
                    .filter(move |c| c.event_name == ev)
                    .map(move |c| (d.id, c.condition_id))
            })
            .collect()
    };
    let cond_val = |ach_id: u32, cond_id: u32| -> u64 {
        ctx.quasar_gateway
            .progression
            .achievements
            .character_achievements
            .read()
            .unwrap()
            .get(&(cid as u32))
            .and_then(|list| list.iter().find(|a| a.def.id == ach_id))
            .and_then(|a| a.condition_progress.get(&cond_id).copied())
            .unwrap_or(0)
    };
    let hostile_conds = conds_for("destroyHostileNPC");
    assert!(
        !hostile_conds.is_empty(),
        "expected destroyHostileNPC achievement condition"
    );
    let group_conds = conds_for("entityGroupDestroyed");
    let hostile_before: Vec<u64> = hostile_conds.iter().map(|&(a, c)| cond_val(a, c)).collect();
    let group_before: Vec<u64> = group_conds.iter().map(|&(a, c)| cond_val(a, c)).collect();
    let bal_before = ctx.db.with_snapshot(|s| s.characters[&cid].balance);

    let out = destroy_entity_in_system(
        &ctx,
        DestroyEntityRequest {
            target_id: npc_id,
            victim_char_id: cid,
            victim_ship_id: npc_id,
            sys_id,
            killer_char_id: cid,
            in_db_items: false,
        },
    )
    .await
    .expect("tracked NPC destroy succeeds");

    let wreck_ball = handle
        .get_ball_snapshot(out.wreck_id)
        .await
        .unwrap()
        .expect("wreck ball spawned");
    assert_eq!(
        wreck_ball.1.position, live_pos,
        "wreck ball must use live NPC position"
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.item_positions.get(&out.wreck_id).copied(),
            Some([live_pos.x, live_pos.y, live_pos.z]),
            "persisted wreck position must use live NPC position"
        );
        assert_eq!(snap.corp_projects[&pid].current_quantity, 1);
        assert_eq!(
            snap.characters[&cid].balance.raw_cents() - bal_before.raw_cents(),
            IskCents::from_isk(10_000).raw_cents(),
            "auto-payout must credit 1x 10,000 ISK per kill, not 2x"
        );
    });
    for (&(ach_id, cond_id), &prev) in hostile_conds.iter().zip(&hostile_before) {
        assert_eq!(
            cond_val(ach_id, cond_id),
            prev + 1,
            "destroyHostileNPC condition ({ach_id}, {cond_id}) must increment by 1"
        );
    }
    for (&(ach_id, cond_id), &prev) in group_conds.iter().zip(&group_before) {
        assert_eq!(
            cond_val(ach_id, cond_id),
            prev + 1,
            "entityGroupDestroyed condition ({ach_id}, {cond_id}) must increment by 1"
        );
    }
    let generic_progress = ctx
        .quasar_gateway
        .progression
        .extra
        .generic_goals
        .read()
        .unwrap()
        .get(&goal_hex)
        .map(|g| g.current_progress);
    assert_eq!(
        generic_progress,
        Some(1),
        "quasar generic_goals must synchronize +1 alongside snap.corp_projects"
    );
    let notices = ctx.quasar_gateway.poll_notices(sub_sess.session_id);
    let contrib_notices = notices
        .iter()
        .filter(|n| {
            n.payload
                .as_ref()
                .is_some_and(|p| p.type_url.ends_with("eve_public.goal.contribution.api.ContributedNotice"))
        })
        .count();
    let redeemed_notices = notices
        .iter()
        .filter(|n| {
            n.payload
                .as_ref()
                .is_some_and(|p| p.type_url.ends_with("eve_public.corporationgoal.api.RedeemedNotice"))
        })
        .count();
    assert_eq!(
        contrib_notices, 1,
        "expected 1 ContributedNotice, got {contrib_notices}"
    );
    assert_eq!(
        redeemed_notices, 1,
        "expected 1 RedeemedNotice, got {redeemed_notices}"
    );
}

#[tokio::test]
async fn destroy_entity_untracked_spawnnpc_clears_destroyed_npc_cache_across_cycle_cleanup() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let cid = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let npc_type_id = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| {
            t.category_id == 11 && ctx.sde.resolve_wreck_type_id(t.type_id, None).is_some()
        })
        .map(|(&tid, _)| tid)
        .unwrap_or(16_997);
    let _ = ctx
        .systems
        .wake_for_gm_command_async(sys_id, "test_setup")
        .await
        .expect("wake sys_id");
    let npc_id = spawn_npc_entity_from_sde(
        &ctx,
        sys_id,
        npc_type_id,
        0,
        DVec3::new(1_500.0, 0.0, 0.0),
    )
    .await;
    assert!(ctx
        .systems
        .read_npc_runtime_for_system_with(sys_id, |part| part.npc_entities.contains_key(&npc_id)));

    let out = destroy_entity_in_system(
        &ctx,
        DestroyEntityRequest {
            target_id: npc_id,
            victim_char_id: cid,
            victim_ship_id: npc_id,
            sys_id,
            killer_char_id: cid,
            in_db_items: false,
        },
    )
    .await
    .expect("untracked /spawnnpc destroy succeeds");
    assert!(out.wreck_id > 0);

    ctx.systems.read_npc_runtime_for_system_with(sys_id, |part| {
        assert!(!part.npc_entities.contains_key(&npc_id));
        assert!(
            !part.destroyed_npc_cache.contains_key(&npc_id),
            "destroy_entity_in_system must clear destroyed_npc_cache entry"
        );
    });

    let (items_before, km_before, standings_before) = ctx.db.with_snapshot(|snap| {
        (
            snap.items.len(),
            snap.killmails.len(),
            snap.characters[&cid].standings.clone(),
        )
    });
    finalize_cycle_destroyed_npcs(&ctx, sys_id).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.items.len(),
            items_before,
            "finalize_cycle_destroyed_npcs must not spawn duplicate wreck/loot"
        );
        assert_eq!(snap.killmails.len(), km_before);
        assert_eq!(snap.characters[&cid].standings, standings_before);
    });
    ctx.systems.read_npc_runtime_for_system_with(sys_id, |part| {
        assert!(!part.destroyed_npc_cache.contains_key(&npc_id));
    });
}
