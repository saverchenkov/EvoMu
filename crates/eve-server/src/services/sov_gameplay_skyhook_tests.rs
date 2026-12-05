//! Unit tests for `sov_gameplay_skyhook` (reagent harvesting, 24h maturity, anchoring, silo linking, extraction, ticks).

#![forbid(unsafe_code)]

use super::*;
use crate::router::ServerContext;
use crate::services::sov_services::{
    TYPE_MAGMATIC_GAS, TYPE_ORBITAL_SKYHOOK, TYPE_SOVEREIGNTY_HUB, TYPE_SUPERIONIC_ICE,
};
use eve_db::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use glam::DVec3;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    let ctx = if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new().with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    };
    ctx.set_clock(Arc::new(eve_db::VirtualServerClock::with_fixed_base(
        1_800_000_000,
    )));
    ctx
}

fn find_null_system_with_reagent_planet(ctx: &ServerContext) -> (u32, u32, u32, [f64; 3]) {
    ctx.sde
        .solar_systems
        .values()
        .filter(|sys| {
            crate::services::sov_gameplay::is_claimable_nullsec_system(&ctx.sde, sys.solar_system_id)
        })
        .flat_map(|sys| {
            let sid = sys.solar_system_id;
            ctx.sde
                .celestials_in_system(sid)
                .iter()
                .filter_map(move |p| {
                    (p.group_id == 7)
                        .then(|| planet_reagent_type(p.type_id))
                        .flatten()
                        .map(|rtid| (sid, p.celestial_id as u32, rtid, [p.position.x, p.position.y, p.position.z]))
                })
                .collect::<Vec<_>>()
        })
        .min_by_key(|&(sid, cid, _, _)| (sid, cid))
        .unwrap_or((30_000_142, 40_009_077, TYPE_MAGMATIC_GAS, [1.0e9, 0.0, 0.0]))
}

#[test]
fn planet_reagent_mapping_and_linear_reagent_maturity_math() {
    assert_eq!(planet_reagent_type(12), Some(TYPE_SUPERIONIC_ICE));
    assert_eq!(planet_reagent_type(2014), None);
    assert_eq!(planet_reagent_type(2015), Some(TYPE_MAGMATIC_GAS));
    assert_eq!(planet_reagent_type(11), None);

    let kv = PyRep::keyval([("planetID", PyRep::Integer(40_001_234))]);
    assert_eq!(extract_extra_var(Some(&kv), "planetid"), Some(40_001_234));
    let dict = PyRep::Dict(vec![(
        PyRep::String("planetID".into()),
        PyRep::Integer(40_005_678),
    )]);
    assert_eq!(extract_extra_var(Some(&dict), "planetID"), Some(40_005_678));
    assert_eq!(extract_extra_var(None, "planetID"), None);

    let ctx = test_ctx();
    let (ice_sys, ice_planet_id, ice_hourly) = find_null_system_with_ice_planet(&ctx);
    let skyhook_id = 1_070_000_001_i64;
    let unlinked_id = 1_070_000_099_i64;
    let t0 = 1_750_000_000_u64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                solar_system_id: ice_sys,
                type_id: TYPE_ORBITAL_SKYHOOK,
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.sov_runtime
            .skyhook_planets
            .insert(skyhook_id, ice_planet_id);
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(skyhook_id, (TYPE_SUPERIONIC_ICE, 100, 240, t0));
        snap.sov_runtime.skyhook_last_harvest_unix.insert(skyhook_id, t0);

        // Unlinked skyhook without a bound planet harvests 0/hr and only matures existing stock.
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(unlinked_id, (TYPE_SUPERIONIC_ICE, 100, 240, t0));
        snap.sov_runtime.skyhook_last_harvest_unix.insert(unlinked_id, t0);
        let (_, u_sec, u_insec) =
            advance_skyhook_reagents_in_snap(snap, &ctx.sde, unlinked_id, t0 + 12 * 3_600).unwrap();
        assert_eq!((u_sec, u_insec), (220, 120));

        // Advance 12 hours (half of 24h cycle): 120 insecure units mature -> 220 secure, 120 insecure
        // PLUS 12 hours * ice_hourly harvested (50/50 split)
        let h12 = 12 * ice_hourly;
        let h12_sec = (h12 * REAGENT_SECURED_PERCENTAGE) / 100;
        let h12_insec = h12 - h12_sec;
        let (_, sec1, insec1) =
            advance_skyhook_reagents_in_snap(snap, &ctx.sde, skyhook_id, t0 + 12 * 3_600).unwrap();
        assert_eq!(sec1, 100 + 120 + h12_sec);
        assert_eq!(insec1, 120 + h12_insec);

        // Advance another 24 hours: all insec1 matures + 24 * ice_hourly harvested (50/50 split)
        let h24 = 24 * ice_hourly;
        let h24_sec = (h24 * REAGENT_SECURED_PERCENTAGE) / 100;
        let h24_insec = h24 - h24_sec;
        let (_, sec2, insec2) =
            advance_skyhook_reagents_in_snap(snap, &ctx.sde, skyhook_id, t0 + 36 * 3_600).unwrap();
        assert_eq!(sec2, sec1 + insec1 + h24_sec);
        assert_eq!(insec2, h24_insec);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anchor_skyhook_rpc_validation_and_deployment() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let (null_sys, planet_id, _expected_reagent, planet_pos) =
        find_null_system_with_reagent_planet(&ctx);
    let ally_id = 99_000_020_i64;

    let (corp_id, item_id, ship_id) = ctx.db.with_mut_snapshot(|snap| {
        let cid = snap.characters[&char_id].corporation_id;
        let corp = snap
            .corporations
            .entry(cid)
            .or_insert_with(|| { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = cid;
                __corp.ceo_id = char_id;
                __corp.alliance_id = Some(ally_id);
                __corp });
        corp.ceo_id = char_id;
        corp.alliance_id = Some(ally_id);
        snap.system_states.entry(null_sys).or_default().solar_system_id = null_sys;
        snap.system_states
            .entry(null_sys)
            .or_default()
            .sov_alliance_id = Some(ally_id);

        // Anchor Sov Hub in null_sys
        snap.next_entity_id += 1;
        let hub_id = snap.next_entity_id;
        snap.structures.insert(
            hub_id,
            UpwellStructureRecord {
                structure_id: hub_id,
                type_id: TYPE_SOVEREIGNTY_HUB,
                owner_corp_id: cid,
                solar_system_id: null_sys,
                name: "System Hub".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                fuel_blocks: 200,
                ..Default::default()
            },
        );

        // Active industrial ship & skyhook item in cargo
        snap.next_entity_id += 1;
        let sid = snap.next_entity_id;
        snap.items.insert(
            sid,
            InventoryItemRecord {
                item_id: sid,
                type_id: 648, // Badger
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
        let sky_item = snap.next_entity_id;
        snap.items.insert(
            sky_item,
            InventoryItemRecord {
                item_id: sky_item,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_id: char_id,
                location_id: sid,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
        (cid, sky_item, sid)
    });

    let sys_handle = ctx.systems.get_or_spawn(null_sys);
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 648,
            position: DVec3::from_array(planet_pos) + DVec3::new(150_000.0, 0.0, 0.0),
            velocity: DVec3::ZERO,
            max_velocity: 200.0,
            inertia: 1.0,
            mass: 1.0e6,
            radius: 50.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut sess = SessionState::new(9450);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    sess.solar_system_id = Some(null_sys);
    sess.ship_id = Some(ship_id);

    let res = handle_anchor_skyhook_rpc(
        &ctx,
        &mut sess,
        &[
            PyRep::Integer(item_id),
            PyRep::Integer(i64::from(planet_id)),
        ],
    )
    .await
    .unwrap();

    let _skyhook_id = res.dict_get("structureID").and_then(PyRep::as_i64).unwrap();
    assert_eq!(
        res.dict_get("typeID").and_then(PyRep::as_i64),
        Some(i64::from(TYPE_ORBITAL_SKYHOOK))
    );

    // Anchoring a second skyhook on the same planet fails
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            item_id,
            InventoryItemRecord {
                item_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_id: char_id,
                location_id: ship_id,
                flag: InventoryFlag::Cargo,
                quantity: 1,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let dup_err = handle_anchor_skyhook_rpc(
        &ctx,
        &mut sess,
        &[
            PyRep::Integer(item_id),
            PyRep::Integer(i64::from(planet_id)),
        ],
    )
    .await
    .unwrap_err();
    assert_eq!(dup_err.code, "InvalidState");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skyhook_weapon_damage_silo_link_theft_and_owner_extraction() {
    let ctx = test_ctx();
    let char_id = 90_000_001_i64;
    let thief_id = 90_000_002_i64;
    let sys_id = 30_000_142_u32;
    let skyhook_id = 1_070_000_050_i64;
    let owner_ship = 1_070_000_051_i64;
    let thief_ship = 1_070_000_052_i64;
    let now = ctx.now_unix();

    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let cid = snap.characters[&char_id].corporation_id;
        snap.corporations
            .entry(cid)
            .or_insert_with(|| { let mut __corp = eve_db::CorporationRecord::default();
                __corp.corporation_id = cid;
                __corp.ceo_id = char_id;
                __corp.name = "SkyhookOwnerCorp".into();
                __corp.ticker = "SKOC".into();
                __corp })
            .ceo_id = char_id;
        let mut thief = snap.characters[&char_id].clone();
        thief.character_id = thief_id;
        thief.user_id = 2;
        thief.corporation_id = cid + 1;
        snap.characters.insert(thief_id, thief);

        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: cid,
                solar_system_id: sys_id,
                name: "Target Skyhook".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                shield_hp: SKYHOOK_BASE_SHIELD_HP,
                ..Default::default()
            },
        );
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(skyhook_id, (TYPE_MAGMATIC_GAS, 100, 80, now));
        snap.sov_runtime.skyhook_last_harvest_unix.insert(skyhook_id, now);
        snap.sov_runtime
            .skyhook_theft_windows
            .insert(skyhook_id, (now.saturating_sub(60), now + 3_600));

        // Cruiser hulls (620 = Osprey, group 26 Cruiser -> eligible for silo link)
        for sid in [owner_ship, thief_ship] {
            snap.items.insert(
                sid,
                InventoryItemRecord {
                    item_id: sid,
                    type_id: 620,
                    owner_id: if sid == owner_ship { char_id } else { thief_id },
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        cid
    });

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    for sid in [owner_ship, thief_ship] {
        let _ = sys_handle
            .spawn_ball(Ball {
                id: sid,
                type_id: 620,
                position: DVec3::new(3_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 2_500.0,
                inertia: 1.0,
                mass: 1.0e6,
                radius: 100.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            })
            .await;
    }

    let mut thief_sess = SessionState::new(9451);
    thief_sess.character_id = Some(thief_id);
    thief_sess.corporation_id = Some(corp_id + 1);
    thief_sess.solar_system_id = Some(sys_id);
    thief_sess.ship_id = Some(thief_ship);

    // InitiateLink rejected while shield > 10%
    let shield_err = handle_skyhook_component_call(
        &ctx,
        &thief_sess,
        sys_id,
        thief_id,
        thief_ship,
        skyhook_id,
        "linkWithShip",
        "InitiateLink",
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(shield_err.code, "InvalidState");

    // Damage shields below 10% (12,250 raw * 0.8 SDE shield resonance = 9,800 effective -> 200 HP remaining)
    let dmg = apply_skyhook_weapon_damage(&ctx, skyhook_id, 12_250.0).unwrap();
    assert_eq!(dmg.dict_get("shieldHP").and_then(PyRep::as_f64), Some(200.0));
    assert_eq!(dmg.dict_get("hackable").and_then(PyRep::as_bool), Some(true));

    // Thief initiates 10-minute silo link
    let link_res = handle_skyhook_component_call(
        &ctx,
        &thief_sess,
        sys_id,
        thief_id,
        thief_ship,
        skyhook_id,
        "linkWithShip",
        "InitiateLink",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(link_res.dict_get("linked").and_then(PyRep::as_bool), Some(true));
    assert!(is_ship_skyhook_linked(&ctx, thief_ship, now));

    // Complete silo link via tick_skyhooks at now + 601
    tick_skyhooks(&ctx, now + SKYHOOK_SILO_LINK_DURATION_SECS + 1).await;
    assert!(!is_ship_skyhook_linked(&ctx, thief_ship, now + 601));
    ctx.db.with_snapshot(|s| {
        let stolen_item = s
            .items
            .values()
            .find(|i| i.owner_id == thief_id && i.type_id == TYPE_MAGMATIC_GAS)
            .expect("stolen reagents placed in thief cargo");
        assert!(stolen_item.quantity >= 80);
    });

    // Owner extracts secured reagents to owner_ship
    let mut owner_sess = SessionState::new(9452);
    owner_sess.user_id = Some(1);
    owner_sess.character_id = Some(char_id);
    owner_sess.corporation_id = Some(corp_id);
    owner_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    owner_sess.solar_system_id = Some(sys_id);
    owner_sess.ship_id = Some(owner_ship);

    let auth = handle_skyhook_component_call(
        &ctx,
        &owner_sess,
        sys_id,
        char_id,
        owner_ship,
        skyhook_id,
        "orbitalSkyhook",
        "is_character_authorised",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(auth, PyRep::Bool(true));

    let ext = handle_skyhook_component_call(
        &ctx,
        &owner_sess,
        sys_id,
        char_id,
        owner_ship,
        skyhook_id,
        "orbitalSkyhook",
        "ExtractReagentsToShip",
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        ext.dict_get("extractedQuantity").and_then(PyRep::as_i64),
        Some(100)
    );
    assert_eq!(
        ext.dict_get("remainingSecureQuantity").and_then(PyRep::as_i64),
        Some(0)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tick_skyhooks_transitions_expired_armor_reinforcement_to_vulnerable() {
    let ctx = ServerContext::new();
    let sys_id = 30_004_001_u32;
    let skyhook_id = 1_090_777_001_i64;
    let now = 1_750_000_000_u64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            skyhook_id,
            eve_db::UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: crate::services::sov_gameplay::TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: 98_000_001,
                solar_system_id: sys_id,
                name: "Reinforced Skyhook".into(),
                position: [0.0, 0.0, 0.0],
                state: "ArmorReinforced".into(),
                reinforced_until_unix: now + 60,
                shield_hp: 0.0,
                armor_hp: 100.0,
                hull_hp: 100.0,
                ..Default::default()
            },
        );
    });

    // Before expiry: remains ArmorReinforced
    tick_skyhooks(&ctx, now + 59).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&skyhook_id].state, "ArmorReinforced");
    });

    // At expiry: transitions to ArmorVulnerable and clears reinforced_until_unix
    tick_skyhooks(&ctx, now + 60).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&skyhook_id];
        assert_eq!(s.state, "ArmorVulnerable");
        assert_eq!(s.reinforced_until_unix, 0);
    });
}

#[test]
fn skyhook_theft_window_reschedules_every_three_to_four_days() {
    let ctx = ServerContext::new();
    let sys_id = 30_000_142u32;
    let corp_id = 98_000_001i64;
    let skyhook_id = 900_991_101i64;
    let t0 = 1_735_732_800u64;
    let initial_window = (t0, t0 + 7_200);

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Cycle Test Skyhook".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                shield_hp: SKYHOOK_BASE_SHIELD_HP,
                ..Default::default()
            },
        );
        snap.corp_governance.entry(corp_id).or_default().reinforce_hour = 20;
        snap.sov_runtime.skyhook_active.insert(skyhook_id, true);
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(skyhook_id, (TYPE_SUPERIONIC_ICE, 0, 0, t0));
        snap.sov_runtime
            .skyhook_theft_windows
            .insert(skyhook_id, initial_window);
        snap.sov_runtime.skyhook_hackable.insert(skyhook_id, true);

        // Inside active window -> unchanged
        let _ = advance_skyhook_reagents_in_snap(snap, &ctx.sde, skyhook_id, t0 + 3_600);
        assert_eq!(snap.sov_runtime.skyhook_theft_windows[&skyhook_id], initial_window);

        // After 2h window ends -> advances 3..=4 days (72h..=96h) and clears stale hackable flag
        let _ = advance_skyhook_reagents_in_snap(snap, &ctx.sde, skyhook_id, t0 + 7_201);
        let (w2_start, w2_end) = snap.sov_runtime.skyhook_theft_windows[&skyhook_id];
        assert_eq!(w2_end - w2_start, 7_200);
        let delta = w2_start - t0;
        assert!(
            (259_200..=345_600).contains(&delta),
            "theft window cadence must be 3-4 days (72h..=96h), got {delta}s"
        );
        assert!(!snap.sov_runtime.skyhook_hackable[&skyhook_id]);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tick_skyhooks_schedules_missing_theft_window_three_to_four_days_out() {
    let ctx = ServerContext::new();
    let sys_id = 30_000_142u32;
    let corp_id = 98_000_001i64;
    let skyhook_id = 900_991_102i64;
    let t0 = 1_735_732_800u64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "First Tick Skyhook".to_string(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".to_string(),
                shield_hp: SKYHOOK_BASE_SHIELD_HP,
                ..Default::default()
            },
        );
        snap.corp_governance.entry(corp_id).or_default().reinforce_hour = 20;
        snap.sov_runtime.skyhook_active.insert(skyhook_id, true);
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(skyhook_id, (TYPE_SUPERIONIC_ICE, 0, 0, t0));
        // Deliberately omit `skyhook_theft_windows` entry so tick_skyhooks initializes it.
    });

    tick_skyhooks(&ctx, t0).await;

    ctx.db.with_snapshot(|snap| {
        let (start, end) = snap
            .sov_runtime
            .skyhook_theft_windows
            .get(&skyhook_id)
            .copied()
            .expect("first tick must schedule theft window");
        assert_eq!(end - start, 7_200);
        let delta = start.saturating_sub(t0);
        assert!(
            (259_200..=345_600).contains(&delta),
            "first tick must schedule theft window 3-4 days ahead (72h..=96h), got {delta}s"
        );
        assert!(
            !snap
                .sov_runtime
                .skyhook_hackable
                .get(&skyhook_id)
                .copied()
                .unwrap_or(false)
        );
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skyhook_anchor_component_error_guards_and_tick_branches() {
    let ctx = test_ctx();
    let (sys_id, planet_id, rtid, p_pos) = find_null_system_with_reagent_planet(&ctx);
    let char_id = 90_000_001_i64;
    let non_dir_char = 90_000_002_i64;
    let ship_cruiser = 100_888_001_i64;
    let ship_frig = 100_888_002_i64;
    let cruiser_tid = ctx
        .sde
        .types
        .values()
        .find(|t| t.group_id == 26)
        .map(|t| t.type_id)
        .unwrap_or(620);
    let now = ctx.now_unix();

    assert_eq!(planet_reagent_type(11), None);
    assert_eq!(extract_extra_var(Some(&PyRep::Dict(vec![(PyRep::String("planetID".into()), PyRep::Integer(42))])), "planetid"), Some(42));
    assert_eq!(extract_extra_var(Some(&PyRep::keyval([("planetID", PyRep::Integer(7))])), "planetID"), Some(7));
    assert_eq!(extract_extra_var(None, "planetID"), None);

    // Non-finite damage checks
    assert_eq!(apply_skyhook_weapon_damage(&ctx, 1, f64::NAN).unwrap_err().code, "InvalidArgument");
    assert_eq!(apply_skyhook_weapon_damage_typed(&ctx, 1, f64::INFINITY, 0.0, 0.0, 0.0).unwrap_err().code, "InvalidArgument");
    assert_eq!(apply_skyhook_weapon_damage_typed(&ctx, 999_999, 100.0, 0.0, 0.0, 0.0).unwrap_err().code, "NotFound");

    let corp_id = ctx.db.with_mut_snapshot(|snap| {
        let cid = snap.characters[&char_id].corporation_id;
        {
            let c = snap.corporations.entry(cid).or_default();
            c.corporation_id = cid;
            c.ceo_id = char_id;
            c.alliance_id = Some(99_888_001);
        }
        let mut c2 = snap.characters[&char_id].clone();
        c2.character_id = non_dir_char;
        c2.corporation_id = cid;
        snap.characters.insert(non_dir_char, c2);
        snap.system_states.entry(sys_id).or_default().sov_alliance_id = Some(99_888_001);
        snap.items.insert(
            ship_cruiser,
            InventoryItemRecord {
                item_id: ship_cruiser,
                type_id: cruiser_tid,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.items.insert(
            ship_frig,
            InventoryItemRecord {
                item_id: ship_frig,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        cid
    });

    // Anchor RPC error guards: docked, no system, non-nullsec, ship not in space, corp role denied, too far / missing item
    let mut s_docked = SessionState::new(901);
    s_docked.user_id = Some(1);
    s_docked.character_id = Some(char_id);
    s_docked.corporation_id = Some(corp_id);
    s_docked.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    s_docked.station_id = Some(60_003_760);
    assert_eq!(handle_anchor_skyhook_rpc(&ctx, &mut s_docked, &[]).await.unwrap_err().code, "ShipNotInSpace");

    let mut s_nosys = SessionState::new(902);
    s_nosys.user_id = Some(1);
    s_nosys.character_id = Some(char_id);
    assert_eq!(handle_anchor_skyhook_rpc(&ctx, &mut s_nosys, &[]).await.unwrap_err().code, "UnMachoDestination");

    let mut s_hi = SessionState::new(903);
    s_hi.user_id = Some(1);
    s_hi.character_id = Some(char_id);
    s_hi.corporation_id = Some(corp_id);
    s_hi.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    s_hi.solar_system_id = Some(30_000_142);
    s_hi.ship_id = Some(ship_cruiser);
    let (jita_planet, jita_pos) = ctx
        .sde
        .celestials_in_system(30_000_142)
        .into_iter()
        .find(|c| c.group_id == 7)
        .map(|c| (i64::from(c.celestial_id as u32), c.position))
        .unwrap_or((40_000_002, DVec3::ZERO));
    let hi_h = ctx.systems.get_or_spawn(30_000_142);
    let _ = hi_h.spawn_ball(Ball {
        id: ship_cruiser,
        type_id: cruiser_tid,
        position: DVec3::new(jita_pos.x + 5_000.0, jita_pos.y, jita_pos.z),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1.0e7,
        radius: 120.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    assert_eq!(handle_anchor_skyhook_rpc(&ctx, &mut s_hi, &[PyRep::Integer(jita_planet)]).await.unwrap_err().code, "CantAnchor");

    let mut s_ok = SessionState::new(904);
    s_ok.user_id = Some(1);
    s_ok.character_id = Some(char_id);
    s_ok.corporation_id = Some(corp_id);
    s_ok.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    s_ok.solar_system_id = Some(sys_id);
    s_ok.ship_id = Some(ship_cruiser);
    assert_eq!(handle_anchor_skyhook_rpc(&ctx, &mut s_ok, &[PyRep::Integer(i64::from(planet_id))]).await.unwrap_err().code, "ShipNotInSpace");

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle.spawn_ball(Ball {
        id: ship_cruiser,
        type_id: cruiser_tid,
        position: DVec3::new(p_pos[0] + 750_000.0, p_pos[1], p_pos[2]),
        velocity: DVec3::ZERO,
        max_velocity: 300.0,
        inertia: 1.0,
        mass: 1.0e7,
        radius: 120.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;

    let mut s_nondir = s_ok.clone();
    s_nondir.corp_role = 0;
    s_nondir.character_id = Some(non_dir_char);
    assert_eq!(handle_anchor_skyhook_rpc(&ctx, &mut s_nondir, &[]).await.unwrap_err().code, "CantAnchorGantryInsufficientRoles");

    // Ship >500km from planet & anchor point -> CantAnchorItemNotNearPlanet
    assert_eq!(
        handle_anchor_skyhook_rpc(&ctx, &mut s_ok, &[PyRep::Integer(i64::from(planet_id))]).await.unwrap_err().code,
        "CantAnchorItemNotNearPlanet"
    );

    // Move ship close to planet, no item in cargo -> MissingSkyhookItem
    let _ = sys_handle.remove_ball(ship_cruiser).await;
    let _ = sys_handle.spawn_ball(Ball {
        id: ship_cruiser,
        type_id: cruiser_tid,
        position: DVec3::new(p_pos[0] + 5_000.0, p_pos[1], p_pos[2]),
        velocity: DVec3::ZERO,
        max_velocity: 1_500.0,
        inertia: 1.0,
        mass: 1.0e7,
        radius: 120.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    assert_eq!(
        handle_anchor_skyhook_rpc(&ctx, &mut s_ok, &[PyRep::Integer(i64::from(TYPE_ORBITAL_SKYHOOK)), PyRep::Integer(i64::from(planet_id))]).await.unwrap_err().code,
        "NotFound"
    );

    // Skyhook component errors + damage state transitions + tick_skyhooks window rollover & broken/completed link
    let sh_id = 1_089_000_001_i64;
    let sh_dead = 1_089_000_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(sh_id, UpwellStructureRecord {
            structure_id: sh_id,
            type_id: TYPE_ORBITAL_SKYHOOK,
            owner_corp_id: corp_id,
            solar_system_id: sys_id,
            name: "Edge Skyhook".into(),
            position: p_pos,
            state: "ShieldVulnerable".into(),
            shield_hp: SKYHOOK_BASE_SHIELD_HP,
            armor_hp: SKYHOOK_BASE_SHIELD_HP,
            hull_hp: SKYHOOK_BASE_SHIELD_HP,
            ..Default::default()
        });
        snap.structures.insert(sh_dead, UpwellStructureRecord {
            structure_id: sh_dead,
            type_id: TYPE_ORBITAL_SKYHOOK,
            owner_corp_id: corp_id,
            solar_system_id: sys_id,
            name: "Dead Skyhook".into(),
            position: p_pos,
            state: "Destroyed".into(),
            ..Default::default()
        });
        snap.sov_runtime.skyhook_planets.insert(sh_id, i64::from(planet_id));
        snap.sov_runtime.skyhook_active.insert(sh_id, false);
        snap.sov_runtime.skyhook_reagent_bays.insert(sh_id, (rtid, 0, 200, now.saturating_sub(100)));
        snap.sov_runtime.skyhook_theft_windows.insert(sh_id, (now.saturating_sub(20_000), now.saturating_sub(10_000)));
    });

    assert_eq!(apply_skyhook_weapon_damage(&ctx, sh_dead, 100.0).unwrap_err().code, "InvalidState");
    // Ship with item in cargo on already-hosted planet -> InvalidState
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(888_111, InventoryItemRecord {
            item_id: 888_111,
            type_id: TYPE_ORBITAL_SKYHOOK,
            owner_id: char_id,
            location_id: ship_cruiser,
            flag: InventoryFlag::Cargo,
            quantity: 1,
            ..Default::default()
        });
    });
    assert_eq!(
        handle_anchor_skyhook_rpc(&ctx, &mut s_ok, &[PyRep::Integer(888_111), PyRep::Integer(i64::from(planet_id))]).await.unwrap_err().code,
        "InvalidState"
    );

    // Component guards: ShipNotInSpace, NotFound, InvalidState, TargetNotWithinRangeGeneric, InvalidArgument, InvalidState, CannotExtractPermissionDenied, NotSupported
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, 999_777, sh_id, "orbitalSkyhook", "is_character_authorised", &[]).await.unwrap_err().code, "ShipNotInSpace");
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_cruiser, 999_666, "orbitalSkyhook", "is_character_authorised", &[]).await.unwrap_err().code, "NotFound");
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id + 1, char_id, ship_cruiser, sh_id, "orbitalSkyhook", "is_character_authorised", &[]).await.unwrap_err().code, "ShipNotInSpace");

    // Move ship_cruiser within 1 km of skyhook at p_pos; keep ship_frig far for OutOfSkyhookLinkRange then move close for IneligibleShipForSkyhookLink
    let _ = sys_handle.remove_ball(ship_cruiser).await;
    let _ = sys_handle.spawn_ball(Ball {
        id: ship_cruiser,
        type_id: cruiser_tid,
        position: DVec3::new(p_pos[0] + 1_000.0, p_pos[1], p_pos[2]),
        velocity: DVec3::ZERO,
        max_velocity: 1_500.0,
        inertia: 1.0,
        mass: 1.0e7,
        radius: 120.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    let _ = sys_handle.spawn_ball(Ball {
        id: ship_frig,
        type_id: 587,
        position: DVec3::new(p_pos[0] + 50_000.0, p_pos[1], p_pos[2]),
        velocity: DVec3::ZERO,
        max_velocity: 400.0,
        inertia: 1.0,
        mass: 1.0e6,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_frig, sh_id, "linkWithShip", "InitiateLink", &[]).await.unwrap_err().code, "TargetNotWithinRangeGeneric");

    let _ = sys_handle.remove_ball(ship_frig).await;
    let _ = sys_handle.spawn_ball(Ball {
        id: ship_frig,
        type_id: 587,
        position: DVec3::new(p_pos[0] + 1_000.0, p_pos[1], p_pos[2]),
        velocity: DVec3::ZERO,
        max_velocity: 400.0,
        inertia: 1.0,
        mass: 1.0e6,
        radius: 40.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }).await;
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_frig, sh_id, "linkWithShip", "InitiateLink", &[]).await.unwrap_err().code, "InvalidArgument");

    ctx.db.with_mut_snapshot(|snap| { snap.structures.get_mut(&sh_id).unwrap().shield_hp = 5_000_000.0; });
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_cruiser, sh_id, "linkWithShip", "InitiateLink", &[]).await.unwrap_err().code, "InvalidState");

    ctx.db.with_mut_snapshot(|snap| { snap.structures.get_mut(&sh_id).unwrap().shield_hp = 0.0; });
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_cruiser, sh_id, "linkWithShip", "InitiateLink", &[]).await.unwrap_err().code, "InvalidState");

    ctx.db.with_mut_snapshot(|snap| { snap.sov_runtime.skyhook_theft_windows.insert(sh_id, (now - 10, now + 3_600)); });
    assert_eq!(handle_skyhook_component_call(&ctx, &s_nondir, sys_id, non_dir_char, ship_cruiser, sh_id, "orbitalSkyhook", "ExtractReagentsToShip", &[]).await.unwrap_err().code, "CannotExtractPermissionDenied");
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_cruiser, sh_id, "orbitalSkyhook", "ExtractReagentsToShip", &[]).await.unwrap_err().code, "InvalidState");
    assert_eq!(handle_skyhook_component_call(&ctx, &s_ok, sys_id, char_id, ship_cruiser, sh_id, "orbitalSkyhook", "unknownMethod", &[]).await.unwrap_err().code, "NotSupported");

    // Deplete shield outside window -> ArmorReinforced -> StructureInvulnerable on subsequent hit
    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.skyhook_theft_windows.insert(sh_id, (now + 10_000, now + 17_200));
        snap.structures.get_mut(&sh_id).unwrap().shield_hp = 500.0;
    });
    let reinforced = apply_skyhook_weapon_damage(&ctx, sh_id, 5_000.0).unwrap();
    assert_eq!(reinforced.dict_get("state").and_then(PyRep::as_str), Some("ArmorReinforced"));
    assert_eq!(apply_skyhook_weapon_damage(&ctx, sh_id, 500.0).unwrap_err().code, "SovStructureReinforcedCantPerformOperation");

    // tick_skyhooks: expired window rolls forward, dead link removed, broken link (cloaked) restored, completed link drops jetcan!
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.get_mut(&sh_id).unwrap().state = "ShieldVulnerable".into();
        snap.structures.get_mut(&sh_id).unwrap().shield_hp = 500.0;
        snap.sov_runtime.skyhook_theft_windows.insert(sh_id, (now.saturating_sub(400_000), now.saturating_sub(392_800)));
        snap.sov_runtime.skyhook_silo_links.insert(sh_dead, (char_id, ship_cruiser, now + 60, 1_500.0));
        snap.sov_runtime.skyhook_silo_links.insert(sh_id, (char_id, ship_cruiser, now + 100, 1_500.0));
    });
    let _ = sys_handle.set_combat_state(ship_cruiser, eve_destiny::CombatState { is_cloaked: true, ..Default::default() }).await;
    tick_skyhooks(&ctx, now + 10).await;
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.sov_runtime.skyhook_silo_links.contains_key(&sh_id));
        assert!(!snap.sov_runtime.skyhook_silo_links.contains_key(&sh_dead));
        assert!(snap.sov_runtime.skyhook_theft_windows[&sh_id].1 > now + 10);
    });

    // Active in-progress link clamps ship max velocity during tick_skyhooks
    let _ = sys_handle.set_ball_max_velocity(ship_cruiser, 1_500.0).await;
    let _ = sys_handle.set_combat_state(ship_cruiser, eve_destiny::CombatState { is_cloaked: false, ..Default::default() }).await;
    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.skyhook_silo_links.insert(sh_id, (char_id, ship_cruiser, now + 100, 1_500.0));
        snap.sov_runtime.skyhook_theft_windows.insert(sh_id, (now, now + 7_200));
    });
    tick_skyhooks(&ctx, now + 10).await;
    let capped_vel = sys_handle.get_ball_snapshot(ship_cruiser).await.unwrap().unwrap().1.max_velocity;
    assert!(capped_vel <= SKYHOOK_SILO_LINK_MAX_SPEED_MS + 1e-6);

    // Uncloak & complete link -> spawns loot container
    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.skyhook_silo_links.insert(sh_id, (char_id, ship_cruiser, now + 5, 1_500.0));
    });
    tick_skyhooks(&ctx, now + 10).await;
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.sov_runtime.skyhook_silo_links.contains_key(&sh_id));
        assert_eq!(snap.sov_runtime.skyhook_reagent_bays[&sh_id].2, 0);
    });

    // Theft window fallback to skyhook_hackable flag, plus missing reagent bay on ExtractSecuredReagents
    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.skyhook_silo_links.remove(&sh_id);
        snap.sov_runtime.skyhook_theft_windows.remove(&sh_id);
        snap.sov_runtime.skyhook_hackable.insert(sh_id, true);
        if let Some(st) = snap.structures.get_mut(&sh_id) {
            st.shield_hp = 500.0;
        }
        snap.sov_runtime.skyhook_reagent_bays.insert(sh_id, (81143, 100, 50, now));
    });
    let _ = sys_handle.set_ball_position(ship_cruiser, DVec3::new(p_pos[0] + 1_000.0, p_pos[1], p_pos[2])).await;
    let sess_dir = s_ok.clone();
    assert!(handle_skyhook_component_call(&ctx, &sess_dir, sys_id, char_id, ship_cruiser, sh_id, "linkWithShip", "InitiateLink", &[]).await.is_ok());

    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.skyhook_reagent_bays.remove(&sh_id);
    });
    assert_eq!(
        handle_skyhook_component_call(&ctx, &sess_dir, sys_id, char_id, ship_cruiser, sh_id, "orbitalSkyhook", "ExtractReagentsToShip", &[])
            .await
            .unwrap_err()
            .code,
        "NotFound"
    );
}

#[tokio::test]
async fn next_skyhook_theft_window_and_tick_boundaries_are_exact() {
    // 1. Direct formula & boundary verification on `next_skyhook_theft_window` and `advance_skyhook_theft_window_in_snap`
    let now = 86_400 * 10 + 18 * 3_600; // Day 10, 18:00 UTC
    for sid in 1_i64..=10 {
        for rh in [None, Some(20_u8), Some(30_u8)] {
            let (s, e) = next_skyhook_theft_window(sid, now, rh, now);
            assert_eq!(e - s, 7_200);
            assert!((259_200..=345_600).contains(&s.saturating_sub(now)));
            // Verify exact boundary when `prev_start + 7_200 == now_unix`: loop advances one more cycle so `next_end > now_unix`
            let (s_catchup, e_catchup) = next_skyhook_theft_window(sid, s, rh, s + 7_200);
            assert!(s_catchup > s + 7_200 && e_catchup == s_catchup + 7_200);
        }
    }

    // 2. Exact boundary verification on `tick_skyhooks`:
    //    - `reinforced_until_unix == 0` stays `ArmorReinforced`
    //    - `now == rf_until - 1` stays `ArmorReinforced`
    //    - `now == rf_until` transitions to `ArmorVulnerable` and resets `reinforced_until_unix = 0`
    //    - `now == w_start` (with low shield_hp) sets `skyhook_hackable = true`
    //    - `now == w_end - 1` keeps `skyhook_hackable = true`
    //    - `now == w_end` sets `skyhook_hackable = false` and reschedules window
    let ctx = ServerContext::new();
    let sh_rf0 = 1_900_000_201i64;
    let sh_rf = 1_900_000_202i64;
    let rf_until = 200_000u64;
    let w_start = 300_000u64;
    let w_end = 307_200u64;

    ctx.db.with_mut_snapshot(|snap| {
        for (id, rf) in [(sh_rf0, 0u64), (sh_rf, rf_until)] {
            snap.structures.insert(
                id,
                UpwellStructureRecord {
                    structure_id: id,
                    type_id: TYPE_ORBITAL_SKYHOOK,
                    owner_corp_id: 98_000_001,
                    solar_system_id: 30_004_759,
                    name: format!("Boundary Skyhook {id}"),
                    state: "ArmorReinforced".to_string(),
                    reinforced_until_unix: rf,
                    shield_hp: SKYHOOK_BASE_SHIELD_HP * 0.05,
                    ..Default::default()
                },
            );
            snap.sov_runtime.skyhook_active.insert(id, true);
            snap.sov_runtime
                .skyhook_theft_windows
                .insert(id, (w_start, w_end));
        }
    });

    // At rf_until - 1: neither transitions
    tick_skyhooks(&ctx, rf_until - 1).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_rf0].state, "ArmorReinforced");
        assert_eq!(snap.structures[&sh_rf].state, "ArmorReinforced");
    });

    // At exact rf_until: sh_rf transitions to ArmorVulnerable, sh_rf0 (reinforced_until_unix == 0) remains ArmorReinforced
    tick_skyhooks(&ctx, rf_until).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_rf0].state, "ArmorReinforced");
        assert_eq!(snap.structures[&sh_rf].state, "ArmorVulnerable");
        assert_eq!(snap.structures[&sh_rf].reinforced_until_unix, 0);
    });

    // At w_start - 1: not hackable
    tick_skyhooks(&ctx, w_start - 1).await;
    assert!(!ctx.db.with_snapshot(|s| *s.sov_runtime.skyhook_hackable.get(&sh_rf).unwrap_or(&false)));

    // At exact w_start: hackable = true
    tick_skyhooks(&ctx, w_start).await;
    assert!(ctx.db.with_snapshot(|s| s.sov_runtime.skyhook_hackable[&sh_rf]));

    // At w_end - 1: still hackable = true
    tick_skyhooks(&ctx, w_end - 1).await;
    assert!(ctx.db.with_snapshot(|s| s.sov_runtime.skyhook_hackable[&sh_rf]));

    // At exact w_end: hackable = false and theft window rescheduled past w_end
    tick_skyhooks(&ctx, w_end).await;
    ctx.db.with_snapshot(|s| {
        assert!(!s.sov_runtime.skyhook_hackable[&sh_rf]);
        let (new_s, new_e) = s.sov_runtime.skyhook_theft_windows[&sh_rf];
        assert!(new_s > w_end);
        assert_eq!(new_e - new_s, 7_200);
    });
}

fn find_null_system_with_ice_planet(ctx: &ServerContext) -> (u32, i64, u64) {
    ctx.sde
        .solar_systems
        .keys()
        .filter(|&&sid| crate::services::sov_gameplay::is_claimable_nullsec_system(&ctx.sde, sid))
        .flat_map(|&sid| {
            ctx.sde
                .celestials_in_system_slice(sid)
                .iter()
                .filter(|p| p.group_id == 7 && p.type_id == 12)
                .map(move |p| {
                    (
                        sid,
                        p.celestial_id,
                        crate::services::quasar_sov_skyhook::planet_hourly_reagent_yield_for_planet(
                            p.type_id, p.radius,
                        ),
                    )
                })
        })
        .min_by_key(|&(sid, cid, _)| (sid, cid))
        .expect("nullsec ice planet")
}

#[test]
fn reagent_bay_capacity_cap_and_bidirectional_overflow_spill() {
    let ctx = test_ctx();
    let (ice_sys, ice_planet_id, ice_hourly) = find_null_system_with_ice_planet(&ctx);
    let t0 = 1_750_000_000_u64;
    let sh_sec_full = 1_070_900_001_i64;
    let sh_insec_full = 1_070_900_002_i64;
    let sh_both_full = 1_070_900_003_i64;
    let h10 = 10 * ice_hourly;

    ctx.db.with_mut_snapshot(|snap| {
        for sh in [sh_sec_full, sh_insec_full, sh_both_full] {
            snap.structures.insert(
                sh,
                UpwellStructureRecord {
                    structure_id: sh,
                    solar_system_id: ice_sys,
                    type_id: TYPE_ORBITAL_SKYHOOK,
                    state: "ShieldVulnerable".into(),
                    ..Default::default()
                },
            );
            snap.sov_runtime.skyhook_planets.insert(sh, ice_planet_id);
        }

        // Case 1: secure full (25_000) -> harvest & maturation spill into insecure bay.
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(sh_sec_full, (TYPE_SUPERIONIC_ICE, SKYHOOK_REAGENT_BAY_CAPACITY, 100, t0));
        snap.sov_runtime.skyhook_last_harvest_unix.insert(sh_sec_full, t0);
        let (_, sec1, insec1) =
            advance_skyhook_reagents_in_snap(snap, &ctx.sde, sh_sec_full, t0 + 10 * 3_600).unwrap();
        assert_eq!(sec1, SKYHOOK_REAGENT_BAY_CAPACITY);
        assert_eq!(insec1, 100 + h10);

        // Case 2: insecure near full (24_900), secure at 20_000 with 1s elapsed & 10h due harvest
        // -> 0 matured, excess insecure harvest (> 100 room) spills back into secure bay.
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(sh_insec_full, (TYPE_SUPERIONIC_ICE, 20_000, 24_900, t0));
        snap.sov_runtime
            .skyhook_last_harvest_unix
            .insert(sh_insec_full, t0 - 10 * 3_600 + 1);
        let (_, sec2, insec2) =
            advance_skyhook_reagents_in_snap(snap, &ctx.sde, sh_insec_full, t0 + 1).unwrap();
        assert_eq!(sec2, 20_000 + h10 - 100);
        assert_eq!(insec2, SKYHOOK_REAGENT_BAY_CAPACITY);

        // Case 3: both full -> strictly capped at 25_000 / 25_000 regardless of elapsed harvest.
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(sh_both_full, (TYPE_SUPERIONIC_ICE, SKYHOOK_REAGENT_BAY_CAPACITY, SKYHOOK_REAGENT_BAY_CAPACITY, t0));
        snap.sov_runtime.skyhook_last_harvest_unix.insert(sh_both_full, t0);
        let (_, sec3, insec3) =
            advance_skyhook_reagents_in_snap(snap, &ctx.sde, sh_both_full, t0 + 10 * 3_600).unwrap();
        assert_eq!((sec3, insec3), (SKYHOOK_REAGENT_BAY_CAPACITY, SKYHOOK_REAGENT_BAY_CAPACITY));
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn skyhook_zero_shield_during_theft_window_reinforces_after_window_and_repairs_when_unattacked() {
    use crate::services::station_structure::structure_lifecycle::{
        REPAIR_HULL_SECS, REPAIR_SHIELD_ARMOR_SECS,
    };
    use eve_db::CharacterRecord;
    use eve_destiny::{Ball, CombatState, MovementMode};
    use glam::DVec3;

    let ctx = test_ctx();
    let (sys_id, planet_id, _) = find_null_system_with_ice_planet(&ctx);
    let corp_id = 98_444_001_i64;
    let attacker_id = 90_444_001_i64;
    let attacker_ship = 90_444_002_i64;
    let sh_a = 1_075_000_001_i64;
    let sh_b = 1_075_000_002_i64;
    let sh_c = 1_075_000_003_i64;
    let t0 = ctx.now_unix();

    let sys_h = ctx.systems.get_or_spawn(sys_id);
    for sh_id in [sh_a, sh_b, sh_c] {
        let _ = sys_h
            .spawn_ball(Ball {
                id: sh_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                position: DVec3::ZERO,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 0.0,
                mass: 1.0e8,
                radius: 500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            })
            .await;
    }

    // Sub-scenario A: zeroed shields inside open theft window -> post-window hit must enter
    // ArmorReinforced instead of staying permanently invulnerable -> exits -> HullVulnerable -> Destroyed.
    ctx.db.with_mut_snapshot(|snap| {
        snap.characters.insert(
            attacker_id,
            CharacterRecord {
                character_id: attacker_id,
                name: "SkyhookRaider".into(),
                corporation_id: 98_444_002,
                solar_system_id: sys_id,
                active_ship_id: attacker_ship,
                ..Default::default()
            },
        );
        snap.structures.insert(
            sh_a,
            UpwellStructureRecord {
                structure_id: sh_a,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Theft Window Skyhook".into(),
                state: "ShieldVulnerable".into(),
                shield_hp: SKYHOOK_BASE_SHIELD_HP,
                armor_hp: SKYHOOK_BASE_ARMOR_HP,
                hull_hp: SKYHOOK_BASE_HULL_HP,
                ..Default::default()
            },
        );
        snap.sov_runtime.skyhook_planets.insert(sh_a, planet_id);
        snap.sov_runtime.skyhook_active.insert(sh_a, true);
        snap.sov_runtime
            .skyhook_theft_windows
            .insert(sh_a, (t0, t0 + 3_600));
    });

    // Hit inside open window zeroes shield without entering ArmorReinforced.
    ctx.advance_secs(3_500);
    apply_skyhook_weapon_damage_with_attacker(&ctx, sh_a, 50_000.0, 50_000.0, 50_000.0, 50_000.0, attacker_id)
        .expect("shield hit during theft window");
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&sh_a];
        assert_eq!(s.state, "ShieldVulnerable");
        assert_eq!(s.shield_hp, 0.0);
        assert_eq!(s.armor_hp, SKYHOOK_BASE_ARMOR_HP);
        assert_eq!(s.reinforced_until_unix, 0);
        assert_eq!(s.last_damage_unix, t0 + 3_500);
    });

    // Second hit STILL inside open window while shield_hp == 0.0 leaves it ShieldVulnerable.
    ctx.advance_secs(30);
    apply_skyhook_weapon_damage_with_attacker(&ctx, sh_a, 50_000.0, 50_000.0, 50_000.0, 50_000.0, attacker_id)
        .expect("repeat zero-shield hit during open theft window");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_a].state, "ShieldVulnerable");
        assert_eq!(snap.structures[&sh_a].shield_hp, 0.0);
    });

    // Theft window closes at t0 + 3_600 (only 71s after last hit < 900s repair threshold).
    ctx.advance_secs(71);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    // Attacking post-window when shield_hp == 0.0 MUST enter ArmorReinforced (never stuck invulnerable!).
    apply_skyhook_weapon_damage_with_attacker(&ctx, sh_a, 50_000.0, 50_000.0, 50_000.0, 50_000.0, attacker_id)
        .expect("post-window hit on zero-shield skyhook transitions to ArmorReinforced");
    let reinf_until = ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&sh_a];
        assert_eq!(s.state, "ArmorReinforced");
        assert!(s.reinforced_until_unix > ctx.now_unix());
        s.reinforced_until_unix
    });

    // Negative guard: hits during ArmorReinforced are rejected and do not damage armor/hull.
    let err = apply_skyhook_weapon_damage_with_attacker(&ctx, sh_a, 50_000.0, 0.0, 0.0, 0.0, attacker_id)
        .unwrap_err();
    assert_eq!(err.code, "SovStructureReinforcedCantPerformOperation");

    // Advance past reinforcement expiry -> tick_skyhooks exits to ArmorVulnerable with bumped last_damage_unix.
    ctx.advance_secs(reinf_until - ctx.now_unix() + 1);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&sh_a];
        assert_eq!(s.state, "ArmorVulnerable");
        assert_eq!(s.reinforced_until_unix, 0);
        assert!(s.last_damage_unix >= reinf_until);
    });

    // Deplete armor -> HullVulnerable, then deplete hull -> Destroyed.
    apply_skyhook_weapon_damage_with_attacker(&ctx, sh_a, 50_000.0, 50_000.0, 50_000.0, 50_000.0, attacker_id)
        .expect("deplete armor -> HullVulnerable");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_a].state, "HullVulnerable");
        assert_eq!(snap.structures[&sh_a].armor_hp, 0.0);
    });
    apply_skyhook_weapon_damage_with_attacker(&ctx, sh_a, 50_000.0, 50_000.0, 50_000.0, 50_000.0, attacker_id)
        .expect("deplete hull -> Destroyed");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_a].state, "Destroyed");
        assert_eq!(snap.structures[&sh_a].hull_hp, 0.0);
    });

    // Sub-scenario B: unattacked Skyhook skips repair during open theft window / active silo link,
    // then repairs shield/armor after REPAIR_SHIELD_ARMOR_SECS (900s).
    let t_b = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            sh_b,
            UpwellStructureRecord {
                structure_id: sh_b,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Unattacked Repair Skyhook".into(),
                state: "ShieldVulnerable".into(),
                shield_hp: 0.0,
                armor_hp: SKYHOOK_BASE_ARMOR_HP,
                hull_hp: SKYHOOK_BASE_HULL_HP,
                last_damage_unix: t_b,
                ..Default::default()
            },
        );
        snap.sov_runtime.skyhook_planets.insert(sh_b, planet_id);
        snap.sov_runtime.skyhook_active.insert(sh_b, true);
        snap.sov_runtime
            .skyhook_theft_windows
            .insert(sh_b, (t_b, t_b + 3_600));
    });

    // Still inside open theft window after 900s -> must NOT auto-repair.
    ctx.advance_secs(REPAIR_SHIELD_ARMOR_SECS);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_b].shield_hp, 0.0);
        assert_eq!(snap.structures[&sh_b].last_damage_unix, t_b);
    });

    // Window closes at t_b + 3_600 -> unattacked >= 900s outside window -> repairs back to full shield.
    ctx.advance_secs(3_600 - REPAIR_SHIELD_ARMOR_SECS);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&sh_b];
        assert_eq!(s.state, "ShieldVulnerable");
        assert_eq!(s.shield_hp, SKYHOOK_BASE_SHIELD_HP);
        assert_eq!(s.last_damage_unix, 0);
    });

    // Active silo link blocks repair at +900s; once link expires, repairs at +1_200s.
    let t_dmg = ctx.now_unix();
    apply_skyhook_weapon_damage_with_attacker(&ctx, sh_b, 500.0, 500.0, 500.0, 500.0, attacker_id)
        .expect("partial shield hit");
    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime
            .skyhook_silo_links
            .insert(sh_b, (attacker_ship, attacker_id, t_dmg + 1_200, 100.0));
    });
    ctx.advance_secs(REPAIR_SHIELD_ARMOR_SECS);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        assert!(snap.structures[&sh_b].shield_hp < SKYHOOK_BASE_SHIELD_HP);
    });
    ctx.advance_secs(300);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.structures[&sh_b].shield_hp, SKYHOOK_BASE_SHIELD_HP);
        assert_eq!(snap.structures[&sh_b].last_damage_unix, 0);
    });

    // Sub-scenario C: HullVulnerable requires REPAIR_HULL_SECS (1_800s), does NOT repair at 900s,
    // and syncs repaired shield/armor/hull HP into bp.combat_states.
    let t_c = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            sh_c,
            UpwellStructureRecord {
                structure_id: sh_c,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: corp_id,
                solar_system_id: sys_id,
                name: "Hull Repair Skyhook".into(),
                state: "HullVulnerable".into(),
                shield_hp: 0.0,
                armor_hp: 0.0,
                hull_hp: 4_000.0,
                last_damage_unix: t_c,
                ..Default::default()
            },
        );
        snap.sov_runtime.skyhook_planets.insert(sh_c, planet_id);
        snap.sov_runtime.skyhook_active.insert(sh_c, true);
        snap.sov_runtime
            .skyhook_theft_windows
            .insert(sh_c, (t_c + 5_000, t_c + 12_200));
    });
    sys_h
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.insert(
                sh_c,
                CombatState {
                    shield_hp: 0.0,
                    max_shield_hp: SKYHOOK_BASE_SHIELD_HP,
                    armor_hp: 0.0,
                    max_armor_hp: SKYHOOK_BASE_ARMOR_HP,
                    structure_hp: 4_000.0,
                    max_structure_hp: SKYHOOK_BASE_HULL_HP,
                    ..Default::default()
                },
            );
        })
        .await;

    ctx.advance_secs(REPAIR_SHIELD_ARMOR_SECS);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&sh_c];
        assert_eq!(s.state, "HullVulnerable");
        assert_eq!(s.hull_hp, 4_000.0);
    });

    ctx.advance_secs(REPAIR_HULL_SECS - REPAIR_SHIELD_ARMOR_SECS);
    tick_skyhooks(&ctx, ctx.now_unix()).await;
    ctx.db.with_snapshot(|snap| {
        let s = &snap.structures[&sh_c];
        assert_eq!(s.state, "ShieldVulnerable");
        assert_eq!(s.shield_hp, SKYHOOK_BASE_SHIELD_HP);
        assert_eq!(s.armor_hp, SKYHOOK_BASE_ARMOR_HP);
        assert_eq!(s.hull_hp, SKYHOOK_BASE_HULL_HP);
        assert_eq!(s.last_damage_unix, 0);
    });
    let (shield_hp, armor_hp, structure_hp) = sys_h
        .test_with_ballpark_async(move |bp| {
            let cs = &bp.combat_states[&sh_c];
            (cs.shield_hp, cs.armor_hp, cs.structure_hp)
        })
        .await;
    assert_eq!(shield_hp, SKYHOOK_BASE_SHIELD_HP);
    assert_eq!(armor_hp, SKYHOOK_BASE_ARMOR_HP);
    assert_eq!(structure_hp, SKYHOOK_BASE_HULL_HP);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sov_gameplay_skyhook_rejections_populate_v24_typed_client_errors() {
    use eve_proto::{BridgeRpcError, UserErrorKey, V24ClientErrorCatalogue};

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

    let (sys_id, planet_id, _rtid, p_pos) = find_null_system_with_reagent_planet(&ctx);
    let char_id = 91_810_001_i64;
    let ceo_id = 91_810_002_i64;
    let corp_id = 98_810_001_i64;
    let other_corp_id = 98_810_002_i64;
    let ship_id = 1_098_810_001_i64;
    let skyhook_id = 1_098_810_010_i64;

    ctx.db.with_mut_snapshot(|snap| {
        for (cid, co) in [(char_id, corp_id), (ceo_id, corp_id)] {
            snap.characters.insert(
                cid,
                eve_db::CharacterRecord {
                    character_id: cid,
                    user_id: cid as u64,
                    name: format!("Skyhook Tester {cid}"),
                    corporation_id: co,
                    solar_system_id: sys_id,
                    active_ship_id: ship_id,
                    ..Default::default()
                },
            );
        }
        let mut corp = eve_db::CorporationRecord::new(corp_id, "Skyhook Ops", "SKOP", ceo_id);
        corp.members.insert(char_id);
        snap.corporations.insert(corp_id, corp);
        snap.structures.insert(
            skyhook_id,
            UpwellStructureRecord {
                structure_id: skyhook_id,
                type_id: TYPE_ORBITAL_SKYHOOK,
                owner_corp_id: other_corp_id,
                solar_system_id: sys_id,
                name: "Hostile Skyhook".into(),
                position: p_pos,
                state: "Online".into(),
                ..Default::default()
            },
        );
    });

    let mut line_sess = SessionState::new(98_201);
    line_sess.user_id = Some(char_id as u64);
    line_sess.character_id = Some(char_id);
    line_sess.corporation_id = Some(corp_id);
    line_sess.solar_system_id = Some(sys_id);
    line_sess.ship_id = Some(ship_id);

    let role_err = handle_anchor_skyhook_rpc(&ctx, &mut line_sess, &[PyRep::Integer(i64::from(planet_id))])
        .await
        .unwrap_err();
    assert_typed_v24(
        role_err,
        "structureDeployment",
        "Anchor",
        UserErrorKey::CantAnchorGantryInsufficientRoles,
    );

    let sys_handle = ctx.systems.get_or_spawn(sys_id);
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: DVec3::new(p_pos[0] + 1_000_000.0, p_pos[1], p_pos[2]),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1.0e7,
            radius: 120.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;

    let mut dir_sess = SessionState::new(98_202);
    dir_sess.user_id = Some(ceo_id as u64);
    dir_sess.character_id = Some(ceo_id);
    dir_sess.corporation_id = Some(corp_id);
    dir_sess.corp_role = eve_db::corp_roles::ROLE_DIRECTOR;
    dir_sess.solar_system_id = Some(sys_id);
    dir_sess.ship_id = Some(ship_id);

    let far_planet_err = handle_anchor_skyhook_rpc(
        &ctx,
        &mut dir_sess,
        &[PyRep::Integer(i64::from(planet_id))],
    )
    .await
    .unwrap_err();
    assert_typed_v24(
        far_planet_err,
        "structureDeployment",
        "Anchor",
        UserErrorKey::CantAnchorItemNotNearPlanet,
    );

    sys_handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.combat_states.entry(ship_id).or_default().is_cloaked = true;
        })
        .await;
    let cloaked_err = handle_skyhook_component_call(
        &ctx,
        &dir_sess,
        sys_id,
        ceo_id,
        ship_id,
        skyhook_id,
        "orbitalSkyhook",
        "is_character_authorised",
        &[],
    )
    .await
    .unwrap_err();
    assert_typed_v24(
        cloaked_err,
        "beyonce",
        "CallComponentFromClient",
        UserErrorKey::ShipCloaked,
    );

    let _ = sys_handle.remove_ball(ship_id).await;
    let _ = sys_handle
        .spawn_ball(Ball {
            id: ship_id,
            type_id: 621,
            position: DVec3::new(p_pos[0] + 1_000.0, p_pos[1], p_pos[2]),
            velocity: DVec3::ZERO,
            max_velocity: 300.0,
            inertia: 1.0,
            mass: 1.0e7,
            radius: 120.0,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        })
        .await;
    let unauth_extract_err = handle_skyhook_component_call(
        &ctx,
        &dir_sess,
        sys_id,
        ceo_id,
        ship_id,
        skyhook_id,
        "orbitalSkyhook",
        "ExtractReagentsToShip",
        &[],
    )
    .await
    .unwrap_err();
    assert_typed_v24(
        unauth_extract_err,
        "beyonce",
        "CallComponentFromClient",
        UserErrorKey::CannotExtractPermissionDenied,
    );
}

#[test]
fn destroyed_skyhook_cleanup_prunes_all_runtime_maps_and_rpc_non_resurrection() {
    use crate::quasar_gateway::{PublicGatewayRouter, STATUS_NOT_FOUND};
    use eve_db::{corp_roles, WorldRepository};
    use eve_proto::quasar::{
        AuthoritativeContext, DynamicQuasarMessage, DynamicValue, GoogleAny,
        QuasarDescriptorRegistry,
    };

    fn id_msg(field: u32, id: i64) -> DynamicQuasarMessage {
        let mut inner = DynamicQuasarMessage::new("Identifier");
        inner.fields.insert(1, DynamicValue::Int64(id));
        let mut outer = DynamicQuasarMessage::new("Req");
        outer.fields.insert(field, DynamicValue::Message(Box::new(inner)));
        outer
    }

    let ctx_seed = test_ctx();
    let sde = Arc::clone(&ctx_seed.sde);
    let db = Arc::new(WorldRepository::with_demo_seed());
    let descriptors = Arc::new(QuasarDescriptorRegistry::empty_with_builtins());
    let router = PublicGatewayRouter::new(descriptors, Arc::clone(&db), Arc::clone(&sde));
    crate::services::quasar_sov_services::register_handlers(
        &router,
        Arc::clone(&db),
        Arc::clone(&sde),
    );

    let cid = 90_000_001_i64;
    let corp_id = 1_000_009_i64;
    let sys_id = 30_000_142_u32;
    let sh_live = 79_200_001_i64;
    let sh_destroyed = 79_200_002_i64;
    let t0 = 1_850_000_000_u64;

    db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&cid) {
            ch.corporation_id = corp_id;
            ch.solar_system_id = sys_id;
        }
        let corp = snap.corporations.entry(corp_id).or_default();
        corp.corporation_id = corp_id;
        corp.ceo_id = cid;
        corp.members.insert(cid);
        corp.member_roles.insert(cid, corp_roles::ROLE_DIRECTOR);
        for (sh_id, state) in [(sh_live, "ShieldVulnerable"), (sh_destroyed, "Destroyed")] {
            snap.structures.insert(
                sh_id,
                UpwellStructureRecord {
                    structure_id: sh_id,
                    type_id: TYPE_ORBITAL_SKYHOOK,
                    owner_corp_id: corp_id,
                    solar_system_id: sys_id,
                    name: format!("Skyhook {sh_id}"),
                    state: state.into(),
                    ..Default::default()
                },
            );
        }
        snap.sov_runtime.skyhook_planets.insert(sh_live, 40_009_080);
        snap.sov_runtime.skyhook_active.insert(sh_live, true);

        snap.sov_runtime.skyhook_planets.insert(sh_destroyed, 40_009_116);
        snap.sov_runtime.skyhook_active.insert(sh_destroyed, true);
        snap.sov_runtime
            .skyhook_reagent_bays
            .insert(sh_destroyed, (TYPE_MAGMATIC_GAS, 200, 100, t0));
        snap.sov_runtime
            .skyhook_reagents
            .insert(sh_destroyed, (TYPE_MAGMATIC_GAS, 300));
        snap.sov_runtime.skyhook_maturity_rem.insert(sh_destroyed, (100, 50));
        snap.sov_runtime.skyhook_last_harvest_unix.insert(sh_destroyed, t0);
        snap.sov_runtime
            .skyhook_theft_windows
            .insert(sh_destroyed, (t0, t0 + 3_600));
        snap.sov_runtime.skyhook_hackable.insert(sh_destroyed, true);
        snap.sov_runtime
            .skyhook_silo_links
            .insert(sh_destroyed, (cid, 80_000_001, t0 + 600, 250.0));
    });

    let handlers = router.handlers.read().unwrap();
    let dummy_any = GoogleAny::default();
    let auth_ctx = AuthoritativeContext::for_session_at(
        Some(1),
        Some(cid as u32),
        Some(corp_id as u32),
        corp_roles::ROLE_DIRECTOR,
        "tranquility",
        vec![1],
        t0,
    );

    // Cleanup removes all 9 per-skyhook sov_runtime maps and subsequent RPCs do not resurrect them.
    db.with_mut_snapshot(|snap| {
        cleanup_destroyed_skyhook_in_snap(snap, sh_destroyed);
    });
    for ep in [
        "eve_public.sovereignty.skyhook.api.GetRequest",
        "eve_public.sovereignty.skyhook.api.ActivateRequest",
        "eve_public.sovereignty.skyhook.api.DeactivateRequest",
    ] {
        assert_eq!(
            handlers[ep](&auth_ctx, &dummy_any, &id_msg(1, sh_destroyed))
                .unwrap_err()
                .0,
            STATUS_NOT_FOUND,
        );
    }
    db.with_snapshot(|snap| {
        assert!(!snap.sov_runtime.skyhook_planets.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_active.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_reagent_bays.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_reagents.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_maturity_rem.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_last_harvest_unix.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_theft_windows.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_hackable.contains_key(&sh_destroyed));
        assert!(!snap.sov_runtime.skyhook_silo_links.contains_key(&sh_destroyed));
        assert_eq!(snap.sov_runtime.skyhook_active.get(&sh_live), Some(&true));
    });
}
