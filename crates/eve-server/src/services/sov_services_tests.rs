//! Unit tests for `sov_services` (ADM math, hub ACLs, hub hacks, sov claims, skyhook destruction, contract helpers).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use crate::services::station_structure::structure_upwell_ops::{
    load_ext_state, save_ext_state, AccessGroupRecord,
};
use eve_db::{
    ContractRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    UpwellStructureRecord,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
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

fn sov_session(char_id: i64, corp_id: i64, sys_id: u32, station_id: Option<i64>) -> SessionState {
    let mut s = SessionState::new(9401);
    s.user_id = Some(1);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s.station_id = station_id;
    s
}

#[test]
fn adm_calculation_entosis_scaling_and_hub_resolution() {
    assert_eq!(calculate_adm(0, 0, 0), 1.0);
    assert_eq!(calculate_adm(1, 0, 0), 1.6);
    assert_eq!(calculate_adm(5, 5, 5), 6.0);
    assert_eq!(calculate_adm(99, 99, 99), 6.0);
    assert_eq!(calculate_adm(3, 2, 1), 4.3);

    assert_eq!(scale_entosis_capture_seconds(600, 1.0), 600);
    assert_eq!(scale_entosis_capture_seconds(600, 0.2), 600);
    assert_eq!(scale_entosis_capture_seconds(600, 3.5), 2100);

    let ctx = test_ctx();
    let hub_id = 1_060_000_001_i64;
    let sys_id = 30_000_142_u32;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: 98_000_001,
                solar_system_id: sys_id,
                name: "Test Sov Hub".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                ..Default::default()
            },
        );
        assert_eq!(resolve_sov_hub_id(snap, Some(hub_id), None), Some(hub_id));
        assert_eq!(
            resolve_sov_hub_id(snap, Some(i64::from(sys_id)), None),
            Some(hub_id)
        );
        assert_eq!(resolve_sov_hub_id(snap, None, Some(sys_id)), Some(hub_id));
        assert_eq!(resolve_sov_hub_id(snap, None, None), None);
    });
}

#[test]
fn can_access_sov_hub_fuel_acl_precedence_and_corp_roles() {
    let ctx = test_ctx();
    let hub_id = 1_060_000_010_i64;
    let owner_corp = 98_000_001_i64;
    let other_corp = 98_000_002_i64;
    let ally_id = 99_000_001_i64;
    let char_allowed = 90_000_001_i64;
    let char_blocked = 90_000_002_i64;
    let char_outsider = 90_000_003_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let corp = snap.corporations
            .entry(owner_corp)
            .or_insert_with(|| { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = owner_corp;
                __corp.ceo_id = 90_000_099;
                __corp.alliance_id = Some(ally_id);
                __corp.name = "OwnerCorp".into();
                __corp.ticker = "OWNC".into();
                __corp });
        corp.ceo_id = 90_000_099;
        corp.alliance_id = Some(ally_id);
        corp.member_roles.insert(char_allowed, 0);
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: owner_corp,
                solar_system_id: 30_000_142,
                name: "ACL Sov Hub".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                ..Default::default()
            },
        );

        // No ACL configured: requires owning corp or alliance manager role
        assert!(!can_access_sov_hub_fuel(
            snap,
            hub_id,
            char_allowed,
            owner_corp,
            Some(ally_id),
            0,
            false
        ));
        assert!(can_access_sov_hub_fuel(
            snap,
            hub_id,
            char_allowed,
            owner_corp,
            Some(ally_id),
            eve_db::corp_roles::ROLE_DIRECTOR,
            false
        ));
        assert!(can_access_sov_hub_fuel(
            snap,
            hub_id,
            char_outsider,
            other_corp,
            Some(ally_id),
            eve_db::corp_roles::ROLE_DIRECTOR,
            true
        ));
        assert!(!can_access_sov_hub_fuel(
            snap,
            hub_id,
            char_outsider,
            other_corp,
            Some(ally_id),
            eve_db::corp_roles::ROLE_STATION_MANAGER,
            false
        ));

        // Configure ACL group 77: alliance allowed (+1), char_blocked explicitly blocked (EXCLUDED = 3)
        let mut ext = load_ext_state(snap);
        let mut members = HashMap::new();
        members.insert(ally_id, 1);
        members.insert(char_blocked, 3);
        ext.owner_groups.insert(
            77,
            AccessGroupRecord {
                group_id: 77,
                creator_id: char_allowed,
                owner_corp_id: owner_corp,
                name: "Fuel Access".to_string(),
                description: "Fuel ACL".to_string(),
                members,
            },
        );
        save_ext_state(snap, &ext);
        snap.sov_runtime.fuel_access_groups.insert(hub_id, 77);

        assert!(can_access_sov_hub_fuel(
            snap,
            hub_id,
            char_outsider,
            other_corp,
            Some(ally_id),
            0,
            false
        ));
        // Character-level block overrides alliance membership
        assert!(!can_access_sov_hub_fuel(
            snap,
            hub_id,
            char_blocked,
            owner_corp,
            Some(ally_id),
            eve_db::corp_roles::ROLE_DIRECTOR,
            false
        ));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn record_hub_hack_claim_system_sovereignty_and_sov_mgr_rpcs() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let hub_id = 1_060_000_020_i64;
    let skyhook_id = 1_060_000_021_i64;
    let ally_id = 99_000_010_i64;

    let (corp_id, null_sys) = ctx.db.with_mut_snapshot(|snap| {
        let cid = snap.characters[&char_id].corporation_id;
        let corp = snap
            .corporations
            .entry(cid)
            .or_insert_with(|| { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = cid;
                __corp.ceo_id = char_id;
                __corp.alliance_id = Some(ally_id);
                __corp.name = "NullSovCorp".into();
                __corp.ticker = "NSOV".into();
                __corp });
        corp.ceo_id = char_id;
        corp.alliance_id = Some(ally_id);
        let nsys = ctx
            .sde
            .solar_systems
            .values()
            .find(|s| s.security_status < 0.0 && s.solar_system_id < 31_000_000)
            .map(|s| s.solar_system_id)
            .unwrap_or(30_000_142);
        snap.system_states.entry(nsys).or_default().solar_system_id = nsys;
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: cid,
                solar_system_id: nsys,
                name: "Null Sov Hub".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: cid,
                solar_system_id: nsys,
                name: "Null Skyhook".to_string(),
                position: [10_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                shield_hp: crate::services::sov_gameplay::SKYHOOK_BASE_SHIELD_HP,
                armor_hp: crate::services::sov_gameplay::SKYHOOK_BASE_ARMOR_HP,
                hull_hp: crate::services::sov_gameplay::SKYHOOK_BASE_HULL_HP,
                ..Default::default()
            },
        );
        (cid, nsys)
    });

    // Claim sovereignty for ally_id
    claim_system_sovereignty_async(&ctx, null_sys, ally_id, corp_id, hub_id)
        .await
        .unwrap();
    // Claiming by another alliance fails
    let conflict = claim_system_sovereignty(&ctx, null_sys, ally_id + 1, corp_id, hub_id).unwrap_err();
    assert_eq!(conflict.code, "CantAnchorStructureRequiresSovereignty");

    // Set & get fuel access group via sovMgr RPC
    ctx.db.with_mut_snapshot(|s| {
        let mut ext = load_ext_state(s);
        let mut members = HashMap::new();
        members.insert(char_id, 1);
        ext.owner_groups.insert(
            42,
            AccessGroupRecord {
                group_id: 42,
                creator_id: char_id,
                owner_corp_id: corp_id,
                name: "Test Fuel ACL".to_string(),
                description: String::new(),
                members,
            },
        );
        save_ext_state(s, &ext);
    });
    let mut sess = sov_session(char_id, corp_id, null_sys, None);
    let kw = HashMap::new();
    let set_grp = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "SetSovHubFuelAccessGroup",
        &[PyRep::Integer(hub_id), PyRep::Integer(42)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(set_grp, PyRep::Integer(42));

    let get_grp = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(hub_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(get_grp, PyRep::Integer(42));

    // Record hub hack & verify is_hub_hacked + ArmorReinforced state
    assert!(!is_hub_hacked(&ctx, hub_id));
    record_hub_hack(&ctx, null_sys, hub_id, 600);
    assert!(is_hub_hacked(&ctx, hub_id));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.structures[&hub_id].state, "ArmorReinforced");
    });

    // SetSkyhook hackable & reagents
    set_skyhook_reagents(&ctx, skyhook_id, TYPE_SUPERIONIC_ICE, 750);
    set_skyhook_hackable(&ctx, null_sys, skyhook_id, true);
    read_sov_runtime(&ctx, |rt| {
        assert_eq!(rt.skyhook_hackable.get(&skyhook_id), Some(&true));
        assert_eq!(
            rt.skyhook_reagents.get(&skyhook_id),
            Some(&(TYPE_SUPERIONIC_ICE, 750))
        );
    });

    // DestroySkyhooks removes selected corp-owned skyhook(s)
    let destroyed = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::List(vec![PyRep::Integer(skyhook_id)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(destroyed, PyRep::Integer(1));
    ctx.db.with_snapshot(|s| {
        assert!(!s.structures.contains_key(&skyhook_id));
    });
}

#[test]
fn contract_notification_dismissal_bulk_delete_and_dockable_items() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let station_id = 60_003_760_i64;
    let mut sess = sov_session(char_id, corp_id, 30_000_142, Some(station_id));

    let (cid_del, cid_with_bid, item_in_hangar) = ctx.db.with_mut_snapshot(|s| {
        s.next_entity_id += 1;
        let iid1 = s.next_entity_id;
        s.items.insert(
            iid1,
            InventoryItemRecord {
                item_id: iid1,
                type_id: 34,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Locked,
                quantity: 100,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        s.next_entity_id += 1;
        let iid_hangar = s.next_entity_id;
        s.items.insert(
            iid_hangar,
            InventoryItemRecord {
                item_id: iid_hangar,
                type_id: 587,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        s.next_entity_id += 1;
        let c1 = s.next_entity_id;
        s.contracts.insert(
            c1,
            ContractRecord {
                contract_id: c1,
                issuer_id: char_id,
                contract_type: "ItemExchange".to_string(),
                status: "Outstanding".to_string(),
                start_station_id: station_id,
                end_station_id: station_id,
                reward: IskCents::from_isk(500),
                item_ids: vec![iid1],
                ..Default::default()
            },
        );
        s.next_entity_id += 1;
        let c2 = s.next_entity_id;
        s.contracts.insert(
            c2,
            ContractRecord {
                contract_id: c2,
                issuer_id: char_id,
                contract_type: "Auction".to_string(),
                status: "Outstanding".to_string(),
                start_station_id: station_id,
                end_station_id: station_id,
                current_bidder_id: Some(90_000_002),
                ..Default::default()
            },
        );
        (c1, c2, iid_hangar)
    });

    // DeleteContractNotification first time -> true, second time -> false
    assert_eq!(
        handle_contract_delete_notif(
            &ctx,
            &sess,
            "DeleteContractNotification",
            &[PyRep::Integer(cid_del), PyRep::Bool(false)]
        )
        .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(
        handle_contract_delete_notif(
            &ctx,
            &sess,
            "DeleteContractNotification",
            &[PyRep::Integer(cid_del), PyRep::Bool(false)]
        )
        .unwrap(),
        PyRep::Bool(false)
    );

    // DeleteMultipleContracts: cid_del deleted, cid_with_bid (has active bid) failed
    let bulk = handle_contract_delete_multiple(
        &ctx,
        &sess,
        &[PyRep::List(vec![
            PyRep::Integer(cid_del),
            PyRep::Integer(cid_with_bid),
        ])],
    )
    .unwrap();
    if let PyRep::Tuple(parts) = bulk {
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].row_count(), Some(1));
        assert_eq!(parts[1].row_count(), Some(1));
    } else {
        panic!("expected Tuple from DeleteMultipleContracts");
    }

    // GetItemsInDockableLocation excludes active ship_id
    sess.ship_id = Some(item_in_hangar);
    let dock_items = handle_contract_get_items_in_dockable(
        &ctx,
        &sess,
        &[PyRep::Integer(station_id), PyRep::Bool(false)],
    )
    .unwrap();
    if let PyRep::List(list) = dock_items {
        assert!(!list
            .iter()
            .any(|el| el.dict_get("itemID").and_then(PyRep::as_i64) == Some(item_in_hangar)));
    } else {
        panic!("expected List from GetItemsInDockableLocation");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_services_cyno_warp_clone_skyhook_guards_and_corp_contracts() {
    use eve_db::durable_domain_types::{PersistedHubUpgrade, PersistedMercenaryDen, PersistedSovHubData};

    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let sys_id = 30_004_759_u32;
    let station_id = 60_003_760_i64;
    let hub_id = 1_088_000_001_i64;
    let skyhook_id = 1_088_000_002_i64;
    let den_id = 1_088_000_003_i64;
    let struct_inhib_id = 1_088_000_004_i64;
    let now = ctx.now_unix();
    let kw = HashMap::new();

    let (corp_item_cid, corp_item_locked, c_corp, c_missing) = ctx.db.with_mut_snapshot(|s| {
        let c = s.corporations.entry(corp_id).or_default();
        c.corporation_id = corp_id;
        c.ceo_id = char_id;
        c.members.insert(char_id);
        c.member_roles.insert(char_id, u64::MAX);
        s.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Hack Hub".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        s.sov_runtime.sov_hubs.insert(
            hub_id,
            PersistedSovHubData {
                upgrades: vec![PersistedHubUpgrade {
                    type_id: 81_606,
                    online: true,
                    low_power: false,
                }],
                ..Default::default()
            },
        );
        s.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Skyhook".into(),
                state: "Online".into(),
                shield_hp: crate::services::sov_gameplay::SKYHOOK_BASE_SHIELD_HP,
                armor_hp: crate::services::sov_gameplay::SKYHOOK_BASE_ARMOR_HP,
                hull_hp: crate::services::sov_gameplay::SKYHOOK_BASE_HULL_HP,
                ..Default::default()
            },
        );
        s.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                owner_char_id: char_id,
                skyhook_id,
                solar_system_id: sys_id,
                planet_id: 40_000_001,
                type_id: crate::services::sov_gameplay::TYPE_MERCENARY_DEN,
                enabled: true,
                cargo_extraction_enabled: true,
                development_level: 0,
                anarchy_level: 0,
                simulated_at_unix: now,
                infomorphs: 0,
                next_activity_generation_unix: now,
            },
        );
        s.sov_runtime.skyhook_silo_links.insert(skyhook_id, (90_000_099, char_id, now + 300, 100.0));
        s.items.insert(
            777_001,
            InventoryItemRecord {
                item_id: 777_001,
                type_id: 33_476,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                quantity: 1,
                ..Default::default()
            },
        );
        s.structures.insert(
            struct_inhib_id,
            UpwellStructureRecord {
                structure_id: struct_inhib_id,
                type_id: 81_926,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Cyno Suppressor".into(),
                state: "Online".into(),
                fuel_blocks: 100,
                ..Default::default()
            },
        );

        s.next_entity_id += 1;
        let i_cid = s.next_entity_id;
        s.next_entity_id += 1;
        let i_lock = s.next_entity_id;
        s.next_entity_id += 1;
        let cc = s.next_entity_id;
        s.next_entity_id += 1;
        let cm = s.next_entity_id;
        s.items.insert(
            i_cid,
            InventoryItemRecord {
                item_id: i_cid,
                type_id: 34,
                owner_id: corp_id,
                location_id: cc,
                flag: InventoryFlag::Locked,
                quantity: 50,
                ..Default::default()
            },
        );
        s.items.insert(
            i_lock,
            InventoryItemRecord {
                item_id: i_lock,
                type_id: 34,
                owner_id: 0,
                location_id: station_id,
                flag: InventoryFlag::Locked,
                quantity: 25,
                ..Default::default()
            },
        );
        s.contracts.insert(
            cc,
            ContractRecord {
                contract_id: cc,
                issuer_id: other_char,
                issuer_corp_id: corp_id,
                for_corp: true,
                contract_type: "ItemExchange".into(),
                status: "Outstanding".into(),
                start_station_id: station_id,
                end_station_id: station_id,
                item_ids: vec![i_cid, i_lock],
                ..Default::default()
            },
        );
        (i_cid, i_lock, cc, cm)
    });

    // record_hub_hack moves hub to ArmorReinforced and lowers upgrade power
    record_hub_hack(&ctx, sys_id, hub_id, 600);
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.structures[&hub_id].state, "ArmorReinforced");
        assert!(s.sov_runtime.sov_hubs[&hub_id].upgrades[0].low_power);
    });

    // beyonce.GetCynoJammerState returns V24.01 online timestamp when inhibitor/jammer is active
    let mut sess = sov_session(char_id, corp_id, sys_id, None);
    let cyno = handle(&ctx, &mut sess, "beyonce", "GetCynoJammerState", &[PyRep::Integer(i64::from(sys_id))], &kw)
        .await
        .unwrap()
        .unwrap();
    let now_ticks = ctx.now_blueos_filetime_ticks();
    assert!(matches!(cyno, PyRep::Integer(ts) if ts > 0 && ts <= now_ticks), "expected active jammer ticks <= {now_ticks}, got {cyno:?}");

    // handle_reset_last_clone_jump_time error without GM role, NotFound, then success with GM role
    assert_eq!(handle_reset_last_clone_jump_time(&ctx, &sess).unwrap_err().code, "GMRoleRequired");
    let mut gm_sess = sov_session(999_888_777, corp_id, sys_id, None);
    gm_sess.role = u64::MAX;
    assert_eq!(handle_reset_last_clone_jump_time(&ctx, &gm_sess).unwrap_err().code, "NotFound");
    sess.role = u64::MAX;
    assert_eq!(handle_reset_last_clone_jump_time(&ctx, &sess).unwrap(), PyRep::Integer(0));

    // handle_use_warp_vector in space (no structure control) delegates cleanly
    let _ = handle_use_warp_vector(&ctx, &mut sess, &[PyRep::Integer(1)]).await;

    // DestroySkyhooks guards: CantConfigureCorpStationMgrRoleLacking -> InvalidState (active heist) -> SovStructureReinforcedCantPerformOperation -> success
    let mut unauth = sov_session(other_char, corp_id, sys_id, None);
    let skyhook_list = [PyRep::List(vec![PyRep::Integer(skyhook_id)])];
    assert_eq!(
        handle(&ctx, &mut unauth, "sovMgr", "DestroySkyhooks", &skyhook_list, &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "CantConfigureCorpStationMgrRoleLacking"
    );
    assert_eq!(
        handle(&ctx, &mut sess, "sovMgr", "DestroySkyhooks", &skyhook_list, &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidState"
    );
    ctx.db.with_mut_snapshot(|s| {
        s.sov_runtime.skyhook_silo_links.remove(&skyhook_id);
        s.structures.get_mut(&skyhook_id).unwrap().state = "ArmorReinforced".into();
    });
    assert_eq!(
        handle(&ctx, &mut sess, "sovMgr", "DestroySkyhooks", &skyhook_list, &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "SovStructureReinforcedCantPerformOperation"
    );
    ctx.db.with_mut_snapshot(|s| {
        s.structures.get_mut(&skyhook_id).unwrap().state = "Online".into();
    });
    let destroyed = handle(&ctx, &mut sess, "sovMgr", "DestroySkyhooks", &skyhook_list, &kw)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(destroyed, PyRep::Integer(1));
    ctx.db.with_snapshot(|s| {
        assert!(!s.structures.contains_key(&skyhook_id));
        assert!(!s.sov_runtime.mercenary_dens.contains_key(&den_id));
    });

    // handle_contract_delete_multiple for_corp restores escrow items to CorpDeliveries & returns failed missing id (DB-authoritative even when sess.corp_role == 0)
    sess.corp_role = 0;
    let del_res = handle_contract_delete_multiple(
        &ctx,
        &sess,
        &[PyRep::List(vec![PyRep::Integer(c_corp), PyRep::Integer(c_missing)])],
    )
    .unwrap();
    let PyRep::Tuple(parts) = del_res else { panic!("expected Tuple"); };
    assert_eq!(parts[0], PyRep::List(vec![PyRep::Integer(c_corp)]));
    assert_eq!(parts[1], PyRep::List(vec![PyRep::Integer(c_missing)]));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.items[&corp_item_cid].flag, InventoryFlag::CorpDeliveries);
        assert_eq!(s.items[&corp_item_cid].owner_id, corp_id);
        assert_eq!(s.items[&corp_item_locked].flag, InventoryFlag::CorpDeliveries);
        assert_eq!(s.items[&corp_item_locked].owner_id, corp_id);
    });

    // Direct checks for DB-only `effective_contract_helper_corp_roles`
    let bare_corp = 98_999_901_i64;
    ctx.db.with_mut_snapshot(|s| {
        s.corporations.insert(bare_corp, {
            let mut c = CorporationRecord::default();
            c.corporation_id = bare_corp;
            c.ceo_id = char_id;
            c.name = "BareCorp".into();
            c.ticker = "BRC".into();
            c
        });
        // In-corp member of DB-backed corp_id lacking member_roles/corp_role_assignments must still get 0
        s.corporations.get_mut(&corp_id).unwrap().members.insert(other_char);
    });
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            super::effective_contract_helper_corp_roles(
                s,
                999_999_999,
                other_char,
                0
            ),
            None
        );
        assert_eq!(
            super::effective_contract_helper_corp_roles(
                s,
                bare_corp,
                other_char,
                0
            ),
            Some((false, 0))
        );
        assert_eq!(
            super::effective_contract_helper_corp_roles(
                s,
                corp_id,
                other_char,
                0
            ),
            Some((false, 0))
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn destroy_skyhooks_rejects_zero_or_damaged_hp_prunes_mto_and_reconciles_workforce() {
    use crate::services::quasar_sov_hub::star_power_for_system;
    use crate::services::quasar_sov_workforce::{
        exported_amount, imports, systems_within_jumps, WORKFORCE_TRANSFER_MAX_JUMPS,
    };
    use crate::services::sov_gameplay::{
        SKYHOOK_BASE_ARMOR_HP, SKYHOOK_BASE_HULL_HP, SKYHOOK_BASE_SHIELD_HP, TYPE_MERCENARY_DEN,
    };
    use eve_db::{
        PersistedHubUpgrade, PersistedMercenaryActivity, PersistedMercenaryDen,
        PersistedSovHubData, PersistedWorkforceMode,
    };
    use eve_destiny::{Ball, MovementMode};
    use glam::DVec3;

    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let sys_a = 30_000_142_u32;
    let sys_b = *systems_within_jumps(&ctx.sde, sys_a, WORKFORCE_TRANSFER_MAX_JUMPS)
        .keys()
        .find(|&&s| s != sys_a && star_power_for_system(&ctx.sde, s) >= 200)
        .expect("neighbor system with >= 200 star power within jump range");
    let temp_planet = ctx
        .sde
        .celestials_in_system(sys_a)
        .into_iter()
        .find(|c| c.type_id == 11)
        .map(|c| c.celestial_id)
        .expect("Temperate planet in Jita");

    let hub_a = 1_090_000_001_i64;
    let hub_b = 1_090_000_002_i64;
    let skyhook_id = 1_090_000_010_i64;
    let den_id = 1_090_000_020_i64;
    let mto_ball_id = 1_090_000_030_i64;
    let act_uuid = vec![0xD9_u8; 16];
    let act_key: String = act_uuid.iter().map(|b| format!("{b:02x}")).collect();
    let now = ctx.now_unix();
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|s| {
        let corp = s.corporations.entry(corp_id).or_default();
        corp.corporation_id = corp_id;
        corp.ceo_id = char_id;
        corp.members.insert(char_id);
        corp.member_roles.insert(char_id, eve_db::corp_roles::ROLE_DIRECTOR);

        for (hid, sys) in [(hub_a, sys_a), (hub_b, sys_b)] {
            s.structures.insert(
                hid,
                UpwellStructureRecord {
                    structure_id: hid,
                    type_id: TYPE_SOVEREIGNTY_HUB,
                    owner_corp_id: corp_id,
                    solar_system_id: sys,
                    name: format!("Hub {hid}"),
                    state: "Online".into(),
                    ..Default::default()
                },
            );
        }
        s.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_a,
                name: "Skyhook A".into(),
                state: "Online".into(),
                shield_hp: SKYHOOK_BASE_SHIELD_HP,
                armor_hp: SKYHOOK_BASE_ARMOR_HP,
                hull_hp: SKYHOOK_BASE_HULL_HP,
                ..Default::default()
            },
        );
        s.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: corp_id,
                solar_system_id: sys_a,
                name: "Merc Den".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        s.sov_runtime.skyhook_planets.insert(skyhook_id, temp_planet);
        s.sov_runtime.skyhook_active.insert(skyhook_id, true);
        s.sov_runtime.mercenary_den_tax_pct.insert(skyhook_id, 15);
        s.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                owner_char_id: char_id,
                skyhook_id,
                solar_system_id: sys_a,
                planet_id: temp_planet,
                type_id: TYPE_MERCENARY_DEN,
                enabled: true,
                cargo_extraction_enabled: true,
                development_level: 10,
                anarchy_level: 0,
                infomorphs: 50,
                simulated_at_unix: now,
                next_activity_generation_unix: now + 86_400,
            },
        );
        s.sov_runtime.mercenary_activities.insert(
            act_key.clone(),
            PersistedMercenaryActivity {
                uuid: act_uuid.clone(),
                den_id,
                solar_system_id: sys_a,
                dungeon_id: 12_367,
                started: true,
                started_by: char_id,
                expiry_unix: now + 1_800,
                development_impact: 5,
                anarchy_impact: -5,
                infomorph_bonus: 0,
            },
        );
        s.sov_runtime.mto_site_balls.insert(mto_ball_id, act_key.clone());
        s.items.insert(
            mto_ball_id,
            InventoryItemRecord {
                item_id: mto_ball_id,
                type_id: 34,
                owner_id: char_id,
                location_id: i64::from(sys_a),
                quantity: 1,
                ..Default::default()
            },
        );
        s.item_positions.insert(mto_ball_id, [1_000.0, 2_000.0, 3_000.0]);
        s.sov_runtime.sov_hubs.insert(
            hub_a,
            PersistedSovHubData {
                hub_id: hub_a,
                workforce: PersistedWorkforceMode::Export {
                    destination: Some(sys_b),
                    amount: 4_500,
                },
                last_updated_unix: now,
                ..Default::default()
            },
        );
        s.sov_runtime.sov_hubs.insert(
            hub_b,
            PersistedSovHubData {
                hub_id: hub_b,
                workforce: PersistedWorkforceMode::Import { sources: vec![sys_a] },
                upgrades: vec![PersistedHubUpgrade {
                    type_id: 82_499, // 200p, 1_800w
                    online: true,
                    low_power: false,
                }],
                last_updated_unix: now,
                ..Default::default()
            },
        );
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_a);
    for (bid, type_id) in [
        (skyhook_id, TYPE_ORBITAL_SKYHOOK),
        (den_id, TYPE_MERCENARY_DEN),
        (mto_ball_id, 34_u32),
    ] {
        let _ = sys_handle
            .spawn_ball(Ball {
                id: bid,
                type_id,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 0.0,
                mass: 1.0e8,
                radius: 500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            })
            .await;
    }

    let mut sess = sov_session(char_id, corp_id, sys_a, None);
    sess.corp_role |= eve_db::corp_roles::ROLE_DIRECTOR;
    let mut rx = ctx.quasar_gateway.subscribe_session(
        &sess,
        vec![
            "eve_public.sovereignty.hub.api.ResourcesSimulatedNotice".into(),
            "eve_public.sovereignty.resource.transfer.workforce.api.StateChangedNotice".into(),
        ],
        now,
    );

    // 1. Any damage below full SKYHOOK_BASE_{SHIELD,ARMOR,HULL}_HP (including 0.0 and 5_000..9_999) rejects.
    for (shield_hp, armor_hp, hull_hp, label) in [
        (0.0, SKYHOOK_BASE_ARMOR_HP, SKYHOOK_BASE_HULL_HP, "zero shield"),
        (7_500.0, SKYHOOK_BASE_ARMOR_HP, SKYHOOK_BASE_HULL_HP, "partial shield"),
        (SKYHOOK_BASE_SHIELD_HP, 9_999.0, SKYHOOK_BASE_HULL_HP, "damaged armor"),
        (SKYHOOK_BASE_SHIELD_HP, SKYHOOK_BASE_ARMOR_HP, 9_999.0, "damaged hull"),
    ] {
        ctx.db.with_mut_snapshot(|s| {
            let sh = s.structures.get_mut(&skyhook_id).unwrap();
            sh.shield_hp = shield_hp;
            sh.armor_hp = armor_hp;
            sh.hull_hp = hull_hp;
        });
        let err = handle(
            &ctx,
            &mut sess,
            "sovMgr",
            "DestroySkyhooks",
            &[PyRep::List(vec![PyRep::Integer(skyhook_id)])],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(err.code, "SovStructureReinforcedCantPerformOperation", "failed case: {label}");
    }

    // 2. Restore full HP -> DestroySkyhooks succeeds, cleans up Skyhook + Den + MTO + balls + tax,
    //    reconciles workforce (Export -> 0, Hub B -> low_power), and flushes Quasar notices.
    ctx.db.with_mut_snapshot(|s| {
        let sh = s.structures.get_mut(&skyhook_id).unwrap();
        sh.shield_hp = SKYHOOK_BASE_SHIELD_HP;
        sh.armor_hp = SKYHOOK_BASE_ARMOR_HP;
        sh.hull_hp = SKYHOOK_BASE_HULL_HP;
    });
    let res = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::List(vec![PyRep::Integer(skyhook_id)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(res, PyRep::Integer(1));

    ctx.db.with_snapshot(|s| {
        assert!(!s.structures.contains_key(&skyhook_id));
        assert_eq!(s.structures[&den_id].state, "Destroyed");
        assert!(!s.sov_runtime.mercenary_dens.contains_key(&den_id));
        assert!(!s.sov_runtime.mercenary_activities.contains_key(&act_key));
        assert!(!s.sov_runtime.mto_site_balls.contains_key(&mto_ball_id));
        assert!(!s.sov_runtime.mercenary_den_tax_pct.contains_key(&skyhook_id));
        assert!(!s.items.contains_key(&mto_ball_id));
        assert!(!s.item_positions.contains_key(&mto_ball_id));
        assert_eq!(exported_amount(s, hub_a), 0);
        assert_eq!(imports(s, &ctx.sde, hub_b), vec![(sys_a, 0)]);
        assert!(s.sov_runtime.sov_hubs[&hub_b].upgrades[0].low_power);
    });
    let (has_skyhook, has_den, has_mto) = sys_handle
        .test_with_ballpark_async(move |bp| {
            (
                bp.balls.contains_key(&skyhook_id),
                bp.balls.contains_key(&den_id),
                bp.balls.contains_key(&mto_ball_id),
            )
        })
        .await;
    assert!(!has_skyhook);
    assert!(!has_den);
    assert!(!has_mto);

    let mut notice_urls = Vec::new();
    while let Ok(notice) = rx.try_recv() {
        if let Some(payload) = notice.payload {
            notice_urls.push(payload.type_url);
        }
    }
    assert!(
        notice_urls
            .iter()
            .any(|u| u.ends_with("eve_public.sovereignty.hub.api.ResourcesSimulatedNotice")),
        "expected flushed ResourcesSimulatedNotice, got {notice_urls:?}"
    );
    assert!(
        notice_urls
            .iter()
            .any(|u| u.ends_with("eve_public.sovereignty.resource.transfer.workforce.api.StateChangedNotice")),
        "expected flushed workforce StateChangedNotice, got {notice_urls:?}"
    );
}

#[tokio::test]
async fn destroy_skyhooks_and_sov_lookups_ignore_destroyed_tombstones() {
    use crate::services::sov_gameplay::sov_gameplay_skyhook::{
        SKYHOOK_BASE_ARMOR_HP, SKYHOOK_BASE_HULL_HP, SKYHOOK_BASE_SHIELD_HP,
    };
    use crate::services::sov_gameplay::TYPE_MERCENARY_DEN;
    use eve_db::durable_domain_types::PersistedSovHubData;
    use eve_db::{
        corp_roles, AllianceRecord, CharacterRecord, CorporationRecord, PersistedMercenaryDen,
        UpwellStructureRecord,
    };

    let ctx = test_ctx();
    let sys_id: u32 = 30_000_669; // N3-JBX
    let planet_id = ctx
        .sde
        .celestials_in_system(sys_id)
        .iter()
        .find(|c| c.group_id == 7)
        .map(|c| c.celestial_id)
        .unwrap_or(40_042_501);
    let corp_id: i64 = 98_910_001;
    let alliance_id: i64 = 99_910_001;
    let char_id: i64 = 2_119_100_001;

    // Seed older Destroyed tombstones BEFORE anchoring live structures at smaller IDs so HashMap/BTree
    // scans would hit the tombstones if `!destroyed` filtering were omitted.
    let old_skyhook_id: i64 = 1_091_000_001;
    let live_skyhook_id: i64 = 1_091_000_002;
    let old_hub_id: i64 = 1_091_000_010;
    let live_hub_id: i64 = 1_091_000_011;
    let den_id: i64 = 1_091_000_020;

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            CharacterRecord {
                character_id: char_id,
                user_id: char_id as u64,
                name: "Sov Director".into(),
                corporation_id: corp_id,
                alliance_id: Some(alliance_id),
                solar_system_id: sys_id,
                ..Default::default()
            },
        );
        let mut corp = CorporationRecord::new(corp_id, "Sov Test Corp", "STC", char_id);
        corp.alliance_id = Some(alliance_id);
        corp.members = [char_id].into_iter().collect();
        corp.member_roles.insert(char_id, corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);
        snap.alliances.insert(
            alliance_id,
            AllianceRecord {
                alliance_id,
                name: "Sov Test Alliance".into(),
                short_name: "STA".into(),
                executor_corp_id: corp_id,
                member_corp_ids: [corp_id].into_iter().collect(),
            },
        );
        snap.system_states.entry(sys_id).or_default().sov_alliance_id = Some(alliance_id);

        snap.structures.insert(
            old_skyhook_id,
            UpwellStructureRecord {
                structure_id: old_skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Old Destroyed Skyhook".into(),
                state: "Destroyed".into(),
                shield_hp: 0.0,
                armor_hp: 0.0,
                hull_hp: 0.0,
                ..Default::default()
            },
        );
        snap.structures.insert(
            live_skyhook_id,
            UpwellStructureRecord {
                structure_id: live_skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Live Skyhook".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                shield_hp: SKYHOOK_BASE_SHIELD_HP,
                armor_hp: SKYHOOK_BASE_ARMOR_HP,
                hull_hp: SKYHOOK_BASE_HULL_HP,
                ..Default::default()
            },
        );
        snap.sov_runtime.skyhook_planets.insert(old_skyhook_id, planet_id);
        snap.sov_runtime.skyhook_planets.insert(live_skyhook_id, planet_id);
        snap.sov_runtime.skyhook_reagents.insert(live_skyhook_id, (81_143, 250));
        snap.sov_runtime.mercenary_den_tax_pct.insert(live_skyhook_id, 15);

        snap.structures.insert(
            old_hub_id,
            UpwellStructureRecord {
                structure_id: old_hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Old Destroyed Hub".into(),
                state: "Destroyed".into(),
                shield_hp: 0.0,
                armor_hp: 0.0,
                hull_hp: 0.0,
                ..Default::default()
            },
        );
        snap.structures.insert(
            live_hub_id,
            UpwellStructureRecord {
                structure_id: live_hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Live Hub".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        snap.sov_runtime.sov_hubs.insert(
            live_hub_id,
            PersistedSovHubData {
                hub_id: live_hub_id,
                ..Default::default()
            },
        );

        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: 98_910_099,
                solar_system_id: sys_id,
                name: "Attached MercDen".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_char_id: 2_119_100_099,
                skyhook_id: live_skyhook_id,
                solar_system_id: sys_id,
                planet_id,
                enabled: true,
                ..Default::default()
            },
        );
    });

    // 1. Hub resolution, fuel ACL check, and Set/GetSovHubFuelAccessGroup reject destroyed tombstones and non-hub structures.
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            resolve_sov_hub_id(snap, Some(i64::from(sys_id)), None),
            Some(live_hub_id)
        );
        assert_eq!(resolve_sov_hub_id(snap, None, Some(sys_id)), Some(live_hub_id));
        assert_eq!(resolve_sov_hub_id(snap, Some(live_hub_id), None), Some(live_hub_id));
        assert_eq!(resolve_sov_hub_id(snap, Some(old_hub_id), Some(sys_id)), None);
        assert_eq!(resolve_sov_hub_id(snap, Some(live_skyhook_id), Some(sys_id)), None);
        assert_eq!(resolve_sov_hub_id(snap, Some(-99), Some(sys_id)), None);
        assert!(!can_access_sov_hub_fuel(
            snap,
            old_hub_id,
            char_id,
            corp_id,
            Some(alliance_id),
            0,
            false
        ));
        assert!(can_access_sov_hub_fuel(
            snap,
            live_hub_id,
            char_id,
            corp_id,
            Some(alliance_id),
            0,
            false
        ));
    });

    let outsider_id: i64 = 2_119_100_002;
    let acl_member_id: i64 = 2_119_100_003;
    let outsider_corp_id: i64 = 98_910_002;
    ctx.db.with_mut_snapshot(|snap| {
        for cid in [outsider_id, acl_member_id] {
            snap.characters.insert(
                cid,
                CharacterRecord {
                    character_id: cid,
                    user_id: cid as u64,
                    name: format!("Char {cid}"),
                    corporation_id: outsider_corp_id,
                    solar_system_id: sys_id,
                    ..Default::default()
                },
            );
        }
        snap.corporations.insert(
            outsider_corp_id,
            CorporationRecord::new(outsider_corp_id, "Outsider Corp", "OUT", outsider_id),
        );
        let mut ext = load_ext_state(snap);
        let mut members = HashMap::new();
        members.insert(acl_member_id, 0);
        ext.owner_groups.insert(
            42,
            AccessGroupRecord {
                group_id: 42,
                creator_id: char_id,
                owner_corp_id: corp_id,
                name: "Hub Fuel ACL".into(),
                description: String::new(),
                members,
            },
        );
        save_ext_state(snap, &ext);
    });

    let mut sess = sov_session(char_id, corp_id, sys_id, None);
    sess.corp_role = corp_roles::ROLE_DIRECTOR;
    let kw = std::collections::HashMap::new();

    let old_hub_err = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "SetSovHubFuelAccessGroup",
        &[PyRep::Integer(old_hub_id), PyRep::Integer(42)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(old_hub_err.code, "InvalidArgument");

    let skyhook_set_err = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "SetSovHubFuelAccessGroup",
        &[PyRep::Integer(live_skyhook_id), PyRep::Integer(42)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(skyhook_set_err.code, "InvalidArgument");

    let set_live_res = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "SetSovHubFuelAccessGroup",
        &[PyRep::Integer(i64::from(sys_id)), PyRep::Integer(42)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(set_live_res, PyRep::Integer(42));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.sov_runtime.fuel_access_groups.get(&live_hub_id), Some(&42));
        assert!(!snap.sov_runtime.fuel_access_groups.contains_key(&old_hub_id));
        assert!(!snap.sov_runtime.fuel_access_groups.contains_key(&live_skyhook_id));
    });

    // Authorized owner director can read fuel ACL; non-hub / tombstone IDs fail InvalidArgument.
    let get_live = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(live_hub_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(get_live, PyRep::Integer(42));
    let get_old_err = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(old_hub_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(get_old_err.code, "InvalidArgument");
    let get_skyhook_err = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(live_skyhook_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(get_skyhook_err.code, "InvalidArgument");

    // Unauthorized caller is denied GetSovHubFuelAccessGroup unless present in the configured fuel ACL.
    let mut outsider_sess = sov_session(outsider_id, outsider_corp_id, sys_id, None);
    let get_denied = handle(
        &ctx,
        &mut outsider_sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(live_hub_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(get_denied.code, "AccessDenied");

    let mut acl_sess = sov_session(acl_member_id, outsider_corp_id, sys_id, None);
    let get_acl_ok = handle(
        &ctx,
        &mut acl_sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(live_hub_id)],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(get_acl_ok, PyRep::Integer(42));

    // 2. GetMyCorporationSkyhooks returns only the live Skyhook (not the destroyed tombstone).
    let my_skyhooks = handle(
        &ctx,
        &mut sess,
        "colonyResourcesMgr",
        "GetMyCorporationSkyhooks",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    let PyRep::List(rows) = my_skyhooks else {
        panic!("expected list from GetMyCorporationSkyhooks");
    };
    assert_eq!(rows.len(), 1);
    let PyRep::KeyVal(kv) = &rows[0] else {
        panic!("expected KeyVal skyhook row");
    };
    assert!(kv
        .iter()
        .any(|(k, v)| k == "skyhookID" && *v == PyRep::Integer(live_skyhook_id)));

    // 3. map.GetCurrentSovData returns live_hub_id (ignoring old_hub_id tombstone).
    let sov_data = handle(&ctx, &mut sess, "map", "GetCurrentSovData", &[], &kw)
        .await
        .unwrap()
        .unwrap();
    let PyRep::Rowset { columns, rows: sov_rows } = sov_data else {
        panic!("expected rowset from GetCurrentSovData, got {sov_data:?}");
    };
    let col_idx = |name: &str| columns.iter().position(|c| c == name).unwrap();
    let sys_idx = col_idx("solarSystemID");
    let claim_idx = col_idx("claimStructureID");
    let sys_entry = sov_rows
        .iter()
        .find(|r| r.get(sys_idx) == Some(&PyRep::Integer(i64::from(sys_id))))
        .expect("expected sov row for sys_id");
    assert_eq!(sys_entry.get(claim_idx), Some(&PyRep::Integer(live_hub_id)));

    // 4. DestroySkyhooks succeeds cleanly (`== 1`) instead of failing on the 0 HP destroyed tombstone.
    let destroy_res = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::List(vec![PyRep::Integer(live_skyhook_id)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(destroy_res, PyRep::Integer(1));

    ctx.db.with_snapshot(|snap| {
        assert!(!snap.structures.contains_key(&live_skyhook_id));
        assert_eq!(
            snap.structures.get(&old_skyhook_id).map(|s| s.state.as_str()),
            Some("Destroyed")
        );
        assert_eq!(snap.structures[&den_id].state, "Destroyed");
        assert!(!snap.sov_runtime.mercenary_dens.contains_key(&den_id));
        assert!(!snap.sov_runtime.mercenary_den_tax_pct.contains_key(&live_skyhook_id));
    });

    let after_skyhooks = handle(
        &ctx,
        &mut sess,
        "colonyResourcesMgr",
        "GetMyCorporationSkyhooks",
        &[],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_skyhooks, PyRep::List(Vec::new()));
}

#[tokio::test]
async fn get_my_corporation_skyhooks_enforces_station_manager_or_director_and_rejects_npc() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let corp_id = 98_000_841;
    let npc_corp_id = 1_000_009;
    let ceo_id = 90_000_841;
    let mgr_id = 90_000_842;
    let dir_id = 90_000_843;
    let plain_id = 90_000_844;
    let npc_char_id = 90_000_845;
    let skyhook_id = 1_090_000_841;
    let kw = HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "SkyhookRbacCorp".into();
        corp.ticker = "SHRB".into();
        corp.ceo_id = ceo_id;
        corp.members.extend([ceo_id, mgr_id, dir_id, plain_id]);
        corp.member_roles
            .insert(mgr_id, eve_db::corp_roles::ROLE_STATION_MANAGER);
        corp.member_roles
            .insert(dir_id, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);

        for (cid, coid) in [
            (ceo_id, corp_id),
            (mgr_id, corp_id),
            (dir_id, corp_id),
            (plain_id, corp_id),
            (npc_char_id, npc_corp_id),
        ] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    corporation_id: coid,
                    solar_system_id: sys_id,
                    ..Default::default()
                },
            );
        }
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "RBAC Skyhook".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
    });

    for (cid, label) in [(ceo_id, "ceo"), (mgr_id, "station_mgr"), (dir_id, "director")] {
        let mut sess = sov_session(cid, corp_id, sys_id, None);
        let PyRep::List(rows) = handle(&ctx, &mut sess, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
            .await
            .unwrap()
            .unwrap_or_else(|e| panic!("{label} must be permitted: {e:?}")) else {
                panic!("expected list from GetMyCorporationSkyhooks");
            };
        assert_eq!(rows.len(), 1, "{label} should see corporate skyhook");
    }

    let mut plain_sess = sov_session(plain_id, corp_id, sys_id, None);
    let plain_err = handle(&ctx, &mut plain_sess, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(plain_err.code, "CannotAccessCorpStructureListLackingRoles");

    let mut npc_sess = sov_session(npc_char_id, npc_corp_id, sys_id, None);
    let npc_err = handle(&ctx, &mut npc_sess, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(npc_err.code, "NotAvailableForNpcCorp");

    // Non-member spoofing corp_id / session.corp_role is denied when corp.members is populated.
    let outsider_id = 90_000_846;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            outsider_id,
            eve_db::CharacterRecord {
                character_id: outsider_id,
                corporation_id: corp_id,
                solar_system_id: sys_id,
                ..Default::default()
            },
        );
    });
    let mut outsider_sess = sov_session(outsider_id, corp_id, sys_id, None);
    outsider_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        handle(&ctx, &mut outsider_sess, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "CrpAccessDenied"
    );

    // Zero-role DB member with stale session.corp_role = ROLE_DIRECTOR is rejected fail-closed.
    plain_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    assert_eq!(
        handle(&ctx, &mut plain_sess, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "CannotAccessCorpStructureListLackingRoles"
    );

    // Uninserted player corp >= 98M fails closed even with session.corp_role = ROLE_DIRECTOR | ROLE_STATION_MANAGER;
    // inserting the corp with DB role grants access with session.corp_role = 0.
    let uninserted_corp = 98_099_841;
    let uninserted_char = 90_000_847;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            uninserted_char,
            eve_db::CharacterRecord {
                character_id: uninserted_char,
                corporation_id: uninserted_corp,
                solar_system_id: sys_id,
                ..Default::default()
            },
        );
    });
    let mut uninserted_plain = sov_session(uninserted_char, uninserted_corp, sys_id, None);
    assert_eq!(
        handle(&ctx, &mut uninserted_plain, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "CannotAccessCorpStructureListLackingRoles"
    );
    let mut uninserted_mgr = sov_session(uninserted_char, uninserted_corp, sys_id, None);
    uninserted_mgr.corp_role =
        eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
    assert_eq!(
        handle(&ctx, &mut uninserted_mgr, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
            .await
            .unwrap()
            .unwrap_err()
            .code,
        "CannotAccessCorpStructureListLackingRoles"
    );
    ctx.db.with_mut_snapshot(|snap| {
        let mut uc = CorporationRecord::default();
        uc.corporation_id = uninserted_corp;
        uc.ceo_id = uninserted_char + 1;
        uc.members.insert(uninserted_char);
        uc.member_roles
            .insert(uninserted_char, eve_db::corp_roles::ROLE_STATION_MANAGER);
        snap.corporations.insert(uninserted_corp, uc);
    });
    uninserted_mgr.corp_role = 0;
    assert!(
        handle(&ctx, &mut uninserted_mgr, "colonyResourcesMgr", "GetMyCorporationSkyhooks", &[], &kw)
            .await
            .unwrap()
            .is_ok()
    );
}

#[test]
fn resolve_sov_hub_id_prefers_sov_hubs_registered_live_hub_over_unregistered() {
    use eve_db::durable_domain_types::PersistedSovHubData;
    use eve_db::UpwellStructureRecord;

    let ctx = test_ctx();
    let sys_id: u32 = 30_000_670;
    let corp_id: i64 = 98_910_011;
    let destroyed_id: i64 = 1_092_000_000;
    let unregistered_id: i64 = 1_092_000_001;
    let registered_id: i64 = 1_092_000_002;

    ctx.db.with_mut_snapshot(|snap| {
        for (id, state) in [
            (destroyed_id, "Destroyed"),
            (unregistered_id, "ShieldVulnerable"),
            (registered_id, "ShieldVulnerable"),
        ] {
            snap.structures.insert(
                id,
                UpwellStructureRecord {
                    structure_id: id,
                    type_id: TYPE_SOVEREIGNTY_HUB,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    name: format!("Hub {id}"),
                    state: state.into(),
                    ..Default::default()
                },
            );
        }
        snap.sov_runtime.sov_hubs.insert(
            registered_id,
            PersistedSovHubData {
                hub_id: registered_id,
                ..Default::default()
            },
        );

        assert_eq!(resolve_sov_hub_id(snap, Some(destroyed_id), Some(sys_id)), None);
        assert_eq!(
            resolve_sov_hub_id(snap, Some(i64::from(sys_id)), None),
            Some(registered_id)
        );
        assert_eq!(resolve_sov_hub_id(snap, None, Some(sys_id)), Some(registered_id));
        assert_eq!(
            resolve_sov_hub_id(snap, Some(unregistered_id), None),
            Some(unregistered_id)
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fuel_acl_authorizes_other_owner_directors_and_validates_set_group_id() {
    use eve_db::{corp_roles, CharacterRecord, CorporationRecord, UpwellStructureRecord};

    let ctx = test_ctx();
    let sys_id: u32 = 30_000_671;
    let ceo_id: i64 = 2_119_200_001;
    let second_dir_id: i64 = 2_119_200_002;
    let line_member_id: i64 = 2_119_200_003;
    let foreign_char_id: i64 = 2_119_200_004;
    let corp_id: i64 = 98_920_001;
    let foreign_corp_id: i64 = 98_920_002;
    let hub_id: i64 = 1_093_000_001;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, coid, name) in [
            (ceo_id, corp_id, "Owner CEO"),
            (second_dir_id, corp_id, "Second Director"),
            (line_member_id, corp_id, "Line Pilot"),
            (foreign_char_id, foreign_corp_id, "Foreign CEO"),
        ] {
            snap.characters.insert(
                cid,
                CharacterRecord {
                    character_id: cid,
                    user_id: cid as u64,
                    name: name.into(),
                    corporation_id: coid,
                    solar_system_id: sys_id,
                    ..Default::default()
                },
            );
        }
        let mut corp = CorporationRecord::new(corp_id, "Owner Corp", "OWN", ceo_id);
        corp.members.insert(second_dir_id);
        corp.members.insert(line_member_id);
        corp.member_roles
            .insert(second_dir_id, corp_roles::ROLE_DIRECTOR);
        corp.member_roles.insert(line_member_id, 0);
        snap.corporations.insert(corp_id, corp);
        snap.corporations.insert(
            foreign_corp_id,
            CorporationRecord::new(foreign_corp_id, "Foreign Corp", "FRN", foreign_char_id),
        );
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Sov Hub".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        let mut ext = load_ext_state(snap);
        ext.owner_groups.insert(
            420,
            AccessGroupRecord {
                group_id: 420,
                creator_id: ceo_id,
                owner_corp_id: corp_id,
                name: "Corp Fuel ACL".into(),
                description: String::new(),
                members: HashMap::new(),
            },
        );
        ext.owner_groups.insert(
            999,
            AccessGroupRecord {
                group_id: 999,
                creator_id: foreign_char_id,
                owner_corp_id: foreign_corp_id,
                name: "Foreign Private ACL".into(),
                description: String::new(),
                members: HashMap::new(),
            },
        );
        ext.owner_groups.insert(
            998,
            AccessGroupRecord {
                group_id: 998,
                creator_id: foreign_char_id,
                owner_corp_id: 0,
                name: "Foreign Personal ACL".into(),
                description: String::new(),
                members: HashMap::new(),
            },
        );
        save_ext_state(snap, &ext);
    });

    let kw = HashMap::new();
    let mut ceo_sess = sov_session(ceo_id, corp_id, sys_id, None);
    let mut dir2_sess = sov_session(second_dir_id, corp_id, sys_id, None);
    dir2_sess.corp_role = corp_roles::ROLE_DIRECTOR;
    let mut line_sess = sov_session(line_member_id, corp_id, sys_id, None);

    // Negative / missing / foreign private ACL IDs are rejected by SetSovHubFuelAccessGroup.
    assert_eq!(
        handle(
            &ctx,
            &mut ceo_sess,
            "sovMgr",
            "SetSovHubFuelAccessGroup",
            &[PyRep::Integer(hub_id), PyRep::Integer(-7)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidArgument"
    );
    assert_eq!(
        handle(
            &ctx,
            &mut ceo_sess,
            "sovMgr",
            "SetSovHubFuelAccessGroup",
            &[PyRep::Integer(hub_id), PyRep::Integer(888_888)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "GroupNotFound"
    );
    for foreign_gid in [999_i64, 998_i64] {
        assert_eq!(
            handle(
                &ctx,
                &mut ceo_sess,
                "sovMgr",
                "SetSovHubFuelAccessGroup",
                &[PyRep::Integer(hub_id), PyRep::Integer(foreign_gid)],
                &kw,
            )
            .await
            .unwrap()
            .unwrap_err()
            .code,
            "AccessDenied"
        );
    }

    // Valid accessible ACL 420 succeeds.
    assert_eq!(
        handle(
            &ctx,
            &mut ceo_sess,
            "sovMgr",
            "SetSovHubFuelAccessGroup",
            &[PyRep::Integer(hub_id), PyRep::Integer(420)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Integer(420)
    );

    // Second owning-corp Director omitted from AccessGroupRecord(420) still reads GetSovHubFuelAccessGroup,
    // while non-manager line member omitted from ACL 420 is denied.
    assert_eq!(
        handle(
            &ctx,
            &mut dir2_sess,
            "sovMgr",
            "GetSovHubFuelAccessGroup",
            &[PyRep::Integer(hub_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Integer(420)
    );
    assert_eq!(
        handle(
            &ctx,
            &mut line_sess,
            "sovMgr",
            "GetSovHubFuelAccessGroup",
            &[PyRep::Integer(hub_id)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "AccessDenied"
    );

    // Clearing via None -> 0 succeeds cleanly.
    assert_eq!(
        handle(
            &ctx,
            &mut dir2_sess,
            "sovMgr",
            "SetSovHubFuelAccessGroup",
            &[PyRep::Integer(hub_id), PyRep::None],
            &kw,
        )
        .await
        .unwrap()
        .unwrap(),
        PyRep::Integer(0)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn destroy_skyhooks_v24_list_selective_cross_system_and_map_sov_filtering() {
    use eve_db::{
        corp_roles, AllianceRecord, CharacterRecord, CorporationRecord, SystemDynamicState,
        UpwellStructureRecord,
    };

    let ctx = test_ctx();
    let mut null_systems: Vec<(u32, u32, u32)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.security_status < 0.0 && s.solar_system_id < 31_000_000)
        .map(|s| (s.solar_system_id, s.constellation_id, s.region_id))
        .collect();
    null_systems.sort_unstable();
    let (sys_a, const_a, region_a) = null_systems[0];
    let (sys_b, _, _) = *null_systems
        .iter()
        .find(|&&(_, _, r)| r != region_a)
        .unwrap();

    let char_id: i64 = 2_119_300_001;
    let corp_id: i64 = 98_930_001;
    let rival_corp_id: i64 = 98_930_002;
    let ally_id: i64 = 99_930_001;
    let hub_a: i64 = 1_094_000_001;
    let hub_b: i64 = 1_094_000_002;
    let sky_a1: i64 = 1_094_000_011;
    let sky_a2: i64 = 1_094_000_012;
    let sky_b1: i64 = 1_094_000_013;
    let sky_rival: i64 = 1_094_000_014;

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            CharacterRecord {
                character_id: char_id,
                user_id: char_id as u64,
                name: "Sov Director".into(),
                corporation_id: corp_id,
                alliance_id: Some(ally_id),
                solar_system_id: sys_a,
                ..Default::default()
            },
        );
        snap.corporations.insert(
            corp_id,
            CorporationRecord::new(corp_id, "Exec Corp", "EXC", char_id),
        );
        snap.alliances.insert(
            ally_id,
            AllianceRecord {
                alliance_id: ally_id,
                name: "Sov Ally".into(),
                short_name: "SOVA".into(),
                executor_corp_id: corp_id,
                member_corp_ids: [corp_id].into_iter().collect(),
            },
        );
        for (sid, hid, cid) in [(sys_a, hub_a, corp_id), (sys_b, hub_b, corp_id)] {
            snap.system_states.insert(
                sid,
                SystemDynamicState {
                    solar_system_id: sid,
                    sov_alliance_id: Some(ally_id),
                    ..Default::default()
                },
            );
            snap.structures.insert(
                hid,
                UpwellStructureRecord {
                    structure_id: hid,
                    type_id: TYPE_SOVEREIGNTY_HUB,
                    owner_corp_id: cid,
                    solar_system_id: sid,
                    name: format!("Hub {sid}"),
                    state: "ShieldVulnerable".into(),
                    ..Default::default()
                },
            );
        }
        for (id, sid, cid) in [
            (sky_a1, sys_a, corp_id),
            (sky_a2, sys_a, corp_id),
            (sky_b1, sys_b, corp_id),
            (sky_rival, sys_a, rival_corp_id),
        ] {
            snap.structures.insert(
                id,
                UpwellStructureRecord {
                    structure_id: id,
                    type_id: TYPE_ORBITAL_SKYHOOK,
                    owner_corp_id: cid,
                    solar_system_id: sid,
                    name: format!("Skyhook {id}"),
                    state: "Online".into(),
                    shield_hp: crate::services::sov_gameplay::SKYHOOK_BASE_SHIELD_HP,
                    armor_hp: crate::services::sov_gameplay::SKYHOOK_BASE_ARMOR_HP,
                    hull_hp: crate::services::sov_gameplay::SKYHOOK_BASE_HULL_HP,
                    ..Default::default()
                },
            );
        }
    });

    let mut sess = sov_session(char_id, corp_id, sys_a, None);
    sess.corp_role = corp_roles::ROLE_DIRECTOR;
    let kw = HashMap::new();

    // 1. V24 signature rejects missing args, scalar solarSystemID, empty list, non-positive IDs (`InvalidArgument`),
    //    non-Skyhook structure ID (`NotFound`), and atomic rival mix (`CantConfigureCorpStationMgrRoleLacking`).
    for bad_args in [
        vec![],
        vec![PyRep::Integer(i64::from(sys_a))],
        vec![PyRep::List(Vec::new())],
        vec![PyRep::List(vec![PyRep::Integer(0)])],
    ] {
        assert_eq!(
            handle(&ctx, &mut sess, "sovMgr", "DestroySkyhooks", &bad_args, &kw)
                .await
                .unwrap()
                .unwrap_err()
                .code,
            "InvalidArgument"
        );
    }
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "sovMgr",
            "DestroySkyhooks",
            &[PyRep::List(vec![PyRep::Integer(hub_a)])],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "NotFound"
    );
    assert_eq!(
        handle(
            &ctx,
            &mut sess,
            "sovMgr",
            "DestroySkyhooks",
            &[PyRep::List(vec![PyRep::Integer(sky_a1), PyRep::Integer(sky_rival)])],
            &kw,
        )
        .await
        .unwrap()
        .unwrap_err()
        .code,
        "CantConfigureCorpStationMgrRoleLacking"
    );
    ctx.db.with_snapshot(|snap| {
        assert!(snap.structures.contains_key(&sky_a1));
        assert!(snap.structures.contains_key(&sky_a2));
        assert!(snap.structures.contains_key(&sky_b1));
    });

    // 2. Selecting only sky_a1 destroys only sky_a1; sky_a2 (same system) and sky_b1 (other system) survive!
    let single = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::List(vec![PyRep::Integer(sky_a1)])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(single, PyRep::Integer(1));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.structures.contains_key(&sky_a1));
        assert!(snap.structures.contains_key(&sky_a2));
        assert!(snap.structures.contains_key(&sky_b1));
    });

    // 3. Cross-system deduplicated collection destroys both remaining corp Skyhooks (`== 2`).
    let batch = handle(
        &ctx,
        &mut sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::Tuple(vec![
            PyRep::Integer(sky_a2),
            PyRep::Integer(sky_b1),
            PyRep::Integer(sky_b1),
        ])],
        &kw,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(batch, PyRep::Integer(2));

    // 4. map.GetCurrentSovData filters by solarSystemID / constellationID / regionID and includes claimStructureID & locationID.
    for filter_loc in [i64::from(sys_a), i64::from(const_a), i64::from(region_a)] {
        let PyRep::Rowset { columns, rows } = handle(
            &ctx,
            &mut sess,
            "map",
            "GetCurrentSovData",
            &[PyRep::Integer(filter_loc)],
            &kw,
        )
        .await
        .unwrap()
        .unwrap() else {
            panic!("expected Rowset from filtered GetCurrentSovData");
        };
        let col_idx = |name: &str| columns.iter().position(|c| c == name).unwrap();
        let loc_idx = col_idx("locationID");
        let sys_idx = col_idx("solarSystemID");
        let claim_idx = col_idx("claimStructureID");
        assert!(rows
            .iter()
            .any(|r| r.get(sys_idx) == Some(&PyRep::Integer(i64::from(sys_a)))));
        assert!(!rows
            .iter()
            .any(|r| r.get(sys_idx) == Some(&PyRep::Integer(i64::from(sys_b)))));
        let row_a = rows
            .iter()
            .find(|r| r.get(sys_idx) == Some(&PyRep::Integer(i64::from(sys_a))))
            .unwrap();
        assert_eq!(row_a.get(loc_idx), Some(&PyRep::Integer(i64::from(sys_a))));
        assert_eq!(row_a.get(claim_idx), Some(&PyRep::Integer(hub_a)));
    }
    let PyRep::Rowset {
        columns: all_cols,
        rows: all_rows,
    } = handle(&ctx, &mut sess, "map", "GetCurrentSovData", &[], &kw)
        .await
        .unwrap()
        .unwrap() else {
        panic!("expected Rowset from unfiltered GetCurrentSovData");
    };
    let all_sys_idx = all_cols.iter().position(|c| c == "solarSystemID").unwrap();
    assert!(all_rows
        .iter()
        .any(|r| r.get(all_sys_idx) == Some(&PyRep::Integer(i64::from(sys_a)))));
    assert!(all_rows
        .iter()
        .any(|r| r.get(all_sys_idx) == Some(&PyRep::Integer(i64::from(sys_b)))));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_services_rejections_populate_v24_typed_client_errors() {
    use eve_proto::{BridgeRpcError, ClientError, UserErrorKey, V24ClientErrorCatalogue};

    let ctx = test_ctx();
    let kw = HashMap::new();
    let catalogue =
        V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");
    let assert_typed_v24 =
        |err: BridgeRpcError, svc: &str, method: &str, expected: UserErrorKey| {
            assert!(
                err.client_error.is_some(),
                "{svc}.{method} must populate client_error: {err:?}"
            );
            let mapped = err.to_client_error_mapped(svc, method);
            assert!(
                !mapped.used_unmapped_custom_info_fallback,
                "{svc}.{method} hit unmapped CustomInfo fallback: {mapped:?}"
            );
            assert_eq!(
                mapped.client_error.as_user_error().map(|(k, _)| k),
                Some(expected),
                "{svc}.{method} unexpected UserErrorKey: {mapped:?}"
            );
            catalogue
                .validate_client_error(&mapped.client_error)
                .unwrap_or_else(|v| panic!("{svc}.{method} failed V24 validation: {v:?}"));
        };

    let npc_char = 91_820_001_i64;
    let ceo_char = 91_820_002_i64;
    let line_char = 91_820_003_i64;
    let corp_id = 98_820_001_i64;
    let sys_id = 30_000_142_u32;
    let skyhook_id = 1_098_820_010_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, co) in [
            (npc_char, 1_000_045_i64),
            (ceo_char, corp_id),
            (line_char, corp_id),
        ] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    user_id: cid as u64,
                    name: format!("Sov Svc {cid}"),
                    corporation_id: co,
                    solar_system_id: sys_id,
                    ..Default::default()
                },
            );
        }
        let mut corp = CorporationRecord::new(corp_id, "Sov Svc Corp", "SSC", ceo_char);
        corp.members.insert(line_char);
        snap.corporations.insert(corp_id, corp);
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Reinforced Skyhook".into(),
                state: "ArmorReinforced".into(),
                ..Default::default()
            },
        );
    });

    let mut no_char_sess = SessionState::new(98_301);
    no_char_sess.user_id = Some(1);
    let sess_err = handle(
        &ctx,
        &mut no_char_sess,
        "sovMgr",
        "GetSovHubFuelAccessGroup",
        &[PyRep::Integer(1)],
        &kw,
    )
    .await
    .expect("sovMgr handled")
    .unwrap_err();
    assert_eq!(sess_err.code, "UnMachoDestination");
    let sess_mapped = sess_err.to_client_error_mapped("sovMgr", "GetSovHubFuelAccessGroup");
    assert!(!sess_mapped.used_unmapped_custom_info_fallback);
    assert!(matches!(sess_mapped.client_error, ClientError::SessionMismatch(_)));

    let mut npc_sess = sov_session(npc_char, 1_000_045, sys_id, None);
    let npc_err = handle(
        &ctx,
        &mut npc_sess,
        "colonyResourcesMgr",
        "GetMyCorporationSkyhooks",
        &[],
        &kw,
    )
    .await
    .expect("colonyResourcesMgr handled")
    .unwrap_err();
    assert_typed_v24(
        npc_err,
        "colonyResourcesMgr",
        "GetMyCorporationSkyhooks",
        UserErrorKey::NotAvailableForNpcCorp,
    );

    let mut line_sess = sov_session(line_char, corp_id, sys_id, None);
    let list_role_err = handle(
        &ctx,
        &mut line_sess,
        "colonyResourcesMgr",
        "GetMyCorporationSkyhooks",
        &[],
        &kw,
    )
    .await
    .expect("colonyResourcesMgr handled")
    .unwrap_err();
    assert_typed_v24(
        list_role_err,
        "colonyResourcesMgr",
        "GetMyCorporationSkyhooks",
        UserErrorKey::CannotAccessCorpStructureListLackingRoles,
    );

    let destroy_role_err = handle(
        &ctx,
        &mut line_sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::List(vec![PyRep::Integer(skyhook_id)])],
        &kw,
    )
    .await
    .expect("sovMgr handled")
    .unwrap_err();
    assert_typed_v24(
        destroy_role_err,
        "sovMgr",
        "DestroySkyhooks",
        UserErrorKey::CantConfigureCorpStationMgrRoleLacking,
    );

    let mut ceo_sess = sov_session(ceo_char, corp_id, sys_id, None);
    ceo_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    let reinf_err = handle(
        &ctx,
        &mut ceo_sess,
        "sovMgr",
        "DestroySkyhooks",
        &[PyRep::List(vec![PyRep::Integer(skyhook_id)])],
        &kw,
    )
    .await
    .expect("sovMgr handled")
    .unwrap_err();
    assert_typed_v24(
        reinf_err,
        "sovMgr",
        "DestroySkyhooks",
        UserErrorKey::SovStructureReinforcedCantPerformOperation,
    );

    let contract_err = handle_contract_delete_notif(
        &ctx,
        &ceo_sess,
        "DeleteContractNotification",
        &[PyRep::Integer(999_999_999)],
    )
    .unwrap_err();
    assert_typed_v24(
        contract_err,
        "contractProxy",
        "DeleteContractNotification",
        UserErrorKey::ConContractNotFound,
    );

    let gm_err = handle_reset_last_clone_jump_time(&ctx, &ceo_sess).unwrap_err();
    assert_eq!(gm_err.code, "GMRoleRequired");
    assert!(matches!(
        gm_err
            .client_error
            .as_ref()
            .and_then(|c| c.rejection_facts()),
        Some(eve_proto::RejectionFacts::InsufficientRole { .. })
    ));
    assert_typed_v24(
        gm_err,
        "charMgr",
        "ResetLastCloneJumpTime",
        UserErrorKey::InsufficientRoles,
    );
}

#[test]
fn sov_services_structure_state_enum_excludes_mixed_case_destroyed_uniformly() {
    use eve_db::{corp_roles, CharacterRecord, CorporationRecord, StructureState, UpwellStructureRecord};

    let ctx = test_ctx();
    let sys_id: u32 = 30_000_669;
    let corp_id: i64 = 98_912_345;
    let char_id: i64 = 2_119_123_456;
    let hub_lower: i64 = 1_092_000_001;
    let hub_upper: i64 = 1_092_000_002;
    let hub_live: i64 = 1_092_000_003;

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            CharacterRecord {
                character_id: char_id,
                user_id: char_id as u64,
                name: "Sov State Tester".into(),
                corporation_id: corp_id,
                solar_system_id: sys_id,
                ..Default::default()
            },
        );
        let mut corp = CorporationRecord::new(corp_id, "State Corp", "STC", char_id);
        corp.members.insert(char_id);
        corp.member_roles.insert(char_id, corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(corp_id, corp);

        for (hid, state_str) in [
            (hub_lower, "destroyed"),
            (hub_upper, "DESTROYED"),
            (hub_live, StructureState::ShieldVulnerable.as_str()),
        ] {
            snap.structures.insert(
                hid,
                UpwellStructureRecord {
                    structure_id: hid,
                    type_id: TYPE_SOVEREIGNTY_HUB,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    name: format!("Hub {hid}"),
                    state: state_str.into(),
                    ..Default::default()
                },
            );
        }
    });

    ctx.db.with_snapshot(|snap| {
        assert_eq!(resolve_sov_hub_id(snap, Some(hub_lower), Some(sys_id)), None);
        assert_eq!(resolve_sov_hub_id(snap, Some(hub_upper), Some(sys_id)), None);
        assert_eq!(resolve_sov_hub_id(snap, Some(hub_live), Some(sys_id)), Some(hub_live));
        assert_eq!(resolve_sov_hub_id(snap, None, Some(sys_id)), Some(hub_live));
        assert!(!can_access_sov_hub_fuel(
            snap,
            hub_lower,
            char_id,
            corp_id,
            None,
            corp_roles::ROLE_DIRECTOR,
            false,
        ));
        assert!(!can_access_sov_hub_fuel(
            snap,
            hub_upper,
            char_id,
            corp_id,
            None,
            corp_roles::ROLE_DIRECTOR,
            false,
        ));
        assert!(can_access_sov_hub_fuel(
            snap,
            hub_live,
            char_id,
            corp_id,
            None,
            corp_roles::ROLE_DIRECTOR,
            false,
        ));
        let collected = collect_sov_structures_from_snap(snap, sys_id);
        assert_eq!(collected.len(), 1, "only live hub should appear in sov structure list");
    });
}
