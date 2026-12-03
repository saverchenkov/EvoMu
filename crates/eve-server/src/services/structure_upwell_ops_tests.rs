//! Unit tests for `structure_upwell_ops` (unanchor/rename, reinforce schedule update, asset safety, structure descriptions, guests, hangar view, clone counts, and access helpers).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use crate::services::station_structure::structure_lifecycle::{
    self, STATE_ARMOR_REINFORCED, STATE_SHIELD_VULNERABLE,
};
use eve_db::{CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents, UpwellStructureRecord};
use eve_machonet::{service_roles, SessionState};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}

fn make_session(char_id: i64, corp_id: i64, structure_id: Option<i64>, role: u64) -> SessionState {
    let mut s = SessionState::new(750);
    s.user_id = Some(char_id as u64);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(30000142);
    s.structure_id = structure_id;
    s.role = role;
    s.corp_role = u64::MAX;
    s
}

fn seed_upwell_fixture(ctx: &ServerContext, char_id: i64, corp_id: i64, sid: i64) {
    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = { let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp_id;
            __corp.name = format!("Upwell Corp {corp_id}");
            __corp.ticker = "UPW".into();
            __corp.ceo_id = char_id;
            __corp.hq_station_id = Some(60003760);
            __corp.tax_rate = 0.05;
            __corp.members = HashSet::from([char_id]);
            __corp.set_division_balance(1, IskCents(500_000_000));
            __corp };
        corp.ensure_wallet_divisions();
        corp.set_division_balance(1, IskCents(500_000_000));
        snap.corporations.insert(corp_id, corp);

        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.name = format!("Manager {char_id}");
        ch.corporation_id = corp_id;
        ch.alliance_id = None;
        ch.solar_system_id = 30000142;
        ch.station_id = None;
        ch.structure_id = Some(sid);
        ch.active_ship_id = 88001;
        ch.home_station_id = sid;
        ch.balance = IskCents(500_000_000);
        snap.characters.insert(char_id, ch);

        snap.structures.insert(
            sid,
            UpwellStructureRecord {
                structure_id: sid,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: 30000142,
                name: "Initial Astrahus".into(),
                position: [1_000_000_000.0, 0.0, 0.0],
                state: STATE_SHIELD_VULNERABLE.into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 500_000.0,
                armor_hp: 500_000.0,
                hull_hp: 500_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
}

#[tokio::test(flavor = "current_thread")]
async fn unanchor_cancel_rename_description_and_reinforce_schedule_work() {
    let ctx = test_ctx();
    let sid = 10_000_920_001i64;
    seed_upwell_fixture(&ctx, 7501, 98750, sid);
    let mut sess = make_session(7501, 98750, Some(sid), 1);
    let kw = HashMap::new();

    // Unanchor sets timer & evicts home station back to NPC station
    let unanchor_res = handle(
        &ctx,
        &mut sess,
        "structureDeployment",
        "Unanchor",
        &[PyRep::Integer(sid)],
        &kw,
    )
    .await
    .unwrap()
    .expect("unanchor");
    assert!(matches!(unanchor_res, PyRep::KeyVal(_)));
    ctx.db.with_snapshot(|snap| {
        assert_ne!(snap.characters[&7501].home_station_id, sid);
        assert!(load_ext_state(snap).unanchoring_until_unix.contains_key(&sid));
    });

    // Duplicate unanchor rejected while timer active
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "structureDeployment",
            "Unanchor",
            &[PyRep::Integer(sid)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "StructureAlreadyUnanchoring"
    );

    // Cancel unanchor
    let cancel_res = handle(
        &ctx,
        &mut sess,
        "structureDeployment",
        "CancelUnanchor",
        &[PyRep::Integer(sid)],
        &kw,
    )
    .await
    .unwrap()
    .expect("cancel unanchor");
    assert!(matches!(cancel_res, PyRep::KeyVal(_)));

    // Rename & set/get description
    let _ = handle(
        &ctx,
        &mut sess,
        "structureDeployment",
        "RenameStructure",
        &[PyRep::Integer(sid), PyRep::String("Fortress Prime".into())],
        &kw,
    )
    .await
    .unwrap()
    .expect("rename");
    let _ = handle(
        &ctx,
        &mut sess,
        "structureDirectory",
        "SetStructureDescription",
        &[PyRep::Integer(sid), PyRep::String("Public Market Hub".into())],
        &kw,
    )
    .await
    .unwrap()
    .expect("set desc");
    let desc = handle(
        &ctx,
        &mut sess,
        "structureDirectory",
        "GetStructureDescription",
        &[PyRep::Integer(sid)],
        &kw,
    )
    .await
    .unwrap()
    .expect("get desc");
    assert_eq!(desc.as_str(), Some("Public Market Hub"));

    // Invalid reinforce schedule rejected; valid queues pending update & applies after delay
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "structureVulnerability",
            "UpdateReinforceTimesFromClient",
            &[PyRep::Integer(sid), PyRep::Integer(25), PyRep::Integer(6)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidReinforceSchedule"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&sid).unwrap().state = STATE_ARMOR_REINFORCED.into();
        snap.structures.get_mut(&sid).unwrap().state = STATE_SHIELD_VULNERABLE.into();
        let prof = structure_lifecycle::structure_profile(&ctx, 35832).unwrap();
        let st = snap.structures.get_mut(&sid).unwrap();
        st.shield_hp = prof.shield_hp;
        st.armor_hp = prof.armor_hp;
    });
    let queue_res = handle(
        &ctx,
        &mut sess,
        "structureVulnerability",
        "UpdateReinforceTimesFromClient",
        &[PyRep::Integer(sid), PyRep::Integer(20), PyRep::Integer(6)],
        &kw,
    )
    .await
    .unwrap()
    .expect("queue reinforce update");
    assert!(matches!(queue_res, PyRep::KeyVal(_)));
    let delay = reinforce_change_delay_secs(&ctx, 30000142);
    let future_now = ctx.now_unix() + delay + 10;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        apply_pending_reinforce_schedule(&ctx, snap, &mut ext, sid, future_now);
        assert!(!ext.pending_reinforce_schedule.contains_key(&sid));
    });
}

#[tokio::test(flavor = "current_thread")]
async fn asset_safety_manual_move_gm_eject_delivery_and_auto_delivery_work() {
    let ctx = test_ctx();
    let sid1 = 10_000_925_001i64;
    let sid2 = 10_000_925_002i64;
    seed_upwell_fixture(&ctx, 7601, 98760, sid1);
    ctx.db.with_mut_snapshot(|snap| {
        let mut st2 = snap.structures[&sid1].clone();
        st2.structure_id = sid2;
        st2.name = "Destination Citadel".into();
        snap.structures.insert(sid2, st2);
        snap.items.insert(
            89101,
            InventoryItemRecord {
                item_id: 89101,
                type_id: 4051,
                owner_id: 7601,
                location_id: sid1,
                flag: InventoryFlag::Hangar,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            89102,
            InventoryItemRecord {
                item_id: 89102,
                type_id: 4051,
                owner_id: 98760,
                location_id: sid1,
                flag: InventoryFlag::CorpSAG1,
                quantity: 50,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    // Undocked session so manual personal asset safety move is allowed
    let mut sess = make_session(7601, 98760, None, service_roles::ROLE_GMH);
    let kw = HashMap::new();

    // Move personal assets & corp assets to safety
    let wrap_personal_rep = handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "MovePersonalAssetsToSafety",
        &[PyRep::Integer(30000142), PyRep::Integer(sid1)],
        &kw,
    )
    .await
    .unwrap()
    .expect("move personal");
    let wrap_personal = match &wrap_personal_rep {
        PyRep::KeyVal(kv) => kv.get("wrapID").and_then(|v| v.as_i64()).expect("wrapID"),
        _ => panic!("expected KeyVal"),
    };

    let _wrap_corp = handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "MoveCorpAssetsToSafety",
        &[PyRep::Integer(30000142), PyRep::Integer(sid1)],
        &kw,
    )
    .await
    .unwrap()
    .expect("move corp");

    // Query wraps for character, corp, wrap names, and candidate structures
    let char_wraps = handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "GetItemsInSafetyForCharacter",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .expect("char wraps");
    assert!(matches!(char_wraps, PyRep::List(ref l) if !l.is_empty()));

    assert!(handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "GetItemsInSafetyForCorp",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    assert!(handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "GetWrapNames",
        &[PyRep::List(vec![PyRep::Integer(wrap_personal)])],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());
    assert!(handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "GetStructuresICanDeliverTo",
        &[PyRep::Integer(30000142)],
        &kw,
    )
    .await
    .unwrap()
    .is_ok());

    // Early delivery rejected; GM MoveEjectTimeGM accelerates timer so MoveSafetyWrapToStructure succeeds
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "structureAssetSafety",
            "MoveSafetyWrapToStructure",
            &[PyRep::Integer(wrap_personal), PyRep::Integer(sid2)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "AssetSafetyCooldownActive"
    );

    let _ = handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "MoveEjectTimeGM",
        &[PyRep::Integer(wrap_personal), PyRep::Integer(ctx.now_unix() as i64)],
        &kw,
    )
    .await
    .unwrap()
    .expect("gm move eject");

    let deliver_res = handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "MoveSafetyWrapToStructure",
        &[PyRep::Integer(wrap_personal), PyRep::Integer(sid2)],
        &kw,
    )
    .await
    .unwrap()
    .expect("deliver wrap");
    assert!(matches!(deliver_res, PyRep::KeyVal(_)));
    assert_eq!(ctx.db.with_snapshot(|s| s.items[&89101].location_id), sid2);

    // Backdate remaining corp wrap past 20d to trigger auto-delivery
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        for w in ext.asset_safety_wraps.values_mut() {
            if w.delivered_to_id.is_none() {
                w.created_unix = 0;
            }
        }
        save_ext_state(snap, &ext);
    });
    sync_auto_delivered_asset_safety_wraps(&ctx);
    ctx.db.with_snapshot(|s| {
        let ext = load_ext_state(s);
        assert!(ext.asset_safety_wraps.values().any(|w| w.auto_delivered));
    });
}

#[tokio::test(flavor = "current_thread")]
async fn guests_hangar_view_clones_and_structure_access_profile_helpers_work() {
    let ctx = test_ctx();
    let sid = 10_000_928_001i64;
    seed_upwell_fixture(&ctx, 7701, 98770, sid);
    ctx.db.with_mut_snapshot(|snap| {
        let mut ch2 = snap.characters[&7701].clone();
        ch2.character_id = 7702;
        ch2.corporation_id = 98999;
        snap.characters.insert(7702, ch2);
        snap.corporations.insert(
            98999,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = 98999;
                __corp.name = "Outsider Corp".into();
                __corp.ticker = "OUT".into();
                __corp },
        );
    });
    let mut sess = make_session(7701, 98770, Some(sid), 1);
    let kw = HashMap::new();

    // Guests & HangarView & NumClones
    let guests = handle(&ctx, &mut sess, "structureGuests", "GetGuests", &[PyRep::Integer(sid)], &kw)
        .await
        .unwrap()
        .expect("get guests");
    let PyRep::Dict(guest_entries) = &guests else {
        panic!("expected Dict from structureGuests.GetGuests, got {guests:?}");
    };
    assert_eq!(guest_entries.len(), 2);
    assert_eq!(guest_entries[0].0, PyRep::Integer(7701));
    assert_eq!(
        guest_entries[0].1,
        PyRep::Tuple(vec![PyRep::Integer(98770), PyRep::None, PyRep::None])
    );
    assert_eq!(guest_entries[1].0, PyRep::Integer(7702));
    assert_eq!(
        guest_entries[1].1,
        PyRep::Tuple(vec![PyRep::Integer(98999), PyRep::None, PyRep::None])
    );

    let mut undocked_sess = make_session(7702, 98999, None, 2);
    let empty_none = handle(&ctx, &mut undocked_sess, "structureGuests", "GetGuests", &[PyRep::None], &kw)
        .await
        .unwrap()
        .expect("get guests with None structureID");
    assert_eq!(empty_none, PyRep::Dict(Vec::new()));

    let hangar = handle(
        &ctx,
        &mut sess,
        "structureHangarViewMgr",
        "GetMyHangarViewState",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .expect("hangar view");
    assert!(matches!(hangar, PyRep::KeyVal(_)));

    let clones = handle(
        &ctx,
        &mut sess,
        "jumpCloneSvc",
        "GetNumClonesInPilotsStructure",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .expect("num clones");
    assert!(matches!(clones, PyRep::Integer(_)));

    // Configure & modify access profile nodes + evaluate character access + credit corp div1
    configure_structure_access_profile(
        &ctx,
        &sess,
        sid,
        Some(true),
        &[],
        &[],
        &[98999],
        &[98770],
    )
    .expect("configure access profile");
    modify_structure_access_node(&ctx, &sess, sid, 7702, false, true).expect("modify access node");

    ctx.db.with_snapshot(|snap| {
        assert!(evaluate_character_structure_access(&ctx, snap, sid, 7701));
        assert!(!evaluate_character_structure_access(&ctx, snap, sid, 7799));
    });

    let now_u = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        credit_structure_owner_corp_div1(
            snap,
            98770,
            IskCents(25_000_000),
            85,
            "StructureServiceFee",
            7701,
            "Test service fee".into(),
            now_u,
        );
    });
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.corporations[&98770].master_wallet_balance(), IskCents(525_000_000));
    });
}

#[tokio::test]
async fn test_hangar_view_state_covers_v24_upkeep_damage_and_timer_fields() {
    let ctx = test_ctx();
    let now: u64 = 1_700_000_000;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(now)));

    let corp_id = 98_780_i64;
    let char_id = 95_000_780_i64;
    let st_id = 1_000_990_001_i64;
    let ship_id = 1_900_990_001_i64;
    let mod_id = 1_900_990_002_i64;
    let kw = HashMap::new();

    ctx.db
        .provision_gm_account("hangar_1069", "secret", char_id, "Hangar Tester");
    let uid = ctx.db.with_snapshot(|snap| snap.characters[&char_id].user_id);
    ctx.db
        .acquire_online_lock_with_computer_hash(uid, 106_901, Some(char_id), None, true, now)
        .expect("online lock");

    let profile = structure_lifecycle::structure_profile(&ctx, 35_834).expect("Keepstar profile");
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            corp_id,
            CorporationRecord::new(corp_id, "Hangar Test Corp", "HTC", char_id),
        );
        snap.structures.insert(
            st_id,
            UpwellStructureRecord {
                structure_id: st_id,
                type_id: 35_834, // Keepstar
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "Test Keepstar".into(),
                position: [10_000.0, 0.0, 0.0],
                state: STATE_SHIELD_VULNERABLE.into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: profile.shield_hp * 0.5,
                armor_hp: profile.armor_hp * 0.25,
                hull_hp: profile.hull_hp * 0.75,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 606, // Velator
                owner_id: char_id,
                location_id: st_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    let mut sess = SessionState {
        user_id: Some(uid),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        structure_id: Some(st_id),
        station_id: Some(st_id),
        ship_id: Some(ship_id),
        role: service_roles::ROLE_PLAYER,
        ..Default::default()
    };

    // 1. LowPower Keepstar (no online service module) with fractional damage and idle timers.
    let low_power = handle(&ctx, &mut sess, "structureHangarViewMgr", "GetMyHangarViewState", &[], &kw)
        .await
        .unwrap()
        .expect("hangar view");
    let PyRep::KeyVal(kv) = &low_power else {
        panic!("expected KeyVal, got {low_power:?}");
    };
    assert_eq!(kv["characterID"].as_i64(), Some(char_id));
    assert_eq!(kv["structureID"].as_i64(), Some(st_id));
    assert_eq!(kv["structureTypeID"].as_i64(), Some(35_834));
    assert_eq!(kv["shipID"].as_i64(), Some(ship_id));
    assert_eq!(kv["shipTypeID"].as_i64(), Some(606));
    assert_eq!(kv["upkeepState"].as_i64(), Some(2));
    assert_eq!(kv["operatingState"].as_i64(), Some(110));
    assert_eq!(kv["state"].as_i64(), Some(110));
    let PyRep::Tuple(dmg) = &kv["damageState"] else {
        panic!("damageState must be a 3-tuple");
    };
    assert_eq!(dmg.len(), 3);
    assert!((dmg[0].as_f64().unwrap() - 0.5).abs() < 1e-9);
    assert!((dmg[1].as_f64().unwrap() - 0.25).abs() < 1e-9);
    assert!((dmg[2].as_f64().unwrap() - 0.75).abs() < 1e-9);
    assert_eq!(kv["timerProgress"], PyRep::None);
    assert_eq!(kv["timerIsProgressing"].as_bool(), Some(false));
    assert_eq!(kv["timerIsPaused"].as_bool(), Some(false));
    assert_eq!(kv["timerEndAt"], PyRep::None);

    // 2. FullPower Keepstar (online Standup Cloning Center I service module) + shared dock notification parity.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 35_894,
                owner_id: corp_id,
                location_id: st_id,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mod_id, true);
    });
    let full_power = handle(&ctx, &mut sess, "structureHangarViewMgr", "GetMyHangarViewState", &[], &kw)
        .await
        .unwrap()
        .expect("hangar view");
    let PyRep::KeyVal(kv_full) = &full_power else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv_full["upkeepState"].as_i64(), Some(1));

    let _ = ctx.drain_notifications_for_char(char_id);
    emit_structure_dock_notifications(&ctx, st_id, char_id, corp_id, None, None, 35_834, ship_id);
    let notifs = ctx.drain_notifications_for_char(char_id);
    let hv_notif = notifs
        .into_iter()
        .find(|n| n.event == "OnHangarViewStateUpdated")
        .expect("OnHangarViewStateUpdated emitted");
    assert_eq!(hv_notif.args.len(), 2);
    assert_eq!(hv_notif.args[0].as_i64(), Some(st_id));
    assert_eq!(hv_notif.args[1], full_power);

    // 3. Abandoned Keepstar after 7+ days in low power.
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_online_states.remove(&mod_id);
        snap.items.remove(&mod_id);
        let mut ext = load_ext_state(snap);
        ext.lifecycle
            .entry(st_id)
            .or_default()
            .low_power_since_unix = Some(now - (structure_lifecycle::ABANDON_AFTER_LOW_POWER_SECS + 60));
        save_ext_state(snap, &ext);
    });
    let abandoned = build_hangar_view_state(&ctx, char_id, st_id, Some(ship_id), None);
    let PyRep::KeyVal(kv_aband) = &abandoned else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv_aband["upkeepState"].as_i64(), Some(3));

    // 4. ArmorReinforced with active reinforcement timer.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.state = STATE_ARMOR_REINFORCED.into();
            st.reinforced_until_unix = now + 3_600;
        }
        let mut ext = load_ext_state(snap);
        let entry = ext.lifecycle.entry(st_id).or_default();
        entry.low_power_since_unix = None;
        entry.armor_reinforce_secs_applied = Some(7_200);
        save_ext_state(snap, &ext);
    });
    let reinforced = build_hangar_view_state(&ctx, char_id, st_id, Some(ship_id), None);
    let PyRep::KeyVal(kv_rf) = &reinforced else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv_rf["operatingState"].as_i64(), Some(111));
    assert_eq!(kv_rf["state"].as_i64(), Some(111));
    assert_eq!(kv_rf["upkeepState"].as_i64(), Some(2));
    assert!((kv_rf["timerProgress"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    assert_eq!(kv_rf["timerIsProgressing"].as_bool(), Some(true));
    assert_eq!(kv_rf["timerIsPaused"].as_bool(), Some(false));
    assert_eq!(
        kv_rf["timerEndAt"].as_i64(),
        Some(crate::sp6_lifecycle::unix_to_filetime(now + 3_600))
    );

    // 5. Active armor repair timer.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&st_id) {
            st.state = structure_lifecycle::STATE_ARMOR_VULNERABLE.into();
            st.reinforced_until_unix = 0;
        }
        let mut ext = load_ext_state(snap);
        ext.lifecycle.entry(st_id).or_default().repair_until_unix =
            Some(now + (structure_lifecycle::REPAIR_SHIELD_ARMOR_SECS / 2));
        save_ext_state(snap, &ext);
    });
    let repairing = build_hangar_view_state(&ctx, char_id, st_id, Some(ship_id), None);
    let PyRep::KeyVal(kv_rep) = &repairing else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv_rep["operatingState"].as_i64(), Some(112));
    assert!((kv_rep["timerProgress"].as_f64().unwrap() - 0.5).abs() < 1e-9);
    assert_eq!(kv_rep["timerIsProgressing"].as_bool(), Some(true));
    assert_eq!(kv_rep["timerIsPaused"].as_bool(), Some(false));
    assert_eq!(
        kv_rep["timerEndAt"].as_i64(),
        Some(crate::sp6_lifecycle::unix_to_filetime(
            now + (structure_lifecycle::REPAIR_SHIELD_ARMOR_SECS / 2)
        ))
    );

    // 6. Synthetic fallback when structure is absent from snapshot.
    let fallback = build_hangar_view_state(&ctx, char_id, 9_999_999_999, None, Some(35_834));
    let PyRep::KeyVal(kv_fb) = &fallback else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv_fb["structureTypeID"].as_i64(), Some(35_834));
    assert_eq!(kv_fb["shipID"], PyRep::None);
    assert_eq!(kv_fb["shipTypeID"], PyRep::None);
    assert_eq!(kv_fb["upkeepState"].as_i64(), Some(2));
    assert_eq!(kv_fb["operatingState"].as_i64(), Some(110));
    assert_eq!(kv_fb["timerIsProgressing"].as_bool(), Some(false));
    assert_eq!(kv_fb["timerIsPaused"].as_bool(), Some(false));
}

#[tokio::test]
async fn get_items_in_safety_for_corp_enforces_accountant_or_director() {
    let ctx = test_ctx();
    let corp_id = 98_000_851;
    let ceo_id = 90_000_851;
    let dir_id = 90_000_852;
    let acct_id = 90_000_853;
    let cfg_id = 90_000_854;
    let plain_id = 90_000_855;
    let unseeded_corp_id = 98_000_852;
    let unseeded_plain_id = 90_000_856;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "SafetyRbacCorp".into();
        corp.ticker = "SRBC".into();
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, dir_id, acct_id, cfg_id, plain_id]);
        corp.member_roles.insert(dir_id, eve_db::corp_roles::ROLE_DIRECTOR);
        corp.member_roles
            .insert(acct_id, eve_db::corp_roles::ROLE_ACCOUNTANT);
        corp.member_roles
            .insert(cfg_id, eve_db::corp_roles::ROLE_CONFIG_EQUIPMENT);
        snap.corporations.insert(corp_id, corp);

        for (cid, coid) in [
            (ceo_id, corp_id),
            (dir_id, corp_id),
            (acct_id, corp_id),
            (cfg_id, corp_id),
            (plain_id, corp_id),
            (unseeded_plain_id, unseeded_corp_id),
        ] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    corporation_id: coid,
                    ..Default::default()
                },
            );
        }
        let mut ext = load_ext_state(snap);
        ext.asset_safety_wraps.insert(
            7_900_851,
            AssetSafetyWrapRecord {
                wrap_id: 7_900_851,
                owner_id: corp_id,
                is_corp: true,
                source_structure_id: 1_090_000_851,
                source_structure_name: "Test Fortizar".into(),
                solar_system_id: 30_000_142,
                created_unix: 1_000,
                deliverable_after_unix: 2_000,
                nearest_npc_station_id: Some(60_003_760),
                delivered_to_id: None,
                auto_delivered: false,
                retrieval_fee_paid: false,
                item_ids: vec![1],
                estimated_value_isk: 1_000.0,
            },
        );
        save_ext_state(snap, &ext);
    });

    let kw = HashMap::new();
    for (cid, label) in [(ceo_id, "ceo"), (dir_id, "director"), (acct_id, "accountant")] {
        let mut sess = make_session(cid, corp_id, None, service_roles::ROLE_PLAYER);
        sess.corp_role = 0;
        let PyRep::List(rows) = handle(
            &ctx,
            &mut sess,
            "structureAssetSafety",
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_or_else(|e| panic!("{label} must be permitted: {e:?}")) else {
            panic!("expected List from GetItemsInSafetyForCorp");
        };
        assert_eq!(rows.len(), 1, "{label} should see corporate safety wrap");
    }

    for (cid, label) in [(plain_id, "roleless"), (cfg_id, "config_equipment_only")] {
        let mut sess = make_session(cid, corp_id, None, service_roles::ROLE_PLAYER);
        sess.corp_role = 0;
        let err = handle(
            &ctx,
            &mut sess,
            "structureAssetSafety",
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "CorpRoleDenied", "unexpected error for {label}");
    }

    // Player corp >= 98M without snap.corporations record still enforces session.corp_role.
    let mut unseeded_denied = make_session(unseeded_plain_id, unseeded_corp_id, None, service_roles::ROLE_PLAYER);
    unseeded_denied.corp_role = 0;
    assert_eq!(
        handle(
            &ctx,
            &mut unseeded_denied,
            "structureAssetSafety",
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
}

#[tokio::test]
async fn get_items_in_safety_for_corp_rejects_npc_corp_and_omitted_members() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let corp_id = 98_000_859_i64;
    let ceo_id = 90_000_859_i64;
    let omitted_id = 90_000_860_i64;
    let npc_char_id = 90_000_861_i64;
    let npc_corp_id = 1_000_009_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Safety Member Guard Corp".into();
        corp.ticker = "SMGC".into();
        corp.ceo_id = ceo_id;
        corp.members.insert(ceo_id);
        corp.member_roles
            .insert(omitted_id, eve_db::corp_roles::ROLE_ACCOUNTANT);
        corp.ensure_wallet_divisions();
        snap.corporations.insert(corp_id, corp);

        snap.characters.insert(
            omitted_id,
            eve_db::CharacterRecord {
                character_id: omitted_id,
                corporation_id: corp_id,
                ..Default::default()
            },
        );
        snap.characters.insert(
            npc_char_id,
            eve_db::CharacterRecord {
                character_id: npc_char_id,
                corporation_id: npc_corp_id,
                ..Default::default()
            },
        );
    });

    // Non-GM pilot in an NPC corp, unseeded < 98M corp, or unseeded >= 98M corp is denied even with ROLE_ACCOUNTANT.
    for cid in [npc_corp_id, 500_001_i64, 98_777_999_i64] {
        let mut sess = make_session(90_000_862, cid, None, service_roles::ROLE_PLAYER);
        sess.corp_role = u64::MAX;
        assert_eq!(
            handle(
                &ctx,
                &mut sess,
                "structureAssetSafety",
                "GetItemsInSafetyForCorp",
                &[],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "CorpRoleDenied"
        );
    }

    // Pilot omitted from non-empty corp.members is denied even with ROLE_ACCOUNTANT in session & DB.
    let mut omitted_sess = make_session(omitted_id, corp_id, None, service_roles::ROLE_PLAYER);
    omitted_sess.corp_role = eve_db::corp_roles::ROLE_ACCOUNTANT;
    assert_eq!(
        handle(
            &ctx,
            &mut omitted_sess,
            "structureAssetSafety",
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );

    // Stale session.corporation_id pointing to a player corp cannot bypass DB NPC corp membership.
    let mut stale_sess = make_session(npc_char_id, corp_id, None, service_roles::ROLE_PLAYER);
    stale_sess.corp_role = u64::MAX;
    assert_eq!(
        handle(
            &ctx,
            &mut stale_sess,
            "structureAssetSafety",
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CorpRoleDenied"
    );
}

#[tokio::test]
async fn asset_safety_wrap_names_and_delivery_db_first_rbac() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let corp_id = 98_200_101_i64;
    let npc_corp_id = 1_000_002_i64;
    let ceo_id = 90_200_101_i64;
    let plain_id = 90_200_102_i64;
    let omitted_id = 90_200_103_i64;
    let npc_char_id = 90_200_104_i64;
    let sid = 1_040_200_101_i64;
    let dest_station_id = 60_003_760_i64;
    let corp_wrap_id = 950_200_101_i64;
    let npc_wrap_id = 950_200_102_i64;
    let corp_item_id = 950_200_201_i64;
    let npc_item_id = 950_200_202_i64;

    seed_upwell_fixture(&ctx, ceo_id, corp_id, sid);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.members.insert(plain_id);
            corp.member_roles
                .insert(omitted_id, eve_db::corp_roles::ROLE_DIRECTOR);
        }
        for (cid, coid) in [
            (plain_id, corp_id),
            (omitted_id, corp_id),
            (npc_char_id, npc_corp_id),
        ] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    corporation_id: coid,
                    ..Default::default()
                },
            );
        }
        for (iid, oid) in [(corp_item_id, corp_id), (npc_item_id, npc_corp_id)] {
            snap.items.insert(
                iid,
                eve_db::InventoryItemRecord {
                    item_id: iid,
                    type_id: 34,
                    owner_id: oid,
                    location_id: corp_wrap_id,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: 5,
                    ..Default::default()
                },
            );
        }
        let mut ext = load_ext_state(snap);
        ext.asset_safety_wraps.insert(
            corp_wrap_id,
            AssetSafetyWrapRecord {
                wrap_id: corp_wrap_id,
                owner_id: corp_id,
                is_corp: true,
                source_structure_id: sid,
                source_structure_name: "Corp Fortizar".into(),
                solar_system_id: 30_000_142,
                created_unix: 0,
                deliverable_after_unix: 0,
                delivered_to_id: None,
                estimated_value_isk: 1_000.0,
                item_ids: vec![corp_item_id],
                nearest_npc_station_id: Some(dest_station_id),
                auto_delivered: false,
                retrieval_fee_paid: false,
            },
        );
        ext.asset_safety_wraps.insert(
            npc_wrap_id,
            AssetSafetyWrapRecord {
                wrap_id: npc_wrap_id,
                owner_id: npc_corp_id,
                is_corp: true,
                source_structure_id: sid,
                source_structure_name: "NPC Wrap".into(),
                solar_system_id: 30_000_142,
                created_unix: 0,
                deliverable_after_unix: 0,
                delivered_to_id: None,
                estimated_value_isk: 1_000.0,
                item_ids: vec![npc_item_id],
                nearest_npc_station_id: Some(dest_station_id),
                auto_delivered: false,
                retrieval_fee_paid: false,
            },
        );
        save_ext_state(snap, &ext);
    });

    // 1. Plain corp member with stale session.corp_role = u64::MAX is denied GetItemsInSafetyForCorp, GetWrapNames, and MoveSafetyWrapToStructure.
    let mut plain_sess = make_session(plain_id, corp_id, None, service_roles::ROLE_PLAYER);
    plain_sess.corp_role = u64::MAX;
    assert_eq!(
        handle(&ctx, &mut plain_sess, "structureAssetSafety", "GetItemsInSafetyForCorp", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "CorpRoleDenied"
    );
    assert_eq!(
        handle(
            &ctx,
            &mut plain_sess,
            "structureAssetSafety",
            "GetWrapNames",
            &[PyRep::Integer(corp_wrap_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Dict(vec![])
    );
    assert_eq!(
        handle(
            &ctx,
            &mut plain_sess,
            "structureAssetSafety",
            "MoveSafetyWrapToStructure",
            &[PyRep::Integer(corp_wrap_id), PyRep::Integer(dest_station_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );

    // 2. Character omitted from non-empty corp.members (even with DB ROLE_DIRECTOR) cannot read corp wrap names or deliver it.
    let mut omitted_sess = make_session(omitted_id, corp_id, None, service_roles::ROLE_PLAYER);
    omitted_sess.corp_role = u64::MAX;
    assert_eq!(
        handle(
            &ctx,
            &mut omitted_sess,
            "structureAssetSafety",
            "GetWrapNames",
            &[PyRep::Integer(corp_wrap_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Dict(vec![])
    );
    assert_eq!(
        handle(
            &ctx,
            &mut omitted_sess,
            "structureAssetSafety",
            "MoveSafetyWrapToStructure",
            &[PyRep::Integer(corp_wrap_id), PyRep::Integer(dest_station_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );

    // 3. NPC-corp character (even with DB npc_corp wrap match and u64::MAX session role) is denied wrap names and delivery.
    let mut npc_sess = make_session(npc_char_id, npc_corp_id, None, service_roles::ROLE_PLAYER);
    npc_sess.corp_role = u64::MAX;
    assert_eq!(
        handle(
            &ctx,
            &mut npc_sess,
            "structureAssetSafety",
            "GetWrapNames",
            &[PyRep::Integer(npc_wrap_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Dict(vec![])
    );
    assert_eq!(
        handle(
            &ctx,
            &mut npc_sess,
            "structureAssetSafety",
            "MoveSafetyWrapToStructure",
            &[PyRep::Integer(npc_wrap_id), PyRep::Integer(dest_station_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );

    // 4. Corp CEO with session.corp_role = 0 can inspect corp wrap name and deliver the wrap.
    let mut ceo_sess = make_session(ceo_id, corp_id, None, service_roles::ROLE_PLAYER);
    ceo_sess.corp_role = 0;
    assert_eq!(
        handle(
            &ctx,
            &mut ceo_sess,
            "structureAssetSafety",
            "GetWrapNames",
            &[PyRep::Integer(corp_wrap_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Dict(vec![(
            PyRep::Integer(corp_wrap_id),
            PyRep::String("Corp Fortizar".into())
        )])
    );
    let delivered = handle(
        &ctx,
        &mut ceo_sess,
        "structureAssetSafety",
        "MoveSafetyWrapToStructure",
        &[PyRep::Integer(corp_wrap_id), PyRep::Integer(dest_station_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        delivered.dict_get("wrapID").and_then(PyRep::as_i64),
        Some(corp_wrap_id)
    );
}

#[tokio::test]
async fn move_corp_assets_to_safety_enforces_db_first_rbac_and_rejects_stale_uninserted_and_npc() {
    let ctx = test_ctx();
    let kw = HashMap::new();
    let corp_id = 98_200_301_i64;
    let unreg_corp_id = 98_200_399_i64;
    let npc_corp_id = 1_000_009_i64;
    let ceo_id = 90_200_301_i64;
    let plain_id = 90_200_302_i64;
    let omitted_id = 90_200_303_i64;
    let unreg_char_id = 90_200_304_i64;
    let npc_char_id = 90_200_305_i64;
    let sid_corp = 10_000_926_301_i64;
    let sid_unreg = 10_000_926_302_i64;
    let sid_npc = 10_000_926_303_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "Safety Move Guard Corp".into();
        corp.ticker = "SMVC".into();
        corp.ceo_id = ceo_id;
        corp.members = HashSet::from([ceo_id, plain_id]);
        corp.member_roles.insert(omitted_id, eve_db::corp_roles::ROLE_DIRECTOR);
        corp.ensure_wallet_divisions();
        snap.corporations.insert(corp_id, corp);

        for (cid, owner_corp) in [
            (ceo_id, corp_id),
            (plain_id, corp_id),
            (omitted_id, corp_id),
            (unreg_char_id, unreg_corp_id),
            (npc_char_id, npc_corp_id),
        ] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    corporation_id: owner_corp,
                    ..Default::default()
                },
            );
        }

        for (sid, owner_corp, item_id) in [
            (sid_corp, corp_id, 991_201_i64),
            (sid_unreg, unreg_corp_id, 991_202_i64),
            (sid_npc, npc_corp_id, 991_203_i64),
        ] {
            snap.structures.insert(
                sid,
                UpwellStructureRecord {
                    structure_id: sid,
                    type_id: 35832,
                    owner_corp_id: owner_corp,
                    solar_system_id: 30_000_142,
                    name: format!("Safety Guard Struct {sid}"),
                    position: [1_000_000_000.0, 0.0, 0.0],
                    state: STATE_SHIELD_VULNERABLE.into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    shield_hp: 500_000.0,
                    armor_hp: 500_000.0,
                    hull_hp: 500_000.0,
                    reinforced_until_unix: 0,
                    last_damage_tick: 0,
                    last_damage_unix: 0,
                    self_destruct_at_unix: None,
                },
            );
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id: 34,
                    owner_id: owner_corp,
                    location_id: sid,
                    flag: InventoryFlag::CorpSAG1,
                    quantity: 100,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    // 1. Plain member with stale session.corp_role = ROLE_DIRECTOR is rejected.
    let mut plain_sess = make_session(plain_id, corp_id, None, service_roles::ROLE_PLAYER);
    plain_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        handle(
            &ctx,
            &mut plain_sess,
            "structureAssetSafety",
            "MoveCorpAssetsToSafety",
            &[PyRep::Integer(30_000_142), PyRep::Integer(sid_corp)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );

    // 2. Character omitted from non-empty corp.members (even with DB ROLE_DIRECTOR) is rejected.
    let mut omitted_sess = make_session(omitted_id, corp_id, None, service_roles::ROLE_PLAYER);
    omitted_sess.corp_role = u64::MAX;
    assert_eq!(
        handle(
            &ctx,
            &mut omitted_sess,
            "structureAssetSafety",
            "MoveCorpAssetsToSafety",
            &[PyRep::Integer(30_000_142), PyRep::Integer(sid_corp)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );

    // 3. Uninserted player corp (>= 98M) and NPC corp are rejected even with session ROLE_DIRECTOR.
    let mut unreg_sess = make_session(unreg_char_id, unreg_corp_id, None, service_roles::ROLE_PLAYER);
    unreg_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        handle(
            &ctx,
            &mut unreg_sess,
            "structureAssetSafety",
            "MoveCorpAssetsToSafety",
            &[PyRep::Integer(30_000_142), PyRep::Integer(sid_unreg)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );
    let mut npc_sess = make_session(npc_char_id, npc_corp_id, None, service_roles::ROLE_PLAYER);
    npc_sess.corp_role = u64::MAX;
    assert_eq!(
        handle(
            &ctx,
            &mut npc_sess,
            "structureAssetSafety",
            "MoveCorpAssetsToSafety",
            &[PyRep::Integer(30_000_142), PyRep::Integer(sid_npc)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InsufficientCorpRoles"
    );

    // 4. Seeded corp CEO with session.corp_role = 0 succeeds.
    let mut ceo_sess = make_session(ceo_id, corp_id, None, service_roles::ROLE_PLAYER);
    ceo_sess.corp_role = 0;
    let moved = handle(
        &ctx,
        &mut ceo_sess,
        "structureAssetSafety",
        "MoveCorpAssetsToSafety",
        &[PyRep::Integer(30_000_142), PyRep::Integer(sid_corp)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(moved.dict_get("ownerID").and_then(PyRep::as_i64), Some(corp_id));
}

#[tokio::test(flavor = "current_thread")]
async fn structure_guests_get_guests_enforces_db_authz_and_is_read_pure() {
    let ctx = test_ctx();
    let (corp_id, rival_corp_id, npc_corp_id) = (98_780_001_i64, 98_780_002_i64, 1_000_035_i64);
    let (sid, dead_sid, npc_sid, missing_sid) = (
        10_000_980_001_i64,
        10_000_980_002_i64,
        10_000_980_003_i64,
        10_000_980_999_i64,
    );
    let (
        ceo_id,
        station_mgr_id,
        director_id,
        roleless_id,
        operator_id,
        excluded_dir_id,
        docked_guest_id,
        outsider_id,
        gm_id,
        npc_char_id,
    ) = (
        78_101_i64,
        78_102_i64,
        78_103_i64,
        78_104_i64,
        78_106_i64,
        78_110_i64,
        78_105_i64,
        78_107_i64,
        78_108_i64,
        78_109_i64,
    );

    seed_upwell_fixture(&ctx, ceo_id, corp_id, sid);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&ceo_id) {
            ch.structure_id = None;
        }
        let corp = snap.corporations.get_mut(&corp_id).unwrap();
        corp.members.extend([
            ceo_id,
            station_mgr_id,
            director_id,
            roleless_id,
            operator_id,
        ]);
        corp.member_roles
            .insert(station_mgr_id, eve_db::corp_roles::ROLE_STATION_MANAGER);
        corp.member_roles
            .insert(director_id, eve_db::corp_roles::ROLE_DIRECTOR);
        corp.member_roles.insert(roleless_id, 0);
        corp.member_roles
            .insert(operator_id, eve_db::corp_roles::ROLE_STARBASE_OPERATOR);
        corp.member_roles
            .insert(excluded_dir_id, eve_db::corp_roles::ROLE_DIRECTOR);

        let mut rival_corp = CorporationRecord::default();
        rival_corp.corporation_id = rival_corp_id;
        rival_corp.name = "Rival Corp".into();
        rival_corp.ticker = "RIV".into();
        rival_corp.ceo_id = outsider_id;
        rival_corp.members = HashSet::from([docked_guest_id, outsider_id, gm_id]);
        snap.corporations.insert(rival_corp_id, rival_corp);

        let base_ch = snap.characters[&ceo_id].clone();
        for (cid, c_corp, c_struct) in [
            (station_mgr_id, corp_id, None),
            (director_id, corp_id, None),
            (roleless_id, corp_id, None),
            (operator_id, corp_id, None),
            (excluded_dir_id, corp_id, None),
            (docked_guest_id, rival_corp_id, Some(sid)),
            (outsider_id, rival_corp_id, None),
            (gm_id, rival_corp_id, None),
            (npc_char_id, npc_corp_id, None),
        ] {
            let mut ch = base_ch.clone();
            ch.character_id = cid;
            ch.user_id = cid as u64;
            ch.name = format!("GuestAuth {cid}");
            ch.corporation_id = c_corp;
            ch.structure_id = c_struct;
            snap.characters.insert(cid, ch);
        }

        let mut dead_st = snap.structures[&sid].clone();
        dead_st.structure_id = dead_sid;
        dead_st.state = "Destroyed".into();
        snap.structures.insert(dead_sid, dead_st);

        let mut npc_st = snap.structures[&sid].clone();
        npc_st.structure_id = npc_sid;
        npc_st.owner_corp_id = npc_corp_id;
        snap.structures.insert(npc_sid, npc_st);
    });

    let kw = HashMap::new();
    let commits_before = ctx.db.tx_commit_count();
    let epoch_before = ctx.db.state_epoch();

    // Unauthenticated session rejected.
    let mut unauth_sess = SessionState::new(901);
    assert!(
        handle(&ctx, &mut unauth_sess, "structureGuests", "GetGuests", &[PyRep::Integer(sid)], &kw)
            .await
            .unwrap()
            .is_err()
    );

    // Undocked with None structureID preserves empty Dict.
    let mut undocked_none = make_session(outsider_id, rival_corp_id, None, service_roles::ROLE_PLAYER);
    undocked_none.corp_role = 0;
    assert_eq!(
        handle(&ctx, &mut undocked_none, "structureGuests", "GetGuests", &[PyRep::None], &kw)
            .await
            .unwrap()
            .expect("None structure_id returns empty dict"),
        PyRep::Dict(Vec::new())
    );

    // Authorized callers: DB-docked rival guest, undocked CEO, StationManager, Director, and GM.
    for (cid, corp, role) in [
        (docked_guest_id, rival_corp_id, service_roles::ROLE_PLAYER),
        (ceo_id, corp_id, service_roles::ROLE_PLAYER),
        (station_mgr_id, corp_id, service_roles::ROLE_PLAYER),
        (director_id, corp_id, service_roles::ROLE_PLAYER),
        (gm_id, rival_corp_id, service_roles::ROLE_GM_DEFAULT),
    ] {
        let mut s = make_session(cid, corp, None, role);
        s.corp_role = 0; // Prove DB authority, not session.corp_role
        let res = handle(&ctx, &mut s, "structureGuests", "GetGuests", &[PyRep::Integer(sid)], &kw)
            .await
            .unwrap()
            .expect("authorized GetGuests must succeed");
        let PyRep::Dict(entries) = res else {
            panic!("expected Dict from GetGuests, got {res:?}");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].0, PyRep::Integer(docked_guest_id));
    }

    // Cross-corp outsider with spoofed session.corporation_id, corp_role, and structure_id is rejected read-purely.
    let mut spoof_sess = make_session(outsider_id, corp_id, Some(sid), service_roles::ROLE_PLAYER);
    spoof_sess.corp_role = u64::MAX;
    for arg in [PyRep::Integer(sid), PyRep::None] {
        let err = handle(&ctx, &mut spoof_sess, "structureGuests", "GetGuests", &[arg], &kw)
            .await
            .unwrap()
            .expect_err("cross-corp spoofed GetGuests must fail");
        assert_eq!(err.code, "StructureOwnershipViolation");
        assert_eq!(
            err.client_error.as_deref(),
            Some(&eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied))
        );
    }

    // Cross-corp outsider probing destroyed structure gets OwnershipViolation (does not leak destroyed state).
    let mut outsider_sess = make_session(outsider_id, rival_corp_id, None, service_roles::ROLE_PLAYER);
    outsider_sess.corp_role = 0;
    assert_eq!(
        handle(&ctx, &mut outsider_sess, "structureGuests", "GetGuests", &[PyRep::Integer(dead_sid)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "StructureOwnershipViolation"
    );

    // Undocked roleless corp member, defense-only StarbaseOperator, excluded corp member, and NPC-corp member all rejected.
    for (cid, corp, target_sid) in [
        (roleless_id, corp_id, sid),
        (operator_id, corp_id, sid),
        (excluded_dir_id, corp_id, sid),
        (npc_char_id, npc_corp_id, npc_sid),
    ] {
        let mut s = make_session(cid, corp, None, service_roles::ROLE_PLAYER);
        s.corp_role = u64::MAX;
        let err = handle(&ctx, &mut s, "structureGuests", "GetGuests", &[PyRep::Integer(target_sid)], &kw)
            .await
            .unwrap()
            .expect_err("unqualified undocked caller must be rejected");
        assert_eq!(err.code, "StructureOwnershipViolation");
    }

    // Authorized CEO sees StructureDestroyed on destroyed structure and StructureNotFound on missing/invalid IDs.
    let mut ceo_sess = make_session(ceo_id, corp_id, None, service_roles::ROLE_PLAYER);
    ceo_sess.corp_role = 0;
    assert_eq!(
        handle(&ctx, &mut ceo_sess, "structureGuests", "GetGuests", &[PyRep::Integer(dead_sid)], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "StructureDestroyed"
    );
    for bad_id in [missing_sid, 0, -5] {
        assert_eq!(
            handle(&ctx, &mut ceo_sess, "structureGuests", "GetGuests", &[PyRep::Integer(bad_id)], &kw)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "StructureNotFound"
        );
    }
    assert!(
        handle(&ctx, &mut ceo_sess, "structureGuests", "GetGuests", &[PyRep::String("bad".into())], &kw)
            .await
            .unwrap()
            .is_err()
    );

    assert_eq!(ctx.db.tx_commit_count(), commits_before);
    assert_eq!(ctx.db.state_epoch(), epoch_before);
}

#[test]
fn require_structure_control_role_at_rejects_npc_zero_unregistered_and_non_members() {
    let ctx = test_ctx();
    let now = ctx.now_unix();
    let corp_id = 98_476_001i64;
    let other_corp_id = 98_476_002i64;
    let corp_legacy_empty = 98_476_003i64;
    let corp_assign_only = 98_476_004i64;
    let corp_title_only = 98_476_005i64;
    let registered_npc_corp = 1_000_199i64;
    let unregistered_corp_id = 98_476_099i64;
    let sid = 1_094_760_000_001i64;

    let ceo_id = 9_476_001i64;
    let op_id = 9_476_002i64;
    let assigned_op_id = 9_476_003i64;
    let roleless_id = 9_476_004i64;
    let outsider_id = 9_476_005i64;
    let ex_member_id = 9_476_006i64;
    let legacy_char_id = 9_476_007i64;
    let assign_op_id = 9_476_008i64;
    let assign_roleless_id = 9_476_009i64;
    let excluded_role_id = 9_476_010i64;
    let excluded_assign_id = 9_476_011i64;
    let missing_char_id = 9_476_012i64;
    let title_op_id = 9_476_013i64;
    let title_roleless_id = 9_476_014i64;

    ctx.db.with_mut_snapshot(|snap| {
        let base_char = snap.characters.values().next().cloned().expect("seed char");
        for (cid, cid_corp) in [
            (ceo_id, corp_id),
            (op_id, corp_id),
            (assigned_op_id, corp_id),
            (roleless_id, corp_id),
            (outsider_id, other_corp_id),
            (ex_member_id, other_corp_id),
            (legacy_char_id, corp_legacy_empty),
            (assign_op_id, corp_assign_only),
            (assign_roleless_id, corp_assign_only),
            (excluded_role_id, corp_id),
            (excluded_assign_id, corp_id),
            (title_op_id, corp_title_only),
            (title_roleless_id, corp_title_only),
        ] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    corporation_id: cid_corp,
                    ..base_char.clone()
                },
            );
        }

        let mut corp = CorporationRecord::new(corp_id, "HF1476 Ops Corp", "H76", ceo_id);
        for cid in [
            ceo_id,
            op_id,
            assigned_op_id,
            roleless_id,
            ex_member_id,
            missing_char_id,
        ] {
            corp.members.insert(cid);
        }
        corp.member_roles
            .insert(op_id, eve_db::corp_roles::ROLE_STARBASE_OPERATOR);
        corp.member_roles
            .insert(roleless_id, eve_db::corp_roles::ROLE_ACCOUNTANT);
        corp.member_roles
            .insert(ex_member_id, eve_db::corp_roles::ROLE_DIRECTOR);
        corp.member_roles
            .insert(excluded_role_id, eve_db::corp_roles::ROLE_STARBASE_OPERATOR);
        corp.member_roles
            .insert(missing_char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);

        snap.corp_role_assignments.insert(
            (corp_id, assigned_op_id),
            eve_db::CorpMemberRoleAssignment {
                character_id: assigned_op_id,
                roles: eve_db::corp_roles::ROLE_STARBASE_OPERATOR,
                ..Default::default()
            },
        );
        snap.corp_role_assignments.insert(
            (corp_id, excluded_assign_id),
            eve_db::CorpMemberRoleAssignment {
                character_id: excluded_assign_id,
                roles: eve_db::corp_roles::ROLE_DIRECTOR,
                ..Default::default()
            },
        );

        let mut npc_corp =
            CorporationRecord::new(registered_npc_corp, "Registered NPC", "RNPC", ceo_id);
        npc_corp.members.insert(ceo_id);
        snap.corporations.insert(registered_npc_corp, npc_corp);

        let mut legacy_corp = CorporationRecord::new(corp_legacy_empty, "Legacy Empty", "LEM", 0);
        legacy_corp.members.insert(legacy_char_id);
        snap.corporations.insert(corp_legacy_empty, legacy_corp);

        let mut assign_corp = CorporationRecord::new(corp_assign_only, "Assign Only", "AO", 0);
        assign_corp.members.insert(assign_op_id);
        assign_corp.members.insert(assign_roleless_id);
        snap.corporations.insert(corp_assign_only, assign_corp);
        snap.corp_role_assignments.insert(
            (corp_assign_only, assign_op_id),
            eve_db::CorpMemberRoleAssignment {
                character_id: assign_op_id,
                roles: eve_db::corp_roles::ROLE_STARBASE_OPERATOR,
                ..Default::default()
            },
        );

        let mut title_corp = CorporationRecord::new(corp_title_only, "Title Only", "TO", 0);
        title_corp.members.insert(title_op_id);
        title_corp.members.insert(title_roleless_id);
        snap.corporations.insert(corp_title_only, title_corp);
        let gov = snap.corp_governance.entry(corp_title_only).or_default();
        gov.titles.insert(
            1,
            (
                "Structure Gunner".into(),
                eve_db::corp_roles::ROLE_STARBASE_OPERATOR,
            ),
        );
        gov.member_titles.insert(title_op_id, 1);
    });

    let mk_st = |owner_corp_id: i64| UpwellStructureRecord {
        structure_id: sid,
        type_id: 35_832,
        owner_corp_id,
        solar_system_id: 30_000_142,
        state: "ShieldVulnerable".into(),
        quantum_core_installed: true,
        ..Default::default()
    };

    ctx.db.with_snapshot(|snap| {
        let st_ok = mk_st(corp_id);
        assert!(require_structure_control_role_at(snap, ceo_id, &st_ok, now).is_ok());
        assert!(require_structure_control_role_at(snap, op_id, &st_ok, now).is_ok());
        assert!(require_structure_control_role_at(snap, assigned_op_id, &st_ok, now).is_ok());

        for denied in [
            roleless_id,
            outsider_id,
            ex_member_id,
            excluded_role_id,
            excluded_assign_id,
            missing_char_id,
        ] {
            let err = require_structure_control_role_at(snap, denied, &st_ok, now)
                .expect_err("non-member, roleless member, excluded member, or missing character must be denied");
            assert_eq!(err.code, "CorpRoleDenied");
        }

        for invalid_corp in [0, -1, 1_000_009, registered_npc_corp, unregistered_corp_id] {
            let st_bad = mk_st(invalid_corp);
            let err = require_structure_control_role_at(snap, ceo_id, &st_bad, now)
                .expect_err("invalid owner corp must fail closed");
            assert_eq!(err.code, "CorpRoleDenied");
        }

        let st_assign = mk_st(corp_assign_only);
        assert!(require_structure_control_role_at(snap, assign_op_id, &st_assign, now).is_ok());
        let err = require_structure_control_role_at(snap, assign_roleless_id, &st_assign, now)
            .expect_err("role assignment table counts as populated role registry");
        assert_eq!(err.code, "CorpRoleDenied");

        let st_legacy = mk_st(corp_legacy_empty);
        let err = require_structure_control_role_at(snap, legacy_char_id, &st_legacy, now)
            .expect_err("CEO-less/roleless corp member must fail closed without control role");
        assert_eq!(err.code, "CorpRoleDenied");

        let st_title = mk_st(corp_title_only);
        assert!(require_structure_control_role_at(snap, title_op_id, &st_title, now).is_ok());
        let err = require_structure_control_role_at(snap, title_roleless_id, &st_title, now)
            .expect_err("roleless member in title-governed corp must fail closed");
        assert_eq!(err.code, "CorpRoleDenied");
    });
}

#[test]
fn indexed_upwell_market_safety_and_ownership_transfer_avoid_full_table_walks() {
    let ctx = test_ctx();
    let char_id = 75_901_i64;
    let corp_a = 98_901_i64;
    let corp_b = 98_902_i64;
    let sid = 10_000_990_001_i64;
    let active_ship_id = 75_910_i64;
    let eligible_item_id = 75_911_i64;
    let eligible_box_id = 75_912_i64;
    let eligible_child_id = 75_913_i64;
    let locked_box_id = 75_914_i64;
    let locked_child_id = 75_915_i64;
    let mkt_service_id = 75_916_i64;
    let hi_mod_id = 75_917_i64;
    let mod_charge_id = 75_918_i64;
    let fuel_id = 75_919_i64;
    let corp_hangar_id = 75_920_i64;

    seed_upwell_fixture(&ctx, char_id, corp_a, sid);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(st) = snap.structures.get_mut(&sid) {
            st.type_id = 35_833;
        }
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.active_ship_id = active_ship_id;
        }
        let mut target_corp = CorporationRecord::new(corp_b, "Buyer Corp", "BYR", char_id);
        target_corp.members.insert(char_id);
        snap.corporations.insert(corp_b, target_corp);

        for &(item_id, type_id, owner_id, location_id, flag) in &[
            (active_ship_id, 587_u32, char_id, sid, InventoryFlag::Hangar),
            (eligible_item_id, 34_u32, char_id, sid, InventoryFlag::Hangar),
            (eligible_box_id, 23_u32, char_id, sid, InventoryFlag::Hangar),
            (eligible_child_id, 34_u32, char_id, eligible_box_id, InventoryFlag::Cargo),
            (locked_box_id, 23_u32, char_id, sid, InventoryFlag::Hangar),
            (locked_child_id, 34_u32, char_id, locked_box_id, InventoryFlag::Locked),
            (mkt_service_id, 35_892_u32, corp_a, sid, InventoryFlag::ServiceSlot0),
            (hi_mod_id, 440_u32, corp_a, sid, InventoryFlag::HiSlot0),
            (mod_charge_id, 178_u32, corp_a, hi_mod_id, InventoryFlag::HiSlot0),
            (fuel_id, 4247_u32, corp_a, sid, InventoryFlag::StructureFuel),
            (corp_hangar_id, 34_u32, corp_a, sid, InventoryFlag::Hangar),
        ] {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id,
                    location_id,
                    flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let mut sess = make_session(char_id, corp_a, None, 1);
    ctx.db.with_snapshot(|s| s.reset_full_table_walk_counts());

    ctx.db.with_snapshot(|snap| {
        assert!(structure_allows_market_orders(&ctx, snap, sid));
        assert_eq!(snap.full_table_walk_counts(), (0, 0));
    });
    handle_move_assets_to_safety(
        &ctx,
        &mut sess,
        &[PyRep::Integer(30_000_142), PyRep::Integer(sid)],
        false,
    )
    .expect("personal asset safety must succeed");
    // `WorldRepository::with_mut_snapshot` runs `delta_commit_listener` post-commit hooks
    // (`delta_item_corp::resolve_online_non_transitioned_corp_recipients`) that walk `characters`;
    // verify zero `.items` full-table walks across the commit boundary.
    assert_eq!(
        ctx.db.with_snapshot(|snap| snap.full_table_walk_counts().0),
        0
    );
    ctx.db
        .try_with_mut_snapshot(|snap| {
            snap.reset_full_table_walk_counts();
            let res =
                transfer_structure_corp_ownership_in_snap(snap, sid, corp_a, corp_b, 30_000_142);
            assert_eq!(snap.full_table_walk_counts(), (0, 0));
            res
        })
        .expect("structure ownership transfer must succeed");

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&active_ship_id].location_id, sid);
        assert_eq!(snap.items[&locked_box_id].location_id, sid);
        assert_ne!(snap.items[&eligible_item_id].location_id, sid);
        assert_ne!(snap.items[&eligible_box_id].location_id, sid);
        assert_eq!(snap.items[&hi_mod_id].owner_id, corp_b);
        assert_eq!(snap.items[&mod_charge_id].owner_id, corp_b);
        assert_eq!(snap.items[&fuel_id].owner_id, corp_b);
        assert_eq!(snap.items[&corp_hangar_id].owner_id, corp_a);
        assert_eq!(snap.full_table_walk_counts().0, 0);
    });
}

#[tokio::test(flavor = "current_thread")]
async fn asset_safety_getters_are_read_only_and_tick_drives_auto_delivery() {
    let ctx = test_ctx();
    let owner_id = 7901i64;
    let outsider_id = 7902i64;
    let npc_char_id = 7903i64;
    let corp_id = 98_790i64;
    let sid = 10_000_929_001i64;
    let wrap_id = 940_790_001i64;
    let corp_wrap_id = 940_790_002i64;
    seed_upwell_fixture(&ctx, owner_id, corp_id, sid);
    let now = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        let mut outsider = snap.characters[&owner_id].clone();
        outsider.character_id = outsider_id;
        outsider.corporation_id = 98_791;
        outsider.structure_id = None;
        snap.characters.insert(outsider_id, outsider);
        let mut npc_char = snap.characters[&owner_id].clone();
        npc_char.character_id = npc_char_id;
        npc_char.corporation_id = 1_000_044;
        npc_char.structure_id = None;
        snap.characters.insert(npc_char_id, npc_char);
        let mut ext = load_ext_state(snap);
        ext.asset_safety_wraps.insert(
            wrap_id,
            AssetSafetyWrapRecord {
                wrap_id,
                owner_id,
                is_corp: false,
                source_structure_id: sid,
                source_structure_name: "Overdue Personal Citadel".into(),
                solar_system_id: 30_000_142,
                created_unix: now.saturating_sub(ASSET_SAFETY_AUTO_DELIVERY_SECS + 60),
                deliverable_after_unix: now.saturating_sub(ASSET_SAFETY_DELIVERY_DELAY_SECS),
                delivered_to_id: None,
                item_ids: vec![89101],
                estimated_value_isk: 1_000_000.0,
                nearest_npc_station_id: Some(60_003_760),
                auto_delivered: false,
                retrieval_fee_paid: false,
            },
        );
        ext.asset_safety_wraps.insert(
            corp_wrap_id,
            AssetSafetyWrapRecord {
                wrap_id: corp_wrap_id,
                owner_id: corp_id,
                is_corp: true,
                source_structure_id: sid,
                source_structure_name: "Overdue Corp Citadel".into(),
                solar_system_id: 30_000_142,
                created_unix: now.saturating_sub(ASSET_SAFETY_AUTO_DELIVERY_SECS + 60),
                deliverable_after_unix: now.saturating_sub(ASSET_SAFETY_DELIVERY_DELAY_SECS),
                delivered_to_id: None,
                item_ids: vec![89102],
                estimated_value_isk: 2_000_000.0,
                nearest_npc_station_id: Some(60_003_760),
                auto_delivered: false,
                retrieval_fee_paid: false,
            },
        );
        save_ext_state(snap, &ext);
    });

    let mut owner_sess = make_session(owner_id, corp_id, None, 1);
    let mut outsider_sess = make_session(outsider_id, 98_791, None, 2);
    let mut npc_sess = make_session(npc_char_id, 1_000_044, None, 3);
    let kw = HashMap::new();
    let epoch_before = ctx.db.state_epoch();
    let commits_before = ctx.db.tx_commit_count();

    // Unauthorized GetWrapNames & MoveSafetyWrapToStructure must never mutate overdue wraps.
    let unauth_names = ctx
        .dispatch_rpc(
            &mut outsider_sess,
            "structureAssetSafety",
            None,
            "GetWrapNames",
            &[PyRep::List(vec![PyRep::Integer(wrap_id), PyRep::Integer(corp_wrap_id)])],
            &kw,
            None,
        )
        .await
        .expect("unauthorized GetWrapNames returns empty dict");
    assert_eq!(unauth_names, PyRep::Dict(Vec::new()));
    let unauth_move = ctx
        .dispatch_rpc(
            &mut outsider_sess,
            "structureAssetSafety",
            None,
            "MoveSafetyWrapToStructure",
            &[PyRep::Integer(wrap_id), PyRep::Integer(60_003_760)],
            &kw,
            None,
        )
        .await
        .expect_err("outsider MoveSafetyWrapToStructure must reject");
    assert_eq!(unauth_move.code, "NotAssetSafetyWrapOwner");

    // NPC corporation member gets player-corporation denial via single unified auth helper.
    let npc_corp_err = ctx
        .dispatch_rpc(
            &mut npc_sess,
            "structureAssetSafety",
            None,
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
            None,
        )
        .await
        .expect_err("NPC corp member cannot read corp asset safety");
    assert_eq!(npc_corp_err.code, "CorpRoleDenied");
    assert!(npc_corp_err.message.contains("player corporation"));

    // All four asset-safety getters must stay strictly read-only even when wraps are overdue.
    let personal_before = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "structureAssetSafety",
            None,
            "GetItemsInSafetyForCharacter",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetItemsInSafetyForCharacter");
    let PyRep::List(personal_rows) = personal_before else {
        panic!("expected List");
    };
    assert_eq!(personal_rows.len(), 1);
    assert_eq!(personal_rows[0].dict_get("autoDelivered"), Some(&PyRep::Bool(false)));
    assert_eq!(personal_rows[0].dict_get("deliveredToID"), Some(&PyRep::None));

    let corp_before = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "structureAssetSafety",
            None,
            "GetItemsInSafetyForCorp",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetItemsInSafetyForCorp");
    let PyRep::List(corp_rows) = corp_before else {
        panic!("expected List");
    };
    assert_eq!(corp_rows.len(), 1);
    assert_eq!(corp_rows[0].dict_get("autoDelivered"), Some(&PyRep::Bool(false)));

    let owner_names = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "structureAssetSafety",
            None,
            "GetWrapNames",
            &[PyRep::List(vec![PyRep::Integer(wrap_id)])],
            &kw,
            None,
        )
        .await
        .expect("GetWrapNames");
    assert_eq!(
        owner_names,
        PyRep::Dict(vec![(
            PyRep::Integer(wrap_id),
            PyRep::String("Overdue Personal Citadel".into())
        )])
    );
    let _ = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "structureAssetSafety",
            None,
            "GetStructuresICanDeliverTo",
            &[PyRep::Integer(30_000_142)],
            &kw,
            None,
        )
        .await
        .expect("GetStructuresICanDeliverTo");

    assert_eq!(ctx.db.state_epoch(), epoch_before);
    assert_eq!(ctx.db.tx_commit_count(), commits_before);
    ctx.db.with_snapshot(|snap| {
        let ext = load_ext_state(snap);
        assert!(!ext.asset_safety_wraps[&wrap_id].auto_delivered);
        assert!(!ext.asset_safety_wraps[&corp_wrap_id].auto_delivered);
    });

    // Server tick / clock pipeline runs auto-delivery; getters then reflect delivered state.
    ctx.advance_virtual_clock(1);
    let personal_after = ctx
        .dispatch_rpc(
            &mut owner_sess,
            "structureAssetSafety",
            None,
            "GetItemsInSafetyForCharacter",
            &[],
            &kw,
            None,
        )
        .await
        .expect("GetItemsInSafetyForCharacter after tick");
    let PyRep::List(after_rows) = personal_after else {
        panic!("expected List");
    };
    assert_eq!(after_rows[0].dict_get("autoDelivered"), Some(&PyRep::Bool(true)));
    assert_eq!(
        after_rows[0].dict_get("deliveredToID"),
        Some(&PyRep::Integer(60_003_760))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn structure_destroyed_state_enum_handles_mixed_case_consistently() {
    let ctx = test_ctx();
    let char_id = 7951i64;
    let corp_id = 98_795i64;
    let sid_lower = 10_000_929_501i64;
    let sid_upper = 10_000_929_502i64;
    seed_upwell_fixture(&ctx, char_id, corp_id, sid_lower);
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&sid_lower).unwrap().state = "destroyed".into();
        let mut upper = snap.structures[&sid_lower].clone();
        upper.structure_id = sid_upper;
        upper.state = "DESTROYED".into();
        snap.structures.insert(sid_upper, upper);
        snap.characters.get_mut(&char_id).unwrap().structure_id = None;
    });

    let mut sess = make_session(char_id, corp_id, None, 1);
    let kw = HashMap::new();

    for sid in [sid_lower, sid_upper] {
        assert_eq!(
            handle(
                &ctx,
                &mut sess,
                "structureAssetSafety",
                "MovePersonalAssetsToSafety",
                &[PyRep::Integer(30_000_142), PyRep::Integer(sid)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "StructureDestroyed"
        );
        assert_eq!(
            handle(
                &ctx,
                &mut sess,
                "structureDirectory",
                "GetStructureDescription",
                &[PyRep::Integer(sid)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "StructureNotFound"
        );
        assert_eq!(
            handle(
                &ctx,
                &mut sess,
                "structureGuests",
                "GetGuests",
                &[PyRep::Integer(sid)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "StructureDestroyed"
        );
        let transfer_err = ctx
            .db
            .try_with_mut_snapshot(|snap| {
                transfer_structure_corp_ownership_in_snap(snap, sid, corp_id, 98_799, 30_000_142)
            })
            .expect_err("destroyed structure must reject ownership transfer regardless of casing");
        assert_eq!(transfer_err.code, "StructureTransferForbidden");
    }

    let deliver = handle(
        &ctx,
        &mut sess,
        "structureAssetSafety",
        "GetStructuresICanDeliverTo",
        &[PyRep::Integer(30_000_142)],
        &kw,
    )
    .await
    .unwrap()
    .expect("GetStructuresICanDeliverTo");
    let PyRep::Tuple(parts) = deliver else {
        panic!("expected tuple");
    };
    let PyRep::List(entries) = &parts[0] else {
        panic!("expected list");
    };
    assert!(
        !entries.iter().any(|e| matches!(
            e.dict_get("itemID").and_then(PyRep::as_i64),
            Some(id) if id == sid_lower || id == sid_upper
        )),
        "lowercase/uppercase destroyed structures must be excluded from delivery destinations"
    );
}
