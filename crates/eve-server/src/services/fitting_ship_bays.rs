#![forbid(unsafe_code)]
use super::fitting_containers_ships::{effective_item_unit_volume, set_custom_item_flag_snap};
use crate::router::ServerContext;
use crate::services::inventory_fitting::fitting_containers_ships;
use eve_db::InventoryFlag;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;
use std::collections::HashMap;

#[path = "fitting_ship_bays_store_ops.rs"]
mod store_ops;

/// Ship maintenance bay flags: `invFlagShipHangar` (90, used by `ship.StoreVessel`) and
/// `SpecializedShipHold` (138).
fn is_ship_bay_flag(flag: u16) -> bool {
    matches!(flag, 90 | 138)
}

/// Maximum distance (m) between the pilot's current ship and the bay host for in-space access —
/// the same range `ship.Board` uses for boarding in space.
const BAY_ACCESS_RANGE_M: f64 = 2_500.0;

async fn resolve_ship_pos_or_zero(
    ctx: &ServerContext,
    sys_opt: Option<&crate::system_actor::SystemHandle>,
    ship_id: i64,
) -> DVec3 {
    if let Some(sys) = sys_opt {
        if let Some((_, b)) = sys.get_ball_snapshot(ship_id).await.ok().flatten() {
            return b.position;
        }
    }
    ctx.db
        .with_snapshot(|s| s.item_positions.get(&ship_id).copied().map(DVec3::from_array))
        .unwrap_or(DVec3::ZERO)
}

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError { code: code.into(), message: message.into(), client_error: None }
}

/// `ship.BoardStoredShip(hostID, storedShipID)`: board an owned, assembled ship held in the ship
/// maintenance bay of a ship (in space or docked) or of the structure the pilot is docked in.
pub(crate) async fn board_stored_ship(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let _supplied_password = kwargs.get("password").and_then(|v| v.as_str()).or_else(|| args.iter().find_map(|a| a.as_str()));
    let (host_arg, stored_id) = if args.len() >= 2 {
        (args[0].as_i64().unwrap_or(0), args[1].as_i64().unwrap_or(0))
    } else {
        (0, args.first().and_then(|a| a.as_i64()).unwrap_or(0))
    };
    let dock_id = session.station_id.or(session.structure_id);
    let custom_flag = ctx.db.with_snapshot(|snap| fitting_containers_ships::custom_item_flag_snap(snap, stored_id));
    let (stored, host_type, host_loc, host_owner, host_flag, entry_db_ship_id, entry_db_dock) = ctx.db.with_snapshot(|snap| {
        let stored = snap.items.get(&stored_id).cloned();
        let host = stored.as_ref().and_then(|s| snap.items.get(&s.location_id).cloned());
        let db_ch = snap.characters.get(&char_id);
        let db_ship = db_ch.map(|c| c.active_ship_id);
        let db_dock = db_ch.and_then(|c| c.station_id.or(c.structure_id));
        (
            stored,
            host.as_ref().map(|h| h.type_id),
            host.as_ref().map(|h| h.location_id),
            host.as_ref().map(|h| h.owner_id).unwrap_or(0),
            host.as_ref().map(|h| h.flag),
            db_ship,
            db_dock,
        )
    });
    let stored = stored.ok_or_else(|| err("ShipNotFound", format!("Stored ship {stored_id} not found")))?;
    let is_ship = ctx.sde.types.get(&stored.type_id).is_some_and(|t| t.category_id == 6);
    if !is_ship || !stored.singleton {
        return Err(err("ShipNotBoardable", format!("Item {stored_id} is not an assembled ship")));
    }
    let host_id = if host_arg != 0 { host_arg } else { stored.location_id };
    ctx.db.with_snapshot(|snap| {
        if let Some(s) = snap.items.get(&stored_id) {
            fitting_containers_ships::check_item_lock_impound_asset_safety_in_snap(snap, s)?;
        }
        if let Some(h) = snap.items.get(&host_id) {
            fitting_containers_ships::check_item_lock_impound_asset_safety_in_snap(snap, h)?;
        }
        Ok::<(), BridgeRpcError>(())
    })?;
    let is_feb = matches!(stored.flag as u16, 177 | 179) || matches!(custom_flag, Some(177 | 179));
    let in_bay = is_ship_bay_flag(stored.flag as u16) || custom_flag.is_some_and(is_ship_bay_flag) || is_feb;
    if stored.location_id != host_id || !in_bay {
        return Err(err("ShipNotInMaintenanceBay", format!("Ship {stored_id} is not stored in the ship maintenance bay of {host_id}")));
    }
    let host_is_ship = host_type.and_then(|t| ctx.sde.types.get(&t)).is_some_and(|t| t.category_id == 6);
    let host_is_structure = ctx.db.with_snapshot(|s| s.structures.contains_key(&host_id));
    if !host_is_ship && !host_is_structure {
        return Err(err("ShipNotInMaintenanceBay", format!("{host_id} has no ship maintenance bay")));
    }
    if is_feb {
        let feb_cap = host_type.and_then(|t| ctx.sde.types.get(&t)).and_then(|t| t.default_attributes.get(&3020).copied()).unwrap_or(0.0);
        if feb_cap <= 0.0 {
            return Err(err("NoFrigateEscapeBay", format!("{host_id} has no Frigate Escape Bay")));
        }
        let stored_grp = ctx.sde.types.get(&stored.type_id).map(|t| t.group_id).unwrap_or(0);
        if !matches!(stored_grp, 25 | 324 | 830 | 831 | 834 | 893 | 1283 | 1527 | 2001) {
            return Err(err("InvalidFrigateGroup", format!("Stored ship {stored_id} in FEB is not a frigate")));
        }
    }
    let corp_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.corporation_id))
        .unwrap_or(0);
    if let Some(dock) = dock_id {
        if !(host_id == dock || host_loc == Some(dock)) {
            return Err(err("ShipOutOfBoardingRange", format!("Bay host {host_id} is not at your dock {dock}")));
        }
        if host_is_ship {
            if host_owner == char_id {
                if host_flag != Some(InventoryFlag::Hangar) {
                    return Err(err("InvalidLocation", format!("Docked host ship {host_id} must be in Hangar")));
                }
            } else if corp_id != 0 && host_owner == corp_id {
                let Some(div_idx) = host_flag.and_then(eve_db::corp_division_from_flag) else {
                    return Err(err("InvalidLocation", format!("Corporation docked host ship {host_id} must be in CorpSAG1..7")));
                };
                let now_unix = ctx.now_unix();
                ctx.db.with_snapshot(|snap| {
                    let (is_ceo, eff) = snap.effective_corp_roles_at_db(
                        corp_id,
                        char_id,
                        Some(dock),
                        now_unix,
                    );
                    let is_dir_or_ceo = is_ceo || eve_db::corp_roles::has_role(eff, eve_db::corp_roles::ROLE_DIRECTOR);
                    let div_take_role = eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx];
                    if !is_dir_or_ceo && !eve_db::corp_roles::has_role(eff, div_take_role) {
                        return Err(err(
                            "CorpRoleDenied",
                            format!("Character {char_id} lacks corporation hangar division {} take role for host ship {host_id}", div_idx + 1),
                        ));
                    }
                    Ok(())
                })?;
            } else {
                return Err(err(
                    "OwnershipViolation",
                    format!("Cannot board stored ship from another player's docked host {host_id}"),
                ));
            }
        }
    }
    if host_is_ship {
        let has_bay_access = ctx.db.with_snapshot(|snap| {
            fitting_containers_ships::can_character_access_ship_bay_with_password_snap(
                snap, char_id, host_id, host_owner, true, _supplied_password,
            )
        });
        if !has_bay_access {
            return Err(err("SMAAccessDenied", "Ship Maintenance Bay access denied by ship configuration"));
        }
    }
    let now_unix = ctx.now_unix();
    let can_board = stored.owner_id == char_id
        || (corp_id != 0 && stored.owner_id == corp_id && {
            let (is_ceo, eff) = ctx.db.with_snapshot(|snap| {
                snap.effective_corp_roles_at_db(
                    corp_id,
                    char_id,
                    dock_id,
                    now_unix,
                )
            });
            is_ceo || (eff & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG)) != 0
        });
    if !can_board {
        return Err(err("OwnershipViolation", format!("Ship {stored_id} is not owned by character {char_id}")));
    }
    ctx.db.with_snapshot(|snap| {
        ctx.check_type_skill_prerequisites_in_snapshot(snap, char_id, stored.type_id)
    })?;
    let prev_ship_id = session.ship_id;
    if prev_ship_id == Some(host_id) {
        return Err(err("CannotBoardFromOwnBay", "Cannot board a ship stored inside the ship you are currently piloting"));
    }
    let mut launch_pos = None;
    match dock_id {
        Some(dock) => {
            if !(host_id == dock || host_loc == Some(dock)) {
                return Err(err("ShipOutOfBoardingRange", format!("Bay host {host_id} is not at your dock {dock}")));
            }
        }
        None => {
            let sys_id = session.solar_system_id.ok_or_else(|| err("NoSolarSystem", "Session has no solarSystemID"))?;
            let cur = prev_ship_id.ok_or_else(|| err("NoActiveShip", "No active ship in space"))?;
            let now_unix = ctx.now_unix();
            let sys_sec = ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(1.0);
            let (has_wpn, has_crim) = ctx
                .crimewatch
                .read()
                .ok()
                .and_then(|cw| cw.states.get(&char_id).map(|st| (st.is_weapon_timer_active(now_unix), st.is_criminal(now_unix))))
                .unwrap_or((false, false));
            if sys_sec >= 0.45 && has_crim {
                return Err(err("CannotBoardShipInHighSecAsCriminal", "UserError: Cannot board ships in space in high-sec while Criminal"));
            }
            if has_wpn {
                return Err(err("CannotStoreShipActiveWeaponsTimer", "UserError: Cannot board or store ships in space while Weapons Timer is active"));
            }
            let sys_opt = ctx.systems.get_handle(sys_id);
            if let Some(ref sys) = sys_opt {
                if let Ok(Some((_, cb))) = sys.get_ball_snapshot(cur).await {
                    crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
                        Some(sys),
                        &cb,
                        eve_proto::WarpCommand::ShipBayTransferOrBoard,
                        "BoardShipFromBay",
                        true,
                    )?;
                }
                if sys.is_ball_scrambled(cur).await.unwrap_or(false) {
                    return Err(err("WarpScrambled", "Cannot board stored ship while warp scrambled or inside a warp disruption bubble"));
                }
            }
            crate::services::pve_ess_reserve_banks::check_ess_intrusion_bubble_restriction(
                ctx, sys_id, cur, "board ship",
            )
            .await?;
            crate::services::tactical_modules::check_ship_navigation_lock(ctx, cur, "board ship")?;
            crate::services::space_navigation_advanced::check_immobilizing_module_active(
                ctx, cur, "board ship",
            )?;
            let cur_pos = if let Some(ref sys) = sys_opt {
                sys.get_ball_snapshot(cur).await.ok().flatten().map(|(_, cb)| cb.position)
            } else {
                None
            }
            .or_else(|| ctx.db.with_snapshot(|s| s.item_positions.get(&cur).map(|p| DVec3::new(p[0], p[1], p[2]))));
            let host_snap = if let Some(ref sys) = sys_opt {
                sys.get_ball_snapshot(host_id).await.ok().flatten().map(|(_, hb)| (hb.position, hb.radius))
            } else {
                None
            }
                .or_else(|| ctx.db.with_snapshot(|s| {
                    let in_space = s.items.get(&host_id).is_some_and(|i| i.location_id == sys_id as i64)
                        || s.structures.get(&host_id).is_some_and(|st| st.solar_system_id == sys_id);
                    if !in_space { return None; }
                    let rad = s.items.get(&host_id).and_then(|i| ctx.sde.types.get(&i.type_id)).map(|t| t.radius).unwrap_or(50.0);
                    s.item_positions.get(&host_id).map(|p| (DVec3::new(p[0], p[1], p[2]), rad))
                }));
            let Some(cur_pos) = cur_pos else {
                return Err(BridgeRpcError::ship_not_in_space(
                    cur,
                    Some(char_id),
                    Some(sys_id),
                    "BoardShipFromBay",
                    format!("Active ship {cur} is not on grid"),
                ));
            };
            let Some((host_pos, host_radius)) = host_snap else {
                return Err(BridgeRpcError::ship_not_in_space(
                    host_id,
                    Some(char_id),
                    Some(sys_id),
                    "BoardShipFromBay",
                    format!("Bay host {host_id} is not on grid"),
                ));
            };
            let dist = cur_pos.distance(host_pos);
            if dist > BAY_ACCESS_RANGE_M {
                return Err(err("ShipOutOfBoardingRange", format!("Bay host {host_id} is {dist:.0} m away (must be <= {BAY_ACCESS_RANGE_M} m)")));
            }
            let pilot_ship = session.ship_id.or(prev_ship_id).unwrap_or(0);
            check_pos_forcefield_coverage(ctx, sys_id, char_id, pilot_ship, &[cur_pos, host_pos]).await?;
            launch_pos = Some(host_pos + DVec3::new(host_radius + 300.0, 0.0, 0.0));
        }
    }
    let capsule_group = ctx.sde.groups.values().find(|g| g.name == "Capsule").map(|g| g.group_id);
    let req_sys_id = session.solar_system_id;
    let (removed_capsule, prev_is_capsule) = ctx.db.try_with_mut_snapshot(|snap| {
        let ch_snap = snap.characters.get(&char_id).ok_or_else(|| {
            err("CharacterNotFound", format!("Character {char_id} not found"))
        })?;
        let snap_dock = ch_snap.station_id.or(ch_snap.structure_id);
        if snap_dock != entry_db_dock {
            return Err(err(
                "SessionStateChanged",
                "Docking state changed concurrently while boarding stored ship",
            ));
        }
        if let Some(prev) = entry_db_ship_id {
            if ch_snap.active_ship_id != prev {
                return Err(err(
                    "ActiveShipChanged",
                    "Active ship changed concurrently while boarding stored ship",
                ));
            }
        }
        let Some(s) = snap.items.get(&stored_id).cloned() else {
            return Err(err("ShipNotFound", format!("Stored ship {stored_id} not found")));
        };
        if s.location_id != host_id || !s.singleton {
            return Err(err(
                "ShipNotInMaintenanceBay",
                format!("Ship {stored_id} is no longer stored in bay host {host_id}"),
            ));
        }
        let custom_snap = fitting_containers_ships::custom_item_flag_snap(snap, stored_id);
        let in_bay_snap = is_ship_bay_flag(s.flag as u16)
            || custom_snap.is_some_and(is_ship_bay_flag)
            || matches!(s.flag as u16, 177 | 179)
            || matches!(custom_snap, Some(177 | 179));
        if !in_bay_snap {
            return Err(err(
                "ShipNotInMaintenanceBay",
                format!("Ship {stored_id} is no longer in a ship bay of {host_id}"),
            ));
        }
        let still_owned = s.owner_id == char_id
            || (corp_id != 0 && s.owner_id == corp_id && {
                let (is_ceo, eff) = snap.effective_corp_roles_at_db(
                    corp_id,
                    char_id,
                    dock_id,
                    now_unix,
                );
                is_ceo || (eff & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG)) != 0
            });
        if !still_owned {
            return Err(err(
                "OwnershipViolation",
                format!("Ship {stored_id} ownership changed while boarding"),
            ));
        }
        if snap.is_item_locked_in_contract_or_job(stored_id) {
            return Err(err(
                "ItemLocked",
                format!("Ship {stored_id} is locked in a contract or industry job"),
            ));
        }
        if let Some(s_mut) = snap.items.get_mut(&stored_id) {
            s_mut.owner_id = char_id;
            s_mut.location_id = dock_id.or(req_sys_id.map(|v| v as i64)).unwrap_or(s_mut.location_id);
            s_mut.flag = if dock_id.is_some() { InventoryFlag::Hangar } else { InventoryFlag::None };
            s_mut.version += 1;
        }
        snap.set_owner_recursive(stored_id, char_id);
        let _ = crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::KeepCurrent,
            Some(stored_id),
            false,
            false,
        );
        let is_cap = prev_ship_id
            .filter(|&p| p != stored_id)
            .and_then(|p| snap.items.get(&p))
            .is_some_and(|i| {
                i.type_id == 670
                    || ctx
                        .sde
                        .types
                        .get(&i.type_id)
                        .is_some_and(|t| Some(t.group_id) == capsule_group)
            });
        let rem = if is_cap {
            prev_ship_id.and_then(|p| {
                let rec = snap.items.remove(&p);
                if rec.is_some() {
                    snap.item_positions.remove(&p);
                    snap.item_custom_names.remove(&p);
                    snap.sp6_lifecycle.ship_combat_hp.remove(&p);
                    snap.sp6_lifecycle.ship_combat_hp.remove(&(-p));
                }
                rec
            })
        } else {
            None
        };
        fitting_containers_ships::set_custom_item_flag_snap(snap, stored_id, None, ctx.now_unix_secs())?;
        Ok((rem, is_cap))
    })?;
    let removed_capsule_id = removed_capsule.as_ref().map(|r| r.item_id);
    ctx.invalidate_ship_fitting(stored_id);
    if let Some(prev) = prev_ship_id {
        crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, prev);
    }
    crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, stored_id);
    if let (Some(pos), Some(sys_id)) = (launch_pos, session.solar_system_id) {
        ctx.db.with_mut_snapshot(|snap| {
            snap.item_positions.insert(stored_id, [pos.x, pos.y, pos.z]);
        });
        if let Some(sys) = ctx.systems.get_handle(sys_id) {
            if let Some(cap) = removed_capsule_id {
                store_ops::cleanup_ship_leaving_space(ctx, sys_id, &sys, char_id, cap).await;
                let _ = sys.remove_ball(cap).await;
            } else if let Some(old_id) = prev_ship_id {
                if !prev_is_capsule {
                    store_ops::cleanup_ship_leaving_space(ctx, sys_id, &sys, char_id, old_id).await;
                    if let Some(mut meta) = sys.view().slim_meta(old_id).cloned() {
                        meta.char_id = None;
                        let _ = sys.change_slim_item(old_id, meta).await;
                    }
                    let slim_ev = eve_destiny::DestinyEvent::OnSlimItemChange { ball_id: old_id };
                    let _ = sys.emit_destiny_event(stored_id, slim_ev).await;
                }
            }
            let (max_velocity, inertia, mass, radius) =
                store_ops::compute_ship_ball_kinematics(ctx, char_id, stored_id, stored.type_id);
            let ball = eve_destiny::Ball {
                id: stored_id,
                type_id: stored.type_id,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity,
                inertia,
                mass,
                radius,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            };
            let cs = ctx.build_ship_combat_state(char_id, stored_id, stored.type_id);
            let meta = ctx.build_ship_slim_meta(char_id, stored.type_id);
            let _ = sys.spawn_ball_with_meta(ball, cs, meta).await;
        }
    }
    let old_ship = prev_ship_id.unwrap_or(0);
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::BoardShip { ship_id: stored_id },
            "ship_board",
        )
        .with_apply_db(false)
        .with_emit_on_session_changed(false),
    );
    ctx.invalidate_ship_fitting(stored_id);
    if old_ship != 0 {
        ctx.invalidate_ship_fitting(old_ship);
    }
    let changes = vec![(
        PyRep::String("shipid".into()),
        PyRep::Tuple(vec![PyRep::Integer(old_ship), PyRep::Integer(stored_id)]),
    )];
    ctx.emit_typed_with_id_type(
        crate::router::NotificationTarget::Character(char_id),
        "clientID",
        crate::router::notify_registry::OnSessionChanged {
            is_remote: false,
            session: crate::router::build_session_state_keyval(session, char_id),
            change: PyRep::Dict(changes),
        },
    );
    Ok(PyRep::keyval([
        ("shipID", PyRep::Integer(stored_id)),
        ("typeID", PyRep::Integer(stored.type_id as i64)),
        ("hostID", PyRep::Integer(host_id)),
        ("oldShipID", prev_ship_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
    ]))
}

pub(crate) use super::fitting_ship_forcefield::{
    is_deployable_item, is_infrastructure_item, is_mobile_depot,
};

fn is_jettisonable_flag(flag: InventoryFlag) -> bool {
    use InventoryFlag::*;
    matches!(flag, Cargo | DroneBay | FighterBay | SpecializedFuelBay | SpecializedOreHold | SpecializedGasHold
        | SpecializedMineralHold | SpecializedSalvageHold | SpecializedShipHold | SpecializedAmmoHold
        | SpecializedCommandCenterHold | SpecializedPlanetaryCommoditiesHold | SpecializedMaterialBay
        | FleetHangar | SpecializedMobileDepotHold | SpecializedIceHold | SpecializedAsteroidHold | SpecializedInfrastructureHold)
}
pub(crate) async fn ship_jettison(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err("CannotJettisonWhileDocked", "Jettison can only be performed in space"));
    }
    let sys_id = session.solar_system_id.ok_or_else(|| err("NotInSpace", "Jettison can only be performed in space"))?;
    let ship_id = session.ship_id.ok_or_else(|| err("NoActiveShip", "Jettison requires an active ship"))?;
    let entry_db_state = ctx.db.with_snapshot(|snap| {
        snap.characters
            .get(&char_id)
            .map(|c| (c.station_id, c.structure_id, c.solar_system_id, c.active_ship_id))
    });
    let mut item_ids: Vec<i64> = Vec::new();
    let parse_ids = |rep: &PyRep| match rep {
        PyRep::List(l) | PyRep::Tuple(l) => l.iter().filter_map(|x| x.as_i64()).collect::<Vec<_>>(),
        _ => rep.as_i64().into_iter().collect(),
    };
    if let Some(first) = args.first() {
        item_ids.extend(parse_ids(first));
    }
    if item_ids.is_empty() {
        if let Some(items) = kwargs.get("itemIDs").or_else(|| kwargs.get("itemID")) {
            item_ids.extend(parse_ids(items));
        }
    }
    if item_ids.is_empty() {
        return Err(err("InvalidArgument", "Jettison requires at least one itemID"));
    }
    if let Some(ref sys) = ctx.systems.get_handle(sys_id) {
        crate::services::nav_warp_interdiction::enforce_ship_warp_command_in_system(
            sys,
            ship_id,
            eve_proto::WarpCommand::JettisonCargo,
            "Jettison",
        )
        .await?;
    }
    let now_unix = ctx.now_unix_secs();
    let note_key = -10_000_018 - char_id;
    let is_crim = ctx.crimewatch.read().unwrap_or_else(|e| e.into_inner()).states.get(&char_id).is_some_and(|st| st.is_criminal(now_unix));
    let jetcan_id = ctx.db.try_with_mut_snapshot(|snap| {
        let last_jettison = snap
            .owner_notes
            .get(&note_key)
            .and_then(|n| n.note.parse::<u64>().ok());
        if let Some(last) = last_jettison {
            if now_unix < last.saturating_add(180) {
                return Err(err(
                    "JettisonCooldownActive",
                    format!(
                        "Jettison is on 180s cooldown ({}s remaining)",
                        last.saturating_add(180).saturating_sub(now_unix)
                    ),
                ));
            }
        }
        let mut total_vol = 0.0f64;
        for &iid in &item_ids {
            let Some(it) = snap.items.get(&iid) else {
                return Err(err("ItemNotFound", format!("Item {iid} not found")));
            };
            if it.owner_id != char_id || it.location_id != ship_id {
                return Err(err("ItemNotOnShip", format!("Item {iid} is not in active ship {ship_id}")));
            }
            if crate::domain::fitting::is_fitting_slot_flag(it.flag) {
                return Err(err(
                    "CannotJettisonFittedModule",
                    format!("Item {iid} is fitted and cannot be jettisoned"),
                ));
            }
            if it.flag == InventoryFlag::ShipHangar {
                return Err(err(
                    "CannotJettisonStoredShip",
                    format!("Item {iid} is stored in a ship hangar and cannot be jettisoned"),
                ));
            }
            if snap.item_custom_names.get(&iid).is_some_and(|s| s.starts_with("courier_cargo:")) {
                return Err(err("ItemCannotBeJettisoned", "Courier mission items cannot be jettisoned into space"));
            }
            if !is_jettisonable_flag(it.flag) {
                return Err(err(
                    "CannotJettisonItem",
                    format!("Item {iid} with flag {:?} cannot be jettisoned", it.flag),
                ));
            }
            if let Some(t) = ctx.sde.types.get(&it.type_id) {
                if t.category_id == 6 {
                    return Err(err(
                        "CannotJettisonShip",
                        format!("Ship {} cannot be jettisoned into space", t.name),
                    ));
                }
                if fitting_containers_ships::is_container_group(t.group_id, it.type_id) {
                    return Err(err(
                        "CannotPutContainerInContainer",
                        format!("Container {} cannot be placed inside a jetcan", t.name),
                    ));
                }
                if t.group_id == 448 && t.volume >= 100_000.0 {
                    return Err(err(
                        "CannotJettisonStationContainer",
                        format!("Station Container {} cannot be jettisoned into space", t.name),
                    ));
                }
            }
            let item_vol = fitting_containers_ships::effective_item_unit_volume(&ctx.sde, it) * (it.quantity as f64);
            total_vol += item_vol;
        }
        let ch = snap.characters.get(&char_id).ok_or_else(|| {
            err("CharacterNotFound", format!("Character {char_id} not found"))
        })?;
        let cur_db_state = (ch.station_id, ch.structure_id, ch.solar_system_id, ch.active_ship_id);
        if entry_db_state.is_some_and(|e| cur_db_state != e) {
            return Err(err(
                "CantDoThatWhileDocked",
                "Ship is no longer undocked in this solar system",
            ));
        }
        let jetcan_cap = ctx.sde.types.get(&23).map(|t| t.capacity.max(55_000.0)).unwrap_or(55_000.0);
        if total_vol > jetcan_cap + 1e-4 {
            return Err(err(
                "CapacityExceeded",
                format!("Items total volume ({total_vol:.1} m³) exceeds jetcan capacity ({jetcan_cap:.1} m³)"),
            ));
        }
        snap.next_entity_id += 1;
        let jid = snap.next_entity_id;
        crate::sp6_lifecycle::record_wreck_or_container_meta_in_snap(
            snap, jid, now_unix, is_crim,
        );
        snap.items.insert(
            jid,
            eve_db::InventoryItemRecord {
                item_id: jid,
                type_id: 23,
                owner_id: char_id,
                location_id: sys_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            },
        );
        for &iid in &item_ids {
            if let Some(it) = snap.items.get_mut(&iid) {
                it.location_id = jid;
                it.flag = InventoryFlag::Cargo;
                it.version += 1;
            }
        }
        snap.owner_notes.insert(
            note_key,
            eve_db::OwnerNoteRecord {
                note_id: note_key,
                character_id: char_id,
                item_id: 0,
                label: "S:JETTISON_COOLDOWN".into(),
                note: now_unix.to_string(),
                timestamp_unix: now_unix,
            },
        );
        Ok(jid)
    })?;
    let sys_opt = ctx.systems.get_handle(sys_id);
    let ship_pos = resolve_ship_pos_or_zero(ctx, sys_opt.as_ref(), ship_id).await;
    let jetcan_pos = ship_pos + DVec3::new(500.0, 0.0, 0.0);
    ctx.db.with_mut_snapshot(|snap| {
        snap.item_positions.insert(jetcan_id, [jetcan_pos.x, jetcan_pos.y, jetcan_pos.z]);
    });
    crate::services::combat_crimewatch::register_container_lifetime(ctx, jetcan_id, sys_id, 23, char_id, now_unix, is_crim);
    if let Some(sys) = sys_opt {
        let _ = sys.spawn_ball_with_meta(
            eve_destiny::Ball {
                id: jetcan_id, type_id: 23, position: jetcan_pos, velocity: DVec3::ZERO,
                max_velocity: 0.0, inertia: 1.0, mass: 500.0, radius: 15.0,
                speed_fraction: 0.0, mode: eve_destiny::MovementMode::Stop,
            },
            eve_destiny::CombatState::default(),
            eve_destiny::SlimItemMeta {
                group_id: 12, category_id: 2, owner_id: char_id, char_id: None,
                corp_id: session.corporation_id.unwrap_or(-1), alliance_id: session.alliance_id.unwrap_or(-1),
                security_status: 0.0, is_cloaked: false,
                name: ctx.sde.types.get(&23).map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                ..Default::default()
            },
        ).await;
    }
    Ok(PyRep::Tuple(vec![
        PyRep::List(vec![PyRep::Integer(jetcan_id)]),
        PyRep::List(item_ids.into_iter().map(PyRep::Integer).collect()),
    ]))
}
pub(crate) async fn ship_drop(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(err("CannotDropWhileDocked", "Drop can only be performed in space"));
    }
    let sys_id = session.solar_system_id.ok_or_else(|| err("NotInSpace", "Drop can only be performed in space"))?;
    let ship_id = session.ship_id.ok_or_else(|| err("NoActiveShip", "Drop requires an active ship"))?;
    let entry_db_state = ctx.db.with_snapshot(|snap| {
        snap.characters
            .get(&char_id)
            .map(|c| (c.station_id, c.structure_id, c.solar_system_id, c.active_ship_id))
    });
    let mut items_to_drop: Vec<(i64, Option<i32>)> = Vec::new();
    let parse_el = |el: &PyRep| -> Option<(i64, Option<i32>)> {
        if let Some(id) = el.as_i64() {
            Some((id, None))
        } else {
            let slice = match el {
                PyRep::Tuple(s) | PyRep::List(s) => s.as_slice(),
                _ => return None,
            };
            let id = slice.first().and_then(|v| v.as_i64())?;
            let qty = slice.get(1).and_then(|v| v.as_i64()).map(|q| i32::try_from(q).unwrap_or(i32::MAX));
            Some((id, qty))
        }
    };
    if let Some(first) = args.first() {
        match first {
            PyRep::List(l) | PyRep::Tuple(l) => items_to_drop.extend(l.iter().filter_map(parse_el)),
            _ => items_to_drop.extend(parse_el(first)),
        }
    }
    if items_to_drop.is_empty() {
        if let Some(items) = kwargs.get("itemIDs").or_else(|| kwargs.get("itemID")) {
            match items {
                PyRep::List(l) | PyRep::Tuple(l) => items_to_drop.extend(l.iter().filter_map(parse_el)),
                _ => items_to_drop.extend(parse_el(items)),
            }
        }
    }
    if items_to_drop.is_empty() {
        return Err(err("InvalidArgument", "Drop requires at least one itemID"));
    }
    let drop_owner = args.get(1).and_then(|a| a.as_i64()).unwrap_or(char_id);
    let session_corp = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.corporation_id))
        .unwrap_or(0);
    if drop_owner != char_id && (session_corp == 0 || drop_owner != session_corp) {
        return Err(err("UserError", "Cannot drop item with foreign owner"));
    }
    let sys_opt = ctx.systems.get_handle(sys_id);
    if let Some(ref sys) = sys_opt {
        crate::services::nav_warp_interdiction::enforce_ship_warp_command_in_system(
            sys,
            ship_id,
            eve_proto::WarpCommand::DropDeployable,
            "DropDeployable",
        )
        .await?;
    }
    let ship_pos = resolve_ship_pos_or_zero(ctx, sys_opt.as_ref(), ship_id).await;
    let mut ctor_map: HashMap<i64, Vec<PyRep>> = HashMap::new();
    if let Ok(comps) = ctx.sde.shipcaster_sde_components() {
        let ctor_ids: Vec<(i64, Option<i32>)> = ctx.db.with_snapshot(|snap| {
            items_to_drop
                .iter()
                .copied()
                .filter(|(iid, _)| snap.items.get(iid).is_some_and(|it| comps.under_construction.contains_key(&it.type_id)))
                .collect()
        });
        if !ctor_ids.is_empty() {
            if let Some(ref sys) = sys_opt {
                if sys.get_combat_state(ship_id).await.ok().flatten().is_some_and(|cs| cs.is_cloaked) {
                    return Err(err("CannotLaunchWhileCloaked", "Cannot deploy beacon constructor while cloaked"));
                }
            }
            for (idx, (iid, qty_opt)) in ctor_ids.iter().copied().enumerate() {
                if qty_opt.is_some_and(|q| q <= 0) {
                    return Err(err("UserError", "Drop quantity must be greater than zero"));
                }
                let drop_pos = ship_pos + DVec3::new(1_000.0 + (idx as f64) * 100.0, 0.0, 0.0);
                let pad = crate::services::shipcaster_ops::deploy_fw_beacon_constructor(ctx, session, iid, drop_pos).await?;
                ctor_map.entry(iid).or_default().push(PyRep::Integer(pad.item_id));
            }
            items_to_drop.retain(|(iid, _)| !ctor_map.contains_key(iid));
            if items_to_drop.is_empty() {
                let dict_entries = ctor_map.into_iter().map(|(orig_id, ids)| (PyRep::Integer(orig_id), PyRep::List(ids))).collect();
                return Ok(PyRep::Dict(dict_entries));
            }
        }
    }
    let sys_sec = ctx.sde.solar_systems.get(&sys_id).map(|s| s.security_status).unwrap_or(0.0);
    let dropped_items: Vec<(i64, i64, u32, DVec3)> = ctx.db.try_with_mut_snapshot(|snap| {
        let ch = snap.characters.get(&char_id).ok_or_else(|| {
            err("CharacterNotFound", format!("Character {char_id} not found"))
        })?;
        let cur_db_state = (ch.station_id, ch.structure_id, ch.solar_system_id, ch.active_ship_id);
        if entry_db_state.is_some_and(|e| cur_db_state != e) {
            return Err(err(
                "CantDoThatWhileDocked",
                "Ship is no longer undocked in this solar system",
            ));
        }
        let mut raw_list = Vec::new();
        for &(iid, qty_opt) in &items_to_drop {
            let Some(it) = snap.items.get(&iid) else {
                return Err(err("ItemNotFound", format!("Item {iid} not found")));
            };
            if it.owner_id != char_id || it.location_id != ship_id {
                return Err(err("ItemNotOnShip", format!("Item {iid} is not in active ship {ship_id}")));
            }
            if crate::domain::fitting::is_fitting_slot_flag(it.flag) {
                return Err(err("CannotDropFittedModule", format!("Item {iid} is fitted in a module slot")));
            }
            if it.flag == InventoryFlag::ShipHangar {
                return Err(err("CannotDropStoredShip", format!("Item {iid} is in a ship hangar and cannot be dropped")));
            }
            if !is_deployable_item(&ctx.sde, it.type_id) {
                return Err(err("UserError", format!("Item {iid} (type {}) is not a deployable item", it.type_id)));
            }
            if eve_sde::classification::is_abyssal_system(&ctx.sde, sys_id) {
                return Err(err("CannotDeployInAbyssalSpace", "Deployables and mobile structures cannot be launched inside Abyssal Deadspace"));
            }
            if sys_id == 30_100_000 {
                return Err(err("AnchoringDisallowedInZarzakh", "Deployables and mobile structures cannot be launched inside Zarzakh"));
            }
            if let Some(t) = ctx.sde.types.get(&it.type_id) {
                if t.category_id == 6 {
                    return Err(err("UserError", format!("Ship {iid} cannot be dropped as a deployable")));
                }
                let disallow_in_empire = t.default_attributes.get(&1074).copied().unwrap_or(0.0) == 1.0;
                if (t.group_id == 361 || disallow_in_empire) && sys_sec > 0.0 {
                    return Err(err("UserError", format!("Item {} cannot be deployed in empire space (system security {sys_sec:.2} > 0.0)", t.name)));
                }
                if t.type_id == crate::services::mining_phased_autotarget::TYPE_MOBILE_PHASE_ANCHOR
                    && !crate::services::mining_phased_autotarget::is_low_or_null_kspace(ctx, sys_id)
                {
                    return Err(err("CannotDeployInHighSec", "Mobile Phase Anchor can only be deployed in low-sec or null-sec K-space"));
                }
                if let Some(&max_sec) = t.default_attributes.get(&1032) {
                    if sys_sec > max_sec + 1e-4 {
                        return Err(err("UserError", format!("Item {} cannot be anchored in security {sys_sec:.2} > max {max_sec:.2}", t.name)));
                    }
                }
                if let Some(&min_sec) = t.default_attributes.get(&1946) {
                    if min_sec > -1.0 && sys_sec < min_sec - 1e-4 {
                        return Err(err("UserError", format!("Item {} cannot be anchored in security {sys_sec:.2} < min {min_sec:.2}", t.name)));
                    }
                }
            }
            if let Some(qty) = qty_opt {
                if qty <= 0 { return Err(err("UserError", "Drop quantity must be greater than zero")); }
                if qty > it.quantity { return Err(err("UserError", "Drop quantity cannot exceed item quantity")); }
            }
            raw_list.push((iid, it.type_id, qty_opt));
        }
        for g in ctx.sde.stargates().values() {
            if g.from_solar_system_id == sys_id && ship_pos.distance(g.position) < 5_000.0 {
                return Err(err("UserError", "Cannot deploy structure too close to a stargate (minimum distance is 5,000 m)"));
            }
        }
        let mut dropped_items = Vec::new();
        for (iid, tid, qty_opt) in raw_list {
            let (orig_qty, orig_singleton) = {
                let Some(orig_item) = snap.items.get(&iid) else { continue; };
                (orig_item.quantity, orig_item.singleton)
            };
            let drop_qty = qty_opt.unwrap_or(orig_qty);
            if drop_qty <= 0 { return Err(err("UserError", "Drop quantity must be greater than zero")); }
            if drop_qty > orig_qty { return Err(err("UserError", "Drop quantity cannot exceed item quantity")); }

            let spawn_pos = ship_pos + DVec3::new(100.0 + ((dropped_items.len() as f64) * 50.0), 0.0, 0.0);
            let is_freight = ctx.sde.types.get(&tid).is_some_and(|t| t.group_id == 649);
            let launched_id = if orig_qty == drop_qty {
                let it = snap.items.get_mut(&iid).unwrap();
                it.location_id = sys_id as i64;
                it.flag = InventoryFlag::None;
                it.singleton = orig_singleton || is_freight;
                it.owner_id = drop_owner;
                it.version += 1;
                snap.set_owner_recursive(iid, drop_owner);
                iid
            } else {
                let it = snap.items.get_mut(&iid).unwrap();
                it.quantity -= drop_qty;
                it.version += 1;
                snap.next_entity_id += 1;
                let new_id = snap.next_entity_id;
                snap.items.insert(
                    new_id,
                    eve_db::InventoryItemRecord {
                        item_id: new_id,
                        type_id: tid,
                        owner_id: drop_owner,
                        location_id: sys_id as i64,
                        flag: InventoryFlag::None,
                        quantity: drop_qty,
                        singleton: orig_singleton || is_freight,
                        version: 1,
                        ..Default::default()
                    },
                );
                new_id
            };
            snap.item_positions.insert(launched_id, [spawn_pos.x, spawn_pos.y, spawn_pos.z]);
            dropped_items.push((iid, launched_id, tid, spawn_pos));
        }
        Ok(dropped_items)
    })?;
    for &(_orig_id, launched_id, tid, spawn_pos) in &dropped_items {
        if let Some(ref sys) = sys_opt {
            let t = ctx.sde.types.get(&tid);
            let _ = sys
                .spawn_ball_with_meta(
                    eve_destiny::Ball {
                        id: launched_id,
                        type_id: tid,
                        position: spawn_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: t.map(|t| t.mass.max(100.0)).unwrap_or(10_000.0),
                        radius: t.map(|t| t.radius.max(10.0)).unwrap_or(30.0),
                        speed_fraction: 0.0,
                        mode: eve_destiny::MovementMode::Stop,
                    },
                    eve_destiny::CombatState::default(),
                    eve_destiny::SlimItemMeta {
                        group_id: t.map(|t| t.group_id).unwrap_or(1246),
                        category_id: t.map(|t| t.category_id).unwrap_or(22),
                        owner_id: drop_owner,
                        char_id: None,
                        corp_id: session.corporation_id.unwrap_or(-1),
                        alliance_id: session.alliance_id.unwrap_or(-1),
                        security_status: 0.0,
                        is_cloaked: false,
                        name: t.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                        ..Default::default()
                    },
                )
                .await;
        }
        if tid == crate::services::mining_phased_autotarget::TYPE_MOBILE_PHASE_ANCHOR {
            crate::services::mining_phased_autotarget::on_mobile_phase_anchor_deployed(ctx, sys_id, launched_id).await;
        }
    }
    let mut map: HashMap<i64, Vec<PyRep>> = ctor_map;
    for &(orig_id, launched_id, _, _) in &dropped_items {
        map.entry(orig_id).or_default().push(PyRep::Integer(launched_id));
    }
    let dict_entries = map.into_iter().map(|(orig_id, ids)| (PyRep::Integer(orig_id), PyRep::List(ids))).collect();
    Ok(PyRep::Dict(dict_entries))
}
pub(crate) async fn ship_scoop_and_store(
    ctx: &ServerContext,
    session: &mut SessionState,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let dock_id = session.station_id.or(session.structure_id);
    let supplied_password = kwargs.get("password").and_then(|v| v.as_str()).or_else(|| args.iter().find_map(|a| a.as_str()));
    if method == "StoreVessel" {
        return store_ops::handle_store_vessel(
            ctx,
            session,
            char_id,
            dock_id,
            supplied_password,
            args,
        )
        .await;
    }
    if dock_id.is_some() {
        return Err(err("MustBeInSpace", format!("{method} requires being in space")));
    }
    let sys_id = session.solar_system_id.ok_or_else(|| err("NotInSpace", format!("{method} requires being in space")))?;
    let host_ship_id = session.ship_id.ok_or_else(|| err("NoActiveShip", "Scoop requires an active ship"))?;
    let item_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    if item_id <= 0 {
        return Err(err("InvalidArgument", "Valid itemID required for Scoop"));
    }
    let sys_opt = ctx.systems.get_handle(sys_id);
    let (host_pos, item_pos) = if let Some(ref sys) = sys_opt {
        (
            sys.get_ball_snapshot(host_ship_id).await.ok().flatten().map(|(_, b)| b.position),
            sys.get_ball_snapshot(item_id).await.ok().flatten().map(|(_, b)| b.position),
        )
    } else {
        (None, None)
    };
    let (Some(sys), Some(hp), Some(ip)) = (sys_opt, host_pos, item_pos) else {
        return Err(err("ObjectNotInSpace", format!("Item {item_id} or active ship {host_ship_id} is not in space")));
    };
    let dist = hp.distance(ip);
    if dist > BAY_ACCESS_RANGE_M {
        return Err(err(
            "OutOfRange",
            format!("Item {item_id} is {dist:.0} m away (must be <= {BAY_ACCESS_RANGE_M} m)"),
        ));
    }
    check_pos_forcefield_coverage(ctx, sys_id, char_id, host_ship_id, &[hp, ip]).await?;
    if method == "ScoopToSMA" {
        store_ops::validate_in_space_ship_store_allowed(
            ctx,
            sys_id,
            &sys,
            host_ship_id,
            item_id,
            host_ship_id,
        )
        .await?;
    }
    let (target_flag_u16, target_flag) = match method {
        "ScoopToSMA" => (90u16, InventoryFlag::ShipHangar),
        "ScoopToInfrastructureHold" => (185u16, InventoryFlag::SpecializedInfrastructureHold),
        "ScoopToMobileDepotHold" => (179u16, InventoryFlag::SpecializedMobileDepotHold),
        "ScoopToFleetHangar" => (155u16, InventoryFlag::FleetHangar),
        _ => (5u16, InventoryFlag::Cargo),
    };
    let (_transfer_owner, _orig_singleton) = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(it) = snap.items.get(&item_id) else {
            return Err(err("ItemNotFound", format!("Item {item_id} not found")));
        };
        if crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_any_sys_in_snap(snap, item_id) {
            let msg = format!("Dungeon object {item_id} cannot be scooped");
            return Err(BridgeRpcError::with_client_error("CannotScoop", msg.clone(), eve_proto::ClientError::CustomInfo(msg)));
        }
        let it_type = ctx.sde.types.get(&it.type_id);
        let it_cat = it_type.map(|t| t.category_id).unwrap_or(0);
        let it_grp = it_type.map(|t| t.group_id).unwrap_or(0);
        if it.type_id == 23 {
            return Err(err("CannotPutContainerInContainer", "Cargo Containers cannot be scooped"));
        }
        let is_deployable = crate::services::mobile_deployables::is_mobile_structure(&ctx.sde, it.type_id);
        if (it_cat == 2 && it_grp == 12 || is_deployable) && snap.items.values().any(|child| child.location_id == item_id && child.quantity > 0) {
            return Err(err("CannotPutContainerInContainer", "Cannot scoop non-empty container"));
        }
        if it.location_id != sys_id as i64 {
            return Err(err("ObjectNotInSpace", format!("Item {item_id} is no longer in space")));
        }
        let Some(host) = snap.items.get(&host_ship_id) else {
            return Err(err("ShipNotFound", format!("Host ship {host_ship_id} not found")));
        };
        let host_type = ctx.sde.types.get(&host.type_id);
        let it_type = ctx.sde.types.get(&it.type_id);
        let it_cat = it_type.map(|t| t.category_id).unwrap_or(0);
        let it_grp = it_type.map(|t| t.group_id).unwrap_or(0);
        let it_singleton = it.singleton;
        let it_vol = effective_item_unit_volume(&ctx.sde, it) * (it.quantity as f64);
        let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        if !crate::services::mobile_deployables::can_deployable_be_scooped(it_grp) {
            return Err(err("CannotScoop", "This mobile deployable cannot be scooped"));
        }
        if let Some(meta) = snap.sp6_lifecycle.space_object_meta.get(&item_id) {
            if meta.anchor_start_unix.is_some() || meta.anchor_completed {
                return Err(err("CannotScoopAnchored", "Cannot scoop an anchored or anchoring object"));
            }
        }
        if it_grp == crate::services::mobile_deployables::GROUP_MOBILE_DEPOT && it.owner_id != char_id {
            return Err(err("OwnershipViolation", "Only the owner may access or scoop this Mobile Depot"));
        }
        if it_cat == 65 {
            return Err(err("CannotScoopStructure", "Structures cannot be scooped into ship holds"));
        }
        let check_corp_role = || -> Result<(), BridgeRpcError> {
            let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(
                caller_corp,
                char_id,
                None,
                ctx.now_unix(),
            );
            let has_role = is_ceo
                || (eff_roles & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER)) != 0;
            if !has_role {
                return Err(err("CorpRoleDenied", "Scooping corporation-owned items requires Director or Station Manager role"));
            }
            Ok(())
        };
        let mut to_transfer = false;
        match method {
            "ScoopToSMA" => {
                let Some(t) = it_type else {
                    return Err(err("ItemNotFound", format!("Type {} not found", it.type_id)));
                };
                if t.category_id != 6 {
                    return Err(err("CannotStoreCargoInSMA", "Only ships can be stored in a Ship Maintenance Bay"));
                }
                if !it.singleton {
                    return Err(err("OnlyAssembledShipsInSMA", "Only assembled ships can be stored in a Ship Maintenance Bay"));
                }
                let is_piloted = snap.characters.values().any(|c| c.active_ship_id == item_id && c.station_id.is_none());
                if is_piloted {
                    return Err(err("ShipPiloted", "Ship is currently piloted"));
                }
                let is_corp = caller_corp > 0 && it.owner_id == caller_corp;
                let owns = it.owner_id == char_id || is_corp;
                if !owns {
                    return Err(err("OwnershipViolation", format!("Ship {item_id} is owned by another character")));
                }
                if is_corp {
                    check_corp_role()?;
                }
                let has_non_charge_cargo = snap.items.values().any(|child| {
                    if child.location_id != item_id || child.quantity <= 0 {
                        return false;
                    }
                    if crate::domain::fitting::is_ship_fitting_slot_flag(child.flag)
                        || matches!(
                            child.flag,
                            InventoryFlag::DroneBay | InventoryFlag::FighterBay
                        )
                    {
                        return false;
                    }
                    let c_cat = ctx.sde.types.get(&child.type_id).map(|t| t.category_id).unwrap_or(0);
                    c_cat != 8
                });
                if has_non_charge_cargo {
                    return Err(err(
                        "ShipHasNonChargeCargo",
                        "Cannot store ship in Ship Maintenance Bay while it carries cargo other than charges/ammo",
                    ));
                }
                let sma_cap = host_type.and_then(|h| h.default_attributes.get(&908)).copied().unwrap_or(0.0);
                if sma_cap <= 0.0 {
                    return Err(err("NoShipMaintenanceBay", "Active ship has no Ship Maintenance Bay"));
                }
                let used_sma: f64 = snap
                    .items
                    .values()
                    .filter(|i| i.location_id == host_ship_id && matches!(i.flag as u16, 90 | 138) && i.item_id != item_id)
                    .map(|i| effective_item_unit_volume(&ctx.sde, i) * (i.quantity as f64))
                    .sum();
                if used_sma + it_vol > sma_cap + 1e-4 {
                    return Err(err("CapacityExceeded", format!("Ship Maintenance Bay capacity {sma_cap} m³ exceeded")));
                }
            }
            "ScoopToFleetHangar" => {
                if it_cat == 6 {
                    return Err(err("CannotStoreShipInFleetHangar", "Ships cannot be stored in Fleet Hangar"));
                }
                if it_grp == 186 {
                    return Err(err("CannotScoopWreck", "Wrecks cannot be scooped"));
                }
                let is_corp = caller_corp > 0 && it.owner_id == caller_corp;
                let owns = it.owner_id == char_id || is_corp || it.owner_id == 0;
                if !owns {
                    return Err(err("OwnershipViolation", "Item is owned by another character"));
                }
                if is_corp {
                    check_corp_role()?;
                }
                if it.owner_id == 0 {
                    to_transfer = true;
                }
                let fh_cap = host_type.and_then(|h| h.default_attributes.get(&912)).copied().unwrap_or(0.0);
                if fh_cap <= 0.0 {
                    return Err(err("NoFleetHangar", "Active ship has no Fleet Hangar"));
                }
                let used_fh: f64 = snap
                    .items
                    .values()
                    .filter(|i| i.location_id == host_ship_id && (i.flag as u16) == 155 && i.item_id != item_id)
                    .map(|i| effective_item_unit_volume(&ctx.sde, i) * (i.quantity as f64))
                    .sum();
                if used_fh + it_vol > fh_cap + 1e-4 {
                    return Err(err("CapacityExceeded", format!("Fleet Hangar capacity {fh_cap} m³ exceeded")));
                }
            }
            "ScoopToInfrastructureHold" => {
                if !is_infrastructure_item(&ctx.sde, it.type_id) {
                    return Err(err("UserError", "Item is not an infrastructure or deployable item"));
                }
                let is_corp = caller_corp > 0 && it.owner_id == caller_corp;
                let owns = it.owner_id == char_id || is_corp || it.owner_id == 0;
                if !owns {
                    return Err(err("OwnershipViolation", "Item is owned by another character"));
                }
                if is_corp {
                    check_corp_role()?;
                }
                if it.owner_id == 0 {
                    to_transfer = true;
                }
                let infra_cap = host_type.and_then(|h| h.default_attributes.get(&5646)).copied().unwrap_or(0.0);
                if infra_cap <= 0.0 {
                    return Err(err("NoInfrastructureHold", "Active ship has no Infrastructure Hold"));
                }
                let used_infra: f64 = snap
                    .items
                    .values()
                    .filter(|i| i.location_id == host_ship_id && (i.flag as u16) == 185 && i.item_id != item_id)
                    .map(|i| effective_item_unit_volume(&ctx.sde, i) * (i.quantity as f64))
                    .sum();
                if used_infra + it_vol > infra_cap + 1e-4 {
                    return Err(err("CapacityExceeded", format!("Infrastructure Hold capacity {infra_cap} m³ exceeded")));
                }
            }
            "ScoopToMobileDepotHold" => {
                if !is_mobile_depot(&ctx.sde, it.type_id) {
                    return Err(err("UserError", "Item is not a Mobile Depot"));
                }
                let is_corp = caller_corp > 0 && it.owner_id == caller_corp;
                let owns = it.owner_id == char_id || is_corp || it.owner_id == 0;
                if !owns {
                    return Err(err("OwnershipViolation", "Mobile Depot is owned by another character"));
                }
                if is_corp {
                    check_corp_role()?;
                }
                if it.owner_id == 0 {
                    to_transfer = true;
                }
                let depot_cap = host_type.and_then(|h| h.default_attributes.get(&5325)).copied().unwrap_or(0.0);
                if depot_cap <= 0.0 {
                    return Err(err("NoMobileDepotHold", "Active ship has no Mobile Depot Hold"));
                }
                let used_depot: f64 = snap
                    .items
                    .values()
                    .filter(|i| i.location_id == host_ship_id && (i.flag as u16) == 179 && i.item_id != item_id)
                    .map(|i| effective_item_unit_volume(&ctx.sde, i) * (i.quantity as f64))
                    .sum();
                if used_depot + it_vol > depot_cap + 1e-4 {
                    return Err(err("CapacityExceeded", format!("Mobile Depot Hold capacity {depot_cap} m³ exceeded")));
                }
            }
            "Scoop" => {
                if it_cat == 6 {
                    return Err(err("CannotStoreShipInCargo", "Ships cannot be scooped into cargo hold"));
                }
                if it_grp == 186 {
                    return Err(err("CannotScoopWreck", "Wrecks cannot be scooped into cargo"));
                }
                let is_corp = caller_corp > 0 && it.owner_id == caller_corp;
                let owns = it.owner_id == char_id || is_corp;
                if !owns {
                    if it.owner_id == 0 {
                        to_transfer = true;
                    } else {
                        return Err(err("OwnershipViolation", "Cannot scoop an item belonging to another character unless abandoned"));
                    }
                }
                if is_corp {
                    check_corp_role()?;
                }
                let cargo_cap = host_type.map(|h| h.capacity).unwrap_or(0.0);
                if cargo_cap <= 0.0 {
                    return Err(err("NoCargoHold", "Ship has no cargo capacity"));
                }
                let used_cargo: f64 = snap
                    .items
                    .values()
                    .filter(|i| i.location_id == host_ship_id && i.flag == InventoryFlag::Cargo && i.item_id != item_id)
                    .map(|i| effective_item_unit_volume(&ctx.sde, i) * (i.quantity as f64))
                    .sum();
                if used_cargo + it_vol > cargo_cap + 1e-4 {
                    return Err(err("CapacityExceeded", format!("Cargo capacity {cargo_cap} m³ exceeded")));
                }
            }
            _ => {}
        }
        let it_mut = snap.items.get_mut(&item_id).unwrap();
        it_mut.location_id = host_ship_id;
        it_mut.flag = target_flag;
        it_mut.singleton = it_cat == 6 || is_deployable || it_singleton;
        it_mut.version += 1;
        if to_transfer {
            it_mut.owner_id = char_id;
            snap.set_owner_recursive(item_id, char_id);
        }
        snap.item_positions.remove(&item_id);
        snap.sp6_lifecycle.space_object_meta.remove(&item_id);
        Ok((to_transfer, false))
    })?;
    if let Ok(Some(cs)) = sys.get_combat_state(item_id).await {
        crate::services::mobile_deployables::record_scooped_deployable_damage(ctx, item_id, &cs);
    }
    crate::services::notify_emitters_seasons_tactical::on_deployable_deactivated(ctx, session.fleet_id, item_id);
    crate::services::mobile_deployables::write_deployable_state(ctx, |st| {
        st.deployables.remove(&item_id);
    });
    if method == "ScoopToSMA" {
        store_ops::cleanup_ship_leaving_space(ctx, sys_id, &sys, char_id, item_id).await;
    }
    let _ = sys.remove_ball(item_id).await;
    ctx.db.try_with_mut_snapshot(|snap| {
        set_custom_item_flag_snap(snap, item_id, Some(target_flag_u16), ctx.now_unix_secs())
    })?;
    Ok(PyRep::keyval([
        ("itemID", PyRep::Integer(item_id)),
        ("hostShipID", PyRep::Integer(host_ship_id)),
        ("flagID", PyRep::Integer(target_flag_u16 as i64)),
    ]))
}

pub use super::fitting_ship_forcefield::{can_enter_forcefield, check_pos_forcefield_coverage};

#[cfg(test)]
#[path = "fitting_ship_bays_tests.rs"]
mod fitting_ship_bays_tests;
