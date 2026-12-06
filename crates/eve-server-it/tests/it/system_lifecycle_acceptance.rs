//! Integration acceptance tests for `#1542` solar-system lifecycle invariants:
//! 1. Docked-pilot registered RPC sweep across `ctx.rpc_registry` wakes zero `Cold` systems.
//! 2. Stargate-jump-woken `Cold` destination (`SessionArrivalWakeReason::Jump`) has stargates
//!    and jump destinations (`#1413`), belt asteroids (`#1470`), and exploration
//!    anomalies/signatures/sites (`#1534`) present before the arriving pilot's first `SetState`
//!    ballpark frame without requiring post-arrival RPCs or extra ticks.

use std::collections::{BTreeSet, HashMap};

use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{SolarSystemId, StargateJump};
use eve_server::outbound_sequencer::OutFrame;
use eve_server::router::binding_auth::BINDABLE_SERVICES;
use eve_server::router::client_wire::{dispatch_call_on_wire, ClientWireSession};
use eve_server::router::ServerContext;
use eve_server::services::pve_exploration::read_pve_exploration_reg;
use eve_server::system_actor::{SessionArrivalWakeReason, SystemLifecycleState, SystemWakeReason};
use eve_testkit::client_harness::extract_bound_id_from_wire_rep;
use glam::DVec3;

use crate::common;

const JITA_SYS_ID: SolarSystemId = 30_000_142;
const JITA_STATION_ID: i64 = 60_003_760;

fn active_system_ids(ctx: &ServerContext) -> BTreeSet<SolarSystemId> {
    ctx.systems
        .active_system_handles()
        .into_iter()
        .map(|(sys_id, _)| sys_id)
        .collect()
}

fn is_explicit_docked_wake_or_gm_rpc(service: &str, method: &str) -> bool {
    matches!(
        (service, method),
        ("stationSvc" | "structureDocking" | "ship" | "beyonce", "Undock")
            | ("loadService", "StartLoad")
            | ("slash", "SlashCmd")
    )
}

fn benign_docked_args(
    service: &str,
    method: &str,
    char_id: i64,
    ship_id: i64,
    station_id: i64,
    sys_id: SolarSystemId,
) -> Vec<PyRep> {
    if method == "MachoResolveObject" {
        return vec![PyRep::Integer(match service {
            "beyonce" | "scanMgr" | "entity" | "devIndexManager" | "planetOrbitalRegistryBroker"
            | "keeper" => i64::from(sys_id),
            "ship" | "dogmaIM" | "crimewatch" | "trademgr" => ship_id,
            "charMgr" | "skillMgr2" | "jumpCloneSvc" | "contractProxy" | "voucher"
            | "populationCap" => char_id,
            _ => station_id,
        })];
    }
    if method == "MachoBindObject" {
        return vec![
            PyRep::Integer(match service {
                "beyonce" | "scanMgr" | "entity" | "devIndexManager"
                | "planetOrbitalRegistryBroker" | "keeper" => i64::from(sys_id),
                "ship" | "dogmaIM" | "crimewatch" | "trademgr" => ship_id,
                "charMgr" | "skillMgr2" | "jumpCloneSvc" | "contractProxy" | "voucher"
                | "populationCap" => char_id,
                _ => station_id,
            }),
            PyRep::None,
        ];
    }
    match (service, method) {
        ("charUnboundMgr" | "character", "SelectCharacterID") => vec![PyRep::Integer(char_id)],
        ("stationSvc" | "station" | "corpStationMgr", "GetStation") => {
            vec![PyRep::Integer(station_id)]
        }
        ("map", _) => vec![PyRep::Integer(i64::from(sys_id))],
        ("dungeonInstanceCacheMgr", _) => vec![PyRep::Integer(i64::from(sys_id))],
        ("beyonce", "CmdWarpToStuff" | "CmdWarpToStuffAutopilot") => vec![
            PyRep::String("item".into()),
            PyRep::Integer(station_id),
            PyRep::Real(0.0),
        ],
        ("beyonce", "CmdDock" | "CmdTurboDock") => vec![PyRep::Integer(station_id)],
        ("ship", _) => vec![PyRep::Integer(ship_id)],
        ("invbroker", "GetInventoryFromId") => vec![PyRep::Integer(ship_id), PyRep::Integer(0)],
        _ => Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn docked_pilot_registered_rpc_matrix_never_wakes_cold_systems() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let initial_loaded = active_system_ids(&ctx);
    assert!(
        initial_loaded.is_empty(),
        "fresh ServerContext must start with all systems Cold, found {initial_loaded:?}"
    );

    let char_id = 91_542_001_i64;
    let docked_sess =
        common::station_pilot_session(&ctx, 90_154_201, char_id, None, JITA_STATION_ID, false);
    assert_eq!(docked_sess.station_id, Some(JITA_STATION_ID));
    let ship_id = docked_sess.ship_id.expect("docked pilot active ship_id");
    let sys_id = docked_sess
        .solar_system_id
        .expect("docked pilot solar_system_id");
    assert_eq!(
        active_system_ids(&ctx),
        initial_loaded,
        "station_pilot_session setup must keep all systems Cold"
    );

    let mut pairs: BTreeSet<(&'static str, &'static str)> = ctx
        .rpc_registry
        .all_entries()
        .iter()
        .map(|entry| (entry.service, entry.method))
        .collect();
    for &svc in BINDABLE_SERVICES {
        pairs.insert((svc, "MachoBindObject"));
        pairs.insert((svc, "MachoResolveObject"));
    }

    let kw = HashMap::new();
    let mut swept_count = 0usize;
    let mut skipped_count = 0usize;
    let mut ok_count = 0usize;
    let mut err_count = 0usize;

    for (svc, meth) in pairs {
        if is_explicit_docked_wake_or_gm_rpc(svc, meth) {
            skipped_count += 1;
            continue;
        }
        let args = benign_docked_args(svc, meth, char_id, ship_id, JITA_STATION_ID, sys_id);
        let mut call_sess: SessionState = docked_sess.clone();
        let outcome = dispatch_call_on_wire(&ctx, &mut call_sess, svc, None, meth, &args, &kw).await;
        if outcome.rpc_result.is_ok() {
            ok_count += 1;
        } else {
            err_count += 1;
        }
        swept_count += 1;

        let after_call = active_system_ids(&ctx);
        assert_eq!(
            after_call,
            initial_loaded,
            "docked-pilot RPC {svc}.{meth} woke Cold system(s): {after_call:?}"
        );
    }

    assert!(
        swept_count > 100 && skipped_count >= 3,
        "expected full registry sweep (>100 RPCs, >=3 skipped transitions), got swept={swept_count} skipped={skipped_count}"
    );
    assert!(
        ok_count > 0 && err_count > 0,
        "expected both succeeded reads/actions and fail-closed rejections across docked RPC sweep (ok={ok_count}, err={err_count})"
    );
    assert_eq!(
        active_system_ids(&ctx),
        initial_loaded,
        "system handles changed after docked-pilot RPC sweep"
    );
    assert_eq!(
        ctx.systems.system_lifecycle_state(JITA_SYS_ID),
        SystemLifecycleState::Cold
    );
}

fn is_non_special_roundtrip_gate_with_belts(ctx: &ServerContext, j: &StargateJump) -> bool {
    j.from_solar_system_id != j.to_solar_system_id
        && j.from_solar_system_id != 30_100_000
        && j.to_solar_system_id != 30_100_000
        && ctx
            .sde
            .solar_systems
            .get(&j.from_solar_system_id)
            .is_some_and(|s| s.security_status >= 0.45 && s.region_id != 10_000_070)
        && ctx
            .sde
            .solar_systems
            .get(&j.to_solar_system_id)
            .is_some_and(|s| s.security_status >= 0.45 && s.region_id != 10_000_070)
        && ctx.sde.jumps.contains_key(&j.destination_stargate_id)
        && ctx
            .sde
            .celestials_in_system_slice(j.to_solar_system_id)
            .iter()
            .any(|c| c.group_id == 9)
}

fn extract_set_state_payload(updates: &PyRep) -> Option<&PyRep> {
    let PyRep::List(entries) = updates else {
        return None;
    };
    for entry in entries {
        let PyRep::Tuple(pair) = entry else { continue };
        let Some(PyRep::Tuple(action)) = pair.get(1) else {
            continue;
        };
        if action.first().and_then(PyRep::as_str) == Some("SetState") {
            if let Some(PyRep::Tuple(args)) = action.get(1) {
                return args.first();
            }
        }
    }
    None
}

fn assert_set_state_has_ship_and_gates(
    payload: &PyRep,
    ship_id: i64,
    expected_sys_id: SolarSystemId,
    expected_gate_ids: &[i64],
) {
    assert_eq!(
        payload.dict_get("ego").and_then(PyRep::as_i64),
        Some(ship_id),
        "SetState payload missing ego={ship_id}"
    );
    let sol_item_id = payload
        .dict_get("solItem")
        .and_then(|s| s.dict_get("itemID"))
        .and_then(PyRep::as_i64);
    assert_eq!(
        sol_item_id,
        Some(i64::from(expected_sys_id)),
        "SetState solItem itemID mismatch"
    );
    let Some(PyRep::List(slims)) = payload.dict_get("slims") else {
        panic!("SetState payload missing slims list");
    };
    assert!(
        slims
            .iter()
            .any(|s| s.dict_get("itemID").and_then(PyRep::as_i64) == Some(ship_id)),
        "SetState slims missing arriving ship {ship_id}"
    );
    for &gate_id in expected_gate_ids {
        let gate_slim = slims
            .iter()
            .find(|s| s.dict_get("itemID").and_then(PyRep::as_i64) == Some(gate_id))
            .unwrap_or_else(|| panic!("SetState slims missing stargate {gate_id} (#1413)"));
        assert_eq!(
            gate_slim.dict_get("groupID").and_then(PyRep::as_i64),
            Some(10),
            "stargate {gate_id} slim groupID must be 10"
        );
        let Some(PyRep::List(jumps)) = gate_slim.dict_get("jumps") else {
            panic!("stargate {gate_id} SetState SlimItem missing jumps (#1413)");
        };
        assert!(
            !jumps.is_empty(),
            "stargate {gate_id} SetState SlimItem has empty jumps (#1413)"
        );
        let has_dest = jumps.iter().any(|entry| {
            entry.dict_get("toCelestialID").and_then(PyRep::as_i64).is_some()
                && entry.dict_get("locationID").and_then(PyRep::as_i64).is_some()
        });
        assert!(
            has_dest,
            "stargate {gate_id} SetState jump entry missing destination fields (#1413)"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jump_woken_cold_destination_has_gates_belts_and_sites_before_first_set_state() {
    // Part A: Persisted K-space destination evicted to Cold and woken by Stargate Jump (#1413, #1470, #1534).
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);
    ctx.systems.set_lazy_stargate_activation(true);
    let _teardown = common::teardown_guard(&ctx);

    let gate = ctx
        .sde
        .jumps
        .get(&50_006_698)
        .filter(|j| is_non_special_roundtrip_gate_with_belts(&ctx, j))
        .cloned()
        .unwrap_or_else(|| {
            ctx.sde
                .jumps
                .values()
                .filter(|j| is_non_special_roundtrip_gate_with_belts(&ctx, j))
                .min_by_key(|j| j.stargate_id)
                .cloned()
                .expect("SDE must contain a round-trip highsec stargate into a belt system")
        });
    let src_sys = gate.from_solar_system_id;
    let dest_sys = gate.to_solar_system_id;

    // Seed destination belts and exploration sites during an earlier occupancy, then stop dest_sys back to Cold.
    let (expected_belt_ast_ids, expected_site_ball_ids, expected_anom_count, expected_sig_count) = {
        let dest_seed_h = ctx
            .systems
            .wake_for_gm_command_async(dest_sys, "test_seed_dest")
            .await
            .expect("seed dest_sys");
        let sub = dest_seed_h.subscribe();
        let belts = dest_seed_h
            .populate_asteroid_belt_entities()
            .await
            .expect("populate destination belts");
        assert!(!belts.is_empty(), "dest_sys {dest_sys} must yield belt asteroids");
        let belt_ast_ids: Vec<i64> = belts.iter().map(|a| a.asteroid_id).collect();
        let _ = ctx
            .systems
            .run_content_maintenance_for_active_systems(ctx.now_unix());

        let seed_ball_ids: std::collections::HashSet<i64> =
            dest_seed_h.view().balls.keys().copied().collect();
        let (anom_cnt, sig_cnt, site_balls) = ctx.db.with_snapshot(|snap| {
            let anoms = snap.cosmic_anomalies.get(&dest_sys).cloned().unwrap_or_default();
            let sigs = snap.cosmic_signatures.get(&dest_sys).cloned().unwrap_or_default();
            for a in &anoms {
                assert!(
                    !a.name.trim().is_empty(),
                    "seeded anomaly {} has blank name (#1534)",
                    a.anomaly_id
                );
            }
            let balls = read_pve_exploration_reg(&ctx, |reg| {
                assert_eq!(reg.seeded_systems.get(&dest_sys), Some(&true));
                let sites = reg
                    .sites_by_system
                    .get(&dest_sys)
                    .expect("seeded exploration sites for dest_sys");
                assert!(!sites.is_empty());
                let mut ids = Vec::new();
                for s in sites {
                    assert!(
                        !s.dungeon_name.trim().is_empty(),
                        "site {} has blank dungeon_name (#1534)",
                        s.site_id
                    );
                    if let Some(gid) = s.gate_ball_id {
                        assert!(
                            seed_ball_ids.contains(&gid),
                            "seeded exploration gate ball {gid} missing from dest_seed_h"
                        );
                        ids.push(gid);
                    }
                    for &nid in &s.active_npc_ball_ids {
                        assert!(
                            seed_ball_ids.contains(&nid),
                            "seeded exploration NPC ball {nid} missing from dest_seed_h"
                        );
                        ids.push(nid);
                    }
                    for &cid in &s.hackable_can_ids {
                        if seed_ball_ids.contains(&cid) {
                            ids.push(cid);
                        }
                    }
                    if let Some(inst_id) = s.expedition_instance_id {
                        if let Some(inst) = snap.dungeon_runtime.instances.get(&inst_id) {
                            if let Some(eg_id) = inst.entry_gate_ball_id {
                                assert!(
                                    seed_ball_ids.contains(&eg_id),
                                    "seeded DSG entry gate {eg_id} missing from dest_seed_h"
                                );
                                ids.push(eg_id);
                            }
                            for r in &inst.rooms {
                                if !r.spawned {
                                    continue;
                                }
                                if !r.gate_links.is_empty() {
                                    for gl in &r.gate_links {
                                        if gl.spawned {
                                            if let Some(gid) = gl.gate_ball_id {
                                                assert!(
                                                    seed_ball_ids.contains(&gid),
                                                    "seeded DSG gate link {gid} missing from dest_seed_h"
                                                );
                                                ids.push(gid);
                                            }
                                        }
                                    }
                                } else if let Some(gid) = r.gate_ball_id {
                                    assert!(
                                        seed_ball_ids.contains(&gid),
                                        "seeded DSG room gate {gid} missing from dest_seed_h"
                                    );
                                    ids.push(gid);
                                }
                                for o in &r.objects {
                                    if o.spawned && !o.destroyed && o.ball_id > 0 {
                                        assert!(
                                            seed_ball_ids.contains(&o.ball_id),
                                            "seeded DSG object {} missing from dest_seed_h",
                                            o.ball_id
                                        );
                                        ids.push(o.ball_id);
                                    }
                                }
                                for g in &r.npc_groups {
                                    if g.spawned && !g.cleared {
                                        for &npc_id in &g.npc_ball_ids {
                                            if npc_id > 0 {
                                                assert!(
                                                    seed_ball_ids.contains(&npc_id),
                                                    "seeded DSG NPC {npc_id} missing from dest_seed_h"
                                                );
                                                ids.push(npc_id);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                ids
            });
            (anoms.len(), sigs.len(), balls)
        });
        assert!(
            anom_cnt + sig_cnt > 0 && !site_balls.is_empty(),
            "dest_sys {dest_sys} must have seeded exploration anomalies/signatures and space balls"
        );
        drop(sub);
        assert!(
            ctx.systems.stop_system(dest_sys).await,
            "must stop dest_sys back to Cold before jump test"
        );
        (belt_ast_ids, site_balls, anom_cnt, sig_cnt)
    };

    assert_eq!(
        ctx.systems.system_lifecycle_state(dest_sys),
        SystemLifecycleState::Cold
    );
    assert!(
        !ctx.systems.is_system_loaded(dest_sys),
        "destination {dest_sys} must be verified Cold before jump"
    );

    // Prepare arriving pilot in live source system within jump perimeter of gate.stargate_id.
    let char_id = 91_542_002_i64;
    let sess = common::space_pilot_session(&ctx, 90_154_202, char_id, None, src_sys, Some(587), false);
    let ship_id = sess.ship_id.expect("space pilot active ship_id");
    let src_h = ctx
        .systems
        .wake_for_session_arrival_async(src_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake source system");
    let gate_radius = src_h
        .get_ball_snapshot(gate.stargate_id)
        .await
        .ok()
        .flatten()
        .map(|(_, b)| b.radius)
        .filter(|&r| r.is_finite() && r > 0.0)
        .unwrap_or(1_500.0);
    let start_pos = gate.position + DVec3::new(gate_radius + 800.0, 0.0, 0.0);
    let ship_ball = eve_destiny::Ball {
        id: ship_id,
        type_id: 587,
        position: start_pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 1.0,
        mass: 1_000_000.0,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    let ship_cs = ctx.build_ship_combat_state(char_id, ship_id, 587);
    let ship_slim = ctx.build_ship_slim_meta(char_id, 587);
    src_h
        .spawn_ball_with_meta(ship_ball, ship_cs, ship_slim)
        .await
        .expect("spawn source ship ball");
    ctx.db.with_mut_snapshot(|snap| {
        snap.fold_legacy_plex_balances();
        snap.item_positions.insert(ship_id, start_pos.to_array());
    });

    assert!(
        !ctx.systems.is_system_loaded(dest_sys),
        "destination {dest_sys} must remain Cold until CmdStargateJump"
    );

    let kw = HashMap::new();
    let mut wire = ClientWireSession::from_session(&ctx, sess);
    let bind_out = wire
        .call_wire(
            "beyonce",
            None,
            "MachoBindObject",
            &[PyRep::Integer(i64::from(src_sys)), PyRep::None],
            &kw,
        )
        .await;
    let bind_rep = bind_out.rpc_result.expect("bind source beyonce");
    let src_beyonce_id =
        extract_bound_id_from_wire_rep(&bind_rep).expect("source beyonceBoundID");

    let jump_out = wire
        .call_wire(
            "beyonce",
            Some(src_beyonce_id),
            "CmdStargateJump",
            &[PyRep::Integer(gate.stargate_id)],
            &kw,
        )
        .await;
    let jump_kv = jump_out
        .rpc_result
        .expect("CmdStargateJump into Cold destination must succeed");
    assert_eq!(
        jump_kv.dict_get("solarSystemID").and_then(PyRep::as_i64),
        Some(i64::from(dest_sys))
    );
    let dest_beyonce_id = jump_kv
        .dict_get("beyonceBoundID")
        .and_then(PyRep::as_i64)
        .expect("destination beyonceBoundID") as u64;

    // Immediately upon jump return (BEFORE any post-arrival RPC or extra tick):
    assert!(ctx.systems.is_system_loaded(dest_sys));
    assert_eq!(
        ctx.systems.last_wake_reason(dest_sys),
        Some(SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump))
    );
    let dest_h = ctx
        .systems
        .get_handle(dest_sys)
        .expect("destination handle live immediately after jump");
    let dest_view = dest_h.view();

    // 1) Stargates & jump destinations (#1413)
    let dest_gate_ids: Vec<i64> = ctx
        .sde
        .celestials_in_system_slice(dest_sys)
        .iter()
        .filter(|c| c.group_id == 10)
        .map(|c| c.celestial_id)
        .collect();
    assert!(!dest_gate_ids.is_empty(), "dest_sys {dest_sys} must have SDE stargates");
    assert!(dest_gate_ids.contains(&gate.destination_stargate_id));
    for &gid in &dest_gate_ids {
        assert!(dest_view.balls.contains_key(&gid), "stargate {gid} missing in ballpark (#1413)");
        let meta = dest_view
            .ball_slim_meta
            .get(&gid)
            .expect("stargate SlimItemMeta missing");
        assert!(meta.jump_target.is_some(), "stargate {gid} missing jump_target (#1413)");
        assert!(
            dest_h.stargate_activation_state(gid).is_some(),
            "stargate {gid} missing activation state (#1413)"
        );
    }

    // 2) Asteroid belt celestials & belt asteroid rocks (#1470)
    let dest_belt_celestials: Vec<i64> = ctx
        .sde
        .celestials_in_system_slice(dest_sys)
        .iter()
        .filter(|c| c.group_id == 9)
        .map(|c| c.celestial_id)
        .collect();
    assert!(!dest_belt_celestials.is_empty());
    for &bid in &dest_belt_celestials {
        assert!(dest_view.balls.contains_key(&bid), "belt celestial {bid} missing (#1470)");
    }
    for &ast_id in &expected_belt_ast_ids {
        assert!(
            dest_view.balls.contains_key(&ast_id),
            "belt asteroid ball {ast_id} missing before SetState (#1470)"
        );
        assert!(
            dest_view
                .asteroids
                .get(&ast_id)
                .is_some_and(|a| a.belt_id > 0 && a.remaining_units > 0),
            "belt asteroid state {ast_id} missing or empty before SetState (#1470)"
        );
    }

    // 3) Exploration anomalies, signatures, and live space site balls (#1534)
    ctx.db.with_snapshot(|snap| {
        let anoms = snap.cosmic_anomalies.get(&dest_sys).cloned().unwrap_or_default();
        let sigs = snap.cosmic_signatures.get(&dest_sys).cloned().unwrap_or_default();
        assert_eq!(anoms.len(), expected_anom_count);
        assert_eq!(sigs.len(), expected_sig_count);
        assert!(anoms.iter().all(|a| !a.name.trim().is_empty()));
        assert!(sigs.iter().all(|s| !s.type_name.trim().is_empty()));
    });
    for &site_ball_id in &expected_site_ball_ids {
        assert!(
            dest_view.balls.contains_key(&site_ball_id),
            "exploration site ball {site_ball_id} missing before SetState (#1534)"
        );
    }

    // 4) Pre-RPC SetState payload AND arriving pilot's first wire SetState frame carry gates + ship (#1413)
    let (_, pre_set_state_payload, _) = dest_h
        .get_set_state(ship_id)
        .await
        .expect("get_set_state immediately after jump");
    assert_set_state_has_ship_and_gates(&pre_set_state_payload, ship_id, dest_sys, &dest_gate_ids);

    // Belt asteroids (`MovementMode::Rigid`) must also appear in the SetState slims snapshot (#1470).
    if let Some(PyRep::List(pre_slims)) = pre_set_state_payload.dict_get("slims") {
        let sample_ast_id = expected_belt_ast_ids[0];
        assert!(
            pre_slims
                .iter()
                .any(|s| s.dict_get("itemID").and_then(PyRep::as_i64) == Some(sample_ast_id)),
            "SetState slims missing rigid belt asteroid {sample_ast_id} (#1470)"
        );
    } else {
        panic!("pre-RPC SetState payload missing slims list");
    }

    let state_out = wire
        .call_wire("beyonce", Some(dest_beyonce_id), "UpdateStateRequest", &[], &kw)
        .await;
    assert!(
        state_out.rpc_result.is_ok(),
        "UpdateStateRequest after jump failed: {:?}",
        state_out.rpc_result
    );
    let wire_set_state_updates = state_out
        .out_frames
        .iter()
        .find_map(|frame| match frame {
            OutFrame::DoDestinyUpdate {
                has_set_state: true,
                updates,
                ..
            } => Some(updates),
            _ => None,
        })
        .expect("initial UpdateStateRequest must emit DoDestinyUpdate(has_set_state=true)");
    let wire_payload = extract_set_state_payload(wire_set_state_updates)
        .expect("wire DoDestinyUpdate must contain SetState payload");
    assert_set_state_has_ship_and_gates(wire_payload, ship_id, dest_sys, &dest_gate_ids);

    // Part B: Unvisited Cold Pochven system woken via Jump seeds Hypnosian Sleepers & Hive before SetState (#1534).
    let poch_ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&poch_ctx);
    poch_ctx.systems.set_lazy_stargate_activation(true);
    let _poch_teardown = common::teardown_guard(&poch_ctx);

    if let Some(poch_gate) = poch_ctx
        .sde
        .jumps
        .values()
        .filter(|j| {
            j.from_solar_system_id != j.to_solar_system_id
                && poch_ctx
                    .sde
                    .solar_systems
                    .get(&j.to_solar_system_id)
                    .is_some_and(|s| s.region_id == 10_000_070)
                && poch_ctx.sde.jumps.contains_key(&j.destination_stargate_id)
        })
        .min_by_key(|j| j.stargate_id)
        .cloned()
    {
        let p_src = poch_gate.from_solar_system_id;
        let p_dest = poch_gate.to_solar_system_id;
        assert!(!poch_ctx.systems.is_system_loaded(p_dest));

        let p_char = 91_542_003_i64;
        let p_sess =
            common::space_pilot_session(&poch_ctx, 90_154_203, p_char, None, p_src, Some(587), false);
        let p_ship = p_sess.ship_id.expect("poch ship_id");
        poch_ctx.db.with_mut_snapshot(|snap| {
            snap.fold_legacy_plex_balances();
            snap.characters
                .get_mut(&p_char)
                .expect("poch char")
                .standings
                .insert(500_026, 7.0);
        });
        let p_src_h = poch_ctx
            .systems
            .wake_for_session_arrival_async(p_src, SessionArrivalWakeReason::LoginInSpace)
            .await
            .expect("wake Pochven source system");
        let p_gate_r = p_src_h
            .get_ball_snapshot(poch_gate.stargate_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.radius)
            .filter(|&r| r.is_finite() && r > 0.0)
            .unwrap_or(1_500.0);
        let p_pos = poch_gate.position + DVec3::new(p_gate_r + 800.0, 0.0, 0.0);
        let p_ball = eve_destiny::Ball {
            id: p_ship,
            type_id: 587,
            position: p_pos,
            velocity: DVec3::ZERO,
            max_velocity: 350.0,
            inertia: 1.0,
            mass: 1_000_000.0,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        };
        let p_cs = poch_ctx.build_ship_combat_state(p_char, p_ship, 587);
        let p_slim = poch_ctx.build_ship_slim_meta(p_char, 587);
        p_src_h
            .spawn_ball_with_meta(p_ball, p_cs, p_slim)
            .await
            .expect("spawn Pochven ship");
        poch_ctx.db.with_mut_snapshot(|snap| {
            snap.item_positions.insert(p_ship, p_pos.to_array());
        });

        let mut p_wire = ClientWireSession::from_session(&poch_ctx, p_sess);
        let p_bind_out = p_wire
            .call_wire(
                "beyonce",
                None,
                "MachoBindObject",
                &[PyRep::Integer(i64::from(p_src)), PyRep::None],
                &kw,
            )
            .await;
        let p_bind_rep = p_bind_out.rpc_result.expect("bind Pochven source beyonce");
        let p_src_beyonce =
            extract_bound_id_from_wire_rep(&p_bind_rep).expect("Pochven source beyonceBoundID");
        let p_jump_out = p_wire
            .call_wire(
                "beyonce",
                Some(p_src_beyonce),
                "CmdStargateJump",
                &[PyRep::Integer(poch_gate.stargate_id)],
                &kw,
            )
            .await;
        let p_jump_res = p_jump_out
            .rpc_result
            .expect("CmdStargateJump into unvisited Cold Pochven destination");
        assert_eq!(
            p_jump_res.dict_get("solarSystemID").and_then(PyRep::as_i64),
            Some(i64::from(p_dest))
        );
        assert_eq!(
            poch_ctx.systems.last_wake_reason(p_dest),
            Some(SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump))
        );

        let p_dest_h = poch_ctx
            .systems
            .get_handle(p_dest)
            .expect("Pochven dest handle live");
        let p_dest_view = p_dest_h.view();
        assert!(
            p_dest_view.balls.contains_key(&poch_gate.destination_stargate_id),
            "Pochven destination stargate missing (#1413)"
        );
        let hive_site_id = format!("PVE-POCHVEN-HIVE-{p_dest}");
        let hive_npcs = read_pve_exploration_reg(&poch_ctx, |reg| {
            assert_eq!(reg.seeded_systems.get(&p_dest), Some(&true));
            let hive = reg
                .sites_by_system
                .get(&p_dest)
                .and_then(|sites| sites.iter().find(|s| s.site_id == hive_site_id))
                .expect("Torpid Sleeper Hive must seed immediately on cold Pochven jump wake");
            assert!(!hive.dungeon_name.trim().is_empty());
            assert!(!hive.active_npc_ball_ids.is_empty());
            hive.active_npc_ball_ids.clone()
        });
        for npc_id in hive_npcs {
            assert!(
                p_dest_view.balls.contains_key(&npc_id),
                "Pochven Hive NPC ball {npc_id} missing before SetState (#1534)"
            );
        }
    }
}
