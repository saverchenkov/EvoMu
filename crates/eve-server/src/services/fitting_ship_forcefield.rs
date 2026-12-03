//! Starbase POS forcefield coverage and entry validation for ship bays and movement.
#![forbid(unsafe_code)]

use crate::router::{RpcArgs, ServerContext};
use crate::services::inventory_fitting::fitting_containers_ships;
use eve_proto::{BridgeRpcError, InternalFaultKind, RpcFault};
use glam::DVec3;

const SHIP_PASSWORD_HASH_PREFIX: &str = "sha256$shippw$";

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len().max(b.len());
    let mut diff = (a.len() != b.len()) as u8;
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Computes a domain-separated SHA-256 digest for ship / POS forcefield password storage (`CMB-69`).
pub(crate) fn hash_ship_password(password: &str) -> String {
    let mut material = Vec::with_capacity("evomu-ship-pw-v1:".len() + password.len());
    material.extend_from_slice(b"evomu-ship-pw-v1:");
    material.extend_from_slice(password.as_bytes());
    format!(
        "{SHIP_PASSWORD_HASH_PREFIX}{}",
        eve_proto::quasar::sha256_hex(&material)
    )
}

/// Constant-time verification of a raw plaintext `candidate` password against a stored
/// ship / POS forcefield record (`sha256$shippw$` digest or legacy plaintext) (`CMB-69`).
///
/// Always hashes `candidate` and compares fixed-length digests without sniffing `candidate`
/// for `SHIP_PASSWORD_HASH_PREFIX`, preventing pass-the-hash while supporting literal
/// plaintext passwords that begin with the prefix.
pub(crate) fn verify_ship_password(stored: &str, candidate: &str) -> bool {
    let candidate_digest = hash_ship_password(candidate);
    if stored.starts_with(SHIP_PASSWORD_HASH_PREFIX) {
        constant_time_eq(stored.as_bytes(), candidate_digest.as_bytes())
    } else {
        let stored_digest = hash_ship_password(stored);
        constant_time_eq(stored_digest.as_bytes(), candidate_digest.as_bytes())
    }
}

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

pub fn can_enter_forcefield_in_snap_at(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
    tower_id: i64,
    now_unix: u64,
) -> bool {
    let owner_id = snap
        .items
        .get(&tower_id)
        .map(|i| i.owner_id)
        .or_else(|| snap.structures.get(&tower_id).map(|s| s.owner_corp_id));
    let Some(owner_id) = owner_id else { return false; };
    let char_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
    let tower_corp_id = if snap.corporations.contains_key(&owner_id) {
        owner_id
    } else {
        snap.characters
            .get(&owner_id)
            .map(|c| c.corporation_id)
            .unwrap_or(owner_id)
    };
    if owner_id == char_id {
        return true;
    }
    if tower_corp_id != 0 && tower_corp_id == char_corp {
        let (is_ceo, eff_roles) =
            snap.effective_corp_roles_at_db(tower_corp_id, char_id, None, now_unix);
        let pos_admin_roles =
            eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
        if is_ceo || (eff_roles & pos_admin_roles) != 0 {
            return true;
        }
    }
    let Some(settings) = snap.starbase_settings.get(&tower_id) else {
        return false;
    };
    let tower_alliance_id = snap
        .characters
        .get(&owner_id)
        .and_then(|c| c.alliance_id)
        .or_else(|| snap.corporations.get(&tower_corp_id).and_then(|c| c.alliance_id))
        .unwrap_or(0);
    let char_alliance = snap.characters.get(&char_id).and_then(|c| c.alliance_id).unwrap_or(0);
    if (settings.allow_corporation_members && tower_corp_id != 0 && tower_corp_id == char_corp)
        || (settings.allow_alliance_members && tower_alliance_id != 0 && tower_alliance_id == char_alliance)
    {
        return true;
    }
    if let Some(ref pw) = settings.password {
        if !pw.is_empty() {
            let ship_pw = fitting_containers_ships::ship_password_snap(snap, ship_id);
            return ship_pw
                .as_deref()
                .is_some_and(|stored| verify_ship_password(stored, pw));
        }
    }
    false
}

pub fn can_enter_forcefield(ctx: &ServerContext, char_id: i64, ship_id: i64, tower_id: i64) -> bool {
    let now = ctx.now_unix();
    ctx.db
        .with_snapshot(|snap| can_enter_forcefield_in_snap_at(snap, char_id, ship_id, tower_id, now))
}

fn pos_tower_has_fuel(snap: &eve_db::WorldStateSnapshot, tower_id: i64) -> bool {
    let mut has_any_bay_entry = false;
    for f in snap.items.items_in_location(tower_id) {
        has_any_bay_entry = true;
        if f.quantity > 0 {
            return true;
        }
    }
    !has_any_bay_entry
}

pub fn is_pos_forcefield_protected_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    ballpark: Option<&eve_destiny::Ballpark>,
    sys_id: u32,
    entity_id: i64,
    pos: DVec3,
) -> bool {
    for item in snap.items.items_in_location(sys_id as i64) {
        if item.item_id != entity_id
            && item.singleton
            && sde.types.get(&item.type_id).is_some_and(|t| t.group_id == 365)
            && snap.starbase_settings.contains_key(&item.item_id)
            && snap.module_online_states.get(&item.item_id) != Some(&false)
            && !item.dynamic_attributes.get(&2).is_some_and(|&v| v <= 0.0)
        {
            if !pos_tower_has_fuel(snap, item.item_id) {
                continue;
            }
            let rad = sde
                .types
                .get(&item.type_id)
                .and_then(|t| t.default_attributes.get(&680).copied())
                .unwrap_or(35_000.0);
            let tpos = snap
                .item_positions
                .get(&item.item_id)
                .copied()
                .map(DVec3::from_array)
                .or_else(|| ballpark.and_then(|bp| bp.balls.get(&item.item_id).map(|b| b.position)));
            if let Some(tp) = tpos {
                if pos.distance(tp) <= rad {
                    return true;
                }
            }
        }
    }
    for st in snap.structures.values() {
        if st.structure_id != entity_id
            && st.solar_system_id == sys_id
            && st.fuel_blocks > 0
            && !matches!(
                st.state.as_str(),
                "Destroyed" | "Unanchored" | "Offline" | "Anchoring" | "AnchorVulnerable" | "NoCore"
            )
            && snap.module_online_states.get(&st.structure_id) != Some(&false)
            && sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 365)
            && snap.starbase_settings.contains_key(&st.structure_id)
        {
            let rad = sde
                .types
                .get(&st.type_id)
                .and_then(|t| t.default_attributes.get(&680).copied())
                .unwrap_or(35_000.0);
            let tp = DVec3::from_array(st.position);
            if pos.distance(tp) <= rad {
                return true;
            }
        }
    }
    false
}

pub async fn is_pos_forcefield_protected(
    ctx: &ServerContext,
    sys_id: u32,
    entity_id: i64,
    pos: DVec3,
) -> bool {
    let candidates = ctx.db.with_snapshot(|snap| {
        let mut out: Vec<(i64, f64, Option<DVec3>)> = Vec::new();
        for item in snap.items.items_in_location(sys_id as i64) {
            if item.item_id != entity_id
                && item.singleton
                && ctx.sde.types.get(&item.type_id).is_some_and(|t| t.group_id == 365)
                && snap.starbase_settings.contains_key(&item.item_id)
                && snap.module_online_states.get(&item.item_id) != Some(&false)
                && !item.dynamic_attributes.get(&2).is_some_and(|&v| v <= 0.0)
            {
                if !pos_tower_has_fuel(snap, item.item_id) {
                    continue;
                }
                let rad = ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .and_then(|t| t.default_attributes.get(&680).copied())
                    .unwrap_or(35_000.0);
                let tpos = snap.item_positions.get(&item.item_id).copied().map(DVec3::from_array);
                out.push((item.item_id, rad, tpos));
            }
        }
        for st in snap.structures.values() {
            if st.structure_id != entity_id
                && st.solar_system_id == sys_id
                && st.fuel_blocks > 0
                && !matches!(
                    st.state.as_str(),
                    "Destroyed" | "Unanchored" | "Offline" | "Anchoring" | "AnchorVulnerable" | "NoCore"
                )
                && snap.module_online_states.get(&st.structure_id) != Some(&false)
                && ctx.sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 365)
                && snap.starbase_settings.contains_key(&st.structure_id)
            {
                let rad = ctx
                    .sde
                    .types
                    .get(&st.type_id)
                    .and_then(|t| t.default_attributes.get(&680).copied())
                    .unwrap_or(35_000.0);
                out.push((st.structure_id, rad, Some(DVec3::from_array(st.position))));
            }
        }
        out
    });
    if candidates.is_empty() {
        return false;
    }
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    for (tid, rad, pos_opt) in candidates {
        let tp = match pos_opt {
            Some(p) => Some(p),
            None => match sys_handle_opt.as_ref() {
                Some(h) => h.get_ball_snapshot(tid).await.ok().flatten().map(|(_, b)| b.position),
                None => None,
            },
        };
        if let Some(tp) = tp {
            if pos.distance(tp) <= rad {
                return true;
            }
        }
    }
    false
}

pub fn is_pos_forcefield_blocked_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    ballpark: &eve_destiny::Ballpark,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    positions: &[DVec3],
    now_unix: u64,
) -> bool {
    for item in snap.items.items_in_location(sys_id as i64) {
        if item.singleton
            && sde.types.get(&item.type_id).is_some_and(|t| t.group_id == 365)
            && snap.starbase_settings.contains_key(&item.item_id)
            && snap.module_online_states.get(&item.item_id) != Some(&false)
            && !item.dynamic_attributes.get(&2).is_some_and(|&v| v <= 0.0)
        {
            if !pos_tower_has_fuel(snap, item.item_id) {
                continue;
            }
            let rad = sde
                .types
                .get(&item.type_id)
                .and_then(|t| t.default_attributes.get(&680).copied())
                .unwrap_or(35_000.0);
            let tpos = snap
                .item_positions
                .get(&item.item_id)
                .copied()
                .map(DVec3::from_array)
                .or_else(|| ballpark.balls.get(&item.item_id).map(|b| b.position));
            if let Some(tp) = tpos {
                if positions.iter().any(|p| p.distance(tp) <= rad)
                    && !can_enter_forcefield_in_snap_at(snap, char_id, ship_id, item.item_id, now_unix)
                {
                    return true;
                }
            }
        }
    }
    for st in snap.structures.values() {
        if st.solar_system_id == sys_id
            && st.fuel_blocks > 0
            && !matches!(
                st.state.as_str(),
                "Destroyed" | "Unanchored" | "Offline" | "Anchoring" | "AnchorVulnerable" | "NoCore"
            )
            && snap.module_online_states.get(&st.structure_id) != Some(&false)
            && sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 365)
            && snap.starbase_settings.contains_key(&st.structure_id)
        {
            let rad = sde
                .types
                .get(&st.type_id)
                .and_then(|t| t.default_attributes.get(&680).copied())
                .unwrap_or(35_000.0);
            let tp = DVec3::from_array(st.position);
            if positions.iter().any(|p| p.distance(tp) <= rad)
                && !can_enter_forcefield_in_snap_at(snap, char_id, ship_id, st.structure_id, now_unix)
            {
                return true;
            }
        }
    }
    false
}

pub async fn check_pos_forcefield_coverage(
    ctx: &ServerContext,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    positions: &[DVec3],
) -> Result<(), BridgeRpcError> {
    let towers = ctx.db.with_snapshot(|snap| {
        let mut list = Vec::new();
        for item in snap.items.items_in_location(sys_id as i64) {
            if item.singleton
                && ctx.sde.types.get(&item.type_id).is_some_and(|t| t.group_id == 365)
                && snap.starbase_settings.contains_key(&item.item_id)
                && snap.module_online_states.get(&item.item_id) != Some(&false)
                && !item.dynamic_attributes.get(&2).is_some_and(|&v| v <= 0.0)
            {
                if !pos_tower_has_fuel(snap, item.item_id) {
                    continue;
                }
                let rad = ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .and_then(|t| t.default_attributes.get(&680).copied())
                    .unwrap_or(35_000.0);
                list.push((
                    item.item_id,
                    rad,
                    snap.item_positions
                        .get(&item.item_id)
                        .map(|p| DVec3::new(p[0], p[1], p[2])),
                ));
            }
        }
        for st in snap.structures.values() {
            if st.solar_system_id == sys_id
                && st.fuel_blocks > 0
                && !matches!(
                    st.state.as_str(),
                    "Destroyed" | "Unanchored" | "Offline" | "Anchoring" | "AnchorVulnerable" | "NoCore"
                )
                && snap.module_online_states.get(&st.structure_id) != Some(&false)
                && ctx.sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 365)
                && snap.starbase_settings.contains_key(&st.structure_id)
            {
                let rad = ctx
                    .sde
                    .types
                    .get(&st.type_id)
                    .and_then(|t| t.default_attributes.get(&680).copied())
                    .unwrap_or(35_000.0);
                list.push((
                    st.structure_id,
                    rad,
                    Some(DVec3::new(st.position[0], st.position[1], st.position[2])),
                ));
            }
        }
        list
    });
    let sys_opt = ctx.systems.get_handle(sys_id);
    for (tower_id, shield_rad, mut pos_opt) in towers {
        if pos_opt.is_none() {
            if let Some(sys) = sys_opt.as_ref() {
                pos_opt = sys
                    .get_ball_snapshot(tower_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(_, b)| b.position);
            }
        }
        let Some(tower_pos) = pos_opt else { continue; };
        for &pos in positions {
            if pos.distance(tower_pos) <= shield_rad && !can_enter_forcefield(ctx, char_id, ship_id, tower_id) {
                return Err(err(
                    "ForcefieldAccessDenied",
                    "Forcefield access denied by starbase settings",
                ));
            }
        }
    }
    Ok(())
}

pub fn is_deployable_item(sde: &eve_sde::SdeRegistry, type_id: u32) -> bool {
    let Some(t) = sde.types.get(&type_id) else {
        return false;
    };
    if t.category_id == 18 || t.category_id == 6 || t.category_id == 65 || t.group_id == 186 {
        return false;
    }
    t.category_id == 22 || matches!(t.group_id, 361 | 1246 | 1250 | 1273 | 1274 | 1275 | 340 | 448 | 649)
}

pub fn is_infrastructure_item(sde: &eve_sde::SdeRegistry, type_id: u32) -> bool {
    let Some(t) = sde.types.get(&type_id) else {
        return false;
    };
    t.category_id == 22 || matches!(t.group_id, 1246 | 361 | 1250 | 1275)
}

pub fn is_mobile_depot(sde: &eve_sde::SdeRegistry, type_id: u32) -> bool {
    let Some(t) = sde.types.get(&type_id) else {
        return false;
    };
    t.group_id == 1246 || t.name.to_lowercase().contains("mobile depot")
}

/// Client `shipConfigSvc` configuration keys (V24 `ship.GetShipConfiguration` / `ship.ConfigureShip`).
pub const CFG_FLEET_HANGAR_FLEET: &str = "FleetHangar_AllowFleetAccess";
pub const CFG_FLEET_HANGAR_CORP: &str = "FleetHangar_AllowCorpAccess";
pub const CFG_SMB_FLEET: &str = "SMB_AllowFleetAccess";
pub const CFG_SMB_CORP: &str = "SMB_AllowCorpAccess";

pub(crate) fn config_rep(cfg: &crate::services::inventory_fitting::ShipAccessConfig) -> eve_proto::PyRep {
    eve_proto::PyRep::Dict(vec![
        (eve_proto::PyRep::String(CFG_FLEET_HANGAR_FLEET.into()), eve_proto::PyRep::Bool(cfg.allow_fleet_hangar)),
        (eve_proto::PyRep::String(CFG_FLEET_HANGAR_CORP.into()), eve_proto::PyRep::Bool(cfg.allow_corp_hangar)),
        (eve_proto::PyRep::String(CFG_SMB_FLEET.into()), eve_proto::PyRep::Bool(cfg.allow_fleet_smb)),
        (eve_proto::PyRep::String(CFG_SMB_CORP.into()), eve_proto::PyRep::Bool(cfg.allow_corp_smb)),
    ])
}

fn require_ship_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> Result<(i64, u32, i64), BridgeRpcError> {
    let Some(ship) = snap.items.get(&ship_id) else {
        return Err(err("ShipNotFound", format!("Ship {ship_id} not found")));
    };
    let cat_id = ctx
        .sde
        .types
        .get(&ship.type_id)
        .map(|t| t.category_id)
        .unwrap_or(0);
    Ok((ship.owner_id, cat_id, ship.location_id))
}

fn require_owned_ship_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    let (owner, cat_id, _) = require_ship_in_snap(ctx, snap, ship_id)?;
    if owner != char_id || cat_id != eve_sde::classification::cat_ids::SHIP {
        return Err(err(
            "OwnershipViolation",
            format!("Ship {ship_id} is not owned by character {char_id}"),
        ));
    }
    Ok(())
}

/// Restricts `ship.GetShipConfiguration` to the ship owner or a fleet member currently on grid
/// in the same solar system (`CMB-70`).
fn require_ship_config_reader_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &eve_machonet::SessionState,
    ship_id: i64,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    let (owner, cat_id, ship_location_id) = require_ship_in_snap(ctx, snap, ship_id)?;
    if cat_id != eve_sde::classification::cat_ids::SHIP {
        return Err(err(
            "OwnershipViolation",
            format!("Ship {ship_id} is not owned by character {char_id}"),
        ));
    }
    if owner == char_id {
        return Ok(());
    }
    let in_same_fleet_on_grid = session.station_id.is_none()
        && session.structure_id.is_none()
        && session.solar_system_id.is_some_and(|sys_id| {
            if ship_location_id != i64::from(sys_id) {
                return false;
            }
            let same_fleet = snap
                .fleets
                .values()
                .any(|fl| fl.members.contains(&char_id) && fl.members.contains(&owner));
            if !same_fleet {
                return false;
            }
            let Some(caller_ship_id) = session.ship_id else {
                return false;
            };
            let caller_pos = ctx
                .systems
                .get_ball_position_sync(sys_id, caller_ship_id)
                .or_else(|| {
                    snap.item_positions
                        .get(&caller_ship_id)
                        .copied()
                        .map(DVec3::from_array)
                });
            let target_pos = ctx
                .systems
                .get_ball_position_sync(sys_id, ship_id)
                .or_else(|| snap.item_positions.get(&ship_id).copied().map(DVec3::from_array));
            match (caller_pos, target_pos) {
                (Some(cp), Some(tp)) => cp.distance(tp) <= eve_destiny::BUBBLE_RADIUS_METERS,
                _ => false,
            }
        });
    if !in_same_fleet_on_grid {
        return Err(err(
            "OwnershipViolation",
            format!("Ship {ship_id} is not owned by character {char_id} or accessible to fleet on grid"),
        ));
    }
    Ok(())
}

/// Parses `ship.SetShipPassword(password)`, `ship.SetShipPassword(shipID, password)`, or
/// `ship.SetShipPassword(None, password)` via [`RpcArgs`] (`CMB-71`).
fn parse_set_ship_password_args<'a>(
    session: &eve_machonet::SessionState,
    rpc: RpcArgs<'a>,
) -> Result<(i64, Option<&'a str>), BridgeRpcError> {
    if rpc.is_empty() {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "SetShipPassword requires a password argument",
        )
        .into_bridge_rpc_error());
    }
    if rpc.get_raw(0, "shipID").is_none() && rpc.len() >= 2 {
        let pw = rpc.opt_str(1, "password")?;
        return Ok((session.ship_id.unwrap_or(0), pw));
    }
    if let Ok(Some(ship_id)) = rpc.opt_i64(0, "shipID") {
        if rpc.len() < 2 {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                "SetShipPassword requires a string password or None",
            )
            .into_bridge_rpc_error());
        }
        let pw = rpc.opt_str(1, "password")?;
        return Ok((ship_id, pw));
    }
    let pw = rpc.opt_str(0, "password")?;
    Ok((session.ship_id.unwrap_or(0), pw))
}

/// Parses `ship.ConfigureShip(config)`, `ship.ConfigureShip(shipID)`,
/// `ship.ConfigureShip(shipID, config)`, or `ship.ConfigureShip(None, config)` via
/// [`RpcArgs`] (`CMB-71`).
///
/// An omitted config dict after a valid integer `shipID` (e.g. `ConfigureShip(shipID)`)
/// is treated as an empty update returning the current configuration, while malformed
/// non-integer `shipID` or non-`Dict` config payloads return `InvalidArgument`.
fn parse_configure_ship_args<'a>(
    session: &eve_machonet::SessionState,
    rpc: RpcArgs<'a>,
) -> Result<(i64, &'a [(eve_proto::PyRep, eve_proto::PyRep)]), BridgeRpcError> {
    if rpc.is_empty() {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "ConfigureShip requires a shipID or configuration dict argument",
        )
        .into_bridge_rpc_error());
    }
    let (ship_id, config_arg, config_provided, has_explicit_ship_id) =
        match rpc.get_raw(0, "shipID") {
            Some(eve_proto::PyRep::Dict(_)) => (
                session.ship_id.unwrap_or(0),
                rpc.get_raw(0, "config"),
                true,
                false,
            ),
            raw0 => {
                let explicit_sid = rpc.opt_i64(0, "shipID")?;
                let sid = explicit_sid.or(session.ship_id).unwrap_or(0);
                (sid, rpc.get_raw(1, "config"), rpc.len() >= 2, raw0.is_some())
            }
        };
    match config_arg {
        Some(eve_proto::PyRep::Dict(entries)) => Ok((ship_id, entries)),
        None if !config_provided && has_explicit_ship_id => Ok((ship_id, &[])),
        _ => Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "ConfigureShip requires a configuration dict",
        )
        .into_bridge_rpc_error()),
    }
}

pub fn ship_configuration(
    ctx: &ServerContext,
    session: &eve_machonet::SessionState,
    method: &str,
    args: &[eve_proto::PyRep],
) -> Result<eve_proto::PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = RpcArgs::positional(args);
    if method == "GetShipConfiguration" {
        let ship_id = rpc.opt_i64(0, "shipID")?.or(session.ship_id).unwrap_or(0);
        return ctx.db.with_snapshot(|snap| {
            require_ship_config_reader_in_snap(ctx, snap, session, ship_id, char_id)?;
            let cfg = fitting_containers_ships::ship_access_config_snap(snap, ship_id);
            Ok(config_rep(&cfg))
        });
    }
    let now_unix = ctx.now_unix_secs();
    if method == "SetShipPassword" {
        let (ship_id, password_arg) = parse_set_ship_password_args(session, rpc)?;
        let pw_opt = password_arg.filter(|p| !p.is_empty()).map(str::to_string);
        return ctx.db.try_with_mut_snapshot(|snap| -> Result<eve_proto::PyRep, BridgeRpcError> {
            require_owned_ship_in_snap(ctx, snap, ship_id, char_id)?;
            let mut cfg = fitting_containers_ships::ship_access_config_snap(snap, ship_id);
            // Single storage location (`Ns::ShipAccessConfig`, `CMB-69`); hashed write cutover
            // coordinates with `fitting_containers_ships` / `inventory_stacking` readers in Track 2.
            cfg.password = pw_opt;
            fitting_containers_ships::set_ship_access_config_snap(snap, ship_id, &cfg, now_unix)?;
            Ok(eve_proto::PyRep::None)
        });
    }
    let (ship_id, entries) = parse_configure_ship_args(session, rpc)?;
    ctx.db.try_with_mut_snapshot(|snap| -> Result<eve_proto::PyRep, BridgeRpcError> {
        require_owned_ship_in_snap(ctx, snap, ship_id, char_id)?;
        let mut cfg = fitting_containers_ships::ship_access_config_snap(snap, ship_id);
        for (k, v) in entries {
            let Some(key) = k.as_str() else {
                let msg = "Ship configuration keys must be strings".to_string();
                return Err(BridgeRpcError::with_client_error(
                    "InvalidArgument",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                ));
            };
            let Some(val) = v.as_bool().or_else(|| v.as_i64().map(|i| i != 0)) else {
                let msg = format!("Ship configuration value for {key} must be bool or int");
                return Err(BridgeRpcError::with_client_error(
                    "InvalidArgument",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                ));
            };
            match key {
                CFG_FLEET_HANGAR_FLEET => cfg.allow_fleet_hangar = val,
                CFG_FLEET_HANGAR_CORP => cfg.allow_corp_hangar = val,
                CFG_SMB_FLEET => cfg.allow_fleet_smb = val,
                CFG_SMB_CORP => cfg.allow_corp_smb = val,
                other => return Err(err("InvalidArgument", format!("Unknown ship configuration key {other}"))),
            }
        }
        fitting_containers_ships::set_ship_access_config_snap(snap, ship_id, &cfg, now_unix)?;
        Ok(config_rep(&cfg))
    })
}

#[cfg(test)]
#[path = "fitting_ship_forcefield_tests.rs"]
mod fitting_ship_forcefield_tests;

