//! Industry (`E-4`) and Planetary Interaction (`E-5`, `E-6`) integration tests.
//!
//! Covers:
//! - E-4: Industry jobs engine (`blueprintManager`, `facilityManager`, `industryManager`)
//! - E-5 / E-6: Planetary Interaction (`planetMgr` colonies, command centers, pins, links, extraction, schematics, customs)



use crate::common;
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, TrainedSkillRecord, TypeId};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;
use eve_server_economy::services::industry_pi::MAX_DISPLAY_QUALITY;
use std::collections::HashMap;

const JITA_STATION_ID: i64 = 60_003_760;
const JITA_PLANET_ID: i64 = 40_009_082;
const TRITANIUM_TYPE_ID: TypeId = 34;
const RIFTER_BP_ITEM_ID: i64 = 100_000_007;
const RIFTER_BP_TYPE_ID: TypeId = 691;
const COMMAND_CENTER_UPGRADES_SKILL: TypeId = 2505;
const INTERPLANETARY_CONSOLIDATION_SKILL: TypeId = 2495;

async fn setup_pilot(
    ctx: &ServerContext,
    session_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let kw = HashMap::new();
    let mut sess = SessionState::new(session_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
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
    .expect("SelectCharacterID");
    sess
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None)
        .await
}

#[tokio::test]
async fn test_e4_industry_jobs_lifecycle_manufacturing_research_and_copying() {
    // parity: feat:industry.manufacturing, feat:industry.research-me, feat:industry.research-te, feat:industry.copying, plan:E-4
    eve_testkit::attest(&["feat:industry.manufacturing", "feat:industry.research-me", "feat:industry.research-te", "feat:industry.copying"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut s1 = setup_pilot(&ctx, 401, "demo", "demo-secret", 90_000_001).await;

    // 1. Manufacturing Job (activity_id = 1)
    let trit_before = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .find(|i| {
                i.owner_id == 90_000_001
                    && i.location_id == JITA_STATION_ID
                    && i.flag == InventoryFlag::Hangar
                    && i.type_id == TRITANIUM_TYPE_ID
            })
            .map(|i| i.quantity)
            .unwrap_or(0)
    });
    assert!(trit_before >= 32_000, "Ensure pilot has enough Tritanium for manufacturing");

    let s1_bal_before_job = ctx.db.get_character(90_000_001).unwrap().balance;

    let mfg_install = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[
            PyRep::Integer(RIFTER_BP_TYPE_ID as i64),
            PyRep::Integer(1), // Manufacturing
            PyRep::Integer(1), // 1 run
        ],
    )
    .await
    .expect("InstallJob Manufacturing");

    let PyRep::KeyVal(mfg_kv) = mfg_install else { panic!("Expected KeyVal"); };
    let mfg_job_id = mfg_kv.get("jobID").and_then(|v| v.as_i64()).unwrap();
    let tax_charged = mfg_kv.get("facilityTaxISK").and_then(|v| v.as_f64()).unwrap();
    assert_eq!(tax_charged, 640.0);
    let total_cost = mfg_kv.get("totalJobCostISK").and_then(|v| v.as_f64()).unwrap();

    let s1_bal_after_install = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(s1_bal_before_job.0 - s1_bal_after_install.0, eve_db::IskCents::from_f64_isk(total_cost).0);
    let has_tax_journal = ctx.db.with_snapshot(|snap| {
        snap.wallet_journal.iter().any(|j| {
            j.character_id == 90_000_001 && j.entry_type == "IndustryFacilityTax"
        })
    });
    assert!(has_tax_journal, "Wallet journal must record IndustryFacilityTax");

    let bp_flag = ctx.db.with_snapshot(|snap| { snap.items.get(&RIFTER_BP_ITEM_ID).map(|i| i.flag) });
    assert_eq!(bp_flag, Some(InventoryFlag::Locked));

    let jobs_rep = rpc(&ctx, &mut s1, "industryManager", "GetJobsByOwner", &[])
        .await
        .expect("GetJobsByOwner");
    let PyRep::List(jobs_list) = jobs_rep else { panic!("Expected List"); };
    assert!(jobs_list.iter().any(|j| match j {
        PyRep::KeyVal(kv) => kv.get("jobID").and_then(|v| v.as_i64()) == Some(mfg_job_id),
        _ => false,
    }));

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(j) = snap.industry_jobs.get_mut(&mfg_job_id) { j.start_unix = 0; }
    });

    let complete_mfg = rpc(&ctx, &mut s1, "industryManager", "CompleteJob", &[PyRep::Integer(mfg_job_id)],)
    .await
    .expect("CompleteJob Manufacturing");
    let PyRep::KeyVal(cmfg_kv) = complete_mfg else { panic!("Expected KeyVal"); };
    let delivered_ship_id = cmfg_kv.get("deliveredItemID").and_then(|v| v.as_i64()).unwrap();
    assert_eq!(cmfg_kv.get("productTypeID"), Some(&PyRep::Integer(587)));

    let ship_in_hangar = ctx.db.with_snapshot(|snap| {
        snap.items.get(&delivered_ship_id).map(|i| {
            i.owner_id == 90_000_001
                && i.location_id == JITA_STATION_ID
                && i.flag == InventoryFlag::Hangar
                && i.type_id == 587
        })
    });
    assert_eq!(ship_in_hangar, Some(true));

    let bp_unlocked = ctx.db.with_snapshot(|snap| { snap.items.get(&RIFTER_BP_ITEM_ID).map(|i| i.flag) });
    assert_eq!(bp_unlocked, Some(InventoryFlag::Hangar));

    // 2. Research TE (activity 3)
    let te_install = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::Integer(RIFTER_BP_TYPE_ID as i64), PyRep::Integer(3), PyRep::Integer(1),],
    )
    .await
    .expect("InstallJob TE");
    let PyRep::KeyVal(te_kv) = te_install else { panic!("Expected KeyVal"); };
    let te_job_id = te_kv.get("jobID").and_then(|v| v.as_i64()).unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(j) = snap.industry_jobs.get_mut(&te_job_id) { j.start_unix = 0; }
    });
    rpc(&ctx, &mut s1, "industryManager", "CompleteJob", &[PyRep::Integer(te_job_id)])
        .await
        .expect("CompleteJob TE");
    let te_level = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&RIFTER_BP_ITEM_ID)
            .and_then(|bp| bp.dynamic_attributes.get(&1113).copied())
    });
    assert_eq!(te_level, Some(2.0));

    // 3. Research ME (activity 4)
    let me_install = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::Integer(RIFTER_BP_TYPE_ID as i64), PyRep::Integer(4), PyRep::Integer(1),],
    )
    .await
    .expect("InstallJob ME");
    let PyRep::KeyVal(me_kv) = me_install else { panic!("Expected KeyVal"); };
    let me_job_id = me_kv.get("jobID").and_then(|v| v.as_i64()).unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(j) = snap.industry_jobs.get_mut(&me_job_id) { j.start_unix = 0; }
    });
    rpc(&ctx, &mut s1, "industryManager", "CompleteJob", &[PyRep::Integer(me_job_id)])
        .await
        .expect("CompleteJob ME");
    let me_level = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&RIFTER_BP_ITEM_ID)
            .and_then(|bp| bp.dynamic_attributes.get(&1112).copied())
    });
    assert_eq!(me_level, Some(1.0));

    // 4. Copying (activity 5)
    let copy_install = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::Integer(RIFTER_BP_TYPE_ID as i64), PyRep::Integer(5), PyRep::Integer(3),],
    )
    .await
    .expect("InstallJob Copying");
    let PyRep::KeyVal(copy_kv) = copy_install else { panic!("Expected KeyVal"); };
    let copy_job_id = copy_kv.get("jobID").and_then(|v| v.as_i64()).unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(j) = snap.industry_jobs.get_mut(&copy_job_id) { j.start_unix = 0; }
    });
    let complete_copy = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "CompleteJob",
        &[PyRep::Integer(copy_job_id)],
    )
    .await
    .expect("CompleteJob Copying");
    let PyRep::KeyVal(ccopy_kv) = complete_copy else { panic!("Expected KeyVal"); };
    let bpc_item_id = ccopy_kv.get("deliveredItemID").and_then(|v| v.as_i64()).unwrap();
    let bpc_record = ctx.db.with_snapshot(|snap| snap.items.get(&bpc_item_id).cloned()).unwrap();
    assert!(bpc_record.is_blueprint_copy);
    assert_eq!(bpc_record.blueprint_runs_remaining, Some(3));
    assert_eq!(bpc_record.type_id, RIFTER_BP_TYPE_ID);
}

#[tokio::test]
async fn test_e5_planetary_interaction_lifecycle() {
    // parity: feat:pi.extractor-program, feat:pi.factory-cycles, feat:pi.routes
    eve_testkit::attest(&["feat:pi.extractor-program", "feat:pi.factory-cycles", "feat:pi.routes"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let mut s1 = setup_pilot(&ctx, 501, "demo", "demo-secret", 90_000_001).await;

    let s1_ship_id = s1.ship_id.expect("s1 active ship");
    s1.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.station_id = None; }
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(
            id,
            InventoryItemRecord {
                item_id: id,
                type_id: 2534,
                owner_id: 90_000_001,
                location_id: s1_ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let create_colony = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Integer(1),
                PyRep::Integer(2534),
                PyRep::Real(0.1),
                PyRep::Real(0.2),
            ])]),
        ],
    )
    .await
    .expect("UserUpdateNetwork");
    s1.station_id = Some(JITA_STATION_ID);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.station_id = Some(JITA_STATION_ID); }
    });
    let PyRep::KeyVal(col_kv) = create_colony else { panic!("Expected KeyVal"); };
    assert_eq!(col_kv.get("commandCenterLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(col_kv.get("pinsCount"), Some(&PyRep::Integer(1)));
    // After `UserUpdateNetwork` returns, the V24 client's `ClientPlanet._SubmitChanges` scatters
    // these itself; the server must not send them.
    let pi_notifs = ctx.drain_notifications_for_char(90_000_001);
    for local in [
        "OnPlanetChangesSubmitted",
        "OnColonyPinCountUpdated",
        "OnPlanetCommandCenterDeployedOrRemoved",
    ] {
        assert!(pi_notifs.iter().all(|n| n.event != local), "{local} is client-local");
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills
            .entry(90_000_001)
            .or_default()
            .remove(&COMMAND_CENTER_UPGRADES_SKILL);
    });

    let upgrade_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UpgradeCommandCenter",
        &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(2)],
    )
    .await
    .unwrap_err();
    assert_eq!(upgrade_err.code, "CantUpgradeCommandCenterSkillRequired");

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills
            .entry(90_000_001)
            .or_default()
            .insert(
                COMMAND_CENTER_UPGRADES_SKILL,
                TrainedSkillRecord {
                    type_id: COMMAND_CENTER_UPGRADES_SKILL,
                    level: 3,
                    skill_points: 256_000.0,
                },
            );
    });

    let s1_bal_before_up = ctx.db.get_character(90_000_001).unwrap().balance;
    let upgrade_res = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UpgradeCommandCenter",
        &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(2)],
    )
    .await
    .expect("UpgradeCommandCenter level 2");
    let PyRep::KeyVal(up_kv) = upgrade_res else { panic!("Expected KeyVal"); };
    assert_eq!(up_kv.get("commandCenterLevel"), Some(&PyRep::Integer(2)));
    assert_eq!(up_kv.get("pinsCount"), Some(&PyRep::Integer(3)));

    let s1_bal_after_up = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(s1_bal_before_up.0 - s1_bal_after_up.0, 151_000_000);

    let has_cc_journal = ctx.db.with_snapshot(|snap| {
        snap.wallet_journal.iter().any(|j| {
            j.character_id == 90_000_001 && j.entry_type == "PlanetCommandCenterUpgrade"
        })
    });
    assert!(has_cc_journal);

    let p1_type: TypeId = 3645;
    ctx.db.with_mut_snapshot(|snap| {
        let mut net = eve_server_economy::services::industry_pi::load_pi_network(snap, 90_000_001, JITA_PLANET_ID, 2);
        if let Some(pin) = net.pins.first_mut() {
            pin.contents.insert(p1_type, 40);
        }
        eve_server_economy::services::industry_pi::save_pi_network(snap, 90_000_001, JITA_PLANET_ID, &net);
    });

    let route_res = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserLaunchCommodities",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::Integer(p1_type as i64),
            PyRep::Integer(40),
            PyRep::String("Hangar".into()),
        ],
    )
    .await
    .expect("UserLaunchCommodities");
    let PyRep::KeyVal(route_kv) = route_res else { panic!("Expected KeyVal"); };
    assert_eq!(route_kv.get("routedQuantity"), Some(&PyRep::Integer(40)));

    let hangar_water = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| {
                i.owner_id == 90_000_001
                    && i.location_id == JITA_PLANET_ID
                    && i.flag == InventoryFlag::Hangar
                    && i.type_id == p1_type
            })
            .map(|i| i.quantity)
            .sum::<i32>()
    });
    assert!(hangar_water >= 40);
}

#[tokio::test]
async fn test_industry_blueprint_data_facilities_jobs() {
    // parity: feat:industry.blueprint-data, feat:industry.facilities, feat:industry.install-job
    eve_testkit::attest(&["feat:industry.blueprint-data", "feat:industry.facilities", "feat:industry.install-job"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut s1 = setup_pilot(&ctx, 402, "demo", "demo-secret", 90_000_001).await;

    let ind_corp_id = 98_000_402_i64;
    let (rifter_bpo_id, rifter_bpc_id, raitaru_id) = ctx.db.with_mut_snapshot(|snap| {
        let corp_id = ind_corp_id;
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.corporation_id = corp_id;
        }
        snap.corporations.insert(
            corp_id,
            { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = corp_id;
                __corp.name = "Industry Test Corp".into();
                __corp.ticker = "INDT".into();
                __corp.ceo_id = 90_000_001;
                __corp.members.insert(90_000_001);
                __corp.member_roles.insert(90_000_001, u64::MAX);
                __corp },
        );
        snap.next_entity_id += 1;
        let bpo_id = snap.next_entity_id;
        snap.items.insert(
            bpo_id,
            InventoryItemRecord {
                item_id: bpo_id,
                type_id: RIFTER_BP_TYPE_ID,
                owner_id: 90_000_001,
                location_id: JITA_STATION_ID,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
                dynamic_attributes: HashMap::from([(1112, 8.0), (1113, 16.0)]),
                version: 1,
                ..Default::default()
            },
        );
        snap.next_entity_id += 1;
        let struct_id = snap.next_entity_id;
        snap.items.insert(
            struct_id,
            InventoryItemRecord {
                item_id: struct_id,
                type_id: 35825, // Raitaru
                owner_id: corp_id,
                location_id: 30_000_142,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.next_entity_id += 1;
        let bpc_id = snap.next_entity_id;
        snap.items.insert(
            bpc_id,
            InventoryItemRecord {
                item_id: bpc_id,
                type_id: RIFTER_BP_TYPE_ID,
                owner_id: 90_000_001,
                location_id: struct_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                is_blueprint_copy: true,
                blueprint_runs_remaining: Some(5),
                dynamic_attributes: HashMap::from([(1112, 10.0), (1113, 20.0)]),
                version: 1,
                ..Default::default()
            },
        );
        snap.skills.entry(90_000_001).or_default().remove(&3387);
        snap.skills.entry(90_000_001).or_default().remove(&24625);
        (bpo_id, bpc_id, struct_id)
    });
    s1.corporation_id = Some(ind_corp_id);

    // 1. GetBlueprintData & GetBlueprintDataByOwner return BPO/BPC, ME, TE, runs remaining, and location
    let bp_data = rpc(&ctx, &mut s1, "blueprintManager", "GetBlueprintData", &[PyRep::Integer(rifter_bpo_id)])
        .await
        .expect("blueprintManager.GetBlueprintData BPO");
    assert_eq!(bp_data.dict_get("blueprintID").and_then(|v| v.as_i64()), Some(rifter_bpo_id));
    assert_eq!(bp_data.dict_get("blueprintTypeID").and_then(|v| v.as_i64()), Some(RIFTER_BP_TYPE_ID as i64));
    assert_eq!(bp_data.dict_get("productTypeID").and_then(|v| v.as_i64()), Some(587));
    assert_eq!(bp_data.dict_get("original").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(bp_data.dict_get("materialEfficiency").and_then(|v| v.as_i64()), Some(8));
    assert_eq!(bp_data.dict_get("timeEfficiency").and_then(|v| v.as_i64()), Some(16));
    assert_eq!(bp_data.dict_get("runsRemaining").and_then(|v| v.as_i64()), Some(-1));
    assert_eq!(bp_data.dict_get("facilityID").and_then(|v| v.as_i64()), Some(JITA_STATION_ID));
    assert_eq!(bp_data.dict_get("locationID").and_then(|v| v.as_i64()), Some(JITA_STATION_ID));
    let PyRep::List(bp_mats) = bp_data.dict_get("materials").expect("materials") else { panic!("Expected List") };
    assert!(bp_mats.iter().any(|m| m.dict_get("typeID").and_then(|v| v.as_i64()) == Some(TRITANIUM_TYPE_ID as i64) && m.dict_get("quantity").and_then(|v| v.as_i64()) == Some(32_000)));
    let PyRep::List(bp_skills) = bp_data.dict_get("skills").expect("skills") else { panic!("Expected List") };
    assert!(bp_skills.iter().any(|sk| sk.dict_get("typeID").and_then(|v| v.as_i64()) == Some(3380) && sk.dict_get("level").and_then(|v| v.as_i64()) == Some(1)));

    let owner_bps = rpc(&ctx, &mut s1, "blueprintManager", "GetBlueprintDataByOwner", &[PyRep::Integer(90_000_001)])
        .await
        .expect("GetBlueprintDataByOwner");
    let PyRep::Tuple(owner_pair) = owner_bps else { panic!("Expected (bps, bpCounts) Tuple") };
    assert_eq!(owner_pair.len(), 2);
    let PyRep::List(ref owner_bp_list) = owner_pair[0] else { panic!("Expected blueprint List at tuple[0]") };
    assert!(matches!(owner_pair[1], PyRep::Dict(_)));
    let bpo_entry = owner_bp_list.iter().find(|b| b.dict_get("itemID").and_then(|v| v.as_i64()) == Some(rifter_bpo_id)).expect("BPO in GetBlueprintDataByOwner");
    assert_eq!(bpo_entry.dict_get("original").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(bpo_entry.dict_get("materialEfficiency").and_then(|v| v.as_i64()), Some(8));
    assert_eq!(bpo_entry.dict_get("timeEfficiency").and_then(|v| v.as_i64()), Some(16));
    assert_eq!(bpo_entry.dict_get("runsRemaining").and_then(|v| v.as_i64()), Some(-1));
    assert_eq!(bpo_entry.dict_get("facilityID").and_then(|v| v.as_i64()), Some(JITA_STATION_ID));
    let bpc_entry = owner_bp_list.iter().find(|b| b.dict_get("itemID").and_then(|v| v.as_i64()) == Some(rifter_bpc_id)).expect("BPC in GetBlueprintDataByOwner");
    assert_eq!(bpc_entry.dict_get("original").and_then(|v| v.as_bool()), Some(false));
    assert_eq!(bpc_entry.dict_get("materialEfficiency").and_then(|v| v.as_i64()), Some(10));
    assert_eq!(bpc_entry.dict_get("timeEfficiency").and_then(|v| v.as_i64()), Some(20));
    assert_eq!(bpc_entry.dict_get("runsRemaining").and_then(|v| v.as_i64()), Some(5));
    assert_eq!(bpc_entry.dict_get("facilityID").and_then(|v| v.as_i64()), Some(raitaru_id));

    let limits_rep = rpc(&ctx, &mut s1, "blueprintManager", "GetLimits", &[]).await.expect("GetLimits");
    assert_eq!(limits_rep.dict_get("maxManufacturingJobs").and_then(|v| v.as_i64()), Some(1));

    // 2. GetFacilities / GetFacility return NPC stations and structures with activities, bonuses, and taxes
    let facilities_rep = rpc(&ctx, &mut s1, "facilityManager", "GetFacilities", &[]).await.expect("GetFacilities");
    let PyRep::List(fac_list) = facilities_rep else { panic!("Expected List") };
    let npc_fac = fac_list.iter().find(|f| f.dict_get("facilityID").and_then(|v| v.as_i64()) == Some(JITA_STATION_ID)).expect("NPC station in GetFacilities");
    assert_eq!(npc_fac.dict_get("materialModifier").and_then(|v| v.as_f64()), Some(1.0));
    assert_eq!(npc_fac.dict_get("timeModifier").and_then(|v| v.as_f64()), Some(1.0));
    assert_eq!(npc_fac.dict_get("costModifier").and_then(|v| v.as_f64()), Some(1.0));
    assert_eq!(npc_fac.dict_get("tax").and_then(|v| v.as_f64()), Some(0.0025));
    let PyRep::Dict(npc_acts) = npc_fac.dict_get("activities").expect("NPC activities") else { panic!("Expected Dict") };
    assert!(npc_acts.iter().any(|(k, v)| k == &PyRep::Integer(1) && matches!(v, PyRep::Tuple(t) if t.len() == 6)));
    assert!(npc_acts.iter().any(|(k, v)| k == &PyRep::Integer(8) && matches!(v, PyRep::Tuple(t) if t.len() == 6)));
    let struct_fac_in_list = fac_list.iter().find(|f| f.dict_get("facilityID").and_then(|v| v.as_i64()) == Some(raitaru_id)).expect("Structure in GetFacilities");
    assert_eq!(struct_fac_in_list.dict_get("typeID").and_then(|v| v.as_i64()), Some(35825));

    let raitaru_fac = rpc(&ctx, &mut s1, "facilityManager", "GetFacility", &[PyRep::Integer(raitaru_id)]).await.expect("GetFacility Raitaru");
    assert_eq!(raitaru_fac.dict_get("facilityID").and_then(|v| v.as_i64()), Some(raitaru_id));
    assert_eq!(raitaru_fac.dict_get("typeID").and_then(|v| v.as_i64()), Some(35825));
    assert_eq!(raitaru_fac.dict_get("costModifier").and_then(|v| v.as_f64()), Some(0.97));
    assert_eq!(raitaru_fac.dict_get("materialModifier").and_then(|v| v.as_f64()), Some(0.99));
    assert_eq!(raitaru_fac.dict_get("timeModifier").and_then(|v| v.as_f64()), Some(0.85));
    let PyRep::Dict(r_acts) = raitaru_fac.dict_get("activities").expect("Raitaru activities") else { panic!("Expected Dict") };
    assert!(r_acts.iter().any(|(k, v)| k == &PyRep::Integer(1) && matches!(v, PyRep::Tuple(t) if t.len() == 6)));

    let max_mods = rpc(&ctx, &mut s1, "facilityManager", "GetMaxActivityModifiers", &[]).await.expect("GetMaxActivityModifiers");
    assert_eq!(max_mods.dict_get("materialMultiplier").and_then(|v| v.as_f64()), Some(0.99));

    let neg_tax_err = rpc(
        &ctx,
        &mut s1,
        "facilityManager",
        "SetFacilityTaxes",
        &[PyRep::Integer(raitaru_id), PyRep::Dict(vec![(PyRep::Integer(1), PyRep::Real(-0.02))])],
    )
    .await
    .unwrap_err();
    assert_eq!(neg_tax_err.code, "InvalidArgument");

    rpc(
        &ctx,
        &mut s1,
        "facilityManager",
        "SetFacilityTaxes",
        &[PyRep::Integer(raitaru_id), PyRep::Dict(vec![(PyRep::Integer(1), PyRep::Real(0.05)), (PyRep::Integer(4), PyRep::Real(0.025))])],
    )
    .await
    .expect("SetFacilityTaxes");

    let taxes_rep = rpc(&ctx, &mut s1, "facilityManager", "GetFacilityTaxes", &[PyRep::Integer(raitaru_id), PyRep::None]).await.expect("GetFacilityTaxes");
    assert!((taxes_rep.dict_get("1").and_then(|v| v.as_f64()).unwrap() - 0.05).abs() < 1e-6);
    assert!((taxes_rep.dict_get("4").and_then(|v| v.as_f64()).unwrap() - 0.025).abs() < 1e-6);

    // 3. InstallJob validations: remote range, skills, materials, wallet, blueprint ownership/lock, and BOM consumption
    let remote_err = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(rifter_bpo_id)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(60_008_494)), // Amarr VIII
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(1)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(remote_err.code, "RamRangeLimitationJumpsNoSkill");

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().remove(&3380);
    });
    let skill_err = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(rifter_bpo_id)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(JITA_STATION_ID)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(1)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(skill_err.code, "RamNeedSkillForJob");
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().insert(
            3380,
            TrainedSkillRecord { type_id: 3380, level: 5, skill_points: 256_000.0 },
        );
    });

    let _trit_before_all = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.owner_id == 90_000_001 && i.location_id == JITA_STATION_ID && i.type_id == TRITANIUM_TYPE_ID)
            .map(|i| i.quantity)
            .sum::<i32>()
    });
    // Insufficient manufacturing materials (20 runs fits within EVE's 30-day cap while exceeding pilot stock);
    // 1,000 runs on Rifter BPO exceeds EVE's 30-day job duration cap cleanly.
    let dur_cap_err = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(rifter_bpo_id)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(JITA_STATION_ID)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(1_000)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(dur_cap_err.code, "RamProductionTimeExceedsLimits");

    let mat_err = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(rifter_bpo_id)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(JITA_STATION_ID)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(20)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(mat_err.code, "RamNeedMoreForJob");

    let s1_bal_before_job = ctx.db.get_character(90_000_001).unwrap().balance;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&90_000_001).unwrap().balance = IskCents(100);
    });
    let wallet_err = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(rifter_bpo_id)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(JITA_STATION_ID)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(2)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(wallet_err.code, "NotEnoughMoney");
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&90_000_001).unwrap().balance = s1_bal_before_job;
    });

    // Move BPO and manufacturing minerals to the Raitaru so facility-local V24 checks pass
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(bp) = snap.items.get_mut(&rifter_bpo_id) {
            bp.location_id = raitaru_id;
            bp.flag = InventoryFlag::Hangar;
        }
        for item in snap.items.values_mut() {
            if item.owner_id == 90_000_001
                && item.location_id == JITA_STATION_ID
                && item.flag == InventoryFlag::Hangar
                && matches!(item.type_id, 34..=40)
            {
                item.location_id = raitaru_id;
            }
        }
    });
    let trit_before_raitaru = ctx.db.with_snapshot(|snap| {
        snap.items
            .values()
            .filter(|i| i.owner_id == 90_000_001 && i.location_id == raitaru_id && i.type_id == TRITANIUM_TYPE_ID)
            .map(|i| i.quantity)
            .sum::<i32>()
    });

    let job_arg = PyRep::keyval([
        ("blueprintID", PyRep::Integer(rifter_bpo_id)),
        ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
        ("facilityID", PyRep::Integer(raitaru_id)),
        ("solarSystemID", PyRep::Integer(30_000_142)),
        ("activityID", PyRep::Integer(1)),
        ("runs", PyRep::Integer(2)),
        ("productTypeID", PyRep::Integer(587)),
        ("status", PyRep::Integer(1)),
    ]);

    let mfg_install = rpc(&ctx, &mut s1, "industryManager", "InstallJob", &[job_arg])
        .await
        .expect("InstallJob V24");
    let PyRep::KeyVal(mfg_kv) = mfg_install else { panic!("Expected KeyVal"); };
    let mfg_job_id = mfg_kv.get("jobID").and_then(|v| v.as_i64()).unwrap();
    let job_dur = mfg_kv.get("durationSeconds").and_then(|v| v.as_i64()).unwrap() as u64;
    let eiv = mfg_kv.get("estimatedItemValue").and_then(|v| v.as_f64()).unwrap();
    let sci = mfg_kv.get("systemCostIndex").and_then(|v| v.as_f64()).unwrap();
    let struct_mod = mfg_kv.get("structureCostModifier").and_then(|v| v.as_f64()).unwrap();
    let base_job_cost = mfg_kv.get("baseJobCost").and_then(|v| v.as_f64()).unwrap();
    let fac_tax_isk = mfg_kv.get("facilityTaxISK").and_then(|v| v.as_f64()).unwrap();
    let scc_isk = mfg_kv.get("sccSurchargeISK").and_then(|v| v.as_f64()).unwrap();
    let total_cost_isk = mfg_kv.get("totalJobCost").and_then(|v| v.as_f64()).unwrap();
    let expected_trit = mfg_kv.get("tritaniumRequired").and_then(|v| v.as_i64()).unwrap() as i32;

    // Verify blueprint locked on install & materials consumed on install
    let (bp_flag_during, trit_after_install) = ctx.db.with_snapshot(|snap| {
        let f = snap.items.get(&rifter_bpo_id).map(|i| i.flag);
        let t = snap
            .items
            .values()
            .filter(|i| i.owner_id == 90_000_001 && i.location_id == raitaru_id && i.type_id == TRITANIUM_TYPE_ID)
            .map(|i| i.quantity)
            .sum::<i32>();
        (f, t)
    });
    assert_eq!(bp_flag_during, Some(InventoryFlag::Locked));
    assert_eq!(trit_before_raitaru - trit_after_install, expected_trit);

    assert!(eiv > 0.0);
    assert!(sci > 0.0 && sci <= 0.50);
    assert!((struct_mod - 0.97).abs() < 1e-6);
    let total_eiv = eiv * 2.0;
    let expected_base = (total_eiv * sci * 0.97 * 100.0).round() / 100.0;
    let expected_fac_tax = (total_eiv * 0.05 * 100.0).round() / 100.0;
    let expected_scc = (total_eiv * 0.04 * 100.0).round() / 100.0;
    let expected_total = ((expected_base + expected_fac_tax + expected_scc) * 100.0).round() / 100.0;
    assert!((base_job_cost - expected_base).abs() < 0.02);
    assert!((fac_tax_isk - expected_fac_tax).abs() < 0.02);
    assert!((scc_isk - expected_scc).abs() < 0.02);
    assert!((total_cost_isk - expected_total).abs() < 0.02);

    let s1_bal_after_job = ctx.db.get_character(90_000_001).unwrap().balance;
    let debited_isk = (s1_bal_before_job.0 - s1_bal_after_job.0) as f64 / 100.0;
    assert!((debited_isk - total_cost_isk).abs() < 0.02);

    // Verify job cost components are journaled in wallet_journal
    let (has_base_j, has_tax_j, has_scc_j) = ctx.db.with_snapshot(|snap| {
        (
            snap.wallet_journal.iter().any(|e| e.character_id == 90_000_001 && e.entry_type == "IndustryJobInstallationFee" && e.amount == IskCents::from_f64_isk(base_job_cost)),
            snap.wallet_journal.iter().any(|e| e.character_id == 90_000_001 && e.entry_type == "IndustryFacilityTax" && e.amount == IskCents::from_f64_isk(fac_tax_isk)),
            snap.wallet_journal.iter().any(|e| e.character_id == 90_000_001 && e.entry_type == "IndustrySccSurcharge" && e.amount == IskCents::from_f64_isk(scc_isk)),
        )
    });
    assert!(has_base_j && has_tax_j && has_scc_j, "Job base cost, facility tax, and SCC surcharge must be journaled");

    let slot_err = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(0)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(JITA_STATION_ID)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(1)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(slot_err.code, "MaxFactorySlotUsageReached");

    let counts_rep = rpc(&ctx, &mut s1, "industryManager", "GetJobCounts", &[PyRep::Integer(90_000_001)])
        .await
        .expect("GetJobCounts");
    assert_eq!(counts_rep.dict_get("manufacturingUsed").and_then(|v| v.as_i64()), Some(1));

    let job_detail = rpc(&ctx, &mut s1, "industryManager", "GetJob", &[PyRep::Integer(mfg_job_id)])
        .await
        .expect("GetJob");
    assert_eq!(job_detail.dict_get("jobID").and_then(|v| v.as_i64()), Some(mfg_job_id));

    ctx.advance_secs(job_dur + 5);

    let complete_res = rpc(&ctx, &mut s1, "industryManager", "CompleteJob", &[PyRep::Integer(mfg_job_id)])
        .await
        .expect("CompleteJob");
    assert_eq!(complete_res.dict_get("productTypeID").and_then(|v| v.as_i64()), Some(587));
    let delivered_id = complete_res.dict_get("deliveredItemID").and_then(|v| v.as_i64()).unwrap();
    let delivered_item = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&delivered_id)
            .map(|i| (i.owner_id, i.location_id, i.flag, i.quantity))
    });
    assert_eq!(delivered_item, Some((90_000_001, raitaru_id, InventoryFlag::Hangar, 2)));

    // Move BPO and materials to JITA_STATION_ID before testing NPC station installation
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(bp) = snap.items.get_mut(&rifter_bpo_id) {
            bp.location_id = JITA_STATION_ID;
            bp.flag = InventoryFlag::Hangar;
        }
        for item in snap.items.values_mut() {
            if item.owner_id == 90_000_001
                && item.location_id == raitaru_id
                && item.flag == InventoryFlag::Hangar
                && matches!(item.type_id, 34..=40)
            {
                item.location_id = JITA_STATION_ID;
            }
        }
    });

    // Also install a job at NPC station JITA_STATION_ID to verify fixed NPC facility tax (10%) is charged on install
    let npc_install = rpc(
        &ctx,
        &mut s1,
        "industryManager",
        "InstallJob",
        &[PyRep::keyval([
            ("blueprintID", PyRep::Integer(rifter_bpo_id)),
            ("blueprintTypeID", PyRep::Integer(RIFTER_BP_TYPE_ID as i64)),
            ("facilityID", PyRep::Integer(JITA_STATION_ID)),
            ("activityID", PyRep::Integer(1)),
            ("runs", PyRep::Integer(1)),
        ])],
    )
    .await
    .expect("InstallJob at NPC station");
    let npc_eiv = npc_install.dict_get("estimatedItemValue").and_then(|v| v.as_f64()).unwrap();
    let npc_tax = npc_install.dict_get("facilityTaxISK").and_then(|v| v.as_f64()).unwrap();
    assert!((npc_tax - (npc_eiv * 0.0025 * 100.0).round() / 100.0).abs() < 0.02);
}

#[tokio::test]
async fn test_pi_colony_command_center_pins_and_links() {
    // parity: feat:pi.planet-info, feat:pi.command-center, feat:pi.colony-limit, feat:pi.place-pins, feat:pi.links
    eve_testkit::attest(&["feat:pi.planet-info", "feat:pi.command-center", "feat:pi.colony-limit", "feat:pi.place-pins", "feat:pi.links"]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut s1 = setup_pilot(&ctx, 502, "demo", "demo-secret", 90_000_001).await;

    let pinfo = rpc(&ctx, &mut s1, "planetMgr", "GetPlanetInfo", &[PyRep::Integer(JITA_PLANET_ID)],)
    .await
    .expect("GetPlanetInfo");
    let PyRep::KeyVal(pkv) = pinfo else { panic!("Expected KeyVal"); };
    assert_eq!(pkv.get("planetID"), Some(&PyRep::Integer(JITA_PLANET_ID)));
    assert_eq!(pkv.get("hasColony"), Some(&PyRep::Bool(false)));
    assert!(pkv.get("planetTypeID").and_then(|v| v.as_i64()).unwrap() > 0);
    assert!(pkv.get("radius").and_then(|v| v.as_f64()).unwrap() > 0.0);

    let pri_no_skill = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetPlanetResourceInfo",
        &[PyRep::Integer(JITA_PLANET_ID)],
    )
    .await
    .unwrap_err();
    assert_eq!(pri_no_skill.code, "PISkillRequiredToSurveyPlanetResources");

    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().insert(
            13279,
            TrainedSkillRecord { type_id: 13279, level: 3, skill_points: 45_255.0 },
        );
    });

    let res_info = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetPlanetResourceInfo",
        &[PyRep::Integer(JITA_PLANET_ID)],
    )
    .await
    .expect("GetPlanetResourceInfo");
    let PyRep::Dict(res_entries) = res_info else { panic!("Expected Dict"); };
    assert!(!res_entries.is_empty());
    let initial_res_qualities: HashMap<i64, f64> = res_entries
        .iter()
        .filter_map(|(k, v)| Some((k.as_i64()?, v.as_f64()?)))
        .collect();
    for &q in initial_res_qualities.values() {
        assert!(
            q > 0.0 && q <= MAX_DISPLAY_QUALITY && (q / MAX_DISPLAY_QUALITY) <= 1.0,
            "V24 GetPlanetResourceInfo quality {q} out of (0, MAX_DISPLAY_QUALITY]"
        );
    }
    let first_res_type_id = res_entries[0].0.as_i64().unwrap();

    ctx.db.with_mut_snapshot(|snap| { snap.skills.entry(90_000_001).or_default().remove(&13279); });
    let scan_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetResourceData",
        &[PyRep::keyval([
            ("planetID", PyRep::Integer(JITA_PLANET_ID)),
            ("resourceTypeID", PyRep::Integer(first_res_type_id)),
        ])],
    )
    .await
    .unwrap_err();
    assert_eq!(scan_err.code, "PISkillRequiredToSurveyPlanetResources");

    ctx.db.with_mut_snapshot(|snap| {
        let sk = snap.skills.entry(90_000_001).or_default();
        sk.insert(13279, TrainedSkillRecord { type_id: 13279, level: 3, skill_points: 45_255.0 });
        sk.insert(2406, TrainedSkillRecord { type_id: 2406, level: 4, skill_points: 135_765.0 });
        sk.insert(2403, TrainedSkillRecord { type_id: 2403, level: 2, skill_points: 7_072.0 });
    });

    let res_data = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetResourceData",
        &[PyRep::keyval([
            ("planetID", PyRep::Integer(JITA_PLANET_ID)),
            ("resourceTypeID", PyRep::Integer(first_res_type_id)),
            ("advancedPlanetology", PyRep::Integer(2)), ("planetology", PyRep::Integer(4)), ("remoteSensing", PyRep::Integer(3)),
            ("proximity", PyRep::Integer(5)), ("newBand", PyRep::Integer(25)),
        ])],
    )
    .await
    .expect("GetResourceData");
    let PyRep::KeyVal(rd_kv) = res_data else { panic!("Expected KeyVal"); };
    assert_eq!(rd_kv.get("numBands"), Some(&PyRep::Integer(18)));
    assert_eq!((rd_kv.len(), rd_kv.get("proximity")), (3, Some(&PyRep::Integer(3))), "server computes proximity=3 (System) and clamps newBand");
    let Some(PyRep::Bytes(sh_b)) = rd_kv.get("data") else { panic!("Expected SH bytes"); };
    assert_eq!(sh_b.len(), 18 * 18 * 4);
    let sh_vals: Vec<f32> = sh_b
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    assert!(sh_vals.iter().all(|v| v.is_finite()));
    assert!(sh_vals[0] > 0.0 && sh_vals[1..9].iter().any(|v| v.abs() > 1e-5));

    let docked_cc_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(1)]),
                PyRep::Integer(2534),
                PyRep::Real(0.35),
                PyRep::Real(-1.10),
            ])]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(docked_cc_err.code, "CannotBuildCommandPinWithoutShip");

    let s1_ship_id = s1.ship_id.expect("s1 active ship");
    s1.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.station_id = None; }
    });
    let missing_cc_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(1)]),
                PyRep::Integer(2534),
                PyRep::Real(0.35),
                PyRep::Real(-1.10),
            ])]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(missing_cc_err.code, "CannotBuildCommandPin");

    let mismatch_cc_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(1)]),
                PyRep::Integer(2254),
                PyRep::Real(0.35),
                PyRep::Real(-1.10),
            ])]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(mismatch_cc_err.code, "CannotCreatePinWrongPlanetType");

    let cc_item_id = ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(
            id,
            InventoryItemRecord {
                item_id: id,
                type_id: 2534,
                owner_id: 90_000_001,
                location_id: s1_ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 2,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        id
    });

    let create_col = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(1)]),
                PyRep::Integer(2534),
                PyRep::Real(0.35),
                PyRep::Real(-1.10),
            ])]),
        ],
    )
    .await
    .expect("UserUpdateNetwork place Command Center");
    let PyRep::KeyVal(col_kv) = create_col else { panic!("Expected KeyVal"); };
    assert_eq!(col_kv.get("currentLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(col_kv.get("commandCenterLevel"), Some(&PyRep::Integer(0)));
    assert_eq!(col_kv.get("cpuCapacity"), Some(&PyRep::Integer(1675)));
    assert_eq!(col_kv.get("powerCapacity"), Some(&PyRep::Integer(6000)));
    assert_eq!(col_kv.get("pinsCount"), Some(&PyRep::Integer(1)));
    assert_eq!(ctx.db.get_item(cc_item_id).unwrap().quantity, 1);
    let Some(PyRep::List(cc_pins)) = col_kv.get("pins") else { panic!("Expected pins list"); };
    let PyRep::KeyVal(cc_pin_kv) = &cc_pins[0] else { panic!("Expected KeyVal"); };
    let cc_pin_id = cc_pin_kv.get("pinID").and_then(|v| v.as_i64()).unwrap();
    assert!(cc_pin_id > 1);

    let second_planet_id = 40_009_098;
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills
            .entry(90_000_001)
            .or_default()
            .remove(&INTERPLANETARY_CONSOLIDATION_SKILL);
    });
    let col_limit_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(second_planet_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Tuple(vec![PyRep::Integer(0), PyRep::Integer(1)]),
                PyRep::Integer(2534),
                PyRep::Real(0.10),
                PyRep::Real(0.20),
            ])]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(col_limit_err.code, "CannotPlaceCommandCenterNotEnoughSkill");

    s1.station_id = Some(JITA_STATION_ID);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) { ch.station_id = Some(JITA_STATION_ID); }
        snap.skills
            .entry(90_000_001)
            .or_default()
            .insert(
                COMMAND_CENTER_UPGRADES_SKILL,
                TrainedSkillRecord {
                    type_id: COMMAND_CENTER_UPGRADES_SKILL,
                    level: 3,
                    skill_points: 256_000.0,
                },
            );
    });

    let up_skill_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(9),
                PyRep::Integer(cc_pin_id),
                PyRep::Integer(4),
            ])]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(up_skill_err.code, "CantUpgradeCommandCenterSkillRequired");

    let s1_bal_before_up1 = ctx.db.get_character(90_000_001).unwrap().balance;
    let up1_res = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(9),
                PyRep::Integer(cc_pin_id),
                PyRep::Integer(1),
            ])]),
        ],
    )
    .await
    .expect("Upgrade CC level 1");
    let PyRep::KeyVal(up1_kv) = up1_res else { panic!("Expected KeyVal"); };
    assert_eq!(up1_kv.get("currentLevel"), Some(&PyRep::Integer(1)));
    assert_eq!(up1_kv.get("cpuCapacity"), Some(&PyRep::Integer(7057)));
    assert_eq!(up1_kv.get("powerCapacity"), Some(&PyRep::Integer(9000)));
    let s1_bal_after_up1 = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(s1_bal_before_up1.0 - s1_bal_after_up1.0, 58_000_000);

    let up_res = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(9),
                PyRep::Integer(cc_pin_id),
                PyRep::Integer(3),
            ])]),
        ],
    )
    .await
    .expect("Upgrade CC level 3");
    let PyRep::KeyVal(up_kv) = up_res else { panic!("Expected KeyVal"); };
    assert_eq!(up_kv.get("currentLevel"), Some(&PyRep::Integer(3)));
    assert_eq!(up_kv.get("cpuCapacity"), Some(&PyRep::Integer(17215)));
    assert_eq!(up_kv.get("powerCapacity"), Some(&PyRep::Integer(15000)));
    let s1_bal_after_up = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(s1_bal_after_up1.0 - s1_bal_after_up.0, 213_000_000);
    assert_eq!(s1_bal_before_up1.0 - s1_bal_after_up.0, 271_000_000);

    let cc_lvl = rpc(&ctx, &mut s1, "planetMgr", "GetCommandCenterLevel", &[PyRep::Integer(JITA_PLANET_ID)])
        .await
        .expect("GetCommandCenterLevel");
    assert_eq!(cc_lvl, PyRep::Integer(3));

    // Place all 6 required pin categories: Extractor Control Unit (2848), Basic factory (2469),
    // Advanced factory (2480), High-Tech factory (2482), Storage facility (2541), and Launchpad (2544),
    // plus links (including level-0 link and level-2 upgraded link) within CPU/PG budget with ISK cost
    let bal_before_pins_links = ctx.db.get_character(90_000_001).unwrap().balance;
    let net_res = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(2)]), PyRep::Integer(2848), PyRep::Real(0.36), PyRep::Real(-1.10)]),
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(3)]), PyRep::Integer(2469), PyRep::Real(0.37), PyRep::Real(-1.09)]),
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(4)]), PyRep::Integer(2480), PyRep::Real(0.38), PyRep::Real(-1.08)]),
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(5)]), PyRep::Integer(2482), PyRep::Real(0.39), PyRep::Real(-1.07)]),
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(6)]), PyRep::Integer(2541), PyRep::Real(0.40), PyRep::Real(-1.06)]),
                PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(7)]), PyRep::Integer(2544), PyRep::Real(0.41), PyRep::Real(-1.05)]),
                PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(cc_pin_id), PyRep::Integer(2), PyRep::Integer(0)]),
                PyRep::Tuple(vec![PyRep::Integer(3), PyRep::Integer(2), PyRep::Integer(3), PyRep::Integer(0)]),
                PyRep::Tuple(vec![PyRep::Integer(5), PyRep::Integer(cc_pin_id), PyRep::Integer(2), PyRep::Integer(2)]),
            ]),
        ],
    )
    .await
    .expect("UserUpdateNetwork place pins and links");

    let PyRep::KeyVal(net_kv) = net_res else { panic!("Expected KeyVal"); };
    assert_eq!(net_kv.get("pinsCount"), Some(&PyRep::Integer(7)));
    assert_eq!(net_kv.get("linksCount"), Some(&PyRep::Integer(2)));
    let bal_after_pins_links = ctx.db.get_character(90_000_001).unwrap().balance;
    let isk_spent_reported = net_kv.get("totalCostISK").and_then(|v| v.as_f64()).unwrap();
    assert!(isk_spent_reported > 100_000.0);
    assert_eq!(
        bal_before_pins_links.0 - bal_after_pins_links.0,
        IskCents::from_f64_isk(isk_spent_reported).0
    );
    let Some(PyRep::List(net_pins)) = net_kv.get("pins") else { panic!("Expected pins list"); };
    let mut sum_pin_cpu = 0.0;
    let mut sum_pin_pg = 0.0;
    for p in net_pins {
        let PyRep::KeyVal(pkv) = p else { panic!() };
        sum_pin_cpu += pkv.get("cpuUsage").and_then(|v| v.as_f64()).unwrap();
        sum_pin_pg += pkv.get("powergridUsage").and_then(|v| v.as_f64()).unwrap();
    }
    for req_type in [2848i64, 2469, 2480, 2482, 2541, 2544] {
        assert!(
            net_pins.iter().any(|p| matches!(p, PyRep::KeyVal(kv) if kv.get("typeID") == Some(&PyRep::Integer(req_type)))),
            "Placed colony network must include pin type {req_type}"
        );
    }
    let proc_pin_id = net_pins
        .iter()
        .find_map(|p| match p {
            PyRep::KeyVal(kv) if kv.get("typeID").and_then(|v| v.as_i64()) == Some(2469) => {
                kv.get("pinID").and_then(|v| v.as_i64())
            }
            _ => None,
        })
        .unwrap();
    assert!(proc_pin_id > cc_pin_id);

    let Some(PyRep::List(net_links)) = net_kv.get("links") else { panic!("Expected links list"); };
    assert_eq!(net_links.len(), 2);
    let mut total_link_cpu = 0.0;
    let mut total_link_pg = 0.0;
    for link_rep in net_links {
        let PyRep::KeyVal(lkv) = link_rep else { panic!("Expected KeyVal"); };
        let lvl = lkv.get("level").and_then(|v| v.as_i64()).unwrap() as u8;
        let len_km = lkv.get("lengthKm").and_then(|v| v.as_f64()).unwrap();
        assert!(len_km > 0.0, "Planetary link must have positive geodesic lengthKm");
        let l_cpu = lkv.get("cpuUsage").and_then(|v| v.as_f64()).unwrap();
        let l_pg = lkv.get("powergridUsage").and_then(|v| v.as_f64()).unwrap();
        let l_bw = lkv.get("bandwidth").and_then(|v| v.as_f64()).unwrap();
        let (expected_pg, expected_cpu) = eve_server::formulas::compute_pi_link_cost(len_km, lvl);
        assert!((l_cpu - expected_cpu).abs() < 1e-6);
        assert!((l_pg - expected_pg).abs() < 1e-6);
        assert!((l_bw - 1_250.0 * 2.0_f64.powi(lvl as i32)).abs() < 1e-6);
        total_link_cpu += l_cpu;
        total_link_pg += l_pg;
    }
    let cpu_used = net_kv.get("cpuUsed").and_then(|v| v.as_f64()).unwrap();
    let power_used = net_kv.get("powerUsed").and_then(|v| v.as_f64()).unwrap();
    assert!((cpu_used - (sum_pin_cpu + total_link_cpu)).abs() < 1e-5);
    assert!((power_used - (sum_pin_pg + total_link_pg)).abs() < 1e-5);

    let budget_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(
                (10..=14)
                    .map(|idx| PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Tuple(vec![PyRep::Integer(1), PyRep::Integer(idx)]), PyRep::Integer(2848), PyRep::Real(0.40 + (idx as f64) * 0.005), PyRep::Real(-1.05)]))
                    .collect(),
            ),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(budget_err.code, "CannotAddToColonyPowerUsageExceeded");

    let full_net = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetFullNetworkForOwner",
        &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(90_000_001)],
    )
    .await
    .expect("GetFullNetworkForOwner");
    let PyRep::KeyVal(fn_kv) = full_net else { panic!("Expected KeyVal"); };
    assert!(matches!(fn_kv.get("pins"), Some(PyRep::List(l)) if l.len() == 7));
    assert!(matches!(fn_kv.get("links"), Some(PyRep::List(l)) if l.len() == 2));

    let extractors = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetExtractorsForPlanet",
        &[PyRep::Integer(JITA_PLANET_ID)],
    )
    .await
    .expect("GetExtractorsForPlanet");
    assert!(matches!(extractors, PyRep::List(l) if l.len() == 1));

    ctx.db.with_mut_snapshot(|snap| { snap.skills.entry(90_000_001).or_default().remove(&33467); });
    let flush_res = rpc(&ctx, &mut s1, "planetMgr", "Flush", &[PyRep::Integer(JITA_PLANET_ID)],)
    .await
    .expect("planetMgr.Flush");
    let PyRep::KeyVal(fl_kv) = flush_res else { panic!("Expected KeyVal"); };
    let extracted_type_id = fl_kv.get("producedTypeID").and_then(|v| v.as_i64()).unwrap();
    let _produced_qty = fl_kv.get("producedQuantity").and_then(|v| v.as_i64()).unwrap() as f64;
    let flush_tax_isk = fl_kv.get("pocoExportTaxISK").and_then(|v| v.as_f64()).unwrap();
    assert!(flush_tax_isk.abs() < 1e-4, "Surface-only P0 extraction into colony pin must not charge orbital POCO export tax");

    let res_after = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetPlanetResourceInfo",
        &[PyRep::Integer(JITA_PLANET_ID)],
    )
    .await
    .expect("GetPlanetResourceInfo after Flush");
    let PyRep::Dict(ra_entries) = res_after else { panic!("Expected Dict"); };
    let depleted_qual = ra_entries
        .iter()
        .find_map(|(k, v)| (k.as_i64() == Some(extracted_type_id)).then(|| v.as_f64()).flatten())
        .unwrap();
    let initial_qual = initial_res_qualities[&extracted_type_id];
    assert!(
        depleted_qual > 0.0 && depleted_qual < initial_qual,
        "Harvested resource quality must strictly deplete: before={initial_qual}, after={depleted_qual}"
    );
    assert!(
        (depleted_qual / MAX_DISPLAY_QUALITY) < (initial_qual / MAX_DISPLAY_QUALITY),
        "Normalized V24 quality must strictly deplete under MAX_DISPLAY_QUALITY scaling"
    );

    let bad_schem_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(8),
                PyRep::Integer(proc_pin_id),
                PyRep::Integer(999_999),
            ])]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(bad_schem_err.code, "InvalidSchematic");

    rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserUpdateNetwork",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(8),
                PyRep::Integer(proc_pin_id),
                PyRep::Integer(121),
            ])]),
        ],
    )
    .await
    .expect("Set valid schematic 121 (Water)");
    let pin3_info = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "GetPin",
        &[PyRep::Integer(JITA_PLANET_ID), PyRep::Integer(proc_pin_id)],
    )
    .await
    .expect("GetPin");
    let PyRep::KeyVal(p3_kv) = pin3_info else { panic!("Expected KeyVal"); };
    assert_eq!(p3_kv.get("schematicID"), Some(&PyRep::Integer(121)));
    assert_eq!(p3_kv.get("cycleTimeSeconds"), Some(&PyRep::Integer(1800)));

    let cap_err = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserTransferCommodities",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::List(vec![PyRep::Integer(2288), PyRep::Integer(99_999)]),
            PyRep::Dict(vec![(PyRep::Integer(3645), PyRep::Integer(50_000))]),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(cap_err.code, "PinDoesNotExist");

    ctx.db.with_mut_snapshot(|snap| {
        let mut net = eve_server_economy::services::industry_pi::load_pi_network(snap, 90_000_001, JITA_PLANET_ID, 5);
        if let Some(pin) = net.pins.first_mut() {
            pin.contents.insert(3645, 500);
        }
        eve_server_economy::services::industry_pi::save_pi_network(snap, 90_000_001, JITA_PLANET_ID, &net);
        snap.skills.entry(90_000_001).or_default().insert(
            33467,
            TrainedSkillRecord { type_id: 33467, level: 4, skill_points: 135_765.0, },
        );
    });
    s1.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    let bal_before_launch = ctx.db.get_character(90_000_001).unwrap().balance;
    let launch_res = rpc(
        &ctx,
        &mut s1,
        "planetMgr",
        "UserLaunchCommodities",
        &[
            PyRep::Integer(JITA_PLANET_ID),
            PyRep::Integer(3645),
            PyRep::Integer(200),
            PyRep::String("CustomsOffice".into()),
        ],
    )
    .await
    .expect("UserLaunchCommodities to CustomsOffice");
    let PyRep::KeyVal(ln_kv) = launch_res else { panic!("Expected KeyVal"); };
    let launch_tax = ln_kv.get("exportTaxISK").and_then(|v| v.as_f64()).unwrap();
    let water_base = ctx
        .sde
        .types
        .get(&3645)
        .map(|t| t.base_price.max(400.0))
        .unwrap_or(400.0);
    assert!((launch_tax - (water_base * 200.0 * 0.11)).abs() < 1e-4);
    let bal_after_launch = ctx.db.get_character(90_000_001).unwrap().balance;
    assert_eq!(bal_before_launch.0 - bal_after_launch.0, IskCents::from_f64_isk(launch_tax).0);
    let has_poco_journal = ctx.db.with_snapshot(|snap| {
        snap.wallet_journal
            .iter()
            .any(|j| j.character_id == 90_000_001 && j.entry_type == "CustomOfficeTax")
    });
    assert!(has_poco_journal);
}


pub(crate) mod industry_lookup_sov {
//! End-to-end integration tests for lookupSvc, sovMgr, ESI market history/prices,
//! and ESI industry facilities/jobs driven by real RPCs and gameplay state.


use eve_db::{
    AllianceRecord, CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents,
    UpwellStructureRecord,
};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_esi::esi::{EsiHttpRequest, EsiRouter, OpenApiSpec};
use eve_server::router::ServerContext;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

const PKCE_VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

fn issue_token_with_scopes(ctx: &ServerContext, character_id: i64, scopes: Vec<&str>) -> String {
    let _: Result<(), ()> = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&character_id) {
            ch.user_id = 1;
        }
        Ok(())
    });
    let now = ctx.now_unix();
    let scope_vec: Vec<String> = scopes.into_iter().map(str::to_string).collect();
    let code = ctx
        .db
        .authorize_pkce(
            "demo",
            "demo-secret",
            character_id,
            "evomu-w31-test",
            "https://localhost/callback",
            scope_vec,
            PKCE_CHALLENGE,
            "S256",
            now,
        )
        .expect("authorize_pkce");
    let bundle = ctx
        .db
        .exchange_pkce_code(&code, "evomu-w31-test", PKCE_VERIFIER, now)
        .expect("exchange_pkce_code");
    bundle.access_token
}

fn get_json(router: &EsiRouter, spec: &OpenApiSpec, path: &str, token: Option<&str>) -> Value {
    let mut headers = HashMap::new();
    if let Some(t) = token {
        headers.insert("authorization".to_string(), format!("Bearer {t}"));
    }
    let req = EsiHttpRequest {
        method: "GET".to_string(),
        raw_target: path.to_string(),
        headers,
        body: Vec::new(),
        peer_ip: "127.0.0.1".to_string(),
    };
    let resp = router.handle_request(&req);
    let raw_path = req.raw_target.split('?').next().unwrap_or(&req.raw_target);
    assert_eq!(
        resp.status_code, 200,
        "GET {path} failed with {}: {}",
        resp.status_code,
        String::from_utf8_lossy(&resp.body)
    );
    let val: Value = serde_json::from_slice(&resp.body).expect("valid JSON");
    spec.validate_response(&req.method, raw_path, resp.status_code, &resp.headers, &resp.body)
        .unwrap_or_else(|e| panic!("OpenAPI validation failed for {path}: {e}"));
    val
}

fn dict_get<'a>(rep: &'a PyRep, key: &str) -> Option<&'a PyRep> {
    match rep {
        PyRep::Dict(entries) => entries.iter().find_map(|(k, v)| match k {
            PyRep::String(s) if s == key => Some(v),
            _ => None,
        }),
        PyRep::KeyVal(entries) => entries.iter().find_map(|(k, v)| (k == key).then_some(v)),
        PyRep::Object { args, .. } => dict_get(args, key),
        _ => None,
    }
}

#[tokio::test]
async fn test_lookup_warable_corps_and_alliances_enforces_structure_eligibility() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.seed_demo_world_fixtures();

    let mut sess = SessionState::new(3101);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    sess.corporation_id = Some(98_000_001);
    sess.alliance_id = Some(99_000_001);
    sess.solar_system_id = Some(30_000_142);

    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            98_000_110,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = 98_000_110;
                __corp.name = "Vanguard Structureless Corp".into();
                __corp.ticker = "VSC".into();
                __corp.ceo_id = 90_000_110;
                __corp.alliance_id = Some(99_000_110);
                __corp },
        );
        snap.alliances.insert(
            99_000_110,
            AllianceRecord {
                alliance_id: 99_000_110,
                name: "Vanguard Structureless Alliance".into(),
                short_name: "VSA".into(),
                executor_corp_id: 98_000_110,
                ..Default::default()
            },
        );
        snap.corporations.insert(
            98_000_111,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = 98_000_111;
                __corp.name = "Vanguard Citadel Corp".into();
                __corp.ticker = "VCC".into();
                __corp.ceo_id = 90_000_111;
                __corp.alliance_id = Some(99_000_111);
                __corp },
        );
        snap.alliances.insert(
            99_000_111,
            AllianceRecord {
                alliance_id: 99_000_111,
                name: "Vanguard Citadel Alliance".into(),
                short_name: "VCA".into(),
                executor_corp_id: 98_000_111,
                member_corp_ids: [98_000_111].into_iter().collect(),
                ..Default::default()
            },
        );
        snap.corporations.insert(
            98_000_112,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = 98_000_112;
                __corp.name = "Vanguard Standalone Corp".into();
                __corp.ticker = "VSC2".into();
                __corp.ceo_id = 90_000_112;
                __corp.alliance_id = None;
                __corp },
        );
        snap.structures.insert(
            1_030_000_111,
            UpwellStructureRecord {
                structure_id: 1_030_000_111,
                type_id: 35832, // Astrahus
                owner_corp_id: 98_000_111,
                solar_system_id: 30_000_142,
                name: "Vanguard Fort".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            1_030_000_112,
            UpwellStructureRecord {
                structure_id: 1_030_000_112,
                type_id: 35832, // Astrahus
                owner_corp_id: 98_000_112,
                solar_system_id: 30_000_142,
                name: "Vanguard Standalone Fort".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
    });

    let kw = HashMap::new();
    let res = ctx
        .dispatch_rpc(
            &mut sess,
            "lookupSvc",
            None,
            "LookupWarableCorporationsOrAlliances",
            &[PyRep::String("Vanguard".into()), PyRep::Bool(false)],
            &kw,
            None,
        )
        .await
        .expect("LookupWarableCorporationsOrAlliances");
    let PyRep::List(items) = res else {
        panic!("expected list from LookupWarableCorporationsOrAlliances");
    };
    assert!(
        !items.iter().any(|w| dict_get(w, "ownerID") == Some(&PyRep::Integer(98_000_110))),
        "Structureless corp must not be warable"
    );
    assert!(
        !items.iter().any(|w| dict_get(w, "ownerID") == Some(&PyRep::Integer(99_000_110))),
        "Alliance with no structure-owning corp must not be warable"
    );
    assert!(
        !items.iter().any(|w| dict_get(w, "ownerID") == Some(&PyRep::Integer(98_000_111))),
        "Alliance-member corp must not be warable directly (declare war on its alliance instead)"
    );
    assert!(
        items.iter().any(|w| {
            dict_get(w, "ownerID") == Some(&PyRep::Integer(98_000_112))
                && dict_get(w, "groupID") == Some(&PyRep::Integer(2))
        }),
        "Standalone structure-owning corp must be warable"
    );
    assert!(
        items.iter().any(|w| {
            dict_get(w, "ownerID") == Some(&PyRep::Integer(99_000_111))
                && dict_get(w, "groupID") == Some(&PyRep::Integer(32))
        }),
        "Alliance with structure-owning corp must be warable"
    );
}

#[tokio::test]
async fn test_sov_structures_info_for_solar_system_filters_to_sov_structures() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.seed_demo_world_fixtures();

    let nullsec_sys = 30_000_201u32;
    let hub_id = 1_040_000_201i64;
    let astrahus_id = 1_040_000_202i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: 32458, // Sovereignty Hub
                owner_corp_id: 98_000_001,
                solar_system_id: nullsec_sys,
                name: "Sov Hub".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            astrahus_id,
            UpwellStructureRecord {
                structure_id: astrahus_id,
                type_id: 35832, // Astrahus (non-sov Upwell structure)
                owner_corp_id: 98_000_001,
                solar_system_id: nullsec_sys,
                name: "Regular Astrahus".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
    });

    let mut sess = SessionState::new(3102);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    sess.corporation_id = Some(98_000_001);
    sess.solar_system_id = Some(nullsec_sys);

    let kw = HashMap::new();
    let res = ctx
        .dispatch_rpc(
            &mut sess,
            "sovMgr",
            None,
            "GetSovStructuresInfoForSolarSystem",
            &[PyRep::Integer(i64::from(nullsec_sys))],
            &kw,
            None,
        )
        .await
        .expect("GetSovStructuresInfoForSolarSystem");

    let PyRep::List(structs) = &res else {
        panic!("expected top-level structures list in GetSovStructuresInfoForSolarSystem");
    };
    assert!(
        structs.iter().any(|s| dict_get(s, "structureID") == Some(&PyRep::Integer(hub_id))),
        "Sovereignty Hub must be included in GetSovStructuresInfoForSolarSystem"
    );
    assert!(
        !structs.iter().any(|s| dict_get(s, "structureID") == Some(&PyRep::Integer(astrahus_id))),
        "Non-sovereignty Upwell Astrahus must be excluded from GetSovStructuresInfoForSolarSystem"
    );
}

#[tokio::test]
async fn test_esi_market_history_and_prices_driven_by_real_market_orders() {
    // parity: esi:GET /markets/prices
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.seed_demo_world_fixtures();
    let router = EsiRouter::new(Arc::clone(&ctx));
    let spec = OpenApiSpec::pinned();

    let seller_id = 90_000_001i64;
    let buyer_id = 90_000_002i64;
    let jita_station = 60_003_760i64;
    let jita_sys = 30_000_142u32;
    let trit_type = 34u32;

    ctx.db.with_mut_snapshot(|snap| {
        snap.market_orders.clear();
        snap.market_history.clear();
        if let Some(ch) = snap.characters.get_mut(&buyer_id) {
            ch.balance = IskCents(50_000_000);
        }
        snap.items.insert(
            7_700_000_001,
            InventoryItemRecord {
                item_id: 7_700_000_001,
                type_id: trit_type,
                owner_id: seller_id,
                location_id: jita_station,
                flag: InventoryFlag::Hangar,
                quantity: 500,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });

    let mut seller_sess = SessionState::new(3103);
    seller_sess.user_id = Some(1);
    seller_sess.character_id = Some(seller_id);
    seller_sess.corporation_id = Some(98_000_001);
    seller_sess.station_id = Some(jita_station);
    seller_sess.solar_system_id = Some(jita_sys);
    seller_sess.region_id = Some(10_000_002);

    let mut buyer_sess = SessionState::new(3104);
    buyer_sess.user_id = Some(1);
    buyer_sess.character_id = Some(buyer_id);
    buyer_sess.corporation_id = Some(98_000_001);
    buyer_sess.station_id = Some(jita_station);
    buyer_sess.solar_system_id = Some(jita_sys);
    buyer_sess.region_id = Some(10_000_002);

    let kw = HashMap::new();
    // Place two sell orders at 10.0 ISK and 20.0 ISK, then buy 100 units at each price via PlaceMultiSellOrder + PlaceBuyOrder
    for price in [10.0_f64, 20.0_f64] {
        ctx.dispatch_rpc(
            &mut seller_sess,
            "marketProxy",
            None,
            "PlaceMultiSellOrder",
            &[
                PyRep::List(vec![PyRep::keyval([
                    ("stationID", PyRep::Integer(jita_station)),
                    ("typeID", PyRep::Integer(i64::from(trit_type))),
                    ("itemID", PyRep::Integer(7_700_000_001)),
                    ("price", PyRep::Real(price)),
                    ("quantity", PyRep::Integer(100)),
                ])]),
                PyRep::Bool(false),
                PyRep::Integer(90),
                PyRep::Real(0.0),
            ],
            &kw,
            None,
        )
        .await
        .expect("sell PlaceMultiSellOrder");

        ctx.dispatch_rpc(
            &mut buyer_sess,
            "marketProxy",
            None,
            "PlaceBuyOrder",
            &[
                PyRep::Integer(jita_station),
                PyRep::Integer(i64::from(trit_type)),
                PyRep::Real(price),
                PyRep::Integer(100),
                PyRep::Integer(-1), // range station
                PyRep::Integer(1), // minVolume
                PyRep::Integer(90),
            ],
            &kw,
            None,
        )
        .await
        .expect("buy PlaceBuyOrder");
    }

    let hist = get_json(
        &router,
        &spec,
        "/v1/markets/10000002/history/?type_id=34",
        None,
    );
    let hist_arr = hist.as_array().expect("history array");
    assert!(!hist_arr.is_empty(), "Market history must be populated by filled orders");
    let today = hist_arr.last().unwrap();
    assert_eq!(today["volume"], serde_json::json!(200));
    assert!((today["lowest"].as_f64().unwrap() - 10.0).abs() < 1e-6);
    assert!((today["highest"].as_f64().unwrap() - 20.0).abs() < 1e-6);
    assert!((today["average"].as_f64().unwrap() - 15.0).abs() < 1e-6);

    let prices = get_json(&router, &spec, "/v1/markets/prices/", None);
    let prices_arr = prices.as_array().expect("prices array");
    let trit_price = prices_arr
        .iter()
        .find(|p| p["type_id"] == serde_json::json!(34))
        .expect("Tritanium in /markets/prices");
    let sde_base = ctx.sde.types[&trit_type].base_price;
    assert!((trit_price["average_price"].as_f64().unwrap() - 15.0).abs() < 1e-6);
    assert!(
        (trit_price["adjusted_price"].as_f64().unwrap() - sde_base).abs() < 1e-6,
        "below-minimum-notional Day-1 volume (200 * 15 = 3000 ISK < 10000 ISK) keeps adjusted_price anchored at SDE base_price {sde_base}, got {}",
        trit_price["adjusted_price"]
    );
}

#[tokio::test]
async fn test_esi_industry_facilities_and_jobs_driven_by_real_industry_rpcs() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    ctx.seed_demo_world_fixtures();
    let router = EsiRouter::new(Arc::clone(&ctx));
    let spec = OpenApiSpec::pinned();

    // 1. GET /industry/facilities must include SDE NPC industry stations with 0.0025 tax even before any jobs exist
    let facilities = get_json(&router, &spec, "/v1/industry/facilities/", None);
    let fac_arr = facilities.as_array().expect("facilities array");
    let jita_fac = fac_arr
        .iter()
        .find(|f| f["facility_id"] == serde_json::json!(60_003_760))
        .expect("Jita 4-4 NPC industry station in /industry/facilities");
    assert_eq!(jita_fac["tax"], serde_json::json!(0.0025));

    // 2. Install and complete a real manufacturing job via industryManager RPCs
    let char_id = 90_000_001i64;
    let corp_id = 98_000_001i64;
    let station_id = 60_003_760i64;
    let bp_item_id = 7_700_000_010i64;
    let bp_type_id = 681u32; // Bantam Blueprint

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
        }
        if let Some(corp) = snap.corporations.get_mut(&corp_id) {
            corp.member_roles.insert(char_id, u64::MAX);
        }
        snap.items.insert(
            bp_item_id,
            InventoryItemRecord {
                item_id: bp_item_id,
                type_id: bp_type_id,
                owner_id: char_id,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        // Seed ample minerals for manufacturing
        for (idx, (mat_tid, qty)) in [
            (34u32, 50_000i32),
            (35, 20_000),
            (36, 10_000),
            (37, 5_000),
            (38, 5_000),
        ]
        .into_iter()
        .enumerate()
        {
            snap.items.insert(
                7_700_000_020 + idx as i64,
                InventoryItemRecord {
                    item_id: 7_700_000_020 + idx as i64,
                    type_id: mat_tid,
                    owner_id: char_id,
                    location_id: station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });

    let mut sess = SessionState::new(3105);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);

    let mut kw = HashMap::new();
    kw.insert("blueprintItemID".to_string(), PyRep::Integer(bp_item_id));
    let install_res = ctx
        .dispatch_rpc(
            &mut sess,
            "industryManager",
            None,
            "InstallJob",
            &[
                PyRep::Integer(i64::from(bp_type_id)),
                PyRep::Integer(1), // Manufacturing
                PyRep::Integer(1), // 1 run
            ],
            &kw,
            None,
        )
        .await
        .expect("InstallJob");
    let job_id = dict_get(&install_res, "jobID")
        .and_then(PyRep::as_i64)
        .expect("jobID");

    let token = issue_token_with_scopes(
        &ctx,
        char_id,
        vec![
            "esi-industry.read_character_jobs.v1",
            "esi-industry.read_corporation_jobs.v1",
        ],
    );
    let char_jobs = get_json(
        &router,
        &spec,
        &format!("/v1/characters/{char_id}/industry/jobs/"),
        Some(&token),
    );
    let cj_arr = char_jobs.as_array().expect("char jobs array");
    let job_obj = cj_arr
        .iter()
        .find(|j| j["job_id"] == serde_json::json!(job_id))
        .expect("installed job in /characters/{id}/industry/jobs");
    assert_eq!(job_obj["blueprint_location_id"], serde_json::json!(station_id));
    assert_eq!(job_obj["output_location_id"], serde_json::json!(station_id));
    assert!(job_obj["cost"].as_f64().unwrap_or(0.0) > 0.0);

    // Advance job start_unix so it is ready to complete, then call CompleteJob
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(j) = snap.industry_jobs.get_mut(&job_id) {
            j.start_unix = j.start_unix.saturating_sub(j.duration_seconds + 10);
        }
    });
    ctx.dispatch_rpc(
        &mut sess,
        "industryManager",
        None,
        "CompleteJob",
        &[PyRep::Integer(job_id)],
        &kw,
        None,
    )
    .await
    .expect("CompleteJob");

    let char_jobs_after = get_json(
        &router,
        &spec,
        &format!("/v1/characters/{char_id}/industry/jobs/?include_completed=true"),
        Some(&token),
    );
    let done_obj = char_jobs_after
        .as_array()
        .unwrap()
        .iter()
        .find(|j| j["job_id"] == serde_json::json!(job_id))
        .expect("completed job");
    assert_eq!(done_obj["status"], serde_json::json!("delivered"));
    assert!(done_obj.get("completed_date").is_some());
    assert_eq!(done_obj["completed_character_id"], serde_json::json!(char_id));

    // Also install & complete a corporate job and verify /corporations/{corp_id}/industry/jobs/
    kw.insert("useCorp".to_string(), PyRep::Bool(true));
    let corp_install = ctx
        .dispatch_rpc(
            &mut sess,
            "industryManager",
            None,
            "InstallJob",
            &[
                PyRep::Integer(i64::from(bp_type_id)),
                PyRep::Integer(1),
                PyRep::Integer(1),
            ],
            &kw,
            None,
        )
        .await
        .expect("InstallJob corp");
    let corp_job_id = dict_get(&corp_install, "jobID")
        .and_then(PyRep::as_i64)
        .expect("corp jobID");
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(j) = snap.industry_jobs.get_mut(&corp_job_id) {
            j.start_unix = j.start_unix.saturating_sub(j.duration_seconds + 10);
        }
    });
    ctx.dispatch_rpc(
        &mut sess,
        "industryManager",
        None,
        "CompleteJob",
        &[PyRep::Integer(corp_job_id)],
        &kw,
        None,
    )
    .await
    .expect("CompleteJob corp");

    let corp_jobs = get_json(
        &router,
        &spec,
        &format!("/v1/corporations/{corp_id}/industry/jobs/?include_completed=true"),
        Some(&token),
    );
    assert!(corp_jobs
        .as_array()
        .unwrap()
        .iter()
        .any(|j| j["job_id"] == serde_json::json!(corp_job_id) && j["status"] == serde_json::json!("delivered")));
}

}
