//! Unit tests for `fitting_saved_apply` DNA encoding/decoding, hold capacity/type helpers, and `FitShips` (`handle_fit_ships`).

use super::*;
use eve_db::{InventoryFlag, InventoryItemRecord, SavedFittingRecord, TrainedSkillRecord, WorldRepository};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

#[test]
fn dna_roundtrip_and_hold_capacity_and_type_checks() {
    let dna = fitting_to_dna(587, &[(484, 2), (178, 50), (484, 1), (999, 0)]);
    assert_eq!(dna, "587:484;3:178;50::");

    let saved = SavedFittingRecord {
        fitting_id: 10,
        owner_id: 90_000_001,
        ship_type_id: 587,
        name: "Rifter Fit".into(),
        description: "Test".into(),
        items: vec![
            (484, InventoryFlag::HiSlot0, 1),
            (484, InventoryFlag::HiSlot1, 1),
            (178, InventoryFlag::Cargo, 50),
        ],
    };
    let saved_dna = saved_fitting_to_dna(&saved);
    assert_eq!(saved_dna, "587:484;2:178;50::");

    let (parsed_ship, parsed_items) = dna_to_fitting(&saved_dna).expect("valid DNA");
    assert_eq!(parsed_ship, 587);
    assert_eq!(parsed_items, vec![(484, 2), (178, 50)]);

    assert!(dna_to_fitting("").is_err());
    assert!(dna_to_fitting("not_a_number:484;1::").is_err());

    let sde = shared_sde();
    let mut ship_type: InvType = sde.types.get(&587).expect("seed type").clone();
    ship_type.capacity = 140.0;
    ship_type.default_attributes = HashMap::from([
        (eve_sde::attr_ids::DRONE_CAPACITY, 25.0),
        (2055, 1000.0),
        (1549, 500.0),
        (1556, 5000.0),
        (3020, 1.0),
    ]);
    assert_eq!(get_ship_hold_capacity(5, &ship_type, Some(180.0)), 180.0);
    assert_eq!(get_ship_hold_capacity(5, &ship_type, None), 140.0);
    assert_eq!(get_ship_hold_capacity(87, &ship_type, None), 25.0);
    assert_eq!(get_ship_hold_capacity(158, &ship_type, None), 1000.0);
    assert_eq!(get_ship_hold_capacity(133, &ship_type, None), 500.0);
    assert_eq!(get_ship_hold_capacity(134, &ship_type, None), 5000.0);

    let mut drone_type = ship_type.clone();
    drone_type.category_id = 18;
    assert!(is_item_allowed_in_ship_hold(87, &drone_type, &ship_type));
    assert!(!is_item_allowed_in_ship_hold(87, &ship_type, &ship_type));

    // Frigate escape bay allows frigates (group 25) when ship has attr 3020 > 0
    assert!(is_item_allowed_in_ship_hold(177, &ship_type, &ship_type));
    ship_type.default_attributes.remove(&3020);
    assert!(!is_item_allowed_in_ship_hold(177, &ship_type, &ship_type));
}

#[tokio::test]
async fn handle_fit_ships_applies_saved_fitting_and_reports_missing_items() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_000_001i64;
    let station_id = 60_003_760i64;
    let ship_id = 96_000_100i64;
    let mod_item_id = 96_000_200i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "SavedFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_item_id,
            InventoryItemRecord {
                item_id: mod_item_id,
                type_id: 484, // 125mm Gatling AutoCannon I (high slot)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        for &sk in &[3300u32, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.saved_fittings.insert(
            501,
            SavedFittingRecord {
                fitting_id: 501,
                owner_id: char_id,
                ship_type_id: 587,
                name: "Rifter Fit".into(),
                description: "Saved fit".into(),
                items: vec![
                    (484, InventoryFlag::HiSlot0, 1),
                    (178, InventoryFlag::Cargo, 50), // Nuclear S missing from hangar
                ],
            },
        );
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let res = handle_fit_ships(
        &ctx,
        &mut session,
        &[
            PyRep::List(vec![PyRep::Integer(ship_id)]),
            PyRep::Integer(501),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("FitShips ok");
    assert_eq!(
        res,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(178),
                PyRep::Integer(50),
            ])]),
            PyRep::Integer(ship_id),
        ])
    );

    let fitted_loc = ctx
        .db
        .with_snapshot(|s| s.items.get(&mod_item_id).map(|i| (i.location_id, i.flag)));
    assert_eq!(fitted_loc, Some((ship_id, InventoryFlag::HiSlot0)));
}

#[tokio::test]
async fn handle_fit_ships_complete_and_partial_multifit_tuple_contracts() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_000_002i64;
    let station_id = 60_003_760i64;
    let ship_a = 96_000_110i64;
    let ship_b = 96_000_111i64;
    let single_ship = 96_000_112i64;
    let gun_a = 96_000_210i64;
    let gun_b = 96_000_211i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "MultiFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = single_ship;
        snap.characters.insert(char_id, ch);

        for (sid, singleton) in [(single_ship, true), (ship_a, false), (ship_b, false)] {
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 587, // Rifter
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        // Seed two guns: one consumed by complete single_ship fit, one left for ship_a (leaving ship_b short).
        for gid in [gun_a, gun_b] {
            snap.items.insert(
                gid,
                InventoryItemRecord {
                    item_id: gid,
                    type_id: 484,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        for &sk in &[3300u32, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.saved_fittings.insert(
            502,
            SavedFittingRecord {
                fitting_id: 502,
                owner_id: char_id,
                ship_type_id: 587,
                name: "Single Gun Rifter".into(),
                description: "Single high-slot fit".into(),
                items: vec![(484, InventoryFlag::HiSlot0, 1)],
            },
        );
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(single_ship);

    // 1. Complete fit returns ([], None)
    let clean_res = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(single_ship)]), PyRep::Integer(502)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("clean FitShips ok");
    assert_eq!(clean_res, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));

    // 2. Partial multifit: ship_a succeeds cleanly with remaining gun_b; ship_b fails -> ([(484, 1)], ship_b)
    let partial_res = handle_fit_ships(
        &ctx,
        &mut session,
        &[
            PyRep::List(vec![PyRep::Integer(ship_a), PyRep::Integer(ship_b)]),
            PyRep::Integer(502),
        ],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("partial multifit returns 2-tuple");
    assert_eq!(
        partial_res,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(484),
                PyRep::Integer(1),
            ])]),
            PyRep::Integer(ship_b),
        ])
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.items
                .values()
                .filter(|i| i.location_id == single_ship && i.type_id == 484 && i.flag == InventoryFlag::HiSlot0)
                .count(),
            1
        );
        assert_eq!(
            s.items
                .values()
                .filter(|i| i.location_id == ship_a && i.type_id == 484 && i.flag == InventoryFlag::HiSlot0)
                .count(),
            1
        );
        assert!(!s.items.values().any(|i| i.location_id == ship_b && i.type_id == 484));
    });
}

#[tokio::test]
async fn handle_fit_ships_rejected_whole_stack_transfer_reports_missing_item_and_failed_ship() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_000_003i64;
    let struct_id = 1_000_000_000_901i64;
    let ship_id = 96_000_301i64;
    let gun_item_id = 96_000_302i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832, // Astrahus
                owner_corp_id: 98_000_999,
                solar_system_id: 30_000_142,
                name: "Revoked ACL Astrahus".into(),
                position: [10_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 3;
        ch.name = "AclRevokedFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = None;
        ch.structure_id = Some(struct_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);

        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587, // Rifter
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            gun_item_id,
            InventoryItemRecord {
                item_id: gun_item_id,
                type_id: 484, // 125mm Gatling AutoCannon I (1-unit stack -> whole-stack transfer)
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        for &sk in &[3300u32, 3318, 3392, 3426] {
            snap.skills.entry(char_id).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        snap.saved_fittings.insert(
            503,
            SavedFittingRecord {
                fitting_id: 503,
                owner_id: char_id,
                ship_type_id: 587,
                name: "ACL Rejected Fit".into(),
                description: "Single high-slot fit".into(),
                items: vec![(484, InventoryFlag::HiSlot0, 1)],
            },
        );
        snap.structure_docking_acl_denied
            .entry(struct_id)
            .or_default()
            .insert(char_id);
    });

    let mut session = SessionState::default();
    session.user_id = Some(3);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = None;
    session.structure_id = Some(struct_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(ship_id);

    let res = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(ship_id)]), PyRep::Integer(503)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("rejected whole-stack transfer still returns 2-tuple");
    assert_eq!(
        res,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(484),
                PyRep::Integer(1),
            ])]),
            PyRep::Integer(ship_id),
        ])
    );

    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.items.get(&gun_item_id).map(|i| (i.location_id, i.flag)),
            Some((struct_id, InventoryFlag::Hangar))
        );
        assert!(!s.items.values().any(|i| i.location_id == ship_id && i.type_id == 484));
    });
}

#[tokio::test]
async fn handle_fit_ships_partial_multistack_emits_notifications_and_reports_remaining_shortfall() {
    let ctx = ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_000_004i64;
    let station_id = 60_003_760i64;
    let charon_id = 96_000_401i64;
    let good_rifter_1 = 96_000_402i64;
    let good_rifter_2 = 96_000_403i64;
    let boarded_rifter_id = 96_000_404i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 4;
        ch.name = "PartialMultiStackPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = boarded_rifter_id;
        snap.characters.insert(char_id, ch);
        snap.accounts.insert(
            format!("user_{char_id}"),
            eve_db::AccountRecord {
                user_id: 4,
                username: format!("user_{char_id}"),
                password_token: String::new(),
                role: 0,
                banned_until_unix: None,
                ban_reason: None,
            },
        );

        for &(item_id, type_id, singleton) in &[
            (charon_id, 20_185u32, true),       // Charon (Cargo capacity 465,000 m3)
            (good_rifter_1, 587u32, false),     // Transferable packaged Rifter #1
            (boarded_rifter_id, 587u32, true),  // Currently boarded Rifter (rejected by transfer_inventory_item)
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: 1,
                    singleton,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.saved_fittings.insert(
            504,
            SavedFittingRecord {
                fitting_id: 504,
                owner_id: char_id,
                ship_type_id: 20_185,
                name: "Charon With 2 Rifters".into(),
                description: "Partial multi-stack cargo test".into(),
                items: vec![(587, InventoryFlag::Cargo, 2)],
            },
        );
    });

    let mut session = SessionState::default();
    session.user_id = Some(4);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(boarded_rifter_id);
    ctx.db
        .acquire_online_lock(4, 4, Some(char_id), true, ctx.now_unix())
        .expect("register online session for OnItemChange/OnMultipleItemChange delivery");
    let _ = ctx.drain_notifications_for_char(char_id);

    // 1. handle_fit_ships fits 1 transferable Rifter and skips the boarded Rifter:
    //    returns ([(587, 1)], charon_id) AND emits OnMultipleItemChange for the moved stack.
    let res = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(charon_id)]), PyRep::Integer(504)],
        &HashMap::new(),
    )
    .await
    .expect("handled")
    .expect("partial multi-stack FitShips ok");
    assert_eq!(
        res,
        PyRep::Tuple(vec![
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(587),
                PyRep::Integer(1),
            ])]),
            PyRep::Integer(charon_id),
        ])
    );

    let notifs = ctx.drain_notifications_for_char(char_id);
    let multi = notifs
        .iter()
        .find(|n| n.event == "OnMultipleItemChange")
        .expect("OnMultipleItemChange must be emitted when partial multi-stack moves >= 1 item");
    let PyRep::List(ref moved_rows) = multi.args[0] else {
        panic!("expected OnMultipleItemChange items list");
    };
    assert_eq!(moved_rows.len(), 1);
    assert_eq!(
        moved_rows[0].dict_get("itemID").and_then(|v| v.as_i64()),
        Some(good_rifter_1)
    );
    assert_eq!(
        moved_rows[0].dict_get("locationID").and_then(|v| v.as_i64()),
        Some(charon_id)
    );
    assert_eq!(
        moved_rows[0].dict_get("flagID").and_then(|v| v.as_i64()),
        Some(InventoryFlag::Cargo as i64)
    );

    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.items.get(&good_rifter_1).map(|i| (i.location_id, i.flag)),
            Some((charon_id, InventoryFlag::Cargo))
        );
        assert_eq!(
            s.items.get(&boarded_rifter_id).map(|i| (i.location_id, i.flag)),
            Some((station_id, InventoryFlag::Hangar))
        );
    });

    // 2. Direct validate_and_apply_fitting_with_failed_ship (emit_single_item_change = true)
    //    verifies exact (fitted_count == 1, moved_items.len() == 1, missing[587] == 1, failed_ship == Some(charon_id))
    //    and OnItemChange emission on partial multi-stack consumption.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            good_rifter_2,
            InventoryItemRecord {
                item_id: good_rifter_2,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let (fitted_count, missing, moved_items, failed_ship_id) =
        validate_and_apply_fitting_with_failed_ship(
            &ctx,
            char_id,
            station_id,
            &[charon_id],
            Some(20_185),
            &[(587, InventoryFlag::Cargo, 2)],
            true,
        )
        .expect("direct validate_and_apply_fitting_with_failed_ship ok");
    assert_eq!(fitted_count, 1);
    assert_eq!(missing.get(&587).copied(), Some(1));
    assert_eq!(moved_items.len(), 1);
    assert_eq!(moved_items[0].item_id, good_rifter_2);
    assert_eq!(failed_ship_id, Some(charon_id));

    let single_notifs = ctx.drain_notifications_for_char(char_id);
    let item_notif = single_notifs
        .iter()
        .find(|n| n.event == "OnItemChange")
        .expect("OnItemChange must be emitted when emit_single_item_change=true");
    assert_eq!(
        item_notif.args[0].dict_get("itemID").and_then(|v| v.as_i64()),
        Some(good_rifter_2)
    );
}

fn clone_sde_type(
    base: &InvType,
    type_id: u32,
    group_id: u32,
    category_id: u32,
    volume: f64,
    capacity: f64,
    attrs: &[(u16, f64)],
    effects: &[u16],
) -> InvType {
    let mut t = base.clone();
    t.type_id = type_id;
    t.name = format!("TestType-{type_id}");
    t.group_id = group_id;
    t.category_id = category_id;
    t.volume = volume;
    t.capacity = capacity;
    t.default_attributes = attrs.iter().copied().collect();
    t.effect_ids = effects.to_vec();
    t
}

#[allow(dead_code)]
struct V24MultiFitTestEnv {
    ctx: ServerContext,
    session: SessionState,
    char_id: i64,
    station_id: i64,
    active_ship_id: i64,
    ship_tid: u32,
    alt_ship_tid: u32,
    gun_tid: u32,
    rig_tid: u32,
    ammo_tid: u32,
    drone_tid: u32,
    alsc_tid: u32,
    cargo_cont_tid: u32,
}

fn build_v24_multifit_test_ctx() -> V24MultiFitTestEnv {
    let mut sde = (*shared_sde()).clone();
    let base_ship = sde.types.get(&587).expect("seed Rifter 587").clone();
    let ship_tid = 992_100_u32;
    let alt_ship_tid = 992_101_u32;
    let gun_tid = 992_110_u32;
    let rig_tid = 992_111_u32;
    let ammo_tid = 992_112_u32;
    let drone_tid = 992_113_u32;
    let alsc_tid = 992_120_u32;
    let cargo_cont_tid = 992_121_u32;

    let ship_attrs = [
        (eve_sde::attr_ids::LOW_SLOTS, 3.0),
        (eve_sde::attr_ids::MED_SLOTS, 3.0),
        (eve_sde::attr_ids::HI_SLOTS, 3.0),
        (eve_sde::attr_ids::RIG_SLOTS, 3.0),
        (eve_sde::attr_ids::TURRET_SLOTS_LEFT, 2.0),
        (eve_sde::attr_ids::DRONE_CAPACITY, 25.0),
        (eve_sde::attr_ids::RIG_SIZE, 1.0),
        (eve_sde::attr_ids::UPGRADE_CAPACITY, 400.0),
        (eve_sde::attr_ids::CPU_OUTPUT, 200.0),
        (eve_sde::attr_ids::POWER_OUTPUT, 100.0),
    ];
    sde.types.insert(
        ship_tid,
        clone_sde_type(&base_ship, ship_tid, 25, 6, 20_000.0, 200.0, &ship_attrs, &[]),
    );
    sde.types.insert(
        alt_ship_tid,
        clone_sde_type(&base_ship, alt_ship_tid, 25, 6, 20_000.0, 200.0, &ship_attrs, &[]),
    );
    sde.types.insert(
        gun_tid,
        clone_sde_type(
            &base_ship,
            gun_tid,
            55,
            7,
            5.0,
            0.0,
            &[(eve_sde::attr_ids::CPU, 5.0), (eve_sde::attr_ids::POWER, 5.0)],
            &[12, 42],
        ),
    );
    sde.types.insert(
        rig_tid,
        clone_sde_type(
            &base_ship,
            rig_tid,
            773,
            7,
            5.0,
            0.0,
            &[
                (eve_sde::attr_ids::RIG_SIZE, 1.0),
                (eve_sde::attr_ids::UPGRADE_COST, 50.0),
            ],
            &[2663],
        ),
    );
    sde.types.insert(
        ammo_tid,
        clone_sde_type(&base_ship, ammo_tid, 83, 8, 0.01, 0.0, &[], &[]),
    );
    sde.types.insert(
        drone_tid,
        clone_sde_type(&base_ship, drone_tid, 100, 18, 5.0, 0.0, &[], &[]),
    );
    sde.types.insert(
        alsc_tid,
        clone_sde_type(&base_ship, alsc_tid, 448, 2, 100.0, 1_000.0, &[], &[]),
    );
    sde.types.insert(
        cargo_cont_tid,
        clone_sde_type(&base_ship, cargo_cont_tid, 12, 2, 100.0, 1_000.0, &[], &[]),
    );
    sde.types
        .entry(27)
        .or_insert_with(|| clone_sde_type(&base_ship, 27, 16, 2, 1.0, 1.0, &[], &[]));

    let ctx = ServerContext::with_sde_and_repository(
        Arc::new(sde),
        Arc::new(WorldRepository::with_demo_seed()),
    );
    let char_id = 96_200_001_i64;
    let station_id = 60_003_760_i64;
    let active_ship_id = 96_200_100_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("seed char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.name = "V24MultiFitPilot".into();
        ch.corporation_id = 1_000_009;
        ch.station_id = Some(station_id);
        ch.solar_system_id = 30_000_142;
        ch.active_ship_id = active_ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            active_ship_id,
            InventoryItemRecord {
                item_id: active_ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.station_id = Some(station_id);
    session.ship_id = Some(active_ship_id);

    V24MultiFitTestEnv {
        ctx,
        session,
        char_id,
        station_id,
        active_ship_id,
        ship_tid,
        alt_ship_tid,
        gun_tid,
        rig_tid,
        ammo_tid,
        drone_tid,
        alsc_tid,
        cargo_cont_tid,
    }
}

#[tokio::test]
async fn handle_fit_ships_v24_dofitmanyships_kwargs_multifit_stack_and_rename() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        active_ship_id,
        ship_tid,
        gun_tid,
        rig_tid,
        ammo_tid,
        drone_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let pkg_stack_id = 96_200_200_i64;
    let guns_id = 96_200_201_i64;
    let rigs_id = 96_200_202_i64;
    let ammo_id = 96_200_203_i64;
    let drones_id = 96_200_204_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (item_id, type_id, quantity) in [
            (pkg_stack_id, ship_tid, 3),
            (guns_id, gun_tid, 2),
            (rigs_id, rig_tid, 2),
            (ammo_id, ammo_tid, 50),
            (drones_id, drone_tid, 4),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let fit_info = PyRep::Object {
        type_name: "utillib.KeyVal".into(),
        args: Box::new(PyRep::Dict(vec![
            (
                PyRep::String("modulesByFlag".into()),
                PyRep::Dict(vec![
                    (PyRep::Integer(27), PyRep::Integer(gun_tid as i64)),
                    (PyRep::Integer(92), PyRep::Integer(rig_tid as i64)),
                ]),
            ),
            (
                PyRep::String("chargesByType".into()),
                PyRep::Dict(vec![(PyRep::Integer(ammo_tid as i64), PyRep::Integer(10))]),
            ),
            (
                PyRep::String("dronesByType".into()),
                PyRep::Dict(vec![(PyRep::Integer(drone_tid as i64), PyRep::Integer(2))]),
            ),
            (PyRep::String("fightersByTypeID".into()), PyRep::Dict(vec![])),
            (PyRep::String("iceByType".into()), PyRep::Dict(vec![])),
            (PyRep::String("implantsByTypeID".into()), PyRep::Dict(vec![])),
        ])),
    };

    let mut kwargs = HashMap::new();
    kwargs.insert("shipTypeID".into(), PyRep::Integer(ship_tid as i64));
    kwargs.insert("fitInfo".into(), fit_info);
    kwargs.insert("itemLocationID".into(), PyRep::Integer(station_id));
    kwargs.insert(
        "cargoItemsByType".into(),
        PyRep::Dict(vec![(PyRep::Integer(ammo_tid as i64), PyRep::Integer(5))]),
    );
    kwargs.insert("fitRigs".into(), PyRep::Bool(true));
    kwargs.insert("name".into(), PyRep::String("  Fleet Rifter  ".into()));
    kwargs.insert("numToFit".into(), PyRep::Integer(2));

    let res = handle_fit_ships(&ctx, &mut session, &[], &kwargs)
        .await
        .expect("handled")
        .expect("V24 DoFitManyShips kwargs must succeed");
    assert_eq!(res, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));

    ctx.db.with_snapshot(|snap| {
        // Active ship was never touched or renamed by shipTypeID auto-selection.
        assert!(!snap
            .items
            .values()
            .any(|i| i.location_id == active_ship_id));
        assert_eq!(snap.item_custom_names.get(&active_ship_id), None);

        // Packaged stack of 3 dropped to 1 packaged hull remaining.
        let rem_stack = snap.items.get(&pkg_stack_id).expect("remaining packaged stack");
        assert!(!rem_stack.singleton);
        assert_eq!(rem_stack.quantity, 1);

        // Exactly 2 new assembled singleton hulls were split, fitted, and renamed.
        let fitted_hulls: Vec<i64> = snap
            .items
            .values()
            .filter(|i| {
                i.item_id != active_ship_id
                    && i.item_id != pkg_stack_id
                    && i.owner_id == char_id
                    && i.location_id == station_id
                    && i.type_id == ship_tid
                    && i.singleton
            })
            .map(|i| i.item_id)
            .collect();
        assert_eq!(fitted_hulls.len(), 2);

        for sid in &fitted_hulls {
            assert_eq!(
                snap.item_custom_names.get(sid).map(String::as_str),
                Some("Fleet Rifter")
            );
            assert_eq!(
                ctx.esi_state.get_custom_item_name(*sid).as_deref(),
                Some("Fleet Rifter")
            );
            assert!(snap.items.values().any(|i| {
                i.location_id == *sid
                    && i.flag == InventoryFlag::HiSlot0
                    && i.type_id == gun_tid
                    && i.singleton
            }));
            assert!(snap.items.values().any(|i| {
                i.location_id == *sid
                    && i.flag == InventoryFlag::RigSlot0
                    && i.type_id == rig_tid
                    && i.singleton
            }));
            assert_eq!(
                snap.items
                    .values()
                    .find(|i| i.location_id == *sid && i.flag == InventoryFlag::DroneBay)
                    .map(|i| (i.type_id, i.quantity)),
                Some((drone_tid, 2))
            );
            let cargo_ammo: i32 = snap
                .items
                .values()
                .filter(|i| {
                    i.location_id == *sid
                        && i.flag == InventoryFlag::Cargo
                        && i.type_id == ammo_tid
                })
                .map(|i| i.quantity)
                .sum();
            assert_eq!(cargo_ammo, 15);
        }

        // Remaining hangar ammo reduced 50 -> 20; drones, guns, and rigs moved off the hangar floor.
        assert_eq!(snap.items.get(&ammo_id).map(|i| i.quantity), Some(20));
        assert!(!snap.items.values().any(|i| {
            i.location_id == station_id
                && (i.type_id == gun_tid || i.type_id == rig_tid || i.type_id == drone_tid)
        }));
        assert!(snap.items.get(&drones_id).is_some_and(|i| {
            fitted_hulls.contains(&i.location_id)
                && i.flag == InventoryFlag::DroneBay
                && i.quantity == 2
        }));
        assert!(snap.items.get(&guns_id).is_some_and(|i| {
            fitted_hulls.contains(&i.location_id)
                && i.flag == InventoryFlag::HiSlot0
                && i.singleton
        }));
        assert!(snap.items.get(&rigs_id).is_some_and(|i| {
            fitted_hulls.contains(&i.location_id)
                && i.flag == InventoryFlag::RigSlot0
                && i.singleton
        }));
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_fit_rigs_false_cargo_pairs_and_partial_rename() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        active_ship_id,
        ship_tid,
        gun_tid,
        rig_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let pkg_two_id = 96_200_300_i64;
    let guns_id = 96_200_301_i64;
    let one_rig_id = 96_200_302_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (item_id, type_id, quantity) in [
            (pkg_two_id, ship_tid, 2),
            (guns_id, gun_tid, 2),
            (one_rig_id, rig_tid, 1),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let fit_info = PyRep::KeyVal(
        [
            (
                "modulesByFlag".into(),
                PyRep::Dict(vec![
                    (PyRep::Integer(27), PyRep::Integer(gun_tid as i64)),
                    (PyRep::Integer(92), PyRep::Integer(rig_tid as i64)),
                ]),
            ),
            ("chargesByType".into(), PyRep::Dict(vec![])),
            ("dronesByType".into(), PyRep::Dict(vec![])),
        ]
        .into_iter()
        .collect(),
    );

    let mut kwargs = HashMap::new();
    kwargs.insert("shipTypeID".into(), PyRep::Integer(ship_tid as i64));
    kwargs.insert("fitInfo".into(), fit_info);
    kwargs.insert("itemLocationID".into(), PyRep::Integer(station_id));
    kwargs.insert("fitRigs".into(), PyRep::Bool(false));
    // Test V24 cargoItemsByType list of (typeID, qty) pairs with rig routed to Cargo.
    kwargs.insert(
        "cargoItemsByType".into(),
        PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(rig_tid as i64),
            PyRep::Integer(1),
        ])]),
    );
    kwargs.insert("name".into(), PyRep::String("NoRig Rifter".into()));
    kwargs.insert("numToFit".into(), PyRep::Integer(2));

    let res = handle_fit_ships(&ctx, &mut session, &[], &kwargs)
        .await
        .expect("handled")
        .expect("partial multifit returns missing rig and failedShipID");

    let failed_ship_id = match &res {
        PyRep::Tuple(parts) if parts.len() == 2 => {
            assert_eq!(
                parts[0],
                PyRep::List(vec![PyRep::Tuple(vec![
                    PyRep::Integer(rig_tid as i64),
                    PyRep::Integer(1),
                ])])
            );
            parts[1].as_i64().expect("second ship fails missing rig")
        }
        other => panic!("expected 2-tuple reply, got {other:?}"),
    };

    ctx.db.with_snapshot(|snap| {
        let fitted_hulls: Vec<i64> = snap
            .items
            .values()
            .filter(|i| {
                i.item_id != active_ship_id
                    && i.owner_id == char_id
                    && i.location_id == station_id
                    && i.type_id == ship_tid
                    && i.singleton
            })
            .map(|i| i.item_id)
            .collect();
        assert_eq!(fitted_hulls.len(), 2);
        assert!(fitted_hulls.contains(&pkg_two_id));

        let good_ship_id = fitted_hulls
            .into_iter()
            .find(|&id| id != failed_ship_id)
            .expect("one good ship");

        // Neither ship fitted a rig into RigSlot0 because fitRigs = false.
        assert!(!snap
            .items
            .values()
            .any(|i| i.flag == InventoryFlag::RigSlot0));

        // Good ship received gun in HiSlot0 + rig in Cargo and was renamed.
        assert_eq!(
            snap.items.get(&one_rig_id).map(|i| (i.location_id, i.flag)),
            Some((good_ship_id, InventoryFlag::Cargo))
        );
        assert_eq!(
            snap.item_custom_names.get(&good_ship_id).map(String::as_str),
            Some("NoRig Rifter")
        );
        assert_eq!(
            ctx.esi_state.get_custom_item_name(good_ship_id).as_deref(),
            Some("NoRig Rifter")
        );

        // Failed ship received gun but skipped rename so client can tag it Bad Fit.
        assert!(snap.items.values().any(|i| {
            i.location_id == failed_ship_id && i.flag == InventoryFlag::HiSlot0 && i.type_id == gun_tid
        }));
        assert_eq!(snap.item_custom_names.get(&failed_ship_id), None);
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_item_container_personal_alsc_and_corp_acl() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        active_ship_id,
        ship_tid,
        gun_tid,
        ammo_tid,
        alsc_tid,
        cargo_cont_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let ship_a = 96_200_401_i64;
    let ship_b = 96_200_402_i64;
    let personal_alsc = 96_200_410_i64;
    let foreign_cont = 96_200_411_i64;
    let wrong_st_cont = 96_200_412_i64;
    let pkg_cont = 96_200_413_i64;
    let alsc_gun = 96_200_420_i64;
    let alsc_ammo = 96_200_421_i64;
    let hangar_gun = 96_200_422_i64;

    let corp_id = 98_200_001_i64;
    let office_id = 96_200_430_i64;
    let corp_cont = 96_200_431_i64;
    let corp_gun = 96_200_432_i64;

    let now_unix = ctx.now_unix_secs();
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_a,
            InventoryItemRecord {
                item_id: ship_a,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship_b,
            InventoryItemRecord {
                item_id: ship_b,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            personal_alsc,
            InventoryItemRecord {
                item_id: personal_alsc,
                type_id: alsc_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        crate::services::inventory_fitting::fitting_containers_ships_ops::set_container_password_snap(
            snap,
            personal_alsc,
            1,
            "lockpw",
            now_unix,
        )
        .expect("set password");

        snap.items.insert(
            alsc_gun,
            InventoryItemRecord {
                item_id: alsc_gun,
                type_id: gun_tid,
                owner_id: char_id,
                location_id: personal_alsc,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            alsc_ammo,
            InventoryItemRecord {
                item_id: alsc_ammo,
                type_id: ammo_tid,
                owner_id: char_id,
                location_id: personal_alsc,
                flag: InventoryFlag::Unlocked,
                quantity: 20,
                singleton: false,
                ..Default::default()
            },
        );
        // Hangar gun must remain untouched when itemContainerID is specified.
        snap.items.insert(
            hangar_gun,
            InventoryItemRecord {
                item_id: hangar_gun,
                type_id: gun_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            foreign_cont,
            InventoryItemRecord {
                item_id: foreign_cont,
                type_id: cargo_cont_tid,
                owner_id: 96_999_888,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            wrong_st_cont,
            InventoryItemRecord {
                item_id: wrong_st_cont,
                type_id: cargo_cont_tid,
                owner_id: char_id,
                location_id: station_id + 1,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            pkg_cont,
            InventoryItemRecord {
                item_id: pkg_cont,
                type_id: cargo_cont_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );

        let mut corp = eve_db::CorporationRecord::new(corp_id, "Fit Corp", "FITC", 96_999_001);
        corp.hq_station_id = Some(station_id);
        corp.members = std::collections::HashSet::from([char_id]);
        corp.member_roles = HashMap::from([(char_id, 0)]);
        snap.corporations.insert(corp_id, corp);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        snap.items.insert(
            office_id,
            InventoryItemRecord {
                item_id: office_id,
                type_id: 27,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            corp_cont,
            InventoryItemRecord {
                item_id: corp_cont,
                type_id: alsc_tid,
                owner_id: corp_id,
                location_id: office_id,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            corp_gun,
            InventoryItemRecord {
                item_id: corp_gun,
                type_id: gun_tid,
                owner_id: corp_id,
                location_id: corp_cont,
                flag: InventoryFlag::None,
                quantity: 2,
                singleton: false,
                ..Default::default()
            },
        );
    });
    session.corporation_id = Some(corp_id);

    let fit_info = PyRep::KeyVal(
        [(
            "modulesByFlag".into(),
            PyRep::Dict(vec![(PyRep::Integer(27), PyRep::Integer(gun_tid as i64))]),
        )]
        .into_iter()
        .collect(),
    );

    let mut base_kw = HashMap::new();
    base_kw.insert("shipTypeID".into(), PyRep::Integer(ship_tid as i64));
    base_kw.insert("fitInfo".into(), fit_info.clone());
    base_kw.insert("itemLocationID".into(), PyRep::Integer(station_id));
    base_kw.insert(
        "cargoItemsByType".into(),
        PyRep::Dict(vec![(PyRep::Integer(ammo_tid as i64), PyRep::Integer(5))]),
    );

    // 1. Locked personal ALSC rejected cleanly (ship_a untouched).
    let mut kw_locked = base_kw.clone();
    kw_locked.insert("itemContainerID".into(), PyRep::Integer(personal_alsc));
    let err_pw = handle_fit_ships(&ctx, &mut session, &[], &kw_locked)
        .await
        .expect("handled")
        .expect_err("password-locked container must fail");
    assert_eq!(err_pw.code, "ALSCPasswordNeededToOpen");

    // 2. Foreign, wrong-station, and packaged containers rejected cleanly.
    for (bad_id, expected_code) in [
        (foreign_cont, "CantDoThatWithSomeoneElsesStuff"),
        (wrong_st_cont, "InvalidItemLocation"),
        (pkg_cont, "NotAContainer"),
    ] {
        let mut kw_bad = base_kw.clone();
        kw_bad.insert("itemContainerID".into(), PyRep::Integer(bad_id));
        let err = handle_fit_ships(&ctx, &mut session, &[], &kw_bad)
            .await
            .expect("handled")
            .expect_err("invalid container rejected");
        assert_eq!(err.code, expected_code);
    }

    // Ship A is still packaged because every failed container check rolled back / aborted before mutating.
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items[&ship_a].singleton);
        assert!(!snap.items[&ship_b].singleton);
        assert!(!snap.items.values().any(|i| i.location_id == active_ship_id));
    });

    // 3. Unlock personal ALSC -> pulls gun & splits ammo from ALSC, logs ALSCActionTake, ignores Hangar gun.
    ctx.db.with_mut_snapshot(|snap| {
        crate::services::inventory_fitting::fitting_containers_ships_ops::set_container_unlocked_snap(
            snap,
            personal_alsc,
            char_id,
            true,
            now_unix,
        )
        .expect("unlock personal ALSC");
    });
    let mut kw_unlocked = base_kw.clone();
    kw_unlocked.insert("itemContainerID".into(), PyRep::Integer(personal_alsc));
    kw_unlocked.insert("numToFit".into(), PyRep::Integer(1));
    let ok_alsc = handle_fit_ships(&ctx, &mut session, &[], &kw_unlocked)
        .await
        .expect("handled")
        .expect("unlocked ALSC FitShips succeeds");
    assert_eq!(ok_alsc, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.items.get(&alsc_gun).map(|i| (i.location_id, i.flag)),
            Some((ship_a, InventoryFlag::HiSlot0))
        );
        assert_eq!(snap.items.get(&alsc_ammo).map(|i| i.quantity), Some(15));
        assert_eq!(
            snap.items.get(&hangar_gun).map(|i| (i.location_id, i.flag)),
            Some((station_id, InventoryFlag::Hangar))
        );
        let logs =
            crate::services::inventory_fitting::fitting_containers_ships_ops::container_alsc_logs_snap(snap, personal_alsc);
        assert!(logs.iter().any(|l| l.action == "ALSCActionTake" && l.actor_id == char_id));
    });

    // 4. Corp container inside office denied without roles or with only ROLE_CONTAINER_CAN_TAKE,
    //    allowed when BOTH ROLE_HANGAR_CAN_TAKE[0] and ROLE_CONTAINER_CAN_TAKE[0] are held.
    let mut kw_corp = HashMap::new();
    kw_corp.insert("shipTypeID".into(), PyRep::Integer(ship_tid as i64));
    kw_corp.insert("fitInfo".into(), fit_info);
    kw_corp.insert("itemLocationID".into(), PyRep::Integer(station_id));
    kw_corp.insert("itemContainerID".into(), PyRep::Integer(corp_cont));
    kw_corp.insert("numToFit".into(), PyRep::Integer(1));

    let corp_denied = handle_fit_ships(&ctx, &mut session, &[], &kw_corp)
        .await
        .expect("handled")
        .expect_err("corp container without roles denied");
    assert_eq!(corp_denied.code, "CorpRoleDenied");

    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&corp_id)
            .expect("corp")
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[0]);
    });
    let corp_container_only_denied = handle_fit_ships(&ctx, &mut session, &[], &kw_corp)
        .await
        .expect("handled")
        .expect_err("corp container with ROLE_CONTAINER_CAN_TAKE only (no hangar take) must be denied");
    assert_eq!(corp_container_only_denied.code, "CorpRoleDenied");
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items[&ship_b].singleton);
        assert_eq!(snap.items[&corp_gun].quantity, 2);
    });

    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).expect("corp").member_roles.insert(
            char_id,
            eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[0]
                | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[0],
        );
    });
    let corp_ok = handle_fit_ships(&ctx, &mut session, &[], &kw_corp)
        .await
        .expect("handled")
        .expect("corp container with hangar+container take roles succeeds");
    assert_eq!(corp_ok, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&ship_b].singleton);
        assert_eq!(snap.items[&corp_gun].quantity, 1);
        let fitted_corp_gun = snap
            .items
            .values()
            .find(|i| i.location_id == ship_b && i.flag == InventoryFlag::HiSlot0)
            .expect("corp gun fitted onto ship_b");
        assert_eq!(fitted_corp_gun.owner_id, char_id);
        assert!(snap
            .corp_container_logs
            .get(&corp_id)
            .is_some_and(|entries| entries.iter().any(|l| l.container_id == corp_cont)));
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_kwargs_negative_bounds_mismatch_and_atomic_rollback() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        active_ship_id,
        ship_tid,
        alt_ship_tid,
        gun_tid,
        rig_tid,
        ammo_tid,
        ..
    } = build_v24_multifit_test_ctx();

    // 1. Auto-select with shipTypeID having zero eligible ships (only active_ship_id exists) -> ShipNotFound.
    let mut kw_none = HashMap::new();
    kw_none.insert("shipTypeID".into(), PyRep::Integer(ship_tid as i64));
    kw_none.insert("numToFit".into(), PyRep::Integer(1));
    let err_none = handle_fit_ships(&ctx, &mut session, &[], &kw_none)
        .await
        .expect("handled")
        .expect_err("must not auto-select pilot active ship");
    assert_eq!(err_none.code, "ShipNotFound");

    let pkg_stack_id = 96_200_500_i64;
    let alt_hull_id = 96_200_501_i64;
    let hang_guns_id = 96_200_502_i64;
    let courier_hull_id = 96_200_503_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            pkg_stack_id,
            InventoryItemRecord {
                item_id: pkg_stack_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 3,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            alt_hull_id,
            InventoryItemRecord {
                item_id: alt_hull_id,
                type_id: alt_ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            hang_guns_id,
            InventoryItemRecord {
                item_id: hang_guns_id,
                type_id: gun_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 2,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            courier_hull_id,
            InventoryItemRecord {
                item_id: courier_hull_id,
                type_id: alt_ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.item_custom_names
            .insert(courier_hull_id, "courier_cargo:999".into());
        snap.saved_fittings.insert(
            96_200_550,
            SavedFittingRecord {
                fitting_id: 96_200_550,
                owner_id: char_id,
                ship_type_id: ship_tid,
                name: "Saved Rifter".into(),
                description: String::new(),
                items: vec![(gun_tid, InventoryFlag::HiSlot0, 1)],
            },
        );
    });

    // 2. Negative kwargs checks (itemLocationID, shipTypeID, numToFit bounds, name, invalid fitInfo/cargo).
    let bad_loc_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("itemLocationID".into(), PyRep::Integer(station_id + 1)),
        ]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(bad_loc_err.code, "InvalidItemLocation");

    for bad_ship_type in [PyRep::Integer(ammo_tid as i64), PyRep::Integer(999_999_999)] {
        let err = handle_fit_ships(
            &ctx,
            &mut session,
            &[],
            &HashMap::from([("shipTypeID".into(), bad_ship_type)]),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "InvalidFittingTarget");
    }

    for bad_num in [PyRep::Integer(0), PyRep::Integer(-1), PyRep::Integer(31)] {
        let err = handle_fit_ships(
            &ctx,
            &mut session,
            &[],
            &HashMap::from([
                ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
                ("numToFit".into(), bad_num),
            ]),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "InvalidQuantity");
    }

    // shipTypeID disagrees with explicit shipID & saved fitting ship_type_id -> ShipTypeMismatch.
    let mismatch_ship = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(alt_hull_id)])],
        &HashMap::from([("shipTypeID".into(), PyRep::Integer(ship_tid as i64))]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(mismatch_ship.message, "ShipTypeMismatch");

    let mismatch_fit = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::Integer(96_200_550)],
        &HashMap::from([("shipTypeID".into(), PyRep::Integer(alt_ship_tid as i64))]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(mismatch_fit.message, "ShipTypeMismatch");

    // Invalid names & courier_cargo rename rejection -> zero mutations / full rollback.
    for (bad_name, expected_code) in [
        (PyRep::String("courier_cargo:spoof".into()), "CustomNameNotAllowed"),
        (PyRep::String("   ".into()), "InvalidLabel"),
        (PyRep::String("x".repeat(33)), "InvalidLabel"),
        (PyRep::Integer(42), "InvalidArgument"),
    ] {
        let err = handle_fit_ships(
            &ctx,
            &mut session,
            &[],
            &HashMap::from([
                ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
                ("numToFit".into(), PyRep::Integer(2)),
                ("name".into(), bad_name),
            ]),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, expected_code);
    }

    // Attempting to rename an already courier_cargo-tagged explicit ship rolls back atomically.
    let courier_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(courier_hull_id)])],
        &HashMap::from([
            ("name".into(), PyRep::String("Renamed".into())),
            (
                "fitData".into(),
                PyRep::List(vec![PyRep::Tuple(vec![
                    PyRep::Integer(gun_tid as i64),
                    PyRep::Integer(27),
                    PyRep::Integer(1),
                ])]),
            ),
        ]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(courier_err.code, "CustomNameNotAllowed");

    // Invalid fitInfo scalar & over-slot capacity check rollback before mutating pkg_stack_id.
    let bad_fit_info_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("fitInfo".into(), PyRep::Integer(1)),
        ]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(bad_fit_info_err.code, "InvalidArgument");

    let too_many_rigs_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("numToFit".into(), PyRep::Integer(2)),
            (
                "fitInfo".into(),
                PyRep::List(vec![PyRep::Tuple(vec![
                    PyRep::Integer(rig_tid as i64),
                    PyRep::Integer(99), // invalid rig slot index -> rolls back before stack split
                    PyRep::Integer(1),
                ])]),
            ),
        ]),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(too_many_rigs_err.code, "InvalidFittingFlag");

    ctx.db.with_snapshot(|snap| {
        // Verify full rollback: pkg_stack_id untouched at 3, guns untouched at 2, courier_hull empty & unrenamed.
        assert_eq!(
            snap.items.get(&pkg_stack_id).map(|i| (i.quantity, i.singleton)),
            Some((3, false))
        );
        assert_eq!(snap.items.get(&hang_guns_id).map(|i| i.quantity), Some(2));
        assert!(!snap.items.values().any(|i| i.location_id == courier_hull_id));
        assert_eq!(
            snap.item_custom_names.get(&courier_hull_id).map(String::as_str),
            Some("courier_cargo:999")
        );
        assert!(!snap.items.values().any(|i| i.location_id == active_ship_id));
    });

    // 3. fitInfo as item pairs [(typeID, qty)] + numToFit truncation on explicit ship list works cleanly.
    let pair_ok = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![
            PyRep::Integer(alt_hull_id),
            PyRep::Integer(courier_hull_id),
        ])],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(alt_ship_tid as i64)),
            ("numToFit".into(), PyRep::Integer(1)),
            (
                "fitInfo".into(),
                PyRep::List(vec![PyRep::Tuple(vec![
                    PyRep::Integer(gun_tid as i64),
                    PyRep::Integer(1),
                ])]),
            ),
        ]),
    )
    .await
    .expect("handled")
    .expect("fitInfo pairs + numToFit explicit truncation succeeds");
    assert_eq!(pair_ok, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&alt_hull_id].singleton);
        assert!(snap.items.values().any(|i| {
            i.location_id == alt_hull_id && i.flag == InventoryFlag::HiSlot0 && i.type_id == gun_tid
        }));
        assert!(!snap.items.values().any(|i| i.location_id == courier_hull_id));
        assert_eq!(snap.items[&hang_guns_id].quantity, 1);
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_alsc_password_per_action_and_invbroker_add_cargo_flag() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        ship_tid,
        gun_tid,
        ammo_tid,
        alsc_tid,
        cargo_cont_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let now_unix = ctx.now_unix();
    let per_act_alsc = 96_201_100_i64;
    let alsc_gun = 96_201_101_i64;
    let cargo_cont = 96_201_102_i64;
    let hangar_gun = 96_201_103_i64;
    let hangar_ammo = 96_201_104_i64;
    let pkg_hull = 96_201_105_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (item_id, type_id, loc, flag, qty, singleton) in [
            (pkg_hull, ship_tid, station_id, InventoryFlag::Hangar, 1, false),
            (per_act_alsc, alsc_tid, station_id, InventoryFlag::Hangar, 1, true),
            (alsc_gun, gun_tid, per_act_alsc, InventoryFlag::Cargo, 1, false),
            (cargo_cont, cargo_cont_tid, station_id, InventoryFlag::Hangar, 1, true),
            (hangar_gun, gun_tid, station_id, InventoryFlag::Hangar, 1, false),
            (hangar_ammo, ammo_tid, station_id, InventoryFlag::Hangar, 10, false),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: char_id,
                    location_id: loc,
                    flag,
                    quantity: qty,
                    singleton,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        crate::services::inventory_fitting::fitting_containers_ships_ops::set_container_password_snap(
            snap,
            per_act_alsc,
            1,
            "peract-pw",
            now_unix,
        )
        .expect("set password");
        crate::services::inventory_fitting::fitting_containers_ships_ops::set_container_config_snap(
            snap,
            per_act_alsc,
            &crate::services::inventory_fitting::fitting_containers_ships::ContainerConfig {
                lock_by_default: false,
                password_per_action: true,
                config_bitmask: 0,
            },
            now_unix,
        )
        .expect("set password_per_action");
        // Previously unlocked container must still reject without password when password_per_action == true.
        crate::services::inventory_fitting::fitting_containers_ships_ops::set_container_unlocked_snap(
            snap,
            per_act_alsc,
            char_id,
            true,
            now_unix,
        )
        .expect("pre-unlock ALSC");
    });

    let fit_info = PyRep::KeyVal(
        [(
            "modulesByFlag".into(),
            PyRep::Dict(vec![(PyRep::Integer(27), PyRep::Integer(gun_tid as i64))]),
        )]
        .into_iter()
        .collect(),
    );

    // BF-1611-01: password_per_action=true rejects cached unlock with ALSCPasswordNeededToOpen.
    let err_pw = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(per_act_alsc)),
            ("numToFit".into(), PyRep::Integer(1)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("password_per_action ALSC must reject FitShips even when pre-unlocked");
    assert_eq!(err_pw.code, "ALSCPasswordNeededToOpen");
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items[&pkg_hull].singleton);
        assert_eq!(snap.items[&alsc_gun].location_id, per_act_alsc);
    });

    // BF-1611-02: Deposit gun & ammo via invbroker.Add (default InventoryFlag::Cargo = 5).
    for moving_id in [hangar_gun, hangar_ammo] {
        crate::services::inventory_fitting::handle_invbroker_add(
            &ctx,
            &mut session,
            None,
            &[PyRep::Integer(moving_id), PyRep::Integer(cargo_cont)],
            &HashMap::new(),
        )
        .await
        .expect("invbroker.Add handled")
        .expect("invbroker.Add into container succeeds");
    }
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.items[&hangar_gun].location_id,
            cargo_cont,
        );
        assert_eq!(snap.items[&hangar_gun].flag, InventoryFlag::Cargo);
        assert_eq!(snap.items[&hangar_ammo].location_id, cargo_cont);
        assert_eq!(snap.items[&hangar_ammo].flag, InventoryFlag::Cargo);
    });

    let ok_cargo = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("fitInfo".into(), fit_info),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(cargo_cont)),
            (
                "cargoItemsByType".into(),
                PyRep::Dict(vec![(PyRep::Integer(ammo_tid as i64), PyRep::Integer(6))]),
            ),
            ("numToFit".into(), PyRep::Integer(1)),
        ]),
    )
    .await
    .expect("handled")
    .expect("FitShips must consume InventoryFlag::Cargo items stored via invbroker.Add");
    assert_eq!(ok_cargo, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&pkg_hull].singleton);
        assert_eq!(
            snap.items.get(&hangar_gun).map(|i| (i.location_id, i.flag)),
            Some((pkg_hull, InventoryFlag::HiSlot0))
        );
        assert_eq!(snap.items.get(&hangar_ammo).map(|i| i.quantity), Some(4));
        assert!(snap.items.values().any(|i| {
            i.location_id == pkg_hull
                && i.flag == InventoryFlag::Cargo
                && i.type_id == ammo_tid
                && i.quantity == 6
        }));
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_corp_deliveries_and_direct_sag_eve_db_rbac() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        ship_tid,
        gun_tid,
        alsc_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let corp_id = 98_900_202_i64;
    let deliv_cont = 96_201_201_i64;
    let deliv_gun = 96_201_202_i64;
    let sag_cont = 96_201_203_i64;
    let sag_gun = 96_201_204_i64;
    let hull_deliv = 96_201_205_i64;
    let hull_sag = 96_201_206_i64;
    let now_unix = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::new(corp_id, "Deliver Corp", "DELV", 96_999_200);
        corp.hq_station_id = Some(station_id);
        corp.members = std::collections::HashSet::from([char_id]);
        corp.member_roles = HashMap::from([(char_id, eve_db::corp_roles::ROLE_TRADER)]);
        snap.corporations.insert(corp_id, corp);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        // Direct station-root CorpDeliveries & CorpSAG1 containers (no type_id=27 office):
        // exercises actor=Some(char_id) directly through eve_db::validate_corp_take_access.
        for (item_id, type_id, owner, loc, flag, qty, singleton) in [
            (deliv_cont, alsc_tid, corp_id, station_id, InventoryFlag::CorpDeliveries, 1, true),
            (deliv_gun, gun_tid, corp_id, deliv_cont, InventoryFlag::Cargo, 1, false),
            (sag_cont, alsc_tid, corp_id, station_id, InventoryFlag::CorpSAG1, 1, true),
            (sag_gun, gun_tid, corp_id, sag_cont, InventoryFlag::Cargo, 1, false),
            (hull_deliv, ship_tid, char_id, station_id, InventoryFlag::Hangar, 1, false),
            (hull_sag, ship_tid, char_id, station_id, InventoryFlag::Hangar, 1, false),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: owner,
                    location_id: loc,
                    flag,
                    quantity: qty,
                    singleton,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    session.corporation_id = Some(corp_id);

    let fit_info = PyRep::KeyVal(
        [(
            "modulesByFlag".into(),
            PyRep::Dict(vec![(PyRep::Integer(27), PyRep::Integer(gun_tid as i64))]),
        )]
        .into_iter()
        .collect(),
    );

    // (a) ROLE_TRADER alone lacks ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE -> CorpRoleDenied.
    let trader_only_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(hull_deliv)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(deliv_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("ROLE_TRADER-only must be denied on CorpDeliveries container");
    assert_eq!(trader_only_err.code, "CorpRoleDenied");
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items[&hull_deliv].singleton);
        assert_eq!(snap.items[&deliv_gun].location_id, deliv_cont);
    });

    // Grant ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE alongside ROLE_TRADER -> succeeds & transfers owner.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).expect("corp").member_roles.insert(
            char_id,
            eve_db::corp_roles::ROLE_TRADER
                | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_CONTAINER_TAKE,
        );
    });
    let deliv_ok = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(hull_deliv)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(deliv_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect("CorpDeliveries container with container take role succeeds");
    assert_eq!(deliv_ok, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&hull_deliv].singleton);
        assert_eq!(snap.items[&deliv_gun].location_id, hull_deliv);
        assert_eq!(snap.items[&deliv_gun].owner_id, char_id);
    });

    // (b) Direct CorpSAG1 container: ROLE_CONTAINER_CAN_TAKE[0]-only (no ROLE_HANGAR_CAN_TAKE[0]) -> CorpRoleDenied.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&corp_id)
            .expect("corp")
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[0]);
    });
    let cont_only_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(hull_sag)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(sag_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("ROLE_CONTAINER_CAN_TAKE-only without ROLE_HANGAR_CAN_TAKE denied");
    assert_eq!(cont_only_err.code, "CorpRoleDenied");

    // Unmatured pending role grant also fails closed under promoted-only enforcement.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).expect("corp").member_roles.insert(char_id, 0);
        snap.corp_governance
            .entry(corp_id)
            .or_default()
            .pending_role_grants
            .insert(
                char_id,
                (
                    eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[0]
                        | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[0],
                    now_unix + 3_600,
                ),
            );
    });
    let pending_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(hull_sag)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(sag_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("unmatured pending roles must fail closed");
    assert_eq!(pending_err.code, "CorpRoleDenied");
    assert!(!ctx.db.with_snapshot(|snap| snap.items[&hull_sag].singleton));

    // Matured promoted Hangar + Container Take roles succeed cleanly.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corp_governance.entry(corp_id).or_default().pending_role_grants.clear();
        snap.corporations.get_mut(&corp_id).expect("corp").member_roles.insert(
            char_id,
            eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[0]
                | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[0],
        );
    });
    let sag_ok = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(hull_sag)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(sag_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect("matured hangar + container take roles succeed");
    assert_eq!(sag_ok, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&hull_sag].singleton);
        assert_eq!(snap.items[&sag_gun].location_id, hull_sag);
        assert_eq!(snap.items[&sag_gun].owner_id, char_id);
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_personal_container_in_corp_office_and_upwell_hangar() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        ship_tid,
        gun_tid,
        cargo_cont_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let corp_id = 98_900_303_i64;
    let office_id = 96_201_300_i64;
    let personal_office_cont = 96_201_301_i64;
    let office_gun = 96_201_302_i64;
    let office_hull = 96_201_303_i64;

    let struct_id = 1_000_000_000_950_i64;
    let personal_upwell_cont = 96_201_304_i64;
    let upwell_gun = 96_201_305_i64;
    let upwell_hull = 96_201_306_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::new(corp_id, "Office Corp", "OFFC", 96_999_300);
        corp.hq_station_id = Some(station_id);
        corp.members = std::collections::HashSet::from([char_id]);
        // Wrong division first (CorpSAG1 take only, missing CorpSAG2/CorpSAG3).
        corp.member_roles = HashMap::from([(char_id, eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[0])]);
        snap.corporations.insert(corp_id, corp);
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832, // Astrahus
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "Corp Fit Citadel".into(),
                position: [20_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        for (item_id, type_id, owner, loc, flag, qty, singleton) in [
            (office_id, 27, corp_id, station_id, InventoryFlag::Hangar, 1, true),
            (personal_office_cont, cargo_cont_tid, char_id, office_id, InventoryFlag::CorpSAG2, 1, true),
            (office_gun, gun_tid, char_id, personal_office_cont, InventoryFlag::Cargo, 1, false),
            (office_hull, ship_tid, char_id, station_id, InventoryFlag::Hangar, 1, false),
            (personal_upwell_cont, cargo_cont_tid, char_id, struct_id, InventoryFlag::CorpSAG3, 1, true),
            (upwell_gun, gun_tid, char_id, personal_upwell_cont, InventoryFlag::Cargo, 1, false),
            (upwell_hull, ship_tid, char_id, struct_id, InventoryFlag::Hangar, 1, false),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: owner,
                    location_id: loc,
                    flag,
                    quantity: qty,
                    singleton,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    session.corporation_id = Some(corp_id);

    let fit_info = PyRep::KeyVal(
        [(
            "modulesByFlag".into(),
            PyRep::Dict(vec![(PyRep::Integer(27), PyRep::Integer(gun_tid as i64))]),
        )]
        .into_iter()
        .collect(),
    );

    // (a) NPC station corp office personal container in CorpSAG2:
    //     non-Director lacking ROLE_HANGAR_CAN_TAKE[1] fails, then with ROLE_HANGAR_CAN_TAKE[1] succeeds.
    let err_off = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(office_hull)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(personal_office_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("personal container in CorpSAG2 denied without ROLE_HANGAR_CAN_TAKE[1]");
    assert_eq!(err_off.code, "CorpRoleDenied");

    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&corp_id)
            .expect("corp")
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[1]);
    });
    let ok_off = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(office_hull)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("itemContainerID".into(), PyRep::Integer(personal_office_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect("non-Director with ROLE_HANGAR_CAN_TAKE[1] uses personal container in corp office");
    assert_eq!(ok_off, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&office_hull].singleton);
        assert_eq!(
            snap.items.get(&office_gun).map(|i| (i.location_id, i.flag)),
            Some((office_hull, InventoryFlag::HiSlot0))
        );
    });

    // (b) Upwell structure corp hangar personal container in CorpSAG3 (no type_id=27 office):
    session.station_id = None;
    session.structure_id = Some(struct_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
        }
    });

    let err_upwell = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(upwell_hull)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(struct_id)),
            ("itemContainerID".into(), PyRep::Integer(personal_upwell_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("personal container in Upwell CorpSAG3 denied without ROLE_HANGAR_CAN_TAKE[2]");
    assert_eq!(err_upwell.code, "CorpRoleDenied");

    // Non-Director granted ROLE_HANGAR_CAN_TAKE[2] at base/other/global succeeds cleanly.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&corp_id)
            .expect("corp")
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[2]);
    });
    let ok_upwell = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(upwell_hull)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info),
            ("itemLocationID".into(), PyRep::Integer(struct_id)),
            ("itemContainerID".into(), PyRep::Integer(personal_upwell_cont)),
        ]),
    )
    .await
    .expect("handled")
    .expect("non-Director with ROLE_HANGAR_CAN_TAKE[2] uses personal container in Upwell corp hangar");
    assert_eq!(ok_upwell, PyRep::Tuple(vec![PyRep::List(vec![]), PyRep::None]));
    ctx.db.with_snapshot(|snap| {
        assert!(snap.items[&upwell_hull].singleton);
        assert_eq!(
            snap.items.get(&upwell_gun).map(|i| (i.location_id, i.flag)),
            Some((upwell_hull, InventoryFlag::HiSlot0))
        );
    });
}

#[tokio::test]
async fn handle_fit_ships_v24_lazy_unpack_shortage_and_upwell_revoked_acl() {
    let V24MultiFitTestEnv {
        ctx,
        mut session,
        char_id,
        station_id,
        active_ship_id,
        ship_tid,
        gun_tid,
        ..
    } = build_v24_multifit_test_ctx();

    let pkg_stack_3 = 96_201_400_i64;
    let one_gun = 96_201_401_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            pkg_stack_3,
            InventoryItemRecord {
                item_id: pkg_stack_3,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 3,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            one_gun,
            InventoryItemRecord {
                item_id: one_gun,
                type_id: gun_tid,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let fit_info = PyRep::KeyVal(
        [(
            "modulesByFlag".into(),
            PyRep::Dict(vec![(PyRep::Integer(27), PyRep::Integer(gun_tid as i64))]),
        )]
        .into_iter()
        .collect(),
    );

    // (a) numToFit = 3 with modules for 1 ship stops after first failed ship and keeps remaining hull packaged.
    let res = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(station_id)),
            ("name".into(), PyRep::String("Fleet Ship".into())),
            ("numToFit".into(), PyRep::Integer(3)),
        ]),
    )
    .await
    .expect("handled")
    .expect("partial multifit returns missing list and failedShipID");

    let failed_ship_id = match &res {
        PyRep::Tuple(parts) if parts.len() == 2 => {
            assert_eq!(
                parts[0],
                PyRep::List(vec![PyRep::Tuple(vec![
                    PyRep::Integer(gun_tid as i64),
                    PyRep::Integer(1),
                ])])
            );
            parts[1].as_i64().expect("failedShipID set on second ship")
        }
        other => panic!("expected 2-tuple, got {other:?}"),
    };

    ctx.db.with_snapshot(|snap| {
        // Remaining 1 hull stays packaged in the stack (never unpacked).
        let rem_pkg = snap.items.get(&pkg_stack_3).expect("remaining packaged stack");
        assert!(!rem_pkg.singleton);
        assert_eq!(rem_pkg.quantity, 1);

        let assembled: Vec<i64> = snap
            .items
            .values()
            .filter(|i| {
                i.item_id != active_ship_id
                    && i.item_id != pkg_stack_3
                    && i.location_id == station_id
                    && i.type_id == ship_tid
                    && i.singleton
            })
            .map(|i| i.item_id)
            .collect();
        assert_eq!(assembled.len(), 2);
        assert!(assembled.contains(&failed_ship_id));
        let fitted_id = assembled.into_iter().find(|&id| id != failed_ship_id).unwrap();
        assert_eq!(
            snap.item_custom_names.get(&fitted_id).map(String::as_str),
            Some("Fleet Ship")
        );
        assert_eq!(snap.item_custom_names.get(&failed_ship_id), None);
        assert_eq!(
            snap.items.get(&one_gun).map(|i| (i.location_id, i.flag)),
            Some((fitted_id, InventoryFlag::HiSlot0))
        );
    });

    // (b) Upwell revoked ACL blocks both quantity==1 auto-select and explicit target_ship_ids packaged assembly.
    let struct_id = 1_000_000_000_960_i64;
    let revoked_pkg_hull = 96_201_410_i64;
    let struct_gun = 96_201_411_i64;
    session.station_id = None;
    session.structure_id = Some(struct_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
        }
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: 98_999_999,
                solar_system_id: 30_000_142,
                name: "Revoked Assembly Citadel".into(),
                position: [30_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        snap.structure_docking_acl_denied
            .entry(struct_id)
            .or_default()
            .insert(char_id);
        snap.items.insert(
            revoked_pkg_hull,
            InventoryItemRecord {
                item_id: revoked_pkg_hull,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            struct_gun,
            InventoryItemRecord {
                item_id: struct_gun,
                type_id: gun_tid,
                owner_id: char_id,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let auto_acl_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[],
        &HashMap::from([
            ("shipTypeID".into(), PyRep::Integer(ship_tid as i64)),
            ("fitInfo".into(), fit_info.clone()),
            ("itemLocationID".into(), PyRep::Integer(struct_id)),
            ("numToFit".into(), PyRep::Integer(1)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("revoked Upwell ACL must reject quantity==1 packaged hull auto-select");
    assert_eq!(auto_acl_err.code, "DestinationAccessDenied");
    assert!(!ctx.db.with_snapshot(|snap| snap.items[&revoked_pkg_hull].singleton));

    let explicit_acl_err = handle_fit_ships(
        &ctx,
        &mut session,
        &[PyRep::List(vec![PyRep::Integer(revoked_pkg_hull)])],
        &HashMap::from([
            ("fitInfo".into(), fit_info),
            ("itemLocationID".into(), PyRep::Integer(struct_id)),
        ]),
    )
    .await
    .expect("handled")
    .expect_err("revoked Upwell ACL must reject explicit packaged hull assembly");
    assert_eq!(explicit_acl_err.code, "DestinationAccessDenied");
    assert!(!ctx.db.with_snapshot(|snap| snap.items[&revoked_pkg_hull].singleton));
}

