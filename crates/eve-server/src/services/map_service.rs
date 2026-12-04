//! `map_service` — Starmap statistics, sov map, incursion reports, and navigation markers (`map`).
//!
//! Provides handlers for live star-mode colorings, faction warfare zone stats,
//! incursion global reports, deadspace maps, and station/beacon density queries.

#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::router::ServerContext;
use eve_db::{
    AbyssalWeatherKind, IncursionLifecycleMeta, IncursionTaleRecord, PveSpecialSitesState,
    RoamingStormRecord,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, DbColumnType, PyRep};
use eve_sde::{SdeRegistry, SolarSystemId};

pub use eve_db::SolarSystemVisitRecord;

/// World-sim runtime hook ports inverted from `pve` (`pve_content_providers`) into
/// `foundation` (`map_service`) via [`register_map_world_sim_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct MapWorldSimHooks {
    pub active_cyno_beacon_counts: fn(&ServerContext) -> HashMap<i64, i64>,
    pub is_cyno_inhibited:
        fn(&ServerContext, &eve_db::WorldStateSnapshot, u32, Option<glam::DVec3>) -> bool,
    pub deadspace_complex_rows: fn(&ServerContext, Option<u32>) -> Vec<Vec<PyRep>>,
    pub deadspace_agent_rows: fn(&ServerContext, i64) -> Vec<Vec<PyRep>>,
    pub collect_all_warzone_systems: fn(&ServerContext) -> Vec<(u32, f64, i64, i64, i64)>,
}

/// Registers world-sim runtime hooks onto `sde` during `ServerContext` initialization.
pub fn register_map_world_sim_hooks(sde: &SdeRegistry, hooks: MapWorldSimHooks) {
    sde.set_runtime_hook(hooks);
}

fn require_map_world_sim_hooks(
    sde: &SdeRegistry,
) -> Result<std::sync::Arc<MapWorldSimHooks>, BridgeRpcError> {
    sde.get_runtime_hook::<MapWorldSimHooks>().ok_or_else(|| {
        eve_proto::RpcFault::internal(
            eve_proto::InternalFaultKind::InvariantViolation,
            "map_service world-sim hooks are not registered",
        )
        .into_bridge_rpc_error()
    })
}

fn err_map_disabled_in_abyssal() -> BridgeRpcError {
    BridgeRpcError::new(
        "MapDisabledInAbyssalSpace",
        "Star map queries are disabled inside Abyssal Deadspace",
    )
}

/// Returns `true` if `sys_id` is an Abyssal or Void deadspace system (`32_000_000..=32_999_999`).
pub fn is_abyssal_system(sys_id: u32) -> bool {
    eve_sde::classification::is_abyssal_system_id_range(sys_id)
}

/// Returns `true` if `chan_id` targets a disabled Abyssal Deadspace local chat channel.
pub fn is_abyssal_local_channel_disabled(chan_id: &str, session_sys: Option<u32>) -> bool {
    let localpart = chan_id.split('@').next().unwrap_or(chan_id);
    let lower = localpart.to_ascii_lowercase();
    let rest_opt = lower
        .strip_prefix("solarsystemid2:")
        .or_else(|| lower.strip_prefix("solarsystemid2_"))
        .or_else(|| lower.strip_prefix("solarsystemid_"))
        .or_else(|| lower.strip_prefix("local_"));
    if let Some(rest) = rest_opt {
        if let Ok(sid) = rest.trim().parse::<u32>() {
            if is_abyssal_system(sid) {
                return true;
            }
        }
    }
    session_sys.is_some_and(is_abyssal_system)
        && (lower == "local"
            || lower.starts_with("solarsystemid2:")
            || lower.starts_with("solarsystemid2_")
            || lower.starts_with("solarsystemid_")
            || lower.starts_with("local_"))
}

/// Returns `Err(LocalChannelDisabledInAbyssalSpace)` when either the raw wire channel ID
/// or its resolved internal key targets a disabled Abyssal Deadspace local chat channel.
pub(crate) fn check_abyssal_local_channel_access(
    chan_id: &str,
    resolved_chan_key: &str,
    session_sys: Option<u32>,
) -> Result<(), BridgeRpcError> {
    if is_abyssal_local_channel_disabled(chan_id, session_sys)
        || is_abyssal_local_channel_disabled(resolved_chan_key, session_sys)
    {
        return Err(BridgeRpcError::new(
            "LocalChannelDisabledInAbyssalSpace",
            "Local chat channel is disabled inside Abyssal Deadspace",
        ));
    }
    Ok(())
}

/// Blocks restricted RPCs (star map, D-scan, Local chat) while a pilot is inside Abyssal Deadspace.
pub fn check_abyssal_in_pocket_rpc_restrictions(
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !session.solar_system_id.is_some_and(is_abyssal_system) {
        return None;
    }
    if service == "map" {
        return Some(Err(err_map_disabled_in_abyssal()));
    }
    if matches!(service, "scanMgr" | "scanSvc") && matches!(method, "DirectionalScan" | "ConeScan")
    {
        return Some(Err(BridgeRpcError::from_user_key(
            eve_proto::UserErrorKey::CannotDscanInThisSystem,
        )));
    }
    let is_lsc_method = (service == "LSC" || service.eq_ignore_ascii_case("lsc"))
        && matches!(method, "JoinChannel" | "SendMessage");
    let is_xmpp_method = service == "XmppChatMgr"
        && matches!(method, "AddCharacterToChannel" | "SendMessage");
    if is_lsc_method || is_xmpp_method {
        let chan_opt = match args {
            [PyRep::String(s), ..] => Some(s.as_str()),
            [PyRep::List(l) | PyRep::Tuple(l), ..] => l.first().and_then(|x| x.as_str()),
            _ => None,
        };
        if let Some(c) = chan_opt {
            if let Err(e) = check_abyssal_local_channel_access(c, c, session.solar_system_id) {
                return Some(Err(e));
            }
        }
    }
    None
}

/// Reads persisted `PveSpecialSitesState` from the world repository snapshot.
pub fn read_pve_special_reg<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&PveSpecialSitesState) -> R,
) -> R {
    ctx.db.with_snapshot(|snap| f(&snap.pve_special_sites))
}

pub(crate) fn next_spec_seq(reg: &mut PveSpecialSitesState) -> i64 {
    reg.next_seq += 1;
    reg.next_seq
}

pub(crate) fn spec_now_sec(reg: &PveSpecialSitesState) -> u64 {
    if reg.sim_clock_sec > 0 { reg.sim_clock_sec } else { 1_775_000_000 }
}

pub fn edencom_fortress_systems() -> Vec<SolarSystemId> {
    vec![
        30000004, 30000005, 30000105, 30000113, 30000118, 30000188, 30002242, 30002243, 30002251, 30002253, 30002266,
        30002385, 30002386, 30002530, 30002651, 30002662, 30002665, 30002700, 30002704, 30002986, 30003050, 30003392,
        30003397, 30003398, 30003490, 30003514, 30003515, 30003539, 30003541, 30003548, 30003553, 30003556, 30003573,
        30003574, 30003883, 30003885, 30004084, 30004090, 30004100, 30004103, 30004141, 30004150, 30004248, 30004250,
        30004305, 30004973, 30004992, 30005052, 30005058, 30005251, 30005252, 30005260, 30045322,
    ]
}

pub fn edencom_minor_victory_systems() -> Vec<SolarSystemId> {
    vec![
        30000012, 30000048, 30000060, 30000062, 30000102, 30000109, 30000160, 30001376, 30001660, 30001696, 30001718,
        30002048, 30002051, 30002239, 30002241, 30002397, 30002506, 30002513, 30002644, 30002724, 30002755, 30002772,
        30002999, 30003058, 30003061, 30003074, 30003078, 30003088, 30003090, 30003460, 30003463, 30003478, 30003480,
        30003481, 30003482, 30003558, 30003570, 30003587, 30003788, 30003794, 30003809, 30003823, 30003824, 30003829,
        30003854, 30003894, 30003900, 30003904, 30003908, 30003918, 30003919, 30003927, 30003931, 30003932, 30004108,
        30004231, 30004254, 30004256, 30004257, 30004263, 30004268, 30004284, 30004287, 30004289, 30004295, 30004301,
        30004302, 30004978, 30004999, 30005034, 30005066, 30005074, 30005086, 30005209, 30005213, 30005219, 30005222,
        30005236, 30005255, 30005263, 30005267, 30005284, 30005308, 30005334,
    ]
}

pub fn triglavian_minor_victory_systems() -> Vec<SolarSystemId> {
    vec![
        30000163, 30000182, 30000205, 30001358, 30001383, 30001390, 30001391, 30001400, 30001401, 30001447, 30001685,
        30002557, 30002575, 30002645, 30002760, 30002771, 30002795, 30003073, 30003076, 30003464, 30003856, 30004244,
        30004981, 30005330, 30045331, 30045338, 30045345, 30045354,
    ]
}

/// Role-assigned solar systems within a Sansha Incursion constellation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstellationSystemRoles {
    pub staging: SolarSystemId,
    pub vanguard: Vec<SolarSystemId>,
    pub assault: Vec<SolarSystemId>,
    pub hq: SolarSystemId,
}

/// Returns SDE constellations eligible for Sansha Incursions:
/// - Known-space constellations (`< 21_000_000`) with no Pochven/Jove/Zarzakh/Wormhole systems (`< 30_100_000`)
/// - Excludes major trade hub constellations (`20_000_020`) and starter/school constellations
/// - Has at least 6 solar systems so Staging (1), Vanguard (2+), Assault (2+), and HQ (1) have distinct systems
pub fn eligible_incursion_constellations(ctx: &ServerContext) -> Vec<(u32, f64)> {
    let trade_hubs: &[u32] = &[20_000_020];
    let starter_corps: HashSet<i64> = ctx
        .sde
        .schools
        .values()
        .map(|s| s.corporation_id as i64)
        .chain(ctx.sde.bloodlines.values().map(|b| b.corporation_id as i64))
        .collect();
    let starter_systems: HashSet<SolarSystemId> = ctx
        .sde
        .schools
        .values()
        .map(|s| s.solar_system_id)
        .chain(
            ctx.sde
                .stations
                .values()
                .filter(|st| starter_corps.contains(&(st.owner_corporation_id as i64)))
                .map(|st| st.solar_system_id),
        )
        .filter(|&id| id > 0)
        .collect();
    let starter_constellations: HashSet<u32> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| starter_systems.contains(&s.solar_system_id))
        .map(|s| s.constellation_id)
        .collect();

    let mut out: Vec<(u32, f64)> = ctx
        .sde
        .constellations
        .keys()
        .copied()
        .filter(|&cid| cid < 21_000_000 && !trade_hubs.contains(&cid) && !starter_constellations.contains(&cid))
        .filter_map(|cid| {
            let sys: Vec<_> = ctx
                .sde
                .solar_systems
                .values()
                .filter(|s| s.constellation_id == cid)
                .collect();
            if sys.len() < 6 || sys.iter().any(|s| s.solar_system_id >= 30_100_000) {
                return None;
            }
            let avg_sec = sys.iter().map(|s| s.security_status).sum::<f64>() / (sys.len() as f64);
            if (-1.0..=0.85).contains(&avg_sec) {
                Some((cid, avg_sec))
            } else {
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        let a_empire = (0.1..=0.8).contains(&a.1);
        let b_empire = (0.1..=0.8).contains(&b.1);
        b_empire
            .cmp(&a_empire)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// Assigns distinct Staging, Vanguard, Assault, and HQ solar system roles within a constellation
/// by traversing the SDE intra-constellation stargate graph (`sde.jumps`), returning `None` when
/// `sys_list` is empty instead of fabricating a sentinel solar system ID (`PVE-068`).
pub fn try_assign_constellation_system_roles(
    sde: &SdeRegistry,
    constellation_id: u32,
    sys_list: &[SolarSystemId],
) -> Option<ConstellationSystemRoles> {
    let first_sys = *sys_list.first()?;
    let sys_set: HashSet<SolarSystemId> = sys_list.iter().copied().collect();
    let mut intra_adj: HashMap<SolarSystemId, std::collections::BTreeSet<SolarSystemId>> = HashMap::new();
    let mut external_gates: HashMap<SolarSystemId, usize> = HashMap::new();

    for jump in sde.jumps.values() {
        if !sys_set.contains(&jump.from_solar_system_id) {
            continue;
        }
        let to_in_const = sys_set.contains(&jump.to_solar_system_id)
            || sde
                .solar_systems
                .get(&jump.to_solar_system_id)
                .is_some_and(|s| s.constellation_id == constellation_id && sys_set.contains(&s.solar_system_id));
        if to_in_const {
            intra_adj
                .entry(jump.from_solar_system_id)
                .or_default()
                .insert(jump.to_solar_system_id);
            intra_adj
                .entry(jump.to_solar_system_id)
                .or_default()
                .insert(jump.from_solar_system_id);
        } else {
            *external_gates.entry(jump.from_solar_system_id).or_insert(0) += 1;
        }
    }

    let stg = sys_list
        .iter()
        .copied()
        .max_by_key(|&sid| {
            let ext = external_gates.get(&sid).copied().unwrap_or(0);
            let deg = intra_adj.get(&sid).map(|n| n.len()).unwrap_or(0);
            (ext > 0, ext, std::cmp::Reverse(deg), std::cmp::Reverse(sid))
        })
        .unwrap_or(first_sys);

    let mut dist: HashMap<SolarSystemId, usize> = HashMap::with_capacity(sys_list.len());
    dist.insert(stg, 0);
    let mut frontier = vec![stg];
    for _ in 0..sys_list.len() {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for u in frontier {
            let du = dist[&u];
            if let Some(nbrs) = intra_adj.get(&u) {
                for &v in nbrs {
                    if let std::collections::hash_map::Entry::Vacant(e) = dist.entry(v) {
                        e.insert(du + 1);
                        next.push(v);
                    }
                }
            }
        }
        frontier = next;
    }

    let hq = sys_list
        .iter()
        .copied()
        .filter(|&sid| sid != stg)
        .max_by_key(|&sid| {
            let d = dist.get(&sid).copied().unwrap_or(sys_list.len());
            let deg = intra_adj.get(&sid).map(|n| n.len()).unwrap_or(0);
            let ext = external_gates.get(&sid).copied().unwrap_or(0);
            (d, deg == 1, std::cmp::Reverse(ext), std::cmp::Reverse(deg), sid)
        })
        .unwrap_or(stg);

    let mut remaining: Vec<SolarSystemId> = sys_list
        .iter()
        .copied()
        .filter(|&sid| sid != stg && sid != hq)
        .collect();
    remaining.sort_by_key(|&sid| {
        let d = dist.get(&sid).copied().unwrap_or(sys_list.len());
        let ext = external_gates.get(&sid).copied().unwrap_or(0);
        (d, std::cmp::Reverse(ext), sid)
    });

    let (vanguard, assault) = match remaining.as_slice() {
        [] => (vec![stg], vec![hq]),
        [only] => (vec![*only], vec![*only]),
        _ => {
            let assault_count = (remaining.len() / 2).clamp(1, 2);
            let split_at = remaining.len() - assault_count;
            (remaining[..split_at].to_vec(), remaining[split_at..].to_vec())
        }
    };
    Some(ConstellationSystemRoles {
        staging: stg,
        vanguard,
        assault,
        hq,
    })
}

pub fn allocate_persistent_incursion_tale_id(
    reg: &mut PveSpecialSitesState,
    constellation_id: u32,
) -> i64 {
    let seq = next_spec_seq(reg);
    let base = 810_000_i64 + seq;
    let collision = reg.incursions.values().any(|i| i.tale_id == base);
    if collision {
        base + i64::from(constellation_id) * 10
    } else {
        base
    }
}

/// Returns `true` if `sys_id` is a known-space null-sec solar system (`security_status <= 0.0`).
pub fn is_nullsec_storm_system(sde: &SdeRegistry, sys_id: SolarSystemId) -> bool {
    if sys_id >= 30_100_000 {
        return false;
    }
    let Some(sys) = sde.solar_systems.get(&sys_id) else {
        return false;
    };
    matches!(sys.wormhole_class_id, None | Some(7..=9))
        && !matches!(sys.region_id, 10_000_004 | 10_000_017 | 10_000_019)
        && sys.security_status <= 0.0
}

pub(crate) fn nullsec_neighbors(sde: &SdeRegistry, sys_id: SolarSystemId) -> Vec<SolarSystemId> {
    let mut out: Vec<SolarSystemId> = sde
        .jumps
        .values()
        .filter(|j| j.from_solar_system_id == sys_id)
        .map(|j| j.to_solar_system_id)
        .filter(|&ns| is_nullsec_storm_system(sde, ns))
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Computes the storm footprint around `center_sys`:
/// - `core`: `center_sys` (0 jumps) + null-sec systems 1 jump away.
/// - `periphery`: null-sec systems 2–3 jumps away.
pub fn compute_storm_footprint(
    ctx: &ServerContext,
    center_sys: SolarSystemId,
) -> (Vec<SolarSystemId>, Vec<SolarSystemId>) {
    let mut visited: HashSet<SolarSystemId> = HashSet::new();
    visited.insert(center_sys);
    let mut frontier = vec![center_sys];

    let mut core = vec![center_sys];
    let mut periphery = Vec::new();

    for depth in 0..3u8 {
        let mut next_frontier = Vec::new();
        for &curr in &frontier {
            for next_sys in nullsec_neighbors(&ctx.sde, curr) {
                if visited.insert(next_sys) {
                    if depth == 0 {
                        core.push(next_sys);
                    } else {
                        periphery.push(next_sys);
                    }
                    next_frontier.push(next_sys);
                }
            }
        }
        frontier = next_frontier;
    }
    if core.len() > 1 {
        core[1..].sort_unstable();
    }
    periphery.sort_unstable();
    (core, periphery)
}

/// Deterministic semi-random movement interval strictly inside 24–48h (`90,000s..=169,200s`, i.e. 25h–47h).
pub fn storm_move_interval_secs(storm_id: u32, step_count: u32) -> u64 {
    let mix = (u64::from(storm_id).wrapping_mul(6_364_136_223_846_793_005))
        ^ (u64::from(step_count).wrapping_mul(1_442_695_040_888_963_407))
        ^ 0x9E37_79B9_7F4A_7C15;
    let extra_hours = (mix >> 32) % 23; // 0..=22 hours -> 25h..=47h (strictly within 24–48h)
    (25 + extra_hours) * 3_600
}

pub fn init_roaming_storms(ctx: &ServerContext, reg: &mut PveSpecialSitesState) {
    if !reg.roaming_storms.is_empty() {
        return;
    }
    let now_sec = spec_now_sec(reg);
    for (sid, weather, center_sys) in [
        (1_u32, AbyssalWeatherKind::Electrical, 30_000_208_u32),
        (2_u32, AbyssalWeatherKind::Exotic, 30_000_212_u32),
        (3_u32, AbyssalWeatherKind::Gamma, 30_000_215_u32),
        (4_u32, AbyssalWeatherKind::Firestorm, 30_000_238_u32),
    ] {
        let (core, periphery) = compute_storm_footprint(ctx, center_sys);
        reg.roaming_storms.push(RoamingStormRecord {
            storm_id: sid,
            weather,
            center_solar_system_id: center_sys,
            strong_core_systems: core,
            weak_periphery_systems: periphery,
            step_count: 0,
            next_move_at_sec: now_sec + storm_move_interval_secs(sid, 0),
            recent_centers: vec![center_sys],
        });
    }
}

/// Ensures the full set of 8 roaming null-sec Metaliminal Storms (2 each of Gamma, Electrical,
/// Plasma/Firestorm, Exotic) is populated using V24 SDE null-sec systems and stargate topology.
pub fn ensure_full_roaming_storm_set(ctx: &ServerContext, reg: &mut PveSpecialSitesState) {
    init_roaming_storms(ctx, reg);
    if reg.roaming_storms.len() >= 8 {
        return;
    }
    let now_sec = spec_now_sec(reg);
    let weathers = [
        AbyssalWeatherKind::Gamma,
        AbyssalWeatherKind::Electrical,
        AbyssalWeatherKind::Firestorm,
        AbyssalWeatherKind::Exotic,
    ];
    let mut used_regions: HashSet<u32> = reg
        .roaming_storms
        .iter()
        .filter_map(|s| {
            ctx.sde
                .solar_systems
                .get(&s.center_solar_system_id)
                .map(|sys| sys.region_id)
        })
        .collect();
    let mut null_candidates: Vec<(u32, SolarSystemId)> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| is_nullsec_storm_system(&ctx.sde, s.solar_system_id))
        .map(|s| (s.region_id, s.solar_system_id))
        .collect();
    null_candidates.sort_unstable();

    let mut next_id: u32 = reg
        .roaming_storms
        .iter()
        .map(|s| s.storm_id)
        .max()
        .unwrap_or(0)
        + 1;

    for &weather in &weathers {
        let existing_count = reg
            .roaming_storms
            .iter()
            .filter(|s| s.weather == weather)
            .count();
        for _ in existing_count..2 {
            let center_opt = null_candidates
                .iter()
                .find(|&&(rid, _)| !used_regions.contains(&rid))
                .or_else(|| {
                    null_candidates.iter().find(|&&(_, sid)| {
                        !reg.roaming_storms
                            .iter()
                            .any(|s| s.center_solar_system_id == sid)
                    })
                })
                .copied();
            let Some((rid, center_sys)) = center_opt else {
                break;
            };
            used_regions.insert(rid);
            let (core, periphery) = compute_storm_footprint(ctx, center_sys);
            let sid = next_id;
            next_id += 1;
            reg.roaming_storms.push(RoamingStormRecord {
                storm_id: sid,
                weather,
                center_solar_system_id: center_sys,
                strong_core_systems: core,
                weak_periphery_systems: periphery,
                step_count: 0,
                next_move_at_sec: now_sec + storm_move_interval_secs(sid, 0),
                recent_centers: vec![center_sys],
            });
        }
    }
}

pub(crate) fn collect_roaming_weather_systems(reg: &PveSpecialSitesState) -> Vec<PyRep> {
    let mut out = Vec::new();
    let mut seen: HashSet<(u32, SolarSystemId)> = HashSet::new();
    for storm in &reg.roaming_storms {
        if seen.insert((storm.storm_id, storm.center_solar_system_id)) {
            out.push(PyRep::keyval([
                ("locationID", PyRep::Integer(storm.center_solar_system_id as i64)),
                ("solarSystemID", PyRep::Integer(storm.center_solar_system_id as i64)),
                ("sceneType", PyRep::Integer(4)),
                ("weather", PyRep::String(storm.weather.as_str().into())),
                ("stormID", PyRep::Integer(storm.storm_id as i64)),
                ("isCore", PyRep::Bool(true)),
            ]));
        }
        for &core_sys in &storm.strong_core_systems {
            if seen.insert((storm.storm_id, core_sys)) {
                out.push(PyRep::keyval([
                    ("locationID", PyRep::Integer(core_sys as i64)),
                    ("solarSystemID", PyRep::Integer(core_sys as i64)),
                    ("sceneType", PyRep::Integer(4)),
                    ("weather", PyRep::String(storm.weather.as_str().into())),
                    ("stormID", PyRep::Integer(storm.storm_id as i64)),
                    ("isCore", PyRep::Bool(true)),
                ]));
            }
        }
        for &periph_sys in &storm.weak_periphery_systems {
            if seen.insert((storm.storm_id, periph_sys)) {
                out.push(PyRep::keyval([
                    ("locationID", PyRep::Integer(periph_sys as i64)),
                    ("solarSystemID", PyRep::Integer(periph_sys as i64)),
                    ("sceneType", PyRep::Integer(1)),
                    ("weather", PyRep::String(storm.weather.as_str().into())),
                    ("stormID", PyRep::Integer(storm.storm_id as i64)),
                    ("isCore", PyRep::Bool(false)),
                ]));
            }
        }
    }
    out
}

pub fn get_all_roaming_weather_systems(ctx: &ServerContext) -> Vec<PyRep> {
    if let Some(list) = read_pve_special_reg(ctx, |reg| {
        (!reg.roaming_storms.is_empty()).then(|| collect_roaming_weather_systems(reg))
    }) {
        return list;
    }
    let mut tmp = PveSpecialSitesState {
        sim_clock_sec: ctx.now_unix(),
        ..Default::default()
    };
    ensure_full_roaming_storm_set(ctx, &mut tmp);
    collect_roaming_weather_systems(&tmp)
}

/// Read-only incursion view matching `pve_special_sites::with_readonly_pve_special_reg` for
/// map reports without importing upper-layer PvE encounter/combat modules (`#1682`).
fn with_readonly_incursion_map_view<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&PveSpecialSitesState) -> R,
) -> R {
    if read_pve_special_reg(ctx, |reg| reg.initialized) {
        return read_pve_special_reg(ctx, f);
    }
    let mut view = read_pve_special_reg(ctx, Clone::clone);
    let now_sec = ctx.now_unix();
    if view.sim_clock_sec < now_sec {
        view.sim_clock_sec = now_sec;
    }
    if view.incursions.is_empty() {
        let eligible = eligible_incursion_constellations(ctx);
        for &(cid, _) in eligible.iter().take(3) {
            let tale_id = allocate_persistent_incursion_tale_id(&mut view, cid);
            let mut sys_list: Vec<SolarSystemId> = ctx
                .sde
                .solar_systems
                .values()
                .filter(|s| s.constellation_id == cid)
                .map(|s| s.solar_system_id)
                .collect();
            sys_list.sort_unstable();
            let Some(roles) = try_assign_constellation_system_roles(&ctx.sde, cid, &sys_list) else {
                continue;
            };
            let constellation_name = ctx
                .sde
                .constellations
                .get(&cid)
                .map(|c| c.name.clone())
                .unwrap_or_else(|| format!("Constellation-{cid}"));
            let spec_now = spec_now_sec(&view);
            view.incursion_lifecycle.insert(
                cid,
                IncursionLifecycleMeta {
                    spawned_at_sec: spec_now,
                    last_site_completed_sec: spec_now,
                    last_regen_sec: spec_now,
                    withdraw_until_sec: None,
                    ended_at_sec: None,
                },
            );
            view.incursions.insert(
                cid,
                IncursionTaleRecord {
                    tale_id,
                    constellation_id: cid,
                    constellation_name,
                    staging_solar_system_id: roles.staging,
                    vanguard_solar_system_ids: roles.vanguard,
                    assault_solar_system_ids: roles.assault,
                    hq_solar_system_id: roles.hq,
                    influence: 1.0,
                    state: "Establishing".into(),
                    mothership_spawned: false,
                    mothership_defeated: false,
                    sites: Vec::new(),
                    lockout_until_filetime: None,
                    tale_stop_published: false,
                },
            );
        }
    }
    f(&view)
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(untagged)]
enum StoredVisitRecord {
    Full(SolarSystemVisitRecord),
    LegacyCount(i64),
}

impl From<StoredVisitRecord> for SolarSystemVisitRecord {
    fn from(stored: StoredVisitRecord) -> Self {
        match stored {
            StoredVisitRecord::Full(rec) => rec,
            StoredVisitRecord::LegacyCount(count) => Self {
                visits: count,
                last_visited_ticks: 0,
            },
        }
    }
}

pub fn record_solar_system_visit(ctx: &ServerContext, char_id: i64, solar_system_id: u32) {
    if char_id <= 0 || solar_system_id == 0 {
        return;
    }
    let now_ticks = ctx.now_blueos_filetime_ticks();
    ctx.db.with_mut_snapshot(|snap| {
        let map = snap
            .cluster_and_runtime
            .char_system_visits
            .entry(char_id)
            .or_default();
        let entry = map.entry(solar_system_id).or_default();
        entry.visits += 1;
        entry.last_visited_ticks = now_ticks;
    });
}

/// Records both a character solar-system visit and a timestamped `SystemJumpEvent` for `map.GetHistory` and ESI `/universe/system_jumps`.
pub fn record_solar_system_jump(ctx: &ServerContext, char_id: i64, solar_system_id: u32) {
    if char_id <= 0 || solar_system_id == 0 {
        return;
    }
    record_solar_system_visit(ctx, char_id, solar_system_id);
    let now_unix = ctx.now_unix();
    ctx.db.with_mut_snapshot(|snap| {
        snap.record_system_jump(solar_system_id, char_id, now_unix);
    });
}

pub fn handle(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service != "map" {
        return None;
    }
    if let Err(e) = ServerContext::require_auth(session) {
        return Some(Err(e));
    }
    if session
        .solar_system_id
        .is_some_and(|s| (32_000_000..=32_999_999).contains(&s))
    {
        return Some(Err(BridgeRpcError {
            code: "MapDisabledInAbyssalSpace".into(),
            message: "Star map queries are disabled inside Abyssal Deadspace".into(),
            client_error: None,
        }));
    }

    let _now_unix = ctx.now_unix();

    match (service, method) {
        ("map", "GetBeaconCount") => {
            // V24 MapFilterCynosuralFields unpacks per-system 2-tuples `(module_beacon_count, structure_beacon_count)`.
            let world_hooks = match require_map_world_sim_hooks(&ctx.sde) {
                Ok(h) => h,
                Err(e) => return Some(Err(e)),
            };
            let module_cyno_counts: HashMap<i64, i64> = (world_hooks.active_cyno_beacon_counts)(ctx);
            let mut counts: HashMap<i64, (i64, i64)> = module_cyno_counts
                .into_iter()
                .map(|(sys_id, cnt)| (sys_id, (cnt, 0)))
                .collect();
            let now_unix = ctx.now_unix();
            ctx.db.with_snapshot(|snap| {
                let deploy_st = &snap.deployable_state;
                for s in snap.structures.values() {
                    // Pharolux Cyno Beacon structure type 35840 (NOT 35841 Ansiblex Jump Gate)
                    if s.type_id == 35840 && s.state != "Destroyed" {
                        counts.entry(i64::from(s.solar_system_id)).or_insert((0, 0)).1 += 1;
                    }
                }
                for it in snap.items.values() {
                    if !(30_000_000..40_000_000).contains(&it.location_id) {
                        continue;
                    }
                    if matches!(it.type_id, 21096 | 49746 | 56099) {
                        counts.entry(it.location_id).or_insert((0, 0)).0 += 1;
                    } else if matches!(it.type_id, 57319 | 58906) {
                        let active = deploy_st.deployables.get(&it.item_id).is_some_and(|r| {
                            !r.is_unanchored
                                && now_unix < r.expires_at_unix
                                && (r.anchor_completed
                                    || (r.anchor_start_unix > 0
                                        && now_unix >= r.anchor_start_unix.saturating_add(r.anchor_duration_secs)))
                        });
                        let bpos = snap.item_positions.get(&it.item_id).copied().map(glam::DVec3::from_array);
                        let inhibited =
                            (world_hooks.is_cyno_inhibited)(ctx, snap, it.location_id as u32, bpos);
                        if active && !inhibited {
                            counts.entry(it.location_id).or_insert((0, 0)).0 += 1;
                        }
                    }
                }
            });
            let dict = counts
                .into_iter()
                .filter(|&(_, (mod_cnt, st_cnt))| mod_cnt > 0 || st_cnt > 0)
                .map(|(k, (mod_cnt, st_cnt))| {
                    (
                        PyRep::Integer(k),
                        PyRep::Tuple(vec![PyRep::Integer(mod_cnt), PyRep::Integer(st_cnt)]),
                    )
                })
                .collect();
            Some(Ok(PyRep::Dict(dict)))
        }

        ("map", "GetConstellationLPData") => {
            let constellation_id = args.first().and_then(|a| a.as_i64()).unwrap_or(20_000_020) as u32;
            let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
                ctx.sde
                    .solar_systems
                    .values()
                    .filter(|s| s.constellation_id == constellation_id)
                    .map(|s| {
                        let occ = snap.fw_system_occupations.get(&s.solar_system_id);
                        let vp = occ
                            .map(|o| o.victory_points)
                            .or_else(|| snap.fw_runtime.system_victory_points.get(&s.solar_system_id).copied())
                            .unwrap_or(0);
                        vec![
                            PyRep::Integer(i64::from(s.solar_system_id)),
                            PyRep::Real(vp as f64),
                        ]
                    })
                    .collect()
            });
            Some(Ok(PyRep::rowset(
                vec!["solarSystemID", "lpFactor"],
                rows,
            )))
        }

        ("map", "GetDeadspaceAgentsMap") => {
            Some(handle_get_deadspace_agents_map(ctx, session))
        }

        ("map", "GetDeadspaceComplexMap") => {
            let desc = DBRowDescriptor::new([
                ("solarSystemID", DbColumnType::I4),
                ("dungeonID", DbColumnType::I4),
                ("difficulty", DbColumnType::I4),
                ("dungeonName", DbColumnType::WStr),
            ]);
            let hooks = match require_map_world_sim_hooks(&ctx.sde) {
                Ok(h) => h,
                Err(e) => return Some(Err(e)),
            };
            let rows: Vec<Vec<PyRep>> = (hooks.deadspace_complex_rows)(ctx, session.solar_system_id);
            Some(Ok(desc.build_crowset(rows)))
        }

        // parity: rpc:map.GetEdencomFortressSystems
        ("map", "GetEdencomFortressSystems") => Some(handle_get_edencom_fortress_systems(ctx)),

        // parity: rpc:map.GetEdencomMinorVictorySystems
        ("map", "GetEdencomMinorVictorySystems") => {
            Some(handle_get_edencom_minor_victory_systems(ctx))
        }

        ("map", "GetFacWarZoneInfo") => {
            let faction_id = args.first().and_then(|a| a.as_i64()).unwrap_or(500_001);
            let in_warzone = |fac: i64| -> bool {
                match faction_id {
                    500_001 | 500_004 | 500_010 => matches!(fac, 500_001 | 500_004 | 500_010),
                    500_002 | 500_003 | 500_011 => matches!(fac, 500_002 | 500_003 | 500_011),
                    other => fac == other,
                }
            };
            let hooks = match require_map_world_sim_hooks(&ctx.sde) {
                Ok(h) => h,
                Err(e) => return Some(Err(e)),
            };
            let systems = (hooks.collect_all_warzone_systems)(ctx);
            let mut contested_count: i64 = 0;
            let mut controlled_count: i64 = 0;
            let mut systems_rep = Vec::new();
            let mut solar_system_ids = Vec::new();
            let mut warzone_sys_ids: Vec<u32> = Vec::new();
            for &(sys_id, contested, owner_fac, occupier_fac, frontline) in &systems {
                if !in_warzone(owner_fac) && !in_warzone(occupier_fac) {
                    continue;
                }
                warzone_sys_ids.push(sys_id);
                solar_system_ids.push(PyRep::Integer(i64::from(sys_id)));
                if contested > 0.0 {
                    contested_count += 1;
                }
                if occupier_fac == faction_id {
                    controlled_count += 1;
                }
                systems_rep.push(PyRep::keyval([
                    ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                    ("ownerFactionID", PyRep::Integer(owner_fac)),
                    ("occupierFactionID", PyRep::Integer(occupier_fac)),
                    ("frontlineStatus", PyRep::Integer(frontline)),
                    ("contestedPercentage", PyRep::Real(contested)),
                    ("contested", PyRep::Bool(contested > 0.0)),
                ]));
            }
            let (warzone_vp, warzone_vp_threshold, upgrade_levels) = ctx.db.with_snapshot(|snap| {
                let mut vp_sum = 0i64;
                let mut thresh_sum = 0i64;
                let mut upgrades = Vec::with_capacity(warzone_sys_ids.len());
                for &sid in &warzone_sys_ids {
                    let occ = snap.fw_system_occupations.get(&sid);
                    let vp = snap
                        .fw_runtime
                        .system_victory_points
                        .get(&sid)
                        .copied()
                        .or_else(|| occ.map(|o| o.victory_points))
                        .unwrap_or(0);
                    let thresh = occ.map(|o| o.victory_points_threshold).unwrap_or(3_000);
                    let lvl = snap.fw_runtime.ihub_tiers.get(&sid).copied().unwrap_or(0);
                    vp_sum += vp;
                    thresh_sum += thresh;
                    upgrades.push((PyRep::Integer(i64::from(sid)), PyRep::Integer(i64::from(lvl))));
                }
                (vp_sum, thresh_sum, upgrades)
            });
            Some(Ok(PyRep::keyval([
                ("factionID", PyRep::Integer(faction_id)),
                ("factionPoints", PyRep::Integer(warzone_vp)),
                ("victoryPoints", PyRep::Integer(warzone_vp)),
                ("victoryPointThreshold", PyRep::Integer(warzone_vp_threshold)),
                ("maxWarZonePoints", PyRep::Integer(100_000)),
                ("controlledCount", PyRep::Integer(controlled_count)),
                ("contestedCount", PyRep::Integer(contested_count)),
                ("solarSystemIds", PyRep::List(solar_system_ids)),
                ("systemUpgradeLevel", PyRep::Dict(upgrade_levels)),
                ("systems", PyRep::List(systems_rep)),
            ])))
        }

        ("map", "GetHistory") => {
            let stat_type = args.first().and_then(|a| a.as_i64()).unwrap_or(1);
            let hours = args.get(1).and_then(|a| a.as_i64()).unwrap_or(24).clamp(1, 24) as u64;
            let now_unix = ctx.now_unix();
            let window_start = now_unix.saturating_sub(hours * 3_600);
            let desc = DBRowDescriptor::new([
                ("solarSystemID", DbColumnType::I4),
                ("value1", DbColumnType::I4),
                ("value2", DbColumnType::I4),
                ("value3", DbColumnType::I4),
            ]);
            let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
                let mut jump_counts: HashMap<u32, i64> = HashMap::new();
                let mut sys_ids: std::collections::BTreeSet<u32> = snap.system_states.keys().copied().collect();
                let mut kill_totals: HashMap<u32, (i64, i64, i64)> = HashMap::new();
                let mut active_pilots: HashMap<u32, std::collections::HashSet<i64>> = HashMap::new();
                for ch in snap.characters.values() {
                    sys_ids.insert(ch.solar_system_id);
                    let in_space = ch.station_id.is_none() && ch.structure_id.is_none();
                    if in_space && ctx.is_character_online(ch.character_id, ch.user_id) {
                        active_pilots
                            .entry(ch.solar_system_id)
                            .or_default()
                            .insert(ch.character_id);
                    }
                }
                for ev in &snap.system_jump_events {
                    sys_ids.insert(ev.solar_system_id);
                    if ev.timestamp_unix >= window_start && ev.timestamp_unix <= now_unix {
                        *jump_counts.entry(ev.solar_system_id).or_insert(0) += 1;
                        if ev.character_id > 0 {
                            active_pilots
                                .entry(ev.solar_system_id)
                                .or_default()
                                .insert(ev.character_id);
                        }
                    }
                }
                for ev in &snap.system_kill_events {
                    sys_ids.insert(ev.solar_system_id);
                    if ev.timestamp_unix >= window_start && ev.timestamp_unix <= now_unix {
                        let e = kill_totals.entry(ev.solar_system_id).or_insert((0, 0, 0));
                        e.0 += i64::from(ev.ship_kills);
                        e.1 += i64::from(ev.npc_kills);
                        e.2 += i64::from(ev.pod_kills);
                    }
                }
                for km in snap.killmails.values() {
                    sys_ids.insert(km.solar_system_id);
                    let km_ts = if km.killed_unix > 0 {
                        km.killed_unix
                    } else {
                        snap.killmail_details.get(&km.kill_id).map(|d| d.killmail_time_unix).unwrap_or(0)
                    };
                    if km_ts < window_start || km_ts > now_unix {
                        continue;
                    }
                    let sde_type = ctx.sde.types.get(&km.ship_type_id);
                    let is_npc_victim = km.victim_character_id <= 0
                        || sde_type.is_some_and(|t| t.category_id == 11);
                    let is_pod = km.ship_type_id == 670
                        || km.ship_type_id == 33328
                        || sde_type.is_some_and(|t| t.group_id == 29);
                    let e = kill_totals.entry(km.solar_system_id).or_insert((0, 0, 0));
                    if is_npc_victim {
                        e.1 += 1;
                    } else if is_pod {
                        e.2 += 1;
                    } else {
                        e.0 += 1;
                    }
                }
                if let Some(sid) = session.solar_system_id {
                    sys_ids.insert(sid);
                }
                sys_ids
                    .into_iter()
                    .map(|sid| {
                        let jumps = jump_counts.get(&sid).copied().unwrap_or(0);
                        let (ship_kills, npc_kills, pod_kills) = kill_totals.get(&sid).copied().unwrap_or((0, 0, 0));
                        let pilots = active_pilots.get(&sid).map_or(0, |s| s.len() as i64);
                        let (v1, v2, v3) = match stat_type {
                            1 => (jumps, 0, 0),
                            2 => (ship_kills + npc_kills, npc_kills, pod_kills),
                            3 => (pilots, 0, 0),
                            4 => (pod_kills, 0, pod_kills),
                            5 => (npc_kills, npc_kills, 0),
                            _ => (jumps, 0, 0),
                        };
                        vec![
                            PyRep::Integer(i64::from(sid)),
                            PyRep::Integer(v1),
                            PyRep::Integer(v2),
                            PyRep::Integer(v3),
                        ]
                    })
                    .collect()
            });
            Some(Ok(desc.build_crowset(rows)))
        }

        ("map", "GetIncursionGlobalReport") => Some(handle_get_incursion_global_report(ctx)),

        ("map", "GetMyExtraMapInfo") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut list = Vec::new();
            ctx.db.with_snapshot(|snap| {
                if let Some(ch) = snap.characters.get(&char_id) {
                    let corp_id = ch.corporation_id;
                    for other in snap.characters.values() {
                        if other.corporation_id == corp_id {
                            list.push(PyRep::keyval([
                                ("characterID", PyRep::Integer(other.character_id)),
                                ("corporationID", PyRep::Integer(other.corporation_id)),
                                (
                                    "solarSystemID",
                                    PyRep::Integer(i64::from(other.solar_system_id)),
                                ),
                                (
                                    "locationID",
                                    PyRep::Integer(i64::from(other.solar_system_id)),
                                ),
                            ]));
                        }
                    }
                }
            });
            Some(Ok(PyRep::List(list)))
        }

        ("map", "GetMyExtraMapInfoAgents") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rows: Vec<Vec<PyRep>> = ctx.db.with_snapshot(|snap| {
                let Some(ch) = snap.characters.get(&char_id) else {
                    return Vec::new();
                };
                ch.standings
                    .iter()
                    .filter(|(&id, _)| ctx.sde.agents.contains_key(&id))
                    .map(|(&id, &st)| {
                        vec![
                            PyRep::Integer(id),
                            PyRep::Integer(id),
                            // FABRICATED(#933): legacy rank=1.0 default moved verbatim from client_compat.rs
                            PyRep::Real(1.0),
                            PyRep::Real(st),
                        ]
                    })
                    .collect()
            });
            Some(Ok(PyRep::rowset(
                vec!["fromID", "agentID", "rank", "standing"],
                rows,
            )))
        }

        ("map", "GetRecentSovActivity") => {
            let list = ctx.db.with_snapshot(|snap| {
                snap.system_states
                    .iter()
                    .filter_map(|(&sys_id, st)| {
                        st.sov_alliance_id.map(|aid| {
                            PyRep::keyval([
                                ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                                ("ownerID", PyRep::Integer(aid)),
                                ("oldOwnerID", PyRep::None),
                                ("stationID", PyRep::None),
                            ])
                        })
                    })
                    .collect::<Vec<PyRep>>()
            });
            Some(Ok(PyRep::List(list)))
        }

        ("map", "GetSolarSystemVisits") => {
            // parity: feat:ui.map-visited-systems
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let now_ticks = ctx.now_blueos_filetime_ticks();
            let visits: Vec<PyRep> = ctx.db.with_snapshot(|snap| {
                let empty = HashMap::new();
                let map = snap
                    .cluster_and_runtime
                    .char_system_visits
                    .get(&char_id)
                    .unwrap_or(&empty);
                map.iter()
                    .map(|(&sys_id, rec)| {
                        let ticks = if rec.last_visited_ticks > 0 {
                            rec.last_visited_ticks
                        } else {
                            now_ticks
                        };
                        PyRep::keyval([
                            ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                            ("visits", PyRep::Integer(rec.visits)),
                            ("lastDateTime", PyRep::Integer(ticks)),
                        ])
                    })
                    .collect()
            });
            Some(Ok(PyRep::List(visits)))
        }

        ("map", "GetStationCount") => {
            let mut counts: std::collections::BTreeMap<i64, i64> = std::collections::BTreeMap::new();
            for st in ctx.sde.stations.values() {
                *counts.entry(i64::from(st.solar_system_id)).or_insert(0) += 1;
            }
            let dict = counts
                .into_iter()
                .map(|(k, v)| (PyRep::Integer(k), PyRep::Integer(v)))
                .collect();
            Some(Ok(PyRep::Dict(dict)))
        }

        ("map", "GetSystemsInIncursions") => Some(handle_get_systems_in_incursions(ctx)),

        // parity: rpc:map.GetTriglavianMinorVictorySystems
        ("map", "GetTriglavianMinorVictorySystems") => {
            Some(handle_get_triglavian_minor_victory_systems(ctx))
        }

        // parity: feat:pve.metaliminal-storms, rpc:map.GetAllRoamingWeatherSystems
        ("map", "GetAllRoamingWeatherSystems") => {
            Some(handle_get_all_roaming_weather_systems(ctx))
        }

        _ => None,
    }
}

fn handle_get_deadspace_agents_map(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let desc = DBRowDescriptor::new([
        ("solarSystemID", DbColumnType::I4),
        ("dungeonID", DbColumnType::I4),
        ("difficulty", DbColumnType::I4),
        ("dungeonName", DbColumnType::WStr),
    ]);
    let rows: Vec<Vec<PyRep>> = match session.character_id {
        Some(char_id) => {
            let hooks = require_map_world_sim_hooks(&ctx.sde)?;
            (hooks.deadspace_agent_rows)(ctx, char_id)
        }
        None => Vec::new(),
    };
    Ok(desc.build_crowset(rows))
}

fn handle_get_edencom_fortress_systems(ctx: &ServerContext) -> Result<PyRep, BridgeRpcError> {
    let list = read_pve_special_reg(ctx, |reg| {
        if reg.edencom_fortress_systems.is_empty() {
            edencom_fortress_systems()
        } else {
            reg.edencom_fortress_systems.clone()
        }
    })
    .into_iter()
    .map(|s| PyRep::Integer(i64::from(s)))
    .collect::<Vec<_>>();
    Ok(PyRep::List(list))
}

fn handle_get_edencom_minor_victory_systems(ctx: &ServerContext) -> Result<PyRep, BridgeRpcError> {
    let list = read_pve_special_reg(ctx, |reg| {
        if reg.edencom_minor_victory_systems.is_empty() {
            edencom_minor_victory_systems()
        } else {
            reg.edencom_minor_victory_systems.clone()
        }
    })
    .into_iter()
    .map(|s| PyRep::Integer(i64::from(s)))
    .collect::<Vec<_>>();
    Ok(PyRep::List(list))
}

fn handle_get_incursion_global_report(ctx: &ServerContext) -> Result<PyRep, BridgeRpcError> {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let list = with_readonly_incursion_map_view(ctx, |reg| {
        let now_sec = spec_now_sec(reg);
        reg.incursions
            .values()
            .filter(|inc| inc.state != "Ended")
            .map(|inc| {
                let withdraw_ft = inc.lockout_until_filetime.unwrap_or(0);
                let grace_time_ft = reg
                    .incursion_lifecycle
                    .get(&inc.constellation_id)
                    .and_then(|m| m.withdraw_until_sec)
                    .map(|wu| (wu.saturating_sub(now_sec) as i64) * 10_000_000)
                    .unwrap_or_else(|| withdraw_ft.saturating_sub(now_ft).max(0));
                let state_code = match inc.state.as_str() {
                    "Withdrawing" => 0,
                    "Mobilizing" => 1,
                    _ => 2,
                };
                let has_final = inc.mothership_spawned && !inc.mothership_defeated;
                PyRep::keyval([
                    ("taleID", PyRep::Integer(inc.tale_id)),
                    ("constellationID", PyRep::Integer(i64::from(inc.constellation_id))),
                    ("constellationName", PyRep::String(inc.constellation_name.clone())),
                    ("stagingSolarSystemID", PyRep::Integer(i64::from(inc.staging_solar_system_id))),
                    ("hqSolarSystemID", PyRep::Integer(i64::from(inc.hq_solar_system_id))),
                    ("influence", PyRep::Real(inc.influence)),
                    ("state", PyRep::Integer(state_code)),
                    ("hasBoss", PyRep::Bool(has_final)),
                    ("hasFinalEncounter", PyRep::Bool(has_final)),
                    ("factionID", PyRep::Integer(500_019)),
                    ("aggressorFactionID", PyRep::Integer(500_019)),
                    ("effects", PyRep::List(Vec::new())),
                    ("decayRate", PyRep::Real(0.02)),
                    ("graceTime", PyRep::Integer(grace_time_ft)),
                    ("lastUpdated", PyRep::Integer(now_ft)),
                    ("withdrawTime", PyRep::Integer(withdraw_ft)),
                    ("rewardGroupID", PyRep::Integer(inc.tale_id)),
                ])
            })
            .collect()
    });
    Ok(PyRep::List(list))
}

fn handle_get_systems_in_incursions(ctx: &ServerContext) -> Result<PyRep, BridgeRpcError> {
    let list = with_readonly_incursion_map_view(ctx, |reg| {
        let mut out = Vec::new();
        for inc in reg.incursions.values() {
            if inc.state == "Ended" {
                continue;
            }
            out.push(PyRep::keyval([
                ("locationID", PyRep::Integer(i64::from(inc.staging_solar_system_id))),
                ("solarSystemID", PyRep::Integer(i64::from(inc.staging_solar_system_id))),
                ("constellationID", PyRep::Integer(i64::from(inc.constellation_id))),
                ("sceneType", PyRep::Integer(1)),
                ("state", PyRep::String(inc.state.clone())),
                ("templateNameID", PyRep::Integer(564_035)),
            ]));
            for &sys_id in &inc.vanguard_solar_system_ids {
                out.push(PyRep::keyval([
                    ("locationID", PyRep::Integer(i64::from(sys_id))),
                    ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                    ("constellationID", PyRep::Integer(i64::from(inc.constellation_id))),
                    ("sceneType", PyRep::Integer(2)),
                    ("state", PyRep::String(inc.state.clone())),
                    ("templateNameID", PyRep::Integer(564_035)),
                ]));
            }
            for &sys_id in &inc.assault_solar_system_ids {
                out.push(PyRep::keyval([
                    ("locationID", PyRep::Integer(i64::from(sys_id))),
                    ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                    ("constellationID", PyRep::Integer(i64::from(inc.constellation_id))),
                    ("sceneType", PyRep::Integer(3)),
                    ("state", PyRep::String(inc.state.clone())),
                    ("templateNameID", PyRep::Integer(564_035)),
                ]));
            }
            out.push(PyRep::keyval([
                ("locationID", PyRep::Integer(i64::from(inc.hq_solar_system_id))),
                ("solarSystemID", PyRep::Integer(i64::from(inc.hq_solar_system_id))),
                ("constellationID", PyRep::Integer(i64::from(inc.constellation_id))),
                ("sceneType", PyRep::Integer(4)),
                ("state", PyRep::String(inc.state.clone())),
                ("templateNameID", PyRep::Integer(564_035)),
            ]));
        }
        out
    });
    Ok(PyRep::List(list))
}

fn handle_get_triglavian_minor_victory_systems(ctx: &ServerContext) -> Result<PyRep, BridgeRpcError> {
    let list = read_pve_special_reg(ctx, |reg| {
        if reg.triglavian_minor_victory_systems.is_empty() {
            triglavian_minor_victory_systems()
        } else {
            reg.triglavian_minor_victory_systems.clone()
        }
    })
    .into_iter()
    .map(|s| PyRep::Integer(i64::from(s)))
    .collect::<Vec<_>>();
    Ok(PyRep::List(list))
}

fn handle_get_all_roaming_weather_systems(ctx: &ServerContext) -> Result<PyRep, BridgeRpcError> {
    let list = get_all_roaming_weather_systems(ctx);
    Ok(PyRep::List(list))
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(res) = check_abyssal_in_pocket_rpc_restrictions(session, service, method, args) {
        return Some(res);
    }
    handle(ctx, session, service, method, args, kwargs)
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("map", "GetBeaconCount", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetConstellationLPData", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetDeadspaceAgentsMap", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetDeadspaceComplexMap", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetEdencomFortressSystems", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetEdencomMinorVictorySystems", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetFacWarZoneInfo", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetHistory", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetIncursionGlobalReport", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetMyExtraMapInfo", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetMyExtraMapInfoAgents", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetRecentSovActivity", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetSolarSystemVisits", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetStationCount", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetSystemsInIncursions", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("map", "GetTriglavianMinorVictorySystems", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
];

#[cfg(test)]
#[path = "map_service_tests.rs"]
mod map_service_tests;

