//! Unit tests for `notify_emitters_seasons_tactical`.

use super::*;
use crate::router::ServerContext;
use eve_db::clock::VirtualServerClock;
use eve_db::{FleetRecord, InventoryFlag, InventoryItemRecord, ServerClock, WorldRepository};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use std::collections::HashSet;
use std::sync::Arc;

fn make_test_type(type_id: u32, group_id: u32, category_id: u32, volume: f64, capacity: f64) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id,
        name: format!("Type-{type_id}"),
        mass: 100.0,
        volume,
        capacity,
        portion_size: 1,
        radius: 10.0,
        base_price: 1000.0,
        published: true,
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
        tech_level: Some(1),
        default_effect_id: None,
        description: String::new(),
        effect_ids: Vec::new(),
        default_attributes: Default::default(),
    }
}

fn make_online_ctx() -> (ServerContext, i64, Arc<VirtualServerClock>) {
    let mut sde = SdeRegistry::default();
    // Ancillary Armor Repairer (group 1199, cap 8.0) + Nanite Repair Paste (type 28668, vol 0.01)
    sde.types.insert(32772, make_test_type(32772, 1199, 7, 5.0, 0.08));
    sde.types.insert(28668, make_test_type(28668, 916, 8, 0.01, 0.0));
    //Incompatible ammo (type 200, group 85)
    sde.types.insert(200, make_test_type(200, 85, 8, 0.01, 0.0));
    // Mobile Cyno Beacon (group 4093)
    sde.types.insert(
        56000,
        make_test_type(
            56000,
            crate::services::mobile_deployables::GROUP_MOBILE_CYNO_BEACON,
            22,
            50.0,
            0.0,
        ),
    );

    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 90_000_001;
    db.acquire_online_lock(1, 501, Some(char_id), true, 1_775_400_000)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000));
    ctx.set_clock(clock.clone());
    (ctx, char_id, clock)
}

#[test]
fn season_slash_commands_transitions_and_challenge_expiry() {
    let (ctx, char_id, _clock) = make_online_ctx();

    assert!(handle_season_slash(&ctx, char_id, "/other").is_none());
    assert_eq!(
        handle_season_slash(&ctx, char_id, "/season unknown")
            .unwrap()
            .expect_err("unknown")
            .code,
        "InvalidSlashArgument"
    );
    assert_eq!(
        handle_season_slash(&ctx, char_id, "/season start 0")
            .unwrap()
            .expect_err("sid=0")
            .code,
        "InvalidSlashArgument"
    );
    assert_eq!(
        handle_season_slash(&ctx, char_id, "/season start 10 0")
            .unwrap()
            .expect_err("days=0")
            .code,
        "InvalidSlashArgument"
    );

    // Start season 10 for 14 days
    let started = handle_season_slash(&ctx, char_id, "/season start 10 14")
        .unwrap()
        .expect("start season 10");
    assert!(!matches!(started, PyRep::None));
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(notifs.iter().any(|n| n.event == "OnSeasonStarted"));

    // Select season 10 for char_id in blobs so ending season 10 clears it
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = crate::services::season_manager::load_season_state_from_blobs(snap, char_id);
        st.selected_season_id = 10;
        save_season_state_to_blobs(snap, char_id, &st);
    });

    // End season 10 -> emits OnSeasonEnded and OnSeasonSelectionCleared
    let ended = handle_season_slash(&ctx, char_id, "/season end 10")
        .unwrap()
        .expect("end season 10");
    assert_eq!(
        ended,
        PyRep::keyval([
            ("seasonID", PyRep::Integer(10)),
            ("ended", PyRep::Bool(true)),
            ("clearedCharacters", PyRep::Integer(1)),
        ])
    );
    let end_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(end_notifs.iter().any(|n| n.event == "OnSeasonEnded"));
    assert!(end_notifs
        .iter()
        .any(|n| n.event == "OnSeasonSelectionCleared"));

    // Clear selection and reset goals
    assert!(handle_select_season_clear_if_none_or_zero(&ctx, char_id, Some(&PyRep::Integer(5))).is_none());
    assert_eq!(
        handle_season_slash(&ctx, char_id, "/season clear_selection")
            .unwrap()
            .expect("clear"),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_season_slash(&ctx, char_id, "/season clear_selection 999999999")
            .unwrap()
            .expect_err("missing char")
            .code,
        "CharacterNotFound"
    );
    assert_eq!(
        handle_season_slash(&ctx, char_id, "/season reset_goals")
            .unwrap()
            .expect("reset"),
        PyRep::keyval([
            ("characterID", PyRep::Integer(char_id)),
            ("reset", PyRep::Bool(true)),
            ("seasonPoints", PyRep::Integer(0)),
        ])
    );
    let _ = ctx.drain_notifications_for_char(char_id);

    // Reconcile FSD reload and challenge expiration
    reconcile_seasons_on_fsd_reload(&ctx, char_id);
    let challenge_kv = PyRep::keyval([("challengeID", PyRep::Integer(88))]);
    emit_expired_challenges(&ctx, char_id, vec![(77, challenge_kv.clone())]);
    let fsd_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(fsd_notifs
        .iter()
        .any(|n| n.event == "OnSeasonsFsdDataChanged"));
    assert!(fsd_notifs.iter().any(|n| n.event == "OnChallengeExpired"
        && n.args == vec![PyRep::Integer(77), challenge_kv.clone()]));
}

#[test]
fn tactical_fleet_weapon_bank_and_load_ammo_handlers() {
    let (ctx, char_id, _) = make_online_ctx();
    let ship_id = 100_000_001_i64;
    let station_id = 60_003_760_i64;
    let mod1_id = 880_001_i64;
    let mod2_id = 880_002_i64;
    let paste_id = 880_003_i64;
    let bad_ammo_id = 880_004_i64;
    let beacon_id = 880_005_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.weapon_banks
            .entry(ship_id)
            .or_default()
            .insert(mod1_id, vec![mod1_id, mod2_id]);
        snap.fleets.insert(
            5001,
            FleetRecord {
                fleet_id: 5001,
                boss_id: char_id,
                members: vec![char_id],
                motd: String::new(),
                free_move: false,
                is_registered: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod1_id,
            InventoryItemRecord {
                item_id: mod1_id,
                type_id: 32772,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::LoSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod2_id,
            InventoryItemRecord {
                item_id: mod2_id,
                type_id: 32772,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::LoSlot1,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            paste_id,
            InventoryItemRecord {
                item_id: paste_id,
                type_id: 28668,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 50,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            bad_ammo_id,
            InventoryItemRecord {
                item_id: bad_ammo_id,
                type_id: 200,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 50,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            beacon_id,
            InventoryItemRecord {
                item_id: beacon_id,
                type_id: 56000,
                owner_id: char_id,
                location_id: 30_000_142,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    assert_eq!(char_fleet_id(&ctx, char_id), Some(5001));
    emit_restoring_invuln_updated(&ctx, char_id, ship_id, 300_000_000);
    emit_fleet_escalating_path_if_in_fleet(&ctx, char_id, 444);
    on_deployable_deactivated(&ctx, Some(5001), beacon_id);

    let mut session = SessionState::new(501);
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.ship_id = Some(ship_id);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);

    // Incompatible ammo rejected
    let err = handle_load_ammo(
        &ctx,
        &session,
        &[
            PyRep::Integer(ship_id),
            PyRep::List(vec![PyRep::Integer(mod1_id)]),
            PyRep::List(vec![PyRep::Integer(bad_ammo_id)]),
        ],
    )
    .expect_err("incompatible ammo");
    assert_eq!(err.code, "IncompatibleAmmo");

    // Valid AAR paste load expands across grouped weapon bank (mod1 + mod2, 8 rounds each = 16 total)
    let res = handle_load_ammo(
        &ctx,
        &session,
        &[
            PyRep::Integer(ship_id),
            PyRep::List(vec![PyRep::Integer(mod1_id)]),
            PyRep::List(vec![PyRep::Integer(paste_id)]),
        ],
    )
    .expect("load paste succeeds");
    assert_eq!(
        res,
        PyRep::keyval([
            ("reloadTimeMs", PyRep::Real(10_000.0)),
            ("totalLoaded", PyRep::Integer(16)),
        ])
    );

    let notifs = ctx.drain_notifications_for_char(char_id);
    let events: HashSet<&str> = notifs.iter().map(|n| n.event.as_str()).collect();
    assert!(events.contains("OnRestoringInvulnUpdated"));
    assert!(events.contains("OnFleetEscalatingPathMessage"));
    assert!(events.contains("OnFleetJumpBeaconDeployableChange"));
    assert!(events.contains("OnChargeBeingLoadedToModule"));
    assert!(events.contains("OnChargeLoadedToModule"));
    assert!(events.contains("OnAmmoInBankChanged"));
}

#[test]
fn check_and_emit_season_transitions_skips_repeat_writes_when_catalog_empty() {
    let (ctx, char_id, clock) = make_online_ctx();

    // First call initializes `announced_season_init = true` even when the SDE has no FSD seasons.
    check_and_emit_season_transitions(&ctx);
    let seq_after_init = ctx.db.with_snapshot(|s| s.wal_seq);
    assert!(ctx
        .db
        .with_snapshot(|s| s.seasons_and_campaigns.announced_season_init));

    // Subsequent calls with an empty catalog must not repeat mutating snapshot transactions.
    for _ in 0..5 {
        clock.advance_secs(1);
        check_and_emit_season_transitions(&ctx);
    }
    assert_eq!(
        ctx.db.with_snapshot(|s| s.wal_seq),
        seq_after_init,
        "empty season catalog must not trigger per-tick with_mut_snapshot writes"
    );

    // Configuring a season later with `seasons_catalog` still empty must still pick up & emit transitions.
    let now_ft = ctx.now_blueos_filetime_ticks();
    ctx.db.with_mut_snapshot(|snap| {
        snap.seasons_and_campaigns.season_configuration = Some(SeasonConfig {
            season_id: 991,
            template_id: 991,
            season_name: "LateConfiguredSeason".into(),
            start_time_ft: now_ft + 10 * 10_000_000,
            end_time_ft: now_ft + 100 * 10_000_000,
            ..SeasonConfig::default()
        });
    });
    check_and_emit_season_transitions(&ctx);
    assert!(ctx
        .db
        .with_snapshot(|s| !s.seasons_and_campaigns.seasons_catalog.is_empty()));
    clock.advance_secs(15);
    check_and_emit_season_transitions(&ctx);
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(notifs.iter().any(|n| n.event == "OnSeasonStarted"));
}

#[test]
fn issue_1348_season_lifecycle_notifications_clear_initialized_sessions() {
    use crate::services::season_manager::{
        mark_season_session_initialized, sweep_expired_online_challenges, CharacterChallenge,
    };

    let (ctx, char_id, clock) = make_online_ctx();
    let sid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    let sess_id = ctx
        .db
        .get_online_session(sid)
        .map(|s| s.session_id)
        .expect("online session");
    let now_ft = ctx.now_blueos_filetime_ticks();

    // Seed expired challenge 297 so sweep_expired_online_challenges would fire if marker stayed set.
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_season_state_from_blobs(snap, char_id);
        st.selected_season_id = 10;
        st.challenges.insert(
            297,
            CharacterChallenge {
                challenge_id: 297,
                season_id: 10,
                expiration_date: now_ft - 1_000_000,
                max_progress: 1,
                ..Default::default()
            },
        );
        save_season_state_to_blobs(snap, char_id, &st);
        snap.seasons_and_campaigns.seasons_catalog = BTreeMap::from([(
            10,
            SeasonConfig {
                season_id: 10,
                template_id: 10,
                season_name: "Season 10".into(),
                start_time_ft: now_ft - 10_000_000,
                end_time_ft: now_ft + 600_000_000,
                ..Default::default()
            },
        )]);
    });

    // 1. select_season(0) / select_season(None) clears initialized marker.
    mark_season_session_initialized(&ctx, char_id, sess_id);
    assert_eq!(
        handle_select_season_clear_if_none_or_zero(&ctx, char_id, Some(&PyRep::Integer(0)))
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    sweep_expired_online_challenges(&ctx);
    let notifs_zero = ctx.drain_notifications_for_char(char_id);
    assert!(notifs_zero.iter().any(|n| n.event == "OnSeasonSelectionCleared"));
    assert!(notifs_zero.iter().all(|n| n.event != "OnChallengeExpired"));

    // 2. /season start clears initialized marker across all online sessions.
    mark_season_session_initialized(&ctx, char_id, sess_id);
    assert!(handle_season_slash(&ctx, char_id, "/season start 10 30").unwrap().is_ok());
    sweep_expired_online_challenges(&ctx);
    let notifs_start = ctx.drain_notifications_for_char(char_id);
    assert!(notifs_start.iter().any(|n| n.event == "OnSeasonStarted"));
    assert!(notifs_start.iter().all(|n| n.event != "OnChallengeExpired"));

    // 3. /season end clears initialized marker and emits OnSeasonEnded without OnChallengeExpired.
    mark_season_session_initialized(&ctx, char_id, sess_id);
    assert!(handle_season_slash(&ctx, char_id, "/season end 10").unwrap().is_ok());
    clock.advance_secs(1);
    sweep_expired_online_challenges(&ctx);
    let notifs_end = ctx.drain_notifications_for_char(char_id);
    assert!(notifs_end.iter().any(|n| n.event == "OnSeasonEnded"));
    assert!(notifs_end.iter().all(|n| n.event != "OnChallengeExpired"));

    // 4. reconcile_seasons_on_fsd_reload clears initialized marker on OnSeasonsFsdDataChanged.
    mark_season_session_initialized(&ctx, char_id, sess_id);
    reconcile_seasons_on_fsd_reload(&ctx, char_id);
    sweep_expired_online_challenges(&ctx);
    let notifs_reload = ctx.drain_notifications_for_char(char_id);
    assert!(notifs_reload.iter().any(|n| n.event == "OnSeasonsFsdDataChanged"));
    assert!(notifs_reload.iter().all(|n| n.event != "OnChallengeExpired"));
}

#[tokio::test]
async fn load_ammo_split_and_in_place_item_change_deltas_and_negative_paths() {
    use std::collections::HashMap;

    let mut sde = SdeRegistry::default();
    let mut ship_t = make_test_type(587, 25, 6, 2500.0, 400.0);
    ship_t.default_attributes.insert(38, 400.0);
    sde.types.insert(587, ship_t);

    let mut blaster_t = make_test_type(561, 74, 7, 5.0, 1.0);
    blaster_t.default_attributes.insert(38, 1.0);
    blaster_t.default_attributes.insert(128, 1.0);
    blaster_t.default_attributes.insert(604, 85.0);
    sde.types.insert(561, blaster_t);

    let mut iron_t = make_test_type(215, 85, 8, 0.0025, 0.0);
    iron_t.default_attributes.insert(128, 1.0);
    iron_t.default_attributes.insert(161, 0.0025);
    sde.types.insert(215, iron_t);

    let mut antimatter_t = make_test_type(222, 85, 8, 0.0025, 0.0);
    antimatter_t.default_attributes.insert(128, 1.0);
    antimatter_t.default_attributes.insert(161, 0.0025);
    sde.types.insert(222, antimatter_t);

    let mut bad_proj_t = make_test_type(201, 83, 8, 0.0025, 0.0);
    bad_proj_t.default_attributes.insert(128, 1.0);
    bad_proj_t.default_attributes.insert(161, 0.0025);
    sde.types.insert(201, bad_proj_t);

    let mut cargo_filler_t = make_test_type(9901, 18, 4, 1.0, 0.0);
    cargo_filler_t.default_attributes.insert(161, 1.0);
    sde.types.insert(9901, cargo_filler_t);

    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 90_000_001_i64;
    let ship_id = 100_000_609_i64;
    let station_id = 60_003_760_i64;
    let blaster0_id = 890_100_i64;
    let blaster1_id = 890_101_i64;
    let blaster2_id = 890_102_i64;
    let blaster3_id = 890_103_i64;
    let blaster4_id = 890_104_i64;
    let iron_split_src_id = 890_201_i64;
    let antimatter_swap_src_id = 890_202_i64;
    let iron_full_cargo_id = 890_203_i64;
    let antimatter_hangar_id = 890_204_i64;
    let bank_full_src_id = 890_205_i64;
    let hangar_overflow_src_id = 890_206_i64;
    let single_round_src_id = 890_207_i64;
    let bad_proj_src_id = 890_208_i64;
    let locked_src_id = 890_209_i64;
    let filler_id = 890_210_i64;

    db.acquire_online_lock(1, 509, Some(char_id), true, 1_775_400_000)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.solar_system_id = 30_000_142;
        }
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for (mid, flag) in [
            (blaster0_id, InventoryFlag::HiSlot0),
            (blaster1_id, InventoryFlag::HiSlot1),
            (blaster2_id, InventoryFlag::HiSlot2),
            (blaster3_id, InventoryFlag::HiSlot3),
            (blaster4_id, InventoryFlag::HiSlot4),
        ] {
            snap.items.insert(
                mid,
                InventoryItemRecord {
                    item_id: mid,
                    type_id: 561,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.weapon_banks
            .entry(ship_id)
            .or_default()
            .insert(blaster3_id, vec![blaster3_id, blaster4_id]);

        for (iid, tid, loc, flag, qty) in [
            (iron_split_src_id, 215, ship_id, InventoryFlag::Cargo, 500),
            (antimatter_swap_src_id, 222, ship_id, InventoryFlag::Cargo, 500),
            (iron_full_cargo_id, 215, ship_id, InventoryFlag::Cargo, 109),
            (antimatter_hangar_id, 222, station_id, InventoryFlag::Hangar, 80),
            (bank_full_src_id, 215, ship_id, InventoryFlag::Cargo, 200),
            (hangar_overflow_src_id, 215, station_id, InventoryFlag::Hangar, 50),
            (single_round_src_id, 215, ship_id, InventoryFlag::Cargo, 1),
            (bad_proj_src_id, 201, ship_id, InventoryFlag::Cargo, 100),
            (locked_src_id, 215, ship_id, InventoryFlag::Locked, 100),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: loc,
                    flag,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let mut sess = SessionState::new(509);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.ship_id = Some(ship_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);
    let kw = HashMap::new();

    let assert_item_change_pair = |notifs: &[crate::router::PendingMachoNotification],
                                   item_id: i64,
                                   expected_loc: i64,
                                   expected_flag: i64,
                                   expected_qty: i64,
                                   expected_change: &PyRep,
                                   label: &str| {
        let singles: Vec<_> = notifs
            .iter()
            .filter(|n| {
                n.event == "OnItemChange"
                    && n.args
                        .first()
                        .and_then(|r| r.dbrow_get("itemID"))
                        .and_then(PyRep::as_i64)
                        == Some(item_id)
            })
            .collect();
        assert_eq!(
            singles.len(),
            1,
            "{label}: expected exactly 1 OnItemChange for item {item_id}, got {singles:?}"
        );
        let single = singles[0];
        assert_eq!(single.args.len(), 3, "{label}: OnItemChange arg count");
        assert_eq!(single.args[2], PyRep::None, "{label}: OnItemChange arg[2]");
        assert_eq!(
            single.args[0].dbrow_get("locationID"),
            Some(&PyRep::Integer(expected_loc)),
            "{label}: OnItemChange locationID"
        );
        assert_eq!(
            single.args[0].dbrow_get("flagID"),
            Some(&PyRep::Integer(expected_flag)),
            "{label}: OnItemChange flagID"
        );
        assert_eq!(
            single.args[0].dbrow_get("quantity"),
            Some(&PyRep::Integer(expected_qty)),
            "{label}: OnItemChange quantity"
        );
        assert_eq!(
            &single.args[1], expected_change,
            "{label}: OnItemChange change dict mismatch"
        );

        let multis: Vec<_> = notifs
            .iter()
            .filter(|n| {
                n.event == "OnMultipleItemChange"
                    && matches!(
                        n.args.first(),
                        Some(PyRep::List(rows))
                            if rows.iter().any(|r| r.dbrow_get("itemID").and_then(PyRep::as_i64) == Some(item_id))
                    )
            })
            .collect();
        assert_eq!(
            multis.len(),
            1,
            "{label}: expected exactly 1 OnMultipleItemChange for item {item_id}, got {multis:?}"
        );
        assert_eq!(
            multis[0].args.get(1),
            Some(expected_change),
            "{label}: OnMultipleItemChange change dict mismatch"
        );
    };

    let canonical_create_dict = PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))]);

    // 1. Single-module partial split from Cargo (500 -> 400 loaded, 100 remaining):
    //    new split stack emits canonical {3: 0} (never {3: 0, 4: 5}); source stack emits {9: 500}.
    let _ = ctx.drain_notifications_for_char(char_id);
    let res1 = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "LoadAmmo",
            &[
                PyRep::Integer(ship_id),
                PyRep::List(vec![PyRep::Integer(blaster0_id)]),
                PyRep::List(vec![PyRep::Integer(iron_split_src_id)]),
            ],
            &kw,
            None,
        )
        .await
        .expect("LoadAmmo partial split from Cargo");
    assert_eq!(res1.dict_get("totalLoaded"), Some(&PyRep::Integer(400)));
    assert_eq!(ctx.db.get_item(iron_split_src_id).unwrap().quantity, 100);
    let split_iron_id = ctx
        .db
        .with_snapshot(|snap| {
            snap.items
                .values()
                .find(|i| {
                    i.location_id == ship_id
                        && i.flag == InventoryFlag::HiSlot0
                        && i.item_id != blaster0_id
                })
                .map(|i| i.item_id)
        })
        .expect("split Iron Charge S stack created in HiSlot0");
    assert_ne!(split_iron_id, iron_split_src_id);

    let notifs1 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        notifs1.iter().filter(|n| n.event == "OnItemChange").count(),
        2,
        "partial split must emit exactly 2 OnItemChange (source + new split): {notifs1:?}"
    );
    assert_item_change_pair(
        &notifs1,
        split_iron_id,
        ship_id,
        InventoryFlag::HiSlot0 as i64,
        400,
        &canonical_create_dict,
        "single-module split charge creation",
    );
    assert_item_change_pair(
        &notifs1,
        iron_split_src_id,
        ship_id,
        InventoryFlag::Cargo as i64,
        100,
        &PyRep::Dict(vec![(PyRep::Integer(9), PyRep::Integer(500))]),
        "single-module split source stack quantity delta",
    );

    // 2. Swap split load expelling existing fitted charge back to Cargo:
    //    new Antimatter split emits {3: 0}, source emits {9: 500}, expelled Iron emits {4: 27}.
    let res2 = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "LoadAmmo",
            &[
                PyRep::Integer(ship_id),
                PyRep::List(vec![PyRep::Integer(blaster0_id)]),
                PyRep::List(vec![PyRep::Integer(antimatter_swap_src_id)]),
            ],
            &kw,
            None,
        )
        .await
        .expect("LoadAmmo swap split from Cargo");
    assert_eq!(res2.dict_get("totalLoaded"), Some(&PyRep::Integer(400)));
    assert_eq!(ctx.db.get_item(antimatter_swap_src_id).unwrap().quantity, 100);
    assert_eq!(ctx.db.get_item(split_iron_id).unwrap().flag, InventoryFlag::Cargo);
    let split_antimatter_id = ctx
        .db
        .with_snapshot(|snap| {
            snap.items
                .values()
                .find(|i| {
                    i.location_id == ship_id
                        && i.flag == InventoryFlag::HiSlot0
                        && i.item_id != blaster0_id
                })
                .map(|i| i.item_id)
        })
        .expect("replacement Antimatter split stack created in HiSlot0");
    assert_ne!(split_antimatter_id, antimatter_swap_src_id);

    let notifs2 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        notifs2.iter().filter(|n| n.event == "OnItemChange").count(),
        3,
        "swap split must emit exactly 3 OnItemChange (source + expelled + new split): {notifs2:?}"
    );
    assert_item_change_pair(
        &notifs2,
        split_antimatter_id,
        ship_id,
        InventoryFlag::HiSlot0 as i64,
        400,
        &canonical_create_dict,
        "swap split charge creation",
    );
    assert_item_change_pair(
        &notifs2,
        antimatter_swap_src_id,
        ship_id,
        InventoryFlag::Cargo as i64,
        100,
        &PyRep::Dict(vec![(PyRep::Integer(9), PyRep::Integer(500))]),
        "swap split source stack quantity delta",
    );
    assert_item_change_pair(
        &notifs2,
        split_iron_id,
        ship_id,
        InventoryFlag::Cargo as i64,
        400,
        &PyRep::Dict(vec![(PyRep::Integer(4), PyRep::Integer(InventoryFlag::HiSlot0 as i64))]),
        "swap split expelled charge move to Cargo",
    );

    // 3. Full-stack non-split in-place load from Cargo (109 <= 400):
    //    preserves item_id and emits {4: 5} (ixFlag = Cargo).
    let item_count_before_inplace = ctx.db.with_snapshot(|s| s.items.len());
    let res3 = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "LoadAmmo",
            &[
                PyRep::Integer(ship_id),
                PyRep::List(vec![PyRep::Integer(blaster1_id)]),
                PyRep::List(vec![PyRep::Integer(iron_full_cargo_id)]),
            ],
            &kw,
            None,
        )
        .await
        .expect("LoadAmmo full-stack in-place from Cargo");
    assert_eq!(res3.dict_get("totalLoaded"), Some(&PyRep::Integer(109)));
    assert_eq!(ctx.db.with_snapshot(|s| s.items.len()), item_count_before_inplace);
    let notifs3 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        notifs3.iter().filter(|n| n.event == "OnItemChange").count(),
        1,
        "full-stack Cargo in-place load must emit exactly 1 OnItemChange: {notifs3:?}"
    );
    assert_item_change_pair(
        &notifs3,
        iron_full_cargo_id,
        ship_id,
        InventoryFlag::HiSlot1 as i64,
        109,
        &PyRep::Dict(vec![(PyRep::Integer(4), PyRep::Integer(InventoryFlag::Cargo as i64))]),
        "full-stack in-place load from Cargo",
    );

    // 4. Full-stack non-split in-place load from Station Hangar while docked (80 <= 400):
    //    preserves item_id and emits {3: station_id, 4: 4}.
    let res4 = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "LoadAmmo",
            &[
                PyRep::Integer(ship_id),
                PyRep::List(vec![PyRep::Integer(blaster2_id)]),
                PyRep::List(vec![PyRep::Integer(antimatter_hangar_id)]),
            ],
            &kw,
            None,
        )
        .await
        .expect("LoadAmmo full-stack in-place from Station Hangar");
    assert_eq!(res4.dict_get("totalLoaded"), Some(&PyRep::Integer(80)));
    let notifs4 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        notifs4.iter().filter(|n| n.event == "OnItemChange").count(),
        1,
        "full-stack Hangar in-place load must emit exactly 1 OnItemChange: {notifs4:?}"
    );
    assert_item_change_pair(
        &notifs4,
        antimatter_hangar_id,
        ship_id,
        InventoryFlag::HiSlot2 as i64,
        80,
        &PyRep::Dict(vec![
            (PyRep::Integer(3), PyRep::Integer(station_id)),
            (PyRep::Integer(4), PyRep::Integer(InventoryFlag::Hangar as i64)),
        ]),
        "full-stack in-place load from Station Hangar",
    );

    // 5. Multi-module weapon-bank split consuming entire 200-round source stack (100 + 100):
    //    each created stack emits canonical {3: 0}; consumed source emits locJunkyard (6) tombstone.
    let res5 = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "LoadAmmo",
            &[
                PyRep::Integer(ship_id),
                PyRep::List(vec![PyRep::Integer(blaster3_id)]),
                PyRep::List(vec![PyRep::Integer(bank_full_src_id)]),
            ],
            &kw,
            None,
        )
        .await
        .expect("LoadAmmo weapon bank full-source split");
    assert_eq!(res5.dict_get("totalLoaded"), Some(&PyRep::Integer(200)));
    assert!(ctx.db.get_item(bank_full_src_id).is_none());
    let (bank_charge_slot3, bank_charge_slot4) = ctx.db.with_snapshot(|snap| {
        let c3 = snap
            .items
            .values()
            .find(|i| i.location_id == ship_id && i.flag == InventoryFlag::HiSlot3 && i.item_id != blaster3_id)
            .map(|i| i.item_id)
            .expect("bank split charge in HiSlot3");
        let c4 = snap
            .items
            .values()
            .find(|i| i.location_id == ship_id && i.flag == InventoryFlag::HiSlot4 && i.item_id != blaster4_id)
            .map(|i| i.item_id)
            .expect("bank split charge in HiSlot4");
        (c3, c4)
    });
    assert_ne!(bank_charge_slot3, bank_charge_slot4);
    assert_ne!(bank_charge_slot3, bank_full_src_id);
    assert_ne!(bank_charge_slot4, bank_full_src_id);

    let notifs5 = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        notifs5.iter().filter(|n| n.event == "OnItemChange").count(),
        3,
        "2-module bank full-source split must emit exactly 3 OnItemChange (tombstone + 2 splits): {notifs5:?}"
    );
    assert_item_change_pair(
        &notifs5,
        bank_charge_slot3,
        ship_id,
        InventoryFlag::HiSlot3 as i64,
        100,
        &canonical_create_dict,
        "weapon-bank split charge HiSlot3",
    );
    assert_item_change_pair(
        &notifs5,
        bank_charge_slot4,
        ship_id,
        InventoryFlag::HiSlot4 as i64,
        100,
        &canonical_create_dict,
        "weapon-bank split charge HiSlot4",
    );
    assert_item_change_pair(
        &notifs5,
        bank_full_src_id,
        6,
        InventoryFlag::None as i64,
        0,
        &PyRep::Dict(vec![
            (PyRep::Integer(3), PyRep::Integer(ship_id)),
            (PyRep::Integer(4), PyRep::Integer(InventoryFlag::Cargo as i64)),
            (PyRep::Integer(9), PyRep::Integer(200)),
        ]),
        "weapon-bank consumed source tombstone",
    );

    // 6. Negative / failure paths: zero OnItemChange/OnMultipleItemChange and zero DB mutations.
    ctx.db.with_mut_snapshot(|snap| {
        // Fill cargo to 399.5 m3 (existing Cargo holds ~1.75 m3 + 398 filler = 399.75 m3;
        // swapping out 400 x 0.0025 = 1.0 m3 from HiSlot0 using Hangar source needs 400.75 > 400.0 m3).
        snap.items.insert(
            filler_id,
            InventoryItemRecord {
                item_id: filler_id,
                type_id: 9901,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 398,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let item_count_before_neg = ctx.db.with_snapshot(|s| s.items.len());

    let negative_cases = [
        (
            "NotEnoughCargoSpace",
            ship_id,
            blaster0_id,
            hangar_overflow_src_id,
        ),
        (
            "InsufficientQuantity",
            ship_id,
            blaster3_id,
            single_round_src_id,
        ),
        ("IncompatibleAmmo", ship_id, blaster0_id, bad_proj_src_id),
        ("AmmoNotReachable", ship_id, blaster0_id, locked_src_id),
        ("ShipOwnershipViolation", 999_999, blaster0_id, hangar_overflow_src_id),
    ];
    for (expected_code, target_ship, target_mod, charge_id) in negative_cases {
        let err = ctx
            .dispatch_rpc(
                &mut sess,
                "dogmaIM",
                None,
                "LoadAmmo",
                &[
                    PyRep::Integer(target_ship),
                    PyRep::List(vec![PyRep::Integer(target_mod)]),
                    PyRep::List(vec![PyRep::Integer(charge_id)]),
                ],
                &kw,
                None,
            )
            .await
            .expect_err(&format!("expected {expected_code} failure"));
        assert_eq!(err.code, expected_code, "negative LoadAmmo error code");
        let neg_notifs = ctx.drain_notifications_for_char(char_id);
        assert!(
            neg_notifs
                .iter()
                .all(|n| n.event != "OnItemChange" && n.event != "OnMultipleItemChange"),
            "{expected_code} must emit 0 item change notifications, got {neg_notifs:?}"
        );
        assert_eq!(
            ctx.db.with_snapshot(|s| s.items.len()),
            item_count_before_neg,
            "{expected_code} must not create or delete items"
        );
    }
    assert_eq!(ctx.db.get_item(hangar_overflow_src_id).unwrap().quantity, 50);
    assert_eq!(ctx.db.get_item(single_round_src_id).unwrap().quantity, 1);
    assert_eq!(ctx.db.get_item(split_antimatter_id).unwrap().flag, InventoryFlag::HiSlot0);
}

#[cfg(test)]
#[path = "notify_emitters_seasons_tactical_extra_unit_tests.rs"]
mod notify_emitters_seasons_tactical_extra_unit_tests;
