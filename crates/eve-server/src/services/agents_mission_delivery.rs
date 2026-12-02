//! Mission item delivery verification and consumption helpers (`#389` / `R6-T3-06`).

use eve_proto::BridgeRpcError;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldStateSnapshot};

fn mission_delivery_consume_opts(
    char_id: i64,
    active_ship_id: Option<i64>,
    require_packaged: bool,
) -> eve_db::ConsumeExactOptions {
    eve_db::ConsumeExactOptions {
        reject_blueprint_copy: true,
        reject_singleton: require_packaged,
        active_ship_id,
        ..eve_db::ConsumeExactOptions::for_owner_exact(
            Some(char_id),
            char_id,
            eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
        )
    }
}

/// Evaluates whether `item` passes consumption safety checks (ownership, positive quantity,
/// lock/impound/War-HQ/structure-controller/boarded-ship/structure-ACL, fitted-slot, packaged-singleton
/// when required, and non-empty container guards), is not courier-tagged, and sits in an eligible
/// delivery location:
/// - `Hangar` at the exact `agent_station_id` (when the agent has a station; never an arbitrary
///   hangar when `agent_station_id` is `None`), or
/// - active ship `Cargo` / `SpecializedOreHold` when `allow_ship_cargo_delivery` is true
///   (mining / R&D turn-in missions) or the agent operates in space (`agent_station_id.is_none()`).
fn is_eligible_mission_delivery_item(
    snap: &WorldStateSnapshot,
    delivery_opts: &eve_db::ConsumeExactOptions,
    req_tid: u32,
    allow_ship_cargo_delivery: bool,
    agent_station_id: Option<i64>,
    item: &InventoryItemRecord,
) -> bool {
    item.type_id == req_tid
        && snap.validate_item_for_consumption(item, delivery_opts).is_ok()
        && !snap
            .item_custom_names
            .get(&item.item_id)
            .is_some_and(|n| n.starts_with("courier_cargo:"))
        && ((item.flag == InventoryFlag::Hangar
            && agent_station_id.is_some_and(|st_id| item.location_id == st_id))
            || ((allow_ship_cargo_delivery || agent_station_id.is_none())
                && delivery_opts.active_ship_id == Some(item.location_id)
                && matches!(
                    item.flag,
                    InventoryFlag::SpecializedOreHold | InventoryFlag::Cargo
                )))
}

/// Counts unlocked, non-fitted, non-courier-tagged delivery items eligible for mission turn-in.
pub(crate) fn count_eligible_mission_delivery_items(
    snap: &WorldStateSnapshot,
    char_id: i64,
    req_tid: u32,
    allow_ship_cargo_delivery: bool,
    agent_station_id: Option<i64>,
    active_ship_id: Option<i64>,
    require_packaged: bool,
) -> i64 {
    let delivery_opts = mission_delivery_consume_opts(char_id, active_ship_id, require_packaged);
    snap.items
        .values()
        .filter(|it| {
            is_eligible_mission_delivery_item(
                snap,
                &delivery_opts,
                req_tid,
                allow_ship_cargo_delivery,
                agent_station_id,
                it,
            )
        })
        .map(|it| i64::from(it.quantity))
        .sum()
}

/// Evaluates whether `item` is valid mission-tagged courier cargo held in active ship `Cargo`
/// or `dest_station` `Hangar` and unlocked/unimpounded.
#[allow(clippy::too_many_arguments)]
fn is_valid_courier_delivery_item(
    snap: &WorldStateSnapshot,
    char_id: i64,
    req_tid: u32,
    courier_tag: &str,
    active_ship_id: Option<i64>,
    dest_station: i64,
    granted_courier_item_id: Option<i64>,
    item: &InventoryItemRecord,
) -> bool {
    item.owner_id == char_id
        && item.type_id == req_tid
        && item.quantity > 0
        && ((active_ship_id == Some(item.location_id) && item.flag == InventoryFlag::Cargo)
            || (item.location_id == dest_station && item.flag == InventoryFlag::Hangar))
        && snap
            .item_custom_names
            .get(&item.item_id)
            .is_some_and(|s| s.as_str() == courier_tag)
        && granted_courier_item_id.is_some_and(|gid| item.item_id >= gid)
        && !snap.is_item_or_ancestor_locked_or_impounded(item.item_id)
}

/// Counts unlocked, unimpounded, mission-tagged courier cargo items in active ship `Cargo`
/// or `dest_station` `Hangar` using `i64` summation.
#[allow(clippy::too_many_arguments)]
pub(crate) fn count_eligible_courier_delivery_items(
    snap: &WorldStateSnapshot,
    char_id: i64,
    mission_id: u32,
    req_tid: u32,
    active_ship_id: Option<i64>,
    dest_station: i64,
    granted_courier_item_id: Option<i64>,
) -> i64 {
    let courier_tag = format!("courier_cargo:{char_id}:{mission_id}");
    snap.items
        .items_owned_by(char_id)
        .filter(|it| {
            is_valid_courier_delivery_item(
                snap,
                char_id,
                req_tid,
                &courier_tag,
                active_ship_id,
                dest_station,
                granted_courier_item_id,
                it,
            )
        })
        .map(|it| i64::from(it.quantity))
        .sum()
}

/// Verifies and consumes mission completion delivery items.
///
/// For courier missions, only items created for the specific courier mission
/// (`courier_cargo:{char_id}:{mission_id}`) at the destination station are valid.
/// For non-courier item-delivery / trade / mining / heraldry missions, contract-locked items,
/// industry-job-locked items, and borrowed courier mission items (`courier_cargo:*`)
/// are strictly excluded from eligibility and consumption. When `require_packaged` is true
/// (Paragon Heraldry ship delivery), assembled/fitted/boarded singletons are rejected.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_and_consume_mission_delivery_items(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    mission_id: u32,
    req_tid: u32,
    req_units: i32,
    is_courier: bool,
    allow_ship_cargo_delivery: bool,
    current_station: Option<i64>,
    agent_station_id: Option<i64>,
    active_ship_id: Option<i64>,
    destination_station_id: Option<i64>,
    granted_courier_item_id: Option<i64>,
    require_packaged: bool,
) -> Result<(), BridgeRpcError> {
    if is_courier {
        let dest_station = destination_station_id.ok_or_else(|| BridgeRpcError {
            code: "MissingDestinationStation".into(),
            message: format!("Courier mission {mission_id} has no valid destination station"),
            client_error: None,
        })?;
        if current_station != Some(dest_station) {
            return Err(BridgeRpcError {
                code: "CourierNotAtDestinationStation".into(),
                message: format!(
                    "Courier mission {mission_id} requires delivery to destination station {dest_station}, character is currently docked at {current_station:?}"
                ),
                client_error: None,
            });
        }
        let found_qty = count_eligible_courier_delivery_items(
            snap,
            char_id,
            mission_id,
            req_tid,
            active_ship_id,
            dest_station,
            granted_courier_item_id,
        );
        if found_qty < i64::from(req_units.max(1)) {
            return Err(BridgeRpcError {
                code: "MissionIncomplete".into(),
                message: format!(
                    "Courier mission {mission_id} requires delivering {req_units} units of type {req_tid} from ship cargo at destination station, character only has {found_qty}"
                ),
                client_error: None,
            });
        }
        let courier_tag = format!("courier_cargo:{char_id}:{mission_id}");
        let mut rem = req_units;
        let mut matching_ids: Vec<i64> = snap
            .items
            .items_owned_by(char_id)
            .filter(|it| {
                is_valid_courier_delivery_item(
                    snap,
                    char_id,
                    req_tid,
                    &courier_tag,
                    active_ship_id,
                    dest_station,
                    granted_courier_item_id,
                    it,
                )
            })
            .map(|it| it.item_id)
            .collect();
        matching_ids.sort_unstable();
        for iid in matching_ids {
            if rem <= 0 {
                break;
            }
            let Some(avail) = snap.items.get(&iid).map(|it| it.quantity) else {
                continue;
            };
            let take = avail.min(rem);
            if take <= 0 {
                continue;
            }
            let opts = eve_db::ConsumeExactOptions {
                allow_courier_cargo: true,
                ..eve_db::ConsumeExactOptions::for_owner_exact(
                    Some(char_id),
                    char_id,
                    eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
                )
            };
            snap.consume_exact_item_quantity(iid, take, opts)
                .map_err(|e| BridgeRpcError {
                    code: "InventoryError".into(),
                    message: e.to_string(),
                    client_error: None,
                })?;
            rem -= take;
        }
        return Ok(());
    }

    if let Some(ast_id) = agent_station_id {
        if current_station != Some(ast_id) {
            return Err(BridgeRpcError {
                code: "MissionIncomplete".into(),
                message: format!(
                    "Mission {mission_id} delivery requires character to be docked at agent station {ast_id}, currently at {current_station:?}"
                ),
                client_error: None,
            });
        }
    }

    let found_qty = count_eligible_mission_delivery_items(
        snap,
        char_id,
        req_tid,
        allow_ship_cargo_delivery,
        agent_station_id,
        active_ship_id,
        require_packaged,
    );
    if found_qty < i64::from(req_units) {
        return Err(BridgeRpcError {
            code: "MissionIncomplete".into(),
            message: format!(
                "Mission {mission_id} requires delivering {req_units} units of type {req_tid} at agent station, character only has {found_qty}"
            ),
            client_error: None,
        });
    }

    let mut rem = req_units;
    let delivery_opts = mission_delivery_consume_opts(char_id, active_ship_id, require_packaged);
    let mut matching_ids: Vec<i64> = snap
        .items
        .values()
        .filter(|it| {
            is_eligible_mission_delivery_item(
                snap,
                &delivery_opts,
                req_tid,
                allow_ship_cargo_delivery,
                agent_station_id,
                it,
            )
        })
        .map(|it| it.item_id)
        .collect();
    matching_ids.sort_unstable();
    for iid in matching_ids {
        if rem <= 0 {
            break;
        }
        let Some(avail) = snap.items.get(&iid).map(|it| it.quantity) else {
            continue;
        };
        let take = rem.min(avail);
        if take > 0 && snap.consume_exact_item_quantity(iid, take, delivery_opts).is_ok() {
            rem -= take;
        }
    }
    if rem > 0 {
        return Err(BridgeRpcError {
            code: "MissionIncomplete".into(),
            message: format!(
                "Mission {mission_id} delivery failed to consume {rem} remaining units of type {req_tid}"
            ),
            client_error: None,
        });
    }
    Ok(())
}

#[cfg(test)]
#[path = "agents_mission_delivery_cov_unit_tests.rs"]
mod agents_mission_delivery_cov_unit_tests;

