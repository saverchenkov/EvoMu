//! Deep branch-coverage and mutation-killing unit tests for `router::cache_notifications`:
//! IEEE CRC32 bit-level invariants, `cache_object_key` variants, `CachedObjectRecord` wire
//! encodings (`shared`/`compressed`/`sessionInfo` branches), monotonic filetime advancement across
//! updates and invalidations, `get_or_populate_cached_object` alias/sorting/field branches,
//! notification target scoping (including Upwell `structure_id` docking), queue cap eviction,
//! login deduplication, local chat & Quasar subscriber synchronization, and module/combat emitters.

#![forbid(unsafe_code)]

use super::cache_notifications::*;
use super::ServerContext;
use crate::quasar_gateway::GatewaySubscriber;
use eve_db::{
    AccountRecord, FleetRecord, InventoryFlag, InventoryItemRecord, ServerClock,
    SystemDynamicState, VirtualServerClock, WorldRepository,
};
use eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;
use eve_machonet::{MachoAddress, MachoPacket, MachoPacketType};
use eve_proto::{marshal, PyRep};
use eve_sde::{MarketGroupInfo, SdeRegistry};
use std::collections::VecDeque;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(Arc::clone(sde), Arc::new(WorldRepository::with_demo_seed()))
            .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn as_tuple(rep: &PyRep) -> &[PyRep] {
    let PyRep::Tuple(items) = rep else { panic!("expected Tuple, got {rep:?}") };
    items
}

fn as_list(rep: &PyRep) -> &[PyRep] {
    let PyRep::List(items) = rep else { panic!("expected List, got {rep:?}") };
    items
}

fn as_dict(rep: &PyRep) -> &[(PyRep, PyRep)] {
    let PyRep::Dict(items) = rep else { panic!("expected Dict, got {rep:?}") };
    items
}

fn extract_rowset_rows(rep: &PyRep) -> Option<Vec<Vec<PyRep>>> {
    let PyRep::Rowset { rows, .. } = rep else { return None };
    Some(rows.clone())
}

#[test]
fn crc32_cache_keys_and_cached_record_wire_encodings() {
    assert_eq!(crc32_ieee(b""), 0);
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926_u32 as i32);
    assert_eq!(crc32_ieee(b"\x00"), 0xD202_EF8D_u32 as i32);
    assert_eq!(crc32_ieee(b"\x01"), 0xA505_DF1B_u32 as i32);
    assert_eq!(crc32_ieee(b"\xff"), 0xFF00_0000_u32 as i32);

    assert_eq!(cache_object_key(&PyRep::String("s.key".into())), "s.key");
    assert_eq!(cache_object_key(&PyRep::Token("tok.key".into())), "tok.key");
    assert_eq!(cache_object_key(&PyRep::Tuple(Vec::new())), "()");
    assert_eq!(cache_object_key(&PyRep::Integer(0)), "0");
    assert_eq!(cache_object_key(&PyRep::Integer(-42)), "-42");
    assert_eq!(
        cache_object_key(&PyRep::Tuple(vec![
            PyRep::Token("Method Call".into()),
            PyRep::Integer(-7),
            PyRep::Tuple(vec![PyRep::Bool(true)]),
        ])),
        "(Method Call,-7,({\"$py\":\"Bool\",\"val\":true}))"
    );
    assert_eq!(cache_object_key(&PyRep::None), "{\"$py\":\"None\"}");

    let oid = PyRep::String("config.Units".into());
    let rec_unshared = CachedObjectRecord {
        object_id: oid.clone(),
        timestamp: 13_300_000_000_000_0000,
        version: 123_456,
        node_id: 888_444,
        shared: false,
        compressed: false,
        marshaled_bytes: vec![1, 2, 3],
        payload: PyRep::Integer(77),
    };
    let PyRep::Object { type_name: co_type, args: co_args } = rec_unshared.to_cached_object_pyrep() else {
        panic!("expected V24 CachedObject");
    };
    assert_eq!(co_type, eve_proto::marshal::V24_CACHED_OBJECT_CLASS);
    let co_t = as_tuple(&co_args);
    assert_eq!(co_t.len(), 7);
    assert_eq!(co_t[0], PyRep::Tuple(vec![PyRep::Integer(13_300_000_000_000_0000), PyRep::Integer(123_456)]));
    assert_eq!(co_t[1], PyRep::None);
    assert_eq!(co_t[2], PyRep::Integer(888_444));
    assert_eq!(co_t[3], PyRep::Integer(0));
    assert_eq!(co_t[4], PyRep::Buffer(vec![1, 2, 3]));
    assert_eq!(co_t[5], PyRep::Integer(0));
    assert_eq!(co_t[6], oid);

    let rec_sc = CachedObjectRecord { shared: true, compressed: true, ..rec_unshared.clone() };
    let PyRep::Object { args: sc_args, .. } = rec_sc.to_cached_object_pyrep() else { panic!() };
    let sc_t = as_tuple(&sc_args);
    assert_eq!((&sc_t[3], &sc_t[5]), (&PyRep::Integer(1), &PyRep::Integer(1)));

    let hint = rec_unshared.to_cache_hint_pyrep();
    let PyRep::Object { type_name: hint_type, args: hint_args } = &hint else { panic!() };
    assert_eq!(hint_type, eve_proto::marshal::V24_CACHE_HINT_CLASS);
    let ht = as_tuple(hint_args);
    assert_eq!(ht.len(), 4);
    assert_eq!(ht[0], oid);
    assert_eq!(ht[1], PyRep::Integer(888_444));
    assert_eq!(ht[2], PyRep::Tuple(vec![PyRep::Integer(13_300_000_000_000_0000), PyRep::Integer(123_456)]));
    assert_eq!(ht[3], PyRep::Integer(0));

    let PyRep::Object { type_name: res_type, args: res_no_si } =
        rec_unshared.to_cached_method_call_result_pyrep("run", None)
    else { panic!() };
    assert_eq!(res_type, eve_proto::marshal::V24_CACHED_METHOD_CALL_RESULT_CLASS);
    let rt0 = as_tuple(&res_no_si);
    assert_eq!(as_dict(&rt0[0]).len(), 1);
    assert_eq!(
        rt0[0].dict_get("versionCheck"),
        Some(&PyRep::Tuple(vec![PyRep::String("run".into()), PyRep::None, PyRep::None]))
    );
    assert_eq!(rt0[1], PyRep::SubStream(Box::new(PyRep::Integer(77))));
    assert_eq!(rt0[2], PyRep::List(vec![PyRep::Integer(13_300_000_000_000_0000), PyRep::Integer(123_456)]));

    let PyRep::Object { args: res_with_si, .. } =
        rec_unshared.to_cached_method_call_result_pyrep("now", Some("userid"))
    else { panic!() };
    let rt1 = as_tuple(&res_with_si);
    assert_eq!(as_dict(&rt1[0]).len(), 2);
    assert_eq!(rt1[0].dict_get("sessionInfo"), Some(&PyRep::String("userid".into())));

    let PyRep::Object { type_name: hrt, args: hra } = rec_unshared.to_cached_method_call_hint_pyrep("run") else {
        panic!();
    };
    assert_eq!(hrt, eve_proto::marshal::V24_CACHED_METHOD_CALL_RESULT_CLASS);
    let hrt_t = as_tuple(&hra);
    assert_eq!(hrt_t[0].dict_get("versionCheck"), Some(&PyRep::String("run".into())));
    assert_eq!(hrt_t[1], hint);
    assert_eq!(hrt_t[2], PyRep::None);
}

#[test]
fn put_cached_object_monotonic_timestamps_compression_and_invalidation() {
    let ctx = test_ctx();
    let clock = Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000));
    ctx.set_clock(Arc::clone(&clock) as Arc<dyn eve_db::ServerClock>);
    let t0 = ctx.now_blueos_filetime_ticks();

    let oid = ServerContext::method_call_object_id("stationSvc", "GetAllianceSystems");
    let r1 = ctx.put_cached_object(oid.clone(), PyRep::Integer(10), false);
    assert_eq!(r1.timestamp, t0);
    assert_eq!(r1.node_id, 888_444);
    assert!(!r1.shared);
    assert!(!r1.compressed);
    assert_eq!(r1.version, crc32_ieee(&r1.marshaled_bytes));

    let r2 = ctx.put_cached_object(oid.clone(), PyRep::Integer(20), true);
    assert_eq!(r2.timestamp, t0 + 1);
    assert!(r2.shared);
    assert_ne!(r2.version, r1.version);

    assert!(ctx.invalidate_cached_object(&oid));
    assert!(!ctx.invalidate_cached_object(&oid));
    let r3 = ctx.put_cached_object(oid.clone(), PyRep::Integer(30), true);
    assert_eq!(r3.timestamp, t0 + 2);

    clock.advance_secs(10);
    let t1 = ctx.now_blueos_filetime_ticks();
    assert!(t1 > t0 + 2);
    let r4 = ctx.put_cached_object(oid, PyRep::Integer(40), true);
    assert_eq!(r4.timestamp, t1);

    let comp_rec = ctx.put_cached_object(PyRep::String("big.cache".into()), PyRep::String("A".repeat(4096)), true);
    assert_ne!(comp_rec.marshaled_bytes.first().copied(), Some(eve_proto::ZLIB_HEADER_BYTE));
    assert!(!comp_rec.compressed);
    let PyRep::Object { args, .. } = comp_rec.to_cached_object_pyrep() else { panic!() };
    assert_eq!(as_tuple(&args)[5], PyRep::Integer(0));

    let wrapped = ctx.cache_method_call_result(
        "stationSvc",
        "GetAllianceSystems",
        PyRep::List(vec![]),
        "run",
        Some("solarsystemid2"),
    );
    assert!(matches!(wrapped, PyRep::Object { .. }));
    assert!(ctx.invalidate_cached_method("stationSvc", "GetAllianceSystems"));
    assert!(!ctx.invalidate_cached_method("stationSvc", "GetAllianceSystems"));
}

#[test]
fn get_or_populate_cached_object_aliases_sorting_null_fields_and_hit_shortcircuit() {
    let mut sde = SdeRegistry::with_canonical_seed();
    sde.market_groups.insert(
        900_002,
        MarketGroupInfo {
            market_group_id: 900_002,
            parent_group_id: Some(900_001),
            name: "Child Group".into(),
            has_types: true,
            icon_id: Some(42),
        },
    );
    sde.market_groups.insert(
        900_001,
        MarketGroupInfo {
            market_group_id: 900_001,
            parent_group_id: None,
            name: "Root Group".into(),
            has_types: false,
            icon_id: None,
        },
    );

    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), Arc::new(WorldRepository::with_demo_seed()))
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);

    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.insert(
            30_000_144,
            SystemDynamicState { solar_system_id: 30_000_144, sov_alliance_id: Some(99_000_002), ..Default::default() },
        );
        snap.system_states.insert(
            30_000_142,
            SystemDynamicState { solar_system_id: 30_000_142, sov_alliance_id: Some(99_000_001), ..Default::default() },
        );
        snap.system_states.insert(
            30_000_145,
            SystemDynamicState { solar_system_id: 30_000_145, sov_alliance_id: None, ..Default::default() },
        );
    });

    let u1 = ctx.get_or_populate_cached_object(&PyRep::String("config.Units".into()), true).unwrap();
    let u2 = ctx.get_or_populate_cached_object(&PyRep::String("config.BulkData.units".into()), false).unwrap();
    assert!(!u2.shared);
    assert_eq!(u1.version, u2.version);

    let mg_rec = ctx
        .get_or_populate_cached_object(&ServerContext::method_call_object_id("marketProxy", "GetMarketGroups"), true)
        .unwrap();
    let mg_rows = extract_rowset_rows(&mg_rec.payload).unwrap();
    let pos_root = mg_rows.iter().position(|r| r[0] == PyRep::Integer(900_001)).unwrap();
    let pos_child = mg_rows.iter().position(|r| r[0] == PyRep::Integer(900_002)).unwrap();
    assert!(pos_root < pos_child);
    assert_eq!((&mg_rows[pos_root][1], &mg_rows[pos_root][4], &mg_rows[pos_root][5]), (&PyRep::None, &PyRep::None, &PyRep::Integer(0)));
    assert_eq!((&mg_rows[pos_child][1], &mg_rows[pos_child][4], &mg_rows[pos_child][5]), (&PyRep::Integer(900_001), &PyRep::Integer(42), &PyRep::Integer(1)));

    let ally_rec = ctx
        .get_or_populate_cached_object(&ServerContext::method_call_object_id("stationSvc", "GetAllianceSystems"), true)
        .unwrap();
    assert_eq!(
        extract_rowset_rows(&ally_rec.payload).unwrap(),
        vec![
            vec![PyRep::Integer(30_000_142), PyRep::Integer(99_000_001)],
            vec![PyRep::Integer(30_000_144), PyRep::Integer(99_000_002)],
        ]
    );

    let owner_rows = extract_rowset_rows(
        &ctx.get_or_populate_cached_object(&PyRep::String("config.StaticOwners".into()), true).unwrap().payload,
    )
    .unwrap();
    assert!(owner_rows.iter().any(|r| r.get(2) == Some(&PyRep::Integer(30))));
    assert!(owner_rows.iter().any(|r| r.get(2) == Some(&PyRep::Integer(2))));

    for (k_cfg, k_cc) in [
        ("config.Races", "charCreationInfo.races"),
        ("config.Bloodlines", "charCreationInfo.bloodlines"),
        ("config.Ancestries", "charCreationInfo.ancestries"),
        ("config.Schools", "charCreationInfo.schools"),
    ] {
        let a = ctx.get_or_populate_cached_object(&PyRep::String(k_cfg.into()), true).unwrap();
        let b = ctx.get_or_populate_cached_object(&PyRep::String(k_cc.into()), true).unwrap();
        assert_eq!(a.version, b.version);
    }

    let custom = ctx.put_cached_object(PyRep::String("config.Units".into()), PyRep::Integer(555), false);
    let hit = ctx.get_or_populate_cached_object(&PyRep::String("config.Units".into()), true).unwrap();
    assert_eq!((hit.version, hit.payload, hit.shared), (custom.version, PyRep::Integer(555), false));
    assert!(ctx.get_or_populate_cached_object(&PyRep::String("config.unknown_cache_key".into()), true).is_none());
}

#[test]
fn recipient_resolution_structure_docking_and_packet_wire_builders() {
    let ctx = test_ctx();
    let (c1, c2, c3, u3) = (90_000_001_i64, 90_000_002_i64, 90_000_003_i64, 3_u64);
    let (structure_id, ally_id, fleet_id) = (1_000_000_888_001_i64, 99_000_123_i64, 800_055_i64);
    let (u1, u2) = ctx.db.with_snapshot(|s| (s.characters[&c1].user_id, s.characters[&c2].user_id));

    assert!(!ctx.is_character_online(c1, u1));
    let _ = ctx.db.acquire_online_lock(u1, 10, None, false, ctx.now_unix());
    assert!(!ctx.is_character_online(c1, u1));
    let _ = ctx.db.acquire_online_lock(u1, 10, Some(c2), false, ctx.now_unix());
    assert!(!ctx.is_character_online(c1, u1));
    let _ = ctx.db.acquire_online_lock(u1, 10, Some(c1), false, ctx.now_unix());
    assert!(ctx.is_character_online(c1, u1));

    let _ = ctx.db.acquire_online_lock(u2, 20, Some(c2), false, ctx.now_unix());
    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let corp = snap.characters[&c1].corporation_id;
        if let Some(ch1) = snap.characters.get_mut(&c1) {
            ch1.alliance_id = Some(ally_id);
            ch1.station_id = Some(60_003_760);
            ch1.structure_id = None;
        }
        if let Some(ch2) = snap.characters.get_mut(&c2) {
            ch2.corporation_id = corp;
            ch2.alliance_id = Some(ally_id);
            ch2.station_id = None;
            ch2.structure_id = Some(structure_id);
        }
        snap.accounts.insert(
            "offline_c3".into(),
            AccountRecord {
                user_id: u3,
                username: "offline_c3".into(),
                password_token: "hash".into(),
                role: ROLE_PLAYER_DEFAULT,
                banned_until_unix: None,
                ban_reason: None,
            },
        );
        let mut c3_rec = snap.characters[&c1].clone();
        c3_rec.character_id = c3;
        c3_rec.user_id = u3;
        c3_rec.name = "Offline Pilot".into();
        c3_rec.corporation_id = corp;
        c3_rec.alliance_id = Some(ally_id);
        c3_rec.solar_system_id = 30_000_142;
        c3_rec.station_id = Some(60_003_760);
        snap.characters.insert(c3, c3_rec);
        snap.fleets.insert(fleet_id, FleetRecord { fleet_id, boss_id: c1, members: vec![c2, c1, c2, 999_999_999, c3], ..Default::default() });
        corp
    });
    assert!(!ctx.is_character_online(c3, u3));

    assert_eq!(ctx.resolve_notification_recipients(&NotificationTarget::Station(structure_id)), vec![(c2, Some(u2))]);
    assert_eq!(ctx.resolve_notification_recipients(&NotificationTarget::Station(60_003_760)), vec![(c1, Some(u1))]);
    assert_eq!(ctx.resolve_notification_recipients(&NotificationTarget::Fleet(fleet_id)), vec![(c1, Some(u1)), (c2, Some(u2))]);
    assert!(ctx.resolve_notification_recipients(&NotificationTarget::Fleet(999_999)).is_empty());
    assert_eq!(ctx.resolve_notification_recipients(&NotificationTarget::Alliance(ally_id)), vec![(c1, Some(u1)), (c2, Some(u2))]);
    assert!(ctx.resolve_notification_recipients(&NotificationTarget::Alliance(99_999_999)).is_empty());
    assert_eq!(ctx.resolve_notification_recipients(&NotificationTarget::Corporation(corp_id)), vec![(c1, Some(u1)), (c2, Some(u2))]);
    assert!(ctx.resolve_notification_recipients(&NotificationTarget::Character(c3)).is_empty());

    let (neg_pkt, neg_bytes) = ServerContext::build_macho_notification_packet(-15, None, "OnAccountChange", "charid", vec![PyRep::Integer(1)]);
    assert_eq!(neg_pkt.destination, MachoAddress::Broadcast { broadcast_id: "OnAccountChange".into(), id_type: "charid".into(), narrowcast: vec![0] });
    assert_eq!(MachoPacket::from_pyrep(&marshal::decode(&neg_bytes).unwrap()).unwrap().packet_type, MachoPacketType::Notification);

    let (rsp_some, rsp_bytes) = ServerContext::build_macho_call_response_packet(Some("charMgr"), 77, 88, Some(u1), PyRep::String("ok".into()));
    assert_eq!(rsp_some.source, MachoAddress::Node { node_id: 888_444, service: Some("charMgr".into()), call_id: 88 });
    assert_eq!(MachoPacket::from_pyrep(&marshal::decode(&rsp_bytes).unwrap()).unwrap().packet_type, MachoPacketType::CallRsp);

    let (err_pkt, err_bytes) = ServerContext::build_macho_error_response_packet(Some("stationSvc"), 77, 89, Some(u1), "CustomInfo", "Denied");
    assert_eq!(err_pkt.packet_type, MachoPacketType::ErrorResponse);
    assert_eq!(MachoPacket::from_pyrep(&marshal::decode(&err_bytes).unwrap()).unwrap().packet_type, MachoPacketType::ErrorResponse);
}

#[test]
fn notification_queue_eviction_login_dedup_local_chat_and_emitters() {
    let ctx = test_ctx();
    let (char_id, other_char) = (90_000_001_i64, 90_000_002_i64);
    let uid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    let _ = ctx.db.acquire_online_lock(uid, 301, Some(char_id), false, ctx.now_unix());
    let mut rx = ctx.notify_tx.subscribe();

    for i in 0..(MAX_PENDING_NOTIFICATIONS_PER_CHAR + 3) {
        let _ = ctx.notify(NotificationTarget::Character(char_id), "OnAccountChange", "charid", vec![PyRep::Integer(i as i64)]);
    }
    let drained = ctx.drain_notifications_for_char(char_id);
    assert_eq!(drained.len(), MAX_PENDING_NOTIFICATIONS_PER_CHAR);
    assert_eq!(drained.first().unwrap().args, vec![PyRep::Integer(3)]);
    assert_eq!(drained.last().unwrap().args, vec![PyRep::Integer((MAX_PENDING_NOTIFICATIONS_PER_CHAR + 2) as i64)]);
    let (tx_cid, tx_notif) = rx.try_recv().unwrap();
    assert_eq!((tx_cid, tx_notif.event.as_str()), (char_id, "OnAccountChange"));

    let r1 = ctx.create_character_notification(1_000_009, char_id, 10, 1, "first");
    let r2 = ctx.create_character_notification(1_000_009, char_id, 11, 1, "second");
    assert!(r2.notification_id > r1.notification_id);
    ctx.deliver_unprocessed_notifications_on_login(char_id);
    assert_eq!(ctx.drain_notifications_for_char(char_id).len(), 2);

    if let Some(first) = ctx.notification_records.write().unwrap().iter_mut().find(|r| r.notification_id == r1.notification_id) {
        first.processed = true;
    }
    ctx.sync_character_notifications_to_db(char_id);
    let expected_note_id = -(7_900_000_000_000 + r1.notification_id);
    ctx.db.with_snapshot(|snap| {
        let note = snap.owner_notes.get(&expected_note_id).unwrap();
        assert_eq!((note.character_id, note.label.as_str()), (-79, format!("notif:{}", r1.notification_id).as_str()));
        assert!(serde_json::from_str::<NotificationRecord>(&note.note).unwrap().processed);
    });

    let _ = ctx.notify(NotificationTarget::Character(char_id), "OnAccountChange", "charid", vec![PyRep::Integer(r2.notification_id)]);
    ctx.deliver_unprocessed_notifications_on_login(char_id);
    let login_delivered = ctx.drain_notifications_for_char(char_id);
    assert_eq!(login_delivered.len(), 2);
    assert_eq!(login_delivered[1].event, "OnNotificationReceived");

    for i in 0..MAX_PENDING_NOTIFICATIONS_PER_CHAR {
        let _ = ctx.notify(NotificationTarget::Character(char_id), "OnAccountChange", "charid", vec![PyRep::Integer(i as i64)]);
    }
    ctx.deliver_unprocessed_notifications_on_login(char_id);
    let capped = ctx.drain_notifications_for_char(char_id);
    assert_eq!(capped.len(), MAX_PENDING_NOTIFICATIONS_PER_CHAR);
    assert_eq!(capped.last().unwrap().event, "OnNotificationReceived");

    let (q_tx, _q_rx) = tokio::sync::mpsc::channel(16);
    ctx.quasar_gateway.subscribers.write().unwrap().insert(
        1,
        GatewaySubscriber {
            session_id: 1, subscribed_at_unix: 100, application_instance_uuid: vec![1],
            user_id: Some(uid as i32), character_id: None, corporation_id: None, alliance_id: None,
            solar_system_id: None, fleet_id: None, bubble_instance_uuid: None,
            subscribed_notice_types: Vec::new(), sender: q_tx.clone(), inbox: VecDeque::new(),
        },
    );
    ctx.quasar_gateway.subscribers.write().unwrap().insert(
        2,
        GatewaySubscriber {
            session_id: 2, subscribed_at_unix: 100, application_instance_uuid: vec![2],
            user_id: Some(9999), character_id: Some(other_char as u32), corporation_id: Some(1_000_009),
            alliance_id: None, solar_system_id: Some(30_000_144), fleet_id: None, bubble_instance_uuid: None,
            subscribed_notice_types: Vec::new(), sender: q_tx, inbox: VecDeque::new(),
        },
    );

    ctx.sync_character_local_chat(char_id, None, 30_000_142);
    let init_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(init_notifs.iter().any(|n| n.event == "OnNotificationReceived"));
    assert!(init_notifs.iter().any(|n| n.event == "OnChannelJoined"));
    assert_eq!(ctx.quasar_gateway.subscribers.read().unwrap()[&1].solar_system_id, Some(30_000_142));
    assert_eq!(ctx.quasar_gateway.subscribers.read().unwrap()[&2].solar_system_id, Some(30_000_144));

    ctx.sync_character_local_chat(char_id, Some(30_000_142), 30_000_142);
    assert!(ctx.db.with_snapshot(|s| s.chat_channels["solarsystemid2:30000142"].members.contains(&char_id)));
    assert!(!ctx.drain_notifications_for_char(char_id).iter().any(|n| n.event == "OnNotificationReceived"));

    ctx.sync_character_local_chat(char_id, Some(30_000_142), 31_000_005);
    ctx.db.with_snapshot(|s| {
        assert!(!s.chat_channels["solarsystemid2:30000142"].members.contains(&char_id));
        let wh = &s.chat_channels["solarsystemid2:31000005"];
        assert!(wh.members.contains(&char_id) && wh.is_delayed_local);
    });
    assert!(!ctx.drain_notifications_for_char(char_id).iter().any(|n| n.event == "OnChannelJoined"));

    let module_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.category_id == 7 && ctx.effect_id_for_module(t.type_id, None).is_some())
        .map(|t| t.type_id)
        .unwrap_or(587);
    assert!(ctx.effect_id_for_module(999_999_999, None).is_none());
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            700_001,
            InventoryItemRecord {
                item_id: 700_001, type_id: module_tid, owner_id: char_id, location_id: 100_000_001,
                flag: InventoryFlag::HiSlot0, quantity: 1, singleton: true, version: 1, ..Default::default()
            },
        );
    });

    let eff_off = ctx.notify_godma_ship_effect(NotificationTarget::Character(char_id), 700_001, 16, false, 2500, 0);
    assert_eq!((&eff_off[0].args[3], &eff_off[0].args[4]), (&PyRep::Integer(0), &PyRep::Integer(0)));

    let started = ctx.notify_module_effect_started(
        crate::router::notify_registry::BallparkScene::try_solar_system(31_000_005)
            .expect("non-zero scene"),
        char_id,
        100_000_001,
        700_001,
        module_tid,
        None,
        Some(100_000_002),
    );
    assert_eq!(as_tuple(&started[0].args[5])[3], PyRep::Integer(100_000_002));

    let offline_mod = ctx.notify_module_online_state(char_id, 700_001, false);
    let entry = as_tuple(&as_list(&offline_mod[0].args[0])[0]);
    assert_eq!((&entry[5], &entry[6]), (&PyRep::Real(0.0), &PyRep::Real(1.0)));

    let dmg = crate::services::notify_emitters_space_dungeons::build_damage_state_tuple(
        &ctx,
        700_001,
        -0.25,
        1.5,
        0.5,
    );
    let dmg_tuple = as_tuple(&dmg);
    assert_eq!((&as_tuple(&dmg_tuple[0])[0], &dmg_tuple[1], &dmg_tuple[2]), (&PyRep::Real(0.0), &PyRep::Real(1.0), &PyRep::Real(0.5)));
}

#[test]
fn seq_id_overflow_preserves_recent_notifications_and_dedup() {
    let ctx = test_ctx();
    let char_id = 90_000_001;
    let uid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    let _ = ctx.db.acquire_online_lock(uid, 401, Some(char_id), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_id);
    assert_eq!(ctx.latest_notification_seq_for_char(char_id), 0);

    // Fill queue past MAX_PENDING_NOTIFICATIONS_PER_CHAR and record midpoint seq_id.
    for i in 0..100 {
        ctx.notify_skill_trained(char_id, 500 + i, 3300, 1);
    }
    let pre_seq = ctx.latest_notification_seq_for_char(char_id);
    assert!(pre_seq > 0);

    for i in 100..160 {
        ctx.notify_skill_trained(char_id, 500 + i, 3300, 2);
    }
    let all = ctx.drain_notifications_for_char(char_id);
    assert_eq!(all.len(), MAX_PENDING_NOTIFICATIONS_PER_CHAR);
    let post_seq_notifs: Vec<_> = all.iter().filter(|n| n.seq_id > pre_seq).collect();
    assert_eq!(post_seq_notifs.len(), 60);
    assert!(all.windows(2).all(|w| w[0].seq_id < w[1].seq_id));
}

#[test]
fn compute_item_change_dict_and_mutation_router_v24_parity() {
    let ctx = test_ctx();
    let char_id = 90_000_001;
    let other_char = 90_000_002;
    let corp_id = 1_000_299_i64;
    let (u1, u2) = ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Router Test Corp".into();
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        corp.members.insert(other_char);
        snap.corporations.insert(corp_id, corp);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&other_char) {
            ch.corporation_id = corp_id;
        }
        (snap.characters[&char_id].user_id, snap.characters[&other_char].user_id)
    });
    let _ = ctx.db.acquire_online_lock(u1, 402, Some(char_id), false, ctx.now_unix());
    let _ = ctx.db.acquire_online_lock(u2, 403, Some(other_char), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char);

    let stack_old = InventoryItemRecord {
        item_id: 880_001,
        type_id: 34,
        owner_id: char_id,
        location_id: 60_003_760,
        flag: InventoryFlag::Hangar,
        quantity: 100,
        singleton: false,
        ..Default::default()
    };
    let stack_new = InventoryItemRecord {
        owner_id: corp_id,
        location_id: 60_003_761,
        flag: InventoryFlag::CorpSAG1,
        quantity: 60,
        ..stack_old.clone()
    };
    let changes = crate::router::delta_projection::compute_item_change_entries(&stack_old, &stack_new);
    assert!(changes.iter().all(|(k, _)| *k != 5), "legacy ixQuantity (5) must never be emitted");
    assert!(changes.contains(&(2, PyRep::Integer(char_id))));
    assert!(changes.contains(&(3, PyRep::Integer(60_003_760))));
    assert!(changes.contains(&(4, PyRep::Integer(InventoryFlag::Hangar as i64))));
    assert!(changes.contains(&(9, PyRep::Integer(100))));

    // Moving personal -> corp hangar notifies both source character and destination corp members.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(stack_old.item_id, stack_old.clone());
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char);
    ctx.db
        .tx("move_stack_to_corp", |tx| {
            tx.snap.items.insert(stack_new.item_id, stack_new.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("move_stack_to_corp tx succeeds");
    let n_char = ctx.drain_notifications_for_char(char_id);
    let n_other = ctx.drain_notifications_for_char(other_char);
    assert!(n_other.iter().any(|n| n.event == "OnItemChange" && n.id_type == "corpid"));
    assert!(n_char.iter().filter(|n| n.event == "OnItemChange").count() >= 1);

    // Deletion from corp hangar sends tombstone (locationID=6, flag=0, qty=0) to corp scope.
    ctx.db
        .tx("delete_corp_stack", |tx| {
            tx.snap.items.remove(&stack_new.item_id);
            Ok::<_, eve_db::TxError>(())
        })
        .expect("delete_corp_stack tx succeeds");
    let _ = ctx.drain_notifications_for_char(char_id);
    let del_other = ctx.drain_notifications_for_char(other_char);
    let del_notif = del_other
        .iter()
        .find(|n| n.event == "OnItemChange")
        .expect("corp deletion OnItemChange");
    assert_eq!(del_notif.id_type, "corpid");
    assert_eq!(del_notif.args[0].dbrow_get("locationID"), Some(&PyRep::Integer(6)));
    assert_eq!(del_notif.args[0].dbrow_get("flagID"), Some(&PyRep::Integer(0)));
    assert_eq!(del_notif.args[0].dbrow_get("quantity"), Some(&PyRep::Integer(0)));

    // Singleton assembly/repackaging transitions record previous ixSingleton (10) state.
    let single_new = InventoryItemRecord {
        singleton: true,
        quantity: 1,
        ..InventoryItemRecord {
            quantity: 1,
            singleton: false,
            ..stack_old.clone()
        }
    };
    let single_old = InventoryItemRecord { quantity: 1, singleton: false, ..stack_old };
    let singleton_changes =
        crate::router::delta_projection::compute_item_change_entries(&single_old, &single_new);
    assert!(singleton_changes.contains(&(10, PyRep::Integer(0))));
    assert!(singleton_changes.iter().all(|(k, _)| *k != 5));
    let repackage_changes =
        crate::router::delta_projection::compute_item_change_entries(&single_new, &single_old);
    assert!(repackage_changes.contains(&(10, PyRep::Integer(1))));

    // Wallet helper covers personal cash and corp divisions cash / cashN.
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char);
    ctx.notify_wallet_balance(false, char_id, 1, eve_db::IskCents(123_456));
    ctx.notify_wallet_balance(true, corp_id, 3, eve_db::IskCents(999_000));
    let wn = ctx.drain_notifications_for_char(other_char);
    assert!(wn.iter().any(|n| {
        n.event == "OnAccountChange"
            && n.id_type == "corpid"
            && n.args[0] == PyRep::String("cash3".into())
    }));

    // Master corp wallet (`div_id == 0` or `1`) uses `"cash"`, while divisions `2..=7` use `"cash2".."cash7"`.
    ctx.notify_wallet_balance(true, corp_id, 1, eve_db::IskCents(500_000));
    ctx.notify_wallet_balance(true, corp_id, 0, eve_db::IskCents(600_000));
    let wn_master = ctx.drain_notifications_for_char(other_char);
    assert_eq!(wn_master.len(), 2);
    assert!(wn_master.iter().all(|n| n.args[0] == PyRep::String("cash".into())));

    // Commit-time delta projection: `(None, Some)` creation and empty tx no-op.
    let other_personal_item = InventoryItemRecord {
        item_id: 880_099,
        type_id: 34,
        owner_id: other_char,
        location_id: 60_003_760,
        flag: InventoryFlag::Hangar,
        quantity: 10,
        singleton: false,
        ..Default::default()
    };
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char);
    ctx.db
        .tx("noop_item_tx", |_tx| Ok::<_, eve_db::TxError>(()))
        .expect("noop tx succeeds");
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    assert!(ctx.drain_notifications_for_char(other_char).is_empty());

    ctx.db
        .tx("create_other_personal", |tx| {
            tx.snap
                .items
                .insert(other_personal_item.item_id, other_personal_item.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("create_other_personal tx succeeds");
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    let created_other = ctx.drain_notifications_for_char(other_char);
    assert_eq!(created_other.len(), 2);
    assert_eq!(created_other[0].event, "OnItemChange");
    assert_eq!(
        created_other[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))])
    );
    assert_eq!(created_other[1].event, "OnMultipleItemChange");
    assert!(matches!(
        &created_other[1].args[0],
        PyRep::List(rows) if rows.len() == 1 && rows[0].dbrow_get("itemID") == Some(&PyRep::Integer(other_personal_item.item_id))
    ));
    assert_eq!(
        created_other[1].args[1],
        PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))])
    );
}

#[test]
fn mutants_cov_notification_seq_flag_module_fx_tombstone_and_target_edges() {
    use crate::router::cache_notifications::{
        is_corp_hangar_flag, push_pending_notification_capped, PendingMachoNotification,
    };

    // 1. Monotonic seq IDs > 1 scoped per context
    let seq_ctx = test_ctx();
    let s1 = seq_ctx.next_notification_seq_id();
    let s2 = seq_ctx.next_notification_seq_id();
    assert_eq!(s2, s1 + 1);
    assert!(s2 > 1);

    // 2. is_corp_hangar_flag & ServerContext::is_corp_hangar_flag for CorpDeliveries/CorpSAG1..7 vs Hangar/Cargo
    for f in [
        InventoryFlag::CorpDeliveries,
        InventoryFlag::CorpSAG1,
        InventoryFlag::CorpSAG7,
    ] {
        assert!(is_corp_hangar_flag(f));
        assert!(ServerContext::is_corp_hangar_flag(f));
    }
    for f in [InventoryFlag::None, InventoryFlag::Hangar, InventoryFlag::Cargo] {
        assert!(!is_corp_hangar_flag(f));
        assert!(!ServerContext::is_corp_hangar_flag(f));
    }

    // 3. push_pending_notification_capped evicts only at >= MAX_PENDING_NOTIFICATIONS_PER_CHAR
    let mut queue = Vec::new();
    let (dummy_pkt, dummy_raw) =
        ServerContext::build_macho_notification_packet(1, Some(1), "Dummy", "charid", vec![]);
    for i in 0..MAX_PENDING_NOTIFICATIONS_PER_CHAR {
        push_pending_notification_capped(
            None,
            &mut queue,
            PendingMachoNotification::new(
                (i + 1) as u64,
                1,
                format!("Ev{i}"),
                "charid",
                vec![],
                dummy_pkt.clone(),
                dummy_raw.clone(),
                i as i64,
            ),
        );
    }
    assert_eq!(queue.len(), MAX_PENDING_NOTIFICATIONS_PER_CHAR);
    assert_eq!(queue[0].event, "Ev0");
    push_pending_notification_capped(
        None,
        &mut queue,
        PendingMachoNotification::new(
            (MAX_PENDING_NOTIFICATIONS_PER_CHAR + 1) as u64,
            1,
            "EvOverflow",
            "charid",
            vec![],
            dummy_pkt,
            dummy_raw,
            999,
        ),
    );
    assert_eq!(queue.len(), MAX_PENDING_NOTIFICATIONS_PER_CHAR);
    assert_eq!(queue[0].event, "Ev1");
    assert_eq!(queue.last().unwrap().event, "EvOverflow");

    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let corp_id = 1_000_399_i64;
    let zero_uid = 888_000_u64;
    let (u1, u2) = ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Target Corp".into();
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        corp.members.insert(other_char);
        snap.corporations.insert(corp_id, corp);

        // Insert a character at id 0 and backing account to exercise `owner_id > 0` boundary (>= mutant) cleanly.
        if let Some(mut zero_acct) = snap.accounts.values().next().cloned() {
            zero_acct.user_id = zero_uid;
            zero_acct.username = "zero_char_uid".into();
            snap.accounts.insert("zero_char_uid".into(), zero_acct);
        }
        let mut zero_ch = snap.characters[&char_id].clone();
        zero_ch.character_id = 0;
        zero_ch.user_id = zero_uid;
        snap.characters.insert(0, zero_ch);

        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&other_char) {
            ch.corporation_id = corp_id;
        }

        (snap.characters[&char_id].user_id, snap.characters[&other_char].user_id)
    });
    let _ = ctx.db.acquire_online_lock(u1, 411, Some(char_id), false, ctx.now_unix());
    let _ = ctx.db.acquire_online_lock(u2, 412, Some(other_char), false, ctx.now_unix());
    ctx.db
        .acquire_online_lock(zero_uid, 413, Some(0), false, ctx.now_unix())
        .expect("zero_uid online lock");
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char);
    let _ = ctx.drain_notifications_for_char(0);

    // 4. `notify` OnModuleAttributeChanges cid == 0 preserves None in Tuple[1] while cid > 0 populates cid
    let attr_change_arg = || {
        vec![PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::String("OnModuleAttributeChange".into()),
            PyRep::None,
            PyRep::Integer(700_001),
            PyRep::Integer(9),
            PyRep::Integer(0),
            PyRep::Real(100.0),
            PyRep::Real(90.0),
            PyRep::None,
        ])])]
    };
    let res_zero = ctx.notify(
        NotificationTarget::Character(0),
        "OnModuleAttributeChanges",
        "charid",
        attr_change_arg(),
    );
    assert_eq!(res_zero.len(), 1);
    if let PyRep::List(items) = &res_zero[0].args[0] {
        if let PyRep::Tuple(t) = &items[0] {
            assert_eq!(t.len(), 8);
            assert_eq!(t[1], PyRep::None);
        } else {
            panic!("expected tuple");
        }
    }
    let res_pos = ctx.notify(
        NotificationTarget::Character(char_id),
        "OnModuleAttributeChanges",
        "charid",
        attr_change_arg(),
    );
    assert_eq!(res_pos.len(), 1);
    if let PyRep::List(items) = &res_pos[0].args[0] {
        if let PyRep::Tuple(t) = &items[0] {
            assert_eq!(t.len(), 8);
            assert_eq!(t[1], PyRep::Integer(char_id));
            assert_ne!(t[4], PyRep::Integer(0));
        } else {
            panic!("expected tuple");
        }
    }

    // 4b. `#1268`: `notify` also patches `cid` and `now_ft` when an entry is already a canonical
    // 8-element `PyRep::List`.
    let attr_change_list_arg = vec![PyRep::List(vec![PyRep::List(vec![
        PyRep::String("OnModuleAttributeChange".into()),
        PyRep::None,
        PyRep::Integer(700_002),
        PyRep::Integer(9),
        PyRep::Integer(0),
        PyRep::Real(120.0),
        PyRep::Real(90.0),
        PyRep::None,
    ])])];
    let res_list = ctx.notify(
        NotificationTarget::Character(char_id),
        "OnModuleAttributeChanges",
        "charid",
        attr_change_list_arg,
    );
    assert_eq!(res_list.len(), 1);
    if let PyRep::List(items) = &res_list[0].args[0] {
        match &items[0] {
            PyRep::List(t) => {
                assert_eq!(t.len(), 8);
                assert_eq!(t[0], PyRep::String("OnModuleAttributeChange".into()));
                assert_eq!(t[1], PyRep::Integer(char_id));
                assert_eq!(t[2], PyRep::Integer(700_002));
                assert_eq!(t[3], PyRep::Integer(9));
                assert_ne!(t[4], PyRep::Integer(0));
                assert_eq!(t[5], PyRep::Real(120.0));
                assert_eq!(t[6], PyRep::Real(90.0));
                assert_eq!(t[7], PyRep::None);
            }
            other => panic!("expected patched PyRep::List entry, got {other:?}"),
        }
    } else {
        panic!("expected OnModuleAttributeChanges List arg");
    }

    // 5. `notify_module_effect_started` d73 == 0 fallback to attr 51 & d73 > 0 precedence
    let ship_id = 100_880_001_i64;
    let mod_d73_zero = 770_001_i64;
    let mod_d73_pos = 770_002_i64;
    let mod_tid = ctx
        .sde
        .types
        .values()
        .filter(|t| t.category_id == 7 && t.effect_ids.contains(&16))
        .map(|t| t.type_id)
        .min()
        .unwrap_or(2048);
    {
        let mut fit = eve_dogma::ShipFittingEngine::from_sde(ship_id, 670, &ctx.sde);
        let mut dyn_zero = std::collections::HashMap::new();
        dyn_zero.insert(73_u16, 0.0);
        dyn_zero.insert(51_u16, 4_321.0);
        fit.modules.insert(
            mod_d73_zero,
            eve_dogma::FittedModule {
                item_id: mod_d73_zero,
                type_id: mod_tid,
                flag_id: 27,
                state: eve_dogma::ModuleState::Active,
                damage_hp: 0.0,
                max_hp: 40.0,
                charge_type_id: None,
                charge_quantity: 0,
                dynamic_attribute_overrides: dyn_zero,
            },
        );
        let mut dyn_pos = std::collections::HashMap::new();
        dyn_pos.insert(73_u16, 7_654.0);
        dyn_pos.insert(51_u16, 4_321.0);
        fit.modules.insert(
            mod_d73_pos,
            eve_dogma::FittedModule {
                item_id: mod_d73_pos,
                type_id: mod_tid,
                flag_id: 28,
                state: eve_dogma::ModuleState::Active,
                damage_hp: 0.0,
                max_hp: 40.0,
                charge_type_id: None,
                charge_quantity: 0,
                dynamic_attribute_overrides: dyn_pos,
            },
        );
        fit.recalculate_stats(&ctx.sde);
        ctx.ship_fittings.write().unwrap().insert(ship_id, fit);
    }
    let _ = ctx.drain_notifications_for_char(char_id);
    let scene = crate::router::notify_registry::BallparkScene::try_solar_system(30_000_142)
        .expect("non-zero scene");
    let n_zero = ctx.notify_module_effect_started(scene, char_id, ship_id, mod_d73_zero, mod_tid, None, None);
    assert_eq!(n_zero[0].args[7], PyRep::Real(4_321.0));
    let n_pos = ctx.notify_module_effect_started(scene, char_id, ship_id, mod_d73_pos, mod_tid, None, None);
    assert_eq!(n_pos[0].args[7], PyRep::Real(7_654.0));
    let n_online = ctx.notify_module_effect_started(scene, char_id, ship_id, mod_d73_zero, mod_tid, Some("online"), None);
    assert_eq!(n_online[0].args[8], PyRep::Integer(0));

    // 6. `build_item_tombstone` unit parity
    let personal_item = InventoryItemRecord {
        item_id: 881_001,
        type_id: 34,
        owner_id: char_id,
        location_id: 60_003_760,
        flag: InventoryFlag::Hangar,
        quantity: 42,
        singleton: false,
        ..Default::default()
    };

    let (tomb, tomb_changes) = crate::router::delta_projection::build_item_tombstone(&personal_item);
    assert_eq!(tomb.item_id, 881_001);
    assert_eq!(tomb.type_id, 34);
    assert_eq!(tomb.owner_id, char_id);
    assert_eq!(tomb.location_id, 6);
    assert_eq!(tomb.flag, InventoryFlag::None);
    assert_eq!(tomb.quantity, 0);
    assert!(!tomb.singleton);
    assert_eq!(
        tomb_changes,
        vec![
            (3, PyRep::Integer(60_003_760)),
            (4, PyRep::Integer(InventoryFlag::Hangar as i64)),
            (9, PyRep::Integer(42)),
        ]
    );

    // 7. Return value assertions for `notify_wallet_balance` personal + corp div 1 vs div 2
    let w_pers = ctx.notify_wallet_balance(false, char_id, 1, eve_db::IskCents(77_000));
    assert_eq!(w_pers.len(), 1);
    assert_eq!(w_pers[0].event, "OnAccountChange");
    assert_eq!(w_pers[0].args[0], PyRep::String("cash".into()));

    let w_corp2 = ctx.notify_wallet_balance(true, corp_id, 2, eve_db::IskCents(88_000));
    assert_eq!(w_corp2.len(), 2);
    assert!(w_corp2.iter().all(|n| n.args[0] == PyRep::String("cash2".into())));
}

#[test]
fn notify_item_mutation_emits_on_blueprints_updated_for_char_corp_and_in_place_updates() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let corp_id = 1_000_299_i64;
    let (u1, u2) = ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "BP Notify Corp".into();
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        corp.members.insert(other_char);
        snap.corporations.insert(corp_id, corp);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(ch) = snap.characters.get_mut(&other_char) {
            ch.corporation_id = corp_id;
        }
        (
            snap.characters[&char_id].user_id,
            snap.characters[&other_char].user_id,
        )
    });
    let _ = ctx.db.acquire_online_lock(u1, 412, Some(char_id), false, ctx.now_unix());
    let _ = ctx.db.acquire_online_lock(u2, 413, Some(other_char), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(other_char);

    let bp_type_id = ctx
        .sde
        .blueprints
        .keys()
        .copied()
        .next()
        .expect("SDE must contain at least one blueprint type");

    // 1. Character-owned blueprint creation, in-place ME/TE/runs update, and deletion
    let char_bp = InventoryItemRecord {
        item_id: 885_001,
        type_id: bp_type_id,
        owner_id: char_id,
        location_id: 60_003_760,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
        ..Default::default()
    };
    ctx.db
        .tx("create_char_bp", |tx| {
            tx.snap.items.insert(char_bp.item_id, char_bp.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("create_char_bp tx succeeds");
    let n1 = ctx.drain_notifications_for_char(char_id);
    assert!(n1.iter().any(|n| n.event == "OnItemChange"));
    assert!(n1.iter().any(|n| {
        n.event == "OnBlueprintsUpdated"
            && n.id_type == "ownerID"
            && n.args == vec![PyRep::Integer(char_id)]
    }));
    assert!(ctx.drain_notifications_for_char(other_char).is_empty());

    // In-place ME/TE/runs/BPC change without changing owner/location/flag/qty/singleton
    let mut char_bp_researched = char_bp.clone();
    char_bp_researched.dynamic_attributes.insert(1813, 10.0);
    char_bp_researched.is_blueprint_copy = true;
    char_bp_researched.blueprint_runs_remaining = Some(5);
    ctx.db
        .tx("research_char_bp", |tx| {
            tx.snap
                .items
                .insert(char_bp_researched.item_id, char_bp_researched.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("research_char_bp tx succeeds");
    let n_inplace = ctx.drain_notifications_for_char(char_id);
    assert!(
        n_inplace.iter().all(|n| n.event != "OnItemChange"),
        "in-place blueprint research must not emit empty-dict OnItemChange"
    );
    assert!(n_inplace.iter().any(|n| {
        n.event == "OnBlueprintsUpdated"
            && n.id_type == "ownerID"
            && n.args == vec![PyRep::Integer(char_id)]
    }));

    // Identical blueprint (no-op) emits nothing
    ctx.db
        .tx("noop_char_bp", |tx| {
            tx.snap
                .items
                .insert(char_bp_researched.item_id, char_bp_researched.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("noop_char_bp tx succeeds");
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    // 2. Corporation-owned blueprint in non-corp-hangar flags (Locked = 63, Unlocked = 64, Hangar = 4)
    //    must still emit OnBlueprintsUpdated(corp_id) to all online corporation members!
    for flag in [
        InventoryFlag::Locked,
        InventoryFlag::Unlocked,
        InventoryFlag::Hangar,
        InventoryFlag::CorpSAG1,
    ] {
        let corp_bp = InventoryItemRecord {
            item_id: 885_010 + (flag as i64),
            type_id: bp_type_id,
            owner_id: corp_id,
            location_id: 60_003_760,
            flag,
            quantity: 1,
            singleton: true,
            ..Default::default()
        };
        let mut corp_bp_me = corp_bp.clone();
        corp_bp_me.dynamic_attributes.insert(1813, 8.0);
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(corp_bp.item_id, corp_bp.clone());
        });
        let _ = ctx.drain_notifications_for_char(char_id);
        let _ = ctx.drain_notifications_for_char(other_char);
        ctx.db
            .tx("research_corp_bp", |tx| {
                tx.snap.items.insert(corp_bp_me.item_id, corp_bp_me.clone());
                Ok::<_, eve_db::TxError>(())
            })
            .expect("research_corp_bp tx succeeds");
        let n_c1 = ctx.drain_notifications_for_char(char_id);
        let n_c2 = ctx.drain_notifications_for_char(other_char);
        assert!(
            n_c1.iter().any(|n| {
                n.event == "OnBlueprintsUpdated"
                    && n.id_type == "ownerID"
                    && n.args == vec![PyRep::Integer(corp_id)]
            }),
            "actor corp member must receive OnBlueprintsUpdated(corp_id) for flag {:?}",
            flag
        );
        assert!(
            n_c2.iter().any(|n| {
                n.event == "OnBlueprintsUpdated"
                    && n.id_type == "ownerID"
                    && n.args == vec![PyRep::Integer(corp_id)]
            }),
            "peer corp member must receive OnBlueprintsUpdated(corp_id) for flag {:?}",
            flag
        );
    }

    // 3. Ownership transfer char -> corp notifies both old and new owners
    let corp_bp_transferred = InventoryItemRecord {
        owner_id: corp_id,
        flag: InventoryFlag::Locked,
        ..char_bp_researched.clone()
    };
    ctx.db
        .tx("xfer_char_bp_to_corp", |tx| {
            tx.snap
                .items
                .insert(corp_bp_transferred.item_id, corp_bp_transferred.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("xfer_char_bp_to_corp tx succeeds");
    let n_tr1 = ctx.drain_notifications_for_char(char_id);
    let n_tr2 = ctx.drain_notifications_for_char(other_char);
    assert!(n_tr1.iter().any(|n| n.event == "OnBlueprintsUpdated" && n.args == vec![PyRep::Integer(char_id)]));
    assert!(n_tr2.iter().any(|n| n.event == "OnBlueprintsUpdated" && n.args == vec![PyRep::Integer(corp_id)]));

    // 4. Deletion of corp blueprint in Locked flag notifies corp members
    ctx.db
        .tx("delete_corp_bp", |tx| {
            tx.snap.items.remove(&corp_bp_transferred.item_id);
            Ok::<_, eve_db::TxError>(())
        })
        .expect("delete_corp_bp tx succeeds");
    let n_del1 = ctx.drain_notifications_for_char(char_id);
    let n_del2 = ctx.drain_notifications_for_char(other_char);
    assert!(n_del1.iter().any(|n| {
        n.event == "OnBlueprintsUpdated"
            && n.id_type == "ownerID"
            && n.args == vec![PyRep::Integer(corp_id)]
    }));
    assert!(n_del2.iter().any(|n| {
        n.event == "OnBlueprintsUpdated"
            && n.id_type == "ownerID"
            && n.args == vec![PyRep::Integer(corp_id)]
    }));

    // 5. Non-blueprint item mutation never emits OnBlueprintsUpdated
    let tritanium = InventoryItemRecord {
        item_id: 885_099,
        type_id: 34,
        owner_id: char_id,
        location_id: 60_003_760,
        flag: InventoryFlag::Hangar,
        quantity: 50,
        singleton: false,
        ..Default::default()
    };
    ctx.db
        .tx("create_tritanium_non_bp", |tx| {
            tx.snap.items.insert(tritanium.item_id, tritanium.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("create_tritanium_non_bp tx succeeds");
    let n_non_bp = ctx.drain_notifications_for_char(char_id);
    assert!(n_non_bp.iter().all(|n| n.event != "OnBlueprintsUpdated"));
}

#[test]
fn notify_item_mutation_creation_emits_ix_location_zero_for_ship_cargo_and_station_hangar_gh1026() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let ship_id = 98_000_001_i64;
    let station_id = 60_003_760_i64;
    let uid = ctx
        .db
        .with_snapshot(|s| s.characters.get(&char_id).map(|c| c.user_id))
        .unwrap_or(1);
    let _ = ctx
        .db
        .acquire_online_lock(uid, 414, Some(char_id), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_id);

    let cargo_item = InventoryItemRecord {
        item_id: 886_001,
        type_id: 34,
        owner_id: char_id,
        location_id: ship_id,
        flag: InventoryFlag::Cargo,
        quantity: 250,
        singleton: false,
        ..Default::default()
    };
    ctx.db
        .tx("create_cargo_item_gh1026", |tx| {
            tx.snap.items.insert(cargo_item.item_id, cargo_item.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("create_cargo_item_gh1026 tx succeeds");
    let cargo_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(cargo_notifs.len(), 2);
    assert_eq!(cargo_notifs[0].event, "OnItemChange");
    assert_eq!(cargo_notifs[0].id_type, "charid");
    assert_eq!(
        cargo_notifs[0].args[0].dbrow_get("itemID"),
        Some(&PyRep::Integer(cargo_item.item_id))
    );
    assert_eq!(
        cargo_notifs[0].args[0].dbrow_get("locationID"),
        Some(&PyRep::Integer(ship_id))
    );
    assert_eq!(
        cargo_notifs[0].args[0].dbrow_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::Cargo as i64))
    );
    assert_eq!(
        cargo_notifs[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))])
    );
    assert_eq!(cargo_notifs[1].event, "OnMultipleItemChange");
    assert_eq!(cargo_notifs[1].id_type, "charid");
    assert!(matches!(
        &cargo_notifs[1].args[0],
        PyRep::List(rows) if rows.len() == 1 && rows[0].dbrow_get("itemID") == Some(&PyRep::Integer(cargo_item.item_id))
    ));
    assert_eq!(
        cargo_notifs[1].args[1],
        PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))])
    );

    let hangar_item = InventoryItemRecord {
        item_id: 886_002,
        type_id: 34,
        owner_id: char_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 100,
        singleton: false,
        ..Default::default()
    };
    ctx.db
        .tx("create_hangar_item_gh1026", |tx| {
            tx.snap.items.insert(hangar_item.item_id, hangar_item.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("create_hangar_item_gh1026 tx succeeds");
    let hangar_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(hangar_notifs.len(), 2);
    assert_eq!(hangar_notifs[0].event, "OnItemChange");
    assert_eq!(hangar_notifs[0].id_type, "charid");
    assert_eq!(
        hangar_notifs[0].args[0].dbrow_get("itemID"),
        Some(&PyRep::Integer(hangar_item.item_id))
    );
    assert_eq!(
        hangar_notifs[0].args[0].dbrow_get("locationID"),
        Some(&PyRep::Integer(station_id))
    );
    assert_eq!(
        hangar_notifs[0].args[0].dbrow_get("flagID"),
        Some(&PyRep::Integer(InventoryFlag::Hangar as i64))
    );
    assert_eq!(
        hangar_notifs[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))])
    );
    assert_eq!(hangar_notifs[1].event, "OnMultipleItemChange");
    assert_eq!(hangar_notifs[1].id_type, "charid");
    assert!(matches!(
        &hangar_notifs[1].args[0],
        PyRep::List(rows) if rows.len() == 1 && rows[0].dbrow_get("itemID") == Some(&PyRep::Integer(hangar_item.item_id))
    ));
    assert_eq!(
        hangar_notifs[1].args[1],
        PyRep::Dict(vec![(PyRep::Integer(3), PyRep::Integer(0))])
    );
}

#[test]
fn notify_item_mutation_refreshes_on_multiple_item_change_and_active_industry_monitors_gh1071() {
    const INDUSTRY_MATERIAL_MONITORS_NOTE_ID: i64 = -8_950_000_000_001_i64;

    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let station_id = 60_003_760_i64;
    let ship_id = 98_000_001_i64;
    let uid = ctx
        .db
        .with_snapshot(|s| s.characters.get(&char_id).map(|c| c.user_id))
        .unwrap_or(1);
    let _ = ctx
        .db
        .acquire_online_lock(uid, 415, Some(char_id), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(char_id);

    let monitor_id = 77_001_i64;
    let pyerite_item = InventoryItemRecord {
        item_id: 887_001,
        type_id: 35,
        owner_id: char_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 500,
        singleton: false,
        ..Default::default()
    };
    let trit_item = InventoryItemRecord {
        item_id: 887_002,
        type_id: 34,
        owner_id: char_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 3000,
        singleton: false,
        ..Default::default()
    };

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.retain(|_, it| {
            !(it.owner_id == char_id
                && it.location_id == station_id
                && it.flag == InventoryFlag::Hangar)
        });
        snap.items.insert(pyerite_item.item_id, pyerite_item.clone());
        let monitors_json = serde_json::json!({
            monitor_id.to_string(): {
                "char_id": char_id,
                "owner_id": char_id,
                "location_id": station_id,
                "flag_id": InventoryFlag::Hangar as i64,
            }
        })
        .to_string();
        snap.owner_notes.insert(
            INDUSTRY_MATERIAL_MONITORS_NOTE_ID,
            eve_db::OwnerNoteRecord {
                note_id: INDUSTRY_MATERIAL_MONITORS_NOTE_ID,
                character_id: 0,
                item_id: 0,
                label: "industry_material_monitors".into(),
                note: monitors_json,
                timestamp_unix: 0,
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. Creation emits OnItemChange -> OnIndustryMaterials -> OnMultipleItemChange, preserving Pyerite (35).
    ctx.db
        .tx("gh1071_create_trit", |tx| {
            tx.snap.items.insert(trit_item.item_id, trit_item.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("gh1071_create_trit tx succeeds");
    let created = ctx.drain_notifications_for_char(char_id);
    let pos_item = created
        .iter()
        .position(|n| n.event == "OnItemChange")
        .expect("OnItemChange emitted on creation");
    let pos_mat = created
        .iter()
        .position(|n| n.event == "OnIndustryMaterials")
        .expect("OnIndustryMaterials emitted for matching active monitor on creation");
    let pos_multi = created
        .iter()
        .position(|n| {
            n.event == "OnMultipleItemChange"
                && matches!(&n.args[0], PyRep::List(rows) if rows.len() == 1 && rows[0].dbrow_get("itemID") == Some(&PyRep::Integer(trit_item.item_id)))
        })
        .expect("OnMultipleItemChange emitted for created item");
    assert!(
        pos_item < pos_mat && pos_mat < pos_multi,
        "OnIndustryMaterials must precede OnMultipleItemChange after OnItemChange (indices: item={pos_item}, mat={pos_mat}, multi={pos_multi})"
    );
    let mat_created = &created[pos_mat];
    assert_eq!(mat_created.args[0], PyRep::Integer(monitor_id));
    assert_eq!(
        mat_created.args[1],
        PyRep::Dict(vec![
            (PyRep::Integer(34), PyRep::Integer(3000)),
            (PyRep::Integer(35), PyRep::Integer(500)),
        ])
    );

    // 2. Moving Tritanium out of monitored station hangar into ship cargo emits causal order and updates monitor (34 -> 0, 35 -> 500).
    let trit_cargo = InventoryItemRecord {
        location_id: ship_id,
        flag: InventoryFlag::Cargo,
        ..trit_item.clone()
    };
    ctx.db
        .tx("gh1071_move_trit", |tx| {
            tx.snap.items.insert(trit_cargo.item_id, trit_cargo.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("gh1071_move_trit tx succeeds");
    let moved = ctx.drain_notifications_for_char(char_id);
    let move_item = moved
        .iter()
        .position(|n| n.event == "OnItemChange")
        .expect("OnItemChange emitted on move");
    let move_mat = moved
        .iter()
        .position(|n| n.event == "OnIndustryMaterials")
        .expect("OnIndustryMaterials emitted when item moves out of monitored hangar");
    let move_multi = moved
        .iter()
        .position(|n| n.event == "OnMultipleItemChange")
        .expect("OnMultipleItemChange emitted on move");
    assert!(
        move_item < move_mat && move_mat < move_multi,
        "Causal order violated on move (item={move_item}, mat={move_mat}, multi={move_multi})"
    );
    let mat_moved = &moved[move_mat];
    assert_eq!(mat_moved.args[0], PyRep::Integer(monitor_id));
    assert_eq!(
        mat_moved.args[1],
        PyRep::Dict(vec![
            (PyRep::Integer(34), PyRep::Integer(0)),
            (PyRep::Integer(35), PyRep::Integer(500)),
        ])
    );

    // 3. Deleting an item from monitored station hangar emits locJunkyard tombstone (OnItemChange -> OnIndustryMaterials -> OnMultipleItemChange).
    let trit_deleted = InventoryItemRecord {
        item_id: 887_004,
        quantity: 900,
        ..trit_item.clone()
    };
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(trit_deleted.item_id, trit_deleted.clone());
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.db
        .tx("gh1071_delete_trit", |tx| {
            tx.snap.items.remove(&trit_deleted.item_id);
            Ok::<_, eve_db::TxError>(())
        })
        .expect("gh1071_delete_trit tx succeeds");
    let deleted = ctx.drain_notifications_for_char(char_id);
    let del_item = deleted
        .iter()
        .position(|n| n.event == "OnItemChange")
        .expect("OnItemChange tombstone emitted on deletion");
    let del_mat = deleted
        .iter()
        .position(|n| n.event == "OnIndustryMaterials")
        .expect("OnIndustryMaterials emitted on deletion");
    let del_multi = deleted
        .iter()
        .position(|n| {
            n.event == "OnMultipleItemChange"
                && matches!(
                    (&n.args[0], &n.args[1]),
                    (PyRep::List(rows), PyRep::Dict(changes))
                        if rows.len() == 1
                            && rows[0].dbrow_get("itemID") == Some(&PyRep::Integer(trit_deleted.item_id))
                            && rows[0].dbrow_get("locationID") == Some(&PyRep::Integer(6))
                            && changes.iter().any(|(k, v)| k.as_i64() == Some(9) && v.as_i64() == Some(900))
                )
        })
        .expect("OnMultipleItemChange locJunkyard tombstone emitted on deletion");
    assert!(
        del_item < del_mat && del_mat < del_multi,
        "Causal order violated on deletion (item={del_item}, mat={del_mat}, multi={del_multi})"
    );
    assert_eq!(deleted[del_mat].args[0], PyRep::Integer(monitor_id));
    assert_eq!(
        deleted[del_mat].args[1],
        PyRep::Dict(vec![
            (PyRep::Integer(34), PyRep::Integer(0)),
            (PyRep::Integer(35), PyRep::Integer(500)),
        ])
    );

    // 4. Mutation in an unmonitored scope does NOT emit OnIndustryMaterials.
    let other_cargo = InventoryItemRecord {
        item_id: 887_003,
        ..trit_cargo.clone()
    };
    ctx.db
        .tx("gh1071_other_cargo", |tx| {
            tx.snap.items.insert(other_cargo.item_id, other_cargo.clone());
            Ok::<_, eve_db::TxError>(())
        })
        .expect("gh1071_other_cargo tx succeeds");
    let unmonitored = ctx.drain_notifications_for_char(char_id);
    assert!(unmonitored.iter().any(|n| n.event == "OnMultipleItemChange"));
    assert!(unmonitored.iter().all(|n| n.event != "OnIndustryMaterials"));
}

#[test]
fn per_context_transport_session_and_notification_seq_counters_are_isolated() {
    let ctx_a = ServerContext::new();
    let ctx_b = ServerContext::new();

    assert_eq!(ctx_a.alloc_transport_session_id(), 10_000);
    assert_eq!(ctx_a.alloc_transport_session_id(), 10_001);
    assert_eq!(ctx_b.alloc_transport_session_id(), 10_000);
    assert_eq!(ctx_b.alloc_transport_session_id(), 10_001);
    assert_eq!(ctx_a.alloc_transport_session_id(), 10_002);

    assert_eq!(ctx_a.next_notification_seq_id(), 1);
    assert_eq!(ctx_a.next_notification_seq_id(), 2);
    assert_eq!(ctx_b.next_notification_seq_id(), 1);
    assert_eq!(ctx_b.next_notification_seq_id(), 2);
    assert_eq!(ctx_a.next_notification_seq_id(), 3);
}

#[test]
fn dbless_zero_seq_notifications_receive_monotonic_ids_on_enqueue_and_survive_restore() {
    use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};
    use std::collections::HashMap;

    let char_id = 90_000_001_i64;
    let pend: RankedRwLock<HashMap<i64, Vec<PendingMachoNotification>>, RANK_LEAF> =
        RankedRwLock::new(HashMap::new());
    let (tx, mut rx) = tokio::sync::broadcast::channel(8);

    let (pkt1, raw1) =
        ServerContext::build_macho_notification_packet(char_id, Some(1), "EvFirst", "charid", vec![]);
    let n1 = PendingMachoNotification::new(0, char_id, "EvFirst", "charid", vec![], pkt1, raw1, 100);
    let n2 = assemble_pending_notification(0, char_id, Some(1), "EvSecond", "charid", vec![], 200);

    push_or_stage_pending_notification(None, Some(&pend), Some(&tx), n1, None);
    push_or_stage_pending_notification(None, Some(&pend), Some(&tx), n2, None);

    let drained = pend
        .write()
        .unwrap()
        .remove(&char_id)
        .expect("two DB-less notifications enqueued");
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].seq_id, 1);
    assert_eq!(drained[1].seq_id, 2);

    let rx1 = rx.try_recv().expect("broadcast 1");
    let rx2 = rx.try_recv().expect("broadcast 2");
    assert_eq!((rx1.1.seq_id, rx2.1.seq_id), (1, 2));

    let ctx = test_ctx();
    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.restore_pending_notifications(drained.clone());
    let restored = ctx.drain_notifications_for_char(char_id);
    assert_eq!(restored.len(), 2);
    assert_eq!((restored[0].seq_id, restored[1].seq_id), (1, 2));

    // Re-restoring already-sequenced notifications still deduplicates by seq_id, while
    // raw seq_id == 0 entries receive fresh monotonic IDs without colliding.
    ctx.restore_pending_notifications(restored.clone());
    ctx.restore_pending_notifications(restored);
    assert_eq!(ctx.latest_notification_seq_for_char(char_id), 2);
    let raw_a = assemble_pending_notification(0, char_id, Some(1), "EvRawA", "charid", vec![], 300);
    let raw_b = assemble_pending_notification(0, char_id, Some(1), "EvRawB", "charid", vec![], 400);
    ctx.restore_pending_notifications(vec![raw_a, raw_b]);
    let after = ctx.drain_notifications_for_char(char_id);
    assert_eq!(after.len(), 4);
    assert_eq!(
        after.iter().map(|n| n.seq_id).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );

    // DB-less cycle notification enqueue path (`flush_target_lost_notifications`, `db_opt = None`)
    // also assigns strictly increasing non-zero seq_ids.
    let mut bp = eve_destiny::Ballpark::new(30_000_142);
    bp.ball_slim_meta.insert(
        100_000_001,
        eve_destiny::SlimItemMeta {
            char_id: Some(char_id),
            ..Default::default()
        },
    );
    bp.ball_slim_meta.insert(
        100_000_002,
        eve_destiny::SlimItemMeta {
            char_id: Some(0),
            ..Default::default()
        },
    );
    let cycle_pend: std::sync::RwLock<HashMap<i64, Vec<PendingMachoNotification>>> =
        std::sync::RwLock::new(HashMap::new());
    crate::system_actor::flush_target_lost_notifications(
        &bp,
        &[eve_destiny::DestinyEvent::OnTarget {
            mode: "lost".into(),
            source_id: 100_000_001,
            target_id: 100_000_002,
        }],
        None,
        Some(&cycle_pend),
        None,
    );
    let cycle_q = &cycle_pend.read().unwrap()[&char_id];
    assert_eq!(cycle_q.len(), 2);
    assert_eq!((cycle_q[0].seq_id, cycle_q[1].seq_id), (1, 2));
}
