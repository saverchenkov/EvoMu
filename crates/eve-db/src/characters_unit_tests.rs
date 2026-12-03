//! Targeted unit and mutation-killing tests for `characters.rs`.

use super::*;

fn test_sde() -> SdeRegistry {
    let mut sde = SdeRegistry::default();
    sde.races.insert(
        1,
        eve_sde::RaceInfo {
            race_id: 1,
            name: "Caldari".into(),
            corvette_type_id: Some(601),
            starter_skills: HashMap::from([(3300, 1)]),
            description: String::new(),
        },
    );
    sde.bloodlines.insert(
        1,
        eve_sde::BloodlineInfo {
            bloodline_id: 1,
            race_id: 1,
            name: "Deteis".into(),
            corporation_id: 1_000_006,
            ship_type_id: Some(601),
            charisma: 19,
            intelligence: 20,
            memory: 20,
            perception: 20,
            willpower: 20,
            description: String::new(),
        },
    );
    sde.ancestries.insert(
        1,
        eve_sde::AncestryInfo {
            ancestry_id: 1,
            bloodline_id: 1,
            name: "Merchandisers".into(),
            charisma: 0,
            intelligence: 0,
            memory: 0,
            perception: 0,
            willpower: 0,
            description: String::new(),
            short_description: String::new(),
        },
    );
    sde.ancestries.insert(
        64,
        eve_sde::AncestryInfo {
            ancestry_id: 64,
            bloodline_id: 0,
            name: "Undefined".into(),
            charisma: 0,
            intelligence: 0,
            memory: 0,
            perception: 0,
            willpower: 0,
            description: String::new(),
            short_description: String::new(),
        },
    );
    sde.schools.insert(
        17,
        eve_sde::SchoolInfo {
            school_id: 17,
            race_id: 1,
            corporation_id: 1_000_044,
            station_id: 60_015_157,
            solar_system_id: 30_000_141,
            name: "School of Applied Knowledge".into(),
        },
    );
    let jita_sta = eve_sde::StationInfo {
        station_id: 60_003_760,
        solar_system_id: 30_000_142,
        constellation_id: 20_000_020,
        region_id: 10_000_002,
        station_type_id: 1529,
        name: "Jita IV - Moon 4".into(),
        position: Default::default(),
        owner_corporation_id: 1_000_035,
        owner_faction_id: None,
        operation_id: 1,
        reprocessing_efficiency: 0.5,
        reprocessing_stations_take: 0.05,
        is_conquerable: false,
        orbit_id: None,
        has_clone_bay: true,
    };
    sde.stations.insert(60_003_760, jita_sta.clone());
    sde.solar_systems.insert(
        30_000_142,
        eve_sde::SolarSystem {
            solar_system_id: 30_000_142,
            constellation_id: 20_000_020,
            region_id: 10_000_002,
            name: "Jita".into(),
            security_status: 0.9,
            radius: 1.0e12,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: vec![jita_sta],
            wormhole_class_id: None,
        },
    );
    sde.solar_systems.insert(
        30_000_144,
        eve_sde::SolarSystem {
            solar_system_id: 30_000_144,
            constellation_id: 20_000_020,
            region_id: 10_000_002,
            name: "Perimeter".into(),
            security_status: 0.9,
            radius: 1.0e12,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: None,
        },
    );
    sde
}

#[test]
fn character_creation_validation_lineage_and_account_cap() {
    let sde = test_sde();
    let repo = WorldRepository::with_demo_seed();
    let uid = repo.provision_player_account("char_creator", "pass");

    // Name length < 3 rejected
    assert!(repo.create_character(uid, "ab", 1, 1, 1, 17, &sde).is_err());
    // Unknown race / bloodline / ancestry / school or mismatched lineage rejected
    assert!(repo.create_character(uid, "ValidName", 999, 1, 1, 17, &sde).is_err());
    assert!(repo.create_character(uid, "ValidName", 1, 999, 1, 17, &sde).is_err());
    assert!(repo.create_character(uid, "ValidName", 1, 1, 999, 17, &sde).is_err());
    assert!(repo.create_character(uid, "ValidName", 1, 1, 1, 999, &sde).is_err());

    // Create 3 characters (including ancestry_id == 64 undefined ancestry fallback & qa_starter_system_id)
    let c1 = repo
        .create_character_with_system(uid, "Pilot One", 1, 1, 64, 17, &sde, Some(30_000_142))
        .expect("create c1");
    assert_eq!(c1.user_id, uid);
    assert_eq!(c1.solar_system_id, 30_000_142);
    assert!(c1.skill_points > 0.0);

    // Case-insensitive duplicate name rejected
    assert!(repo.create_character(uid, "pilot one", 1, 1, 1, 17, &sde).is_err());

    let c2 = repo.create_character(uid, "Pilot Two", 1, 1, 1, 17, &sde).expect("create c2");
    let c3 = repo.create_character(uid, "Pilot Three", 1, 1, 1, 17, &sde).expect("create c3");

    // 4th character on same account rejected (cap = 3)
    assert!(repo.create_character(uid, "Pilot Four", 1, 1, 1, 17, &sde).is_err());

    let list = repo.get_characters_for_user(uid);
    assert_eq!(list.len(), 3);
    assert_eq!(list[0].character_id, c1.character_id);
    assert_eq!(list[1].character_id, c2.character_id);
    assert_eq!(list[2].character_id, c3.character_id);

    assert_eq!(repo.get_character(c1.character_id).unwrap().name, "Pilot One");
    assert_eq!(repo.get_character(999_999_999), Err(DbError::CharacterNotFound(999_999_999)));
    assert_eq!(
        repo.select_character_for_user(uid + 1, c1.character_id),
        Err(DbError::CharacterOwnershipViolation {
            user_id: uid + 1,
            character_id: c1.character_id,
        })
    );
}

#[test]
fn undock_dock_respawn_and_solar_system_transitions() {
    let sde = test_sde();
    let repo = WorldRepository::with_demo_seed();
    let cid = 90_000_001_i64;
    let ch0 = repo.get_character(cid).unwrap();
    let ship_id = ch0.active_ship_id;

    // Locked or non-singleton active ship cannot undock
    repo.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().flag = InventoryFlag::Locked;
    });
    assert_eq!(repo.undock_character(1, cid), Err(DbError::ItemLocked(ship_id)));
    repo.with_mut_snapshot(|snap| {
        snap.items.get_mut(&ship_id).unwrap().flag = InventoryFlag::Hangar;
    });

    // Undock succeeds and moves ship into space
    let (st_id, ch_space, ship_space) = repo.undock_character(1, cid).unwrap();
    assert_eq!(st_id, 60_003_760);
    assert!(ch_space.station_id.is_none());
    assert_eq!(ship_space.location_id, 30_000_142);
    assert_eq!(ship_space.flag, InventoryFlag::None);

    // Second undock while in space returns NotDocked
    assert_eq!(repo.undock_character(1, cid), Err(DbError::NotDocked(cid)));

    // set_character_solar_system updates character and active ship location/flag
    let jumped = repo.set_character_solar_system(cid, 30_000_144, &sde).unwrap();
    assert_eq!(jumped.solar_system_id, 30_000_144);
    let jumped_ship = repo.get_item(ship_id).unwrap();
    assert_eq!(jumped_ship.location_id, 30_000_144);
    assert_eq!(jumped_ship.flag, InventoryFlag::None);

    // rollback_undock restores station_id and ship Hangar location
    repo.rollback_undock(cid, 60_003_760, ship_id)
        .expect("rollback undock");
    assert_eq!(repo.get_character(cid).unwrap().station_id, Some(60_003_760));
    assert_eq!(repo.get_item(ship_id).unwrap().flag, InventoryFlag::Hangar);

    // set_character_solar_system from a docked state atomically clears ship.flag to None
    let jumped_from_dock = repo.set_character_solar_system(cid, 30_000_144, &sde).unwrap();
    assert!(jumped_from_dock.station_id.is_none());
    let undocked_ship = repo.get_item(ship_id).unwrap();
    assert_eq!(undocked_ship.location_id, 30_000_144);
    assert_eq!(undocked_ship.flag, InventoryFlag::None);

    // Respawn reuses an existing Capsule (type_id 670) at home station if one already exists
    let pre_capsule_id = 200_555_001_i64;
    repo.with_mut_snapshot(|snap| {
        snap.items.insert(
            pre_capsule_id,
            InventoryItemRecord {
                item_id: pre_capsule_id,
                type_id: 670,
                owner_id: cid,
                location_id: 60_003_760,
                flag: InventoryFlag::Unlocked,
                quantity: 1,
                singleton: true,
                version: 1,
                ..InventoryItemRecord::default()
            },
        );
    });
    let (respawned, cap) = repo.respawn_character_at_home_station(cid, ship_id, &sde).unwrap();
    assert_eq!(cap.item_id, pre_capsule_id);
    assert_eq!(cap.flag, InventoryFlag::Hangar);
    assert_eq!(respawned.active_ship_id, pre_capsule_id);
    assert!(repo.get_item(ship_id).is_none());
}

#[test]
fn neural_remap_bounds_cooldown_and_mining_ledger_with_waste_and_observers() {
    let repo = WorldRepository::with_demo_seed();
    let cid = 90_000_001_i64;

    // Out-of-bounds (< 17 or > 27) and sum != 99 rejected
    assert!(repo.remap_neural_attributes(cid, 16, 20, 21, 21, 21, 1_700_000_000).is_err());
    assert!(repo.remap_neural_attributes(cid, 28, 17, 18, 18, 18, 1_700_000_000).is_err());
    assert!(repo.remap_neural_attributes(cid, 20, 20, 20, 20, 20, 1_700_000_000).is_err());

    // First timed remap sets yearly cooldown (365 * 86_400 = 31_536_000s)
    let r1 = repo.remap_neural_attributes(cid, 17, 27, 21, 17, 17, 1_700_000_000).unwrap();
    assert_eq!(r1.neural.intelligence, 27);
    assert_eq!(r1.neural.remap_cooldown_until_unix, Some(1_700_000_000 + 31_536_000));

    // Remap during cooldown without bonus remaps fails
    repo.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&cid).unwrap().neural.bonus_remaps = 0;
    });
    assert!(repo.remap_neural_attributes(cid, 18, 26, 21, 17, 17, 1_700_000_100).is_err());

    // With bonus_remaps = 1, remap during cooldown succeeds and decrements bonus_remaps
    repo.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&cid).unwrap().neural.bonus_remaps = 1;
    });
    let r2 = repo.remap_neural_attributes(cid, 18, 26, 21, 17, 17, 1_700_000_100).unwrap();
    assert_eq!(r2.neural.bonus_remaps, 0);
    assert_eq!(r2.neural.intelligence, 26);

    // Mining ledger with waste does not leak system-wide to arbitrary structures,
    // while explicit observer entries record scoped structure volume.
    let obs_id = 1_000_000_000_999_i64;
    repo.with_mut_snapshot(|snap| {
        snap.structures.insert(
            obs_id,
            UpwellStructureRecord {
                structure_id: obs_id,
                type_id: 35835,
                owner_corp_id: 1_000_009,
                solar_system_id: 30_000_142,
                name: "Athanor".into(),
                position: [0.0; 3],
                state: "ShieldVulnerable".into(),
                ..UpwellStructureRecord::default()
            },
        );
    });
    repo.record_mining_ledger_entry(cid, 30_000_142, 1230, 500, 1_704_067_200).unwrap();
    repo.record_mining_ledger_entry_with_waste(cid, 30_000_142, 1228, 300, 120, 1_704_067_260).unwrap();

    let entries = repo.get_mining_ledger(cid);
    assert_eq!(entries.len(), 2);
    let with_waste = repo.get_mining_ledger_with_waste(cid);
    assert_eq!(with_waste[0].1, 0);
    assert_eq!(with_waste[1].1, 120);

    assert!(repo.get_observers_with_mining_events().is_empty());
    assert!(repo.get_observer_mining_ledger(obs_id).is_empty());

    repo.record_observer_mining_ledger_entry(obs_id, cid, 45492, 300, 1_704_067_260).unwrap();
    assert_eq!(repo.get_observers_with_mining_events(), vec![obs_id]);
    assert_eq!(repo.get_observer_mining_ledger(obs_id).len(), 1);
}

#[test]
fn dock_if_in_space_transition_fallback_and_mining_waste_edges() {
    let repo = WorldRepository::with_demo_seed();
    let sde = test_sde();
    let cid = 90_000_001_i64;
    let ship_id = repo.with_snapshot(|s| s.characters[&cid].active_ship_id);
    let station_id = 60_003_760_i64;
    let bad_sys_struct = 1_000_000_555_001_i64;
    let destroyed_struct = 1_000_000_555_002_i64;
    let live_struct = 1_000_000_555_003_i64;

    repo.with_mut_snapshot(|snap| {
        snap.structures.insert(
            bad_sys_struct,
            UpwellStructureRecord {
                structure_id: bad_sys_struct,
                solar_system_id: 30_002_187,
                state: "ShieldVulnerable".into(),
                name: "WrongSys".into(),
                ..UpwellStructureRecord::default()
            },
        );
        snap.structures.insert(
            destroyed_struct,
            UpwellStructureRecord {
                structure_id: destroyed_struct,
                solar_system_id: 30_000_142,
                state: "Destroyed".into(),
                name: "Wreck".into(),
                ..UpwellStructureRecord::default()
            },
        );
        snap.structures.insert(
            live_struct,
            UpwellStructureRecord {
                structure_id: live_struct,
                solar_system_id: 30_000_142,
                state: "ShieldVulnerable".into(),
                name: "LiveFort".into(),
                ..UpwellStructureRecord::default()
            },
        );
    });

    // dock_character rejects wrong-system and Destroyed structures, and skips ship relocation when ship isn't in space.
    assert!(matches!(
        repo.dock_character(cid, bad_sys_struct, true),
        Err(DbError::InvalidDestinationLocation { .. })
    ));
    assert!(matches!(
        repo.dock_character(cid, destroyed_struct, true),
        Err(DbError::InvalidDestinationLocation { .. })
    ));
    repo.with_mut_snapshot(|snap| {
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = station_id;
        }
    });
    let docked_with_distant_ship = repo.dock_character(cid, live_struct, true).unwrap();
    assert_eq!(docked_with_distant_ship.structure_id, Some(live_struct));
    assert_eq!(docked_with_distant_ship.station_id, None);
    assert_eq!(repo.with_snapshot(|s| s.items[&ship_id].location_id), station_id);

    // Put character in space with matching ship location and zeroed constellation/region.
    repo.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.station_id = None;
        ch.structure_id = None;
        ch.solar_system_id = 30_000_142;
        ch.constellation_id = 0;
        ch.region_id = 0;
        let ship = snap.items.get_mut(&ship_id).unwrap();
        ship.location_id = 30_000_142;
        ship.flag = InventoryFlag::None;
    });

    // Empty SDE fallback defaults zero constellation/region to 20_000_020 / 10_000_002 and preserves +1 increments.
    let empty_sde = SdeRegistry::default();
    let (v_before, e_before, sv_before) = repo.with_snapshot(|s| {
        (s.characters[&cid].version, s.characters[&cid].system_epoch, s.items[&ship_id].version)
    });
    let jumped = repo
        .transition_character_solar_system_if_at(cid, 30_000_142, 30_000_144, &empty_sde)
        .unwrap();
    assert_eq!(jumped.constellation_id, 20_000_020);
    assert_eq!(jumped.region_id, 10_000_002);
    assert_eq!(jumped.version, v_before + 1);
    assert_eq!(jumped.system_epoch, e_before + 1);
    assert_eq!(repo.with_snapshot(|s| s.items[&ship_id].version), sv_before + 1);

    // Transition back to 30_000_142 and test dock_character_if_in_space guards and station path.
    let jumped2 = repo
        .transition_character_solar_system_if_at(cid, 30_000_144, 30_000_142, &sde)
        .unwrap();
    assert_eq!(jumped2.solar_system_id, 30_000_142);

    assert!(matches!(
        repo.dock_character_if_in_space(cid, 30_002_187, station_id, false),
        Err(DbError::ValidationError(_))
    ));
    assert!(matches!(
        repo.dock_character_if_in_space(cid, 30_000_142, destroyed_struct, true),
        Err(DbError::InvalidDestinationLocation { .. })
    ));

    // Docking at structure sets structure_id & clears station_id; docking at station sets station_id & clears structure_id.
    let (sv2, cv2, ce2) = repo.with_snapshot(|s| {
        (s.items[&ship_id].version, s.characters[&cid].version, s.characters[&cid].system_epoch)
    });
    let docked_st = repo
        .dock_character_if_in_space(cid, 30_000_142, live_struct, true)
        .unwrap();
    assert_eq!(docked_st.structure_id, Some(live_struct));
    assert_eq!(docked_st.station_id, None);
    assert_eq!(docked_st.version, cv2 + 1);
    assert_eq!(docked_st.system_epoch, ce2 + 1);
    assert_eq!(repo.with_snapshot(|s| s.items[&ship_id].version), sv2 + 1);

    // While docked in a structure (with station_id == None), both in-space guards reject.
    assert!(matches!(
        repo.dock_character_if_in_space(cid, 30_000_142, station_id, false),
        Err(DbError::ValidationError(_))
    ));
    assert!(matches!(
        repo.transition_character_solar_system_if_at(cid, 30_000_142, 30_000_144, &sde),
        Err(DbError::ValidationError(_))
    ));

    // Undock to test station branch + distant ship branch in dock_character_if_in_space.
    repo.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.station_id = None;
        ch.structure_id = None;
        let ship = snap.items.get_mut(&ship_id).unwrap();
        ship.location_id = live_struct; // not in space!
    });
    let ship_ver_kept = repo.with_snapshot(|s| s.items[&ship_id].version);
    let docked_sta = repo
        .dock_character_if_in_space(cid, 30_000_142, station_id, false)
        .unwrap();
    assert_eq!(docked_sta.station_id, Some(station_id));
    assert_eq!(docked_sta.structure_id, None);
    assert_eq!(repo.with_snapshot(|s| s.items[&ship_id].location_id), live_struct);
    assert_eq!(repo.with_snapshot(|s| s.items[&ship_id].version), ship_ver_kept);

    // Mining ledger waste boundary: 0 and negative waste omit waste-map entries; positive waste records.
    repo.with_mut_snapshot(|snap| {
        snap.mining_ledger.retain(|r| r.character_id != cid);
        snap.mining_and_ess_state.mining_ledger_waste.clear();
    });
    let base_idx = repo.with_snapshot(|s| s.mining_ledger.len());
    repo.record_mining_ledger_entry_with_waste(cid, 30_000_142, 1230, 100, -5, 1_704_067_200)
        .unwrap();
    repo.record_mining_ledger_entry_with_waste(cid, 30_000_142, 1230, 100, 0, 1_704_067_200)
        .unwrap();
    repo.record_mining_ledger_entry_with_waste(cid, 30_000_142, 1228, 250, 40, 1_704_067_200)
        .unwrap();
    repo.record_mining_ledger_entry_with_waste(cid, 30_000_142, 1228, 250, 15, 1_704_067_200)
        .unwrap();
    let ledger = repo.get_mining_ledger_with_waste(cid);
    assert_eq!(ledger.len(), 4);
    assert_eq!((ledger[0].0.type_id, ledger[0].1), (1230, 0));
    assert_eq!((ledger[1].0.type_id, ledger[1].1), (1230, 0));
    assert_eq!((ledger[2].0.type_id, ledger[2].1), (1228, 40));
    assert_eq!((ledger[3].0.type_id, ledger[3].1), (1228, 15));
    repo.with_snapshot(|s| {
        assert!(!s.mining_and_ess_state.mining_ledger_waste.contains_key(&base_idx));
        assert!(!s
            .mining_and_ess_state
            .mining_ledger_waste
            .contains_key(&(base_idx + 1)));
    });
}

#[test]
fn rollback_undock_restores_structure_id_without_polluting_station_id() {
    let sde = test_sde();
    let repo = WorldRepository::with_demo_seed();
    let uid = repo.provision_player_account("rollback_struct_user", "pass");
    let created = repo
        .create_character_with_system(
            uid,
            "Struct Rollback",
            1,
            1,
            1,
            17,
            &sde,
            Some(30_000_142),
        )
        .expect("create character");
    let cid = created.character_id;
    let ship_id = created.active_ship_id;

    // 1) Small-ID Upwell structure registered in snap.structures (`< 1_000_000_000_000`).
    let small_struct = 1_700_055_i64;
    repo.with_mut_snapshot(|snap| {
        snap.structures.insert(
            small_struct,
            UpwellStructureRecord {
                structure_id: small_struct,
                type_id: 35832,
                owner_corp_id: 1_000_044,
                solar_system_id: 30_000_142,
                name: "Test Astrahus".into(),
                position: [50_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10_000.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.station_id = None;
            ch.structure_id = Some(small_struct);
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = small_struct;
            ship.flag = InventoryFlag::Hangar;
        }
    });
    let (undocked_loc, _, _) = repo.undock_character(uid, cid).expect("undock small struct");
    assert_eq!(undocked_loc, small_struct);
    repo.rollback_undock(cid, small_struct, ship_id)
        .expect("rollback undock for registered small structure");
    repo.with_snapshot(|snap| {
        let ch = &snap.characters[&cid];
        assert_eq!(ch.structure_id, Some(small_struct));
        assert_eq!(ch.station_id, None);
        let ship = &snap.items[&ship_id];
        assert_eq!(ship.location_id, small_struct);
        assert_eq!(ship.flag, InventoryFlag::Hangar);
    });

    // 2) Production-range Upwell structure ID (`>= 1_000_000_000_000`) is detected strictly via
    //    `snap.structures` (no magic numeric threshold fallback): unregistered IDs do not silently
    //    resolve as structures, while registered structures restore `structure_id`.
    let unregistered_large_id = 1_000_000_000_777_i64;
    repo.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.station_id = None;
            ch.structure_id = Some(unregistered_large_id);
        }
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = unregistered_large_id;
            ship.flag = InventoryFlag::Hangar;
        }
    });
    let (undocked_large, _, _) = repo.undock_character(uid, cid).expect("undock large struct");
    assert_eq!(undocked_large, unregistered_large_id);
    repo.rollback_undock(cid, unregistered_large_id, ship_id)
        .expect("rollback undock for unregistered id");
    repo.with_snapshot(|snap| {
        let ch = &snap.characters[&cid];
        assert_eq!(
            ch.structure_id, None,
            "rollback_undock must not use magic >= 1e12 threshold when structure is absent from snap.structures"
        );
        assert_eq!(ch.station_id, Some(unregistered_large_id));
    });

    // Explicit `try_rollback_undock_at(..., is_structure: true)` still restores structure_id directly.
    let _ = repo.undock_character(uid, cid).expect("re-undock");
    repo.try_rollback_undock_at(cid, unregistered_large_id, ship_id, true)
        .expect("try_rollback_undock_at explicit structure");
    repo.with_snapshot(|snap| {
        let ch = &snap.characters[&cid];
        assert_eq!(ch.structure_id, Some(unregistered_large_id));
        assert_eq!(ch.station_id, None);
        let ship = &snap.items[&ship_id];
        assert_eq!(ship.location_id, unregistered_large_id);
        assert_eq!(ship.flag, InventoryFlag::Hangar);
    });

    // 3) NPC station rollback clears any structure_id and restores station_id.
    repo.try_rollback_undock_at(cid, 60_003_760, ship_id, false)
        .expect("try_rollback_undock_at NPC station");
    repo.with_snapshot(|snap| {
        let ch = &snap.characters[&cid];
        assert_eq!(ch.station_id, Some(60_003_760));
        assert_eq!(ch.structure_id, None);
        let ship = &snap.items[&ship_id];
        assert_eq!(ship.location_id, 60_003_760);
        assert_eq!(ship.flag, InventoryFlag::Hangar);
    });

    // 4) Missing character returns CharacterNotFound instead of silently succeeding.
    assert!(matches!(
        repo.rollback_undock(99_999_999, 60_003_760, ship_id),
        Err(DbError::CharacterNotFound(99_999_999))
    ));
    assert!(matches!(
        repo.try_rollback_undock_at(99_999_999, 60_003_760, ship_id, false),
        Err(DbError::CharacterNotFound(99_999_999))
    ));
}

#[test]
fn rollback_undock_propagates_sqlite_commit_failure_instead_of_swallowing() {
    let sde = test_sde();
    let tmp_dir = std::env::temp_dir().join(format!(
        "evomu_rollback_undock_fault_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("world.sqlite");
    let repo = WorldRepository::open_sqlite(&db_path).expect("open sqlite");

    let uid = repo.provision_player_account("rollback_fault_user", "pass");
    let created = repo
        .create_character_with_system(
            uid,
            "Fault Rollback Pilot",
            1,
            1,
            1,
            17,
            &sde,
            Some(30_000_142),
        )
        .expect("create character");
    let cid = created.character_id;
    let ship_id = created.active_ship_id;
    let (station_id, _, _) = repo.undock_character(uid, cid).expect("undock");

    // Injected SQLite commit failure must surface `Err(DbError::PersistenceFailure(_))`
    // rather than silently returning `()` while leaving the character stranded in space.
    repo.set_fault_plan_for_test(crate::TxFaultPlan::FailAtCommit);
    let err1 = repo
        .rollback_undock(cid, station_id, ship_id)
        .expect_err("rollback_undock must return PersistenceFailure on commit fault");
    assert!(matches!(err1, DbError::PersistenceFailure(_)));

    repo.set_fault_plan_for_test(crate::TxFaultPlan::FailAtCommit);
    let err2 = repo
        .try_rollback_undock_at(cid, station_id, ship_id, false)
        .expect_err("try_rollback_undock_at must return PersistenceFailure on commit fault");
    assert!(matches!(err2, DbError::PersistenceFailure(_)));

    // Clean retry succeeds and restores docked station & ship hangar state.
    repo.rollback_undock(cid, station_id, ship_id)
        .expect("retry rollback_undock succeeds");
    repo.with_snapshot(|snap| {
        assert_eq!(snap.characters[&cid].station_id, Some(station_id));
        assert_eq!(snap.characters[&cid].structure_id, None);
        assert_eq!(snap.items[&ship_id].location_id, station_id);
        assert_eq!(snap.items[&ship_id].flag, InventoryFlag::Hangar);
    });

    drop(repo);
    let _ = std::fs::remove_dir_all(&tmp_dir);
}
