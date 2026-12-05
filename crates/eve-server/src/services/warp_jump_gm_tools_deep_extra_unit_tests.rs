//! Deep branch-covering & mutation-killing tests for `space_warp_jump`
//! and `character_skills::character_gm_tools`.

#![forbid(unsafe_code)]

use super::space_warp_jump::{
    deactivate_ship_modules_on_leave_space, handle as handle_warp_jump, SOLAR_SYSTEM_ZARZAKH,
};
use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::{
    BookmarkRecord, InventoryFlag, InventoryItemRecord, UpwellStructureRecord,
    VirtualServerClock, WorldRepository,
};
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

#[allow(clippy::too_many_arguments)]
fn custom_type(
    sde: &SdeRegistry,
    type_id: u32,
    group_id: u32,
    category_id: u32,
    volume: f64,
    capacity: f64,
    name: &str,
    attrs: &[(u16, f64)],
    effects: &[u16],
) -> InvType {
    let mut t = sde.types.get(&587).expect("Rifter seed").clone();
    t.type_id = type_id;
    t.group_id = group_id;
    t.category_id = category_id;
    t.volume = volume;
    t.capacity = capacity;
    t.name = name.into();
    t.default_attributes.clear();
    for &(k, v) in attrs {
        t.default_attributes.insert(k, v);
    }
    t.effect_ids = effects.to_vec();
    t
}

fn make_ctx() -> ServerContext {
    let mut sde = (*shared_sde()).clone();
    let specs: &[(u32, u32, u32, f64, f64, &str, &[(u16, f64)], &[u16])] = &[
        (
            996_001,
            25,
            6,
            2_500.0,
            200.0,
            "Warp Frigate",
            &[
                (600, 5.0),
                (153, 5e-5),
                (482, 500.0),
                (4, 1_000_000.0),
                (12, 4.0),
                (13, 4.0),
                (14, 4.0),
                (1137, 3.0),
                (1547, 1.0),
            ],
            &[],
        ),
        (996_002, 513, 6, 500_000.0, 200_000.0, "Obelisk Freighter", &[(600, 1.5), (153, 2e-5), (482, 2_000.0)], &[]),
        (996_003, 941, 6, 250_000.0, 40_000.0, "Orca", &[(600, 2.0), (153, 3e-5), (482, 2_000.0)], &[]),
        (996_004, 485, 6, 500_000.0, 10_000.0, "Naglfar Capital", &[(600, 1.5), (153, 2e-5), (482, 5_000.0)], &[]),
        (996_005, 193, 7, 5.0, 0.0, "Covert Ops Cloaking Device II", &[(1034, 1.0)], &[12]),
        (996_006, 330, 7, 5.0, 0.0, "Improved Cloaking Device II", &[], &[12]),
        (996_007, 46, 7, 5.0, 0.0, "1MN Afterburner II", &[(12, 1.0)], &[12]),
        (996_008, 60, 7, 5.0, 0.0, "Damage Control II", &[(11, 1.0)], &[11]),
        (996_009, 773, 7, 5.0, 0.0, "Small Trimark Armor Pump I", &[(2663, 1.0), (1547, 1.0)], &[2663]),
        (996_010, 954, 32, 5.0, 0.0, "Tengu Offensive", &[(3772, 1.0)], &[3772]),
        (996_011, 100, 18, 5.0, 0.0, "Hobgoblin II", &[], &[]),
    ];
    for &(tid, gid, cat, vol, cap, name, attrs, effects) in specs {
        sde.types.insert(tid, custom_type(&sde, tid, gid, cat, vol, cap, name, attrs, effects));
    }
    let db = Arc::new(WorldRepository::with_demo_seed());
    let ctx = ServerContext::with_sde_and_repository(Arc::new(sde), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx
}

#[allow(clippy::too_many_arguments)]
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
                version: 1,
                ..Default::default()
            },
        );
    });
}

#[allow(clippy::too_many_arguments)]
async fn spawn_ship(
    ctx: &ServerContext,
    sys_id: u32,
    ball_id: i64,
    type_id: u32,
    group_id: u32,
    owner_id: i64,
    pos: DVec3,
    cap: f64,
    scrambled: bool,
    cloaked: bool,
) {
    let sys = ctx.systems.get_or_spawn(sys_id);
    let _ = sys.remove_ball(ball_id).await;
    let _ = sys
        .spawn_ball_with_meta(
            Ball {
                id: ball_id,
                type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                shield_hp: 1_000.0,
                max_shield_hp: 1_000.0,
                armor_hp: 1_000.0,
                max_armor_hp: 1_000.0,
                structure_hp: 1_000.0,
                max_structure_hp: 1_000.0,
                capacitor: cap,
                max_capacitor: 1_000.0,
                warp_scramble_strength: if scrambled { 2 } else { 0 },
                is_cloaked: cloaked,
                ..Default::default()
            },
            SlimItemMeta {
                group_id,
                category_id: 6,
                owner_id,
                char_id: Some(owner_id),
                corp_id: 98_000_001,
                ..Default::default()
            },
        )
        .await;
}

#[tokio::test]
async fn space_warp_to_stuff_branches_invuln_and_cap_scaling() {
    let ctx = make_ctx();
    let sys_id = 30_000_142u32;
    let c1 = 90_000_001i64;
    let ship_id = 1_600_001i64;
    let kw = HashMap::new();

    let mut bad_bound = BoundObjectEntry {
        bound_id: 1,
        session_id: 1,
        user_id: 1,
        character_id: c1,
        service: "otherSvc".into(),
        object_id: sys_id as i64,
        oid_str: sys_id.to_string(),
        ref_id: 1,
        is_simulated_stub: false,
    };
    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(c1),
        corporation_id: Some(98_000_001),
        station_id: Some(60_003_760),
        solar_system_id: None,
        ship_id: Some(ship_id),
        ..Default::default()
    };
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdWarpToStuff", &[], &kw).await.unwrap().unwrap_err().code, "NotInSpace");
    sess.station_id = None;
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdWarpToStuff", &[], &kw).await.unwrap().unwrap_err().code, "BoundObjectRequired");
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[], &kw).await.unwrap().unwrap_err().code, "InvalidBoundService");
    bad_bound.service = "beyonce".into();
    sess.solar_system_id = Some(sys_id);

    sess.ship_id = None;
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[], &kw).await.unwrap().unwrap_err().code, "NoActiveShip");
    sess.ship_id = Some(ship_id);

    put_item(&ctx, ship_id, 996_001, c1, sys_id as i64, InventoryFlag::None, 1, true);
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[], &kw).await.unwrap().unwrap_err().code, "InvalidWarpDestination");
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(ship_id)], &kw).await.unwrap().unwrap_err().code, "InvalidTarget");
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(99_999), PyRep::Real(f64::NAN)], &kw).await.unwrap().unwrap_err().code, "InvalidArgument");

    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(60_003_760)], &kw).await.unwrap().unwrap_err().code, "ShipNotInSpace");

    spawn_ship(&ctx, sys_id, ship_id, 996_001, 25, c1, DVec3::ZERO, 500.0, true, false).await;
    let sys = ctx.systems.get_or_spawn(sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(902, BookmarkRecord { bookmark_id: 902, owner_id: c1, label: "ZZ".into(), solar_system_id: SOLAR_SYSTEM_ZARZAKH, x: 1e8, y: 0.0, z: 0.0, item_id: Some(60_003_760), memo: String::new(), folder_id: None, is_shared: false });
    });
    let kind_bm = PyRep::String(String::from("bookmark"));
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[kind_bm.clone(), PyRep::Integer(999)], &kw).await.unwrap().unwrap_err().code, "BookmarkNotFound");
    spawn_ship(&ctx, SOLAR_SYSTEM_ZARZAKH, ship_id, 996_001, 25, c1, DVec3::ZERO, 500.0, false, false).await;
    let mut zz_bound = bad_bound.clone();
    zz_bound.object_id = SOLAR_SYSTEM_ZARZAKH as i64;
    zz_bound.oid_str = SOLAR_SYSTEM_ZARZAKH.to_string();
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&zz_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("bookmark".into()), PyRep::Integer(902)], &kw).await.unwrap().unwrap_err().code, "DunBlacklistCannotWarp");
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(60_003_760)], &kw).await.unwrap().unwrap_err().code, "WarpScrambled");

    let _ = sys.set_warp_scramble_strength(ship_id, 0).await;
    zz_bound.object_id = 32_000_001;
    zz_bound.oid_str = "32000001".into();
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&zz_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("item".into()), PyRep::Integer(60_003_760)], &kw).await.unwrap().unwrap_err().code, "CannotWarpInAbyssalSpace");

    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[], &kw).await.unwrap().unwrap_err().code, "InvalidWarpDestination");

    ctx.db.with_mut_snapshot(|snap| {
        snap.bookmarks.insert(903, BookmarkRecord { bookmark_id: 903, owner_id: c1, label: "Near".into(), solar_system_id: bad_bound.object_id as u32, x: 50_000.0, y: 0.0, z: 0.0, item_id: Some(60_003_760), memo: String::new(), folder_id: None, is_shared: false });
        snap.bookmarks.insert(904, BookmarkRecord { bookmark_id: 904, owner_id: c1, label: "Far".into(), solar_system_id: bad_bound.object_id as u32, x: 1e15, y: 0.0, z: 0.0, item_id: None, memo: String::new(), folder_id: None, is_shared: false });
    });
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[kind_bm.clone(), PyRep::Integer(903)], &kw).await.unwrap().unwrap_err().code, "WarpDistanceTooShort");

    sys.test_with_ballpark_mut_async(move |bp| {
        if let Some(b) = bp.balls.get_mut(&ship_id) { b.mass = 1_000_000.0; }
        if let Some(cs) = bp.combat_states.get_mut(&ship_id) { cs.capacitor = 5.0; }
    })
    .await;
    assert!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("bookmark".into()), PyRep::Integer(904)], &kw).await.unwrap().is_ok());

    sys.test_with_ballpark_mut_async(move |bp| {
        if let Some(b) = bp.balls.get_mut(&ship_id) { b.mode = eve_destiny::MovementMode::Stop; }
        if let Some(cs) = bp.combat_states.get_mut(&ship_id) { cs.capacitor = 0.0; }
    })
    .await;
    assert_eq!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuff", &[PyRep::String("bookmark".into()), PyRep::Integer(904)], &kw).await.unwrap().unwrap_err().code, "NotEnoughCapacitor");

    sys.test_with_ballpark_mut_async(move |bp| {
        if let Some(cs) = bp.combat_states.get_mut(&ship_id) { cs.capacitor = 500.0; }
    })
    .await;
    assert!(handle_warp_jump(&ctx, &mut sess, Some(&bad_bound), "beyonce", "CmdWarpToStuffAutopilot", &[PyRep::Integer(60_003_760)], &kw).await.unwrap().is_ok());

    sys.modify_combat_state(ship_id, |cs| {
        cs.undock_invulnerable_remaining_ticks = 60;
    })
    .await
    .unwrap();
    assert!(sys.get_combat_state(ship_id).await.unwrap().unwrap().is_protected());
    let _ = crate::services::space_destiny::break_ship_protection(
        &ctx,
        &sys,
        c1,
        ship_id,
        crate::system_actor::ProtectionBreakReason::Manual,
    )
    .await;
    assert!(!sys.get_combat_state(ship_id).await.unwrap().unwrap().is_protected());
}

#[tokio::test]
async fn space_stargate_jump_pochven_zarzakh_dock_and_undock() {
    let ctx = make_ctx();
    let c1 = 90_000_001i64;
    let kw = HashMap::new();
    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(c1),
        corporation_id: Some(98_000_001),
        ..Default::default()
    };

    let (jita_sys, dest_sys, gate_id, gate_pos) = ctx
        .sde
        .stargates()
        .values()
        .filter(|g| {
            g.from_solar_system_id != 30_100_000
                && g.to_solar_system_id != 30_100_000
                && ctx
                    .sde
                    .solar_systems
                    .get(&g.from_solar_system_id)
                    .is_some_and(|s| s.region_id != 10_000_070 && s.region_id < 11_000_000)
                && ctx
                    .sde
                    .solar_systems
                    .get(&g.to_solar_system_id)
                    .is_some_and(|s| s.region_id != 10_000_070 && s.region_id < 11_000_000)
        })
        .min_by_key(|g| g.stargate_id)
        .map(|g| (g.from_solar_system_id, g.to_solar_system_id, g.stargate_id, g.position.to_array()))
        .expect("seed stargate");
    let freighter_id = 1_700_001i64;
    put_item(&ctx, freighter_id, 996_002, c1, jita_sys as i64, InventoryFlag::None, 1, true);
    sess.solar_system_id = Some(jita_sys);
    sess.ship_id = Some(freighter_id);

    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdStargateJump", &[], &kw).await.unwrap().unwrap_err().code, "InvalidArgument");
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdStargateJump", &[PyRep::Integer(99_999_999), PyRep::Integer(dest_sys as i64)], &kw).await.unwrap().unwrap_err().code, "UnknownStargate");
    spawn_ship(&ctx, jita_sys, freighter_id, 996_002, 513, c1, DVec3::new(gate_pos[0] + 50_000.0, gate_pos[1], gate_pos[2]), 500.0, false, false).await;
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdStargateJump", &[PyRep::Integer(gate_id), PyRep::Integer(dest_sys as i64)], &kw).await.unwrap().unwrap_err().code, "NotCloseEnoughToJump");

    spawn_ship(&ctx, jita_sys, freighter_id, 996_002, 513, c1, DVec3::from_array(gate_pos), 500.0, false, false).await;
    assert!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdStargateJump", &[PyRep::Integer(gate_id), PyRep::Integer(dest_sys as i64)], &kw).await.unwrap().is_ok());
    assert_eq!(sess.solar_system_id, Some(dest_sys));
    ctx.clock.read().unwrap().advance_secs(15);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&c1) {
            ch.standings.insert(500_026, 7.5);
        }
    });

    let struct_id = 1_700_050i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(struct_id, UpwellStructureRecord {
            structure_id: struct_id,
            solar_system_id: dest_sys,
            type_id: 35832,
            owner_corp_id: 98_000_001,
            name: "Astrahus".into(),
            state: "Destroyed".into(),
            position: [1_000_000.0, 0.0, 0.0],
            ..Default::default()
        });
    });
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdDock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().unwrap_err().code, "StructureDestroyed");
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&struct_id).unwrap().state = "AnchorVulnerable".into();
    });
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdDock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().unwrap_err().code, "StructureNotDockable");
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&struct_id).unwrap().state = "ShieldVulnerable".into();
    });
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdDock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().unwrap_err().code, "StructureDockingAccessDenied");
    ctx.db.with_mut_snapshot(|snap| {
        let corp_id = snap.characters[&c1].corporation_id;
        snap.structures.get_mut(&struct_id).unwrap().owner_corp_id = corp_id;
    });
    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdDock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().unwrap_err().code, "OutsideDockingPerimeter");

    spawn_ship(&ctx, dest_sys, freighter_id, 996_002, 513, c1, DVec3::new(1_000_000.0, 0.0, 0.0), 500.0, false, false).await;
    assert!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "CmdDock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().is_ok());
    assert_eq!(sess.structure_id, Some(struct_id));

    assert_eq!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "Undock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().unwrap_err().code, "SessionChangeInProgress");
    ctx.clock.read().unwrap().advance_secs(15);
    assert!(handle_warp_jump(&ctx, &mut sess, None, "beyonce", "Undock", &[PyRep::Integer(struct_id)], &kw).await.unwrap().is_ok());
    deactivate_ship_modules_on_leave_space(&ctx, c1, freighter_id);
}

#[tokio::test]
async fn character_name_syntax_bloodlines_and_char_unbound_mgr() {
    let ctx = make_ctx();
    let kw = HashMap::new();
    let mut sess = SessionState { user_id: Some(1), ..Default::default() };

    let long_name = "A".repeat(38);
    for (name, expected) in [
        ("Al", false),
        (long_name.as_str(), false),
        (" CCP Test", false),
        ("John  Doe", false),
        ("CCP Helper", false),
        ("Selene O'Neill-Stark", true),
    ] {
        assert_eq!(
            ctx.dispatch_rpc(
                &mut sess,
                "charUnboundMgr",
                None,
                "ValidateNameEx",
                &[PyRep::String(name.into())],
                &kw,
                None,
            )
            .await
            .expect("ValidateNameEx"),
            PyRep::Bool(expected),
            "name syntax check failed for {name:?}"
        );
    }

    let bloodline_ids: Vec<u32> = ctx.sde.bloodlines.keys().copied().collect();
    assert!(!bloodline_ids.is_empty());
    for bl in bloodline_ids {
        let rand_name = ctx
            .dispatch_rpc(
                &mut sess,
                "charUnboundMgr",
                None,
                "GetValidRandomName",
                &[PyRep::Integer(i64::from(bl))],
                &kw,
                None,
            )
            .await
            .expect("GetValidRandomName");
        assert!(
            rand_name.as_str().is_some_and(|s| !s.is_empty()),
            "expected non-empty random name for bloodline {bl}: {rand_name:?}"
        );
    }

    let list_rep = ctx
        .dispatch_rpc(&mut sess, "charUnboundMgr", None, "GetCharactersToSelect", &[], &kw, None)
        .await
        .unwrap();
    assert!(!matches!(list_rep, PyRep::None));
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "ValidateNameEx", &[PyRep::String("Valid Pilot 99".into())], &kw, None)
            .await
            .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "ValidateNameEx", &[PyRep::String("x".into())], &kw, None)
            .await
            .unwrap(),
        PyRep::Bool(false)
    );
    assert!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "GetValidRandomName", &[PyRep::Integer(1)], &kw, None)
            .await
            .is_ok()
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "GetValidRandomName", &[PyRep::Integer(999_999)], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidBloodline"
    );

    let doll = PyRep::Dict(vec![(PyRep::String("pose".into()), PyRep::Integer(1))]);
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "CreateCharacterWithDoll", &[], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidCharacterName"
    );
    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "CreateCharacterWithDoll", &[PyRep::String("Valid Pilot Name".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InvalidArgument"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()), PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(5), PyRep::Integer(1),
                PyRep::Dict(vec![]), PyRep::Dict(vec![]), PyRep::Integer(11),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidDollInfo"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()), PyRep::Integer(1), PyRep::Integer(1), PyRep::Integer(5), PyRep::Integer(1),
                doll.clone(), doll.clone(), PyRep::Integer(11),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "InvalidGender"
    );
    assert_eq!(
        ctx.dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()), PyRep::Integer(1), PyRep::Integer(999_999), PyRep::Integer(1), PyRep::Integer(1),
                doll.clone(), doll.clone(), PyRep::Integer(11),
            ],
            &kw,
            None,
        )
        .await
        .unwrap_err()
        .code,
        "CharacterCreationFailed"
    );

    let anc = ctx.sde.ancestries.values().next().expect("seed ancestry");
    let bl_race = ctx.sde.bloodlines[&anc.bloodline_id].race_id;
    let school_id = ctx.sde.schools.values().find(|s| s.race_id == bl_race).expect("seed school").school_id;
    let new_cid = ctx
        .dispatch_rpc(
            &mut sess,
            "charUnboundMgr",
            None,
            "CreateCharacterWithDoll",
            &[
                PyRep::String("New Pilot Z".into()), PyRep::Integer(1), PyRep::Integer(anc.bloodline_id as i64), PyRep::Integer(1), PyRep::Integer(anc.ancestry_id as i64),
                doll.clone(), doll, PyRep::Integer(school_id as i64), PyRep::None, PyRep::Integer(30_000_142),
            ],
            &kw,
            None,
        )
        .await
        .unwrap()
        .as_i64()
        .unwrap();
    assert!(new_cid > 0);

    assert!(
        ctx.dispatch_rpc(&mut sess, "charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(new_cid)], &kw, None)
            .await
            .is_ok()
    );
    assert_eq!(sess.character_id, Some(new_cid));
}

#[tokio::test]
async fn character_gm_slash_commands_and_qa_tools_deep() {
    let ctx = make_ctx();
    let kw = HashMap::new();
    let sys_id = 30_000_142u32;
    let c1 = 90_000_001i64;
    let ship_id = 1_800_001i64;
    put_item(&ctx, ship_id, 996_001, c1, sys_id as i64, InventoryFlag::None, 1, true);
    ctx.db.with_mut_snapshot(|snap| snap.characters.get_mut(&c1).unwrap().active_ship_id = ship_id);
    spawn_ship(&ctx, sys_id, ship_id, 996_001, 25, c1, DVec3::ZERO, 50.0, false, false).await;

    let mut sess = SessionState {
        user_id: Some(1),
        character_id: Some(c1),
        corporation_id: Some(98_000_001),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };

    assert_eq!(
        ctx.dispatch_rpc(&mut sess, "publicQaToolsServer", None, "SlashCmd", &[PyRep::String("/heal".into())], &kw, None)
            .await
            .unwrap_err()
            .code,
        "InsufficientRole"
    );
    assert_eq!(crate::services::jump_clone_names::handle_public_qa_tools(&ctx, &mut sess, "CanGiveItemForMultifit", &[]).await.unwrap().unwrap(), PyRep::Bool(false));

    sess.role |= service_roles::ROLE_GML | service_roles::ROLE_ADMIN | service_roles::ROLE_QA | service_roles::ROLE_PROGRAMMER;
    assert_eq!(crate::services::jump_clone_names::handle_public_qa_tools(&ctx, &mut sess, "CanGiveItemForMultifit", &[]).await.unwrap().unwrap(), PyRep::Bool(true));

    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/heal".into())], &kw, None).await.is_ok());
    let spawn_rep = ctx
        .dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/spawn 996001 1".into())], &kw, None)
        .await
        .unwrap();
    let spawned_id = spawn_rep.dict_get("spawnedID").or_else(|| spawn_rep.dict_get("itemID")).and_then(|v| v.as_i64()).unwrap_or(0);
    if spawned_id > 0 {
        let _ = ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String(format!("/kill {spawned_id}"))], &kw, None).await;
    }

    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/setattr me 37 555.0".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/getattr me 37".into())], &kw, None).await.is_ok());
    for tid in [996_007u32, 996_008, 996_009, 996_011] {
        let fit_res = ctx
            .dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String(format!("/fit me {tid}"))], &kw, None)
            .await;
        assert!(fit_res.is_ok(), "expected /fit me {tid} to succeed: {fit_res:?}");
    }
    let sub_err = ctx
        .dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/fit me 996010".into())], &kw, None)
        .await
        .expect_err("subsystem must not fit onto non-T3C frigate");
    assert_eq!(sub_err.code, "FittingValidationFailed");
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/location".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/online".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/tidi 0.5".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/reinforce".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/autotidi 250".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/energy 100".into())], &kw, None).await.is_ok());
    assert!(ctx.dispatch_rpc(&mut sess, "slash", None, "SlashCmd", &[PyRep::String("/secstatus 2.5".into())], &kw, None).await.is_ok());
}
