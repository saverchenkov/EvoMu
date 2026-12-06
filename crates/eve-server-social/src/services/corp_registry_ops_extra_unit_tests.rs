//! Extra branch-coverage and mutation-killing unit tests for `corp_registry_ops.rs`.

#![forbid(unsafe_code)]

use crate::router::{BoundObjectEntry, ServerContext};
use crate::test_helpers::PyRepTestExt;
use crate::test_helpers::{
    make_fighter_ctx_and_session, make_fighter_item,
};
use crate::services::corp_registry_ops::*;
use eve_db::{
    CorporationRecord, FleetMemberRecord, FleetRecord, FleetRole, InventoryFlag,
    IskCents,
};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use std::collections::HashMap;

pub(super) fn call_corp_reg(
    ctx: &ServerContext,
    sess: &mut SessionState,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let kw = HashMap::new();
    handle(ctx, sess, "corpRegistry", method, args, &kw)
        .expect("corpRegistry method handled")
}

pub(super) fn setup_ctx() -> (ServerContext, SessionState, i64, i64, i64, i64) {
    let (ctx, mut sess, ceo_id, ship_id, _sys_id) = make_fighter_ctx_and_session();
    let corp_id = 98_000_050_i64;
    let member_id = 90_000_002_i64;
    let station_id = 60_003_760_i64;
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(station_id);
    sess.corp_role = u64::MAX;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&ceo_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(station_id);
        }
        if let Some(ch) = snap.characters.get_mut(&member_id) {
            ch.corporation_id = corp_id;
            ch.station_id = Some(station_id);
        }
        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp_id;
            __corp.name = "Vanguard Logistics Corp".into();
            __corp.ticker = "VGLC".into();
            __corp.ceo_id = ceo_id;
            __corp.members = [ceo_id, member_id].into_iter().collect();
            __corp.member_roles = [(ceo_id, u64::MAX), (member_id, 0)].into_iter().collect();
            __corp.hq_station_id = Some(station_id);
            __corp.set_division_balance(1, IskCents::from_isk(50_000_000));
            __corp };
        corp.ensure_wallet_divisions();
        snap.corporations.insert(corp_id, corp);
    });
    (ctx, sess, ceo_id, member_id, corp_id, ship_id)
}

#[tokio::test]
async fn command_burst_dogma_activate_and_invbroker_hangar_branches() {
    let (ctx, mut sess, ceo_id, member_id, corp_id, _ship_id) = setup_ctx();
    let kw = HashMap::new();

    // corporationSvc.GetEmploymentRecord delegates to fleet_social::handle
    let emp = handle_corp_hangar_invbroker(
        &ctx,
        &mut sess,
        None,
        "corporationSvc",
        "GetEmploymentRecord",
        &[PyRep::Integer(ceo_id)],
        &kw,
    )
    .await;
    assert!(emp.is_some());

    // Command burst fallback when session.fleet_id is set and ship_id = 0 (no ship fitting)
    let burst_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 1770)
        .map(|t| t.type_id)
        .unwrap_or(42_526);
    let mod_id = 940_001_i64;
    let charge_id = 940_002_i64;
    let fake_ship_id = 940_003_i64;
    let wingmate_ship = 940_004_i64;
    let fleet_id = 8001_i64;
    let sys_id = sess.solar_system_id.unwrap_or(30_000_142);

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            mod_id,
            make_fighter_item(
                mod_id,
                burst_type_id,
                ceo_id,
                fake_ship_id,
                InventoryFlag::HiSlot0,
                1,
            ),
        );
        snap.items.insert(
            charge_id,
            make_fighter_item(
                charge_id,
                42_832,
                ceo_id,
                fake_ship_id,
                InventoryFlag::HiSlot0,
                100,
            ),
        );
        if let Some(m) = snap.characters.get_mut(&member_id) {
            m.solar_system_id = sys_id;
            m.station_id = None;
            m.active_ship_id = wingmate_ship;
        }
        let mut fl = FleetRecord {
            fleet_id,
            boss_id: ceo_id,
            ..Default::default()
        };
        fl.members.push(ceo_id);
        fl.members.push(member_id);
        fl.member_details.insert(
            ceo_id,
            FleetMemberRecord {
                character_id: ceo_id,
                role: FleetRole::FleetCommander,
                wing_id: None,
                squad_id: None,
                takes_fleet_warp: true,
                accepts_regroup: true,
                accepts_conduit_jumps: true,
                job: 2,
                role_name: "FC".into(),
                join_time_unix: 1000,
            },
        );
        fl.member_details.insert(
            member_id,
            FleetMemberRecord {
                character_id: member_id,
                role: FleetRole::SquadMember,
                wing_id: None,
                squad_id: None,
                takes_fleet_warp: true,
                accepts_regroup: true,
                accepts_conduit_jumps: true,
                job: 0,
                role_name: "Member".into(),
                join_time_unix: 1000,
            },
        );
        snap.fleets.insert(fleet_id, fl);
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball(Ball {
            id: fake_ship_id,
            type_id: 587,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys_h
        .spawn_ball(Ball {
            id: wingmate_ship,
            type_id: 587,
            position: glam::DVec3::new(5_000.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut burst_sess = sess.clone();
    burst_sess.fleet_id = Some(fleet_id);
    burst_sess.ship_id = Some(0);
    let docked_err = handle_corp_hangar_invbroker(
        &ctx,
        &mut burst_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(mod_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(docked_err.code, "ShipDocked");

    burst_sess.station_id = None;
    burst_sess.structure_id = None;
    let no_ship_err = handle_corp_hangar_invbroker(
        &ctx,
        &mut burst_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(mod_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(no_ship_err.code, "NoActiveShip");

    burst_sess.ship_id = Some(fake_ship_id);
    let burst_res = handle_corp_hangar_invbroker(
        &ctx,
        &mut burst_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(mod_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(burst_res.dict_get("active"), Some(&PyRep::Bool(true)));
    assert_eq!(
        burst_res
            .dict_get("affectedMemberIDs")
            .and_then(|v| v.as_list())
            .map(|l| l.len()),
        Some(2)
    );

    // Adversarial `#477` cases: offline, unfitted, contract-locked, foreign, and missing in-space ball.
    ctx.db.with_mut_snapshot(|s| {
        s.module_online_states.insert(mod_id, false);
    });
    assert_eq!(handle_corp_hangar_invbroker(&ctx, &mut burst_sess, None, "dogmaIM", "Activate", &[PyRep::Integer(mod_id)], &kw).await.unwrap().unwrap_err().code, "ModuleOffline");
    ctx.db.with_mut_snapshot(|s| {
        s.module_online_states.insert(mod_id, true);
        s.items.get_mut(&mod_id).unwrap().flag = InventoryFlag::Hangar;
    });
    assert_eq!(handle_corp_hangar_invbroker(&ctx, &mut burst_sess, None, "dogmaIM", "Activate", &[PyRep::Integer(mod_id)], &kw).await.unwrap().unwrap_err().code, "ModuleNotFitted");
    ctx.db.with_mut_snapshot(|s| {
        s.items.get_mut(&mod_id).unwrap().flag = InventoryFlag::HiSlot0;
        s.contracts.insert(
            77_901,
            eve_db::ContractRecord {
                contract_id: 77_901,
                issuer_id: ceo_id,
                status: "Outstanding".into(),
                item_ids: vec![mod_id],
                ..Default::default()
            },
        );
    });
    assert_eq!(handle_corp_hangar_invbroker(&ctx, &mut burst_sess, None, "dogmaIM", "Activate", &[PyRep::Integer(mod_id)], &kw).await.unwrap().unwrap_err().code, "ModuleNotFitted");
    ctx.db.with_mut_snapshot(|s| {
        s.contracts.remove(&77_901);
        s.items.get_mut(&mod_id).unwrap().owner_id = member_id;
    });
    assert_eq!(handle_corp_hangar_invbroker(&ctx, &mut burst_sess, None, "dogmaIM", "Activate", &[PyRep::Integer(mod_id)], &kw).await.unwrap().unwrap_err().code, "ModuleNotOwnedByShip");
    ctx.db.with_mut_snapshot(|s| s.items.get_mut(&mod_id).unwrap().owner_id = ceo_id);
    let _ = sys_h.remove_ball(fake_ship_id).await;
    assert_eq!(handle_corp_hangar_invbroker(&ctx, &mut burst_sess, None, "dogmaIM", "Activate", &[PyRep::Integer(mod_id)], &kw).await.unwrap().unwrap_err().code, "ShipNotInSpace");

    // invbroker.List error branches: InvalidLocation and BoundObjectOwnershipViolation
    let mut no_loc_sess = sess.clone();
    no_loc_sess.station_id = None;
    no_loc_sess.structure_id = None;
    no_loc_sess.ship_id = None;
    let mut flag_kw = HashMap::new();
    flag_kw.insert("flag".into(), PyRep::Integer(116));
    let no_loc_err = handle_corp_hangar_invbroker(
        &ctx,
        &mut no_loc_sess,
        None,
        "invbroker",
        "List",
        &[],
        &flag_kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(no_loc_err.code, "InvalidLocation");

    let bound_other_station = BoundObjectEntry::new(
        1,
        sess.session_id,
        sess.user_id.unwrap_or(1),
        ceo_id,
        "invbroker".into(),
        60_003_761,
        "oid".into(),
        1,
    );
    let viol_err = handle_corp_hangar_invbroker(
        &ctx,
        &mut sess,
        Some(&bound_other_station),
        "invbroker",
        "List",
        &[PyRep::Integer(116)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(viol_err.code, "BoundObjectOwnershipViolation");

    // Seed BPC, singleton, and named items in division 1 (flag 116)
    let station_id = sess.station_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let mut bpc = make_fighter_item(940_010, 34, corp_id, station_id, InventoryFlag::CorpSAG1, 1);
        bpc.is_blueprint_copy = true;
        bpc.singleton = true;
        snap.items.insert(940_010, bpc);
        snap.item_custom_names.insert(940_010, "CustomBPC".into());
    });
    let listed = handle_corp_hangar_invbroker(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "List",
        &[],
        &flag_kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(listed, PyRep::ObjectEx { .. }));
}

fn make_session_with_role(
    char_id: i64,
    corp_id: i64,
    sys_id: u32,
    ship_id: Option<i64>,
    structure_id: Option<i64>,
    role: u64,
) -> SessionState {
    let mut s = SessionState::new(720);
    s.user_id = Some(char_id as u64);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s.ship_id = ship_id;
    s.structure_id = structure_id;
    s.corp_role = role;
    s
}

#[test]
fn sync_character_session_probe_is_non_destructive_and_tracks_db_alliance() {
    use crate::services::structure_control_ops::sync_character_session;
    use std::collections::{HashMap, HashSet};

    let ctx = crate::test_helpers::test_ctx();
    let (corp_id, ceo_id, char_id, ally_a, ally_b, old_ship, new_ship) = (
        98_777_901_i64,
        90_777_900_i64,
        90_777_901_i64,
        99_777_901_i64,
        99_777_902_i64,
        9_800_901_i64,
        72_901_i64,
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(corp_id, {
            let mut c = CorporationRecord::default();
            (
                c.corporation_id,
                c.name,
                c.ticker,
                c.ceo_id,
                c.alliance_id,
                c.members,
                c.member_roles,
            ) = (
                corp_id,
                "AuthzSyncCorp".into(),
                "AZS".into(),
                ceo_id,
                Some(ally_a),
                HashSet::from([ceo_id, char_id]),
                HashMap::from([(ceo_id, u64::MAX), (char_id, 0)]),
            );
            c
        });
        for aid in [ally_a, ally_b] {
            snap.alliances.insert(
                aid,
                eve_db::AllianceRecord {
                    alliance_id: aid,
                    executor_corp_id: corp_id,
                    ..Default::default()
                },
            );
        }
        snap.set_corporation_alliance(corp_id, Some(ally_a));
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        (
            ch.character_id,
            ch.corporation_id,
            ch.alliance_id,
            ch.active_ship_id,
            ch.station_id,
            ch.structure_id,
            ch.solar_system_id,
            ch.war_faction_id,
        ) = (
            char_id,
            corp_id,
            Some(ally_a),
            new_ship,
            Some(60_003_760),
            None,
            30_000_142,
            None,
        );
        snap.characters.insert(char_id, ch);
        let mut fw = crate::services::fw_enlistment::load_store(snap);
        fw.forced_war_faction_sync.insert(char_id, Some(500_004));
        if let Ok(json) = serde_json::to_string(&fw) {
            snap.item_custom_names
                .insert(crate::services::fw_enlistment::FW_ENLISTMENT_STORE_KEY, json);
        }
    });
    crate::services::fleet_social::fleet_social_persistence::queue_forced_corp_sync(
        &ctx,
        char_id,
        corp_id,
        Some(ally_a),
        0,
    );
    ctx.social_extras()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forced_session_ship_sync
        .insert(char_id, (old_ship, Some(new_ship)));
    let mut real_sess = make_session_with_role(
        char_id,
        corp_id,
        30_000_142,
        Some(old_ship),
        None,
        eve_db::corp_roles::ROLE_DIRECTOR,
    );
    // Throwaway macho probe runs first and must NOT drain pending forced sync state.
    let mut probe = real_sess.clone();
    sync_character_session(&ctx, &mut probe);
    assert_eq!(
        (
            probe.corp_role,
            probe.alliance_id,
            probe.war_faction_id,
            probe.ship_id
        ),
        (0, Some(ally_a), Some(500_004), Some(new_ship))
    );
    sync_character_session(&ctx, &mut real_sess);
    assert_eq!(
        (
            real_sess.corp_role,
            real_sess.alliance_id,
            real_sess.war_faction_id,
            real_sess.ship_id
        ),
        (0, Some(ally_a), Some(500_004), Some(new_ship))
    );
    // AUTHZ-80: alliance change & clearing propagate even with stale forced_session_corp_sync baseline.
    ctx.db.with_mut_snapshot(|snap| {
        snap.set_corporation_alliance(corp_id, Some(ally_b));
        snap.characters.get_mut(&char_id).unwrap().alliance_id = Some(ally_b);
    });
    sync_character_session(&ctx, &mut real_sess);
    assert_eq!(real_sess.alliance_id, Some(ally_b));
    ctx.db.with_mut_snapshot(|snap| {
        snap.set_corporation_alliance(corp_id, None);
    });
    sync_character_session(&ctx, &mut real_sess);
    assert_eq!(real_sess.alliance_id, None);
}

#[test]
fn bf01_bf02_forced_fw_and_ship_sync_converge_across_direct_enlistment_leave_ship_and_relogin() {
    use crate::services::structure_control_ops::sync_character_session;

    let ctx = crate::test_helpers::test_ctx();
    let (sid, restored_ship) = (1_000_891_100_i64, 9_881_201_i64);
    let (char_id, corp_id, uid) = ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        let (cid, corp, uid) = (
            ch.character_id,
            ch.corporation_id,
            if ch.user_id == 0 { 1 } else { ch.user_id },
        );
        (
            ch.user_id,
            ch.station_id,
            ch.structure_id,
            ch.solar_system_id,
            ch.war_faction_id,
            ch.active_ship_id,
        ) = (
            uid,
            Some(60_003_760),
            None,
            30_000_142,
            None,
            restored_ship,
        );
        snap.characters.insert(cid, ch);
        (cid, corp, uid)
    });
    crate::services::fw_enlistment::queue_forced_war_faction_sync(&ctx, char_id, None);
    ctx.social_extras()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forced_session_ship_sync
        .insert(char_id, (sid, Some(restored_ship)));
    let mut sess = make_session_with_role(char_id, corp_id, 30_000_142, None, Some(60_003_760), 0);
    sync_character_session(&ctx, &mut sess);
    assert_eq!((sess.war_faction_id, sess.ship_id), (None, Some(restored_ship)));
    // Out-of-band DB change between queue_forced_war_faction_sync and first sync must converge to DB.
    crate::services::fw_enlistment::queue_forced_war_faction_sync(&ctx, char_id, Some(500_001));
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().war_faction_id = Some(500_002);
    });
    sync_character_session(&ctx, &mut sess);
    assert_eq!(sess.war_faction_id, Some(500_002));
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().war_faction_id = None;
    });
    // BF-01: CreateMyDirectEnlistment & RemoveMyDirectEnlistment must survive sync_character_session.
    crate::services::fw_enlistment::handle(
        &ctx,
        &mut sess,
        "fwCharacterEnlistmentMgr",
        "CreateMyDirectEnlistment",
        &[eve_proto::PyRep::Integer(500_001)],
    )
    .unwrap()
    .expect("CreateMyDirectEnlistment succeeds");
    sync_character_session(&ctx, &mut sess);
    assert_eq!(sess.war_faction_id, Some(500_001));
    crate::services::fw_enlistment::queue_forced_war_faction_sync(&ctx, char_id, Some(500_001));
    sync_character_session(&ctx, &mut sess);
    crate::services::fw_enlistment::handle(
        &ctx,
        &mut sess,
        "fwCharacterEnlistmentMgr",
        "RemoveMyDirectEnlistment",
        &[],
    )
    .unwrap()
    .expect("RemoveMyDirectEnlistment succeeds");
    sync_character_session(&ctx, &mut sess);
    assert_eq!(sess.war_faction_id, None);
    // BF-02: LeaveShip / active_ship_id == 0 and SelectCharacterID must never resurrect restored_ship.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().active_ship_id = 0;
    });
    sess.ship_id = None;
    sync_character_session(&ctx, &mut sess);
    assert_eq!(sess.ship_id, None);
    ctx.social_extras()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forced_session_ship_sync
        .insert(char_id, (sid, Some(restored_ship)));
    let mut relogin = SessionState {
        session_id: sess.session_id + 1,
        user_id: Some(uid),
        ..Default::default()
    };
    let _ = ctx
        .db
        .acquire_online_lock(uid, relogin.session_id, None, true, ctx.now_unix());
    let kw = HashMap::new();
    crate::services::character_skills::character_gm_tools::handle_char_unbound(
        &ctx,
        &mut relogin,
        "charUnboundMgr",
        "SelectCharacterID",
        &[eve_proto::PyRep::Integer(char_id)],
        &kw,
    )
    .unwrap()
    .expect("SelectCharacterID succeeds");
    assert_eq!(relogin.ship_id, None);
    assert!(!ctx
        .social_extras()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .forced_session_ship_sync
        .contains_key(&char_id));
}

#[tokio::test]
async fn ceo_session_corp_role_stays_max_across_follow_up_sync_after_select_found_and_transfer() {
    use crate::services::structure_control_ops::sync_character_session;
    use eve_db::IskCents;

    let ctx = crate::test_helpers::test_ctx();
    let char_id = 90_000_001_i64;
    let kw = HashMap::new();

    // 1. SelectCharacterID sets wire u64::MAX for CEO even with empty corp.member_roles, and follow-up RPC preserves u64::MAX.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = 98_000_001;
        }
        if let Some(corp) = snap.corporations.get_mut(&98_000_001) {
            corp.members.insert(char_id);
            corp.member_roles.clear();
        }
    });
    let mut sess = SessionState::new(77_501);
    sess.user_id = Some(1);
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[eve_proto::PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");
    assert_eq!(sess.corp_role, u64::MAX);

    let before_sync = sess.clone();
    sync_character_session(&ctx, &mut sess);
    assert_eq!(sess.corp_role, u64::MAX);
    assert!(
        !before_sync.compute_diff(&sess).contains_key("corprole"),
        "follow-up session sync after SelectCharacterID must not emit corprole diff for CEO"
    );

    // 2. AddCorporation + follow-up sync preserves CEO u64::MAX without member_roles persistence.
    let mut founder_sess = SessionState::new(77_502);
    founder_sess.user_id = Some(2);
    let founder_id = 90_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&founder_id) {
            ch.balance = IskCents::from_isk(50_000_000);
            ch.station_id = Some(60_003_760);
        }
        snap.skills.entry(founder_id).or_default().insert(
            3363,
            eve_db::TrainedSkillRecord {
                type_id: 3363,
                level: 1,
                skill_points: 256_000.0,
            },
        );
    });
    ctx.dispatch_rpc(
        &mut founder_sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[eve_proto::PyRep::Integer(founder_id)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID founder");
    crate::services::space_destiny::clear_session_change_timer(&ctx, founder_id);
    let created = ctx
        .dispatch_rpc(
            &mut founder_sess,
            "corpRegistry",
            None,
            "AddCorporation",
            &[
                eve_proto::PyRep::String("WireRole Corp".into()),
                eve_proto::PyRep::String("WIRE".into()),
                eve_proto::PyRep::Real(0.05),
            ],
            &kw,
            None,
        )
        .await
        .expect("AddCorporation");
    let new_corp_id = created
        .dict_get("corporationID")
        .and_then(|v| v.as_i64())
        .expect("corporationID");
    assert_eq!(founder_sess.corp_role, u64::MAX);

    let before_founder_sync = founder_sess.clone();
    sync_character_session(&ctx, &mut founder_sess);
    assert_eq!(founder_sess.corp_role, u64::MAX);
    assert!(!before_founder_sync
        .compute_diff(&founder_sess)
        .contains_key("corprole"));

    // 3. transfer_ceo_in_snap + emit_matured_corp_grants preserves CEO wire role u64::MAX across forced sync.
    let member_id = 90_888_123_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.get(&founder_id).unwrap().clone();
        ch.character_id = member_id;
        ch.user_id = 88_123;
        ch.corporation_id = new_corp_id;
        snap.characters.insert(member_id, ch);
        if let Some(corp) = snap.corporations.get_mut(&new_corp_id) {
            corp.members.insert(member_id);
        }
        eve_db::corp_actor::transfer_ceo_in_snap(snap, new_corp_id, founder_id, member_id, true);
    });
    crate::services::fleet_social::fleet_social_corps::emit_matured_corp_grants(
        &ctx,
        new_corp_id,
        vec![crate::services::fleet_social::fleet_social_corps::MaturedCorpGrant {
            character_id: member_id,
            old_roles: 0,
            new_roles: eve_db::corp_roles::ROLE_DIRECTOR,
            old_roles_at_hq: 0,
            new_roles_at_hq: 0,
            old_roles_at_base: 0,
            new_roles_at_base: 0,
            old_roles_at_other: 0,
            new_roles_at_other: 0,
        }],
    );
    let mut new_ceo_sess = SessionState::new(77_503);
    new_ceo_sess.user_id = Some(88_123);
    new_ceo_sess.character_id = Some(member_id);
    new_ceo_sess.corporation_id = Some(new_corp_id);
    new_ceo_sess.corp_role = u64::MAX;
    sync_character_session(&ctx, &mut new_ceo_sess);
    assert_eq!(new_ceo_sess.corp_role, u64::MAX);
}
