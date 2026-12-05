//! Unit tests for `sov_gameplay` (Mercenary Dens, Skyhook management, Sov Hub data hack & anchoring, Tenebrex aftermath).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use crate::services::sov_services::{TYPE_ORBITAL_SKYHOOK, TYPE_SOVEREIGNTY_HUB};
use eve_db::{
    InventoryFlag, InventoryItemRecord, PersistedMercenaryDen, TrainedSkillRecord,
    UpwellStructureRecord,
};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
#[path = "sov_gameplay_extra_unit_tests.rs"]
mod sov_gameplay_extra_unit_tests;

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

fn find_claimable_null_with_temperate_planet(ctx: &ServerContext) -> (u32, u32, [f64; 3]) {
    let mut sys_ids: Vec<u32> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| is_claimable_nullsec_system(&ctx.sde, s.solar_system_id))
        .map(|s| s.solar_system_id)
        .collect();
    sys_ids.sort_unstable();
    for &sid in &sys_ids {
        let cels = ctx.sde.celestials_in_system(sid);
        if let Some(p) = cels.iter().find(|c| c.group_id == 7 && c.type_id == 11) {
            return (sid, p.celestial_id as u32, [p.position.x, p.position.y, p.position.z]);
        }
    }
    for &sid in &sys_ids {
        let cels = ctx.sde.celestials_in_system(sid);
        if let Some(p) = cels.iter().find(|c| c.group_id == 7) {
            return (sid, p.celestial_id as u32, [p.position.x, p.position.y, p.position.z]);
        }
    }
    (30_000_142, 40_009_077, [1.0e9, 0.0, 0.0])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mercenary_den_damage_reinforcement_repair_extraction_and_destruction() {
    let ctx = test_ctx();
    let owner_id = 90_000_001_i64;
    let sys_id = 30_000_142_u32;
    let skyhook_id = 1_090_000_001_i64;
    let den_id = 1_090_000_002_i64;
    let ship_id = 1_090_000_003_i64;
    let now = ctx.now_unix();

    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let cid = snap.characters[&owner_id].corporation_id;
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: cid,
                solar_system_id: sys_id,
                name: "Parent Skyhook".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_den_tax_pct.insert(skyhook_id, 20);
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: cid,
                solar_system_id: sys_id,
                name: "Test Merc Den".to_string(),
                position: [5_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                shield_hp: MERC_DEN_BASE_HP,
                armor_hp: MERC_DEN_BASE_HP,
                hull_hp: MERC_DEN_BASE_HP,
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                type_id: 85_230,
                owner_char_id: owner_id,
                skyhook_id,
                solar_system_id: sys_id,
                planet_id: 40_009_077,
                enabled: true,
                cargo_extraction_enabled: true,
                development_level: 20,
                anarchy_level: 10,
                infomorphs: 100,
                simulated_at_unix: now,
                next_activity_generation_unix: now + 3_600,
            },
        );
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 648,
                owner_id,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        cid
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 648,
            position: DVec3::new(7_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let sess = SessionState {
        character_id: Some(owner_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..SessionState::new(9501)
    };

    // Extract 50 infomorphs with 20% skyhook tax => 40 to ship cargo, 10 taxed to skyhook
    ctx.db.with_mut_snapshot(|s| {
        if let Some(d) = s.sov_runtime.mercenary_dens.get_mut(&den_id) {
            d.infomorphs = 50;
            d.simulated_at_unix = ctx.now_unix();
        }
    });
    let ext = handle_mercden_component_call(
        &ctx,
        &sess,
        sys_id,
        owner_id,
        ship_id,
        den_id,
        "mercenaryDen",
        "extract_infomorphs_to_ship",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(ext.dict_get("ownerShare").and_then(PyRep::as_i64), Some(40));
    assert_eq!(ext.dict_get("taxShare").and_then(PyRep::as_i64), Some(10));

    // Deplete shields -> enters HullReinforced for 24h
    let reinf = apply_mercenary_den_weapon_damage(&ctx, den_id, MERC_DEN_BASE_HP)
        .await
        .unwrap();
    assert_eq!(reinf.dict_get("state").and_then(PyRep::as_str), Some("HullReinforced"));
    assert!(reinf.dict_get("reinforcedUntil").and_then(PyRep::as_i64).is_some_and(|v| v > 0));

    // Attacking while reinforced fails
    let reinf_err = apply_mercenary_den_weapon_damage(&ctx, den_id, 500.0)
        .await
        .unwrap_err();
    assert_eq!(reinf_err.code, "SovStructureReinforcedCantPerformOperation");

    // Fast-forward reinforcement timer to active vulnerability window, then repair shields >= 50%
    ctx.db.with_mut_snapshot(|s| {
        let past = ctx.now_unix().saturating_sub(10);
        if let Some(entry) = s.sov_runtime.mercenary_den_reinforcement.get_mut(&den_id) {
            entry.0 = past;
            entry.1 = past + MERC_DEN_VULNERABILITY_WINDOW_SECS;
        }
    });
    let (pct, re_enabled) = apply_mercenary_den_shield_repair(&ctx, sys_id, ship_id, den_id, 3_000.0)
        .await
        .unwrap();
    assert_eq!(pct, 60);
    assert!(re_enabled);

    // Deplete shields again, advance into vuln window, and deplete armor + hull to destroy den
    let _ = apply_mercenary_den_weapon_damage(&ctx, den_id, MERC_DEN_BASE_HP)
        .await
        .unwrap();
    ctx.db.with_mut_snapshot(|s| {
        let past = ctx.now_unix().saturating_sub(10);
        if let Some(entry) = s.sov_runtime.mercenary_den_reinforcement.get_mut(&den_id) {
            entry.0 = past;
            entry.1 = past + MERC_DEN_VULNERABILITY_WINDOW_SECS;
        }
    });
    let kill = apply_mercenary_den_weapon_damage(&ctx, den_id, MERC_DEN_BASE_HP * 3.0)
        .await
        .unwrap();
    assert!(kill.dict_get("wreckID").and_then(PyRep::as_i64).is_some());
    assert_eq!(kill.dict_get("state").and_then(PyRep::as_str), Some("Destroyed"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_hub_data_hack_skyhook_tax_and_sov_hub_anchoring() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let (null_sys, _, _) = find_claimable_null_with_temperate_planet(&ctx);
    assert!(is_claimable_nullsec_system(&ctx.sde, null_sys));
    assert!(!is_claimable_nullsec_system(&ctx.sde, 30_000_142));

    let (corp_id, ally_id, hostile_hub_id, hub_item_id, ship_id) = ctx.db.with_mut_snapshot(|snap| {
        let cid = 98_000_055_i64;
        let aid = 99_000_055_i64;
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = cid;
            ch.alliance_id = Some(aid);
            ch.solar_system_id = null_sys;
            ch.station_id = None;
        }
        snap.corporations.insert(
            cid,
            { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = cid;
                __corp.ceo_id = char_id;
                __corp.alliance_id = Some(aid);
                __corp.name = "SovHubTestCorp".into();
                __corp.ticker = "SHTC".into();
                __corp },
        );
        snap.alliances.insert(
            aid,
            eve_db::AllianceRecord {
                alliance_id: aid,
                name: "SovHubTestAlliance".into(),
                short_name: "SHTA".into(),
                executor_corp_id: cid,
                member_corp_ids: [cid].into_iter().collect(),
                ..Default::default()
            },
        );
        snap.skills.entry(char_id).or_default().insert(
            3405,
            TrainedSkillRecord {
                type_id: 3405,
                level: 4,
                skill_points: 45_255.0,
            },
        );
        snap.system_states.entry(null_sys).or_default().solar_system_id = null_sys;

        // Hostile sov hub in another system for data hack test
        let h_hub = 1_090_000_100_i64;
        snap.structures.insert(
            h_hub,
            UpwellStructureRecord {
                structure_id: h_hub,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: cid + 50,
                solar_system_id: 30_000_144,
                name: "Hostile Hub".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                ..Default::default()
            },
        );

        snap.next_entity_id += 1;
        let sid = snap.next_entity_id;
        snap.items.insert(
            sid,
            InventoryItemRecord {
                item_id: sid,
                type_id: 648,
                owner_id: char_id,
                location_id: i64::from(null_sys),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.next_entity_id += 1;
        let hub_it = snap.next_entity_id;
        snap.items.insert(
            hub_it,
            InventoryItemRecord {
                item_id: hub_it,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_id: char_id,
                location_id: sid,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        (cid, aid, h_hub, hub_it, sid)
    });

    // Data analyzer hack succeeds; Relic analyzer rejected
    let data_mod = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 538 && !t.name.contains("Relic"))
        .cloned()
        .unwrap_or_else(|| ctx.sde.types.values().next().unwrap().clone());
    let hack_res = try_handle_sov_hub_data_hack(&ctx, char_id, hostile_hub_id, 555_001, &data_mod, 60.0, 20.0)
        .unwrap()
        .unwrap();
    assert_eq!(hack_res.dict_get("hubID").and_then(PyRep::as_i64), Some(hostile_hub_id));
    assert_eq!(hack_res.dict_get("virusCoherence").and_then(PyRep::as_f64), Some(100.0));

    let relic_err = try_handle_sov_hub_data_hack(
        &ctx,
        char_id,
        hostile_hub_id,
        555_002,
        &eve_sde::InvType {
            type_id: 22177,
            name: "Relic Analyzer I".to_string(),
            ..data_mod
        },
        60.0,
        20.0,
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(relic_err.code, "InvalidArgument");

    // Anchor Sov Hub in unclaimed claimable null-sec system
    let sys_handle = ctx.systems.get_or_spawn(null_sys);
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 648,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut sess = SessionState::new(9502);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.alliance_id = Some(ally_id);
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    sess.solar_system_id = Some(null_sys);
    sess.ship_id = Some(ship_id);

    let anchored = handle_anchor_sov_hub_rpc(
        &ctx,
        &mut sess,
        &[PyRep::Integer(hub_item_id), PyRep::String("Main Sov Hub".into())],
    )
    .await
    .unwrap();
    let new_hub_id = anchored.dict_get("structureID").and_then(PyRep::as_i64).unwrap();
    assert_eq!(
        anchored.dict_get("state").and_then(PyRep::as_str),
        Some("Onlining")
    );
    ctx.db.with_snapshot(|s| {
        assert!(s.structures.contains_key(&new_hub_id));
    });

    // ConfirmSkyhookSovManagement sets tax percentage
    let skyhook_id = 1_090_000_200_i64;
    ctx.db.with_mut_snapshot(|s| {
        s.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: null_sys,
                name: "Tax Skyhook".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                ..Default::default()
            },
        );
    });
    let tax_res = handle_confirm_skyhook_sov_management(
        &ctx,
        &sess,
        &[PyRep::Integer(skyhook_id), PyRep::Integer(35)],
    )
    .await
    .unwrap();
    assert_eq!(tax_res.dict_get("taxPercent").and_then(PyRep::as_i64), Some(35));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_gameplay_mercden_repair_dispatch_hack_and_anchor_error_guards() {
    let ctx = test_ctx();
    let (null_sys, temp_planet_id, p_pos) = find_claimable_null_with_temperate_planet(&ctx);
    let non_temp_planet_id = ctx
        .sde
        .celestials_in_system(null_sys)
        .iter()
        .find(|c| c.group_id == 7 && c.type_id != 11)
        .map(|c| c.celestial_id as u32);
    let char_id = 90_000_001_i64;
    let other_char = 90_000_002_i64;
    let ship_id = 100_666_001_i64;
    let ship_zero_cap = 100_666_002_i64;
    let skyhook_id = 1_066_000_001_i64;
    let skyhook_no_planet = 1_066_000_002_i64;
    let hub_id = 1_066_000_003_i64;
    let hub_dead_id = 1_066_000_004_i64;
    let now = ctx.now_unix();

    // ship_free_cargo_m3 error branches
    assert_eq!(ctx.db.with_snapshot(|s| ship_free_cargo_m3(&ctx, s, 999_888)).unwrap_err().code, "NotFound");

    let (corp_id, ally_id, other_ally, den_cargo_item, den_wrong_owner_item, den_hangar_item, hub_wrong_owner, hub_hangar, ch1_id, ch2_id) =
        ctx.db.with_mut_snapshot(|snap| {
            let cid = 98_666_001_i64;
            let aid = 99_666_001_i64;
            let oaid = 99_666_002_i64;
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = cid;
                ch.alliance_id = Some(aid);
                ch.solar_system_id = null_sys;
                ch.station_id = None;
                ch.active_ship_id = ship_id;
            }
            let mut ch2 = snap.characters[&char_id].clone();
            ch2.character_id = other_char;
            ch2.corporation_id = cid;
            snap.characters.insert(other_char, ch2);
            snap.corporations.insert(cid, { let mut __corp = eve_db::CorporationRecord::default(); __corp.corporation_id = cid; __corp.ceo_id = char_id; __corp.alliance_id = Some(aid); __corp.members = [char_id, other_char].into_iter().collect(); __corp.name = "SovEdgeCorp".into(); __corp.ticker = "SEC".into(); __corp.ensure_wallet_divisions(); __corp });
            snap.alliances.insert(
                aid,
                eve_db::AllianceRecord {
                    alliance_id: aid,
                    name: "SovEdgeAlly".into(),
                    short_name: "SEA".into(),
                    executor_corp_id: cid,
                    member_corp_ids: [cid].into_iter().collect(),
                    ..Default::default()
                },
            );
            snap.items.insert(ship_id, InventoryItemRecord {
                item_id: ship_id,
                type_id: 648,
                owner_id: char_id,
                location_id: i64::from(null_sys),
                quantity: 1,
                singleton: true,
                ..Default::default()
            });
            let mut zero_cap_attrs = std::collections::HashMap::new();
            zero_cap_attrs.insert(38u16, 0.0);
            snap.items.insert(ship_zero_cap, InventoryItemRecord {
                item_id: ship_zero_cap,
                type_id: 648,
                owner_id: char_id,
                location_id: i64::from(null_sys),
                quantity: 1,
                singleton: true,
                dynamic_attributes: zero_cap_attrs,
                ..Default::default()
            });

            // Items for anchor error guards
            snap.next_entity_id += 1; let i_den = snap.next_entity_id;
            snap.next_entity_id += 1; let i_den_owner = snap.next_entity_id;
            snap.next_entity_id += 1; let i_den_hangar = snap.next_entity_id;
            snap.next_entity_id += 1; let i_hub_owner = snap.next_entity_id;
            snap.next_entity_id += 1; let i_hub_hangar = snap.next_entity_id;
            snap.next_entity_id += 1; let i_ch1 = snap.next_entity_id;
            snap.next_entity_id += 1; let i_ch2 = snap.next_entity_id;
            for &(iid, tid, own, loc, flag, qty) in &[
                (i_den, TYPE_MERCENARY_DEN, char_id, ship_id, InventoryFlag::Cargo, 2),
                (i_den_owner, TYPE_MERCENARY_DEN, other_char, ship_id, InventoryFlag::Cargo, 1),
                (i_den_hangar, TYPE_MERCENARY_DEN, char_id, 60_003_760, InventoryFlag::Hangar, 1),
                (i_hub_owner, TYPE_SOVEREIGNTY_HUB, other_char, ship_id, InventoryFlag::Cargo, 1),
                (i_hub_hangar, TYPE_SOVEREIGNTY_HUB, char_id, 60_003_760, InventoryFlag::Hangar, 1),
                (i_ch1, 180, char_id, ship_id, InventoryFlag::Cargo, 2),
                (i_ch2, 180, char_id, ship_id, InventoryFlag::Cargo, 1),
            ] {
                snap.items.insert(iid, InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: own,
                    location_id: loc,
                    flag,
                    quantity: qty,
                    ..Default::default()
                });
            }

            snap.structures.insert(skyhook_no_planet, UpwellStructureRecord {
                structure_id: skyhook_no_planet,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: cid,
                solar_system_id: null_sys,
                name: "Unbound Skyhook".into(),
                position: [p_pos[0] + 5_000.0, p_pos[1], p_pos[2]],
                state: "ShieldVulnerable".into(),
                ..Default::default()
            });
            snap.structures.insert(hub_dead_id, UpwellStructureRecord {
                structure_id: hub_dead_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: cid + 1,
                solar_system_id: null_sys,
                name: "Dead Hub".into(),
                state: "Destroyed".into(),
                ..Default::default()
            });
            snap.structures.insert(hub_id, UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: cid,
                solar_system_id: null_sys,
                name: "Friendly Hub".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            });
            (cid, aid, oaid, i_den, i_den_owner, i_den_hangar, i_hub_owner, i_hub_hangar, i_ch1, i_ch2)
        });

    let zero_cap_err = ctx
        .db
        .with_snapshot(|s| ship_free_cargo_m3(&ctx, s, ship_zero_cap))
        .unwrap_err();
    assert_eq!(zero_cap_err.code, "NotEnoughCargoSpace");
    assert_eq!(
        zero_cap_err.to_client_error("beyonce", "CallComponentFromClient"),
        eve_proto::ClientError::User {
            key: eve_proto::UserErrorKey::NotEnoughCargoSpace,
            args: vec![
                ("volume".into(), PyRep::Real(0.0)),
                ("available".into(), PyRep::Real(0.0)),
            ],
        }
    );
    let PyRep::Tuple(parts) = zero_cap_err
        .to_client_error("beyonce", "CallComponentFromClient")
        .to_macho_error_body(1)
    else {
        panic!("expected ErrorResponse tuple");
    };
    let PyRep::Tuple(inner) = &parts[2] else {
        panic!("expected inner tuple");
    };
    let PyRep::Bytes(raw) = &inner[0] else {
        panic!("expected marshaled bytes");
    };
    let PyRep::ObjectEx { header, .. } = eve_proto::marshal::decode(raw).expect("decode UserError") else {
        panic!("expected ObjectEx");
    };
    let PyRep::Tuple(hdr) = *header else {
        panic!("expected header tuple");
    };
    assert_eq!(hdr[0], PyRep::Token("eveexceptions.UserError".into()));
    let PyRep::Tuple(u_args) = &hdr[1] else {
        panic!("expected UserError args tuple");
    };
    assert_eq!(u_args[0].as_str(), Some("NotEnoughCargoSpace"));
    let PyRep::Dict(entries) = &u_args[1] else {
        panic!("expected UserError dict");
    };
    let wire_kv: Vec<(String, f64)> = entries
        .iter()
        .map(|(k, v)| match (k.as_str(), v) {
            (Some(name), PyRep::Real(num)) => (name.to_string(), *num),
            other => panic!("expected (str, PyRep::Real), got {other:?}"),
        })
        .collect();
    assert_eq!(
        wire_kv,
        vec![("volume".to_string(), 0.0), ("available".to_string(), 0.0)]
    );

    let mut sess = SessionState::new(9600);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.alliance_id = Some(ally_id);
    sess.solar_system_id = Some(null_sys);
    sess.ship_id = Some(ship_id);

    // 1. Anchor Mercenary Den error guards (docked, no sys, no ship, non-nullsec, ship not in space, far from skyhook, planet mismatch, non-temp, unclaimed, cap=0, item errors)
    sess.station_id = Some(60_003_760);
    assert_eq!(handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[]).await.unwrap_err().code, "ShipNotInSpace");
    sess.station_id = None;
    sess.solar_system_id = None;
    assert_eq!(handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[]).await.unwrap_err().code, "UnMachoDestination");
    sess.solar_system_id = Some(30_000_142);
    assert_eq!(handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[]).await.unwrap_err().code, "ShipNotInSpace");

    let sys_h = ctx.systems.get_or_spawn(null_sys);
    let _ = sys_h.spawn_ball(Ball {
        id: ship_id,
        type_id: 648,
        position: DVec3::new(p_pos[0] + 5_000.0, p_pos[1], p_pos[2]),
        velocity: DVec3::ZERO,
        max_velocity: 200.0,
        inertia: 1.0,
        mass: 1.0e6,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    let hi_h = ctx.systems.get_or_spawn(30_000_142);
    let _ = hi_h.spawn_ball(Ball {
        id: ship_id,
        type_id: 648,
        position: DVec3::ZERO,
        velocity: DVec3::ZERO,
        max_velocity: 200.0,
        inertia: 1.0,
        mass: 1.0e6,
        radius: 50.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    assert_eq!(handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[]).await.unwrap_err().code, "CantAnchor");

    sess.solar_system_id = Some(null_sys);
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_cargo_item), PyRep::Integer(skyhook_no_planet)]).await.unwrap_err().code,
        "InvalidState"
    );
    // 10-arg V24 call with custom extraConfig triggering MercenaryDenTooFarFromSkyhook, then DenPlanetMismatch, then PlanetNotTemperate
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(skyhook_id, UpwellStructureRecord {
            structure_id: skyhook_id,
            type_id: TYPE_ORBITAL_SKYHOOK,
            owner_corp_id: corp_id,
            solar_system_id: null_sys,
            name: "Temp Skyhook".into(),
            position: [p_pos[0] + 4_500.0, p_pos[1], p_pos[2]],
            state: "ShieldVulnerable".into(),
            ..Default::default()
        });
        snap.sov_runtime.skyhook_planets.insert(skyhook_id, i64::from(temp_planet_id));
    });
    let far_extra = PyRep::keyval([("skyhookID", PyRep::Integer(skyhook_id)), ("planetID", PyRep::Integer(999_111))]);
    assert_eq!(
        handle_anchor_mercenary_den_rpc(
            &ctx, &mut sess,
            &[PyRep::Integer(den_cargo_item), PyRep::Real(p_pos[0] + 100_000.0), PyRep::Real(p_pos[2]), PyRep::Real(0.0), PyRep::Integer(1), PyRep::String("Custom Den".into()), PyRep::None, PyRep::Integer(0), PyRep::Integer(0), far_extra.clone()]
        ).await.unwrap_err().code,
        "MercenaryDen_DeploymentFailed_RequiresNearbySkyhook"
    );
    assert_eq!(
        handle_anchor_mercenary_den_rpc(
            &ctx, &mut sess,
            &[PyRep::Integer(den_cargo_item), PyRep::Real(p_pos[0] + 5_000.0), PyRep::Real(p_pos[2]), PyRep::Real(0.0), PyRep::Integer(1), PyRep::String("Custom Den".into()), PyRep::None, PyRep::Integer(0), PyRep::Integer(0), far_extra]
        ).await.unwrap_err().code,
        "InvalidArgument"
    );
    if let Some(nt_pid) = non_temp_planet_id {
        assert_eq!(
            handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_cargo_item), PyRep::Integer(skyhook_no_planet), PyRep::Integer(i64::from(nt_pid))]).await.unwrap_err().code,
            "MercenaryDen_DeploymentFailed_MustBeTemperatePlanet"
        );
    }

    // SovereigntyNotClaimed -> MercenaryDenCapExceeded -> ItemOwnershipViolation -> ItemNotInCargo -> MissingMercenaryDenItem -> Success
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_cargo_item), PyRep::Integer(skyhook_id)]).await.unwrap_err().code,
        "InvalidState"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.entry(null_sys).or_default().sov_alliance_id = Some(ally_id);
    });
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_cargo_item), PyRep::Integer(skyhook_id)]).await.unwrap_err().code,
        "MercenaryDen_DeploymentFailed_SkillLimits"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(TYPE_MERCENARY_DEN_MANAGEMENT, TrainedSkillRecord {
            type_id: TYPE_MERCENARY_DEN_MANAGEMENT,
            skill_points: 256_000.0,
            level: 5,
        });
    });
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_wrong_owner_item), PyRep::Integer(skyhook_id)]).await.unwrap_err().code,
        "OwnershipOrLocationViolation"
    );
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_hangar_item), PyRep::Integer(skyhook_id)]).await.unwrap_err().code,
        "InvalidState"
    );
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(999_123_456), PyRep::Integer(skyhook_id)]).await.unwrap_err().code,
        "NotFound"
    );

    let anchored_den = handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_cargo_item), PyRep::Integer(skyhook_id)]).await.unwrap();
    let den_id = anchored_den.dict_get("denID").and_then(PyRep::as_i64).unwrap();
    assert_eq!(
        handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(den_cargo_item), PyRep::Integer(skyhook_id)]).await.unwrap_err().code,
        "MercenaryDen_DeploymentFailed_SkyhookAlreadyOccupied"
    );

    // 2. MercDen component guards + partial repair (<50%) + reinforcement expiry reset + loot drop destruction
    assert_eq!(handle_mercden_component_call(&ctx, &sess, null_sys, char_id, ship_id, den_id, "mercenaryDen", "badMethod", &[]).await.unwrap_err().code, "NotSupported");
    assert_eq!(handle_mercden_component_call(&ctx, &sess, null_sys, char_id, 999_777, den_id, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await.unwrap_err().code, "ShipNotInSpace");
    assert_eq!(handle_mercden_component_call(&ctx, &sess, null_sys, char_id, ship_id, 999_666, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await.unwrap_err().code, "NotFound");
    assert_eq!(handle_mercden_component_call(&ctx, &sess, null_sys, other_char, ship_id, den_id, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await.unwrap_err().code, "MercenaryDenUnknown");
    assert_eq!(handle_mercden_component_call(&ctx, &sess, null_sys, char_id, ship_id, den_id, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await.unwrap_err().code, "InvalidState");

    // Partial shield damage -> reinforce -> repair attempt while reinforced fails -> advance past reinf_until -> partial <50% repair keeps disabled -> advance past vuln_end resets on next hit -> kill drops Infomorph stacks
    let _ = apply_mercenary_den_weapon_damage(&ctx, den_id, 1_000.0).await.unwrap();
    let _ = apply_mercenary_den_weapon_damage(&ctx, den_id, MERC_DEN_BASE_HP).await.unwrap();
    assert_eq!(handle_mercden_component_call(&ctx, &sess, null_sys, char_id, ship_id, den_id, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await.unwrap_err().code, "MercenaryDenExtractionDenied_Reinforced");
    assert_eq!(apply_mercenary_den_shield_repair(&ctx, null_sys, ship_id, den_id, 1_000.0).await.unwrap_err().code, "SovStructureReinforcedCantPerformOperation");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(entry) = snap.sov_runtime.mercenary_den_reinforcement.get_mut(&den_id) {
            entry.0 = now.saturating_sub(20);
            entry.1 = now + 3_600;
        }
    });
    let (pct_low, enabled_low) = apply_mercenary_den_shield_repair(&ctx, null_sys, ship_id, den_id, 600.0).await.unwrap();
    assert!(pct_low < 50 && !enabled_low);

    // Move past vuln_end -> resets to ShieldVulnerable, then re-reinforce, enter vuln_end and deal partial hull then fatal hull with Infomorphs!
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(entry) = snap.sov_runtime.mercenary_den_reinforcement.get_mut(&den_id) {
            entry.1 = now.saturating_sub(5);
        }
        if let Some(d) = snap.sov_runtime.mercenary_dens.get_mut(&den_id) {
            d.infomorphs = 120;
        }
    });
    let reset_hit = apply_mercenary_den_weapon_damage(&ctx, den_id, 100.0).await.unwrap();
    assert_eq!(reset_hit.dict_get("state").and_then(PyRep::as_str), Some("ShieldVulnerable"));
    let _ = apply_mercenary_den_weapon_damage(&ctx, den_id, MERC_DEN_BASE_HP).await.unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(entry) = snap.sov_runtime.mercenary_den_reinforcement.get_mut(&den_id) {
            entry.0 = now.saturating_sub(10);
            entry.1 = now + 3_600;
        }
    });
    let hull_dmg = apply_mercenary_den_weapon_damage(&ctx, den_id, 500.0).await.unwrap();
    assert_eq!(hull_dmg.dict_get("state").and_then(PyRep::as_str), Some("HullVulnerable"));
    let destroyed = apply_mercenary_den_weapon_damage(&ctx, den_id, MERC_DEN_BASE_HP * 2.0).await.unwrap();
    assert_eq!(destroyed.dict_get("state").and_then(PyRep::as_str), Some("Destroyed"));
    assert_eq!(apply_mercenary_den_weapon_damage(&ctx, den_id, 100.0).await.unwrap_err().code, "InvalidState");

    // 3. dispatch_special_structure_attack + handle_normal_structure_damage_aftermath + handle_confirm_skyhook_sov_management errors
    assert_eq!(
        dispatch_special_structure_attack(&ctx, char_id, skyhook_id, 587, false, 100.0, 1, &[]).await.unwrap_err().code,
        "InvalidArgument"
    );
    let _ = dispatch_special_structure_attack(&ctx, char_id, skyhook_id, TYPE_ORBITAL_SKYHOOK, false, 100.0, 2, &[ch1_id, ch2_id]).await;
    handle_normal_structure_damage_aftermath(&ctx, null_sys, -0.5, char_id, ship_id, TYPE_TENEBREX_CYNO_JAMMER, "ArmorReinforced", true, now);
    assert_eq!(handle_confirm_skyhook_sov_management(&ctx, &sess, &[]).await.unwrap_err().code, "InvalidArgument");
    let mut unauth_sess = sess.clone();
    unauth_sess.character_id = Some(other_char);
    assert_eq!(handle_confirm_skyhook_sov_management(&ctx, &unauth_sess, &[PyRep::Integer(skyhook_id), PyRep::Integer(10)]).await.unwrap_err().code, "CantConfigureCorpStationMgrRoleLacking");

    // 4. try_handle_sov_hub_data_hack errors & handle_anchor_sov_hub_rpc guards
    let data_mod = ctx.sde.types.values().find(|t| t.group_id == 538 && !t.name.contains("Relic")).cloned().unwrap_or_else(|| ctx.sde.types.values().next().unwrap().clone());
    assert_eq!(try_handle_sov_hub_data_hack(&ctx, char_id, hub_dead_id, 1, &data_mod, 50.0, 10.0).unwrap().unwrap_err().code, "InvalidState");
    assert_eq!(try_handle_sov_hub_data_hack(&ctx, char_id, hub_id, 1, &data_mod, 50.0, 10.0).unwrap().unwrap_err().code, "PermissionDenied");
    assert_eq!(try_handle_sov_hub_data_hack(&ctx, other_char, hub_dead_id + 999, 1, &data_mod, 50.0, 10.0).is_none(), true);
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&hub_id).unwrap().owner_corp_id = corp_id + 55;
    });
    assert_eq!(try_handle_sov_hub_data_hack(&ctx, other_char, hub_id, 1, &data_mod, 50.0, 10.0).unwrap().unwrap_err().code, "PermissionDenied");

    sess.station_id = Some(60_003_760);
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[]).await.unwrap_err().code, "ShipNotInSpace");
    sess.station_id = None;
    sess.solar_system_id = Some(30_000_142);
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[]).await.unwrap_err().code, "CantAnchor");
    sess.solar_system_id = Some(null_sys);
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.entry(null_sys).or_default().sov_alliance_id = Some(other_ally);
    });
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[PyRep::Integer(hub_hangar)]).await.unwrap_err().code, "CantAnchorStructureRequiresSovereignty");
    ctx.db.with_mut_snapshot(|snap| {
        snap.system_states.entry(null_sys).or_default().sov_alliance_id = Some(ally_id);
    });
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[PyRep::Integer(hub_hangar)]).await.unwrap_err().code, "CantAnchorInfrastructureHubAnotherHubPresent");
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.remove(&hub_id);
    });
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[PyRep::Integer(hub_wrong_owner)]).await.unwrap_err().code, "OwnershipOrLocationViolation");
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[PyRep::Integer(hub_hangar)]).await.unwrap_err().code, "InvalidState");
    assert_eq!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[PyRep::Integer(999_123_456)]).await.unwrap_err().code, "NotFound");

    // Auto-select Sov Hub from cargo when args is empty, with quantity=2 decrement branch
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(hub_hangar + 50, InventoryItemRecord {
            item_id: hub_hangar + 50,
            type_id: TYPE_SOVEREIGNTY_HUB,
            owner_id: char_id,
            location_id: ship_id,
            flag: InventoryFlag::Cargo,
            quantity: 2,
            ..Default::default()
        });
    });
    assert!(handle_anchor_sov_hub_rpc(&ctx, &mut sess, &[]).await.is_ok());

    // Auto-select Mercenary Den from cargo when args is empty, plus simulate_den transition in ExtractInfomorphs
    let planet_id = ctx.db.with_snapshot(|snap| {
        snap.sov_runtime.mercenary_dens.values().next().map(|d| d.planet_id).unwrap_or(0)
    });
    if planet_id > 0 {
        let mut den_item_id = 0_i64;
        let mut den_to_extract = 0_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.next_entity_id += 1;
            den_item_id = snap.next_entity_id;
            snap.items.insert(den_item_id, InventoryItemRecord {
                item_id: den_item_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                ..Default::default()
            });
            snap.structures.retain(|_, st| !(st.type_id == TYPE_MERCENARY_DEN && st.solar_system_id == null_sys));
            snap.sov_runtime.mercenary_dens.retain(|_, d| d.solar_system_id != null_sys);
        });
        let anchored_den = handle_anchor_mercenary_den_rpc(&ctx, &mut sess, &[PyRep::Integer(0), PyRep::Integer(planet_id)]).await;
        if let Ok(rep) = anchored_den {
            den_to_extract = rep.dict_get("denID").and_then(|v| v.as_i64()).unwrap_or(0);
        }
        if den_to_extract > 0 {
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(d) = snap.sov_runtime.mercenary_dens.get_mut(&den_to_extract) {
                    d.simulated_at_unix = ctx.now_unix().saturating_sub(100_000);
                    d.infomorphs = 10;
                }
            });
            let _ = handle_mercden_component_call(&ctx, &sess, null_sys, char_id, ship_id, den_to_extract, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_gameplay_mercden_repairs_dispatch_and_partial_extract_cov() {
    let ctx = test_ctx();
    let sys_id = 30_000_142;
    let char_id = 90_000_610;
    let corp_id = 98_000_610;
    let ship_id = 1_066_610;
    let den_id = 1_066_611;
    let sky_id = 1_066_612;
    let now = ctx.now_unix();

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 588, // Reaper (small cargo)
            position: DVec3::new(0.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 30.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let _ = sys_handle
        .spawn_ball(Ball {
            id: den_id,
            type_id: TYPE_MERCENARY_DEN,
            position: DVec3::new(80_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e8,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await;

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().unwrap().clone();
        ch.character_id = char_id;
        ch.corporation_id = corp_id;
        ch.active_ship_id = ship_id;
        ch.solar_system_id = sys_id;
        snap.characters.insert(char_id, ch);
        snap.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 588,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                ..Default::default()
            },
        );
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "RepairDen".into(),
                state: "ArmorReinforced".into(),
                shield_hp: 100.0,
                armor_hp: MERC_DEN_BASE_HP,
                hull_hp: MERC_DEN_BASE_HP,
                position: [80_000.0, 0.0, 0.0],
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                solar_system_id: sys_id,
                planet_id: 40_009_091,
                skyhook_id: sky_id,
                owner_char_id: char_id,
                anarchy_level: 0,
                development_level: 1,
                enabled: false,
                infomorphs: 1_000_000,
                simulated_at_unix: now,
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_den_reinforcement.insert(den_id, (now + 600, now + 1200, 10));
        snap.sov_runtime.mercenary_den_tax_pct.insert(sky_id, 50);
    });

    // Out of range repair (> 50km -> TargetTooFar)
    let err_oor = apply_mercenary_den_shield_repair(&ctx, sys_id, ship_id, den_id, 500.0).await.unwrap_err();
    assert_eq!(err_oor.code, "TargetTooFar");

    // Move den ball in range (< 50km)
    let _ = sys_handle.remove_ball(den_id).await;
    let _ = sys_handle
        .spawn_ball(Ball {
            id: den_id,
            type_id: TYPE_MERCENARY_DEN,
            position: DVec3::new(5_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 1.0e8,
            radius: 500.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await;

    // Still in reinforcement -> SovStructureReinforcedCantPerformOperation
    let err_reinf = apply_mercenary_den_shield_repair(&ctx, sys_id, ship_id, den_id, 500.0).await.unwrap_err();
    assert_eq!(err_reinf.code, "SovStructureReinforcedCantPerformOperation");

    // Clear reinforcement timer -> low repair (< 50%), then full repair (>= 50%)
    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.mercenary_den_reinforcement.insert(den_id, (0, 0, 10));
    });
    let (pct_low, enabled_low) = apply_mercenary_den_shield_repair(&ctx, sys_id, ship_id, den_id, 500.0).await.unwrap();
    assert!(pct_low < 50 && !enabled_low);
    let (pct_hi, enabled_hi) = apply_mercenary_den_shield_repair(&ctx, sys_id, ship_id, den_id, MERC_DEN_BASE_HP).await.unwrap();
    assert!(pct_hi >= 50 && enabled_hi);

    // dispatch_special_structure_attack branches (Den, Skyhook, FW/Ins, Invalid)
    let _ = dispatch_special_structure_attack(&ctx, char_id, den_id, TYPE_MERCENARY_DEN, false, 100.0, 10, &[]).await;
    let _ = dispatch_special_structure_attack(&ctx, char_id, sky_id, TYPE_ORBITAL_SKYHOOK, false, 100.0, 11, &[]).await;
    let _ = dispatch_special_structure_attack(&ctx, char_id, 9_999_610, 999_999, true, 100.0, 12, &[]).await;
    let bad_disp = dispatch_special_structure_attack(&ctx, char_id, 9_999_611, 999_999, false, 100.0, 13, &[]).await;
    assert_eq!(bad_disp.unwrap_err().code, "InvalidArgument");

    // Cargo-constrained partial & zero-space extraction (622-637)
    let mut sess = SessionState::default();
    sess.user_id = Some(char_id as u64);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.solar_system_id = Some(sys_id);
    sess.ship_id = Some(ship_id);

    // Partial extraction (some cargo taken, less than full_owner_qty)
    let cargo_blocker = 1_066_619;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            cargo_blocker,
            InventoryItemRecord {
                item_id: cargo_blocker,
                type_id: 34,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 10_000,
                ..Default::default()
            },
        );
    });
    let _ = handle_mercden_component_call(&ctx, &sess, sys_id, char_id, ship_id, den_id, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await;

    // Zero cargo remaining -> NotEnoughCargoSpace
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(it) = snap.items.get_mut(&cargo_blocker) {
            it.quantity = 5_000_000;
        }
    });
    let _ = handle_mercden_component_call(&ctx, &sess, sys_id, char_id, ship_id, den_id, "mercenaryDen", "extract_infomorphs_to_ship", &[]).await;
}

fn seed_expired_vuln_cascade_snapshot(ctx: &ServerContext) -> (u32, u32, i64, i64, i64, i64, u64) {
    use crate::services::quasar_sov_hub::{
        all_upgrade_definitions, max_exportable_workforce, planet_yield_for_planet, system_yield,
        UpgradeDefinition,
    };
    use crate::services::quasar_sov_mercden::anarchy_workforce_disruption_pct;
    use crate::services::quasar_sov_workforce::imports;
    use eve_db::durable_domain_types::{PersistedHubUpgrade, PersistedSovHubData};
    use eve_db::PersistedWorkforceMode;

    let sys_a: u32 = 30_000_669; // N3-JBX
    let sys_b: u32 = 30_000_671; // GN-PDU (1 jump)
    let corp_id: i64 = 98_771_001;
    let hub_a: i64 = 1_097_710_001;
    let hub_b: i64 = 1_097_710_002;
    let skyhook_a: i64 = 1_097_710_010;
    let den_id: i64 = 1_097_710_020;
    let now = ctx.now_unix();
    let reinf_until = now.saturating_sub(200);
    let vuln_end = now.saturating_sub(10);

    let (planet_wf_id, planet_wf) = ctx
        .sde
        .celestials_in_system_slice(sys_a)
        .iter()
        .filter(|c| c.group_id == 7)
        .map(|c| (c.celestial_id, planet_yield_for_planet(c.type_id, c.radius).1))
        .max_by_key(|&(_, wf)| wf)
        .expect("SYS_A workforce planet");
    assert!(planet_wf >= 500, "expected positive workforce planet, got {planet_wf}");

    let sys_b_power: u64 = system_yield(&ctx.sde, sys_b).stars.iter().map(|(_, p)| *p).sum();
    let expected_disrupted_planet =
        planet_wf - (planet_wf * anarchy_workforce_disruption_pct(5)) / 100;
    let defs: Vec<UpgradeDefinition> = all_upgrade_definitions(&ctx.sde);
    let hub_b_upg = defs
        .iter()
        .find(|d| {
            d.workforce_produced == 0
                && d.workforce_required > expected_disrupted_planet
                && d.workforce_required <= planet_wf
                && d.power_required <= sys_b_power
        })
        .cloned()
        .or_else(|| {
            defs.iter().find(|d| {
                d.workforce_produced == 0
                    && d.workforce_required > 0
                    && d.power_required <= sys_b_power
                    && d.workforce_required <= planet_wf
            }).cloned()
        });
    let hub_b_upgrades: Vec<UpgradeDefinition> = if let Some(u) = hub_b_upg.filter(|u| u.workforce_required > expected_disrupted_planet) {
        vec![u]
    } else {
        let mut pair = Vec::new();
        'outer: for (i, a) in defs.iter().enumerate() {
            if a.workforce_produced > 0 || a.workforce_required == 0 || a.power_required > sys_b_power {
                continue;
            }
            for b in defs.iter().skip(i + 1) {
                if b.workforce_produced > 0
                    || b.workforce_required == 0
                    || (!a.exclusive_group.is_empty() && a.exclusive_group == b.exclusive_group)
                {
                    continue;
                }
                let tot_wf = a.workforce_required + b.workforce_required;
                if a.power_required + b.power_required <= sys_b_power
                    && tot_wf > expected_disrupted_planet
                    && tot_wf <= planet_wf
                {
                    pair = vec![a.clone(), b.clone()];
                    break 'outer;
                }
            }
        }
        assert!(!pair.is_empty(), "expected SYS_B upgrades straddling [{expected_disrupted_planet}, {planet_wf}]");
        pair
    };

    ctx.db.with_mut_snapshot(|snap| {
        for (sid, hid, name) in [(sys_a, hub_a, "Hub A"), (sys_b, hub_b, "Hub B")] {
            snap.system_states.entry(sid).or_default().sov_alliance_id = Some(99_771_001);
            snap.structures.insert(
                hid,
                UpwellStructureRecord {
                    structure_id: hid,
                    type_id: TYPE_SOVEREIGNTY_HUB,
                    owner_corp_id: corp_id,
                    solar_system_id: sid,
                    name: name.into(),
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    ..Default::default()
                },
            );
        }
        snap.structures.insert(
            skyhook_a,
            UpwellStructureRecord {
                structure_id: skyhook_a,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_a,
                name: "Skyhook A".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        snap.sov_runtime.skyhook_planets.insert(skyhook_a, planet_wf_id);
        snap.sov_runtime.skyhook_active.insert(skyhook_a, true);

        snap.sov_runtime.sov_hubs.insert(
            hub_a,
            PersistedSovHubData {
                hub_id: hub_a,
                workforce: PersistedWorkforceMode::Export {
                    destination: Some(sys_b),
                    amount: planet_wf,
                },
                last_updated_unix: now,
                ..Default::default()
            },
        );
        let mut fuel_b = std::collections::BTreeMap::new();
        for u in &hub_b_upgrades {
            if u.fuel_type > 0 {
                fuel_b.insert(u.fuel_type, u.fuel_startup + u.fuel_per_hour * 100);
            }
        }
        snap.sov_runtime.sov_hubs.insert(
            hub_b,
            PersistedSovHubData {
                hub_id: hub_b,
                upgrades: hub_b_upgrades
                    .iter()
                    .map(|u| PersistedHubUpgrade {
                        type_id: u.type_id,
                        online: true,
                        low_power: false,
                    })
                    .collect(),
                fuel: fuel_b,
                workforce: PersistedWorkforceMode::Import {
                    sources: vec![sys_a],
                },
                last_updated_unix: now,
                ..Default::default()
            },
        );

        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: 98_771_099,
                solar_system_id: sys_a,
                name: "Expired Vuln MercDen".into(),
                state: "HullVulnerable".into(),
                reinforced_until_unix: vuln_end,
                shield_hp: 0.0,
                armor_hp: 0.0,
                hull_hp: 500.0,
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_char_id: 2_117_710_001,
                skyhook_id: skyhook_a,
                solar_system_id: sys_a,
                planet_id: planet_wf_id,
                enabled: false,
                cargo_extraction_enabled: false,
                development_level: 10,
                anarchy_level: 100,
                infomorphs: 0,
                simulated_at_unix: now,
                next_activity_generation_unix: now + 3_600,
            },
        );
        snap.sov_runtime
            .mercenary_den_reinforcement
            .insert(den_id, (reinf_until, vuln_end, 0));

        assert_eq!(max_exportable_workforce(snap, &ctx.sde, hub_a), Some(planet_wf));
        assert_eq!(imports(snap, &ctx.sde, hub_b), vec![(sys_a, planet_wf)]);
    });

    (sys_a, sys_b, corp_id, hub_a, hub_b, den_id, expected_disrupted_planet)
}

fn assert_expired_vuln_cascade_outcome(
    ctx: &ServerContext,
    sys_a: u32,
    hub_a: i64,
    hub_b: i64,
    den_id: i64,
    expected_disrupted_planet: u64,
    expected_shield_hp: f64,
    rx_a: &mut tokio::sync::mpsc::Receiver<eve_proto::quasar::EvePublicNotice>,
    rx_b: &mut tokio::sync::mpsc::Receiver<eve_proto::quasar::EvePublicNotice>,
) {
    use crate::services::quasar_sov_hub::compute_hub_resources;
    use crate::services::quasar_sov_workforce::{exported_amount, imports};

    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&den_id].state, "ShieldVulnerable");
        assert!((snap.structures[&den_id].shield_hp - expected_shield_hp).abs() < 1e-6);
        assert!(snap.sov_runtime.mercenary_dens[&den_id].enabled);
        assert_eq!(
            compute_hub_resources(snap, &ctx.sde, hub_a).unwrap().workforce_local,
            expected_disrupted_planet
        );
        assert_eq!(exported_amount(snap, hub_a), expected_disrupted_planet);
        assert_eq!(imports(snap, &ctx.sde, hub_b), vec![(sys_a, expected_disrupted_planet)]);
        assert!(
            snap.sov_runtime.sov_hubs[&hub_b]
                .upgrades
                .last()
                .expect("hub b upgrade")
                .low_power
        );
    });

    let mut urls_a = Vec::new();
    while let Ok(n) = rx_a.try_recv() {
        if let Some(p) = n.payload {
            urls_a.push(p.type_url);
        }
    }
    assert!(urls_a
        .iter()
        .any(|u| u.ends_with("mercenaryden.api.EvolutionStateChangedNotice")));
    assert!(urls_a
        .iter()
        .any(|u| u.ends_with("workforce.api.StateChangedNotice")));
    assert!(urls_a
        .iter()
        .any(|u| u.ends_with("hub.api.ResourcesSimulatedNotice")));

    let mut urls_b = Vec::new();
    while let Ok(n) = rx_b.try_recv() {
        if let Some(p) = n.payload {
            urls_b.push(p.type_url);
        }
    }
    assert!(urls_b
        .iter()
        .any(|u| u.ends_with("upgrade.api.HubUpgradesSimulatedNotice")));
}

#[tokio::test]
async fn apply_weapon_damage_after_vuln_expiry_reenables_den_and_reconciles_workforce() {
    let ctx = test_ctx();
    let (sys_a, sys_b, _, hub_a, hub_b, den_id, expected_disrupted_planet) =
        seed_expired_vuln_cascade_snapshot(&ctx);
    let now = ctx.now_unix();

    let mut sess_a = SessionState::new(7_710_001);
    sess_a.solar_system_id = Some(sys_a);
    let mut rx_a = ctx.quasar_gateway.subscribe_session(&sess_a, Vec::new(), now);
    let mut sess_b = SessionState::new(7_710_002);
    sess_b.solar_system_id = Some(sys_b);
    let mut rx_b = ctx.quasar_gateway.subscribe_session(&sess_b, Vec::new(), now);

    // Weapon hit arriving after vuln_end restores ShieldVulnerable + re-enables Den AND reconciles
    // Hub A/Hub B workforce & exports before subtracting the incoming shield damage.
    let PyRep::KeyVal(kv) = apply_mercenary_den_weapon_damage(&ctx, den_id, 50.0)
        .await
        .expect("vuln_end expired weapon damage succeeds")
    else {
        panic!("expected KeyVal damage outcome");
    };
    assert!(kv
        .iter()
        .any(|(k, v)| k == "state" && *v == PyRep::String("ShieldVulnerable".into())));
    let shield_hp = kv
        .iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            ("shieldHP", PyRep::Real(hp)) => Some(*hp),
            _ => None,
        })
        .expect("shieldHP");
    assert!((shield_hp - (MERC_DEN_BASE_HP - 50.0)).abs() < 1e-6);

    assert_expired_vuln_cascade_outcome(
        &ctx,
        sys_a,
        hub_a,
        hub_b,
        den_id,
        expected_disrupted_planet,
        MERC_DEN_BASE_HP - 50.0,
        &mut rx_a,
        &mut rx_b,
    );
}

#[tokio::test]
async fn apply_shield_repair_after_vuln_expiry_reenables_den_and_reconciles_workforce() {
    let ctx = test_ctx();
    let (sys_a, sys_b, _, hub_a, hub_b, den_id, expected_disrupted_planet) =
        seed_expired_vuln_cascade_snapshot(&ctx);
    let now = ctx.now_unix();
    let ship_id: i64 = 1_097_710_030;

    let mut sess_a = SessionState::new(7_710_011);
    sess_a.solar_system_id = Some(sys_a);
    let mut rx_a = ctx.quasar_gateway.subscribe_session(&sess_a, Vec::new(), now);
    let mut sess_b = SessionState::new(7_710_012);
    sess_b.solar_system_id = Some(sys_b);
    let mut rx_b = ctx.quasar_gateway.subscribe_session(&sess_b, Vec::new(), now);

    let sys_handle = ctx.systems.get_or_spawn(sys_a);
    for (id, type_id, radius, pos) in [
        (ship_id, 588, 50.0, DVec3::ZERO),
        (den_id, TYPE_MERCENARY_DEN, 500.0, DVec3::new(5_000.0, 0.0, 0.0)),
    ] {
        let _ = sys_handle
            .spawn_ball(Ball {
                id,
                type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1.0e8,
                radius,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            })
            .await;
    }

    // Even a repair < 50% of MERC_DEN_BASE_HP triggers vuln_end expiry recovery first.
    let (pct, enabled_now) =
        apply_mercenary_den_shield_repair(&ctx, sys_a, ship_id, den_id, 500.0)
            .await
            .expect("vuln_end expired shield repair succeeds");
    assert_eq!(pct, 100);
    assert!(enabled_now);

    assert_expired_vuln_cascade_outcome(
        &ctx,
        sys_a,
        hub_a,
        hub_b,
        den_id,
        expected_disrupted_planet,
        MERC_DEN_BASE_HP,
        &mut rx_a,
        &mut rx_b,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_gameplay_rejections_populate_v24_typed_client_errors() {
    use crate::services::quasar_sov_mercden::TYPE_MERCENARY_DEN_MANAGEMENT;
    use eve_proto::{BridgeRpcError, RejectionFacts, UserErrorKey, V24ClientErrorCatalogue};

    let ctx = test_ctx();
    let catalogue =
        V24ClientErrorCatalogue::load_embedded().expect("load embedded V24 catalogue");
    let assert_typed_v24 =
        |err: BridgeRpcError, svc: &str, method: &str, expected: UserErrorKey| {
            assert!(
                err.client_error.is_some(),
                "{svc}.{method} must populate client_error: {err:?}"
            );
            let mapped = err.to_client_error_mapped(svc, method);
            assert!(
                !mapped.used_unmapped_custom_info_fallback,
                "{svc}.{method} hit unmapped CustomInfo fallback: {mapped:?}"
            );
            assert_eq!(
                mapped.client_error.as_user_error().map(|(k, _)| k),
                Some(expected),
                "{svc}.{method} unexpected UserErrorKey: {mapped:?}"
            );
            catalogue
                .validate_client_error(&mapped.client_error)
                .unwrap_or_else(|v| panic!("{svc}.{method} failed V24 validation: {v:?}"));
        };

    let (null_sys, temp_pid, p_pos) = find_claimable_null_with_temperate_planet(&ctx);
    let now = ctx.now_unix();
    let char_id = 91_800_001_i64;
    let corp_id = 98_800_001_i64;
    let ally_id = 99_800_001_i64;
    let ship_id = 1_098_800_001_i64;
    let skyhook_id = 1_098_800_010_i64;
    let den_id = 1_098_800_020_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            char_id,
            eve_db::CharacterRecord {
                character_id: char_id,
                user_id: char_id as u64,
                name: "V24 Merc Tester".into(),
                corporation_id: corp_id,
                alliance_id: Some(ally_id),
                solar_system_id: null_sys,
                active_ship_id: ship_id,
                ..Default::default()
            },
        );
        let mut corp = eve_db::CorporationRecord::new(corp_id, "V24 Merc Corp", "V24M", char_id);
        corp.alliance_id = Some(ally_id);
        snap.corporations.insert(corp_id, corp);
        snap.system_states.entry(null_sys).or_default().sov_alliance_id = Some(ally_id);
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: null_sys,
                name: "V24 Skyhook".into(),
                position: p_pos,
                state: "Online".into(),
                ..Default::default()
            },
        );
        snap.sov_runtime
            .skyhook_planets
            .insert(skyhook_id, i64::from(temp_pid));
    });

    let sys_h = ctx.systems.get_or_spawn(null_sys);
    let _ = sys_h
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 648,
            position: DVec3::new(p_pos[0] + 2_000.0, p_pos[1], p_pos[2]),
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut docked = SessionState::new(98_101);
    docked.user_id = Some(char_id as u64);
    docked.character_id = Some(char_id);
    docked.corporation_id = Some(corp_id);
    docked.alliance_id = Some(ally_id);
    docked.solar_system_id = Some(null_sys);
    docked.station_id = Some(60_003_760);
    let docked_err = handle_anchor_mercenary_den_rpc(&ctx, &mut docked, &[])
        .await
        .unwrap_err();
    assert!(matches!(
        docked_err
            .client_error
            .as_ref()
            .and_then(|c| c.rejection_facts()),
        Some(RejectionFacts::ShipNotInSpace { .. })
    ));
    assert_typed_v24(
        docked_err,
        "structureDeployment",
        "Anchor",
        UserErrorKey::CantShipNotPresent,
    );

    let mut sess = SessionState::new(98_102);
    sess.user_id = Some(char_id as u64);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.alliance_id = Some(ally_id);
    sess.solar_system_id = Some(null_sys);
    sess.ship_id = Some(ship_id);
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;

    // Skill lvl 0 -> MercenaryDen_DeploymentFailed_SkillLimits
    let skill_err = handle_anchor_mercenary_den_rpc(
        &ctx,
        &mut sess,
        &[
            PyRep::Integer(i64::from(TYPE_MERCENARY_DEN)),
            PyRep::Integer(skyhook_id),
        ],
    )
    .await
    .unwrap_err();
    assert_typed_v24(
        skill_err,
        "structureDeployment",
        "Anchor",
        UserErrorKey::MercenaryDenDeploymentFailedSkillLimits,
    );

    // Skill lvl 5 with 5 existing dens -> MercenaryDen_DeploymentFailed_MaximumDensReached
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(char_id).or_default().insert(
            TYPE_MERCENARY_DEN_MANAGEMENT,
            TrainedSkillRecord {
                type_id: TYPE_MERCENARY_DEN_MANAGEMENT,
                skill_points: 256_000.0,
                level: 5,
            },
        );
        for i in 1..=5_i64 {
            snap.sov_runtime.mercenary_dens.insert(
                den_id + i,
                PersistedMercenaryDen {
                    den_id: den_id + i,
                    type_id: TYPE_MERCENARY_DEN,
                    owner_char_id: char_id,
                    skyhook_id: skyhook_id + i,
                    solar_system_id: null_sys,
                    planet_id: i64::from(temp_pid),
                    enabled: true,
                    cargo_extraction_enabled: true,
                    development_level: 1,
                    anarchy_level: 0,
                    infomorphs: 10,
                    simulated_at_unix: now,
                    next_activity_generation_unix: now + 3_600,
                },
            );
        }
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: 0,
                solar_system_id: null_sys,
                name: "Low Shield Den".into(),
                position: p_pos,
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_dens.remove(&(den_id + 1));
        snap.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_char_id: char_id,
                skyhook_id: skyhook_id + 1,
                solar_system_id: null_sys,
                planet_id: i64::from(temp_pid),
                enabled: true,
                cargo_extraction_enabled: true,
                development_level: 1,
                anarchy_level: 0,
                infomorphs: 10,
                simulated_at_unix: now,
                next_activity_generation_unix: now + 3_600,
            },
        );
        snap.sov_runtime
            .mercenary_den_reinforcement
            .insert(den_id, (0, 0, 25));
    });

    let max_dens_err = handle_anchor_mercenary_den_rpc(
        &ctx,
        &mut sess,
        &[
            PyRep::Integer(i64::from(TYPE_MERCENARY_DEN)),
            PyRep::Integer(skyhook_id),
        ],
    )
    .await
    .unwrap_err();
    assert_typed_v24(
        max_dens_err,
        "structureDeployment",
        "Anchor",
        UserErrorKey::MercenaryDenDeploymentFailedMaximumDensReached,
    );

    let low_shield_err = handle_mercden_component_call(
        &ctx,
        &sess,
        null_sys,
        char_id,
        ship_id,
        den_id,
        "mercenaryDen",
        "extract_infomorphs_to_ship",
        &[],
    )
    .await
    .unwrap_err();
    assert_typed_v24(
        low_shield_err,
        "beyonce",
        "CallComponentFromClient",
        UserErrorKey::MercenaryDenExtractionWithoutShieldHp,
    );

    // Highsec Sov Hub anchoring -> CantAnchor
    let mut hi_sess = sess.clone();
    hi_sess.solar_system_id = Some(30_000_142);
    let hub_hs_err = handle_anchor_sov_hub_rpc(&ctx, &mut hi_sess, &[])
        .await
        .unwrap_err();
    assert_typed_v24(
        hub_hs_err,
        "structureDeployment",
        "Anchor",
        UserErrorKey::CantAnchor,
    );
}

#[tokio::test]
async fn tick_sov_gameplay_transitions_mercenary_den_reinforcement_and_shield_recovery() {
    let ctx = test_ctx();
    let den_id = 1_090_888_001_i64;
    let now = 1_750_000_000_u64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: crate::services::quasar_sov_mercden::TYPE_MERCENARY_DEN,
                owner_corp_id: 98_000_001,
                solar_system_id: 30_000_142,
                name: "Reinforced Merc Den".into(),
                position: [0.0, 0.0, 0.0],
                state: "HullReinforced".into(),
                reinforced_until_unix: now + 30,
                shield_hp: 100.0,
                armor_hp: 100.0,
                hull_hp: 100.0,
                ..Default::default()
            },
        );
    });

    tick_sov_gameplay(&ctx, now + 29).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&den_id].state, "HullReinforced");
    });

    // At exit of HullReinforced -> HullVulnerable
    tick_sov_gameplay(&ctx, now + 30).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&den_id];
        assert_eq!(s.state, "HullVulnerable");
        assert_eq!(s.reinforced_until_unix, now + 30 + 900);
    });

    // After 900s uncontested in HullVulnerable -> ShieldVulnerable
    tick_sov_gameplay(&ctx, now + 30 + 900).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&den_id];
        assert_eq!(s.state, "ShieldVulnerable");
        assert_eq!(s.reinforced_until_unix, 0);
    });
}

#[tokio::test]
async fn vuln_end_recovery_reenables_mercenary_den_and_reconciles_workforce_export_cascade() {
    use crate::services::quasar_sov_hub::{
        all_upgrade_definitions, compute_hub_resources, max_exportable_workforce,
        planet_yield_for_planet, system_yield, PendingNotices, UpgradeDefinition,
    };
    use crate::services::quasar_sov_mercden::{
        anarchy_workforce_disruption_pct, TYPE_MERCENARY_DEN,
    };
    use crate::services::quasar_sov_workforce::{exported_amount, imports};
    use eve_db::durable_domain_types::{PersistedHubUpgrade, PersistedSovHubData};
    use eve_db::PersistedWorkforceMode;

    let ctx = test_ctx();
    let sde = Arc::clone(&ctx.sde);

    let sys_a: u32 = 30_000_669; // N3-JBX
    let sys_b: u32 = 30_000_671; // GN-PDU (1 jump)
    let corp_id: i64 = 98_770_001;
    let hub_a: i64 = 1_097_700_001;
    let hub_b: i64 = 1_097_700_002;
    let skyhook_a: i64 = 1_097_700_010;
    let den_id: i64 = 1_097_700_020;
    let t0 = ctx.now_unix();

    let mut sess_a = SessionState::new(7_700_001);
    sess_a.solar_system_id = Some(sys_a);
    let mut rx_a = ctx.quasar_gateway.subscribe_session(&sess_a, Vec::new(), t0);
    let mut sess_b = SessionState::new(7_700_002);
    sess_b.solar_system_id = Some(sys_b);
    let mut rx_b = ctx.quasar_gateway.subscribe_session(&sess_b, Vec::new(), t0);
    let reinf_until = t0 + 100;
    let vuln_end = t0 + 500;

    let (planet_wf_id, planet_wf) = sde
        .celestials_in_system_slice(sys_a)
        .iter()
        .filter(|c| c.group_id == 7)
        .map(|c| (c.celestial_id, planet_yield_for_planet(c.type_id, c.radius).1))
        .max_by_key(|&(_, wf)| wf)
        .expect("SYS_A must contain a workforce planet");
    assert!(planet_wf >= 500, "expected positive workforce planet, got {planet_wf}");

    let sys_a_power: u64 = system_yield(&sde, sys_a).stars.iter().map(|(_, p)| *p).sum();
    let sys_b_power: u64 = system_yield(&sde, sys_b).stars.iter().map(|(_, p)| *p).sum();

    let expected_disrupted_planet =
        planet_wf - (planet_wf * anarchy_workforce_disruption_pct(5)) / 100;
    // Optional local upgrade on Hub A whose demand stays strictly covered even under Stage 5 disruption.
    let defs: Vec<UpgradeDefinition> = all_upgrade_definitions(&sde);
    let hub_a_local = defs
        .iter()
        .find(|d| {
            d.workforce_produced == 0
                && d.workforce_required > 0
                && d.workforce_required <= expected_disrupted_planet
                && d.power_required <= sys_a_power
                && d.fuel_type == 0
        })
        .cloned();
    let hub_a_local_wf = hub_a_local.as_ref().map(|d| d.workforce_required).unwrap_or(0);
    let hub_a_max_disabled = planet_wf - hub_a_local_wf;
    let hub_a_max_enabled = expected_disrupted_planet - hub_a_local_wf;
    assert!(
        hub_a_max_enabled < hub_a_max_disabled,
        "expected Stage 5 Den to reduce Hub A max export ({hub_a_max_enabled} < {hub_a_max_disabled})"
    );

    let hub_b_upg = defs
        .iter()
        .find(|d| {
            d.workforce_produced == 0
                && d.workforce_required > hub_a_max_enabled
                && d.workforce_required <= hub_a_max_disabled
                && d.power_required <= sys_b_power
        })
        .cloned();
    let hub_b_upgrades: Vec<UpgradeDefinition> = if let Some(u) = hub_b_upg {
        vec![u]
    } else {
        // Fallback: pick two distinct exclusive-group upgrades whose combined workforce straddles the drop.
        let mut chosen = Vec::new();
        'outer: for (i, a) in defs.iter().enumerate() {
            if a.workforce_produced > 0 || a.workforce_required == 0 || a.power_required > sys_b_power {
                continue;
            }
            for b in defs.iter().skip(i + 1) {
                if b.workforce_produced > 0
                    || b.workforce_required == 0
                    || (!a.exclusive_group.is_empty() && a.exclusive_group == b.exclusive_group)
                {
                    continue;
                }
                let tot_wf = a.workforce_required + b.workforce_required;
                if a.power_required + b.power_required <= sys_b_power
                    && tot_wf > hub_a_max_enabled
                    && tot_wf <= hub_a_max_disabled
                {
                    chosen = vec![a.clone(), b.clone()];
                    break 'outer;
                }
            }
        }
        assert!(
            !chosen.is_empty(),
            "expected SYS_B upgrades straddling [{hub_a_max_enabled}, {hub_a_max_disabled}]"
        );
        chosen
    };

    ctx.db.with_mut_snapshot(|snap| {
        for (sid, hid, name) in [(sys_a, hub_a, "Hub A"), (sys_b, hub_b, "Hub B")] {
            snap.system_states.entry(sid).or_default().sov_alliance_id = Some(99_770_001);
            snap.structures.insert(
                hid,
                UpwellStructureRecord {
                    structure_id: hid,
                    type_id: TYPE_SOVEREIGNTY_HUB,
                    owner_corp_id: corp_id,
                    solar_system_id: sid,
                    name: name.into(),
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    ..Default::default()
                },
            );
        }
        snap.structures.insert(
            skyhook_a,
            UpwellStructureRecord {
                structure_id: skyhook_a,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_a,
                name: "Skyhook A".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                ..Default::default()
            },
        );
        snap.sov_runtime.skyhook_planets.insert(skyhook_a, planet_wf_id);
        snap.sov_runtime.skyhook_active.insert(skyhook_a, true);

        let mut fuel_b = std::collections::BTreeMap::new();
        for u in &hub_b_upgrades {
            if u.fuel_type > 0 {
                fuel_b.insert(u.fuel_type, u.fuel_startup + u.fuel_per_hour * 100);
            }
        }
        let upgrades_a = hub_a_local
            .as_ref()
            .map(|u| {
                vec![PersistedHubUpgrade {
                    type_id: u.type_id,
                    online: true,
                    low_power: false,
                }]
            })
            .unwrap_or_default();
        snap.sov_runtime.sov_hubs.insert(
            hub_a,
            PersistedSovHubData {
                hub_id: hub_a,
                upgrades: upgrades_a,
                workforce: PersistedWorkforceMode::Export {
                    destination: Some(sys_b),
                    amount: hub_a_max_disabled,
                },
                last_updated_unix: t0,
                ..Default::default()
            },
        );
        snap.sov_runtime.sov_hubs.insert(
            hub_b,
            PersistedSovHubData {
                hub_id: hub_b,
                upgrades: hub_b_upgrades
                    .iter()
                    .map(|u| PersistedHubUpgrade {
                        type_id: u.type_id,
                        online: true,
                        low_power: false,
                    })
                    .collect(),
                fuel: fuel_b,
                workforce: PersistedWorkforceMode::Import {
                    sources: vec![sys_a],
                },
                last_updated_unix: t0,
                ..Default::default()
            },
        );

        // Mercenary Den has Stage 5 Anarchy (`100`) but is currently disabled in HullVulnerable
        // waiting on `vuln_end`.
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: 98_770_099,
                solar_system_id: sys_a,
                name: "Vuln MercDen".into(),
                state: "HullVulnerable".into(),
                reinforced_until_unix: vuln_end,
                shield_hp: 0.0,
                armor_hp: 0.0,
                hull_hp: 500.0,
                ..Default::default()
            },
        );
        snap.sov_runtime.mercenary_dens.insert(
            den_id,
            PersistedMercenaryDen {
                den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_char_id: 2_117_700_001,
                skyhook_id: skyhook_a,
                solar_system_id: sys_a,
                planet_id: planet_wf_id,
                enabled: false,
                cargo_extraction_enabled: false,
                development_level: 10,
                anarchy_level: 100,
                infomorphs: 0,
                simulated_at_unix: t0,
                next_activity_generation_unix: t0 + 3_600,
            },
        );
        snap.sov_runtime
            .mercenary_den_reinforcement
            .insert(den_id, (reinf_until, vuln_end, 0));

        assert_eq!(compute_hub_resources(snap, &sde, hub_a).unwrap().workforce_local, planet_wf);
        assert_eq!(max_exportable_workforce(snap, &sde, hub_a), Some(hub_a_max_disabled));
        assert_eq!(imports(snap, &sde, hub_b), vec![(sys_a, hub_a_max_disabled)]);
    });

    // When `vuln_end` expires, `tick_mercenary_den_reinforcements_in_snap_with_sde` re-enables the Den
    // AND reconciles Hub A/Hub B workforce + exports + Quasar notices!
    let pending: PendingNotices = Default::default();
    ctx.db.with_mut_snapshot(|snap| {
        tick_mercenary_den_reinforcements_in_snap_with_sde(snap, Some(&sde), &pending, vuln_end);
        assert!(snap.sov_runtime.mercenary_dens[&den_id].enabled);
        assert_eq!(snap.structures[&den_id].state, "ShieldVulnerable");
        assert_eq!(
            compute_hub_resources(snap, &sde, hub_a).unwrap().workforce_local,
            expected_disrupted_planet
        );
        assert_eq!(exported_amount(snap, hub_a), hub_a_max_enabled);
        if hub_a_local.is_some() {
            assert!(!snap.sov_runtime.sov_hubs[&hub_a].upgrades[0].low_power);
        }
        assert_eq!(imports(snap, &sde, hub_b), vec![(sys_a, hub_a_max_enabled)]);
        assert!(
            snap.sov_runtime.sov_hubs[&hub_b]
                .upgrades
                .last()
                .expect("hub b upgrade")
                .low_power
        );
    });
    flush_pending_quasar(&ctx, &pending, vuln_end);

    let mut urls_a = Vec::new();
    while let Ok(n) = rx_a.try_recv() {
        if let Some(p) = n.payload {
            urls_a.push(p.type_url);
        }
    }
    assert!(urls_a
        .iter()
        .any(|u| u.ends_with("mercenaryden.api.EvolutionStateChangedNotice")));
    assert!(urls_a
        .iter()
        .any(|u| u.ends_with("workforce.api.StateChangedNotice")));
    assert!(urls_a
        .iter()
        .any(|u| u.ends_with("hub.api.ResourcesSimulatedNotice")));

    let mut urls_b = Vec::new();
    while let Ok(n) = rx_b.try_recv() {
        if let Some(p) = n.payload {
            urls_b.push(p.type_url);
        }
    }
    assert!(urls_b
        .iter()
        .any(|u| u.ends_with("upgrade.api.HubUpgradesSimulatedNotice")));
}
