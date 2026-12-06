//! Unit tests for `character_clone_jump_rules` (Omega/Alpha checks, structure clone bay ACLs & fees, cross-station & same-station clone jumps, wormhole/Pochven restrictions, and Titan/Rorqual Clone Vat Bay activation).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use crate::services::station_structure::structure_upwell_ops::{save_ext_state, StructureAccessProfile};
use eve_db::types::{TrainedSkillRecord, UpwellStructureRecord};
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents, JumpCloneRecord, WorldStateSnapshot};
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::{InvType, SdeRegistry};
use glam::DVec3;
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

fn put_item(
    snap: &mut WorldStateSnapshot,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
    quantity: i32,
    singleton: bool,
) -> i64 {
    snap.next_entity_id += 1;
    let item_id = snap.next_entity_id;
    snap.items.insert(
        item_id,
        InventoryItemRecord {
            item_id,
            type_id,
            owner_id,
            location_id,
            flag,
            quantity,
            singleton,
            version: 1,
            ..Default::default()
        },
    );
    item_id
}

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
    attrs: &[(u16, f64)],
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
    rec.volume = 10.0;
    rec.capacity = 500.0;
    rec.mass = 1_000_000.0;
    rec.default_attributes.clear();
    for &(k, v) in attrs {
        rec.default_attributes.insert(k, v);
    }
    reg.types.insert(new_tid, rec);
}

fn make_session(
    user_id: u64,
    char_id: i64,
    corp_id: i64,
    sys_id: u32,
    station_id: Option<i64>,
    structure_id: Option<i64>,
    ship_id: Option<i64>,
) -> SessionState {
    let mut s = SessionState::new(760);
    s.user_id = Some(user_id);
    s.character_id = Some(char_id);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s.station_id = station_id;
    s.structure_id = structure_id;
    s.ship_id = ship_id;
    s
}

#[test]
fn alpha_capacity_and_structure_clone_bay_fees_and_acls() {
    let mut ctx = test_ctx();
    let struct_id = 1_040_888_001;

    ctx.db.with_mut_snapshot(|snap| {
        let alpha_id = {
            let alpha = snap.characters.values_mut().next().expect("char 1");
            alpha.clone_grade = 1;
            alpha.character_id
        };

        assert_eq!(
            check_alpha_clone_install_capacity(snap, alpha_id).unwrap_err().code,
            "OmegaCapacityRequired"
        );
        snap.characters.get_mut(&alpha_id).unwrap().clone_grade = 2;
        assert!(check_alpha_clone_install_capacity(snap, alpha_id).is_ok());

        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                owner_corp_id: 98_999_002,
                solar_system_id: 30000142,
                name: "FeeStructure".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                position: [0.0, 0.0, 0.0],
                ..Default::default()
            },
        );
        assert_eq!(compute_structure_clone_fee(snap, struct_id, 6.0).0, 100);
        assert_eq!(compute_structure_clone_fee(snap, struct_id, 0.0).0, 500);
        assert_eq!(compute_structure_clone_fee(snap, struct_id, -2.0).0, 1000);

        let mut ext = structure_upwell_ops::load_ext_state(snap);
        let mut blocked = HashSet::new();
        blocked.insert(alpha_id);
        let mut prof = StructureAccessProfile {
            profile_id: 7001,
            name: "StrictProfile".into(),
            owner_corp_id: 98_999_002,
            blocked_characters: blocked,
            ..Default::default()
        };
        let allowed_id = 97_999_099_i64;
        let mut allowed_ch = snap.characters[&alpha_id].clone();
        allowed_ch.character_id = allowed_id;
        allowed_ch.user_id = allowed_id as u64;
        allowed_ch.corporation_id = 98_999_002;
        snap.characters.insert(allowed_id, allowed_ch);

        // SERVICE_FITTING (`2`) disabled must NOT disable Clone Bay.
        prof.general_settings.insert(2, false);
        ext.access_profiles.insert(struct_id, prof);
        save_ext_state(snap, &ext);

        let err = check_structure_clone_bay_access(snap, struct_id, alpha_id).unwrap_err();
        assert_eq!(err.code, "StructureAccessDenied");
        assert!(
            check_structure_clone_bay_access(snap, struct_id, allowed_id).is_ok(),
            "general_settings[&2] = false must NOT deny Clone Bay"
        );

        let mut ext = structure_upwell_ops::load_ext_state(snap);
        ext.access_profiles
            .get_mut(&struct_id)
            .unwrap()
            .general_settings
            .insert(
                crate::services::structure_profile_services::SETTING_CLONINGBAY_TAX,
                false,
            );
        save_ext_state(snap, &ext);
        let disabled_err = check_structure_clone_bay_access(snap, struct_id, allowed_id).unwrap_err();
        assert_eq!(disabled_err.code, "StructureAccessDenied");
    });
    let _ = &mut ctx;
}

#[test]
fn clone_jump_station_to_station_and_same_station_swap() {
    let ctx = test_ctx();
    let clone_stations: Vec<(u32, i64)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
        .flat_map(|s| {
            s.stations
                .iter()
                .filter(|st| st.has_clone_bay && st.station_id != 60_015_187)
                .map(move |st| (s.solar_system_id, st.station_id))
        })
        .take(2)
        .collect();
    assert_eq!(clone_stations.len(), 2);
    let (sys1, st1) = clone_stations[0];
    let (sys2, st2) = clone_stations[1];

    let (uid, cid, corp_id, cap1_id) = ctx.db.with_mut_snapshot(|snap| {
        let (uid, cid, corp) = {
            let ch = snap.characters.values_mut().next().expect("demo char");
            ch.solar_system_id = sys1;
            ch.station_id = Some(st1);
            ch.structure_id = None;
            ch.balance = IskCents::from_isk(10_000_000);
            ch.last_clone_jump_unix = 0;
            (ch.user_id, ch.character_id, ch.corporation_id)
        };

        let cap = put_item(
            snap,
            670,
            cid,
            st1,
            InventoryFlag::Hangar,
            1,
            true,
        );
        snap.characters.get_mut(&cid).unwrap().active_ship_id = cap;
        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord {
                type_id: 24242,
                level: 2,
                skill_points: 16_000.0,
            },
        );
        snap.active_implants.insert(cid, vec![9899]);
        snap.jump_clones.insert(
            cid,
            vec![JumpCloneRecord {
                jump_clone_id: 9101,
                character_id: cid,
                location_id: st2,
                implants: vec![9941],
            }],
        );
        (uid, cid, corp, cap)
    });

    let mut sess = make_session(uid, cid, corp_id, sys1, Some(st1), None, Some(cap1_id));

    // Cross-station jump from st1 -> st2 debits 900,000 ISK and swaps implants
    let res1 = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9101)])
        .expect("handled")
        .expect("cross-station jump ok");
    let PyRep::KeyVal(kv1) = res1 else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv1.get("locationID").and_then(PyRep::as_i64), Some(st2));
    assert_eq!(sess.station_id, Some(st2));
    assert_eq!(sess.solar_system_id, Some(sys2));
    assert!(kv1.get("cooldownSeconds").and_then(PyRep::as_i64).unwrap_or(0) > 0);

    // Jumping back to st1 while cooldown is active fails
    crate::services::space_destiny::clear_session_change_timer(&ctx, cid);
    let cd_err = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9101)])
        .expect("handled")
        .expect_err("cooldown active");
    assert_eq!(cd_err.code, "CloneJumpCooldownActive");

    // Same-station clone swap (installing/placing a clone at st2 and swapping in st2) succeeds with 0s cooldown even while on cooldown
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(clones) = snap.jump_clones.get_mut(&cid) {
            clones.push(JumpCloneRecord {
                jump_clone_id: 9103,
                character_id: cid,
                location_id: st2,
                implants: vec![9950],
            });
        }
    });
    let swap_res = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9103)])
        .expect("handled")
        .expect("same-station swap ok");
    let PyRep::KeyVal(kv_swap) = swap_res else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv_swap.get("cooldownSeconds").and_then(PyRep::as_i64), Some(0));
}

#[test]
fn clone_jump_rejects_wormhole_pochven_and_non_capsule() {
    let ctx = test_ctx();
    let hs_station = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
        .flat_map(|s| s.stations.iter().map(move |st| (s.solar_system_id, st)))
        .find(|(_, st)| st.has_clone_bay && st.station_id != 60_015_187)
        .map(|(sys_id, st)| (sys_id, st.station_id))
        .expect("hs station with clone bay");

    let pochven_station = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.region_id == POCHVEN_REGION_ID)
        .flat_map(|s| s.stations.iter())
        .find(|st| st.has_clone_bay)
        .map(|st| st.station_id);

    let wh_struct_id = 1_040_999_001_000;
    let (uid, cid, corp_id, frigate_id, cap_id) = ctx.db.with_mut_snapshot(|snap| {
        let (uid, cid, corp) = {
            let ch = snap.characters.values_mut().next().expect("demo char");
            ch.solar_system_id = hs_station.0;
            ch.station_id = Some(hs_station.1);
            ch.balance = IskCents::from_isk(10_000_000);
            ch.last_clone_jump_unix = 0;
            (ch.user_id, ch.character_id, ch.corporation_id)
        };

        let frig = put_item(
            snap,
            588,
            cid,
            hs_station.1,
            InventoryFlag::Hangar,
            1,
            true,
        );
        let cap = put_item(
            snap,
            670,
            cid,
            hs_station.1,
            InventoryFlag::Hangar,
            1,
            true,
        );
        snap.characters.get_mut(&cid).unwrap().active_ship_id = frig;
        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord {
                type_id: 24242,
                level: 2,
                skill_points: 16_000.0,
            },
        );

        snap.structures.insert(
            wh_struct_id,
            UpwellStructureRecord {
                structure_id: wh_struct_id,
                type_id: 35832,
                owner_corp_id: corp,
                solar_system_id: 31_000_001, // non-Thera J-space
                name: "JSpaceStructure".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                position: [0.0, 0.0, 0.0],
                ..Default::default()
            },
        );
        snap.items.insert(
            99_101,
            InventoryItemRecord {
                item_id: 99_101,
                type_id: 35894,
                owner_id: corp,
                location_id: wh_struct_id,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(99_101, true);
        let mut clones = vec![JumpCloneRecord {
            jump_clone_id: 9201,
            character_id: cid,
            location_id: wh_struct_id,
            implants: vec![],
        }];
        if let Some(pst) = pochven_station {
            clones.push(JumpCloneRecord {
                jump_clone_id: 9202,
                character_id: cid,
                location_id: pst,
                implants: vec![],
            });
        }
        snap.jump_clones.insert(cid, clones);
        (uid, cid, corp, frig, cap)
    });

    let mut sess = make_session(uid, cid, corp_id, hs_station.0, Some(hs_station.1), None, Some(frigate_id));
    let non_cap = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9201)])
        .expect("handled")
        .expect_err("must be in capsule");
    assert_eq!(non_cap.code, "MustBeInCapsule");

    // Switch into capsule -> J-space destination refused
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.active_ship_id = cap_id;
        }
    });
    sess.ship_id = Some(cap_id);
    let wh_err = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9201)])
        .expect("handled")
        .expect_err("wormhole clone jump refused");
    assert_eq!(wh_err.code, "CannotCloneJumpInWormholeSpace");

    if pochven_station.is_some() {
        let poch_err = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9202)])
            .expect("handled")
            .expect_err("pochven destination refused");
        assert_eq!(poch_err.code, "CannotCloneJumpToPochven");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clone_vat_bay_activation_and_in_space_ship_clone_jump() {
    let mut ctx = test_ctx();
    let titan_tid = 99_910;
    let vat_mod_tid = 99_911;
    let ozone_tid = 16_273;
    clone_type_with(&mut ctx.sde, 11_567, titan_tid, 30, 6, &[]);
    clone_type_with(
        &mut ctx.sde,
        24_576,
        vat_mod_tid,
        815,
        7,
        &[(73, 300_000.0), (713, f64::from(ozone_tid)), (714, 250.0)],
    );
    clone_type_with(&mut ctx.sde, 34, ozone_tid, 423, 4, &[]);

    let sys_id = 30000142;
    let host_station = 60_003_760;
    let (host_cid, jumper_uid, jumper_cid, corp_id, titan_id, vat_id, cap_id) =
        ctx.db.with_mut_snapshot(|snap| {
            let mut it = snap.characters.values_mut();
            let c1 = it.next().expect("host char");
            c1.solar_system_id = sys_id;
            c1.station_id = None;
            c1.structure_id = None;
            let host_cid = c1.character_id;
            let corp = c1.corporation_id;

            let c2 = it.next().expect("jumper char");
            c2.solar_system_id = sys_id;
            c2.station_id = Some(host_station);
            c2.structure_id = None;
            c2.corporation_id = corp;
            c2.balance = IskCents::from_isk(10_000_000);
            c2.last_clone_jump_unix = 0;
            let j_cid = c2.character_id;
            let j_uid = c2.user_id;

            let titan = put_item(
                snap,
                titan_tid,
                host_cid,
                sys_id as i64,
                InventoryFlag::None,
                1,
                true,
            );
            let vat = put_item(
                snap,
                vat_mod_tid,
                host_cid,
                titan,
                InventoryFlag::HiSlot0,
                1,
                true,
            );
            put_item(
                snap,
                ozone_tid,
                host_cid,
                titan,
                InventoryFlag::SpecializedFuelBay,
                300,
                false,
            );
            let cap = put_item(
                snap,
                670,
                j_cid,
                host_station,
                InventoryFlag::Hangar,
                1,
                true,
            );

            if let Some(h) = snap.characters.get_mut(&host_cid) {
                h.active_ship_id = titan;
            }
            if let Some(j) = snap.characters.get_mut(&j_cid) {
                j.active_ship_id = cap;
            }
            for id in [host_cid, j_cid] {
                snap.skills.entry(id).or_default().insert(
                    24242,
                    TrainedSkillRecord {
                        type_id: 24242,
                        level: 2,
                        skill_points: 16_000.0,
                    },
                );
            }
            snap.jump_clones.insert(
                host_cid,
                vec![JumpCloneRecord {
                    jump_clone_id: 9301,
                    character_id: host_cid,
                    location_id: titan,
                    implants: vec![],
                }],
            );
            (host_cid, j_uid, j_cid, corp, titan, vat, cap)
        });

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball_with_meta(
            Ball {
                id: titan_id,
                type_id: titan_tid,
                position: DVec3::new(50_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 75.0,
                inertia: 40.0,
                mass: 2_400_000_000.0,
                radius: 6_500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
            SlimItemMeta {
                owner_id: host_cid,
                char_id: Some(host_cid),
                corp_id,
                group_id: 30,
                category_id: 6,
                ..Default::default()
            },
        )
        .await;

    let res = activate_clone_vat_bay(&ctx, &sys_h, host_cid, titan_id, vat_id)
        .await
        .expect("vat bay activated");
    let PyRep::KeyVal(kv) = res else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv.get("cloneVatBayActive").and_then(PyRep::as_bool), Some(true));
    assert_eq!(kv.get("fuelConsumed").and_then(PyRep::as_i64), Some(250));

    let active_now = ctx.db.with_snapshot(|s| is_ship_clone_vat_bay_active(&ctx, s, titan_id, ctx.now_unix()));
    assert!(active_now);

    // Host owner jumps into their Titan's Clone Vat Bay
    let mut host_sess = make_session(jumper_uid, host_cid, corp_id, sys_id, Some(host_station), None, Some(cap_id));
    ctx.db.with_mut_snapshot(|s| {
        let host_cap = put_item(
            s,
            670,
            host_cid,
            host_station,
            InventoryFlag::Hangar,
            1,
            true,
        );
        if let Some(h) = s.characters.get_mut(&host_cid) {
            h.station_id = Some(host_station);
            h.active_ship_id = host_cap;
        }
        host_sess.ship_id = Some(host_cap);
    });

    // Wait: host pilot must be in space piloting titan while jumper_cid jumps in!
    let mut jumper_sess = make_session(jumper_uid, jumper_cid, corp_id, sys_id, Some(host_station), None, Some(cap_id));
    ctx.db.with_mut_snapshot(|s| {
        if let Some(h) = s.characters.get_mut(&host_cid) {
            h.station_id = None;
            h.active_ship_id = titan_id;
        }
        s.fleets.insert(
            8801,
            eve_db::types::FleetRecord {
                fleet_id: 8801,
                boss_id: host_cid,
                members: vec![host_cid, jumper_cid],
                ..Default::default()
            },
        );
        s.jump_clones.insert(
            jumper_cid,
            vec![JumpCloneRecord {
                jump_clone_id: 9302,
                character_id: jumper_cid,
                location_id: titan_id,
                implants: vec![],
            }],
        );
    });
    let space_jump = handle_clone_jump(&ctx, &mut jumper_sess, &[PyRep::Integer(9302)])
        .expect("handled")
        .expect("vat bay jump ok");
    assert!(matches!(space_jump, PyRep::KeyVal(_)));
    assert!(jumper_sess.station_id.is_none());
    let jumped_cap_id = jumper_sess.ship_id.expect("capsule ship id");
    assert!(
        sys_h
            .get_ball_snapshot(jumped_cap_id)
            .await
            .ok()
            .flatten()
            .is_some(),
        "in-space vat bay clone jump must spawn capsule ball in destination system"
    );
}

#[test]
fn clone_bay_rejects_empty_slots_offline_and_non_operational_structures() {
    let ctx = test_ctx();
    let cid = 97_600_001i64;
    let owner_corp = 98_600_001i64;
    let struct_dep = 1_060_000_000_001i64;
    let struct_dest = 1_060_000_000_002i64;
    let kw = std::collections::HashMap::new();

    ctx.db.with_mut_snapshot(|snap| {
        let mut ch = snap.characters.values().next().cloned().unwrap();
        ch.character_id = cid;
        ch.user_id = cid as u64;
        ch.corporation_id = owner_corp;
        ch.clone_grade = 2;
        ch.solar_system_id = 30_000_142;
        ch.station_id = None;
        ch.structure_id = Some(struct_dep);
        ch.balance = IskCents::from_isk(10_000_000);
        ch.last_clone_jump_unix = 0;
        let cap_id = put_item(snap, 670, cid, struct_dep, InventoryFlag::Hangar, 1, true);
        ch.active_ship_id = cap_id;
        snap.characters.insert(cid, ch);

        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord { type_id: 24242, level: 5, skill_points: 256_000.0 },
        );

        for (sid, sys) in [(struct_dep, 30_000_142), (struct_dest, 30_000_142)] {
            snap.structures.insert(
                sid,
                UpwellStructureRecord {
                    structure_id: sid,
                    type_id: 35832,
                    owner_corp_id: owner_corp,
                    solar_system_id: sys,
                    name: format!("Citadel {sid}"),
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    ..Default::default()
                },
            );
        }
        snap.jump_clones.insert(
            cid,
            vec![JumpCloneRecord {
                jump_clone_id: 901,
                character_id: cid,
                location_id: struct_dest,
                implants: Vec::new(),
            }],
        );
    });

    let cap_id = ctx.db.with_snapshot(|snap| snap.characters[&cid].active_ship_id);
    let mut sess = make_session(cid as u64, cid, owner_corp, 30_000_142, None, Some(struct_dep), Some(cap_id));

    // 1. Empty service slots on departure structure -> StationHasNoCloneBay + GetPriceForClone -> StationHasNoCloneBay + InstallCloneInStructure -> NoCloneBayService
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(901)])
            .unwrap().unwrap_err().code,
        "StationHasNoCloneBay"
    );
    assert_eq!(
        crate::services::character_skills::character_clones_implants::handle_clones_and_sheet(
            &ctx, &mut sess, "jumpCloneSvc", "GetPriceForClone", &[], &kw
        ).unwrap().unwrap_err().code,
        "StationHasNoCloneBay"
    );
    assert_eq!(
        crate::services::character_skills::character_clones_implants::handle_clones_and_sheet(
            &ctx, &mut sess, "jumpCloneSvc", "InstallCloneInStructure", &[], &kw
        ).unwrap().unwrap_err().code,
        "NoCloneBayService"
    );

    // 2. Fit & online 35894 on departure, keep destination empty -> StructureHasNoCloneBay
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            97_600_101,
            InventoryItemRecord {
                item_id: 97_600_101,
                type_id: 35894,
                owner_id: owner_corp,
                location_id: struct_dep,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(97_600_101, true);
    });
    assert_eq!(
        crate::services::character_skills::character_clones_implants::handle_clones_and_sheet(
            &ctx, &mut sess, "jumpCloneSvc", "GetPriceForClone", &[], &kw
        ).unwrap().unwrap().as_f64(),
        Some(900_000.0)
    );
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(901)])
            .unwrap().unwrap_err().code,
        "StructureHasNoCloneBay"
    );

    // 3. Fit & online 35894 on destination, test HullReinforce / Unanchored / NoCore / Anchoring rejection
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            97_600_102,
            InventoryItemRecord {
                item_id: 97_600_102,
                type_id: 35894,
                owner_id: owner_corp,
                location_id: struct_dest,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(97_600_102, true);
    });
    for bad_state in ["HullReinforce", "HullReinforced", "Unanchored", "NoCore", "Anchoring"] {
        ctx.db.with_mut_snapshot(|snap| {
            snap.structures.get_mut(&struct_dest).unwrap().state = bad_state.into();
        });
        assert_eq!(
            handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(901)])
                .unwrap().unwrap_err().code,
            "StructureHasNoCloneBay"
        );
    }

    // 4. Operational both sides -> CloneJump succeeds
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&struct_dest).unwrap().state = "ShieldVulnerable".into();
    });
    let ok = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(901)])
        .unwrap()
        .expect("clone jump with operational structures and online 35894 modules must succeed");
    assert_eq!(ok.dict_get("locationID"), Some(&PyRep::Integer(struct_dest)));
    assert!(
        ctx.systems.get_handle(30_000_142).is_none(),
        "structure clone jump must keep cold solar system Cold"
    );
}

#[test]
fn clone_jump_emits_wallet_and_clone_update_notifications_and_credits_upwell_owner() {
    let ctx = test_ctx();
    let hs_stations: Vec<(u32, i64)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
        .flat_map(|s| s.stations.iter().map(move |st| (s.solar_system_id, st)))
        .filter(|(_, st)| st.has_clone_bay && st.station_id != 60_015_187)
        .map(|(sys_id, st)| (sys_id, st.station_id))
        .take(2)
        .collect();
    assert!(hs_stations.len() >= 2, "expected at least two HS clone-bay stations");
    let (sys_a, station_a) = hs_stations[0];
    let (_sys_b, station_b) = hs_stations[1];

    let jumper_cid = 97_610_001_i64;
    let jumper_uid = jumper_cid as u64;
    let jumper_corp = 98_610_001_i64;
    let owner_cid = 97_610_002_i64;
    let owner_uid = owner_cid as u64;
    let owner_corp = 98_610_002_i64;
    let struct_dep = 1_061_000_000_001_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, uid, corp, sys, st_id, bal) in [
            (jumper_cid, jumper_uid, jumper_corp, sys_a, Some(station_a), IskCents::from_isk(500_000)),
            (owner_cid, owner_uid, owner_corp, sys_a, Some(station_a), IskCents::from_isk(1_000_000)),
        ] {
            let mut ch = snap.characters.values().next().cloned().expect("demo char");
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = format!("Pilot {cid}");
            ch.corporation_id = corp;
            ch.clone_grade = 2;
            ch.solar_system_id = sys;
            ch.station_id = st_id;
            ch.structure_id = None;
            ch.balance = bal;
            ch.last_clone_jump_unix = 0;
            let cap_id = put_item(snap, 670, cid, station_a, InventoryFlag::Hangar, 1, true);
            ch.active_ship_id = cap_id;
            snap.characters.insert(cid, ch);

            let uname = format!("u{uid}");
            snap.accounts.insert(
                uname.clone(),
                eve_db::AccountRecord {
                    user_id: uid,
                    username: uname,
                    password_token: String::new(),
                    role: 0,
                    banned_until_unix: None,
                    ban_reason: None,
                },
            );
            snap.skills.entry(cid).or_default().insert(
                24242,
                TrainedSkillRecord {
                    type_id: 24242,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        let mut j_corp = eve_db::CorporationRecord::new(jumper_corp, "Jumper Corp", "JMPR", jumper_cid);
        j_corp.members.insert(jumper_cid);
        snap.corporations.insert(jumper_corp, j_corp);

        let mut o_corp = eve_db::CorporationRecord::new(owner_corp, "Struct Owner Corp", "SOWR", owner_cid)
            .with_master_wallet(IskCents::from_isk(2_000_000));
        o_corp.members.insert(owner_cid);
        snap.corporations.insert(owner_corp, o_corp);

        snap.structures.insert(
            struct_dep,
            UpwellStructureRecord {
                structure_id: struct_dep,
                type_id: 35832,
                owner_corp_id: owner_corp,
                solar_system_id: sys_a,
                name: "Clone Citadel".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        snap.items.insert(
            97_610_101,
            InventoryItemRecord {
                item_id: 97_610_101,
                type_id: 35894,
                owner_id: owner_corp,
                location_id: struct_dep,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(97_610_101, true);
        let mut ext = structure_upwell_ops::load_ext_state(snap);
        ext.access_profiles.insert(
            struct_dep,
            StructureAccessProfile {
                profile_id: 97_610_201,
                name: "OpenCloneBay".into(),
                owner_corp_id: owner_corp,
                ..Default::default()
            },
        );
        save_ext_state(snap, &ext);

        snap.jump_clones.insert(
            jumper_cid,
            vec![
                JumpCloneRecord {
                    jump_clone_id: 9601,
                    character_id: jumper_cid,
                    location_id: station_b,
                    implants: Vec::new(),
                },
                JumpCloneRecord {
                    jump_clone_id: 9602,
                    character_id: jumper_cid,
                    location_id: struct_dep,
                    implants: Vec::new(),
                },
            ],
        );
    });

    ctx.db
        .acquire_online_lock(jumper_uid, 97_610_001, Some(jumper_cid), true, ctx.now_unix())
        .unwrap();
    ctx.db
        .acquire_online_lock(owner_uid, 97_610_002, Some(owner_cid), true, ctx.now_unix())
        .unwrap();
    let _ = ctx.drain_notifications_for_char(jumper_cid);
    let _ = ctx.drain_notifications_for_char(owner_cid);

    let cap_id = ctx.db.with_snapshot(|snap| snap.characters[&jumper_cid].active_ship_id);
    let mut sess = make_session(jumper_uid, jumper_cid, jumper_corp, sys_a, Some(station_a), None, Some(cap_id));

    // 1. InsufficientFunds fails cleanly with zero wallet or clone-jump notifications.
    let err = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9601)])
        .unwrap()
        .unwrap_err();
    assert_eq!(err.code, "InsufficientFunds");
    assert!(ctx.drain_notifications_for_char(jumper_cid).is_empty());

    // 2. Funded NPC -> NPC jump debits 900,000 ISK and emits OnAccountChange + OnCloneJumpUpdate.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().balance = IskCents::from_isk(5_000_000);
    });
    let _ = ctx.drain_notifications_for_char(jumper_cid);
    let npc_ok = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9601)])
        .unwrap()
        .expect("funded NPC clone jump must succeed");
    assert_eq!(npc_ok.dict_get("locationID"), Some(&PyRep::Integer(station_b)));
    let npc_notifs = ctx.drain_notifications_for_char(jumper_cid);
    assert!(npc_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert_eq!(
        npc_notifs
            .iter()
            .filter(|n| n.event == "OnAccountChange")
            .map(|n| n.args.clone())
            .collect::<Vec<_>>(),
        vec![vec![
            PyRep::String("cash".into()),
            PyRep::Integer(jumper_cid),
            PyRep::Real(4_100_000.0),
        ]]
    );

    // 3. Jump into Upwell structure -> same-structure free swap emits OnCloneJumpUpdate without OnAccountChange.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let _ = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9602)])
        .unwrap()
        .expect("jump into Upwell structure must succeed");
    let _ = ctx.drain_notifications_for_char(jumper_cid);

    let swap_jc_id = ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
        let clones = snap.jump_clones.get_mut(&jumper_cid).unwrap();
        clones.push(JumpCloneRecord {
            jump_clone_id: 9603,
            character_id: jumper_cid,
            location_id: struct_dep,
            implants: Vec::new(),
        });
        9603_i64
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let swap_ok = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(swap_jc_id)])
        .unwrap()
        .expect("same-structure clone swap must succeed");
    assert_eq!(swap_ok.dict_get("locationID"), Some(&PyRep::Integer(struct_dep)));
    let swap_notifs = ctx.drain_notifications_for_char(jumper_cid);
    assert!(swap_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert!(
        !swap_notifs.iter().any(|n| n.event == "OnAccountChange"),
        "free same-structure clone swap must not emit OnAccountChange"
    );

    // 4. Leaving Upwell structure charges leave-behind fee and emits OnAccountChange to jumper and owner corp.
    let (jumper_before, owner_before, dest_jc_id) = ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
        let target_id = snap.jump_clones[&jumper_cid]
            .iter()
            .find(|jc| jc.location_id != struct_dep)
            .expect("off-structure jump clone")
            .jump_clone_id;
        (
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
            target_id,
        )
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let _ = ctx.drain_notifications_for_char(owner_cid);
    let dep_ok = handle_clone_jump(
        &ctx,
        &mut sess,
        &[PyRep::None, PyRep::Integer(dest_jc_id), PyRep::None, PyRep::Bool(true)],
    )
    .unwrap()
    .expect("leaving Upwell structure must succeed");
    assert_ne!(dep_ok.dict_get("locationID"), Some(&PyRep::Integer(struct_dep)));

    let (jumper_after, owner_after) = ctx.db.with_snapshot(|snap| {
        (
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
        )
    });
    assert!(jumper_after < jumper_before, "jumper balance must decrease");
    assert_eq!(
        owner_after.0 - owner_before.0,
        jumper_before.0 - jumper_after.0,
        "structure owner corp div 1 must be credited the exact leave-behind fee"
    );
    let jumper_notifs = ctx.drain_notifications_for_char(jumper_cid);
    assert!(jumper_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert_eq!(
        jumper_notifs
            .iter()
            .filter(|n| n.event == "OnAccountChange")
            .map(|n| n.args.clone())
            .collect::<Vec<_>>(),
        vec![vec![
            PyRep::String("cash".into()),
            PyRep::Integer(jumper_cid),
            PyRep::Real(jumper_after.to_wire_f64()),
        ]]
    );
    let owner_notifs = ctx.drain_notifications_for_char(owner_cid);
    assert_eq!(
        owner_notifs
            .iter()
            .filter(|n| n.event == "OnAccountChange")
            .map(|n| n.args.clone())
            .collect::<Vec<_>>(),
        vec![vec![
            PyRep::String("cash".into()),
            PyRep::Integer(owner_corp),
            PyRep::Real(owner_after.to_wire_f64()),
        ]]
    );

    // 5. Leaving Upwell structure with a 0 ISK custom ACL fee must NOT append a 0.0 ISK CloneJumpFee
    // personal journal entry or emit OnAccountChange.
    let (free_struct_jc_id, off_struct_jc_id) = ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
        let mut ext = structure_upwell_ops::load_ext_state(snap);
        ext.owner_groups.insert(
            96_100,
            crate::services::station_structure::structure_upwell_ops::AccessGroupRecord {
                group_id: 96_100,
                creator_id: owner_cid,
                owner_corp_id: owner_corp,
                name: "Free Clone Access".into(),
                description: String::new(),
                members: [(jumper_corp, 1)].into_iter().collect(),
            },
        );
        ext.access_profiles
            .get_mut(&struct_dep)
            .unwrap()
            .service_acl_rules
            .insert(
                crate::services::structure_profile_services::SETTING_CLONINGBAY_TAX,
                vec![(96_100, 0)],
            );
        save_ext_state(snap, &ext);
        let clones = snap.jump_clones.get_mut(&jumper_cid).unwrap();
        let in_struct = clones
            .iter()
            .find(|jc| jc.location_id == struct_dep)
            .expect("struct jump clone")
            .jump_clone_id;
        clones.push(JumpCloneRecord {
            jump_clone_id: 9604,
            character_id: jumper_cid,
            location_id: station_b,
            implants: Vec::new(),
        });
        (in_struct, 9604_i64)
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let _ = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(free_struct_jc_id)])
        .unwrap()
        .expect("re-enter struct_dep for 0 ISK departure test");
    let _ = ctx.drain_notifications_for_char(jumper_cid);
    let _ = ctx.drain_notifications_for_char(owner_cid);

    let (journal_before, jumper_before_free, owner_before_free) = ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
        let j_cnt = snap
            .wallet_journal
            .iter()
            .filter(|j| j.character_id == jumper_cid && j.entry_type == "CloneJumpFee")
            .count();
        (
            j_cnt,
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
        )
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let free_dep_ok = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(off_struct_jc_id)])
        .unwrap()
        .expect("0 ISK ACL departure from struct_dep must succeed");
    assert_ne!(free_dep_ok.dict_get("locationID"), Some(&PyRep::Integer(struct_dep)));
    let (journal_after, jumper_after_free, owner_after_free) = ctx.db.with_snapshot(|snap| {
        (
            snap.wallet_journal
                .iter()
                .filter(|j| j.character_id == jumper_cid && j.entry_type == "CloneJumpFee")
                .count(),
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
        )
    });
    assert_eq!(journal_after, journal_before, "0 ISK custom ACL jump must not append 0.0 ISK CloneJumpFee journal row");
    assert_eq!(jumper_after_free, jumper_before_free);
    assert_eq!(owner_after_free, owner_before_free);
    let free_notifs = ctx.drain_notifications_for_char(jumper_cid);
    assert!(free_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert!(!free_notifs.iter().any(|n| n.event == "OnAccountChange"));
    assert!(!ctx.drain_notifications_for_char(owner_cid).iter().any(|n| n.event == "OnAccountChange"));
}

#[test]
fn upwell_clone_bay_setting_23_disablement_and_flat_scalar_fee_clone_jump() {
    use crate::services::structure_profile_services::{
        SETTING_CLONINGBAY_TAX, SETTING_HOUSING_CAN_DOCK,
    };

    let ctx = test_ctx();
    let hs_stations: Vec<(u32, i64)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
        .flat_map(|s| s.stations.iter().map(move |st| (s.solar_system_id, st)))
        .filter(|(_, st)| st.has_clone_bay && st.station_id != 60_015_187)
        .map(|(sys_id, st)| (sys_id, st.station_id))
        .take(2)
        .collect();
    assert!(hs_stations.len() >= 2, "expected two HS clone-bay stations");
    let (sys_a, station_a) = hs_stations[0];
    let (_sys_b, station_b) = hs_stations[1];

    let jumper_cid = 97_620_001_i64;
    let jumper_uid = jumper_cid as u64;
    let jumper_corp = 98_620_001_i64;
    let owner_cid = 97_620_002_i64;
    let owner_uid = owner_cid as u64;
    let owner_corp = 98_620_002_i64;
    let struct_dep = 1_062_000_000_001_i64;
    let profile_id = 96_200_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, uid, corp, st_loc) in [
            (jumper_cid, jumper_uid, jumper_corp, Some(struct_dep)),
            (owner_cid, owner_uid, owner_corp, None),
        ] {
            let mut ch = snap.characters.values().next().cloned().expect("demo char");
            ch.character_id = cid;
            ch.user_id = uid;
            ch.name = format!("CloneScalar {cid}");
            ch.corporation_id = corp;
            ch.clone_grade = 2;
            ch.solar_system_id = sys_a;
            ch.station_id = if st_loc.is_none() { Some(station_a) } else { None };
            ch.structure_id = st_loc;
            ch.balance = IskCents::from_isk(5_000_000);
            ch.last_clone_jump_unix = 0;
            let cap_id = put_item(
                snap,
                670,
                cid,
                st_loc.unwrap_or(station_a),
                InventoryFlag::Hangar,
                1,
                true,
            );
            ch.active_ship_id = cap_id;
            snap.characters.insert(cid, ch);

            let uname = format!("u{uid}");
            snap.accounts.insert(
                uname.clone(),
                eve_db::AccountRecord {
                    user_id: uid,
                    username: uname,
                    password_token: String::new(),
                    role: 0,
                    banned_until_unix: None,
                    ban_reason: None,
                },
            );
            snap.skills.entry(cid).or_default().insert(
                24242,
                TrainedSkillRecord {
                    type_id: 24242,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }

        let mut j_corp = eve_db::CorporationRecord::new(jumper_corp, "Jumper Scalar Corp", "JMPS", jumper_cid);
        j_corp.members.insert(jumper_cid);
        snap.corporations.insert(jumper_corp, j_corp);

        let mut o_corp = eve_db::CorporationRecord::new(owner_corp, "Owner Scalar Corp", "OWNS", owner_cid)
            .with_master_wallet(IskCents::from_isk(500_000));
        o_corp.members.insert(owner_cid);
        o_corp.member_roles.insert(owner_cid, eve_db::corp_roles::ROLE_DIRECTOR);
        snap.corporations.insert(owner_corp, o_corp);

        snap.structures.insert(
            struct_dep,
            UpwellStructureRecord {
                structure_id: struct_dep,
                type_id: 35_832,
                owner_corp_id: owner_corp,
                solar_system_id: sys_a,
                name: "Clone Scalar Citadel".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                ..Default::default()
            },
        );
        let mod_id = put_item(snap, 35_894, owner_corp, struct_dep, InventoryFlag::ServiceSlot0, 1, true);
        snap.module_online_states.insert(mod_id, true);

        let mut ext = structure_upwell_ops::load_ext_state(snap);
        let mut prof = StructureAccessProfile {
            profile_id,
            owner_corp_id: owner_corp,
            name: "CloneScalarProfile".into(),
            corp_only: false,
            ..Default::default()
        };
        prof.general_settings.insert(SETTING_HOUSING_CAN_DOCK, true);
        ext.structure_profile_id.insert(struct_dep, profile_id);
        ext.profiles_by_id.insert(profile_id, prof.clone());
        ext.access_profiles.insert(struct_dep, prof);
        save_ext_state(snap, &ext);

        snap.jump_clones.insert(
            jumper_cid,
            vec![
                JumpCloneRecord {
                    jump_clone_id: 96_211,
                    character_id: jumper_cid,
                    location_id: station_a,
                    implants: Vec::new(),
                },
                JumpCloneRecord {
                    jump_clone_id: 96_212,
                    character_id: jumper_cid,
                    location_id: station_b,
                    implants: Vec::new(),
                },
            ],
        );
    });

    ctx.db
        .acquire_online_lock(jumper_uid, 97_620_001, Some(jumper_cid), true, ctx.now_unix())
        .unwrap();
    ctx.db
        .acquire_online_lock(owner_uid, 97_620_002, Some(owner_cid), true, ctx.now_unix())
        .unwrap();
    let _ = ctx.drain_notifications_for_char(jumper_cid);
    let _ = ctx.drain_notifications_for_char(owner_cid);

    let mut owner_sess = make_session(owner_uid, owner_cid, owner_corp, sys_a, Some(station_a), None, None);
    owner_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;

    let cap_id = ctx.db.with_snapshot(|snap| snap.characters[&jumper_cid].active_ship_id);
    let mut jumper_sess = make_session(
        jumper_uid,
        jumper_cid,
        jumper_corp,
        sys_a,
        None,
        Some(struct_dep),
        Some(cap_id),
    );

    // 1. SaveProfileSettings([(2, false)]) disables fitting setting, NOT Clone Bay (setting 23).
    crate::services::station_structure::structure_profiles_rpc::handle_save_profile_settings(
        &ctx,
        &owner_sess,
        &[
            PyRep::Integer(profile_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(2),
                PyRep::Bool(false),
            ])]),
        ],
    )
    .expect("save setting 2 = false");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(
            check_structure_clone_bay_access_at(snap, struct_dep, jumper_cid, None).expect("clone bay still enabled"),
            None
        );
    });

    // 2. SaveProfileSettings([(23, false)]) disables Clone Bay on both ACL check and CloneJump.
    crate::services::station_structure::structure_profiles_rpc::handle_save_profile_settings(
        &ctx,
        &owner_sess,
        &[
            PyRep::Integer(profile_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(SETTING_CLONINGBAY_TAX),
                PyRep::Bool(false),
            ])]),
        ],
    )
    .expect("save setting 23 = false");
    ctx.db.with_snapshot(|snap| {
        let err = check_structure_clone_bay_access_at(snap, struct_dep, jumper_cid, None).unwrap_err();
        assert_eq!(err.code, "StructureAccessDenied");
    });
    let jump_denied = handle_clone_jump(&ctx, &mut jumper_sess, &[PyRep::Integer(96_211)])
        .expect("handled")
        .unwrap_err();
    assert_eq!(jump_denied.code, "StructureAccessDenied");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.characters[&jumper_cid].balance, IskCents::from_isk(5_000_000));
    });

    // 3. SaveProfileSettings([(23, true), (23, 250_000.0)]) charges flat 250_000 ISK scalar fee without ACL rules.
    crate::services::station_structure::structure_profiles_rpc::handle_save_profile_settings(
        &ctx,
        &owner_sess,
        &[
            PyRep::Integer(profile_id),
            PyRep::List(vec![
                PyRep::Tuple(vec![
                    PyRep::Integer(SETTING_CLONINGBAY_TAX),
                    PyRep::Bool(true),
                ]),
                PyRep::Tuple(vec![
                    PyRep::Integer(SETTING_CLONINGBAY_TAX),
                    PyRep::Real(250_000.0),
                ]),
            ]),
        ],
    )
    .expect("save setting 23 = 250_000 ISK");
    let (bal_before_250k, corp_before_250k, journal_before_250k) = ctx.db.with_snapshot(|snap| {
        assert_eq!(
            compute_structure_clone_fee_at(snap, struct_dep, 0.0, None),
            IskCents::from_isk(250_000)
        );
        (
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
            snap.wallet_journal
                .iter()
                .filter(|j| j.character_id == jumper_cid && j.entry_type == "CloneJumpFee")
                .count(),
        )
    });
    let _ = ctx.drain_notifications_for_char(jumper_cid);
    let _ = ctx.drain_notifications_for_char(owner_cid);
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let paid_res = handle_clone_jump(&ctx, &mut jumper_sess, &[PyRep::Integer(96_211)])
        .expect("handled")
        .expect("flat scalar 250k CloneJump must succeed");
    assert_eq!(paid_res.dict_get("locationID"), Some(&PyRep::Integer(station_a)));
    let (bal_after_250k, corp_after_250k, journal_after_250k) = ctx.db.with_snapshot(|snap| {
        (
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
            snap.wallet_journal
                .iter()
                .filter(|j| j.character_id == jumper_cid && j.entry_type == "CloneJumpFee")
                .count(),
        )
    });
    assert_eq!(bal_before_250k.0 - bal_after_250k.0, 25_000_000);
    assert_eq!(corp_after_250k.0 - corp_before_250k.0, 25_000_000);
    assert_eq!(journal_after_250k, journal_before_250k + 1);
    let paid_notifs = ctx.drain_notifications_for_char(jumper_cid);
    assert!(paid_notifs.iter().any(|n| n.event == "OnAccountChange"));
    assert!(paid_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert!(ctx.drain_notifications_for_char(owner_cid).iter().any(|n| n.event == "OnAccountChange"));

    // 4. Jump back to struct_dep (`96_211` is now left behind at struct_dep) and test 0.0 ISK flat scalar fee.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let _ = handle_clone_jump(&ctx, &mut jumper_sess, &[PyRep::Integer(96_211)])
        .expect("handled")
        .expect("jump back into struct_dep");

    crate::services::station_structure::structure_profiles_rpc::handle_save_profile_settings(
        &ctx,
        &owner_sess,
        &[
            PyRep::Integer(profile_id),
            PyRep::List(vec![PyRep::Tuple(vec![
                PyRep::Integer(SETTING_CLONINGBAY_TAX),
                PyRep::Real(0.0),
            ])]),
        ],
    )
    .expect("save setting 23 = 0.0 ISK");

    let (journal_before_free, jumper_before_free, owner_before_free) = ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&jumper_cid).unwrap().last_clone_jump_unix = 0;
        assert_eq!(compute_structure_clone_fee_at(snap, struct_dep, -5.0, None), IskCents(0));
        (
            snap.wallet_journal
                .iter()
                .filter(|j| j.character_id == jumper_cid && j.entry_type == "CloneJumpFee")
                .count(),
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
        )
    });
    let _ = ctx.drain_notifications_for_char(jumper_cid);
    let _ = ctx.drain_notifications_for_char(owner_cid);
    crate::services::space_destiny::clear_session_change_timer(&ctx, jumper_cid);
    let free_res = handle_clone_jump(&ctx, &mut jumper_sess, &[PyRep::Integer(96_212)])
        .expect("handled")
        .expect("0.0 ISK scalar fee jump must succeed");
    assert_eq!(free_res.dict_get("locationID"), Some(&PyRep::Integer(station_b)));
    let (journal_after_free, jumper_after_free, owner_after_free) = ctx.db.with_snapshot(|snap| {
        (
            snap.wallet_journal
                .iter()
                .filter(|j| j.character_id == jumper_cid && j.entry_type == "CloneJumpFee")
                .count(),
            snap.characters[&jumper_cid].balance,
            snap.corporations[&owner_corp].division_balance(1),
        )
    });
    assert_eq!(journal_after_free, journal_before_free);
    assert_eq!(jumper_after_free, jumper_before_free);
    assert_eq!(owner_after_free, owner_before_free);
    let free_scalar_notifs = ctx.drain_notifications_for_char(jumper_cid);
    assert!(free_scalar_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert!(!free_scalar_notifs.iter().any(|n| n.event == "OnAccountChange"));
    assert!(!ctx.drain_notifications_for_char(owner_cid).iter().any(|n| n.event == "OnAccountChange"));
}

#[tokio::test]
async fn clone_vat_bay_respects_active_vs_gate_cloak_and_defers_gate_break() {
    let mut ctx = test_ctx();
    let titan_tid = 99_912;
    let vat_mod_tid = 99_913;
    let ozone_tid = 16_273;
    clone_type_with(&mut ctx.sde, 11_567, titan_tid, 30, 6, &[]);
    clone_type_with(
        &mut ctx.sde,
        24_576,
        vat_mod_tid,
        815,
        7,
        &[(73, 300_000.0), (713, f64::from(ozone_tid)), (714, 250.0)],
    );
    clone_type_with(&mut ctx.sde, 34, ozone_tid, 423, 4, &[]);

    let sys_id = 30_000_142;
    let (host_uid, host_cid, corp_id, titan_id, vat_id) = ctx.db.with_mut_snapshot(|snap| {
        let c1 = snap.characters.values_mut().next().expect("host char");
        c1.solar_system_id = sys_id;
        c1.station_id = None;
        c1.structure_id = None;
        let host_cid = c1.character_id;
        let host_uid = c1.user_id;
        let corp = c1.corporation_id;

        let titan = put_item(snap, titan_tid, host_cid, i64::from(sys_id), InventoryFlag::None, 1, true);
        let vat = put_item(snap, vat_mod_tid, host_cid, titan, InventoryFlag::HiSlot0, 1, true);
        snap.module_online_states.insert(vat, true);
        if let Some(h) = snap.characters.get_mut(&host_cid) {
            h.active_ship_id = titan;
        }
        (host_uid, host_cid, corp, titan, vat)
    });
    ctx.invalidate_ship_fitting(titan_id);
    let _ = ctx
        .db
        .acquire_online_lock(host_uid, 999_403, Some(host_cid), true, ctx.now_unix());

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_h
        .spawn_ball_with_meta(
            Ball {
                id: titan_id,
                type_id: titan_tid,
                position: DVec3::new(50_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 75.0,
                inertia: 40.0,
                mass: 2_400_000_000.0,
                radius: 6_500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState {
                is_cloaked: true,
                gate_cloak_remaining_ticks: 0,
                capacitor: 1_000.0,
                max_capacitor: 1_000.0,
                ..Default::default()
            },
            SlimItemMeta {
                owner_id: host_cid,
                char_id: Some(host_cid),
                corp_id,
                group_id: 30,
                category_id: 6,
                ..Default::default()
            },
        )
        .await;

    // Non-gate active cloak still rejects direct activate_clone_vat_bay with ShipCloaked.
    let active_err = activate_clone_vat_bay(&ctx, &sys_h, host_cid, titan_id, vat_id)
        .await
        .expect_err("active non-gate cloak must reject Clone Vat Bay");
    assert_eq!(active_err.code, "ShipCloaked");

    // Gate cloak bypasses active-cloak rejection; failing on missing fuel preserves gate cloak and undock invuln.
    sys_h
        .set_combat_state(
            titan_id,
            CombatState {
                is_cloaked: true,
                gate_cloak_remaining_ticks: 30,
                undock_invulnerable_remaining_ticks: 15,
                capacitor: 1_000.0,
                max_capacitor: 1_000.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _ = ctx.drain_notifications_for_char(host_cid);

    let direct_gate_err = activate_clone_vat_bay(&ctx, &sys_h, host_cid, titan_id, vat_id)
        .await
        .expect_err("gate-cloaked Clone Vat Bay without fuel must pass cloak check and fail on fuel");
    assert_eq!(direct_gate_err.code, "NotEnoughFuel");

    let mut host_sess = make_session(host_uid, host_cid, corp_id, sys_id, None, None, Some(titan_id));
    let kw = std::collections::HashMap::new();
    let wrapped_fuel_err = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut host_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(vat_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("handle_module_cycles Clone Vat Bay failure must propagate NotEnoughFuel");
    assert_eq!(wrapped_fuel_err.code, "NotEnoughFuel");
    let cs_after_err = sys_h.get_combat_state(titan_id).await.unwrap().unwrap();
    assert!(cs_after_err.is_cloaked);
    assert_eq!(cs_after_err.gate_cloak_remaining_ticks, 30);
    assert_eq!(cs_after_err.undock_invulnerable_remaining_ticks, 15);
    let err_notifs = ctx.drain_notifications_for_char(host_cid);
    assert!(!err_notifs.iter().any(|n| n.event == "OnJumpCloakCancelled" || n.event == "OnInvulnCancelled"));

    // Provide fuel: gate-cloaked handle_module_cycles activates Clone Vat Bay and breaks gate cloak and undock invuln with single OnInvulnCancelled.
    ctx.db.with_mut_snapshot(|snap| {
        put_item(
            snap,
            ozone_tid,
            host_cid,
            titan_id,
            InventoryFlag::SpecializedFuelBay,
            300,
            false,
        );
    });
    let ok = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut host_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(vat_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect("gate-cloaked Clone Vat Bay with fuel must succeed via handle_module_cycles");
    let PyRep::KeyVal(kv) = ok else {
        panic!("expected KeyVal");
    };
    assert_eq!(kv.get("cloneVatBayActive").and_then(PyRep::as_bool), Some(true));
    assert_eq!(kv.get("fuelConsumed").and_then(PyRep::as_i64), Some(250));
    let cs_after_ok = sys_h.get_combat_state(titan_id).await.unwrap().unwrap();
    assert!(!cs_after_ok.is_cloaked);
    assert_eq!(cs_after_ok.gate_cloak_remaining_ticks, 0);
    assert_eq!(cs_after_ok.undock_invulnerable_remaining_ticks, 0);
    let ok_notifs = ctx.drain_notifications_for_char(host_cid);
    assert!(ok_notifs.iter().any(|n| n.event == "OnJumpCloakCancelled"));
    assert_eq!(ok_notifs.iter().filter(|n| n.event == "OnInvulnCancelled").count(), 1);

    // Non-gate undock invuln: fuel failure preserves it; commit clears it and emits single OnInvulnCancelled (no OnJumpCloakCancelled).
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_clone_vat_bay_state(snap);
        st.active_by_ship.remove(&titan_id);
        save_clone_vat_bay_state(snap, &st);
        snap.module_active_states.remove(&vat_id);
        snap.items.retain(|_, i| !(i.location_id == titan_id && i.type_id == ozone_tid));
    });
    let _ = sys_h.remove_module_cycle(titan_id, vat_id).await;
    sys_h
        .set_combat_state(
            titan_id,
            CombatState {
                is_cloaked: false,
                gate_cloak_remaining_ticks: 0,
                undock_invulnerable_remaining_ticks: 15,
                capacitor: 1_000.0,
                max_capacitor: 1_000.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _ = ctx.drain_notifications_for_char(host_cid);

    let nongate_err = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut host_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(vat_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect_err("non-gate undock-invuln Clone Vat Bay without fuel must reject");
    assert_eq!(nongate_err.code, "NotEnoughFuel");
    let cs_nongate_err = sys_h.get_combat_state(titan_id).await.unwrap().unwrap();
    assert_eq!(cs_nongate_err.undock_invulnerable_remaining_ticks, 15);
    assert!(!ctx.drain_notifications_for_char(host_cid).iter().any(|n| n.event == "OnJumpCloakCancelled" || n.event == "OnInvulnCancelled"));

    ctx.db.with_mut_snapshot(|snap| {
        put_item(
            snap,
            ozone_tid,
            host_cid,
            titan_id,
            InventoryFlag::SpecializedFuelBay,
            300,
            false,
        );
    });
    let nongate_ok = crate::services::inventory_fitting::fitting_module_cycles::handle_module_cycles(
        &ctx,
        &mut host_sess,
        None,
        "dogmaIM",
        "Activate",
        &[PyRep::Integer(vat_id)],
        &kw,
    )
    .await
    .unwrap()
    .expect("non-gate undock-invuln Clone Vat Bay with fuel must succeed");
    let PyRep::KeyVal(nongate_kv) = nongate_ok else {
        panic!("expected KeyVal");
    };
    assert_eq!(nongate_kv.get("cloneVatBayActive").and_then(PyRep::as_bool), Some(true));
    let cs_nongate_ok = sys_h.get_combat_state(titan_id).await.unwrap().unwrap();
    assert_eq!(cs_nongate_ok.undock_invulnerable_remaining_ticks, 0);
    let nongate_notifs = ctx.drain_notifications_for_char(host_cid);
    assert!(!nongate_notifs.iter().any(|n| n.event == "OnJumpCloakCancelled"));
    assert_eq!(nongate_notifs.iter().filter(|n| n.event == "OnInvulnCancelled").count(), 1);

    // Concurrent warp rejection after DB fuel reservation refunds exact Liquid Ozone and restores CloneVatBayState/module_active_states intact.
    ctx.db.with_mut_snapshot(|snap| {
        let mut st = load_clone_vat_bay_state(snap);
        st.active_by_ship.remove(&titan_id);
        save_clone_vat_bay_state(snap, &st);
        snap.module_active_states.remove(&vat_id);
        snap.items.retain(|_, i| !(i.location_id == titan_id && i.type_id == ozone_tid));
        put_item(
            snap,
            ozone_tid,
            host_cid,
            titan_id,
            InventoryFlag::SpecializedFuelBay,
            300,
            false,
        );
    });
    let _ = sys_h.remove_module_cycle(titan_id, vat_id).await;
    sys_h
        .set_movement_mode(
            titan_id,
            eve_destiny::MovementMode::Warp {
                origin: DVec3::ZERO,
                destination: DVec3::new(1_000_000.0, 0.0, 0.0),
                warp_speed_au_s: 3.0,
                total_distance: 1_000_000.0,
                phase: eve_destiny::WarpPhase::Cruising,
                elapsed_warp_time: 5.0,
            },
        )
        .await
        .unwrap();
    sys_h
        .set_combat_state(
            titan_id,
            CombatState {
                is_cloaked: false,
                gate_cloak_remaining_ticks: 0,
                undock_invulnerable_remaining_ticks: 15,
                capacitor: 1_000.0,
                max_capacitor: 1_000.0,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _ = ctx.drain_notifications_for_char(host_cid);
    let warp_err = activate_clone_vat_bay(&ctx, &sys_h, host_cid, titan_id, vat_id)
        .await
        .expect_err("warping Titan must reject Clone Vat Bay and refund Liquid Ozone");
    assert_eq!(warp_err.code, "CantActivateInWarp");
    let fuel_left: i32 = ctx.db.with_snapshot(|s| {
        s.items
            .values()
            .filter(|i| i.location_id == titan_id && i.type_id == ozone_tid)
            .map(|i| i.quantity)
            .sum()
    });
    assert_eq!(fuel_left, 300, "actor rejection must refund full reserved Liquid Ozone");
    assert!(ctx.db.with_snapshot(|s| !s.module_active_states.contains(&vat_id) && load_clone_vat_bay_state(s).active_by_ship.get(&titan_id).is_none()));
    assert_eq!(sys_h.get_combat_state(titan_id).await.unwrap().unwrap().undock_invulnerable_remaining_ticks, 15);
    assert!(!ctx.drain_notifications_for_char(host_cid).iter().any(|n| n.event == "OnInvulnCancelled"));
}

#[tokio::test]
async fn clone_vat_bay_exact_stack_preserves_id_ship_not_in_space_and_claim_guard_r6() {
    let mut ctx = test_ctx();
    let (titan_tid, vat_tid, ozone_tid, sys_id) = (99_601_u32, 99_602_u32, 16_273_u32, 30_000_142_u32);
    clone_type_with(&mut ctx.sde, 670, titan_tid, 30, 6, &[]);
    clone_type_with(
        &mut ctx.sde,
        670,
        vat_tid,
        815,
        7,
        &[(73, 300_000.0), (713, ozone_tid as f64), (714, 250.0)],
    );

    let (host_uid, host_cid, titan_id, vat_id, fuel_id, v0) = ctx.db.with_mut_snapshot(|snap| {
        let (uid, cid) = {
            let ch = snap.characters.get_mut(&90_000_001).expect("demo char");
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            (ch.user_id, ch.character_id)
        };
        let titan = put_item(snap, titan_tid, cid, sys_id as i64, InventoryFlag::None, 1, true);
        let vat = put_item(snap, vat_tid, cid, titan, InventoryFlag::HiSlot0, 1, true);
        let fuel = put_item(
            snap,
            ozone_tid,
            cid,
            titan,
            InventoryFlag::SpecializedFuelBay,
            250,
            false,
        );
        snap.characters.get_mut(&cid).unwrap().active_ship_id = titan;
        snap.module_online_states.insert(vat, true);
        let fuel_ver = snap.items[&fuel].version;
        (uid, cid, titan, vat, fuel, fuel_ver)
    });
    ctx.db
        .acquire_online_lock(host_uid, 999_601, Some(host_cid), true, ctx.now_unix())
        .unwrap();

    // 1. P2-4 + F1486-2B-R5-01: absent ball fails with ShipNotInSpace, restores exact fuel_id (monotonic version > v0) with 0 OnItemChange.
    let sys_h = ctx.systems.get_or_spawn(sys_id);
    sys_h
        .spawn_ball_with_meta(
            Ball {
                id: titan_id,
                type_id: titan_tid,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 60.0,
                inertia: 1.0,
                mass: 2_400_000_000.0,
                radius: 6_500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
            SlimItemMeta {
                owner_id: host_cid,
                char_id: Some(host_cid),
                group_id: 30,
                category_id: 6,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _ = sys_h.remove_ball(titan_id).await;
    let _ = ctx.drain_notifications_for_char(host_cid);

    let err = activate_clone_vat_bay(&ctx, &sys_h, host_cid, titan_id, vat_id)
        .await
        .expect_err("missing Titan ball must fail with ShipNotInSpace and restore exact fuel stack");
    assert_eq!(err.code, "ShipNotInSpace");
    assert!(
        !ctx.drain_notifications_for_char(host_cid)
            .iter()
            .any(|n| n.event == "OnItemChange"),
        "exact in-place fuel_id rollback must emit 0 OnItemChange notifications"
    );
    ctx.db.with_snapshot(|s| {
        let f = &s.items[&fuel_id];
        assert_eq!(f.quantity, 250);
        assert!(f.version > v0);
        assert!(load_clone_vat_bay_state(s).active_by_ship.get(&titan_id).is_none());
        assert!(!s.module_active_states.contains(&vat_id));
    });

    // 2. P2-1 + diverged rollback + destroyed Titan orphan prevention.
    let (other_vat_id, my_until, other_until) = (vat_id + 99, ctx.now_unix() + 300, ctx.now_unix() + 600);
    ctx.db
        .tx::<(), eve_db::TxError>("test_clone_vat_bay_diverged_rollback", |wtx| {
            wtx.snap.items.get_mut(&fuel_id).unwrap().quantity = 300;
            let res = wtx
                .snap
                .reserve_consume_stack_for_rollback(fuel_id, 250)
                .unwrap();
            wtx.snap.items.get_mut(&fuel_id).unwrap().singleton = true;
            let mut st = load_clone_vat_bay_state(wtx.snap);
            st.active_by_ship
                .insert(titan_id, (other_vat_id, other_until));
            save_clone_vat_bay_state(wtx.snap, &st);

            let diffs = wtx.snap.rollback_restore_consumed_stacks(&[res]);
            let mut st_after = load_clone_vat_bay_state(wtx.snap);
            if st_after.active_by_ship.get(&titan_id).copied() == Some((vat_id, my_until)) {
                st_after.active_by_ship.remove(&titan_id);
            }
            save_clone_vat_bay_state(wtx.snap, &st_after);
            crate::router::delta_projection::push_item_diffs_tx_effects(
                wtx.snap,
                wtx.effects,
                &ctx.sde,
                host_cid,
                &diffs,
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(
        ctx.drain_notifications_for_char(host_cid)
            .iter()
            .filter(|n| n.event == "OnItemChange")
            .count(),
        2,
        "diverged rollback must emit both reserved and minted OnItemChange notifications"
    );
    ctx.db.with_snapshot(|s| {
        assert_eq!(
            load_clone_vat_bay_state(s).active_by_ship.get(&titan_id).copied(),
            Some((other_vat_id, other_until)),
            "guarded claim cleanup must preserve newer active CloneVatBayState owner"
        );
    });

    ctx.db
        .tx::<(), eve_db::TxError>("test_clone_vat_bay_dead_ship_rollback", |wtx| {
            let extra = put_item(
                wtx.snap,
                ozone_tid,
                host_cid,
                titan_id,
                InventoryFlag::Cargo,
                250,
                false,
            );
            let res = wtx
                .snap
                .reserve_consume_stack_for_rollback(extra, 250)
                .unwrap();
            wtx.snap.items.remove(&titan_id);
            let dead_diffs = wtx.snap.rollback_restore_consumed_stacks(&[res]);
            crate::router::delta_projection::push_item_diffs_tx_effects(
                wtx.snap,
                wtx.effects,
                &ctx.sde,
                host_cid,
                &dead_diffs,
            );
            Ok(())
        })
        .unwrap();
    ctx.db.with_snapshot(|s| {
        assert!(
            !s.items
                .values()
                .any(|i| i.location_id == titan_id && i.flag == InventoryFlag::Cargo),
            "destroyed Titan rollback must not leave orphaned fuel in snap.items"
        );
    });
    assert!(
        ctx.drain_notifications_for_char(host_cid)
            .iter()
            .any(|n| n.event == "OnItemChange"),
        "destroyed Titan tombstone diff must emit OnItemChange deletion"
    );
}

#[test]
fn clone_jump_gates_godma_transition_completed_by_session_diff() {
    let ctx = test_ctx();
    let clone_stations: Vec<(u32, i64)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
        .flat_map(|s| {
            s.stations
                .iter()
                .filter(|st| st.has_clone_bay && st.station_id != 60_015_187)
                .map(move |st| (s.solar_system_id, st.station_id))
        })
        .take(2)
        .collect();
    assert_eq!(clone_stations.len(), 2);
    let (sys_a, st_a) = clone_stations[0];
    let (_sys_b, st_b) = clone_stations[1];

    let uid = ctx.db.provision_player_account("godma_clone_p", "gc-secret");
    let cid = ctx
        .db
        .create_character(uid, "Godma Clone Pilot", 1, 1, 11, 17, &ctx.sde)
        .expect("create pilot")
        .character_id;

    let (corp_id, cap_id) = ctx.db.with_mut_snapshot(|snap| {
        let corp = {
            let ch = snap.characters.get_mut(&cid).unwrap();
            ch.solar_system_id = sys_a;
            ch.station_id = Some(st_a);
            ch.structure_id = None;
            ch.balance = IskCents::from_isk(50_000_000);
            ch.last_clone_jump_unix = 0;
            ch.corporation_id
        };
        let cap = put_item(snap, 670, cid, st_a, InventoryFlag::Hangar, 1, true);
        snap.characters.get_mut(&cid).unwrap().active_ship_id = cap;
        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord {
                type_id: 24242,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.jump_clones.insert(
            cid,
            vec![
                JumpCloneRecord {
                    jump_clone_id: 9701,
                    character_id: cid,
                    location_id: st_b,
                    implants: vec![9899],
                },
                JumpCloneRecord {
                    jump_clone_id: 9702,
                    character_id: cid,
                    location_id: st_b,
                    implants: vec![9941],
                },
                JumpCloneRecord {
                    jump_clone_id: 9703,
                    character_id: cid,
                    location_id: st_b,
                    implants: vec![],
                },
            ],
        );
        (corp, cap)
    });

    ctx.db
        .acquire_online_lock(uid, 97_778_001, Some(cid), true, ctx.now_unix())
        .unwrap();
    let _ = ctx.drain_notifications_for_char(cid);

    let mut sess = make_session(uid, cid, corp_id, sys_a, Some(st_a), None, Some(cap_id));

    // 1. Cross-station CloneJump (`st_a -> st_b`): updates session station/ship and suppresses
    //    `OnJumpCloneTransitionCompleted` so `godma.StateManager.ProcessSessionChange` runs `Prime()` alone.
    let cross = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9701)])
        .unwrap()
        .expect("cross-station jump ok");
    assert_eq!(cross.dict_get("locationID"), Some(&PyRep::Integer(st_b)));
    assert_eq!(sess.station_id, Some(st_b));
    let cap_at_b = sess.ship_id.expect("capsule at st_b");
    let cross_notifs = ctx.drain_notifications_for_char(cid);
    assert!(
        !cross_notifs.iter().any(|n| n.event == "OnJumpCloneTransitionCompleted"),
        "cross-station CloneJump must not emit OnJumpCloneTransitionCompleted alongside SessionChangeNotification"
    );
    assert!(cross_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    assert!(cross_notifs.iter().any(|n| n.event == "OnServerImplantsChanged"));
    assert_eq!(
        cross_notifs
            .iter()
            .filter(|n| n.event == "OnStationJumpCloneCacheInvalidated")
            .count(),
        2
    );

    // 2. Same-station capsule-reused CloneJump at `st_b` (no location or shipid change):
    //    MUST emit `OnJumpCloneTransitionCompleted` because no SessionChangeNotification wakes `godma`.
    ctx.advance_secs(15);
    let same_station = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9702)])
        .unwrap()
        .expect("same-station capsule swap ok");
    assert_eq!(same_station.dict_get("locationID"), Some(&PyRep::Integer(st_b)));
    assert_eq!(sess.ship_id, Some(cap_at_b));
    let same_notifs = ctx.drain_notifications_for_char(cid);
    assert!(
        same_notifs.iter().any(|n| n.event == "OnJumpCloneTransitionCompleted"),
        "same-station capsule-reused CloneJump must emit OnJumpCloneTransitionCompleted"
    );
    assert!(same_notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));

    // 3. Same-station CloneJump when destination uses a different capsule (`cap_at_b` not in `st_b` hangar,
    //    so a fresh capsule itemID is assigned to `sess.ship_id`): suppresses `OnJumpCloneTransitionCompleted`.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(pod) = snap.items.get_mut(&cap_at_b) {
            pod.location_id = st_a;
        }
    });
    let _ = ctx.drain_notifications_for_char(cid);
    ctx.advance_secs(15);

    let ship_swap = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9703)])
        .unwrap()
        .expect("same-station new-capsule swap ok");
    assert_eq!(ship_swap.dict_get("locationID"), Some(&PyRep::Integer(st_b)));
    assert_ne!(sess.ship_id, Some(cap_at_b));
    let ship_swap_notifs = ctx.drain_notifications_for_char(cid);
    assert!(
        !ship_swap_notifs.iter().any(|n| n.event == "OnJumpCloneTransitionCompleted"),
        "CloneJump that changes shipid on session must suppress OnJumpCloneTransitionCompleted"
    );
}

#[cfg(test)]
#[path = "character_clone_jump_rules_extra_unit_tests.rs"]
mod character_clone_jump_rules_extra_unit_tests;
