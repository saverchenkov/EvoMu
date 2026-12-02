//! `industry_pi` — Domain 8: Planetary Industry & Industry Subdomain Re-exports (`§3.7`).

// parity: plan:E-4, plan:E-6
// parity: feat:industry.blueprint-data, feat:industry.facilities, feat:industry.facility-tax
// parity: feat:industry.install-job, feat:industry.job-cost
// parity: feat:pi.planet-info, feat:pi.command-center, feat:pi.colony-limit, feat:pi.place-pins, feat:pi.links

#![forbid(unsafe_code)]

#[path = "industry_facilities_bps.rs"]
pub mod industry_facilities_bps;
pub use industry_facilities_bps::*;

#[path = "industry_rigs.rs"]
pub mod industry_rigs;
#[allow(unused_imports)]
pub use industry_rigs::*;

#[path = "industry_jobs.rs"]
pub mod industry_jobs;
pub use industry_jobs::*;

#[path = "industry_job_queries.rs"]
pub mod industry_job_queries;
pub use industry_job_queries::*;

#[path = "pi_resource_helpers.rs"]
pub mod pi_resource_helpers;
pub use pi_resource_helpers::*;

#[path = "pi_helpers.rs"]
pub mod pi_helpers;
pub use pi_helpers::*;

#[path = "pi_colonies.rs"]
pub mod pi_colonies;
pub use pi_colonies::*;

#[path = "pi_orbitals.rs"]
pub mod pi_orbitals;
pub use pi_orbitals::*;

#[path = "pi_orbitals_gm.rs"]
pub mod pi_orbitals_gm;
pub use pi_orbitals_gm::*;

#[path = "pi_orbital_registry.rs"]
pub mod pi_orbital_registry;
pub use pi_orbital_registry::*;

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};
use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, InternalFaultKind, PyRep, RpcFault, UserErrorArg, UserErrorKey,
};
use eve_sde::TypeId;
use std::collections::HashMap;

/// SDE dogma attribute IDs for Planetary Industry pins & harvesters.
pub const ATTR_HARVESTER_TYPE: u16 = 709;
pub const ATTR_PLANET_RESTRICTION: u16 = 1632;
pub const ATTR_EXPORT_TAX_MULTIPLIER: u16 = 1641;
pub const ATTR_PIN_EXTRACTION_QUANTITY: u16 = 1642;
pub const ATTR_PIN_CYCLE_TIME: u16 = 1643;

/// Resolves the raw P0 planetary resource (`harvesterType` attribute `709`), base pin extraction
/// cycle duration (`pinCycleTime` attribute `1643` = `300`s), base pin extraction quantity
/// (`pinExtractionQuantity` attribute `1642` = `1000` units), and R0 export tax base
/// (`exportTaxMultiplier` attribute `1641` = `5.0` ISK) for an SDE planet celestial (`group_id == 7`)
/// via SDE extractor pins (`group_id == 1026`, linked by `planetRestriction` attribute `1632`).
pub(crate) fn resolve_sde_planet_p0_extraction_fault(
    ctx: &ServerContext,
    solar_system_id: u32,
    planet_id: i64,
    requested_resource_or_pin: Option<TypeId>,
) -> Result<(TypeId, u64, u64, f64), RpcFault> {
    let planet_celestial = resolve_planet_celestial(&ctx.sde, planet_id)
        .filter(|c| c.solar_system_id == solar_system_id)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                format!(
                    "Planet {planet_id} is not a planet celestial in solar system {solar_system_id}"
                ),
            )
        })?;
    let planet_type = ctx
        .sde
        .types
        .get(&planet_celestial.type_id)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvalidState,
                format!(
                    "Planet type {} not found in SDE types",
                    planet_celestial.type_id
                ),
            )
        })?;
    let restriction_type_id = planet_type
        .variation_parent_type_id
        .unwrap_or(planet_type.type_id);
    let mut matching_extractors: Vec<&eve_sde::InvType> = ctx
        .sde
        .types
        .values()
        .filter(|t| {
            t.group_id == 1026
                && t.default_attributes
                    .get(&ATTR_PLANET_RESTRICTION)
                    .map(|v| *v as u32)
                    == Some(restriction_type_id)
        })
        .collect();
    if matching_extractors.is_empty() {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!(
                "Planet {planet_id} ({}) has no SDE extractor pins with planetRestriction {}",
                planet_type.name, restriction_type_id
            ),
        ));
    }
    matching_extractors.sort_by_key(|t| t.type_id);
    let extractor_type = match requested_resource_or_pin {
        None => matching_extractors[0],
        Some(req_id) => matching_extractors
            .into_iter()
            .find(|t| {
                t.type_id == req_id
                    || t.default_attributes
                        .get(&ATTR_HARVESTER_TYPE)
                        .map(|v| *v as u32)
                        == Some(req_id)
            })
            .ok_or_else(|| {
                RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!(
                        "Requested type {req_id} is not a valid SDE extractor pin or harvesterType (709) raw P0 resource on planet {planet_id} ({})",
                        planet_type.name
                    ),
                )
            })?,
    };
    let p0_type_id = extractor_type
        .default_attributes
        .get(&ATTR_HARVESTER_TYPE)
        .map(|v| *v as u32)
        .filter(|&id| id > 0)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvariantViolation,
                format!(
                    "Extractor pin {} is missing SDE harvesterType (709) attribute",
                    extractor_type.type_id
                ),
            )
        })?;
    let p0_qty_per_pin = extractor_type
        .default_attributes
        .get(&ATTR_PIN_EXTRACTION_QUANTITY)
        .map(|v| *v as u64)
        .filter(|&q| q > 0)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvariantViolation,
                format!(
                    "Extractor pin {} is missing SDE pinExtractionQuantity (1642) attribute",
                    extractor_type.type_id
                ),
            )
        })?;
    let cycle_secs = extractor_type
        .default_attributes
        .get(&ATTR_PIN_CYCLE_TIME)
        .map(|v| *v as u64)
        .filter(|&c| c > 0)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvariantViolation,
                format!(
                    "Extractor pin {} is missing SDE pinCycleTime (1643) attribute",
                    extractor_type.type_id
                ),
            )
        })?;
    let p0_type = ctx.sde.types.get(&p0_type_id).ok_or_else(|| {
        RpcFault::internal(
            InternalFaultKind::InvariantViolation,
            format!("Raw P0 resource {p0_type_id} not found in SDE types"),
        )
    })?;
    let p0_unit_tax_value = p0_type
        .default_attributes
        .get(&ATTR_EXPORT_TAX_MULTIPLIER)
        .copied()
        .filter(|&v| v > 0.0)
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::InvariantViolation,
                format!(
                    "Raw P0 resource {p0_type_id} is missing SDE exportTaxMultiplier (1641) attribute"
                ),
            )
        })?;
    Ok((p0_type_id, cycle_secs, p0_qty_per_pin, p0_unit_tax_value))
}

pub fn resolve_sde_planet_p0_extraction(
    ctx: &ServerContext,
    solar_system_id: u32,
    planet_id: i64,
    requested_resource_or_pin: Option<TypeId>,
) -> Result<(TypeId, u64, u64, f64), BridgeRpcError> {
    resolve_sde_planet_p0_extraction_fault(
        ctx,
        solar_system_id,
        planet_id,
        requested_resource_or_pin,
    )
    .map_err(RpcFault::into_bridge_rpc_error)
}

pub(crate) fn list_sde_planet_p0_resources_sde(
    sde: &eve_sde::SdeRegistry,
    solar_system_id: Option<u32>,
    planet_id: i64,
) -> Vec<TypeId> {
    let planet_cel = resolve_planet_celestial(sde, planet_id)
        .filter(|c| solar_system_id.is_none_or(|sys_id| c.solar_system_id == sys_id));
    let Some(planet_cel) = planet_cel else {
        return Vec::new();
    };
    let Some(planet_type) = sde.types.get(&planet_cel.type_id) else {
        return Vec::new();
    };
    let restriction_type_id = planet_type
        .variation_parent_type_id
        .unwrap_or(planet_type.type_id);
    let mut resources: Vec<TypeId> = sde
        .types
        .values()
        .filter(|t| {
            t.group_id == 1026
                && t.default_attributes
                    .get(&ATTR_PLANET_RESTRICTION)
                    .map(|v| *v as u32)
                    == Some(restriction_type_id)
        })
        .filter_map(|t| {
            t.default_attributes
                .get(&ATTR_HARVESTER_TYPE)
                .map(|v| *v as u32)
                .filter(|&id| id > 0)
        })
        .collect();
    resources.sort_unstable();
    resources.dedup();
    resources
}

pub fn list_sde_planet_p0_resources(
    ctx: &ServerContext,
    solar_system_id: u32,
    planet_id: i64,
) -> Vec<TypeId> {
    list_sde_planet_p0_resources_sde(&ctx.sde, Some(solar_system_id), planet_id)
}

const GROUP_PLANET: u32 = 7;

pub(crate) fn resolve_planet_celestial(
    sde: &eve_sde::SdeRegistry,
    planet_id: i64,
) -> Option<&eve_sde::CelestialInfo> {
    sde.celestial(planet_id)
        .filter(|cel| cel.group_id == GROUP_PLANET)
}

fn require_planet_celestial_metadata(
    sde: &eve_sde::SdeRegistry,
    planet_id: i64,
    require_radius: bool,
) -> Result<&eve_sde::CelestialInfo, RpcFault> {
    let planet_cel = resolve_planet_celestial(sde, planet_id).ok_or_else(|| {
        RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Planet {planet_id} not found in SDE"),
        )
    })?;
    if std::num::NonZeroU32::new(planet_cel.type_id).is_none()
        || planet_cel.celestial_index.is_none()
        || (require_radius && (!planet_cel.radius.is_finite() || planet_cel.radius <= 0.0))
    {
        return Err(RpcFault::internal(
            InternalFaultKind::NotFound,
            format!("Planet {planet_id} celestial metadata missing in SDE"),
        ));
    }
    Ok(planet_cel)
}

/// Shared Remote Sensing skill & light-year scan distance gate for both
/// `planetMgr.GetPlanetResourceInfo` and `planetMgr.GetResourceData`.
fn verify_planet_remote_sensing_access_fault(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    planet_id: i64,
    sys_id: u32,
) -> Result<(u8, u8, usize), RpcFault> {
    let (remote_sensing_lvl, planetology_lvl, adv_planetology_lvl, has_colony, char_sys_id) =
        ctx.db.with_snapshot(|snap| {
            let sk = snap.skills.get(&char_id);
            let rs = sk.and_then(|m| m.get(&13279)).map(|s| s.level).unwrap_or(0);
            let pl = sk.and_then(|m| m.get(&2406)).map(|s| s.level).unwrap_or(0);
            let apl = sk.and_then(|m| m.get(&2403)).map(|s| s.level).unwrap_or(0);
            let has_col = snap.planetary_colonies.contains_key(&(char_id, planet_id));
            let csys = session
                .solar_system_id
                .or_else(|| snap.characters.get(&char_id).map(|c| c.solar_system_id))
                .unwrap_or(0);
            (rs, pl, apl, has_col, csys)
        });
    if remote_sensing_lvl < 1 {
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::PISkillRequiredToSurveyPlanetResources,
            [("skill", UserErrorArg::Str("Remote Sensing".to_owned()))],
        )));
    }
    let planet_sys = ctx.sde.solar_systems.get(&sys_id);
    let char_sys = ctx.sde.solar_systems.get(&char_sys_id);
    if !has_colony && char_sys_id != sys_id {
        let (Some(cs), Some(ps)) = (char_sys, planet_sys) else {
            return Err(RpcFault::internal(
                InternalFaultKind::NotFound,
                format!("Cannot resolve solar system distance between {char_sys_id} and {sys_id}"),
            ));
        };
        let dx = cs.galactic_pos_ly[0] - ps.galactic_pos_ly[0];
        let dy = cs.galactic_pos_ly[1] - ps.galactic_pos_ly[1];
        let dz = cs.galactic_pos_ly[2] - ps.galactic_pos_ly[2];
        let dist_ly = (dx * dx + dy * dy + dz * dz).sqrt();
        let max_ly = f64::from(2 * u32::from(remote_sensing_lvl.min(5)) - 1);
        if dist_ly > max_ly + 1e-6 {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::PISkillLevelToLowForRemoteSensingDistance,
                [
                    ("maxScanDistance", UserErrorArg::Real(max_ly)),
                    ("systemDistance", UserErrorArg::Real(dist_ly)),
                ],
            )));
        }
    }
    let server_proximity: usize = if has_colony {
        4
    } else {
        match (char_sys, planet_sys) {
            _ if char_sys_id == sys_id => 3,
            (Some(cs), Some(ps)) if cs.constellation_id == ps.constellation_id => 2,
            (Some(cs), Some(ps)) if cs.region_id == ps.region_id => 1,
            _ => 0,
        }
    };
    Ok((planetology_lvl, adv_planetology_lvl, server_proximity))
}

fn prepare_planet_p0_base_bands(
    ctx: &ServerContext,
    planet_id: i64,
    p0_resources: &[TypeId],
) -> Result<Vec<(TypeId, Vec<f64>)>, RpcFault> {
    let mut base_bands = Vec::with_capacity(p0_resources.len());
    for &tid in p0_resources {
        let base = prepare_planet_sh_bands_base(&ctx.sde, planet_id, tid, 3).map_err(RpcFault::from)?;
        base_bands.push((tid, base));
    }
    Ok(base_bands)
}

pub fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(res) =
        industry_facilities_bps::handle_industry_facilities_bps(ctx, session, service, method, args, kwargs)
    {
        return Some(res);
    }
    if let Some(res) =
        industry_jobs::handle_industry_jobs(ctx, session, service, method, args, kwargs)
    {
        return Some(res);
    }
    if let Some(res) =
        industry_job_queries::handle_industry_job_queries(ctx, session, service, method, args, kwargs)
    {
        return Some(res);
    }
    if let Some(res) =
        pi_colonies::handle_pi_colonies(ctx, session, service, method, args, kwargs, bound_entry)
    {
        return Some(res);
    }
    if let Some(res) =
        pi_orbital_registry::handle_pi_orbital_registry(ctx, session, service, method, args, kwargs, bound_entry)
    {
        return Some(res);
    }
    if let Some(res) =
        pi_orbitals::handle_pi_orbitals(ctx, session, service, method, args, kwargs, bound_entry)
    {
        return Some(res);
    }

    handle_planet_mgr_fault(ctx, session, service, method, args, bound_entry)
        .map(|res| res.map_err(RpcFault::into_bridge_rpc_error))
}

fn handle_planet_mgr_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    bound_entry: Option<&crate::router::BoundObjectEntry>,
) -> Option<Result<PyRep, RpcFault>> {
    let bound_planet = bound_entry.and_then(|b| (b.service == "planetMgr").then_some(b.object_id));

    match (service, method) {
        // parity: feat:pi.planet-info
        ("planetMgr", "GetPlanetInfo") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetPlanetInfo requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let planet_celestial = match require_planet_celestial_metadata(&ctx.sde, planet_id, true)
            {
                Ok(c) => c,
                Err(e) => return Some(Err(e)),
            };
            let sys_id = planet_celestial.solar_system_id;
            let planet_type_id = planet_celestial.type_id;
            let celestial_index = planet_celestial.celestial_index.unwrap_or(0);
            let planet_radius = planet_celestial.radius;
            let p0_resources = list_sde_planet_p0_resources(ctx, sys_id, planet_id);
            let res_types_rep: Vec<PyRep> = p0_resources
                .iter()
                .map(|&tid| PyRep::Integer(tid as i64))
                .collect();
            let base_bands = match prepare_planet_p0_base_bands(ctx, planet_id, &p0_resources) {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            };

            let now_unix = ctx.now_unix();
            let (colony_opt, net, res_entries) = ctx.db.with_snapshot(|snap| {
                let col = snap.planetary_colonies.get(&(char_id, planet_id)).cloned();
                let cc_lvl = col.as_ref().map(|c| c.command_center_level).unwrap_or(0);
                let net_state = pi_colonies::load_pi_network(snap, char_id, planet_id, cc_lvl);
                let entries: Vec<PyRep> = base_bands
                    .into_iter()
                    .map(|(tid, base)| {
                        let quality = compute_planet_resource_quality_with_base(
                            &ctx.sde, snap, planet_id, tid, base, now_unix,
                        );
                        PyRep::keyval([
                            ("resourceTypeID", PyRep::Integer(tid as i64)),
                            ("quality", PyRep::Real(quality)),
                        ])
                    })
                    .collect();
                (col, net_state, entries)
            });
            let (pins_rep, links_rep, routes_rep) = pi_colonies::format_pi_pins_links(&net);

            Some(Ok(PyRep::keyval([
                ("planetID", PyRep::Integer(planet_id)),
                ("solarSystemID", PyRep::Integer(sys_id as i64)),
                ("planetTypeID", PyRep::Integer(planet_type_id as i64)),
                ("celestialIndex", PyRep::Integer(celestial_index as i64)),
                ("currentSimTime", PyRep::Integer(ctx.now_blueos_filetime_ticks())),
                ("radius", PyRep::Real(planet_radius)),
                ("hasColony", PyRep::Bool(colony_opt.is_some())),
                (
                    "commandCenterLevel",
                    PyRep::Integer(
                        colony_opt
                            .as_ref()
                            .map(|c| c.command_center_level as i64)
                            .unwrap_or(0),
                    ),
                ),
                (
                    "pinsCount",
                    PyRep::Integer(colony_opt.as_ref().map(|c| c.pins_count as i64).unwrap_or(0)),
                ),
                ("cpuUsed", PyRep::Real(net.cpu_used)),
                ("cpuMax", PyRep::Real(net.cpu_max)),
                ("powergridUsed", PyRep::Real(net.pg_used)),
                ("powergridMax", PyRep::Real(net.pg_max)),
                ("pins", PyRep::List(pins_rep)),
                ("links", PyRep::List(links_rep)),
                ("routes", PyRep::List(routes_rep)),
                ("resourceTypes", PyRep::List(res_types_rep)),
                ("resources", PyRep::List(res_entries)),
            ])))
        }

        ("planetMgr", "GetPlanetResourceInfo") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let planet_id_opt = bound_planet.or_else(|| args.first().and_then(|a| a.as_i64()));
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetPlanetResourceInfo requires an explicit integer planetID or bound planetMgr moniker",
                )));
            };
            let Some(planet_cel) = resolve_planet_celestial(&ctx.sde, planet_id) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Planet {planet_id} not found in SDE"),
                )));
            };
            let sys_id = planet_cel.solar_system_id;
            let p0_resources = list_sde_planet_p0_resources(ctx, sys_id, planet_id);
            if p0_resources.is_empty() {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Planet {planet_id} has no harvestable P0 resources in SDE"),
                )));
            }
            if let Err(e) = verify_planet_remote_sensing_access_fault(
                ctx, session, char_id, planet_id, sys_id,
            ) {
                return Some(Err(e));
            }
            let base_bands = match prepare_planet_p0_base_bands(ctx, planet_id, &p0_resources) {
                Ok(b) => b,
                Err(e) => return Some(Err(e)),
            };
            let now_unix = ctx.now_unix();
            let entries: Vec<(PyRep, PyRep)> = ctx.db.with_snapshot(|snap| {
                base_bands
                    .into_iter()
                    .map(|(tid, base)| {
                        let norm_qual = compute_planet_resource_quality_with_base(
                            &ctx.sde, snap, planet_id, tid, base, now_unix,
                        );
                        let wire_qual = norm_qual * MAX_DISPLAY_QUALITY;
                        (PyRep::Integer(tid as i64), PyRep::Real(wire_qual))
                    })
                    .collect()
            });
            Some(Ok(PyRep::Dict(entries)))
        }

        ("planetMgr", "GetResourceData") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            // V24 `ClientPlanet.GetResourceData` (clientPlanet.pyj) sends ONE `utillib.KeyVal` built by
            // `CreateResourceInfo` (resourceTypeID, updateTime, oldBand, planetology, advancedPlanetology,
            // remoteSensing, proximity, newBand) and reads `shData.data` / `.numBands` / `.proximity` back.
            let info_field = |k: &str| -> Option<i64> {
                match args.first() {
                    Some(PyRep::KeyVal(kv)) => kv.get(k).and_then(|v| v.as_i64()),
                    Some(PyRep::Dict(entries)) => entries
                        .iter()
                        .find(|(ek, _)| ek.as_str() == Some(k))
                        .and_then(|(_, ev)| ev.as_i64()),
                    _ => None,
                }
            };
            let is_info = matches!(args.first(), Some(PyRep::KeyVal(_)) | Some(PyRep::Dict(_)));
            let (planet_id_opt, res_type_opt) = if is_info {
                (info_field("planetID").or(bound_planet), info_field("resourceTypeID"))
            } else if let Some(bp) = bound_planet {
                (Some(bp), args.first().and_then(|a| a.as_i64()))
            } else {
                (args.first().and_then(|a| a.as_i64()), args.get(1).and_then(|a| a.as_i64()))
            };
            let requested_band = info_field("newBand");
            let Some(planet_id) = planet_id_opt else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    "GetResourceData requires planetID or bound planetMgr moniker",
                )));
            };
            let Some(planet_cel) = resolve_planet_celestial(&ctx.sde, planet_id) else {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Planet {planet_id} not found in SDE"),
                )));
            };
            let sys_id = planet_cel.solar_system_id;
            let p0_resources = list_sde_planet_p0_resources(ctx, sys_id, planet_id);
            let req_res_tid = res_type_opt
                .map(|r| r as TypeId)
                .or_else(|| p0_resources.first().copied())
                .unwrap_or(0);
            if !p0_resources.contains(&req_res_tid) {
                return Some(Err(RpcFault::internal(
                    InternalFaultKind::InvalidArgument,
                    format!("Resource type {req_res_tid} is not present on planet {planet_id}"),
                )));
            }
            let (planetology_lvl, adv_planetology_lvl, server_proximity) =
                match verify_planet_remote_sensing_access_fault(
                    ctx, session, char_id, planet_id, sys_id,
                ) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
            let (min_b, prox_max_b) = PLANET_RESOURCE_PROXIMITY_LIMITS[server_proximity];
            let max_allowed = (min_b
                + (planetology_lvl as usize)
                + 2 * (adv_planetology_lvl as usize))
                .min(prox_max_b);
            let num_bands = requested_band
                .map(|b| (b.max(1) as usize).min(max_allowed))
                .unwrap_or(max_allowed);
            let base_coeffs =
                match prepare_planet_sh_bands_base(&ctx.sde, planet_id, req_res_tid, num_bands) {
                    Ok(b) => b,
                    Err(e) => return Some(Err(e.into())),
                };
            let now_unix = ctx.now_unix();
            let sh_coeffs = ctx.db.with_snapshot(|snap| {
                compute_planet_resource_sh_coefficients_with_base(
                    &ctx.sde,
                    snap,
                    planet_id,
                    req_res_tid,
                    base_coeffs,
                    now_unix,
                )
            });
            let mut sh_bytes = Vec::with_capacity(sh_coeffs.len() * 4);
            for c in sh_coeffs {
                sh_bytes.extend_from_slice(&c.to_le_bytes());
            }
            // Client reads exactly `data`, `numBands`, `proximity` (clientPlanet.pyj GetResourceData).
            Some(Ok(PyRep::keyval([
                ("data", PyRep::Bytes(sh_bytes)),
                ("numBands", PyRep::Integer(num_bands as i64)),
                ("proximity", PyRep::Integer(server_proximity as i64)),
            ])))
        }

        ("planetMgr", "GetPlanetsForChar") => {
            let (_, char_id) = match pi_helpers::require_pi_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let colonies: Vec<(eve_db::PlanetaryColonyRecord, pi_helpers::PiColonyNetworkState)> =
                ctx.db.with_snapshot(|snap| {
                    let mut list: Vec<_> = snap
                        .planetary_colonies
                        .values()
                        .filter(|c| c.owner_id == char_id)
                        .map(|c| {
                            let net = pi_colonies::load_pi_network(
                                snap,
                                char_id,
                                c.planet_id,
                                c.command_center_level,
                            );
                            (c.clone(), net)
                        })
                        .collect();
                    list.sort_by_key(|(c, _)| c.planet_id);
                    list
                });
            let now_ft = ctx.now_blueos_filetime_ticks();
            let mut rows = Vec::with_capacity(colonies.len());
            for (c, net) in colonies {
                let planet_celestial =
                    match require_planet_celestial_metadata(&ctx.sde, c.planet_id, false) {
                        Ok(cel) => cel,
                        Err(e) => return Some(Err(e)),
                    };
                let planet_type_id = planet_celestial.type_id;
                let celestial_index = planet_celestial.celestial_index.unwrap_or(0);
                let number_of_pins = if net.pins.is_empty() {
                    i64::from(c.pins_count)
                } else {
                    net.pins.len() as i64
                };
                let (pins_rep, links_rep, routes_rep) = pi_colonies::format_pi_pins_links(&net);
                let colony_data = PyRep::keyval([
                    ("currentSimTime", PyRep::Integer(now_ft)),
                    ("pins", PyRep::List(pins_rep)),
                    ("links", PyRep::List(links_rep)),
                    ("routes", PyRep::List(routes_rep)),
                ]);
                rows.push(PyRep::keyval([
                    ("planetID", PyRep::Integer(c.planet_id)),
                    ("solarSystemID", PyRep::Integer(c.solar_system_id as i64)),
                    ("planetTypeID", PyRep::Integer(planet_type_id as i64)),
                    ("celestialIndex", PyRep::Integer(celestial_index as i64)),
                    ("numberOfPins", PyRep::Integer(number_of_pins)),
                    (
                        "commandCenterLevel",
                        PyRep::Integer(c.command_center_level as i64),
                    ),
                    ("colonyData", colony_data),
                ]));
            }
            Some(Ok(PyRep::List(rows)))
        }

        _ => None,
    }
}

pub fn extractor_overlap_factor(heads: &[(i64, f64, f64)], head_radius: f64) -> f64 {
    if heads.len() <= 1 {
        return 1.0;
    }
    let r = head_radius.clamp(0.005, 0.25);
    let mut penalty = 0.0_f64;
    for i in 0..heads.len() {
        for j in (i + 1)..heads.len() {
            let d = spherical_central_angle_rad(heads[i].1, heads[i].2, heads[j].1, heads[j].2)
                .max(0.0);
            if d < 2.0 * r {
                penalty += 0.35 * (1.0 - d / (2.0 * r));
            }
        }
    }
    (1.0 - penalty).clamp(0.25, 1.0)
}

pub fn pi_schematic_recipe(
    sde: &eve_sde::SdeRegistry,
    schem_id: u32,
) -> Option<(u64, Vec<(TypeId, u64)>, TypeId, u64)> {
    let info = sde.planet_schematics.get(&schem_id)?;
    let mut inputs: Vec<(TypeId, u64)> = info
        .types
        .iter()
        .filter(|t| t.is_input)
        .map(|t| (t.type_id, t.quantity))
        .collect();
    inputs.sort_by_key(|&(tid, _)| tid);
    let out = info.types.iter().find(|t| !t.is_input)?;
    if inputs.is_empty() || info.cycle_time == 0 {
        return None;
    }
    Some((info.cycle_time, inputs, out.type_id, out.quantity))
}

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a crate::router::BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(std::future::ready(handle(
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
    rpc_entry("planetMgr", "GetPlanetInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetPlanetResourceInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetResourceData", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("planetMgr", "GetPlanetsForChar", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "industry_pi_tests.rs"]
mod industry_pi_tests;
