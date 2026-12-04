//! `station_structure_handlers` — Helper routines for orbital and station structure operations.

use crate::router::ServerContext;
use crate::services::station_structure::{
    structure_ansiblex_navigation,
    structure_lifecycle,
    structure_lifecycle as life,
    structure_lifecycle_rpc::has_structure_manager_role,
    structure_upwell_ops::{self, load_ext_state, StructureExtendedState},
};
use eve_db::WorldStateSnapshot;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{
    is_non_void_solar_system_id_range, is_npc_corporation, is_player_corporation,
};
use eve_sde::{SdeRegistry, TypeId};
use std::collections::HashMap;

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

fn is_player_corp_owner(sde: &SdeRegistry, snap: &WorldStateSnapshot, id: i64) -> bool {
    is_player_corporation(sde, id)
        || (!is_npc_corporation(sde, id) && snap.corporations.contains_key(&id))
}

fn resolve_orbital_corp_owner(
    sde: &SdeRegistry,
    snap: &WorldStateSnapshot,
    st_owner_corp_id: i64,
    item_owner_id: i64,
) -> Option<i64> {
    is_player_corp_owner(sde, snap, st_owner_corp_id)
        .then_some(st_owner_corp_id)
        .or_else(|| is_player_corp_owner(sde, snap, item_owner_id).then_some(item_owner_id))
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrbitalCustomsSettings {
    pub planet_id: i64,
    pub orbital_type_id: TypeId, // 2233 = POCO, 4318 = InterBus, 81080 = Orbital Skyhook
    pub owner_corp_id: i64,
    pub corporation_tax_rate: f64,
    pub alliance_tax_rate: f64,
    pub standing_high_tax_rate: f64,
    pub standing_good_tax_rate: f64,
    pub standing_neutral_tax_rate: f64,
    pub standing_bad_tax_rate: f64,
    pub standing_horrible_tax_rate: f64,
    pub allow_alliance: bool,
    pub allow_standings: bool,
    pub minimum_standing: f64,
}

impl Default for OrbitalCustomsSettings {
    fn default() -> Self {
        Self {
            planet_id: 0,
            orbital_type_id: 2233,
            owner_corp_id: 1_000_009,
            corporation_tax_rate: 0.05,
            alliance_tax_rate: 0.05,
            standing_high_tax_rate: 0.05,
            standing_good_tax_rate: 0.05,
            standing_neutral_tax_rate: 0.05,
            standing_bad_tax_rate: 0.05,
            standing_horrible_tax_rate: 0.05,
            allow_alliance: true,
            allow_standings: true,
            minimum_standing: -10.0,
        }
    }
}

pub fn orbital_settings_note_id(planet_or_orbital_id: i64) -> i64 {
    -(4_000_000_000_000_i64.saturating_add(planet_or_orbital_id.abs()))
}

pub fn resolve_orbital_and_planet(
    snap: &WorldStateSnapshot,
    planet_or_orbital_id: i64,
) -> (Option<i64>, i64) {
    if let Some(st) = snap
        .structures
        .get(&planet_or_orbital_id)
        .filter(|s| structure_lifecycle::is_in_space_structure_state(&s.state))
    {
        if let Some(pid) = st
            .name
            .strip_prefix("Orbital:")
            .and_then(|s| s.parse::<i64>().ok())
        {
            return (Some(st.structure_id), pid);
        }
    }
    let tag = format!("Orbital:{planet_or_orbital_id}");
    if let Some(st) = snap
        .structures
        .values()
        .find(|s| structure_lifecycle::is_in_space_structure_state(&s.state) && s.name == tag)
    {
        return (Some(st.structure_id), planet_or_orbital_id);
    }
    (None, planet_or_orbital_id)
}

pub fn load_orbital_settings(
    snap: &WorldStateSnapshot,
    planet_or_orbital_id: i64,
) -> Option<OrbitalCustomsSettings> {
    let nid = orbital_settings_note_id(planet_or_orbital_id);
    if let Some(cfg) = snap
        .owner_notes
        .get(&nid)
        .and_then(|n| serde_json::from_str::<OrbitalCustomsSettings>(&n.note).ok())
    {
        return Some(cfg);
    }
    let (_, planet_id) = resolve_orbital_and_planet(snap, planet_or_orbital_id);
    (planet_id != planet_or_orbital_id)
        .then(|| orbital_settings_note_id(planet_id))
        .and_then(|pid_nid| snap.owner_notes.get(&pid_nid))
        .and_then(|n| serde_json::from_str::<OrbitalCustomsSettings>(&n.note).ok())
}

pub fn save_orbital_settings(
    snap: &mut WorldStateSnapshot,
    planet_or_orbital_id: i64,
    settings: &OrbitalCustomsSettings,
) {
    let (orbital_id_opt, resolved_planet_id) =
        resolve_orbital_and_planet(snap, planet_or_orbital_id);
    let planet_id = if settings.planet_id > 0 {
        settings.planet_id
    } else {
        resolved_planet_id
    };
    let nid = orbital_settings_note_id(planet_id);
    if let Ok(js) = serde_json::to_string(settings) {
        snap.owner_notes.insert(
            nid,
            eve_db::OwnerNoteRecord {
                note_id: nid,
                character_id: -4,
                item_id: planet_id,
                label: format!("orbital_settings:{planet_id}"),
                note: js,
                timestamp_unix: 0,
            },
        );
    }
    let sys_id = snap
        .planetary_colonies
        .values()
        .find(|c| c.planet_id == planet_id || c.planet_id == planet_or_orbital_id)
        .map(|c| c.solar_system_id)
        .or_else(|| {
            let (tag_a, tag_b) = (
                format!("Orbital:{planet_id}"),
                format!("Orbital:{planet_or_orbital_id}"),
            );
            snap.structures
                .values()
                .find(|s| {
                    s.structure_id == planet_or_orbital_id || s.name == tag_a || s.name == tag_b
                })
                .map(|s| s.solar_system_id)
        })
        .or_else(|| {
            snap.items
                .get(&planet_id)
                .or_else(|| snap.items.get(&planet_or_orbital_id))
                .and_then(|it| {
                    u32::try_from(it.location_id)
                        .ok()
                        .filter(|&id| is_non_void_solar_system_id_range(i64::from(id)))
                })
        })
        .or_else(|| {
            snap.characters
                .characters_by_corporation(settings.owner_corp_id)
                .next()
                .map(|c| c.solar_system_id)
        })
        .or_else(|| {
            snap.characters
                .range(..)
                .next()
                .map(|(_, c)| c.solar_system_id)
        })
        .unwrap_or(0);
    let office_id = orbital_id_opt.unwrap_or(planet_id);
    let standing_lvl = if settings.minimum_standing > 5.0 {
        Some("excellent".to_string())
    } else if settings.minimum_standing > 0.0 {
        Some("good".to_string())
    } else if settings.minimum_standing >= -0.01 {
        Some("neutral".to_string())
    } else if settings.minimum_standing >= -5.0 {
        Some("bad".to_string())
    } else {
        Some("terrible".to_string())
    };
    let rec = eve_db::CustomsOfficeRecord {
        office_id,
        system_id: sys_id,
        reinforce_exit_start: 18,
        reinforce_exit_end: 20,
        allow_alliance_access: settings.allow_alliance,
        allow_access_with_standings: settings.allow_standings,
        standing_level: standing_lvl,
        corporation_tax_rate: Some(settings.corporation_tax_rate),
        alliance_tax_rate: Some(settings.alliance_tax_rate),
        excellent_standing_tax_rate: Some(settings.standing_high_tax_rate),
        good_standing_tax_rate: Some(settings.standing_good_tax_rate),
        neutral_standing_tax_rate: Some(settings.standing_neutral_tax_rate),
        bad_standing_tax_rate: Some(settings.standing_bad_tax_rate),
        terrible_standing_tax_rate: Some(settings.standing_horrible_tax_rate),
    };
    let offices = snap
        .corp_customs_offices
        .entry(settings.owner_corp_id)
        .or_default();
    if let Some(existing) = offices
        .iter_mut()
        .find(|o| o.office_id == office_id || o.office_id == planet_id)
    {
        *existing = rec;
    } else {
        offices.push(rec);
    }
}

pub fn handle_upgrade_gantry(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "MustBeInSpace".into(),
            message: "Character must be undocked in space to upgrade or online an orbital gantry".into(),
            client_error: None,
        });
    }
    let sys_id = session.solar_system_id.ok_or_else(|| BridgeRpcError {
        code: "NoSolarSystem".into(),
        message: "Character is not in an active solar system".into(),
        client_error: None,
    })?;
    let ship_id = session.ship_id.ok_or_else(|| BridgeRpcError {
        code: "NoActiveShip".into(),
        message: "Character has no active ship in space".into(),
        client_error: None,
    })?;
    let ship_pos = ctx
        .systems
        .get_ball_position_sync(sys_id, ship_id)
        .ok_or_else(|| {
            BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(sys_id),
                "OnlineOrbital",
                "Active ship must be spawned in space to online an orbital",
            )
        })?;
    let orbital_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let upgrade_item_arg = args.get(1).and_then(|a| a.as_i64());

    let (tid, pid) = ctx.db.try_with_mut_snapshot(|snap| {
        let char_corp = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if char_corp <= 0 {
            return Err(BridgeRpcError {
                code: "CrpAccessDenied".into(),
                message: "Character has no valid corporation".into(),
                client_error: None,
            });
        }
        let is_player_corp = is_player_corp_owner(&ctx.sde, snap, char_corp);
        let req_roles = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
        let (is_ceo, roles) =
            snap.effective_corp_roles_at_db(char_corp, char_id, None, ctx.now_unix());
        let has_role = (!is_player_corp || snap.corporations.contains_key(&char_corp))
            && (session.has_gm_role() || is_ceo || (roles & req_roles) != 0);
        if !has_role {
            return Err(BridgeRpcError {
                code: "CrpAccessDenied".into(),
                message: "Upgrading or onlining an orbital gantry requires Director or Station Manager role".into(),
                client_error: None,
            });
        }
        crate::services::structure_anchoring_rules::validate_pochven_customs_office_standing(
            snap, char_id, sys_id, &ctx.sde,
        )?;

        let (cur_tid, planet_id) = {
            let it = snap.items.get(&orbital_id).ok_or_else(|| BridgeRpcError {
                code: "OrbitalNotFound".into(),
                message: format!("Orbital {orbital_id} not found"),
                client_error: None,
            })?;
            if it.type_id != 3962 {
                return Err(BridgeRpcError {
                    code: "InvalidOrbitalGantry".into(),
                    message: format!(
                        "Target item {orbital_id} (type {}) is not an upgradable Customs Office Gantry",
                        it.type_id
                    ),
                    client_error: None,
                });
            }
            let st = snap.structures.get(&orbital_id).ok_or_else(|| BridgeRpcError {
                code: "OrbitalNotAnchored".into(),
                message: format!("Orbital {orbital_id} is not an anchored structure in space"),
                client_error: None,
            })?;
            let corp_owner =
                resolve_orbital_corp_owner(&ctx.sde, snap, st.owner_corp_id, it.owner_id);
            let ownership_ok = match corp_owner {
                Some(owner_corp) => {
                    char_corp == owner_corp
                        && st.owner_corp_id == char_corp
                        && snap.corporations.contains_key(&owner_corp)
                        && (!is_player_corp_owner(&ctx.sde, snap, it.owner_id)
                            || it.owner_id == char_corp)
                }
                None => {
                    st.owner_corp_id == char_corp
                        && (it.owner_id == char_corp || it.owner_id == char_id)
                }
            };
            if !ownership_ok {
                return Err(BridgeRpcError {
                    code: "OrbitalOwnershipDenied".into(),
                    message: format!("Corporation {char_corp} does not own orbital {orbital_id}"),
                    client_error: None,
                });
            }
            if st.type_id != 3962 {
                return Err(BridgeRpcError {
                    code: "OrbitalAlreadyUpgraded".into(),
                    message: format!("Orbital {orbital_id} is not an un-upgraded gantry"),
                    client_error: None,
                });
            }
            if st.solar_system_id != sys_id {
                return Err(BridgeRpcError {
                    code: "OrbitalWrongSystem".into(),
                    message: format!(
                        "Orbital {orbital_id} is in solar system {}, not {sys_id}",
                        st.solar_system_id
                    ),
                    client_error: None,
                });
            }
            if !life::is_in_space_structure_state(&st.state) {
                return Err(BridgeRpcError {
                    code: "InvalidOrbitalState".into(),
                    message: format!("Orbital {orbital_id} is in invalid state '{}'", st.state),
                    client_error: None,
                });
            }
            let dist = ship_pos.distance(glam::DVec3::from_array(st.position));
            if dist > 10_000.0 {
                return Err(BridgeRpcError {
                    code: "OrbitalOutOfRange".into(),
                    message: format!(
                        "Ship {ship_id} is {dist:.0}m from orbital {orbital_id} (max 10,000m)"
                    ),
                    client_error: None,
                });
            }
            (it.type_id, it.location_id)
        };
        let target_tid = ctx
            .sde
            .types
            .get(&cur_tid)
            .and_then(|t| t.default_attributes.get(&1771).copied())
            .map(|v| v as u32)
            .filter(|tid| {
                ctx.sde
                    .types
                    .get(tid)
                    .is_some_and(|t| t.category_id == 46 && matches!(t.group_id, 1025 | 1106))
            })
            .unwrap_or(2233);
        let is_valid_upgrade_item = |u: &eve_db::InventoryItemRecord| -> bool {
            let opts = eve_db::ConsumeExactOptions::for_owner_exact(
                (u.owner_id == char_id).then_some(char_id),
                u.owner_id,
                eve_db::ItemClassPolicy::ExactAssembledItem,
            );
            (u.type_id == target_tid || u.type_id == 2233 || u.type_id == 3963)
                && u.location_id == ship_id
                && u.flag == eve_db::InventoryFlag::Cargo
                && (u.owner_id == char_id || u.owner_id == char_corp)
                && u.quantity >= 1
                && snap.validate_item_for_consumption(u, &opts).is_ok()
        };
        let up_item_opt = if let Some(arg_iid) = upgrade_item_arg.filter(|&id| id != planet_id) {
            let u = snap.items.get(&arg_iid).ok_or_else(|| BridgeRpcError {
                code: "CustomsOfficeItemRequired".into(),
                message: format!("Upgrade item {arg_iid} not found"),
                client_error: None,
            })?;
            if !is_valid_upgrade_item(u) {
                return Err(BridgeRpcError {
                    code: "CustomsOfficeItemRequired".into(),
                    message: format!(
                        "Upgrade item {arg_iid} must be an unlocked type {target_tid} owned by caller in active ship cargo"
                    ),
                    client_error: None,
                });
            }
            Some(arg_iid)
        } else {
            snap.items
                .values()
                .filter(|u| is_valid_upgrade_item(u))
                .min_by_key(|u| u.item_id)
                .map(|u| u.item_id)
        };
        let Some(up_iid) = up_item_opt else {
            return Err(BridgeRpcError {
                code: "CustomsOfficeItemRequired".into(),
                message: format!("Upgrading gantry requires item type {target_tid} in active ship cargo"),
                client_error: None,
            });
        };
        if let Some(u_owner) = snap.items.get(&up_iid).map(|u| u.owner_id) {
            snap.consume_exact_item_quantity(
                up_iid,
                1,
                eve_db::ConsumeExactOptions::for_owner_exact(
                    (u_owner == char_id).then_some(char_id),
                    u_owner,
                    eve_db::ItemClassPolicy::ExactAssembledItem,
                ),
            )
            .map_err(|e| err("CustomsOfficeItemLocked", e.to_string()))?;
        }
        if let Some(it) = snap.items.get_mut(&orbital_id) {
            it.type_id = target_tid;
            if is_player_corporation(&ctx.sde, char_corp) {
                it.owner_id = char_corp;
            }
            it.version += 1;
        }
        if let Some(st) = snap.structures.get_mut(&orbital_id) {
            st.type_id = target_tid;
            st.state = "ShieldVulnerable".into();
            st.shield_hp = 10_000_000.0;
            st.armor_hp = 2_500_000.0;
            st.hull_hp = 2_000_000.0;
        }
        let cfg = OrbitalCustomsSettings {
            planet_id,
            orbital_type_id: target_tid,
            owner_corp_id: char_corp,
            ..Default::default()
        };
        save_orbital_settings(snap, orbital_id, &cfg);
        Ok((target_tid, planet_id))
    })?;

    Ok(PyRep::keyval([
        ("orbitalID", PyRep::Integer(orbital_id)),
        ("planetID", PyRep::Integer(pid)),
        ("typeID", PyRep::Integer(i64::from(tid))),
        ("state", PyRep::String("ShieldVulnerable".into())),
    ]))
}

pub fn handle_anchor_orbital(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(sys_id) = session.solar_system_id else {
        return Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solarSystemID".into(),
            client_error: None,
        });
    };
    let (_, is_thera, is_shattered, _) =
        crate::services::space_destiny::system_wormhole_profile(sys_id);
    if is_thera || is_shattered {
        return Err(BridgeRpcError {
            code: "AnchoringDisallowedInTheraOrShattered".into(),
            message: format!(
                "Anchoring starbases or orbitals is disallowed in Thera or shattered wormhole system {sys_id}"
            ),
            client_error: None,
        });
    }
    let item_id = args.first().and_then(|a| a.as_i64()).ok_or_else(|| BridgeRpcError {
        code: "MissingArgument".into(),
        message: "AnchorOrbital requires an orbital itemID".into(),
        client_error: None,
    })?;

    let is_gantry = ctx.db.with_snapshot(|snap| {
        snap.items.get(&item_id).is_some_and(|it| {
            it.type_id == 3962
                || ctx
                    .sde
                    .types
                    .get(&it.type_id)
                    .is_some_and(|t| t.group_id == 1106 && t.category_id == 46)
        })
    });
    if !is_gantry {
        return Err(BridgeRpcError {
            code: "StarbaseRemoved".into(),
            message: "Legacy POS starbases and control towers are superseded by Upwell structures in V24.01".into(),
            client_error: None,
        });
    }
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Must be undocked in space to anchor an orbital structure".into(),
            client_error: None,
        });
    }

    let sys_sec = ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(1.0);
    if sys_sec >= 0.45 && sys_id < 31_000_000 {
        return Err(BridgeRpcError {
            code: "CannotAnchorOrbitalInHighSec".into(),
            message: format!("Customs Office Gantry cannot be anchored in high-sec system {sys_id}"),
            client_error: None,
        });
    }

    ctx.db.with_snapshot(|snap| {
        crate::services::structure_anchoring_rules::validate_pochven_customs_office_standing(
            snap, char_id, sys_id, &ctx.sde,
        )
    })?;

    let char_corp = ctx.db.with_snapshot(|snap| -> Result<i64, BridgeRpcError> {
        let corp_id = snap
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        if !is_player_corporation(&ctx.sde, corp_id) || !snap.corporations.contains_key(&corp_id) {
            return Err(BridgeRpcError {
                code: "CrpAccessDenied".into(),
                message: format!("Character {char_id} is in NPC corporation {corp_id}; only player corporations may anchor orbitals"),
                client_error: None,
            });
        }
        let req_roles = eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER;
        let (is_ceo, roles) =
            snap.effective_corp_roles_at_db(corp_id, char_id, None, ctx.now_unix());
        let has_role = session.has_gm_role()
            || is_ceo
            || (roles & req_roles) != 0;
        if !has_role {
            return Err(BridgeRpcError {
                code: "CrpAccessDenied".into(),
                message: "Anchoring an orbital requires Director or Station Manager corporation role".into(),
                client_error: None,
            });
        }
        Ok(corp_id)
    })?;

    let ship_id = session.ship_id.ok_or_else(|| BridgeRpcError {
        code: "NoActiveShip".into(),
        message: "Anchoring an orbital requires an active ship in space".into(),
        client_error: None,
    })?;
    let ship_pos = ctx
        .systems
        .get_ball_position_sync(sys_id, ship_id)
        .ok_or_else(|| {
            BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(sys_id),
                "AnchorOrbital",
                "Active ship must be spawned in space to anchor an orbital",
            )
        })?;
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        crate::services::nav_warp_interdiction::enforce_ship_warp_command_sync_in_system(
            &sys_handle,
            ship_id,
            eve_proto::WarpCommand::AnchorStructureOrOrbital,
            "AnchorOrbital",
        )?;
    }

    let planets_in_sys: Vec<_> = ctx
        .sde
        .celestials_in_system(sys_id)
        .into_iter()
        .filter(|c| c.group_id == 7)
        .collect();
    let target_planet = if let Some(explicit_pid) = args.get(1).and_then(|a| a.as_i64()) {
        planets_in_sys
            .into_iter()
            .find(|c| c.celestial_id == explicit_pid)
            .ok_or_else(|| BridgeRpcError {
                code: "InvalidOrbitalPlanet".into(),
                message: format!("Celestial {explicit_pid} is not a planet in solar system {sys_id}"),
                client_error: None,
            })?
    } else {
        planets_in_sys
            .into_iter()
            .min_by(|a, b| {
                (a.position - ship_pos)
                    .length_squared()
                    .partial_cmp(&(b.position - ship_pos).length_squared())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .ok_or_else(|| BridgeRpcError {
                code: "InvalidOrbitalPlanet".into(),
                message: format!("Solar system {sys_id} has no anchorable planets"),
                client_error: None,
            })?
    };
    let dist = (ship_pos - target_planet.position).length();
    let max_dist = target_planet.radius + 100_000_000.0;
    if dist > max_dist {
        return Err(BridgeRpcError {
            code: "OrbitalOutOfRange".into(),
            message: format!(
                "Ship is {dist:.0}m from planet {} (must be within {max_dist:.0}m to anchor orbital)",
                target_planet.celestial_id
            ),
            client_error: None,
        });
    }
    let planet_id = target_planet.celestial_id;

    let (orbital_id, tid, pid) =
        ctx.db.try_with_mut_snapshot(|snap| {
            if snap
                .structures
                .get(&item_id)
                .is_some_and(|st| life::is_in_space_structure_state(&st.state))
            {
                return Err(err(
                    "AlreadyAnchored",
                    format!("Orbital structure {item_id} is already anchored in space"),
                ));
            }
            let tag = format!("Orbital:{planet_id}");
            if snap.structures.values().any(|st| {
                st.solar_system_id == sys_id
                    && life::is_in_space_structure_state(&st.state)
                    && st.name == tag
            }) {
                return Err(err(
                    "PlanetAlreadyHasOrbital",
                    format!("Planet {planet_id} already has an anchored orbital"),
                ));
            }
            let it_snapshot = snap.items.get(&item_id).cloned().ok_or_else(|| {
                err("ItemNotFound", format!("Gantry item {item_id} not found"))
            })?;
            if it_snapshot.owner_id != char_corp && it_snapshot.owner_id != char_id {
                return Err(err(
                    "NotItemOwner",
                    format!("Character {char_id} does not own item {item_id}"),
                ));
            }
            if snap.is_item_or_ancestor_locked_or_impounded(item_id)
                || snap.is_item_locked_in_contract_or_job(item_id)
            {
                return Err(err(
                    "ItemLocked",
                    format!("Gantry item {item_id} is locked and cannot be anchored"),
                ));
            }
            if it_snapshot.location_id != ship_id
                || it_snapshot.flag != eve_db::InventoryFlag::Cargo
            {
                return Err(err(
                    "ItemNotInCargo",
                    format!(
                        "Gantry item {item_id} must be in the cargo hold of active ship {ship_id}"
                    ),
                ));
            }
            if it_snapshot.quantity < 1 {
                return Err(err(
                    "InvalidQuantity",
                    format!(
                        "Gantry item {item_id} has invalid quantity {}",
                        it_snapshot.quantity
                    ),
                ));
            }
            let tid = it_snapshot.type_id;
            let orbital_id = if it_snapshot.quantity == 1 {
                let it = snap.items.get_mut(&item_id).ok_or_else(|| {
                    err("ItemNotFound", format!("Gantry item {item_id} not found"))
                })?;
                it.owner_id = char_corp;
                it.location_id = planet_id;
                it.flag = eve_db::InventoryFlag::None;
                it.quantity = 1;
                it.singleton = true;
                it.version = it.version.saturating_add(1);
                item_id
            } else {
                let it = snap.items.get_mut(&item_id).ok_or_else(|| {
                    err("ItemNotFound", format!("Gantry item {item_id} not found"))
                })?;
                it.quantity -= 1;
                it.singleton = false;
                it.version = it.version.saturating_add(1);
                snap.next_entity_id += 1;
                let new_orbital_id = snap.next_entity_id;
                let new_orbital = eve_db::InventoryItemRecord {
                    item_id: new_orbital_id,
                    type_id: tid,
                    owner_id: char_corp,
                    location_id: planet_id,
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                };
                snap.items.insert(new_orbital_id, new_orbital);
                new_orbital_id
            };
            snap.structures.insert(
                orbital_id,
                eve_db::UpwellStructureRecord {
                    structure_id: orbital_id,
                    type_id: tid,
                    owner_corp_id: char_corp,
                    solar_system_id: sys_id,
                    name: tag,
                    position: ship_pos.to_array(),
                    state: "ShieldVulnerable".into(),
                    quantum_core_installed: true,
                    fuel_blocks: 1_000,
                    shield_hp: 500_000.0,
                    armor_hp: 500_000.0,
                    hull_hp: 300_000.0,
                    reinforced_until_unix: 0,
                    last_damage_tick: 0,
                    last_damage_unix: 0,
                    self_destruct_at_unix: None,
                },
            );
            Ok((orbital_id, tid, planet_id))
        })?;

    Ok(PyRep::keyval([
        ("itemID", PyRep::Integer(orbital_id)),
        ("orbitalID", PyRep::Integer(orbital_id)),
        ("planetID", PyRep::Integer(pid)),
        ("typeID", PyRep::Integer(i64::from(tid))),
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
        ("state", PyRep::String("Anchored".into())),
    ]))
}

pub fn handle_unanchor_orbital(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let item_id = args
        .first()
        .and_then(|a| a.as_i64())
        .filter(|&id| id > 0)
        .ok_or_else(|| err("InvalidOrbitalID", "UnanchorOrbital requires orbital itemID"))?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err(
            "NotInSpace",
            "UnanchorOrbital requires caller to be undocked in space",
        ));
    }
    let sys_id = session.solar_system_id.ok_or_else(|| {
        err(
            "NotInSpace",
            "UnanchorOrbital requires active solar system session",
        )
    })?;
    let ship_id_opt = session.ship_id.filter(|&id| id > 0);
    // Lock Hierarchy: resolve ship ball coordinates and evaluated ship cargo capacity outside DB lock.
    let ship_pos_opt = ship_id_opt
        .and_then(|sid| ctx.systems.get_ball_position_sync(sys_id, sid));
    let eval_cargo_cap = ship_id_opt.and_then(|sid| {
        ctx.get_or_rebuild_ship_fitting(char_id, sid)
            .ok()
            .map(|f| {
                f.evaluated_context(&ctx.sde)
                    .ship
                    .get_attribute(eve_sde::attr_ids::CAPACITY, &ctx.sde)
            })
            .filter(|&c| c > 0.0)
    });
    let now_unix = ctx.now_unix();

    let new_item = ctx.db.try_with_mut_snapshot(
        |snap| -> Result<eve_db::InventoryItemRecord, BridgeRpcError> {
            let it_snapshot = snap
                .items
                .get(&item_id)
                .cloned()
                .ok_or_else(|| err("OrbitalNotFound", format!("Orbital item {item_id} not found")))?;
            let is_orbital_type = matches!(it_snapshot.type_id, 2233 | 3962 | 4318)
                || ctx
                    .sde
                    .types
                    .get(&it_snapshot.type_id)
                    .is_some_and(|t| matches!(t.group_id, 1025 | 1106) && t.category_id == 46);
            if !is_orbital_type {
                return Err(err(
                    "InvalidOrbitalType",
                    format!(
                        "Item {item_id} (type {}) is not an orbital structure",
                        it_snapshot.type_id
                    ),
                ));
            }
            if !it_snapshot.singleton || it_snapshot.quantity != 1 {
                return Err(err(
                    "InvalidOrbitalState",
                    format!("Orbital {item_id} must be an assembled singleton structure"),
                ));
            }
            if snap.is_item_or_ancestor_locked_or_impounded(item_id)
                || snap.is_item_locked_in_contract_or_job(item_id)
            {
                return Err(err(
                    "ItemLocked",
                    format!("Orbital item {item_id} is locked and cannot be unanchored"),
                ));
            }

            let st = snap.structures.get(&item_id).ok_or_else(|| {
                err(
                    "OrbitalNotAnchored",
                    format!("Orbital {item_id} is not an anchored structure in space"),
                )
            })?;
            if !matches!(
                it_snapshot.flag,
                eve_db::InventoryFlag::None | eve_db::InventoryFlag::Unlocked
            ) || (it_snapshot.location_id != i64::from(st.solar_system_id)
                && !(40_000_000..50_000_000).contains(&it_snapshot.location_id))
            {
                return Err(err(
                    "OrbitalNotAnchored",
                    format!("Orbital {item_id} is not anchored in space"),
                ));
            }
            if st.solar_system_id != sys_id {
                return Err(err(
                    "NotInSameSystem",
                    format!(
                        "Orbital is located in system {}, caller in {sys_id}",
                        st.solar_system_id
                    ),
                ));
            }
            if !life::is_in_space_structure_state(&st.state)
                || st.self_destruct_at_unix.is_some()
            {
                return Err(err(
                    "InvalidOrbitalState",
                    format!(
                        "Orbital {item_id} cannot be unanchored in state '{}'",
                        st.state
                    ),
                ));
            }
            if st.state == "Reinforced" || st.reinforced_until_unix > now_unix {
                return Err(err(
                    "InvalidOrbitalState",
                    format!("Orbital {item_id} cannot be unanchored while reinforced"),
                ));
            }

            let st_pos = glam::DVec3::from_array(st.position);
            let st_corp_owner =
                is_player_corporation(&ctx.sde, st.owner_corp_id).then_some(st.owner_corp_id);
            let corp_owner =
                resolve_orbital_corp_owner(&ctx.sde, snap, st.owner_corp_id, it_snapshot.owner_id);
            let planet_opt = st
                .name
                .strip_prefix("Orbital:")
                .and_then(|s| s.parse::<i64>().ok());

            let char_corp = snap
                .characters
                .get(&char_id)
                .map(|c| c.corporation_id)
                .unwrap_or(0);
            if let Some(owner_corp) = corp_owner {
                if char_corp != owner_corp {
                    return Err(err(
                        "NotOrbitalOwner",
                        format!("Character {char_id} is not authorized to unanchor orbital {item_id}"),
                    ));
                }
                let (is_ceo, roles) = snap.effective_corp_roles_at_db(
                    owner_corp,
                    char_id,
                    None,
                    now_unix,
                );
                let req_roles = eve_db::corp_roles::ROLE_DIRECTOR
                    | eve_db::corp_roles::ROLE_STATION_MANAGER;
                let has_role = snap.corporations.contains_key(&owner_corp)
                    && (is_ceo || (roles & req_roles) != 0);
                if !has_role {
                    return Err(err(
                        "RoleNotAuthorized",
                        "Unanchoring corporate orbital structures requires Director, Station Manager, or CEO role",
                    ));
                }
            } else if it_snapshot.owner_id != char_id {
                return Err(err(
                    "NotOrbitalOwner",
                    format!("Character {char_id} is not authorized to unanchor orbital {item_id}"),
                ));
            }

            let ship_id = ship_id_opt.ok_or_else(|| {
                err(
                    "NoActiveShip",
                    "UnanchorOrbital requires an active ship in space",
                )
            })?;
            let ship_pos = ship_pos_opt.ok_or_else(|| {
                BridgeRpcError::ship_not_in_space(
                    ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "UnanchorOrbital",
                    format!("Active ship {ship_id} must be spawned in space to unanchor orbital {item_id}"),
                )
            })?;
            let dist = (ship_pos - st_pos).length();
            if dist > 5000.0 {
                return Err(err(
                    "OrbitalOutOfRange",
                    format!("Ship is {dist:.1} m from orbital {item_id} (must be <= 5000 m)"),
                ));
            }
            let ship_item = snap
                .items
                .get(&ship_id)
                .filter(|sh| sh.owner_id == char_id && sh.location_id == i64::from(sys_id))
                .ok_or_else(|| {
                    BridgeRpcError::ship_not_in_space(
                        ship_id,
                        Some(char_id),
                        Some(sys_id),
                        "UnanchorOrbital",
                        format!("Active ship {ship_id} is not in solar system {sys_id}"),
                    )
                })?;
            let ship_type = ctx.sde.types.get(&ship_item.type_id).ok_or_else(|| {
                BridgeRpcError::ship_not_in_space(
                    ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "UnanchorOrbital",
                    format!("Active ship type {} not found in SDE", ship_item.type_id),
                )
            })?;
            let cargo_flag_u16 = eve_db::InventoryFlag::Cargo as u16;
            let hold_capacity = crate::services::fitting_saved_apply::get_ship_hold_capacity(
                cargo_flag_u16,
                ship_type,
                eval_cargo_cap,
            );
            let orbital_vol = ctx
                .sde
                .types
                .get(&it_snapshot.type_id)
                .map(|t| t.volume.max(0.0))
                .unwrap_or(0.0)
                * f64::from(it_snapshot.quantity.max(1));
            let used_vol: f64 = snap
                .items
                .values()
                .filter(|i| {
                    i.location_id == ship_id
                        && i.flag == eve_db::InventoryFlag::Cargo
                        && i.item_id != item_id
                })
                .map(|i| {
                    crate::services::fitting_containers_ships::effective_item_unit_volume(
                        &ctx.sde, i,
                    ) * f64::from(i.quantity.max(1))
                })
                .sum();
            if used_vol + orbital_vol > hold_capacity + 1e-4 {
                return Err(crate::services::inventory_fitting::ship_hold_capacity_error(
                    cargo_flag_u16,
                    hold_capacity,
                    used_vol,
                    orbital_vol,
                ));
            }

            snap.structures.remove(&item_id);
            snap.structure_vulnerability_windows.remove(&item_id);
            snap.sp6_lifecycle.space_object_meta.remove(&item_id);
            snap.item_positions.remove(&item_id);
            snap.owner_notes
                .remove(&orbital_settings_note_id(item_id));
            if let Some(pid) = planet_opt {
                snap.owner_notes
                    .remove(&orbital_settings_note_id(pid));
                if let Some(corp_id) = st_corp_owner {
                    if let Some(offices) = snap.corp_customs_offices.get_mut(&corp_id) {
                        offices.retain(|o| o.office_id != item_id && o.office_id != pid);
                    }
                }
            }

            let it = snap.items.get_mut(&item_id).ok_or_else(|| {
                err("OrbitalNotFound", format!("Orbital item {item_id} not found"))
            })?;
            it.owner_id = char_id;
            it.location_id = ship_id;
            it.flag = eve_db::InventoryFlag::Cargo;
            it.singleton = false;
            it.version = it.version.saturating_add(1);
            Ok(it.clone())
        },
    )?;

    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        sys_handle.try_remove_ball(item_id);
    }

    Ok(PyRep::keyval([
        ("itemID", PyRep::Integer(item_id)),
        ("typeID", PyRep::Integer(i64::from(new_item.type_id))),
        ("ownerID", PyRep::Integer(new_item.owner_id)),
        ("quantity", PyRep::Integer(i64::from(new_item.quantity))),
        ("state", PyRep::String("Unanchored".into())),
    ]))
}

#[allow(clippy::too_many_arguments)]
fn build_structure_dir_entry(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    session: &SessionState,
    ext: &StructureExtendedState,
    st: &eve_db::UpwellStructureRecord,
    now: u64,
    char_id: i64,
    caller_corp: i64,
    has_acl_access: bool,
) -> PyRep {
    let can_view_services = caller_corp == st.owner_corp_id || has_acl_access;
    let online_types = if can_view_services {
        life::online_service_type_ids(ctx, snap, st.structure_id)
    } else {
        Vec::new()
    };
    let services: Vec<(PyRep, PyRep)> = online_types
        .iter()
        .filter_map(|&tid| structure_upwell_ops::service_id_for_module_type(tid).map(|svc_id| (PyRep::Integer(svc_id), PyRep::Integer(1))))
        .collect();
    let power = life::power_state(ctx, snap, ext, st, now);
    let (hour, day) = snap
        .structure_vulnerability_windows
        .get(&st.structure_id)
        .copied()
        .or_else(|| snap.corp_governance.get(&st.owner_corp_id).map(|g| (u64::from(g.reinforce_hour), 5)))
        .unwrap_or((18, 5));
    let is_corp_manager = caller_corp == st.owner_corp_id && has_structure_manager_role(snap, session, char_id, caller_corp);
    let hacked_reveal = ext.hacked_reinforce_reveals.get(&st.structure_id).is_some_and(|s| s.contains(&char_id));
    let can_see_reinforce = caller_corp == st.owner_corp_id || hacked_reveal;
    let can_see_pending = is_corp_manager || hacked_reveal;
    let pending = ext.pending_reinforce_schedule.get(&st.structure_id).copied();
    let upkeep_state = life::upkeep_state_wire_code(power);
    let mut war_ids: Vec<i64> = snap
        .wars
        .values()
        .filter(|w| {
            w.active
                && snap.war_state.wars.get(&w.war_id).is_some_and(|meta| {
                    meta.war_hq_id == Some(st.structure_id)
                        && meta.finish_at_unix.is_none_or(|f| f > now)
                })
        })
        .map(|w| w.war_id)
        .collect();
    war_ids.sort_unstable();
    let fuel_expires = if is_corp_manager {
        life::estimated_fuel_expires_unix(ctx, snap, st, now)
            .map(|t| PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(t)))
            .unwrap_or(PyRep::None)
    } else {
        PyRep::None
    };
    let timer_end = if st.reinforced_until_unix > now {
        PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(st.reinforced_until_unix))
    } else {
        PyRep::None
    };
    let unanchoring = if can_see_reinforce {
        ext.unanchoring_until_unix
            .get(&st.structure_id)
            .copied()
            .filter(|&u| u > now)
            .map(|u| PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(u)))
            .unwrap_or(PyRep::None)
    } else {
        PyRep::None
    };
    let liquid_ozone_qty = if is_corp_manager
        && st.type_id == structure_ansiblex_navigation::ANSIBLEX_TYPE_ID
    {
        let qty: i64 = snap
            .items
            .values()
            .filter(|i| {
                i.location_id == st.structure_id
                    && super::structure_acl_defense_rules::is_structure_fuel_flag(i.flag)
                    && i.type_id == structure_ansiblex_navigation::LIQUID_OZONE_TYPE_ID
                    && i.quantity > 0
            })
            .map(|i| i64::from(i.quantity))
            .fold(0_i64, i64::saturating_add);
        PyRep::Integer(qty)
    } else {
        PyRep::None
    };
    let r_hour = if can_see_reinforce { PyRep::Integer(hour as i64) } else { PyRep::None };
    let r_day = if can_see_reinforce { PyRep::Integer(day as i64) } else { PyRep::None };
    let nr_hour = if can_see_pending { pending.map_or(PyRep::None, |(nh, _, _)| PyRep::Integer(nh as i64)) } else { PyRep::None };
    let nr_day = if can_see_pending { pending.map_or(PyRep::None, |(_, nd, _)| PyRep::Integer(nd as i64)) } else { PyRep::None };
    let nr_apply_ft = if can_see_pending {
        pending.map_or(PyRep::None, |(_, _, at)| PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(at)))
    } else {
        PyRep::None
    };
    PyRep::keyval([
        ("structureID", PyRep::Integer(st.structure_id)),
        ("typeID", PyRep::Integer(i64::from(st.type_id))),
        ("ownerID", PyRep::Integer(st.owner_corp_id)),
        ("solarSystemID", PyRep::Integer(i64::from(st.solar_system_id))),
        ("itemName", PyRep::String(st.name.clone())),
        ("state", PyRep::Integer(life::structure_state_wire_code(&st.state))),
        ("upkeepState", PyRep::Integer(upkeep_state)),
        ("powerState", PyRep::String(power.as_str().into())),
        ("profileID", if is_corp_manager { ext.structure_profile_id.get(&st.structure_id).copied().map(PyRep::Integer).unwrap_or(PyRep::None) } else { PyRep::None }),
        ("fuelBlocks", if is_corp_manager { PyRep::Integer(i64::from(st.fuel_blocks)) } else { PyRep::None }),
        ("fuelExpires", fuel_expires),
        ("timerEnd", timer_end),
        ("unanchoring", unanchoring),
        ("liquidOzoneQty", liquid_ozone_qty),
        ("wars", PyRep::List(war_ids.into_iter().map(PyRep::Integer).collect())),
        ("services", PyRep::Dict(services)),
        ("onlineServiceTypeIDs", PyRep::List(online_types.into_iter().map(|t| PyRep::Integer(i64::from(t))).collect())),
        ("inSpace", PyRep::Bool(life::is_in_space_structure_state(&st.state))),
        ("reinforceHour", r_hour.clone()),
        ("reinforceWeekday", r_day.clone()),
        ("nextReinforceHour", nr_hour.clone()),
        ("nextReinforceWeekday", nr_day.clone()),
        ("applyAfterUnix", if can_see_pending { pending.map_or(PyRep::None, |(_, _, at)| PyRep::Integer(at as i64)) } else { PyRep::None }),
        ("reinforce_hour", r_hour),
        ("reinforce_weekday", r_day),
        ("next_reinforce_hour", nr_hour),
        ("next_reinforce_weekday", nr_day),
        ("next_reinforce_apply", nr_apply_ft),
    ])
}

pub(crate) fn handle_get_structures(ctx: &ServerContext, session: &mut SessionState, corp_only: bool) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    structure_upwell_ops::sync_pending_profiles_in_ctx(ctx);
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        let ext = load_ext_state(snap);
        let mut list: Vec<(&eve_db::UpwellStructureRecord, bool)> = snap
            .structures
            .values()
            .filter_map(|s| {
                if !life::is_in_space_structure_state(&s.state) {
                    return None;
                }
                let has_acl = structure_upwell_ops::evaluate_character_structure_access_in_snap_at(snap, s.structure_id, char_id, Some(now));
                if s.owner_corp_id == caller_corp || (!corp_only && has_acl) {
                    Some((s, has_acl))
                } else {
                    None
                }
            })
            .collect();
        list.sort_by_key(|(s, _)| s.structure_id);
        Ok(PyRep::Dict(
            list.into_iter()
                .map(|(st, has_acl)| (PyRep::Integer(st.structure_id), build_structure_dir_entry(ctx, snap, session, &ext, st, now, char_id, caller_corp, has_acl)))
                .collect(),
        ))
    })
}

pub(crate) fn handle_get_structure_info(ctx: &ServerContext, session: &mut SessionState, args: &[PyRep]) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let structure_id = args.first().and_then(|a| a.as_i64()).or(session.structure_id).ok_or_else(|| err("MissingStructureId", "GetStructureInfo requires structureID"))?;
    structure_upwell_ops::sync_pending_profiles_in_ctx(ctx);
    let now = ctx.now_unix();
    ctx.db.with_snapshot(|snap| {
        let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        let Some(st) = snap
            .structures
            .get(&structure_id)
            .filter(|s| life::is_in_space_structure_state(&s.state))
        else {
            return Ok(PyRep::None);
        };
        let has_acl = structure_upwell_ops::evaluate_character_structure_access_in_snap_at(snap, structure_id, char_id, Some(now));
        if caller_corp != st.owner_corp_id && session.solar_system_id != Some(st.solar_system_id) && !has_acl {
            return Err(err("StructureAccessDenied", format!("Character {char_id} lacks access to structure {structure_id}")));
        }
        let ext = load_ext_state(snap);
        Ok(build_structure_dir_entry(ctx, snap, session, &ext, st, now, char_id, caller_corp, has_acl))
    })
}

/// Enforces V24 station service standing gates loaded from `res:/staticdata/stationstandingsrestrictions.fsdbinary`.
pub fn check_station_service_standing(
    ctx: &ServerContext,
    char_id: i64,
    station_id: i64,
    raw_service_id: i64,
    service_id: u32,
    owner_corp: i64,
    owner_fac: Option<i64>,
) -> Result<(), BridgeRpcError> {
    let restrictions = ctx
        .sde
        .load_cfsd_nested("res:/staticdata/stationstandingsrestrictions.fsdbinary")
        .map_err(|e| BridgeRpcError {
            code: "StaticDataUnavailable".into(),
            message: format!("Failed to load station standings restrictions: {e}"),
            client_error: None,
        })?;

    let service_key = service_id.to_string();
    let corp_key = owner_corp.to_string();
    let gate = if let Some(entry) = restrictions.get(&corp_key) {
        entry
            .get("services")
            .and_then(|svcs| svcs.get(&service_key))
            .and_then(|v| v.as_f64())
            .map(|min_st| (owner_corp, min_st))
    } else {
        owner_fac.and_then(|fid| {
            restrictions
                .get(&fid.to_string())
                .and_then(|entry| entry.get("services"))
                .and_then(|svcs| svcs.get(&service_key))
                .and_then(|v| v.as_f64())
                .map(|min_st| (fid, min_st))
        })
    };

    let Some((gate_entity_id, min_standing)) = gate else {
        return Ok(());
    };

    let eff_standing = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id);
        let raw = ch
            .and_then(|c| c.standings.get(&gate_entity_id).copied())
            .unwrap_or(0.0);
        let has_entry = ch.is_some_and(|c| c.standings.contains_key(&gate_entity_id));
        let (eff, _, _, _) =
            crate::services::agents_missions::agents_standings_arcs::compute_effective_standing_breakdown(
                ctx,
                snap,
                char_id,
                gate_entity_id,
                raw,
                has_entry,
            );
        eff
    });

    if eff_standing + 1e-9 < min_standing {
        return Err(BridgeRpcError {
            code: "StandingTooLowForStationService".into(),
            message: format!(
                "Character {char_id} standing {eff_standing:.2} with {gate_entity_id} is below required {min_standing:.2} for service {raw_service_id} at station {station_id}"
            ),
            client_error: None,
        });
    }
    Ok(())
}

/// Validates Upwell structure docking eligibility, state, profile/group/standing ACL, and V24 hull
/// size matrix (`feat:structures.docking-acl`), returning the structure's position in space.
pub(crate) fn resolve_upwell_dock_target(
    ctx: &ServerContext,
    dock_id: i64,
    sys_id: u32,
    char_id: i64,
    ship_type_id: u32,
    ship_group_id: u32,
) -> Result<glam::DVec3, BridgeRpcError> {
    structure_lifecycle::sync_all_structures(ctx);
    let Some(st) = ctx.db.with_snapshot(|snap| snap.structures.get(&dock_id).cloned()) else {
        return Err(err("StructureNotFound", format!("Structure {dock_id} does not exist")));
    };
    if st.solar_system_id != sys_id {
        return Err(err(
            "DockTargetWrongSystem",
            format!("Structure {dock_id} is in system {}, but pilot is in {sys_id}", st.solar_system_id),
        ));
    }
    if st.state == "Destroyed" {
        return Err(err("StructureDestroyed", format!("Structure {dock_id} is destroyed")));
    }
    let st_group_id = ctx.sde.types.get(&st.type_id).map(|t| t.group_id).unwrap_or(0);
    // Allowlist dockable Upwell structure classes only (1657=Citadel, 1404=Engineering Complex,
    // 1406=Refinery) plus Havoc Pirate Insurgency FOBs (group 4644, types 79172/78260, gated
    // to the matching pirate militia by `check_docking_allowed`); deny NPC Stronghold FOBs
    // (46363/46364), FW hubs (32226), FLEX, orbital skyhooks, Metenox, and depots (#569).
    let is_pirate_insurgency_fob =
        st_group_id == 4644 || matches!(st.type_id, 79_172 | 78_260);
    if is_pirate_insurgency_fob {
        crate::services::fw_gameplay::check_docking_allowed(ctx, char_id, sys_id, dock_id, true)?;
    }
    let is_dockable_upwell_group =
        matches!(st_group_id, 1657 | 1404 | 1406) || is_pirate_insurgency_fob;
    let is_explicit_non_dockable_type = matches!(
        st.type_id,
        35_840 | 35_841 | 37_534 | 81_826 | 2_233 | 3_962 | 46_363 | 46_364 | 32_226
    );
    if !is_dockable_upwell_group || is_explicit_non_dockable_type {
        return Err(err(
            "StructureDoesNotAllowDocking",
            format!("Structure {} (type {}, group {}) does not allow ship docking", dock_id, st.type_id, st_group_id),
        ));
    }
    if matches!(st.state.as_str(), "Unanchored" | "AnchorVulnerable" | "Anchoring") {
        return Err(BridgeRpcError::structure_not_dockable(
            dock_id,
            st.state.as_str(),
            format!("Structure {dock_id} is in state '{}' and cannot be docked at", st.state),
        ));
    }
    if let Err(e) = ctx.db.with_snapshot(|snap| {
        super::structure_acl_defense_rules::verify_structure_docking_acl(ctx, snap, dock_id, char_id)
    }) {
        return Err(e);
    }
    // Freighters (513) and Jump Freighters (902) dock at standard Upwell hulls, while
    // `ballparkCommon/docking.pyj:CanDock` (`res:/staticdata/graphiclocations.fsdbinary`)
    // governs directional undock locator categories and Pirate FOB freighter exclusions.
    // parity: sde:res:/staticdata/graphiclocations.fsdbinary
    let ship_type_id = if ctx.sde.types.get(&ship_type_id).map(|t| t.group_id) == Some(ship_group_id) {
        ship_type_id
    } else {
        ctx.db
            .with_snapshot(|s| {
                s.characters
                    .get(&char_id)
                    .and_then(|c| s.items.get(&c.active_ship_id))
                    .map(|i| i.type_id)
            })
            .unwrap_or(ship_type_id)
    };
    let is_capital_ship = matches!(ship_group_id, 30 | 485 | 547 | 659 | 883 | 1538 | 4594);
    let is_supercapital_ship = matches!(ship_group_id, 30 | 659);
    let is_rorqual = ship_type_id == 28_352 || ship_group_id == 883;
    let hull_class_allowed = match st.type_id {
        35_834 | 40_340 => true,
        35_833 | 47_512..=47_516 | 35_827 => !is_supercapital_ship,
        35_836 => !is_capital_ship || is_rorqual,
        35_832 | 35_825 | 35_826 | 35_835 => !is_capital_ship,
        _ => match structure_lifecycle::structure_profile(ctx, st.type_id).map(|p| p.hull_class) {
            Some(structure_lifecycle::HullClass::XLarge) if st_group_id == 1657 => true,
            Some(structure_lifecycle::HullClass::XLarge) => !is_supercapital_ship,
            Some(structure_lifecycle::HullClass::Large) if st_group_id == 1657 => !is_supercapital_ship,
            _ => !is_capital_ship,
        },
    };
    let hull_allowed = hull_class_allowed
        && ctx
            .sde
            .can_dock_by_graphic_locations(st.type_id, ship_type_id)
            .unwrap_or(true);
    if !hull_allowed {
        return Err(err(
            "ShipTooLargeForStructure",
            format!(
                "Ship type {} (group {}) is too large to dock at structure {} (type {})",
                ship_type_id, ship_group_id, dock_id, st.type_id
            ),
        ));
    }
    Ok(glam::DVec3::from_array(st.position))
}

pub fn load_station_standings_restrictions(sde: &eve_sde::SdeRegistry) -> HashMap<i64, HashMap<u32, f64>> {
    let mut out = HashMap::new();
    if let Ok(table) = sde.load_cfsd_nested("res:/staticdata/stationstandingsrestrictions.fsdbinary") {
        for (entity_str, val) in table {
            let Ok(entity_id) = entity_str.parse::<i64>() else { continue };
            let mut svc_map = HashMap::new();
            if let Some(svcs) = val.get("services").and_then(|v| v.as_object()) {
                for (sid_str, req_val) in svcs {
                    if let (Ok(sid), Some(req)) = (sid_str.parse::<u32>(), req_val.as_f64()) {
                        svc_map.insert(sid, req);
                    }
                }
            }
            out.insert(entity_id, svc_map);
        }
    }
    out
}

pub fn effective_standing_with_skills(raw: f64, diplomacy_lvl: u8, connections_lvl: u8) -> f64 {
    if raw < -1e-9 {
        (raw + (10.0 - raw) * 0.04 * (diplomacy_lvl.min(5) as f64)).clamp(-10.0, 10.0)
    } else if raw > 1e-9 {
        (raw + (10.0 - raw) * 0.04 * (connections_lvl.min(5) as f64)).clamp(-10.0, 10.0)
    } else {
        0.0
    }
}

pub fn validate_npc_station_docking_gate(ctx: &ServerContext, char_id: i64, station_id: i64) -> Result<(), BridgeRpcError> {
    let now_unix = ctx.now_unix();
    if station_id == 60_015_187 {
        let char_war_fac = ctx.db.with_snapshot(|s| s.characters.get(&char_id).and_then(|c| c.war_faction_id));
        if matches!(char_war_fac, Some(500_001..=500_004)) {
            return Err(BridgeRpcError::user_error("FulcrumRefusesEmpireMilitia"));
        }
        let weapons_active = ctx.crimewatch.read().unwrap_or_else(|e| e.into_inner()).states
            .get(&char_id)
            .is_some_and(|s| s.is_weapon_timer_active(now_unix));
        let retribution_active = crate::services::combat_crimewatch::is_disapproval_flag_active(
            ctx,
            char_id,
            now_unix,
        );
        if weapons_active || retribution_active {
            return Err(BridgeRpcError::user_error("FulcrumRefusesTimerActive"));
        }
    }
    if let Some(st) = ctx.sde.stations.get(&station_id) {
        let restrictions = load_station_standings_restrictions(&ctx.sde);
        let req_opt = restrictions
            .get(&st.owner_corporation_id)
            .and_then(|m| m.get(&22).copied())
            .or_else(|| st.owner_faction_id.and_then(|fid| restrictions.get(&fid)?.get(&22).copied()));
        if let Some(req_st) = req_opt {
            let eff = ctx.db.with_snapshot(|snap| {
                let sk = snap.skills.get(&char_id);
                let dip = sk.and_then(|m| m.get(&3357)).map(|s| s.level).unwrap_or(0);
                let con = sk.and_then(|m| m.get(&3359)).map(|s| s.level).unwrap_or(0);
                let ch = snap.characters.get(&char_id);
                let entity = if restrictions.contains_key(&st.owner_corporation_id) {
                    st.owner_corporation_id
                } else {
                    st.owner_faction_id.unwrap_or(st.owner_corporation_id)
                };
                let raw = ch.and_then(|c| c.standings.get(&entity).copied()).unwrap_or(0.0);
                effective_standing_with_skills(raw, dip, con)
            });
            if eff + 1e-9 < req_st {
                return Err(BridgeRpcError {
                    code: "StandingTooLowForStationService".into(),
                    message: format!("Standing {eff:.2} is below required {req_st:.2} to dock at station {station_id}"),
                    client_error: None,
                });
            }
        }
    }
    Ok(())
}

fn paired_station_service_ids(service_id: u32) -> &'static [u32] {
    match service_id {
        1..=3 => &[1, 2, 3],
        5 | 6 => &[5, 6],
        14 | 15 => &[14, 15],
        _ => &[],
    }
}

pub fn evaluate_station_service_standing_gate(
    ctx: &ServerContext,
    char_id: i64,
    station_id: i64,
    raw_service_id: u32,
) -> Result<PyRep, BridgeRpcError> {
    let service_id = if raw_service_id.is_power_of_two() && raw_service_id >= 16 {
        raw_service_id.trailing_zeros() + 1
    } else {
        raw_service_id
    };
    let (owner_corp, owner_fac) = if let Some(st) = ctx.sde.stations.get(&station_id) {
        let offered = crate::services::station_structure::npc_station_offers_service(
            &ctx.sde,
            station_id,
            service_id as i64,
        ) || paired_station_service_ids(service_id).iter().any(|&alt| {
            crate::services::station_structure::npc_station_offers_service(
                &ctx.sde,
                station_id,
                alt as i64,
            )
        });
        if !offered {
            return Err(err(
                "StationServiceUnavailable",
                format!("Station {station_id} does not offer service {service_id}"),
            ));
        }
        (st.owner_corporation_id, st.owner_faction_id)
    } else if let Some(struct_info) = ctx.db.with_snapshot(|s| s.structures.get(&station_id).map(|st| (st.owner_corp_id, None))) {
        struct_info
    } else {
        return Err(err("StationNotFound", format!("Station {station_id} not found in SDE")));
    };

    if station_id == 60_015_187 && matches!(service_id, 23 | 24) {
        let ok = ctx.db.with_snapshot(|snap| {
            let Some(ch) = snap.characters.get(&char_id) else { return false };
            if service_id == 23 {
                snap.corporations.get(&ch.corporation_id).is_some_and(|corp| {
                    snap.characters.get(&corp.ceo_id).and_then(|ceo| ceo.war_faction_id).is_some_and(|f| matches!(f, 500_010 | 500_011))
                        || snap.fw_runtime.corp_war_factions.get(&ch.corporation_id).copied().is_some_and(|f| matches!(f, 500_010 | 500_011))
                })
            } else {
                matches!(ch.war_faction_id, Some(500_010 | 500_011))
                    || snap.fw_runtime.direct_enlisted_chars.get(&char_id).copied().is_some_and(|f| matches!(f, 500_010 | 500_011))
            }
        });
        if !ok {
            return Err(err(
                "StandingTooLowForStationService",
                format!("Service {service_id} at The Fulcrum requires pirate insurgency alignment"),
            ));
        }
    }

    let restrictions = load_station_standings_restrictions(&ctx.sde);
    let fsd_gate = restrictions
        .get(&owner_corp)
        .and_then(|m| m.get(&service_id).map(|&req| (owner_corp, req)))
        .or_else(|| owner_fac.and_then(|fid| restrictions.get(&fid)?.get(&service_id).map(|&req| (fid, req))));

    let Some((gate_entity, req_standing)) = fsd_gate else {
        return Ok(PyRep::Bool(true));
    };

    ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id);
        let target_cid = if service_id == 23 && ch.is_some_and(|c| snap.corporations.contains_key(&c.corporation_id)) {
            let cid = ch.map(|c| c.corporation_id).unwrap_or(0);
            snap.corporations.get(&cid).map(|cp| cp.ceo_id).unwrap_or(char_id)
        } else {
            char_id
        };
        let target_ch = snap.characters.get(&target_cid);
        let raw = target_ch
            .and_then(|c| c.standings.get(&gate_entity).copied())
            .unwrap_or(0.0);
        let has_entry = target_ch.is_some_and(|c| c.standings.contains_key(&gate_entity));
        let (eff, _, _, _) =
            crate::services::agents_missions::agents_standings_arcs::compute_effective_standing_breakdown(
                ctx,
                snap,
                target_cid,
                gate_entity,
                raw,
                has_entry,
            );
        if eff + 1e-9 < req_standing {
            return Err(err(
                "StandingTooLowForStationService",
                format!("Effective standing {eff:.2} toward {gate_entity} is below FSD required {req_standing:.2} for service {service_id} at station {station_id}"),
            ));
        }
        Ok(PyRep::Bool(true))
    })
}

/// Computes Fulcrum alignment speed inertia multiplier (`feat:structures.fulcrum-alignment-services`).
/// Pirate-enlisted pilots (500010 Angel / 500011 Guristas) at The Fulcrum (60015187) or in Zarzakh (30100000)
/// receive the Deathless alignment speed buff (reducing inertia by 20%, 0.80x multiplier).
pub fn fulcrum_alignment_inertia_multiplier(
    snap: &WorldStateSnapshot,
    char_id: i64,
    station_id: Option<i64>,
    sys_id: u32,
) -> f64 {
    if station_id == Some(60_015_187) || sys_id == 30_100_000 {
        let is_pirate = snap.characters.get(&char_id).and_then(|c| c.war_faction_id).is_some_and(|wf| matches!(wf, 500_010 | 500_011))
            || snap.fw_runtime.direct_enlisted_chars.get(&char_id).copied().is_some_and(|wf| matches!(wf, 500_010 | 500_011));
        if is_pirate {
            return 0.80;
        }
    }
    1.0
}

#[cfg(test)] #[path = "station_structure_handlers_tests.rs"]
mod station_structure_handlers_tests;

#[path = "station_structure_handlers_cov_unit_tests.rs"]
#[cfg(test)]
mod station_structure_handlers_cov_unit_tests;

