//! Integration tests for character lifecycle charMgr queries (BF-04 remediation).

use std::collections::HashMap;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;

#[tokio::test]
async fn test_char_mgr_cohorts_homestation_and_corp_roles() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = SessionState::new(1001);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    // 1. GetCohortsForCharacter: derived from character creation and corp
    let cohorts_rep = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetCohortsForCharacter", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetCohortsForCharacter derived");
    let PyRep::List(c_list) = cohorts_rep else { panic!("expected List") };
    assert!(!c_list.is_empty(), "Derived cohort list must not be empty");
    let cohort_strs: Vec<String> = c_list.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
    assert!(cohort_strs.iter().any(|c| c.starts_with("cohort_created_")), "Must have creation year cohort");
    assert!(cohort_strs.iter().any(|c| c.starts_with("cohort_corp_")), "Must have corp cohort");

    // 2. GetCohortsForCharacter: persisted in cluster_and_runtime.char_cohorts
    let custom_cohorts = vec!["cohort_alpha_tester".to_string(), "cohort_winter_2026".to_string()];
    ctx.db.with_mut_snapshot(|snap| {
        snap.cluster_and_runtime.char_cohorts.insert(90_000_001, custom_cohorts.clone());
    });
    let custom_rep = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetCohortsForCharacter", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetCohortsForCharacter persisted");
    let PyRep::List(custom_list) = custom_rep else { panic!("expected List") };
    let custom_strs: Vec<String> = custom_list.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
    assert_eq!(custom_strs, custom_cohorts);

    // 3. GetHomeStationRow: SDE station lookup
    let home_station = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetHomeStationRow", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetHomeStationRow station");
    let PyRep::KeyVal(station_kv) = home_station else { panic!("expected KeyVal") };
    assert_eq!(station_kv.get("stationID"), Some(&PyRep::Integer(60_003_760)));
    assert_eq!(station_kv.get("typeID"), Some(&PyRep::Integer(52_678)));
    assert_eq!(station_kv.get("solarSystemID"), Some(&PyRep::Integer(30_000_142)));

    // 4. GetHomeStationRow: Upwell Structure lookup
    let upwell_struct_id: i64 = 1_030_000_001;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            upwell_struct_id,
            eve_db::types::UpwellStructureRecord {
                structure_id: upwell_struct_id,
                type_id: 35832, // Astrahus
                owner_corp_id: 98_000_001,
                solar_system_id: 30_000_144,
                name: "Fort Citadel".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10_000_000.0,
                armor_hp: 10_000_000.0,
                hull_hp: 10_000_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.home_station_id = upwell_struct_id;
        }
    });

    let home_struct = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetHomeStationRow", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetHomeStationRow structure");
    let PyRep::KeyVal(struct_kv) = home_struct else { panic!("expected KeyVal") };
    assert_eq!(struct_kv.get("stationID"), Some(&PyRep::Integer(upwell_struct_id)));
    assert_eq!(struct_kv.get("typeID"), Some(&PyRep::Integer(35832)));
    assert_eq!(struct_kv.get("solarSystemID"), Some(&PyRep::Integer(30_000_144)));

    // 5. GetPrivateInfoOnCorpChange: roles from member_roles and char_scoped_roles
    let corp_id = 98_000_001;
    let expected_director_mask = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_ACCOUNTANT;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.corporation_id = corp_id;
        }
        let mut corp = { let mut __corp = eve_db::CorporationRecord::default();
            __corp.corporation_id = corp_id;
            __corp.name = "Test Corp".into();
            __corp.ticker = "TC".into();
            __corp.ceo_id = 90_000_999;
            __corp.members = std::collections::HashSet::from([90_000_001]);
            __corp };
        corp.member_roles.insert(90_000_001, expected_director_mask);
        snap.corporations.insert(corp_id, corp);
        snap.char_scoped_roles.insert(
            90_000_001,
            eve_db::snapshot_ext::CharacterScopedRolesRecord {
                roles: vec!["Personnel_Manager".into()],
                roles_at_hq: vec![],
                roles_at_base: vec![],
                roles_at_other: vec![],
            },
        );
    });

    let priv_info = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetPrivateInfoOnCorpChange", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetPrivateInfoOnCorpChange with roles");
    let PyRep::KeyVal(priv_kv) = priv_info else { panic!("expected KeyVal") };
    assert_eq!(priv_kv.get("characterID"), Some(&PyRep::Integer(90_000_001)));
    assert_eq!(priv_kv.get("corporationID"), Some(&PyRep::Integer(corp_id)));
    let corp_dt = priv_kv.get("corporationDateTime").and_then(|v| v.as_i64()).expect("corporationDateTime integer");
    assert!(corp_dt > 0, "corporationDateTime must be positive FileTime ticks");
    let roles_val = priv_kv.get("roles").and_then(|v| v.as_i64()).expect("roles integer");
    let combined_mask = (expected_director_mask | eve_db::corp_roles::ROLE_PERSONNEL_MANAGER) as i64;
    assert_eq!(roles_val & combined_mask, combined_mask, "Roles mask must include assigned corp roles and scoped roles");
}

#[tokio::test]
async fn test_char_mgr_character_profile_info_and_lifecycle() {
    // parity: rpc:charMgr.GetCharacterCreationDate, rpc:charMgr.GetHomeStationRow, rpc:charMgr.GetOrganizationInfoForCharacters, rpc:charMgr.GetPrivateInfoOnCorpChange, rpc:charMgr.GetPublicInfo, rpc:charMgr.GetRecentShipKillsAndLosses, rpc:charMgr.SetActivityStatus, rpc:charMgr.GetCohortsForCharacter, rpc:charMgr.GetPaperdollState, rpc:charMgr.SetNote, rpc:charMgr.GetNote
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = SessionState::new(1001);
    crate::common::login_pilot(&ctx, &mut sess, "demo", "demo-secret").await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &kw,
        None,
    )
    .await
    .expect("SelectCharacterID");

    // 1. GetCharacterCreationDate
    let cdate = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetCharacterCreationDate", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetCharacterCreationDate");
    let cdate_ft = cdate.as_i64().expect("creation filetime");
    assert!(cdate_ft > 116_444_736_000_000_000);

    // 2. GetHomeStationRow
    let home = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetHomeStationRow", &[], &kw, None)
        .await
        .expect("GetHomeStationRow");
    let PyRep::KeyVal(home_kv) = home else { panic!("expected KeyVal") };
    assert_eq!(home_kv.get("stationID"), Some(&PyRep::Integer(60_003_760)));
    assert_eq!(home_kv.get("typeID"), Some(&PyRep::Integer(52_678)));

    // 4. GetOrganizationInfoForCharacters
    let orgs = ctx
        .dispatch_rpc(
            &mut sess,
            "charMgr",
            None,
            "GetOrganizationInfoForCharacters",
            &[PyRep::List(vec![PyRep::Integer(90_000_001)])],
            &kw,
            None,
        )
        .await
        .expect("GetOrganizationInfoForCharacters");
    let PyRep::Dict(org_map) = orgs else { panic!("expected Dict") };
    assert_eq!(org_map.len(), 1);

    // 5. GetPrivateInfoOnCorpChange
    let priv_info = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetPrivateInfoOnCorpChange", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetPrivateInfoOnCorpChange");
    let PyRep::KeyVal(priv_kv) = priv_info else { panic!("expected KeyVal") };
    assert_eq!(priv_kv.get("characterID"), Some(&PyRep::Integer(90_000_001)));

    // 6. GetPublicInfo
    let pub_info = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetPublicInfo", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetPublicInfo");
    let PyRep::KeyVal(pub_kv) = pub_info else { panic!("expected KeyVal") };
    assert_eq!(pub_kv.get("characterID"), Some(&PyRep::Integer(90_000_001)));
    assert_eq!(pub_kv.get("characterName"), Some(&PyRep::String("Aura Capsuleer".into())));
    assert!(matches!(pub_kv.get("raceID"), Some(PyRep::Integer(r)) if *r > 0));

    // 7. GetRecentShipKillsAndLosses (queries real killmails + detailed_killmails finalShipTypeID)
    ctx.db.with_mut_snapshot(|snap| {
        snap.killmails.insert(88001, eve_db::KillmailRecord {
            kill_id: 88001,
            victim_character_id: 90_000_001,
            attacker_character_id: 90_000_002,
            solar_system_id: 30000142,
            ship_type_id: 587,
            total_value_isk: 1_200_000.0,
            killed_unix: 1700000000,
            victim_corp_id: 98_000_001,
            victim_alliance_id: None,
            attacker_corp_id: 98_000_002,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        });
        snap.killmails.insert(88002, eve_db::KillmailRecord {
            kill_id: 88002,
            victim_character_id: 90_000_002,
            attacker_character_id: 90_000_001,
            solar_system_id: 30000142,
            ship_type_id: 597,
            total_value_isk: 3_400_000.0,
            killed_unix: 1700000500,
            victim_corp_id: 98_000_002,
            victim_alliance_id: None,
            attacker_corp_id: 98_000_001,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        });
        snap.combat_crimewatch_state.detailed_killmails.insert(88002, eve_db::DetailedKillmail {
            kill_id: 88002,
            solar_system_id: 30000142,
            kill_time_unix: 1700000500,
            victim_character_id: 90_000_002,
            victim_corporation_id: 98_000_002,
            victim_alliance_id: None,
            victim_ship_type_id: 597,
            victim_damage_taken: 1450.0,
            attackers: vec![
                eve_db::KillmailAttackerEntry {
                    character_id: 90_000_003,
                    corporation_id: 98_000_003,
                    alliance_id: None,
                    ship_type_id: 606,
                    weapon_type_id: 2488,
                    damage_done: 300.0,
                    security_status: -1.5,
                    final_blow: false,
                },
                eve_db::KillmailAttackerEntry {
                    character_id: 90_000_001,
                    corporation_id: 98_000_001,
                    alliance_id: None,
                    ship_type_id: 620,
                    weapon_type_id: 3170,
                    damage_done: 1150.0,
                    security_status: 2.3,
                    final_blow: true,
                },
            ],
            ..Default::default()
        });
    });
    let kills = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetRecentShipKillsAndLosses", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetRecentShipKillsAndLosses");
    let PyRep::Rowset { columns, rows } = kills else { panic!("expected Rowset") };
    assert_eq!(
        columns,
        vec![
            "killID",
            "victimID",
            "solarSystemID",
            "killTime",
            "moonID",
            "victimCharacterID",
            "victimCorporationID",
            "victimAllianceID",
            "victimFactionID",
            "victimShipTypeID",
            "victimDamageTaken",
            "finalCharacterID",
            "finalCorporationID",
            "finalAllianceID",
            "finalFactionID",
            "finalShipTypeID",
            "finalWeaponTypeID",
            "finalSecurityStatus",
            "finalDamageDone",
            "killBlob",
            "warID",
            "iskLost",
            "iskDestroyed",
            "bountyClaimed",
            "loyaltyPoints",
            "killRightSupplied",
        ]
    );
    assert_eq!(rows.len(), 2);
    // Most recent first (88002): detailed_killmails final_blow attacker ship (620, Osprey), distinct from victim (597) and current ship.
    assert_eq!(rows[0][0], PyRep::Integer(88002));
    assert_eq!(rows[0][9], PyRep::Integer(597)); // victimShipTypeID
    assert_eq!(rows[0][10], PyRep::Integer(1450)); // victimDamageTaken
    assert_eq!(rows[0][11], PyRep::Integer(90_000_001)); // finalCharacterID
    assert_eq!(rows[0][15], PyRep::Integer(620)); // finalShipTypeID
    assert_eq!(rows[0][16], PyRep::Integer(3170)); // finalWeaponTypeID
    assert_eq!(rows[0][17], PyRep::Real(2.3)); // finalSecurityStatus
    assert_eq!(rows[0][18], PyRep::Integer(1150)); // finalDamageDone
    assert_eq!(rows[0][20], PyRep::None); // warID (non-war kill)
    assert_eq!(rows[0][21], PyRep::Real(3_400_000.0)); // iskLost
    assert_eq!(rows[0][22], PyRep::Real(3_400_000.0)); // iskDestroyed
    assert_eq!(rows[0][23], PyRep::None); // bountyClaimed
    assert_eq!(rows[0][24], PyRep::None); // loyaltyPoints
    assert_eq!(rows[0][25], PyRep::None); // killRightSupplied
    // Legacy killmail without detailed_killmails (88001): finalShipTypeID must be None, never victim ship 587.
    assert_eq!(rows[1][0], PyRep::Integer(88001));
    assert_eq!(rows[1][1], PyRep::Integer(90_000_001));
    assert_eq!(rows[1][4], PyRep::None); // moonID
    assert_eq!(rows[1][9], PyRep::Integer(587)); // victimShipTypeID
    assert_eq!(rows[1][11], PyRep::Integer(90_000_002)); // finalCharacterID
    assert_eq!(rows[1][15], PyRep::None); // finalShipTypeID unknown -> None
    assert_eq!(rows[1][20], PyRep::None); // warID
    assert_eq!(rows[1][21], PyRep::Real(1_200_000.0)); // iskLost
    assert_eq!(rows[1][22], PyRep::None); // iskDestroyed unknown without detailed_killmails
    assert_eq!(rows[1][23], PyRep::None); // bountyClaimed
    assert_eq!(rows[1][24], PyRep::None); // loyaltyPoints
    assert_eq!(rows[1][25], PyRep::None); // killRightSupplied

    // 8. SetActivityStatus (persists to snapshot and across SQLite reload)
    let mut kw_act = HashMap::new();
    kw_act.insert("status".to_string(), PyRep::String("online".into()));
    let act = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "SetActivityStatus", &[], &kw_act, None)
        .await
        .expect("SetActivityStatus");
    assert_eq!(act, PyRep::None);
    let status_val = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&90_000_001).unwrap().activity_status.clone()
    });
    assert_eq!(status_val, Some("online".into()));
    let ctx_reloaded = crate::sp6_logoff_and_server_tick::persist_and_reopen_sqlite(&ctx, "char_activity_status_reload");
    let reloaded_status = ctx_reloaded.db.with_snapshot(|snap| {
        snap.characters.get(&90_000_001).unwrap().activity_status.clone()
    });
    assert_eq!(reloaded_status, Some("online".into()));

    // 9. GetCohortsForCharacter & GetCohortsForUser
    let cohorts = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetCohortsForCharacter", &[PyRep::Integer(90_000_001)], &kw, None)
        .await
        .expect("GetCohortsForCharacter");
    let PyRep::List(c_list) = cohorts else { panic!("expected List") };
    assert!(!c_list.is_empty(), "Cohorts must be derived from character data");
    let cohort_strs: Vec<String> = c_list.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect();
    assert!(cohort_strs.iter().any(|c| c.starts_with("cohort_created_")), "Cohort list must contain creation cohort");

    let user_cohorts = ctx
        .dispatch_rpc(&mut sess, "charUnboundMgr", None, "GetCohortsForUser", &[], &kw, None)
        .await
        .expect("GetCohortsForUser");
    assert!(matches!(user_cohorts, PyRep::List(ref l) if !l.is_empty()));

    // 10. SetSessionCheck & clear_memoized (client_local -> UnimplementedRPC)
    let sc = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "SetSessionCheck", &[], &kw, None)
        .await
        .expect_err("SetSessionCheck");
    assert_eq!(sc.code, eve_server::router::ERR_UNIMPLEMENTED);

    let cm = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "clear_memoized", &[], &kw, None)
        .await
        .expect_err("clear_memoized");
    assert_eq!(cm.code, eve_server::router::ERR_UNIMPLEMENTED);

    // 11. GetPaperdollState
    let pd = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetPaperdollState", &[], &kw, None)
        .await
        .expect("GetPaperdollState");
    assert_eq!(pd, PyRep::Integer(0));

    // 12. SetNote & GetNote
    let sn = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "SetNote", &[PyRep::Integer(90_000_002), PyRep::String("Ally scout".into())], &kw, None)
        .await
        .expect("SetNote");
    assert_eq!(sn, PyRep::Bool(true));

    let gn = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetNote", &[PyRep::Integer(90_000_002)], &kw, None)
        .await
        .expect("GetNote");
    assert_eq!(gn, PyRep::String("Ally scout".into()));
}

#[tokio::test]
async fn test_char_mgr_auth_and_home_station_school_fallback() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let kw = HashMap::new();
    let mut sess = SessionState::new(8820);
    sess.user_id = Some(1001);
    sess.character_id = Some(90_000_001);
    sess.user_type = 2;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch2 = snap.characters[&90_000_001].clone();
        ch2.character_id = 90_000_002;
        ch2.name = "TestPilot2".into();
        ch2.corporation_id = 98_000_002;
        ch2.bloodline_id = 3; // Sebiestor
        ch2.school_id = 14; // Republic Military School
        ch2.home_station_id = 99_999_999; // Absent station
        ch2.solar_system_id = 30_002_056;
        snap.characters.insert(90_000_002, ch2);
    });

    // 1. GetCohortsForCharacter on another character must be rejected
    let err_cohort = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetCohortsForCharacter", &[PyRep::Integer(90_000_002)], &kw, None)
        .await
        .expect_err("Cannot query cohorts for another character");
    assert_eq!(err_cohort.code, "CustomError");

    // 2. GetPrivateInfoOnCorpChange on character in different corp must be rejected
    let err_priv = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetPrivateInfoOnCorpChange", &[PyRep::Integer(90_000_002)], &kw, None)
        .await
        .expect_err("Unauthorized GetPrivateInfoOnCorpChange");
    assert_eq!(err_priv.code, "CustomError");

    // 3. GetHomeStationRow with absent station looks up school/starter station without falling back to Jita
    let home_row = ctx
        .dispatch_rpc(&mut sess, "charMgr", None, "GetHomeStationRow", &[PyRep::Integer(90_000_002)], &kw, None)
        .await
        .expect("GetHomeStationRow school fallback");
    let PyRep::KeyVal(kv) = home_row else { panic!("expected KeyVal") };
    let st_id = kv.get("stationID").and_then(|v| v.as_i64()).unwrap();
    let sys_id = kv.get("solarSystemID").and_then(|v| v.as_i64()).unwrap();
    assert_ne!(st_id, 60_003_760, "Must not fall back to hardcoded Jita station 60003760");
    assert_ne!(sys_id, 30_000_142, "Must not fall back to hardcoded Jita solar system 30000142");
    assert!(st_id > 0 && sys_id > 0);
}

