//! Unit tests for `quasar_cosmetics_live`.

#![forbid(unsafe_code)]

use super::*;
use crate::quasar_gateway::{PublicGatewayRouter, STATUS_OK};
use eve_db::{corp_roles, InventoryFlag, InventoryItemRecord, UpwellStructureRecord, WorldRepository};
use eve_machonet::{service_roles, SessionState};
use eve_proto::pb;
use eve_proto::quasar::{
    EvePublicRequest, EvePublicResponse, GoogleAny, GoogleDuration, QuasarDescriptorRegistry,
    WireMessage, TYPE_GOOGLEAPIS_PREFIX,
};
use std::sync::{Arc, OnceLock};

fn shared_sde() -> Arc<SdeRegistry> {
    static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
    Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn sess(uid: Option<u64>, cid: Option<i64>, corp: Option<i64>, role: u64, crole: u64) -> SessionState {
    let mut s = SessionState::new(uid.unwrap_or(1) * 100 + cid.unwrap_or(0) as u64);
    s.user_id = uid;
    s.character_id = cid;
    s.corporation_id = corp;
    s.role = role;
    s.corp_role = crole;
    s
}

fn call(router: &PublicGatewayRouter, s: &SessionState, ty: &str, value: Vec<u8>, now: u64) -> EvePublicResponse {
    router.handle_public_request(
        s,
        &EvePublicRequest {
            correlation_uuid: vec![5; 16],
            payload: Some(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{ty}"),
                value,
            }),
            ..Default::default()
        },
        None,
        false,
        now,
    )
}

#[test]
fn logo_kind_mapping_catalogue_pricing_and_pruning() {
    assert_eq!(logo_kind_to_fsd_cosmetic_type(1), 2);
    assert_eq!(logo_kind_to_fsd_cosmetic_type(2), 1);
    assert_eq!(logo_kind_to_fsd_cosmetic_type(9), 9);

    assert_eq!(get_catalogue_price(35832, 2_592_000), Some(1_000));
    assert_eq!(get_catalogue_price(35832, 7_776_000), Some(2_500));
    assert_eq!(get_catalogue_price(35833, 2_592_000), Some(2_000));
    assert_eq!(get_catalogue_price(35834, 2_592_000), Some(5_000));
    assert_eq!(get_catalogue_price(35832, 86_400), None);
    assert_eq!(get_catalogue_price(99999, 2_592_000), None);

    let db = Arc::new(WorldRepository::with_demo_seed());
    let cid = 90_000_001i64;
    let ship_id = 1_000_100i64;
    db.with_mut_snapshot(|s| {
        s.items.insert(
            ship_id,
            InventoryItemRecord {
                item_id: ship_id,
                type_id: 587,
                owner_id: cid,
                location_id: 60_003_760,
                flag: InventoryFlag::Hangar,
                quantity: -1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        let mut live = CosmeticsLiveData::default();
        let mut slots = BTreeMap::new();
        slots.insert(0, 1); // alliance
        slots.insert(1, 2); // corp
        live.ship_logos.insert(ship_id as u64, slots);
        s.quasar_state_blobs.insert(
            BLOB_KEY.into(),
            serde_json::to_string(&live).unwrap(),
        );
    });

    super::super::quasar_auth_user::with_identity_store(&db, |id| {
        id.char_alliance_logo_ships.entry(cid as u64).or_default().push(587);
        id.char_corp_logo_ships.entry(cid as u64).or_default().push(587);
    });
    db.with_mut_snapshot(|s| {
        if let Some(ch) = s.characters.get_mut(&cid) {
            ch.alliance_id = Some(99_000_001);
        }
    });

    let dict = db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_id as u64));
    assert_eq!(
        dict,
        PyRep::Dict(vec![
            (PyRep::Integer(0), PyRep::Integer(2)),
            (PyRep::Integer(1), PyRep::Integer(1)),
        ])
    );

    let sink = RwLock::new(None);
    prune_revoked_logo_entitlement(&db, &sink, cid as u64, 587, true);
    let dict_after_alliance = db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_id as u64));
    assert_eq!(
        dict_after_alliance,
        PyRep::Dict(vec![(PyRep::Integer(1), PyRep::Integer(1))])
    );

    prune_revoked_logo_entitlement(&db, &sink, cid as u64, 587, false);
    let dict_after_corp = db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_id as u64));
    assert_eq!(dict_after_corp, PyRep::Dict(Vec::new()));
}

#[test]
fn ship_logos_ship_skin_state_and_corporation_palette_handlers() {
    let sde = shared_sde();
    let db = Arc::new(WorldRepository::with_demo_seed());
    let router = PublicGatewayRouter::new(
        QuasarDescriptorRegistry::open_default_or_empty(),
        Arc::clone(&db),
        Arc::clone(&sde),
    );
    let now = 1_760_000_000u64;
    let cid = 90_000_001i64;
    let corp_id = 98_000_001i64;
    db.with_mut_snapshot(|s| {
        s.characters.get_mut(&cid).unwrap().corporation_id = corp_id;
    });
    let ship_id = db.with_snapshot(|s| s.characters[&cid].active_ship_id) as u64;
    let ship_tid = db.with_snapshot(|s| s.items[&(ship_id as i64)].type_id);

    let member = sess(Some(1), Some(cid), Some(corp_id), service_roles::ROLE_PLAYER_DEFAULT, 0);
    let director = sess(
        Some(1),
        Some(cid),
        Some(corp_id),
        service_roles::ROLE_PLAYER_DEFAULT,
        corp_roles::ROLE_DIRECTOR,
    );

    // Grant corp logo entitlement for ship_tid
    super::super::quasar_auth_user::with_identity_store(&db, |id| {
        id.char_corp_logo_ships.entry(cid as u64).or_default().push(ship_tid as u64);
    });

    // DisplayRequest: missing id -> 400, valid corp logo -> 200, ClearRequest -> 200
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.ship.logo.DisplayRequest", Vec::new(), now).status_code,
        STATUS_BAD_REQUEST
    );
    let disp_req = pb::message("eve_public.cosmetic.ship.logo.DisplayRequest")
        .set("id.ship.sequential", ship_id)
        .set("id.index", 0i32)
        .set(
            "attr.corporation",
            pb::message("eve_public.cosmetic.ship.logo.Corporation"),
        )
        .must_encode();
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.ship.logo.DisplayRequest", disp_req, now).status_code,
        STATUS_OK
    );

    let clear_req = pb::message("eve_public.cosmetic.ship.logo.ClearRequest")
        .set("logo.ship.sequential", ship_id)
        .set("logo.index", 0i32)
        .must_encode();
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.ship.logo.ClearRequest", clear_req, now).status_code,
        STATUS_OK
    );

    // Ship SKIN state GetRequest & GetAllInBubbleRequest + publish_ship_skin_set & publish_arrival_cosmetics
    let get_ship_req = pb::message("eve_public.cosmetic.ship.api.GetRequest")
        .set("ship.sequential", ship_id)
        .must_encode();
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.ship.api.GetRequest", get_ship_req, now).status_code,
        STATUS_OK
    );
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.ship.api.GetAllInBubbleRequest", Vec::new(), now).status_code,
        STATUS_OK
    );
    publish_ship_skin_set(&router, &db, &sde, ship_id as i64, now);
    publish_arrival_cosmetics(&router, &db, &sde, cid, now);

    // Corporation Palette: CanEditRequest, SetRequest (valid + out-of-range > 255), GetOwnRequest, GetRequest
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.corporation.palette.api.CanEditRequest", Vec::new(), now).status_code,
        STATUS_OK
    );
    let bad_pal = pb::message("eve_public.cosmetic.corporation.palette.api.SetRequest")
        .set("attributes.main_color.red", 300u32)
        .set("attributes.main_color.green", 10u32)
        .set("attributes.main_color.blue", 20u32)
        .must_encode();
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.corporation.palette.api.SetRequest", bad_pal, now).status_code,
        STATUS_BAD_REQUEST
    );

    let ok_pal = pb::message("eve_public.cosmetic.corporation.palette.api.SetRequest")
        .set("attributes.main_color.red", 10u32)
        .set("attributes.main_color.green", 20u32)
        .set("attributes.main_color.blue", 30u32)
        .set("attributes.secondary_color.red", 40u32)
        .set("attributes.secondary_color.green", 50u32)
        .set("attributes.secondary_color.blue", 60u32)
        .must_encode();
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.corporation.palette.api.SetRequest", ok_pal, now).status_code,
        STATUS_OK
    );
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.corporation.palette.api.GetOwnRequest", Vec::new(), now).status_code,
        STATUS_OK
    );
    let get_pal_req = pb::message("eve_public.cosmetic.corporation.palette.api.GetRequest")
        .set("identifier.corporation.sequential", corp_id as u64)
        .must_encode();
    assert_eq!(
        call(&router, &member, "eve_public.cosmetic.corporation.palette.api.GetRequest", get_pal_req, now).status_code,
        STATUS_OK
    );
}

#[test]
fn structure_paintwork_catalogue_issue_query_and_revoke() {
    let db = Arc::new(WorldRepository::with_demo_seed());
    let router = PublicGatewayRouter::new(
        QuasarDescriptorRegistry::open_default_or_empty(),
        Arc::clone(&db),
        shared_sde(),
    );
    let now = 1_760_000_000u64;
    let cid = 90_000_001i64;
    let corp_id = 98_000_001i64;
    let struct_id = 1_030_000_000_001i64;
    db.with_mut_snapshot(|s| {
        s.characters.get_mut(&cid).unwrap().corporation_id = corp_id;
        s.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35832,
                owner_corp_id: corp_id,
                solar_system_id: 30_000_142,
                name: "Jita Astrahus".into(),
                state: "ShieldVulnerable".into(),
                position: [0.0; 3],
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 1.0,
                armor_hp: 1.0,
                hull_hp: 1.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        s.corp_lp_balances.insert((corp_id, PARAGON_CORP_ID), 10_000);
    });

    let director = sess(
        Some(1),
        Some(cid),
        Some(corp_id),
        service_roles::ROLE_PLAYER_DEFAULT,
        corp_roles::ROLE_DIRECTOR,
    );

    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.structure.paintwork.license.api.GetCatalogueRequest", Vec::new(), now).status_code,
        STATUS_OK
    );

    // Issue paintwork license (slot 1 = paint 101, duration 2_592_000, structure = struct_id)
    let issue_req = pb::message("eve_public.cosmetic.structure.paintwork.license.api.IssueRequest")
        .set("paintwork.first.paint", 101u32)
        .set(
            "duration",
            GoogleDuration {
                seconds: 2_592_000,
                nanos: 0,
            },
        )
        .add_with("structures", |b| b.set("sequential", struct_id as u64))
        .must_encode();

    let iss_rsp = call(&router, &director, "eve_public.cosmetic.structure.paintwork.license.api.IssueRequest", issue_req, now);
    assert_eq!(iss_rsp.status_code, STATUS_OK);
    assert_eq!(db.with_snapshot(|s| s.corp_lp_balances[&(corp_id, PARAGON_CORP_ID)]), 9_000);

    // Extract license UUID from IssueResponse
    let iss_wm = WireMessage::decode(&iss_rsp.payload.unwrap().value).unwrap();
    let entry_b = iss_wm.fields[0].value.as_bytes().unwrap();
    let entry_wm = WireMessage::decode(entry_b).unwrap();
    let lic_id_b = entry_wm.fields[0].value.as_bytes().unwrap().to_vec();

    let get_st_req = pb::message("eve_public.cosmetic.structure.paintwork.api.GetRequest")
        .set("structure.sequential", struct_id as u64)
        .must_encode();
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.structure.paintwork.api.GetRequest", get_st_req, now).status_code,
        STATUS_OK
    );
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.structure.paintwork.api.GetAllInSolarSystemRequest", Vec::new(), now).status_code,
        STATUS_OK
    );
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.structure.paintwork.license.api.GetAllOwnedByCorporationRequest", Vec::new(), now).status_code,
        STATUS_OK
    );
    let lic_get_req = pb::message("eve_public.cosmetic.structure.paintwork.license.api.GetRequest")
        .set("id", pb::raw_message(&lic_id_b))
        .must_encode();
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.structure.paintwork.license.api.GetRequest", lic_get_req, now).status_code,
        STATUS_OK
    );
    let lic_rev_req = pb::message("eve_public.cosmetic.structure.paintwork.license.api.RevokeRequest")
        .set("license", pb::raw_message(&lic_id_b))
        .must_encode();
    assert_eq!(
        call(&router, &director, "eve_public.cosmetic.structure.paintwork.license.api.RevokeRequest", lic_rev_req, now).status_code,
        STATUS_OK
    );
}

#[test]
fn ship_cosmetics_stripping_clears_first_third_party_skins_and_logos_across_caches() {
    use crate::services::quasar_auth_user::with_identity_store;
    use crate::services::quasar_cosmetics_skinr::{
        register as register_skinr, SkinDesignRecord, SkinrCosmeticsState, ThirdPartySkinLicense,
    };

    let db = Arc::new(WorldRepository::with_demo_seed());
    let sde = shared_sde();
    let router = PublicGatewayRouter::new(
        QuasarDescriptorRegistry::open_default_or_empty(),
        Arc::clone(&db),
        Arc::clone(&sde),
    );
    let live_state = CosmeticsLiveState::load(Arc::clone(&db), Arc::clone(&sde));
    let skinr_state = SkinrCosmeticsState::load(Arc::clone(&db), Arc::clone(&sde));
    register_skinr(&router, Arc::clone(&skinr_state));
    register(&router, Arc::clone(&live_state), Arc::clone(&skinr_state));

    let owner = 90_000_001_u32;
    let ship_id = 100_000_001_u64;
    let ship_tid = db.with_snapshot(|s| s.items[&(ship_id as i64)].type_id);
    with_identity_store(&db, |id| {
        id.char_corp_logo_ships.entry(u64::from(owner)).or_default().push(u64::from(ship_tid));
    });
    db.with_mut_snapshot(|s| {
        s.licensed_skins.entry(i64::from(owner)).or_default().push(1001);
        s.applied_ship_skins.insert(ship_id as i64, 1001);
    });
    {
        let mut ld = live_state.data.write().unwrap();
        ld.ship_logos.entry(ship_id).or_default().insert(0, 2);
    }
    live_state.save();
    {
        let mut sd = skinr_state.data.write().unwrap();
        sd.skins.insert(
            "cafebabe".into(),
            SkinDesignRecord {
                skin_hex: "cafebabe".into(),
                name: "TestStrip".into(),
                line_name: "Line".into(),
                creator_id: owner,
                ship_type_id: ship_tid,
                pattern_blend_mode: 0,
                slots: Vec::new(),
                tier_level: 1,
                first_sequenced_unix: None,
            },
        );
        sd.skin_licenses.insert(
            SkinrCosmeticsState::skin_lic_key(owner, "cafebabe"),
            ThirdPartySkinLicense {
                character_id: owner,
                skin_hex: "cafebabe".into(),
                activated: true,
                unactivated: 0,
                escrowed: 0,
                first_acquired_unix: 1_700_000_000,
            },
        );
        sd.applied_thirdparty_skins.insert(ship_id, "cafebabe".into());
    }
    skinr_state.save();

    db.with_snapshot(|s| {
        assert!(matches!(enabled_cosmetics_dict_from_snapshot(s, ship_id), PyRep::Dict(ref d) if !d.is_empty()));
        assert!(ship_state(s, &sde, ship_id).is_some());
    });

    strip_ship_cosmetics_for_ships(&db, &[ship_id as i64]);

    db.with_snapshot(|s| {
        assert_eq!(enabled_cosmetics_dict_from_snapshot(s, ship_id), PyRep::Dict(Vec::new()));
        let raw_state = ship_state(s, &sde, ship_id).expect("ship_state encodes no_skin for valid ship");
        let wm = eve_proto::quasar::WireMessage::decode(&raw_state).unwrap();
        let skin_bytes = wm.fields.iter().find(|f| f.field_number == 3).unwrap().value.as_bytes().unwrap();
        let skin_wm = eve_proto::quasar::WireMessage::decode(skin_bytes).unwrap();
        assert!(!skin_wm.fields.iter().any(|f| f.field_number == 1 || f.field_number == 2));
        assert_eq!(skin_wm.fields.iter().find(|f| f.field_number == 3).and_then(|f| f.value.as_varint()), Some(1));
        assert!(!s.applied_ship_skins.contains_key(&(ship_id as i64)));
    });
    assert!(!live_state.data.read().unwrap().ship_logos.contains_key(&ship_id));
    assert!(!skinr_state.data.read().unwrap().applied_thirdparty_skins.contains_key(&ship_id));
}

#[test]
fn structure_paintwork_get_handles_empty_simulated_and_valid_requests() {
    use super::super::quasar_cosmetics_skinr::SkinrCosmeticsState;
    use eve_proto::quasar::{WireField, WireMessage, WireValue};

    const GET_REQ: &str = "eve_public.cosmetic.structure.paintwork.api.GetRequest";
    const ADMIN_ISSUE_REQ: &str = "eve_public.cosmetic.structure.paintwork.license.api.admin.IssueRequest";
    const SOLAR_SYSTEM: u32 = 30_000_144;
    const CORP_ID: i64 = 98_000_881;
    const STRUCTURE_ID: i64 = 1_031_000_000_099;
    let now = 1_700_000_000u64;

    let wire_system = |sys_id: u32| {
        let sys = WireMessage {
            fields: vec![WireField {
                field_number: 1,
                value: WireValue::Varint(sys_id as u64),
            }],
        }
        .encode();
        WireMessage {
            fields: vec![WireField {
                field_number: 2,
                value: WireValue::LengthDelimited(sys),
            }],
        }
        .encode()
    };
    let wire_empty_structure = |with_solar_system: bool| {
        let mut fields = vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(Vec::new()),
        }];
        if with_solar_system {
            let sys = WireMessage {
                fields: vec![WireField {
                    field_number: 1,
                    value: WireValue::Varint(SOLAR_SYSTEM as u64),
                }],
            }
            .encode();
            fields.push(WireField {
                field_number: 2,
                value: WireValue::LengthDelimited(sys),
            });
        }
        WireMessage { fields }.encode()
    };

    let db = Arc::new(WorldRepository::with_demo_seed());
    db.with_mut_snapshot(|s| {
        s.structures.insert(
            STRUCTURE_ID,
            eve_db::UpwellStructureRecord {
                structure_id: STRUCTURE_ID,
                type_id: 35832,
                owner_corp_id: CORP_ID,
                solar_system_id: SOLAR_SYSTEM,
                name: "Sim Paintwork Astrahus".into(),
                position: [1.0e6, 0.0, 0.0],
                state: "Online".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 5_000.0,
                armor_hp: 5_000.0,
                hull_hp: 5_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let sde = shared_sde();
    let reg = QuasarDescriptorRegistry::open_default_or_empty();
    let router = PublicGatewayRouter::new(Arc::clone(&reg), Arc::clone(&db), Arc::clone(&sde));
    let skinr = SkinrCosmeticsState::load(Arc::clone(&db), Arc::clone(&sde));
    let live = CosmeticsLiveState::load_with_sink(
        Arc::clone(&db),
        Arc::clone(&sde),
        Arc::clone(&router.macho_notify_sink),
    );
    register(&router, Arc::clone(&live), Arc::clone(&skinr));

    let gm = sess(Some(1), Some(90_000_001), Some(CORP_ID), eve_machonet::service_roles::ROLE_GMS, 0);
    let player = sess(Some(2), Some(90_000_002), Some(CORP_ID), eve_machonet::service_roles::ROLE_PLAYER_DEFAULT, 0);

    // 1. Simulated Upwell structure from fitting window (`structure {}` + `solar_system`) -> 404, not 400.
    let sim_pb_req = pb::message(GET_REQ)
        .set_with("structure", |b| b)
        .set("solar_system.sequential", SOLAR_SYSTEM as u64)
        .must_encode();
    let sim_rsp = call(&router, &player, GET_REQ, sim_pb_req, now);
    assert_eq!(sim_rsp.status_code, STATUS_NOT_FOUND, "{}", sim_rsp.status_message);
    assert_eq!(call(&router, &player, GET_REQ, wire_empty_structure(true), now).status_code, STATUS_NOT_FOUND);
    assert_eq!(call(&router, &player, GET_REQ, wire_empty_structure(false), now).status_code, STATUS_NOT_FOUND);
    assert_eq!(call(&router, &player, GET_REQ, wire_system(SOLAR_SYSTEM), now).status_code, STATUS_NOT_FOUND);

    // Completely empty `GetRequest` and malformed non-empty `structure` still fail with 400.
    assert_eq!(call(&router, &player, GET_REQ, Vec::new(), now).status_code, STATUS_BAD_REQUEST);
    let bad_sub = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(b"bad".to_vec()),
        }],
    }
    .encode();
    let bad_req = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(bad_sub),
        }],
    }
    .encode();
    assert_eq!(call(&router, &player, GET_REQ, bad_req.clone(), now).status_code, STATUS_BAD_REQUEST);

    // 2. Valid `structure.sequential` without paintwork -> 404.
    let valid_req = pb::message(GET_REQ).set("structure.sequential", STRUCTURE_ID as u64).must_encode();
    assert_eq!(call(&router, &player, GET_REQ, valid_req.clone(), now).status_code, STATUS_NOT_FOUND);

    // 3. Issue paintwork license -> valid `structure.sequential` returns 200 + `GetResponse`.
    let issue_req = pb::message(ADMIN_ISSUE_REQ)
        .set("paintwork.primary.paint", 11u32)
        .set("paintwork.secondary.paint", 22u32)
        .set("duration.seconds", 2_592_000i64)
        .add_with("structures", |b| b.set("sequential", STRUCTURE_ID as u64))
        .must_encode();
    let issue_rsp = call(&router, &gm, ADMIN_ISSUE_REQ, issue_req, now);
    assert_eq!(issue_rsp.status_code, STATUS_OK, "{}", issue_rsp.status_message);
    let issued_dyn = reg
        .decode_dynamic_or_wire("eve_public.cosmetic.structure.paintwork.license.api.admin.IssueResponse", &issue_rsp.payload.as_ref().expect("issue payload").value)
        .expect("decode IssueResponse");
    let license_msg = match issued_dyn.get(1) {
        Some(DynamicValue::Repeated(items)) => match items.first() {
            Some(DynamicValue::Message(m)) => m.as_ref(),
            other => panic!("unexpected license entry: {other:?}"),
        },
        Some(DynamicValue::Message(m)) => m.as_ref(),
        other => panic!("unexpected IssueResponse licenses field: {other:?}"),
    };
    let issued_uuid = match sub(license_msg, 1).and_then(|id| id.get(1)) {
        Some(DynamicValue::Bytes(b)) => b.clone(),
        other => panic!("unexpected issued license uuid: {other:?}"),
    };

    let ok_rsp = call(&router, &player, GET_REQ, valid_req, now);
    assert_eq!(ok_rsp.status_code, STATUS_OK, "{}", ok_rsp.status_message);
    let got_dyn = reg
        .decode_dynamic_or_wire("eve_public.cosmetic.structure.paintwork.api.GetResponse", &ok_rsp.payload.as_ref().expect("get payload").value)
        .expect("decode GetResponse");
    let got_uuid = match sub(&got_dyn, 1).and_then(|id| id.get(1)) {
        Some(DynamicValue::Bytes(b)) => b.as_slice(),
        other => panic!("unexpected response license uuid: {other:?}"),
    };
    assert_eq!(got_uuid, issued_uuid.as_slice());
    let paintwork = sub(&got_dyn, 2).expect("paintwork slots");
    assert_eq!(seq_of(paintwork, 5), Some(11));
    assert_eq!(seq_of(paintwork, 6), Some(22));

    // 4. Schema-less wire-fallback decode matches descriptor-backed behavior.
    let fallback_router = PublicGatewayRouter::new(
        Arc::new(QuasarDescriptorRegistry::empty_with_builtins()),
        Arc::clone(&db),
        Arc::clone(&sde),
    );
    register(&fallback_router, live, skinr);
    assert_eq!(call(&fallback_router, &player, GET_REQ, wire_empty_structure(true), now).status_code, STATUS_NOT_FOUND);
    assert_eq!(call(&fallback_router, &player, GET_REQ, Vec::new(), now).status_code, STATUS_BAD_REQUEST);
    assert_eq!(call(&fallback_router, &player, GET_REQ, bad_req, now).status_code, STATUS_BAD_REQUEST);
}

#[cfg(test)]
#[path = "quasar_cosmetics_live_extra_unit_tests.rs"]
mod quasar_cosmetics_live_extra_unit_tests;

mod gateway_with_db_cosmetics_tests {
    use crate::quasar_gateway::{PublicGatewayRouter, STATUS_OK};
    use eve_db::WorldRepository;
    use eve_machonet::{service_roles, SessionState};
    use eve_proto::quasar::{
        AuthoritativeContext, DynamicValue, EvePublicRequest, GoogleAny, GoogleTimestamp,
        QuasarDescriptorRegistry, TYPE_GOOGLEAPIS_PREFIX,
    };
    use eve_proto::PyRep;
    use eve_sde::SdeRegistry;
    use std::sync::{Arc, OnceLock};

    fn shared_sde() -> Arc<SdeRegistry> {
        static SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();
        Arc::clone(SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
    }

    fn make_session(user_id: Option<u64>, char_id: Option<i64>, corp_id: Option<i64>, role: u64) -> SessionState {
        let mut s = SessionState::new(77);
        s.user_id = user_id;
        s.character_id = char_id;
        s.corporation_id = corp_id;
        s.role = role;
        s
    }

    #[allow(dead_code)]
    fn make_pub_req(type_name: &str, value: Vec<u8>, auth_ctx: Option<AuthoritativeContext>) -> EvePublicRequest {
        EvePublicRequest {
            issued: Some(GoogleTimestamp { seconds: 1_700_000_000, nanos: 0 }),
            correlation_uuid: vec![0xAA; 16],
            payload: Some(GoogleAny {
                type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"),
                value,
            }),
            external_origin: "test-client".into(),
            application_instance_uuid: Vec::new(),
            authoritative_context: auth_ctx,
            trace_context: None,
        }
    }

#[test]
fn with_db_preserves_cosmetics_revocations_strips_redemptions_settlements_and_purges_across_dbs() {
    use crate::services::quasar_cosmetics_live::{
        enabled_cosmetics_dict_from_snapshot, prune_revoked_logo_entitlement_with_db,
        strip_ship_cosmetics_for_ships,
    };
    const LIVE_BLOB_KEY: &str = "quasar_cosmetics_live";
    const MARKET_BLOB_KEY: &str = "quasar_cosmetics_market";
    const SKINR_BLOB_KEY: &str = "quasar_cosmetics_skinr";
    use eve_db::service_domains::quasar_and_social::CosmeticsMarketData;
    use crate::services::quasar_cosmetics_skinr::{
        settle_completed_skinr_jobs_for_db, SkinrStaticCatalog,
    };
    use eve_db::{InventoryFlag, InventoryItemRecord, TrainedSkillRecord};

    let reg = QuasarDescriptorRegistry::open_default().expect("open default descriptor DB");
    let root_db = Arc::new(WorldRepository::with_demo_seed());
    let alt_db = Arc::new(WorldRepository::with_demo_seed());
    let sde = shared_sde();
    let router = PublicGatewayRouter::new(Arc::clone(&reg), Arc::clone(&root_db), Arc::clone(&sde));
    let alt_router = router.with_db(Arc::clone(&alt_db));
    let now = 1_760_000_000u64;

    let uid_alt = 77_801_u64;
    let cid_alt = 90_778_001_i64;
    let ship_alt = 10_778_001_i64;
    let (corp_alt, ship_tid) = alt_db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .expect("demo character 90_000_001")
            .clone();
        let mut ship = snap
            .items
            .get(&ch.active_ship_id)
            .expect("demo active ship")
            .clone();
        let corp = ch.corporation_id;
        ch.character_id = cid_alt;
        ch.user_id = uid_alt;
        ch.name = "CosmeticsAltPilot".into();
        ch.alliance_id = Some(99_000_001);
        ch.active_ship_id = ship_alt;
        ch.balance = eve_db::IskCents::from_isk(50_000_000);
        ship.item_id = ship_alt;
        ship.owner_id = cid_alt;
        ship.type_id = 587;
        snap.characters.insert(cid_alt, ch);
        snap.items.insert(ship_alt, ship);
        snap.adjust_unified_plex(cid_alt, 50_000);
        for sk in [81_368u32, 82_478, 82_479, 82_480, 82_481, 82_482, 82_483] {
            snap.skills.entry(cid_alt).or_default().insert(
                sk,
                TrainedSkillRecord {
                    type_id: sk,
                    level: 5,
                    skill_points: 256_000.0,
                },
            );
        }
        (corp, 587i32)
    });
    alt_db.with_mut_snapshot(|snap| {
        let json = serde_json::json!({
            "plex_balances": {},
            "omega_subscriptions": {},
            "user_emails": {},
            "user_tags": {},
            "accepted_agreements": {},
            "redeemed_codes": [],
            "user_entitlements": {},
            "payment_tokens": {},
            "billing_schedules": {},
            "char_corp_logo_ships": { (cid_alt as u64).to_string(): [ship_tid as u64] },
            "char_alliance_logo_ships": { (cid_alt as u64).to_string(): [ship_tid as u64] },
        })
        .to_string();
        snap.owner_notes.insert(
            -8_500_000_000_000,
            eve_db::OwnerNoteRecord {
                note_id: -8_500_000_000_000,
                character_id: -85,
                item_id: 0,
                label: "S:QUASAR_IDENTITY_STORE".to_string(),
                note: json,
                timestamp_unix: 0,
            },
        );
    });

    let uid_root = 77_802_u64;
    let cid_root = 90_778_002_i64;
    let corp_root = root_db.with_mut_snapshot(|snap| {
        let mut ch = snap
            .characters
            .get(&90_000_001)
            .expect("demo character 90_000_001")
            .clone();
        let corp = ch.corporation_id;
        ch.character_id = cid_root;
        ch.user_id = uid_root;
        ch.name = "CosmeticsRootPilot".into();
        snap.characters.insert(cid_root, ch);
        corp
    });

    let alt_player = make_session(
        Some(uid_alt),
        Some(cid_alt),
        Some(corp_alt),
        service_roles::ROLE_PLAYER_DEFAULT,
    );
    let alt_gm = make_session(
        Some(uid_alt),
        Some(cid_alt),
        Some(corp_alt),
        service_roles::ROLE_GM_DEFAULT | service_roles::ROLE_GM_MASK,
    );
    let root_player = make_session(
        Some(uid_root),
        Some(cid_root),
        Some(corp_root),
        service_roles::ROLE_PLAYER_DEFAULT,
    );
    let root_gm = make_session(
        Some(uid_root),
        Some(cid_root),
        Some(corp_root),
        service_roles::ROLE_GM_DEFAULT | service_roles::ROLE_GM_MASK,
    );

    // 1. F-T16A-01: Logo entitlement pruning on `alt_db` updates per-DB logo generation and stays removed across `sync_all_to_db`.
    for (idx, field, msg_name) in [
        (0i32, "attr.corporation", "eve_public.cosmetic.ship.logo.Corporation"),
        (1i32, "attr.alliance", "eve_public.cosmetic.ship.logo.Alliance"),
    ] {
        let req = eve_proto::pb::message("eve_public.cosmetic.ship.logo.DisplayRequest")
            .set("id.ship.sequential", ship_alt as u64)
            .set("id.index", idx)
            .set(field, eve_proto::pb::message(msg_name))
            .must_encode();
        let rsp = alt_router.handle_public_request(
            &alt_player,
            &make_pub_req("eve_public.cosmetic.ship.logo.DisplayRequest", req, None),
            None,
            false,
            now,
        );
        assert_eq!(rsp.status_code, STATUS_OK);
    }
    prune_revoked_logo_entitlement_with_db(
        &alt_db,
        &alt_router.macho_notify_db_sink,
        &alt_router.macho_notify_sink,
        &alt_router.paired_legacy_macho_notify_sink,
        cid_alt as u64,
        ship_tid as u32,
        true,
    );
    alt_router.sync_all_to_db();
    let dict_after_prune = alt_db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_alt as u64));
    assert_eq!(
        dict_after_prune,
        PyRep::Dict(vec![(PyRep::Integer(0), PyRep::Integer(1))]),
        "alliance logo slot 1 must stay pruned across alt_router.sync_all_to_db"
    );
    assert!(root_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(LIVE_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_none_or(|d| {
                d.get("ship_logos")
                    .and_then(|v| v.as_object())
                    .is_none_or(|m| !m.contains_key(&(ship_alt as u64).to_string()))
            })
    }));

    // 2. F-T16A-01 + F-T16A-02: `strip_ship_cosmetics_for_ships(&alt_db, ...)` clears both ship logos and 3rd-party SKINs
    //    and prevents stale in-memory state from resurrecting them on subsequent `sync_all_to_db`.
    let strip_hex = "skin_t16a_strip";
    let grant_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.GrantRequest",
    )
    .set("skin.hex", strip_hex)
    .set("unactivated", 3u64)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_gm,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.GrantRequest",
                    grant_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let lic_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.ActivateRequest",
    )
    .set("license.character.sequential", cid_alt as u32)
    .set("license.skin.hex", strip_hex)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.ActivateRequest",
                    lic_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let apply_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.ApplyRequest",
    )
    .set("license.character.sequential", cid_alt as u32)
    .set("license.skin.hex", strip_hex)
    .set("ship.sequential", ship_alt as u64)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.ApplyRequest",
                    apply_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    strip_ship_cosmetics_for_ships(&alt_db, &[ship_alt]);
    alt_router.sync_all_to_db();
    assert_eq!(
        alt_db.with_snapshot(|s| enabled_cosmetics_dict_from_snapshot(s, ship_alt as u64)),
        PyRep::Dict(Vec::new()),
        "ship logos must remain stripped in alt_db after sync_all_to_db"
    );
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_none_or(|d| {
                d.get("applied_thirdparty_skins")
                    .and_then(|v| v.as_object())
                    .is_none_or(|m| !m.contains_key(&(ship_alt as u64).to_string()))
            })
    }));
    let ship_get_req = eve_proto::pb::message("eve_public.cosmetic.ship.api.GetRequest")
        .set("ship.sequential", ship_alt as u64)
        .must_encode();
    let ship_get_rsp = alt_router.handle_public_request(
        &alt_player,
        &make_pub_req("eve_public.cosmetic.ship.api.GetRequest", ship_get_req, None),
        None,
        false,
        now,
    );
    assert_eq!(ship_get_rsp.status_code, STATUS_OK);
    assert!(!String::from_utf8_lossy(&ship_get_rsp.payload.unwrap().value).contains(strip_hex));

    // 3. F-T16A-02: Per-DB redeemed SKIN generation tracking prevents gen=1 on `root_db` from masking gen=1 on `alt_db`.
    let redeem_skin = |target_router: &PublicGatewayRouter,
                       gm_sess: &SessionState,
                       holder_sess: &SessionState,
                       holder_cid: i64,
                       skin_hex: &str| {
        let hold_bytes = eve_proto::pb::message("eve.assetholding.asset.api.HoldRequest")
            .set("ship_skin_license.license.skin.hex", skin_hex)
            .set("ship_skin_license.capacity", 2u64)
            .must_encode();
        let hold_rsp = target_router.handle_public_request(
            gm_sess,
            &make_pub_req("eve.assetholding.asset.api.HoldRequest", hold_bytes, None),
            None,
            false,
            now,
        );
        assert_eq!(hold_rsp.status_code, STATUS_OK);
        let hold_dyn = reg
            .decode_dynamic_or_wire(
                "eve.assetholding.asset.api.HoldResponse",
                &hold_rsp.payload.unwrap().value,
            )
            .expect("decode HoldResponse");
        let asset_uuid = match hold_dyn.get(1) {
            Some(DynamicValue::Message(m)) => match m.get(1) {
                Some(DynamicValue::Bytes(b)) if b.len() == 16 => b.clone(),
                other => panic!("expected 16-byte HoldResponse asset uuid, got {other:?}"),
            },
            other => panic!("expected HoldResponse identifier message, got {other:?}"),
        };
        let ent_id = eve_proto::pb::message("eve_public.assetholding.entitlement.Identifier")
            .set("holder.character.sequential", holder_cid as u32)
            .set("asset.uuid", asset_uuid.as_slice())
            .set("group_by.name", "t16a")
            .must_encode();
        let dd_bytes = eve_proto::pb::message("eve.assetholding.entitlement.api.DirectDeliveryRequest")
            .add_with("entitlements", |e| {
                e.set_raw_message("entitlement", ent_id.clone())
                    .set("quantity", 1u64)
            })
            .must_encode();
        assert_eq!(
            target_router
                .handle_public_request(
                    gm_sess,
                    &make_pub_req("eve.assetholding.entitlement.api.DirectDeliveryRequest", dd_bytes, None),
                    None,
                    false,
                    now,
                )
                .status_code,
            STATUS_OK
        );
        let red_bytes = eve_proto::pb::message("eve_public.assetholding.entitlement.api.RedeemRequest")
            .set_raw_message("entitlement", ent_id)
            .must_encode();
        assert_eq!(
            target_router
                .handle_public_request(
                    holder_sess,
                    &make_pub_req("eve_public.assetholding.entitlement.api.RedeemRequest", red_bytes, None),
                    None,
                    false,
                    now,
                )
                .status_code,
            STATUS_OK
        );
    };

    redeem_skin(&router, &root_gm, &root_player, cid_root, "skin_t16a_red_root");
    let root_owned = router.handle_public_request(
        &root_player,
        &make_pub_req(
            "eve_public.cosmetic.ship.skin.thirdparty.license.api.GetOwnedRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(root_owned.status_code, STATUS_OK);

    redeem_skin(&alt_router, &alt_gm, &alt_player, cid_alt, "skin_t16a_red_alt");
    let alt_owned = alt_router.handle_public_request(
        &alt_player,
        &make_pub_req(
            "eve_public.cosmetic.ship.skin.thirdparty.license.api.GetOwnedRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(alt_owned.status_code, STATUS_OK);
    assert!(
        String::from_utf8_lossy(&alt_owned.payload.unwrap().value).contains("skin_t16a_red_alt"),
        "alt_router GetOwnedRequest must observe alt_db SKIN redemption despite root_db sharing generation 1"
    );
    alt_router.sync_all_to_db();
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_some_and(|d| {
                d.get("skin_licenses")
                    .and_then(|v| v.as_object())
                    .is_some_and(|m| m.contains_key(&format!("{}:skin_t16a_red_alt", cid_alt as u32)))
            })
    }));

    // 4. F-T16A-02: `purge_revoked_skin_listings` on `alt_db` stays purged across `alt_router.sync_all_to_db`,
    //    and `settle_completed_skinr_jobs_for_db(&alt_db, ...)` settles jobs on `alt_db` only.
    let create_listing = eve_proto::pb::message(
        "eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingRequest",
    )
    .set("price_isk.units", 500_000i64)
    .set("price_isk.nanos", 0i32)
    .set("skin.character.sequential", cid_alt as u32)
    .set("skin.skin.hex", strip_hex)
    .set("duration", eve_proto::quasar::GoogleDuration { seconds: 86_400, nanos: 0 })
    .set("quantity", 1u32)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.market.skin.listing.api.InitiateCreateListingRequest",
                    create_listing,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let revoke_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.RevokeRequest",
    )
    .set("license.character.sequential", cid_alt as u32)
    .set("license.skin.hex", strip_hex)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_gm,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.license.api.admin.RevokeRequest",
                    revoke_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    alt_router.sync_all_to_db();
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(MARKET_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<CosmeticsMarketData>(j).ok())
            .is_none_or(|d| !d.skin_listings.values().any(|l| l.skin_hex == strip_hex))
    }));
    let all_listings = alt_router.handle_public_request(
        &alt_player,
        &make_pub_req(
            "eve_public.cosmetic.market.skin.listing.api.GetAllRequest",
            Vec::new(),
            None,
        ),
        None,
        false,
        now,
    );
    assert_eq!(all_listings.status_code, STATUS_OK);
    assert!(!String::from_utf8_lossy(&all_listings.payload.unwrap().value).contains(strip_hex));

    let (coat_id, coat_binder_tid, coat_binder_cnt) = SkinrStaticCatalog::load(&sde)
        .components
        .iter()
        .find(|(_, c)| {
            !c.is_pattern() && !c.disallowed_slots.contains(&1) && c.binder_type_id > 0 && c.binder_count > 0
        })
        .map(|(&id, c)| (id, c.binder_type_id, c.binder_count))
        .expect("coating component with sequence binder");
    alt_db.with_mut_snapshot(|s| {
        let station_id = s.characters.get(&cid_alt).and_then(|c| c.station_id).unwrap_or(60_003_760);
        s.next_entity_id += 1;
        let iid = s.next_entity_id;
        s.items.insert(
            iid,
            InventoryItemRecord {
                item_id: iid,
                type_id: coat_binder_tid,
                owner_id: cid_alt,
                location_id: station_id,
                flag: InventoryFlag::Hangar,
                quantity: coat_binder_cnt as i32,
                singleton: false,
                version: 1,
                ..Default::default()
            },
        );
    });
    let inf_grant = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.component.license.infinite.api.admin.GrantRequest",
    )
    .set("component.coating.sequential", coat_id as u64)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_gm,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.component.license.infinite.api.admin.GrantRequest",
                    inf_grant,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    let init_req = eve_proto::pb::message(
        "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
    )
    .set("name", "SettleAltRifter")
    .set("line_name", "AltTick")
    .set_with("layout", |l| {
        l.add_with("slots", |sl| {
            sl.set("id.sequential", 1u64)
                .set("configuration.coating.coating.sequential", coat_id as u64)
        })
        .set("ship_type.sequential", 587u64)
        .set("pattern_blend_mode", 1i32)
    })
    .set("licenses", 1u32)
    .must_encode();
    assert_eq!(
        alt_router
            .handle_public_request(
                &alt_player,
                &make_pub_req(
                    "eve_public.cosmetic.ship.skin.thirdparty.sequencing.job.api.InitiateRequest",
                    init_req,
                    None,
                ),
                None,
                false,
                now,
            )
            .status_code,
        STATUS_OK
    );
    settle_completed_skinr_jobs_for_db(&alt_db, now + 7 * 86_400);
    assert!(alt_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_some_and(|d| {
                d.get("sequencing_jobs")
                    .and_then(|v| v.as_object())
                    .is_some_and(|jobs| {
                        !jobs.is_empty()
                            && jobs.values().all(|j| {
                                j.get("completed_unix").is_some_and(|v| !v.is_null())
                            })
                    })
            })
    }));
    assert!(root_db.with_snapshot(|s| {
        s.quasar_state_blobs
            .get(SKINR_BLOB_KEY)
            .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
            .is_none_or(|d| {
                d.get("sequencing_jobs")
                    .and_then(|v| v.as_object())
                    .is_none_or(|jobs| jobs.is_empty())
            })
    }));
}

}
