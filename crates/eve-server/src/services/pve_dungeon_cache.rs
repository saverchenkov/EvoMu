//! `pve_dungeon_cache` — `dungeonInstanceCacheMgr` per-system dungeon instance lists (`SO-5`).
//!
//! The V24 client (`evedungeons/client/anomalyTracker.pyj`) calls
//! `sm.RemoteSvc('dungeonInstanceCacheMgr').GetCombatAnomalyInstances()` /
//! `GetOreAnomalyInstances()` / `GetIceBeltInstances()` and the agency/map signature providers call
//! `GetSignatureInstances()`. Each anomaly/ice/FW endpoint returns
//! `{solar_system_id: [KeyVal(dungeonID, instanceID, solarSystemID, factionID), ...]}` and
//! `GetSignatureInstances()` returns `{solar_system_id: signature_count}`.
//!
//! Instances come from the live per-system state, never from a fixed list:
//! * combat anomalies / combat-data-relic-ghost-sleeper signatures: the PvE exploration registry
//!   ([`super::pve_exploration`]), uncleared sites only;
//! * ore anomalies and ore/gas signatures: `cosmic_anomalies` / `cosmic_signatures` seeded by
//!   [`super::mining_sites::seed_system_mining_sites_from_sde`], uncleared only;
//! * ice belts: seeded here from SDE archetype-28 dungeons (see [`seed_system_ice_belt_from_sde`]).

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::mining_sites::{
    resolve_gas_site, resolve_ore_site, COSMIC_ORE_SITES, GAS_SITES,
};
use crate::services::pve_exploration::{
    is_lifetime_expired, is_site_expired_in_reg, now_sec, read_pve_exploration_reg,
};
use crate::services::pve_dungeon_editor::{
    handle_gm_dungeon_editor_op, resolve_dungeon_rooms_readonly,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{
    classify_system, is_wormhole_system, SystemClass, SOLAR_SYSTEM_ID_MIN,
};
use eve_sde::{SdeRegistry, SolarSystemId, TypeId};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Client `appConst.dunArchetypeIceBelt`. Every `* Ice Belt` / `* Ice Field` dungeon in the SDE's
/// `sde_dungeons` table carries archetype 28, which is how ice-belt dungeons are discovered here.
pub const DUNGEON_ARCHETYPE_ICE_BELT: u32 = 28;

/// `cosmic_anomalies.anomaly_type` used for seeded ice belts.
pub const ICE_BELT_ANOMALY_TYPE: &str = "IceBelt";

fn rpc_msg_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    let msg = message.into();
    BridgeRpcError::with_client_error(
        code,
        msg.clone(),
        eve_proto::ClientError::CustomInfo(msg),
    )
}

fn invalid_coordinates_error() -> BridgeRpcError {
    BridgeRpcError {
        code: "InvalidCoordinates".into(),
        message: "Resolved site coordinates are not finite".into(),
        client_error: None,
    }
}

/// Parses the security ceiling an ice type advertises in its SDE description
/// ("Available in <color=…>0.4</color> security status solar systems or lower.").
///
/// DERIVED: the per-type security band of ice is only published as this description text in the
/// client SDE (no dogma attribute carries it), so it is parsed from there.
pub fn ice_type_security_ceiling(sde: &SdeRegistry, type_id: TypeId) -> Option<f64> {
    let desc = &sde.types.get(&type_id)?.description;
    let tail = &desc[desc.find("Available in")?..];
    let end = tail.find("security status")?;
    let segment = &tail[..end];
    // Strip `<color=…>` / `</color>` markup and keep the first number.
    let mut plain = String::new();
    let mut in_tag = false;
    for ch in segment.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => plain.push(c),
            _ => {}
        }
    }
    plain
        .split_whitespace()
        .find_map(|tok| tok.parse::<f64>().ok())
}

/// Ice-belt dungeons (archetype 28) whose every ice type is available at `displayed_sec`, paired with
/// the belt's security ceiling (the minimum ceiling over its ice types). Belts containing an ice type
/// without a published ceiling (e.g. metaliminal volatile ice, which only appears in storms) are
/// never eligible.
pub fn eligible_ice_belts(sde: &SdeRegistry, displayed_sec: f64) -> Vec<(u32, f64)> {
    let mut out = Vec::new();
    for d in sde.dungeons.values() {
        if d.archetype_id != Some(DUNGEON_ARCHETYPE_ICE_BELT) {
            continue;
        }
        let Some(rows) = sde.dungeon_asteroids.get(&d.dungeon_id) else {
            continue;
        };
        if rows.is_empty() {
            continue;
        }
        let ceiling = rows
            .iter()
            .map(|r| ice_type_security_ceiling(sde, r.type_id))
            .try_fold(f64::INFINITY, |acc, c| c.map(|c| acc.min(c)));
        if let Some(c) = ceiling {
            if displayed_sec <= c + 1e-9 {
                out.push((d.dungeon_id, c));
            }
        }
    }
    out.sort_by_key(|(id, _)| *id);
    out
}

fn is_excluded_ice_belt_space(sde: &SdeRegistry, sys_id: SolarSystemId) -> bool {
    matches!(
        classify_system(sde, sys_id),
        SystemClass::Wormhole(_) | SystemClass::Abyssal | SystemClass::Void
    )
}

/// Picks the ice-belt dungeon for `sys_id` when `sys_id` is a designated ice system with a regional
/// SDE ice-belt layout (`resolve_regional_ice_belt`).
///
/// Only designated systems whose regional layout resolves (and can be spawned with real asteroids by
/// `tick_ice_belt_respawn_sync`) expose an ice belt; non-designated systems (including Jita) and
/// wormhole/abyssal/unbacked systems receive none.
pub fn ice_belt_dungeon_for_system(ctx: &ServerContext, sys_id: SolarSystemId) -> Option<u32> {
    if is_excluded_ice_belt_space(&ctx.sde, sys_id)
        || !crate::services::mining_sites::is_designated_ice_system(sys_id)
    {
        return None;
    }
    let Ok(site) = crate::services::mining_sites::resolve_regional_ice_belt(&ctx.sde, sys_id)?
    else {
        return None;
    };
    site.asteroids
        .iter()
        .all(|a| ctx.sde.types.contains_key(&a.type_id))
        .then_some(site.dungeon_id)
}

/// Seeds or respawns the system's regional ice-belt anomaly and its asteroid balls when `sys_id`
/// is a designated ice system and ready to spawn/respawn. Non-designated systems receive none and no
/// asteroid-less placeholder anomaly is inserted.
pub fn seed_system_ice_belt_from_sde(ctx: &ServerContext, sys_id: SolarSystemId) {
    crate::services::space_mining_harvest::tick_ice_belt_respawn_sync(ctx, sys_id);
}

/// Parses `DNG-<dungeonID>-<instanceID>` (or lowercase `dng-`) site IDs used by SDE mining/ice/seasonal sites.
pub fn parse_dng_site_id(site_id: &str) -> Option<(u32, i64)> {
    let rest = site_id
        .strip_prefix("DNG-")
        .or_else(|| site_id.strip_prefix("dng-"))?;
    let (d, i) = rest.split_once('-')?;
    Some((d.parse().ok()?, i.parse().ok()?))
}

/// Stable positive instance ID for exploration-registry sites, whose IDs are strings.
///
/// DERIVED: FNV-1a 64-bit hash of the site ID string, masked to 53 bits so it survives a client
/// float round-trip. The registry keys sites by string; the client only needs a stable integer.
pub fn registry_instance_id(site_id: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in site_id.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h & 0x001f_ffff_ffff_ffff) as i64
}

fn resolve_dungeon_faction_id(sde: &SdeRegistry, dungeon_id: u32) -> i64 {
    if let Some(fid) = sde
        .dungeons
        .get(&dungeon_id)
        .and_then(|d| d.faction_id)
        .filter(|&fid| fid > 0)
    {
        return i64::from(fid);
    }
    match dungeon_id {
        2894 | 2900 | 2908 | 2911 | 9892 | 9909 => 500_002,
        2774 | 2789 | 2799 | 2805 | 9578 | 9736 => 500_003,
        2868 | 2879 | 2893 | 2903 | 9893 | 9911 => 500_004,
        10485 => 500_011,
        _ => 500_001,
    }
}

fn dungeon_instance_keyval(
    sys_id: SolarSystemId,
    did: u32,
    iid: i64,
    faction_id: i64,
) -> PyRep {
    PyRep::keyval([
        ("dungeonID", PyRep::Integer(i64::from(did))),
        ("instanceID", PyRep::Integer(iid)),
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
        ("factionID", PyRep::Integer(faction_id)),
    ])
}

fn instances_reply(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    by_dungeon: BTreeMap<u32, Vec<i64>>,
) -> PyRep {
    let mut list = Vec::new();
    for (did, mut ids) in by_dungeon {
        ids.sort_unstable();
        let faction_id = resolve_dungeon_faction_id(sde, did);
        for iid in ids {
            list.push(dungeon_instance_keyval(sys_id, did, iid, faction_id));
        }
    }
    PyRep::Dict(vec![(PyRep::Integer(i64::from(sys_id)), PyRep::List(list))])
}

const SHATTERED_DEBRIS_DUNGEON_ID: u32 = 3790;

fn is_shattered_debris_dungeon(sde: &SdeRegistry, did: u32) -> bool {
    did == SHATTERED_DEBRIS_DUNGEON_ID
        || sde
            .dungeons
            .get(&did)
            .is_some_and(|d| d.name.trim().eq_ignore_ascii_case("Shattered Debris Field"))
}

fn matches_shattered_debris_target(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    site_id: &str,
    site_iid: i64,
    target_iid: Option<i64>,
    target_did: Option<u32>,
) -> bool {
    if !target_did.is_none_or(|d| is_shattered_debris_dungeon(sde, d)) {
        return false;
    }
    let Some(req_iid) = target_iid else {
        return target_did.is_some();
    };
    if req_iid == site_iid
        || req_iid == registry_instance_id(site_id)
        || req_iid == deterministic_mining_instance_id(SHATTERED_DEBRIS_DUNGEON_ID, sys_id)
    {
        return true;
    }
    crate::services::mining_sites::find_dungeon_id(sde, "Shattered Debris Field")
        .is_some_and(|sde_did| req_iid == deterministic_mining_instance_id(sde_did, sys_id))
}

/// Returns `(has_any_shd_record, active_instance_id_opt)` for `SHD-<sys_id>` across
/// `PveExplorationRegistry` and `snap.cosmic_anomalies` (`#1542` shattered C1-C6 consistency).
fn shattered_debris_instance_in_state(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> (bool, Option<i64>) {
    let expected_id = format!("SHD-{sys_id}");
    let (reg_seen, reg_active_iid) = read_pve_exploration_reg(ctx, |reg| {
        let now = now_sec(reg);
        let mut seen = false;
        for s in reg.sites_by_system.get(&sys_id).into_iter().flatten() {
            if s.site_category == "ShatteredDebris" || s.site_id == expected_id {
                seen = true;
                if !s.cleared && !is_site_expired_in_reg(reg, s, now) {
                    return (true, Some(reg.exploration_site_id(s).as_i64()));
                }
            }
        }
        (seen, None)
    });
    if reg_active_iid.is_some() {
        return (true, reg_active_iid);
    }
    let now = ctx.now_unix();
    let (anom_seen, anom_active_iid) = ctx.db.with_snapshot(|snap| {
        let mut seen = false;
        for a in snap.cosmic_anomalies.get(&sys_id).into_iter().flatten() {
            if a.anomaly_id == expected_id {
                seen = true;
                if !a.cleared && !is_lifetime_expired(a.created_unix, a.lifetime_seconds, now) {
                    return (true, Some(registry_instance_id(&a.anomaly_id)));
                }
            }
        }
        (seen, None)
    });
    if anom_active_iid.is_some() {
        return (true, anom_active_iid);
    }
    (reg_seen || anom_seen, None)
}

fn anomaly_instances(ctx: &ServerContext, sys_id: SolarSystemId, kind: &str) -> BTreeMap<u32, Vec<i64>> {
    let mut out: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        for a in snap.cosmic_anomalies.get(&sys_id).into_iter().flatten() {
            if a.anomaly_type != kind
                || a.cleared
                || is_lifetime_expired(a.created_unix, a.lifetime_seconds, now)
            {
                continue;
            }
            let (did, iid) = parse_dng_site_id(&a.anomaly_id)
                .unwrap_or_else(|| (0, registry_instance_id(&a.anomaly_id)));
            out.entry(did).or_default().push(iid);
        }
    });
    if kind == "OreAnomaly" {
        if let (_, Some(shd_iid)) = shattered_debris_instance_in_state(ctx, sys_id) {
            if !out
                .iter()
                .any(|(&did, ids)| is_shattered_debris_dungeon(&ctx.sde, did) && !ids.is_empty())
            {
                let entry = out.entry(SHATTERED_DEBRIS_DUNGEON_ID).or_default();
                if entry.is_empty() {
                    entry.push(shd_iid);
                }
            }
        }
    }
    out
}

fn is_site_scanned_by_character(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    site_id: &str,
) -> bool {
    ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures
            .get(&sys_id)
            .into_iter()
            .flatten()
            .any(|sig| {
                sig.signature_id == site_id
                    && !sig.collapsed
                    && ctx.effective_signature_signal_strength(char_id, sys_id, sig) >= 1.0
            })
    })
}

fn registry_instances(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    probe_required: bool,
) -> BTreeMap<u32, Vec<i64>> {
    read_pve_exploration_reg(ctx, |reg| {
        let now = now_sec(reg);
        let mut out: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
        for s in reg.sites_by_system.get(&sys_id).into_iter().flatten() {
            if s.probe_required == probe_required
                && !s.cleared
                && !is_site_expired_in_reg(reg, s, now)
            {
                out.entry(s.dungeon_id)
                    .or_default()
                    .push(reg.exploration_site_id(s).as_i64());
            }
        }
        out
    })
}

/// Reads persisted combat anomaly instances for `sys_id` read-only (`PVE-081`: no duplicate
/// unseeded predictor; unseeded systems expose only materialized/seasonal anomalies).
fn combat_anomaly_instances_readonly(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    include_seasonal: bool,
) -> BTreeMap<u32, Vec<i64>> {
    let mut by_dungeon = registry_instances(ctx, sys_id, false);
    if include_seasonal {
        for (did, iids) in
            crate::services::pve_special_sites_combat::active_seasonal_anomaly_instances_readonly(
                ctx, sys_id,
            )
        {
            by_dungeon.entry(did).or_default().extend(iids);
        }
    }
    by_dungeon
}

fn deterministic_mining_instance_id(did: u32, sys_id: SolarSystemId) -> i64 {
    registry_instance_id(&format!("DNG-{did}-{sys_id}"))
}

fn is_system_mining_seeded(snap: &eve_db::WorldStateSnapshot, sys_id: SolarSystemId) -> bool {
    snap.cosmic_anomalies
        .get(&sys_id)
        .is_some_and(|list| list.iter().any(|a| a.anomaly_type == "OreAnomaly"))
        || snap.cosmic_signatures.get(&sys_id).is_some_and(|list| {
            list.iter()
                .any(|s| matches!(s.sig_group.as_str(), "OreAnomaly" | "Ore" | "Gas"))
        })
}

fn system_wormhole_class_opt(sde: &SdeRegistry, sys: &eve_sde::SolarSystem) -> Option<u8> {
    sys.wormhole_class_id
        .or_else(|| {
            sde.constellations
                .get(&sys.constellation_id)
                .and_then(|c| c.wormhole_class_id)
        })
        .or_else(|| {
            sde.regions
                .get(&sys.region_id)
                .and_then(|r| r.wormhole_class_id)
        })
        .map(|c| c as u8)
}

fn is_wormhole_mining_system(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    sys: &eve_sde::SolarSystem,
) -> (bool, Option<u8>) {
    let wh_class_opt = system_wormhole_class_opt(sde, sys);
    let is_wh = is_wormhole_system(sde, sys_id);
    (is_wh, wh_class_opt)
}

/// Returns deterministic ore anomaly dungeon IDs guaranteed by `seed_system_mining_sites_from_sde`
/// in `sys_id` (known-space cosmic ore, Pochven ore, C1-C4 WH ore, and `Shattered Debris Field`
/// in shattered WHs; excludes random C5/C6 4-of-10 pools so unseeded reads stay accurate).
fn deterministic_unseeded_ore_anomaly_dungeons(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
) -> Vec<u32> {
    use crate::services::mining_sites::{
        resolve_wormhole_ore_site_with_dungeon, wormhole_ore_sites_for_class, SiteKind,
        WORMHOLE_ORE_SITES,
    };
    let Some(sys) = sde.solar_systems.get(&sys_id) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for def in COSMIC_ORE_SITES
        .iter()
        .filter(|d| d.kind == SiteKind::Anomaly && d.band.matches_system(sys))
    {
        if let Ok(site) = resolve_ore_site(sde, def) {
            if site.asteroids.iter().all(|a| sde.types.contains_key(&a.type_id)) {
                out.push(site.dungeon_id);
            }
        }
    }
    if sys.region_id == 10_000_070 {
        const POCHVEN_SPECIAL_ORE_DUNGEONS: [u32; 5] = [8987, 8988, 8989, 8990, 8991];
        let primary_did =
            POCHVEN_SPECIAL_ORE_DUNGEONS[(sys_id as usize) % POCHVEN_SPECIAL_ORE_DUNGEONS.len()];
        for did in [primary_did, 8974] {
            if sde.dungeons.contains_key(&did)
                && sde.dungeon_asteroids.get(&did).is_some_and(|v| {
                    !v.is_empty() && v.iter().all(|e| sde.types.contains_key(&e.type_id))
                })
            {
                out.push(did);
            }
        }
    }
    let (is_wh, wh_class_opt) = is_wormhole_mining_system(sde, sys_id, sys);
    if is_wh {
        let wh_c = wh_class_opt.unwrap_or(3);
        if matches!(wh_c, 13..=18) {
            return out;
        }
        let is_shattered = wh_c == 12
            || sde
                .celestials_in_system_slice(sys_id)
                .iter()
                .any(|c| c.type_id == 30889);
        let wh_candidates: Vec<_> = if (1..=6).contains(&wh_c) && is_shattered {
            let lo = wh_c.saturating_sub(1).max(1);
            let hi = (wh_c + 1).min(6);
            WORMHOLE_ORE_SITES
                .iter()
                .filter(|d| {
                    (d.wh_class_min <= hi && d.wh_class_max >= lo)
                        || d.dungeon_name == "Shattered Debris Field"
                })
                .collect()
        } else {
            wormhole_ore_sites_for_class(wh_c)
        };
        let deterministic_candidates: Vec<_> = if wh_candidates.len() <= 4 {
            wh_candidates
        } else if is_shattered {
            wh_candidates
                .into_iter()
                .filter(|d| d.dungeon_name == "Shattered Debris Field")
                .collect()
        } else {
            Vec::new()
        };
        for def in deterministic_candidates {
            if let Ok((wh_did, _)) = resolve_wormhole_ore_site_with_dungeon(sde, def) {
                out.push(wh_did);
            }
        }
    }
    out
}

fn unseeded_ice_belt_dungeon_for_system(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> Option<u32> {
    ice_belt_dungeon_for_system(ctx, sys_id)
}

/// Reads SDE ore anomaly instances for `sys_id` strictly read-only without mutating DB state.
fn ore_anomaly_instances_readonly(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> BTreeMap<u32, Vec<i64>> {
    let already_seeded = ctx
        .db
        .with_snapshot(|snap| is_system_mining_seeded(snap, sys_id));
    if already_seeded {
        return anomaly_instances(ctx, sys_id, "OreAnomaly");
    }
    let (has_shd, active_shd_iid) = shattered_debris_instance_in_state(ctx, sys_id);
    let mut out: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
    for did in deterministic_unseeded_ore_anomaly_dungeons(&ctx.sde, sys_id) {
        if has_shd && is_shattered_debris_dungeon(&ctx.sde, did) {
            continue;
        }
        out.entry(did)
            .or_default()
            .push(deterministic_mining_instance_id(did, sys_id));
    }
    if let Some(iid) = active_shd_iid {
        out.retain(|&did, _| !is_shattered_debris_dungeon(&ctx.sde, did));
        out.entry(SHATTERED_DEBRIS_DUNGEON_ID)
            .or_default()
            .push(iid);
    }
    out
}

/// Reads ice-belt instances for `sys_id` strictly read-only without mutating DB state.
fn ice_belt_instances_readonly(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> BTreeMap<u32, Vec<i64>> {
    let has_any_ice_row = ctx.db.with_snapshot(|snap| {
        snap.cosmic_anomalies
            .get(&sys_id)
            .is_some_and(|list| list.iter().any(|a| a.anomaly_type == ICE_BELT_ANOMALY_TYPE))
    });
    if has_any_ice_row {
        return anomaly_instances(ctx, sys_id, ICE_BELT_ANOMALY_TYPE);
    }
    let mut out: BTreeMap<u32, Vec<i64>> = BTreeMap::new();
    if let Some(did) = unseeded_ice_belt_dungeon_for_system(ctx, sys_id) {
        out.entry(did)
            .or_default()
            .push(deterministic_mining_instance_id(did, sys_id));
    }
    out
}

/// Returns `true` if `(target_iid, target_did)` matches an unseeded mining/gas signature
/// (which should fail with `SignatureNotScanned` without mutating DB state).
fn is_unscanned_mining_signature(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    target_iid: Option<i64>,
    target_did: Option<u32>,
    mining_seeded: bool,
) -> bool {
    if mining_seeded || target_iid.is_some() {
        return false;
    }
    let Some(did) = target_did else {
        return false;
    };
    let Some(sys) = ctx.sde.solar_systems.get(&sys_id) else {
        return false;
    };
    use crate::services::mining_sites::{
        resolve_wormhole_gas_site, SiteKind, WORMHOLE_GAS_SITES,
    };
    let region = crate::services::mining_sites::region_name(&ctx.sde, sys_id);
    let (is_wh, _) = is_wormhole_mining_system(&ctx.sde, sys_id, sys);
    COSMIC_ORE_SITES
        .iter()
        .filter(|d| d.kind == SiteKind::Signature && d.band.matches_system(sys))
        .filter_map(|d| resolve_ore_site(&ctx.sde, d).ok())
        .any(|s| s.dungeon_id == did)
        || GAS_SITES
            .iter()
            .find(|d| {
                d.band.matches_system(sys)
                    && region.is_some_and(|r| d.region_names.contains(&r))
            })
            .and_then(|d| resolve_gas_site(&ctx.sde, d).ok())
            .is_some_and(|s| s.dungeon_id == did)
        || (is_wh
            && WORMHOLE_GAS_SITES
                .first()
                .and_then(|wh_def| resolve_wormhole_gas_site(&ctx.sde, wh_def).ok())
                .is_some_and(|(wh_gas_did, _)| wh_gas_did == did))
}

/// Validates ship-level warpability constraints (pre-warp checks, active warp, movement/tackle/cloak
/// locks, and minimum 150 km warp capacitor) before lazy site seeding can mutate the database.
async fn validate_pre_agency_warp(
    ctx: &ServerContext,
    sys_handle: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    sys_id: SolarSystemId,
    pre_ball: &eve_destiny::Ball,
) -> Result<(), BridgeRpcError> {
    crate::services::nav_warp_interdiction::validate_pre_warp_common(
        ctx, char_id, ship_id, sys_id, sys_handle,
    )
    .await?;
    crate::services::nav_warp_interdiction::ensure_not_in_active_warp(&pre_ball.mode)?;
    crate::services::space_destiny::sync_ship_cloak_and_mjfg_from_fitting(
        ctx, char_id, sys_id, ship_id,
    )
    .await;
    ctx.validate_ship_movement(
        char_id,
        ship_id,
        crate::services::space_nav_movement_guard::MovementIntent::AgencyWarp { sys_id },
    )
    .await?;

    let (base_warp_cap_need, sde_max_cap) = ctx
        .sde
        .types
        .get(&pre_ball.type_id)
        .map(|t| {
            let wcn = t.default_attributes.get(&153).copied().unwrap_or(1.24e-6);
            let cap = t.default_attributes.get(&482).copied().unwrap_or(250.0);
            (wcn, cap)
        })
        .unwrap_or((1.24e-6, 250.0));
    let wdo_lvl = ctx.db.with_snapshot(|snap| {
        snap.skills
            .get(&char_id)
            .and_then(|m| m.get(&3455))
            .map(|s| s.level.min(5))
            .unwrap_or(0)
    });
    let eff_warp_cap_need = base_warp_cap_need * (1.0 - 0.10 * (wdo_lvl as f64));
    let cap_per_m = (eff_warp_cap_need * pre_ball.mass) / 149_597_870_700.0;
    if cap_per_m > 0.0 {
        if let Ok(Some(mut cs)) = sys_handle.get_combat_state(ship_id).await {
            if (cs.max_capacitor - 250.0).abs() < 1e-6
                && (cs.capacitor - 250.0).abs() < 1e-6
                && sde_max_cap > 250.0
            {
                cs.capacitor = sde_max_cap;
            }
            if (cs.capacitor / cap_per_m) < 150_000.0 {
                return Err(BridgeRpcError::not_enough_capacitor(
                    Some(ship_id),
                    "warp_150km",
                    150_000.0 * cap_per_m,
                    cs.capacitor,
                    format!(
                        "Insufficient capacitor ({:.3} GJ) to initiate minimum 150 km warp",
                        cs.capacitor
                    ),
                ));
            }
        }
    }
    Ok(())
}

/// Resolves an already-populated content warp target read-only.
/// Returns `(resolved_pos, unscanned_blocked, mining_seeded)`.
fn resolve_warp_target_readonly(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: SolarSystemId,
    target_iid: Option<i64>,
    target_did: Option<u32>,
) -> (Option<glam::DVec3>, bool, bool) {
    let mut unscanned_blocked = false;
    let mut resolved_pos = read_pve_exploration_reg(ctx, |reg| {
        let now = now_sec(reg);
        for s in reg.sites_by_system.get(&sys_id).into_iter().flatten() {
            if s.cleared || is_site_expired_in_reg(reg, s, now) {
                continue;
            }
            let iid = reg.exploration_site_id(s).as_i64();
            let is_shd_site = s.site_category == "ShatteredDebris"
                || (is_shattered_debris_dungeon(&ctx.sde, s.dungeon_id)
                    && s.site_id.starts_with("SHD-"));
            let matches_shd_alias = is_shd_site
                && matches_shattered_debris_target(
                    &ctx.sde,
                    sys_id,
                    &s.site_id,
                    iid,
                    target_iid,
                    target_did,
                );
            if Some(iid) == target_iid
                || matches_shd_alias
                || (target_iid.is_none() && Some(s.dungeon_id) == target_did)
            {
                if s.probe_required
                    && !is_site_scanned_by_character(ctx, char_id, sys_id, &s.site_id)
                {
                    unscanned_blocked = true;
                    return None;
                }
                return Some(glam::DVec3::from_array(s.position));
            }
        }
        None
    });
    if unscanned_blocked {
        return (None, true, false);
    }
    let mut mining_seeded = false;
    if resolved_pos.is_none() {
        resolved_pos = ctx.db.with_snapshot(|snap| {
            mining_seeded = is_system_mining_seeded(snap, sys_id);
            for a in snap.cosmic_anomalies.get(&sys_id).into_iter().flatten() {
                if a.cleared {
                    continue;
                }
                if let Some((did, iid)) = parse_dng_site_id(&a.anomaly_id) {
                    let is_docked_mining =
                        matches!(a.anomaly_type.as_str(), "OreAnomaly" | ICE_BELT_ANOMALY_TYPE);
                    let matches_synthetic_iid = is_docked_mining
                        && target_iid == Some(deterministic_mining_instance_id(did, sys_id))
                        && (target_did.is_none() || target_did == Some(did));
                    if Some(iid) == target_iid
                        || matches_synthetic_iid
                        || (target_iid.is_none() && Some(did) == target_did)
                    {
                        return Some(glam::DVec3::from_array(a.position));
                    }
                } else if a.anomaly_id.starts_with("SHD-") {
                    let shd_iid = registry_instance_id(&a.anomaly_id);
                    if matches_shattered_debris_target(
                        &ctx.sde,
                        sys_id,
                        &a.anomaly_id,
                        shd_iid,
                        target_iid,
                        target_did,
                    ) {
                        return Some(glam::DVec3::from_array(a.position));
                    }
                }
            }
            for s in snap.cosmic_signatures.get(&sys_id).into_iter().flatten() {
                if s.collapsed
                    || snap.cosmic_anomalies.get(&sys_id).is_some_and(|anoms| {
                        anoms
                            .iter()
                            .any(|a| a.cleared && a.anomaly_id == s.signature_id)
                    })
                {
                    continue;
                }
                if let Some((did, iid)) = parse_dng_site_id(&s.signature_id) {
                    if Some(iid) == target_iid || (target_iid.is_none() && Some(did) == target_did) {
                        if ctx.effective_signature_signal_strength(char_id, sys_id, s) < 1.0 {
                            unscanned_blocked = true;
                            return None;
                        }
                        return Some(glam::DVec3::from_array(s.position));
                    }
                }
            }
            None
        });
    }
    (resolved_pos, unscanned_blocked, mining_seeded)
}

// DERIVED: V24 client SDE `dungeons.fsdbinary` stores numeric `archetypeID` on each dungeon but does not
// ship the server-side `dungeon.archetypes` table; map SDE `archetypeID`s to editor labels.
fn canonical_archetype_name(aid: u32, sample_dungeon_name: Option<&str>) -> String {
    match aid {
        0 => "Test / Event Dungeon".into(),
        1 => "Constellation Gate / Landmark".into(),
        2 => "Monument / Outpost".into(),
        3 => "Deadspace Complex".into(),
        4 => "Escalation Dungeon".into(),
        5 => "Exploration Site".into(),
        6 => "Unrated Outpost / Scout Site".into(),
        8 => "DED Rated Complex".into(),
        12 => "Capital Security Facility".into(),
        14 => "Penal / Retention Complex".into(),
        16 => "Troop Camp / Complex".into(),
        19 => "Trigger Test Dungeon".into(),
        20 => "Agent Mission Dungeon".into(),
        21 => "Faction Stronghold".into(),
        22 => "Agent Site".into(),
        24 => "Military / Merchant Depot".into(),
        25 => "Triglavian Spawner".into(),
        26 => "Contested Mining / Compound".into(),
        27 => "Ore Anomaly / Gravimetric Deposit".into(),
        28 => "Ice Belt".into(),
        29 => "Booster Gas Distribution Base".into(),
        30 => "Gas Cloud Nebula".into(),
        31 => "Storyline Mission Dungeon".into(),
        32 => "Faction Warfare Complex".into(),
        33 => "Faction Warfare Novice Complex".into(),
        34 => "Faction Warfare Small Complex".into(),
        35 => "Faction Warfare Medium Complex".into(),
        36 => "Faction Warfare Large / Open Complex".into(),
        37 => "Proving Ground Arena".into(),
        38 => "Wormhole".into(),
        39 => "Covert Research Facility (Ghost Site)".into(),
        43 => "Combat Anomaly".into(),
        44 => "Relic Site".into(),
        45 => "Data Site".into(),
        46 => "Empire Border Encampment".into(),
        47 => "Resource Wars Mining Expedition".into(),
        48 => "Reconnaissance / Research Outpost".into(),
        49 => "Sleeper / Wormhole Anomaly".into(),
        50 => "Station Harbor / Event Site".into(),
        51 => "Abyssal Deadspace".into(),
        60..=63 => format!("Sansha Incursion Site ({aid})"),
        64 => "Drifter Hive / Conflux".into(),
        65 => "Triglavian Conduit".into(),
        66 => "Encounter Surveillance System".into(),
        67 => "Faction Warfare Supply Depot / Rendezvous".into(),
        68 => "Faction Warfare Battlefield".into(),
        70 => "Homefront Operation".into(),
        71 => "NPE Anomaly Training Site".into(),
        72 => "Pirate Laundering Facility".into(),
        73 => "Counter-Insurgency Outpost".into(),
        74 => "Pirate Insurgency Ice Refinery Heist".into(),
        75..=78 => format!("Pirate Insurgency Outpost Raid ({aid})"),
        79 => "Pirate Insurgency Mining Ambush".into(),
        80 => "Roaming Mercenary / Drifter Muster".into(),
        81 => "Bulwark / Phased Field Mining Site".into(),
        _ => sample_dungeon_name
            .map(|s| format!("Archetype {aid} ({s})"))
            .unwrap_or_else(|| format!("Archetype {aid}")),
    }
}

fn reachable_solar_systems_within_jumps(
    sde: &SdeRegistry,
    start_sys_id: SolarSystemId,
    max_jumps: usize,
) -> Vec<SolarSystemId> {
    let mut adj: HashMap<SolarSystemId, Vec<SolarSystemId>> = HashMap::new();
    for j in sde.jumps.values() {
        adj.entry(j.from_solar_system_id)
            .or_default()
            .push(j.to_solar_system_id);
    }
    let mut visited: BTreeMap<SolarSystemId, usize> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::new();
    visited.insert(start_sys_id, 0);
    queue.push_back((start_sys_id, 0usize));
    while let Some((curr, dist)) = queue.pop_front() {
        if dist >= max_jumps {
            continue;
        }
        if let Some(neighbors) = adj.get(&curr) {
            for &nbr in neighbors {
                if !visited.contains_key(&nbr) {
                    visited.insert(nbr, dist + 1);
                    queue.push_back((nbr, dist + 1));
                }
            }
        }
    }
    visited.into_keys().collect()
}

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("dungeon", "DEGetArchetypes") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "dungeon.DEGetArchetypes",
                    "dungeon.DEGetArchetypes requires GM/Content role",
                )));
            }
            let mut by_aid: BTreeMap<u32, (u32, &str)> = BTreeMap::new();
            for d in ctx.sde.dungeons.values() {
                if let Some(aid) = d.archetype_id {
                    by_aid
                        .entry(aid)
                        .and_modify(|(min_id, name)| {
                            if d.dungeon_id < *min_id {
                                *min_id = d.dungeon_id;
                                *name = d.name.as_str();
                            }
                        })
                        .or_insert((d.dungeon_id, d.name.as_str()));
                }
            }
            let rows: Vec<Vec<PyRep>> = by_aid
                .into_iter()
                .map(|(aid, (_, sample))| {
                    vec![
                        PyRep::Integer(aid as i64),
                        PyRep::String(canonical_archetype_name(aid, Some(sample))),
                    ]
                })
                .collect();
            return Some(Ok(PyRep::rowset(vec!["archetypeID", "archetypeName"], rows)));
        }

        ("dungeon", "DEGetDungeons") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "dungeon.DEGetDungeons",
                    "dungeon.DEGetDungeons requires GM/Content role",
                )));
            }
            let req_dungeon_id = kwargs
                .get("dungeonID")
                .or_else(|| kwargs.get("dungeonVID"))
                .and_then(|v| v.as_i64())
                .or_else(|| args.first().and_then(|a| a.as_i64()));
            let req_archetype_id = kwargs
                .get("archetypeID")
                .and_then(|v| v.as_i64())
                .map(|v| v as u32);
            let req_faction_id = kwargs
                .get("factionID")
                .and_then(|v| v.as_i64())
                .map(|v| v as u32);

            let mut dungeons: Vec<_> = ctx
                .sde
                .dungeons
                .values()
                .filter(|d| {
                    if let Some(did) = req_dungeon_id {
                        if d.dungeon_id as i64 != did {
                            return false;
                        }
                    }
                    if let Some(aid) = req_archetype_id {
                        if d.archetype_id != Some(aid) {
                            return false;
                        }
                    }
                    if let Some(fid) = req_faction_id {
                        if d.faction_id != Some(fid) {
                            return false;
                        }
                    }
                    true
                })
                .take(128)
                .collect();
            dungeons.sort_by_key(|d| d.dungeon_id);

            let rows: Vec<Vec<PyRep>> = dungeons
                .into_iter()
                .map(|d| {
                    vec![
                        PyRep::Integer(d.dungeon_id as i64),
                        PyRep::String(d.name.clone()),
                        PyRep::Integer(1), // dungeonStatus: 1 = RELEASE
                        ctx.sde
                            .dungeon_name_id(d.dungeon_id)
                            .map_or(PyRep::None, |id| PyRep::Integer(i64::from(id))),
                        PyRep::Integer(d.faction_id.unwrap_or(0) as i64),
                        PyRep::Integer(d.archetype_id.unwrap_or(0) as i64),
                    ]
                })
                .collect();
            return Some(Ok(PyRep::rowset(
                vec![
                    "dungeonID",
                    "dungeonName",
                    "dungeonStatus",
                    "dungeonNameID",
                    "factionID",
                    "archetypeID",
                ],
                rows,
            )));
        }

        ("dungeon", "DEGetFactions") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "dungeon.DEGetFactions",
                    "dungeon.DEGetFactions requires GM/Content role",
                )));
            }
            let mut factions: Vec<_> = ctx.sde.factions.values().collect();
            factions.sort_by_key(|f| f.faction_id);
            let rows: Vec<Vec<PyRep>> = factions
                .into_iter()
                .map(|f| {
                    vec![
                        PyRep::Integer(f.faction_id as i64),
                        PyRep::String(f.name.clone()),
                    ]
                })
                .collect();
            return Some(Ok(PyRep::rowset(vec!["factionID", "factionName"], rows)));
        }

        ("dungeon", "DEGetRoomObjectPaletteData") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "dungeon.DEGetRoomObjectPaletteData",
                    "dungeon.DEGetRoomObjectPaletteData requires GM/Content role",
                )));
            }
            // Populate object palette dynamically across all SDE dungeon-placeable categories:
            // celestials/gates/beacons/LCOs, asteroids/ice/gas clouds, deployables, structures, and NPC entities.
            let mut dungeon_tids: BTreeSet<u32> = BTreeSet::new();
            for list in ctx.sde.dungeon_asteroids.values() {
                for entry in list {
                    dungeon_tids.insert(entry.type_id);
                }
            }
            for list in ctx.sde.dungeon_gas_types.values() {
                for &tid in list {
                    dungeon_tids.insert(tid);
                }
            }
            for grp in ctx.sde.npc_spawn_groups.values() {
                if let Some(&tid) = grp.npc_type_ids.first() {
                    dungeon_tids.insert(tid);
                }
            }
            let mut palette_types: Vec<(u32, &str)> = ctx
                .sde
                .types
                .values()
                .filter(|t| {
                    matches!(t.group_id, 10 | 310 | 311 | 366 | 417 | 473 | 711)
                        || dungeon_tids.contains(&t.type_id)
                        || (matches!(t.category_id, 22 | 23 | 25 | 65) && t.published)
                })
                .map(|t| (t.type_id, t.name.as_str()))
                .collect();
            palette_types.sort_by_key(|(tid, _)| *tid);
            let list: Vec<PyRep> = palette_types
                .into_iter()
                .map(|(tid, name)| {
                    PyRep::Tuple(vec![
                        PyRep::Integer(tid as i64),
                        PyRep::String(name.to_string()),
                    ])
                })
                .collect();
            return Some(Ok(PyRep::List(list)));
        }

        ("dungeon", "DEGetRooms") => {
            let _ = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "dungeon.DEGetRooms",
                    "dungeon.DEGetRooms requires GM/Content role",
                )));
            }
            let Some(dungeon_id) = kwargs
                .get("dungeonID")
                .or_else(|| kwargs.get("dungeonVID"))
                .and_then(|v| v.as_i64())
                .or_else(|| args.first().and_then(|a| a.as_i64()))
                .filter(|&id| id > 0)
            else {
                return Some(Err(BridgeRpcError::user_error("DungeonIDRequired")));
            };
            let Some(d) = u32::try_from(dungeon_id)
                .ok()
                .and_then(|did| ctx.sde.dungeons.get(&did))
            else {
                return Some(Err(BridgeRpcError::user_error("DungeonNotFound")));
            };
            let rooms = resolve_dungeon_rooms_readonly(ctx, d);
            let rows: Vec<Vec<PyRep>> = rooms
                .into_iter()
                .map(|r| {
                    vec![
                        PyRep::Integer(r.room_id),
                        PyRep::String(r.room_name),
                        PyRep::Integer(r.dungeon_id),
                    ]
                })
                .collect();
            return Some(Ok(PyRep::rowset(vec!["roomID", "roomName", "dungeonID"], rows)));
        }

        (
            "dungeon",
            "EditRoom"
            | "SaveRoom"
            | "DeleteGroup"
            | "GetDunObjects"
            | "DropIntoDungeonRoom"
            | "SetObjectPosition"
            | "SetObjectRotation"
            | "SetObjectRadius"
            | "SetObjectQuantity"
            | "GetObjectPosition"
            | "GetObjectRotation"
            | "GetObjectRadius"
            | "GetObjectQuantity"
            | "IsObjectLocked"
            | "DeleteSelected"
            | "DeleteGroupObjects"
            | "SaveAllChanges"
            | "ResetDungeon",
        )
        // parity: rpc:keeper.GotoRoom
        // parity: rpc:keeper.PlayDungeon
        | (
            "keeper",
            "Bind"
            | "EditDungeon"
            | "EditRoom"
            | "PlayDungeon"
            | "GotoRoom"
            | "GetCurrentlyEditedRoomID"
            | "GetCurrentRoomID"
            | "GetEditingDungeonID"
            | "GetEditingRoomID"
            | "GetDunObjects"
            | "ObjectSelection"
            | "Reset"
            | "ResetDungeon",
        ) => {
            return Some(handle_gm_dungeon_editor_op(ctx, session, method, args, kwargs).await);
        }

        ("keeper", "GetCurrentDungeonForCharacter") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let abyssal_dungeon =
                crate::services::pve_special_sites_abyssal::read_abyssal_state(ctx, |st| {
                    let p = st.pockets.get(&char_id)?;
                    if p.completed || p.collapsed_destroyed {
                        return None;
                    }
                    let room_idx = (p.current_room.saturating_sub(1) as usize).min(2);
                    let r = &p.rooms[room_idx];
                    let room_id = ctx
                        .sde
                        .dungeon_asteroids
                        .get(&r.dungeon_id)
                        .and_then(|rows| rows.first().map(|e| e.room_id))
                        .unwrap_or(
                            r.dungeon_id
                                .saturating_mul(100)
                                .saturating_add(u32::from(p.current_room)),
                        );
                    Some((r.dungeon_id, room_id, p.pocket_id, r.dungeon_name.clone()))
                });
            let active_dungeon = abyssal_dungeon.or_else(|| {
                crate::services::operations_manager::active_operation_dungeon_for_character(
                    ctx, char_id,
                )
            });
            let rep = match active_dungeon {
                Some((dungeon_id, room_id, instance_id, dname)) => PyRep::Tuple(vec![
                    PyRep::Integer(dungeon_id as i64),
                    PyRep::Integer(room_id as i64),
                    PyRep::Integer(instance_id),
                    PyRep::keyval([
                        ("dungeonID", PyRep::Integer(dungeon_id as i64)),
                        ("dungeonName", PyRep::String(dname)),
                        ("roomID", PyRep::Integer(room_id as i64)),
                        ("instanceID", PyRep::Integer(instance_id)),
                    ]),
                ]),
                None => PyRep::None,
            };
            return Some(Ok(rep));
        }

        ("keeper", "GetLevelEditor") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError::insufficient_role(
                    eve_machonet::service_roles::ROLE_GM_MASK,
                    session.role,
                    "keeper.GetLevelEditor",
                    "keeper.GetLevelEditor requires GM role",
                )));
            }
            let target_oid = session.solar_system_id.map(i64::from).unwrap_or(char_id);
            let bound_id = match ctx.bind_object(session, "keeper", target_oid) {
                Ok(id) => id,
                Err(e) => return Some(Err(e)),
            };
            return Some(Ok(PyRep::keyval([
                ("boundOID", PyRep::Integer(bound_id as i64)),
                ("isEditorActive", PyRep::Bool(true)),
                ("sessionID", PyRep::Integer(session.session_id as i64)),
            ])));
        }

        ("keeper", "GetOperationSpawnpointSolarSystem") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_char_id = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| id >= 90_000_000)
                .unwrap_or(char_id);
            if target_char_id != char_id && !session.has_gm_role() {
                return Some(Err(BridgeRpcError {
                    code: "UserError".into(),
                    message: "cannot query another character".into(),
                    client_error: None,
                }));
            }
            let operation_id = if args.len() >= 2 {
                args.get(1).and_then(|a| a.as_i64())
            } else {
                args.first()
                    .and_then(|a| a.as_i64())
                    .filter(|&id| id > 0 && id < i64::from(SOLAR_SYSTEM_ID_MIN))
            };
            let sys_opt =
                crate::services::operations_manager::resolve_operation_spawnpoint_solar_system(
                    ctx,
                    target_char_id,
                    operation_id,
                );
            return Some(Ok(sys_opt
                .map(|s| PyRep::Integer(s as i64))
                .unwrap_or(PyRep::None)));
        }

        ("keeper", "IsOperationSite") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_id = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| session.solar_system_id.map(i64::from))
                .unwrap_or(0);
            let is_op = crate::services::operations_manager::is_operation_site_or_system(
                ctx, char_id, target_id,
            );
            return Some(Ok(PyRep::Bool(is_op)));
        }

        _ => {}
    }
    // parity: feat:pve.agency-content
    // parity: rpc:custom_agency_provider.get_content_data
    if service == "custom_agency_provider" && method == "get_content_data" {
        let (_, char_id) = match ServerContext::require_character(session) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let Some(sys_id) = session.solar_system_id else {
            return Some(Err(BridgeRpcError {
                code: "UnknownSolarSystem".into(),
                message: "custom_agency_provider.get_content_data requires a session solar system".into(),
                client_error: None,
            }));
        };
        let Some(sys_info) = ctx.sde.solar_systems.get(&sys_id) else {
            return Some(Err(BridgeRpcError {
                code: "UnknownSolarSystem".into(),
                message: format!("Unknown solar system {sys_id}"),
                client_error: None,
            }));
        };
        let mut content_pieces = Vec::new();
        let sec = sys_info.security_status;
        let anomalies = registry_instances(ctx, sys_id, false);
        for (did, instances) in anomalies {
            for iid in instances {
                content_pieces.push(PyRep::keyval([
                    ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                    ("contentType", PyRep::String("combatAnomaly".into())),
                    ("content_type", PyRep::Integer(1)),
                    ("dungeonID", PyRep::Integer(i64::from(did))),
                    ("instanceID", PyRep::Integer(iid)),
                    ("security", PyRep::Real(sec)),
                    ("jumps", PyRep::Integer(0)),
                ]));
            }
        }
        // Only expose `probe_required` cosmic signatures that `char_id` has already scanned to 100% (`#520`).
        let scanned_sigs: Vec<(u32, i64)> = read_pve_exploration_reg(ctx, |reg| {
            let now = now_sec(reg);
            reg.sites_by_system
                .get(&sys_id)
                .into_iter()
                .flatten()
                .filter(|s| {
                    s.probe_required
                        && !s.cleared
                        && !is_site_expired_in_reg(reg, s, now)
                        && is_site_scanned_by_character(ctx, char_id, sys_id, &s.site_id)
                })
                .map(|s| (s.dungeon_id, reg.exploration_site_id(s).as_i64()))
                .collect()
        });
        for (did, iid) in scanned_sigs {
            content_pieces.push(PyRep::keyval([
                ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                ("contentType", PyRep::String("signature".into())),
                ("content_type", PyRep::Integer(2)),
                ("dungeonID", PyRep::Integer(i64::from(did))),
                ("instanceID", PyRep::Integer(iid)),
                ("security", PyRep::Real(sec)),
                ("jumps", PyRep::Integer(0)),
            ]));
        }
        return Some(Ok(PyRep::List(content_pieces)));
    }

    // parity: rpc:custom_agency_provider.warp_to_content
    if service == "custom_agency_provider" && method == "warp_to_content" {
        let (_, char_id) = match ServerContext::require_character(session) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let Some(sys_id) = session.solar_system_id else {
            return Some(Err(BridgeRpcError {
                code: "UnknownSolarSystem".into(),
                message: "custom_agency_provider.warp_to_content requires a session solar system".into(),
                client_error: None,
            }));
        };
        if session.station_id.is_some() || session.structure_id.is_some() {
            return Some(Err(BridgeRpcError {
                code: "NotInSpace".into(),
                message: "Cannot warp while docked in station or structure".into(),
                client_error: None,
            }));
        }
        let Some(ship_id) = session.ship_id else {
            return Some(Err(BridgeRpcError {
                code: "NoActiveShip".into(),
                message: "Session has no active ship".into(),
                client_error: None,
            }));
        };
        if let Err(e) = crate::services::structure_control_ops::reject_if_controlling_structure(ctx, ship_id, "warp to content") {
            return Some(Err(e));
        }

        // Extract content identifier from argument (no client raw coordinates or arbitrary celestials accepted)
        let (target_iid, target_did) = match args.first() {
            Some(PyRep::Integer(id)) => (Some(*id), None),
            Some(rep) if matches!(rep, PyRep::Dict(_) | PyRep::KeyVal { .. }) => {
                let iid = rep.dict_get("instanceID").and_then(|v| v.as_i64());
                let did = rep
                    .dict_get("dungeonID")
                    .and_then(|v| v.as_i64())
                    .and_then(|d| u32::try_from(d).ok());
                (iid, did)
            }
            _ => {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "custom_agency_provider.warp_to_content requires contentPiece or contentID".into(),
                    client_error: None,
                }));
            }
        };

        let (mut resolved_pos, unscanned_blocked, mining_seeded) =
            resolve_warp_target_readonly(ctx, char_id, sys_id, target_iid, target_did);
        if unscanned_blocked {
            return Some(Err(BridgeRpcError {
                code: "SignatureNotScanned".into(),
                message: "Cosmic signature must be probe-scanned to 100% before warping".into(),
                client_error: None,
            }));
        }

        let mut deterministic_cold_mining_match = false;
        if resolved_pos.is_none() {
            if is_unscanned_mining_signature(ctx, sys_id, target_iid, target_did, mining_seeded) {
                return Some(Err(BridgeRpcError {
                    code: "SignatureNotScanned".into(),
                    message: "Cosmic signature must be probe-scanned to 100% before warping".into(),
                    client_error: None,
                }));
            }
            let has_any_ice_row = ctx.db.with_snapshot(|snap| {
                snap.cosmic_anomalies
                    .get(&sys_id)
                    .is_some_and(|list| list.iter().any(|a| a.anomaly_type == ICE_BELT_ANOMALY_TYPE))
            });
            let (has_shd, _active_shd_iid) = shattered_debris_instance_in_state(ctx, sys_id);
            let shd_hash_iid = registry_instance_id(&format!("SHD-{sys_id}"));
            let sde_shd_did =
                crate::services::mining_sites::find_dungeon_id(&ctx.sde, "Shattered Debris Field");
            let matches_target = |did: u32| {
                let is_shd_sde = is_shattered_debris_dungeon(&ctx.sde, did);
                if is_shd_sde && has_shd {
                    return false;
                }
                let matches_iid = target_iid.is_none_or(|iid| {
                    iid == deterministic_mining_instance_id(did, sys_id)
                        || (is_shd_sde
                            && (iid
                                == deterministic_mining_instance_id(
                                    SHATTERED_DEBRIS_DUNGEON_ID,
                                    sys_id,
                                )
                                || sde_shd_did.is_some_and(|sd| {
                                    iid == deterministic_mining_instance_id(sd, sys_id)
                                })
                                || iid == shd_hash_iid))
                });
                matches_iid
                    && target_did.is_none_or(|d| {
                        d == did || (is_shd_sde && is_shattered_debris_dungeon(&ctx.sde, d))
                    })
            };
            let matches_cold_ore = !mining_seeded
                && deterministic_unseeded_ore_anomaly_dungeons(&ctx.sde, sys_id)
                    .into_iter()
                    .any(matches_target);
            let matches_cold_ice = !has_any_ice_row
                && unseeded_ice_belt_dungeon_for_system(ctx, sys_id).is_some_and(matches_target);
            deterministic_cold_mining_match =
                (target_iid.is_some() || target_did.is_some()) && (matches_cold_ore || matches_cold_ice);
            if !deterministic_cold_mining_match {
                return Some(Err(rpc_msg_err(
                    "SiteNotFound",
                    format!(
                        "Target content site ({target_iid:?}, {target_did:?}) not found in system {sys_id}"
                    ),
                )));
            }
        }

        if resolved_pos.is_some_and(|p| !p.is_finite()) {
            return Some(Err(invalid_coordinates_error()));
        }

        let Some(handle) = ctx.systems.get_handle(sys_id) else {
            return Some(Err(BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(sys_id),
                "agency_warp",
                "Active ship is not spawned in Ballpark",
            )));
        };
        let Some((_, current_ball)) = (match handle.get_ball_snapshot(ship_id).await {
            Ok(v) => v,
            Err(e) => return Some(Err(BridgeRpcError { code: "DestinyCommandFailed".into(), message: e, client_error: None })),
        }) else {
            return Some(Err(BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(sys_id),
                "agency_warp",
                "Active ship is not spawned in Ballpark",
            )));
        };

        if let Err(e) = validate_pre_agency_warp(
            ctx,
            &handle,
            char_id,
            ship_id,
            sys_id,
            &current_ball,
        )
        .await
        {
            return Some(Err(e));
        }

        if resolved_pos.is_none() && deterministic_cold_mining_match {
            crate::services::mining_sites::materialize_mining_sites_on_live_warp(ctx, sys_id)
                .await;
            let (re_pos, re_unscanned, _) =
                resolve_warp_target_readonly(ctx, char_id, sys_id, target_iid, target_did);
            if re_unscanned {
                return Some(Err(BridgeRpcError {
                    code: "SignatureNotScanned".into(),
                    message: "Cosmic signature must be probe-scanned to 100% before warping".into(),
                    client_error: None,
                }));
            }
            resolved_pos = re_pos;
        }

        let dest_pos = match resolved_pos {
            Some(p) if p.is_finite() => p,
            Some(_) => {
                return Some(Err(invalid_coordinates_error()));
            }
            None => {
                return Some(Err(rpc_msg_err(
                    "SiteNotFound",
                    format!(
                        "Target content site ({target_iid:?}, {target_did:?}) not found in system {sys_id}"
                    ),
                )));
            }
        };

        let warp_dist = current_ball.position.distance(dest_pos);
        if warp_dist < 150_000.0 {
            return Some(Err(BridgeRpcError::warp_distance_too_short(format!(
                "Cannot warp {:.1} m (minimum warp distance is 150,000 m)",
                warp_dist
            ))));
        }

        if let Err(e) = crate::services::nav_warp_interdiction::execute_agency_content_warp(
            ctx,
            &handle,
            char_id,
            ship_id,
            sys_id,
            &current_ball,
            dest_pos,
        )
        .await
        {
            let err = match e.client_error.as_deref() {
                Some(eve_proto::ClientError::Rejected {
                    facts:
                        eve_proto::RejectionFacts::NotEnoughCapacitor {
                            entity_id,
                            required_gj,
                            available_gj,
                            ..
                        },
                    ..
                }) => BridgeRpcError::not_enough_capacitor(
                    *entity_id,
                    "warp_150km",
                    *required_gj,
                    *available_gj,
                    e.message,
                ),
                _ => e,
            };
            return Some(Err(err));
        }

        return Some(Ok(PyRep::None));
    }

    if service != "dungeonInstanceCacheMgr" {
        return None;
    }

    if method == "GetFactionWarfareBattlefieldInstances" {
        if let Err(e) = ServerContext::require_character(session) {
            return Some(Err(e));
        }
        if let Some(sys_id) = args
            .first()
            .and_then(|a| a.as_i64())
            .and_then(|v| u32::try_from(v).ok())
            .or(session.solar_system_id)
        {
            if session.solar_system_id == Some(sys_id)
                && session.station_id.is_none()
                && session.structure_id.is_none()
            {
                crate::services::fw_gameplay::ensure_warzone_sites_spawned(ctx, sys_id).await;
            }
        }
        return None;
    }
    if !matches!(
        method,
        "GetCombatAnomalyInstances"
            | "GetOreAnomalyInstances"
            | "GetIceBeltInstances"
            | "GetSignatureInstances"
            | "GetCombatAnomaliesCount"
            | "GetOreAnomaliesCount"
            | "GetOreAnomaliesCountInRange"
            | "GetIceBeltsCount"
            | "GetBulwarkMiningSiteCounts"
            | "GetFactionWarfareInstances"
            | "GetHomefrontSiteInstances"
    ) {
        return None;
    }
    if let Err(e) = ServerContext::require_character(session) {
        return Some(Err(e));
    }
    let Some(sys_id) = session.solar_system_id else {
        return Some(Err(BridgeRpcError {
            code: "UnknownSolarSystem".into(),
            message: format!("dungeonInstanceCacheMgr.{method} requires a session solar system"),
            client_error: None,
        }));
    };
    match method {
        "GetCombatAnomalyInstances" => {
            let by_dungeon = combat_anomaly_instances_readonly(ctx, sys_id, true);
            Some(Ok(instances_reply(&ctx.sde, sys_id, by_dungeon)))
        }
        "GetCombatAnomaliesCount" => {
            let instances = combat_anomaly_instances_readonly(ctx, sys_id, false);
            let count: usize = instances.values().map(|v| v.len()).sum();
            Some(Ok(PyRep::Dict(vec![(
                PyRep::Integer(sys_id as i64),
                PyRep::Integer(count as i64),
            )])))
        }
        "GetOreAnomalyInstances" => {
            let by_dungeon = ore_anomaly_instances_readonly(ctx, sys_id);
            Some(Ok(instances_reply(&ctx.sde, sys_id, by_dungeon)))
        }
        "GetOreAnomaliesCount" => {
            let instances = ore_anomaly_instances_readonly(ctx, sys_id);
            let count: usize = instances.values().map(|v| v.len()).sum();
            Some(Ok(PyRep::Dict(vec![(
                PyRep::Integer(sys_id as i64),
                PyRep::Integer(count as i64),
            )])))
        }
        "GetOreAnomaliesCountInRange" => {
            let max_jumps = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| {
                    kwargs
                        .get("maxJumps")
                        .or_else(|| kwargs.get("range"))
                        .and_then(|v| v.as_i64())
                })
                .unwrap_or(2)
                .clamp(0, 10) as usize;
            let systems = reachable_solar_systems_within_jumps(&ctx.sde, sys_id, max_jumps);
            let mut entries = Vec::with_capacity(systems.len());
            for s in systems {
                let instances = ore_anomaly_instances_readonly(ctx, s);
                let count: usize = instances.values().map(|v| v.len()).sum();
                entries.push((PyRep::Integer(s as i64), PyRep::Integer(count as i64)));
            }
            Some(Ok(PyRep::Dict(entries)))
        }
        "GetIceBeltInstances" => {
            let by_dungeon = ice_belt_instances_readonly(ctx, sys_id);
            Some(Ok(instances_reply(&ctx.sde, sys_id, by_dungeon)))
        }
        "GetIceBeltsCount" => {
            let instances = ice_belt_instances_readonly(ctx, sys_id);
            let count: usize = instances.values().map(|v| v.len()).sum();
            Some(Ok(PyRep::Dict(vec![(
                PyRep::Integer(sys_id as i64),
                PyRep::Integer(count as i64),
            )])))
        }
        "GetBulwarkMiningSiteCounts" => {
            let now = ctx.now_unix();
            let counts: BTreeMap<SolarSystemId, i64> = ctx.db.with_snapshot(|snap| {
                let mut map: BTreeMap<SolarSystemId, i64> = BTreeMap::new();
                map.insert(sys_id, 0);
                for (&s, list) in &snap.cosmic_anomalies {
                    for a in list {
                        if a.cleared
                            || is_lifetime_expired(a.created_unix, a.lifetime_seconds, now)
                        {
                            continue;
                        }
                        let is_bulwark = a.anomaly_type == "BulwarkMiningSite"
                            || parse_dng_site_id(&a.anomaly_id)
                                .and_then(|(did, _)| ctx.sde.dungeons.get(&did))
                                .is_some_and(|d| d.archetype_id == Some(81));
                        if is_bulwark {
                            *map.entry(s).or_insert(0) += 1;
                        }
                    }
                }
                map
            });
            let entries: Vec<(PyRep, PyRep)> = counts
                .into_iter()
                .map(|(s, c)| (PyRep::Integer(s as i64), PyRep::Integer(c)))
                .collect();
            Some(Ok(PyRep::Dict(entries)))
        }
        "GetFactionWarfareInstances" => {
            if session.station_id.is_none() && session.structure_id.is_none() {
                crate::services::fw_gameplay::ensure_warzone_sites_spawned(ctx, sys_id).await;
            }
            let mut entries: Vec<(u32, i64, i64)> = ctx.db.with_snapshot(|snap| {
                let mut out: Vec<(u32, i64, i64)> = Vec::new();
                for (&cid, (csys, tier, fac, _, completed)) in &snap.fw_runtime.fw_complexes {
                    if *csys == sys_id && !*completed {
                        let arch_id: u32 = match tier.as_str() {
                            "Novice" => 32,
                            "Small" => 33,
                            "Medium" => 34,
                            "Large" => 35,
                            _ => 36,
                        };
                        let did = ctx
                            .sde
                            .dungeons
                            .values()
                            .filter(|d| {
                                d.archetype_id == Some(arch_id)
                                    && (d.faction_id == Some(*fac as u32) || d.faction_id.is_none())
                            })
                            .map(|d| d.dungeon_id)
                            .min()
                            .unwrap_or(arch_id);
                        let faction_id = if *fac > 0 {
                            *fac
                        } else {
                            resolve_dungeon_faction_id(&ctx.sde, did)
                        };
                        out.push((did, cid, faction_id));
                    }
                }
                for bf in &snap.fw_runtime.battlefield_instances {
                    if bf.solar_system_id == sys_id && !bf.completed {
                        let bf_did = ctx
                            .sde
                            .dungeons
                            .values()
                            .filter(|d| {
                                d.archetype_id == Some(68)
                                    && (d.faction_id == Some(bf.faction_id as u32)
                                        || d.faction_id.is_none())
                            })
                            .map(|d| d.dungeon_id)
                            .min()
                            .or_else(|| {
                                ctx.sde
                                    .dungeons
                                    .values()
                                    .filter(|d| matches!(d.archetype_id, Some(33..=36 | 68)))
                                    .map(|d| d.dungeon_id)
                                    .min()
                            });
                        if let Some(did) = bf_did {
                            let faction_id = if bf.faction_id > 0 {
                                bf.faction_id
                            } else {
                                resolve_dungeon_faction_id(&ctx.sde, did)
                            };
                            out.push((did, bf.instance_id, faction_id));
                        }
                    }
                }
                for a in snap.cosmic_anomalies.get(&sys_id).into_iter().flatten() {
                    if !a.cleared {
                        if let Some((did, iid)) = parse_dng_site_id(&a.anomaly_id) {
                            if ctx
                                .sde
                                .dungeons
                                .get(&did)
                                .is_some_and(|d| matches!(d.archetype_id, Some(32..=36 | 67 | 68)))
                            {
                                let faction_id = resolve_dungeon_faction_id(&ctx.sde, did);
                                out.push((did, iid, faction_id));
                            }
                        }
                    }
                }
                out
            });
            entries.sort_unstable();
            let list = entries
                .into_iter()
                .map(|(did, iid, faction_id)| {
                    dungeon_instance_keyval(sys_id, did, iid, faction_id)
                })
                .collect();
            Some(Ok(PyRep::Dict(vec![(
                PyRep::Integer(i64::from(sys_id)),
                PyRep::List(list),
            )])))
        }
        "GetHomefrontSiteInstances" => {
            Some(crate::services::pve_homefront_sites::handle_get_homefront_site_instances(
                ctx, session, args,
            ))
        }
        _ => {
            // GetSignatureInstances: probe-only exploration sites plus SDE-seeded ore/gas signatures.
            let mut out = registry_instances(ctx, sys_id, true);
            let now = ctx.now_unix();
            ctx.db.with_snapshot(|snap| {
                for s in snap.cosmic_signatures.get(&sys_id).into_iter().flatten() {
                    if s.collapsed
                        || !matches!(s.sig_group.as_str(), "Ore" | "Gas")
                        || is_lifetime_expired(s.created_unix, s.lifetime_seconds, now)
                    {
                        continue;
                    }
                    if let Some((did, iid)) = parse_dng_site_id(&s.signature_id) {
                        out.entry(did).or_default().push(iid);
                    }
                }
            });
            let count: usize = out.values().map(Vec::len).sum();
            Some(Ok(PyRep::Dict(vec![(
                PyRep::Integer(i64::from(sys_id)),
                PyRep::Integer(count as i64),
            )])))
        }
    }
}

use crate::router::rpc_registry::{
    rpc_entry, rpc_entry_with_caller, RpcBoxFuture, RpcCallerClass, RpcDispatchHandler, RpcEntry,
};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry_with_caller("dungeon", "DEGetArchetypes", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("dungeon", "DEGetDungeons", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("dungeon", "DEGetFactions", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("dungeon", "DEGetRoomObjectPaletteData", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("dungeon", "DEGetRooms", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "EditRoom", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "SaveRoom", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "DeleteGroup", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "GetDunObjects", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "DropIntoDungeonRoom", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "SetObjectPosition", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "SetObjectRotation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "SetObjectRadius", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "SetObjectQuantity", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "GetObjectPosition", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "GetObjectRotation", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "GetObjectRadius", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "GetObjectQuantity", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "IsObjectLocked", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "DeleteSelected", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "DeleteGroupObjects", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "SaveAllChanges", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeon", "ResetDungeon", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "EditDungeon", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "EditRoom", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "PlayDungeon", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GotoRoom", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetCurrentlyEditedRoomID", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetCurrentRoomID", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetEditingDungeonID", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetEditingRoomID", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetDunObjects", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "ObjectSelection", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "Reset", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "ResetDungeon", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetCurrentDungeonForCharacter", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry_with_caller("keeper", "GetLevelEditor", RpcCallerClass::Gm, RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "GetOperationSpawnpointSolarSystem", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("keeper", "IsOperationSite", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("custom_agency_provider", "get_content_data", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("custom_agency_provider", "warp_to_content", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetCombatAnomalyInstances", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetCombatAnomaliesCount", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetOreAnomalyInstances", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetOreAnomaliesCount", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetOreAnomaliesCountInRange", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetIceBeltInstances", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetIceBeltsCount", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetBulwarkMiningSiteCounts", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("dungeonInstanceCacheMgr", "GetFactionWarfareInstances", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)]
#[path = "pve_dungeon_cache_tests.rs"]
mod pve_dungeon_cache_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn ice_belt_space_exclusion_and_wh_mining_preserve_v24_boundaries() {
        let sde = real_v24_sde();
        assert!(!is_excluded_ice_belt_space(&sde, 30_000_142)); // HighSec
        assert!(!is_excluded_ice_belt_space(&sde, 30_000_021)); // Pochven (< 31M)
        assert!(!is_excluded_ice_belt_space(&sde, 30_100_000)); // Zarzakh (< 31M)
        assert!(!is_excluded_ice_belt_space(&sde, 30_000_420)); // Special (< 31M)
        assert!(is_excluded_ice_belt_space(&sde, 31_000_001));  // Wormhole
        assert!(is_excluded_ice_belt_space(&sde, 32_000_001));  // Abyssal
        assert!(is_excluded_ice_belt_space(&sde, 34_000_001));  // Void V-001
        assert!(is_excluded_ice_belt_space(&sde, 36_000_001));  // Void GPMS-01

        let get = |id: u32| sde.solar_systems.get(&id).expect("v24 system");
        assert!(is_wormhole_mining_system(&sde, 31_000_001, get(31_000_001)).0);
        assert!(!is_wormhole_mining_system(&sde, 30_000_021, get(30_000_021)).0);
        assert!(!is_wormhole_mining_system(&sde, 32_000_001, get(32_000_001)).0);
        assert!(!is_wormhole_mining_system(&sde, 34_000_001, get(34_000_001)).0);
    }
}
