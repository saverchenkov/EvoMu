use super::*;
use crate::services::npc_runtime_test_helpers::{
    get_sentry_gun_aggression, seed_sentry_gun_aggression,
};
use eve_db::{
    InventoryFlag, InventoryItemRecord, PersistedInsurgencyCampaign, SystemDynamicState,
};

fn make_fighter_ctx_and_session() -> (ServerContext, SessionState, i64, i64, u32) {
    let mut sde = eve_sde::SdeRegistry::with_canonical_seed();
    if !sde.types.contains_key(&23_915) {
        if let Some(mut ship_t) = sde.types.get(&587).cloned() {
            ship_t.type_id = 23_915;
            ship_t.group_id = 547;
            ship_t.name = "Chimera".into();
            sde.types.insert(23_915, ship_t);
        }
    }
    let db = std::sync::Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(std::sync::Arc::new(sde), db);
    let char_id = 90_000_001_i64;
    let ship_id = 200_000_001_i64;
    let sys_id = 30_000_142_u32;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 23_915,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.ship_id = Some(ship_id);
    session.solar_system_id = Some(sys_id);
    (ctx, session, char_id, ship_id, sys_id)
}

fn seed_npc_entity(
    ctx: &ServerContext,
    mut entity: crate::system_actor::npc_tactical_state_types::ExtendedNpcEntity,
) {
    let sys_id = entity.solar_system_id;
    entity.solar_system_id = sys_id;
    ctx.systems
        .mutate_npc_runtime_for_system_sync(sys_id, move |part| {
            part.insert_npc_entity(sys_id, entity);
        });
}

#[test]
fn test_security_mgr_factions_war_hq_and_effective_security() {
    let (ctx, session, _char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();

    assert!(is_pirate_militia_faction(500_010));
    assert!(is_pirate_militia_faction(500_011));
    assert!(!is_pirate_militia_faction(500_001));

    assert!(is_empire_militia_faction(500_001));
    assert!(is_empire_militia_faction(500_004));
    assert!(!is_empire_militia_faction(500_010));

    assert!(is_empire_war_hq_system(30_002_974));
    assert!(is_empire_war_hq_system(30_045_324));
    assert!(!is_empire_war_hq_system(30_000_142));

    // Seed an insurgency system at corruption stage 5
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.insert(
            sys_id,
            SystemDynamicState {
                solar_system_id: sys_id,
                insurgency_corruption_stage: 5,
                insurgency_suppression_stage: 5,
                ..Default::default()
            },
        );
    });

    // Stage 5 corruption forces effective security to 0.0
    let eff_sec = get_effective_system_security(&ctx, sys_id);
    assert_eq!(eff_sec, 0.0);

    // Stage 3 corruption leaves SDE security unmodified
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.system_states.get_mut(&sys_id) {
            st.insurgency_corruption_stage = 3;
        }
    });
    assert!(get_effective_system_security(&ctx, sys_id) >= 0.0);

    // security_mgr RPC calls
    let mod_sys = handle_security_mgr_call(&ctx, &session, "get_modified_systems", &[])
        .unwrap()
        .unwrap();
    assert!(matches!(mod_sys, PyRep::Dict(_)));
    assert!(handle_security_mgr_call(&ctx, &session, "unknown", &[]).is_none());
}

#[tokio::test]
async fn test_security_mgr_insurgency_multipliers_sites_and_sentry_ewar() {
    let (ctx, _session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let now = ctx.now_unix();

    // Seed active campaign with corruption & suppression stage 4
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.war_faction_id = Some(500_010);
        }
        snap.system_states.insert(
            sys_id,
            SystemDynamicState {
                solar_system_id: sys_id,
                insurgency_corruption_stage: 4,
                insurgency_suppression_stage: 4,
                ..Default::default()
            },
        );
        snap.insurgency_runtime.campaigns.insert(
            1,
            PersistedInsurgencyCampaign {
                campaign_id: 1,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                fob_solar_system_id: sys_id,
                systems: vec![sys_id],
                created_at_unix: now.saturating_sub(200),
                forecasting_end_unix: now.saturating_sub(100),
                active_end_unix: now + 1800,
                winddown_end_unix: now + 3600,
                corruption_points: [(sys_id, 700)].into_iter().collect(),
                suppression_points: [(sys_id, 700)].into_iter().collect(),
            },
        );
        sync_stage_gated_insurgency_sites_in_snap(&ctx.sde, snap, sys_id, now);
    });

    assert!((insurgency_pvp_loot_drop_threshold(&ctx, sys_id, char_id, 90_000_099, false) - 0.80).abs() < 1e-6);
    assert_eq!(insurgency_pirate_warp_bonus_au_s(&ctx, char_id, sys_id), 2.0);
    assert!((insurgency_suppression_bounty_and_sec_multiplier(&ctx, sys_id) - 1.20).abs() < 1e-6);
    assert!((insurgency_suppression_empire_lp_multiplier(&ctx, sys_id, 500_001) - 1.15).abs() < 1e-6);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.war_faction_id = Some(500_001);
        }
    });
    assert!((insurgency_suppression_web_scram_range_multiplier(&ctx, char_id, sys_id) - 1.10).abs() < 1e-6);

    // Verify stage-gated insurgency sites were spawned in snap
    let site_count = ctx
        .db
        .with_snapshot(|snap| snap.insurgency_runtime.insurgency_instances.len());
    assert!(site_count >= 2);

    // sync_corruption_security_status_change
    sync_corruption_security_status_change(&ctx, sys_id, 2, 5);

    // apply_counter_insurgency_sentry_ewar on ballpark combat state
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let sde = std::sync::Arc::clone(&ctx.sde);
    let sig = sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.insert(ship_id, eve_destiny::CombatState::default());
            apply_counter_insurgency_sentry_ewar(&sde, bp, ship_id, 50.0, 10_000.0);
            bp.combat_states.get(&ship_id).unwrap().signature_radius
        })
        .await;
    assert!(sig > 50.0);
}

#[test]
fn test_security_mgr_rpc_auth_and_manual_override_precedence() {
    let (ctx, _session, _char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();

    // Unauthenticated session fails get_modified_systems
    let anon = SessionState::default();
    assert!(handle_security_mgr_call(&ctx, &anon, "securityMgr_bad", &[]).is_none());
    let auth_err = handle_security_mgr_call(&ctx, &anon, "get_modified_systems", &[])
        .unwrap()
        .unwrap_err();
    assert!(!auth_err.code.is_empty());

    // Manual override in modified_system_securities takes precedence over Stage 5 lawless (0.0)
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.insert(
            sys_id,
            SystemDynamicState {
                solar_system_id: sys_id,
                insurgency_corruption_stage: 5,
                ..Default::default()
            },
        );
        snap.combat_crimewatch_state
            .modified_system_securities
            .insert(sys_id, 0.42);
    });
    let mod_map = compute_modified_systems(&ctx);
    assert_eq!(mod_map.get(&sys_id).copied(), Some(0.42));
    assert!((get_effective_system_security(&ctx, sys_id) - 0.42).abs() < 1e-9);

    // Unknown system ID falls back to 0.0
    assert_eq!(get_effective_system_security(&ctx, 99_999_999), 0.0);

    // Authenticated get_modified_systems returns the overridden value
    let mut authed = SessionState::new(1);
    authed.user_id = Some(1);
    authed.character_id = Some(90_000_001);
    let rep = handle_security_mgr_call(&ctx, &authed, "get_modified_systems", &[])
        .unwrap()
        .unwrap();
    let PyRep::Dict(entries) = rep else {
        panic!("expected dict from get_modified_systems");
    };
    let sys_sec = entries
        .iter()
        .find(|(k, _)| k.as_i64() == Some(sys_id as i64))
        .and_then(|(_, v)| v.as_f64());
    assert_eq!(sys_sec, Some(0.42));
}

#[test]
fn test_insurgency_suppression_stage_and_lp_web_scram_boundaries() {
    let (ctx, _session, char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();
    let now = ctx.now_unix();

    // Outside active/winddown window -> suppression stage is 0 even if system_states has stage 5
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.insert(
            sys_id,
            SystemDynamicState {
                solar_system_id: sys_id,
                insurgency_suppression_stage: 5,
                ..Default::default()
            },
        );
        snap.insurgency_runtime.campaigns.insert(
            10,
            PersistedInsurgencyCampaign {
                campaign_id: 10,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                fob_solar_system_id: sys_id,
                systems: vec![sys_id],
                created_at_unix: now,
                forecasting_end_unix: now + 100, // still forecasting
                active_end_unix: now + 500,
                winddown_end_unix: now + 1000,
                corruption_points: HashMap::new(),
                suppression_points: [(sys_id, 1000)].into_iter().collect(),
            },
        );
    });
    assert_eq!(insurgency_system_suppression_stage(&ctx, sys_id), 0);
    assert!((insurgency_suppression_bounty_and_sec_multiplier(&ctx, sys_id) - 1.0).abs() < 1e-9);
    assert!((insurgency_suppression_empire_lp_multiplier(&ctx, sys_id, 500_001) - 1.0).abs() < 1e-9);

    // Move campaign into active window with stage 1 suppression (points=200 -> stage 1)
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.system_states.get_mut(&sys_id) {
            st.insurgency_suppression_stage = 1;
        }
        if let Some(c) = snap.insurgency_runtime.campaigns.get_mut(&10) {
            c.forecasting_end_unix = now.saturating_sub(10);
            c.suppression_points.insert(sys_id, 200);
        }
    });
    assert_eq!(insurgency_system_suppression_stage(&ctx, sys_id), 1);
    assert!((insurgency_suppression_bounty_and_sec_multiplier(&ctx, sys_id) - 1.05).abs() < 1e-9);
    // Stage 1 is below stage 2 threshold for Empire LP bonus
    assert!((insurgency_suppression_empire_lp_multiplier(&ctx, sys_id, 500_001) - 1.0).abs() < 1e-9);
    // Pirate militia faction never gets Empire LP bonus even at stage 5
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.system_states.get_mut(&sys_id) {
            st.insurgency_suppression_stage = 5;
        }
    });
    assert!((insurgency_suppression_empire_lp_multiplier(&ctx, sys_id, 500_010) - 1.0).abs() < 1e-9);
    assert!((insurgency_suppression_empire_lp_multiplier(&ctx, sys_id, 500_001) - 1.20).abs() < 1e-9);
    assert!((insurgency_suppression_bounty_and_sec_multiplier(&ctx, sys_id) - 1.25).abs() < 1e-9);

    // Web/scram range multiplier guards: char_id <= 0, non-empire, stage < 4
    assert_eq!(insurgency_suppression_web_scram_range_multiplier(&ctx, 0, sys_id), 1.0);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.war_faction_id = Some(500_010);
        }
    });
    assert_eq!(insurgency_suppression_web_scram_range_multiplier(&ctx, char_id, sys_id), 1.0);

    // Campaign past winddown_end_unix -> stage drops back to 0
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c) = snap.insurgency_runtime.campaigns.get_mut(&10) {
            c.winddown_end_unix = now;
        }
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.war_faction_id = Some(500_001);
        }
    });
    assert_eq!(insurgency_system_suppression_stage(&ctx, sys_id), 0);
    assert_eq!(insurgency_suppression_web_scram_range_multiplier(&ctx, char_id, sys_id), 1.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_sync_corruption_security_status_change_transitions_and_guards() {
    let (ctx, _session, char_id, ship_id, sys_id) = make_fighter_ctx_and_session();
    let other_sys = 30_000_144_u32;

    ctx.systems
        .wake_for_gm_command_async(sys_id, "test_setup")
        .await
        .expect("wake sys_id");
    ctx.systems
        .wake_for_gm_command_async(other_sys, "test_setup")
        .await
        .expect("wake other_sys");

    // Seed sentry_gun_aggression in both sys_id and other_sys
    seed_sentry_gun_aggression(
        &ctx,
        sys_id,
        1,
        crate::system_actor::npc_tactical_state_types::SentryAggressionState {
            solar_system_id: sys_id,
            offender_char_id: char_id,
            offender_ship_id: ship_id,
            sentry_origin: DVec3::ZERO,
            active_on_grid: true,
            total_sentry_damage_dealt: 0.0,
        },
    );
    seed_sentry_gun_aggression(
        &ctx,
        other_sys,
        2,
        crate::system_actor::npc_tactical_state_types::SentryAggressionState {
            solar_system_id: other_sys,
            offender_char_id: char_id,
            offender_ship_id: ship_id,
            sentry_origin: DVec3::ZERO,
            active_on_grid: true,
            total_sentry_damage_dealt: 0.0,
        },
    );

    let _ = ctx.db.acquire_online_lock(1, 1, Some(char_id), true, ctx.now_unix());

    // No transition (2 -> 4 or 5 -> 5) -> no-op, leaves sentries active and emits no notification
    let _ = ctx.drain_notifications_for_char(char_id);
    sync_corruption_security_status_change(&ctx, sys_id, 2, 4);
    assert!(
        get_sentry_gun_aggression(&ctx, sys_id, 1)
            .expect("sys_id sentry aggression seeded")
            .active_on_grid
    );
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    // Enter Stage 5 lawless -> disables sentries only in sys_id and emits OnSecurityModified(0.0)
    sync_corruption_security_status_change(&ctx, sys_id, 4, 5);
    assert!(
        !get_sentry_gun_aggression(&ctx, sys_id, 1)
            .expect("sys_id sentry aggression seeded")
            .active_on_grid
    );
    assert!(
        get_sentry_gun_aggression(&ctx, other_sys, 2)
            .expect("other_sys sentry aggression seeded")
            .active_on_grid
    );
    let enter_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(enter_notifs.iter().any(|n| n.event == "OnSecurityModified"));

    // Exit Stage 5 lawless -> restores SDE security and emits OnSecurityModified
    sync_corruption_security_status_change(&ctx, sys_id, 5, 3);
    let exit_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(exit_notifs.iter().any(|n| n.event == "OnSecurityModified"));

    // Manual override suppresses OnSecurityModified emission
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .modified_system_securities
            .insert(sys_id, 0.75);
    });
    sync_corruption_security_status_change(&ctx, sys_id, 3, 5);
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
}

#[test]
fn test_pilot_alignment_loot_drop_and_warp_bonus_edge_cases() {
    let (ctx, _session, char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();
    let now = ctx.now_unix();

    // Non-positive char_id & low corruption stage return 0.0 warp bonus
    assert_eq!(insurgency_pirate_warp_bonus_au_s(&ctx, 0, sys_id), 0.0);
    assert_eq!(insurgency_pirate_warp_bonus_au_s(&ctx, char_id, sys_id), 0.0);

    // Self-destruct / invalid IDs / same attacker & victim return base threshold
    assert!((insurgency_pvp_loot_drop_threshold(&ctx, sys_id, char_id, 90_000_099, true) - 0.50).abs() < 1e-9);
    assert!((insurgency_pvp_loot_drop_threshold(&ctx, sys_id, 0, 90_000_099, false) - 0.50).abs() < 1e-9);
    assert!((insurgency_pvp_loot_drop_threshold(&ctx, sys_id, char_id, 0, false) - 0.50).abs() < 1e-9);
    assert!((insurgency_pvp_loot_drop_threshold(&ctx, sys_id, char_id, char_id, false) - 0.50).abs() < 1e-9);

    // Pochven system (region 10_000_070) has 0.60 base loot drop threshold
    if let Some(pochven_sys) = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.region_id == 10_000_070)
        .map(|s| s.solar_system_id)
    {
        assert!((insurgency_pvp_loot_drop_threshold(&ctx, pochven_sys, char_id, 90_000_099, false) - 0.60).abs() < 1e-9);
    }

    // Seed Guristas campaign (500_010) at stage 4
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.insert(
            sys_id,
            SystemDynamicState {
                solar_system_id: sys_id,
                insurgency_corruption_stage: 4,
                ..Default::default()
            },
        );
        snap.insurgency_runtime.campaigns.insert(
            20,
            PersistedInsurgencyCampaign {
                campaign_id: 20,
                pirate_faction_id: 500_010,
                target_faction_id: 500_001,
                fob_solar_system_id: sys_id,
                systems: vec![sys_id],
                created_at_unix: now.saturating_sub(50),
                forecasting_end_unix: now.saturating_sub(10),
                active_end_unix: now + 500,
                winddown_end_unix: now + 1000,
                corruption_points: [(sys_id, 700)].into_iter().collect(),
                suppression_points: HashMap::new(),
            },
        );
        // Character enlisted in Angel Cartel (500_011) is NOT aligned with Guristas campaign
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.war_faction_id = Some(500_011);
        }
    });
    assert!(!is_pilot_aligned_with_insurgency_pirate(&ctx, sys_id, char_id));
    assert_eq!(insurgency_pirate_warp_bonus_au_s(&ctx, char_id, sys_id), 0.0);
    assert!((insurgency_pvp_loot_drop_threshold(&ctx, sys_id, char_id, 90_000_099, false) - 0.50).abs() < 1e-9);

    // Character with war_faction_id = None or Empire militia is also false
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.war_faction_id = None;
        }
    });
    assert!(!is_pilot_aligned_with_insurgency_pirate(&ctx, sys_id, char_id));
}

#[tokio::test]
async fn test_active_ci_sentries_ewar_boundaries_and_nearest_sentry_origin() {
    let (ctx, _session, _char_id, ship_id, sys_id) = make_fighter_ctx_and_session();

    // No CI sentries initially
    assert!(!has_active_counter_insurgency_sentries(&ctx, sys_id));

    let sentry_ball_id = 9_795_070_i64;
    seed_npc_entity(
        &ctx,
        crate::system_actor::npc_tactical_state_types::ExtendedNpcEntity {
            ball_id: sentry_ball_id,
            type_id: 79_507,
            faction_id: 500_001,
            archetype: "CounterInsurgencySentry".into(),
            solar_system_id: sys_id,
            spawn_group_id: 0,
            target_id: None,
            aggression_threat: HashMap::new(),
            threat_table: HashMap::new(),
            bounty_isk: 0.0,
            optimal_range: 250_000.0,
            orbit_range: 0.0,
            damage_vector: Default::default(),
            entropic_cycles: 0,
            drifter_overshield_hp: 0.0,
            drifter_doomsday_fired: false,
            web_speed_factor: 1.0,
            web_range: 0.0,
            scram_strength: 0.0,
            scram_range: 0.0,
            neut_amount: 0.0,
            ecm_jammed: false,
            remote_shield_rep: 0.0,
            remote_armor_rep: 0.0,
            remote_rep_range: 0.0,
            tag_drop_type_id: None,
            spawn_position: DVec3::ZERO,
            sleeper_wh_class: 0,
            custom_cargo_loot: None,
        },
    );
    // Not in ballpark yet -> false
    assert!(!has_active_counter_insurgency_sentries(&ctx, sys_id));

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.balls.insert(
                sentry_ball_id,
                eve_destiny::Ball {
                    id: sentry_ball_id,
                    type_id: 79_507,
                    position: DVec3::ZERO,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 500.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
            );
            bp.combat_states.insert(
                sentry_ball_id,
                eve_destiny::CombatState {
                    structure_hp: 5000.0,
                    max_structure_hp: 5000.0,
                    ..Default::default()
                },
            );
        })
        .await;
    assert!(has_active_counter_insurgency_sentries(&ctx, sys_id));

    // Destroyed sentry (structure_hp <= 0) -> false
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.get_mut(&sentry_ball_id).unwrap().structure_hp = 0.0;
        })
        .await;
    assert!(!has_active_counter_insurgency_sentries(&ctx, sys_id));

    // EWAR range & base_signature_radius boundaries
    let sde = std::sync::Arc::clone(&ctx.sde);
    let (base_far, base_tp, painted_sig, second_sig) = sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.insert(
                ship_id,
                eve_destiny::CombatState {
                    signature_radius: 0.0,
                    base_signature_radius: None,
                    ..Default::default()
                },
            );
            // Outside 250 km -> no TP and no ECM
            apply_counter_insurgency_sentry_ewar(&sde, bp, ship_id, 20.0, 300_000.0);
            let base_far = bp.combat_states[&ship_id].base_signature_radius;

            // Between 75 km and 250 km -> TP applied (clamped min base 35.0 -> 52.5), no ECM
            apply_counter_insurgency_sentry_ewar(&sde, bp, ship_id, 20.0, 100_000.0);
            let base_tp = bp.combat_states[&ship_id].base_signature_radius;
            let painted_sig = bp.combat_states[&ship_id].signature_radius;

            // Second application does not compound base_signature_radius
            apply_counter_insurgency_sentry_ewar(&sde, bp, ship_id, 20.0, 100_000.0);
            let second_sig = bp.combat_states[&ship_id].signature_radius;
            (base_far, base_tp, painted_sig, second_sig)
        })
        .await;
    assert_eq!(base_far, None);
    assert_eq!(base_tp, Some(35.0));
    assert!(painted_sig > 35.0);
    assert!((second_sig - painted_sig).abs() < 1e-9);

    // nearest_sentry_gun_origin near an SDE stargate/station vs far away
    if let Some(gate_pos) = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == sys_id)
        .map(|j| j.position)
        .or_else(|| {
            ctx.sde
                .stations
                .values()
                .find(|s| s.solar_system_id == sys_id)
                .map(|s| s.position)
        })
    {
        assert_eq!(
            nearest_sentry_gun_origin(&ctx, sys_id, gate_pos + DVec3::new(1_000.0, 0.0, 0.0)),
            Some(gate_pos)
        );
    }
    assert_eq!(
        nearest_sentry_gun_origin(&ctx, sys_id, DVec3::new(1.0e15, 1.0e15, 1.0e15)),
        None
    );
}

#[test]
fn test_sync_and_prune_stage_gated_insurgency_sites_and_dungeon_names() {
    let (ctx, _session, _char_id, _ship_id, sys_id) = make_fighter_ctx_and_session();
    let now = ctx.now_unix();

    // Unknown archetype falls back to supplied string
    assert_eq!(
        sde_insurgency_dungeon_name(&ctx.sde, &[999_999], 500_010, "Fallback Dungeon"),
        "Fallback Dungeon"
    );

    // Seed Angel Cartel campaign covering sys_id (stage 3) -> spawns MiningOpAmbush, IceRefineryHeist, ice_heist_instances, and Empire War HQ outposts
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.insert(
            sys_id,
            SystemDynamicState {
                solar_system_id: sys_id,
                insurgency_corruption_stage: 3,
                ..Default::default()
            },
        );
        snap.insurgency_runtime.campaigns.insert(
            30,
            PersistedInsurgencyCampaign {
                campaign_id: 30,
                pirate_faction_id: 500_011,
                target_faction_id: 500_002,
                fob_solar_system_id: sys_id,
                systems: vec![sys_id],
                created_at_unix: now.saturating_sub(100),
                forecasting_end_unix: now.saturating_sub(50),
                active_end_unix: now + 500,
                winddown_end_unix: now + 1000,
                corruption_points: [(sys_id, 500)].into_iter().collect(),
                suppression_points: HashMap::new(),
            },
        );
        snap.insurgency_runtime
            .insurgency_instances
            .push(eve_db::PersistedInsurgencySiteRecord {
                instance_id: 960_999,
                solar_system_id: sys_id,
                site_type: "PirateStronghold".into(),
                name: "FOB".into(),
                corruption_reward: 0.0,
                completed: false,
            });
        sync_stage_gated_insurgency_sites_in_snap(&ctx.sde, snap, sys_id, now);
        assert!(snap
            .insurgency_runtime
            .insurgency_instances
            .iter()
            .any(|s| s.solar_system_id == sys_id && s.site_type == "IceRefineryHeist"));
        assert!(snap
            .insurgency_runtime
            .insurgency_instances
            .iter()
            .any(|s| s.solar_system_id == sys_id && s.site_type == "PirateLaunderingFacility"));
        assert!(snap
            .insurgency_runtime
            .insurgency_instances
            .iter()
            .any(|s| s.solar_system_id == 30_002_974 && s.site_type == "CounterInsurgencyOutpost"));
        assert!(!snap.insurgency_runtime.ice_heist_instances.is_empty());

        // Drop corruption stage to 0 and move FOB elsewhere -> prunes MiningOpAmbush, IceRefineryHeist, PirateLaunderingFacility, and ice_heist_instances >= 860_001, but keeps CorporateOutpostRaid & PirateStronghold
        snap.system_states.get_mut(&sys_id).unwrap().insurgency_corruption_stage = 0;
        snap.insurgency_runtime.campaigns.get_mut(&30).unwrap().fob_solar_system_id = 30_000_144;
        prune_ineligible_insurgency_sites_in_snap(snap, sys_id);
        assert!(snap
            .insurgency_runtime
            .insurgency_instances
            .iter()
            .any(|s| s.solar_system_id == sys_id && s.site_type == "PirateStronghold"));
        assert!(snap
            .insurgency_runtime
            .insurgency_instances
            .iter()
            .any(|s| s.solar_system_id == sys_id && s.site_type == "CorporateOutpostRaid"));
        assert!(!snap
            .insurgency_runtime
            .insurgency_instances
            .iter()
            .any(|s| s.solar_system_id == sys_id && (s.site_type == "MiningOpAmbush" || s.site_type == "IceRefineryHeist" || s.site_type == "PirateLaunderingFacility")));
        assert!(snap
            .insurgency_runtime
            .ice_heist_instances
            .iter()
            .all(|h| h.solar_system_id != sys_id || h.instance_id < 860_001));
    });
}

#[tokio::test]
async fn cold_system_read_predicates_and_lookups_do_not_wake_system() {
    use crate::system_actor::deployables_actor_ops::is_pos_forcefield_blocked_in_snap;
    use crate::system_actor::npc_tactical_state_types::ExtendedNpcEntity;
    use eve_db::MobileDeployableRecord;
    use eve_db::{InventoryFlag, InventoryItemRecord, StarbaseDetailSettings};
    use std::collections::HashMap;
    use std::sync::Arc;

    const TYPE_MOBILE_CYNO_INHIBITOR: u32 = 33_476;
    const GROUP_MOBILE_CYNO_INHIBITOR: u32 = 1_249;
    const TYPE_MOBILE_CYNO_BEACON: u32 = 57_319;
    const GROUP_MOBILE_CYNO_BEACON: u32 = 4_093;
    const TYPE_CONTAINER_SMALL: u32 = 3_293;
    const TYPE_VOID_FILAMENT: u32 = 992_414;

    let (mut ctx, mut session, char_id, ship_id, cold_sys_id) = make_fighter_ctx_and_session();
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    let cold_null_sys = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.solar_system_id < 31_000_000 && s.security_status <= 0.0)
        .map(|s| s.solar_system_id)
        .expect("canonical SDE must contain a k-space nullsec system");
    assert!(!ctx.systems.is_system_loaded(cold_null_sys));

    let cold_station_id = 60_003_760_i64;
    let in_space_agent_id = 3_019_999_i64;
    let station_agent_id = 3_019_998_i64;
    let tower_tid = {
        let sde_mut = Arc::make_mut(&mut ctx.sde);
        let template_ship = sde_mut.types.get(&587).expect("seed ship type").clone();
        if !sde_mut.types.contains_key(&TYPE_CONTAINER_SMALL) {
            let mut cont_t = template_ship.clone();
            cont_t.type_id = TYPE_CONTAINER_SMALL;
            cont_t.group_id = 12;
            cont_t.category_id = 2;
            cont_t.capacity = 1_000.0;
            cont_t.volume = 10.0;
            sde_mut.types.insert(TYPE_CONTAINER_SMALL, cont_t);
        }
        if !sde_mut.types.contains_key(&TYPE_MOBILE_CYNO_BEACON) {
            let mut beacon_t = template_ship.clone();
            beacon_t.type_id = TYPE_MOBILE_CYNO_BEACON;
            beacon_t.group_id = GROUP_MOBILE_CYNO_BEACON;
            beacon_t.category_id = 22;
            sde_mut.types.insert(TYPE_MOBILE_CYNO_BEACON, beacon_t);
        }
        if !sde_mut.types.contains_key(&TYPE_MOBILE_CYNO_INHIBITOR) {
            let mut inh_t = template_ship.clone();
            inh_t.type_id = TYPE_MOBILE_CYNO_INHIBITOR;
            inh_t.group_id = GROUP_MOBILE_CYNO_INHIBITOR;
            inh_t.category_id = 22;
            sde_mut.types.insert(TYPE_MOBILE_CYNO_INHIBITOR, inh_t);
        }
        let mut void_t = template_ship.clone();
        void_t.type_id = TYPE_VOID_FILAMENT;
        void_t.group_id = 4_145;
        void_t.category_id = 8;
        void_t.volume = 0.1;
        sde_mut.types.insert(TYPE_VOID_FILAMENT, void_t);

        sde_mut.agents.insert(
            in_space_agent_id,
            eve_sde::AgentInfo {
                agent_id: in_space_agent_id,
                name: "Cold Space Agent".into(),
                corporation_id: 1_000_009,
                station_id: None,
                solar_system_id: Some(cold_sys_id),
                level: 1,
                division_id: 24,
                agent_type_id: 2,
                is_locator: false,
                research_skills: Vec::new(),
            },
        );
        sde_mut.agents.insert(
            station_agent_id,
            eve_sde::AgentInfo {
                agent_id: station_agent_id,
                name: "Cold Station Agent".into(),
                corporation_id: 1_000_009,
                station_id: Some(cold_station_id),
                solar_system_id: Some(cold_sys_id),
                level: 1,
                division_id: 24,
                agent_type_id: 2,
                is_locator: false,
                research_skills: Vec::new(),
            },
        );

        if let Some(tid) = sde_mut
            .types
            .values()
            .find(|t| t.group_id == 365)
            .map(|t| t.type_id)
        {
            tid
        } else {
            let mut t = template_ship;
            t.type_id = 992_365;
            t.group_id = 365;
            t.category_id = 23;
            t.default_attributes.insert(680, 35_000.0);
            sde_mut.types.insert(992_365, t);
            992_365
        }
    };

    let now = ctx.now_unix();
    let inhibitor_id = 9_190_101_i64;
    let tower_id = 9_190_102_i64;
    let beacon_id = 9_190_104_i64;
    let container_id = 9_190_105_i64;
    let cargo_item_id = 9_190_106_i64;
    let void_filament_id = 9_190_107_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            inhibitor_id,
            InventoryItemRecord {
                item_id: inhibitor_id,
                type_id: TYPE_MOBILE_CYNO_INHIBITOR,
                owner_id: char_id,
                location_id: i64::from(cold_sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.item_positions
            .insert(inhibitor_id, [5_000.0, 0.0, 0.0]);
        snap.deployable_state.deployables.insert(
            inhibitor_id,
            MobileDeployableRecord {
                item_id: inhibitor_id,
                type_id: TYPE_MOBILE_CYNO_INHIBITOR,
                group_id: GROUP_MOBILE_CYNO_INHIBITOR,
                owner_id: char_id,
                solar_system_id: cold_sys_id,
                anchor_start_unix: now.saturating_sub(300),
                anchor_duration_secs: 60,
                anchor_completed: true,
                is_unanchored: false,
                expires_at_unix: now.saturating_add(3_600),
                last_interaction_unix: now,
                reinforced_until_unix: None,
                last_ping_unix: None,
                position: [5_000.0, 0.0, 0.0],
                deployed_fleet_id: None,
            },
        );

        snap.items.insert(
            beacon_id,
            InventoryItemRecord {
                item_id: beacon_id,
                type_id: TYPE_MOBILE_CYNO_BEACON,
                owner_id: char_id,
                location_id: i64::from(cold_sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.item_positions.insert(beacon_id, [0.0, 0.0, 0.0]);
        snap.deployable_state.deployables.insert(
            beacon_id,
            MobileDeployableRecord {
                item_id: beacon_id,
                type_id: TYPE_MOBILE_CYNO_BEACON,
                group_id: GROUP_MOBILE_CYNO_BEACON,
                owner_id: char_id,
                solar_system_id: cold_sys_id,
                anchor_start_unix: now.saturating_sub(300),
                anchor_duration_secs: 60,
                anchor_completed: true,
                is_unanchored: false,
                expires_at_unix: now.saturating_add(3_600),
                last_interaction_unix: now,
                reinforced_until_unix: None,
                last_ping_unix: None,
                position: [0.0, 0.0, 0.0],
                deployed_fleet_id: None,
            },
        );

        snap.items.insert(
            tower_id,
            InventoryItemRecord {
                item_id: tower_id,
                type_id: tower_tid,
                owner_id: char_id,
                location_id: i64::from(cold_sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.starbase_settings
            .insert(tower_id, StarbaseDetailSettings::default());

        snap.items.insert(
            container_id,
            InventoryItemRecord {
                item_id: container_id,
                type_id: TYPE_CONTAINER_SMALL,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            cargo_item_id,
            InventoryItemRecord {
                item_id: cargo_item_id,
                type_id: 34,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 5,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            void_filament_id,
            InventoryItemRecord {
                item_id: void_filament_id,
                type_id: TYPE_VOID_FILAMENT,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
    });

    let kw = HashMap::new();

    // 1. map.GetBeaconCount invokes is_cyno_inhibited via world hooks using DB item_positions on cold systems.
    let beacon_dict_inhibited = ctx
        .dispatch_rpc(&mut session, "map", None, "GetBeaconCount", &[], &kw, None)
        .await
        .expect("map.GetBeaconCount when inhibited");
    assert!(
        beacon_dict_inhibited
            .dict_get(&cold_sys_id.to_string())
            .is_none()
            && !matches!(&beacon_dict_inhibited, PyRep::Dict(entries) if entries.iter().any(|(k, _)| k.as_i64() == Some(i64::from(cold_sys_id)))),
        "cyno beacon within 100 km of inhibitor must be suppressed on cold system"
    );
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions
            .insert(beacon_id, [200_000.0, 0.0, 0.0]);
    });
    let beacon_dict_clear = ctx
        .dispatch_rpc(&mut session, "map", None, "GetBeaconCount", &[], &kw, None)
        .await
        .expect("map.GetBeaconCount outside inhibitor range");
    let PyRep::Dict(beacon_entries) = beacon_dict_clear else {
        panic!("expected PyRep::Dict from map.GetBeaconCount");
    };
    assert!(
        beacon_entries.iter().any(|(k, v)| {
            k.as_i64() == Some(i64::from(cold_sys_id))
                && matches!(v, PyRep::Tuple(t) if t.first().and_then(PyRep::as_i64) == Some(1))
        }),
        "cyno beacon >100 km from inhibitor must appear in GetBeaconCount without waking system: {beacon_entries:?}"
    );
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    // 2. invbroker.Add snapshots system balls cleanly without waking cold systems.
    let inv_bound = ctx
        .bind_object(&mut session, "invbroker", ship_id)
        .expect("bind invbroker to ship");
    let inv_res = ctx
        .dispatch_rpc(
            &mut session,
            "invbroker",
            Some(inv_bound),
            "Add",
            &[PyRep::Integer(cargo_item_id), PyRep::Integer(container_id)],
            &kw,
            None,
        )
        .await;
    assert!(inv_res.is_ok(), "invbroker.Add should succeed on cold system: {inv_res:?}");
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    // 3. has_active_counter_insurgency_sentries returns false on cold systems even with NPC records.
    seed_npc_entity(
        &ctx,
        ExtendedNpcEntity {
            ball_id: 9_190_103,
            type_id: 79_507,
            faction_id: 500_001,
            archetype: "CounterInsurgencySentry".into(),
            solar_system_id: cold_sys_id,
            spawn_group_id: 0,
            target_id: None,
            aggression_threat: HashMap::new(),
            threat_table: HashMap::new(),
            bounty_isk: 0.0,
            optimal_range: 250_000.0,
            orbit_range: 0.0,
            damage_vector: eve_destiny::DamageVector::default(),
            entropic_cycles: 0,
            drifter_overshield_hp: 0.0,
            drifter_doomsday_fired: false,
            web_speed_factor: 0.0,
            web_range: 0.0,
            scram_strength: 0.0,
            scram_range: 0.0,
            neut_amount: 0.0,
            ecm_jammed: false,
            remote_shield_rep: 0.0,
            remote_armor_rep: 0.0,
            remote_rep_range: 0.0,
            tag_drop_type_id: None,
            spawn_position: DVec3::ZERO,
            sleeper_wh_class: 0,
            custom_cargo_loot: None,
        },
    );
    assert!(!has_active_counter_insurgency_sentries(&ctx, cold_sys_id));
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    // 4. Cold-system POS forcefield check skips ball lookup when cold, then honors DB item_positions.
    let empty_bp = eve_destiny::Ballpark::new(cold_sys_id);
    let outsider_char = char_id + 1;
    let outsider_ship = ship_id + 1;
    ctx.db.with_snapshot(|snap| {
        assert!(!is_pos_forcefield_blocked_in_snap(
            snap,
            &ctx.sde,
            &empty_bp,
            cold_sys_id,
            outsider_char,
            outsider_ship,
            &[DVec3::ZERO],
            now,
        ));
    });
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(tower_id, [1_000.0, 0.0, 0.0]);
    });
    ctx.db.with_snapshot(|snap| {
        assert!(is_pos_forcefield_blocked_in_snap(
            snap,
            &ctx.sde,
            &empty_bp,
            cold_sys_id,
            outsider_char,
            outsider_ship,
            &[DVec3::new(2_000.0, 0.0, 0.0)],
            now,
        ));
    });
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    // 5. Filament/deadspace and ESS warp RPC checks keep cold systems unloaded.
    let abyss_err = ctx
        .dispatch_rpc(
            &mut session,
            "abyssalMgr",
            None,
            "AbyssalEntranceDeployment",
            &[PyRep::Integer(void_filament_id)],
            &kw,
            None,
        )
        .await
        .expect_err("abyssal filament without in-space ball fails closed");
    assert_eq!(abyss_err.code, "ShipNotInSpace");
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = cold_null_sys;
        }
    });
    let mut null_session = session.clone();
    null_session.solar_system_id = Some(cold_null_sys);
    let null_beyonce_bound = ctx
        .bind_object(&mut null_session, "beyonce", i64::from(cold_null_sys))
        .expect("bind beyonce in cold nullsec");
    let null_warp_err = ctx
        .dispatch_rpc(
            &mut null_session,
            "beyonce",
            Some(null_beyonce_bound),
            "CmdWarpToStuff",
            &[PyRep::String("item".into()), PyRep::Integer(cold_station_id)],
            &kw,
            None,
        )
        .await
        .expect_err("nullsec warp without in-space ball fails closed");
    assert_eq!(null_warp_err.code, "ShipNotInSpace");
    assert!(!ctx.systems.is_system_loaded(cold_null_sys));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = cold_sys_id;
        }
    });

    // 6. agentMgr.GetOffer enforces co-location on cold systems for in-space agents and honors
    //    station docking for station agents without waking the solar system.
    let space_agent_err = ctx
        .dispatch_rpc(
            &mut session,
            "agentMgr",
            None,
            "GetOffer",
            &[PyRep::Integer(in_space_agent_id)],
            &kw,
            None,
        )
        .await
        .expect_err("in-space agent in cold system must reject remote GetOffer");
    assert_eq!(space_agent_err.code, "AgentNotCoLocated");
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(cold_station_id);
        }
    });
    let mut docked_session = session.clone();
    docked_session.station_id = Some(cold_station_id);
    let station_agent_res = ctx
        .dispatch_rpc(
            &mut docked_session,
            "agentMgr",
            None,
            "GetOffer",
            &[PyRep::Integer(station_agent_id)],
            &kw,
            None,
        )
        .await;
    assert_ne!(
        station_agent_res.as_ref().err().map(|e| e.code.as_str()),
        Some("AgentNotCoLocated"),
        "docked pilot at station_agent must pass co-location check without waking system"
    );
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
        }
    });

    // 7. Warp and filament RPC dispatch fail cleanly with ShipNotInSpace without waking cold_sys_id.
    let beyonce_bound = ctx
        .bind_object(&mut session, "beyonce", i64::from(cold_sys_id))
        .expect("bind beyonce");
    let warp_err = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            Some(beyonce_bound),
            "CmdWarpToStuff",
            &[PyRep::String("item".into()), PyRep::Integer(cold_station_id)],
            &kw,
            None,
        )
        .await
        .expect_err("warp on cold system must fail with ShipNotInSpace");
    assert_eq!(warp_err.code, "ShipNotInSpace");
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    // Switch active ship hull to a filament-eligible frigate (type 587) so VoidSpacePlayerJump
    // passes hull validation and reaches require_ship_ready_for_filament_jump -> ShipNotInSpace
    // without waking cold_sys_id.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.type_id = 587;
        }
    });
    let void_err = ctx
        .dispatch_rpc(
            &mut session,
            "voidSpaceMgr",
            None,
            "VoidSpacePlayerJump",
            &[PyRep::Integer(void_filament_id)],
            &kw,
            None,
        )
        .await
        .expect_err("void jump on cold system fails cleanly without waking system");
    assert_eq!(void_err.code, "ShipNotInSpace");
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));
}

#[tokio::test]
async fn cold_system_guided_bomb_and_doomsday_ticks_prune_without_waking_system() {
    use crate::domain::structure_acl::{
        load_ext_state, save_ext_state, InFlightGuidedBombRecord,
    };
    use eve_db::{PersistedSuperweaponCycle, SuperweaponCycleKind};

    let (ctx, _session, char_id, ship_id, cold_sys_id) = make_fighter_ctx_and_session();
    assert!(!ctx.systems.is_system_loaded(cold_sys_id));

    let bomb_id = 9_190_201_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        ext.in_flight_guided_bombs.insert(
            bomb_id,
            InFlightGuidedBombRecord {
                bomb_id,
                structure_id: 1_000_998_001,
                structure_corp_id: 1_000_009,
                gunner_char_id: char_id,
                solar_system_id: cold_sys_id,
                target_id: ship_id,
                bomb_type_id: 41_489,
                remaining_flight_s: 15.0,
            },
        );
        save_ext_state(snap, &ext);
    });

    let now = ctx.now_unix_secs();
    ctx.db.with_mut_snapshot(|snap| {
        snap.superweapon_runtime.active_cycles.push(PersistedSuperweaponCycle {
            sys_id: cold_sys_id,
            char_id,
            ship_id,
            ship_type_id: 23_915,
            mod_type_id: 24_550,
            kind: SuperweaponCycleKind::Cone {
                origin_pos: [0.0, 0.0, 0.0],
                dir_vec: [1.0, 0.0, 0.0],
                cone_len_m: 30_000.0,
                tick_dmg: [1_000.0; 4],
                sig_radius_m: 100.0,
            },
            started_at_unix: now.saturating_sub(20),
            warmup_secs: 5,
            total_ticks: 3,
            ticks_applied: 0,
            immobilize_until_unix: now + 30,
            orig_max_velocity: 120.0,
            orig_warp_scramble_strength: 0,
            orig_disallow_assistance: false,
            mobility_restored: false,
        });
    });

    // Execute the ServerContext system_step_hook on the cold system to drive both
    // step_guided_bombs_in_system and step_bosonic_doomsday_system without waking it.
    let step_hook = ctx
        .systems
        .system_step_hook
        .read()
        .unwrap()
        .clone()
        .expect("default ServerContext installs system_step_hook");
    step_hook(cold_sys_id, 1.0, Vec::new()).await;

    assert!(!ctx.systems.is_system_loaded(cold_sys_id));
    assert!(ctx.db.with_snapshot(|snap| !load_ext_state(snap)
        .in_flight_guided_bombs
        .contains_key(&bomb_id)));
    assert!(ctx.db.with_snapshot(|snap| {
        snap.superweapon_runtime
            .active_cycles
            .iter()
            .all(|c| c.ship_id != ship_id)
    }));
}
