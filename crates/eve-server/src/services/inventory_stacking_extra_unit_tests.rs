//! Extra unit and mutation-killing tests for `services::inventory_stacking`
//! covering `MultiMerge` validation rejections, `StackAll` ship/station flag defaults,
//! `handle_multi_add` hold capacity & role/rig/courier/weapons-timer guards,
//! `evaluate_space_wreck_or_jetcan_loot` corp/criminal/abandoned rules, and `handle_list` range/role checks.

#![forbid(unsafe_code)]

use crate::router::{context::BoundObjectEntry, ServerContext};
use crate::services::inventory_fitting::fitting_containers_ships::set_container_password_snap;
use crate::services::inventory_stacking::{
    despawn_empty_jetcan_if_needed, evaluate_space_wreck_or_jetcan_loot, handle_list,
    handle_list_by_flags, handle_multi_add, handle_stack_ops,
};
use eve_db::{
    CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents, VirtualServerClock,
    WorldRepository,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn make_ctx() -> ServerContext {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx
}

fn seed_char(
    ctx: &ServerContext,
    char_id: i64,
    corp_id: i64,
    station_id: Option<i64>,
    sys_id: u32,
    ship_id: i64,
) -> SessionState {
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().unwrap();
        ch.character_id = char_id;
        ch.user_id = char_id as u64;
        ch.name = format!("StackPilot {char_id}");
        ch.corporation_id = corp_id;
        ch.station_id = station_id;
        ch.structure_id = None;
        ch.solar_system_id = sys_id;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
    });
    let _ = ctx.db.acquire_online_lock(
        char_id as u64,
        char_id as u64,
        Some(char_id),
        true,
        ctx.now_unix_secs(),
    );
    SessionState {
        user_id: Some(char_id as u64),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        station_id,
        structure_id: None,
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    }
}

fn bound_inv(object_id: i64, char_id: i64) -> BoundObjectEntry {
    BoundObjectEntry {
        bound_id: 20_001,
        session_id: 1,
        user_id: char_id as u64,
        character_id: char_id,
        service: "invbroker".into(),
        object_id,
        oid_str: format!("N=20001:{object_id}"),
        ref_id: 1,
        is_simulated_stub: false,
    }
}

fn put_item(
    ctx: &ServerContext,
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id,
                owner_id,
                location_id,
                flag,
                quantity,
                singleton,
                ..Default::default()
            },
        );
    });
}

#[test]
fn multi_merge_all_error_guards_and_in_space_stack_all() {
    let ctx = make_ctx();
    let char_id = 93_000_001;
    let corp_id = 98_000_010;
    let station_id = 60_003_760;
    let ship_id = 1_100_000_001;
    let mut sess = seed_char(&ctx, char_id, corp_id, Some(station_id), 30_000_142, ship_id);
    let kw = HashMap::new();

    let s1 = 1_100_000_010;
    let s2 = 1_100_000_011;
    let s_other_owner = 1_100_000_012;
    let s_diff_type = 1_100_000_013;
    let s_singleton = 1_100_000_014;
    let s_mutated = 1_100_000_015;
    let s_locked = 1_100_000_016;
    let s_courier = 1_100_000_017;

    put_item(&ctx, ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, s1, 34, char_id, station_id, InventoryFlag::Hangar, 100, false);
    put_item(&ctx, s2, 34, char_id, station_id, InventoryFlag::Hangar, 50, false);
    put_item(&ctx, s_other_owner, 34, char_id + 1, station_id, InventoryFlag::Hangar, 50, false);
    put_item(&ctx, s_diff_type, 35, char_id, station_id, InventoryFlag::Hangar, 50, false);
    put_item(&ctx, s_singleton, 34, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, s_mutated, 34, char_id, station_id, InventoryFlag::Hangar, 10, false);
    put_item(&ctx, s_locked, 34, char_id, station_id, InventoryFlag::Locked, 10, false);
    put_item(&ctx, s_courier, 34, char_id, station_id, InventoryFlag::Hangar, 10, false);

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&s_mutated).unwrap().dynamic_attributes.insert(1, 2.0);
        snap.item_custom_names.insert(s_courier, "courier_cargo:99".into());
    });

    // Empty MultiMerge args -> StackFailed
    assert_eq!(
        handle_stack_ops(&ctx, &mut sess, None, "invbroker", "MultiMerge", &[], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "StackFailed"
    );

    // Self-merge, missing item, ownership mismatch, type mismatch, singleton, mutated, locked, courier, bad qty
    for (src, dst, qty_opt) in [
        (s1, s1, None),
        (9_999_999, s1, None),
        (s1, 9_999_999, None),
        (s_other_owner, s1, None),
        (s_diff_type, s1, None),
        (s_singleton, s1, None),
        (s_mutated, s1, None),
        (s_locked, s1, None),
        (s_courier, s1, None),
        (s2, s1, Some(0)),
        (s2, s1, Some(999)),
    ] {
        let args = if let Some(q) = qty_opt {
            vec![PyRep::Integer(dst), PyRep::Integer(src), PyRep::Integer(q)]
        } else {
            vec![PyRep::Integer(dst), PyRep::Integer(src)]
        };
        let err = handle_stack_ops(&ctx, &mut sess, None, "invbroker", "MultiMerge", &args, &kw)
            .unwrap()
            .unwrap_err();
        assert_eq!(err.code, "StackFailed");
    }

    // Integer form `[dst_id, src_id, qty]` valid partial merge
    let ok_merge = handle_stack_ops(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "MultiMerge",
        &[PyRep::Integer(s1), PyRep::Integer(s2), PyRep::Integer(20)],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(ok_merge.dict_get("quantity"), Some(&PyRep::Integer(120)));

    // StackAll without any location -> InvalidLocation
    let mut no_loc_sess = sess.clone();
    no_loc_sess.station_id = None;
    no_loc_sess.ship_id = None;
    assert_eq!(
        handle_stack_ops(&ctx, &mut no_loc_sess, None, "invbroker", "StackAll", &[], &kw)
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidLocation"
    );

    // StackAll in space defaults to Cargo flag on active ship
    let c1 = 1_100_000_020;
    let c2 = 1_100_000_021;
    put_item(&ctx, c1, 34, char_id, ship_id, InventoryFlag::Cargo, 30, false);
    put_item(&ctx, c2, 34, char_id, ship_id, InventoryFlag::Cargo, 45, false);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ship) = snap.items.get_mut(&ship_id) {
            ship.location_id = 30_000_142;
            ship.flag = InventoryFlag::None;
        }
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
        }
    });
    sess.station_id = None;
    let ship_stack = handle_stack_ops(&ctx, &mut sess, None, "invbroker", "StackAll", &[], &kw)
        .unwrap()
        .unwrap();
    assert_eq!(ship_stack.dict_get("flagID"), Some(&PyRep::Integer(InventoryFlag::Cargo as i64)));
    assert_eq!(ship_stack.dict_get("mergedCount"), Some(&PyRep::Integer(1)));
}

#[tokio::test]
async fn multi_add_capacity_rig_locked_courier_corp_role_and_in_space_unfit_guards() {
    let ctx = make_ctx();
    let char_id = 93_000_002;
    let corp_id = 98_000_020;
    let station_id = 60_003_760;
    let ship_id = 1_100_000_100;
    let mut sess = seed_char(&ctx, char_id, corp_id, Some(station_id), 30_000_142, ship_id);
    let kw = HashMap::new();

    put_item(&ctx, ship_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);

    // Empty item list returns movedCount 0
    let empty_res = handle_multi_add(&ctx, &mut sess, None, &[PyRep::List(vec![])], &kw)
        .await
        .unwrap();
    assert_eq!(empty_res.dict_get("movedCount"), Some(&PyRep::Integer(0)));

    // Moving active ship -> CannotMoveActiveShip
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(ship_id), PyRep::Integer(station_id), PyRep::Integer(4)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotMoveActiveShip"
    );

    // Fitted rig (flag 92) -> CannotUnfitRig
    let rig_id = 1_100_000_101;
    put_item(&ctx, rig_id, 34, char_id, ship_id, InventoryFlag::RigSlot0, 1, true);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(rig_id), PyRep::Integer(station_id), PyRep::Integer(4)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotUnfitRig"
    );

    // Locked item -> ItemLocked
    let locked_id = 1_100_000_102;
    put_item(&ctx, locked_id, 34, char_id, station_id, InventoryFlag::Locked, 10, false);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(locked_id), PyRep::Integer(ship_id), PyRep::Integer(5)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "ItemLocked"
    );

    // Courier cargo into corp hangar division (flag 116) -> CannotDeliverCourierCargo
    let courier_id = 1_100_000_103;
    put_item(&ctx, courier_id, 34, char_id, station_id, InventoryFlag::Hangar, 1, false);
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_custom_names.insert(courier_id, "courier_cargo:1".into());
    });
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(courier_id), PyRep::Integer(station_id), PyRep::Integer(116)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotDeliverCourierCargo"
    );

    // Taking from corp division 116 without take role -> CorpRoleDenied
    let corp_item_id = 1_100_000_104;
    put_item(&ctx, corp_item_id, 34, corp_id, station_id, InventoryFlag::CorpSAG1, 10, false);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "Test Corp".into();
                __corp.ticker = "TSTC".into();
                __corp.ceo_id = char_id + 99;
                __corp.members = HashSet::from([char_id]);
                __corp.member_roles = HashMap::from([(char_id, 0)]);
                __corp.set_division_balance(1, IskCents::ZERO);
                __corp },
        );
    });
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(corp_item_id), PyRep::Integer(station_id), PyRep::Integer(4)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    // Cargo capacity exceeded on Rifter (587) -> NotEnoughCargoSpace
    let huge_ore_id = 1_100_000_105;
    put_item(&ctx, huge_ore_id, 34, char_id, station_id, InventoryFlag::Hangar, 20_000_000, false);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(huge_ore_id), PyRep::Integer(ship_id), PyRep::Integer(5)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NotEnoughCargoSpace"
    );

    // Unfitting a fitted module in space with active weapons timer -> CannotRefitWithWeaponsTimer;
    // without weapons timer and not near Mobile Depot -> CannotUnfitInSpace
    let mod_id = 1_100_000_106;
    put_item(&ctx, mod_id, 439, char_id, ship_id, InventoryFlag::MedSlot0, 1, true);
    sess.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = None;
        snap.items.get_mut(&ship_id).unwrap().location_id = 30_000_142;
        snap.items.get_mut(&ship_id).unwrap().flag = InventoryFlag::None;
    });
    ctx.crimewatch
        .write()
        .unwrap()
        .trigger_weapon_timer(char_id, ctx.now_unix_secs());
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(mod_id), PyRep::Integer(ship_id), PyRep::Integer(5)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotRefitWithWeaponsTimer"
    );

    ctx.crimewatch.write().unwrap().states.clear();
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[PyRep::Integer(mod_id), PyRep::Integer(ship_id), PyRep::Integer(5)],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotUnfitInSpace"
    );
}

#[tokio::test]
async fn list_ownership_corp_roles_range_and_loot_abandonment_rules() {
    let ctx = make_ctx();
    let char_id = 93_000_003;
    let corp_mate_id = 93_000_004;
    let corp_id = 98_000_030;
    let station_id = 60_003_760;
    let sys_id = 30_000_142;
    let ship_id = 1_100_000_200;
    let mut sess = seed_char(&ctx, char_id, corp_id, Some(station_id), sys_id, ship_id);
    let _ = seed_char(&ctx, corp_mate_id, corp_id, None, sys_id, 1_100_000_201);
    let kw = HashMap::new();

    // 1. Bound station when undocked -> BoundObjectOwnershipViolation
    sess.station_id = None;
    let wrong_bound = bound_inv(station_id, char_id);
    assert_eq!(
        handle_list(&ctx, &sess, Some(&wrong_bound), &[], &kw)
            .unwrap_err()
            .code,
        "BoundObjectOwnershipViolation"
    );
    sess.station_id = Some(station_id);

    // 2. Listing corp division 116 without query role -> CorpRoleDenied; as CEO -> succeeds
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "List Corp".into();
                __corp.ticker = "LSTC".into();
                __corp.ceo_id = corp_mate_id;
                __corp.members = HashSet::from([char_id, corp_mate_id]);
                __corp.member_roles = HashMap::from([(char_id, 0)]);
                __corp.set_division_balance(1, IskCents::ZERO);
                __corp },
        );
    });
    assert_eq!(
        handle_list_by_flags(
            &ctx,
            &sess,
            Some(&wrong_bound),
            &[PyRep::Integer(116)],
            &kw,
        )
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).unwrap().ceo_id = char_id;
    });
    assert!(
        handle_list_by_flags(
            &ctx,
            &sess,
            Some(&wrong_bound),
            &[PyRep::Integer(116)],
            &kw,
        )
        .is_ok()
    );

    // 3. Space jetcan range check in handle_list + non-empty jetcan does not despawn
    let jetcan_id = 1_100_000_210;
    let loot_id = 1_100_000_211;
    put_item(&ctx, ship_id, 587, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    put_item(&ctx, jetcan_id, 23, corp_mate_id, sys_id as i64, InventoryFlag::None, 1, true);
    put_item(&ctx, loot_id, 34, corp_mate_id, jetcan_id, InventoryFlag::Cargo, 25, false);

    // Same player corp (> 2_000_000) can loot without suspect flag
    let loot_rec = ctx.db.with_snapshot(|s| s.items[&loot_id].clone());
    assert_eq!(
        evaluate_space_wreck_or_jetcan_loot(&ctx, char_id, &loot_rec).unwrap(),
        (true, false)
    );

    // Non-empty jetcan is not despawned
    assert!(!despawn_empty_jetcan_if_needed(&ctx, Some(sys_id), jetcan_id).await);

    // Container password check in handle_list
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.get_mut(&jetcan_id).unwrap().owner_id = char_id;
    });
    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, jetcan_id, 1, "pw42", 0).unwrap();
    });
    let jet_bound = bound_inv(jetcan_id, char_id);
    assert_eq!(
        handle_list(&ctx, &sess, Some(&jet_bound), &[], &kw)
            .unwrap_err()
            .code,
        "ALSCPasswordRequired"
    );

    // Supply password via args, but caller is still docked -> NotInSameSolarSystem
    assert_eq!(
        handle_list(
            &ctx,
            &sess,
            Some(&jet_bound),
            &[PyRep::String("pw42".into())],
            &kw,
        )
        .unwrap_err()
        .code,
        "NotInSameSolarSystem"
    );

    // Undock and place jetcan at 10,000m (> 2,500m) -> OutOfRange
    sess.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(ship_id, [0.0, 0.0, 0.0]);
        snap.item_positions.insert(jetcan_id, [10_000.0, 0.0, 0.0]);
    });
    assert_eq!(
        handle_list(&ctx, &sess, Some(&jet_bound), &[], &kw)
            .unwrap_err()
            .code,
        "OutOfRange"
    );
}

#[tokio::test]
async fn ship_hold_capacity_errors_match_hold_specific_codes_for_add_and_multi_add() {
    use crate::services::inventory_fitting::{ship_hold_capacity_error, ship_hold_capacity_error_code};

    assert_eq!(ship_hold_capacity_error_code(5), "NotEnoughCargoSpace");
    assert_eq!(ship_hold_capacity_error_code(87), "NotEnoughDroneBaySpace");
    assert_eq!(ship_hold_capacity_error_code(158), "NotEnoughFighterBaySpace");
    assert_eq!(ship_hold_capacity_error_code(134), "NotEnoughSpecialBaySpace");

    let assert_hold_space_wire = |err: &eve_proto::BridgeRpcError,
                                  method: &str,
                                  expected_key: eve_proto::UserErrorKey|
     -> (f64, f64) {
        assert_eq!(err.code, expected_key.as_str());
        let (vol, avail) = match err.to_client_error("invbroker", method) {
            eve_proto::ClientError::User { key, args } if key == expected_key => {
                match args.as_slice() {
                    [(k0, PyRep::Real(v)), (k1, PyRep::Real(a))]
                        if k0 == "volume" && k1 == "available" => (*v, *a),
                    other => panic!("expected [('volume', Real), ('available', Real)], got {other:?}"),
                }
            }
            other => panic!("expected UserError::{expected_key:?}, got {other:?}"),
        };
        assert!(vol > 0.0 && avail >= 0.0 && vol > avail, "vol={vol}, avail={avail}");
        let PyRep::Tuple(parts) = err
            .to_client_error("invbroker", method)
            .to_macho_error_body(1)
        else {
            panic!("expected ErrorResponse tuple");
        };
        let PyRep::Tuple(inner) = &parts[2] else {
            panic!("expected inner tuple");
        };
        let PyRep::Bytes(raw) = &inner[0] else {
            panic!("expected marshaled bytes");
        };
        let PyRep::ObjectEx { header, .. } = eve_proto::marshal::decode(raw).expect("decode UserError") else {
            panic!("expected ObjectEx");
        };
        let PyRep::Tuple(hdr) = *header else {
            panic!("expected header tuple");
        };
        assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
        let PyRep::Tuple(u_args) = &hdr[1] else {
            panic!("expected UserError args tuple");
        };
        assert_eq!(u_args[0].as_str(), Some(expected_key.as_str()));
        let PyRep::Dict(entries) = &u_args[1] else {
            panic!("expected UserError dict");
        };
        let wire_kv: Vec<(String, f64)> = entries
            .iter()
            .map(|(k, v)| match (k.as_str(), v) {
                (Some(name), PyRep::Real(num)) => (name.to_string(), *num),
                other => panic!("expected (str, PyRep::Real), got {other:?}"),
            })
            .collect();
        assert_eq!(
            wire_kv,
            vec![("volume".to_string(), vol), ("available".to_string(), avail)]
        );
        (vol, avail)
    };

    let e = ship_hold_capacity_error(158, 1_000.0, 400.0, 800.0);
    assert_eq!(e.code, "NotEnoughFighterBaySpace");
    assert!(e.message.contains("volume=800"), "msg={}", e.message);
    assert!(e.message.contains("available=600"), "msg={}", e.message);
    assert_eq!(
        assert_hold_space_wire(&e, "Add", eve_proto::UserErrorKey::NotEnoughFighterBaySpace),
        (800.0, 600.0)
    );

    let ctx = ServerContext::new();
    let char_id = 90_000_001;
    let station_id = 60_003_760;
    let venture_id = 1_100_000_501;
    let rifter_id = 1_100_000_502;
    let thanatos_id = 1_100_000_503;
    let drone_id = 1_100_000_510;
    let ore_id = 1_100_000_511;
    let trit_id = 1_100_000_512;
    let fighter_id = 1_100_000_513;

    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            venture_id,
            InventoryItemRecord {
                item_id: venture_id,
                type_id: 32_880,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            rifter_id,
            InventoryItemRecord {
                item_id: rifter_id,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            thanatos_id,
            InventoryItemRecord {
                item_id: thanatos_id,
                type_id: 23_911,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            drone_id,
            InventoryItemRecord {
                item_id: drone_id,
                type_id: 2454,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 4, // 20 m3 > Venture 10 m3 DroneBay
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            ore_id,
            InventoryItemRecord {
                item_id: ore_id,
                type_id: 1230,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 60_000, // 6,000 m3 > Venture 5,000 m3 OreHold
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            trit_id,
            InventoryItemRecord {
                item_id: trit_id,
                type_id: 34,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 20_000, // 200 m3 > Venture 50 m3 Cargo
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            fighter_id,
            InventoryItemRecord {
                item_id: fighter_id,
                type_id: 23_055, // Templar I (1000 m3 each)
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 100, // 100,000 m3 > Thanatos FighterBay
                singleton: false,
                ..Default::default()
            },
        );
    });

    let mut sess = SessionState::new(1);
    let kw = HashMap::new();
    ctx.dispatch_rpc(
        &mut sess,
        "authentication",
        None,
        "Login",
        &[PyRep::String("demo".into()), PyRep::String("demo-secret".into())],
        &kw,
        None,
    )
    .await
    .unwrap();
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
        None,
    )
    .await
    .unwrap();

    // MultiAdd Cargo -> NotEnoughCargoSpace
    let err = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(trit_id)]),
            PyRep::Integer(venture_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "NotEnoughCargoSpace");
    assert!(err.message.contains("volume="), "msg={}", err.message);
    assert!(err.message.contains("available="), "msg={}", err.message);
    assert_hold_space_wire(&err, "MultiAdd", eve_proto::UserErrorKey::NotEnoughCargoSpace);

    // MultiAdd DroneBay on Venture -> NotEnoughDroneBaySpace
    let err = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(drone_id)]),
            PyRep::Integer(venture_id),
            PyRep::Integer(InventoryFlag::DroneBay as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "NotEnoughDroneBaySpace");
    assert_hold_space_wire(&err, "MultiAdd", eve_proto::UserErrorKey::NotEnoughDroneBaySpace);

    // MultiAdd DroneBay on Rifter (0 m3 drone bay) -> NotEnoughDroneBaySpace (not CapacityExceeded/CannotMoveIntoHold)
    let err = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(drone_id)]),
            PyRep::Integer(rifter_id),
            PyRep::Integer(InventoryFlag::DroneBay as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "NotEnoughDroneBaySpace");
    assert_hold_space_wire(&err, "MultiAdd", eve_proto::UserErrorKey::NotEnoughDroneBaySpace);

    // MultiAdd OreHold -> NotEnoughSpecialBaySpace
    let err = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(ore_id)]),
            PyRep::Integer(venture_id),
            PyRep::Integer(InventoryFlag::SpecializedOreHold as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "NotEnoughSpecialBaySpace");
    assert_hold_space_wire(&err, "MultiAdd", eve_proto::UserErrorKey::NotEnoughSpecialBaySpace);

    // Add & MultiAdd FighterBay -> NotEnoughFighterBaySpace
    let err = ctx
        .dispatch_rpc(
            &mut sess,
            "invbroker",
            None,
            "Add",
            &[
                PyRep::Integer(fighter_id),
                PyRep::Integer(thanatos_id),
                PyRep::Integer(InventoryFlag::FighterBay as i64),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "NotEnoughFighterBaySpace");
    assert_hold_space_wire(&err, "Add", eve_proto::UserErrorKey::NotEnoughFighterBaySpace);
    let err = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(fighter_id)]),
            PyRep::Integer(thanatos_id),
            PyRep::Integer(InventoryFlag::FighterBay as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, "NotEnoughFighterBaySpace");
    assert_hold_space_wire(&err, "MultiAdd", eve_proto::UserErrorKey::NotEnoughFighterBaySpace);
}

#[tokio::test]
async fn multi_add_autofit_subsystems_structure_guards_ownership_courier_and_session_fallbacks() {
    use eve_db::UpwellStructureRecord;

    let ctx = make_ctx();
    let char_id = 93_000_010;
    let foreign_char = 93_000_011;
    let zero_corp_char = 93_000_012;
    let corp_id = 98_000_040;
    let struct_npc_corp = 1_000_009;
    let station_id = 60_003_760;
    let other_station_id = 60_003_761;
    let sys_id = 30_000_142;
    let loki_id = 1_100_001_001;
    let rifter_id = 1_100_001_002;
    let struct_id = 1_100_001_050;
    let owned_struct_id = 1_100_001_051;

    let mut sess = seed_char(&ctx, char_id, corp_id, Some(station_id), sys_id, loki_id);
    let _ = seed_char(&ctx, foreign_char, corp_id + 1, Some(station_id), sys_id, 1_100_001_003);
    let mut sess_zero = seed_char(&ctx, zero_corp_char, 0, Some(station_id), sys_id, 1_100_001_004);
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "MultiAdd Corp".into();
        corp.ticker = "MAD".into();
        corp.ceo_id = char_id;
        corp.members = HashSet::from([char_id]);
        corp.member_roles = HashMap::from([(char_id, u64::MAX)]);
        snap.corporations.insert(corp_id, corp);

        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: struct_npc_corp,
                solar_system_id: sys_id,
                name: "NPC Astrahus".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            owned_struct_id,
            UpwellStructureRecord {
                structure_id: owned_struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Owned Astrahus (No Fitting)".into(),
                position: [1_000_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
    });

    // Items setup
    let subsys_id = 1_100_001_010; // 45607 (category 32 Subsystem)
    let mod_id = 1_100_001_011;    // 492 (category 7 Module)
    let spare_mod = 1_100_001_012; // 492 (category 7 Module for Rifter unfit test)
    let trit_id = 1_100_001_013;   // 34 (category 4 non-fittable)
    let fuel_to_struct = 1_100_001_014; // 16273 Liquid Ozone
    let personal_ore = 1_100_001_015;
    let struct_hi_mod = 1_100_001_016;
    let struct_svc_mod = 1_100_001_017;
    let courier_id = 1_100_001_018;
    let foreign_cont = 1_100_001_019;
    let unowned_item = 1_100_001_020;
    let remote_item = 1_100_001_021;
    let jetcan_id = 1_100_001_022;
    let jetcan_loot = 1_100_001_023;
    let same_loc_trit = 1_100_001_024;
    let space_ship_id = 1_100_001_025;
    let corp_fuel_src = 1_100_001_026;

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2; // Omega so T3C subsystem skill (30551) is not Alpha-capped to 0
        }
        let skills = snap.skills.entry(char_id).or_default();
        for tid in [45607_u32, 492_u32] {
            for (skill_tid, lvl) in ctx.sde.required_skills_for_type(tid) {
                skills.insert(
                    skill_tid,
                    eve_db::TrainedSkillRecord {
                        type_id: skill_tid,
                        level: lvl,
                        skill_points: 256_000.0,
                    },
                );
            }
        }
    });
    put_item(&ctx, loki_id, 29990, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, rifter_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, subsys_id, 45607, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, mod_id, 492, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, spare_mod, 492, char_id, rifter_id, InventoryFlag::HiSlot0, 1, true);
    put_item(&ctx, trit_id, 34, char_id, station_id, InventoryFlag::Hangar, 5, false);
    put_item(&ctx, fuel_to_struct, 16273, char_id, loki_id, InventoryFlag::Cargo, 10, false);
    put_item(&ctx, personal_ore, 34, char_id, station_id, InventoryFlag::Hangar, 5, false);
    put_item(&ctx, struct_hi_mod, 492, corp_id, owned_struct_id, InventoryFlag::HiSlot0, 1, true);
    put_item(&ctx, struct_svc_mod, 492, corp_id, owned_struct_id, InventoryFlag::ServiceSlot0, 1, true);
    put_item(&ctx, courier_id, 34, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, foreign_cont, 23, foreign_char, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, unowned_item, 34, 0, station_id, InventoryFlag::Hangar, 1, false);
    put_item(&ctx, remote_item, 34, char_id, other_station_id, InventoryFlag::Hangar, 1, false);
    put_item(&ctx, same_loc_trit, 34, char_id, station_id, InventoryFlag::Hangar, 3, false);
    put_item(&ctx, corp_fuel_src, 16273, corp_id, owned_struct_id, InventoryFlag::StructureFuel, 5, false);
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_custom_names.insert(courier_id, "courier_cargo:55".into());
    });

    // 1. Auto-fit without explicit flag: Subsystem (category 32) & Module (category 7) auto-fit; non-fittable (Tritanium) goes to Cargo
    let sub_fit = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[PyRep::List(vec![PyRep::Integer(subsys_id)]), PyRep::Integer(loki_id)],
        &kw,
    )
    .await
    .expect("auto-fit subsystem");
    assert_eq!(sub_fit.dict_get("movedCount"), Some(&PyRep::Integer(1)));
    let mod_fit = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[PyRep::List(vec![PyRep::Integer(mod_id)]), PyRep::Integer(loki_id)],
        &kw,
    )
    .await
    .expect("auto-fit module onto loki");
    assert_eq!(mod_fit.dict_get("movedCount"), Some(&PyRep::Integer(1)));
    let cargo_trit = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[PyRep::List(vec![PyRep::Integer(trit_id)]), PyRep::Integer(loki_id)],
        &kw,
    )
    .await
    .expect("non-fittable moves to Cargo with no flag");
    assert_eq!(cargo_trit.dict_get("movedCount"), Some(&PyRep::Integer(1)));
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&trit_id].flag), InventoryFlag::Cargo);

    // 2. Unfitting subsystem while Loki has high-slot module -> SubsystemHasFittedModules (kills all 19 validate_multi_add_in_snap FnValues)
    let sub_err = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(subsys_id)]),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &kw,
    )
    .await
    .unwrap_err();
    assert_eq!(sub_err.code, "SubsystemHasFittedModules");

    // Unfitting spare_mod from Rifter to Hangar while docked succeeds
    let mod_unfit = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(spare_mod)]),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &kw,
    )
    .await
    .expect("docked unfit succeeds");
    assert_eq!(mod_unfit.dict_get("movedCount"), Some(&PyRep::Integer(1)));

    // 3. New owner rules:
    // Moving personal_ore into CorpSAG1 (flag 116) -> owner becomes caller corp_id
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(personal_ore)]),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::CorpSAG1 as i64),
        ],
        &kw,
    )
    .await
    .expect("move into CorpSAG1");
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&personal_ore].owner_id), corp_id);

    // Moving personal item (same_loc_trit) to Hangar (4) when caller_corp_id > 0 keeps char_id (kills &&->|| on L351)
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(same_loc_trit)]),
            PyRep::Integer(loki_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("move to personal cargo");
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&same_loc_trit].owner_id), char_id);

    // 4. Courier cargo to foreign container (flag 5, NOT 116..=122) -> CannotDeliverCourierCargo;
    // to own loki Cargo (flag 5, !foreign_dest) -> succeeds
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(courier_id)]),
                PyRep::Integer(foreign_cont),
                PyRep::Integer(InventoryFlag::Cargo as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CannotDeliverCourierCargo"
    );
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(courier_id)]),
            PyRep::Integer(loki_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("courier cargo allowed in own ship cargo");

    // 5. Unowned item (owner 0) moved by zero-corp char (corp_id == 0) -> ItemOwnershipViolation (not CorpRoleDenied)
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess_zero,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(unowned_item)]),
                PyRep::Integer(station_id),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "ItemOwnershipViolation"
    );

    // Non-colocated remote item -> ItemOwnershipViolation
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(remote_item)]),
                PyRep::Integer(station_id),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "ItemOwnershipViolation"
    );

    // Structure fitted modules / services -> InvalidLocation ("Structure modules must be unfitted individually")
    sess.station_id = None;
    sess.structure_id = Some(owned_struct_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = None;
        snap.characters.get_mut(&char_id).unwrap().structure_id = Some(owned_struct_id);
    });
    for mod_in_struct in [struct_hi_mod, struct_svc_mod] {
        assert_eq!(
            handle_multi_add(
                &ctx,
                &mut sess,
                None,
                &[
                    PyRep::List(vec![PyRep::Integer(mod_in_struct)]),
                    PyRep::Integer(owned_struct_id),
                    PyRep::Integer(InventoryFlag::Hangar as i64),
                ],
                &kw,
            )
            .await
            .unwrap_err()
            .code,
            "InvalidLocation"
        );
    }

    // Docked at Upwell structure WITHOUT Fitting Service: unfitting a ship module (`mod_id` on Loki) is rejected
    assert!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(mod_id)]),
                PyRep::Integer(owned_struct_id),
                PyRep::Integer(InventoryFlag::Hangar as i64),
            ],
            &kw,
        )
        .await
        .is_err()
    );

    // Undocked structure fuel deposit & withdrawal + session ch_dock / ch_sys / caller_ship_id fallbacks + jetcan despawn on old_loc != new_loc
    sess.structure_id = None;
    sess.station_id = None;
    sess.ship_id = None; // tests caller_ship_id fallback to ch.active_ship_id!
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        // Stale ch.station_id with session.station_id == None tests ch_dock == 0 override;
        // ch.solar_system_id == 0 tests ch_sys fallback to session.solar_system_id!
        ch.station_id = Some(station_id);
        ch.structure_id = None;
        ch.solar_system_id = 0;
        ch.active_ship_id = space_ship_id;
        snap.items.insert(
            space_ship_id,
            InventoryItemRecord {
                item_id: space_ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        // Move loki_id item into space_ship_id cargo fuel source & put ship within 5km of NPC struct_id at [0,0,0]
        snap.items.get_mut(&fuel_to_struct).unwrap().location_id = space_ship_id;
        snap.item_positions.insert(space_ship_id, [100.0, 0.0, 0.0]);
    });
    // Deposit fuel_to_struct -> NPC struct_id owner becomes struct_npc_corp
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(fuel_to_struct)]),
            PyRep::Integer(struct_id),
            PyRep::Integer(InventoryFlag::StructureFuel as i64),
        ],
        &kw,
    )
    .await
    .expect("deposit fuel to nearby NPC structure");
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&fuel_to_struct].owner_id), struct_npc_corp);

    // Now move space_ship_id near owned_struct_id at [1_000_000, 0, 0] and withdraw corp fuel (src_is_struct_fuel == true)
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(space_ship_id, [1_000_100.0, 0.0, 0.0]);
        // Revoke HangarCanTake1 while keeping StarbaseOperator/Director via corp role? No, CEO bypasses both;
        // set non-CEO member_roles = StarbaseOperator only (not HangarCanTake1)!
        let corp = snap.corporations.get_mut(&corp_id).unwrap();
        corp.ceo_id = foreign_char;
        corp.member_roles.insert(char_id, eve_db::corp_roles::ROLE_STARBASE_OPERATOR);
    });
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(corp_fuel_src)]),
            PyRep::Integer(space_ship_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("withdraw structure fuel with fuel-only role (src_is_struct_fuel bypasses hangar take role)");
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&corp_fuel_src].owner_id), char_id);

    // Looting last item from space jetcan (`old_loc != new_loc`) despawns empty jetcan
    sess.ship_id = Some(space_ship_id);
    put_item(&ctx, jetcan_id, 23, char_id, sys_id as i64, InventoryFlag::None, 1, true);
    put_item(&ctx, jetcan_loot, 34, char_id, jetcan_id, InventoryFlag::Cargo, 4, false);
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(jetcan_id, [1_000_200.0, 0.0, 0.0]);
    });
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(jetcan_loot)]),
            PyRep::Integer(space_ship_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("loot last item from jetcan");
    assert!(ctx.db.with_snapshot(|s| !s.items.contains_key(&jetcan_id)));
}

#[tokio::test]
async fn multi_add_multi_item_volume_exact_bounds_across_holds_containers_sma_and_fleet_hangar() {
    let mut sde = (*shared_sde()).clone();
    let ship_tid = 999_201_u32;
    let cont_tid = 999_202_u32;
    let ore_tid = 999_203_u32;
    let cargo_tid = 999_204_u32;
    let hull_tid = 999_205_u32;

    let mut ship_t = sde.types[&587].clone();
    ship_t.type_id = ship_tid;
    ship_t.capacity = 50.0; // Cargo cap = 50.0
    ship_t.default_attributes.insert(1556, 50.0); // Ore Hold cap = 50.0
    ship_t.default_attributes.insert(908, 100.0); // SMA cap = 100.0
    ship_t.default_attributes.insert(912, 50.0);  // Fleet Hangar cap = 50.0
    sde.types.insert(ship_tid, ship_t);

    let mut cont_t = sde.types[&17366].clone();
    cont_t.type_id = cont_tid;
    cont_t.group_id = 12;
    cont_t.category_id = 2;
    cont_t.capacity = 50.0;
    sde.types.insert(cont_tid, cont_t);

    let mut ore_t = sde.types[&1230].clone();
    ore_t.type_id = ore_tid;
    ore_t.category_id = 25;
    ore_t.volume = 10.0;
    sde.types.insert(ore_tid, ore_t);

    let mut cargo_t = sde.types[&34].clone();
    cargo_t.type_id = cargo_tid;
    cargo_t.category_id = 4;
    cargo_t.volume = 10.0;
    sde.types.insert(cargo_tid, cargo_t);

    let mut hull_t = sde.types[&587].clone();
    hull_t.type_id = hull_tid;
    hull_t.category_id = 6;
    hull_t.volume = 40.0;
    sde.types.insert(hull_tid, hull_t);

    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));

    let char_id = 93_000_020;
    let station_id = 60_003_760;
    let sys_id = 30_000_142;
    let carrier_id = 1_100_002_001;
    let rifter_id = 1_100_002_002;
    let cont_id = 1_100_002_003;
    let mut sess = seed_char(&ctx, char_id, 98_000_050, Some(station_id), sys_id, carrier_id);
    let kw = HashMap::new();

    put_item(&ctx, carrier_id, ship_tid, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, rifter_id, 587, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, cont_id, cont_tid, char_id, station_id, InventoryFlag::Hangar, 1, true);

    // 1. Invalid item type for SpecializedOreHold (Tritanium/cargo_tid cat 4) -> InvalidItemTypeForHold
    let bad_ore_cargo = 1_100_002_010;
    put_item(&ctx, bad_ore_cargo, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 1, false);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(bad_ore_cargo)]),
                PyRep::Integer(carrier_id),
                PyRep::Integer(InventoryFlag::SpecializedOreHold as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidItemTypeForHold"
    );

    // Rifter OreHold capacity == 0.0 -> NotEnoughSpecialBaySpace
    let test_ore = 1_100_002_011;
    put_item(&ctx, test_ore, ore_tid, char_id, station_id, InventoryFlag::Hangar, 1, false);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(test_ore)]),
                PyRep::Integer(rifter_id),
                PyRep::Integer(InventoryFlag::SpecializedOreHold as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NotEnoughSpecialBaySpace"
    );

    // 2. Ship Hold (Cargo flag 5, cap 50.0 m3): pre-existing qty 2 (20 m3) + unrelated flag item (qty 5 in DroneBay);
    // batch [qty 2 (20 m3), qty 2 (20 m3)] individually fit (20+20=40 <= 50), combined overflow (20+40=60 > 50);
    // exact batch [qty 2 (20 m3), qty 1 (10 m3)] -> 20+30 = 50.0 == 50.0 succeeds; re-moving both items tests !item_ids.contains!
    let c_existing = 1_100_002_020;
    let c_b1 = 1_100_002_021;
    let c_b2 = 1_100_002_022;
    let c_b_ok = 1_100_002_023;
    let c_other_flag = 1_100_002_024;
    put_item(&ctx, c_existing, cargo_tid, char_id, carrier_id, InventoryFlag::Cargo, 2, false);
    put_item(&ctx, c_other_flag, 2454, char_id, carrier_id, InventoryFlag::DroneBay, 1, false);
    put_item(&ctx, c_b1, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, c_b2, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, c_b_ok, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 1, false);

    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(c_b1), PyRep::Integer(c_b2)]),
                PyRep::Integer(carrier_id),
                PyRep::Integer(InventoryFlag::Cargo as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NotEnoughCargoSpace"
    );
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(c_b1), PyRep::Integer(c_b_ok)]),
            PyRep::Integer(carrier_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("exact 50.0 == 50.0 ship cargo batch");
    // Re-add c_existing + c_b1 (40 m3 total out of 50) already inside Cargo -> succeeds only if !item_ids.contains excludes them from used_vol
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(c_existing), PyRep::Integer(c_b1)]),
            PyRep::Integer(carrier_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("!item_ids.contains excludes items being moved within same cargo");

    // 3. Container (`cont_tid`, cap 50.0 m3): pre-existing qty 2 (20 m3), batch [qty 2, qty 2] fails; [qty 2, qty 1] succeeds; self re-add excludes item_ids
    let k_existing = 1_100_002_030;
    let k_b1 = 1_100_002_031;
    let k_b2 = 1_100_002_032;
    let k_b_ok = 1_100_002_033;
    put_item(&ctx, k_existing, cargo_tid, char_id, cont_id, InventoryFlag::Cargo, 2, false);
    put_item(&ctx, k_b1, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, k_b2, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, k_b_ok, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 1, false);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(k_b1), PyRep::Integer(k_b2)]),
                PyRep::Integer(cont_id),
                PyRep::Integer(InventoryFlag::Cargo as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "CapacityExceeded"
    );
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(k_b1), PyRep::Integer(k_b_ok)]),
            PyRep::Integer(cont_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("exact 50.0 == 50.0 container batch");
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(k_existing), PyRep::Integer(k_b1)]),
            PyRep::Integer(cont_id),
            PyRep::Integer(InventoryFlag::Cargo as i64),
        ],
        &kw,
    )
    .await
    .expect("!item_ids.contains in container");

    // 4. Ship Maintenance Bay (flag 90, cap 100.0 m3): pre-existing hull (40 m3) in flag 138 (`SpecializedShipHold`),
    // batch [hull_1 (40 m3), hull_2 (40 m3)] fails (40 + 80 = 120 > 100) while [hull_1 (40), hull_3 (20? use 40+40=80)] fits, and exact [hull_1, existing_in_90] self-move passes!
    let s_138 = 1_100_002_040;
    let s_h1 = 1_100_002_041;
    let s_h2 = 1_100_002_042;
    put_item(&ctx, s_138, hull_tid, char_id, carrier_id, InventoryFlag::SpecializedShipHold, 1, true);
    put_item(&ctx, s_h1, hull_tid, char_id, station_id, InventoryFlag::Hangar, 1, true);
    put_item(&ctx, s_h2, hull_tid, char_id, station_id, InventoryFlag::Hangar, 1, true);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(s_h1), PyRep::Integer(s_h2)]),
                PyRep::Integer(carrier_id),
                PyRep::Integer(InventoryFlag::ShipHangar as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NotEnoughSpecialBaySpace"
    );
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(s_h1)]),
            PyRep::Integer(carrier_id),
            PyRep::Integer(InventoryFlag::ShipHangar as i64),
        ],
        &kw,
    )
    .await
    .expect("SMA fits 40 (flag 138) + 40 (flag 90) = 80 <= 100");
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(s_138), PyRep::Integer(s_h1)]),
            PyRep::Integer(carrier_id),
            PyRep::Integer(InventoryFlag::ShipHangar as i64),
        ],
        &kw,
    )
    .await
    .expect("!item_ids.contains in SMA (80 + 80 would exceed 100)");

    // 5. Fleet Hangar (flag 155, cap 50.0 m3): pre-existing qty 2 (20 m3) in flag 155, batch [qty 2, qty 2] fails,
    // [qty 2, qty 1] succeeds (20+30 = 50.0), self re-add passes!
    let f_existing = 1_100_002_050;
    let f_b1 = 1_100_002_051;
    let f_b2 = 1_100_002_052;
    let f_b_ok = 1_100_002_053;
    put_item(&ctx, f_existing, cargo_tid, char_id, carrier_id, InventoryFlag::FleetHangar, 2, false);
    put_item(&ctx, f_b1, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, f_b2, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 2, false);
    put_item(&ctx, f_b_ok, cargo_tid, char_id, station_id, InventoryFlag::Hangar, 1, false);
    assert_eq!(
        handle_multi_add(
            &ctx,
            &mut sess,
            None,
            &[
                PyRep::List(vec![PyRep::Integer(f_b1), PyRep::Integer(f_b2)]),
                PyRep::Integer(carrier_id),
                PyRep::Integer(InventoryFlag::FleetHangar as i64),
            ],
            &kw,
        )
        .await
        .unwrap_err()
        .code,
        "NotEnoughSpecialBaySpace"
    );
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(f_b1), PyRep::Integer(f_b_ok)]),
            PyRep::Integer(carrier_id),
            PyRep::Integer(InventoryFlag::FleetHangar as i64),
        ],
        &kw,
    )
    .await
    .expect("exact 50.0 == 50.0 Fleet Hangar batch");
    handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(f_existing), PyRep::Integer(f_b1)]),
            PyRep::Integer(carrier_id),
            PyRep::Integer(InventoryFlag::FleetHangar as i64),
        ],
        &kw,
    )
    .await
    .expect("!item_ids.contains in Fleet Hangar");
}

#[test]
fn multi_merge_batch_lock_index_rejects_escrow_and_non_empty_and_commits_once() {
    let ctx = make_ctx();
    let char_id = 91_222_001;
    let corp_id = 98_222_001;
    let station_id = 60_003_760;
    let ship_id = 1_100_222_001;
    let mut sess = seed_char(&ctx, char_id, corp_id, Some(station_id), 30_000_142, ship_id);

    let dst = 1_100_222_010_i64;
    let src_a = 1_100_222_011_i64;
    let src_b = 1_100_222_012_i64;
    let src_contract = 1_100_222_013_i64;
    let src_non_empty = 1_100_222_014_i64;
    let child_in_box = 1_100_222_015_i64;

    for id in [dst, src_a, src_b, src_contract, src_non_empty] {
        put_item(&ctx, id, 34, char_id, station_id, InventoryFlag::Hangar, 10, false);
    }
    put_item(&ctx, child_in_box, 34, char_id, src_non_empty, InventoryFlag::Cargo, 1, false);
    ctx.db.with_mut_snapshot(|snap| {
        snap.contracts.insert(
            990_001,
            eve_db::ContractRecord {
                contract_id: 990_001,
                issuer_id: char_id,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                start_station_id: station_id,
                end_station_id: station_id,
                item_ids: vec![src_contract],
                ..Default::default()
            },
        );
    });

    let kw = HashMap::new();
    let commits_before = ctx.db.tx_commit_count();
    for bad_src in [src_contract, src_non_empty] {
        let err = handle_stack_ops(
            &ctx,
            &mut sess,
            None,
            "invbroker",
            "MultiMerge",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(bad_src),
                PyRep::Integer(dst),
            ])])],
            &kw,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "StackFailed");
    }
    assert_eq!(ctx.db.tx_commit_count(), commits_before);

    let ok = handle_stack_ops(
        &ctx,
        &mut sess,
        None,
        "invbroker",
        "MultiMerge",
        &[PyRep::List(vec![
            PyRep::Tuple(vec![PyRep::Integer(src_a), PyRep::Integer(dst)]),
            PyRep::Tuple(vec![PyRep::Integer(src_b), PyRep::Integer(dst)]),
        ])],
        &kw,
    )
    .unwrap()
    .unwrap();
    assert_eq!(ctx.db.tx_commit_count(), commits_before + 1);
    assert_eq!(ok.dict_get("quantity"), Some(&PyRep::Integer(30)));
    assert_eq!(ok.dict_get("mergedCount"), Some(&PyRep::Integer(2)));
}

#[tokio::test]
async fn cold_system_station_multi_unfit_and_empty_jetcan_despawn_do_not_spawn_system() {
    let ctx = make_ctx();
    let char_id = 91_542_001_i64;
    let corp_id = 98_542_001_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_100_542_100_i64;
    let mod_id = 1_100_542_101_i64;
    let jetcan_id = 1_100_542_102_i64;
    let mut sess = seed_char(&ctx, char_id, corp_id, Some(station_id), sys_id, ship_id);
    let kw = HashMap::new();

    put_item(
        &ctx,
        ship_id,
        587,
        char_id,
        station_id,
        InventoryFlag::Hangar,
        1,
        true,
    );
    put_item(
        &ctx,
        mod_id,
        484,
        char_id,
        ship_id,
        InventoryFlag::HiSlot0,
        1,
        true,
    );
    put_item(
        &ctx,
        jetcan_id,
        23,
        char_id,
        i64::from(sys_id),
        InventoryFlag::None,
        1,
        true,
    );

    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );

    let unfit_rep = handle_multi_add(
        &ctx,
        &mut sess,
        None,
        &[
            PyRep::List(vec![PyRep::Integer(mod_id)]),
            PyRep::Integer(station_id),
            PyRep::Integer(InventoryFlag::Hangar as i64),
        ],
        &kw,
    )
    .await
    .expect("station multi-unfit must succeed");
    assert_eq!(unfit_rep.dict_get("movedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        let item = &snap.items[&mod_id];
        assert_eq!(item.location_id, station_id);
        assert_eq!(item.flag, InventoryFlag::Hangar);
    });
    assert!(ctx.systems.get_handle(sys_id).is_none());

    let despawned = despawn_empty_jetcan_if_needed(&ctx, Some(sys_id), jetcan_id).await;
    assert!(despawned);
    ctx.db
        .with_snapshot(|snap| assert!(!snap.items.contains_key(&jetcan_id)));
    assert!(ctx.systems.get_handle(sys_id).is_none());
    assert_eq!(
        ctx.systems.system_lifecycle_state(sys_id),
        crate::system_actor::SystemLifecycleState::Cold
    );
}

#[test]
fn corp_hangar_stack_all_and_multimerge_enforce_take_roles_containers_offices_and_owner_isolation() {
    let ctx = make_ctx();
    let corp_id = 98_647_001_i64;
    let other_corp_id = 98_647_002_i64;
    let ceo_id = 93_647_001_i64;
    let mem_id = 93_647_002_i64;
    let excluded_id = 93_647_003_i64;
    let outsider_id = 93_647_004_i64;
    let npc_id = 93_647_005_i64;
    let station_id = 60_003_760_i64;
    let empty_station_id = 60_003_761_i64;
    let sys_id = 30_000_142_u32;
    let struct_id = 1_000_647_900_i64;
    let office_id = 1_000_647_800_i64;

    let ceo_ship = 1_100_647_001_i64;
    let mem_ship = 1_100_647_002_i64;
    let exc_ship = 1_100_647_003_i64;
    let out_ship = 1_100_647_004_i64;
    let npc_ship = 1_100_647_005_i64;

    let mut ceo_sess = seed_char(&ctx, ceo_id, corp_id, Some(station_id), sys_id, ceo_ship);
    let mut mem_sess = seed_char(&ctx, mem_id, corp_id, Some(station_id), sys_id, mem_ship);
    let mut exc_sess = seed_char(&ctx, excluded_id, corp_id, Some(station_id), sys_id, exc_ship);
    let mut out_sess = seed_char(&ctx, outsider_id, other_corp_id, Some(station_id), sys_id, out_ship);
    let mut npc_sess = seed_char(&ctx, npc_id, 1_000_009, Some(station_id), sys_id, npc_ship);

    // Forged session corp_role MUST never authorize corporation stacking/merging.
    mem_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    exc_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;

    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::new(corp_id, "StackAll Test Corp", "SATC", ceo_id);
        corp.hq_station_id = Some(station_id);
        corp.members = HashSet::from([ceo_id, mem_id]);
        corp.member_roles = HashMap::from([
            (ceo_id, eve_db::corp_roles::ROLE_DIRECTOR),
            // View-only in Div 2 + Take in Div 1 (wrong division for CorpSAG2).
            (
                mem_id,
                eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[1]
                    | eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[0],
            ),
            // Stale role on excluded character not in `corp.members`.
            (excluded_id, eve_db::corp_roles::ROLE_DIRECTOR),
        ]);
        snap.corporations.insert(corp_id, corp);

        let mut other_corp = CorporationRecord::new(other_corp_id, "Outsider Corp", "OUTC", outsider_id);
        other_corp.members = HashSet::from([outsider_id]);
        snap.corporations.insert(other_corp_id, other_corp);

        snap.upsert_corp_office(corp_id, station_id, office_id);
        snap.structures.insert(
            struct_id,
            eve_db::UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Corp Stack Fortizar".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
    });

    for (ship, owner) in [
        (ceo_ship, ceo_id),
        (mem_ship, mem_id),
        (exc_ship, excluded_id),
        (out_ship, outsider_id),
        (npc_ship, npc_id),
    ] {
        put_item(&ctx, ship, 587, owner, station_id, InventoryFlag::Hangar, 1, true);
    }
    put_item(&ctx, office_id, 27, corp_id, station_id, InventoryFlag::Hangar, 1, true);

    let (sag2_a, sag2_b, off_a, off_b, sag3_a, sag3_b, pers_a, pers_b) = (
        1_100_647_101_i64,
        1_100_647_102_i64,
        1_100_647_103_i64,
        1_100_647_104_i64,
        1_100_647_105_i64,
        1_100_647_106_i64,
        1_100_647_107_i64,
        1_100_647_108_i64,
    );
    let (corp_cont, cont_a, cont_b, st_a, st_b) = (
        1_100_647_120_i64,
        1_100_647_121_i64,
        1_100_647_122_i64,
        1_100_647_123_i64,
        1_100_647_124_i64,
    );

    put_item(&ctx, sag2_a, 34, corp_id, station_id, InventoryFlag::CorpSAG2, 100, false);
    put_item(&ctx, sag2_b, 34, corp_id, station_id, InventoryFlag::CorpSAG2, 50, false);
    put_item(&ctx, off_a, 35, corp_id, office_id, InventoryFlag::CorpSAG2, 20, false);
    put_item(&ctx, off_b, 35, corp_id, office_id, InventoryFlag::CorpSAG2, 30, false);
    put_item(&ctx, sag3_a, 36, corp_id, station_id, InventoryFlag::CorpSAG3, 40, false);
    put_item(&ctx, sag3_b, 36, corp_id, station_id, InventoryFlag::CorpSAG3, 60, false);
    put_item(&ctx, pers_a, 34, mem_id, station_id, InventoryFlag::Hangar, 11, false);
    put_item(&ctx, pers_b, 34, mem_id, station_id, InventoryFlag::Hangar, 9, false);

    put_item(&ctx, corp_cont, 17_366, corp_id, station_id, InventoryFlag::CorpSAG2, 1, true);
    put_item(&ctx, cont_a, 34, corp_id, corp_cont, InventoryFlag::Cargo, 25, false);
    put_item(&ctx, cont_b, 34, corp_id, corp_cont, InventoryFlag::Cargo, 35, false);
    put_item(&ctx, st_a, 34, corp_id, struct_id, InventoryFlag::CorpSAG2, 70, false);
    put_item(&ctx, st_b, 34, corp_id, struct_id, InventoryFlag::CorpSAG2, 80, false);

    ctx.db.with_mut_snapshot(|snap| {
        set_container_password_snap(snap, corp_cont, 1, "corpbox", 0).unwrap();
    });

    let kw = HashMap::new();
    let station_bound = bound_inv(station_id, mem_id);
    let office_bound = bound_inv(office_id, mem_id);
    let cont_bound = bound_inv(corp_cont, mem_id);

    // 1. View-only / wrong-division / NPC / excluded / outsider callers MUST fail cleanly.
    for (sess_kind, bnd, loc, flag, code) in [
        (0_u8, Some(&station_bound), station_id, InventoryFlag::CorpSAG2, "CorpRoleDenied"),
        (0_u8, Some(&office_bound), office_id, InventoryFlag::CorpSAG2, "CorpRoleDenied"),
        (1_u8, None, station_id, InventoryFlag::CorpSAG2, "CorpRoleDenied"),
        (2_u8, None, station_id, InventoryFlag::CorpSAG2, "CorpRoleDenied"),
    ] {
        let sess = match sess_kind {
            0 => &mut mem_sess,
            1 => &mut npc_sess,
            _ => &mut exc_sess,
        };
        let mut s_kw = HashMap::new();
        s_kw.insert("locationID".into(), PyRep::Integer(loc));
        let err = handle_stack_ops(
            &ctx,
            sess,
            bnd,
            "invbroker",
            "StackAll",
            &[PyRep::Integer(flag as i64)],
            &s_kw,
        )
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, code);
    }
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&sag2_a].quantity, 100);
        assert_eq!(snap.items[&sag2_b].quantity, 50);
        assert_eq!(snap.items[&off_a].quantity, 20);
        assert_eq!(snap.items[&off_b].quantity, 30);
    });

    let merge_sag2 = PyRep::List(vec![PyRep::Tuple(vec![
        PyRep::Integer(sag2_b),
        PyRep::Integer(sag2_a),
        PyRep::None,
    ])]);
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&station_bound),
            "invbroker",
            "MultiMerge",
            &[merge_sag2.clone()],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut exc_sess,
            None,
            "invbroker",
            "MultiMerge",
            &[merge_sag2.clone()],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut out_sess,
            None,
            "invbroker",
            "MultiMerge",
            &[merge_sag2.clone()],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "StackFailed"
    );

    // 2. Unmatured pending 24h grant for ROLE_HANGAR_CAN_TAKE[1] stays denied until maturity.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corp_governance
            .entry(corp_id)
            .or_default()
            .pending_role_grants
            .insert(mem_id, (eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[1], now + 3_600));
    });
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&station_bound),
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::CorpSAG2 as i64)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    ctx.advance_virtual_clock(3_601);

    // 3. Mixing personal and corporation owners in MultiMerge is ALWAYS rejected (`StackFailed`).
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&station_bound),
            "invbroker",
            "MultiMerge",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(pers_a),
                PyRep::Integer(sag2_a),
                PyRep::None,
            ])])],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "StackFailed"
    );

    // 4. Station without an office returns NoOfficeAtStation; non-division flag on office returns CorpRoleDenied.
    let mut mem_alt_sess = mem_sess.clone();
    mem_alt_sess.station_id = Some(empty_station_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&mem_id).unwrap().station_id = Some(empty_station_id);
    });
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_alt_sess,
            None,
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::CorpSAG2 as i64)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "NoOfficeAtStation"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&mem_id).unwrap().station_id = Some(station_id);
    });
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&office_bound),
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::Hangar as i64)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    // 5. Authorized member merges CorpSAG2 at station via StackAll (personal Hangar untouched).
    let stack_res = handle_stack_ops(
        &ctx,
        &mut mem_sess,
        Some(&station_bound),
        "invbroker",
        "StackAll",
        &[PyRep::Integer(InventoryFlag::CorpSAG2 as i64)],
        &kw,
    )
    .unwrap()
    .expect("authorized member StackAll in CorpSAG2 succeeds");
    assert_eq!(stack_res.dict_get("mergedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&sag2_a].quantity, 150);
        assert_eq!(snap.items[&sag2_a].owner_id, corp_id);
        assert!(!snap.items.contains_key(&sag2_b));
        assert_eq!(snap.items[&pers_a].quantity, 11);
        assert_eq!(snap.items[&pers_b].quantity, 9);
    });

    // 6. Authorized member MultiMerge (partial then full) inside corp office CorpSAG2 preserves corp owner.
    let part_merge = handle_stack_ops(
        &ctx,
        &mut mem_sess,
        Some(&office_bound),
        "invbroker",
        "MultiMerge",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(off_a),
            PyRep::Integer(off_b),
            PyRep::Integer(12),
        ])])],
        &kw,
    )
    .unwrap()
    .expect("partial MultiMerge in corp office CorpSAG2 succeeds");
    assert_eq!(part_merge.dict_get("quantity"), Some(&PyRep::Integer(42)));
    let full_merge = handle_stack_ops(
        &ctx,
        &mut mem_sess,
        Some(&office_bound),
        "invbroker",
        "MultiMerge",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(off_a),
            PyRep::Integer(off_b),
            PyRep::None,
        ])])],
        &kw,
    )
    .unwrap()
    .expect("full MultiMerge in corp office CorpSAG2 succeeds");
    assert_eq!(full_merge.dict_get("quantity"), Some(&PyRep::Integer(50)));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&off_a));
        assert_eq!(snap.items[&off_b].owner_id, corp_id);
    });

    // 7. CEO stacks CorpSAG3 at station and Upwell CorpSAG2 at owned structure.
    let ceo_station_bound = bound_inv(station_id, ceo_id);
    let ceo_stack = handle_stack_ops(
        &ctx,
        &mut ceo_sess,
        Some(&ceo_station_bound),
        "invbroker",
        "StackAll",
        &[PyRep::Integer(InventoryFlag::CorpSAG3 as i64)],
        &kw,
    )
    .unwrap()
    .expect("CEO StackAll in CorpSAG3 succeeds");
    assert_eq!(ceo_station_bound.object_id, station_id);
    assert_eq!(ceo_stack.dict_get("mergedCount"), Some(&PyRep::Integer(1)));
    assert_eq!(ctx.db.get_item(sag3_a).unwrap().quantity, 100);
    assert_eq!(ctx.db.get_item(sag3_a).unwrap().owner_id, corp_id);

    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&ceo_id).unwrap();
        ch.station_id = None;
        ch.structure_id = Some(struct_id);
    });
    ceo_sess.station_id = None;
    ceo_sess.structure_id = Some(struct_id);
    let struct_bound = bound_inv(struct_id, ceo_id);
    let struct_stack = handle_stack_ops(
        &ctx,
        &mut ceo_sess,
        Some(&struct_bound),
        "invbroker",
        "StackAll",
        &[PyRep::Integer(InventoryFlag::CorpSAG2 as i64)],
        &kw,
    )
    .unwrap()
    .expect("CEO StackAll in Upwell structure CorpSAG2 succeeds");
    assert_eq!(struct_stack.dict_get("mergedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&st_a].quantity, 150);
        assert_eq!(snap.items[&st_a].owner_id, corp_id);
        assert!(!snap.items.contains_key(&st_b));
    });

    // 8. Corp container inside CorpSAG2 requires BOTH Hangar Take 2 AND Container Take 2
    // (checked before password; both missing-password and valid-password calls return CorpRoleDenied).
    let mut pw_kw = HashMap::new();
    pw_kw.insert("password".into(), PyRep::String("corpbox".into()));

    // Has Hangar Take 2, lacks Container Take 2 -> CorpRoleDenied before password and even with valid password.
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&cont_bound),
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::Cargo as i64)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&cont_bound),
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::Cargo as i64)],
            &pw_kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&station_bound),
            "invbroker",
            "MultiMerge",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(cont_a),
                PyRep::Integer(cont_b),
                PyRep::None,
            ])])],
            &pw_kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    // Has Container Take 2 only (lacks Hangar Take 2) -> CorpRoleDenied on corp-owned container items.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corp_governance.get_mut(&corp_id).unwrap().pending_role_grants.clear();
        snap.corp_role_assignments.remove(&(corp_id, mem_id));
        snap.corporations.get_mut(&corp_id).unwrap().member_roles.insert(
            mem_id,
            eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[1],
        );
    });
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&cont_bound),
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::Cargo as i64)],
            &pw_kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&station_bound),
            "invbroker",
            "MultiMerge",
            &[PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(cont_a),
                PyRep::Integer(cont_b),
                PyRep::None,
            ])])],
            &pw_kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    // Grant BOTH Hangar Take 2 + Container Take 2: missing password -> ALSCPasswordRequired, valid password -> succeeds.
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.get_mut(&corp_id).unwrap().member_roles.insert(
            mem_id,
            eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[1]
                | eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[1],
        );
    });
    assert_eq!(
        handle_stack_ops(
            &ctx,
            &mut mem_sess,
            Some(&cont_bound),
            "invbroker",
            "StackAll",
            &[PyRep::Integer(InventoryFlag::Cargo as i64)],
            &kw,
        )
        .unwrap()
        .unwrap_err()
        .code,
        "ALSCPasswordRequired"
    );
    let cont_part = handle_stack_ops(
        &ctx,
        &mut mem_sess,
        Some(&station_bound),
        "invbroker",
        "MultiMerge",
        &[PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(cont_a),
            PyRep::Integer(cont_b),
            PyRep::Integer(10),
        ])])],
        &pw_kw,
    )
    .unwrap()
    .expect("partial MultiMerge in corp container succeeds with both take roles + pw");
    assert_eq!(cont_part.dict_get("quantity"), Some(&PyRep::Integer(45)));

    let cont_stack_ok = handle_stack_ops(
        &ctx,
        &mut mem_sess,
        Some(&cont_bound),
        "invbroker",
        "StackAll",
        &[PyRep::Integer(InventoryFlag::Cargo as i64)],
        &kw,
    )
    .unwrap()
    .expect("StackAll in unlocked corp container succeeds with both take roles");
    assert_eq!(cont_stack_ok.dict_get("mergedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&cont_a].quantity, 60);
        assert_eq!(snap.items[&cont_a].owner_id, corp_id);
        assert!(!snap.items.contains_key(&cont_b));
    });
}

#[tokio::test]
async fn despawn_empty_jetcan_emits_remove_balls_on_client_wire_1531() {
    use crate::outbound_sequencer::OutFrame;
    use crate::router::client_wire::ClientWireSession;
    use eve_db::VirtualServerClock;
    use eve_destiny::{Ball, CombatState, MovementMode};
    use glam::DVec3;
    use std::sync::Arc;

    let ctx = Arc::new(ServerContext::new());
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    crate::router::session_transition::clear_all_session_change_timers(&ctx);

    let sys_id = 30_000_142_u32;
    let st_pos = ctx.sde.stations[&60_003_760_i64].position;
    let ego_char_id = 90_000_001_i64;
    let ego_ship = 895_251_i64;
    let jetcan_id = 1_898_125_075_i64;
    let tayra_type_id = 649_u32;
    let ego_pos = st_pos + DVec3::new(500_000_000.0, 0.0, 0.0);

    let ego_corp_id = ctx.db.with_mut_snapshot(|snap| {
        let corp_id = snap
            .characters
            .get_mut(&ego_char_id)
            .map(|ch| {
                ch.active_ship_id = ego_ship;
                ch.solar_system_id = sys_id;
                ch.station_id = None;
                ch.structure_id = None;
                ch.corporation_id
            })
            .expect("seeded character");
        snap.items.insert(
            ego_ship,
            InventoryItemRecord {
                item_id: ego_ship,
                type_id: tayra_type_id,
                owner_id: ego_char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            jetcan_id,
            InventoryItemRecord {
                item_id: jetcan_id,
                type_id: 23,
                owner_id: ego_char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        corp_id
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let full_combat = CombatState {
        shield_hp: 1_000.0,
        max_shield_hp: 1_000.0,
        armor_hp: 1_000.0,
        max_armor_hp: 1_000.0,
        structure_hp: 1_000.0,
        max_structure_hp: 1_000.0,
        capacitor: 1_000.0,
        max_capacitor: 1_000.0,
        ..Default::default()
    };
    let make_ball = |id: i64, offset: DVec3| Ball {
        id,
        type_id: tayra_type_id,
        position: ego_pos + offset,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass: 1_100_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };

    sys_handle
        .spawn_ball_with_combat(make_ball(ego_ship, DVec3::ZERO), full_combat.clone())
        .await
        .unwrap();
    sys_handle.push_set_state(ego_ship).await.unwrap();
    let _ = sys_handle.drain_observer_updates(ego_ship).await;
    sys_handle.step_manual(1.0).await.unwrap();
    let _ = sys_handle.drain_observer_updates(ego_ship).await;

    let mut ego_sess = SessionState::new(15_312);
    ego_sess.user_id = Some(1);
    ego_sess.character_id = Some(ego_char_id);
    ego_sess.corporation_id = Some(ego_corp_id);
    ego_sess.solar_system_id = Some(sys_id);
    ego_sess.ship_id = Some(ego_ship);
    ego_sess.live_notify_listener = true;
    ctx.db
        .acquire_online_lock(1, ego_sess.session_id, Some(ego_char_id), true, ctx.now_unix_secs())
        .unwrap();
    ctx.sync_session(&mut ego_sess);

    let mut ego_wire = ClientWireSession::from_session(&ctx, ego_sess);
    let _ = ego_wire.drain_pending_frames();

    sys_handle
        .spawn_ball_with_combat(make_ball(jetcan_id, DVec3::new(600.0, 0.0, 0.0)), full_combat)
        .await
        .unwrap();
    let _ = sys_handle.step_manual(1.0).await.unwrap();
    let _ = ego_wire.drain_pending_frames();
    assert!(ego_wire.wire_state.materialized.contains(&jetcan_id));

    assert!(despawn_empty_jetcan_if_needed(&ctx, Some(sys_id), jetcan_id).await);
    let (notif_frames, _) = ego_wire.drain_pending_frames();
    let notif_remove_balls: Vec<(String, Vec<PyRep>)> = notif_frames
        .iter()
        .filter_map(|f| match f {
            OutFrame::Notification { event, args } if event == "DoDestinyUpdate" => {
                let PyRep::List(entries) = &args[0] else {
                    return None;
                };
                Some(
                    entries
                        .iter()
                        .filter_map(|entry| {
                            let PyRep::Tuple(outer) = entry else {
                                return None;
                            };
                            let PyRep::Tuple(action) = outer.get(1)? else {
                                return None;
                            };
                            let name = action.first()?.as_str()?;
                            let PyRep::Tuple(act_args) = action.get(1)? else {
                                return None;
                            };
                            Some((name.to_string(), act_args.clone()))
                        })
                        .collect::<Vec<_>>(),
                )
            }
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        notif_remove_balls,
        vec![(
            "RemoveBalls".into(),
            vec![PyRep::List(vec![PyRep::Integer(jetcan_id)])],
        )]
    );
}

