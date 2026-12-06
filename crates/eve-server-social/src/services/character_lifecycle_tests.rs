//! Unit tests for `character_lifecycle` (`charUnboundMgr` and `charMgr`).

#![forbid(unsafe_code)]

use super::*;
use crate::test_helpers::{
    auth_session, test_ctx, PyRepTestExt,
};
use eve_db::{
    corp_roles, ContractRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    KillmailRecord, MarketOrderRecord,
};
use eve_proto::PyRep;
use std::collections::{HashMap, HashSet};

#[test]
fn char_unbound_mgr_prepare_cancel_delete_bloodline_and_gender() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let mut sess = auth_session(uid, cid, corp_id, 30_000_142);
    let kw = HashMap::new();

    assert!(doomheim_corp_id(&ctx).is_some());
    assert_eq!(unix_to_filetime(0), 116_444_736_000_000_000);

    // GetNumCharacters, GetQAStarterSystemIDs, ToggleValidation
    let num_rep = handle(&ctx, &mut sess, "charUnboundMgr", "GetNumCharacters", &[], &kw)
        .unwrap()
        .unwrap();
    assert!(matches!(num_rep, PyRep::Tuple(_)));
    for bad_role in [0u64, eve_machonet::service_roles::ROLE_QA] {
        sess.role = bad_role;
        assert_eq!(
            handle(&ctx, &mut sess, "charUnboundMgr", "GetQAStarterSystemIDs", &[], &kw)
                .unwrap()
                .unwrap_err()
                .code,
            "InsufficientRole"
        );
        assert_eq!(
            handle(&ctx, &mut sess, "charUnboundMgr", "ToggleValidation", &[], &kw)
                .unwrap()
                .unwrap_err()
                .code,
            "InsufficientRole"
        );
    }
    sess.role = eve_machonet::service_roles::ROLE_GMH;
    let qa_sys = handle(&ctx, &mut sess, "charUnboundMgr", "GetQAStarterSystemIDs", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(qa_sys.as_list().map(|l| l.len()), Some(4));
    assert_eq!(
        handle(&ctx, &mut sess, "charUnboundMgr", "ToggleValidation", &[], &kw)
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    sess.role = 0;

    // UpdateCharacterGender & UpdateCharacterBloodline
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "UpdateCharacterGender",
            &[PyRep::Integer(cid), PyRep::Integer(1)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(sess.gender_id, Some(1));
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "UpdateCharacterBloodline",
            &[PyRep::Integer(cid), PyRep::Integer(999_999)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidBloodline"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.cluster_and_runtime.resculpt_pending.insert(cid);
    });
    let ch_race = ctx.db.with_snapshot(|s| s.characters[&cid].race_id);
    let valid_bl = *ctx.sde.bloodlines.iter().find(|(_, b)| b.race_id == ch_race).unwrap().0;
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "UpdateCharacterBloodline",
            &[PyRep::Integer(cid), PyRep::Integer(valid_bl as i64)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(sess.bloodline_id, Some(valid_bl));
    assert_eq!(sess.race_id, Some(ch_race));

    // Updating another character's gender while active on a different character must not leak into session.
    let mut other_char_sess = auth_session(uid, 90_000_002, corp_id, 30_000_142);
    assert_eq!(
        handle(
            &ctx,
            &mut other_char_sess,
            "charUnboundMgr",
            "UpdateCharacterGender",
            &[PyRep::Integer(cid), PyRep::Integer(0)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(other_char_sess.gender_id, None);
    assert_eq!(ctx.db.with_snapshot(|s| s.characters[&cid].gender), 0);

    // Seed a sacrificial character on account 1 in a player corporation with an office, market order, and contract
    let sac_cid = 90_888_001_i64;
    let player_corp = 98_888_001_i64;
    let station_id = 60_003_760_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.get(&cid).unwrap().clone();
        ch.character_id = sac_cid;
        ch.user_id = uid;
        ch.name = "BiomassTarget".into();
        ch.corporation_id = player_corp;
        ch.station_id = Some(station_id);
        ch.home_station_id = station_id;
        ch.balance = IskCents(100_000_00);
        snap.characters.insert(sac_cid, ch);

        let mut members = HashSet::new();
        members.insert(cid);
        members.insert(sac_cid);
        snap.corporations.insert(
            player_corp,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = player_corp;
                __corp.name = "TestPlayerCorp".into();
                __corp.ceo_id = sac_cid;
                __corp.members = members;
                __corp },
        );
        // Corp office at station_id (type 27)
        snap.items.insert(
            910_001,
            InventoryItemRecord {
                item_id: 910_001,
                type_id: 27,
                owner_id: player_corp,
                location_id: station_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        // Personal asset & market order & contract
        snap.items.insert(
            910_002,
            InventoryItemRecord {
                item_id: 910_002,
                type_id: 34,
                owner_id: sac_cid,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 500,
                ..Default::default()
            },
        );
        snap.market_orders.insert(
            910_003,
            MarketOrderRecord {
                order_id: 910_003,
                owner_id: sac_cid,
                station_id,
                region_id: 10_000_002,
                type_id: 34,
                is_bid: true,
                price: IskCents(500),
                vol_entered: 100,
                vol_remaining: 100,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents(50_000_00),
            },
        );
        snap.contracts.insert(
            910_004,
            ContractRecord {
                contract_id: 910_004,
                issuer_id: sac_cid,
                status: "Outstanding".into(),
                reward: IskCents(25_000_00),
                start_station_id: station_id,
                ..Default::default()
            },
        );
    });

    // CEO cannot prepare for delete
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "PrepareCharacterForDelete",
            &[PyRep::Integer(sac_cid)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CannotDeleteCorpCEO"
    );

    // Transfer CEO to cid
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&player_corp).unwrap().ceo_id = cid;
    });

    // Prepare, verify SelectCharacterID is locked, cancel, re-prepare, verify timer check, then delete
    let prep_rep = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "PrepareCharacterForDelete",
        &[PyRep::Integer(sac_cid)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert!(prep_rep.as_i64().unwrap() > 0);
    assert!(ctx.db.with_snapshot(|s| is_character_delete_pending(s, sac_cid)));
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "SelectCharacterID",
            &[PyRep::Integer(sac_cid)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CharacterLocked"
    );
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "DeleteCharacter",
            &[PyRep::Integer(sac_cid)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "DeleteTimerNotExpired"
    );

    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "CancelCharacterDeletePrepare",
            &[PyRep::Integer(sac_cid)],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "DeleteCharacter",
            &[PyRep::Integer(sac_cid)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "DeleteNotPrepared"
    );

    // Set prepared timestamp in the past and execute DeleteCharacter
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_store(snap);
        st.delete_prepared_unix.insert(sac_cid, 1);
        save_store(snap, &st);
    });
    let del_rep = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(sac_cid)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(del_rep.dict_get("deleted"), Some(&PyRep::Bool(true)));

    let doomheim = doomheim_corp_id(&ctx).unwrap();
    ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&sac_cid).unwrap();
        assert_eq!(ch.user_id, 0);
        assert_eq!(ch.corporation_id, doomheim);
        assert_eq!(ch.balance.0, 0);
        // Asset 910_002 transferred to player_corp
        assert_eq!(snap.items.get(&910_002).unwrap().owner_id, player_corp);
        // Corp division 1 received 100k + 50k escrow + 25k reward = 175k ISK
        assert_eq!(
            snap.corporations
                .get(&player_corp)
                .unwrap()
                .division_balance(1)
                .0,
            175_000_00
        );
    });
}

#[test]
fn char_mgr_queries_roles_kills_activity_and_cohorts() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let other_cid = 90_000_002_i64;
    let corp_id = 98_000_001_i64;
    let mut sess = auth_session(uid, cid, corp_id, 30_000_142);
    let kw = HashMap::new();

    assert!(
        handle(&ctx, &mut sess, "charMgr", "GetCharacterCreationDate", &[], &kw)
            .unwrap()
            .unwrap()
            .as_i64()
            .unwrap()
            > 0
    );
    let hs = handle(&ctx, &mut sess, "charMgr", "GetHomeStationRow", &[], &kw)
        .unwrap()
        .unwrap();
    assert!(hs.dict_get("stationID").is_some());

    let orgs = handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetOrganizationInfoForCharacters",
        &[PyRep::List(vec![PyRep::Integer(cid), PyRep::Integer(other_cid)])],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(orgs.as_dict().map(|d| d.len()), Some(2));

    // GetPrivateInfoOnCorpChange: own char succeeds, other char denied unless Director/Personnel Manager
    assert!(
        handle(&ctx, &mut sess, "charMgr", "GetPrivateInfoOnCorpChange", &[], &kw)
            .unwrap()
            .is_ok()
    );
    assert!(handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetPrivateInfoOnCorpChange",
        &[PyRep::Integer(other_cid)],
        &kw,
    )
    .unwrap()
    .is_err());

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(c1) = snap.characters.get_mut(&cid) {
            c1.corporation_id = corp_id;
        }
        if let Some(c2) = snap.characters.get_mut(&other_cid) {
            c2.corporation_id = corp_id;
        }
        snap.corporations
            .entry(corp_id)
            .or_insert_with(|| { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp })
            .member_roles
            .insert(cid, corp_roles::ROLE_DIRECTOR);
        snap.killmails.insert(
            7001,
            KillmailRecord {
                kill_id: 7001,
                victim_character_id: cid,
                attacker_character_id: other_cid,
                solar_system_id: 30_000_142,
                killed_unix: 1_700_000_000,
                ..Default::default()
            },
        );
    });

    assert!(handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetPrivateInfoOnCorpChange",
        &[PyRep::Integer(other_cid)],
        &kw,
    )
    .unwrap()
    .is_ok());

    let pub_info = handle(&ctx, &mut sess, "charMgr", "GetPublicInfo", &[PyRep::Integer(cid)], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(pub_info.dict_get("characterID"), Some(&PyRep::Integer(cid)));

    let kills = handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetRecentShipKillsAndLosses",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(kills.row_count(), Some(1));
    if let PyRep::Rowset { columns, rows } = &kills {
        assert_eq!(rows[0].len(), columns.len());
        assert_eq!(
            rows[0][3],
            PyRep::Integer(unix_to_filetime(1_700_000_000))
        );
        for required in [
            "warID",
            "iskLost",
            "iskDestroyed",
            "bountyClaimed",
            "loyaltyPoints",
            "killRightSupplied",
        ] {
            let idx = columns
                .iter()
                .position(|c| c == required)
                .unwrap_or_else(|| panic!("missing KillReportWnd column {required}"));
            assert_eq!(rows[0][idx], PyRep::None);
        }
    } else {
        panic!("expected Rowset from GetRecentShipKillsAndLosses");
    }

    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "charMgr",
            "SetActivityStatus",
            &[PyRep::String("active".into())],
            &kw,
        )
        .unwrap()
        .unwrap(),
        PyRep::None
    );

    assert!(
        handle(&ctx, &mut sess, "charMgr", "GetCohortsForCharacter", &[], &kw)
            .unwrap()
            .is_ok()
    );
    assert!(handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetCohortsForCharacter",
        &[PyRep::Integer(other_cid)],
        &kw,
    )
    .unwrap()
    .is_err());
}

#[test]
fn char_unbound_mgr_toggle_validation_persists_per_user_state() {
    let ctx = test_ctx();
    let mut sess = auth_session(42, 90_000_001, 98_000_001, 30_000_142);
    let kw = HashMap::new();

    sess.role = eve_machonet::service_roles::ROLE_GML;
    let first = handle(&ctx, &mut sess, "charUnboundMgr", "ToggleValidation", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(first, PyRep::Bool(true));

    let second = handle(&ctx, &mut sess, "charUnboundMgr", "ToggleValidation", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(second, PyRep::Bool(false));

    let third = handle(&ctx, &mut sess, "charUnboundMgr", "ToggleValidation", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(third, PyRep::Bool(true));

    let persisted = ctx.db.with_snapshot(|s| {
        load_store(s)
            .validation_toggled_by_user
            .get(&42)
            .copied()
    });
    assert_eq!(persisted, Some(true));
}

#[test]
fn biomass_prepare_blocked_when_ship_keyed_self_destruct_active() {
    let ctx = test_ctx();
    let char_id = 90_000_002_i64;
    let ship_id = 990_001_001_i64;
    let mut sess = auth_session(1, char_id, 98_000_001, 30_000_142);
    let now_u = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.user_id = 1;
            ch.station_id = Some(60_003_760);
            ch.structure_id = None;
        }
        snap.sp6_lifecycle.self_destructs.insert(
            ship_id,
            eve_db::SelfDestructPersistedEntry {
                ship_id,
                char_id,
                solar_system_id: 30_000_142,
                started_unix: now_u,
                detonate_at_unix: now_u + 120,
                sim_remaining_secs: None,
            },
        );
    });

    let err = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "PrepareCharacterForDelete",
        &[PyRep::Integer(char_id)],
        &HashMap::new(),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, "CharacterInSpace");

    ctx.db.with_mut_snapshot(|snap| {
        let test_corp_id = 98_777_123_i64;
        let ceo_id = 90_777_001_i64;
        let dir_id = 90_777_002_i64;
        let pm_id = 90_777_003_i64;
        let member_id = 90_777_004_i64;
        assert!(!super::has_corp_director_or_personnel_manager_role(
            snap, ceo_id, test_corp_id
        ));
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = test_corp_id;
        corp.name = "RoleCheckCorp".into();
        corp.ticker = "RLCK".into();
        corp.ceo_id = ceo_id;
        corp.members = [ceo_id, dir_id, pm_id].into_iter().collect();
        corp.member_roles
            .insert(dir_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(test_corp_id, corp);
        snap.corp_role_assignments.insert(
            (test_corp_id, pm_id),
            eve_db::CorpMemberRoleAssignment {
                character_id: pm_id,
                roles: eve_db::corp_roles::ROLE_PERSONNEL_MANAGER,
                ..Default::default()
            },
        );
        assert!(super::has_corp_director_or_personnel_manager_role(
            snap, ceo_id, test_corp_id
        ));
        assert!(super::has_corp_director_or_personnel_manager_role(
            snap, dir_id, test_corp_id
        ));
        assert!(super::has_corp_director_or_personnel_manager_role(
            snap, pm_id, test_corp_id
        ));
        assert!(!super::has_corp_director_or_personnel_manager_role(
            snap, member_id, test_corp_id
        ));
    });
}

#[test]
fn char_mgr_combat_log_resolves_war_id_and_isk_values() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let victim_cid = 90_000_001_i64;
    let attacker_cid = 90_000_002_i64;
    let agg_corp = 98_100_001_i64;
    let def_corp = 98_100_002_i64;
    let ally_corp = 98_100_003_i64;
    let other_corp = 98_100_004_i64;
    let mut sess = auth_session(uid, victim_cid, def_corp, 30_000_142);
    let kw = HashMap::new();

    let (priced_tid, unit_price) = ctx
        .sde
        .types
        .iter()
        .find(|(_, t)| t.base_price >= 1_000.0)
        .map(|(&tid, t)| (tid, t.base_price))
        .expect("SDE has at least one type with positive base_price");
    let total_val = unit_price * 4.0;

    let t0 = 1_000_u64;
    let eff = t0 + crate::domain::wars::WAR_TIMER_SECS;
    ctx.db.with_mut_snapshot(|snap| {
        // Active war 701: agg_corp vs def_corp (declared at t0 -> active combat from eff)
        snap.wars.insert(
            701,
            eve_db::WarRecord {
                war_id: 701,
                aggressor_corp_id: agg_corp,
                defender_corp_id: def_corp,
                mutual: false,
                started_unix: t0,
                active: true,
            },
        );
        // Accepted defender ally effective at eff
        snap.war_state.negotiations.push(eve_db::PersistedWarNegotiation {
            id: 1,
            war_id: 701,
            from_corp: ally_corp,
            kind: eve_db::PersistedNegKind::Ally,
            isk: IskCents::from_isk(0),
            message: String::new(),
            status: eve_db::PersistedNegStatus::Accepted,
            effective_unix: Some(eff),
            expires_unix: None,
        });
        // Finished war 702: agg_corp vs other_corp (ended at eff + 200)
        snap.wars.insert(
            702,
            eve_db::WarRecord {
                war_id: 702,
                aggressor_corp_id: agg_corp,
                defender_corp_id: other_corp,
                mutual: false,
                started_unix: t0,
                active: false,
            },
        );
        snap.war_state.wars.insert(
            702,
            eve_db::PersistedWarMeta {
                finish_at_unix: Some(eff + 200),
                ..Default::default()
            },
        );

        // Kill 1 (ts eff + 1_000): victim in def_corp vs attacker in agg_corp -> warID 701, dropped qty 1 -> iskDestroyed = 3x unit_price
        snap.killmails.insert(
            990_001,
            KillmailRecord {
                kill_id: 990_001,
                victim_character_id: victim_cid,
                attacker_character_id: attacker_cid,
                solar_system_id: 30_000_142,
                ship_type_id: 587,
                total_value_isk: total_val,
                killed_unix: eff + 1_000,
                victim_corp_id: def_corp,
                attacker_corp_id: agg_corp,
                ..Default::default()
            },
        );
        snap.combat_crimewatch_state.detailed_killmails.insert(
            990_001,
            eve_db::DetailedKillmail {
                kill_id: 990_001,
                kill_time_unix: eff + 1_000,
                solar_system_id: 30_000_142,
                victim_character_id: victim_cid,
                victim_corporation_id: def_corp,
                victim_ship_type_id: 587,
                dropped_items: vec![eve_db::KillmailItemEntry {
                    type_id: priced_tid,
                    flag: 5,
                    qty_dropped: 1,
                    qty_destroyed: 0,
                    singleton: false,
                }],
                total_value_isk: total_val,
                ..Default::default()
            },
        );

        // Kill 2 (ts eff + 800): accepted ally (ally_corp) killed agg_corp -> warID 701, no DetailedKillmail -> iskDestroyed None
        snap.killmails.insert(
            990_002,
            KillmailRecord {
                kill_id: 990_002,
                victim_character_id: attacker_cid,
                attacker_character_id: victim_cid,
                solar_system_id: 30_000_142,
                ship_type_id: 588,
                total_value_isk: 500_000.0,
                killed_unix: eff + 800,
                victim_corp_id: agg_corp,
                attacker_corp_id: ally_corp,
                ..Default::default()
            },
        );

        // Kill 3 (ts eff + 400): after war 702 finish_at_unix (eff + 200) -> warID None
        snap.killmails.insert(
            990_003,
            KillmailRecord {
                kill_id: 990_003,
                victim_character_id: victim_cid,
                attacker_character_id: attacker_cid,
                solar_system_id: 30_000_142,
                ship_type_id: 589,
                total_value_isk: 0.0,
                killed_unix: eff + 400,
                victim_corp_id: other_corp,
                attacker_corp_id: agg_corp,
                ..Default::default()
            },
        );

        // Kill 4 (ts eff - 1): during 24h warmup of war 701 -> warID None
        snap.killmails.insert(
            990_004,
            KillmailRecord {
                kill_id: 990_004,
                victim_character_id: victim_cid,
                attacker_character_id: attacker_cid,
                solar_system_id: 30_000_142,
                ship_type_id: 589,
                total_value_isk: 0.0,
                killed_unix: eff - 1,
                victim_corp_id: def_corp,
                attacker_corp_id: agg_corp,
                ..Default::default()
            },
        );
    });

    let rep = handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetRecentShipKillsAndLosses",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::Rowset { columns, rows } = rep else {
        panic!("expected Rowset");
    };
    let col = |name: &str| columns.iter().position(|c| c == name).expect(name);
    let kid_i = col("killID");
    let war_i = col("warID");
    let lost_i = col("iskLost");
    let dest_i = col("iskDestroyed");
    let bounty_i = col("bountyClaimed");
    let lp_i = col("loyaltyPoints");
    let kr_i = col("killRightSupplied");

    assert_eq!(rows.len(), 4);
    // Most recent first: 990_001 (ts eff + 1_000)
    assert_eq!(rows[0][kid_i], PyRep::Integer(990_001));
    assert_eq!(rows[0][war_i], PyRep::Integer(701));
    assert_eq!(rows[0][lost_i], PyRep::Real(total_val));
    assert_eq!(rows[0][dest_i], PyRep::Real(total_val - unit_price));
    assert_eq!(rows[0][bounty_i], PyRep::None);
    assert_eq!(rows[0][lp_i], PyRep::None);
    assert_eq!(rows[0][kr_i], PyRep::None);

    // 990_002 (ts eff + 800): accepted ally kill in war 701, no detailed killmail breakdown
    assert_eq!(rows[1][kid_i], PyRep::Integer(990_002));
    assert_eq!(rows[1][war_i], PyRep::Integer(701));
    assert_eq!(rows[1][lost_i], PyRep::Real(500_000.0));
    assert_eq!(rows[1][dest_i], PyRep::None);

    // 990_003 (ts eff + 400): after war 702 finished at eff + 200, zero iskLost
    assert_eq!(rows[2][kid_i], PyRep::Integer(990_003));
    assert_eq!(rows[2][war_i], PyRep::None);
    assert_eq!(rows[2][lost_i], PyRep::None);
    assert_eq!(rows[2][dest_i], PyRep::None);

    // 990_004 (ts eff - 1): within 24h warmup of war 701 -> warID None
    assert_eq!(rows[3][kid_i], PyRep::Integer(990_004));
    assert_eq!(rows[3][war_i], PyRep::None);
}

#[test]
fn char_unbound_mgr_gm_gates_deny_player_and_qa_without_mutation() {
    use eve_machonet::service_roles::{
        ROLE_ADMIN, ROLE_GMH, ROLE_GML, ROLE_GMS, ROLE_PLAYER_DEFAULT, ROLE_QA,
    };

    let ctx = test_ctx();
    let mut sess = auth_session(88, 90_000_001, 98_000_001, 30_000_142);
    let kw = HashMap::new();
    let before = ctx.db.snapshot_tables();

    let expected_err_code = "InsufficientRole";
    for bad_role in [0u64, ROLE_PLAYER_DEFAULT, ROLE_QA] {
        sess.role = bad_role;
        for method in ["GetQAStarterSystemIDs", "ToggleValidation"] {
            let err = handle(&ctx, &mut sess, "charUnboundMgr", method, &[], &kw)
                .unwrap()
                .expect_err(&format!("charUnboundMgr.{method} must reject role {bad_role:#x}"));
            assert_eq!(err.code, expected_err_code);
        }
    }
    assert_eq!(ctx.db.snapshot_tables(), before);
    let stored_before = ctx
        .db
        .with_snapshot(|s| load_store(s).validation_toggled_by_user.get(&88).copied());
    assert_eq!(stored_before, None);

    for ok_role in [ROLE_GMH, ROLE_GML, ROLE_GMS, ROLE_ADMIN] {
        sess.role = ok_role;
        let systems = handle(&ctx, &mut sess, "charUnboundMgr", "GetQAStarterSystemIDs", &[], &kw)
            .unwrap()
            .unwrap();
        assert_eq!(systems.as_list().map(|l| l.len()), Some(4));
        assert!(matches!(
            handle(&ctx, &mut sess, "charUnboundMgr", "ToggleValidation", &[], &kw)
                .unwrap()
                .unwrap(),
            PyRep::Bool(_)
        ));
    }
}

#[test]
fn char_mgr_combat_log_excludes_expired_ally_kills() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let victim_cid = 90_000_001_i64;
    let attacker_cid = 90_000_002_i64;
    let agg_corp = 98_110_001_i64;
    let def_corp = 98_110_002_i64;
    let ally_corp = 98_110_003_i64;
    let mut sess = auth_session(uid, victim_cid, ally_corp, 30_000_142);
    let kw = HashMap::new();

    let t0 = 1_000_u64;
    let eff = t0 + crate::domain::wars::WAR_TIMER_SECS;
    let exp = eff + 600;
    ctx.db.with_mut_snapshot(|snap| {
        snap.wars.insert(
            705,
            eve_db::WarRecord {
                war_id: 705,
                aggressor_corp_id: agg_corp,
                defender_corp_id: def_corp,
                mutual: false,
                started_unix: t0,
                active: true,
            },
        );
        snap.war_state.negotiations.push(eve_db::PersistedWarNegotiation {
            id: 51,
            war_id: 705,
            from_corp: ally_corp,
            kind: eve_db::PersistedNegKind::Ally,
            isk: eve_db::IskCents::from_isk(0),
            message: String::new(),
            status: eve_db::PersistedNegStatus::Accepted,
            effective_unix: Some(eff),
            expires_unix: Some(exp),
        });

        for (kill_id, killed_unix) in [
            (990_101_i64, eff - 1),
            (990_102_i64, exp - 1),
            (990_103_i64, exp),
            (990_104_i64, exp + 50),
        ] {
            snap.killmails.insert(
                kill_id,
                KillmailRecord {
                    kill_id,
                    victim_character_id: victim_cid,
                    attacker_character_id: attacker_cid,
                    solar_system_id: 30_000_142,
                    ship_type_id: 587,
                    total_value_isk: 250_000.0,
                    killed_unix,
                    victim_corp_id: ally_corp,
                    attacker_corp_id: agg_corp,
                    ..Default::default()
                },
            );
        }
    });

    let rep = handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetRecentShipKillsAndLosses",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::Rowset { columns, rows } = rep else {
        panic!("expected Rowset");
    };
    let col = |name: &str| columns.iter().position(|c| c == name).expect(name);
    let kid_i = col("killID");
    let war_i = col("warID");

    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][kid_i], PyRep::Integer(990_104));
    assert_eq!(rows[0][war_i], PyRep::None);
    assert_eq!(rows[1][kid_i], PyRep::Integer(990_103));
    assert_eq!(rows[1][war_i], PyRep::None);
    assert_eq!(rows[2][kid_i], PyRep::Integer(990_102));
    assert_eq!(rows[2][war_i], PyRep::Integer(705));
    assert_eq!(rows[3][kid_i], PyRep::Integer(990_101));
    assert_eq!(rows[3][war_i], PyRep::None);
}

#[test]
fn char_mgr_combat_log_matches_alliance_war_and_alliance_ally_windows() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let victim_cid = 90_100_001_i64;
    let attacker_cid = 90_100_002_i64;
    let agg_alliance = 99_110_001_i64;
    let def_alliance = 99_110_002_i64;
    let ally_alliance = 99_110_003_i64;
    let agg_corp = 98_110_011_i64;
    let def_corp = 98_110_012_i64;
    let ally_corp = 98_110_013_i64;
    let mut sess = auth_session(uid, victim_cid, ally_corp, 30_000_142);
    let kw = HashMap::new();

    let t0 = 1_000_u64;
    let eff = t0 + crate::domain::wars::WAR_TIMER_SECS;
    let exp = eff + 600;
    ctx.db.with_mut_snapshot(|snap| {
        for (cid, aid) in [
            (agg_corp, agg_alliance),
            (def_corp, def_alliance),
            (ally_corp, ally_alliance),
        ] {
            let mut c = eve_db::CorporationRecord::default();
            c.corporation_id = cid;
            snap.corporations.insert(cid, c);
            snap.alliances.insert(
                aid,
                eve_db::AllianceRecord {
                    alliance_id: aid,
                    executor_corp_id: cid,
                    member_corp_ids: [cid].into_iter().collect(),
                    ..Default::default()
                },
            );
            snap.set_corporation_alliance(cid, Some(aid));
        }
        snap.wars.insert(
            706,
            eve_db::WarRecord {
                war_id: 706,
                aggressor_corp_id: agg_alliance,
                defender_corp_id: def_alliance,
                mutual: false,
                started_unix: t0,
                active: true,
            },
        );
        snap.war_state.negotiations.push(eve_db::PersistedWarNegotiation {
            id: 52,
            war_id: 706,
            from_corp: ally_alliance,
            kind: eve_db::PersistedNegKind::Ally,
            isk: eve_db::IskCents::from_isk(0),
            message: String::new(),
            status: eve_db::PersistedNegStatus::Accepted,
            effective_unix: Some(eff),
            expires_unix: Some(exp),
        });

        // Alliance ally kills before eff (`None`), inside [eff, exp) (`Some(706)`), at/after exp (`None`),
        // plus core defender-alliance vs aggressor-alliance kill (`Some(706)`).
        for (kill_id, killed_unix, vc, va, ac, aa) in [
            (990_201_i64, eff - 1, ally_corp, Some(ally_alliance), agg_corp, Some(agg_alliance)),
            (990_202_i64, exp - 1, ally_corp, Some(ally_alliance), agg_corp, Some(agg_alliance)),
            (990_203_i64, exp, ally_corp, Some(ally_alliance), agg_corp, Some(agg_alliance)),
            (990_204_i64, eff + 10, def_corp, Some(def_alliance), agg_corp, Some(agg_alliance)),
        ] {
            snap.killmails.insert(
                kill_id,
                KillmailRecord {
                    kill_id,
                    victim_character_id: victim_cid,
                    attacker_character_id: attacker_cid,
                    solar_system_id: 30_000_142,
                    ship_type_id: 587,
                    total_value_isk: 250_000.0,
                    killed_unix,
                    victim_corp_id: vc,
                    victim_alliance_id: va,
                    attacker_corp_id: ac,
                    attacker_alliance_id: aa,
                    affiliations_stamped: false,
                },
            );
        }
    });

    let rep = handle(
        &ctx,
        &mut sess,
        "charMgr",
        "GetRecentShipKillsAndLosses",
        &[],
        &kw,
    )
    .unwrap()
    .unwrap();
    let PyRep::Rowset { columns, rows } = rep else {
        panic!("expected Rowset");
    };
    let col = |name: &str| columns.iter().position(|c| c == name).expect(name);
    let kid_i = col("killID");
    let war_i = col("warID");

    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0][kid_i], PyRep::Integer(990_203));
    assert_eq!(rows[0][war_i], PyRep::None);
    assert_eq!(rows[1][kid_i], PyRep::Integer(990_202));
    assert_eq!(rows[1][war_i], PyRep::Integer(706));
    assert_eq!(rows[2][kid_i], PyRep::Integer(990_204));
    assert_eq!(rows[2][war_i], PyRep::Integer(706));
    assert_eq!(rows[3][kid_i], PyRep::Integer(990_201));
    assert_eq!(rows[3][war_i], PyRep::None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_character_removes_ship_via_system_actor_and_aborts_when_actor_closed() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let cid = 90_000_001_i64;
    let corp_id = 98_000_001_i64;
    let sys1_id = 30_000_142_u32;
    let sys2_id = ctx
        .sde
        .solar_systems
        .keys()
        .copied()
        .find(|&sid| sid != sys1_id)
        .expect("secondary solar system");
    let station_id = 60_003_760_i64;
    let sac_cid1 = 90_889_001_i64;
    let sac_ship1 = 91_889_001_i64;
    let sac_cid2 = 90_889_002_i64;
    let sac_ship2 = 91_889_002_i64;
    let other_ship = 91_889_003_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        for (char_id, ship_id, name, prep_ts) in [
            (sac_cid1, sac_ship1, "BiomassActorOk", 1_u64),
            (sac_cid2, sac_ship2, "BiomassActorErr", 1_u64),
        ] {
            let mut ch = snap.characters.get(&cid).unwrap().clone();
            ch.character_id = char_id;
            ch.user_id = uid;
            ch.name = name.into();
            ch.solar_system_id = sys1_id;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.home_station_id = station_id;
            ch.active_ship_id = ship_id;
            ch.balance = IskCents(0);
            snap.characters.insert(char_id, ch);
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
                    ..Default::default()
                },
            );
            let mut st = load_store(snap);
            st.delete_prepared_unix.insert(char_id, prep_ts);
            save_store(snap, &st);
        }
    });

    let sys1 = ctx.systems.get_or_spawn(sys1_id);
    let sys2 = ctx.systems.get_or_spawn(sys2_id);
    for (sys, ball_id) in [(&sys1, sac_ship1), (&sys1, sac_ship2), (&sys2, other_ship)] {
        sys.spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ball_id,
                type_id: 587,
                position: glam::DVec3::ZERO,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 2.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 1.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState::default(),
        )
        .await
        .expect("spawn test ship ball");
    }
    assert!(sys1.view().contains_ball(sac_ship1));
    assert!(sys1.view().contains_ball(sac_ship2));
    assert!(sys2.view().contains_ball(other_ship));

    // 1. Healthy actor removes `sac_ship1` from `sys1` without disturbing unrelated `sys2`.
    let mut sess = auth_session(uid, cid, corp_id, sys1_id);
    let del_rep = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(sac_cid1)],
        &kw,
    )
    .unwrap()
    .expect("DeleteCharacter should succeed with live actor");
    assert_eq!(del_rep.dict_get("deleted"), Some(&PyRep::Bool(true)));
    assert!(!sys1.view().contains_ball(sac_ship1));
    assert!(!sys1.view().combat_states.contains_key(&sac_ship1));
    assert!(sys2.view().contains_ball(other_ship));

    // 2. Live actor dropping the `RemoveBall` reply fails explicitly (`DestinyQueryFailed`) before DB commit.
    sys1.panic_next_command_for_test
        .store(true, std::sync::atomic::Ordering::Release);
    let del_err = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(sac_cid2)],
        &kw,
    )
    .unwrap()
    .expect_err("DeleteCharacter must abort when RemoveBall actor reply fails");
    assert_eq!(del_err.code, "DestinyQueryFailed");
    assert!(del_err.client_error.is_some());
    assert!(sys1.view().contains_ball(sac_ship2));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters.get(&sac_cid2).unwrap().user_id, uid);
        assert!(load_store(snap).delete_prepared_unix.contains_key(&sac_cid2));
    });
}

#[test]
fn indexed_biomass_lock_chain_and_delete_character_zero_item_walks() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let keeper_cid = 90_000_001_i64;
    let sac_transfer_cid = 90_889_001_i64;
    let sac_destroy_cid = 90_889_002_i64;
    let other_cid = 90_889_099_i64;
    let corp_with_office = 98_889_001_i64;
    let corp_no_office = 98_889_002_i64;
    let station_office = 60_003_760_i64;
    let station_other = 60_003_761_i64;

    let locked_root = 919_001_i64;
    let locked_mid = 919_002_i64;
    let locked_leaf = 919_003_i64;
    let contract_box = 919_004_i64;
    let contract_leaf = 919_005_i64;
    let office_asset = 919_006_i64;
    let off_office_asset = 919_007_i64;
    let destroy_unlocked = 919_008_i64;
    let destroy_locked = 919_009_i64;
    let unrelated_item = 919_099_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let base_ch = snap
            .characters
            .get(&keeper_cid)
            .cloned()
            .expect("seed keeper character");
        for (cid, label, corp_id) in [
            (sac_transfer_cid, "BioTransfer", corp_with_office),
            (sac_destroy_cid, "BioDestroy", corp_no_office),
            (other_cid, "BioObserver", 1_000_009_i64),
        ] {
            let mut ch = base_ch.clone();
            ch.character_id = cid;
            ch.user_id = if cid == other_cid { 999 } else { uid };
            ch.name = label.into();
            ch.corporation_id = corp_id;
            ch.station_id = Some(station_office);
            ch.structure_id = None;
            ch.home_station_id = station_office;
            ch.active_ship_id = 0;
            snap.characters.insert(cid, ch);
        }

        let mut c1 = CorporationRecord::default();
        c1.corporation_id = corp_with_office;
        c1.name = "OfficeCorp".into();
        c1.ceo_id = keeper_cid;
        c1.members = HashSet::from([keeper_cid, sac_transfer_cid]);
        snap.corporations.insert(corp_with_office, c1);

        let mut c2 = CorporationRecord::default();
        c2.corporation_id = corp_no_office;
        c2.name = "NoOfficeCorp".into();
        c2.ceo_id = keeper_cid;
        c2.members = HashSet::from([keeper_cid, sac_destroy_cid]);
        snap.corporations.insert(corp_no_office, c2);

        snap.items.insert(
            919_000,
            InventoryItemRecord {
                item_id: 919_000,
                type_id: 27,
                owner_id: corp_with_office,
                location_id: station_office,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            locked_root,
            InventoryItemRecord {
                item_id: locked_root,
                type_id: 23,
                owner_id: other_cid,
                location_id: station_office,
                flag: InventoryFlag::Locked,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            locked_mid,
            InventoryItemRecord {
                item_id: locked_mid,
                type_id: 23,
                owner_id: sac_transfer_cid,
                location_id: locked_root,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            locked_leaf,
            InventoryItemRecord {
                item_id: locked_leaf,
                type_id: 34,
                owner_id: sac_transfer_cid,
                location_id: locked_mid,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                ..Default::default()
            },
        );
        snap.items.insert(
            contract_box,
            InventoryItemRecord {
                item_id: contract_box,
                type_id: 23,
                owner_id: sac_transfer_cid,
                location_id: station_office,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            contract_leaf,
            InventoryItemRecord {
                item_id: contract_leaf,
                type_id: 34,
                owner_id: sac_transfer_cid,
                location_id: contract_box,
                flag: InventoryFlag::Hangar,
                quantity: 5,
                ..Default::default()
            },
        );
        snap.contracts.insert(
            919_500,
            ContractRecord {
                contract_id: 919_500,
                issuer_id: other_cid,
                status: "Outstanding".into(),
                item_ids: vec![contract_box],
                start_station_id: station_office,
                ..Default::default()
            },
        );
        snap.items.insert(
            office_asset,
            InventoryItemRecord {
                item_id: office_asset,
                type_id: 34,
                owner_id: sac_transfer_cid,
                location_id: station_office,
                flag: InventoryFlag::Hangar,
                quantity: 25,
                ..Default::default()
            },
        );
        snap.items.insert(
            off_office_asset,
            InventoryItemRecord {
                item_id: off_office_asset,
                type_id: 34,
                owner_id: sac_transfer_cid,
                location_id: station_other,
                flag: InventoryFlag::Hangar,
                quantity: 15,
                ..Default::default()
            },
        );
        snap.items.insert(
            destroy_unlocked,
            InventoryItemRecord {
                item_id: destroy_unlocked,
                type_id: 34,
                owner_id: sac_destroy_cid,
                location_id: station_office,
                flag: InventoryFlag::Hangar,
                quantity: 40,
                ..Default::default()
            },
        );
        snap.items.insert(
            destroy_locked,
            InventoryItemRecord {
                item_id: destroy_locked,
                type_id: 34,
                owner_id: sac_destroy_cid,
                location_id: station_office,
                flag: InventoryFlag::Locked,
                quantity: 3,
                ..Default::default()
            },
        );
        snap.items.insert(
            unrelated_item,
            InventoryItemRecord {
                item_id: unrelated_item,
                type_id: 34,
                owner_id: other_cid,
                location_id: station_other,
                flag: InventoryFlag::Hangar,
                quantity: 99,
                ..Default::default()
            },
        );
    });

    ctx.db.with_snapshot(|snap| snap.reset_full_table_walk_counts());
    ctx.db.with_snapshot(|snap| {
        let escrow = snap.direct_escrow_locked_item_ids(None);
        assert!(is_item_or_ancestor_locked_for_biomass(
            snap,
            &escrow,
            snap.items.get(&locked_leaf).expect("locked_leaf"),
        ));
        assert!(is_item_or_ancestor_locked_for_biomass(
            snap,
            &escrow,
            snap.items.get(&contract_leaf).expect("contract_leaf"),
        ));
        assert!(!is_item_or_ancestor_locked_for_biomass(
            snap,
            &escrow,
            snap.items.get(&office_asset).expect("office_asset"),
        ));
        assert_eq!(snap.full_table_walk_counts(), (0, 0));
    });

    let mut sess = auth_session(uid, keeper_cid, corp_with_office, 30_000_142);
    let kw = HashMap::new();
    for target in [sac_transfer_cid, sac_destroy_cid] {
        let prep = handle(
            &ctx,
            &mut sess,
            "charUnboundMgr",
            "PrepareCharacterForDelete",
            &[PyRep::Integer(target)],
            &kw,
        )
        .expect("handled")
        .expect("prepare ok");
        assert!(prep.as_i64().is_some());
    }
    ctx.advance_secs(BIOMASS_DELAY_SECS + 1);

    ctx.db.with_snapshot(|snap| snap.reset_full_table_walk_counts());
    let rep1 = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(sac_transfer_cid)],
        &kw,
    )
    .expect("handled")
    .expect("DeleteCharacter transfer ok");
    assert_eq!(rep1.dict_get("deleted"), Some(&PyRep::Bool(true)));

    let rep2 = handle(
        &ctx,
        &mut sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(sac_destroy_cid)],
        &kw,
    )
    .expect("handled")
    .expect("DeleteCharacter destroy ok");
    assert_eq!(rep2.dict_get("deleted"), Some(&PyRep::Bool(true)));

    let (item_walks, _) = ctx.db.with_snapshot(|snap| snap.full_table_walk_counts());
    assert_eq!(item_walks, 0, "DeleteCharacter must incur zero full item-table walks");

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items.get(&office_asset).unwrap().owner_id, corp_with_office);
        assert_eq!(snap.items.get(&office_asset).unwrap().flag, InventoryFlag::CorpSAG1);
        assert_eq!(snap.items.get(&off_office_asset).unwrap().owner_id, corp_with_office);
        assert_eq!(snap.items.get(&off_office_asset).unwrap().flag, InventoryFlag::Impounded);
        assert_eq!(snap.items.get(&locked_leaf).unwrap().owner_id, sac_transfer_cid);
        assert_eq!(snap.items.get(&contract_leaf).unwrap().owner_id, sac_transfer_cid);
        assert!(!snap.items.contains_key(&destroy_unlocked));
        assert!(snap.items.contains_key(&destroy_locked));
        assert_eq!(snap.items.get(&unrelated_item).unwrap().owner_id, other_cid);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_character_preserves_live_ship_ball_when_transaction_aborts() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let gm_cid = 90_000_001_i64;
    let corp_id = 98_890_001_i64;
    let sys_id = 30_000_142_u32;
    let station_id = 60_003_760_i64;
    let undocked_cid = 90_890_001_i64;
    let undocked_ship = 91_890_001_i64;
    let overflow_cid = 90_890_002_i64;
    let overflow_ship = 91_890_002_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = snap.corporations.values().next().unwrap().clone();
        corp.corporation_id = corp_id;
        corp.name = "Biomass Rollback Corp".into();
        corp.ticker = "BRBK".into();
        corp.ceo_id = gm_cid;
        corp.members = [gm_cid, overflow_cid].into_iter().collect();
        corp.ensure_wallet_divisions();
        corp.set_division_balance(1, IskCents(i64::MAX - 10));
        snap.corporations.insert(corp_id, corp);

        for (cid, ship_id, name, st_opt, bal, c_id) in [
            (undocked_cid, undocked_ship, "UndockedBiomass", None, IskCents(0), 1_000_006),
            (
                overflow_cid,
                overflow_ship,
                "OverflowBiomass",
                Some(station_id),
                IskCents(1_000_00),
                corp_id,
            ),
        ] {
            let mut ch = snap.characters.get(&gm_cid).unwrap().clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = name.into();
            ch.corporation_id = c_id;
            ch.solar_system_id = sys_id;
            ch.station_id = st_opt;
            ch.structure_id = None;
            ch.home_station_id = station_id;
            ch.active_ship_id = ship_id;
            ch.balance = bal;
            snap.characters.insert(cid, ch);
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 587,
                    owner_id: cid,
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            let mut st = load_store(snap);
            st.delete_prepared_unix.insert(cid, 1);
            save_store(snap, &st);
        }
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    for ship_id in [undocked_ship, overflow_ship] {
        sys.spawn_ball_with_combat(
            eve_destiny::Ball {
                id: ship_id,
                type_id: 587,
                position: glam::DVec3::ZERO,
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 2.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 1.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState::default(),
        )
        .await
        .expect("spawn test ship ball");
    }

    // 1. Non-GM DeleteCharacter when character is undocked in DB fails with CharacterMustBeDocked
    // and leaves the live ship ball in space intact (no pre-commit remove_ball_sync).
    let mut player_sess = SessionState {
        session_id: 88_901,
        user_id: Some(uid),
        character_id: Some(undocked_cid),
        corporation_id: Some(1_000_006),
        solar_system_id: Some(sys_id),
        role: eve_machonet::service_roles::ROLE_PLAYER_DEFAULT,
        ..Default::default()
    };
    let undocked_err = handle(
        &ctx,
        &mut player_sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(undocked_cid)],
        &kw,
    )
    .unwrap()
    .expect_err("undocked DeleteCharacter must fail");
    assert_eq!(undocked_err.code, "CharacterMustBeDocked");
    assert!(sys.view().contains_ball(undocked_ship));
    assert!(sys.view().combat_states.contains_key(&undocked_ship));

    // 2. GM forced DeleteCharacter whose DB transaction aborts (WalletOverflow on corp inheritance)
    // must leave the live ship ball in SystemActor intact.
    let mut gm_sess = auth_session(uid, gm_cid, corp_id, sys_id);
    gm_sess.role = eve_machonet::service_roles::ROLE_GML;
    let overflow_err = handle(
        &ctx,
        &mut gm_sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(overflow_cid)],
        &kw,
    )
    .unwrap()
    .expect_err("WalletOverflow must abort forced DeleteCharacter");
    assert_eq!(overflow_err.code, "WalletOverflow");
    assert!(sys.view().contains_ball(overflow_ship));
    assert!(sys.view().combat_states.contains_key(&overflow_ship));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters.get(&overflow_cid).unwrap().user_id, uid);
    });
}

#[test]
fn delete_character_destroys_plastic_wrap_preserves_asset_safety_wrap_and_clears_clone_names() {
    use eve_sde::classification::type_ids;

    let ctx = test_ctx();
    let uid = 1_u64;
    let ceo_cid = 90_000_001_i64;
    let sac_cid = 90_890_101_i64;
    let corp_id = 98_890_101_i64;
    let station_id = 60_003_760_i64;
    let wrap_id = 91_890_101_i64;
    let wrapped_item_id = 91_890_102_i64;
    let plastic_wrap_id = 91_890_103_i64;
    let clone_id = 777_890_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = snap.corporations.values().next().unwrap().clone();
        corp.corporation_id = corp_id;
        corp.name = "Asset Safety Inherit Corp".into();
        corp.ticker = "ASIC".into();
        corp.ceo_id = ceo_cid;
        corp.members = [ceo_cid, sac_cid].into_iter().collect();
        snap.corporations.insert(corp_id, corp);

        let mut ch = snap.characters.get(&ceo_cid).unwrap().clone();
        ch.character_id = sac_cid;
        ch.user_id = uid;
        ch.name = "WrapOwner".into();
        ch.corporation_id = corp_id;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.home_station_id = station_id;
        ch.balance = IskCents(0);
        snap.characters.insert(sac_cid, ch);

        snap.items.insert(
            91_890_100,
            InventoryItemRecord {
                item_id: 91_890_100,
                type_id: type_ids::OFFICE,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            wrap_id,
            InventoryItemRecord {
                item_id: wrap_id,
                type_id: type_ids::ASSET_SAFETY_WRAP,
                owner_id: sac_cid,
                location_id: station_id,
                flag: InventoryFlag::Locked,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            wrapped_item_id,
            InventoryItemRecord {
                item_id: wrapped_item_id,
                type_id: 34,
                owner_id: sac_cid,
                location_id: wrap_id,
                flag: InventoryFlag::Locked,
                quantity: 500,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            plastic_wrap_id,
            InventoryItemRecord {
                item_id: plastic_wrap_id,
                type_id: type_ids::PLASTIC_WRAP,
                owner_id: sac_cid,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );

        let mut ext =
            crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        ext.asset_safety_wraps.insert(
            wrap_id,
            crate::services::station_structure::structure_upwell_ops::AssetSafetyWrapRecord {
                wrap_id,
                owner_id: sac_cid,
                is_corp: false,
                source_structure_id: 1_000_000_000_999,
                source_structure_name: "Test Astrahus".into(),
                solar_system_id: 30_000_142,
                created_unix: 100,
                deliverable_after_unix: 200,
                delivered_to_id: Some(station_id),
                item_ids: vec![wrapped_item_id],
                estimated_value_isk: 1_000.0,
                nearest_npc_station_id: Some(station_id),
                auto_delivered: false,
                retrieval_fee_paid: true,
            },
        );
        crate::services::station_structure::structure_upwell_ops::save_ext_state(snap, &ext);

        snap.jump_clones.insert(
            sac_cid,
            vec![eve_db::JumpCloneRecord {
                jump_clone_id: clone_id,
                character_id: sac_cid,
                location_id: station_id,
                implants: Vec::new(),
            }],
        );
        snap.item_custom_names.insert(
            crate::services::jump_clone_names::JUMP_CLONE_NAMES_STORE_KEY,
            serde_json::json!({ clone_id.to_string(): "PvP Clone" }).to_string(),
        );

        let mut st = load_store(snap);
        st.delete_prepared_unix.insert(sac_cid, 1);
        save_store(snap, &st);
    });

    let mut gm_sess = auth_session(uid, ceo_cid, corp_id, 30_000_142);
    let rep = handle(
        &ctx,
        &mut gm_sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(sac_cid)],
        &kw,
    )
    .unwrap()
    .expect("DeleteCharacter ok");
    assert_eq!(rep.dict_get("deleted"), Some(&PyRep::Bool(true)));

    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.items.contains_key(&plastic_wrap_id),
            "ephemeral Plastic Wrap (3468) must be removed on biomass"
        );
        let inherited_wrap = snap
            .items
            .get(&wrap_id)
            .expect("Asset Safety Wrap (60) must be inherited by player corp with office");
        assert_eq!(inherited_wrap.owner_id, corp_id);
        let inherited_child = snap
            .items
            .get(&wrapped_item_id)
            .expect("wrapped item must be inherited by player corp");
        assert_eq!(inherited_child.owner_id, corp_id);
        assert_eq!(inherited_child.location_id, wrap_id);
        assert!(
            crate::services::jump_clone_names::name_of(snap, clone_id).is_empty(),
            "custom jump clone name must be cleared on biomass"
        );
    });
}

#[test]
fn delete_character_cancels_open_station_trades_before_asset_disposition() {
    use crate::services::wallet_services_ext::{trade_note_id, TradeSessionState};
    use eve_sde::classification::type_ids;

    let ctx = test_ctx();
    let uid = 1_u64;
    let ceo_cid = 90_000_001_i64;
    let partner_cid = 90_000_002_i64;
    let corp_sac_cid = 90_890_201_i64;
    let npc_sac_cid = 90_890_202_i64;
    let player_corp = 98_890_201_i64;
    let npc_corp = 1_000_006_i64;
    let station_id = 60_003_760_i64;
    let corp_offer_item = 91_890_201_i64;
    let npc_offer_item = 91_890_202_i64;
    let partner_offer_item = 91_890_203_i64;
    let corp_trade_id = 92_890_201_i64;
    let npc_trade_id = 92_890_202_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = snap.corporations.values().next().unwrap().clone();
        corp.corporation_id = player_corp;
        corp.name = "Trade Biomass Corp".into();
        corp.ticker = "TBC".into();
        corp.ceo_id = ceo_cid;
        corp.members = [ceo_cid, corp_sac_cid].into_iter().collect();
        snap.corporations.insert(player_corp, corp);

        for (cid, name, c_id, item_id) in [
            (corp_sac_cid, "CorpTradeVictim", player_corp, corp_offer_item),
            (npc_sac_cid, "NpcTradeVictim", npc_corp, npc_offer_item),
        ] {
            let mut ch = snap.characters.get(&ceo_cid).unwrap().clone();
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = name.into();
            ch.corporation_id = c_id;
            ch.station_id = Some(station_id);
            ch.structure_id = None;
            ch.home_station_id = station_id;
            ch.balance = IskCents(0);
            snap.characters.insert(cid, ch);
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id: 34,
                    owner_id: cid,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 250,
                    singleton: false,
                    ..Default::default()
                },
            );
            let mut st = load_store(snap);
            st.delete_prepared_unix.insert(cid, 1);
            save_store(snap, &st);
        }

        snap.items.insert(
            91_890_200,
            InventoryItemRecord {
                item_id: 91_890_200,
                type_id: type_ids::OFFICE,
                owner_id: player_corp,
                location_id: station_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            partner_offer_item,
            InventoryItemRecord {
                item_id: partner_offer_item,
                type_id: 34,
                owner_id: partner_cid,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 100,
                singleton: false,
                ..Default::default()
            },
        );

        for (tid, char_a, item_a, items_b) in [
            (
                corp_trade_id,
                corp_sac_cid,
                corp_offer_item,
                vec![(partner_offer_item, 100)],
            ),
            (npc_trade_id, npc_sac_cid, npc_offer_item, Vec::new()),
        ] {
            let st = TradeSessionState {
                trade_id: tid,
                station_id,
                char_a,
                char_b: partner_cid,
                items_a: vec![(item_a, 250)],
                items_b,
                money_a_cents: 0,
                money_b_cents: 0,
                accept_a: false,
                accept_b: false,
                completed: false,
                cancelled: false,
            };
            snap.owner_notes.insert(
                trade_note_id(tid),
                eve_db::OwnerNoteRecord {
                    note_id: trade_note_id(tid),
                    character_id: -73,
                    item_id: tid,
                    label: format!("trade:{tid}"),
                    note: serde_json::to_string(&st).unwrap(),
                    timestamp_unix: 100,
                },
            );
        }
    });

    let partner_uid = ctx
        .db
        .with_snapshot(|snap| snap.characters[&partner_cid].user_id);
    ctx.db
        .acquire_online_lock(partner_uid, 91_890_299, Some(partner_cid), true, ctx.now_unix())
        .expect("register trade partner online lock");
    let _ = ctx.drain_notifications_for_char(partner_cid);
    let mut gm_sess = auth_session(uid, ceo_cid, player_corp, 30_000_142);
    gm_sess.role = eve_machonet::service_roles::ROLE_GML;

    // 1. Player corp with office inherits offered item rather than orphaning it on Doomheim.
    let rep1 = handle(
        &ctx,
        &mut gm_sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(corp_sac_cid)],
        &kw,
    )
    .unwrap()
    .expect("DeleteCharacter corp trade victim");
    assert_eq!(rep1.dict_get("deleted"), Some(&PyRep::Bool(true)));

    // 2. NPC corp member's offered item is destroyed rather than orphaned on Doomheim.
    let rep2 = handle(
        &ctx,
        &mut gm_sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(npc_sac_cid)],
        &kw,
    )
    .unwrap()
    .expect("DeleteCharacter npc trade victim");
    assert_eq!(rep2.dict_get("deleted"), Some(&PyRep::Bool(true)));

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.owner_notes.contains_key(&trade_note_id(corp_trade_id)));
        assert!(!snap.owner_notes.contains_key(&trade_note_id(npc_trade_id)));
        assert_eq!(
            snap.items
                .get(&corp_offer_item)
                .expect("offered item inherited by player corp")
                .owner_id,
            player_corp
        );
        assert!(
            !snap.items.contains_key(&npc_offer_item),
            "NPC corp offered item must be destroyed on biomass, not orphaned on Doomheim"
        );
        assert_eq!(snap.items.ids_owned_by(corp_sac_cid).count(), 0);
        assert_eq!(snap.items.ids_owned_by(npc_sac_cid).count(), 0);
        assert_eq!(snap.items[&partner_offer_item].owner_id, partner_cid);
        assert!(!snap.is_item_locked_excluding_trade(partner_offer_item, None));
    });
    let partner_notifs = ctx.drain_notifications_for_char(partner_cid);
    assert!(
        partner_notifs
            .iter()
            .filter(|n| n.event == "OnTradeCancel")
            .count()
            >= 2,
        "trade partner must receive OnTradeCancel for both cancelled biomass trades"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delete_character_releases_structure_control_without_phantom_capsule_or_structure_ball_removal() {
    let ctx = test_ctx();
    let uid = 1_u64;
    let gm_cid = 90_000_001_i64;
    let pilot_cid = 90_890_301_i64;
    let corp_id = 98_890_301_i64;
    let sys_id = 30_000_142_u32;
    let struct_id = 1_000_890_301_i64;
    let prev_ship_id = 91_890_301_i64;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = snap.corporations.values().next().unwrap().clone();
        corp.corporation_id = corp_id;
        corp.name = "Structure Control Biomass Corp".into();
        corp.ticker = "SCBC".into();
        corp.ceo_id = gm_cid;
        corp.members = [gm_cid, pilot_cid].into_iter().collect();
        snap.corporations.insert(corp_id, corp);

        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Controlled Astrahus".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        let mut ext =
            crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        ext.active_pilot_by_structure.insert(struct_id, pilot_cid);
        ext.previous_ship_by_structure
            .insert(struct_id, prev_ship_id);
        crate::services::station_structure::structure_upwell_ops::save_ext_state(snap, &ext);

        let mut ch = snap.characters.get(&gm_cid).unwrap().clone();
        ch.character_id = pilot_cid;
        ch.user_id = uid;
        ch.name = "StructureController".into();
        ch.corporation_id = 1_000_006;
        ch.solar_system_id = sys_id;
        // Undocked GM-forced biomass while controlling structure (`active_ship_id == struct_id`)
        ch.station_id = None;
        ch.structure_id = None;
        ch.home_station_id = 60_003_760;
        ch.active_ship_id = struct_id;
        ch.balance = IskCents(0);
        snap.characters.insert(pilot_cid, ch);
    });

    let sys = ctx.systems.get_or_spawn(sys_id);
    sys.spawn_ball_with_combat(
        eve_destiny::Ball {
            id: struct_id,
            type_id: 35832,
            position: glam::DVec3::new(10_000.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1_000_000_000.0,
            radius: 5_000.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Rigid,
        },
        eve_destiny::CombatState::default(),
    )
    .await
    .expect("spawn structure ball");

    let ball_ids_before: HashSet<i64> = sys.view().balls.keys().copied().collect();
    let mut gm_sess = auth_session(uid, gm_cid, corp_id, sys_id);
    gm_sess.role = eve_machonet::service_roles::ROLE_GML;
    let rep = handle(
        &ctx,
        &mut gm_sess,
        "charUnboundMgr",
        "DeleteCharacter",
        &[PyRep::Integer(pilot_cid)],
        &kw,
    )
    .unwrap()
    .expect("forced GM DeleteCharacter of structure controller succeeds");
    assert_eq!(rep.dict_get("deleted"), Some(&PyRep::Bool(true)));

    ctx.db.with_snapshot(|snap| {
        let ext =
            crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        assert!(!ext.active_pilot_by_structure.contains_key(&struct_id));
        assert!(!ext.previous_ship_by_structure.contains_key(&struct_id));
        assert_eq!(
            snap.items.ids_owned_by(pilot_cid).count(),
            0,
            "biomassed structure controller must not receive a post-biomass phantom capsule"
        );
        let ch = &snap.characters[&pilot_cid];
        assert_eq!(ch.user_id, 0);
        assert_eq!(ch.active_ship_id, 0);
    });
    assert!(
        sys.view().contains_ball(struct_id),
        "live Upwell structure ball must remain in space when controller is biomassed"
    );
    let ball_ids_after: HashSet<i64> = sys.view().balls.keys().copied().collect();
    assert_eq!(
        ball_ids_after, ball_ids_before,
        "biomass must neither remove the structure ball nor spawn any phantom capsule ball into SystemActor"
    );
}

#[test]
fn safe_logoff_clears_online_lock_and_runs_logoff_hooks_before_hook_callback() {
    let ctx = test_ctx();
    let now_unix = ctx.now_unix();
    let char_id = 90_000_001_i64;
    let watcher_id = 90_000_002_i64;
    let sys_id = 30_000_142_u32;
    let user_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).unwrap().user_id);
    let sid = 910_u64;

    let (close_tx, mut close_rx) = tokio::sync::mpsc::unbounded_channel();
    ctx.register_session_closer(sid, close_tx);
    ctx.db
        .acquire_online_lock_with_computer_hash(
            user_id,
            sid,
            Some(char_id),
            Some("hash-1386-hook".to_string()),
            true,
            now_unix,
        )
        .unwrap();

    let watcher_uid = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&watcher_id).unwrap().user_id);
    ctx.db
        .acquire_online_lock(watcher_uid, 912, Some(watcher_id), true, now_unix)
        .unwrap();

    ctx.esi_state.char_contacts.write().unwrap().insert(
        watcher_id,
        vec![crate::router::esi_runtime_state::EsiContactEntry {
            contact_id: char_id,
            contact_type: "character".to_string(),
            standing: 0.0,
            is_watched: true,
            is_blocked: false,
            label_ids: vec![],
        }],
    );
    let token = crate::services::fleet_social::ensure_xmpp_auth_token(&ctx, char_id);
    assert!(!token.is_empty());
    ctx.systems
        .cluster_nodes
        .write()
        .unwrap()
        .char_rebased_system_gen
        .insert(char_id, (sys_id, 42));

    let mut hook_ran = false;
    crate::sp6_lifecycle::finalize_safe_logoff_sessions_with_hook(
        &ctx,
        char_id,
        |emit_activation| {
            hook_ran = true;
            assert!(emit_activation);
            let online = ctx
                .db
                .get_online_session(user_id)
                .expect("online lock must stay reserved for charsel before pre-signal hook");
            assert_eq!(online.session_id, sid);
            assert!(
                online.character_id.is_none(),
                "online_lock.character_id must be cleared BEFORE ball removal / OnSafeLogoffActivated"
            );
            assert!(
                !ctx.systems
                    .cluster_nodes
                    .read()
                    .unwrap()
                    .char_rebased_system_gen
                    .contains_key(&char_id),
                "char_rebased_system_gen must be cleared before pre-signal hook"
            );
            ctx.db.with_snapshot(|snap| {
                assert!(snap
                    .kv(eve_db::Ns::XmppAuthToken)
                    .get::<String>(char_id, "")
                    .is_none());
                assert!(!snap
                    .service_state_blobs
                    .contains_key(&format!("xmpp:token:{char_id}")));
            });
            let watcher_notifs = ctx.drain_notifications_for_char(watcher_id);
            assert!(
                watcher_notifs.iter().any(|n| {
                    n.event == "OnContactLoggedOff"
                        && n.args == vec![eve_proto::PyRep::Integer(char_id)]
                }),
                "watcher must receive OnContactLoggedOff on safe logoff: {watcher_notifs:?}"
            );
            assert!(
                watcher_notifs.iter().any(|n| {
                    n.event == "OnClientContactChange"
                        && n.args
                            == vec![
                                eve_proto::PyRep::Integer(char_id),
                                eve_proto::PyRep::Bool(false),
                            ]
                }),
                "watcher must receive OnClientContactChange(false) on safe logoff: {watcher_notifs:?}"
            );
            assert!(
                close_rx.try_recv().is_err(),
                "SafeLogoffCharsel must be sent only after before_charsel_signal finishes"
            );
        },
    );
    assert!(hook_ran);

    let (code, reason) = close_rx
        .try_recv()
        .expect("live closer receives SafeLogoffCharsel after hook");
    assert_eq!(code, "SafeLogoffCharsel");
    assert_eq!(reason, char_id.to_string());
}

#[tokio::test]
async fn safe_logoff_advance_secs_removes_ball_and_clears_lock_watchlist_xmpp_and_rebased_gen() {
    use eve_destiny::{Ball, MovementMode};
    use glam::DVec3;
    use std::sync::Arc;

    let ctx = Arc::new(test_ctx());
    let now_unix = ctx.now_unix();
    let char_id = 90_000_001_i64;
    let watcher_id = 90_000_002_i64;
    let ship_id = 100_000_001_i64;
    let sys_id = 30_000_142_u32;
    let user_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).unwrap().user_id);
    let sid = 911_u64;

    let (close_tx, mut close_rx) = tokio::sync::mpsc::unbounded_channel();
    ctx.register_session_closer(sid, close_tx);
    ctx.db
        .acquire_online_lock_with_computer_hash(
            user_id,
            sid,
            Some(char_id),
            Some("hash-1386-adv".to_string()),
            true,
            now_unix,
        )
        .unwrap();

    let jita = ctx.systems.get_or_spawn(sys_id);
    jita.spawn_ball(Ball {
        id: ship_id,
        type_id: 587,
        position: DVec3::new(10_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    })
    .await
    .unwrap();
    assert!(jita.get_ball_snapshot(ship_id).await.unwrap().is_some());

    let watcher_uid = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&watcher_id).unwrap().user_id);
    ctx.db
        .acquire_online_lock(watcher_uid, 913, Some(watcher_id), true, now_unix)
        .unwrap();

    ctx.esi_state.char_contacts.write().unwrap().insert(
        watcher_id,
        vec![crate::router::esi_runtime_state::EsiContactEntry {
            contact_id: char_id,
            contact_type: "character".to_string(),
            standing: 0.0,
            is_watched: true,
            is_blocked: false,
            label_ids: vec![],
        }],
    );
    let _ = crate::services::fleet_social::ensure_xmpp_auth_token(&ctx, char_id);
    ctx.systems
        .cluster_nodes
        .write()
        .unwrap()
        .char_rebased_system_gen
        .insert(char_id, (sys_id, 7));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
            ch.active_ship_id = ship_id;
        }
        snap.sp6_lifecycle.as_inner_mut().safe_logoffs.insert(
            char_id,
            crate::sp6_lifecycle::SafeLogoffEntry {
                char_id,
                ship_id,
                solar_system_id: sys_id,
                started_unix: now_unix,
                complete_at_unix: now_unix + 10,
                completed: false,
            },
        );
    });

    ctx.advance_secs(30);

    assert!(
        jita.get_ball_snapshot(ship_id).await.unwrap().is_none(),
        "safe logoff expiry must remove the ship ball"
    );
    let online = ctx
        .db
        .get_online_session(user_id)
        .expect("online lock stays reserved at charsel");
    assert_eq!(online.session_id, sid);
    assert!(online.character_id.is_none());

    let (code, reason) = close_rx
        .try_recv()
        .expect("live closer receives SafeLogoffCharsel");
    assert_eq!(code, "SafeLogoffCharsel");
    assert_eq!(reason, char_id.to_string());

    let char_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        char_notifs
            .iter()
            .any(|n| n.event == "OnSafeLogoffActivated"),
        "OnSafeLogoffActivated must be emitted: {char_notifs:?}"
    );
    let watcher_notifs = ctx.drain_notifications_for_char(watcher_id);
    assert!(watcher_notifs
        .iter()
        .any(|n| n.event == "OnContactLoggedOff"));
    assert!(watcher_notifs
        .iter()
        .any(|n| n.event == "OnClientContactChange"
            && n.args
                == vec![
                    eve_proto::PyRep::Integer(char_id),
                    eve_proto::PyRep::Bool(false),
                ]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap
            .kv(eve_db::Ns::XmppAuthToken)
            .get::<String>(char_id, "")
            .is_none());
        assert!(!snap
            .service_state_blobs
            .contains_key(&format!("xmpp:token:{char_id}")));
    });
    assert!(!ctx
        .systems
        .cluster_nodes
        .read()
        .unwrap()
        .char_rebased_system_gen
        .contains_key(&char_id));
}


