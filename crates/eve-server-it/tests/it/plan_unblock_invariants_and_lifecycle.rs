//! Integration tests verifying runtime features and lifecycle behaviors.

#![forbid(unsafe_code)]

use eve_db::{
    corp_roles, AllianceRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    MiningLedgerRecord, WorldRepository,
};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_esi::esi::{EsiHttpRequest, EsiRouter};
use eve_server::router::ServerContext;
use eve_server::services::combat_crimewatch::{
    passive_shield_recharge_rate_hps, step_passive_shield_recharge, step_wreck_and_jetcan_decay,
};
use glam::DVec3;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const JITA_SYSTEM_ID: u32 = 30_000_142;
const JITA_STATION_ID: i64 = 60_003_760;

fn temp_sqlite_path(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("evomu_{tag}_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&p);
    let _ = std::fs::remove_file(p.with_extension("sqlite-wal"));
    let _ = std::fs::remove_file(p.with_extension("sqlite-shm"));
    p
}

fn cleanup_sqlite_path(p: &PathBuf) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(p.with_extension("sqlite-wal"));
    let _ = std::fs::remove_file(p.with_extension("sqlite-shm"));
}

async fn rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, eve_proto::BridgeRpcError> {
    let kw = HashMap::new();
    if service == "charUnboundMgr" && method == "SelectCharacterID" {
        let (u, p) = if args.first() == Some(&PyRep::Integer(90_000_002)) {
            ("other", "other-secret")
        } else {
            ("demo", "demo-secret")
        };
        let _ = ctx
            .dispatch_rpc(
                session,
                "authentication",
                None,
                "Login",
                &[PyRep::String(u.into()), PyRep::String(p.into())],
                &kw,
                None,
            )
            .await;
    }
    ctx.dispatch_rpc(session, service, None, method, args, &kw, None)
        .await
}

#[tokio::test]
async fn test_c2_dogma_shield_recharge_curve_and_damage_state() {
    // parity: feat:dogma.shield-recharge, plan:C-2
    eve_testkit::attest(&["feat:dogma.shield-recharge", "plan:C-2"]);

    // 1. Verify EVE's non-linear passive shield recharge curve peaks at ~25% shield capacity
    let (max_sh, tau_s) = (2_000.0, 200.0);
    let r_05 = passive_shield_recharge_rate_hps(max_sh * 0.05, max_sh, tau_s);
    let r_10 = passive_shield_recharge_rate_hps(max_sh * 0.10, max_sh, tau_s);
    let r_25 = passive_shield_recharge_rate_hps(max_sh * 0.25, max_sh, tau_s);
    let r_50 = passive_shield_recharge_rate_hps(max_sh * 0.50, max_sh, tau_s);
    let r_90 = passive_shield_recharge_rate_hps(max_sh * 0.90, max_sh, tau_s);
    let r_full = passive_shield_recharge_rate_hps(max_sh, max_sh, tau_s);

    assert!((r_25 - 25.0).abs() < 1e-6);
    assert!(r_25 > r_05 && r_25 > r_10 && r_25 > r_50 && r_25 > r_90);
    assert_eq!(r_full, 0.0);

    // 2. Real Undock initializes CombatState from dogma attributes, applies 4-layer damage, steps recharge, and persists across restart
    let db_path = temp_sqlite_path("c2_combat_persist");
    let repo = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
    let ctx = ServerContext::with_repository(repo).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let demo = WorldRepository::with_demo_seed().with_snapshot(|s| s.clone());
    ctx.db.with_mut_snapshot(|snap| *snap = demo);
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(7101);
    let _ = rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID");
    let ship_id = sess.ship_id.unwrap_or(100_000_001);
    let _ = rpc(&ctx, &mut sess, "ship", "Undock", &[]).await.expect("Undock");

    let ship_info = rpc(&ctx, &mut sess, "dogmaIM", "ItemGetInfo", &[PyRep::Integer(ship_id)]).await.expect("ItemGetInfo");
    let PyRep::Dict(attr_entries) = ship_info.dict_get("attributes").expect("attributes dict") else { panic!("expected Dict") };
    let get_dogma_attr = |aid: i64| -> f64 {
        attr_entries.iter().find(|(k, _)| k.as_i64() == Some(aid)).and_then(|(_, v)| v.as_f64()).unwrap_or(0.0)
    };
    let (dogma_sh, dogma_ar, dogma_hu, dogma_sh_em, dogma_ar_em) = (get_dogma_attr(263), get_dogma_attr(265), get_dogma_attr(9), get_dogma_attr(271), get_dogma_attr(267));

    let handle = ctx.systems.get_or_spawn(JITA_SYSTEM_ID);
    let mut cs = handle.get_combat_state(ship_id).await.unwrap().expect("undocked combat state");
    assert!((cs.max_shield_hp - dogma_sh).abs() < 1e-4 && (cs.max_armor_hp - dogma_ar).abs() < 1e-4 && (cs.max_structure_hp - dogma_hu).abs() < 1e-4);
    assert!((cs.shield_resonance[0] - dogma_sh_em).abs() < 1e-4 && (cs.armor_resonance[0] - dogma_ar_em).abs() < 1e-4);

    cs.undock_invulnerable_remaining_ticks = 0;
    let (_, destroyed) = cs.apply_damage(eve_destiny::DamageVector::new(260.0, 260.0, 260.0, 260.0));
    assert!(!destroyed && cs.shield_hp < cs.max_shield_hp && cs.armor_hp < cs.max_armor_hp);
    cs.shield_hp = cs.max_shield_hp * 0.25;
    let start_shield = cs.shield_hp;
    let tau_ship_s = (cs.shield_recharge_time_ms / 1_000.0).max(1.0);
    handle.set_combat_state(ship_id, cs.clone()).await.expect("set_combat_state");
    let _ = ctx.drain_notifications_for_char(90_000_001);

    let (after_hp, delta_hp) = step_passive_shield_recharge(&ctx, JITA_SYSTEM_ID, Some(90_000_001), ship_id, tau_ship_s, 10.0).await.expect("step_passive_shield_recharge");
    assert!(delta_hp > 0.0 && after_hp > start_shield);
    let cs_after = handle.get_combat_state(ship_id).await.unwrap().expect("combat state");
    assert!((cs_after.shield_hp - after_hp).abs() < 1e-6);
    assert!(!ctx.drain_notifications_for_char(90_000_001).iter().any(|n| n.event == "OnDamageStateChange"));

    eve_server::sp6_lifecycle::persist_ship_combat_hp_in_db(&ctx.db, ship_id, &cs_after);
    drop(ctx);
    let ctx2 = ServerContext::with_repository(Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"))).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let reloaded_cs = ctx2.build_ship_combat_state(90_000_001, ship_id, 587);
    assert!((reloaded_cs.shield_hp - cs_after.shield_hp).abs() < 1e-4 && (reloaded_cs.armor_hp - cs_after.armor_hp).abs() < 1e-4);
    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn test_d6_single_source_of_truth_cross_surface_and_restart() {

    let db_path = temp_sqlite_path("d6_ssot");

    {
        let repo = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
        let ctx = Arc::new(ServerContext::with_repository(repo).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
        let demo = WorldRepository::with_demo_seed().with_snapshot(|s| s.clone());
        ctx.db.with_mut_snapshot(|snap| *snap = demo);
        crate::common::pin_clock(&ctx);

        let mut sess = SessionState::new(7102);
        let _ = rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID");
        let _ = rpc(&ctx, &mut sess, "charMgr", "AddContact", &[PyRep::Integer(90_000_002), PyRep::Real(10.0), PyRep::Bool(true)]).await.expect("AddContact");
        let _ = rpc(&ctx, &mut sess, "invbroker", "SetLabel", &[PyRep::Integer(100_000_001), PyRep::String("SSOT Flagship".into())]).await.expect("SetLabel");
        let _ = rpc(&ctx, &mut sess, "charMgr", "LogSettings", &[PyRep::Real(3_750.0)]).await.expect("charMgr.LogSettings");
        ctx.db.with_mut_snapshot(|snap| {
            snap.alliances.insert(99_000_777, AllianceRecord {
                alliance_id: 99_000_777, name: "Single Source Alliance".into(), short_name: "SSOTA".into(),
                executor_corp_id: 98_000_001, member_corp_ids: [98_000_001].into_iter().collect(),
            });
        });

        let esi = EsiRouter::new(Arc::clone(&ctx));
        let esi_alliances = esi.handle_request(&EsiHttpRequest::new("GET", "/v1/alliances/"));
        assert_eq!(esi_alliances.status_code, 200);
        assert!(String::from_utf8_lossy(&esi_alliances.body).contains("99000777"));
    }

    let repo2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
    let ctx2 = Arc::new(ServerContext::with_repository(repo2).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    let mut sess2 = SessionState::new(7103);
    let _ = rpc(&ctx2, &mut sess2, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID after restart");

    let names_rep = rpc(&ctx2, &mut sess2, "dogmaIM", "ItemGetInfo", &[PyRep::Integer(100_000_001)]).await.expect("ItemGetInfo after restart");
    assert!(format!("{names_rep:?}").contains("SSOT Flagship"));
    let contacts_rep = rpc(&ctx2, &mut sess2, "charMgr", "GetContactList", &[]).await.expect("charMgr after restart");
    assert!(format!("{contacts_rep:?}").contains("90000002"));

    let has_alliance = ctx2.db.with_snapshot(|snap| snap.alliances.contains_key(&99_000_777));
    assert!(has_alliance);

    let esi2 = EsiRouter::new(Arc::clone(&ctx2));
    let esi_alliances2 = esi2.handle_request(&EsiHttpRequest::new("GET", "/v1/alliances/"));
    assert_eq!(esi_alliances2.status_code, 200);
    assert!(String::from_utf8_lossy(&esi_alliances2.body).contains("99000777"));

    cleanup_sqlite_path(&db_path);
}

#[tokio::test]
async fn test_dg4_module_cycles_stop_on_leave_space_and_dock() {

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(7104);
    let _ = rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)])
        .await
        .expect("SelectCharacterID");
    let ship_id = sess.ship_id.unwrap_or(100_000_001);

    let ab_id = 880_001_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ab_id,
            InventoryItemRecord {
                item_id: ab_id,
                type_id: 434,
                owner_id: 90_000_001,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });

    let _ = rpc(&ctx, &mut sess, "ship", "Undock", &[]).await.expect("Undock");
    let act_rep = rpc(
        &ctx,
        &mut sess,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(ab_id), PyRep::String("afterburner".into())],
    )
    .await
    .expect("Activate afterburner");
    assert_eq!(act_rep.dict_get("active"), Some(&PyRep::Bool(true)));
    assert!(ctx.db.with_snapshot(|snap| snap.module_active_states.contains(&ab_id)));

    let handle = ctx.systems.get_or_spawn(JITA_SYSTEM_ID);
    let st_pos = ctx
        .sde
        .stations
        .get(&JITA_STATION_ID)
        .map(|s| s.position)
        .unwrap_or(DVec3::ZERO);
    let _ = handle
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 587,
                position: st_pos + DVec3::new(500.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 350.0,
                inertia: 2.5,
                mass: 1_200_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            ctx.build_type_combat_state(587),
        )
        .await;

    let _ = ctx.drain_notifications_for_char(90_000_001);
    ctx.advance_secs(12);
    let bid = ctx.bind_object(&mut sess, "beyonce", JITA_SYSTEM_ID as i64).expect("bind beyonce");
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(bid),
            "CmdDock",
            &[PyRep::Integer(JITA_STATION_ID), PyRep::Integer(ship_id)],
            &HashMap::new(),
            None,
        )
        .await
        .expect("CmdDock at Jita 4-4");
    assert_eq!(sess.station_id, Some(JITA_STATION_ID));

    assert!(!ctx.db.with_snapshot(|snap| snap.module_active_states.contains(&ab_id)));
    let notifs = ctx.drain_notifications_for_char(90_000_001);
    assert!(notifs.iter().any(|n| n.event == "OnGodmaShipEffect"));
}

#[tokio::test]
async fn test_e3_corp_contract_wallet_roles_and_issuer_departure() {
    // parity: feat:lifecycle.corp-contract-wallet, plan:E-3
    eve_testkit::attest(&["feat:lifecycle.corp-contract-wallet", "plan:E-3"]);

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let (corp_id, item_id) = (98_000_501_i64, 880_002_001_i64);
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "Contract Wallet Corp".into();
                __corp.ticker = "CWLT".into();
                __corp.ceo_id = 90_000_002;
                __corp.alliance_id = None;
                __corp.tax_rate = 0.05;
                __corp.members = [90_000_001, 90_000_002].into_iter().collect();
                __corp.member_roles = HashMap::new();
                __corp.applications = HashMap::new();
                __corp.description = String::new();
                __corp.url = String::new();
                __corp.hq_station_id = Some(JITA_STATION_ID);
                __corp.wallet_divisions = CorporationRecord::default_wallet_divisions(
                    IskCents::from_f64_isk(10_000_000.0),
                );
                let __mw = IskCents::from_f64_isk(10_000_000.0);
                if __mw.0 != 0 { __corp.set_division_balance(1, __mw); } else { __corp.ensure_wallet_divisions(); }
                __corp },
        );
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.corporation_id = corp_id;
        }
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id: 34,
                owner_id: corp_id,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::CorpSAG1,
                quantity: 1_000,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut s1 = SessionState::new(7105);
    let _ = rpc(&ctx, &mut s1, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)])
        .await
        .expect("SelectCharacterID s1");
    let mut s2 = SessionState::new(7106);
    let _ = rpc(&ctx, &mut s2, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_002)])
        .await
        .expect("SelectCharacterID s2");

    let mut kw = HashMap::new();
    kw.insert("forCorp".into(), PyRep::Bool(true));
    let c_args = [
        PyRep::Integer(1),
        PyRep::Integer(0),
        PyRep::Integer(0),
        PyRep::Integer(1440),
        PyRep::Integer(1),
        PyRep::Integer(JITA_STATION_ID),
        PyRep::Integer(JITA_STATION_ID),
        PyRep::Real(500_000.0),
        PyRep::Real(50_000.0),
        PyRep::Real(0.0),
        PyRep::String("Corp Contract".into()),
        PyRep::String(String::new()),
        PyRep::List(vec![PyRep::Integer(item_id)]),
    ];
    let deny_err = ctx
        .dispatch_rpc(&mut s1, "contractProxy", None, "CreateContract", &c_args, &kw, None)
        .await
        .expect_err("for_corp contract without role must fail");
    assert_eq!(deny_err.code, "CrpAccessDenied");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.member_roles.insert(
                90_000_001,
                corp_roles::ROLE_CONTRACT_MANAGER
                    | corp_roles::ROLE_ACCOUNT_CAN_TAKE[0]
                    | corp_roles::ROLE_HANGAR_CAN_TAKE[0],
            );
            corp.set_division_balance(1, IskCents(0)); // empty division 1 to test short funds
        }
    });
    // Fixes R1-P1-2: Assert division 1 shortage fails with InsufficientFunds
    let short_div_err = ctx
        .dispatch_rpc(&mut s1, "contractProxy", None, "CreateContract", &c_args, &kw, None)
        .await
        .expect_err("division 1 lacking funds must fail with InsufficientFunds");
    assert_eq!(short_div_err.code, "InsufficientFunds");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.set_division_balance(1, IskCents::from_f64_isk(10_000_000.0));
        }
    });
    let char_bal_before = ctx.db.get_character(90_000_001).unwrap().balance;
    let corp_bal_before = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());

    let created = ctx
        .dispatch_rpc(&mut s1, "contractProxy", None, "CreateContract", &c_args, &kw, None)
        .await
        .expect("CreateContract for_corp with ROLE_CONTRACT_MANAGER");
    let cid = match &created {
        PyRep::List(ids) => ids[0].as_i64().unwrap(),
        _ => created.dict_get("contractID").and_then(|v| v.as_i64()).unwrap(),
    };

    let char_bal_mid = ctx.db.get_character(90_000_001).unwrap().balance;
    let corp_bal_mid = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());
    assert_eq!(char_bal_mid, char_bal_before);
    assert!(corp_bal_mid.0 < corp_bal_before.0);

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.corporation_id = 1_000_009;
        }
    });
    let _ = rpc(&ctx, &mut s2, "contractProxy", "AcceptContract", &[PyRep::Integer(cid)])
        .await
        .expect("AcceptContract");

    let char_bal_after = ctx.db.get_character(90_000_001).unwrap().balance;
    let corp_bal_after = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());
    assert_eq!(char_bal_after, char_bal_before);
    assert_eq!(
        corp_bal_after.0 - corp_bal_mid.0,
        IskCents::from_f64_isk(500_000.0).0 + 10_000_000
    );

    // Second for_corp contract: cancel refund credits reward back to corp wallet; third for_corp courier: failure credits collateral to corp wallet
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.corporation_id = corp_id; }
        for iid in [880_002_002_i64, 880_002_003_i64] {
            snap.items.insert(iid, InventoryItemRecord {
                item_id: iid, type_id: 34, owner_id: corp_id, location_id: JITA_STATION_ID,
                flag: InventoryFlag::CorpSAG1, quantity: 100, singleton: false, version: 1, ..Default::default()
            });
        }
    });
    s1.corporation_id = Some(corp_id);
    let courier_args = |iid: i64| [
        PyRep::Integer(3), PyRep::Integer(0), PyRep::Integer(0), PyRep::Integer(1440),
        PyRep::Integer(1), PyRep::Integer(JITA_STATION_ID), PyRep::Integer(60_003_766),
        PyRep::Real(0.0), PyRep::Real(50_000.0), PyRep::Real(100_000.0),
        PyRep::String("Cancel & Collateral Test".into()), PyRep::String(String::new()), PyRep::List(vec![PyRep::Integer(iid)]),
    ];
    let created2 = ctx.dispatch_rpc(&mut s1, "contractProxy", None, "CreateContract", &courier_args(880_002_002), &kw, None).await.expect("CreateContract 2");
    let cid2 = match &created2 {
        PyRep::List(ids) => ids[0].as_i64().unwrap(),
        _ => created2.dict_get("contractID").and_then(|v| v.as_i64()).unwrap(),
    };
    let corp_bal_pre_cancel = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());
    let _ = rpc(&ctx, &mut s1, "contractProxy", "DeleteContract", &[PyRep::Integer(cid2)]).await.expect("DeleteContract");
    let corp_bal_post_cancel = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());
    assert_eq!(corp_bal_post_cancel.0 - corp_bal_pre_cancel.0, IskCents::from_f64_isk(150_000.0).0, "Cancel must credit reward + deposit refund to corp wallet");

    let created3 = ctx.dispatch_rpc(&mut s1, "contractProxy", None, "CreateContract", &courier_args(880_002_003), &kw, None).await.expect("CreateContract 3");
    let cid3 = match &created3 {
        PyRep::List(ids) => ids[0].as_i64().unwrap(),
        _ => created3.dict_get("contractID").and_then(|v| v.as_i64()).unwrap(),
    };
    let _ = rpc(&ctx, &mut s2, "contractProxy", "AcceptContract", &[PyRep::Integer(cid3)]).await.expect("AcceptContract 3");
    let corp_bal_pre_fail = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());
    let _ = rpc(&ctx, &mut s2, "contractProxy", "FailContract", &[PyRep::Integer(cid3)]).await.expect("FailContract 3");
    let corp_bal_post_fail = ctx.db.with_snapshot(|snap| snap.corporations[&corp_id].master_wallet_balance());
    assert_eq!(corp_bal_post_fail.0 - corp_bal_pre_fail.0, IskCents::from_f64_isk(150_000.0).0, "Courier failure must credit collateral + reward refund to corp wallet");
}

// parity: feat:lifecycle.secure_container-anchor
#[tokio::test]
async fn test_s7_secure_container_anchor_no_bubble_and_30d_despawn() {

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut sess = SessionState::new(7107);
    let _ = rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)])
        .await
        .expect("SelectCharacterID");
    let _ = rpc(&ctx, &mut sess, "ship", "Undock", &[]).await.expect("Undock");
    let ship_id = sess.ship_id.unwrap_or(100_000_001);

    let container_type_id = ctx.sde.types.values().find(|t| (t.group_id == 340 || t.group_id == 448) && t.effect_ids.contains(&649)).map(|t| t.type_id).unwrap_or(3465);
    let cont_id = 880_003_001_i64;
    let unanchorable_id = 880_003_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        for skill_id in [3426u32, 11584u32] {
            snap.skills.entry(90_000_001).or_default().insert(skill_id, eve_db::TrainedSkillRecord { type_id: skill_id, level: 5, skill_points: 256_000.0 });
        }
        snap.items.insert(unanchorable_id, InventoryItemRecord {
            item_id: unanchorable_id, type_id: 23, owner_id: 90_000_001, location_id: ship_id,
            flag: InventoryFlag::Cargo, quantity: 1, singleton: true, version: 1, ..Default::default()
        });
        snap.items.insert(cont_id, InventoryItemRecord {
            item_id: cont_id, type_id: container_type_id, owner_id: 90_000_001, location_id: ship_id,
            flag: InventoryFlag::Cargo, quantity: 1, singleton: true, version: 1, ..Default::default()
        });
    });

    let err = rpc(&ctx, &mut sess, "posMgr", "AnchorStructure", &[PyRep::Integer(unanchorable_id)])
        .await
        .expect_err("Cargo container cannot anchor");
    assert_eq!(err.code, "ItemNotAnchorable");

    let hs08_err = rpc(&ctx, &mut sess, "posMgr", "AnchorStructure", &[PyRep::Integer(cont_id)])
        .await
        .expect_err("Secure container cannot anchor in >= 0.8 system (Jita)");
    assert_eq!(hs08_err.code, "CantAnchorInHighSec08");

    // Move ship to a <= 0.7 high-sec system (security < 0.75) to anchor secure container
    let maurasi_sys_id: u32 = ctx.sde.solar_systems.values().find(|s| s.security_status >= 0.50 && s.security_status < 0.74).map(|s| s.solar_system_id).unwrap_or(30_000_139);
    sess.solar_system_id = Some(maurasi_sys_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.solar_system_id = maurasi_sys_id; }
        if let Some(sh) = snap.items.get_mut(&ship_id) { sh.location_id = maurasi_sys_id as i64; }
    });
    let _ = ctx.systems.get_or_spawn(maurasi_sys_id).spawn_ball_with_combat(
        Ball { id: ship_id, type_id: 587, position: DVec3::ZERO, velocity: DVec3::ZERO, max_velocity: 350.0, inertia: 2.5, mass: 1_200_000.0, radius: 40.0, speed_fraction: 0.0, mode: MovementMode::Stop },
        ctx.build_type_combat_state(587),
    ).await;

    let anchor_rep = rpc(&ctx, &mut sess, "posMgr", "AnchorStructure", &[PyRep::Integer(cont_id)]).await.expect("posMgr.AnchorStructure for secure container");
    assert_eq!(anchor_rep.dict_get("bubbleRadius"), Some(&PyRep::Real(0.0)));
    assert_eq!(anchor_rep.dict_get("state"), Some(&PyRep::String("Anchoring".into())));
    let now_u = ctx.now_unix();
    assert_eq!(anchor_rep.dict_get("despawnUnix"), Some(&PyRep::Integer((now_u + 30 * 86_400) as i64)));
    assert!(ctx.db.with_snapshot(|snap| snap.item_positions.contains_key(&cont_id)));

    // Advance virtual clock past anchoring delay (60s)
    ctx.advance_secs(65);
    let is_anchored = ctx.db.with_snapshot(|snap| {
        snap.sp6_lifecycle.space_object_meta.get(&cont_id).map(|m| m.anchor_completed).unwrap_or(false)
    });
    assert!(is_anchored, "Container must be marked anchored after anchoring delay elapses");

    let despawned = step_wreck_and_jetcan_decay(&ctx, maurasi_sys_id, now_u + 30 * 86_400 + 1).await;
    assert!(despawned.contains(&cont_id));
    assert!(ctx.db.get_item(cont_id).is_none());
}

#[tokio::test]
async fn test_so7_chat_and_mail_item_fitting_hyperlinks_roundtrip() {

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut s1 = SessionState::new(7108);
    let _ = rpc(&ctx, &mut s1, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID s1");
    let mut s2 = SessionState::new(7109);
    let _ = rpc(&ctx, &mut s2, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_002)]).await.expect("SelectCharacterID s2");

    let fit_rep = rpc(&ctx, &mut s1, "charFittingMgr", "SaveFitting", &[
        PyRep::Integer(90_000_001),
        PyRep::keyval([
            ("name", PyRep::String("Hyperlink Rifter".into())),
            ("shipTypeID", PyRep::Integer(587)),
            ("description", PyRep::String("Linked via chat".into())),
            ("fitData", PyRep::List(vec![PyRep::Tuple(vec![PyRep::Integer(434), PyRep::Integer(19), PyRep::Integer(1)])])),
        ]),
    ]).await.expect("SaveFitting");
    let fit_id = fit_rep.as_i64().unwrap_or(1);

    let rich_msg = format!(
        "<a href=\"showinfo:587//100000001\">Rifter</a> | <a href=\"fitting:587:434;1::\">Fit #{fit_id}</a> | <a href=\"killReport:1:abcdef\">KM</a> | <a href=\"bookmarkFolder:1\">BM</a> | <a href=\"overviewPreset:default\">OV</a>"
    );

    let chan_id = format!("solarsystemid2:{JITA_SYSTEM_ID}");
    let _ = rpc(&ctx, &mut s1, "XmppChatMgr", "AddCharacterToChannel", &[PyRep::String(chan_id.clone())]).await.expect("AddCharacterToChannel");
    let chat_rep = rpc(&ctx, &mut s1, "LSC", "SendMessage", &[PyRep::String(chan_id), PyRep::String(rich_msg.clone())]).await.expect("LSC.SendMessage");
    assert_eq!(chat_rep.dict_get("text"), Some(&PyRep::String(rich_msg.clone())));

    let mail_id_rep = rpc(&ctx, &mut s1, "mailMgr", "SendMail", &[
        PyRep::List(vec![PyRep::Integer(90_000_002)]),
        PyRep::String("Shared Links".into()),
        PyRep::String(rich_msg.clone()),
    ]).await.expect("mailMgr.SendMail");
    let mail_id = mail_id_rep.dict_get("messageID").and_then(|v| v.as_i64()).or_else(|| mail_id_rep.as_i64()).unwrap_or(1);

    let body_rep = rpc(&ctx, &mut s2, "mailMgr", "GetBody", &[PyRep::Integer(mail_id), PyRep::Bool(false)]).await.expect("mailMgr.GetBody");
    let decomp = match &body_rep {
        PyRep::Buffer(b) => miniz_oxide::inflate::decompress_to_vec_zlib(b).map(String::from_utf8).ok().and_then(|r| r.ok()).unwrap_or_default(),
        _ => body_rep.as_str().or_else(|| body_rep.dict_get("body").and_then(|v| v.as_str())).unwrap_or("").to_string(),
    };
    assert!(decomp.contains("showinfo:587//100000001") && decomp.contains("fitting:587:434;1::"));

    let fittings = rpc(&ctx, &mut s1, "charFittingMgr", "GetFittings", &[PyRep::Integer(90_000_001)]).await.expect("GetFittings");
    assert!(format!("{fittings:?}").contains("Hyperlink Rifter"));
}

#[tokio::test]
async fn test_t8_atomic_rollback_all_stores_on_rpc_and_wal_failure() {

    let db_path = temp_sqlite_path("t8_atomic");
    let repo = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
    let ctx = ServerContext::with_repository(repo).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let demo = WorldRepository::with_demo_seed().with_snapshot(|s| s.clone());
    ctx.db.with_mut_snapshot(|snap| *snap = demo);
    crate::common::pin_clock(&ctx);

    let mut sess = SessionState::new(7110);
    let _ = rpc(&ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(90_000_001)]).await.expect("SelectCharacterID");

    let bal_before = ctx.db.get_character(90_000_001).unwrap().balance;
    let items_before = ctx.db.with_snapshot(|snap| snap.items.len());
    let ledger_before = ctx.db.with_snapshot(|snap| snap.mining_ledger.len());
    let contracts_before = ctx.db.with_snapshot(|snap| snap.contracts.len());

    let fault_res: Result<(), String> = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.balance = IskCents(123); }
        snap.items.insert(999_888_777, InventoryItemRecord {
            item_id: 999_888_777, type_id: 34, owner_id: 90_000_001, location_id: JITA_STATION_ID,
            flag: InventoryFlag::Hangar, quantity: 500, singleton: false, version: 1, ..Default::default()
        });
        snap.mining_ledger.push(MiningLedgerRecord {
            character_id: 90_000_001, solar_system_id: JITA_SYSTEM_ID,
            type_id: 1230, quantity: 9_999, date: "2026-10-23".into(), timestamp_unix: 1_700_000_000,
        });
        Err("injected multi-store failure".to_string())
    });
    assert!(fault_res.is_err());

    let mut seed = 0x5EED_1234_5678_9ABCu64;
    for step in 0..16u64 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let r: Result<(), String> = ctx.db.try_with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&90_000_001) {
                ch.balance = IskCents((seed % 1_000_000) as i64);
            }
            snap.items.insert(999_888_000 + step as i64, InventoryItemRecord {
                item_id: 999_888_000 + step as i64, type_id: 34, owner_id: 90_000_001,
                location_id: JITA_STATION_ID, flag: InventoryFlag::Hangar,
                quantity: (seed % 500 + 1) as i32, singleton: false, version: 1, ..Default::default()
            });
            Err(format!("randomized fault step {step}"))
        });
        assert!(r.is_err());
    }

    let rpc_fail = rpc(&ctx, &mut sess, "contractProxy", "CreateContract", &[
        PyRep::Integer(1), PyRep::Integer(0), PyRep::Integer(0), PyRep::Integer(1440), PyRep::Integer(1),
        PyRep::Integer(JITA_STATION_ID), PyRep::Integer(JITA_STATION_ID),
        PyRep::Real(1_000.0), PyRep::Real(999_999_999_999.0), PyRep::Real(0.0),
        PyRep::String("Atomic Rollback".into()), PyRep::String(String::new()),
        PyRep::List(vec![PyRep::Integer(100_000_003)]),
    ]).await;
    assert!(rpc_fail.is_err());

    assert_eq!(ctx.db.get_character(90_000_001).unwrap().balance, bal_before);
    assert_eq!(ctx.db.with_snapshot(|snap| snap.items.len()), items_before);
    assert_eq!(ctx.db.with_snapshot(|snap| snap.mining_ledger.len()), ledger_before);
    assert_eq!(ctx.db.with_snapshot(|snap| snap.contracts.len()), contracts_before);
    assert_eq!(ctx.db.get_item(100_000_003).unwrap().flag, InventoryFlag::Hangar);
    cleanup_sqlite_path(&db_path);
}

#[tokio::test]
async fn test_t9_no_transient_active_cycle_attrs_persisted_on_restart() {

    let db_path = temp_sqlite_path("t9_transient");
    let (ship_id, active_mod_id, mutated_mod_id) = (100_000_001_i64, 880_004_001_i64, 880_004_002_i64);

    {
        let repo = Arc::new(WorldRepository::open_sqlite(&db_path).expect("open sqlite"));
        let ctx = ServerContext::with_repository(repo).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
        let demo = WorldRepository::with_demo_seed().with_snapshot(|s| s.clone());
        ctx.db.with_mut_snapshot(|snap| {
            *snap = demo;
            snap.module_active_states.insert(active_mod_id);
            if let Some(ship) = snap.items.get_mut(&ship_id) {
                ship.dynamic_attributes.insert(267, 0.15);
                ship.dynamic_attributes.insert(271, 0.05);
            }
            snap.items.insert(active_mod_id, InventoryItemRecord {
                item_id: active_mod_id, type_id: 434, owner_id: 90_000_001, location_id: ship_id,
                flag: InventoryFlag::MedSlot0, quantity: 1, singleton: true, version: 1,
                ..Default::default()
            });
            snap.items.insert(mutated_mod_id, InventoryItemRecord {
                item_id: mutated_mod_id, type_id: 434, owner_id: 90_000_001, location_id: ship_id,
                flag: InventoryFlag::MedSlot1, quantity: 1, singleton: true, version: 1,
                dynamic_attributes: [(2114u16, 1.0), (30u16, 45.0)].into_iter().collect(),
                ..Default::default()
            });
        });
    }

    let repo2 = Arc::new(WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
    let ctx2 = ServerContext::with_repository(repo2).with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx2.db.with_snapshot(|snap| {
        assert!(snap.module_active_states.is_empty());
        let ship = snap.items.get(&ship_id).expect("active ship item");
        assert!(!ship.dynamic_attributes.contains_key(&267));
        assert!(!ship.dynamic_attributes.contains_key(&271));

        let mutated = snap.items.get(&mutated_mod_id).expect("mutated item");
        assert_eq!(mutated.dynamic_attributes.get(&2114).copied(), Some(1.0));
        assert_eq!(mutated.dynamic_attributes.get(&30).copied(), Some(45.0));
    });
    cleanup_sqlite_path(&db_path);
}
