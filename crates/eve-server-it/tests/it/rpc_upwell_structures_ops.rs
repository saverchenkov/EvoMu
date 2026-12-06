//! Authentic state-backed integration tests for Upwell Structure Operations:
//! - `structureControl`: `BoardStructure`, `EjectFromStructure`, `GetStructurePilot`, `ReleaseControl`, `TakeControl`
//! - `structureDeployment`: `CancelUnanchor`, `Unanchor`
//! - `structureJumpBridgeMgr`: `CmdJumpThroughStructureStargate`, `GetJbStructureDestination`, `GetLinkedStructure`
//! - `structureAssetSafety`: `MoveCorpAssetsToSafety`, `MoveEjectTimeGM`
//! - `structureCargoDelivery`: `DropOffItems`
//! - `structureDeliveries`: `Deliver`

#![forbid(unsafe_code)]

use std::collections::HashMap;

use glam::DVec3;
use eve_db::{InventoryFlag, InventoryItemRecord, UpwellStructureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_server::router::ServerContext;

use crate::common;

const PILOT_1: i64 = 90_000_001;
const PILOT_2: i64 = 90_000_002;
const CORP_1: i64 = 98_000_001;

fn field<'a>(rep: &'a PyRep, key: &str) -> &'a PyRep {
    match rep {
        PyRep::KeyVal(entries) => entries
            .get(key)
            .unwrap_or_else(|| panic!("missing keyval field: {key}")),
        PyRep::Dict(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == Some(key))
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("missing dict field: {key}")),
        other => panic!("expected KeyVal or Dict, got {other:?}"),
    }
}

async fn rpc(
    ctx: &ServerContext,
    sess: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let kw = HashMap::new();
    ctx.dispatch_rpc(sess, service, None, method, args, &kw, None).await
}

async fn login_pilot_char(
    ctx: &ServerContext,
    sess_id: u64,
    username: &str,
    password: &str,
    char_id: i64,
) -> SessionState {
    let mut sess = SessionState::new(sess_id);
    common::login_pilot(ctx, &mut sess, username, password).await;
    rpc(ctx, &mut sess, "charUnboundMgr", "SelectCharacterID", &[PyRep::Integer(char_id)])
        .await
        .expect("SelectCharacterID");
    sess
}

fn grant_item(
    ctx: &ServerContext,
    owner_id: i64,
    location_id: i64,
    type_id: u32,
    flag: InventoryFlag,
    quantity: i32,
) -> i64 {
    ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let id = snap.next_entity_id;
        snap.items.insert(
            id,
            InventoryItemRecord {
                item_id: id,
                type_id,
                owner_id,
                location_id,
                flag,
                quantity,
                singleton: quantity == 1,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
        id
    })
}

#[tokio::test]
async fn test_structure_control_and_unanchoring() {
    // parity: rpc:structureControl.BoardStructure
    // parity: rpc:structureControl.EjectFromStructure
    // parity: rpc:structureControl.GetStructurePilot
    // parity: rpc:structureControl.ReleaseControl
    // parity: rpc:structureControl.TakeControl
    // parity: rpc:structureDeployment.CancelUnanchor
    // parity: rpc:structureDeployment.Unanchor

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let struct_id = 991_000_101;
    let sys_id = 30_000_142; // Jita

    let mut sess1 = login_pilot_char(&ctx, 30_001, "demo", "demo-secret", PILOT_1).await;
    sess1.corporation_id = Some(CORP_1);
    sess1.solar_system_id = Some(sys_id);

    // Insert active Fortizar belonging to CORP_1 with PILOT_1 as CEO
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_1) {
            ch.corporation_id = CORP_1;
        }
        snap.corporations.entry(CORP_1).or_default().ceo_id = PILOT_1;
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35833, // Fortizar
                owner_corp_id: CORP_1,
                solar_system_id: sys_id,
                name: "Citadel Prime".into(),
                position: [0.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 1000,
                shield_hp: 50000.0,
                armor_hp: 50000.0,
                hull_hp: 50000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
    });

    // 1. structureControl: initially unpiloted
    let pilot_none = rpc(&ctx, &mut sess1, "structureControl", "GetStructurePilot", &[PyRep::Integer(struct_id)])
        .await
        .expect("GetStructurePilot initially None");
    assert_eq!(pilot_none, PyRep::None);

    // 2. structureControl: TakeControl
    sess1.structure_id = Some(struct_id);
    sess1.station_id = None;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_1) {
            ch.structure_id = Some(struct_id);
            ch.station_id = None;
        }
    });
    let control_rep = rpc(&ctx, &mut sess1, "structureControl", "TakeControl", &[PyRep::Integer(struct_id)])
        .await
        .expect("TakeControl");
    assert_eq!(field(&control_rep, "pilotID"), &PyRep::Integer(PILOT_1));
    assert_eq!(field(&control_rep, "structureID"), &PyRep::Integer(struct_id));

    // Verify GetStructurePilot reflects PILOT_1
    let pilot_rep = rpc(&ctx, &mut sess1, "structureControl", "GetStructurePilot", &[PyRep::Integer(struct_id)])
        .await
        .expect("GetStructurePilot after TakeControl");
    assert_eq!(pilot_rep, PyRep::Integer(PILOT_1));

    // 3. structureControl: ReleaseControl
    let rel_rep = rpc(&ctx, &mut sess1, "structureControl", "ReleaseControl", &[PyRep::Integer(struct_id)])
        .await
        .expect("ReleaseControl");
    assert_eq!(rel_rep, PyRep::None);

    // 4. structureControl: BoardStructure
    let board_rep = rpc(&ctx, &mut sess1, "structureControl", "BoardStructure", &[PyRep::Integer(struct_id)])
        .await
        .expect("BoardStructure");
    assert_eq!(field(&board_rep, "pilotID"), &PyRep::Integer(PILOT_1));
    assert_eq!(field(&board_rep, "boarded"), &PyRep::Bool(true));

    // 5. structureControl: EjectFromStructure
    let eject_rep = rpc(&ctx, &mut sess1, "structureControl", "EjectFromStructure", &[PyRep::Integer(struct_id)])
        .await
        .expect("EjectFromStructure");
    assert_eq!(field(&eject_rep, "boarded"), &PyRep::Bool(false));

    // 6. structureDeployment: Unanchor (requires CEO / Director / Station Manager)
    let mut sess_member = login_pilot_char(&ctx, 30_099, "other", "other-secret", PILOT_2).await;
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_2) {
            ch.corporation_id = CORP_1;
        }
    });
    sess_member.corporation_id = Some(CORP_1);
    sess_member.corp_role = 0;
    assert_eq!(
        rpc(&ctx, &mut sess_member, "structureDeployment", "Unanchor", &[PyRep::Integer(struct_id)]).await.unwrap_err().code,
        "InsufficientCorpRoles"
    );

    let unanchor_rep = rpc(&ctx, &mut sess1, "structureDeployment", "Unanchor", &[PyRep::Integer(struct_id)])
        .await
        .expect("Unanchor");
    let complete_time = field(&unanchor_rep, "unanchorCompleteUnix").as_i64().expect("complete timestamp");
    assert_eq!(complete_time, ctx.now_unix() as i64 + 7 * 86_400);

    // Verify unanchoring twice returns error
    let unanchor_err = rpc(&ctx, &mut sess1, "structureDeployment", "Unanchor", &[PyRep::Integer(struct_id)])
        .await
        .expect_err("Unanchor already active");
    assert_eq!(unanchor_err.code, "StructureAlreadyUnanchoring");

    // 7. structureDeployment: CancelUnanchor (zero-role corp member rejected, CEO allowed)
    assert_eq!(
        rpc(&ctx, &mut sess_member, "structureDeployment", "CancelUnanchor", &[PyRep::Integer(struct_id)]).await.unwrap_err().code,
        "InsufficientCorpRoles"
    );
    let cancel_rep = rpc(&ctx, &mut sess1, "structureDeployment", "CancelUnanchor", &[PyRep::Integer(struct_id)])
        .await
        .expect("CancelUnanchor");
    assert_eq!(field(&cancel_rep, "unanchoringCancelled"), &PyRep::Bool(true));
}

#[tokio::test]
async fn test_structure_jumpbridge_safety_and_deliveries() {
    // parity: rpc:structureJumpBridgeMgr.CmdJumpThroughStructureStargate
    // parity: rpc:structureJumpBridgeMgr.GetJbStructureDestination
    // parity: rpc:structureJumpBridgeMgr.GetLinkedStructure
    // parity: rpc:structureAssetSafety.MoveCorpAssetsToSafety
    // parity: rpc:structureAssetSafety.MoveEjectTimeGM
    // parity: rpc:structureCargoDelivery.DropOffItems
    // parity: rpc:structureDeliveries.Deliver

    let ctx = ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle());
    common::pin_clock(&ctx);

    let sys_a = 30_004_712u32; // NOL-M9 (Delve sov null-sec)
    let sys_b = 30_004_713u32; // O-IOAI (Delve sov null-sec, ~1.10 LY)
    let gate_a_id = 992_000_201;
    let gate_b_id = 992_000_202;
    let ship_id = 100_000_001;

    let mut sess1 = login_pilot_char(&ctx, 30_002, "demo", "demo-secret", PILOT_1).await;
    sess1.corporation_id = Some(CORP_1);
    sess1.solar_system_id = Some(sys_a);
    sess1.ship_id = Some(ship_id);
    sess1.station_id = None;
    sess1.structure_id = None;

    // Set up Ansiblex jump bridge pair
    let gate_a_pos = [10_500.0, 0.0, 0.0];
    let gate_b_pos = [20_000.0, 0.0, 0.0];

    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_1) {
            ch.solar_system_id = sys_a;
            ch.station_id = None;
            ch.structure_id = None;
            ch.corporation_id = CORP_1;
            ch.active_ship_id = ship_id;
        }
        snap.corporations.entry(CORP_1).or_default().ceo_id = PILOT_1;

        snap.structures.insert(
            gate_a_id,
            UpwellStructureRecord {
                structure_id: gate_a_id,
                type_id: 35841, // Ansiblex Jump Gate
                owner_corp_id: CORP_1,
                solar_system_id: sys_a,
                name: "Ansiblex NOL-M9 Alpha".into(),
                position: gate_a_pos,
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10000.0,
                armor_hp: 10000.0,
                hull_hp: 10000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
        snap.structures.insert(
            gate_b_id,
            UpwellStructureRecord {
                structure_id: gate_b_id,
                type_id: 35841, // Ansiblex Jump Gate
                owner_corp_id: CORP_1,
                solar_system_id: sys_b,
                name: "Ansiblex O-IOAI Beta".into(),
                position: gate_b_pos,
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10000.0,
                armor_hp: 10000.0,
                hull_hp: 10000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0, self_destruct_at_unix: None,
            },
        );
        let mut ext = eve_server::services::station_structure::structure_upwell_ops::load_ext_state(snap);
        ext.jump_bridge_links.insert(gate_a_id, gate_b_id);
        ext.jump_bridge_links.insert(gate_b_id, gate_a_id);
        eve_server::services::station_structure::structure_upwell_ops::save_ext_state(snap, &ext);

        // Add 1,000 units of Liquid Ozone fuel to Gate A
        snap.items.insert(
            1_200_000_101,
            InventoryItemRecord {
                item_id: 1_200_000_101,
                type_id: 16273, // Liquid Ozone
                owner_id: CORP_1,
                location_id: gate_a_id,
                flag: InventoryFlag::StructureFuel,
                quantity: 1_000,
                singleton: false,
                version: 1,
                dynamic_attributes: HashMap::new(),
                source_mutaplasmid_id: None,
                insured_payout_isk: 0.0,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
            },
        );
    });

    sess1.solar_system_id = Some(sys_a);
    sess1.station_id = None;
    sess1.structure_id = None;
    sess1.ship_id = Some(ship_id);

    let handle_a = ctx.systems.get_or_spawn(sys_a);
    let _ = handle_a
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 601, // Ibis
                position: DVec3::new(10_000.0, 0.0, 0.0), // 0m from gate A
                velocity: DVec3::ZERO,
                max_velocity: 1000.0,
                inertia: 1.0,
                mass: 100_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            ctx.build_ship_combat_state(PILOT_1, ship_id, 601),
        )
        .await;

    // 1. structureJumpBridgeMgr: GetLinkedStructure
    let linked = rpc(&ctx, &mut sess1, "structureJumpBridgeMgr", "GetLinkedStructure", &[PyRep::Integer(gate_a_id)])
        .await
        .expect("GetLinkedStructure");
    assert_eq!(linked, PyRep::Tuple(vec![PyRep::Integer(gate_b_id), PyRep::Integer(sys_b as i64)]));

    // 2. structureJumpBridgeMgr: GetJbStructureDestination
    let dest = rpc(&ctx, &mut sess1, "structureJumpBridgeMgr", "GetJbStructureDestination", &[PyRep::Integer(gate_a_id)])
        .await
        .expect("GetJbStructureDestination");
    assert_eq!(dest, PyRep::Integer(sys_b as i64));

    // 3. structureJumpBridgeMgr: CmdJumpThroughStructureStargate
    ctx.advance_secs(12);
    let jump_res = rpc(&ctx, &mut sess1, "structureJumpBridgeMgr", "CmdJumpThroughStructureStargate", &[PyRep::Integer(gate_a_id)])
        .await
        .expect("CmdJumpThroughStructureStargate");
    let jump_sys = field(&jump_res, "solarSystemID").as_i64().expect("solarSystemID");
    assert_eq!(jump_sys, sys_b as i64);

    // 4. structureAssetSafety: MoveCorpAssetsToSafety
    let _corp_item = grant_item(&ctx, CORP_1, gate_b_id, 34, InventoryFlag::Hangar, 500); // 500 Tritanium
    let safety_rep = rpc(
        &ctx,
        &mut sess1,
        "structureAssetSafety",
        "MoveCorpAssetsToSafety",
        &[PyRep::Integer(sys_b as i64), PyRep::Integer(gate_b_id)],
    )
    .await
    .expect("MoveCorpAssetsToSafety");
    assert_eq!(field(&safety_rep, "ownerID"), &PyRep::Integer(CORP_1));
    let wrap_id = field(&safety_rep, "wrapID").as_i64().expect("wrapID");
    assert!(wrap_id > 0);

    // 5. structureAssetSafety: MoveEjectTimeGM (requires GM role)
    sess1.role = eve_machonet::service_roles::ROLE_GMS;
    let gm_rep = rpc(&ctx, &mut sess1, "structureAssetSafety", "MoveEjectTimeGM", &[PyRep::Integer(wrap_id), PyRep::Integer(3600)])
        .await
        .expect("MoveEjectTimeGM");
    assert_eq!(gm_rep, PyRep::Bool(true));
    let deliverable_after = ctx.db.with_snapshot(|snap| {
        eve_server::services::station_structure::structure_upwell_ops::load_ext_state(snap)
            .asset_safety_wraps
            .get(&wrap_id)
            .map(|w| w.deliverable_after_unix)
    });
    assert_eq!(deliverable_after, Some(3600));
    sess1.role = eve_machonet::service_roles::ROLE_PLAYER;

    // 6. structureDeliveries: Deliver
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_1) {
            ch.structure_id = Some(gate_b_id);
        }
    });
    let hangar_item = grant_item(&ctx, PILOT_1, gate_b_id, 35, InventoryFlag::Hangar, 20); // 20 Pyerite
    let deliver_rep = rpc(
        &ctx,
        &mut sess1,
        "structureDeliveries",
        "Deliver",
        &[PyRep::Integer(gate_b_id), PyRep::Integer(hangar_item), PyRep::Integer(PILOT_2)],
    )
    .await
    .expect("Deliver item");
    assert_eq!(deliver_rep, PyRep::None);

    ctx.db.with_snapshot(|snap| {
        let it = snap.items.get(&hangar_item).expect("delivered item");
        assert_eq!(it.owner_id, PILOT_2);
        assert_eq!(it.flag, InventoryFlag::Deliveries);
    });

    // 7. structureCargoDelivery: DropOffItems
    // Pilot undocked near gate_b in sys_b
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&PILOT_1) {
            ch.solar_system_id = sys_b;
            ch.station_id = None;
            ch.structure_id = None;
        }
    });
    sess1.solar_system_id = Some(sys_b);
    sess1.station_id = None;
    sess1.structure_id = None;
    let drop_item = grant_item(&ctx, PILOT_1, ship_id, 36, InventoryFlag::Cargo, 100);

    let handle_b = ctx.systems.get_or_spawn(sys_b);
    let _ = handle_b
        .spawn_ball_with_combat(
            Ball {
                id: ship_id,
                type_id: 601,
                position: DVec3::new(20_000.0, 0.0, 0.0), // 0m from gate B
                velocity: DVec3::ZERO,
                max_velocity: 1000.0,
                inertia: 1.0,
                mass: 100_000.0,
                radius: 50.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            },
            ctx.build_ship_combat_state(PILOT_1, ship_id, 601),
        )
        .await;

    // Negative: FLEX structures (Ansiblex) cannot receive cargo drop-offs
    let flex_err = rpc(
        &ctx,
        &mut sess1,
        "structureCargoDelivery",
        "DropOffItems",
        &[PyRep::List(vec![PyRep::Integer(drop_item)]), PyRep::Integer(ship_id), PyRep::Integer(gate_b_id)],
    )
    .await
    .expect_err("FLEX DropOffItems must reject with StructureNotDockable");
    assert_eq!(flex_err.code, "StructureNotDockable");

    // Positive: dockable Upwell structure (Astrahus 35832) accepts cargo drop-off into Deliveries
    let astrahus_id = 992_000_203_i64;
    let astrahus_pos = [25_000.0, 0.0, 0.0];
    ctx.db.with_mut_snapshot(|snap| {
        snap.structures.insert(
            astrahus_id,
            UpwellStructureRecord {
                structure_id: astrahus_id,
                type_id: 35832, // Astrahus
                owner_corp_id: CORP_1,
                solar_system_id: sys_b,
                name: "Astrahus O-IOAI Hub".into(),
                position: astrahus_pos,
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: 10000.0,
                armor_hp: 10000.0,
                hull_hp: 10000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
    });
    let _ = handle_b.set_ball_position(ship_id, DVec3::from_array(astrahus_pos)).await;
    let drop_rep = rpc(
        &ctx,
        &mut sess1,
        "structureCargoDelivery",
        "DropOffItems",
        &[PyRep::List(vec![PyRep::Integer(drop_item)]), PyRep::Integer(ship_id), PyRep::Integer(astrahus_id)],
    )
    .await
    .expect("DropOffItems");
    assert_eq!(drop_rep, PyRep::List(vec![PyRep::Integer(drop_item)]));

    ctx.db.with_snapshot(|snap| {
        let it = snap.items.get(&drop_item).expect("dropped off item");
        assert_eq!(it.location_id, astrahus_id);
        assert_eq!(it.flag, InventoryFlag::Deliveries);
    });
}

mod tcp_wire_support {
    use super::*;
    use eve_machonet::{
        placebo_crypto_hash, CryptoChallengePacket, CryptoHandshakeAck, CryptoHandshakeResult,
        CryptoRequestPacket, CryptoServerHandshake, MachoAddress, MachoPacket, MachoPacketType,
        MACHO_PROXY_NODE_ID, V24_BOOT_BUILD, V24_CODENAME_AT_REGION, V24_MACHO_VERSION,
        V24_VERSION_NUMBER,
    };
    use eve_proto::{marshal, MACHONETERR_WRAPPEDEXCEPTION};
    use eve_server::macho_listener::{read_framed_pyrep, write_framed_pyrep};
    use eve_testkit::client_contract::SemanticLookupContext;
    use eve_testkit::client_harness::{
        ClientErrorResponse, ClientHarness, ClientWireExchange, ClientWireFrame,
        ClientWireFrameKind, ClientWireTransport,
    };
    use std::future::Future;
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::net::tcp::OwnedWriteHalf;
    use tokio::net::TcpStream;
    use tokio::sync::mpsc;

    fn call_id_from_addr(addr: &MachoAddress) -> u64 {
        match addr {
            MachoAddress::Client { call_id, .. }
            | MachoAddress::Node { call_id, .. }
            | MachoAddress::Any { call_id, .. } => *call_id,
            MachoAddress::Broadcast { .. } => 0,
        }
    }

    pub fn decode_tcp_wire_frame(
        req_call_id: u64,
        wire_rep: PyRep,
        rpc_result: &mut Option<Result<PyRep, ClientErrorResponse>>,
    ) -> ClientWireFrame {
        let pkt = MachoPacket::from_pyrep(&wire_rep)
            .unwrap_or_else(|| panic!("invalid MachoPacket from TCP socket: {wire_rep:?}"));
        let call_id = match call_id_from_addr(&pkt.destination) {
            0 => match call_id_from_addr(&pkt.source) {
                0 => req_call_id,
                cid => cid,
            },
            cid => cid,
        };
        let kind = match pkt.packet_type {
            MachoPacketType::CallRsp => {
                let reply = match &pkt.payload {
                    PyRep::Tuple(outer) => match outer.first() {
                        Some(PyRep::SubStream(inner)) => inner.as_ref().clone(),
                        Some(other) => other.clone(),
                        None => PyRep::None,
                    },
                    other => other.clone(),
                };
                *rpc_result = Some(Ok(reply.clone()));
                ClientWireFrameKind::CallRsp { call_id, reply }
            }
            MachoPacketType::ErrorResponse => {
                let body = pkt.payload.clone();
                let err = ClientErrorResponse {
                    code: "ErrorResponse".into(),
                    message: format!("{body:?}"),
                    wire_body: body.clone(),
                    used_unmapped_custom_info_fallback: false,
                };
                *rpc_result = Some(Err(err));
                ClientWireFrameKind::ErrorResponse { call_id, body }
            }
            MachoPacketType::SessionChangeNotification => ClientWireFrameKind::SessionChange {
                packet: pkt.payload,
            },
            MachoPacketType::Notification => {
                let (event, args) = pkt
                    .extract_broadcast_notification()
                    .unwrap_or_else(|| panic!("expected 3-layer GPCS notification, got {pkt:?}"));
                ClientWireFrameKind::Notification {
                    event: event.to_owned(),
                    args: args.to_vec(),
                }
            }
            other => panic!("unexpected TCP MachoPacketType {other:?}: {pkt:?}"),
        };
        ClientWireFrame {
            kind,
            wire_packet: wire_rep,
        }
    }

    pub fn decode_wrapped_user_error(body: &PyRep) -> (String, Vec<(PyRep, PyRep)>) {
        let PyRep::Tuple(parts) = body else {
            panic!("expected ErrorResponse tuple, got {body:?}");
        };
        assert_eq!(parts[1], PyRep::Integer(MACHONETERR_WRAPPEDEXCEPTION));
        let PyRep::Tuple(inner) = &parts[2] else {
            panic!("expected inner payload tuple");
        };
        let PyRep::Bytes(raw) = &inner[0] else {
            panic!("expected marshaled exception bytes");
        };
        let PyRep::ObjectEx { header, .. } = marshal::decode(raw).expect("decode UserError") else {
            panic!("expected ObjectEx UserError");
        };
        let PyRep::Tuple(h) = *header else {
            panic!("expected ObjectEx header tuple");
        };
        assert_eq!(h[0], PyRep::Token("eveexceptions.UserError".into()));
        let PyRep::Tuple(u_args) = &h[1] else {
            panic!("expected UserError args tuple");
        };
        let name = u_args[0].as_str().expect("UserError name").to_owned();
        let PyRep::Dict(entries) = &u_args[1] else {
            panic!("expected UserError dict");
        };
        (name, entries.clone())
    }

    pub struct TcpMachoWireTransport {
        ctx: Arc<ServerContext>,
        wr: OwnedWriteHalf,
        rx: mpsc::UnboundedReceiver<PyRep>,
        client_id: u64,
        user_id: u64,
        next_call_id: u64,
    }

    impl ClientWireTransport for TcpMachoWireTransport {
        fn send_wire_call<'a>(
            &'a mut self,
            service: &'a str,
            bound_id: Option<u64>,
            method: &'a str,
            args: &'a [PyRep],
            kwargs: &'a HashMap<String, PyRep>,
        ) -> Pin<Box<dyn Future<Output = ClientWireExchange> + Send + 'a>> {
            let service = service.to_owned();
            let method = method.to_owned();
            let args_vec = args.to_vec();
            let kw_pairs: Vec<(PyRep, PyRep)> = kwargs
                .iter()
                .map(|(k, v)| (PyRep::ascii_bytes(k), v.clone()))
                .collect();
            Box::pin(async move {
                let call_id = self.next_call_id;
                self.next_call_id = self.next_call_id.saturating_add(1);
                let inner_tuple = if let Some(bid) = bound_id {
                    let oid = format!("N={MACHO_PROXY_NODE_ID}:{bid}");
                    PyRep::Tuple(vec![
                        PyRep::ascii_bytes(&oid),
                        PyRep::ascii_bytes(&method),
                        PyRep::Tuple(args_vec),
                        PyRep::Dict(kw_pairs),
                    ])
                } else {
                    PyRep::Tuple(vec![
                        PyRep::ascii_bytes(&method),
                        PyRep::Tuple(args_vec),
                        PyRep::Dict(kw_pairs),
                    ])
                };
                let is_obj = i64::from(bound_id.is_some());
                let req = MachoPacket {
                    packet_type: MachoPacketType::CallReq,
                    source: MachoAddress::Client {
                        client_id: self.client_id,
                        call_id,
                        service: None,
                    },
                    destination: MachoAddress::Node {
                        node_id: MACHO_PROXY_NODE_ID,
                        service: Some(service.clone()),
                        call_id: 0,
                    },
                    user_id: Some(self.user_id),
                    payload: PyRep::Tuple(vec![PyRep::Tuple(vec![
                        PyRep::Integer(is_obj),
                        PyRep::SubStream(Box::new(inner_tuple)),
                    ])]),
                    named_payload: HashMap::new(),
                };
                write_framed_pyrep(&mut self.wr, &req.to_pyrep())
                    .await
                    .unwrap_or_else(|e| panic!("write TCP CallReq {service}.{method}: {e}"));

                let mut frames = Vec::new();
                let mut rpc_result: Option<Result<PyRep, ClientErrorResponse>> = None;
                while rpc_result.is_none() {
                    let wire_rep = tokio::time::timeout(Duration::from_secs(10), self.rx.recv())
                        .await
                        .unwrap_or_else(|_| panic!("timed out waiting for {service}.{method} reply"))
                        .unwrap_or_else(|| panic!("TCP reader closed before {service}.{method} reply"));
                    frames.push(decode_tcp_wire_frame(call_id, wire_rep, &mut rpc_result));
                }
                while let Ok(Some(wire_rep)) =
                    tokio::time::timeout(Duration::from_millis(50), self.rx.recv()).await
                {
                    let mut ignored = None;
                    frames.push(decode_tcp_wire_frame(call_id, wire_rep, &mut ignored));
                }
                ClientWireExchange {
                    rpc_result: rpc_result.expect("CallRsp or ErrorResponse"),
                    frames,
                    marshal_errors: Vec::new(),
                }
            })
        }

        fn semantic_lookup(&self) -> Option<SemanticLookupContext<'_>> {
            Some(SemanticLookupContext {
                sde: &self.ctx.sde,
                db: &self.ctx.db,
            })
        }

        fn drain_pending_frames(&mut self) -> Vec<ClientWireFrame> {
            let mut frames = Vec::new();
            let mut ignored = None;
            while let Ok(wire_rep) = self.rx.try_recv() {
                frames.push(decode_tcp_wire_frame(0, wire_rep, &mut ignored));
            }
            frames
        }
    }

    pub async fn connect_tcp_harness(
        ctx: Arc<ServerContext>,
        addr: SocketAddr,
        username: &str,
        password: &str,
        char_id: i64,
    ) -> (ClientHarness<TcpMachoWireTransport>, tokio::task::JoinHandle<()>) {
        let mut s = TcpStream::connect(addr).await.expect("connect macho tcp");
        let _hello = read_framed_pyrep(&mut s).await.unwrap().unwrap();
        let client_ver = PyRep::Tuple(vec![
            PyRep::Integer(170_472),
            PyRep::Integer(i64::from(V24_MACHO_VERSION)),
            PyRep::Integer(0),
            PyRep::Real(V24_VERSION_NUMBER),
            PyRep::Integer(i64::from(V24_BOOT_BUILD)),
            PyRep::ascii_bytes(V24_CODENAME_AT_REGION),
        ]);
        write_framed_pyrep(&mut s, &client_ver).await.unwrap();
        write_framed_pyrep(&mut s, &CryptoRequestPacket::placebo().to_pyrep())
            .await
            .unwrap();
        assert_eq!(
            read_framed_pyrep(&mut s).await.unwrap().unwrap().as_str(),
            Some("OK CC")
        );
        write_framed_pyrep(
            &mut s,
            &CryptoChallengePacket::new_password_login(username, password).to_pyrep(),
        )
        .await
        .unwrap();
        assert_eq!(
            read_framed_pyrep(&mut s).await.unwrap().unwrap(),
            PyRep::Integer(2)
        );
        let srv_hs = CryptoServerHandshake::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
            .expect("CryptoServerHandshake");
        let hs_res = CryptoHandshakeResult {
            challenge_response_hash: placebo_crypto_hash(&srv_hs.server_challenge),
            func_output: Vec::new(),
            func_result: PyRep::Integer(0),
        };
        write_framed_pyrep(&mut s, &hs_res.to_pyrep()).await.unwrap();

        let ack = CryptoHandshakeAck::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap())
            .expect("CryptoHandshakeAck");
        let init_pkt =
            MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        assert_eq!(init_pkt.packet_type, MachoPacketType::SessionInitialStateNotification);
        let MachoAddress::Client { client_id, .. } = init_pkt.destination else {
            panic!("expected Client destination on SessionInitialStateNotification");
        };
        let sess0_pkt =
            MachoPacket::from_pyrep(&read_framed_pyrep(&mut s).await.unwrap().unwrap()).unwrap();
        assert_eq!(sess0_pkt.packet_type, MachoPacketType::SessionChangeNotification);

        let (mut rd, wr) = s.into_split();
        let (frame_tx, frame_rx) = mpsc::unbounded_channel::<PyRep>();
        let reader_task = tokio::spawn(async move {
            while let Ok(Some(rep)) = read_framed_pyrep(&mut rd).await {
                if frame_tx.send(rep).is_err() {
                    break;
                }
            }
        });

        let mut harness = ClientHarness::new(TcpMachoWireTransport {
            ctx,
            wr,
            rx: frame_rx,
            client_id,
            user_id: ack.user_id,
            next_call_id: 1,
        });
        let kw = HashMap::new();
        let sel_out = harness
            .call_exchange("charUnboundMgr", None, "SelectCharacterID", &[PyRep::Integer(char_id)], &kw)
            .await;
        assert!(sel_out.result.is_ok(), "SelectCharacterID failed: {:?}", sel_out.result);
        assert!(sel_out.violations.is_empty(), "SelectCharacterID violations: {:?}", sel_out.violations);
        (harness, reader_task)
    }
}

#[tokio::test]
async fn structure_control_wire_tcp_rejects_unauthorized_and_roundtrips_authorized() {
    // parity: notify:OnAssumeStructureControl
    // parity: notify:OnRelinquishStructureControl
    use eve_db::corp_roles;
    use eve_machonet::SessionChange;
    use eve_server::macho_listener::handle_macho_client;
    use std::sync::Arc;
    use tcp_wire_support::{connect_tcp_harness, decode_wrapped_user_error};
    use tokio::net::TcpListener;

    let ctx = Arc::new(ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()));
    common::ensure_quasar_tap_hook_installed(&ctx);
    common::pin_clock(&ctx);

    let sys_id: u32 = 30_000_142;
    let struct_id: i64 = 991_000_955;
    let orig_ship_1 = ctx.db.with_mut_snapshot(|snap| {
        let mut ship_1 = 0_i64;
        for (pid, is_ceo) in [(PILOT_1, true), (PILOT_2, false)] {
            let ch = snap.characters.get_mut(&pid).expect("seeded character");
            ch.corporation_id = CORP_1;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = Some(struct_id);
            let sid = ch.active_ship_id;
            if is_ceo {
                ship_1 = sid;
            }
            if let Some(item) = snap.items.get_mut(&sid) {
                item.location_id = struct_id;
                item.flag = InventoryFlag::Hangar;
            }
        }
        let corp = snap.corporations.entry(CORP_1).or_default();
        corp.corporation_id = CORP_1;
        corp.ceo_id = PILOT_1;
        corp.members.insert(PILOT_1);
        corp.members.insert(PILOT_2);
        corp.member_roles.insert(PILOT_1, corp_roles::ROLE_DIRECTOR);
        corp.member_roles.insert(PILOT_2, 0);
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: CORP_1,
                solar_system_id: sys_id,
                name: "Wire Reject+Roundtrip Astrahus".into(),
                position: [10_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 120,
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        ship_1
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind macho tcp");
    let addr = listener.local_addr().unwrap();
    let ctx_server = Arc::clone(&ctx);
    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let c = Arc::clone(&ctx_server);
            tokio::spawn(async move {
                let _ = handle_macho_client(stream, c).await;
            });
        }
    });

    let kw = HashMap::new();

    // 1. Unauthorized non-director member without ACL is rejected cleanly over TCP wire.
    let (mut unauth, unauth_reader) =
        connect_tcp_harness(Arc::clone(&ctx), addr, "other", "other-secret", PILOT_2).await;
    let denied_out = unauth
        .call_exchange("structureControl", None, "TakeControl", &[PyRep::Integer(struct_id)], &kw)
        .await;
    assert!(
        denied_out.violations.is_empty(),
        "unauthorized TakeControl contract violations: {:?}",
        denied_out.violations
    );
    let denied_err = denied_out
        .result
        .expect_err("unauthorized non-director TakeControl must fail over TCP wire");
    let (err_name, err_entries) = decode_wrapped_user_error(&denied_err.wire_body);
    assert!(
        err_name == "CorpRoleDenied"
            || err_entries.iter().any(|(k, v)| {
                k.as_str() == Some("info") && v.as_str().is_some_and(|s| s.contains("CorpRoleDenied"))
            }),
        "expected CorpRoleDenied UserError, got {err_name}: {err_entries:?}"
    );
    assert!(
        denied_out.session_change_packets.is_empty(),
        "rejected TakeControl must emit zero SessionChangeNotification packets, got {:?}",
        denied_out.session_change_packets
    );
    assert!(
        !denied_out
            .notifications
            .iter()
            .any(|(ev, _)| ev == "OnAssumeStructureControl"),
        "rejected TakeControl must not emit OnAssumeStructureControl, got {:?}",
        denied_out.notifications
    );
    let pilot_after_reject = unauth
        .call_exchange("structureControl", None, "GetStructurePilot", &[PyRep::Integer(struct_id)], &kw)
        .await;
    assert_eq!(pilot_after_reject.result, Ok(PyRep::None));
    assert!(pilot_after_reject.violations.is_empty());
    drop(unauth);
    unauth_reader.abort();

    // 2. Authorized CEO takes control and releases with 0-arg ReleaseControl over TCP wire.
    let (mut auth, auth_reader) =
        connect_tcp_harness(Arc::clone(&ctx), addr, "demo", "demo-secret", PILOT_1).await;
    let take_out = auth
        .call_exchange("structureControl", None, "TakeControl", &[PyRep::Integer(struct_id)], &kw)
        .await;
    assert!(take_out.violations.is_empty(), "TakeControl violations: {:?}", take_out.violations);
    let take_rep = take_out.result.expect("authorized TakeControl over TCP must succeed");
    assert_eq!(take_rep.dict_get("pilotID"), Some(&PyRep::Integer(PILOT_1)));
    assert_eq!(take_rep.dict_get("structureID"), Some(&PyRep::Integer(struct_id)));
    assert!(
        take_out.session_change_packets.iter().any(|p| {
            SessionChange::from_pyrep(p).is_some_and(|sc| {
                sc.changes.iter().any(|(k, (old_v, new_v))| {
                    k == "shipid"
                        && *old_v == PyRep::Integer(orig_ship_1)
                        && *new_v == PyRep::Integer(struct_id)
                })
            })
        }),
        "TakeControl must emit SessionChangeNotification shipid ({orig_ship_1} -> {struct_id})"
    );
    assert!(
        take_out
            .notifications
            .iter()
            .any(|(ev, args)| ev == "OnAssumeStructureControl" && args.is_empty()),
        "TakeControl must emit 0-arg OnAssumeStructureControl, got {:?}",
        take_out.notifications
    );
    assert!(
        !take_out.notifications.iter().any(|(ev, _)| ev == "OnSessionChanged"),
        "OnSessionChanged must remain suppressed when SessionChangeNotification is emitted"
    );

    let pilot_during = auth
        .call_exchange("structureControl", None, "GetStructurePilot", &[PyRep::Integer(struct_id)], &kw)
        .await;
    assert_eq!(pilot_during.result, Ok(PyRep::Integer(PILOT_1)));
    assert!(pilot_during.violations.is_empty());

    let rel_out = auth
        .call_exchange("structureControl", None, "ReleaseControl", &[], &kw)
        .await;
    assert!(rel_out.violations.is_empty(), "ReleaseControl violations: {:?}", rel_out.violations);
    assert_eq!(rel_out.result, Ok(PyRep::None));
    assert!(
        rel_out.session_change_packets.iter().any(|p| {
            SessionChange::from_pyrep(p).is_some_and(|sc| {
                sc.changes.iter().any(|(k, (old_v, new_v))| {
                    k == "shipid"
                        && *old_v == PyRep::Integer(struct_id)
                        && *new_v == PyRep::Integer(orig_ship_1)
                })
            })
        }),
        "ReleaseControl must emit SessionChangeNotification shipid ({struct_id} -> {orig_ship_1})"
    );
    assert!(
        rel_out
            .notifications
            .iter()
            .any(|(ev, args)| ev == "OnRelinquishStructureControl" && args.is_empty()),
        "ReleaseControl must emit 0-arg OnRelinquishStructureControl, got {:?}",
        rel_out.notifications
    );
    assert!(
        !rel_out.notifications.iter().any(|(ev, _)| ev == "OnSessionChanged"),
        "OnSessionChanged must remain suppressed when SessionChangeNotification is emitted"
    );

    let pilot_after = auth
        .call_exchange("structureControl", None, "GetStructurePilot", &[PyRep::Integer(struct_id)], &kw)
        .await;
    assert_eq!(pilot_after.result, Ok(PyRep::None));
    assert!(pilot_after.violations.is_empty());

    drop(auth);
    auth_reader.abort();
    accept_task.abort();
}

#[tokio::test]
async fn structure_take_control_dogma_macho_bind_and_undock_wire_tcp_roundtrip() {
    use eve_db::corp_roles;
    use eve_machonet::SessionChange;
    use eve_server::macho_listener::handle_macho_client;
    use std::sync::Arc;
    use tcp_wire_support::connect_tcp_harness;
    use tokio::net::TcpListener;

    let ctx = Arc::new(
        ServerContext::new().with_service_layer_bundle(eve_server_social::service_layer_bundle()),
    );
    common::ensure_quasar_tap_hook_installed(&ctx);
    common::pin_clock(&ctx);

    let sys_id: u32 = 30_000_142;
    let struct_id: i64 = 1_000_200_024_090;
    let hi_mod_id: i64 = 991_782_101;
    let svc_mod_id: i64 = 991_782_102;
    let orig_ship_1 = ctx.db.with_mut_snapshot(|snap| {
        let ch = snap.characters.get_mut(&PILOT_1).expect("seeded pilot");
        ch.corporation_id = CORP_1;
        ch.solar_system_id = sys_id;
        ch.station_id = None;
        ch.structure_id = Some(struct_id);
        let sid = ch.active_ship_id;
        if let Some(item) = snap.items.get_mut(&sid) {
            item.location_id = struct_id;
            item.flag = InventoryFlag::Hangar;
        }
        let corp = snap.corporations.entry(CORP_1).or_default();
        corp.corporation_id = CORP_1;
        corp.ceo_id = PILOT_1;
        corp.members.insert(PILOT_1);
        corp.member_roles.insert(PILOT_1, corp_roles::ROLE_DIRECTOR);
        // Upwell structure present ONLY in `snap.structures` (matching `structureDeployment.Anchor`).
        snap.structures.insert(
            struct_id,
            UpwellStructureRecord {
                structure_id: struct_id,
                type_id: 35_832,
                owner_corp_id: CORP_1,
                solar_system_id: sys_id,
                name: "Wire1782Astrahus".into(),
                position: [12_000.0, 0.0, 0.0],
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 500,
                shield_hp: 100_000.0,
                armor_hp: 100_000.0,
                hull_hp: 100_000.0,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        snap.items.insert(
            hi_mod_id,
            InventoryItemRecord {
                item_id: hi_mod_id,
                type_id: 35_926,
                owner_id: CORP_1,
                location_id: struct_id,
                flag: InventoryFlag::HiSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.items.insert(
            svc_mod_id,
            InventoryItemRecord {
                item_id: svc_mod_id,
                type_id: 35_892,
                owner_id: CORP_1,
                location_id: struct_id,
                flag: InventoryFlag::ServiceSlot0,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        snap.module_online_states.insert(hi_mod_id, true);
        snap.module_online_states.insert(svc_mod_id, true);
        sid
    });
    let _ = ctx.systems.get_or_spawn(sys_id);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind tcp listener");
    let addr = listener.local_addr().expect("listener addr");
    let accept_ctx = Arc::clone(&ctx);
    let accept_task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let client_ctx = Arc::clone(&accept_ctx);
            tokio::spawn(async move {
                let _ = handle_macho_client(stream, client_ctx).await;
            });
        }
    });

    let (mut client, reader) = connect_tcp_harness(
        Arc::clone(&ctx),
        addr,
        "demo",
        "demo-secret",
        PILOT_1,
    )
    .await;
    let kw = HashMap::new();

    // 1. Before TakeControl, binding dogmaIM on struct_id primes the pilot's docked ship.
    let pre_bind = client
        .call_exchange(
            "dogmaIM",
            None,
            "MachoBindObject",
            &[
                PyRep::Tuple(vec![PyRep::Integer(struct_id), PyRep::Integer(5)]),
                PyRep::Tuple(vec![
                    PyRep::String("GetAllInfo".into()),
                    PyRep::Tuple(vec![PyRep::Bool(false), PyRep::Bool(true), PyRep::Integer(struct_id)]),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
            &kw,
        )
        .await;
    let PyRep::Tuple(pre_pair) = pre_bind.result.expect("docked MachoBindObject(GetAllInfo)") else {
        panic!("expected tuple");
    };
    let PyRep::Dict(pre_ship_info) = pre_pair[1].dict_get("shipInfo").expect("shipInfo") else {
        panic!("expected shipInfo Dict");
    };
    assert!(pre_ship_info.iter().any(|(k, _)| k.as_i64() == Some(orig_ship_1)));

    // 2. TakeControl shifts `shipid` -> `struct_id`.
    let take_out = client
        .call_exchange(
            "structureControl",
            None,
            "TakeControl",
            &[PyRep::Integer(struct_id)],
            &kw,
        )
        .await;
    assert!(take_out.result.is_ok(), "TakeControl failed: {:?}", take_out.result);
    assert!(take_out.violations.is_empty(), "TakeControl violations: {:?}", take_out.violations);
    assert!(
        take_out.session_change_packets.iter().any(|p| {
            SessionChange::from_pyrep(p).is_some_and(|sc| {
                sc.changes.iter().any(|(k, (old_v, new_v))| {
                    k == "shipid"
                        && *old_v == PyRep::Integer(orig_ship_1)
                        && *new_v == PyRep::Integer(struct_id)
                })
            })
        }),
        "TakeControl must transition shipid -> struct_id"
    );

    // 3. Reproduces V24 `godma.Prime(struct_id)` via `dogmaIM.MachoBindObject`: succeeds without `ShipNotFound`.
    let prime_out = client
        .call_exchange(
            "dogmaIM",
            None,
            "MachoBindObject",
            &[
                PyRep::Tuple(vec![PyRep::Integer(i64::from(sys_id)), PyRep::Integer(5)]),
                PyRep::Tuple(vec![
                    PyRep::String("GetAllInfo".into()),
                    PyRep::Tuple(vec![PyRep::Bool(false), PyRep::Bool(true), PyRep::Bool(true)]),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
            &kw,
        )
        .await;
    assert!(
        prime_out.violations.is_empty(),
        "dogmaIM.MachoBindObject violations: {:?}",
        prime_out.violations
    );
    let PyRep::Tuple(prime_pair) = prime_out.result.expect("dogmaIM.MachoBindObject(GetAllInfo) must succeed") else {
        panic!("expected tuple");
    };
    let PyRep::Dict(ctrl_ship_info) = prime_pair[1].dict_get("shipInfo").expect("shipInfo") else {
        panic!("expected shipInfo Dict");
    };
    let (_, st_entry) = ctrl_ship_info
        .iter()
        .find(|(k, _)| k.as_i64() == Some(struct_id))
        .expect("shipInfo must include struct_id");
    assert!(ctrl_ship_info.iter().any(|(k, _)| k.as_i64() == Some(hi_mod_id)));
    assert!(ctrl_ship_info.iter().any(|(k, _)| k.as_i64() == Some(svc_mod_id)));
    let PyRep::DBRow { columns: st_cols, .. } = st_entry.dict_get("invItem").expect("invItem") else {
        panic!("expected DBRow invItem");
    };
    let st_col = |name: &str| st_cols.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    assert_eq!(st_col("locationID"), Some(PyRep::Integer(i64::from(sys_id))));
    assert_eq!(st_col("flagID"), Some(PyRep::Integer(0)));
    assert!(
        prime_out
            .notifications
            .iter()
            .any(|(ev, args)| ev == "ProcessGodmaPrimeLocation" && args.first() == Some(&PyRep::Integer(struct_id))),
        "expected ProcessGodmaPrimeLocation for controlled struct_id"
    );

    let sc_out = client
        .call_exchange(
            "dogmaIM",
            None,
            "SetSessionCheck",
            &[PyRep::Dict(vec![(
                PyRep::String("shipid".into()),
                PyRep::Integer(struct_id),
            )])],
            &kw,
        )
        .await;
    let sc_rep = sc_out.result.expect("SetSessionCheck");
    assert_eq!(sc_rep.dict_get("fittingValid"), Some(&PyRep::Bool(true)));

    // 4. ReleaseControl restores `orig_ship_1`, and Undock cleanly clears `structureid`.
    let rel_out = client
        .call_exchange(
            "structureControl",
            None,
            "ReleaseControl",
            &[PyRep::Integer(struct_id)],
            &kw,
        )
        .await;
    assert!(rel_out.result.is_ok(), "ReleaseControl failed: {:?}", rel_out.result);
    assert!(
        rel_out.session_change_packets.iter().any(|p| {
            SessionChange::from_pyrep(p).is_some_and(|sc| {
                sc.changes.iter().any(|(k, (old_v, new_v))| {
                    k == "shipid"
                        && *old_v == PyRep::Integer(struct_id)
                        && *new_v == PyRep::Integer(orig_ship_1)
                })
            })
        }),
        "ReleaseControl must restore shipid -> orig_ship_1"
    );

    let undock_out = client
        .call_exchange(
            "structureDocking",
            None,
            "Undock",
            &[PyRep::Integer(struct_id)],
            &kw,
        )
        .await;
    assert!(undock_out.result.is_ok(), "Undock failed: {:?}", undock_out.result);
    assert!(
        undock_out.session_change_packets.iter().any(|p| {
            SessionChange::from_pyrep(p).is_some_and(|sc| {
                sc.changes.iter().any(|(k, (old_v, new_v))| {
                    k == "structureid"
                        && *old_v == PyRep::Integer(struct_id)
                        && *new_v == PyRep::None
                })
            })
        }),
        "Undock must emit SessionChangeNotification clearing structureid"
    );

    let post_undock = client
        .call_exchange(
            "dogmaIM",
            None,
            "MachoBindObject",
            &[
                PyRep::Tuple(vec![PyRep::Integer(i64::from(sys_id)), PyRep::Integer(5)]),
                PyRep::Tuple(vec![
                    PyRep::String("GetAllInfo".into()),
                    PyRep::Tuple(vec![PyRep::Bool(false), PyRep::Bool(true), PyRep::Bool(false)]),
                    PyRep::Dict(Vec::new()),
                ]),
            ],
            &kw,
        )
        .await;
    let PyRep::Tuple(post_pair) = post_undock.result.expect("post-undock MachoBindObject(GetAllInfo)") else {
        panic!("expected tuple");
    };
    let PyRep::Dict(post_ship_info) = post_pair[1].dict_get("shipInfo").expect("shipInfo") else {
        panic!("expected shipInfo Dict");
    };
    assert!(post_ship_info.iter().any(|(k, _)| k.as_i64() == Some(orig_ship_1)));

    drop(client);
    reader.abort();
    accept_task.abort();
}
