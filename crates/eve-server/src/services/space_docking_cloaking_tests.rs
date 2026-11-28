//! Unit tests for `space_docking_cloaking` (wormhole bucket derivation, lifetime/mass stages, signature seeding, expiry sweeping, and cosmic wormhole jumping).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use eve_db::types::CosmicSignatureRecord;
use eve_db::{InventoryFlag, InventoryItemRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry, WormholeTypeInfo};
use glam::DVec3;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "space_docking_cloaking_extra_unit_tests.rs"]
mod extra_unit_tests;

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

fn clone_type_with(
    sde: &mut Arc<SdeRegistry>,
    base_tid: u32,
    new_tid: u32,
    group_id: u32,
    category_id: u32,
    volume: f64,
    capacity: f64,
    mass: f64,
) {
    let reg = Arc::make_mut(sde);
    let mut rec: InvType = reg.types.values().next().cloned().expect("base sde type");
    if let Some(b) = reg.types.get(&base_tid) {
        rec = b.clone();
    }
    rec.type_id = new_tid;
    rec.group_id = group_id;
    rec.category_id = category_id;
    rec.name = format!("TestType_{new_tid}");
    rec.volume = volume;
    rec.capacity = capacity;
    rec.mass = mass;
    rec.default_attributes.clear();
    reg.types.insert(new_tid, rec);
}

fn make_session(char_id: i64, corp_id: i64, sys_id: Option<u32>, ship_id: Option<i64>) -> SessionState {
    let mut s = SessionState::new(730);
    s.user_id = Some(40);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = sys_id;
    s.ship_id = ship_id;
    s
}

fn make_ship_ball(ship_id: i64, type_id: u32, mass: f64, pos: DVec3) -> Ball {
    Ball {
        id: ship_id,
        type_id,
        position: pos,
        velocity: DVec3::ZERO,
        max_velocity: 350.0,
        inertia: 2.0,
        mass,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }
}

fn sample_wh_sig(
    sig_id: &str,
    wh_type_id: u32,
    created_unix: u64,
    lifetime_seconds: u64,
    max_mass_kg: f64,
    remaining_mass_kg: f64,
) -> CosmicSignatureRecord {
    CosmicSignatureRecord {
        signature_id: sig_id.to_string(),
        solar_system_id: 30000142,
        sig_group: "Wormhole".to_string(),
        type_name: "Wormhole B274".to_string(),
        signal_strength: 100.0,
        position: [10_000.0, 20_000.0, 30_000.0],
        wormhole_type_id: Some(wh_type_id),
        destination_system_id: Some(31000005),
        created_unix,
        lifetime_seconds,
        max_mass_kg,
        remaining_mass_kg,
        max_jump_mass_kg: 5_000_000.0,
        collapsed: false,
    }
}

#[test]
fn derive_wormhole_buckets_covers_destinations_ship_sizes_lifetime_and_mass() {
    let mut ctx = test_ctx();
    let custom_wh_tid = 99_701;
    let reg = Arc::make_mut(&mut ctx.sde);
    reg.wormhole_types.insert(
        custom_wh_tid,
        WormholeTypeInfo {
            type_id: custom_wh_tid,
            name: "Wormhole Test".into(),
            target_system_class: 12, // Thera
            max_stable_time_min: 1440.0,
            max_stable_mass: 2_000_000_000.0,
            mass_regeneration: 0.0,
            max_jump_mass: 5_000_000.0, // Frigate / Destroyer small ship
        },
    );

    let now_u = 1_700_000_000;
    let sig = sample_wh_sig("WHB-001", custom_wh_tid, now_u - 1_000, 86_400, 2_000_000_000.0, 1_500_000_000.0);
    let b = derive_wormhole_buckets(&sig, now_u, &ctx.sde);
    assert_eq!(b.destination_class, "Thera");
    assert_eq!(b.max_ship_size, "Small");
    assert_eq!(b.lifetime_bucket, "<1 day");
    assert_eq!(b.mass_stability_bucket, ">50%");

    // Destabilized mass (< 50%) & < 4h lifetime
    let low_sig = sample_wh_sig("WHB-002", custom_wh_tid, now_u - 80_000, 86_400, 2_000_000_000.0, 600_000_000.0);
    let b_low = derive_wormhole_buckets(&low_sig, now_u, &ctx.sde);
    assert_eq!(b_low.lifetime_bucket, "<4h");
    assert_eq!(b_low.mass_stability_bucket, "<50%");

    // Critical mass (< 10%) & < 1h lifetime
    let crit_sig = sample_wh_sig("WHB-003", custom_wh_tid, now_u - 85_000, 86_400, 2_000_000_000.0, 100_000_000.0);
    let b_crit = derive_wormhole_buckets(&crit_sig, now_u, &ctx.sde);
    assert_eq!(b_crit.lifetime_bucket, "<1h");
    assert_eq!(b_crit.mass_stability_bucket, "<10%");

    // Direct raw bucket checks for XL capital, medium, large, and various system classes
    let xl = derive_wormhole_buckets_raw(30000142, 2_000_000_000.0, 2_000_000_000.0, 2_000_000_000.0, now_u - 10, 100_000, false, now_u, &ctx.sde);
    assert_eq!(xl.destination_class, "High-Sec");
    assert_eq!(xl.max_ship_size, "Extra Large");

    let med = derive_wormhole_buckets_raw(30000142, 50_000_000.0, 2_000_000_000.0, 2_000_000_000.0, now_u - 10, 86_400, false, now_u, &ctx.sde);
    assert_eq!(med.max_ship_size, "Medium");

    let large = derive_wormhole_buckets_raw(30000142, 300_000_000.0, 2_000_000_000.0, 2_000_000_000.0, now_u - 10, 86_400, true, now_u, &ctx.sde);
    assert_eq!(large.max_ship_size, "Large");
    assert_eq!(large.lifetime_bucket, "expired");
}

#[test]
fn compute_wormhole_stages_reports_all_mass_and_lifetime_states() {
    let now_u = 1_700_000_000;
    let healthy = sample_wh_sig("WHS-1", 30001, now_u - 3_600, 100_000, 1_000_000_000.0, 800_000_000.0);
    assert_eq!(compute_wormhole_stages(&healthy, now_u), ("Stable", 1.0, "Healthy", 0, false));

    let decaying = sample_wh_sig("WHS-2", 30001, now_u - 40_000, 100_000, 1_000_000_000.0, 400_000_000.0);
    assert_eq!(
        compute_wormhole_stages(&decaying, now_u),
        ("Destabilized", 0.5, "BeginningToDecay", 1, false)
    );

    let crit = sample_wh_sig("WHS-3", 30001, now_u - 90_000, 100_000, 1_000_000_000.0, 50_000_000.0);
    assert_eq!(
        compute_wormhole_stages(&crit, now_u),
        ("Critical", 0.1, "ReachingEndOfLifetime", 2, false)
    );

    let expired = sample_wh_sig("WHS-4", 30001, now_u - 120_000, 100_000, 1_000_000_000.0, 0.0);
    assert_eq!(
        compute_wormhole_stages(&expired, now_u),
        ("Collapsed_Exhausted", 0.0, "Collapsed_Expired", 3, true)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ensure_system_signatures_seeds_and_expires_wormholes_and_sites() {
    let ctx = test_ctx();
    let wh_sys = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| (31_000_000..32_000_000).contains(&s.solar_system_id))
        .map(|s| s.solar_system_id)
        .unwrap_or(31000001);

    let (sigs, _anoms) = ensure_system_signatures_and_anomalies(&ctx, wh_sys).await;
    assert!(!sigs.is_empty());
    let has_wh = sigs.iter().any(|s| s.sig_group == "Wormhole");
    assert!(has_wh);

    // Insert an expired wormhole signature and sweep it
    let now_u = ctx.now_unix();
    let expired_id = "EXP-999".to_string();
    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_signatures.entry(wh_sys).or_default().push(CosmicSignatureRecord {
            signature_id: expired_id.clone(),
            solar_system_id: wh_sys,
            sig_group: "Wormhole".to_string(),
            type_name: "Wormhole B274".to_string(),
            signal_strength: 100.0,
            position: [5000.0, 0.0, 0.0],
            wormhole_type_id: Some(sigs.iter().find(|s| s.sig_group == "Wormhole").and_then(|s| s.wormhole_type_id).unwrap_or(30001)),
            destination_system_id: Some(30000142),
            created_unix: now_u.saturating_sub(200_000),
            lifetime_seconds: 86_400,
            max_mass_kg: 2_000_000_000.0,
            remaining_mass_kg: 1_000_000_000.0,
            max_jump_mass_kg: 20_000_000.0,
            collapsed: false,
        });
    });

    collapse_expired_wormholes_in_system(&ctx, wh_sys, now_u).await;
    let is_expired_collapsed = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures
            .get(&wh_sys)
            .and_then(|v| v.iter().find(|s| s.signature_id == expired_id))
            .map(|s| s.collapsed)
            .unwrap_or(true)
    });
    assert!(is_expired_collapsed);

    expire_and_respawn_wormholes_in_cluster(&ctx, now_u).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn execute_cosmic_wormhole_jump_roundtrips_k162_and_handles_collapse_and_polarization() {
    let mut ctx = test_ctx();
    let wh_type_id = 99_710;
    {
        let reg = Arc::make_mut(&mut ctx.sde);
        reg.wormhole_types.insert(
            wh_type_id,
            WormholeTypeInfo {
                type_id: wh_type_id,
                name: "Wormhole Custom".into(),
                target_system_class: 7,
                max_stable_time_min: 1440.0,
                max_stable_mass: 10_000_000.0,
                mass_regeneration: 0.0,
                max_jump_mass: 20_000_000.0,
            },
        );
    }

    let ship_tid = 99_711;
    clone_type_with(&mut ctx.sde, 588, ship_tid, 25, 6, 2500.0, 150.0, 2_000_000.0);

    let host_sys = 30000142;
    let dest_sys = 30000144;
    let char_id = 96_101;
    let ship_id = 78_101;
    let sig_id = "WHJ-100".to_string();
    let wh_pos = DVec3::new(10_000.0, 0.0, 0.0);
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.solar_system_id = host_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: host_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.cosmic_signatures.insert(
            host_sys,
            vec![CosmicSignatureRecord {
                signature_id: sig_id.clone(),
                solar_system_id: host_sys,
                sig_group: "Wormhole".to_string(),
                type_name: "Wormhole Custom".to_string(),
                signal_strength: 100.0,
                position: [wh_pos.x, wh_pos.y, wh_pos.z],
                wormhole_type_id: Some(wh_type_id),
                destination_system_id: Some(dest_sys),
                created_unix: now_u.saturating_sub(60),
                lifetime_seconds: 86_400,
                max_mass_kg: 10_000_000.0,
                remaining_mass_kg: 5_500_000.0,
                max_jump_mass_kg: 20_000_000.0,
                collapsed: false,
            }],
        );
    });

    let host_h = ctx.systems.get_or_spawn(host_sys);
    let _ = host_h
        .spawn_ball(make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(20_000.0, 0.0, 0.0)))
        .await;

    let mut sess = make_session(char_id, 98000001, Some(host_sys), Some(ship_id));

    // Out-of-range check fails (> 2500m from wormhole ball)
    let far_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(20_000.0, 0.0, 0.0));
    let far_res = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        far_ball,
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect_err("too far");
    assert_eq!(far_res.code, "OutsideWormholeJumpRange");

    // Clear session-change timer before valid jump
    crate::services::space_destiny::clear_session_change_timer(&ctx, char_id);

    // Valid forward jump within 2500m reduces mass from 5.5M to 3.5M
    let near_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(11_000.0, 0.0, 0.0));
    let jump_ok = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball.clone(),
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect("forward wh jump ok");
    assert!(matches!(jump_ok, PyRep::KeyVal(_)));
    assert_eq!(sess.solar_system_id, Some(dest_sys));

    let rem_mass = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures
            .get(&host_sys)
            .and_then(|v| v.iter().find(|s| s.signature_id == sig_id))
            .map(|s| s.remaining_mass_kg)
            .unwrap_or(-1.0)
    });
    assert!((rem_mass - 3_500_000.0).abs() < 1e-3);

    // Reverse K162 jump reduces mass from 3.5M to 1.5M and returns to host_sys
    crate::services::space_destiny::clear_session_change_timer(&ctx, char_id);
    let dest_h = ctx.systems.get_or_spawn(dest_sys);
    let (_, dest_ball) = dest_h
        .get_ball_snapshot(ship_id)
        .await
        .expect("snap")
        .expect("ship ball in dest");
    let rev_ok = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        dest_sys,
        ship_id,
        dest_ball,
        None,
        Some(&format!("K162-{sig_id}")),
    )
    .await
    .expect("matched")
    .expect("reverse K162 jump ok");
    assert!(matches!(rev_ok, PyRep::KeyVal(_)));
    assert_eq!(sess.solar_system_id, Some(host_sys));

    // Immediate second forward jump hits polarization timer
    crate::services::space_destiny::clear_session_change_timer(&ctx, char_id);
    let pol_err = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball.clone(),
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect_err("polarized");
    assert_eq!(pol_err.code, "WormholePolarized");

    // Clear polarization and jump forward again, collapsing the wormhole (1.5M - 2.0M <= 0)
    ctx.db.with_mut_snapshot(|snap| {
        snap.wh_polarizations.clear();
    });
    let collapse_ok = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball,
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect("forward collapse jump ok");
    assert!(matches!(collapse_ok, PyRep::KeyVal(_)));
    assert_eq!(sess.solar_system_id, Some(dest_sys));
    let is_collapsed_after = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures
            .get(&host_sys)
            .and_then(|v| v.iter().find(|s| s.signature_id == sig_id))
            .map(|s| s.collapsed)
            .unwrap_or(true)
    });
    assert!(is_collapsed_after);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn criminal_cosmic_wormhole_jump_into_highsec_schedules_concord() {
    let mut ctx = test_ctx();
    let wh_type_id = 99_801_u32;
    let ship_tid = 99_811_u32;
    clone_type_with(&mut ctx.sde, 31_790, wh_type_id, 988, 2, 10.0, 0.0, 20_000_000.0);
    clone_type_with(&mut ctx.sde, 588, ship_tid, 25, 6, 2500.0, 150.0, 2_000_000.0);

    let host_sys = 31_000_005_u32; // Wormhole space
    let dest_sys = 30_000_142_u32; // Jita (1.0 high-sec)
    let char_id = 96_201_i64;
    let ship_id = 78_201_i64;
    let sig_id = "WHC-200".to_string();
    let wh_pos = DVec3::new(10_000.0, 0.0, 0.0);
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("char");
        ch.character_id = char_id;
        ch.solar_system_id = host_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: host_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.cosmic_signatures.insert(
            host_sys,
            vec![CosmicSignatureRecord {
                signature_id: sig_id.clone(),
                solar_system_id: host_sys,
                sig_group: "Wormhole".to_string(),
                type_name: "Wormhole Custom".to_string(),
                signal_strength: 100.0,
                position: [wh_pos.x, wh_pos.y, wh_pos.z],
                wormhole_type_id: Some(wh_type_id),
                destination_system_id: Some(dest_sys),
                created_unix: now_u.saturating_sub(60),
                lifetime_seconds: 86_400,
                max_mass_kg: 100_000_000.0,
                remaining_mass_kg: 100_000_000.0,
                max_jump_mass_kg: 20_000_000.0,
                collapsed: false,
            }],
        );
    });
    {
        let mut cw = ctx.crimewatch.write().unwrap();
        cw.get_or_create(char_id).criminal_flag_until_unix = now_u + 900;
    }

    let near_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(11_000.0, 0.0, 0.0));
    let _ = ctx.systems.get_or_spawn(host_sys).spawn_ball(near_ball.clone()).await;
    let mut sess = make_session(char_id, 98000001, Some(host_sys), Some(ship_id));
    execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball,
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect("wormhole jump into highsec ok");

    let pending = ctx.crimewatch.read().unwrap().states[&char_id].pending_concord_arrival;
    assert_eq!(pending.map(|p| (p.0, p.2)), Some((dest_sys, ship_id)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cosmic_wormhole_jump_gates_missing_ball_and_serializes_concurrent_jump() {
    let mut ctx = test_ctx();
    let wh_type_id = 99_802_u32;
    let ship_tid = 99_812_u32;
    clone_type_with(&mut ctx.sde, 31_790, wh_type_id, 988, 2, 10.0, 0.0, 20_000_000.0);
    clone_type_with(&mut ctx.sde, 588, ship_tid, 25, 6, 2500.0, 150.0, 2_000_000.0);

    let host_sys = 31_000_005_u32;
    let dest_sys = 31_000_006_u32;
    let char_id = 96_202_i64;
    let ship_id = 78_202_i64;
    let sig_id = "WHC-301".to_string();
    let wh_pos = DVec3::new(10_000.0, 0.0, 0.0);
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("char");
        ch.character_id = char_id;
        ch.solar_system_id = host_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: host_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.cosmic_signatures.insert(
            host_sys,
            vec![CosmicSignatureRecord {
                signature_id: sig_id.clone(),
                solar_system_id: host_sys,
                sig_group: "Wormhole".to_string(),
                type_name: "Wormhole Custom".to_string(),
                signal_strength: 100.0,
                position: [wh_pos.x, wh_pos.y, wh_pos.z],
                wormhole_type_id: Some(wh_type_id),
                destination_system_id: Some(dest_sys),
                created_unix: now_u.saturating_sub(60),
                lifetime_seconds: 86_400,
                max_mass_kg: 10_000_000.0,
                remaining_mass_kg: 5_000_000.0,
                max_jump_mass_kg: 20_000_000.0,
                collapsed: false,
            }],
        );
    });

    // 1. Absent ship ball -> returns SystemTransitionFailed WITHOUT deducting mass or recording polarization
    let near_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(11_000.0, 0.0, 0.0));
    let mut sess_a = make_session(char_id, 98000011, Some(host_sys), Some(ship_id));
    let missing_err = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess_a,
        char_id,
        host_sys,
        ship_id,
        near_ball.clone(),
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect_err("absent ball must reject before mass/polarization mutation");
    assert_eq!(missing_err.code, "SystemTransitionFailed");
    let (rem_mass, collapsed, has_pol, cur_sys) = ctx.db.with_snapshot(|snap| {
        let sig = snap.cosmic_signatures[&host_sys]
            .iter()
            .find(|s| s.signature_id == sig_id)
            .unwrap();
        (
            sig.remaining_mass_kg,
            sig.collapsed,
            !snap.wh_polarizations.is_empty(),
            snap.characters[&char_id].solar_system_id,
        )
    });
    assert!((rem_mass - 5_000_000.0).abs() < 1e-3);
    assert!(!collapsed);
    assert!(!has_pol);
    assert_eq!(cur_sys, host_sys);

    // 2. Concurrent double-jump race -> take_ball serializes so mass is deducted only once
    let mut cs = eve_destiny::CombatState::new();
    cs.shield_hp = 500.0;
    cs.max_shield_hp = 1000.0;
    cs.capacitor = 150.0;
    cs.max_capacitor = 300.0;
    let host_h = ctx.systems.get_or_spawn(host_sys);
    let _ = host_h.spawn_ball_with_combat(near_ball.clone(), cs).await;
    let wh_id = wormhole_item_id_for_signature(host_sys, &sig_id);
    let _ = host_h
        .spawn_ball(Ball {
            id: wh_id,
            type_id: wh_type_id,
            position: wh_pos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1e7,
            radius: 1500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await;
    let mut sess_b = sess_a.clone();
    let (r1, r2) = tokio::join!(
        execute_cosmic_wormhole_jump(
            &ctx,
            &mut sess_a,
            char_id,
            host_sys,
            ship_id,
            near_ball.clone(),
            None,
            Some(&sig_id),
        ),
        execute_cosmic_wormhole_jump(
            &ctx,
            &mut sess_b,
            char_id,
            host_sys,
            ship_id,
            near_ball,
            None,
            Some(&sig_id),
        ),
    );
    let ok_count = [r1.as_ref().is_some_and(|r| r.is_ok()), r2.as_ref().is_some_and(|r| r.is_ok())]
        .into_iter()
        .filter(|&b| b)
        .count();
    assert_eq!(ok_count, 1, "exactly one concurrent jump may succeed: r1={r1:?}, r2={r2:?}");
    let rem_after = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures[&host_sys]
            .iter()
            .find(|s| s.signature_id == sig_id)
            .unwrap()
            .remaining_mass_kg
    });
    assert!((rem_after - 3_000_000.0).abs() < 1e-3, "remaining mass must drop once: {rem_after}");
    assert!(host_h.get_ball_snapshot(ship_id).await.unwrap().is_none());
    let dest_h = ctx.systems.get_or_spawn(dest_sys);
    assert!(dest_h.get_ball_snapshot(ship_id).await.unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_system_signatures_sweeps_and_k162_mirror_stay_cold() {
    use crate::system_actor::{SessionArrivalWakeReason, SystemLifecycleState};

    let ctx = test_ctx();
    let cold_wh_sys = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| (31_000_000..32_000_000).contains(&s.solar_system_id))
        .map(|s| s.solar_system_id)
        .unwrap_or(31_000_001);

    // 1. ensure_system_signatures_and_anomalies on a Cold system seeds DB signatures without waking it.
    assert!(ctx.systems.get_handle(cold_wh_sys).is_none());
    assert_eq!(ctx.systems.system_lifecycle_state(cold_wh_sys), SystemLifecycleState::Cold);
    let (cold_sigs, _) = ensure_system_signatures_and_anomalies(&ctx, cold_wh_sys).await;
    assert!(!cold_sigs.is_empty());
    assert!(cold_sigs.iter().any(|s| s.sig_group == "Wormhole"));
    assert!(ctx.systems.get_handle(cold_wh_sys).is_none());
    assert_eq!(ctx.systems.system_lifecycle_state(cold_wh_sys), SystemLifecycleState::Cold);

    // 2. Live source system materializes its local wormhole ball while remote K162 dest_sys stays Cold.
    let src_sys = 30_000_142_u32;
    let cold_dest = 30_000_144_u32;
    let now_u = ctx.now_unix();
    let mut src_wh = sample_wh_sig(
        "WH-SRC-1",
        30_001,
        now_u.saturating_sub(60),
        86_400,
        1_000_000_000.0,
        1_000_000_000.0,
    );
    src_wh.solar_system_id = src_sys;
    src_wh.destination_system_id = Some(cold_dest);
    let mut k162_remote = sample_wh_sig(
        "K162-WH-SRC-1",
        26_272,
        now_u.saturating_sub(60),
        86_400,
        1_000_000_000.0,
        1_000_000_000.0,
    );
    k162_remote.solar_system_id = cold_dest;
    k162_remote.destination_system_id = Some(src_sys);

    ctx.db.with_mut_snapshot(|snap| {
        snap.cosmic_signatures.insert(
            src_sys,
            vec![
                src_wh,
                CosmicSignatureRecord {
                    signature_id: "REL-LIVE-1".into(),
                    solar_system_id: src_sys,
                    sig_group: "Relic Site".into(),
                    type_name: "Ruined Sansha Relic Site".into(),
                    signal_strength: 0.0,
                    position: [20_000.0, 0.0, 0.0],
                    wormhole_type_id: None,
                    destination_system_id: None,
                    created_unix: now_u,
                    lifetime_seconds: 86_400,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    max_jump_mass_kg: 0.0,
                    collapsed: false,
                },
            ],
        );
        snap.cosmic_signatures.insert(cold_dest, vec![k162_remote]);
    });

    let src_h = ctx
        .systems
        .wake_for_session_arrival_async(src_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake src_sys");
    assert!(ctx.systems.get_handle(cold_dest).is_none());
    let (src_sigs, _) = ensure_system_signatures_and_anomalies(&ctx, src_sys).await;
    assert!(src_sigs.iter().any(|s| s.signature_id == "WH-SRC-1"));
    let src_wh_id = wormhole_item_id_for_signature(src_sys, "WH-SRC-1");
    assert!(src_h.get_ball_snapshot(src_wh_id).await.unwrap().is_some());
    assert!(ctx.systems.get_handle(cold_dest).is_none());
    assert_eq!(ctx.systems.system_lifecycle_state(cold_dest), SystemLifecycleState::Cold);

    // 3. collapse_expired_wormholes_in_system and sweep_expired_wormholes keep Cold systems Cold.
    let ctx_sweep = test_ctx();
    let cold_origin = 31_000_005_u32;
    let cold_sweep_dest = 30_000_144_u32;
    let now_s = ctx_sweep.now_unix();

    let mut exp_wh = sample_wh_sig(
        "WST-COLD-EXP",
        30_001,
        now_s.saturating_sub(100_000),
        86_400,
        1_000_000_000.0,
        1_000_000_000.0,
    );
    exp_wh.solar_system_id = cold_origin;
    exp_wh.destination_system_id = Some(cold_sweep_dest);

    let mut mat15h_wh = sample_wh_sig(
        "WND-COLD-15H",
        30_001,
        now_s.saturating_sub(40_000),
        86_400,
        1_000_000_000.0,
        1_000_000_000.0,
    );
    mat15h_wh.solar_system_id = cold_origin;
    mat15h_wh.destination_system_id = Some(cold_sweep_dest);

    let mut active_wh = sample_wh_sig(
        "WND-COLD-ACT",
        30_001,
        now_s.saturating_sub(1_000),
        86_400,
        1_000_000_000.0,
        1_000_000_000.0,
    );
    active_wh.solar_system_id = cold_origin;
    active_wh.destination_system_id = None;

    let mut exp_k162 = sample_wh_sig(
        "K162-WST-COLD-EXP",
        26_272,
        now_s.saturating_sub(100_000),
        86_400,
        1_000_000_000.0,
        1_000_000_000.0,
    );
    exp_k162.solar_system_id = cold_sweep_dest;
    exp_k162.destination_system_id = Some(cold_origin);

    ctx_sweep.db.with_mut_snapshot(|snap| {
        snap.cosmic_signatures
            .insert(cold_origin, vec![exp_wh, mat15h_wh, active_wh]);
        snap.cosmic_signatures.insert(cold_sweep_dest, vec![exp_k162]);
    });

    collapse_expired_wormholes_in_system(&ctx_sweep, cold_origin, now_s).await;
    sweep_expired_wormholes(&ctx_sweep, None, now_s).await;

    let (origin_exp_collapsed, origin_has_rep, dest_exp_collapsed, dest_mat_15h) =
        ctx_sweep.db.with_snapshot(|snap| {
            let orig_list = &snap.cosmic_signatures[&cold_origin];
            let dest_list = &snap.cosmic_signatures[&cold_sweep_dest];
            (
                orig_list
                    .iter()
                    .find(|s| s.signature_id == "WST-COLD-EXP")
                    .is_some_and(|s| s.collapsed),
                orig_list
                    .iter()
                    .any(|s| s.signature_id != "WST-COLD-EXP" && s.signature_id != "WND-COLD-15H" && s.signature_id != "WND-COLD-ACT" && !s.collapsed),
                dest_list
                    .iter()
                    .find(|s| s.signature_id == "K162-WST-COLD-EXP")
                    .is_some_and(|s| s.collapsed),
                dest_list
                    .iter()
                    .any(|s| s.signature_id == "K162-WND-COLD-15H" && !s.collapsed),
            )
        });
    assert!(origin_exp_collapsed);
    assert!(origin_has_rep);
    assert!(dest_exp_collapsed);
    assert!(dest_mat_15h);
    assert!(ctx_sweep.systems.get_handle(cold_origin).is_none());
    assert!(ctx_sweep.systems.get_handle(cold_sweep_dest).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wormhole_jump_wakes_cold_destination_with_jump_reason_and_materializes_exit_ball() {
    use crate::system_actor::{SessionArrivalWakeReason, SystemLifecycleState, SystemWakeReason};

    let mut ctx = test_ctx();
    let wh_type_id = 99_715_u32;
    {
        let reg = Arc::make_mut(&mut ctx.sde);
        reg.wormhole_types.insert(
            wh_type_id,
            WormholeTypeInfo {
                type_id: wh_type_id,
                name: "Wormhole JumpWakeTest".into(),
                target_system_class: 7,
                max_stable_time_min: 1440.0,
                max_stable_mass: 20_000_000.0,
                mass_regeneration: 0.0,
                max_jump_mass: 20_000_000.0,
            },
        );
    }
    let ship_tid = 99_716_u32;
    clone_type_with(&mut ctx.sde, 588, ship_tid, 25, 6, 2500.0, 150.0, 2_000_000.0);

    let host_sys = 30_000_142_u32;
    let cold_dest = 30_000_144_u32;
    let char_id = 96_311_i64;
    let ship_id = 78_311_i64;
    let sig_id = "WHJ-WAKE-1".to_string();
    let wh_pos = DVec3::new(10_000.0, 0.0, 0.0);
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.solar_system_id = host_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: host_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.cosmic_signatures.insert(
            host_sys,
            vec![CosmicSignatureRecord {
                signature_id: sig_id.clone(),
                solar_system_id: host_sys,
                sig_group: "Wormhole".to_string(),
                type_name: "Wormhole JumpWakeTest".to_string(),
                signal_strength: 1.0,
                position: [wh_pos.x, wh_pos.y, wh_pos.z],
                wormhole_type_id: Some(wh_type_id),
                destination_system_id: Some(cold_dest),
                created_unix: now_u.saturating_sub(60),
                lifetime_seconds: 86_400,
                max_mass_kg: 20_000_000.0,
                remaining_mass_kg: 20_000_000.0,
                max_jump_mass_kg: 20_000_000.0,
                collapsed: false,
            }],
        );
    });

    // Jumping out of a Cold host_sys rejects cleanly without spawning host_sys.
    let near_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(11_000.0, 0.0, 0.0));
    let mut sess = make_session(char_id, 98_000_001, Some(host_sys), Some(ship_id));
    let cold_err = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball.clone(),
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect_err("cold host_sys must reject without spawning");
    assert_eq!(cold_err.code, "SystemTransitionFailed");
    assert!(ctx.systems.get_handle(host_sys).is_none());
    assert!(ctx.systems.get_handle(cold_dest).is_none());

    // Wake only host_sys; keep cold_dest Cold until execute_cosmic_wormhole_jump runs.
    let host_h = ctx
        .systems
        .wake_for_session_arrival_async(host_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake host_sys");
    host_h.spawn_ball(near_ball.clone()).await.expect("spawn ship");
    assert_eq!(ctx.systems.system_lifecycle_state(cold_dest), SystemLifecycleState::Cold);

    let jump_ok = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball,
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect("wormhole jump into cold destination ok");
    assert_eq!(
        jump_ok.dict_get("destinationSystemID").and_then(PyRep::as_i64),
        Some(cold_dest as i64)
    );
    assert_eq!(sess.solar_system_id, Some(cold_dest));

    let dest_h = ctx
        .systems
        .get_handle(cold_dest)
        .expect("cold destination must be woken by wormhole jump");
    assert_eq!(
        ctx.systems.last_wake_reason(cold_dest),
        Some(SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump))
    );
    let exit_wh_id = wormhole_exit_item_id_for_signature(cold_dest, &sig_id);
    let (_, exit_ball) = dest_h
        .get_ball_snapshot(exit_wh_id)
        .await
        .unwrap()
        .expect("exit wormhole ball must materialize when destination is woken before ensure_system_signatures_and_anomalies");
    let (_, arrived_ship) = dest_h
        .get_ball_snapshot(ship_id)
        .await
        .unwrap()
        .expect("arriving ship ball must land in woken destination");
    assert!((arrived_ship.position.distance(exit_ball.position) - 2_200.0).abs() < 1.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wormhole_jump_destination_wake_failure_preserves_origin_ball_db_and_cycles() {
    use crate::system_actor::{
        SessionArrivalWakeReason, SystemContentProvider, SystemContentSeedContext,
        SystemLifecycleState, SystemWakeReason,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct TestWhWakeFailProvider {
        target_sys: SolarSystemId,
        should_fail: Arc<AtomicBool>,
    }

    impl SystemContentProvider for TestWhWakeFailProvider {
        fn name(&self) -> &'static str {
            "test_wh_wake_fail_provider"
        }

        fn seed(&self, seed_ctx: &mut SystemContentSeedContext<'_>) -> Result<(), String> {
            if seed_ctx.solar_system_id == self.target_sys && self.should_fail.load(Ordering::Acquire) {
                return Err(format!("injected destination wake failure for {}", self.target_sys));
            }
            Ok(())
        }
    }

    let mut ctx = test_ctx();
    let wh_type_id = 99_718_u32;
    {
        let reg = Arc::make_mut(&mut ctx.sde);
        reg.wormhole_types.insert(
            wh_type_id,
            WormholeTypeInfo {
                type_id: wh_type_id,
                name: "Wormhole WakeFailTest".into(),
                target_system_class: 7,
                max_stable_time_min: 1440.0,
                max_stable_mass: 20_000_000.0,
                mass_regeneration: 0.0,
                max_jump_mass: 20_000_000.0,
            },
        );
    }
    let ship_tid = 99_719_u32;
    clone_type_with(&mut ctx.sde, 588, ship_tid, 25, 6, 2500.0, 150.0, 2_000_000.0);

    let host_sys = 30_000_142_u32;
    let dest_sys = 30_000_144_u32;
    let char_id = 96_312_i64;
    let ship_id = 78_312_i64;
    let mod_id = 78_399_i64;
    let sig_id = "WHJ-FAIL-1".to_string();
    let wh_pos = DVec3::new(10_000.0, 0.0, 0.0);
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.user_id = 1;
        ch.solar_system_id = host_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: host_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            mod_id,
            InventoryItemRecord {
                item_id: mod_id,
                type_id: 597,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::MedSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_active_states.insert(mod_id);
        snap.cosmic_signatures.insert(
            host_sys,
            vec![CosmicSignatureRecord {
                signature_id: sig_id.clone(),
                solar_system_id: host_sys,
                sig_group: "Wormhole".to_string(),
                type_name: "Wormhole WakeFailTest".to_string(),
                signal_strength: 1.0,
                position: [wh_pos.x, wh_pos.y, wh_pos.z],
                wormhole_type_id: Some(wh_type_id),
                destination_system_id: Some(dest_sys),
                created_unix: now_u.saturating_sub(60),
                lifetime_seconds: 86_400,
                max_mass_kg: 20_000_000.0,
                remaining_mass_kg: 20_000_000.0,
                max_jump_mass_kg: 20_000_000.0,
                collapsed: false,
            }],
        );
    });

    let should_fail = Arc::new(AtomicBool::new(true));
    ctx.systems
        .register_content_provider(Arc::new(TestWhWakeFailProvider {
            target_sys: dest_sys,
            should_fail: Arc::clone(&should_fail),
        }))
        .expect("register wake fail provider");

    let near_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(11_000.0, 0.0, 0.0));
    let mut sess = make_session(char_id, 98_000_001, Some(host_sys), Some(ship_id));
    sess.user_id = Some(1);
    ctx.db
        .acquire_online_lock(1, sess.session_id, Some(char_id), true, ctx.now_unix_secs())
        .expect("online lock");

    let host_h = ctx
        .systems
        .wake_for_session_arrival_async(host_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake host_sys");
    host_h.spawn_ball(near_ball.clone()).await.expect("spawn ship");
    let _ = ctx.drain_notifications_for_char(char_id);

    let err = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball.clone(),
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect_err("failed destination wake must return SystemTransitionFailed");
    assert_eq!(err.code, "SystemTransitionFailed");

    assert!(ctx.systems.get_handle(dest_sys).is_none());
    assert_eq!(ctx.systems.system_lifecycle_state(dest_sys), SystemLifecycleState::Cold);
    assert!(
        host_h.get_ball_snapshot(ship_id).await.unwrap().is_some(),
        "origin ship ball must remain in origin system when destination wake fails"
    );
    assert_eq!(sess.solar_system_id, Some(host_sys));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&char_id].solar_system_id, host_sys);
        assert!(
            snap.module_active_states.contains(&mod_id),
            "active module cycle state must not be stripped when destination wake fails"
        );
        let sig = snap.cosmic_signatures[&host_sys]
            .iter()
            .find(|s| s.signature_id == sig_id)
            .unwrap();
        assert!((sig.remaining_mass_kg - 20_000_000.0).abs() < 1e-3);
        assert!(!sig.collapsed);
        assert!(snap.wh_polarizations.is_empty());
    });
    let notes = ctx.drain_notifications_for_char(char_id);
    assert!(notes.iter().any(|n| n.event == "OnWormholeJumpCancel"));

    // Once destination wake recovers, retrying the same wormhole jump succeeds cleanly.
    should_fail.store(false, Ordering::Release);
    let jump_ok = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball,
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect("retry after destination wake recovery succeeds");
    assert_eq!(
        jump_ok.dict_get("destinationSystemID").and_then(PyRep::as_i64),
        Some(dest_sys as i64)
    );
    assert_eq!(
        ctx.systems.last_wake_reason(dest_sys),
        Some(SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump))
    );
    let dest_h = ctx.systems.get_handle(dest_sys).expect("dest woken on retry");
    assert!(dest_h.get_ball_snapshot(ship_id).await.unwrap().is_some());
    assert!(host_h.get_ball_snapshot(ship_id).await.unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pochven_wormhole_jump_wakes_cold_destination_with_jump_reason_not_legacy() {
    use crate::system_actor::{SessionArrivalWakeReason, SystemLifecycleState, SystemWakeReason};

    let mut ctx = test_ctx();
    let poch_dest = ctx
        .sde
        .solar_systems
        .values()
        .find(|s| s.region_id == 10_000_070)
        .map(|s| s.solar_system_id)
        .unwrap_or_else(|| {
            let synth_id = 30_000_192_u32;
            let reg = Arc::make_mut(&mut ctx.sde);
            reg.solar_systems.insert(
                synth_id,
                eve_sde::SolarSystem {
                    solar_system_id: synth_id,
                    constellation_id: 20_000_028,
                    region_id: 10_000_070,
                    name: "Sakenta".into(),
                    security_status: -1.0,
                    radius: 1.0e12,
                    galactic_pos_ly: [0.0; 3],
                    planet_ids: Vec::new(),
                    stations: Vec::new(),
                    wormhole_class_id: Some(25),
                },
            );
            synth_id
        });
    let poch_wh_tid = 56_535_u32;
    {
        let reg = Arc::make_mut(&mut ctx.sde);
        reg.wormhole_types.insert(
            poch_wh_tid,
            WormholeTypeInfo {
                type_id: poch_wh_tid,
                name: "Wormhole C729".into(),
                target_system_class: 25,
                max_stable_time_min: 1440.0,
                max_stable_mass: 20_000_000.0,
                mass_regeneration: 0.0,
                max_jump_mass: 20_000_000.0,
            },
        );
    }
    let ship_tid = 99_720_u32;
    clone_type_with(&mut ctx.sde, 588, ship_tid, 25, 6, 2500.0, 150.0, 2_000_000.0);

    let host_sys = 30_000_142_u32;
    let char_id = 96_313_i64;
    let ship_id = 78_313_i64;
    let sig_id = "POCH-WAKE-1".to_string();
    let wh_pos = DVec3::new(10_000.0, 0.0, 0.0);
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().expect("demo char");
        ch.character_id = char_id;
        ch.solar_system_id = host_sys;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = ship_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: ship_tid,
                owner_id: char_id,
                location_id: host_sys as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.cosmic_signatures.insert(
            host_sys,
            vec![CosmicSignatureRecord {
                signature_id: sig_id.clone(),
                solar_system_id: host_sys,
                sig_group: "Wormhole".to_string(),
                type_name: "Wormhole C729".to_string(),
                signal_strength: 1.0,
                position: [wh_pos.x, wh_pos.y, wh_pos.z],
                wormhole_type_id: Some(poch_wh_tid),
                destination_system_id: Some(poch_dest),
                created_unix: now_u.saturating_sub(60),
                lifetime_seconds: 86_400,
                max_mass_kg: 20_000_000.0,
                remaining_mass_kg: 20_000_000.0,
                max_jump_mass_kg: 20_000_000.0,
                collapsed: false,
            }],
        );
    });

    let near_ball = make_ship_ball(ship_id, ship_tid, 2_000_000.0, DVec3::new(41_000.0, 0.0, 0.0));
    let mut sess = make_session(char_id, 98_000_001, Some(host_sys), Some(ship_id));
    let host_h = ctx
        .systems
        .wake_for_session_arrival_async(host_sys, SessionArrivalWakeReason::LoginInSpace)
        .await
        .expect("wake host_sys");
    host_h.spawn_ball(near_ball.clone()).await.expect("spawn ship");
    assert_eq!(ctx.systems.system_lifecycle_state(poch_dest), SystemLifecycleState::Cold);

    let jump_ok = execute_cosmic_wormhole_jump(
        &ctx,
        &mut sess,
        char_id,
        host_sys,
        ship_id,
        near_ball,
        None,
        Some(&sig_id),
    )
    .await
    .expect("matched")
    .expect("Pochven wormhole jump succeeds");
    assert_eq!(
        jump_ok.dict_get("destinationSystemID").and_then(PyRep::as_i64),
        Some(poch_dest as i64)
    );
    assert_eq!(
        ctx.systems.last_wake_reason(poch_dest),
        Some(SystemWakeReason::SessionArrival(SessionArrivalWakeReason::Jump)),
        "cold Pochven destination must wake with SessionArrival(Jump), never LegacyGetOrSpawn"
    );
    let dest_h = ctx.systems.get_handle(poch_dest).expect("poch_dest handle");
    let exit_wh_id = wormhole_exit_item_id_for_signature(poch_dest, &sig_id);
    assert!(dest_h.get_ball_snapshot(exit_wh_id).await.unwrap().is_some());
    assert!(dest_h.get_ball_snapshot(ship_id).await.unwrap().is_some());
    assert!(
        dest_h
            .get_ball_snapshot(exit_wh_id.saturating_add(10))
            .await
            .unwrap()
            .is_some(),
        "Pochven destination guards should materialize once destination is woken for jump"
    );
}
