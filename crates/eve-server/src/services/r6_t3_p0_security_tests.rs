//! Round-6 Track 3 P0 Security & Exploit Regression Tests (`#384`–`#389`).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::*;
use eve_destiny::{Ball, CombatState, DVec3, MovementMode, SlimItemMeta};
use eve_dogma::{DogmaItemState, FittedModule, ModuleState, ShipFittingEngine};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{DbuffCollectionInfo, SdeRegistry};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        let mut sde = SdeRegistry::with_canonical_seed();
        sde.dbuff_collections.insert(
            9901,
            DbuffCollectionInfo {
                dbuff_id: 9901,
                name: "TestDbuff".into(),
                operation: "PostPercent".into(),
                aggregate_mode: "Maximum".into(),
                display_name_id: None,
                show_output_value_in_ui: None,
                item_modifiers: vec![37],
                location_modifiers: vec![],
                location_group_modifiers: vec![],
                location_required_skill_modifiers: vec![],
                target_attribute_ids: vec![],
            },
        );
        Arc::new(sde)
    }))
}

fn new_ctx(now_unix: u64) -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(now_unix)));
    ctx
}

fn mk_char(snap: &WorldStateSnapshot, id: i64, uid: u64, corp: i64, st: i64, ship: i64) -> CharacterRecord {
    let mut ch = snap.characters.values().next().unwrap().clone();
    ch.character_id = id;
    ch.user_id = uid;
    ch.name = format!("Pilot_{id}");
    ch.corporation_id = corp;
    ch.station_id = Some(st);
    ch.home_station_id = st;
    ch.active_ship_id = ship;
    ch.clone_grade = 2;
    ch.balance = IskCents(1_000_000_000_00);
    ch
}

fn sess(uid: i64, cid: i64, corp: i64, roles: u64, st: i64, ship: i64) -> SessionState {
    let mut s = SessionState::default();
    s.user_id = Some(uid as u64);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp);
    s.corp_role = roles;
    s.station_id = Some(st);
    s.solar_system_id = Some(30000142);
    s.ship_id = Some(ship);
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_t3_02_non_division_corp_assets_and_corp_containers_protected_on_add_and_multiadd() {
    let ctx = new_ctx(1_700_000_000);
    let (st, corp, ceo, thief) = (60003760, 98_500_010, 90_500_010, 90_500_011);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(corp, { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp;
            __corp.name = "VaultCorp".into();
            __corp.ticker = "VALT".into();
            __corp.ceo_id = ceo;
            __corp.hq_station_id = Some(st);
            __corp.members = [ceo, thief].into();
            __corp.member_roles = [(ceo, u64::MAX), (thief, 1u64 << 13)].into();
            __corp });
        let t_rec = mk_char(snap, thief, 7010, corp, st, 0);
        snap.characters.insert(thief, t_rec);
        for (id, tid, loc, flag, single) in [
            (77_100_001, 3293, st, InventoryFlag::CorpSAG2, true),
            (77_100_002, 2048, 77_100_001, InventoryFlag::Cargo, true),
            (77_100_003, 34, st, InventoryFlag::CorpDeliveries, false),
            (77_100_004, 34, st, InventoryFlag::CorpSAG1, false),
        ] {
            snap.items.insert(id, InventoryItemRecord {
                item_id: id, type_id: tid, owner_id: corp, location_id: loc, flag, quantity: 100, singleton: single, ..Default::default()
            });
        }
    });

    let mut s = sess(7010, thief, corp, 1u64 << 13, st, 0);
    s.session_id = 1;
    let bound_id = ctx.bind_object(&s, "invbroker", st).expect("bind invbroker");
    let kw = HashMap::new();
    let hflag = PyRep::Integer(InventoryFlag::Hangar as i64);

    assert_eq!(ctx.dispatch_rpc(&mut s, "invbroker", Some(bound_id), "MultiAdd", &[PyRep::List(vec![PyRep::Integer(77_100_002)]), PyRep::Integer(77_100_001)], &kw, None).await.unwrap_err().code, "CorpRoleDenied");
    assert_eq!(ctx.dispatch_rpc(&mut s, "invbroker", Some(bound_id), "Add", &[PyRep::Integer(77_100_003), PyRep::Integer(st), hflag.clone()], &kw, None).await.unwrap_err().code, "CorpRoleDenied");
    ctx.dispatch_rpc(&mut s, "invbroker", Some(bound_id), "Add", &[PyRep::Integer(77_100_004), PyRep::Integer(st), hflag], &kw, None).await.unwrap();
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&77_100_002].owner_id, corp);
        assert_eq!(snap.items[&77_100_003].owner_id, corp);
        assert_eq!(snap.items[&77_100_004].owner_id, thief);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r6_t3_04_phenomena_generator_transient_dbuff_no_permanent_mutation_or_1unit_bypass() {
    let ctx = new_ctx(1_700_000_000);
    let sys_id = 30_000_142u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let (t_pilot, v_pilot, titan, victim, mod_id, phen_tid) = (90_500_030, 90_500_031, 77_300_001, 77_300_002, 77_300_003, 43554u32);
    let fit = ShipFittingEngine::from_sde(titan, 587, &ctx.sde);

    for (id, x) in [(titan, 0.0), (victim, 1000.0)] {
        let ball = Ball {
            id, type_id: 587, position: DVec3::new(x, 0.0, 0.0), velocity: DVec3::ZERO,
            max_velocity: 300.0, inertia: 1.0, mass: 1_000_000.0, radius: 50.0, speed_fraction: 0.0, mode: MovementMode::Stop,
        };
        let meta = SlimItemMeta { group_id: 25, category_id: 6, owner_id: id, ..Default::default() };
        let _ = sys.spawn_ball_with_meta(ball, CombatState::default(), meta).await;
    }

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, sid, tid) in [(t_pilot, titan, 11567u32), (v_pilot, victim, 670u32)] {
            let mut c_rec = mk_char(snap, cid, cid as u64, 1_000_002, 60003760, sid);
            c_rec.solar_system_id = sys_id;
            snap.characters.insert(cid, c_rec);
            snap.items.insert(sid, InventoryItemRecord {
                item_id: sid, type_id: tid, owner_id: cid, location_id: sys_id as i64,
                flag: InventoryFlag::None, quantity: 1, singleton: true, ..Default::default()
            });
        }
        snap.items.insert(77_300_004, InventoryItemRecord {
            item_id: 77_300_004, type_id: 16274, owner_id: t_pilot, location_id: titan,
            flag: InventoryFlag::SpecializedFuelBay, quantity: 1, singleton: false, ..Default::default()
        });
    });

    let fm = FittedModule {
        item_id: mod_id, type_id: phen_tid, flag_id: InventoryFlag::HiSlot0 as u16, state: ModuleState::Online,
        charge_type_id: None, charge_quantity: 0, damage_hp: 0.0, max_hp: 40.0, dynamic_attribute_overrides: HashMap::new(),
    };
    let mut mod_st = DogmaItemState {
        item_id: mod_id, type_id: phen_tid, group_id: None, category_id: None,
        base_attributes: HashMap::new(), modifiers: Vec::new(), skill_levels: HashMap::new(),
    };
    for (aid, v) in [(713, 16274.0), (714, 500.0), (2468, 9901.0), (2469, 25.0)] { mod_st.base_attributes.insert(aid, v); }
    let mut mod_ty = shared_sde().types.get(&587).unwrap().clone();
    mod_ty.type_id = phen_tid;
    mod_ty.group_id = 1815;
    mod_ty.category_id = 7;
    mod_ty.name = "PhenomenaGen".into();
    mod_ty.effect_ids = vec![6753];
    mod_ty.default_attributes.insert(713, 16274.0);
    mod_ty.default_attributes.insert(714, 500.0);
    let kw = HashMap::new();

    let err = super::inventory_fitting::fitting_ewar_capital::prepare_ewar_and_capital_module(
        &ctx, &sys, sys_id, t_pilot, titan, 30, mod_id, &fm, &mod_ty, &mod_st, &fit, None, false, false, false, &kw,
    ).await.unwrap().err().unwrap();
    assert_eq!(err.code, "InsufficientFuel");

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(77_300_004, InventoryItemRecord {
            item_id: 77_300_004, type_id: 16274, owner_id: t_pilot, location_id: titan,
            flag: InventoryFlag::SpecializedFuelBay, quantity: 1000, singleton: false, ..Default::default()
        });
    });
    for _ in 0..2 {
        let prep = super::inventory_fitting::fitting_ewar_capital::prepare_ewar_and_capital_module(
            &ctx, &sys, sys_id, t_pilot, titan, 30, mod_id, &fm, &mod_ty, &mod_st, &fit, None, false, false, false, &kw,
        ).await.expect("phenomena prep").expect("phenomena ok");
        super::inventory_fitting::fitting_ewar_capital::commit_post_cycle_activation_effects(
            &ctx, &sys, t_pilot, titan, mod_id, &fm, &mod_ty, &mod_st, None, prep.deferred_post_cycle,
        ).await.expect("phenomena commit");
    }
    ctx.db.with_snapshot(|snap| { assert!(snap.items[&victim].dynamic_attributes.is_empty()); });
    assert!(crate::router::binding::binding_helpers::get_aggregated_ship_dbuffs(&ctx, victim, ctx.now_unix_secs()).contains_key(&9901));
}

#[test]
fn r6_t3_06_mission_delivery_rejects_contract_locked_and_borrowed_courier_items() {
    let mut snap = WorldStateSnapshot::default();
    let (ch, st, mid) = (90_500_050, 60003760, 404);
    for (id, qty) in [(77_500_001, 1000), (77_500_002, 1000)] {
        snap.items.insert(id, InventoryItemRecord {
            item_id: id, type_id: 34, owner_id: ch, location_id: st, flag: InventoryFlag::Hangar, quantity: qty, singleton: false, ..Default::default()
        });
    }
    snap.contracts.insert(99_001, ContractRecord {
        contract_id: 99_001, issuer_id: ch, contract_type: "ItemExchange".into(), status: "Outstanding".into(), item_ids: vec![77_500_001], ..Default::default()
    });
    snap.item_custom_names.insert(77_500_002, format!("courier_cargo:{ch}:999"));

    let err = super::agents_mission_delivery::verify_and_consume_mission_delivery_items(
        &mut snap, ch, mid, 34, 500, false, false, Some(st), Some(st), None, None, None, false,
    ).unwrap_err();
    assert_eq!(err.code, "MissionIncomplete");
    assert_eq!(snap.items[&77_500_001].quantity, 1000);
    assert_eq!(snap.items[&77_500_002].quantity, 1000);

    snap.items.insert(77_500_003, InventoryItemRecord {
        item_id: 77_500_003, type_id: 34, owner_id: ch, location_id: st, flag: InventoryFlag::Hangar, quantity: 500, singleton: false, ..Default::default()
    });
    super::agents_mission_delivery::verify_and_consume_mission_delivery_items(
        &mut snap, ch, mid, 34, 500, false, false, Some(st), Some(st), None, None, None, false,
    ).unwrap();
    assert!(!snap.items.contains_key(&77_500_003));
    assert_eq!(snap.items[&77_500_001].quantity, 1000);
    assert_eq!(snap.items[&77_500_002].quantity, 1000);
}
