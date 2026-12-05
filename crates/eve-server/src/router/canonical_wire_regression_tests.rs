//! Deterministic canonical MachoNet wire regression tests preserved from `#933`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::{UpwellStructureRecord, WorldRepository};
use eve_machonet::SessionState;
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn test_ctx() -> ServerContext {
    if let Some(sde) = SHARED_SDE.get() {
        ServerContext::with_sde_and_repository(
            Arc::clone(sde),
            Arc::new(WorldRepository::with_demo_seed()),
        )
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
    } else {
        let ctx = ServerContext::new();
        let _ = SHARED_SDE.set(Arc::clone(&ctx.sde));
        ctx
    }
}
fn clear_character_missions(snap: &mut eve_db::WorldStateSnapshot, char_id: i64) {
    let mids: Vec<u32> = snap
        .missions
        .iter_by_character(char_id)
        .map(|m| m.template_id)
        .collect();
    for mid in mids {
        snap.missions.remove_by_character_template(char_id, mid);
    }
    snap.missions.remove_history_by_character(char_id);
}

#[tokio::test]
async fn wave2_wave4_normalizer_and_effect_id_helper_edges() {
    let ctx = test_ctx();
    let now0 = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(now0)));

    // 1. fallback_effect_id_for_name & effect_id_for_module_sde: named fallbacks, numeric string, SDE lookup, unknown
    for (name, expected_id) in [
        ("online", 16),
        ("miningLaser", 67),
        ("miningClouds", 2726),
        ("mining", 17),
        ("targetAttack", 10),
        ("projectileFired", 34),
        ("useMissiles", 101),
        ("loPower", 11),
        ("hiPower", 12),
        ("medPower", 13),
        ("superWeapon", 4489),
        ("superWeaponAmarr", 4489),
        ("superWeaponCaldari", 4490),
        ("superWeaponGallente", 4491),
        ("superWeaponMinmatar", 4492),
        ("superWeaponImmobilize", 4489),
        ("superWeaponCone", 6473),
        ("doomsdayConeDOT", 6473),
        ("superWeaponSpatial", 6474),
        ("doomsdayHOG", 6474),
        ("superWeaponMultiPoint", 6201),
        ("doomsdaySlash", 6201),
        ("superWeaponLanceWarmup", 6472),
        ("superWeaponLanceBeam", 6472),
        ("doomsdayBeamDOT", 6472),
        ("doomsdayAOEBalance", 11691),
        ("202", 202),
    ] {
        assert_eq!(
            crate::router::binding_effects::fallback_effect_id_for_name(name),
            Some(expected_id),
            "effect fallback mismatch for {name}"
        );
    }
    assert_eq!(
        crate::router::binding_effects::fallback_effect_id_for_name("unknown_custom_effect_xyz"),
        None
    );
    if let Some(eff) = ctx.sde.effects.values().find(|e| !e.name.is_empty()) {
        assert_eq!(
            crate::router::binding_effects::effect_id_for_module_sde(
                &ctx.sde,
                0,
                Some(eff.name.as_str()),
            ),
            Some(eff.effect_id as i64)
        );
    }

    // 6. agentMgr.DoAction wire normalization: Offered / Accepted / Declined / Quit / Completed
    let char_id = 90_000_001_i64;
    let ag_a = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 2
                && a.division_id == 23
                && a.level == 1
                && a.station_id.is_some()
                && a.solar_system_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .expect("L1 mining station agent in SDE")
        .clone();
    let ag_b = ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 2
                && a.division_id == 24
                && a.level == 1
                && a.station_id.is_some()
                && a.solar_system_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .expect("L1 security station agent in SDE")
        .clone();
    let ag_station = ag_a.station_id.expect("agent station_id");
    let ag_system = ag_a.solar_system_id.expect("agent solar_system_id");
    let (uid, corp_id) = ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = ag_system;
        ch.station_id = Some(ag_station);
        ch.structure_id = None;
        ch.standings.clear();
        let mut id_base = 93_300_500_i64;
        for tid in [28617_u32, 28618, 28619, 28620, 28621, 28622, 28624, 1229, 1227, 20, 1224, 1228, 18, 1230] {
            id_base += 1;
            snap.items.insert(
                id_base,
                eve_db::InventoryItemRecord {
                    item_id: id_base,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: ag_station,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: 1_000,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        (ch.user_id, ch.corporation_id)
    });
    let mut sess = SessionState {
        session_id: 93_301,
        user_id: Some(uid),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(ag_system),
        station_id: Some(ag_station),
        role: eve_machonet::service_roles::ROLE_PLAYER_DEFAULT,
        ..Default::default()
    };
    let kw = HashMap::new();
    let offered = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(2), PyRep::Integer(ag_a.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(RequestMission)");
    let assert_do_action_flags = |rep: &PyRep, exp_comp: bool, exp_decl: bool, exp_quit: bool| {
        let PyRep::Tuple(outer) = rep else { panic!("expected 2-tuple, got {rep:?}") };
        assert_eq!(outer.len(), 2);
        let PyRep::Tuple(left) = &outer[0] else { panic!("expected inner 2-tuple") };
        let PyRep::Tuple(says) = &left[0] else { panic!("expected says tuple") };
        assert!(!says[0].as_str().unwrap_or("").is_empty());
        assert!(says[1].as_i64().is_some());
        assert_eq!(outer[1].dict_get("missionCompleted"), Some(&PyRep::Bool(exp_comp)));
        assert_eq!(outer[1].dict_get("missionDeclined"), Some(&PyRep::Bool(exp_decl)));
        assert_eq!(outer[1].dict_get("missionQuit"), Some(&PyRep::Bool(exp_quit)));
    };
    assert_do_action_flags(&offered, false, false, false);

    let accepted = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(3), PyRep::Integer(ag_a.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(Accept)");
    assert_do_action_flags(&accepted, false, false, false);

    let completed = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(6), PyRep::Integer(ag_a.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(Complete)");
    assert_do_action_flags(&completed, true, false, false);

    ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = ag_b.solar_system_id.unwrap_or(ag_system);
        ch.station_id = ag_b.station_id;
    });
    sess.solar_system_id = ag_b.solar_system_id;
    sess.station_id = ag_b.station_id;
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(2), PyRep::Integer(ag_b.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(RequestMission for Decline)");
    let declined = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(9), PyRep::Integer(ag_b.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(Decline)");
    assert_do_action_flags(&declined, false, true, false);

    ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = ag_b.solar_system_id.unwrap_or(ag_system);
        ch.station_id = ag_b.station_id;
    });
    sess.solar_system_id = ag_b.solar_system_id;
    sess.station_id = ag_b.station_id;
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(2), PyRep::Integer(ag_b.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(RequestMission for Quit)");
    let _ = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(3), PyRep::Integer(ag_b.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(Accept for Quit)");
    let quit = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "DoAction",
            &[PyRep::Integer(11), PyRep::Integer(ag_b.agent_id)],
            &kw,
            None,
        )
        .await
        .expect("agentMgr.DoAction(Quit)");
    assert_do_action_flags(&quit, false, false, true);

    // 7. reprocessingSvc.GetQuotes: duplicate typeID deduplication and outputs -> CRowset
    let jita_station = 60_003_760_i64;
    let ore1 = 93_300_001_i64;
    let ore2 = 93_300_002_i64;
    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = 30_000_142;
        ch.station_id = Some(jita_station);
        for (iid, qty) in [(ore1, 200), (ore2, 100)] {
            snap.items.insert(
                iid,
                eve_db::InventoryItemRecord {
                    item_id: iid,
                    type_id: 1228,
                    owner_id: char_id,
                    location_id: jita_station,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: qty,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        }
    });
    sess.solar_system_id = Some(30_000_142);
    sess.station_id = Some(jita_station);
    let quotes = ctx
        .dispatch_rpc(
            &mut sess,
            "reprocessingSvc",
            None,
            "GetQuotes",
            &[PyRep::List(vec![PyRep::Integer(ore1), PyRep::Integer(ore2)])],
            &kw,
            None,
        )
        .await
        .expect("reprocessingSvc.GetQuotes");
    let PyRep::Tuple(q_parts) = quotes else { panic!("expected 3-tuple, got {quotes:?}") };
    assert_eq!(q_parts.len(), 3);
    assert!(matches!(q_parts[0], PyRep::Real(_)));
    let PyRep::Dict(eff_map) = &q_parts[1] else { panic!("expected eff dict") };
    assert_eq!(eff_map.len(), 3, "None + 25 + deduplicated typeID 1228");
    let PyRep::Dict(q_dict) = &q_parts[2] else { panic!("expected quotes dict") };
    assert_eq!(q_dict.len(), 2);
}

#[tokio::test]
async fn c9_typed_handlers_fleet_sov_corpmgr_emit_canonical_wire_shapes() {
    let ctx = test_ctx();
    let struct_id = 1_055_000_933_i64;
    let (uid, corp_id) = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get(&90_000_001).unwrap();
        let uid = ch.user_id;
        let cid = ch.corporation_id;
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                owner_corp_id: cid,
                type_id: 32458,
                name: "IHub".into(),
                solar_system_id: 30_000_142,
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 1000.0,
                armor_hp: 1000.0,
                hull_hp: 1000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        (uid, cid)
    });
    let fleet_id = 77_000_933_i64;
    ctx.fleet_extras.lock().unwrap().adverts.insert(
        fleet_id,
        crate::router::service_runtime_state::FleetAdvertState {
            fleet_id,
            leader_id: 90_000_001,
            fleet_name: "Roam".into(),
            description: "C9 fleet advert".into(),
            solar_system_id: 30_000_142,
            invite_scope: 0,
            auto_join: true,
            min_standing: -10.0,
            min_security: -10.0,
            allowed_entities: std::collections::HashSet::new(),
            _created_unix: 1_700_000_000,
        },
    );

    let mut sess = SessionState {
        user_id: Some(uid),
        character_id: Some(90_000_001),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        ..Default::default()
    };
    let kw = HashMap::new();

    for method in ["GetAvailableFleetAds", "GetFleetAdsForChar"] {
        let ads_out = ctx
            .dispatch_rpc(
                &mut sess,
                "fleetProxy",
                None,
                method,
                &[],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .unwrap();
        let PyRep::Dict(entries) = ads_out else {
            panic!("expected Dict from {method}");
        };
        let (_, ad_rep) = entries
            .iter()
            .find(|(k, _)| *k == PyRep::Integer(fleet_id))
            .expect("advert present by fleetID");
        assert_eq!(ad_rep.dict_get("fleetName"), Some(&PyRep::String("Roam".into())));
        assert_eq!(ad_rep.dict_get("joinNeedsApproval"), Some(&PyRep::Bool(false)));
        assert_eq!(ad_rep.dict_get("autoJoin"), Some(&PyRep::Bool(true)));
        assert!(ad_rep.dict_get("leader").is_some());
        assert!(ad_rep.dict_get("dateCreated").is_some());
    }

    let sov_local = ctx
        .dispatch_rpc(
            &mut sess,
            "sovMgr",
            None,
            "GetSovStructuresInfoForLocalSolarSystem",
            &[],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .unwrap();
    let PyRep::List(local_items) = sov_local else {
        panic!("expected List from GetSovStructuresInfoForLocalSolarSystem");
    };
    assert!(local_items
        .iter()
        .any(|it| it.dict_get("structureID") == Some(&PyRep::Integer(struct_id))));

    let sov_empty = ctx
        .dispatch_rpc(
            &mut sess,
            "sovMgr",
            None,
            "GetSovStructuresInfoForSolarSystem",
            &[PyRep::Integer(30_000_144)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .unwrap();
    assert_eq!(sov_empty, PyRep::List(Vec::new()));

    for method in ["GetPublicInfo", "GetCorporations"] {
        let corp_row = ctx
            .dispatch_rpc(
                &mut sess,
                "corpmgr",
                None,
                method,
                &[PyRep::Integer(1_000_035)],
                &kw,
                Some("machoNet:26000"),
            )
            .await
            .unwrap();
        assert!(
            matches!(&corp_row, PyRep::Object { type_name, .. } if type_name == "util.Row"),
            "expected util.Row from corpmgr.{method}"
        );
        assert_eq!(
            corp_row.dict_get("corporationID"),
            Some(&PyRep::Integer(1_000_035))
        );
        assert!(corp_row
            .dict_get("ceoID")
            .and_then(PyRep::as_i64)
            .is_some_and(|id| id > 0));
    }
}

#[tokio::test]
async fn agent_mgr_bonus_rewards_wire_timer_and_post_expiry_omission() {
    // End-to-end MachoNet dispatch (`Some("machoNet:26000")`) with pinned virtual clock
    let now0 = 1_800_000_000_u64;
    let base_ctx = test_ctx();
    let mut bonus_sde = (*base_ctx.sde).clone();
    bonus_sde.missions.retain(|&id, _| id == 13_514 || id == 900);
    let ctx = ServerContext::with_sde_and_repository(
        Arc::new(bonus_sde),
        Arc::new(WorldRepository::with_demo_seed()),
    )
    .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
    let clock = Arc::new(eve_db::clock::VirtualServerClock::with_fixed_base(now0));
    ctx.set_clock(clock.clone());
    let char_id = 90_000_001_i64;
    let ag1 = ctx
        .sde
        .agents
        .values()
        .find(|a| a.agent_type_id == 2 && a.division_id == 24 && a.level == 1 && a.solar_system_id.is_some() && a.station_id.is_some())
        .expect("L1 security agent")
        .clone();
    let ag4 = ctx
        .sde
        .agents
        .values()
        .find(|a| a.agent_type_id == 2 && a.division_id == 24 && a.level == 4 && a.solar_system_id.is_some() && a.station_id.is_some())
        .expect("L4 security agent")
        .clone();
    let ag1_sys = ag1.solar_system_id.unwrap();
    let ag1_st = ag1.station_id.unwrap();
    let ag4_sys = ag4.solar_system_id.unwrap();
    let ag4_st = ag4.station_id.unwrap();
    let (uid, corp_id) = ctx.db.with_mut_snapshot(|snap| {
        clear_character_missions(snap, char_id);
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.clone_grade = 2;
        ch.solar_system_id = ag1_sys;
        ch.station_id = Some(ag1_st);
        ch.structure_id = None;
        ch.standings.insert(ag4.agent_id, 6.0);
        ch.standings.insert(ag4.corporation_id, 6.0);
        snap.skills.remove(&char_id);
        (ch.user_id, ch.corporation_id)
    });
    let _ = ctx
        .db
        .acquire_online_lock(uid, 93_401, Some(char_id), false, now0);
    let mut sess = SessionState {
        session_id: 93_401,
        user_id: Some(uid),
        character_id: Some(char_id),
        corporation_id: Some(corp_id),
        solar_system_id: Some(ag1_sys),
        station_id: Some(ag1_st),
        role: eve_machonet::service_roles::ROLE_PLAYER_DEFAULT,
        ..Default::default()
    };
    let kw = HashMap::new();
    ctx.dispatch_rpc(
        &mut sess,
        "agentMgr",
        None,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(ag1.agent_id)],
        &kw,
        None,
    )
    .await
    .expect("RequestMission 13514");
    ctx.dispatch_rpc(
        &mut sess,
        "agentMgr",
        None,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag1.agent_id)],
        &kw,
        None,
    )
    .await
    .expect("Accept 13514");

    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = ag4_sys;
        ch.station_id = Some(ag4_st);
    });
    sess.solar_system_id = Some(ag4_sys);
    sess.station_id = Some(ag4_st);
    ctx.dispatch_rpc(
        &mut sess,
        "agentMgr",
        None,
        "DoAction",
        &[PyRep::Integer(2), PyRep::Integer(ag4.agent_id)],
        &kw,
        None,
    )
    .await
    .expect("RequestMission 900");
    ctx.dispatch_rpc(
        &mut sess,
        "agentMgr",
        None,
        "DoAction",
        &[PyRep::Integer(3), PyRep::Integer(ag4.agent_id)],
        &kw,
        None,
    )
    .await
    .expect("Accept 900");

    ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&char_id).unwrap();
        ch.solar_system_id = 30_000_142;
        ch.station_id = Some(60_003_760);
    });
    sess.solar_system_id = Some(30_000_142);
    sess.station_id = Some(60_003_760);

    // Initial 64m (13514 -> 3840s, 37_000 ISK) and 4h (900 -> 14400s, 510_000 ISK)
    let wire_13514 = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag1.agent_id), PyRep::Integer(13_514)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("wire 13514 initial");
    assert_eq!(
        wire_13514.dict_get("bonusRewards"),
        Some(&PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(3_840 * 10_000_000),
            PyRep::Integer(29),
            PyRep::Integer(37_000),
            PyRep::None,
            PyRep::Integer(64),
        ])])),
        "64-minute mission must preserve 3840s ticks and 64m duration on wire"
    );

    let wire_900 = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag4.agent_id), PyRep::Integer(900)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("wire 900 initial");
    assert_eq!(
        wire_900.dict_get("bonusRewards"),
        Some(&PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(14_400 * 10_000_000),
            PyRep::Integer(29),
            PyRep::Integer(510_000),
            PyRep::None,
            PyRep::Integer(240),
        ])])),
        "4-hour mission must preserve 14400s ticks and 240m duration on wire"
    );

    // Advance 900s: countdown ticks drop to 2940s while window remains 64m; 900 drops to 13500s / 240m
    eve_db::ServerClock::advance_secs(&*clock, 900);
    let wire_13514_mid = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag1.agent_id), PyRep::Integer(13_514)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("wire 13514 mid");
    assert_eq!(
        wire_13514_mid.dict_get("bonusRewards"),
        Some(&PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(2_940 * 10_000_000),
            PyRep::Integer(29),
            PyRep::Integer(37_000),
            PyRep::None,
            PyRep::Integer(64),
        ])])),
    );

    // Advance past 13514 expiry (2941s more -> total +3841s): 13514 omits bonusRewards while 900 still has 10559s
    eve_db::ServerClock::advance_secs(&*clock, 2_941);
    let wire_13514_exp = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag1.agent_id), PyRep::Integer(13_514)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("wire 13514 expired");
    assert_eq!(wire_13514_exp.dict_get("bonusRewards"), Some(&PyRep::List(Vec::new())));

    let wire_900_still_live = ctx
        .dispatch_rpc(
            &mut sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag4.agent_id), PyRep::Integer(900)],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("wire 900 still live");
    assert_eq!(
        wire_900_still_live.dict_get("bonusRewards"),
        Some(&PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Integer(10_559 * 10_000_000),
            PyRep::Integer(29),
            PyRep::Integer(510_000),
            PyRep::None,
            PyRep::Integer(240),
        ])])),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn map_get_current_sov_data_preserves_claim_structure_id_and_location_filter_over_wire() {
    use eve_db::{AllianceRecord, SystemDynamicState};

    // Real MachoNet dispatch_rpc path (`Some("machoNet:26000")`) with regionID / solarSystemID filter
    // and raw dispatch check confirming both `claimStructureID` and `infrastructureHubID` are emitted.
    let ctx = test_ctx();
    let mut null_systems: Vec<(u32, u32)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| s.security_status < 0.0 && s.solar_system_id < 31_000_000)
        .map(|s| (s.solar_system_id, s.region_id))
        .collect();
    null_systems.sort_unstable();
    let (sys_a, reg_a) = null_systems[0];
    let (sys_b, _) = *null_systems.iter().find(|&&(_, r)| r != reg_a).unwrap();
    let corp_id = 98_950_001_i64;
    let ally_id = 99_950_001_i64;
    let hub_a = 1_095_000_001_i64;
    let hub_b = 1_095_000_002_i64;

    ctx.db.with_mut_snapshot(|snap| {
        snap.alliances.insert(
            ally_id,
            AllianceRecord {
                alliance_id: ally_id,
                name: "Wire Sov".into(),
                short_name: "WSOV".into(),
                executor_corp_id: corp_id,
                member_corp_ids: [corp_id].into_iter().collect(),
            },
        );
        for (sid, hid) in [(sys_a, hub_a), (sys_b, hub_b)] {
            snap.system_states.insert(
                sid,
                SystemDynamicState {
                    solar_system_id: sid,
                    sov_alliance_id: Some(ally_id),
                    ..Default::default()
                },
            );
            snap.structures.insert(
                hid,
                UpwellStructureRecord {
                    structure_id: hid,
                    type_id: 32_458,
                    owner_corp_id: corp_id,
                    solar_system_id: sid,
                    name: format!("Wire Hub {sid}"),
                    state: "ShieldVulnerable".into(),
                    ..Default::default()
                },
            );
        }
    });

    let mut sess = SessionState::new(26_001);
    sess.user_id = Some(1);
    sess.character_id = Some(90_000_001);
    let kw = HashMap::new();
    let wire_rep = ctx
        .dispatch_rpc(
            &mut sess,
            "map",
            None,
            "GetCurrentSovData",
            &[PyRep::Integer(i64::from(reg_a))],
            &kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("dispatch map.GetCurrentSovData wire");
    let PyRep::Rowset {
        columns: w_hdr,
        rows: w_lines,
    } = wire_rep else {
        panic!("expected wire Rowset from map.GetCurrentSovData");
    };
    assert_eq!(w_hdr[0], "locationID");
    assert_eq!(w_hdr[4], "claimStructureID");
    assert_eq!(w_lines.len(), 1);
    assert_eq!(w_lines[0][0], PyRep::Integer(i64::from(sys_a)));
    assert_eq!(w_lines[0][1], PyRep::Integer(i64::from(sys_a)));
    assert_eq!(w_lines[0][2], PyRep::Integer(ally_id));
    assert_eq!(w_lines[0][3], PyRep::Integer(corp_id));
    assert_eq!(w_lines[0][4], PyRep::Integer(hub_a));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t2_migrated_rpcs_direct_equals_wire() {
    use crate::router::client_wire::ClientWireSession;
    use eve_db::{
        AllianceRecord, IndustryJobRecord, PlanetaryColonyRecord, SystemDynamicState,
        VirtualServerClock,
    };
    use eve_machonet::service_roles;

    let ctx = test_ctx();
    let base_unix = 1_800_000_000_u64;
    ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));

    let char_id = 90_000_001_i64;
    let corp_id = 1_000_170_i64;
    let jita_sys_id = 30_000_142_u32;
    let jita_station_id = 60_003_760_i64;
    let jita_sys = ctx
        .sde
        .solar_systems
        .get(&jita_sys_id)
        .expect("Jita solar system in SDE");
    let jita_constellation_id = jita_sys.constellation_id;
    let jita_region_id = jita_sys.region_id;
    let jita_planet_id = *jita_sys
        .planet_ids
        .first()
        .expect("Jita must have at least one planet in SDE");
    let sample_agent_id = *ctx.sde.agents.keys().min().expect("at least one SDE agent");
    let sample_npc_corp_id = *ctx
        .sde
        .npc_corporations
        .keys()
        .min()
        .expect("at least one SDE NPC corporation");

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.corporation_id = corp_id;
            ch.standings.insert(sample_agent_id, 3.25);
        }
        snap.alliances.insert(
            99_933_101,
            AllianceRecord {
                alliance_id: 99_933_101,
                name: "Wire Direct Sov".into(),
                short_name: "WDS".into(),
                executor_corp_id: corp_id,
                member_corp_ids: [corp_id].into_iter().collect(),
            },
        );
        let sys_st = snap
            .system_states
            .entry(jita_sys_id)
            .or_insert_with(|| SystemDynamicState {
                solar_system_id: jita_sys_id,
                ..Default::default()
            });
        sys_st.sov_alliance_id = Some(99_933_101);
        sys_st.insurgency_corruption_stage = 5;

        snap.structures.insert(
            1_093_310_001,
            UpwellStructureRecord {
                structure_id: 1_093_310_001,
                type_id: 32_458,
                owner_corp_id: corp_id,
                solar_system_id: jita_sys_id,
                name: "Direct Wire Hub".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.structures.insert(
            1_093_310_002,
            UpwellStructureRecord {
                structure_id: 1_093_310_002,
                type_id: 12_235,
                owner_corp_id: corp_id,
                solar_system_id: jita_sys_id,
                name: "Direct Wire Tower".into(),
                state: "ShieldVulnerable".into(),
                ..Default::default()
            },
        );
        snap.planetary_colonies.insert(
            (char_id, jita_planet_id),
            PlanetaryColonyRecord {
                planet_id: jita_planet_id,
                owner_id: char_id,
                solar_system_id: jita_sys_id,
                command_center_level: 2,
                pins_count: 1,
                last_extracted_unix: base_unix,
                extracted_commodities: HashMap::new(),
            },
        );
        snap.industry_jobs.insert(
            93_311,
            IndustryJobRecord {
                job_id: 93_311,
                installer_id: char_id,
                facility_id: jita_station_id,
                blueprint_item_id: 88_101,
                blueprint_type_id: 688,
                activity_id: 1,
                runs: 1,
                product_type_id: 587,
                status: "Active".into(),
                duration_seconds: 600,
                start_unix: base_unix,
                blueprint_location_id: jita_station_id,
                output_location_id: jita_station_id,
                ..Default::default()
            },
        );
        snap.industry_jobs.insert(
            93_312,
            IndustryJobRecord {
                job_id: 93_312,
                installer_id: char_id,
                facility_id: jita_station_id,
                blueprint_item_id: 88_102,
                blueprint_type_id: 688,
                activity_id: 8,
                runs: 2,
                product_type_id: 11372,
                status: "Failed".into(),
                duration_seconds: 600,
                start_unix: base_unix,
                blueprint_location_id: jita_station_id,
                output_location_id: jita_station_id,
                completed_unix: Some(base_unix + 600),
                completed_character_id: Some(char_id),
                ..Default::default()
            },
        );
    });

    let mut dir_sess = SessionState::new(93_301);
    dir_sess.user_id = Some(1);
    dir_sess.character_id = Some(char_id);
    dir_sess.corporation_id = Some(corp_id);
    dir_sess.solar_system_id = Some(jita_sys_id);
    dir_sess.station_id = Some(jita_station_id);
    dir_sess.role = service_roles::ROLE_PLAYER_DEFAULT | service_roles::ROLE_ADMIN;

    let mut wire_sess = dir_sess.clone();
    wire_sess.session_id = 93_302;
    let mut wire = ClientWireSession::from_session(&ctx, wire_sess);
    let kw = HashMap::new();

    // Seed owner notes (both short fallback and valid prefixed) and a contact via direct RPC.
    for (label, body) in [("A", "short"), ("N:Tactical", "Hold")] {
        ctx.dispatch_rpc(
            &mut dir_sess,
            "charMgr",
            None,
            "AddOwnerNote",
            &[
                PyRep::Integer(char_id),
                PyRep::String(label.into()),
                PyRep::String(body.into()),
            ],
            &kw,
            None,
        )
        .await
        .expect("AddOwnerNote");
    }
    ctx.dispatch_rpc(
        &mut dir_sess,
        "charMgr",
        None,
        "AddContact",
        &[
            PyRep::Integer(90_000_002),
            PyRep::Real(5.0),
            PyRep::Bool(true),
        ],
        &kw,
        None,
    )
    .await
    .expect("AddContact");
    let block_wire = wire
        .call_wire(
            "charMgr",
            None,
            "BlockOwners",
            &[PyRep::List(vec![PyRep::Integer(90_000_003)])],
            &kw,
        )
        .await;
    assert!(block_wire.marshal_errors.is_empty());
    assert_eq!(
        block_wire
            .rpc_result
            .expect("BlockOwners")
            .dict_get("blockedCount"),
        Some(&PyRep::Integer(1))
    );

    let cases: [(&str, &str, Vec<PyRep>); 12] = [
        (
            "config",
            "GetMultiCorpTickerNamesEx",
            vec![PyRep::List(vec![PyRep::Integer(sample_npc_corp_id)])],
        ),
        (
            "map",
            "GetConstellationLPData",
            vec![PyRep::Integer(i64::from(jita_constellation_id))],
        ),
        (
            "map",
            "GetCurrentSovData",
            vec![PyRep::Integer(i64::from(jita_region_id))],
        ),
        ("map", "GetMyExtraMapInfoAgents", vec![]),
        ("map", "GetSecurityModifiedSystems", vec![]),
        ("planetMgr", "GetPlanetsForChar", vec![]),
        (
            "planetMgr",
            "GMGetSynchedServerState",
            vec![PyRep::Integer(jita_planet_id)],
        ),
        ("industryManager", "GetJob", vec![PyRep::Integer(93_311)]),
        (
            "industryManager",
            "GetJobsByOwner",
            vec![PyRep::Integer(char_id)],
        ),
        ("posMgr", "GetControlTowers", vec![]),
        ("charMgr", "GetOwnerNoteLabels", vec![]),
        ("charMgr", "GetContactList", vec![]),
    ];

    for (svc, method, args) in &cases {
        let dir_rep = ctx
            .dispatch_rpc(&mut dir_sess, svc, None, method, args, &kw, None)
            .await
            .unwrap_or_else(|e| panic!("direct {svc}.{method} failed: {e:?}"));
        let wire_out = wire.call_wire(svc, None, method, args, &kw).await;
        assert!(
            wire_out.marshal_errors.is_empty(),
            "{svc}.{method} marshal_errors: {:?}",
            wire_out.marshal_errors
        );
        let wire_rep = wire_out
            .rpc_result
            .unwrap_or_else(|e| panic!("wire {svc}.{method} failed: {e:?}"));
        assert_eq!(
            dir_rep, wire_rep,
            "{svc}.{method} must satisfy direct == wire natively"
        );
    }

    // Also confirm industry job status promotion (1 -> 3 Ready) and terminal failed invention job
    // (101 Delivered, successfulRuns=0, never promoted to 3) match direct == wire past end_unix.
    ctx.advance_secs(600);
    let extract_job = |rep: &PyRep, jid: i64| -> PyRep {
        match rep {
            PyRep::List(items) => items
                .iter()
                .find(|item| item.dict_get("jobID") == Some(&PyRep::Integer(jid)))
                .cloned()
                .unwrap_or_else(|| panic!("missing jobID {jid} in {items:?}")),
            _ => rep.clone(),
        }
    };
    for (method, arg, jid, expected_status, expected_ok_runs) in [
        ("GetJob", 93_311_i64, 93_311_i64, 3_i64, 1_i64),
        ("GetJob", 93_312_i64, 93_312_i64, 101_i64, 0_i64),
        ("GetJobsByOwner", char_id, 93_311_i64, 3_i64, 1_i64),
        ("GetJobsByOwner", char_id, 93_312_i64, 101_i64, 0_i64),
    ] {
        let args = [PyRep::Integer(arg)];
        let dir_rep = ctx
            .dispatch_rpc(&mut dir_sess, "industryManager", None, method, &args, &kw, None)
            .await
            .expect("direct job query");
        let wire_out = wire
            .call_wire("industryManager", None, method, &args, &kw)
            .await;
        assert!(wire_out.marshal_errors.is_empty());
        let wire_rep = wire_out.rpc_result.expect("wire job query");
        assert_eq!(dir_rep, wire_rep);
        let job_rep = extract_job(&dir_rep, jid);
        assert_eq!(job_rep.dict_get("status"), Some(&PyRep::Integer(expected_status)));
        assert_eq!(
            job_rep.dict_get("successfulRuns"),
            Some(&PyRep::Integer(expected_ok_runs))
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn arch_933_t3_migrated_rpcs_and_notifies_direct_equals_wire_native() {
    use crate::outbound_sequencer::OutFrame;
    use crate::router::client_wire::ClientWireSession;
    use eve_db::{
        CosmicSignatureRecord, InventoryFlag, InventoryItemRecord, KillmailRecord,
        VirtualServerClock,
    };
    use eve_machonet::service_roles;

    let base_unix = 1_800_000_000_u64;
    let char_id = 90_000_001_i64;
    let corp_id = 1_000_170_i64;
    let jita_sys_id = 30_000_142_u32;
    let ship_id = 93_320_001_i64;
    let launcher_id = 93_320_010_i64;
    let probe_stack_id = 93_320_011_i64;

    let setup_world = || -> (ServerContext, SessionState) {
        let ctx = test_ctx().with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
        ctx.set_clock(Arc::new(VirtualServerClock::with_fixed_base(base_unix)));
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.corporation_id = corp_id;
                ch.jump_cooldown_until_unix = base_unix + 600;
                ch.jump_fatigue_until_unix = base_unix + 3_600;
                ch.station_id = None;
                ch.structure_id = None;
                ch.solar_system_id = jita_sys_id;
                ch.active_ship_id = ship_id;
            }
            snap.character_last_jump_unix
                .insert(char_id, base_unix - 10);
            snap.killmails.insert(
                93_321,
                KillmailRecord {
                    kill_id: 93_321,
                    victim_character_id: 90_000_002,
                    attacker_character_id: char_id,
                    solar_system_id: jita_sys_id,
                    ship_type_id: 587,
                    total_value_isk: 500_000.0,
                    killed_unix: base_unix - 300,
                    victim_corp_id: corp_id,
                    attacker_corp_id: corp_id,
                    ..Default::default()
                },
            );
            snap.killmails.insert(
                93_322,
                KillmailRecord {
                    kill_id: 93_322,
                    victim_character_id: char_id,
                    attacker_character_id: 90_000_002,
                    solar_system_id: jita_sys_id,
                    ship_type_id: 587,
                    total_value_isk: 250_000.0,
                    killed_unix: base_unix - 120,
                    victim_corp_id: corp_id,
                    attacker_corp_id: corp_id,
                    ..Default::default()
                },
            );
            let mut ship = InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(jita_sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            };
            ship.dynamic_attributes.insert(48, 2_000.0);
            ship.dynamic_attributes.insert(11, 2_000.0);
            snap.items.insert(ship_id, ship);
            snap.items.insert(
                launcher_id,
                InventoryItemRecord {
                    item_id: launcher_id,
                    type_id: 17_901,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.module_online_states.insert(launcher_id, true);
            snap.items.insert(
                probe_stack_id,
                InventoryItemRecord {
                    item_id: probe_stack_id,
                    type_id: 30_013,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 8,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.cosmic_signatures
                .entry(jita_sys_id)
                .or_default()
                .push(CosmicSignatureRecord {
                    signature_id: "SIG-933T".into(),
                    solar_system_id: jita_sys_id,
                    sig_group: "Relic Site".into(),
                    type_name: "Desolate Collapsed Conduit".into(),
                    position: [500_000.0, 2_000.0, 0.0],
                    created_unix: base_unix,
                    lifetime_seconds: 86_400,
                    ..Default::default()
                });
        });
        ctx.invalidate_ship_fitting(ship_id);
        ctx.db
            .acquire_online_lock(1, 93_320, Some(char_id), true, base_unix)
            .expect("online lock");
        let mut sess = SessionState::new(93_320);
        sess.user_id = Some(1);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(corp_id);
        sess.solar_system_id = Some(jita_sys_id);
        sess.station_id = None;
        sess.ship_id = Some(ship_id);
        sess.role = service_roles::ROLE_PLAYER_DEFAULT;
        (ctx, sess)
    };

    let (ctx_dir, mut dir_sess) = setup_world();
    let (ctx_wire, wire_sess) = setup_world();
    for ctx_ref in [&ctx_dir, &ctx_wire] {
        let sys_h = ctx_ref.systems.get_or_spawn(jita_sys_id);
        sys_h
            .spawn_ball_with_meta(
                eve_destiny::Ball {
                    id: ship_id,
                    type_id: 587,
                    position: glam::DVec3::ZERO,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 50.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Rigid,
                },
                ctx_ref.build_ship_combat_state(char_id, ship_id, 587),
                eve_destiny::SlimItemMeta {
                    group_id: 25,
                    category_id: 6,
                    owner_id: char_id,
                    char_id: Some(char_id),
                    corp_id,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    ..Default::default()
                },
            )
            .await
            .expect("spawn probe ship ball");
    }
    let mut wire = ClientWireSession::from_session(&ctx_wire, wire_sess);
    let kw = HashMap::new();

    // 1. Read-only migrated RPCs: direct == wire natively.
    let read_cases: [(&str, &str, Vec<PyRep>); 6] = [
        ("jumpTimers", "GetTimers", vec![PyRep::Integer(char_id)]),
        ("charMgr", "GetRecentShipKillsAndLosses", vec![]),
        (
            "charUnboundMgr",
            "GetCharacterInfo",
            vec![PyRep::Integer(char_id)],
        ),
        ("charMgr", "GetCharacterInfo", vec![PyRep::Integer(char_id)]),
        (
            "corporationSvc",
            "GetEmployementRecordAndCharacterTransfers",
            vec![PyRep::Integer(char_id)],
        ),
        (
            "charMgr",
            "GetEmployementRecordAndCharacterTransfers",
            vec![PyRep::Integer(char_id)],
        ),
    ];
    for (svc, method, args) in &read_cases {
        let dir_rep = ctx_dir
            .dispatch_rpc(&mut dir_sess, svc, None, method, args, &kw, None)
            .await
            .unwrap_or_else(|e| panic!("direct {svc}.{method} failed: {e:?}"));
        let wire_out = wire.call_wire(svc, None, method, args, &kw).await;
        assert!(
            wire_out.marshal_errors.is_empty(),
            "{svc}.{method} marshal_errors: {:?}",
            wire_out.marshal_errors
        );
        let wire_rep = wire_out
            .rpc_result
            .unwrap_or_else(|e| panic!("wire {svc}.{method} failed: {e:?}"));
        assert_eq!(
            dir_rep, wire_rep,
            "{svc}.{method} must satisfy direct == wire natively"
        );
    }

    // 2. Launch 8 probes -> OnNewProbe direct == wire with native scanBonuses.
    let _ = ctx_dir.drain_notifications_for_char(char_id);
    let _ = wire.drain_pending_frames();
    let launch_args = [
        PyRep::Integer(launcher_id),
        PyRep::String("launchProbe".into()),
    ];
    let dir_launch = ctx_dir
        .dispatch_rpc(
            &mut dir_sess,
            "dogmaIM",
            None,
            "Activate",
            &launch_args,
            &kw,
            None,
        )
        .await
        .expect("direct launchProbe");
    let wire_launch = wire
        .call_wire("dogmaIM", None, "Activate", &launch_args, &kw)
        .await;
    assert!(wire_launch.marshal_errors.is_empty());
    assert_eq!(
        dir_launch,
        wire_launch.rpc_result.expect("wire launchProbe")
    );
    let dir_new_probes: Vec<Vec<PyRep>> = ctx_dir
        .drain_notifications_for_char(char_id)
        .into_iter()
        .filter(|n| n.event == "OnNewProbe")
        .map(|n| n.args)
        .collect();
    let wire_new_probes: Vec<Vec<PyRep>> = wire_launch
        .notifications
        .into_iter()
        .filter(|(ev, _)| ev == "OnNewProbe")
        .map(|(_, args)| args)
        .collect();
    assert_eq!(dir_new_probes.len(), 8);
    assert_eq!(dir_new_probes, wire_new_probes);
    assert!(dir_new_probes[0][0].dict_get("scanBonuses").is_some());

    // 3. RequestScans + advance + tick_probe_warp_end -> OnSystemScanStopped direct == wire natively.
    let coords = PyRep::List(
        (0..8)
            .map(|i| {
                PyRep::List(vec![
                    PyRep::Real(500_000.0 + (i as f64) * 500.0),
                    PyRep::Real(2_000.0),
                    PyRep::Real(0.0),
                    PyRep::Integer(2),
                ])
            })
            .collect(),
    );
    ctx_dir
        .dispatch_rpc(
            &mut dir_sess,
            "scanMgr",
            None,
            "RequestScans",
            &[coords.clone()],
            &kw,
            None,
        )
        .await
        .expect("direct RequestScans");
    let scan_wire = wire
        .call_wire("scanMgr", None, "RequestScans", &[coords], &kw)
        .await;
    assert!(scan_wire.marshal_errors.is_empty());
    assert!(scan_wire.rpc_result.is_ok());

    let _ = ctx_dir.drain_notifications_for_char(char_id);
    let _ = wire.drain_pending_frames();
    ctx_dir.advance_secs(60);
    ctx_wire.advance_secs(60);

    let dir_scan_stopped: Vec<Vec<PyRep>> = ctx_dir
        .drain_notifications_for_char(char_id)
        .into_iter()
        .filter(|n| n.event == "OnSystemScanStopped")
        .map(|n| n.args)
        .collect();
    let (wire_frames, _) = wire.drain_pending_frames();
    let wire_scan_stopped: Vec<Vec<PyRep>> = wire_frames
        .into_iter()
        .filter_map(|f| match f {
            OutFrame::Notification { event, args } if event == "OnSystemScanStopped" => Some(args),
            _ => None,
        })
        .collect();
    let sort_int_list = |rep: &PyRep| -> Vec<i64> {
        let PyRep::List(items) = rep else {
            panic!("expected List of probe IDs, got {rep:?}");
        };
        let mut ids: Vec<i64> = items
            .iter()
            .map(|v| v.as_i64().expect("integer probe ID"))
            .collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(dir_scan_stopped.len(), 1);
    assert_eq!(wire_scan_stopped.len(), 1);
    assert_eq!(dir_scan_stopped[0].len(), 3);
    assert_eq!(wire_scan_stopped[0].len(), 3);
    assert_eq!(
        sort_int_list(&dir_scan_stopped[0][0]),
        sort_int_list(&wire_scan_stopped[0][0])
    );
    assert_eq!(dir_scan_stopped[0][1..], wire_scan_stopped[0][1..]);
    let PyRep::List(scan_results) = &dir_scan_stopped[0][1] else {
        panic!("expected OnSystemScanStopped results list");
    };
    assert!(!scan_results.is_empty());
    assert!(scan_results[0].dict_get("groupID").is_some());
    assert!(scan_results[0].dict_get("typeID").is_some());
    assert!(matches!(
        scan_results[0].dict_get("data"),
        Some(PyRep::Tuple(t)) if t.len() == 3
    ));

    // 4. scanMgr.RecoverProbes returns native PyRep::List(probe_ids) with direct == wire.
    let dir_recover = ctx_dir
        .dispatch_rpc(&mut dir_sess, "scanMgr", None, "RecoverProbes", &[], &kw, None)
        .await
        .expect("direct RecoverProbes");
    let wire_recover_out = wire.call_wire("scanMgr", None, "RecoverProbes", &[], &kw).await;
    assert!(wire_recover_out.marshal_errors.is_empty());
    let wire_recover = wire_recover_out.rpc_result.expect("wire RecoverProbes");
    let dir_rec_ids = sort_int_list(&dir_recover);
    let wire_rec_ids = sort_int_list(&wire_recover);
    assert_eq!(dir_rec_ids.len(), 8);
    assert_eq!(dir_rec_ids, wire_rec_ids);
}

#[tokio::test]
async fn arch_933_t7b_canonical_emitters_shape_checked() {
    use crate::router::notify_registry::all_registered_notifications;
    use crate::router::notify_shape_check::check_notification_shape;
    use eve_db::{CorporationRecord, InventoryFlag, InventoryItemRecord, IskCents};
    use eve_machonet::service_roles;
    use std::collections::HashSet;

    let ctx = test_ctx();
    let char_a = 90_000_001_i64;
    let char_b = 90_000_002_i64;
    let corp_id = 98_933_701_i64;
    let station_id = 60_003_760_i64;
    let sys_id = 30_000_142_u32;
    let trade_item_id = 933_700_001_i64;

    let (uid_a, uid_b) = ctx.db.with_mut_snapshot(|snap| {
        let mut ca = snap.characters[&char_a].clone();
        ca.corporation_id = corp_id;
        ca.station_id = Some(station_id);
        ca.solar_system_id = sys_id;
        ca.balance = IskCents::from_isk(100_000);
        let uid_a = ca.user_id;
        snap.characters.insert(char_a, ca.clone());

        let uid_b = snap.characters.get(&char_b).map_or(502, |c| c.user_id);
        let mut cb = snap.characters.get(&char_b).cloned().unwrap_or(ca);
        cb.character_id = char_b;
        cb.user_id = uid_b;
        cb.name = "TradePartner".into();
        cb.corporation_id = corp_id;
        cb.station_id = Some(station_id);
        cb.solar_system_id = sys_id;
        cb.balance = IskCents::from_isk(100_000);
        snap.characters.insert(char_b, cb);

        let mut corp = CorporationRecord::default();
        corp.corporation_id = corp_id;
        corp.name = "T7b Corp".into();
        corp.ticker = "T7B".into();
        corp.ceo_id = char_a;
        corp.members = HashSet::from([char_a, char_b]);
        corp.member_roles = HashMap::from([(char_a, u64::MAX)]);
        corp.hq_station_id = Some(station_id);
        corp.set_division_balance(1, IskCents::from_isk(1_000_000));
        snap.corporations.insert(corp_id, corp);

        snap.items.insert(
            trade_item_id,
            InventoryItemRecord {
                item_id: trade_item_id,
                type_id: 34,
                owner_id: char_a,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: 10,
                singleton: false,
                ..Default::default()
            },
        );
        (uid_a, uid_b)
    });

    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(uid_a, 93_371, Some(char_a), false, now)
        .expect("online lock A");
    ctx.db
        .acquire_online_lock(uid_b, 93_372, Some(char_b), false, now)
        .expect("online lock B");

    let mut sess_a = SessionState::new(93_371);
    sess_a.user_id = Some(uid_a);
    sess_a.character_id = Some(char_a);
    sess_a.corporation_id = Some(corp_id);
    sess_a.solar_system_id = Some(sys_id);
    sess_a.station_id = Some(station_id);
    sess_a.role = service_roles::ROLE_PLAYER_DEFAULT;

    let mut sess_b = SessionState::new(93_372);
    sess_b.user_id = Some(uid_b);
    sess_b.character_id = Some(char_b);
    sess_b.corporation_id = Some(corp_id);
    sess_b.solar_system_id = Some(sys_id);
    sess_b.station_id = Some(station_id);
    sess_b.role = service_roles::ROLE_PLAYER_DEFAULT;

    let kw = HashMap::new();
    ctx.drain_notifications_for_char(char_a);
    ctx.drain_notifications_for_char(char_b);

    // 1. OnChannelJoined (sync_character_local_chat + LSC.JoinChannel)
    ctx.sync_character_local_chat(char_a, None, sys_id);
    ctx.dispatch_rpc(
        &mut sess_a,
        "LSC",
        None,
        "JoinChannel",
        &[PyRep::String("channel:t7b-room".into())],
        &kw,
        None,
    )
    .await
    .expect("LSC.JoinChannel");

    // 2. OnCorporationRecruitmentAdChanged (corpRecProxy.CreateRecruitmentAd)
    ctx.dispatch_rpc(
        &mut sess_a,
        "corpRecProxy",
        None,
        "CreateRecruitmentAd",
        &[
            PyRep::String("T7b Pilots".into()),
            PyRep::String("Canonical ad".into()),
            PyRep::Integer(7),
        ],
        &kw,
        None,
    )
    .await
    .expect("CreateRecruitmentAd");

    // 3. OnOrganizationContactsUpdated (corpRegistry.AddCorporateContact)
    ctx.dispatch_rpc(
        &mut sess_a,
        "corpRegistry",
        None,
        "AddCorporateContact",
        &[PyRep::Integer(char_b), PyRep::Real(5.0), PyRep::Integer(1)],
        &kw,
        None,
    )
    .await
    .expect("AddCorporateContact");

    let mut notifs = ctx.drain_notifications_for_char(char_a);
    notifs.extend(ctx.drain_notifications_for_char(char_b));

    // 4 & 5. OnTradeOffer & OnTradeMoneyOffer (trademgr.InitiateTrade, AddItem, OfferMoney, MakeOffer)
    let init_rep = ctx
        .dispatch_rpc(
            &mut sess_a,
            "trademgr",
            None,
            "InitiateTrade",
            &[PyRep::Integer(char_b)],
            &kw,
            None,
        )
        .await
        .expect("InitiateTrade");
    assert!(matches!(init_rep, PyRep::SubStruct(_)));
    let init_bid = eve_testkit::client_harness::extract_bound_id_from_wire_rep(&init_rep)
        .expect("bound trade id") as i64;
    let trade_id = ctx
        .dispatch_rpc(
            &mut sess_a,
            "trademgr",
            None,
            "List",
            &[PyRep::Integer(init_bid)],
            &kw,
            None,
        )
        .await
        .expect("trademgr.List")
        .dict_get("tradeContainerID")
        .and_then(PyRep::as_i64)
        .expect("tradeContainerID");
    notifs.extend(ctx.drain_notifications_for_char(char_a));
    notifs.extend(ctx.drain_notifications_for_char(char_b));

    ctx.dispatch_rpc(
        &mut sess_a,
        "trademgr",
        None,
        "AddItem",
        &[
            PyRep::Integer(trade_id),
            PyRep::Integer(trade_item_id),
            PyRep::Integer(1),
        ],
        &kw,
        None,
    )
    .await
    .expect("AddItem");
    let add_a = ctx.drain_notifications_for_char(char_a);
    let add_b = ctx.drain_notifications_for_char(char_b);
    let expected_add_offer = vec![PyRep::Integer(trade_id), PyRep::List(vec![PyRep::Bool(false), PyRep::Bool(false)])];
    assert_eq!(
        add_a.iter().filter(|n| n.event == "OnTradeOffer").map(|n| &n.args).collect::<Vec<_>>(),
        vec![&expected_add_offer]
    );
    assert_eq!(
        add_b.iter().filter(|n| n.event == "OnTradeOffer").map(|n| &n.args).collect::<Vec<_>>(),
        vec![&expected_add_offer]
    );
    notifs.extend(add_a);
    notifs.extend(add_b);

    ctx.dispatch_rpc(
        &mut sess_b,
        "trademgr",
        None,
        "OfferMoney",
        &[PyRep::Integer(trade_id), PyRep::Real(2_500.0)],
        &kw,
        None,
    )
    .await
    .expect("OfferMoney");
    let money_a = ctx.drain_notifications_for_char(char_a);
    let money_b = ctx.drain_notifications_for_char(char_b);
    let expected_money_offer = vec![PyRep::Integer(trade_id), PyRep::List(vec![PyRep::Real(0.0), PyRep::Real(2_500.0)])];
    assert_eq!(
        money_a.iter().filter(|n| n.event == "OnTradeMoneyOffer").map(|n| &n.args).collect::<Vec<_>>(),
        vec![&expected_money_offer]
    );
    assert_eq!(
        money_b.iter().filter(|n| n.event == "OnTradeMoneyOffer").map(|n| &n.args).collect::<Vec<_>>(),
        vec![&expected_money_offer]
    );
    notifs.extend(money_a);
    notifs.extend(money_b);

    ctx.dispatch_rpc(
        &mut sess_b,
        "trademgr",
        None,
        "MakeOffer",
        &[PyRep::Integer(trade_id), PyRep::Bool(true)],
        &kw,
        None,
    )
    .await
    .expect("MakeOffer");
    let make_a = ctx.drain_notifications_for_char(char_a);
    let make_b = ctx.drain_notifications_for_char(char_b);
    let expected_make_offer = vec![PyRep::Integer(trade_id), PyRep::List(vec![PyRep::Bool(false), PyRep::Bool(true)])];
    assert_eq!(
        make_a.iter().filter(|n| n.event == "OnTradeOffer").map(|n| &n.args).collect::<Vec<_>>(),
        vec![&expected_make_offer]
    );
    assert_eq!(
        make_b.iter().filter(|n| n.event == "OnTradeOffer").map(|n| &n.args).collect::<Vec<_>>(),
        vec![&expected_make_offer]
    );
    notifs.extend(make_a);
    notifs.extend(make_b);

    // 6. OnSpecialFX (notify_module_special_fx_started)
    let sfx_scene = crate::outbound_scene_scope::BallparkScene::try_solar_system(sys_id)
        .expect("non-zero solar system scene");
    ctx.notify_module_special_fx_started(
        sfx_scene,
        char_a,
        933_700_010,
        933_700_011,
        450,
        Some("targetAttack"),
        Some(933_700_012),
        1000,
        4_000.0,
        None,
    );
    let sfx_notifs = ctx.drain_notifications_for_char(char_a);
    let sfx_msg = sfx_notifs
        .iter()
        .find(|n| n.event == "OnSpecialFX")
        .expect("notify_module_special_fx_started must emit OnSpecialFX");
    assert_eq!(sfx_msg.args.len(), 14);
    assert_eq!(sfx_msg.args[0], PyRep::Integer(933_700_010));
    assert_eq!(sfx_msg.args[1], PyRep::Integer(933_700_011));
    assert_eq!(sfx_msg.args[2], PyRep::Integer(450));
    assert_eq!(sfx_msg.args[3], PyRep::Integer(933_700_012));
    assert_eq!(sfx_msg.args[5], PyRep::String("effects.Laser".into()));
    assert_eq!(sfx_msg.args[6], PyRep::Bool(true));
    assert_eq!(sfx_msg.args[9], PyRep::Real(4_000.0));
    assert!(sfx_msg.args[11]
        .as_i64()
        .is_some_and(|ft| ft > i64::from(i32::MAX)));
    notifs.extend(sfx_notifs);

    // 7. OnProgressionRoomJoined (V24 progression dungeon 8603 vs non-progression dungeon 10_001)
    const V24_PROGRESSION_DUNGEON_ID: i64 = 8_603;
    const V24_PROGRESSION_OBJECTIVE_IDS: &[i64] = &[3, 4, 5, 6, 9, 10, 11, 12, 100];
    let tmp_ship_id = 933_700_029_i64;
    let gate_prog_id = 933_700_030_i64;
    let gate_nonprog_id = 933_700_031_i64;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ca) = snap.characters.get_mut(&char_a) {
            ca.station_id = None;
            ca.structure_id = None;
            ca.active_ship_id = tmp_ship_id;
        }
        snap.items.insert(
            tmp_ship_id,
            InventoryItemRecord {
                item_id: tmp_ship_id,
                type_id: 587,
                owner_id: char_a,
                location_id: i64::from(sys_id),
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        let mk_inst = |instance_id, dungeon_id, category: &str, archetype: &str, gate_id, room_id, total_rooms| {
            let mut rooms = vec![eve_db::service_domains::pve_sites::DungeonRuntimeRoom {
                room_index: 0,
                room_id,
                room_name: "Entry".into(),
                position: [10_000.0, 0.0, 0.0],
                gate_destination_pos: [10_000.0, 0.0, 0.0],
                gated: false,
                ..Default::default()
            }];
            for extra in 1..total_rooms {
                rooms.push(eve_db::service_domains::pve_sites::DungeonRuntimeRoom {
                    room_index: extra,
                    room_id: room_id + extra as i64,
                    room_name: format!("Room {extra}"),
                    position: [10_000.0 * (extra as f64 + 1.0), 0.0, 0.0],
                    gate_destination_pos: [10_000.0 * (extra as f64 + 1.0), 0.0, 0.0],
                    gated: true,
                    ..Default::default()
                });
            }
            eve_db::service_domains::pve_sites::DungeonRuntimeInstance {
                instance_id,
                dungeon_id,
                dungeon_name: archetype.into(),
                category: category.into(),
                archetype: archetype.into(),
                solar_system_id: sys_id,
                owner_char_id: char_a,
                last_actor_char_id: char_a,
                base_position: [0.0, 0.0, 0.0],
                entry_gate_ball_id: Some(gate_id),
                entry_gate_pos: Some([0.0, 0.0, 0.0]),
                entry_gate_locked: false,
                rooms,
                created_unix: now,
                ..Default::default()
            }
        };
        snap.dungeon_runtime.instances.insert(
            933_700_020,
            mk_inst(933_700_020, V24_PROGRESSION_DUNGEON_ID as u32, "Deadspace", "Observatory Flashpoint", gate_prog_id, 27_151, 3),
        );
        snap.dungeon_runtime.instances.insert(
            933_700_021,
            mk_inst(933_700_021, 10_001, "Expedition", "DedSite", gate_nonprog_id, 1_000_101, 2),
        );
    });
    let sys_dng = ctx.systems.get_or_spawn(sys_id);
    for (bid, tid, owner) in [
        (tmp_ship_id, 587_u32, char_a),
        (gate_prog_id, 17_831_u32, 0_i64),
        (gate_nonprog_id, 17_831_u32, 0_i64),
    ] {
        let mut cs = eve_destiny::CombatState::default();
        cs.clear_action_invuln();
        let _ = sys_dng
            .spawn_ball_with_meta(
                eve_destiny::Ball {
                    id: bid,
                    type_id: tid,
                    position: glam::DVec3::ZERO,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 365.0,
                    inertia: 3.0,
                    mass: 1_000_000.0,
                    radius: 35.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                cs,
                eve_destiny::SlimItemMeta {
                    owner_id: owner,
                    char_id: (owner > 0).then_some(owner),
                    ..Default::default()
                },
            )
            .await;
    }
    sess_a.station_id = None;
    sess_a.ship_id = Some(tmp_ship_id);
    let _ = ctx.drain_notifications_for_char(char_a);
    ctx.dispatch_rpc(
        &mut sess_a,
        "keeper",
        None,
        "ActivateAccelerationGate",
        &[PyRep::Integer(gate_prog_id)],
        &kw,
        None,
    )
    .await
    .expect("ActivateAccelerationGate on V24 progression dungeon");
    let prog_notifs = ctx.drain_notifications_for_char(char_a);
    let prog_joined = prog_notifs
        .iter()
        .find(|n| n.event == "OnProgressionRoomJoined")
        .expect("V24 progression dungeon 8603 must emit OnProgressionRoomJoined");
    assert_eq!(prog_joined.args.len(), 5);
    assert_eq!(prog_joined.args[0], PyRep::Integer(V24_PROGRESSION_DUNGEON_ID));
    assert_eq!(prog_joined.args[1], PyRep::Integer(100));
    assert!(V24_PROGRESSION_OBJECTIVE_IDS.contains(&100));
    assert_eq!(prog_joined.args[4], PyRep::Integer(27_151));
    notifs.extend(prog_notifs);

    let _ = sys_dng.set_ball_position(tmp_ship_id, glam::DVec3::ZERO).await;
    ctx.dispatch_rpc(
        &mut sess_a,
        "keeper",
        None,
        "ActivateAccelerationGate",
        &[PyRep::Integer(gate_nonprog_id)],
        &kw,
        None,
    )
    .await
    .expect("ActivateAccelerationGate on non-progression dungeon");
    let non_prog_notifs = ctx.drain_notifications_for_char(char_a);
    assert!(
        !non_prog_notifs
            .iter()
            .any(|n| n.event == "OnProgressionRoomJoined"),
        "non-progression dungeon 10_001 must not emit synthetic OnProgressionRoomJoined"
    );
    assert!(non_prog_notifs
        .iter()
        .any(|n| n.event == "OnEnteringDungeonRoom"));
    sess_a.ship_id = None;
    sess_a.station_id = Some(station_id);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ca) = snap.characters.get_mut(&char_a) {
            ca.station_id = Some(station_id);
            ca.active_ship_id = 0;
        }
    });

    // 8. OnSharedBookmarksFolderUpdated (V24 canonical bookmarkConst variants via accessGroupBookmarkMgr)
    let sh_folder = ctx
        .dispatch_rpc(
            &mut sess_a,
            "accessGroupBookmarkMgr",
            None,
            "AddFolder",
            &[PyRep::String("T7b Shared".into()), PyRep::Bool(true)],
            &kw,
            None,
        )
        .await
        .expect("AddFolder");
    let sh_fid = sh_folder
        .dict_get("folderID")
        .and_then(|v| v.as_i64())
        .expect("folderID");
    ctx.dispatch_rpc(
        &mut sess_b,
        "accessGroupBookmarkMgr",
        None,
        "AddToKnownFolders",
        &[PyRep::Integer(sh_fid), PyRep::Bool(true)],
        &kw,
        None,
    )
    .await
    .expect("AddToKnownFolders");
    ctx.dispatch_rpc(
        &mut sess_a,
        "accessGroupBookmarkMgr",
        None,
        "UpdateFolder",
        &[
            PyRep::Integer(sh_fid),
            PyRep::String("T7b Shared2".into()),
            PyRep::String("Ops".into()),
        ],
        &kw,
        None,
    )
    .await
    .expect("UpdateFolder");
    let sub_rep = ctx
        .dispatch_rpc(
            &mut sess_a,
            "accessGroupBookmarkMgr",
            None,
            "CreateSubfolder",
            &[PyRep::Integer(sh_fid), PyRep::String("SubA".into())],
            &kw,
            None,
        )
        .await
        .expect("CreateSubfolder");
    let sub_id = sub_rep
        .dict_get("subfolderID")
        .and_then(|v| v.as_i64())
        .expect("subfolderID");
    ctx.dispatch_rpc(
        &mut sess_a,
        "accessGroupBookmarkMgr",
        None,
        "UpdateSubfolder",
        &[
            PyRep::Integer(sh_fid),
            PyRep::Integer(sub_id),
            PyRep::String("SubB".into()),
        ],
        &kw,
        None,
    )
    .await
    .expect("UpdateSubfolder");
    let bm_rep = ctx
        .dispatch_rpc(
            &mut sess_a,
            "accessGroupBookmarkMgr",
            None,
            "BookmarkStaticLocation",
            &[
                PyRep::Integer(i64::from(sys_id)),
                PyRep::Integer(sh_fid),
                PyRep::String("T7bSpot".into()),
                PyRep::String("Memo".into()),
                PyRep::Integer(0),
            ],
            &kw,
            None,
        )
        .await
        .expect("BookmarkStaticLocation");
    let PyRep::Tuple(bm_tup) = bm_rep else {
        panic!("expected tuple from BookmarkStaticLocation");
    };
    let bm_id = bm_tup[0].as_i64().expect("bookmarkID");
    assert_eq!(bm_tup[1], PyRep::Integer(i64::from(sys_id)));
    assert_eq!(bm_tup[2], PyRep::Integer(5));
    assert_eq!(bm_tup[6], PyRep::Integer(i64::from(sys_id)));
    assert_eq!(bm_tup[7], PyRep::Integer(sh_fid));
    let bm_upd_rep = ctx
        .dispatch_rpc(
            &mut sess_a,
            "accessGroupBookmarkMgr",
            None,
            "UpdateBookmark",
            &[
                PyRep::Integer(bm_id),
                PyRep::String("T7bSpot2".into()),
                PyRep::String("Memo2".into()),
                PyRep::Integer(sh_fid),
            ],
            &kw,
            None,
        )
        .await
        .expect("UpdateBookmark");
    assert_eq!(bm_upd_rep.dict_get("bookmarkID"), Some(&PyRep::Integer(bm_id)));
    assert_eq!(bm_upd_rep.dict_get("updated"), Some(&PyRep::Bool(true)));
    assert_eq!(bm_upd_rep.dict_get("expiryUnix"), Some(&PyRep::Integer(0)));
    ctx.db.with_snapshot(|s| {
        let b = s.bookmarks.get(&bm_id).expect("updated bookmark in DB");
        assert_eq!(b.label, "T7bSpot2");
        assert_eq!(b.memo, "Memo2");
        assert_eq!(b.folder_id, Some(sh_fid));
    });
    ctx.dispatch_rpc(
        &mut sess_a,
        "accessGroupBookmarkMgr",
        None,
        "DeleteBookmarks",
        &[PyRep::List(vec![PyRep::Integer(bm_id)])],
        &kw,
        None,
    )
    .await
    .expect("DeleteBookmarks");
    ctx.dispatch_rpc(
        &mut sess_a,
        "accessGroupBookmarkMgr",
        None,
        "DeleteSubfolder",
        &[PyRep::Integer(sh_fid), PyRep::Integer(sub_id)],
        &kw,
        None,
    )
    .await
    .expect("DeleteSubfolder");
    ctx.drain_notifications_for_char(char_a);
    let sh_notifs = ctx.drain_notifications_for_char(char_b);
    let mut seen_bm_types = HashSet::new();
    let mut saw_added_fields = false;
    let mut saw_updated_fields = false;
    for n in &sh_notifs {
        if n.event == "OnSharedBookmarksFolderUpdated" {
            if let Some(PyRep::List(entries)) = n.args.first() {
                for entry in entries {
                    if let PyRep::Tuple(parts) = entry {
                        if let Some(tag) = parts.get(1).and_then(|v| v.as_str()) {
                            seen_bm_types.insert(tag.to_string());
                            if tag == "bookmarksAdded" {
                                if let Some(PyRep::List(bms)) = parts.get(2) {
                                    assert_eq!(bms.len(), 1);
                                    assert_eq!(bms[0].dict_get("bookmarkID"), Some(&PyRep::Integer(bm_id)));
                                    assert_eq!(bms[0].dict_get("folderID"), Some(&PyRep::Integer(sh_fid)));
                                    assert_eq!(bms[0].dict_get("label"), Some(&PyRep::String("T7bSpot".into())));
                                    assert_eq!(bms[0].dict_get("memo"), Some(&PyRep::String("Memo".into())));
                                    assert_eq!(bms[0].dict_get("note"), Some(&PyRep::String("Memo".into())));
                                    assert_eq!(bms[0].dict_get("expiry"), Some(&PyRep::None));
                                    saw_added_fields = true;
                                }
                            } else if tag == "bookmarksUpdated" {
                                if let Some(PyRep::List(bms)) = parts.get(2) {
                                    assert_eq!(bms.len(), 1);
                                    assert_eq!(bms[0].dict_get("bookmarkID"), Some(&PyRep::Integer(bm_id)));
                                    assert_eq!(bms[0].dict_get("folderID"), Some(&PyRep::Integer(sh_fid)));
                                    assert_eq!(bms[0].dict_get("label"), Some(&PyRep::String("T7bSpot2".into())));
                                    assert_eq!(bms[0].dict_get("memo"), Some(&PyRep::String("Memo2".into())));
                                    assert_eq!(bms[0].dict_get("note"), Some(&PyRep::String("Memo2".into())));
                                    assert_eq!(bms[0].dict_get("expiry"), Some(&PyRep::None));
                                    saw_updated_fields = true;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(saw_added_fields, "missing bookmarksAdded KeyVal field checks");
    assert!(saw_updated_fields, "missing bookmarksUpdated KeyVal field checks");
    for expected_tag in [
        "folderUpdated",
        "subfolderAdded",
        "subfolderUpdated",
        "bookmarksAdded",
        "bookmarksUpdated",
        "bookmarksRemoved",
        "subfolderRemoved",
    ] {
        assert!(
            seen_bm_types.contains(expected_tag),
            "expected handler emission for {expected_tag}, got {seen_bm_types:?}"
        );
    }
    notifs.extend(sh_notifs);

    let registry = all_registered_notifications();
    let target_events = [
        "OnChannelJoined",
        "OnCorporationRecruitmentAdChanged",
        "OnOrganizationContactsUpdated",
        "OnTradeOffer",
        "OnTradeMoneyOffer",
        "OnSpecialFX",
        "OnProgressionRoomJoined",
        "OnSharedBookmarksFolderUpdated",
    ];
    for ev in target_events {
        let entry = registry
            .iter()
            .find(|e| e.event == ev)
            .unwrap_or_else(|| panic!("missing registry entry for {ev}"));
        let matched: Vec<_> = notifs.iter().filter(|n| n.event == ev).collect();
        assert!(
            !matched.is_empty(),
            "expected at least one handler-emitted {ev} notification"
        );
        for n in matched {
            check_notification_shape(entry, &n.args)
                .unwrap_or_else(|e| panic!("{ev} failed notify_shape_check: {e}"));
            let recipient_uid = if n.recipient_char_id == char_a {
                Some(uid_a)
            } else {
                Some(uid_b)
            };
            let (_, re_encoded) = ServerContext::build_macho_notification_packet(
                n.recipient_char_id,
                recipient_uid,
                &n.event,
                &n.id_type,
                n.args.clone(),
            );
            assert_eq!(
                re_encoded, n.marshaled_packet,
                "{ev} wire bytes mismatch"
            );
        }
    }
}

#[tokio::test]
async fn arch_933_t7jb_handlers_emit_canonical_on_target_and_on_godma_ship_effect() {
    use crate::router::notify_registry::all_registered_notifications;
    use crate::router::notify_shape_check::check_notification_shape;
    use eve_db::{InventoryFlag, InventoryItemRecord, TrainedSkillRecord};
    use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
    use eve_machonet::service_roles;
    use eve_sde::attr_ids;
    use glam::DVec3;

    let ctx = test_ctx();
    let char_a = 90_000_001_i64;
    let char_b = 90_000_002_i64;
    let sys_id = 30_000_142_u32;
    let ship_a = 933_720_001_i64;
    let ship_b = 933_720_002_i64;
    let ab_id = 933_720_003_i64;
    let miner_id = 933_720_004_i64;

    let (uid_a, uid_b, corp_a, corp_b) = ctx.db.with_mut_snapshot(|snap| {
        let mut ca = snap.characters[&char_a].clone();
        ca.station_id = None;
        ca.structure_id = None;
        ca.solar_system_id = sys_id;
        ca.active_ship_id = ship_a;
        let uid_a = ca.user_id;
        let corp_a = ca.corporation_id;
        snap.characters.insert(char_a, ca.clone());

        let uid_b = snap.characters.get(&char_b).map_or(502, |c| c.user_id);
        let mut cb = snap.characters.get(&char_b).cloned().unwrap_or(ca);
        cb.character_id = char_b;
        cb.user_id = uid_b;
        cb.station_id = None;
        cb.structure_id = None;
        cb.solar_system_id = sys_id;
        cb.active_ship_id = ship_b;
        let corp_b = cb.corporation_id;
        snap.characters.insert(char_b, cb);

        let sk_a = snap.skills.entry(char_a).or_default();
        for tid in [587_u32, 439, 483] {
            if let Some(ty) = ctx.sde.types.get(&tid) {
                for sa in [
                    attr_ids::REQUIRED_SKILL_1,
                    attr_ids::REQUIRED_SKILL_2,
                    attr_ids::REQUIRED_SKILL_3,
                ] {
                    if let Some(&sid_f) = ty.default_attributes.get(&sa) {
                        let sid = sid_f as u32;
                        if sid > 0 {
                            sk_a.insert(
                                sid,
                                TrainedSkillRecord {
                                    type_id: sid,
                                    level: 5,
                                    skill_points: 256_000.0,
                                },
                            );
                        }
                    }
                }
            }
        }
        sk_a.insert(
            3418,
            TrainedSkillRecord {
                type_id: 3418,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        sk_a.insert(
            3449,
            TrainedSkillRecord {
                type_id: 3449,
                level: 5,
                skill_points: 256_000.0,
            },
        );
        sk_a.insert(
            3450,
            TrainedSkillRecord {
                type_id: 3450,
                level: 5,
                skill_points: 256_000.0,
            },
        );

        for (iid, tid, owner, loc, flag) in [
            (ship_a, 587_u32, char_a, i64::from(sys_id), InventoryFlag::None),
            (ship_b, 587_u32, char_b, i64::from(sys_id), InventoryFlag::None),
            (ab_id, 439_u32, char_a, ship_a, InventoryFlag::MedSlot0),
            (miner_id, 483_u32, char_a, ship_a, InventoryFlag::HiSlot0),
        ] {
            snap.items.insert(
                iid,
                InventoryItemRecord {
                    item_id: iid,
                    type_id: tid,
                    owner_id: owner,
                    location_id: loc,
                    flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
        }
        snap.module_online_states.insert(ab_id, false);
        snap.module_online_states.insert(miner_id, true);
        (uid_a, uid_b, corp_a, corp_b)
    });

    let now = ctx.now_unix();
    ctx.db
        .acquire_online_lock(uid_a, 93_373, Some(char_a), false, now)
        .expect("online lock A");
    ctx.db
        .acquire_online_lock(uid_b, 93_374, Some(char_b), false, now)
        .expect("online lock B");

    let sys = ctx.systems.get_or_spawn(sys_id);
    for (sid, owner, pos) in [
        (ship_a, char_a, DVec3::ZERO),
        (ship_b, char_b, DVec3::new(3_000.0, 0.0, 0.0)),
    ] {
        let mut cs = CombatState::default();
        cs.capacitor = 1_000.0;
        cs.max_capacitor = 1_000.0;
        cs.clear_action_invuln();
        let _ = sys
            .spawn_ball_with_meta(
                Ball {
                    id: sid,
                    type_id: 587,
                    position: pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 365.0,
                    inertia: 3.0,
                    mass: 1_067_000.0,
                    radius: 35.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                cs,
                SlimItemMeta {
                    owner_id: owner,
                    char_id: Some(owner),
                    ..Default::default()
                },
            )
            .await;
    }

    let mut sess_a = SessionState::new(93_373);
    sess_a.user_id = Some(uid_a);
    sess_a.character_id = Some(char_a);
    sess_a.corporation_id = Some(corp_a);
    sess_a.solar_system_id = Some(sys_id);
    sess_a.ship_id = Some(ship_a);
    sess_a.role = service_roles::ROLE_PLAYER_DEFAULT;

    let mut sess_b = SessionState::new(93_374);
    sess_b.user_id = Some(uid_b);
    sess_b.character_id = Some(char_b);
    sess_b.corporation_id = Some(corp_b);
    sess_b.solar_system_id = Some(sys_id);
    sess_b.ship_id = Some(ship_b);
    sess_b.role = service_roles::ROLE_PLAYER_DEFAULT;

    let kw = HashMap::new();
    ctx.drain_notifications_for_char(char_a);
    ctx.drain_notifications_for_char(char_b);

    // 1. AddTarget emits (1, []) reply, zero OnTarget("locking"), and canonical OnTarget("otheradd", ship_a, None)
    let add_rep = ctx
        .dispatch_rpc(
            &mut sess_a,
            "dogmaIM",
            None,
            "AddTarget",
            &[PyRep::Integer(ship_b)],
            &kw,
            None,
        )
        .await
        .expect("AddTarget");
    assert_eq!(
        add_rep,
        PyRep::Tuple(vec![PyRep::Integer(1), PyRep::List(Vec::new())])
    );
    let add_notifs_a = ctx.drain_notifications_for_char(char_a);
    assert!(
        !add_notifs_a.iter().any(|n| n.event == "OnTarget"),
        "AddTarget must never emit OnTarget(\"locking\"): {add_notifs_a:?}"
    );
    let add_notifs_b = ctx.drain_notifications_for_char(char_b);
    assert!(
        add_notifs_b.iter().any(|n| {
            n.event == "OnTarget"
                && n.args
                    == vec![
                        PyRep::String("otheradd".into()),
                        PyRep::Integer(ship_a),
                        PyRep::None,
                    ]
        }),
        "target must receive canonical 3-arg OnTarget(\"otheradd\", ship_a, None): {add_notifs_b:?}"
    );

    // Complete lock then RemoveTarget -> canonical OnTarget("lost", ship_b, None)
    for _ in 0..8 {
        let _ = sys.step_manual(1.0).await;
    }
    ctx.drain_notifications_for_char(char_a);
    ctx.drain_notifications_for_char(char_b);
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "RemoveTarget",
        &[PyRep::Integer(ship_b)],
        &kw,
        None,
    )
    .await
    .expect("RemoveTarget");
    let rem_notifs_a = ctx.drain_notifications_for_char(char_a);
    assert!(
        rem_notifs_a.iter().any(|n| {
            n.event == "OnTarget"
                && n.args
                    == vec![
                        PyRep::String("lost".into()),
                        PyRep::Integer(ship_b),
                        PyRep::None,
                    ]
        }),
        "RemoveTarget must emit canonical 3-arg OnTarget(\"lost\", ship_b, None): {rem_notifs_a:?}"
    );

    // 2. SetModuleOnline + Activate + Deactivate + mining emitter -> canonical 11-arg OnGodmaShipEffect
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "SetModuleOnline",
        &[PyRep::Integer(ship_a), PyRep::Integer(ab_id)],
        &kw,
        None,
    )
    .await
    .expect("SetModuleOnline");
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(ab_id),
            PyRep::String("moduleBonusAfterburner".into()),
            PyRep::None,
            PyRep::Integer(1),
        ],
        &kw,
        None,
    )
    .await
    .expect("Activate 1MN Afterburner I");
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "Deactivate",
        &[
            PyRep::Integer(ab_id),
            PyRep::String("moduleBonusAfterburner".into()),
        ],
        &kw,
        None,
    )
    .await
    .expect("Deactivate 1MN Afterburner I");
    let asteroid_id = 933_720_005_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.asteroids.insert(
            asteroid_id,
            eve_db::AsteroidRecord {
                asteroid_id,
                solar_system_id: sys_id,
                belt_id: 40_009_001,
                type_id: 1230,
                quantity: 10_000,
                initial_quantity: 10_000,
                position: (2_000.0, 0.0, 0.0),
                radius: 500.0,
            },
        );
    });
    let _ = sys
        .spawn_ball_with_meta(
            Ball {
                id: asteroid_id,
                type_id: 1230,
                position: DVec3::new(2_000.0, 0.0, 0.0),
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            CombatState::default(),
            SlimItemMeta {
                owner_id: 0,
                char_id: None,
                ..Default::default()
            },
        )
        .await;
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "AddTarget",
        &[PyRep::Integer(asteroid_id)],
        &kw,
        None,
    )
    .await
    .expect("AddTarget asteroid");
    for _ in 0..8 {
        let _ = sys.step_manual(1.0).await;
    }
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "Activate",
        &[
            PyRep::Integer(miner_id),
            PyRep::String("miningLaser".into()),
            PyRep::Integer(asteroid_id),
        ],
        &kw,
        None,
    )
    .await
    .expect("Activate Miner I");
    ctx.dispatch_rpc(
        &mut sess_a,
        "dogmaIM",
        None,
        "Deactivate",
        &[
            PyRep::Integer(miner_id),
            PyRep::String("miningLaser".into()),
        ],
        &kw,
        None,
    )
    .await
    .expect("Deactivate Miner I");

    let mut godma_notifs = ctx.drain_notifications_for_char(char_a);
    godma_notifs.retain(|n| n.event == "OnGodmaShipEffect");
    assert!(
        godma_notifs.len() >= 5,
        "expected >= 5 OnGodmaShipEffect emissions across handlers, got {}",
        godma_notifs.len()
    );

    let registry = all_registered_notifications();
    let target_entry = registry
        .iter()
        .find(|e| e.event == "OnTarget")
        .expect("OnTarget registered");
    let godma_entry = registry
        .iter()
        .find(|e| e.event == "OnGodmaShipEffect")
        .expect("OnGodmaShipEffect registered");

    for n in add_notifs_b.iter().chain(rem_notifs_a.iter()).filter(|n| n.event == "OnTarget") {
        assert_eq!(n.args.len(), 3, "OnTarget must be 3-arg: {:?}", n.args);
        assert!(
            matches!(n.args[0].as_str(), Some("add" | "clear" | "lost" | "otheradd" | "otherlost")),
            "unexpected OnTarget what: {:?}",
            n.args[0]
        );
        assert!(n.args[1].as_i64().is_some());
        assert!(matches!(n.args[2], PyRep::None | PyRep::String(_)));
        check_notification_shape(target_entry, &n.args)
            .unwrap_or_else(|e| panic!("OnTarget failed notify_shape_check: {e}"));
    }

    for n in &godma_notifs {
        assert_eq!(n.args.len(), 11, "OnGodmaShipEffect must be 11-arg: {:?}", n.args);
        assert!(n.args[1].as_i64().is_some(), "effectID must be integer: {:?}", n.args[1]);
        assert!(
            n.args[2].as_i64().is_some_and(|ft| ft > i64::from(i32::MAX)),
            "t must be Win32 SimFileTime: {:?}",
            n.args[2]
        );
        assert!(
            matches!(&n.args[5], PyRep::Tuple(t) if t.len() == 7),
            "environment must be 7-tuple: {:?}",
            n.args[5]
        );
        assert!(
            n.args[6].as_i64().is_some_and(|ft| ft > i64::from(i32::MAX)),
            "startTime must be Win32 SimFileTime: {:?}",
            n.args[6]
        );
        assert!(
            matches!(n.args[7], PyRep::Real(d) if d.is_finite() && d >= 0.0),
            "duration must be finite non-negative PyRep::Real: {:?}",
            n.args[7]
        );
        assert!(matches!(n.args[10], PyRep::None | PyRep::Integer(_)));
        check_notification_shape(godma_entry, &n.args)
            .unwrap_or_else(|e| panic!("OnGodmaShipEffect failed notify_shape_check: {e}"));
    }
    assert!(
        godma_notifs.iter().any(|n| n.args[0] == PyRep::Integer(miner_id) && n.args[7] == PyRep::Real(15_000.0)),
        "mining OnGodmaShipEffect must carry Miner I SDE PyRep::Real(15_000.0) duration: {godma_notifs:?}"
    );
}
