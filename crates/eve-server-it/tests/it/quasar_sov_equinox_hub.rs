//! Equinox Sovereignty Hub state tests: resources, fuel, upgrades and workforce transfers.
//!
//! Every notice asserted here is produced by a server-side state transition triggered through a
//! real Quasar `publicGatewaySvc.SendRequest` RPC (or the hourly fuel simulation those RPCs run),
//! never by calling a `publish_*` helper.

#![forbid(unsafe_code)]

use eve_db::{corp_roles, InventoryItemRecord, UpwellStructureRecord};
use eve_machonet::SessionState;
use eve_proto::quasar::{
    encode_bytes_field, encode_varint_field, EvePublicNotice, EvePublicRequest, EvePublicResponse,
    GoogleAny, GoogleTimestamp, QuasarMessage, WireMessage, TYPE_GOOGLEAPIS_PREFIX,
};
use eve_proto::PyRep;
use eve_server::quasar_gateway::{STATUS_BAD_REQUEST, STATUS_FORBIDDEN, STATUS_NOT_FOUND, STATUS_OK};
use eve_server::router::ServerContext;
use eve_server::services::sov_services::{TYPE_MAGMATIC_GAS, TYPE_SOVEREIGNTY_HUB};
use std::collections::HashMap;
use tokio::sync::mpsc::Receiver;

const PILOT: i64 = 90_000_001;
const OTHER: i64 = 90_000_002;
const CORP: i64 = 98_000_001;
const JITA: u32 = 30_000_142;
const NULL_A: u32 = 30_000_669; // N3-JBX (connected sovereign null-sec)
const NULL_B: u32 = 30_000_671; // GN-PDU (1 jump from N3-JBX)
const HUB_A: i64 = 1_020_000_001;
const HUB_B: i64 = 1_020_000_002;
const GAS_ITEM: i64 = 990_001;
const UPGRADE_ITEM: i64 = 990_003;
const STATION_GAS: i64 = 990_004;
const STATION_UPGRADE: i64 = 990_005;
/// Demo-seed active ship of `PILOT` and the Jita 4-4 station.
const PILOT_SHIP: i64 = 100_000_001;
const JITA_STATION: i64 = 60_003_760;
/// SDE `Minor Threat Detection Array 1` (group 4768 Sovereignty Hub Site Detection Upgrades).
const MINOR_THREAT_1: u64 = 82_499;

pub(crate) fn sess(sid: u64, cid: i64, corp: i64, sys: u32, corp_role: u64) -> SessionState {
    let mut s = SessionState::new(sid);
    s.user_id = Some(1);
    s.character_id = Some(cid);
    s.corporation_id = Some(corp);
    s.solar_system_id = Some(sys);
    s.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;
    s.corp_role = corp_role;
    s
}

type LegalSession = SessionState;

/// Builds a DB-backed legal player session and verifies `assert_it_legal_fixture`.
pub(crate) fn legal_sess(
    ctx: &ServerContext,
    sid: u64,
    cid: i64,
    corp: i64,
    sys: u32,
    corp_role: u64,
) -> LegalSession {
    let mut uid = 1_u64;
    ctx.db.with_mut_snapshot(|snap| {
        if !snap.characters.contains_key(&cid) {
            let mut base = snap.characters.get(&PILOT).cloned().expect("PILOT seeded");
            base.character_id = cid;
            base.name = format!("Equinox Pilot {cid}");
            let clone_ship_id = 100_100_000 + cid.rem_euclid(1_000_000);
            if let Some(mut ship) = snap.items.get(&base.active_ship_id).cloned() {
                ship.item_id = clone_ship_id;
                ship.owner_id = cid;
                snap.items.insert(clone_ship_id, ship);
                base.active_ship_id = clone_ship_id;
            }
            snap.characters.insert(cid, base);
        }
        let ch = snap.characters.get_mut(&cid).expect("character present");
        ch.solar_system_id = sys;
        if sys != JITA {
            ch.station_id = None;
            ch.structure_id = None;
        }
        let dock_id = ch.station_id.or(ch.structure_id);
        let ship_id = ch.active_ship_id;
        uid = ch.user_id;
        if let Some(sh) = snap.items.get_mut(&ship_id) {
            match dock_id {
                Some(dock) => {
                    sh.location_id = dock;
                    sh.flag = eve_db::InventoryFlag::Hangar;
                }
                None => {
                    sh.location_id = i64::from(sys);
                    sh.flag = eve_db::InventoryFlag::None;
                }
            }
        }
    });
    let mut s = sess(sid, cid, corp, sys, corp_role);
    s.user_id = Some(uid);
    s.character_id = Some(cid);
    crate::common::sync_legal_corp_member(
        ctx,
        &mut s,
        cid,
        corp,
        &format!("Equinox Corp {corp}"),
        &format!("EQ{:02}", corp.rem_euclid(100)),
        false,
        corp_role,
        None,
    );
    s.role = eve_machonet::service_roles::ROLE_PLAYER_DEFAULT;
    crate::common::assert_it_legal_fixture(
        ctx,
        "quasar_sov_equinox_hub::legal_sess",
        &s,
        !eve_db::is_npc_corporation(&ctx.sde, corp),
        corp_role,
    );
    s
}

pub(crate) async fn rpc(ctx: &ServerContext, s: &mut SessionState, ty: &str, value: Vec<u8>) -> EvePublicResponse {
    let req = EvePublicRequest {
        issued: Some(GoogleTimestamp { seconds: ctx.now_unix() as i64, nanos: 0 }),
        correlation_uuid: b"equinox-hub".to_vec(),
        payload: Some(GoogleAny { type_url: format!("{TYPE_GOOGLEAPIS_PREFIX}{ty}"), value }),
        external_origin: "eve-client".into(),
        application_instance_uuid: b"app-equinox".to_vec(),
        authoritative_context: None,
        trace_context: None,
    };
    let rep = ctx
        .dispatch_rpc(s, "publicGatewaySvc", None, "SendRequest", &[PyRep::Bytes(req.encode_proto())], &HashMap::new(), None)
        .await
        .expect("SendRequest");
    let PyRep::KeyVal(entries) = &rep else { panic!("expected KeyVal, got {rep:?}") };
    let bytes = entries
        .iter()
        .find_map(|(k, v)| match (k.as_str(), v) {
            ("response_proto", PyRep::Bytes(b)) => Some(b.clone()),
            _ => None,
        })
        .expect("response_proto");
    EvePublicResponse::decode_proto(&bytes).expect("decode EvePublicResponse")
}

pub(crate) async fn subscribe(ctx: &ServerContext, s: &mut SessionState) -> Receiver<EvePublicNotice> {
    ctx.dispatch_rpc(s, "publicGatewaySvc", None, "Subscribe", &[], &HashMap::new(), None).await.expect("Subscribe");
    ctx.quasar_gateway.take_stream_receiver(s.session_id).expect("stream rx")
}

pub(crate) fn drain(rx: &mut Receiver<EvePublicNotice>) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    while let Ok(n) = rx.try_recv() {
        if let Some(p) = n.payload {
            out.push((p.normalized_type_name().to_string(), p.value));
        }
    }
    out
}

pub(crate) fn idm(v: u64) -> Vec<u8> {
    let mut b = Vec::new();
    encode_varint_field(1, v, &mut b);
    b
}

pub(crate) fn id_req(field: u32, v: u64) -> Vec<u8> {
    let mut b = Vec::new();
    encode_bytes_field(field, &idm(v), &mut b);
    b
}

pub(crate) fn field(bytes: &[u8], n: u32) -> Option<Vec<u8>> {
    let wm = WireMessage::decode(bytes).ok()?;
    wm.fields.iter().find(|f| f.field_number == n).and_then(|f| f.value.as_bytes().map(|b| b.to_vec()))
}

pub(crate) fn fields(bytes: &[u8], n: u32) -> Vec<Vec<u8>> {
    let wm = WireMessage::decode(bytes).expect("decode");
    wm.fields.iter().filter(|f| f.field_number == n).filter_map(|f| f.value.as_bytes().map(|b| b.to_vec())).collect()
}

pub(crate) fn varint(bytes: &[u8], n: u32) -> Option<u64> {
    let wm = WireMessage::decode(bytes).ok()?;
    wm.fields.iter().find(|f| f.field_number == n).and_then(|f| f.value.as_varint())
}

fn ok_payload(r: EvePublicResponse) -> Vec<u8> {
    assert_eq!(r.status_code, STATUS_OK, "unexpected status: {}", r.status_message);
    r.payload.map(|p| p.value).unwrap_or_default()
}

pub(crate) fn structure(id: i64, owner: i64, sys: u32, type_id: u32) -> UpwellStructureRecord {
    UpwellStructureRecord {
        structure_id: id,
        type_id,
        owner_corp_id: owner,
        solar_system_id: sys,
        name: format!("Structure {id}"),
        position: [200_000.0, 0.0, 0.0],
        state: "ShieldVulnerable".into(),
        quantum_core_installed: true,
        fuel_blocks: 0,
        shield_hp: 5_000.0,
        armor_hp: 5_000.0,
        hull_hp: 5_000.0,
        reinforced_until_unix: 0,
        last_damage_tick: 0,
        last_damage_unix: 0,
        self_destruct_at_unix: None,
    }
}

fn resources(ctx_payload: &[u8]) -> (u64, u64, u64, u64) {
    let p = field(ctx_payload, 1).expect("power");
    let w = field(ctx_payload, 2).expect("workforce");
    (varint(&p, 1).unwrap_or(0), varint(&p, 2).unwrap_or(0), varint(&w, 1).unwrap_or(0), varint(&w, 2).unwrap_or(0))
}

fn fuel_add(item: i64, amount: u64, hub: i64) -> Vec<u8> {
    let mut b = id_req(1, item as u64);
    encode_varint_field(2, amount, &mut b);
    encode_bytes_field(3, &idm(hub as u64), &mut b);
    b
}

fn configure(hub: i64, cfg: Vec<u8>) -> Vec<u8> {
    let mut b = id_req(1, hub as u64);
    encode_bytes_field(2, &cfg, &mut b);
    b
}

fn has(notices: &[(String, Vec<u8>)], name: &str) -> bool {
    notices.iter().any(|(t, _)| t == name)
}

#[tokio::test]
async fn test_equinox_hub_resources_fuel_and_upgrades_state_backed() {
    // parity: quasar:eveProto/generated/eve_public/sovereignty/hub/api/notices_pb2.pyj
    eve_testkit::attest(&[
        "quasar:eveProto/generated/eve_public/sovereignty/hub/api/notices_pb2.pyj",
    ]);
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    const STABILITY_GEN: u64 = 87_950; // Electric Stability Generator: 200 power, 2,700 workforce, 7 Magmatic Gas/hr
    let null_planets: Vec<i64> = ctx
        .sde
        .celestials_in_system(NULL_A)
        .into_iter()
        .filter(|c| c.group_id == 7)
        .map(|c| c.celestial_id)
        .collect();
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT) {
            ch.solar_system_id = NULL_A;
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.structures.insert(HUB_A, structure(HUB_A, CORP, NULL_A, TYPE_SOVEREIGNTY_HUB));
        // Fuel in the pilot's active ship (pilot is in the hub's system), upgrade inside the hub,
        // plus decoy stacks left in a Jita station hangar that must not be consumable.
        for (id, ty, qty, loc) in [
            (GAS_ITEM, TYPE_MAGMATIC_GAS, 1_000, PILOT_SHIP),
            (UPGRADE_ITEM, STABILITY_GEN as u32, 1, HUB_A),
            (STATION_GAS, TYPE_MAGMATIC_GAS, 1_000, JITA_STATION),
            (STATION_UPGRADE, STABILITY_GEN as u32, 1, JITA_STATION),
        ] {
            snap.items.insert(id, InventoryItemRecord { item_id: id, type_id: ty, owner_id: PILOT, location_id: loc, quantity: qty, ..Default::default() });
        }
    });
    let mut s = legal_sess(&ctx, 61_001, PILOT, CORP, NULL_A, corp_roles::ROLE_DIRECTOR);
    let mut rx = subscribe(&ctx, &mut s).await;

    // Definitions enumerate exact V24 SDE upgrade types (`Minor Threat Detection Array 1` = 200 power, 1,800 wf, 0 fuel;
    // `Electric Stability Generator` = 200 power, 2,700 wf, 7 Magmatic Gas/hr).
    let defs = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.GetDefinitionsRequest", Vec::new()).await);
    let def_threat = fields(&defs, 1).into_iter().find(|d| field(d, 1).and_then(|i| varint(&i, 1)) == Some(MINOR_THREAT_1)).expect("SDE upgrade 82499");
    assert_eq!((varint(&def_threat, 2), varint(&def_threat, 3), field(&def_threat, 4)), (Some(200), Some(1_800), None));
    let def_stab = fields(&defs, 1).into_iter().find(|d| field(d, 1).and_then(|i| varint(&i, 1)) == Some(STABILITY_GEN)).expect("SDE upgrade 87950");
    assert_eq!((varint(&def_stab, 2), varint(&def_stab, 3)), (Some(200), Some(2_700)));

    // Without anchored Orbital Skyhooks, only luminosity-scaled stellar power is available (0 planetary power/workforce).
    let exp_star_p = eve_server::services::quasar_sov_hub::star_power_for_system(&ctx.sde, NULL_A);
    let res_no_sh = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.api.GetResourcesRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(resources(&res_no_sh), (exp_star_p, 0, 0, 0));

    // Anchor active Orbital Skyhooks on N3-JBX planets -> harvests planetary power and workforce.
    ctx.db.with_mut_snapshot(|snap| {
        for (idx, pid) in null_planets.iter().copied().enumerate() {
            let sh_id = 1_000_000_200 + idx as i64;
            snap.structures.insert(sh_id, structure(sh_id, CORP, NULL_A, eve_server::services::sov_services::TYPE_ORBITAL_SKYHOOK));
            snap.sov_runtime.skyhook_planets.insert(sh_id, pid);
            snap.sov_runtime.skyhook_active.insert(sh_id, true);
        }
    });
    let (exp_planet_p, exp_planet_w): (u64, u64) = ctx
        .sde
        .celestials_in_system(NULL_A)
        .into_iter()
        .filter(|c| c.group_id == 7)
        .map(|c| eve_server::services::quasar_sov_hub::planet_yield_for_planet(c.type_id, c.radius))
        .fold((0, 0), |(ap, aw), (p, w)| (ap + p, aw + w));
    let exp_total_p = exp_star_p + exp_planet_p;
    let res = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.api.GetResourcesRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(resources(&res), (exp_total_p, 0, exp_planet_w, 0));

    // Fuel: ownership, role and inventory are enforced; fuel is deducted from the caller's stack.
    let mut other = legal_sess(&ctx, 61_002, OTHER, 98_000_002, NULL_A, corp_roles::ROLE_DIRECTOR);
    assert_eq!(rpc(&ctx, &mut other, "eve_public.sovereignty.hub.fuel.api.AddRequest", fuel_add(GAS_ITEM, 10, HUB_A)).await.status_code, STATUS_FORBIDDEN);
    let mut no_role = legal_sess(&ctx, 61_003, 90_000_003, CORP, NULL_A, 0);
    assert_eq!(rpc(&ctx, &mut no_role, "eve_public.sovereignty.hub.fuel.api.AddRequest", fuel_add(GAS_ITEM, 10, HUB_A)).await.status_code, STATUS_FORBIDDEN);
    assert_eq!(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.AddRequest", fuel_add(GAS_ITEM, 5_000, HUB_A)).await.status_code, STATUS_BAD_REQUEST);
    assert_eq!(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.AddRequest", fuel_add(STATION_GAS, 10, HUB_A)).await.status_code, STATUS_BAD_REQUEST, "fuel in a station hangar is not at the hub");
    ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.AddRequest", fuel_add(GAS_ITEM, 500, HUB_A)).await);
    assert_eq!(ctx.db.with_snapshot(|snap| snap.items.get(&GAS_ITEM).map(|i| i.quantity)), Some(500));
    let fuel = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.GetRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(field(&fuel, 1).and_then(|f| varint(&f, 2)), Some(500));
    drain(&mut rx);

    // Install + online Electric Stability Generator (87950): consumes the item, allocates (200, 2,700) budget.
    let mut remote = id_req(1, STATION_UPGRADE as u64);
    encode_bytes_field(3, &idm(HUB_A as u64), &mut remote);
    assert_eq!(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.ProcessConfigurationRequest", remote).await.status_code, STATUS_BAD_REQUEST, "upgrade in a station hangar is not at the hub");
    let mut proc = id_req(1, UPGRADE_ITEM as u64);
    let mut cfg = Vec::new();
    encode_bytes_field(1, &idm(STABILITY_GEN), &mut cfg);
    encode_varint_field(2, 1, &mut cfg);
    encode_bytes_field(2, &cfg, &mut proc);
    encode_bytes_field(3, &idm(HUB_A as u64), &mut proc);
    let hu = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.ProcessConfigurationRequest", proc).await);
    let up = field(&field(&hu, 1).unwrap(), 2).expect("installed upgrade");
    assert_eq!(field(&up, 2).and_then(|a| varint(&a, 2)), Some(2), "POWER_STATE_ONLINE");
    let n = drain(&mut rx);
    assert!(has(&n, "eve_public.sovereignty.hub.upgrade.api.HubUpgradesConfiguredNotice"));
    assert!(has(&n, "eve_public.sovereignty.hub.api.ResourcesSimulatedNotice"));
    assert!(ctx.db.with_snapshot(|snap| !snap.items.contains_key(&UPGRADE_ITEM)));
    let res = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.api.GetResourcesRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(resources(&res), (exp_total_p, 200, exp_planet_w, 2_700));

    // Hourly fuel burn (7/h): 10h burns 70; 100 more hours exhausts the bay -> POWER_STATE_LOW.
    // Reconfiguring at +59m and +118m must not reset the burn clock: one full hour still burns.
    let reconfig = || {
        let mut b = Vec::new();
        let mut c = Vec::new();
        encode_bytes_field(1, &idm(STABILITY_GEN), &mut c);
        encode_varint_field(2, 1, &mut c);
        encode_bytes_field(2, &c, &mut b);
        encode_bytes_field(3, &idm(HUB_A as u64), &mut b);
        b
    };
    for _ in 0..2 {
        ctx.advance_secs(59 * 60);
        ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.ProcessConfigurationRequest", reconfig()).await);
    }
    let fuel = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.GetRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(field(&fuel, 1).and_then(|f| varint(&f, 2)), Some(479), "14 startup + 7 hourly burned from 500");
    ctx.advance_secs(36_000 - 2 * 59 * 60);
    let fuel = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.GetRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(field(&fuel, 1).and_then(|f| varint(&f, 2)), Some(416));
    assert_eq!(field(&fuel, 1).and_then(|f| varint(&f, 3)), Some(7));
    ctx.advance_secs(360_000);
    let hu = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.GetHubUpgradesRequest", id_req(1, HUB_A as u64)).await);
    let up = field(&field(&hu, 1).unwrap(), 2).unwrap();
    assert_eq!(field(&up, 2).and_then(|a| varint(&a, 2)), Some(3), "POWER_STATE_LOW");
    let n = drain(&mut rx);
    assert!(has(&n, "eve_public.sovereignty.hub.upgrade.api.HubUpgradesSimulatedNotice"));
    let sim = n.iter().find(|(t, _)| t == "eve_public.sovereignty.hub.api.ResourcesSimulatedNotice").expect("resources simulated");
    assert_eq!(field(&sim.1, 3).and_then(|p| varint(&p, 2)), Some(0), "low-power upgrade releases its power allocation");

    // Re-onlining a starved upgrade without fuel keeps it POWER_STATE_LOW.
    let hu = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.ProcessConfigurationRequest", reconfig()).await);
    let up = field(&field(&hu, 1).unwrap(), 2).unwrap();
    assert_eq!(field(&up, 2).and_then(|a| varint(&a, 2)), Some(3), "still POWER_STATE_LOW without fuel");
    drain(&mut rx);

    // Refuelling restores the upgrade (simulated notice again).
    ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.fuel.api.AddRequest", fuel_add(GAS_ITEM, 100, HUB_A)).await);
    assert!(has(&drain(&mut rx), "eve_public.sovereignty.hub.upgrade.api.HubUpgradesSimulatedNotice"));

    // Query installed upgrade attributes via GetRequest
    let mut ident = Vec::new();
    encode_bytes_field(1, &idm(HUB_A as u64), &mut ident);
    encode_bytes_field(2, &idm(STABILITY_GEN), &mut ident);
    let mut get_up = Vec::new();
    encode_bytes_field(1, &ident, &mut get_up);
    let up_resp = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.GetRequest", get_up.clone()).await);
    assert!(field(&up_resp, 1).is_some());

    // Uninstall destroys the installed upgrade without returning an item and emits UninstalledNotice.
    let mut un = Vec::new();
    encode_bytes_field(1, &ident, &mut un);
    assert_eq!(rpc(&ctx, &mut no_role, "eve_public.sovereignty.hub.upgrade.api.UninstallRequest", un.clone()).await.status_code, STATUS_FORBIDDEN);
    ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.UninstallRequest", un).await);
    assert!(has(&drain(&mut rx), "eve_public.sovereignty.hub.upgrade.api.UninstalledNotice"));
    assert!(ctx.db.with_snapshot(|snap| !snap.items.values().any(|i| i.type_id == STABILITY_GEN as u32 && i.location_id == HUB_A)));
    assert_eq!(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.upgrade.api.GetRequest", get_up).await.status_code, STATUS_NOT_FOUND);
}

#[tokio::test]
async fn test_equinox_hub_workforce_transfer_network_state_backed() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT) {
            ch.solar_system_id = NULL_A;
            ch.station_id = None;
            ch.structure_id = None;
        }
        snap.structures.insert(HUB_A, structure(HUB_A, CORP, NULL_A, TYPE_SOVEREIGNTY_HUB));
        snap.structures.insert(HUB_B, structure(HUB_B, CORP, NULL_B, TYPE_SOVEREIGNTY_HUB));
        snap.structures.insert(1_000_000_301, structure(1_000_000_301, CORP, NULL_A, eve_server::services::sov_services::TYPE_ORBITAL_SKYHOOK));
        snap.sov_runtime.skyhook_planets.insert(1_000_000_301, 40_042_173); // N3-JBX V (Temperate)
        snap.sov_runtime.skyhook_active.insert(1_000_000_301, true);
    });
    let mut s = legal_sess(&ctx, 61_011, PILOT, CORP, NULL_A, corp_roles::ROLE_STATION_MANAGER);
    let mut rx = subscribe(&ctx, &mut s).await;

    let net = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.GetNetworkableHubsRequest", id_req(1, HUB_A as u64)).await);
    let hubs = fields(&net, 1);
    assert_eq!(hubs.len(), 1);
    assert_eq!(field(&hubs[0], 1).and_then(|h| varint(&h, 1)), Some(HUB_B as u64));
    assert_eq!(field(&hubs[0], 2).and_then(|h| varint(&h, 1)), Some(NULL_B as u64));

    let cfg = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.GetConfigurationRequest", id_req(1, HUB_A as u64)).await);
    assert_eq!(field(&cfg, 1).and_then(|c| varint(&c, 1)), Some(1), "default mode inactive");
    let b_before = resources(&ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.api.GetResourcesRequest", id_req(1, HUB_B as u64)).await));

    // Export 1000 workforce from N3-JBX to GN-PDU: disconnected until GN-PDU imports.
    let mut exp = Vec::new();
    encode_bytes_field(3, &idm(NULL_B as u64), &mut exp);
    encode_varint_field(2, 1_000, &mut exp);
    let mut export_cfg = Vec::new();
    encode_bytes_field(3, &exp, &mut export_cfg);
    let mut too_much = Vec::new();
    encode_bytes_field(3, &idm(NULL_B as u64), &mut too_much);
    encode_varint_field(2, 100_000, &mut too_much);
    let mut too_much_cfg = Vec::new();
    encode_bytes_field(3, &too_much, &mut too_much_cfg);
    assert_eq!(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.ConfigureRequest", configure(HUB_A, too_much_cfg)).await.status_code, STATUS_BAD_REQUEST);
    let mut other = legal_sess(&ctx, 61_012, OTHER, 98_000_002, NULL_A, corp_roles::ROLE_DIRECTOR);
    assert_eq!(rpc(&ctx, &mut other, "eve_public.sovereignty.hub.workforce.api.ConfigureRequest", configure(HUB_A, export_cfg.clone())).await.status_code, STATUS_FORBIDDEN);
    ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.ConfigureRequest", configure(HUB_A, export_cfg)).await);
    let n = drain(&mut rx);
    let conf = n.iter().find(|(t, _)| t == "eve_public.sovereignty.resource.transfer.workforce.api.ConfiguredNotice").expect("ConfiguredNotice");
    assert_eq!(field(&conf.1, 4).and_then(|h| varint(&h, 1)), Some(HUB_A as u64));
    assert!(field(&conf.1, 3).and_then(|c| field(&c, 3)).is_some(), "new configuration is export");
    let st = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.GetStateRequest", id_req(1, HUB_A as u64)).await);
    assert!(field(&st, 1).and_then(|s| field(&s, 3)).and_then(|e| field(&e, 6)).is_some(), "export disconnected");

    // GN-PDU imports from N3-JBX: N3-JBX export becomes connected (StateChangedNotice in N3-JBX).
    let mut src = Vec::new();
    encode_bytes_field(1, &idm(NULL_A as u64), &mut src);
    let mut imp = Vec::new();
    encode_bytes_field(1, &src, &mut imp);
    let mut import_cfg = Vec::new();
    encode_bytes_field(2, &imp, &mut import_cfg);
    ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.ConfigureRequest", configure(HUB_B, import_cfg)).await);
    let n = drain(&mut rx);
    let changed = n.iter().find(|(t, _)| t == "eve_public.sovereignty.resource.transfer.workforce.api.StateChangedNotice").expect("StateChangedNotice for N3-JBX hub");
    assert_eq!(field(&changed.1, 4).and_then(|h| varint(&h, 1)), Some(HUB_A as u64));
    assert!(field(&changed.1, 3).and_then(|s| field(&s, 3)).and_then(|e| field(&e, 5)).is_some(), "export connected");
    let st_b = ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.workforce.api.GetStateRequest", id_req(1, HUB_B as u64)).await);
    let src_state = field(&field(&field(&st_b, 1).unwrap(), 2).unwrap(), 1).expect("import source");
    assert_eq!(varint(&src_state, 2), Some(1_000));
    let b_after = resources(&ok_payload(rpc(&ctx, &mut s, "eve_public.sovereignty.hub.api.GetResourcesRequest", id_req(1, HUB_B as u64)).await));
    assert_eq!(b_after.2, b_before.2 + 1_000, "imported workforce raises GN-PDU availability");
}

#[tokio::test]
async fn test_quasar_space_locations_measurements_npcstation_and_tags() {
    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_economy::service_layer_bundle()).with_service_layer_bundle(eve_server_social::service_layer_bundle());
    crate::common::pin_clock(&ctx);
    let mut user = sess(61_020, PILOT, CORP, JITA, 0);
    let mut gm = sess(61_021, PILOT, CORP, JITA, 0);
    gm.role = eve_machonet::service_roles::ROLE_GM_DEFAULT;
    let mut rx = subscribe(&ctx, &mut user).await;

    // 1. Space locations: ResolveLocationsRequest, GetAllSolarSystemsRequest, GetLocationsWithinSecurityRequest.
    let mut loc_req_item = Vec::new();
    encode_bytes_field(2, &idm(JITA as u64), &mut loc_req_item);
    let mut resolve_req = Vec::new();
    encode_bytes_field(1, &loc_req_item, &mut resolve_req);
    let resolved = ok_payload(rpc(&ctx, &mut user, "eve.space.location.api.ResolveLocationsRequest", resolve_req).await);
    let jita_loc = field(&field(&resolved, 1).expect("locations"), 1).expect("first location");
    assert_eq!(field(&jita_loc, 1).and_then(|r| varint(&r, 1)), Some(10_000_002), "The Forge region");
    assert_eq!(field(&jita_loc, 2).and_then(|c| field(&c, 1)).and_then(|c| varint(&c, 1)), Some(20_000_020), "Kimotoro constellation");
    assert_eq!(field(&jita_loc, 2).and_then(|c| field(&c, 2)).and_then(|s| varint(&s, 1)), Some(JITA as u64));

    let all_sys = ok_payload(rpc(&ctx, &mut user, "eve.space.location.api.GetAllSolarSystemsRequest", Vec::new()).await);
    assert!(!fields(&all_sys, 1).is_empty(), "SDE solar systems returned");

    let mut min_lim = Vec::new();
    min_lim.push((1 << 3) | 5);
    min_lim.extend_from_slice(&0.85f32.to_le_bytes());
    encode_varint_field(2, 1, &mut min_lim);
    let mut sec_req = Vec::new();
    encode_bytes_field(1, &min_lim, &mut sec_req);
    let sec_locs = ok_payload(rpc(&ctx, &mut user, "eve.space.api.GetLocationsWithinSecurityRequest", sec_req).await);
    assert!(fields(&sec_locs, 1).iter().any(|l| l == &jita_loc), "Jita included in high-sec locations");

    // 2. NPC station query: Jita 4-4 (60003760) location and Caldari Navy (1000035) owner.
    let st_rsp = ok_payload(rpc(&ctx, &mut user, "eve.space.npcstation.api.GetRequest", id_req(1, JITA_STATION as u64)).await);
    assert_eq!(field(&st_rsp, 1).as_deref(), Some(jita_loc.as_slice()));
    assert_eq!(field(&st_rsp, 2).and_then(|o| varint(&o, 1)), Some(1_000_035));
    assert_eq!(rpc(&ctx, &mut user, "eve.space.npcstation.api.GetRequest", id_req(1, 999_999_999)).await.status_code, 404);

    // 3. Space measurements: RecordRequest (admin-gated, rejects NaN) -> Recorded notice -> QueryRequest.
    let (mut m_id, mut m_attr, mut m_req) = (Vec::new(), Vec::new(), Vec::new());
    eve_proto::quasar::encode_string_field(1, "jump_traffic", &mut m_id);
    encode_bytes_field(1, &jita_loc, &mut m_attr);
    m_attr.push((2 << 3) | 1);
    m_attr.extend_from_slice(&42.5f64.to_le_bytes());
    encode_bytes_field(1, &m_id, &mut m_req);
    encode_bytes_field(2, &m_attr, &mut m_req);
    assert_eq!(rpc(&ctx, &mut user, "eve.space.measurement.api.RecordRequest", m_req.clone()).await.status_code, STATUS_FORBIDDEN);
    let (mut nan_attr, mut nan_req) = (Vec::new(), Vec::new());
    encode_bytes_field(1, &jita_loc, &mut nan_attr);
    nan_attr.push((2 << 3) | 1);
    nan_attr.extend_from_slice(&f64::NAN.to_le_bytes());
    encode_bytes_field(1, &m_id, &mut nan_req);
    encode_bytes_field(2, &nan_attr, &mut nan_req);
    assert_eq!(rpc(&ctx, &mut gm, "eve.space.measurement.api.RecordRequest", nan_req).await.status_code, STATUS_BAD_REQUEST);
    ok_payload(rpc(&ctx, &mut gm, "eve.space.measurement.api.RecordRequest", m_req).await);
    let m_notices = drain(&mut rx);
    assert!(m_notices.iter().any(|(t, _)| t == "eve.space.measurement.api.Recorded"));
    let mut q_req = Vec::new();
    encode_bytes_field(1, &m_id, &mut q_req);
    let q_rsp = ok_payload(rpc(&ctx, &mut user, "eve.space.measurement.api.QueryRequest", q_req).await);
    let first_m = field(&q_rsp, 1).expect("measurement result");
    assert_eq!(field(&first_m, 1).as_deref(), Some(jita_loc.as_slice()));
    let val_bits = WireMessage::decode(&first_m).unwrap().fields.iter().find(|f| f.field_number == 2).and_then(|f| f.value.as_fixed64()).expect("double bits");
    assert!((f64::from_bits(val_bits) - 42.5).abs() < 1e-6);

    // 4. Space tags: ApplyRequest (admin-gated) -> Applied notice -> GetTagsRequest / GetLocationsRequest / QueryRequest -> RemoveRequest.
    let (mut tag_id, mut tag_spec, mut apply_req) = (Vec::new(), Vec::new(), Vec::new());
    eve_proto::quasar::encode_string_field(1, "trade_hub", &mut tag_id);
    encode_bytes_field(1, &tag_id, &mut tag_spec);
    encode_varint_field(2, 1, &mut tag_spec);
    encode_bytes_field(2, &jita_loc, &mut apply_req);
    encode_bytes_field(3, &tag_spec, &mut apply_req);
    assert_eq!(rpc(&ctx, &mut user, "eve.space.tag.admin.api.ApplyRequest", apply_req.clone()).await.status_code, STATUS_FORBIDDEN);
    ok_payload(rpc(&ctx, &mut gm, "eve.space.tag.admin.api.ApplyRequest", apply_req).await);
    let tag_notices = drain(&mut rx);
    assert!(tag_notices.iter().any(|(t, _)| t == "eve.space.tag.api.Applied"));

    let mut gt_loc = Vec::new();
    encode_bytes_field(3, &idm(JITA as u64), &mut gt_loc);
    let mut gt_req = Vec::new();
    encode_bytes_field(1, &gt_loc, &mut gt_req);
    let gt_rsp = ok_payload(rpc(&ctx, &mut user, "eve.space.location.api.GetTagsRequest", gt_req).await);
    let tagged_loc = field(&field(&gt_rsp, 1).expect("locations"), 1).expect("tagged_location");
    assert_eq!(field(&tagged_loc, 2).and_then(|t| field(&t, 1)), Some(b"trade_hub".to_vec()));

    let mut gl_req = Vec::new();
    encode_bytes_field(1, &tag_id, &mut gl_req);
    let gl_rsp = ok_payload(rpc(&ctx, &mut user, "eve.space.tag.api.GetLocationsRequest", gl_req).await);
    assert_eq!(field(&field(&gl_rsp, 1).expect("result"), 2).as_deref(), Some(jita_loc.as_slice()));

    let (mut term, mut tq_req) = (Vec::new(), Vec::new());
    encode_bytes_field(2, &tag_id, &mut term);
    encode_bytes_field(1, &term, &mut tq_req);
    let tq_rsp = ok_payload(rpc(&ctx, &mut user, "eve.space.tag.api.QueryRequest", tq_req.clone()).await);
    assert_eq!(field(&tq_rsp, 1).as_deref(), Some(jita_loc.as_slice()));

    let mut rm_req = Vec::new();
    encode_bytes_field(2, &jita_loc, &mut rm_req);
    encode_bytes_field(3, &tag_id, &mut rm_req);
    ok_payload(rpc(&ctx, &mut gm, "eve.space.tag.admin.api.RemoveRequest", rm_req).await);
    assert!(drain(&mut rx).iter().any(|(t, _)| t == "eve.space.tag.api.Removed"));
    let tq_after = ok_payload(rpc(&ctx, &mut user, "eve.space.tag.api.QueryRequest", tq_req).await);
    assert!(fields(&tq_after, 1).is_empty(), "tag removed from Jita");
}
