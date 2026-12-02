//! `pi_colonies` — Command centers, pins, links, routes, extractor programs, schematics, & offline simulation (`E-6`).

// parity: plan:E-6
// parity: feat:pi.command-center, feat:pi.colony-limit, feat:pi.place-pins
// parity: feat:pi.links, feat:pi.routes, feat:pi.extractor-program
// parity: feat:pi.factory-cycles, feat:pi.storage-overflow, feat:pi.colony-simulation
// parity: feat:pi.pi-skills, feat:pi.pi-notifications

#![forbid(unsafe_code)]

use crate::formulas::compute_pi_link_cost;
use crate::router::ServerContext;
use crate::services::industry_pi::{ATTR_PLANET_RESTRICTION, resolve_sde_planet_p0_extraction_fault};
use eve_db::{InventoryFlag, IskCents, PlanetaryColonyRecord};
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, InternalFaultKind, PyRep, RpcFault, UserErrorArg, UserErrorKey,
};
use eve_sde::TypeId;
use std::collections::{HashMap, HashSet};

pub use crate::services::industry_pi::pi_helpers::*;

const COMMAND_CREATEPIN: i64 = 1;
const COMMAND_REMOVEPIN: i64 = 2;
const COMMAND_CREATELINK: i64 = 3;
const COMMAND_REMOVELINK: i64 = 4;
const COMMAND_SETLINKLEVEL: i64 = 5;
const COMMAND_CREATEROUTE: i64 = 6;
const COMMAND_REMOVEROUTE: i64 = 7;
const COMMAND_SETSCHEMATIC: i64 = 8;
const COMMAND_UPGRADECOMMANDCENTER: i64 = 9;
const COMMAND_INSTALLPROGRAM: i64 = 10;
const COMMAND_KILLEXTRACTORHEAD: i64 = 13;
const COMMAND_ADDEXTRACTORHEAD: i64 = 14;
const COMMAND_MOVEEXTRACTORHEAD: i64 = 15;

const DEFAULT_EXTRACTOR_HEAD_RADIUS: f64 = 0.02;
const DEFAULT_EXTRACTOR_CYCLE_SECS: u64 = 300;
const DEFAULT_EXTRACTOR_PROGRAM_SECS: u64 = 86_400;
const MAX_EXTRACTOR_PROGRAM_SECS: u64 = 14 * 86_400;
const MAX_EXTRACTOR_HEAD_RANGE_RAD: f64 = 0.50;
const PLANET_SURFACE_SCALE_KM: f64 = 5_000.0;

#[derive(Debug, Clone)]
enum ProgramDurationSpec {
    Default,
    RelativeSeconds(u64),
    AbsoluteExpiryUnix(u64),
}

#[derive(Debug, Clone)]
enum PiNetworkCommand {
    CreatePin {
        pin_id_raw: i64,
        type_id_raw: i64,
        lat: f64,
        lon: f64,
    },
    RemovePin {
        pin_id_raw: i64,
    },
    CreateLink {
        src_raw: i64,
        dst_raw: i64,
        level_raw: i64,
    },
    RemoveLink {
        src_raw: i64,
        dst_raw: i64,
    },
    SetLinkLevel {
        src_raw: i64,
        dst_raw: i64,
        level_raw: i64,
    },
    CreateRoute {
        route_id: i64,
        path_raw: Vec<i64>,
        commodity_type_raw: i64,
        qty_raw: i64,
    },
    RemoveRoute {
        route_id: i64,
    },
    SetSchematic {
        pin_id_raw: i64,
        schematic_raw: i64,
    },
    UpgradeCommandCenter {
        target_level_raw: i64,
    },
    InstallProgram {
        pin_id_raw: i64,
        resource_type_raw: i64,
        head_radius: f64,
        cycle_seconds: u64,
        duration: ProgramDurationSpec,
        heads: Option<Vec<(i64, f64, f64)>>,
    },
    KillExtractorHead {
        pin_id_raw: i64,
        head_id: i64,
    },
    AddExtractorHead {
        pin_id_raw: i64,
        head_id: i64,
        lat: f64,
        lon: f64,
    },
    MoveExtractorHead {
        pin_id_raw: i64,
        head_id: i64,
        lat: f64,
        lon: f64,
    },
}

/// Ensures PI spherical coordinates are finite radians (`[-pi/2, pi/2]` lat, `[-pi, pi]` lon).
fn validate_pi_radians(lat: f64, lon: f64) -> Result<(), RpcFault> {
    let half_pi = std::f64::consts::FRAC_PI_2 + 1e-6;
    let full_pi = std::f64::consts::PI + 1e-6;
    if !lat.is_finite()
        || !lon.is_finite()
        || !(-half_pi..=half_pi).contains(&lat)
        || !(-full_pi..=full_pi).contains(&lon)
    {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Pin coordinates must be finite radians",
        ));
    }
    Ok(())
}

/// Validates extractor head coordinates are finite radians within the ECU's great-circle
/// `0.50` rad radius using spherical central-angle distance across poles and the `±pi` wrap.
fn validate_extractor_head_coords(
    pin: &PiPinState,
    hlat: f64,
    hlon: f64,
) -> Result<(), RpcFault> {
    validate_pi_radians(hlat, hlon)?;
    let dist = spherical_central_angle_rad(pin.latitude, pin.longitude, hlat, hlon);
    if !dist.is_finite() || dist > MAX_EXTRACTOR_HEAD_RANGE_RAD {
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::CannotPlaceHeadTooFarAway,
            [("maxDist", UserErrorArg::Str("0.5000".to_owned()))],
        )));
    }
    Ok(())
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
    Box::pin(std::future::ready(handle_pi_colonies(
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
    rpc_entry("planetMgr", "GetColony", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetFullNetworkForOwner", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetCommandPinsForPlanet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetExtractorsForPlanet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetCommandCenterLevel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetPin", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "UserAbandonPlanet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "UserUpdateNetwork", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

pub fn handle_pi_colonies(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle_pi_colonies_fault(ctx, session, service, method, args, kwargs, bound_entry)
        .map(|res| res.map_err(RpcFault::into_bridge_rpc_error))
}

pub(crate) fn handle_pi_colonies_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
) -> Option<Result<PyRep, RpcFault>> {
    let bound_planet = bound_entry.and_then(|b| (b.service == "planetMgr").then_some(b.object_id));

    match (service, method) {
        ("planetMgr", "GetColony") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetColony requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let now_unix = ctx.now_unix();
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let Some(mut col) = snap.planetary_colonies.get(&(char_id, planet_id)).cloned() else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("No planetary colony found on planet {planet_id}"),
                    ));
                };
                let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let baseline = crate::services::industry_pi::pi_helpers::colony_sim_baseline(&col, &net);
                let elapsed = if baseline > 0 && now_unix > baseline {
                    now_unix.saturating_sub(baseline)
                } else {
                    0
                };
                let (sim_extracted, sim_processed) = if elapsed > 0 {
                    let (e, p) = crate::services::industry_pi::pi_helpers::advance_colony_and_update_depletion(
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
                    let tot_e = e.saturating_add(std::mem::take(&mut net.pending_login_extracted));
                    let tot_p = p.saturating_add(std::mem::take(&mut net.pending_login_processed));
                    snap.planetary_colonies.insert((char_id, planet_id), col.clone());
                    save_pi_network(snap, char_id, planet_id, &net);
                    (tot_e, tot_p)
                } else if net.pending_login_extracted > 0 || net.pending_login_processed > 0 {
                    let tot_e = std::mem::take(&mut net.pending_login_extracted);
                    let tot_p = std::mem::take(&mut net.pending_login_processed);
                    save_pi_network(snap, char_id, planet_id, &net);
                    (tot_e, tot_p)
                } else {
                    (0, 0)
                };
                let (pins_rep, links_rep, routes_rep) = format_pi_pins_links(&net);
                let pin_totals = crate::services::industry_pi::pi_helpers::sum_pi_pin_contents(&net.pins);
                let stored_source = if net.pins.is_empty() {
                    &col.extracted_commodities
                } else {
                    &pin_totals
                };
                let stored_entries: Vec<(PyRep, PyRep)> = stored_source
                    .iter()
                    .map(|(&tid, &q)| (PyRep::Integer(tid as i64), PyRep::Integer(q as i64)))
                    .collect();
                Ok(PyRep::keyval([
                    ("planetID", PyRep::Integer(planet_id)), ("ownerID", PyRep::Integer(char_id)),
                    ("solarSystemID", PyRep::Integer(col.solar_system_id as i64)),
                    ("commandCenterLevel", PyRep::Integer(col.command_center_level as i64)),
                    ("pinsCount", PyRep::Integer(col.pins_count as i64)),
                    ("cpuUsed", PyRep::Real(net.cpu_used)), ("cpuMax", PyRep::Real(net.cpu_max)),
                    ("powergridUsed", PyRep::Real(net.pg_used)), ("powergridMax", PyRep::Real(net.pg_max)),
                    ("simulatedExtractedQuantity", PyRep::Integer(sim_extracted as i64)),
                    ("simulatedProcessedQuantity", PyRep::Integer(sim_processed as i64)),
                    ("storedCommodities", PyRep::Dict(stored_entries)),
                    ("pins", PyRep::List(pins_rep)), ("links", PyRep::List(links_rep)), ("routes", PyRep::List(routes_rep)),
                ]))
            });
            Some(res)
        }

        ("planetMgr", "GetFullNetworkForOwner") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let res = ctx.db.with_snapshot(|snap| {
                let mut all_pins = Vec::new();
                let mut all_links = Vec::new();
                let mut all_routes = Vec::new();
                let mut rep_pid = 0i64;
                let mut rep_cc_lvl = 0u8;
                for (&(cid, pid), col) in &snap.planetary_colonies {
                    if cid != char_id {
                        continue;
                    }
                    if let Some(target) = planet_id_opt {
                        if pid != target {
                            continue;
                        }
                    }
                    rep_pid = pid;
                    rep_cc_lvl = rep_cc_lvl.max(col.command_center_level);
                    let net = load_pi_network(snap, char_id, pid, col.command_center_level);
                    let (p_rep, l_rep, r_rep) = format_pi_pins_links(&net);
                    all_pins.extend(p_rep);
                    all_links.extend(l_rep);
                    all_routes.extend(r_rep);
                }
                if let Some(target) = planet_id_opt {
                    rep_pid = target;
                }
                Ok(PyRep::keyval([
                    ("planetID", PyRep::Integer(rep_pid)),
                    ("ownerID", PyRep::Integer(char_id)),
                    ("commandCenterLevel", PyRep::Integer(rep_cc_lvl as i64)),
                    ("pins", PyRep::List(all_pins)),
                    ("links", PyRep::List(all_links)),
                    ("routes", PyRep::List(all_routes)),
                ]))
            });
            Some(res)
        }

        ("planetMgr", "GetCommandPinsForPlanet") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetCommandPinsForPlanet requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let res = ctx.db.with_snapshot(|snap| {
                let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)) else {
                    return Ok(PyRep::List(Vec::new()));
                };
                let net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let cmd_pins: Vec<PyRep> = net
                    .pins
                    .iter()
                    .filter(|p| is_command_center_pin(&ctx.sde, p.type_id))
                    .map(|p| {
                        PyRep::keyval([
                            ("pinID", PyRep::Integer(p.pin_id)),
                            ("typeID", PyRep::Integer(p.type_id as i64)),
                            ("latitude", PyRep::Real(p.latitude)),
                            ("longitude", PyRep::Real(p.longitude)),
                            ("cpuUsage", PyRep::Real(p.cpu_usage)),
                            ("powergridUsage", PyRep::Real(p.pg_usage)),
                            ("level", PyRep::Integer(col.command_center_level as i64)),
                        ])
                    })
                    .collect();
                Ok(PyRep::List(cmd_pins))
            });
            Some(res)
        }

        ("planetMgr", "GetExtractorsForPlanet") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetExtractorsForPlanet requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let res = ctx.db.with_snapshot(|snap| {
                let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)) else {
                    return Ok(PyRep::List(Vec::new()));
                };
                let net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let ext_pins: Vec<PyRep> = net
                    .pins
                    .iter()
                    .filter(|p| {
                        p.type_id == 2848
                            || p.extractor_head_count > 0
                            || ctx.sde.types.get(&p.type_id).map(|t| t.group_id == 1026 || t.group_id == 1063).unwrap_or(false)
                    })
                    .map(|p| {
                        PyRep::keyval([
                            ("pinID", PyRep::Integer(p.pin_id)),
                            ("typeID", PyRep::Integer(p.type_id as i64)),
                            ("latitude", PyRep::Real(p.latitude)),
                            ("longitude", PyRep::Real(p.longitude)),
                            ("cpuUsage", PyRep::Real(p.cpu_usage)),
                            ("powergridUsage", PyRep::Real(p.pg_usage)),
                            ("headCount", PyRep::Integer(p.extractor_head_count as i64)),
                            ("cycleTimeSeconds", PyRep::Integer(p.extractor_cycle_seconds as i64)),
                        ])
                    })
                    .collect();
                Ok(PyRep::List(ext_pins))
            });
            Some(res)
        }

        ("planetMgr", "GetCommandCenterLevel") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetCommandCenterLevel requires planetID or bound planetMgr moniker",
                )));
            };
            let lvl = ctx.db.with_snapshot(|snap| {
                snap.planetary_colonies
                    .get(&(char_id, planet_id))
                    .map(|c| c.command_center_level as i64)
                    .unwrap_or(0)
            });
            Some(Ok(PyRep::Integer(lvl)))
        }

        ("planetMgr", "GetPin") => {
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
                    "GetPin requires planetID or bound planetMgr moniker",
                )));
            };
            let res = ctx.db.with_snapshot(|snap| {
                let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)) else {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("No colony on planet {planet_id}"),
                    ));
                };
                let net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let Some(pin) = net.pins.iter().find(|p| p.pin_id == pin_id) else {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::PinDoesNotExist,
                    )));
                };
                let schem_id = pin.schematic_id.unwrap_or(0);
                let cycle_secs = if pin.extractor_cycle_seconds > 0 {
                    pin.extractor_cycle_seconds as i64
                } else if let Some(si) = ctx.sde.planet_schematics.get(&schem_id) {
                    si.cycle_time as i64
                } else {
                    0
                };
                Ok(PyRep::keyval([
                    ("pinID", PyRep::Integer(pin.pin_id)),
                    ("typeID", PyRep::Integer(pin.type_id as i64)),
                    ("latitude", PyRep::Real(pin.latitude)),
                    ("longitude", PyRep::Real(pin.longitude)),
                    ("cpuUsage", PyRep::Real(pin.cpu_usage)),
                    ("powergridUsage", PyRep::Real(pin.pg_usage)),
                    ("schematicID", PyRep::Integer(schem_id as i64)),
                    ("cycleTimeSeconds", PyRep::Integer(cycle_secs)),
                    ("headCount", PyRep::Integer(pin.extractor_head_count as i64)),
                    ("resourceTypeID", PyRep::Integer(pin.extractor_resource_type_id.unwrap_or(0) as i64)),
                ]))
            });
            Some(res)
        }

        ("planetMgr", "UserAbandonPlanet") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UserAbandonPlanet requires planetID or bound planetMgr moniker",
                )));
            };
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                if snap.planetary_colonies.remove(&(char_id, planet_id)).is_none() {
                    return Err(RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("No colony on planet {planet_id} to abandon"),
                    ));
                }
                snap.owner_notes.remove(&pi_network_note_id(char_id, planet_id));
                snap.planetary_colony_layouts.remove(&(char_id, planet_id));
                Ok(PyRep::Bool(true))
            });
            if res.is_ok() {
                // `planetSvc.OnMajorPlanetStateUpdate(planetID, numCommandCentersChanged)` refreshes the client PI planet view on Command Center abandonment.
                ctx.emit_typed(
                    crate::router::NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnMajorPlanetStateUpdate {
                        planet_id,
                        num_command_centers_changed: true,
                    },
                );
            }
            Some(res)
        }

        ("planetMgr", "UserUpdateNetwork") => {
            let (_, char_id) = match require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if matches!(args.first(), Some(PyRep::Integer(_)))
                && args.get(1).is_some()
                && !matches!(args.get(1), Some(PyRep::List(_) | PyRep::Tuple(_)))
            {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UserUpdateNetwork only accepts (planetID, [commandStream])",
                )));
            }
            let (planet_id_opt, cmd_list_opt) = match (args.first(), args.get(1)) {
                (Some(PyRep::Integer(pid)), Some(PyRep::List(cmds) | PyRep::Tuple(cmds))) => {
                    (Some(*pid), Some(cmds.as_slice()))
                }
                (Some(PyRep::List(cmds) | PyRep::Tuple(cmds)), maybe_pid) => (
                    bound_planet.or_else(|| maybe_pid.and_then(|v| v.as_i64())),
                    Some(cmds.as_slice()),
                ),
                (Some(PyRep::Integer(pid)), None) => (Some(*pid), None),
                _ => (bound_planet, None),
            };
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UserUpdateNetwork requires planetID and a commandStream list",
                )));
            };
            if !(40_000_000..50_000_000).contains(&planet_id) {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Planet ID {planet_id} is outside 40000000..50000000"),
                )));
            }
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    "Session has no active solar system",
                )));
            };
            let Some(planet_cel) = ctx
                .sde
                .celestial(planet_id)
                .filter(|c| c.group_id == 7 && c.solar_system_id == sys_id)
            else {
                let planet_name = ctx
                    .sde
                    .celestial(planet_id)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| format!("Planet {planet_id}"));
                return Some(Err(RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::CannotDeployCommandCenterFromAfar,
                    [("planetName", UserErrorArg::Str(planet_name))],
                ))));
            };
            if let Err(e) = resolve_sde_planet_p0_extraction_fault(ctx, sys_id, planet_id, None) {
                return Some(Err(e));
            }
            let planet_restriction_type_id = ctx
                .sde
                .types
                .get(&planet_cel.type_id)
                .map(|pt| pt.variation_parent_type_id.unwrap_or(pt.type_id))
                .unwrap_or(planet_cel.type_id);
            let Some(commands) = cmd_list_opt.filter(|c| !c.is_empty()) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "UserUpdateNetwork requires a non-empty commandStream",
                )));
            };

            let mut parsed_commands = Vec::with_capacity(commands.len());
            for cmd_rep in commands {
                match parse_pi_network_command(cmd_rep) {
                    Ok(cmd) => parsed_commands.push(cmd),
                    Err(e) => return Some(Err(e)),
                }
            }

            let active_ship_id = session.ship_id;
            let is_docked = session.station_id.is_some() || session.structure_id.is_some();
            let now_unix = ctx.now_unix();

            // `try_pi_mut_snapshot` wraps `WorldRepository::try_with_mut_snapshot`, which atomically
            // restores the entire working snapshot and never rewinds monotonic entity IDs on `Err`.
            let res = try_pi_mut_snapshot(&ctx.db, |snap| {
                let had_colony_before = snap.planetary_colonies.contains_key(&(char_id, planet_id));
                let mut total_isk_spent = 0.0_f64;
                let mut client_to_server_pin_id: HashMap<i64, i64> = HashMap::new();
                let uctx = PiUpdateContext {
                    ctx,
                    char_id,
                    planet_id,
                    sys_id,
                    planet_restriction_type_id,
                    active_ship_id,
                    is_docked,
                    now_unix,
                };

                for cmd in parsed_commands {
                    apply_pi_network_command(
                        &uctx,
                        snap,
                        &mut client_to_server_pin_id,
                        &mut total_isk_spent,
                        cmd,
                    )?;
                }

                let col = snap
                    .planetary_colonies
                    .get(&(char_id, planet_id))
                    .cloned()
                    .ok_or_else(|| {
                        RpcFault::internal(
                            InternalFaultKind::NotFound,
                            format!("No colony on planet {planet_id}"),
                        )
                    })?;
                let net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
                let (pins_rep, links_rep, _) = format_pi_pins_links(&net);
                let cc_changed = !had_colony_before;
                Ok((
                    cc_changed,
                    PyRep::keyval([
                        ("planetID", PyRep::Integer(planet_id)),
                        ("currentLevel", PyRep::Integer(col.command_center_level as i64)),
                        ("commandCenterLevel", PyRep::Integer(col.command_center_level as i64)),
                        ("pinsCount", PyRep::Integer(net.pins.len() as i64)),
                        ("linksCount", PyRep::Integer(net.links.len() as i64)),
                        ("cpuUsed", PyRep::Real(net.cpu_used)),
                        ("cpuMax", PyRep::Real(net.cpu_max)),
                        ("cpuCapacity", PyRep::Integer(net.cpu_max.round() as i64)),
                        ("powerUsed", PyRep::Real(net.pg_used)),
                        ("powergridUsed", PyRep::Real(net.pg_used)),
                        ("powergridMax", PyRep::Real(net.pg_max)),
                        ("powerCapacity", PyRep::Integer(net.pg_max.round() as i64)),
                        ("totalCostISK", PyRep::Real(total_isk_spent)),
                        ("pins", PyRep::List(pins_rep)),
                        ("links", PyRep::List(links_rep)),
                    ]),
                ))
            });

            match res {
                Ok((cc_changed, rep)) => {
                    if cc_changed {
                        // `planetSvc.OnMajorPlanetStateUpdate(planetID, numCommandCentersChanged)` refreshes the client PI planet view on Command Center deployment.
                        ctx.emit_typed(
                            crate::router::NotificationTarget::Character(char_id),
                            crate::router::notify_registry::OnMajorPlanetStateUpdate {
                                planet_id,
                                num_command_centers_changed: true,
                            },
                        );
                    }
                    Some(Ok(rep))
                }
                Err(e) => Some(Err(e)),
            }
        }

        _ => None,
    }
}

struct PiUpdateContext<'a> {
    ctx: &'a ServerContext,
    char_id: i64,
    planet_id: i64,
    sys_id: u32,
    planet_restriction_type_id: TypeId,
    active_ship_id: Option<i64>,
    is_docked: bool,
    now_unix: u64,
}

fn require_f64_arg(rep: Option<&PyRep>, field: &str) -> Result<f64, RpcFault> {
    rep.and_then(PyRep::as_f64)
        .filter(|v| v.is_finite())
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                format!("Missing or non-finite numeric argument `{field}`"),
            )
        })
}

fn require_i64_arg(rep: Option<&PyRep>, field: &str) -> Result<i64, RpcFault> {
    match rep {
        Some(PyRep::Integer(v)) => Ok(*v),
        _ => Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Missing or non-integer argument `{field}`"),
        )),
    }
}

fn parse_valid_head_radius(rep: &PyRep) -> Result<f64, RpcFault> {
    let PyRep::Real(r) = rep else {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "COMMAND_INSTALLPROGRAM headRadius must be a finite float in (0, 1)",
        ));
    };
    if !r.is_finite() || *r <= 0.0 || *r >= 1.0 {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("COMMAND_INSTALLPROGRAM headRadius {r} out of valid range (0, 1)"),
        ));
    }
    Ok(*r)
}

fn parse_install_program_heads(rep: &PyRep) -> Result<Vec<(i64, f64, f64)>, RpcFault> {
    let (PyRep::List(list) | PyRep::Tuple(list)) = rep else {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "InstallProgram `heads` must be a list of (headID, latitude, longitude) tuples",
        ));
    };
    if list.is_empty() {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Extractor head count must be in 1..=10",
        ));
    }
    if list.len() > 10 {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::CannotPlaceHeadLimitReached,
        )));
    }
    let mut out = Vec::with_capacity(list.len());
    let mut seen_ids = HashSet::with_capacity(list.len());
    for entry in list {
        let (PyRep::Tuple(t) | PyRep::List(t)) = entry else {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                "Each extractor head entry must be a (headID, latitude, longitude) tuple",
            ));
        };
        if t.len() != 3 {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                "Each extractor head entry must have exact arity 3: (headID, latitude, longitude)",
            ));
        }
        let hid = require_i64_arg(t.first(), "headID")?;
        if !seen_ids.insert(hid) {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                format!("Duplicate extractor head ID {hid}"),
            ));
        }
        let hlat = require_f64_arg(t.get(1), "latitude")?;
        let hlon = require_f64_arg(t.get(2), "longitude")?;
        out.push((hid, hlat, hlon));
    }
    Ok(out)
}

fn parse_pi_network_command(cmd_rep: &PyRep) -> Result<PiNetworkCommand, RpcFault> {
    match cmd_rep {
        PyRep::Tuple(els) | PyRep::List(els) => parse_pi_tuple_command(els),
        PyRep::KeyVal(kv) => parse_pi_dict_command(kv),
        PyRep::Dict(entries) => {
            let mut kv = HashMap::with_capacity(entries.len());
            for (k, v) in entries {
                if let Some(ks) = k.as_str() {
                    kv.insert(ks.to_string(), v.clone());
                }
            }
            parse_pi_dict_command(&kv)
        }
        _ => Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Each command must be a tuple, list, KeyVal, or Dict",
        )),
    }
}

fn parse_pi_tuple_command(els: &[PyRep]) -> Result<PiNetworkCommand, RpcFault> {
    let cmd_id = require_i64_arg(els.first(), "commandID")?;
    match cmd_id {
        COMMAND_CREATEPIN => match els.len() {
            5 => Ok(PiNetworkCommand::CreatePin {
                pin_id_raw: extract_pi_pin_id(els.get(1)),
                type_id_raw: require_i64_arg(els.get(2), "typeID")?,
                lat: require_f64_arg(els.get(3), "latitude")?,
                lon: require_f64_arg(els.get(4), "longitude")?,
            }),
            4 => Ok(PiNetworkCommand::CreatePin {
                pin_id_raw: 0,
                type_id_raw: require_i64_arg(els.get(1), "typeID")?,
                lat: require_f64_arg(els.get(2), "latitude")?,
                lon: require_f64_arg(els.get(3), "longitude")?,
            }),
            _ => Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                "COMMAND_CREATEPIN expects (1, pinID, typeID, lat, lon) or (1, typeID, lat, lon)",
            )),
        },
        COMMAND_REMOVEPIN => {
            if els.len() != 2 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_REMOVEPIN expects (2, pinID)",
                ));
            }
            Ok(PiNetworkCommand::RemovePin {
                pin_id_raw: extract_pi_pin_id(els.get(1)),
            })
        }
        COMMAND_CREATELINK => {
            if els.len() != 4 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_CREATELINK expects (3, endpoint1, endpoint2, level)",
                ));
            }
            Ok(PiNetworkCommand::CreateLink {
                src_raw: extract_pi_pin_id(els.get(1)),
                dst_raw: extract_pi_pin_id(els.get(2)),
                level_raw: require_i64_arg(els.get(3), "level")?,
            })
        }
        COMMAND_REMOVELINK => {
            if els.len() != 3 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_REMOVELINK expects (4, endpoint1, endpoint2)",
                ));
            }
            Ok(PiNetworkCommand::RemoveLink {
                src_raw: extract_pi_pin_id(els.get(1)),
                dst_raw: extract_pi_pin_id(els.get(2)),
            })
        }
        COMMAND_SETLINKLEVEL => {
            if els.len() != 4 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_SETLINKLEVEL expects (5, endpoint1, endpoint2, level)",
                ));
            }
            Ok(PiNetworkCommand::SetLinkLevel {
                src_raw: extract_pi_pin_id(els.get(1)),
                dst_raw: extract_pi_pin_id(els.get(2)),
                level_raw: require_i64_arg(els.get(3), "level")?,
            })
        }
        COMMAND_CREATEROUTE => {
            if els.len() != 5 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_CREATEROUTE expects (6, routeID, path, commodityTypeID, quantity)",
                ));
            }
            let (PyRep::List(p) | PyRep::Tuple(p)) = &els[2] else {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_CREATEROUTE path must be a list or tuple of pinIDs",
                ));
            };
            let path_raw = p.iter().map(|v| extract_pi_pin_id(Some(v))).collect();
            Ok(PiNetworkCommand::CreateRoute {
                route_id: require_i64_arg(els.get(1), "routeID")?,
                path_raw,
                commodity_type_raw: require_i64_arg(els.get(3), "commodityTypeID")?,
                qty_raw: require_i64_arg(els.get(4), "quantity")?,
            })
        }
        COMMAND_REMOVEROUTE if els.len() == 2 => Ok(PiNetworkCommand::RemoveRoute {
            route_id: require_i64_arg(els.get(1), "routeID")?,
        }),
        COMMAND_REMOVEROUTE | COMMAND_SETSCHEMATIC => {
            if els.len() != 3 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_SETSCHEMATIC expects (8, pinID, schematicID)",
                ));
            }
            Ok(PiNetworkCommand::SetSchematic {
                pin_id_raw: extract_pi_pin_id(els.get(1)),
                schematic_raw: require_i64_arg(els.get(2), "schematicID")?,
            })
        }
        COMMAND_UPGRADECOMMANDCENTER => match els.len() {
            3 => Ok(PiNetworkCommand::UpgradeCommandCenter {
                target_level_raw: require_i64_arg(els.get(2), "level")?,
            }),
            2 => Ok(PiNetworkCommand::UpgradeCommandCenter {
                target_level_raw: require_i64_arg(els.get(1), "level")?,
            }),
            _ => Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                "COMMAND_UPGRADECOMMANDCENTER expects (9, pinID, targetLevel) or (9, targetLevel)",
            )),
        },
        COMMAND_INSTALLPROGRAM => {
            // Canonical V24 wire tuple carries fixed non-overloaded arity:
            // `(COMMAND_INSTALLPROGRAM, pinID, resourceTypeID, headRadius)`.
            if els.len() != 4 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_INSTALLPROGRAM tuple must have exact arity 4: (10, pinID, resourceTypeID, headRadius)",
                ));
            }
            let pin_id_raw = extract_pi_pin_id(els.get(1));
            let resource_type_raw = require_i64_arg(els.get(2), "resourceTypeID")?;
            let head_radius = parse_valid_head_radius(&els[3])?;
            Ok(PiNetworkCommand::InstallProgram {
                pin_id_raw,
                resource_type_raw,
                head_radius,
                cycle_seconds: DEFAULT_EXTRACTOR_CYCLE_SECS,
                duration: ProgramDurationSpec::Default,
                heads: None,
            })
        }
        COMMAND_KILLEXTRACTORHEAD => {
            if els.len() != 3 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_KILLEXTRACTORHEAD expects (13, pinID, headID)",
                ));
            }
            Ok(PiNetworkCommand::KillExtractorHead {
                pin_id_raw: extract_pi_pin_id(els.get(1)),
                head_id: require_i64_arg(els.get(2), "headID")?,
            })
        }
        COMMAND_ADDEXTRACTORHEAD => {
            if els.len() != 5 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_ADDEXTRACTORHEAD expects (14, pinID, headID, latitude, longitude)",
                ));
            }
            Ok(PiNetworkCommand::AddExtractorHead {
                pin_id_raw: extract_pi_pin_id(els.get(1)),
                head_id: require_i64_arg(els.get(2), "headID")?,
                lat: require_f64_arg(els.get(3), "latitude")?,
                lon: require_f64_arg(els.get(4), "longitude")?,
            })
        }
        COMMAND_MOVEEXTRACTORHEAD => {
            if els.len() != 5 {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "COMMAND_MOVEEXTRACTORHEAD expects (15, pinID, headID, latitude, longitude)",
                ));
            }
            Ok(PiNetworkCommand::MoveExtractorHead {
                pin_id_raw: extract_pi_pin_id(els.get(1)),
                head_id: require_i64_arg(els.get(2), "headID")?,
                lat: require_f64_arg(els.get(3), "latitude")?,
                lon: require_f64_arg(els.get(4), "longitude")?,
            })
        }
        other => Err(RpcFault::internal(
            InternalFaultKind::NotSupported,
            format!("Unsupported UserUpdateNetwork command code {other}"),
        )),
    }
}

fn parse_pi_dict_command(kv: &HashMap<String, PyRep>) -> Result<PiNetworkCommand, RpcFault> {
    let cmd_id = require_i64_arg(kv.get("commandID").or_else(|| kv.get("cmd")), "commandID")?;
    match cmd_id {
        COMMAND_CREATEPIN => Ok(PiNetworkCommand::CreatePin {
            pin_id_raw: extract_pi_pin_id(kv.get("pinID")),
            type_id_raw: require_i64_arg(kv.get("typeID"), "typeID")?,
            lat: require_f64_arg(kv.get("latitude"), "latitude")?,
            lon: require_f64_arg(kv.get("longitude"), "longitude")?,
        }),
        COMMAND_REMOVEPIN => Ok(PiNetworkCommand::RemovePin {
            pin_id_raw: extract_pi_pin_id(kv.get("pinID")),
        }),
        COMMAND_CREATELINK => Ok(PiNetworkCommand::CreateLink {
            src_raw: extract_pi_pin_id(kv.get("endpoint1").or_else(|| kv.get("sourcePinID"))),
            dst_raw: extract_pi_pin_id(kv.get("endpoint2").or_else(|| kv.get("destPinID"))),
            level_raw: require_i64_arg(kv.get("level"), "level")?,
        }),
        COMMAND_REMOVELINK => Ok(PiNetworkCommand::RemoveLink {
            src_raw: extract_pi_pin_id(kv.get("endpoint1").or_else(|| kv.get("sourcePinID"))),
            dst_raw: extract_pi_pin_id(kv.get("endpoint2").or_else(|| kv.get("destPinID"))),
        }),
        COMMAND_SETLINKLEVEL => Ok(PiNetworkCommand::SetLinkLevel {
            src_raw: extract_pi_pin_id(kv.get("endpoint1").or_else(|| kv.get("sourcePinID"))),
            dst_raw: extract_pi_pin_id(kv.get("endpoint2").or_else(|| kv.get("destPinID"))),
            level_raw: require_i64_arg(kv.get("level"), "level")?,
        }),
        COMMAND_CREATEROUTE => {
            let route_id = require_i64_arg(kv.get("routeID"), "routeID")?;
            let path_rep = kv.get("path").ok_or_else(|| {
                RpcFault::internal(InternalFaultKind::InvalidArgument, "Missing `path` in CreateRoute")
            })?;
            let (PyRep::List(p) | PyRep::Tuple(p)) = path_rep else {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "CreateRoute `path` must be a list or tuple",
                ));
            };
            Ok(PiNetworkCommand::CreateRoute {
                route_id,
                path_raw: p.iter().map(|v| extract_pi_pin_id(Some(v))).collect(),
                commodity_type_raw: require_i64_arg(
                    kv.get("commodityTypeID").or_else(|| kv.get("typeID")),
                    "commodityTypeID",
                )?,
                qty_raw: require_i64_arg(kv.get("quantity"), "quantity")?,
            })
        }
        COMMAND_REMOVEROUTE => Ok(PiNetworkCommand::RemoveRoute {
            route_id: require_i64_arg(kv.get("routeID"), "routeID")?,
        }),
        COMMAND_SETSCHEMATIC => Ok(PiNetworkCommand::SetSchematic {
            pin_id_raw: extract_pi_pin_id(kv.get("pinID")),
            schematic_raw: require_i64_arg(kv.get("schematicID"), "schematicID")?,
        }),
        COMMAND_UPGRADECOMMANDCENTER => Ok(PiNetworkCommand::UpgradeCommandCenter {
            target_level_raw: require_i64_arg(
                kv.get("level").or_else(|| kv.get("targetLevel")),
                "level",
            )?,
        }),
        COMMAND_INSTALLPROGRAM => {
            if kv.contains_key("headCount") {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "InstallProgram KeyVal must supply explicit `heads` instead of count-only `headCount`",
                ));
            }
            let pin_id_raw = extract_pi_pin_id(kv.get("pinID"));
            let resource_type_raw = require_i64_arg(kv.get("resourceTypeID"), "resourceTypeID")?;
            let head_radius = match kv.get("headRadius") {
                Some(rep) => parse_valid_head_radius(rep)?,
                None => DEFAULT_EXTRACTOR_HEAD_RADIUS,
            };
            let cycle_seconds = match (kv.get("cycleTimeSeconds"), kv.get("cycleTime")) {
                (Some(_), Some(_)) => {
                    return Err(RpcFault::internal(
                        InternalFaultKind::InvalidArgument,
                        "InstallProgram cannot specify both `cycleTimeSeconds` and `cycleTime`",
                    ));
                }
                (Some(rep), None) | (None, Some(rep)) => {
                    let cyc = require_i64_arg(Some(rep), "cycleTimeSeconds")?;
                    if cyc <= 0 {
                        return Err(RpcFault::internal(
                            InternalFaultKind::InvalidArgument,
                            "cycleTimeSeconds must be positive",
                        ));
                    }
                    (cyc as u64).clamp(60, MAX_EXTRACTOR_PROGRAM_SECS)
                }
                (None, None) => DEFAULT_EXTRACTOR_CYCLE_SECS,
            };
            let duration = match (kv.get("durationSeconds"), kv.get("expiryTime")) {
                (Some(_), Some(_)) => {
                    return Err(RpcFault::internal(
                        InternalFaultKind::InvalidArgument,
                        "InstallProgram cannot specify both `durationSeconds` and `expiryTime`",
                    ));
                }
                (Some(d_rep), None) => {
                    let d = require_i64_arg(Some(d_rep), "durationSeconds")?;
                    if d <= 0 {
                        return Err(RpcFault::internal(
                            InternalFaultKind::InvalidArgument,
                            "durationSeconds must be positive",
                        ));
                    }
                    ProgramDurationSpec::RelativeSeconds(d as u64)
                }
                (None, Some(e_rep)) => {
                    let exp = require_i64_arg(Some(e_rep), "expiryTime")?;
                    if exp <= 0 {
                        return Err(RpcFault::internal(
                            InternalFaultKind::InvalidArgument,
                            "expiryTime must be a positive unix timestamp",
                        ));
                    }
                    ProgramDurationSpec::AbsoluteExpiryUnix(exp as u64)
                }
                (None, None) => ProgramDurationSpec::Default,
            };
            let heads = match kv.get("heads") {
                Some(h_rep) => Some(parse_install_program_heads(h_rep)?),
                None => None,
            };
            Ok(PiNetworkCommand::InstallProgram {
                pin_id_raw,
                resource_type_raw,
                head_radius,
                cycle_seconds,
                duration,
                heads,
            })
        }
        COMMAND_KILLEXTRACTORHEAD => Ok(PiNetworkCommand::KillExtractorHead {
            pin_id_raw: extract_pi_pin_id(kv.get("pinID")),
            head_id: require_i64_arg(kv.get("headID"), "headID")?,
        }),
        COMMAND_ADDEXTRACTORHEAD => Ok(PiNetworkCommand::AddExtractorHead {
            pin_id_raw: extract_pi_pin_id(kv.get("pinID")),
            head_id: require_i64_arg(kv.get("headID"), "headID")?,
            lat: require_f64_arg(kv.get("latitude"), "latitude")?,
            lon: require_f64_arg(kv.get("longitude"), "longitude")?,
        }),
        COMMAND_MOVEEXTRACTORHEAD => Ok(PiNetworkCommand::MoveExtractorHead {
            pin_id_raw: extract_pi_pin_id(kv.get("pinID")),
            head_id: require_i64_arg(kv.get("headID"), "headID")?,
            lat: require_f64_arg(kv.get("latitude"), "latitude")?,
            lon: require_f64_arg(kv.get("longitude"), "longitude")?,
        }),
        other => Err(RpcFault::internal(
            InternalFaultKind::NotSupported,
            format!("Unsupported UserUpdateNetwork command code {other}"),
        )),
    }
}

fn debit_colony_wallet_fault(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    cost_isk: f64,
    ref_type: &str,
    reason: String,
) -> Result<(), RpcFault> {
    let cost_cents = IskCents::from_f64_isk(cost_isk);
    if let Some(ch) = snap.characters.get_mut(&char_id) {
        if ch.balance < cost_cents {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::CannotBuildNotEnoughCash,
                [("cost", UserErrorArg::IskCents(cost_cents))],
            )));
        }
        ch.balance = ch.balance.checked_sub(cost_cents).unwrap_or(IskCents(0));
        let bal_after = ch.balance;
        snap.append_journal(char_id, ref_type, cost_cents, bal_after, reason);
    }
    Ok(())
}

fn require_colony_and_network(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    planet_id: i64,
) -> Result<(PlanetaryColonyRecord, PiColonyNetworkState), RpcFault> {
    let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)).cloned() else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::CannotManagePlanetWithoutCommandCenter,
        )));
    };
    let net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
    Ok((col, net))
}

fn resolve_mapped_pin_id(map: &HashMap<i64, i64>, raw: i64) -> i64 {
    map.get(&raw).copied().unwrap_or(raw)
}

fn apply_pi_network_command(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &mut HashMap<i64, i64>,
    total_isk_spent: &mut f64,
    cmd: PiNetworkCommand,
) -> Result<(), RpcFault> {
    match cmd {
        PiNetworkCommand::CreatePin {
            pin_id_raw,
            type_id_raw,
            lat,
            lon,
        } => apply_create_pin(uctx, snap, pin_map, total_isk_spent, pin_id_raw, type_id_raw, lat, lon),
        PiNetworkCommand::RemovePin { pin_id_raw } => {
            apply_remove_pin(uctx, snap, pin_map, pin_id_raw)
        }
        PiNetworkCommand::CreateLink {
            src_raw,
            dst_raw,
            level_raw,
        } => apply_create_link(uctx, snap, pin_map, total_isk_spent, src_raw, dst_raw, level_raw),
        PiNetworkCommand::RemoveLink { src_raw, dst_raw } => {
            apply_remove_link(uctx, snap, pin_map, src_raw, dst_raw)
        }
        PiNetworkCommand::SetLinkLevel {
            src_raw,
            dst_raw,
            level_raw,
        } => apply_set_link_level(uctx, snap, pin_map, total_isk_spent, src_raw, dst_raw, level_raw),
        PiNetworkCommand::CreateRoute {
            route_id,
            path_raw,
            commodity_type_raw,
            qty_raw,
        } => apply_create_route(uctx, snap, pin_map, route_id, path_raw, commodity_type_raw, qty_raw),
        PiNetworkCommand::RemoveRoute { route_id } => apply_remove_route(uctx, snap, route_id),
        PiNetworkCommand::SetSchematic {
            pin_id_raw,
            schematic_raw,
        } => apply_set_schematic(uctx, snap, pin_map, pin_id_raw, schematic_raw),
        PiNetworkCommand::UpgradeCommandCenter { target_level_raw } => {
            apply_upgrade_command_center(uctx, snap, total_isk_spent, target_level_raw)
        }
        PiNetworkCommand::InstallProgram {
            pin_id_raw,
            resource_type_raw,
            head_radius,
            cycle_seconds,
            duration,
            heads,
        } => apply_install_program(
            uctx,
            snap,
            pin_map,
            pin_id_raw,
            resource_type_raw,
            head_radius,
            cycle_seconds,
            duration,
            heads,
        ),
        PiNetworkCommand::KillExtractorHead { pin_id_raw, head_id } => {
            apply_kill_extractor_head(uctx, snap, pin_map, pin_id_raw, head_id)
        }
        PiNetworkCommand::AddExtractorHead {
            pin_id_raw,
            head_id,
            lat,
            lon,
        } => apply_add_extractor_head(uctx, snap, pin_map, pin_id_raw, head_id, lat, lon),
        PiNetworkCommand::MoveExtractorHead {
            pin_id_raw,
            head_id,
            lat,
            lon,
        } => apply_move_extractor_head(uctx, snap, pin_map, pin_id_raw, head_id, lat, lon),
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_create_pin(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &mut HashMap<i64, i64>,
    total_isk_spent: &mut f64,
    pin_id_raw: i64,
    type_id_raw: i64,
    lat: f64,
    lon: f64,
) -> Result<(), RpcFault> {
    let Ok(pin_type_id) = TypeId::try_from(type_id_raw) else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::InvalidPinType,
        )));
    };
    validate_pi_radians(lat, lon)?;

    if is_command_center_type(uctx.ctx, pin_type_id) {
        if uctx.is_docked {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::CannotBuildCommandPinWithoutShip,
            )));
        }
        let Some(ship_id) = uctx.active_ship_id else {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::CannotBuildCommandPinWithoutShip,
            )));
        };
        if snap.planetary_colonies.contains_key(&(uctx.char_id, uctx.planet_id)) {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::CannotBuildMultipleCommandPins,
            )));
        }
        let char_colony_count = snap
            .planetary_colonies
            .keys()
            .filter(|(cid, _)| *cid == uctx.char_id)
            .count();
        let ipc_level = snap
            .skills
            .get(&uctx.char_id)
            .and_then(|m| m.get(&2495))
            .map(|s| s.level.clamp(0, 5))
            .unwrap_or(0);
        if char_colony_count >= 1 + (ipc_level as usize) {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::CannotPlaceCommandCenterNotEnoughSkill,
                [("maxPlanets", UserErrorArg::Int((1 + ipc_level) as i64))],
            )));
        }
        if let Some(cc_sde_type) = uctx.ctx.sde.types.get(&pin_type_id) {
            if let Some(&req_pt) = cc_sde_type.default_attributes.get(&ATTR_PLANET_RESTRICTION) {
                let req_id = req_pt as u32;
                if req_id > 0
                    && uctx.planet_restriction_type_id > 0
                    && req_id != uctx.planet_restriction_type_id
                {
                    return Err(RpcFault::client(ClientError::user(
                        UserErrorKey::CannotCreatePinWrongPlanetType,
                    )));
                }
            }
        }
        if pin_id_raw > 0 && pin_map.contains_key(&pin_id_raw) {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                format!("Duplicate pin ID {pin_id_raw}"),
            ));
        }
        let matching_cc_item_id = snap
            .items
            .values()
            .filter(|it| {
                it.type_id == pin_type_id
                    && it.quantity >= 1
                    && it.location_id == ship_id
                    && matches!(
                        it.flag,
                        InventoryFlag::Cargo | InventoryFlag::SpecializedCommandCenterHold
                    )
                    && snap
                        .validate_item_for_consumption(
                            it,
                            &eve_db::ConsumeExactOptions::for_owner_exact(
                                Some(uctx.char_id),
                                uctx.char_id,
                                eve_db::ItemClassPolicy::ExactAssembledItem,
                            ),
                        )
                        .is_ok()
            })
            .map(|it| it.item_id)
            .min();
        let Some(cc_item_id) = matching_cc_item_id else {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::CannotBuildCommandPin,
            )));
        };
        if let Some(cc_item) = snap.items.get(&cc_item_id).cloned() {
            snap.consume_exact_item_quantity(
                cc_item_id,
                1,
                eve_db::ConsumeExactOptions::for_owner_exact(
                    Some(uctx.char_id),
                    cc_item.owner_id,
                    eve_db::ItemClassPolicy::ExactAssembledItem,
                ),
            )
            .map_err(|_| {
                RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::ItemLocked,
                    [("item", UserErrorArg::TypeId(i64::from(pin_type_id)))],
                ))
            })?;
        }
        snap.next_entity_id += 1;
        let server_pin_id = snap.next_entity_id;
        if pin_id_raw > 0 {
            pin_map.insert(pin_id_raw, server_pin_id);
        }
        let (cpu_max, pg_max) = cc_level_cpu_pg(0);
        let net = PiColonyNetworkState {
            pins: vec![PiPinState {
                pin_id: server_pin_id,
                type_id: pin_type_id,
                latitude: lat,
                longitude: lon,
                ..Default::default()
            }],
            cpu_max,
            pg_max,
            last_simulated_unix: uctx.now_unix,
            ..Default::default()
        };
        snap.planetary_colonies.insert(
            (uctx.char_id, uctx.planet_id),
            PlanetaryColonyRecord {
                planet_id: uctx.planet_id,
                owner_id: uctx.char_id,
                solar_system_id: uctx.sys_id,
                command_center_level: 0,
                pins_count: 1,
                extracted_commodities: HashMap::new(),
                last_extracted_unix: 0,
            },
        );
        save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
        return Ok(());
    }

    let (_, mut net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    if pin_id_raw > 0
        && (pin_map.contains_key(&pin_id_raw) || net.pins.iter().any(|p| p.pin_id == pin_id_raw))
    {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Pin ID {pin_id_raw} already exists"),
        ));
    }
    let (pin_cpu, pin_pg, pin_cost_isk) = resolve_pi_pin_stats(uctx.ctx, pin_type_id);
    if net.cpu_used + pin_cpu > net.cpu_max + 1e-6 || net.pg_used + pin_pg > net.pg_max + 1e-6 {
        let key = if net.cpu_used + pin_cpu > net.cpu_max + 1e-6 {
            UserErrorKey::CannotAddToColonyCPUUsageExceeded
        } else {
            UserErrorKey::CannotAddToColonyPowerUsageExceeded
        };
        return Err(RpcFault::client(ClientError::user_with_args(
            key,
            [("typeName", UserErrorArg::TypeId(i64::from(pin_type_id)))],
        )));
    }
    debit_colony_wallet_fault(
        snap,
        uctx.char_id,
        pin_cost_isk,
        "PlanetPinConstruction",
        format!("Constructed planetary pin type {pin_type_id}"),
    )?;
    *total_isk_spent += pin_cost_isk;
    snap.next_entity_id += 1;
    let mut server_pin_id = snap.next_entity_id;
    while net.pins.iter().any(|p| p.pin_id == server_pin_id) {
        snap.next_entity_id += 1;
        server_pin_id = snap.next_entity_id;
    }
    if pin_id_raw > 0 {
        pin_map.insert(pin_id_raw, server_pin_id);
    }
    net.cpu_used += pin_cpu;
    net.pg_used += pin_pg;
    net.pins.push(PiPinState {
        pin_id: server_pin_id,
        type_id: pin_type_id,
        latitude: lat,
        longitude: lon,
        cpu_usage: pin_cpu,
        pg_usage: pin_pg,
        ..Default::default()
    });
    if let Some(col_mut) = snap.planetary_colonies.get_mut(&(uctx.char_id, uctx.planet_id)) {
        col_mut.pins_count = net.pins.len() as u32;
    }
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_remove_pin(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
) -> Result<(), RpcFault> {
    let pin_id = resolve_mapped_pin_id(pin_map, pin_id_raw);
    let (_, mut net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    let Some(idx) = net.pins.iter().position(|p| p.pin_id == pin_id) else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::PinDoesNotExist,
        )));
    };
    let removed = net.pins.remove(idx);
    net.cpu_used = (net.cpu_used - removed.cpu_usage).max(0.0);
    net.pg_used = (net.pg_used - removed.pg_usage).max(0.0);
    net.links.retain(|l| {
        if l.source_pin_id == pin_id || l.dest_pin_id == pin_id {
            net.cpu_used = (net.cpu_used - l.cpu_usage).max(0.0);
            net.pg_used = (net.pg_used - l.pg_usage).max(0.0);
            false
        } else {
            true
        }
    });
    if let Some(col_mut) = snap.planetary_colonies.get_mut(&(uctx.char_id, uctx.planet_id)) {
        col_mut.pins_count = net.pins.len().max(1) as u32;
    }
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_create_link(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    total_isk_spent: &mut f64,
    src_raw: i64,
    dst_raw: i64,
    level_raw: i64,
) -> Result<(), RpcFault> {
    let src_id = resolve_mapped_pin_id(pin_map, src_raw);
    let dst_id = resolve_mapped_pin_id(pin_map, dst_raw);
    if src_id <= 0 || dst_id <= 0 || src_id == dst_id || !(0..=10).contains(&level_raw) {
        if src_id == dst_id && src_id > 0 && (0..=10).contains(&level_raw) {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::CannotLinkPinsToThemselves,
            )));
        }
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "CreateLink requires distinct positive pinIDs and level 0..=10",
        ));
    }
    let level = level_raw as u8;
    let (_, mut net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    let Some(p1) = net.pins.iter().find(|p| p.pin_id == src_id).cloned() else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::PinDoesNotExist,
        )));
    };
    let Some(p2) = net.pins.iter().find(|p| p.pin_id == dst_id).cloned() else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::PinDoesNotExist,
        )));
    };
    if net.links.iter().any(|l| {
        (l.source_pin_id == src_id && l.dest_pin_id == dst_id)
            || (l.source_pin_id == dst_id && l.dest_pin_id == src_id)
    }) {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::LinkAlreadyExists,
        )));
    }
    let length_km = (PLANET_SURFACE_SCALE_KM
        * spherical_central_angle_rad(p1.latitude, p1.longitude, p2.latitude, p2.longitude))
    .max(1.0);
    let (link_pg, link_cpu) = compute_pi_link_cost(length_km, level);
    if net.cpu_used + link_cpu > net.cpu_max + 1e-6 || net.pg_used + link_pg > net.pg_max + 1e-6 {
        let key = if net.cpu_used + link_cpu > net.cpu_max + 1e-6 {
            UserErrorKey::CannotAddToColonyCPUUsageExceeded
        } else {
            UserErrorKey::CannotAddToColonyPowerUsageExceeded
        };
        return Err(RpcFault::client(ClientError::user_with_args(
            key,
            [("typeName", UserErrorArg::Str("Planetary Link".to_owned()))],
        )));
    }
    let link_cost_isk = (2_500.0 + 10.0 * length_km) * 2.0_f64.powi(level as i32);
    debit_colony_wallet_fault(
        snap,
        uctx.char_id,
        link_cost_isk,
        "PlanetLinkConstruction",
        format!("Constructed planetary link ({src_id} <-> {dst_id}) level {level}"),
    )?;
    *total_isk_spent += link_cost_isk;
    net.cpu_used += link_cpu;
    net.pg_used += link_pg;
    net.links.push(PiLinkState {
        source_pin_id: src_id,
        dest_pin_id: dst_id,
        level,
        length_km,
        cpu_usage: link_cpu,
        pg_usage: link_pg,
        bandwidth: 1_250.0 * 2.0_f64.powi(level as i32),
    });
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_remove_link(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    src_raw: i64,
    dst_raw: i64,
) -> Result<(), RpcFault> {
    let src_id = resolve_mapped_pin_id(pin_map, src_raw);
    let dst_id = resolve_mapped_pin_id(pin_map, dst_raw);
    let (_, mut net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    let Some(idx) = net.links.iter().position(|l| {
        (l.source_pin_id == src_id && l.dest_pin_id == dst_id)
            || (l.source_pin_id == dst_id && l.dest_pin_id == src_id)
    }) else {
        return Err(RpcFault::internal(
            InternalFaultKind::NotFound,
            "Link not found",
        ));
    };
    let removed = net.links.remove(idx);
    net.cpu_used = (net.cpu_used - removed.cpu_usage).max(0.0);
    net.pg_used = (net.pg_used - removed.pg_usage).max(0.0);
    net.routes.retain(|r| {
        let used_removed = r.path.windows(2).any(|w| {
            (w[0] == src_id && w[1] == dst_id) || (w[0] == dst_id && w[1] == src_id)
        });
        !used_removed && has_pi_link_path_fault(&net.links, &r.path, 0.0).is_ok()
    });
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_set_link_level(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    total_isk_spent: &mut f64,
    src_raw: i64,
    dst_raw: i64,
    new_lvl_raw: i64,
) -> Result<(), RpcFault> {
    let src_id = resolve_mapped_pin_id(pin_map, src_raw);
    let dst_id = resolve_mapped_pin_id(pin_map, dst_raw);
    if !(1..=10).contains(&new_lvl_raw) {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Link upgrade level must be in 1..=10",
        ));
    }
    let new_level = new_lvl_raw as u8;
    let (_, mut net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    let Some(idx) = net.links.iter().position(|l| {
        (l.source_pin_id == src_id && l.dest_pin_id == dst_id)
            || (l.source_pin_id == dst_id && l.dest_pin_id == src_id)
    }) else {
        return Err(RpcFault::internal(
            InternalFaultKind::NotFound,
            "Link not found",
        ));
    };
    let old_link = net.links[idx].clone();
    if new_level <= old_link.level {
        if old_link.level >= 10 {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::CannotUpgradeLinkAlreadyMaxed,
                [("typeName", UserErrorArg::Str("Planetary Link".to_owned()))],
            )));
        }
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "New link level must exceed current level",
        ));
    }
    let (new_pg, new_cpu) = compute_pi_link_cost(old_link.length_km, new_level);
    let delta_cpu = (new_cpu - old_link.cpu_usage).max(0.0);
    let delta_pg = (new_pg - old_link.pg_usage).max(0.0);
    if net.cpu_used + delta_cpu > net.cpu_max + 1e-6 || net.pg_used + delta_pg > net.pg_max + 1e-6 {
        let key = if net.cpu_used + delta_cpu > net.cpu_max + 1e-6 {
            UserErrorKey::CannotAddToColonyCPUUsageExceeded
        } else {
            UserErrorKey::CannotAddToColonyPowerUsageExceeded
        };
        return Err(RpcFault::client(ClientError::user_with_args(
            key,
            [("typeName", UserErrorArg::Str("Planetary Link".to_owned()))],
        )));
    }
    let upgrade_cost_isk = (2_500.0 + 10.0 * old_link.length_km) * 2.0_f64.powi(new_level as i32);
    debit_colony_wallet_fault(
        snap,
        uctx.char_id,
        upgrade_cost_isk,
        "PlanetLinkUpgrade",
        format!("Upgraded planetary link ({src_id} <-> {dst_id}) to level {new_level}"),
    )?;
    *total_isk_spent += upgrade_cost_isk;
    net.cpu_used += delta_cpu;
    net.pg_used += delta_pg;
    net.links[idx].level = new_level;
    net.links[idx].cpu_usage = new_cpu;
    net.links[idx].pg_usage = new_pg;
    net.links[idx].bandwidth = 1_250.0 * 2.0_f64.powi(new_level as i32);
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_create_route(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    route_id: i64,
    path_raw: Vec<i64>,
    commodity_type_raw: i64,
    qty_raw: i64,
) -> Result<(), RpcFault> {
    let path_ids: Vec<i64> = path_raw
        .into_iter()
        .map(|pid| resolve_mapped_pin_id(pin_map, pid))
        .collect();
    let ctype = TypeId::try_from(commodity_type_raw).map_err(|_| {
        RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Invalid commodity type ID {commodity_type_raw}"),
        )
    })?;
    if qty_raw <= 0 {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Route quantity must be positive",
        ));
    }
    let qty = u32::try_from(qty_raw).map_err(|_| {
        RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Route commodity quantity {qty_raw} exceeds maximum u32"),
        )
    })?;
    let (_, mut net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    ensure_valid_pi_commodity_type_fault(&uctx.ctx.sde, ctype)?;
    if path_ids.len() < 2 {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::CreateRouteTooShort,
        )));
    }
    let unit_vol = uctx
        .ctx
        .sde
        .types
        .get(&ctype)
        .map(|t| t.volume.max(0.01))
        .unwrap_or(0.38);
    let route_bw = (qty as f64) * unit_vol;
    for win in path_ids.windows(2) {
        let (u, v) = (win[0], win[1]);
        let Some(link) = net.links.iter().find(|l| {
            (l.source_pin_id == u && l.dest_pin_id == v)
                || (l.source_pin_id == v && l.dest_pin_id == u)
        }) else {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::RouteFailedValidationLinkDoesNotExist,
            )));
        };
        let existing_bw: f64 = net
            .routes
            .iter()
            .filter(|r| {
                r.route_id != route_id
                    && r.path.windows(2).any(|w| {
                        (w[0] == u && w[1] == v) || (w[0] == v && w[1] == u)
                    })
            })
            .map(|r| {
                let r_vol = uctx
                    .ctx
                    .sde
                    .types
                    .get(&r.commodity_type_id)
                    .map(|t| t.volume.max(0.01))
                    .unwrap_or(0.38);
                (r.quantity as f64) * r_vol
            })
            .sum();
        if existing_bw + route_bw > link.bandwidth + 1e-6 {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::RouteFailedValidationNoBandwidthAvailable,
            )));
        }
    }
    net.routes.retain(|r| r.route_id != route_id);
    net.routes.push(PiRouteState {
        route_id,
        path: path_ids,
        commodity_type_id: ctype,
        quantity: qty,
    });
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_remove_route(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    route_id: i64,
) -> Result<(), RpcFault> {
    if let Some(col) = snap
        .planetary_colonies
        .get(&(uctx.char_id, uctx.planet_id))
        .cloned()
    {
        let mut net = load_pi_network(snap, uctx.char_id, uctx.planet_id, col.command_center_level);
        net.routes.retain(|r| r.route_id != route_id);
        save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    }
    Ok(())
}

fn apply_set_schematic(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
    schematic_raw: i64,
) -> Result<(), RpcFault> {
    let pin_id = resolve_mapped_pin_id(pin_map, pin_id_raw);
    let Some(schem_info) = u32::try_from(schematic_raw)
        .ok()
        .and_then(|sid| uctx.ctx.sde.planet_schematics.get(&sid))
    else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::InvalidSchematic,
        )));
    };
    if let Some(col) = snap
        .planetary_colonies
        .get(&(uctx.char_id, uctx.planet_id))
        .cloned()
    {
        let mut net = load_pi_network(snap, uctx.char_id, uctx.planet_id, col.command_center_level);
        if let Some(p) = net.pins.iter_mut().find(|p| p.pin_id == pin_id) {
            let is_factory = uctx
                .ctx
                .sde
                .types
                .get(&p.type_id)
                .is_some_and(|t| t.group_id == 1028);
            if !is_factory
                || (!schem_info.pins.is_empty() && !schem_info.pins.contains(&p.type_id))
            {
                return Err(RpcFault::client(ClientError::user(
                    UserErrorKey::CannotAssignSchematicToPinType,
                )));
            }
            p.schematic_id = Some(schem_info.schematic_id);
            p.last_cycle_unix = Some(uctx.now_unix);
        }
        save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    }
    Ok(())
}

fn apply_upgrade_command_center(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    total_isk_spent: &mut f64,
    target_lvl_raw: i64,
) -> Result<(), RpcFault> {
    if !(1..=5).contains(&target_lvl_raw) {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Target Command Center level must be in 1..=5",
        ));
    }
    let target_level = target_lvl_raw as u8;
    let (col, _) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    if target_level <= col.command_center_level {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Target level must exceed current level",
        ));
    }
    let cc_skill_lvl = snap
        .skills
        .get(&uctx.char_id)
        .and_then(|m| m.get(&2505))
        .map(|s| s.level)
        .unwrap_or(0);
    if cc_skill_lvl < target_level {
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::CantUpgradeCommandCenterSkillRequired,
            [
                ("skillName", UserErrorArg::Str("Command Center Upgrades".to_owned())),
                ("requestedLevel", UserErrorArg::Str(target_level.to_string())),
                ("currentLevel", UserErrorArg::Str(cc_skill_lvl.to_string())),
            ],
        )));
    }
    let upgrade_cost_isk = cc_upgrade_cost_isk(col.command_center_level, target_level);
    debit_colony_wallet_fault(
        snap,
        uctx.char_id,
        upgrade_cost_isk,
        "PlanetCommandCenterUpgrade",
        format!(
            "Upgraded Command Center on planet {} to level {target_level}",
            uctx.planet_id
        ),
    )?;
    *total_isk_spent += upgrade_cost_isk;
    let mut net = load_pi_network(snap, uctx.char_id, uctx.planet_id, target_level);
    let (new_cpu_max, new_pg_max) = cc_level_cpu_pg(target_level);
    net.cpu_max = new_cpu_max;
    net.pg_max = new_pg_max;
    if let Some(col_mut) = snap
        .planetary_colonies
        .get_mut(&(uctx.char_id, uctx.planet_id))
    {
        col_mut.command_center_level = target_level;
        col_mut.pins_count = net.pins.len().max((target_level as usize) + 1) as u32;
    }
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn require_ecu_pin_for_mutation(
    uctx: &PiUpdateContext<'_>,
    snap: &eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
) -> Result<(eve_db::PlanetaryColonyRecord, PiColonyNetworkState, usize), RpcFault> {
    let pin_id = resolve_mapped_pin_id(pin_map, pin_id_raw);
    let (col_mut, net) = require_colony_and_network(snap, uctx.char_id, uctx.planet_id)?;
    let Some(pin_idx) = net.pins.iter().position(|p| p.pin_id == pin_id) else {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::PinDoesNotExist,
        )));
    };
    if !crate::services::industry_pi::pi_helpers::is_extractor_pin_sde(&uctx.ctx.sde, &net.pins[pin_idx]) {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::InvalidPinType,
        )));
    }
    Ok((col_mut, net, pin_idx))
}

/// Settles elapsed colony extraction/processing and depletion up to `uctx.now_unix`
/// before mutating extractor heads or programs so mid-program head changes cannot
/// retroactively multiply or erase already-elapsed extraction.
fn settle_colony_before_ecu_mutation(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    col_mut: &mut eve_db::PlanetaryColonyRecord,
    net: &mut PiColonyNetworkState,
) {
    let baseline = crate::services::industry_pi::pi_helpers::colony_sim_baseline(col_mut, net);
    let sim_elapsed = if baseline > 0 && uctx.now_unix > baseline {
        uctx.now_unix.saturating_sub(baseline)
    } else {
        0
    };
    let (settled_ext, settled_proc) =
        crate::services::industry_pi::pi_helpers::advance_colony_and_update_depletion(
            uctx.ctx,
            snap,
            uctx.planet_id,
            col_mut,
            net,
            baseline,
            sim_elapsed,
            uctx.now_unix,
            false,
        );
    net.pending_login_extracted = net.pending_login_extracted.saturating_add(settled_ext);
    net.pending_login_processed = net.pending_login_processed.saturating_add(settled_proc);
}

#[allow(clippy::too_many_arguments)]
fn apply_install_program(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
    resource_type_raw: i64,
    head_radius: f64,
    cyc_secs: u64,
    duration: ProgramDurationSpec,
    parsed_heads: Option<Vec<(i64, f64, f64)>>,
) -> Result<(), RpcFault> {
    let (mut col_mut, mut net, pin_idx) =
        require_ecu_pin_for_mutation(uctx, snap, pin_map, pin_id_raw)?;
    let Some(res_tid) = TypeId::try_from(resource_type_raw).ok().filter(|&id| id > 0) else {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("InstallProgram requires a positive resourceTypeID, got {resource_type_raw}"),
        ));
    };
    let _ = resolve_sde_planet_p0_extraction_fault(
        uctx.ctx,
        uctx.sys_id,
        uctx.planet_id,
        Some(res_tid),
    )?;
    if let Some(ref heads) = parsed_heads {
        for &(_, hlat, hlon) in heads {
            validate_extractor_head_coords(&net.pins[pin_idx], hlat, hlon)?;
        }
    }
    let requested_dur = match duration {
        ProgramDurationSpec::Default => DEFAULT_EXTRACTOR_PROGRAM_SECS,
        ProgramDurationSpec::RelativeSeconds(secs) => secs,
        ProgramDurationSpec::AbsoluteExpiryUnix(exp) => {
            if exp <= uctx.now_unix {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "InstallProgram expiryTime must be in the future",
                ));
            }
            exp.saturating_sub(uctx.now_unix)
        }
    };
    let prog_dur = requested_dur.clamp(cyc_secs, MAX_EXTRACTOR_PROGRAM_SECS);
    let (
        prev_res_tid,
        prev_elapsed,
        prev_expiry_unix,
        prev_lat,
        prev_lon,
        prev_heads,
        prev_rad,
    ) = {
        let prev_pin = &net.pins[pin_idx];
        (
            prev_pin.extractor_resource_type_id.unwrap_or(res_tid),
            extractor_elapsed_canonical_cycles(prev_pin, uctx.now_unix),
            prev_pin.expiry_time_unix,
            prev_pin.latitude,
            prev_pin.longitude,
            prev_pin.extractor_heads.clone(),
            prev_pin.extractor_head_radius.max(DEFAULT_EXTRACTOR_HEAD_RADIUS),
        )
    };

    settle_colony_before_ecu_mutation(uctx, snap, &mut col_mut, &mut net);

    let remaining_prev_elapsed =
        extractor_elapsed_canonical_cycles(&net.pins[pin_idx], uctx.now_unix);
    if remaining_prev_elapsed > 0.0 {
        net.pins[pin_idx].extractor_depletion_cycles += remaining_prev_elapsed;
        let entry = net
            .resource_depletion_cycles
            .entry(prev_res_tid)
            .or_insert(0.0);
        *entry = (*entry).max(net.pins[pin_idx].extractor_depletion_cycles);
    }
    let prior_res_cycles = net
        .resource_depletion_cycles
        .get(&res_tid)
        .copied()
        .unwrap_or(0.0);
    {
        let pin = &mut net.pins[pin_idx];
        if let Some(heads) = parsed_heads {
            pin.extractor_heads = heads;
        }
        // Keep `extractor_head_count` strictly equal to `extractor_heads.len()` whenever heads are
        // present (or sync from heads list so count and stored head coordinates never diverge).
        pin.extractor_head_count = pin.extractor_heads.len() as u8;
        pin.extractor_depletion_cycles = if res_tid == prev_res_tid {
            pin.extractor_depletion_cycles.max(prior_res_cycles)
        } else {
            prior_res_cycles
        };
        pin.extractor_head_radius = head_radius;
        pin.extractor_resource_type_id = Some(res_tid);
        pin.extractor_cycle_seconds = cyc_secs;
        pin.program_install_unix = uctx.now_unix;
        pin.expiry_time_unix = Some(uctx.now_unix.saturating_add(prog_dur));
    }

    if prev_elapsed > 0.0 {
        let mut depl_state = load_planet_depletion(snap, uctx.planet_id);
        depl_state.planet_id = uctx.planet_id;
        if uctx.now_unix > 0 {
            depl_state.last_updated_unix = depl_state.last_updated_unix.max(uctx.now_unix);
        }
        let raw_spot_amt = (PI_SPOT_DEPLETION_PER_CYCLE * prev_elapsed).min(PI_SPOT_DEPLETION_CAP);
        let spot_amt = if let Some(idle_start) =
            prev_expiry_unix.filter(|&exp| exp > 0 && uctx.now_unix > exp)
        {
            raw_spot_amt
                * crate::services::industry_pi::pi_resource_helpers::depletion_recovery_factor(
                    idle_start,
                    uctx.now_unix,
                )
        } else {
            raw_spot_amt
        };
        if spot_amt >= 1e-4 {
            if !prev_heads.is_empty() {
                for &(_, hlat, hlon) in &prev_heads {
                    depl_state.local_depletion.push(PiDepletionSpot {
                        latitude: hlat,
                        longitude: hlon,
                        radius: prev_rad,
                        resource_type_id: prev_res_tid,
                        amount_depleted: spot_amt,
                    });
                }
            } else {
                depl_state.local_depletion.push(PiDepletionSpot {
                    latitude: prev_lat,
                    longitude: prev_lon,
                    radius: prev_rad,
                    resource_type_id: prev_res_tid,
                    amount_depleted: spot_amt,
                });
            }
            if depl_state.local_depletion.len() > 64 {
                let excess = depl_state.local_depletion.len() - 64;
                depl_state.local_depletion.drain(0..excess);
            }
        }
        save_planet_depletion(snap, &depl_state);
    }

    if col_mut.last_extracted_unix == 0 {
        col_mut.last_extracted_unix = uctx.now_unix;
    }
    if net.last_simulated_unix == 0 {
        net.last_simulated_unix = uctx.now_unix;
    }
    snap.planetary_colonies
        .insert((uctx.char_id, uctx.planet_id), col_mut);
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_kill_extractor_head(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
    head_id: i64,
) -> Result<(), RpcFault> {
    let (mut col_mut, mut net, pin_idx) =
        require_ecu_pin_for_mutation(uctx, snap, pin_map, pin_id_raw)?;
    let pin_id = net.pins[pin_idx].pin_id;
    let Some(idx) = net.pins[pin_idx].extractor_heads.iter().position(|h| h.0 == head_id) else {
        return Err(RpcFault::internal(
            InternalFaultKind::NotFound,
            format!("Extractor head {head_id} not found on pin {pin_id}"),
        ));
    };
    settle_colony_before_ecu_mutation(uctx, snap, &mut col_mut, &mut net);
    let pin = &mut net.pins[pin_idx];
    pin.extractor_heads.remove(idx);
    pin.extractor_head_count = pin.extractor_heads.len() as u8;
    snap.planetary_colonies
        .insert((uctx.char_id, uctx.planet_id), col_mut);
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_add_extractor_head(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
    head_id: i64,
    hlat: f64,
    hlon: f64,
) -> Result<(), RpcFault> {
    let (mut col_mut, mut net, pin_idx) =
        require_ecu_pin_for_mutation(uctx, snap, pin_map, pin_id_raw)?;
    validate_extractor_head_coords(&net.pins[pin_idx], hlat, hlon)?;
    if net.pins[pin_idx].extractor_heads.iter().any(|h| h.0 == head_id) {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Duplicate extractor head ID {head_id}"),
        ));
    }
    if net.pins[pin_idx].extractor_heads.len() >= 10 {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::CannotPlaceHeadLimitReached,
        )));
    }
    settle_colony_before_ecu_mutation(uctx, snap, &mut col_mut, &mut net);
    let pin = &mut net.pins[pin_idx];
    pin.extractor_heads.push((head_id, hlat, hlon));
    pin.extractor_head_count = pin.extractor_heads.len() as u8;
    snap.planetary_colonies
        .insert((uctx.char_id, uctx.planet_id), col_mut);
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

fn apply_move_extractor_head(
    uctx: &PiUpdateContext<'_>,
    snap: &mut eve_db::WorldStateSnapshot,
    pin_map: &HashMap<i64, i64>,
    pin_id_raw: i64,
    head_id: i64,
    hlat: f64,
    hlon: f64,
) -> Result<(), RpcFault> {
    let (mut col_mut, mut net, pin_idx) =
        require_ecu_pin_for_mutation(uctx, snap, pin_map, pin_id_raw)?;
    let pin_id = net.pins[pin_idx].pin_id;
    validate_extractor_head_coords(&net.pins[pin_idx], hlat, hlon)?;
    let Some(head_pos) = net.pins[pin_idx].extractor_heads.iter().position(|h| h.0 == head_id) else {
        return Err(RpcFault::internal(
            InternalFaultKind::NotFound,
            format!("Extractor head {head_id} not found on pin {pin_id}"),
        ));
    };
    settle_colony_before_ecu_mutation(uctx, snap, &mut col_mut, &mut net);
    let pin = &mut net.pins[pin_idx];
    pin.extractor_heads[head_pos].1 = hlat;
    pin.extractor_heads[head_pos].2 = hlon;
    pin.extractor_head_count = pin.extractor_heads.len() as u8;
    snap.planetary_colonies
        .insert((uctx.char_id, uctx.planet_id), col_mut);
    save_pi_network(snap, uctx.char_id, uctx.planet_id, &net);
    Ok(())
}

#[cfg(test)]
#[path = "pi_colonies_tests.rs"]
mod pi_colonies_tests;

#[cfg(test)]
#[path = "pi_colonies_edges_tests.rs"]
mod pi_colonies_edges_tests;

