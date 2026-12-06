//! Targeted boundary, boolean, and arithmetic mutant-killing unit tests for Wave 4
//! GH issues (`#758`, `#761`, `#789`–`#795`, `#799`, `#801`–`#804`).

#![forbid(unsafe_code)]

use crate::router::{
    binding::special_fx_guid_for_module_sde,
    cache_notifications::NotificationTarget,
    rpc_registry::RpcDispatchHandler,
    ServerContext,
};
use eve_db::KillmailRecord;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{DogmaEffectType, EffectId, GroupId, InvType, SdeRegistry, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

async fn invoke_registered_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let entry = ctx
        .rpc_registry
        .lookup(service, method)
        .unwrap_or_else(|| panic!("missing registered RpcEntry for {service}.{method}"));
    match entry.handler {
        RpcDispatchHandler::Sync(f) => f(ctx, session, service, method, args, kwargs)
            .expect("handler must return Some"),
        RpcDispatchHandler::SyncReadOnlySession(f) => f(ctx, session, service, method, args, kwargs)
            .expect("handler must return Some"),
        RpcDispatchHandler::SyncNoKwargs(f) => {
            f(ctx, session, service, method, args).expect("handler must return Some")
        }
        RpcDispatchHandler::SyncNoService(f) => {
            f(ctx, session, method, args, kwargs).expect("handler must return Some")
        }
        RpcDispatchHandler::SyncCallerTrace(f) => {
            f(ctx, session, service, method, args, kwargs, None).expect("handler must return Some")
        }
        RpcDispatchHandler::Async(f) => f(ctx, session, service, method, args, kwargs)
            .await
            .expect("handler must return Some"),
        RpcDispatchHandler::BoundAsync(f) => f(ctx, session, None, service, method, args, kwargs)
            .await
            .expect("handler must return Some"),
        other => panic!("unexpected handler kind for {service}.{method}: {other:?}"),
    }
}

fn invoke_registered_sync_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let entry = ctx
        .rpc_registry
        .lookup(service, method)
        .unwrap_or_else(|| panic!("missing registered RpcEntry for {service}.{method}"));
    match entry.handler {
        RpcDispatchHandler::Sync(f) => f(ctx, session, service, method, args, kwargs)
            .expect("handler must return Some"),
        other => panic!("expected Sync handler for {service}.{method}: {other:?}"),
    }
}

fn insert_test_type(
    sde: &mut SdeRegistry,
    type_id: TypeId,
    group_id: GroupId,
    name: &str,
    default_effect_id: Option<EffectId>,
    effect_ids: Vec<EffectId>,
) {
    sde.types.insert(
        type_id,
        InvType {
            type_id,
            group_id,
            category_id: 7,
            name: name.to_string(),
            mass: 1.0,
            volume: 1.0,
            capacity: 0.0,
            radius: 1.0,
            base_price: 100.0,
            published: true,
            portion_size: 1,
            market_group_id: None,
            race_id: None,
            faction_id: None,
            variation_parent_type_id: None,
            description_id: None,
            icon_id: None,
            graphic_id: None,
            sound_id: None,
            meta_group_id: None,
            meta_level: None,
            tech_level: None,
            default_effect_id,
            description: String::new(),
            effect_ids,
            default_attributes: HashMap::new(),
        },
    );
}

#[test]
fn special_fx_guid_for_module_sde_covers_all_groups_effects_and_fallbacks() {
    let mut sde = SdeRegistry::default();

    // 1. Mining exclusions: group_id, effect_id, and effect_name
    for (idx, &gid) in [54_u32, 464, 483, 737, 2004, 4138].iter().enumerate() {
        let tid = 900_000 + idx as u32;
        insert_test_type(&mut sde, tid, gid, "Miner", None, vec![]);
        assert_eq!(
            special_fx_guid_for_module_sde(&sde, tid, 0, Some("targetAttack")),
            None,
            "mining group_id={gid} must return None"
        );
    }
    insert_test_type(&mut sde, 900_010, 1, "Generic", None, vec![]);
    for eid in [17_i64, 67, 2726] {
        assert_eq!(
            special_fx_guid_for_module_sde(&sde, 900_010, eid, None),
            None,
            "mining effect_id={eid} must return None"
        );
    }
    for ename in ["miningLaser", "miningClouds", "mining"] {
        assert_eq!(
            special_fx_guid_for_module_sde(&sde, 900_010, 0, Some(ename)),
            None,
            "mining effect_name={ename} must return None"
        );
    }

    // 2. Cloak by group_id == 330 or case-insensitive "cloak" in effect_name
    insert_test_type(&mut sde, 900_020, 330, "Prototype Cloak", None, vec![]);
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_020, 0, None),
        Some(("effects.Cloak".to_string(), false))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_010, 0, Some("CloakingDeviceII")),
        Some(("effects.Cloak".to_string(), false))
    );

    // 3. Hybrid, Projectile, and Laser turrets
    insert_test_type(&mut sde, 900_030, 74, "Hybrid Turret", None, vec![]);
    insert_test_type(&mut sde, 900_031, 53, "Heavy Ion Blaster II", None, vec![]);
    insert_test_type(&mut sde, 900_032, 53, "425mm Railgun II", None, vec![]);
    insert_test_type(&mut sde, 900_033, 53, "Mega Pulse Laser II", None, vec![]);
    insert_test_type(&mut sde, 900_034, 55, "800mm Repeating Cannon II", None, vec![]);
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_030, 0, None),
        Some(("effects.HybridFired".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_010, 0, Some("hybridFired")),
        Some(("effects.HybridFired".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_031, 0, None),
        Some(("effects.HybridFired".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_032, 0, None),
        Some(("effects.HybridFired".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_033, 0, None),
        Some(("effects.Laser".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_010, 0, Some("targetAttack")),
        Some(("effects.Laser".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_034, 0, None),
        Some(("effects.ProjectileFired".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_010, 0, Some("projectileFired")),
        Some(("effects.ProjectileFired".to_string(), true))
    );

    // 4. SDE effect.guid resolution: explicit effect_id > 0 vs fallback default_effect_id when <= 0
    sde.effects.insert(
        500,
        DogmaEffectType {
            effect_id: 500,
            name: "sphereLaunch".to_string(),
            is_offensive: true,
            guid: Some(" effects.WarpDisruptSphere , trailing ".to_string()),
            ..Default::default()
        },
    );
    sde.effects.insert(
        501,
        DogmaEffectType {
            effect_id: 501,
            name: "triage".to_string(),
            is_offensive: false,
            guid: Some("effects.TriageMode".to_string()),
            ..Default::default()
        },
    );
    sde.effects.insert(
        502,
        DogmaEffectType {
            effect_id: 502,
            name: "nonEffectsPrefix".to_string(),
            is_offensive: true,
            guid: Some("custom.NotAnEffectsGuid".to_string()),
            ..Default::default()
        },
    );
    insert_test_type(&mut sde, 900_040, 9999, "DefaultGuidMod", Some(501), vec![501]);
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_040, 500, None),
        Some(("effects.WarpDisruptSphere".to_string(), true))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_040, 0, None),
        Some(("effects.TriageMode".to_string(), false))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_040, -1, None),
        Some(("effects.TriageMode".to_string(), false))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_040, 502, None),
        None
    );

    // 5. All group_id arms (including MWD vs AB on group 46 and missile group boundaries)
    let group_cases: &[(u32, &str, bool)] = &[
        (65, "effects.ModifyTargetSpeed", true),
        (52, "effects.WarpScramble", true),
        (201, "effects.ElectronicAttributeModifyTarget", true),
        (208, "effects.ElectronicAttributeModifyTarget", true),
        (291, "effects.ElectronicAttributeModifyTarget", true),
        (842, "effects.ElectronicAttributeModifyTarget", true),
        (379, "effects.TargetPaint", true),
        (71, "effects.EnergyDestabilization", true),
        (68, "effects.EnergyVampire", true),
        (40, "effects.ShieldBoosting", false),
        (1156, "effects.ShieldBoosting", false),
        (62, "effects.ArmorRepair", false),
        (1199, "effects.ArmorRepair", false),
        (506, "effects.MissileDeployment", true),
        (507, "effects.MissileDeployment", true),
        (508, "effects.MissileDeployment", true),
        (509, "effects.MissileDeployment", true),
        (510, "effects.MissileDeployment", true),
        (511, "effects.MissileDeployment", true),
        (524, "effects.MissileDeployment", true),
        (1245, "effects.MissileDeployment", true),
    ];
    for (idx, &(gid, expected_guid, expected_off)) in group_cases.iter().enumerate() {
        let tid = 900_100 + idx as u32;
        insert_test_type(&mut sde, tid, gid, "GroupMod", None, vec![]);
        assert_eq!(
            special_fx_guid_for_module_sde(&sde, tid, 0, None),
            Some((expected_guid.to_string(), expected_off)),
            "group_id={gid}"
        );
    }
    insert_test_type(&mut sde, 900_190, 505, "BelowMissileRange", None, vec![]);
    insert_test_type(&mut sde, 900_191, 512, "AboveMissileRange", None, vec![]);
    assert_eq!(special_fx_guid_for_module_sde(&sde, 900_190, 0, None), None);
    assert_eq!(special_fx_guid_for_module_sde(&sde, 900_191, 0, None), None);

    // Group 46: MWD by eff_name, by effect_ids containing 6730, by name containing "microwarp", else Afterburner
    insert_test_type(&mut sde, 900_200, 46, "10MN Prop Mod", None, vec![]);
    insert_test_type(&mut sde, 900_201, 46, "10MN Prop Mod", None, vec![6730]);
    insert_test_type(&mut sde, 900_202, 46, "50MN Microwarpdrive II", None, vec![]);
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_200, 0, None),
        Some(("effects.Afterburner".to_string(), false))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_200, 0, Some("moduleBonusMicrowarpdrive")),
        Some(("effects.MicroWarpDrive".to_string(), false))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_201, 0, None),
        Some(("effects.MicroWarpDrive".to_string(), false))
    );
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_202, 0, None),
        Some(("effects.MicroWarpDrive".to_string(), false))
    );

    // 6. Fallback eff_name match arms when group_id is unrecognized
    let eff_name_cases: &[(&str, &str, bool)] = &[
        ("remoteWebifierFalloff", "effects.ModifyTargetSpeed", true),
        ("modifyTargetSpeed2", "effects.ModifyTargetSpeed", true),
        ("decreaseTargetSpeed", "effects.ModifyTargetSpeed", true),
        ("warpScramble", "effects.WarpScramble", true),
        ("warpScrambleForEntity", "effects.WarpScramble", true),
        ("warpScrambleBlockMWDWithNPCEffect", "effects.WarpScramble", true),
        ("remoteSensorDampFalloff", "effects.ElectronicAttributeModifyTarget", true),
        ("remoteECMFalloff", "effects.ElectronicAttributeModifyTarget", true),
        (
            "structureModuleEffectRemoteSensorDampener",
            "effects.ElectronicAttributeModifyTarget",
            true,
        ),
        ("remoteWeaponDisruptFalloff", "effects.ElectronicAttributeModifyTarget", true),
        ("ewTargetPaint", "effects.TargetPaint", true),
        ("remoteTargetPaintFalloff", "effects.TargetPaint", true),
        ("energyDestabilizationNew", "effects.EnergyDestabilization", true),
        ("energyNeutralizerFalloff", "effects.EnergyDestabilization", true),
        ("energyVampire", "effects.EnergyVampire", true),
        ("energyNosferatuFalloff", "effects.EnergyVampire", true),
        ("moduleBonusMicrowarpdrive", "effects.MicroWarpDrive", false),
        ("moduleBonusAfterburner", "effects.Afterburner", false),
        ("speedBoost", "effects.Afterburner", false),
        ("shieldBoosting", "effects.ShieldBoosting", false),
        ("fueledShieldBoosting", "effects.ShieldBoosting", false),
        ("armorRepair", "effects.ArmorRepair", false),
        ("fueledArmorRepair", "effects.ArmorRepair", false),
    ];
    for &(ename, expected_guid, expected_off) in eff_name_cases {
        assert_eq!(
            special_fx_guid_for_module_sde(&sde, 900_010, 0, Some(ename)),
            Some((expected_guid.to_string(), expected_off)),
            "eff_name={ename}"
        );
    }
    assert_eq!(
        special_fx_guid_for_module_sde(&sde, 900_010, 0, Some("online")),
        None
    );
}

#[test]
fn resolve_missing_dynamic_ship_stub_type_id_boundaries_and_killmail_tiebreakers() {
    use crate::router::binding::binding_helpers::resolve_missing_dynamic_ship_stub_type_id;

    let ctx = ServerContext::new();
    let char_id = 90_000_001_i64;

    // 1. Exact item_id range boundaries: 200_000_000..1_000_000_000_000
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, 199_999_999),
        None
    );
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, 200_000_000),
        Some(670)
    );
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, 999_999_999_999),
        Some(670)
    );
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, 1_000_000_000_000),
        None
    );

    // 2. Exact char_id <= 0 boundaries
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, 0, 200_000_000),
        None
    );
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, -1, 200_000_000),
        None
    );
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, 1, 200_000_000),
        Some(670)
    );

    // 3. Existing item in snap.items returns None
    let existing_id = 200_555_001_i64;
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            existing_id,
            eve_db::InventoryItemRecord {
                item_id: existing_id,
                type_id: 587,
                owner_id: char_id,
                location_id: 30_000_142,
                flag: eve_db::InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        // Killmail with ship_type_id == 0 must be ignored
        snap.killmails.insert(
            1,
            KillmailRecord {
                kill_id: 1,
                solar_system_id: 30_000_142,
                killed_unix: 9_999_999_999,
                victim_character_id: char_id,
                victim_corp_id: 1_000_009,
                victim_alliance_id: None,
                ship_type_id: 0,
                ..Default::default()
            },
        );
        // Killmail for another character must be ignored
        snap.killmails.insert(
            2,
            KillmailRecord {
                kill_id: 2,
                solar_system_id: 30_000_142,
                killed_unix: 9_999_999_999,
                victim_character_id: char_id + 1,
                victim_corp_id: 1_000_009,
                victim_alliance_id: None,
                ship_type_id: 621,
                ..Default::default()
            },
        );
    });
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, existing_id),
        None
    );
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, 200_555_002),
        Some(670)
    );

    // 4. Max by (killed_unix, kill_id) tie-breaking
    ctx.db.with_mut_snapshot(|snap| {
        for (kid, ts, stid) in [(10_i64, 1_000_u64, 587_u32), (11, 2_000, 621), (12, 2_000, 645)] {
            snap.killmails.insert(
                kid,
                KillmailRecord {
                    kill_id: kid,
                    solar_system_id: 30_000_142,
                    killed_unix: ts,
                    victim_character_id: char_id,
                    victim_corp_id: 1_000_009,
                    victim_alliance_id: None,
                    ship_type_id: stid,
                    ..Default::default()
                },
            );
        }
    });
    assert_eq!(
        resolve_missing_dynamic_ship_stub_type_id(&ctx, char_id, 200_555_002),
        Some(645)
    );
}

#[test]
fn on_module_attribute_changes_notify_and_client_compat_boundaries() {
    let ctx = ServerContext::new();
    let cid = 90_000_001_i64;
    let uid = ctx.db.with_snapshot(|s| s.characters[&cid].user_id);
    let _ = ctx
        .db
        .acquire_online_lock(uid, 501, Some(cid), false, ctx.now_unix());
    let _ = ctx.drain_notifications_for_char(cid);

    // 1. ServerContext::notify fills t[1] when None and t[4] when Integer(0),
    //    but preserves existing non-None t[1] and non-zero t[4]
    let tup_fill = PyRep::Tuple(vec![
        PyRep::String("OnModuleAttributeChanges".into()),
        PyRep::None,
        PyRep::Integer(1001),
        PyRep::Integer(6),
        PyRep::Integer(0),
        PyRep::Real(10.0),
        PyRep::Real(5.0),
        PyRep::None,
    ]);
    let tup_keep = PyRep::Tuple(vec![
        PyRep::String("OnModuleAttributeChanges".into()),
        PyRep::Integer(777_888),
        PyRep::Integer(1002),
        PyRep::Integer(6),
        PyRep::Integer(123_456_789),
        PyRep::Real(10.0),
        PyRep::Real(5.0),
        PyRep::None,
    ]);
    let sent = ctx.notify(
        NotificationTarget::Character(cid),
        "OnModuleAttributeChanges",
        "charid",
        vec![PyRep::List(vec![tup_fill, tup_keep])],
    );
    assert_eq!(sent.len(), 1);
    let PyRep::List(ref items) = sent[0].args[0] else {
        panic!("expected List");
    };
    let PyRep::Tuple(ref t0) = items[0] else {
        panic!("expected Tuple 0");
    };
    let PyRep::Tuple(ref t1) = items[1] else {
        panic!("expected Tuple 1");
    };
    assert_eq!(t0[1], PyRep::Integer(cid));
    assert!(t0[4].as_i64().unwrap_or(0) > 0);
    assert_eq!(t1[1], PyRep::Integer(777_888));
    assert_eq!(t1[4], PyRep::Integer(123_456_789));
}

#[tokio::test]
async fn agent_mission_objective_compat_boundaries() {
    use crate::services::mission_fixture::{self, MissionFixture};

    // 1. Direct MachoNet dispatch (`agentMgr.GetMissionObjectiveInfo`) verifies combat deadspace
    //    dungeon emits `stationID == None` / `typeID == 5` / `locationID == sys_id` and courier
    //    transport `hasCargo` transitions across Offered -> Accepted -> Completed.
    let obj_ctx = ServerContext::new().with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED);
    let obj_char_id = 90_000_001_i64;
    let ag = obj_ctx
        .sde
        .agents
        .values()
        .filter(|a| {
            a.agent_type_id == 2
                && a.division_id == 24
                && a.station_id.is_some()
                && a.solar_system_id.is_some()
        })
        .min_by_key(|a| a.agent_id)
        .cloned()
        .expect("SDE security agent");
    let obj_sys = ag.solar_system_id.unwrap();
    let obj_st = ag.station_id.unwrap();
    let dest_st = obj_ctx
        .sde
        .stations
        .values()
        .find(|s| s.station_id != obj_st)
        .map(|s| s.station_id)
        .unwrap_or(obj_st);
    let combat_mid = obj_ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            !m.is_courier
                && !ct.contains("Mining")
                && !ct.contains("Trade")
                && !ct.contains("Heraldry")
                && (ct.contains("Kill") || ct.contains("Encounter"))
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .expect("SDE combat mission");
    let courier_mid = obj_ctx
        .sde
        .missions
        .values()
        .filter(|m| {
            let ct = m.content_template.as_deref().unwrap_or_default();
            m.is_courier && !ct.contains("Trade") && !ct.contains("Heraldry")
        })
        .min_by_key(|m| m.mission_id)
        .map(|m| m.mission_id)
        .expect("SDE courier mission");
    let (obj_uid, obj_corp) = obj_ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&obj_char_id).unwrap();
        ch.solar_system_id = obj_sys;
        ch.station_id = Some(obj_st);
        let uid = ch.user_id;
        let cid = ch.corporation_id;
        mission_fixture::insert(
            snap,
            MissionFixture::accepted(obj_char_id, combat_mid, ag.agent_id, obj_sys)
                .current_room_id(1)
                .npcs_remaining(2),
        );
        (uid, cid)
    });
    let mut obj_sess = SessionState {
        session_id: 758_001,
        user_id: Some(obj_uid),
        character_id: Some(obj_char_id),
        corporation_id: Some(obj_corp),
        solar_system_id: Some(obj_sys),
        station_id: Some(obj_st),
        ..Default::default()
    };
    let obj_kw = HashMap::new();
    let combat_wire = obj_ctx
        .dispatch_rpc(
            &mut obj_sess,
            "agentMgr",
            None,
            "GetMissionObjectiveInfo",
            &[PyRep::Integer(ag.agent_id), PyRep::Integer(combat_mid as i64)],
            &obj_kw,
            Some("machoNet:26000"),
        )
        .await
        .expect("combat GetMissionObjectiveInfo");
    let Some(PyRep::List(dungeons)) = combat_wire.dict_get("dungeons") else {
        panic!("expected dungeons list");
    };
    assert_eq!(dungeons.len(), 1);
    assert_eq!(dungeons[0].dict_get("stationID"), Some(&PyRep::None));
    assert_eq!(dungeons[0].dict_get("typeID"), Some(&PyRep::Integer(5)));
    assert_eq!(dungeons[0].dict_get("locationID"), Some(&PyRep::Integer(i64::from(obj_sys))));
    assert_eq!(dungeons[0].dict_get("solarsystemID"), Some(&PyRep::Integer(i64::from(obj_sys))));
    assert_eq!(dungeons[0].dict_get("completed"), Some(&PyRep::Bool(false)));

    let now0 = obj_ctx.now_unix();
    let courier_cargo_iid = 919_880_001_i64;
    for (m_state_str, seed_cargo, expected_has_cargo, expected_comp) in [
        ("Offered", false, false, 0_i64),
        ("Accepted", false, false, 0_i64),
        ("Accepted", true, true, 0_i64),
        ("Completed", false, true, 1_i64),
        ("Failed", false, false, 0_i64),
    ] {
        obj_ctx.db.with_mut_snapshot(|snap| {
            snap.items.remove(&courier_cargo_iid);
            snap.item_custom_names.remove(&courier_cargo_iid);
            let mut fx = MissionFixture::new(obj_char_id, courier_mid, ag.agent_id, obj_sys, m_state_str)
                .current_room_id(1)
                .offered_at_unix(now0)
                .offer_expiry_unix(now0 + 86_400)
                .accepted_at_unix((m_state_str != "Offered").then_some(now0))
                .accept_expiry_unix((m_state_str != "Offered").then_some(now0 + 86_400))
                .origin_station_id(Some(obj_st))
                .destination_station_id(Some(dest_st))
                .required_delivery_type_id(Some(34))
                .required_delivery_qty(10);
            if seed_cargo {
                fx = fx
                    .granted_courier_item_id(Some(courier_cargo_iid))
                    .granted_courier_qty(10);
                snap.items.insert(
                    courier_cargo_iid,
                    eve_db::InventoryItemRecord {
                        item_id: courier_cargo_iid,
                        type_id: 34,
                        owner_id: obj_char_id,
                        location_id: dest_st,
                        flag: eve_db::InventoryFlag::Hangar,
                        quantity: 10,
                        singleton: false,
                        version: 1,
                        ..Default::default()
                    },
                );
                snap.item_custom_names.insert(
                    courier_cargo_iid,
                    format!("courier_cargo:{obj_char_id}:{courier_mid}"),
                );
            }
            mission_fixture::insert(snap, fx);
        });
        let courier_wire = obj_ctx
            .dispatch_rpc(
                &mut obj_sess,
                "agentMgr",
                None,
                "GetMissionObjectiveInfo",
                &[PyRep::Integer(ag.agent_id), PyRep::Integer(courier_mid as i64)],
                &obj_kw,
                Some("machoNet:26000"),
            )
            .await
            .expect("courier GetMissionObjectiveInfo");
        assert_eq!(
            courier_wire.dict_get("completionStatus"),
            Some(&PyRep::Integer(expected_comp))
        );
        assert_eq!(
            courier_wire.dict_get("dungeons"),
            Some(&PyRep::List(Vec::new()))
        );
        let Some(PyRep::List(objs)) = courier_wire.dict_get("objectives") else {
            panic!("expected objectives");
        };
        assert_eq!(objs.len(), 2);
        let PyRep::Tuple(ref transport_tup) = objs[1] else {
            panic!("expected transport tuple");
        };
        assert_eq!(transport_tup[0], PyRep::String("transport".into()));
        let PyRep::Tuple(ref transport_data) = transport_tup[1] else {
            panic!("expected transport data");
        };
        assert_eq!(
            transport_data[4].dict_get("hasCargo"),
            Some(&PyRep::Bool(expected_has_cargo))
        );
    }
}

#[tokio::test]
async fn fw_hq_system_ids_and_fleet_member_opt_outs_boundaries() {
    // 1. fleet_social_notify::member_opt_outs booleans
    for (warp, regroup, conduit) in [(true, false, true), (false, true, false)] {
        let m = eve_db::FleetMemberRecord {
            character_id: 90_000_001,
            role: eve_db::FleetRole::SquadMember,
            wing_id: Some(1),
            squad_id: Some(1),
            job: 0,
            role_name: String::new(),
            takes_fleet_warp: warp,
            accepts_conduit_jumps: conduit,
            accepts_regroup: regroup,
            join_time_unix: 1_700_000_000,
        };
        let opt = crate::services::notify_emitters_fleet_combat::member_opt_outs(&m);
        assert_eq!(opt.dict_get("acceptsFleetWarp"), Some(&PyRep::Bool(warp)));
        assert_eq!(
            opt.dict_get("acceptsFleetRegroups"),
            Some(&PyRep::Bool(regroup))
        );
        assert_eq!(opt.dict_get("acceptsRegroup"), Some(&PyRep::Bool(regroup)));
        assert_eq!(
            opt.dict_get("acceptsConduitJumps"),
            Some(&PyRep::Bool(conduit))
        );
    }

    // 2. fwWarzoneSolarsystem.GetHQSystemIDs with filtered vs empty solar_systems
    let mut sde_empty = SdeRegistry::default();
    sde_empty.solar_systems.clear();
    let ctx_empty = ServerContext::with_sde_and_repository(
        Arc::new(sde_empty),
        Arc::new(eve_db::WorldRepository::new_empty()),
    );
    let mut sess = SessionState::default();
    let kw = HashMap::new();
    let all_four = invoke_registered_rpc(
        &ctx_empty,
        &mut sess,
        "fwWarzoneSolarsystem",
        "GetHQSystemIDs",
        &[],
        &kw,
    )
    .await
    .unwrap();
    let PyRep::Dict(entries_four) = all_four else {
        panic!("expected Dict");
    };
    assert_eq!(entries_four.len(), 4);

    // When solar_systems is non-empty and only contains Onnamon (30_045_324), only Caldari (500_001) is retained
    let mut sde_one = SdeRegistry::default();
    let sample_sys = ServerContext::new()
        .sde
        .solar_systems
        .values()
        .min_by_key(|s| s.solar_system_id)
        .cloned()
        .unwrap();
    sde_one.solar_systems.clear();
    sde_one.solar_systems.insert(30_045_324, sample_sys);
    let ctx_one = ServerContext::with_sde_and_repository(
        Arc::new(sde_one),
        Arc::new(eve_db::WorldRepository::new_empty()),
    );
    let filtered = invoke_registered_rpc(
        &ctx_one,
        &mut sess,
        "fwWarzoneSolarsystem",
        "GetHQSystemIDs",
        &[],
        &kw,
    )
    .await
    .unwrap();
    assert_eq!(
        filtered,
        PyRep::Dict(vec![(
            PyRep::Integer(500_001),
            PyRep::Integer(30_045_324)
        )])
    );
}

#[tokio::test]
async fn deactivate_special_fx_and_cycle_deactivation_hook_and_target_char_fallbacks() {
    let ctx = ServerContext::new();
    let char_id = 90_000_001_i64;
    let victim_char = 90_000_002_i64;
    let ship_id = 200_310_001_i64;
    let target_ship_id = 200_310_002_i64;
    let turret_mod_id = 200_310_010_i64;
    let ab_mod_id = 200_310_011_i64;
    let sys_id = 30_000_142_u32;

    // 1. `handle_mining_and_deactivate` ("Deactivate") emits `OnSpecialFX` with `start=0`
    //    for active non-mining modules (`mod_type_opt = Some(tid)`).
    ctx.db.with_mut_snapshot(|snap| {
        snap.items.insert(
            ship_id,
            eve_db::InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: char_id,
                location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::None,
                quantity: -1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for (mid, tid, flag) in [
            (turret_mod_id, 3640_u32, eve_db::InventoryFlag::HiSlot0),
            (ab_mod_id, 434_u32, eve_db::InventoryFlag::MedSlot0),
        ] {
            snap.items.insert(
                mid,
                eve_db::InventoryItemRecord {
                    item_id: mid,
                    type_id: tid,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag,
                    quantity: -1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.module_active_states.insert(mid);
        }
    });
    let mut fit = eve_dogma::ShipFittingEngine::from_sde(ship_id, 587, &ctx.sde);
    for (mid, tid, flag) in [
        (turret_mod_id, 3640_u32, eve_db::InventoryFlag::HiSlot0 as u16),
        (ab_mod_id, 434_u32, eve_db::InventoryFlag::MedSlot0 as u16),
    ] {
        fit.modules.insert(
            mid,
            eve_dogma::FittedModule {
                item_id: mid,
                type_id: tid,
                flag_id: flag,
                state: eve_dogma::ModuleState::Active,
                charge_type_id: None,
                charge_quantity: 0,
                damage_hp: 0.0,
                max_hp: 40.0,
                dynamic_attribute_overrides: HashMap::new(),
            },
        );
    }
    ctx.store_ship_fitting(ship_id, fit);

    let mut sess = SessionState {
        session_id: 1,
        user_id: Some(char_id as u64),
        character_id: Some(char_id),
        corporation_id: Some(1_000_009),
        solar_system_id: Some(sys_id),
        ship_id: Some(ship_id),
        ..Default::default()
    };
    for (sid, cid) in [(501_u64, char_id), (502_u64, victim_char)] {
        let uid = ctx
            .db
            .with_snapshot(|s| s.characters.get(&cid).map(|c| c.user_id).unwrap_or(sid));
        let _ = ctx
            .db
            .acquire_online_lock(uid, sid, Some(cid), false, ctx.now_unix());
    }
    let kw = HashMap::new();
    for (mid, tid, eff_name, exp_guid, exp_off) in [
        (turret_mod_id, 3640_u32, "targetAttack", "effects.HybridFired", true),
        (ab_mod_id, 434_u32, "moduleBonusAfterburner", "effects.Afterburner", false),
    ] {
        let _ = ctx.drain_notifications_for_char(char_id);
        let deact = invoke_registered_rpc(
            &ctx,
            &mut sess,
            "dogmaIM",
            "Deactivate",
            &[PyRep::Integer(mid), PyRep::String(eff_name.into())],
            &kw,
        )
        .await
        .unwrap();
        assert_eq!(deact.dict_get("overloaded"), Some(&PyRep::Bool(false)));
        let notifs = ctx.drain_notifications_for_char(char_id);
        let sfx = notifs
            .iter()
            .find(|n| n.event == "OnSpecialFX")
            .expect("Deactivate must emit OnSpecialFX with start=0");
        assert_eq!(sfx.args.len(), 14);
        assert_eq!(sfx.args[0], PyRep::Integer(ship_id));
        assert_eq!(sfx.args[1], PyRep::Integer(mid));
        assert_eq!(sfx.args[2], PyRep::Integer(i64::from(tid)));
        assert_eq!(sfx.args[3], PyRep::None);
        assert_eq!(sfx.args[4], PyRep::None);
        assert_eq!(sfx.args[5], PyRep::String(exp_guid.into()));
        assert_eq!(sfx.args[6], PyRep::Bool(exp_off));
        assert_eq!(sfx.args[7], PyRep::Integer(0));
        assert_eq!(sfx.args[8], PyRep::Integer(0));
        assert_eq!(sfx.args[9], PyRep::Real(0.0));
        assert_eq!(sfx.args[10], PyRep::Integer(0));
        assert!(sfx.args[11].as_i64().unwrap_or(0) > 0);
        assert_eq!(sfx.args[12], PyRep::Real(0.0));
        assert_eq!(sfx.args[13], PyRep::None);
    }

    // 2. `binding.rs` `set_module_deactivation_hook` (`OnSpecialFX` with `cycle.duration_s * 1000.0`
    //    and `cycle.target_id`) + `cycles.rs` `target_char_id` resolution from `db.characters` / `db.items`.
    //    Ensure both pilots are undocked in `sys_id` so scene-scoped `OnSpecialFX` / `OnDamageMessage` deliver (`#933`/`#1190`).
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
        }
        if let Some(ch) = snap.characters.get_mut(&victim_char) {
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = target_ship_id;
        }
    });
    let handle = ctx.systems.get_or_spawn(sys_id);
    for (bid, cid_opt) in [(ship_id, Some(char_id)), (target_ship_id, None)] {
        handle
            .spawn_ball_with_meta(
                eve_destiny::Ball {
                    id: bid,
                    type_id: 587,
                    position: glam::DVec3::ZERO,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    speed_fraction: 0.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 40.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                eve_destiny::CombatState::new(),
                eve_destiny::SlimItemMeta {
                    group_id: 25,
                    category_id: 6,
                    owner_id: cid_opt.unwrap_or(victim_char),
                    char_id: cid_opt,
                    corp_id: 1_000_009,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    let _ = ctx.drain_notifications_for_char(char_id);
    let _ = ctx.drain_notifications_for_char(victim_char);
    handle
        .add_module_cycle(crate::system_actor::ActiveModuleCycle {
            owner_char_id: Some(char_id),
            ship_id,
            module_id: turret_mod_id,
            module_type_id: 3640,
            effect_name: "targetAttack".into(),
            duration_s: 2.5,
            elapsed_s: 2.0,
            cap_need_per_cycle: 0.0,
            repeat: 0,
            target_id: Some(target_ship_id),
            damage_vector: eve_destiny::DamageVector::new(12.0, 8.0, 0.0, 0.0),
            max_effective_range_m: Some(10_000.0),
            ..Default::default()
        })
        .await
        .unwrap();

    handle.step_manual(1.0).await.unwrap();

    let att_notifs = ctx.drain_notifications_for_char(char_id);
    let hook_sfx = att_notifs
        .iter()
        .find(|n| n.event == "OnSpecialFX")
        .expect("deact_hook must emit OnSpecialFX when repeat=0 cycle ends");
    assert_eq!(hook_sfx.args[0], PyRep::Integer(ship_id));
    assert_eq!(hook_sfx.args[1], PyRep::Integer(turret_mod_id));
    assert_eq!(hook_sfx.args[2], PyRep::Integer(3640));
    assert_eq!(hook_sfx.args[3], PyRep::Integer(target_ship_id));
    assert_eq!(hook_sfx.args[4], PyRep::None);
    assert_eq!(hook_sfx.args[5], PyRep::String("effects.HybridFired".into()));
    assert_eq!(hook_sfx.args[6], PyRep::Bool(true));
    assert_eq!(hook_sfx.args[7], PyRep::Integer(0));
    assert_eq!(hook_sfx.args[8], PyRep::Integer(0));
    assert_eq!(hook_sfx.args[9], PyRep::Real(2500.0));
    assert_eq!(hook_sfx.args[10], PyRep::Integer(0));
    assert!(hook_sfx.args[11].as_i64().unwrap_or(0) > 0);
    assert_eq!(hook_sfx.args[12], PyRep::Real(0.0));
    assert_eq!(hook_sfx.args[13], PyRep::None);

    // `target_char_id` was resolved via `db.characters.find(|c| c.active_ship_id == target_id)`
    // even though `ball_slim_meta.char_id` on `target_ship_id` was `None`.
    let vic_notifs = ctx.drain_notifications_for_char(victim_char);
    assert!(
        vic_notifs.iter().any(|n| n.event == "OnDamageMessage"),
        "victim must receive OnDamageMessage via db.characters active_ship_id fallback"
    );

    // Also verify `db.items.get(&target_id)` fallback when `active_ship_id != target_id`
    // and NPC attacker (`owner_char_id: None`, `target_char_id: Some(victim_char)`).
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&victim_char) {
            ch.active_ship_id = 0;
        }
        snap.items.insert(
            target_ship_id,
            eve_db::InventoryItemRecord {
                item_id: target_ship_id,
                type_id: 587,
                owner_id: victim_char,
                location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::None,
                quantity: -1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
    });
    handle
        .add_module_cycle(crate::system_actor::ActiveModuleCycle {
            owner_char_id: None,
            ship_id,
            module_id: turret_mod_id,
            module_type_id: 3640,
            effect_name: "targetAttack".into(),
            duration_s: 2.0,
            elapsed_s: 1.5,
            cap_need_per_cycle: 0.0,
            repeat: 0,
            target_id: Some(target_ship_id),
            damage_vector: eve_destiny::DamageVector::new(10.0, 0.0, 0.0, 0.0),
            max_effective_range_m: Some(10_000.0),
            ..Default::default()
        })
        .await
        .unwrap();
    handle.step_manual(1.0).await.unwrap();
    let vic_notifs_items = ctx.drain_notifications_for_char(victim_char);
    assert!(
        vic_notifs_items.iter().any(|n| n.event == "OnDamageMessage"),
        "victim must receive OnDamageMessage from NPC cycle via db.items owner_id fallback"
    );
}

#[tokio::test]
async fn issue_818_target_lost_notifications_in_step_manual_and_try_step_full_tick() {
    let ctx = ServerContext::new();
    let (att_char, vic_char, att_ship, vic_ship, sys_id) = (90_000_001_i64, 90_000_002_i64, 200_410_001_i64, 200_410_002_i64, 30_000_142_u32);
    let handle = ctx.systems.get_or_spawn(sys_id);
    for (bid, x, cid_opt) in [(att_ship, 0.0_f64, Some(att_char)), (vic_ship, 5_000.0_f64, Some(vic_char))] {
        handle
            .spawn_ball_with_meta(
                eve_destiny::Ball {
                    id: bid, type_id: 587, position: glam::DVec3::new(x, 0.0, 0.0), velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0, speed_fraction: 0.0, inertia: 1.0, mass: 1_000_000.0, radius: 40.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                eve_destiny::CombatState::new(),
                eve_destiny::SlimItemMeta {
                    group_id: 25, category_id: 6, owner_id: cid_opt.unwrap_or(1), char_id: cid_opt, corp_id: 1_000_009,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }

    // 1. `step_manual` (`system_actor.rs`): out-of-range lock drops (`mode == "lost"`),
    //    delivering `OnTarget("lost", vic_ship, None)` + `OnMultiEvent(("OnTarget", "lost", vic_ship, ""))`
    //    to `att_char` and `OnMultiEvent(("OnTarget", "otherlost", att_ship, ""))` to `vic_char`.
    handle
        .test_with_ballpark_mut_async(move |bp| {
            bp.target_locks.insert(
                att_ship,
                vec![eve_destiny::TargetLock {
                    target_id: vic_ship, locked: true, remaining_lock_ms: 0.0, lock_time_ms: 1_000.0, max_range_m: Some(1_000.0),
                }],
            );
        })
        .await;
    let _ = ctx.drain_notifications_for_char(att_char);
    let _ = ctx.drain_notifications_for_char(vic_char);
    handle.step_manual(1.0).await.unwrap();

    let att_notifs = ctx.drain_notifications_for_char(att_char);
    let on_tgt = att_notifs.iter().find(|n| n.event == "OnTarget").expect("attacker must receive OnTarget('lost', target_id, None)");
    assert_eq!(on_tgt.args, vec![PyRep::String("lost".into()), PyRep::Integer(vic_ship), PyRep::None]);
    let att_multi = att_notifs.iter().find(|n| n.event == "OnMultiEvent").expect("attacker must receive OnMultiEvent for lost target");
    assert_eq!(
        att_multi.args,
        vec![PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Tuple(vec![
                PyRep::String("OnTarget".into()), PyRep::String("lost".into()),
                PyRep::Integer(vic_ship), PyRep::String(String::new()),
            ]),
            PyRep::Integer(0),
        ])])]
    );

    let vic_notifs = ctx.drain_notifications_for_char(vic_char);
    let vic_multi = vic_notifs.iter().find(|n| n.event == "OnMultiEvent").expect("victim must receive OnMultiEvent('otherlost', source_id, '')");
    assert_eq!(
        vic_multi.args,
        vec![PyRep::List(vec![PyRep::Tuple(vec![
            PyRep::Tuple(vec![
                PyRep::String("OnTarget".into()), PyRep::String("otherlost".into()),
                PyRep::Integer(att_ship), PyRep::String(String::new()),
            ]),
            PyRep::Integer(0),
        ])])]
    );

    // 2. `try_step_full_tick` (`cycles.rs`) + `db.characters` / `db.items` pilot resolution fallbacks
    //    + `mode != "lost"` ignored + self-lock `target_char_id == source_char_id` filtered out.
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&att_char) { ch.active_ship_id = att_ship; }
        if let Some(ch) = snap.characters.get_mut(&vic_char) { ch.active_ship_id = 0; }
        snap.items.insert(
            vic_ship,
            eve_db::InventoryItemRecord {
                item_id: vic_ship, type_id: 587, owner_id: vic_char, location_id: i64::from(sys_id),
                flag: eve_db::InventoryFlag::None, quantity: -1, singleton: true, version: 1, ..Default::default()
            },
        );
    });
    handle
        .test_with_ballpark_mut_async(move |bp| {
            if let Some(m) = bp.ball_slim_meta.get_mut(&att_ship) { m.char_id = None; }
            if let Some(m) = bp.ball_slim_meta.get_mut(&vic_ship) { m.char_id = None; }
            bp.target_locks.insert(
                att_ship,
                vec![eve_destiny::TargetLock {
                    target_id: vic_ship, locked: true, remaining_lock_ms: 0.0, lock_time_ms: 1_000.0, max_range_m: Some(1_000.0),
                }],
            );
        })
        .await;
    handle.try_step_full_tick(1.0);
    assert!(!ctx.drain_notifications_for_char(att_char).is_empty());
    assert!(!ctx.drain_notifications_for_char(vic_char).is_empty());

    // Direct helper boundary checks: `pending_opt = None`, `db_opt = None`, `mode = "locked"`,
    // `char_id <= 0`, and `target_char_id == source_char_id`.
    let bp_snap = handle.test_with_ballpark_async(|bp| bp.clone()).await;
    crate::system_actor::flush_target_lost_notifications(
        &bp_snap,
        &[eve_destiny::DestinyEvent::OnTarget { mode: "lost".into(), source_id: att_ship, target_id: vic_ship }],
        None, None, None,
    );

    let mut bp_custom = eve_destiny::Ballpark::new(sys_id);
    bp_custom.ball_slim_meta.insert(att_ship, eve_destiny::SlimItemMeta { char_id: Some(att_char), ..Default::default() });
    bp_custom.ball_slim_meta.insert(vic_ship, eve_destiny::SlimItemMeta { char_id: Some(0), ..Default::default() });
    let pending_map = std::sync::RwLock::new(
        std::collections::HashMap::<i64, Vec<crate::router::PendingMachoNotification>>::new(),
    );
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    crate::system_actor::flush_target_lost_notifications(
        &bp_custom,
        &[
            eve_destiny::DestinyEvent::OnTarget { mode: "locked".into(), source_id: att_ship, target_id: vic_ship },
            eve_destiny::DestinyEvent::OnTarget { mode: "lost".into(), source_id: att_ship, target_id: att_ship },
            eve_destiny::DestinyEvent::OnTarget { mode: "lost".into(), source_id: vic_ship, target_id: att_ship },
        ],
        None, Some(&pending_map), Some(&tx),
    );
    let map_guard = pending_map.read().unwrap();
    let att_q = map_guard.get(&att_char).expect("att_char notifications");
    assert_eq!(att_q.len(), 3);
    assert_eq!(att_q[0].created_filetime, 133_500_000_000_000_000);
    assert!(!map_guard.contains_key(&0));
    assert!(rx.try_recv().is_ok());
}

#[test]
fn compute_required_hypercores_boundaries() {
    const JITA_STATION_ID: i64 = 60_003_760;
    const HYPERCORE_TYPE_ID: u32 = 52_568;

    let mut ctx = ServerContext::new();
    let char_id = 90_000_001_i64;
    let uid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let low_price_tid = 900_787_u32;
    insert_test_type(
        Arc::make_mut(&mut ctx.sde),
        low_price_tid,
        25,
        "LowPriceRaffleShip",
        None,
        vec![],
    );
    if let Some(ty) = Arc::make_mut(&mut ctx.sde).types.get_mut(&low_price_tid) {
        ty.category_id = 6;
        ty.base_price = 1.0;
    }
    ctx.db.with_mut_snapshot(|snap| {
        snap.market_history.clear();
        snap.market_orders.clear();
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(JITA_STATION_ID);
            ch.structure_id = None;
            ch.solar_system_id = 30_000_142;
        }
    });

    let mut gm_sess = SessionState::new(7870);
    gm_sess.user_id = Some(uid);
    gm_sess.character_id = Some(char_id);
    gm_sess.corporation_id = Some(corp_id);
    gm_sess.station_id = Some(JITA_STATION_ID);
    gm_sess.solar_system_id = Some(30_000_142);
    gm_sess.role = eve_machonet::service_roles::ROLE_GM_MASK;
    let kw = HashMap::new();

    // 1. Exact `.floor()` & `.clamp(1.0, ...)` HyperCore boundaries (`#787`) via `raffleMgr.character_Seeding`
    //    (which computes `compute_required_hypercores_for_plex_price(total_price_isk, ticket_count, LOCAL_DEFAULT_PLEX_PRICE_ISK)`).
    for (val, tickets, exp) in [
        (1_000.0, 8_i64, 1_i64),
        (6_999_999.0, 16, 1),
        (7_000_000.0, 48, 1),
        (13_999_999.0, 512, 1),
        (14_000_000.0, 8, 2),
        (20_999_999.0, 16, 2),
        (21_000_000.0, 48, 3),
    ] {
        let ticket_price = val / (tickets as f64);
        let seeded = invoke_registered_sync_rpc(
            &ctx,
            &mut gm_sess,
            "raffleMgr",
            "character_Seeding",
            &[
                PyRep::Integer(char_id),
                PyRep::Integer(1),
                PyRep::Integer(i64::from(low_price_tid)),
                PyRep::Integer(tickets),
                PyRep::Real(ticket_price),
            ],
            &kw,
        )
        .expect("character_Seeding ok");
        let PyRep::List(entries) = seeded else {
            panic!("expected List from character_Seeding");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0].dict_get("hypercores_used"),
            Some(&PyRep::Integer(exp)),
            "val={val}, tickets={tickets} must require {exp} HyperCores"
        );
    }

    // 2. Player-facing `raffleProxy.CreateRaffle` enforces exact boundary HyperCore deduction & rejections
    let mut player_sess = gm_sess.clone();
    player_sess.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;
    for (idx, (val, tickets, exp)) in [
        (13_999_999.0, 512_i64, 1_i32),
        (14_000_000.0, 8, 2),
        (20_999_999.0, 16, 2),
        (21_000_000.0, 48, 3),
    ]
    .into_iter()
    .enumerate()
    {
        let item_id = 990_787_100 + idx as i64;
        let cores_id = 990_787_200 + idx as i64;
        let ticket_price = val / (tickets as f64);
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.retain(|_, it| !(it.owner_id == char_id && it.type_id == HYPERCORE_TYPE_ID));
            snap.items.insert(
                item_id,
                eve_db::InventoryItemRecord {
                    item_id,
                    type_id: low_price_tid,
                    owner_id: char_id,
                    location_id: JITA_STATION_ID,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            if exp > 1 {
                snap.items.insert(
                    cores_id,
                    eve_db::InventoryItemRecord {
                        item_id: cores_id,
                        type_id: HYPERCORE_TYPE_ID,
                        owner_id: char_id,
                        location_id: JITA_STATION_ID,
                        flag: eve_db::InventoryFlag::Hangar,
                        quantity: exp - 1,
                        singleton: false,
                        version: 1,
                        ..Default::default()
                    },
                );
            }
        });
        let short_err = invoke_registered_sync_rpc(
            &ctx,
            &mut player_sess,
            "raffleProxy",
            "CreateRaffle",
            &[PyRep::Integer(item_id), PyRep::Integer(tickets), PyRep::Real(ticket_price)],
            &kw,
        )
        .expect_err("CreateRaffle with exp - 1 HyperCores must fail");
        assert_eq!(short_err.code, "InsufficientHyperCores");

        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                cores_id,
                eve_db::InventoryItemRecord {
                    item_id: cores_id,
                    type_id: HYPERCORE_TYPE_ID,
                    owner_id: char_id,
                    location_id: JITA_STATION_ID,
                    flag: eve_db::InventoryFlag::Hangar,
                    quantity: exp,
                    singleton: false,
                    version: 1,
                    ..Default::default()
                },
            );
        });
        let raffle_id = invoke_registered_sync_rpc(
            &ctx,
            &mut player_sess,
            "raffleProxy",
            "CreateRaffle",
            &[PyRep::Integer(item_id), PyRep::Integer(tickets), PyRep::Real(ticket_price)],
            &kw,
        )
        .expect("CreateRaffle with exact exp HyperCores ok");
        let raffle_kv = invoke_registered_sync_rpc(
            &ctx,
            &mut player_sess,
            "raffleProxy",
            "GetRaffle",
            &[raffle_id],
            &kw,
        )
        .expect("GetRaffle ok");
        assert_eq!(raffle_kv.dict_get("hypercores_used"), Some(&PyRep::Integer(i64::from(exp))));
    }

    for bad_tickets in [0_i64, 1, 7, 9, 32, 513] {
        let err = invoke_registered_sync_rpc(
            &ctx,
            &mut player_sess,
            "raffleProxy",
            "CreateRaffle",
            &[
                PyRep::Integer(990_787_999),
                PyRep::Integer(bad_tickets),
                PyRep::Real(1_750_000.0),
            ],
            &kw,
        )
        .expect_err("invalid ticket_count must fail");
        assert_eq!(err.code, "InvalidRaffleTicketCount");
    }
    for bad_val in [0.0_f64, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let err = invoke_registered_sync_rpc(
            &ctx,
            &mut player_sess,
            "raffleProxy",
            "CreateRaffle",
            &[
                PyRep::Integer(990_787_999),
                PyRep::Integer(8),
                PyRep::Real(bad_val),
            ],
            &kw,
        )
        .expect_err("invalid ticket price must fail");
        assert_eq!(err.code, "InvalidTicketPrice");
    }
}

#[tokio::test]
async fn reprocess_ship_ore_hold_flag_resolution_and_place_multi_sell_tombstones() {
    use eve_db::{InventoryFlag, InventoryItemRecord, IskCents};

    const JITA_STATION_ID: i64 = 60_003_760;
    const THE_FORGE_REGION_ID: u32 = 10_000_002;
    let kw = HashMap::new();

    // 1. `reprocessingSvc.Reprocess` (`#784`, `#788`, `#933`):
    let ctx = ServerContext::new();
    let char_id = 90_000_001_i64;
    let uid = ctx.db.with_snapshot(|s| s.characters[&char_id].user_id);
    let _ = ctx
        .db
        .acquire_online_lock(uid, 7840, Some(char_id), false, ctx.now_unix());
    let corp_id = ctx.db.with_snapshot(|s| s.characters[&char_id].corporation_id);
    let station_id = JITA_STATION_ID;
    let (ship_id, ore_partial_id, ore_full_id, ore_batch_a, ore_batch_b) = (
        990_784_001_i64,
        990_784_002_i64,
        990_784_003_i64,
        990_784_004_i64,
        990_784_005_i64,
    );

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.station_id = Some(station_id);
            ch.solar_system_id = 30_000_142;
            ch.active_ship_id = ship_id;
            ch.balance = IskCents::from_isk(10_000_000);
        }
        snap.items.retain(|_, it| it.owner_id != char_id || it.location_id != station_id);
        for (iid, tid, loc, flg, qty, sgl) in [
            (ship_id, 32_880_u32, station_id, InventoryFlag::Hangar, 1_i32, true),
            (ore_partial_id, 1230, ship_id, InventoryFlag::SpecializedOreHold, 150, false),
            (ore_full_id, 1230, ship_id, InventoryFlag::SpecializedOreHold, 100, false),
            (ore_batch_a, 1230, ship_id, InventoryFlag::SpecializedOreHold, 100, false),
            (ore_batch_b, 1230, ship_id, InventoryFlag::SpecializedOreHold, 200, false),
        ] {
            snap.items.insert(iid, InventoryItemRecord {
                item_id: iid, type_id: tid, owner_id: char_id, location_id: loc, flag: flg, quantity: qty, singleton: sgl, version: 1, ..Default::default()
            });
        }
    });

    let mut sess = SessionState::new(7840);
    sess.user_id = Some(1);
    sess.character_id = Some(char_id);
    sess.corporation_id = Some(corp_id);
    sess.station_id = Some(station_id);
    sess.solar_system_id = Some(30_000_142);
    sess.region_id = Some(THE_FORGE_REGION_ID);
    sess.ship_id = Some(ship_id);

    let PyRep::Tuple(batch_tup) = invoke_registered_rpc(
        &ctx,
        &mut sess,
        "reprocessingSvc",
        "Reprocess",
        &[PyRep::List(vec![PyRep::Integer(ore_batch_a), PyRep::Integer(ore_batch_b)])],
        &kw,
    )
    .await
    .expect("native multi-item batch Reprocess ok") else {
        panic!("expected 2-tuple (input_ids, outputs_by_type) from native Reprocess");
    };
    assert_eq!(batch_tup.len(), 2);
    assert_eq!(batch_tup[0], PyRep::List(vec![PyRep::Integer(ore_batch_a), PyRep::Integer(ore_batch_b)]));
    let PyRep::Dict(ref batch_out_map) = batch_tup[1] else {
        panic!("expected outputByTypeID Dict");
    };
    let batch_trit = batch_out_map
        .iter()
        .find_map(|(k, v)| (k.as_i64() == Some(34)).then(|| v.as_i64()).flatten())
        .unwrap_or(0);
    assert!(batch_trit >= 600);
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&ore_batch_a));
        assert!(!snap.items.contains_key(&ore_batch_b));
        let minted_trit: i64 = snap
            .items
            .values()
            .filter(|it| it.owner_id == char_id && it.type_id == 34 && it.location_id == station_id)
            .map(|it| i64::from(it.quantity))
            .sum();
        assert_eq!(minted_trit, batch_trit);
    });

    let bad_from = invoke_registered_rpc(&ctx, &mut sess, "reprocessingSvc", "Reprocess", &[PyRep::List(vec![PyRep::Integer(ore_partial_id)]), PyRep::Integer(ship_id + 999)], &kw).await.unwrap_err();
    assert_eq!(bad_from.code, "OwnershipOrLocationViolation");

    let _ = ctx.drain_notifications_for_char(char_id);
    let PyRep::Tuple(rep_part_tup) = invoke_registered_rpc(
        &ctx, &mut sess, "reprocessingSvc", "Reprocess",
        &[PyRep::List(vec![PyRep::Integer(ore_partial_id)]), PyRep::Integer(ship_id), PyRep::None, PyRep::Integer(InventoryFlag::SpecializedOreHold as i64)],
        &kw,
    ).await.expect("partial ore hold reprocess ok") else {
        panic!("expected 2-tuple from multi-arg Reprocess");
    };
    assert_eq!(rep_part_tup[0], PyRep::List(vec![PyRep::Integer(ore_partial_id)]));
    assert!(matches!(&rep_part_tup[1], PyRep::Dict(d) if d.iter().any(|(k, v)| k.as_i64() == Some(34) && v.as_i64().unwrap_or(0) > 0)));
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.items[&ore_partial_id].quantity, 50);
        assert!(snap.items.values().any(|it| it.owner_id == char_id && it.type_id == 34 && it.location_id == station_id && it.flag == InventoryFlag::Hangar));
    });
    let part_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(part_notifs.iter().any(|n| n.event == "OnAccountChange"));
    assert!(part_notifs.iter().any(|n| n.event == "OnItemChange" && n.args[0].dict_get("itemID") == Some(&PyRep::Integer(ore_partial_id)) && n.args[0].dict_get("quantity") == Some(&PyRep::Integer(50))));

    let _ = ctx.drain_notifications_for_char(char_id);
    let PyRep::Tuple(rep_full_tup) = invoke_registered_rpc(
        &ctx, &mut sess, "reprocessingSvc", "Reprocess",
        &[PyRep::List(vec![PyRep::Integer(ore_full_id)]), PyRep::Integer(ship_id), PyRep::None, PyRep::Integer(InventoryFlag::SpecializedOreHold as i64)],
        &kw,
    ).await.expect("full ore hold reprocess ok") else {
        panic!("expected 2-tuple from multi-arg Reprocess");
    };
    assert_eq!(rep_full_tup[0], PyRep::List(vec![PyRep::Integer(ore_full_id)]));
    assert!(matches!(&rep_full_tup[1], PyRep::Dict(d) if d.iter().any(|(k, v)| k.as_i64() == Some(34) && v.as_i64().unwrap_or(0) > 0)));
    ctx.db.with_snapshot(|snap| {
        assert!(!snap.items.contains_key(&ore_full_id));
    });
    let full_notifs = ctx.drain_notifications_for_char(char_id);
    assert!(full_notifs.iter().any(|n| n.event == "OnItemChange" && n.args[0].dict_get("itemID") == Some(&PyRep::Integer(ore_full_id)) && n.args[0].dict_get("locationID") == Some(&PyRep::Integer(6))));

    // 3. `PlaceMultiSellOrder` full-stack vs partial-stack `OnItemChange` tombstones (`#781`, `#785`, `#786`):
    let (sell_stack_id, sell_single_id, sell_part_id) = ctx.db.with_mut_snapshot(|snap| {
        for (iid, tid, qty, sgl) in [(990_785_001_i64, 34_u32, 50_i32, false), (990_785_002, 587, 1, true), (990_785_003, 34, 20, false)] {
            snap.items.insert(iid, InventoryItemRecord {
                item_id: iid, type_id: tid, owner_id: char_id, location_id: station_id, flag: InventoryFlag::Hangar, quantity: qty, singleton: sgl, version: 1, ..Default::default()
            });
        }
        (990_785_001_i64, 990_785_002_i64, 990_785_003_i64)
    });

    let _ = ctx.drain_notifications_for_char(char_id);
    let mk_sell = |iid: i64, tid: i64, price: f64, qty: i64| PyRep::keyval([
        ("itemID", PyRep::Integer(iid)), ("typeID", PyRep::Integer(tid)), ("price", PyRep::Real(price)),
        ("quantity", PyRep::Integer(qty)), ("stationID", PyRep::Integer(station_id)),
    ]);
    let assembled_err = invoke_registered_rpc(
        &ctx, &mut sess, "marketProxy", "PlaceMultiSellOrder",
        &[PyRep::List(vec![mk_sell(sell_single_id, 587, 250_000.0, 1)]), PyRep::Bool(false), PyRep::Integer(14)],
        &kw,
    ).await.unwrap_err();
    assert_eq!(assembled_err.code, "RepackageBeforeSelling");

    let sell_entries = PyRep::List(vec![mk_sell(sell_stack_id, 34, 10.0, 50), mk_sell(sell_part_id, 34, 10.0, 8)]);
    invoke_registered_rpc(&ctx, &mut sess, "marketProxy", "PlaceMultiSellOrder", &[sell_entries, PyRep::Bool(false), PyRep::Integer(14)], &kw)
        .await
        .expect("PlaceMultiSellOrder ok");

    let sell_notifs = ctx.drain_notifications_for_char(char_id);
    let change_get = |rep: &PyRep, k: i64| -> Option<i64> {
        let PyRep::Dict(entries) = rep else { return None };
        entries.iter().find(|(dk, _)| dk.as_i64() == Some(k)).and_then(|(_, v)| v.as_i64())
    };
    let stack_del = sell_notifs.iter().find(|n| n.event == "OnItemChange" && n.args[0].dict_get("itemID") == Some(&PyRep::Integer(sell_stack_id))).unwrap();
    assert_eq!(stack_del.args[0].dict_get("locationID"), Some(&PyRep::Integer(6)));
    assert_eq!(stack_del.args[0].dict_get("flagID"), Some(&PyRep::Integer(0)));
    assert_eq!(stack_del.args[0].dict_get("quantity"), Some(&PyRep::Integer(0)));
    assert_eq!((change_get(&stack_del.args[1], 3), change_get(&stack_del.args[1], 4), change_get(&stack_del.args[1], 9), change_get(&stack_del.args[1], 10)), (Some(station_id), Some(4), Some(50), None));

    let part_upd = sell_notifs.iter().find(|n| n.event == "OnItemChange" && n.args[0].dict_get("itemID") == Some(&PyRep::Integer(sell_part_id))).unwrap();
    assert_eq!(part_upd.args[0].dict_get("locationID"), Some(&PyRep::Integer(station_id)));
    assert_eq!(part_upd.args[0].dict_get("quantity"), Some(&PyRep::Integer(12)));
    assert_eq!((change_get(&part_upd.args[1], 9), change_get(&part_upd.args[1], 3)), (Some(20), None));
}
