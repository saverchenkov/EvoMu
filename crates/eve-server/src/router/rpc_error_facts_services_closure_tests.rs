//! Crate-wide `#1195` guard and real-handler E2E tests for Track 3B-2 live-client
//! `BridgeRpcError` + `RejectionFacts` migrations across `dispatch.rs` and all
//! remaining service modules.

#![forbid(unsafe_code)]

use super::rpc_error_facts_domain_services_tests::{
    assert_rejected_wire_facts, assert_ship_not_in_space, collect_raw_amended_sites_with_helpers,
    ensure_nullsec_system, seed_char_in_ctx, strip_cfg_test_items_preserving_strings,
    strip_rust_comments_keep_strings, upsert_test_type, AMENDED_LIVE_CLIENT_ERROR_CODES,
    CODE_FITTING_VALIDATION_FAILED, CODE_GM_ROLE_REQUIRED, CODE_INSUFFICIENT_ROLE,
    CODE_INVALID_TARGET, CODE_NOT_ENOUGH_CAPACITOR, CODE_SHIP_IN_WARP,
};
use super::rpc_error_facts_t3a_tests::{auth_session, test_ctx};
use crate::router::rpc_registry::RpcDispatchHandler;
use crate::router::slash_registry::SlashInvocation;
use crate::router::ServerContext;
use eve_db::{
    AsteroidRecord, CosmicAnomalyRecord, FleetMemberRecord, FleetRecord, FleetRole, InventoryFlag,
    InventoryItemRecord, TrainedSkillRecord,
};
use eve_destiny::{Ball, CombatState, MovementMode, TargetLock, WarpPhase};
use eve_machonet::{service_roles, SessionState};
use eve_proto::{BridgeRpcError, PyRep, RejectionFacts, UserErrorKey};
use eve_sde::{DogmaEffectType, DungeonAsteroidEntry, DungeonTemplate};
use glam::DVec3;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

async fn invoke_registered_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let entry = ctx
        .rpc_registry
        .lookup(service, method)
        .unwrap_or_else(|| panic!("missing registered RpcEntry for {service}.{method}"));
    match entry.handler {
        RpcDispatchHandler::Sync(f) => f(ctx, session, service, method, args, kwargs)
            .expect("handler must return Some"),
        RpcDispatchHandler::SyncReadOnlySession(f) => f(ctx, session, service, method, args, kwargs)
            .expect("handler must return Some"),
        RpcDispatchHandler::SyncNoKwargs(f) => {
            f(ctx, session, service, method, args).expect("handler must return Some")
        }
        RpcDispatchHandler::SyncNoService(f) => {
            f(ctx, session, method, args, kwargs).expect("handler must return Some")
        }
        RpcDispatchHandler::SyncCallerTrace(f) => {
            f(ctx, session, service, method, args, kwargs, None).expect("handler must return Some")
        }
        RpcDispatchHandler::Async(f) => f(ctx, session, service, method, args, kwargs)
            .await
            .expect("handler must return Some"),
        RpcDispatchHandler::BoundAsync(f) => f(ctx, session, None, service, method, args, kwargs)
            .await
            .expect("handler must return Some"),
        other => panic!("unexpected handler kind for {service}.{method}: {other:?}"),
    }
}

const EXTRA_LOCAL_ERROR_HELPERS: &[&str] = &[
    "hf_err",
    "hf_ops_err",
    "rpc_msg_err",
    "scan_rpc_err",
    "probe_rpc_err",
    "nav_err",
    "fc_err",
    "fighter_rpc_err",
    "drone_launch_error",
    "drone_rpc_err",
    "corp_tail_err",
];

fn is_test_only_rel_path(rel_unix: &str) -> bool {
    let fname = rel_unix.rsplit('/').next().unwrap_or(rel_unix);
    rel_unix.starts_with("tests/")
        || rel_unix.contains("/tests/")
        || fname == "tests.rs"
        || fname.ends_with("_tests.rs")
        || fname.ends_with("_test.rs")
}

fn collect_rs_files_recursive(
    base: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files_recursive(base, &path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(base)
                .expect("path must be inside src_dir")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
    Ok(())
}

#[test]
fn crate_wide_production_sources_have_zero_raw_amended_live_error_sites() {
    let src_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root from CARGO_MANIFEST_DIR");
    let roots = eve_testkit::workspace_layout::server_source_roots(workspace_root)
        .unwrap_or_else(|e| panic!("discover server crate source roots: {e}"));

    let mut scanned = 0usize;
    let mut violations = Vec::new();
    for root in roots {
        let mut files = Vec::new();
        collect_rs_files_recursive(&root.src_dir, &root.src_dir, &mut files)
            .unwrap_or_else(|e| panic!("walk {}: {e}", root.src_dir.display()));
        files.sort_by(|a, b| a.0.cmp(&b.0));

        for (rel_file, path) in files {
            let skip_allowlisted_fault_site = (root.is_primary_server()
                && rel_file == "router/rpc_fault_policy.rs")
                || ((root.is_primary_server() || root.crate_name == "eve-server-platform")
                    && rel_file == "domain/market_acl.rs");
            if is_test_only_rel_path(&rel_file) || skip_allowlisted_fault_site {
                continue;
            }
            scanned += 1;
            let src = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            let key = root.ratchet_key_for_src_rel(&rel_file);
            violations.extend(collect_raw_amended_sites_with_helpers(
                &key,
                &src,
                EXTRA_LOCAL_ERROR_HELPERS,
            ));
        }
    }
    assert!(
        scanned >= 100,
        "expected crate-wide scan to visit >= 100 production files, scanned {scanned}"
    );
    assert!(
        violations.is_empty(),
        "found remaining raw #1195 live-client error sites across server-family crates:\n{}",
        violations.join("\n")
    );

    // Guard router/dispatch.rs against reintroducing `const ERR_INSUFFICIENT_ROLE`
    let dispatch_src = std::fs::read_to_string(src_dir.join("router/dispatch.rs"))
        .expect("read router/dispatch.rs");
    let dispatch_prod =
        strip_cfg_test_items_preserving_strings(&strip_rust_comments_keep_strings(&dispatch_src));
    assert!(
        !dispatch_prod.contains("ERR_INSUFFICIENT_ROLE"),
        "router/dispatch.rs must not define or use ERR_INSUFFICIENT_ROLE"
    );
    let helper_start = dispatch_prod
        .find("fn insufficient_role_error")
        .expect("insufficient_role_error present");
    let helper_end = dispatch_prod[helper_start..]
        .find("fn extract_moniker_object_id")
        .map(|off| helper_start + off)
        .expect("extract_moniker_object_id present");
    let helper_body = &dispatch_prod[helper_start..helper_end];
    assert!(
        helper_body.contains("BridgeRpcError::insufficient_role("),
        "ServerContext::insufficient_role_error must delegate to BridgeRpcError::insufficient_role"
    );
    assert_eq!(AMENDED_LIVE_CLIENT_ERROR_CODES.len(), 29);
}

#[tokio::test]
async fn dispatch_and_rbac_handlers_emit_typed_insufficient_role_facts() {
    let ctx = test_ctx();
    let uid = 93_101_u64;
    let char_id = 93_101_001_i64;
    let corp_id = 98_301_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_931_000_100_i64;
    let kw = HashMap::new();

    seed_char_in_ctx(&ctx, uid, char_id, corp_id, sys_id, Some(60_003_760), ship_id);

    // 1. router/dispatch.rs SeniorGm gate (ROLE_QA rejected against SeniorGm mask)
    let mut qa_sess = auth_session(uid, char_id, corp_id, sys_id);
    qa_sess.role = service_roles::ROLE_QA;
    let senior_err = ctx
        .dispatch_rpc(
            &mut qa_sess,
            "charUnboundMgr",
            None,
            "GetQAStarterSystemIDs",
            &[],
            &kw,
            None,
        )
        .await
        .expect_err("ROLE_QA must fail SeniorGm dispatch gate");
    let (facts, _) = assert_rejected_wire_facts(
        "charUnboundMgr",
        "GetQAStarterSystemIDs",
        Some(char_id),
        &senior_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GMH
                | service_roles::ROLE_GML
                | service_roles::ROLE_GMS
                | service_roles::ROLE_ADMIN,
            actual_role_mask: service_roles::ROLE_QA,
            action: "charUnboundMgr.GetQAStarterSystemIDs".into(),
        }
    );

    // 2. router/dispatch.rs Gm gate (ROLE_PLAYER_DEFAULT rejected against ROLE_GM_MASK)
    let mut player_sess = auth_session(uid, char_id, corp_id, sys_id);
    player_sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    let gm_dispatch_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            "timeControl",
            None,
            "AdvanceClock",
            &[PyRep::Integer(5)],
            &kw,
            None,
        )
        .await
        .expect_err("player must fail Gm dispatch gate");
    let (facts, _) = assert_rejected_wire_facts(
        "timeControl",
        "AdvanceClock",
        Some(char_id),
        &gm_dispatch_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "timeControl.AdvanceClock".into(),
        }
    );

    // 3. router/dispatch.rs Qa gate (ROLE_PLAYER_DEFAULT rejected against ROLE_GM_MASK | ROLE_QA)
    let qa_dispatch_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            "publicQaToolsServer",
            None,
            "MoveMeTo",
            &[PyRep::Integer(i64::from(sys_id))],
            &kw,
            None,
        )
        .await
        .expect_err("player must fail Qa dispatch gate");
    let (facts, _) = assert_rejected_wire_facts(
        "publicQaToolsServer",
        "MoveMeTo",
        Some(char_id),
        &qa_dispatch_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK | service_roles::ROLE_QA,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "publicQaToolsServer.MoveMeTo".into(),
        }
    );

    // 4. auth_cache handlers (ForwardCharacterNotification, SetGlobalConfigValue, /createccpevent)
    let fwd_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "machoNet",
        "ForwardCharacterNotification",
        &[],
        &kw,
    )
    .await
    .expect_err("non-GM ForwardCharacterNotification must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "machoNet",
        "ForwardCharacterNotification",
        Some(char_id),
        &fwd_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "machoNet.ForwardCharacterNotification".into(),
        }
    );

    let cfg_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "machoNet",
        "SetGlobalConfigValue",
        &[],
        &kw,
    )
    .await
    .expect_err("non-GM SetGlobalConfigValue must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "machoNet",
        "SetGlobalConfigValue",
        Some(char_id),
        &cfg_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "machoNet.SetGlobalConfigValue".into(),
        }
    );

    let mut gml_sess = player_sess.clone();
    gml_sess.role = service_roles::ROLE_GML;
    let ccp_inv = SlashInvocation {
        raw: "/createccpevent 1 60 1 Gala | Desc",
        head_raw: "createccpevent",
        head_lower: "createccpevent".into(),
        rest: "1 60 1 Gala | Desc",
        had_whitespace_after_head: true,
    };
    let ccp_err = crate::router::slash_registry::dispatch_registered_for_test(
        &ctx,
        &mut gml_sess,
        &ccp_inv,
    )
    .await
    .expect("createccpevent slash registered")
    .expect_err("ROLE_GML without ROLE_GMH must fail /createccpevent");
    assert_eq!(ccp_err.code, CODE_INSUFFICIENT_ROLE);
    assert!(matches!(
        ccp_err.client_error.as_deref(),
        Some(eve_proto::ClientError::Rejected {
            key: UserErrorKey::InsufficientRoles,
            facts,
            ..
        }) if facts == &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GMH,
            actual_role_mask: service_roles::ROLE_GML,
            action: "slash./createccpevent".into(),
        }
    ));
    let (ccp_wire, ccp_fb) = crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
        &crate::flight_recorder::FlightRecorder::new(),
        Some(char_id),
        "slash",
        "SlashCmd",
        &ccp_err,
    );
    assert!(!ccp_fb);
    assert!(matches!(
        ccp_wire,
        eve_proto::ClientError::User {
            key: UserErrorKey::SlashError,
            ..
        }
    ));

    // 5. jump_clone_names (publicQaToolsServer.MoveMeTo), fitting_ships_mastery (SetShipKillCounter),
    //    combat_crimewatch (bountyProxy.ClearBounty -> gm_admin_bounty_action),
    //    space_probe_scanning (QAScanSites / QAOverrideProbeExpiry)
    let move_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "publicQaToolsServer",
        "MoveMeTo",
        &[PyRep::Integer(i64::from(sys_id))],
        &kw,
    )
    .await
    .expect_err("non-GM/QA MoveMeTo must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "publicQaToolsServer",
        "MoveMeTo",
        Some(char_id),
        &move_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK | service_roles::ROLE_QA,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "publicQaToolsServer.MoveMeTo".into(),
        }
    );

    let kill_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "shipKillCounter",
        "SetShipKillCounter",
        &[PyRep::Integer(ship_id), PyRep::Integer(1)],
        &kw,
    )
    .await
    .expect_err("non-GM SetShipKillCounter must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "shipKillCounter",
        "SetShipKillCounter",
        Some(char_id),
        &kill_err,
        CODE_GM_ROLE_REQUIRED,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "SetShipKillCounter".into(),
        }
    );

    let bounty_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "bountyProxy",
        "ClearBounty",
        &[PyRep::Integer(char_id)],
        &kw,
    )
    .await
    .expect_err("non-GM/QA gm_admin_bounty_action must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "bountySvc",
        "gm_admin_bounty_action",
        Some(char_id),
        &bounty_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK | service_roles::ROLE_QA,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "gm_admin_bounty_action".into(),
        }
    );

    for scan_method in ["QAOverrideProbeExpiry", "QAScanSites"] {
        let scan_err = invoke_registered_rpc(
            &ctx,
            &mut player_sess,
            "scanMgr",
            scan_method,
            &[],
            &kw,
        )
        .await
        .expect_err("non-GM scanMgr QA RPC must fail");
        let (facts, _) = assert_rejected_wire_facts(
            "scanMgr",
            scan_method,
            Some(char_id),
            &scan_err,
            CODE_GM_ROLE_REQUIRED,
            UserErrorKey::InsufficientRoles,
        );
        assert_eq!(
            facts,
            &RejectionFacts::InsufficientRole {
                required_role_mask: service_roles::ROLE_GM_MASK,
                actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
                action: format!("scanMgr.{scan_method}"),
            }
        );
    }
}

#[tokio::test]
async fn space_warp_jump_handlers_emit_typed_facts_for_target_cap_warp_and_space() {
    let ctx = test_ctx();
    let uid = 93_201_u64;
    let char_id = 93_201_001_i64;
    let corp_id = 98_302_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_932_000_100_i64;
    let kw = HashMap::new();

    seed_char_in_ctx(&ctx, uid, char_id, corp_id, sys_id, None, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });

    let mut session = auth_session(uid, char_id, corp_id, sys_id);
    session.ship_id = Some(ship_id);

    // 1. ShipNotInSpace on CmdWarpToStuff, CmdStargateJump, and CmdDock when ship ball is absent
    let gate_id = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == sys_id)
        .map(|j| j.stargate_id)
        .expect("SDE stargate in 30_000_142");
    let dock_id = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .and_then(|s| s.stations.first())
        .map(|st| (st.station_id, st.position))
        .expect("SDE station in 30_000_142");

    let warp_no_ball = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(dock_id.0),
                PyRep::Real(0.0),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("CmdWarpToStuff without ship ball must fail");
    assert_ship_not_in_space(
        "beyonce",
        "CmdWarpToStuff",
        Some(char_id),
        &warp_no_ball,
        ship_id,
        Some(char_id),
        Some(sys_id),
        "warp_to_stuff",
    );

    let jump_no_ball = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdStargateJump",
            &[PyRep::Integer(gate_id)],
            &kw,
            None,
        )
        .await
        .expect_err("CmdStargateJump without ship ball must fail");
    assert_ship_not_in_space(
        "beyonce",
        "CmdStargateJump",
        Some(char_id),
        &jump_no_ball,
        ship_id,
        Some(char_id),
        Some(sys_id),
        "stargate_jump",
    );

    let dock_no_ball = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdDock",
            &[PyRep::Integer(dock_id.0)],
            &kw,
            None,
        )
        .await
        .expect_err("CmdDock without ship ball must fail");
    assert_ship_not_in_space(
        "beyonce",
        "CmdDock",
        Some(char_id),
        &dock_no_ball,
        ship_id,
        Some(char_id),
        Some(sys_id),
        "dock",
    );

    // 2. InvalidTarget (non-positive & self-target) on CmdWarpToStuff
    let non_pos_err = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(0),
                PyRep::Real(0.0),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("non-positive warp target must fail");
    let (facts, args) = assert_rejected_wire_facts(
        "beyonce",
        "CmdWarpToStuff",
        Some(char_id),
        &non_pos_err,
        CODE_INVALID_TARGET,
        UserErrorKey::WarpDestinationGone,
    );
    assert!(args.is_empty());
    assert_eq!(
        facts,
        &RejectionFacts::InvalidTarget {
            target_id: Some(0),
            module_id: None,
            reason: "non_positive_target".into(),
        }
    );

    let self_warp_err = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(ship_id),
                PyRep::Real(0.0),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("self-warp target must fail");
    let (facts, args) = assert_rejected_wire_facts(
        "beyonce",
        "CmdWarpToStuff",
        Some(char_id),
        &self_warp_err,
        CODE_INVALID_TARGET,
        UserErrorKey::DeniedTargetSelf,
    );
    assert!(args.is_empty());
    assert_eq!(
        facts,
        &RejectionFacts::InvalidTarget {
            target_id: Some(ship_id),
            module_id: None,
            reason: "warp_to_self".into(),
        }
    );

    // 3. NotEnoughCapacitor on CmdWarpToStuff when capacitor cannot afford 150 km warp
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let ship_pos = dock_id.1 + DVec3::new(100_000_000.0, 0.0, 0.0);
    let mut ship_ball = Ball {
        id: ship_id,
        type_id: 587,
        position: ship_pos,
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1_000_000_000_000.0,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let _ = sys_h.try_spawn_ball_with_combat(
        ship_ball.clone(),
        CombatState {
            capacitor: 0.01,
            max_capacitor: 500.0,
            ..Default::default()
        },
    );

    let cap_err = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(dock_id.0),
                PyRep::Real(0.0),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("CmdWarpToStuff with insufficient cap must fail");
    let (facts, args) = assert_rejected_wire_facts(
        "beyonce",
        "CmdWarpToStuff",
        Some(char_id),
        &cap_err,
        CODE_NOT_ENOUGH_CAPACITOR,
        UserErrorKey::NotEnoughEnergy,
    );
    assert!(args.iter().any(|(k, _)| k == "need"));
    assert!(matches!(
        facts,
        RejectionFacts::NotEnoughCapacitor {
            entity_id: Some(id),
            effect_name,
            required_gj,
            available_gj,
        } if *id == ship_id && effect_name == "warp_150km" && *required_gj > *available_gj
    ));

    // 4. ShipInWarp on CmdDock and evaluate_stargate_jump_perimeter
    let warp_dest = dock_id.1 + DVec3::new(100_000.0, 0.0, 0.0);
    ship_ball.position = warp_dest + DVec3::new(20_000.0, 0.0, 0.0);
    ship_ball.mode = MovementMode::Warp {
        origin: ship_pos,
        destination: warp_dest,
        warp_speed_au_s: 3.0,
        total_distance: ship_pos.distance(warp_dest),
        phase: WarpPhase::Cruising,
        elapsed_warp_time: 1.0,
    };
    let _ = sys_h.spawn_ball(ship_ball.clone()).await;

    let dock_warp_err = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdDock",
            &[PyRep::Integer(dock_id.0)],
            &kw,
            None,
        )
        .await
        .expect_err("CmdDock while mid-warp must fail with ShipInWarp");
    let (facts, _) = assert_rejected_wire_facts(
        "beyonce",
        "CmdDock",
        Some(char_id),
        &dock_warp_err,
        CODE_SHIP_IN_WARP,
        UserErrorKey::ShipInWarp,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ShipInWarp {
            ship_id: Some(ship_id),
            action: "dock".into(),
            warp_phase: Some("Cruising".into()),
        }
    );

    // Direct `evaluate_stargate_jump_perimeter` unit assertion relocated to `combat_crimewatch_tests`.
    let gate_warp_err = ctx
        .dispatch_rpc(
            &mut session,
            "beyonce",
            None,
            "CmdStargateJump",
            &[PyRep::Integer(gate_id)],
            &kw,
            None,
        )
        .await
        .expect_err("CmdStargateJump while mid-warp must fail with ShipInWarp");
    let (facts, _) = assert_rejected_wire_facts(
        "beyonce",
        "CmdStargateJump",
        Some(char_id),
        &gate_warp_err,
        CODE_SHIP_IN_WARP,
        UserErrorKey::ShipInWarp,
    );
    assert_eq!(
        facts,
        &RejectionFacts::ShipInWarp {
            ship_id: Some(ship_id),
            action: "ValidateShipMovement".into(),
            warp_phase: Some("Cruising".into()),
        }
    );
}

#[tokio::test]
async fn pve_dungeon_cache_editor_and_runtime_rpc_emit_typed_facts() {
    let base_ctx = test_ctx();
    let uid = 93_301_u64;
    let char_id = 93_301_001_i64;
    let corp_id = 98_303_001_i64;
    let sys_id = 30_000_142_u32;
    let ore_sys_id = 30_933_001_u32;
    let ship_id = 1_933_000_100_i64;
    let kw = HashMap::new();

    let mut sde = std::sync::Arc::clone(&base_ctx.sde);
    {
        let sde_mut = std::sync::Arc::make_mut(&mut sde);
        if !sde_mut.solar_systems.contains_key(&ore_sys_id) {
            let mut mid_sys = sde_mut
                .solar_systems
                .get(&sys_id)
                .cloned()
                .expect("base SDE system 30_000_142");
            mid_sys.solar_system_id = ore_sys_id;
            mid_sys.security_status = 0.7;
            sde_mut.solar_systems.insert(ore_sys_id, mid_sys);
        }
    }

    // Ensure "Small Kernite and Omber Deposit" resolves in both real SDE and TestSde
    if !sde
        .dungeons
        .values()
        .any(|d| d.name.trim() == "Small Kernite and Omber Deposit")
    {
        let ore_did = 990_101_u32;
        upsert_test_type(&mut sde, 34, 17453, 460, 25, &[]);
        upsert_test_type(&mut sde, 34, 17452, 460, 25, &[]);
        upsert_test_type(&mut sde, 34, 20, 460, 25, &[]);
        upsert_test_type(&mut sde, 34, 17868, 461, 25, &[]);
        upsert_test_type(&mut sde, 34, 17867, 461, 25, &[]);
        upsert_test_type(&mut sde, 34, 1227, 461, 25, &[]);
        let sde_mut = std::sync::Arc::make_mut(&mut sde);
        sde_mut.dungeons.insert(
            ore_did,
            DungeonTemplate {
                dungeon_id: ore_did,
                name: "Small Kernite and Omber Deposit".into(),
                archetype_id: Some(27),
                faction_id: None,
                difficulty: Some(1),
            },
        );
        sde_mut.dungeon_asteroids.insert(
            ore_did,
            vec![
                DungeonAsteroidEntry { room_id: 1, type_id: 17453, asteroid_count: 1 },
                DungeonAsteroidEntry { room_id: 1, type_id: 17452, asteroid_count: 1 },
                DungeonAsteroidEntry { room_id: 1, type_id: 20, asteroid_count: 1 },
                DungeonAsteroidEntry { room_id: 1, type_id: 17868, asteroid_count: 1 },
                DungeonAsteroidEntry { room_id: 1, type_id: 17867, asteroid_count: 1 },
                DungeonAsteroidEntry { room_id: 1, type_id: 1227, asteroid_count: 1 },
            ],
        );
    }
    let ctx = crate::router::ServerContext::with_sde_and_repository(sde, std::sync::Arc::clone(&base_ctx.db));

    seed_char_in_ctx(&ctx, uid, char_id, corp_id, ore_sys_id, None, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(ore_sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    let mut player_sess = auth_session(uid, char_id, corp_id, ore_sys_id);
    player_sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    player_sess.ship_id = Some(ship_id);

    // 1. pve_dungeon_cache InsufficientRole (dungeon.DEGetDungeons, keeper.GetLevelEditor)
    for (svc, method) in [
        ("dungeon", "DEGetArchetypes"),
        ("dungeon", "DEGetDungeons"),
        ("dungeon", "DEGetFactions"),
        ("dungeon", "DEGetRoomObjectPaletteData"),
        ("dungeon", "DEGetRooms"),
        ("keeper", "GetLevelEditor"),
    ] {
        let err = invoke_registered_rpc(&ctx, &mut player_sess, svc, method, &[], &kw)
            .await
            .expect_err("non-GM dungeon cache RPC must fail");
        let (facts, _) = assert_rejected_wire_facts(
            svc,
            method,
            Some(char_id),
            &err,
            CODE_INSUFFICIENT_ROLE,
            UserErrorKey::InsufficientRoles,
        );
        assert_eq!(
            facts,
            &RejectionFacts::InsufficientRole {
                required_role_mask: service_roles::ROLE_GM_MASK,
                actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
                action: format!("{svc}.{method}"),
            }
        );
    }

    // 2. pve_dungeon_editor InsufficientRole (dungeon.EditRoom)
    let ed_err = invoke_registered_rpc(&ctx, &mut player_sess, "dungeon", "EditRoom", &[], &kw)
        .await
        .expect_err("non-GM EditRoom must fail");
    let (facts, _) = assert_rejected_wire_facts(
        "dungeon",
        "EditRoom",
        Some(char_id),
        &ed_err,
        CODE_INSUFFICIENT_ROLE,
        UserErrorKey::InsufficientRoles,
    );
    assert_eq!(
        facts,
        &RejectionFacts::InsufficientRole {
            required_role_mask: service_roles::ROLE_GM_MASK,
            actual_role_mask: service_roles::ROLE_PLAYER_DEFAULT,
            action: "dungeon.EditRoom".into(),
        }
    );

    // 3. pve_dungeon_cache NotEnoughCapacitor on custom_agency_provider.warp_to_content
    // Query readonly while docked so ore_sys_id anomalies stay unseeded for validate_pre_agency_warp
    player_sess.station_id = Some(60_003_760);
    let ore_rep = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "dungeonInstanceCacheMgr",
        "GetOreAnomalyInstances",
        &[],
        &kw,
    )
    .await
    .expect("GetOreAnomalyInstances");
    player_sess.station_id = None;
    let PyRep::Dict(sys_entries) = ore_rep else {
        panic!("expected outer Dict from GetOreAnomalyInstances");
    };
    let (_, PyRep::List(inst_list)) = &sys_entries[0] else {
        panic!("expected instance list");
    };
    let unseeded_ore_iid = inst_list[0]
        .dict_get("instanceID")
        .and_then(PyRep::as_i64)
        .expect("unseeded ore instanceID");

    let sys_h = ctx.systems.get_or_spawn(ore_sys_id);
    let _ = sys_h.try_spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState {
            capacitor: 0.01,
            max_capacitor: 500.0,
            ..Default::default()
        },
    );

    let agency_cap_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "custom_agency_provider",
        "warp_to_content",
        &[PyRep::Integer(unseeded_ore_iid)],
        &kw,
    )
    .await
    .expect_err("agency warp with insufficient capacitor must fail");
    let (facts, args) = assert_rejected_wire_facts(
        "custom_agency_provider",
        "warp_to_content",
        Some(char_id),
        &agency_cap_err,
        CODE_NOT_ENOUGH_CAPACITOR,
        UserErrorKey::NotEnoughEnergy,
    );
    assert!(args.iter().any(|(k, _)| k == "need"));
    assert!(matches!(
        facts,
        RejectionFacts::NotEnoughCapacitor {
            entity_id: Some(id),
            effect_name,
            required_gj,
            available_gj,
        } if *id == ship_id && effect_name == "warp_150km" && *required_gj > *available_gj
    ));

    // 4. pve_dungeon_cache ShipNotInSpace when resolved anomaly exists and ship ball is removed
    let _ = sys_h.remove_ball(ship_id).await;
    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_anomalies
            .entry(ore_sys_id)
            .or_default()
            .push(CosmicAnomalyRecord {
                anomaly_id: "DNG-100-933001".into(),
                solar_system_id: ore_sys_id,
                name: "Test Anomaly".into(),
                anomaly_type: "OreAnomaly".into(),
                position: [500_000.0, 0.0, 0.0],
                signal_strength: 1.0,
                ore_types: Vec::new(),
                remaining_volume: 100.0,
                created_unix: 1_000,
                lifetime_seconds: 0,
                cleared: false,
            });
    });
    let agency_space_err = invoke_registered_rpc(
        &ctx,
        &mut player_sess,
        "custom_agency_provider",
        "warp_to_content",
        &[PyRep::Integer(933_001)],
        &kw,
    )
    .await
    .expect_err("agency warp without ship ball must fail");
    assert_ship_not_in_space(
        "custom_agency_provider",
        "warp_to_content",
        Some(char_id),
        &agency_space_err,
        ship_id,
        Some(char_id),
        Some(ore_sys_id),
        "agency_warp",
    );
    // 5. Direct `pve_dungeon_runtime_rpc::try_activate_dungeon_runtime_gate` check relocated to `pve_dungeon_cache_tests`.
}

#[tokio::test]
async fn mining_combat_gm_fit_and_remaining_space_handlers_emit_typed_facts() {
    let mut ctx = test_ctx();
    let uid = 93_401_u64;
    let char_id = 93_401_001_i64;
    let other_char_id = 93_401_002_i64;
    let corp_id = 98_304_001_i64;
    let sys_id = ensure_nullsec_system(&mut ctx.sde);
    let ship_id = 1_934_000_100_i64;
    let fleet_id = 93_401_777_i64;
    let kw = HashMap::new();

    // Synthetic type for drone (category 18) used by `/fit` rejection test
    let drone_tid = 993_401_u32;
    upsert_test_type(&mut ctx.sde, 34, drone_tid, 100, 18, &[]);

    seed_char_in_ctx(&ctx, uid, char_id, corp_id, sys_id, None, ship_id);
    seed_char_in_ctx(&ctx, uid + 1, other_char_id, corp_id, sys_id, None, ship_id + 1);
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.fleets.insert(
            fleet_id,
            FleetRecord {
                fleet_id,
                boss_id: char_id,
                members: vec![char_id, other_char_id],
                member_details: HashMap::from([
                    (
                        char_id,
                        FleetMemberRecord {
                            character_id: char_id,
                            role: FleetRole::FleetCommander,
                            job: 2,
                            ..Default::default()
                        },
                    ),
                    (
                        other_char_id,
                        FleetMemberRecord {
                            character_id: other_char_id,
                            role: FleetRole::SquadMember,
                            job: 0,
                            ..Default::default()
                        },
                    ),
                ]),
                ..Default::default()
            },
        );
    });

    // 1. character_gm_tools FittingValidationFailed (/fit drone into HiSlot0 = 11)
    let mut gm_sess = auth_session(uid, char_id, corp_id, sys_id);
    gm_sess.role = service_roles::ROLE_GM_MASK;
    gm_sess.ship_id = Some(ship_id);
    let fit_err = ctx
        .dispatch_rpc(
            &mut gm_sess,
            "slash",
            None,
            "SlashCmd",
            &[PyRep::String(format!("/fit {ship_id} {drone_tid} 11"))],
            &kw,
            None,
        )
        .await
        .expect_err("/fit drone into HiSlot0 must fail with FittingValidationFailed");
    assert_eq!(fit_err.code, CODE_FITTING_VALIDATION_FAILED);
    let Some(eve_proto::ClientError::Rejected { key, args, facts }) =
        fit_err.client_error.as_deref()
    else {
        panic!("expected ClientError::Rejected on /fit error, got {:?}", fit_err.client_error);
    };
    assert_eq!(*key, UserErrorKey::ModuleFitFailed);
    assert!(args
        .iter()
        .any(|(k, v)| k == "moduleName" && v == &PyRep::String(format!("TestType_{drone_tid}"))));
    assert!(matches!(
        facts,
        RejectionFacts::FittingValidationFailed {
            ship_id: Some(sid),
            item_id: None,
            module_type_id: Some(tid),
            reason,
        } if *sid == ship_id && *tid == i64::from(drone_tid) && reason.contains("cannot be fitted")
    ));
    let (fit_wire, fit_fb) = crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
        &crate::flight_recorder::FlightRecorder::new(),
        Some(char_id),
        "slash",
        "SlashCmd",
        &fit_err,
    );
    assert!(!fit_fb);
    assert!(matches!(
        fit_wire,
        eve_proto::ClientError::User {
            key: UserErrorKey::SlashError,
            ..
        }
    ));

    // 2. fleet_social_fleet_ops & generic beyonce.ActivateAccelerationGate ShipNotInSpace
    //    (Direct world-sim mining_cycle / ESS / probe / homefront / smartbomb checks relocated to `combat_crimewatch_tests`.)
    let mut player_sess = auth_session(uid, char_id, corp_id, sys_id);
    player_sess.ship_id = Some(ship_id);
    player_sess.fleet_id = Some(fleet_id);
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let other_ship_id = ship_id + 1;
    let _ = sys_h
        .spawn_ball(Ball {
            id: other_ship_id,
            type_id: 587,
            position: DVec3::new(500_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    // 2a. fleetMgr.WarpToMember while caller is docked -> fleet_social_fleet_ops ShipNotInSpace ("fleet_warp")
    player_sess.station_id = Some(60_003_760);
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = Some(60_003_760);
    });
    let fleet_warp_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            "fleetMgr",
            None,
            "WarpToMember",
            &[PyRep::Integer(other_char_id)],
            &kw,
            None,
        )
        .await
        .expect_err("WarpToMember while caller is docked must fail with ShipNotInSpace");
    assert_ship_not_in_space(
        "fleetMgr",
        "WarpToMember",
        Some(char_id),
        &fleet_warp_err,
        ship_id,
        Some(char_id),
        Some(sys_id),
        "fleet_warp",
    );
    player_sess.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().station_id = None;
    });

    let generic_gate_err = ctx
        .dispatch_rpc(
            &mut player_sess,
            "beyonce",
            None,
            "ActivateAccelerationGate",
            &[PyRep::Integer(99_999_001)],
            &kw,
            None,
        )
        .await
        .expect_err("generic acceleration gate without ship ball must fail");
    assert_ship_not_in_space(
        "beyonce",
        "ActivateAccelerationGate",
        Some(char_id),
        &generic_gate_err,
        ship_id,
        Some(char_id),
        Some(sys_id),
        "ValidateShipMovement",
    );
}

#[test]
fn crate_wide_guard_catches_enum_to_string_and_const_indirection_while_allowing_safe_sites() {
    let mining_shape = r#"
pub enum MiningStopReason {
    HoldFull,
    CapacitorEmpty,
}
impl MiningStopReason {
    fn code(self) -> &'static str {
        match self {
            Self::HoldFull => "MiningHoldFull",
            Self::CapacitorEmpty => "NotEnoughCapacitor",
        }
    }
}
fn err(reason: MiningStopReason, message: String) -> BridgeRpcError {
    BridgeRpcError { code: reason.code().into(), message, client_error: None }
}
"#;
    let mining_hits = collect_raw_amended_sites_with_helpers(
        "services/mining_cycle.rs",
        mining_shape,
        EXTRA_LOCAL_ERROR_HELPERS,
    );
    assert!(
        mining_hits.iter().any(|h| h.contains("NotEnoughCapacitor")),
        "guard must catch enum-to-string NotEnoughCapacitor shape, got {mining_hits:?}"
    );

    let drone_shape = r#"
enum DroneReturnErrorCode {
    NoActiveShip,
    ShipNotInSpace,
}
impl DroneReturnErrorCode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::NoActiveShip => "NoActiveShip",
            Self::ShipNotInSpace => "ShipNotInSpace",
        }
    }
}
fn drone_return_rpc_error(code: DroneReturnErrorCode, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.as_str().into(),
        message: message.into(),
        client_error: None,
    }
}
"#;
    let drone_hits = collect_raw_amended_sites_with_helpers(
        "sp6_lifecycle/drone_return.rs",
        drone_shape,
        EXTRA_LOCAL_ERROR_HELPERS,
    );
    assert!(
        drone_hits.iter().any(|h| h.contains("ShipNotInSpace")),
        "guard must catch enum-to-string ShipNotInSpace shape, got {drone_hits:?}"
    );

    let const_shape = r#"
const ERR_NO_CAP: &str = "NotEnoughCapacitor";
fn make_err() -> BridgeRpcError {
    BridgeRpcError { code: ERR_NO_CAP.into(), message: String::new(), client_error: None }
}
fn make_other() -> BridgeRpcError {
    unlisted_local_err("ShipNotInSpace")
}
"#;
    let const_hits = collect_raw_amended_sites_with_helpers(
        "services/example_const.rs",
        const_shape,
        EXTRA_LOCAL_ERROR_HELPERS,
    );
    assert!(
        const_hits.iter().any(|h| h.contains("NotEnoughCapacitor")),
        "guard must catch constant indirection NotEnoughCapacitor, got {const_hits:?}"
    );
    assert!(
        const_hits.iter().any(|h| h.contains("ShipNotInSpace")),
        "guard must catch unlisted local helper ShipNotInSpace, got {const_hits:?}"
    );

    let safe_shape = r#"
fn safe_examples(
    ctx: &ServerContext,
    session: &SessionState,
    snap: &WorldStateSnapshot,
    err_code: &str,
    docked_code: &str,
    e: &str,
) -> Result<(), BridgeRpcError> {
    if e.contains("CantActivateInWarp") || e.starts_with("ShipAlreadyInWarp") {
        return Err(BridgeRpcError::ship_already_in_warp(None, "WarpTo", None, e));
    }
    if err_code == "StructureServiceAccessDenied" || docked_code == "ShipNotInSpace" {
        return Err(BridgeRpcError::ship_not_in_space(1, Some(2), Some(3), "act", "msg"));
    }
    if matches!(err_code, "UnimplementedRPC" | "InsufficientRole") {
        return Ok(());
    }
    match err_code {
        "ShipNotInSpace" | "ShipInWarp" => return Ok(()),
        _ => {}
    }
    let _ = ctx.require_undocked_space_system(session, "ShipNotInSpace", "docked", true, false)?;
    let _ = check_service_domain_acl_and_tax(snap, 1, 2, &[1], false, None, "StructureServiceAccessDenied", "market")?;
    let _ = BridgeRpcError::with_rejection(
        "InvalidTarget",
        "bad",
        UserErrorKey::ItemNotFound,
        [],
        RejectionFacts::InvalidTarget { target_id: None, module_id: None, reason: "bad".into() },
    );
    let _ = BridgeRpcError::insufficient_role_with_code("GMRoleRequired", 1, 0, "op", "msg");
    let _ = BridgeRpcError::with_client_error(
        "ShipNotInSpace",
        "in warp",
        eve_proto::ClientError::rejected(
            eve_proto::UserErrorKey::ShipInWarp,
            eve_proto::RejectionFacts::ShipInWarp { ship_id: Some(1), action: "warp".into(), warp_phase: None },
        ),
    );
    Ok(())
}
"#;
    let safe_hits = collect_raw_amended_sites_with_helpers(
        "services/safe_examples.rs",
        safe_shape,
        EXTRA_LOCAL_ERROR_HELPERS,
    );
    assert!(
        safe_hits.is_empty(),
        "safe comparisons, match patterns, typed helpers, and typed constructors must remain allowed, got {safe_hits:?}"
    );
}

#[tokio::test]
async fn mining_activation_cap_and_drone_return_emit_typed_facts() {
    let mut ctx = test_ctx();
    let uid = 93_501_u64;
    let char_id = 93_501_001_i64;
    let corp_id = 98_305_001_i64;
    let sys_id = 30_000_142_u32;
    let ship_id = 1_935_000_100_i64;
    let mining_mod_id = 1_935_000_201_i64;
    let ast_id = 1_935_000_301_i64;
    let miner_tid = 993_501_u32;
    let ast_tid = 993_502_u32;
    let kw = HashMap::new();

    let mining_laser_eid = ctx
        .sde
        .effects
        .iter()
        .find(|(_, e)| e.name == "miningLaser")
        .map(|(&id, _)| id)
        .unwrap_or(67);
    {
        let sde_mut = std::sync::Arc::make_mut(&mut ctx.sde);
        sde_mut
            .effects
            .entry(mining_laser_eid)
            .or_insert_with(|| DogmaEffectType {
                effect_id: mining_laser_eid,
                name: "miningLaser".into(),
                effect_category: 2,
                is_offensive: false,
                is_assistance: false,
                ..Default::default()
            });
    }
    if !ctx.sde.types.contains_key(&3386) {
        upsert_test_type(&mut ctx.sde, 34, 3386, 255, 16, &[]);
    }
    upsert_test_type(
        &mut ctx.sde,
        34,
        miner_tid,
        54,
        7,
        &[
            (6, 60.0),
            (54, 10_000.0),
            (73, 60_000.0),
            (77, 40.0),
            (182, 3386.0),
        ],
    );
    {
        let sde_mut = std::sync::Arc::make_mut(&mut ctx.sde);
        let miner = sde_mut
            .types
            .get_mut(&miner_tid)
            .expect("synthetic mining laser type");
        miner.name = "Test Miner I".into();
        miner.default_effect_id = Some(mining_laser_eid);
        miner.effect_ids = vec![mining_laser_eid, 12, 16];
    }
    upsert_test_type(&mut ctx.sde, 34, ast_tid, 462, 25, &[(182, 3386.0)]);

    seed_char_in_ctx(&ctx, uid, char_id, corp_id, sys_id, None, ship_id);
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            3386,
            TrainedSkillRecord {
                type_id: 3386,
                level: 1,
                skill_points: 250.0,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mining_mod_id,
            InventoryItemRecord {
                item_id: mining_mod_id,
                type_id: miner_tid,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(mining_mod_id, true);
        snap.asteroids.insert(
            ast_id,
            AsteroidRecord {
                asteroid_id: ast_id,
                solar_system_id: sys_id,
                belt_id: 0,
                type_id: ast_tid,
                quantity: 500,
                initial_quantity: 500,
                position: (1_000.0, 0.0, 0.0),
                radius: 100.0,
            },
        );
    });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h.try_spawn_ball_with_combat(
        Ball {
            id: ship_id,
            type_id: 587,
            position: DVec3::ZERO,
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 40.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        },
        CombatState {
            capacitor: 12.5,
            max_capacitor: 250.0,
            ..Default::default()
        },
    );
    let _ = sys_h
        .add_target_lock(
            ship_id,
            TargetLock {
                target_id: ast_id,
                lock_time_ms: 1_000.0,
                remaining_lock_ms: 0.0,
                locked: true,
                max_range_m: Some(50_000.0),
            },
        )
        .await;

    let mut sess = auth_session(uid, char_id, corp_id, sys_id);
    sess.role = service_roles::ROLE_PLAYER_DEFAULT;
    sess.ship_id = Some(ship_id);
    ctx.sync_session(&mut sess);

    // 1. dogmaIM.Activate mining module with capacitor (12.5 GJ) below need (60.0 GJ)
    let mine_cap_err = ctx
        .dispatch_rpc(
            &mut sess,
            "dogmaIM",
            None,
            "Activate",
            &[
                PyRep::Integer(mining_mod_id),
                PyRep::String("miningLaser".into()),
                PyRep::Integer(ast_id),
                PyRep::Integer(1000),
            ],
            &kw,
            None,
        )
        .await
        .expect_err("mining activation below capacitor need must fail");
    let (facts, args) = assert_rejected_wire_facts(
        "dogmaIM",
        "Activate",
        Some(char_id),
        &mine_cap_err,
        CODE_NOT_ENOUGH_CAPACITOR,
        UserErrorKey::NotEnoughEnergy,
    );
    assert!(args
        .iter()
        .any(|(k, v)| k == "effectname" && v == &PyRep::String("Test Miner I".into())));
    assert!(args
        .iter()
        .any(|(k, v)| k == "need" && v == &PyRep::Real(60.0)));
    assert!(args
        .iter()
        .any(|(k, v)| k == "got" && v == &PyRep::Real(12.5)));
    assert_eq!(
        facts,
        &RejectionFacts::NotEnoughCapacitor {
            entity_id: Some(ship_id),
            effect_name: "Test Miner I".into(),
            required_gj: 60.0,
            available_gj: 12.5,
        }
    );
    assert!(
        ctx.systems
            .all_mining_cycles()
            .iter()
            .all(|c| c.ship_id != ship_id),
        "failed mining activation must roll back cycle"
    );

    // 2..4. Direct `sp6_lifecycle::handle_cmd_return_bay` ShipNotInSpace typed-facts checks live in
    // `sp6_lifecycle::disconnect_hold_edges_tests::t3b2_handle_cmd_return_bay_not_in_space_emits_typed_facts`.
}
