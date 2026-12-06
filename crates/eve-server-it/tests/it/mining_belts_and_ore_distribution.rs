//! Asteroid belts and ore distribution suite.
//!
//! Parity rows:
//! - `feat:mining.belts-as-balls`
//! - `feat:mining.belt-ore-distribution`

#![forbid(unsafe_code)]

use std::collections::HashMap;

use crate::common;
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::router::ServerContext;

const PILOT_1: i64 = 90_000_001;
const JITA_STATION: i64 = 60_003_760;
const PERIMETER_SYS: u32 = 30_000_144;
const AMAMAKE_SYS: u32 = 30_002_537;
const LZ6SU_SYS: u32 = 30_000_208;

async fn select_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    ctx.dispatch_rpc(
        &mut sess,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &HashMap::new(),
        None,
    )
    .await
    .expect("SelectCharacterID");
    ctx.advance_secs(12);
    sess
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    ctx.dispatch_rpc(sess, service, None, method, args, &HashMap::new(), None)
        .await
}

#[tokio::test]
async fn test_belts_as_balls_depletion_and_respawn() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    // 1. Spawning asteroid belts as balls in space with ore type/quantity per security band
    let sys_handle = ctx.systems.get_or_spawn(PERIMETER_SYS);
    let belt_asteroids = sys_handle
        .populate_asteroid_belt_entities()
        .await
        .expect("populate belt asteroids");
    assert!(!belt_asteroids.is_empty(), "Perimeter must spawn belt asteroids");

    for ast in &belt_asteroids {
        let (_tick, ball) = sys_handle
            .get_ball_snapshot(ast.asteroid_id)
            .await
            .unwrap()
            .expect("Asteroid must exist as a Ball in ballpark");
        assert_eq!(ball.id as i64, ast.asteroid_id);
        assert!(ball.radius >= 60.0 && ball.radius <= 2_500.0);

        let ast_id = ast.asteroid_id;
        let (meta_group_id, meta_category_id) = sys_handle
            .test_with_ballpark_async(move |bp| {
                let meta = bp.ball_slim_meta.get(&ast_id).expect("SlimItemMeta");
                (meta.group_id, meta.category_id)
            })
            .await;
        assert_eq!(meta_category_id, 25, "Asteroid category must be 25");
        let sde_type = ctx.sde.types.get(&ast.type_id).expect("SDE type");
        assert_eq!(meta_group_id, sde_type.group_id);

        assert_eq!(ast.remaining_units, ast.initial_units);
        assert!(!ast.depleted);
        assert!((ast.unit_volume - sde_type.volume).abs() < 1e-4);

        let db_rec = ctx
            .db
            .with_snapshot(|s| s.asteroids.get(&ast.asteroid_id).cloned())
            .expect("DB asteroid");
        assert_eq!(db_rec.quantity, ast.initial_units as i64);
        assert_eq!(db_rec.initial_quantity, ast.initial_units as i64);
    }

    // 2. Mining depletion: decrementing quantity on cycle, and ball removal when depleted
    let target_ast = &belt_asteroids[0];
    let target_id = target_ast.asteroid_id;
    let target_belt = target_ast.belt_id;
    let init_qty = target_ast.initial_units;

    // Partial extraction
    let partial_units = init_qty / 3;
    let harvest_1 = sys_handle
        .mine_asteroid(target_id, partial_units, 0.0)
        .await
        .expect("partial mine");
    assert_eq!(harvest_1.mined_units, partial_units);
    assert!(!harvest_1.depleted);
    assert_eq!(harvest_1.remaining_units, init_qty - partial_units);
    assert!(sys_handle.get_ball_snapshot(target_id).await.unwrap().is_some());

    // Complete depletion of target asteroid
    let harvest_2 = sys_handle
        .mine_asteroid(target_id, harvest_1.remaining_units, 0.0)
        .await
        .expect("depleting mine");
    assert_eq!(harvest_2.remaining_units, 0);
    assert!(harvest_2.depleted);
    assert!(sys_handle.get_ball_snapshot(target_id).await.unwrap().is_none());

    let db_depleted_qty = ctx
        .db
        .with_snapshot(|s| s.asteroids.get(&target_id).unwrap().quantity);
    assert_eq!(db_depleted_qty, 0, "DB quantity must be 0 upon depletion");

    // Deplete remaining belt asteroids to trigger belt downtime respawn
    let other_ids: Vec<i64> = belt_asteroids
        .iter()
        .filter(|a| a.belt_id == target_belt && a.asteroid_id != target_id)
        .map(|a| a.asteroid_id)
        .collect();
    for oid in other_ids {
        if let Ok(Some(st)) = sys_handle.get_asteroid_state(oid).await {
            if st.remaining_units > 0 {
                let res = sys_handle.mine_asteroid(oid, st.remaining_units, 0.0).await.unwrap();
                assert!(res.depleted);
                assert!(sys_handle.get_ball_snapshot(oid).await.unwrap().is_none());
            }
        }
    }

    // 3. Daily downtime reset / respawn: repopulates depleted belt asteroids back to full quantity
    let restored_count = sys_handle.respawn_depleted_belts_on_downtime();
    assert!(restored_count > 0, "Depleted belt asteroids must be respawned");

    let (_restored_tick, restored_ball) = sys_handle
        .get_ball_snapshot(target_id)
        .await
        .unwrap()
        .expect("Respawned ball in ballpark");
    assert_eq!(restored_ball.id as i64, target_id);
    assert!(restored_ball.radius >= 60.0);

    let restored_state = sys_handle
        .get_asteroid_state(target_id)
        .await
        .unwrap()
        .expect("Restored asteroid state");
    assert_eq!(restored_state.remaining_units, init_qty);
    assert!(!restored_state.depleted);

    let db_restored_qty = ctx
        .db
        .with_snapshot(|s| s.asteroids.get(&target_id).unwrap().quantity);
    assert_eq!(db_restored_qty, init_qty as i64);
}

#[tokio::test]
async fn test_belt_ore_distribution_across_security_bands() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let ores_for = |sec: f64, reg: u32| -> Vec<u32> {
        ctx.sde.belt_ores_for_security_and_region(sec, reg).into_iter().map(|t| t.type_id).collect()
    };

    // 1. Core 1.0 belts: Veldspar + Scordite only; 0.9–0.5 belts add Empire Quarter ores
    let core_ores = ctx.sde.belt_ores_for_security_and_region(1.0, 10_000_002);
    let core_ids: Vec<u32> = core_ores.iter().map(|t| t.type_id).collect();
    assert_eq!(core_ids, vec![1230, 1228], "1.0 high-sec must contain only Veldspar and Scordite");
    assert!(core_ores.iter().all(|t| t.volume <= 0.15));

    let hs_09_ids = ores_for(0.9, 10_000_002);
    assert!(hs_09_ids.contains(&1230) && hs_09_ids.contains(&1228) && hs_09_ids.contains(&1224));

    // Regional empire distributions in 0.7 high-sec:
    let amarr_ids = ores_for(0.7, 10_000_043);
    assert!(amarr_ids.contains(&1224) && !amarr_ids.contains(&18), "0.7 Amarr has Pyroxeres, no Plagioclase");

    let caldari_ids = ores_for(0.7, 10_000_002);
    assert!(caldari_ids.contains(&1224) && caldari_ids.contains(&18), "0.7 Caldari has Pyroxeres & Plagioclase");

    let gallente_ids = ores_for(0.7, 10_000_032);
    assert!(gallente_ids.contains(&18) && !gallente_ids.contains(&1224), "0.7 Gallente has Plagioclase, no Pyroxeres");

    let minmatar_ids = ores_for(0.7, 10_000_042);
    assert!(minmatar_ids.contains(&18) && !minmatar_ids.contains(&1224), "0.7 Minmatar has Plagioclase, no Pyroxeres");

    // 2. Low-sec belts: Empire Quarter lowsec progression (Minmatar 0.3 has Omber + Kernite; <=0.2 adds Hedbergite; Amarr/Gallente add Jaspet + Hemorphite)
    let minm_ls_03 = ores_for(0.3, 10_000_030);
    assert!(minm_ls_03.contains(&20) && minm_ls_03.contains(&1227));
    assert!(!minm_ls_03.contains(&1230) && !minm_ls_03.contains(&1228));
    let minm_ls_01 = ores_for(0.15, 10_000_030);
    assert!(minm_ls_01.contains(&21) && minm_ls_01.contains(&20) && minm_ls_01.contains(&1227));
    let gal_ls_01 = ores_for(0.15, 10_000_032);
    assert!(gal_ls_01.contains(&1227) && gal_ls_01.contains(&1226) && gal_ls_01.contains(&1231) && !gal_ls_01.contains(&20));

    let amamake_handle = ctx.systems.get_or_spawn(AMAMAKE_SYS);
    let low_states = amamake_handle
        .populate_asteroid_belt_entities()
        .await
        .expect("Amamake belt asteroids");
    assert!(!low_states.is_empty(), "Amamake must generate belt asteroids");
    assert!(low_states.iter().all(|s| s.type_id != 1230 && s.type_id != 1228));
    assert!(low_states.iter().any(|s| matches!(s.type_id, 20 | 21 | 1226 | 1227 | 1231)));

    // 3. Null-sec belts: Nullsec classes (G = Querious/Delve Bistot+Kernite+Pyroxeres+Mercoxit, F = Detorid Arkonor+Bistot+Pyroxeres+Mercoxit)
    let querious_deep = ctx.sde.belt_ores_for_security_and_region(-0.8, 10_000_050);
    let querious_ids: Vec<u32> = querious_deep.iter().map(|t| t.type_id).collect();
    for g_ore in [1224, 20, 1223, 11396] {
        assert!(querious_ids.contains(&g_ore), "Querious (G6) -0.8 must contain {g_ore}");
    }
    assert!(!querious_ids.contains(&1230) && !querious_ids.contains(&1228) && !querious_ids.contains(&22));
    let detorid_deep = ores_for(-0.8, 10_000_005);
    assert!(detorid_deep.contains(&22) && detorid_deep.contains(&1223) && detorid_deep.contains(&11396));

    let high_ids = ores_for(-0.2, 10_000_060);
    assert!(high_ids.contains(&20) && !high_ids.contains(&1223) && !high_ids.contains(&22));

    let lz6su_handle = ctx.systems.get_or_spawn(LZ6SU_SYS);
    let null_states = lz6su_handle
        .populate_asteroid_belt_entities()
        .await
        .expect("LZ-6SU belt asteroids");
    assert!(!null_states.is_empty(), "LZ-6SU must generate belt asteroids");
    assert!(null_states.iter().all(|s| s.type_id != 1230 && s.type_id != 1228));

    // 4. Pochven (Spodumain, Talassonite, Rakovene, Bezdnacine) + Wormhole J-space (6 ABC/mid ores)
    let pochven = ctx.sde.belt_ores_for_security_and_region(-0.5, 10_000_070);
    assert_eq!(pochven.len(), 4);
    assert!(pochven.iter().all(|t| matches!(t.group_id, 461 | 4029 | 4030 | 4031)));
    let jspace_ores = ores_for(-1.0, 11_000_001);
    assert_eq!(jspace_ores, vec![1224, 1227, 20, 1229, 22, 1223]);
}

#[tokio::test]
async fn test_mining_market_ore_mineral_compressed() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    // 1. SDE volume and market group verification
    for (tid, expected_vol) in [
        (1230, 0.1), (1228, 0.15), (1224, 0.30), (18, 0.35),
        (19, 16.0), (1223, 16.0), (22, 16.0),
    ] {
        let t = ctx.sde.types.get(&tid).expect("Raw ore");
        assert!((t.volume - expected_vol).abs() < 1e-4);
        assert!(t.market_group_id.is_some());
    }

    for tid in [34u32, 35, 36, 37, 38, 39, 40, 11399] {
        let m = ctx.sde.types.get(&tid).expect("Mineral");
        assert!((m.volume - 0.01).abs() < 1e-4);
        assert!(m.market_group_id.is_some());
    }

    assert!(ctx.sde.compressible_types.contains_key(&1230));
    let comp_veldspar = ctx
        .sde
        .types
        .get(&62516)
        .or_else(|| ctx.sde.types.get(&28432))
        .expect("Compressed Veldspar");
    assert!(comp_veldspar.volume < ctx.sde.types[&1230].volume);
    assert!(comp_veldspar.market_group_id.is_some());

    let comp_tid = comp_veldspar.type_id;

    // 2. Live market trading: Seller and Buyer docked at Jita 4-4 via GM slash provisioning
    const SELLER_ID: i64 = 95_600_001;
    const BUYER_ID: i64 = 95_600_002;
    ctx.db.provision_gm_account("belt_seller", "belt-seller-secret", SELLER_ID, "Belt Seller");
    ctx.db.provision_gm_account("belt_buyer", "belt-buyer-secret", BUYER_ID, "Belt Buyer");
    let mut s1 = select_pilot(&ctx, 60_001, "belt_seller", "belt-seller-secret", SELLER_ID).await;
    let mut s2 = select_pilot(&ctx, 60_002, "belt_buyer", "belt-buyer-secret", BUYER_ID).await;
    assert_eq!(s1.station_id, Some(JITA_STATION));
    assert_eq!(s2.station_id, Some(JITA_STATION));

    common::slash_cmd(&ctx, &mut s1, "/giveisk 1000000").await;
    common::slash_cmd(&ctx, &mut s2, "/giveisk 50000000").await;
    let veld_item_id = common::slash_cmd(&ctx, &mut s1, "/createitem 1230 5000")
        .await
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("veld itemID");
    let trit_item_id = common::slash_cmd(&ctx, &mut s1, "/createitem 34 20000")
        .await
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("trit itemID");
    let comp_item_id = common::slash_cmd(&ctx, &mut s1, &format!("/createitem {comp_tid} 200"))
        .await
        .dict_get("itemID")
        .and_then(|v| v.as_i64())
        .expect("comp itemID");

    // Seller places multi sell orders for ore, mineral, and compressed ore
    let sell_orders = vec![
        PyRep::keyval([("stationID", PyRep::Integer(JITA_STATION)), ("typeID", PyRep::Integer(1230)), ("itemID", PyRep::Integer(veld_item_id)), ("price", PyRep::Real(10.0)), ("quantity", PyRep::Integer(1_000))]),
        PyRep::keyval([("stationID", PyRep::Integer(JITA_STATION)), ("typeID", PyRep::Integer(34)), ("itemID", PyRep::Integer(trit_item_id)), ("price", PyRep::Real(5.0)), ("quantity", PyRep::Integer(2_000))]),
        PyRep::keyval([("stationID", PyRep::Integer(JITA_STATION)), ("typeID", PyRep::Integer(comp_tid as i64)), ("itemID", PyRep::Integer(comp_item_id)), ("price", PyRep::Real(50.0)), ("quantity", PyRep::Integer(50))]),
    ];

    rpc(&ctx, &mut s1, "marketProxy", "PlaceMultiSellOrder", &[PyRep::List(sell_orders), PyRep::Bool(false), PyRep::Integer(90)])
        .await
        .expect("PlaceMultiSellOrder");

    // Buyer queries orders on marketProxy
    for tid in [1230u32, 34, comp_tid] {
        let orders_rep = rpc(&ctx, &mut s2, "marketProxy", "GetOrders", &[PyRep::Integer(tid as i64)])
            .await
            .expect("GetOrders");
        assert!(!matches!(orders_rep, PyRep::None), "Type {tid} must be listed on market");
    }

    // Buyer executes multi purchase across ore, mineral, and compressed ore
    let buyer_balance_before = rpc(&ctx, &mut s2, "account", "GetCashBalance", &[])
        .await
        .expect("buyer GetCashBalance before")
        .as_f64()
        .expect("buyer balance f64");
    let seller_balance_before = rpc(&ctx, &mut s1, "account", "GetCashBalance", &[])
        .await
        .expect("seller GetCashBalance before")
        .as_f64()
        .expect("seller balance f64");

    let buy_entries = vec![
        PyRep::Tuple(vec![PyRep::Integer(1230), PyRep::Integer(500), PyRep::Real(10.0)]),
        PyRep::Tuple(vec![PyRep::Integer(34), PyRep::Integer(1_000), PyRep::Real(5.0)]),
        PyRep::Tuple(vec![PyRep::Integer(comp_tid as i64), PyRep::Integer(20), PyRep::Real(50.0)]),
    ];

    let buy_res = rpc(&ctx, &mut s2, "marketProxy", "BuyMultipleItems", &[PyRep::List(buy_entries)])
        .await
        .expect("BuyMultipleItems");

    let PyRep::KeyVal(buy_kv) = buy_res else { panic!("Expected KeyVal") };
    assert_eq!(buy_kv.get("purchasedCount"), Some(&PyRep::Integer(3)));
    assert_eq!(buy_kv.get("totalQuantity"), Some(&PyRep::Integer(1_520)));

    let expected_cost = 500.0 * 10.0 + 1_000.0 * 5.0 + 20.0 * 50.0;
    assert_eq!(buy_kv.get("totalCostISK"), Some(&PyRep::Real(expected_cost)));

    let buyer_balance_after = rpc(&ctx, &mut s2, "account", "GetCashBalance", &[])
        .await
        .expect("buyer GetCashBalance after")
        .as_f64()
        .expect("buyer balance after f64");
    let seller_balance_after = rpc(&ctx, &mut s1, "account", "GetCashBalance", &[])
        .await
        .expect("seller GetCashBalance after")
        .as_f64()
        .expect("seller balance after f64");

    assert!((buyer_balance_before - buyer_balance_after - expected_cost).abs() < 1e-2);
    assert!(seller_balance_after > seller_balance_before);

    // Verify buyer received items in hangar
    ctx.db.with_snapshot(|snap| {
        for (tid, expected_qty) in [(1230, 500), (34, 1_000), (comp_tid, 20)] {
            let actual: i32 = snap
                .items
                .values()
                .filter(|it| it.owner_id == BUYER_ID && it.location_id == JITA_STATION && it.type_id == tid)
                .map(|it| it.quantity)
                .sum();
            assert_eq!(actual, expected_qty, "Buyer hangar must have {expected_qty} of type {tid}");
        }
    });
}

#[tokio::test]
async fn test_mining_goals_from_ledger_events() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let mut sess = select_pilot(&ctx, 60_003, "demo", "demo-secret", PILOT_1).await;

    // 1. Negative: Client-supplied event must never populate mining_ledger or advance mining progress
    let _ = rpc(
        &ctx,
        &mut sess,
        "seasonManager",
        "process_client_event",
        &[PyRep::String("totalMined".into()), PyRep::Integer(99_999)],
    )
    .await;

    assert!(
        ctx.db.get_mining_ledger_with_waste(PILOT_1).is_empty(),
        "Client event must never insert records into mining_ledger"
    );

    let prog_rep = rpc(
        &ctx,
        &mut sess,
        "seasonManager",
        "get_character_progress_by_character_id",
        &[PyRep::Integer(2)],
    )
    .await
    .expect("get_character_progress_by_character_id");

    let PyRep::KeyVal(prog_kv) = prog_rep else { panic!("Expected KeyVal") };
    assert_eq!(
        prog_kv.get("currentProgress"),
        Some(&PyRep::Integer(0)),
        "Mining goal progress must remain 0 when ledger is empty"
    );

    // Negative claim: attempt to claim career goal without ledger progress
    let claim_err = rpc(
        &ctx,
        &mut sess,
        "seasonManager",
        "claim_goal_reward",
        &[PyRep::Integer(2)],
    )
    .await
    .expect_err("Claiming unearned career goal must fail");
    assert_eq!(claim_err.code, "GoalProgressIncomplete"); // rpc-lint: allow goal reward error assertion

    // 2. Positive: Genuine mining events in space record to mining_ledger; Career Points drive milestone progress
    let now = ctx.now_unix();
    let _ = ctx.db.record_mining_ledger_entry_with_waste(PILOT_1, PERIMETER_SYS, 1230, 25_000, 500, now);

    let ledger = ctx.db.get_mining_ledger_with_waste(PILOT_1);
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].0.quantity, 25_000);
    assert_eq!(ledger[0].1, 500);

    let mut earned_ind_cp = 0u32;
    for g in ctx.quasar_gateway.progression.career_goals.get_or_init_goals(PILOT_1 as u32) {
        if g.def.career_id == 2 && earned_ind_cp < 750 {
            let _ = ctx.quasar_gateway.progression.career_goals.mark_completed(PILOT_1 as u32, &g.uuid, now);
            earned_ind_cp += g.def.career_points;
        }
    }

    let prog_after = rpc(
        &ctx,
        &mut sess,
        "seasonManager",
        "get_character_progress_by_character_id",
        &[PyRep::Integer(2)],
    )
    .await
    .expect("get_character_progress_by_character_id after career points");

    let PyRep::KeyVal(after_kv) = prog_after else { panic!("Expected KeyVal") };
    assert_eq!(
        after_kv.get("currentProgress"),
        Some(&PyRep::Integer(earned_ind_cp as i64)),
        "Career milestone progress must reflect accumulated Industrialist Career Points"
    );
    assert_eq!(
        after_kv.get("verifiedFromCareerPoints"),
        Some(&PyRep::Bool(true)),
        "Career milestone must be verified from Career Points"
    );

    // Successfully claim career mining milestone
    let claim_res = rpc(
        &ctx,
        &mut sess,
        "seasonManager",
        "claim_goal_reward",
        &[PyRep::Integer(2)],
    )
    .await
    .expect("claim_goal_reward must succeed with >= 750 Industrialist Career Points");

    let PyRep::KeyVal(claim_kv) = claim_res else { panic!("Expected KeyVal") };
    assert_eq!(
        claim_kv.get("spReward"),
        Some(&PyRep::Real(100_000.0)),
        "Industrialist Graduation milestone must award 100,000 SP"
    );

    // Idempotency: duplicate claim must be rejected
    let dup_claim_err = rpc(
        &ctx,
        &mut sess,
        "seasonManager",
        "claim_goal_reward",
        &[PyRep::Integer(2)],
    )
    .await
    .expect_err("Duplicate claim must be rejected");
    assert_eq!(dup_claim_err.code, "GoalAlreadyClaimed"); // rpc-lint: allow goal reward error assertion
}
