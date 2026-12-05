//! Semantic unit tests split from `space_nav_travel_extra_unit_tests`.

#![forbid(unsafe_code)]

use super::space_nav_travel_extra_unit_tests::*;
use crate::services::space_destiny::space_nav_travel::*;
use eve_db::types::UpwellStructureRecord;
use eve_db::{
    BookmarkRecord, InventoryFlag,
};
use eve_destiny::CombatState;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use glam::DVec3;
use std::collections::HashMap;

#[tokio::test]
async fn resolve_target_position_and_destiny_command_validation_branches() {
    let ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let char_id = 96_810_i64;
    let ship_id = 78_820_i64;
    let target_id = 78_821_i64;
    let st_id = 1_049_820_001_i64;
    let bm_id = 6_001_i64;

    // 1. resolve_system_target_position across station, stargate, celestial, structure, and <= 0
    assert!(resolve_system_target_position(&ctx, sys_id, char_id, 0).await.is_none());
    assert!(resolve_system_target_position(&ctx, sys_id, char_id, 999_999_999).await.is_none());

    if let Some(st) = ctx.sde.stations.values().find(|s| s.solar_system_id == sys_id) {
        assert_eq!(
            resolve_system_target_position(&ctx, sys_id, char_id, st.station_id).await,
            Some(st.position)
        );
    }
    if let Some(gate) = ctx.sde.jumps.values().find(|j| j.from_solar_system_id == sys_id) {
        assert_eq!(
            resolve_system_target_position(&ctx, sys_id, char_id, gate.stargate_id).await,
            Some(gate.position)
        );
    }
    if let Some(cel) = ctx.sde.celestials_in_system(sys_id).into_iter().next() {
        assert_eq!(
            resolve_system_target_position(&ctx, sys_id, char_id, cel.celestial_id).await,
            Some(cel.position)
        );
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            st_id,
            UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35832,
                owner_corp_id: 98_000_001,
                solar_system_id: sys_id,
                name: "Nav Struct".into(),
                state: "ShieldVulnerable".into(),
                position: [25_000.0, -10_000.0, 5_000.0],
                shield_hp: 100.0,
                armor_hp: 100.0,
                hull_hp: 100.0,
                quantum_core_installed: true,
                fuel_blocks: 100,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.bookmarks.insert(
            bm_id,
            BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_id,
                label: "BM".into(),
                solar_system_id: sys_id,
                x: 50_000.0,
                y: 0.0,
                z: 0.0,
                item_id: None,
                memo: String::new(),
                folder_id: None,
                is_shared: false,
            },
        );
    });
    assert_eq!(
        resolve_system_target_position(&ctx, sys_id, char_id, st_id).await,
        Some(DVec3::new(25_000.0, -10_000.0, 5_000.0))
    );

    let bound = bound_sys(sys_id, char_id);
    let mut sess = SessionState::new(745);
    sess.user_id = Some(50);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(98_000_001);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);

    // 2. Docked session rejected on GotoDirection, Stop, SetSpeedFraction, Orbit, AlignTo
    let mut docked = sess.clone();
    docked.station_id = Some(60_003_760);
    assert_eq!(
        handle_cmd_goto_direction(&ctx, &docked, Some(&bound), &[PyRep::Real(1.0), PyRep::Real(0.0), PyRep::Real(0.0)])
            .await
            .unwrap_err()
            .code,
        "NotInSpace"
    );
    assert_eq!(
        handle_cmd_stop(&ctx, &docked, Some(&bound)).await.unwrap_err().code,
        "NotInSpace"
    );
    assert_eq!(
        handle_cmd_set_speed_fraction(&ctx, &docked, Some(&bound), &[PyRep::Real(0.5)])
            .await
            .unwrap_err()
            .code,
        "NotInSpace"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(&ctx, &docked, Some(&bound), "CmdOrbit", &[PyRep::Integer(target_id)])
            .await
            .unwrap_err()
            .code,
        "NotInSpace"
    );
    assert_eq!(
        handle_cmd_align_to(&ctx, &docked, Some(&bound), &[PyRep::Integer(target_id)], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "NotInSpace"
    );

    // 3. ShipNotInSpace before ball is spawned
    assert_eq!(
        handle_cmd_goto_direction(&ctx, &sess, Some(&bound), &[PyRep::Real(1.0), PyRep::Real(0.0), PyRep::Real(0.0)])
            .await
            .unwrap_err()
            .code,
        "ShipNotInSpace"
    );

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h.spawn_ball(ship_ball(ship_id, DVec3::ZERO)).await;
    let _ = sys_h
        .spawn_ball(ship_ball(target_id, DVec3::new(20_000.0, 0.0, 0.0)))
        .await;

    // 4. Invalid arguments across movement commands
    assert_eq!(
        handle_cmd_goto_point(&ctx, &sess, Some(&bound), &[PyRep::Real(f64::NAN), PyRep::Real(0.0), PyRep::Real(0.0)])
            .await
            .unwrap_err()
            .code,
        "InvalidArguments"
    );
    assert_eq!(
        handle_cmd_goto_direction(&ctx, &sess, Some(&bound), &[PyRep::Real(f64::INFINITY), PyRep::Real(0.0), PyRep::Real(0.0)])
            .await
            .unwrap_err()
            .code,
        "InvalidArguments"
    );
    assert_eq!(
        handle_cmd_set_speed_fraction(&ctx, &sess, Some(&bound), &[PyRep::Real(-0.5)])
            .await
            .unwrap_err()
            .code,
        "InvalidSpeedFraction"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(&ctx, &sess, Some(&bound), "CmdOrbit", &[PyRep::Integer(0)])
            .await
            .unwrap_err()
            .code,
        "InvalidTarget"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(&ctx, &sess, Some(&bound), "CmdOrbit", &[PyRep::Integer(ship_id)])
            .await
            .unwrap_err()
            .code,
        "InvalidTarget"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(&ctx, &sess, Some(&bound), "CmdOrbit", &[PyRep::Integer(999_999_999)])
            .await
            .unwrap_err()
            .code,
        "TargetNotFound"
    );
    assert_eq!(
        handle_cmd_orbit_or_follow(&ctx, &sess, Some(&bound), "CmdOrbit", &[PyRep::Integer(target_id), PyRep::Real(-10.0)])
            .await
            .unwrap_err()
            .code,
        "InvalidRange"
    );

    // 5. AlignTo validation: <= 0, own ship, Abyssal bookmark, Zarzakh bookmark, and valid bookmarkID kwarg
    assert_eq!(
        handle_cmd_align_to(&ctx, &sess, Some(&bound), &[PyRep::Integer(0)], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "InvalidTarget"
    );
    assert_eq!(
        handle_cmd_align_to(&ctx, &sess, Some(&bound), &[PyRep::Integer(ship_id)], &HashMap::new())
            .await
            .unwrap_err()
            .code,
        "InvalidTarget"
    );
    let mut kw_bm = HashMap::new();
    kw_bm.insert("bookmarkID".to_string(), PyRep::Integer(bm_id));
    assert!(handle_cmd_align_to(&ctx, &sess, Some(&bound), &[], &kw_bm).await.is_ok());

    let abyss_sys = 32_000_005_u32;
    let abyss_h = ctx.systems.get_or_spawn(abyss_sys);
    let _ = abyss_h.spawn_ball(ship_ball(ship_id, DVec3::ZERO)).await;
    let abyss_bound = bound_sys(abyss_sys, char_id);
    assert_eq!(
        handle_cmd_align_to(&ctx, &sess, Some(&abyss_bound), &[], &kw_bm).await.unwrap_err().code,
        "CannotWarpInAbyssalSpace"
    );

    let zarz_sys = 30_100_000_u32;
    let zarz_h = ctx.systems.get_or_spawn(zarz_sys);
    let _ = zarz_h.spawn_ball(ship_ball(ship_id, DVec3::ZERO)).await;
    let zarz_bound = bound_sys(zarz_sys, char_id);
    assert_eq!(
        handle_cmd_align_to(&ctx, &sess, Some(&zarz_bound), &[], &kw_bm).await.unwrap_err().code,
        "DunBlacklistCannotWarp"
    );

    let _ = sys_h
        .set_combat_state(ship_id, CombatState { mjfg_spool_remaining_s: 5.0, ..Default::default() })
        .await;
    assert_eq!(handle_cmd_stop(&ctx, &sess, Some(&bound)).await.unwrap_err().code, "CantMoveWhileModuleActive");
}

#[tokio::test]
async fn sync_tether_disallow_conditions_and_decloak_velocity_restoration() {
    let mut ctx = test_ctx();
    let sys_id = 30_000_142_u32;
    let corp_id = 98_444_001_i64;
    let char_id = 96_850_i64;
    let ship_id = 78_850_i64;
    let struct_id = 1_040_850_001_i64;
    let struct_tid = 35_832_u32;
    let proto_cloak_tid = 99_870_u32;

    if let Some(tid) = attr_id_by_name(&ctx, "tetheringRange") {
        clone_type_with(&mut ctx.sde, struct_tid, struct_tid, 1657, 65, &[(tid, 15_000.0)]);
    }
    let vel_attr = crate::services::space_navigation_advanced::max_velocity_cloak_attr_id(&ctx.sde).unwrap_or(564);
    clone_type_with(&mut ctx.sde, 11370, proto_cloak_tid, 330, 7, &[(vel_attr, 0.25)]);

    let cloak_item_id = 78_851_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().unwrap();
        ch.character_id = char_id;
        ch.corporation_id = corp_id;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        put_item(snap, ship_id, 588, char_id, sys_id as i64, InventoryFlag::Hangar, 1);
        put_item(snap, cloak_item_id, proto_cloak_tid, char_id, ship_id, InventoryFlag::HiSlot0, 1);
        snap.module_active_states.insert(cloak_item_id);
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: struct_tid,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Tether Citadel".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                position: [0.0, 0.0, 0.0],
                shield_hp: 500_000.0,
                armor_hp: 500_000.0,
                hull_hp: 500_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball(ship_ball(ship_id, DVec3::new(2_000.0, 0.0, 0.0)))
        .await;

    // 1. Activate non-covert cloak: base_max_velocity = 300.0, cloak_velocity_multiplier = 0.25 -> 75.0 m/s and ship is tethered
    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, sys_id, ship_id).await;
    let (_, b_cloaked) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let cs_cloaked = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(cs_cloaked.is_cloaked);
    assert!(!cs_cloaked.is_covert_cloak);
    assert!(cs_cloaked.is_tethered);
    assert_eq!(cs_cloaked.cloak_velocity_multiplier, Some(0.25));
    assert!((b_cloaked.max_velocity - 75.0).abs() < 1e-6);

    // 2. Deactivate cloak: baseline max_velocity (300.0) is declaratively restored
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.remove(&cloak_item_id);
    });
    sync_ship_cloak_and_mjfg_from_fitting(&ctx, char_id, sys_id, ship_id).await;
    let (_, b_uncloaked) = sys_h.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let cs_uncloaked = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(!cs_uncloaked.is_cloaked);
    assert!((b_uncloaked.max_velocity - 300.0).abs() < 1e-6);

    // 3. Lance disruption breaks tether
    let mut cs_lance = cs_uncloaked;
    cs_lance.lance_disrupted_remaining_s = 10.0;
    let _ = sys_h.set_combat_state(ship_id, cs_lance).await;
    sync_tether(&ctx, char_id, sys_id, ship_id).await;
    let cs_after = sys_h.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(!cs_after.is_tethered);
}


mod tidi_sim_clock_integration_tests {
    use crate::router::ServerContext;
    use eve_db::{InventoryFlag, InventoryItemRecord, VirtualServerClock, WorldRepository};
    use eve_dogma::attr_ids;
    use eve_sde::{InvType, SdeRegistry};
    use std::collections::HashMap;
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

#[tokio::test]
async fn now_system_sim_filetime_ticks_stays_client_anchored_with_tidi_and_advancetime() {
    use crate::services::serverops_cluster::{
        clear_manual_system_tidi_override, emit_sim_clock_rebase_on_entry_if_needed,
        set_system_tidi_factor,
    };

    let base = 1_750_000_000_u64;
    let ctx = edge_ctx(base);
    let char_id = 90_000_001_i64;
    let sys_a = 30_000_142_u32;
    let sys_b = 30_000_144_u32;
    let user_id = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    ctx.db
        .acquire_online_lock(user_id, 9_101, Some(char_id), true, base)
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_a;
        }
    });
    let _ = ctx.systems.get_or_spawn(sys_a);
    let _ = ctx.systems.get_or_spawn(sys_b);

    let max_skew_ticks: i64 = 5 * 10_000_000;
    let day_ticks: i64 = 86_400 * 10_000_000;
    let jump_secs = 1_119_223_u64; // ~12.95 days (matches live #1143/#1144 skew)

    // Order A: `/advancetime` first, then TiDi tighten -> relax leaves `sim_clock_anchoring` at 1.0x.
    ctx.advance_secs_without_sim_clock_rebase(jump_secs);
    let _ = ctx.drain_notifications_for_char(char_id);
    set_system_tidi_factor(&ctx, sys_a, 0.50);
    clear_manual_system_tidi_override(&ctx, sys_a);
    let _ = emit_sim_clock_rebase_on_entry_if_needed(&ctx, char_id, sys_a);

    let client_ft = ctx.now_machonet_wallclock_filetime_ticks();
    assert!(
        ctx.now_blueos_filetime_ticks() - client_ft > 12 * day_ticks,
        "server virtual clock must lead client clock by ~12.95 days"
    );
    let sim_a_1 = ctx.now_system_sim_filetime_ticks(Some(sys_a));
    let sim_a_2 = ctx.now_system_sim_filetime_ticks(Some(sys_a));
    assert!(
        (sim_a_1 - client_ft).abs() < max_skew_ticks && sim_a_1 - client_ft < day_ticks,
        "anchored sim clock in sys_a drifted from client clock: delta_ms={}",
        (sim_a_1 - client_ft) / 10_000
    );
    assert!(sim_a_2 > sim_a_1, "sim activation timestamps must stay monotonic");
    let rebases: Vec<_> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .filter(|n| n.event == "DoSimClockRebase")
        .collect();
    assert!(!rebases.is_empty(), "expected DoSimClockRebase notifications for sys_a");
    for n in rebases {
        if let Some(eve_proto::PyRep::Tuple(times)) = n.args.first() {
            for t in times {
                let ts = t.as_i64().expect("DoSimClockRebase FILETIME");
                assert!(
                    (ts - client_ft).abs() < max_skew_ticks && ts - client_ft < day_ticks,
                    "DoSimClockRebase timestamp drifted >24h into client future"
                );
            }
        }
    }

    // Order B: TiDi anchored first on sys_b, then additional `/advancetime` jump afterwards.
    set_system_tidi_factor(&ctx, sys_b, 0.50);
    clear_manual_system_tidi_override(&ctx, sys_b);
    ctx.advance_secs_without_sim_clock_rebase(jump_secs);
    let client_ft_after = ctx.now_machonet_wallclock_filetime_ticks();
    let sim_b_1 = ctx.now_system_sim_filetime_ticks(Some(sys_b));
    let sim_b_2 = ctx.now_system_sim_filetime_ticks(Some(sys_b));
    assert!(
        (sim_b_1 - client_ft_after).abs() < max_skew_ticks && sim_b_1 - client_ft_after < day_ticks,
        "pre-anchored sys_b drifted across /advancetime: delta_ms={}",
        (sim_b_1 - client_ft_after) / 10_000
    );
    assert!(sim_b_2 > sim_b_1);
}

#[tokio::test]
async fn anchor_system_sim_clock_offset_diverges_wall_and_sim_domains_at_tidi_1() {
    use crate::services::serverops_cluster::set_system_tidi_factor;
    use eve_db::clock::{SimFileTime, WallFileTime, FILETIME_TICKS_PER_MS};

    let base = 1_750_000_000_u64;
    let ctx = edge_ctx(base);
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let user_id = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    ctx.db
        .acquire_online_lock(user_id, 9_102, Some(char_id), true, base)
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
    });

    // Anchor a non-zero (sim_time - wallclock) offset (-300_000 ms) while TiDi remains 1.0x.
    let offset_ms = -300_000_i64;
    let sim_clock = ctx.anchor_system_sim_clock_with_offset_ms(sys_id, offset_ms, 1.0);
    assert_eq!(sim_clock.sim_minus_wall_offset_ms(), Some(offset_ms));
    assert!((sim_clock.tidi_factor() - 1.0).abs() < 1e-9);

    let wall_0: WallFileTime = ctx.now_machonet_wall_filetime();
    let sim_0: SimFileTime = ctx
        .peek_system_sim_filetime(sys_id)
        .expect("anchored system must expose peek_system_sim_filetime");
    assert_eq!(sim_clock.last_wall_filetime(), Some(wall_0));
    assert_eq!(sim_clock.sim_filetime(), sim_0);
    assert_eq!(
        sim_0.as_ticks() - wall_0.as_ticks(),
        offset_ms * FILETIME_TICKS_PER_MS,
        "SimFileTime must trail WallFileTime by -300_000 ms even at TiDi = 1.0"
    );

    // Anchoring with a non-1.0 TiDi factor synchronizes manual_tidi_overrides and live SystemHandle.
    let tidi_sys = 30_000_144_u32;
    let tidi_clock = ctx.anchor_system_sim_clock_with_offset_ms(tidi_sys, offset_ms, 0.25);
    assert_eq!(tidi_clock.last_wall_filetime(), Some(wall_0));
    assert_eq!(
        Some(tidi_clock.sim_filetime()),
        ctx.peek_system_sim_filetime(tidi_sys)
    );
    assert!((tidi_clock.tidi_factor() - 0.25).abs() < 1e-9);
    assert!(
        (crate::services::serverops_cluster::get_system_tidi_factor(&ctx, tidi_sys) - 0.25).abs()
            < 1e-9
    );
    assert!(
        (ctx.systems.get_or_spawn(tidi_sys).tidi_factor() - 0.25).abs() < 1e-9,
        "lazy-spawned SystemHandle must inherit 0.25 TiDi from anchored manual_tidi_overrides"
    );
    // Re-anchoring an already-spawned system updates its live SystemHandle TiDi factor cleanly.
    let _ = ctx.anchor_system_sim_clock_with_offset_ms(tidi_sys, offset_ms, 0.50);
    assert!(
        (ctx.systems.get_handle(tidi_sys).unwrap().tidi_factor() - 0.50).abs() < 1e-9
    );

    // Advance 10 real seconds at TiDi = 1.0: both clocks advance +10s preserving the -300_000 ms offset.
    ctx.advance_secs(10);
    let wall_1 = ctx.now_machonet_wall_filetime();
    let sim_1 = ctx.now_system_sim_filetime_for_char(char_id);
    assert_eq!(wall_1, wall_0.saturating_add_secs(10));
    assert_eq!(sim_1, sim_0.saturating_add_secs(10));
    assert_eq!(sim_1.as_ticks() - wall_1.as_ticks(), offset_ms * FILETIME_TICKS_PER_MS);

    // Unrebased /advancetime keeps MachoNet wallclock steady while translating virtual expiry into
    // client-aligned WallFileTime vs anchored SimFileTime domains without mixing them.
    ctx.advance_secs_without_sim_clock_rebase(60);
    assert_eq!(ctx.now_machonet_wall_filetime(), wall_1);
    let virtual_expiry = ctx.now_unix_secs() + 45;
    let wall_exp = ctx.virtual_unix_to_machonet_wall_filetime(virtual_expiry);
    let sim_exp = ctx.virtual_unix_expiry_to_sim_filetime_for_char(char_id, virtual_expiry);
    assert_eq!(wall_exp, wall_1.saturating_add_secs(45));
    assert_eq!(sim_exp, sim_1.saturating_add_secs(45));
    assert_eq!(sim_exp.as_ticks() - wall_exp.as_ticks(), offset_ms * FILETIME_TICKS_PER_MS);

    // Lowering TiDi to 0.50 advances SimFileTime by half wall time while preserving monotonicity.
    let applied = set_system_tidi_factor(&ctx, sys_id, 0.50);
    assert!((applied - 0.50).abs() < 1e-9);
    ctx.advance_secs(20);
    let wall_2 = ctx.now_machonet_wall_filetime();
    let sim_2_peek = ctx.peek_system_sim_filetime(sys_id).expect("anchored sim clock");
    let sim_2 = ctx.now_system_sim_filetime_for_char(char_id);
    assert_eq!(wall_2, wall_1.saturating_add_secs(20));
    assert_eq!(sim_2_peek, sim_1.saturating_add_secs(10));
    assert_eq!(sim_2, sim_2_peek);
    assert_eq!(
        sim_2.as_ticks() - wall_2.as_ticks(),
        (offset_ms - 10_000) * FILETIME_TICKS_PER_MS
    );
    // At 0.50x TiDi, remaining wall duration (+40s) maps to +20s in SimFileTime.
    let sim_exp_tidi =
        ctx.virtual_unix_expiry_to_sim_filetime_for_char(char_id, ctx.now_unix_secs() + 40);
    assert_eq!(sim_exp_tidi, sim_2.saturating_add_secs(20));
}

#[tokio::test]
async fn unanchored_and_anchored_invuln_notifications_track_virtual_server_clock() {
    use eve_db::clock::FILETIME_TICKS_PER_MS;
    use eve_machonet::SessionState;

    let base = 1_800_000_000_u64;
    let ctx = edge_ctx(base);
    ctx.advance_secs(10);

    // 1. Unanchored system: both OnInvulunOnUndockingUpdated and OnRestoringInvulnUpdated
    // track VirtualServerClock (now_machonet_wall_filetime) instead of host SystemTime::now().
    let sys_unanchored = 30_000_142_u32;
    let station_a = 60_003_760_i64;
    let char_a = 90_000_001_i64;
    let ship_a = 910_000_101_i64;
    let (user_a, corp_a) = ctx.db.with_snapshot(|s| {
        let c = &s.characters[&char_a];
        (c.user_id, c.corporation_id)
    });
    ctx.db
        .acquire_online_lock(user_a, 9_201, Some(char_a), true, ctx.now_unix_secs())
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_a) {
            ch.station_id = Some(station_a);
            ch.structure_id = None;
            ch.solar_system_id = sys_unanchored;
            ch.active_ship_id = ship_a;
        }
        snap.items.insert(
            ship_a,
            make_item(ship_a, 587, char_a, station_a, InventoryFlag::Hangar),
        );
    });
    let mut sess_a = SessionState::new(9_201);
    sess_a.user_id = Some(user_a);
    sess_a.character_id = Some(char_a);
    sess_a.corporation_id = Some(corp_a);
    sess_a.solar_system_id = Some(sys_unanchored);
    sess_a.station_id = Some(station_a);
    sess_a.ship_id = Some(ship_a);

    crate::services::station_structure::handle(
        &ctx,
        &mut sess_a,
        "stationSvc",
        "Undock",
        &[],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("unanchored undock ok");

    let wall_a0 = ctx.now_machonet_wall_filetime();
    let expected_undock_end_a = wall_a0.saturating_add_secs(30).as_ticks();
    let notifs_a = ctx.drain_notifications_for_char(char_a);
    let restoring_a0 = notifs_a
        .iter()
        .find(|n| n.event == "OnRestoringInvulnUpdated")
        .expect("unanchored OnRestoringInvulnUpdated");
    assert_eq!(restoring_a0.args[1].as_i64(), Some(expected_undock_end_a));
    let undocking_a0 = notifs_a
        .iter()
        .find(|n| n.event == "OnInvulunOnUndockingUpdated")
        .expect("unanchored OnInvulunOnUndockingUpdated");
    assert_eq!(undocking_a0.args[1].as_i64(), Some(expected_undock_end_a));

    ctx.advance_secs(25);
    let wall_a1 = ctx.now_machonet_wall_filetime();
    assert_eq!(wall_a1, wall_a0.saturating_add_secs(25));
    crate::services::notify_emitters_seasons_tactical::emit_restoring_invuln_updated(
        &ctx,
        char_a,
        ship_a,
        150_000_000,
    );
    let notifs_a1 = ctx.drain_notifications_for_char(char_a);
    let restoring_a1 = notifs_a1
        .iter()
        .find(|n| n.event == "OnRestoringInvulnUpdated")
        .expect("unanchored OnRestoringInvulnUpdated after advance_secs");
    assert_eq!(
        restoring_a1.args[1].as_i64(),
        Some(wall_a1.as_ticks() + 150_000_000)
    );

    ctx.advance_secs_without_sim_clock_rebase(300);
    assert_eq!(ctx.now_machonet_wall_filetime(), wall_a1);
    crate::services::notify_emitters_seasons_tactical::emit_restoring_invuln_updated(
        &ctx,
        char_a,
        ship_a,
        150_000_000,
    );
    let notifs_a2 = ctx.drain_notifications_for_char(char_a);
    let restoring_a2 = notifs_a2
        .iter()
        .find(|n| n.event == "OnRestoringInvulnUpdated")
        .expect("unanchored OnRestoringInvulnUpdated after unrebased advance");
    assert_eq!(
        restoring_a2.args[1].as_i64(),
        Some(wall_a1.as_ticks() + 150_000_000)
    );

    // 2. Offset-anchored system (-300_000 ms): both notifications shift by the system's anchored
    // SimFileTime offset and track subsequent VirtualServerClock progression.
    let sys_anchored = 30_000_144_u32;
    let station_b = 60_003_761_i64;
    let char_b = 90_000_777_i64;
    let ship_b = 910_000_777_i64;
    let offset_ms = -300_000_i64;
    let _ = ctx.anchor_system_sim_clock_with_offset_ms(sys_anchored, offset_ms, 1.0);
    ctx.advance_secs(1);
    ctx.db.with_mut_snapshot(|snap| {
        let mut acc = snap
            .accounts
            .values()
            .find(|a| a.user_id == user_a)
            .expect("user_a account")
            .clone();
        acc.user_id = char_b as u64;
        acc.username = format!("invuln_{char_b}");
        snap.accounts.insert(acc.username.clone(), acc);

        let mut ch = snap.characters[&char_a].clone();
        ch.character_id = char_b;
        ch.user_id = char_b as u64;
        ch.name = "Anchored Invuln Pilot".into();
        ch.station_id = Some(station_b);
        ch.structure_id = None;
        ch.solar_system_id = sys_anchored;
        ch.active_ship_id = ship_b;
        snap.characters.insert(char_b, ch);
        snap.items.insert(
            ship_b,
            make_item(ship_b, 587, char_b, station_b, InventoryFlag::Hangar),
        );
    });
    ctx.db
        .acquire_online_lock(char_b as u64, 9_202, Some(char_b), true, ctx.now_unix_secs())
        .unwrap();
    let mut sess_b = SessionState::new(9_202);
    sess_b.user_id = Some(char_b as u64);
    sess_b.character_id = Some(char_b);
    sess_b.corporation_id = Some(corp_a);
    sess_b.solar_system_id = Some(sys_anchored);
    sess_b.station_id = Some(station_b);
    sess_b.ship_id = Some(ship_b);

    crate::services::station_structure::handle(
        &ctx,
        &mut sess_b,
        "stationSvc",
        "Undock",
        &[],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("anchored undock ok");

    let wall_b0 = ctx.now_machonet_wall_filetime();
    let sim_b0 = ctx
        .peek_system_sim_filetime(sys_anchored)
        .expect("anchored sys sim time");
    assert_eq!(
        sim_b0.as_ticks() - wall_b0.as_ticks(),
        offset_ms * FILETIME_TICKS_PER_MS
    );
    let expected_undock_end_b = sim_b0.saturating_add_secs(30).as_ticks();
    let notifs_b = ctx.drain_notifications_for_char(char_b);
    let restoring_b0 = notifs_b
        .iter()
        .find(|n| n.event == "OnRestoringInvulnUpdated")
        .expect("anchored OnRestoringInvulnUpdated");
    assert_eq!(restoring_b0.args[1].as_i64(), Some(expected_undock_end_b));
    let undocking_b0 = notifs_b
        .iter()
        .find(|n| n.event == "OnInvulunOnUndockingUpdated")
        .expect("anchored OnInvulunOnUndockingUpdated");
    // Same-tick monotonic #1081 clamp increments +1 tick per same-millisecond sim-clock read in Undock.
    let undocking_b0_ts = undocking_b0
        .args[1]
        .as_i64()
        .expect("anchored OnInvulunOnUndockingUpdated timestamp");
    assert!(
        (expected_undock_end_b..=expected_undock_end_b + 5).contains(&undocking_b0_ts),
        "anchored OnInvulunOnUndockingUpdated ({undocking_b0_ts}) must match sim_b0+30s ({expected_undock_end_b}) within same-tick #1081 monotonic clamp"
    );

    ctx.advance_secs(12);
    let sim_b1 = ctx
        .peek_system_sim_filetime(sys_anchored)
        .expect("anchored sys sim time after advance");
    assert_eq!(sim_b1, sim_b0.saturating_add_secs(12));
    crate::services::notify_emitters_seasons_tactical::emit_restoring_invuln_updated(
        &ctx,
        char_b,
        ship_b,
        200_000_000,
    );
    let notifs_b1 = ctx.drain_notifications_for_char(char_b);
    let restoring_b1 = notifs_b1
        .iter()
        .find(|n| n.event == "OnRestoringInvulnUpdated")
        .expect("anchored OnRestoringInvulnUpdated after advance");
    assert_eq!(
        restoring_b1.args[1].as_i64(),
        Some(sim_b1.as_ticks() + 200_000_000)
    );
}

#[tokio::test]
async fn pure_1x_offset_anchor_does_not_freeze_reactivation_cooldowns_after_step_manual() {
    let base = 1_800_000_000_u64;
    let ctx = edge_ctx(base);
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 910_196_101_i64;
    let mod_id = 910_196_102_i64;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.items.insert(
            ship_id,
            make_item(ship_id, 587, char_id, i64::from(sys_id), InventoryFlag::None),
        );
        snap.items.insert(
            mod_id,
            make_item(mod_id, 90001, char_id, ship_id, InventoryFlag::HiSlot0),
        );
    });

    // Anchor default ScenarioBuilder -300_000 ms offset at 1.0x and advance physics once (`step_manual`)
    // so `cur_sys_sim_s > 0.0`, then record a 10s reactivation delay.
    let _ = ctx.anchor_system_sim_clock_with_offset_ms(sys_id, -300_000, 1.0);
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h.step_manual(1.0).await.unwrap();
    assert_eq!(
        ctx.resolve_sys_tidi_mode(Some(sys_id)),
        (1.0, false),
        "pure 1.0x offset anchor must not mark tidi_history_systems"
    );

    ctx.record_module_reactivation_delay(ship_id, mod_id, 10.0);
    assert!(ctx.is_module_in_reactivation_delay(ship_id, mod_id));

    // Advance virtual time via ctx.advance_secs (without stepping physics): remaining cooldown must shrink
    // and expire after 11s instead of freezing or pushing expiry forward.
    let exp_initial = ctx
        .resolve_active_reactivation_cooldown(ship_id, mod_id)
        .expect("initial active cooldown");
    ctx.advance_secs(5);
    assert!(ctx.is_module_in_reactivation_delay(ship_id, mod_id));
    let exp_after_5s = ctx
        .resolve_active_reactivation_cooldown(ship_id, mod_id)
        .expect("remaining cooldown at +5s");
    assert!(
        (exp_after_5s - exp_initial).abs() < 1e-6,
        "expiry timestamp must stay constant across ctx.advance_secs instead of drifting forward"
    );
    ctx.advance_secs(6);
    assert!(
        !ctx.is_module_in_reactivation_delay(ship_id, mod_id),
        "reactivation cooldown must expire across ctx.advance_secs on a 1.0x offset-anchored system"
    );

    // Genuine TiDi (< 1.0) followed by clearing back to 1.0x STILL records tidi_history_systems = true.
    crate::services::serverops_cluster::set_system_tidi_factor(&ctx, sys_id, 0.50);
    assert_eq!(ctx.resolve_sys_tidi_mode(Some(sys_id)), (0.50, true));
    crate::services::serverops_cluster::clear_manual_system_tidi_override(&ctx, sys_id);
    assert_eq!(ctx.resolve_sys_tidi_mode(Some(sys_id)), (1.0, true));
}

#[tokio::test]
async fn anchor_tidi_on_occupied_system_preserves_pre_anchor_delta_pins_autoscaler_and_entry_reemits_timers() {
    use crate::services::combat_crimewatch::crimewatch_timers::emit_crimewatch_timer_notifications;
    use crate::services::serverops_cluster::{
        emit_sim_clock_rebase_on_entry_if_needed, set_system_tidi_factor,
    };
    use eve_db::clock::FILETIME_TICKS_PER_MS;
    use eve_db::clock::FILETIME_TICKS_PER_SEC;
    use eve_proto::PyRep;

    let base = 1_800_000_000_u64;
    let ctx = edge_ctx(base);
    let char_a = 90_000_001_i64;
    let sys_a = 30_000_142_u32;
    let user_a = ctx.db.with_snapshot(|s| s.characters[&char_a].user_id);
    ctx.db
        .acquire_online_lock(user_a, 9_301, Some(char_a), true, base)
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_a) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_a;
        }
    });

    let pvp_exp = base + 900;
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.get_or_create(char_a).pvp_timer_until_unix = pvp_exp;
    }
    emit_crimewatch_timer_notifications(&ctx, char_a, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_a);

    ctx.advance_secs(5);
    let _ = ctx.drain_notifications_for_char(char_a);
    let pre_sim_ft = ctx.now_machonet_wallclock_filetime_ticks();

    // Anchor occupied system with -300_000 ms offset + 0.25 TiDi:
    // must emit true non-zero DoSimClockRebase((pre_sim_ft, pre_sim_ft - 300s)), pin autoscaler,
    // and re-emit scaled OnPvpTimerUpdate.
    let offset_ms = -300_000_i64;
    let sim_clock = ctx.anchor_system_sim_clock_with_offset_ms(sys_a, offset_ms, 0.25);
    assert_eq!(sim_clock.sim_filetime().as_ticks(), pre_sim_ft + offset_ms * FILETIME_TICKS_PER_MS);
    {
        let cn = ctx.systems.cluster_nodes.read().unwrap();
        let auto = cn
            .system_tidi_autoscalers
            .get(&sys_a)
            .expect("autoscaler entry must be pinned");
        assert_eq!(auto.pinned_factor, Some(0.25));
    }
    let notifs_a = ctx.drain_notifications_for_char(char_a);
    let rebase_pos = notifs_a
        .iter()
        .position(|n| n.event == "DoSimClockRebase")
        .expect("DoSimClockRebase when anchoring occupied system");
    let pvp_pos = notifs_a
        .iter()
        .position(|n| n.event == "OnPvpTimerUpdate")
        .expect("re-emitted OnPvpTimerUpdate after anchor rebase");
    assert!(rebase_pos < pvp_pos);
    let PyRep::Tuple(times) = &notifs_a[rebase_pos].args[0] else {
        panic!("DoSimClockRebase tuple");
    };
    assert_eq!(times[0].as_i64(), Some(pre_sim_ft));
    assert_eq!(
        times[1].as_i64(),
        Some(pre_sim_ft + offset_ms * FILETIME_TICKS_PER_MS)
    );
    let expected_pvp_a =
        sim_clock.sim_filetime().as_ticks() + ((895 * FILETIME_TICKS_PER_SEC) / 4);
    assert_eq!(notifs_a[pvp_pos].args[1].as_i64(), Some(expected_pvp_a));

    // Occupied-system anchor broadcast must mark `char_a` rebased at the committed generation so
    // an immediate UpdateStateRequest / entry check emits 0 duplicate DoSimClockRebase shifts.
    assert!(
        !emit_sim_clock_rebase_on_entry_if_needed(&ctx, char_a, sys_a),
        "already-broadcast in-space pilot must not receive a duplicate entry DoSimClockRebase"
    );
    assert_eq!(
        ctx.drain_notifications_for_char(char_a)
            .into_iter()
            .filter(|n| n.event == "DoSimClockRebase")
            .count(),
        0
    );

    // Subsequent TiDi transition via `emit_sim_clock_rebase` must likewise keep `char_rebased_system_gen` synced.
    let _ = set_system_tidi_factor(&ctx, sys_a, 0.50);
    let tidi_notifs_a = ctx.drain_notifications_for_char(char_a);
    assert_eq!(
        tidi_notifs_a
            .iter()
            .filter(|n| n.event == "DoSimClockRebase")
            .count(),
        1
    );
    assert!(
        !emit_sim_clock_rebase_on_entry_if_needed(&ctx, char_a, sys_a),
        "TiDi broadcast must also mark in-space pilot rebased at the new generation"
    );
    assert_eq!(
        ctx.drain_notifications_for_char(char_a)
            .into_iter()
            .filter(|n| n.event == "DoSimClockRebase")
            .count(),
        0
    );

    // Entry rebase into a dilated 0.25x system also re-emits scaled active CrimeWatch timers.
    let sys_b = 30_000_144_u32;
    let char_b = 90_000_888_i64;
    set_system_tidi_factor(&ctx, sys_b, 0.25);
    ctx.db.with_mut_snapshot(|snap| {
        let mut acc = snap
            .accounts
            .values()
            .find(|a| a.user_id == user_a)
            .expect("user_a account")
            .clone();
        acc.user_id = char_b as u64;
        acc.username = format!("entry_{char_b}");
        snap.accounts.insert(acc.username.clone(), acc);

        let mut ch = snap.characters[&char_a].clone();
        ch.character_id = char_b;
        ch.user_id = char_b as u64;
        ch.name = "Entry TiDi Pilot".into();
        ch.station_id = Some(60_003_760);
        ch.structure_id = None;
        ch.solar_system_id = sys_b;
        snap.characters.insert(char_b, ch);
    });
    ctx.db
        .acquire_online_lock(char_b as u64, 9_302, Some(char_b), true, ctx.now_unix())
        .unwrap();
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.get_or_create(char_b).pvp_timer_until_unix = ctx.now_unix_secs() + 400;
    }
    emit_crimewatch_timer_notifications(&ctx, char_b, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_b);

    // Move char_b into space in dilated `sys_b` and trigger entry rebase.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_b) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_b;
        }
    });
    assert!(emit_sim_clock_rebase_on_entry_if_needed(&ctx, char_b, sys_b));
    let entry_notifs = ctx.drain_notifications_for_char(char_b);
    let r_pos = entry_notifs
        .iter()
        .position(|n| n.event == "DoSimClockRebase")
        .expect("entry DoSimClockRebase");
    let p_pos = entry_notifs
        .iter()
        .position(|n| n.event == "OnPvpTimerUpdate")
        .expect("entry OnPvpTimerUpdate re-emitted after entry DoSimClockRebase");
    assert!(r_pos < p_pos);
    let sim_b = ctx.peek_system_sim_filetime(sys_b).unwrap();
    assert_eq!(
        entry_notifs[p_pos].args[1].as_i64(),
        Some(sim_b.as_ticks() + 100 * FILETIME_TICKS_PER_SEC)
    );
}

#[tokio::test]
async fn backward_reanchor_resets_last_sim_activation_clamp_to_match_peek_sim_filetime() {
    use crate::services::serverops_cluster::set_system_tidi_factor;

    let base = 1_800_000_000_u64;
    let ctx = edge_ctx(base);
    let char_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
    });

    // Seed higher `last_sim_activation_ft_by_system` via TiDi and same-tick read, then re-anchor backward (-300_000 ms).
    let _ = set_system_tidi_factor(&ctx, sys_id, 0.50);
    let wall_0 = ctx.now_machonet_wall_filetime();
    let _ = ctx.now_system_sim_filetime(Some(sys_id));

    let sim_clock = ctx.anchor_system_sim_clock_with_offset_ms(sys_id, -300_000, 0.25);
    let peek_0 = ctx
        .peek_system_sim_filetime(sys_id)
        .expect("backward re-anchored sim clock");
    assert_eq!(sim_clock.sim_filetime(), peek_0);
    assert_eq!(
        peek_0.as_ticks(),
        wall_0.saturating_sub_secs(300).as_ticks(),
        "peek_system_sim_filetime must trail wall_0 by 300s"
    );

    // `now_system_sim_filetime` must NOT stay clamped +300s ahead at the pre-anchor activation stamp.
    let now_0 = ctx.now_system_sim_filetime(Some(sys_id));
    assert!(
        now_0.as_ticks() >= peek_0.as_ticks() && now_0.as_ticks() <= peek_0.as_ticks() + 1,
        "now_system_sim_filetime ({now_0:?}) must align with peek_0 ({peek_0:?}), not stale wall_0 ({wall_0:?})"
    );
    assert!(now_0.as_ticks() < wall_0.as_ticks());
    let now_char = ctx.now_system_sim_filetime_for_char(char_id);
    assert!(
        now_char.as_ticks() >= peek_0.as_ticks() && now_char.as_ticks() <= peek_0.as_ticks() + 2
    );
    let exp_sim = ctx.virtual_unix_expiry_to_sim_filetime_for_char(char_id, ctx.now_unix_secs() + 40);
    assert_eq!(exp_sim, peek_0.saturating_add_secs(10));

    ctx.advance_secs(4);
    let peek_1 = ctx.peek_system_sim_filetime(sys_id).unwrap();
    assert_eq!(peek_1, peek_0.saturating_add_secs(1));
    assert_eq!(ctx.now_system_sim_filetime(Some(sys_id)), peek_1);

    // Pure 1.0x backward anchor bumps rebase_generation_by_system once (not 1 -> 2) and avoids stale clamp.
    let pure_sys = 30_000_144_u32;
    let pure_clock = ctx.anchor_system_sim_clock_with_offset_ms(pure_sys, -300_000, 1.0);
    let pure_peek = ctx.peek_system_sim_filetime(pure_sys).unwrap();
    assert_eq!(pure_clock.sim_filetime(), pure_peek);
    let pure_now = ctx.now_system_sim_filetime(Some(pure_sys));
    assert!(
        pure_now.as_ticks() >= pure_peek.as_ticks() && pure_now.as_ticks() <= pure_peek.as_ticks() + 1
    );
    let gen = ctx
        .systems
        .cluster_nodes
        .read()
        .unwrap()
        .rebase_generation_by_system
        .get(&pure_sys)
        .copied();
    assert_eq!(gen, Some(1), "single anchor must bump rebase generation once");
}

#[tokio::test]
async fn character_jump_clock_does_not_leak_across_non_stargate_relocations() {
    use crate::services::serverops_cluster::sync_jump_clock_and_emit_rebase_if_needed;

    let ctx = edge_ctx(1_800_000_000);
    let char_id = 90_000_001_i64;
    let sys_a = 30_000_142_u32;
    let sys_b = 30_000_144_u32;
    let sys_c = 30_000_145_u32;
    let sys_d = 30_000_146_u32;

    // Jump into dilated `sys_b`, then advance wallclock while dilated anchor sits on `sys_b`.
    assert!(sync_jump_clock_and_emit_rebase_if_needed(&ctx, char_id, sys_a, sys_b, 1.0, 0.25).is_some());
    ctx.advance_secs(16);
    let _ = ctx.drain_notifications_for_char(char_id);

    // Non-stargate relocation into unanchored 1.0x `sys_c`, followed by stargate jump `sys_c -> sys_d`,
    // must ignore stale `(sys_b, ...)` `character_jump_clocks` and emit no spurious rebase.
    assert_eq!(
        sync_jump_clock_and_emit_rebase_if_needed(&ctx, char_id, sys_c, sys_d, 1.0, 1.0),
        None
    );
    assert_eq!(
        ctx.drain_notifications_for_char(char_id)
            .into_iter()
            .filter(|n| n.event == "DoSimClockRebase")
            .count(),
        0
    );
}

#[tokio::test]
async fn clear_manual_system_tidi_override_resets_unspawned_anchored_sim_clock_to_1x() {
    use crate::services::serverops_cluster::{
        clear_manual_system_tidi_override, get_system_tidi_factor,
    };

    let ctx = edge_ctx(1_800_000_000);
    let sys_id = 30_000_144_u32;
    assert!(ctx.systems.get_handle(sys_id).is_none());

    let clock_0 = ctx.anchor_system_sim_clock_with_offset_ms(sys_id, -300_000, 0.25);
    assert!(
        ctx.systems.get_handle(sys_id).is_none(),
        "anchor_system_sim_clock_with_offset_ms must not spawn SystemHandle"
    );
    ctx.advance_secs(20);
    let sim_at_clear = ctx.peek_system_sim_filetime(sys_id).unwrap();
    assert_eq!(sim_at_clear, clock_0.sim_filetime().saturating_add_secs(5));

    // Clearing the manual override while still unspawned must re-anchor `sim_clock_anchoring` to 1.0x.
    assert!((clear_manual_system_tidi_override(&ctx, sys_id) - 1.0).abs() < 1e-9);
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert!((get_system_tidi_factor(&ctx, sys_id) - 1.0).abs() < 1e-9);
    {
        let cn = ctx.systems.cluster_nodes.read().unwrap();
        let (_, _, anchored_tidi) = cn
            .sim_clock_anchoring
            .get(&sys_id)
            .copied()
            .expect("sim_clock_anchoring preserved at 1.0x after clear");
        assert!((anchored_tidi - 1.0).abs() < 1e-9);
    }

    ctx.advance_secs(10);
    let sim_after_10s = ctx.peek_system_sim_filetime(sys_id).unwrap();
    assert_eq!(
        sim_after_10s,
        sim_at_clear.saturating_add_secs(10),
        "unspawned cleared system must advance at 1.0x, not stale 0.25x"
    );
    assert_eq!(ctx.now_system_sim_filetime(Some(sys_id)), sim_after_10s);

    // Subsequent lazy spawn must inherit 1.0x and keep advancing consistently at 1.0x.
    let handle = ctx.systems.get_or_spawn(sys_id);
    assert!((handle.tidi_factor() - 1.0).abs() < 1e-9);
    ctx.advance_secs(10);
    let sim_after_spawn = ctx.peek_system_sim_filetime(sys_id).unwrap();
    assert_eq!(sim_after_spawn, sim_after_10s.saturating_add_secs(10));
    assert_eq!(ctx.now_system_sim_filetime(Some(sys_id)), sim_after_spawn);

    // Clearing when unspawned system was only anchored at 1.0x (-300_000 ms) preserves offset and stays 1.0x.
    let pure_sys = 30_000_145_u32;
    let pure_0 = ctx.anchor_system_sim_clock_with_offset_ms(pure_sys, -300_000, 1.0);
    assert!((clear_manual_system_tidi_override(&ctx, pure_sys) - 1.0).abs() < 1e-9);
    ctx.advance_secs(8);
    assert_eq!(
        ctx.peek_system_sim_filetime(pure_sys).unwrap(),
        pure_0.sim_filetime().saturating_add_secs(8)
    );
}
}
