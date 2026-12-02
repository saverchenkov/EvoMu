//! Targeted unit and mutation-killing tests for `snapshot_ext.rs`.

use super::*;

fn sample_character(char_id: i64, user_id: u64, corp_id: i64, alliance_id: Option<i64>) -> CharacterRecord {
    CharacterRecord {
        character_id: char_id,
        user_id,
        name: format!("Pilot {char_id}"),
        corporation_id: corp_id,
        alliance_id,
        war_faction_id: None,
        station_id: Some(60_003_760),
        structure_id: None,
        solar_system_id: 30_000_142,
        constellation_id: 20_000_020,
        region_id: 10_000_002,
        active_ship_id: 200_000_001,
        balance: IskCents::from_isk(1_000),
        plex_balance: 0,
        loyalty_points: HashMap::new(),
        standings: HashMap::new(),
        security_status: 0.0,
        clone_grade: 1,
        home_station_id: 60_003_760,
        race_id: 1,
        bloodline_id: 1,
        ancestry_id: 1,
        school_id: 17,
        neural: NeuralAttributes::default(),
        skill_points: 400_000.0,
        activity_status: None,
        free_skill_points: 0.0,
        last_clone_jump_unix: 0,
        jump_fatigue_minutes: 0.0,
        jump_cooldown_until_unix: 0,
        jump_fatigue_until_unix: 0,
        description: String::new(),
        title: String::new(),
        gender: 1,
        create_date_unix: 1_700_000_000,
        fleet_id: None,
        autopilot_waypoints: Vec::new(),
        version: 1,
        system_epoch: 1,
    }
}

fn sample_item(item_id: i64, type_id: u32, owner_id: i64, location_id: i64, flag: InventoryFlag, qty: i32) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity: qty,
        singleton: qty == 1,
        version: 1,
        dynamic_attributes: HashMap::new(),
        source_mutaplasmid_id: None,
        insured_payout_isk: 0.0,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
    }
}

#[test]
fn starbase_defaults_market_history_helpers_and_date_formatting() {
    let sb = StarbaseDetailSettings::default();
    assert!(sb.allow_corporation_members);
    assert!(sb.allow_alliance_members);
    assert!(!sb.use_alliance_standings);
    assert!(!sb.attack_if_other_security_status_dropping);
    assert!(sb.attack_if_at_war);
    assert_eq!(sb.fuel_bay_view, "corp");
    assert_eq!(sb.fuel_bay_take, "corp");
    assert_eq!(sb.anchor, "corp");
    assert_eq!(sb.unanchor, "corp");
    assert_eq!(sb.online, "corp");
    assert_eq!(sb.offline, "corp");
    assert_eq!(sb.last_moon_process_unix, 0);

    let mut day = MarketHistoryDayRecord {
        date: "2026-01-15".into(),
        average: 100.0,
        highest: 125.0,
        lowest: 85.0,
        order_count: 4,
        volume: 50,
        open_price: None,
        close_price: None,
    };
    assert_eq!(day.open_isk(), 100.0);
    assert_eq!(day.high_isk(), 125.0);
    assert_eq!(day.low_isk(), 85.0);
    assert_eq!(day.close_isk(), 100.0);

    day.open_price = Some(92.5);
    day.close_price = Some(118.25);
    assert_eq!(day.open_isk(), 92.5);
    assert_eq!(day.close_isk(), 118.25);

    assert_eq!(unix_secs_to_date_string(0), "1970-01-01");
    assert_eq!(unix_secs_to_date_string(1_704_067_200), "2024-01-01");
    assert_eq!(unix_secs_to_date_string(1_700_000_000), "2023-11-14");
    assert_eq!(unix_secs_to_date_string(1_709_251_200), "2024-03-01");
}

#[test]
fn record_killmail_system_jump_and_system_kill_retention_boundaries() {
    let mut snap = WorldStateSnapshot::default();
    snap.alliances.insert(
        99_001,
        AllianceRecord {
            alliance_id: 99_001,
            executor_corp_id: 98_001,
            member_corp_ids: [98_001].into_iter().collect(),
            ..Default::default()
        },
    );
    snap.characters.insert(90_001, sample_character(90_001, 1, 98_001, Some(99_001)));
    snap.characters.insert(90_002, sample_character(90_002, 2, 98_002, None));
    // Unindexed `character.alliance_id` without a `snap.alliances` membership entry must not
    // synthesize an attacker alliance on killmail capture.
    snap.characters.insert(90_003, sample_character(90_003, 3, 98_003, Some(99_888)));

    let km = KillmailRecord {
        kill_id: 501,
        solar_system_id: 30_000_142,
        victim_character_id: 90_001,
        victim_corp_id: 1_000_001,
        victim_alliance_id: None,
        ship_type_id: 587,
        attacker_character_id: 90_002,
        attacker_corp_id: 1_000_002,
        attacker_alliance_id: Some(99_999),
        total_value_isk: 1_000_000.0,
        killed_unix: 0,
        affiliations_stamped: false,
    };
    snap.record_killmail(km, 1_750_000_123);
    let stored = &snap.killmails[&501];
    assert_eq!(stored.killed_unix, 1_750_000_123);
    assert_eq!(stored.victim_corp_id, 98_001);
    assert_eq!(stored.victim_alliance_id, Some(99_001));
    assert_eq!(stored.attacker_corp_id, 98_002);
    assert_eq!(stored.attacker_alliance_id, None);

    let unindexed_att_km = KillmailRecord {
        kill_id: 503,
        solar_system_id: 30_000_142,
        victim_character_id: 90_001,
        victim_corp_id: 1_000_001,
        victim_alliance_id: None,
        ship_type_id: 587,
        attacker_character_id: 90_003,
        attacker_corp_id: 1_000_003,
        attacker_alliance_id: Some(99_888),
        total_value_isk: 1_000.0,
        killed_unix: 0,
        affiliations_stamped: false,
    };
    snap.record_killmail(unindexed_att_km, 1_750_000_124);
    assert_eq!(snap.killmails[&503].attacker_corp_id, 98_003);
    assert_eq!(snap.killmails[&503].attacker_alliance_id, None);

    // Unknown pilot IDs preserve pre-populated structure/NPC affiliation
    let npc_km = KillmailRecord {
        kill_id: 502,
        solar_system_id: 30_000_142,
        victim_character_id: 0,
        victim_corp_id: 98_777,
        victim_alliance_id: Some(99_777),
        ship_type_id: 35832,
        attacker_character_id: 0,
        attacker_corp_id: 1_000_125,
        attacker_alliance_id: None,
        total_value_isk: 500_000_000.0,
        killed_unix: 0,
        affiliations_stamped: false,
    };
    snap.record_killmail(npc_km, 1_750_000_200);
    assert_eq!(snap.killmails[&502].victim_corp_id, 98_777);
    assert_eq!(snap.killmails[&502].victim_alliance_id, Some(99_777));

    // Jump & Kill 86,400s exact boundary test
    snap.record_system_jump(30_000_142, 90_001, 10_000);
    snap.record_system_jump(30_000_142, 90_002, 10_001);
    snap.record_system_jump(30_000_142, 90_001, 10_000 + 86_400);
    assert_eq!(snap.system_jump_events.len(), 3);
    snap.record_system_jump(30_000_142, 90_001, 10_000 + 86_401);
    assert_eq!(snap.system_jump_events.len(), 3);
    assert_eq!(snap.system_jump_events[0].timestamp_unix, 10_001);

    snap.record_system_kill(30_000_142, 1, 2, 0, 20_000);
    snap.record_system_kill(30_000_142, 0, 5, 1, 20_001);
    snap.record_system_kill(30_000_142, 2, 0, 0, 20_000 + 86_400);
    assert_eq!(snap.system_kill_events.len(), 3);
    snap.record_system_kill(30_000_142, 1, 1, 1, 20_000 + 86_401);
    assert_eq!(snap.system_kill_events.len(), 3);
    assert_eq!(snap.system_kill_events[0].timestamp_unix, 20_001);
}

#[test]
fn item_locks_saved_ships_colocation_and_consumability_predicates() {
    let mut snap = WorldStateSnapshot::default();
    let char_id = 90_001;
    let ship_id = 200_001;
    let mut ch = sample_character(char_id, 1, 98_001, None);
    ch.active_ship_id = ship_id;
    snap.characters.insert(char_id, ch);
    snap.items.insert(
        ship_id,
        sample_item(ship_id, 587, char_id, 60_003_760, InventoryFlag::Hangar, 1),
    );

    // Structure controller saved ship check
    assert!(!snap.is_structure_controller_saved_ship(0));
    assert!(!snap.is_structure_controller_saved_ship(-5));
    snap.item_custom_names.insert(
        -7_700_001,
        r#"{"active_pilot_by_structure":{"1000000000100":90001},"previous_ship_by_structure":{"1000000000100":200099,"1000000000200":200100}}"#.into(),
    );
    assert!(snap.is_structure_controller_saved_ship(200_099));
    assert!(!snap.is_structure_controller_saved_ship(200_100)); // structure 200 has no active pilot
    assert!(snap.is_character_boarded_or_saved_ship(char_id, None, ship_id));
    assert!(snap.is_character_boarded_or_saved_ship(char_id, Some(200_050), 200_050));
    assert!(snap.is_character_boarded_or_saved_ship(char_id, None, 200_099));
    assert!(!snap.is_character_boarded_or_saved_ship(char_id, None, 0));

    // Co-location docked vs space
    assert!(snap.is_ship_colocated_with_character(char_id, ship_id, Some(60_003_760)));
    assert!(!snap.is_ship_colocated_with_character(char_id, ship_id, Some(60_003_761)));
    assert!(!snap.is_ship_colocated_with_character(99_999, ship_id, Some(60_003_760)));
    assert!(!snap.is_ship_colocated_with_character(char_id, 999_999, Some(60_003_760)));

    snap.items.get_mut(&ship_id).unwrap().location_id = 30_000_142;
    assert!(snap.is_ship_colocated_with_character(char_id, ship_id, None));
    snap.items.get_mut(&ship_id).unwrap().location_id = 60_003_760;

    // Consumable item checks: Hangar & Ship Cargo, Locked flag, Contract/Job escrow
    let hangar_ore = sample_item(200_010, 1230, char_id, 60_003_760, InventoryFlag::Hangar, 100);
    let cargo_ore = sample_item(200_011, 1230, char_id, ship_id, InventoryFlag::Cargo, 50);
    let locked_ore = sample_item(200_012, 1230, char_id, 60_003_760, InventoryFlag::Locked, 10);
    let zero_qty_ore = sample_item(200_013, 1230, char_id, 60_003_760, InventoryFlag::Hangar, 0);
    snap.items.insert(hangar_ore.item_id, hangar_ore.clone());
    snap.items.insert(cargo_ore.item_id, cargo_ore.clone());

    assert!(snap.is_item_consumable_by(&hangar_ore, char_id, Some(60_003_760), Some(ship_id)));
    assert!(snap.is_item_consumable_by(&cargo_ore, char_id, Some(60_003_760), Some(ship_id)));
    assert!(!snap.is_item_consumable_by(&locked_ore, char_id, Some(60_003_760), Some(ship_id)));
    assert!(!snap.is_item_consumable_by(&zero_qty_ore, char_id, Some(60_003_760), Some(ship_id)));
    assert!(!snap.is_item_consumable_by(&snap.items[&ship_id], char_id, Some(60_003_760), Some(ship_id)));

    // Lock in contract and industry job
    snap.contracts.insert(
        701,
        ContractRecord {
            contract_id: 701,
            issuer_id: char_id,
            issuer_corp_id: 98_001,
            contract_type: "ItemExchange".into(),
            status: "Outstanding".into(),
            start_station_id: 60_003_760,
            end_station_id: 60_003_760,
            item_ids: vec![hangar_ore.item_id],
            date_issued_unix: 100,
            expiration_unix: 200,
            ..ContractRecord::default()
        },
    );
    assert!(snap.is_item_locked_in_contract_or_job(hangar_ore.item_id));
    assert!(!snap.is_item_consumable_by(&hangar_ore, char_id, Some(60_003_760), Some(ship_id)));

    snap.industry_jobs.insert(
        801,
        IndustryJobRecord {
            job_id: 801,
            installer_id: char_id,
            facility_id: 60_003_760,
            activity_id: 1,
            blueprint_item_id: cargo_ore.item_id,
            blueprint_type_id: 1230,
            product_type_id: 34,
            runs: 1,
            start_unix: 100,
            duration_seconds: 100,
            status: "Paused".into(),
            licensed_runs: Some(10),
            probability: Some(1.0),
            cost: Some(100.0),
            ..IndustryJobRecord::default()
        },
    );
    assert!(snap.is_item_locked_in_contract_or_job(cargo_ore.item_id));
    assert!(!snap.is_item_consumable_by(&cargo_ore, char_id, Some(60_003_760), Some(ship_id)));
}

#[test]
fn contract_expiration_courier_failure_and_id_counter_reconciliation() {
    let mut snap = WorldStateSnapshot::default();
    snap.characters.insert(90_001, sample_character(90_001, 1, 98_001, None));
    snap.characters.insert(90_002, sample_character(90_002, 2, 98_002, None));
    snap.corporations.insert(
        98_001,
        CorporationRecord {
            corporation_id: 98_001,
            name: "Issuer Corp".into(),
            ticker: "ISSR".into(),
            ceo_id: 90_001,
            tax_rate: 0.05,
            master_wallet: IskCents::from_isk(1_000),
            hq_station_id: Some(60_003_760),
            members: HashSet::from([90_001]),
            ..CorporationRecord::default()
        },
    );

    // 1. Auction contract expiration with winning bidder + deposit for corp issuer
    snap.items.insert(300_001, sample_item(300_001, 34, 98_001, 701, InventoryFlag::Locked, 100));
    snap.service_state_blobs.insert("contract_deposit:701".into(), "5000".into()); // 50 ISK
    snap.contracts.insert(
        701,
        ContractRecord {
            contract_id: 701,
            issuer_id: 90_001,
            issuer_corp_id: 98_001,
            contract_type: "Auction".into(),
            status: "Outstanding".into(),
            for_corp: true,
            availability: "Public".into(),
            start_station_id: 60_003_760,
            end_station_id: 60_003_760,
            price: IskCents::from_isk(100),
            buyout: IskCents::from_isk(500),
            current_bid: IskCents::from_isk(250),
            current_bidder_id: Some(90_002),
            item_ids: vec![300_001],
            date_issued_unix: 100,
            expiration_unix: 500,
            ..ContractRecord::default()
        },
    );
    assert_eq!(snap.resolve_expired_contract(701, 499), None);
    assert_eq!(snap.resolve_expired_contract(701, 500), Some("Completed"));
    assert_eq!(snap.corporations[&98_001].master_wallet, IskCents::from_isk(1_300));
    assert_eq!(snap.corporations[&98_001].wallet_divisions.len(), 7);
    assert_eq!(snap.items[&300_001].owner_id, 90_002);
    assert_eq!(snap.items[&300_001].location_id, 60_003_760);
    assert_eq!(snap.items[&300_001].flag, InventoryFlag::Hangar);

    // 2. Courier contract failure unwraps plastic wrap (3468) inside acceptor's ship
    snap.items.insert(300_010, sample_item(300_010, 587, 90_002, 30_000_142, InventoryFlag::None, 1));
    snap.items.insert(300_011, sample_item(300_011, 3468, 90_002, 300_010, InventoryFlag::Cargo, 1));
    snap.items.insert(300_012, sample_item(300_012, 34, 90_001, 300_011, InventoryFlag::Locked, 50));
    snap.contracts.insert(
        702,
        ContractRecord {
            contract_id: 702,
            issuer_id: 90_001,
            issuer_corp_id: 98_001,
            acceptor_id: Some(90_002),
            contract_type: "Courier".into(),
            status: "InProgress".into(),
            availability: "Public".into(),
            start_station_id: 60_003_760,
            end_station_id: 60_003_760,
            reward: IskCents::from_isk(50),
            collateral: IskCents::from_isk(200),
            item_ids: vec![300_012],
            date_issued_unix: 100,
            expiration_unix: 600,
            ..ContractRecord::default()
        },
    );
    assert_eq!(snap.resolve_expired_contract(702, 600), Some("Failed"));
    assert!(!snap.items.contains_key(&300_011)); // plastic wrap removed
    assert_eq!(snap.items[&300_012].location_id, 300_010);
    assert_eq!(snap.items[&300_012].owner_id, 90_002);
    assert_eq!(snap.items[&300_012].flag, InventoryFlag::Cargo);
    assert_eq!(snap.characters[&90_001].balance, IskCents::from_isk(1_250));

    // 3. Monotonic ID allocation and reconciliation
    let eid = snap.alloc_entity_id();
    assert!(eid >= 200_000_001);
    let aid = snap.allocate_alliance_id();
    assert_eq!(aid, 99_000_001);
    let cid = snap.allocate_corporation_id();
    assert_eq!(cid, 98_100_001);
    let nid = snap.allocate_notification_id();
    assert_eq!(nid, 500_001);
    let rid = snap.allocate_report_id();
    assert_eq!(rid, 700_001);
    snap.reconcile_id_counters();
    assert!(snap.next_entity_id >= eid);
}

#[test]
fn effective_corp_roles_at_enforces_24h_stasis_location_scoping_and_ceo_immunity() {
    use crate::corp_roles::{
        ROLE_ACCOUNTANT, ROLE_DIRECTOR, ROLE_HANGAR_CAN_TAKE, ROLE_PERSONNEL_MANAGER, ROLE_TRADER,
    };

    let role_take_1 = ROLE_HANGAR_CAN_TAKE[0];
    let role_take_2 = ROLE_HANGAR_CAN_TAKE[1];
    let role_take_3 = ROLE_HANGAR_CAN_TAKE[2];

    let mut snap = WorldStateSnapshot::default();
    let corp_id = 98_500_001;
    let ceo_id = 91_001;
    let member_id = 91_002;
    let hq_id = 60_003_760;
    let base_id = 60_003_761;
    let other_id = 60_003_762;
    let now = 1_800_000_000;

    snap.characters.insert(ceo_id, sample_character(ceo_id, 1, corp_id, None));
    snap.characters.insert(member_id, sample_character(member_id, 2, corp_id, None));
    snap.items.insert(
        500_001,
        InventoryItemRecord {
            item_id: 500_001,
            type_id: 27,
            owner_id: corp_id,
            location_id: base_id,
            flag: InventoryFlag::Hangar,
            quantity: 1,
            singleton: true,
            ..InventoryItemRecord::default()
        },
    );

    let mut corp = CorporationRecord {
        corporation_id: corp_id,
        name: "Test Corp".into(),
        ticker: "TSTC".into(),
        ceo_id,
        hq_station_id: Some(hq_id),
        members: HashSet::from([ceo_id, member_id]),
        ..CorporationRecord::default()
    };
    // Direct grant also contains an unmatured role bit that must be masked before 24h.
    corp.member_roles
        .insert(member_id, ROLE_TRADER | role_take_1);
    snap.corporations.insert(corp_id, corp);

    snap.corp_role_assignments.insert(
        (corp_id, member_id),
        CorpMemberRoleAssignment {
            roles: 0,
            roles_at_hq: role_take_1,
            roles_at_base: role_take_2,
            roles_at_other: role_take_3,
            ..CorpMemberRoleAssignment::default()
        },
    );

    let mut gov = CorpGovState::default();
    gov.member_bases.insert(member_id, base_id);
    // ROLE_DIRECTOR + role_take_1 granted pending +24h; TITLE holds ROLE_ACCOUNTANT + ROLE_PERSONNEL_MANAGER
    gov.titles.insert(1, ("Ops".into(), ROLE_ACCOUNTANT | ROLE_PERSONNEL_MANAGER));
    gov.member_titles.insert(member_id, 1);
    gov.pending_role_grants
        .insert(member_id, (ROLE_DIRECTOR | role_take_1, now + 86_400));
    gov.pending_title_role_grants
        .insert(member_id, (ROLE_PERSONNEL_MANAGER, now + 86_400));
    gov.pending_scoped_role_grants.insert(
        member_id,
        (0, role_take_3, 0, now + 86_400),
    );
    gov.role_drop_timestamps.insert(member_id, now);
    snap.corp_governance.insert(corp_id, gov);

    // 1. CEO returns is_ceo = true with explicit roles mask (0) without injecting a u64::MAX sentinel.
    assert_eq!(
        snap.effective_corp_roles_at_db(corp_id, ceo_id, Some(other_id), now),
        (true, 0)
    );

    // 2. Role-drop stasis is active within 24h and clears once 86,400s elapse.
    assert!(snap.is_in_role_drop_stasis(corp_id, member_id, now + 3_600));
    assert!(!snap.is_in_role_drop_stasis(corp_id, member_id, now + 86_400));

    // 3. Before 24h maturation:
    //    - unmatured ROLE_DIRECTOR & role_take_1 are masked out even at HQ
    //    - matured title role ROLE_ACCOUNTANT is active while unmatured ROLE_PERSONNEL_MANAGER is masked
    //    - base location (including via corp office item 500_001) gets role_take_2
    let (is_ceo, roles_before_at_hq) =
        snap.effective_corp_roles_at_db(corp_id, member_id, Some(hq_id), now + 3_600);
    assert!(!is_ceo);
    assert_eq!(roles_before_at_hq & ROLE_DIRECTOR, 0);
    assert_eq!(roles_before_at_hq & ROLE_PERSONNEL_MANAGER, 0);
    assert_eq!(roles_before_at_hq & role_take_1, 0);
    assert_ne!(roles_before_at_hq & ROLE_ACCOUNTANT, 0);
    assert_ne!(roles_before_at_hq & ROLE_TRADER, 0);

    let (_, roles_before_at_base) =
        snap.effective_corp_roles_at_db(corp_id, member_id, Some(500_001), now + 3_600);
    assert_ne!(roles_before_at_base & role_take_2, 0);
    assert_eq!(roles_before_at_base & role_take_3, 0);

    // 4. At maturation (now + 86_400): pending direct, title, and scoped roles all become active.
    let (_, roles_after_at_base) =
        snap.effective_corp_roles_at_db(corp_id, member_id, Some(base_id), now + 86_400);
    assert_ne!(roles_after_at_base & ROLE_DIRECTOR, 0);
    assert_ne!(roles_after_at_base & ROLE_PERSONNEL_MANAGER, 0);
    assert_ne!(roles_after_at_base & role_take_1, 0);
    assert_ne!(roles_after_at_base & role_take_2, 0);
    assert_ne!(roles_after_at_base & role_take_3, 0);

    // 5. Location outside HQ/base gets roles_at_other.
    let (_, roles_after_at_other) =
        snap.effective_corp_roles_at_db(corp_id, member_id, Some(other_id), now + 86_400);
    assert_ne!(roles_after_at_other & role_take_3, 0);
    assert_eq!(roles_after_at_other & role_take_2, 0);
}

#[test]
fn trade_raffle_and_contract_job_lock_edges() {
    let mut snap = WorldStateSnapshot::default();
    snap.contracts.insert(
        10,
        ContractRecord {
            contract_id: 10,
            status: "InProgress".into(),
            item_ids: vec![101],
            ..Default::default()
        },
    );
    snap.contracts.insert(
        11,
        ContractRecord {
            contract_id: 11,
            status: "Completed".into(),
            item_ids: vec![102],
            ..Default::default()
        },
    );
    assert!(snap.is_item_locked_in_contract_or_job(101));
    assert!(!snap.is_item_locked_in_contract_or_job(102));

    snap.industry_jobs.insert(
        20,
        IndustryJobRecord {
            job_id: 20,
            status: "Active".into(),
            blueprint_item_id: 201,
            ..Default::default()
        },
    );
    snap.industry_jobs.insert(
        21,
        IndustryJobRecord {
            job_id: 21,
            status: "Delivered".into(),
            blueprint_item_id: 202,
            ..Default::default()
        },
    );
    assert!(snap.is_item_locked_in_contract_or_job(201));
    assert!(!snap.is_item_locked_in_contract_or_job(202));

    // Direct trade (-73) active items_a & items_b + exempt_trade_id + completed/cancelled/malformed
    snap.owner_notes.insert(
        1,
        OwnerNoteRecord {
            note_id: 1,
            character_id: -73,
            item_id: 0,
            label: "trade".into(),
            note: r#"{"trade_id":50,"items_a":[[301,1]],"items_b":[[302,2]],"completed":false,"cancelled":false}"#.into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        2,
        OwnerNoteRecord {
            note_id: 2,
            character_id: -73,
            item_id: 0,
            label: "trade_done".into(),
            note: r#"{"trade_id":51,"items_a":[[303,1]],"items_b":[],"completed":true,"cancelled":false}"#.into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        3,
        OwnerNoteRecord {
            note_id: 3,
            character_id: -73,
            item_id: 0,
            label: "trade_cancel".into(),
            note: r#"{"trade_id":52,"items_a":[],"items_b":[[304,1]],"completed":false,"cancelled":true}"#.into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        4,
        OwnerNoteRecord {
            note_id: 4,
            character_id: -73,
            item_id: 0,
            label: "trade_bad".into(),
            note: "not-json".into(),
            timestamp_unix: 0,
        },
    );
    assert!(snap.is_item_locked_in_contract_or_job(301));
    assert!(snap.is_item_locked_in_contract_or_job(302));
    assert!(!snap.is_item_locked_excluding_trade(301, Some(50)));
    assert!(snap.is_item_locked_excluding_trade(301, Some(99)));
    assert!(!snap.is_item_locked_in_contract_or_job(303));
    assert!(!snap.is_item_locked_in_contract_or_job(304));

    // HyperNet raffle (-74) active vs expired vs won vs malformed vs unrelated note
    snap.owner_notes.insert(
        5,
        OwnerNoteRecord {
            note_id: 5,
            character_id: -74,
            item_id: 0,
            label: "raffle_active".into(),
            note: r#"{"item_id":401}"#.into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        6,
        OwnerNoteRecord {
            note_id: 6,
            character_id: -74,
            item_id: 0,
            label: "raffle_expired".into(),
            note: r#"{"item_id":402,"expired":true}"#.into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        7,
        OwnerNoteRecord {
            note_id: 7,
            character_id: -74,
            item_id: 0,
            label: "raffle_won".into(),
            note: r#"{"item_id":403,"winner_id":90001}"#.into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        8,
        OwnerNoteRecord {
            note_id: 8,
            character_id: -74,
            item_id: 0,
            label: "raffle_bad".into(),
            note: "{bad".into(),
            timestamp_unix: 0,
        },
    );
    snap.owner_notes.insert(
        9,
        OwnerNoteRecord {
            note_id: 9,
            character_id: 90_001,
            item_id: 0,
            label: "player_note".into(),
            note: r#"{"item_id":404}"#.into(),
            timestamp_unix: 0,
        },
    );
    assert!(snap.is_item_locked_in_contract_or_job(401));
    assert!(!snap.is_item_locked_in_contract_or_job(402));
    assert!(!snap.is_item_locked_in_contract_or_job(403));
    assert!(!snap.is_item_locked_in_contract_or_job(404));
}

#[test]
fn ship_colocation_consumability_and_cosmetics_stripping_edges() {
    let mut snap = WorldStateSnapshot::default();
    assert!(!snap.is_structure_controller_saved_ship(200_001));
    snap.item_custom_names.insert(-7_700_001, "malformed-json".into());
    assert!(!snap.is_structure_controller_saved_ship(200_001));

    let char_id = 90_001;
    let other_char = 90_002;
    let ship_id = 200_001;
    let mut ch = sample_character(char_id, 1, 98_001, None);
    ch.active_ship_id = ship_id;
    ch.solar_system_id = 30_000_142;
    snap.characters.insert(char_id, ch);
    snap.items.insert(
        ship_id,
        sample_item(ship_id, 587, char_id, 30_000_999, InventoryFlag::None, 1),
    );

    // Owner mismatch & undocked solar system mismatch & missing char
    assert!(!snap.is_ship_colocated_with_character(other_char, ship_id, Some(30_000_999)));
    assert!(!snap.is_ship_colocated_with_character(char_id, ship_id, None));
    assert!(!snap.is_ship_colocated_with_character(99_999, ship_id, None));

    // Item consumability negative edges
    let foreign = sample_item(200_050, 34, other_char, 60_003_760, InventoryFlag::Hangar, 10);
    let hangar_item = sample_item(200_051, 34, char_id, 60_003_760, InventoryFlag::Hangar, 10);
    let fitted_item = sample_item(200_052, 2889, char_id, ship_id, InventoryFlag::HiSlot0, 1);
    let cargo_item = sample_item(200_053, 34, char_id, ship_id, InventoryFlag::Cargo, 5);
    assert!(!snap.is_item_consumable_by(&foreign, char_id, Some(60_003_760), Some(ship_id)));
    assert!(!snap.is_item_consumable_by(&hangar_item, char_id, None, Some(ship_id)));
    assert!(!snap.is_item_consumable_by(&fitted_item, char_id, Some(60_003_760), Some(ship_id)));
    // Ship is not colocated at station 60_003_760
    assert!(!snap.is_item_consumable_by(&cargo_item, char_id, Some(60_003_760), Some(ship_id)));
    // Ship colocated, but locked in contract -> cargo not consumable
    snap.items.get_mut(&ship_id).unwrap().location_id = 60_003_760;
    snap.contracts.insert(
        88,
        ContractRecord {
            contract_id: 88,
            status: "Outstanding".into(),
            item_ids: vec![ship_id],
            ..Default::default()
        },
    );
    assert!(!snap.is_item_consumable_by(&cargo_item, char_id, Some(60_003_760), Some(ship_id)));

    // strip_ship_cosmetics: empty, negative IDs, valid JSON blobs, malformed JSON blobs
    snap.strip_ship_cosmetics(&[]);
    snap.applied_ship_skins.insert(-5, 99);
    snap.applied_ship_skins.insert(200_001, 101);
    snap.applied_ship_skins.insert(200_002, 102);
    snap.quasar_state_blobs.insert(
        "quasar_cosmetics_skinr".into(),
        r#"{"applied_thirdparty_skins":{"200001":{"skin":1},"200002":{"skin":2}},"other":1}"#.into(),
    );
    snap.quasar_state_blobs.insert(
        "quasar_cosmetics_live".into(),
        r#"{"ship_logos":{"200001":{"logo":9},"200002":{"logo":8}}}"#.into(),
    );
    snap.strip_ship_cosmetics(&[-5]);
    assert!(!snap.applied_ship_skins.contains_key(&-5));
    assert!(snap.applied_ship_skins.contains_key(&200_001));

    snap.strip_ship_cosmetics(&[200_001]);
    assert!(!snap.applied_ship_skins.contains_key(&200_001));
    assert_eq!(snap.applied_ship_skins.get(&200_002), Some(&102));
    let skinr: serde_json::Value =
        serde_json::from_str(&snap.quasar_state_blobs["quasar_cosmetics_skinr"]).unwrap();
    assert!(skinr["applied_thirdparty_skins"].get("200001").is_none());
    assert!(skinr["applied_thirdparty_skins"].get("200002").is_some());
    assert_eq!(skinr["other"], 1);
    let live: serde_json::Value =
        serde_json::from_str(&snap.quasar_state_blobs["quasar_cosmetics_live"]).unwrap();
    assert!(live["ship_logos"].get("200001").is_none());
    assert!(live["ship_logos"].get("200002").is_some());

    // Malformed blobs should not panic
    snap.quasar_state_blobs
        .insert("quasar_cosmetics_skinr".into(), "{broken".into());
    snap.quasar_state_blobs
        .insert("quasar_cosmetics_live".into(), "{broken".into());
    snap.strip_ship_cosmetics(&[200_002]);
    assert!(!snap.applied_ship_skins.contains_key(&200_002));
}

#[test]
fn contract_credit_expiration_fallback_courier_errors_and_append_journal() {
    let mut snap = WorldStateSnapshot::default();
    snap.characters.insert(90_001, sample_character(90_001, 1, 98_001, None));
    let mut corp = CorporationRecord {
        corporation_id: 98_001,
        name: "Corp".into(),
        ticker: "CRP".into(),
        ceo_id: 90_001,
        master_wallet: IskCents::from_isk(500),
        wallet_divisions: CorporationRecord::default_wallet_divisions(IskCents::from_isk(500)),
        ..Default::default()
    };
    corp.wallet_divisions[1].balance = IskCents::from_isk(25);
    snap.corporations.insert(98_001, corp);
    snap.corporations.insert(
        98_002,
        CorporationRecord {
            corporation_id: 98_002,
            name: "Buyer Corp".into(),
            ticker: "BUY".into(),
            ..Default::default()
        },
    );

    // credit_contract_issuer edge cases: zero/negative amount, non-empty divisions, missing corp fallback
    let corp_contract = ContractRecord {
        for_corp: true,
        issuer_id: 90_001,
        issuer_corp_id: 98_001,
        ..Default::default()
    };
    snap.credit_contract_issuer(&corp_contract, IskCents(0));
    snap.credit_contract_issuer(&corp_contract, IskCents(-50));
    assert_eq!(snap.corporations[&98_001].master_wallet, IskCents::from_isk(500));

    snap.credit_contract_issuer(&corp_contract, IskCents::from_isk(100));
    assert_eq!(snap.corporations[&98_001].master_wallet, IskCents::from_isk(600));
    assert_eq!(snap.corporations[&98_001].wallet_divisions[0].balance, IskCents::from_isk(600));
    assert_eq!(snap.corporations[&98_001].wallet_divisions[1].balance, IskCents::from_isk(25));

    let missing_corp_contract = ContractRecord {
        for_corp: true,
        issuer_id: 90_001,
        issuer_corp_id: 98_999,
        ..Default::default()
    };
    snap.credit_contract_issuer(&missing_corp_contract, IskCents::from_isk(50));
    assert_eq!(snap.characters[&90_001].balance, IskCents::from_isk(1_050));

    // resolve_expired_contract: missing, expiration_unix == 0, terminal status
    assert_eq!(snap.resolve_expired_contract(999, 1_000), None);
    snap.contracts.insert(
        1,
        ContractRecord {
            contract_id: 1,
            status: "Outstanding".into(),
            expiration_unix: 0,
            ..Default::default()
        },
    );
    assert_eq!(snap.resolve_expired_contract(1, 1_000), None);
    snap.contracts.insert(
        2,
        ContractRecord {
            contract_id: 2,
            status: "Completed".into(),
            expiration_unix: 100,
            ..Default::default()
        },
    );
    assert_eq!(snap.resolve_expired_contract(2, 1_000), None);

    // Auction won by a corporation -> CorpDeliveries + extra_ids + cosmetics stripped
    snap.items.insert(400_001, sample_item(400_001, 587, 90_001, 3, InventoryFlag::Locked, 1));
    snap.items.insert(400_002, sample_item(400_002, 587, 90_001, 3, InventoryFlag::Locked, 1));
    snap.applied_ship_skins.insert(400_001, 77);
    snap.applied_ship_skins.insert(400_002, 88);
    snap.contracts.insert(
        3,
        ContractRecord {
            contract_id: 3,
            issuer_id: 90_001,
            contract_type: "Auction".into(),
            status: "Outstanding".into(),
            start_station_id: 60_003_760,
            current_bid: IskCents::from_isk(200),
            current_bidder_id: Some(98_002),
            item_ids: vec![400_001],
            expiration_unix: 500,
            ..Default::default()
        },
    );
    assert_eq!(snap.resolve_expired_contract(3, 500), Some("Completed"));
    assert_eq!(snap.items[&400_001].flag, InventoryFlag::CorpDeliveries);
    assert_eq!(snap.items[&400_002].flag, InventoryFlag::CorpDeliveries);
    assert_eq!(snap.items[&400_002].owner_id, 98_002);
    assert!(!snap.applied_ship_skins.contains_key(&400_001));
    assert!(!snap.applied_ship_skins.contains_key(&400_002));

    // Auction with no bids expires -> refunds reward + deposit and restores orig_flag (or CorpDeliveries/Hangar if Locked/invalid)
    snap.items.insert(400_010, sample_item(400_010, 34, 90_001, 4, InventoryFlag::Locked, 10));
    snap.items.insert(400_011, sample_item(400_011, 35, 90_001, 4, InventoryFlag::Locked, 10));
    snap.items.insert(400_012, sample_item(400_012, 36, 90_001, 4, InventoryFlag::Locked, 10));
    snap.service_state_blobs.insert("contract_deposit:4".into(), "2500".into());
    snap.service_state_blobs.insert("contract_orig_flag:4:400010".into(), "5".into()); // Cargo
    snap.service_state_blobs.insert("contract_orig_flag:4:400011".into(), "63".into()); // Locked -> CorpDeliveries fallback
    snap.service_state_blobs.insert("contract_orig_flag:4:400012".into(), "bad".into()); // invalid -> CorpDeliveries fallback
    snap.contracts.insert(
        4,
        ContractRecord {
            contract_id: 4,
            issuer_id: 90_001,
            issuer_corp_id: 98_001,
            for_corp: true,
            contract_type: "Auction".into(),
            status: "Outstanding".into(),
            start_station_id: 60_003_760,
            reward: IskCents::from_isk(30),
            item_ids: vec![400_010],
            expiration_unix: 500,
            ..Default::default()
        },
    );
    let before_corp = snap.corporations[&98_001].master_wallet;
    assert_eq!(snap.resolve_expired_contract(4, 500), Some("Expired"));
    assert_eq!(
        snap.corporations[&98_001].master_wallet,
        IskCents(before_corp.0 + 3000 + 2500)
    );
    assert_eq!(snap.items[&400_010].flag, InventoryFlag::Cargo);
    assert_eq!(snap.items[&400_010].owner_id, 98_001);
    assert_eq!(snap.items[&400_011].flag, InventoryFlag::CorpDeliveries);
    assert_eq!(snap.items[&400_012].flag, InventoryFlag::CorpDeliveries);

    // fail_courier_contract false branches + acceptor_id == None + deposit + Hangar fallback
    assert!(!snap.fail_courier_contract(999, 100));
    assert!(!snap.fail_courier_contract(3, 100));
    snap.contracts.insert(
        5,
        ContractRecord {
            contract_id: 5,
            contract_type: "ItemExchange".into(),
            status: "InProgress".into(),
            ..Default::default()
        },
    );
    assert!(!snap.fail_courier_contract(5, 100));

    snap.items.insert(400_020, sample_item(400_020, 34, 90_001, 60_003_760, InventoryFlag::Locked, 5));
    snap.service_state_blobs.insert("contract_deposit:6".into(), "1500".into());
    snap.contracts.insert(
        6,
        ContractRecord {
            contract_id: 6,
            issuer_id: 90_001,
            issuer_corp_id: 98_001,
            for_corp: true,
            acceptor_id: None,
            contract_type: "Courier".into(),
            status: "InProgress".into(),
            reward: IskCents::from_isk(10),
            collateral: IskCents::from_isk(20),
            item_ids: vec![400_020],
            ..Default::default()
        },
    );
    let before_corp2 = snap.corporations[&98_001].master_wallet;
    assert!(snap.fail_courier_contract(6, 700));
    assert_eq!(snap.contracts[&6].status, "Failed");
    assert_eq!(
        snap.corporations[&98_001].master_wallet,
        IskCents(before_corp2.0 + 3000 + 1500)
    );
    assert_eq!(snap.items[&400_020].owner_id, 98_001);
    assert_eq!(snap.items[&400_020].flag, InventoryFlag::CorpDeliveries);

    // append_journal (preceding contract settlement steps already recorded contract journal entries)
    let before_j = snap.wallet_journal.len();
    assert!(before_j >= 1);
    let jid = snap.append_journal(90_001, "Bounty", IskCents::from_isk(500), IskCents::from_isk(1_550), "Ratting");
    assert_eq!(snap.wallet_journal.len(), before_j + 1);
    let entry = snap.wallet_journal.last().unwrap();
    assert_eq!(entry.entry_id, jid);
    assert_eq!(entry.character_id, 90_001);
    assert_eq!(entry.entry_type, "Bounty");
    assert_eq!(entry.reason, "Ratting");
}

#[test]
fn id_allocation_and_reconciliation_across_all_tables_and_leap_dates() {
    let mut snap = WorldStateSnapshot::default();
    snap.alliances.insert(99_000_050, AllianceRecord::default());
    assert_eq!(snap.allocate_alliance_id(), 99_000_051);

    // Corps <= 98_000_000 (NPC corps) do not bump next_corporation_id above 98_100_000
    snap.corporations.insert(1_000_035, CorporationRecord::default());
    assert_eq!(snap.allocate_corporation_id(), 98_100_001);
    snap.corporations.insert(98_200_000, CorporationRecord::default());
    assert_eq!(snap.allocate_corporation_id(), 98_200_001);

    // Notification & report notes
    snap.owner_notes.insert(
        -7_900_000_600_000,
        OwnerNoteRecord {
            note_id: -7_900_000_600_000,
            character_id: -79,
            item_id: 0,
            label: String::new(),
            note: String::new(),
            timestamp_unix: 0,
        },
    );
    assert_eq!(snap.allocate_notification_id(), 600_001);
    assert_eq!(snap.allocate_notification_id_above(750_000), 750_001);

    snap.owner_notes.insert(
        780_800_000,
        OwnerNoteRecord {
            note_id: 780_800_000,
            character_id: -78,
            item_id: 0,
            label: String::new(),
            note: String::new(),
            timestamp_unix: 0,
        },
    );
    assert_eq!(snap.allocate_report_id(), 800_001);

    // Reconcile from spawned_npc_ball_ids while ignoring >= 900_000_000 and <= 0
    snap.missions
        .try_insert(crate::MissionInstance {
            instance_id: 1,
            character_id: 90_001,
            agent_id: 3_000_001,
            template_id: 1,
            state: crate::MissionState::Accepted,
            kind: crate::MissionKind::Encounter,
            solar_system_id: 30_000_142,
            current_room_id: 1,
            bookmark_id: None,
            origin_station_id: None,
            offered_level: None,
            is_anomic_burner: false,
            offered_at_unix: 0,
            offer_expiry_unix: 0,
            accepted_at_unix: None,
            accept_expiry_unix: None,
            bonus_expiry_unix: None,
            site_origin_m: None,
            asteroid_entity_id: None,
            dungeon_instance_id: None,
            objective: crate::MissionObjective::Encounter(crate::EncounterObjective {
                npcs_remaining: 1,
                spawned_npc_ball_ids: vec![-5, 250_000_123, 950_000_000],
                initial_wave_count: None,
                initial_wave_types: Vec::new(),
                awaiting_downtime_respawn: false,
            }),
        })
        .expect("insert mission");
    snap.next_entity_id = 0;
    snap.next_alliance_id = 0;
    snap.next_corporation_id = 0;
    snap.next_notification_id = 0;
    snap.next_report_id = 0;
    snap.reconcile_id_counters();
    assert_eq!(snap.next_entity_id, 250_000_123);
    assert_eq!(snap.next_alliance_id, 99_000_050);
    assert_eq!(snap.next_corporation_id, 98_200_000);
    assert_eq!(snap.next_notification_id, 600_000);
    assert_eq!(snap.next_report_id, 800_000);

    // Leap year and non-leap year date formatting
    assert_eq!(unix_secs_to_date_string(951_782_400), "2000-02-29");
    assert_eq!(unix_secs_to_date_string(1_709_164_800), "2024-02-29");
    assert_eq!(unix_secs_to_date_string(1_740_700_800), "2025-02-28");
    assert_eq!(unix_secs_to_date_string(1_740_787_200), "2025-03-01");
}

#[test]
fn entity_id_allocation_and_reference_check_protect_mission_asteroid_entity_id() {
    let mut snap = WorldStateSnapshot::default();
    let protected_ast_id = 350_000_042_i64;
    snap.missions
        .try_insert(crate::MissionInstance {
            instance_id: 42,
            character_id: 90_001,
            agent_id: 3_000_001,
            template_id: 4801,
            state: crate::MissionState::Accepted,
            kind: crate::MissionKind::Mining,
            solar_system_id: 30_000_142,
            current_room_id: 1,
            bookmark_id: None,
            origin_station_id: None,
            offered_level: None,
            is_anomic_burner: false,
            offered_at_unix: 0,
            offer_expiry_unix: 0,
            accepted_at_unix: None,
            accept_expiry_unix: None,
            bonus_expiry_unix: None,
            site_origin_m: None,
            asteroid_entity_id: Some(protected_ast_id),
            dungeon_instance_id: None,
            objective: crate::MissionObjective::Delivery(crate::DeliveryObjective {
                item_type_id: Some(1228),
                quantity: 500,
            }),
        })
        .expect("insert mining mission");
    assert!(!snap.asteroids.contains_key(&protected_ast_id));
    assert!(
        snap.is_entity_id_referenced(protected_ast_id),
        "is_entity_id_referenced must detect mission.asteroid_entity_id even when snap.asteroids is empty"
    );
    snap.next_entity_id = protected_ast_id - 1;
    let first_alloc = snap.alloc_entity_id();
    assert_eq!(
        first_alloc,
        protected_ast_id + 1,
        "alloc_entity_id must skip mission.asteroid_entity_id even before asteroid record exists"
    );
}

#[test]
fn disbanded_alliance_preserves_historical_killmail_war_attribution_on_refresh() {
    let mut snap = WorldStateSnapshot::default();
    let agg_alliance = 99_110_001_i64;
    let agg_corp = 98_110_001_i64;
    let def_corp = 98_110_002_i64;
    let agg_char = 90_110_001_i64;
    let def_char = 90_110_002_i64;
    let war_id = 51_001_i64;
    let t_start = 1_750_000_000_u64;
    let t_kill = t_start + WAR_TIMER_SECS + 100;

    snap.alliances.insert(
        agg_alliance,
        AllianceRecord {
            alliance_id: agg_alliance,
            name: "Dissolved Agg Alliance".into(),
            short_name: "DAGG".into(),
            executor_corp_id: agg_corp,
            member_corp_ids: [agg_corp].into_iter().collect(),
        },
    );
    snap.set_corporation_alliance(agg_corp, Some(agg_alliance));
    snap.characters.insert(
        agg_char,
        CharacterRecord {
            character_id: agg_char,
            corporation_id: agg_corp,
            alliance_id: Some(agg_alliance),
            ..Default::default()
        },
    );
    snap.characters.insert(
        def_char,
        CharacterRecord {
            character_id: def_char,
            corporation_id: def_corp,
            alliance_id: None,
            ..Default::default()
        },
    );
    snap.wars.insert(
        war_id,
        WarRecord {
            war_id,
            aggressor_corp_id: agg_alliance,
            defender_corp_id: def_corp,
            started_unix: t_start,
            mutual: false,
            active: true,
        },
    );
    snap.record_killmail(
        KillmailRecord {
            kill_id: 910_001,
            victim_character_id: def_char,
            attacker_character_id: agg_char,
            solar_system_id: 30_000_142,
            ship_type_id: 587,
            total_value_isk: 1_500_000.0,
            killed_unix: 0,
            victim_corp_id: 0,
            victim_alliance_id: None,
            attacker_corp_id: 0,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        },
        t_kill,
    );
    assert_eq!(
        snap.killmails[&910_001].attacker_alliance_id,
        Some(agg_alliance)
    );
    assert!(snap
        .war_kills_index
        .get(&war_id)
        .is_some_and(|s| s.contains(&910_001)));

    // Disband the attacker's alliance after the kill was recorded; war_kills_index must still retain the kill on refresh/rebuild.
    snap.set_corporation_alliance(agg_corp, None);
    snap.alliances.remove(&agg_alliance);
    snap.refresh_war_kills_for_war(war_id);
    assert_eq!(
        snap.war_kills_index
            .get(&war_id)
            .map(|s| s.iter().copied().collect::<Vec<_>>()),
        Some(vec![910_001]),
        "refresh_war_kills_for_war must preserve historical killmails stamped before alliance disbandment"
    );
    snap.rebuild_war_kills_index();
    assert_eq!(
        snap.war_kills_index
            .get(&war_id)
            .map(|s| s.iter().copied().collect::<Vec<_>>()),
        Some(vec![910_001]),
        "rebuild_war_kills_index must preserve historical killmails stamped before alliance disbandment"
    );
    assert!(killmail_entity_matches_war_owner(
        &snap,
        agg_corp,
        Some(agg_alliance),
        agg_alliance
    ));
}

#[test]
fn solo_corp_stamped_kill_never_retroactively_matches_war_on_join_while_unstamped_refreshes_live() {
    let mut snap = WorldStateSnapshot::default();
    let agg_alliance = 99_120_001_i64;
    let agg_exec_corp = 98_120_001_i64;
    let solo_corp = 98_120_003_i64;
    let def_corp = 98_120_002_i64;
    let solo_char = 90_120_003_i64;
    let def_char = 90_120_002_i64;
    let war_id = 52_001_i64;
    let t_start = 1_750_000_000_u64;
    let t_kill = t_start + WAR_TIMER_SECS + 100;

    snap.alliances.insert(
        agg_alliance,
        AllianceRecord {
            alliance_id: agg_alliance,
            name: "Agg Alliance".into(),
            short_name: "AGGA".into(),
            executor_corp_id: agg_exec_corp,
            member_corp_ids: [agg_exec_corp].into_iter().collect(),
        },
    );
    snap.set_corporation_alliance(agg_exec_corp, Some(agg_alliance));
    for corp_id in [agg_exec_corp, solo_corp, def_corp] {
        let mut c = CorporationRecord::default();
        c.corporation_id = corp_id;
        snap.corporations.insert(corp_id, c);
    }
    snap.characters.insert(
        solo_char,
        CharacterRecord {
            character_id: solo_char,
            corporation_id: solo_corp,
            alliance_id: None,
            ..Default::default()
        },
    );
    snap.characters.insert(
        def_char,
        CharacterRecord {
            character_id: def_char,
            corporation_id: def_corp,
            alliance_id: None,
            ..Default::default()
        },
    );
    snap.wars.insert(
        war_id,
        WarRecord {
            war_id,
            aggressor_corp_id: agg_alliance,
            defender_corp_id: def_corp,
            started_unix: t_start,
            mutual: false,
            active: true,
        },
    );

    // 1. Stamped killmail recorded while `solo_corp` has no alliance (`affiliations_stamped == true`, `attacker_alliance_id == None`).
    snap.record_killmail(
        KillmailRecord {
            kill_id: 912_001,
            victim_character_id: def_char,
            attacker_character_id: solo_char,
            solar_system_id: 30_000_142,
            ship_type_id: 587,
            total_value_isk: 2_000_000.0,
            killed_unix: 0,
            victim_corp_id: 0,
            victim_alliance_id: None,
            attacker_corp_id: 0,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        },
        t_kill,
    );
    assert!(snap.killmails[&912_001].affiliations_stamped);
    assert_eq!(snap.killmails[&912_001].attacker_alliance_id, None);

    // 2. Unstamped legacy killmail (`affiliations_stamped == false`, `attacker_alliance_id == None`) inserted directly.
    snap.killmails.insert(
        912_002,
        KillmailRecord {
            kill_id: 912_002,
            victim_character_id: def_char,
            attacker_character_id: solo_char,
            solar_system_id: 30_000_142,
            ship_type_id: 587,
            total_value_isk: 3_000_000.0,
            killed_unix: t_kill + 10,
            victim_corp_id: def_corp,
            victim_alliance_id: None,
            attacker_corp_id: solo_corp,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        },
    );
    snap.rebuild_war_kills_index();
    assert!(snap.war_kills_index.get(&war_id).is_none());

    // Now `solo_corp` joins `agg_alliance`:
    // - live `war_kills_index` must refresh immediately via `set_corporation_alliance`
    // - stamped solo kill `912_001` must NEVER be retroactively attributed (live or on rebuild)
    // - unstamped legacy kill `912_002` must match immediately live and identically after rebuild,
    //   and drop immediately when `solo_corp` leaves `agg_alliance`.
    snap.set_corporation_alliance(solo_corp, Some(agg_alliance));
    assert_eq!(
        snap.war_kills_index
            .get(&war_id)
            .map(|s| s.iter().copied().collect::<Vec<_>>()),
        Some(vec![912_002])
    );
    snap.rebuild_war_kills_index();
    assert_eq!(
        snap.war_kills_index
            .get(&war_id)
            .map(|s| s.iter().copied().collect::<Vec<_>>()),
        Some(vec![912_002])
    );
    assert!(!snap.war_matches_killmail_record(war_id, &snap.wars[&war_id], &snap.killmails[&912_001]));
    assert!(snap.war_matches_killmail_record(war_id, &snap.wars[&war_id], &snap.killmails[&912_002]));

    snap.set_corporation_alliance(solo_corp, None);
    assert!(snap.war_kills_index.get(&war_id).is_none());
}

#[test]
fn record_killmail_normalizes_non_character_corp_alliance_via_alliances_table() {
    let mut snap = WorldStateSnapshot::default();
    let actual_alliance = 99_130_001_i64;
    let stale_alliance = 99_130_999_i64;
    let allied_corp = 98_130_001_i64;
    let solo_corp = 98_130_002_i64;
    let agg_corp = 98_130_003_i64;
    let agg_char = 90_130_003_i64;
    let war_id = 53_001_i64;
    let t_start = 1_750_000_000_u64;
    let t_kill = t_start + WAR_TIMER_SECS + 100;

    snap.alliances.insert(
        actual_alliance,
        AllianceRecord {
            alliance_id: actual_alliance,
            name: "Actual Alliance".into(),
            short_name: "ACTA".into(),
            executor_corp_id: allied_corp,
            member_corp_ids: [allied_corp].into_iter().collect(),
        },
    );
    for (cid, stale) in [
        (allied_corp, None),
        (solo_corp, Some(stale_alliance)),
        (agg_corp, None),
    ] {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = cid;
        // Deliberately drifted `corp.alliance_id` (missing for `allied_corp`, stale for `solo_corp`).
        corp.alliance_id = stale;
        snap.corporations.insert(cid, corp);
    }
    snap.characters.insert(
        agg_char,
        CharacterRecord {
            character_id: agg_char,
            corporation_id: agg_corp,
            alliance_id: None,
            ..Default::default()
        },
    );
    snap.wars.insert(
        war_id,
        WarRecord {
            war_id,
            aggressor_corp_id: agg_corp,
            defender_corp_id: actual_alliance,
            started_unix: t_start,
            mutual: false,
            active: true,
        },
    );

    // 1. Structure / unpiloted corp ship whose `corp_id` is in `snap.alliances` with omitted
    //    `victim_alliance_id = None` (or stale `corp.alliance_id = None`) is normalized to `Some(actual_alliance)`
    //    and attributed to the alliance war.
    snap.record_killmail(
        KillmailRecord {
            kill_id: 913_001,
            victim_character_id: allied_corp,
            attacker_character_id: agg_char,
            solar_system_id: 30_000_142,
            ship_type_id: 35_832,
            total_value_isk: 1_000_000_000.0,
            killed_unix: 0,
            victim_corp_id: allied_corp,
            victim_alliance_id: None,
            attacker_corp_id: 0,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        },
        t_kill,
    );
    let allied_km = &snap.killmails[&913_001];
    assert!(allied_km.affiliations_stamped);
    assert_eq!(allied_km.victim_alliance_id, Some(actual_alliance));
    assert!(snap.war_matches_killmail_record(war_id, &snap.wars[&war_id], allied_km));
    assert_eq!(
        snap.war_kills_index
            .get(&war_id)
            .map(|s| s.iter().copied().collect::<Vec<_>>()),
        Some(vec![913_001])
    );

    // 2. Non-character solo corp with stale `victim_alliance_id = Some(stale_alliance)` (copied from
    //    drifted `corp.alliance_id`) is normalized to `None` when absent from `snap.alliances`.
    snap.record_killmail(
        KillmailRecord {
            kill_id: 913_002,
            victim_character_id: 0,
            attacker_character_id: agg_char,
            solar_system_id: 30_000_142,
            ship_type_id: 587,
            total_value_isk: 5_000_000.0,
            killed_unix: 0,
            victim_corp_id: solo_corp,
            victim_alliance_id: Some(stale_alliance),
            attacker_corp_id: 0,
            attacker_alliance_id: None,
            affiliations_stamped: false,
        },
        t_kill + 5,
    );
    let solo_km = &snap.killmails[&913_002];
    assert!(solo_km.affiliations_stamped);
    assert_eq!(solo_km.victim_alliance_id, None);
    // Even after `solo_corp` later joins `actual_alliance`, its stamped pre-join structure/corp-ship
    // kill remains excluded from `war_id`.
    snap.set_corporation_alliance(solo_corp, Some(actual_alliance));
    assert!(!snap.war_matches_killmail_record(war_id, &snap.wars[&war_id], &snap.killmails[&913_002]));
    assert_eq!(
        snap.war_kills_index
            .get(&war_id)
            .map(|s| s.iter().copied().collect::<Vec<_>>()),
        Some(vec![913_001])
    );
}

#[test]
fn set_corporation_alliance_rejects_missing_or_nonpositive_alliance_without_evicting_current_owner() {
    let mut snap = WorldStateSnapshot::default();
    let current_aid = 99_140_001_i64;
    let missing_aid = 99_140_999_i64;
    let corp_id = 98_140_001_i64;
    let member_char_id = 90_140_001_i64;
    let solo_corp_id = 98_140_002_i64;
    let solo_char_id = 90_140_002_i64;

    snap.alliances.insert(
        current_aid,
        AllianceRecord {
            alliance_id: current_aid,
            name: "Current Alliance".into(),
            short_name: "CURR".into(),
            executor_corp_id: corp_id,
            member_corp_ids: std::collections::HashSet::new(),
        },
    );
    for (cid, mid) in [(corp_id, member_char_id), (solo_corp_id, solo_char_id)] {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = cid;
        corp.name = format!("Corp {cid}");
        corp.ticker = "TST".into();
        corp.ceo_id = mid;
        corp.members.insert(mid);
        snap.corporations.insert(cid, corp);
        snap.characters.insert(
            mid,
            CharacterRecord {
                character_id: mid,
                corporation_id: cid,
                alliance_id: None,
                ..Default::default()
            },
        );
    }

    snap.set_corporation_alliance(corp_id, Some(current_aid));
    assert_eq!(snap.alliances.alliance_of_corp(corp_id), Some(current_aid));
    assert_eq!(snap.corporations[&corp_id].alliance_id, Some(current_aid));
    assert_eq!(snap.characters[&member_char_id].alliance_id, Some(current_aid));

    for invalid in [Some(missing_aid), Some(0), Some(-42)] {
        snap.set_corporation_alliance(corp_id, invalid);
        assert_eq!(snap.alliances.alliance_of_corp(corp_id), Some(current_aid));
        assert!(snap.alliances[&current_aid].member_corp_ids.contains(&corp_id));
        assert_eq!(snap.corporations[&corp_id].alliance_id, Some(current_aid));
        assert_eq!(snap.characters[&member_char_id].alliance_id, Some(current_aid));

        snap.set_corporation_alliance(solo_corp_id, invalid);
        assert_eq!(snap.alliances.alliance_of_corp(solo_corp_id), None);
        assert_eq!(snap.corporations[&solo_corp_id].alliance_id, None);
        assert_eq!(snap.characters[&solo_char_id].alliance_id, None);
    }

    snap.set_corporation_alliance(corp_id, None);
    assert_eq!(snap.alliances.alliance_of_corp(corp_id), None);
    assert!(!snap.alliances[&current_aid].member_corp_ids.contains(&corp_id));
    assert_eq!(snap.corporations[&corp_id].alliance_id, None);
    assert_eq!(snap.characters[&member_char_id].alliance_id, None);
}
