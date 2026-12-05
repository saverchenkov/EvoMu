//! Deep branch-coverage and mutation-killing unit tests for `sp6_lifecycle::cluster_tick`
//! and `sp6_lifecycle::cluster_tick_downtime`.

use super::*;
use crate::router::ServerContext;
use crate::services::combat_crimewatch::combat_fighters::fighter_test_helpers;
use crate::services::mission_fixture::{self, MissionFixture};
use crate::services::mobile_deployables::MobileDeployableRecord;
use crate::sp6_lifecycle::{
    record_anchor_meta_in_snap, with_mut_sp6_state, with_sp6_state, DisconnectedShipEntry,
    PersistedSpaceObjectMeta, SafeLogoffEntry, MOBILE_WARP_DISRUPTOR_DECAY_SECS,
    SECURE_CONTAINER_DECAY_SECS,
};
use eve_db::{InventoryFlag, InventoryItemRecord, ServerClock, WorldRepository};
use eve_destiny::Ballpark;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn make_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity,
        singleton: quantity == 1 && flag != InventoryFlag::Cargo,
        version: 1,
        dynamic_attributes: HashMap::new(),
        source_mutaplasmid_id: None,
        insured_payout_isk: 0.0,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
    }
}

#[tokio::test]
async fn deep_downtime_npc_wreck_purge_and_mission_wave_respawn() {
    let ctx = test_ctx();
    let sys_id = 30_000_142u32;
    let char_id = 90_000_001i64;
    let agent_accepted = 3_019_101u32;
    let agent_offered = 3_019_102u32;
    let npc_wreck_id = 950_000_001i64;
    let child_cargo_id = 950_000_002i64;
    let player_wreck_id = 950_000_003i64;
    let stale_npc_id = 950_000_010i64;
    let now_unix = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        mission_fixture::clear_all(snap);
        let st = snap.sp6_lifecycle.as_inner_mut();
        snap.items.insert(
            npc_wreck_id,
            InventoryItemRecord {
                item_id: npc_wreck_id,
                type_id: 26557,
                owner_id: 1_000_125,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_positions
            .insert(npc_wreck_id, [10_000.0, 0.0, 0.0]);
        st.space_object_meta.insert(
            npc_wreck_id,
            PersistedSpaceObjectMeta {
                created_unix: Some(now_unix),
                is_npc_wreck: true,
                ..Default::default()
            },
        );

        snap.items.insert(
            child_cargo_id,
            InventoryItemRecord {
                item_id: child_cargo_id,
                type_id: 34,
                owner_id: 1_000_125,
                location_id: npc_wreck_id,
                flag: InventoryFlag::Cargo,
                quantity: 25,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );

        snap.items.insert(
            player_wreck_id,
            InventoryItemRecord {
                item_id: player_wreck_id,
                type_id: 26557,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.item_positions
            .insert(player_wreck_id, [20_000.0, 0.0, 0.0]);
        st.space_object_meta.insert(
            player_wreck_id,
            PersistedSpaceObjectMeta {
                created_unix: Some(now_unix),
                is_npc_wreck: false,
                ..Default::default()
            },
        );

        mission_fixture::insert(
            snap,
            MissionFixture::accepted(char_id, 701, agent_accepted as i64, sys_id)
                .current_room_id(4)
                .npcs_remaining(1)
                .spawned_npc_ball_ids(vec![stale_npc_id])
                .initial_wave_count(Some(3)),
        );
        mission_fixture::insert(
            snap,
            MissionFixture::offered(char_id, 702, agent_offered as i64, sys_id)
                .current_room_id(1)
                .npcs_remaining(3)
                .initial_wave_count(Some(9)),
        );
    });

    let (wrecks_purged, missions_reset) =
        crate::sp6_lifecycle::cleanup_npc_wrecks_and_reset_missions_on_downtime(&ctx);
    assert_eq!(wrecks_purged, 1);
    assert_eq!(missions_reset, 1);

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&npc_wreck_id));
        assert!(!snap.items.contains_key(&child_cargo_id));
        assert!(snap.items.contains_key(&player_wreck_id));
        let m = mission_fixture::get(snap, char_id, 701).expect("accepted mission retained");
        assert_eq!(m.current_room_id, 1);
        assert_eq!(m.npcs_remaining, 1);
        assert!(m.spawned_npc_ball_ids.is_empty());
        assert!(mission_fixture::get(snap, char_id, 702)
            .unwrap()
            .initial_wave_count
            .is_none());
    });

    // Wrong solar system / wrong character does not spawn wave
    assert_eq!(
        crate::sp6_lifecycle::spawn_mission_wave_on_pocket_entry_if_needed(
            &ctx,
            char_id,
            30_000_144,
            DVec3::new(50_000.0, 0.0, 0.0),
        ),
        0
    );

    // Matching pocket entry spawns only surviving 1 pirate NPC and clears pending respawn marker (`PVE-019`)
    let _ = ctx.systems.get_or_spawn(sys_id);
    let spawned = crate::sp6_lifecycle::spawn_mission_wave_on_pocket_entry_if_needed(
        &ctx,
        char_id,
        sys_id,
        DVec3::new(50_000.0, 0.0, 0.0),
    );
    assert_eq!(spawned, 1);
    assert_eq!(
        crate::sp6_lifecycle::spawn_mission_wave_on_pocket_entry_if_needed(
            &ctx,
            char_id,
            sys_id,
            DVec3::new(50_000.0, 0.0, 0.0),
        ),
        0
    );
}

#[tokio::test]
async fn deep_space_object_anchoring_and_expiry_lifecycle() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let now_unix = ctx.now_unix();

    let mwd_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 361)
        .map(|t| t.type_id)
        .unwrap_or(12198);
    let container_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 340)
        .map(|t| t.type_id)
        .unwrap_or(17366);
    let deployable_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 1246)
        .map(|t| t.type_id)
        .unwrap_or(33475);

    let mwd_id = 920_001;
    let container_id = 920_002;
    let deployable_id = 920_003;
    let planet_launch_id = 920_004;

    ctx.db.with_mut_snapshot(|snap| {
        for (iid, tid, pos) in [
            (mwd_id, mwd_tid, [15_000.0, 0.0, 0.0]),
            (container_id, container_tid, [25_000.0, 0.0, 0.0]),
            (deployable_id, deployable_tid, [35_000.0, 0.0, 0.0]),
            (planet_launch_id, 23, [45_000.0, 0.0, 0.0]),
        ] {
            snap.items.insert(
                iid,
                make_item(iid, tid, 90_000_001, sys_id as i64, InventoryFlag::None, 1),
            );
            snap.item_positions.insert(iid, pos);
        }

        // Completed anchor timestamp for bubble, secure container, and mobile deployable
        snap.sp6_lifecycle.space_object_meta.insert(
            mwd_id,
            crate::sp6_lifecycle::PersistedSpaceObjectMeta {
                anchor_start_unix: Some(now_unix.saturating_sub(20)),
                anchoring_delay_secs: 10.0,
                bubble_radius_m: Some(25_000.0),
                anchor_completed: false,
                ..Default::default()
            },
        );
        snap.sp6_lifecycle.space_object_meta.insert(
            container_id,
            crate::sp6_lifecycle::PersistedSpaceObjectMeta {
                anchor_start_unix: Some(now_unix.saturating_sub(20)),
                anchoring_delay_secs: 10.0,
                anchor_completed: false,
                ..Default::default()
            },
        );
        snap.sp6_lifecycle.space_object_meta.insert(
            deployable_id,
            crate::sp6_lifecycle::PersistedSpaceObjectMeta {
                anchor_start_unix: Some(now_unix.saturating_sub(20)),
                anchoring_delay_secs: 10.0,
                anchor_completed: false,
                ..Default::default()
            },
        );
        crate::services::mobile_deployables::write_deployable_state_snap(snap, |dst| {
            dst.deployables.insert(
                deployable_id,
                MobileDeployableRecord {
                    item_id: deployable_id,
                    type_id: deployable_tid,
                    group_id: 1246,
                    owner_id: 90_000_001,
                    solar_system_id: sys_id,
                    anchor_start_unix: now_unix.saturating_sub(20),
                    anchor_duration_secs: 10,
                    anchor_completed: false,
                    is_unanchored: false,
                    expires_at_unix: now_unix + 3_600,
                    last_interaction_unix: now_unix.saturating_sub(20),
                    reinforced_until_unix: None,
                    last_ping_unix: None,
                    position: [35_000.0, 0.0, 0.0],
                    deployed_fleet_id: None,
                },
            );
        });
        snap.sp6_lifecycle.space_object_meta.insert(
            planet_launch_id,
            crate::sp6_lifecycle::PersistedSpaceObjectMeta {
                created_unix: Some(now_unix.saturating_sub(PLANETARY_LAUNCH_DECAY_SECS + 10)),
                planet_id: Some(40_009_086),
                ..Default::default()
            },
        );
    });

    on_advance_secs(&ctx, now_unix, 1);

    with_sp6_state(&ctx.db, |st| {
        assert!(st.space_object_meta[&mwd_id].anchor_completed);
        assert!(st.space_object_meta[&container_id].anchor_completed);
        assert!(st.space_object_meta[&deployable_id].anchor_completed);
    });
    assert!(!ctx.db.with_snapshot(|s| s.items.contains_key(&planet_launch_id)));

    // Expire container and mobile warp disruptor by moving anchor_start_unix far into the past
    with_mut_sp6_state(&ctx.db, |st| {
        if let Some(m) = st.space_object_meta.get_mut(&container_id) {
            m.anchor_start_unix = Some(now_unix.saturating_sub(SECURE_CONTAINER_DECAY_SECS + 5));
        }
        if let Some(m) = st.space_object_meta.get_mut(&mwd_id) {
            m.anchor_start_unix =
                Some(now_unix.saturating_sub(MOBILE_WARP_DISRUPTOR_DECAY_SECS + 1_000_000));
        }
    });
    on_advance_secs(&ctx, now_unix, 1);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&container_id));
        assert!(!snap.items.contains_key(&mwd_id));
    });
}

#[tokio::test]
async fn deep_disconnected_warp_and_safe_logoff_abort_transitions() {
    let ctx = test_ctx();
    let now_unix = ctx.now_unix();
    let sys_id = 30_000_142;
    let cid_warp = 90_000_001;
    let sid_warp = 100_000_001;
    let cid_abort = 90_000_002;
    let sid_abort = 925_002;

    // 1. Disconnected ship mid-emergency-warp steps forward on on_advance_secs and later expires
    let start_pos = DVec3::new(100_000.0, 0.0, 0.0);
    let dest_pos = DVec3::new(50_000_000.0, 0.0, 0.0);
    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.sp6_lifecycle.as_inner_mut();
        if let Some(ch) = snap.characters.get_mut(&cid_warp) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = sid_warp;
        }
        snap.items.insert(
            sid_warp,
            make_item(sid_warp, 587, cid_warp, sys_id as i64, InventoryFlag::None, 1),
        );
        st.disconnected_ships.insert(
            cid_warp,
            DisconnectedShipEntry {
                char_id: cid_warp,
                ship_id: sid_warp,
                ship_type_id: 587,
                solar_system_id: sys_id,
                disconnected_at_unix: now_unix,
                remove_at_unix: now_unix + 60,
                emergency_warp_dest: Some([dest_pos.x, dest_pos.y, dest_pos.z]),
                last_position: [start_pos.x, start_pos.y, start_pos.z],
                last_velocity: [0.0, 0.0, 0.0],
                removed_from_space: false,
                pre_warp_position: Some([start_pos.x, start_pos.y, start_pos.z]),
            },
        );

        // 2. Pending safe logoff whose pilot gains an active weapon timer -> aborted on tick
        st.safe_logoffs.insert(
            cid_abort,
            SafeLogoffEntry {
                char_id: cid_abort,
                ship_id: sid_abort,
                solar_system_id: sys_id,
                started_unix: now_unix,
                complete_at_unix: now_unix + 25,
                completed: false,
            },
        );
        st.weapon_timers_until.insert(cid_abort, now_unix + 50);
    });

    on_advance_secs(&ctx, now_unix, 5);

    with_sp6_state(&ctx.db, |st| {
        assert!(!st.safe_logoffs.contains_key(&cid_abort));
        let disc = st.disconnected_ships.get(&cid_warp).expect("still in space");
        assert!(!disc.removed_from_space);
    });

    // Trigger populate_persisted_space_objects with pending anchoring disruptor & expired disconnect
    let mut bp = Ballpark::new(sys_id);
    let pend_bub_id = 900_200_100;
    let mwd_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 361)
        .map(|t| t.type_id)
        .unwrap_or(12198);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            pend_bub_id,
            make_item(pend_bub_id, mwd_tid, cid_warp, sys_id as i64, InventoryFlag::None, 1),
        );
        snap.item_positions
            .insert(pend_bub_id, [12_000.0, 0.0, 0.0]);
        record_anchor_meta_in_snap(snap, pend_bub_id, now_unix, 300.0, Some(22_000.0));
        if let Some(d) = snap.sp6_lifecycle.disconnected_ships.get_mut(&cid_warp) {
            d.remove_at_unix = now_unix;
        }
    });
    let pending_disruptors = populate_persisted_space_objects(&mut bp, sys_id, &ctx.sde, &ctx.db);
    assert_eq!(pending_disruptors.len(), 1);
    assert!(with_sp6_state(&ctx.db, |st| {
        st.disconnected_ships
            .get(&cid_warp)
            .is_some_and(|d| d.removed_from_space)
    }));
}

#[tokio::test]
async fn advance_secs_sim_clock_rebase_suppress_vs_emit_and_abyssal_trace_zarzakh_expiry() {
    let ctx = test_ctx();
    let base_unix = 1_800_000_000u64;
    let clock = Arc::new(eve_db::VirtualServerClock::with_fixed_base(base_unix));
    ctx.set_clock(clock.clone());

    let sys_id = 30_000_142u32;
    let (cid, uid) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.values_mut().next().expect("seed char");
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        (ch.character_id, ch.user_id)
    });
    let _ = ctx
        .db
        .acquire_online_lock(uid, 9_500_001, Some(cid), true, base_unix);
    let _ = ctx.drain_notifications_for_char(cid);

    let tid_exp = 900_901i64;
    let tid_live = 900_902i64;
    let tid_zero = 900_903i64;
    let sys = ctx.systems.get_or_spawn(sys_id);
    for tid in [tid_exp, tid_live, tid_zero] {
        sys.spawn_ball_with_meta(
            eve_destiny::Ball {
                id: tid,
                type_id: 47961,
                position: DVec3::new((tid - 900_900) as f64 * 1000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState::default(),
            eve_destiny::SlimItemMeta::default(),
        )
        .await
        .unwrap();
    }

    ctx.db.with_mut_snapshot(|snap| {
        for (tid, exp) in [
            (tid_exp, base_unix + 10),  // exact boundary == now_unix after +10s
            (tid_live, base_unix + 11), // 1s later -> kept
            (tid_zero, 0),              // 0 -> never expires
        ] {
            snap.abyssal_state.traces.insert(
                tid,
                eve_db::service_domains::AbyssalTraceRecord {
                    trace_ball_id: tid,
                    char_id: cid,
                    filament_type_id: 47757,
                    origin_solar_system_id: sys_id,
                    position: [0.0, 0.0, 0.0],
                    created_unix: base_unix,
                    expires_at_sec: exp,
                    max_ships: 1,
                    entered_char_ids: vec![cid],
                    pocket_id: None,
                    fleet_id: None,
                },
            );
        }
        snap.zarzakh_gate_locks.insert(1001, (50_000_001, base_unix + 10));
        snap.zarzakh_gate_locks.insert(1002, (50_000_002, base_unix + 11));
    });

    // Advance 10s with emit_sim_clock_rebase = false -> suppresses DoSimClockRebase, still expires trace & gate lock
    clock.advance_secs(10);
    on_advance_secs_with_sim_clock_rebase(&ctx, base_unix, 10, false);

    let notes_suppressed = ctx.drain_notifications_for_char(cid);
    assert!(
        !notes_suppressed.iter().any(|n| n.event == "DoSimClockRebase"),
        "expected DoSimClockRebase to be suppressed when emit_sim_clock_rebase == false"
    );
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.abyssal_state.traces.contains_key(&tid_exp));
        assert!(snap.abyssal_state.traces.contains_key(&tid_live));
        assert!(snap.abyssal_state.traces.contains_key(&tid_zero));
        assert!(!snap.zarzakh_gate_locks.contains_key(&1001));
        assert!(snap.zarzakh_gate_locks.contains_key(&1002));
    });
    assert!(sys.get_ball_snapshot(tid_exp).await.unwrap().is_none());
    assert!(sys.get_ball_snapshot(tid_live).await.unwrap().is_some());

    // Advance 5s with on_advance_secs (emit == true) -> emits DoSimClockRebase
    clock.advance_secs(5);
    on_advance_secs(&ctx, base_unix + 10, 5);
    let notes_emitted = ctx.drain_notifications_for_char(cid);
    assert!(
        notes_emitted.iter().any(|n| n.event == "DoSimClockRebase"),
        "expected DoSimClockRebase notification when on_advance_secs advances clock"
    );
}

#[test]
fn downtime_cleanup_syncs_runtime_to_db() {
    use eve_db::sqlite_store::system_checkpoint::{
        load_all_checkpoints_for_kind, KIND_FLEET_EXTRAS,
    };

    let ctx = test_ctx();
    {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        ex.fleet_names.insert(999_001, "DowntimeSyncFleet".into());
    }
    let before_rows = ctx
        .db
        .with_sqlite_conn(|conn| {
            load_all_checkpoints_for_kind::<serde_json::Value>(conn, KIND_FLEET_EXTRAS)
        })
        .unwrap_or_default();
    assert!(before_rows.is_empty());

    let _ = crate::sp6_lifecycle::cluster_tick_downtime::cleanup_npc_wrecks_and_reset_missions_on_downtime(&ctx);
    assert!(ctx
        .db
        .with_snapshot(|s| s.cluster_and_runtime.server_runtime_json.is_none()));
    let after_rows = ctx
        .db
        .with_sqlite_conn(|conn| {
            load_all_checkpoints_for_kind::<serde_json::Value>(conn, KIND_FLEET_EXTRAS)
        })
        .expect("load fleet_extras checkpoints");
    assert!(
        after_rows
            .iter()
            .any(|(_, _, v)| v.to_string().contains("DowntimeSyncFleet")),
        "downtime cleanup must sync checkpointed fleet_extras to SQLite system_checkpoint"
    );
}

#[tokio::test]
async fn tick_background_cluster_cosmic_expiry_wormholes_metenox_and_bounty_ticks() {
    let ctx = test_ctx();
    let now_unix = 1_800_000_000u64;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(now_unix)));

    let sys_id = 30_000_142u32;
    let char_a = 90_700_001i64;
    let char_b = 90_700_002i64;

    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap.characters.values().next().cloned().expect("seed char");
        for cid in [char_a, char_b] {
            let mut ch = base_ch.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.solar_system_id = sys_id;
            snap.characters.insert(cid, ch);
        }

        snap.cosmic_anomalies.insert(
            sys_id,
            vec![
                eve_db::CosmicAnomalyRecord {
                    anomaly_id: "anom-exp".into(),
                    solar_system_id: sys_id,
                    name: "Expired Anom".into(),
                    anomaly_type: "Combat".into(),
                    position: [0.0; 3],
                    signal_strength: 1.0,
                    ore_types: Vec::new(),
                    remaining_volume: 0.0,
                    created_unix: now_unix - 100,
                    lifetime_seconds: 100, // exact expiry boundary now_unix == created + lifetime
                    cleared: false,
                },
                eve_db::CosmicAnomalyRecord {
                    anomaly_id: "anom-live".into(),
                    solar_system_id: sys_id,
                    name: "Live Anom".into(),
                    anomaly_type: "Combat".into(),
                    position: [0.0; 3],
                    signal_strength: 1.0,
                    ore_types: Vec::new(),
                    remaining_volume: 0.0,
                    created_unix: now_unix - 99,
                    lifetime_seconds: 100,
                    cleared: false,
                },
                eve_db::CosmicAnomalyRecord {
                    anomaly_id: "anom-perm".into(),
                    solar_system_id: sys_id,
                    name: "Immortal Anom".into(),
                    anomaly_type: "Ore".into(),
                    position: [0.0; 3],
                    signal_strength: 1.0,
                    ore_types: Vec::new(),
                    remaining_volume: 0.0,
                    created_unix: now_unix - 500,
                    lifetime_seconds: 0,
                    cleared: false,
                },
            ],
        );

        snap.cosmic_signatures.insert(
            sys_id,
            vec![
                eve_db::CosmicSignatureRecord {
                    signature_id: "SIG-EXP".into(),
                    solar_system_id: sys_id,
                    sig_group: "Data".into(),
                    type_name: "Expired Data".into(),
                    position: [0.0; 3],
                    signal_strength: 0.0,
                    wormhole_type_id: None,
                    destination_system_id: None,
                    created_unix: now_unix - 100,
                    lifetime_seconds: 100,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    max_jump_mass_kg: 0.0,
                    collapsed: false,
                },
                eve_db::CosmicSignatureRecord {
                    signature_id: "SIG-WH".into(),
                    solar_system_id: sys_id,
                    sig_group: "Wormhole".into(), // case-insensitive wormhole exemption!
                    type_name: "Wormhole K162".into(),
                    position: [0.0; 3],
                    signal_strength: 0.0,
                    wormhole_type_id: None,
                    destination_system_id: None,
                    created_unix: now_unix - 500,
                    lifetime_seconds: 100,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    max_jump_mass_kg: 0.0,
                    collapsed: false,
                },
                eve_db::CosmicSignatureRecord {
                    signature_id: "SIG-LIVE".into(),
                    solar_system_id: sys_id,
                    sig_group: "Relic".into(),
                    type_name: "Live Relic".into(),
                    position: [0.0; 3],
                    signal_strength: 0.0,
                    wormhole_type_id: None,
                    destination_system_id: None,
                    created_unix: now_unix - 50,
                    lifetime_seconds: 100,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    max_jump_mass_kg: 0.0,
                    collapsed: false,
                },
            ],
        );

        // If seed SDE includes Metenox Moon Drill (group 4744), exercise the prev_metenox_tick > 0 branch
        let corp_id = snap.corporations.keys().copied().next().unwrap_or(1_000_009);
        if let Some(met_type) = ctx.sde.types.values().find(|t| t.group_id == 4744) {
            let met_sys_id = ctx
                .sde
                .solar_systems
                .values()
                .find(|s| {
                    (s.security_status < 0.45 || s.solar_system_id >= 31_000_000)
                        && ctx
                            .sde
                            .celestials_in_system(s.solar_system_id)
                            .iter()
                            .any(|c| c.group_id == 8)
                })
                .map(|s| s.solar_system_id)
                .unwrap_or(30_000_144);
            snap.mining_and_ess_state.metenox_last_tick_unix = now_unix - 3_600;
            snap.structures.insert(
                1_088_000_001,
                eve_db::UpwellStructureRecord {
                    structure_id: 1_088_000_001,
                    type_id: met_type.type_id,
                    owner_corp_id: corp_id,
                    solar_system_id: met_sys_id,
                    name: "Test Metenox".into(),
                    position: [10_000.0, 0.0, 0.0],
                    state: "Operating".into(),
                    quantum_core_installed: true,
                    ..Default::default()
                },
            );
        }
    });

    ctx.db.with_mut_snapshot(|snap| {
        let cw = &mut snap.combat_crimewatch_state;
        cw.pending_bounty_ticks.insert((sys_id, char_a), 1_000.0); // no next_flush yet -> scheduled for +1200
        cw.pending_bounty_ticks.insert((sys_id, char_b), 2_000.0);
        cw.bounty_tick_next_flush_unix.insert((sys_id, char_b), now_unix); // due immediately (`now >= next_flush`)
    });

    tick_background_cluster(&ctx).await;

    ctx.db.with_snapshot(|snap| {
        let anoms: Vec<&str> = snap.cosmic_anomalies[&sys_id]
            .iter()
            .map(|a| a.anomaly_id.as_str())
            .collect();
        assert_eq!(anoms, vec!["anom-live", "anom-perm"]);

        let sigs: Vec<&str> = snap.cosmic_signatures[&sys_id]
            .iter()
            .map(|s| s.signature_id.as_str())
            .collect();
        assert!(!sigs.contains(&"SIG-EXP"));
        assert!(sigs.contains(&"SIG-WH"));
        assert!(sigs.contains(&"SIG-LIVE"));

        if ctx.sde.types.values().any(|t| t.group_id == 4744) {
            assert_eq!(snap.mining_and_ess_state.metenox_last_tick_unix, now_unix);
        }

        let cw = &snap.combat_crimewatch_state;
        assert_eq!(
            cw.bounty_tick_next_flush_unix.get(&(sys_id, char_a)).copied(),
            Some(now_unix + 1_200)
        );
        assert!(!cw.bounty_tick_next_flush_unix.contains_key(&(sys_id, char_b)));
        assert!(!cw.pending_bounty_ticks.contains_key(&(sys_id, char_b)));
    });
}

#[test]
fn seed_persisted_abandoned_drones_classifies_sentry_mobile_and_fighter() {
    let sde_arc = Arc::clone(SHARED_SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())));
    let mut sde = (*sde_arc).clone();
    let mut base_type = sde.types.values().next().expect("seed type").clone();
    base_type.type_id = 996_001;
    base_type.category_id = 18;
    base_type.group_id = 100;
    base_type.default_attributes.clear();
    base_type.default_attributes.insert(37, 0.0); // max_vel < 1.0 -> sentry
    base_type.default_attributes.insert(1272, 25.0);
    sde.types.insert(996_001, base_type.clone());

    let mut mobile = base_type.clone();
    mobile.type_id = 996_002;
    mobile.default_attributes.insert(37, 1_500.0); // max_vel >= 1.0 -> mobile drone
    mobile.default_attributes.insert(1272, 5.0);
    sde.types.insert(996_002, mobile);

    let mut fighter = base_type;
    fighter.type_id = 996_003;
    fighter.category_id = 87;
    fighter.default_attributes.clear();
    fighter.default_attributes.insert(2215, 9.0);
    sde.types.insert(996_003, fighter);

    let ctx = ServerContext::with_sde_and_repository(
        Arc::new(sde),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let sys_id = 30_000_142i64;
    let sentry_id = 1_096_001i64;
    let mobile_item_id = 1_096_002i64;
    let mobile_ball_id = 1_096_902i64;
    let fighter_id = 1_096_003i64;

    ctx.db.with_mut_snapshot(|snap| {
        let owner_id = snap.characters.keys().copied().next().expect("seed char");
        snap.items.insert(
            sentry_id,
            make_item(sentry_id, 996_001, owner_id, sys_id, InventoryFlag::None, 1),
        );
        snap.items.insert(
            mobile_item_id,
            make_item(mobile_item_id, 996_002, owner_id, sys_id, InventoryFlag::None, 1),
        );
        snap.items.insert(
            fighter_id,
            make_item(fighter_id, 996_003, owner_id, sys_id, InventoryFlag::None, 5),
        );
        snap.sp6_lifecycle.space_object_meta.insert(
            mobile_item_id,
            PersistedSpaceObjectMeta {
                drone_ball_id: Some(mobile_ball_id),
                ..Default::default()
            },
        );
    });

    seed_persisted_abandoned_drones(&ctx);

    let s = crate::services::drone_test_helpers::active_drone(&ctx, sentry_id)
        .expect("sentry seeded");
    assert!(s.is_abandoned);
    assert!(s.is_sentry);

    let m = crate::services::drone_test_helpers::active_drone(&ctx, mobile_ball_id)
        .expect("mobile drone under drone_ball_id");
    assert!(m.is_abandoned);
    assert!(!m.is_sentry);
    assert_eq!(m.drone_item_id, mobile_item_id);
    let f = fighter_test_helpers::active_fighter(&ctx, fighter_id)
        .expect("fighter squadron seeded");
    assert!(f.is_abandoned);
    assert_eq!(f.squadron_size, 5);
}

mod relocated_sp6_lifecycle_deep_tests {
    use crate::probe_test_helpers;
    use crate::router::{ActiveFighterSquadron, ActiveMoonSurveyProbe, ActiveScannerProbe, ServerContext};
    use crate::sp6_lifecycle::*;
    use crate::system_actor::DroneSpaceState;
    use eve_db::{
        AbyssalTraceRecord, CosmicAnomalyRecord, CosmicSignatureRecord, InventoryFlag,
        InventoryItemRecord, MobileDeployableRecord, PersistedCombatHp, ServerClock,
        VirtualServerClock, WorldRepository,
    };
    use eve_destiny::{CombatState, DamageVector, MovementMode};
    use eve_dogma::{FittedModule, ModuleState, ShipFittingEngine};
    use eve_machonet::SessionState;
    use eve_proto::PyRep;
    use eve_sde::SdeRegistry;
    use glam::DVec3;
    use std::collections::HashMap;
    use std::sync::{Arc, OnceLock};

    fn shared_sde() -> Arc<SdeRegistry> {
        static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
        Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
    }

    fn fast_test_context(base_unix: u64) -> (Arc<ServerContext>, Arc<VirtualServerClock>) {
        let clock = Arc::new(VirtualServerClock::with_fixed_base(base_unix));
        let db = Arc::new(WorldRepository::with_demo_seed());
        let ctx = ServerContext::with_sde_and_repository(shared_sde(), db);
        ctx.set_clock(Arc::clone(&clock) as Arc<dyn ServerClock>);
        (Arc::new(ctx), clock)
    }

#[tokio::test]
async fn sp6_lifecycle_state_helpers_safe_logoff_conditions_and_abort_paths() {
    let now = 1_800_000_000_u64;
    let (ctx, clock) = fast_test_context(now);
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sys_id = 30_000_142_u32;

    assert_eq!(unix_to_filetime(0), 116_444_736_000_000_000);
    assert_eq!(sde_ship_physics(&ctx.sde, 999_999_999), (25, 6, 1_200_000.0, 40.0, 300.0, 2.5, 3.0));

    let mut st_custom = Sp6PersistedState::default();
    st_custom.ship_combat_hp.insert(777, PersistedCombatHp { shield_hp: 10.0, armor_hp: 20.0, hull_hp: 30.0 });
    ctx.db.with_mut_snapshot(|snap| {
        save_sp6_state_to_snap(snap, &st_custom);
        assert_eq!(load_sp6_state_from_snap(snap).ship_combat_hp.get(&777).map(|h| h.hull_hp), Some(30.0));
    });

    let cs1 = CombatState { shield_hp: 42.5, armor_hp: 80.0, structure_hp: 120.0, ..CombatState::default() };
    persist_ship_combat_hp_batch_in_db(&ctx.db, [(ship_id, &cs1)]);
    // Second identical batch hits the `to_update.is_empty()` short-circuit without altering state
    persist_ship_combat_hp_batch_in_db(&ctx.db, [(ship_id, &cs1)]);
    let mut restored_cs = CombatState { max_shield_hp: 500.0, max_armor_hp: 500.0, max_structure_hp: 500.0, ..CombatState::default() };
    apply_persisted_hp_to_combat_state(&ctx, ship_id, &mut restored_cs);
    assert_eq!((restored_cs.shield_hp, restored_cs.armor_hp, restored_cs.structure_hp), (42.5, 80.0, 120.0));

    // Filament session-change timer rejection ("clone_jump" rejected; "login" allowed)
    crate::router::session_transition::record_session_change_timer(&ctx, char_id, now, sys_id, 0, "clone_jump");
    assert_eq!(require_ship_ready_for_filament_jump(&ctx, char_id, ship_id, sys_id).unwrap_err().code, "SessionChangeInProgress");
    crate::router::session_transition::record_session_change_timer(&ctx, char_id, now, sys_id, 0, "login");
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.balls.insert(ship_id, eve_destiny::Ball {
                id: ship_id, type_id: 587, position: DVec3::ZERO, velocity: DVec3::ZERO,
                max_velocity: 300.0, inertia: 2.5, mass: 1_200_000.0, radius: 40.0,
                speed_fraction: 0.0, mode: MovementMode::new_warp(DVec3::ZERO, DVec3::new(1e9, 0.0, 0.0), 3.0),
            });
        })
        .await;
    assert_eq!(require_ship_ready_for_filament_jump(&ctx, char_id, ship_id, sys_id).unwrap_err().code, "ShipInWarp");
    let _ = sys_handle.set_movement_mode(ship_id, MovementMode::Stop).await;
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.entry(ship_id).or_default().warp_scramble_strength = 2;
        })
        .await;
    assert_eq!(require_ship_ready_for_filament_jump(&ctx, char_id, ship_id, sys_id).unwrap_err().code, "WarpScrambled");
    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(cs) = bp.combat_states.get_mut(&ship_id) {
                cs.warp_scramble_strength = 0;
                cs.gate_cloak_remaining_ticks = 4;
            }
        })
        .await;
    assert_eq!(require_ship_ready_for_filament_jump(&ctx, char_id, ship_id, sys_id).unwrap_err().code, "ShipInvulnerable");

    // Safe logoff docked check & comprehensive space blocking conditions
    let mut sess = SessionState::new(1);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.station_id = Some(60_003_760);
    let docked_rep = handle_safe_logoff(&ctx, &mut sess).await.unwrap();
    let PyRep::List(docked_codes) = docked_rep else { panic!() };
    assert_eq!(docked_codes, vec![PyRep::String("SAFE_LOGOFF_DOCKED".into())]);

    // Move to space with all blocking conditions active at once
    sess.station_id = None;
    sess.ship_id = Some(ship_id);
    sess.solar_system_id = Some(sys_id);
    let mut fit = ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    fit.modules.insert(888_001, FittedModule {
        item_id: 888_001, type_id: 519, flag_id: 11,
        state: ModuleState::Active, charge_type_id: None, charge_quantity: 0,
        damage_hp: 0.0, max_hp: 40.0, dynamic_attribute_overrides: HashMap::new(),
    });
    ctx.store_ship_fitting(ship_id, fit);
    let _ = sys_handle.set_movement_mode(ship_id, MovementMode::new_warp(DVec3::ZERO, DVec3::new(5e8, 0.0, 0.0), 3.0)).await;
    let _ = sys_handle.test_helper_fighter_op_sync(
        crate::system_actor::FighterTestHelperOp::InsertActive(
            990_001,
            ActiveFighterSquadron {
                ball_id: 990_001, item_id: 990_001, type_id: 23055, owner_char_id: char_id,
                parent_ship_id: ship_id, tube_index: 0, squadron_size: 9, target_id: None,
                is_abandoned: false, mwd_active: false,
            },
        ),
    );
    probe_test_helpers::seed_moon_probe(&ctx, ActiveMoonSurveyProbe {
        probe_id: 990_002, probe_type_id: 30488, owner_char_id: char_id,
        solar_system_id: sys_id, hit_moon_id: None, arrival_unix_secs: now + 300,
    });
    with_mut_sp6_state(&ctx.db, |st| {
        st.weapon_timers_until.insert(char_id, now + 60);
        st.npc_timers_until.insert(char_id, now + 300);
        st.pvp_timers_until.insert(char_id, now + 900);
        st.criminal_timers_until.insert(char_id, now + 900);
    });
    register_self_destruct_countdown(&ctx, ship_id, char_id, sys_id, now, now + 120);

    let PyRep::List(fail_codes) = handle_safe_logoff(&ctx, &mut sess).await.unwrap() else { panic!() };
    for expected in [
        "SAFE_LOGOFF_ACTIVE_MODULES", "SAFE_LOGOFF_IN_WARP", "SAFE_LOGOFF_DRONES_IN_SPACE",
        "SAFE_LOGOFF_PROBES_IN_SPACE", "SAFE_LOGOFF_WEAPONS_TIMER", "SAFE_LOGOFF_NPC_TIMER",
        "SAFE_LOGOFF_PVP_TIMER", "SAFE_LOGOFF_CRIMINAL_TIMER", "SAFE_LOGOFF_SELF_DESTRUCT_ACTIVE",
    ] {
        assert!(fail_codes.contains(&PyRep::String(expected.into())), "missing {expected} in {fail_codes:?}");
    }

    // Clear blockers -> start safe logoff -> abort on action (active vs already completed)
    ctx.invalidate_ship_fitting(ship_id);
    let _ = sys_handle.set_movement_mode(ship_id, MovementMode::Stop).await;
    let _ = sys_handle
        .test_helper_fighter_op_sync(crate::system_actor::FighterTestHelperOp::ClearAllActive);
    probe_test_helpers::clear_moon_probes(&ctx);
    with_mut_sp6_state(&ctx.db, |st| {
        st.weapon_timers_until.clear();
        st.npc_timers_until.clear();
        st.pvp_timers_until.clear();
        st.criminal_timers_until.clear();
    });
    assert!(abort_self_destruct_countdown(&ctx, ship_id));
    assert!(!maybe_abort_safe_logoff_on_action(&ctx, char_id, "TEST"));
    assert_eq!(handle_safe_logoff(&ctx, &mut sess).await.unwrap(), PyRep::List(vec![]));
    assert!(maybe_abort_safe_logoff_on_action(&ctx, char_id, "ABORTED_BY_PILOT"));

    // Mark completed=true -> maybe_abort returns false; handle_abort_safe_logoff removes it explicitly
    with_mut_sp6_state(&ctx.db, |st| {
        st.safe_logoffs.insert(char_id, SafeLogoffEntry {
            char_id, ship_id, solar_system_id: sys_id, started_unix: now, complete_at_unix: now + 30, completed: true,
        });
    });
    assert!(!maybe_abort_safe_logoff_on_action(&ctx, char_id, "SHOULD_NOT_ABORT"));
    assert_eq!(handle_abort_safe_logoff(&ctx, &mut sess, "MANUAL").unwrap(), PyRep::Bool(true));

    // PvP aggression renews already-disconnected victim's remove_at_unix; NPC aggression skips disconnected victim
    let victim_id = 90_000_002_i64;
    with_mut_sp6_state(&ctx.db, |st| {
        st.disconnected_ships.insert(victim_id, DisconnectedShipEntry {
            char_id: victim_id, ship_id: 100_000_002, ship_type_id: 587, solar_system_id: sys_id,
            disconnected_at_unix: now, remove_at_unix: now + 60, emergency_warp_dest: None,
            last_position: [50_000.0, 0.0, 0.0], removed_from_space: false, last_velocity: [0.0, 0.0, 0.0], pre_warp_position: None,
        });
    });
    record_pvp_aggression_and_renew_logoff_timer(&ctx, char_id, victim_id, now);
    with_sp6_state(&ctx.db, |st| {
        assert_eq!(st.disconnected_ships[&victim_id].remove_at_unix, now + PVP_TIMER_SECS);
    });
    record_npc_aggression_timer(&ctx, victim_id, now);
    assert_eq!(active_timers_for_char(&ctx, victim_id, now).1, 0);
    clock.advance_secs(1);
}

#[tokio::test]
async fn sp6_lifecycle_disconnect_reconnect_fallback_positions_and_drone_ops() {
    let now = 1_800_000_000_u64;
    let (ctx, _) = fast_test_context(now);
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_001_i64;
    let sys_id = 30_000_142_u32;

    // 1. Already completed safe logoff -> disconnect returns None
    with_mut_sp6_state(&ctx.db, |st| {
        st.safe_logoffs.insert(char_id, SafeLogoffEntry {
            char_id, ship_id, solar_system_id: sys_id, started_unix: now - 30, complete_at_unix: now, completed: true,
        });
    });
    assert!(handle_character_logoff_or_disconnect(&ctx, char_id).await.is_none());

    // 2. Disconnect with unspawned ball preserves persisted position & skips hold (#1085);
    // once a live ball exists with active combat engagement + high-sec criminal, hold is created & emergency warp is prohibited.
    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.sp6_lifecycle.as_inner_mut();
        st.safe_logoffs.remove(&char_id);
        st.criminal_timers_until.insert(char_id, now + 900);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
        snap.item_positions.insert(ship_id, [150_000_000.0, 1000.0, 2000.0]);
    });
    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    sys_handle.try_remove_ball(ship_id);
    probe_test_helpers::seed_probe(
        &ctx,
        ActiveScannerProbe {
            probe_id: 700_001, probe_type_id: 30013, owner_char_id: char_id, ship_id,
            launcher_module_id: 700_002, solar_system_id: sys_id, position: [0.0; 3],
            destination: [0.0; 3], range_step: 1, scan_range_m: 4.0, base_sensor_strength: 10.0,
            max_flight_time_s: 300.0, launched_at_unix: now, state: 1, warp_end_ft: None,
        },
    );
    assert!(
        handle_character_logoff_or_disconnect(&ctx, char_id).await.is_none(),
        "unspawned ball disconnect must not fabricate hold or phantom position"
    );
    assert!(sys_handle.get_ball_position_sync(ship_id).is_none());
    assert_eq!(
        ctx.db.with_snapshot(|s| s.item_positions.get(&ship_id).copied()),
        Some([150_000_000.0, 1000.0, 2000.0])
    );

    let ship_tid = ctx.db.with_snapshot(|s| s.items.get(&ship_id).map(|i| i.type_id).unwrap_or(606));
    sys_handle.try_spawn_ball_with_meta(
        eve_destiny::Ball {
            id: ship_id,
            type_id: ship_tid,
            position: DVec3::new(150_000_000.0, 1000.0, 2000.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 35.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        ctx.build_ship_combat_state(char_id, ship_id, ship_tid),
        eve_destiny::SlimItemMeta {
            group_id: 25,
            category_id: 6,
            owner_id: char_id,
            char_id: Some(char_id),
            corp_id: 1_000_009,
            alliance_id: -1,
            security_status: 0.0,
            is_cloaked: false,
            ..Default::default()
        },
    );
    let disc = handle_character_logoff_or_disconnect(&ctx, char_id).await.expect("disconnected entry");
    assert!(disc.emergency_warp_dest.is_none());
    assert!(disc.remove_at_unix >= now + NPC_TIMER_SECS);
    assert!(sys_handle.get_ball_position_sync(ship_id).is_some());

    // 3. Reconnect when docked returns None and clears sp6 entries
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(60_003_760);
        }
    });
    assert!(reconnect_character_in_space(&ctx, char_id).await.is_none());

    // 4. Reconnect with invalid positions: [0,0,0], inside station radius, celestial-only system, and empty system
    sys_handle.try_remove_ball(ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
        snap.item_positions.insert(ship_id, [10.0, 0.0, 0.0]);
    });
    let (_, _, p_station_fallback) = reconnect_character_in_space(&ctx, char_id).await.unwrap();
    assert!(p_station_fallback.length() > 10_000.0);

    // Near station perimeter -> triggers station radius check -> fallback
    let st_pos = ctx.sde.solar_systems[&sys_id].stations[0].position;
    sys_handle.try_remove_ball(ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(ship_id, [st_pos.x, st_pos.y, st_pos.z]);
    });
    let (_, _, p_near_st) = reconnect_character_in_space(&ctx, char_id).await.unwrap();
    assert!(p_near_st.distance(st_pos) >= 25_000.0);

    // System with celestial & NO stations
    if let Some((&no_st_sys, _)) = ctx.sde.solar_systems.iter().find(|(_, s)| s.stations.is_empty() && !ctx.sde.celestials_in_system(s.solar_system_id).is_empty()) {
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = no_st_sys;
            }
            snap.item_positions.insert(ship_id, [0.0, 0.0, 0.0]);
        });
        let (_, _, p_cel) = reconnect_character_in_space(&ctx, char_id).await.unwrap();
        assert!(p_cel.length() > 10_000.0);
    }

    // Synthetic system with neither stations nor celestials -> [15e9, 0, 0]
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = 31_999_999;
        }
        snap.item_positions.insert(ship_id, [0.0, 0.0, 0.0]);
    });
    let (_, _, p_deep) = reconnect_character_in_space(&ctx, char_id).await.unwrap();
    assert_eq!(p_deep, DVec3::new(15_000_000_000.0, 0.0, 0.0));

    // Reconnect when live ball is far from `pre_warp_position` -> triggers return warp
    ctx.db.with_mut_snapshot(|snap| {
        let st = snap.sp6_lifecycle.as_inner_mut();
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
        }
        st.disconnected_ships.insert(char_id, DisconnectedShipEntry {
            char_id, ship_id, ship_type_id: 587, solar_system_id: sys_id,
            disconnected_at_unix: now, remove_at_unix: now + 900, emergency_warp_dest: None,
            last_position: [500_000_000.0, 0.0, 0.0], removed_from_space: false,
            last_velocity: [0.0, 0.0, 0.0],
            pre_warp_position: Some([200_000_000.0, 0.0, 0.0]),
        });
    });
    let _ = sys_handle.set_ball_position(ship_id, DVec3::new(500_000_000.0, 0.0, 0.0)).await;
    let _ = reconnect_character_in_space(&ctx, char_id).await.unwrap();
    let mode = sys_handle
        .test_with_ballpark_async(move |bp| bp.balls[&ship_id].mode.clone())
        .await;
    assert!(matches!(mode, MovementMode::Warp { .. }));

    // 5. Drone abandon & reconnect (errors + OutOfRange + InsufficientBandwidth + success)
    let mut sess = SessionState::new(9);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    assert_eq!(handle_cmd_reconnect_to_drones(&ctx, &mut sess, &[], &HashMap::new()).await.unwrap_err().code, "NoActiveShip");
    sess.ship_id = Some(ship_id);
    assert_eq!(handle_cmd_reconnect_to_drones(&ctx, &mut sess, &[], &HashMap::new()).await.unwrap_err().code, "NoSolarSystem");
    sess.solar_system_id = Some(sys_id);

    let base_drone = DroneSpaceState {
        ball_id: 910_001, drone_item_id: 910_001, type_id: 2454, group_id: 100,
        owner_char_id: char_id, original_owner_char_id: char_id, parent_ship_id: ship_id,
        solar_system_id: sys_id, target_id: None, activity_state: 1, assist_char_id: None,
        guard_char_id: None, is_abandoned: false, is_sentry: false, bandwidth_used: 5.0,
        max_velocity: 1000.0, optimal_range: 5000.0, damage_vector: DamageVector::default(),
        shield_repair_amount: 0.0, armor_repair_amount: 0.0, hull_repair_amount: 0.0,
        web_speed_factor: 0.0, neut_amount: 0.0, ecm_strength: 0.0, tp_sig_bonus_pct: 0.0,
    };
    ctx.db.with_mut_snapshot(|snap| {
        for did in [910_001_i64, 910_002_i64] {
            snap.items.insert(
                did,
                InventoryItemRecord {
                    item_id: did,
                    type_id: 2454,
                    owner_id: char_id,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    sys_handle.try_spawn_ball_with_combat(
        eve_destiny::Ball {
            id: 910_001,
            type_id: 2454,
            position: DVec3::new(500_001_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 1000.0,
            inertia: 1.0,
            mass: 1000.0,
            radius: 5.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState::default(),
    );
    sys_handle
        .upsert_active_drones_sync(
            vec![
                base_drone.clone(),
                DroneSpaceState {
                    ball_id: 910_002,
                    drone_item_id: 910_002,
                    bandwidth_used: 5.0,
                    ..base_drone
                },
            ],
            false,
        )
        .expect("seed active drones");
    let _ = handle_cmd_abandon_drone(&ctx, &mut sess, &[PyRep::List(vec![PyRep::Integer(910_001)])], &HashMap::new()).await.unwrap();
    assert!(ctx.systems.find_active_drone(910_001).unwrap().1.is_abandoned);
    let _ = handle_cmd_abandon_drone(&ctx, &mut sess, &[], &HashMap::new()).await.unwrap();

    // Put drone 910_002 out of 250km range and drone 910_001 within range -> 910_002 OutOfRange, 910_001 reconnects (or InsufficientBandwidth on Rifter 0 bandwidth)
    let _ = sys_handle.try_add_mobile_warp_disruptor(910_002, DVec3::new(900_000_000.0, 0.0, 0.0), 100.0);
    let PyRep::Dict(reconn_errs) = handle_cmd_reconnect_to_drones(&ctx, &mut sess, &[], &HashMap::new()).await.unwrap() else { panic!() };
    assert!(reconn_errs.iter().any(|(k, _)| k.as_str() == Some("OutOfRange")));
    assert!(reconn_errs.iter().any(|(k, _)| k.as_str() == Some("InsufficientBandwidth")));
}

#[tokio::test]
async fn cluster_tick_expiry_sweeps_bounties_and_concord_arrival() {
    let base = 1_800_000_000_u64;
    let (ctx, clock) = fast_test_context(base);
    let sys_id = 30_000_142_u32;
    let char_id = 90_000_001_i64;
    let _ = ctx.systems.get_or_spawn(sys_id);

    // Seed expired abyssal session, trace, Zarzakh lock, anomalies, signatures, planetary launch, wreck, jetcan, MWD bubble, deployable, secure container
    let mwd_type_id = ctx.sde.types.values().find(|t| t.group_id == 361).map(|t| t.type_id).unwrap_or(12_198);
    let sec_cont_type_id = ctx.sde.types.values().find(|t| t.group_id == 340).map(|t| t.type_id).unwrap_or(17_363);

    register_abyssal_session(&ctx, 90_000_002, 100_000_002, 32_000_001, sys_id, base, base + 10);
    ctx.db.with_mut_snapshot(|snap| {
        snap.abyssal_state.traces.insert(880_001, AbyssalTraceRecord {
            trace_ball_id: 880_001, char_id, filament_type_id: 47762, origin_solar_system_id: sys_id,
            position: [1e5, 0.0, 0.0], created_unix: base, expires_at_sec: base + 10, max_ships: 1,
            entered_char_ids: Vec::new(), pocket_id: None, fleet_id: None,
        });
    });

    ctx.db.with_mut_snapshot(|snap| {
        snap.zarzakh_gate_locks.insert(char_id, (50_000_001, base + 10));
        snap.cosmic_anomalies.entry(sys_id).or_default().push(CosmicAnomalyRecord {
            anomaly_id: "EXP-001".into(), solar_system_id: sys_id, name: "Expired".into(),
            anomaly_type: "Combat".into(), position: [0.0; 3], signal_strength: 1.0,
            ore_types: Vec::new(), remaining_volume: 0.0, created_unix: base, lifetime_seconds: 5, cleared: false,
        });
        snap.cosmic_signatures.entry(sys_id).or_default().push(CosmicSignatureRecord {
            signature_id: "SIG-EXP".into(), solar_system_id: sys_id, sig_group: "Relic".into(),
            type_name: "Site".into(), position: [0.0; 3], signal_strength: 0.5,
            wormhole_type_id: None, destination_system_id: None, created_unix: base, lifetime_seconds: 5,
            max_mass_kg: 0.0, remaining_mass_kg: 0.0, max_jump_mass_kg: 0.0, collapsed: false,
        });

        let make_space_item = |item_id: i64, type_id: u32, loc: i64| InventoryItemRecord {
            item_id, type_id, owner_id: char_id, location_id: loc, flag: InventoryFlag::None,
            quantity: 1, singleton: true, version: 1, dynamic_attributes: HashMap::new(),
            source_mutaplasmid_id: None, insured_payout_isk: 0.0, is_blueprint_copy: false, blueprint_runs_remaining: None,
        };
        for (iid, tid) in [
            (881_001, 23u32),             // planetary launch decaying at 5d
            (881_002, 26557u32),          // wreck decaying at 2h
            (881_003, 23u32),             // jetcan decaying at 1h
            (881_004, mwd_type_id),       // MWD bubble activating at 10s
            (881_005, 33475u32),          // deployable activating then decaying
            (881_006, sec_cont_type_id),  // secure container activating at 5s
        ] {
            snap.items.insert(iid, make_space_item(iid, tid, sys_id as i64));
        }

        record_wreck_or_container_meta_in_snap(snap, 881_002, base, true);
        record_wreck_or_container_meta_in_snap(snap, 881_003, base, false);
        record_anchor_meta_in_snap(snap, 881_004, base, 5.0, Some(20_000.0));
        record_anchor_meta_in_snap(snap, 881_006, base, 5.0, None);
        snap.sp6_lifecycle.space_object_meta.entry(881_001).or_default().planet_id = Some(40_009_001);
        snap.sp6_lifecycle.space_object_meta.entry(881_001).or_default().created_unix = Some(base);

        snap.deployable_state.deployables.insert(881_005, MobileDeployableRecord {
            item_id: 881_005, type_id: 33475, group_id: 1246, owner_id: char_id,
            solar_system_id: sys_id, anchor_start_unix: base, anchor_duration_secs: 5,
            anchor_completed: false, is_unanchored: false, expires_at_unix: base + 100,
            last_interaction_unix: base, reinforced_until_unix: None, last_ping_unix: None,
            position: [200_000.0, 0.0, 0.0], deployed_fleet_id: None,
        });
    });

    // Step 15s: abyssal pocket collapses, trace expires, Zarzakh lock expires, MWD bubble + deployable + secure container finish anchoring
    let now_15 = base + 15;
    clock.advance_secs(15);
    on_advance_secs(&ctx, now_15, 15);
    with_sp6_state(&ctx.db, |st| {
        assert!(!st.abyssal_sessions.contains_key(&90_000_002));
        assert!(st.space_object_meta.get(&881_004).is_some_and(|m| m.anchor_completed));
        assert!(st.space_object_meta.get(&881_006).is_some_and(|m| m.anchor_completed));
    });

    // Seed pending bounty tick + pending CONCORD arrival, advance past 5d so planetary launch, wreck, jetcan, MWD bubble, and deployable all decay
    let now_decay = base + 6 * 86_400;
    clock.advance_secs(6 * 86_400 - 15);
    ctx.db.with_mut_snapshot(|snap| {
        snap.combat_crimewatch_state
            .pending_bounty_ticks
            .insert((sys_id, char_id), 25_000.0);
        snap.combat_crimewatch_state
            .bounty_tick_next_flush_unix
            .insert((sys_id, char_id), now_decay);
    });
    tick_background_cluster(&ctx).await;

    ctx.db.with_snapshot(|snap| {
        for iid in [881_001_i64, 881_002, 881_003, 881_004, 881_005] {
            assert!(!snap.items.contains_key(&iid), "expected decayed item {iid} to be pruned");
        }
    });
}


}
