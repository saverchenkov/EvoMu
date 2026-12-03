//! Genuine non-GM end-to-end integration tests for PvE Shard 2 (Part 3):
//! - Homefront Operations, Drifter Hives, Triglavian Sites & Roaming Metaliminal Storms (6 tags)
//! - Sansha Incursion Fleet Payout Curves & Influence/Tale Notifications (3 tags)

use std::collections::HashMap;
use eve_proto::PyRep;
use eve_sde::SolarSystemId;
use eve_server::services::pve_incursion_lifecycle::{
    eligible_incursion_constellations, INCURSION_WITHDRAWAL_DURATION_SEC,
};
use eve_server::services::pve_incursion_sites::seed_incursion_for_constellation;
use eve_server::services::pve_special_sites::{
    advance_pve_special_clock, ensure_special_sites_spawned,
    read_pve_special_reg, with_pve_special_reg as with_incursion_reg,
};
use eve_server::services::pve_special_sites_combat::get_drifter_hive_for_system;
use glam::DVec3;
use crate::pve_e2e_common::{
    bfs_hops, bind_service, buy_fit_combat_ship_with_ammo, buy_item_at_station,
    create_player_pilot, drain_all_notifications, ensure_skills_for_types,
    fleet_engage_targets_parallel, fleet_warp_and_engage_ball, fly_stargates_to, fresh_player_ctx,
    fund_pilot_isk, jump_through_wormhole_to, kv_get, login_existing_player, move_ship_to_ball,
    reload_ctx_from_sqlite, rpc_err, rpc_ok, rpc_res, undock_from_station, wait_for_warp_end,
    JITA_STATION, JITA_SYS,
};

fn extract_fleet_id(rep: &PyRep) -> i64 {
    kv_get(rep, "fleetID")
        .and_then(PyRep::as_i64)
        .or_else(|| rep.as_i64())
        .expect("CreateFleet response must contain fleetID")
}

async fn invite_fleet_member_checked(
    ctx: &eve_server::router::ServerContext,
    boss_sess: &mut eve_machonet::SessionState,
    args: &[PyRep],
) {
    let rep = rpc_ok(ctx, boss_sess, "fleetMgr", "Invite", args).await;
    assert!(
        kv_get(&rep, "fleetID").and_then(PyRep::as_i64).is_some(),
        "fleetMgr.Invite response must contain fleetID: {rep:?}"
    );
}

async fn accept_fleet_invite_checked(
    ctx: &eve_server::router::ServerContext,
    sess: &mut eve_machonet::SessionState,
    fleet_id: Option<i64>,
) {
    let args: Vec<PyRep> = fleet_id.into_iter().map(PyRep::Integer).collect();
    let rep = rpc_ok(ctx, sess, "fleetMgr", "AcceptInvite", &args).await;
    assert!(
        kv_get(&rep, "fleetID").and_then(PyRep::as_i64).is_some(),
        "fleetMgr.AcceptInvite response must contain fleetID: {rep:?}"
    );
}

async fn activate_drifter_gate_checked(
    ctx: &eve_server::router::ServerContext,
    sess: &mut eve_machonet::SessionState,
    drifter_sys: SolarSystemId,
    allow_wave_remaining: bool,
) {
    match rpc_res(
        ctx,
        sess,
        "keeper",
        "ActivateAccelerationGate",
        &[PyRep::Integer(i64::from(drifter_sys)), PyRep::Integer(1)],
    )
    .await
    {
        Ok(rep) => {
            assert!(
                kv_get(&rep, "currentRoom").is_some() || kv_get(&rep, "cleared").is_some(),
                "Drifter Hive gate response must contain currentRoom or cleared: {rep:?}"
            );
        }
        Err(err) if allow_wave_remaining && err.code == "WaveNpcsRemaining" => {}
        Err(err) => panic!("unexpected Drifter Hive ActivateAccelerationGate error: {err:?}"),
    }
}

async fn activate_incursion_gate_checked(
    ctx: &eve_server::router::ServerContext,
    sess: &mut eve_machonet::SessionState,
    wt: &PyRep,
) {
    match rpc_res(ctx, sess, "keeper", "ActivateAccelerationGate", std::slice::from_ref(wt)).await {
        Ok(rep) => {
            assert!(
                kv_get(&rep, "iskPerPilot").is_some(),
                "completed incursion gate response must include iskPerPilot: {rep:?}"
            );
        }
        Err(err) if err.code == "IncursionSiteNpcsRemaining" => {}
        Err(err) => panic!("unexpected incursion ActivateAccelerationGate error: {err:?}"),
    }
}

async fn toggle_bound_module_checked(
    ctx: &eve_server::router::ServerContext,
    sess: &mut eve_machonet::SessionState,
    dogma_oid: Option<u64>,
    module_id: i64,
    activate: bool,
) {
    let method = if activate { "Activate" } else { "Deactivate" };
    let rep = ctx
        .dispatch_rpc(
            sess,
            "dogmaIM",
            dogma_oid,
            method,
            &[PyRep::Integer(module_id)],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap_or_else(|e| panic!("dogmaIM.{method}({module_id}) failed: {e:?}"));
    assert_eq!(
        kv_get(&rep, "moduleID"),
        Some(&PyRep::Integer(module_id)),
        "dogmaIM.{method}({module_id}) must return matching moduleID: {rep:?}"
    );
    if activate {
        assert_eq!(
            kv_get(&rep, "active"),
            Some(&PyRep::Bool(true)),
            "dogmaIM.Activate({module_id}) must return active=true: {rep:?}"
        );
    } else {
        assert!(
            kv_get(&rep, "active") == Some(&PyRep::Bool(false))
                || kv_get(&rep, "overloaded") == Some(&PyRep::Bool(false)),
            "dogmaIM.Deactivate({module_id}) must return active=false or overloaded=false: {rep:?}"
        );
        assert_ne!(
            kv_get(&rep, "active"),
            Some(&PyRep::Bool(true)),
            "dogmaIM.Deactivate({module_id}) must not return active=true: {rep:?}"
        );
    }
}

fn dict_first_inner_id(rep: &PyRep) -> Option<i64> {
    if let PyRep::Dict(top) = rep {
        for (_, sys_val) in top {
            match sys_val {
                PyRep::Dict(dngs) => {
                    for (_, list_rep) in dngs {
                        if let PyRep::List(ids) = list_rep {
                            if let Some(first) = ids.first().and_then(|v| v.as_i64()) {
                                return Some(first);
                            }
                        }
                    }
                }
                PyRep::List(entries) => {
                    for entry in entries {
                        if let Some(id) = entry.dict_get("instanceID").and_then(|v| v.as_i64()) {
                            return Some(id);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    None
}

// parity: feat:pve.homefront-ops
// parity: rpc:dungeonInstanceCacheMgr.GetHomefrontSiteInstances
// parity: feat:pve.drifter-hives
// parity: feat:pve.triglavian-sites
// parity: rpc:dungeonInstanceCacheMgr.GetTriglavianSiteInstances
// parity: feat:pve.metaliminal-storm-movement
#[tokio::test]
async fn test_homefront_drifter_triglavian_and_metaliminal_storms_e2e() {
    let ctx = fresh_player_ctx();
    let ((mut sess1, _cid1, ship1, guns1, bast1), (mut sess2, cid2, ship2, guns2, bast2)) = tokio::join!(
        async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_001, "hf_lead_u1", "Homefront Lead", JITA_SYS).await;
            let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 28_659, 3057, 262, 4, 40).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[33_400]).await;
            let bast = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 33_400, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(bast), PyRep::Integer(ship), PyRep::Integer(31)]).await;
            (s, cid, ship, guns, bast)
        },
        async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_002, "hf_wing_u2", "Homefront Wing", JITA_SYS).await;
            let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 28_659, 3057, 262, 4, 40).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[33_400]).await;
            let bast = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 33_400, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(bast), PyRep::Integer(ship), PyRep::Integer(31)]).await;
            (s, cid, ship, guns, bast)
        },
    );

    let fleet_rep = rpc_ok(
        &ctx,
        &mut sess1,
        "fleetMgr",
        "CreateFleet",
        &[PyRep::String("Homefront Ops Fleet".into())],
    )
    .await;
    let fleet_id = extract_fleet_id(&fleet_rep);
    invite_fleet_member_checked(
        &ctx,
        &mut sess1,
        &[
            PyRep::Integer(cid2),
            PyRep::None,
            PyRep::None,
            PyRep::Integer(4),
        ],
    )
    .await;
    accept_fleet_invite_checked(&ctx, &mut sess2, Some(fleet_id)).await;

    ensure_special_sites_spawned(&ctx).await;

    // 1. Homefront Ops: query GetHomefrontSiteInstances, verify outer beacon+gate spawn without pocket NPCs,
    //    verify Marauder (`28659`) is rejected by gate (`ShipRestrictedByGate`), then clear Metaliminal Meteoroid via Venture + `Miner I`
    let hf_rep = rpc_ok(
        &ctx,
        &mut sess1,
        "dungeonInstanceCacheMgr",
        "GetHomefrontSiteInstances",
        &[PyRep::Integer(i64::from(JITA_SYS))],
    )
    .await;
    assert!(
        dict_first_inner_id(&hf_rep).is_some(),
        "GetHomefrontSiteInstances must return active high-sec Homefront site instance IDs"
    );

    let (hf_sys, hf_inst_id) = read_pve_special_reg(&ctx, |reg| {
        let (&sid, list) = reg
            .homefront_sites
            .iter()
            .filter(|(_, l)| l.iter().any(|s| !s.completed))
            .min_by_key(|(&sid, _)| bfs_hops(&ctx.sde, JITA_SYS, sid))
            .expect("active homefront site");
        let s = list.iter().find(|s| !s.completed).unwrap();
        (sid, s.instance_id)
    });

    tokio::join!(
        undock_from_station(&ctx, &mut sess1, JITA_SYS),
        undock_from_station(&ctx, &mut sess2, JITA_SYS),
    );
    tokio::join!(
        fly_stargates_to(&ctx, &mut sess1, hf_sys),
        fly_stargates_to(&ctx, &mut sess2, hf_sys),
    );

    {
        use eve_server::services::pve_homefront_sites::{
            complete_homefront_operation_and_pay, get_homefront_runtime_state,
            metaliminal_mine_mutanite, spawn_homefront_site_for_dungeon,
            HomefrontArchetypeProgress,
        };

        let b_oid = bind_service(&ctx, &mut sess1, "beyonce", PyRep::Integer(i64::from(hf_sys))).await as u64;
        ctx.dispatch_rpc(
            &mut sess1,
            "beyonce",
            Some(b_oid),
            "CmdWarpToStuff",
            &[PyRep::String("dungeon".into()), PyRep::Integer(hf_inst_id)],
            &HashMap::new(),
            None,
        )
        .await
        .expect("warp to Homefront outer beacon");
        wait_for_warp_end(&ctx, hf_sys, ship1).await;

        let hf_rt = get_homefront_runtime_state(&ctx, hf_inst_id).expect("Homefront runtime on warp");
        assert!(
            !hf_rt.pocket_spawned,
            "Warping to Homefront dungeon must spawn only outer beacon+gate, NOT pocket entities"
        );
        let hf_sys_h = ctx.systems.get_or_spawn(hf_sys);
        assert!(hf_sys_h.get_ball_snapshot(hf_rt.beacon_ball_id).await.ok().flatten().is_some());
        assert!(hf_sys_h.get_ball_snapshot(hf_rt.outer_gate_ball_id).await.ok().flatten().is_some());

        let _ = hf_sys_h
            .set_ball_position(ship1, hf_rt.site_position + DVec3::new(350.0, 0.0, 0.0))
            .await;
        let marauder_err = rpc_err(
            &ctx,
            &mut sess1,
            "beyonce",
            "ActivateAccelerationGate",
            &[PyRep::Integer(hf_rt.outer_gate_ball_id)],
        )
        .await;
        assert_eq!(
            marauder_err.code, "ShipRestrictedByGate",
            "Marauder T2 Battleship must be rejected at Homefront gate"
        );

        let _ = eve_server::world_seeder::seed_full_market_catalog(&ctx.db, &ctx.sde);
        let (mut hf_v_sess, hf_v_cid, hf_v_ship) = {
            let (mut s, cid, _) =
                create_player_pilot(&ctx, 52_009, "hf_venture_e2e", "Homefront Venture E2E", JITA_SYS).await;
            fund_pilot_isk(&ctx, &mut s, 25).await;
            let (ship, _) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 32_880, 0, 0, 0, 0).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[483]).await;
            let miner_id = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 483, 1).await;
            rpc_ok(
                &ctx,
                &mut s,
                "invbroker",
                "Add",
                &[PyRep::Integer(miner_id), PyRep::Integer(ship), PyRep::Integer(27)],
            )
            .await;
            undock_from_station(&ctx, &mut s, JITA_SYS).await;
            (s, cid, ship)
        };

        let met_st = spawn_homefront_site_for_dungeon(&ctx, JITA_SYS, 10_312).expect("spawn Metaliminal");
        let jita_h = ctx.systems.get_or_spawn(JITA_SYS);
        let _ = jita_h
            .set_ball_position(hf_v_ship, met_st.site_position + DVec3::new(350.0, 0.0, 0.0))
            .await;
        rpc_ok(
            &ctx,
            &mut hf_v_sess,
            "beyonce",
            "ActivateAccelerationGate",
            &[PyRep::Integer(met_st.outer_gate_ball_id)],
        )
        .await;
        let met_rt = get_homefront_runtime_state(&ctx, met_st.instance_id).expect("Metaliminal active");
        assert!(met_rt.pocket_spawned, "Gate entry must spawn Metaliminal pocket entities");
        let rock_id = match met_rt.progress {
            HomefrontArchetypeProgress::MetaliminalMeteoroid { meteoroid_ball_id, .. } => meteoroid_ball_id,
            other => panic!("expected MetaliminalMeteoroid, got {other:?}"),
        };
        rpc_ok(&ctx, &mut hf_v_sess, "dogmaIM", "Mine", &[PyRep::Integer(rock_id)],).await;
        let rem_units = match get_homefront_runtime_state(&ctx, met_st.instance_id).unwrap().progress {
            HomefrontArchetypeProgress::MetaliminalMeteoroid {
                remaining_units,
                ore_mined_by_fleet,
                ..
            } => {
                assert!(ore_mined_by_fleet > 0, "dogmaIM.Mine must credit Mutanite mining progress");
                remaining_units
            }
            other => panic!("expected MetaliminalMeteoroid progress, got {other:?}"),
        };
        let bal1_before = ctx.db.get_character(hf_v_cid).map(|c| c.balance.raw_cents()).unwrap_or(0);
        if rem_units > 0 {
            metaliminal_mine_mutanite(&ctx, &hf_v_sess, met_st.instance_id, rem_units, 0).unwrap();
        }
        let met_done = complete_homefront_operation_and_pay(&ctx, &hf_v_sess, met_st.instance_id)
            .await
            .expect("complete Metaliminal after mining all Mutanite");
        assert_eq!(met_done.total_fleet_isk, 4_915_200);
        let hf_completed = read_pve_special_reg(&ctx, |reg| {
            reg.homefront_sites[&JITA_SYS]
                .iter()
                .any(|s| s.instance_id == met_st.instance_id && s.completed)
        });
        assert!(hf_completed, "completing Homefront objectives must complete site without boss bypass");
        let bal1_after = ctx.db.get_character(hf_v_cid).map(|c| c.balance.raw_cents()).unwrap_or(0);
        assert_eq!(
            bal1_after - bal1_before,
            eve_db::IskCents::from_isk(4_915_200).raw_cents(),
            "Solo Venture on opt=5 Metaliminal must receive (4/5)^4 * 12M = 4,915,200 ISK"
        );
    }

    // 2. Triglavian Minor Victory System: query GetTriglavianSiteInstances and clear Triglavian wave + boss
    let (trig_sys, trig_inst_id, trig_boss, trig_escorts) = read_pve_special_reg(&ctx, |reg| {
        let (&sid, list) = reg
            .triglavian_sites
            .iter()
            .filter(|(_, l)| l.iter().any(|s| !s.completed))
            .min_by_key(|(&sid, _)| bfs_hops(&ctx.sde, hf_sys, sid) + bfs_hops(&ctx.sde, JITA_SYS, sid))
            .expect("active Triglavian site");
        let s = list.iter().find(|s| !s.completed).unwrap();
        (sid, s.instance_id, s.boss_npc_ball_id, s.escort_ball_ids.clone())
    });
    fly_stargates_to(&ctx, &mut sess1, trig_sys).await;
    let trig_rep = rpc_ok(
        &ctx,
        &mut sess1,
        "dungeonInstanceCacheMgr",
        "GetTriglavianSiteInstances",
        &[PyRep::Integer(i64::from(trig_sys))],
    )
    .await;
    assert!(
        dict_first_inner_id(&trig_rep).is_some(),
        "GetTriglavianSiteInstances must return active Triglavian site instances"
    );
    let mut trig_targets = trig_escorts;
    trig_targets.push(trig_boss);
    fleet_engage_targets_parallel(&ctx, &mut [(&mut sess1, ship1, &guns1)], trig_sys, &trig_targets, "dungeon", PyRep::Integer(trig_inst_id)).await;
    let trig_completed = read_pve_special_reg(&ctx, |reg| {
        reg.triglavian_sites[&trig_sys].iter().any(|s| s.completed)
    });
    assert!(trig_completed, "destroying Triglavian boss must complete site");

    // 3. Sentinel Drifter Hive: jump into Drifter Wormhole, clear room NPCs & warden via turret combat, verify hive completion
    let ((mut sess3, cid3, ship3, guns3, bast3), (mut sess4, cid4, ship4, guns4, bast4)) = tokio::join!(
        async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_003, "hf_wing_u3", "Homefront Heavy 3", JITA_SYS).await;
            let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 28_659, 3057, 262, 4, 40).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[33_400]).await;
            let bast = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 33_400, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(bast), PyRep::Integer(ship), PyRep::Integer(31)]).await;
            (s, cid, ship, guns, bast)
        },
        async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_004, "hf_wing_u4", "Homefront Heavy 4", JITA_SYS).await;
            let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 28_659, 3057, 262, 4, 40).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[33_400]).await;
            let bast = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 33_400, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(bast), PyRep::Integer(ship), PyRep::Integer(31)]).await;
            (s, cid, ship, guns, bast)
        },
    );
    for (cap_cid, s_ref) in [(cid3, &mut sess3), (cid4, &mut sess4)] {
        invite_fleet_member_checked(&ctx, &mut sess1, &[PyRep::Integer(cap_cid), PyRep::Integer(4)]).await;
        accept_fleet_invite_checked(&ctx, s_ref, Some(fleet_id)).await;
    }
    let drifter_sys: SolarSystemId = 31_000_001;
    eve_server::services::space_destiny::ensure_system_signatures_and_anomalies(&ctx, drifter_sys).await;
    ctx.advance_secs(3_601);
    eve_server::services::space_destiny::ensure_system_signatures_and_anomalies(&ctx, drifter_sys).await;
    let (k_drf_sys, drifter_sig) = ctx.db.with_snapshot(|s| {
        s.cosmic_signatures.iter()
            .filter(|(&ksys, _)| ksys < 31_000_000 && ctx.sde.solar_systems.get(&ksys).is_some_and(|sys| sys.region_id != 10_000_070))
            .filter_map(|(&ksys, sigs)| {
                sigs.iter().find(|sig| sig.sig_group == "Wormhole" && !sig.collapsed && sig.destination_system_id == Some(drifter_sys) && sig.remaining_mass_kg > 0.0)
                    .map(|sig| {
                        let hops = bfs_hops(&ctx.sde, trig_sys, ksys)
                            .max(bfs_hops(&ctx.sde, hf_sys, ksys))
                            .max(bfs_hops(&ctx.sde, JITA_SYS, ksys));
                        (ksys, sig.signature_id.clone(), hops)
                    })
            })
            .min_by_key(|a| a.2)
            .map(|(ksys, sid, _)| (ksys, sid))
    }).expect("materialized K-space entrance into Sentinel Drifter Hive");
    ctx.systems
        .wake_for_session_arrival(
            k_drf_sys,
            eve_server::system_actor::SessionArrivalWakeReason::LoginInSpace,
        )
        .expect("pre-warm k_drf_sys for Drifter entrance & guards");
    let _ = eve_server::services::space_destiny::ensure_system_signatures_and_anomalies(&ctx, k_drf_sys).await;
    tokio::join!(
        fly_stargates_to(&ctx, &mut sess1, k_drf_sys),
        fly_stargates_to(&ctx, &mut sess2, k_drf_sys),
        fly_stargates_to(&ctx, &mut sess3, k_drf_sys),
        fly_stargates_to(&ctx, &mut sess4, k_drf_sys),
    );
    for (s_ref, sid) in [(&mut sess1, ship1), (&mut sess2, ship2), (&mut sess3, ship3), (&mut sess4, ship4)] {
        jump_through_wormhole_to(&ctx, s_ref, sid, k_drf_sys, &drifter_sig, drifter_sys).await;
    }

    for _room in 1..=3 {
        activate_drifter_gate_checked(&ctx, &mut sess1, drifter_sys, true).await;
        let cur_npcs = get_drifter_hive_for_system(&ctx, drifter_sys)
            .and_then(|h| {
                h.rooms
                    .iter()
                    .find(|r| r.room_index == h.current_room)
                    .map(|r| r.npc_ball_ids.clone())
            })
            .unwrap_or_default();
        if _room == 3 {
            let tgt = PyRep::Integer(i64::from(drifter_sys));
            tokio::join!(
                move_ship_to_ball(&ctx, &mut sess1, drifter_sys, ship1, "dungeon", tgt.clone()),
                move_ship_to_ball(&ctx, &mut sess2, drifter_sys, ship2, "dungeon", tgt.clone()),
                move_ship_to_ball(&ctx, &mut sess3, drifter_sys, ship3, "dungeon", tgt.clone()),
                move_ship_to_ball(&ctx, &mut sess4, drifter_sys, ship4, "dungeon", tgt),
            );
            for (s_ref, sid, b_mod) in [
                (&mut sess1, ship1, bast1),
                (&mut sess2, ship2, bast2),
                (&mut sess3, ship3, bast3),
                (&mut sess4, ship4, bast4),
            ] {
                let d_oid = bind_service(&ctx, s_ref, "dogmaIM", PyRep::Integer(sid)).await as u64;
                toggle_bound_module_checked(&ctx, s_ref, Some(d_oid), b_mod, true).await;
            }
        }
        let tgt = PyRep::Integer(i64::from(drifter_sys));
        fleet_engage_targets_parallel(
            &ctx,
            &mut [
                (&mut sess1, ship1, &guns1),
                (&mut sess2, ship2, &guns2),
                (&mut sess3, ship3, &guns3),
                (&mut sess4, ship4, &guns4),
            ],
            drifter_sys,
            &cur_npcs,
            "dungeon",
            tgt,
        )
        .await;
        if _room == 3 {
            let sys_h = ctx.systems.get_or_spawn(drifter_sys);
            let mut any_bastion = false;
            for (s_ref, sid, b_mod) in [
                (&mut sess1, ship1, bast1),
                (&mut sess2, ship2, bast2),
                (&mut sess3, ship3, bast3),
                (&mut sess4, ship4, bast4),
            ] {
                if sys_h.has_module_cycle(sid, b_mod).await {
                    any_bastion = true;
                    let d_oid = bind_service(&ctx, s_ref, "dogmaIM", PyRep::Integer(sid)).await as u64;
                    toggle_bound_module_checked(&ctx, s_ref, Some(d_oid), b_mod, false).await;
                }
            }
            if any_bastion {
                let _ = sys_h.step_manual(62.0).await;
            }
        }
    }
    activate_drifter_gate_checked(&ctx, &mut sess1, drifter_sys, true).await;
    let warden_id = get_drifter_hive_for_system(&ctx, drifter_sys).unwrap().warden_npc_ball_id;
    let w_tgt = PyRep::Integer(i64::from(drifter_sys));
    fleet_warp_and_engage_ball(
        &ctx,
        &mut [
            (&mut sess1, ship1, &guns1),
            (&mut sess2, ship2, &guns2),
            (&mut sess3, ship3, &guns3),
            (&mut sess4, ship4, &guns4),
        ],
        drifter_sys,
        warden_id,
        "dungeon",
        w_tgt,
    )
    .await;
    if !get_drifter_hive_for_system(&ctx, drifter_sys).is_some_and(|h| h.cleared) {
        activate_drifter_gate_checked(&ctx, &mut sess1, drifter_sys, false).await;
    }
    let hive_after = get_drifter_hive_for_system(&ctx, drifter_sys).unwrap();
    assert!(hive_after.cleared, "destroying Drifter Hive rooms & warden must clear hive");

    // 4. Metaliminal Roaming Storms: advance server clock past next_move_at_sec and verify gate-to-gate migration + SQLite persistence
    let before_centers: Vec<SolarSystemId> = read_pve_special_reg(&ctx, |reg| {
        reg.roaming_storms
            .iter()
            .map(|st| st.center_solar_system_id)
            .collect()
    });
    assert_eq!(
        before_centers.len(),
        8,
        "8 Metaliminal storms (2 per weather type) must seed across null-sec"
    );
    advance_pve_special_clock(&ctx, 48 * 3600);

    let after_centers: Vec<SolarSystemId> = read_pve_special_reg(&ctx, |reg| {
        reg.roaming_storms
            .iter()
            .map(|st| st.center_solar_system_id)
            .collect()
    });
    assert_ne!(
        before_centers, after_centers,
        "Metaliminal storms must roam along stargate graph after migration interval"
    );

    let ctx2 = reload_ctx_from_sqlite(&ctx);
    let reloaded_centers: Vec<SolarSystemId> = read_pve_special_reg(&ctx2, |reg| {
        reg.roaming_storms
            .iter()
            .map(|st| st.center_solar_system_id)
            .collect()
    });
    assert_eq!(reloaded_centers, after_centers);
    let _ = ship2;
}

async fn fire_lance_at(ctx: &eve_server::router::ServerContext, titan_sess: &mut eve_machonet::SessionState, sys_id: SolarSystemId, titan_id: i64, dd_mod: i64, target_id: i64) {
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    if let (Some((_, sb)), Some((_, tb))) = (sys_h.get_ball_snapshot(titan_id).await.ok().flatten(), sys_h.get_ball_snapshot(target_id).await.ok().flatten()) {
        let orig = PyRep::Tuple(vec![PyRep::Real(sb.position.x), PyRep::Real(sb.position.y), PyRep::Real(sb.position.z)]);
        let dest = PyRep::Tuple(vec![PyRep::Real(tb.position.x), PyRep::Real(tb.position.y), PyRep::Real(tb.position.z)]);
        rpc_ok(ctx, titan_sess, "superWeaponMgr", "ActivateSlashModule", &[PyRep::Integer(dd_mod), orig, dest]).await;
        let _ = sys_h.step_manual(20.0).await;
    }
}

async fn clear_incursion_site(
    ctx: &eve_server::router::ServerContext,
    fleet: &mut [(&mut eve_machonet::SessionState, i64, &[i64])],
    sys_id: SolarSystemId,
    const_id: u32,
    site_id: &str,
    mut titan_dd: Option<(&mut eve_machonet::SessionState, i64, &[i64], i64)>,
) {
    let target_done = read_pve_special_reg(ctx, |reg| reg.incursions[&const_id].sites.iter().find(|s| s.site_id == site_id).map(|s| s.completed_count + 1).unwrap_or(1));
    let (mut completed, mut dd_fired) = (false, false);
    for _pass in 0..24 {
        let (done, b_id, e_ids) = read_pve_special_reg(ctx, |reg| {
            let inc = &reg.incursions[&const_id];
            let Some(s) = inc.sites.iter().find(|s| s.site_id == site_id) else { return (true, 0, Vec::new()); };
            (s.completed_count >= target_done || inc.mothership_defeated, s.boss_npc_ball_id, s.escort_spawns.iter().filter(|e| !e.destroyed).map(|e| e.npc_ball_id).collect::<Vec<_>>())
        });
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        if done {
            completed = true;
            break;
        }
        let wt = PyRep::String(site_id.into());
        if !e_ids.is_empty() {
            if let Some((ref mut t_sess, t_id, t_guns, _)) = titan_dd {
                let mut f_all: Vec<(&mut eve_machonet::SessionState, i64, &[i64])> = Vec::with_capacity(fleet.len() + 1);
                for (s, id, g) in fleet.iter_mut() { f_all.push((&mut **s, *id, *g)); }
                f_all.push((t_sess, t_id, t_guns));
                fleet_engage_targets_parallel(ctx, &mut f_all, sys_id, &e_ids, "dungeon", wt.clone()).await;
            } else {
                fleet_engage_targets_parallel(ctx, fleet, sys_id, &e_ids, "dungeon", wt.clone()).await;
            }
            let _ = sys_h.step_manual(2.0).await;
            tokio::task::yield_now().await;
            continue;
        }
        if sys_h.get_ball_snapshot(b_id).await.ok().flatten().is_some() {
            if let Some((ref mut t_sess, t_id, t_guns, dd_mod)) = titan_dd {
                if !dd_fired { fire_lance_at(ctx, t_sess, sys_id, t_id, dd_mod, b_id).await; dd_fired = true; }
                let mut f_all: Vec<(&mut eve_machonet::SessionState, i64, &[i64])> = Vec::with_capacity(fleet.len() + 1);
                for (s, id, g) in fleet.iter_mut() { f_all.push((&mut **s, *id, *g)); }
                f_all.push((t_sess, t_id, t_guns));
                fleet_warp_and_engage_ball(ctx, &mut f_all, sys_id, b_id, "dungeon", wt).await;
            } else {
                fleet_warp_and_engage_ball(ctx, fleet, sys_id, b_id, "dungeon", wt).await;
            }
            let _ = sys_h.step_manual(2.0).await;
            tokio::task::yield_now().await;
        } else {
            activate_incursion_gate_checked(ctx, fleet[0].0, &wt).await;
            let _ = sys_h.step_manual(2.0).await;
            tokio::task::yield_now().await;
        }
    }
    assert!(completed, "incursion site {site_id} must complete");
}

// parity: feat:pve.incursion-payout
// parity: notify:OnInfluenceUpdate
// parity: notify:OnTaleRemove
#[test]
fn test_incursion_fleet_payout_and_influence_tale_notifications_e2e() {
    let handle = std::thread::Builder::new()
        .name("incursion_fleet_payout".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime")
                .block_on(test_incursion_fleet_payout_and_influence_tale_notifications_e2e_inner());
        })
        .expect("spawn test thread");
    if let Err(e) = handle.join() {
        std::panic::resume_unwind(e);
    }
}

async fn test_incursion_fleet_payout_and_influence_tale_notifications_e2e_inner() {
    let ctx = fresh_player_ctx();
    let ((mut sess1, cid1, ship1, guns1, bast1), (mut sess2, cid2, ship2, guns2, cyno_mod), (mut titan_sess, titan_cid, titan_id, titan_guns, dd_mod), (d1, d2, d3)) = tokio::join!(
        Box::pin(async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_101, "inc_pilot_u1", "Incursion Runner", JITA_SYS).await;
            fund_pilot_isk(&ctx, &mut s, 20).await;
            let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 28_659, 3057, 262, 4, 40).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[33_400]).await;
            let bast = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 33_400, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(bast), PyRep::Integer(ship), PyRep::Integer(31)]).await;
            (s, cid, ship, guns, bast)
        }),
        Box::pin(async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_102, "inc_pilot_u2", "Incursion Wing", JITA_SYS).await;
            fund_pilot_isk(&ctx, &mut s, 20).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[22_428, 21_096]).await;
            let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 22_428, 3057, 262, 4, 40).await;
            let cyno_mod = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 21_096, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(cyno_mod), PyRep::Integer(ship), PyRep::Integer(31)]).await;
            let ozone = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 16_273, 1_500).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(ozone), PyRep::Integer(ship), PyRep::Integer(5)]).await;
            (s, cid, ship, guns, cyno_mod)
        }),
        Box::pin(async {
            let (mut s, cid, _) = create_player_pilot(&ctx, 52_103, "inc_titan_u3", "Incursion Avatar", JITA_SYS).await;
            fund_pilot_isk(&ctx, &mut s, 120).await;
            ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[11_567, 40_631]).await;
            let (titan_id, titan_guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 11_567, 37_298, 17_686, 6, 5_000).await;
            let dd_mod = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 40_631, 1).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(dd_mod), PyRep::Integer(titan_id), PyRep::Integer(33)]).await;
            let iso_bay = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 16_274, 200_000).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(iso_bay), PyRep::Integer(titan_id), PyRep::Integer(133)]).await;
            let iso_cargo = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 16_274, 1_500).await;
            rpc_ok(&ctx, &mut s, "invbroker", "Add", &[PyRep::Integer(iso_cargo), PyRep::Integer(titan_id), PyRep::Integer(5)]).await;
            (s, cid, titan_id, titan_guns, dd_mod)
        }),
        Box::pin(async {
            let setup_dread = |uid: u64, uname: &'static str, cname: &'static str| {
                let ctx_ref = &ctx;
                Box::pin(async move {
                    let (mut ds, dcid, _) = create_player_pilot(ctx_ref, uid, uname, cname, JITA_SYS).await;
                    fund_pilot_isk(ctx_ref, &mut ds, 20).await;
                    let (did, dguns) = buy_fit_combat_ship_with_ammo(ctx_ref, &mut ds, dcid, JITA_STATION, 19_720, 37_298, 17_686, 3, 100).await;
                    ensure_skills_for_types(ctx_ref, &mut ds, dcid, JITA_STATION, &[20_280]).await;
                    let bay = buy_item_at_station(ctx_ref, &mut ds, dcid, JITA_STATION, 16_274, 30_000).await;
                    rpc_ok(ctx_ref, &mut ds, "invbroker", "Add", &[PyRep::Integer(bay), PyRep::Integer(did), PyRep::Integer(133)]).await;
                    let cargo_iso = buy_item_at_station(ctx_ref, &mut ds, dcid, JITA_STATION, 16_274, 1_000).await;
                    rpc_ok(ctx_ref, &mut ds, "invbroker", "Add", &[PyRep::Integer(cargo_iso), PyRep::Integer(did), PyRep::Integer(5)]).await;
                    let stront = buy_item_at_station(ctx_ref, &mut ds, dcid, JITA_STATION, 16_275, 550).await;
                    rpc_ok(ctx_ref, &mut ds, "invbroker", "Add", &[PyRep::Integer(stront), PyRep::Integer(did), PyRep::Integer(5)]).await;
                    let sm = buy_item_at_station(ctx_ref, &mut ds, dcid, JITA_STATION, 20_280, 1).await;
                    rpc_ok(ctx_ref, &mut ds, "invbroker", "Add", &[PyRep::Integer(sm), PyRep::Integer(did), PyRep::Integer(30)]).await;
                    (ds, dcid, did, dguns, sm)
                })
            };
            tokio::join!(
                setup_dread(52_104, "inc_dr1", "Incursion Dread 1"),
                setup_dread(52_105, "inc_dr2", "Incursion Dread 2"),
                setup_dread(52_106, "inc_dr3", "Incursion Dread 3"),
            )
        }),
    );
    let mut d_pilots = vec![d1, d2, d3];

    let inc_const: u32 = 20_000_124;
    let mid_sys: SolarSystemId = 30_001_385;
    assert!(eligible_incursion_constellations(&ctx).iter().any(|&(c, _)| c == inc_const));
    with_incursion_reg(&ctx, |reg| seed_incursion_for_constellation(&ctx, reg, inc_const));
    ensure_special_sites_spawned(&ctx).await;

    let (vg_sys, vg_site_id, hq_sys, hq_site_id, ms_site_id) = read_pve_special_reg(&ctx, |reg| {
        let inc = &reg.incursions[&inc_const];
        let vg = inc.sites.iter().find(|s| s.tier == "Vanguard" && s.boss_type_id == 3492).or_else(|| inc.sites.iter().find(|s| s.tier == "Vanguard")).expect("Vanguard site");
        let hq = inc.sites.iter().find(|s| s.tier == "Headquarters" && s.dungeon_id == 5171).or_else(|| inc.sites.iter().find(|s| s.tier == "Headquarters")).expect("HQ site");
        let ms = inc.sites.iter().find(|s| s.tier == "Mothership").expect("Mothership site");
        (vg.solar_system_id, vg.site_id.clone(), hq.solar_system_id, hq.site_id.clone(), ms.site_id.clone())
    });

    // 1. Solo Vanguard run (1 pilot < min_pilots=5 => 0.20x payout scale) + OnInfluenceUpdate
    undock_from_station(&ctx, &mut sess1, JITA_SYS).await;
    fly_stargates_to(&ctx, &mut sess1, vg_sys).await;
    let _ = drain_all_notifications(&ctx, &mut sess1, cid1);
    let bal0 = ctx.db.get_character(cid1).unwrap().balance.raw_cents();
    clear_incursion_site(&ctx, &mut [(&mut sess1, ship1, &guns1)], vg_sys, inc_const, &vg_site_id, None).await;
    let bal1 = ctx.db.get_character(cid1).unwrap().balance.raw_cents();
    let isk_solo = bal1 - bal0;
    assert!(isk_solo > 0, "solo Vanguard clear must credit scaled ISK payout");
    let notes1 = drain_all_notifications(&ctx, &mut sess1, cid1);
    assert!(notes1.iter().any(|(ev, _)| ev == "OnInfluenceUpdate"), "site completion must emit OnInfluenceUpdate");

    // 2. Form fleet; stage Avatar + 3 Dreadnoughts at midpoint cyno, then 2-pilot fleet Vanguard run => 2x solo payout!
    let inc_fleet_rep = rpc_ok(&ctx, &mut sess1, "fleetMgr", "CreateFleet", &[]).await;
    assert!(
        extract_fleet_id(&inc_fleet_rep) > 0,
        "fleetMgr.CreateFleet must return valid fleetID: {inc_fleet_rep:?}"
    );
    for (fcid, fsess) in [(cid2, &mut sess2), (titan_cid, &mut titan_sess)] {
        invite_fleet_member_checked(&ctx, &mut sess1, &[PyRep::Integer(fcid), PyRep::Integer(4)]).await;
        accept_fleet_invite_checked(&ctx, fsess, None).await;
    }
    for (ds, dcid, _, _, _) in &mut d_pilots {
        invite_fleet_member_checked(&ctx, &mut sess1, &[PyRep::Integer(*dcid), PyRep::Integer(4)]).await;
        accept_fleet_invite_checked(&ctx, ds, None).await;
    }
    undock_from_station(&ctx, &mut sess2, JITA_SYS).await;
    fly_stargates_to(&ctx, &mut sess2, mid_sys).await;
    ctx.advance_secs(35);
    let cyno_d = bind_service(&ctx, &mut sess2, "dogmaIM", PyRep::Integer(ship2)).await as u64;
    let cyno1 = ctx.dispatch_rpc(&mut sess2, "dogmaIM", Some(cyno_d), "Activate", &[PyRep::Integer(cyno_mod), PyRep::String("cynosuralGeneration".into())], &HashMap::new(), None).await.unwrap();
    let beacon1 = kv_get(&cyno1, "beaconID").and_then(|v| v.as_i64()).expect("midpoint cyno beacon");

    rpc_ok(&ctx, &mut titan_sess, "stationSvc", "Undock", &[]).await;
    for (ds, _, _, _, _) in &mut d_pilots { rpc_ok(&ctx, ds, "stationSvc", "Undock", &[]).await; }
    let _ = ctx.systems.get_or_spawn(JITA_SYS).step_manual(2.0).await;
    ctx.advance_secs(32);
    for s_ref in std::iter::once(&mut titan_sess).chain(d_pilots.iter_mut().map(|d| &mut d.0)) {
        let jita_b = bind_service(&ctx, s_ref, "beyonce", PyRep::Integer(i64::from(JITA_SYS))).await as u64;
        ctx.dispatch_rpc(s_ref, "beyonce", Some(jita_b), "CmdJumpToFleetModuleBeacon", &[PyRep::Integer(cid2), PyRep::Integer(i64::from(mid_sys)), PyRep::Integer(beacon1)], &HashMap::new(), None).await.unwrap();
        assert_eq!(s_ref.solar_system_id, Some(mid_sys));
    }
    for (ds, _, _, _, _) in &mut d_pilots { rpc_ok(&ctx, ds, "fleetMgr", "LeaveFleet", &[]).await; }
    toggle_bound_module_checked(&ctx, &mut sess2, None, cyno_mod, false).await;
    let _ = ctx.systems.get_or_spawn(mid_sys).step_manual(605.0).await;
    ctx.advance_secs(5_000);

    fly_stargates_to(&ctx, &mut sess2, vg_sys).await;
    move_ship_to_ball(&ctx, &mut sess2, vg_sys, ship2, "dungeon", PyRep::String(vg_site_id.clone())).await;
    clear_incursion_site(&ctx, &mut [(&mut sess1, ship1, &guns1), (&mut sess2, ship2, &guns2)], vg_sys, inc_const, &vg_site_id, None).await;
    let bal2 = ctx.db.get_character(cid1).unwrap().balance.raw_cents();
    let isk_duo = bal2 - bal1;
    assert_eq!(isk_duo, isk_solo * 2, "2-pilot fleet on Vanguard grid must earn 2x solo payout per curve");

    // 3. Clear 4 HQ sites -> influence 0.0 drops cyno jammer; then light cyno & jump Avatar + 3 Dreadnoughts
    ctx.advance_secs(62);
    tokio::join!(
        fly_stargates_to(&ctx, &mut sess1, hq_sys),
        fly_stargates_to(&ctx, &mut sess2, hq_sys),
    );
    move_ship_to_ball(&ctx, &mut sess1, hq_sys, ship1, "dungeon", PyRep::String(hq_site_id.clone())).await;
    let d1_oid = bind_service(&ctx, &mut sess1, "dogmaIM", PyRep::Integer(ship1)).await as u64;
    toggle_bound_module_checked(&ctx, &mut sess1, Some(d1_oid), bast1, true).await;
    for _hq_i in 0..4 {
        clear_incursion_site(&ctx, &mut [(&mut sess1, ship1, &guns1)], hq_sys, inc_const, &hq_site_id, None).await;
    }
    let hq_sys_h_deact = ctx.systems.get_or_spawn(hq_sys);
    if hq_sys_h_deact.has_module_cycle(ship1, bast1).await {
        toggle_bound_module_checked(&ctx, &mut sess1, Some(d1_oid), bast1, false).await;
        let _ = hq_sys_h_deact.step_manual(62.0).await;
    }
    assert!(read_pve_special_reg(&ctx, |reg| reg.incursions[&inc_const].mothership_spawned));

    for (ds, dcid, _, _, _) in &mut d_pilots {
        invite_fleet_member_checked(&ctx, &mut sess1, &[PyRep::Integer(*dcid), PyRep::Integer(4)]).await;
        accept_fleet_invite_checked(&ctx, ds, None).await;
    }
    move_ship_to_ball(&ctx, &mut sess2, hq_sys, ship2, "dungeon", PyRep::String(hq_site_id.clone())).await;
    ctx.advance_secs(35);
    let cyno2 = ctx.dispatch_rpc(&mut sess2, "dogmaIM", Some(cyno_d), "Activate", &[PyRep::Integer(cyno_mod), PyRep::String("cynosuralGeneration".into())], &HashMap::new(), None).await.unwrap();
    let beacon2 = kv_get(&cyno2, "beaconID").and_then(|v| v.as_i64()).expect("HQ cyno beacon");
    let hq_sys_h = ctx.systems.get_or_spawn(hq_sys);
    for s_ref in std::iter::once(&mut titan_sess).chain(d_pilots.iter_mut().map(|d| &mut d.0)) {
        let mid_b = bind_service(&ctx, s_ref, "beyonce", PyRep::Integer(i64::from(mid_sys))).await as u64;
        ctx.dispatch_rpc(s_ref, "beyonce", Some(mid_b), "CmdJumpToFleetModuleBeacon", &[PyRep::Integer(cid2), PyRep::Integer(i64::from(hq_sys)), PyRep::Integer(beacon2)], &HashMap::new(), None).await.unwrap();
        assert_eq!(s_ref.solar_system_id, Some(hq_sys));
        let hq_b = bind_service(&ctx, s_ref, "beyonce", PyRep::Integer(i64::from(hq_sys))).await as u64;
        ctx.dispatch_rpc(
            s_ref,
            "beyonce",
            Some(hq_b),
            "CmdSetSpeedFraction",
            &[PyRep::Real(0.1)],
            &HashMap::new(),
            None,
        )
        .await
        .expect("CmdSetSpeedFraction after HQ cyno jump must succeed");
    }
    let _ = hq_sys_h.step_manual(2.0).await;
    for s_ref in std::iter::once(&mut titan_sess).chain(d_pilots.iter_mut().map(|d| &mut d.0)) {
        let hq_b = bind_service(&ctx, s_ref, "beyonce", PyRep::Integer(i64::from(hq_sys))).await as u64;
        ctx.dispatch_rpc(s_ref, "beyonce", Some(hq_b), "CmdStop", &[], &HashMap::new(), None)
            .await
            .expect("CmdStop after HQ cyno jump must succeed");
    }
    let _ = hq_sys_h.step_manual(1.0).await;

    // 4. Marauder + Black Ops + Avatar clear Mothership escorts, subcaps pull back, 3 Sieged Dreads + Avatar fire Doomsday & destroy Kundalini -> OnTaleRemove
    let _ = drain_all_notifications(&ctx, &mut sess1, cid1);
    let ms_escorts = read_pve_special_reg(&ctx, |reg| {
        reg.incursions[&inc_const].sites.iter().find(|s| s.site_id == ms_site_id).unwrap().escort_spawns.iter().filter(|e| !e.destroyed).map(|e| e.npc_ball_id).collect::<Vec<_>>()
    });
    fleet_engage_targets_parallel(&ctx, &mut [(&mut sess1, ship1, &guns1), (&mut sess2, ship2, &guns2), (&mut titan_sess, titan_id, &titan_guns)], hq_sys, &ms_escorts, "dungeon", PyRep::String(ms_site_id.clone())).await;
    move_ship_to_ball(&ctx, &mut sess1, hq_sys, ship1, "dungeon", PyRep::String(hq_site_id.clone())).await;
    move_ship_to_ball(&ctx, &mut titan_sess, hq_sys, titan_id, "dungeon", PyRep::String(ms_site_id.clone())).await;
    for (ds, _, did, _, sm) in &mut d_pilots {
        move_ship_to_ball(&ctx, ds, hq_sys, *did, "dungeon", PyRep::String(ms_site_id.clone())).await;
        let d_oid = bind_service(&ctx, ds, "dogmaIM", PyRep::Integer(*did)).await as u64;
        ctx.dispatch_rpc(ds, "dogmaIM", Some(d_oid), "Activate", &[PyRep::Integer(*sm)], &HashMap::new(), None).await.unwrap();
    }
    let [(ref mut s3, _, d1, ref dg1, _), (ref mut s4, _, d2, ref dg2, _), (ref mut s5, _, d3, ref dg3, _)] = d_pilots.as_mut_slice() else { unreachable!() };
    clear_incursion_site(&ctx, &mut [(s3, *d1, dg1), (s4, *d2, dg2), (s5, *d3, dg3)], hq_sys, inc_const, &ms_site_id, Some((&mut titan_sess, titan_id, &titan_guns, dd_mod))).await;
    assert!(read_pve_special_reg(&ctx, |reg| reg.incursions[&inc_const].mothership_defeated));

    let mut notes_end = drain_all_notifications(&ctx, &mut sess1, cid1);
    advance_pve_special_clock(&ctx, INCURSION_WITHDRAWAL_DURATION_SEC + 5);
    notes_end.extend(drain_all_notifications(&ctx, &mut sess1, cid1));
    assert!(notes_end.iter().any(|(ev, _)| ev == "OnTaleRemove"), "defeating Kundalini Manifest / ending incursion must emit OnTaleRemove");
    assert_eq!(read_pve_special_reg(&ctx, |reg| reg.incursions[&inc_const].state.clone()), "Ended");

    let ctx2 = reload_ctx_from_sqlite(&ctx);
    let (mut sess_r, _) = login_existing_player(&ctx2, 52_199, "inc_pilot_u1", "inc_pilot_u1-secret", cid1).await;
    let logs2 = rpc_ok(&ctx2, &mut sess_r, "incursion", "UpdateIncursionLPLog", &[]).await;
    assert!(matches!(&logs2, PyRep::List(rows) if rows.len() >= 6), "incursion LP history must persist in SQLite");
}

// parity: feat:pve.homefront-ops
// parity: rpc:dungeonInstanceCacheMgr.GetHomefrontSiteInstances
#[tokio::test]
async fn test_homefront_multi_role_ops_and_five_pilot_role_cap_e2e() {
    use eve_server::services::pve_homefront_sites::{
        activate_homefront_acceleration_gate, complete_homefront_operation_and_pay,
        get_homefront_runtime_state, metaliminal_mine_mutanite, raid_deliver_cargo_to_freighter,
        raid_tackle_and_destroy_hauler, record_homefront_combat_and_logistics,
        spawn_homefront_site_for_dungeon,
    };

    let ctx = fresh_player_ctx();
    let _ = eve_server::world_seeder::seed_full_market_catalog(&ctx.db, &ctx.sde);

    // Provision 8 station-born pilots who buy real ships from Jita market, assemble, board, and undock:
    // - 5 Moas (623, T1 Empire Cruisers w/ turrets) + 1 Venture (32880) + 1 Tayra (649) + 1 Cerberus (11993, T2 HAC restricted)
    let dps_names = [
        "Homefront Alpha",
        "Homefront Bravo",
        "Homefront Charlie",
        "Homefront Delta",
        "Homefront Echo",
    ];
    let mut combat_fleet: Vec<(eve_machonet::SessionState, i64, i64, Vec<i64>)> = Vec::new();
    for (idx, char_name) in dps_names.iter().enumerate() {
        let user = format!("hf_cap_dps_{idx}");
        let (mut s, cid, _) = create_player_pilot(&ctx, 52_300 + idx as u64, &user, char_name, JITA_SYS).await;
        fund_pilot_isk(&ctx, &mut s, 25).await;
        let (ship, guns) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 623, 3057, 262, 4, 40).await;
        undock_from_station(&ctx, &mut s, JITA_SYS).await;
        combat_fleet.push((s, cid, ship, guns));
    }

    let (mut sq_sess, sq_cid, sq_ship) = {
        let (mut s, cid, _) = create_player_pilot(&ctx, 52_310, "hf_tayra_p", "Tayra Hauler", JITA_SYS).await;
        fund_pilot_isk(&ctx, &mut s, 25).await;
        let (ship, _) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 649, 0, 0, 0, 0).await;
        undock_from_station(&ctx, &mut s, JITA_SYS).await;
        (s, cid, ship)
    };
    let (mut ven_sess, ven_cid, ven_ship) = {
        let (mut s, cid, _) = create_player_pilot(&ctx, 52_311, "hf_venture_p", "Venture Miner", JITA_SYS).await;
        fund_pilot_isk(&ctx, &mut s, 25).await;
        let (ship, _) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 32_880, 0, 0, 0, 0).await;
        ensure_skills_for_types(&ctx, &mut s, cid, JITA_STATION, &[483]).await;
        let miner_id = buy_item_at_station(&ctx, &mut s, cid, JITA_STATION, 483, 1).await;
        rpc_ok(
            &ctx,
            &mut s,
            "invbroker",
            "Add",
            &[PyRep::Integer(miner_id), PyRep::Integer(ship), PyRep::Integer(27)],
        )
        .await;
        undock_from_station(&ctx, &mut s, JITA_SYS).await;
        (s, cid, ship)
    };
    let (hac_sess, _hac_cid, hac_ship) = {
        let (mut s, cid, _) = create_player_pilot(&ctx, 52_312, "hf_hac_p", "Cerberus Blocked", JITA_SYS).await;
        fund_pilot_isk(&ctx, &mut s, 40).await;
        let (ship, _) = buy_fit_combat_ship_with_ammo(&ctx, &mut s, cid, JITA_STATION, 11_993, 0, 0, 0, 0).await;
        undock_from_station(&ctx, &mut s, JITA_SYS).await;
        (s, cid, ship)
    };

    // Form fleet of 7 pilots (exceeds canonical 5-pilot role cap)
    let fleet_rep = rpc_ok(
        &ctx,
        &mut combat_fleet[0].0,
        "fleetMgr",
        "CreateFleet",
        &[PyRep::String("Homefront Overcap Raid".into())],
    )
    .await;
    let fleet_id = extract_fleet_id(&fleet_rep);
    let wing_cids: Vec<i64> = combat_fleet[1..]
        .iter()
        .map(|(_, cid, _, _)| *cid)
        .chain([sq_cid, ven_cid])
        .collect();
    for cid in wing_cids {
        invite_fleet_member_checked(
            &ctx,
            &mut combat_fleet[0].0,
            &[PyRep::Integer(cid), PyRep::Integer(4)],
        )
        .await;
    }
    for (s_ref, _, _, _) in combat_fleet[1..].iter_mut() {
        accept_fleet_invite_checked(&ctx, s_ref, Some(fleet_id)).await;
    }
    accept_fleet_invite_checked(&ctx, &mut sq_sess, Some(fleet_id)).await;
    accept_fleet_invite_checked(&ctx, &mut ven_sess, Some(fleet_id)).await;

    // 1. Spawn Raid (10347) in Jita, move ships within outer gate range, verify Cerberus (11993) rejected and Moas + Tayra + Venture admitted
    let raid_st = spawn_homefront_site_for_dungeon(&ctx, JITA_SYS, 10_347).expect("spawn Raid E2E");
    let jita_h = ctx.systems.get_or_spawn(JITA_SYS);
    let gate_pos = raid_st.site_position + DVec3::new(350.0, 0.0, 0.0);
    let _ = jita_h.set_ball_position(hac_ship, gate_pos).await;
    let gate_err = activate_homefront_acceleration_gate(&ctx, &hac_sess, raid_st.instance_id)
        .await
        .expect_err("Cerberus T2 HAC must fail Homefront gate");
    assert_eq!(gate_err.code, "ShipRestrictedByGate");

    for (s, _, ship_id, _) in &combat_fleet {
        let _ = jita_h.set_ball_position(*ship_id, gate_pos).await;
        activate_homefront_acceleration_gate(&ctx, s, raid_st.instance_id).await.unwrap();
    }
    let _ = jita_h.set_ball_position(sq_ship, gate_pos).await;
    activate_homefront_acceleration_gate(&ctx, &sq_sess, raid_st.instance_id).await.unwrap();
    let _ = jita_h.set_ball_position(ven_ship, gate_pos).await;
    activate_homefront_acceleration_gate(&ctx, &ven_sess, raid_st.instance_id).await.unwrap();

    // Combat pilots actually engage spawned Homefront escort NPC via turret fire before role settlement
    let live_raid = get_homefront_runtime_state(&ctx, raid_st.instance_id).expect("live Raid state");
    let mut escort_id = None;
    for &bid in &live_raid.spawned_ball_ids {
        if bid != live_raid.dispatch_boss_ball_id
            && eve_server::services::combat_crimewatch::get_extended_npc(&ctx, JITA_SYS, bid)
                .is_some_and(|npc| npc.archetype == "HomefrontHostile")
            && jita_h
                .get_combat_state(bid)
                .await
                .ok()
                .flatten()
                .is_some_and(|cs| !cs.is_tethered)
        {
            escort_id = Some(bid);
            break;
        }
    }
    let escort_id = escort_id.expect("spawned Raid escort");
    let mut combat_fleet_refs: Vec<(&mut eve_machonet::SessionState, i64, &[i64])> = combat_fleet
        .iter_mut()
        .map(|(s, _, sh, g)| (s, *sh, g.as_slice()))
        .collect();
    fleet_engage_targets_parallel(
        &ctx,
        &mut combat_fleet_refs,
        JITA_SYS,
        &[escort_id],
        "dungeon",
        PyRep::Integer(raid_st.instance_id),
    )
    .await;

    // Complete Raid multi-role objectives across all 7 contributors -> integer IskCents floor dilution ((15M * 100 * 5) / 7 cents each)
    let bal_before: HashMap<i64, i64> = ctx.db.with_snapshot(|s| {
        combat_fleet
            .iter()
            .map(|(_, cid, _, _)| (*cid, s.characters[cid].balance.raw_cents()))
            .chain([
                (sq_cid, s.characters[&sq_cid].balance.raw_cents()),
                (ven_cid, s.characters[&ven_cid].balance.raw_cents()),
            ])
            .collect()
    });
    for (s, _, _, _) in &combat_fleet {
        record_homefront_combat_and_logistics(&ctx, s, raid_st.instance_id, 2_000.0, 0.0).unwrap();
    }
    for _ in 0..4 {
        raid_tackle_and_destroy_hauler(&ctx, &ven_sess, raid_st.instance_id, true, 2_500.0).unwrap();
        raid_deliver_cargo_to_freighter(&ctx, &sq_sess, raid_st.instance_id).unwrap();
    }
    let summary = complete_homefront_operation_and_pay(&ctx, &sq_sess, raid_st.instance_id)
        .await
        .expect("complete 7-pilot Raid");
    assert_eq!(summary.optimal_fleet_size, 5);
    assert_eq!(summary.eligible_pilot_count, 7);
    let expected_cents = eve_db::IskCents::from_raw_cents((15_000_000_i64 * 100 * 5) / 7);
    assert_eq!(summary.total_fleet_isk_cents.raw_cents(), expected_cents.raw_cents() * 7);
    assert_eq!(summary.total_fleet_isk, (expected_cents.raw_cents() * 7) / 100);
    ctx.db.with_snapshot(|s| {
        for cid in bal_before.keys() {
            let delta_cents = s.characters[cid].balance.raw_cents() - bal_before[cid];
            assert_eq!(
                delta_cents,
                expected_cents.raw_cents(),
                "pilot {cid} must receive floored diluted 5/7 share in IskCents"
            );
        }
    });

    // 2. Spawn Metaliminal Meteoroid (10312) in Jita and verify solo Venture clears 5,000 units for (4/5)^4 * 12M = 4,915,200 ISK
    let met_st = spawn_homefront_site_for_dungeon(&ctx, JITA_SYS, 10_312).expect("spawn Metaliminal E2E");
    let _ = jita_h
        .set_ball_position(ven_ship, met_st.site_position + DVec3::new(350.0, 0.0, 0.0))
        .await;
    activate_homefront_acceleration_gate(&ctx, &ven_sess, met_st.instance_id).await.unwrap();
    let bal_ven_before = ctx.db.with_snapshot(|s| s.characters[&ven_cid].balance.raw_cents());
    metaliminal_mine_mutanite(&ctx, &ven_sess, met_st.instance_id, 5_000, 0).unwrap();
    let met_sum = complete_homefront_operation_and_pay(&ctx, &ven_sess, met_st.instance_id).await.unwrap();
    assert_eq!(met_sum.total_fleet_isk, 4_915_200);
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            s.characters[&ven_cid].balance.raw_cents() - bal_ven_before,
            eve_db::IskCents::from_isk(4_915_200).raw_cents()
        );
    });
    assert!(get_homefront_runtime_state(&ctx, met_st.instance_id).is_some_and(|st| st.completed));

    // Reload SQLite and verify Homefront wallet journal payouts survived persistence
    let ctx_reloaded = reload_ctx_from_sqlite(&ctx);
    ctx_reloaded.db.with_snapshot(|s| {
        assert!(
            s.wallet_journal.iter().any(|j| {
                j.character_id == sq_cid
                    && j.entry_type == "CorporateRewardPayout"
                    && j.amount == expected_cents
            }),
            "Homefront CorporateRewardPayout journal entry must persist across SQLite reload"
        );
    });
}
