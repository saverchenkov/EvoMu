//! Unit tests for `pvp_filament_mgr` (Proving Grounds store, leaderboards, combat results, queue & event RPCs).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "pvp_filament_mgr_extra_unit_tests.rs"]
mod extra_unit_tests;

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn shared_sde() -> Arc<SdeRegistry> {
    Arc::clone(SHARED_SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn test_ctx() -> ServerContext {
    ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(eve_db::WorldRepository::with_demo_seed()),
    )
    .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
}

#[test]
fn date_parsing_sde_events_leaderboard_and_store_roundtrip() {
    let ts_start = parse_ymd_utc_seconds("2025-06-15", false).unwrap();
    let ts_end = parse_ymd_utc_seconds("2025-06-15", true).unwrap();
    assert_eq!(ts_end - ts_start, 86_399);
    assert!(parse_ymd_utc_seconds("2025-13-01", false).is_none());
    assert!(parse_ymd_utc_seconds("invalid", false).is_none());

    let ctx = test_ctx();
    let mut store = PvpFilamentStore::default();
    ensure_events_from_sde(&ctx.sde, &mut store);
    assert!(store.seeded_default_events);

    if let Some(ev) = store.events.first() {
        assert_eq!(
            lookup_sde_event_ids(&ctx.sde, ev.event_id),
            Some((ev.match_type_id, ev.schedule_id))
        );
    }
    assert!(lookup_sde_event_ids(&ctx.sde, -999_999).is_none());

    let spec = get_pvp_filament_match_spec(&ctx.sde, 56_088);
    assert!(spec.fleet_size >= 1);
    assert!(spec.number_of_fleets >= 2);

    // Populate leaderboard stats and verify sorting (score desc, wins desc, kills desc, dmg desc, char_id asc)
    store.stats.insert(101, (3, 1, 300, 3, 12_000.0));
    store.stats.insert(102, (5, 0, 500, 5, 25_000.0));
    store.stats.insert(103, (0, 0, 0, 0, 0.0)); // Excluded zero-activity entry

    let lb = build_leaderboard_rows(&store);
    assert_eq!(lb.len(), 2);
    assert_eq!(lb[0].dict_get("characterID").and_then(|v| v.as_i64()), Some(102));
    assert_eq!(lb[0].dict_get("rank").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(lb[1].dict_get("characterID").and_then(|v| v.as_i64()), Some(101));
    assert_eq!(lb[1].dict_get("rank").and_then(|v| v.as_i64()), Some(2));

    let dict_lb = build_leaderboard_rows_dict_for_event(&store, 171);
    assert_eq!(dict_lb.len(), 2);
    assert_eq!(
        dict_lb[0].dict_get("character_id").and_then(|v| v.as_i64()),
        Some(102)
    );

    let char_stat = build_character_statistics(&store, 102);
    assert_eq!(char_stat.dict_get("rank").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(char_stat.dict_get("wins").and_then(|v| v.as_i64()), Some(5));

    let char_dict = build_character_statistics_dict_for_event(&store, 171, 101);
    assert_eq!(char_dict.dict_get("rank").and_then(|v| v.as_i64()), Some(2));

    // Persist and reload store
    ctx.db.with_mut_snapshot(|snap| {
        save_pvp_store(snap, &store);
    });
    let reloaded = ctx.db.with_snapshot(load_pvp_store);
    assert_eq!(reloaded.stats.len(), 3);
}

#[test]
fn combat_result_and_arena_match_attribution() {
    let ctx = test_ctx();
    let winner = 950_001_i64;
    let loser = 950_002_i64;
    let arena_sys = 30000142_u32;

    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_pvp_store(snap);
        st.active_matches.insert(
            77,
            PvpArenaMatchInstance {
                match_id: 77,
                event_id: 171,
                arena_solar_system_id: arena_sys,
                team_a: vec![winner],
                team_b: vec![loser],
                origin_systems: HashMap::new(),
                started_unix: ctx.now_unix(),
                active: true,
                winner_char_id: None,
                exited_pilots: HashSet::new(),
                end_gate_id: 88_001,
            },
        );
        save_pvp_store(snap, &st);
    });

    record_proving_grounds_combat_result(&ctx, winner, loser, 8_500.0)
        .expect("record combat result");

    let store = ctx.db.with_snapshot(load_pvp_store);
    let w_stats = build_character_statistics(&store, winner);
    let l_stats = build_character_statistics(&store, loser);
    assert_eq!(w_stats.dict_get("wins").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(l_stats.dict_get("losses").and_then(|v| v.as_i64()), Some(1));

    // Seed an active arena match and verify record_proving_grounds_combat_result_if_queued
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_pvp_store(snap);
        if let Some(m) = st.active_matches.get_mut(&77) {
            m.active = true;
            m.winner_char_id = None;
        }
        save_pvp_store(snap, &st);
    });

    // Self-hit or different system ignored
    record_proving_grounds_combat_result_if_queued(&ctx, winner, winner, arena_sys, 500.0);
    record_proving_grounds_combat_result_if_queued(&ctx, winner, loser, 30002187, 500.0);

    // Valid arena kill increments winner wins again
    record_proving_grounds_combat_result_if_queued(&ctx, winner, loser, arena_sys, 1_500.0);
    let store2 = ctx.db.with_snapshot(load_pvp_store);
    let w2 = build_character_statistics(&store2, winner);
    assert_eq!(w2.dict_get("wins").and_then(|v| v.as_i64()), Some(2));
}

#[test]
fn pvp_filament_rpc_events_stats_and_queue_leave() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ctx = test_ctx();
    let cid = 950_010_i64;
    let ship_id = 88_950_010_i64;
    let fil_id = 88_950_011_i64;
    let now = ctx.now_unix() as i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().unwrap().clone();
        ch.character_id = cid;
        ch.solar_system_id = 30000142;
        ch.station_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(cid, ch);

        let mut st = load_pvp_store(snap);
        st.seeded_default_events = true;
        st.events = vec![
            PvpEventSchedule {
                event_id: 201,
                schedule_id: 1,
                event_name: "Active Frigate Proving Grounds".into(),
                description: "1v1 T1 Frigate".into(),
                match_type_id: 10,
                start_unix: now - 3_600,
                end_unix: now + 3_600,
                type_ids: vec![56_088],
            },
            PvpEventSchedule {
                event_id: 202,
                schedule_id: 2,
                event_name: "Future Destroyer Event".into(),
                description: "2v2 Destroyer".into(),
                match_type_id: 11,
                start_unix: now + 86_400,
                end_unix: now + 172_800,
                type_ids: vec![56_089],
            },
        ];
        st.stats.insert(cid, (4, 1, 400, 4, 15_000.0));
        st.queue.insert(
            cid,
            PvpQueueCharacterEntry {
                item_id: fil_id,
                type_id: 56_088,
                location_id: ship_id,
                flag: InventoryFlag::Cargo as u16,
                solar_system_id: 30000142,
                joined_unix: now as u64,
            },
        );
        save_pvp_store(snap, &st);
    });

    let mut sess = SessionState::default();
    sess.user_id = Some(1);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(30000142);
    let kw = HashMap::new();

    let all_ev = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetAllEvents", &[], &kw))
        .unwrap()
        .expect("GetAllEvents");
    assert!(matches!(all_ev, PyRep::Dict(ref d) if d.len() == 2));

    let act_ev = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetActiveEvents", &[], &kw))
        .unwrap()
        .expect("GetActiveEvents");
    assert!(matches!(act_ev, PyRep::Dict(ref d) if d.len() == 1));

    let recent_ev = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetMostRecentEvent", &[], &kw))
        .unwrap()
        .expect("GetMostRecentEvent");
    assert_eq!(recent_ev.dict_get("eventID").and_then(|v| v.as_i64()), Some(201));

    let next_dt = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetNextEventDate", &[], &kw))
        .unwrap()
        .expect("GetNextEventDate");
    assert!(next_dt.as_i64().is_some());

    let lb = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetLeaderboard",
            &[PyRep::Integer(201)],
            &kw,
        ))
        .unwrap()
        .expect("GetLeaderboard");
    assert!(matches!(lb, PyRep::List(ref rows) if !rows.is_empty()));

    let char_st = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetCharacterStatistics",
            &[PyRep::Integer(201), PyRep::Integer(cid)],
            &kw,
        ))
        .unwrap()
        .expect("GetCharacterStatistics");
    assert_eq!(char_st.dict_get("wins").and_then(|v| v.as_i64()), Some(4));

    // Wrong filament item ID on LeavePVPQueue returns FilamentNotFound
    let wrong_id = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "LeavePVPQueue",
            &[PyRep::Integer(999_999)],
            &kw,
        ))
        .unwrap()
        .unwrap_err();
    assert_eq!(wrong_id.code, "FilamentNotFound");

    // Valid LeavePVPQueue removes queue entry and refunds filament item
    rt.block_on(handle(
        &ctx,
        &mut sess,
        "pvpFilamentMgr",
        "LeavePVPQueue",
        &[PyRep::Integer(fil_id)],
        &kw,
    ))
    .unwrap()
    .expect("LeavePVPQueue");
    ctx.db.with_snapshot(|snap| {
        let st = load_pvp_store(snap);
        assert!(!st.queue.contains_key(&cid));
        assert!(snap
            .items
            .values()
            .any(|it| it.owner_id == cid && it.type_id == 56_088 && it.quantity >= 1));
    });

    // Docked JoinPVPQueue rejected with MustBeInSpace
    sess.station_id = Some(60003760);
    let docked_err = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "JoinPVPQueue",
            &[PyRep::Integer(fil_id)],
            &kw,
        ))
        .unwrap()
        .unwrap_err();
    assert_eq!(docked_err.code, "MustBeInSpace");

    // Undocked without item fails ItemNotFound
    sess.station_id = None;
    sess.ship_id = Some(ship_id);
    rt.block_on(async {
        let _ = ctx.systems.get_or_spawn(30000142);
    });
    let missing_item_err = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "JoinPVPQueue",
            &[PyRep::Integer(777_888)],
            &kw,
        ))
        .unwrap()
        .unwrap_err();
    assert_eq!(missing_item_err.code, "ItemNotFound");

    // Unknown service / unknown method returns None
    assert!(rt
        .block_on(handle(&ctx, &mut sess, "", "", &[], &kw))
        .is_none());
    assert!(rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "", &[], &kw))
        .is_none());
}

#[test]
fn combat_result_ranking_and_store_roundtrip_persistence() {
    let ctx = test_ctx();
    let cid1 = 910_011_i64;
    let cid2 = 910_012_i64;
    let mut store = PvpFilamentStore::default();
    ensure_events_from_sde(&ctx.sde, &mut store);
    let event_id = store.events.first().map(|e| e.event_id).unwrap_or(1);

    ctx.db.with_mut_snapshot(|snap| {
        let mut c1 = snap.characters.values().next().unwrap().clone();
        c1.character_id = cid1;
        c1.name = "ProvingAce".into();
        let mut c2 = c1.clone();
        c2.character_id = cid2;
        c2.name = "ProvingContender".into();
        snap.characters.insert(cid1, c1);
        snap.characters.insert(cid2, c2);
        store.active_matches.insert(
            99,
            PvpArenaMatchInstance {
                match_id: 99,
                event_id,
                arena_solar_system_id: 30000142,
                team_a: vec![cid1],
                team_b: vec![cid2],
                origin_systems: HashMap::new(),
                started_unix: ctx.now_unix(),
                active: true,
                winner_char_id: None,
                exited_pilots: HashSet::new(),
                end_gate_id: 88_002,
            },
        );
        save_pvp_store(snap, &store);
    });

    // Record combat results across two pilots and verify ranking order
    record_proving_grounds_combat_result(&ctx, cid1, cid2, 12_000.0).expect("match 1");
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_pvp_store(snap);
        if let Some(m) = st.active_matches.get_mut(&99) {
            m.active = true;
            m.winner_char_id = None;
        }
        save_pvp_store(snap, &st);
    });
    record_proving_grounds_combat_result(&ctx, cid1, cid2, 8_000.0).expect("match 2");

    let reloaded = ctx.db.with_snapshot(load_pvp_store);
    let lb_rows = build_leaderboard_rows(&reloaded);
    assert!(lb_rows.len() >= 2);
    assert_eq!(lb_rows[0].dict_get("characterID").and_then(|v| v.as_i64()), Some(cid1));
    assert_eq!(lb_rows[0].dict_get("wins").and_then(|v| v.as_i64()), Some(2));
    assert_eq!(lb_rows[1].dict_get("characterID").and_then(|v| v.as_i64()), Some(cid2));
    assert_eq!(lb_rows[1].dict_get("losses").and_then(|v| v.as_i64()), Some(2));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut sess = SessionState::default();
    sess.user_id = Some(11);
    sess.character_id = Some(cid1);
    sess.solar_system_id = Some(30000142);
    let kw = HashMap::new();

    let all_ev = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetAllEvents", &[], &kw))
        .unwrap()
        .expect("GetAllEvents");
    assert!(matches!(all_ev, PyRep::Dict(_)));

    let lb_rpc = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetLeaderboard",
            &[PyRep::Integer(event_id)],
            &kw,
        ))
        .unwrap()
        .expect("GetLeaderboard");
    assert!(matches!(lb_rpc, PyRep::List(_)));
}

#[test]
fn event_schedule_reads_do_not_mutate_db() {
    let ctx = test_ctx();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut sess = SessionState::default();
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    sess.solar_system_id = Some(30_000_142);
    let kw = HashMap::new();

    let epoch_before = ctx.db.state_epoch();
    let commits_before = ctx.db.tx_commit_count();
    for meth in [
        "GetAllEvents",
        "GetActiveEvents",
        "GetMostRecentEvent",
        "GetNextEventDate",
    ] {
        let res = rt
            .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", meth, &[], &kw))
            .unwrap();
        assert!(res.is_ok(), "{meth} must succeed read-only");
    }
    assert_eq!(ctx.db.state_epoch(), epoch_before);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);
}

#[test]
fn pvp_filament_reads_and_leave_queue_guards_preserve_values_without_mutating_empty_db() {
    let db = Arc::new(eve_db::WorldRepository::new_empty());
    let sde = shared_sde();
    let ctx = ServerContext::with_sde_and_repository(sde, db);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let kw = HashMap::new();

    // Unauthenticated callers fail closed with zero DB mutation across all getters and LeavePVPQueue.
    let mut unauth = SessionState::default();
    let epoch0 = ctx.db.state_epoch();
    let commits0 = ctx.db.tx_commit_count();
    for meth in [
        "GetAllEvents",
        "GetActiveEvents",
        "GetMostRecentEvent",
        "GetNextEventDate",
        "GetLeaderboard",
        "GetCharacterStatistics",
        "LeavePVPQueue",
    ] {
        let err = rt
            .block_on(handle(&ctx, &mut unauth, "pvpFilamentMgr", meth, &[], &kw))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, "Unauthorized", "{meth}");
    }
    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);

    let cid = 90_099_777_i64;
    let mut sess = SessionState::default();
    sess.user_id = Some(99);
    sess.character_id = Some(cid);
    sess.solar_system_id = Some(30_000_142);

    // LeavePVPQueue when not queued must fail before opening any mutating transaction.
    let not_queued_err = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "LeavePVPQueue",
            &[],
            &kw,
        ))
        .unwrap()
        .unwrap_err();
    assert_eq!(not_queued_err.code, "NotInPvpQueue");
    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);

    // All read getters succeed on unseeded DB without flipping seeded_default_events or committing.
    let unseeded_all = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetAllEvents", &[], &kw))
        .unwrap()
        .expect("GetAllEvents");
    assert!(matches!(unseeded_all, PyRep::Dict(ref d) if !d.is_empty()));
    let unseeded_active = rt
        .block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetActiveEvents", &[], &kw))
        .unwrap()
        .expect("GetActiveEvents");
    let unseeded_recent = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetMostRecentEvent",
            &[],
            &kw,
        ))
        .unwrap()
        .expect("GetMostRecentEvent");
    let unseeded_next = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetNextEventDate",
            &[],
            &kw,
        ))
        .unwrap()
        .expect("GetNextEventDate");
    let unseeded_lb = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetLeaderboard",
            &[PyRep::Integer(171)],
            &kw,
        ))
        .unwrap()
        .expect("GetLeaderboard");
    let unseeded_stats = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetCharacterStatistics",
            &[PyRep::Integer(171), PyRep::Integer(cid)],
            &kw,
        ))
        .unwrap()
        .expect("GetCharacterStatistics");

    assert_eq!(ctx.db.state_epoch(), epoch0);
    assert_eq!(ctx.db.tx_commit_count(), commits0);
    assert!(ctx
        .db
        .with_snapshot(|s| !load_pvp_store(s).seeded_default_events));

    // Seed events explicitly + enqueue a pilot; verify read values match and wrong filament ID fails closed.
    let fil_id = 777_001_i64;
    let ship_id = 777_002_i64;
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let mut store = load_pvp_store(snap);
        ensure_events_from_sde(&ctx.sde, &mut store);
        store.queue.insert(
            cid,
            PvpQueueCharacterEntry {
                item_id: fil_id,
                type_id: 56_088,
                location_id: ship_id,
                flag: InventoryFlag::Cargo as u16,
                solar_system_id: 30_000_142,
                joined_unix: now,
            },
        );
        save_pvp_store(snap, &store);
    });
    let epoch1 = ctx.db.state_epoch();
    let commits1 = ctx.db.tx_commit_count();

    assert_eq!(
        rt.block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetAllEvents", &[], &kw))
            .unwrap()
            .unwrap(),
        unseeded_all
    );
    assert_eq!(
        rt.block_on(handle(&ctx, &mut sess, "pvpFilamentMgr", "GetActiveEvents", &[], &kw))
            .unwrap()
            .unwrap(),
        unseeded_active
    );
    assert_eq!(
        rt.block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetMostRecentEvent",
            &[],
            &kw,
        ))
        .unwrap()
        .unwrap(),
        unseeded_recent
    );
    assert_eq!(
        rt.block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetNextEventDate",
            &[],
            &kw,
        ))
        .unwrap()
        .unwrap(),
        unseeded_next
    );
    assert_eq!(
        rt.block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetLeaderboard",
            &[PyRep::Integer(171)],
            &kw,
        ))
        .unwrap()
        .unwrap(),
        unseeded_lb
    );
    assert_eq!(
        rt.block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "GetCharacterStatistics",
            &[PyRep::Integer(171), PyRep::Integer(cid)],
            &kw,
        ))
        .unwrap()
        .unwrap(),
        unseeded_stats
    );

    let wrong_fil_err = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "LeavePVPQueue",
            &[PyRep::Integer(999_999)],
            &kw,
        ))
        .unwrap()
        .unwrap_err();
    assert_eq!(wrong_fil_err.code, "FilamentNotFound");
    assert_eq!(ctx.db.state_epoch(), epoch1);
    assert_eq!(ctx.db.tx_commit_count(), commits1);
    assert!(ctx
        .db
        .with_snapshot(|s| load_pvp_store(s).queue.get(&cid).map(|e| e.item_id))
        == Some(fil_id));

    let leave_ok = rt
        .block_on(handle(
            &ctx,
            &mut sess,
            "pvpFilamentMgr",
            "LeavePVPQueue",
            &[PyRep::Integer(fil_id)],
            &kw,
        ))
        .unwrap()
        .expect("matching LeavePVPQueue succeeds");
    assert_eq!(leave_ok, PyRep::None);
    assert!(ctx
        .db
        .with_snapshot(|s| !load_pvp_store(s).queue.contains_key(&cid)));
}

#[test]
fn empty_sde_pvp_event_and_match_spec_reads_do_not_poison_canonical_cache() {
    let empty_sde = Arc::new(SdeRegistry::default());
    let empty_db = Arc::new(eve_db::WorldRepository::new_empty());
    let empty_ctx = ServerContext::with_sde_and_repository(Arc::clone(&empty_sde), empty_db);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let kw = HashMap::new();

    let mut sess = SessionState::default();
    sess.user_id = Some(101);
    sess.character_id = Some(90_099_778);
    sess.solar_system_id = Some(30_000_142);

    let e0 = empty_ctx.db.state_epoch();
    let c0 = empty_ctx.db.tx_commit_count();
    assert!(load_sde_pvp_events(&empty_sde).is_empty());
    assert!(load_sde_pvp_match_specs(&empty_sde).is_none());
    let empty_spec = get_pvp_filament_match_spec(&empty_sde, 56_088);
    assert_eq!(empty_spec.fleet_size, 1);
    let empty_all = rt
        .block_on(handle(&empty_ctx, &mut sess, "pvpFilamentMgr", "GetAllEvents", &[], &kw))
        .unwrap()
        .expect("GetAllEvents with empty SDE succeeds");
    assert!(matches!(empty_all, PyRep::Dict(ref d) if d.is_empty()));
    assert_eq!(empty_ctx.db.state_epoch(), e0);
    assert_eq!(empty_ctx.db.tx_commit_count(), c0);

    // Subsequent canonical SDE reads must load full Proving Grounds tables cleanly.
    let full_sde = shared_sde();
    let full_events = load_sde_pvp_events(&full_sde);
    assert!(
        !full_events.is_empty(),
        "empty SDE reads must not poison SDE_PVP_EVENTS"
    );
    let full_specs = load_sde_pvp_match_specs(&full_sde)
        .expect("empty SDE reads must not poison SDE_PVP_MATCH_SPECS");
    assert!(!full_specs.is_empty());

    let full_ctx = ServerContext::with_sde_and_repository(
        Arc::clone(&full_sde),
        Arc::new(eve_db::WorldRepository::new_empty()),
    );
    let full_all = rt
        .block_on(handle(&full_ctx, &mut sess, "pvpFilamentMgr", "GetAllEvents", &[], &kw))
        .unwrap()
        .expect("GetAllEvents with canonical SDE succeeds");
    assert!(matches!(full_all, PyRep::Dict(ref d) if !d.is_empty()));

    // Populating canonical cache must also leave empty-SDE lookups non-populated.
    assert!(load_sde_pvp_events(&empty_sde).is_empty());
    assert!(load_sde_pvp_match_specs(&empty_sde).is_none());
}

#[test]
fn two_distinct_sde_registries_isolate_pvp_events_and_match_specs() {
    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let build_dates = |event_id: u64, match_type_id: u32, start_date: &str, end_date: &str| {
        let mut buf = vec![0u8; 64];
        buf[40..48].copy_from_slice(&1u64.to_le_bytes());
        buf[48..56].copy_from_slice(&1u64.to_le_bytes());
        buf.extend_from_slice(&1u64.to_le_bytes());
        let rec_pos = buf.len();
        buf[56..64].copy_from_slice(&((rec_pos - 32) as u64).to_le_bytes());
        buf.extend_from_slice(&[0u8; 40]);
        buf[rec_pos..rec_pos + 8].copy_from_slice(&event_id.to_le_bytes());
        let push_str = |b: &mut Vec<u8>, ptr_off: usize, s: &str| {
            b.extend_from_slice(&(s.len() as u64).to_le_bytes());
            let abs = b.len();
            b.extend_from_slice(s.as_bytes());
            let rel = (abs - 32) as u64;
            b[ptr_off..ptr_off + 8].copy_from_slice(&rel.to_le_bytes());
        };
        push_str(&mut buf, rec_pos + 8, end_date);
        push_str(&mut buf, rec_pos + 16, "ccp");
        push_str(&mut buf, rec_pos + 24, start_date);
        buf[rec_pos + 32..rec_pos + 36].copy_from_slice(&match_type_id.to_le_bytes());
        buf[rec_pos + 36] = 0;
        buf
    };

    let build_match_types =
        |match_type_id: u64, filament_type_id: u32, fleet_size: u32, num_fleets: u32| {
            let mut buf = vec![0u8; 64];
            buf[40..48].copy_from_slice(&1u64.to_le_bytes());
            buf[48..56].copy_from_slice(&1u64.to_le_bytes());
            buf.extend_from_slice(&1u64.to_le_bytes());
            let rec_pos = buf.len();
            buf[56..64].copy_from_slice(&((rec_pos - 32) as u64).to_le_bytes());
            buf.extend_from_slice(&[0u8; 96]);
            buf[rec_pos..rec_pos + 8].copy_from_slice(&match_type_id.to_le_bytes());
            buf[rec_pos + 32..rec_pos + 36].copy_from_slice(&filament_type_id.to_le_bytes());
            buf[rec_pos + 36..rec_pos + 40].copy_from_slice(&fleet_size.to_le_bytes());
            buf[rec_pos + 56..rec_pos + 60].copy_from_slice(&5u32.to_le_bytes());
            buf[rec_pos + 60..rec_pos + 64].copy_from_slice(&num_fleets.to_le_bytes());
            buf
        };

    let dir = TempDir(std::env::temp_dir().join(format!(
        "evomu_pvp_sde_isolation_{}",
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&dir.0);
    std::fs::create_dir_all(&dir.0).expect("create temp dir");

    let make_custom_sde = |tag: &str,
                           event_id: u64,
                           match_type_id: u32,
                           filament_type_id: u32,
                           filament_name: &str,
                           fleet_size: u32,
                           num_fleets: u32| {
        let dates_path = dir.0.join(format!("dates_{tag}.bin"));
        let mt_path = dir.0.join(format!("mt_{tag}.bin"));
        let dates_bytes = build_dates(event_id, match_type_id, "2026-01-01", "2026-01-08");
        let mt_bytes =
            build_match_types(u64::from(match_type_id), filament_type_id, fleet_size, num_fleets);
        std::fs::write(&dates_path, &dates_bytes).expect("write dates");
        std::fs::write(&mt_path, &mt_bytes).expect("write match types");

        let mut sde = SdeRegistry::default();
        for (res_path, path, bytes) in [
            (PVP_EVENT_DATES_RES, &dates_path, &dates_bytes),
            (PVP_MATCH_TYPES_RES, &mt_path, &mt_bytes),
        ] {
            sde.resources.insert(
                res_path.to_string(),
                eve_sde::SdeResourceInfo {
                    res_path: res_path.to_string(),
                    cdn_relative_path: path.display().to_string(),
                    md5: String::new(),
                    byte_size: bytes.len() as u64,
                    format: "cfsd".to_string(),
                    record_count: 1,
                    spot: String::new(),
                },
            );
        }
        sde.types.insert(
            filament_type_id,
            eve_sde::InvType {
                type_id: filament_type_id,
                group_id: 1978,
                category_id: 2,
                name: filament_name.to_string(),
                mass: 1.0,
                volume: 1.0,
                capacity: 0.0,
                radius: 1.0,
                base_price: 0.0,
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
                description: format!("Desc {tag}"),
                effect_ids: Vec::new(),
                default_attributes: HashMap::new(),
            },
        );
        sde
    };

    let empty_sde = SdeRegistry::default();
    let sde_a = make_custom_sde("alpha", 88_001, 9001, 77_001, "Alpha Filament", 2, 2);
    let sde_b = make_custom_sde("beta", 88_002, 9002, 77_002, "Beta Filament", 3, 4);

    assert!(load_sde_pvp_events(&empty_sde).is_empty());
    assert!(load_sde_pvp_match_specs(&empty_sde).is_none());

    let events_a = load_sde_pvp_events(&sde_a);
    assert_eq!(events_a.len(), 1);
    assert_eq!(events_a[0].event_id, 88_001);
    assert_eq!(events_a[0].event_name, "Alpha Filament");
    let specs_a = load_sde_pvp_match_specs(&sde_a).expect("sde_a match specs");
    assert_eq!(specs_a.get(&77_001).map(|s| (s.fleet_size, s.number_of_fleets)), Some((2, 2)));
    assert!(!specs_a.contains_key(&77_002));

    let events_b = load_sde_pvp_events(&sde_b);
    assert_eq!(events_b.len(), 1);
    assert_eq!(events_b[0].event_id, 88_002);
    assert_eq!(events_b[0].event_name, "Beta Filament");
    let specs_b = load_sde_pvp_match_specs(&sde_b).expect("sde_b match specs");
    assert_eq!(specs_b.get(&77_002).map(|s| (s.fleet_size, s.number_of_fleets)), Some((3, 4)));
    assert!(!specs_b.contains_key(&77_001));

    // Re-checking empty_sde and sde_a confirms neither is overwritten by sde_b.
    assert!(load_sde_pvp_events(&empty_sde).is_empty());
    assert_eq!(load_sde_pvp_events(&sde_a)[0].event_id, 88_001);
}

#[test]
fn seed_pvp_filament_events_if_needed_is_deterministic_and_idempotent() {
    let ctx = test_ctx();
    let mut store_a = PvpFilamentStore::default();
    let mut store_b = PvpFilamentStore::default();
    ensure_events_from_sde(&ctx.sde, &mut store_a);
    ensure_events_from_sde(&ctx.sde, &mut store_b);
    assert_eq!(store_a.events, store_b.events);
    assert!(store_a.events.windows(2).all(|w| w[0].event_id < w[1].event_id));

    let ep0 = ctx.db.state_epoch();
    let tx0 = ctx.db.tx_commit_count();
    seed_pvp_filament_events_if_needed(&ctx);
    assert!(ctx.db.with_snapshot(|s| s.pvp_filament_state.seeded_default_events));
    assert!(ctx.db.state_epoch() > ep0);
    assert!(ctx.db.tx_commit_count() > tx0);

    let ep1 = ctx.db.state_epoch();
    let tx1 = ctx.db.tx_commit_count();
    seed_pvp_filament_events_if_needed(&ctx);
    assert_eq!(ctx.db.state_epoch(), ep1);
    assert_eq!(ctx.db.tx_commit_count(), tx1);
}
