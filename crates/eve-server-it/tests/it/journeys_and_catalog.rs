//! Integration tests for end-to-end journeys (`E2E-01` through `E2E-18`) and catalog/Quasar RPC
//! dispatch coverage routed through [`eve_testkit::client_harness::ClientHarness`].

#![forbid(unsafe_code)]

use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_server::combat::crimewatch::tick_concord_responses;
use eve_server::quasar_gateway::STATUS_OK;
use eve_server::router::ServerContext;
use eve_server::services::agents_missions::agent_action_info;
use eve_server::services::cosmetics_events::{interdict_convoy, materialize_system_lod2};
use eve_server::services::quasar_social_corp::corp_projects::{
    goal_uuid_to_project_id, record_server_project_activity,
};
use eve_server::services::station_structure::structure_upwell_ops::configure_structure_access_profile;
use eve_testkit::client_harness::{ClientCallOutput, ClientErrorResponse, ContractValidationMode};
use std::collections::HashMap;

async fn wire_rpc_with_mode(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    bound_id: Option<u64>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
    mode: ContractValidationMode,
) -> ClientCallOutput {
    let mut harness = crate::common::borrow_wire_harness(ctx, sess).with_mode(mode);
    harness.transport_mut().preserve_char_notifications = true;
    let out = harness
        .call_exchange(service, bound_id, method, args, kwargs)
        .await;
    // Restore Ratcheted on the scoped harness (subsequent `wire_rpc` calls start in Ratcheted).
    let _ratcheted_harness = harness.with_mode(ContractValidationMode::Ratcheted);
    out
}

async fn wire_rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    bound_id: Option<u64>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, ClientErrorResponse> {
    wire_rpc_with_mode(
        ctx,
        sess,
        service,
        bound_id,
        method,
        args,
        kwargs,
        ContractValidationMode::Ratcheted,
    )
    .await
    .result
}

async fn wire_rpc_expecting_violations(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    bound_id: Option<u64>,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
    expected: &[&str],
) -> Result<PyRep, ClientErrorResponse> {
    assert!(
        !expected.is_empty(),
        "wire_rpc_expecting_violations requires at least one expected violation pattern for {service}.{method}"
    );
    let out = wire_rpc_with_mode(
        ctx,
        sess,
        service,
        bound_id,
        method,
        args,
        kwargs,
        ContractValidationMode::ReportOnly,
    )
    .await;
    assert!(
        !out.violations.is_empty(),
        "{service}.{method} emitted zero contract violations under ReportOnly; switch this call back to `wire_rpc`"
    );
    for v in &out.violations {
        assert!(
            !v.starts_with("wire:marshal:")
                && !v.starts_with("read_rpc_committed:")
                && !v.starts_with("notify:")
                && !v.contains("OnContractAccepted"),
            "unexpected wire/read-commit/notify violation on {service}.{method}: {v:?} (all violations: {:?})",
            out.violations
        );
        assert!(
            expected.iter().any(|pat| v.contains(pat)),
            "unexpected contract violation on {service}.{method}: {v:?} (expected patterns: {expected:?})"
        );
    }
    for pat in expected {
        assert!(
            out.violations.iter().any(|v| v.contains(pat)),
            "expected violation pattern {pat:?} did not occur on {service}.{method}; actual violations: {:?}",
            out.violations
        );
    }
    assert_eq!(
        out.violations.len(),
        expected.len(),
        "exact 1:1 violation count mismatch on {service}.{method}: actual={:?}, expected={expected:?}",
        out.violations
    );
    out.result
}

fn seed_test_expansion_assets(ctx: &ServerContext) {
    use eve_db::{InventoryFlag, InventoryItemRecord, TrainedSkillRecord};
    ctx.db.with_mut_snapshot(|snap| {
        let extra_items = [
            (
                100_000_013,
                47746,
                60_003_760,
                InventoryFlag::Hangar,
                10,
                false,
            ),
            (
                100_000_014,
                40520,
                60_003_760,
                InventoryFlag::Hangar,
                1,
                false,
            ),
            (
                100_000_015,
                35832,
                100_000_001,
                InventoryFlag::Cargo,
                5,
                false,
            ),
            (
                100_000_016,
                56201,
                100_000_001,
                InventoryFlag::Cargo,
                5,
                false,
            ),
            (
                100_000_017,
                35814,
                60_003_760,
                InventoryFlag::Hangar,
                10,
                false,
            ),
            (
                100_000_019,
                47763,
                100_000_001,
                InventoryFlag::Cargo,
                5,
                false,
            ),
            (
                100_000_020,
                20424,
                60_003_760,
                InventoryFlag::Hangar,
                10,
                false,
            ),
            (
                100_000_028,
                20172,
                60_003_760,
                InventoryFlag::Hangar,
                10,
                false,
            ),
            (
                100_000_023,
                23055,
                100_000_024,
                InventoryFlag::FighterBay,
                9,
                false,
            ),
            (
                100_000_024,
                24483,
                60_003_760,
                InventoryFlag::Hangar,
                1,
                true,
            ),
            (
                100_000_025,
                4247,
                100_000_024,
                InventoryFlag::Cargo,
                500,
                false,
            ),
            (
                100_000_026,
                4247,
                100_000_001,
                InventoryFlag::Cargo,
                500,
                false,
            ),
            (
                100_000_018,
                1230,
                60_003_760,
                InventoryFlag::Hangar,
                5_000,
                false,
            ),
            (
                100_000_027,
                34748,
                60_003_760,
                InventoryFlag::Hangar,
                1,
                false,
            ),
            // Spare Rifter (100_000_029) in Jita 4-4 hangar with fitted autocannon for post-CONCORD kill-right engagement
            (100_000_029, 587, 60_003_760, InventoryFlag::Hangar, 1, true),
            (
                100_000_030,
                2889,
                100_000_029,
                InventoryFlag::HiSlot0,
                1,
                true,
            ),
            // Third Rifter (100_000_035) in Jita 4-4 hangar carrying structure/filament supplies for post-PvP ship loss
            (100_000_035, 587, 60_003_760, InventoryFlag::Hangar, 1, true),
            (
                100_000_031,
                35832,
                100_000_035,
                InventoryFlag::Cargo,
                5,
                false,
            ),
            (
                100_000_032,
                56201,
                100_000_035,
                InventoryFlag::Cargo,
                5,
                false,
            ),
            (
                100_000_033,
                4247,
                100_000_035,
                InventoryFlag::Cargo,
                500,
                false,
            ),
            (
                100_000_034,
                47763,
                100_000_035,
                InventoryFlag::Cargo,
                5,
                false,
            ),
            (
                100_000_040,
                21924,
                100_000_001,
                InventoryFlag::HiSlot0,
                120,
                false,
            ),
            (
                100_000_041,
                21924,
                100_000_029,
                InventoryFlag::HiSlot0,
                120,
                false,
            ),
        ];
        for (item_id, type_id, location_id, flag, quantity, singleton) in extra_items {
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id,
                    owner_id: 90_000_001,
                    location_id,
                    flag,
                    quantity,
                    singleton,
                    version: 1,
                    dynamic_attributes: HashMap::new(),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 0.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
        }
        snap.items.insert(
            100_000_042,
            InventoryItemRecord {
                item_id: 100_000_042,
                type_id: 21924,
                owner_id: 90_000_002,
                location_id: 100_000_002,
                flag: InventoryFlag::HiSlot0,
                quantity: 120,
                singleton: false,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        let char_skills = snap.skills.entry(90_000_001).or_default();
        for (skill_id, level, sp) in [
            (3388, 4, 45_255.0),
            (11445, 4, 226_275.0),
            (11448, 4, 226_275.0),
            (11452, 4, 226_275.0),
            (21791, 4, 226_275.0),
            (24242, 4, 45_255.0),
            (33399, 4, 90_510.0),
            (33407, 4, 90_510.0),
            (21611, 2, 12_699.0),
        ] {
            char_skills.insert(
                skill_id,
                TrainedSkillRecord {
                    type_id: skill_id,
                    level,
                    skill_points: sp,
                },
            );
        }
    });
}

async fn login_and_select_aura(ctx: &ServerContext, session: &mut SessionState) {
    seed_test_expansion_assets(ctx);
    wire_rpc(
        ctx,
        session,
        "authentication",
        None,
        "Login",
        &[
            PyRep::String("demo".into()),
            PyRep::String("demo-secret".into()),
        ],
        &HashMap::new(),
    )
    .await
    .unwrap();

    wire_rpc(
        ctx,
        session,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_001)],
        &HashMap::new(),
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
}

#[tokio::test]
async fn test_all_18_e2e_journeys_and_catalog_coverage() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    // Deterministic virtual time (T-7): time only moves via advance_virtual_clock.
    ctx.set_clock(std::sync::Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx.seed_demo_world_fixtures();
    let mut session = SessionState::new(100);
    let empty = HashMap::new();

    // E2E-01: Auth, Character Creation (Minmatar race=2, Brutor bloodline=3, ancestry=13, school=20), Selection, & Station Hangar Sync
    wire_rpc(
        &ctx,
        &mut session,
        "authentication",
        None,
        "Login",
        &[
            PyRep::String("demo".into()),
            PyRep::String("demo-secret".into()),
        ],
        &empty,
    )
    .await
    .unwrap();
    let new_char = wire_rpc(
        &ctx,
        &mut session,
        "charUnboundMgr",
        None,
        "CreateCharacterWithDoll",
        &[
            PyRep::String("Valkyrie Pilot".into()),
            PyRep::Integer(3),  // Sebiestor bloodline (Minmatar race=2)
            PyRep::Integer(1),  // genderID
            PyRep::Integer(19), // Rebels ancestry
            PyRep::Dict(vec![(
                PyRep::String("hair".into()),
                PyRep::String("braids".into()),
            )]),
            PyRep::Dict(vec![(
                PyRep::String("poseID".into()),
                PyRep::Integer(1),
            )]),
            PyRep::Integer(14), // Republic Military School
        ],
        &empty,
    )
    .await
    .unwrap();
    assert!(new_char.as_i64().unwrap() > 200_000_000);
    login_and_select_aura(&ctx, &mut session).await;

    // E2E-02: Skill Queue, Skill Injector Consumption, Free SP Application, & Jump Clone Installation
    let injected_sp = wire_rpc(
        &ctx,
        &mut session,
        "skillMgr2",
        None,
        "InjectSkillpoints",
        &[],
        &empty,
    )
    .await
    .unwrap();
    assert_eq!(injected_sp.as_f64().unwrap(), 400_000.0);
    wire_rpc(
        &ctx,
        &mut session,
        "skillMgr2",
        None,
        "SaveSkillQueue",
        &[PyRep::Integer(3327), PyRep::Integer(5)],
        &empty,
    )
    .await
    .unwrap();
    let sp_after = wire_rpc(
        &ctx,
        &mut session,
        "skillMgr2",
        None,
        "ApplyFreeSkillPoints",
        &[],
        &empty,
    )
    .await
    .unwrap();
    assert!(sp_after.as_f64().unwrap() > 15_000_000.0);
    wire_rpc(
        &ctx,
        &mut session,
        "jumpCloneSvc",
        None,
        "InstallCloneInStation",
        &[],
        &empty,
    )
    .await
    .unwrap();

    // E2E-03: Ship Fitting, Module Overload, Insurance, & Abyssal Mutaplasmid Rolling
    wire_rpc(
        &ctx,
        &mut session,
        "dynamicItemService",
        None,
        "CreateDynamicItem",
        &[PyRep::Integer(47746), PyRep::Integer(100_000_003)],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "invbroker",
        None,
        "Add",
        &[
            PyRep::Integer(100_000_003),
            PyRep::Integer(100_000_001),
            PyRep::Integer(19),
        ],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "insuranceSvc",
        None,
        "InsureShip",
        &[PyRep::Integer(100_000_001), PyRep::Real(1.0)],
        &empty,
    )
    .await
    .unwrap();

    // E2E-04 & E2E-05: Undock, Sub-Warp Flight, Intra-System Warp to Stargate 50001249, Jump to Perimeter (30000144), & Travel to Low-Sec Tama (30002813)
    let undock = wire_rpc(
        &ctx,
        &mut session,
        "stationSvc",
        None,
        "Undock",
        &[],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(ukv) = undock else {
        panic!("Expected KeyVal");
    };
    let mut cur_b_id = ukv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    let jita_handle = ctx.systems.get_or_spawn(30_000_142);
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(90_000_001).or_default().insert(
            28_164,
            eve_db::TrainedSkillRecord {
                type_id: 28_164,
                level: 5,
                skill_points: 256_000.0,
            },
        );
    });
    wire_rpc(
        &ctx,
        &mut session,
        "dogmaIM",
        None,
        "Overload",
        &[PyRep::Integer(100_000_003)],
        &empty,
    )
    .await
    .unwrap();

    // Travel Jita (30000142) -> Perimeter (30000144) -> Niyabainen (30000143) -> Tunttaras (30001379) -> Nourvukaiken (30001376) -> Tama (30002813)
    for (from_sys, gate_id, expected_to_sys) in [
        (30_000_142_u32, 50_001_249_i64, 30_000_144_u32),
        (30_000_144_u32, 50_002_186_i64, 30_000_143_u32),
        (30_000_143_u32, 50_013_923_i64, 30_001_379_u32),
        (30_001_379_u32, 50_001_709_i64, 30_001_376_u32),
        (30_001_376_u32, 50_014_001_i64, 30_002_813_u32),
    ] {
        let sys_h = ctx.systems.get_or_spawn(from_sys);
        let _ = sys_h.step_manual(300.0).await;
        let ship_id = session.ship_id.unwrap();
        let warp_res = wire_rpc(
            &ctx,
            &mut session,
            "beyonce",
            Some(cur_b_id),
            "CmdWarpToStuff",
            &[PyRep::String("item".into()), PyRep::Integer(gate_id)],
            &empty,
        )
        .await;
        match warp_res {
            Ok(_) => {
                for _ in 0..1000 {
                    let _ = sys_h.step_manual(1.0).await.unwrap();
                    if let Ok(Some((_, b))) = sys_h.get_ball_snapshot(ship_id).await {
                        if !matches!(b.mode, eve_destiny::MovementMode::Warp { .. }) {
                            break;
                        }
                    }
                }
            }
            Err(e) if e.code == "WarpDistanceTooShort" => {
                wire_rpc(
                    &ctx,
                    &mut session,
                    "beyonce",
                    Some(cur_b_id),
                    "CmdFollowBall",
                    &[PyRep::Integer(gate_id), PyRep::Real(0.0)],
                    &empty,
                )
                .await
                .expect("CmdFollowBall to nearby stargate");
                for _ in 0..120 {
                    let _ = sys_h.step_manual(1.0).await.unwrap();
                }
            }
            Err(e) => panic!("CmdWarpToStuff to stargate {gate_id}: {e:?}"),
        }
        ctx.advance_secs(30);
        let jump_res = wire_rpc(
            &ctx,
            &mut session,
            "beyonce",
            Some(cur_b_id),
            "CmdStargateJump",
            &[PyRep::Integer(gate_id)],
            &empty,
        )
        .await
        .unwrap();
        let PyRep::KeyVal(jkv) = jump_res else {
            panic!("Expected jump KeyVal");
        };
        assert_eq!(
            jkv.get("solarSystemID"),
            Some(&PyRep::Integer(expected_to_sys as i64))
        );
        cur_b_id = jkv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    }
    let tama_b_id = cur_b_id;
    let tama_handle = ctx.systems.get_or_spawn(30_002_813);

    // E2E-11: S-6 verifies scalar scanMgr.RequestScans rejects invalid probe coordinates (never spawning K162); spawn K162 ball 750_000_001 in Tama (30002813), ConeScan, Warp to Wormhole, & Wormhole Jump into J105934 (31000005)
    let req_scans_err = wire_rpc(
        &ctx,
        &mut session,
        "scanMgr",
        None,
        "RequestScans",
        &[PyRep::Real(0.25)],
        &empty,
    )
    .await;
    assert_eq!(req_scans_err.unwrap_err().code, "InvalidProbeCoordinates");
    let _ = tama_handle
        .spawn_ball(eve_destiny::Ball {
            id: 750_000_001,
            type_id: 26272,
            position: glam::DVec3::new(15_000.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1_000_000_000.0,
            radius: 1500.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Rigid,
        })
        .await;
    ctx.mark_signature_scanned(90_000_001, 30_002_813, 750_000_001);
    wire_rpc(
        &ctx,
        &mut session,
        "scanMgr",
        None,
        "ConeScan",
        &[PyRep::Real(360.0), PyRep::Real(14.4 * 149_597_870_700.0)],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(tama_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(750_000_001)],
        &empty,
    )
    .await
    .unwrap();
    let wh_ship_id = session.ship_id.unwrap();
    for _ in 0..1000 {
        let _ = tama_handle.step_manual(1.0).await.unwrap();
        if let Ok(Some((_, b))) = tama_handle.get_ball_snapshot(wh_ship_id).await {
            if !matches!(b.mode, eve_destiny::MovementMode::Warp { .. }) {
                break;
            }
        }
    }
    ctx.advance_secs(30);
    let jump_wh = wire_rpc(
        &ctx,
        &mut session,
        "wormholeMgr",
        None,
        "WormholeJump",
        &[PyRep::Integer(750_000_001)],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(wh_kv) = jump_wh else {
        panic!("Expected wormhole jump KeyVal");
    };
    let j105559_wh_id = wh_kv.get("exitWormholeBallID").unwrap().as_i64().unwrap();
    assert_eq!(session.solar_system_id, Some(31_000_005));

    // Jump wormhole static exit from J105559 (31_000_005) into K-space Null-Sec VFK-IV (30_002_904)
    ctx.advance_secs(12);
    let jump_vfk = wire_rpc(
        &ctx,
        &mut session,
        "wormholeMgr",
        None,
        "WormholeJump",
        &[PyRep::Integer(j105559_wh_id)],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(vfk_kv) = jump_vfk else {
        panic!("Expected VFK-IV wormhole jump KeyVal");
    };
    let vfk_wh_id = vfk_kv.get("exitWormholeBallID").unwrap().as_i64().unwrap();
    assert_eq!(
        vfk_kv.get("solarSystemID"),
        Some(&PyRep::Integer(30_002_904))
    );

    // E2E-06: Turret Combat against test-spawned NPC Ball 700_000_001, DBS/ESS Bounty Split, & ESS Bank Hack (in K-space Null-Sec VFK-IV 30002904)
    let hed_handle = ctx.systems.get_or_spawn(30_002_904);
    let (_, ship_in_hed) = hed_handle
        .get_ball_snapshot(100_000_001)
        .await
        .unwrap()
        .unwrap();
    let _ = hed_handle
        .spawn_ball_with_combat(
            eve_destiny::Ball {
                id: 700_000_001,
                type_id: 16997,
                position: ship_in_hed.position + glam::DVec3::new(900.0, 0.0, 0.0),
                velocity: glam::DVec3::ZERO,
                max_velocity: 310.0,
                inertia: 2.5,
                mass: 1_000_000.0,
                radius: 35.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState {
                shield_hp: 50.0,
                max_shield_hp: 50.0,
                armor_hp: 50.0,
                max_armor_hp: 50.0,
                structure_hp: 50.0,
                max_structure_hp: 50.0,
                ..eve_destiny::CombatState::default()
            },
        )
        .await;
    let _ = hed_handle
        .spawn_ball(eve_destiny::Ball {
            id: 750_000_002,
            type_id: 32882,
            position: ship_in_hed.position + glam::DVec3::new(500.0, 0.0, 0.0),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 100_000_000.0,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Rigid,
        })
        .await;
    for _ in 0..61 {
        let _ = hed_handle.step_manual(1.0).await.unwrap();
    }
    let _ = hed_handle
        .add_target_lock(
            session.ship_id.unwrap(),
            eve_destiny::TargetLock {
                target_id: 700_000_001,
                lock_time_ms: 0.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: None,
            },
        )
        .await;
    wire_rpc(
        &ctx,
        &mut session,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(100_000_005),
            PyRep::String("projectileFired".into()),
            PyRep::Integer(700_000_001),
            PyRep::Integer(0),
        ],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "essMgr",
        None,
        "AttemptLinkToMainBank",
        &[PyRep::Integer(750_000_002)],
        &empty,
    )
    .await
    .unwrap();
    for _ in 0..5 {
        for _ in 0..61 {
            let _ = hed_handle.step_manual(1.0).await.unwrap();
        }
    }
    wire_rpc(
        &ctx,
        &mut session,
        "essMgr",
        None,
        "AttemptLinkToMainBank",
        &[PyRep::Integer(750_000_002)],
        &empty,
    )
    .await
    .unwrap();

    // Jump wormhole from VFK-IV (30002904) -> Tama (30002813), then stargate route back to Jita (30000142)
    ctx.advance_secs(300);
    let jb_tama = wire_rpc(
        &ctx,
        &mut session,
        "wormholeMgr",
        None,
        "WormholeJump",
        &[PyRep::Integer(vfk_wh_id)],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(jb_tama_kv) = jb_tama else {
        panic!("Expected jb_tama KeyVal");
    };
    let mut ret_b_id = jb_tama_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    for (from_sys, gate_id, expected_to_sys) in [
        (30_002_813_u32, 50_014_002_i64, 30_001_376_u32),
        (30_001_376_u32, 50_000_805_i64, 30_001_379_u32),
        (30_001_379_u32, 50_013_925_i64, 30_000_138_u32),
        (30_000_138_u32, 50_013_927_i64, 30_000_142_u32),
    ] {
        let warp_res = wire_rpc(
            &ctx,
            &mut session,
            "beyonce",
            Some(ret_b_id),
            "CmdWarpToStuff",
            &[PyRep::String("item".into()), PyRep::Integer(gate_id)],
            &empty,
        )
        .await;
        if let Err(e) = warp_res {
            assert_eq!(e.code, "WarpDistanceTooShort");
        }
        let sys_h = ctx.systems.get_or_spawn(from_sys);
        for _ in 0..120 {
            let _ = sys_h.step_manual(1.0).await.unwrap();
            if let Ok(Some((_, b))) = sys_h.get_ball_snapshot(session.ship_id.unwrap()).await {
                if b.mode == eve_destiny::MovementMode::Stop {
                    break;
                }
            }
        }
        ctx.advance_secs(30);
        let jb_res = wire_rpc(
            &ctx,
            &mut session,
            "beyonce",
            Some(ret_b_id),
            "CmdStargateJump",
            &[PyRep::Integer(gate_id)],
            &empty,
        )
        .await
        .unwrap();
        let PyRep::KeyVal(jb_kv) = jb_res else {
            panic!("Expected return jump KeyVal");
        };
        assert_eq!(
            jb_kv.get("solarSystemID"),
            Some(&PyRep::Integer(expected_to_sys as i64))
        );
        ret_b_id = jb_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    }
    let jita_b_id = ret_b_id;

    // Warp to Jita 4-4 station (60_003_760) and dock
    wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(jita_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(60_003_760)],
        &empty,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(30);
    wire_rpc(
        &ctx,
        &mut session,
        "stationSvc",
        None,
        "Dock",
        &[PyRep::Integer(60_003_760)],
        &empty,
    )
    .await
    .unwrap();

    // E2E-07: Regional Market Order Book, Immediate Match, Broker Fee, & Sales Tax
    let order_res = wire_rpc(
        &ctx,
        &mut session,
        "marketProxy",
        None,
        "PlaceBuyOrder",
        &[
            PyRep::Integer(60_003_760),
            PyRep::Integer(34),
            PyRep::Real(10.0),
            PyRep::Integer(100),
            PyRep::Integer(90),
            PyRep::Integer(1),
        ],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(okv) = order_res else {
        panic!("Expected market order KeyVal");
    };
    assert_eq!(okv.get("filledImmediately"), Some(&PyRep::Bool(true)));

    // E2E-08: Ore Compression, Reprocessing, & Blueprint Manufacturing
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            1_000_000_000_001,
            eve_db::UpwellStructureRecord {
                structure_id: 1_000_000_000_001,
                owner_corp_id: 1_000_170,
                type_id: 35835, // Athanor refinery
                name: "Jita Refinery".into(),
                solar_system_id: 30_000_142,
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 50_000.0,
                armor_hp: 50_000.0,
                hull_hp: 50_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            100_000_099,
            eve_db::InventoryItemRecord {
                item_id: 100_000_099,
                type_id: 35899,
                owner_id: 1_000_170,
                location_id: 1_000_000_000_001,
                flag: eve_db::InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(100_000_099, true);
        if let Some(it) = snap.items.get_mut(&100_000_012) {
            it.location_id = 1_000_000_000_001;
        }
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = None;
            ch.structure_id = Some(1_000_000_000_001);
        }
    });
    session.station_id = None;
    session.structure_id = Some(1_000_000_000_001);
    // Pre-existing wire-shape mismatch: CompressItemInStructure returns KeyVal instead of sequence [6].
    wire_rpc_expecting_violations(
        &ctx,
        &mut session,
        "structureCompressionMgr",
        None,
        "CompressItemInStructure",
        &[PyRep::Integer(100_000_012)],
        &empty,
        &["structureCompressionMgr.CompressItemInStructure: path `$` expected unpackable sequence [6], got non-sequence KeyVal("],
    )
    .await
    .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&90_000_001) {
            ch.station_id = Some(60_003_760);
            ch.structure_id = None;
        }
    });
    session.station_id = Some(60_003_760);
    session.structure_id = None;
    wire_rpc(
        &ctx,
        &mut session,
        "reprocessingSvc",
        None,
        "Reprocess",
        &[PyRep::Integer(100_000_018)],
        &empty,
    )
    .await
    .unwrap();
    let job_res = wire_rpc(
        &ctx,
        &mut session,
        "industryManager",
        None,
        "InstallJob",
        &[PyRep::Integer(691), PyRep::Integer(1), PyRep::Integer(1)],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(job_kv) = job_res else {
        panic!("Expected job KeyVal");
    };
    let job_id = job_kv.get("jobID").unwrap().as_i64().unwrap();
    ctx.advance_virtual_clock(6_000);
    wire_rpc(
        &ctx,
        &mut session,
        "industryManager",
        None,
        "CompleteJob",
        &[PyRep::Integer(job_id)],
        &empty,
    )
    .await
    .unwrap();

    run_e2e_09_to_12(&ctx, &mut session).await;
}

async fn run_e2e_09_to_12(ctx: &ServerContext, session: &mut SessionState) {
    let empty = HashMap::new();
    let jita_handle = ctx.systems.get_or_spawn(30_000_142);

    let undock_m = wire_rpc(ctx, session, "stationSvc", None, "Undock", &[], &empty)
        .await
        .unwrap();
    let PyRep::KeyVal(um_kv) = undock_m else {
        panic!("Expected Undock KeyVal");
    };
    let mut cur_b_id = um_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    wire_rpc(ctx, session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty)
        .await
        .unwrap();
    if let (Some(ship_id), Ok(Some((_, convoy_ball)))) = (
        session.ship_id,
        jita_handle.get_ball_snapshot(800_000_001).await,
    ) {
        jita_handle
            .set_ball_position(
                ship_id,
                convoy_ball.position + glam::DVec3::new(1_000.0, 0.0, 0.0),
            )
            .await;
    }

    // E2E-17 (while in space in Jita): Living World 3-Tier LOD Materialization (auto-triggered on Undock), Convoy Combat Destruction, & +15% NPC Price Spike
    let non_gm_mat = materialize_system_lod2(ctx, session, &[PyRep::Integer(30_000_142)]).await;
    assert_eq!(non_gm_mat.unwrap_err().code, "InsufficientRole");
    let non_gm_int = interdict_convoy(ctx, session, &[PyRep::Integer(800_000_001)]).await;
    assert_eq!(non_gm_int.unwrap_err().code, "InsufficientRole");
    if let Some(ship_id) = session.ship_id {
        let _ = jita_handle
            .add_target_lock(
                ship_id,
                eve_destiny::TargetLock {
                    target_id: 800_000_001,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: None,
                },
            )
            .await;
    }
    let mut lw_destroyed = false;
    let mut lw_wreck_id = 0_i64;
    for _ in 0..10 {
        for _ in 0..5 {
            let _ = jita_handle.step_manual(1.0).await.unwrap();
        }
        let lw_res = wire_rpc(
            ctx,
            session,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(100_000_005),
                PyRep::String("projectileFired".into()),
                PyRep::Integer(800_000_001),
                PyRep::Integer(0),
            ],
            &empty,
        )
        .await
        .unwrap();
        let PyRep::KeyVal(lw_kv) = lw_res else {
            panic!("Expected Living World combat destruction KeyVal");
        };
        if lw_kv.get("destroyed") == Some(&PyRep::Bool(true)) {
            lw_destroyed = true;
            lw_wreck_id = lw_kv
                .get("wreckItemID")
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            break;
        }
    }
    assert!(lw_destroyed);
    assert!(lw_wreck_id > 0);
    assert!(
        ctx.living_world
            .get_convoy(800_000_001)
            .is_some_and(|c| c.destroyed)
    );
    let lw_new_ask = ctx.db.with_snapshot(|s| {
        s.market_orders
            .get(&700_000_001)
            .map(|o| o.price.to_wire_f64())
            .unwrap_or(0.0)
    });
    assert!((lw_new_ask - 5.0).abs() < 1e-6);

    // E2E-09: Jump Jita (30000142) -> Perimeter (30000144) for L1 Caldari Navy Security BasicAgent 3012018 (`Ogyura Unao`),
    // run Combat NPC Room Clear, Acceleration Gate (`keeper`), & 16-Mission Storyline Trigger, then return to Jita 4-4.
    wire_rpc(
        ctx,
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(50_001_249)],
        &empty,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(30);
    let jump_perim = wire_rpc(
        ctx,
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdStargateJump",
        &[PyRep::Integer(50_001_249)],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(jp_kv) = jump_perim else {
        panic!("Expected Perimeter jump KeyVal");
    };
    cur_b_id = jp_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    let perim_handle = ctx.systems.get_or_spawn(30_000_144);
    wire_rpc(ctx, session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty)
        .await
        .unwrap();
    let perim_agent_oid = ctx.bind_object(session, "agentMgr", 3_012_018).unwrap();
    let mut storyline_triggered = false;
    for iter in 1..=16i64 {
        if iter == 1 {
            // Warp to station 60_003_754 in Perimeter so pilot can dock to accept offers from 3_012_018
            wire_rpc(
                ctx,
                session,
                "beyonce",
                Some(cur_b_id),
                "CmdWarpToStuff",
                &[PyRep::String("item".into()), PyRep::Integer(60_003_754)],
                &empty,
            )
            .await
            .unwrap();
            for _ in 0..200 {
                let _ = perim_handle.step_manual(1.0).await.unwrap();
            }
            ctx.advance_secs(15);
            wire_rpc(
                ctx,
                session,
                "stationSvc",
                None,
                "Dock",
                &[PyRep::Integer(60_003_754)],
                &empty,
            )
            .await
            .unwrap();
        }
        let req_m = wire_rpc(
            ctx,
            session,
            "agentMgr",
            Some(perim_agent_oid),
            "DoAction",
            &[PyRep::Integer(2)],
            &empty,
        )
        .await
        .unwrap();
        let req_info = agent_action_info(&req_m);
        let mid = req_info
            .dict_get("missionID")
            .expect("Expected DoAction(RequestMission) missionID")
            .as_i64()
            .unwrap();
        let acc_m = wire_rpc(
            ctx,
            session,
            "agentMgr",
            Some(perim_agent_oid),
            "DoAction",
            &[PyRep::Integer(3), PyRep::Integer(mid)],
            &empty,
        )
        .await
        .unwrap();
        let acc_info = agent_action_info(&acc_m);
        assert_eq!(acc_info.dict_get("spawnedNpcBallID"), Some(&PyRep::None));
        let bm_id = acc_info.dict_get("bookmarkID").unwrap().as_i64().unwrap();
        if let Some(ship_id) = session.ship_id {
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(ammo) = snap.items.get_mut(&100_000_040) {
                    ammo.quantity = 120;
                } else {
                    snap.items.insert(
                        100_000_040,
                        eve_db::InventoryItemRecord {
                            item_id: 100_000_040,
                            type_id: 21924,
                            owner_id: 90_000_001,
                            location_id: ship_id,
                            flag: eve_db::InventoryFlag::HiSlot0,
                            quantity: 120,
                            singleton: false,
                            version: 1,
                            ..Default::default()
                        },
                    );
                }
            });
            ctx.invalidate_ship_fitting(ship_id);
        }
        ctx.advance_secs(15);
        let PyRep::KeyVal(undock_kv) =
            wire_rpc(ctx, session, "stationSvc", None, "Undock", &[], &empty)
                .await
                .unwrap()
        else {
            panic!("Expected Undock KeyVal");
        };
        cur_b_id = undock_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
        wire_rpc(
            ctx,
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdWarpToStuff",
            &[PyRep::String("bookmark".into()), PyRep::Integer(bm_id)],
            &empty,
        )
        .await
        .unwrap();
        for _ in 0..200 {
            let _ = perim_handle.step_manual(1.0).await.unwrap();
        }
        wire_rpc(ctx, session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty)
            .await
            .unwrap();
        let npc_ball_id = ctx.db.with_snapshot(|snap| {
            snap.missions
                .get_by_character_template(90_000_001, mid as u32)
                .expect("accepted mission after pocket warp")
                .spawned_npc_ball_ids()[0]
        });
        wire_rpc(
            ctx,
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdFollowBall",
            &[PyRep::Integer(npc_ball_id), PyRep::Real(500.0)],
            &empty,
        )
        .await
        .unwrap();
        for _ in 0..50 {
            let _ = perim_handle.step_manual(1.0).await.unwrap();
        }
        wire_rpc(ctx, session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty)
            .await
            .unwrap();
        if let Some(ship_id) = session.ship_id {
            let _ = perim_handle
                .add_target_lock(
                    ship_id,
                    eve_destiny::TargetLock {
                        target_id: npc_ball_id,
                        lock_time_ms: 0.0,
                        remaining_lock_ms: 0.0,
                        locked: true,
                        max_range_m: None,
                    },
                )
                .await;
        }
        ctx.set_invention_roll_override(Some(0.001));
        let mut destroyed = false;
        for _ in 0..200 {
            for _ in 0..5 {
                let _ = perim_handle.step_manual(1.0).await.unwrap();
            }
            let shot = wire_rpc(
                ctx,
                session,
                "dogmaIM",
                None,
                "Activate",
                &[
                    PyRep::Integer(100_000_005),
                    PyRep::String("projectileFired".into()),
                    PyRep::Integer(npc_ball_id),
                    PyRep::Integer(0),
                ],
                &empty,
            )
            .await
            .unwrap();
            if let PyRep::KeyVal(skv) = shot {
                if skv.get("destroyed") == Some(&PyRep::Bool(true)) {
                    destroyed = true;
                    break;
                }
            }
        }
        ctx.set_invention_roll_override(None);
        assert!(destroyed, "NPC should be destroyed during combat sequence");
        wire_rpc(
            ctx,
            session,
            "keeper",
            None,
            "ActivateAccelerationGate",
            &[PyRep::Integer(mid)],
            &empty,
        )
        .await
        .unwrap();
        if iter == 1 {
            // Regular L1 encounter is not remote-eligible; DoAction(7) from space must fail.
            let remote_err = wire_rpc(
                ctx,
                session,
                "agentMgr",
                Some(perim_agent_oid),
                "DoAction",
                &[PyRep::Integer(7), PyRep::Integer(mid)],
                &empty,
            )
            .await
            .unwrap_err();
            assert_eq!(remote_err.code, "CannotCompleteRemotely");
        }
        // Warp back and dock at station 60_003_754 to complete co-located via DoAction(6).
        wire_rpc(
            ctx,
            session,
            "beyonce",
            Some(cur_b_id),
            "CmdWarpToStuff",
            &[PyRep::String("item".into()), PyRep::Integer(60_003_754)],
            &empty,
        )
        .await
        .unwrap();
        for _ in 0..200 {
            let _ = perim_handle.step_manual(1.0).await.unwrap();
        }
        ctx.advance_secs(15);
        wire_rpc(
            ctx,
            session,
            "stationSvc",
            None,
            "Dock",
            &[PyRep::Integer(60_003_754)],
            &empty,
        )
        .await
        .unwrap();
        let mres = wire_rpc(
            ctx,
            session,
            "agentMgr",
            Some(perim_agent_oid),
            "DoAction",
            &[PyRep::Integer(6), PyRep::Integer(mid)],
            &empty,
        )
        .await
        .unwrap();
        if agent_action_info(&mres).dict_get("storylineTriggered") == Some(&PyRep::Bool(true)) {
            storyline_triggered = true;
        }
    }
    assert!(
        storyline_triggered,
        "16th mission must trigger storyline offer"
    );

    // Undock from Perimeter station before returning to Jita.
    ctx.advance_secs(15);
    let PyRep::KeyVal(post_loop_undock) =
        wire_rpc(ctx, session, "stationSvc", None, "Undock", &[], &empty)
            .await
            .unwrap()
    else {
        panic!("Expected Undock KeyVal after mission loop");
    };
    cur_b_id = post_loop_undock.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;

    // Return Perimeter (30000144, gate 50002185) -> Jita (30000142) and warp back to Jita 4-4 (60003760)
    wire_rpc(
        ctx,
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(50_002_185)],
        &empty,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = perim_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(65);
    let jump_jita = wire_rpc(
        ctx,
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdStargateJump",
        &[PyRep::Integer(50_002_185)],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(jj_kv) = jump_jita else {
        panic!("Expected Jita return jump KeyVal");
    };
    cur_b_id = jj_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    wire_rpc(
        ctx,
        session,
        "beyonce",
        Some(cur_b_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(60_003_760)],
        &empty,
    )
    .await
    .unwrap();
    for _ in 0..200 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    ctx.advance_secs(30);
    wire_rpc(ctx, session, "beyonce", Some(cur_b_id), "CmdStop", &[], &empty)
        .await
        .unwrap();

    // E2E-10: Fleet Creation, EveMail, & Bookmark Creation
    wire_rpc(ctx, session, "fleetObjectHandler", None, "CreateFleet", &[], &empty)
        .await
        .unwrap();
    wire_rpc(
        ctx,
        session,
        "bookmark",
        None,
        "BookmarkLocation",
        &[PyRep::String("Wormhole Entry".into())],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        ctx,
        session,
        "mailMgr",
        None,
        "SendMail",
        &[
            PyRep::Integer(90_000_002),
            PyRep::String("o7".into()),
            PyRep::String("Fly safe!".into()),
        ],
        &empty,
    )
    .await
    .unwrap();

    // E2E-12: CrimeWatch Illegal High-Sec Attack (with rival capsuleer 90_000_002 undocked on grid in Jita 1.0), CONCORD Response, & Kill Right Activation
    let mut sess2 = SessionState::new(200);
    wire_rpc(
        ctx,
        &mut sess2,
        "authentication",
        None,
        "Login",
        &[
            PyRep::String("other".into()),
            PyRep::String("other-secret".into()),
        ],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        ctx,
        &mut sess2,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_002)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(60);
    wire_rpc(ctx, &mut sess2, "stationSvc", None, "Undock", &[], &empty)
        .await
        .unwrap();
    if let (Some(s1_ship), Some(s2_ship)) = (session.ship_id, sess2.ship_id) {
        if let Ok(Some((_, s1_ball))) = jita_handle.get_ball_snapshot(s1_ship).await {
            jita_handle
                .set_ball_position(
                    s2_ship,
                    s1_ball.position + glam::DVec3::new(1_000.0, 0.0, 0.0),
                )
                .await;
        }
        let _ = jita_handle
            .add_target_lock(
                s1_ship,
                eve_destiny::TargetLock {
                    target_id: s2_ship,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: None,
                },
            )
            .await;
    }
    let s2_target_ship = sess2.ship_id.expect("sess2 ship in Jita");

    ctx.advance_secs(35);
    for _ in 0..35 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    let cw_res = wire_rpc(
        ctx,
        session,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(100_000_005),
            PyRep::String("projectileFired".into()),
            PyRep::Integer(s2_target_ship),
            PyRep::Integer(0),
        ],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(_) = cw_res else {
        panic!("Expected CrimeWatch KeyVal");
    };
    ctx.advance_secs(30);
    tick_concord_responses(ctx, ctx.now_unix()).await;
    ctx.sync_session(session);
    assert_ne!(session.ship_id, Some(100_000_001));
    assert!(ctx.db.get_item(100_000_001).is_none());
    let kr_id = ctx
        .db
        .with_snapshot(|snap| {
            snap.kill_rights
                .values()
                .find(|kr| kr.owner_id == 90_000_002 && kr.target_id == 90_000_001)
                .map(|kr| kr.kill_right_id)
        })
        .expect("CONCORD response creates kill right for victim");

    // CONCORD destroyed 100_000_001 and ejected 90_000_001 into an in-space Capsule;
    // dock at Jita 4-4 (60_003_760), board spare Rifter 100_000_029 in hangar, undock via RPC, and verify legal kill right engagement by sess2
    ctx.advance_secs(905);
    wire_rpc(
        ctx,
        session,
        "stationSvc",
        None,
        "Dock",
        &[PyRep::Integer(60_003_760)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
    wire_rpc(
        ctx,
        session,
        "ship",
        None,
        "Board",
        &[PyRep::Integer(100_000_029)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
    let undock_29 = wire_rpc(ctx, session, "stationSvc", None, "Undock", &[], &empty)
        .await
        .unwrap();
    let PyRep::KeyVal(u29_kv) = undock_29 else {
        panic!("Expected Undock KeyVal");
    };
    let b29 = u29_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    wire_rpc(ctx, session, "beyonce", Some(b29), "CmdStop", &[], &empty)
        .await
        .unwrap();
    wire_rpc(
        ctx,
        &mut sess2,
        "killRightMgr",
        None,
        "ActivateKillRight",
        &[PyRep::Integer(kr_id)],
        &empty,
    )
    .await
    .unwrap();
    let b_sess2 = ctx.bind_object(&mut sess2, "beyonce", 30_000_142).unwrap();
    wire_rpc(ctx, &mut sess2, "beyonce", Some(b_sess2), "CmdStop", &[], &empty)
        .await
        .unwrap();
    ctx.sync_session(session);
    ctx.sync_session(&mut sess2);
    if let (Some(s1_ship), Some(s2_ship)) = (session.ship_id, sess2.ship_id) {
        if let Ok(Some((_, s2_ball))) = jita_handle.get_ball_snapshot(s2_ship).await {
            jita_handle
                .set_ball_position(
                    s1_ship,
                    s2_ball.position + glam::DVec3::new(1_000.0, 0.0, 0.0),
                )
                .await;
        }
        ctx.db.with_mut_snapshot(|snap| {
            let kr_active = snap
                .kill_rights
                .get(&kr_id)
                .map(|kr| kr.is_active_suspect)
                .unwrap_or(false);
            assert!(kr_active, "ActivateKillRight must activate suspect state");
            if let Some(ch1) = snap.characters.get_mut(&90_000_001) {
                ch1.security_status = -5.0;
            }
            if let Some(ch) = snap.characters.get_mut(&90_000_002) {
                ch.clone_grade = 2;
            }
            let s1_skills = snap.skills.get(&90_000_001).cloned().unwrap_or_default();
            let skills = snap.skills.entry(90_000_002).or_default();
            skills.extend(s1_skills);
            for (skill_id, level, sp) in [
                (3300_u32, 5_u8, 256_000.0_f64),
                (3311, 5, 256_000.0),
                (3318, 5, 256_000.0),
                (3388, 5, 256_000.0),
                (3413, 5, 256_000.0),
                (3418, 5, 256_000.0),
                (3426, 5, 256_000.0),
                (21611, 5, 256_000.0),
            ] {
                skills.insert(
                    skill_id,
                    eve_db::TrainedSkillRecord {
                        type_id: skill_id,
                        level,
                        skill_points: sp,
                    },
                );
            }
            let hi_ids: Vec<i64> = snap
                .items
                .values()
                .filter(|it| {
                    it.location_id == s2_ship && matches!(it.flag, eve_db::InventoryFlag::HiSlot0)
                })
                .map(|it| it.item_id)
                .collect();
            for wid in hi_ids {
                snap.module_online_states.insert(wid, true);
            }
        });
        ctx.invalidate_ship_fitting(s2_ship);
        let _ = ctx.get_or_rebuild_ship_fitting(90_000_002, s2_ship);
    }
    if let (Some(s1_ship), Some(s2_ship)) = (session.ship_id, sess2.ship_id) {
        let _ = jita_handle
            .add_target_lock(
                s2_ship,
                eve_destiny::TargetLock {
                    target_id: s1_ship,
                    lock_time_ms: 0.0,
                    remaining_lock_ms: 0.0,
                    locked: true,
                    max_range_m: None,
                },
            )
            .await;
    }
    let s1_target_ship = session.ship_id.expect("session ship 100_000_029 in Jita");
    let mut legal_destroyed = false;
    for _ in 0..120 {
        for _ in 0..5 {
            let _ = jita_handle.step_manual(1.0).await.unwrap();
        }
        let legal_res = wire_rpc(
            ctx,
            &mut sess2,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(100_000_006),
                PyRep::String("projectileFired".into()),
                PyRep::Integer(s1_target_ship),
                PyRep::Integer(0),
            ],
            &empty,
        )
        .await
        .unwrap();
        let PyRep::KeyVal(lkv) = legal_res else {
            panic!("Expected legal kill KeyVal");
        };
        if lkv.get("destroyed") == Some(&PyRep::Bool(true)) {
            let (is_crim, is_susp) = {
                let cw = ctx.crimewatch.read().unwrap();
                let now = ctx.now_unix();
                cw.states
                    .get(&90_000_002)
                    .map_or((false, false), |st| (st.is_criminal(now), st.is_suspect(now)))
            };
            assert!(
                !is_crim && !is_susp,
                "Legal kill-right engagement must not flag attacker criminal or suspect"
            );
            legal_destroyed = true;
            break;
        }
    }
    ctx.sync_session(session);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch1) = snap.characters.get_mut(&90_000_001) {
            ch1.security_status = -1.0;
        }
    });
    assert!(
        legal_destroyed,
        "Target ship should be destroyed across volley"
    );
    assert!(
        ctx.db.get_item(100_000_029).is_none()
            && ctx.db.get_item(100_000_030).is_none_or(|it| {
                it.location_id != 100_000_029
                    && ctx
                        .db
                        .get_item(it.location_id)
                        .is_some_and(|w| w.location_id == 30_000_142)
            }),
        "PvP ship destruction must remove destroyed ship and either destroy or wreck-drop fitted modules"
    );
    // After 100_000_029 was destroyed in PvP, session is in an ejected Capsule in space; wait out the 10s ship_loss session-change timer, dock at 60_003_760, board 100_000_035, and undock
    ctx.advance_secs(12);
    wire_rpc(
        ctx,
        session,
        "stationSvc",
        None,
        "Dock",
        &[PyRep::Integer(60_003_760)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(60);
    wire_rpc(
        ctx,
        session,
        "ship",
        None,
        "Board",
        &[PyRep::Integer(100_000_035)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(60);
    wire_rpc(ctx, session, "stationSvc", None, "Undock", &[], &empty)
        .await
        .unwrap();
}

#[tokio::test]
async fn test_e2e_journeys_13_to_18_and_catalog_coverage() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    // Deterministic virtual time (T-7): time only moves via advance_virtual_clock.
    ctx.set_clock(std::sync::Arc::new(eve_db::VirtualServerClock::with_fixed_base(1_800_000_000)));
    ctx.seed_demo_world_fixtures();
    let mut session = SessionState::new(100);
    let empty = HashMap::new();
    login_and_select_aura(&ctx, &mut session).await;

    wire_rpc(
        &ctx,
        &mut session,
        "ship",
        None,
        "Board",
        &[PyRep::Integer(100_000_035)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
    wire_rpc(
        &ctx,
        &mut session,
        "stationSvc",
        None,
        "Undock",
        &[],
        &empty,
    )
    .await
    .unwrap();
    let jita_handle = ctx.systems.get_or_spawn(30_000_142);

    let mut sess2 = SessionState::new(101);
    wire_rpc(
        &ctx,
        &mut sess2,
        "authentication",
        None,
        "Login",
        &[
            PyRep::String("other".into()),
            PyRep::String("other-secret".into()),
        ],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut sess2,
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(90_000_002)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
    wire_rpc(&ctx, &mut sess2, "stationSvc", None, "Undock", &[], &empty)
        .await
        .unwrap();

    // E2E-13: Planetary Interaction Colony Setup, Routing, & POCO Export Tax
    let active_loc = session
        .ship_id
        .or(session.station_id)
        .or(session.structure_id)
        .unwrap_or(100_000_001);
    ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(
            id,
            eve_db::InventoryItemRecord {
                item_id: id,
                type_id: 2534,
                owner_id: 90_000_001,
                location_id: active_loc,
                flag: eve_db::InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    wire_rpc(
        &ctx,
        &mut session,
        "planetMgr",
        None,
        "UserUpdateNetwork",
        &[
            PyRep::Integer(40_009_082),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(1),
                PyRep::Integer(1),
                PyRep::Integer(2534),
                PyRep::Real(0.1),
                PyRep::Real(0.2),
            ])]),
        ],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "planetMgr",
        None,
        "Flush",
        &[PyRep::Integer(40_009_082)],
        &empty,
    )
    .await
    .unwrap();

    // Create player corporation "Apex Syndicate" while docked before anchoring structure so high-sec war declaration can target it
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&90_000_001).unwrap().station_id = Some(60_003_760);
    });
    // rpc-lint: allow APEX ticker string in test corp creation
    let corp1_res = wire_rpc(&ctx, &mut session, "corpmgr", None, "createcorporation", &[PyRep::String("Apex Syndicate".into()), PyRep::String("APEX".into()), PyRep::Real(0.05)], &empty).await.unwrap();
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&90_000_001).unwrap().station_id = None;
    });
    session.station_id = None;
    let PyRep::KeyVal(corp1_kv) = corp1_res else {
        panic!("Expected corp1 KeyVal");
    };
    let apex_corp_id = corp1_kv.get("corporationID").unwrap().as_i64().unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(gov) = snap.corp_governance.get_mut(&apex_corp_id) {
            gov.created_unix = gov.created_unix.saturating_sub(700_000);
        }
    });

    // E2E-14: Upwell Structure Anchoring (consuming Astrahus 35832 + Quantum Core 56201), Fueling, & Damage-Capped Reinforcement
    // Jita (30000142) is a trade hub (`AnchoringDisallowedInTradeHub`); jump to high-sec Perimeter (30000144) 5,000,000 km off the gate.
    let at_station = jita_handle
        .get_ball_snapshot(session.ship_id.unwrap())
        .await
        .unwrap()
        .unwrap()
        .1
        .position;
    let gate_jita_perim = 50_001_249_i64;
    let gate_jita_pos = ctx.sde.jumps[&gate_jita_perim].position;
    assert!(
        jita_handle
            .set_ball_position(session.ship_id.unwrap(), gate_jita_pos)
            .await
    );
    assert!(
        jita_handle
            .set_ball_position(sess2.ship_id.unwrap(), gate_jita_pos)
            .await
    );
    let (b1, b2) = (
        ctx.bind_object(&session, "beyonce", 30_000_142).unwrap(),
        ctx.bind_object(&sess2, "beyonce", 30_000_142).unwrap(),
    );
    ctx.advance_secs(12);
    wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(b1),
        "CmdStargateJump",
        &[PyRep::Integer(gate_jita_perim)],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut sess2,
        "beyonce",
        Some(b2),
        "CmdStargateJump",
        &[PyRep::Integer(gate_jita_perim)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
    let perim_handle = ctx.systems.get_or_spawn(30_000_144);
    let ship1 = session.ship_id.unwrap();
    let spot = perim_handle
        .get_ball_snapshot(ship1)
        .await
        .unwrap()
        .unwrap()
        .1
        .position
        + glam::DVec3::new(0.0, 5.0e9, 0.0);
    assert!(perim_handle.set_ball_position(ship1, spot).await);
    assert!(
        perim_handle
            .set_ball_position(
                sess2.ship_id.unwrap(),
                spot + glam::DVec3::new(1_000.0, 0.0, 0.0)
            )
            .await
    );
    let st_res = wire_rpc(
        &ctx,
        &mut session,
        "structureDeployment",
        None,
        "Anchor",
        &[
            PyRep::Integer(35832),
            PyRep::String("EvoMu Keepstar".into()),
        ],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::KeyVal(st_kv) = st_res else {
        panic!("Expected structure KeyVal");
    };
    let st_id = st_kv.get("structureID").unwrap().as_i64().unwrap();
    assert!(
        perim_handle
            .set_ball_position(ship1, spot + glam::DVec3::new(60_000.0, 0.0, 0.0))
            .await
            && perim_handle
                .set_ball_position(
                    sess2.ship_id.unwrap(),
                    spot + glam::DVec3::new(61_000.0, 0.0, 0.0)
                )
                .await
    );
    wire_rpc(
        &ctx,
        &mut session,
        "invbroker",
        None,
        "Add",
        &[
            PyRep::Integer(100_000_033),
            PyRep::Integer(st_id),
            PyRep::Integer(133),
            PyRep::Integer(50),
        ],
        &empty,
    )
    .await
    .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let hp = |a: u16| {
            ctx.sde
                .types
                .get(&35832)
                .and_then(|t| t.default_attributes.get(&a).copied())
                .unwrap()
        };
        let st = snap.structures.get_mut(&st_id).unwrap();
        st.state = "ShieldVulnerable".into();
        st.quantum_core_installed = true;
        st.reinforced_until_unix = 0;
        st.shield_hp = hp(263);
        st.armor_hp = hp(265);
        st.hull_hp = hp(9);
    });
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&90_000_002).unwrap().station_id = Some(60_003_760);
    });
    wire_rpc(
        &ctx,
        &mut sess2,
        "corpRegistry",
        None,
        "AddCorporation",
        &[
            PyRep::String("Rival Raiders".into()),
            PyRep::String("RVL".into()),
            PyRep::Real(0.05),
        ],
        &empty,
    )
    .await
    .unwrap();
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&90_000_002).unwrap().station_id = None;
    });
    sess2.station_id = None;
    // Verify attacking a high-sec structure without an active war fails even if attacker owns a personal kill right
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            990_000_185,
            eve_db::InventoryItemRecord {
                item_id: 990_000_185,
                type_id: 185,
                owner_id: 90_000_002,
                location_id: 100_000_002,
                flag: eve_db::InventoryFlag::HiSlot0,
                quantity: 100,
                version: 1,
                ..Default::default()
            },
        );
    });
    wire_rpc(
        &ctx,
        &mut sess2,
        "dogmaIM",
        None,
        "AddTarget",
        &[PyRep::Integer(st_id)],
        &empty,
    )
    .await
    .unwrap();
    let _ = perim_handle.step_manual(10.0).await.unwrap();
    // Pre-existing unmapped CustomInfo fallback for IllegalHighSecStructureAttack.
    let no_war_atk = wire_rpc_expecting_violations(
        &ctx,
        &mut sess2,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(100_000_006),
            PyRep::String("projectileFired".into()),
            PyRep::Integer(st_id),
        ],
        &empty,
        &["unmapped_custom_info_fallback: dogmaIM.Activate:IllegalHighSecStructureAttack"],
    )
    .await;
    assert_eq!(
        no_war_atk.unwrap_err().code,
        "IllegalHighSecStructureAttack"
    );

    // Declare corporate war against Apex Syndicate, advance virtual clock past 24h warmup, and attack structure legally
    // (the attacker needs its own War HQ structure and 100M ISK in its master wallet).
    let rival_corp_id = sess2.corporation_id.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let mut hq = snap.structures[&st_id].clone();
        hq.structure_id = st_id + 1_000_000;
        hq.owner_corp_id = rival_corp_id;
        hq.name = "Rival War HQ".into();
        snap.structures.insert(hq.structure_id, hq);
        let c = snap.corporations.get_mut(&rival_corp_id).unwrap();
        c.ensure_wallet_divisions();
        c.wallet_divisions[0].balance = eve_db::IskCents::from_isk(200_000_000);
        c.ensure_wallet_divisions();
    });
    wire_rpc(
        &ctx,
        &mut sess2,
        "warRegistry",
        None,
        "DeclareWarAgainst",
        &[PyRep::Integer(apex_corp_id)],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_virtual_clock(86_401);
    let _ = perim_handle.step_manual(1.0).await.unwrap();
    wire_rpc(
        &ctx,
        &mut sess2,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(100_000_006),
            PyRep::String("projectileFired".into()),
            PyRep::Integer(st_id),
        ],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_virtual_clock(65);

    // Dock both sess2 (contract issuer) and session (courier) at anchored structure `st_id`
    configure_structure_access_profile(&ctx, &session, st_id, Some(false), &[], &[], &[], &[])
        .unwrap();
    let st_dvec =
        ctx.db
            .with_snapshot(|snap| glam::DVec3::from_array(snap.structures[&st_id].position));
    assert!(
        perim_handle
            .set_ball_position(
                sess2.ship_id.unwrap(),
                st_dvec + glam::DVec3::new(100.0, 0.0, 0.0)
            )
            .await
    );
    assert!(
        perim_handle
            .set_ball_position(session.ship_id.unwrap(), st_dvec)
            .await
    );
    wire_rpc(
        &ctx,
        &mut sess2,
        "structureDocking",
        None,
        "Dock",
        &[PyRep::Integer(st_id)],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "structureDocking",
        None,
        "Dock",
        &[PyRep::Integer(st_id)],
        &empty,
    )
    .await
    .unwrap();

    // E2E-15: Courier Contract Creation (st_id -> Jita 4-4 60_003_760 by sess2), Self-Accept Rejection, Acceptance by session, Undock/Dock Delivery, & Destination-Verified Completion
    let courier_item_id = ctx
        .db
        .try_with_mut_snapshot(|snap| {
            snap.next_entity_id += 1;
            let iid = snap.next_entity_id;
            snap.items.insert(
                iid,
                eve_db::InventoryItemRecord {
                    item_id: iid,
                    type_id: 34,
                    owner_id: 90_000_002,
                    location_id: st_id,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: 100,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
            Ok::<_, std::convert::Infallible>(iid)
        })
        .unwrap();
    let c_res = wire_rpc(
        &ctx,
        &mut sess2,
        "contractProxy",
        None,
        "CreateContract",
        &[
            PyRep::Integer(3), // Courier
            PyRep::Integer(0),
            PyRep::Integer(0),
            PyRep::Integer(1440),
            PyRep::Integer(1),
            PyRep::Integer(st_id),
            PyRep::Integer(60_003_760),
            PyRep::Real(0.0),
            PyRep::Real(500_000.0),
            PyRep::Real(2_000_000.0),
            PyRep::String("".into()),
            PyRep::String("".into()),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(courier_item_id),
                PyRep::Integer(100),
            ])]),
        ],
        &empty,
    )
    .await
    .unwrap();
    let PyRep::List(c_ids) = c_res else {
        panic!("Expected contract IDs List");
    };
    let cid = c_ids[0].as_i64().unwrap();
    // Pre-existing unmapped CustomInfo fallback (CannotAcceptOwnContract) and AcceptContract wire-shape mismatch.
    let self_acc = wire_rpc_expecting_violations(
        &ctx,
        &mut sess2,
        "contractProxy",
        None,
        "AcceptContract",
        &[PyRep::Integer(cid)],
        &empty,
        &["unmapped_custom_info_fallback: contractProxy.AcceptContract:CannotAcceptOwnContract"],
    )
    .await;
    assert_eq!(self_acc.unwrap_err().code, "CannotAcceptOwnContract");
    let acc_rep = wire_rpc_expecting_violations(
        &ctx,
        &mut session,
        "contractProxy",
        None,
        "AcceptContract",
        &[PyRep::Integer(cid)],
        &empty,
        &[
            "contractProxy.AcceptContract: path `$` missing required attribute `.dateAccepted` in KeyVal(",
            "contractProxy.AcceptContract: path `$` missing required attribute `.endStationID` in KeyVal(",
            "contractProxy.AcceptContract: path `$` missing required attribute `.numDays` in KeyVal(",
            "contractProxy.AcceptContract: path `$` missing required attribute `.startStationID` in KeyVal(",
            "contractProxy.AcceptContract: path `$` missing required attribute `.type` in KeyVal(",
        ],
    )
    .await
    .unwrap();
    let PyRep::KeyVal(acc_kv) = acc_rep else {
        panic!("Expected accept KeyVal");
    };
    let wrap_id = acc_kv.get("courierPackageID").unwrap().as_i64().unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(w) = snap.items.get_mut(&wrap_id) {
            w.location_id = session.ship_id.unwrap();
            w.flag = eve_db::InventoryFlag::Cargo;
        }
    });
    // Attempting to complete at `st_id` before delivering to `60_003_760` must fail
    // Pre-existing unmapped CustomInfo fallback for CourierNotAtDestinationStation on contractProxy.
    let early_complete = wire_rpc_expecting_violations(
        &ctx,
        &mut session,
        "contractProxy",
        None,
        "CompleteContract",
        &[PyRep::Integer(cid)],
        &empty,
        &["unmapped_custom_info_fallback: contractProxy.CompleteContract:CourierNotAtDestinationStation"],
    )
    .await;
    assert_eq!(
        early_complete.unwrap_err().code,
        "CourierNotAtDestinationStation"
    );

    // Undock from structure `st_id` via RPC, jump Perimeter -> Jita, and dock at destination station `60_003_760` via RPC
    let PyRep::KeyVal(stu_kv) = wire_rpc(
        &ctx,
        &mut session,
        "structureDocking",
        None,
        "Undock",
        &[],
        &empty,
    )
    .await
    .unwrap()
    else {
        panic!("Expected structure undock KeyVal");
    };
    let perim_b_id = stu_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    let gate_perim_jita = ctx
        .sde
        .jumps
        .iter()
        .find_map(|(&gid, j)| {
            (j.from_solar_system_id == 30_000_144 && j.to_solar_system_id == 30_000_142)
                .then_some(gid)
        })
        .unwrap();
    assert!(
        perim_handle
            .set_ball_position(
                session.ship_id.unwrap(),
                ctx.sde.jumps[&gate_perim_jita].position
            )
            .await
    );
    ctx.advance_secs(12);
    let PyRep::KeyVal(jb_kv) = wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(perim_b_id),
        "CmdStargateJump",
        &[PyRep::Integer(gate_perim_jita)],
        &empty,
    )
    .await
    .unwrap()
    else {
        panic!("Expected jump back KeyVal");
    };
    let stu_b_id = jb_kv.get("beyonceBoundID").unwrap().as_i64().unwrap() as u64;
    ctx.advance_secs(12);
    assert!(
        jita_handle
            .set_ball_position(session.ship_id.unwrap(), at_station)
            .await
    );
    let short_warp = wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(stu_b_id),
        "CmdWarpToStuff",
        &[
            PyRep::String("item".into()),
            PyRep::Integer(60_003_760),
        ],
        &empty,
    )
    .await;
    assert_eq!(short_warp.unwrap_err().code, "WarpDistanceTooShort");
    let (_, sb) = jita_handle
        .get_ball_snapshot(session.ship_id.unwrap())
        .await
        .unwrap()
        .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(stu_b_id),
        "CmdGotoDirection",
        &[
            PyRep::Real(-107_303_362_560.0 - sb.position.x),
            PyRep::Real(-18_744_975_360.0 - sb.position.y),
            PyRep::Real(436_489_052_160.0 - sb.position.z),
        ],
        &empty,
    )
    .await
    .unwrap();
    for _ in 0..8 {
        let _ = jita_handle.step_manual(1.0).await.unwrap();
    }
    wire_rpc(
        &ctx,
        &mut session,
        "beyonce",
        Some(stu_b_id),
        "CmdStop",
        &[],
        &empty,
    )
    .await
    .unwrap();
    ctx.advance_secs(12);
    wire_rpc(
        &ctx,
        &mut session,
        "stationSvc",
        None,
        "Dock",
        &[PyRep::Integer(60_003_760)],
        &empty,
    )
    .await
    .unwrap();
    wire_rpc(
        &ctx,
        &mut session,
        "contractProxy",
        None,
        "CompleteContract",
        &[PyRep::Integer(cid)],
        &empty,
    )
    .await
    .unwrap();

    // E2E-18: Corporation Project Escrow & Member Contribution Payout via Quasar (while docked at 60_003_760)
    let corp_id = session.corporation_id.unwrap();
    ctx.db.with_mut_snapshot(|s| {
        if let Some(c) = s.corporations.get_mut(&corp_id) {
            c.wallet_divisions[0].balance = eve_db::IskCents::from_isk(1_000_000);
        }
    });
    let g_any = eve_proto::pb::message("eve_public.goal.api.CreateRequest")
        .set("name", "Mine Veldspar")
        .set("desired_progress", 500u64)
        .set_raw_message("contribution_configuration.mined_ore", b"")
        .add_with("reward_pools", |pool| {
            pool.set("period", 1i32)
                .set("isk.amount.units", 50_000i64)
        })
        .must_to_any();
    let now_u = ctx.now_unix();
    let proj_rsp = ctx.quasar_gateway.handle_public_request(
        &session,
        &eve_proto::quasar::EvePublicRequest {
            issued: Some(eve_proto::quasar::GoogleTimestamp {
                seconds: now_u as i64,
                nanos: 0,
            }),
            correlation_uuid: vec![0x41; 16],
            payload: Some(g_any),
            external_origin: "test".into(),
            application_instance_uuid: vec![0x42; 16],
            authoritative_context: Some(
                eve_proto::quasar::AuthoritativeContext::for_session_at(
                    Some(1),
                    Some(90_000_001),
                    Some(corp_id as u32),
                    session.corp_role,
                    "tranquility",
                    vec![0x43; 16],
                    now_u,
                ),
            ),
            trace_context: None,
        },
        None,
        false,
        now_u,
    );
    assert_eq!(proj_rsp.status_code, STATUS_OK, "{}", proj_rsp.status_message);
    let pid = goal_uuid_to_project_id(&proj_rsp.payload.unwrap().value[4..20]).unwrap();
    record_server_project_activity(&ctx, 90_000_001, &["MineMaterials"], 500, None);
    assert_eq!(
        ctx.db.with_snapshot(|s| s.corp_projects[&pid].current_quantity),
        500
    );

    // Undock via RPC and verify AbyssalEntranceDeployment returns MissingRequiredArgument
    ctx.advance_secs(12);
    wire_rpc(
        &ctx,
        &mut session,
        "stationSvc",
        None,
        "Undock",
        &[],
        &empty,
    )
    .await
    .unwrap();
    // Pre-existing unmapped CustomInfo fallback for MissingRequiredArgument on abyssalMgr.
    let abyss_res = wire_rpc_expecting_violations(
        &ctx,
        &mut session,
        "abyssalMgr",
        None,
        "AbyssalEntranceDeployment",
        &[],
        &empty,
        &["unmapped_custom_info_fallback: abyssalMgr.AbyssalEntranceDeployment:MissingRequiredArgument"],
    )
    .await;
    assert_eq!(abyss_res.unwrap_err().code, "MissingRequiredArgument");

    // E2E-16: Non-V24 air_npe.AdvanceNode returns UnimplementedRPC and seasonManager.claim_goal_reward returns GoalProgressIncomplete
    let npe_res = wire_rpc(
        &ctx,
        &mut session,
        "air_npe",
        None,
        "AdvanceNode", // rpc-lint: allow legacy/negative-test RPC (air_npe.AdvanceNode)
        &[],
        &empty,
    )
    .await;
    assert_eq!(npe_res.unwrap_err().code, "UnimplementedRPC");
    // Pre-existing unmapped CustomInfo fallback for GoalProgressIncomplete on seasonManager.
    let goal_res = wire_rpc_expecting_violations(
        &ctx,
        &mut session,
        "seasonManager",
        None,
        "claim_goal_reward",
        &[PyRep::Integer(1)],
        &empty,
        &["unmapped_custom_info_fallback: seasonManager.claim_goal_reward:GoalProgressIncomplete"],
    )
    .await;
    assert_eq!(goal_res.unwrap_err().code, "GoalProgressIncomplete"); // rpc-lint: allow error code assertion

    // Verify unimplemented methods on cataloged services strictly return UnimplementedRPC (no catch-all stub)
    assert_eq!(ctx.cataloged_services.len(), 216);
    let unimpl_res = wire_rpc(
        &ctx,
        &mut session,
        "marketProxy",
        None,
        "NonExistentMethod", // rpc-lint: allow legacy/negative-test RPC (marketProxy.NonExistentMethod)
        &[],
        &empty,
    )
    .await;
    assert_eq!(unimpl_res.unwrap_err().code, "UnimplementedRPC");

    assert_eq!(
        ctx.quasar_domains.len(),
        eve_proto::quasar::EXPECTED_QUASAR_DOMAIN_COUNT
    );
    for ns in ctx.quasar_domains.iter() {
        let q_res = wire_rpc(
            &ctx,
            &mut session,
            "publicGatewaySvc",
            None,
            "SendRequest",
            &[
                PyRep::String(ns.clone()),
                PyRep::String("GetStateRequest".into()),
            ],
            &empty,
        )
        .await;
        assert_eq!(
            q_res.unwrap_err().code,
            "UnimplementedRPC",
            "Cataloged Quasar namespace {ns} must return explicit UnimplementedRPC"
        );
    }
}
