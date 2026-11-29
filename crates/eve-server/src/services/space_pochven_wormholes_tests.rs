//! Unit tests for `space_pochven_wormholes` (Pochven topology, wormhole geometry, filament candidates, static WHs, guard spawns).

#![forbid(unsafe_code)]

use super::*;
use crate::combat::npc_ai::npc_test_helpers::get_npc_entity;
use crate::services::fleet_social::fleet_social_fleet_ops::fleet_social_fleet_ops_tests::{
    clone_char_with, test_ctx_with_clock,
};

fn wh_sig(
    sig_id: &str,
    sys_id: u32,
    dest: u32,
    tid: Option<u32>,
    type_name: &str,
    pos: [f64; 3],
    created_unix: u64,
    lifetime_seconds: u64,
) -> CosmicSignatureRecord {
    CosmicSignatureRecord {
        signature_id: sig_id.into(),
        solar_system_id: sys_id,
        sig_group: "Wormhole".into(),
        type_name: type_name.into(),
        position: pos,
        signal_strength: 1.0,
        wormhole_type_id: tid,
        destination_system_id: Some(dest),
        created_unix,
        lifetime_seconds,
        max_mass_kg: 1e9,
        remaining_mass_kg: 1e9,
        max_jump_mass_kg: 1e8,
        collapsed: false,
    }
}

async fn wake_jump(ctx: &ServerContext, sys_id: u32) -> crate::system_actor::SystemHandle {
    ctx.systems
        .wake_for_session_arrival_async(sys_id, crate::system_actor::SessionArrivalWakeReason::Jump)
        .await
        .expect("wake system")
}

async fn has_ball(h: &crate::system_actor::SystemHandle, id: i64) -> bool {
    h.get_ball_snapshot(id).await.ok().flatten().is_some()
}

#[test]
fn pochven_wormhole_detection_position_and_neighbor_topology() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let (border, internal, home) = pochven_topology_pools(&ctx.sde);
    assert_eq!(border.len(), 6);
    assert_eq!(internal.len(), 18);
    assert_eq!(home.len(), 3);
    for &b in &border {
        assert!(!internal.contains(&b));
        assert!(!home.contains(&b));
    }

    let poch_sys = border[0];
    let mut sig = wh_sig("PCH-101", 30_000_142, 30_000_144, Some(26_272), "Wormhole", [1_000.0, 2_000.0, 3_000.0], 100, 3600);
    assert!(!is_pochven_wormhole(&ctx.sde, &sig));
    assert_eq!(
        pochven_wormhole_ball_position(&ctx.sde, &sig),
        DVec3::new(1_000.0, 2_000.0, 3_000.0)
    );

    // Pochven wormhole type ID -> true and +30km X offset
    sig.wormhole_type_id = Some(56_026);
    assert!(is_pochven_wormhole(&ctx.sde, &sig));
    assert_eq!(
        pochven_wormhole_ball_position(&ctx.sde, &sig),
        DVec3::new(31_000.0, 2_000.0, 3_000.0)
    );

    // Pochven destination system -> true even with generic K162 type
    sig.wormhole_type_id = Some(26_272);
    sig.destination_system_id = Some(poch_sys);
    assert!(is_pochven_wormhole(&ctx.sde, &sig));

    // Neighbors within 5 LY of a Pochven system
    let k_neighbors = pochven_kspace_neighbors_within_ly(&ctx.sde, poch_sys, 5.0);
    assert!(!k_neighbors.is_empty());
    for &kn in &k_neighbors {
        assert!(kn < 31_000_000 && kn != 30_100_000);
        assert_ne!(ctx.sde.solar_systems[&kn].region_id, POCHVEN_REGION_ID);
    }

    // Reverse lookup from a K-space neighbor finds a Pochven system
    let rev = nearest_pochven_system_within_ly(&ctx.sde, k_neighbors[0], 5.0, 0)
        .expect("K-space neighbor within 5 LY of Pochven");
    assert_eq!(ctx.sde.solar_systems[&rev].region_id, POCHVEN_REGION_ID);

    // Invalid inputs return empty / None
    assert!(pochven_kspace_neighbors_within_ly(&ctx.sde, 99_999_999, 5.0).is_empty());
    assert_eq!(nearest_pochven_system_within_ly(&ctx.sde, poch_sys, 5.0, 0), None);
    assert_eq!(nearest_pochven_system_within_ly(&ctx.sde, 30_100_000, 5.0, 0), None);
    assert_eq!(nearest_pochven_system_within_ly(&ctx.sde, 31_000_005, 5.0, 0), None);
    assert_eq!(nearest_pochven_system_within_ly(&ctx.sde, k_neighbors[0], 0.0, 0), None);
}

#[test]
fn pochven_filament_candidates_and_static_wormholes() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let (border, internal, home) = pochven_topology_pools(&ctx.sde);
    let poch_sys = border[0];
    let char_id = 910_201_i64;

    ctx.db.with_mut_snapshot(|snap| {
        let ch = clone_char_with(snap, char_id, "Trig Traveler", 98_000_001, poch_sys, 100_000_001);
        snap.characters.insert(char_id, ch);
    });

    // Without >= 6.0 Triglavian standing, Home-5/15 (56080..=56081) fails
    assert_eq!(
        resolve_pochven_filament_candidates(&ctx, 56_080, 30_000_142, char_id)
            .unwrap_err()
            .code,
        "SystemCheck_JumpFailed_StandingsTooLow"
    );

    // Krai filaments (56070, 56072, 56074) exclude home systems when standing < 6.0
    for ftid in [56_070, 56_072, 56_074] {
        let cands = resolve_pochven_filament_candidates(&ctx, ftid, 30_000_142, char_id).unwrap();
        assert_eq!(cands.len(), 8);
        assert!(cands.iter().all(|s| !home.contains(s)));
    }

    // Border, Internal, Extraction, Devana, and fallback
    assert_eq!(
        resolve_pochven_filament_candidates(&ctx, 56_076, 30_000_142, char_id).unwrap(),
        border
    );
    assert_eq!(
        resolve_pochven_filament_candidates(&ctx, 56_078, 30_000_142, char_id).unwrap(),
        internal
    );
    assert!(!resolve_pochven_filament_candidates(&ctx, 56_065, poch_sys, char_id).unwrap().is_empty());
    assert!(!resolve_pochven_filament_candidates(&ctx, 56_068, poch_sys, char_id).unwrap().is_empty());
    assert_eq!(
        resolve_pochven_filament_candidates(&ctx, 99_999, 30_000_142, char_id).unwrap(),
        border
    );

    // With Triglavian standing >= 6.0, Home filament returns the 3 home systems and Krai has 9
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&char_id).unwrap().standings.insert(500_026, 7.0);
    });
    assert_eq!(
        resolve_pochven_filament_candidates(&ctx, 56_080, 30_000_142, char_id).unwrap(),
        home
    );
    assert_eq!(
        resolve_pochven_filament_candidates(&ctx, 56_070, 30_000_142, char_id).unwrap().len(),
        9
    );

    // Static wormholes in Pochven system produce C729 and R081
    let statics = pochven_static_wormholes(&ctx.sde, poch_sys, 1, 1_800_000_000);
    assert_eq!(statics.len(), 2);
    assert_eq!(statics[0].wormhole_type_id, Some(56_026));
    assert_eq!(statics[1].wormhole_type_id, Some(56_541));
}

#[tokio::test]
async fn open_pochven_wormhole_spawns_k162_exit_and_side_guards() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let (border, _, _) = pochven_topology_pools(&ctx.sde);
    let poch_sys = border[0];
    let dest_sys = 30_000_142_u32;
    let statics = pochven_static_wormholes(&ctx.sde, poch_sys, 0, 1_800_000_000);
    let mut sig = statics[0].clone();
    sig.destination_system_id = Some(dest_sys);

    let _ = ctx.systems.get_or_spawn(poch_sys);
    let (wh_pos, guards_poch) =
        open_pochven_wormhole_and_spawn_guards(&ctx, poch_sys, &sig, 880_001).await;
    assert_eq!(guards_poch.len(), 6);
    assert!((wh_pos.x - (sig.position[0] + 30_000.0)).abs() < 1e-3);

    // Destination K-space system now has K162 signature
    ctx.db.with_snapshot(|snap| {
        let list = snap.cosmic_signatures.get(&dest_sys).expect("dest sigs");
        assert!(list.iter().any(|s| s.signature_id == format!("K162-{}", sig.signature_id)));
    });

    // K-space side spawns 2 Triglavian guards
    let _ = ctx.systems.get_or_spawn(dest_sys);
    let k_guards = ensure_pochven_side_guards(&ctx, dest_sys, 890_001, DVec3::ZERO, false).await;
    assert_eq!(k_guards.len(), 2);
}

#[tokio::test]
async fn r11_k12_collapsed_pochven_wormhole_skips_spawn_and_guards_have_slim_meta() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let (border, _, _) = pochven_topology_pools(&ctx.sde);
    let poch_sys = border[0];
    let dest_sys = 30_000_142_u32;
    let statics = pochven_static_wormholes(&ctx.sde, poch_sys, 0, 1_800_000_000);
    let mut collapsed_sig = statics[0].clone();
    collapsed_sig.destination_system_id = Some(dest_sys);
    collapsed_sig.collapsed = true;

    let wh_item_id = 889_100_i64;
    let (_wh_pos, no_guards) =
        open_pochven_wormhole_and_spawn_guards(&ctx, poch_sys, &collapsed_sig, wh_item_id).await;
    assert!(no_guards.is_empty());
    let poch_handle = ctx.systems.get_or_spawn(poch_sys);
    assert!(poch_handle.get_ball_snapshot(wh_item_id).await.ok().flatten().is_none());
    ctx.db.with_snapshot(|snap| {
        let k162_id = format!("K162-{}", collapsed_sig.signature_id);
        let has_k162 = snap
            .cosmic_signatures
            .get(&dest_sys)
            .is_some_and(|list| list.iter().any(|s| s.signature_id == k162_id));
        assert!(!has_k162);
    });

    let guards = ensure_pochven_side_guards(&ctx, poch_sys, 889_200, DVec3::ZERO, true).await;
    assert_eq!(guards.len(), 6);
    let guard_entities: Vec<(i64, u32)> = guards
        .iter()
        .map(|&gid| {
            let ent = get_npc_entity(&ctx, gid).expect("guard entity");
            assert_eq!(ent.spawn_group_id, 0);
            (gid, ent.faction_id)
        })
        .collect();
    let guard_metas = poch_handle
        .test_with_ballpark_async(move |bp| {
            guard_entities
                .into_iter()
                .map(|(gid, faction_id)| {
                    let meta = bp.ball_slim_meta.get(&gid).expect("guard slim meta");
                    (
                        faction_id,
                        meta.owner_id,
                        meta.corp_id,
                        meta.category_id,
                        meta.name.is_some(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .await;
    for (faction_id, owner_id, corp_id, category_id, has_name) in guard_metas {
        assert_eq!(owner_id, faction_id as i64);
        assert_eq!(
            corp_id,
            crate::services::combat_crimewatch::combat_npc_ai::resolve_npc_corp_id_for_sde_faction(
                &ctx.sde,
                owner_id,
            )
        );
        assert_eq!(category_id, 11);
        assert!(has_name);
    }
}

#[tokio::test]
async fn cold_system_skips_pochven_guard_and_k162_ball_spawns_without_waking() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let (border, _, _) = pochven_topology_pools(&ctx.sde);
    let cold_sys = 30_000_144_u32;
    let cold_poch_sys = border[0];
    let warm_poch_sys = border[1];
    let cold_dest_sys = 30_000_142_u32;

    // 1. Cold `ensure_pochven_side_guards` returns empty and leaves system cold.
    assert!(ctx.systems.get_handle(cold_sys).is_none());
    let cold_side_guards =
        ensure_pochven_side_guards(&ctx, cold_sys, 895_001, DVec3::ZERO, false).await;
    assert!(cold_side_guards.is_empty());
    assert!(ctx.systems.get_handle(cold_sys).is_none());

    // 2. Cold `open_pochven_wormhole_and_spawn_guards` returns empty and wakes neither side.
    let mut cold_sig = pochven_static_wormholes(&ctx.sde, cold_poch_sys, 0, 1_800_000_000)[0].clone();
    cold_sig.destination_system_id = Some(cold_dest_sys);
    let (cold_wh_pos, cold_wh_guards) =
        open_pochven_wormhole_and_spawn_guards(&ctx, cold_poch_sys, &cold_sig, 895_101).await;
    assert_eq!(cold_wh_pos, pochven_wormhole_ball_position(&ctx.sde, &cold_sig));
    assert!(cold_wh_guards.is_empty());
    assert!(ctx.systems.get_handle(cold_poch_sys).is_none());
    assert!(ctx.systems.get_handle(cold_dest_sys).is_none());
    ctx.db.with_snapshot(|snap| {
        let k162_id = format!("K162-{}", cold_sig.signature_id);
        let has_k162 = snap
            .cosmic_signatures
            .get(&cold_dest_sys)
            .is_some_and(|list| list.iter().any(|s| s.signature_id == k162_id));
        assert!(!has_k162);
    });

    // 3. Warm Pochven system + cold destination system spawns 6 guards, persists K162 DB sig,
    //    and leaves destination system cold.
    let warm_handle = ctx.systems.get_or_spawn(warm_poch_sys);
    let mut warm_sig = pochven_static_wormholes(&ctx.sde, warm_poch_sys, 0, 1_800_000_000)[0].clone();
    warm_sig.destination_system_id = Some(cold_dest_sys);
    let wh_item_id = 895_201_i64;
    let (warm_wh_pos, warm_guards) =
        open_pochven_wormhole_and_spawn_guards(&ctx, warm_poch_sys, &warm_sig, wh_item_id).await;
    assert_eq!(warm_wh_pos, pochven_wormhole_ball_position(&ctx.sde, &warm_sig));
    assert_eq!(warm_guards.len(), 6);
    assert!(warm_handle.get_ball_snapshot(wh_item_id).await.ok().flatten().is_some());
    assert!(ctx.systems.get_handle(cold_dest_sys).is_none());
    ctx.db.with_snapshot(|snap| {
        let list = snap
            .cosmic_signatures
            .get(&cold_dest_sys)
            .expect("persisted destination signatures");
        let k162_id = format!("K162-{}", warm_sig.signature_id);
        let k162 = list
            .iter()
            .find(|s| s.signature_id == k162_id)
            .expect("persisted K162 signature for cold destination");
        assert_eq!(k162.wormhole_type_id, Some(26_272));
        assert_eq!(k162.destination_system_id, Some(warm_poch_sys));
    });
}

#[tokio::test]
async fn kspace_non_wormhole_wake_hydrates_persisted_k162_pochven_wormhole_and_guards() {
    let ctx = test_ctx_with_clock(1_800_000_000);
    let (border, _, _) = pochven_topology_pools(&ctx.sde);
    let (warm_poch_sys, cold_dest_sys) = (border[1], 30_000_142_u32);

    let _ = ctx.systems.get_or_spawn(warm_poch_sys);
    let mut warm_sig = pochven_static_wormholes(&ctx.sde, warm_poch_sys, 0, 1_800_000_000)[0].clone();
    warm_sig.destination_system_id = Some(cold_dest_sys);
    let _ = open_pochven_wormhole_and_spawn_guards(&ctx, warm_poch_sys, &warm_sig, 895_301).await;
    assert!(ctx.systems.get_handle(cold_dest_sys).is_none());

    let dest_handle = wake_jump(&ctx, cold_dest_sys).await;
    let exit_id = wormhole_exit_item_id_for_signature(cold_dest_sys, &warm_sig.signature_id);
    assert!(has_ball(&dest_handle, exit_id).await, "WormholeContentProvider must hydrate persisted K162 ball on arrival");
    for (idx, &expected_tid) in [48_087_u32, 48_092_u32].iter().enumerate() {
        let gid = exit_id.saturating_add(10 + idx as i64);
        let (_, b) = dest_handle.get_ball_snapshot(gid).await.ok().flatten().expect("K162 Triglavian guard ball");
        assert_eq!(b.type_id, expected_tid);
        assert!(get_npc_entity(&ctx, gid).is_some(), "K162 guard NPC entity must register");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pochven_wh_destroyed_guard_persists_across_stop_rewake_and_prunes_on_collapse() {
    let base_t = 1_800_000_000_u64;
    let ctx = test_ctx_with_clock(base_t);
    let (border, _, _) = pochven_topology_pools(&ctx.sde);
    let (warm_poch_sys, cold_dest_sys) = (border[1], 30_000_142_u32);

    let _ = ctx.systems.get_or_spawn(warm_poch_sys);
    let mut warm_sig = pochven_static_wormholes(&ctx.sde, warm_poch_sys, 0, base_t)[0].clone();
    warm_sig.destination_system_id = Some(cold_dest_sys);
    warm_sig.lifetime_seconds = 600;
    let _ = open_pochven_wormhole_and_spawn_guards(&ctx, warm_poch_sys, &warm_sig, 895_401).await;

    let dest_handle = wake_jump(&ctx, cold_dest_sys).await;
    let exit_id = wormhole_exit_item_id_for_signature(cold_dest_sys, &warm_sig.signature_id);
    let (killed_gid, surviving_gid) = (exit_id.saturating_add(10), exit_id.saturating_add(11));
    assert!(has_ball(&dest_handle, killed_gid).await && has_ball(&dest_handle, surviving_gid).await);

    assert!(on_pochven_wormhole_guard_destroyed_core(&ctx.db, &ctx.sde, cold_dest_sys, killed_gid));
    let _ = dest_handle.remove_ball(killed_gid).await;
    assert!(ctx.systems.stop_system(cold_dest_sys).await);
    crate::services::combat_crimewatch::with_mut_combat_runtime(&ctx, |rt| {
        rt.npc_entities.remove(&killed_gid);
        rt.npc_entities.remove(&surviving_gid);
    });

    let rewoken = wake_jump(&ctx, cold_dest_sys).await;
    assert!(!has_ball(&rewoken, killed_gid).await, "destroyed guard must not respawn across stop/re-wake");
    assert!(get_npc_entity(&ctx, killed_gid).is_none());
    assert!(has_ball(&rewoken, surviving_gid).await, "surviving guard must rehydrate");
    assert!(get_npc_entity(&ctx, surviving_gid).is_some());

    ctx.advance_secs(601);
    crate::services::space_destiny::space_docking_cloaking::collapse_expired_wormholes_in_system(&ctx, cold_dest_sys, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        assert!(load_pochven_wh_destroyed_guards(snap).get(&exit_id).is_none(), "collapsed WH must prune destroyed guards");
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pochven_wh_aborted_wake_drops_staged_guard_entities_cleanly() {
    let base_t = 1_800_000_000_u64;
    let ctx = test_ctx_with_clock(base_t);
    let (border, _, _) = pochven_topology_pools(&ctx.sde);
    let (warm_poch_sys, cold_dest_sys) = (border[2], 30_000_144_u32);

    let _ = ctx.systems.get_or_spawn(warm_poch_sys);
    let mut warm_sig = pochven_static_wormholes(&ctx.sde, warm_poch_sys, 0, base_t)[0].clone();
    warm_sig.destination_system_id = Some(cold_dest_sys);
    let _ = open_pochven_wormhole_and_spawn_guards(&ctx, warm_poch_sys, &warm_sig, 895_501).await;
    let exit_id = wormhole_exit_item_id_for_signature(cold_dest_sys, &warm_sig.signature_id);
    let (gid_0, gid_1) = (exit_id.saturating_add(10), exit_id.saturating_add(11));
    assert!(get_npc_entity(&ctx, gid_0).is_none());

    ctx.systems.arm_force_publish_wouldblock_for_test();
    let wake_err = ctx.systems
        .wake_for_session_arrival_async(cold_dest_sys, crate::system_actor::SessionArrivalWakeReason::Jump)
        .await.err().expect("forced publish abort must fail closed");
    assert!(matches!(wake_err, crate::system_actor::SystemActivationError::ConcurrentActivationAborted { .. }));
    assert!(ctx.systems.get_handle(cold_dest_sys).is_none());
    assert!(get_npc_entity(&ctx, gid_0).is_none() && get_npc_entity(&ctx, gid_1).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kspace_pkw_parent_and_pochven_inbound_k162_hydrate_and_persist_guard_kills() {
    let base_t = 1_800_000_000_u64;
    let ctx = test_ctx_with_clock(base_t);
    let (_, internal, _) = pochven_topology_pools(&ctx.sde);
    let (poch_sys, kspace_sys, pkw_sig_id) = (internal[0], 30_000_142_u32, "PKW-901");

    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_signatures.insert(
            kspace_sys,
            vec![wh_sig(pkw_sig_id, kspace_sys, poch_sys, Some(56_026), "Wormhole", [120_000.0, 0.0, 40_000.0], base_t, 3_600)],
        );
        snap.cosmic_signatures.insert(
            poch_sys,
            vec![wh_sig(&format!("K162-{pkw_sig_id}"), poch_sys, kspace_sys, Some(26_272), "Unstable Wormhole (K162)", [-80_000.0, 0.0, 60_000.0], base_t, 3_600)],
        );
    });

    // (1) K-space parent PKW-* hydrates 2 guards and persists guard death across stop/rewake.
    let k_handle = wake_jump(&ctx, kspace_sys).await;
    let pkw_anchor = wormhole_item_id_for_signature(kspace_sys, pkw_sig_id);
    let (k_killed, k_kept) = (pkw_anchor.saturating_add(10), pkw_anchor.saturating_add(11));
    assert!(has_ball(&k_handle, pkw_anchor).await && has_ball(&k_handle, k_killed).await && has_ball(&k_handle, k_kept).await);
    assert!(!has_ball(&k_handle, pkw_anchor.saturating_add(12)).await);
    assert!(on_pochven_wormhole_guard_destroyed_core(&ctx.db, &ctx.sde, kspace_sys, k_killed));
    assert!(ctx.systems.stop_system(kspace_sys).await);
    let k_rewoken = wake_jump(&ctx, kspace_sys).await;
    assert!(!has_ball(&k_rewoken, k_killed).await && has_ball(&k_rewoken, k_kept).await);

    // (2) Pochven inbound K162-PKW-* spawns 6 guards and persists kill of guard idx >= 2.
    let p_handle = wake_jump(&ctx, poch_sys).await;
    let p_exit_anchor = wormhole_exit_item_id_for_signature(poch_sys, pkw_sig_id);
    for idx in 0..6_i64 {
        assert!(has_ball(&p_handle, p_exit_anchor.saturating_add(10 + idx)).await, "missing idx={idx}");
    }
    let (p_killed_high, p_kept_last) = (p_exit_anchor.saturating_add(14), p_exit_anchor.saturating_add(15));
    assert!(on_pochven_wormhole_guard_destroyed_core(&ctx.db, &ctx.sde, poch_sys, p_killed_high));
    assert!(ctx.systems.stop_system(poch_sys).await);
    let p_rewoken = wake_jump(&ctx, poch_sys).await;
    assert!(!has_ball(&p_rewoken, p_killed_high).await, "killed guard idx 4 must stay dead");
    assert!(has_ball(&p_rewoken, p_kept_last).await, "surviving guard idx 5 must rehydrate");
}
