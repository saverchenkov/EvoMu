//! Security regression and exploit tests for Round-6 Track 4 (`#399` R6-T4-01, `#400` R6-T4-02, `#401` R6-T4-03).

#![forbid(unsafe_code)]

use crate::quasar_gateway::PublicGatewayRouter;
use eve_db::{service_roles, InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;
use eve_proto::quasar::{
    AuthoritativeContext, GoogleAny, WireField, WireMessage, WireValue, TYPE_GOOGLEAPIS_PREFIX,
};

pub(super) trait TestRouterExt {
    fn dispatch(&self, ctx: &AuthoritativeContext, req: &GoogleAny) -> Result<GoogleAny, (u32, String)>;
}

impl TestRouterExt for PublicGatewayRouter {
    fn dispatch(&self, ctx: &AuthoritativeContext, req: &GoogleAny) -> Result<GoogleAny, (u32, String)> {
        let norm = req.normalized_type_name();
        let handler = self.handlers.read().unwrap().get(norm).cloned().expect("handler");
        let dyn_msg = self
            .descriptors
            .decode_dynamic_or_wire(norm, &req.value)
            .unwrap_or_else(|_| crate::services::quasar_char_skill_services::decode_wire_dynamic(norm, &req.value));
        handler(ctx, req, &dyn_msg)
    }
}

pub(super) fn encode_id_req(type_name: &str, id: u64) -> GoogleAny {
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

pub(super) fn make_auth_ctx(uid: u64, cid: i64, corp_id: i64, now_u: u64) -> AuthoritativeContext {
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

pub(super) fn rpc_session(uid: u64, cid: i64, corp_id: i64, station_id: Option<i64>) -> SessionState {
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

pub(super) fn cert_item(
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

