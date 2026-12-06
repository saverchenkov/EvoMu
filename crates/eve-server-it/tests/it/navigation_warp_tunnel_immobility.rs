//! Adversarial integration tests for warp-tunnel navigation immutability, pre-warp alignment
//! cancellation, warp disruption bubble capture integrity, and sub-warp velocity clamping.

#![forbid(unsafe_code)]

use crate::common;
use eve_destiny::{Ball, DestinyEvent, MovementMode, WarpBubble, WarpPhase, AU_METERS};
use eve_proto::PyRep;
use eve_server::router::ServerContext;
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

async fn spawn_beacon(
    handle: &eve_server::system_actor::SystemHandle,
    beacon_id: i64,
    pos: DVec3,
) {
    handle
        .spawn_ball(Ball {
            id: beacon_id,
            type_id: 15,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e12,
            radius: 1_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await
        .expect("spawn rigid beacon");
}

#[tokio::test]
async fn aligning_warp_cancellation_cleans_active_warps_and_restores_massive_state() {
    // parity: feat:navigation.align-to, feat:navigation.stop-ship, feat:navigation.goto-point, destiny:GotoPoint, rpc:beyonce.CmdWarpToStuff, rpc:beyonce.CmdStop, rpc:beyonce.CmdSetSpeedFraction
    eve_testkit::attest(&[
        "feat:navigation.align-to",
        "feat:navigation.stop-ship",
        "feat:navigation.goto-point",
        "destiny:GotoPoint",
    ]);

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    let sys_id = 30_000_142_u32;
    let pilot = common::gm_pilot_in_space(&ctx, 7101, 91_810_001, 587, sys_id).await;
    let mut sess = pilot.sess.clone();
    let ship_id = pilot.ship_id;
    let beyonce_id = pilot.beyonce;
    let handle = ctx.systems.get_or_spawn(sys_id);

    // Spawn an observer ball on the same grid to inspect emitted SetBallMassive events,
    // and a distant beacon 5 AU away along +Y (orthogonal to initial velocity so ship stays Aligning on tick 1).
    let (_, ship_ball0) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let observer_id = 88_910_001_i64;
    handle
        .spawn_ball(Ball {
            id: observer_id,
            type_id: 587,
            position: ship_ball0.position + DVec3::new(1_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 2.5,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await
        .unwrap();
    let dest_beacon_id = 88_910_002_i64;
    let dest_pos = ship_ball0.position + DVec3::new(0.0, 5.0 * AU_METERS, 0.0);
    spawn_beacon(&handle, dest_beacon_id, dest_pos).await;

    // 1. Initiate warp and verify ship enters WarpPhase::Aligning and registers in ctx.active_warps.
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(dest_beacon_id)],
        &kw,
        None,
    )
    .await
    .expect("CmdWarpToStuff");
    assert!(
        handle.is_active_warp(ship_id),
        "Active warp registry must track aligning ship"
    );

    // Step 0.5s so the ship is mid-alignment (< 75% max speed) and still in WarpPhase::Aligning.
    handle.step_manual(0.5).await.expect("step 0.5s align");
    let (_, aligning_ball) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let v_align = aligning_ball.velocity.length();
    assert!(v_align > 0.0 && v_align < 0.75 * aligning_ball.max_velocity);
    assert!(
        matches!(
            aligning_ball.mode,
            MovementMode::Warp {
                phase: WarpPhase::Aligning,
                ..
            }
        ),
        "Expected WarpPhase::Aligning, got {:?}",
        aligning_ball.mode
    );
    handle
        .test_with_ballpark_mut_async(move |bp| {
            let _ = bp.drain_observer_events(observer_id);
        })
        .await;

    // 2. Cancel pre-warp alignment via CmdStop -> succeeds, removes active_warps entry, restores mass, stays on origin grid.
    ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &kw, None)
        .await
        .expect("CmdStop must cancel WarpPhase::Aligning");
    assert!(
        !handle.is_active_warp(ship_id),
        "Cancelling WarpPhase::Aligning via CmdStop must remove ship from system active_warps"
    );
    let obs_events = handle
        .test_with_ballpark_mut_async(move |bp| bp.drain_observer_events(observer_id))
        .await;
    assert!(
        obs_events.iter().any(|ev| matches!(
            ev,
            DestinyEvent::SetBallMassive {
                ball_id,
                is_massive: true
            } if *ball_id == ship_id
        )),
        "Cancelling Aligning warp must restore SetBallMassive(true)"
    );

    // Step 10s to confirm ship never enters warp after cancellation and stays sub-warp on origin grid.
    for _ in 0..10 {
        handle.step_manual(1.0).await.unwrap();
    }
    let (_, stopped_ball) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(stopped_ball.mode, MovementMode::Stop);
    assert!(stopped_ball.velocity.length() < v_align * 0.25);
    assert!((stopped_ball.position - ship_ball0.position).length() < 5_000.0);

    // 3. Re-initiate warp and verify CmdGotoPoint and CmdSetSpeedFraction(0.5) also cleanly cancel Aligning warp.
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(dest_beacon_id)],
        &kw,
        None,
    )
    .await
    .unwrap();
    assert!(handle.is_active_warp(ship_id));
    handle
        .test_with_ballpark_mut_async(move |bp| {
            let _ = bp.drain_observer_events(observer_id);
        })
        .await;
    let goto_target = DVec3::new(
        ship_ball0.position.x + 10_000.0,
        ship_ball0.position.y,
        ship_ball0.position.z,
    );
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdGotoPoint",
        &[
            PyRep::Real(goto_target.x),
            PyRep::Real(goto_target.y),
            PyRep::Real(goto_target.z),
        ],
        &kw,
        None,
    )
    .await
    .expect("CmdGotoPoint must cancel Aligning warp");
    assert!(!handle.is_active_warp(ship_id));
    let goto_events = handle
        .test_with_ballpark_mut_async(move |bp| bp.drain_observer_events(observer_id))
        .await;
    assert!(
        goto_events.iter().any(|ev| matches!(
            ev,
            DestinyEvent::GotoPoint { ball_id, .. } if *ball_id == ship_id
        )),
        "CmdGotoPoint must emit DestinyEvent::GotoPoint"
    );
    let (_, goto_ball) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(matches!(goto_ball.mode, MovementMode::GotoDirection { .. }));

    ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &kw, None)
        .await
        .unwrap();
    for _ in 0..10 {
        handle.step_manual(1.0).await.unwrap();
    }
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(dest_beacon_id)],
        &kw,
        None,
    )
    .await
    .unwrap();
    assert!(handle.is_active_warp(ship_id));
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdSetSpeedFraction",
        &[PyRep::Real(0.25)],
        &kw,
        None,
    )
    .await
    .expect("CmdSetSpeedFraction(<0.75) must cancel Aligning warp");
    assert!(!handle.is_active_warp(ship_id));

    // 4. Verify align formula: align_time = ln(4)*inertia*mass/1e6 enters warp at >= 75% velocity.
    ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &kw, None)
        .await
        .unwrap();
    for _ in 0..15 {
        handle.step_manual(1.0).await.unwrap();
    }
    let (_, rest_ball) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let align_secs = 4.0_f64.ln() * rest_ball.inertia * rest_ball.mass / 1.0e6;
    let align_ticks = align_secs.ceil().max(1.0) as usize;
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(dest_beacon_id)],
        &kw,
        None,
    )
    .await
    .unwrap();
    for _ in 0..align_ticks {
        handle.step_manual(1.0).await.unwrap();
    }
    let (_, aligned_ball) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        aligned_ball.velocity.length() >= 0.75 * aligned_ball.max_velocity - 0.5,
        "Ship must reach >= 75% max velocity by ceil(ln(4)*inertia*mass/1e6)={align_ticks}s"
    );
    handle.step_manual(1.0).await.unwrap();
    let (_, warped_ball) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        matches!(
            warped_ball.mode,
            MovementMode::Warp {
                phase: WarpPhase::Accelerating | WarpPhase::Cruising,
                ..
            }
        ),
        "Ship must enter warp after reaching 75% velocity, got {:?}",
        warped_ball.mode
    );
}

#[tokio::test]
async fn active_warp_tunnel_rejects_all_subwarp_rpcs_and_prevents_slingshot_past_bubble() {
    // parity: feat:modules.interdiction-sphere, feat:navigation.goto-point, destiny:GotoPoint, rpc:beyonce.CmdWarpToStuff, rpc:beyonce.CmdStop, rpc:beyonce.CmdGotoDirection, rpc:beyonce.CmdSteerDirection, rpc:beyonce.CmdSetSpeedFraction, rpc:beyonce.CmdOrbit, rpc:beyonce.CmdFollowBall, rpc:beyonce.CmdAlignTo
    eve_testkit::attest(&[
        "feat:modules.interdiction-sphere",
        "feat:navigation.goto-point",
        "destiny:GotoPoint",
    ]);

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    // Use null-sec system (FD-MLJ: 30_003_307) with a warp disruption bubble on the destination beacon.
    let sys_id = 30_003_307_u32;
    let pilot = common::gm_pilot_in_space(&ctx, 7201, 91_810_002, 587, sys_id).await;
    let mut sess = pilot.sess.clone();
    let ship_id = pilot.ship_id;
    let beyonce_id = pilot.beyonce;
    let handle = ctx.systems.get_or_spawn(sys_id);

    let origin = DVec3::ZERO;
    handle.set_ball_position(ship_id, origin).await;

    let origin_target_id = 88_920_001_i64;
    let dest_gate_id = 88_920_002_i64;
    let bubble_id = 88_920_003_i64;
    let gate_pos = DVec3::new(15.0 * AU_METERS, 0.0, 0.0);
    let bubble_radius = 20_000.0;
    spawn_beacon(&handle, origin_target_id, DVec3::new(2_500.0, 0.0, 0.0)).await;
    spawn_beacon(&handle, dest_gate_id, gate_pos).await;

    // Anchor a 20 km warp disruption bubble centered on the destination gate so an un-nullified
    // warp MUST be caught at gate_pos.x - 20_000 m and never bypass it via mid-warp steering.
    handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.warp_bubble_mgr
                .add_bubble(WarpBubble::new(bubble_id, gate_pos, bubble_radius));
        })
        .await;

    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(dest_gate_id)],
        &kw,
        None,
    )
    .await
    .expect("CmdWarpToStuff toward bubbled gate");

    // Step until ship enters WarpPhase::Accelerating, then test rejection; step further into WarpPhase::Cruising at multi-AU/s!
    let mut saw_accelerating = false;
    let mut saw_cruising = false;
    for _ in 0..40 {
        handle.step_manual(0.5).await.unwrap();
        let (_, b) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        let MovementMode::Warp { phase, .. } = b.mode else {
            break;
        };
        if phase == WarpPhase::Accelerating && !saw_accelerating {
            saw_accelerating = true;
            let stop_err = ctx
                .dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &kw, None)
                .await
                .expect_err("CmdStop must fail in WarpPhase::Accelerating");
            assert_eq!(stop_err.code, "ShipAlreadyInWarp");
        }
        if phase == WarpPhase::Cruising && b.velocity.length() > 1.0 * AU_METERS {
            saw_cruising = true;
            break;
        }
    }
    assert!(saw_cruising, "Ship must reach multi-AU/s WarpPhase::Cruising");

    // Issue EVERY sub-warp navigation RPC while cruising at multi-AU/s -> ALL must reject with ShipAlreadyInWarp!
    let expected_code = "ShipAlreadyInWarp";
    for (rpc_name, res) in [
        (
            "CmdStop",
            ctx.dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &kw, None).await,
        ),
        (
            "CmdGotoDirection",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdGotoDirection",
                &[PyRep::Real(0.0), PyRep::Real(1.0), PyRep::Real(0.0)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdSteerDirection",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdSteerDirection",
                &[PyRep::Real(0.0), PyRep::Real(0.0), PyRep::Real(1.0)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdGotoPoint",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdGotoPoint",
                &[PyRep::Real(0.0), PyRep::Real(1.0e8), PyRep::Real(0.0)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdSetSpeedFraction(0.1)",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdSetSpeedFraction",
                &[PyRep::Real(0.1)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdSetSpeedFraction(0.0)",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdSetSpeedFraction",
                &[PyRep::Real(0.0)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdOrbit",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdOrbit",
                &[PyRep::Integer(origin_target_id), PyRep::Real(2_500.0)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdFollowBall",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdFollowBall",
                &[PyRep::Integer(origin_target_id), PyRep::Real(1_000.0)],
                &kw,
                None,
            )
            .await,
        ),
        (
            "CmdAlignTo",
            ctx.dispatch_rpc(
                &mut sess,
                "beyonce",
                Some(beyonce_id),
                "CmdAlignTo",
                &[PyRep::Integer(origin_target_id)],
                &kw,
                None,
            )
            .await,
        ),
    ] {
        let err = res.expect_err(&format!("{rpc_name} must fail mid-warp"));
        assert_eq!(err.code, expected_code, "{rpc_name} got {err:?}");
    }

    // Verify ship is STILL in MovementMode::Warp (never dropped into sub-warp at multi-AU/s)
    // and step until warp completes at the bubble edge!
    let (_, still_warping) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert!(
        matches!(still_warping.mode, MovementMode::Warp { .. }),
        "Ship must remain in MovementMode::Warp after rejected mid-warp steering RPCs"
    );

    for _ in 0..80 {
        handle.step_manual(1.0).await.unwrap();
        let (_, b) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if b.mode == MovementMode::Stop {
            break;
        }
    }

    let (_, landed) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(landed.mode, MovementMode::Stop, "Ship must complete warp to Stop");
    assert!(
        landed.velocity.length() <= landed.max_velocity + 1e-6,
        "Landed ship velocity ({} m/s) must never exceed sub-warp max_velocity ({} m/s)",
        landed.velocity.length(),
        landed.max_velocity
    );
    let expected_catch_x = gate_pos.x - bubble_radius;
    assert!(
        (landed.position.x - expected_catch_x).abs() < 2_500.0 && landed.position.y.abs() < 100.0,
        "Ship must land caught at destination bubble edge ({expected_catch_x}), got {:?}",
        landed.position
    );
}

#[tokio::test]
async fn venture_jita_to_maurasi_gate_cloak_break_52au_warp_and_next_jump() {
    eve_testkit::attest(&[
        "feat:navigation.jump-cloak-immunities",
        "feat:navigation.warp-drive",
        "rpc:beyonce.CmdStargateJump",
        "rpc:beyonce.CmdWarpToStuff",
    ]);

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    let jita_sys = 30_000_142_u32;
    let maurasi_sys = 30_000_140_u32;
    // Venture (32880) pilot starting in Jita
    let pilot = common::gm_pilot_in_space(&ctx, 7301, 91_820_001, 32880, jita_sys).await;
    let char_id = pilot.char_id;
    let mut sess = pilot.sess.clone();
    let ship_id = pilot.ship_id;
    let jita_beyonce = pilot.beyonce;
    let jita_handle = ctx.systems.get_or_spawn(jita_sys);

    let jita_gate = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == jita_sys && j.to_solar_system_id == maurasi_sys)
        .or_else(|| ctx.sde.jumps.values().find(|j| j.from_solar_system_id == jita_sys))
        .cloned()
        .expect("Jita stargate in SDE");
    let dest_sys = jita_gate.to_solar_system_id;
    let return_gate = ctx
        .sde
        .jumps
        .values()
        .find(|j| j.from_solar_system_id == dest_sys && j.to_solar_system_id == jita_sys)
        .or_else(|| ctx.sde.jumps.values().find(|j| j.from_solar_system_id == dest_sys))
        .cloned()
        .expect("Return stargate in SDE");

    jita_handle
        .set_ball_position(ship_id, jita_gate.position + DVec3::new(1_000.0, 0.0, 0.0))
        .await;

    let jump_res = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(jita_beyonce),
            "CmdStargateJump",
            &[PyRep::Integer(jita_gate.stargate_id)],
            &kw,
            None,
        )
        .await
        .expect("Jita -> Maurasi CmdStargateJump must succeed");
    let PyRep::KeyVal(jkv) = jump_res else {
        panic!("expected KeyVal from CmdStargateJump");
    };
    assert_eq!(jkv.get("solarSystemID").and_then(|v| v.as_i64()), Some(i64::from(dest_sys)));
    let maurasi_beyonce = jkv.get("beyonceBoundID").and_then(|v| v.as_i64()).unwrap() as u64;

    let dest_handle = ctx.systems.get_or_spawn(dest_sys);
    let jumped_cs = dest_handle.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(jumped_cs.is_cloaked, "ship must start gate-cloaked after jump");
    assert_eq!(jumped_cs.gate_cloak_remaining_ticks, 60);

    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = dest_handle.drain_observer_updates(ship_id).await;

    let (_, arrival_ball) = dest_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    let far_beacon_id = 88_930_001_i64;
    spawn_beacon(&dest_handle, far_beacon_id, arrival_ball.position + DVec3::new(52.0 * AU_METERS, 0.0, 0.0)).await;

    // Initiating a 52 AU warp breaks gate cloak and sends UncloakBall + effects.Uncloak
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(maurasi_beyonce),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(far_beacon_id)],
        &kw,
        None,
    )
    .await
    .expect("52 AU CmdWarpToStuff must succeed while gate-cloaked");

    let decloaked_cs = dest_handle.get_combat_state(ship_id).await.unwrap().unwrap();
    assert!(!decloaked_cs.is_cloaked, "CmdWarpToStuff must break gate cloak");

    // Drain the Destiny stream queued on the system actor before stepping — raw_updates is natively V24
    let (_tick, _evs, raw_updates) = dest_handle
        .drain_observer_updates(ship_id)
        .await
        .expect("drain observer updates");
    let mut saw_uncloak_ball = false;
    let mut saw_fx_uncloak = false;
    if let PyRep::List(updates) = &raw_updates {
        for entry in updates {
            let PyRep::Tuple(outer) = entry else { continue };
            let Some(PyRep::Tuple(inner)) = outer.get(1) else { continue };
            let Some(fname) = inner[0].as_str() else { continue };
            let Some(PyRep::Tuple(fargs)) = inner.get(1) else { continue };
            if fname == "UncloakBall" && fargs.first().and_then(|v| v.as_i64()) == Some(ship_id) {
                saw_uncloak_ball = true;
            } else if fname == "OnSpecialFX"
                && fargs.first().and_then(|v| v.as_i64()) == Some(ship_id)
                && fargs.get(5).and_then(|v| v.as_str()) == Some("effects.Uncloak")
                && fargs.get(7).and_then(|v| v.as_i64()) == Some(1)
                && fargs.get(8).and_then(|v| v.as_i64()) == Some(0)
                && fargs.get(9).and_then(|v| v.as_i64()) == Some(6000)
                && fargs.get(10).and_then(|v| v.as_i64()) == Some(1)
            {
                saw_fx_uncloak = true;
            }
        }
    }
    assert!(saw_uncloak_ball, "V24 client must receive UncloakBall({ship_id}) when gate cloak breaks");
    assert!(saw_fx_uncloak, "V24 client must receive OnSpecialFX(effects.Uncloak, start=1, active=0, duration=6000, repeat=1)");

    let mut entered_warp = false;
    let mut landed = false;
    for _ in 0..55 {
        dest_handle.step_manual(1.0).await.unwrap();
        let (_, b) = dest_handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if matches!(b.mode, MovementMode::Warp { .. }) {
            entered_warp = true;
        } else if entered_warp && b.mode == MovementMode::Stop {
            landed = true;
            break;
        }
    }
    assert!(entered_warp, "Venture must enter MovementMode::Warp");
    assert!(landed, "Venture must complete 52 AU warp cleanly within 55 ticks");

    ctx.dispatch_rpc(&mut sess, "beyonce", Some(maurasi_beyonce), "UpdateStateRequest", &[], &kw, None)
        .await
        .expect("UpdateStateRequest after warp completion");
    assert!(
        !dest_handle.is_active_warp(ship_id),
        "system active_warps must be cleared once warp has landed"
    );

    // Wait out the fixed wall-clock stargate session-change cooldown and jump back.
    ctx.advance_secs(eve_server::services::space_destiny::STARGATE_SESSION_CHANGE_TIMER_SECS);
    // Move within jump range of return stargate and verify subsequent gate jump succeeds
    dest_handle
        .set_ball_position(ship_id, return_gate.position + DVec3::new(1_000.0, 0.0, 0.0))
        .await;
    let jump_back = ctx
        .dispatch_rpc(
            &mut sess,
            "beyonce",
            Some(maurasi_beyonce),
            "CmdStargateJump",
            &[PyRep::Integer(return_gate.stargate_id)],
            &kw,
            None,
        )
        .await
        .expect("Subsequent CmdStargateJump after warp must succeed");
    let PyRep::KeyVal(ret_kv) = jump_back else {
        panic!("expected KeyVal from return CmdStargateJump");
    };
    assert_eq!(
        ret_kv.get("solarSystemID").and_then(|v| v.as_i64()),
        Some(i64::from(return_gate.to_solar_system_id))
    );
}

#[tokio::test]
async fn autopilot_approach_rpcs_during_warp_exit_deceleration_do_not_bypass_bubble_or_throw() {
    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::pin_clock(&ctx);
    let kw = HashMap::new();
    // Use null-sec system (FD-MLJ: 30_003_307) with a warp disruption bubble on the destination beacon.
    let sys_id = 30_003_307_u32;
    let pilot = common::gm_pilot_in_space(&ctx, 7401, 91_840_001, 587, sys_id).await;
    let mut sess = pilot.sess.clone();
    let ship_id = pilot.ship_id;
    let beyonce_id = pilot.beyonce;
    let handle = ctx.systems.get_or_spawn(sys_id);
    handle.set_ball_position(ship_id, DVec3::ZERO).await;

    let dest_gate_id = 88_940_002_i64;
    let bubble_id = 88_940_003_i64;
    let gate_pos = DVec3::new(15.0 * AU_METERS, 0.0, 0.0);
    let bubble_radius = 20_000.0;
    spawn_beacon(&handle, dest_gate_id, gate_pos).await;
    handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.warp_bubble_mgr
                .add_bubble(WarpBubble::new(bubble_id, gate_pos, bubble_radius));
        })
        .await;

    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdWarpToStuff",
        &[PyRep::String("item".into()), PyRep::Integer(dest_gate_id)],
        &kw,
        None,
    )
    .await
    .expect("CmdWarpToStuff toward bubbled gate");

    let mut tested_early_decel = false;
    let mut tested_tail_decel = false;
    for _ in 0..160 {
        handle.step_manual(0.5).await.unwrap();
        let (_, b) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        let MovementMode::Warp { phase, .. } = b.mode else {
            break;
        };
        if phase == WarpPhase::Decelerating {
            if !eve_destiny::is_warp_finishing_within(&b, 4.0) {
                if !tested_early_decel {
                    tested_early_decel = true;
                    let sf_err = ctx
                        .dispatch_rpc(
                            &mut sess,
                            "beyonce",
                            Some(beyonce_id),
                            "CmdSetSpeedFraction",
                            &[PyRep::Real(1.0)],
                            &kw,
                            None,
                        )
                        .await
                        .expect_err("CmdSetSpeedFraction must still fail during early deceleration (> 4s)");
                    assert_eq!(sf_err.code, "ShipAlreadyInWarp");
                    let fb_err = ctx
                        .dispatch_rpc(
                            &mut sess,
                            "beyonce",
                            Some(beyonce_id),
                            "CmdFollowBall",
                            &[PyRep::Integer(dest_gate_id), PyRep::Real(0.0)],
                            &kw,
                            None,
                        )
                        .await
                        .expect_err("CmdFollowBall must still fail during early deceleration (> 4s)");
                    assert_eq!(fb_err.code, "ShipAlreadyInWarp");
                }
            } else if !tested_tail_decel {
                tested_tail_decel = true;
                let pre_pos = b.position;
                let pre_vel = b.velocity;
                let pre_sf = b.speed_fraction;

                // Exact V24 autopilot.py:559-562 (AP_ApproachDestID) sequence during <= 4s tail (#1439)
                ctx.dispatch_rpc(
                    &mut sess,
                    "beyonce",
                    Some(beyonce_id),
                    "CmdSetSpeedFraction",
                    &[PyRep::Real(1.0)],
                    &kw,
                    None,
                )
                .await
                .expect("CmdSetSpeedFraction(1.0) must succeed as no-op during <= 4s warp-exit tail");
                ctx.dispatch_rpc(
                    &mut sess,
                    "beyonce",
                    Some(beyonce_id),
                    "CmdFollowBall",
                    &[PyRep::Integer(dest_gate_id), PyRep::Real(0.0)],
                    &kw,
                    None,
                )
                .await
                .expect("CmdFollowBall(dest, 0.0) must succeed as no-op during <= 4s warp-exit tail");

                // Non-approach RPCs still reject with ShipAlreadyInWarp
                let orbit_err = ctx
                    .dispatch_rpc(
                        &mut sess,
                        "beyonce",
                        Some(beyonce_id),
                        "CmdOrbit",
                        &[PyRep::Integer(dest_gate_id), PyRep::Real(2_500.0)],
                        &kw,
                        None,
                    )
                    .await
                    .expect_err("CmdOrbit must still fail during warp-exit tail");
                assert_eq!(orbit_err.code, "ShipAlreadyInWarp");
                let stop_err = ctx
                    .dispatch_rpc(&mut sess, "beyonce", Some(beyonce_id), "CmdStop", &[], &kw, None)
                    .await
                    .expect_err("CmdStop must still fail during warp-exit tail");
                assert_eq!(stop_err.code, "ShipAlreadyInWarp");

                // Ball must remain untouched in active warp deceleration (zero early exit / zero teleport)
                let (_, after_tail) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
                assert!(matches!(
                    after_tail.mode,
                    MovementMode::Warp {
                        phase: WarpPhase::Decelerating,
                        ..
                    }
                ));
                assert_eq!(after_tail.position, pre_pos);
                assert_eq!(after_tail.velocity, pre_vel);
                assert_eq!(after_tail.speed_fraction, pre_sf);
            }
        }
    }
    assert!(tested_early_decel, "Ship must pass through early deceleration (> 4s)");
    assert!(tested_tail_decel, "Ship must pass through <= 4s warp-exit deceleration tail");

    // Step to natural warp completion and verify the ship still lands caught at the bubble edge.
    for _ in 0..40 {
        let (_, b) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
        if b.mode == MovementMode::Stop {
            break;
        }
        handle.step_manual(0.5).await.unwrap();
    }
    let (_, landed) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(landed.mode, MovementMode::Stop, "Ship must finish warp naturally to Stop");
    let expected_catch_x = gate_pos.x - bubble_radius;
    assert!(
        (landed.position.x - expected_catch_x).abs() < 2_500.0 && landed.position.y.abs() < 100.0,
        "Ship must still land caught at destination bubble edge ({expected_catch_x}), got {:?}",
        landed.position
    );

    // Next autopilot cycle after warp finishes: CmdSetSpeedFraction(1.0) + CmdFollowBall transitions to Follow.
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdSetSpeedFraction",
        &[PyRep::Real(1.0)],
        &kw,
        None,
    )
    .await
    .expect("post-warp CmdSetSpeedFraction(1.0)");
    ctx.dispatch_rpc(
        &mut sess,
        "beyonce",
        Some(beyonce_id),
        "CmdFollowBall",
        &[PyRep::Integer(dest_gate_id), PyRep::Real(0.0)],
        &kw,
        None,
    )
    .await
    .expect("post-warp CmdFollowBall(dest, 0.0)");
    let (_, following) = handle.get_ball_snapshot(ship_id).await.unwrap().unwrap();
    assert_eq!(following.speed_fraction, 1.0);
    assert_eq!(
        following.mode,
        MovementMode::Follow {
            target_id: dest_gate_id,
            range: 0.0,
        }
    );
}
