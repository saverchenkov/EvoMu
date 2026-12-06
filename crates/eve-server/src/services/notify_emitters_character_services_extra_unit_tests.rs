//! Additional branch-coverage and mutation-killing unit tests for `notify_emitters_character_services.rs`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::notify_emitters_character_services::*;
use eve_db::clock::VirtualServerClock;
use eve_db::{
    CorporationRecord, FleetRecord, InventoryFlag, InventoryItemRecord, UpwellStructureRecord,
    WorldRepository,
};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn make_ctx() -> (ServerContext, i64) {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 90_000_001;
    db.acquire_online_lock(1, 501, Some(char_id), true, 1_775_400_000)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(shared_sde(), db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_775_400_000)));
    (ctx, char_id)
}

#[test]
fn setattr_industry_corp_division_roles_skills_and_fleet_emitters_kill_mutations() {
    let (ctx, char_id) = make_ctx();
    let corp_id = 98_000_701_i64;
    let station_id = 60_003_760_i64;
    let container_id = 990_700_i64;

    // 1. emit_setattr_notifications: loc_id <= 0 emits ONLY OnModuleAttributeChange (not OnLocationAttributeChange)
    emit_setattr_notifications(
        &ctx,
        char_id,
        0,
        5001,
        6,
        eve_db::clock::SimFileTime::from_ticks(1000),
        50.0,
        25.0,
    );
    emit_setattr_notifications(
        &ctx,
        char_id,
        -1,
        5001,
        6,
        eve_db::clock::SimFileTime::from_ticks(1000),
        50.0,
        25.0,
    );
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(notifs.len(), 2);
    assert!(notifs.iter().all(|n| n.event == "OnModuleAttributeChange"));

    // 2. emit_contextual_offer_purchased: negative offer_id is ignored
    emit_contextual_offer_purchased(&ctx, char_id, -10);
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    // 3. emit_industry_materials_consumed: empty or non-positive consumed list is a no-op;
    //    corp division (flag 116..=122) checks division query/take/factory_manager role;
    //    singleton items are excluded from available quantity sum
    emit_industry_materials_consumed(
        &ctx,
        char_id,
        1,
        station_id,
        station_id,
        corp_id,
        true,
        InventoryFlag::CorpSAG1,
        None,
        &[],
    );
    emit_industry_materials_consumed(
        &ctx,
        char_id,
        1,
        station_id,
        station_id,
        corp_id,
        true,
        InventoryFlag::CorpSAG1,
        None,
        &[(34, 0), (35, -5)],
    );
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        snap.corporations.insert(
            corp_id,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.ceo_id = 90_000_999;
                __corp.members = [char_id].into_iter().collect();
                __corp.name = "IndyCorp".into();
                __corp.ticker = "INDY".into();
                __corp },
        );
        let mut monitors = BTreeMap::new();
        monitors.insert(
            801,
            IndustryMaterialMonitorSub {
                char_id,
                owner_id: corp_id,
                location_id: container_id,
                flag_id: InventoryFlag::CorpSAG2 as i64, // 117 -> div_idx = 1
            },
        );
        save_industry_material_monitors(snap, &monitors);
        assert_eq!(load_industry_material_monitors(snap).len(), 1);

        // Stack of 400 unlocked non-singleton + 100 singleton (excluded)
        snap.items.insert(
            990_701,
            InventoryItemRecord {
                item_id: 990_701,
                type_id: 34,
                owner_id: corp_id,
                location_id: container_id,
                flag: InventoryFlag::CorpSAG2,
                quantity: 400,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            990_702,
            InventoryItemRecord {
                item_id: 990_702,
                type_id: 34,
                owner_id: corp_id,
                location_id: container_id,
                flag: InventoryFlag::CorpSAG2,
                quantity: 100,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);

    // Without corp division role -> skipped!
    emit_industry_materials_consumed(
        &ctx,
        char_id,
        1,
        station_id,
        station_id,
        corp_id,
        true,
        InventoryFlag::CorpSAG2,
        Some(container_id),
        &[(34, 10)],
    );
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    // Grant query_bit for div_idx = 1 (1 << 21) -> emits OnIndustryMaterials with avail == 400
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&corp_id)
            .unwrap()
            .member_roles
            .insert(char_id, 1u64 << 21);
    });
    emit_industry_materials_consumed(
        &ctx,
        char_id,
        1,
        station_id,
        station_id,
        corp_id,
        true,
        InventoryFlag::CorpSAG2,
        Some(container_id),
        &[(34, 10)],
    );
    let ind_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(ind_notifs.len(), 1);
    assert_eq!(ind_notifs[0].args[0], PyRep::Integer(801));
    assert_eq!(
        ind_notifs[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(34), PyRep::Integer(400))])
    );

    // 3b. emit_industry_materials_for_scopes: preserves co-located material quantities when another type
    //     changes, inserts 0 when an affected type is absent, and ignores unrelated scopes.
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_703,
            InventoryItemRecord {
                item_id: 990_703,
                type_id: 35,
                owner_id: corp_id,
                location_id: container_id,
                flag: InventoryFlag::CorpSAG2,
                quantity: 250,
                singleton: false,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    emit_industry_materials_for_scopes(
        &ctx,
        &[
            (corp_id, container_id, InventoryFlag::CorpSAG1 as i64, 34),
            (char_id, station_id, InventoryFlag::Hangar as i64, 34),
        ],
    );
    assert!(
        ctx.drain_notifications_for_char(char_id).is_empty(),
        "unrelated location/flag must not trigger monitor 801"
    );
    emit_industry_materials_for_scopes(
        &ctx,
        &[(corp_id, container_id, InventoryFlag::CorpSAG2 as i64, 36)],
    );
    let scope_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(scope_notifs.len(), 1);
    assert_eq!(scope_notifs[0].event, "OnIndustryMaterials");
    assert_eq!(scope_notifs[0].args[0], PyRep::Integer(801));
    assert_eq!(
        scope_notifs[0].args[1],
        PyRep::Dict(vec![
            (PyRep::Integer(34), PyRep::Integer(400)),
            (PyRep::Integer(35), PyRep::Integer(250)),
            (PyRep::Integer(36), PyRep::Integer(0)),
        ])
    );

    // 3c. Non-division corp hangar monitor (Deliveries) requires CEO/Director/FactoryManager (query bit for CorpSAG2 alone must NOT pass),
    //     and items inside an impounded ancestor container are excluded from collect_available_monitor_materials.
    let impounded_box = 990_710_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_704,
            InventoryItemRecord {
                item_id: 990_704,
                type_id: 34,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Deliveries,
                quantity: 600,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            impounded_box,
            InventoryItemRecord {
                item_id: impounded_box,
                type_id: 23,
                owner_id: corp_id,
                location_id: station_id,
                flag: InventoryFlag::Impounded,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            990_711,
            InventoryItemRecord {
                item_id: 990_711,
                type_id: 34,
                owner_id: corp_id,
                location_id: impounded_box,
                flag: InventoryFlag::CorpSAG2,
                quantity: 999,
                singleton: false,
                ..Default::default()
            },
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    ctx.db.with_mut_snapshot(|snap| {
        let mut monitors = load_industry_material_monitors(snap);
        monitors.insert(
            802,
            IndustryMaterialMonitorSub {
                char_id,
                owner_id: corp_id,
                location_id: station_id,
                flag_id: InventoryFlag::Deliveries as i64,
            },
        );
        monitors.insert(
            803,
            IndustryMaterialMonitorSub {
                char_id,
                owner_id: corp_id,
                location_id: impounded_box,
                flag_id: InventoryFlag::CorpSAG2 as i64,
            },
        );
        save_industry_material_monitors(snap, &monitors);
    });
    // With only CorpSAG2 query bit, Deliveries monitor 802 is rejected
    emit_industry_materials_for_scopes(
        &ctx,
        &[(corp_id, station_id, InventoryFlag::Deliveries as i64, 34)],
    );
    assert!(
        ctx.drain_notifications_for_char(char_id).is_empty(),
        "non-division corp monitor must reject member with only CorpSAG2 division query role"
    );
    // Grant ROLE_FACTORY_MANAGER -> Deliveries monitor 802 emits 600
    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations
            .get_mut(&corp_id)
            .unwrap()
            .member_roles
            .insert(char_id, eve_db::corp_roles::ROLE_FACTORY_MANAGER);
    });
    emit_industry_materials_for_scopes(
        &ctx,
        &[(corp_id, station_id, InventoryFlag::Deliveries as i64, 34)],
    );
    let deliveries_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(deliveries_notifs.len(), 1);
    assert_eq!(deliveries_notifs[0].args[0], PyRep::Integer(802));
    assert_eq!(
        deliveries_notifs[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(34), PyRep::Integer(600))])
    );
    // Impounded ancestor container items are excluded (both helper and monitor 803 report 0)
    let impounded_map = ctx.db.with_snapshot(|snap| {
        collect_available_monitor_materials(snap, corp_id, impounded_box, InventoryFlag::CorpSAG2 as i64)
    });
    assert!(
        impounded_map.is_empty(),
        "items inside an Impounded container must be excluded: {impounded_map:?}"
    );
    emit_industry_materials_for_scopes(
        &ctx,
        &[(corp_id, impounded_box, InventoryFlag::CorpSAG2 as i64, 34)],
    );
    let impounded_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(impounded_notifs.len(), 1);
    assert_eq!(impounded_notifs[0].args[0], PyRep::Integer(803));
    assert_eq!(
        impounded_notifs[0].args[1],
        PyRep::Dict(vec![(PyRep::Integer(34), PyRep::Integer(0))])
    );

    // 4. emit_logon_skills_trained: higher level/SP in first tuple is preserved when a lower tuple follows
    emit_logon_skills_trained(
        &ctx,
        char_id,
        &[(3300, 1, 4, 45_255.0), (3300, 2, 3, 8_000.0)],
        false,
    );
    let sk_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(sk_notifs.len(), 1);
    assert_eq!(sk_notifs[0].args[1], PyRep::Bool(false));
    if let PyRep::Dict(entries) = &sk_notifs[0].args[0] {
        assert_eq!(entries[0].1.dict_get("currentLevel"), Some(&PyRep::Integer(1)));
        assert_eq!(entries[0].1.dict_get("skillLevel"), Some(&PyRep::Integer(4)));
        assert_eq!(
            entries[0].1.dict_get("skillPoints"),
            Some(&PyRep::Real(45_255.0))
        );
    } else {
        panic!("expected Dict");
    }

    // 5. emit_fleet_respawn_points_if_any & emit_fleet_loot_event_if_in_fleet edge cases
    emit_fleet_respawn_points_if_any(&ctx, -1);
    emit_fleet_respawn_points_if_any(&ctx, 999_999);
    emit_fleet_loot_event_if_in_fleet(&ctx, char_id, Some(0), &[(34, 10)]);
    emit_fleet_loot_event_if_in_fleet(&ctx, char_id, Some(601), &[(34, 0), (35, -1)]);
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());

    // Destroyed or unanchored structure or offline clone service does not emit OnFleetRespawnPointsUpdate
    let st_destroyed = 1_090_000_001_i64;
    let st_offline = 1_090_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            602,
            FleetRecord {
                fleet_id: 602,
                boss_id: char_id,
                members: vec![char_id],
                ..Default::default()
            },
        );
        snap.structures.insert(
            st_destroyed,
            UpwellStructureRecord {
                structure_id: st_destroyed,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "Destroyed".into(),
                state: "destroyed".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            st_offline,
            UpwellStructureRecord {
                structure_id: st_offline,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "Offline".into(),
                state: "shield_vulnerable".into(),
                ..Default::default()
            },
        );
        snap.items.insert(
            990_710,
            InventoryItemRecord {
                item_id: 990_710,
                type_id: 35_894,
                owner_id: corp_id,
                location_id: st_offline,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(990_710, false);
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    emit_fleet_respawn_points_if_any(&ctx, 602);
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
}

#[test]
fn batch3_gm_slash_commands_all_validation_and_schedule_branches_kill_mutations() {
    let (ctx, char_id) = make_ctx();
    let sys_id = Some(30_000_142_u32);

    // Empty command returns None
    assert!(handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "   ").is_none());

    // 1. /achievements reset with explicit target_cid
    let target_cid = 90_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = crate::services::cosmetics_ui_ops::load_cosmetics_ui_state(snap);
        ext.achievements_by_char
            .entry(target_cid)
            .or_default()
            .push(100);
        crate::services::cosmetics_ui_ops::save_cosmetics_ui_state(snap, &ext);
    });
    let ach_res = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        sys_id,
        &format!("/achievements reset {target_cid}"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        ach_res.dict_get("characterID"),
        Some(&PyRep::Integer(target_cid))
    );
    ctx.db.with_snapshot(|snap| {
        let ext = crate::services::cosmetics_ui_ops::load_cosmetics_ui_state(snap);
        assert!(!ext.achievements_by_char.contains_key(&target_cid));
    });

    // 2. /chatban & /chatunban boundary checks (<= 0, > u32::MAX, "permanent", 0s clamped to 1s)
    assert!(handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/chatban 0")
        .unwrap()
        .is_err());
    assert!(handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/chatban -5")
        .unwrap()
        .is_err());
    assert!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/chatban 5000000000")
            .unwrap()
            .is_err()
    );
    assert!(handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/chatunban 0")
        .unwrap()
        .is_err());

    let perm_res = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        sys_id,
        &format!("/chatban {char_id} permanent"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(perm_res.dict_get("permanent"), Some(&PyRep::Bool(true)));
    assert_eq!(
        perm_res.dict_get("banExpiry"),
        Some(&PyRep::Integer(i64::MAX))
    );

    let temp_res = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        sys_id,
        &format!("/chatban {char_id} 0"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(temp_res.dict_get("permanent"), Some(&PyRep::Bool(false)));
    let expected_ft = ctx.now_blueos_filetime_ticks() + 10_000_000; // 0 clamped to 1 sec
    assert_eq!(
        temp_res.dict_get("banExpiry"),
        Some(&PyRep::Integer(expected_ft))
    );

    // 3. /campaign enroll & /campaign seasonal validation and success
    let valid_camp_id = *crate::services::campaigns_and_milestones::get_sde_login_campaigns(&ctx.sde)
        .keys()
        .next()
        .expect("SDE has login campaign");

    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign enroll")
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign enroll 0")
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign enroll -1")
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign enroll 1 not_a_char")
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign enroll 999999999")
            .unwrap()
            .unwrap_err()
            .code,
        "CampaignNotFound"
    );
    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(target_cid);
    let enroll_ok = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        sys_id,
        &format!("/campaign enroll {valid_camp_id} {char_id}"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(enroll_ok.dict_get("enrolled"), Some(&PyRep::Bool(true)));
    assert_eq!(
        enroll_ok.dict_get("campaignID"),
        Some(&PyRep::Integer(valid_camp_id))
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            snap.seasons_and_campaigns
                .login_campaign_enrollments
                .get(&char_id)
                .copied(),
            Some(valid_camp_id)
        );
        assert!(!snap
            .seasons_and_campaigns
            .login_campaign_enrollments
            .contains_key(&target_cid));
        assert!(crate::services::cosmetics_ui_ops::load_cosmetics_ui_state(snap)
            .active_login_campaign_id
            .is_none());
    });
    assert!(ctx
        .drain_notifications_for_char(char_id)
        .iter()
        .any(|n| n.event == "OnCampaignEnrollmentChanged" && n.args.is_empty()));
    assert!(!ctx
        .drain_notifications_for_char(target_cid)
        .iter()
        .any(|n| n.event == "OnCampaignEnrollmentChanged"));

    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign seasonal")
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign seasonal 999999999")
            .unwrap()
            .unwrap_err()
            .code,
        "CampaignNotFound"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(
            &ctx,
            char_id,
            sys_id,
            &format!("/campaign seasonal {valid_camp_id} 0")
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(
            &ctx,
            char_id,
            sys_id,
            &format!("/campaign seasonal {valid_camp_id} 366")
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidSlashArguments"
    );
    assert_eq!(
        handle_batch3_gm_slash_cmd(
            &ctx,
            char_id,
            sys_id,
            &format!("/campaign seasonal {valid_camp_id} 14 bad_hms")
        )
        .unwrap()
        .unwrap_err()
        .code,
        "InvalidSlashArguments"
    );

    let seas_ok = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        sys_id,
        &format!("/campaign seasonal {valid_camp_id} 14 11:30:00"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        seas_ok.dict_get("campaignID"),
        Some(&PyRep::Integer(valid_camp_id))
    );
    assert_eq!(
        seas_ok.dict_get("turnoverTime"),
        Some(&PyRep::String("11:30:00".into()))
    );
    assert_eq!(
        seas_ok.dict_get("endUnix"),
        Some(&PyRep::Integer((ctx.now_unix() + 14 * 86_400) as i64))
    );

    let stop_ok = handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/campaign seasonal stop")
        .unwrap()
        .unwrap();
    assert_eq!(stop_ok.dict_get("active"), Some(&PyRep::Bool(false)));

    // 4. /shutdown non-Delay reason uses ShutdownNotificationTitle; /shutdown cancel custom label
    let _ = ctx.drain_notifications_for_char(char_id);
    let sd_ok = handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/shutdown 60 Reboot")
        .unwrap()
        .unwrap();
    assert_eq!(
        sd_ok.dict_get("shutdownInitiated"),
        Some(&PyRep::Bool(true))
    );
    assert!(ctx.cluster_state.read().unwrap().shutdown_in_progress);
    let sd_notifs = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        sd_notifs[0].args[0],
        PyRep::String("UI/Shared/ShutdownNotificationTitle".into())
    );

    let cancel_ok =
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/shutdown cancel CustomCancelReason")
            .unwrap()
            .unwrap();
    assert!(!ctx.cluster_state.read().unwrap().shutdown_in_progress);
    assert_eq!(
        cancel_ok.dict_get("explanationLabel"),
        Some(&PyRep::String("CustomCancelReason".into()))
    );

    // 5. /fastcheckout toggle: setting true emits notification once; repeating true does not; setting false emits once
    let _ = ctx.drain_notifications_for_char(char_id);
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/fastcheckout true")
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert_eq!(ctx.drain_notifications_for_char(char_id).len(), 1);
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/fastcheckout true")
            .unwrap()
            .unwrap(),
        PyRep::Bool(true)
    );
    assert!(ctx.drain_notifications_for_char(char_id).is_empty());
    assert_eq!(
        handle_batch3_gm_slash_cmd(&ctx, char_id, sys_id, "/fastcheckout false")
            .unwrap()
            .unwrap(),
        PyRep::Bool(false)
    );
    assert_eq!(ctx.drain_notifications_for_char(char_id).len(), 1);
}

#[test]
fn gm_timer_acceleration_slash_commands_cover_all_aliases_branches_and_notifications() {
    static FULL_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    let sde = Arc::clone(FULL_SDE.get_or_init(|| Arc::clone(&ServerContext::new().sde)));
    let db = Arc::new(WorldRepository::with_demo_seed());
    let char_id = 90_000_001_i64;
    db.acquire_online_lock(1, 501, Some(char_id), true, 1_800_000_000)
        .expect("online lock");
    let ctx = ServerContext::with_sde_and_repository(sde, db);
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(1_800_000_000)));
    let sys_id = 30_000_142_u32;

    // 1. /advancetime, /fastforward, /ff + default 3600s + session change timer cleared
    let base_now = ctx.now_unix();
    crate::router::session_transition::record_session_change_timer(&ctx, char_id, base_now, sys_id, 0, "test_jump");
    assert!(
        crate::router::session_transition::get_session_change_timer(&ctx, char_id).is_some(),
        "session change timer should be active before /advancetime"
    );
    let adv_default = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/advancetime")
        .unwrap()
        .unwrap();
    assert_eq!(adv_default.dict_get("advancedSeconds"), Some(&PyRep::Integer(3600)));
    assert_eq!(
        adv_default.dict_get("nowUnix"),
        Some(&PyRep::Integer((base_now + 3600) as i64))
    );
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, char_id).is_none());

    crate::router::session_transition::record_session_change_timer(&ctx, char_id, ctx.now_unix(), sys_id, 0, "test_jump");
    let ff_alias = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/fastforward 120")
        .unwrap()
        .unwrap();
    assert_eq!(ff_alias.dict_get("advancedSeconds"), Some(&PyRep::Integer(120)));
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, char_id).is_none());

    let ff_short = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/ff 45")
        .unwrap()
        .unwrap();
    assert_eq!(ff_short.dict_get("advancedSeconds"), Some(&PyRep::Integer(45)));
    assert_eq!(ctx.now_unix(), base_now + 3600 + 120 + 45);

    // #1015: Large /advancetime 691200 (+8d) for an online in-space pilot must not emit
    // DoSimClockRebase or OnClusterShutdownInitiated, and subsequent session timers remain 10s.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = None;
            ch.structure_id = None;
            ch.solar_system_id = sys_id;
        }
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let pre_large = ctx.now_unix();
    crate::router::session_transition::record_session_change_timer(&ctx, char_id, pre_large, sys_id, 0, "test_jump");
    let _ = ctx.drain_notifications_for_char(char_id);

    let adv_large = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/advancetime 691200")
        .unwrap()
        .unwrap();
    assert_eq!(adv_large.dict_get("advancedSeconds"), Some(&PyRep::Integer(691_200)));
    assert_eq!(
        adv_large.dict_get("nowUnix"),
        Some(&PyRep::Integer((pre_large + 691_200) as i64))
    );
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, char_id).is_none());
    let large_char_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        !large_char_notifs
            .iter()
            .any(|n| n.event == "DoSimClockRebase"),
        "#1015: /advancetime 691200 must never emit DoSimClockRebase onto live in-space clients"
    );
    assert!(
        !large_char_notifs
            .iter()
            .any(|n| n.event == "OnClusterShutdownInitiated"),
        "#1015: /advancetime 691200 must not emit OnClusterShutdownInitiated"
    );
    let post_large = ctx.now_unix();
    crate::router::session_transition::record_session_change_timer(
        &ctx,
        char_id,
        post_large,
        sys_id,
        0,
        "board_or_eject",
    );
    assert!(
        crate::router::session_transition::check_session_change_timer_active(&ctx, char_id, post_large + 9, None).is_some()
    );
    assert!(
        crate::router::session_transition::check_session_change_timer_active(&ctx, char_id, post_large + 10, None).is_none()
    );
    crate::router::session_transition::clear_session_change_timer(&ctx, char_id);
    let _ = ctx.drain_notifications_for_char(char_id);

    // 2. /completeskills [all|seconds] + /trainskills + /finishskills
    let skill_tid = 3402_u32; // Science (rank 1)
    let rank = ctx
        .sde
        .types
        .get(&skill_tid)
        .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::SKILL_TIME_CONSTANT))
        .copied()
        .unwrap_or(1.0);
    let lvl1_sp = crate::formulas::sp_for_skill_level(rank, 1);
    let lvl5_sp = crate::formulas::sp_for_skill_level(rank, 5);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.clone_grade = 2;
            ch.skill_points = 0.0;
        }
        snap.skills.entry(char_id).or_default().insert(
            skill_tid,
            eve_db::TrainedSkillRecord {
                type_id: skill_tid,
                level: 0,
                skill_points: 0.0,
            },
        );
        snap.paused_skill_queues.insert(char_id);
        snap.set_skill_queue(
            char_id,
            vec![eve_db::SkillQueueEntry {
                type_id: skill_tid,
                target_level: 5,
                start_sp: 0.0,
                end_sp: lvl5_sp,
                duration_seconds: 100_000.0,
                started_at_unix: Some(ctx.now_unix()),
            }],
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    // Partial advance (10s): unpauses queue, advances SP without completing level 1 (<250 SP),
    // and emits OnServerSkillsChanged + OnNewSkillQueueSaved.
    let partial_res = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/completeskills 10")
        .unwrap()
        .unwrap();
    assert_eq!(partial_res.dict_get("remainingQueueLen"), Some(&PyRep::Integer(1)));
    let partial_sp = match partial_res.dict_get("totalSkillPoints") {
        Some(PyRep::Real(v)) => *v,
        other => panic!("expected Real totalSkillPoints, got {other:?}"),
    };
    assert!(partial_sp > 0.0 && partial_sp < lvl1_sp);
    assert!(ctx
        .db
        .with_snapshot(|s| !s.paused_skill_queues.contains(&char_id)));
    let partial_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        partial_notifs.iter().any(|n| n.event == "OnServerSkillsChanged"),
        "expected OnServerSkillsChanged on partial /completeskills"
    );
    assert!(
        partial_notifs.iter().any(|n| n.event == "OnNewSkillQueueSaved"),
        "expected OnNewSkillQueueSaved on partial /completeskills"
    );

    // Complete remaining queue with /trainskills (default "all")
    let _ = ctx.drain_notifications_for_char(char_id);
    let complete_res = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/trainskills")
        .unwrap()
        .unwrap();
    assert_eq!(complete_res.dict_get("remainingQueueLen"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|snap| {
        let trained = snap.skills[&char_id].get(&skill_tid).expect("trained skill");
        assert_eq!(trained.level, 5);
        assert!((trained.skill_points - lvl5_sp).abs() < 1e-3);
    });
    let complete_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(complete_notifs.iter().any(|n| n.event == "OnSkillTrained"));
    assert!(complete_notifs.iter().any(|n| n.event == "OnServerSkillsChanged"));
    assert!(complete_notifs.iter().any(|n| n.event == "OnNewSkillQueueSaved"));

    // Invalid arg fallback to "all" via /finishskills
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            3403_u32,
            eve_db::TrainedSkillRecord {
                type_id: 3403_u32,
                level: 0,
                skill_points: 0.0,
            },
        );
        snap.paused_skill_queues.insert(char_id);
        snap.set_skill_queue(
            char_id,
            vec![eve_db::SkillQueueEntry {
                type_id: 3403_u32,
                target_level: 1,
                start_sp: 0.0,
                end_sp: 250.0,
                duration_seconds: 500.0,
                started_at_unix: Some(ctx.now_unix()),
            }],
        );
    });
    let _ = ctx.drain_notifications_for_char(char_id);
    let alias_res = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/finishskills all")
        .unwrap()
        .unwrap();
    assert_eq!(alias_res.dict_get("remainingQueueLen"), Some(&PyRep::Integer(0)));
    let alias_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(alias_notifs.iter().any(|n| n.event == "OnServerSkillsChanged"));
    assert!(alias_notifs.iter().any(|n| n.event == "OnNewSkillQueueSaved"));

    let fallback_res = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/completeskills bogus")
        .unwrap()
        .unwrap();
    assert_eq!(fallback_res.dict_get("remainingQueueLen"), Some(&PyRep::Integer(0)));

    // 3. /upwelltimer [structure_id], /structuretimer, /finishstructure
    let now = ctx.now_unix();
    let sid_reinf = 1_000_000_901_001_i64;
    let sid_unanchor = 1_000_000_901_002_i64;
    let sid_destruct = 1_000_000_901_003_i64;
    let sid_other_sys = 1_000_000_901_004_i64;
    let astrahus_tid = 35_832_u32;
    let corp_id = ctx
        .db
        .with_snapshot(|s| s.characters[&char_id].corporation_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
        }
        snap.structures.insert(
            sid_reinf,
            UpwellStructureRecord {
                structure_id: sid_reinf,
                type_id: astrahus_tid,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Reinforced Citadel".into(),
                position: [1_000_000.0, 0.0, 0.0],
                state: "ArmorReinforced".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 0.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: now + 86_400,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.structures.insert(
            sid_unanchor,
            UpwellStructureRecord {
                structure_id: sid_unanchor,
                type_id: astrahus_tid,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Unanchoring Citadel".into(),
                position: [2_000_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10_000.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.structures.insert(
            sid_destruct,
            UpwellStructureRecord {
                structure_id: sid_destruct,
                type_id: astrahus_tid,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "SelfDestruct Citadel".into(),
                position: [3_000_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: false,
                fuel_blocks: 100,
                shield_hp: 10_000.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: Some(now + 1_200),
            },
        );
        snap.structures.insert(
            sid_other_sys,
            UpwellStructureRecord {
                structure_id: sid_other_sys,
                type_id: astrahus_tid,
                owner_corp_id: corp_id,
                solar_system_id: 30_002_187,
                name: "Remote Citadel".into(),
                position: [4_000_000.0, 0.0, 0.0],
                state: "ArmorReinforced".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 0.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: now + 86_400,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        let mut ext = crate::domain::structure_acl::load_ext_state(snap);
        ext.unanchoring_until_unix.insert(sid_unanchor, now + 604_800);
        ext.lifecycle.insert(
            sid_reinf,
            crate::domain::structure_acl::StructureLifecycleState {
                repair_until_unix: Some(now + 900),
                ..Default::default()
            },
        );
        crate::domain::structure_acl::save_ext_state(snap, &ext);
    });

    // Target a single structure_id via /upwelltimer <id>
    let upwell_one =
        handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), &format!("/upwelltimer {sid_reinf}"))
            .unwrap()
            .unwrap();
    assert_eq!(upwell_one.dict_get("updatedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sid_reinf].state, "ArmorVulnerable");
        assert_eq!(snap.structures[&sid_other_sys].state, "ArmorReinforced");
    });

    // Fast-forward repair timer left over from exiting ArmorReinforced via /structuretimer <id>
    let repair_res = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        None,
        &format!("/structuretimer {sid_reinf}"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(repair_res.dict_get("updatedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sid_reinf].state, "ShieldVulnerable");
    });

    // Target all structures in caller's solar system (caller_sys = None falls back to char.solar_system_id)
    let finish_all = handle_batch3_gm_slash_cmd(&ctx, char_id, None, "/finishstructure")
        .unwrap()
        .unwrap();
    assert_eq!(finish_all.dict_get("updatedCount"), Some(&PyRep::Integer(3)));
    ctx.db.with_snapshot(|snap| {
        // sid_unanchor was packaged & removed from structures; sid_destruct was destroyed
        assert!(!snap.structures.contains_key(&sid_unanchor));
        assert!(snap
            .structures
            .get(&sid_destruct)
            .is_none_or(|s| s.state == "Destroyed"));
        // Remote system structure remains untouched
        assert_eq!(snap.structures[&sid_other_sys].state, "ArmorReinforced");
    });

    // 4. /completeindustry [job_id], /finishjobs, /industrytimer
    let job_char = 800_001_i64;
    let job_corp = 800_002_i64;
    let job_other = 800_003_i64;
    let job_delivered = 800_004_i64;
    let make_job = |job_id: i64, installer_id: i64, status: &str, dur: u64| eve_db::IndustryJobRecord {
        job_id,
        installer_id,
        facility_id: 60_003_760,
        blueprint_item_id: 700_000 + job_id,
        blueprint_type_id: 587,
        activity_id: 1,
        runs: 1,
        product_type_id: 587,
        status: status.into(),
        duration_seconds: dur,
        start_unix: now,
        blueprint_location_id: 60_003_760,
        output_location_id: 60_003_760,
        cost: Some(1_000.0),
        licensed_runs: None,
        probability: None,
        completed_unix: None,
        completed_character_id: None,
    };
    ctx.db.with_mut_snapshot(|snap| {
        snap.industry_jobs.insert(job_char, make_job(job_char, char_id, "Active", 3_600));
        snap.industry_jobs.insert(job_corp, make_job(job_corp, corp_id, "Active", 7_200));
        snap.industry_jobs.insert(job_other, make_job(job_other, char_id + 99, "Active", 1_800));
        snap.industry_jobs.insert(job_delivered, make_job(job_delivered, char_id, "Delivered", 600));
    });

    let ind_one =
        handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), &format!("/completeindustry {job_char}"))
            .unwrap()
            .unwrap();
    assert_eq!(ind_one.dict_get("readyJobCount"), Some(&PyRep::Integer(1)));
    assert_eq!(
        ind_one.dict_get("jobIDs"),
        Some(&PyRep::List(vec![PyRep::Integer(job_char)]))
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.industry_jobs[&job_char].start_unix, now.saturating_sub(3_600));
        assert_eq!(snap.industry_jobs[&job_corp].start_unix, now);
    });

    // Reset job_char and test /finishjobs & /industrytimer matching caller + corp active jobs only
    ctx.db.with_mut_snapshot(|snap| {
        snap.industry_jobs.get_mut(&job_char).unwrap().start_unix = now;
    });
    let ind_all = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/finishjobs")
        .unwrap()
        .unwrap();
    assert_eq!(ind_all.dict_get("readyJobCount"), Some(&PyRep::Integer(2)));
    assert_eq!(
        ind_all.dict_get("jobIDs"),
        Some(&PyRep::List(vec![PyRep::Integer(job_char), PyRep::Integer(job_corp)]))
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.industry_jobs[&job_other].start_unix, now);
        assert_eq!(snap.industry_jobs[&job_delivered].start_unix, now);
    });
    let ind_alias =
        handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), &format!("/industrytimer {job_other}"))
            .unwrap()
            .unwrap();
    assert_eq!(ind_alias.dict_get("readyJobCount"), Some(&PyRep::Integer(1)));

    // 5. /cleartimers
    crate::router::session_transition::record_session_change_timer(&ctx, char_id, now, sys_id, 0, "test_dock");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.last_clone_jump_unix = now;
            ch.jump_fatigue_minutes = 125.0;
            ch.jump_cooldown_until_unix = now + 600;
            ch.jump_fatigue_until_unix = now + 7_200;
        }
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        cw.limited_engagements
            .entry(char_id)
            .or_default()
            .insert(90_000_002, now + 300);
        cw.npc_timers.insert(char_id, now + 300);
        cw.crimewatch_timer_states.insert(char_id, (1, 1, 1, 0, 0));
        cw.crimewatch_timer_triggered_at.insert(char_id, [now; 5]);
    });

    let clear_res = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/cleartimers")
        .unwrap()
        .unwrap();
    assert_eq!(clear_res.dict_get("cleared"), Some(&PyRep::Bool(true)));
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, char_id).is_none());
    ctx.db.with_snapshot(|snap| {
        let ch = &snap.characters[&char_id];
        assert_eq!(ch.last_clone_jump_unix, 0);
        assert_eq!(ch.jump_fatigue_minutes, 0.0);
        assert_eq!(ch.jump_cooldown_until_unix, 0);
        assert_eq!(ch.jump_fatigue_until_unix, 0);
        let cw = &snap.combat_crimewatch_state;
        assert!(!cw.limited_engagements.contains_key(&char_id));
        assert!(!cw.npc_timers.contains_key(&char_id));
        assert!(!cw.crimewatch_timer_states.contains_key(&char_id));
        assert!(!cw.crimewatch_timer_triggered_at.contains_key(&char_id));
    });
}

#[test]
fn emit_allow_war_updated_for_alliance_and_slash_unknown_none_kill_mutants() {
    let (ctx, char_id) = make_ctx();
    let alliance_id = 99_777_001_i64;
    let member_a = 98_777_001_i64;
    let member_b = 98_777_002_i64;
    let non_member = 98_777_003_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, aid) in [
            (member_a, Some(alliance_id)),
            (member_b, Some(alliance_id)),
            (non_member, None),
        ] {
            let mut corp = CorporationRecord::default();
            corp.corporation_id = cid;
            corp.ceo_id = char_id;
            corp.alliance_id = aid;
            corp.name = format!("Corp-{cid}");
            corp.ticker = format!("C{}", cid % 1000);
            snap.corporations.insert(cid, corp);
        }
    });

    // 1. emit_allow_war_updated_for_alliance persists `corp_allow_war` for member corps only
    //    (kills `emit_allow_war_updated_for_alliance -> ()`).
    emit_allow_war_updated_for_alliance(&ctx, alliance_id, true);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.fleet_and_social_ops.corp_allow_war.get(&member_a), Some(&true));
        assert_eq!(snap.fleet_and_social_ops.corp_allow_war.get(&member_b), Some(&true));
        assert_eq!(snap.fleet_and_social_ops.corp_allow_war.get(&non_member), None);
    });
    emit_allow_war_updated_for_alliance(&ctx, alliance_id, false);
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.fleet_and_social_ops.corp_allow_war.get(&member_a), Some(&false));
        assert_eq!(snap.fleet_and_social_ops.corp_allow_war.get(&member_b), Some(&false));
    });

    // 2. handle_batch3_gm_slash_cmd returns `None` on non-batch3 command & non-empty keyval on valid command
    //    (kills `-> Some(Ok(Default::default()))` and `-> None`).
    assert!(handle_batch3_gm_slash_cmd(&ctx, char_id, Some(30_000_142), "").is_none());
    assert!(handle_batch3_gm_slash_cmd(&ctx, char_id, Some(30_000_142), "/unknownslashcmd").is_none());

    let res = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(30_000_142), "/achievements reset")
        .expect("recognized command must return Some")
        .expect("command succeeds");
    assert_eq!(res.dict_get("reset"), Some(&PyRep::Bool(true)));
    assert_eq!(res.dict_get("characterID"), Some(&PyRep::Integer(char_id)));
}

#[test]
fn cleartimers_removes_corvette_cooldown_and_structure_state_slash_updates_state() {
    let (ctx, char_id) = make_ctx();
    let sys_id = 30_000_142_u32;
    let corp_id = 98_000_801_i64;
    let sid = 1_000_990_001_i64;
    let now = ctx.now_unix();
    let claim_key = -8_800_000_i64 - char_id;

    // #1054: /cleartimers clears persisted corvette cooldown timestamp.
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_custom_names
            .insert(claim_key, (now + 120).to_string());
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.solar_system_id = sys_id;
        }
        snap.structures.insert(
            sid,
            UpwellStructureRecord {
                structure_id: sid,
                type_id: 35_832,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Test Astrahus".into(),
                position: [1_500_000.0, 0.0, 0.0],
                state: "Anchoring".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 0.0,
                armor_hp: 10_000.0,
                hull_hp: 10_000.0,
                reinforced_until_unix: now + 86_400,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let clear_rep = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/cleartimers")
        .expect("/cleartimers handled")
        .expect("/cleartimers succeeds");
    assert_eq!(clear_rep.dict_get("cleared"), Some(&PyRep::Bool(true)));
    ctx.db.with_snapshot(|snap| {
        assert!(
            !snap.item_custom_names.contains_key(&claim_key),
            "/cleartimers must clear persisted corvette cooldown key"
        );
    });

    // #1058: /structure state validation and state transitions + notifications.
    let _ = ctx.drain_notifications_for_char(char_id);
    for bad_cmd in [
        "/structure",
        "/structure invalid 1001 110",
        "/structure state notanid 110",
        &format!("/structure state {sid} 0"),
        &format!("/structure state {sid} 999"),
    ] {
        let err = handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), bad_cmd)
            .expect("/structure handled")
            .expect_err("invalid /structure syntax or state ID must fail");
        assert_eq!(err.code, "InvalidSlashArgument", "cmd: {bad_cmd}");
    }

    let missing_err =
        handle_batch3_gm_slash_cmd(&ctx, char_id, Some(sys_id), "/structure state 999999999 110")
            .expect("/structure handled")
            .expect_err("missing structure must return StructureNotFound");
    assert_eq!(missing_err.code, "StructureNotFound");

    let vuln_rep = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        Some(sys_id),
        &format!("/structure state {sid} 110"),
    )
    .expect("/structure handled")
    .expect("/structure state 110 must succeed");
    assert_eq!(vuln_rep.dict_get("oldState"), Some(&PyRep::String("Anchoring".into())));
    assert_eq!(
        vuln_rep.dict_get("newState"),
        Some(&PyRep::String("ShieldVulnerable".into()))
    );
    ctx.db.with_snapshot(|snap| {
        let st = snap.structures.get(&sid).expect("structure present");
        assert_eq!(st.state, "ShieldVulnerable");
        assert_eq!(st.reinforced_until_unix, 0);
        assert!(st.shield_hp > 0.0 && st.armor_hp > 0.0 && st.hull_hp > 0.0);
    });
    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(
        notifs
            .iter()
            .any(|n| n.event == "OnCorporationStructuresUpdated"),
        "expected OnCorporationStructuresUpdated: {notifs:?}"
    );
    assert!(
        notifs.iter().any(|n| n.event == "OnStructureStateChanged"),
        "expected OnStructureStateChanged: {notifs:?}"
    );
    assert!(
        notifs
            .iter()
            .any(|n| n.event == "OnCurrentStructureStateChanged"),
        "expected OnCurrentStructureStateChanged: {notifs:?}"
    );

    let armor_rf = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        Some(sys_id),
        &format!("/structure state {sid} 111"),
    )
    .expect("/structure handled")
    .expect("/structure state 111 must succeed");
    assert_eq!(
        armor_rf.dict_get("newState"),
        Some(&PyRep::String("ArmorReinforced".into()))
    );
    ctx.db.with_snapshot(|snap| {
        let st = snap.structures.get(&sid).expect("structure present");
        assert_eq!(st.state, "ArmorReinforced");
        assert!(st.reinforced_until_unix > now);
        assert_eq!(st.shield_hp, 0.0);
    });

    let hull_rf = handle_batch3_gm_slash_cmd(
        &ctx,
        char_id,
        Some(sys_id),
        &format!("/structure state {sid} 113"),
    )
    .expect("/structure handled")
    .expect("/structure state 113 must succeed");
    assert_eq!(
        hull_rf.dict_get("newState"),
        Some(&PyRep::String("HullReinforced".into()))
    );
    ctx.db.with_snapshot(|snap| {
        let st = snap.structures.get(&sid).expect("structure present");
        assert_eq!(st.state, "HullReinforced");
        assert!(st.reinforced_until_unix > now);
        assert_eq!(st.shield_hp, 0.0);
        assert_eq!(st.armor_hp, 0.0);
    });
}

#[test]
fn gm_bridge_batch3_slash_commands_target_explicit_player_char_id() {
    let (ctx, player_cid) = make_ctx();
    let gm_cid = 90_000_003_i64;
    let gm_sys = 30_000_142_u32;
    let player_sys = 30_002_187_u32;
    let gm_corp = 98_000_901_i64;
    let player_corp = 98_000_902_i64;
    let gm_sid = 1_000_992_001_i64;
    let player_sid = 1_000_992_002_i64;
    let gm_job = 810_001_i64;
    let player_job = 810_002_i64;
    let now = ctx.now_unix();
    let skill_tid = 3402_u32;

    ctx.db.with_mut_snapshot(|snap| {
        let mut gm_ch = snap.characters[&player_cid].clone();
        gm_ch.character_id = gm_cid;
        gm_ch.name = "Admin GM".into();
        gm_ch.solar_system_id = gm_sys;
        gm_ch.corporation_id = gm_corp;
        snap.characters.insert(gm_cid, gm_ch);

        if let Some(ch) = snap.characters.get_mut(&player_cid) {
            ch.solar_system_id = player_sys;
            ch.corporation_id = player_corp;
            ch.clone_grade = 2;
            ch.skill_points = 0.0;
            ch.last_clone_jump_unix = now;
            ch.jump_fatigue_minutes = 50.0;
            ch.jump_cooldown_until_unix = now + 600;
            ch.jump_fatigue_until_unix = now + 3_600;
        }
        if let Some(ch) = snap.characters.get_mut(&gm_cid) {
            ch.last_clone_jump_unix = now;
            ch.jump_cooldown_until_unix = now + 600;
        }

        for (cid_k, paused_sp) in [(gm_cid, 0.0_f64), (player_cid, 0.0_f64)] {
            snap.skills.entry(cid_k).or_default().insert(
                skill_tid,
                eve_db::TrainedSkillRecord {
                    type_id: skill_tid,
                    level: 0,
                    skill_points: paused_sp,
                },
            );
            snap.paused_skill_queues.insert(cid_k);
            snap.set_skill_queue(
                cid_k,
                vec![eve_db::SkillQueueEntry {
                    type_id: skill_tid,
                    target_level: 1,
                    start_sp: 0.0,
                    end_sp: 250.0,
                    duration_seconds: 500.0,
                    started_at_unix: Some(now),
                }],
            );
        }

        for (jid, installer) in [(gm_job, gm_cid), (player_job, player_cid)] {
            snap.industry_jobs.insert(
                jid,
                eve_db::IndustryJobRecord {
                    job_id: jid,
                    installer_id: installer,
                    facility_id: 60_003_760,
                    blueprint_item_id: 700_000 + jid,
                    blueprint_type_id: 587,
                    activity_id: 1,
                    runs: 1,
                    product_type_id: 587,
                    status: "Active".into(),
                    duration_seconds: 3_600,
                    start_unix: now,
                    blueprint_location_id: 60_003_760,
                    output_location_id: 60_003_760,
                    cost: Some(1_000.0),
                    licensed_runs: None,
                    probability: None,
                    completed_unix: None,
                    completed_character_id: None,
                },
            );
        }

        for (sid_k, owner_corp, sys_k, name) in [
            (gm_sid, gm_corp, gm_sys, "GM Sys Citadel"),
            (player_sid, player_corp, player_sys, "Player Sys Citadel"),
        ] {
            snap.structures.insert(
                sid_k,
                UpwellStructureRecord {
                    structure_id: sid_k,
                    type_id: 35_832,
                    owner_corp_id: owner_corp,
                    solar_system_id: sys_k,
                    name: name.into(),
                    position: [1_500_000.0, 0.0, 0.0],
                    state: "ArmorReinforced".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    shield_hp: 0.0,
                    armor_hp: 10_000.0,
                    hull_hp: 10_000.0,
                    reinforced_until_unix: now + 86_400,
                    last_damage_tick: 0,
                    last_damage_unix: 0,
                    self_destruct_at_unix: None,
                },
            );
        }
        snap.item_custom_names
            .insert(-8_800_000_i64 - player_cid, (now + 120).to_string());
        snap.item_custom_names
            .insert(-8_800_000_i64 - gm_cid, (now + 120).to_string());
    });
    let _ = ctx
        .db
        .acquire_online_lock(2, 502, Some(gm_cid), true, now);
    crate::router::session_transition::record_session_change_timer(&ctx, gm_cid, now, gm_sys, 0, "gm");
    crate::router::session_transition::record_session_change_timer(&ctx, player_cid, now, player_sys, 0, "pl");
    ctx.db.with_mut_snapshot(|snap| {
        let cw = snap.combat_crimewatch_state.as_inner_mut();
        cw.npc_timers.insert(player_cid, now + 300);
        cw.npc_timers.insert(gm_cid, now + 300);
    });
    let _ = ctx.drain_notifications_for_char(gm_cid);
    let _ = ctx.drain_notifications_for_char(player_cid);

    let sk_res = handle_batch3_gm_slash_cmd(
        &ctx,
        gm_cid,
        Some(gm_sys),
        &format!("/completeskills {player_cid} all"),
    )
    .expect("handled")
    .expect("completeskills target player");
    assert_eq!(sk_res.dict_get("remainingQueueLen"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.skills[&player_cid][&skill_tid].level, 1);
        assert!(snap.paused_skill_queues.contains(&gm_cid));
        assert_eq!(snap.skills[&gm_cid][&skill_tid].level, 0);
    });

    let ind_res = handle_batch3_gm_slash_cmd(
        &ctx,
        gm_cid,
        Some(gm_sys),
        &format!("/completeindustry {player_cid}"),
    )
    .expect("handled")
    .expect("completeindustry target player");
    assert_eq!(ind_res.dict_get("readyJobCount"), Some(&PyRep::Integer(1)));
    assert_eq!(
        ind_res.dict_get("jobIDs"),
        Some(&PyRep::List(vec![PyRep::Integer(player_job)]))
    );
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.industry_jobs[&player_job].status, "Ready");
        assert_eq!(snap.industry_jobs[&gm_job].status, "Active");
    });

    let up_res = handle_batch3_gm_slash_cmd(
        &ctx,
        gm_cid,
        Some(gm_sys),
        &format!("/upwelltimer {player_cid}"),
    )
    .expect("handled")
    .expect("upwelltimer target player");
    assert_eq!(up_res.dict_get("updatedCount"), Some(&PyRep::Integer(1)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&player_sid].state, "ArmorVulnerable");
        assert_eq!(snap.structures[&gm_sid].state, "ArmorReinforced");
    });

    let clr_res = handle_batch3_gm_slash_cmd(
        &ctx,
        gm_cid,
        Some(gm_sys),
        &format!("/cleartimers {player_cid}"),
    )
    .expect("handled")
    .expect("cleartimers target player");
    assert_eq!(clr_res.dict_get("cleared"), Some(&PyRep::Bool(true)));
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, player_cid).is_none());
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, gm_cid).is_some());
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&player_cid].jump_cooldown_until_unix, 0);
        assert!(!snap.item_custom_names.contains_key(&(-8_800_000_i64 - player_cid)));
        assert_eq!(snap.characters[&gm_cid].jump_cooldown_until_unix, now + 600);
        assert!(snap.item_custom_names.contains_key(&(-8_800_000_i64 - gm_cid)));
        assert!(!snap.combat_crimewatch_state.npc_timers.contains_key(&player_cid));
        assert!(snap.combat_crimewatch_state.npc_timers.contains_key(&gm_cid));
    });

    let anom_res = handle_batch3_gm_slash_cmd(
        &ctx,
        gm_cid,
        Some(gm_sys),
        &format!("/spawnanomaly {player_cid} 10001"),
    )
    .expect("handled")
    .expect("spawnanomaly target player");
    assert_eq!(
        anom_res.dict_get("solarSystemID"),
        Some(&PyRep::Integer(i64::from(player_sys)))
    );

    crate::router::session_transition::record_session_change_timer(&ctx, player_cid, now, player_sys, 0, "pl2");
    let adv_res = handle_batch3_gm_slash_cmd(
        &ctx,
        gm_cid,
        Some(gm_sys),
        &format!("/advancetime {player_cid} 60"),
    )
    .expect("handled")
    .expect("advancetime target player");
    assert_eq!(adv_res.dict_get("advancedSeconds"), Some(&PyRep::Integer(60)));
    assert_eq!(adv_res.dict_get("characterID"), Some(&PyRep::Integer(player_cid)));
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, player_cid).is_none());
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, gm_cid).is_some());

    // Fail closed with CharacterNotFound on explicit character-range IDs (>= 3_000_000) absent
    // from snap.characters rather than falling back to caller_cid and parsing them as secs/dungeon_id.
    let pre_unknown_now = ctx.now_unix();
    let unknown_cid = 99_999_999_i64;
    for bad_cmd in [
        format!("/advancetime {unknown_cid} 60"),
        format!("/advancetime 60 {unknown_cid}"),
        format!("/completeskills {unknown_cid} 10"),
        format!("/spawnanomaly {unknown_cid}"),
        format!("/upwelltimer {unknown_cid}"),
        format!("/completeindustry {unknown_cid}"),
        format!("/cleartimers {unknown_cid}"),
    ] {
        let err = handle_batch3_gm_slash_cmd(&ctx, gm_cid, Some(gm_sys), &bad_cmd)
            .expect("handled")
            .expect_err("unknown explicit char_id must fail closed");
        assert_eq!(err.code, "CharacterNotFound", "for command {bad_cmd}");
    }
    assert_eq!(ctx.now_unix(), pre_unknown_now);
    assert!(crate::router::session_transition::get_session_change_timer(&ctx, gm_cid).is_some());
}

#[tokio::test]
async fn fast_forward_and_sync_space_clock_recharges_cap_and_emits_cap_sync_without_sim_clock_rebase() {
    let (ctx, char_id) = make_ctx();
    let sys_id = 30_000_142u32;
    let ship_id = 99_100_001i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                dynamic_attributes: std::collections::HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        let prev_meta = snap.sp6_lifecycle.ship_combat_hp.get(&(-ship_id)).copied();
        let cap_encoded = prev_meta.map(|m| m.shield_hp).unwrap_or(0.0);
        let next_epoch = prev_meta
            .map(|m| m.hull_hp.max(0.0).round() as u64)
            .unwrap_or(0)
            .saturating_add(1);
        snap.sp6_lifecycle.ship_combat_hp.insert(
            -ship_id,
            eve_db::PersistedCombatHp {
                shield_hp: cap_encoded,
                armor_hp: sys_id as f64,
                hull_hp: next_epoch as f64,
            },
        );
    });
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let mut cs = eve_destiny::CombatState::default();
    cs.max_capacitor = 168_750.0;
    cs.capacitor = 200.0;
    cs.capacitor_recharge_time_ms = 5_625_000.0;
    cs.max_shield_hp = 1_000.0;
    cs.shield_hp = 500.0;
    cs.shield_recharge_time_ms = 600_000.0;
    sys_h.try_spawn_ball_with_combat(
        eve_destiny::Ball {
            id: ship_id,
            type_id: 587,
            position: glam::DVec3::ZERO,
            velocity: glam::DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        },
        cs,
    );
    let _ = ctx.drain_notifications_for_char(char_id);

    let sim_before = ctx.now_system_sim_filetime_ticks_for_ship(char_id, ship_id);
    fast_forward_and_sync_space_clock(&ctx, char_id, Some((sys_id, ship_id)), 6_000).await;
    let sim_after = ctx.now_system_sim_filetime_ticks_for_ship(char_id, ship_id);
    let wall_after = ctx.now_blueos_filetime_ticks();

    let post = sys_h
        .get_combat_state(ship_id)
        .await
        .unwrap()
        .expect("ship combat state remains present");
    assert!(post.capacitor > 165_000.0, "expected recharged cap > 165000, got {}", post.capacitor);
    let db_cap = ctx
        .db
        .with_snapshot(|s| s.items[&ship_id].dynamic_attributes.get(&18).copied())
        .expect("dynamic attr 18 must be synced");
    assert!((db_cap - post.capacitor).abs() < 1e-3);

    let notifs = ctx.drain_notifications_for_char(char_id);
    assert!(notifs.iter().any(|n| n.event == "OnCapacitorChange"));
    assert!(notifs.iter().any(|n| n.event == "OnModuleAttributeChanges"));
    assert!(
        !notifs.iter().any(|n| n.event == "DoSimClockRebase"),
        "#1015: must never emit DoSimClockRebase"
    );
    // `#1268`: OnModuleAttributeChanges after +6000s fast-forward uses unrebased system sim clock
    // instead of jumping +6000s ahead of client sim time (`wall_after`).
    let mut checked_ts = 0usize;
    for n in notifs.iter().filter(|n| n.event == "OnModuleAttributeChanges") {
        if let Some(PyRep::List(entries)) = n.args.first() {
            for entry in entries {
                if let PyRep::Tuple(t) | PyRep::List(t) = entry {
                    let ts = t[4].as_i64().expect("OnModuleAttributeChange timestamp");
                    assert!(
                        ts >= sim_before && ts <= sim_after,
                        "expected sim-aligned ts in [{sim_before}, {sim_after}], got {ts} (wall_after={wall_after})"
                    );
                    checked_ts += 1;
                }
            }
        }
    }
    assert!(checked_ts >= 1, "expected at least 1 OnModuleAttributeChanges entry");
}
