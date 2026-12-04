//! `invbroker` inventory handles requested through the bound location inventory manager
//! (T-6 `journey:launch_login` station entry).
//!
//! The client binds `invbroker` to its location (`eveMoniker.GetInventoryMgr` →
//! `GetStationInventoryMgr(stationID)` = `Moniker('invbroker', (stationID, const.groupStation))`,
//! `eve/common/script/net/eveMoniker.pyj:149-161`) and then asks that moniker for inventories:
//! - `invCache.GetInventoryFromId(itemid, passive, locationID)` (`eve/client/script/environment/invCache.pyj:590`)
//!   calls `inventoryMgr.GetInventoryFromId(itemid, passive)` and wraps the result in an
//!   `invCacheContainer`, whose `List()` / `ListByFlags()` are sent to the returned remote object.
//! - `invCache.GetInventory(containerid, param1)` (`invCache.pyj:553-588`) calls
//!   `inventoryMgr.GetInventory(containerid, param1)` for the special containers
//!   (`inventorycommon/const.pyj`: `containerHangar = 10004`, ...).
//!
//! Both return a bound object reference (`ServerContext::bound_object_rep`); calls on it reach the
//! existing `invbroker` handlers with `bound_entry.object_id` = the inventory's location ID.
//! - `invCacheContainer._SetItemData` (`invCache.pyj:1046-1053`) calls `moniker.GetSelfInvItem()`
//!   on such an object and reads `.itemID` / `.typeID` from the returned inventory row.

#![forbid(unsafe_code)]

use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, PyRep};
use eve_sde::classification::{
    cat_ids, is_player_corporation, is_solar_system_id, is_solar_system_id_range, is_station_id,
    is_structure_id,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// `inventorycommon/const.pyj: containerGlobal` — global / asset-safety station container.
const CONTAINER_GLOBAL: i64 = 10_002;
/// `inventorycommon/const.pyj: containerHangar` — the character's hangar at the docked station.
const CONTAINER_HANGAR: i64 = 10_004;
/// `inventorycommon/const.pyj: containerCorpMarket` — corporation deliveries at the docked station.
const CONTAINER_CORP_MARKET: i64 = 10_012;
/// `inventorycommon/const.pyj: containerStructure` — character/corp hangar container inside an Upwell structure.
const CONTAINER_STRUCTURE: i64 = 10_014;
/// `inventorycommon/const.pyj: containerCapsuleerDeliveries` — corporation item deliveries at the docked station.
const CONTAINER_CAPSULEER_DELIVERIES: i64 = 10_015;

/// Error code for calls that arrive without the location-bound moniker.
const ERR_NOT_BOUND: &str = "InvalidBoundObject";
/// Transient runtime slot key for bound simulated fitting inventory stubs (`GH #1631`).
const SIMULATED_SHIP_STUBS_SLOT_KEY: &str = "invbroker_simulated_ship_stubs";
/// Synthetic `object_id` range `[85_000_000, 90_000_000)` reserved for read-only simulated
/// fitting inventory stubs (`GH #1631`): strictly outside solar systems (`30_000_000..40_000_000`),
/// NPC stations (`60_000_000..70_000_000`), characters/starter ships (`>= 90_000_000`),
/// dynamic ships (`200_000_000..1_000_000_000_000`), and Upwell structures (`>= 1_000_000_000_000`).
const SIMULATED_STUB_ID_MIN: i64 = 85_000_000;
const SIMULATED_STUB_ID_SPAN: u64 = 5_000_000;
const MAX_SIMULATED_STUBS_PER_SESSION: usize = 128;
const MAX_SIMULATED_STUB_SESSIONS: usize = 4_096;

pub(crate) fn is_locked_space_container_item(it: &eve_db::InventoryItemRecord) -> bool {
    it.flag == InventoryFlag::Locked && is_solar_system_id_range(it.location_id)
}

pub(crate) fn locked_space_container_err(item_id: i64) -> BridgeRpcError {
    let msg = format!(
        "Container {item_id} is locked and must be unlocked or hacked before viewing contents"
    );
    BridgeRpcError::with_client_error(
        "ContainerLocked",
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

fn fake_item_not_found_err(message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "FakeItemNotFound",
        message,
        eve_proto::ClientError::Internal("FakeItemNotFound".to_owned()),
    )
}

/// Returns `true` when `method` is a strictly read-only inspection RPC allowed on a bound
/// simulated fitting inventory stub (`GH #1631`).
pub(crate) fn is_read_only_simulated_stub_method(method: &str) -> bool {
    matches!(
        method,
        "GetSelfInvItem"
            | "List"
            | "ListByFlags"
            | "GetAvailableTurretSlots"
            | "GetItemDescriptor"
    )
}

/// Typed rejection returned when a mutating or un-allowlisted RPC targets a read-only
/// simulated fitting inventory stub (`GH #1631`).
pub(crate) fn simulated_stub_read_only_err(stub_id: i64, method: &str) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "ReadOnlyInventory",
        format!("Simulated inventory {stub_id} is read-only ({method} is not permitted)"),
        eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
    )
}

fn err(code: &str, message: String) -> Option<Result<PyRep, BridgeRpcError>> {
    Some(Err(BridgeRpcError { code: code.into(), message, client_error: None }))
}

/// Parsed target argument accepted by `invbroker.GetInventoryFromId`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InventoryTargetArg {
    ItemId(i64),
    CompoundSimulated(ParsedCompoundInventoryKey),
}

/// Parsed V24 ghost-fitting compound inventory key `<flagID>_<typeID>_<counter>_<originalItemID>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedCompoundInventoryKey {
    flag_id: i64,
    type_id_raw: Option<u32>,
    orig_item_id: Option<i64>,
    canonical_key: String,
}

fn is_canonical_ascii_digits(s: &str) -> bool {
    s == "0" || (!s.is_empty() && !s.starts_with('0') && s.bytes().all(|b| b.is_ascii_digit()))
}

/// Parses an EVE V24 ghost-fitting compound inventory key `<flagID>_<typeID>_<counter>_<originalItemID>`
/// (`ghostFittingUtil.pyj::GetItemKey`).
///
/// Malformed or non-compound strings return `None` (`InvalidArguments`); syntactically valid
/// keys that violate simulated ship/structure domain rules return `Some(...)` so
/// `GetInventoryFromId` rejects them fail-closed with `FakeItemNotFound`.
fn parse_compound_inventory_key(raw: &str) -> Option<ParsedCompoundInventoryKey> {
    let mut parts = raw.split('_');
    let flag_part = parts.next()?;
    let type_part = parts.next()?;
    let counter_part = parts.next()?;
    let orig_part = parts.next()?;
    if parts.next().is_some()
        || !is_canonical_ascii_digits(flag_part)
        || !is_canonical_ascii_digits(type_part)
        || !is_canonical_ascii_digits(counter_part)
    {
        return None;
    }
    let flag_id = flag_part.parse::<i64>().ok()?;
    let type_id_raw = type_part.parse::<u32>().ok();
    let _counter = counter_part.parse::<u64>().ok()?;
    let orig_item_id = if orig_part == "None" {
        None
    } else if is_canonical_ascii_digits(orig_part) {
        Some(orig_part.parse::<i64>().ok()?)
    } else {
        return None;
    };
    Some(ParsedCompoundInventoryKey {
        flag_id,
        type_id_raw,
        orig_item_id,
        canonical_key: raw.to_owned(),
    })
}

fn extract_inventory_target_scalar(rep: &PyRep) -> Option<InventoryTargetArg> {
    match rep {
        PyRep::Integer(id) => Some(InventoryTargetArg::ItemId(*id)),
        _ => rep
            .as_str()
            .and_then(parse_compound_inventory_key)
            .map(InventoryTargetArg::CompoundSimulated),
    }
}

fn extract_inventory_target_arg(rep: &PyRep) -> Option<InventoryTargetArg> {
    match rep {
        PyRep::KeyVal(_)
        | PyRep::Dict(_)
        | PyRep::DBRow { .. }
        | PyRep::Object { .. }
        | PyRep::ObjectEx { .. } => rep
            .dict_get("itemID")
            .and_then(extract_inventory_target_scalar),
        _ => extract_inventory_target_scalar(rep),
    }
}

/// Extracts an inventory target `itemID` from a bare integer or an EVE item descriptor
/// (`KeyVal`, `Dict`, `DBRow`, `Object`, or `ObjectEx` carrying an integer `"itemID"` field).
pub(crate) fn extract_inventory_item_id(rep: &PyRep) -> Option<i64> {
    match extract_inventory_target_arg(rep) {
        Some(InventoryTargetArg::ItemId(id)) => Some(id),
        _ => None,
    }
}

pub fn handle(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service == "trademgr" && method == "InitiateTrade" {
        return Some(
            initiate_trade_session(ctx, session, args)
                .map(|bid| ctx.bound_object_wire_rep(bid)),
        );
    }
    // rpc-lint: allow devtools svc_dgmattr.pyj AttributeInspector remote call
    if service == "i2" {
        if !session.has_gm_role() {
            return Some(Err(BridgeRpcError::insufficient_role_with_code(
                "GMRoleRequired",
                eve_machonet::service_roles::ROLE_GM_MASK,
                session.role,
                format!("i2.{method}"),
                "i2 requires GM role",
            )));
        }
        let _ = match ServerContext::require_character(session) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let target_id = args
            .first()
            .and_then(|a| a.as_i64())
            // rpc-lint: allow devtools svc_dgmattr.pyj AttributeInspector remote call
            .or_else(|| bound_entry.filter(|b| b.service == "i2").map(|b| b.object_id));
        return match method {
            "IsPrimed" => Some(handle_i2_is_primed(ctx, session, target_id)),
            "GetItem" => Some(handle_i2_get_item(ctx, session, target_id)),
            _ => None,
        };
    }
    if service != "invbroker"
        || !matches!(
            method,
            "GetInventoryFromId"
                | "GetInventory"
                | "GetSelfInvItem"
                | "GetAvailableTurretSlots"
        )
    {
        return None;
    }
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    // These methods live on bound inventory objects, never on the unbound service.
    let Some(location_id) = bound_entry.filter(|b| b.service == "invbroker").map(|b| b.object_id) else {
        return err(
            ERR_NOT_BOUND,
            format!("{service}.{method} must be called on the location-bound inventory manager"),
        );
    };
    match method {
        "GetSelfInvItem" => Some(self_inv_item(ctx, session, bound_entry, char_id, location_id)),
        "GetAvailableTurretSlots" => {
            // `monolith_task_tracker/client/eventHandler.pyj:38-46` (`OnHighSlotFittingChanged`):
            // calls `sm.GetService('invCache').GetInventoryFromId(shipID).GetAvailableTurretSlots()`
            // and compares `numberOfFreeSlots >= 2`.
            if bound_entry.is_some_and(|b| b.is_simulated_stub)
                || crate::services::fitting_containers_ships::resolve_missing_dynamic_ship_stub_type_id(
                    ctx,
                    char_id,
                    location_id,
                )
                .is_some()
            {
                return Some(Ok(PyRep::Integer(0)));
            }
            let ship_id = ctx
                .db
                .get_item(location_id)
                .filter(|i| i.owner_id == char_id)
                .map(|i| i.item_id)
                .or(session.ship_id);
            let Some(ship_id) = ship_id else {
                return Some(Ok(PyRep::Integer(0)));
            };
            match ctx.get_or_rebuild_ship_fitting(char_id, ship_id) {
                Ok(fit) => {
                    let max_turrets = fit
                        .ship
                        .get_attribute(eve_sde::attr_ids::TURRET_SLOTS_LEFT, &ctx.sde)
                        .max(0.0) as i64;
                    let fitted_turrets = fit
                        .modules
                        .values()
                        .filter(|m| {
                            ctx.sde
                                .types
                                .get(&m.type_id)
                                .is_some_and(|t| t.effect_ids.contains(&42))
                        })
                        .count() as i64;
                    Some(Ok(PyRep::Integer((max_turrets - fitted_turrets).max(0))))
                }
                Err(e) => Some(Err(e)),
            }
        }
        "GetInventoryFromId" => {
            // `passive` (args[1]) only controls client-side lazy priming; the server hands out the
            // same inventory either way. V24.01 callers may pass a bare integer itemID, an item
            // descriptor carrying `"itemID"`, or a simulated fitting string key (`<flag>_<type>_<n>_<orig>`).
            let Some(target) = args.first().and_then(extract_inventory_target_arg) else {
                return err("InvalidArguments", "invbroker.GetInventoryFromId expects (itemID, passive)".into());
            };
            let item_id = match target {
                InventoryTargetArg::ItemId(id) => id,
                InventoryTargetArg::CompoundSimulated(ref key) => {
                    return Some(handle_simulated_compound_inventory_from_id(
                        ctx,
                        session,
                        char_id,
                        location_id,
                        key,
                    ));
                }
            };
            let docked = session.station_id.or(session.structure_id);
            let in_bound_system = session.station_id.is_none()
                && session.solar_system_id.map(i64::from) == Some(location_id);
            let at_location = docked == Some(location_id) || in_bound_system;
            let hangar_loc_id = docked.filter(|_| at_location).unwrap_or(location_id);
            let is_storage_auth = docked.is_none()
                && is_authorized_shipping_storage_in_space(ctx, session, char_id, item_id);
            let is_missing_dynamic_ship_stub =
                crate::services::fitting_containers_ships::resolve_missing_dynamic_ship_stub_type_id(
                    ctx, char_id, item_id,
                )
                .is_some();
            let is_structure = ctx
                .db
                .with_snapshot(|snap| snap.structures.contains_key(&item_id));
            let is_station = ctx.sde.stations.contains_key(&item_id);
            let solar_system_id_opt = u32::try_from(item_id)
                .ok()
                .filter(|sid| ctx.sde.solar_systems.contains_key(sid));
            let snap_item_exists = ctx
                .db
                .with_snapshot(|snap| snap.items.contains_key(&item_id));
            let is_live_simulated_stub = item_id != char_id
                && !is_storage_auth
                && !is_missing_dynamic_ship_stub
                && !is_structure
                && !is_station
                && solar_system_id_opt.is_none()
                && !snap_item_exists
                && is_live_simulated_ship_stub_for_session(ctx, session, char_id, item_id);
            let item_exists = item_id == char_id
                || is_storage_auth
                || is_missing_dynamic_ship_stub
                || is_live_simulated_stub
                || is_structure
                || is_station
                || solar_system_id_opt.is_some()
                || snap_item_exists;
            if !item_exists {
                return Some(Err(BridgeRpcError::user_error("FakeItemNotFound")));
            }
            if ctx.db.with_snapshot(|snap| {
                snap.items
                    .get(&item_id)
                    .is_some_and(is_locked_space_container_item)
            }) {
                return Some(Err(locked_space_container_err(item_id)));
            }
            let crab_allowed = match crate::services::pve_crab_beacons::check_crab_loot_access(
                ctx,
                item_id,
                char_id,
                session.has_gm_role(),
            ) {
                Ok(Some(true)) => true,
                Ok(_) => false,
                Err(e) => return Some(Err(e)),
            };
            let foreign_ship_pos_pair = if docked.is_none() {
                resolve_foreign_ship_bay_pos_pair(ctx, session, char_id, item_id)
            } else {
                None
            };
            let station_accessible =
                is_station && session.station_id == Some(item_id) && at_location;
            let solar_system_accessible = session.station_id.is_none()
                && solar_system_id_opt.is_some_and(|sid| session.solar_system_id == Some(sid))
                && at_location;
            let now_unix = ctx.now_unix();
            let accessible = item_id == char_id
                || is_storage_auth
                || is_missing_dynamic_ship_stub
                || (is_live_simulated_stub && at_location)
                || station_accessible
                || solar_system_accessible
                || ctx.db.with_snapshot(|snap| {
                    if let Some(st) = snap.structures.get(&item_id) {
                        let is_corp_owned = session
                            .corporation_id
                            .is_some_and(|cid| cid > 0 && st.owner_corp_id == cid);
                        let docked_here = session.structure_id == Some(item_id) && at_location;
                        let corp_in_sys = (is_corp_owned || session.has_gm_role())
                            && Some(st.solar_system_id) == session.solar_system_id
                            && at_location;
                        return docked_here || corp_in_sys;
                    }
                    snap.items.get(&item_id).is_some_and(|it| {
                        if is_locked_space_container_item(it) {
                            return false;
                        }
                        let t_opt = ctx.sde.types.get(&it.type_id);
                        let has_inventory = crab_allowed
                            || it.type_id
                                == crate::services::fitting_containers_ships::TYPE_CORP_OFFICE
                            || t_opt.is_some_and(|t| {
                                t.capacity > 0.0
                                    || t.category_id == cat_ids::SHIP
                                    || t.category_id == cat_ids::STARBASE
                            });
                        if !has_inventory {
                            return false;
                        }
                        if is_foreign_ship_bay_or_nested_container_reachable_in_snap(
                            ctx,
                            snap,
                            session,
                            char_id,
                            it,
                            docked,
                            at_location,
                            hangar_loc_id,
                            foreign_ship_pos_pair,
                            false,
                        ) {
                            return true;
                        }
                        let corp_item_authorized = snap
                            .characters
                            .get(&char_id)
                            .map(|c| c.corporation_id)
                            .is_some_and(|cid| {
                            cid > 0
                                && it.owner_id == cid
                                && crate::router::binding_auth::has_corp_role_for_inventory_item_in_snap(
                                    ctx, snap, cid, char_id, it, docked, now_unix,
                                )
                        });
                        let is_open_space_container =
                            is_open_space_jetcan_in_range_in_snap(ctx, snap, session, it, docked);
                        if crab_allowed
                            || it.owner_id == char_id
                            || corp_item_authorized
                            || is_open_space_container
                            || session.has_gm_role()
                        {
                            let in_reach = it.item_id == session.ship_id.unwrap_or(0)
                                || Some(it.location_id) == session.ship_id
                                || (at_location
                                    && crate::router::binding_auth::is_item_chain_in_reach(
                                        ctx,
                                        snap,
                                        session,
                                        char_id,
                                        it,
                                        docked,
                                        hangar_loc_id,
                                        now_unix,
                                    ));
                            in_reach
                        } else {
                            false
                        }
                    })
                });
            if !accessible {
                return Some(Err(BridgeRpcError::inventory_not_accessible(
                    Some(item_id),
                    Some(char_id),
                    Some(location_id),
                    format!("item {item_id} is not an inventory reachable by character {char_id} at {location_id}"),
                )));
            }
            let bind_res = if is_live_simulated_stub {
                ctx.bind_verified_simulated_stub(session, item_id)
            } else {
                ctx.bind_verified_sub_object(session, "invbroker", item_id)
            };
            Some(bind_res.map(|bid| ctx.bound_object_wire_rep(bid)))
        }
        _ => {
            let container_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            if !matches!(
                container_id,
                CONTAINER_HANGAR
                    | CONTAINER_CORP_MARKET
                    | CONTAINER_GLOBAL
                    | CONTAINER_STRUCTURE
                    | CONTAINER_CAPSULEER_DELIVERIES
            ) {
                return err(
                    "UnimplementedRPC",
                    format!("invbroker.GetInventory({container_id}) is not yet implemented"),
                );
            }
            let docked = session.station_id.or(session.structure_id);
            let valid_structure_location = session.station_id.is_none()
                && session.structure_id.is_some()
                && (docked == Some(location_id)
                    || session.solar_system_id.map(i64::from) == Some(location_id));
            let target_loc_id = if container_id == CONTAINER_STRUCTURE {
                if valid_structure_location {
                    session.structure_id.unwrap()
                } else {
                    return err(
                        "CharacterNotAtStation",
                        format!("character {char_id} is not docked at structure {location_id}"),
                    );
                }
            } else if docked == Some(location_id) || valid_structure_location {
                docked.unwrap()
            } else {
                return err(
                    "CharacterNotAtStation",
                    format!("character {char_id} is not docked at {location_id}"),
                );
            };
            if matches!(container_id, CONTAINER_CORP_MARKET | CONTAINER_CAPSULEER_DELIVERIES) {
                let caller_corp_id = session
                    .corporation_id
                    .or_else(|| {
                        ctx.db
                            .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.corporation_id))
                    })
                    .unwrap_or(0);
                let requested_owner = args.get(1).and_then(|a| a.as_i64()).filter(|&id| id > 0);
                if container_id == CONTAINER_CAPSULEER_DELIVERIES && caller_corp_id <= 0 {
                    return Some(Err(BridgeRpcError::inventory_not_accessible(
                        Some(container_id),
                        Some(char_id),
                        Some(target_loc_id),
                        format!("character {char_id} has no corporation for capsuleer deliveries"),
                    )));
                }
                if let Some(req_corp_id) = requested_owner {
                    if req_corp_id != caller_corp_id && !session.has_gm_role() {
                        return Some(Err(BridgeRpcError::inventory_not_accessible(
                            Some(container_id),
                            Some(char_id),
                            Some(target_loc_id),
                            format!("character {char_id} cannot access deliveries for corporation {req_corp_id}"),
                        )));
                    }
                }
            }
            Some(
                ctx.bind_verified_sub_object(session, "invbroker", target_loc_id)
                    .map(|bid| ctx.bound_object_wire_rep(bid)),
            )
        }
    }
}

/// Authoritative shipping-storage range & ownership check shared by `inventory_bound` and
/// `router::binding_auth` (`AUTHZ-52`, `AUTHZ-54`).
pub(crate) fn is_authorized_shipping_storage_in_space(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> bool {
    let Some(sys_id) = session.solar_system_id else {
        return false;
    };
    let (authorized, has_cap, owner_ok) = ctx.db.with_snapshot(|snap| {
        let authorized = snap
            .combat_crimewatch_state
            .authorized_shipping_storage
            .contains(&(object_id, char_id));
        if !authorized {
            return (false, false, false);
        }
        let it = snap.items.get(&object_id);
        let has_cap = it
            .and_then(|item| ctx.sde.types.get(&item.type_id))
            .is_some_and(|t| t.capacity > 0.0);
        let owner = it.map(|i| i.owner_id).unwrap_or(0);
        let auth = session.has_gm_role()
            || owner == char_id
            || owner == 0
            || crate::router::binding_auth::are_characters_in_same_fleet_in_snap(
                snap,
                char_id,
                owner,
            );
        (true, has_cap, auth)
    });
    if !(authorized && has_cap && owner_ok) {
        return false;
    }
    let ship_id = session.ship_id.unwrap_or(0);
    ctx.systems
        .get_handle(sys_id)
        .and_then(|sys_handle| {
            let ship_pos = sys_handle.get_ball_position_sync(ship_id)?;
            let unit_pos = sys_handle.get_ball_position_sync(object_id)?;
            Some(
                ship_pos.distance(unit_pos)
                    <= crate::services::fitting_containers_ships::MAX_SHIPPING_STORAGE_RANGE_M,
            )
        })
        .unwrap_or(false)
}

/// Checks whether an ownerless in-space cargo container (`type_id == 23`, `owner_id == 0`) is in
/// the caller's solar system and within `MAX_IN_SPACE_CONTAINER_RANGE_M` (`2,500m`, `AUTHZ-53`).
pub(crate) fn is_open_space_jetcan_in_range_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    it: &eve_db::InventoryItemRecord,
    docked: Option<i64>,
) -> bool {
    if docked.is_some()
        || it.type_id != crate::services::fitting_containers_ships::TYPE_CARGO_CONTAINER_JETCAN
        || it.owner_id != 0
    {
        return false;
    }
    let Some(sys_id) = session.solar_system_id else {
        return false;
    };
    if it.location_id != i64::from(sys_id) {
        return false;
    }
    let Some(caller_ship) = session.ship_id.filter(|&id| id > 0) else {
        return false;
    };
    crate::services::fitting_containers_ships::edge_distance_in_space_snap(
        ctx,
        snap,
        sys_id,
        caller_ship,
        it.item_id,
        it.type_id,
    )
    .is_some_and(|dist| {
        dist <= crate::services::fitting_containers_ships::MAX_IN_SPACE_CONTAINER_RANGE_M
    })
}

fn resolve_foreign_ship_bay_ball_target_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    item_id: i64,
) -> Option<i64> {
    let it = snap.items.get(&item_id)?;
    let t = ctx.sde.types.get(&it.type_id)?;
    if t.category_id == cat_ids::SHIP && it.owner_id != char_id {
        return Some(it.item_id);
    }
    if crate::services::fitting_containers_ships::is_container_group(t.group_id, it.type_id) {
        let (host, _) = find_ship_bay_ancestor_in_snap(ctx, snap, it.location_id, it.flag as u16)?;
        if host.owner_id != char_id {
            return Some(host.item_id);
        }
    }
    None
}

/// Resolves `(caller_ship_pos, foreign_host_ship_pos)` in the active solar system (`AUTHZ-50`).
pub(crate) fn resolve_foreign_ship_bay_pos_pair(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    object_id: i64,
) -> Option<(glam::DVec3, glam::DVec3)> {
    let sys_id = session.solar_system_id?;
    let caller_ship = session.ship_id.unwrap_or(0);
    let ball_target = ctx
        .db
        .with_snapshot(|snap| {
            resolve_foreign_ship_bay_ball_target_in_snap(ctx, snap, char_id, object_id)
        })
        .unwrap_or(object_id);
    ctx.systems
        .get_handle(sys_id)
        .and_then(|sys_handle| {
            sys_handle
                .get_ball_position_sync(caller_ship)
                .zip(sys_handle.get_ball_position_sync(ball_target))
        })
}

/// Single authoritative foreign ship bay (SMA / Fleet Hangar) and nested container reachability
/// check shared by `inventory_bound` and `router::binding_auth` (`AUTHZ-46`, `AUTHZ-50`, `AUTHZ-52`, `AUTHZ-54`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn is_foreign_ship_bay_or_nested_container_reachable_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    it: &eve_db::InventoryItemRecord,
    docked: Option<i64>,
    at_location: bool,
    hangar_loc_id: i64,
    foreign_ship_pos_pair: Option<(glam::DVec3, glam::DVec3)>,
    allow_departed_location: bool,
) -> bool {
    use crate::services::fitting_containers_ships::{
        ATTR_FLEET_HANGAR_CAPACITY, ATTR_SHIP_MAINTENANCE_BAY_CAPACITY,
        MAX_IN_SPACE_CONTAINER_RANGE_M,
    };
    let Some(t) = ctx.sde.types.get(&it.type_id) else {
        return false;
    };
    let (host_ship, host_type, check_sma, check_fh) =
        if t.category_id == cat_ids::SHIP && it.owner_id != char_id {
            let has_sma = t
                .default_attributes
                .get(&ATTR_SHIP_MAINTENANCE_BAY_CAPACITY)
                .copied()
                .unwrap_or(0.0)
                > 0.0;
            let has_fh = t
                .default_attributes
                .get(&ATTR_FLEET_HANGAR_CAPACITY)
                .copied()
                .unwrap_or(0.0)
                > 0.0;
            if !has_sma && !has_fh {
                return false;
            }
            (it, t, has_sma, has_fh)
        } else if crate::services::fitting_containers_ships::is_container_group(t.group_id, it.type_id)
        {
            let Some((host, entry_flag)) =
                find_ship_bay_ancestor_in_snap(ctx, snap, it.location_id, it.flag as u16)
            else {
                return false;
            };
            if host.owner_id == char_id {
                return false;
            }
            let Some(ht) = ctx.sde.types.get(&host.type_id) else {
                return false;
            };
            let is_sma = entry_flag == InventoryFlag::ShipHangar as u16
                || entry_flag == InventoryFlag::SpecializedShipHold as u16;
            let is_fh = entry_flag == InventoryFlag::FleetHangar as u16;
            let has_sma = is_sma
                && ht
                    .default_attributes
                    .get(&ATTR_SHIP_MAINTENANCE_BAY_CAPACITY)
                    .copied()
                    .unwrap_or(0.0)
                    > 0.0;
            let has_fh = is_fh
                && ht
                    .default_attributes
                    .get(&ATTR_FLEET_HANGAR_CAPACITY)
                    .copied()
                    .unwrap_or(0.0)
                    > 0.0;
            if !has_sma && !has_fh {
                return false;
            }
            (host, ht, has_sma, has_fh)
        } else {
            return false;
        };

    let acl_ok = session.has_gm_role()
        || (check_sma
            && crate::services::fitting_containers_ships::can_character_access_ship_bay_with_password_snap(
                snap, char_id, host_ship.item_id, host_ship.owner_id, true, None,
            ))
        || (check_fh
            && crate::services::fitting_containers_ships::can_character_access_ship_bay_with_password_snap(
                snap, char_id, host_ship.item_id, host_ship.owner_id, false, None,
            ))
        || (it.item_id == host_ship.item_id && {
            let cfg = crate::services::fitting_containers_ships::ship_access_config_snap(
                snap,
                host_ship.item_id,
            );
            cfg.password.as_deref().is_some_and(|p| !p.is_empty()) && {
                let in_same_fleet = crate::router::binding_auth::are_characters_in_same_fleet_in_snap(
                    snap,
                    char_id,
                    host_ship.owner_id,
                );
                let c1 = snap.characters.get(&char_id).map(|c| c.corporation_id);
                let c2 = snap
                    .characters
                    .get(&host_ship.owner_id)
                    .map(|c| c.corporation_id)
                    .or_else(|| {
                        snap.corporations
                            .contains_key(&host_ship.owner_id)
                            .then_some(host_ship.owner_id)
                    });
                let same_corp = c1
                    .is_some_and(|cid| cid > 0 && (cid == host_ship.owner_id || c2 == Some(cid)));
                (check_sma
                    && ((in_same_fleet && cfg.allow_fleet_smb)
                        || (same_corp && cfg.allow_corp_smb)))
                    || (check_fh
                        && ((in_same_fleet && cfg.allow_fleet_hangar)
                            || (same_corp && cfg.allow_corp_hangar)))
            }
        });
    if !acl_ok {
        return false;
    }
    if allow_departed_location {
        return true;
    }
    if docked.is_some() {
        at_location && host_ship.location_id == hangar_loc_id
    } else if let Some(sys_id) = session.solar_system_id {
        if !at_location || host_ship.location_id != i64::from(sys_id) {
            return false;
        }
        let caller_ship = session.ship_id.unwrap_or(0);
        let ship_r = host_type.radius.max(0.0);
        let caller_r = snap
            .items
            .get(&caller_ship)
            .and_then(|s| ctx.sde.types.get(&s.type_id))
            .map(|ct| ct.radius.max(0.0))
            .unwrap_or(0.0);
        let pos_pair = foreign_ship_pos_pair.or_else(|| {
            snap.item_positions
                .get(&caller_ship)
                .zip(snap.item_positions.get(&host_ship.item_id))
                .map(|(&a, &b)| (glam::DVec3::from(a), glam::DVec3::from(b)))
        });
        pos_pair
            .map(|(a, b)| {
                (a.distance(b) - ship_r - caller_r).max(0.0) <= MAX_IN_SPACE_CONTAINER_RANGE_M
            })
            .unwrap_or(false)
    } else {
        false
    }
}

fn build_ship_stub_self_inv_row(
    ctx: &ServerContext,
    session: &SessionState,
    header: &DBRowDescriptor,
    char_id: i64,
    object_id: i64,
    stub_type_id: u32,
) -> Result<PyRep, BridgeRpcError> {
    let Some(t) = ctx.sde.types.get(&stub_type_id) else {
        return Err(fake_item_not_found_err(format!(
            "Stub ship typeID {stub_type_id} for inventory {object_id} not found in SDE"
        )));
    };
    let (group_id, category_id, type_name) =
        (i64::from(t.group_id), i64::from(t.category_id), t.name.clone());
    let loc_id_opt = session
        .station_id
        .or(session.structure_id)
        .or_else(|| session.solar_system_id.map(i64::from))
        .filter(|&id| id > 0)
        .or_else(|| {
            ctx.db.with_snapshot(|snap| {
                snap.characters.get(&char_id).and_then(|c| {
                    c.station_id
                        .or(c.structure_id)
                        .or_else(|| (c.solar_system_id > 0).then_some(i64::from(c.solar_system_id)))
                        .filter(|&id| id > 0)
                })
            })
        });
    let Some(loc_id) = loc_id_opt else {
        return Err(BridgeRpcError {
            code: "LocationNotFound".into(),
            message: format!(
                "Cannot resolve inventory location for character {char_id} item {object_id}"
            ),
            client_error: None,
        });
    };
    Ok(header.build_dbrow(vec![
        PyRep::Integer(object_id),
        PyRep::Integer(i64::from(stub_type_id)),
        PyRep::Integer(char_id),
        PyRep::Integer(loc_id),
        PyRep::Integer(0),
        PyRep::Integer(-1),
        PyRep::Integer(group_id),
        PyRep::Integer(category_id),
        PyRep::String(type_name),
    ]))
}

/// The inventory row of the bound inventory's own item, in the `invbroker.List` row layout
/// (`DBRowDescriptor::inv_item_header`).
fn self_inv_item(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    char_id: i64,
    object_id: i64,
) -> Result<PyRep, BridgeRpcError> {
    let header = DBRowDescriptor::inv_item_header();
    if bound_entry.is_some_and(|b| b.is_simulated_stub) {
        if let Some(stub_type_id) =
            lookup_simulated_ship_stub_type_id_for_session(ctx, session, char_id, object_id)
        {
            return build_ship_stub_self_inv_row(ctx, session, &header, char_id, object_id, stub_type_id);
        }
    } else {
        let allow_departed_location = bound_entry.is_some_and(|b| {
            b.object_id == object_id
                && ctx.authorize_departed_object_late_call(session, "invbroker", b.bound_id, object_id)
        });
        if let Some(item) = ctx.db.get_item(object_id).filter(|i| {
            i.owner_id == char_id
                || session
                    .corporation_id
                    .is_some_and(|cid| cid > 0 && i.owner_id == cid)
        }) {
            return Ok(header.build_dbrow(item_to_packed_cells(ctx, &item)));
        }
        let docked = session.station_id.or(session.structure_id);
        let foreign_ship_pos_pair = if docked.is_none() {
            resolve_foreign_ship_bay_pos_pair(ctx, session, char_id, object_id)
        } else {
            None
        };
        if let Some(row) = ctx.db.with_snapshot(|snap| {
            let it = snap.items.get(&object_id)?;
            let hangar_loc_id = docked.unwrap_or(0);
            is_foreign_ship_bay_or_nested_container_reachable_in_snap(
                ctx,
                snap,
                session,
                char_id,
                it,
                docked,
                true,
                hangar_loc_id,
                foreign_ship_pos_pair,
                allow_departed_location,
            )
            .then(|| header.build_dbrow(item_to_packed_cells(ctx, it)))
        }) {
            return Ok(row);
        }
        if object_id == char_id {
            if let Some(row) = ctx.db.with_snapshot(|snap| {
                snap.characters.get(&object_id).map(|ch| {
                    let loc = ch
                        .station_id
                        .or(ch.structure_id)
                        .unwrap_or(i64::from(ch.solar_system_id));
                    header.build_dbrow(vec![
                        PyRep::Integer(ch.character_id),
                        PyRep::Integer(1373),
                        PyRep::Integer(ch.corporation_id),
                        PyRep::Integer(loc),
                        PyRep::Integer(0),
                        PyRep::Integer(-1),
                        PyRep::Integer(1),
                        PyRep::Integer(1),
                        PyRep::String(ch.name.clone()),
                    ])
                })
            }) {
                return Ok(row);
            }
        }
        if let Some(row) = ctx.db.with_snapshot(|snap| {
            snap.structures.get(&object_id).and_then(|st| {
                let same_corp = session
                    .corporation_id
                    .is_some_and(|cid| cid > 0 && st.owner_corp_id == cid);
                if !same_corp && session.structure_id != Some(object_id) && !allow_departed_location {
                    return None;
                }
                let (gid, cid) = ctx
                    .sde
                    .types
                    .get(&st.type_id)
                    .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
                    .unwrap_or((1657, 65));
                Some(header.build_dbrow(vec![
                    PyRep::Integer(st.structure_id),
                    PyRep::Integer(i64::from(st.type_id)),
                    PyRep::Integer(st.owner_corp_id),
                    PyRep::Integer(i64::from(st.solar_system_id)),
                    PyRep::Integer(0),
                    PyRep::Integer(-1),
                    PyRep::Integer(gid),
                    PyRep::Integer(cid),
                    PyRep::String(st.name.clone()),
                ]))
            })
        }) {
            return Ok(row);
        }
        if session.station_id == Some(object_id) || allow_departed_location {
            if let Some(st) = ctx.sde.stations.get(&object_id) {
                let (group_id, category_id) = ctx
                    .sde
                    .types
                    .get(&st.station_type_id)
                    .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
                    .unwrap_or((0, 0));
                // DERIVED: NPC stations are not rows in the world DB; the station item is the SDE
                // station (owner corporation, located in its solar system, flag 0, singleton = -1).
                return Ok(header.build_dbrow(vec![
                    PyRep::Integer(st.station_id),
                    PyRep::Integer(i64::from(st.station_type_id)),
                    PyRep::Integer(st.owner_corporation_id),
                    PyRep::Integer(i64::from(st.solar_system_id)),
                    PyRep::Integer(0),
                    PyRep::Integer(-1),
                    PyRep::Integer(group_id),
                    PyRep::Integer(category_id),
                    PyRep::String(st.name.clone()),
                ]));
            }
        }
        if let Some(sid) = u32::try_from(object_id).ok().filter(|sid| {
            (session.station_id.is_none() && session.solar_system_id == Some(*sid))
                || allow_departed_location
        }) {
            if let Some(sys) = ctx.sde.solar_systems.get(&sid) {
                let (group_id, category_id) = ctx
                    .sde
                    .types
                    .get(&5)
                    .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
                    .unwrap_or((5, 2));
                // DERIVED: Solar systems are static SDE celestials (`typeID = 5`, `groupID = 5`,
                // `categoryID = 2`) located in their constellation with `ownerID = 1` (`ownerSystem`).
                return Ok(header.build_dbrow(vec![
                    PyRep::Integer(i64::from(sys.solar_system_id)),
                    PyRep::Integer(5),
                    PyRep::Integer(1),
                    PyRep::Integer(i64::from(sys.constellation_id)),
                    PyRep::Integer(0),
                    PyRep::Integer(-1),
                    PyRep::Integer(group_id),
                    PyRep::Integer(category_id),
                    PyRep::String(sys.name.clone()),
                ]));
            }
        }
        if let Some(stub_type_id) =
            crate::services::fitting_containers_ships::resolve_missing_dynamic_ship_stub_type_id(
                ctx, char_id, object_id,
            )
        {
            return build_ship_stub_self_inv_row(ctx, session, &header, char_id, object_id, stub_type_id);
        }
    }
    Err(BridgeRpcError {
        code: "UnimplementedRPC".into(),
        message: format!("invbroker.GetSelfInvItem for inventory {object_id} is not yet implemented"),
        client_error: None,
    })
}

/// Checks extra live-entity collections on `WorldStateSnapshot` not yet included in
/// `WorldStateSnapshot::is_entity_id_referenced` (`AUTHZ-31`).
fn snapshot_contains_extra_live_world_entity_id(snap: &eve_db::WorldStateSnapshot, id: i64) -> bool {
    if id <= 0 {
        return false;
    }
    snap.moon_extractions.contains_key(&id)
        || snap
            .moon_extractions
            .values()
            .any(|m| m.event_id == id || m.spawned_asteroid_ids.contains(&id))
        || snap.auto_moon_miners.contains_key(&id)
        || snap.observer_mining_ledger.contains_key(&id)
        || snap.crab_beacons.beacons.contains_key(&id)
        || snap
            .crab_beacons
            .beacons
            .values()
            .any(|b| b.open_container_id == Some(id))
        || snap.starbase_settings.contains_key(&id)
        || snap.corp_vote_cases.contains_key(&id)
        || snap
            .corp_vote_ballots
            .keys()
            .any(|&(case_id, _)| case_id == id)
        || snap
            .planetary_colonies
            .keys()
            .any(|&(_, planet_id)| planet_id == id)
        || snap
            .planetary_colony_layouts
            .keys()
            .any(|&(_, planet_id)| planet_id == id)
        || snap.deployable_state.deployables.contains_key(&id)
        || snap
            .corp_customs_offices
            .values()
            .any(|offices| offices.iter().any(|o| o.office_id == id))
        || snap.tourney_state.matches.contains_key(&id)
        || snap.tourney_state.tournaments.contains_key(&id)
        || snap.tourney_state.arena_systems.contains_key(&id)
        || snap.sp6_lifecycle.safe_logoffs.contains_key(&id)
        || snap.sp6_lifecycle.abyssal_sessions.contains_key(&id)
        || snap.sp6_lifecycle.active_scanner_probes.contains_key(&id)
        || snap.abyssal_state.pockets.contains_key(&id)
        || snap.abyssal_state.traces.contains_key(&id)
        || snap.abyssal_state.void_space_sessions.contains_key(&id)
        || snap.abyssal_state.active_clouds.contains_key(&id)
        || snap.dungeon_runtime.instances.contains_key(&id)
        || snap.dungeon_runtime.homefront_runtimes.contains_key(&id)
        || snap.fob_observatory_state.observatory_sites.contains_key(&id)
        || snap.fob_observatory_state.fob_combatants.contains_key(&id)
        || snap.fob_observatory_state.fob_factions.contains_key(&id)
        || snap.fob_observatory_state.fob_defense_triggered.contains(&id)
        || snap
            .mining_and_ess_state
            .moon_fractured_fields
            .iter()
            .any(|(st_id, _, _, roids)| *st_id == id || roids.contains(&id))
        || snap.pvp_filament_state.active_matches.contains_key(&id)
        || snap.pvp_filament_state.match_teams.contains_key(&id)
        || snap.pvp_filament_state.match_eliminated.contains_key(&id)
        || snap.pvp_filament_state.queue_tickets.contains_key(&id)
        || snap.orbital_provision_types.contains_key(&id)
        || snap.sov_campaign_scores.contains_key(&id)
        || snap.war_lifecycle_meta.contains_key(&id)
        || snap.alliance_lifecycle_meta.contains_key(&id)
        || snap.bookmark_subfolder_parents.contains_key(&id)
        || snap.bookmark_folder_acls.contains_key(&id)
}

/// Residual per-item / per-ship lifecycle and metadata maps excluded from
/// [`snapshot_contains_live_entity_id`] so non-purged destruction records (such as
/// `self_destruct_generations` bumped unconditionally by `execute_death_pipeline_sync`,
/// `damaged_items`, `cloak_activated_unix`, `item_velocities`, and `deathzone_active_ships`)
/// never mask GH #803 destroyed-ship teardown stubs, while still blocking simulated stub-ID
/// allocation collisions (`AUTHZ-31`, `R2-01`).
fn snapshot_contains_residual_or_meta_entity_id(
    snap: &eve_db::WorldStateSnapshot,
    id: i64,
) -> bool {
    if id <= 0 {
        return false;
    }
    snap.insurance_contracts.contains_key(&id)
        || snap.deployable_state.damaged_items.contains_key(&id)
        || snap.deployable_state.observatory_pings_done.contains_key(&id)
        || snap.deployable_state.cloak_activated_unix.contains_key(&id)
        || snap.deployable_state.mmju_spools.contains_key(&id)
        || snap.deployable_state.siphon_last_cycle_unix.contains_key(&id)
        || snap.sp6_lifecycle.disconnected_ships.contains_key(&id)
        || snap.sp6_lifecycle.self_destructs.contains_key(&id)
        || snap.sp6_lifecycle.self_destruct_generations.contains_key(&id)
        || snap.sp6_lifecycle.ship_combat_hp.contains_key(&id)
        || snap.sp6_lifecycle.space_object_meta.contains_key(&id)
        || snap.sp6_lifecycle.item_velocities.contains_key(&id)
        || snap.sp6_lifecycle.session_change_timers.contains_key(&id)
        || snap.abyssal_state.boundary_ticks.contains_key(&id)
        || snap.abyssal_state.deathzone_active_ships.contains(&id)
        || snap.mining_and_ess_state.belt_respawn_due_unix.contains_key(&id)
        || snap.station_office_rental_costs.contains_key(&id)
        || snap.transient_item_attributes.contains_key(&id)
        || snap.module_online_states.contains_key(&id)
        || snap.module_active_charges.contains_key(&id)
        || snap.ship_fit_inputs.contains_key(&id)
        || snap.weapon_banks.contains_key(&id)
        || snap.killmail_details.contains_key(&id)
        || snap.market_order_meta.contains_key(&id)
        || snap.wallet_journal_timestamps.contains_key(&id)
}

/// Authoritative registry check returning `true` when `id` identifies any live or referenced world
/// entity across all `WorldStateSnapshot::is_entity_id_referenced` tables and supplementary snapshot
/// collections (`AUTHZ-31`, used for simulated stub-ID collision avoidance).
pub(crate) fn snapshot_contains_entity_id(snap: &eve_db::WorldStateSnapshot, id: i64) -> bool {
    snap.is_entity_id_referenced(id)
        || snapshot_contains_extra_live_world_entity_id(snap, id)
        || snapshot_contains_residual_or_meta_entity_id(snap, id)
}

/// Checks whether `id` identifies a currently live world entity (excluding auxiliary per-item
/// metadata and unpurged destruction tables such as `self_destruct_generations`, `damaged_items`,
/// `cloak_activated_unix`, `item_velocities`, `deathzone_active_ships`, `entity_kv`,
/// `item_custom_names`, `item_positions`, and `applied_ship_skins`).
/// Used by GH #803 destroyed-ship teardown stub lookup (`AUTHZ-31`, `R2-01`).
pub(crate) fn snapshot_contains_live_entity_id(snap: &eve_db::WorldStateSnapshot, id: i64) -> bool {
    if id <= 0 {
        return false;
    }
    snap.characters.contains_key(&id)
        || snap.items.contains_key(&id)
        || snap.transient_items.contains_key(&id)
        || snap.structures.contains_key(&id)
        || snap.saved_fittings.contains_key(&id)
        || snap.market_orders.contains_key(&id)
        || snap.contracts.contains_key(&id)
        || snap.industry_jobs.contains_key(&id)
        || snap.bookmarks.contains_key(&id)
        || snap.bookmark_folders.contains_key(&id)
        || snap.bookmark_subfolders.contains_key(&id)
        || snap.mailing_lists.contains_key(&id)
        || snap.calendar_events.contains_key(&id)
        || snap.fleets.contains_key(&id)
        || snap.wars.contains_key(&id)
        || snap.corp_projects.contains_key(&id)
        || snap.killmails.contains_key(&id)
        || snap.kill_rights.contains_key(&id)
        || snap.market_transactions.contains_key(&id)
        || snap.asteroids.contains_key(&id)
        || snap.corporations.contains_key(&id)
        || snap.alliances.contains_key(&id)
        || snap.access_groups.contains_key(&id)
        || snap.owner_notes.contains_key(&id)
        || (-7_900_000_000_000_i64)
            .checked_sub(id)
            .is_some_and(|k| snap.owner_notes.contains_key(&k))
        || 780_000_000_i64
            .checked_add(id)
            .is_some_and(|k| snap.owner_notes.contains_key(&k))
        || snap.mails.contains_id(id)
        || snap.wallet_journal.contains_id(id)
        || snap.char_lp_logs.contains_log_id(id)
        || snap.missions.contains_instance_id(id)
        || snap.missions.contains_history_id(id)
        || snap.missions.contains_spawned_npc_id(id)
        || snap.missions.contains_asteroid_entity_id(id)
        || snapshot_contains_extra_live_world_entity_id(snap, id)
}

/// Registered read-only synthetic ship/structure inventory handle (`GH #1631`).
#[derive(Debug, Clone)]
struct SimulatedShipStubEntry {
    stub_id: i64,
    user_id: u64,
    char_id: i64,
    bound_location_id: i64,
    is_docked: bool,
    type_id: u32,
    canonical_key: String,
}

#[derive(Default)]
struct SimulatedShipStubState {
    sessions: HashMap<u64, VecDeque<SimulatedShipStubEntry>>,
    active_ids: HashSet<i64>,
    last_touch_seq: HashMap<u64, u64>,
    touch_counter: u64,
}

impl SimulatedShipStubState {
    fn touch_session(&mut self, session_id: u64) {
        self.touch_counter = self.touch_counter.saturating_add(1);
        let seq = self.touch_counter;
        self.last_touch_seq.insert(session_id, seq);
    }

    fn remove_session_bucket(&mut self, session_id: u64) -> Vec<(u64, i64)> {
        self.last_touch_seq.remove(&session_id);
        let Some(bucket) = self.sessions.remove(&session_id) else {
            return Vec::new();
        };
        let mut removed = Vec::with_capacity(bucket.len());
        for entry in bucket {
            self.active_ids.remove(&entry.stub_id);
            removed.push((session_id, entry.stub_id));
        }
        removed
    }

    fn remove_entries(&mut self, targets: &[(u64, i64)]) {
        for &(session_id, stub_id) in targets {
            let mut drop_empty = false;
            if let Some(bucket) = self.sessions.get_mut(&session_id) {
                let before = bucket.len();
                bucket.retain(|e| e.stub_id != stub_id);
                if bucket.len() != before {
                    self.active_ids.remove(&stub_id);
                }
                drop_empty = bucket.is_empty();
            }
            if drop_empty {
                self.sessions.remove(&session_id);
                self.last_touch_seq.remove(&session_id);
            }
        }
    }

    fn prune_where(&mut self, mut should_remove: impl FnMut(&SimulatedShipStubEntry) -> bool) {
        let mut empty_sessions = Vec::new();
        let mut removed_ids = Vec::new();
        for (&sid, bucket) in &mut self.sessions {
            bucket.retain(|e| {
                let drop_entry = should_remove(e);
                if drop_entry {
                    removed_ids.push(e.stub_id);
                }
                !drop_entry
            });
            if bucket.is_empty() {
                empty_sessions.push(sid);
            }
        }
        for sid in empty_sessions {
            self.sessions.remove(&sid);
            self.last_touch_seq.remove(&sid);
        }
        for id in removed_ids {
            self.active_ids.remove(&id);
        }
    }
}

/// Bounded per-session registry of synthetic simulated inventory stubs (`GH #1631`).
#[derive(Default)]
struct SimulatedShipStubRegistry {
    next_offset: AtomicU64,
    state: RwLock<SimulatedShipStubState>,
}

fn simulated_ship_stub_registry(ctx: &ServerContext) -> Arc<SimulatedShipStubRegistry> {
    ctx.db.get_or_init_transient_runtime_slot(
        SIMULATED_SHIP_STUBS_SLOT_KEY,
        SimulatedShipStubRegistry::default,
    )
}

fn existing_simulated_ship_stub_registry(
    ctx: &ServerContext,
) -> Option<Arc<SimulatedShipStubRegistry>> {
    ctx.db
        .get_transient_runtime_slot::<SimulatedShipStubRegistry>(SIMULATED_SHIP_STUBS_SLOT_KEY)
        .flatten()
}

/// Returns `true` when `item_id` falls within the synthetic simulated ship/structure stub range
/// `[85_000_000, 90_000_000)` (`GH #1631`).
#[cfg(test)]
pub(crate) fn is_simulated_ship_stub_id(item_id: i64) -> bool {
    const SIMULATED_STUB_ID_MAX_EXCLUSIVE: i64 =
        SIMULATED_STUB_ID_MIN + (SIMULATED_STUB_ID_SPAN as i64);
    (SIMULATED_STUB_ID_MIN..SIMULATED_STUB_ID_MAX_EXCLUSIVE).contains(&item_id)
}

fn current_effective_inventory_location(session: &SessionState) -> Option<i64> {
    session
        .station_id
        .or(session.structure_id)
        .or_else(|| session.solar_system_id.map(i64::from))
        .filter(|&id| id > 0)
}

fn is_session_at_invbroker_location(session: &SessionState, location_id: i64) -> bool {
    if location_id <= 0 || current_effective_inventory_location(session).is_none() {
        return false;
    }
    let docked = session.station_id.or(session.structure_id);
    let in_bound_system = session.station_id.is_none()
        && session.solar_system_id.map(i64::from) == Some(location_id);
    docked == Some(location_id) || in_bound_system
}

fn is_stub_id_free_in_world_snap(snap: &eve_db::WorldStateSnapshot, item_id: i64) -> bool {
    !snapshot_contains_entity_id(snap, item_id)
        && snap.items.ids_in_location(item_id).next().is_none()
}

fn is_stub_candidate_free_in_snap(ctx: &ServerContext, cand: i64) -> bool {
    let in_sde = ctx.sde.stations.contains_key(&cand)
        || ctx.sde.celestial_system_by_id.contains_key(&cand)
        || ctx.sde.stars.contains_key(&cand)
        || ctx.sde.jumps.contains_key(&cand)
        || ctx.sde.npc_corporations.contains_key(&cand)
        || ctx.sde.agents.contains_key(&cand)
        || u32::try_from(cand).ok().is_some_and(|id| {
            ctx.sde.solar_systems.contains_key(&id)
                || ctx.sde.constellations.contains_key(&id)
                || ctx.sde.regions.contains_key(&id)
        });
    if in_sde {
        return false;
    }
    ctx.db
        .with_snapshot(|snap| is_stub_id_free_in_world_snap(snap, cand))
}

fn register_or_reuse_simulated_ship_stub(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    bound_location_id: i64,
    type_id: u32,
    canonical_key: &str,
) -> Result<i64, BridgeRpcError> {
    let user_id = ServerContext::require_auth(session)?;
    let is_docked = session.station_id.or(session.structure_id).is_some();
    let reg = simulated_ship_stub_registry(ctx);
    let existing_opt = {
        let guard = reg.state.read().unwrap_or_else(|e| e.into_inner());
        guard.sessions.get(&session.session_id).and_then(|bucket| {
            bucket
                .iter()
                .rev()
                .find(|e| {
                    e.user_id == user_id
                        && e.char_id == char_id
                        && e.bound_location_id == bound_location_id
                        && e.is_docked == is_docked
                        && e.canonical_key == canonical_key
                })
                .map(|e| e.stub_id)
        })
    };
    let mut collided_id: Option<i64> = None;
    if let Some(existing_id) = existing_opt {
        if is_stub_candidate_free_in_snap(ctx, existing_id) {
            return Ok(existing_id);
        }
        collided_id = Some(existing_id);
    }

    for _ in 0..8_192 {
        let offset = reg.next_offset.fetch_add(1, Ordering::Relaxed) % SIMULATED_STUB_ID_SPAN;
        let cand = SIMULATED_STUB_ID_MIN + (offset as i64);
        if !is_stub_candidate_free_in_snap(ctx, cand) {
            continue;
        }
        let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
        let race_existing_opt = guard.sessions.get(&session.session_id).and_then(|bucket| {
            bucket
                .iter()
                .rev()
                .find(|e| {
                    e.user_id == user_id
                        && e.char_id == char_id
                        && e.bound_location_id == bound_location_id
                        && e.is_docked == is_docked
                        && e.canonical_key == canonical_key
                })
                .map(|e| e.stub_id)
        });
        if let Some(existing_id) = race_existing_opt {
            if Some(existing_id) != collided_id {
                drop(guard);
                if is_stub_candidate_free_in_snap(ctx, existing_id) {
                    return Ok(existing_id);
                }
                collided_id = Some(existing_id);
                continue;
            }
        }
        if guard.active_ids.contains(&cand) {
            continue;
        }
        let mut evicted_bindings: Vec<(u64, i64)> = Vec::new();
        if let Some(bad_id) = collided_id {
            guard.remove_entries(&[(session.session_id, bad_id)]);
            evicted_bindings.push((session.session_id, bad_id));
        }
        if !guard.sessions.contains_key(&session.session_id)
            && guard.sessions.len() >= MAX_SIMULATED_STUB_SESSIONS
        {
            if let Some(oldest_sid) = guard
                .sessions
                .keys()
                .copied()
                .filter(|&sid| sid != session.session_id)
                .min_by_key(|sid| guard.last_touch_seq.get(sid).copied().unwrap_or(0))
            {
                evicted_bindings.extend(guard.remove_session_bucket(oldest_sid));
            }
        }
        guard.touch_session(session.session_id);
        let mut bucket_evicted = Vec::new();
        {
            let bucket = guard.sessions.entry(session.session_id).or_default();
            while bucket.len() >= MAX_SIMULATED_STUBS_PER_SESSION {
                if let Some(evicted) = bucket.pop_front() {
                    bucket_evicted.push(evicted.stub_id);
                }
            }
            bucket.push_back(SimulatedShipStubEntry {
                stub_id: cand,
                user_id,
                char_id,
                bound_location_id,
                is_docked,
                type_id,
                canonical_key: canonical_key.to_owned(),
            });
        }
        for old_id in bucket_evicted {
            guard.active_ids.remove(&old_id);
            evicted_bindings.push((session.session_id, old_id));
        }
        guard.active_ids.insert(cand);
        // Drop registry lock before purging evicted bindings from `ctx.bound_objects`.
        drop(guard);
        if !evicted_bindings.is_empty() {
            ctx.release_invbroker_bindings_by_session_and_object(&evicted_bindings);
        }
        return Ok(cand);
    }

    Err(fake_item_not_found_err(format!(
        "No synthetic stub inventory slot available for `{canonical_key}`"
    )))
}

/// Returns `(is_docked, bound_location_id)` for an active simulated stub owned by
/// `(session_id, char_id)`, or `None` if absent or shadowed by a world entity (`GH #1631`).
pub(crate) fn simulated_ship_stub_residency(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    item_id: i64,
) -> Option<(bool, i64)> {
    let reg = existing_simulated_ship_stub_registry(ctx)?;
    let residency_opt = {
        let guard = reg.state.read().unwrap_or_else(|e| e.into_inner());
        if !guard.active_ids.contains(&item_id) {
            None
        } else {
            guard.sessions.get(&session_id).and_then(|bucket| {
                bucket
                    .iter()
                    .rev()
                    .find(|e| e.stub_id == item_id && e.char_id == char_id)
                    .map(|e| (e.is_docked, e.bound_location_id))
            })
        }
    };
    // Snapshot guard runs only after dropping `reg.state` to avoid nested lock orders.
    residency_opt.filter(|_| {
        ctx.db
            .with_snapshot(|snap| is_stub_id_free_in_world_snap(snap, item_id))
    })
}

/// Removes all simulated fitting inventory stubs owned by `session_id` (called on disconnect /
/// session teardown, `GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_session(ctx: &ServerContext, session_id: u64) {
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    let _ = guard.remove_session_bucket(session_id);
}

/// Removes all simulated fitting inventory stubs owned by `user_id`, even if their `bound_objects`
/// handles were already released via `OID-` (`GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_user(ctx: &ServerContext, user_id: u64) {
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    guard.prune_where(|e| e.user_id == user_id);
}

/// Directly prunes simulated fitting stubs for `char_id` whose residency or transition reason is
/// invalidated by `(system_id, active_dock_id, reason)`, regardless of whether `bound_objects`
/// still holds a live entry (`OID-` safe, `GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_transition(
    ctx: &ServerContext,
    char_id: i64,
    system_id: u32,
    active_dock_id: Option<i64>,
    reason: &str,
) {
    if crate::router::binding_transition_policy::classify_invbroker_transition(reason)
        == crate::router::binding_transition_policy::InvbrokerTransitionDecision::KeepAlways
    {
        return;
    }
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    guard.prune_where(|e| {
        e.char_id == char_id
            && crate::router::binding_transition_policy::should_invalidate_simulated_stub_on_transition(
                e.is_docked,
                e.bound_location_id,
                system_id,
                active_dock_id,
                reason,
            )
    });
}

/// Removes specific `(session_id, stub_id)` simulated fitting inventory stubs (called on `OID-` /
/// single bound-object release, `GH #1631`).
pub(crate) fn prune_simulated_ship_stubs_for_entries(
    ctx: &ServerContext,
    entries: &[(u64, i64)],
) {
    if entries.is_empty() {
        return;
    }
    let Some(reg) = existing_simulated_ship_stub_registry(ctx) else {
        return;
    };
    let mut guard = reg.state.write().unwrap_or_else(|e| e.into_inner());
    guard.remove_entries(entries);
}

/// Resolves a simulated stub hull `type_id` pinned to `(session_id, char_id, is_docked, bound_location_id)`
/// for transition-invalidation test assertions (`GH #1631`).
#[cfg(test)]
pub(crate) fn resolve_simulated_ship_stub_type_id_for_session_location(
    ctx: &ServerContext,
    session_id: u64,
    char_id: i64,
    item_id: i64,
    is_docked: bool,
    bound_location_id: i64,
) -> Option<u32> {
    lookup_simulated_ship_stub_type_id(
        ctx,
        char_id,
        item_id,
        is_docked,
        Some((session_id, bound_location_id)),
    )
}

/// Handles V24 ghost-fitting compound ship/structure inventory requests (`GH #1631`)
/// by validating type/flag/location constraints fail-closed and returning a read-only
/// session- and location-scoped synthetic inventory stub.
fn handle_simulated_compound_inventory_from_id(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    location_id: i64,
    key: &ParsedCompoundInventoryKey,
) -> Result<PyRep, BridgeRpcError> {
    // Simulated root keys (`ghostFittingUtil.pyj::GetItemKey`) encode `flagID == 0` for a
    // ship (`cat_ids::SHIP`) or Upwell structure (`cat_ids::STRUCTURE`); never query or expose
    // `key.orig_item_id`'s live inventory even when it names an existing entity.
    let valid_type_id = (key.flag_id == 0 && key.orig_item_id != Some(0))
        .then_some(key.type_id_raw)
        .flatten()
        .filter(|&tid| {
            tid > 0
                && ctx.sde.types.get(&tid).is_some_and(|t| {
                    matches!(t.category_id, cat_ids::SHIP | cat_ids::STRUCTURE)
                })
        });
    let Some(type_id) = valid_type_id else {
        return Err(fake_item_not_found_err(format!(
            "Simulated inventory key `{}` is not a valid ship or structure fitting target",
            key.canonical_key
        )));
    };
    if !is_session_at_invbroker_location(session, location_id) {
        return Err(BridgeRpcError::inventory_not_accessible(
            None,
            Some(char_id),
            Some(location_id),
            format!(
                "simulated inventory for `{}` is not reachable by character {char_id} at {location_id}",
                key.canonical_key
            ),
        ));
    }
    let Some(effective_loc_id) = current_effective_inventory_location(session) else {
        return Err(BridgeRpcError::inventory_not_accessible(
            None,
            Some(char_id),
            Some(location_id),
            format!("character {char_id} has no active inventory location for simulated fitting"),
        ));
    };
    let stub_id = register_or_reuse_simulated_ship_stub(
        ctx,
        session,
        char_id,
        effective_loc_id,
        type_id,
        &key.canonical_key,
    )?;
    ctx.bind_verified_simulated_stub(session, stub_id)
        .map(|bid| ctx.bound_object_wire_rep(bid))
}

fn lookup_simulated_ship_stub_type_id(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
    is_docked: bool,
    session_loc_filter: Option<(u64, i64)>,
) -> Option<u32> {
    let reg = existing_simulated_ship_stub_registry(ctx)?;
    let stub_type_opt = {
        let guard = reg.state.read().unwrap_or_else(|e| e.into_inner());
        if !guard.active_ids.contains(&item_id) {
            None
        } else {
            let matches_entry = |e: &SimulatedShipStubEntry| {
                e.stub_id == item_id && e.char_id == char_id && e.is_docked == is_docked
            };
            match session_loc_filter {
                Some((sid, loc)) => guard.sessions.get(&sid).and_then(|bucket| {
                    bucket
                        .iter()
                        .rev()
                        .find(|e| matches_entry(e) && e.bound_location_id == loc)
                        .map(|e| e.type_id)
                }),
                None => guard
                    .sessions
                    .values()
                    .flat_map(|bucket| bucket.iter().rev())
                    .find(|e| matches_entry(e))
                    .map(|e| e.type_id),
            }
        }
    };
    // Snapshot guard runs only after dropping `reg.state` to avoid nested lock orders.
    stub_type_opt.filter(|_| {
        ctx.db
            .with_snapshot(|snap| is_stub_id_free_in_world_snap(snap, item_id))
    })
}

fn lookup_simulated_ship_stub_type_id_for_session(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    item_id: i64,
) -> Option<u32> {
    if session.user_id.is_none() || Some(char_id) != session.character_id {
        return None;
    }
    let effective_loc = current_effective_inventory_location(session)?;
    let is_docked = session.station_id.or(session.structure_id).is_some();
    lookup_simulated_ship_stub_type_id(
        ctx,
        char_id,
        item_id,
        is_docked,
        Some((session.session_id, effective_loc)),
    )
}

pub(crate) fn is_live_simulated_ship_stub_for_session(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    item_id: i64,
) -> bool {
    lookup_simulated_ship_stub_type_id_for_session(ctx, session, char_id, item_id).is_some()
}

/// Resolves a stub ship `type_id` for a missing ship inventory handle (`GH #803` dynamically
/// spawned destroyed ships and `GH #1631` V24 simulated fitting stubs; hardcoded demo starter ship
/// fabrication removed per `AUTHZ-29`).
#[cfg(test)]
pub(crate) fn resolve_missing_ship_stub_type_id(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
    authenticated: bool,
    is_docked: bool,
    _active_ship_id: Option<i64>,
) -> Option<u32> {
    if let Some(tid) =
        crate::services::fitting_containers_ships::resolve_missing_dynamic_ship_stub_type_id(
            ctx, char_id, item_id,
        )
    {
        return Some(tid);
    }
    if !authenticated {
        return None;
    }
    lookup_simulated_ship_stub_type_id(ctx, char_id, item_id, is_docked, None)
}

/// Session-aware wrapper around [`resolve_missing_ship_stub_type_id`] for bound inventory RPCs
/// and `invbroker` binding verification.
#[cfg(test)]
pub(crate) fn resolve_missing_ship_stub_type_id_for_session(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    item_id: i64,
) -> Option<u32> {
    let authenticated = session.user_id.is_some() && Some(char_id) == session.character_id;
    let is_docked = session.station_id.or(session.structure_id).is_some();
    if let Some(tid) =
        crate::services::fitting_containers_ships::resolve_missing_dynamic_ship_stub_type_id(
            ctx, char_id, item_id,
        )
    {
        return Some(tid);
    }
    if !authenticated {
        return None;
    }
    let effective_loc = current_effective_inventory_location(session)?;
    lookup_simulated_ship_stub_type_id(
        ctx,
        char_id,
        item_id,
        is_docked,
        Some((session.session_id, effective_loc)),
    )
}

/// `i2.IsPrimed(itemID)`: checks whether the requested inventory item or container entity
/// is primed in `WorldStateSnapshot` or SDE static world tables (`svc_dgmattr.pyj`).
pub fn handle_i2_is_primed(
    ctx: &ServerContext,
    session: &SessionState,
    target_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role_with_code(
            "GMRoleRequired",
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            "i2.IsPrimed",
            "i2.IsPrimed requires GM role",
        ));
    }
    let Some(item_id) = target_id.filter(|&id| id > 0) else {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "i2.IsPrimed requires a positive itemID".into(),
            client_error: None,
        });
    };
    let primed = ctx.db.with_snapshot(|snap| {
        snap.items.contains_key(&item_id)
            || snap.characters.contains_key(&item_id)
            || snap.structures.contains_key(&item_id)
    }) || ctx.sde.stations.contains_key(&item_id)
        || u32::try_from(item_id)
            .ok()
            .is_some_and(|id| ctx.sde.solar_systems.contains_key(&id));
    Ok(PyRep::Bool(primed))
}

/// `i2.GetItem(itemID)`: returns the inventory item representation (`KeyVal` with `.typeID`,
/// `.itemID`, `.ownerID`, `.locationID`, `.flagID`, `.quantity`, `.groupID`, `.categoryID`,
/// `.singleton`, `.stacksize`, `.customInfo`) from `WorldStateSnapshot`, or `None` if not found.
pub fn handle_i2_get_item(
    ctx: &ServerContext,
    session: &SessionState,
    target_id: Option<i64>,
) -> Result<PyRep, BridgeRpcError> {
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role_with_code(
            "GMRoleRequired",
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            "i2.GetItem",
            "i2.GetItem requires GM role",
        ));
    }
    let Some(item_id) = target_id.filter(|&id| id > 0) else {
        return Err(BridgeRpcError {
            code: "InvalidArgument".into(),
            message: "i2.GetItem requires a positive itemID".into(),
            client_error: None,
        });
    };
    if let Some(item) = ctx.db.get_item(item_id) {
        let (group_id, category_id) = ctx
            .sde
            .types
            .get(&item.type_id)
            .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
            .unwrap_or((0, 0));
        let singleton_val = if item.is_blueprint_copy {
            2
        } else if item.singleton {
            1
        } else {
            0
        };
        let qty_val = if item.is_blueprint_copy {
            -2
        } else if item.singleton {
            -1
        } else {
            i64::from(item.quantity)
        };
        return Ok(PyRep::keyval([
            ("itemID", PyRep::Integer(item.item_id)),
            ("typeID", PyRep::Integer(i64::from(item.type_id))),
            ("ownerID", PyRep::Integer(item.owner_id)),
            ("locationID", PyRep::Integer(item.location_id)),
            ("flagID", PyRep::Integer(item.flag as i64)),
            ("quantity", PyRep::Integer(qty_val)),
            ("stacksize", PyRep::Integer(i64::from(item.quantity))),
            ("singleton", PyRep::Integer(singleton_val)),
            ("groupID", PyRep::Integer(group_id)),
            ("categoryID", PyRep::Integer(category_id)),
            ("customInfo", PyRep::String(String::new())),
        ]));
    }
    if let Some(row) = ctx.db.with_snapshot(|snap| {
        if let Some(ch) = snap.characters.get(&item_id) {
            let loc = ch.station_id.or(ch.structure_id).unwrap_or(i64::from(ch.solar_system_id));
            return Some(PyRep::keyval([
                ("itemID", PyRep::Integer(ch.character_id)),
                ("typeID", PyRep::Integer(1373)),
                ("ownerID", PyRep::Integer(ch.corporation_id)),
                ("locationID", PyRep::Integer(loc)),
                ("flagID", PyRep::Integer(0)),
                ("quantity", PyRep::Integer(-1)),
                ("stacksize", PyRep::Integer(1)),
                ("singleton", PyRep::Integer(1)),
                ("groupID", PyRep::Integer(1)),
                ("categoryID", PyRep::Integer(1)),
                ("customInfo", PyRep::String(ch.name.clone())),
            ]));
        }
        if let Some(st) = snap.structures.get(&item_id) {
            let (gid, cid) = ctx
                .sde
                .types
                .get(&st.type_id)
                .map(|t| (i64::from(t.group_id), i64::from(t.category_id)))
                .unwrap_or((1657, 65));
            return Some(PyRep::keyval([
                ("itemID", PyRep::Integer(st.structure_id)),
                ("typeID", PyRep::Integer(i64::from(st.type_id))),
                ("ownerID", PyRep::Integer(st.owner_corp_id)),
                ("locationID", PyRep::Integer(i64::from(st.solar_system_id))),
                ("flagID", PyRep::Integer(0)),
                ("quantity", PyRep::Integer(-1)),
                ("stacksize", PyRep::Integer(1)),
                ("singleton", PyRep::Integer(1)),
                ("groupID", PyRep::Integer(gid)),
                ("categoryID", PyRep::Integer(cid)),
                ("customInfo", PyRep::String(st.name.clone())),
            ]));
        }
        None
    }) {
        return Ok(row);
    }
    if let Some(st) = ctx.sde.stations.get(&item_id) {
        return Ok(PyRep::keyval([
            ("itemID", PyRep::Integer(st.station_id)),
            ("typeID", PyRep::Integer(i64::from(st.station_type_id))),
            ("ownerID", PyRep::Integer(st.owner_corporation_id)),
            ("locationID", PyRep::Integer(i64::from(st.solar_system_id))),
            ("flagID", PyRep::Integer(0)),
            ("quantity", PyRep::Integer(-1)),
            ("stacksize", PyRep::Integer(1)),
            ("singleton", PyRep::Integer(1)),
            ("groupID", PyRep::Integer(15)),
            ("categoryID", PyRep::Integer(3)),
            ("customInfo", PyRep::String(st.name.clone())),
        ]));
    }
    Ok(PyRep::None)
}

pub(crate) fn item_to_packed_cells(ctx: &ServerContext, i: &eve_db::InventoryItemRecord) -> Vec<PyRep> {
    let (group_id, category_id) = ctx
        .sde
        .types
        .get(&i.type_id)
        .map(|t| (t.group_id as i64, t.category_id as i64))
        .unwrap_or((0, 0));
    let qty = if i.is_blueprint_copy {
        -2
    } else if i.singleton {
        -1
    } else {
        i.quantity as i64
    };
    let custom_name = ctx
        .db
        .with_snapshot(|snap| snap.item_custom_names.get(&i.item_id).cloned())
        .unwrap_or_default();
    vec![
        PyRep::Integer(i.item_id),
        PyRep::Integer(i.type_id as i64),
        PyRep::Integer(i.owner_id),
        PyRep::Integer(i.location_id),
        PyRep::Integer(i.flag as i64),
        PyRep::Integer(qty),
        PyRep::Integer(group_id),
        PyRep::Integer(category_id),
        PyRep::String(custom_name),
    ]
}

#[cfg(test)]
pub(crate) fn get_effective_corp_roles(
    ctx: &ServerContext,
    corp_id: i64,
    char_id: i64,
) -> (bool, u64) {
    get_effective_corp_roles_at_location(ctx, corp_id, char_id, None)
}

pub(crate) fn get_effective_corp_roles_at_location_in_snap_at(
    snap: &eve_db::WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    location_id: Option<i64>,
    now_unix: u64,
) -> (bool, u64) {
    snap.effective_corp_roles_at_db(corp_id, char_id, location_id, now_unix)
}

pub(crate) fn get_effective_corp_roles_at_location(
    ctx: &ServerContext,
    corp_id: i64,
    char_id: i64,
    location_id: Option<i64>,
) -> (bool, u64) {
    let now_unix = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        get_effective_corp_roles_at_location_in_snap_at(snap, corp_id, char_id, location_id, now_unix)
    })
}

/// Validates that `char_id` is authorized to take a corporation-owned item `src_item` out of `corp_id`
/// ownership into a non-corporation inventory (`#385` / `R6-T3-02`, updated `#552`).
pub(crate) fn validate_corp_source_item_take_access_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    corp_id: i64,
    src_item: &eve_db::InventoryItemRecord,
) -> Result<(), BridgeRpcError> {
    crate::services::fitting_containers_ships::check_item_lock_impound_asset_safety_in_snap(
        snap, src_item,
    )?;
    let (mut root_loc, mut root_flag) = (src_item.location_id, src_item.flag);
    let mut inside_corp_container = false;
    for _ in 0..8 {
        if is_station_id(&ctx.sde, root_loc) || is_structure_id(root_loc) {
            break;
        }
        let Some(parent) = snap.items.get(&root_loc) else {
            break;
        };
        if parent.owner_id != corp_id {
            break;
        }
        if parent.type_id == 27 {
            // Stop at corp offices (type_id 27) after resolving station/structure location so
            // root_flag remains the CorpSAG division and an office is not treated as a container.
            root_loc = parent.location_id;
            break;
        }
        inside_corp_container = true;
        root_loc = parent.location_id;
        root_flag = parent.flag;
    }

    let (is_ceo, role_mask) = get_effective_corp_roles_at_location_in_snap_at(
        snap,
        corp_id,
        char_id,
        Some(root_loc),
        ctx.now_unix(),
    );

    if is_ceo || eve_db::corp_roles::has_role(role_mask, eve_db::corp_roles::ROLE_DIRECTOR) {
        return Ok(());
    }

    if let Some(div_idx) = eve_db::corp_division_from_flag(root_flag) {
        let div_take_role = if inside_corp_container {
            eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[div_idx]
        } else {
            eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx]
        };
        if !eve_db::corp_roles::has_role(role_mask, div_take_role) {
            return Err(BridgeRpcError {
                code: "CorpRoleDenied".into(),
                message: format!(
                    "Character {char_id} lacks corporation {} division {} take role",
                    if inside_corp_container { "container" } else { "hangar" },
                    div_idx + 1
                ),
                client_error: None,
            });
        }
        return Ok(());
    }

    if matches!(
        root_flag,
        eve_db::InventoryFlag::Deliveries
            | eve_db::InventoryFlag::CorpDeliveries
            | eve_db::InventoryFlag::CapsuleerDeliveries
    ) {
        let deliveries_roles = eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_TAKE
            | eve_db::corp_roles::ROLE_FACTORY_MANAGER
            | eve_db::corp_roles::ROLE_TRADER;
        if (role_mask & deliveries_roles) == 0 {
            return Err(BridgeRpcError {
                code: "CorpRoleDenied".into(),
                message: format!(
                    "Character {char_id} lacks role to take from corporation deliveries"
                ),
                client_error: None,
            });
        }
        return Ok(());
    }

    Err(BridgeRpcError {
        code: "CorpRoleDenied".into(),
        message: format!(
            "Director or CEO role required to take non-division corporation item from flag {:?}",
            root_flag
        ),
        client_error: None,
    })
}

/// Rejects ship-only bay/hold flags when the resolved destination is not a `category_id == 6` ship.
pub(crate) fn validate_ship_only_bay_target_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    new_loc: i64,
    flag_u16: u16,
) -> Result<(), BridgeRpcError> {
    let dest_is_structure = snap.structures.contains_key(&new_loc);
    let ship_only = matches!(
        flag_u16,
        87 | 90 | 134..=151 | 155 | 177 | 179 | 181 | 182 | 185
    ) || (!dest_is_structure && matches!(flag_u16, 133 | 158));
    if !ship_only {
        return Ok(());
    }
    let dest_is_ship = snap
        .items
        .get(&new_loc)
        .and_then(|d| ctx.sde.types.get(&d.type_id))
        .is_some_and(|t| t.category_id == 6);
    if !dest_is_ship {
        return Err(BridgeRpcError {
            code: "InvalidInventoryFlag".into(),
            message: format!("Inventory flag {flag_u16} requires a ship destination"),
            client_error: None,
        });
    }
    Ok(())
}

/// Walks container/ship ancestors up to 8 hops and enforces ship bay ACL + password for any
/// foreign `category_id == 6` ship encountered (both direct bay moves and nested containers).
/// Returns the first foreign ship ID whose shared bay (`90 | 138 | 155`) authorized the hop.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_foreign_ship_bay_ancestor_chain_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    start_loc: i64,
    child_flag_u16: u16,
    supplied_pw: Option<&str>,
    is_destination: bool,
) -> Result<Option<i64>, BridgeRpcError> {
    if session.has_gm_role() {
        return Ok(None);
    }
    let mut cur_loc = start_loc;
    let mut cur_flag = child_flag_u16;
    let mut authorized_foreign_ship: Option<i64> = None;
    for _ in 0..8 {
        let Some(parent) = snap.items.get(&cur_loc) else {
            break;
        };
        let p_cat = ctx
            .sde
            .types
            .get(&parent.type_id)
            .map(|t| t.category_id)
            .unwrap_or(0);
        if p_cat == 6 && parent.owner_id != char_id {
            if !matches!(cur_flag, 90 | 138 | 155) {
                return Err(BridgeRpcError {
                    code: if is_destination {
                        "DestinationAccessDenied"
                    } else {
                        "ItemOwnershipViolation"
                    }
                    .into(),
                    message: format!(
                        "Character {char_id} cannot access non-shared bay {cur_flag} on foreign ship {}",
                        parent.item_id
                    ),
                    client_error: None,
                });
            }
            let is_sma = matches!(cur_flag, 90 | 138);
            if !crate::services::fitting_containers_ships::can_character_access_ship_bay_with_password_snap(
                snap,
                char_id,
                parent.item_id,
                parent.owner_id,
                is_sma,
                supplied_pw,
            ) {
                return Err(BridgeRpcError {
                    code: if is_sma {
                        "SMAAccessDenied"
                    } else {
                        "FleetHangarAccessDenied"
                    }
                    .into(),
                    message: if is_sma {
                        "Ship Maintenance Bay access denied by ship configuration or password"
                    } else {
                        "Fleet Hangar access denied by ship configuration or password"
                    }
                    .into(),
                    client_error: None,
                });
            }
            if authorized_foreign_ship.is_none() {
                authorized_foreign_ship = Some(parent.item_id);
            }
        }
        cur_flag = parent.flag as u16;
        cur_loc = parent.location_id;
    }
    Ok(authorized_foreign_ship)
}

/// Walks up to 8 container hops from `(start_loc, start_flag)` until hitting a ship (`category_id == 6`).
/// Returns `Some((ship_record, bay_entry_flag))` iff the chain enters that ship through a shared bay (`90 | 138 | 155`).
pub(crate) fn find_ship_bay_ancestor_in_snap<'a>(
    ctx: &ServerContext,
    snap: &'a eve_db::WorldStateSnapshot,
    start_loc: i64,
    start_flag: u16,
) -> Option<(&'a eve_db::InventoryItemRecord, u16)> {
    let mut cur_loc = start_loc;
    let mut cur_flag = start_flag;
    for _ in 0..8 {
        let node = snap.items.get(&cur_loc)?;
        if ctx
            .sde
            .types
            .get(&node.type_id)
            .is_some_and(|t| t.category_id == 6)
        {
            return matches!(cur_flag, 90 | 138 | 155).then_some((node, cur_flag));
        }
        cur_flag = node.flag as u16;
        cur_loc = node.location_id;
    }
    None
}

/// Rejects actively piloted ships (`active_ship_id` for any character or disconnected hulls)
/// and bare in-space objects (`location_id` is a solar system and not an Upwell structure).
pub(crate) fn validate_movable_item_not_piloted_or_bare_space_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    item: &eve_db::InventoryItemRecord,
    dest_loc: i64,
    flag_u16: u16,
) -> Result<(), BridgeRpcError> {
    let is_caller_own_same_dock_ship_noop = !snap.items.contains_key(&dest_loc)
        && !eve_db::is_corp_hangar_flag_id(i64::from(flag_u16))
        && dest_loc > 0
        && item.location_id == dest_loc
        && snap
            .characters
            .get(&char_id)
            .is_some_and(|c| c.active_ship_id == item.item_id)
        && snap
            .characters
            .values()
            .all(|c| c.character_id == char_id || c.active_ship_id != item.item_id);
    if snap.is_structure_controller_saved_ship(item.item_id)
        || (!is_caller_own_same_dock_ship_noop
            && snap.characters.values().any(|c| c.active_ship_id == item.item_id))
        || snap
            .sp6_lifecycle
            .disconnected_ships
            .values()
            .any(|d| d.ship_id == item.item_id)
    {
        return Err(BridgeRpcError {
            code: "CannotMoveActiveShip".into(),
            message: format!("Cannot move piloted or active ship {} into {}", item.item_id, dest_loc),
            client_error: None,
        });
    }
    if is_solar_system_id_range(item.location_id)
        && !snap.structures.contains_key(&item.location_id)
    {
        let _ = flag_u16;
        return Err(BridgeRpcError {
            code: "InvalidLocation".into(),
            message: format!(
                "In-space item {} cannot be moved directly via invbroker (use StoreVessel/Scoop)",
                item.item_id
            ),
            client_error: None,
        });
    }
    Ok(())
}

/// Returns the host ship's `owner_id` when depositing/moving into a ship's shared bay (`90 | 138 | 155`)
/// or into a container nested inside a ship's shared bay.
pub(crate) fn ship_bay_target_owner_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    new_loc: i64,
    flag_u16: u16,
) -> Option<i64> {
    find_ship_bay_ancestor_in_snap(ctx, snap, new_loc, flag_u16)
        .map(|(ship, _)| ship.owner_id)
        .filter(|&o| o > 0)
}

/// Returns a foreign ship owner ID (`!= char_id`) when interacting with a foreign ship's shared bay
/// (`90 | 138 | 155`) or a container nested inside a foreign ship's shared bay.
pub(crate) fn foreign_ship_owner_at_loc_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    loc_id: i64,
    flag_u16: u16,
    char_id: i64,
) -> Option<i64> {
    find_ship_bay_ancestor_in_snap(ctx, snap, loc_id, flag_u16)
        .map(|(ship, _)| ship.owner_id)
        .filter(|&o| o > 0 && o != char_id)
}

/// Re-verifies source ownership, corporation take roles, container locks/passwords, and destination
/// ownership inside `invbroker.Add`'s write transaction (`#885`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn recheck_invbroker_add_auth_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    orig_item: &eve_db::InventoryItemRecord,
    orig_source_snapshot: Option<&eve_db::InventoryItemRecord>,
    new_loc: i64,
    flag: InventoryFlag,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<(), BridgeRpcError> {
    if let Some(prev) = orig_source_snapshot {
        if orig_item.owner_id != prev.owner_id || orig_item.flag != prev.flag {
            return Err(BridgeRpcError {
                code: "ItemOwnershipViolation".into(),
                message: format!(
                    "Item {} ownership or flag changed concurrently (expected owner {} flag {:?}, found owner {} flag {:?})",
                    orig_item.item_id, prev.owner_id, prev.flag, orig_item.owner_id, orig_item.flag
                ),
                client_error: None,
            });
        }
    }
    validate_movable_item_not_piloted_or_bare_space_in_snap(
        snap,
        char_id,
        orig_item,
        new_loc,
        flag as u16,
    )?;
    if snap.is_item_in_alsc_lock(orig_item.item_id) {
        return Err(BridgeRpcError {
            code: "ALSCItemLocked".into(),
            message: format!("Item {} is locked in an Audit Log Secure Container", orig_item.item_id),
            client_error: None,
        });
    }
    if orig_item.flag == InventoryFlag::Locked
        || snap.is_item_or_ancestor_locked_or_impounded(orig_item.item_id)
        || (snap.items.contains_key(&new_loc)
            && snap.is_item_or_ancestor_locked_or_impounded(new_loc))
    {
        return Err(BridgeRpcError {
            code: "ItemLocked".into(),
            message: format!(
                "Item {} or destination {} is locked by contract, job, or container",
                orig_item.item_id, new_loc
            ),
            client_error: None,
        });
    }
    let live_corp_id = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    let is_struct_loc = snap.structures.contains_key(&orig_item.location_id);
    let is_core_item = is_struct_loc
        && (ctx
            .sde
            .types
            .get(&orig_item.type_id)
            .is_some_and(|t| t.group_id == 4086 || t.category_id == 66)
            || snap
                .structures
                .get(&orig_item.location_id)
                .and_then(|st_rec| {
                    crate::services::station_structure::structure_lifecycle::structure_profile(
                        ctx, st_rec.type_id,
                    )
                })
                .and_then(|p| p.core_type_id)
                .is_some_and(|c| c == orig_item.type_id));
    let src_is_deed_bay = is_struct_loc
        && (orig_item.flag == InventoryFlag::StructureDeedBay
            || orig_item.flag as u16 == 180
            || ((orig_item.flag == InventoryFlag::StructureFuel || orig_item.flag as u16 == 172)
                && is_core_item));
    let src_is_struct_fuel = is_struct_loc
        && !is_core_item
        && crate::services::structure_acl_defense_rules::is_structure_fuel_flag(orig_item.flag);
    let supplied_pw = kwargs
        .get("password")
        .and_then(|v| v.as_str())
        .or_else(|| args.iter().find_map(|a| a.as_str()));
    let src_foreign_ship_opt = check_foreign_ship_bay_ancestor_chain_in_snap(
        ctx,
        snap,
        session,
        char_id,
        orig_item.location_id,
        orig_item.flag as u16,
        supplied_pw,
        false,
    )?;
    if src_is_deed_bay && !session.has_gm_role() {
        return Err(BridgeRpcError {
            code: "ItemLocked".into(),
            message: "Quantum core cannot be removed from structure deed bay".into(),
            client_error: None,
        });
    } else if src_is_struct_fuel {
        let st_owner_corp = snap
            .structures
            .get(&orig_item.location_id)
            .map(|s| s.owner_corp_id)
            .unwrap_or(0);
        if st_owner_corp != live_corp_id && !session.has_gm_role() {
            return Err(BridgeRpcError {
                code: "StructureOwnershipViolation".into(),
                message: format!(
                    "Character {char_id} does not belong to structure owning corp {st_owner_corp}"
                ),
                client_error: None,
            });
        }
        if !session.has_gm_role()
            && !crate::services::structure_acl_defense_rules::has_structure_fuel_bay_role(
                snap,
                session,
                char_id,
                live_corp_id,
            )
        {
            return Err(BridgeRpcError {
                code: "CorpRoleDenied".into(),
                message: "Accessing the structure fuel bay requires Director, Station Manager, or Fuel Technician role".into(),
                client_error: None,
            });
        }
    } else if orig_item.owner_id == live_corp_id && live_corp_id > 0 {
        validate_corp_source_item_take_access_in_snap(
            ctx,
            snap,
            char_id,
            live_corp_id,
            orig_item,
        )?;
    } else if orig_item.owner_id != char_id
        && snap.corporations.contains_key(&orig_item.owner_id)
        && orig_item.owner_id != live_corp_id
    {
        let src_is_public_wreck_or_free_cont = snap
            .items
            .get(&orig_item.location_id)
            .is_some_and(|p| p.type_id == 23 || p.owner_id == 0);
        if !src_is_public_wreck_or_free_cont && src_foreign_ship_opt.is_none() && !session.has_gm_role() {
            return Err(BridgeRpcError {
                code: "ItemOwnershipViolation".into(),
                message: format!(
                    "Character {char_id} is no longer in corporation {} owning item {}",
                    orig_item.owner_id, orig_item.item_id
                ),
                client_error: None,
            });
        }
    }
    if orig_item.location_id != new_loc {
        if let Some(src_cont) = snap.items.get(&orig_item.location_id) {
            let src_grp = ctx.sde.types.get(&src_cont.type_id).map(|t| t.group_id).unwrap_or(0);
            if crate::services::fitting_containers_ships::is_container_group(src_grp, src_cont.type_id) {
                if src_cont.owner_id != char_id && !session.has_gm_role() {
                    if let Some(req_pw) = crate::services::fitting_containers_ships::container_password_snap(snap, src_cont.item_id, 1) {
                        if !crate::services::fitting_containers_ships::is_container_unlocked_snap(snap, src_cont.item_id, char_id) {
                            let supplied_pw = kwargs
                                .get("password")
                                .and_then(|v| v.as_str())
                                .or_else(|| args.iter().find_map(|a| a.as_str()));
                            if supplied_pw != Some(req_pw.as_str()) {
                                return Err(BridgeRpcError {
                                    code: "ALSCPasswordNeededToOpen".into(),
                                    message: format!(
                                        "Password required to take items from secure container {}",
                                        src_cont.item_id
                                    ),
                                    client_error: None,
                                });
                            }
                        }
                    }
                }
                let cont_corp = if src_cont.owner_id != char_id
                    && snap.corporations.contains_key(&src_cont.owner_id)
                {
                    src_cont.owner_id
                } else if eve_db::is_corp_hangar_flag(src_cont.flag)
                    && live_corp_id > 0
                    && orig_item.owner_id == live_corp_id
                {
                    live_corp_id
                } else {
                    0
                };
                let is_auth_space_storage = is_solar_system_id(&ctx.sde, src_cont.location_id)
                    && snap
                        .combat_crimewatch_state
                        .authorized_shipping_storage
                        .contains(&(src_cont.item_id, char_id));
                if cont_corp > 0 && cont_corp != live_corp_id {
                    if src_cont.type_id != 23 && !is_auth_space_storage && !session.has_gm_role() {
                        return Err(BridgeRpcError {
                            code: "CorpRoleDenied".into(),
                            message: format!(
                                "Character {char_id} is not in corporation {cont_corp} owning container {}",
                                src_cont.item_id
                            ),
                            client_error: None,
                        });
                    }
                } else if cont_corp > 0 && cont_corp == live_corp_id {
                    let (is_ceo, roles) = get_effective_corp_roles_at_location_in_snap_at(
                        snap,
                        cont_corp,
                        char_id,
                        Some(src_cont.location_id),
                        ctx.now_unix(),
                    );
                    let div_idx = eve_db::corp_division_from_flag(src_cont.flag).unwrap_or(0);
                    let req_container_take_role =
                        eve_db::corp_roles::ROLE_CONTAINER_CAN_TAKE[div_idx];
                    if !is_ceo
                        && (roles & (eve_db::corp_roles::ROLE_DIRECTOR | req_container_take_role)) == 0
                    {
                        return Err(BridgeRpcError {
                            code: "CorpRoleDenied".into(),
                            message: format!(
                                "Corporation container take role denied for division {}",
                                div_idx + 1
                            ),
                            client_error: None,
                        });
                    }
                }
            }
        }
    }
    let dest_is_core_item = ctx
        .sde
        .types
        .get(&orig_item.type_id)
        .is_some_and(|t| t.group_id == 4086 || t.category_id == 66);
    let dest_flag_u16 = flag as u16;
    let dest_is_deed_flag = dest_flag_u16 == 180
        || flag == InventoryFlag::StructureDeedBay
        || ((dest_flag_u16 == 172 || flag == InventoryFlag::StructureFuel) && dest_is_core_item);
    let dest_is_fuel_flag = dest_flag_u16 == 133
        || flag == InventoryFlag::SpecializedFuelBay
        || ((dest_flag_u16 == 172 || flag == InventoryFlag::StructureFuel) && !dest_is_core_item);
    validate_ship_only_bay_target_in_snap(ctx, snap, new_loc, dest_flag_u16)?;
    if let Some(st_dest) = snap.structures.get(&new_loc) {
        if st_dest.state == "Destroyed" {
            return Err(BridgeRpcError {
                code: "StructureDestroyed".into(),
                message: format!("Structure {new_loc} is destroyed"),
                client_error: None,
            });
        }
        if dest_is_deed_flag && !session.has_gm_role() {
            if st_dest.owner_corp_id != live_corp_id {
                return Err(BridgeRpcError {
                    code: "StructureOwnershipViolation".into(),
                    message: format!(
                        "Character {char_id} does not belong to structure owning corp {}",
                        st_dest.owner_corp_id
                    ),
                    client_error: None,
                });
            }
            use eve_db::corp_roles::{ROLE_DIRECTOR, ROLE_STATION_MANAGER};
            let (is_ceo, eff_roles) = get_effective_corp_roles_at_location_in_snap_at(
                snap,
                live_corp_id,
                char_id,
                Some(new_loc),
                ctx.now_unix(),
            );
            if !is_ceo && (eff_roles & (ROLE_DIRECTOR | ROLE_STATION_MANAGER)) == 0 {
                return Err(BridgeRpcError {
                    code: "CorpRoleDenied".into(),
                    message: "Installing a quantum core requires Director or Station Manager role"
                        .into(),
                    client_error: None,
                });
            }
        } else if dest_is_fuel_flag && !session.has_gm_role() {
            let is_player_corp = is_player_corporation(&ctx.sde, st_dest.owner_corp_id)
                || snap.corporations.contains_key(&st_dest.owner_corp_id);
            if is_player_corp && st_dest.owner_corp_id != live_corp_id {
                return Err(BridgeRpcError {
                    code: "StructureOwnershipViolation".into(),
                    message: format!(
                        "Character {char_id} does not belong to structure owning corp {}",
                        st_dest.owner_corp_id
                    ),
                    client_error: None,
                });
            }
            if is_player_corp
                && !crate::services::structure_acl_defense_rules::has_structure_fuel_bay_role(
                    snap,
                    session,
                    char_id,
                    live_corp_id,
                )
            {
                return Err(BridgeRpcError {
                    code: "CorpRoleDenied".into(),
                    message: "Accessing the structure fuel bay requires Director, Station Manager, or Fuel Technician role".into(),
                    client_error: None,
                });
            }
        } else if st_dest.owner_corp_id != live_corp_id
            && !session.has_gm_role()
            && !crate::services::station_structure::structure_upwell_ops::evaluate_character_structure_access(
                ctx, snap, new_loc, char_id,
            )
        {
            return Err(BridgeRpcError {
                code: "DestinationAccessDenied".into(),
                message: format!("Character {char_id} lacks structure access at {new_loc}"),
                client_error: None,
            });
        }
    } else if let Some(dest) = snap.items.get(&new_loc) {
        let dst_foreign_ship_opt = check_foreign_ship_bay_ancestor_chain_in_snap(
            ctx,
            snap,
            session,
            char_id,
            new_loc,
            flag as u16,
            supplied_pw,
            true,
        )?;
        let d_grp = ctx.sde.types.get(&dest.type_id).map(|t| t.group_id).unwrap_or(0);
        let d_cat = ctx.sde.types.get(&dest.type_id).map(|t| t.category_id).unwrap_or(0);
        if dest.owner_id != char_id && !session.has_gm_role() {
            if let Some(req_pw) = crate::services::fitting_containers_ships::container_password_snap(snap, dest.item_id, 1) {
                if !crate::services::fitting_containers_ships::is_container_unlocked_snap(snap, dest.item_id, char_id)
                    && supplied_pw != Some(req_pw.as_str())
                {
                    return Err(BridgeRpcError {
                        code: "ALSCPasswordRequired".into(),
                        message: format!(
                            "Password required to move items into container {}",
                            dest.item_id
                        ),
                        client_error: None,
                    });
                }
            }
            let in_space_container = is_solar_system_id(&ctx.sde, dest.location_id);
            let dest_owner_ok = session.has_gm_role()
                || dest.owner_id == char_id
                || dest.owner_id == 0
                || dest.type_id == 23
                || (live_corp_id > 0 && dest.owner_id == live_corp_id && d_cat != 6)
                || (crate::services::fitting_containers_ships::is_container_group(
                    d_grp,
                    dest.type_id,
                ) && (in_space_container || dst_foreign_ship_opt.is_some()))
                || d_grp == 186
                || (d_cat == 6
                    && matches!(flag as u16, 90 | 138 | 155)
                    && dst_foreign_ship_opt == Some(dest.item_id));
            if !dest_owner_ok {
                return Err(BridgeRpcError {
                    code: "DestinationAccessDenied".into(),
                    message: format!(
                        "Character {char_id} is not authorized to move items into {new_loc}"
                    ),
                    client_error: None,
                });
            }
        }
    }
    Ok(())
}

/// Helper checking if an item or location is reachable and colocated with the character.
pub(crate) fn is_inventory_location_colocated(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
    start_loc: i64,
) -> bool {
    is_inventory_location_colocated_impl(None, snap, session, ch, pre_balls, start_loc, true, false)
}

/// Strict SDE-aware variant of [`is_inventory_location_colocated`] for `invbroker.Add` / `MultiAdd`:
/// rejects bare system-root locations when `allow_system_root == false`, fails closed if positions
/// are missing, and checks edge-to-edge proximity (`<= 2_500m` ships/containers, `<= 5_000m` POS/structures).
pub(crate) fn is_inventory_location_colocated_with_sde(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
    start_loc: i64,
    allow_system_root: bool,
) -> bool {
    is_inventory_location_colocated_impl(
        Some(sde),
        snap,
        session,
        ch,
        pre_balls,
        start_loc,
        allow_system_root,
        false,
    )
}

/// Source-looting variant of [`is_inventory_location_colocated_with_sde`] for `MultiAdd` that also allows
/// in-space jetcans/wrecks (`type_id 23` or group `186 | 1247 | 1250`) inserted without a `Ball` when the
/// caller's ship is spawned in space, while still enforcing `<= 2_500m` whenever coordinates exist.
#[allow(clippy::too_many_arguments)]
pub(crate) fn is_inventory_source_location_colocated_with_sde(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
    start_loc: i64,
    allow_system_root: bool,
    allow_unpositioned_loot_can: bool,
) -> bool {
    is_inventory_location_colocated_impl(
        Some(sde),
        snap,
        session,
        ch,
        pre_balls,
        start_loc,
        allow_system_root,
        allow_unpositioned_loot_can,
    )
}

#[allow(clippy::too_many_arguments)]
fn is_inventory_location_colocated_impl(
    sde_opt: Option<&eve_sde::SdeRegistry>,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
    start_loc: i64,
    allow_system_root: bool,
    allow_unpositioned_loot_can: bool,
) -> bool {
    let ch_dock = if session.station_id.is_none()
        && session.structure_id.is_none()
        && session.solar_system_id.is_some()
    {
        0
    } else {
        ch.station_id.or(ch.structure_id).unwrap_or(0)
    };
    let ch_sys = if ch.solar_system_id > 0 {
        ch.solar_system_id as i64
    } else {
        session.solar_system_id.map(|s| s as i64).unwrap_or(0)
    };
    let caller_ship_id = session.ship_id.filter(|&id| id > 0).unwrap_or(ch.active_ship_id);
    let radius_for = |id: i64| -> f64 {
        pre_balls
            .get(&id)
            .map(|p| p.1)
            .filter(|&r| r > 0.0)
            .or_else(|| {
                sde_opt.and_then(|sde| {
                    snap.items
                        .get(&id)
                        .and_then(|it| sde.types.get(&it.type_id))
                        .map(|t| t.radius)
                        .or_else(|| {
                            snap.structures
                                .get(&id)
                                .and_then(|st| sde.types.get(&st.type_id))
                                .map(|t| t.radius)
                        })
                })
            })
            .unwrap_or(0.0)
            .max(0.0)
    };
    let caller_r = radius_for(caller_ship_id);
    let mut cur = start_loc;
    for _ in 0..8 {
        if ch_dock > 0 {
            if cur == ch_dock {
                return true;
            }
            let Some(node) = snap.items.get(&cur) else {
                return false;
            };
            cur = node.location_id;
        } else if ch_sys > 0 {
            if cur == ch_sys {
                return allow_system_root;
            }
            if let Some(st) = snap.structures.get(&cur) {
                if st.solar_system_id as i64 == ch_sys {
                    let caller_pos = pre_balls
                        .get(&caller_ship_id)
                        .map(|p| p.0)
                        .or_else(|| snap.item_positions.get(&caller_ship_id).copied().map(glam::DVec3::from));
                    let target_pos = pre_balls
                        .get(&cur)
                        .map(|p| p.0)
                        .or_else(|| snap.item_positions.get(&cur).copied().map(glam::DVec3::from))
                        .or(Some(glam::DVec3::from_array(st.position)));
                    let target_r = radius_for(cur);
                    return match (caller_pos, target_pos) {
                        (Some(s), Some(t)) => (s.distance(t) - caller_r - target_r).max(0.0) <= 5_000.0,
                        _ => false,
                    };
                }
            }
            let Some(node) = snap.items.get(&cur) else {
                return false;
            };
            if node.location_id == ch_sys {
                if cur == ch.active_ship_id || cur == caller_ship_id {
                    return true;
                }
                let caller_pos = pre_balls
                    .get(&caller_ship_id)
                    .map(|p| p.0)
                    .or_else(|| snap.item_positions.get(&caller_ship_id).copied().map(glam::DVec3::from));
                let target_pos = pre_balls
                    .get(&cur)
                    .map(|p| p.0)
                    .or_else(|| snap.item_positions.get(&cur).copied().map(glam::DVec3::from));
                let target_r = radius_for(cur);
                let node_type = sde_opt.and_then(|sde| sde.types.get(&node.type_id));
                let is_starbase_unit = node_type.is_some_and(|t| t.category_id == 22);
                let is_unanchored_loot_can = allow_unpositioned_loot_can
                    && (node.type_id == 23
                        || node_type.is_some_and(|t| matches!(t.group_id, 186 | 1247 | 1250)));
                let max_range = if is_starbase_unit { 5_000.0 } else { 2_500.0 };
                return match (caller_pos, target_pos) {
                    (Some(s), Some(t)) => (s.distance(t) - caller_r - target_r).max(0.0) <= max_range,
                    (Some(_), None) if is_unanchored_loot_can => true,
                    _ => false,
                };
            }
            cur = node.location_id;
        } else {
            return false;
        }
    }
    false
}

/// Upwell structure fuel bay & destination reachability authorization helper for `MultiAdd`.
#[allow(dead_code)]
pub(crate) fn validate_multiadd_destination(
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    char_id: i64,
    new_loc: i64,
    dest_is_struct_fuel: bool,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
) -> Result<(), BridgeRpcError> {
    validate_multiadd_destination_impl(
        None,
        snap,
        session,
        ch,
        char_id,
        new_loc,
        dest_is_struct_fuel,
        pre_balls,
    )
}

/// SDE-aware variant of [`validate_multiadd_destination`] rejecting bare system roots and using SDE radii.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_multiadd_destination_with_sde(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    char_id: i64,
    new_loc: i64,
    dest_is_struct_fuel: bool,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
) -> Result<(), BridgeRpcError> {
    validate_multiadd_destination_impl(
        Some(sde),
        snap,
        session,
        ch,
        char_id,
        new_loc,
        dest_is_struct_fuel,
        pre_balls,
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_multiadd_destination_impl(
    sde_opt: Option<&eve_sde::SdeRegistry>,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    ch: &eve_db::CharacterRecord,
    char_id: i64,
    new_loc: i64,
    dest_is_struct_fuel: bool,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
) -> Result<(), BridgeRpcError> {
    if !dest_is_struct_fuel {
        if let Some(st) = snap.structures.get(&new_loc) {
            if st.state == "Destroyed" {
                return Err(BridgeRpcError {
                    code: "StructureDestroyed".into(),
                    message: format!("Structure {new_loc} is destroyed"),
                    client_error: None,
                });
            }
            if st.owner_corp_id != ch.corporation_id
                && !crate::services::station_structure::structure_upwell_ops::evaluate_character_structure_access_in_snap(
                    snap, new_loc, char_id,
                )
            {
                return Err(BridgeRpcError {
                    code: "DestinationAccessDenied".into(),
                    message: format!("Character {char_id} lacks structure access at {new_loc}"),
                    client_error: None,
                });
            }
        }
        let ch_dock = if session.station_id.is_none()
            && session.structure_id.is_none()
            && session.solar_system_id.is_some()
        {
            0
        } else {
            ch.station_id.or(ch.structure_id).unwrap_or(0)
        };
        let dest_item_opt = snap.items.get(&new_loc);
        let colocated = if let Some(sde) = sde_opt {
            is_inventory_location_colocated_with_sde(
                sde, snap, session, ch, pre_balls, new_loc, false,
            )
        } else {
            is_inventory_location_colocated(snap, session, ch, pre_balls, new_loc)
        };
        let dst_reachable = colocated
            && (ch_dock == new_loc
                || dest_item_opt.is_some_and(|d| {
                    d.owner_id == char_id
                        || d.owner_id == 0
                        || d.type_id == 23
                        || (ch.corporation_id > 0 && d.owner_id == ch.corporation_id)
                }));
        if !dst_reachable {
            return Err(BridgeRpcError {
                code: "DestinationAccessDenied".into(),
                message: format!("Destination {new_loc} not reachable"),
                client_error: None,
            });
        }
    }
    Ok(())
}

/// Upwell structure fuel bay loading/unloading authorization helper for `MultiAdd`.
pub(crate) fn validate_multiadd_structure_fuel_transfers(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    item: &eve_db::InventoryItemRecord,
    new_loc: i64,
    dest_is_struct_fuel: bool,
    ch_dock: i64,
    ch_sys: i64,
    caller_ship_id: i64,
    pre_balls: &HashMap<i64, (glam::DVec3, f64)>,
) -> Result<bool, BridgeRpcError> {
    let is_struct_loc = snap.structures.contains_key(&item.location_id);
    let is_core_item = is_struct_loc && (
        ctx.sde.types.get(&item.type_id).is_some_and(|t| t.group_id == 4086 || t.category_id == 66)
            || snap.structures.get(&item.location_id)
                .and_then(|st| crate::services::station_structure::structure_lifecycle::structure_profile(ctx, st.type_id))
                .and_then(|p| p.core_type_id)
                .is_some_and(|c| c == item.type_id)
    );
    if is_struct_loc && (item.flag == InventoryFlag::StructureDeedBay || item.flag as u16 == 180 || ((item.flag == InventoryFlag::StructureFuel || item.flag as u16 == 172) && is_core_item)) {
        return Err(BridgeRpcError {
            code: "ItemLocked".into(),
            message: "Quantum core cannot be removed from structure deed bay".into(),
            client_error: None,
        });
    }
    let src_is_struct_fuel = is_struct_loc
        && !is_core_item
        && crate::services::structure_acl_defense_rules::is_structure_fuel_flag(item.flag);
    if src_is_struct_fuel {
        crate::services::structure_acl_defense_rules::validate_structure_fuel_bay_transfer(
            ctx, snap, session, char_id, item.location_id, item.type_id, false, ch_dock, ch_sys, caller_ship_id, pre_balls,
        )?;
    }
    if dest_is_struct_fuel {
        crate::services::structure_acl_defense_rules::validate_structure_fuel_bay_transfer(
            ctx, snap, session, char_id, new_loc, item.type_id, true, ch_dock, ch_sys, caller_ship_id, pre_balls,
        )?;
    }
    Ok(src_is_struct_fuel)
}

/// Resolves destination `locationID` for bound/unbound `invbroker.Add` and `invbroker.MultiAdd`.
///
/// Bound container/ship/structure handles (`GetInventoryFromId(dest_id)`) always receive
/// `args[1] = sourceLocationID` from the V24 client, so a bound ship/item/structure `object_id`
/// takes precedence unless the bound object is a top-level station/solar-system inventory manager
/// dispatching into a different container/ship passed in `args[1]`.
pub(crate) fn resolve_inv_target_location(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    src_loc_opt: Option<i64>,
    raw_flag_opt: Option<u16>,
    items_are_fittable_modules: bool,
) -> Option<i64> {
    let a1 = args.get(1).and_then(|a| a.as_i64()).filter(|&id| id > 0);
    let bid = bound_entry.map(|b| b.object_id).filter(|&id| id > 0);
    // When the caller passes `args[1] == sourceLocationID` on an unbound or station-bound
    // `invbroker` handle together with a ship-only flag (fitting slot, ship bay/cargo, or
    // `flagAutoFit` on fittable modules/rigs), `args[1]` is `sourceLocationID` from the
    // V24 client rather than a station destination, so redirect to `session.ship_id`.
    let a1_is_upwell_structure = a1.is_some_and(|a1_id| {
        ctx.db.with_snapshot(|snap| snap.structures.contains_key(&a1_id))
    });
    let target_is_ship_only_flag = matches!(
        raw_flag_opt,
        Some(
            5 | 11..=34
                | 87
                | 90
                | 92..=94
                | 125..=132
                | 134..=151
                | 155
                | 158
                | 177
                | 179
                | 181
                | 182
                | 185
        )
    ) || (raw_flag_opt == Some(133) && !a1_is_upwell_structure)
        || (items_are_fittable_modules && matches!(raw_flag_opt, Some(0) | None));
    let redirect_source_station_to_ship = |a1_opt: Option<i64>| -> Option<i64> {
        let a1_id = a1_opt?;
        if target_is_ship_only_flag
            && a1_opt == src_loc_opt
            && session.ship_id.is_some_and(|sid| sid != a1_id)
        {
            // Upwell structures own fitting/rig/fighter slots (`11..=34 | 92..=94 | 158`);
            // do not redirect Standup modules or structure weapon charges targeting `a1_id`
            // onto `session.ship_id`.
            let blocked_by_structure_slots = !items_are_fittable_modules
                && matches!(raw_flag_opt, Some(11..=34 | 92..=94 | 158))
                && ctx
                    .db
                    .with_snapshot(|snap| snap.structures.contains_key(&a1_id));
            let target_is_non_ship_container = ctx.db.with_snapshot(|snap| {
                snap.items.get(&a1_id).is_some_and(|it| {
                    ctx.sde
                        .types
                        .get(&it.type_id)
                        .map_or(true, |t| !matches!(t.category_id, 6 | 65))
                })
            });
            if blocked_by_structure_slots || target_is_non_ship_container {
                None
            } else {
                session.ship_id
            }
        } else {
            None
        }
    };
    let resolved = match (a1, bid) {
        (a1_opt, Some(bid_val)) => {
            let (bound_is_item, bound_is_struct) = ctx.db.with_snapshot(|snap| {
                (
                    snap.items.contains_key(&bid_val),
                    snap.structures.contains_key(&bid_val),
                )
            });
            let bound_is_live_sim_stub = bound_entry.is_some_and(|b| b.is_simulated_stub)
                && session.character_id.is_some_and(|char_id| {
                    is_live_simulated_ship_stub_for_session(ctx, session, char_id, bid_val)
                });
            if bound_is_item || bound_is_live_sim_stub {
                Some(bid_val)
            } else if bound_is_struct {
                if a1_opt == Some(bid_val)
                    && matches!(
                        raw_flag_opt,
                        Some(5 | 87 | 90 | 134..=151 | 155 | 177 | 179 | 181 | 182 | 185)
                    )
                {
                    redirect_source_station_to_ship(a1_opt).or(Some(bid_val))
                } else {
                    Some(bid_val)
                }
            } else if a1_opt.is_some() && a1_opt == src_loc_opt && a1_opt != Some(bid_val) {
                Some(bid_val)
            } else if let Some(ship_id) = redirect_source_station_to_ship(a1_opt) {
                Some(ship_id)
            } else {
                a1_opt.or(Some(bid_val))
            }
        }
        (a1_opt, None) => redirect_source_station_to_ship(a1_opt).or(a1_opt),
    };
    resolved
        .or(session.ship_id)
        .or(session.station_id)
        .or(session.structure_id)
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TradeSessionState {
    pub trade_id: i64,
    pub station_id: i64,
    pub char_a: i64,
    pub char_b: i64,
    pub items_a: Vec<(i64, i32)>,
    pub items_b: Vec<(i64, i32)>,
    pub money_a_cents: i64,
    pub money_b_cents: i64,
    pub accept_a: bool,
    pub accept_b: bool,
    pub completed: bool,
    pub cancelled: bool,
}

pub(crate) fn trade_note_id(trade_id: i64) -> i64 {
    -(7_300_000_000_000_i64.saturating_add(trade_id.abs()))
}

pub(super) fn save_json_note<T: serde::Serialize>(
    snap: &mut eve_db::WorldStateSnapshot,
    note_id: i64,
    owner_tag: i64,
    item_id: i64,
    label: String,
    val: &T,
    now_unix: u64,
) {
    if let Ok(note) = serde_json::to_string(val) {
        snap.owner_notes.insert(
            note_id,
            eve_db::OwnerNoteRecord {
                note_id,
                character_id: owner_tag,
                item_id,
                label,
                note,
                timestamp_unix: now_unix,
            },
        );
    }
}

/// Checks whether `target_char_id` has blocked `sender_char_id` across all authoritative
/// contact-block stores on `ServerContext` (ESI runtime contacts, in-memory social blocklist,
/// and persisted DB contacts), avoiding an upward module dependency.
fn is_contact_blocked_by(ctx: &ServerContext, target_char_id: i64, sender_char_id: i64) -> bool {
    let esi_blocked = ctx
        .esi_state
        .char_contacts
        .read()
        .ok()
        .and_then(|map| map.get(&target_char_id).cloned())
        .and_then(|list| list.into_iter().find(|c| c.contact_id == sender_char_id))
        .is_some_and(|c| c.is_blocked);
    if esi_blocked {
        return true;
    }
    let social_blocked = ctx
        .social_extras
        .lock()
        .ok()
        .and_then(|s| s.blocked.get(&target_char_id).map(|b| b.contains(&sender_char_id)))
        .unwrap_or(false);
    if social_blocked {
        return true;
    }
    ctx.db.with_snapshot(|snap| {
        snap.char_contacts
            .get(&target_char_id)
            .is_some_and(|list| list.iter().any(|c| c.contact_id == sender_char_id && c.is_blocked))
    })
}

/// Starts a direct station trade with the partner character and returns the initiator's
/// verified bound sub-object ID for `trademgr`.
pub fn initiate_trade_session(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<u64, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(station_id) = session.station_id.or(session.structure_id) else {
        return Err(BridgeRpcError::new(
            "NotDockedAtStation",
            "Character must be docked to initiate a direct trade",
        ));
    };
    let Some(partner_id) = crate::router::RpcArgs::positional(args)
        .get_raw(0, "")
        .and_then(|a| a.as_i64())
    else {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "InitiateTrade requires target charID",
        ));
    };
    if partner_id == char_id {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "Cannot trade with yourself",
        ));
    }
    if is_contact_blocked_by(ctx, partner_id, char_id)
        || is_contact_blocked_by(ctx, char_id, partner_id)
    {
        return Err(BridgeRpcError::new(
            "ContactBlocked",
            "Direct trade blocked by character contact settings",
        ));
    }
    let partner_uid = ctx.db.with_snapshot(|snap| {
        snap.characters
            .get(&partner_id)
            .map(|p| p.user_id)
            .ok_or_else(|| BridgeRpcError::new("CharacterNotFound", "Trade partner not found"))
    })?;
    if !ctx.is_character_online(partner_id, partner_uid) {
        return Err(BridgeRpcError::new(
            "PartnerNotOnline",
            "Trade partner is not currently online",
        ));
    }
    let now = ctx.now_unix();
    let trade_id = ctx.db.try_with_mut_snapshot(|snap| {
        let partner = snap
            .characters
            .get(&partner_id)
            .ok_or_else(|| BridgeRpcError::new("CharacterNotFound", "Trade partner not found"))?;
        if partner.station_id.or(partner.structure_id) != Some(station_id) {
            return Err(BridgeRpcError::new(
                "PartnerNotInStation",
                "Trade partner must be docked at the same station or structure",
            ));
        }
        let mut stale_nids = Vec::new();
        for (&nid, note) in &snap.owner_notes {
            if note.character_id != -73 {
                continue;
            }
            if let Ok(tr) = serde_json::from_str::<TradeSessionState>(&note.note) {
                if tr.completed || tr.cancelled {
                    stale_nids.push(nid);
                } else if tr.char_a == char_id
                    || tr.char_b == char_id
                    || tr.char_a == partner_id
                    || tr.char_b == partner_id
                {
                    return Err(BridgeRpcError::new(
                        "TradeAlreadyActive",
                        "Character or partner already has an active direct trade session",
                    ));
                }
            }
        }
        for nid in stale_nids {
            snap.owner_notes.remove(&nid);
        }
        snap.next_entity_id += 1;
        let trade_id = snap.next_entity_id;
        let state = TradeSessionState {
            trade_id,
            station_id,
            char_a: char_id,
            char_b: partner_id,
            items_a: Vec::new(),
            items_b: Vec::new(),
            money_a_cents: 0,
            money_b_cents: 0,
            accept_a: false,
            accept_b: false,
            completed: false,
            cancelled: false,
        };
        save_json_note(
            snap,
            trade_note_id(trade_id),
            -73,
            trade_id,
            format!("trade:{trade_id}"),
            &state,
            now,
        );
        Ok(trade_id)
    })?;
    let bid_a = match ctx.bind_verified_sub_object(session, "trademgr", trade_id) {
        Ok(bid) => bid,
        Err(e) => {
            let _ = ctx.db.with_mut_snapshot(|snap| {
                snap.owner_notes.remove(&trade_note_id(trade_id));
            });
            return Err(e);
        }
    };
    let (_, partner_wire_rep) =
        match ctx.bind_sub_object_for_notification(partner_id, None, "trademgr", trade_id) {
            Ok(bound) => bound,
            Err(e) => {
                ctx.release_bound_objects_for_object("trademgr", trade_id);
                let _ = ctx.db.with_mut_snapshot(|snap| {
                    snap.owner_notes.remove(&trade_note_id(trade_id));
                });
                return Err(e);
            }
        };
    // Per V24 `PVPTradeService.StartTradeSession`, the initiator receives `tradeSession` as the
    // `InitiateTrade` CallRsp return value; only the partner receives `OnTradeInitiate`.
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(partner_id),
        crate::router::notify_registry::OnTradeInitiate {
            char_id,
            trade_session: partner_wire_rep,
            trade_items: PyRep::List(vec![]),
        },
    );
    Ok(bid_a)
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("trademgr", "InitiateTrade", RpcDispatchHandler::BoundSync(handle)),
    // rpc-lint: allow devtools svc_dgmattr.pyj AttributeInspector remote call
    rpc_entry("i2", "IsPrimed", RpcDispatchHandler::BoundSync(handle)),
    // rpc-lint: allow devtools svc_dgmattr.pyj AttributeInspector remote call
    rpc_entry("i2", "GetItem", RpcDispatchHandler::BoundSync(handle)),
    rpc_entry("invbroker", "GetInventoryFromId", RpcDispatchHandler::BoundSync(handle)),
    rpc_entry("invbroker", "GetInventory", RpcDispatchHandler::BoundSync(handle)),
    rpc_entry("invbroker", "GetSelfInvItem", RpcDispatchHandler::BoundSync(handle)),
    rpc_entry("invbroker", "GetAvailableTurretSlots", RpcDispatchHandler::BoundSync(handle)),
];

#[cfg(test)]
#[path = "inventory_bound_tests.rs"]
mod inventory_bound_tests;

