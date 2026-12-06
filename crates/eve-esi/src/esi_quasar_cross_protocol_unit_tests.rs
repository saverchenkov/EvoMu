//! Cross-protocol Quasar/MachoNet/ESI regression unit tests relocated to `eve-esi` (`#1680`).

#![forbid(unsafe_code)]

use crate::esi::char_social_routes::dispatch_char_social_route_with_claims;
use crate::esi::economy_routes::dispatch_economy_route;
use crate::esi::sample_routes::RouteExecutionResult;
use crate::quasar_gateway::{PublicGatewayRouter, STATUS_FORBIDDEN, STATUS_UNAUTHORIZED};
use crate::router::ServerContext;
use eve_db::{
    service_roles, BookmarkFolderRecord, BookmarkRecord, ContractRecord, CorporationRecord,
    InventoryFlag, InventoryItemRecord, IskCents, MarketOrderMeta, MarketOrderRecord,
    SsoTokenClaims, UpwellStructureRecord, VirtualServerClock, WorldRepository,
};
use eve_machonet::SessionState;
use eve_proto::pb;
use eve_proto::quasar::{
    AuthoritativeContext, DynamicQuasarMessage, GoogleAny, WireField, WireMessage, WireValue,
    TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::PyRep;
use eve_sde::SdeRegistry;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

static SHARED_SDE: OnceLock<Arc<SdeRegistry>> = OnceLock::new();

fn shared_sde() -> Arc<SdeRegistry> {
    Arc::clone(SHARED_SDE.get_or_init(|| Arc::new(SdeRegistry::with_canonical_seed())))
}

fn make_ctx() -> ServerContext {
    ServerContext::with_sde_and_repository(shared_sde(), Arc::new(WorldRepository::with_demo_seed()))
        .with_seeded_rng(crate::rng::TEST_MODE_DEFAULT_SEED)
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle())
}

fn test_ctx_and_clock(ts: u64) -> (ServerContext, Arc<VirtualServerClock>) {
    let clock = Arc::new(VirtualServerClock::with_fixed_base(ts));
    let ctx = ServerContext::new()
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    ctx.set_clock(clock.clone());
    (ctx, clock)
}

trait TestRouterExt {
    fn dispatch(
        &self,
        ctx: &AuthoritativeContext,
        req: &GoogleAny,
    ) -> Result<GoogleAny, (u32, String)>;
}

impl TestRouterExt for PublicGatewayRouter {
    fn dispatch(
        &self,
        ctx: &AuthoritativeContext,
        req: &GoogleAny,
    ) -> Result<GoogleAny, (u32, String)> {
        let norm = req.normalized_type_name();
        let handler = self.handlers.read().unwrap().get(norm).cloned().expect("handler");
        let dyn_msg = self
            .descriptors
            .decode_dynamic_or_wire(norm, &req.value)
            .unwrap_or_else(|_| {
                crate::services::quasar_char_skill_services::decode_wire_dynamic(norm, &req.value)
            });
        handler(ctx, req, &dyn_msg)
    }
}

fn encode_id_req(type_name: &str, id: u64) -> GoogleAny {
    let id_msg = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::Varint(id),
        }],
    }
    .encode();
    let req = WireMessage {
        fields: vec![WireField {
            field_number: 1,
            value: WireValue::LengthDelimited(id_msg),
        }],
    }
    .encode();
    GoogleAny {
        type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{type_name}"),
        value: req,
    }
}

fn make_auth_ctx(uid: u64, cid: i64, corp_id: i64, now_u: u64) -> AuthoritativeContext {
    AuthoritativeContext::for_session_at(
        Some(uid as i32),
        Some(cid as u32),
        Some(corp_id as u32),
        0,
        "tranquility",
        vec![1; 16],
        now_u,
    )
}

fn rpc_session(uid: u64, cid: i64, corp_id: i64, station_id: Option<i64>) -> SessionState {
    let mut s = SessionState::new(77_000 + uid);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp_id);
    s.station_id = station_id;
    s.solar_system_id = Some(30_000_142);
    s.region_id = Some(10_000_002);
    s.role = service_roles::ROLE_PLAYER_DEFAULT;
    s
}

fn cert_item(
    item_id: i64,
    type_id: u32,
    owner_id: i64,
    location_id: i64,
    flag: InventoryFlag,
) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id,
        type_id,
        owner_id,
        location_id,
        flag,
        quantity: 1,
        singleton: false,
        version: 1,
        ..Default::default()
    }
}

#[test]
fn achievement_cdn_uses_dynamic_esi_port_and_matches_achv_flatbuffer_crc() {
    let (ctx, _clock) = test_ctx_and_clock(1_700_000_000);
    let ctx = Arc::new(ctx);
    ctx.set_esi_port(39_555);
    assert_eq!(ctx.quasar_gateway.esi_port(), 39_555);

    let mgr = &ctx.quasar_gateway.progression.achievements;
    let expected_fb = mgr.flatbuffer_bytes();
    assert_eq!(expected_fb.get(4..8), Some(b"ACHV".as_slice()));
    let expected_crc = crate::router::cache_notifications::crc32_ieee(&expected_fb) as u32;

    let req = pb::message("eve_public.achievement.definition.api.cdn.GetLatestRequest")
        .set("no_local_version_available", true)
        .must_encode();
    let auth = AuthoritativeContext::for_session(
        Some(1),
        Some(90_000_001),
        None,
        0,
        "tranquility",
        Vec::new(),
    );
    let any = eve_proto::quasar::GoogleAny {
        type_url: format!(
            "{}eve_public.achievement.definition.api.cdn.GetLatestRequest",
            eve_proto::quasar::TYPE_EVETECH_PREFIX
        ),
        value: req,
    };
    let dyn_msg = ctx
        .quasar_gateway
        .descriptors
        .decode_dynamic_or_wire(
            "eve_public.achievement.definition.api.cdn.GetLatestRequest",
            &any.value,
        )
        .expect("decode GetLatestRequest");
    let handlers = ctx.quasar_gateway.handlers.read().unwrap();
    let rsp_any = handlers["eve_public.achievement.definition.api.cdn.GetLatestRequest"](
        &auth, &any, &dyn_msg,
    )
    .expect("GetLatestRequest must succeed");
    // Clean desktop client with empty GetLatestRequest (no current_version, no_local = false)
    // and type.evetech.net/ prefix also receives the GetLatestResponse checkpoint (#1128).
    let clean_any = eve_proto::quasar::GoogleAny {
        type_url: any.type_url.clone(),
        value: Vec::new(),
    };
    let clean_dyn =
        DynamicQuasarMessage::new("eve_public.achievement.definition.api.cdn.GetLatestRequest");
    let clean_rsp = handlers["eve_public.achievement.definition.api.cdn.GetLatestRequest"](
        &auth, &clean_any, &clean_dyn,
    )
    .expect("clean client GetLatestRequest must succeed");
    // Live V24.02 client sending matching current_version (and no_local = false) gets 200 OK
    // with authoritative checkpoint.version so FlatbufferContentProvider skips re-download (#1128).
    let matched_bytes = pb::message("eve_public.achievement.definition.api.cdn.GetLatestRequest")
        .set("current_version.major", 24u32)
        .set("current_version.minor", 1u32)
        .set("current_version.patch", mgr.sde_achievement_count as u32)
        .must_encode();
    let matched_any = eve_proto::quasar::GoogleAny {
        type_url: any.type_url.clone(),
        value: matched_bytes,
    };
    let matched_dyn = ctx
        .quasar_gateway
        .descriptors
        .decode_dynamic_or_wire(
            "eve_public.achievement.definition.api.cdn.GetLatestRequest",
            &matched_any.value,
        )
        .expect("decode matched GetLatestRequest");
    let matched_rsp = handlers["eve_public.achievement.definition.api.cdn.GetLatestRequest"](
        &auth,
        &matched_any,
        &matched_dyn,
    )
    .expect("matched current_version GetLatestRequest must succeed");
    // Stale client sending an older current_version receives authoritative 24.1.<count>, not echo.
    let stale_bytes = pb::message("eve_public.achievement.definition.api.cdn.GetLatestRequest")
        .set("current_version.major", 24u32)
        .set("current_version.minor", 0u32)
        .set("current_version.patch", 1u32)
        .add("current_version.prerelease_tags", "rc1")
        .must_encode();
    let stale_any = eve_proto::quasar::GoogleAny {
        type_url: any.type_url.clone(),
        value: stale_bytes,
    };
    let stale_dyn = ctx
        .quasar_gateway
        .descriptors
        .decode_dynamic_or_wire(
            "eve_public.achievement.definition.api.cdn.GetLatestRequest",
            &stale_any.value,
        )
        .expect("decode stale GetLatestRequest");
    let stale_rsp = handlers["eve_public.achievement.definition.api.cdn.GetLatestRequest"](
        &auth,
        &stale_any,
        &stale_dyn,
    )
    .expect("stale current_version GetLatestRequest must succeed");
    drop(handlers);
    assert_eq!(clean_rsp.value, rsp_any.value);
    assert_eq!(matched_rsp.value, rsp_any.value);
    assert_eq!(stale_rsp.value, rsp_any.value);
    assert_eq!(
        rsp_any.normalized_type_name(),
        "eve_public.achievement.definition.api.cdn.GetLatestResponse"
    );

    let wm = eve_proto::quasar::WireMessage::decode(&rsp_any.value).expect("decode response");
    let cp_bytes = wm
        .fields
        .iter()
        .find(|f| f.field_number == 1)
        .and_then(|f| f.value.as_bytes())
        .expect("checkpoint");
    let cp_wm = eve_proto::quasar::WireMessage::decode(cp_bytes).expect("decode checkpoint");
    let ver_bytes = cp_wm
        .fields
        .iter()
        .find(|f| f.field_number == 2)
        .and_then(|f| f.value.as_bytes())
        .expect("checkpoint.version");
    let ver_wm = eve_proto::quasar::WireMessage::decode(ver_bytes).expect("decode version");
    assert_eq!(
        ver_wm
            .fields
            .iter()
            .find(|f| f.field_number == 1)
            .and_then(|f| f.value.as_varint()),
        Some(24)
    );
    assert_eq!(
        ver_wm
            .fields
            .iter()
            .find(|f| f.field_number == 2)
            .and_then(|f| f.value.as_varint()),
        Some(1)
    );
    assert_eq!(
        ver_wm
            .fields
            .iter()
            .find(|f| f.field_number == 3)
            .and_then(|f| f.value.as_varint()),
        Some(mgr.sde_achievement_count as u64)
    );
    assert!(ver_wm.fields.iter().all(|f| f.field_number <= 3));
    let url = cp_wm
        .fields
        .iter()
        .find(|f| f.field_number == 1)
        .and_then(|f| f.value.as_str().ok().flatten())
        .expect("checkpoint.url");
    let path = url
        .strip_prefix("http://127.0.0.1:39555")
        .expect("checkpoint URL must reflect ctx.set_esi_port(39_555)");
    assert_eq!(
        path,
        format!(
            "/cdn/achievements/v24.1.{}/{}.fb",
            mgr.sde_achievement_count, mgr.sde_achievement_hash
        )
    );
    let crc_bytes = cp_wm
        .fields
        .iter()
        .find(|f| f.field_number == 3)
        .and_then(|f| f.value.as_bytes())
        .expect("crc");
    let crc_wm = eve_proto::quasar::WireMessage::decode(crc_bytes).expect("decode crc");
    let crc_val = crc_wm
        .fields
        .iter()
        .find(|f| f.field_number == 1)
        .and_then(|f| f.value.as_varint())
        .expect("crc u32");
    assert_eq!(crc_val as u32, expected_crc);

    let esi = crate::esi::router::EsiRouter::new(Arc::clone(&ctx));
    let http = esi.handle_request(&crate::esi::EsiHttpRequest::new("GET", path));
    assert_eq!(http.status_code, 200);
    assert_eq!(http.header("content-type"), Some("application/octet-stream"));
    assert_eq!(http.body, expected_fb);

    let legacy_json_path = path.replace(".fb", ".json");
    assert_eq!(
        esi.handle_request(&crate::esi::EsiHttpRequest::new("GET", legacy_json_path))
            .status_code,
        404
    );
}

#[tokio::test]
async fn r6_t4_03_quasar_market_acl_redaction_and_esi_public_assigned_contracts() {
    let ctx = ServerContext::new()
        .with_service_layer_bundle(eve_server_economy::service_layer_bundle())
        .with_service_layer_bundle(eve_server_social::service_layer_bundle());
    let owner_corp = 98_000_301i64;
    let outsider_corp = 98_000_302i64;
    let member_cid = 91_000_301i64;
    let outsider_cid = 91_000_302i64;
    let struct_id = 1_040_000_000_301i64;
    let jita = 60_003_760i64;
    let now_u = ctx.now_unix();

    ctx.db.with_mut_snapshot(|snap| {
        snap.corporations.insert(
            owner_corp,
            {
                let mut __corp = CorporationRecord::default();
                __corp.corporation_id = owner_corp;
                __corp.name = "OwnerCorp".into();
                __corp.ticker = "OWNR".into();
                __corp.ceo_id = member_cid;
                __corp
            },
        );
        for (cid, corp) in [(member_cid, owner_corp), (outsider_cid, outsider_corp)] {
            let mut ch = snap.characters[&90_000_001].clone();
            ch.character_id = cid;
            ch.corporation_id = corp;
            ch.user_id = cid as u64;
            snap.characters.insert(cid, ch);
        }
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35833,
                owner_corp_id: owner_corp,
                solar_system_id: 30_000_142,
                name: "Private Market Fortizar".into(),
                position: [0.0; 3],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 100.0,
                armor_hp: 100.0,
                hull_hp: 100.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            910_350,
            cert_item(910_350, 35_892, owner_corp, struct_id, InventoryFlag::ServiceSlot0),
        );
        snap.module_online_states.insert(910_350, true);
        snap.market_orders.insert(
            88_001,
            MarketOrderRecord {
                order_id: 88_001,
                owner_id: member_cid,
                station_id: struct_id,
                region_id: 10_000_002,
                type_id: 34,
                is_bid: true,
                price: IskCents::from_isk(1_000),
                vol_entered: 500,
                vol_remaining: 500,
                min_volume: 1,
                is_npc: false,
                escrow: IskCents::from_isk(500_000),
            },
        );
        snap.market_order_meta.insert(
            88_001,
            MarketOrderMeta {
                issued_unix: 1_765_432_100,
                duration_days: 14,
                range: "station".into(),
                issued_by: Some(member_cid),
                wallet_division: Some(1),
                is_corporation: false,
                state: Some("Open".into()),
            },
        );
        for (cid, assignee, avail) in [
            (92_001, 0, "Public"),
            (92_002, outsider_cid, "Public"),
            (92_003, outsider_cid, "Personal"),
        ] {
            snap.contracts.insert(
                cid,
                ContractRecord {
                    contract_id: cid,
                    issuer_id: member_cid,
                    issuer_corp_id: owner_corp,
                    assignee_id: assignee,
                    acceptor_id: None,
                    contract_type: "Auction".into(),
                    availability: avail.into(),
                    status: "Outstanding".into(),
                    title: format!("Contract {cid}"),
                    price: IskCents::from_isk(10_000),
                    start_station_id: jita,
                    end_station_id: jita,
                    date_issued_unix: now_u,
                    num_days: 7,
                    expiration_unix: now_u + 86_400,
                    item_ids: vec![910_350],
                    bid_history: vec![(outsider_cid, IskCents::from_isk(12_000), now_u)],
                    ..Default::default()
                },
            );
        }
    });

    // Part A: Quasar Structure Market ACL & Order Field Redaction
    let req_any = encode_id_req("eve.market.orders.GetOpenInStructureRequest", struct_id as u64);
    let anon_ctx = AuthoritativeContext::default();
    let outsider_ctx = make_auth_ctx(outsider_cid as u64, outsider_cid, outsider_corp, now_u);
    let member_ctx = make_auth_ctx(member_cid as u64, member_cid, owner_corp, now_u);

    assert_eq!(
        ctx.quasar_gateway.dispatch(&anon_ctx, &req_any).unwrap_err().0,
        STATUS_UNAUTHORIZED
    );
    assert_eq!(
        ctx.quasar_gateway
            .dispatch(&outsider_ctx, &req_any)
            .unwrap_err()
            .0,
        STATUS_FORBIDDEN
    );
    let ok_struct = ctx.quasar_gateway.dispatch(&member_ctx, &req_any).unwrap();
    let pub_wm = WireMessage::decode(&ok_struct.value).unwrap();
    let comp_wm = WireMessage::decode(pub_wm.fields[0].value.as_bytes().unwrap()).unwrap();
    let buy_entry_wm = WireMessage::decode(comp_wm.fields[0].value.as_bytes().unwrap()).unwrap();
    let pub_attrs_bytes = buy_entry_wm
        .fields
        .iter()
        .find(|f| f.field_number == 2)
        .unwrap()
        .value
        .as_bytes()
        .unwrap();
    let pub_attrs = WireMessage::decode(pub_attrs_bytes).unwrap();
    assert!(
        pub_attrs
            .fields
            .iter()
            .all(|f| f.field_number != 1 && f.field_number != 15),
        "Public market order response must omit issuer_character (1) and escrow (15)"
    );
    assert_eq!(
        pub_attrs
            .fields
            .iter()
            .find(|f| f.field_number == 6)
            .and_then(|f| f.value.as_varint()),
        Some(14)
    );

    // Private GetOpenForCharacterRequest retains field 1 (issuer_character) & field 15 (escrow)
    let char_ord_any = encode_id_req(
        "eve.market.orders.GetOpenForCharacterRequest",
        member_cid as u64,
    );
    let priv_rsp = ctx
        .quasar_gateway
        .dispatch(&member_ctx, &char_ord_any)
        .unwrap();
    let priv_comp = WireMessage::decode(
        WireMessage::decode(&priv_rsp.value).unwrap().fields[0]
            .value
            .as_bytes()
            .unwrap(),
    )
    .unwrap();
    let priv_buy = WireMessage::decode(priv_comp.fields[0].value.as_bytes().unwrap()).unwrap();
    let priv_attrs = WireMessage::decode(
        priv_buy
            .fields
            .iter()
            .find(|f| f.field_number == 2)
            .unwrap()
            .value
            .as_bytes()
            .unwrap(),
    )
    .unwrap();
    assert!(priv_attrs.fields.iter().any(|f| f.field_number == 1));
    assert!(priv_attrs.fields.iter().any(|f| f.field_number == 15));

    // Part B: ESI /contracts/public/* hides assignee_id != 0 and non-Public contracts, items, and bids
    let empty_q = HashMap::new();
    let reg_params = HashMap::from([("region_id".into(), "10000002".into())]);
    let pub_list: RouteExecutionResult = dispatch_economy_route(
        &ctx,
        "GET",
        "/contracts/public/{region_id}",
        &reg_params,
        &empty_q,
        None,
        1,
    )
    .unwrap();
    assert_eq!(pub_list.status_code, 200);
    let ids: Vec<i64> = pub_list
        .body
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row.get("contract_id").and_then(Value::as_i64))
        .collect();
    assert!(ids.contains(&92_001));
    assert!(!ids.contains(&92_002));
    assert!(!ids.contains(&92_003));

    for (path, cid, expected) in [
        ("/contracts/public/items/{contract_id}", "92001", 200),
        ("/contracts/public/items/{contract_id}", "92002", 404),
        ("/contracts/public/items/{contract_id}", "92003", 404),
        ("/contracts/public/bids/{contract_id}", "92001", 200),
        ("/contracts/public/bids/{contract_id}", "92002", 404),
        ("/contracts/public/bids/{contract_id}", "92003", 404),
    ] {
        let p = HashMap::from([("contract_id".into(), cid.into())]);
        let r = dispatch_economy_route(&ctx, "GET", path, &p, &empty_q, None, 1).unwrap();
        assert_eq!(r.status_code, expected, "{path} for {cid}");
    }

    // Part C: CreateContract with assigneeID > 0 normalizes default availability to "Personal"
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&member_cid) {
            ch.balance = IskCents::from_isk(1_000_000);
        }
        snap.items.insert(
            910_351,
            InventoryItemRecord {
                type_id: 34,
                quantity: 10,
                ..cert_item(910_351, 34, member_cid, jita, InventoryFlag::Hangar)
            },
        );
    });
    let mut issuer_sess = rpc_session(member_cid as u64, member_cid, owner_corp, Some(jita));
    let contract_payload = PyRep::keyval([
        ("contractType", PyRep::Integer(3)),
        ("assigneeID", PyRep::Integer(outsider_cid)),
        ("expireTime", PyRep::Integer(1440)),
        ("numDays", PyRep::Integer(3)),
        ("startStationID", PyRep::Integer(jita)),
        ("endStationID", PyRep::Integer(jita)),
        ("reward", PyRep::Real(5_000.0)),
        ("collateral", PyRep::Real(1_000.0)),
        ("items", PyRep::List(vec![PyRep::Integer(910_351)])),
    ]);
    let created_rep = ctx
        .dispatch_rpc(
            &mut issuer_sess,
            "contractProxy",
            None,
            "CreateContract",
            &[contract_payload],
            &HashMap::new(),
            None,
        )
        .await
        .unwrap();
    let created_cid = match created_rep {
        PyRep::List(ref ids) => ids.first().and_then(|v| v.as_i64()),
        PyRep::Integer(cid) => Some(cid),
        _ => created_rep.dict_get("contractID").and_then(|v| v.as_i64()),
    }
    .expect("created contractID");
    ctx.db.with_snapshot(|snap| {
        assert_eq!(snap.contracts[&created_cid].assignee_id, outsider_cid);
        assert_eq!(snap.contracts[&created_cid].availability, "Personal");
    });
}

#[tokio::test]
async fn r8_522_bookmark_rpcs_and_esi_enforce_access_group_folder_acls() {
    let ctx = make_ctx();
    let (corp_id, other_corp_id) = (98_522_001_i64, 98_522_002_i64);
    let (admin_cid, viewer_cid, zero_acl_cid, outsider_cid) =
        (90_000_001_i64, 90_000_002, 90_000_003, 90_000_004);
    let (admin_gid, view_gid, locked_fid, secret_bm_id) = (522_10_i64, 522_11, 522_20, 522_30);

    ctx.db.with_mut_snapshot(|snap| {
        let base = snap.characters.get(&admin_cid).cloned().unwrap();
        for (cid, c_corp) in [
            (admin_cid, corp_id),
            (viewer_cid, corp_id),
            (zero_acl_cid, corp_id),
            (outsider_cid, other_corp_id),
        ] {
            let mut ch = base.clone();
            ch.character_id = cid;
            ch.corporation_id = c_corp;
            ch.solar_system_id = 30_000_142;
            ch.station_id = Some(60_003_760);
            snap.characters.insert(cid, ch);
        }
        let mut corp = {
            let mut __corp = CorporationRecord::default();
            __corp.corporation_id = corp_id;
            __corp.ceo_id = admin_cid;
            __corp
        };
        corp.members.extend([admin_cid, viewer_cid, zero_acl_cid]);
        snap.corporations.insert(corp_id, corp);
        snap.corporations.insert(other_corp_id, {
            let mut __corp = CorporationRecord::default();
            __corp.corporation_id = other_corp_id;
            __corp.ceo_id = outsider_cid;
            __corp
        });
        snap.access_groups.insert(admin_gid, vec![admin_cid]);
        snap.access_groups.insert(view_gid, vec![viewer_cid]);
        snap.bookmark_folders.insert(
            locked_fid,
            BookmarkFolderRecord {
                folder_id: locked_fid,
                owner_id: admin_cid,
                folder_name: "BlackOps Staging".into(),
                is_shared: true,
                corporation_id: Some(corp_id),
                admin_group_id: Some(admin_gid),
                view_group_id: Some(view_gid),
                ..Default::default()
            },
        );
        snap.bookmarks.insert(
            secret_bm_id,
            BookmarkRecord {
                bookmark_id: secret_bm_id,
                owner_id: admin_cid,
                label: "Titan Safe".into(),
                solar_system_id: 30_000_142,
                x: 1000.0,
                y: 2000.0,
                z: 3000.0,
                item_id: None,
                memo: "classified".into(),
                folder_id: Some(locked_fid),
                is_shared: true,
            },
        );
    });

    let kw = HashMap::new();
    let mut zero_sess = SessionState {
        user_id: Some(3),
        character_id: Some(zero_acl_cid),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        station_id: Some(60_003_760),
        ..Default::default()
    };
    let mut viewer_sess = SessionState {
        user_id: Some(2),
        character_id: Some(viewer_cid),
        corporation_id: Some(corp_id),
        solar_system_id: Some(30_000_142),
        station_id: Some(60_003_760),
        ..Default::default()
    };

    let z_flds = ctx
        .dispatch_rpc(&mut zero_sess, "bookmark", None, "GetFolders", &[], &kw, None)
        .await
        .unwrap();
    let z_bms = ctx
        .dispatch_rpc(&mut zero_sess, "bookmark", None, "GetBookmarks", &[], &kw, None)
        .await
        .unwrap();
    assert!(!format!("{z_flds:?}").contains("BlackOps Staging"));
    assert!(!format!("{z_bms:?}").contains("Titan Safe"));
    assert!(ctx
        .dispatch_rpc(
            &mut zero_sess,
            "bookmark",
            None,
            "AddToKnownFolders",
            &[PyRep::Integer(locked_fid), PyRep::Bool(true)],
            &kw,
            None
        )
        .await
        .is_err());
    assert!(ctx
        .dispatch_rpc(
            &mut zero_sess,
            "bookmark",
            None,
            "CopyBookmarksToFolderAndSubfolder",
            &[PyRep::List(vec![PyRep::Integer(secret_bm_id)]), PyRep::None],
            &kw,
            None
        )
        .await
        .is_err());
    assert!(ctx
        .dispatch_rpc(
            &mut zero_sess,
            "bookmark",
            None,
            "BookmarkLocation",
            &[
                PyRep::String("Injected".into()),
                PyRep::String(String::new()),
                PyRep::Integer(locked_fid)
            ],
            &kw,
            None
        )
        .await
        .is_err());

    let v_bms = ctx
        .dispatch_rpc(
            &mut viewer_sess,
            "bookmark",
            None,
            "GetBookmarks",
            &[],
            &kw,
            None
        )
        .await
        .unwrap();
    assert!(format!("{v_bms:?}").contains("Titan Safe"));
    assert!(ctx
        .dispatch_rpc(
            &mut viewer_sess,
            "bookmark",
            None,
            "AddToKnownFolders",
            &[PyRep::Integer(locked_fid), PyRep::Bool(true)],
            &kw,
            None
        )
        .await
        .is_ok());
    let copied = ctx
        .dispatch_rpc(
            &mut viewer_sess,
            "bookmark",
            None,
            "CopyBookmarksToFolderAndSubfolder",
            &[PyRep::List(vec![PyRep::Integer(secret_bm_id)]), PyRep::None],
            &kw,
            None
        )
        .await
        .expect("viewer copy");
    let copied_bm_id = match copied.dict_get("bookmarkIDs") {
        Some(PyRep::List(v)) => v[0].as_i64().unwrap(),
        other => panic!("unexpected bookmarkIDs: {other:?}"),
    };
    assert!(ctx
        .dispatch_rpc(
            &mut viewer_sess,
            "bookmark",
            None,
            "MoveBookmarksToFolderAndSubfolder",
            &[
                PyRep::List(vec![PyRep::Integer(copied_bm_id)]),
                PyRep::Integer(locked_fid)
            ],
            &kw,
            None
        )
        .await
        .is_err());

    let mut p_corp = HashMap::new();
    p_corp.insert("corporation_id".into(), corp_id.to_string());
    let empty_q = HashMap::new();
    let mk_claims = |cid: i64| SsoTokenClaims {
        sub: format!("CHARACTER:EVE:{cid}"),
        name: "Test".into(),
        owner: "owner".into(),
        user_id: 1,
        character_id: cid,
        scp: vec!["esi-bookmarks.read_corporation_bookmarks.v1".into()],
        iss: "evomu".into(),
        aud: vec!["EVE Online".into()],
        iat: 1_700_000_000,
        exp: 1_900_000_000,
        jti: "jti".into(),
    };

    assert_eq!(
        dispatch_char_social_route_with_claims(
            &ctx,
            "GET",
            "/corporations/{corporation_id}/bookmarks",
            &p_corp,
            &empty_q,
            Some(&mk_claims(outsider_cid)),
            b""
        )
        .unwrap()
        .status_code,
        403
    );
    for ep in [
        "/corporations/{corporation_id}/bookmarks",
        "/corporations/{corporation_id}/bookmarks/folders",
    ] {
        let z_res = dispatch_char_social_route_with_claims(
            &ctx,
            "GET",
            ep,
            &p_corp,
            &empty_q,
            Some(&mk_claims(zero_acl_cid)),
            b"",
        )
        .unwrap();
        assert_eq!(z_res.body.unwrap(), serde_json::json!([]));
    }
    let v_res = dispatch_char_social_route_with_claims(
        &ctx,
        "GET",
        "/corporations/{corporation_id}/bookmarks",
        &p_corp,
        &empty_q,
        Some(&mk_claims(viewer_cid)),
        b"",
    )
    .unwrap();
    let v_body = v_res.body.unwrap();
    let v_arr = v_body.as_array().unwrap();
    assert_eq!(v_arr.len(), 1);
    assert_eq!(v_arr[0]["bookmark_id"], secret_bm_id);
}
