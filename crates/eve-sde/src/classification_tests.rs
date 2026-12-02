use crate::classification::{
    cat_ids, classify_location, classify_npc_group, classify_npc_type, classify_owner,
    classify_slot_flag, classify_system, group_ids, is_abyssal_system, is_abyssal_system_id_range,
    is_alliance, is_anomic_burner_restricted_ship, is_attackable_npc_group,
    is_attackable_npc_type, is_character, is_cloak_group, is_cloak_type, is_container_group,
    is_faction, is_fitted_slot_flag_id, is_high_sec_system, is_kspace_system, is_low_sec_system,
    is_mining_module_group, is_mining_module_type, is_non_void_solar_system_id_range,
    is_npc_corp_id_range, is_npc_corporation, is_npc_station_id_range, is_null_sec_system,
    is_player_corp_id_range, is_player_corporation, is_pochven_system, is_solar_system_id,
    is_solar_system_id_range, is_station_id, is_structure_id, is_unknown_space_system_id_range,
    is_void_system, is_weapon_group, is_weapon_type, is_wormhole_system,
    is_wormhole_system_id_range, is_zarzakh_system, LocationKind, NpcKind, OwnerKind,
    SdeGroupSets, SlotKind, SystemClass, ABYSSAL_SYSTEM_ID_RANGE, POCHVEN_REGION_ID,
    SOLAR_SYSTEM_ID_MIN, STATION_ID_MIN, ZARZAKH_SYSTEM_ID,
};
use crate::{
    AgentInfo, CategoryId, ConstellationInfo, DogmaEffectType, FactionInfo, GroupId, GroupInfo,
    InvType, NpcCorporationInfo, RegionInfo, SdeRegistry, SolarSystem, StationInfo, TypeId,
};
use glam::DVec3;
use std::collections::{HashMap, HashSet};

fn make_group(group_id: GroupId, category_id: CategoryId, name: &str, published: bool) -> GroupInfo {
    GroupInfo {
        group_id,
        category_id,
        name: name.to_string(),
        anchorable: false,
        anchored: false,
        fittable_non_singleton: false,
        use_base_price: true,
        published,
    }
}

fn make_type(type_id: TypeId, group_id: GroupId, category_id: CategoryId, name: &str) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id,
        name: name.to_string(),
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
        description: String::new(),
        effect_ids: Vec::new(),
        default_attributes: HashMap::new(),
    }
}

#[test]
fn slot_flag_classification_matches_eve_db_fitted_flags_across_0_to_255() {
    for flag_id in 0u16..=255u16 {
        let expected_fitted = matches!(
            flag_id,
            7 | 11..=34 | 56 | 57 | 88 | 89 | 92..=94 | 125..=129 | 159..=163 | 164..=171 | 180
        );
        assert_eq!(
            is_fitted_slot_flag_id(flag_id),
            expected_fitted,
            "is_fitted_slot_flag_id({flag_id}) diverged from eve_db::inventory::is_fitted_slot_flag"
        );
        let kind = classify_slot_flag(flag_id);
        assert_eq!(
            !matches!(kind, SlotKind::NotFitted),
            expected_fitted,
            "classify_slot_flag({flag_id}) = {kind:?} must align with expected_fitted={expected_fitted}"
        );
    }

    assert_eq!(classify_slot_flag(0), SlotKind::NotFitted);
    assert_eq!(classify_slot_flag(4), SlotKind::NotFitted);
    assert_eq!(classify_slot_flag(5), SlotKind::NotFitted);
    assert_eq!(classify_slot_flag(11), SlotKind::Low);
    assert_eq!(classify_slot_flag(18), SlotKind::Low);
    assert_eq!(classify_slot_flag(19), SlotKind::Med);
    assert_eq!(classify_slot_flag(26), SlotKind::Med);
    assert_eq!(classify_slot_flag(27), SlotKind::High);
    assert_eq!(classify_slot_flag(34), SlotKind::High);
    assert_eq!(classify_slot_flag(92), SlotKind::Rig);
    assert_eq!(classify_slot_flag(94), SlotKind::Rig);
    assert_eq!(classify_slot_flag(125), SlotKind::Subsystem);
    assert_eq!(classify_slot_flag(129), SlotKind::Subsystem);
    assert_eq!(classify_slot_flag(164), SlotKind::Service);
    assert_eq!(classify_slot_flag(171), SlotKind::Service);
    assert_eq!(classify_slot_flag(88), SlotKind::ImplantsOrBoosters);
    assert_eq!(classify_slot_flag(89), SlotKind::ImplantsOrBoosters);
    assert_eq!(classify_slot_flag(7), SlotKind::HiddenMod);
    assert_eq!(classify_slot_flag(56), SlotKind::HiddenMod);
    assert_eq!(classify_slot_flag(57), SlotKind::HiddenMod);
    assert_eq!(classify_slot_flag(159), SlotKind::Special);
    assert_eq!(classify_slot_flag(163), SlotKind::Special);
    assert_eq!(classify_slot_flag(180), SlotKind::Special);
    assert!(SlotKind::High.is_rack_slot());
    assert!(SlotKind::Service.is_rack_slot());
    assert!(!SlotKind::NotFitted.is_rack_slot());
    assert!(!SlotKind::ImplantsOrBoosters.is_rack_slot());
}

#[test]
fn synthetic_owner_and_location_classification_covers_all_ranges_and_sde_tables() {
    let mut sde = SdeRegistry::default();
    sde.factions.insert(
        42,
        FactionInfo {
            faction_id: 42,
            name: "Synthetic Faction".to_string(),
            corporation_id: None,
            militia_corporation_id: None,
            solar_system_id: None,
            size_factor: 1.0,
            description: String::new(),
        },
    );
    sde.npc_corporations.insert(
        777,
        NpcCorporationInfo {
            corporation_id: 777,
            name: "Synthetic NPC Corp".to_string(),
            ticker_name: "SNPC".to_string(),
            faction_id: Some(42),
            solar_system_id: None,
            station_id: None,
            tax_rate: 0.1,
            ceo_id: None,
        },
    );
    sde.agents.insert(
        888,
        AgentInfo {
            agent_id: 888,
            name: "Synthetic Agent".to_string(),
            corporation_id: 777,
            station_id: None,
            solar_system_id: None,
            level: 4,
            division_id: 24,
            agent_type_id: 2,
            is_locator: false,
            research_skills: Vec::new(),
        },
    );
    sde.stations.insert(
        12_345,
        StationInfo {
            station_id: 12_345,
            solar_system_id: 30_000_142,
            constellation_id: 20_000_020,
            region_id: 10_000_002,
            station_type_id: 1529,
            name: "Synthetic Station".to_string(),
            position: DVec3::ZERO,
            owner_corporation_id: 777,
            owner_faction_id: Some(42),
            operation_id: 1,
            reprocessing_efficiency: 0.5,
            reprocessing_stations_take: 0.05,
            is_conquerable: false,
            orbit_id: None,
            has_clone_bay: true,
        },
    );

    assert_eq!(classify_owner(&sde, 0), OwnerKind::Unknown);
    assert_eq!(classify_owner(&sde, -5), OwnerKind::Unknown);
    assert_eq!(classify_owner(&sde, 42), OwnerKind::Faction);
    assert_eq!(classify_owner(&sde, 500_001), OwnerKind::Faction);
    assert!(is_faction(&sde, 500_001));
    assert_eq!(classify_owner(&sde, 777), OwnerKind::NpcCorporation);
    assert_eq!(classify_owner(&sde, 1_000_125), OwnerKind::NpcCorporation);
    assert!(is_npc_corporation(&sde, 0));
    assert!(is_npc_corporation(&sde, -1));
    assert!(is_npc_corporation(&sde, 777));
    assert!(is_npc_corporation(&sde, 1_000_125));
    assert!(!is_npc_corporation(&sde, 98_000_001));

    assert_eq!(classify_owner(&sde, 888), OwnerKind::Character);
    assert_eq!(classify_owner(&sde, 3_010_001), OwnerKind::Character);
    assert_eq!(classify_owner(&sde, 90_000_001), OwnerKind::Character);
    assert_eq!(classify_owner(&sde, 2_100_000_001), OwnerKind::Character);
    assert!(is_character(&sde, 90_000_001));

    assert_eq!(classify_owner(&sde, 2_000_001), OwnerKind::PlayerCorporation);
    assert_eq!(classify_owner(&sde, 98_000_001), OwnerKind::PlayerCorporation);
    assert!(is_player_corporation(&sde, 98_000_001));

    assert_eq!(classify_owner(&sde, 99_000_001), OwnerKind::Alliance);
    assert!(is_alliance(&sde, 99_000_001));

    // Non-owner spatial, Upwell structure, and 64-bit dynamic IDs must classify as Unknown.
    assert_eq!(
        classify_owner(&sde, i64::from(i32::MAX)),
        OwnerKind::Character
    );
    assert!(is_character(&sde, i64::from(i32::MAX)));
    assert_eq!(classify_owner(&sde, 30_000_142), OwnerKind::Unknown);
    assert_eq!(classify_owner(&sde, 60_003_760), OwnerKind::Unknown);
    assert_eq!(
        classify_owner(&sde, i64::from(i32::MAX) + 1),
        OwnerKind::Unknown
    );
    assert!(!is_character(&sde, i64::from(i32::MAX) + 1));
    assert_eq!(classify_owner(&sde, 1_000_000_000_000), OwnerKind::Unknown);
    assert!(!is_character(&sde, 1_000_000_000_000));
    assert_eq!(classify_owner(&sde, 1_000_000_000_001), OwnerKind::Unknown);
    assert!(!is_character(&sde, 1_000_000_000_001));
    assert_eq!(classify_owner(&sde, i64::MAX), OwnerKind::Unknown);
    assert!(!is_character(&sde, i64::MAX));

    assert_eq!(classify_location(&sde, 0), LocationKind::Invalid);
    assert_eq!(classify_location(&sde, -42), LocationKind::Invalid);
    assert_eq!(classify_location(&sde, 12_345), LocationKind::Station);
    assert_eq!(classify_location(&sde, 60_003_760), LocationKind::Station);
    assert_eq!(classify_location(&sde, 61_000_001), LocationKind::Station);
    assert!(is_station_id(&sde, 60_003_760));
    assert!(!is_station_id(&sde, 1_000_000_000_001));

    assert_eq!(classify_location(&sde, 30_000_142), LocationKind::SolarSystem);
    assert_eq!(classify_location(&sde, 31_000_001), LocationKind::SolarSystem);
    assert!(is_solar_system_id(&sde, 30_000_142));
    assert!(!is_solar_system_id(&sde, 40_000_001));

    assert_eq!(
        classify_location(&sde, 1_000_000_000_000),
        LocationKind::Structure
    );
    assert_eq!(
        classify_location(&sde, 1_000_000_000_999),
        LocationKind::Structure
    );
    assert!(is_structure_id(1_000_000_000_000));
    assert!(!is_structure_id(60_003_760));

    assert_eq!(classify_location(&sde, 40_000_001), LocationKind::OtherItem);
    assert_eq!(classify_location(&sde, 50_000_001), LocationKind::OtherItem);
    assert_eq!(classify_location(&sde, 500_000_001), LocationKind::OtherItem);
}

#[test]
fn range_only_corp_helpers_cover_exact_boundaries() {
    assert!(!is_npc_corp_id_range(-1));
    assert!(!is_npc_corp_id_range(0));
    assert!(!is_npc_corp_id_range(999_999));
    assert!(is_npc_corp_id_range(1_000_000));
    assert!(is_npc_corp_id_range(1_000_125));
    assert!(is_npc_corp_id_range(1_999_999));
    assert!(!is_npc_corp_id_range(2_000_000));
    assert!(!is_npc_corp_id_range(98_000_001));

    assert!(!is_player_corp_id_range(0));
    assert!(!is_player_corp_id_range(1_999_999));
    assert!(is_player_corp_id_range(2_000_000));
    assert!(is_player_corp_id_range(2_999_999));
    assert!(!is_player_corp_id_range(3_000_000));
    assert!(!is_player_corp_id_range(97_999_999));
    assert!(is_player_corp_id_range(98_000_000));
    assert!(is_player_corp_id_range(98_999_999));
    assert!(!is_player_corp_id_range(99_000_000));
    assert!(!is_player_corp_id_range(2_100_000_001));
}

#[test]
fn range_only_location_and_system_helpers_cover_exact_boundaries() {
    assert_eq!(POCHVEN_REGION_ID, 10_000_070);
    assert_eq!(SOLAR_SYSTEM_ID_MIN, 30_000_000);
    assert_eq!(ZARZAKH_SYSTEM_ID, 30_100_000);
    assert_eq!(STATION_ID_MIN, 60_000_000);
    assert_eq!(ABYSSAL_SYSTEM_ID_RANGE, 32_000_000..=32_999_999);

    assert!(!is_npc_station_id_range(-1));
    assert!(!is_npc_station_id_range(0));
    assert!(!is_npc_station_id_range(59_999_999));
    assert!(is_npc_station_id_range(60_000_000));
    assert!(is_npc_station_id_range(60_003_760));
    assert!(is_npc_station_id_range(63_999_999));
    assert!(!is_npc_station_id_range(64_000_000));
    assert!(!is_npc_station_id_range(69_999_999));
    assert!(!is_npc_station_id_range(1_000_000_000_000));

    assert!(!is_solar_system_id_range(-1));
    assert!(!is_solar_system_id_range(0));
    assert!(!is_solar_system_id_range(29_999_999));
    assert!(is_solar_system_id_range(30_000_000));
    assert!(is_solar_system_id_range(30_000_142));
    assert!(is_solar_system_id_range(34_000_001));
    assert!(is_solar_system_id_range(39_999_999));
    assert!(!is_solar_system_id_range(40_000_000));

    assert!(!is_non_void_solar_system_id_range(-1));
    assert!(!is_non_void_solar_system_id_range(29_999_999));
    assert!(is_non_void_solar_system_id_range(30_000_000));
    assert!(is_non_void_solar_system_id_range(31_000_001));
    assert!(is_non_void_solar_system_id_range(32_999_999));
    assert!(!is_non_void_solar_system_id_range(33_000_000));
    assert!(!is_non_void_solar_system_id_range(34_000_001));

    assert!(!is_wormhole_system_id_range(30_999_999));
    assert!(is_wormhole_system_id_range(31_000_000));
    assert!(is_wormhole_system_id_range(31_000_001));
    assert!(is_wormhole_system_id_range(31_999_999));
    assert!(!is_wormhole_system_id_range(32_000_000));

    assert!(!is_abyssal_system_id_range(31_999_999));
    assert!(is_abyssal_system_id_range(32_000_000));
    assert!(is_abyssal_system_id_range(32_000_001));
    assert!(is_abyssal_system_id_range(32_999_999));
    assert!(!is_abyssal_system_id_range(33_000_000));
    assert!(!is_abyssal_system_id_range(34_000_001));

    assert!(!is_unknown_space_system_id_range(0));
    assert!(!is_unknown_space_system_id_range(30_100_000));
    assert!(!is_unknown_space_system_id_range(30_999_999));
    assert!(is_unknown_space_system_id_range(31_000_000));
    assert!(is_unknown_space_system_id_range(31_000_001));
    assert!(is_unknown_space_system_id_range(32_000_001));
    assert!(is_unknown_space_system_id_range(34_000_001));
}

#[test]
fn synthetic_system_classification_and_group_sets_cache_behave_cleanly_across_clones() {
    let mut sde = SdeRegistry::default();
    sde.regions.insert(
        11_000_001,
        RegionInfo {
            region_id: 11_000_001,
            name: "Synth WH Region".to_string(),
            center: [0.0; 3],
            faction_id: None,
            wormhole_class_id: Some(3),
        },
    );
    sde.constellations.insert(
        21_000_001,
        ConstellationInfo {
            constellation_id: 21_000_001,
            region_id: 11_000_001,
            name: "Synth WH Const".to_string(),
            center: [0.0; 3],
            faction_id: None,
            wormhole_class_id: None,
        },
    );
    sde.solar_systems.insert(
        30_000_142,
        SolarSystem {
            solar_system_id: 30_000_142,
            constellation_id: 20_000_020,
            region_id: 10_000_002,
            name: "Jita".to_string(),
            security_status: 0.946,
            radius: 1.0e13,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: Some(7),
        },
    );
    sde.solar_systems.insert(
        30_002_813,
        SolarSystem {
            solar_system_id: 30_002_813,
            constellation_id: 20_000_020,
            region_id: 10_000_033,
            name: "Tama".to_string(),
            security_status: 0.283,
            radius: 1.0e13,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: Some(8),
        },
    );
    sde.solar_systems.insert(
        30_004_759,
        SolarSystem {
            solar_system_id: 30_004_759,
            constellation_id: 20_000_020,
            region_id: 10_000_060,
            name: "1DQ1-A".to_string(),
            security_status: -0.386,
            radius: 1.0e13,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: Some(9),
        },
    );
    // Inherit wormhole_class_id from region when solar_system and constellation omit it.
    sde.solar_systems.insert(
        31_001_000,
        SolarSystem {
            solar_system_id: 31_001_000,
            constellation_id: 21_000_001,
            region_id: 11_000_001,
            name: "J-Inherited".to_string(),
            security_status: -0.99,
            radius: 1.0e13,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: None,
        },
    );
    // V24 Void system carries wormhole_class_id=19 in SQLite, must still map to Void.
    sde.solar_systems.insert(
        34_000_001,
        SolarSystem {
            solar_system_id: 34_000_001,
            constellation_id: 24_000_001,
            region_id: 14_000_001,
            name: "V-001".to_string(),
            security_status: -0.99,
            radius: 1.0e13,
            galactic_pos_ly: [0.0; 3],
            planet_ids: Vec::new(),
            stations: Vec::new(),
            wormhole_class_id: Some(19),
        },
    );

    assert_eq!(classify_system(&sde, 30_000_142), SystemClass::HighSec);
    assert_eq!(classify_system(&sde, 30_002_813), SystemClass::LowSec);
    assert_eq!(classify_system(&sde, 30_004_759), SystemClass::NullSec);
    assert_eq!(classify_system(&sde, 31_001_000), SystemClass::Wormhole(3));
    assert_eq!(classify_system(&sde, 34_000_001), SystemClass::Void);
    assert_eq!(classify_system(&sde, 30_100_000), SystemClass::Zarzakh);
    assert_eq!(classify_system(&sde, 32_000_001), SystemClass::Abyssal);
    assert!(is_kspace_system(&sde, 30_000_142));
    assert!(!is_kspace_system(&sde, 31_001_000));

    // Populate synthetic dogma effects + types, warm cache, clone, mutate, and verify isolation.
    sde.effects.insert(
        10,
        DogmaEffectType {
            effect_id: 10,
            name: "targetAttack".to_string(),
            is_offensive: true,
            ..DogmaEffectType::default()
        },
    );
    sde.groups.insert(
        53,
        make_group(53, cat_ids::MODULE, "Energy Weapon", true),
    );
    sde.groups.insert(
        12,
        make_group(12, cat_ids::CELESTIAL, "Cargo Container", true),
    );
    let mut laser = make_type(451, 53, cat_ids::MODULE, "Dual Light Laser I");
    laser.effect_ids = vec![10];
    sde.types.insert(451, laser);

    assert!(is_weapon_type(&sde, 451));
    assert!(is_container_group(&sde, 12));
    assert!(!is_weapon_group(&sde, 74));

    let mut cloned = sde.clone();
    cloned
        .groups
        .insert(74, make_group(74, cat_ids::MODULE, "Hybrid Weapon", true));
    let mut blaster = make_type(568, 74, cat_ids::MODULE, "Heavy Neutron Blaster I");
    blaster.effect_ids = vec![10];
    cloned.types.insert(568, blaster);

    // Clone must reset `group_sets_cache`, so parent stays unchanged while clone picks up group 74.
    assert!(!is_weapon_group(&sde, 74));
    assert!(is_weapon_group(&cloned, 74));
    assert!(is_weapon_type(&cloned, 568));

    // Serde round-trip skips `group_sets_cache` cleanly and recomputes identical sets.
    let json = serde_json::to_string(&cloned).expect("serialize SdeRegistry");
    let roundtrip: SdeRegistry = serde_json::from_str(&json).expect("deserialize SdeRegistry");
    assert_eq!(roundtrip.group_sets(), cloned.group_sets());
    assert_eq!(
        SdeGroupSets::from_sde(&cloned),
        *cloned.group_sets(),
        "cached group_sets must equal fresh SdeGroupSets::from_sde"
    );
}

#[test]
fn real_v24_sde_classifications_and_group_sets_cover_all_rows_cleanly() {
    let sde = SdeRegistry::open(&SdeRegistry::default_db_path())
        .expect("data/evomu_sde.sqlite must open cleanly");

    // 0. Exhaustive cat_ids bijection against all 48 sde_categories rows.
    assert_eq!(cat_ids::ALL.len(), 48);
    let declared_cats: HashSet<CategoryId> = cat_ids::ALL.iter().copied().collect();
    assert_eq!(declared_cats.len(), cat_ids::ALL.len());
    let loaded_cats: HashSet<CategoryId> = sde.categories.keys().copied().collect();
    assert_eq!(
        declared_cats, loaded_cats,
        "cat_ids::ALL must form an exact bijection with sde.categories"
    );

    // 1. Owners: every faction, NPC corp, and agent classifies accurately.
    for &fid in sde.factions.keys() {
        assert_eq!(
            classify_owner(&sde, i64::from(fid)),
            OwnerKind::Faction,
            "faction {fid} must classify as OwnerKind::Faction"
        );
    }
    for &corp_id in sde.npc_corporations.keys() {
        assert_eq!(
            classify_owner(&sde, corp_id),
            OwnerKind::NpcCorporation,
            "npc corp {corp_id} must classify as OwnerKind::NpcCorporation"
        );
        assert!(is_npc_corporation(&sde, corp_id));
    }
    for &agent_id in sde.agents.keys() {
        assert_eq!(
            classify_owner(&sde, agent_id),
            OwnerKind::Character,
            "agent {agent_id} must classify as OwnerKind::Character"
        );
    }

    // 2. Stations & solar systems: every real record classifies consistently + exact counts.
    for &station_id in sde.stations.keys() {
        assert_eq!(
            classify_location(&sde, station_id),
            LocationKind::Station,
            "station {station_id} must classify as LocationKind::Station"
        );
        assert!(is_station_id(&sde, station_id));
    }

    let mut high = 0usize;
    let mut low = 0usize;
    let mut null = 0usize;
    let mut wh = 0usize;
    let mut pochven = 0usize;
    let mut abyssal = 0usize;
    let mut void = 0usize;
    let mut zarzakh = 0usize;
    let mut special = 0usize;

    for &sid in sde.solar_systems.keys() {
        assert_eq!(
            classify_location(&sde, i64::from(sid)),
            LocationKind::SolarSystem,
            "system {sid} must classify as LocationKind::SolarSystem"
        );
        match classify_system(&sde, sid) {
            SystemClass::HighSec => high += 1,
            SystemClass::LowSec => low += 1,
            SystemClass::NullSec => null += 1,
            SystemClass::Wormhole(c) => {
                assert!(matches!(c, 1..=6 | 12..=18), "unexpected WH class {c} on {sid}");
                wh += 1;
            }
            SystemClass::Pochven => pochven += 1,
            SystemClass::Abyssal => abyssal += 1,
            SystemClass::Void => void += 1,
            SystemClass::Zarzakh => zarzakh += 1,
            SystemClass::Special => special += 1,
        }
    }

    assert_eq!(high, 1246);
    assert_eq!(low, 687);
    assert_eq!(null, 3511);
    assert_eq!(wh, 2604);
    assert_eq!(pochven, 27);
    assert_eq!(abyssal, 200);
    assert_eq!(void, 201);
    assert_eq!(zarzakh, 1);
    assert_eq!(special, 13);

    // Representative system spot checks.
    assert!(is_high_sec_system(&sde, 30_000_142)); // Jita
    assert!(is_high_sec_system(&sde, 30_002_187)); // Amarr
    assert!(is_low_sec_system(&sde, 30_002_813)); // Tama
    assert!(is_low_sec_system(&sde, 30_002_718)); // Rancer
    assert!(is_null_sec_system(&sde, 30_004_759)); // 1DQ1-A
    assert!(is_null_sec_system(&sde, 30_001_161)); // HED-GP
    assert_eq!(classify_system(&sde, 31_000_005), SystemClass::Wormhole(12)); // Thera
    assert!(is_wormhole_system(&sde, 31_000_001)); // Sentinel MZ (C14)
    assert!(is_pochven_system(&sde, 30_003_504)); // Niarja
    assert!(is_abyssal_system(&sde, 32_000_001)); // AD001
    assert!(is_void_system(&sde, 34_000_001)); // V-001
    assert!(is_zarzakh_system(&sde, 30_100_000)); // Zarzakh
    assert!(is_kspace_system(&sde, 30_000_142));
    assert!(!is_kspace_system(&sde, 30_003_504));
    assert!(!is_kspace_system(&sde, 30_100_000));
    assert!(!is_kspace_system(&sde, 32_000_001));
    assert!(!is_kspace_system(&sde, 34_000_001));

    // 3. SDE-derived module / container / NPC group sets.
    let sets = sde.group_sets();
    assert_eq!(sets.cloaks.len(), 1);
    assert!(is_cloak_group(&sde, 330));
    assert!(is_cloak_type(&sde, 11_370)); // Prototype Cloaking Device I
    assert!(is_cloak_type(&sde, 11_578)); // Covert Ops Cloaking Device II
    assert!(!is_cloak_type(&sde, 587)); // Rifter

    assert_eq!(sets.mining_modules.len(), 6);
    assert!(is_mining_module_group(&sde, 54)); // Mining Laser
    assert!(is_mining_module_type(&sde, 483)); // Miner I
    assert!(is_mining_module_group(&sde, 464)); // Strip Miner
    assert!(is_mining_module_group(&sde, 737)); // Gas Cloud Scoop / Harvester
    assert!(!is_mining_module_group(&sde, 53));

    assert!(sets.weapons.len() >= 25);
    assert!(is_weapon_group(&sde, 53)); // Energy Weapon
    assert!(is_weapon_group(&sde, 55)); // Projectile Weapon
    assert!(is_weapon_type(&sde, 568)); // Heavy Neutron Blaster I (group 74)
    assert!(is_weapon_group(&sde, 507)); // Missile Launcher Rocket
    assert!(is_weapon_group(&sde, 862)); // Missile Launcher Bomb
    assert!(is_weapon_group(&sde, 1328)); // Structure Guided Bomb Launcher
    assert!(is_weapon_group(&sde, 1986)); // Precursor Weapon
    assert!(is_weapon_group(&sde, 4060)); // Vorton Projector
    assert!(is_weapon_group(&sde, 4807)); // Breacher Pod Launchers
    // Non-weapon launchers & unpublished QA/countermeasure groups stay excluded.
    assert!(!is_weapon_group(&sde, 308)); // Countermeasure Launcher (unpublished)
    assert!(!is_weapon_group(&sde, 353)); // QA Module (unpublished)
    assert!(!is_weapon_group(&sde, 481)); // Scan Probe Launcher
    assert!(!is_weapon_type(&sde, 17_938)); // Core Probe Launcher I
    assert!(!is_weapon_group(&sde, 501)); // Festival Launcher
    assert!(!is_weapon_type(&sde, 19_660)); // Festival Launcher
    assert!(!is_weapon_group(&sde, 589)); // Interdiction Sphere Launcher
    assert!(!is_weapon_type(&sde, 22_782)); // Interdiction Sphere Launcher I
    assert!(!is_weapon_group(&sde, 54)); // Mining Laser

    assert_eq!(sets.containers.len(), 14);
    assert!(is_container_group(&sde, 12)); // Cargo Container
    assert!(is_container_group(&sde, 186)); // Wreck
    assert!(is_container_group(&sde, 340)); // Secure Cargo Container
    assert!(is_container_group(&sde, 448)); // Audit Log Secure Container
    assert!(is_container_group(&sde, 649)); // Freight Container
    assert!(is_container_group(&sde, 1246)); // Mobile Depot
    assert!(is_container_group(&sde, 1250)); // Mobile Tractor Unit

    // NPC classification & attackability.
    assert!(!sets.attackable_npcs.is_empty());
    assert!(is_attackable_npc_group(&sde, 550)); // Asteroid Angel Cartel Frigate
    assert!(is_attackable_npc_type(&sde, 2372)); // Angel Rogue
    assert_eq!(classify_npc_type(&sde, 2372), Some(NpcKind::CombatPirate));
    assert!(is_attackable_npc_group(&sde, 554)); // Asteroid Angel Cartel Hauler
    assert_eq!(
        classify_npc_type(&sde, 13_678),
        Some(NpcKind::IndustrialOrHauler)
    );
    assert_eq!(
        classify_npc_type(&sde, 77_066),
        Some(NpcKind::IndustrialOrHauler)
    );
    assert!(is_attackable_npc_group(&sde, 1402)); // Amarr Navy Roaming Battleship
    assert_eq!(
        classify_npc_type(&sde, 35_812),
        Some(NpcKind::SentryOrFactionNavy)
    );

    // CONCORD / Police / Customs / Authority Sentry / Non-Combat Props must NOT be attackable.
    assert!(!is_attackable_npc_group(&sde, 99)); // Sentry Gun
    assert_eq!(classify_npc_group(&sde, 99), Some(NpcKind::AuthoritySentry));
    assert!(!is_attackable_npc_group(&sde, 180)); // Protective Sentry Gun
    assert_eq!(classify_npc_group(&sde, 180), Some(NpcKind::AuthoritySentry));
    assert!(!is_attackable_npc_group(&sde, 4572)); // Homefront Operations Allied Dreadnought
    assert_eq!(classify_npc_group(&sde, 4572), Some(NpcKind::AuthoritySentry));
    assert!(!is_attackable_npc_group(&sde, 182)); // Police Drone
    assert_eq!(classify_npc_type(&sde, 9959), Some(NpcKind::ConcordOrPolice));
    assert!(!is_attackable_npc_group(&sde, 301)); // Concord Drone
    assert_eq!(classify_npc_type(&sde, 3863), Some(NpcKind::ConcordOrPolice));
    assert!(!is_attackable_npc_group(&sde, 446)); // Customs Official
    assert!(!is_attackable_npc_group(&sde, 306)); // Spawn Container
    assert_eq!(classify_npc_type(&sde, 2011), Some(NpcKind::NonCombatEntity));
    assert!(!is_attackable_npc_group(&sde, 319)); // Large Collidable Structure
    assert_eq!(classify_npc_type(&sde, 2896), Some(NpcKind::NonCombatEntity));
    assert!(!is_attackable_npc_group(&sde, 1878)); // ♦ Titan (0 HP)
    assert_eq!(
        classify_npc_type(&sde, 45_471),
        Some(NpcKind::NonCombatEntity)
    );
    assert!(!is_attackable_npc_group(&sde, 4771)); // Homefront Operations Noncombatant
    assert_eq!(classify_npc_type(&sde, 587), None); // Non-Entity (Rifter)

    // Exhaustive invariant: NpcKind::is_attackable agrees with is_attackable_npc_group / _type
    // across EVERY Entity group and EVERY Entity type in the SDE.
    for (&gid, group) in sde.groups.iter() {
        if group.category_id == cat_ids::ENTITY {
            assert_eq!(
                classify_npc_group(&sde, gid).is_some_and(NpcKind::is_attackable),
                is_attackable_npc_group(&sde, gid),
                "NpcKind::is_attackable diverged from is_attackable_npc_group for Entity group {gid} ({})",
                group.name
            );
        }
    }
    for (&tid, ty) in sde.types.iter() {
        if ty.category_id == cat_ids::ENTITY {
            assert_eq!(
                classify_npc_type(&sde, tid).is_some_and(NpcKind::is_attackable),
                is_attackable_npc_type(&sde, tid),
                "NpcKind::is_attackable diverged from is_attackable_npc_type for Entity type {tid} ({})",
                ty.name
            );
        }
    }

    assert!(SlotKind::Low.is_module_slot());
    assert!(SlotKind::Med.is_module_slot());
    assert!(SlotKind::High.is_module_slot());
    assert!(!SlotKind::Rig.is_module_slot());
    assert!(!SlotKind::Subsystem.is_module_slot());
    assert!(is_anomic_burner_restricted_ship(group_ids::BATTLESHIP, 10_000_000.0));
    assert!(is_anomic_burner_restricted_ship(25, 50_000_000.0));
    assert!(!is_anomic_burner_restricted_ship(25, 1_000_000.0));
}
