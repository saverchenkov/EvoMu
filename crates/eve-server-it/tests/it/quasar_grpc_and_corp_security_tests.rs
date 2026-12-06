//! Semantic unit tests split from `r6_t4_p0_security_tests`.

#![forbid(unsafe_code)]

use crate::r6_t4_p0_security_tests::*;

use eve_server::router::ServerContext;
use eve_db::{
    ContractRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    OwnerNoteRecord, UpwellStructureRecord,
};
use std::collections::HashMap;

#[tokio::test]
async fn r6_t4_02_certificate_activation_enforces_locks_escrow_trades_location_and_replay() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let uid = ctx.db.provision_player_account("r6_t4_mct_user", "pass_m");
    let char_id = 91_000_201i64;
    let corp_id = 98_000_201i64;
    let jita = 60_003_760i64;
    let amarr = 60_008_494i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters[&90_000_001].clone();
        ch.character_id = char_id;
        ch.name = "CertTester".into();
        ch.user_id = uid;
        ch.corporation_id = corp_id;
        ch.station_id = Some(jita);
        ch.solar_system_id = 30_000_142;
        snap.characters.insert(char_id, ch);

        for rec in [
            cert_item(910_001, 33027, char_id, jita, InventoryFlag::Locked),
            cert_item(910_002, 48582, char_id, jita, InventoryFlag::Hangar),
            cert_item(910_003, 34132, char_id, jita, InventoryFlag::Hangar),
            cert_item(910_004, 34189, char_id, jita, InventoryFlag::Hangar),
            cert_item(910_005, 33027, char_id, amarr, InventoryFlag::Hangar),
            cert_item(910_006, 34132, char_id, 910_999, InventoryFlag::Unlocked),
            cert_item(910_007, 33027, corp_id, jita, InventoryFlag::Hangar),
        ] {
            snap.items.insert(rec.item_id, rec);
        }
        snap.contracts.insert(
            910_100,
            ContractRecord {
                contract_id: 910_100,
                issuer_id: char_id,
                issuer_corp_id: corp_id,
                assignee_id: 0,
                acceptor_id: None,
                contract_type: "ItemExchange".into(),
                availability: "Public".into(),
                status: "Outstanding".into(),
                item_ids: vec![910_002, 910_003],
                expiration_unix: ctx.now_unix() + 86_400,
                ..Default::default()
            },
        );
        snap.owner_notes.insert(
            -7_300_000_000_999,
            OwnerNoteRecord {
                note_id: -7_300_000_000_999,
                character_id: -73,
                item_id: 999,
                label: "trade:999".into(),
                note: serde_json::json!({
                    "trade_id": 999,
                    "station_id": jita,
                    "char_a": char_id,
                    "char_b": 90_000_002,
                    "items_a": [[910_004, 1]],
                    "items_b": [],
                    "money_a_cents": 0,
                    "money_b_cents": 0,
                    "accept_a": false,
                    "accept_b": false,
                    "completed": false,
                    "cancelled": false
                })
                .to_string(),
                timestamp_unix: ctx.now_unix(),
            },
        );
    });

    let empty_kw = HashMap::new();
    let mut sess = rpc_session(uid, char_id, corp_id, Some(jita));

    for method in [
        "ActivateMultiTraining",
        "ActivateSoulboundMultiTraining",
        "ActivateCharacterReSculpt",
    ] {
        let err = crate::common::borrow_wire_harness(&ctx, &mut sess)
            .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly)
            .call("userSvc", None, method, &[], &empty_kw)
            .await
            .unwrap_err();
        assert_eq!(err.code, "UserError", "{method} must reject non-consumable certificates");
    }
    ctx.db.with_snapshot(|snap| {
        for iid in 910_001..=910_007 {
            assert!(snap.items.contains_key(&iid), "Locked item {iid} must remain intact");
        }
    });

    // Unlocked certificates in Jita hangar must still be rejected while undocked in space!
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(910_008, cert_item(910_008, 33027, char_id, jita, InventoryFlag::Hangar));
        snap.items.insert(910_009, cert_item(910_009, 89956, char_id, jita, InventoryFlag::Hangar));
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
        }
    });
    let mut space_sess = rpc_session(uid, char_id, corp_id, None);
    for method in ["ActivateMultiTraining", "ActivateCharacterReSculpt"] {
        assert!(
            crate::common::borrow_wire_harness(&ctx, &mut space_sess)
                .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly)
                .call("userSvc", None, method, &[], &empty_kw)
                .await
                .is_err(),
            "{method} must reject hangar certificate when character is undocked in space"
        );
    }

    // Dock back at Jita: each single certificate succeeds ONCE and replay immediately fails
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(jita);
        }
    });
    assert!(crate::common::borrow_wire_harness(&ctx, &mut sess).call("userSvc", None, "ActivateMultiTraining", &[], &empty_kw).await.is_ok());
    assert!(crate::common::borrow_wire_harness(&ctx, &mut sess).with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly).call("userSvc", None, "ActivateMultiTraining", &[], &empty_kw).await.is_err());
    assert!(crate::common::borrow_wire_harness(&ctx, &mut sess).call("userSvc", None, "ActivateCharacterReSculpt", &[], &empty_kw).await.is_ok());
    assert!(crate::common::borrow_wire_harness(&ctx, &mut sess).with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly).call("userSvc", None, "ActivateCharacterReSculpt", &[], &empty_kw).await.is_err());
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&910_008));
        assert!(!snap.items.contains_key(&910_009));
    });
}

#[test]
fn domain_market_acl_structure_access_market_visibility_and_industry_activity() {
    use eve_server::domain::market_acl::{
        can_caller_view_market_location, can_caller_view_market_location_at,
        can_caller_view_structure_acl, character_has_structure_acl_access,
        primary_online_industry_activity, verify_structure_market_query_access,
    };
    use eve_db::{WarRecord, WorldStateSnapshot};

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let owner_corp = 1_500_001_i64; // < 98_000_000 so public unless access profile denies
    let ally_corp = 98_500_002_i64;
    let neutral_corp = 98_500_003_i64;
    let enemy_corp = 98_500_004_i64;
    let alliance_id = 99_500_001_i64;
    let other_alliance_id = 99_500_002_i64;

    let owner_member = 91_500_001_i64;
    let ally_member = 91_500_002_i64;
    let neutral_member = 91_500_003_i64;
    let hostile_standing_member = 91_500_004_i64;
    let zero_standing_member = 91_500_005_i64;
    let war_aggressor_member = 91_500_006_i64;
    let war_defender_member = 91_500_007_i64;
    let no_ally_negative_member = 91_500_008_i64;

    let struct_id = 1_066_500_001_i64;
    let mkt_mod_id = 1_066_500_101_i64;
    let ind_mod_id = 1_066_500_102_i64;
    let npc_station = 60_003_760_i64;
    let now = ctx.now_unix();

    let base_ch = ctx
        .db
        .with_snapshot(|s| s.characters.values().next().cloned().expect("seed char"));
    let mk_char = |cid: i64, corp_id: i64, ally: Option<i64>, standing: Option<f64>| {
        let mut ch = base_ch.clone();
        ch.standings.clear();
        ch.character_id = cid;
        ch.name = format!("Char{cid}");
        ch.corporation_id = corp_id;
        ch.alliance_id = ally;
        if let Some(st_val) = standing {
            ch.standings.insert(owner_corp, st_val);
        }
        ch
    };

    let mut snap = WorldStateSnapshot::default();
    snap.corporations.insert(owner_corp, {
        let mut c = CorporationRecord::default();
        c.corporation_id = owner_corp;
        c.name = "OwnerCorp".into();
        c.ticker = "OWN".into();
        c.alliance_id = Some(alliance_id);
        c
    });
    snap.characters
        .insert(owner_member, mk_char(owner_member, owner_corp, Some(alliance_id), Some(-5.0)));
    snap.characters
        .insert(ally_member, mk_char(ally_member, ally_corp, Some(alliance_id), Some(-5.0)));
    snap.characters
        .insert(neutral_member, mk_char(neutral_member, neutral_corp, Some(other_alliance_id), Some(0.1)));
    snap.characters.insert(
        hostile_standing_member,
        mk_char(hostile_standing_member, neutral_corp, None, Some(-0.1)),
    );
    snap.characters.insert(
        zero_standing_member,
        mk_char(zero_standing_member, neutral_corp, None, Some(0.0)),
    );
    snap.characters.insert(
        war_aggressor_member,
        mk_char(war_aggressor_member, enemy_corp, None, Some(5.0)),
    );
    snap.characters.insert(
        war_defender_member,
        mk_char(war_defender_member, 98_500_005, None, Some(5.0)),
    );
    snap.characters.insert(
        no_ally_negative_member,
        mk_char(no_ally_negative_member, neutral_corp, None, Some(-0.5)),
    );

    snap.wars.insert(
        700_001,
        WarRecord {
            war_id: 700_001,
            aggressor_corp_id: enemy_corp,
            defender_corp_id: owner_corp,
            mutual: false,
            started_unix: now.saturating_sub(100),
            active: true,
        },
    );
    snap.wars.insert(
        700_002,
        WarRecord {
            war_id: 700_002,
            aggressor_corp_id: owner_corp,
            defender_corp_id: 98_500_005,
            mutual: false,
            started_unix: now.saturating_sub(100),
            active: true,
        },
    );
    snap.wars.insert(
        700_003,
        WarRecord {
            war_id: 700_003,
            aggressor_corp_id: neutral_corp,
            defender_corp_id: owner_corp,
            mutual: false,
            started_unix: now.saturating_sub(500),
            active: false, // inactive war must not block
        },
    );

    let st = UpwellStructureRecord {
        structure_id: struct_id,
        type_id: 35_826, // Fortizar (Large, allows market orders)
        owner_corp_id: owner_corp,
        solar_system_id: 30_000_144,
        name: "Market Fortizar".into(),
        position: [0.0; 3],
        state: "ShieldVulnerable".into(),
        quantum_core_installed: true,
        fuel_blocks: 100,
        shield_hp: 100_000.0,
        armor_hp: 100_000.0,
        hull_hp: 100_000.0,
        reinforced_until_unix: 0,
        last_damage_tick: 0,
        last_damage_unix: 0,
        self_destruct_at_unix: None,
    };
    snap.structures.insert(struct_id, st.clone());

    // 1. `character_has_structure_acl_access`
    assert!(character_has_structure_acl_access(&snap, owner_member, &st));
    assert!(character_has_structure_acl_access(&snap, ally_member, &st));
    assert!(character_has_structure_acl_access(&snap, neutral_member, &st));
    assert!(character_has_structure_acl_access(&snap, zero_standing_member, &st));
    assert!(!character_has_structure_acl_access(&snap, hostile_standing_member, &st));
    assert!(!character_has_structure_acl_access(&snap, war_aggressor_member, &st));
    assert!(!character_has_structure_acl_access(&snap, war_defender_member, &st));
    assert!(!character_has_structure_acl_access(&snap, 999_888_777, &st)); // unknown char

    // When both owner_corp and char have alliance_id == None, None == None must NOT grant alliance bypass.
    snap.corporations.get_mut(&owner_corp).unwrap().alliance_id = None;
    assert!(!character_has_structure_acl_access(&snap, no_ally_negative_member, &st));
    snap.corporations.get_mut(&owner_corp).unwrap().alliance_id = Some(alliance_id);

    // Explicit docking deny list blocks even owner corp members.
    snap.structure_docking_acl_denied
        .entry(struct_id)
        .or_default()
        .insert(owner_member);
    assert!(!character_has_structure_acl_access(&snap, owner_member, &st));
    snap.structure_docking_acl_denied.remove(&struct_id);

    // Destroyed state always denies.
    let mut destroyed_st = st.clone();
    destroyed_st.state = "Destroyed".into();
    assert!(!character_has_structure_acl_access(&snap, owner_member, &destroyed_st));

    // 2. `can_caller_view_structure_acl`
    assert!(can_caller_view_structure_acl(&snap, 999_888_777, npc_station, None));
    assert!(can_caller_view_structure_acl(&snap, 0, struct_id, Some(now)));
    assert!(can_caller_view_structure_acl(&snap, -1, struct_id, Some(now)));
    assert!(can_caller_view_structure_acl(&snap, neutral_member, struct_id, Some(now)));
    assert!(!can_caller_view_structure_acl(&snap, hostile_standing_member, struct_id, Some(now)));

    // Destroyed structure returns false for all callers (including <= 0).
    snap.structures.get_mut(&struct_id).unwrap().state = "Destroyed".into();
    assert!(!can_caller_view_structure_acl(&snap, 0, struct_id, None));
    assert!(!can_caller_view_structure_acl(&snap, owner_member, struct_id, None));
    snap.structures.get_mut(&struct_id).unwrap().state = "ShieldVulnerable".into();

    // Access profile blocking caller even when basic ACL allows, and blocking char 0 too.
    snap.item_custom_names.insert(
        -7_700_001,
        serde_json::json!({
            "access_profiles": {
                struct_id.to_string(): {
                    "blocked_characters": [neutral_member]
                }
            }
        })
        .to_string(),
    );
    assert!(!can_caller_view_structure_acl(&snap, neutral_member, struct_id, Some(now)));
    assert!(can_caller_view_structure_acl(&snap, zero_standing_member, struct_id, Some(now)));
    assert!(can_caller_view_structure_acl(&snap, -1, struct_id, Some(now)));
    snap.item_custom_names.insert(
        -7_700_001,
        serde_json::json!({
            "access_profiles": {
                struct_id.to_string(): {
                    "blocked_characters": [0]
                }
            }
        })
        .to_string(),
    );
    assert!(!can_caller_view_structure_acl(&snap, 0, struct_id, Some(now)));
    assert!(!can_caller_view_structure_acl(&snap, -5, struct_id, Some(now)));
    snap.item_custom_names.remove(&-7_700_001);

    // 3. `can_caller_view_market_location{,_at}` & `verify_structure_market_query_access`
    assert!(can_caller_view_market_location(&snap, hostile_standing_member, npc_station));
    assert!(can_caller_view_market_location_at(Some(&ctx), &snap, 0, npc_station, Some(now)));
    assert!(verify_structure_market_query_access(Some(&ctx), &snap, 0, 999_999_999, false).is_ok());
    let not_found_err =
        verify_structure_market_query_access(Some(&ctx), &snap, owner_member, 999_999_999, true)
            .unwrap_err();
    assert_eq!(not_found_err.code, "StructureNotFound");

    // Without online market hub module -> false / StructureServiceAccessDenied
    assert!(!can_caller_view_market_location(&snap, owner_member, struct_id));
    let no_mkt_err =
        verify_structure_market_query_access(Some(&ctx), &snap, owner_member, struct_id, true)
            .unwrap_err();
    assert_eq!(no_mkt_err.code, "StructureServiceAccessDenied");

    // Install Standup Market Hub I (35892) in ServiceSlot0 (164)
    snap.items.insert(
        mkt_mod_id,
        InventoryItemRecord {
            item_id: mkt_mod_id,
            type_id: 35_892,
            owner_id: owner_corp,
            location_id: struct_id,
            flag: InventoryFlag::ServiceSlot0,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        },
    );
    assert!(can_caller_view_market_location(&snap, owner_member, struct_id));
    assert!(can_caller_view_market_location_at(Some(&ctx), &snap, neutral_member, struct_id, Some(now)));
    assert!(can_caller_view_market_location_at(Some(&ctx), &snap, 0, struct_id, Some(now)));
    assert!(can_caller_view_market_location_at(Some(&ctx), &snap, -1, struct_id, Some(now)));
    assert!(!can_caller_view_market_location_at(Some(&ctx), &snap, hostile_standing_member, struct_id, Some(now)));
    assert!(verify_structure_market_query_access(Some(&ctx), &snap, neutral_member, struct_id, true).is_ok());
    assert!(verify_structure_market_query_access(None, &snap, neutral_member, struct_id, true).is_ok());
    assert_eq!(
        verify_structure_market_query_access(Some(&ctx), &snap, hostile_standing_member, struct_id, true)
            .unwrap_err()
            .code,
        "StructureServiceAccessDenied"
    );

    // Non-market hull (35832 Astrahus Medium) fails `structure_allows_market_orders` when `ctx` is Some
    snap.structures.get_mut(&struct_id).unwrap().type_id = 35_832;
    assert!(!can_caller_view_market_location_at(Some(&ctx), &snap, owner_member, struct_id, Some(now)));
    assert_eq!(
        verify_structure_market_query_access(Some(&ctx), &snap, owner_member, struct_id, true)
            .unwrap_err()
            .code,
        "StructureServiceAccessDenied"
    );
    snap.structures.get_mut(&struct_id).unwrap().type_id = 35_826;

    // `SETTING_MARKET_TAX` = false denies Market service even when Docking is allowed
    snap.item_custom_names.insert(
        -7_700_001,
        serde_json::json!({
            "access_profiles": {
                struct_id.to_string(): {
                    "general_settings": { "4": false }
                }
            }
        })
        .to_string(),
    );
    assert!(!can_caller_view_market_location_at(Some(&ctx), &snap, neutral_member, struct_id, Some(now)));
    assert!(!can_caller_view_market_location(&snap, neutral_member, struct_id));
    snap.item_custom_names.remove(&-7_700_001);

    // Destroyed structure rejects market visibility and query
    snap.structures.get_mut(&struct_id).unwrap().state = "Destroyed".into();
    assert!(!can_caller_view_market_location(&snap, owner_member, struct_id));
    assert_eq!(
        verify_structure_market_query_access(None, &snap, owner_member, struct_id, true)
            .unwrap_err()
            .code,
        "StructureServiceAccessDenied"
    );
    snap.structures.get_mut(&struct_id).unwrap().state = "ShieldVulnerable".into();

    // 4. `primary_online_industry_activity`
    let st_ref = snap.structures[&struct_id].clone();
    assert_eq!(primary_online_industry_activity(&snap, &st_ref), None);

    snap.items.insert(
        ind_mod_id,
        InventoryItemRecord {
            item_id: ind_mod_id,
            type_id: 35_878, // Standup Manufacturing Plant I (activity 1)
            owner_id: owner_corp,
            location_id: struct_id,
            flag: InventoryFlag::ServiceSlot1,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        },
    );
    assert_eq!(primary_online_industry_activity(&snap, &st_ref), Some(1));

    // Swap to Composite Reactor (35882 -> activity 9)
    snap.items.get_mut(&ind_mod_id).unwrap().type_id = 35_882;
    assert_eq!(primary_online_industry_activity(&snap, &st_ref), Some(9));

    // Destroyed overrides online module -> None
    assert_eq!(primary_online_industry_activity(&snap, &destroyed_st), None);
}

#[test]
fn domain_market_acl_contract_visibility_party_and_region_resolution() {
    use eve_server::domain::market_acl::{
        contract_in_region, is_character_party_to_contract, is_contract_visible_to_character,
        is_public_available_contract,
    };
    use eve_db::WorldStateSnapshot;
    use eve_sde::SdeRegistry;

    let sde = SdeRegistry::with_canonical_seed();
    let mut snap = WorldStateSnapshot::default();
    let issuer = 91_600_001_i64;
    let issuer_corp = 98_600_001_i64;
    let other_char = 91_600_002_i64;
    let other_corp = 98_600_002_i64;
    let corp_peer = 91_600_003_i64;
    let ally_id = 99_600_001_i64;

    let seed_ch = eve_db::WorldRepository::with_demo_seed()
        .with_snapshot(|s| s.characters.values().next().cloned().expect("seed char"));
    for (cid, corp, ally) in [
        (issuer, issuer_corp, Some(ally_id)),
        (corp_peer, issuer_corp, Some(ally_id)),
        (other_char, other_corp, Some(ally_id)),
    ] {
        let mut ch = seed_ch.clone();
        ch.standings.clear();
        ch.character_id = cid;
        ch.name = format!("C{cid}");
        ch.corporation_id = corp;
        ch.alliance_id = ally;
        snap.characters.insert(cid, ch);
    }
    let mut issuer_corp_rec = eve_db::CorporationRecord::new(issuer_corp, "IssuerCorp", "ISRC", issuer);
    issuer_corp_rec.alliance_id = Some(ally_id);
    issuer_corp_rec.members = [issuer, corp_peer].into_iter().collect();
    snap.corporations.insert(issuer_corp, issuer_corp_rec);
    let mut other_corp_rec = eve_db::CorporationRecord::new(other_corp, "OtherCorp", "OTHC", other_char);
    other_corp_rec.alliance_id = Some(ally_id);
    other_corp_rec.members = [other_char].into_iter().collect();
    snap.corporations.insert(other_corp, other_corp_rec);
    let mut ally_rec = eve_db::AllianceRecord::default();
    ally_rec.alliance_id = ally_id;
    ally_rec.executor_corp_id = issuer_corp;
    ally_rec.member_corp_ids = [issuer_corp, other_corp].into_iter().collect();
    snap.alliances.insert(ally_id, ally_rec);

    let base = ContractRecord {
        contract_id: 1,
        issuer_id: issuer,
        issuer_corp_id: issuer_corp,
        assignee_id: 0,
        availability: "Public".into(),
        status: "Outstanding".into(),
        ..Default::default()
    };

    // 1. `is_public_available_contract`
    assert!(is_public_available_contract(&base));
    let mut empty_avail = base.clone();
    empty_avail.availability = "".into();
    assert!(is_public_available_contract(&empty_avail));
    let mut lower_pub = base.clone();
    lower_pub.availability = "public".into();
    assert!(is_public_available_contract(&lower_pub));
    let mut assigned_pub = base.clone();
    assigned_pub.assignee_id = other_char;
    assert!(!is_public_available_contract(&assigned_pub));
    let mut personal_unassigned = base.clone();
    personal_unassigned.availability = "Personal".into();
    assert!(!is_public_available_contract(&personal_unassigned));

    // 2. `is_contract_visible_to_character`
    let mut priv_c = base.clone();
    priv_c.availability = "Personal".into();
    priv_c.assignee_id = 777_777;
    assert!(is_contract_visible_to_character(&priv_c, issuer, 0, None));
    assert!(!is_contract_visible_to_character(&priv_c, other_char, other_corp, Some(ally_id)));

    // Assigned to char / corp (!= 0) / alliance (Some(a) && a != 0)
    priv_c.assignee_id = other_char;
    assert!(is_contract_visible_to_character(&priv_c, other_char, 0, None));
    priv_c.assignee_id = other_corp;
    assert!(is_contract_visible_to_character(&priv_c, 999, other_corp, None));
    assert!(!is_contract_visible_to_character(&priv_c, 999, 0, None));
    priv_c.assignee_id = ally_id;
    assert!(is_contract_visible_to_character(&priv_c, 999, 0, Some(ally_id)));
    assert!(!is_contract_visible_to_character(&priv_c, 999, 0, Some(0)));

    // Unassigned Corporation / Alliance / Private / Unknown availability
    let mut corp_c = base.clone();
    corp_c.availability = "Corporation".into();
    corp_c.assignee_id = 0;
    assert!(is_contract_visible_to_character(&corp_c, corp_peer, issuer_corp, None));
    assert!(!is_contract_visible_to_character(&corp_c, other_char, other_corp, None));
    corp_c.issuer_corp_id = 0;
    assert!(!is_contract_visible_to_character(&corp_c, 999, 0, None));

    let mut ally_c = base.clone();
    ally_c.availability = "Alliance".into();
    assert!(!is_contract_visible_to_character(&ally_c, 999, 0, None));
    assert!(!is_contract_visible_to_character(&ally_c, other_char, other_corp, Some(ally_id)));
    assert!(!is_contract_visible_to_character(&ally_c, other_char, other_corp, Some(0)));

    let mut private_c = base.clone();
    private_c.availability = "Private".into();
    assert!(!is_contract_visible_to_character(&private_c, other_char, other_corp, Some(ally_id)));

    let mut custom_c = base.clone();
    custom_c.availability = "Regional".into();
    assert!(!is_contract_visible_to_character(&custom_c, other_char, other_corp, None));

    // 3. `is_character_party_to_contract`
    let mut party_c = ContractRecord {
        contract_id: 2,
        issuer_id: issuer,
        issuer_corp_id: issuer_corp,
        for_corp: true,
        availability: "Personal".into(),
        ..Default::default()
    };
    // issuer with `for_corp == true` is ONLY party if matching corp/acceptor/etc; remove issuer's corp from snap temporarily:
    snap.characters.get_mut(&issuer).unwrap().corporation_id = 98_600_999;
    assert!(!is_character_party_to_contract(&snap, issuer, &party_c));
    party_c.for_corp = false;
    assert!(is_character_party_to_contract(&snap, issuer, &party_c));
    snap.characters.get_mut(&issuer).unwrap().corporation_id = issuer_corp;

    party_c.issuer_id = 1;
    assert!(!is_character_party_to_contract(&snap, other_char, &party_c));
    party_c.acceptor_id = Some(other_char);
    assert!(is_character_party_to_contract(&snap, other_char, &party_c));
    party_c.acceptor_id = None;
    party_c.assignee_id = other_char;
    assert!(is_character_party_to_contract(&snap, other_char, &party_c));
    party_c.assignee_id = 0;
    party_c.current_bidder_id = Some(other_char);
    assert!(is_character_party_to_contract(&snap, other_char, &party_c));
    party_c.current_bidder_id = None;
    party_c.bid_history = vec![(other_char, IskCents(10_000), 1)];
    assert!(is_character_party_to_contract(&snap, other_char, &party_c));
    party_c.bid_history.clear();

    // Corp assignee & corp availability
    party_c.assignee_id = other_corp;
    assert!(is_character_party_to_contract(&snap, other_char, &party_c));
    party_c.assignee_id = 0;
    party_c.availability = "Corporation".into();
    assert!(is_character_party_to_contract(&snap, corp_peer, &party_c));
    assert!(!is_character_party_to_contract(&snap, other_char, &party_c));

    // Alliance assignee (with non-zero alliance vs zero alliance)
    party_c.availability = "Personal".into();
    party_c.assignee_id = ally_id;
    assert!(is_character_party_to_contract(&snap, other_char, &party_c));
    assert!(!is_character_party_to_contract(&snap, 888_888_888, &party_c)); // missing char

    // 4. `contract_in_region`
    let jita_station = 60_003_760_i64;
    let forge_region = sde.stations[&jita_station].region_id;
    assert!(contract_in_region(&sde, &snap, jita_station, forge_region));
    assert!(!contract_in_region(&sde, &snap, jita_station, forge_region + 1));

    let struct_id = 1_066_500_009_i64;
    let perimeter_sys = 30_000_144_u32;
    let sys_region = sde.solar_systems[&perimeter_sys].region_id;
    snap.structures.insert(
        struct_id,
        UpwellStructureRecord {
            structure_id: struct_id,
            type_id: 35_832,
            owner_corp_id: issuer_corp,
            solar_system_id: perimeter_sys,
            name: "Perim".into(),
            position: [0.0; 3],
            state: "ShieldVulnerable".into(),
            quantum_core_installed: true,
            fuel_blocks: 10,
            shield_hp: 100.0,
            armor_hp: 100.0,
            hull_hp: 100.0,
            reinforced_until_unix: 0,
            last_damage_tick: 0,
            last_damage_unix: 0,
            self_destruct_at_unix: None,
        },
    );
    assert!(contract_in_region(&sde, &snap, struct_id, sys_region));
    assert!(!contract_in_region(&sde, &snap, struct_id, sys_region + 99));
    assert!(!contract_in_region(&sde, &snap, 77_777_777, forge_region));
}

mod quasar_sso_switch_and_c9_wire_tests {
    use bytes::{Buf, Bytes, BytesMut};
    use eve_db::accounts::{hmac_sha256, sha256_bytes};
    use eve_db::base64url_encode_no_pad;
    use eve_esi::esi::{EsiHttpRequest, EsiRouter};
    use eve_machonet::SessionState;
    use eve_proto::quasar::{
        AuthoritativeContext, EvePublicEvent, EvePublicNotice, EvePublicRequest,
        EvePublicResponse, GoogleAny, QuasarMessage, WireField, WireMessage, WireValue,
        TYPE_GOOGLEAPIS_PREFIX,
    };
    use eve_proto::PyRep;
    use eve_server::quasar_gateway::{NoticeScope, STATUS_FORBIDDEN, STATUS_OK};
    use eve_server::router::ServerContext;
    use eve_server::sso::handle_http_request;
    use eve_quasar_grpc::quasar_grpc::{frame_grpc_message, handle_quasar_grpc_connection};
    use http::{Request, StatusCode};
    use serde_json::Value;
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tokio::net::{TcpListener, TcpStream};

    fn sign_hs256(header_json: &str, payload_json: &str, secret: &[u8]) -> String {
        let signing_input = format!(
            "{}.{}",
            base64url_encode_no_pad(header_json.as_bytes()),
            base64url_encode_no_pad(payload_json.as_bytes())
        );
        let sig = hmac_sha256(secret, signing_input.as_bytes());
        format!("{signing_input}.{}", base64url_encode_no_pad(&sig))
    }

    fn auth_ctx_opt(
        uid: u64,
        cid: Option<i64>,
        corp_id: Option<i64>,
        now_u: u64,
    ) -> AuthoritativeContext {
        AuthoritativeContext::for_session_at(
            Some(uid as i32),
            cid.map(|c| c as u32),
            corp_id.map(|c| c as u32),
            0,
            "tranquility",
            vec![7; 16],
            now_u,
        )
    }

    async fn spawn_grpc_server(ctx: Arc<ServerContext>) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            while let Ok((sock, _)) = listener.accept().await {
                let c = Arc::clone(&ctx);
                tokio::spawn(async move {
                    let _ = handle_quasar_grpc_connection(sock, c).await;
                });
            }
        });
        addr
    }

    async fn wire_rpc(
        ctx: &ServerContext,
        sess: &mut SessionState,
        service: &str,
        method: &str,
        args: &[PyRep],
        kwargs: &HashMap<String, PyRep>,
    ) -> Result<PyRep, eve_proto::BridgeRpcError> {
        let mut harness = crate::common::borrow_wire_harness(ctx, sess)
            .with_mode(eve_testkit::client_harness::ContractValidationMode::ReportOnly);
        harness.transport_mut().preserve_char_notifications = true;
        harness
            .call_exchange(service, None, method, args, kwargs)
            .await
            .result
            .map_err(|err| eve_proto::BridgeRpcError::new(err.code, err.message))
    }

    async fn read_single_grpc_response(rsp: http::Response<h2::RecvStream>) -> EvePublicResponse {
        let mut body = rsp.into_body();
        let mut buf = BytesMut::new();
        while let Some(chunk) = body.data().await {
            buf.extend_from_slice(&chunk.expect("data chunk"));
        }
        let len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
        buf.advance(5);
        EvePublicResponse::decode_proto(&buf.split_to(len)).expect("decode EvePublicResponse")
    }

    #[tokio::test]
    async fn c9_audit_member_and_dev_index_direct_handler_wire_shapes() {
        let ctx = ServerContext::new()
            .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
            .with_service_layer_bundle(eve_server_social::service_layer_bundle());
        let corp_id = 98_000_001_i64;
        eve_testkit::legal_fixture::seed_legal_corp_member(
            &ctx.db,
            90_000_001,
            corp_id,
            "C9 Audit Corp",
            "C9AC",
            false,
            u64::MAX,
            None,
        );
        eve_testkit::legal_fixture::seed_legal_corp_member(
            &ctx.db,
            90_000_002,
            corp_id,
            "C9 Audit Corp",
            "C9AC",
            false,
            0,
            None,
        );
        let uid = ctx.db.with_mut_snapshot(|snap| {
            let uid = snap.characters.get(&90_000_001).unwrap().user_id;
            snap.corp_governance.entry(corp_id).or_default().role_audit_log.push((
                90_000_002,
                90_000_001,
                0,
                1,
                1_800_025_000,
            ));
            let st = snap.system_states.entry(30_000_144).or_default();
            st.military_index = 4;
            st.industrial_index = 5;
            st.strategic_index = 1;
            uid
        });
        let mut sess = SessionState::new(93_601);
        sess.user_id = Some(uid);
        sess.character_id = Some(90_000_001);
        ctx.sync_session(&mut sess);
        let kw = HashMap::new();

        let audit = wire_rpc(
            &ctx,
            &mut sess,
            "corpmgr",
            "AuditMember",
            &[PyRep::Integer(90_000_002)],
            &kw,
        )
        .await
        .expect("corpmgr.AuditMember");
        let PyRep::Tuple(parts) = audit else {
            panic!("expected 2-tuple from AuditMember");
        };
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], parts[1]);
        assert!(matches!(&parts[0], PyRep::Rowset { rows, .. } if rows.len() == 1));

        let dev = wire_rpc(
            &ctx,
            &mut sess,
            "devIndexManager",
            "GetAllDevelopmentIndices",
            &[],
            &kw,
        )
        .await
        .expect("devIndexManager.GetAllDevelopmentIndices");
        let PyRep::Dict(entries) = dev else {
            panic!("expected Dict from GetAllDevelopmentIndices");
        };
        let (_, entry) = entries
            .iter()
            .find(|(k, _)| *k == PyRep::Integer(30_000_144))
            .expect("system 30000144 dev index entry");
        assert_eq!(entry.dict_get("militaryPoints"), Some(&PyRep::Integer(4_000)));
        assert_eq!(entry.dict_get("industrialPoints"), Some(&PyRep::Integer(5_000)));
        assert_eq!(entry.dict_get("claimedFor"), Some(&PyRep::Integer(1)));
    }

    #[tokio::test]
    async fn quasar_sso_zero_char_and_multichar_switching_work_while_blocking_impersonation() {
        let ctx = Arc::new(
            ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()),
        );
        let now_u = ctx.now_unix();
        let zero_uid = ctx.db.provision_player_account("zero_char_acct", "pass_zero");
        let multi_uid = ctx.db.provision_player_account("multi_char_acct", "pass_multi");
        let other_uid = ctx.db.provision_player_account("other_char_acct", "pass_other");
        let (char_a, char_b, victim_char, new_cid) =
            (92_100_001i64, 92_100_002i64, 92_100_003i64, 92_100_004i64);

        ctx.db.with_mut_snapshot(|snap| {
            for (cid, name, uid) in [
                (char_a, "MultiAlpha", multi_uid),
                (char_b, "MultiBeta", multi_uid),
                (victim_char, "OtherPilot", other_uid),
            ] {
                let mut ch = snap.characters[&90_000_001].clone();
                ch.character_id = cid;
                ch.name = name.into();
                ch.user_id = uid;
                ch.corporation_id = 1_000_009;
                snap.characters.insert(cid, ch);
            }
        });

        let verifier = "pkce_zero_char_verifier_0123456789abcdef_xyz";
        let challenge = base64url_encode_no_pad(&sha256_bytes(verifier.as_bytes()));
        let mut json_hdrs = HashMap::new();
        json_hdrs.insert("content-type".into(), "application/json".into());
        let auth_resp = handle_http_request(
            &ctx,
            "POST",
            "/v2/oauth/authorize",
            &json_hdrs,
            serde_json::to_vec(&serde_json::json!({
                "client_id": "eveLauncherTQ",
                "redirect_uri": "http://127.0.0.1/cb",
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "scope": ["esi-wallet.read_character_wallet.v1"],
                "username": "zero_char_acct",
                "password": "pass_zero"
            }))
            .unwrap()
            .as_slice(),
        );
        assert_eq!(auth_resp.status_code, 302);
        let loc = auth_resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("location"))
            .map(|(_, v)| v.as_str())
            .unwrap();
        let code = loc.split("code=").nth(1).unwrap().split('&').next().unwrap();

        let tok_resp = handle_http_request(
            &ctx,
            "POST",
            "/v2/oauth/token",
            &json_hdrs,
            serde_json::to_vec(&serde_json::json!({
                "grant_type": "authorization_code",
                "code": code,
                "client_id": "eveLauncherTQ",
                "redirect_uri": "http://127.0.0.1/cb",
                "code_verifier": verifier
            }))
            .unwrap()
            .as_slice(),
        );
        assert_eq!(tok_resp.status_code, 200);
        let tok_json: Value = serde_json::from_slice(&tok_resp.body).unwrap();
        let zero_jwt = tok_json["access_token"].as_str().unwrap().to_string();

        let mut bearer_hdrs = HashMap::new();
        bearer_hdrs.insert("authorization".into(), format!("Bearer {zero_jwt}"));
        let verify_resp = handle_http_request(&ctx, "GET", "/v2/oauth/verify", &bearer_hdrs, b"");
        assert_eq!(verify_resp.status_code, 200);
        let verify_json: Value = serde_json::from_slice(&verify_resp.body).unwrap();
        assert_eq!(verify_json["TokenType"], "User");
        assert_eq!(verify_json["CharacterID"], 0);

        let esi = EsiRouter::new(Arc::clone(&ctx));
        let mut esi_req = EsiHttpRequest::new("GET", "/latest/characters/90000001/wallet/");
        esi_req
            .headers
            .insert("authorization".into(), format!("Bearer {zero_jwt}"));
        assert_eq!(esi.handle_request(&esi_req).status_code, 403);

        let secret_check = sign_hs256(
            r#"{"alg":"HS256","typ":"JWT"}"#,
            &format!(r#"{{"sub":"CHARACTER:EVE:0","exp":{}}}"#, now_u + 600),
            b"dev",
        );
        assert!(ctx.db.verify_quasar_bearer_jwt(&secret_check, now_u).is_err());

        let addr = spawn_grpc_server(Arc::clone(&ctx)).await;
        let tcp = TcpStream::connect(addr).await.unwrap();
        let (mut client, conn) = h2::client::handshake(tcp).await.unwrap();
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let uid_payload = WireMessage {
            fields: vec![WireField {
                field_number: 1,
                value: WireValue::Varint(zero_uid),
            }],
        }
        .encode();
        let user_req = EvePublicRequest {
            authoritative_context: Some(auth_ctx_opt(zero_uid, None, None, now_u)),
            payload: Some(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserRequest"),
                value: uid_payload.clone(),
            }),
            ..Default::default()
        };
        let req = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {zero_jwt}"))
            .body(())
            .unwrap();
        let (rsp_fut, mut send_body) = client.send_request(req, false).unwrap();
        send_body
            .send_data(frame_grpc_message(&user_req.encode_proto()), true)
            .unwrap();
        assert_eq!(
            read_single_grpc_response(rsp_fut.await.unwrap()).await.status_code,
            STATUS_OK
        );

        let notice_req = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Notices/Consume")
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {zero_jwt}"))
            .body(())
            .unwrap();
        let (notice_rsp_fut, mut notice_send) = client.send_request(notice_req, false).unwrap();
        notice_send
            .send_data(Bytes::from_static(&[0, 0, 0, 0, 0]), false)
            .unwrap();
        let notice_rsp = notice_rsp_fut.await.unwrap();
        assert_eq!(notice_rsp.status(), StatusCode::OK);
        let mut notice_body = notice_rsp.into_body();

        ctx.db.with_mut_snapshot(|snap| {
            let mut ch = snap.characters[&90_000_001].clone();
            ch.character_id = new_cid;
            ch.name = "FreshlyCreated".into();
            ch.user_id = zero_uid;
            ch.corporation_id = 1_000_009;
            snap.characters.insert(new_cid, ch);
        });
        let mut macho_sess = SessionState::new(99_472);
        macho_sess.user_id = Some(zero_uid);
        ctx.db
            .acquire_online_lock(zero_uid, 99_472, Some(new_cid), true, now_u)
            .unwrap();
        let sel_res = wire_rpc(
            &ctx,
            &mut macho_sess,
            "charUnboundMgr",
            "SelectCharacterID",
            &[PyRep::Integer(new_cid)],
            &HashMap::new(),
        )
        .await
        .expect("charUnboundMgr.SelectCharacterID");
        assert!(matches!(sel_res, PyRep::KeyVal(_)));

        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let _ = ctx.quasar_gateway.publish_notice(
            NoticeScope::Character(new_cid as u32),
            GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.test.NewCharNotice"),
                value: vec![0x08, 0x2A],
            },
            now_u,
        );
        let mut saw_new_char_notice = false;
        for _ in 0..8 {
            let chunk = tokio::time::timeout(std::time::Duration::from_secs(3), notice_body.data())
                .await
                .expect("notice timeout")
                .expect("notice stream open")
                .expect("notice frame");
            let mut offset = 0usize;
            while offset + 5 <= chunk.len() {
                let n_len = u32::from_be_bytes([
                    chunk[offset + 1],
                    chunk[offset + 2],
                    chunk[offset + 3],
                    chunk[offset + 4],
                ]) as usize;
                let end = offset + 5 + n_len;
                if end > chunk.len() {
                    break;
                }
                let decoded_notice = EvePublicNotice::decode_proto(&chunk[offset + 5..end]).unwrap();
                if decoded_notice
                    .payload
                    .as_ref()
                    .is_some_and(|p| p.type_url.ends_with("eve_public.test.NewCharNotice"))
                {
                    saw_new_char_notice = true;
                    break;
                }
                offset = end;
            }
            if saw_new_char_notice {
                break;
            }
        }
        assert!(
            saw_new_char_notice,
            "expected eve_public.test.NewCharNotice on upgraded stream"
        );

        let code_m = ctx
            .db
            .authorize_pkce(
                "multi_char_acct",
                "pass_multi",
                char_a,
                "eveLauncherTQ",
                "http://127.0.0.1/cb",
                Vec::new(),
                &challenge,
                "S256",
                now_u,
            )
            .unwrap();
        let multi_jwt = ctx
            .db
            .exchange_pkce_code(&code_m, "eveLauncherTQ", verifier, now_u)
            .unwrap()
            .access_token;

        let multi_uid_payload = WireMessage {
            fields: vec![WireField {
                field_number: 1,
                value: WireValue::Varint(multi_uid),
            }],
        }
        .encode();
        let switch_to_b_req = EvePublicRequest {
            authoritative_context: Some(auth_ctx_opt(multi_uid, Some(char_b), Some(1_000_009), now_u)),
            payload: Some(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}eve_public.character.GetNamesByUserRequest"),
                value: multi_uid_payload,
            }),
            ..Default::default()
        };
        let req_b = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {multi_jwt}"))
            .body(())
            .unwrap();
        let (rsp_b_fut, mut send_b) = client.send_request(req_b, false).unwrap();
        send_b
            .send_data(frame_grpc_message(&switch_to_b_req.encode_proto()), true)
            .unwrap();
        assert_eq!(
            read_single_grpc_response(rsp_b_fut.await.unwrap()).await.status_code,
            STATUS_OK
        );

        let ev_b = EvePublicEvent {
            authoritative_context: Some(auth_ctx_opt(multi_uid, Some(char_b), Some(1_000_009), now_u)),
            ..Default::default()
        };
        let req_ev_b = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Events/Publish")
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {multi_jwt}"))
            .body(())
            .unwrap();
        let (rsp_ev_b_fut, mut send_ev_b) = client.send_request(req_ev_b, false).unwrap();
        send_ev_b
            .send_data(frame_grpc_message(&ev_b.encode_proto()), true)
            .unwrap();
        let ev_b_rsp = rsp_ev_b_fut.await.unwrap();
        assert_eq!(ev_b_rsp.status(), StatusCode::OK);
        let ev_ack = ev_b_rsp.into_body().data().await.unwrap().unwrap();
        assert_eq!(&ev_ack[..5], &[0, 0, 0, 0, 0]);

        let spoof_req = EvePublicRequest {
            authoritative_context: Some(auth_ctx_opt(
                multi_uid,
                Some(victim_char),
                Some(1_000_009),
                now_u,
            )),
            payload: switch_to_b_req.payload.clone(),
            ..Default::default()
        };
        let req_spoof = Request::builder()
            .method("POST")
            .uri("http://127.0.0.1/eve_public.gateway.Requests/Send")
            .header("content-type", "application/grpc")
            .header("authorization", format!("Bearer {multi_jwt}"))
            .body(())
            .unwrap();
        let (rsp_sp_fut, mut send_sp) = client.send_request(req_spoof, false).unwrap();
        send_sp
            .send_data(frame_grpc_message(&spoof_req.encode_proto()), true)
            .unwrap();
        assert_eq!(
            read_single_grpc_response(rsp_sp_fut.await.unwrap()).await.status_code,
            STATUS_FORBIDDEN
        );
    }
}
