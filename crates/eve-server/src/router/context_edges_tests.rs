//! Edge-case behavioral tests for `router::context`.

use super::*;
use crate::system_actor::DroneSpaceState;
use eve_db::ExpertSystemRecord;
use eve_db::{
    InventoryFlag, InventoryItemRecord, OwnerNoteRecord, SkillQueueEntry, TrainedSkillRecord,
    UpwellStructureRecord, VirtualServerClock, WorldRepository,
};
use eve_destiny::DamageVector;
use eve_dogma::attr_ids;
use eve_sde::{InvType, SdeRegistry};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        let mut sde = SdeRegistry::with_canonical_seed();
        // Ensure a predictable frigate hull (587), over-CPU hi-slot module (90001), and booster (90002)
        sde.types.entry(587).or_insert_with(|| InvType {
            type_id: 587,
            group_id: 25,
            category_id: 6,
            name: "Rifter".into(),
            mass: 1_067_000.0,
            volume: 27_000.0,
            capacity: 140.0,
            radius: 40.0,
            base_price: 500_000.0,
            published: true,
            portion_size: 1,
            market_group_id: None,
            race_id: None,
            faction_id: None,
            variation_parent_type_id: None,
            description_id: None,
            icon_id: None,
            graphic_id: None,
            sound_id: None,
            meta_group_id: None,
            meta_level: None,
            tech_level: None,
            default_effect_id: None,
            description: String::new(),
            effect_ids: Vec::new(),
            default_attributes: HashMap::from([
                (attr_ids::LOW_SLOTS, 3.0),
                (attr_ids::MED_SLOTS, 3.0),
                (attr_ids::HI_SLOTS, 3.0),
                (attr_ids::RIG_SLOTS, 3.0),
                (attr_ids::CPU_OUTPUT, 120.0),
                (attr_ids::POWER_OUTPUT, 50.0),
            ]),
        });
        sde.types.insert(
            90001,
            InvType {
                type_id: 90001,
                group_id: 53,
                category_id: 7,
                name: "HugeCpuGun".into(),
                mass: 50.0,
                volume: 5.0,
                capacity: 0.0,
                radius: 5.0,
                base_price: 100.0,
                published: true,
                portion_size: 1,
                market_group_id: None,
                race_id: None,
                faction_id: None,
                variation_parent_type_id: None,
                description_id: None,
                icon_id: None,
                graphic_id: None,
                sound_id: None,
                meta_group_id: None,
                meta_level: None,
                tech_level: None,
                default_effect_id: None,
                description: String::new(),
                effect_ids: vec![12],
                default_attributes: HashMap::from([
                    (attr_ids::CPU, 9999.0),
                    (attr_ids::POWER, 1.0),
                ]),
            },
        );
        Arc::new(sde)
    }))
}

fn edge_ctx(base_unix: u64) -> ServerContext {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    )
    .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
    ctx
}

fn make_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity: 1,
        singleton: true,
        version: 1,
        dynamic_attributes: HashMap::new(),
        source_mutaplasmid_id: None,
        insured_payout_isk: 0.0,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
    }
}

#[test]
fn character_skill_levels_merges_active_expert_system_and_ignores_expired() {
    let ctx = edge_ctx(1_750_000_000);
    let char_id = 90_000_001;
    let now_ft = ctx.now_blueos_filetime_ticks();

    ctx.db.with_mut_snapshot(|snap| {
        let skills = snap.skills.entry(char_id).or_default();
        skills.clear();
        skills.insert(
            3300,
            TrainedSkillRecord {
                type_id: 3300,
                level: 2,
                skill_points: 1000.0,
            },
        );
        skills.insert(
            3301,
            TrainedSkillRecord {
                type_id: 3301,
                level: 4,
                skill_points: 10_000.0,
            },
        );
        let mut records = BTreeMap::new();
        // Active expert system: boosts 3300 to 4 (2->4), leaves 3301 at max(4,3)=4, adds brand-new 3302 at 3
        records.insert(
            60001_i64,
            ExpertSystemRecord {
                type_id: 60001,
                inserted_at_ft: now_ft - 1_000,
                expires_at_ft: now_ft + 1_000_000_000,
                skills_granted: BTreeMap::from([(3300, 4), (3301, 3), (3302, 3)]),
            },
        );
        // Expired expert system (expires_at_ft == now_ft): must NOT apply
        records.insert(
            60002_i64,
            ExpertSystemRecord {
                type_id: 60002,
                inserted_at_ft: now_ft - 2_000,
                expires_at_ft: now_ft,
                skills_granted: BTreeMap::from([(3300, 5), (3303, 5)]),
            },
        );
        snap.node_graph_state.expert_systems.insert(char_id, records.clone());
    });

    let levels = ctx.character_skill_levels(char_id);
    assert_eq!(levels.get(&3300), Some(&4));
    assert_eq!(levels.get(&3301), Some(&4));
    assert_eq!(levels.get(&3302), Some(&3));
    assert_eq!(levels.get(&3303), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn module_reactivation_delay_tracks_system_sim_clock_and_cross_system_fallback() {
    let ctx = edge_ctx(1_750_000_000);
    let char_id = 90_000_001;
    let ship_id = 200_000_901;
    let mod_id = 200_000_902;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = 30_000_142;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            make_item(ship_id, 587, char_id, 30_000_142, InventoryFlag::None),
        );
        snap.items.insert(
            mod_id,
            make_item(mod_id, 90001, char_id, ship_id, InventoryFlag::HiSlot0),
        );
    });
    let _ = ctx.systems.get_or_spawn(30_000_142);

    // Zero/negative delay is a no-op
    ctx.record_module_reactivation_delay(ship_id, mod_id, 0.0);
    ctx.record_module_reactivation_delay(ship_id, mod_id, -2.0);
    assert!(!ctx.is_module_in_reactivation_delay(ship_id, mod_id));

    // Record 20s delay; shorter follow-up delay preserves longer remaining delay
    ctx.record_module_reactivation_delay(ship_id, mod_id, 20.0);
    ctx.record_module_reactivation_delay(ship_id, mod_id, 5.0);
    assert!(ctx.is_module_in_reactivation_delay(ship_id, mod_id));

    // Advance 10s without sim clock rebase -> still 10s left (does not emit DoSimClockRebase)
    let mut rx = ctx.notify_tx.subscribe();
    ctx.advance_secs_without_sim_clock_rebase(10);
    assert!(ctx.is_module_in_reactivation_delay(ship_id, mod_id));
    while let Ok((_, notif)) = rx.try_recv() {
        assert_ne!(
            notif.event, "DoSimClockRebase",
            "advance_secs_without_sim_clock_rebase must not emit DoSimClockRebase"
        );
    }

    // Move ship into a different system (entry.solar_system_id != Some(30_000_144)) -> wall fallback still tracks remaining 10s
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().location_id = 30_000_144;
    });
    assert!(ctx.is_module_in_reactivation_delay(ship_id, mod_id));

    // Advance another 11s -> total 21s elapsed > 20s -> delay expired
    ctx.advance_secs_without_sim_clock_rebase(11);
    assert!(!ctx.is_module_in_reactivation_delay(ship_id, mod_id));
}

#[test]
fn advance_skill_queues_edges_alpha_cap_omega_lapse_and_no_ops() {
    let base = 1_750_000_000;
    let ctx = edge_ctx(base);
    let char_id = 90_000_001;
    let alt_char_id = 90_000_002;
    let user_id = ctx
        .db
        .with_snapshot(|s| s.characters[&char_id].user_id);

    // Zero, negative, NaN elapsed_secs and empty queues are clean no-ops
    ctx.advance_skill_queues(0.0);
    ctx.advance_skill_queues(-10.0);
    ctx.advance_skill_queues(f64::NAN);

    // Paused queue character is skipped even with queue items present
    ctx.db.with_mut_snapshot(|snap| {
        snap.paused_skill_queues.insert(char_id);
        snap.set_skill_queue(
            char_id,
            vec![SkillQueueEntry {
                type_id: 3300,
                target_level: 1,
                start_sp: 0.0,
                end_sp: 250.0,
                duration_seconds: 500.0,
                started_at_unix: Some(base),
            }],
        );
    });
    let sp_before = ctx.db.with_snapshot(|s| s.characters[&char_id].skill_points);
    ctx.advance_secs_without_sim_clock_rebase(120);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.characters[&char_id].skill_points),
        sp_before
    );

    // Unpause, set Alpha with >= 5_000_000 SP -> pauses immediately & emits OnSkillQueuePausedServer
    ctx.db
        .acquire_online_lock(user_id, 9_001, Some(char_id), true, base)
        .unwrap();
    ctx.pending_notifications.write().unwrap().clear();
    ctx.db.with_mut_snapshot(|snap| {
        snap.paused_skill_queues.remove(&char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.clone_grade = 1;
        ch.skill_points = 5_000_000.0;
    });
    ctx.advance_secs_without_sim_clock_rebase(60);
    assert!(ctx
        .db
        .with_snapshot(|s| s.paused_skill_queues.contains(&char_id)));
    let events: Vec<String> = ctx
        .pending_notifications
        .read()
        .unwrap()
        .get(&char_id)
        .map(|v| v.iter().map(|n| n.event.clone()).collect())
        .unwrap_or_default();
    assert!(events.contains(&"OnSkillQueuePausedServer".to_string()));

    // Omega lapse mid-interval: expires at base + 100 while advancing 300s
    // Both char_id and alt_char_id on user_id downgrade clone_grade to 1 and pause
    let ctx2 = edge_ctx(base);
    ctx2.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2;
            ch.skill_points = 10_000.0;
        }
        let mut alt = snap.characters[&char_id].clone();
        alt.character_id = alt_char_id;
        alt.user_id = user_id;
        alt.clone_grade = 2;
        snap.characters.insert(alt_char_id, alt);

        snap.cluster_and_runtime
            .omega_subscriptions
            .insert(user_id, base + 100);
        let identity_note = serde_json::json!({
            "plex_balances": {},
            "omega_subscriptions": { user_id.to_string(): base + 100 },
            "user_emails": {},
            "user_tags": {},
            "accepted_agreements": {},
            "redeemed_codes": [],
            "user_entitlements": {},
            "payment_tokens": {},
            "billing_schedules": {}
        })
        .to_string();
        snap.owner_notes.insert(
            -8_500_000_000_000,
            OwnerNoteRecord {
                note_id: -8_500_000_000_000,
                character_id: -85,
                item_id: 0,
                label: "quasar_identity".into(),
                note: identity_note,
                timestamp_unix: base,
            },
        );
        snap.set_skill_queue(
            char_id,
            vec![SkillQueueEntry {
                type_id: 3300,
                target_level: 3,
                start_sp: 0.0,
                end_sp: 8_000.0,
                duration_seconds: 1000.0,
                started_at_unix: Some(base),
            }],
        );
    });
    ctx2.advance_secs_without_sim_clock_rebase(300);
    ctx2.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].clone_grade, 1);
        assert_eq!(snap.characters[&alt_char_id].clone_grade, 1);
        assert!(snap.paused_skill_queues.contains(&char_id));
        assert!(snap.paused_skill_queues.contains(&alt_char_id));
        // Only trained ~100s (not 300s) before Omega lapsed
        let gained = snap.characters[&char_id].skill_points - 10_000.0;
        assert!(gained > 0.0 && gained < 2_000.0, "gained={gained}");
    });
}

#[test]
fn get_or_rebuild_ship_fitting_cache_drones_structure_and_auto_offline() {
    let ctx = edge_ctx(1_750_000_000);
    let char_id = 90_000_001;
    let ship_id = 200_000_910;
    let hi_mod_id = 200_000_911;
    let drone_id = 200_000_912;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            make_item(ship_id, 587, char_id, 60_003_760, InventoryFlag::Hangar),
        );
        // Over-CPU module (needs 9999 CPU on Rifter 120 CPU) will auto-offline during rebuild
        snap.items.insert(
            hi_mod_id,
            make_item(hi_mod_id, 90001, char_id, ship_id, InventoryFlag::HiSlot0),
        );
        snap.module_online_states.insert(hi_mod_id, true);
        snap.module_active_states.insert(hi_mod_id);
    });

    // Active vs abandoned space drones + avoiding duplicate drone_item_id
    ctx.systems
        .wake_for_drone_seed(30_000_142)
        .upsert_active_drones_sync(
            vec![
                DroneSpaceState {
                ball_id: 9_001,
                drone_item_id: drone_id,
                type_id: 2454,
                group_id: 100,
                owner_char_id: char_id,
                original_owner_char_id: char_id,
                parent_ship_id: ship_id,
                solar_system_id: 30_000_142,
                target_id: None,
                activity_state: 0,
                assist_char_id: None,
                guard_char_id: None,
                is_abandoned: false,
                is_sentry: false,
                bandwidth_used: 5.0,
                max_velocity: 1000.0,
                optimal_range: 5000.0,
                damage_vector: DamageVector::default(),
                shield_repair_amount: 0.0,
                armor_repair_amount: 0.0,
                hull_repair_amount: 0.0,
                web_speed_factor: 1.0,
                neut_amount: 0.0,
                ecm_strength: 0.0,
                tp_sig_bonus_pct: 0.0,
            },
            DroneSpaceState {
                ball_id: 9_002,
                drone_item_id: 200_000_913,
                type_id: 2454,
                group_id: 100,
                owner_char_id: char_id,
                original_owner_char_id: char_id,
                parent_ship_id: ship_id,
                solar_system_id: 30_000_142,
                target_id: None,
                activity_state: 0,
                assist_char_id: None,
                guard_char_id: None,
                is_abandoned: true,
                is_sentry: false,
                bandwidth_used: 5.0,
                max_velocity: 1000.0,
                optimal_range: 5000.0,
                damage_vector: DamageVector::default(),
                shield_repair_amount: 0.0,
                armor_repair_amount: 0.0,
                hull_repair_amount: 0.0,
                web_speed_factor: 1.0,
                neut_amount: 0.0,
                ecm_strength: 0.0,
                tp_sig_bonus_pct: 0.0,
            },
        ],
            false,
        )
        .expect("seed_active_drones");

    let fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    // Over-CPU module was auto-offlined & deactivated in snapshot
    assert_eq!(
        fit.modules[&hi_mod_id].state,
        eve_dogma::ModuleState::Offline
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.module_online_states.get(&hi_mod_id), Some(&false));
        assert!(!s.module_active_states.contains(&hi_mod_id));
    });
    // Non-abandoned drone added by both item_id and ball_id; abandoned drone excluded
    assert!(fit.drones.iter().any(|&(id, _)| id == drone_id));
    assert!(fit.drones.iter().any(|&(id, _)| id == 9_001));
    assert!(!fit.drones.iter().any(|&(id, _)| id == 9_002));

    // Cache hit with booster item change triggers rebuild
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            200_000_920,
            make_item(200_000_920, 90002, char_id, char_id, InventoryFlag::Booster),
        );
    });
    let rebuilt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).unwrap();
    assert_eq!(rebuilt.boosters, vec![90002]);

    // Structure fallback: Upwell structure owned by corp resolves for authorized corp/controller
    // even when owner_id != char_id, while non-corp outsiders are rejected (#1782).
    let struct_id = 1_000_555_001;
    let struct_corp = 98_000_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            struct_id,
            make_item(struct_id, 587, struct_corp, 30_000_142, InventoryFlag::None),
        );
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 587,
                owner_corp_id: struct_corp,
                solar_system_id: 30_000_142,
                name: "TestCitadel".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 1000.0,
                armor_hp: 1000.0,
                hull_hp: 1000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let err = ctx
        .get_or_rebuild_ship_fitting(char_id, struct_id)
        .expect_err("unrelated outsider must not access corp-owned structure fit");
    assert_eq!(err.code, "ShipNotFound");

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = struct_corp;
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        snap.corporations.insert(struct_corp, corp);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = struct_corp;
        }
    });
    let sfit = ctx.get_or_rebuild_ship_fitting(char_id, struct_id).unwrap();
    assert_eq!(sfit.ship.item_id, struct_id);

    ctx.invalidate_ship_fitting(struct_id);
    assert!(!ctx.ship_fittings.read().unwrap().contains_key(&struct_id));
}

// Cross-layer TiDi / invuln / sim-clock integration tests live in
// `crate::services::space_destiny_commands_and_tether_unit_tests::tidi_sim_clock_integration_tests`.

#[tokio::test]
async fn rpc_rate_budget_default_enabled_and_test_disable_toggle() {
    use eve_machonet::{service_roles, SessionState};
    let edge_default = edge_ctx(1_750_000_000);
    assert_eq!(edge_default.rpc_rate_limit_policy(), RpcRateLimitPolicy::Default);
    let default_server = ServerContext::new();
    assert_eq!(default_server.rpc_rate_limit_policy(), RpcRateLimitPolicy::Default);

    let ctx_a = crate::router::TestContext::from_server(edge_default);
    let ctx_b = crate::router::TestContext::new();
    assert!(!ctx_a.is_rpc_rate_budget_disabled());
    assert!(!ctx_b.is_rpc_rate_budget_disabled());
    assert_eq!(ctx_b.rpc_rate_limit_policy(), RpcRateLimitPolicy::Default);

    let t0 = std::time::Instant::now();
    let sid_unit = 9_501_u64;
    let burst = RPC_RATE_BURST_TOKENS as usize;
    for i in 0..burst {
        assert!(
            ctx_a.try_consume_rpc_token_at(sid_unit, t0, false),
            "default context must allow burst token {i}"
        );
        assert!(
            ctx_b.try_consume_rpc_token_at(sid_unit, t0, false),
            "default TestContext::new() must allow burst token {i}"
        );
    }
    assert!(
        !ctx_a.try_consume_rpc_token_at(sid_unit, t0, false),
        "default edge_ctx must reject token consumption past burst"
    );
    assert!(
        !ctx_b.try_consume_rpc_token_at(sid_unit, t0, false),
        "default TestContext::new() must reject token consumption past burst"
    );

    let char_id = 90_000_001_i64;
    let make_sess = |ctx: &ServerContext, session_id: u64| {
        let (uid, corp_id, sol_id, station_id, ship_id) = ctx.db.with_snapshot(|snap| {
            let ch = &snap.characters[&char_id];
            (
                ch.user_id,
                ch.corporation_id,
                ch.solar_system_id,
                ch.station_id,
                ch.active_ship_id,
            )
        });
        let mut s = SessionState {
            session_id,
            user_id: Some(uid),
            character_id: Some(char_id),
            corporation_id: Some(corp_id),
            solar_system_id: Some(sol_id),
            station_id,
            ship_id: Some(ship_id),
            role: service_roles::ROLE_PLAYER,
            ..Default::default()
        };
        ctx.sync_session(&mut s);
        s
    };

    let kw = HashMap::new();
    let mut sess_a = make_sess(&ctx_a, 9_502);
    let mut saw_rate_limited = false;
    for _ in 0..(burst + 150) {
        if let Err(err) = ctx_a
            .dispatch_rpc(&mut sess_a, "account", None, "GetCashBalance", &[], &kw, None)
            .await
        {
            assert_eq!(err.code, "RateLimited");
            saw_rate_limited = true;
            break;
        }
    }
    assert!(saw_rate_limited, "default edge_ctx must enforce RateLimited in dispatch_rpc");

    let mut sess_b = make_sess(&ctx_b, 9_503);
    let mut saw_rate_limited_b = false;
    for _ in 0..(burst + 150) {
        if let Err(err) = ctx_b
            .dispatch_rpc(&mut sess_b, "account", None, "GetCashBalance", &[], &kw, None)
            .await
        {
            assert_eq!(err.code, "RateLimited");
            saw_rate_limited_b = true;
            break;
        }
    }
    assert!(saw_rate_limited_b, "default TestContext::new() must enforce RateLimited in dispatch_rpc");

    // Construction-time Unlimited TestContexts bypass rate budgeting without inserting buckets.
    let ctx_unlim = crate::router::TestContext::new_with_rpc_rate_budget_disabled();
    let ctx_unlim_sde = crate::router::TestContext::with_sde_and_repository_rate_budget_disabled(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    assert!(ctx_unlim.is_rpc_rate_budget_disabled());
    assert!(ctx_unlim_sde.is_rpc_rate_budget_disabled());
    assert_eq!(ctx_unlim.rpc_rate_limit_policy(), RpcRateLimitPolicy::Unlimited);
    assert_eq!(ctx_unlim_sde.rpc_rate_limit_policy(), RpcRateLimitPolicy::Unlimited);
    assert_eq!(ctx_unlim.rpc_rate_bucket_count(), 0);
    assert_eq!(ctx_unlim_sde.rpc_rate_bucket_count(), 0);

    for i in 0..(burst + 100) {
        assert!(
            ctx_unlim.try_consume_rpc_token_at(sid_unit, t0, false),
            "unlimited TestContext must allow token {i} past burst"
        );
        assert!(
            ctx_unlim_sde.try_consume_rpc_token_at(9_599, t0, false),
            "unlimited with_sde TestContext must allow token {i} past burst"
        );
    }
    assert_eq!(
        ctx_unlim.rpc_rate_bucket_count(),
        0,
        "Unlimited policy must not allocate or insert rate buckets"
    );
    assert_eq!(
        ctx_unlim_sde.rpc_rate_bucket_count(),
        0,
        "Unlimited policy must not allocate or insert rate buckets"
    );

    let mut sess_unlim = make_sess(&ctx_unlim, 9_504);
    for _ in 0..(burst + 50) {
        ctx_unlim
            .dispatch_rpc(&mut sess_unlim, "account", None, "GetCashBalance", &[], &kw, None)
            .await
            .expect("Unlimited TestContext must allow dispatch_rpc beyond burst");
    }
    assert_eq!(ctx_unlim.rpc_rate_bucket_count(), 0);

    // Weak downgrade/upgrade preserves the immutable Unlimited policy and bypasses buckets.
    let upgraded = ctx_unlim.downgrade().upgrade().expect("upgrade ServerContext");
    assert_eq!(upgraded.rpc_rate_limit_policy(), RpcRateLimitPolicy::Unlimited);
    assert!(upgraded.try_consume_rpc_token_at(sid_unit, t0, false));
    assert_eq!(upgraded.rpc_rate_bucket_count(), 0);
    upgraded
        .dispatch_rpc(&mut sess_unlim, "account", None, "GetCashBalance", &[], &kw, None)
        .await
        .expect("upgraded Weak ServerContext must preserve Unlimited rate policy");

    let upgraded_sde = ctx_unlim_sde
        .downgrade()
        .upgrade()
        .expect("upgrade sde ServerContext");
    assert_eq!(upgraded_sde.rpc_rate_limit_policy(), RpcRateLimitPolicy::Unlimited);
    assert!(upgraded_sde.try_consume_rpc_token_at(9_600, t0, false));
    assert_eq!(upgraded_sde.rpc_rate_bucket_count(), 0);

    // Sibling default TestContext constructed alongside Unlimited remains strictly rate-limited.
    let ctx_sibling_default = crate::router::TestContext::new();
    let ctx_explicit_default =
        crate::router::TestContext::new_with_rpc_rate_limit_policy(RpcRateLimitPolicy::Default);
    let ctx_sde_default = crate::router::TestContext::with_sde_and_repository_rate_limit(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
        RpcRateLimitPolicy::Default,
    );
    assert!(!ctx_sibling_default.is_rpc_rate_budget_disabled());
    assert!(!ctx_explicit_default.is_rpc_rate_budget_disabled());
    assert!(!ctx_sde_default.is_rpc_rate_budget_disabled());
    assert_eq!(ctx_sibling_default.rpc_rate_limit_policy(), RpcRateLimitPolicy::Default);
    assert_eq!(ctx_explicit_default.rpc_rate_limit_policy(), RpcRateLimitPolicy::Default);
    assert_eq!(ctx_sde_default.rpc_rate_limit_policy(), RpcRateLimitPolicy::Default);
    for _ in 0..burst {
        assert!(ctx_sibling_default.try_consume_rpc_token_at(sid_unit, t0, false));
    }
    assert!(!ctx_sibling_default.try_consume_rpc_token_at(sid_unit, t0, false));
}

#[test]
fn fit_resolves_structure_record_without_items_entry_and_isolates_docked_hangar_items() {
    let ctx = edge_ctx(1_750_000_000);
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let sys_id = 30_000_142_u32;
    let struct_id = 1_000_782_001_i64;
    let hi_mod_id = 200_782_010_i64;
    let manager_hi_mod_id = 200_782_014_i64;
    let rig_mod_id = 200_782_011_i64;
    let svc_online_id = 200_782_012_i64;
    let svc_offline_id = 200_782_013_i64;
    let fighter_bay_standup_id = 200_782_015_i64;
    let extra_med_mod_id = 200_782_016_i64;
    let manager_char_id = 90_000_077_i64;
    let outsider_id = 90_000_088_i64;
    let hangar_drone_id = 200_782_020_i64;
    let hangar_mod_id = 200_782_021_i64;
    let core_id = 200_782_022_i64;
    let corp_sag_id = 200_782_023_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
            ch.active_ship_id = struct_id;
        }
        // Seed unrelated outsider character in a different corp.
        let mut outsider = snap.characters.get(&char_id).cloned().unwrap();
        outsider.character_id = outsider_id;
        outsider.corporation_id = 98_999_999;
        outsider.active_ship_id = 0;
        snap.characters.insert(outsider_id, outsider);

        // Seed Upwell structure ONLY in `snap.structures` (no `snap.items` row).
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "StructureOnlyCitadel".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        // Fitted Standup hi-slot weapons (corp-owned + another manager's personal item), rig, and services.
        snap.items.insert(
            hi_mod_id,
            make_item(hi_mod_id, 35_926, corp_id, struct_id, InventoryFlag::HiSlot0),
        );
        snap.items.insert(
            manager_hi_mod_id,
            make_item(manager_hi_mod_id, 35_926, manager_char_id, struct_id, InventoryFlag::HiSlot1),
        );
        snap.items.insert(
            rig_mod_id,
            make_item(rig_mod_id, 37_148, corp_id, struct_id, InventoryFlag::RigSlot0),
        );
        snap.items.insert(
            svc_online_id,
            make_item(svc_online_id, 35_892, corp_id, struct_id, InventoryFlag::ServiceSlot0),
        );
        snap.items.insert(
            svc_offline_id,
            make_item(svc_offline_id, 35_894, corp_id, struct_id, InventoryFlag::ServiceSlot1),
        );
        snap.module_online_states.insert(hi_mod_id, true);
        snap.module_online_states.insert(manager_hi_mod_id, true);
        snap.module_online_states.insert(rig_mod_id, false);
        snap.module_online_states.insert(svc_online_id, true);
        snap.module_online_states.insert(svc_offline_id, false);

        // Non-fitting items at `location_id = struct_id` (docked Hangar / QuantumCore / CorpSAG1 /
        // Standup module stored in FighterBay) must never enter `fit.modules` or `fit.drones`.
        snap.items.insert(
            fighter_bay_standup_id,
            make_item(fighter_bay_standup_id, 35_926, corp_id, struct_id, InventoryFlag::FighterBay),
        );
        snap.items.insert(
            hangar_drone_id,
            make_item(hangar_drone_id, 2454, char_id, struct_id, InventoryFlag::Hangar),
        );
        snap.items.insert(
            hangar_mod_id,
            make_item(hangar_mod_id, 2889, char_id, struct_id, InventoryFlag::Hangar),
        );
        snap.items.insert(
            core_id,
            make_item(core_id, 56_201, corp_id, struct_id, InventoryFlag::QuantumCoreRoom),
        );
        snap.items.insert(
            corp_sag_id,
            make_item(corp_sag_id, 34, corp_id, struct_id, InventoryFlag::CorpSAG1),
        );
    });

    let outsider_err = ctx
        .get_or_rebuild_ship_fitting(outsider_id, struct_id)
        .expect_err("outsider must not resolve structure-only fit");
    assert_eq!(outsider_err.code, "ShipNotFound");

    let fit = ctx
        .get_or_rebuild_ship_fitting(char_id, struct_id)
        .expect("structure-only Upwell hull must resolve in ctx.fit");
    assert_eq!(fit.ship.item_id, struct_id);
    assert_eq!(fit.ship.type_id, 35_832);
    assert_eq!(fit.modules.len(), 5);
    assert!(!fit.modules.contains_key(&fighter_bay_standup_id));
    assert_eq!(
        fit.modules.get(&hi_mod_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Online)
    );
    assert_eq!(
        fit.modules.get(&manager_hi_mod_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Online)
    );
    assert_eq!(
        fit.modules.get(&rig_mod_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Online)
    );
    assert_eq!(
        fit.modules.get(&svc_online_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Online)
    );
    assert_eq!(
        fit.modules.get(&svc_offline_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Offline)
    );
    assert!(
        fit.drones.is_empty(),
        "docked Hangar drones must not leak into structure fit: {:?}",
        fit.drones
    );
    assert!(
        (fit.ship.get_attribute(eve_sde::attr_ids::HI_SLOTS, &ctx.sde) - 4.0).abs() < 1e-6
    );
    assert!(
        fit.ship.get_attribute(eve_sde::attr_ids::CPU_OUTPUT, &ctx.sde) >= 24_000.0
    );
    assert!(
        fit.ship.get_attribute(eve_sde::attr_ids::POWER_OUTPUT, &ctx.sde) >= 1_500_000.0
    );

    // Warm cache must detect snapshot module additions and online/offline state changes.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            extra_med_mod_id,
            make_item(extra_med_mod_id, 35_924, corp_id, struct_id, InventoryFlag::MedSlot0),
        );
        snap.module_online_states.insert(extra_med_mod_id, true);
        snap.module_online_states.insert(svc_online_id, false);
    });
    let refreshed = ctx
        .get_or_rebuild_ship_fitting(char_id, struct_id)
        .expect("warm cache must detect module/online changes");
    assert_eq!(refreshed.modules.len(), 6);
    assert_eq!(
        refreshed.modules.get(&svc_online_id).map(|m| m.state),
        Some(eve_dogma::ModuleState::Offline)
    );

    // Destroyed structures must still be rejected with ShipNotFound even when cached.
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&struct_id).unwrap().state = "Destroyed".into();
    });
    let err = ctx
        .get_or_rebuild_ship_fitting(char_id, struct_id)
        .expect_err("destroyed structure without items entry must fail");
    assert_eq!(err.code, "ShipNotFound");
}

#[test]
fn structure_fit_defense_acl_verifies_corp_membership_and_authoritative_alliances() {
    use crate::router::binding::binding_helpers::{
        AccessGroupRecord, StructureAccessProfile, ACL_ROLE_EXCLUDED, ACL_ROLE_MEMBER,
    };
    use std::collections::HashSet;

    let ctx = edge_ctx(1_750_000_000);
    let sys_id = 30_000_142_u32;
    let struct_id = 1_000_782_100_i64;
    let owner_corp_id = 98_782_001_i64;
    let unreg_owner_corp_id = 98_782_999_i64;
    let npc_owner_corp_id = 1_000_045_i64;
    let allowed_corp_id = 98_782_002_i64;
    let stale_unallied_corp_id = 98_782_003_i64;
    let real_allied_corp_id = 98_782_004_i64;
    let blocked_allied_corp_id = 98_782_005_i64;

    let allowed_ally_id = 99_782_001_i64;
    let blocked_ally_id = 99_782_002_i64;
    let group_id = 88_782_001_i64;
    let exclude_group_id = 88_782_002_i64;

    let excluded_owner_dir_id = 90_782_001_i64;
    let excluded_acl_member_id = 90_782_002_i64;
    let stale_ally_char_id = 90_782_003_i64;
    let real_ally_char_id = 90_782_004_i64;
    let blocked_ally_char_id = 90_782_005_i64;
    let owner_ceo_id = 90_782_000_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let base_char = snap.characters.values().next().cloned().expect("seed char");
        for (cid, corp_id, cached_ally) in [
            (owner_ceo_id, owner_corp_id, None),
            (excluded_owner_dir_id, owner_corp_id, None),
            (excluded_acl_member_id, allowed_corp_id, None),
            (stale_ally_char_id, stale_unallied_corp_id, Some(allowed_ally_id)),
            (real_ally_char_id, real_allied_corp_id, None),
            (blocked_ally_char_id, blocked_allied_corp_id, None),
        ] {
            let mut ch = base_char.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.corporation_id = corp_id;
            ch.alliance_id = cached_ally;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = 0;
            snap.characters.insert(cid, ch);
        }

        // Owner corp: CEO is member, `excluded_owner_dir_id` has director role entry but is NOT in `corp.members`.
        let mut owner_corp = eve_db::CorporationRecord::new(owner_corp_id, "Owner", "OWN", owner_ceo_id);
        owner_corp.members.insert(owner_ceo_id);
        owner_corp
            .member_roles
            .insert(excluded_owner_dir_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(owner_corp_id, owner_corp);

        // Allowed corp: `excluded_acl_member_id` claims `corporation_id = allowed_corp_id` but is NOT in `corp.members`.
        let allowed_corp = eve_db::CorporationRecord::new(allowed_corp_id, "Allowed", "ALLW", 90_782_090);
        snap.corporations.insert(allowed_corp_id, allowed_corp);

        // Corp with stale cached `alliance_id = Some(allowed_ally_id)` while absent from `snap.alliances`.
        let mut stale_corp =
            eve_db::CorporationRecord::new(stale_unallied_corp_id, "Stale", "STLE", stale_ally_char_id);
        stale_corp.members.insert(stale_ally_char_id);
        stale_corp.alliance_id = Some(allowed_ally_id);
        snap.corporations.insert(stale_unallied_corp_id, stale_corp);

        // Corp in `allowed_ally_id` via `snap.alliances` ONLY (cached `alliance_id` fields are `None`).
        let mut real_ally_corp =
            eve_db::CorporationRecord::new(real_allied_corp_id, "RealAlly", "RALY", real_ally_char_id);
        real_ally_corp.members.insert(real_ally_char_id);
        real_ally_corp.alliance_id = None;
        snap.corporations.insert(real_allied_corp_id, real_ally_corp);

        // Corp in `blocked_ally_id` via `snap.alliances` ONLY (cached `alliance_id` fields are `None`).
        let mut blocked_ally_corp = eve_db::CorporationRecord::new(
            blocked_allied_corp_id,
            "BlockedAlly",
            "BALY",
            blocked_ally_char_id,
        );
        blocked_ally_corp.members.insert(blocked_ally_char_id);
        blocked_ally_corp.alliance_id = None;
        snap.corporations.insert(blocked_allied_corp_id, blocked_ally_corp);

        snap.alliances.insert(
            allowed_ally_id,
            eve_db::AllianceRecord {
                alliance_id: allowed_ally_id,
                name: "Allowed Alliance".into(),
                short_name: "ALYA".into(),
                executor_corp_id: real_allied_corp_id,
                member_corp_ids: HashSet::from([real_allied_corp_id]),
            },
        );
        snap.alliances.insert(
            blocked_ally_id,
            eve_db::AllianceRecord {
                alliance_id: blocked_ally_id,
                name: "Blocked Alliance".into(),
                short_name: "ALYB".into(),
                executor_corp_id: blocked_allied_corp_id,
                member_corp_ids: HashSet::from([blocked_allied_corp_id]),
            },
        );

        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id,
                solar_system_id: sys_id,
                name: "DefenseAclFort".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                ..Default::default()
            },
        );

        let prof = StructureAccessProfile {
            profile_id: 782_001,
            owner_corp_id,
            blocked_alliances: HashSet::from([blocked_ally_id]),
            defense_allowed_characters: HashSet::from([blocked_ally_char_id]),
            defense_group_ids: HashSet::from([group_id]),
            ..Default::default()
        };
        let grp = AccessGroupRecord {
            group_id,
            owner_corp_id,
            members: HashMap::from([
                (allowed_corp_id, ACL_ROLE_MEMBER),
                (allowed_ally_id, ACL_ROLE_MEMBER),
            ]),
            ..Default::default()
        };
        let ext_json = serde_json::json!({
            "access_profiles": { struct_id.to_string(): prof },
            "profiles_by_id": { "782001": prof },
            "owner_groups": { group_id.to_string(): grp },
        })
        .to_string();
        snap.item_custom_names.insert(-7_700_001, ext_json);
    });

    // Excluded corp member cannot bypass owner-corp role or Defense ACL corp allow rules.
    assert_eq!(ctx.fit(excluded_owner_dir_id, struct_id).unwrap_err().code, "ShipNotFound");
    assert_eq!(ctx.fit(excluded_acl_member_id, struct_id).unwrap_err().code, "ShipNotFound");

    // Stale cached `alliance_id` on character and corporation cannot bypass Defense ACL allow rules.
    assert_eq!(ctx.fit(stale_ally_char_id, struct_id).unwrap_err().code, "ShipNotFound");

    // Authoritative `snap.alliances`-only allowed alliance succeeds even when cached fields are `None`.
    assert_eq!(ctx.fit(real_ally_char_id, struct_id).expect("snap.alliances allow").ship.item_id, struct_id);

    // Authoritative `snap.alliances`-only blocked alliance overrides `defense_allowed_characters`.
    assert_eq!(ctx.fit(blocked_ally_char_id, struct_id).unwrap_err().code, "ShipNotFound");

    // ACL-group `ACL_ROLE_EXCLUDED` on `snap.alliances`-only alliance also blocks even without `blocked_alliances`.
    ctx.db.with_mut_snapshot(|snap| {
        let prof = StructureAccessProfile {
            profile_id: 782_002,
            owner_corp_id,
            defense_allowed_characters: HashSet::from([blocked_ally_char_id]),
            defense_group_ids: HashSet::from([exclude_group_id]),
            ..Default::default()
        };
        let grp = AccessGroupRecord {
            group_id: exclude_group_id,
            owner_corp_id,
            members: HashMap::from([(blocked_ally_id, ACL_ROLE_EXCLUDED)]),
            ..Default::default()
        };
        let ext_json = serde_json::json!({
            "access_profiles": { struct_id.to_string(): prof },
            "profiles_by_id": { "782002": prof },
            "owner_groups": { exclude_group_id.to_string(): grp },
        })
        .to_string();
        snap.item_custom_names.insert(-7_700_001, ext_json);
    });
    assert_eq!(ctx.fit(blocked_ally_char_id, struct_id).unwrap_err().code, "ShipNotFound");

    // Unregistered or NPC `st.owner_corp_id` rejects Defense ACL evaluation entirely.
    for bad_owner in [npc_owner_corp_id, unreg_owner_corp_id] {
        ctx.db.with_mut_snapshot(|snap| {
            snap.structures.get_mut(&struct_id).unwrap().owner_corp_id = bad_owner;
            let prof = StructureAccessProfile {
                profile_id: 782_003,
                owner_corp_id: bad_owner,
                defense_allowed_characters: HashSet::from([real_ally_char_id]),
                ..Default::default()
            };
            let ext_json = serde_json::json!({
                "access_profiles": { struct_id.to_string(): prof },
                "profiles_by_id": { "782003": prof },
            })
            .to_string();
            snap.item_custom_names.insert(-7_700_001, ext_json);
        });
        assert_eq!(ctx.fit(real_ally_char_id, struct_id).unwrap_err().code, "ShipNotFound");
    }
}
