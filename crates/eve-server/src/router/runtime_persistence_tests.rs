//! Targeted persistence, cold-restart, and rollback rehydration tests for `#592`:
//! `ServerContext`, `SystemNpcRuntime`, and `PublicGatewayRouter` (`QuasarGateway`)
//! runtime state backed by durable SQLite snapshots (`service_state_blobs`,
//! `combat_crimewatch_state`, `quasar_state_blobs`, `system_checkpoint`).

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use eve_db::{InventoryFlag, InventoryItemRecord, SystemDynamicState, WorldRepository};
use eve_machonet::{service_roles::ROLE_PLAYER, SessionState};
use eve_proto::quasar::{EvePublicRequest, GoogleAny, TYPE_GOOGLEAPIS_PREFIX};
use eve_sde::SdeRegistry;

use super::context::{ActiveFighterSquadron, ActiveScannerProbe};
use super::{BoundObjectEntry, ServerContext};
use crate::router::session_transition::record_session_change_timer;
use crate::system_actor::actor_state_types::{ActiveMiningCycle, MiningKind};
use crate::system_actor::npc_tactical_state_types::{
    EncounterWaveDirector, ExtendedNpcEntity, ExtendedNpcWeaponRuntime, NpcCombatProfile,
};

const SAFETY_RED: i32 = 0;
const SAFETY_YELLOW: i32 = 1;

fn make_test_npc_entity(
    ball_id: i64,
    type_id: u32,
    solar_system_id: u32,
    archetype: &str,
) -> ExtendedNpcEntity {
    ExtendedNpcEntity {
        ball_id,
        type_id,
        faction_id: 500_027,
        archetype: archetype.to_string(),
        solar_system_id,
        spawn_group_id: 1,
        target_id: None,
        aggression_threat: std::collections::HashMap::new(),
        threat_table: std::collections::HashMap::new(),
        bounty_isk: 0.0,
        optimal_range: 15_000.0,
        orbit_range: 10_000.0,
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
        spawn_position: glam::DVec3::ZERO,
        sleeper_wh_class: 0,
        custom_cargo_loot: None,
    }
}

fn make_test_npc_weapon_runtime(npc_type_id: u32) -> ExtendedNpcWeaponRuntime {
    ExtendedNpcWeaponRuntime {
        npc_type_id,
        profile: NpcCombatProfile {
            bounty_isk: 0.0,
            max_velocity: 0.0,
            cruise_velocity: 0.0,
            orbit_range: 0.0,
            engagement_optimal_range: 0.0,
            total_nominal_dps: 0.0,
            nominal_damage_vector: eve_destiny::DamageVector::default(),
            turret: None,
            missile: None,
            is_synthetic_fallback: true,
        },
        uses_synthetic_legacy: true,
        baseline_damage_vector: eve_destiny::DamageVector::default(),
        baseline_optimal_range: 0.0,
        turret_cooldown_s: 3.0,
        missile_cooldown_s: 0.0,
    }
}

mod local_fighter_helpers {
    use super::{ActiveFighterSquadron, ServerContext};
    use crate::system_actor::{
        apply_checkpoint_entry_if_absent, collect_fighter_checkpoint_rows, FighterCheckpointEntry,
        FighterTestHelperOp, SystemFighterState,
    };
    use eve_db::sqlite_store::system_checkpoint::{
        current_unix_secs, load_all_checkpoints_for_kind, load_system_checkpoints,
        replace_system_checkpoints_for_kind, KIND_FIGHTERS,
    };
    use eve_sde::SolarSystemId;
    use std::collections::{HashMap, HashSet};

    fn read_cold_sqlite_states(
        ctx: &ServerContext,
        exclude_systems: &HashSet<SolarSystemId>,
    ) -> HashMap<SolarSystemId, SystemFighterState> {
        let mut out: HashMap<SolarSystemId, SystemFighterState> = HashMap::new();
        let rows = ctx
            .db
            .try_with_sqlite_conn(|c| {
                load_all_checkpoints_for_kind::<FighterCheckpointEntry>(c, KIND_FIGHTERS)
            })
            .and_then(Result::ok)
            .unwrap_or_default();
        for (sys_id, _, entry) in rows {
            if !exclude_systems.contains(&sys_id) {
                apply_checkpoint_entry_if_absent(
                    out.entry(sys_id).or_default(),
                    entry,
                    &HashMap::new(),
                );
            }
        }
        out
    }

    fn mutate_sqlite_system_state<R>(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        f: impl FnOnce(&mut SystemFighterState) -> R,
    ) -> Option<R> {
        ctx.db
            .with_sqlite_conn(|conn| {
                let rows =
                    load_system_checkpoints::<FighterCheckpointEntry>(conn, sys_id, KIND_FIGHTERS)
                        .unwrap_or_default();
                let mut state = SystemFighterState::default();
                for (_, entry) in rows {
                    apply_checkpoint_entry_if_absent(&mut state, entry, &HashMap::new());
                }
                let out = f(&mut state);
                let encoded = collect_fighter_checkpoint_rows(&state, &HashSet::new());
                replace_system_checkpoints_for_kind(
                    conn,
                    sys_id,
                    KIND_FIGHTERS,
                    &encoded,
                    current_unix_secs(),
                )?;
                Ok::<R, String>(out)
            })
            .ok()
    }

    fn query_all_systems<R>(
        ctx: &ServerContext,
        mut f: impl FnMut(SolarSystemId, &SystemFighterState) -> Option<R>,
    ) -> Option<R> {
        let handles = ctx.systems.active_system_handles();
        let mut live = HashSet::with_capacity(handles.len());
        for (sys_id, h) in handles {
            let _ = ctx.systems.ensure_live_fighters_hydrated_sync(sys_id, &h);
            live.insert(sys_id);
            if let Some(res) = f(sys_id, &h.view().fighters) {
                return Some(res);
            }
        }
        read_cold_sqlite_states(ctx, &live)
            .into_iter()
            .find_map(|(sid, st)| f(sid, &st))
    }

    fn set_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        op: FighterTestHelperOp,
        cold_fn: impl FnOnce(&mut SystemFighterState),
    ) {
        if let Some(h) = ctx.systems.get_handle(sys_id) {
            let _ = h.test_helper_fighter_op_sync(op);
        } else {
            let _ = mutate_sqlite_system_state(ctx, sys_id, cold_fn);
        }
    }

    fn clear_all_systems_part(
        ctx: &ServerContext,
        make_op: fn() -> FighterTestHelperOp,
        clear_fn: fn(&mut SystemFighterState),
    ) {
        let handles = ctx.systems.active_system_handles();
        let mut live = HashSet::with_capacity(handles.len());
        for (sys_id, h) in handles {
            live.insert(sys_id);
            let _ = h.test_helper_fighter_op_sync(make_op());
            let _ = ctx.systems.flush_system_fighter_checkpoint_sync(sys_id);
        }
        for sys_id in read_cold_sqlite_states(ctx, &live).into_keys() {
            let _ = mutate_sqlite_system_state(ctx, sys_id, clear_fn);
        }
    }

    pub fn insert_active_fighter_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        fighter_id: i64,
        squadron: ActiveFighterSquadron,
    ) {
        let sq = squadron.clone();
        set_in_system(
            ctx,
            sys_id,
            FighterTestHelperOp::InsertActive(fighter_id, squadron),
            |st| {
                st.active_fighters.insert(fighter_id, sq);
            },
        );
    }

    pub fn insert_active_fighter(
        ctx: &ServerContext,
        fighter_id: i64,
        squadron: ActiveFighterSquadron,
    ) {
        let sys_id = ctx.systems.resolve_fighter_entity_system_id(&[
            squadron.item_id,
            squadron.ball_id,
            fighter_id,
            squadron.parent_ship_id,
        ]);
        insert_active_fighter_in_system(ctx, sys_id, fighter_id, squadron);
    }

    pub fn active_fighter(ctx: &ServerContext, fighter_id: i64) -> Option<ActiveFighterSquadron> {
        query_all_systems(ctx, |_, fg| fg.active_fighters.get(&fighter_id).cloned())
    }

    pub fn clear_active_fighters(ctx: &ServerContext) {
        clear_all_systems_part(
            ctx,
            || FighterTestHelperOp::ClearAllActive,
            |st| st.active_fighters.clear(),
        );
    }

    pub fn loaded_fighter_in_tube(
        ctx: &ServerContext,
        ship_id: i64,
        tube_index: usize,
    ) -> Option<i64> {
        query_all_systems(ctx, |_, fg| {
            fg.tube_loads.get(&(ship_id, tube_index)).map(|&(fid, _)| fid)
        })
    }

    pub fn set_fighter_tube_load_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        ship_id: i64,
        tube_index: usize,
        fighter_item_id: i64,
    ) {
        let ftype = ctx
            .db
            .with_snapshot(|snap| snap.items.get(&fighter_item_id).map(|it| it.type_id))
            .unwrap_or(0);
        set_in_system(
            ctx,
            sys_id,
            FighterTestHelperOp::SetTubeLoad(ship_id, tube_index, fighter_item_id, ftype),
            |st| {
                st.tube_loads
                    .insert((ship_id, tube_index), (fighter_item_id, ftype));
            },
        );
    }

    pub fn set_fighter_tube_load(
        ctx: &ServerContext,
        ship_id: i64,
        tube_index: usize,
        fighter_item_id: i64,
    ) {
        set_fighter_tube_load_in_system(
            ctx,
            ctx.systems
                .resolve_fighter_entity_system_id(&[ship_id, fighter_item_id]),
            ship_id,
            tube_index,
            fighter_item_id,
        );
    }

    pub fn clear_all_fighter_tubes(ctx: &ServerContext) {
        clear_all_systems_part(
            ctx,
            || FighterTestHelperOp::ClearAllTubes,
            |st| st.tube_loads.clear(),
        );
    }

    pub fn fighter_ability_cooldown(
        ctx: &ServerContext,
        fighter_id: i64,
        slot_id: u32,
    ) -> Option<u64> {
        query_all_systems(ctx, |_, fg| {
            fg.cooldown_state.get(&(fighter_id, slot_id)).copied()
        })
    }

    pub fn set_fighter_ability_cooldown_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        fighter_id: i64,
        slot_id: u32,
        ready_at_unix: u64,
    ) {
        set_in_system(
            ctx,
            sys_id,
            FighterTestHelperOp::SetCooldown(fighter_id, slot_id, ready_at_unix),
            |st| {
                st.cooldown_state
                    .insert((fighter_id, slot_id), ready_at_unix);
            },
        );
    }

    pub fn set_fighter_ability_cooldown(
        ctx: &ServerContext,
        fighter_id: i64,
        slot_id: u32,
        ready_at_unix: u64,
    ) {
        set_fighter_ability_cooldown_in_system(
            ctx,
            ctx.systems.resolve_fighter_entity_system_id(&[fighter_id]),
            fighter_id,
            slot_id,
            ready_at_unix,
        );
    }

    pub fn clear_all_fighter_cooldowns(ctx: &ServerContext) {
        clear_all_systems_part(
            ctx,
            || FighterTestHelperOp::ClearAllCooldowns,
            |st| st.cooldown_state.clear(),
        );
    }

    pub fn fighter_ability_charges_used(
        ctx: &ServerContext,
        fighter_id: i64,
        slot_id: u32,
    ) -> Option<u32> {
        query_all_systems(ctx, |_, fg| {
            fg.charge_state.get(&(fighter_id, slot_id)).copied()
        })
    }

    pub fn set_fighter_ability_charges_used_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        fighter_id: i64,
        slot_id: u32,
        used: u32,
    ) {
        set_in_system(
            ctx,
            sys_id,
            FighterTestHelperOp::SetCharge(fighter_id, slot_id, used),
            |st| {
                st.charge_state.insert((fighter_id, slot_id), used);
            },
        );
    }

    pub fn set_fighter_ability_charges_used(
        ctx: &ServerContext,
        fighter_id: i64,
        slot_id: u32,
        used: u32,
    ) {
        set_fighter_ability_charges_used_in_system(
            ctx,
            ctx.systems.resolve_fighter_entity_system_id(&[fighter_id]),
            fighter_id,
            slot_id,
            used,
        );
    }

    pub fn clear_all_fighter_charges(ctx: &ServerContext) {
        clear_all_systems_part(
            ctx,
            || FighterTestHelperOp::ClearAllCharges,
            |st| st.charge_state.clear(),
        );
    }

    pub fn set_fighter_unit_damage_accum_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        fighter_ball_id: i64,
        damage: f64,
    ) {
        set_in_system(
            ctx,
            sys_id,
            FighterTestHelperOp::SetDamageAccum(fighter_ball_id, damage),
            |st| {
                st.unit_damage_accum.insert(fighter_ball_id, damage);
            },
        );
    }

    pub fn set_fighter_tube_rearm_until_in_system(
        ctx: &ServerContext,
        sys_id: SolarSystemId,
        ship_id: i64,
        tube_index: usize,
        ready_at_unix: u64,
    ) {
        set_in_system(
            ctx,
            sys_id,
            FighterTestHelperOp::SetTubeRearm(ship_id, tube_index, ready_at_unix),
            |st| {
                st.tube_rearm_until
                    .insert((ship_id, tube_index), ready_at_unix);
            },
        );
    }

    pub fn clear_all_fighter_state(ctx: &ServerContext) {
        clear_all_systems_part(
            ctx,
            || FighterTestHelperOp::ClearAllState,
            |st| st.clear_all(),
        );
    }
}

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "evomu_{prefix}_{}_{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn shared_sde() -> Arc<SdeRegistry> {
    Arc::clone(SHARED_SDE.get_or_init(|| {
        Arc::new(
            SdeRegistry::open(&SdeRegistry::default_db_path())
                .expect("default SDE must open for runtime persistence tests"),
        )
    }))
}

fn make_quasar_session(cid: i64, uid: u64) -> SessionState {
    let mut s = SessionState::new(77);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(98_000_001);
    s.solar_system_id = Some(30_000_142);
    s.role = ROLE_PLAYER;
    s
}

fn make_public_req(type_name: &str, value: Vec<u8>) -> EvePublicRequest {
    EvePublicRequest {
        issued: None,
        correlation_uuid: vec![1, 2, 3, 4],
        payload: Some(GoogleAny {
            type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"),
            value,
        }),
        external_origin: "test".into(),
        application_instance_uuid: vec![9, 9, 9],
        authoritative_context: None,
        trace_context: None,
    }
}

#[tokio::test]
async fn sqlite_restart_preserves_server_context_combat_and_quasar_runtime_state() {
    let dir = TempTestDir::new("restart_592");
    let db_path = dir.path().join("world_restart_592.sqlite");
    let sde = shared_sde();

    let cid = 90_000_777i64;
    let probe_id = 710_000_001i64;
    let fighter_id = 720_000_001i64;
    let ship_id = 100_000_777i64;
    let mod_id = 100_000_888i64;
    let sys_id = 30_000_142u32;

    // ------------------------------------------------------------------
    // Boot 1: mutate gameplay runtime state across all three subsystems
    // ------------------------------------------------------------------
    {
        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite boot 1"));
        db.with_mut_snapshot(|snap| {
            snap.system_states
                .entry(sys_id)
                .or_insert_with(|| SystemDynamicState {
                    solar_system_id: sys_id,
                    ..Default::default()
                });
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 587,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let mut ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));

        // 1) ServerContext gameplay runtime state (#543 & #592)
        crate::probe_test_helpers::seed_probe(
            &ctx,
            ActiveScannerProbe {
                probe_id,
                probe_type_id: 30_013,
                owner_char_id: cid,
                ship_id,
                launcher_module_id: mod_id,
                solar_system_id: sys_id,
                position: [1_000.0, 2_000.0, 3_000.0],
                destination: [1_500.0, 2_000.0, 3_000.0],
                range_step: 4,
                scan_range_m: 16.0 * 149_597_870_700.0,
                base_sensor_strength: 40.0,
                max_flight_time_s: 3_600.0,
                launched_at_unix: 1_700_000_000,
                state: 1,
                warp_end_ft: Some(133_500_000_000_000_000),
            },
        );
        assert!(ctx.mark_signature_scanned(cid, sys_id, 55));
        ctx.record_character_scan_progress(cid, sys_id, "ABC-123", 0.75);
        local_fighter_helpers::insert_active_fighter(
            &ctx,
            fighter_id,
            ActiveFighterSquadron {
                ball_id: fighter_id,
                item_id: fighter_id,
                type_id: 23_057,
                owner_char_id: cid,
                parent_ship_id: ship_id,
                tube_index: 0,
                squadron_size: 9,
                target_id: Some(99_999),
                is_abandoned: false,
                mwd_active: true,
            },
        );
        local_fighter_helpers::set_fighter_ability_cooldown(&ctx, fighter_id, 1, 1_700_000_500);
        local_fighter_helpers::set_fighter_ability_charges_used(&ctx, fighter_id, 2, 6);
        local_fighter_helpers::set_fighter_tube_load(&ctx, ship_id, 0, fighter_id);
        ctx.record_module_reactivation_delay(ship_id, mod_id, 12.5);
        ctx.systems.get_or_spawn(sys_id).insert_mining_cycle_for_test(
            ActiveMiningCycle {
                char_id: cid,
                ship_id,
                module_id: mod_id,
                target_id: 88_888,
                solar_system_id: sys_id,
                kind: MiningKind::Asteroid,
                effect_name: "miningLaser".into(),
                cycle_start_ms: 1_700_000_000_000,
                duration_ms: 60_000,
            },
        );
        record_session_change_timer(&ctx, cid, 1_700_000_000, sys_id, 10, "undock");
        ctx.fleet_extras
            .lock()
            .unwrap()
            .fleet_names
            .insert(910_001, "Alpha Fleet".into());
        ctx.social_extras
            .lock()
            .unwrap()
            .delayed_local_speakers
            .insert(31_000_005.to_string(), [cid].into_iter().collect());

        // Transient handles/caches (must stay transient across restart)
        ctx.pending_notifications
            .write()
            .unwrap()
            .insert(cid, Vec::new());
        ctx.bound_objects.write().unwrap().insert(
            99_001,
            BoundObjectEntry {
                bound_id: 99_001,
                session_id: 77,
                user_id: 1,
                character_id: cid,
                service: "ship".into(),
                object_id: ship_id,
                oid_str: "99001".into(),
                ref_id: 0,
                is_simulated_stub: false,
            },
        );

        // 2) DB-owned bounty/sys-security/ESS & timer fields (#1541)
        db.with_mut_snapshot(|snap| {
            let cw = snap.combat_crimewatch_state.as_inner_mut();
            cw.crimewatch_timer_states
                .insert(cid, (1, 0, 1, 0, 0));
            cw.disapproval_flags.insert(cid, 1_700_000_900);
            cw.sec_status_transactions.insert(
                cid,
                vec![eve_db::PersistedSecStatusTransaction {
                    timestamp_unix: 1_700_000_010,
                    old_sec: 0.0,
                    new_sec: 0.25,
                    delta: 0.25,
                    reason: "NPC Pirate Bounty".into(),
                    solar_system_id: sys_id,
                    event_type_id: 378,
                    other_owner_id: None,
                    other_type_id: Some(17_641),
                }],
            );
            cw.player_bounty_pool.insert(cid, 50_000_000.0);
            cw.modified_system_securities.insert(sys_id, 0.85);
            cw.ess_reserve_unlocked_until
                .insert(sys_id, 1_700_009_000);
            cw.ess_reserve_bank_thefts
                .insert(sys_id, vec![(cid, 250_000.0, 1_700_008_000)]);
            cw.ess_main_bank_thefts
                .insert(sys_id, vec![(cid, 500_000.0, 1_700_008_500)]);
            cw.pending_bounty_ticks.insert((sys_id, cid), 125_000.0);
            cw.bounty_tick_next_flush_unix
                .insert((sys_id, cid), 1_700_001_200);
            cw.lance_caster_lock_until.insert(ship_id, 1_700_000_120);
            cw.lance_victim_debuff_until.insert(ship_id, 1_700_000_240);
            cw.tsb_self_penalty_until.insert(ship_id, 1_700_000_300);
            cw.record_destroyed_item_id(888_777_666);
        });
        ctx.db.with_mut_snapshot(|snap| {
            let st = snap.sp6_lifecycle.as_inner_mut();
            st.self_destructs.insert(
                ship_id,
                eve_db::SelfDestructPersistedEntry {
                    ship_id,
                    char_id: cid,
                    solar_system_id: sys_id,
                    started_unix: 1_700_000_000,
                    detonate_at_unix: 1_700_000_120,
                    sim_remaining_secs: Some(72.5),
                },
            );
            st.self_destruct_generations.insert(ship_id, 3);
        });
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .safety_levels
                .insert(cid, SAFETY_RED);
        });

        // 3) QuasarGateway & managers
        let q_sess = make_quasar_session(cid, 1);
        let rsp = ctx.quasar_gateway.handle_public_request(
            &q_sess,
            &make_public_req("eve.tag.api.RegisterRequest", Vec::new()),
            None,
            false,
            1_700_000_020,
        );
        assert_eq!(rsp.status_code, 200);

        ctx.quasar_gateway
            .set_server_hijack_mode(true, Some(503), Some(1.5));
        ctx.set_free_fast_checkout_plex(true);
        let _ = ctx.quasar_gateway.publish_notice(
            crate::quasar_gateway::NoticeScope::Character(cid as u32),
            GoogleAny {
                type_url: "type.googleapis.com/test.Notice".into(),
                value: vec![1],
            },
            1_700_000_010,
        );
        ctx.quasar_gateway
            .chat_moderation
            .mutes
            .write()
            .unwrap()
            .insert(cid as u32, (1_700_999_999, "spam".into()));
        ctx.quasar_gateway
            .chat_moderation
            .wormhole_speakers
            .write()
            .unwrap()
            .insert((31_000_005, cid as u32));
        ctx.quasar_gateway.chat_moderation.sync_to_db(&db);
        let mut custom_tpl = ctx
            .quasar_gateway
            .progression
            .daily_goals
            .templates
            .read()
            .unwrap()
            .first()
            .expect("default daily goal templates seeded from SDE")
            .clone();
        custom_tpl.uuid = [0xAB; 16];
        custom_tpl.name_message = "Persistent Custom Goal".into();
        custom_tpl.description_message = "Survives restart".into();
        custom_tpl.category = 1;
        custom_tpl.career = 3;
        custom_tpl.target = 5;
        custom_tpl.isk_reward = 500_000;
        custom_tpl.evermarks_reward = 500;
        custom_tpl.sp_reward = 10_000.0;
        custom_tpl.completion_cost_isk = None;
        custom_tpl.completion_cost_evermarks = None;
        custom_tpl.name_message_id = 0;
        custom_tpl.description_message_id = 0;
        custom_tpl.help_text_message_id = 0;
        custom_tpl.assigner_corporation_id = 0;
        ctx.quasar_gateway
            .progression
            .daily_goals
            .configure_template(custom_tpl);

        ctx.sync_runtime_to_db();
    }

    // ------------------------------------------------------------------
    // Boot 2: cold restart from same SQLite path
    // ------------------------------------------------------------------
    {
        let db2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite boot 2"));
        let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));

        // 1) ServerContext persisted state restored
        {
            let probes = crate::probe_test_helpers::probes_snapshot(&ctx2);
            assert_eq!(probes.get(&probe_id).map(|p| p.range_step), Some(4));
            assert_eq!(probes.get(&probe_id).map(|p| p.probe_type_id), Some(30_013));
            assert_eq!(probes.get(&probe_id).map(|p| p.state), Some(0));
            assert_eq!(probes.get(&probe_id).and_then(|p| p.warp_end_ft), None);
        }
        assert!(ctx2.has_scanned_signature(cid, sys_id, 55));
        assert_eq!(
            ctx2.get_character_scan_progress(cid, sys_id, "ABC-123"),
            Some(0.75)
        );
        assert_eq!(
            local_fighter_helpers::active_fighter(&ctx2, fighter_id).map(|f| f.squadron_size),
            Some(9)
        );
        assert_eq!(
            local_fighter_helpers::fighter_ability_cooldown(&ctx2, fighter_id, 1),
            Some(1_700_000_500)
        );
        assert_eq!(
            local_fighter_helpers::fighter_ability_charges_used(&ctx2, fighter_id, 2),
            Some(6)
        );
        assert_eq!(
            local_fighter_helpers::loaded_fighter_in_tube(&ctx2, ship_id, 0),
            Some(fighter_id)
        );
        assert!(ctx2.has_any_reactivation_delays_for_test());
        assert!(ctx2.is_module_in_reactivation_delay(ship_id, mod_id));
        // Crash-lost runtime kinds must remain cleared across restart (`#920`, `#875`).
        assert!(ctx2.systems.all_mining_cycles().is_empty());
        assert!(crate::router::session_transition::get_session_change_timer(&ctx2, cid).is_some());
        assert_eq!(
            ctx2.db.with_snapshot(|snap| {
                snap.combat_crimewatch_state
                    .lance_caster_lock_until
                    .get(&ship_id)
                    .copied()
            }),
            Some(1_700_000_120)
        );
        assert_eq!(
            ctx2.db.with_snapshot(|snap| {
                snap.combat_crimewatch_state
                    .lance_victim_debuff_until
                    .get(&ship_id)
                    .copied()
            }),
            Some(1_700_000_240)
        );
        assert_eq!(
            ctx2.db.with_snapshot(|snap| {
                snap.combat_crimewatch_state
                    .tsb_self_penalty_until
                    .get(&ship_id)
                    .copied()
            }),
            Some(1_700_000_300)
        );
        assert_eq!(
            ctx2.fleet_extras
                .lock()
                .unwrap()
                .fleet_names
                .get(&910_001)
                .map(String::as_str),
            Some("Alpha Fleet")
        );
        assert!(ctx2
            .social_extras
            .lock()
            .unwrap()
            .delayed_local_speakers
            .get("31000005")
            .is_some_and(|s| s.contains(&cid)));

        // Transient state stayed transient across restart
        assert!(
            ctx2.pending_notifications.read().unwrap().is_empty(),
            "pending_notifications must remain transient across restarts"
        );
        assert!(
            ctx2.bound_objects.read().unwrap().is_empty(),
            "bound_objects handle table must remain transient across restarts"
        );

        // 2) DB-owned bounty/sys-security/ESS & timer fields preserved
        db2.with_snapshot(|snap| {
            let cw = &snap.combat_crimewatch_state;
            assert_eq!(cw.crimewatch_timer_states.get(&cid), Some(&(1, 0, 1, 0, 0)));
            assert_eq!(cw.disapproval_flags.get(&cid), Some(&1_700_000_900));
            assert_eq!(cw.sec_status_transactions.get(&cid).map(Vec::len), Some(1));
            assert_eq!(cw.player_bounty_pool.get(&cid), Some(&50_000_000.0));
            assert_eq!(cw.modified_system_securities.get(&sys_id), Some(&0.85));
            assert_eq!(
                cw.ess_reserve_unlocked_until.get(&sys_id),
                Some(&1_700_009_000)
            );
            assert_eq!(
                cw.ess_reserve_bank_thefts.get(&sys_id),
                Some(&vec![(cid, 250_000.0, 1_700_008_000)])
            );
            assert_eq!(
                cw.ess_main_bank_thefts.get(&sys_id),
                Some(&vec![(cid, 500_000.0, 1_700_008_500)])
            );
            assert_eq!(
                cw.pending_bounty_ticks.get(&(sys_id, cid)),
                Some(&125_000.0)
            );
            assert_eq!(
                cw.bounty_tick_next_flush_unix.get(&(sys_id, cid)),
                Some(&1_700_001_200)
            );
            assert_eq!(
                cw.lance_caster_lock_until.get(&ship_id),
                Some(&1_700_000_120)
            );
            assert_eq!(
                cw.lance_victim_debuff_until.get(&ship_id),
                Some(&1_700_000_240)
            );
            assert_eq!(
                cw.tsb_self_penalty_until.get(&ship_id),
                Some(&1_700_000_300)
            );
            assert!(cw.is_recently_destroyed_item_id(888_777_666));
        });
        db2.with_snapshot(|snap| {
            let sd = snap
                .sp6_lifecycle
                .self_destructs
                .get(&ship_id)
                .expect("running self-destruct countdown survives save and reload");
            assert_eq!(sd.detonate_at_unix, 1_700_000_120);
            assert_eq!(sd.sim_remaining_secs, Some(72.5));
            assert_eq!(
                snap.sp6_lifecycle.self_destruct_generations.get(&ship_id).copied(),
                Some(3)
            );
        });
        assert_eq!(
            ctx2.db
                .with_snapshot(|snap| snap.combat_crimewatch_state.safety_levels.get(&cid).copied()),
            Some(SAFETY_RED)
        );

        // 3) QuasarGateway persisted state restored
        let hijack = ctx2.quasar_gateway.server_hijack_state.read().unwrap().clone();
        assert!(hijack.enabled);
        assert_eq!(hijack.error_code, Some(503));
        assert_eq!(hijack.latency_sec, Some(1.5));
        assert!(ctx2
            .quasar_gateway
            .free_fast_checkout_plex
            .load(std::sync::atomic::Ordering::Relaxed));
        assert!(
            ctx2.quasar_gateway
                .next_notice_seq
                .load(std::sync::atomic::Ordering::Relaxed)
                >= 2
        );
        assert!(ctx2
            .quasar_gateway
            .chat_moderation
            .mutes
            .read()
            .unwrap()
            .contains_key(&(cid as u32)));
        assert!(ctx2
            .quasar_gateway
            .chat_moderation
            .wormhole_speakers
            .read()
            .unwrap()
            .contains(&(31_000_005, cid as u32)));
        let persisted_wh_speakers: std::collections::HashSet<(u32, u32)> = db2
            .with_snapshot(|snap| {
                snap.quasar_state_blobs
                    .get("quasar_chat_wormhole_speakers")
                    .and_then(|s| serde_json::from_str::<Vec<(u32, u32)>>(s).ok())
                    .unwrap_or_default()
            })
            .into_iter()
            .collect();
        assert!(persisted_wh_speakers.contains(&(31_000_005, cid as u32)));
        assert!(ctx2
            .quasar_gateway
            .progression
            .daily_goals
            .templates
            .read()
            .unwrap()
            .iter()
            .any(|t| t.uuid == [0xAB; 16]));

        // Clear server_hijack_mode first so eve.tag.api.ListRequest hits the handler
        ctx2.quasar_gateway.set_server_hijack_mode(false, None, None);
        let q_sess = make_quasar_session(cid, 1);
        let list_rsp = ctx2.quasar_gateway.handle_public_request(
            &q_sess,
            &make_public_req("eve.tag.api.ListRequest", Vec::new()),
            None,
            false,
            1_700_000_030,
        );
        assert_eq!(list_rsp.status_code, 200);
        let body = list_rsp.payload.expect("ListResponse payload").value;
        assert!(
            body.windows("fleet_doctrine".len())
                .any(|w| w == b"fleet_doctrine"),
            "registered community tag must survive cold restart"
        );
    }
}

#[test]
fn rollback_reverts_dirty_runtime_state_across_all_caches_and_rehydrates_from_sqlite() {
    let dir = TempTestDir::new("rollback_592");
    let db_path = dir.path().join("world_rollback_592.sqlite");
    let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
    let sde = shared_sde();
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));

    let cid = 90_000_888i64;
    let ship_id = 100_000_888i64;
    let sys_id = 30_000_142u32;

    // 1. Commit clean baseline across ServerContext, SystemNpcRuntime, and QuasarGateway
    crate::probe_test_helpers::seed_probe(
        &ctx,
        ActiveScannerProbe {
            probe_id: 700_001,
            probe_type_id: 30_013,
            owner_char_id: cid,
            ship_id,
            launcher_module_id: 700_010,
            solar_system_id: sys_id,
            position: [0.0; 3],
            destination: [0.0; 3],
            range_step: 2,
            scan_range_m: 1_000.0,
            base_sensor_strength: 40.0,
            max_flight_time_s: 3_600.0,
            launched_at_unix: 100,
            state: 1,
            warp_end_ft: None,
        },
    );
    db.with_mut_snapshot(|snap| {
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        cw.safety_levels.insert(cid, SAFETY_YELLOW);
        cw.drone_settings.insert(cid, (false, true));
        cw.pending_bounty_ticks.insert((sys_id, cid), 10_000.0);
        cw.disapproval_flags.insert(cid, 555_555);
        cw.clone_soldier_cooldown_until.insert(sys_id, 555_555);
        cw.sec_status_transactions.insert(
            cid,
            vec![eve_db::PersistedSecStatusTransaction {
                timestamp_unix: 1_700_000_001,
                old_sec: 1.0,
                new_sec: 1.2,
                delta: 0.2,
                reason: "NPC Pirate Bounty".into(),
                solar_system_id: sys_id,
                event_type_id: 378,
                other_owner_id: None,
                other_type_id: None,
            }],
        );
    });
    ctx.systems
        .mutate_npc_runtime_for_system_sync(sys_id, move |rt| {
        let mut ent = make_test_npc_entity(
            880_001,
            10_001,
            sys_id,
            "Pirate",
        );
        ent.spawn_position = glam::DVec3::new(1_000.0, 2_000.0, 3_000.0);
        rt.npc_entities.insert(880_001, ent);
        rt.encounter_waves.insert(
            880_002,
            EncounterWaveDirector {
                encounter_id: 880_002,
                solar_system_id: sys_id,
                current_wave: 1,
                max_waves: 2,
                trigger_ball_id: 880_001,
                npc_type_id: 10_001,
                active_wave_ball_ids: vec![880_001],
                completed: false,
                wave_npc_types: vec![vec![10_001], vec![10_002]],
                origin_position: glam::DVec3::ZERO,
                next_wave_pending: false,
            },
        );
    });
    ctx.quasar_gateway
        .set_server_hijack_mode(false, None, None);
    let q_sess = make_quasar_session(cid, 2);
    assert_eq!(
        ctx.quasar_gateway
            .handle_public_request(
                &q_sess,
                &make_public_req("eve.tag.api.RegisterRequest", Vec::new()),
                None,
                false,
                1_700_000_000,
            )
            .status_code,
        200
    );
    ctx.sync_runtime_to_db();

    let baseline_commit_count = db.tx_commit_count();

    // 2. Dirty RAM-only caches AND simulate a failing CoW transaction that restores pre-tx working copy
    crate::probe_test_helpers::seed_probe(
        &ctx,
        ActiveScannerProbe {
            probe_id: 700_999,
            probe_type_id: 30_013,
            owner_char_id: cid,
            ship_id,
            launcher_module_id: 700_010,
            solar_system_id: sys_id,
            position: [0.0; 3],
            destination: [0.0; 3],
            range_step: 6,
            scan_range_m: 9_999.0,
            base_sensor_strength: 40.0,
            max_flight_time_s: 3_600.0,
            launched_at_unix: 200,
            state: 1,
            warp_end_ft: None,
        },
    );
    ctx.systems.clear_all_npc_runtime_sync();
    ctx.systems
        .mutate_npc_runtime_for_system_sync(sys_id, move |rt| {
        let dirty_ent = make_test_npc_entity(
            880_999,
            10_001,
            sys_id,
            "Pirate",
        );
        rt.npc_entities.insert(880_999, dirty_ent);
        rt.behavior_debugging_active.insert(cid + 9_999);
    });
    *ctx.quasar_gateway.server_hijack_state.write().unwrap() =
        crate::quasar_gateway::QuasarHijackState {
            enabled: true,
            error_code: Some(500),
            latency_sec: Some(9.0),
        };
    assert!(crate::probe_test_helpers::contains_probe(&ctx, 700_999));

    // Force an error in try_with_mut_snapshot after mutating snapshot blobs -> CoW restores pre-tx snapshot!
    let res: Result<(), String> = db.try_with_mut_snapshot(|snap| {
        snap.service_state_blobs
            .insert("server_runtime_state".into(), "{}".into());
        snap.cluster_and_runtime.server_runtime_json = None;
        snap.quasar_state_blobs
            .insert("quasar_community_state".into(), "{}".into());
        snap.combat_crimewatch_state
            .safety_levels
            .insert(cid, SAFETY_RED);
        snap.combat_crimewatch_state
            .drone_settings
            .insert(cid, (true, false));
        snap.combat_crimewatch_state.npc_timers.insert(cid, 999_999);
        snap.combat_crimewatch_state
            .disapproval_flags
            .insert(cid, 999_999);
        snap.combat_crimewatch_state
            .clone_soldier_cooldown_until
            .insert(sys_id, 999_999);
        snap.combat_crimewatch_state
            .sec_status_transactions
            .clear();
        snap.combat_crimewatch_state
            .pending_bounty_ticks
            .insert((sys_id, cid), 999_999.0);
        Err("forced_tx_abort".into())
    });
    assert!(res.is_err());
    assert_eq!(
        db.tx_commit_count(),
        baseline_commit_count,
        "aborted tx must not advance WorldRepository::tx_commit_count"
    );

    // 3. Explicit rehydration restores persisted DB state across SystemNpcRuntime, PublicGatewayRouter & ServerContext
    ctx.quasar_gateway.rehydrate_all_from_db();
    ctx.rehydrate_runtime_from_db();
    assert_eq!(
        db.with_snapshot(|snap| snap.combat_crimewatch_state.safety_levels.get(&cid).copied()),
        Some(SAFETY_YELLOW)
    );
    assert_eq!(
        db.with_snapshot(|snap| snap.combat_crimewatch_state.drone_settings.get(&cid).copied()),
        Some((false, true))
    );
    db.with_snapshot(|snap| {
        assert_eq!(
            snap.combat_crimewatch_state
                .pending_bounty_ticks
                .get(&(sys_id, cid)),
            Some(&10_000.0)
        );
        assert!(!snap.combat_crimewatch_state.npc_timers.contains_key(&cid));
        assert_eq!(
            snap.combat_crimewatch_state
                .disapproval_flags
                .get(&cid)
                .copied(),
            Some(555_555)
        );
        assert_eq!(
            snap.combat_crimewatch_state
                .clone_soldier_cooldown_until
                .get(&sys_id)
                .copied(),
            Some(555_555)
        );
        assert_eq!(
            snap.combat_crimewatch_state
                .sec_status_transactions
                .get(&cid)
                .map(Vec::len),
            Some(1)
        );
    });
    ctx.systems.read_npc_runtime_for_system_with(sys_id, |st| {
        assert!(st.npc_entities.contains_key(&880_001));
        assert!(!st.npc_entities.contains_key(&880_999));
        assert!(st.encounter_waves.contains_key(&880_002));
        assert!(st.behavior_debugging_active.is_empty());
    });
    let list_after_abort = ctx.quasar_gateway.handle_public_request(
        &q_sess,
        &make_public_req("eve.tag.api.ListRequest", Vec::new()),
        None,
        false,
        1_700_000_050,
    );
    assert_eq!(list_after_abort.status_code, 200);
    assert!(!ctx.quasar_gateway.server_hijack_state.read().unwrap().enabled);
    assert!(list_after_abort
        .payload
        .unwrap()
        .value
        .windows("fleet_doctrine".len())
        .any(|w| w == b"fleet_doctrine"));

    let probes = crate::probe_test_helpers::probes_snapshot(&ctx);
    assert!(
        !probes.contains_key(&700_999),
        "dirty unpersisted probe must be wiped on rehydration"
    );
    assert_eq!(probes.get(&700_001).map(|p| p.range_step), Some(2));
}

#[test]
fn many_scanner_probes_persist_without_blowing_service_state_blob_cap() {
    let dir = TempTestDir::new("probes_blob_cap");
    let db_path = dir.path().join("probes_cap.sqlite");
    let sde = shared_sde();

    {
        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        for i in 0..12i64 {
            let pid = 750_000_000 + i;
            crate::probe_test_helpers::seed_probe(
                &ctx,
                ActiveScannerProbe {
                    probe_id: pid,
                    probe_type_id: 30_013,
                    owner_char_id: 90_000_777,
                    ship_id: 100_000_777,
                    launcher_module_id: 100_000_888,
                    solar_system_id: 30_000_142,
                    position: [1_000.0 * i as f64, 2_000.0, 3_000.0],
                    destination: [1_500.0 * i as f64, 2_000.0, 3_000.0],
                    range_step: 4,
                    scan_range_m: 16.0 * 149_597_870_700.0,
                    base_sensor_strength: 40.0,
                    max_flight_time_s: 3_600.0,
                    launched_at_unix: 1_700_000_000,
                    state: 1,
                    warp_end_ft: Some(133_500_000_000_000_000),
                },
            );
        }
        if ctx.sync_scanner_probes_into_sp6_state() {
            ctx.persist_server_runtime_to_db();
        }
        // Must not leave an oversized `server_runtime_state` blob in SQLite.
        let blob_len = db.with_snapshot(|s| {
            s.service_state_blobs
                .get("server_runtime_state")
                .map(|v| v.len())
                .unwrap_or(0)
        });
        assert!(
            blob_len <= eve_db::service_domains::MAX_SERVICE_STATE_BLOB_VALUE_BYTES,
            "server_runtime_state blob must stay within MAX_SERVICE_STATE_BLOB_VALUE_BYTES, got {blob_len}"
        );
    }

    let db2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
    let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));
    let probes = crate::probe_test_helpers::probes_snapshot(&ctx2);
    assert_eq!(probes.len(), 12);
    for i in 0..12i64 {
        let p = &probes[&(750_000_000 + i)];
        assert_eq!(p.state, 0);
        assert_eq!(p.warp_end_ft, None);
    }
}

#[tokio::test]
async fn w4_mutant_killers_context_runtime_is_empty_ewar_probes_legacy_and_sync() {
    use crate::router::context::{ActiveMoonSurveyProbe, ModuleCooldownEntry};
    use crate::router::service_runtime_state::{
        FleetAdvertState, LandingPadRecord, LauncherRecord, StarterLauncherRecord,
    };
    use crate::router::session_transition::SessionChangeTimerState;
    use crate::system_actor::actor_state_types::{
        ActiveInterdictionProbe, ActiveMiningCycle, LauncherFireStamp, MiningKind,
    };
    use crate::system_actor::npc_tactical_state_types::{ActiveWubbleDebuff, PendingWubbleProbe};
    use crate::system_actor::ProjectedRemoteAssistance;
    use eve_db::service_domains::PhasedAsteroidFieldState;
    use eve_db::{
        ActiveEntosisLinkRecord, FleetSetupRecord, HorizonSiegePhase, OfferedLoadSlot,
        OwnerNoteRecord, PendingZarzakhTollQuote,
    };
    use eve_dogma::{DogmaItemState, ProjectedEwarEffect};
    use eve_proto::PyRep;
    use glam::DVec3;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::atomic::Ordering;

    let dir = TempTestDir::new("w4_runtime_persistence_killers");
    let db_path = dir.path().join("w4_runtime.sqlite");
    let sde = shared_sde();

    // Helper: fresh empty DB + context where server_runtime_json starts None
    let fresh_ctx = |name: &str| {
        let p = dir.path().join(name);
        let db = Arc::new(WorldRepository::open_sqlite(&p).expect("open sqlite"));
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        crate::probe_test_helpers::clear_moon_probes(&ctx);
        local_fighter_helpers::clear_active_fighters(&ctx);
        local_fighter_helpers::clear_all_fighter_cooldowns(&ctx);
        local_fighter_helpers::clear_all_fighter_charges(&ctx);
        local_fighter_helpers::clear_all_fighter_tubes(&ctx);
        ctx.clear_all_reactivation_delays();
        ctx.systems.clear_all_mining_cycles_sync();
        crate::router::session_transition::clear_all_session_change_timers(&ctx);
        ctx.systems.clear_all_ewar_state_sync();
        ctx.global_config_values.write().unwrap().clear();
        ctx.fw_idle_last_step_unix.write().unwrap().clear();
        ctx.combat_rng_seq.store(0, Ordering::Relaxed);
        ctx.cluster_tick_last_unix.store(0, Ordering::Relaxed);
        ctx.cluster_tick_persisted_unix.store(0, Ordering::Relaxed);
        ctx.systems.replace_persisted_system_sim_times_s(HashMap::new());
        ctx.systems.clear_all_tactical_runtime_sync();
        *ctx.fleet_extras.lock().unwrap() = Default::default();
        *ctx.social_extras.lock().unwrap() = Default::default();
        *ctx.cluster_misc_state.lock().unwrap() = Default::default();
        *ctx.cluster_state.write().unwrap() = Default::default();
        *ctx.alert_telemetry.lock().unwrap() = Default::default();
        ctx.persist_server_runtime_to_db();
        (db, ctx)
    };

    // 1. Crash-lost `active_ewar_starts` is NOT persisted into `system_checkpoint` and clears on hydrate
    {
        let (db, ctx) = fresh_ctx("ewar_kinds.sqlite");
        assert!(db.with_snapshot(|s| s.cluster_and_runtime.server_runtime_json.is_none()));
        let _ = ctx.systems.get_or_spawn(30_000_142);
        ctx.record_active_ewar_start_for_test(
            Some(30_000_142),
            101,
            202,
            303,
            "warpScramblerMWD",
        );
        ctx.persist_server_runtime_to_db();
        assert!(db.with_snapshot(|s| s.cluster_and_runtime.server_runtime_json.is_none()));
        assert!(!db
            .with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
            .expect("check checkpoints empty"));
        assert!(!db
            .with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
            .expect("check checkpoints"));
        ctx.hydrate_server_runtime_from_db();
        assert_eq!(ctx.ewar_starts_count_for_test(), 0);
    }

    // 2. Durable `persisted_system_sim_times_s` vs Crash-lost `TacticalSystemRuntime` fields
    {
        let (db, ctx) = fresh_ctx("tactical_fields.sqlite");
        // Non-positive sim times are ignored and must not emit checkpoint rows.
        ctx.systems.set_persisted_system_sim_time_s(30_000_142, 0.0);
        ctx.persist_server_runtime_to_db();
        assert!(
            !db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                .expect("check checkpoints"),
            "non-positive sim time must not persist"
        );

        let assert_tac_persists = |label: &str, sys_id: u32, sim_s: f64| {
            ctx.systems.set_persisted_system_sim_time_s(sys_id, sim_s);
            ctx.persist_server_runtime_to_db();
            assert!(
                db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                    .expect("check checkpoints"),
                "tactical field `{label}` must persist into system_checkpoint"
            );
            let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
            ctx2.hydrate_server_runtime_from_db();
            assert_eq!(ctx2.systems.persisted_system_sim_time_s(sys_id), sim_s);
            ctx.systems.replace_persisted_system_sim_times_s(HashMap::new());
            ctx.persist_server_runtime_to_db();
            assert!(
                !db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                    .expect("check checkpoints"),
                "clearing `{label}` must clear system_checkpoint rows"
            );
        };

        assert_tac_persists("system_sim_time_s", 30_000_142, 12.5);
        assert_tac_persists("system_sim_time_s_alt", 30_000_143, 15.0);
        {
            db.with_mut_snapshot(|snap| {
                let cw = snap.combat_crimewatch_state.as_inner_mut();
                cw.lance_caster_lock_until.insert(11, 500);
                cw.lance_victim_debuff_until.insert(12, 600);
                cw.tsb_self_penalty_until.insert(18, 700);
            });
            ctx.persist_server_runtime_to_db();
            assert!(
                !db.with_sqlite_conn(|conn| {
                    eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn)
                })
                .expect("check checkpoints"),
                "snapshot-owned lance_caster_lock_until, lance_victim_debuff_until, and tsb_self_penalty_until must NOT emit system_checkpoint rows"
            );
            let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
            ctx2.hydrate_server_runtime_from_db();
            assert_eq!(
                ctx2.db.with_snapshot(|snap| {
                    snap.combat_crimewatch_state
                        .lance_caster_lock_until
                        .get(&11)
                        .copied()
                }),
                Some(500)
            );
            assert_eq!(
                ctx2.db.with_snapshot(|snap| {
                    snap.combat_crimewatch_state
                        .lance_victim_debuff_until
                        .get(&12)
                        .copied()
                }),
                Some(600)
            );
            assert_eq!(
                ctx2.db.with_snapshot(|snap| {
                    snap.combat_crimewatch_state
                        .tsb_self_penalty_until
                        .get(&18)
                        .copied()
                }),
                Some(700)
            );
            db.with_mut_snapshot(|snap| {
                let cw = snap.combat_crimewatch_state.as_inner_mut();
                cw.lance_caster_lock_until.clear();
                cw.lance_victim_debuff_until.clear();
                cw.tsb_self_penalty_until.clear();
            });
        }

        {
            let h = ctx.systems.get_or_spawn(30_000_142);
            let _ = h.set_remote_assistance_for_target_sync(
                10,
                vec![ProjectedRemoteAssistance {
                    source_ship_id: 1,
                    module_id: 2,
                    module_type_id: 3,
                    max_target_range_bonus_pct: 5.0,
                    scan_resolution_bonus_pct: 5.0,
                    sensor_strength_bonus_pct: 5.0,
                    optimal_range_bonus_pct: 5.0,
                    falloff_bonus_pct: 5.0,
                    tracking_speed_bonus_pct: 5.0,
                }],
            );
            ctx.persist_server_runtime_to_db();
            assert!(
                !db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                    .expect("check checkpoints"),
                "crash-lost actor field `remote_assistance` must NOT persist into system_checkpoint"
            );
            assert_eq!(ctx.systems.ship_remote_assistance(10).len(), 1);
            ctx.systems.clear_all_ewar_state_sync();
            assert!(ctx.systems.ship_remote_assistance(10).is_empty());
        }
        {
            db.with_mut_snapshot(|snap| {
                snap.sov_runtime.entosis_active_links.insert(
                    13,
                    ActiveEntosisLinkRecord {
                        ship_id: 13,
                        char_id: 1,
                        side_id: 2,
                        module_id: 3,
                        target_id: 4,
                        cycle_index: 1,
                        cycle_duration_s: 300.0,
                        started_unix: 100,
                        expires_unix: 400,
                        is_capital: false,
                    },
                );
                snap.sov_runtime.entosis_target_cycles.insert((14, 15), 2);
            });
            ctx.persist_server_runtime_to_db();
            assert!(
                !db.with_sqlite_conn(|conn| {
                    eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn)
                })
                .expect("check checkpoints"),
                "crash-lost sov_runtime entosis maps must NOT persist into system_checkpoint"
            );
            let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
            ctx2.hydrate_server_runtime_from_db();
            assert!(!ctx2.db.with_snapshot(|snap| snap.sov_runtime.entosis_active_links.contains_key(&13)));
            assert!(!ctx2.db.with_snapshot(|snap| !snap.sov_runtime.entosis_target_cycles.is_empty()));
            assert!(!ctx.db.with_snapshot(|snap| snap.sov_runtime.entosis_active_links.contains_key(&13)));
            assert!(!ctx.db.with_snapshot(|snap| !snap.sov_runtime.entosis_target_cycles.is_empty()));
        }
        let sys_tac = ctx.systems.get_or_spawn(30_000_142);
        sys_tac
            .record_interdiction_probe_launch(
                21,
                LauncherFireStamp {
                    fired_unix: 100,
                    fired_tick: 5,
                    fired_sim_s: 5.0,
                },
                ActiveInterdictionProbe {
                    probe_id: 20,
                    probe_type_id: 22778,
                    solar_system_id: 30_000_142,
                    remaining_s: 60.0,
                    is_wubble: false,
                },
                Some(PendingWubbleProbe {
                    probe_id: 16,
                    solar_system_id: 30_000_142,
                    position: DVec3::ZERO,
                    radius_m: 15_000.0,
                    remaining_arming_s: 1.0,
                    duration_s: 30.0,
                    velocity_multiplier: 0.7,
                    detonated: false,
                }),
            )
            .await
            .expect("record interdiction probe launch");
        sys_tac
            .insert_active_wubble_debuff_sync(
                17,
                ActiveWubbleDebuff {
                    remaining_s: 12.0,
                    velocity_multiplier: 0.7,
                },
            )
            .expect("insert active wubble debuff");
        assert!(!sys_tac.view().tactical.is_empty());
        ctx.persist_server_runtime_to_db();
        assert!(
            !db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                .expect("check checkpoints"),
            "crash-lost TacticalSystemRuntime fields must NOT persist into system_checkpoint"
        );
        sys_tac
            .clear_tactical_runtime()
            .await
            .expect("clear tactical runtime");
        assert!(sys_tac.view().tactical.is_empty());
    }

    // 3. Every Checkpointed vs CrashLost field in `collect_checkpoint_batch_from_ctx`
    {
        let (db, ctx) = fresh_ctx("runtime_is_empty.sqlite");
        let check_one = |label: &str, set: &dyn Fn(&ServerContext), clear: &dyn Fn(&ServerContext)| {
            set(&ctx);
            ctx.persist_server_runtime_to_db();
            assert!(
                db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                    .expect("check checkpoints"),
                "field `{label}` must write rows into system_checkpoint"
            );
            clear(&ctx);
            ctx.persist_server_runtime_to_db();
            assert!(
                !db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                    .expect("check checkpoints"),
                "clearing `{label}` must leave system_checkpoint empty"
            );
        };
        let check_crash_lost = |label: &str, set: &dyn Fn(&ServerContext), clear: &dyn Fn(&ServerContext)| {
            set(&ctx);
            ctx.persist_server_runtime_to_db();
            assert!(
                !db.with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
                    .expect("check checkpoints"),
                "crash-lost field `{label}` must NOT write rows into system_checkpoint"
            );
            clear(&ctx);
        };

        check_one(
            "active_moon_probes",
            &|c| {
                crate::probe_test_helpers::seed_moon_probe(c, ActiveMoonSurveyProbe {
                    probe_id: 1,
                    probe_type_id: 22778,
                    owner_char_id: 90_000_001,
                    solar_system_id: 30_000_142,
                    hit_moon_id: None,
                    arrival_unix_secs: 1000,
                });
            },
            &|c| crate::probe_test_helpers::clear_moon_probes(c),
        );
        let _ = ctx.systems.get_or_spawn(30_000_142);
        check_one(
            "module_reactivation_cooldowns",
            &|c| {
                c.seed_module_cooldown_entry_for_test(
                    1,
                    2,
                    0,
                    ModuleCooldownEntry {
                        recorded_unix_f64: 100.0,
                        delay_s: 10.0,
                        solar_system_id: Some(30_000_142),
                        recorded_sys_sim_s: 5.0,
                    },
                );
            },
            &|c| c.clear_all_reactivation_delays(),
        );
        check_crash_lost(
            "mining_cycles",
            &|c| {
                c.systems
                    .get_or_spawn(30_000_142)
                    .insert_mining_cycle_for_test(ActiveMiningCycle {
                        char_id: 1,
                        ship_id: 2,
                        module_id: 1,
                        target_id: 3,
                        solar_system_id: 30_000_142,
                        kind: MiningKind::Asteroid,
                        effect_name: "miningLaser".into(),
                        cycle_start_ms: 100,
                        duration_ms: 60_000,
                    });
            },
            &|c| c.systems.clear_all_mining_cycles_sync(),
        );
        // `phased_asteroid_fields` now persists via `DOMAIN_MINING_AND_ESS` (`domain_rows`),
        // NOT via `system_checkpoint` / `persist_server_runtime_to_db`.
        check_crash_lost(
            "phased_asteroid_fields",
            &|c| {
                c.db.with_mut_snapshot(|s| {
                    s.mining_and_ess_state.phased_asteroid_fields.insert(
                        30_000_142,
                        PhasedAsteroidFieldState::new("PH-1".into(), 30_000_142),
                    );
                });
            },
            &|c| {
                c.db.with_mut_snapshot(|s| {
                    s.mining_and_ess_state.phased_asteroid_fields.clear();
                });
            },
        );
        // `session_change_timers` now persists via `DOMAIN_SP6_LIFECYCLE` (`domain_rows`),
        // NOT via `system_checkpoint` / `persist_server_runtime_to_db`.
        check_crash_lost(
            "session_change_timers",
            &|c| {
                crate::router::session_transition::seed_session_change_timer(
                    c,
                    1,
                    SessionChangeTimerState {
                        expires_unix: 1000,
                        system_id: 30_000_142,
                        started_tick: 1,
                        reason: "dock".into(),
                    },
                );
            },
            &|c| crate::router::session_transition::clear_all_session_change_timers(c),
        );
        check_crash_lost(
            "projected_ewar",
            &|c| {
                if let Some(h) = c.systems.get_handle(30_000_142) {
                    let _ = h.upsert_projected_ewar_sync(
                        20,
                        1,
                        ProjectedEwarEffect {
                            source_module_id: 10,
                            source_module_type_id: 527,
                            charge_type_id: None,
                            distance: 1000.0,
                            overloaded: false,
                            effective_module: DogmaItemState::from_sde(10, 587, &c.sde),
                        },
                    );
                }
            },
            &|c| c.systems.clear_all_ewar_state_sync(),
        );
        check_crash_lost(
            "projected_ewar_sources",
            &|c| {
                c.seed_ewar_source_for_test(Some(30_000_142), 10, 20);
            },
            &|c| c.systems.clear_all_ewar_state_sync(),
        );
        check_crash_lost(
            "active_ewar_starts",
            &|c| {
                c.record_active_ewar_start_for_test(Some(30_000_142), 1, 2, 3, "ecm");
            },
            &|c| c.systems.clear_all_ewar_state_sync(),
        );
        // Fleet extras sub-fields
        check_one(
            "fleet_extras.fleet_names",
            &|c| {
                c.fleet_extras.lock().unwrap().fleet_names.insert(1, "F".into());
            },
            &|c| {
                c.fleet_extras.lock().unwrap().fleet_names.clear();
            },
        );
        check_one(
            "fleet_extras.adverts",
            &|c| {
                c.fleet_extras.lock().unwrap().adverts.insert(
                    1,
                    FleetAdvertState {
                        fleet_id: 1,
                        leader_id: 2,
                        fleet_name: "Ad".into(),
                        description: "".into(),
                        solar_system_id: 30_000_142,
                        invite_scope: 1,
                        auto_join: true,
                        min_standing: 0.0,
                        min_security: -10.0,
                        allowed_entities: HashSet::new(),
                        _created_unix: 100,
                    },
                );
            },
            &|c| {
                c.fleet_extras.lock().unwrap().adverts.clear();
            },
        );
        check_one(
            "fleet_extras.saved_setups",
            &|c| {
                c.fleet_extras.lock().unwrap().saved_setups.insert(
                    1,
                    HashMap::from([(
                        "Std".into(),
                        FleetSetupRecord {
                            setup_name: "Std".into(),
                            motd: "".into(),
                            is_free_move: false,
                            max_size: 256,
                            default_squad_id: None,
                            wings: Vec::new(),
                        },
                    )]),
                );
            },
            &|c| {
                c.fleet_extras.lock().unwrap().saved_setups.clear();
            },
        );

        // Social extras persisted sub-fields
        check_one(
            "social_extras.delayed_local_speakers",
            &|c| {
                c.social_extras
                    .lock()
                    .unwrap()
                    .delayed_local_speakers
                    .insert("31000001".into(), HashSet::from([1]));
            },
            &|c| {
                c.social_extras.lock().unwrap().delayed_local_speakers.clear();
            },
        );

        // 4. Alert telemetry, ephemeral runtime fields (`calls_received`, `bean_counts`, `fw_idle_last_step_unix`,
        //    `combat_rng_seq`, `cluster_tick_last_unix`), and separately-persisted domains (`global_config_values`,
        //    `cluster_misc_state`) remain excluded from `server_runtime_json`
        ctx.cluster_state.write().unwrap().calls_received.insert("svc".into(), 3);
        ctx.alert_telemetry.lock().unwrap().bean_counts.insert(1, 5);
        ctx.global_config_values.write().unwrap().insert("k".into(), PyRep::Integer(1));
        ctx.fw_idle_last_step_unix.write().unwrap().insert(1, 500);
        ctx.combat_rng_seq.store(7, Ordering::Relaxed);
        ctx.cluster_tick_last_unix.store(1_700_000_123, Ordering::Relaxed);
        {
            let mut cm = ctx.cluster_misc_state.lock().unwrap();
            cm.char_settings
                .insert(1, BTreeMap::from([("ui".into(), PyRep::Bool(true))]));
            cm.landing_pads.push(LandingPadRecord {
                item_id: 1,
                type_id: 30_000,
                built_type_id: 0,
                solar_system_id: 30_000_142,
                faction_id: 500_001,
                is_built: true,
                link_timestamp: 100,
                is_disrupted: false,
                position: DVec3::ZERO,
                required_materials: BTreeMap::new(),
                contributed_materials: BTreeMap::new(),
            });
            cm.launchers.push(LauncherRecord {
                item_id: 2,
                type_id: 30_001,
                solar_system_id: 30_000_142,
                faction_id: 500_001,
                linked_pad_ids: Vec::new(),
                position: DVec3::ZERO,
            });
            cm.starter_launchers.push(StarterLauncherRecord {
                item_id: 3,
                type_id: 30_002,
                solar_system_id: 30_000_142,
                faction_id: 500_001,
                staging_system_id: 30_000_142,
                staging_station_id: 60_003_760,
                position: DVec3::ZERO,
            });
            cm.offered_load_slots.insert(
                1,
                OfferedLoadSlot {
                    slot_key: "s1".into(),
                    original_system_id: 30_000_142,
                    offered_system_ids: vec![30_000_144],
                    expires_unix: 1000,
                },
            );
            cm.zarzakh_toll_quotes.insert(
                1,
                PendingZarzakhTollQuote {
                    from_gate_id: 1,
                    to_gate_id: 2,
                    ship_id: 3,
                    quoted_toll_cents: eve_db::IskCents(10_000),
                    expires_unix: 9999,
                },
            );
            cm.zarzakh_horizon_siege.phase = HorizonSiegePhase::Warning;
        }
        ctx.persist_server_runtime_to_db();
        assert!(db.with_snapshot(|s| s.cluster_and_runtime.server_runtime_json.is_none()));
        assert!(!db
            .with_sqlite_conn(|conn| eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn))
            .expect("check checkpoints empty"));
        *ctx.cluster_state.write().unwrap() = Default::default();
        *ctx.alert_telemetry.lock().unwrap() = Default::default();
        ctx.global_config_values.write().unwrap().clear();
        ctx.fw_idle_last_step_unix.write().unwrap().clear();
        ctx.combat_rng_seq.store(0, Ordering::Relaxed);
        ctx.cluster_tick_last_unix.store(0, Ordering::Relaxed);
        *ctx.cluster_misc_state.lock().unwrap() = Default::default();
        ctx.persist_server_runtime_to_db();
    }

    // 5. `hydrate_server_runtime_from_db`: scanner probes (`state < 0` dropped, `0` kept, `> 0` reset to `0`),
    //    `owner_notes` (`character_id == -79`), legacy blob cleanup, and `probes_differ`!
    {
        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        crate::probe_test_helpers::clear_moon_probes(&ctx);
        crate::probe_test_helpers::clear_probes(&ctx);

        let make_probe = |pid: i64, state: i32| ActiveScannerProbe {
            probe_id: pid,
            probe_type_id: 30_013,
            owner_char_id: 90_000_001,
            ship_id: 100_000_001,
            launcher_module_id: 100_000_002,
            solar_system_id: 30_000_142,
            position: [0.0; 3],
            destination: [0.0; 3],
            range_step: 4,
            scan_range_m: 1000.0,
            base_sensor_strength: 40.0,
            max_flight_time_s: 3600.0,
            launched_at_unix: 100,
            state,
            warp_end_ft: None,
        };
        db.with_mut_snapshot(|snap| {
            snap.sp6_lifecycle.active_scanner_probes.clear();
            snap.sp6_lifecycle.active_scanner_probes.insert(800_001, make_probe(800_001, -1));
            snap.sp6_lifecycle.active_scanner_probes.insert(800_002, make_probe(800_002, 0));
            snap.sp6_lifecycle.active_scanner_probes.insert(800_003, make_probe(800_003, 2));
            snap.service_state_blobs
                .insert("server_runtime_state".into(), "{\"stale\":1}".into());
            snap.owner_notes.insert(
                1,
                OwnerNoteRecord {
                    note_id: 1,
                    character_id: -79,
                    item_id: 5001,
                    label: "Landmark-Sys".into(),
                    note: "1.0,2.0,3.0".into(),
                    timestamp_unix: 100,
                },
            );
            snap.owner_notes.insert(
                2,
                OwnerNoteRecord {
                    note_id: 2,
                    character_id: 90_000_001,
                    item_id: 5002,
                    label: "PersonalNote".into(),
                    note: "hello".into(),
                    timestamp_unix: 100,
                },
            );
        });

        ctx.hydrate_server_runtime_from_db();
        {
            let probes = crate::probe_test_helpers::probes_snapshot(&ctx);
            assert!(!probes.contains_key(&800_001), "state < 0 probe must be dropped");
            assert_eq!(probes.get(&800_002).map(|p| p.state), Some(0));
            assert_eq!(probes.get(&800_003).map(|p| p.state), Some(0), "active probe must recover to state=0");
        }

        // Persist clears legacy `server_runtime_state` blob and detects probe content diff (`probes_differ`)
        ctx.persist_server_runtime_to_db();
        assert!(db.with_snapshot(|s| !s.service_state_blobs.contains_key("server_runtime_state")));
        assert!(crate::probe_test_helpers::mutate_probe(&ctx, 800_002, |p| {
            p.scan_range_m = 2000.0;
        }));
        ctx.sync_runtime_to_db();
        let saved_range = db.with_snapshot(|s| {
            s.sp6_lifecycle
                .active_scanner_probes
                .get(&800_002)
                .map(|p| p.scan_range_m)
        });
        assert_eq!(saved_range, Some(2000.0));

        // Second persist without change hits `already_matches` and still clears any re-injected legacy blob
        db.with_mut_snapshot(|snap| {
            snap.service_state_blobs
                .insert("server_runtime_state".into(), "{}".into());
        });
        ctx.persist_server_runtime_to_db();
        assert!(db.with_snapshot(|s| !s.service_state_blobs.contains_key("server_runtime_state")));
        assert!(db.with_snapshot(|s| s.owner_notes.contains_key(&2)));
    }
}

#[test]
fn from_config_with_static_data_gates_store_catalog_seeding_on_seed_demo() {
    let sde = shared_sde();
    let descriptors = eve_proto::quasar::QuasarDescriptorRegistry::open_default_or_empty();

    let mut prod_cfg = crate::config::ServerConfig::default();
    prod_cfg.storage.backend = "memory".into();
    prod_cfg.feature_flags.seed_demo = false;
    let prod_ctx = ServerContext::from_config_with_static_data(
        &prod_cfg,
        Arc::clone(&sde),
        Arc::clone(&descriptors),
    )
    .expect("from_config prod");
    assert!(
        prod_ctx
            .db
            .with_snapshot(|s| s.quasar_commerce.nes_store_catalog.is_none()),
        "non-demo ServerContext::from_config_with_static_data must not synthesize NES offers at boot"
    );

    let mut demo_cfg = crate::config::ServerConfig::default();
    demo_cfg.storage.backend = "memory".into();
    demo_cfg.feature_flags.seed_demo = true;
    let demo_ctx = ServerContext::from_config_with_static_data(
        &demo_cfg,
        Arc::clone(&sde),
        descriptors,
    )
    .expect("from_config demo");
    assert!(
        demo_ctx
            .db
            .with_snapshot(|s| s.quasar_commerce.nes_store_catalog.is_some()),
        "seed_demo = true should seed NES demo catalog on boot"
    );
}

#[test]
fn legacy_runtime_snapshot_with_location_change_invuln_fields_loads_cleanly() {
    let dir = TempTestDir::new("legacy_invuln_snap");
    let sde = shared_sde();

    // 1. Pre-Step-2B monolith JSON containing both `location_change_invuln` and
    //    `session_change_timers.*.location_change_invul_until` loads cleanly.
    {
        let db_path = dir.path().join("legacy_monolith.sqlite");
        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open legacy sqlite"));
        let legacy_json = r#"{
            "session_change_timers": {
                "90000001": {
                    "expires_unix": 1800000010,
                    "system_id": 30000142,
                    "started_tick": 42,
                    "reason": "stargate_jump",
                    "location_change_invul_until": 1800000060
                }
            },
            "location_change_invuln": {
                "90000001": 1800000060
            },
            "scanned_signatures": [[90000001, 30000142, 555]],
            "character_scan_progress": [[[90000001, 30000142, "LEG-555"], 0.85]],
            "map_landmarks": [[1, "Gate-Ref", 10.0, 20.0, 30.0]]
        }"#;
        db.with_mut_snapshot(|snap| {
            snap.cluster_and_runtime.server_runtime_json = Some(legacy_json.to_string());
        });

        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        ctx.hydrate_server_runtime_from_db();

        {
            let st = crate::router::session_transition::get_session_change_timer(&ctx, 90_000_001)
                .expect("legacy session_change_timers entry must still load cleanly");
            assert_eq!(st.expires_unix, 1_800_000_010);
            assert_eq!(st.system_id, 30_000_142);
            assert_eq!(st.started_tick, 42);
            assert_eq!(st.reason, "stargate_jump");
        }
        assert!(ctx.has_scanned_signature(90_000_001, 30_000_142, 555));
        assert_eq!(
            ctx.get_character_scan_progress(90_000_001, 30_000_142, "LEG-555"),
            Some(0.85)
        );
    }

    // 2. Pre-Step-2B SQLite `system_checkpoint` rows containing legacy `kind = "location_change_invuln"`
    //    and `kind = "session_change_timers"` payloads with `location_change_invul_until` migrate cleanly
    //    into `snap.sp6_lifecycle.session_change_timers` on DB open, while newer `domain_rows` win on collision.
    {
        let db_path = dir.path().join("legacy_checkpoints.sqlite");
        {
            let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open cp sqlite"));
            db.with_sqlite_conn(|conn| {
                eve_db::sqlite_store::system_checkpoint::ensure_system_checkpoint_schema(conn)?;
                conn.execute(
                    "INSERT INTO domain_rows (domain, key, value) VALUES (?1, ?2, ?3)",
                    rusqlite::params![
                        eve_db::sqlite_store::domain_rows::DOMAIN_SP6_LIFECYCLE,
                        "session_change_timers/90000003",
                        r#"{"expires_unix":1900000999,"system_id":30000142,"started_tick":99,"reason":"domain_wins"}"#,
                    ],
                )
                .map_err(|e| e.to_string())?;
                conn.execute(
                    "INSERT INTO system_checkpoint (system_id, kind, key, value, updated_unix)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        0_u32,
                        "location_change_invuln",
                        "90000001",
                        "1800000060",
                        1_800_000_000_u64,
                    ],
                )
                .map_err(|e| e.to_string())?;
                conn.execute(
                    "INSERT INTO system_checkpoint (system_id, kind, key, value, updated_unix)
                     VALUES (?1, ?2, ?3, ?4, ?5), (?1, ?2, ?6, ?7, ?5)",
                    rusqlite::params![
                        0_u32,
                        "session_change_timers",
                        "90000002",
                        r#"{"expires_unix":1800000020,"system_id":30000144,"started_tick":7,"reason":"jump_drive","location_change_invul_until":1800000075}"#,
                        1_800_000_000_u64,
                        "90000003",
                        r#"{"expires_unix":1800000005,"system_id":30000144,"started_tick":1,"reason":"stale_cp"}"#,
                    ],
                )
                .map_err(|e| e.to_string())?;
                Ok::<(), String>(())
            })
            .expect("seed legacy system_checkpoint rows");
        }

        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen migrated cp sqlite"));
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        ctx.hydrate_server_runtime_from_db();

        let st = crate::router::session_transition::get_session_change_timer(&ctx, 90_000_002)
            .expect("session_change_timers checkpoint row with legacy field must migrate cleanly");
        assert_eq!(st.expires_unix, 1_800_000_020);
        assert_eq!(st.system_id, 30_000_144);
        assert_eq!(st.reason, "jump_drive");

        let winner = crate::router::session_transition::get_session_change_timer(&ctx, 90_000_003)
            .expect("colliding domain_rows timer must be retained");
        assert_eq!(winner.expires_unix, 1_900_000_999);
        assert_eq!(winner.reason, "domain_wins");

        let remaining_cp: i64 = db
            .with_sqlite_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM system_checkpoint WHERE kind = 'session_change_timers'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .expect("count remaining legacy checkpoint timers");
        assert_eq!(remaining_cp, 0);
    }

    // 3. Recorded session_change_timer survives full DB reload via domain_rows WITHOUT calling
    //    `persist_server_runtime_to_db` and writes zero rows to `system_checkpoint`.
    {
        let db_path = dir.path().join("domain_rows_no_persist_runtime.sqlite");
        let cid = 90_000_777_i64;
        {
            let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
            let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
            record_session_change_timer(&ctx, cid, 1_800_000_500, 30_000_142, 21, "stargate_jump");
            let has_cp = db
                .with_sqlite_conn(|conn| {
                    eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn)
                })
                .expect("check system_checkpoint empty");
            assert!(
                !has_cp,
                "record_session_change_timer must NOT write to system_checkpoint"
            );
        }

        let db2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
        let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));
        let reloaded = crate::router::session_transition::get_session_change_timer(&ctx2, cid)
            .expect("session_change_timer must survive full DB reload without persist_server_runtime_to_db");
        assert_eq!(reloaded.expires_unix, 1_800_000_507);
        assert_eq!(reloaded.system_id, 30_000_142);
        assert_eq!(reloaded.started_tick, 21);
        assert_eq!(reloaded.reason, "stargate_jump");
    }
}

#[test]
fn legacy_phased_asteroid_fields_checkpoints_and_monolith_migrate_preserving_db() {
    use eve_db::service_domains::PhasedAsteroidFieldState;
    use eve_db::sqlite_store::system_checkpoint::KIND_PHASED_ASTEROID_FIELDS;

    let dir = TempTestDir::new("legacy_phased_fields");
    let sde = shared_sde();
    let sys_existing = 30_002_537_u32;
    let sys_cp_migrated = 30_002_538_u32;
    let sys_mono_migrated = 30_002_539_u32;

    // 1. Legacy SQLite `system_checkpoint` rows (`KIND_PHASED_ASTEROID_FIELDS`) migrate into
    //    `snap.mining_and_ess_state.phased_asteroid_fields` without overwriting authoritative DB rows,
    //    purge from `system_checkpoint`, and perform zero DB writes on subsequent hydrations.
    {
        let db_path = dir.path().join("legacy_phased_cp.sqlite");
        {
            let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open cp sqlite"));
            let mut db_field = PhasedAsteroidFieldState::new("PHS-DB-WINS".into(), sys_existing);
            db_field.advance_fracture(0.65);
            db_field.connect_industrial_command_ship(700_101, 100);
            db.with_mut_snapshot(|snap| {
                snap.mining_and_ess_state
                    .phased_asteroid_fields
                    .insert(sys_existing, db_field);
            });

            let mut stale_cp_field =
                PhasedAsteroidFieldState::new("PHS-STALE-CP".into(), sys_existing);
            stale_cp_field.advance_fracture(0.05);
            let mut new_cp_field =
                PhasedAsteroidFieldState::new("PHS-FROM-CP".into(), sys_cp_migrated);
            new_cp_field.advance_fracture(0.30);

            db.with_sqlite_conn(|conn| {
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    sys_existing,
                    KIND_PHASED_ASTEROID_FIELDS,
                    "field",
                    &stale_cp_field,
                    1_800_000_000,
                )?;
                eve_db::sqlite_store::system_checkpoint::upsert_system_checkpoint(
                    conn,
                    sys_cp_migrated,
                    KIND_PHASED_ASTEROID_FIELDS,
                    "field",
                    &new_cp_field,
                    1_800_000_000,
                )
            })
            .expect("seed legacy phased field checkpoints");
        }

        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen cp sqlite"));
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        ctx.hydrate_server_runtime_from_db();

        db.with_snapshot(|snap| {
            let winner = snap
                .mining_and_ess_state
                .phased_asteroid_fields
                .get(&sys_existing)
                .expect("authoritative DB phased field preserved");
            assert_eq!(winner.signature_id, "PHS-DB-WINS");
            assert!(winner.phased_in);
            assert!((winner.progress - 0.75).abs() < 1e-9);

            let migrated = snap
                .mining_and_ess_state
                .phased_asteroid_fields
                .get(&sys_cp_migrated)
                .expect("legacy checkpoint phased field migrated into DB");
            assert_eq!(migrated.signature_id, "PHS-FROM-CP");
            assert!((migrated.progress - 0.40).abs() < 1e-9);
        });

        let remaining_cp: i64 = db
            .with_sqlite_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM system_checkpoint WHERE kind = ?1",
                    rusqlite::params![KIND_PHASED_ASTEROID_FIELDS],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .expect("count remaining KIND_PHASED_ASTEROID_FIELDS checkpoints");
        assert_eq!(remaining_cp, 0);

        // Second hydrate performs zero DB writes.
        let tx_before = db.tx_commit_count();
        let epoch_before = db.state_epoch();
        ctx.hydrate_server_runtime_from_db();
        assert_eq!(db.tx_commit_count(), tx_before);
        assert_eq!(db.state_epoch(), epoch_before);

        // Persisting runtime state never re-emits KIND_PHASED_ASTEROID_FIELDS rows, and both fields
        // survive full DB reopen via DOMAIN_MINING_AND_ESS.
        ctx.persist_server_runtime_to_db();
        drop(ctx);
        drop(db);

        let db2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen after persist"));
        db2.with_snapshot(|snap| {
            assert_eq!(
                snap.mining_and_ess_state
                    .phased_asteroid_fields
                    .get(&sys_existing)
                    .map(|f| f.signature_id.as_str()),
                Some("PHS-DB-WINS")
            );
            assert_eq!(
                snap.mining_and_ess_state
                    .phased_asteroid_fields
                    .get(&sys_cp_migrated)
                    .map(|f| f.signature_id.as_str()),
                Some("PHS-FROM-CP")
            );
        });
        let remaining_after_persist: i64 = db2
            .with_sqlite_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM system_checkpoint WHERE kind = ?1",
                    rusqlite::params![KIND_PHASED_ASTEROID_FIELDS],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .expect("count KIND_PHASED_ASTEROID_FIELDS after persist");
        assert_eq!(remaining_after_persist, 0);
    }

    // 2. Legacy `server_runtime_json` monolith carrying `phased_asteroid_fields` migrates missing
    //    systems without overwriting existing DB entries and writes zero `system_checkpoint` rows.
    {
        let db_path = dir.path().join("legacy_phased_monolith.sqlite");
        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open mono sqlite"));
        let db_winner = PhasedAsteroidFieldState::new("PHS-MONO-DB-WINS".into(), sys_existing);
        let stale_mono = PhasedAsteroidFieldState::new("PHS-MONO-STALE".into(), sys_existing);
        let new_mono = PhasedAsteroidFieldState::new("PHS-FROM-MONO".into(), sys_mono_migrated);
        let legacy_json = serde_json::json!({
            "phased_asteroid_fields": std::collections::HashMap::from([
                (sys_existing, stale_mono),
                (sys_mono_migrated, new_mono),
            ])
        });
        db.with_mut_snapshot(|snap| {
            snap.mining_and_ess_state
                .phased_asteroid_fields
                .insert(sys_existing, db_winner);
            snap.cluster_and_runtime.server_runtime_json = Some(legacy_json.to_string());
        });

        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        ctx.hydrate_server_runtime_from_db();

        db.with_snapshot(|snap| {
            assert_eq!(
                snap.mining_and_ess_state
                    .phased_asteroid_fields
                    .get(&sys_existing)
                    .map(|f| f.signature_id.as_str()),
                Some("PHS-MONO-DB-WINS")
            );
            assert_eq!(
                snap.mining_and_ess_state
                    .phased_asteroid_fields
                    .get(&sys_mono_migrated)
                    .map(|f| f.signature_id.as_str()),
                Some("PHS-FROM-MONO")
            );
            assert!(snap.cluster_and_runtime.server_runtime_json.is_none());
        });
        let has_cp = db
            .with_sqlite_conn(|conn| {
                eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn)
            })
            .expect("check system_checkpoint empty after monolith migration");
        assert!(!has_cp);
    }

    // 3. Direct DB-owned `phased_asteroid_fields` state survives full SQLite reopen via
    //    `DOMAIN_MINING_AND_ESS` without calling `persist_server_runtime_to_db` and writes zero
    //    `system_checkpoint` rows.
    {
        let db_path = dir.path().join("domain_rows_phased_no_persist_runtime.sqlite");
        {
            let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open domain sqlite"));
            let mut field = PhasedAsteroidFieldState::new("PHS-DOMAIN".into(), sys_existing);
            field.advance_fracture(0.5);
            db.with_mut_snapshot(|snap| {
                snap.mining_and_ess_state
                    .phased_asteroid_fields
                    .insert(sys_existing, field);
            });
            let has_cp = db
                .with_sqlite_conn(|conn| {
                    eve_db::sqlite_store::system_checkpoint::has_any_system_checkpoints(conn)
                })
                .expect("check system_checkpoint empty");
            assert!(
                !has_cp,
                "DB-owned phased_asteroid_fields must NOT write to system_checkpoint"
            );
        }

        let db2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen domain sqlite"));
        let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));
        ctx2.hydrate_server_runtime_from_db();
        db2.with_snapshot(|snap| {
            let reloaded = snap
                .mining_and_ess_state
                .phased_asteroid_fields
                .get(&sys_existing)
                .expect("phased_asteroid_fields must survive full DB reload via domain_rows");
            assert_eq!(reloaded.signature_id, "PHS-DOMAIN");
            assert!(reloaded.beacon_spawned);
            assert!((reloaded.progress - 0.6).abs() < 1e-9);
        });
    }
}

fn f2_open_ctx(sde: &Arc<eve_sde::SdeRegistry>, dir: &TempTestDir, name: &str, seed_fn: impl FnOnce(&mut eve_db::WorldStateSnapshot)) -> (Arc<WorldRepository>, ServerContext) {
    let db = Arc::new(WorldRepository::open_sqlite(&dir.path().join(name)).expect("open fighter test sqlite"));
    db.with_mut_snapshot(seed_fn);
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(sde), Arc::clone(&db));
    (db, ctx)
}

fn f2_sq(ball_id: i64, item_id: i64, ship_id: i64, tube_index: usize, sz: u32, is_abandoned: bool, mwd_active: bool) -> ActiveFighterSquadron {
    ActiveFighterSquadron { ball_id, item_id, type_id: 23_057, owner_char_id: 90_000_001, parent_ship_id: ship_id, tube_index, squadron_size: sz, target_id: None, is_abandoned, mwd_active }
}

fn f2_cluster_count(db: &WorldRepository) -> usize {
    use eve_db::sqlite_store::system_checkpoint::{load_all_checkpoints_for_kind, CLUSTER_SYSTEM_ID, KIND_FIGHTERS};
    db.with_sqlite_conn(|c| Ok::<usize, String>(load_all_checkpoints_for_kind::<serde_json::Value>(c, KIND_FIGHTERS)?.into_iter().filter(|(sid, _, _)| *sid == CLUSTER_SYSTEM_ID).count())).unwrap()
}

fn f2_hold_db_writer(db: &Arc<WorldRepository>) -> (std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let ((htx, hrx), (rtx, rrx), d) = (std::sync::mpsc::channel(), std::sync::mpsc::channel(), Arc::clone(db));
    let h = std::thread::spawn(move || d.with_mut_snapshot(|_| { htx.send(()).unwrap(); let _ = rrx.recv(); }));
    hrx.recv().unwrap();
    (rtx, h)
}

async fn f2_spawn_unhydrated(db: &Arc<WorldRepository>, ctx: &ServerContext, sys: u32) -> crate::system_actor::SystemHandle {
    let held = f2_hold_db_writer(db);
    let h = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx.systems); move || r.get_or_spawn(sys) }).await.unwrap();
    let _ = held.0.send(());
    held.1.join().unwrap();
    h
}

fn f2_break_cp_table(db: &WorldRepository, broken: bool) {
    let sql = if broken { "ALTER TABLE system_checkpoint RENAME TO system_checkpoint_bak; CREATE TABLE system_checkpoint(broken INT);" }
        else { "DROP TABLE system_checkpoint; ALTER TABLE system_checkpoint_bak RENAME TO system_checkpoint;" };
    db.with_sqlite_conn(|c| c.execute_batch(sql).map_err(|e| e.to_string())).unwrap();
}

fn f2_make_hook_gate() -> Arc<(std::sync::Mutex<u8>, std::sync::Condvar)> { Arc::new((std::sync::Mutex::new(0u8), std::sync::Condvar::new())) }
fn f2_hold_gate(g: &(std::sync::Mutex<u8>, std::sync::Condvar), secs: u64) {
    let mut st = g.0.lock().unwrap();
    *st = 1;
    g.1.notify_all();
    while *st < 2 {
        let (n, r) = g.1.wait_timeout(st, std::time::Duration::from_secs(secs)).unwrap();
        st = n;
        if r.timed_out() { break; }
    }
}
fn f2_install_hold(gate: &Arc<(std::sync::Mutex<u8>, std::sync::Condvar)>, target: u32) -> Arc<dyn Fn(u32, u64) + Send + Sync> {
    let g = Arc::clone(gate);
    Arc::new(move |sid, _| if sid == target { f2_hold_gate(&g, 5); })
}
fn f2_wait_entered(gate: &Arc<(std::sync::Mutex<u8>, std::sync::Condvar)>) {
    let mut st = gate.0.lock().unwrap();
    while *st == 0 { let (n, r) = gate.1.wait_timeout(st, std::time::Duration::from_secs(5)).unwrap(); st = n; assert!(!r.timed_out(), "timed out waiting for hook entry"); }
}
fn f2_release_gate(gate: &Arc<(std::sync::Mutex<u8>, std::sync::Condvar)>) { *gate.0.lock().unwrap() = 2; gate.1.notify_all(); }
fn f2_seed_cp(db: &WorldRepository, sys: u32, rows: &[(String, serde_json::Value)], ts: u64) {
    db.with_sqlite_conn(|c| eve_db::sqlite_store::system_checkpoint::replace_system_checkpoints_for_kind(c, sys, eve_db::sqlite_store::system_checkpoint::KIND_FIGHTERS, rows, ts)).unwrap();
}
fn f2_commit(ship_id: i64, tube_index: usize, fighter_item_id: i64, sde: &Arc<eve_sde::SdeRegistry>) -> crate::system_actor::FighterTubeOp {
    crate::system_actor::FighterTubeOp::CommitLoad { ship_id, tube_index, fighter_item_id, carrier_type_id: 23_915, fighter_type_id: 23_057, sde: Arc::clone(sde) }
}
async fn f2_shutdown(h: &crate::system_actor::SystemHandle) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    h.cmd_tx.send(crate::system_actor::SystemCommand::ShutdownActor { reply: tx }).await.unwrap();
    let _ = rx.await;
    h.cmd_tx.closed().await;
}

#[tokio::test]
async fn system_actor_fighters_persist_per_system_and_migrate_legacy_one_way() {
    use eve_db::sqlite_store::system_checkpoint::{load_all_checkpoints_for_kind, CLUSTER_SYSTEM_ID, KIND_FIGHTERS};
    let (sde, dir, (sys_jita, ship_id, fid)) = (shared_sde(), TempTestDir::new("fighters_actor_persist"), (30_000_142_u32, 880_001_001_i64, 880_001_002_i64));
    {
        let (db, ctx) = f2_open_ctx(&sde, &dir, "actor_roundtrip.sqlite", |s| { s.system_states.insert(sys_jita, SystemDynamicState { solar_system_id: sys_jita, ..Default::default() }); });
        let sys_h = ctx.systems.get_or_spawn(sys_jita);
        local_fighter_helpers::insert_active_fighter_in_system(&ctx, sys_jita, fid, f2_sq(fid, fid, ship_id, 1, 7, false, true));
        local_fighter_helpers::set_fighter_tube_load_in_system(&ctx, sys_jita, ship_id, 1, fid);
        local_fighter_helpers::set_fighter_ability_cooldown_in_system(&ctx, sys_jita, fid, 0, 4242);
        local_fighter_helpers::set_fighter_ability_charges_used_in_system(&ctx, sys_jita, fid, 2, 3);
        local_fighter_helpers::set_fighter_unit_damage_accum_in_system(&ctx, sys_jita, fid, 18.5);
        local_fighter_helpers::set_fighter_tube_rearm_until_in_system(&ctx, sys_jita, ship_id, 1, 9_999);
        assert!(sys_h.flush_fighter_checkpoint().await.expect("flush fighter cp") >= 6);
        ctx.sync_runtime_to_db();
        let cp_systems: Vec<u32> = db.with_sqlite_conn(|c| Ok::<Vec<u32>, String>(load_all_checkpoints_for_kind::<serde_json::Value>(c, KIND_FIGHTERS)?.into_iter().map(|(sid, _, _)| sid).collect())).unwrap();
        assert!(!cp_systems.is_empty() && cp_systems.iter().all(|&sid| sid == sys_jita));
    }
    {
        let db2 = Arc::new(WorldRepository::open_sqlite(&dir.path().join("actor_roundtrip.sqlite")).expect("reopen sqlite"));
        let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));
        let fg = &ctx2.systems.get_or_spawn(sys_jita).view().fighters;
        assert_eq!((fg.active_fighters.get(&fid).map(|s| s.squadron_size), fg.tube_loads.get(&(ship_id, 1)).map(|&(id, _)| id), fg.cooldown_state.get(&(fid, 0)), fg.charge_state.get(&(fid, 2)), fg.unit_damage_accum.get(&fid), fg.tube_rearm_until.get(&(ship_id, 1))), (Some(7), Some(fid), Some(&4242), Some(&3), Some(&18.5), Some(&9_999)));
        local_fighter_helpers::clear_all_fighter_state(&ctx2);
        assert_eq!(db2.with_sqlite_conn(|c| Ok::<usize, String>(load_all_checkpoints_for_kind::<serde_json::Value>(c, KIND_FIGHTERS)?.len())).unwrap(), 0);
    }
    {
        let (db, ctx) = f2_open_ctx(&sde, &dir, "legacy_fallback.sqlite", |s| {
            seed_fighter_system_snapshot(s, sys_jita, ship_id, &[(fid, ship_id, eve_db::InventoryFlag::FighterBay, true)]);
        });
        f2_seed_cp(&db, CLUSTER_SYSTEM_ID, &[
            (format!("sq|{fid}"), serde_json::json!({ "Squadron": f2_sq(fid, fid, ship_id, 0, 8, false, false) })),
            (format!("tl|{ship_id}|0"), serde_json::json!({ "TubeLoad": [[ship_id, 0], fid] })),
            (format!("da|{fid}"), serde_json::json!({ "UnitDamageAccum": [fid, 27.25] })),
            (format!("tr|{ship_id}|0"), serde_json::json!({ "TubeRearmUntil": [[ship_id, 0], 55555] })),
        ], 100);
        let sys_h = ctx.systems.get_or_spawn(sys_jita);
        let _ = sys_h.wait_for_post_unlock_barrier().await;
        let fg = &sys_h.view().fighters;
        assert_eq!((fg.active_fighters.get(&fid).map(|s| s.squadron_size), fg.tube_loads.get(&(ship_id, 0)).map(|&(id, _)| id), fg.unit_damage_accum.get(&fid), fg.tube_rearm_until.get(&(ship_id, 0))), (Some(8), Some(fid), Some(&27.25), Some(&55_555)));
        assert_eq!(f2_cluster_count(&db), 0);
        ctx.sync_runtime_to_db();
    }
}

fn seed_fighter_system_snapshot(s: &mut eve_db::WorldStateSnapshot, sys_id: u32, ship_id: i64, fighters: &[(i64, i64, eve_db::InventoryFlag, bool)]) {
    s.system_states.insert(sys_id, SystemDynamicState { solar_system_id: sys_id, ..Default::default() });
    s.items.insert(ship_id, eve_db::InventoryItemRecord { item_id: ship_id, type_id: 23_915, owner_id: 90_000_001, location_id: sys_id as i64, flag: eve_db::InventoryFlag::None, quantity: 1, singleton: true, ..Default::default() });
    for &(iid, loc_id, flag, singleton) in fighters {
        s.items.insert(iid, eve_db::InventoryItemRecord { item_id: iid, type_id: 23_057, owner_id: 90_000_001, location_id: loc_id, flag, quantity: 9, singleton, ..Default::default() });
    }
}

#[tokio::test]
async fn r2_f04_cluster_migration_ball_id_ne_item_id() {
    use eve_db::sqlite_store::system_checkpoint::CLUSTER_SYSTEM_ID;
    let (sde, dir, (sys_jita, ship_id, item_id, ball_id)) = (shared_sde(), TempTestDir::new("f04_cluster_mig"), (30_000_142_u32, 880_002_001_i64, 880_002_101_i64, 990_002_101_i64));
    {
        let (db, ctx) = f2_open_ctx(&sde, &dir, "legacy_f04.sqlite", |s| {
            seed_fighter_system_snapshot(s, sys_jita, ship_id, &[(item_id, sys_jita as i64, eve_db::InventoryFlag::None, true)]);
        });
        f2_seed_cp(&db, CLUSTER_SYSTEM_ID, &[
            (format!("cd|{ball_id}|0"), serde_json::json!({ "Cooldown": [[ball_id, 0], 5_555] })),
            (format!("ch|{ball_id}|2"), serde_json::json!({ "Charge": [[ball_id, 2], 4] })),
            (format!("da|{ball_id}"), serde_json::json!({ "UnitDamageAccum": [ball_id, 19.25] })),
            (format!("sq|{ball_id}"), serde_json::json!({ "Squadron": f2_sq(ball_id, item_id, ship_id, 0, 7, false, true) })),
            (format!("tl|{ship_id}|0"), serde_json::json!({ "TubeLoad": [[ship_id, 0], item_id] })),
            (format!("tr|{ship_id}|1"), serde_json::json!({ "TubeRearmUntil": [[ship_id, 1], 77_777] })),
        ], 100);
        let sys_h = ctx.systems.get_or_spawn(sys_jita);
        let _ = sys_h.wait_for_post_unlock_barrier().await;
        let fg = &sys_h.view().fighters;
        assert_eq!((fg.active_fighters.get(&ball_id).map(|s| s.item_id), fg.cooldown_state.get(&(ball_id, 0)), fg.charge_state.get(&(ball_id, 2)), fg.tube_loads.get(&(ship_id, 0)), fg.unit_damage_accum.get(&ball_id), fg.tube_rearm_until.get(&(ship_id, 1))), (Some(item_id), Some(&5_555), Some(&4), Some(&(item_id, 23_057)), Some(&19.25), Some(&77_777)));
        assert_eq!(f2_cluster_count(&db), 0);
        local_fighter_helpers::clear_all_fighter_state(&ctx);
    }
    let db2 = Arc::new(WorldRepository::open_sqlite(&dir.path().join("legacy_f04.sqlite")).expect("reopen f04 sqlite"));
    let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));
    let fg2 = &ctx2.systems.get_or_spawn(sys_jita).view().fighters;
    assert!(fg2.unit_damage_accum.is_empty() && fg2.tube_rearm_until.is_empty() && fg2.cooldown_state.is_empty() && fg2.charge_state.is_empty());
}

#[tokio::test]
async fn r2_f05_precheck_and_failed_cold_tube_op_preserve_state() {
    use crate::system_actor::FighterTubeOp;
    let (sde, dir, (sys_jita, ship_id, f1_id, f2_id)) = (shared_sde(), TempTestDir::new("f05_cold_tube"), (30_000_142_u32, 880_003_001_i64, 880_003_101_i64, 880_003_102_i64));
    let (_, ctx) = f2_open_ctx(&sde, &dir, "cold_f05.sqlite", |s| seed_fighter_system_snapshot(s, sys_jita, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false), (f2_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    assert!(ctx.systems.get_handle(sys_jita).is_none());
    ctx.systems.load_or_unload_fighter_tube(sys_jita, f2_commit(ship_id, 0, f1_id, &sde)).await.unwrap();
    let (pre_res, commit_res) = tokio::join!(
        ctx.systems.load_or_unload_fighter_tube(sys_jita, FighterTubeOp::PreCheckLoad { ship_id, tube_index: 2, fighter_item_id: f2_id }),
        ctx.systems.load_or_unload_fighter_tube(sys_jita, f2_commit(ship_id, 1, f2_id, &sde)),
    );
    assert!(matches!(pre_res, Ok(None)) || matches!(&pre_res, Err(e) if e.code == "FighterAlreadyLoaded"));
    assert!(commit_res.is_ok());
    let fail = ctx.systems.load_or_unload_fighter_tube(sys_jita, f2_commit(ship_id, 2, f1_id, &sde)).await.unwrap_err();
    assert_eq!(fail.code, "FighterAlreadyLoadedInTube");
    let snap = ctx.systems.snapshot_fighters_for_system(sys_jita);
    assert_eq!((snap.tube_loads.get(&(ship_id, 0)), snap.tube_loads.get(&(ship_id, 1))), (Some(&(f1_id, 23_057)), Some(&(f2_id, 23_057))));
    assert!(ctx.systems.get_handle(sys_jita).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r3_f2_01_cold_guard_cleans_preempted_loading_and_dead_live_and_transfer_waits_stopping() {
    use crate::system_actor::{SystemLifecycleState, SystemRegistry};
    let (sde, dir, (sys_a, sys_b, ship_id, f1_id, f2_id)) = (shared_sde(), TempTestDir::new("r3_f2_01"), (30_000_142_u32, 30_002_187_u32, 880_004_001_i64, 880_004_101_i64, 880_004_102_i64));
    let (_, ctx) = f2_open_ctx(&sde, &dir, "r3_f2_01.sqlite", |s| {
        seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false), (f2_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]);
        s.system_states.insert(sys_b, SystemDynamicState { solar_system_id: sys_b, ..Default::default() });
    });

    // 1. PreemptedLoading clears phase immediately so Cold ops succeed WHILE wake_a is still in flight.
    let load_gate = f2_make_hook_gate();
    ctx.systems.set_before_publish_hook_for_test(Some(f2_install_hold(&load_gate, sys_a)));
    let wake_a = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx.systems); move || r.wake_for_session_arrival(sys_a, crate::system_actor::SessionArrivalWakeReason::LoginInSpace) });
    f2_wait_entered(&load_gate);
    assert!(ctx.systems.stop_system(sys_a).await);
    ctx.systems.load_or_unload_fighter_tube(sys_a, f2_commit(ship_id, 0, f1_id, &sde)).await.expect("PreemptedLoading allows Cold ops");
    ctx.systems.abandon_fighters_in_cold_db(sys_a, 90_000_001, ship_id, &std::collections::HashSet::new()).expect("sync abandon succeeds");
    ctx.systems.set_before_publish_hook_for_test(None);
    f2_release_gate(&load_gate);
    assert!(wake_a.await.unwrap().is_err());
    assert_eq!(ctx.systems.snapshot_fighters_for_system(sys_a).tube_loads.get(&(ship_id, 0)), Some(&(f1_id, 23_057)));

    // 2. stop_dead_live_to_cold clears live slot state so Cold ops proceed.
    let h_a = ctx.systems.get_or_spawn(sys_a);
    f2_shutdown(&h_a).await;
    assert!(!ctx.systems.stop_system(sys_a).await);
    ctx.systems.load_or_unload_fighter_tube(sys_a, f2_commit(ship_id, 1, f2_id, &sde)).await.expect("stop_dead_live_to_cold cleans slot");

    let _ = ctx.systems.get_or_spawn(sys_b);
    let stop_gate = f2_make_hook_gate();
    ctx.systems.set_before_stop_finish_hook_for_test(Some(f2_install_hold(&stop_gate, sys_b)));
    let stop_b = tokio::spawn({ let r = Arc::clone(&ctx.systems); async move { r.stop_system(sys_b).await } });
    f2_wait_entered(&stop_gate);
    assert_eq!(ctx.systems.system_lifecycle_state(sys_b), SystemLifecycleState::Stopping);
    let xfer = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx.systems); move || r.transfer_ship_fighter_tubes(sys_a, sys_b, ship_id) });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    ctx.systems.set_before_stop_finish_hook_for_test(None);
    f2_release_gate(&stop_gate);
    assert!(stop_b.await.unwrap());
    xfer.await.unwrap().expect("transfer across Stopping succeeds");
    let dest_fg = ctx.systems.snapshot_fighters_for_system(sys_b);
    assert_eq!((dest_fg.tube_loads.get(&(ship_id, 0)), dest_fg.tube_loads.get(&(ship_id, 1))), (Some(&(f1_id, 23_057)), Some(&(f2_id, 23_057))));
    assert!(ctx.systems.snapshot_fighters_for_system(sys_a).tube_loads.is_empty());

    let reg_nodb = Arc::new(SystemRegistry::new());
    let ha_nodb = tokio::task::spawn_blocking({ let r = Arc::clone(&reg_nodb); move || r.get_or_spawn(sys_a) }).await.unwrap();
    ha_nodb.load_or_unload_fighter_tube(f2_commit(ship_id, 0, f1_id, &sde)).await.unwrap();
    assert!(reg_nodb.transfer_ship_fighter_tubes(sys_a, sys_b, ship_id).is_err() && ha_nodb.view().fighters.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));
    drop(ha_nodb);
    let _ = reg_nodb.stop_system(sys_a).await;
}

#[tokio::test]
async fn r3_f2_02_cold_unload_and_transfer_delete_migrated_cluster_rows() {
    use crate::system_actor::FighterTubeOp;
    use eve_db::sqlite_store::system_checkpoint::CLUSTER_SYSTEM_ID;
    let (sde, dir, (sys_jita, sys_amarr, ship_id, f1_id, f2_id)) = (shared_sde(), TempTestDir::new("r3_f2_02"), (30_000_142_u32, 30_002_187_u32, 880_005_001_i64, 880_005_101_i64, 880_005_102_i64));
    let (db, ctx) = f2_open_ctx(&sde, &dir, "r3_f2_02.sqlite", |s| {
        seed_fighter_system_snapshot(s, sys_jita, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false), (f2_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]);
        s.system_states.insert(sys_amarr, SystemDynamicState { solar_system_id: sys_amarr, ..Default::default() });
    });
    f2_seed_cp(&db, CLUSTER_SYSTEM_ID, &[(format!("tl|{ship_id}|0"), serde_json::json!({ "TubeLoad": [[ship_id, 0], f1_id] })), (format!("tl|{ship_id}|1"), serde_json::json!({ "TubeLoad": [[ship_id, 1], f2_id] }))], 100);
    assert_eq!(ctx.systems.load_or_unload_fighter_tube(sys_jita, FighterTubeOp::Unload { ship_id, tube_index: 0 }).await.unwrap(), Some(f1_id));
    assert!(ctx.systems.get_handle(sys_jita).is_none() && f2_cluster_count(&db) == 0);
    let snap = ctx.systems.snapshot_fighters_for_system(sys_jita);
    assert!(snap.tube_loads.get(&(ship_id, 0)).is_none() && snap.tube_loads.get(&(ship_id, 1)) == Some(&(f2_id, 23_057)));

    f2_seed_cp(&db, CLUSTER_SYSTEM_ID, &[(format!("tl|{ship_id}|0"), serde_json::json!({ "TubeLoad": [[ship_id, 0], f1_id] }))], 101);
    ctx.systems.transfer_ship_fighter_tubes(sys_jita, sys_amarr, ship_id).expect("cold transfer");
    let amarr_fg = ctx.systems.snapshot_fighters_for_system(sys_amarr);
    assert!(f2_cluster_count(&db) == 0 && (amarr_fg.tube_loads.get(&(ship_id, 0)), amarr_fg.tube_loads.get(&(ship_id, 1))) == (Some(&(f1_id, 23_057)), Some(&(f2_id, 23_057))));

    ctx.systems.load_or_unload_fighter_tube(sys_jita, f2_commit(ship_id, 0, f1_id, &sde)).await.unwrap();
    f2_seed_cp(&db, CLUSTER_SYSTEM_ID, &[(format!("tl|{ship_id}|1"), serde_json::json!({ "TubeLoad": [[ship_id, 1], f2_id] }))], 102);
    db.with_sqlite_conn(|c| c.execute_batch("CREATE TRIGGER fail_cluster_del BEFORE DELETE ON system_checkpoint WHEN OLD.system_id = 0 BEGIN SELECT RAISE(ABORT, 'injected_cluster_del_fail'); END;").map_err(|e| e.to_string())).unwrap();
    assert!(ctx.systems.load_or_unload_fighter_tube(sys_jita, FighterTubeOp::Unload { ship_id, tube_index: 0 }).await.is_err());
    let jita_rb = ctx.systems.snapshot_fighters_for_system(sys_jita);
    assert!((jita_rb.tube_loads.get(&(ship_id, 0)), jita_rb.tube_loads.get(&(ship_id, 1))) == (Some(&(f1_id, 23_057)), Some(&(f2_id, 23_057))));
    db.with_sqlite_conn(|c| c.execute_batch("DROP TRIGGER fail_cluster_del;").map_err(|e| e.to_string())).unwrap();
    assert_eq!(ctx.systems.load_or_unload_fighter_tube(sys_jita, FighterTubeOp::Unload { ship_id, tube_index: 0 }).await.unwrap(), Some(f1_id));
    assert_eq!(f2_cluster_count(&db), 0);
    assert_eq!(ctx.systems.get_or_spawn(sys_jita).view().fighters.tube_loads.iter().map(|(&k, &v)| (k, v)).collect::<Vec<_>>(), vec![((ship_id, 1), (f2_id, 23_057))]);
}

#[tokio::test]
async fn r4_f2_02_serialized_rev_and_retired_gen_rejects_stale_and_post_stop_flush() {
    use crate::system_actor::{persist_live_fighter_snapshot_sync, FighterTubeOp};
    let (sde, dir, (sys_a, ship_id, f1_id, f2_id)) = (shared_sde(), TempTestDir::new("r4_f2_02"), (30_000_142_u32, 880_006_001_i64, 880_006_101_i64, 880_006_102_i64));
    let (db, ctx) = f2_open_ctx(&sde, &dir, "r4_f2_02.sqlite", |s| seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false), (f2_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    let h_a = ctx.systems.get_or_spawn(sys_a);
    local_fighter_helpers::set_fighter_tube_load_in_system(&ctx, sys_a, ship_id, 0, f1_id);
    let (snap1, coord) = h_a
        .test_with_actor_state_async(|st| {
            (
                st.take_fighter_checkpoint_snapshot().unwrap(),
                Arc::clone(&st.fighters_persist),
            )
        })
        .await;
    local_fighter_helpers::set_fighter_tube_load_in_system(&ctx, sys_a, ship_id, 1, f2_id);
    let snap2 = h_a
        .test_with_actor_state_async(|st| st.take_fighter_checkpoint_snapshot().unwrap())
        .await;
    assert!(persist_live_fighter_snapshot_sync(&db, sys_a, &coord, &snap2, &h_a.fighter_ctx.dirty_stamp, false).unwrap() >= 2);
    assert!(!h_a.test_with_actor_state_async(|st| st.is_fighters_dirty()).await);
    assert_eq!(persist_live_fighter_snapshot_sync(&db, sys_a, &coord, &snap1, &h_a.fighter_ctx.dirty_stamp, false).unwrap(), 0);
    assert_eq!(crate::system_actor::load_cold_fighters_for_system(&db, Some(&sde), sys_a).unwrap().tube_loads.len(), 2);

    local_fighter_helpers::set_fighter_unit_damage_accum_in_system(&ctx, sys_a, f1_id, 55.0);
    let stale_after_stop = h_a
        .test_with_actor_state_async(|st| st.take_fighter_checkpoint_snapshot().unwrap())
        .await;
    drop(h_a);
    assert!(ctx.systems.stop_system(sys_a).await);
    assert_eq!(ctx.systems.load_or_unload_fighter_tube(sys_a, FighterTubeOp::Unload { ship_id, tube_index: 1 }).await.unwrap(), Some(f2_id));
    let detached = std::sync::atomic::AtomicU64::new(0);
    assert_eq!(persist_live_fighter_snapshot_sync(&db, sys_a, &coord, &stale_after_stop, &detached, false).unwrap(), 0);
    assert!(ctx.systems.snapshot_fighters_for_system(sys_a).tube_loads.get(&(ship_id, 1)).is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn r4_f2_04_current_thread_preempted_loading_allows_sync_and_async_cold_ops() {
    let (sde, dir, (sys_a, sys_b, ship_id, f1_id)) = (shared_sde(), TempTestDir::new("r4_f2_04"), (30_000_142_u32, 30_002_187_u32, 880_008_001_i64, 880_008_101_i64));
    let (_, ctx) = f2_open_ctx(&sde, &dir, "r4_f2_04.sqlite", |s| {
        seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]);
        s.system_states.insert(sys_b, SystemDynamicState { solar_system_id: sys_b, ..Default::default() });
    });
    let gate = f2_make_hook_gate();
    ctx.systems.set_before_publish_hook_for_test(Some(f2_install_hold(&gate, sys_a)));
    let (rt, reg_wake) = (tokio::runtime::Handle::current(), Arc::clone(&ctx.systems));
    let wake_thread = std::thread::spawn(move || { let _g = rt.enter(); reg_wake.wake_for_session_arrival(sys_a, crate::system_actor::SessionArrivalWakeReason::LoginInSpace) });
    f2_wait_entered(&gate);
    assert!(ctx.systems.stop_system(sys_a).await);
    ctx.systems.load_or_unload_fighter_tube(sys_a, f2_commit(ship_id, 0, f1_id, &sde)).await.unwrap();
    ctx.systems.transfer_ship_fighter_tubes(sys_a, sys_b, ship_id).unwrap();
    ctx.systems.abandon_fighters_in_cold_db(sys_b, 90_000_001, ship_id, &std::collections::HashSet::new()).unwrap();
    ctx.systems.set_before_publish_hook_for_test(None);
    f2_release_gate(&gate);
    assert!(wake_thread.join().unwrap().is_err());
    assert_eq!(ctx.systems.snapshot_fighters_for_system(sys_b).tube_loads.get(&(ship_id, 0)), Some(&(f1_id, 23_057)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r5_f2_01_writer_contention_hydrates_lazily_without_deadlock_or_sqlite_wipe() {
    let (sde, (sys_a, ship_id, f1_id)) = (shared_sde(), (30_000_142_u32, 880_009_001_i64, 880_009_101_i64));
    let db_mem = Arc::new(WorldRepository::with_demo_seed());
    db_mem.with_mut_snapshot(|s| seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    let rows = vec![(format!("tl|{ship_id}|0"), serde_json::json!({ "TubeLoadTyped": [[ship_id, 0], f1_id, 23_057] })), (format!("re|{ship_id}|0"), serde_json::json!({ "TubeRearmUntil": [[ship_id, 0], 88_888] }))];
    f2_seed_cp(&db_mem, sys_a, &rows, 100);
    let ctx_mem = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db_mem));

    let held = f2_hold_db_writer(&db_mem);
    let sys_h = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx_mem.systems); move || r.get_or_spawn(sys_a) }).await.unwrap();
    assert!(sys_h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await);
    local_fighter_helpers::set_fighter_tube_rearm_until_in_system(&ctx_mem, sys_a, ship_id, 1, 77_777);
    assert_eq!(sys_h.flush_fighter_checkpoint().await.unwrap(), 0, "unhydrated actor must not wipe SQLite");
    let _ = held.0.send(());
    held.1.join().unwrap();
    assert_eq!(crate::system_actor::load_cold_fighters_for_system(&db_mem, Some(&sde), sys_a).unwrap().tube_loads.get(&(ship_id, 0)), Some(&(f1_id, 23_057)));

    assert!(ctx_mem.systems.flush_system_fighter_checkpoint_sync(sys_a) >= 3);
    assert!(!sys_h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await);
    let cold_after = crate::system_actor::load_cold_fighters_for_system(&db_mem, Some(&sde), sys_a).unwrap();
    assert_eq!((cold_after.tube_loads.get(&(ship_id, 0)), cold_after.tube_rearm_until.get(&(ship_id, 0)), cold_after.tube_rearm_until.get(&(ship_id, 1))), (Some(&(f1_id, 23_057)), Some(&88_888), Some(&77_777)));

    let dir = TempTestDir::new("r5_f2_01_wal");
    let (db_wal, ctx_wal) = f2_open_ctx(&sde, &dir, "wal.sqlite", |s| seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    f2_seed_cp(&db_wal, sys_a, &rows, 100);
    let held_wal = f2_hold_db_writer(&db_wal);
    let h_wal = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx_wal.systems); move || r.get_or_spawn(sys_a) }).await.unwrap();
    assert!(!h_wal.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await && h_wal.view().fighters.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));
    let _ = held_wal.0.send(());
    held_wal.1.join().unwrap();
}

#[tokio::test]
async fn r5_f2_03_live_legacy_migration_preserves_live_mutations_and_rejects_stale_snapshot() {
    use crate::system_actor::persist_live_fighter_snapshot_sync;
    let (sde, dir, (sys_jita, ship_id, f1_id, f2_id)) = (shared_sde(), TempTestDir::new("r5_f2_03"), (30_000_142_u32, 880_010_001_i64, 880_010_101_i64, 880_010_102_i64));
    let (db, ctx) = f2_open_ctx(&sde, &dir, "r5_f2_03.sqlite", |s| seed_fighter_system_snapshot(s, sys_jita, ship_id, &[(f1_id, sys_jita as i64, eve_db::InventoryFlag::None, true), (f2_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    let h = ctx.systems.get_or_spawn(sys_jita);
    local_fighter_helpers::set_fighter_tube_load_in_system(&ctx, sys_jita, ship_id, 1, f2_id);
    let (stale_snap, coord) = h
        .test_with_actor_state_async(|st| {
            (
                st.take_fighter_checkpoint_snapshot().unwrap(),
                Arc::clone(&st.fighters_persist),
            )
        })
        .await;
    local_fighter_helpers::set_fighter_unit_damage_accum_in_system(&ctx, sys_jita, f2_id, 99.0);

    let mut legacy = std::collections::HashMap::new();
    legacy.insert(f1_id, f2_sq(f1_id, f1_id, ship_id, 0, 6, false, false));
    crate::system_actor::migrate_legacy_monolith_fighters_one_way(&db, Some(&sde), &ctx.systems, legacy, vec![], vec![], vec![((ship_id, 0), f1_id)]);
    let fg = &h.view().fighters;
    assert_eq!((fg.tube_loads.get(&(ship_id, 0)), fg.tube_loads.get(&(ship_id, 1)), fg.unit_damage_accum.get(&f2_id), fg.active_fighters.get(&f1_id).map(|s| s.squadron_size)), (Some(&(f1_id, 23_057)), Some(&(f2_id, 23_057)), Some(&99.0), Some(6)));
    assert_eq!(persist_live_fighter_snapshot_sync(&db, sys_jita, &coord, &stale_snap, &h.fighter_ctx.dirty_stamp, false).unwrap(), 0);
    let persisted = crate::system_actor::load_cold_fighters_for_system(&db, Some(&sde), sys_jita).unwrap();
    assert_eq!((persisted.tube_loads.get(&(ship_id, 0)), persisted.unit_damage_accum.get(&f2_id)), (Some(&(f1_id, 23_057)), Some(&99.0)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r5_f2_04_cold_op_racing_finish_stopping_slot_completes_without_exhaustion() {
    use crate::system_actor::FighterTubeOp;
    let (sde, dir, (sys_a, ship_id, f1_id)) = (shared_sde(), TempTestDir::new("r5_f2_04"), (30_000_142_u32, 880_011_001_i64, 880_011_101_i64));
    let (_, ctx) = f2_open_ctx(&sde, &dir, "r5_f2_04.sqlite", |s| seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    for i in 0..4_u64 {
        let _ = ctx.systems.get_or_spawn(sys_a);
        let gate = f2_make_hook_gate();
        ctx.systems.set_before_stop_finish_hook_for_test(Some(f2_install_hold(&gate, sys_a)));
        let stop = tokio::spawn({ let r = Arc::clone(&ctx.systems); async move { r.stop_system(sys_a).await } });
        f2_wait_entered(&gate);
        let cold_sync = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx.systems); move || r.abandon_fighters_in_cold_db(sys_a, 90_000_001, ship_id, &std::collections::HashSet::new()) });
        let cold_async = tokio::spawn({ let (r, s) = (Arc::clone(&ctx.systems), Arc::clone(&sde)); async move {
            let op = if i % 2 == 0 { f2_commit(ship_id, 0, f1_id, &s) } else { FighterTubeOp::Unload { ship_id, tube_index: 0 } };
            r.load_or_unload_fighter_tube(sys_a, op).await
        } });
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        ctx.systems.set_before_stop_finish_hook_for_test(None);
        f2_release_gate(&gate);
        assert!(stop.await.unwrap());
        cold_sync.await.unwrap().expect("cold_sync abandon ok");
        cold_async.await.unwrap().expect("cold_async tube op ok");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_f2_01_concurrent_and_late_hydration_noop_prevents_resurrection() {
    use crate::system_actor::{FighterTubeOp, SystemFighterState};
    let (sde, (sys_a, ship_id, f1_id, f2_id)) = (shared_sde(), (30_000_142_u32, 880_012_001_i64, 880_012_101_i64, 880_012_102_i64));
    let db = Arc::new(WorldRepository::with_demo_seed());
    db.with_mut_snapshot(|s| seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false), (f2_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]));
    let rows = vec![(format!("tl:{ship_id}:0"), serde_json::json!({ "TubeLoadTyped": [[ship_id, 0], f1_id, 23_057] })), (format!("tl:{ship_id}:1"), serde_json::json!({ "TubeLoadTyped": [[ship_id, 1], f2_id, 23_057] }))];
    f2_seed_cp(&db, sys_a, &rows, 100);
    let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));

    let h = f2_spawn_unhydrated(&db, &ctx, sys_a).await;
    assert!(h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await);
    // Error during HydrateFlight must release flight slot cleanly so waiters retry and hydrate.
    f2_break_cp_table(&db, true);
    assert!(ctx.systems.ensure_live_fighters_hydrated_async(sys_a, &h).await.is_err() && h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await);
    f2_break_cp_table(&db, false);

    let bar = Arc::new(tokio::sync::Barrier::new(3));
    let a1 = tokio::spawn({ let (r, hh, b) = (Arc::clone(&ctx.systems), h.clone(), Arc::clone(&bar)); async move { b.wait().await; r.ensure_live_fighters_hydrated_async(sys_a, &hh).await } });
    let a2 = tokio::spawn({ let (r, hh, b) = (Arc::clone(&ctx.systems), h.clone(), Arc::clone(&bar)); async move { b.wait().await; r.ensure_live_fighters_hydrated_async(sys_a, &hh).await } });
    let s1 = tokio::task::spawn_blocking({ let (r, hh, b) = (Arc::clone(&ctx.systems), h.clone(), Arc::clone(&bar)); move || { tokio::runtime::Handle::current().block_on(b.wait()); r.ensure_live_fighters_hydrated_sync(sys_a, &hh) } });
    assert!(a1.await.unwrap().is_ok() && a2.await.unwrap().is_ok() && s1.await.unwrap().is_ok());
    assert!(!h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await && h.view().fighters.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));

    // Unload tube 0, verify stale hydration MergeFighterState does not resurrect it, and PreCheckLoad stays clean.
    assert_eq!(ctx.systems.load_or_unload_fighter_tube(sys_a, FighterTubeOp::Unload { ship_id, tube_index: 0 }).await.unwrap(), Some(f1_id));
    let mut stale = SystemFighterState::default();
    stale.tube_loads.insert((ship_id, 0), (f1_id, 23_057));
    let _ = h.merge_fighter_state_async(stale, false, true).await.unwrap();
    assert!(h.view().fighters.tube_loads.get(&(ship_id, 0)).is_none());
    h.flush_fighter_checkpoint().await.unwrap();
    let _ = ctx.systems.load_or_unload_fighter_tube(sys_a, FighterTubeOp::PreCheckLoad { ship_id, tube_index: 1, fighter_item_id: f2_id }).await;
    assert!(!h.test_with_actor_state_async(|st| st.is_fighters_dirty()).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_f2_03_unhydrated_eviction_and_shutdown_preserve_mutations_and_live_paths_hydrate() {
    use crate::system_actor::load_cold_fighters_for_system;
    let (sde, (sys_a, ship_id, f1_id, f_ab, f_kill)) = (shared_sde(), (30_000_142_u32, 880_013_001_i64, 880_013_101_i64, 880_013_102_i64, 880_013_103_i64));
    let spawn_unhydrated = |rows: Vec<(String, serde_json::Value)>| {
        let db = Arc::new(WorldRepository::with_demo_seed());
        db.with_mut_snapshot(|s| seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false), (f_ab, sys_a as i64, eve_db::InventoryFlag::None, false), (f_kill, sys_a as i64, eve_db::InventoryFlag::None, false)]));
        f2_seed_cp(&db, sys_a, &rows, 100);
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        (db, ctx)
    };
    let base_rows = vec![
        (format!("tl:{ship_id}:0"), serde_json::json!({ "TubeLoadTyped": [[ship_id, 0], f1_id, 23_057] })),
        (format!("sq:{f_ab}"), serde_json::json!({ "Squadron": f2_sq(f_ab, f_ab, ship_id, 1, 7, false, false) })),
        (format!("sq:{f_kill}"), serde_json::json!({ "Squadron": f2_sq(f_kill, f_kill, ship_id, 2, 7, false, false) })),
    ];

    // 1. Eviction: refuses eviction when dirty & hydration fails; succeeds once DB healthy preserving SQLite + dirty mutation.
    {
        let sys_ev = 30_002_510_u32;
        let db = Arc::new(WorldRepository::with_demo_seed());
        db.with_mut_snapshot(|s| {
            s.items.retain(|_, i| i.location_id != sys_ev as i64);
            s.structures.retain(|_, st| st.solar_system_id != sys_ev);
            s.system_states.entry(sys_ev).or_insert_with(|| SystemDynamicState { solar_system_id: sys_ev, ..Default::default() });
        });
        f2_seed_cp(&db, sys_ev, &[(format!("tl:{ship_id}:0"), serde_json::json!({ "TubeLoadTyped": [[ship_id, 0], f1_id, 23_057] }))], 100);
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));
        let h = f2_spawn_unhydrated(&db, &ctx, sys_ev).await;
        local_fighter_helpers::set_fighter_tube_rearm_until_in_system(&ctx, sys_ev, ship_id, 1, 77_777);
        let _ = h.step_with_output(1.0).await;
        assert!(h.is_hibernated());
        drop(h);
        f2_break_cp_table(&db, true);
        assert!(ctx.systems.evict_idle_systems_with_min_ticks(0, 0).await.is_empty());
        f2_break_cp_table(&db, false);
        assert_eq!(ctx.systems.evict_idle_systems_with_min_ticks(0, 0).await, vec![sys_ev]);
        let cold = load_cold_fighters_for_system(&db, Some(&sde), sys_ev).unwrap();
        assert_eq!((cold.tube_loads.get(&(ship_id, 0)), cold.tube_rearm_until.get(&(ship_id, 1))), (Some(&(f1_id, 23_057)), Some(&77_777)));
    }
    // 2. Shutdown flush hydrates dirty unhydrated actor without wiping SQLite entries.
    {
        let (db, ctx) = spawn_unhydrated(base_rows.clone());
        let h = f2_spawn_unhydrated(&db, &ctx, sys_a).await;
        local_fighter_helpers::set_fighter_tube_rearm_until_in_system(&ctx, sys_a, ship_id, 2, 66_666);
        f2_shutdown(&h).await;
        let cold = load_cold_fighters_for_system(&db, Some(&sde), sys_a).unwrap();
        assert_eq!((cold.tube_loads.get(&(ship_id, 0)), cold.tube_rearm_until.get(&(ship_id, 2))), (Some(&(f1_id, 23_057)), Some(&66_666)));
    }
    // 3. Direct runtime hydration check (world-sim caller hydration checks live in
    //    `combat_fighters_tubes_and_scoop_unit_tests::r6_f2_03_world_sim_live_callers_hydrate_unhydrated_fighters`).
    {
        let (db, ctx) = spawn_unhydrated(base_rows.clone());
        let h = f2_spawn_unhydrated(&db, &ctx, sys_a).await;
        assert!(h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await);
        ctx.systems.ensure_live_fighters_hydrated_sync(sys_a, &h).expect("sync hydrate");
        assert!(h.view().fighters.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));
        assert!(!h.test_with_actor_state_async(|st| st.fighters_needs_sqlite_hydration).await);
    }
    // 4. BF-01 & F2-R7-01: Pre-hydration ball removal (`remove_ball` & `try_remove_destroyed_ball`) marks dirty, blocks resurrection across hydration/eviction/shutdown, and persists deletion.
    {
        let (db, ctx) = spawn_unhydrated(base_rows.clone());
        let h = f2_spawn_unhydrated(&db, &ctx, sys_a).await;
        let _ = h.remove_ball(f_ab).await;
        h.try_remove_destroyed_ball(f_kill);
        assert!(
            h.test_with_actor_state_async(|st| {
                st.fighters_needs_sqlite_hydration && st.is_fighters_dirty()
            })
            .await
        );
        let _ = h.step_with_output(1.0).await;
        assert!(h.is_hibernated());
        drop(h);
        f2_break_cp_table(&db, true);
        assert!(ctx.systems.evict_idle_systems_with_min_ticks(0, 0).await.is_empty());
        f2_break_cp_table(&db, false);
        assert_eq!(ctx.systems.evict_idle_systems_with_min_ticks(0, 0).await, vec![sys_a]);
        let cold = load_cold_fighters_for_system(&db, Some(&sde), sys_a).unwrap();
        assert!(!cold.active_fighters.contains_key(&f_ab) && !cold.active_fighters.contains_key(&f_kill) && cold.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));

        let (db2, ctx2) = spawn_unhydrated(base_rows);
        let h2 = f2_spawn_unhydrated(&db2, &ctx2, sys_a).await;
        let _ = h2.remove_ball(f_ab).await;
        let _ = h2.cleanup_destroyed_fighter_sync(f_kill);
        f2_shutdown(&h2).await;
        let cold2 = load_cold_fighters_for_system(&db2, Some(&sde), sys_a).unwrap();
        assert!(!cold2.active_fighters.contains_key(&f_ab) && !cold2.active_fighters.contains_key(&f_kill) && cold2.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn r7_f2_03_transfer_restores_origin_on_dest_live_failure_and_retries_stopping() {
    use crate::system_actor::load_cold_fighters_for_system;
    let dir = TempTestDir::new("evomu-r7-f2-03");
    let sde = Arc::new(eve_sde::SdeRegistry::with_canonical_seed());
    let (sys_a, sys_b, ship_id, f1_id, f_ab) = (30_000_142_u32, 30_002_187_u32, 200_000_001_i64, 530_901_i64, 630_902_i64);
    let (db, ctx) = f2_open_ctx(&sde, &dir, "transfer.sqlite", |s| {
        s.system_states.entry(sys_a).or_insert_with(|| SystemDynamicState { solar_system_id: sys_a, ..Default::default() });
        seed_fighter_system_snapshot(s, sys_b, ship_id, &[(f_ab, sys_b as i64, eve_db::InventoryFlag::None, true)]);
    });

    // 1. Live actor dispatch Err propagation + cold fallback via SystemRegistry (world-sim
    //    `abandon_drones_and_fighters_for_ship_sync` cold fallback lives in
    //    `combat_fighters_tubes_and_scoop_unit_tests::r7_f2_03_abandon_drones_and_fighters_cold_fallback_after_actor_shutdown`).
    let h_dead = ctx.systems.get_or_spawn(sys_b);
    local_fighter_helpers::insert_active_fighter_in_system(&ctx, sys_b, f_ab, f2_sq(f_ab, f_ab, ship_id, 1, 5, false, false));
    h_dead.flush_fighter_checkpoint().await.unwrap();
    f2_shutdown(&h_dead).await;
    assert!(h_dead.abandon_ship_fighters_sync(90_000_001, ship_id, std::collections::HashSet::from([f_ab])).is_err() && h_dead.extract_ship_fighter_tubes_sync(ship_id).is_err());
    assert!(h_dead.insert_ship_fighter_tubes_sync(ship_id, crate::system_actor::ShipFighterTubeTransfer { tube_loads: vec![(0, (f1_id, 23_057))], tube_rearm_until: vec![], cooldowns: vec![], charges: vec![] }).is_err() && h_dead.seed_abandoned_fighters_sync(vec![f2_sq(f_ab, f_ab, 0, 0, 5, true, false)]).is_err());
    drop(h_dead);
    let _ = ctx.systems.stop_system(sys_b).await;
    ctx.systems.abandon_fighters_in_cold_db(sys_b, 90_000_001, ship_id, &std::collections::HashSet::from([f_ab])).expect("cold abandon succeeds");
    assert!(load_cold_fighters_for_system(&db, Some(&sde), sys_b).unwrap().active_fighters.get(&f_ab).is_some_and(|sq| sq.is_abandoned));

    // 2. Destination live failure (same_live == true timeout on stalled actor) returns Err and restores origin tubes + rearm_until.
    let (_db2, ctx2) = f2_open_ctx(&sde, &dir, "transfer_timeout.sqlite", |s| {
        seed_fighter_system_snapshot(s, sys_a, ship_id, &[(f1_id, ship_id, eve_db::InventoryFlag::FighterBay, false)]);
        s.system_states.entry(sys_b).or_insert_with(|| SystemDynamicState { solar_system_id: sys_b, ..Default::default() });
    });
    let (h_a, h_b) = (ctx2.systems.get_or_spawn(sys_a), ctx2.systems.get_or_spawn(sys_b));
    h_a.load_or_unload_fighter_tube(f2_commit(ship_id, 0, f1_id, &sde)).await.unwrap();
    local_fighter_helpers::set_fighter_tube_rearm_until_in_system(&ctx2, sys_a, ship_id, 1, 88_888);
    let block_gate = f2_make_hook_gate();
    let blocker = tokio::spawn({
        let (hb, bg) = (h_b.clone(), Arc::clone(&block_gate));
        async move {
            let (tx, rx) = tokio::sync::oneshot::channel();
            let op = crate::system_actor::TestAccessOp::new(move |_, _| f2_hold_gate(&bg, 7));
            hb.cmd_tx.send(crate::system_actor::SystemCommand::TestAccess { op, mutated: false, reply: tx }).await.unwrap();
            let _ = rx.await;
        }
    });
    f2_wait_entered(&block_gate);
    let mut fill_rxs = Vec::new();
    loop {
        let (tx, rx) = tokio::sync::oneshot::channel();
        if h_b.cmd_tx.try_send(crate::system_actor::SystemCommand::CurrentTick { reply: tx }).is_err() { break; }
        fill_rxs.push(rx);
    }
    let res = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx2.systems); move || r.transfer_ship_fighter_tubes(sys_a, sys_b, ship_id) }).await.unwrap();
    f2_release_gate(&block_gate);
    blocker.await.unwrap();
    drop(fill_rxs);
    assert!(res.is_err() && h_a.view().fighters.tube_loads.get(&(ship_id, 0)) == Some(&(f1_id, 23_057)));
    assert!(h_a.view().fighters.tube_rearm_until.get(&(ship_id, 1)) == Some(&88_888) && h_b.view().fighters.tube_loads.is_empty());

    // 3. Live -> Stopping -> ColdReady retry lands transferred tubes + rearm_until cleanly on cold destination.
    let stop_gate = f2_make_hook_gate();
    ctx2.systems.set_before_stop_finish_hook_for_test(Some(f2_install_hold(&stop_gate, sys_b)));
    let stopper = tokio::spawn({ let r = Arc::clone(&ctx2.systems); async move { r.stop_system(sys_b).await } });
    f2_wait_entered(&stop_gate);
    let moved = tokio::task::spawn_blocking({ let r = Arc::clone(&ctx2.systems); move || r.transfer_ship_fighter_tubes(sys_a, sys_b, ship_id) });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    f2_release_gate(&stop_gate);
    assert!(stopper.await.unwrap());
    ctx2.systems.set_before_stop_finish_hook_for_test(None);
    assert!(moved.await.unwrap().is_ok() && h_a.view().fighters.tube_loads.is_empty() && h_a.view().fighters.tube_rearm_until.is_empty());
    let cold_b = load_cold_fighters_for_system(ctx2.db.as_ref(), Some(&sde), sys_b).unwrap();
    assert_eq!((cold_b.tube_loads.get(&(ship_id, 0)), cold_b.tube_rearm_until.get(&(ship_id, 1))), (Some(&(f1_id, 23_057)), Some(&88_888)));
}

#[test]
fn t1_npc_runtime_restart_roundtrip_preserves_npcs_and_encounters_and_clears_transient_maps() {
    let sde = shared_sde();
    let dir = TempTestDir::new("n1_t1_roundtrip");
    let db_path = dir.path().join("world.sqlite");
    let sys_a = 30_000_142_u32;
    let sys_b = 30_000_144_u32;

    let mut ent_a = make_test_npc_entity(
        981_001,
        17_641,
        sys_a,
        "Pirate",
    );
    ent_a.bounty_isk = 75_000.0;
    ent_a.target_id = Some(90_000_001);
    ent_a.aggression_threat.insert(90_000_001, 420.5);
    ent_a.threat_table.insert(100_000_001, 150.25);
    ent_a.web_speed_factor = 0.55;
    ent_a.scram_strength = 2.0;
    ent_a.custom_cargo_loot = Some((30_744, 3));
    ent_a.spawn_position = glam::DVec3::new(12_345.0, -678.0, 910.0);

    let mut ent_b = make_test_npc_entity(
        981_002,
        30_201,
        sys_b,
        "Sleeper",
    );
    ent_b.sleeper_wh_class = 5;
    ent_b.remote_armor_rep = 120.0;

    let enc = EncounterWaveDirector {
        encounter_id: 77_001,
        solar_system_id: sys_a,
        current_wave: 2,
        max_waves: 4,
        trigger_ball_id: 981_001,
        npc_type_id: 17_641,
        active_wave_ball_ids: vec![981_001, 981_003],
        completed: false,
        wave_npc_types: vec![vec![17_641], vec![17_641, 17_642]],
        origin_position: glam::DVec3::new(1_000.0, 2_000.0, 3_000.0),
        next_wave_pending: true,
    };

    {
        let db1 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite 1"));
        let ctx1 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db1));
        let (ent_a_ins, ent_b_ins) = (ent_a.clone(), ent_b.clone());
        ctx1.systems
            .mutate_npc_runtime_for_system_sync(sys_a, move |rt| {
                rt.npc_entities.insert(ent_a_ins.ball_id, ent_a_ins);
            });
        ctx1.systems
            .mutate_npc_runtime_for_system_sync(sys_b, move |rt| {
                rt.npc_entities.insert(ent_b_ins.ball_id, ent_b_ins);
            });
        let (enc_c, ent_a_c) = (enc.clone(), ent_a.clone());
        let wrt = make_test_npc_weapon_runtime(ent_a.type_id);
        let ent_a_ball = ent_a.ball_id;
        ctx1.systems
            .mutate_npc_runtime_for_system_sync(sys_a, move |rt| {
                rt.encounter_waves.insert(enc_c.encounter_id, enc_c);
                rt.behavior_debugging_active.insert(90_000_001);
                rt.destroyed_npc_cache.insert(981_099, ent_a_c);
                rt.npc_scrambled_ships.insert(100_000_001);
                rt.extended_npc_weapon_runtime.insert(ent_a_ball, wrt);
            });
        ctx1.sync_runtime_to_db();
    }

    let db2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite 2"));
    let ctx2 = ServerContext::with_sde_and_repository(sde, db2);
    ctx2.systems.read_npc_runtime_for_system_with(sys_a, |rt| {
        assert_eq!(rt.npc_entities.len(), 1);
        assert_eq!(rt.npc_entities.get(&981_001), Some(&ent_a));
        assert_eq!(rt.encounter_waves.len(), 1);
        assert_eq!(rt.encounter_waves.get(&enc.encounter_id), Some(&enc));
        assert!(rt.behavior_debugging_active.is_empty());
        assert!(rt.destroyed_npc_cache.is_empty());
        assert!(rt.npc_scrambled_ships.is_empty());
        assert!(rt.extended_npc_weapon_runtime.is_empty());
    });
    ctx2.systems.read_npc_runtime_for_system_with(sys_b, |rt| {
        assert_eq!(rt.npc_entities.len(), 1);
        assert_eq!(rt.npc_entities.get(&981_002), Some(&ent_b));
        assert!(rt.encounter_waves.is_empty());
        assert!(rt.behavior_debugging_active.is_empty());
        assert!(rt.destroyed_npc_cache.is_empty());
        assert!(rt.npc_scrambled_ships.is_empty());
        assert!(rt.extended_npc_weapon_runtime.is_empty());
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn t1_retired_extended_runtime_json_nov25_24_key_and_invalid_json_matches_fresh_and_deletes_on_save() {
    use eve_db::sqlite_store::domain_rows::DOMAIN_CRIMEWATCH;

    let sde = shared_sde();
    let dir = TempTestDir::new("n3_t1_retired");
    let sys_id = 30_000_142_u32;

    let legacy_npc = make_test_npc_entity(
        982_001,
        17_641,
        sys_id,
        "Pirate",
    );
    let legacy_enc = EncounterWaveDirector {
        encounter_id: 77_002,
        solar_system_id: sys_id,
        current_wave: 1,
        max_waves: 2,
        trigger_ball_id: 982_001,
        npc_type_id: 17_641,
        active_wave_ball_ids: vec![982_001],
        completed: false,
        wave_npc_types: vec![vec![17_641]],
        origin_position: glam::DVec3::ZERO,
        next_wave_pending: false,
    };
    let nov25_payload = serde_json::json!({
        "active_breacher_dots": { "200001": { "target_ball_id": 200_001, "solar_system_id": sys_id } },
        "active_drones_in_space": { "300001": { "ball_id": 300_001, "solar_system_id": sys_id } },
        "aggression_assist_log": {
            "80004": [{
                "attacker_char_id": 90_000_002,
                "corporation_id": 98_000_002,
                "alliance_id": 99_000_002,
                "ship_type_id": 587,
                "weapon_type_id": 486,
                "damage_done": 412.5,
                "is_ewar": true,
                "last_action_unix": 1_700_009_800u64
            }]
        },
        "authorized_shipping_storage": [[900_002i64, 90_000_001i64]],
        "behavior_debugging_active": false,
        "bounty_credited_balls": [700_001i64],
        "ci_sentry_deployed_systems": [sys_id],
        "clone_soldier_cooldown_until": { "30000142": 1_700_009_900u64 },
        "container_lifetimes": { "900001": { "item_id": 900_001, "solar_system_id": sys_id, "type_id": 23, "owner_id": 90_000_001, "created_unix": 1_700_010_000u64, "lifetime_secs": 3_600u64, "is_abandoned": false } },
        "crimewatch_timer_states": { "90000001": { "character_id": 90_000_001, "combat_until_unix": 1_700_005_100u64 } },
        "crimewatch_timer_triggered_at": { "90000001": [1_700_005_000u64] },
        "destroyed_npc_cache": [400_001i64],
        "encounter_waves": { "77002": legacy_enc },
        "entropic_spools": [[[100_001i64, 100_003i64], { "target_id": 200_001 }]],
        "fighter_tube_rearm_until": [[[100_001i64, 0usize], 1_700_006_000u64]],
        "fighter_unit_damage_accum": { "600001": 42.5 },
        "in_flight_missiles": { "700001": { "missile_ball_id": 700_001, "solar_system_id": sys_id } },
        "npc_entities": { "982001": legacy_npc },
        "npc_scrambled_ships": { "30000142": [100_000_001] },
        "npc_sec_gain_intervals": { "90000001": 1_700_004_000u64 },
        "self_destruct_countdowns": { "100001": 1_700_007_000u64 },
        "self_destruct_generations": { "100001": 1u64 },
        "self_destruct_sim_remaining_secs": { "100001": 120.0 },
        "sentry_gun_aggression": { "910001": 1_700_008_000u64 }
    })
    .to_string();

    let fresh_path = dir.path().join("fresh.sqlite");
    let fresh_db = Arc::new(WorldRepository::open_sqlite(&fresh_path).expect("open fresh sqlite"));
    let fresh_ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&fresh_db));
    let (expected_cw, expected_cw_timers) =
        fresh_db.with_snapshot(|s| (s.combat_crimewatch_state.clone(), s.crimewatch_states.clone()));

    for (tag, raw_value) in [
        ("nov25_24_key", serde_json::to_string(&nov25_payload).unwrap()),
        (
            "invalid_json_extra",
            serde_json::to_string("{not-valid-json\"extra_unknown_key\":999}").unwrap(),
        ),
    ] {
        let db_path = dir.path().join(format!("{tag}.sqlite"));
        {
            let seed_db = WorldRepository::open_sqlite(&db_path).expect("seed sqlite");
            seed_db
                .with_sqlite_conn(|c| {
                    c.execute(
                        "INSERT OR REPLACE INTO domain_rows (domain, key, value) VALUES (?1, 'combat_crimewatch_state.extended_runtime_json', ?2)",
                        [DOMAIN_CRIMEWATCH, raw_value.as_str()],
                    )
                    .map(|_| ())
                    .map_err(|e| e.to_string())
                })
                .unwrap();
        }

        let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite with retired key"));
        let ctx = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db));

        db.with_snapshot(|s| {
            assert_eq!(s.combat_crimewatch_state, expected_cw, "{tag} combat_crimewatch_state must match fresh");
            assert_eq!(s.crimewatch_states, expected_cw_timers, "{tag} crimewatch_states must match fresh");
        });
        let mut loaded_parts = 0usize;
        ctx.systems.visit_all_npc_runtime_partitions(|_, _| {
            loaded_parts += 1;
        });
        assert_eq!(
            loaded_parts, 0,
            "{tag} retired runtime JSON must not populate any partition"
        );
        ctx.systems.read_npc_runtime_for_system_with(sys_id, |rt| {
            assert!(rt.npc_entities.is_empty());
            assert!(rt.encounter_waves.is_empty());
            assert!(rt.behavior_debugging_active.is_empty());
            assert!(rt.destroyed_npc_cache.is_empty());
            assert!(rt.npc_scrambled_ships.is_empty());
            assert!(rt.extended_npc_weapon_runtime.is_empty());
        });

        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let fresh_sys_h = fresh_ctx.systems.get_or_spawn(sys_id);
        assert!(sys_h.active_drone(300_001).is_none());
        assert!(!ctx
            .systems
            .active_system_handles()
            .into_iter()
            .any(|(_, h)| h.active_drone(300_001).is_some()));
        let (fg, fresh_fg) = (&sys_h.view().fighters, &fresh_sys_h.view().fighters);
        assert!(fg.active_fighters.is_empty() && fresh_fg.active_fighters.is_empty());
        assert_eq!(fg.cooldown_state, fresh_fg.cooldown_state);
        assert_eq!(fg.charge_state, fresh_fg.charge_state);
        assert_eq!(fg.tube_loads, fresh_fg.tube_loads);
        assert_eq!(fg.unit_damage_accum, fresh_fg.unit_damage_accum);
        assert_eq!(fg.tube_rearm_until, fresh_fg.tube_rearm_until);
        assert_eq!(sys_h.view().weapon_effects, fresh_sys_h.view().weapon_effects);

        // Save (with an unrelated mutation) + reload and verify retired row is gone from SQLite.
        ctx.sync_runtime_to_db();
        db.with_mut_snapshot(|s| {
            s.combat_crimewatch_state.as_inner_mut().safety_levels.insert(90_000_077, 1);
        });
        assert!(ctx.systems.stop_system(sys_id).await);
        drop(ctx);
        drop(db);

        let reopened = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen after save"));
        let retired_count: i64 = reopened
            .with_sqlite_conn(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM domain_rows WHERE domain = ?1 AND key = 'combat_crimewatch_state.extended_runtime_json'",
                    [DOMAIN_CRIMEWATCH],
                    |r| r.get(0),
                )
                .map_err(|e| e.to_string())
            })
            .unwrap();
        assert_eq!(retired_count, 0, "{tag} retired row must be deleted from SQLite");
        reopened.with_snapshot(|s| {
            assert_eq!(s.combat_crimewatch_state.safety_levels.get(&90_000_077), Some(&1));
        });
    }
    assert!(fresh_ctx.systems.stop_system(sys_id).await);
}

#[test]
fn t3_empty_checkpoint_clears_store_and_corrupt_row_skips_with_warning() {
    use eve_db::sqlite_store::system_checkpoint::{
        replace_system_checkpoints_for_kind, KIND_ENCOUNTER_WAVES, KIND_EXTENDED_NPCS,
    };

    let sde = shared_sde();
    let dir = TempTestDir::new("n1_t3_empty_clear");
    let db_path = dir.path().join("world.sqlite");
    let db = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
    let ctx = ServerContext::with_sde_and_repository(sde, Arc::clone(&db));
    let sys_id = 30_000_142_u32;

    let ent = make_test_npc_entity(
        983_001,
        17_641,
        sys_id,
        "Pirate",
    );
    let enc = EncounterWaveDirector {
        encounter_id: 77_003,
        solar_system_id: sys_id,
        current_wave: 1,
        max_waves: 1,
        trigger_ball_id: 983_001,
        npc_type_id: 17_641,
        active_wave_ball_ids: vec![983_001],
        completed: false,
        wave_npc_types: vec![vec![17_641]],
        origin_position: glam::DVec3::ZERO,
        next_wave_pending: false,
    };
    let wrt = make_test_npc_weapon_runtime(ent.type_id);
    let (ent_c, enc_c) = (ent.clone(), enc.clone());
    ctx.systems
        .mutate_npc_runtime_for_system_sync(sys_id, move |rt| {
            rt.npc_entities.insert(ent_c.ball_id, ent_c.clone());
            rt.encounter_waves.insert(enc_c.encounter_id, enc_c);
            rt.behavior_debugging_active.insert(1);
            rt.destroyed_npc_cache.insert(ent_c.ball_id, ent_c.clone());
            rt.npc_scrambled_ships.insert(2);
            rt.extended_npc_weapon_runtime.insert(ent_c.ball_id, wrt);
        });

    // DB has zero checkpoint rows -> hydrate returns Empty and clears all 6 maps.
    ctx.rehydrate_runtime_from_db();
    let mut part_count_after_clear = 0usize;
    ctx.systems.visit_all_npc_runtime_partitions(|_, _| {
        part_count_after_clear += 1;
    });
    assert_eq!(part_count_after_clear, 0);
    ctx.systems.read_npc_runtime_for_system_with(sys_id, |rt| {
        assert!(rt.npc_entities.is_empty());
        assert!(rt.encounter_waves.is_empty());
        assert!(rt.behavior_debugging_active.is_empty());
        assert!(rt.destroyed_npc_cache.is_empty());
        assert!(rt.npc_scrambled_ships.is_empty());
        assert!(rt.extended_npc_weapon_runtime.is_empty());
    });

    // Seed one valid NPC + one valid Encounter + one corrupt row per kind -> corrupt rows skip, valid survive.
    db.with_sqlite_conn(|c| {
        replace_system_checkpoints_for_kind(
            c,
            sys_id,
            KIND_EXTENDED_NPCS,
            &[(ent.ball_id.to_string(), ent.clone())],
            1_700_000_000,
        )?;
        replace_system_checkpoints_for_kind(
            c,
            sys_id,
            KIND_ENCOUNTER_WAVES,
            &[(enc.encounter_id.to_string(), enc.clone())],
            1_700_000_000,
        )?;
        c.execute(
            "INSERT INTO system_checkpoint (system_id, kind, key, value, updated_unix) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![sys_id as i64, KIND_EXTENDED_NPCS, "corrupt_npc", "{not_json", 1_700_000_001i64],
        ).map_err(|e| e.to_string())?;
        c.execute(
            "INSERT INTO system_checkpoint (system_id, kind, key, value, updated_unix) VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![sys_id as i64, KIND_ENCOUNTER_WAVES, "corrupt_enc", "{not_json", 1_700_000_001i64],
        ).map_err(|e| e.to_string())?;
        Ok::<(), String>(())
    }).expect("seed valid + corrupt checkpoint rows");

    ctx.rehydrate_runtime_from_db();
    ctx.systems.read_npc_runtime_for_system_with(sys_id, |rt| {
        assert_eq!(rt.npc_entities.len(), 1);
        assert_eq!(rt.npc_entities.get(&ent.ball_id), Some(&ent));
        assert_eq!(rt.encounter_waves.len(), 1);
        assert_eq!(rt.encounter_waves.get(&enc.encounter_id), Some(&enc));
    });
}

#[test]
fn t2_npc_runtime_sqlite_checkpoint_disk_format_roundtrips_per_system() {
    use eve_db::sqlite_store::system_checkpoint::{
        load_all_checkpoints_for_kind, KIND_ENCOUNTER_WAVES, KIND_EXTENDED_NPCS,
    };

    let sde = shared_sde();
    let dir = TempTestDir::new("n2a_checkpoint_t2");
    let (sys_a, sys_b) = (30_000_142_u32, 30_000_144_u32);
    let make_npc = |ball_id: i64, sys_id: u32, type_id: u32| ExtendedNpcEntity {
        ball_id,
        type_id,
        faction_id: 500_010,
        archetype: "Pirate".to_string(),
        solar_system_id: sys_id,
        spawn_group_id: 3,
        target_id: Some(90_000_001),
        aggression_threat: std::collections::HashMap::from([(90_000_001, 42.0)]),
        threat_table: std::collections::HashMap::from([(90_000_001, 84.0)]),
        bounty_isk: 75_000.0,
        optimal_range: 12_500.0,
        orbit_range: 7_500.0,
        damage_vector: eve_destiny::DamageVector {
            em: 10.0,
            thermal: 20.0,
            kinetic: 30.0,
            explosive: 40.0,
        },
        entropic_cycles: 2,
        drifter_overshield_hp: 500.0,
        drifter_doomsday_fired: false,
        web_speed_factor: 0.5,
        web_range: 10_000.0,
        scram_strength: 2.0,
        scram_range: 9_000.0,
        neut_amount: 25.0,
        ecm_jammed: false,
        remote_shield_rep: 0.0,
        remote_armor_rep: 0.0,
        remote_rep_range: 0.0,
        tag_drop_type_id: Some(25_999),
        spawn_position: glam::DVec3::new(1_000.0, 2_000.0, 3_000.0),
        sleeper_wh_class: 4,
        custom_cargo_loot: Some((30_744, 3)),
    };
    let make_enc = |encounter_id: u32, sys_id: u32, wave: u32, trigger_ball_id: i64| EncounterWaveDirector {
        encounter_id,
        solar_system_id: sys_id,
        current_wave: wave,
        max_waves: 3,
        trigger_ball_id,
        npc_type_id: 10_001,
        active_wave_ball_ids: vec![trigger_ball_id],
        completed: false,
        wave_npc_types: vec![vec![10_001], vec![10_002]],
        origin_position: glam::DVec3::new(500.0, -250.0, 100.0),
        next_wave_pending: true,
    };

    let npc_a = make_npc(710_001, sys_a, 10_001);
    let npc_b = make_npc(710_002, sys_b, 10_002);
    let enc_a = make_enc(11, sys_a, 1, 710_001);
    let enc_b = make_enc(12, sys_b, 2, 710_002);

    // 1. Pre-existing base schema rows (raw SQLite INSERT with system_id, kind, key, value, updated_unix)
    //    hydrate directly into the right per-system partitions and clear transient unsaved parts.
    {
        let (db, ctx) = f2_open_ctx(&sde, &dir, "n2a_legacy.sqlite", |_| {});
        db.with_sqlite_conn(|c| {
            for (sys_id, ent, enc) in [(sys_a, &npc_a, &enc_a), (sys_b, &npc_b, &enc_b)] {
                c.execute(
                    "INSERT INTO system_checkpoint (system_id, kind, key, value, updated_unix) VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        i64::from(sys_id),
                        KIND_EXTENDED_NPCS,
                        ent.ball_id.to_string(),
                        serde_json::to_string(ent).unwrap(),
                        1_700_000_100_i64,
                    ],
                )
                .map_err(|e| e.to_string())?;
                c.execute(
                    "INSERT INTO system_checkpoint (system_id, kind, key, value, updated_unix) VALUES (?1, ?2, ?3, ?4, ?5)",
                    rusqlite::params![
                        i64::from(sys_id),
                        KIND_ENCOUNTER_WAVES,
                        enc.encounter_id.to_string(),
                        serde_json::to_string(enc).unwrap(),
                        1_700_000_100_i64,
                    ],
                )
                .map_err(|e| e.to_string())?;
            }
            Ok::<(), String>(())
        })
        .expect("seed raw system_checkpoint rows");

        // Seed transient/unsaved parts first to verify load replaces them cleanly.
        let dummy_destroyed = make_npc(999, sys_a, 10_001);
        ctx.systems
            .mutate_npc_runtime_for_system_sync(sys_a, move |part| {
                part.behavior_debugging_active.insert(90_000_001);
                part.destroyed_npc_cache.insert(999, dummy_destroyed);
                part.npc_scrambled_ships.insert(200_000_001);
                part.extended_npc_weapon_runtime.insert(
                    710_001,
                    ExtendedNpcWeaponRuntime {
                        npc_type_id: 10_001,
                        profile: NpcCombatProfile {
                            bounty_isk: 0.0,
                            max_velocity: 0.0,
                            cruise_velocity: 0.0,
                            orbit_range: 0.0,
                            engagement_optimal_range: 0.0,
                            total_nominal_dps: 0.0,
                            nominal_damage_vector: eve_destiny::DamageVector::default(),
                            turret: None,
                            missile: None,
                            is_synthetic_fallback: true,
                        },
                        uses_synthetic_legacy: true,
                        baseline_damage_vector: eve_destiny::DamageVector::default(),
                        baseline_optimal_range: 0.0,
                        turret_cooldown_s: 3.0,
                        missile_cooldown_s: 0.0,
                    },
                );
            });

        ctx.rehydrate_runtime_from_db();
        assert_eq!(ctx.systems.npc_runtime_partition_count(), 2);
        for (sys_id, exp_npc, exp_enc) in [(sys_a, &npc_a, &enc_a), (sys_b, &npc_b, &enc_b)] {
            ctx.systems.read_npc_runtime_for_system_with(sys_id, |part| {
                assert_eq!(part.npc_entities.len(), 1);
                assert_eq!(part.npc_entities.get(&exp_npc.ball_id), Some(exp_npc));
                assert_eq!(part.encounter_waves.len(), 1);
                assert_eq!(part.encounter_waves.get(&exp_enc.encounter_id), Some(exp_enc));
                assert!(part.behavior_debugging_active.is_empty());
                assert!(part.destroyed_npc_cache.is_empty());
                assert!(part.npc_scrambled_ships.is_empty());
                assert!(part.extended_npc_weapon_runtime.is_empty());
            });
        }

        // 2. Round-trip save via `sync_runtime_to_db` keeps exact keys and per-system disk rows.
        ctx.sync_runtime_to_db();
    }

    // 3. Reopen SQLite cleanly and verify persisted rows + fresh rehydration across both systems.
    let db2 = Arc::new(WorldRepository::open_sqlite(&dir.path().join("n2a_legacy.sqlite")).expect("reopen sqlite"));
    let npc_rows = db2
        .with_sqlite_conn(|c| load_all_checkpoints_for_kind::<ExtendedNpcEntity>(c, KIND_EXTENDED_NPCS))
        .expect("load npc checkpoint rows");
    let enc_rows = db2
        .with_sqlite_conn(|c| load_all_checkpoints_for_kind::<EncounterWaveDirector>(c, KIND_ENCOUNTER_WAVES))
        .expect("load enc checkpoint rows");
    assert_eq!(npc_rows.len(), 2);
    assert_eq!(enc_rows.len(), 2);

    let ctx2 = ServerContext::with_sde_and_repository(Arc::clone(&sde), Arc::clone(&db2));
    ctx2.rehydrate_runtime_from_db();
    assert_eq!(ctx2.systems.npc_runtime_partition_count(), 2);
    ctx2.systems.read_npc_runtime_for_system_with(sys_a, |part| {
        assert_eq!(part.npc_entities.get(&npc_a.ball_id), Some(&npc_a));
        assert_eq!(part.encounter_waves.get(&enc_a.encounter_id), Some(&enc_a));
    });
    ctx2.systems.read_npc_runtime_for_system_with(sys_b, |part| {
        assert_eq!(part.npc_entities.get(&npc_b.ball_id), Some(&npc_b));
        assert_eq!(part.encounter_waves.get(&enc_b.encounter_id), Some(&enc_b));
    });
}

