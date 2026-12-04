//! `fitting_saved_multifit` — `insuranceSvc`, `dynamicItemService`, `repackagingSvc`, `ship`, `repairSvc`, & `invbroker.SetLabel`.

#![forbid(unsafe_code)]

use super::{abyssal_attribute_roll, fitting_containers_ships};
use crate::router::{BoundObjectEntry, ServerContext};
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{attr_ids, AttributeId, TypeId};
use std::collections::HashMap;

#[path = "fitting_insurance_repair.rs"]
mod fitting_insurance_repair;

#[inline]
fn rpc_err(code: &str, msg: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError { code: code.into(), message: msg.into(), client_error: None }
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

/// Economy runtime hook port inverted from `economy` (`quasar_economy_planetary_industry`) into
/// `world-sim` (`fitting_saved_multifit`) via [`register_repair_service_economy_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct RepairServiceEconomyHooks {
    pub handle_repair_get_quotes:
        fn(&ServerContext, &SessionState, &[PyRep]) -> Result<PyRep, BridgeRpcError>,
    pub handle_repair_items_in_location: for<'a> fn(
        &'a ServerContext,
        &'a SessionState,
        bool,
        &'a [PyRep],
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PyRep, BridgeRpcError>> + Send + 'a>,
    >,
}

/// Registers `repairSvc` economy hooks onto `sde` during `ServerContext` initialization.
pub fn register_repair_service_economy_hooks(
    sde: &eve_sde::SdeRegistry,
    hooks: RepairServiceEconomyHooks,
) {
    sde.set_runtime_hook(hooks);
}

fn try_repair_service_economy_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<std::sync::Arc<RepairServiceEconomyHooks>> {
    sde.get_runtime_hook::<RepairServiceEconomyHooks>()
}

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_ships_and_services(
        ctx,
        session,
        bound_entry,
        service,
        method,
        args,
        kwargs,
    ))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("insuranceSvc", "InsureShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("insuranceSvc", "GetInsurancePrice", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("insuranceSvc", "GetContractForShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("insuranceSvc", "UnInsureShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("insuranceSvc", "GetContracts", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("insuranceSvc", "GetInsurancePrices", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dynamicItemService", "CreateDynamicItem", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dynamicItemSvc", "CreateDynamicItem", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dynamicItemService", "GetDynamicItemInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repackagingSvc", "RepackageItems", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "AssembleShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repairSvc", "GetRepairQuotes", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repairSvc", "RepairItems", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repairSvc", "RepairItemsInStation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repairSvc", "RepairItemsInStructure", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repairSvc", "RepairAll", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "SetLabel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

pub(crate) async fn handle_ships_and_services(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("insuranceSvc", "InsureShip") => {
            Some(fitting_insurance_repair::handle_insure_ship(
                ctx, session, args, kwargs,
            ))
        }

        ("insuranceSvc", "GetInsurancePrice") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(arg_id) = args.first().and_then(|a| a.as_i64()).or(session.ship_id) else {
                return Some(Err(rpc_err("NoActiveShip", "GetInsurancePrice requires shipID/typeID argument or active ship in session")));
            };
            let (corp_id, item_check) = ctx.db.with_snapshot(|snap| {
                let corp_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .filter(|&cid| cid > 0)
                    .unwrap_or(0);
                (corp_id, snap.items.get(&arg_id).map(|i| (i.owner_id, i.type_id)))
            });
            let type_id = match item_check {
                Some((owner, tid)) => {
                    if owner != char_id && !(corp_id > 0 && owner == corp_id) {
                        return Some(Err(rpc_err("OwnershipViolation", format!("Ship {arg_id} is not owned by caller"))));
                    }
                    tid
                }
                None => {
                    let tid = if arg_id > 0 { arg_id as u32 } else { 0 };
                    let is_ship_type = ctx.sde.types.get(&tid).is_some_and(|t| t.published && t.category_id == 6);
                    if is_ship_type {
                        tid
                    } else {
                        return Some(Err(rpc_err("ShipNotFound", format!("Ship/type {arg_id} not found"))));
                    }
                }
            };
            let ref_val = compute_ship_insurance_reference_value_for_ctx(ctx, type_id);
            Some(Ok(PyRep::Real(ref_val)))
        }

        ("insuranceSvc", "GetContractForShip") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ship_id) = args.first().and_then(|a| a.as_i64()).or(session.ship_id) else {
                return Some(Err(rpc_err("NoActiveShip", "GetContractForShip requires shipID argument or active ship in session")));
            };
            let (corp_id, item_info) = ctx.db.with_snapshot(|snap| {
                let corp_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .filter(|&cid| cid > 0)
                    .unwrap_or(0);
                let item = snap
                    .items
                    .get(&ship_id)
                    .map(|i| (i.owner_id, i.type_id, i.insured_payout_isk));
                (corp_id, item)
            });
            let Some((owner_id, _type_id, current_payout)) = item_info else {
                return Some(Err(rpc_err("ShipNotFound", format!("Ship {ship_id} not found"))));
            };
            let is_corp_owner = corp_id > 0 && owner_id == corp_id;
            if owner_id != char_id && !is_corp_owner {
                return Some(Err(rpc_err("OwnershipViolation", format!("Ship {ship_id} is not owned by character {char_id}"))));
            }
            if current_payout <= 0.0 {
                return Some(Ok(PyRep::None));
            }
            crate::services::combat_crimewatch::combat_wrecks_killmails::sync_ship_insurance_contracts(ctx, owner_id);
            let contract = ctx
                .db
                .with_snapshot(|snap| snap.insurance_contracts.get(&ship_id).cloned());
            let now_unix = ctx.now_unix();
            if let Some(c) = contract {
                if c.end_unix > now_unix {
                    return Some(Ok(PyRep::keyval([
                        ("shipID", PyRep::Integer(c.ship_id)),
                        ("shipTypeID", PyRep::Integer(c.ship_type_id as i64)),
                        ("ownerID", PyRep::Integer(c.owner_id)),
                        ("level", PyRep::String(c.level_name.clone())),
                        ("levelName", PyRep::String(c.level_name.clone())),
                        ("fraction", PyRep::Real(c.level_fraction)),
                        ("costISK", PyRep::Real(c.cost_isk)),
                        ("payoutISK", PyRep::Real(c.payout_isk)),
                        ("startDate", PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(c.start_unix))),
                        ("endDate", PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(c.end_unix))),
                    ])));
                }
            }
            Some(Ok(PyRep::None))
        }

        ("insuranceSvc", "UnInsureShip") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ship_id) = args.first().and_then(|a| a.as_i64()).or(session.ship_id) else {
                return Some(Err(rpc_err("NoActiveShip", "UnInsureShip requires shipID argument or active ship")));
            };
            let owns_ship = ctx.db.with_snapshot(|snap| {
                snap.items.get(&ship_id).is_some_and(|it| it.owner_id == char_id)
                    || snap
                        .insurance_contracts
                        .get(&ship_id)
                        .is_some_and(|c| c.owner_id == char_id)
            });
            if !owns_ship {
                return Some(Err(rpc_err("OwnershipViolation", format!("Ship {ship_id} is not owned by character {char_id}"))));
            }
            crate::services::combat_crimewatch::combat_wrecks_killmails::sync_ship_insurance_contracts(ctx, char_id);
            let voided = crate::services::combat_crimewatch::combat_wrecks_killmails::void_ship_insurance_contract(ctx, ship_id);
            Some(Ok(PyRep::keyval([
                ("shipID", PyRep::Integer(ship_id)),
                ("voided", PyRep::Bool(voided)),
            ])))
        }

        ("insuranceSvc", "GetContracts") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let is_corp = match args.first() {
                None | Some(PyRep::None) => false,
                Some(PyRep::Bool(b)) => *b,
                Some(PyRep::Integer(0)) => false,
                Some(PyRep::Integer(1)) => true,
                _ => return Some(Err(rpc_err("InvalidArgument", "Expected boolean or 0/1 for 'isCorp' (arg[0])"))),
            };
            let owner = if is_corp {
                let (corp_id, has_privs) = ctx.db.with_snapshot(|snap| {
                    let corp_id = snap
                        .characters
                        .get(&char_id)
                        .map(|c| c.corporation_id)
                        .filter(|&cid| cid > 0)
                        .unwrap_or(0);
                    if corp_id <= 0 {
                        return (0, false);
                    }
                    let (is_ceo, roles) = snap.effective_corp_roles_at_db(
                        corp_id,
                        char_id,
                        None,
                        ctx.now_unix(),
                    );
                    let ok = is_ceo
                        || eve_db::corp_roles::has_role(roles, eve_db::corp_roles::ROLE_DIRECTOR)
                        || eve_db::corp_roles::has_role(roles, eve_db::corp_roles::ROLE_ACCOUNTANT)
                        || eve_db::corp_roles::has_role(roles, eve_db::corp_roles::ROLE_JUNIOR_ACCOUNTANT);
                    (corp_id, ok)
                });
                if corp_id <= 0 {
                    return Some(Err(BridgeRpcError {
                        code: "CorpRoleDenied".into(),
                        message: "Character does not belong to a corporation".into(),
                        client_error: None,
                    }));
                }
                if !has_privs {
                    return Some(Err(BridgeRpcError {
                        code: "CorpRoleDenied".into(),
                        message: "Director or accountant role required to view corporation insurance contracts".into(),
                        client_error: None,
                    }));
                }
                corp_id
            } else {
                char_id
            };
            crate::services::combat_crimewatch::combat_wrecks_killmails::sync_ship_insurance_contracts(ctx, owner);
            let rows = ctx.db.with_snapshot(|snap| {
                snap.insurance_contracts
                    .values()
                    .filter(|c| c.owner_id == owner)
                    .map(|c| {
                        PyRep::keyval([
                            ("shipID", PyRep::Integer(c.ship_id)),
                            ("shipTypeID", PyRep::Integer(c.ship_type_id as i64)),
                            ("ownerID", PyRep::Integer(c.owner_id)),
                            ("fraction", PyRep::Real(c.level_fraction)),
                            ("costISK", PyRep::Real(c.cost_isk)),
                            ("payoutISK", PyRep::Real(c.payout_isk)),
                            ("startDate", PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(c.start_unix))),
                            ("endDate", PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(c.end_unix))),
                        ])
                    })
                    .collect::<Vec<_>>()
            });
            Some(Ok(PyRep::List(rows)))
        }

        ("insuranceSvc", "GetInsurancePrices") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Some(dock_id) = session.station_id.or(session.structure_id) {
                if dock_id < 1_000_000_000_000
                    && !crate::services::station_structure::npc_station_offers_service(&ctx.sde, dock_id, 21)
                {
                    return Some(Err(BridgeRpcError {
                        code: "StationServiceUnavailable".into(),
                        message: format!("Station {dock_id} does not offer insurance"),
                        client_error: None,
                    }));
                }
            }
            let mut ship_type_ids: Vec<TypeId> = match args.first() {
                Some(PyRep::List(items)) | Some(PyRep::Tuple(items)) => items
                    .iter()
                    .filter_map(|v| v.as_i64().map(|id| id as TypeId))
                    .collect(),
                Some(PyRep::Integer(id)) => vec![*id as TypeId],
                _ => Vec::new(),
            };
            if ship_type_ids.is_empty() {
                let owned_types = ctx.db.with_snapshot(|snap| {
                    snap.items
                        .values()
                        .filter(|i| i.owner_id == char_id && i.singleton)
                        .map(|i| i.type_id)
                        .collect::<Vec<_>>()
                });
                if !owned_types.is_empty() {
                    ship_type_ids = owned_types;
                } else if let Some(active_ship_id) = session.ship_id {
                    if let Some(t) = ctx.db.with_snapshot(|snap| snap.items.get(&active_ship_id).map(|i| i.type_id)) {
                        ship_type_ids.push(t);
                    }
                }
            }
            if ship_type_ids.is_empty() {
                let mut types: Vec<_> = ctx
                    .sde
                    .types
                    .values()
                    .filter(|t| t.category_id == 6 && t.published && t.base_price > 0.0)
                    .map(|t| t.type_id)
                    .collect();
                types.sort();
                ship_type_ids = types.into_iter().take(50).collect();
            }

            // V24 `InsuranceSvc.PrimeInsurancePrices` calls `self.insurancePrice.update(pricesByTypeIDs)`,
            // expecting `{typeID: referencePrice}` matching `GetInsurancePrice(typeID)`.
            let mut seen_types = std::collections::HashSet::new();
            ship_type_ids.retain(|tid| seen_types.insert(*tid));
            let live_prices = ctx
                .db
                .with_snapshot(|snap| collect_live_market_adjusted_prices_with_sde(&ctx.sde, snap));
            let entries: Vec<(PyRep, PyRep)> = ship_type_ids
                .into_iter()
                .filter_map(|type_id| {
                    let ref_val = compute_ship_insurance_reference_value_with_prices(
                        &ctx.sde,
                        &live_prices,
                        type_id,
                    );
                    if ref_val <= 0.0 {
                        return None;
                    }
                    Some((PyRep::Integer(type_id as i64), PyRep::Real(ref_val)))
                })
                .collect();

            Some(Ok(PyRep::Dict(entries)))
        }

        ("dynamicItemService", "CreateDynamicItem") | ("dynamicItemSvc", "CreateDynamicItem") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(raw_muta) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidMutaplasmid".into(),
                    message: "CreateDynamicItem requires mutaplasmid typeID".into(),
                    client_error: None,
                }));
            };
            let mutaplasmid_type_id = if let Some(it) = ctx.db.with_snapshot(|s| s.items.get(&raw_muta).cloned()) {
                it.type_id
            } else {
                raw_muta as TypeId
            };
            let Some(target_item_id) = args.get(1).and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "TargetItemNotFound".into(),
                    message: "CreateDynamicItem requires target itemID".into(),
                    client_error: None,
                }));
            };

            let Some(muta_def) = ctx.sde.dynamic_item_attributes.get(&mutaplasmid_type_id) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidMutaplasmid".into(),
                    message: format!("Unknown mutaplasmid type {mutaplasmid_type_id}"),
                    client_error: None,
                }));
            };

            let current_dock = session.station_id.or(session.structure_id);
            let current_ship = session.ship_id;

            let res = ctx.db.try_with_mut_snapshot(|snap| {
                // Verify target item exists, belongs to char_id, is unlocked & reachable, and has an applicable type_id
                let Some(target_item) = snap.items.get(&target_item_id).cloned() else {
                    return Err(BridgeRpcError {
                        code: "TargetItemNotFound".into(),
                        message: format!("Target item {target_item_id} not found"),
                        client_error: None,
                    });
                };
                if target_item.owner_id != char_id || target_item.quantity <= 0 {
                    return Err(BridgeRpcError {
                        code: "OwnershipViolation".into(),
                        message: format!(
                            "Target item {target_item_id} is not owned by character {char_id}"
                        ),
                        client_error: None,
                    });
                }
                let active_ship_colocated = current_ship
                    .map(|sid| snap.is_ship_colocated_with_character(char_id, sid, current_dock))
                    .unwrap_or(false);
                let is_fitted_slot =
                    crate::domain::fitting::is_ship_fitting_slot_flag(target_item.flag)
                        || matches!(
                            target_item.flag,
                            InventoryFlag::DroneBay | InventoryFlag::FighterBay
                        );
                if is_fitted_slot {
                    return Err(BridgeRpcError {
                        code: "CannotMutateFittedItem".into(),
                        message: format!(
                            "Target item {target_item_id} is currently fitted in slot {:?} and must be unfitted to Cargo or Hangar before mutating",
                            target_item.flag
                        ),
                        client_error: None,
                    });
                }
                let target_reachable = (current_dock.is_some()
                    && Some(target_item.location_id) == current_dock
                    && target_item.flag == InventoryFlag::Hangar)
                    || (active_ship_colocated
                        && Some(target_item.location_id) == current_ship
                        && target_item.flag != InventoryFlag::Locked);
                if target_item.flag == InventoryFlag::Locked
                    || !target_reachable
                    || snap.is_item_or_ancestor_locked_or_impounded(target_item_id)
                {
                    return Err(BridgeRpcError {
                        code: "TargetItemLockedOrUnreachable".into(),
                        message: format!(
                            "Target item {target_item_id} is locked in a contract/job or not at the caller's current station/structure or active ship"
                        ),
                        client_error: None,
                    });
                }
                if !muta_def.applicable_type_ids.contains(&target_item.type_id) {
                    return Err(BridgeRpcError {
                        code: "InapplicableMutaplasmid".into(),
                        message: format!(
                            "Mutaplasmid {mutaplasmid_type_id} cannot be applied to item type {}",
                            target_item.type_id
                        ),
                        client_error: None,
                    });
                }

                // Locate and consume 1 unlocked, reachable mutaplasmid item owned by char_id
                let mut muta_opts = eve_db::ConsumeExactOptions::for_owner_exact(
                    Some(char_id),
                    char_id,
                    eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
                );
                muta_opts.reject_blueprint_copy = true;
                muta_opts.active_ship_id = current_ship;
                let muta_item_id = snap
                    .items
                    .values()
                    .filter(|i| {
                        i.type_id == mutaplasmid_type_id
                            && i.quantity >= 1
                            && snap.is_item_consumable_by(i, char_id, current_dock, current_ship)
                            && snap.validate_item_for_consumption(i, &muta_opts).is_ok()
                    })
                    .min_by_key(|i| i.item_id)
                    .map(|i| i.item_id);
                let Some(mid) = muta_item_id else {
                    return Err(BridgeRpcError {
                        code: "MutaplasmidItemNotFound".into(),
                        message: format!(
                            "Character does not own an unlocked, reachable mutaplasmid type {mutaplasmid_type_id}"
                        ),
                        client_error: None,
                    });
                };

                snap.consume_exact_item_quantity(mid, 1, muta_opts).map_err(|e| BridgeRpcError {
                    code: "MutaplasmidItemNotFound".into(),
                    message: e.to_string(),
                    client_error: None,
                })?;

                let base_attrs = ctx
                    .sde
                    .types
                    .get(&target_item.type_id)
                    .map(|t| t.default_attributes.clone())
                    .unwrap_or_default();
                let now_unix = ctx.now_unix();
                let mut sorted_attr_keys: Vec<AttributeId> =
                    muta_def.attribute_ranges.keys().copied().collect();
                sorted_attr_keys.sort_unstable();
                let rolls: HashMap<AttributeId, f64> = sorted_attr_keys
                    .into_iter()
                    .map(|k| {
                        (
                            k,
                            ctx.next_invention_roll(
                                (target_item_id as u64).wrapping_add(k as u64),
                                char_id as u64,
                                now_unix,
                            ),
                        )
                    })
                    .collect();
                let rolled =
                    abyssal_attribute_roll(&base_attrs, &muta_def.attribute_ranges, &rolls);

                let mutated_item_id = if target_item.quantity > 1 {
                    if let Some(orig) = snap.items.get_mut(&target_item_id) {
                        orig.quantity -= 1;
                        orig.version += 1;
                    }
                    snap.next_entity_id += 1;
                    let new_id = snap.next_entity_id;
                    snap.items.insert(
                        new_id,
                        eve_db::InventoryItemRecord {
                            item_id: new_id,
                            type_id: muta_def.resulting_type_id,
                            owner_id: char_id,
                            location_id: target_item.location_id,
                            flag: target_item.flag,
                            quantity: 1,
                            singleton: true,
                            version: 1,
                            dynamic_attributes: rolled.clone(),
                            source_mutaplasmid_id: Some(mutaplasmid_type_id),
                            insured_payout_isk: 0.0,
                            is_blueprint_copy: false,
                            blueprint_runs_remaining: None,
                        },
                    );
                    new_id
                } else {
                    if let Some(item) = snap.items.get_mut(&target_item_id) {
                        item.type_id = muta_def.resulting_type_id;
                        item.quantity = 1;
                        item.singleton = true;
                        item.dynamic_attributes = rolled.clone();
                        item.source_mutaplasmid_id = Some(mutaplasmid_type_id);
                        item.version += 1;
                    }
                    target_item_id
                };
                Ok((mutated_item_id, rolled))
            });

            match res {
                Ok((mutated_item_id, rolled)) => {
                    let spd = rolled
                        .get(&attr_ids::SPEED_FACTOR)
                        .copied()
                        .unwrap_or(150.0);
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(mutated_item_id)),
                        (
                            "resultingTypeID",
                            PyRep::Integer(muta_def.resulting_type_id as i64),
                        ),
                        ("rolledSpeedFactor", PyRep::Real(spd)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("dynamicItemService", "GetDynamicItemInfo") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(item_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: "GetDynamicItemInfo requires itemID".into(),
                    client_error: None,
                }));
            };
            let res = ctx.db.with_snapshot(|snap| {
                let item = snap.items.get(&item_id).cloned()?;
                let in_contract = snap
                    .contracts
                    .values()
                    .any(|c| c.item_ids.contains(&item_id));
                Some((item, in_contract))
            });
            match res {
                Some((item, in_contract)) => {
                    if item.owner_id != char_id && !in_contract {
                        return Some(Err(BridgeRpcError {
                            code: "OwnershipViolation".into(),
                            message: format!(
                                "Item {item_id} is not owned by character {char_id}"
                            ),
                            client_error: None,
                        }));
                    }
                    let mut attr_entries: Vec<(PyRep, PyRep)> = item
                        .dynamic_attributes
                        .iter()
                        .map(|(&k, &v)| (PyRep::Integer(k as i64), PyRep::Real(v)))
                        .collect();
                    attr_entries.sort_by_key(|(k, _)| k.as_i64().unwrap_or(0));
                    let source_type_id = item
                        .source_mutaplasmid_id
                        .and_then(|mid| ctx.sde.dynamic_item_attributes.get(&mid))
                        .and_then(|d| d.applicable_type_ids.first().copied())
                        .unwrap_or(item.type_id);
                    let mutator_type_id = item.source_mutaplasmid_id.unwrap_or(47740) as i64;
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(item.item_id)),
                        ("typeID", PyRep::Integer(item.type_id as i64)),
                        ("sourceTypeID", PyRep::Integer(source_type_id as i64)),
                        ("characterID", PyRep::Integer(item.owner_id)),
                        ("mutatorTypeID", PyRep::Integer(mutator_type_id)),
                        (
                            "mutaplasmidTypeID",
                            item.source_mutaplasmid_id
                                .map(|m| PyRep::Integer(m as i64))
                                .unwrap_or(PyRep::None),
                        ),
                        ("attributes", PyRep::Dict(attr_entries)),
                    ])))
                }
                None => Some(Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("Item {item_id} not found"),
                    client_error: None,
                })),
            }
        }

        ("repackagingSvc", "RepackageItems") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(station_id) = session.station_id.or(session.structure_id) else {
                return Some(Err(BridgeRpcError {
                    code: "NotDocked".into(),
                    message: "Repackaging items requires being docked".into(),
                    client_error: None,
                }));
            };
            let extract_ids = |list: &[PyRep]| -> Vec<i64> {
                list.iter().filter_map(|v| v.as_i64().or_else(|| match v {
                    PyRep::Tuple(t) | PyRep::List(t) => t.first().and_then(|x| x.as_i64()),
                    _ => None,
                })).collect()
            };
            let item_ids: Vec<i64> = match args.first() {
                Some(PyRep::Integer(id)) => vec![*id],
                Some(PyRep::List(l) | PyRep::Tuple(l)) => extract_ids(l),
                Some(PyRep::Dict(entries)) => entries.iter().flat_map(|(_, val)| match val {
                    PyRep::List(l) | PyRep::Tuple(l) => extract_ids(l),
                    PyRep::Integer(id) => vec![*id],
                    _ => Vec::new(),
                }).collect(),
                _ => vec![0],
            };
            if item_ids.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: "RepackageItems requires at least one itemID".into(),
                    client_error: None,
                }));
            }
            for &item_id in &item_ids {
                if Some(item_id) == session.ship_id {
                    return Some(Err(BridgeRpcError {
                        code: "CannotRepackageActiveShip".into(),
                        message: "Cannot repackage your currently active ship".into(),
                        client_error: None,
                    }));
                }
                let has_module_damage = ctx
                    .ship_fittings
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&item_id)
                    .is_some_and(|fit| fit.rack_heat.iter().any(|&h| h > 0.0) || fit.modules.values().any(|m| m.damage_hp > 0.0));
                if has_module_damage {
                    return Some(Err(BridgeRpcError {
                        code: "CantRepackageDamagedItem".into(),
                        message: format!(
                            "Item {item_id} has heat or module damage and must be repaired before repackaging"
                        ),
                        client_error: None,
                    }));
                }
            }
            let now_unix = ctx.now_unix();
            let confirm_reset = match crate::router::RpcArgs::positional(args).opt_bool(1, "confirmReset") {
                Ok(v) => v.unwrap_or(false),
                Err(e) => return Some(Err(e)),
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let active_ship_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.active_ship_id)
                    .unwrap_or(0);
                let (wrap_ids, normal_ids): (Vec<i64>, Vec<i64>) =
                    item_ids.iter().partition(|&&id| snap.items.get(&id).is_some_and(|it| it.type_id == 3468));

                // 1. Validate all normal items before any mutations
                for &item_id in &normal_ids {
                    if item_id == active_ship_id || snap.is_character_boarded_or_saved_ship(char_id, session.ship_id, item_id) {
                        return Err(BridgeRpcError {
                            code: "CannotRepackageActiveShip".into(),
                            message: "Cannot repackage your currently active ship".into(),
                            client_error: None,
                        });
                    }
                    let Some(item) = snap.items.get(&item_id) else {
                        return Err(BridgeRpcError {
                            code: "ItemNotFound".into(),
                            message: format!("Item {item_id} not found"),
                            client_error: None,
                        });
                    };
                    if item.owner_id != char_id {
                        return Err(BridgeRpcError::ownership_or_location_violation(
                            item_id,
                            Some(item.owner_id),
                            Some(item.location_id),
                            Some(char_id),
                            Some(station_id),
                            format!("Item {item_id} must be owned by character {char_id} at station {station_id}"),
                        ));
                    }
                    if crate::domain::fitting::is_ship_fitting_slot_flag(item.flag)
                        || item.flag == InventoryFlag::FighterBay
                    {
                        return Err(BridgeRpcError {
                            code: "CanNotUnassembleInThisItemLoc".into(),
                            message: format!("Cannot repackage item {item_id} while it is fitted in slot {:?}", item.flag),
                            client_error: None,
                        });
                    }
                    if snap.items.get(&item.location_id).is_some_and(|p| fitting_containers_ships::is_container_group(ctx.sde.types.get(&p.type_id).map(|t| t.group_id).unwrap_or(0), p.type_id)) {
                        return Err(BridgeRpcError { code: "ItemInsideContainer".into(), message: format!("Item {item_id} is inside a container and must be moved to item hangar before repackaging"), client_error: None });
                    }
                    if snap.is_item_or_ancestor_locked_or_impounded(item_id) {
                        return Err(BridgeRpcError {
                            code: "ItemLocked".into(),
                            message: format!("Item {item_id} is locked in an active contract or industry job"),
                            client_error: None,
                        });
                    }
                    if item.location_id != station_id {
                        return Err(BridgeRpcError::ownership_or_location_violation(
                            item_id,
                            Some(item.owner_id),
                            Some(item.location_id),
                            Some(char_id),
                            Some(station_id),
                            format!("Item {item_id} must be owned by character {char_id} at station {station_id}"),
                        ));
                    }
                    if item.flag != InventoryFlag::Hangar {
                        return Err(BridgeRpcError {
                            code: "ItemLocked".into(),
                            message: format!("Item {item_id} must be in your station Hangar (current flag: {:?}) to repackage", item.flag),
                            client_error: None,
                        });
                    }
                    if fitting_containers_ships::container_has_active_audit_log_snap(snap, item_id, now_unix as u64) {
                        return Err(BridgeRpcError { code: "ContainerHasActiveAuditLog".into(), message: format!("Container {item_id} has audit log entries younger than 3 weeks and cannot be repackaged"), client_error: None });
                    }
                    let has_contained_items = snap.items.values().any(|o| o.item_id != item_id && o.location_id == item_id && o.quantity > 0);
                    if has_contained_items {
                        return Err(BridgeRpcError {
                            code: "CannotRepackageNonEmptyItem".into(),
                            message: format!("Cannot repackage item {item_id} while it contains fitted modules, rigs, or cargo"),
                            client_error: None,
                        });
                    }
                    if item.is_blueprint_copy {
                        return Err(BridgeRpcError {
                            code: "CannotRepackageBlueprintCopy".into(),
                            message: format!("Blueprint copy {item_id} cannot be repackaged"),
                            client_error: None,
                        });
                    }
                    let hull_or_armor_damage = item.dynamic_attributes.get(&attr_ids::DAMAGE).copied().unwrap_or(0.0) > 0.0
                        || item.dynamic_attributes.get(&attr_ids::ARMOR_DAMAGE).copied().unwrap_or(0.0) > 0.0;
                    if hull_or_armor_damage {
                        return Err(BridgeRpcError {
                            code: "CantRepackageDamagedItem".into(),
                            message: format!("Item {item_id} has structural or armor damage and must be repaired before repackaging"),
                            client_error: None,
                        });
                    }
                    let is_researched_bpo = !item.is_blueprint_copy
                        && (item.dynamic_attributes.get(&1112).copied().unwrap_or(0.0) > 0.0
                            || item.dynamic_attributes.get(&1113).copied().unwrap_or(0.0) > 0.0);
                    let has_non_damage_dyn_attrs = item.dynamic_attributes.keys().any(|&k| {
                        k != attr_ids::DAMAGE
                            && k != attr_ids::ARMOR_DAMAGE
                            && k != attr_ids::SHIELD_CHARGE
                            && k != 1112
                            && k != 1113
                    });
                    if item.source_mutaplasmid_id.is_some()
                        || has_non_damage_dyn_attrs
                        || (is_researched_bpo && !confirm_reset)
                    {
                        return Err(BridgeRpcError {
                            code: "CannotRepackageMutatedItem".into(),
                            message: format!("Abyssal mutated or researched item {item_id} cannot be repackaged without confirming reset"),
                            client_error: None,
                        });
                    }
                }

                // 2. Validate and break all wraps atomically
                let mut broken_wraps = Vec::new();
                for &wrap_id in &wrap_ids {
                    let (cid, issuer_id, extracted) =
                        break_courier_plastic_wrap(snap, char_id, wrap_id, now_unix)?;
                    broken_wraps.push((wrap_id, cid, issuer_id, extracted));
                }

                // 3. Mutate normal items
                let mut last_ver = 1_u64;
                for &item_id in &normal_ids {
                    if let Some(item) = snap.items.get_mut(&item_id) {
                        item.dynamic_attributes.remove(&1112);
                        item.dynamic_attributes.remove(&1113);
                        item.singleton = false;
                        item.insured_payout_isk = 0.0;
                        item.version += 1;
                        last_ver = item.version;
                    }
                }

                let first_normal_id = normal_ids.first().copied().unwrap_or(0);
                Ok((first_normal_id, last_ver, normal_ids, broken_wraps))
            });

            match res {
                Ok((first_normal_id, last_ver, normal_ids, broken_wraps)) => {
                    for &(_wrap_id, cid, issuer_id, ref extracted) in &broken_wraps {
                        if !extracted.is_empty() {
                            crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(&ctx.db, extracted);
                        }
                        if cid > 0 {
                            ctx.emit_typed(
                                crate::router::NotificationTarget::Character(issuer_id),
                                crate::router::notify_registry::OnContractFailed {
                                    contract_id: cid,
                                },
                            );
                        }
                    }
                    for &item_id in &normal_ids {
                        ctx.invalidate_ship_fitting(item_id);
                        crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, item_id);
                        let _ = crate::services::combat_crimewatch::combat_wrecks_killmails::void_ship_insurance_contract(ctx, item_id);
                    }
                    if !normal_ids.is_empty() {
                        crate::services::quasar_cosmetics_live::strip_ship_cosmetics_for_ships(&ctx.db, &normal_ids);
                    }
                    let total_count = normal_ids.len() + broken_wraps.len();
                    let (first_wrap, first_cid, first_extracted) = broken_wraps.into_iter().next()
                        .map(|(w, c, _, ext)| (w, c, ext))
                        .unwrap_or((0, 0, Vec::new()));
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(if first_normal_id > 0 { first_normal_id } else { first_wrap })),
                        ("singleton", PyRep::Bool(false)),
                        ("version", PyRep::Integer(last_ver as i64)),
                        ("repackagedCount", PyRep::Integer(total_count as i64)),
                        ("contractID", PyRep::Integer(first_cid)),
                        ("status", PyRep::String(if first_cid > 0 { "Failed".into() } else { "Completed".into() })),
                        ("extractedItemIDs", PyRep::List(first_extracted.into_iter().map(PyRep::Integer).collect())),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("ship", "AssembleShip") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(station_id) = session.station_id.or(session.structure_id) else {
                return Some(Err(BridgeRpcError {
                    code: "NotDocked".into(),
                    message: "Assembling a ship requires being docked".into(),
                    client_error: None,
                }));
            };
            let first_item_id = match args.first() {
                Some(PyRep::Integer(id)) => Some(*id),
                Some(PyRep::List(list) | PyRep::Tuple(list)) => {
                    list.first().and_then(|v| v.as_i64())
                }
                _ => None,
            }
            .or_else(|| kwargs.get("itemID").and_then(|v| v.as_i64()));
            let Some(item_id) = first_item_id.or(session.ship_id) else {
                return Some(Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: "AssembleShip requires itemID argument or active ship in session"
                        .into(),
                    client_error: None,
                }));
            };
            if ctx.db.with_snapshot(|snap| snap.is_item_in_alsc_lock(item_id)) {
                return Some(Err(BridgeRpcError {
                    code: "ItemLocked".into(),
                    message: format!("Item {item_id} is locked in an Audit Log Secure Container"),
                    client_error: None,
                }));
            }
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                if let Some(persisted_dock) = snap
                    .characters
                    .get(&char_id)
                    .and_then(|c| c.station_id.or(c.structure_id))
                {
                    if persisted_dock != station_id {
                        return Err(BridgeRpcError {
                            code: "NotDocked".into(),
                            message: format!(
                                "Character {char_id} is not physically docked at {station_id}"
                            ),
                            client_error: None,
                        });
                    }
                }
                let Some(item) = snap.items.get(&item_id).cloned() else {
                    return Err(BridgeRpcError {
                        code: "ItemNotFound".into(),
                        message: format!("Ship item {item_id} not found"),
                        client_error: None,
                    });
                };
                let corp_id = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .unwrap_or(0);
                let is_corp_item = corp_id > 0 && item.owner_id == corp_id;
                if item.owner_id != char_id && !is_corp_item {
                    return Err(BridgeRpcError::ownership_or_location_violation(
                        item_id,
                        Some(item.owner_id),
                        Some(item.location_id),
                        Some(char_id),
                        Some(station_id),
                        format!(
                            "Ship item {item_id} must be owned by character {char_id} at station {station_id}"
                        ),
                    ));
                }
                if crate::domain::fitting::is_ship_fitting_slot_flag(item.flag)
                    || item.flag == InventoryFlag::FighterBay
                {
                    return Err(BridgeRpcError {
                        code: "CanNotUnassembleInThisItemLoc".into(),
                        message: format!(
                            "Item {item_id} is currently fitted in slot {:?} and cannot be assembled/repackaged in this location",
                            item.flag
                        ),
                        client_error: None,
                    });
                }
                if item.flag == InventoryFlag::Locked
                    || snap.is_item_or_ancestor_locked_or_impounded(item_id)
                {
                    return Err(BridgeRpcError {
                        code: "ItemLocked".into(),
                        message: format!("Item {item_id} is locked"),
                        client_error: None,
                    });
                }
                if item.location_id != station_id || snap.items.contains_key(&station_id) {
                    return Err(BridgeRpcError::ownership_or_location_violation(
                        item_id,
                        Some(item.owner_id),
                        Some(item.location_id),
                        Some(if is_corp_item { corp_id } else { char_id }),
                        Some(station_id),
                        format!(
                            "Ship item {item_id} must be owned by character {char_id} at station {station_id}"
                        ),
                    ));
                }
                let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
                if ext.asset_safety_wraps.values().any(|w| {
                    !w.retrieval_fee_paid
                        && (w.wrap_id == item_id
                            || w.wrap_id == item.location_id
                            || w.item_ids.contains(&item_id))
                }) {
                    return Err(BridgeRpcError {
                        code: "ItemLocked".into(),
                        message: format!("Item {item_id} is sealed inside an Asset Safety wrap"),
                        client_error: None,
                    });
                }
                if is_corp_item {
                    if !(116..=122).contains(&(item.flag as i64)) {
                        return Err(BridgeRpcError {
                            code: "ItemLocked".into(),
                            message: format!(
                                "Corporation ship {item_id} cannot be assembled in flag {:?}",
                                item.flag
                            ),
                            client_error: None,
                        });
                    }
                    crate::services::inventory_bound::validate_corp_source_item_take_access_in_snap(
                        ctx, snap, char_id, corp_id, &item,
                    )?;
                } else if !matches!(item.flag, InventoryFlag::Hangar | InventoryFlag::ShipHangar) {
                    return Err(BridgeRpcError {
                        code: "ItemLocked".into(),
                        message: format!(
                            "Ship {item_id} must be in Hangar or ShipHangar to assemble (flag {:?})",
                            item.flag
                        ),
                        client_error: None,
                    });
                }
                let hull_or_armor_damage = item
                    .dynamic_attributes
                    .get(&attr_ids::DAMAGE)
                    .copied()
                    .unwrap_or(0.0)
                    > 0.0
                    || item
                        .dynamic_attributes
                        .get(&attr_ids::ARMOR_DAMAGE)
                        .copied()
                        .unwrap_or(0.0)
                        > 0.0;
                if hull_or_armor_damage {
                    return Err(BridgeRpcError {
                        code: "CantRepackageDamagedItem".into(),
                        message: format!("Item {item_id} is damaged and must be repaired first"),
                        client_error: None,
                    });
                }
                let is_ship = ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .map(|t| t.category_id == 6)
                    .unwrap_or(false);
                if !is_ship {
                    return Err(BridgeRpcError {
                        code: "NotAShip".into(),
                        message: format!("Item {item_id} (type {}) is not a ship", item.type_id),
                        client_error: None,
                    });
                }
                if !item.singleton && item.quantity > 1 {
                    if let Some(orig) = snap.items.get_mut(&item_id) {
                        orig.quantity -= 1;
                        orig.version += 1;
                    }
                    snap.next_entity_id += 1;
                    let new_ship_id = snap.next_entity_id;
                    let new_ship = eve_db::InventoryItemRecord {
                        item_id: new_ship_id,
                        type_id: item.type_id,
                        owner_id: item.owner_id,
                        location_id: station_id,
                        flag: item.flag,
                        quantity: 1,
                        singleton: true,
                        version: 1,
                        dynamic_attributes: HashMap::new(),
                        source_mutaplasmid_id: None,
                        insured_payout_isk: 0.0,
                        is_blueprint_copy: false,
                        blueprint_runs_remaining: None,
                    };
                    snap.items.insert(new_ship_id, new_ship);
                    Ok((new_ship_id, 1_u64, item.type_id))
                } else {
                    let item_mut = snap.items.get_mut(&item_id).unwrap();
                    item_mut.singleton = true;
                    item_mut.version += 1;
                    let ver = item_mut.version;
                    let tid = item_mut.type_id;
                    Ok((item_id, ver, tid))
                }
            });
            match res {
                Ok((assembled_id, ver, ship_type_id)) => {
                    if ctx
                        .sde
                        .types
                        .get(&ship_type_id)
                        .is_some_and(|t| matches!(t.group_id, 29 | 237))
                    {
                        crate::services::notify_emitters_skills_trade_godma::emit_pod_or_corvette_assembly(
                            ctx,
                            char_id,
                            assembled_id,
                            ship_type_id,
                        );
                    }
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(assembled_id)), ("singleton", PyRep::Bool(true)), ("version", PyRep::Integer(ver as i64)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("repairSvc", "GetRepairQuotes") => {
            Some(match try_repair_service_economy_hooks(&ctx.sde) {
                Some(hooks) => (hooks.handle_repair_get_quotes)(ctx, session, args),
                None => Err(eve_proto::RpcFault::internal(
                    eve_proto::InternalFaultKind::InvariantViolation,
                    "fitting_saved_multifit repair service economy hooks are not registered",
                )
                .into_bridge_rpc_error()),
            })
        }
        ("repairSvc", "RepairItems")
        | ("repairSvc", "RepairItemsInStation")
        | ("repairSvc", "RepairItemsInStructure") => {
            let in_struct = method == "RepairItemsInStructure"
                || session.structure_id.is_some();
            Some(match try_repair_service_economy_hooks(&ctx.sde) {
                Some(hooks) => {
                    (hooks.handle_repair_items_in_location)(ctx, session, in_struct, args).await
                }
                None => Err(eve_proto::RpcFault::internal(
                    eve_proto::InternalFaultKind::InvariantViolation,
                    "fitting_saved_multifit repair service economy hooks are not registered",
                )
                .into_bridge_rpc_error()),
            })
        }
        ("repairSvc", "RepairAll") => {
            Some(fitting_insurance_repair::handle_repair_all(ctx, session, args))
        }


        ("invbroker", "SetLabel") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            const MAX_INVENTORY_LABEL_CHARS: usize = 128;
            const MAX_INVENTORY_LABEL_BYTES: usize = 512;
            let rpc = crate::router::RpcArgs::positional(args);
            let (item_id, raw_label) = if args.len() >= 2 {
                let id = match rpc.opt_positive_i64(0, "itemID") {
                    Ok(v) => v.or(session.ship_id).unwrap_or(0),
                    Err(e) => return Some(Err(e)),
                };
                let lbl = match rpc.req_str_max(
                    1,
                    "label",
                    MAX_INVENTORY_LABEL_CHARS,
                    MAX_INVENTORY_LABEL_BYTES,
                ) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                (id, lbl)
            } else {
                let lbl = match rpc.req_str_max(
                    0,
                    "label",
                    MAX_INVENTORY_LABEL_CHARS,
                    MAX_INVENTORY_LABEL_BYTES,
                ) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
                (
                    bound_entry
                        .map(|b| b.object_id)
                        .or(session.ship_id)
                        .unwrap_or(0),
                    lbl,
                )
            };
            let label = raw_label.trim();
            if label.is_empty() || label.chars().count() > 100 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLabel".into(),
                    message: "Item/ship custom name must be 1..=100 characters".into(),
                    client_error: None,
                }));
            }
            if label.starts_with("courier_cargo:") {
                return Some(Err(BridgeRpcError {
                    code: "CustomNameNotAllowed".into(),
                    message: "Courier cargo prefix is reserved".into(),
                    client_error: None,
                }));
            }
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(item) = snap.items.get(&item_id) else {
                    return Err(BridgeRpcError {
                        code: "ItemNotFound".into(),
                        message: format!("Item {item_id} not found"),
                        client_error: None,
                    });
                };
                if snap.item_custom_names.get(&item_id).map_or(false, |s| s.starts_with("courier_cargo:")) {
                    return Err(BridgeRpcError {
                        code: "CustomNameNotAllowed".into(),
                        message: "Cannot rename courier mission cargo".into(),
                        client_error: None,
                    });
                }
                let is_ship = ctx.sde.types.get(&item.type_id).is_some_and(|t| t.category_id == 6);
                if is_ship && label.chars().count() > 32 {
                    return Err(BridgeRpcError {
                        code: "InvalidLabel".into(),
                        message: "Ship custom name must be 1..=32 characters".into(),
                        client_error: None,
                    });
                }
                if item.owner_id != char_id {
                    let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id);
                    let has_corp_rename_role = corp_id == Some(item.owner_id)
                        && snap.corporations.contains_key(&item.owner_id)
                        && {
                            let (is_ceo, roles) = snap.effective_corp_roles_at_db(
                                item.owner_id,
                                char_id,
                                Some(item.location_id),
                                ctx.now_unix(),
                            );
                            // corpRoleDirector (1) or corpRoleEquipmentConfig (2199023255552)
                            is_ceo || (roles & (1 | 2_199_023_255_552)) != 0
                        };
                    if !has_corp_rename_role {
                        return Err(BridgeRpcError {
                            code: "OwnershipViolation".into(),
                            message: format!(
                                "Character {char_id} lacks permission to rename item {item_id}"
                            ),
                            client_error: None,
                        });
                    }
                }
                let slim_fields = ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .map(|t| (i64::from(t.group_id), i64::from(t.category_id), t.name.clone()));
                let old_name = snap
                    .item_custom_names
                    .get(&item_id)
                    .cloned()
                    .or_else(|| slim_fields.as_ref().map(|(_, _, n)| n.clone()))
                    .unwrap_or_default();
                let space_slim = if is_ship {
                    u32::try_from(item.location_id)
                        .ok()
                        .filter(|s| ctx.sde.solar_systems.contains_key(s))
                        .map(|sys_id| {
                            let (group_id, category_id, _) =
                                slim_fields.unwrap_or((25, 6, String::new()));
                            let owner_char_id = if snap.characters.contains_key(&item.owner_id) {
                                Some(item.owner_id)
                            } else if session.ship_id == Some(item_id) {
                                Some(char_id)
                            } else {
                                None
                            };
                            let corp_id = if snap.corporations.contains_key(&item.owner_id) {
                                Some(item.owner_id)
                            } else {
                                owner_char_id
                                    .and_then(|cid| snap.characters.get(&cid))
                                    .map(|c| c.corporation_id)
                                    .filter(|&cid| cid > 0)
                            };
                            let alliance_id = corp_id
                                .and_then(|cid| snap.corporations.get(&cid))
                                .and_then(|c| c.alliance_id)
                                .filter(|&aid| aid > 0);
                            (
                                sys_id,
                                old_name,
                                crate::router::notify_registry::SpaceShipSlimFields {
                                    item_id,
                                    type_id: i64::from(item.type_id),
                                    group_id,
                                    category_id,
                                    owner_id: item.owner_id,
                                    char_id: owner_char_id,
                                    corp_id,
                                    alliance_id,
                                    name: label.to_string(),
                                },
                            )
                        })
                } else {
                    None
                };
                snap.item_custom_names.insert(item_id, label.to_string());
                Ok(space_slim)
            });
            match res {
                Ok(space_slim) => {
                    ctx.esi_state.set_custom_item_name(item_id, label.to_string());
                    if let Some((scene, old_name, slim_fields)) =
                        space_slim.and_then(|(sys_id, old_name, sf)| {
                            crate::router::notify_registry::BallparkScene::try_solar_system(sys_id)
                                .map(|sc| (sc, old_name, sf))
                        })
                    {
                        let old_fields = crate::router::notify_registry::SpaceShipSlimFields {
                            name: old_name,
                            ..slim_fields.clone()
                        };
                        ctx.emit_typed(
                            crate::router::NotificationTarget::SolarSystem(scene.solar_system_id()),
                            crate::router::notify_registry::OnSlimItemChange {
                                scene,
                                old_slim: crate::router::notify_registry::ToNotifyArg::into_notify_arg(
                                    crate::router::notify_registry::SlimItemKeyVal::for_space_ship(
                                        old_fields,
                                    ),
                                ),
                                new_slim: crate::router::notify_registry::SlimItemKeyVal::for_space_ship(
                                    slim_fields,
                                ),
                            },
                        );
                    }
                    if let Some(it) = ctx.db.with_snapshot(|s| s.items.get(&item_id).cloned()) {
                        let grp = ctx.sde.types.get(&it.type_id).map(|t| t.group_id).unwrap_or(0);
                        if fitting_containers_ships::is_container_group(grp, it.type_id) {
                            fitting_containers_ships::record_container_rename_log(ctx, char_id, item_id, it.type_id);
                        }
                    }
                    Some(Ok(PyRep::keyval([
                        ("itemID", PyRep::Integer(item_id)),
                        ("name", PyRep::String(label.to_string())),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }


        _ => None,
    }
}

pub const CLIENT_DERIVED_DOGMA_SCATTER_EVENTS: &[&str] = &[
    "OnModuleActivated",
    "OnModuleOnlineChange",
    "OnModuleUnfitted",
    "OnTargets",
];

#[derive(Default)]
struct CachedAdjustedPriceOverrides(
    std::sync::RwLock<std::collections::HashMap<eve_sde::TypeId, f64>>,
);

/// Overrides or sets market adjusted prices cache on `sde` (`feat:industry.eiv-adjusted-prices`).
pub fn set_sde_adjusted_prices(
    sde: &eve_sde::SdeRegistry,
    prices: std::collections::HashMap<eve_sde::TypeId, f64>,
) {
    let slot = sde.get_or_init_derived::<CachedAdjustedPriceOverrides>(
        CachedAdjustedPriceOverrides::default,
    );
    *slot.0.write().unwrap_or_else(|e| e.into_inner()) = prices;
}

/// Sets an individual type's adjusted price in `sde`'s adjusted price cache (`feat:industry.eiv-adjusted-prices`).
pub fn set_sde_adjusted_price(sde: &eve_sde::SdeRegistry, type_id: eve_sde::TypeId, price: f64) {
    let slot = sde.get_or_init_derived::<CachedAdjustedPriceOverrides>(
        CachedAdjustedPriceOverrides::default,
    );
    slot.0
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(type_id, price);
}

/// Clears cached market adjusted price overrides on `sde` (`feat:industry.eiv-adjusted-prices`).
pub fn clear_sde_adjusted_prices(sde: &eve_sde::SdeRegistry) {
    let slot = sde.get_or_init_derived::<CachedAdjustedPriceOverrides>(
        CachedAdjustedPriceOverrides::default,
    );
    slot.0.write().unwrap_or_else(|e| e.into_inner()).clear();
}

#[inline]
fn sde_base_price_for_type(sde: &eve_sde::SdeRegistry, type_id: eve_sde::TypeId) -> Option<f64> {
    sde.types
        .get(&type_id)
        .map(|t| t.base_price)
        .filter(|&p| p.is_finite() && p > 0.0)
}

#[inline]
fn utc_calendar_day(date: &str) -> &str {
    let trimmed = date.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 10 && bytes[4] == b'-' && bytes[7] == b'-' {
        &trimmed[..10]
    } else {
        trimmed
    }
}

/// Computes a single type's cluster-wide UTC-day volume-weighted, SDE-anchored, volume-gated,
/// daily-clamped 28-day EMA from market history records across all regions.
fn compute_adjusted_price_from_history<'a>(
    sde_base_price: Option<f64>,
    records: impl Iterator<Item = &'a eve_db::MarketHistoryDayRecord>,
) -> Option<f64> {
    let mut by_day: std::collections::BTreeMap<&str, (f64, u128)> =
        std::collections::BTreeMap::new();
    for h in records {
        if !h.average.is_finite() || h.average <= 0.0 || h.volume <= 0 {
            continue;
        }
        let day_key = utc_calendar_day(&h.date);
        if day_key.is_empty() {
            continue;
        }
        let vol = h.volume as u128;
        let entry = by_day.entry(day_key).or_insert((0.0, 0));
        let new_total = entry.1.saturating_add(vol);
        if new_total == 0 {
            continue;
        }
        let weight = (vol as f64) / (new_total as f64);
        entry.0 += (h.average - entry.0) * weight;
        entry.1 = new_total;
    }
    if by_day.is_empty() {
        return None;
    }

    let skip = by_day
        .len()
        .saturating_sub(crate::formulas::ADJUSTED_PRICE_EMA_WINDOW_DAYS);
    let recent_28 = by_day.into_values().skip(skip);
    let min_vol = crate::formulas::min_adjusted_price_daily_volume(sde_base_price);
    let alpha = crate::formulas::ADJUSTED_PRICE_EMA_ALPHA;
    let band = crate::formulas::ADJUSTED_PRICE_DAILY_BAND;

    let mut rolling_adj = sde_base_price.filter(|&p| p.is_finite() && p > 0.0);
    for (daily_avg, daily_vol) in recent_28 {
        if !daily_avg.is_finite() || daily_avg <= 0.0 || daily_vol < min_vol {
            continue;
        }
        rolling_adj = Some(match rolling_adj {
            None => daily_avg,
            Some(prev) => {
                let ema = prev + alpha * (daily_avg - prev);
                ema.clamp(prev * (1.0 - band), prev * (1.0 + band))
            }
        });
    }
    rolling_adj.filter(|&p| p.is_finite() && p > 0.0)
}

fn collect_live_market_adjusted_prices_with_lookup(
    snap: &eve_db::WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    base_lookup: impl Fn(eve_sde::TypeId) -> Option<f64>,
) -> std::collections::HashMap<eve_sde::TypeId, f64> {
    let mut hist_by_type: std::collections::HashMap<
        eve_sde::TypeId,
        Vec<&eve_db::MarketHistoryDayRecord>,
    > = std::collections::HashMap::new();
    for ((_reg_id, tid), days) in &snap.market_history {
        if days
            .iter()
            .any(|h| h.average.is_finite() && h.average > 0.0 && h.volume > 0)
        {
            hist_by_type.entry(*tid).or_default().extend(days.iter());
        }
    }
    let mut out = std::collections::HashMap::with_capacity(hist_by_type.len());
    for (tid, days) in hist_by_type {
        if let Some(adj) = compute_adjusted_price_from_history(base_lookup(tid), days.into_iter()) {
            out.insert(tid, adj);
        }
    }
    if let Some(sde) = sde_opt {
        let slot = sde.get_or_init_derived::<CachedAdjustedPriceOverrides>(
            CachedAdjustedPriceOverrides::default,
        );
        if let Ok(map) = slot.0.read() {
            for (&tid, &price) in map.iter() {
                if price.is_finite() && price > 0.0 {
                    out.insert(tid, price);
                }
            }
        };
    }
    out
}

fn compute_market_adjusted_price_with_lookup(
    snap: &eve_db::WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    type_id: eve_sde::TypeId,
    base_lookup: impl Fn(eve_sde::TypeId) -> Option<f64>,
) -> Option<f64> {
    if let Some(sde) = sde_opt {
        let slot = sde.get_or_init_derived::<CachedAdjustedPriceOverrides>(
            CachedAdjustedPriceOverrides::default,
        );
        if let Ok(map) = slot.0.read() {
            if let Some(&price) = map.get(&type_id) {
                if price.is_finite() && price > 0.0 {
                    return Some(price);
                }
            }
        };
    }
    compute_adjusted_price_from_history(
        base_lookup(type_id),
        snap.market_history
            .iter()
            .filter(|((_, tid), _)| *tid == type_id)
            .flat_map(|(_, v)| v.iter()),
    )
}

/// Computes all active rolling market adjusted prices (`feat:industry.eiv-adjusted-prices`, `feat:esi.market.prices`)
/// using an explicit [`eve_sde::SdeRegistry`] for SDE `base_price` anchoring and volume thresholds.
pub fn collect_live_market_adjusted_prices_with_sde(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
) -> std::collections::HashMap<eve_sde::TypeId, f64> {
    collect_live_market_adjusted_prices_with_lookup(snap, Some(sde), |tid| {
        sde_base_price_for_type(sde, tid)
    })
}

/// Computes all active rolling market adjusted prices (`feat:industry.eiv-adjusted-prices`, `feat:esi.market.prices`)
/// from 28-day clamped rolling EMA over executed `snap.market_history`, anchored to canonical SDE
/// `base_price` and aggregated cluster-wide per UTC day.
pub fn collect_live_market_adjusted_prices(
    snap: &eve_db::WorldStateSnapshot,
) -> std::collections::HashMap<eve_sde::TypeId, f64> {
    if let Ok(base_prices) =
        crate::with_default_sde_db_path(|p| eve_sde::SdeRegistry::load_type_base_prices(p))
    {
        return collect_live_market_adjusted_prices_with_lookup(snap, None, |tid| {
            base_prices.get(&tid).copied()
        });
    }
    collect_live_market_adjusted_prices_with_lookup(snap, None, |_| None)
}

/// Resolves a type's live rolling market adjusted price using an explicit [`eve_sde::SdeRegistry`]
/// for SDE `base_price` anchoring (`None` if untraded).
pub fn compute_market_adjusted_price_from_snap_with_sde(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    type_id: eve_sde::TypeId,
) -> Option<f64> {
    compute_market_adjusted_price_with_lookup(snap, Some(sde), type_id, |tid| {
        sde_base_price_for_type(sde, tid)
    })
}

/// Resolves a type's live rolling market adjusted price if trade history or cache exists (`None` if untraded).
pub fn compute_market_adjusted_price_from_snap(
    snap: &eve_db::WorldStateSnapshot,
    type_id: eve_sde::TypeId,
) -> Option<f64> {
    if let Ok(base_prices) =
        crate::with_default_sde_db_path(|p| eve_sde::SdeRegistry::load_type_base_prices(p))
    {
        return compute_market_adjusted_price_with_lookup(snap, None, type_id, |tid| {
            base_prices.get(&tid).copied()
        });
    }
    compute_market_adjusted_price_with_lookup(snap, None, type_id, |_| None)
}

/// Resolves a material's adjusted price for EIV calculation (`feat:industry.eiv-adjusted-prices`):
/// 1. Cached adjusted prices from `sde_adjusted_prices` / market price cache.
/// 2. 28-day cluster-wide UTC-day collapsed, volume-gated, SDE-anchored clamped EMA over `snap.market_history`.
/// 3. SDE `base_price` baseline when no live trades have executed yet.
pub fn resolve_material_adjusted_price(
    ctx: &ServerContext,
    snap: Option<&eve_db::WorldStateSnapshot>,
    type_id: eve_sde::TypeId,
) -> f64 {
    let maybe_price = match snap {
        Some(s) => compute_market_adjusted_price_from_snap_with_sde(&ctx.sde, s, type_id),
        None => ctx.db.with_snapshot(|s| {
            compute_market_adjusted_price_from_snap_with_sde(&ctx.sde, s, type_id)
        }),
    };
    if let Some(price) = maybe_price {
        return price;
    }
    ctx.sde
        .types
        .get(&type_id)
        .map(|t| if t.base_price > 0.0 { t.base_price } else { 10.0 })
        .unwrap_or(10.0)
}

/// Computes ship insurance reference value incorporating bounded live rolling market adjusted prices
/// of the ship's ME-0 manufacturing material basket (shared with `/markets/prices` and blueprint EIV),
/// clamped strictly around SDE `base_price` (`[0.50x, 1.20x]`, or `0.0` if `base_price <= 0.0`).
pub fn compute_ship_insurance_reference_value_with_prices(
    sde: &eve_sde::SdeRegistry,
    live_prices: &std::collections::HashMap<eve_sde::TypeId, f64>,
    ship_type_id: eve_sde::TypeId,
) -> f64 {
    let base_hull_price = crate::formulas::compute_ship_insurance_reference_value(sde, ship_type_id);
    if !base_hull_price.is_finite() || base_hull_price <= 0.0 {
        return 0.0;
    }
    if live_prices.is_empty() {
        return base_hull_price;
    }
    if let Some(bp) = sde
        .blueprints
        .values()
        .filter(|b| b.product_type_id == ship_type_id)
        .min_by_key(|b| b.blueprint_type_id)
    {
        let mats: Vec<(eve_sde::TypeId, u64)> = if !bp.materials.is_empty() {
            bp.materials.iter().map(|m| (m.type_id, m.quantity)).collect()
        } else {
            bp.activities
                .get("manufacturing")
                .or_else(|| bp.activities.get("1"))
                .map(|a| a.materials.iter().map(|m| (m.type_id, m.quantity)).collect())
                .unwrap_or_default()
        };
        if !mats.is_empty() && mats.iter().any(|(tid, _)| live_prices.contains_key(tid)) {
            let mut base_sum = 0.0_f64;
            let mut live_sum = 0.0_f64;
            for (tid, qty) in mats {
                let b_px = sde
                    .types
                    .get(&tid)
                    .map(|t| {
                        if t.base_price.is_finite() && t.base_price > 0.0 {
                            t.base_price
                        } else {
                            10.0
                        }
                    })
                    .unwrap_or(10.0);
                let l_px = live_prices
                    .get(&tid)
                    .copied()
                    .filter(|p| p.is_finite() && *p > 0.0)
                    .map(|p| {
                        p.clamp(
                            b_px * crate::formulas::INSURANCE_MATERIAL_MIN_MULT,
                            b_px * crate::formulas::INSURANCE_MATERIAL_MAX_MULT,
                        )
                    })
                    .unwrap_or(b_px);
                base_sum += (qty as f64) * b_px;
                live_sum += (qty as f64) * l_px;
            }
            if base_sum.is_finite() && base_sum > 0.0 && live_sum.is_finite() && live_sum > 0.0 {
                return crate::formulas::clamp_ship_insurance_reference_value(
                    base_hull_price,
                    base_hull_price * (live_sum / base_sum),
                );
            }
        }
    }
    if let Some(&hull_adj) = live_prices.get(&ship_type_id) {
        if hull_adj.is_finite() && hull_adj > 0.0 {
            return crate::formulas::clamp_ship_insurance_reference_value(
                base_hull_price,
                hull_adj,
            );
        }
    }
    base_hull_price
}

pub fn compute_ship_insurance_reference_value_for_ctx(
    ctx: &ServerContext,
    ship_type_id: eve_sde::TypeId,
) -> f64 {
    ctx.db.with_snapshot(|snap| {
        let live_prices = collect_live_market_adjusted_prices_with_sde(&ctx.sde, snap);
        compute_ship_insurance_reference_value_with_prices(&ctx.sde, &live_prices, ship_type_id)
    })
}

pub(crate) use crate::services::sov_services::has_corp_contract_role;

/// Enforces `is_ceo || ROLE_DIRECTOR || (ROLE_ACCOUNTANT && ROLE_ACCOUNT_CAN_TAKE[div_idx])` on corporate spend endpoints.
pub(crate) fn require_corp_accountant_spend_role(
    snap: &eve_db::WorldStateSnapshot,
    corp_id: i64,
    char_id: i64,
    account_key: u16,
    now_unix: u64,
    denied_code: &str,
) -> Result<(), BridgeRpcError> {
    if !snap.corporations.contains_key(&corp_id) {
        let msg = format!("Corporation {corp_id} not found");
        return Err(BridgeRpcError::with_client_error(
            "CorporationNotFound",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, now_unix);
    let div_idx = usize::from(account_key.clamp(1000, 1006).saturating_sub(1000)).min(6);
    let take_bit = eve_db::corp_roles::ROLE_ACCOUNT_CAN_TAKE[div_idx];
    let allowed = is_ceo
        || eve_db::corp_roles::has_role(eff_roles, eve_db::corp_roles::ROLE_DIRECTOR)
        || (eve_db::corp_roles::has_role(eff_roles, eve_db::corp_roles::ROLE_ACCOUNTANT)
            && (eff_roles & take_bit) != 0);
    if !allowed {
        return Err(BridgeRpcError::with_client_error(
            denied_code,
            "Character requires CEO, Director, or Full Accountant + division Wallet Take role",
            eve_proto::ClientError::user(eve_proto::UserErrorKey::AccessDenied),
        ));
    }
    Ok(())
}

/// Breaks a Courier Plastic Wrap item in the hauler's hangar (`feat:contracts.courier-plastic-wrap-break`).
/// Extracts wrapped items into hauler's hangar, marks the courier contract as Failed,
/// and transfers escrowed collateral to contract issuer via `fail_courier_contract`.
pub fn break_courier_plastic_wrap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    wrap_id: i64,
    now_unix: u64,
) -> Result<(i64, i64, Vec<i64>), BridgeRpcError> {
    let Some(wrap_item) = snap.items.get(&wrap_id).cloned() else {
        return Err(BridgeRpcError::with_client_error(
            "ItemNotFound",
            format!("Plastic Wrap {wrap_id} not found"),
            eve_proto::ClientError::rejected(
                eve_proto::UserErrorKey::ItemNotFound,
                eve_proto::RejectionFacts::InventoryNotAccessible {
                    item_id: Some(wrap_id),
                    char_id: Some(char_id),
                    location_id: None,
                },
            ),
        ));
    };
    let can_break = wrap_item.type_id == eve_sde::classification::type_ids::PLASTIC_WRAP
        && (wrap_item.owner_id == char_id
            || has_corp_contract_role(snap, char_id, wrap_item.owner_id, now_unix));
    if !can_break {
        let msg = format!("Item {wrap_id} is not a Courier Plastic Wrap accessible to {char_id}");
        return Err(BridgeRpcError::with_client_error(
            "InvalidPlasticWrap",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    let ch_opt = snap.characters.get(&char_id);
    let char_loc = ch_opt.and_then(|c| c.station_id.or(c.structure_id));
    let char_ship = ch_opt.map(|c| c.active_ship_id).filter(|&id| id > 0);
    if char_loc != Some(wrap_item.location_id) && char_ship != Some(wrap_item.location_id) {
        return Err(BridgeRpcError::custom_info(format!(
            "Must be docked at location or in ship {} where Plastic Wrap {wrap_id} is located",
            wrap_item.location_id
        )));
    }
    let cid_opt = snap
        .contracts
        .values()
        .find(|c| {
            c.contract_type == "Courier"
                && c.status == "InProgress"
                && (c.acceptor_id == Some(char_id)
                    || c.acceptor_id.is_some_and(|aid| {
                        aid == wrap_item.owner_id
                            && has_corp_contract_role(snap, char_id, aid, now_unix)
                    }))
                && c.item_ids
                    .iter()
                    .any(|iid| snap.items.get(iid).is_some_and(|it| it.location_id == wrap_id))
        })
        .map(|c| {
            (
                c.contract_id,
                c.issuer_id,
                c.acceptor_id.unwrap_or(char_id),
                c.item_ids.clone(),
            )
        });
    let Some((cid, issuer_id, acceptor_owner_id, item_ids)) = cid_opt else {
        return Err(BridgeRpcError::with_client_error(
            "ContractNotFound",
            format!("No active InProgress courier contract found for Plastic Wrap {wrap_id}"),
            eve_proto::ClientError::user(eve_proto::UserErrorKey::ConContractNotFound),
        ));
    };
    snap.fail_courier_contract(cid, now_unix);
    snap.remove_system_cleanup_item(wrap_id);
    let target_flag = if snap.items.contains_key(&wrap_item.location_id) {
        InventoryFlag::Cargo
    } else if snap.corporations.contains_key(&acceptor_owner_id) {
        InventoryFlag::CorpDeliveries
    } else {
        InventoryFlag::Hangar
    };
    let mut transferred_ids = Vec::new();
    for iid in &item_ids {
        let needs_move = snap.items.get(iid).is_some_and(|it| {
            it.owner_id != acceptor_owner_id
                || it.location_id != wrap_item.location_id
                || it.flag != target_flag
        });
        if needs_move {
            if snap
                .items
                .get(iid)
                .is_some_and(|it| it.owner_id != acceptor_owner_id)
            {
                transferred_ids.push(*iid);
            }
            let mut spec = eve_db::TransferItemSpec::move_whole(
                None,
                None,
                Some(acceptor_owner_id),
                wrap_item.location_id,
                target_flag,
            );
            spec.reject_fitted = false;
            let _ = snap.transfer_inventory_item(*iid, spec);
        }
    }
    if !transferred_ids.is_empty() {
        snap.strip_ship_cosmetics(&transferred_ids);
    }
    Ok((cid, issuer_id, item_ids))
}

#[cfg(test)]
#[path = "fitting_saved_multifit_tests.rs"]
mod fitting_saved_multifit_tests;

#[path = "fitting_saved_multifit_cov_unit_tests.rs"]
#[cfg(test)]
mod fitting_saved_multifit_cov_unit_tests;

