//! Relocated social-layer router dispatch, canonical wire, slash role, and rate-limit tests (`#1682`).
//!
//! Exercises social RPCs (`charMgr`, `charUnboundMgr`, `corpRegistry`, `corpmgr`,
//! `fleetObjectHandler`, `fleetProxy`, `officeManager`, `skillMgr2`, `warRegistry`,
//! `warStatisticMgr`, `XmppChatMgr`, `LSC`, `accessGroupBookmarkMgr`, `slash`) through
//! [`crate::router::ServerContext`] configured with [`crate::service_layer_bundle`].

#![forbid(unsafe_code)]

use crate::router::client_wire::ClientWireSession;
use crate::router::notify_registry::all_registered_notifications;
use crate::router::notify_shape_check::check_notification_shape;
use crate::router::ServerContext;
use crate::test_helpers::test_ctx;
use eve_db::{
    CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents, VirtualServerClock, WarRecord,
    WorldRepository,
};
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

fn extract_substruct_bound_id(rep: &PyRep) -> Option<u64> {
    match rep {
        PyRep::SubStruct(inner) | PyRep::SubStream(inner) => extract_substruct_bound_id(inner),
        PyRep::Tuple(parts) => {
            if let Some(s) = parts.first().and_then(PyRep::as_str) {
                s.rsplit_once(':')
                    .and_then(|(_, right)| right.parse::<u64>().ok())
            } else if let Some(PyRep::Bytes(raw)) = parts.first() {
                std::str::from_utf8(raw)
                    .ok()?
                    .rsplit(':')
                    .next()?
                    .parse::<u64>()
                    .ok()
            } else {
                parts.first().and_then(extract_substruct_bound_id)
            }
        }
        _ => None,
    }
}

#[tokio::test]
async fn c9_typed_handlers_corp_and_fleet_emit_canonical_wire_shapes() {
    let ctx = test_ctx();
    let corp_id = 98_000_001_i64;
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        90_000_001,
        corp_id,
        "Alpha",
        "ALPH",
        false,
        u64::MAX,
        None,
    );
    eve_testkit::legal_fixture::seed_legal_corp_member(
        &ctx.db,
        90_000_002,
        corp_id,
        "Alpha",
        "ALPH",
        false,
        0,
        None,
    );
    let uid = ctx.db.with_mut_snapshot(|snap| {
        let uid = snap.characters.get(&90_000_001).unwrap().user_id;
        let gov = snap.corp_governance.entry(corp_id).or_default();
        gov.reinforce_hour = 18;
        gov.reinforce_weekday = 5;
        gov.role_audit_log
            .push((90_000_002, 90_000_001, 0, 8, 1_700_000_500));
        uid
    });
    let fleet_id = 77_000_933_i64;
    ctx.fleet_extras().lock().unwrap().adverts.insert(
        fleet_id,
        crate::router::service_runtime_state::FleetAdvertState {
            fleet_id,
            leader_id: 90_000_001,
            fleet_name: "Roam".into(),
            description: "C9 fleet advert".into(),
            solar_system_id: 30_000_142,
            invite_scope: 0,
            auto_join: true,
            min_standing: -10.0,
            min_security: -10.0,
            allowed_entities: HashSet::new(),
            _created_unix: 1_700_000_000,
        },
    );

    let mut sess = SessionState::new(93_603);
    sess.user_id = Some(uid);
    sess.character_id = Some(90_000_001);
    ctx.sync_session(&mut sess);
    sess.solar_system_id = Some(30_000_142);
    let kw = HashMap::new();

    // corpRegistry.CanLeaveCurrentCorporation -> (bool, UserError KeyVal, Dict)
    let leave = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "CanLeaveCurrentCorporation",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("CanLeaveCurrentCorporation");
    let PyRep::Tuple(leave_parts) = leave else {
        panic!("expected 3-tuple from CanLeaveCurrentCorporation");
    };
    assert_eq!(leave_parts.len(), 3);
    assert_eq!(leave_parts[0], PyRep::Bool(false));
    assert_eq!(
        leave_parts[1].dict_get("msg").and_then(PyRep::as_str),
        Some("CrpCantQuitNotInStasis")
    );
    assert_eq!(
        leave_parts[1].dict_get("__class__").and_then(PyRep::as_str),
        Some("UserError")
    );

    // corpRegistry.GetStructureReinforceDefault -> (hour, 0) or weekday
    let reinf = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "GetStructureReinforceDefault",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetStructureReinforceDefault");
    assert_eq!(
        reinf,
        PyRep::Tuple(vec![PyRep::Integer(18), PyRep::Integer(0)])
    );
    let reinf_day = ctx
        .dispatch_rpc(
            &mut sess,
            "corpRegistry",
            None,
            "GetStructureReinforceDefault",
            &[PyRep::String("weekday".into())],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetStructureReinforceDefault weekday");
    assert_eq!(reinf_day, PyRep::Integer(5));

    // corpmgr.AuditMember / GetPublicInfo / GetCorporations
    let audit = ctx
        .dispatch_rpc(
            &mut sess,
            "corpmgr",
            None,
            "AuditMember",
            &[PyRep::Integer(90_000_002)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("AuditMember");
    let PyRep::Tuple(audit_parts) = audit else {
        panic!("expected 2-tuple from AuditMember");
    };
    assert_eq!(audit_parts.len(), 2);
    assert_eq!(audit_parts[0], audit_parts[1]);
    assert!(matches!(&audit_parts[0], PyRep::Rowset { rows, .. } if rows.len() == 1));

    for method in ["GetPublicInfo", "GetCorporations"] {
        let corp_row = ctx
            .dispatch_rpc(
                &mut sess,
                "corpmgr",
                None,
                method,
                &[PyRep::Integer(1_000_035)],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .unwrap();
        assert!(
            matches!(&corp_row, PyRep::Object { type_name, .. } if type_name == "util.Row"),
            "expected util.Row from corpmgr.{method}"
        );
        assert_eq!(
            corp_row.dict_get("corporationID"),
            Some(&PyRep::Integer(1_000_035))
        );
        assert!(corp_row
            .dict_get("ceoID")
            .and_then(PyRep::as_i64)
            .is_some_and(|id| id > 0));
    }

    for method in ["GetAvailableFleetAds", "GetFleetAdsForChar"] {
        let ads_out = ctx
            .dispatch_rpc(
                &mut sess,
                "fleetProxy",
                None,
                method,
                &[],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .unwrap();
        let PyRep::Dict(entries) = ads_out else {
            panic!("expected Dict from {method}");
        };
        let (_, ad_rep) = entries
            .iter()
            .find(|(k, _)| *k == PyRep::Integer(fleet_id))
            .expect("advert present by fleetID");
        assert_eq!(ad_rep.dict_get("fleetName"), Some(&PyRep::String("Roam".into())));
        assert_eq!(ad_rep.dict_get("joinNeedsApproval"), Some(&PyRep::Bool(false)));
        assert_eq!(ad_rep.dict_get("autoJoin"), Some(&PyRep::Bool(true)));
        assert!(ad_rep.dict_get("leader").is_some());
        assert!(ad_rep.dict_get("dateCreated").is_some());
    }

    // peaceTreatyMgr.GetPeaceTreatiesForSession -> (outgoing, incoming) 2-tuple
    let peace = ctx
        .dispatch_rpc(
            &mut sess,
            "peaceTreatyMgr",
            None,
            "GetPeaceTreatiesForSession",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("GetPeaceTreatiesForSession");
    assert_eq!(
        peace,
        PyRep::Tuple(vec![PyRep::List(Vec::new()), PyRep::List(Vec::new())])
    );

    // Docked jumpCloneSvc install -> duplicate reject -> same-station CloneJump 0s cooldown -> re-board Rifter
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().insert(
            24_242,
            eve_db::TrainedSkillRecord {
                type_id: 24_242,
                level: 1,
                skill_points: 250.0,
            },
        );
    });
    let clone_res = ctx
        .dispatch_rpc(&mut sess, "jumpCloneSvc", None, "InstallCloneInStation", &[], &kw, None)
        .await
        .unwrap();
    let PyRep::KeyVal(ckv) = clone_res else {
        panic!("Expected clone KeyVal");
    };
    let jc_id = ckv.get("jumpCloneID").unwrap().as_i64().unwrap();
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "jumpCloneSvc", None, "InstallCloneInStation", &[], &kw, None)
            .await
            .unwrap_err()
            .code,
        "JumpCloneAlreadyAtStation"
    );
    let pod_id = 100_000_099_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            pod_id,
            InventoryItemRecord {
                item_id: pod_id,
                type_id: 670,
                owner_id: 90_000_001,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        let ch = snap.characters.get_mut(&90_000_001).unwrap();
        ch.active_ship_id = pod_id;
        ch.balance.0 += 10_000_000_00;
    });
    sess.ship_id = Some(pod_id);
    let cj_res = ctx
        .dispatch_rpc(&mut sess, "jumpCloneSvc", None, "CloneJump", &[PyRep::Integer(jc_id)], &kw, None)
        .await
        .unwrap();
    let PyRep::KeyVal(cj_kv) = cj_res else {
        panic!("Expected CloneJump KeyVal");
    };
    assert_eq!(cj_kv.get("cooldownSeconds"), Some(&PyRep::Integer(0)));
    assert_ne!(sess.ship_id, Some(100_000_001));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn social_direct_equals_wire_bound_dispatch_and_chat_channels() {
    let now_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let ship_id = 100_000_001_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;

    let setup_world = || -> (ServerContext, SessionState) {
        let ctx = test_ctx();
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.station_id = Some(station_id);
                ch.structure_id = None;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = ship_id;
            }
        });
        ctx.db
            .acquire_online_lock(1, 87_601, Some(char_id), true, now_unix)
            .expect("online lock char 1");
        ctx.db
            .acquire_online_lock(2, 87_602, Some(90_000_002), true, now_unix)
            .expect("online lock char 2");
        let mut sess = SessionState::new(87_601);
        sess.user_id = Some(1);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(corp_id);
        sess.corp_role = u64::MAX;
        sess.station_id = Some(station_id);
        sess.solar_system_id = Some(sys_id);
        sess.ship_id = Some(ship_id);
        sess.role = service_roles::ROLE_PLAYER_DEFAULT;
        (ctx, sess)
    };

    let (ctx_direct, mut sess_direct) = setup_world();
    let (ctx_wire, mut sess_wire) = setup_world();
    let kw = HashMap::new();

    // 1. corpRegistry direct == wire
    let direct_corp = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "GetCorporation", &[PyRep::Integer(corp_id)], &kw, None)
        .await
        .expect("direct GetCorporation");
    let wire_corp = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "GetCorporation", &[PyRep::Integer(corp_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetCorporation");
    assert_eq!(direct_corp, wire_corp);
    assert!(matches!(&direct_corp, PyRep::Object { type_name, .. } if type_name == "util.Row"));

    let upd_direct = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "UpdateTitle", &[PyRep::Integer(1), PyRep::String("Fleet Ops".into()), PyRep::Integer(256)], &kw, None)
        .await
        .expect("direct UpdateTitle");
    let upd_wire = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "UpdateTitle", &[PyRep::Integer(1), PyRep::String("Fleet Ops".into()), PyRep::Integer(256)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire UpdateTitle");
    assert_eq!(upd_direct, upd_wire);
    let direct_titles = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "GetTitles", &[], &kw, None)
        .await
        .expect("direct GetTitles");
    let wire_titles = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "GetTitles", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetTitles");
    assert_eq!(direct_titles, wire_titles);
    assert!(matches!(&direct_titles, PyRep::Dict(entries) if entries.len() == 16));

    let direct_members = ctx_direct
        .dispatch_rpc(&mut sess_direct, "corpRegistry", None, "GetMembersPaged", &[PyRep::Integer(corp_id)], &kw, None)
        .await
        .expect("direct GetMembersPaged");
    let wire_members = ctx_wire
        .dispatch_rpc(&mut sess_wire, "corpRegistry", None, "GetMembersPaged", &[PyRep::Integer(corp_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("wire GetMembersPaged");
    assert_eq!(direct_members, wire_members);

    // 2. skillMgr2.GetMySkillHandler & fleetObjectHandler.CreateFleet bound monikers
    let direct_skill = ctx_direct
        .dispatch_rpc(&mut sess_direct, "skillMgr2", None, "GetMySkillHandler", &[], &kw, None)
        .await
        .expect("direct skillMgr2.GetMySkillHandler");
    let wire_skill = ctx_wire
        .dispatch_rpc(&mut sess_wire, "skillMgr2", None, "GetMySkillHandler", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire skillMgr2.GetMySkillHandler");
    let d_skill_bid = extract_substruct_bound_id(&direct_skill).expect("direct GetMySkillHandler bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_skill_bid).is_ok());
    assert_eq!(direct_skill, ctx_direct.bound_object_wire_rep(d_skill_bid));
    let wire_skill_bid = extract_substruct_bound_id(&wire_skill).expect("wire GetMySkillHandler bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, wire_skill_bid).is_ok());
    assert_eq!(wire_skill, ctx_wire.bound_object_wire_rep(wire_skill_bid));
    assert_eq!(
        ctx_direct.bound_object_rep(d_skill_bid, None),
        ctx_direct.bound_object_rep(d_skill_bid, Some("machoNet:26000"))
    );

    let direct_fleet = ctx_direct
        .dispatch_rpc(&mut sess_direct, "fleetObjectHandler", None, "CreateFleet", &[], &kw, None)
        .await
        .expect("direct fleetObjectHandler.CreateFleet");
    let wire_fleet = ctx_wire
        .dispatch_rpc(&mut sess_wire, "fleetObjectHandler", None, "CreateFleet", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire fleetObjectHandler.CreateFleet");
    let d_fleet_bid = extract_substruct_bound_id(&direct_fleet).expect("direct CreateFleet bound ref");
    assert!(ctx_direct.verify_bound_object(&sess_direct, d_fleet_bid).is_ok());
    assert_eq!(direct_fleet, ctx_direct.bound_object_wire_rep(d_fleet_bid));
    let d_fid = sess_direct.fleet_id.expect("direct fleet_id");
    assert_eq!(
        ctx_direct
            .dispatch_rpc(&mut sess_direct, "fleetObjectHandler", Some(d_fleet_bid), "GetFleetID", &[], &kw, None)
            .await
            .expect("direct GetFleetID"),
        PyRep::Integer(d_fid)
    );
    let w_fleet_bid = extract_substruct_bound_id(&wire_fleet).expect("wire CreateFleet bound ref");
    assert!(ctx_wire.verify_bound_object(&sess_wire, w_fleet_bid).is_ok());
    assert_eq!(wire_fleet, ctx_wire.bound_object_wire_rep(w_fleet_bid));
    let w_fid = sess_wire.fleet_id.expect("wire fleet_id");
    assert_eq!(
        ctx_wire
            .dispatch_rpc(&mut sess_wire, "fleetObjectHandler", Some(w_fleet_bid), "GetFleetID", &[], &kw, Some("machoNet:26000"))
            .await
            .expect("wire GetFleetID"),
        PyRep::Integer(w_fid)
    );

    // 3. XmppChatMgr.ResyncSystemChannelAccess & CreatePlayerOwnedChannel
    let resync_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "XmppChatMgr", None, "ResyncSystemChannelAccess", &[], &kw, None)
        .await
        .expect("direct ResyncSystemChannelAccess");
    let resync_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "XmppChatMgr", None, "ResyncSystemChannelAccess", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("wire ResyncSystemChannelAccess");
    assert_eq!(resync_d, resync_w);
    assert!(matches!(
        resync_d,
        PyRep::List(ref items)
            if items.contains(&PyRep::String(format!("local_{sys_id}")))
                && items.contains(&PyRep::String(format!("corp_{corp_id}")))
                && items.iter().all(|r| matches!(r, PyRep::String(s) if !s.contains(':')))
    ));

    let poc_args = [PyRep::String("T6 Native Room".into())];
    let poc_d = ctx_direct
        .dispatch_rpc(&mut sess_direct, "XmppChatMgr", None, "CreatePlayerOwnedChannel", &poc_args, &kw, None)
        .await
        .expect("direct CreatePlayerOwnedChannel");
    let poc_w = ctx_wire
        .dispatch_rpc(&mut sess_wire, "XmppChatMgr", None, "CreatePlayerOwnedChannel", &poc_args, &kw, Some("machoNet:26000"))
        .await
        .expect("wire CreatePlayerOwnedChannel");
    assert_eq!(poc_d, PyRep::String("player_t6_native_room".into()));
    assert_eq!(poc_d, poc_w);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn social_char_and_corp_rpcs_and_notifications_wire_parity() {
    let ctx = test_ctx();
    let base_unix = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
    let char_id = 90_000_001_i64;
    let char_b = 90_000_002_i64;
    let corp_id = 98_933_701_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;

    let (uid_a, uid_b) = ctx.db.with_mut_snapshot(|snap| {
        let mut ca = snap.characters[&char_id].clone();
        ca.corporation_id = corp_id;
        ca.station_id = Some(station_id);
        ca.solar_system_id = sys_id;
        ca.balance = IskCents::from_isk(100_000);
        let uid_a = ca.user_id;
        snap.characters.insert(char_id, ca.clone());

        let uid_b = snap.characters.get(&char_b).map_or(502, |c| c.user_id);
        let mut cb = snap.characters.get(&char_b).cloned().unwrap_or(ca);
        cb.character_id = char_b;
        cb.user_id = uid_b;
        cb.name = "BookmarkPartner".into();
        cb.corporation_id = corp_id;
        cb.station_id = Some(station_id);
        cb.solar_system_id = sys_id;
        cb.balance = IskCents::from_isk(100_000);
        snap.characters.insert(char_b, cb);

        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Wire Parity Corp".into();
        corp.ticker = "WPCR".into();
        corp.ceo_id = char_id;
        corp.members = HashSet::from([char_id, char_b]);
        corp.member_roles = HashMap::from([(char_id, u64::MAX)]);
        corp.hq_station_id = Some(station_id);
        corp.set_division_balance(1, IskCents::from_isk(1_000_000));
        snap.corporations.insert(corp_id, corp);
        (uid_a, uid_b)
    });

    let mut dir_sess = SessionState::new(93_301);
    dir_sess.user_id = Some(uid_a);
    dir_sess.character_id = Some(char_id);
    dir_sess.corporation_id = Some(corp_id);
    dir_sess.solar_system_id = Some(sys_id);
    dir_sess.station_id = Some(station_id);
    dir_sess.role = service_roles::ROLE_PLAYER_DEFAULT | service_roles::ROLE_ADMIN;

    let mut wire_sess = dir_sess.clone();
    wire_sess.session_id = 93_302;
    let mut wire = ClientWireSession::from_session(&ctx, wire_sess);
    let kw = HashMap::new();

    // 1. charMgr owner notes, contacts, block, kills/losses, character info, employment records direct == wire
    for (label, body) in [("A", "short"), ("N:Tactical", "Hold")] {
        ctx.dispatch_rpc(
            &mut dir_sess,
            "charMgr",
            None,
            "AddOwnerNote",
            &[PyRep::Integer(char_id), PyRep::String(label.into()), PyRep::String(body.into())],
            &kw,
            None,
        )
        .await
        .expect("AddOwnerNote");
    }
    ctx.dispatch_rpc(
        &mut dir_sess,
        "charMgr",
        None,
        "AddContact",
        &[PyRep::Integer(90_000_002), PyRep::Real(5.0), PyRep::Bool(true)],
        &kw,
        None,
    )
    .await
    .expect("AddContact");
    let block_wire = wire
        .call_wire("charMgr", None, "BlockOwners", &[PyRep::List(vec![PyRep::Integer(90_000_003)])], &kw)
        .await;
    assert!(block_wire.marshal_errors.is_empty());
    assert_eq!(block_wire.rpc_result.expect("BlockOwners").dict_get("blockedCount"), Some(&PyRep::Integer(1)));

    for (svc, method, args) in [
        ("charMgr", "GetOwnerNoteLabels", vec![]),
        ("charMgr", "GetContactList", vec![]),
        ("charMgr", "GetRecentShipKillsAndLosses", vec![]),
        ("charUnboundMgr", "GetCharacterInfo", vec![PyRep::Integer(char_id)]),
        ("charMgr", "GetCharacterInfo", vec![PyRep::Integer(char_id)]),
        ("corporationSvc", "GetEmployementRecordAndCharacterTransfers", vec![PyRep::Integer(char_id)]),
        ("charMgr", "GetEmployementRecordAndCharacterTransfers", vec![PyRep::Integer(char_id)]),
    ] {
        let dir_rep = ctx
            .dispatch_rpc(&mut dir_sess, svc, None, method, &args, &kw, None)
            .await
            .unwrap_or_else(|e| panic!("direct {svc}.{method}: {e:?}"));
        let wire_out = wire.call_wire(svc, None, method, &args, &kw).await;
        assert!(wire_out.marshal_errors.is_empty(), "{svc}.{method} marshal_errors: {:?}", wire_out.marshal_errors);
        assert_eq!(dir_rep, wire_out.rpc_result.expect("wire rep"), "{svc}.{method} direct != wire");
    }

    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(uid_a, 93_301, Some(char_id), false, now)
        .expect("online lock A");
    ctx.db
        .acquire_online_lock(uid_b, 93_372, Some(char_b), false, now)
        .expect("online lock B");

    // 2. Social canonical notifications: OnChannelJoined, OnCorporationRecruitmentAdChanged,
    //    OnOrganizationContactsUpdated, OnSharedBookmarksFolderUpdated
    let mut sess_b = SessionState::new(93_372);
    sess_b.user_id = Some(uid_b);
    sess_b.character_id = Some(char_b);
    sess_b.corporation_id = Some(corp_id);
    sess_b.solar_system_id = Some(sys_id);
    sess_b.station_id = Some(station_id);
    sess_b.role = service_roles::ROLE_PLAYER_DEFAULT;

    ctx.drain_notifications_for_char(char_id);
    ctx.drain_notifications_for_char(char_b);

    ctx.sync_character_local_chat(char_id, None, sys_id);
    ctx.dispatch_rpc(&mut dir_sess, "LSC", None, "JoinChannel", &[PyRep::String("channel:t7b-room".into())], &kw, None)
        .await
        .expect("LSC.JoinChannel");
    ctx.dispatch_rpc(
        &mut dir_sess,
        "corpRecProxy",
        None,
        "CreateRecruitmentAd",
        &[PyRep::String("T7b Pilots".into()), PyRep::String("Canonical ad".into()), PyRep::Integer(7)],
        &kw,
        None,
    )
    .await
    .expect("CreateRecruitmentAd");
    ctx.dispatch_rpc(
        &mut dir_sess,
        "corpRegistry",
        None,
        "AddCorporateContact",
        &[PyRep::Integer(char_b), PyRep::Real(5.0), PyRep::Integer(1)],
        &kw,
        None,
    )
    .await
    .expect("AddCorporateContact");
    let mut notifs = ctx.drain_notifications_for_char(char_id);
    notifs.extend(ctx.drain_notifications_for_char(char_b));

    let sh_folder = ctx
        .dispatch_rpc(&mut dir_sess, "accessGroupBookmarkMgr", None, "AddFolder", &[PyRep::String("T7b Shared".into()), PyRep::Bool(true)], &kw, None)
        .await
        .expect("AddFolder");
    let sh_fid = sh_folder.dict_get("folderID").and_then(PyRep::as_i64).expect("folderID");
    ctx.dispatch_rpc(&mut sess_b, "accessGroupBookmarkMgr", None, "AddToKnownFolders", &[PyRep::Integer(sh_fid), PyRep::Bool(true)], &kw, None)
        .await
        .expect("AddToKnownFolders");
    ctx.dispatch_rpc(&mut dir_sess, "accessGroupBookmarkMgr", None, "UpdateFolder", &[PyRep::Integer(sh_fid), PyRep::String("T7b Shared2".into()), PyRep::String("Ops".into())], &kw, None)
        .await
        .expect("UpdateFolder");
    let sub_rep = ctx
        .dispatch_rpc(&mut dir_sess, "accessGroupBookmarkMgr", None, "CreateSubfolder", &[PyRep::Integer(sh_fid), PyRep::String("SubA".into())], &kw, None)
        .await
        .expect("CreateSubfolder");
    let sub_id = sub_rep.dict_get("subfolderID").and_then(PyRep::as_i64).expect("subfolderID");
    ctx.dispatch_rpc(&mut dir_sess, "accessGroupBookmarkMgr", None, "UpdateSubfolder", &[PyRep::Integer(sh_fid), PyRep::Integer(sub_id), PyRep::String("SubB".into())], &kw, None)
        .await
        .expect("UpdateSubfolder");
    let bm_rep = ctx
        .dispatch_rpc(
            &mut dir_sess,
            "accessGroupBookmarkMgr",
            None,
            "BookmarkStaticLocation",
            &[PyRep::Integer(i64::from(sys_id)), PyRep::Integer(sh_fid), PyRep::String("T7bSpot".into()), PyRep::String("Memo".into()), PyRep::Integer(0)],
            &kw,
            None,
        )
        .await
        .expect("BookmarkStaticLocation");
    let PyRep::Tuple(bm_tup) = bm_rep else { panic!("expected tuple from BookmarkStaticLocation"); };
    let bm_id = bm_tup[0].as_i64().expect("bookmarkID");
    assert_eq!(bm_tup[1], PyRep::Integer(i64::from(sys_id)));
    assert_eq!(bm_tup[2], PyRep::Integer(5));
    assert_eq!(bm_tup[6], PyRep::Integer(i64::from(sys_id)));
    assert_eq!(bm_tup[7], PyRep::Integer(sh_fid));
    let bm_upd_rep = ctx
        .dispatch_rpc(
            &mut dir_sess,
            "accessGroupBookmarkMgr",
            None,
            "UpdateBookmark",
            &[PyRep::Integer(bm_id), PyRep::String("T7bSpot2".into()), PyRep::String("Memo2".into()), PyRep::Integer(sh_fid)],
            &kw,
            None,
        )
        .await
        .expect("UpdateBookmark");
    assert_eq!(bm_upd_rep.dict_get("bookmarkID"), Some(&PyRep::Integer(bm_id)));
    assert_eq!(bm_upd_rep.dict_get("updated"), Some(&PyRep::Bool(true)));
    assert_eq!(bm_upd_rep.dict_get("expiryUnix"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|s| {
        let b = s.bookmarks.get(&bm_id).expect("updated bookmark in DB");
        assert_eq!(b.label, "T7bSpot2");
        assert_eq!(b.memo, "Memo2");
        assert_eq!(b.folder_id, Some(sh_fid));
    });
    ctx.dispatch_rpc(&mut dir_sess, "accessGroupBookmarkMgr", None, "DeleteBookmarks", &[PyRep::List(vec![PyRep::Integer(bm_id)])], &kw, None)
        .await
        .expect("DeleteBookmarks");
    ctx.dispatch_rpc(&mut dir_sess, "accessGroupBookmarkMgr", None, "DeleteSubfolder", &[PyRep::Integer(sh_fid), PyRep::Integer(sub_id)], &kw, None)
        .await
        .expect("DeleteSubfolder");
    ctx.drain_notifications_for_char(char_id);
    let sh_notifs = ctx.drain_notifications_for_char(char_b);
    let mut seen_bm_types = HashSet::new();
    for n in &sh_notifs {
        if n.event == "OnSharedBookmarksFolderUpdated" {
            if let Some(PyRep::List(entries)) = n.args.first() {
                for entry in entries {
                    if let PyRep::Tuple(parts) = entry {
                        if let Some(tag) = parts.get(1).and_then(|v| v.as_str()) {
                            seen_bm_types.insert(tag.to_string());
                        }
                    }
                }
            }
        }
    }
    for expected_tag in ["folderUpdated", "subfolderAdded", "subfolderUpdated", "bookmarksAdded", "bookmarksUpdated", "bookmarksRemoved", "subfolderRemoved"] {
        assert!(seen_bm_types.contains(expected_tag), "missing {expected_tag} in {seen_bm_types:?}");
    }
    notifs.extend(sh_notifs);

    let registry = all_registered_notifications();
    for ev in ["OnChannelJoined", "OnCorporationRecruitmentAdChanged", "OnOrganizationContactsUpdated", "OnSharedBookmarksFolderUpdated"] {
        let entry = registry.iter().find(|e| e.event == ev).unwrap_or_else(|| panic!("missing registry entry for {ev}"));
        let matched: Vec<_> = notifs.iter().filter(|n| n.event == ev).collect();
        assert!(!matched.is_empty(), "expected handler-emitted {ev}");
        for n in matched {
            check_notification_shape(entry, &n.args).unwrap_or_else(|e| panic!("{ev} failed notify_shape_check: {e}"));
            let recipient_uid = if n.recipient_char_id == char_id { Some(uid_a) } else { Some(uid_b) };
            let (_, re_encoded) = ServerContext::build_macho_notification_packet(
                n.recipient_char_id,
                recipient_uid,
                &n.event,
                &n.id_type,
                n.args.clone(),
            );
            assert_eq!(re_encoded, n.marshaled_packet, "{ev} wire bytes mismatch");
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn social_slash_qa_gm_role_gates_and_admin_flows() {
    let ctx = test_ctx();
    let kw = HashMap::new();

    // 1. slash.SlashCmd("/"), "/help", subrole & ROLE_QA gates
    let mut player = SessionState::new(20);
    player.user_id = Some(1);
    player.character_id = Some(90_000_001);
    player.role = service_roles::ROLE_PLAYER;
    let slash_list = ctx
        .dispatch_rpc(&mut player, "slash", None, "SlashCmd", &[PyRep::String("/".into())], &kw, None)
        .await
        .unwrap_err();
    assert_eq!(slash_list.code, "SlashError");
    assert_eq!(slash_list.message, "Commands: []");
    assert_eq!(
        ctx.dispatch_rpc(&mut player, "slash", None, "SlashCmd", &[PyRep::String("/help".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InsufficientRole"
    );

    let mut qa = SessionState::new(21);
    qa.user_id = Some(1);
    qa.character_id = Some(90_000_001);
    qa.role = service_roles::ROLE_PLAYER | service_roles::ROLE_QA;
    let qa_list = ctx
        .dispatch_rpc(&mut qa, "slash", None, "SlashCmd", &[PyRep::String("/".into())], &kw, None)
        .await
        .unwrap_err();
    assert_eq!(qa_list.code, "SlashError");
    assert_ne!(qa_list.message, "Commands: []");
    assert_eq!(
        ctx.dispatch_rpc(&mut qa, "slash", None, "SlashCmd", &[PyRep::String("/help".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InsufficientRole"
    );
    assert!(ctx
        .dispatch_rpc(&mut qa, "slash", None, "SlashCmd", &[PyRep::String("/whoami".into())], &kw, None)
        .await
        .is_ok());

    for (subrole, cmd) in [(service_roles::ROLE_SPAWN, "/spawn 606"), (service_roles::ROLE_ROLEADMIN, "/role 90000001 0")] {
        let mut sub_sess = SessionState::new(104);
        sub_sess.user_id = Some(1);
        sub_sess.character_id = Some(90_000_001);
        sub_sess.role = subrole;
        let res = ctx
            .dispatch_rpc(&mut sub_sess, "slash", None, "SlashCmd", &[PyRep::String(cmd.into())], &kw, None)
            .await;
        assert_ne!(res.as_ref().err().map(|e| e.message.starts_with("UserError: GM_InsufficientRole")), Some(true));
    }

    let mut gm = SessionState::new(22);
    gm.user_id = Some(1);
    gm.character_id = Some(90_000_001);
    gm.role = service_roles::ROLE_PLAYER | service_roles::ROLE_GML;
    let gm_help = ctx
        .dispatch_rpc(&mut gm, "slash", None, "SlashCmd", &[PyRep::String("/help".into())], &kw, None)
        .await
        .expect("ROLE_GML /help must succeed");
    assert!(gm_help.as_str().is_some_and(|s| s.contains("Available slash commands")));
    assert_eq!(
        ctx.dispatch_rpc(&mut gm, "slash", None, "SlashCmd", &[PyRep::String("/nonexistent_gm_cmd".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "UnknownSlashCommand"
    );

    // 2. Provision GM account, SelectCharacterID, and /giveisk 1000
    ctx.db.provision_gm_account("social_admin", "admin-secret", 90_000_003, "ISD Solaris");
    let mut admin_sess = SessionState::new(23);
    ctx.dispatch_rpc(
        &mut admin_sess,
        "authentication",
        None,
        "Login",
        &[PyRep::String("social_admin".into()), PyRep::String("admin-secret".into())],
        &kw,
        None,
    )
    .await
    .unwrap();
    ctx.dispatch_rpc(
        &mut admin_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_003)],
        &kw,
        None,
    )
    .await
    .unwrap();
    assert_eq!(admin_sess.race_id, Some(1));
    assert_eq!(admin_sess.bloodline_id, Some(1));
    assert_eq!(admin_sess.gender_id, Some(0));
    ctx.dispatch_rpc(
        &mut admin_sess,
        "slash",
        None,
        "SlashCmd",
        &[PyRep::String("/giveisk 1000".into())],
        &kw,
        None,
    )
    .await
    .unwrap();

    // 3. Social `warRegistry` & `charUnboundMgr` GM gates + `warStatisticMgr` & `officeManager` monikers + `corpRegistry` bind
    let char_id = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    eve_testkit::legal_fixture::seed_legal_corp_member(&ctx.db, char_id, corp_id, "Social Gates", "SGTC", true, u64::MAX, None);
    let mut sess = SessionState::new(94_501);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    ctx.sync_session(&mut sess);

    for bad_role in [0u64, service_roles::ROLE_PLAYER_DEFAULT, service_roles::ROLE_QA] {
        sess.role = bad_role;
        for (svc, method) in [
            ("warRegistry", "GMActivateDefender"),
            ("warRegistry", "GMDeactivateDefender"),
            ("warRegistry", "GMExtendAllyContract"),
            ("warRegistry", "GMJoinDefender"),
            ("warRegistry", "GMSetDeclareTime"),
            ("warRegistry", "GMSetWarFinishTime"),
            ("charUnboundMgr", "ToggleValidation"),
            ("charUnboundMgr", "GetQAStarterSystemIDs"),
        ] {
            let err = ctx.dispatch_rpc(&mut sess, svc, None, method, &[], &kw, None).await.unwrap_err();
            assert_eq!(err.code, "InsufficientRole", "{svc}.{method}");
        }
    }

    let gm_war_id = 700_910_099_i64;
    let war_own_id = 700_910_001_i64;
    let war_foreign_id = 700_910_002_i64;
    let gm_ally_corp = 98_999_001_i64;
    let rank_char_id = 90_000_777_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for (cid_corp, name, ticker, ceo) in [
            (gm_ally_corp, "GM Test Ally", "GMA", 90_999_001),
            (98_888_111, "Other Corp A", "OCA", 90_999_111),
            (98_888_222, "Other Corp B", "OCB", 90_999_222),
        ] {
            let mut c = CorporationRecord::default();
            c.corporation_id = cid_corp;
            c.name = name.into();
            c.ticker = ticker.into();
            c.ceo_id = ceo;
            snap.corporations.insert(cid_corp, c);
        }
        for (wid, agg, def) in [
            (gm_war_id, corp_id, 98_000_002),
            (war_own_id, corp_id, 98_888_111),
            (war_foreign_id, 98_888_111, 98_888_222),
        ] {
            snap.wars.insert(wid, WarRecord { war_id: wid, aggressor_corp_id: agg, defender_corp_id: def, mutual: false, started_unix: 100, active: true });
        }
        let mut rank_ch = snap.characters[&char_id].clone();
        rank_ch.character_id = rank_char_id;
        rank_ch.user_id = 777;
        rank_ch.corporation_id = corp_id;
        rank_ch.station_id = Some(60_003_760);
        rank_ch.structure_id = None;
        rank_ch.solar_system_id = 30_000_142;
        snap.characters.insert(rank_char_id, rank_ch);
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.members.insert(rank_char_id);
            corp.member_roles.insert(rank_char_id, 0);
        }
    });
    for ok_role in [service_roles::ROLE_GMH, service_roles::ROLE_GML, service_roles::ROLE_GMS, service_roles::ROLE_ADMIN] {
        sess.role = ok_role;
        let now_u = ctx.now_unix();
        let unix_to_ft = |u: u64| (u as i64 + 11_644_473_600) * 10_000_000;
        for (method, gm_args) in [
            ("GMJoinDefender", vec![PyRep::Integer(gm_war_id), PyRep::Integer(gm_ally_corp)]),
            ("GMExtendAllyContract", vec![PyRep::Integer(gm_war_id), PyRep::Integer(gm_ally_corp), PyRep::Integer(unix_to_ft(now_u + 86_400))]),
            ("GMActivateDefender", vec![PyRep::Integer(gm_war_id), PyRep::Integer(gm_ally_corp)]),
            ("GMDeactivateDefender", vec![PyRep::Integer(gm_war_id), PyRep::Integer(gm_ally_corp)]),
            ("GMSetDeclareTime", vec![PyRep::Integer(gm_war_id), PyRep::Integer(unix_to_ft(now_u.saturating_sub(1_000)))]),
            ("GMSetWarFinishTime", vec![PyRep::Integer(gm_war_id), PyRep::Integer(unix_to_ft(now_u + 14_400))]),
        ] {
            assert_eq!(ctx.dispatch_rpc(&mut sess, "warRegistry", None, method, &gm_args, &kw, None).await.expect("GM warRegistry"), PyRep::Bool(true));
        }
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "GetQAStarterSystemIDs", &[], &kw, None).await.unwrap(), PyRep::List(_)));
        assert!(matches!(ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "ToggleValidation", &[], &kw, None).await.unwrap(), PyRep::Bool(_)));
    }

    let mut rank_sess = SessionState::new(94_502);
    rank_sess.user_id = Some(777);
    rank_sess.character_id = Some(rank_char_id);
    rank_sess.corporation_id = Some(corp_id);
    rank_sess.station_id = Some(60_003_760);
    rank_sess.solar_system_id = Some(30_000_142);
    for (svc, oid) in [("warStatisticMgr", war_foreign_id), ("officeManager", 98_888_111), ("corpRegistry", 98_000_002)] {
        assert_eq!(
            ctx.dispatch_rpc(&mut rank_sess, svc, None, "MachoBindObject", &[PyRep::Integer(oid), PyRep::None], &kw, None)
                .await
                .unwrap_err()
                .code,
            "BindAuthorizationDenied",
            "{svc}({oid}) denied"
        );
    }
    sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    assert!(ctx.dispatch_rpc(&mut sess, "warStatisticMgr", None, "MachoBindObject", &[PyRep::Integer(war_own_id), PyRep::None], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "corpRegistry", None, "MachoBindObject", &[PyRep::Integer(corp_id), PyRep::None], &kw, Some("machoNet:26000")).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "officeManager", None, "MachoBindObject", &[PyRep::Integer(corp_id), PyRep::None], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut rank_sess, "officeManager", None, "MachoBindObject", &[PyRep::Integer(corp_id), PyRep::None], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut rank_sess, "officeManager", None, "MachoBindObject", &[PyRep::Integer(60_003_760), PyRep::None], &kw, None).await.is_ok());
    let mut undocked_rank_sess = rank_sess.clone();
    undocked_rank_sess.station_id = None;
    undocked_rank_sess.structure_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&rank_char_id) {
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    assert_eq!(
        ctx.dispatch_rpc(&mut undocked_rank_sess, "officeManager", None, "MachoBindObject", &[PyRep::Integer(corp_id), PyRep::None], &kw, None)
            .await
            .unwrap_err()
            .code,
        "BindAuthorizationDenied"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn social_piggyback_skills_switch_char_tidi_moveme_and_wal_notify_flows() {
    let ctx = test_ctx();
    let base = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base)));
    let char_id = 90_000_001_i64;
    let char_b = 90_000_002_i64;
    let sys_id = 30_000_142_u32;
    let kw = HashMap::new();

    // 1. Piggybacked charMgr.GetPublicInfo3 + skillMgr2.GetSkills dict conversion (direct + piggybacked)
    let mut sess = SessionState::new(9_401);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.role = service_roles::ROLE_GM_MASK;
    ctx.sync_session(&mut sess);

    let piggy_char = ctx
        .dispatch_rpc(
            &mut sess,
            "charMgr",
            None,
            "MachoBindObject",
            &[
                PyRep::Integer(char_id),
                PyRep::Tuple(vec![
                    PyRep::String("GetPublicInfo3".into()),
                    PyRep::Tuple(vec![PyRep::Integer(char_id)]),
                    PyRep::Dict(vec![(PyRep::String("flag".into()), PyRep::Integer(1))]),
                ]),
            ],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("charMgr.MachoBindObject + GetPublicInfo3");
    let PyRep::Tuple(pair) = piggy_char else { panic!("expected 2-tuple"); };
    assert!(matches!(pair[0], PyRep::SubStruct(_)));
    assert_ne!(pair[1], PyRep::None);

    let piggy_skills = ctx
        .dispatch_rpc(
            &mut sess,
            "skillMgr2",
            None,
            "MachoBindObject",
            &[
                PyRep::Tuple(vec![PyRep::Integer(char_id)]),
                PyRep::Tuple(vec![PyRep::String("GetSkills".into()), PyRep::Tuple(Vec::new()), PyRep::Dict(Vec::new())]),
            ],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("skillMgr2.MachoBindObject + GetSkills");
    let PyRep::Tuple(spair) = piggy_skills else { panic!("expected 2-tuple"); };
    assert!(matches!(spair[1], PyRep::Dict(_)));

    let skills_rep = ctx
        .dispatch_rpc(&mut sess, "skillMgr2", None, "GetSkills", &[], &kw, Some("machoNet:26000"))
        .await
        .expect("skillMgr2.GetSkills");
    let PyRep::Dict(entries) = skills_rep else { panic!("expected Dict"); };
    assert!(!entries.is_empty());
    let (_, first_kv) = &entries[0];
    assert!(first_kv.dict_get("skillLevel").is_some());
    assert!(first_kv.dict_get("skillRank").is_some());
    assert!(first_kv.dict_get("effectiveSkillLevel").is_some());

    // 2. Switching characters via SelectCharacterID + /tidi 0.50 DoSimClockRebase + notify seq filter via /giveisk
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c2) = snap.characters.get_mut(&char_b) {
            c2.user_id = 1;
        }
    });
    let mut sw_sess = SessionState::new(991);
    sw_sess.user_id = Some(1);
    sw_sess.role = service_roles::ROLE_GM_MASK;
    for target in [char_id, char_b, char_id] {
        ctx.dispatch_rpc(&mut sw_sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(target)], &kw, None)
            .await
            .unwrap();
    }
    ctx.dispatch_rpc(&mut sw_sess, "slash", None, "SlashCmd", &[PyRep::String("/".into())], &kw, None)
        .await
        .unwrap_err();

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
    });
    sess.station_id = None;
    sess.structure_id = None;
    sess.solar_system_id = Some(sys_id);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, base)
        .unwrap();
    let handle = ctx.systems.get_or_spawn(sys_id);
    handle.test_with_ballpark_mut_async(move |bp| bp.sim_unix_secs = base).await;
    ctx.advance_secs_without_sim_clock_rebase(1_119_223);
    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c2) = snap.characters.get_mut(&char_b) {
            c2.user_id = 2;
        }
    });
    ctx.db
        .acquire_online_lock(2, 9_402, Some(char_b), true, base)
        .unwrap();
    let _ = ctx.drain_notifications_for_char(char_b);
    crate::router::dispatch::maybe_emit_login_sim_clock_rebase(&ctx, char_b, sys_id);
    assert!(
        !ctx.drain_notifications_for_char(char_b)
            .iter()
            .any(|n| n.event == "DoSimClockRebase"),
        "/advancetime alone must not trigger DoSimClockRebase on login"
    );
    ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/tidi 0.50".into())], &kw, None)
        .await
        .expect("/tidi 0.50");
    let tidi_rebases: Vec<_> = ctx
        .drain_notifications_for_char(char_id)
        .into_iter()
        .filter(|n| n.event == "DoSimClockRebase")
        .collect();
    assert_eq!(tidi_rebases.len(), 1);
    ctx.advance_secs(10);
    let _ = ctx.drain_notifications_for_char(char_b);
    crate::router::dispatch::maybe_emit_login_sim_clock_rebase(&ctx, char_b, sys_id);
    let rebases: Vec<_> = ctx
        .drain_notifications_for_char(char_b)
        .into_iter()
        .filter(|n| n.event == "DoSimClockRebase")
        .collect();
    assert_eq!(rebases.len(), 1);

    ctx.notify(crate::router::NotificationTarget::Character(char_id), "OldPreSeq1", "charid", vec![]);
    let _ = sess.drain_notifications();
    sess.live_notify_listener = false;
    ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/giveisk 500".into())], &kw, None)
        .await
        .expect("/giveisk 500");
    let pushed = sess.drain_notifications();
    assert_eq!(pushed.len(), 1);
    assert_eq!(pushed[0].0, "OnAccountChange");
    sess.live_notify_listener = true;
    ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/giveisk 250".into())], &kw, None)
        .await
        .expect("/giveisk 250");
    assert!(sess.drain_notifications().is_empty());

    let pub_rep = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetPublicInfo", &[PyRep::Integer(char_id)], &kw, Some("machoNet:26000"))
        .await
        .expect("charMgr.GetPublicInfo");
    assert!(!matches!(
        &pub_rep,
        PyRep::Object { type_name, .. }
            if type_name == eve_proto::marshal::V24_CACHED_METHOD_CALL_RESULT_CLASS
                || type_name == "objectCaching.CachedMethodCallResult"
    ));

    // 3. `/moveme` from docked station & docked Upwell structure preserves departed-dock GetDirtTimestamp grace
    let st_id = 60_003_760_i64;
    let other_st_id = ctx
        .sde
        .stations
        .values()
        .find(|s| s.station_id != st_id && s.solar_system_id != 30_000_144)
        .expect("alternate station")
        .station_id;
    let ship_1 = 1_897_301_923_i64;
    let ship_2 = 1_897_147_421_i64;
    let struct_id = 1_001_896_944_936_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for sid_item in [ship_1, ship_2] {
            snap.items.insert(
                sid_item,
                InventoryItemRecord {
                    item_id: sid_item,
                    type_id: 587,
                    owner_id: char_id,
                    location_id: st_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: 98_000_001,
                solar_system_id: 30_000_144,
                name: "1DQ1-A Keepstar".into(),
                position: [12_000_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 1.0,
                armor_hp: 1.0,
                hull_hp: 1.0,
                ..Default::default()
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_1;
            ch.home_station_id = st_id;
        }
    });
    for dock_st in [st_id, other_st_id] {
        let dock_sys = ctx.sde.stations[&dock_st].solar_system_id;
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.solar_system_id = dock_sys;
                ch.station_id = Some(dock_st);
                ch.structure_id = None;
            }
            if let Some(ship) = snap.items.get_mut(&ship_1) {
                ship.location_id = dock_st;
            }
        });
        sess.solar_system_id = Some(dock_sys);
        sess.station_id = Some(dock_st);
        sess.structure_id = None;
        sess.ship_id = Some(ship_1);
        ctx.invalidate_bound_objects_for_session_transition(char_id, dock_sys, Some(dock_st), "dock");
        ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/moveme 30000144".into())], &kw, Some("machoNet:26000"))
            .await
            .expect("/moveme 30000144");
        assert!(sess.station_id.is_none());
        let dirt = ctx
            .dispatch_rpc(
                &mut sess,
                "ship",
                None,
                "MachoBindObject",
                &[
                    PyRep::Tuple(vec![PyRep::Integer(dock_st), PyRep::Integer(15)]),
                    PyRep::Tuple(vec![PyRep::String("GetDirtTimestamp".into()), PyRep::Tuple(vec![PyRep::Integer(ship_1)]), PyRep::Dict(Vec::new())]),
                ],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .expect("departed station GetDirtTimestamp");
        let PyRep::Tuple(items) = dirt else { panic!("tuple"); };
        assert!(items[1].as_i64().is_some());
        assert_eq!(
            ctx.dispatch_rpc(
                &mut sess,
                "ship",
                None,
                "MachoBindObject",
                &[
                    PyRep::Tuple(vec![PyRep::Integer(dock_st), PyRep::Integer(15)]),
                    PyRep::Tuple(vec![PyRep::String("Board".into()), PyRep::Tuple(vec![PyRep::Integer(ship_2)]), PyRep::Dict(Vec::new())]),
                ],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .unwrap_err()
            .code,
            "BindAuthorizationDenied"
        );
    }

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = 30_000_144;
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
        }
        for id in [ship_1, ship_2] {
            if let Some(ship) = snap.items.get_mut(&id) {
                ship.location_id = struct_id;
                ship.flag = InventoryFlag::Hangar;
            }
        }
    });
    sess.solar_system_id = Some(30_000_144);
    sess.station_id = None;
    sess.structure_id = Some(struct_id);
    ctx.invalidate_bound_objects_for_session_transition(char_id, 30_000_144, Some(struct_id), "dock");
    let pre_inv = ctx
        .dispatch_rpc(&mut sess, "invbroker", None, "MachoBindObject", &[PyRep::Integer(struct_id), PyRep::None], &kw, Some("machoNet:26000"))
        .await
        .expect("bind structure invbroker");
    let PyRep::Tuple(inv_parts) = pre_inv else { panic!("tuple"); };
    let pre_inv_bid = extract_substruct_bound_id(&inv_parts[0]).expect("bound id");
    ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/moveme 30000142".into())], &kw, Some("machoNet:26000"))
        .await
        .expect("/moveme 30000142 from Upwell");
    assert!(sess.structure_id.is_none());
    assert!(ctx.dispatch_rpc(&mut sess, "machoNet", Some(pre_inv_bid), "GetSelfInvItem", &[], &kw, Some("machoNet:26000")).await.is_ok());

    // 4. SQLite WAL rollback on corpRegistry.SetCorpWelcomeMail + slash /giveisk + rate-bucket SelectCharacterID
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    let wal_db = std::env::temp_dir().join(format!("evomu_social_wal_{}_{}.sqlite", std::process::id(), nanos));
    let wal_repo = WorldRepository::open_sqlite(&wal_db).expect("sqlite");
    let wal_ctx = ServerContext::with_sde_and_repository(Arc::clone(&ctx.sde), Arc::new(wal_repo))
        .with_service_layer_bundle(crate::service_layer_bundle());
    let mut ch_seed = ctx.db.get_character(char_id).unwrap();
    let initial_bal = ch_seed.balance;
    ch_seed.corporation_id = 98_000_001;
    let wal_uid = ch_seed.user_id;
    let wal_acct = ctx.db.with_snapshot(|s| s.accounts.values().find(|a| a.user_id == wal_uid).cloned());
    wal_ctx.db.with_mut_snapshot(|snap| {
        if let Some(a) = wal_acct {
            snap.accounts.insert(a.username.clone(), a);
        }
        snap.characters.insert(char_id, ch_seed);
        let mut corp = CorporationRecord::default();
        corp.corporation_id = 98_000_001;
        corp.name = "WAL Corp".into();
        corp.ticker = "WALC".into();
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        corp.member_roles.insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(98_000_001, corp);
    });
    wal_ctx.db.acquire_online_lock(wal_uid, 94_199, Some(char_id), true, wal_ctx.now_unix()).expect("wal lock");
    let mut wal_sess = SessionState::new(94_199);
    wal_sess.user_id = Some(wal_uid);
    wal_sess.character_id = Some(char_id);
    wal_sess.corporation_id = Some(98_000_001);
    wal_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    wal_sess.role = service_roles::ROLE_GM_MASK;
    wal_ctx.notify(crate::router::NotificationTarget::Character(char_id), "PreWalRetained", "charid", vec![]);
    wal_ctx.db.set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
    assert_eq!(
        wal_ctx.dispatch_rpc(&mut wal_sess, "corpRegistry", None, "SetCorpWelcomeMail", &[PyRep::String("hi".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "PersistenceFailure"
    );
    assert!(!wal_ctx.db.with_snapshot(|s| s.corp_governance.contains_key(&98_000_001)));
    wal_ctx.db.set_fault_plan_for_test(eve_db::TxFaultPlan::FailAtCommit);
    assert_eq!(
        wal_ctx.dispatch_rpc(&mut wal_sess, "slash", None, "SlashCmd", &[PyRep::String("/giveisk 999".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "PersistenceFailure"
    );
    assert_eq!(wal_ctx.db.with_snapshot(|s| s.characters[&char_id].balance), initial_bal);
    let retained = wal_ctx.pending_notifications.read().unwrap();
    let retained_evs: Vec<&str> = retained.get(&char_id).map(|v| v.iter().map(|n| n.event.as_str()).collect()).unwrap_or_default();
    assert_eq!(retained_evs, vec!["PreWalRetained"]);
    drop(retained);
    drop(wal_ctx);
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", wal_db.display()));
    }

    // 5. charUnboundMgr.SelectCharacterID charges standard rate bucket and rejects when empty
    let mut select_spam = SessionState::new(9_402);
    ctx.dispatch_rpc(&mut select_spam, "authentication", None, "Login", &[PyRep::String("demo".into()), PyRep::String("demo-secret".into())], &kw, None)
        .await
        .expect("Login");
    ctx.dispatch_rpc(&mut select_spam, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw, None)
        .await
        .expect("SelectCharacterID");
    for _ in 0..10 {
        ctx.dispatch_rpc(&mut select_spam, "machoNet", None, "GetTime", &[], &kw, None).await.expect("bootstrap");
    }
    ctx.dispatch_rpc(&mut select_spam, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw, None)
        .await
        .expect("repeat SelectCharacterID");

    let ctx_std = test_ctx();
    let mut empty_std = SessionState::new(9_405);
    empty_std.user_id = Some(1);
    empty_std.character_id = Some(char_id);
    empty_std.role = service_roles::ROLE_PLAYER;
    let mut saw_rate_limited = false;
    for _ in 0..1000 {
        match ctx_std.dispatch_rpc(&mut empty_std, "account", None, "GetCashBalance", &[], &kw, None).await {
            Ok(_) => {}
            Err(err) if err.code == "RateLimited" => {
                saw_rate_limited = true;
                break;
            }
            Err(err) => panic!("unexpected error draining standard bucket: {err:?}"),
        }
    }
    assert!(saw_rate_limited, "standard RPC bucket must eventually trip RateLimited");
    assert_eq!(
        ctx_std.dispatch_rpc(&mut empty_std, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw, None)
            .await
            .unwrap_err()
            .code,
        "RateLimited"
    );
}
