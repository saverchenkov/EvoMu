//! Deep branch-coverage and mutation-killing unit tests for `character_clone_jump_rules`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::character_clone_jump_rules::{
    activate_clone_vat_bay, check_alpha_clone_install_capacity,
    check_structure_clone_bay_access_at, compute_structure_clone_fee, handle_clone_jump,
    is_ship_clone_vat_bay_active, load_clone_vat_bay_state, save_clone_vat_bay_state,
    CloneVatBayState, POCHVEN_REGION_ID, THERA_SYSTEM_ID,
};
use crate::services::station_structure::structure_upwell_ops::{
    load_ext_state, save_ext_state, StructureAccessProfile,
};
use eve_db::{
    CorporationRecord, FleetRecord, InventoryFlag, InventoryItemRecord, IskCents, JumpCloneRecord,
    TrainedSkillRecord, UpwellStructureRecord, WorldRepository,
};
use eve_destiny::{Ball, CombatState, DVec3, MovementMode, SlimItemMeta};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| {
        let mut sde = SdeRegistry::with_canonical_seed();
        let mut titan = sde.types.get(&587).unwrap().clone();
        titan.type_id = 995_001;
        titan.group_id = 30;
        titan.category_id = 6;
        titan.name = "TestTitan".into();
        sde.types.insert(995_001, titan);

        let mut cvb = sde.types.get(&587).unwrap().clone();
        cvb.type_id = 995_002;
        cvb.group_id = 815;
        cvb.category_id = 7;
        cvb.name = "Clone Vat Bay I".into();
        cvb.default_attributes.clear();
        cvb.default_attributes.insert(73, 120_000.0);
        cvb.default_attributes.insert(713, 16273.0);
        cvb.default_attributes.insert(714, 150.0);
        sde.types.insert(995_002, cvb);

        let mut cloak = sde.types.get(&587).unwrap().clone();
        cloak.type_id = 995_003;
        cloak.group_id = 330;
        cloak.category_id = 7;
        cloak.name = "Prototype Cloaking Device I".into();
        sde.types.insert(995_003, cloak);

        Arc::new(sde)
    }))
}

fn new_ctx() -> ServerContext {
    ServerContext::with_sde_and_repository(
        shared_sde(),
        Arc::new(WorldRepository::with_demo_seed()),
    )
    .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
}

fn make_sess(
    uid: u64,
    cid: i64,
    corp_id: i64,
    sys_id: u32,
    station_id: Option<i64>,
    structure_id: Option<i64>,
    ship_id: Option<i64>,
) -> SessionState {
    let mut s = SessionState::new(777);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.solar_system_id = Some(sys_id);
    s.station_id = station_id;
    s.structure_id = structure_id;
    s.ship_id = ship_id;
    s
}

#[test]
fn structure_fees_preconditions_fulcrum_thera_and_structure_to_structure_jump() {
    let ctx = new_ctx();
    let struct_dep = 1_040_500_001_000i64;
    let struct_dest = 1_040_500_002_000i64;
    let struct_thera = 1_040_500_003_000i64;
    let owner_corp = 98_500_001i64;

    let (hs_sys, hs_st, no_bay_st) = {
        let mut with_bay = None;
        let mut without_bay = None;
        for sys in ctx.sde.solar_systems.values() {
            if sys.solar_system_id < 31_000_000 && sys.region_id != POCHVEN_REGION_ID {
                for st in &sys.stations {
                    if st.has_clone_bay && st.station_id != 60_015_187 && with_bay.is_none() {
                        with_bay = Some((sys.solar_system_id, st.station_id));
                    } else if !st.has_clone_bay && without_bay.is_none() {
                        without_bay = Some(st.station_id);
                    }
                }
            }
        }
        let (s, wb) = with_bay.expect("station with clone bay");
        (s, wb, without_bay.expect("station without clone bay"))
    };

    let (uid, cid, corp_id, cap_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.values_mut().next().expect("demo char");
        ch.solar_system_id = hs_sys;
        ch.station_id = Some(hs_st);
        ch.structure_id = None;
        ch.balance = IskCents::from_isk(5_000_000);
        ch.last_clone_jump_unix = 0;
        let (uid, cid, corp) = (ch.user_id, ch.character_id, ch.corporation_id);

        snap.corporations.insert(
            owner_corp,
            { let mut __corp = CorporationRecord::default();
                __corp.corporation_id = owner_corp;
                __corp.name = "StructOwner".into();
                __corp },
        );
        for (sid, sys) in [
            (struct_dep, hs_sys),
            (struct_dest, hs_sys),
            (struct_thera, THERA_SYSTEM_ID),
        ] {
            snap.structures.insert(
                sid,
                UpwellStructureRecord {
                    structure_id: sid,
                    type_id: 35832,
                    owner_corp_id: owner_corp,
                    solar_system_id: sys,
                    name: format!("Struct_{sid}"),
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 100,
                    ..Default::default()
                },
            );
            snap.next_entity_id += 1;
            let svc_mod_id = snap.next_entity_id;
            snap.items.insert(
                svc_mod_id,
                InventoryItemRecord {
                    item_id: svc_mod_id,
                    type_id: 35894,
                    owner_id: owner_corp,
                    location_id: sid,
                    flag: InventoryFlag::ServiceSlot0,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(svc_mod_id, true);
        }
        let mut ext = load_ext_state(snap);
        let mut prof = StructureAccessProfile {
            profile_id: 8001,
            name: "CustomFeeProfile".into(),
            owner_corp_id: owner_corp,
            ..Default::default()
        };
        prof.service_settings.insert(35894, 250); // 250 ISK -> 25000 cents
        ext.access_profiles.insert(struct_dep, prof.clone());
        ext.access_profiles.insert(struct_dest, prof.clone());
        ext.access_profiles.insert(struct_thera, prof);
        save_ext_state(snap, &ext);

        assert_eq!(compute_structure_clone_fee(snap, struct_dep, 10.0).0, 25_000);
        assert!(check_alpha_clone_install_capacity(snap, 999_999_999).is_ok());

        snap.next_entity_id += 1;
        let cap = snap.next_entity_id;
        snap.items.insert(
            cap,
            InventoryItemRecord {
                item_id: cap,
                type_id: 670,
                owner_id: cid,
                location_id: hs_st,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.characters.get_mut(&cid).unwrap().active_ship_id = cap;
        (uid, cid, corp, cap)
    });

    // 1. Undocked DB state -> MustBeDocked; invalid clone ID -> InvalidJumpCloneID; missing clone -> JumpCloneNotFound
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&cid).unwrap().station_id = None;
    });
    let mut undocked = make_sess(uid, cid, corp_id, hs_sys, None, None, Some(cap_id));
    assert_eq!(
        handle_clone_jump(&ctx, &mut undocked, &[PyRep::Integer(1)]).unwrap().unwrap_err().code,
        "MustBeDocked"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&cid).unwrap().station_id = Some(hs_st);
    });

    let mut sess = make_sess(uid, cid, corp_id, hs_sys, Some(hs_st), None, Some(cap_id));
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(0)]).unwrap().unwrap_err().code,
        "InvalidJumpCloneID"
    );
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(hs_st), PyRep::Integer(-5)])
            .unwrap()
            .unwrap_err()
            .code,
        "InvalidJumpCloneID"
    );
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(9999)]).unwrap().unwrap_err().code,
        "JumpCloneNotFound"
    );

    // 2. Seed jump clones for: no-bay station, missing station, Fulcrum (60_015_187), Thera structure, and Upwell structures
    ctx.db.with_mut_snapshot(|snap| {
        snap.jump_clones.insert(
            cid,
            vec![
                JumpCloneRecord { jump_clone_id: 1, character_id: cid, location_id: no_bay_st, implants: vec![] },
                JumpCloneRecord { jump_clone_id: 2, character_id: cid, location_id: 69_999_999, implants: vec![] },
                JumpCloneRecord { jump_clone_id: 3, character_id: cid, location_id: 60_015_187, implants: vec![] },
                JumpCloneRecord { jump_clone_id: 4, character_id: cid, location_id: struct_dest, implants: vec![] },
                JumpCloneRecord { jump_clone_id: 5, character_id: cid, location_id: struct_thera, implants: vec![] },
            ],
        );
    });

    // Missing Infomorph Psychology (24242) -> InfomorphPsychologyRequired
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(4)]).unwrap().unwrap_err().code,
        "InfomorphPsychologyRequired"
    );
    ctx.db.with_mut_snapshot(|snap| {
        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord { type_id: 24242, level: 3, skill_points: 50_000.0 },
        );
    });

    // Destination station without clone bay -> StationHasNoCloneBay; unknown station -> CloneDestinationNotFound
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(1)]).unwrap().unwrap_err().code,
        "StationHasNoCloneBay"
    );
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(2)]).unwrap().unwrap_err().code,
        "CloneDestinationNotFound"
    );

    // Fulcrum (60_015_187) requires pirate militia enlistment (500_010 or 500_011)
    if ctx.sde.solar_systems.values().flat_map(|s| &s.stations).any(|st| st.station_id == 60_015_187 && st.has_clone_bay) {
        assert_eq!(
            handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(3)]).unwrap().unwrap_err().code,
            "FulcrumCloneRequiresPirateEnlistment"
        );
    }

    // InsufficientFunds when balance < 900,000 ISK at NPC station
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.get_mut(&cid).unwrap().balance = IskCents(100);
    });
    assert_eq!(
        handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(4)]).unwrap().unwrap_err().code,
        "InsufficientFunds"
    );

    // Restore balance, set zarzakh_gate_locks, and jump from struct_dep -> struct_thera (Thera exception allowed!)
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.balance = IskCents::from_isk(5_000_000);
        ch.station_id = None;
        ch.structure_id = Some(struct_dep);
        snap.zarzakh_gate_locks.insert(cid, (50_001, 9_999_999_999));
    });
    sess.station_id = None;
    sess.structure_id = Some(struct_dep);

    let thera_jump = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(struct_dep), PyRep::Integer(5)])
        .unwrap()
        .expect("jump to Thera structure allowed");
    assert_eq!(thera_jump.dict_get("locationID"), Some(&PyRep::Integer(struct_thera)));
    assert_eq!(sess.structure_id, Some(struct_thera));
    assert_eq!(sess.solar_system_id, Some(THERA_SYSTEM_ID));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.zarzakh_gate_locks.contains_key(&cid));
        assert_eq!(
            snap.corporations[&owner_corp].master_wallet_balance(),
            IskCents(25_000)
        );
    });

    // Check structure service general_settings[35894] = false -> StructureAccessDenied
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_ext_state(snap);
        ext.access_profiles
            .get_mut(&struct_dep)
            .unwrap()
            .general_settings
            .insert(35894, false);
        save_ext_state(snap, &ext);
        assert_eq!(
            check_structure_clone_bay_access_at(snap, struct_dep, cid, None).unwrap_err().code,
            "StructureAccessDenied"
        );
    });
}

#[tokio::test(flavor = "current_thread")]
async fn clone_vat_bay_activation_and_jump_to_ship_clone_vat_bay_branches() {
    let ctx = new_ctx();
    let sys_id = 30_002_505u32;
    let sys = ctx.systems.get_or_spawn(sys_id);
    let host_pilot = 97_500_001i64;
    let jumper_pilot = 97_500_002i64;
    let titan_id = 97_500_100i64;
    let rifter_id = 97_500_101i64;
    let cvb_mod = 97_500_200i64;
    let cloak_mod = 97_500_201i64;

    let (hs_sys, hs_st) = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID && s.security_status >= 0.5)
        .flat_map(|s| s.stations.iter().map(move |st| (s.solar_system_id, st)))
        .filter(|(_, st)| st.has_clone_bay && st.station_id != 60_015_187)
        .min_by_key(|(_, st)| st.station_id)
        .map(|(sid, st)| (sid, st.station_id))
        .expect("deterministic highsec non-Pochven clone bay station");

    ctx.db.with_mut_snapshot(|snap| {
        let mut base_ch = snap.characters.values().next().cloned().unwrap();
        base_ch.clone_grade = 2;
        let mut h = base_ch.clone();
        h.character_id = host_pilot;
        h.user_id = host_pilot as u64;
        h.solar_system_id = sys_id;
        h.station_id = None;
        h.structure_id = None;
        h.active_ship_id = titan_id;
        snap.characters.insert(host_pilot, h);

        let mut j = base_ch;
        j.character_id = jumper_pilot;
        j.user_id = jumper_pilot as u64;
        j.solar_system_id = hs_sys;
        j.station_id = Some(hs_st);
        j.structure_id = None;
        j.balance = IskCents::from_isk(10_000_000);
        j.last_clone_jump_unix = 0;
        snap.characters.insert(jumper_pilot, j);

        snap.skills.entry(jumper_pilot).or_default().insert(
            24242,
            TrainedSkillRecord { type_id: 24242, level: 5, skill_points: 256_000.0 },
        );

        for (iid, tid, owner, loc, flg) in [
            (titan_id, 995_001, host_pilot, sys_id as i64, InventoryFlag::None),
            (rifter_id, 587, host_pilot, sys_id as i64, InventoryFlag::None),
            (97_500_199, 999_999_999, host_pilot, sys_id as i64, InventoryFlag::None),
            (cvb_mod, 995_002, host_pilot, titan_id, InventoryFlag::HiSlot0),
            (97_500_299, 999_999_999, host_pilot, titan_id, InventoryFlag::HiSlot2),
            (cloak_mod, 995_003, host_pilot, titan_id, InventoryFlag::HiSlot1),
            (97_500_300, 670, jumper_pilot, hs_st, InventoryFlag::Hangar),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: owner,
                    location_id: loc,
                    flag: flg,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        snap.characters.get_mut(&jumper_pilot).unwrap().active_ship_id = 97_500_300;
        snap.jump_clones.insert(
            jumper_pilot,
            vec![JumpCloneRecord {
                jump_clone_id: 701,
                character_id: jumper_pilot,
                location_id: titan_id,
                implants: vec![9899],
            }],
        );
    });

    // 1. activate_clone_vat_bay error branches: ShipNotFound, ShipCannotFitModule, ShipCloaked, ModuleNotFound, NotEnoughFuel
    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, 97_500_199, cvb_mod).await.unwrap_err().code,
        "ShipNotFound"
    );
    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, rifter_id, cvb_mod).await.unwrap_err().code,
        "ShipCannotFitModule"
    );

    let ball = Ball {
        id: titan_id,
        type_id: 995_001,
        position: DVec3::new(10_000.0, 0.0, 0.0),
        velocity: DVec3::ZERO,
        max_velocity: 100.0,
        inertia: 1.0,
        mass: 1.0e9,
        radius: 2_000.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let mut cs = CombatState::default();
    cs.is_cloaked = true;
    let _ = sys.spawn_ball_with_meta(ball, cs.clone(), SlimItemMeta::default()).await;

    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_mod).await.unwrap_err().code,
        "ShipCloaked"
    );
    cs.is_cloaked = false;
    let _ = sys.set_combat_state(titan_id, cs).await;

    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, 97_500_299).await.unwrap_err().code,
        "ModuleNotFound"
    );
    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_mod).await.unwrap_err().code,
        "NotEnoughFuel"
    );

    // Seed 100 Liquid Ozone in SpecializedFuelBay + 80 in Cargo (needs 150 total)
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            97_500_401,
            InventoryItemRecord {
                item_id: 97_500_401,
                type_id: 16273,
                owner_id: host_pilot,
                location_id: titan_id,
                flag: InventoryFlag::SpecializedFuelBay,
                quantity: 100,
                singleton: false,
                ..Default::default()
            },
        );
        snap.items.insert(
            97_500_402,
            InventoryItemRecord {
                item_id: 97_500_402,
                type_id: 16273,
                owner_id: host_pilot,
                location_id: titan_id,
                flag: InventoryFlag::Cargo,
                quantity: 80,
                singleton: false,
                ..Default::default()
            },
        );
    });
    let cvb_res = activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_mod)
        .await
        .expect("activate cvb");
    assert_eq!(cvb_res.dict_get("fuelConsumed"), Some(&PyRep::Integer(150)));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&97_500_401));
        assert_eq!(snap.items[&97_500_402].quantity, 30);
        assert!(is_ship_clone_vat_bay_active(&ctx, snap, titan_id, ctx.now_unix()));
        assert!(!is_ship_clone_vat_bay_active(&ctx, snap, rifter_id, ctx.now_unix()));
    });

    // 2. CloneJump to Titan Clone Vat Bay:
    // - NotInHostShipFleet when jumper is not in host's fleet
    let mut j_sess = make_sess(
        jumper_pilot as u64,
        jumper_pilot,
        1_000_009,
        30_000_142,
        Some(hs_st),
        None,
        Some(97_500_300),
    );
    assert_eq!(
        handle_clone_jump(&ctx, &mut j_sess, &[PyRep::Integer(701)]).unwrap().unwrap_err().code,
        "NotInHostShipFleet"
    );

    // - Add fleet, activate cloak on Titan -> ShipCloaked
    ctx.db.with_mut_snapshot(|snap| {
        snap.fleets.insert(
            801,
            FleetRecord {
                fleet_id: 801,
                boss_id: host_pilot,
                members: vec![host_pilot, jumper_pilot],
                ..Default::default()
            },
        );
        snap.module_active_states.insert(cloak_mod);
    });
    assert_eq!(
        handle_clone_jump(&ctx, &mut j_sess, &[PyRep::Integer(701)]).unwrap().unwrap_err().code,
        "ShipCloaked"
    );

    // - Uncloak Titan -> CloneJump succeeds and spawns jumper capsule in space!
    ctx.db.with_mut_snapshot(|snap| {
        snap.module_active_states.remove(&cloak_mod);
    });
    let jump_ok = handle_clone_jump(&ctx, &mut j_sess, &[PyRep::Integer(701)])
        .unwrap()
        .expect("clone jump to Titan vat bay");
    assert_eq!(jump_ok.dict_get("solarSystemID"), Some(&PyRep::Integer(sys_id as i64)));
    assert_eq!(j_sess.station_id, None);
    assert_eq!(j_sess.structure_id, None);
    assert_eq!(j_sess.solar_system_id, Some(sys_id));

    ctx.db.with_mut_snapshot(|snap| {
        let mut st = CloneVatBayState::default();
        st.active_by_ship.insert(titan_id, (cvb_mod, 100));
        save_clone_vat_bay_state(snap, &st);
        let loaded = load_clone_vat_bay_state(snap);
        assert_eq!(loaded.active_by_ship.get(&titan_id), Some(&(cvb_mod, 100)));
    });
}

#[tokio::test]
async fn mutant_kill_clone_bay_acl_fee_structure_jump_swap_cooldown_and_vat_bay() {
    use crate::services::station_structure::structure_upwell_ops::AccessGroupRecord;
    use crate::services::structure_profile_services::SETTING_CLONINGBAY_TAX;

    let ctx = new_ctx();
    let now = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(now)));

    let mut stations_with_bay: Vec<(u32, i64)> = Vec::new();
    for sys in ctx.sde.solar_systems.values() {
        if sys.solar_system_id < 31_000_000 && sys.region_id != POCHVEN_REGION_ID {
            for st in &sys.stations {
                if st.has_clone_bay && st.station_id != 60_015_187 {
                    stations_with_bay.push((sys.solar_system_id, st.station_id));
                    break;
                }
            }
        }
        if stations_with_bay.len() >= 2 {
            break;
        }
    }
    let (sys1, st1) = stations_with_bay[0];
    let (_sys2, st2) = stations_with_bay[1];

    let struct_id = 1_040_500_099_000_i64;
    let owner_corp = 98_500_099_i64;
    let acl_grp = 77_001_i64;
    let host_pilot = 90_099_001_i64;
    let other_pilot = 90_099_002_i64;
    let titan_id = 97_600_100_i64;
    let titan_2 = 97_600_200_i64;
    let cvb_mod = 97_600_101_i64;
    let cvb_bad_loc = 97_600_102_i64;
    let cvb_bad_owner = 97_600_103_i64;
    let cvb_mod_2 = 97_600_201_i64;

    let (uid, cid, corp_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.values_mut().next().expect("demo char");
        let cid = ch.character_id;
        let uid = ch.user_id;
        let corp = ch.corporation_id;
        ch.solar_system_id = sys1;
        ch.station_id = Some(st1);
        ch.structure_id = None;
        ch.balance = IskCents::from_isk(50_000_000);
        ch.last_clone_jump_unix = 0;

        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord {
                type_id: 24242,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.skills.entry(cid).or_default().insert(
            33399,
            TrainedSkillRecord {
                type_id: 33399,
                level: 5,
                skill_points: 256_000.0,
            },
        );

        let cap_id = snap.next_entity_id + 100;
        snap.next_entity_id = cap_id + 10;
        snap.items.insert(
            cap_id,
            InventoryItemRecord {
                item_id: cap_id,
                type_id: 670,
                owner_id: cid,
                location_id: st1,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.characters.get_mut(&cid).unwrap().active_ship_id = cap_id;

        snap.corporations.insert(owner_corp, {
            let mut c = CorporationRecord::default();
            c.corporation_id = owner_corp;
            c.name = "AclOwner".into();
            c
        });
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                owner_corp_id: owner_corp,
                solar_system_id: sys1,
                name: "AclCloneCitadel".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        let svc_id = snap.next_entity_id + 1;
        snap.next_entity_id = svc_id + 1;
        snap.items.insert(
            svc_id,
            InventoryItemRecord {
                item_id: svc_id,
                type_id: 35894,
                owner_id: owner_corp,
                location_id: struct_id,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(svc_id, true);

        let mut ext = load_ext_state(snap);
        let mut grp = AccessGroupRecord::default();
        grp.group_id = acl_grp;
        grp.owner_corp_id = owner_corp;
        grp.members.insert(cid, 0);
        ext.owner_groups.insert(acl_grp, grp);

        let mut prof = StructureAccessProfile {
            profile_id: 8801,
            owner_corp_id: owner_corp,
            name: "AclProfile".into(),
            ..Default::default()
        };
        prof.access_group_ids.insert(acl_grp);
        ext.access_profiles.insert(struct_id, prof.clone());
        save_ext_state(snap, &ext);
        assert_eq!(
            check_structure_clone_bay_access_at(snap, struct_id, cid, Some(now)),
            Ok(None)
        );

        prof.service_acl_rules
            .insert(SETTING_CLONINGBAY_TAX, vec![(acl_grp, 1_500)]);
        ext.access_profiles.insert(struct_id, prof);
        save_ext_state(snap, &ext);
        assert_eq!(
            check_structure_clone_bay_access_at(snap, struct_id, cid, Some(now)),
            Ok(Some(IskCents(15)))
        );

        snap.jump_clones.insert(
            cid,
            vec![
                JumpCloneRecord {
                    jump_clone_id: 901,
                    character_id: cid,
                    location_id: st1,
                    implants: vec![],
                },
                JumpCloneRecord {
                    jump_clone_id: 902,
                    character_id: cid,
                    location_id: struct_id,
                    implants: vec![],
                },
                JumpCloneRecord {
                    jump_clone_id: 903,
                    character_id: cid,
                    location_id: st2,
                    implants: vec![],
                },
            ],
        );

        for (tid, own) in [(titan_id, host_pilot), (titan_2, host_pilot)] {
            snap.items.insert(
                tid,
                InventoryItemRecord {
                    item_id: tid,
                    type_id: 995_001,
                    owner_id: own,
                    location_id: sys1 as i64,
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
        }
        snap.items.insert(
            cvb_mod,
            InventoryItemRecord {
                item_id: cvb_mod,
                type_id: 995_002,
                owner_id: host_pilot,
                location_id: titan_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            cvb_bad_loc,
            InventoryItemRecord {
                item_id: cvb_bad_loc,
                type_id: 995_002,
                owner_id: host_pilot,
                location_id: st1,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            cvb_bad_owner,
            InventoryItemRecord {
                item_id: cvb_bad_owner,
                type_id: 995_002,
                owner_id: other_pilot,
                location_id: titan_id,
                flag: InventoryFlag::HiSlot1,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            cvb_mod_2,
            InventoryItemRecord {
                item_id: cvb_mod_2,
                type_id: 995_002,
                owner_id: host_pilot,
                location_id: titan_2,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        for (fid, loc, qty) in [
            (97_600_301_i64, titan_id, 600),
            (97_600_302_i64, titan_2, 600),
        ] {
            snap.items.insert(
                fid,
                InventoryItemRecord {
                    item_id: fid,
                    type_id: 16273,
                    owner_id: host_pilot,
                    location_id: loc,
                    flag: InventoryFlag::SpecializedFuelBay,
                    quantity: qty,
                    singleton: false,
                    ..Default::default()
                },
            );
        }

        (uid, cid, corp)
    });

    let cap_id = ctx.db.with_snapshot(|s| s.characters[&cid].active_ship_id);
    let mut sess = make_sess(uid, cid, corp_id, sys1, Some(st1), None, Some(cap_id));

    // Same-station swap does NOT update last_clone_jump_unix
    let swap_ok = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(901)])
        .unwrap()
        .unwrap();
    assert_eq!(swap_ok.dict_get("cooldownSeconds"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|s| {
        assert_eq!(s.characters[&cid].last_clone_jump_unix, 0);
    });

    crate::services::space_destiny::clear_session_change_timer(&ctx, cid);

    // Jump to Upwell structure (>= 1e12): confirms replacing swapped clone 901 at st1, sets structure_id on both char & session and updates cooldown timestamp
    let to_struct = handle_clone_jump(
        &ctx,
        &mut sess,
        &[PyRep::Integer(struct_id), PyRep::Integer(902), PyRep::None, PyRep::Bool(true)],
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        to_struct.dict_get("locationID"),
        Some(&PyRep::Integer(struct_id))
    );
    assert_eq!(sess.structure_id, Some(struct_id));
    assert_eq!(sess.station_id, None);
    ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&cid];
        assert_eq!(ch.structure_id, Some(struct_id));
        assert_eq!(ch.station_id, None);
        assert_eq!(ch.last_clone_jump_unix, now);
        ch.active_ship_id
    });

    crate::services::space_destiny::clear_session_change_timer(&ctx, cid);
    ctx.db.with_mut_snapshot(|s| {
        s.characters.get_mut(&cid).unwrap().last_clone_jump_unix = 0;
    });

    // Jump from structure to NPC station (< 1e12): sets station_id on both char & session
    let to_npc = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(903)])
        .unwrap()
        .unwrap();
    assert_eq!(to_npc.dict_get("locationID"), Some(&PyRep::Integer(st2)));
    assert_eq!(sess.station_id, Some(st2));
    assert_eq!(sess.structure_id, None);
    ctx.db.with_snapshot(|s| {
        let ch = &s.characters[&cid];
        assert_eq!(ch.station_id, Some(st2));
        assert_eq!(ch.structure_id, None);
    });

    // Spawn both titans in space
    let sys = ctx.systems.get_or_spawn(sys1);
    for tid in [titan_id, titan_2] {
        let b = Ball {
            id: tid,
            type_id: 995_001,
            position: DVec3::new(10_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 100.0,
            inertia: 1.0,
            mass: 2_000_000_000.0,
            radius: 1_000.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        };
        let _ = sys.try_spawn_ball_with_meta(b, CombatState::default(), SlimItemMeta::default());
    }

    // Wrong location or wrong owner -> ModuleNotFitted
    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_bad_loc)
            .await
            .unwrap_err()
            .code,
        "ModuleNotFitted"
    );
    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_bad_owner)
            .await
            .unwrap_err()
            .code,
        "ModuleNotFitted"
    );

    // Already active when now < until_unix -> ModuleAlreadyActive
    ctx.db.with_mut_snapshot(|s| {
        let mut st = load_clone_vat_bay_state(s);
        st.active_by_ship.insert(titan_id, (cvb_mod, now + 60));
        save_clone_vat_bay_state(s, &st);
    });
    assert_eq!(
        activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_mod)
            .await
            .unwrap_err()
            .code,
        "ModuleAlreadyActive"
    );

    // Exactly at boundary now == until_unix -> allowed, durationSeconds == 120.0
    ctx.db.with_mut_snapshot(|s| {
        let mut st = load_clone_vat_bay_state(s);
        st.active_by_ship.insert(titan_id, (cvb_mod, now));
        save_clone_vat_bay_state(s, &st);
    });
    let act1 = activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_id, cvb_mod)
        .await
        .expect("equal expiry boundary activates");
    assert_eq!(act1.dict_get("durationSeconds"), Some(&PyRep::Real(120.0)));
    assert_eq!(
        act1.dict_get("activeUntilUnix"),
        Some(&PyRep::Integer((now + 120) as i64))
    );

    // Past expiry now > until_unix -> allowed
    ctx.db.with_mut_snapshot(|s| {
        let mut st = load_clone_vat_bay_state(s);
        st.active_by_ship.insert(titan_2, (cvb_mod_2, now - 10));
        save_clone_vat_bay_state(s, &st);
    });
    let act2 = activate_clone_vat_bay(&ctx, &sys, host_pilot, titan_2, cvb_mod_2)
        .await
        .expect("expired boundary activates");
    assert_eq!(act2.dict_get("durationSeconds"), Some(&PyRep::Real(120.0)));
}

#[test]
fn clone_jump_departure_toctou_duplicate_policy_capsule_selection_and_notifications() {
    use eve_sde::classification::type_ids;
    let ctx = new_ctx();
    let mut clone_stations = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
        .flat_map(|s| s.stations.iter().map(move |st| (s.solar_system_id, st.station_id, st.has_clone_bay)))
        .filter(|&(_, st_id, has_cb)| has_cb && st_id != 60_015_187)
        .collect::<Vec<_>>();
    clone_stations.sort_by_key(|t| t.1);
    let (sys1, st1, _) = clone_stations[0];
    let (sys2, st2, _) = clone_stations[1];

    let struct_dep = 1_040_600_001_000_i64;
    let owner_corp = 98_600_001_i64;
    let dep_dup_jc = 99_101_i64;
    let target_jc = 99_102_i64;
    let auroral_cap_id = 99_201_i64;
    let cargo_decoy_cap_id = 99_202_i64;
    let dep_cap_id = 99_200_i64;

    let (uid, cid, corp_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.values_mut().next().expect("demo char");
        let cid = ch.character_id;
        let uid = ch.user_id;
        let corp = ch.corporation_id;
        // DB says undocked, even if a stale session claims st1 or struct_dep
        ch.solar_system_id = sys1;
        ch.station_id = None;
        ch.structure_id = None;
        ch.active_ship_id = dep_cap_id;
        ch.balance = IskCents::from_isk(20_000_000);
        ch.last_clone_jump_unix = 0;

        snap.skills.entry(cid).or_default().insert(
            24242,
            TrainedSkillRecord {
                type_id: 24242,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        snap.corporations.insert(owner_corp, {
            let mut c = CorporationRecord::default();
            c.corporation_id = owner_corp;
            c.name = "DepOwner".into();
            c
        });
        snap.structures.insert(
            struct_dep,
            UpwellStructureRecord {
                structure_id: struct_dep,
                type_id: 35832,
                owner_corp_id: owner_corp,
                solar_system_id: sys1,
                name: "Dep Citadel".into(),
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                ..Default::default()
            },
        );
        snap.jump_clones.insert(
            cid,
            vec![
                JumpCloneRecord {
                    jump_clone_id: dep_dup_jc,
                    character_id: cid,
                    location_id: st1,
                    implants: vec![9942],
                },
                JumpCloneRecord {
                    jump_clone_id: target_jc,
                    character_id: cid,
                    location_id: st2,
                    implants: vec![9941],
                },
            ],
        );
        // Departure capsule at st1 Hangar
        snap.items.insert(
            dep_cap_id,
            InventoryItemRecord {
                item_id: dep_cap_id,
                type_id: type_ids::CAPSULE,
                owner_id: cid,
                location_id: st1,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        // Cargo decoy capsule at st2 (must be ignored by destination Hangar capsule lookup)
        snap.items.insert(
            cargo_decoy_cap_id,
            InventoryItemRecord {
                item_id: cargo_decoy_cap_id,
                type_id: type_ids::CAPSULE,
                owner_id: cid,
                location_id: st2,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        // Auroral 19734-era capsule (33328) in Hangar at st2 must be selected cleanly
        snap.items.insert(
            auroral_cap_id,
            InventoryItemRecord {
                item_id: auroral_cap_id,
                type_id: type_ids::CAPSULE_AURORAL,
                owner_id: cid,
                location_id: st2,
                flag: InventoryFlag::Hangar,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        (uid, cid, corp)
    });

    // ECO-126: stale session.station_id while DB undocked -> MustBeDocked
    let mut stale_sess = make_sess(uid, cid, corp_id, sys1, Some(st1), None, Some(cargo_decoy_cap_id));
    let err_stale = handle_clone_jump(&ctx, &mut stale_sess, &[PyRep::Integer(target_jc)])
        .expect("handled")
        .expect_err("stale session must reject");
    assert_eq!(err_stale.code, "MustBeDocked");

    // ECO-126: InstallCloneInStructure with stale session.structure_id while DB undocked -> MustBeDocked
    let mut stale_struct_sess = make_sess(uid, cid, corp_id, sys1, None, Some(struct_dep), None);
    let _ = crate::services::character_skills::character_clones_implants::handle_clones_and_sheet(
        &ctx,
        &mut stale_struct_sess,
        "jumpCloneSvc",
        "SetJumpCloneName",
        &[PyRep::Integer(dep_dup_jc), PyRep::String("Old Local Clone".into())],
        &std::collections::HashMap::new(),
    )
    .expect("handled")
    .expect("SetJumpCloneName ok");
    let err_install_stale = crate::services::character_skills::character_clones_implants::handle_clones_and_sheet(
        &ctx,
        &mut stale_struct_sess,
        "jumpCloneSvc",
        "InstallCloneInStructure",
        &[],
        &std::collections::HashMap::new(),
    )
    .expect("handled")
    .expect_err("stale structure session must reject");
    assert_eq!(err_install_stale.code, "MustBeDocked");

    // ECO-126: docked in structure without online clone bay -> StationHasNoCloneBay
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.structure_id = Some(struct_dep);
        ch.station_id = None;
    });
    let err_no_bay = handle_clone_jump(&ctx, &mut stale_struct_sess, &[PyRep::Integer(target_jc)])
        .expect("handled")
        .expect_err("structure without clone bay must reject");
    assert_eq!(err_no_bay.code, "StationHasNoCloneBay");

    // Now dock at st1 where dep_dup_jc already lives and register online lock so notifications record
    ctx.db
        .acquire_online_lock(uid, 777, Some(cid), true, ctx.now_unix())
        .unwrap();
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&cid).unwrap();
        ch.structure_id = None;
        ch.station_id = Some(st1);
    });
    let mut sess = make_sess(uid, cid, corp_id, sys1, Some(st1), None, Some(dep_cap_id));

    // ECO-127: Without confirmation (missing 4th arg or false), jumping away while a local clone exists fails
    let err_dup = handle_clone_jump(&ctx, &mut sess, &[PyRep::Integer(target_jc)])
        .expect("handled")
        .expect_err("duplicate departure clone refused without confirmation");
    assert_eq!(err_dup.code, "JumpCloneAlreadyAtStation");
    let err_dup_false = handle_clone_jump(
        &ctx,
        &mut sess,
        &[PyRep::Integer(st2), PyRep::Integer(target_jc), PyRep::None, PyRep::Bool(false)],
    )
    .expect("handled")
    .expect_err("explicit false must still refuse duplicate clone");
    assert_eq!(err_dup_false.code, "JumpCloneAlreadyAtStation");

    // ECO-127 + ECO-128: Confirmed (4th arg true) destroys old departure clone + name, reuses Auroral capsule at Hangar st2,
    // and emits cache invalidation for BOTH departure st1 and destination st2 plus OnServerImplantsChanged.
    let _ = ctx.drain_notifications_for_char(cid);
    let ok = handle_clone_jump(
        &ctx,
        &mut sess,
        &[PyRep::Integer(st2), PyRep::Integer(target_jc), PyRep::None, PyRep::Bool(true)],
    )
    .expect("handled")
    .expect("confirmed clone jump replaces departure clone");
    assert_eq!(ok.dict_get("solarSystemID").and_then(PyRep::as_i64), Some(sys2 as i64));
    assert_eq!(ok.dict_get("shipID").and_then(PyRep::as_i64), Some(auroral_cap_id));
    ctx.db.with_snapshot(|snap| {
        let clones = snap.jump_clones.get(&cid).expect("clones");
        assert_eq!(clones.len(), 1, "duplicate clone at departure must be destroyed");
        assert_eq!(clones[0].jump_clone_id, target_jc);
        assert_eq!(clones[0].location_id, st1);
        assert!(crate::services::jump_clone_names::name_of(snap, dep_dup_jc).is_empty());
    });
    let notifs = ctx.drain_notifications_for_char(cid);
    assert!(notifs.iter().any(|n| n.event == "OnServerImplantsChanged"));
    assert!(notifs.iter().any(|n| n.event == "OnCloneJumpUpdate"));
    let cache_locs: Vec<i64> = notifs
        .iter()
        .filter(|n| n.event == "OnStationJumpCloneCacheInvalidated")
        .filter_map(|n| n.args.first().and_then(PyRep::as_i64))
        .collect();
    assert!(cache_locs.contains(&st1), "departure location cache must be invalidated");
    assert!(cache_locs.contains(&st2), "destination location cache must be invalidated");

    // ECO-126: unrefreshed session (`station_id == None, structure_id == None`) while DB-docked at `st2`
    // succeeds on `handle_clone_jump`, and same-station swap with combat booster emits OnServerBoostersChanged.
    let booster_id = 99_301_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.jump_clones.get_mut(&cid).unwrap().push(JumpCloneRecord {
            jump_clone_id: 99_103,
            character_id: cid,
            location_id: st2,
            implants: vec![],
        });
        snap.items.insert(
            booster_id,
            InventoryItemRecord {
                item_id: booster_id,
                type_id: 28668,
                owner_id: cid,
                location_id: cid,
                flag: InventoryFlag::Booster,
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
    });
    crate::services::space_destiny::clear_session_change_timer(&ctx, cid);
    let _ = ctx.drain_notifications_for_char(cid);
    let mut unrefreshed_sess = make_sess(uid, cid, corp_id, sys2, None, None, Some(auroral_cap_id));
    let swap_ok = handle_clone_jump(&ctx, &mut unrefreshed_sess, &[PyRep::Integer(99_103)])
        .expect("handled")
        .expect("unrefreshed DB-docked same-station swap with booster strip ok");
    assert_eq!(swap_ok.dict_get("locationID").and_then(PyRep::as_i64), Some(st2));
    assert_eq!(unrefreshed_sess.station_id, Some(st2));
    let swap_notifs = ctx.drain_notifications_for_char(cid);
    assert!(swap_notifs.iter().any(|n| n.event == "OnServerBoostersChanged"));
    assert!(swap_notifs.iter().any(|n| n.event == "OnServerImplantsChanged"));
}
