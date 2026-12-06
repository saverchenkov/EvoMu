//! Shared test helpers for `eve-server-social` unit tests (`#1682`).
//!
//! Mirrors the `ServerContext`, `SessionState`, `PyRepTestExt`, fighter-carrier, and multi-member
//! fleet builders while automatically installing [`crate::service_layer_bundle`] on every
//! test context so unit tests exercise the complete `social` RPC, slash, startup, teardown,
//! lifecycle, and gameplay-event surface.

#![allow(dead_code)]

use crate::router::ServerContext;
use eve_db::{
    CharacterRecord, CorporationRecord, FleetMemberRecord, FleetRecord, FleetRole,
    FleetSquadRecord, FleetWingRecord, InventoryFlag, InventoryItemRecord, IskCents,
    VirtualServerClock, WorldStateSnapshot,
};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{
    FighterAbilityCharges, FighterAbilityInfo, FighterAbilitySlot, InvType, SdeRegistry,
};
use glam::DVec3;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

pub(crate) static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

pub(crate) fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(crate::service_layer_bundle())
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new()
            .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
            .with_service_layer_bundle(crate::service_layer_bundle());
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

pub(crate) fn auth_session(uid: u64, cid: i64, corp_id: i64, sys_id: u32) -> SessionState {
    let mut s = SessionState::new(100);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s
}

pub(crate) trait PyRepTestExt {
    fn as_list(&self) -> Option<&[PyRep]>;
    fn as_dict(&self) -> Option<&[(PyRep, PyRep)]>;
}

impl PyRepTestExt for PyRep {
    fn as_list(&self) -> Option<&[PyRep]> {
        match self {
            PyRep::List(items) | PyRep::Tuple(items) | PyRep::PySet(items) => Some(items),
            _ => None,
        }
    }

    fn as_dict(&self) -> Option<&[(PyRep, PyRep)]> {
        match self {
            PyRep::Dict(entries) => Some(entries),
            PyRep::Object { args, .. } | PyRep::ObjectEx { header: args, .. } => args.as_dict(),
            _ => None,
        }
    }
}

pub(crate) fn make_fighter_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity,
        singleton: quantity == 1 && !matches!(flag, InventoryFlag::FighterBay),
        version: 1,
        dynamic_attributes: HashMap::new(),
        source_mutaplasmid_id: None,
        insured_payout_isk: 0.0,
        is_blueprint_copy: false,
        blueprint_runs_remaining: None,
    }
}

pub(crate) fn make_fighter_type(
    type_id: u32,
    group_id: u32,
    category_id: u32,
    volume: f64,
    attrs: Vec<(u16, f64)>,
) -> InvType {
    InvType {
        type_id,
        group_id,
        category_id,
        name: format!("FighterTest-{type_id}"),
        mass: 50_000.0,
        volume,
        capacity: 5_000.0,
        portion_size: 1,
        radius: 25.0,
        base_price: 500_000.0,
        published: true,
        market_group_id: None,
        race_id: Some(1),
        faction_id: None,
        variation_parent_type_id: None,
        description_id: None,
        icon_id: None,
        graphic_id: None,
        sound_id: None,
        meta_group_id: None,
        meta_level: None,
        tech_level: Some(1),
        default_effect_id: None,
        description: String::new(),
        effect_ids: Vec::new(),
        default_attributes: attrs.into_iter().collect(),
    }
}

pub(crate) fn make_fighter_sde_registry() -> SdeRegistry {
    let mut sde = SdeRegistry::with_canonical_seed();
    sde.types.insert(
        23_915,
        make_fighter_type(
            23_915,
            547,
            6,
            1_000_000.0,
            vec![
                (2216, 3.0),
                (2055, 50_000.0),
                (2217, 2.0),
                (2218, 1.0),
                (2219, 0.0),
            ],
        ),
    );
    sde.types.insert(
        23_057,
        make_fighter_type(
            23_057,
            1652,
            87,
            1_000.0,
            vec![(2215, 9.0), (2212, 1.0), (263, 1_000.0), (2151, 400.0), (2426, 4_000.0)],
        ),
    );
    sde.types.insert(
        23_061,
        make_fighter_type(
            23_061,
            1653,
            87,
            1_000.0,
            vec![(2215, 6.0), (2214, 1.0), (2154, 100_000.0)],
        ),
    );
    sde.types.insert(
        23_063,
        make_fighter_type(23_063, 1537, 87, 1_000.0, vec![(2215, 3.0), (2213, 1.0)]),
    );
    sde.types.insert(
        587,
        make_fighter_type(587, 25, 6, 10_000.0, vec![(2055, 0.0)]),
    );
    sde.fighter_abilities.insert(
        19,
        FighterAbilityInfo {
            ability_id: 19,
            target_mode: "itemTargeted".into(),
            disallow_in_high_sec: false,
            disallow_in_low_sec: false,
            icon_id: Some(100),
            display_name_id: Some(200),
            ability_name_id: Some(201),
            tooltip_text_id: Some(202),
            turret_graphic_id: Some(203),
            raw_json: serde_json::Value::Null,
        },
    );
    sde.fighter_abilities.insert(
        4,
        FighterAbilityInfo {
            ability_id: 4,
            target_mode: "untargeted".into(),
            disallow_in_high_sec: false,
            disallow_in_low_sec: false,
            icon_id: None,
            display_name_id: None,
            ability_name_id: None,
            tooltip_text_id: None,
            turret_graphic_id: None,
            raw_json: serde_json::Value::Null,
        },
    );
    sde.fighter_abilities.insert(
        5,
        FighterAbilityInfo {
            ability_id: 5,
            target_mode: "untargeted".into(),
            disallow_in_high_sec: false,
            disallow_in_low_sec: false,
            icon_id: None,
            display_name_id: None,
            ability_name_id: None,
            tooltip_text_id: None,
            turret_graphic_id: None,
            raw_json: serde_json::Value::Null,
        },
    );
    sde.fighter_abilities_by_type.insert(
        23_057,
        vec![
            FighterAbilitySlot {
                slot_index: 0,
                ability_id: 19,
                cooldown_seconds: Some(0.0),
                charges: None,
            },
            FighterAbilitySlot {
                slot_index: 1,
                ability_id: 4,
                cooldown_seconds: Some(20.0),
                charges: None,
            },
            FighterAbilitySlot {
                slot_index: 2,
                ability_id: 19,
                cooldown_seconds: Some(30.0),
                charges: Some(FighterAbilityCharges {
                    charge_count: 6,
                    rearm_time_seconds: 10.0,
                }),
            },
        ],
    );
    sde.types.insert(11_370, make_fighter_type(11_370, 330, 7, 5.0, vec![]));
    sde.fighter_abilities_by_type.insert(
        23_061,
        vec![FighterAbilitySlot {
            slot_index: 1,
            ability_id: 5,
            cooldown_seconds: Some(45.0),
            charges: None,
        }],
    );
    sde
}

pub(crate) fn make_fighter_sde() -> Arc<SdeRegistry> {
    Arc::new(make_fighter_sde_registry())
}

pub(crate) fn make_fighter_ctx_and_session(
) -> (ServerContext, SessionState, i64, i64, u32) {
    let db = Arc::new(eve_db::WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(make_fighter_sde(), db.clone())
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(crate::service_layer_bundle());
    let char_id = 90_000_001i64;
    let ship_id = 200_000_001i64;
    let sys_id = 30_000_142u32;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            make_fighter_item(ship_id, 23_915, char_id, sys_id as i64, InventoryFlag::None, 1),
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = ship_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let mut session = SessionState::default();
    session.user_id = Some(1);
    session.character_id = Some(char_id);
    session.corporation_id = Some(1_000_009);
    session.ship_id = Some(ship_id);
    session.solar_system_id = Some(sys_id);
    (ctx, session, char_id, ship_id, sys_id)
}

const FLEET_JOB_CREATOR: u32 = 2;

pub(crate) fn test_ctx_and_clock(ts: u64) -> (ServerContext, Arc<VirtualServerClock>) {
    let clock = Arc::new(VirtualServerClock::with_fixed_base(ts));
    let ctx = ServerContext::new()
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(crate::service_layer_bundle());
    ctx.set_clock(clock.clone());
    (ctx, clock)
}

pub(crate) fn test_ctx_with_clock(ts: u64) -> ServerContext {
    test_ctx_and_clock(ts).0
}

pub(crate) fn clone_char_with(
    snap: &WorldStateSnapshot,
    cid: i64,
    name: &str,
    corp_id: i64,
    sys_id: u32,
    ship_id: i64,
) -> CharacterRecord {
    let mut ch = snap
        .characters
        .values()
        .next()
        .expect("demo char seeded")
        .clone();
    ch.character_id = cid;
    ch.user_id = cid as u64;
    ch.name = name.to_string();
    ch.corporation_id = corp_id;
    ch.alliance_id = None;
    ch.station_id = None;
    ch.structure_id = None;
    ch.solar_system_id = sys_id;
    ch.active_ship_id = ship_id;
    ch.balance = IskCents::from_isk(100_000_000);
    ch
}

pub(crate) async fn seed_multi_member_fleet(ctx: &ServerContext) -> (i64, SessionState) {
    let fleet_id = 700_001;
    let wing1 = 710_001;
    let wing2 = 710_002;
    let squad1 = 720_001;
    let squad2 = 720_002;
    let jita = ctx.systems.get_or_spawn(30_000_142);
    let perimeter = ctx.systems.get_or_spawn(30_000_144);

    let chars = [
        (90_000_001_i64, "FC Boss", 30_000_142_u32, 100_000_001_i64, 587_u32, DVec3::new(0.0, 0.0, 0.0)),
        (90_000_002_i64, "WC Bubble", 30_000_142_u32, 100_000_002_i64, 588_u32, DVec3::new(15_000.0, 0.0, 0.0)),
        (90_000_003_i64, "SC Far", 30_000_142_u32, 100_000_003_i64, 589_u32, DVec3::new(400_000.0, 0.0, 0.0)),
        (90_000_004_i64, "Mem Wing2", 30_000_142_u32, 100_000_004_i64, 590_u32, DVec3::new(25_000.0, 0.0, 0.0)),
        (90_000_005_i64, "Mem Perim", 30_000_144_u32, 100_000_005_i64, 591_u32, DVec3::new(5_000.0, 0.0, 0.0)),
    ];

    for &(_, _, sys_id, ship_id, type_id, pos) in &chars {
        let handle = if sys_id == 30_000_142 { &jita } else { &perimeter };
        let _ = handle
            .spawn_ball(Ball {
                id: ship_id,
                type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
    }

    ctx.db.with_mut_snapshot(|snap| {
        for &(cid, name, sys_id, ship_id, type_id, pos) in &chars {
            let ch = clone_char_with(snap, cid, name, 98_000_001, sys_id, ship_id);
            snap.characters.insert(cid, ch);
            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id,
                    owner_id: cid,
                    location_id: sys_id as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    dynamic_attributes: HashMap::new(),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 0.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
            snap.item_positions.insert(ship_id, pos.to_array());
        }
        snap.corporations.insert(98_000_001, {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = 98_000_001;
            corp.name = "Test Corp".into();
            corp.ticker = "TSTC".into();
            corp.ceo_id = 90_000_001;
            corp.tax_rate = 0.05;
            corp.members = chars.iter().map(|c| c.0).collect();
            corp.set_division_balance(1, IskCents::from_isk(100_000_000));
            corp
        });
        let mut details = HashMap::new();
        for (idx, (cid, role, wing, squad, job, role_name)) in [
            (90_000_001, FleetRole::FleetCommander, Some(wing1), Some(squad1), FLEET_JOB_CREATOR, "Fleet Commander"),
            (90_000_002, FleetRole::WingCommander, Some(wing1), Some(squad1), 0, "Wing Commander"),
            (90_000_003, FleetRole::SquadCommander, Some(wing1), Some(squad1), 0, "Squad Commander"),
            (90_000_004, FleetRole::SquadMember, Some(wing2), Some(squad2), 0, "Squad Member"),
            (90_000_005, FleetRole::SquadMember, Some(wing2), Some(squad2), 0, "Squad Member"),
        ]
        .into_iter()
        .enumerate()
        {
            let _ = idx;
            details.insert(
                cid,
                FleetMemberRecord {
                    character_id: cid,
                    role,
                    wing_id: wing,
                    squad_id: squad,
                    takes_fleet_warp: true,
                    accepts_regroup: true,
                    accepts_conduit_jumps: true,
                    job,
                    role_name: role_name.into(),
                    join_time_unix: 1_700_000_000,
                },
            );
        }
        let wing_details = HashMap::from([
            (wing1, FleetWingRecord { wing_id: wing1, name: "Wing 1".into(), commander_id: Some(90_000_002), squad_ids: vec![squad1] }),
            (wing2, FleetWingRecord { wing_id: wing2, name: "Wing 2".into(), commander_id: None, squad_ids: vec![squad2] }),
        ]);
        let squad_details = HashMap::from([
            (squad1, FleetSquadRecord { squad_id: squad1, wing_id: wing1, name: "Squad 1".into(), commander_id: Some(90_000_003) }),
            (squad2, FleetSquadRecord { squad_id: squad2, wing_id: wing2, name: "Squad 2".into(), commander_id: None }),
        ]);
        snap.fleets.insert(
            fleet_id,
            FleetRecord {
                fleet_id,
                boss_id: 90_000_001,
                members: chars.iter().map(|c| c.0).collect(),
                wings: vec![wing1, wing2],
                squads: vec![squad1, squad2],
                free_move: false,
                is_registered: false,
                wing_details,
                squad_details,
                member_details: details,
                invites: HashSet::new(),
                motd: String::new(),
            },
        );
    });

    let mut session = SessionState::new(1);
    session.user_id = Some(90_000_001);
    session.character_id = Some(90_000_001);
    session.corporation_id = Some(98_000_001);
    session.solar_system_id = Some(30_000_142);
    session.ship_id = Some(100_000_001);
    session.fleet_id = Some(fleet_id);
    (fleet_id, session)
}

pub(crate) fn assert_wire_mapping_has_no_custom_info_fallback(
    service: &str,
    method: &str,
    char_id: Option<i64>,
    err: &eve_proto::BridgeRpcError,
) -> eve_proto::ClientError {
    let mapping = err.to_client_error_mapped(service, method);
    assert!(
        !mapping.used_unmapped_custom_info_fallback,
        "{service}.{method} ({}) must not fall back to unmapped CustomInfo",
        err.code
    );
    let fr = crate::flight_recorder::FlightRecorder::new();
    let (wire_err, used_fb) =
        crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
            &fr,
            char_id,
            service,
            method,
            err,
        );
    assert!(
        !used_fb,
        "{service}.{method} ({}) telemetry must not record unmapped CustomInfo fallback",
        err.code
    );
    assert_eq!(fr.unmapped_custom_info_fallback_total(), 0);
    assert_eq!(wire_err, mapping.client_error);
    mapping.client_error
}

pub(crate) fn assert_rejected_wire_facts<'a>(
    service: &str,
    method: &str,
    char_id: Option<i64>,
    err: &'a eve_proto::BridgeRpcError,
    expected_code: &str,
    expected_key: eve_proto::UserErrorKey,
) -> (&'a eve_proto::RejectionFacts, Vec<(String, PyRep)>) {
    assert_eq!(err.code, expected_code, "{service}.{method} code mismatch");
    let client_err = assert_wire_mapping_has_no_custom_info_fallback(service, method, char_id, err);
    match client_err {
        eve_proto::ClientError::Rejected { key, args, .. } => {
            assert_eq!(key, expected_key, "{service}.{method} UserErrorKey mismatch");
            let facts = err
                .rejection_facts()
                .expect("migrated error must carry RejectionFacts");
            (facts, args)
        }
        other => panic!(
            "{service}.{method} expected ClientError::Rejected({expected_key:?}), got {other:?}"
        ),
    }
}

pub(crate) fn assert_ship_not_in_space(
    service: &str,
    method: &str,
    char_id: Option<i64>,
    err: &eve_proto::BridgeRpcError,
    expected_ship_id: i64,
    expected_char_id: Option<i64>,
    expected_sys_id: Option<u32>,
    expected_action: &str,
) {
    let (facts, _) = assert_rejected_wire_facts(
        service,
        method,
        char_id,
        err,
        "ShipNotInSpace",
        eve_proto::UserErrorKey::CantShipNotPresent,
    );
    assert_eq!(
        facts,
        &eve_proto::RejectionFacts::ShipNotInSpace {
            ship_id: expected_ship_id,
            char_id: expected_char_id,
            solar_system_id: expected_sys_id,
            action: expected_action.into(),
        }
    );
}
