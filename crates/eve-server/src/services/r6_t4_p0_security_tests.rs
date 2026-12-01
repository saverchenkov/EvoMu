//! Security regression and exploit tests for Round-6 Track 4 (`#399` R6-T4-01, `#400` R6-T4-02, `#401` R6-T4-03).

#![forbid(unsafe_code)]

use eve_db::{service_roles, InventoryFlag, InventoryItemRecord};
use eve_machonet::SessionState;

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

