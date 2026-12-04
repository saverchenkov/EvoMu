//! `pi_orbitals` — Colony extraction/flush, processor & expedited transfers, orbital launch, POCO & Skyhook customs taxes (`E-6`).

// parity: plan:E-6
// parity: feat:pi.expedited-transfer, feat:pi.launch, feat:pi.customs-office
// parity: feat:pi.customs-office-tax, feat:pi.poco-settings, feat:pi.skyhook-pi, feat:pi.storage-overflow
// parity: rpc:planetMgr.GetProgramResultInfo

#![forbid(unsafe_code)]

use crate::formulas::{compute_pi_link_cost, compute_poco_export_tax};
use crate::router::ServerContext;
use crate::services::industry_pi::resolve_sde_planet_p0_extraction_fault;
pub use crate::services::industry_pi::pi_helpers::*;
use eve_db::{InventoryFlag, InventoryItemRecord, IskCents};
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, InternalFaultKind, PyRep, RpcFault, UserErrorArg, UserErrorKey,
};
use eve_sde::TypeId;
use std::collections::{BTreeMap, HashMap};

/// Baseline ISK cost per unit for Planetary Interaction customs office import/export tax.
/// Matches EVE Online PI commodity tier base costs (`spaceportPin.pyj:99-120`, `importExportUI.pyj`):
/// - R0 Raw planetary materials (SDE groups `1032`, `1033`, `1035`, `426`): `5.0` ISK
/// - P1 Basic commodities (SDE group `1042`): `400.0` ISK
/// - P2 Refined commodities (SDE group `1034`): `7_200.0` ISK
/// - P3 Specialized commodities (SDE group `1040`): `60_000.0` ISK
/// - P4 Advanced commodities (SDE group `1041`): `1_200_000.0` ISK
pub fn pi_commodity_tier_base_cost(sde: &eve_sde::SdeRegistry, type_id: TypeId) -> f64 {
    if let Some(t) = sde.types.get(&type_id) {
        match t.group_id {
            1032 | 1033 | 1035 | 426 => return 5.0,
            1042 => return 400.0,
            1034 => return 7_200.0,
            1040 => return 60_000.0,
            1041 => return 1_200_000.0,
            _ => {}
        }
        if let Some(&attr_cost) = t
            .default_attributes
            .get(&1641)
            .or_else(|| t.default_attributes.get(&1640))
            .filter(|&&v| v > 0.0)
        {
            return attr_cost;
        }
        if t.base_price > 0.0 {
            return t.base_price;
        }
    }
    400.0
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PreparedPocoTax {
    tax_isk: f64,
    tax_cents: IskCents,
    player_share: IskCents,
    orbital_tid: TypeId,
    credit_corp: bool,
}

fn ensure_character_can_pay_tax_fault(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    tax_cents: IskCents,
) -> Result<(), RpcFault> {
    if tax_cents.0 > 0 {
        if let Some(ch) = snap.characters.get(&char_id) {
            if ch.balance.checked_sub(tax_cents).is_none() {
                return Err(RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::NotEnoughMoney,
                    [
                        ("balance", UserErrorArg::IskCents(ch.balance)),
                        ("amount", UserErrorArg::IskCents(tax_cents)),
                    ],
                )));
            }
        }
    }
    Ok(())
}

/// Prepares flat 15% (`1.5 * 0.10`) NPC export fee for Command Center rocket launches,
/// bypassing planetary Customs Office / Skyhook ACLs and crediting zero ISK to corp wallets.
pub(crate) fn prepare_command_center_launch_tax_fault(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    base_value_isk: f64,
) -> Result<PreparedPocoTax, RpcFault> {
    let tax_isk = 0.15 * base_value_isk.max(0.0);
    let tax_cents = IskCents::from_f64_isk(tax_isk);
    ensure_character_can_pay_tax_fault(snap, char_id, tax_cents)?;
    Ok(PreparedPocoTax {
        tax_isk,
        tax_cents,
        player_share: IskCents(0),
        orbital_tid: 2233,
        credit_corp: false,
    })
}

pub(crate) fn prepare_poco_commodity_tax_fault(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    planet_id: i64,
    solar_system_id: u32,
    base_value_isk: f64,
    tax_mult: f64,
) -> Result<PreparedPocoTax, RpcFault> {
    let (player_poco_rate, orbital_tid) =
        resolve_character_orbital_access_and_tax_fault(snap, char_id, planet_id)?;
    let customs_lvl = snap
        .skills
        .get(&char_id)
        .and_then(|m| m.get(&33467))
        .map(|s| s.level.clamp(0, 5))
        .unwrap_or(0);
    let npc_customs_tax_rate = if ctx
        .sde
        .solar_systems
        .get(&solar_system_id)
        .map(|s| s.security_status >= 0.45)
        .unwrap_or(true)
    {
        0.10
    } else {
        0.0
    };
    let tax_isk = tax_mult
        * compute_poco_export_tax(base_value_isk, npc_customs_tax_rate, customs_lvl, player_poco_rate);
    let tax_cents = IskCents::from_f64_isk(tax_isk);
    ensure_character_can_pay_tax_fault(snap, char_id, tax_cents)?;
    let player_share = IskCents::from_f64_isk(tax_mult * base_value_isk * player_poco_rate);
    Ok(PreparedPocoTax {
        tax_isk,
        tax_cents,
        player_share,
        orbital_tid,
        credit_corp: true,
    })
}

pub(crate) fn commit_poco_commodity_tax_fault(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    planet_id: i64,
    tax: PreparedPocoTax,
    journal_note: String,
) -> Result<(), RpcFault> {
    if tax.tax_cents.0 <= 0 {
        return Ok(());
    }
    if let Some(ch) = snap.characters.get_mut(&char_id) {
        let new_bal = ch.balance.checked_sub(tax.tax_cents).ok_or_else(|| {
            RpcFault::client(ClientError::user_with_args(
                UserErrorKey::NotEnoughMoney,
                [
                    ("balance", UserErrorArg::IskCents(ch.balance)),
                    ("amount", UserErrorArg::IskCents(tax.tax_cents)),
                ],
            ))
        })?;
        ch.balance = new_bal;
        let bal_after = ch.balance;
        snap.append_journal(char_id, "CustomOfficeTax", tax.tax_cents, bal_after, journal_note);
    }
    if tax.credit_corp && tax.player_share.0 > 0 {
        if let Some(cfg) = load_orbital_settings(snap, planet_id) {
            if let Some(corp) = snap.corporations.get_mut(&cfg.owner_corp_id) {
                corp.credit_division(1, tax.player_share);
            }
        }
    }
    Ok(())
}

fn map_legacy_poco_fault_for_invbroker(fault: RpcFault) -> BridgeRpcError {
    let err = fault.into_bridge_rpc_error();
    let ce = err
        .client_error
        .as_deref()
        .cloned()
        .unwrap_or_else(|| ClientError::Internal(err.message.clone()));
    match ce.as_user_error().map(|(k, _)| k) {
        Some(UserErrorKey::NotEnoughMoney) => {
            BridgeRpcError::with_client_error("InsufficientFunds", err.message, ce)
        }
        Some(UserErrorKey::PortStandingCheckFail) => {
            BridgeRpcError::with_client_error("CustomsOfficeAccessDenied", err.message, ce)
        }
        _ => err,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_poco_commodity_tax(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    planet_id: i64,
    solar_system_id: u32,
    base_value_isk: f64,
    tax_mult: f64,
    _action_label: &str,
) -> Result<PreparedPocoTax, BridgeRpcError> {
    prepare_poco_commodity_tax_fault(
        ctx,
        snap,
        char_id,
        planet_id,
        solar_system_id,
        base_value_isk,
        tax_mult,
    )
    .map_err(map_legacy_poco_fault_for_invbroker)
}

pub(crate) fn commit_poco_commodity_tax(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    planet_id: i64,
    tax: PreparedPocoTax,
    journal_note: String,
    _action_label: &str,
) -> Result<(), BridgeRpcError> {
    commit_poco_commodity_tax_fault(snap, char_id, planet_id, tax, journal_note)
        .map_err(map_legacy_poco_fault_for_invbroker)
}

fn parse_extractor_heads_rep(rep: Option<&PyRep>) -> Option<Vec<(i64, f64, f64)>> {
    match rep {
        Some(PyRep::List(list) | PyRep::Tuple(list)) => Some(
            list.iter()
                .enumerate()
                .filter_map(|(idx, h)| match h {
                    PyRep::Tuple(t) | PyRep::List(t) if t.len() >= 3 => Some((
                        t[0].as_i64().unwrap_or(idx as i64),
                        t[1].as_f64().unwrap_or(0.0),
                        t[2].as_f64().unwrap_or(0.0),
                    )),
                    PyRep::Tuple(t) | PyRep::List(t) if t.len() == 2 => Some((
                        idx as i64,
                        t[0].as_f64().unwrap_or(0.0),
                        t[1].as_f64().unwrap_or(0.0),
                    )),
                    PyRep::Integer(id) => Some((*id, 0.0, 0.0)),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}

fn handle_planet_mgr_append(
    session: &SessionState,
) -> Result<PyRep, RpcFault> {
    // const-ok: client-side list-like proxy method on bound planetMgr object
    require_pi_character(session)?;
    Ok(PyRep::None)
}

#[inline]
fn arg_fault(err: BridgeRpcError) -> RpcFault {
    RpcFault::internal(InternalFaultKind::InvalidArgument, err.message)
}

struct ParsedLaunchRequest {
    planet_id: i64,
    launch_pin_id: Option<i64>,
    commodities: BTreeMap<TypeId, i32>,
    destination: String,
    is_v24_wire: bool,
}

fn parse_user_launch_commodities_args(
    ctx: &ServerContext,
    bound_planet: Option<i64>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<ParsedLaunchRequest, RpcFault> {
    let (planet_id_opt, launch_args) = match bound_planet {
        Some(bp) => {
            if args.len() >= 3 && matches!(args.get(2), Some(PyRep::Dict(_) | PyRep::KeyVal(_))) {
                (args.first().and_then(|a| a.as_i64()), &args[1..])
            } else if matches!(args.get(1), Some(PyRep::Dict(_) | PyRep::KeyVal(_)))
                || kwargs.contains_key("commoditiesToLaunch")
            {
                (Some(bp), args)
            } else if let Some(first_id) = args.first().and_then(|a| a.as_i64()) {
                if (40_000_000..50_000_000).contains(&first_id) {
                    (Some(first_id), &args[1..])
                } else {
                    (Some(bp), args)
                }
            } else {
                (Some(bp), args)
            }
        }
        None => (
            args.first().and_then(|a| a.as_i64()),
            if args.is_empty() { args } else { &args[1..] },
        ),
    };
    let Some(planet_id) = planet_id_opt else {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "UserLaunchCommodities requires planetID or bound planetMgr moniker",
        ));
    };

    let v24_dict_arg = kwargs
        .get("commoditiesToLaunch")
        .or_else(|| {
            launch_args
                .get(1)
                .filter(|a| matches!(a, PyRep::Dict(_) | PyRep::KeyVal(_)))
        });
    if let Some(comms_rep) = v24_dict_arg {
        let lrpc = crate::router::RpcArgs::positional(launch_args);
        let pin_id = if let Some(kw_pin) = kwargs.get("commandPinID").and_then(PyRep::as_i64) {
            (kw_pin > 0).then_some(kw_pin)
        } else {
            lrpc.opt_positive_i64(0, "commandPinID").map_err(arg_fault)?
        }
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                "UserLaunchCommodities requires a positive commandPinID",
            )
        })?;
        let raw_map = parse_pi_commodities_map_fault(comms_rep)?;
        if raw_map.is_empty() {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::PleaseSelectCommoditiesToLaunch,
            )));
        }
        let mut commodities = BTreeMap::new();
        for (tid, qty) in raw_map {
            ensure_valid_pi_commodity_type_fault(&ctx.sde, tid)?;
            let qty_i32 = i32::try_from(qty).map_err(|_| {
                RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!(
                        "Commodity quantity {qty} is invalid or exceeds maximum stack size ({})",
                        i32::MAX
                    ),
                )
            })?;
            commodities.insert(tid, qty_i32);
        }
        let raw_dest = kwargs
            .get("destination")
            .and_then(PyRep::as_str)
            .or_else(|| launch_args.get(2).and_then(PyRep::as_str));
        let is_import = matches!(raw_dest, Some("ImportToColony" | "Import"));
        let destination = if is_import {
            raw_dest.unwrap_or("ImportToColony").to_string()
        } else {
            "CommandCenterLaunch".to_string()
        };
        let is_v24_wire = !is_import;
        return Ok(ParsedLaunchRequest {
            planet_id,
            launch_pin_id: Some(pin_id),
            commodities,
            destination,
            is_v24_wire,
        });
    }

    let lrpc = crate::router::RpcArgs::positional(launch_args);
    let (launch_pin_id, type_id, qty, destination) = if launch_args.len() >= 3
        && launch_args.get(2).and_then(|a| a.as_i64()).is_some()
        && launch_args.get(3).is_some()
    {
        let pid = lrpc.opt_positive_i64(0, "launchPinID").map_err(arg_fault)?;
        let tid = lrpc.req_u32(1, "typeID").map_err(arg_fault)? as TypeId;
        let q = lrpc.opt_positive_i64(2, "quantity").map_err(arg_fault)?.unwrap_or(1) as u64;
        (pid, tid, q, "CommandCenterLaunch".to_string())
    } else if launch_args.len() >= 3 && launch_args.get(2).and_then(|a| a.as_str()).is_some() {
        let tid = lrpc.req_u32(0, "typeID").map_err(arg_fault)? as TypeId;
        let q = lrpc.opt_positive_i64(1, "quantity").map_err(arg_fault)?.unwrap_or(1) as u64;
        let dest = lrpc
            .opt_str_max(2, "destination", 64, 256)
            .map_err(arg_fault)?
            .unwrap_or("Storage")
            .to_string();
        (None, tid, q, dest)
    } else if launch_args.len() >= 3 {
        let pid = lrpc.opt_positive_i64(0, "launchPinID").map_err(arg_fault)?;
        let tid = lrpc.req_u32(1, "typeID").map_err(arg_fault)? as TypeId;
        let q = lrpc.opt_positive_i64(2, "quantity").map_err(arg_fault)?.unwrap_or(1) as u64;
        (pid, tid, q, "CommandCenterLaunch".to_string())
    } else {
        let tid = lrpc.req_u32(0, "typeID").map_err(arg_fault)? as TypeId;
        let q = lrpc.opt_positive_i64(1, "quantity").map_err(arg_fault)?.unwrap_or(1) as u64;
        let dest = lrpc
            .opt_str_max(2, "destination", 64, 256)
            .map_err(arg_fault)?
            .unwrap_or("Storage")
            .to_string();
        (None, tid, q, dest)
    };
    if type_id == 0 {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "UserLaunchCommodities requires commodity typeID",
        ));
    }
    ensure_valid_pi_commodity_type_fault(&ctx.sde, type_id)?;
    let qty_i32 = i32::try_from(qty)
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                format!(
                    "Commodity quantity {qty} is invalid or exceeds maximum stack size ({})",
                    i32::MAX
                ),
            )
        })?;
    Ok(ParsedLaunchRequest {
        planet_id,
        launch_pin_id,
        commodities: BTreeMap::from([(type_id, qty_i32)]),
        destination,
        is_v24_wire: false,
    })
}

fn is_orbital_or_structure_item(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    it: &eve_db::InventoryItemRecord,
) -> bool {
    snap.structures.contains_key(&it.item_id)
        || matches!(it.type_id, 2233 | 3962 | 4318 | 81080)
        || ctx
            .sde
            .types
            .get(&it.type_id)
            .is_some_and(|t| t.category_id == 46 || matches!(t.group_id, 1025 | 1106 | 4736))
}

fn is_launch_container_type(ctx: &ServerContext, type_id: TypeId) -> bool {
    matches!(type_id, 23 | 2263 | 72_075)
        || ctx
            .sde
            .types
            .get(&type_id)
            .is_some_and(|t| t.category_id == 2 && matches!(t.group_id, 12 | 1975))
}

fn resolve_planetary_launch_planet(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    it: &eve_db::InventoryItemRecord,
) -> Option<i64> {
    if is_orbital_or_structure_item(ctx, snap, it) || !is_launch_container_type(ctx, it.type_id) {
        return None;
    }
    if let Some(pid) = snap
        .sp6_lifecycle
        .space_object_meta
        .get(&it.item_id)
        .and_then(|m| m.planet_id)
    {
        return Some(pid);
    }
    (it.flag != InventoryFlag::Hangar && (40_000_000..50_000_000).contains(&it.location_id))
        .then_some(it.location_id)
}

fn spawn_pi_launch_canister(
    ctx: &ServerContext,
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    planet_id: i64,
    solar_system_id: u32,
    container_type_id: TypeId,
    commodities: &BTreeMap<TypeId, i32>,
    now_unix: u64,
) -> (i64, [f64; 3]) {
    let launch_pos = ctx
        .sde
        .celestials_in_system(solar_system_id)
        .into_iter()
        .find(|c| c.celestial_id == planet_id)
        .map(|c| {
            let offset = c.radius.max(1_000_000.0) + 150_000.0;
            [
                c.position.x + offset,
                c.position.y + 25_000.0,
                c.position.z - 15_000.0,
            ]
        })
        .unwrap_or([1.5e10, 2.5e8, -1.5e8]);
    snap.next_entity_id += 1;
    let canister_id = snap.next_entity_id;
    snap.items.insert(
        canister_id,
        InventoryItemRecord {
            item_id: canister_id,
            type_id: container_type_id,
            owner_id: char_id,
            location_id: solar_system_id as i64,
            flag: InventoryFlag::None,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        },
    );
    for (&type_id, &qty_i32) in commodities {
        snap.next_entity_id += 1;
        let commodity_item_id = snap.next_entity_id;
        snap.items.insert(
            commodity_item_id,
            InventoryItemRecord {
                item_id: commodity_item_id,
                type_id,
                owner_id: char_id,
                location_id: canister_id,
                flag: InventoryFlag::Hangar,
                quantity: qty_i32,
                singleton: false,
                is_blueprint_copy: false,
                version: 1,
                ..Default::default()
            },
        );
    }
    snap.item_positions.insert(canister_id, launch_pos);
    let meta = snap
        .sp6_lifecycle
        .space_object_meta
        .entry(canister_id)
        .or_default();
    meta.created_unix = Some(now_unix);
    meta.planet_id = Some(planet_id);
    (canister_id, launch_pos)
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a crate::router::BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(std::future::ready(handle_pi_orbitals(
        ctx,
        session,
        service,
        method,
        args,
        kwargs,
        bound_entry,
    )))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("planetMgr", "Flush", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "UpgradeCommandCenter", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "UserTransferCommodities", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "UserLaunchCommodities", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetMyLaunchesDetails", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "DeleteLaunch", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "CancelInstallProgram", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "RevertChanges", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "StartTicking", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetProgramResultInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetLocalDistributionReport", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "append", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "celestialIndex", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "colonies", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "id", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "planetID", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "ImportExportWithPlanet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

pub fn handle_pi_orbitals(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if (service, method) == ("invbroker", "ImportExportWithPlanet") {
        return Some(handle_import_export_with_planet(
            ctx,
            session,
            bound_entry,
            args,
            kwargs,
        ));
    }
    handle_pi_orbitals_fault(ctx, session, service, method, args, kwargs, bound_entry)
        .map(|res| res.map_err(RpcFault::into_bridge_rpc_error))
}

pub(crate) fn handle_pi_orbitals_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
) -> Option<Result<PyRep, RpcFault>> {
    let bound_planet = bound_entry.and_then(|b| (b.service == "planetMgr").then_some(b.object_id));

    if let Some(res) = crate::services::industry_pi::pi_orbitals_gm::handle_pi_orbitals_gm_fault(
        ctx, session, service, method, args, kwargs, bound_entry,
    ) {
        return Some(res);
    }

    match (service, method) {
        ("planetMgr", "Flush") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if args.len() > 2 {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "Flush accepts at most (planetID, [planetHarvesterOrResourceTypeID])",
                )));
            }
            let (planet_id_opt, requested_arg) = match bound_planet {
                Some(bp) => {
                    if let Some(first_arg) = args.first() {
                        if let Some(id) = first_arg.as_i64() {
                            if (40_000_000..50_000_000).contains(&id) {
                                (Some(id), args.get(1))
                            } else {
                                (Some(bp), Some(first_arg))
                            }
                        } else {
                            (Some(bp), Some(first_arg))
                        }
                    } else {
                        (Some(bp), None)
                    }
                }
                None => (args.first().and_then(|a| a.as_i64()), args.get(1)),
            };
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "Flush requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let requested_resource_or_pin = match requested_arg {
                None => None,
                Some(arg) => {
                    let Some(raw_id) = arg
                        .as_i64()
                        .filter(|&id| id > 0 && id <= i64::from(u32::MAX))
                        .map(|id| id as u32)
                        .filter(|id| {
                            ctx.sde
                                .types
                                .get(id)
                                .map(|t| {
                                    t.group_id == 1026 || matches!(t.group_id, 1032 | 1033 | 1035)
                                })
                                .unwrap_or(false)
                        })
                    else {
                        return Some(Err(RpcFault::internal(
                            InternalFaultKind::InvalidArgument,
                            "Flush optional second argument must be a valid planet extractor pin or raw P0 resource typeID",
                        )));
                    };
                    Some(raw_id)
                }
            };
            let current_sys_id = session.solar_system_id;
            let (link_pg, link_cpu) = compute_pi_link_cost(150.0, 1);
            let now_unix = ctx.now_unix();

            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let (_cc_level, _pins_count, col_sys_id) = {
                    let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)) else {
                        return Err(RpcFault::internal(
                            InternalFaultKind::NotFound,
                            format!(
                                "No planetary colony found for character {char_id} on planet {planet_id}"
                            ),
                        ));
                    };
                    if current_sys_id != Some(col.solar_system_id) {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::CannotExportNotInSameSolarSystem,
                        )));
                    }
                    (
                        col.command_center_level,
                        col.pins_count,
                        col.solar_system_id,
                    )
                };

                let (p0_type_id, cycle_secs, p0_qty_per_pin, p0_unit_tax_value) =
                    resolve_sde_planet_p0_extraction_fault(
                        ctx,
                        col_sys_id,
                        planet_id,
                        requested_resource_or_pin,
                    )?;
                let mut net = load_pi_network(snap, char_id, planet_id, _cc_level);
                let is_ext_pin = |p: &PiPinState| {
                    p.type_id == 2848
                        || p.type_id == 3060
                        || ctx
                            .sde
                            .types
                            .get(&p.type_id)
                            .map(|t| t.group_id == 1026 || t.group_id == 1063)
                            .unwrap_or(false)
                };
                let total_ext = net.pins.iter().filter(|p| is_ext_pin(p)).count();
                let extractor_pins = if total_ext > 0 {
                    net.pins
                        .iter()
                        .filter(|p| is_ext_pin(p) && !p.expiry_time_unix.is_some_and(|exp| now_unix >= exp))
                        .count() as u32
                } else {
                    1
                };
                let base_produced_qty = p0_qty_per_pin.saturating_mul(u64::from(extractor_pins));
                let yield_scale =
                    crate::services::industry_pi::pi_resource_helpers::planet_resource_yield_scale(
                        &ctx.sde,
                        snap,
                        planet_id,
                        p0_type_id,
                        now_unix,
                    );
                let raw_produced_qty = if base_produced_qty > 0 {
                    ((base_produced_qty as f64) * yield_scale).round().max(1.0) as u64
                } else {
                    0
                };
                let ext_idx = net
                    .pins
                    .iter()
                    .position(|p| {
                        p.type_id == 2848
                            || p.type_id == 3060
                            || ctx
                                .sde
                                .types
                                .get(&p.type_id)
                                .map(|t| t.group_id == 1026 || t.group_id == 1063)
                                .unwrap_or(false)
                    })
                    .or_else(|| {
                        net.pins
                            .iter()
                            .position(|p| is_storage_or_cc_or_launchpad_pin(&ctx.sde, p.type_id))
                    });
                let p0_vol_per_unit = ctx
                    .sde
                    .types
                    .get(&p0_type_id)
                    .map(|t| t.volume.max(0.01))
                    .unwrap_or(0.38);
                let produced_qty = if let Some(idx) = ext_idx {
                    let cap_m3 = pin_storage_capacity_m3(&ctx.sde, net.pins[idx].type_id);
                    let cur_vol = pin_contents_volume_m3(&ctx.sde, &net.pins[idx]);
                    let avail_m3 = (cap_m3 - cur_vol).max(0.0);
                    let max_units = (avail_m3 / p0_vol_per_unit).floor() as u64;
                    raw_produced_qty.min(max_units)
                } else {
                    raw_produced_qty
                };
                let _produced_qty_i32 =
                    i32::try_from(produced_qty).map_err(|_| {
                        RpcFault::internal(
                            InternalFaultKind::InvariantViolation,
                            format!(
                                "Extracted quantity {produced_qty} overflows i32 inventory stack"
                            ),
                        )
                    })?;

                {
                    let col = snap
                        .planetary_colonies
                        .get(&(char_id, planet_id))
                        .expect("colony checked above");
                    if col.last_extracted_unix > 0
                        && now_unix < col.last_extracted_unix.saturating_add(cycle_secs)
                    {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::CannotInstallExtractorNotReady,
                        )));
                    }
                }

                let (player_poco_rate, _) =
                    resolve_character_orbital_access_and_tax_fault(snap, char_id, planet_id)?;
                let customs_code_expertise_level = snap
                    .skills
                    .get(&char_id)
                    .and_then(|m| m.get(&33467))
                    .map(|s| s.level.clamp(0, 5))
                    .unwrap_or(0);
                let npc_customs_tax_rate = if ctx
                    .sde
                    .solar_systems
                    .get(&col_sys_id)
                    .map(|s| s.security_status >= 0.45)
                    .unwrap_or(true)
                {
                    0.10
                } else {
                    0.0
                };
                let tax_base = p0_unit_tax_value * (produced_qty as f64);
                let export_tax = if ext_idx.is_some() {
                    0.0
                } else {
                    compute_poco_export_tax(
                        tax_base,
                        npc_customs_tax_rate,
                        customs_code_expertise_level,
                        player_poco_rate,
                    )
                };
                let tax_cents = IskCents::from_f64_isk(export_tax);
                if tax_cents.0 > 0 {
                    if let Some(ch) = snap.characters.get_mut(&char_id) {
                        let new_bal =
                            ch.balance
                                .checked_sub(tax_cents)
                                .ok_or_else(|| {
                                    RpcFault::client(ClientError::user_with_args(
                                        UserErrorKey::NotEnoughMoney,
                                        [
                                            ("balance", UserErrorArg::IskCents(ch.balance)),
                                            ("amount", UserErrorArg::IskCents(tax_cents)),
                                        ],
                                    ))
                                })?;
                        ch.balance = new_bal;
                        let bal_after = ch.balance;
                        snap.append_journal(
                            char_id,
                            "CustomOfficeTax",
                            tax_cents,
                            bal_after,
                            format!("POCO export tax for flush on planet {planet_id}"),
                        );
                    }
                    if let Some(cfg) = load_orbital_settings(snap, planet_id) {
                        let player_share = IskCents::from_f64_isk(tax_base * player_poco_rate);
                        if let Some(corp) = snap.corporations.get_mut(&cfg.owner_corp_id) {
                            corp.credit_division(1, player_share);
                        }
                    }
                }

                let delivered_item_id = if let Some(idx) = ext_idx {
                    let pid = net.pins[idx].pin_id;
                    if produced_qty > 0 {
                        *net.pins[idx].contents.entry(p0_type_id).or_insert(0) += produced_qty;
                    }
                    save_pi_network(snap, char_id, planet_id, &net);
                    pid
                } else {
                    if let Some(col_mut) = snap.planetary_colonies.get_mut(&(char_id, planet_id)) {
                        *col_mut.extracted_commodities.entry(p0_type_id).or_insert(0) +=
                            produced_qty;
                    }
                    planet_id
                };
                if produced_qty > 0 {
                    crate::services::industry_pi::pi_resource_helpers::record_planet_colony_extraction(
                        &ctx.sde,
                        snap,
                        planet_id,
                        &HashMap::from([(p0_type_id, produced_qty)]),
                        now_unix,
                    );
                }

                let col = snap
                    .planetary_colonies
                    .get_mut(&(char_id, planet_id))
                    .expect("colony checked above");
                col.last_extracted_unix = now_unix;
                let total_stored = col.extracted_commodities.get(&p0_type_id).copied().unwrap_or(0);

                Ok((
                    p0_type_id,
                    produced_qty,
                    total_stored,
                    delivered_item_id,
                    export_tax,
                    cycle_secs,
                ))
            });

            match res {
                Ok((
                    p0_type_id,
                    produced_qty,
                    total_stored,
                    delivered_item_id,
                    export_tax,
                    cycle_secs,
                )) => Some(Ok(PyRep::keyval([
                    ("planetID", PyRep::Integer(planet_id)),
                    ("cycleTimeSeconds", PyRep::Integer(cycle_secs as i64)),
                    ("producedTypeID", PyRep::Integer(p0_type_id as i64)),
                    ("producedQuantity", PyRep::Integer(produced_qty as i64)),
                    ("totalStoredQuantity", PyRep::Integer(total_stored as i64)),
                    ("deliveredItemID", PyRep::Integer(delivered_item_id)),
                    ("linkPowergrid", PyRep::Real(link_pg)),
                    ("linkCPU", PyRep::Real(link_cpu)),
                    ("pocoExportTaxISK", PyRep::Real(export_tax)),
                ]))),
                Err(e) => Some(Err(e)),
            }
        }

        ("planetMgr", "UpgradeCommandCenter") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (planet_id_opt, target_level_opt) = match bound_planet {
                Some(bp) => {
                    if (40_000_000..50_000_000).contains(&args.first().and_then(|a| a.as_i64()).unwrap_or(0)) && args.len() >= 2 {
                        (args.first().and_then(|a| a.as_i64()), args.get(1).and_then(|a| a.as_i64()))
                    } else {
                        (Some(bp), args.first().and_then(|a| a.as_i64()))
                    }
                }
                None => (args.first().and_then(|a| a.as_i64()), args.get(1).and_then(|a| a.as_i64())),
            };
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UpgradeCommandCenter requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let Some(target_level_raw) = target_level_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UpgradeCommandCenter requires target upgrade level (1..=5)",
                )));
            };
            if !(1..=5).contains(&target_level_raw) {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Target level {target_level_raw} must be in range 1..=5"),
                )));
            }
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                upgrade_command_center_logic_fault(snap, char_id, planet_id, target_level_raw as u8)
            });
            Some(res)
        }

        // Processor cycles, storage overflow, and Expedited Transfer (`feat:pi.factory-cycles`, `feat:pi.storage-overflow`, `feat:pi.expedited-transfer`)
        ("planetMgr", "UserTransferCommodities") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (planet_id_opt, xfer_args) = if matches!(args.first(), Some(PyRep::List(_))) {
                (bound_planet, args)
            } else if args.first().and_then(PyRep::as_i64).is_some()
                && matches!(args.get(1), Some(PyRep::List(_)))
            {
                (args.first().and_then(PyRep::as_i64), &args[1..])
            } else {
                (bound_planet.or_else(|| args.first().and_then(|a| a.as_i64())), args)
            };
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UserTransferCommodities requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                user_transfer_commodities_logic_fault(ctx, snap, char_id, planet_id, xfer_args, kwargs)
            });
            Some(res)
        }

        // Launchpad export/import via Customs Office or Skyhook, or V24 Command Center launch (`feat:pi.launch`, `feat:pi.customs-office`, `feat:pi.skyhook-pi`)
        ("planetMgr", "UserLaunchCommodities") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let req = match parse_user_launch_commodities_args(ctx, bound_planet, args, kwargs) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id = req.planet_id;
            let (&first_tid, &first_qty_i32) = req.commodities.iter().next().expect("non-empty commodities");
            let first_qty = first_qty_i32 as u64;
            let current_sys_id = session.solar_system_id;
            let now_unix = ctx.now_unix();
            let container_type_id: TypeId = ctx
                .sde
                .types
                .values()
                .find(|t| t.name.eq_ignore_ascii_case("Planetary Launch Container"))
                .or_else(|| ctx.sde.types.values().find(|t| t.name.contains("Planetary Launch")))
                .map(|t| t.type_id)
                .unwrap_or(27_912);

            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)).cloned() else {
                    let key = if req.destination == "ImportToColony" || req.destination == "Import" {
                        UserErrorKey::CannotImportNoColony
                    } else {
                        UserErrorKey::CannotExportNoColony
                    };
                    return Err(RpcFault::client(ClientError::user(key)));
                };

                let mut total_vol_m3 = 0.0_f64;
                let mut total_base_value = 0.0_f64;
                let mut total_qty = 0_u64;
                for (&tid, &qty_i32) in &req.commodities {
                    let qty = qty_i32 as u64;
                    let unit_vol = ctx
                        .sde
                        .types
                        .get(&tid)
                        .map(|t| t.volume.max(0.005))
                        .unwrap_or(0.38);
                    let unit_base = pi_commodity_tier_base_cost(&ctx.sde, tid);
                    total_vol_m3 += unit_vol * (qty as f64);
                    total_base_value += unit_base * (qty as f64);
                    total_qty = total_qty.saturating_add(qty);
                }

                if req.destination == "ImportToColony" || req.destination == "Import" {
                    if current_sys_id != Some(col.solar_system_id) {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::CannotImportNotInSameSolarSystem,
                        )));
                    }
                    if session.station_id.is_some() || session.structure_id.is_some() {
                        return Err(RpcFault::internal(
                            InternalFaultKind::InvalidState,
                            format!(
                                "Orbital transfer via {} requires caller to be undocked in space",
                                req.destination
                            ),
                        ));
                    }
                    let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                    let target_idx = req
                        .launch_pin_id
                        .and_then(|pid| net.pins.iter().position(|p| p.pin_id == pid))
                        .or_else(|| net.pins.iter().position(|p| is_launchpad_pin(&ctx.sde, p.type_id)))
                        .or_else(|| net.pins.iter().position(|p| is_storage_pin(&ctx.sde, p.type_id)))
                        .or_else(|| net.pins.iter().position(|p| is_command_center_pin(&ctx.sde, p.type_id)))
                        .ok_or_else(|| {
                            RpcFault::client(ClientError::user(UserErrorKey::PinDoesNotExist))
                        })?;

                    let target_cap_m3 = pin_storage_capacity_m3(&ctx.sde, net.pins[target_idx].type_id);
                    let target_curr_vol = pin_contents_volume_m3(&ctx.sde, &net.pins[target_idx]);
                    if target_curr_vol + total_vol_m3 > target_cap_m3 + 1e-6 {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::CannotImportNotEnoughWarehouseSpace,
                        )));
                    }
                    let mut planned_imports = Vec::with_capacity(req.commodities.len());
                    for (&tid, &qty_i32) in &req.commodities {
                        let qty = qty_i32 as u64;
                        let existing_pin_qty =
                            net.pins[target_idx].contents.get(&tid).copied().unwrap_or(0);
                        let new_pin_qty =
                            existing_pin_qty.checked_add(qty).ok_or_else(|| {
                                RpcFault::internal(
                                    InternalFaultKind::InvalidArgument,
                                    "Target pin commodity quantity overflow",
                                )
                            })?;
                        let import_plan = plan_pi_import_consumptions_fault(
                            snap,
                            char_id,
                            planet_id,
                            tid,
                            qty,
                            session.ship_id,
                            session.station_id,
                            session.structure_id,
                        )?;
                        planned_imports.push((tid, new_pin_qty, import_plan));
                    }
                    let poco_tax = prepare_poco_commodity_tax_fault(
                        ctx,
                        snap,
                        char_id,
                        planet_id,
                        col.solar_system_id,
                        total_base_value,
                        0.5,
                    )?;

                    for (_, _, import_plan) in &planned_imports {
                        apply_pi_import_consumptions_fault(snap, char_id, import_plan)?;
                    }
                    commit_poco_commodity_tax_fault(
                        snap,
                        char_id,
                        planet_id,
                        poco_tax,
                        format!(
                            "POCO import tax for {total_qty} units on planet {planet_id}"
                        ),
                    )?;

                    for (tid, new_pin_qty, _) in planned_imports {
                        net.pins[target_idx].contents.insert(tid, new_pin_qty);
                    }
                    save_pi_network(snap, char_id, planet_id, &net);

                    return Ok((
                        total_qty,
                        poco_tax.tax_isk,
                        poco_tax.tax_isk,
                        poco_tax.orbital_tid,
                        0_i64,
                        col.solar_system_id,
                        [0.0; 3],
                    ));
                }

                let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let launch_pin_idx = if let Some(pid) = req.launch_pin_id {
                    let idx = net.pins.iter().position(|p| p.pin_id == pid).ok_or_else(|| {
                        RpcFault::client(ClientError::user(UserErrorKey::PinDoesNotExist))
                    })?;
                    let pin_tid = net.pins[idx].type_id;
                    let valid_pin = if req.is_v24_wire {
                        is_command_center_pin(&ctx.sde, pin_tid) || is_launchpad_pin(&ctx.sde, pin_tid)
                    } else {
                        is_storage_or_cc_or_launchpad_pin(&ctx.sde, pin_tid)
                    };
                    if !valid_pin {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::InvalidPinType,
                        )));
                    }
                    idx
                } else {
                    net.pins
                        .iter()
                        .position(|p| is_storage_or_cc_or_launchpad_pin(&ctx.sde, p.type_id) && p.contents.get(&first_tid).copied().unwrap_or(0) >= first_qty)
                        .or_else(|| net.pins.iter().position(|p| is_storage_or_cc_or_launchpad_pin(&ctx.sde, p.type_id)))
                        .ok_or_else(|| {
                            RpcFault::client(ClientError::user(UserErrorKey::PinDoesNotExist))
                        })?
                };

                let is_cc_pin = is_command_center_pin(&ctx.sde, net.pins[launch_pin_idx].type_id);
                let is_cc = if req.is_v24_wire {
                    is_cc_pin
                } else {
                    req.destination == "CommandCenterLaunch" || req.destination == "CommandCenter"
                };
                if !is_cc && current_sys_id != Some(col.solar_system_id) {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::CannotExportNotInSameSolarSystem,
                    )));
                }
                if !is_cc
                    && (req.is_v24_wire || req.destination != "Hangar")
                    && (session.station_id.is_some() || session.structure_id.is_some())
                {
                    return Err(RpcFault::internal(
                        InternalFaultKind::InvalidState,
                        format!(
                            "Orbital launch via {} requires caller to be undocked in space",
                            req.destination
                        ),
                    ));
                }

                if req.is_v24_wire {
                    let last_launch = net.pins[launch_pin_idx].last_launch_unix;
                    if last_launch > 0 && now_unix < last_launch.saturating_add(60) {
                        if is_cc_pin {
                            return Err(RpcFault::client(ClientError::user(
                                UserErrorKey::CannotLaunchCommandPinNotReady,
                            )));
                        }
                        let rem_secs = last_launch.saturating_add(60).saturating_sub(now_unix);
                        let rem_ticks = i64::try_from(rem_secs).unwrap_or(0).saturating_mul(10_000_000);
                        return Err(RpcFault::client(ClientError::user_with_args(
                            UserErrorKey::CannotImportExportActionsThrottled,
                            [("remainingTime", UserErrorArg::Int(rem_ticks))],
                        )));
                    }
                }
                if req.is_v24_wire
                    || req.destination == "CustomsOffice"
                    || req.destination == "Skyhook"
                    || req.destination == "Hangar"
                    || is_cc
                {
                    let max_vol = if is_cc { 500.0 } else { 10_000.0 };
                    if total_vol_m3 > max_vol + 1e-6 {
                        return Err(RpcFault::client(ClientError::user(
                            UserErrorKey::CannotExportNotEnoughSpace,
                        )));
                    }
                }

                for (&tid, &qty_i32) in &req.commodities {
                    let qty = qty_i32 as u64;
                    let available = net.pins[launch_pin_idx].contents.get(&tid).copied().unwrap_or(0);
                    if available < qty {
                        return Err(RpcFault::client(ClientError::user_with_args(
                            UserErrorKey::CannotExportCommodityNotEnough,
                            [
                                ("desired", UserErrorArg::Int(qty as i64)),
                                ("typeName", UserErrorArg::TypeId(i64::from(tid))),
                                ("contained", UserErrorArg::Int(available as i64)),
                            ],
                        )));
                    }
                }

                let mut export_tax_isk = 0.0_f64;
                let mut orbital_tid: TypeId = 2233;
                if is_cc {
                    let cc_tax = prepare_command_center_launch_tax_fault(
                        snap,
                        char_id,
                        total_base_value,
                    )?;
                    export_tax_isk = cc_tax.tax_isk;
                    commit_poco_commodity_tax_fault(
                        snap,
                        char_id,
                        planet_id,
                        cc_tax,
                        format!("Command Center export tax on planet {planet_id}"),
                    )?;
                } else if req.is_v24_wire
                    || req.destination == "CustomsOffice"
                    || req.destination == "Skyhook"
                    || req.destination == "Hangar"
                {
                    let poco_tax = prepare_poco_commodity_tax_fault(
                        ctx,
                        snap,
                        char_id,
                        planet_id,
                        col.solar_system_id,
                        total_base_value,
                        1.0,
                    )?;
                    orbital_tid = poco_tax.orbital_tid;
                    export_tax_isk = poco_tax.tax_isk;
                    commit_poco_commodity_tax_fault(
                        snap,
                        char_id,
                        planet_id,
                        poco_tax,
                        format!("POCO export tax on planet {planet_id}"),
                    )?;
                }

                let mut created_launch_id = 0_i64;
                let mut launch_pos = [0.0_f64; 3];
                if req.is_v24_wire
                    || matches!(
                        req.destination.as_str(),
                        "Hangar" | "CustomsOffice" | "Skyhook" | "CommandCenterLaunch" | "CommandCenter"
                    )
                {
                    for (&tid, &qty_i32) in &req.commodities {
                        let qty = qty_i32 as u64;
                        if let Some(c) = net.pins[launch_pin_idx].contents.get_mut(&tid) {
                            if *c <= qty {
                                net.pins[launch_pin_idx].contents.remove(&tid);
                            } else {
                                *c -= qty;
                            }
                        }
                    }
                    if req.is_v24_wire {
                        net.pins[launch_pin_idx].last_launch_unix = now_unix;
                    }
                    save_pi_network(snap, char_id, planet_id, &net);

                    if req.destination == "Hangar" && !req.is_v24_wire {
                        snap.next_entity_id += 1;
                        let nid = snap.next_entity_id;
                        created_launch_id = nid;
                        snap.items.insert(
                            nid,
                            InventoryItemRecord {
                                item_id: nid,
                                type_id: first_tid,
                                owner_id: char_id,
                                location_id: col.planet_id,
                                flag: InventoryFlag::Hangar,
                                quantity: first_qty_i32,
                                singleton: false,
                                is_blueprint_copy: false,
                                version: 1,
                                ..Default::default()
                            },
                        );
                    } else {
                        let (canister_id, pos) = spawn_pi_launch_canister(
                            ctx,
                            snap,
                            char_id,
                            planet_id,
                            col.solar_system_id,
                            container_type_id,
                            &req.commodities,
                            now_unix,
                        );
                        created_launch_id = canister_id;
                        launch_pos = pos;
                    }
                }
                Ok((
                    total_qty,
                    export_tax_isk,
                    0.0,
                    orbital_tid,
                    created_launch_id,
                    col.solar_system_id,
                    launch_pos,
                ))
            });

            match res {
                Ok((routed, export_tax_isk, import_tax_isk, orbital_tid, created_launch_id, col_sys_id, launch_pos)) => {
                    if created_launch_id > 0 && (req.is_v24_wire || req.destination != "Hangar") {
                        ctx.emit_typed(
                            crate::router::NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnPILaunchesChange,
                        );
                        if let Some(sys_handle) = ctx.systems.get_handle(col_sys_id) {
                            let container_sde = ctx.sde.types.get(&container_type_id);
                            let (group_id, category_id, radius, mass) = container_sde
                                .map(|t| (t.group_id, t.category_id, t.radius.max(20.0), t.mass.max(1_000.0)))
                                .unwrap_or((12, 2, 25.0, 1_000.0));
                            sys_handle.try_spawn_ball_with_meta(
                                eve_destiny::Ball {
                                    id: created_launch_id,
                                    type_id: container_type_id,
                                    position: glam::DVec3::from_array(launch_pos),
                                    velocity: glam::DVec3::ZERO,
                                    max_velocity: 0.0,
                                    inertia: 1.0,
                                    mass,
                                    radius,
                                    speed_fraction: 0.0,
                                    mode: eve_destiny::MovementMode::Stop,
                                },
                                eve_destiny::CombatState::default(),
                                eve_destiny::SlimItemMeta {
                                    group_id,
                                    category_id,
                                    owner_id: char_id,
                                    char_id: None,
                                    corp_id: -1,
                                    alliance_id: -1,
                                    security_status: 0.0,
                                    is_cloaked: false,
                                    name: container_sde
                                        .map(|t| t.name.clone())
                                        .filter(|n| !n.is_empty()),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    if req.is_v24_wire {
                        Some(Ok(PyRep::Integer(ctx.now_blueos_filetime_ticks())))
                    } else {
                        Some(Ok(PyRep::keyval([
                            ("launchID", PyRep::Integer(created_launch_id)),
                            ("planetID", PyRep::Integer(planet_id)),
                            ("orbitalTypeID", PyRep::Integer(orbital_tid as i64)),
                            ("commodityTypeID", PyRep::Integer(first_tid as i64)),
                            ("routedQuantity", PyRep::Integer(routed as i64)),
                            ("destination", PyRep::String(req.destination)),
                            ("exportTaxISK", PyRep::Real(export_tax_isk)),
                            ("importTaxISK", PyRep::Real(import_tax_isk)),
                        ])))
                    }
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("planetMgr", "GetMyLaunchesDetails") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let filter_planet = bound_planet.or_else(|| {
                args.first()
                    .and_then(|a| a.as_i64())
                    .filter(|&id| (40_000_000..50_000_000).contains(&id))
            });
            let session_sys_id = session.solar_system_id.map(i64::from).unwrap_or(0);
            let launches = ctx.db.with_snapshot(|snap| {
                snap.items
                    .values()
                    .filter_map(|it| {
                        if it.owner_id != char_id {
                            return None;
                        }
                        let meta = snap.sp6_lifecycle.space_object_meta.get(&it.item_id);
                        let launch_planet = resolve_planetary_launch_planet(ctx, snap, it)?;
                        if filter_planet.is_some_and(|p| launch_planet != p) {
                            return None;
                        }
                        let sys_id = if (30_000_000..=34_000_000).contains(&it.location_id) {
                            it.location_id
                        } else {
                            snap.planetary_colonies
                                .get(&(char_id, launch_planet))
                                .map(|c| c.solar_system_id as i64)
                                .or_else(|| {
                                    ctx.sde
                                        .solar_systems
                                        .values()
                                        .find(|s| s.planet_ids.contains(&launch_planet))
                                        .map(|s| s.solar_system_id as i64)
                                })
                                .unwrap_or(session_sys_id)
                        };
                        let launch_ts = crate::sp6_lifecycle::unix_to_filetime(
                            meta.and_then(|m| m.created_unix).unwrap_or(now_unix),
                        );
                        let mut contents = snap
                            .items
                            .values()
                            .filter(|c| c.location_id == it.item_id)
                            .collect::<Vec<_>>();
                        contents.sort_by_key(|c| (c.type_id, c.item_id));
                        let mut total_comm_qty = 0_i64;
                        let mut grouped_comms = BTreeMap::<TypeId, i64>::new();
                        for c in &contents {
                            let q = i64::from(c.quantity.max(0));
                            total_comm_qty = total_comm_qty.saturating_add(q);
                            *grouped_comms.entry(c.type_id).or_default() += q;
                        }
                        let mut commodities_dict = Vec::with_capacity(grouped_comms.len());
                        for (tid, qty) in &grouped_comms {
                            commodities_dict.push((
                                PyRep::Integer(i64::from(*tid)),
                                PyRep::Integer(*qty),
                            ));
                        }
                        let (comm_tid, comm_qty) = if let Some(first_c) = contents.first() {
                            (first_c.type_id, total_comm_qty)
                        } else {
                            (it.type_id, i64::from(it.quantity))
                        };
                        let pos = snap
                            .item_positions
                            .get(&it.item_id)
                            .copied()
                            .unwrap_or([0.0, 0.0, 0.0]);
                        Some(PyRep::keyval([
                            ("launchID", PyRep::Integer(it.item_id)),
                            ("itemID", PyRep::Integer(it.item_id)),
                            ("containerTypeID", PyRep::Integer(it.type_id as i64)),
                            ("planetID", PyRep::Integer(launch_planet)),
                            ("solarSystemID", PyRep::Integer(sys_id)),
                            ("typeID", PyRep::Integer(comm_tid as i64)),
                            ("quantity", PyRep::Integer(comm_qty)),
                            ("commodities", PyRep::Dict(commodities_dict)),
                            ("status", PyRep::Integer(1)),
                            ("launchTime", PyRep::Integer(launch_ts)),
                            ("x", PyRep::Real(pos[0])),
                            ("y", PyRep::Real(pos[1])),
                            ("z", PyRep::Real(pos[2])),
                        ]))
                    })
                    .collect::<Vec<_>>()
            });
            Some(Ok(PyRep::List(launches)))
        }

        ("planetMgr", "DeleteLaunch") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(launch_id) = args.first().and_then(|a| a.as_i64()).filter(|&id| id > 0) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "DeleteLaunch requires a positive integer launchID",
                )));
            };
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let Some(it) = snap.items.get(&launch_id) else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("Launch item {launch_id} not found"),
                    ));
                };
                if it.owner_id != char_id {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::CannotDestroyLaunchNotYours,
                    )));
                }
                let Some(launch_planet) = resolve_planetary_launch_planet(ctx, snap, it) else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::InvalidArgument,
                        format!("Item {launch_id} is not a planetary launch container (location_id: {})", it.location_id),
                    ));
                };
                if snap.is_item_or_ancestor_locked_or_impounded(launch_id)
                    || snap.is_item_locked_in_contract_or_job(launch_id)
                {
                    return Err(RpcFault::client(ClientError::user_with_args(
                        UserErrorKey::ItemLocked,
                        [("item", UserErrorArg::TypeId(i64::from(it.type_id)))],
                    )));
                }
                if let Some(bp) = bound_planet {
                    if launch_planet != bp {
                        return Err(RpcFault::internal(
                            InternalFaultKind::NotFound,
                            format!("Launch item {launch_id} is on planet {launch_planet}, not bound planet {bp}"),
                        ));
                    }
                }
                let sys_id_opt = (30_000_000..=34_000_000)
                    .contains(&it.location_id)
                    .then_some(it.location_id as u32);
                snap.items.remove(&launch_id);
                snap.item_positions.remove(&launch_id);
                snap.sp6_lifecycle.space_object_meta.remove(&launch_id);
                snap.items.retain(|_, child| child.location_id != launch_id);
                Ok(sys_id_opt)
            });
            match res {
                Ok(sys_id_opt) => {
                    ctx.emit_typed(
                        crate::router::NotificationTarget::Character(char_id),
                        crate::router::notify_registry::OnPILaunchesChange,
                    );
                    if let Some(sys_id) = sys_id_opt {
                        if let Some(h) = ctx.systems.get_handle(sys_id) {
                            h.try_remove_ball(launch_id);
                        }
                    }
                    Some(Ok(PyRep::Bool(true)))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("planetMgr", "CancelInstallProgram") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (planet_id_opt, pin_id) = match bound_planet {
                Some(bp) => {
                    let pin = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
                    (Some(bp), pin)
                }
                None => {
                    let p = args.first().and_then(|a| a.as_i64());
                    let pin = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
                    (p, pin)
                }
            };
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "CancelInstallProgram requires planetID or bound planetMgr moniker",
                )));
            };
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)) else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("No colony on planet {planet_id}"),
                    ));
                };
                let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let idx = if pin_id > 0 {
                    net.pins.iter().position(|p| p.pin_id == pin_id)
                } else {
                    net.pins.iter().position(|p| {
                        p.extractor_head_count > 0
                            || p.type_id == 2848
                            || ctx.sde.types.get(&p.type_id).map(|t| t.group_id == 1026 || t.group_id == 1063).unwrap_or(false)
                    })
                };
                if pin_id > 0 && idx.is_none() {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::PinDoesNotExist,
                    )));
                }
                if let Some(i) = idx {
                    let pin = &mut net.pins[i];
                    pin.extractor_resource_type_id = None;
                    pin.extractor_heads.clear();
                    pin.extractor_head_count = 0;
                    pin.extractor_head_radius = 0.0;
                    pin.extractor_cycle_seconds = 0;
                    pin.program_install_unix = 0;
                    save_pi_network(snap, char_id, planet_id, &net);
                }
                Ok(PyRep::Bool(true))
            });
            Some(res)
        }

        ("planetMgr", "RevertChanges") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "RevertChanges requires planetID or bound planetMgr moniker",
                )));
            };
            let res = ctx.db.with_snapshot(|snap| {
                let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)) else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("No colony found for character {char_id} on planet {planet_id}"),
                    ));
                };
                let _net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                Ok(PyRep::Bool(true))
            });
            Some(res)
        }

        ("planetMgr", "StartTicking") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "StartTicking requires planetID or bound planetMgr moniker",
                )));
            };
            let now_unix = ctx.now_unix();
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let Some(mut col) = snap.planetary_colonies.get(&(char_id, planet_id)).cloned() else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("No colony found for character {char_id} on planet {planet_id}"),
                    ));
                };
                let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let baseline = if col.last_extracted_unix > 0 {
                    col.last_extracted_unix
                } else {
                    net.last_simulated_unix
                };
                let elapsed = if baseline > 0 && now_unix > baseline {
                    now_unix.saturating_sub(baseline)
                } else {
                    0
                };
                if elapsed > 0 {
                    crate::services::industry_pi::pi_helpers::advance_colony_and_update_depletion(
                        ctx,
                        snap,
                        planet_id,
                        &mut col,
                        &mut net,
                        baseline,
                        elapsed,
                        now_unix,
                        true,
                    );
                }
                col.last_extracted_unix = now_unix;
                net.last_simulated_unix = now_unix;
                snap.planetary_colonies.insert((char_id, planet_id), col);
                save_pi_network(snap, char_id, planet_id, &net);
                Ok(PyRep::Bool(true))
            });
            Some(res)
        }

        ("planetMgr", "GetProgramResultInfo") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (planet_id_opt, pin_id, res_type_opt, preview_heads, head_radius_opt) =
                if let Some(bp) = bound_planet {
                    let (pin, res_t, heads_rep, r_opt) = if (40_000_000..50_000_000).contains(&args.first().and_then(|a| a.as_i64()).unwrap_or(0)) && args.len() >= 3 {
                        (
                            args.get(1).and_then(|a| a.as_i64()).unwrap_or(0),
                            args.get(2).and_then(|a| a.as_i64()).map(|t| t as TypeId),
                            args.get(3),
                            args.get(4).and_then(|a| a.as_f64()),
                        )
                    } else {
                        (
                            args.first().and_then(|a| a.as_i64()).unwrap_or(0),
                            args.get(1).and_then(|a| a.as_i64()).map(|t| t as TypeId),
                            args.get(2),
                            args.get(3).and_then(|a| a.as_f64()),
                        )
                    };
                    let heads = parse_extractor_heads_rep(heads_rep);
                    (Some(bp), pin, res_t, heads, r_opt)
                } else if args.len() >= 3 && matches!(args.get(2), Some(PyRep::List(_) | PyRep::Tuple(_))) {
                    let pin = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
                    let res_t = args.get(1).and_then(|a| a.as_i64()).map(|t| t as TypeId);
                    let heads = parse_extractor_heads_rep(args.get(2));
                    let r_opt = args.get(3).and_then(|a| a.as_f64());
                    let p_id = ctx.db.with_snapshot(|snap| {
                        for (&(cid, pid), col) in &snap.planetary_colonies {
                            if cid == char_id {
                                let net = load_pi_network(snap, char_id, pid, col.command_center_level);
                                if net.pins.iter().any(|p| p.pin_id == pin) {
                                    return Some(pid);
                                }
                            }
                        }
                        None
                    });
                    (p_id, pin, res_t, heads, r_opt)
                } else {
                    let p = args.first().and_then(|a| a.as_i64());
                    let pin = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
                    let res_t = args.get(2).and_then(|a| a.as_i64()).map(|t| t as TypeId);
                    let heads = parse_extractor_heads_rep(args.get(3));
                    let r_opt = args.get(4).and_then(|a| a.as_f64());
                    (p, pin, res_t, heads, r_opt)
                };

            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetProgramResultInfo requires planetID or bound planetMgr moniker",
                )));
            };

            let res = ctx.db.with_snapshot(|snap| {
                let cc_lvl = snap.planetary_colonies.get(&(char_id, planet_id)).map(|c| c.command_center_level).unwrap_or(0);
                let net = load_pi_network(snap, char_id, planet_id, cc_lvl);
                let pin_opt = net.pins.iter().find(|p| p.pin_id == pin_id);
                let empty = Vec::new();
                let head_coords = preview_heads
                    .as_ref()
                    .filter(|h| !h.is_empty())
                    .or_else(|| pin_opt.map(|p| &p.extractor_heads))
                    .unwrap_or(&empty);
                let heads = preview_heads
                    .as_ref()
                    .filter(|h| !h.is_empty())
                    .map(|h| h.len())
                    .or_else(|| pin_opt.map(|p| p.extractor_head_count.max(1) as usize))
                    .unwrap_or(1);
                let head_radius = head_radius_opt
                    .or_else(|| pin_opt.map(|p| p.extractor_head_radius))
                    .filter(|&r| r > 0.0)
                    .unwrap_or(0.02);
                let overlap = crate::services::industry_pi::extractor_overlap_factor(head_coords, head_radius);
                let cyc_secs = pin_opt.map(|p| p.extractor_cycle_seconds.max(300)).unwrap_or(300);
                let res_tid = res_type_opt
                    .or_else(|| pin_opt.and_then(|p| p.extractor_resource_type_id))
                    .unwrap_or(2268);
                let yield_scale =
                    crate::services::industry_pi::pi_resource_helpers::planet_resource_yield_scale(
                        &ctx.sde,
                        snap,
                        planet_id,
                        res_tid,
                        ctx.now_unix(),
                    );
                let qty_to_distribute =
                    (1_000.0 * (heads as f64) * overlap * yield_scale).round() as i64;
                let cycle_time = cyc_secs as i64 * 10_000_000;
                let num_cycles = 10_i64;
                // V24 `clientPlanet.pyj:140`:
                // `qtyToDistribute, cycleTime, numCycles = self.remoteHandler.GetProgramResultInfo(pinID, typeID, pin.heads, headRadius)`
                PyRep::Tuple(vec![
                    PyRep::Integer(qty_to_distribute),
                    PyRep::Integer(cycle_time),
                    PyRep::Integer(num_cycles),
                ])
            });
            Some(Ok(res))
        }

        ("planetMgr", "GetLocalDistributionReport") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (planet_id_opt, pin_id) = match bound_planet {
                Some(bp) => (Some(bp), args.first().and_then(|a| a.as_i64()).unwrap_or(0)),
                None => (args.first().and_then(|a| a.as_i64()), args.get(1).and_then(|a| a.as_i64()).unwrap_or(0)),
            };
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetLocalDistributionReport requires planetID or bound planetMgr moniker",
                )));
            };
            let (pins_count, report_dict) = ctx.db.with_snapshot(|snap| {
                let p_cnt = snap.planetary_colonies.get(&(char_id, planet_id)).map(|c| c.pins_count as i64).unwrap_or(0);
                let cc_lvl = snap.planetary_colonies.get(&(char_id, planet_id)).map(|c| c.command_center_level).unwrap_or(0);
                let net = load_pi_network(snap, char_id, planet_id, cc_lvl);
                let pin = net.pins.iter().find(|p| p.pin_id == pin_id)
                    .or_else(|| net.pins.iter().find(|p| p.type_id == 2848 || p.extractor_head_count > 0))
                    .or_else(|| net.pins.first());
                let dist_map = if let Some(p) = pin {
                    compute_pin_resource_distribution(ctx, snap, planet_id, p)
                } else {
                    let dummy_pin = PiPinState { pin_id, ..Default::default() };
                    compute_pin_resource_distribution(ctx, snap, planet_id, &dummy_pin)
                };
                let mut dist: Vec<(PyRep, PyRep)> = dist_map
                    .into_iter()
                    .map(|(tid, richness)| (PyRep::Integer(tid as i64), PyRep::Real(richness)))
                    .collect();
                dist.sort_by_key(|(k, _)| k.as_i64().unwrap_or(0));
                (p_cnt, PyRep::Dict(dist))
            });
            Some(Ok(PyRep::keyval([
                ("planetID", PyRep::Integer(planet_id)),
                ("pinID", PyRep::Integer(pin_id)),
                ("characterID", PyRep::Integer(char_id)),
                ("pinsCount", PyRep::Integer(pins_count)),
                ("report", report_dict),
            ])))
        }

        ("planetMgr", "append") => {
            Some(handle_planet_mgr_append(session))
        }

        ("planetMgr", "celestialIndex") => {
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "celestialIndex requires planetID or bound planetMgr moniker",
                )));
            };
            let idx = ctx.sde.solar_systems.values()
                .find(|s| s.planet_ids.contains(&planet_id))
                .and_then(|s| {
                    ctx.sde.celestials_in_system(s.solar_system_id)
                        .into_iter()
                        .find(|c| c.celestial_id == planet_id)
                        .and_then(|c| c.celestial_index)
                })
                .unwrap_or(1);
            Some(Ok(PyRep::Integer(idx as i64)))
        }

        ("planetMgr", "colonies") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let entries = ctx.db.with_snapshot(|snap| {
                let mut cols = Vec::new();
                for (&(cid, pid), c) in &snap.planetary_colonies {
                    if cid == char_id {
                        cols.push(PyRep::keyval([
                            ("planetID", PyRep::Integer(pid)),
                            ("solarSystemID", PyRep::Integer(c.solar_system_id as i64)),
                            ("commandCenterLevel", PyRep::Integer(c.command_center_level as i64)),
                            ("pinsCount", PyRep::Integer(c.pins_count as i64)),
                        ]));
                    }
                }
                vec![(PyRep::Integer(char_id), PyRep::List(cols))]
            });
            Some(Ok(PyRep::Dict(entries)))
        }

        ("planetMgr", "id") | ("planetMgr", "planetID") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "planetID requires bound planetMgr moniker or explicit planetID",
                )));
            };
            let known_in_sde = ctx.sde.solar_systems.values().any(|s| s.planet_ids.contains(&planet_id));
            let known_colony = ctx.db.with_snapshot(|snap| snap.planetary_colonies.contains_key(&(char_id, planet_id)));
            if !known_in_sde && !known_colony {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Unknown planetID {planet_id}"),
                )));
            }
            Some(Ok(PyRep::Integer(planet_id)))
        }

        _ => None,
    }
}

fn parse_pi_xfer_entries(
    rep: Option<&PyRep>,
    field_name: &str,
) -> Result<BTreeMap<i64, u64>, BridgeRpcError> {
    let mut out = BTreeMap::new();
    match rep {
        None | Some(PyRep::None) => Ok(out),
        Some(PyRep::Dict(entries)) => {
            for (k, v) in entries {
                let key = k.as_i64().filter(|&id| id > 0).ok_or_else(|| {
                    BridgeRpcError::new(
                        "InvalidCommodity",
                        format!("{field_name} keys must be positive integer item/type IDs"),
                    )
                })?;
                let qty = v.as_i64().filter(|&q| q > 0).ok_or_else(|| {
                    BridgeRpcError::new(
                        "InvalidCommodityQuantity",
                        format!("{field_name} quantities must be positive integers"),
                    )
                })?;
                let slot = out.entry(key).or_insert(0);
                *slot = slot.checked_add(qty as u64).ok_or_else(|| {
                    BridgeRpcError::new(
                        "InvalidCommodityQuantity",
                        format!("{field_name} quantity overflow"),
                    )
                })?;
            }
            Ok(out)
        }
        Some(PyRep::KeyVal(entries)) => {
            for (k, v) in entries {
                let key = k.parse::<i64>().ok().filter(|&id| id > 0).ok_or_else(|| {
                    BridgeRpcError::new(
                        "InvalidCommodity",
                        format!("{field_name} keys must be positive integer item/type IDs"),
                    )
                })?;
                let qty = v.as_i64().filter(|&q| q > 0).ok_or_else(|| {
                    BridgeRpcError::new(
                        "InvalidCommodityQuantity",
                        format!("{field_name} quantities must be positive integers"),
                    )
                })?;
                let slot = out.entry(key).or_insert(0);
                *slot = slot.checked_add(qty as u64).ok_or_else(|| {
                    BridgeRpcError::new(
                        "InvalidCommodityQuantity",
                        format!("{field_name} quantity overflow"),
                    )
                })?;
            }
            Ok(out)
        }
        _ => Err(BridgeRpcError::new(
            "InvalidTransferArguments",
            format!("{field_name} must be a dict or None"),
        )),
    }
}

struct PlannedPocoImports {
    consumptions: Vec<(i64, i32)>,
    pin_additions: Vec<(TypeId, u64)>,
    total_vol_m3: f64,
    total_base_isk: f64,
}

fn is_in_poco_or_ship_import_location(
    it: &InventoryItemRecord,
    customs_office_loc_id: i64,
    planet_id: i64,
    orbital_id_opt: Option<i64>,
    ship_id_opt: Option<i64>,
) -> bool {
    let in_poco_hangar = (it.location_id == customs_office_loc_id
        || it.location_id == planet_id
        || orbital_id_opt.is_some_and(|oid| it.location_id == oid))
        && it.flag == InventoryFlag::Hangar;
    let in_ship_cargo = ship_id_opt.is_some_and(|sid| it.location_id == sid)
        && matches!(
            it.flag,
            InventoryFlag::Cargo | InventoryFlag::SpecializedPlanetaryCommoditiesHold
        );
    in_poco_hangar || in_ship_cargo
}

#[allow(clippy::too_many_arguments)]
fn plan_poco_import_transfers(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    import_map: &BTreeMap<i64, u64>,
    customs_office_loc_id: i64,
    planet_id: i64,
    orbital_id_opt: Option<i64>,
    ship_id_opt: Option<i64>,
    commodity_opts: &eve_db::ConsumeExactOptions,
) -> Result<PlannedPocoImports, BridgeRpcError> {
    let mut consumptions = Vec::new();
    let mut pin_additions = Vec::with_capacity(import_map.len());
    let mut reserved_by_item: HashMap<i64, i32> = HashMap::new();
    let mut total_vol_m3 = 0.0_f64;
    let mut total_base_isk = 0.0_f64;

    for (&key_id, &qty) in import_map {
        let qty_i32 = i32::try_from(qty).map_err(|_| {
            BridgeRpcError::new(
                "InvalidCommodityQuantity",
                format!("Import quantity {qty} overflows i32"),
            )
        })?;
        let tid = if let Some(item) = snap.items.get(&key_id) {
            if item.owner_id != char_id {
                return Err(BridgeRpcError::new(
                    "ItemNotFound",
                    format!("Import item {key_id} not found or not owned"),
                ));
            }
            ensure_valid_pi_commodity_type(&ctx.sde, item.type_id)?;
            if item.flag == InventoryFlag::Locked
                || snap.is_item_or_ancestor_locked_or_impounded(item.item_id)
            {
                return Err(BridgeRpcError::new(
                    "ItemLocked",
                    format!("Import item {key_id} is locked"),
                ));
            }
            if !is_in_poco_or_ship_import_location(
                item,
                customs_office_loc_id,
                planet_id,
                orbital_id_opt,
                ship_id_opt,
            ) {
                return Err(BridgeRpcError::new(
                    "ColocationRequired",
                    format!(
                        "Import item {key_id} must be in customs office hangar or active ship cargo"
                    ),
                ));
            }
            snap.validate_item_for_consumption(item, commodity_opts)
                .map_err(|err| {
                    BridgeRpcError::new(
                        "InvalidCommodityItemState",
                        format!("Import item {key_id} cannot be imported ({err})"),
                    )
                })?;
            let reserved = reserved_by_item.get(&key_id).copied().unwrap_or(0);
            let remaining_avail =
                u64::try_from(item.quantity.saturating_sub(reserved)).unwrap_or(0);
            if remaining_avail < qty {
                return Err(BridgeRpcError::new(
                    "InsufficientCommodityQuantity",
                    format!(
                        "Import item {key_id} has quantity {remaining_avail}, cannot import {qty}"
                    ),
                ));
            }
            reserved_by_item.insert(key_id, reserved.saturating_add(qty_i32));
            consumptions.push((key_id, qty_i32));
            pin_additions.push((item.type_id, qty));
            item.type_id
        } else {
            let Some(tid) = u32::try_from(key_id)
                .ok()
                .filter(|&t| ctx.sde.types.contains_key(&t) || is_valid_pi_commodity_type(&ctx.sde, t))
            else {
                return Err(BridgeRpcError::new(
                    "ItemNotFound",
                    format!("Import commodity/item {key_id} not found"),
                ));
            };
            ensure_valid_pi_commodity_type(&ctx.sde, tid)?;

            let mut matching_ids: Vec<i64> = Vec::new();
            let mut first_locked_id: Option<i64> = None;
            let mut first_invalid_state_err: Option<String> = None;
            for it in snap.items.items_owned_by(char_id) {
                if it.type_id != tid
                    || it.quantity <= 0
                    || !is_in_poco_or_ship_import_location(
                        it,
                        customs_office_loc_id,
                        planet_id,
                        orbital_id_opt,
                        ship_id_opt,
                    )
                {
                    continue;
                }
                if it.flag == InventoryFlag::Locked
                    || snap.is_item_or_ancestor_locked_or_impounded(it.item_id)
                {
                    if first_locked_id.is_none() {
                        first_locked_id = Some(it.item_id);
                    }
                    continue;
                }
                if let Err(err) = snap.validate_item_for_consumption(it, commodity_opts) {
                    if first_invalid_state_err.is_none() {
                        first_invalid_state_err = Some(err.to_string());
                    }
                    continue;
                }
                matching_ids.push(it.item_id);
            }
            matching_ids.sort();

            let avail_u128: u128 = matching_ids
                .iter()
                .filter_map(|iid| snap.items.get(iid))
                .filter_map(|it| {
                    let res = reserved_by_item.get(&it.item_id).copied().unwrap_or(0);
                    u64::try_from(it.quantity.saturating_sub(res)).ok()
                })
                .map(u128::from)
                .sum();
            if avail_u128 < u128::from(qty) {
                if let Some(reason) = first_invalid_state_err {
                    return Err(BridgeRpcError::new(
                        "InvalidCommodityItemState",
                        format!(
                            "Commodity type {tid} cannot be imported because matching items are non-stackable, locked, or modified ({reason})"
                        ),
                    ));
                }
                if let Some(locked_id) = first_locked_id {
                    return Err(BridgeRpcError::new(
                        "ItemLocked",
                        format!("Commodity type {tid} stack {locked_id} is locked"),
                    ));
                }
                if avail_u128 == 0 {
                    return Err(BridgeRpcError::new(
                        "ItemNotFound",
                        format!(
                            "Commodity type {tid} not found in customs office hangar or ship cargo"
                        ),
                    ));
                }
                return Err(BridgeRpcError::new(
                    "InsufficientCommodityQuantity",
                    format!(
                        "Available quantity ({avail_u128}) of type {tid} is less than import quantity ({qty})"
                    ),
                ));
            }

            let mut rem = qty;
            for iid in matching_ids {
                if rem == 0 {
                    break;
                }
                let Some(it) = snap.items.get(&iid) else {
                    continue;
                };
                let res = reserved_by_item.get(&iid).copied().unwrap_or(0);
                let avail_i32 = it.quantity.saturating_sub(res);
                let Ok(avail_u64) = u64::try_from(avail_i32) else {
                    continue;
                };
                let take_u64 = avail_u64.min(rem);
                if take_u64 == 0 {
                    continue;
                }
                let take_i32 = i32::try_from(take_u64).map_err(|_| {
                    BridgeRpcError::new(
                        "InvalidCommodityQuantity",
                        format!("Import quantity {take_u64} overflows i32"),
                    )
                })?;
                reserved_by_item.insert(iid, res.saturating_add(take_i32));
                consumptions.push((iid, take_i32));
                rem -= take_u64;
            }
            if rem > 0 {
                return Err(BridgeRpcError::new(
                    "InsufficientCommodityQuantity",
                    format!("Unable to allocate {qty} units of commodity type {tid}"),
                ));
            }
            pin_additions.push((tid, qty));
            tid
        };

        let unit_vol = ctx
            .sde
            .types
            .get(&tid)
            .map(|t| t.volume.max(0.005))
            .unwrap_or(0.38);
        total_vol_m3 += unit_vol * (qty as f64);
        total_base_isk += pi_commodity_tier_base_cost(&ctx.sde, tid) * (qty as f64);
    }

    Ok(PlannedPocoImports {
        consumptions,
        pin_additions,
        total_vol_m3,
        total_base_isk,
    })
}

/// Handles `invbroker.ImportExportWithPlanet` customs office planetary commodity transfers.
pub(crate) fn handle_import_export_with_planet(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;

    let (co_id_opt, spaceport_pin_id, import_rep, export_rep) = match args {
        [a0, a1, a2, rest @ ..]
            if a0.as_i64().is_some()
                && a1.as_i64().is_some()
                && matches!(a2, PyRep::Dict(_) | PyRep::KeyVal(_) | PyRep::None) =>
        {
            (
                a0.as_i64(),
                a1.as_i64().unwrap_or(0),
                Some(a2),
                rest.first(),
            )
        }
        _ => {
            let (arg0, arg1, arg2) = match args {
                [a0, a1, a2, ..] => (Some(a0), Some(a1), Some(a2)),
                [a0, a1] => (Some(a0), Some(a1), None),
                [a0] => (Some(a0), None, None),
                [] => (None, None, None),
            };
            (
                bound_entry
                    .map(|b| b.object_id)
                    .or_else(|| kwargs.get("customsOfficeID").and_then(|v| v.as_i64())),
                arg0.and_then(|a| a.as_i64())
                    .or_else(|| kwargs.get("spaceportPinID").and_then(|v| v.as_i64()))
                    .unwrap_or(0),
                arg1.or_else(|| kwargs.get("importData")),
                arg2.or_else(|| kwargs.get("exportData")),
            )
        }
    };

    if spaceport_pin_id <= 0 {
        return Err(BridgeRpcError::new(
            "PinNotFound",
            "ImportExportWithPlanet requires a valid spaceportPinID",
        ));
    }

    let import_map = parse_pi_xfer_entries(import_rep, "importData")?;
    let export_map = parse_pi_xfer_entries(export_rep, "exportData")?;
    if import_map.is_empty() && export_map.is_empty() {
        return Err(BridgeRpcError::new(
            "InvalidTransferArguments",
            "ImportExportWithPlanet requires non-empty importData or exportData",
        ));
    }

    let current_sys_id = session.solar_system_id;
    let ship_id_opt = session.ship_id;
    let notify_loc_id = ctx.db.try_with_mut_snapshot(|snap| -> Result<i64, BridgeRpcError> {
        let (orbital_id_opt, planet_id) = if let Some(raw_co_id) = co_id_opt {
            let (orb_opt, pid) = resolve_orbital_and_planet(snap, raw_co_id);
            if snap.planetary_colonies.contains_key(&(char_id, pid)) {
                (orb_opt, pid)
            } else {
                // If bound to a customs office structure whose name is not `Orbital:<pid>`,
                // try locating the caller's colony containing `spaceport_pin_id` on that planet or system.
                let found_pid = snap
                    .planetary_colonies
                    .iter()
                    .find(|&(&(cid, _), col)| {
                        cid == char_id
                            && load_pi_network(snap, char_id, col.planet_id, col.command_center_level)
                                .pins
                                .iter()
                                .any(|p| p.pin_id == spaceport_pin_id)
                    })
                    .map(|(&(_, pid), _)| pid);
                let Some(matched_pid) = found_pid else {
                    return Err(BridgeRpcError::new(
                        "ColonyNotFound",
                        format!(
                            "No planetary colony found for character {char_id} matching customs office {raw_co_id}"
                        ),
                    ));
                };
                if orb_opt.is_none()
                    && !snap.structures.get(&raw_co_id).is_some_and(|st| {
                        snap.planetary_colonies
                            .get(&(char_id, matched_pid))
                            .is_some_and(|c| c.solar_system_id == st.solar_system_id)
                    })
                    && raw_co_id != matched_pid
                {
                    return Err(BridgeRpcError::new(
                        "InvalidCustomsOffice",
                        format!(
                            "Object {raw_co_id} is not a customs office for planet {matched_pid}"
                        ),
                    ));
                }
                (
                    orb_opt.or_else(|| snap.structures.contains_key(&raw_co_id).then_some(raw_co_id)),
                    matched_pid,
                )
            }
        } else {
            let found_pid = snap
                .planetary_colonies
                .iter()
                .find(|&(&(cid, _), col)| {
                    cid == char_id
                        && load_pi_network(snap, char_id, col.planet_id, col.command_center_level)
                            .pins
                            .iter()
                            .any(|p| p.pin_id == spaceport_pin_id)
                })
                .map(|(&(_, pid), _)| pid)
                .ok_or_else(|| {
                    BridgeRpcError::new(
                        "ColonyNotFound",
                        format!(
                            "No planetary colony found for character {char_id} and spaceport pin {spaceport_pin_id}"
                        ),
                    )
                })?;
            resolve_orbital_and_planet(snap, found_pid)
        };

        let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)).cloned() else {
            return Err(BridgeRpcError::new(
                "ColonyNotFound",
                format!("No colony found for character {char_id} on planet {planet_id}"),
            ));
        };
        if current_sys_id != Some(col.solar_system_id) {
            return Err(BridgeRpcError::new(
                "ColonyNotInCurrentSystem",
                format!(
                    "Planetary colony {planet_id} is in solar system {}, not {:?}",
                    col.solar_system_id, current_sys_id
                ),
            ));
        }

        let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
        let pin_idx = net
            .pins
            .iter()
            .position(|p| p.pin_id == spaceport_pin_id)
            .ok_or_else(|| {
                BridgeRpcError::new(
                    "PinNotFound",
                    format!("Spaceport pin {spaceport_pin_id} not found on planet {planet_id}"),
                )
            })?;
        if !is_launchpad_pin(&ctx.sde, net.pins[pin_idx].type_id) {
            return Err(BridgeRpcError::new(
                "InvalidPinTypeForLaunch",
                format!(
                    "Pin {spaceport_pin_id} (type {}) is not a planetary launchpad/spaceport",
                    net.pins[pin_idx].type_id
                ),
            ));
        }

        let customs_office_loc_id = orbital_id_opt.unwrap_or(planet_id);
        let commodity_opts = eve_db::ConsumeExactOptions {
            active_ship_id: ship_id_opt,
            ..eve_db::ConsumeExactOptions::for_character_commodity(char_id)
        };
        let planned_imports = plan_poco_import_transfers(
            ctx,
            snap,
            char_id,
            &import_map,
            customs_office_loc_id,
            planet_id,
            orbital_id_opt,
            ship_id_opt,
            &commodity_opts,
        )?;
        let import_vol_m3 = planned_imports.total_vol_m3;
        let import_base_isk = planned_imports.total_base_isk;

        // Plan & validate exports (`type_id -> qty`)
        let mut planned_exports: Vec<(TypeId, u64, i32)> = Vec::with_capacity(export_map.len());
        let mut export_vol_m3 = 0.0_f64;
        let mut export_base_isk = 0.0_f64;
        for (&tid_raw, &qty) in &export_map {
            let tid = u32::try_from(tid_raw).map_err(|_| {
                BridgeRpcError::new(
                    "InvalidCommodity",
                    format!("Unknown commodity typeID {tid_raw}"),
                )
            })?;
            ensure_valid_pi_commodity_type(&ctx.sde, tid)?;
            let qty_i32 = i32::try_from(qty).map_err(|_| {
                BridgeRpcError::new(
                    "InvalidCommodityQuantity",
                    format!("Export quantity {qty} overflows i32"),
                )
            })?;
            let avail = net.pins[pin_idx].contents.get(&tid).copied().unwrap_or(0);
            if avail < qty {
                return Err(BridgeRpcError::new(
                    "InsufficientCommoditiesForRouting",
                    format!(
                        "Spaceport pin {spaceport_pin_id} has {avail} of type {tid}, cannot export {qty}"
                    ),
                ));
            }
            let unit_vol = ctx
                .sde
                .types
                .get(&tid)
                .map(|t| t.volume.max(0.005))
                .unwrap_or(0.38);
            export_vol_m3 += unit_vol * (qty as f64);
            export_base_isk += pi_commodity_tier_base_cost(&ctx.sde, tid) * (qty as f64);
            planned_exports.push((tid, qty, qty_i32));
        }

        // Capacity validation: launchpad (10,000 m3) and customs office hangar (35,000 m3)
        let pin_cap_m3 = pin_storage_capacity_m3(&ctx.sde, net.pins[pin_idx].type_id);
        let pin_cur_vol = pin_contents_volume_m3(&ctx.sde, &net.pins[pin_idx]);
        if import_vol_m3 > 0.0
            && (pin_cur_vol - export_vol_m3).max(0.0) + import_vol_m3 > pin_cap_m3 + 1e-6
        {
            return Err(BridgeRpcError::new(
                "LaunchpadCapacityExceeded",
                format!(
                    "Cannot import {import_vol_m3:.1} m3 into spaceport {spaceport_pin_id} (capacity {pin_cap_m3:.0} m3)"
                ),
            ));
        }
        if export_vol_m3 > 0.0 {
            let mut co_locs = vec![customs_office_loc_id];
            if planet_id != customs_office_loc_id {
                co_locs.push(planet_id);
            }
            if let Some(oid) = orbital_id_opt {
                if oid != customs_office_loc_id && oid != planet_id {
                    co_locs.push(oid);
                }
            }
            let mut co_cur_vol = 0.0_f64;
            for loc in co_locs {
                for it in snap
                    .items
                    .items_in_location_with_flag(loc, InventoryFlag::Hangar)
                {
                    if it.owner_id == char_id {
                        let v = ctx
                            .sde
                            .types
                            .get(&it.type_id)
                            .map(|t| t.volume)
                            .unwrap_or(0.38);
                        co_cur_vol += v * (it.quantity.max(0) as f64);
                    }
                }
            }
            const CUSTOMS_OFFICE_CAPACITY_M3: f64 = 35_000.0;
            if (co_cur_vol - import_vol_m3).max(0.0) + export_vol_m3
                > CUSTOMS_OFFICE_CAPACITY_M3 + 1e-6
            {
                return Err(BridgeRpcError::new(
                    "CustomsOfficeCapacityExceeded",
                    format!(
                        "Cannot export {export_vol_m3:.1} m3 to customs office {customs_office_loc_id} (capacity {CUSTOMS_OFFICE_CAPACITY_M3:.0} m3)"
                    ),
                ));
            }
        }

        // Pre-validate POCO access and tax affordability read-only before mutating any state.
        let prepared_tax = prepare_poco_commodity_tax(
            ctx,
            snap,
            char_id,
            planet_id,
            col.solar_system_id,
            0.5 * import_base_isk + export_base_isk,
            1.0,
            "import/export",
        )?;

        // Apply import consumptions atomically (propagate errors so tx rolls back).
        for (iid, take_i32) in planned_imports.consumptions {
            snap.consume_exact_item_quantity(iid, take_i32, commodity_opts)
                .map_err(|err| {
                    BridgeRpcError::new(
                        "InvalidCommodityItemState",
                        format!("Failed to consume import commodity item {iid}: {err}"),
                    )
                })?;
        }
        for (tid, qty) in planned_imports.pin_additions {
            let entry = net.pins[pin_idx].contents.entry(tid).or_insert(0);
            *entry = entry.checked_add(qty).ok_or_else(|| {
                BridgeRpcError::new(
                    "InvalidCommodityQuantity",
                    format!("Launchpad commodity quantity overflow for type {tid}"),
                )
            })?;
        }

        // Apply export deductions & customs office hangar spawns/merges into clean commodity stacks only.
        for (tid, qty, qty_i32) in planned_exports {
            if let Some(cnt) = net.pins[pin_idx].contents.get_mut(&tid) {
                if *cnt <= qty {
                    net.pins[pin_idx].contents.remove(&tid);
                } else {
                    *cnt -= qty;
                }
            }
            snap.mint_inventory_item_in_snap(eve_db::MintItemSpec {
                type_id: tid,
                owner_id: char_id,
                location_id: customs_office_loc_id,
                flag: InventoryFlag::Hangar,
                quantity: qty_i32,
                singleton: false,
                is_blueprint_copy: false,
                blueprint_runs_remaining: None,
                merge_existing_stack: true,
            })
            .map_err(|err| {
                BridgeRpcError::new(
                    "InvalidCommodityQuantity",
                    format!("Export quantity {qty_i32} failed for customs office {customs_office_loc_id}: {err}"),
                )
            })?;
        }

        commit_poco_commodity_tax(
            snap,
            char_id,
            planet_id,
            prepared_tax,
            format!("POCO import/export tax on planet {planet_id}"),
            "import/export",
        )?;
        save_pi_network(snap, char_id, planet_id, &net);
        Ok(customs_office_loc_id)
    })?;

    crate::services::notify_emitters_fleet_combat::emit_invalidate_cache_for_locations(
        ctx,
        crate::router::NotificationTarget::Character(char_id),
        &[notify_loc_id],
    );
    Ok(PyRep::None)
}

#[cfg(test)]
#[path = "pi_orbitals_tests.rs"]
mod pi_orbitals_tests;

#[cfg(test)]
#[path = "pi_orbitals_edges2_tests.rs"]
mod pi_orbitals_edges2_tests;

