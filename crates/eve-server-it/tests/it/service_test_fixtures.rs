//! Shared pure-`pub` test fixture builders for unit tests relocated from `eve-server` to `eve-server-it` (`#1682`).

#![forbid(unsafe_code)]

use eve_db::{
    CharacterRecord, InventoryFlag, InventoryItemRecord, IskCents, VirtualServerClock,
    WorldRepository, WorldStateSnapshot,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{
    FighterAbilityCharges, FighterAbilityInfo, FighterAbilitySlot, InvType, SdeRegistry,
};
use eve_server::router::ServerContext;
use std::collections::HashMap;
use std::sync::Arc;

#[allow(dead_code)]
pub fn test_ctx() -> ServerContext {
    ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle())
}

#[allow(dead_code)]
pub fn auth_session(uid: u64, cid: i64, corp_id: i64, sys_id: u32) -> SessionState {
    let mut s = SessionState::new(100);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s
}

#[allow(dead_code)]
pub trait PyRepTestExt {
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

#[allow(dead_code)]
pub fn test_ctx_and_clock(ts: u64) -> (ServerContext, Arc<VirtualServerClock>) {
    let clock = Arc::new(VirtualServerClock::with_fixed_base(ts));
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.set_clock(clock.clone());
    (ctx, clock)
}

#[allow(dead_code)]
pub fn test_ctx_with_clock(ts: u64) -> ServerContext {
    test_ctx_and_clock(ts).0
}

#[allow(dead_code, clippy::too_many_arguments)]
pub fn clone_char_with(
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

#[allow(dead_code, clippy::too_many_arguments)]
pub fn make_fighter_item(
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

#[allow(dead_code)]
pub fn make_fighter_type(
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

#[allow(dead_code)]
pub fn make_fighter_sde_registry() -> SdeRegistry {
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
            vec![
                (2215, 9.0),
                (2212, 1.0),
                (263, 1_000.0),
                (2151, 400.0),
                (2426, 4_000.0),
            ],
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
    sde.types.insert(
        11_370,
        make_fighter_type(11_370, 330, 7, 5.0, vec![]),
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

#[allow(dead_code)]
pub fn make_fighter_sde() -> Arc<SdeRegistry> {
    Arc::new(make_fighter_sde_registry())
}

#[allow(dead_code)]
pub fn make_fighter_ctx_and_session() -> (ServerContext, SessionState, i64, i64, u32) {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(make_fighter_sde(), db).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let char_id = 90_000_001_i64;
    let ship_id = 200_000_001_i64;
    let sys_id = 30_000_142_u32;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            make_fighter_item(
                ship_id,
                23_915,
                char_id,
                sys_id as i64,
                InventoryFlag::None,
                1,
            ),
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
