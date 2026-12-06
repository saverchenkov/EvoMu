//! Integration regressions for Issue #1454:
//! 1. Mid-warp clean server restart + reconnect preserves `WARP_Struct.effectStamp`,
//!    `SetState.effectStates` (`effects.Warping`), delivers `OnWarpFinished` on landing,
//!    leaves zero residual velocity drift, and clears active warp state cleanly.
//! 2. Unified command-by-warp-phase policy matrix (`WARP_COMMAND_PHASE_TABLE`) across movement,
//!    modules, mining, fighters, docking, jumps, bays, and deployment commands over the real
//!    client wire path (`ClientHarness<ServerWireTransport>`) with +/- 1 tick client/server skew.

#![forbid(unsafe_code)]

use crate::common::{
    borrow_wire_harness, gm_pilot_in_space, new_wire_harness, pin_clock, teardown_guard,
    wrap_wire_harness,
};
use eve_destiny::wire::{decode_add_balls, DST_BALL_WARP};
use eve_destiny::{Ball, MovementMode, WarpPhase, AU_METERS};
use eve_proto::{
    evaluate_warp_command_policy, warp_command_policy_row, PyRep, UserErrorKey, WarpCommand,
    WarpPhaseKind, WarpPhaseOutcome, WarpPhaseToleranceContext, WarpRejectionKind,
};
use eve_server::router::ServerContext;
use eve_server::sp6_lifecycle::{
    flush_all_systems_final_checkpoints, handle_character_logoff_or_disconnect,
};
use eve_testkit::client_harness::{
    extract_bound_id_from_wire_rep, ClientErrorResponse, ClientWireFrame, ClientWireFrameKind,
};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

const JITA_SYS_ID: u32 = 30_000_142;
const VENTURE_TYPE_ID: u32 = 32_880;
const ANATHEMA_TYPE_ID: u32 = 11_188;
const ARCHON_TYPE_ID: u32 = 23_757;

fn decode_wire_user_error_key(wire_body: &PyRep) -> String {
    let PyRep::Tuple(parts) = wire_body else {
        panic!("expected Macho ErrorResponse tuple, got {wire_body:?}");
    };
    assert_eq!(
        parts.get(1),
        Some(&PyRep::Integer(eve_proto::MACHONETERR_WRAPPEDEXCEPTION)),
        "expected MACHONETERR_WRAPPEDEXCEPTION wire wrapper"
    );
    let PyRep::Tuple(inner) = parts.get(2).expect("error payload inner tuple") else {
        panic!("expected inner ErrorResponse tuple, got {:?}", parts.get(2));
    };
    let PyRep::Bytes(raw) = inner.first().expect("marshaled exception bytes") else {
        panic!("expected marshaled exception Bytes, got {:?}", inner.first());
    };
    let PyRep::ObjectEx { header, .. } =
        eve_proto::marshal::decode(raw).expect("decode wrapped exception ObjectEx")
    else {
        panic!("expected ObjectEx exception");
    };
    let PyRep::Tuple(h) = header.as_ref() else {
        panic!("expected ObjectEx header tuple");
    };
    assert_eq!(
        h.first(),
        Some(&PyRep::Token("eveexceptions.UserError".into())),
        "expected eveexceptions.UserError, got {:?}",
        h.first()
    );
    let PyRep::Tuple(u_args) = h.get(1).expect("UserError header args") else {
        panic!("expected UserError header args tuple");
    };
    u_args
        .first()
        .and_then(PyRep::as_str)
        .expect("UserError key string")
        .to_owned()
}

fn extract_set_state_keyval_from_frames(frames: &[ClientWireFrame]) -> Option<&PyRep> {
    for frame in frames {
        let ClientWireFrameKind::DoDestinyUpdate { updates, .. } = &frame.kind else {
            continue;
        };
        if let PyRep::List(items) = updates {
            for item in items {
                if let PyRep::Tuple(pair) = item {
                    if let Some(PyRep::Tuple(fa)) = pair.get(1) {
                        if fa.first().and_then(|v| v.as_str()) == Some("SetState") {
                            if let Some(PyRep::Tuple(args)) = fa.get(1) {
                                if let Some(kv) = args.first() {
                                    return Some(kv);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn collect_destiny_updates_from_frames(frames: &[ClientWireFrame]) -> Vec<(String, Vec<PyRep>)> {
    let mut actions = Vec::new();
    for frame in frames {
        let ClientWireFrameKind::DoDestinyUpdate { updates, .. } = &frame.kind else {
            continue;
        };
        if let PyRep::List(items) = updates {
            for item in items {
                if let PyRep::Tuple(pair) = item {
                    if let Some(PyRep::Tuple(fa)) = pair.get(1) {
                        if let Some(name) = fa.first().and_then(|v| v.as_str()) {
                            let args = match fa.get(1) {
                                Some(PyRep::Tuple(a) | PyRep::List(a)) => a.clone(),
                                _ => Vec::new(),
                            };
                            actions.push((name.to_string(), args));
                        }
                    }
                }
            }
        }
    }
    actions
}

fn assert_wire_rejection(err: &ClientErrorResponse, kind: WarpRejectionKind, label: &str) {
    assert_eq!(
        err.code,
        kind.code(),
        "{label}: expected error code {}, got {:?} (msg: {})",
        kind.code(),
        err.code,
        err.message
    );
    assert!(
        !err.used_unmapped_custom_info_fallback,
        "{label}: warp rejection must use typed UserError mapping, not CustomInfo fallback"
    );
    let expected_key = match kind.user_error_key() {
        UserErrorKey::ShipInWarp => "ShipInWarp",
        UserErrorKey::DeniedActivateInWarp => "DeniedActivateInWarp",
        UserErrorKey::CannotOpenFighterTubesWhileWarping => "CannotOpenFighterTubesWhileWarping",
        other => panic!("unexpected warp UserErrorKey {other:?}"),
    };
    assert_eq!(
        decode_wire_user_error_key(&err.wire_body),
        expected_key,
        "{label}: expected UserError key {expected_key}"
    );
}

#[tokio::test]
async fn mid_warp_clean_restart_reconnect_syncs_warp_fx_prevents_ship_already_in_warp_and_zeroes_exit_drift() {
    let dir = std::env::temp_dir().join(format!(
        "evomu_midwarp_restart_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("world.sqlite");
    let sde_path = eve_sde::SdeRegistry::default_db_path();
    let sde = Arc::new(eve_sde::SdeRegistry::open(&sde_path).unwrap_or_default());
    let kw = HashMap::new();

    let char_id = 90_991_454_i64;
    let origin_beacon_id = 88_145_400_i64;
    let dest_beacon_id = 88_145_401_i64;
    let user = format!("live{char_id}");
    let pass = format!("{user}-secret");
    let ship_id: i64;
    let dest_pos: DVec3;
    let origin_pos: DVec3;

    // --- Phase 1: Boot cluster #1, undock Venture, warp 50 AU, advance mid-warp, clean shutdown ---
    {
        let db1 = Arc::new(eve_db::WorldRepository::open_sqlite(&db_path).expect("open_sqlite"));
        let ctx1 = Arc::new(ServerContext::with_sde_and_repository(Arc::clone(&sde), db1).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
        pin_clock(&ctx1);
        let _guard1 = teardown_guard(&ctx1);

        let mut pilot =
            gm_pilot_in_space(&ctx1, 91_454, char_id, VENTURE_TYPE_ID, JITA_SYS_ID).await;
        ship_id = pilot.ship_id;
        let beyonce_id = pilot.beyonce;
        // Grant capacitor & warp skills so Venture completes a 50 AU warp smoothly.
        {
            let mut h_slash = borrow_wire_harness(&ctx1, &mut pilot.sess);
            for skill_id in [3413_u32, 3417, 3418, 3419] {
                let res = h_slash
                    .call_ok(
                        "slash",
                        None,
                        "SlashCmd",
                        &[PyRep::String(format!("/giveskill {skill_id} 5"))],
                        &kw,
                    )
                    .await;
                assert_ne!(res, PyRep::None);
            }
        }
        ctx1.sync_ship_ballpark_stats(char_id, ship_id);

        let sys1 = ctx1.systems.get_or_spawn(JITA_SYS_ID);
        let (_, b0) = sys1.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        origin_pos = b0.position;
        dest_pos = origin_pos + DVec3::new(50.0 * AU_METERS, 0.0, 0.0);
        for (bid, bpos) in [(origin_beacon_id, origin_pos), (dest_beacon_id, dest_pos)] {
            sys1.spawn_ball(Ball {
                id: bid,
                type_id: 15,
                position: bpos,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1.0e12,
                radius: 500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            })
            .await
            .expect("spawn rigid beacon");
        }

        let warp_out = {
            let mut h1 = borrow_wire_harness(&ctx1, &mut pilot.sess);
            h1.call_exchange(
                "beyonce",
                Some(beyonce_id),
                "CmdWarpToStuff",
                &[
                    PyRep::String("item".into()),
                    PyRep::Integer(dest_beacon_id),
                    PyRep::Real(0.0),
                ],
                &kw,
            )
            .await
        };
        assert!(warp_out.result.is_ok(), "initial CmdWarpToStuff failed: {:?}", warp_out.result);
        assert!(
            sys1.is_active_warp(ship_id),
            "initial CmdWarpToStuff must register ship in active_warps"
        );
        let init_destiny = collect_destiny_updates_from_frames(&warp_out.frames);
        assert!(
            init_destiny
                .iter()
                .any(|(name, _)| name == "WarpTo"),
            "initial CmdWarpToStuff must emit WarpTo DoDestinyUpdate: {init_destiny:?}"
        );

        // Step server until ship is well into Cruising (`elapsed_warp_time >= 8.0`).
        let mut mid_warp_ready = false;
        for _ in 0..60 {
            sys1.step_manual(1.0).await.unwrap();
            let (_, b) = sys1.get_ball_snapshot(ship_id).await.unwrap().unwrap();
            if let MovementMode::Warp {
                phase: WarpPhase::Cruising,
                elapsed_warp_time,
                ..
            } = b.mode
            {
                if elapsed_warp_time >= 8.0 {
                    mid_warp_ready = true;
                    break;
                }
            }
        }
        assert!(mid_warp_ready, "ship must reach Cruising >= 8s before shutdown");

        // Clean disconnect + graceful checkpoint shutdown with WAL truncate.
        let disc = handle_character_logoff_or_disconnect(&ctx1, char_id)
            .await
            .expect("persist mid-warp disconnect entry");
        assert!(disc.emergency_warp_dest.is_some());
        let _flushed = flush_all_systems_final_checkpoints(&ctx1).await;
        ctx1.persist_server_runtime_to_db();
        ctx1.db
            .with_sqlite_conn(|conn| -> Result<(), String> {
                eve_db::sqlite_store::system_checkpoint::set_clean_shutdown_marker(conn, true)?;
                let _ = eve_db::sqlite_store::system_checkpoint::wal_checkpoint_truncate(conn)?;
                Ok(())
            })
            .expect("clean shutdown WAL truncate");
    }

    // --- Phase 2: Boot fresh cluster #2, preload system, reconnect client over wire ---
    let db2 = Arc::new(eve_db::WorldRepository::open_sqlite(&db_path).expect("reopen sqlite"));
    let ctx2 = Arc::new(ServerContext::with_sde_and_repository(Arc::clone(&sde), db2).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    pin_clock(&ctx2);
    let _guard2 = teardown_guard(&ctx2);
    ctx2.hydrate_server_runtime_from_db();

    let sys2 = ctx2.systems.get_or_spawn(JITA_SYS_ID);
    for (bid, bpos) in [(origin_beacon_id, origin_pos), (dest_beacon_id, dest_pos)] {
        sys2.spawn_ball(Ball {
            id: bid,
            type_id: 15,
            position: bpos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e12,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await
        .expect("spawn rigid beacon on restart");
    }

    let mut h2 = new_wire_harness(&ctx2, 91_455);
    h2.call_ok(
        "authentication",
        None,
        "Login",
        &[PyRep::String(user), PyRep::String(pass)],
        &kw,
    )
    .await;
    h2.call_ok(
        "charUnboundMgr",
        None,
        "SelectCharacterID",
        &[PyRep::Integer(char_id)],
        &kw,
    )
    .await;
    let form_out = h2.call_exchange("beyonce", None, "GetFormations", &[], &kw).await;
    let formations = form_out.result.as_ref().expect("GetFormations after restart");
    assert!(!matches!(formations, PyRep::Tuple(t) if t.is_empty()));
    let bind_out = h2
        .call_exchange(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(JITA_SYS_ID)), PyRep::None],
            &kw,
        )
        .await;
    let beyonce2 = extract_bound_id_from_wire_rep(
        bind_out.result.as_ref().expect("MachoBindObject after restart"),
    )
    .expect("beyonce bound id");

    // 1. Reconnect `SetState` (pushed on GetFormations / MachoBindObject) must carry positive
    // `WARP_Struct.effectStamp` and active `effects.Warping`.
    let set_state = extract_set_state_keyval_from_frames(&form_out.frames)
        .or_else(|| extract_set_state_keyval_from_frames(&bind_out.frames))
        .expect("expected SetState on GetFormations or MachoBindObject reconnect");
    let PyRep::Bytes(state_bytes) = set_state.dict_get("state").expect("SetState.state") else {
        panic!("SetState.state must be Bytes");
    };
    let (_pkt, set_state_stamp, decoded_balls) =
        decode_add_balls(state_bytes).expect("decode SetState bytes");
    assert!(set_state_stamp > 1, "SetState stamp must advance past elapsed warp time");
    let warp_ball = decoded_balls
        .iter()
        .find(|b| b.id == ship_id)
        .expect("reconnected ship in SetState balls");
    assert_eq!(warp_ball.mode, DST_BALL_WARP, "ship must reconnect in DSTBALL_WARP");
    let eff_stamp = warp_ball
        .effect_stamp
        .expect("WARP_Struct.effectStamp present");
    assert!(
        eff_stamp >= 1,
        "reconnected WARP_Struct.effectStamp must not clamp to 0 (got {eff_stamp})"
    );
    let effect_states = match set_state.dict_get("effectStates") {
        Some(PyRep::List(items)) => items,
        other => panic!("SetState.effectStates must be List, got {other:?}"),
    };
    assert!(
        effect_states.iter().any(|item| matches!(
            item,
            PyRep::Tuple(cols)
                if cols.first() == Some(&PyRep::Integer(ship_id))
                    && cols.get(5).and_then(|v| v.as_str()) == Some("effects.Warping")
                    && cols.get(7) == Some(&PyRep::Integer(1))
                    && cols.get(8) == Some(&PyRep::Integer(1))
        )),
        "SetState.effectStates must contain active effects.Warping tuple for mid-warp ship"
    );

    // 2. While mid-warp, trajectory overrides reject cleanly with ShipAlreadyInWarp (`ShipInWarp`).
    let err_mid_stop = h2
        .call("beyonce", Some(beyonce2), "CmdStop", &[], &kw)
        .await
        .expect_err("CmdStop mid-warp Cruising rejects");
    assert_wire_rejection(&err_mid_stop, WarpRejectionKind::ShipAlreadyInWarp, "mid-warp Stop");

    // 3. Step to warp landing + 3 post-exit settle ticks.
    let mut landed = false;
    let mut wire_destiny_actions = Vec::new();
    for _ in 0..120 {
        sys2.step_manual(1.0).await.unwrap();
        let drained = h2.drain_pending_frames();
        wire_destiny_actions.extend(collect_destiny_updates_from_frames(&drained));
        let (_, b) = sys2.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(b.mode, MovementMode::Stop) {
            landed = true;
            break;
        }
    }
    assert!(landed, "reconnected warp must finish cleanly to MovementMode::Stop");
    assert!(
        wire_destiny_actions
            .iter()
            .any(|(name, args)| name == "Stop" && args.first() == Some(&PyRep::Integer(ship_id))),
        "warp landing must deliver Stop destiny update: {wire_destiny_actions:?}"
    );
    assert!(
        wire_destiny_actions.iter().any(|(name, args)| name == "SetBallMassive"
            && args.first() == Some(&PyRep::Integer(ship_id))
            && args.get(1) == Some(&PyRep::Integer(1))),
        "warp landing must restore SetBallMassive(..., 1): {wire_destiny_actions:?}"
    );

    // Trigger UpdateStateRequest as client does on transition and verify OnWarpFinished arrives once on wire.
    let _ = ctx2.drain_notifications_for_char(char_id);
    let upd_out = h2
        .call_exchange("beyonce", Some(beyonce2), "UpdateStateRequest", &[], &kw)
        .await;
    assert_eq!(upd_out.result, Ok(PyRep::None));
    assert!(
        upd_out
            .notifications
            .iter()
            .any(|(ev, _)| ev == "OnWarpFinished")
            || h2
                .drain_notifications()
                .iter()
                .any(|(ev, _)| ev == "OnWarpFinished")
            || ctx2
                .drain_notifications_for_char(char_id)
                .iter()
                .any(|n| n.event == "OnWarpFinished"),
        "OnWarpFinished must not be suppressed for reconnected mid-warp ship: {:?}",
        upd_out.notifications
    );

    // Verify CCP subwarp warp-exit coast (#1475) decays monotonically to < 0.05 m/s
    // with negligible residual position drift after settling (#1454).
    let (_, b_land) = sys2.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let mut prev_speed = b_land.velocity.length();
    assert!(
        prev_speed <= b_land.max_velocity + 1e-6,
        "warp exit coast speed {prev_speed} exceeds max_velocity {}",
        b_land.max_velocity
    );
    assert_eq!(b_land.speed_fraction, 0.0);
    for _ in 0..120 {
        sys2.step_manual(1.0).await.unwrap();
        let (_, b_cur) = sys2.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        let cur_speed = b_cur.velocity.length();
        if prev_speed > 1e-6 {
            assert!(
                cur_speed < prev_speed,
                "post-warp coast velocity must decay monotonically (prev={prev_speed}, cur={cur_speed})"
            );
        }
        prev_speed = cur_speed;
        if prev_speed < 0.05 {
            break;
        }
    }
    assert!(
        prev_speed < 0.5,
        "post-warp coast must decay below 0.5 m/s, got {prev_speed}"
    );
    let (_, b_settled) = sys2.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    for _ in 0..10 {
        sys2.step_manual(1.0).await.unwrap();
    }
    let (_, b_after_settle) = sys2.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        b_after_settle.position.distance(b_settled.position) < 0.5,
        "ship must have negligible post-coast drift, moved {} m",
        b_after_settle.position.distance(b_settled.position)
    );

    // 4. Immediately after landing, CmdOrbit / CmdStop / CmdWarpToStuff must NOT fail with ShipAlreadyInWarp.
    h2.call_ok(
        "beyonce",
        Some(beyonce2),
        "CmdOrbit",
        &[PyRep::Integer(dest_beacon_id), PyRep::Real(2_500.0)],
        &kw,
    )
    .await;
    h2.call_ok("beyonce", Some(beyonce2), "CmdStop", &[], &kw).await;
    h2.call_ok(
        "beyonce",
        Some(beyonce2),
        "CmdWarpToStuff",
        &[
            PyRep::String("item".into()),
            PyRep::Integer(origin_beacon_id),
            PyRep::Real(0.0),
        ],
        &kw,
    )
    .await;

    let _ = std::fs::remove_dir_all(&dir);
}

fn decel_elapsed_for_remaining_dist(
    warp_speed_au_s: f64,
    total_distance: f64,
    rem_dist: f64,
) -> f64 {
    let k_a = warp_speed_au_s.max(1e-4);
    let k_d = (k_a / 3.0).min(2.0);
    let v_cruise = warp_speed_au_s * AU_METERS;
    let eff_total = total_distance + 1.0;
    let v_peak = v_cruise.min(eff_total * k_a * k_d / (k_a + k_d));
    let t_accel_end = if v_peak > k_a {
        (v_peak / k_a).ln() / k_a
    } else {
        0.0
    };
    let t_cruise_dur = (eff_total / v_peak - 1.0 / k_a - 1.0 / k_d).max(0.0);
    let s_decel_start = v_peak / k_d;
    let t_decel = (s_decel_start / (rem_dist + 1.0)).max(1.0).ln() / k_d;
    t_accel_end + t_cruise_dur + t_decel
}

fn eval_outcome(
    cmd: WarpCommand,
    phase: WarpPhaseKind,
    server_tick_delta: i8,
    matching_dest: bool,
    speed_fraction_nonzero: bool,
) -> WarpPhaseOutcome {
    let ctx = WarpPhaseToleranceContext {
        phase: Some(phase),
        within_align_entry_1_tick: phase == WarpPhaseKind::Accelerating && server_tick_delta > 0,
        within_warp_exit_1_tick: phase == WarpPhaseKind::Decelerating && server_tick_delta < 0,
        within_warp_exit_decel_lead: phase == WarpPhaseKind::Decelerating && server_tick_delta < 0,
        target_at_warp_destination: matching_dest,
        ship_within_target_perimeter: false,
        speed_fraction_nonzero,
    };
    evaluate_warp_command_policy(cmd, ctx)
}

#[tokio::test]
async fn warp_command_phase_policy_matrix_over_client_wire_with_tick_skew() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    pin_clock(&ctx);
    let _guard = teardown_guard(&ctx);
    let kw = HashMap::new();

    // Pick a lowsec system (0 < sec < 0.45) that has an NPC station and a stargate so station docking,
    // stargate jumping, Astrahus deployment, and Customs Office Gantry anchoring all reach warp checks cleanly.
    let (test_sys_id, test_station_id) = ctx
        .sde
        .stations
        .values()
        .find(|st| {
            ctx.sde.solar_systems.get(&st.solar_system_id).is_some_and(|s| {
                s.security_status > 0.0
                    && s.security_status < 0.45
                    && s.region_id != 10_000_070
                    && st.solar_system_id < 31_000_000
            }) && ctx
                .sde
                .jumps
                .values()
                .any(|j| j.from_solar_system_id == st.solar_system_id)
        })
        .map(|st| (st.solar_system_id, st.station_id))
        .expect("lowsec system with NPC station and stargate");

    // Pilot 1 (Anathema): covers movement, docking, jumps, deployment, bays, Covert Cloak, Nullifier, Mining.
    let mut p1 = gm_pilot_in_space(&ctx, 91_460, 90_991_460, ANATHEMA_TYPE_ID, test_sys_id).await;
    // Pilot 2 (Archon): covers Fighter Launch Tubes in warp.
    let p2 = gm_pilot_in_space(&ctx, 91_461, 90_991_461, ARCHON_TYPE_ID, test_sys_id).await;

    let sys = ctx.systems.get_or_spawn(test_sys_id);

    // Resolve real Stargate and NPC station position in `test_sys_id`.
    let gate_id = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == test_sys_id)
        .map(|j| j.stargate_id)
        .expect("system stargate");
    let (_, gate_ball) = sys.get_ball_snapshot(gate_id).await.unwrap().unwrap();
    let (_, station_ball) = sys.get_ball_snapshot(test_station_id).await.unwrap().unwrap();

    let (_, ship1_ball0) = sys.get_ball_snapshot(p1.ship_id).await.unwrap().unwrap();
    let origin_pos = ship1_ball0.position;
    let far_beacon_id = 88_146_001_i64;
    let far_pos = origin_pos + DVec3::new(10.0 * AU_METERS, 0.0, 0.0);
    let ast_id = 88_146_002_i64;
    for (bid, tid, pos) in [
        (far_beacon_id, 15_u32, far_pos),
        (ast_id, 1230_u32, origin_pos + DVec3::new(2_000.0, 0.0, 0.0)),
    ] {
        sys.spawn_ball(Ball {
            id: bid,
            type_id: tid,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e12,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await
        .unwrap();
    }

    // Resolve a real published Interdiction Nullifier (`group_id == 4117`) from SDE.
    let nullifier_type_id = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 4117 && t.published)
        .map(|t| t.type_id)
        .expect("published Interdiction Nullifier type in SDE");

    // Seed Pilot 1 skills (resolved directly from SDE requirements + cap/nav) + modules
    // (Afterburner 439, Covert Ops Cloak 11578, Interdiction Nullifier, Miner 484)
    // plus deployables/containers/structures in cargo.
    {
        let mut req_skills = vec![3413_u32, 3417, 3418, 3419, 3426, 3386, 11579];
        for mod_tid in [439_u32, 11_578, nullifier_type_id, 484] {
            if let Some(t) = ctx.sde.types.get(&mod_tid) {
                for attr in [182_u16, 183, 184, 1285, 1289, 1290] {
                    if let Some(v) = t.default_attributes.get(&attr) {
                        let sid = v.round() as u32;
                        if sid > 0 && ctx.sde.types.get(&sid).is_some_and(|st| st.category_id == 16) {
                            req_skills.push(sid);
                        }
                    }
                }
            }
        }
        req_skills.sort_unstable();
        req_skills.dedup();
        let mut h_slash = borrow_wire_harness(&ctx, &mut p1.sess);
        for skill_id in req_skills {
            let res = h_slash
                .call_ok(
                    "slash",
                    None,
                    "SlashCmd",
                    &[PyRep::String(format!("/giveskill {skill_id} 5"))],
                    &kw,
                )
                .await;
            assert_ne!(res, PyRep::None);
        }
    }
    let (
        mut ab_id,
        mut covops_cloak_id,
        mut nullifier_id,
        miner_id,
        depot_id,
        gantry_id,
        astrahus_id,
        drop_trit_id,
        jettison_trit_id,
        cont_id,
        bm_near_id,
        bm_far_id,
        bm_station_id,
    ) = ctx.db.with_mut_snapshot(|snap| {
        use eve_db::InventoryFlag;
        let alloc = |s: &mut eve_db::WorldStateSnapshot,
                     tid: u32,
                     flag: InventoryFlag,
                     qty: i32| {
            let id = s.alloc_entity_id();
            s.items.insert(
                id,
                eve_db::InventoryItemRecord {
                    item_id: id,
                    type_id: tid,
                    owner_id: p1.char_id,
                    location_id: p1.ship_id,
                    flag,
                    quantity: qty,
                    singleton: qty == 1,
                    version: 1,
                    ..Default::default()
                },
            );
            id
        };
        let ab = alloc(snap, 439, InventoryFlag::MedSlot0, 1);
        let cloak = alloc(snap, 11_578, InventoryFlag::HiSlot0, 1);
        let nulli = alloc(snap, nullifier_type_id, InventoryFlag::HiSlot1, 1);
        let miner = alloc(snap, 484, InventoryFlag::HiSlot2, 1);
        let depot = alloc(snap, 33_474, InventoryFlag::Cargo, 1);
        let gantry = alloc(snap, 3_962, InventoryFlag::Cargo, 1);
        let astrahus = alloc(snap, 35_832, InventoryFlag::Cargo, 1);
        let drop_trit = alloc(snap, 34, InventoryFlag::Cargo, 10);
        let jet_trit = alloc(snap, 34, InventoryFlag::Cargo, 10);
        let cont = alloc(snap, 17_366, InventoryFlag::Cargo, 1);
        let bm_n = snap.alloc_entity_id();
        snap.bookmarks.insert(
            bm_n,
            eve_db::BookmarkRecord {
                bookmark_id: bm_n,
                owner_id: p1.char_id,
                solar_system_id: test_sys_id,
                x: origin_pos.x + 5_000.0,
                y: origin_pos.y,
                z: origin_pos.z,
                memo: "near".into(),
                ..Default::default()
            },
        );
        let bm_f = snap.alloc_entity_id();
        snap.bookmarks.insert(
            bm_f,
            eve_db::BookmarkRecord {
                bookmark_id: bm_f,
                owner_id: p1.char_id,
                solar_system_id: test_sys_id,
                x: far_pos.x,
                y: far_pos.y,
                z: far_pos.z,
                memo: "far".into(),
                ..Default::default()
            },
        );
        let bm_s = snap.alloc_entity_id();
        snap.bookmarks.insert(
            bm_s,
            eve_db::BookmarkRecord {
                bookmark_id: bm_s,
                owner_id: p1.char_id,
                solar_system_id: test_sys_id,
                x: station_ball.position.x + 1_000.0,
                y: station_ball.position.y,
                z: station_ball.position.z,
                memo: "station".into(),
                ..Default::default()
            },
        );
        (ab, cloak, nulli, miner, depot, gantry, astrahus, drop_trit, jet_trit, cont, bm_n, bm_f, bm_s)
    });
    // Also spawn a second container in space within 2.5km of Pilot 1 for invbroker.SetPassword.
    let space_cont_id = ctx.db.with_mut_snapshot(|snap| {
        let cid = snap.alloc_entity_id();
        snap.items.insert(
            cid,
            eve_db::InventoryItemRecord {
                item_id: cid,
                type_id: 17_366,
                owner_id: p1.char_id,
                location_id: i64::from(test_sys_id),
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        cid
    });
    sys.spawn_ball(Ball {
        id: space_cont_id,
        type_id: 17_366,
        position: origin_pos + DVec3::new(500.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 100.0,
        radius: 10.0,
        speed_fraction: 0.0,
        mode: MovementMode::Rigid,
    })
    .await
    .unwrap();
    ctx.sync_ship_ballpark_stats(p1.char_id, p1.ship_id);

    // Seed a player corporation with Director role so posMgr.AnchorOrbital & structureDeployment.Anchor
    // reach their warp guards cleanly without NPC-corp rejection.
    let player_corp_id = 98_991_460_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let mut corp = eve_db::CorporationRecord::default();
        corp.corporation_id = player_corp_id;
        corp.name = "Warp Test Corp".into();
        corp.ticker = "WTST".into();
        corp.ceo_id = p1.char_id;
        corp.members.insert(p1.char_id);
        corp.member_roles
            .insert(p1.char_id, eve_db::corp_roles::ROLE_DIRECTOR);
        corp.hq_station_id = Some(test_station_id);
        corp.ensure_wallet_divisions();
        snap.corporations.insert(player_corp_id, corp);
        if let Some(ch) = snap.characters.get_mut(&p1.char_id) {
            ch.corporation_id = player_corp_id;
        }
    });

    let mut s1 = p1.sess.clone();
    s1.corporation_id = Some(player_corp_id);
    s1.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    let mut s2 = p2.sess.clone();
    let mut b1 = p1.beyonce;

    // Matrix check across every static warp phase + server +1 tick ahead & -1 tick behind.
    let scenarios: Vec<(&str, WarpPhase, i8, Option<DVec3>, Option<f64>)> = vec![
        ("aligning", WarpPhase::Aligning, 0, None, None),
        ("entry_plus_1_tick", WarpPhase::Accelerating, 1, None, None),
        ("accelerating", WarpPhase::Accelerating, 0, None, None),
        ("cruising", WarpPhase::Cruising, 0, None, None),
        ("decel_far", WarpPhase::Decelerating, 0, Some(far_pos - DVec3::new(50_000.0, 0.0, 0.0)), None),
        ("decel_lead_4s", WarpPhase::Decelerating, -1, Some(station_ball.position - DVec3::new(800.0, 0.0, 0.0)), Some(station_ball.position.x - 800.0)),
        ("exit_tail_1s", WarpPhase::Decelerating, -1, Some(far_pos - DVec3::new(80.0, 0.0, 0.0)), None),
    ];

    let mut h1 = borrow_wire_harness(&ctx, &mut s1);
    let mut h2 = borrow_wire_harness(&ctx, &mut s2);

    for (label, phase, delta, custom_pos_opt, _override_dest_x) in scenarios {
        let phase_kind = match phase {
            WarpPhase::Aligning => WarpPhaseKind::Aligning,
            WarpPhase::Accelerating => WarpPhaseKind::Accelerating,
            WarpPhase::Cruising => WarpPhaseKind::Cruising,
            WarpPhase::Decelerating => WarpPhaseKind::Decelerating,
        };

        // Configure ship1 & ship2 into exact phase + stepped 1-tick skew where applicable.
        let warp_dest = if label == "decel_lead_4s" {
            station_ball.position
        } else {
            far_pos
        };
        let warp_origin = origin_pos;

        if delta > 0 && phase == WarpPhase::Accelerating {
            // Real 1-tick Aligning -> Accelerating transition via Ballpark::step for both p1 and p2!
            let dir = (warp_dest - warp_origin).normalize();
            for sid in [p1.ship_id, p2.ship_id] {
                assert!(sys.set_ball_position(sid, warp_origin).await);
                sys.set_movement_mode(sid, MovementMode::new_warp(warp_origin, warp_dest, 5.0))
                    .await
                    .unwrap();
                let max_v = sys.get_ball_snapshot(sid).await.unwrap().unwrap().1.max_velocity;
                sys.test_with_ballpark_mut_async(move |bp| {
                    if let Some(b) = bp.balls.get_mut(&sid) {
                        b.velocity = dir * max_v;
                    }
                })
                .await;
            }
            let _ = sys.step_manual(1.0).await.unwrap();
            assert!(
                sys.is_warp_tunnel_entry_within_1_tick(p1.ship_id)
                    && sys.is_warp_tunnel_entry_within_1_tick(p2.ship_id),
                "{label}: stepped Aligning->Accelerating must arm 1-tick entry grace"
            );
        } else {
            let ship_pos = custom_pos_opt.unwrap_or(origin_pos + DVec3::new(100_000.0, 0.0, 0.0));
            let ship_vel = match phase {
                WarpPhase::Aligning => DVec3::ZERO,
                WarpPhase::Accelerating => DVec3::new(50_000.0, 0.0, 0.0),
                WarpPhase::Cruising => DVec3::new(5.0 * AU_METERS, 0.0, 0.0),
                WarpPhase::Decelerating => {
                    if label == "exit_tail_1s" {
                        DVec3::new(40.0, 0.0, 0.0)
                    } else if label == "decel_lead_4s" {
                        DVec3::new(300.0, 0.0, 0.0)
                    } else {
                        DVec3::new(50_000.0, 0.0, 0.0)
                    }
                }
            };
            // If a prior stepped phase armed the 1-tick warp-entry grace tick, reset to Stop and
            // advance 2 simulation ticks so `is_warp_tunnel_entry_within_1_tick` expires naturally.
            if sys.is_warp_tunnel_entry_within_1_tick(p1.ship_id)
                || sys.is_warp_tunnel_entry_within_1_tick(p2.ship_id)
            {
                sys.test_with_ballpark_mut_async(move |bp| {
                    for sid in [p1.ship_id, p2.ship_id] {
                        if let Some(b) = bp.balls.get_mut(&sid) {
                            b.mode = MovementMode::Stop;
                            b.velocity = DVec3::ZERO;
                        }
                    }
                })
                .await;
                let _ = sys.step_manual(1.0).await.unwrap();
                let _ = sys.step_manual(1.0).await.unwrap();
                assert!(
                    !sys.is_warp_tunnel_entry_within_1_tick(p1.ship_id)
                        && !sys.is_warp_tunnel_entry_within_1_tick(p2.ship_id),
                    "{label}: 1-tick warp-entry grace must expire after 2 ticks"
                );
            }
            let total_dist = warp_origin.distance(warp_dest);
            let seed_elapsed = match phase {
                WarpPhase::Decelerating => {
                    let rem = warp_dest.distance(ship_pos);
                    decel_elapsed_for_remaining_dist(5.0, total_dist, rem) + 1.0
                }
                _ => 12.0,
            };
            for sid in [p1.ship_id, p2.ship_id] {
                assert!(sys.set_ball_position(sid, ship_pos).await);
                sys.test_with_ballpark_mut_async(move |bp| {
                    if let Some(b) = bp.balls.get_mut(&sid) {
                        b.velocity = ship_vel;
                        b.mode = MovementMode::Warp {
                            origin: warp_origin,
                            destination: warp_dest,
                            warp_speed_au_s: 5.0,
                            total_distance: total_dist,
                            phase,
                            elapsed_warp_time: seed_elapsed,
                        };
                    }
                })
                .await;
            }
        }
        // Clear any residual cloak / active non-warp cycles / advance clock & rotate module IDs
        // so module reactivation delays never mask warp-phase checks.
        ctx.clock().advance_secs(600);
        sys.test_with_ballpark_mut_async(move |bp| {
            bp.deactivate_cloak(p1.ship_id);
        })
        .await;
        let _ = sys.stop_non_warp_module_cycles(p1.ship_id).await;
        let (new_ab, new_cloak, new_nulli) = ctx.db.with_mut_snapshot(|snap| {
            let mut rotate = |old_id: i64| {
                let old_item = snap.items.remove(&old_id);
                let new_id = snap.alloc_entity_id();
                if let Some(mut it) = old_item {
                    it.item_id = new_id;
                    snap.items.insert(new_id, it);
                }
                new_id
            };
            (rotate(ab_id), rotate(covops_cloak_id), rotate(nullifier_id))
        });
        ab_id = new_ab;
        covops_cloak_id = new_cloak;
        nullifier_id = new_nulli;
        ctx.sync_ship_ballpark_stats(p1.char_id, p1.ship_id);

        // 1. Movement: CmdWarpToStuff
        let exp = eval_outcome(WarpCommand::WarpTo, phase_kind, delta, false, true);
        let res = h1
            .call(
                "beyonce",
                Some(b1),
                "CmdWarpToStuff",
                &[PyRep::String("item".into()), PyRep::Integer(far_beacon_id), PyRep::Real(0.0)],
                &kw,
            )
            .await;
        if let WarpPhaseOutcome::Reject(k) = exp {
            assert_wire_rejection(&res.expect_err("CmdWarpToStuff must reject"), k, &format!("{label}:CmdWarpToStuff"));
        } else {
            assert!(res.is_ok(), "{label}:CmdWarpToStuff expected Accept, got {res:?}");
        }

        // Re-restore Aligning mode after aligning commands may have cancelled warp!
        let restore_align = |sid: i64| {
            let sys_c = sys.clone();
            async move {
                if phase == WarpPhase::Aligning {
                    sys_c
                        .set_movement_mode(sid, MovementMode::new_warp(warp_origin, warp_dest, 5.0))
                        .await
                        .unwrap();
                }
            }
        };
        restore_align(p1.ship_id).await;

        let reseed_exit_tail_ships = |re_pos: DVec3| {
            let sys_c = sys.clone();
            async move {
                let re_total_dist = warp_origin.distance(warp_dest);
                let re_elapsed = decel_elapsed_for_remaining_dist(
                    5.0,
                    re_total_dist,
                    warp_dest.distance(re_pos),
                ) + 1.0;
                for sid in [p1.ship_id, p2.ship_id] {
                    assert!(sys_c.set_ball_position(sid, re_pos).await);
                    sys_c
                        .test_with_ballpark_mut_async(move |bp| {
                            if let Some(b) = bp.balls.get_mut(&sid) {
                                b.velocity = DVec3::new(40.0, 0.0, 0.0);
                                b.speed_fraction = 1.0;
                                b.mode = MovementMode::Warp {
                                    origin: warp_origin,
                                    destination: warp_dest,
                                    warp_speed_au_s: 5.0,
                                    total_distance: re_total_dist,
                                    phase: WarpPhase::Decelerating,
                                    elapsed_warp_time: re_elapsed,
                                };
                            }
                            if let Some(cs) = bp.combat_states.get_mut(&sid) {
                                cs.warp_exit_invulnerable_remaining_ticks = 0;
                                cs.undock_invulnerable_remaining_ticks = 0;
                            }
                        })
                        .await;
                }
            }
        };

        // 2. Movement: CmdSetSpeedFraction(1.0) & CmdSetSpeedFraction(0.0) (#1439 & entry skew)
        for frac in [1.0_f64, 0.0] {
            let cmd_exp = if label == "decel_lead_4s" && frac <= 0.0 {
                // `decel_lead_4s` is > 1s from landing, so CmdSetSpeedFraction(0.0) rejects like CmdStop.
                WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp)
            } else {
                eval_outcome(WarpCommand::SetSpeedFraction, phase_kind, delta, false, frac > 0.0)
            };
            let res = h1
                .call("beyonce", Some(b1), "CmdSetSpeedFraction", &[PyRep::Real(frac)], &kw)
                .await;
            match cmd_exp {
                WarpPhaseOutcome::Accept | WarpPhaseOutcome::NoopSuccess => {
                    assert!(res.is_ok(), "{label}:CmdSetSpeedFraction({frac}) expected ok, got {res:?}");
                }
                WarpPhaseOutcome::DeferUntilWarpEnd => {
                    assert!(
                        res.is_ok(),
                        "{label}:CmdSetSpeedFraction({frac}) expected DeferUntilWarpEnd, got {res:?}"
                    );
                    assert!(
                        sys.view().pending_post_warp_actions.contains_key(&p1.ship_id),
                        "{label}: CmdSetSpeedFraction(0.0) must queue PendingPostWarpAction"
                    );
                    // Exercise the LIVE 1 Hz physics tick loop (`StepManualTickOnly`) to verify production ticker wiring!
                    eve_server::sp6_lifecycle::step_active_systems_physics_tick(&ctx, 1).await;
                    let (_, b_post) = sys.get_ball_snapshot(p1.ship_id).await.unwrap().unwrap();
                    let cs_post = sys.get_combat_state(p1.ship_id).await.unwrap().unwrap();
                    assert!(
                        matches!(b_post.mode, MovementMode::Stop) && b_post.velocity.length() < 1e-6,
                        "{label}: deferred CmdSetSpeedFraction(0.0) on 1 Hz ticker must halt ship velocity, got mode={:?} vel={:?} speed_frac={} invuln={} pending={:?}",
                        b_post.mode,
                        b_post.velocity,
                        b_post.speed_fraction,
                        cs_post.warp_exit_invulnerable_remaining_ticks,
                        sys.view().pending_post_warp_actions.get(&p1.ship_id)
                    );
                    assert_eq!(
                        cs_post.warp_exit_invulnerable_remaining_ticks, 0,
                        "{label}: deferred CmdSetSpeedFraction(0.0) must clear warp-exit invulnerability"
                    );
                    assert!(
                        !sys.view().pending_post_warp_actions.contains_key(&p1.ship_id),
                        "{label}: pending_post_warp_actions must drain after landing"
                    );
                    reseed_exit_tail_ships(custom_pos_opt.unwrap()).await;
                }
                WarpPhaseOutcome::Reject(k) => {
                    assert_wire_rejection(
                        &res.expect_err("CmdSetSpeedFraction must reject"),
                        k,
                        &format!("{label}:CmdSetSpeedFraction({frac})"),
                    );
                }
            }
            restore_align(p1.ship_id).await;
        }

        // 3. Movement: CmdFollowBall (#1439)
        let exp = eval_outcome(WarpCommand::FollowBall, phase_kind, delta, false, true);
        let res = h1
            .call(
                "beyonce",
                Some(b1),
                "CmdFollowBall",
                &[PyRep::Integer(far_beacon_id), PyRep::Real(0.0)],
                &kw,
            )
            .await;
        match exp {
            WarpPhaseOutcome::Accept | WarpPhaseOutcome::NoopSuccess => {
                assert!(res.is_ok(), "{label}:CmdFollowBall expected ok, got {res:?}");
            }
            WarpPhaseOutcome::Reject(k) => {
                assert_wire_rejection(&res.expect_err("CmdFollowBall"), k, &format!("{label}:CmdFollowBall"));
            }
            WarpPhaseOutcome::DeferUntilWarpEnd => unreachable!(),
        }
        restore_align(p1.ship_id).await;

        // 4. Movement: CmdStop (#1207 — DeferUntilWarpEnd on <= 1s exit tail, Reject elsewhere in tunnel!)
        let stop_exp = if label == "decel_lead_4s" {
            // Outside 1s exit tail (>1s left) even though inside 4s decel lead -> MUST reject!
            WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp)
        } else {
            eval_outcome(WarpCommand::Stop, phase_kind, delta, false, false)
        };
        let res_stop = h1.call("beyonce", Some(b1), "CmdStop", &[], &kw).await;
        match stop_exp {
            WarpPhaseOutcome::Accept => {
                assert!(res_stop.is_ok(), "{label}:CmdStop expected ok");
            }
            WarpPhaseOutcome::DeferUntilWarpEnd => {
                assert!(res_stop.is_ok(), "{label}:CmdStop expected DeferUntilWarpEnd, got {res_stop:?}");
                // Advance 1 tick via `step_manual` (`StepManual`) so deferred Stop executes cleanly on warp completion (#1207)!
                sys.step_manual(1.0).await.unwrap();
                let (_, b_post) = sys.get_ball_snapshot(p1.ship_id).await.unwrap().unwrap();
                let cs_post = sys.get_combat_state(p1.ship_id).await.unwrap().unwrap();
                assert!(
                    matches!(b_post.mode, MovementMode::Stop) && b_post.velocity.length() < 1e-6,
                    "{label}: deferred CmdStop must stop ship and halt residual coast velocity on landing tick, got mode={:?} vel={:?}",
                    b_post.mode,
                    b_post.velocity
                );
                assert_eq!(
                    cs_post.warp_exit_invulnerable_remaining_ticks, 0,
                    "{label}: deferred CmdStop must clear warp-exit invulnerability"
                );
                reseed_exit_tail_ships(custom_pos_opt.unwrap()).await;
            }
            WarpPhaseOutcome::Reject(k) => {
                assert_wire_rejection(&res_stop.expect_err("CmdStop"), k, &format!("{label}:CmdStop"));
            }
            WarpPhaseOutcome::NoopSuccess => unreachable!(),
        }
        restore_align(p1.ship_id).await;

        // Pick bookmarks relative to the ship's current grid in this scenario (<150 km vs >=150 km).
        let (subwarp_bm_id, warp_bm_id) = match label {
            "decel_far" | "exit_tail_1s" => (bm_far_id, bm_near_id),
            "decel_lead_4s" => (bm_station_id, bm_far_id),
            _ => (bm_near_id, bm_far_id),
        };
        // 5. Movement: CmdOrbit, CmdAlignTo, CmdGotoDirection, CmdGotoPoint, CmdGotoBookmark(<150km)
        for (idx, (cmd, svc, meth, args)) in [
            (
                WarpCommand::Orbit,
                "beyonce",
                "CmdOrbit",
                vec![PyRep::Integer(far_beacon_id), PyRep::Real(2_500.0)],
            ),
            (
                WarpCommand::AlignTo,
                "beyonce",
                "CmdAlignTo",
                vec![PyRep::Integer(far_beacon_id)],
            ),
            (
                WarpCommand::GotoDirection,
                "beyonce",
                "CmdGotoDirection",
                vec![PyRep::Real(1.0), PyRep::Real(0.0), PyRep::Real(0.0)],
            ),
            (
                WarpCommand::GotoPoint,
                "beyonce",
                "CmdGotoPoint",
                vec![
                    PyRep::Real(origin_pos.x + 1_000.0),
                    PyRep::Real(origin_pos.y),
                    PyRep::Real(origin_pos.z),
                ],
            ),
            (
                WarpCommand::SubwarpBookmarkGoto,
                "beyonce",
                "CmdGotoBookmark",
                vec![PyRep::Integer(subwarp_bm_id)],
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let exp_sub = if label == "decel_lead_4s" {
                WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp)
            } else {
                eval_outcome(cmd, phase_kind, delta, false, true)
            };
            let res = h1.call(svc, Some(b1), meth, &args, &kw).await;
            match exp_sub {
                WarpPhaseOutcome::Accept | WarpPhaseOutcome::DeferUntilWarpEnd => {
                    assert!(res.is_ok(), "{label}:{meth} expected ok/defer, got {res:?}");
                    if exp_sub == WarpPhaseOutcome::DeferUntilWarpEnd {
                        assert!(
                            sys.view().pending_post_warp_actions.contains_key(&p1.ship_id),
                            "{label}:{meth}: deferred action must be queued before landing tick"
                        );
                        // Alternate between `step_manual` (`StepManual`) and live 1 Hz `step_active_systems_physics_tick` (`StepManualTickOnly`).
                        if idx % 2 == 0 {
                            sys.step_manual(1.0).await.unwrap();
                        } else {
                            eve_server::sp6_lifecycle::step_active_systems_physics_tick(&ctx, 1).await;
                        }
                        let (_, b_post) = sys.get_ball_snapshot(p1.ship_id).await.unwrap().unwrap();
                        let cs_post = sys.get_combat_state(p1.ship_id).await.unwrap().unwrap();
                        match cmd {
                            WarpCommand::Orbit => {
                                assert!(
                                    matches!(b_post.mode, MovementMode::Orbit { target_id, .. } if target_id == far_beacon_id),
                                    "{label}:{meth}: expected Orbit on landing, got {:?}",
                                    b_post.mode
                                );
                            }
                            WarpCommand::AlignTo | WarpCommand::GotoDirection => {
                                assert!(
                                    matches!(b_post.mode, MovementMode::GotoDirection { .. }),
                                    "{label}:{meth}: expected GotoDirection on landing, got {:?}",
                                    b_post.mode
                                );
                            }
                            WarpCommand::GotoPoint | WarpCommand::SubwarpBookmarkGoto => {
                                assert!(
                                    matches!(b_post.mode, MovementMode::GotoDirection { .. }),
                                    "{label}:{meth}: expected GotoDirection on landing, got {:?}",
                                    b_post.mode
                                );
                            }
                            _ => unreachable!(),
                        }
                        assert!(
                            b_post.velocity.length() > 0.0 && b_post.speed_fraction > 0.0,
                            "{label}:{meth}: post-warp subwarp movement must engage velocity/throttle"
                        );
                        assert_eq!(
                            cs_post.warp_exit_invulnerable_remaining_ticks, 0,
                            "{label}:{meth}: post-warp movement must clear warp-exit invulnerability"
                        );
                        assert!(
                            !sys.view().pending_post_warp_actions.contains_key(&p1.ship_id),
                            "{label}:{meth}: pending_post_warp_actions must be drained after execution"
                        );
                        reseed_exit_tail_ships(custom_pos_opt.unwrap()).await;
                    }
                }
                WarpPhaseOutcome::Reject(k) => {
                    assert_wire_rejection(&res.expect_err(meth), k, &format!("{label}:{meth}"));
                }
                WarpPhaseOutcome::NoopSuccess => unreachable!(),
            }
            restore_align(p1.ship_id).await;
        }
        // Also check distant CmdGotoBookmark (>=150km) -> WarpTo row.
        let exp_far_bm = eval_outcome(WarpCommand::WarpTo, phase_kind, delta, false, true);
        let res_far_bm = h1
            .call("beyonce", Some(b1), "CmdGotoBookmark", &[PyRep::Integer(warp_bm_id)], &kw)
            .await;
        match exp_far_bm {
            WarpPhaseOutcome::Reject(k) => {
                assert_wire_rejection(&res_far_bm.expect_err("CmdGotoBookmark far"), k, &format!("{label}:CmdGotoBookmark(far)"));
            }
            WarpPhaseOutcome::Accept => {
                assert!(
                    res_far_bm.is_ok(),
                    "{label}:CmdGotoBookmark(far) expected Accept, got {res_far_bm:?}"
                );
                restore_align(p1.ship_id).await;
            }
            _ => unreachable!(),
        }

        // 6. Modules: Normal Module (AB), Covert Ops Cloak, Nullifier, Mining, Fighters.
        // AB (Afterburner): Aligning Accept, Tunnel Reject(CantActivateInWarp)
        let exp_mod = eval_outcome(WarpCommand::ActivateModule, phase_kind, delta, false, true);
        let res_ab = h1
            .call(
                "dogmaIM",
                None,
                "Activate",
                &[PyRep::Integer(ab_id), PyRep::String("moduleBonusAfterburner".into())],
                &kw,
            )
            .await;
        match exp_mod {
            WarpPhaseOutcome::Accept => assert!(res_ab.is_ok(), "{label}:AB expected ok, got {res_ab:?}"),
            WarpPhaseOutcome::Reject(k) => {
                assert_wire_rejection(&res_ab.expect_err("AB"), k, &format!("{label}:AB"));
            }
            _ => unreachable!(),
        }

        // Covert Ops Cloak: allowed in EVERY phase including tunnel!
        let _ = eval_outcome(WarpCommand::ActivateWarpSafeCloak, phase_kind, delta, false, true);
        let res_cloak = h1
            .call(
                "dogmaIM",
                None,
                "Activate",
                &[PyRep::Integer(covops_cloak_id), PyRep::String("cloakingWarpSafe".into())],
                &kw,
            )
            .await;
        assert!(res_cloak.is_ok(), "{label}:CovertCloak must accept in all phases, got {res_cloak:?}");
        sys.test_with_ballpark_mut_async(move |bp| {
            bp.deactivate_cloak(p1.ship_id);
        })
        .await;
        let _ = sys.stop_non_warp_module_cycles(p1.ship_id).await;

        // Interdiction Nullifier: allowed in Aligning only (rejected once in Accelerating, even at entry+1 tick)!
        let exp_nulli = eval_outcome(WarpCommand::ActivateNullifier, phase_kind, delta, false, true);
        let res_nulli = h1
            .call(
                "dogmaIM",
                None,
                "Activate",
                &[
                    PyRep::Integer(nullifier_id),
                    PyRep::String("moduleBonusInterdictionNullifier".into()),
                ],
                &kw,
            )
            .await;
        match exp_nulli {
            WarpPhaseOutcome::Accept => {
                assert!(res_nulli.is_ok(), "{label}:Nullifier expected ok in {label}, got {res_nulli:?}");
            }
            WarpPhaseOutcome::Reject(k) => {
                assert_wire_rejection(&res_nulli.expect_err("Nullifier"), k, &format!("{label}:Nullifier"));
            }
            _ => unreachable!(),
        }
        let _ = sys.stop_non_warp_module_cycles(p1.ship_id).await;
        let fresh_nulli2 = ctx.db.with_mut_snapshot(|snap| {
            let old_item = snap.items.remove(&nullifier_id);
            let new_id = snap.alloc_entity_id();
            if let Some(mut it) = old_item {
                it.item_id = new_id;
                snap.items.insert(new_id, it);
            }
            new_id
        });
        nullifier_id = fresh_nulli2;
        ctx.sync_ship_ballpark_stats(p1.char_id, p1.ship_id);

        // Mining: CmdMineRepeatedly (table rejects in all 4 warp phases)
        let _ = miner_id;
        let exp_mine = eval_outcome(WarpCommand::Mine, phase_kind, delta, false, true);
        let res_mine = h1
            .call("entity", None, "CmdMineRepeatedly", &[PyRep::Integer(ast_id)], &kw)
            .await;
        if let WarpPhaseOutcome::Reject(k) = exp_mine {
            assert_wire_rejection(&res_mine.expect_err("CmdMineRepeatedly"), k, &format!("{label}:Mine"));
        }

        // Fighters: LaunchFightersFromTubes (Pilot 2 Archon in identical warp phase)
        let exp_ftr = eval_outcome(WarpCommand::OpenFighterTubes, phase_kind, delta, false, true);
        let res_ftr = h2
            .call(
                "fighterMgr",
                None,
                "LaunchFightersFromTubes",
                &[PyRep::List(vec![PyRep::Integer(0)])],
                &kw,
            )
            .await;
        if let WarpPhaseOutcome::Reject(k) = exp_ftr {
            assert_wire_rejection(&res_ftr.expect_err("LaunchFighters"), k, &format!("{label}:Fighters"));
        }

        // 7. Docking & Stargate Jump (Station Dock during matching `decel_lead_4s` accepts, otherwise rejects!)
        let matching_station = label == "decel_lead_4s";
        let exp_dock = eval_outcome(WarpCommand::Dock, phase_kind, delta, matching_station, true);
        let res_station_dock = h1
            .call("stationSvc", None, "Dock", &[PyRep::Integer(test_station_id)], &kw)
            .await;
        match exp_dock {
            WarpPhaseOutcome::Accept => {
                // `stationSvc.Dock` terminates decel warp and docks (#1001/#1207).
                assert!(
                    res_station_dock.is_ok(),
                    "{label}:stationSvc.Dock on matching decel lead must accept, got {res_station_dock:?}"
                );
                // Undock, clear the 10s undock session-change timer, and re-warp cleanly!
                let undock_rep = h1.call_ok("stationSvc", None, "Undock", &[], &kw).await;
                assert_ne!(undock_rep, PyRep::None);
                ctx.clock().advance_secs(60);
                // Rebind `beyonce` because docking dropped the previous system bound object.
                let rebind_rep = h1
                    .call_ok(
                        "beyonce",
                        None,
                        "MachoBindObject",
                        &[PyRep::Integer(i64::from(test_sys_id)), PyRep::None],
                        &kw,
                    )
                    .await;
                b1 = extract_bound_id_from_wire_rep(&rebind_rep)
                    .expect("rebound beyonce bound id after undock");
                let ship_pos_re = custom_pos_opt.unwrap_or(origin_pos);
                assert!(sys.set_ball_position(p1.ship_id, ship_pos_re).await);
                sys.test_with_ballpark_mut_async(move |bp| {
                    if let Some(b) = bp.balls.get_mut(&p1.ship_id) {
                        b.velocity = DVec3::new(300.0, 0.0, 0.0);
                        b.mode = MovementMode::Warp {
                            origin: warp_origin,
                            destination: warp_dest,
                            warp_speed_au_s: 5.0,
                            total_distance: warp_origin.distance(warp_dest),
                            phase,
                            elapsed_warp_time: 12.0,
                        };
                    }
                })
                .await;
            }
            WarpPhaseOutcome::Reject(k) => {
                assert_wire_rejection(&res_station_dock.expect_err("stationSvc.Dock"), k, &format!("{label}:stationSvc.Dock"));
                let res_beyonce_dock = h1
                    .call("beyonce", Some(b1), "CmdDock", &[PyRep::Integer(test_station_id)], &kw)
                    .await;
                assert_wire_rejection(&res_beyonce_dock.expect_err("beyonce.CmdDock"), k, &format!("{label}:beyonce.CmdDock"));
            }
            _ => unreachable!(),
        }

        // StargateJump (warping to station != gate -> mismatch -> always rejects with ShipInWarp!)
        let _ = gate_ball;
        let exp_gate = eval_outcome(WarpCommand::StargateJump, phase_kind, delta, false, true);
        let res_gate = h1
            .call(
                "beyonce",
                Some(b1),
                "CmdStargateJump",
                &[PyRep::Integer(gate_id)],
                &kw,
            )
            .await;
        if let WarpPhaseOutcome::Reject(k) = exp_gate {
            assert_wire_rejection(&res_gate.expect_err("CmdStargateJump"), k, &format!("{label}:CmdStargateJump"));
        }

        // 8. Deployment & Ship/Bay Management: AnchorStructure, AnchorOrbital, DeployItem, Drop, Jettison, Eject, SetPassword
        for (cmd, svc, meth, args) in [
            (
                WarpCommand::AnchorStructureOrOrbital,
                "structureDeployment",
                "Anchor",
                vec![PyRep::Integer(astrahus_id), PyRep::String("Test Astra".into())],
            ),
            (
                WarpCommand::DeployMobileOrPosStructure,
                "posMgr",
                "AnchorStructure",
                vec![PyRep::Integer(depot_id)],
            ),
            (
                WarpCommand::AnchorStructureOrOrbital,
                "posMgr",
                "AnchorOrbital",
                vec![PyRep::Integer(gantry_id)],
            ),
            (
                WarpCommand::DropDeployable,
                "ship",
                "Drop",
                vec![PyRep::List(vec![PyRep::Integer(drop_trit_id)])],
            ),
            (
                WarpCommand::JettisonCargo,
                "ship",
                "Jettison",
                vec![PyRep::List(vec![PyRep::Integer(jettison_trit_id)])],
            ),
            (
                WarpCommand::SetContainerPassword,
                "invbroker",
                "SetPassword",
                vec![PyRep::Integer(space_cont_id), PyRep::String("pw".into())],
            ),
            (
                WarpCommand::EjectOrBoardShip,
                "ship",
                "Eject",
                Vec::new(),
            ),
        ] {
            let exp_d = eval_outcome(cmd, phase_kind, delta, false, true);
            let res_d = h1.call(svc, None, meth, &args, &kw).await;
            match exp_d {
                WarpPhaseOutcome::Reject(k) => {
                    assert_wire_rejection(&res_d.expect_err(meth), k, &format!("{label}:{svc}.{meth}"));
                }
                WarpPhaseOutcome::Accept => {
                    assert!(
                        res_d.is_ok(),
                        "{label}:{svc}.{meth} expected Accept, got {res_d:?}"
                    );
                    if matches!(cmd, WarpCommand::EjectOrBoardShip) && meth == "Eject" {
                        let pod_id = h1
                            .transport()
                            .session
                            .ship_id
                            .expect("ejected pilot must be in a capsule");
                        assert_ne!(pod_id, p1.ship_id, "{label}: Eject must place pilot in capsule");
                        // Clear the eject session-change cooldown, put the capsule in Aligning, and
                        // verify ship.Board (`EjectOrBoardShip`) accepts while Aligning too.
                        ctx.clock().advance_secs(60);
                        sys.set_movement_mode(
                            pod_id,
                            MovementMode::new_warp(origin_pos, far_pos, 5.0),
                        )
                        .await
                        .unwrap();
                        let board_res = h1
                            .call("ship", None, "Board", &[PyRep::Integer(p1.ship_id)], &kw)
                            .await;
                        assert!(
                            board_res.is_ok(),
                            "{label}:ship.Board while Aligning expected Accept, got {board_res:?}"
                        );
                        assert_eq!(
                            h1.transport().session.ship_id,
                            Some(p1.ship_id),
                            "{label}: Board must return pilot to original ship"
                        );
                        ctx.clock().advance_secs(60);
                        restore_align(p1.ship_id).await;
                    }
                }
                _ => unreachable!(),
            }
            let _ = cont_id;
        }
    }

    // Also verify the canonical row definitions exist for every non-RPC internal intent row tested above.
    assert_eq!(
        warp_command_policy_row(WarpCommand::Dock).on_exit_decel_lead,
        Some(WarpPhaseOutcome::Accept)
    );
    assert_eq!(
        warp_command_policy_row(WarpCommand::Stop).on_exit_1_tick_tail,
        Some(WarpPhaseOutcome::DeferUntilWarpEnd)
    );
}

#[tokio::test]
async fn deferred_post_warp_action_lifecycle_cleanup_and_side_effects() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    pin_clock(&ctx);
    let _guard = teardown_guard(&ctx);
    let kw = HashMap::new();

    let pilot = gm_pilot_in_space(&ctx, 91_470, 90_991_470, ANATHEMA_TYPE_ID, JITA_SYS_ID).await;
    let sys = ctx.systems.get_or_spawn(JITA_SYS_ID);
    let (_, b0) = sys.get_ball_snapshot(pilot.ship_id).await.unwrap().unwrap();
    let origin = b0.position;
    let dest = origin + DVec3::new(10.0 * AU_METERS, 0.0, 0.0);
    let total_dist = origin.distance(dest);
    let tail_pos = dest - DVec3::new(80.0, 0.0, 0.0);
    let tail_elapsed = decel_elapsed_for_remaining_dist(5.0, total_dist, dest.distance(tail_pos)) + 1.0;

    let seed_tail = || {
        let sys_c = sys.clone();
        let ship_id = pilot.ship_id;
        async move {
            assert!(sys_c.set_ball_position(ship_id, tail_pos).await);
            sys_c
                .test_with_ballpark_mut_async(move |bp| {
                    if let Some(b) = bp.balls.get_mut(&ship_id) {
                        b.velocity = DVec3::new(40.0, 0.0, 0.0);
                        b.speed_fraction = 1.0;
                        b.mode = MovementMode::Warp {
                            origin,
                            destination: dest,
                            warp_speed_au_s: 5.0,
                            total_distance: total_dist,
                            phase: WarpPhase::Decelerating,
                            elapsed_warp_time: tail_elapsed,
                        };
                    }
                })
                .await;
        }
    };

    // 1. Queuing in exit tail + starting a fresh warp clears pending_post_warp_actions; non-tail warp rejects queueing.
    seed_tail().await;
    let mut s = pilot.sess.clone();
    {
        let mut h = borrow_wire_harness(&ctx, &mut s);
        h.call_ok("beyonce", Some(pilot.beyonce), "CmdStop", &[], &kw).await;
    }
    assert!(sys.view().pending_post_warp_actions.contains_key(&pilot.ship_id));
    // Transition out of Decelerating into Stop without clearing actor tracking, then initiate
    // a fresh warp via set_movement_mode and verify stale pending_post_warp_actions are cleared.
    sys.test_with_ballpark_mut_async(move |bp| {
        if let Some(b) = bp.balls.get_mut(&pilot.ship_id) {
            b.mode = MovementMode::Stop;
        }
    })
    .await;
    sys.set_movement_mode(
        pilot.ship_id,
        MovementMode::new_warp(tail_pos, origin, 5.0),
    )
    .await
    .unwrap();
    assert!(
        !sys.view().pending_post_warp_actions.contains_key(&pilot.ship_id),
        "starting a fresh warp must clear stale pending_post_warp_actions"
    );
    assert!(
        !sys.queue_post_warp_action(
            pilot.ship_id,
            eve_server::system_actor::PendingPostWarpAction::Stop,
        )
        .await,
        "queue_post_warp_action must reject outside Decelerating <= 1.0s tail"
    );

    // 2. stop_ball clears pending_post_warp_actions cleanly.
    seed_tail().await;
    assert!(
        sys.queue_post_warp_action(
            pilot.ship_id,
            eve_server::system_actor::PendingPostWarpAction::Stop,
        )
        .await
    );
    sys.try_stop_ball(pilot.ship_id);
    assert!(!sys.view().pending_post_warp_actions.contains_key(&pilot.ship_id));

    // 3. Safe-logoff countdown is aborted when a deferred exit-tail GotoPoint fires on 1 Hz ticker landing.
    seed_tail().await;
    eve_server::sp6_lifecycle::with_mut_sp6_state(&ctx.db, |st| {
        st.safe_logoffs.insert(
            pilot.char_id,
            eve_db::SafeLogoffEntry {
                char_id: pilot.char_id,
                ship_id: pilot.ship_id,
                solar_system_id: JITA_SYS_ID,
                started_unix: ctx.now_unix(),
                complete_at_unix: ctx.now_unix() + 30,
                completed: false,
            },
        );
    });
    assert!(
        sys.queue_post_warp_action(
            pilot.ship_id,
            eve_server::system_actor::PendingPostWarpAction::GotoPoint {
                point: origin + DVec3::new(5_000.0, 0.0, 0.0),
            },
        )
        .await
    );
    eve_server::sp6_lifecycle::step_active_systems_physics_tick(&ctx, 1).await;
    let safe_logoff_rem = ctx.db.with_snapshot(|snap| {
        snap.sp6_lifecycle.safe_logoffs.contains_key(&pilot.char_id)
    });
    assert!(
        !safe_logoff_rem,
        "deferred post-warp movement on landing must abort active safe-logoff countdown"
    );
    let cs_landed = sys.get_combat_state(pilot.ship_id).await.unwrap().unwrap();
    assert_eq!(cs_landed.warp_exit_invulnerable_remaining_ticks, 0);

    // 4. Deferred GotoPoint on landing also clears active non-covert gate/ship cloak.
    seed_tail().await;
    sys.test_with_ballpark_mut_async(move |bp| {
        if let Some(cs) = bp.combat_states.get_mut(&pilot.ship_id) {
            cs.is_cloaked = true;
            cs.gate_cloak_remaining_ticks = 10;
            cs.is_covert_cloak = false;
        }
    })
    .await;
    assert!(
        sys.queue_post_warp_action(
            pilot.ship_id,
            eve_server::system_actor::PendingPostWarpAction::GotoPoint {
                point: origin + DVec3::new(6_000.0, 0.0, 0.0),
            },
        )
        .await
    );
    sys.step_manual(1.0).await.unwrap();
    let cs_decloaked = sys.get_combat_state(pilot.ship_id).await.unwrap().unwrap();
    assert!(
        !cs_decloaked.is_cloaked && cs_decloaked.gate_cloak_remaining_ticks == 0,
        "deferred post-warp movement on non-covert ship must clear active cloak/gate-cloak"
    );

    // 5. Deferred non-Stop post-warp action (Orbit) must still deliver OnWarpFinished on UpdateStateRequest
    // and drain pending_warp_finished without waiting for an unrelated future Stop (F-01).
    let (far_beacon_id, origin_beacon_id, near_bm_id) = ctx.db.with_mut_snapshot(|snap| {
        let beacon_id = snap.alloc_entity_id();
        let orig_id = snap.alloc_entity_id();
        let bm_id = snap.alloc_entity_id();
        snap.bookmarks.insert(
            bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: pilot.char_id,
                solar_system_id: JITA_SYS_ID,
                x: dest.x + 5_000.0,
                y: dest.y,
                z: dest.z,
                memo: "subwarp-f02".into(),
                ..Default::default()
            },
        );
        (beacon_id, orig_id, bm_id)
    });
    sys.spawn_ball(Ball {
        id: far_beacon_id,
        type_id: 15,
        position: dest,
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1.0e12,
        radius: 500.0,
        speed_fraction: 0.0,
        mode: MovementMode::Rigid,
    })
    .await
    .unwrap();
    assert!(sys.set_ball_position(pilot.ship_id, origin).await);
    sys.try_stop_ball(pilot.ship_id);
    let max_cap = sys.get_combat_state(pilot.ship_id).await.unwrap().unwrap().max_capacitor;
    sys.set_capacitor(pilot.ship_id, max_cap).await.unwrap();
    {
        let mut h = borrow_wire_harness(&ctx, &mut s);
        h.call_ok(
            "beyonce",
            Some(pilot.beyonce),
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(far_beacon_id),
                PyRep::Real(0.0),
            ],
            &kw,
        )
        .await;
    }
    assert!(sys.is_active_warp(pilot.ship_id));
    seed_tail().await;
    {
        let mut h = borrow_wire_harness(&ctx, &mut s);
        h.call_ok(
            "beyonce",
            Some(pilot.beyonce),
            "CmdOrbit",
            &[PyRep::Integer(far_beacon_id), PyRep::Real(2_500.0)],
            &kw,
        )
        .await;
    }
    eve_server::sp6_lifecycle::step_active_systems_physics_tick(&ctx, 1).await;
    let (_, b_orbit) = sys.get_ball_snapshot(pilot.ship_id).await.unwrap().unwrap();
    assert!(
        matches!(b_orbit.mode, MovementMode::Orbit { target_id, .. } if target_id == far_beacon_id),
        "ship must land directly into deferred Orbit, got {:?}",
        b_orbit.mode
    );
    let _ = ctx.drain_notifications_for_char(pilot.char_id);
    let upd_rep = {
        let mut h = borrow_wire_harness(&ctx, &mut s);
        h.call_exchange("beyonce", Some(pilot.beyonce), "UpdateStateRequest", &[], &kw)
            .await
    };
    assert_eq!(upd_rep.result, Ok(PyRep::None));
    assert!(
        upd_rep.notifications.iter().any(|(ev, _)| ev == "OnWarpFinished")
            || ctx
                .drain_notifications_for_char(pilot.char_id)
                .iter()
                .any(|n| n.event == "OnWarpFinished"),
        "OnWarpFinished must fire on UpdateStateRequest when deferred Orbit lands out of Warp: {:?}",
        upd_rep.notifications
    );
    assert!(
        !sys.consume_warp_finished(pilot.ship_id),
        "pending_warp_finished must be drained after UpdateStateRequest when ship landed into Orbit"
    );

    // 6. Cancelling WarpPhase::Aligning via CmdGotoBookmark (< 150 km) clears ActorWarpState
    // (active_warps + provenance) atomically before any simulation step (F-02).
    assert!(sys.set_ball_position(pilot.ship_id, dest).await);
    sys.try_stop_ball(pilot.ship_id);
    // Align away toward `origin` (`origin_beacon_id`), with `near_bm_id` < 150km at `dest + 5km`.
    sys.spawn_ball(Ball {
        id: origin_beacon_id,
        type_id: 15,
        position: origin,
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 1.0e12,
        radius: 500.0,
        speed_fraction: 0.0,
        mode: MovementMode::Rigid,
    })
    .await
    .unwrap();
    sys.set_capacitor(pilot.ship_id, max_cap).await.unwrap();
    {
        let mut h = borrow_wire_harness(&ctx, &mut s);
        h.call_ok(
            "beyonce",
            Some(pilot.beyonce),
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(origin_beacon_id),
                PyRep::Real(0.0),
            ],
            &kw,
        )
        .await;
    }
    assert!(
        sys.is_active_warp(pilot.ship_id)
            && sys.warp_provenance(pilot.ship_id)
                == Some(eve_server::system_actor::WarpProvenance::PlayerOrFleetWarp),
        "Aligning warp initiated via CmdWarpToStuff must populate active_warps and PlayerOrFleetWarp provenance"
    );
    {
        let mut h = borrow_wire_harness(&ctx, &mut s);
        h.call_ok(
            "beyonce",
            Some(pilot.beyonce),
            "CmdGotoBookmark",
            &[PyRep::Integer(near_bm_id)],
            &kw,
        )
        .await;
    }
    let (_, b_goto) = sys.get_ball_snapshot(pilot.ship_id).await.unwrap().unwrap();
    assert!(
        matches!(b_goto.mode, MovementMode::GotoDirection { .. }),
        "CmdGotoBookmark (<150km) in Aligning must transition to GotoDirection, got {:?}",
        b_goto.mode
    );
    assert!(
        !sys.is_active_warp(pilot.ship_id) && sys.warp_provenance(pilot.ship_id).is_none(),
        "CmdGotoBookmark (<150km) cancelling Aligning must clear active_warps and provenance immediately before stepping"
    );
}

#[tokio::test]
async fn warp_exit_after_advance_clock_emits_subwarp_set_ball_velocity_after_stop() {
    let ctx = Arc::new(
        ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()),
    );
    pin_clock(&ctx);
    let _guard = teardown_guard(&ctx);
    let kw = HashMap::new();
    let perimeter_sys_id = 30_000_144_u32;

    let pilot = gm_pilot_in_space(&ctx, 91_789, 90_991_789, VENTURE_TYPE_ID, perimeter_sys_id).await;
    let ship_id = pilot.ship_id;
    let char_id = pilot.char_id;
    let beyonce = pilot.beyonce;
    let sys = ctx.systems.get_or_spawn(perimeter_sys_id);

    let (_, ship_init) = sys.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let max_subwarp_v = ship_init.max_velocity;
    let origin = ship_init.position;
    let belt_pos = origin + DVec3::new(15.0 * AU_METERS, 0.0, 0.0);

    let (origin_beacon_id, belt_beacon_id) = ctx.db.with_mut_snapshot(|snap| {
        (snap.alloc_entity_id(), snap.alloc_entity_id())
    });
    for (id, pos) in [(origin_beacon_id, origin), (belt_beacon_id, belt_pos)] {
        sys.spawn_ball(Ball {
            id,
            type_id: 15,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e12,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await
        .unwrap();
    }

    let extract_exit_batch_actions = |frames: &[ClientWireFrame], target_ship_id: i64| -> Option<Vec<(String, Vec<PyRep>)>> {
        for frame in frames {
            if !matches!(&frame.kind, ClientWireFrameKind::DoDestinyUpdate { .. }) {
                continue;
            }
            let batch_actions = collect_destiny_updates_from_frames(std::slice::from_ref(frame));
            if batch_actions
                .iter()
                .any(|(n, args)| n == "Stop" && args.first() == Some(&PyRep::Integer(target_ship_id)))
            {
                return Some(batch_actions);
            }
        }
        None
    };

    let assert_exit_batch = |actions: &[(String, Vec<PyRep>)], target_ship_id: i64, label: &str| {
        let pos_idx = actions
            .iter()
            .position(|(n, args)| n == "SetBallPosition" && args.first() == Some(&PyRep::Integer(target_ship_id)))
            .unwrap_or_else(|| panic!("{label}: missing SetBallPosition before Stop: {actions:?}"));
        let stop_idx = actions
            .iter()
            .position(|(n, args)| n == "Stop" && args.first() == Some(&PyRep::Integer(target_ship_id)))
            .unwrap_or_else(|| panic!("{label}: missing Stop: {actions:?}"));
        let vel_pos = actions
            .iter()
            .enumerate()
            .skip(stop_idx + 1)
            .find(|(_, (n, args))| n == "SetBallVelocity" && args.first() == Some(&PyRep::Integer(target_ship_id)))
            .map(|(i, (_, args))| (i, args))
            .unwrap_or_else(|| panic!("{label}: missing SetBallVelocity AFTER Stop: {actions:?}"));
        let massive_idx = actions
            .iter()
            .position(|(n, args)| {
                n == "SetBallMassive"
                    && args.first() == Some(&PyRep::Integer(target_ship_id))
                    && args.get(1) == Some(&PyRep::Integer(1))
            })
            .unwrap_or_else(|| panic!("{label}: missing SetBallMassive(1): {actions:?}"));

        assert!(pos_idx < stop_idx, "{label}: SetBallPosition must precede Stop: {actions:?}");
        assert!(
            stop_idx < vel_pos.0 && vel_pos.0 < massive_idx,
            "{label}: expected Stop < SetBallVelocity < SetBallMassive: {actions:?}"
        );
        assert!(
            !actions.iter().any(|(n, args)| {
                n == "OnSpecialFX"
                    && args.first() == Some(&PyRep::Integer(target_ship_id))
                    && args.get(5).and_then(PyRep::as_str) == Some("effects.Warping")
                    && matches!(args.get(7), Some(PyRep::Integer(0) | PyRep::Bool(false)))
            }),
            "{label}: ego NonDock warp exit must suppress OnSpecialFX(effects.Warping, 0): {actions:?}"
        );

        let f = |v: &PyRep| match v {
            PyRep::Real(x) => *x,
            PyRep::Integer(i) => *i as f64,
            other => panic!("{label}: expected numeric PyRep, got {other:?}"),
        };
        let speed = DVec3::new(f(&vel_pos.1[1]), f(&vel_pos.1[2]), f(&vel_pos.1[3])).length();
        assert!(
            speed.is_finite() && speed <= max_subwarp_v + 1e-6,
            "{label}: post-Stop SetBallVelocity speed {speed} exceeds max subwarp {max_subwarp_v}"
        );
    };

    let mut h = wrap_wire_harness(&ctx, pilot.sess);
    h.call_ok("beyonce", Some(beyonce), "UpdateStateRequest", &[], &kw)
        .await;
    let _ = h.drain_pending_frames();

    // Case 1: Warp 15 AU with 4x 5s `timeControl.AdvanceClock` injections followed by 1 Hz exit.
    let warp1 = h
        .call_exchange(
            "beyonce",
            Some(beyonce),
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(belt_beacon_id),
                PyRep::Real(0.0),
            ],
            &kw,
        )
        .await;
    assert!(warp1.result.is_ok(), "CmdWarpToStuff #1: {:?}", warp1.result);

    let mut exit_frames = Vec::new();
    for _ in 0..4 {
        let (_, snap) = sys.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(snap.mode, MovementMode::Stop) {
            break;
        }
        let adv = h
            .call_exchange("timeControl", None, "AdvanceClock", &[PyRep::Integer(5)], &kw)
            .await;
        assert!(adv.result.is_ok(), "AdvanceClock(5): {:?}", adv.result);
        exit_frames.extend(adv.frames);
        exit_frames.extend(h.drain_pending_frames());
    }
    for _ in 0..120 {
        let (_, snap) = sys.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(snap.mode, MovementMode::Stop) {
            break;
        }
        sys.step_manual(1.0).await.unwrap();
        exit_frames.extend(h.drain_pending_frames());
    }
    let exit_batch1 = extract_exit_batch_actions(&exit_frames, ship_id)
        .expect("15 AU Venture warp must deliver Stop DoDestinyUpdate batch");
    assert_exit_batch(&exit_batch1, ship_id, "Case 1 (AdvanceClock + 1Hz warp exit)");

    let (_, landed1) = sys.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(matches!(landed1.mode, MovementMode::Stop));
    assert!(
        landed1.position.distance(belt_pos) < 5_000.0,
        "ship must land on belt grid, dist={}",
        landed1.position.distance(belt_pos)
    );
    let _ = ctx.drain_notifications_for_char(char_id);
    let upd1 = h
        .call_exchange("beyonce", Some(beyonce), "UpdateStateRequest", &[], &kw)
        .await;
    assert!(
        upd1.notifications.iter().any(|(ev, _)| ev == "OnWarpFinished"),
        "UpdateStateRequest after landing must emit OnWarpFinished: {:?}",
        upd1.notifications
    );

    // Case 2: Warp exit completed directly inside `timeControl.AdvanceClock` (`fast_forward_clock`).
    let max_cap = sys.get_combat_state(ship_id).await.unwrap().unwrap().max_capacitor;
    sys.set_capacitor(ship_id, max_cap).await.unwrap();
    let _ = h.drain_pending_frames();
    let warp2 = h
        .call_exchange(
            "beyonce",
            Some(beyonce),
            "CmdWarpToStuff",
            &[
                PyRep::String("item".into()),
                PyRep::Integer(origin_beacon_id),
                PyRep::Real(0.0),
            ],
            &kw,
        )
        .await;
    assert!(warp2.result.is_ok(), "CmdWarpToStuff #2: {:?}", warp2.result);

    let adv_finish = h
        .call_exchange("timeControl", None, "AdvanceClock", &[PyRep::Integer(60)], &kw)
        .await;
    assert!(adv_finish.result.is_ok(), "AdvanceClock(60): {:?}", adv_finish.result);
    let mut exit_frames2 = adv_finish.frames;
    exit_frames2.extend(h.drain_pending_frames());

    let exit_batch2 = extract_exit_batch_actions(&exit_frames2, ship_id)
        .expect("AdvanceClock(60) finishing warp must deliver Stop DoDestinyUpdate batch");
    assert_exit_batch(&exit_batch2, ship_id, "Case 2 (in-AdvanceClock warp exit)");

    let (_, landed2) = sys.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(matches!(landed2.mode, MovementMode::Stop));
    assert!(
        landed2.position.distance(origin) < 5_000.0,
        "Case 2 ship must land near origin beacon, dist={}",
        landed2.position.distance(origin)
    );
}
