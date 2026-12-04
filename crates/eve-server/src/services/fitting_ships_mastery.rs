//! `fitting_ships_mastery` — Ship Eject/LeaveShip, BoardStoredShip, SMA, Fleet Hangar,
//! Ship Config, LaunchFromContainer, Newbie Ship, Ship Tree/Masteries, Killmarks, FitShips & Simulation.

#![forbid(unsafe_code)]

use super::*;

/// Transfers in-space observer ownership and all queued `observer_events` from
/// `from_ball_id` to `to_ball_id`, optionally ensuring one incremental `AddBalls2`
/// for `to_ball_id` without triggering an in-system `SetState` (`#992`, `HF1005-02`, `#1342`).
async fn handoff_in_space_pilot_observer(
    sys: &crate::system_actor::SystemHandle,
    from_ball_id: i64,
    to_ball_id: i64,
    ensure_add_to_ball: bool,
) {
    if let Err(err) = sys
        .handoff_in_space_pilot_observer(from_ball_id, to_ball_id, ensure_add_to_ball)
        .await
    {
        tracing::warn!(
            solar_system_id = sys.solar_system_id,
            from_ball_id,
            to_ball_id,
            %err,
            "handoff_in_space_pilot_observer actor command failed"
        );
    }
}

const GROUP_CAPSULE: eve_sde::GroupId = 29;
const GROUP_CORVETTE: eve_sde::GroupId = 237;
const TYPE_CAPSULE: eve_sde::TypeId = 670;
const STARTER_CIVILIAN_MINER_TYPE_ID: eve_sde::TypeId = 3651;
const STARTER_TRITANIUM_TYPE_ID: eve_sde::TypeId = 34;
const DEFAULT_CHARACTER_RACE_ID: u32 = 2; // Minmatar
const NEWBIE_SHIP_CLAIM_KEY_BASE: i64 = -8_800_000;
const NEWBIE_SHIP_COOLDOWN_SECS: u64 = 60;

fn newbie_ship_claim_key(char_id: i64) -> i64 {
    NEWBIE_SHIP_CLAIM_KEY_BASE - char_id
}

fn read_newbie_ship_claim_unix(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> Option<u64> {
    snap.item_custom_names
        .get(&newbie_ship_claim_key(char_id))
        .and_then(|s| s.parse::<u64>().ok())
}

fn clear_newbie_ship_claim_unix(snap: &mut eve_db::WorldStateSnapshot, char_id: i64) {
    snap.item_custom_names
        .remove(&newbie_ship_claim_key(char_id));
}

fn record_newbie_ship_claim_unix(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
) {
    snap.item_custom_names
        .insert(newbie_ship_claim_key(char_id), now_unix.to_string());
}

/// Resolves the published racial starter corvette `TypeId` for `race_id` in O(1) via SDE
/// `races` table or canonical empire mapping, without scanning `sde.types` (`CMB-62`).
fn resolve_racial_corvette_type_id(
    sde: &eve_sde::SdeRegistry,
    race_id: u32,
) -> Option<eve_sde::TypeId> {
    let candidate = sde
        .race(race_id)
        .and_then(|r| r.corvette_type_id)
        .or_else(|| match race_id {
            1 => Some(601), // Caldari -> Ibis
            2 => Some(588), // Minmatar -> Reaper
            4 => Some(596), // Amarr -> Impairor
            8 => Some(606), // Gallente -> Velator
            _ => None,
        })?;
    sde.types
        .get(&candidate)
        .is_some_and(|t| t.group_id == GROUP_CORVETTE && t.published)
        .then_some(candidate)
}

fn transition_db_err_to_rpc(
    char_id: i64,
    action: &str,
    err: eve_db::DbError,
) -> BridgeRpcError {
    let kind = match err {
        eve_db::DbError::CharacterNotFound(_) => eve_proto::InternalFaultKind::NotFound,
        _ => eve_proto::InternalFaultKind::InvalidState,
    };
    eve_proto::RpcFault::internal(
        kind,
        format!("{action}: failed character transition for {char_id}: {err}"),
    )
    .into_bridge_rpc_error()
}

enum CorvetteTarget {
    ReuseExisting(eve_db::InventoryItemRecord),
    SpawnNew(eve_sde::TypeId),
}

/// Returns the deterministic boardable assembled corvette in `station_id`'s hangar
/// owned by `char_id` (preferring `preferred_type_id`), if any.
fn find_boardable_corvette_in_hangar(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    station_id: i64,
    active_ship_id: i64,
    corvette_group: Option<eve_sde::GroupId>,
    preferred_type_id: Option<eve_sde::TypeId>,
) -> Option<eve_db::InventoryItemRecord> {
    snap.items
        .items_in_location_with_flag(station_id, InventoryFlag::Hangar)
        .filter(|i| {
            i.owner_id == char_id
                && i.singleton
                && i.item_id != active_ship_id
                && ctx
                    .sde
                    .types
                    .get(&i.type_id)
                    .is_some_and(|t| Some(t.group_id) == corvette_group && t.published)
                && !snap.is_item_locked_in_contract_or_job(i.item_id)
                && !snap.is_structure_controller_saved_ship(i.item_id)
                && ctx
                    .check_type_skill_prerequisites_in_snapshot(snap, char_id, i.type_id)
                    .is_ok()
        })
        .min_by_key(|i| (Some(i.type_id) != preferred_type_id, i.item_id))
        .cloned()
}

/// Spawns a fresh assembled corvette of `corvette_type_id` in `station_id`'s hangar
/// with its Civilian Miner (`3651`) in `HiSlot0` and `1x Tritanium` (`34`) in `Cargo`.
fn spawn_starter_corvette_in_snap(
    ctx: &ServerContext,
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    station_id: i64,
    corvette_type_id: eve_sde::TypeId,
) -> i64 {
    snap.next_entity_id += 1;
    let corvette_id = snap.next_entity_id;
    let corvette_rec = eve_db::InventoryItemRecord {
        item_id: corvette_id,
        type_id: corvette_type_id,
        owner_id: char_id,
        location_id: station_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        version: 1,
        ..Default::default()
    };
    snap.items.insert(corvette_id, corvette_rec);

    // Fitted Civilian Miner + 1x Tritanium starter kit (#656, CMB-64)
    if ctx.sde.types.contains_key(&STARTER_CIVILIAN_MINER_TYPE_ID) {
        snap.next_entity_id += 1;
        let miner_id = snap.next_entity_id;
        let miner_rec = eve_db::InventoryItemRecord {
            item_id: miner_id,
            type_id: STARTER_CIVILIAN_MINER_TYPE_ID,
            owner_id: char_id,
            location_id: corvette_id,
            flag: InventoryFlag::HiSlot0,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        };
        snap.items.insert(miner_id, miner_rec);
    }
    if ctx.sde.types.contains_key(&STARTER_TRITANIUM_TYPE_ID) {
        snap.next_entity_id += 1;
        let trit_id = snap.next_entity_id;
        let trit_rec = eve_db::InventoryItemRecord {
            item_id: trit_id,
            type_id: STARTER_TRITANIUM_TYPE_ID,
            owner_id: char_id,
            location_id: corvette_id,
            flag: InventoryFlag::Cargo,
            quantity: 1,
            singleton: false,
            version: 1,
            ..Default::default()
        };
        snap.items.insert(trit_id, trit_rec);
    }
    corvette_id
}

/// Handles `dogmaIM.CreateNewbieShip`: legacy 0-arg callers from a capsule preserve
/// `AlreadyHaveShipInStation` when a corvette already exists in the station; V24
/// `(shipID, locationID)` calls from `StationSvc.CreateNewbieShip` ("Board my Corvette")
/// board an existing assembled corvette in the docked hangar if one is present, or spawn
/// a new racial starter corvette otherwise (#1411).
async fn handle_dogma_create_newbie_ship(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(station_id) = session.station_id.or(session.structure_id) else {
        return Err(BridgeRpcError::with_client_error(
            "NotDocked",
            "CreateNewbieShip requires being docked at a station or structure",
            eve_proto::ClientError::user(eve_proto::UserErrorKey::MustBeDocked),
        ));
    };
    let rpc = crate::services::RpcArgs::positional(args);
    let req_ship_id = rpc.opt_i64(0, "shipID").ok().flatten().filter(|&id| id > 0);
    if let Some(req_loc_id) = rpc.opt_i64(1, "locationID").ok().flatten().filter(|&id| id > 0) {
        if req_loc_id != station_id {
            return Err(BridgeRpcError {
                code: "StationMismatch".into(),
                message: format!(
                    "Requested station {req_loc_id} does not match docked station {station_id}"
                ),
                client_error: None,
            });
        }
    }
    let now_unix = ctx.now_unix_secs();
    // Resolve race & starter corvette O(1) outside the world write transaction (`CMB-62`).
    let pre_race_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.race_id))
        .unwrap_or(DEFAULT_CHARACTER_RACE_ID);
    let pre_racial_corvette_type_id = resolve_racial_corvette_type_id(&ctx.sde, pre_race_id);
    let (
        prev_ship_id,
        corvette_id,
        corvette_tid,
        race_id,
        old_ship_left_id,
        reused_existing,
    ) = ctx.db.try_with_mut_snapshot(|snap| {
        let (active_ship_id, race_id) = snap
            .characters
            .get(&char_id)
            .map(|c| (c.active_ship_id, c.race_id))
            .ok_or_else(|| {
                transition_db_err_to_rpc(
                    char_id,
                    "CreateNewbieShip",
                    eve_db::DbError::CharacterNotFound(char_id),
                )
            })?;
        // Match `ship.Board` (#1417 / HF1411-P1-02): never orphan `active_pilot_by_structure`
        // or bypass Standup gunner immobilization by spawning/boarding a corvette while controlling a structure.
        let controlling_structure = (active_ship_id > 0
            && snap.structures.contains_key(&active_ship_id))
            || session
                .ship_id
                .is_some_and(|sid| snap.structures.contains_key(&sid))
            || crate::services::station_structure::structure_upwell_ops::load_ext_state(snap)
                .active_pilot_by_structure
                .values()
                .any(|&pid| pid == char_id);
        if controlling_structure {
            return Err(BridgeRpcError {
                code: "ControllingStructure".into(),
                message: "Release structure control before boarding another ship".into(),
                client_error: None,
            });
        }
        let ship_grp = snap
            .items
            .get(&active_ship_id)
            .and_then(|i| ctx.sde.types.get(&i.type_id))
            .map(|t| t.group_id);
        let in_capsule = ship_grp == Some(GROUP_CAPSULE);
        let in_corvette = ship_grp == Some(GROUP_CORVETTE);
        // Legacy 0-arg callers require being in a capsule; V24.01 `base.pyj` passes `(shipID, locationID)`
        // directly from any active docked non-corvette ship (and auto-ejects/leaves that ship into the station hangar).
        if in_corvette {
            return Err(BridgeRpcError::with_client_error(
                "AlreadyInNewbieShip",
                "Character is already in a corvette",
                eve_proto::ClientError::user(eve_proto::UserErrorKey::AlreadyInNewbieShip),
            ));
        }
        if let Some(req_sid) = req_ship_id {
            if req_sid != active_ship_id {
                return Err(BridgeRpcError::with_rejection(
                    "ShipMismatch",
                    format!(
                        "Requested ship {req_sid} does not match active ship {active_ship_id}"
                    ),
                    eve_proto::UserErrorKey::CantShipNotPresent,
                    [] as [(&str, eve_proto::UserErrorArg); 0],
                    eve_proto::RejectionFacts::ShipNotInSpace {
                        ship_id: req_sid,
                        char_id: Some(char_id),
                        solar_system_id: session.solar_system_id,
                        action: "CreateNewbieShip".to_owned(),
                    },
                ));
            }
        } else if !in_capsule {
            return Err(BridgeRpcError::with_client_error(
                "AlreadyInNewbieShip",
                "Character is already in a corvette",
                eve_proto::ClientError::user(eve_proto::UserErrorKey::AlreadyInNewbieShip),
            ));
        }

        let prev_ship_id = session.ship_id.unwrap_or(active_ship_id);
        let racial_corvette_type_id = if race_id == pre_race_id {
            pre_racial_corvette_type_id
        } else {
            resolve_racial_corvette_type_id(&ctx.sde, race_id)
        };

        let existing_corvette = if req_ship_id.is_some() {
            find_boardable_corvette_in_hangar(
                ctx,
                snap,
                char_id,
                station_id,
                active_ship_id,
                Some(GROUP_CORVETTE),
                racial_corvette_type_id,
            )
        } else {
            let has_corvette_in_station = snap.items.items_in_location(station_id).any(|i| {
                i.owner_id == char_id
                    && i.singleton
                    && ctx
                        .sde
                        .types
                        .get(&i.type_id)
                        .is_some_and(|t| t.group_id == GROUP_CORVETTE)
            });
            if has_corvette_in_station {
                return Err(BridgeRpcError {
                    code: "AlreadyHaveShipInStation".into(),
                    message: "Character already has a corvette in this station".into(),
                    client_error: None,
                });
            }
            None
        };

        // Match #1036 (#1054) and #1417 (HF1411-P1-01): clear stale future claim timestamps and
        // enforce the 60s spawn cooldown strictly on the spawn path (`existing_corvette.is_none()`)
        // so it never blocks V24 Hangar corvette boarding or masks typed `AlreadyInNewbieShip`.
        if let Some(last_ts) = read_newbie_ship_claim_unix(snap, char_id) {
            if last_ts > now_unix {
                clear_newbie_ship_claim_unix(snap, char_id);
            } else if existing_corvette.is_none()
                && now_unix < last_ts.saturating_add(NEWBIE_SHIP_COOLDOWN_SECS)
            {
                return Err(BridgeRpcError {
                    code: "NewbieShipCooldown".into(),
                    message: "Corvette claim cooldown is still active".into(),
                    client_error: None,
                });
            }
        }

        let corvette_target = match existing_corvette {
            Some(existing) => CorvetteTarget::ReuseExisting(existing),
            None => {
                let corvette_type_id = racial_corvette_type_id.ok_or_else(|| BridgeRpcError {
                    code: "NoRacialCorvette".into(),
                    message: format!("No published SDE corvette for race {race_id}"),
                    client_error: None,
                })?;
                // Match `find_boardable_corvette_in_hangar` and `ship.Board` (#1433 / HF1417-P1-01):
                // verify the pilot meets the racial corvette's SDE skill prerequisites before leaving
                // their active ship or spawning a duplicate corvette in Hangar.
                ctx.check_type_skill_prerequisites_in_snapshot(snap, char_id, corvette_type_id)?;
                CorvetteTarget::SpawnNew(corvette_type_id)
            }
        };

        let mut old_ship_left_id: Option<i64> = None;
        if !in_capsule && active_ship_id > 0 {
            if let Some(old_it) = snap.items.get_mut(&active_ship_id) {
                old_it.location_id = station_id;
                old_it.flag = InventoryFlag::Hangar;
                old_it.version += 1;
                old_ship_left_id = Some(old_it.item_id);
            }
        }

        let (corvette_id, corvette_type_id, corvette_race_id, reused_existing) =
            match corvette_target {
                CorvetteTarget::ReuseExisting(existing) => {
                    let existing_race_id = ctx
                        .sde
                        .types
                        .get(&existing.type_id)
                        .and_then(|t| t.race_id)
                        .map(|r| r as _)
                        .unwrap_or(race_id);
                    (
                        existing.item_id,
                        existing.type_id,
                        existing_race_id,
                        true,
                    )
                }
                CorvetteTarget::SpawnNew(corvette_type_id) => {
                    let corvette_id = spawn_starter_corvette_in_snap(
                        ctx,
                        snap,
                        char_id,
                        station_id,
                        corvette_type_id,
                    );
                    (corvette_id, corvette_type_id, race_id, false)
                }
            };

        crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::KeepCurrent,
            Some(corvette_id),
            false,
            false,
        )
        .map_err(|e| transition_db_err_to_rpc(char_id, "CreateNewbieShip", e))?;
        if !reused_existing {
            record_newbie_ship_claim_unix(snap, char_id, now_unix);
        }
        Ok((
            prev_ship_id,
            corvette_id,
            corvette_type_id,
            corvette_race_id,
            old_ship_left_id,
            reused_existing,
        ))
    })?;

    if let Some(old_id) = old_ship_left_id {
        crate::services::space_destiny::space_warp_jump::deactivate_ship_modules_on_leave_space(
            ctx,
            char_id,
            old_id,
        );
        crate::sp6_lifecycle::abort_self_destruct_for_ship(ctx, old_id);
        ctx.invalidate_ship_fitting(old_id);
    }
    ctx.invalidate_ship_fitting(corvette_id);
    ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::BoardShip {
                ship_id: corvette_id,
            },
            "board_corvette",
        )
        .with_apply_db(false)
        .with_emit_on_session_changed(false),
    )
    .inspect_err(|err| {
        tracing::error!(
            char_id,
            corvette_id,
            ?err,
            "CreateNewbieShip post-commit session transition failed"
        );
    })?;
    if !reused_existing {
        crate::services::notify_emitters_skills_trade_godma::emit_pod_or_corvette_assembly(
            ctx,
            char_id,
            corvette_id,
            corvette_tid,
        );
    }
    if prev_ship_id != corvette_id {
        ctx.emit_typed_with_id_type(
            crate::router::NotificationTarget::Character(char_id),
            "clientID",
            crate::router::notify_registry::OnSessionChanged {
                is_remote: false,
                session: crate::router::build_session_state_keyval(session, char_id),
                change: PyRep::Dict(vec![(
                    PyRep::String("shipid".to_string()),
                    PyRep::Tuple(vec![
                        PyRep::Integer(prev_ship_id),
                        PyRep::Integer(corvette_id),
                    ]),
                )]),
            },
        );
    }
    // `ProcessActiveShipChanged` is derived by the V24 client (`DogmaLocation.MakeShipActive`)
    // from the `shipid` session change; the server never sends it.
    Ok(PyRep::keyval([
        ("shipID", PyRep::Integer(corvette_id)),
        ("typeID", PyRep::Integer(corvette_tid as i64)),
        ("raceID", PyRep::Integer(race_id as i64)),
    ]))
}

async fn handle_ship_eject_or_leave(
    ctx: &ServerContext,
    session: &mut SessionState,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(old_ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "No active ship to leave or eject from".into(),
            client_error: None,
        });
    };
    if method == "LeaveShip" && session.station_id.is_none() && session.structure_id.is_none() {
        return Err(BridgeRpcError {
            code: "CannotLeaveShipInSpace".into(),
            message: "LeaveShip is only allowed while docked; use Eject in space".into(),
            client_error: None,
        });
    }
    let (old_ship_type_id, old_ship_owner_id, char_dock, char_sys, char_home) = ctx.db.with_snapshot(|snap| {
        let ch = snap.characters.get(&char_id);
        let ship = snap.items.get(&old_ship_id);
        (
            ship.map(|it| it.type_id),
            ship.map(|it| it.owner_id),
            ch.and_then(|c| c.station_id.or(c.structure_id)),
            ch.map(|c| c.solar_system_id).filter(|&s| s > 0),
            ch.map(|c| c.home_station_id).unwrap_or(0),
        )
    });
    let dock_opt = session.station_id.or(session.structure_id).or(char_dock);
    let sys_opt = session.solar_system_id.or(char_sys);
    let loc_id = dock_opt
        .or_else(|| sys_opt.map(|s| s as i64))
        .or(if char_home > 0 { Some(char_home) } else { None })
        .unwrap_or(0);
    if method == "Eject" && dock_opt.is_some() {
        return Err(BridgeRpcError {
            code: "CannotEjectWhileDocked".into(),
            message: "Eject is only possible in space; use LeaveShip while docked".into(),
            client_error: None,
        });
    }
    if old_ship_type_id == Some(TYPE_CAPSULE) {
        return Err(BridgeRpcError {
            code: "CannotEjectFromCapsule".into(),
            message: "Cannot eject from a Capsule".into(),
            client_error: None,
        });
    }
    let now_unix = ctx.now_unix_secs();
    let mut live_eject_pos: Option<DVec3> = None;
    let has_explicit_pickid =
        kwargs.get("pickid").is_some_and(|v| !matches!(v, PyRep::None));
    let has_explicit_ship_id =
        kwargs.get("shipID").is_some_and(|v| !matches!(v, PyRep::None));
    let explicit_ship_id = if args.first().is_none_or(|a| matches!(a, PyRep::None))
        && !has_explicit_pickid
        && has_explicit_ship_id
    {
        crate::router::RpcArgs::new(args, kwargs).opt_positive_i64(0, "shipID")?
    } else {
        crate::router::RpcArgs::new(args, kwargs).opt_positive_i64(0, "pickid")?
    };
    if let Some(target_ship_id) = explicit_ship_id.filter(|&id| id != old_ship_id) {
        let owned_by_other = ctx.db.with_snapshot(|snap| {
            snap.items.get(&target_ship_id).is_some_and(|it| it.owner_id != char_id)
        });
        if owned_by_other {
            let message = format!("Ship {target_ship_id} is not owned by character {char_id}");
            return Err(BridgeRpcError::with_client_error(
                "OwnershipViolation",
                message.clone(),
                eve_proto::ClientError::CustomInfo(message),
            ));
        }
        let message = format!(
            "{method} target ship {target_ship_id} does not match active ship {old_ship_id}"
        );
        return Err(BridgeRpcError::with_client_error(
            "InvalidShip",
            message.clone(),
            eve_proto::ClientError::CustomInfo(format!("InvalidShip: {message}")),
        ));
    }
    if old_ship_type_id.is_none() {
        return Err(BridgeRpcError::with_rejection(
            "ShipNotFound",
            format!("Active ship {old_ship_id} not found"),
            eve_proto::UserErrorKey::CantShipNotPresent,
            [] as [(&str, eve_proto::UserErrorArg); 0],
            eve_proto::RejectionFacts::ShipNotInSpace {
                ship_id: old_ship_id,
                char_id: Some(char_id),
                solar_system_id: sys_opt,
                action: method.to_owned(),
            },
        ));
    }
    if old_ship_owner_id != Some(char_id) {
        let message = format!("Ship {old_ship_id} is not owned by character {char_id}");
        return Err(BridgeRpcError::with_client_error(
            "OwnershipViolation",
            message.clone(),
            eve_proto::ClientError::CustomInfo(message),
        ));
    }
    if method == "Eject" {
        crate::services::space_navigation_advanced::check_immobilizing_module_active(
            ctx,
            old_ship_id,
            "eject",
        )?;
        let Some(sys_id) = sys_opt else {
            return Err(BridgeRpcError::ship_not_in_space(
                old_ship_id,
                Some(char_id),
                None,
                "Eject",
                format!("Cannot eject from ship {old_ship_id}: no active solar system"),
            ));
        };
        let Some(sys_h) = ctx.systems.get_handle(sys_id) else {
            return Err(BridgeRpcError::ship_not_in_space(
                old_ship_id,
                Some(char_id),
                Some(sys_id),
                "Eject",
                format!("Active ship {old_ship_id} has no live ballpark entity in solar system {sys_id}"),
            ));
        };
        let Ok(Some((_, cur_b))) = sys_h.get_ball_snapshot(old_ship_id).await else {
            return Err(BridgeRpcError::ship_not_in_space(
                old_ship_id,
                Some(char_id),
                Some(sys_id),
                "Eject",
                format!("Active ship {old_ship_id} has no live ballpark entity in solar system {sys_id}"),
            ));
        };
        crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
            Some(&sys_h),
            &cur_b,
            eve_proto::WarpCommand::EjectOrBoardShip,
            "Eject",
            true,
        )?;
        match crate::services::space_nav_movement_guard::is_ship_module_cloaked_fail_closed(
            ctx,
            &sys_h,
            char_id,
            sys_id,
            old_ship_id,
        )
        .await
        {
            Ok(true) => {
                return Err(BridgeRpcError::from_user_key(
                    eve_proto::UserErrorKey::ShipCloaked,
                ));
            }
            Ok(false) => {}
            Err(e) => {
                return Err(eve_proto::RpcFault::internal(
                    eve_proto::InternalFaultKind::ActorUnavailable,
                    e,
                )
                .into_bridge_rpc_error());
            }
        }
        if fitting_cyno_portal::is_ship_cyno_active(ctx, old_ship_id) {
            return Err(BridgeRpcError {
                code: "CynosuralFieldActive".into(),
                message: "Cannot eject from ship while a Cynosural Field Generator is active".into(),
                client_error: None,
            });
        }
        let (has_weapon_timer, has_criminal_timer) = {
            let cw = ctx.crimewatch.read().unwrap_or_else(|e| e.into_inner());
            let st = cw.states.get(&char_id);
            (
                st.is_some_and(|s| s.is_weapon_timer_active(now_unix)),
                st.is_some_and(|s| s.is_criminal(now_unix)),
            )
        };
        if has_weapon_timer {
            return Err(BridgeRpcError {
                code: "CannotEjectActiveWeaponsTimer".into(),
                message: "Cannot eject from ship while a weapons timer is active".into(),
                client_error: None,
            });
        }
        let sys_sec = ctx
            .sde
            .solar_systems
            .get(&sys_id)
            .map(|s| s.security_status)
            .unwrap_or(0.0);
        if has_criminal_timer && sys_sec >= 0.45 {
            return Err(BridgeRpcError {
                code: "CannotEjectInvolvedInCrime".into(),
                message: "Cannot eject from ship while involved in a high-security crime".into(),
                client_error: None,
            });
        }
        live_eject_pos = Some(cur_b.position);
    }
    if crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None)
        .is_some()
    {
        return Err(BridgeRpcError {
            code: "SessionChangeTimerActive".into(),
            message: "Session change timer is active".into(),
            client_error: None,
        });
    }

    let capsule_id = ctx.db.try_with_mut_snapshot(|snap| {
        let Some(old_ship) = snap.items.get(&old_ship_id).cloned() else {
            return Err(BridgeRpcError::with_rejection(
                "ShipNotFound",
                format!("Active ship {old_ship_id} not found"),
                eve_proto::UserErrorKey::CantShipNotPresent,
                [] as [(&str, eve_proto::UserErrorArg); 0],
                eve_proto::RejectionFacts::ShipNotInSpace {
                    ship_id: old_ship_id,
                    char_id: Some(char_id),
                    solar_system_id: sys_opt,
                    action: method.to_owned(),
                },
            ));
        };
        if old_ship.owner_id != char_id {
            let message = format!("Ship {old_ship_id} is not owned by character {char_id}");
            return Err(BridgeRpcError::with_client_error(
                "OwnershipViolation",
                message.clone(),
                eve_proto::ClientError::CustomInfo(message),
            ));
        }
        if old_ship.type_id == TYPE_CAPSULE {
            return Err(BridgeRpcError {
                code: "CannotEjectFromCapsule".into(),
                message: "Cannot eject from a Capsule".into(),
                client_error: None,
            });
        }
        if let Some(os_mut) = snap.items.get_mut(&old_ship_id) {
            os_mut.location_id = loc_id;
            os_mut.flag = if dock_opt.is_some() {
                InventoryFlag::Hangar
            } else {
                InventoryFlag::None
            };
        }
        let pod_flag = if dock_opt.is_some() {
            InventoryFlag::Hangar
        } else {
            InventoryFlag::None
        };
        let existing = snap
            .items
            .items_in_location_with_flag(loc_id, pod_flag)
            .find(|it| {
                it.type_id == TYPE_CAPSULE
                    && it.owner_id == char_id
                    && snap.characters.character_by_active_ship(it.item_id).is_none()
            })
            .map(|it| it.item_id);

        let capsule_id = if let Some(cid) = existing {
            cid
        } else {
            snap.next_entity_id += 1;
            let cid = snap.next_entity_id;
            let rec = eve_db::InventoryItemRecord {
                item_id: cid,
                type_id: TYPE_CAPSULE,
                owner_id: char_id,
                location_id: loc_id,
                flag: if dock_opt.is_some() {
                    InventoryFlag::Hangar
                } else {
                    InventoryFlag::None
                },
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            };
            snap.items.insert(cid, rec);
            cid
        };
        if dock_opt.is_none() {
            let old_pos_arr = live_eject_pos
                .map(|p| p.to_array())
                .or_else(|| snap.item_positions.get(&old_ship_id).copied())
                .unwrap_or([0.0, 0.0, 0.0]);
            let pod_pos_arr = [old_pos_arr[0] + 150.0, old_pos_arr[1], old_pos_arr[2]];
            snap.item_positions.insert(old_ship_id, old_pos_arr);
            snap.item_positions.insert(capsule_id, pod_pos_arr);
            if let Some(sys_id) = sys_opt {
                crate::sp6_lifecycle::enter_space_in_snap(snap, capsule_id, sys_id);
            }
        }
        crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::KeepCurrent,
            Some(capsule_id),
            false,
            false,
        )
        .map_err(|e| transition_db_err_to_rpc(char_id, method, e))?;
        Ok(capsule_id)
    })?;

    crate::services::space_navigation_advanced::deactivate_ship_modules_on_leave_space(
        ctx,
        char_id,
        old_ship_id,
    );
    if dock_opt.is_none() {
        if let Some(sys_id) = sys_opt {
            if let Some(sys) = ctx.systems.get_handle(sys_id) {
                let _ = sys.stop_non_warp_module_cycles(old_ship_id).await;
                let cycle_mods = sys.active_cycle_module_ids_for_ship(old_ship_id);
                for mid in cycle_mods {
                    let _ = sys.remove_module_cycle(old_ship_id, mid).await;
                }
                let _ = sys.clear_target_locks(old_ship_id).await;
                crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
                    ctx,
                    char_id,
                    old_ship_id,
                    sys_id,
                );
                let _ = crate::services::notify_emitters_space_dungeons::flush_ship_all_ewar_sync(
                    ctx,
                    char_id,
                    Some(sys_id),
                    old_ship_id,
                );
                let _ = sys
                    .set_movement_mode(old_ship_id, eve_destiny::MovementMode::Stop)
                    .await;
                let old_pos = sys
                    .get_ball_snapshot(old_ship_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(_, b)| b.position)
                    .or(live_eject_pos)
                    .unwrap_or(DVec3::ZERO);
                let pod_pos = DVec3::new(old_pos.x + 150.0, old_pos.y, old_pos.z);
                ctx.db.with_mut_snapshot(|snap| {
                    snap.item_positions.insert(old_ship_id, old_pos.to_array());
                    snap.item_positions.insert(capsule_id, pod_pos.to_array());
                    crate::sp6_lifecycle::enter_space_in_snap(snap, capsule_id, sys_id);
                });
                let (pod_ball, pod_cs) = build_ejected_capsule_ball_and_combat_state(
                    ctx,
                    char_id,
                    capsule_id,
                    pod_pos,
                );
                let pod_slim = ctx.build_ship_slim_meta(char_id, TYPE_CAPSULE);
                let _ = sys
                    .spawn_ball_with_meta(pod_ball, pod_cs, pod_slim)
                    .await;
                // Transfer observer registration and pre-handoff events to `capsule_id`,
                // ensuring one incremental `AddBalls2` without emitting `SetState` (`#992`, `HF1005-02`).
                handoff_in_space_pilot_observer(&sys, old_ship_id, capsule_id, true).await;
                let vacated_meta =
                    build_vacated_ship_slim_meta(ctx, &sys, char_id, old_ship_id);
                let slim_changed = sys
                    .change_slim_item(old_ship_id, vacated_meta)
                    .await
                    .unwrap_or(false);
                let slim_ev = eve_destiny::DestinyEvent::OnSlimItemChange { ball_id: old_ship_id };
                if !slim_changed {
                    let _ = sys.emit_destiny_event(capsule_id, slim_ev.clone()).await;
                }
                let inter_ev = eve_destiny::DestinyEvent::SetBallInteractive {
                    ball_id: old_ship_id,
                    is_interactive: false,
                };
                let _ = sys.emit_destiny_event(capsule_id, inter_ev.clone()).await;
                let _ = sys.emit_packaged_actions(capsule_id, vec![slim_ev, inter_ev]).await;
            } else {
                crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
                    ctx,
                    char_id,
                    old_ship_id,
                    sys_id,
                );
                let _ = crate::services::notify_emitters_space_dungeons::flush_ship_all_ewar_sync(
                    ctx,
                    char_id,
                    Some(sys_id),
                    old_ship_id,
                );
            }
        }
    }

    ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::EjectToPod { capsule_id },
            "eject",
        )
        .with_apply_db(false)
        .with_emit_on_session_changed(false),
    )
    .inspect_err(|err| {
        tracing::error!(
            char_id,
            capsule_id,
            method,
            ?err,
            "Eject/LeaveShip post-commit session transition failed"
        );
    })?;
    ctx.invalidate_ship_fitting(old_ship_id);
    ctx.invalidate_ship_fitting(capsule_id);
    let changes = vec![(
        PyRep::String("shipid".to_string()),
        PyRep::Tuple(vec![PyRep::Integer(old_ship_id), PyRep::Integer(capsule_id)]),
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
    // `ProcessActiveShipChanged` is derived by the V24 client (`DogmaLocation.MakeShipActive`)
    // from the `shipid` session change; the server never sends it.

    let sys_id = session.solar_system_id.or_else(|| {
        ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id))
    }).unwrap_or(0);
    crate::services::space_destiny::record_session_change_timer(
        ctx, char_id, now_unix, sys_id, 0, "board_or_eject",
    );

    if method == "LeaveShip" {
        Ok(PyRep::Integer(capsule_id))
    } else {
        Ok(PyRep::keyval([
            ("capsuleID", PyRep::Integer(capsule_id)),
            ("shipID", PyRep::Integer(capsule_id)),
            ("abandonedShipID", PyRep::Integer(old_ship_id)),
            ("typeID", PyRep::Integer(i64::from(TYPE_CAPSULE))),
        ]))
    }
}

async fn handle_ship_board(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = crate::services::RpcArgs::positional(args);
    let Some(target_ship_id) = rpc.opt_i64(0, "shipID").ok().flatten().or(session.ship_id) else {
        return Err(BridgeRpcError {
            code: "ShipNotFound".into(),
            message: "Board requires target shipID argument or active ship in session"
                .into(),
            client_error: None,
        });
    };
    let now_unix = ctx.now_unix_secs();
    if crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None)
        .is_some()
    {
        return Err(BridgeRpcError {
            code: "SessionChangeTimerActive".into(),
            message: "Session change timer is active".into(),
            client_error: None,
        });
    }

    let mut in_space_board_positions: Option<(i64, [f64; 3], [f64; 3], u32)> = None;
    if session.station_id.is_none() && session.structure_id.is_none() {
        let Some(sys_id) = session.solar_system_id else {
            return Err(BridgeRpcError {
                code: "NoSolarSystem".into(),
                message: "Session has no active solar system".into(),
                client_error: None,
            });
        };
        let Some(cur_ship_id) = session.ship_id else {
            return Err(BridgeRpcError {
                code: "NoActiveShip".into(),
                message: "Cannot board in space without an active vessel/capsule".into(),
                client_error: None,
            });
        };
        if cur_ship_id != target_ship_id {
            let (has_weapon_timer, has_criminal_timer) = {
                let cw = ctx.crimewatch.read().unwrap_or_else(|e| e.into_inner());
                let st = cw.states.get(&char_id);
                (
                    st.is_some_and(|s| s.is_weapon_timer_active(now_unix)),
                    st.is_some_and(|s| s.is_criminal(now_unix)),
                )
            };
            if has_weapon_timer {
                return Err(BridgeRpcError {
                    code: "CannotStoreShipActiveWeaponsTimer".into(),
                    message: "Cannot board or switch ships in space while a weapons timer is active".into(),
                    client_error: None,
                });
            }
            let sys_sec = ctx
                .sde
                .solar_systems
                .get(&sys_id)
                .map(|s| s.security_status)
                .unwrap_or(0.0);
            if has_criminal_timer && sys_sec >= 0.45 {
                return Err(BridgeRpcError {
                    code: "CannotBoardShipInHighSecAsCriminal".into(),
                    message: "Cannot board a ship in high-security space while a Criminal Timer is active".into(),
                    client_error: None,
                });
            }
            let sys_handle = ctx
                .systems
                .wake_for_session_arrival_async(
                    sys_id,
                    crate::system_actor::SessionArrivalWakeReason::LoginInSpace,
                )
                .await
                .map_err(|err| {
                    let msg = format!("Failed to activate solar system {sys_id}: {err}");
                    BridgeRpcError::with_client_error(
                        "SystemTransitionFailed",
                        msg.clone(),
                        eve_proto::ClientError::CustomInfo(msg),
                    )
                })?;
            // Report missing active ship ball instead of silently spawning balls during precondition checks (`CMB-108`).
            let cur_ball = sys_handle.get_ball_snapshot(cur_ship_id).await.ok().flatten();
            let tgt_ball = sys_handle
                .get_ball_snapshot(target_ship_id)
                .await
                .ok()
                .flatten();
            let Some((_, cb)) = cur_ball else {
                tracing::warn!(
                    char_id,
                    ship_id = cur_ship_id,
                    solar_system_id = sys_id,
                    "ship.Board rejected: active ship item/ball mismatch (no live ball on grid)"
                );
                return Err(BridgeRpcError::ship_not_in_space(
                    cur_ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "BoardShip",
                    format!("Active ship {cur_ship_id} is not spawned on grid in system {sys_id}"),
                ));
            };
            let Some((_, tb)) = tgt_ball else {
                return Err(BridgeRpcError::ship_not_in_space(
                    target_ship_id,
                    Some(char_id),
                    Some(sys_id),
                    "BoardShip",
                    format!("Target ship {target_ship_id} is not spawned on grid in system {sys_id}"),
                ));
            };
            crate::services::space_navigation_advanced::check_immobilizing_module_active(
                ctx,
                cur_ship_id,
                "board ship",
            )?;
            for b in [&cb, &tb] {
                crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
                    Some(&sys_handle),
                    b,
                    eve_proto::WarpCommand::EjectOrBoardShip,
                    "BoardShip",
                    true,
                )?;
            }
            let cb_eff =
                crate::services::space_warp_jump::resolve_ship_ball_for_perimeter(ctx, &cb);
            let tb_eff =
                crate::services::space_warp_jump::resolve_ship_ball_for_perimeter(ctx, &tb);
            let dist = cb_eff.surface_distance(&tb_eff);
            if dist > 2_500.0 {
                return Err(BridgeRpcError {
                    code: "ShipOutOfBoardingRange".into(),
                    message: format!(
                        "Target ship {target_ship_id} is {:.1} m away (must be <= 2500 m)",
                        dist
                    ),
                    client_error: None,
                });
            }
            fitting_ship_bays::check_pos_forcefield_coverage(
                ctx,
                sys_id,
                char_id,
                target_ship_id,
                &[cb.position, tb.position],
            )
            .await?;
            in_space_board_positions =
                Some((cur_ship_id, cb.position.to_array(), tb.position.to_array(), sys_id));
        }
    }

    let (sid, was_capsule) = ctx.db.try_with_mut_snapshot(|snap| {
        if session.ship_id.is_some_and(|sid| snap.structures.contains_key(&sid)) {
            return Err(BridgeRpcError {
                code: "ControllingStructure".into(),
                message: "Release structure control before boarding another ship".into(),
                client_error: None,
            });
        }
        let Some(ship) = snap.items.get(&target_ship_id).cloned() else {
            return Err(BridgeRpcError {
                code: "ShipNotFound".into(),
                message: format!("Ship {target_ship_id} not found"),
                client_error: None,
            });
        };
        if ship.owner_id != char_id {
            return Err(BridgeRpcError {
                code: "OwnershipViolation".into(),
                message: format!(
                    "Ship {target_ship_id} is not owned by character {char_id}"
                ),
                client_error: None,
            });
        }
        let in_docked_hangar = session.station_id.or(session.structure_id).is_some();
        let reachable = if let Some(dock_id) = session.station_id.or(session.structure_id) {
            ship.location_id == dock_id && ship.flag == InventoryFlag::Hangar
        } else {
            Some(ship.location_id) == session.solar_system_id.map(|s| s as i64)
        };
        if !reachable
            || !ship.singleton
            || ship.flag == InventoryFlag::Locked
            || snap.is_item_locked_in_contract_or_job(target_ship_id)
            || (!in_docked_hangar
                && snap.characters.characters_by_active_ship(target_ship_id).any(|c| {
                    c.character_id != char_id
                        && c.station_id.is_none()
                        && c.structure_id.is_none()
                }))
        {
            return Err(BridgeRpcError {
                code: "ShipNotBoardable".into(),
                message: format!(
                    "Ship {target_ship_id} must be assembled, unlocked, unmanned, and at your current location"
                ),
                client_error: None,
            });
        }
        let is_ship = ctx
            .sde
            .types
            .get(&ship.type_id)
            .is_some_and(|t| t.category_id == eve_sde::classification::cat_ids::SHIP);
        if !is_ship {
            return Err(BridgeRpcError {
                code: "NotAShip".into(),
                message: format!("Item {target_ship_id} is not a ship"),
                client_error: None,
            });
        }
        ctx.check_type_skill_prerequisites_in_snapshot(snap, char_id, ship.type_id)?;
        if let Some((prev_sid, prev_pos_arr, tgt_pos_arr, sys_id)) = in_space_board_positions {
            if prev_sid != target_ship_id
                && snap.items.get(&prev_sid).is_some_and(|it| it.type_id != TYPE_CAPSULE)
            {
                snap.item_positions.insert(prev_sid, prev_pos_arr);
            }
            snap.item_positions.insert(target_ship_id, tgt_pos_arr);
            crate::sp6_lifecycle::enter_space_in_snap(snap, target_ship_id, sys_id);
        }
        let mut was_capsule = false;
        if let Some(prev) = session.ship_id.filter(|&p| p != target_ship_id) {
            if snap.items.get(&prev).is_some_and(|it| it.type_id == TYPE_CAPSULE) {
                let child_ids: Vec<i64> = snap.items.ids_in_location(prev).collect();
                for cid in child_ids {
                    if snap.items.remove(&cid).is_some() {
                        snap.item_positions.remove(&cid);
                        snap.item_custom_names.remove(&cid);
                        was_capsule = true;
                    }
                }
                if snap.items.remove(&prev).is_some() {
                    snap.item_positions.remove(&prev);
                    snap.item_custom_names.remove(&prev);
                    snap.sp6_lifecycle.ship_combat_hp.remove(&prev);
                    snap.sp6_lifecycle.ship_combat_hp.remove(&(-prev));
                    was_capsule = true;
                }
            }
        }
        crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            crate::router::TransitionLocation::KeepCurrent,
            Some(target_ship_id),
            false,
            false,
        )
        .map_err(|e| transition_db_err_to_rpc(char_id, "Board", e))?;
        Ok((target_ship_id, was_capsule))
    })?;

    let prev_ship_id = session.ship_id;
    if let Some(prev) = prev_ship_id {
        ctx.invalidate_ship_fitting(prev);
        if prev != sid {
            crate::services::space_navigation_advanced::deactivate_ship_modules_on_leave_space(
                ctx,
                char_id,
                prev,
            );
            if let Some(sys_id) = session.solar_system_id {
                if let Some(sys) = ctx.systems.get_handle(sys_id) {
                    let _ = sys.stop_non_warp_module_cycles(prev).await;
                }
            }
        }
        if prev != sid && session.station_id.is_none() && session.structure_id.is_none() {
            if let Some(sys_id) = session.solar_system_id {
                if let Some(sys) = ctx.systems.get_handle(sys_id) {
                    let cycle_mods = sys.active_cycle_module_ids_for_ship(prev);
                    for mid in cycle_mods {
                        let _ = sys.remove_module_cycle(prev, mid).await;
                    }
                    let _ = sys.clear_target_locks(prev).await;
                    crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
                        ctx, char_id, prev, sys_id,
                    );
                    let _ = crate::services::notify_emitters_space_dungeons::flush_ship_all_ewar_sync(
                        ctx,
                        char_id,
                        Some(sys_id),
                        prev,
                    );
                    if !was_capsule {
                        let _ = sys
                            .set_movement_mode(prev, eve_destiny::MovementMode::Stop)
                            .await;
                    }
                    // Transfer observer registration and pre-handoff events to `sid`
                    // before `take_ball(prev)` so `RemoveBall(prev)` and `OnSlimItemChange`
                    // flow incrementally (`#992`, `HF1005-02`) without `SetState` or stranded events.
                    handoff_in_space_pilot_observer(&sys, prev, sid, false).await;
                    let mut pkg_events = Vec::new();
                    if was_capsule {
                        let _ = sys.take_ball(prev).await;
                    } else {
                        if let Ok(Some((_, prev_ball))) = sys.get_ball_snapshot(prev).await {
                            ctx.db.with_mut_snapshot(|snap| {
                                snap.item_positions.insert(prev, prev_ball.position.to_array());
                            });
                        }
                        let vacated_meta =
                            build_vacated_ship_slim_meta(ctx, &sys, char_id, prev);
                        let prev_slim_changed = sys
                            .change_slim_item(prev, vacated_meta)
                            .await
                            .unwrap_or(false);
                        let prev_slim_ev =
                            eve_destiny::DestinyEvent::OnSlimItemChange { ball_id: prev };
                        if !prev_slim_changed {
                            let _ = sys.emit_destiny_event(sid, prev_slim_ev.clone()).await;
                        }
                        let prev_inter_ev =
                            eve_destiny::DestinyEvent::SetBallInteractive {
                                ball_id: prev,
                                is_interactive: false,
                            };
                        let _ = sys.emit_destiny_event(sid, prev_inter_ev.clone()).await;
                        pkg_events.push(prev_slim_ev);
                        pkg_events.push(prev_inter_ev);
                    }
                    let sid_type_id = ctx
                        .db
                        .with_snapshot(|s| s.items.get(&sid).map(|i| i.type_id))
                        .unwrap_or(0);
                    if let Ok(Some((_, sid_ball))) = sys.get_ball_snapshot(sid).await {
                        ctx.db.with_mut_snapshot(|snap| {
                            snap.item_positions.insert(sid, sid_ball.position.to_array());
                            crate::sp6_lifecycle::enter_space_in_snap(snap, sid, sys_id);
                        });
                    }
                    let boarded_slim = ctx.build_ship_slim_meta(char_id, sid_type_id);
                    let slim_changed = sys
                        .change_slim_item(sid, boarded_slim)
                        .await
                        .unwrap_or(false);
                    let slim_ev =
                        eve_destiny::DestinyEvent::OnSlimItemChange { ball_id: sid };
                    if !slim_changed {
                        let _ = sys.emit_destiny_event(sid, slim_ev.clone()).await;
                    }
                    let inter_ev = eve_destiny::DestinyEvent::SetBallInteractive {
                        ball_id: sid,
                        is_interactive: true,
                    };
                    let _ = sys.emit_destiny_event(sid, inter_ev.clone()).await;
                    pkg_events.push(slim_ev);
                    pkg_events.push(inter_ev);
                    let _ = sys.emit_packaged_actions(sid, pkg_events).await;
                } else {
                    crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
                        ctx, char_id, prev, sys_id,
                    );
                    let _ = crate::services::notify_emitters_space_dungeons::flush_ship_all_ewar_sync(
                        ctx,
                        char_id,
                        Some(sys_id),
                        prev,
                    );
                }
            }
        }
    }
    ctx.invalidate_ship_fitting_cache_only(sid);
    let _ = ctx.fit(char_id, sid);
    if session.station_id.is_none() && session.structure_id.is_none() {
        if let Some(sys_id) = session.solar_system_id.filter(|&s| s > 0) {
            let sid_type_id = ctx
                .db
                .with_snapshot(|s| s.items.get(&sid).map(|i| i.type_id))
                .unwrap_or(0);
            if sid_type_id > 0 {
                if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
                    let boarded_cs =
                        ctx.build_ship_combat_state(char_id, sid, sid_type_id);
                    let sync_ref = boarded_cs.clone();
                    if let Ok(Some(updated_cs)) = sys_h
                        .modify_combat_state(sid, move |cs| {
                        let scale_attr = |cur: f64,
                                          prev_max: f64,
                                          new_max: f64,
                                          persisted_val: f64| {
                            if new_max <= 0.0 {
                                0.0
                            } else if prev_max <= 0.0 {
                                persisted_val.clamp(0.0, new_max)
                            } else {
                                ((cur / prev_max).clamp(0.0, 1.0)) * new_max
                            }
                        };
                        cs.shield_hp = scale_attr(
                            cs.shield_hp,
                            cs.max_shield_hp,
                            boarded_cs.max_shield_hp,
                            boarded_cs.shield_hp,
                        );
                        cs.max_shield_hp = boarded_cs.max_shield_hp;
                        cs.base_max_shield_hp = boarded_cs.base_max_shield_hp;
                        cs.armor_hp = scale_attr(
                            cs.armor_hp,
                            cs.max_armor_hp,
                            boarded_cs.max_armor_hp,
                            boarded_cs.armor_hp,
                        );
                        cs.max_armor_hp = boarded_cs.max_armor_hp;
                        cs.base_max_armor_hp = boarded_cs.base_max_armor_hp;
                        cs.structure_hp = scale_attr(
                            cs.structure_hp,
                            cs.max_structure_hp,
                            boarded_cs.max_structure_hp,
                            boarded_cs.structure_hp,
                        );
                        cs.max_structure_hp = boarded_cs.max_structure_hp;
                        cs.base_max_structure_hp = boarded_cs.base_max_structure_hp;
                        cs.capacitor = scale_attr(
                            cs.capacitor,
                            cs.max_capacitor,
                            boarded_cs.max_capacitor,
                            boarded_cs.capacitor,
                        );
                        cs.max_capacitor = boarded_cs.max_capacitor;
                        cs.base_max_capacitor = boarded_cs.base_max_capacitor;
                        cs.shield_recharge_time_ms =
                            boarded_cs.shield_recharge_time_ms;
                        cs.capacitor_recharge_time_ms =
                            boarded_cs.capacitor_recharge_time_ms;
                        cs.base_capacitor_recharge_time_ms =
                            boarded_cs.base_capacitor_recharge_time_ms;
                        cs.signature_radius = boarded_cs.signature_radius;
                        cs.base_signature_radius = boarded_cs.base_signature_radius;
                        cs.tp_sig_multiplier = boarded_cs.tp_sig_multiplier;
                        cs.base_max_velocity = boarded_cs.base_max_velocity;
                        cs.base_mass = boarded_cs.base_mass;
                        cs.base_inertia = boarded_cs.base_inertia;
                        cs.shield_resonance = boarded_cs.shield_resonance;
                        cs.base_shield_resonance = boarded_cs.base_shield_resonance;
                        cs.armor_resonance = boarded_cs.armor_resonance;
                        cs.base_armor_resonance = boarded_cs.base_armor_resonance;
                        cs.structure_resonance = boarded_cs.structure_resonance;
                        cs.base_structure_resonance =
                            boarded_cs.base_structure_resonance;
                    })
                    .await
                    {
                        let _ = sys_h.try_sync_ship_ballpark_stats(sid, &sync_ref);
                        crate::sp6_lifecycle::persist_existing_ship_combat_hp_for_system_in_db(
                            &ctx.db,
                            sys_id,
                            std::iter::once((sid, &updated_cs)),
                        );
                    }
                }
            }
        }
    }
    let _ = ctx.push_fit_projection(char_id, sid);
    ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::BoardShip { ship_id: sid },
            "ship_board",
        )
        .with_apply_db(false)
        .with_emit_on_session_changed(false),
    )
    .inspect_err(|err| {
        tracing::error!(
            char_id,
            ship_id = sid,
            ?err,
            "Board post-commit session transition failed"
        );
    })?;
    let sys_id = session.solar_system_id.or_else(|| {
        ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.solar_system_id))
    }).unwrap_or(0);
    crate::services::space_destiny::record_session_change_timer(
        ctx, char_id, now_unix, sys_id, 0, "board_or_eject",
    );
    let (ship_tid, ship_gid) = ctx.db.with_snapshot(|s| {
        let tid = s.items.get(&sid).map(|i| i.type_id).unwrap_or(0);
        let gid = ctx.sde.types.get(&tid).map(|t| t.group_id).unwrap_or(0);
        (tid, gid)
    });
    crate::services::operations_manager_helpers::record_server_operation_event(
        ctx,
        char_id,
        "shipBoarded",
        &[("typeID", ship_tid.to_string()), ("groupID", ship_gid.to_string())],
        1,
    );
    if prev_ship_id != Some(sid) {
        let changes = vec![(
            PyRep::String("shipid".to_string()),
            PyRep::Tuple(vec![
                prev_ship_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                PyRep::Integer(sid),
            ]),
        )];
        ctx.emit_typed_with_id_type(
            crate::router::NotificationTarget::Character(char_id),
            "clientID",
            crate::router::notify_registry::OnSessionChanged {
                is_remote: false,
                session: crate::router::build_session_state_keyval(
                    session, char_id,
                ),
                change: PyRep::Dict(changes),
            },
        );
    }
    Ok(prime_ship_on_board(ctx, session, char_id, sid))
}

async fn handle_launch_from_container(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(sys_id) = session.solar_system_id else {
        return Err(BridgeRpcError {
            code: "NotInSpace".into(),
            message: "Launching a ship from a container or bay requires being in space".into(),
            client_error: None,
        });
    };
    let Some(active_ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "LaunchFromContainer requires an active ship".into(),
            client_error: None,
        });
    };
    let rpc = crate::router::RpcArgs::positional(args);
    let item_id = if args.len() >= 2 {
        rpc.req_positive_i64(1, "itemID")?
    } else {
        rpc.req_positive_i64(0, "itemID")?
    };
    let supplied_password = kwargs.get("password").and_then(|v| v.as_str()).or_else(|| args.iter().find_map(|a| a.as_str()));
    let not_in_space_err = || BridgeRpcError { code: "ObjectNotInSpace".into(), message: "Active ship not in space".into(), client_error: None };
    let Some(sys) = ctx.systems.get_handle(sys_id) else {
        return Err(not_in_space_err());
    };
    let (active_pos, active_radius) = match sys.get_ball_snapshot(active_ship_id).await {
        Ok(Some((_, b))) => (b.position, b.radius.max(0.0)),
        _ => return Err(not_in_space_err()),
    };
    let (type_id, parent_id, item_owner) = ctx.db.try_with_mut_snapshot(|snap| {
        let (type_id, parent_id, item_owner) = {
            let Some(it) = snap.items.get(&item_id) else {
                return Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("Item {item_id} not found"),
                    client_error: None,
                });
            };
            let it_type = ctx.sde.types.get(&it.type_id);
            let cat_id = it_type.map(|t| t.category_id).unwrap_or(0);
            let grp_id = it_type.map(|t| t.group_id).unwrap_or(0);
            let is_assembled_ship = cat_id == eve_sde::classification::cat_ids::SHIP && it.singleton;
            let is_valid_container = matches!(grp_id, 12 | 340 | 448 | 649 | 952)
                || cat_id == eve_sde::classification::cat_ids::CELESTIAL;
            if !is_assembled_ship && !is_valid_container {
                return Err(BridgeRpcError {
                    code: "InvalidLaunchItem".into(),
                    message: "Only assembled ships and valid containers can be launched".into(),
                    client_error: None,
                });
            }
            (it.type_id, it.location_id, it.owner_id)
        };
        let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        let parent_owner = snap.items.get(&parent_id).map(|i| i.owner_id).unwrap_or(0);
        let is_sma = snap.items.get(&parent_id).and_then(|p| ctx.sde.types.get(&p.type_id)).and_then(|t| t.default_attributes.get(&908)).copied().unwrap_or(0.0) > 0.0;
        let parent_ok = if let Some(parent) = snap.items.get(&parent_id) {
            parent.location_id == sys_id as i64
                && (parent.owner_id == char_id
                    || (corp_id > 0 && parent.owner_id == corp_id)
                    || item_owner == char_id)
                && super::fitting_containers_ships::can_character_access_ship_bay_with_password_snap(snap, char_id, parent_id, parent_owner, is_sma, supplied_password)
        } else {
            false
        };
        if !parent_ok {
            return Err(BridgeRpcError {
                code: "LaunchAccessDenied".into(),
                message: format!("Item {item_id} is not inside an accessible container or ship bay in system {sys_id}"),
                client_error: None,
            });
        }
        Ok((type_id, parent_id, item_owner))
    })?;
    let (parent_pos, parent_radius) = match sys.get_ball_snapshot(parent_id).await {
        Ok(Some((_, b))) => (b.position, b.radius.max(0.0)),
        _ => {
            let snap_pos = ctx.db.with_snapshot(|snap| {
                let in_space = snap.items.get(&parent_id).is_some_and(|i| i.location_id == sys_id as i64);
                if !in_space {
                    return None;
                }
                let rad = snap
                    .items
                    .get(&parent_id)
                    .and_then(|i| ctx.sde.types.get(&i.type_id))
                    .map(|t| t.radius.max(0.0))
                    .unwrap_or(0.0);
                snap.item_positions
                    .get(&parent_id)
                    .map(|p| (DVec3::new(p[0], p[1], p[2]), rad))
                    .or_else(|| {
                        snap.structures
                            .get(&parent_id)
                            .map(|s| (DVec3::new(s.position[0], s.position[1], s.position[2]), rad))
                    })
            });
            match snap_pos {
                Some(pr) => pr,
                None => {
                    return Err(BridgeRpcError {
                        code: "ObjectNotInSpace".into(),
                        message: format!("Parent {parent_id} is not in space in system {sys_id}"),
                        client_error: None,
                    });
                }
            }
        }
    };
    if (active_pos.distance(parent_pos) - active_radius - parent_radius).max(0.0) > 2_500.0 {
        return Err(BridgeRpcError {
            code: "OutOfRange".into(),
            message: "Parent ship/container is out of range (>2500m)".into(),
            client_error: None,
        });
    }
    let is_ship = ctx
        .sde
        .types
        .get(&type_id)
        .is_some_and(|t| t.category_id == eve_sde::classification::cat_ids::SHIP);
    let launch_pos = DVec3::new(parent_pos.x + 300.0, parent_pos.y, parent_pos.z);
    let (moved_qty, custom_name) = ctx.db.try_with_mut_snapshot(|snap| {
        let parent_in_space = snap.items.get(&parent_id).is_some_and(|p| p.location_id == sys_id as i64)
            || snap.structures.get(&parent_id).is_some_and(|s| s.solar_system_id == sys_id);
        if !parent_in_space {
            return Err(BridgeRpcError {
                code: "ObjectNotInSpace".into(),
                message: format!("Parent {parent_id} is not in space in system {sys_id}"),
                client_error: None,
            });
        }
        let it = snap.items.get_mut(&item_id).ok_or_else(|| BridgeRpcError {
            code: "ItemNotFound".into(),
            message: format!("Item {item_id} not found"),
            client_error: None,
        })?;
        if it.location_id != parent_id {
            return Err(BridgeRpcError {
                code: "LaunchAccessDenied".into(),
                message: format!("Item {item_id} is no longer in parent {parent_id}"),
                client_error: None,
            });
        }
        it.location_id = sys_id as i64;
        it.flag = InventoryFlag::None;
        it.singleton = true;
        it.version += 1;
        let moved_qty = i64::try_from(it.quantity).unwrap_or(i64::MAX).max(1);
        snap.item_positions.insert(item_id, [launch_pos.x, launch_pos.y, launch_pos.z]);
        if is_ship {
            crate::sp6_lifecycle::enter_space_in_snap(snap, item_id, sys_id);
        }
        let custom_name = snap
            .item_custom_names
            .get(&item_id)
            .filter(|n| !n.is_empty())
            .cloned();
        Ok((moved_qty, custom_name))
    })?;
    let t_sde = ctx.sde.types.get(&type_id);
    let launched_cs = if is_ship {
        let mut cs = ctx.build_ship_combat_state(item_owner, item_id, type_id);
        crate::sp6_lifecycle::apply_persisted_hp_to_combat_state(ctx, item_id, &mut cs);
        cs
    } else {
        eve_destiny::CombatState::default()
    };
    let _ = sys
        .spawn_ball_with_meta(
            eve_destiny::Ball {
                id: item_id,
                type_id,
                position: launch_pos,
                velocity: DVec3::ZERO,
                max_velocity: launched_cs
                    .base_max_velocity
                    .unwrap_or(200.0),
                inertia: launched_cs.base_inertia.unwrap_or(1.0),
                mass: launched_cs
                    .base_mass
                    .unwrap_or_else(|| t_sde.map(|t| t.mass.max(1_000.0)).unwrap_or(1_000_000.0)),
                radius: t_sde.map(|t| t.radius.max(20.0)).unwrap_or(50.0),
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            },
            launched_cs,
            eve_destiny::SlimItemMeta {
                group_id: t_sde.map(|t| t.group_id).unwrap_or(25),
                category_id: t_sde.map(|t| t.category_id).unwrap_or(6),
                owner_id: item_owner,
                char_id: None,
                corp_id: session.corporation_id.unwrap_or(-1),
                alliance_id: session.alliance_id.unwrap_or(-1),
                security_status: 0.0,
                is_cloaked: false,
                name: custom_name.or_else(|| t_sde.map(|t| t.name.clone()).filter(|n| !n.is_empty())),
                ..Default::default()
            },
        )
        .await;
    ctx.emit_typed(
        crate::router::NotificationTarget::SolarSystem(sys_id),
        crate::router::notify_registry::DoBallsAddedShipRef {
            item_id,
            type_id: type_id as i64,
        },
    );
    crate::services::pve_dungeon_runtime::on_dungeon_container_cargo_changed(
        ctx,
        char_id,
        Some(sys_id),
        parent_id,
        i64::from(sys_id),
        type_id,
        moved_qty,
    )
    .await;
    crate::services::pve_dungeon_runtime::on_dungeon_item_looted(
        ctx,
        char_id,
        Some(sys_id),
        parent_id,
        type_id,
    )
    .await;
    Ok(PyRep::keyval([
        ("launchedItemID", PyRep::Integer(item_id)),
        ("typeID", PyRep::Integer(type_id as i64)),
        ("solarSystemID", PyRep::Integer(sys_id as i64)),
    ]))
}

fn handle_get_required_skill_levels(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, _char_id) = ServerContext::require_character(session)?;
    let raw_id = args.first().and_then(|a| a.as_i64()).unwrap_or(587);
    let type_id = ctx
        .db
        .with_snapshot(|s| s.items.get(&raw_id).map(|i| i.type_id))
        .unwrap_or(raw_id as TypeId);
    let Some(t) = ctx.sde.types.get(&type_id) else {
        return Err(BridgeRpcError {
            code: "TypeNotFound".into(),
            message: format!("Type {type_id} not found"),
            client_error: None,
        });
    };
    let mut req_skills = Vec::new();
    for &(sk_attr, lvl_attr) in &[
        (182u16, 277u16),
        (183, 278),
        (184, 279),
        (1285, 1286),
        (1289, 1287),
        (1290, 1288),
    ] {
        if let Some(&sk_tid) = t.default_attributes.get(&sk_attr) {
            let lvl = t.default_attributes.get(&lvl_attr).copied().unwrap_or(1.0) as i64;
            if sk_tid > 0.0 {
                req_skills.push((PyRep::Integer(sk_tid as i64), PyRep::Integer(lvl)));
            }
        }
    }
    Ok(PyRep::keyval([
        ("typeID", PyRep::Integer(type_id as i64)),
        ("typeName", PyRep::String(t.name.clone())),
        ("groupID", PyRep::Integer(t.group_id as i64)),
        ("raceID", t.race_id.map(|r| PyRep::Integer(r as i64)).unwrap_or(PyRep::None)),
        ("factionID", t.faction_id.map(|f| PyRep::Integer(f as i64)).unwrap_or(PyRep::None)),
        ("requiredSkills", PyRep::Dict(req_skills)),
    ]))
}

/// Loads persistent certificate state for `char_id` from `snap.node_graph_state.certificates`.
pub fn load_certificate_state(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> eve_db::CharacterCertificateState {
    snap.node_graph_state
        .certificates
        .get(&char_id)
        .cloned()
        .unwrap_or_default()
}

/// Derives certificate levels (`0..=5`) for a character from their trained skill levels and SDE.
pub fn derive_certificate_levels(
    ctx: &ServerContext,
    char_id: i64,
) -> HashMap<u32, u8> {
    let trained_skills = ctx.character_skill_levels(char_id);
    let mut cert_levels = HashMap::new();

    if let Ok(bundle) = ctx.sde.load_certificates_and_masteries() {
        for (&cid, cert) in &bundle.certificates {
            if cert.skill_types.is_empty() {
                continue;
            }
            let mut cert_level = 0u8;
            for lvl in (1u8..=5u8).rev() {
                let tier_idx = (lvl - 1) as usize;
                let has_any_req = cert
                    .skill_types
                    .values()
                    .any(|req_levels| req_levels[tier_idx] > 0);
                let all_met = has_any_req
                    && cert.skill_types.iter().all(|(&req_skill_id, req_levels)| {
                        let req_lvl = req_levels[tier_idx];
                        req_lvl == 0
                            || trained_skills.get(&req_skill_id).copied().unwrap_or(0) >= req_lvl
                    });
                if all_met {
                    cert_level = lvl;
                    break;
                }
            }
            if cert_level > 0 {
                cert_levels.insert(cid, cert_level);
            }
        }
    }

    cert_levels
}

/// Derives ship mastery tier (`0..=5`) for `ship_type_id` from the character's derived certificate levels.
pub fn derive_ship_mastery_level(
    ctx: &ServerContext,
    char_id: i64,
    ship_type_id: u32,
) -> u8 {
    let Ok(bundle) = ctx.sde.load_certificates_and_masteries() else {
        return 0;
    };
    let Some(levels) = bundle.masteries_by_ship_type.get(&ship_type_id) else {
        return 0;
    };
    let cert_levels = derive_certificate_levels(ctx, char_id);
    let mut mastery = 0u8;
    for (idx, req_certs) in levels.iter().enumerate() {
        let target_lvl = (idx as u8).saturating_add(1);
        if req_certs.is_empty() {
            break;
        }
        let all_met = req_certs
            .iter()
            .all(|cid| cert_levels.get(cid).copied().unwrap_or(0) >= target_lvl);
        if all_met {
            mastery = target_lvl;
        } else {
            break;
        }
    }
    mastery
}

/// Returns `(certificate_ids, required_skills)` for `ship_type_id` at `req_mastery_level` (`1..=5`) from SDE.
pub fn ship_mastery_tier_requirements(
    ctx: &ServerContext,
    ship_type_id: u32,
    req_mastery_level: u8,
) -> (Vec<u32>, Vec<(u32, u8)>) {
    let tier_idx = (req_mastery_level.clamp(1, 5) - 1) as usize;
    let Ok(bundle) = ctx.sde.load_certificates_and_masteries() else {
        return (Vec::new(), Vec::new());
    };
    let Some(cert_ids) = bundle
        .masteries_by_ship_type
        .get(&ship_type_id)
        .and_then(|lvls| lvls.get(tier_idx))
    else {
        return (Vec::new(), Vec::new());
    };
    let mut req_map: std::collections::BTreeMap<u32, u8> = std::collections::BTreeMap::new();
    for cid in cert_ids {
        if let Some(cert) = bundle.certificates.get(cid) {
            for (&sk_id, req_levels) in &cert.skill_types {
                let req_lvl = req_levels[tier_idx];
                if req_lvl > 0 {
                    req_map
                        .entry(sk_id)
                        .and_modify(|cur| *cur = (*cur).max(req_lvl))
                        .or_insert(req_lvl);
                }
            }
        }
    }
    (cert_ids.clone(), req_map.into_iter().collect())
}

/// Builds the `GetMyCertificates` keyval payload for the active session character.
pub fn get_my_certificates_pyrep(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let mut cert_map = derive_certificate_levels(ctx, char_id);
    if session.has_gm_role() {
        ctx.db.with_snapshot(|snap| {
            let state = load_certificate_state(snap, char_id);
            for (cid, lvl) in state.certificates {
                cert_map
                    .entry(cid)
                    .and_modify(|cur| *cur = (*cur).max(lvl))
                    .or_insert(lvl);
            }
        });
    }
    let entries: Vec<(PyRep, PyRep)> = cert_map
        .into_iter()
        .map(|(cid, lvl)| (PyRep::Integer(cid as i64), PyRep::Integer(lvl as i64)))
        .collect();
    let flags_map = ctx.db.with_snapshot(|snap| load_certificate_state(snap, char_id).flags);
    let flag_entries: Vec<(PyRep, PyRep)> = flags_map
        .into_iter()
        .map(|(cid, f)| (PyRep::Integer(cid as i64), PyRep::Integer(f as i64)))
        .collect();
    Ok(PyRep::keyval([
        ("characterID", PyRep::Integer(char_id)),
        ("certificates", PyRep::Dict(entries)),
        ("certificateFlags", PyRep::Dict(flag_entries)),
    ]))
}

fn handle_get_curr_char_mastery_level(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(ship_type_id) = args
        .first()
        .and_then(|a| a.as_i64())
        .and_then(|v| TypeId::try_from(v).ok())
        .filter(|&tid| tid > 0 && ctx.sde.types.contains_key(&tid))
    else {
        return Err(BridgeRpcError::user_error("InvalidShipTypeID"));
    };
    let level = derive_ship_mastery_level(ctx, char_id, ship_type_id);
    Ok(PyRep::Integer(level as i64))
}

fn handle_get_certificates_for_ship_by_mastery_level(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(ship_type_id) = args
        .first()
        .and_then(|a| a.as_i64())
        .and_then(|v| TypeId::try_from(v).ok())
        .filter(|&tid| tid > 0 && ctx.sde.types.contains_key(&tid))
    else {
        return Err(BridgeRpcError::user_error("InvalidShipTypeID"));
    };
    let req_mastery_level = args.get(1).and_then(|a| a.as_i64()).unwrap_or(1).clamp(1, 5) as u8;
    let (cids, _) = ship_mastery_tier_requirements(ctx, ship_type_id, req_mastery_level);
    let mastery_level = derive_ship_mastery_level(ctx, char_id, ship_type_id);
    Ok(PyRep::keyval([
        ("shipTypeID", PyRep::Integer(ship_type_id as i64)),
        ("masteryLevel", PyRep::Integer(mastery_level as i64)),
        ("requestedMasteryLevel", PyRep::Integer(req_mastery_level as i64)),
        ("certificates", PyRep::List(cids.into_iter().map(|c| PyRep::Integer(c as i64)).collect())),
    ]))
}

fn handle_get_skills_required_for_mastery_level(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(ship_type_id) = args
        .first()
        .and_then(|a| a.as_i64())
        .and_then(|v| TypeId::try_from(v).ok())
        .filter(|&tid| tid > 0 && ctx.sde.types.contains_key(&tid))
    else {
        return Err(BridgeRpcError::user_error("InvalidShipTypeID"));
    };
    let req_mastery_level = args.get(1).and_then(|a| a.as_i64()).unwrap_or(1).clamp(1, 5) as u8;
    let (_, req_skills) = ship_mastery_tier_requirements(ctx, ship_type_id, req_mastery_level);
    let mastery_level = derive_ship_mastery_level(ctx, char_id, ship_type_id);
    let skills_for_tier = req_skills.into_iter().map(|(sk, lvl)| (PyRep::Integer(sk as i64), PyRep::Integer(lvl as i64))).collect();
    Ok(PyRep::keyval([
        ("shipTypeID", PyRep::Integer(ship_type_id as i64)),
        ("masteryLevel", PyRep::Integer(mastery_level as i64)),
        ("requestedMasteryLevel", PyRep::Integer(req_mastery_level as i64)),
        ("requiredSkills", PyRep::Dict(skills_for_tier)),
    ]))
}

fn handle_get_item_kill_count_player(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, _char_id) = ServerContext::require_character(session)?;
    let ship_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or(session.ship_id)
        .unwrap_or(0);
    let kills = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&ship_id)
            .and_then(|i| i.dynamic_attributes.get(&9998).copied())
            .map(|v| v as i64)
            .or_else(|| {
                snap.item_custom_names
                    .get(&(-8_900_000 - ship_id))
                    .and_then(|s| s.parse::<i64>().ok())
            })
            .unwrap_or(0)
    });
    Ok(PyRep::Integer(kills))
}

fn handle_set_ship_kill_counter(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or(session.ship_id)
        .unwrap_or(0);
    if !session.has_gm_role() {
        return Err(BridgeRpcError::insufficient_role_with_code(
            "GMRoleRequired",
            eve_machonet::service_roles::ROLE_GM_MASK,
            session.role,
            "SetShipKillCounter",
            "SetShipKillCounter requires GM role",
        ));
    }
    let kills = crate::router::RpcArgs::positional(args)
        .opt_i64(1, "kills")?
        .unwrap_or(1)
        .max(0);
    ctx.db.try_with_mut_snapshot(|snap| {
        let Some(it) = snap.items.get_mut(&ship_id) else {
            return Err(BridgeRpcError {
                code: "ItemNotFound".into(),
                message: format!("Ship {ship_id} not found"),
                client_error: None,
            });
        };
        if it.owner_id != char_id {
            return Err(BridgeRpcError {
                code: "ShipOwnershipViolation".into(),
                message: format!("Ship {ship_id} is not owned by character {char_id}"),
                client_error: None,
            });
        }
        it.dynamic_attributes.insert(9998, kills as f64);
        Ok(PyRep::Integer(kills))
    })
}

fn handle_get_damaged_modules_and_repair_cost(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_id = args
        .first()
        .and_then(|a| a.as_i64())
        .or(session.ship_id)
        .unwrap_or(0);
    let fit_dmg: f64 = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .map(|f| f.modules.values().map(|m| m.damage_hp).sum())
        .unwrap_or(0.0);
    let dyn_dmg: f64 = ctx.db.with_snapshot(|snap| {
        snap.items
            .get(&ship_id)
            .into_iter()
            .chain(
                snap.items
                    .items_in_location(ship_id)
                    .filter(|i| i.item_id != ship_id),
            )
            .filter(|i| i.owner_id == char_id)
            .map(|i| {
                if ctx.sde.get_type_category(i.type_id) == Some(eve_sde::classification::cat_ids::SHIP) {
                    let unified = crate::sp6_lifecycle::read_unified_ship_damage_state(
                        ctx, snap, i.item_id, i.type_id, None,
                    );
                    unified.hull_damage + unified.armor_damage
                } else {
                    i.dynamic_attributes.get(&attr_ids::DAMAGE).copied().unwrap_or(0.0)
                        + i.dynamic_attributes.get(&attr_ids::ARMOR_DAMAGE).copied().unwrap_or(0.0)
                }
            })
            .sum()
    });
    let total_hp = fit_dmg + dyn_dmg;
    let cost_isk = (total_hp * 500.0).round();
    Ok(PyRep::keyval([
        ("shipID", PyRep::Integer(ship_id)),
        ("totalDamagedHP", PyRep::Real(total_hp)),
        ("repairCostISK", PyRep::Real(cost_isk)),
    ]))
}

fn handle_get_ship_fitting_info(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_type_id = kwargs
        .get("shipTypeID")
        .and_then(|v| v.as_i64())
        .or_else(|| args.first().and_then(|a| a.as_i64()))
        .unwrap_or(587) as TypeId;
    let skills = ctx.character_skill_levels(char_id);
    let mut sim = eve_dogma::ShipFittingEngine::from_sde(0, ship_type_id, &ctx.sde)
        .with_character_skills(skills);
    if let Some(PyRep::List(list) | PyRep::Tuple(list)) =
        kwargs.get("fitData").or_else(|| args.get(1))
    {
        for (idx, el) in list.iter().enumerate() {
            if let PyRep::Tuple(seq) | PyRep::List(seq) = el {
                if let (Some(tid), Some(flg)) = (
                    seq.first().and_then(|v| v.as_i64()),
                    seq.get(1).and_then(|v| v.as_i64()),
                ) {
                    let _ = sim.fit_and_online_module(
                        (idx as i64) + 1,
                        tid as TypeId,
                        flg as u16,
                        &ctx.sde,
                    );
                }
            }
        }
    }
    let eval_ctx = sim.evaluated_context(&ctx.sde);
    let cpu_load = eval_ctx.ship.get_attribute(attr_ids::CPU_LOAD, &ctx.sde);
    let cpu_out = eval_ctx.ship.get_attribute(attr_ids::CPU_OUTPUT, &ctx.sde);
    let pwg_load = eval_ctx.ship.get_attribute(attr_ids::POWER_LOAD, &ctx.sde);
    let pwg_out = eval_ctx.ship.get_attribute(attr_ids::POWER_OUTPUT, &ctx.sde);
    Ok(PyRep::Tuple(vec![
        PyRep::Real(cpu_load),
        PyRep::Real(cpu_out),
        PyRep::Real(pwg_load),
        PyRep::Real(pwg_out),
    ]))
}

async fn handle_trash_items(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let mut item_ids: Vec<i64> = match args.first() {
        Some(PyRep::List(list) | PyRep::Tuple(list)) => {
            list.iter().filter_map(|v| v.as_i64()).collect()
        }
        Some(PyRep::Integer(id)) => vec![*id],
        _ => Vec::new(),
    };
    let mut seen_ids = std::collections::HashSet::with_capacity(item_ids.len());
    item_ids.retain(|id| seen_ids.insert(*id));
    if item_ids.is_empty() {
        return Err(BridgeRpcError {
            code: "DeleteFailed".into(),
            message: "TrashItems requires at least one itemID".into(),
            client_error: None,
        });
    }
    let expected_station = args.get(1).and_then(|a| a.as_i64()).filter(|&st| st > 0);
    let sess_dock = session
        .station_id
        .or(session.structure_id)
        .filter(|&id| id > 0);
    let now_unix = ctx.now_unix();

    let (trashed, balls_to_remove) = ctx.db.try_with_mut_snapshot(|snap| {
        let (active_ship_id, char_dock, char_sys) = snap
            .characters
            .get(&char_id)
            .map(|c| {
                (
                    c.active_ship_id,
                    c.station_id.or(c.structure_id).filter(|&id| id > 0),
                    c.solar_system_id as i64,
                )
            })
            .unwrap_or((0, None, 0));
        let current_dock = match (sess_dock, char_dock) {
            (Some(_), Some(cd)) => Some(cd),
            (Some(_), None) => None,
            (None, Some(cd)) => {
                if session.solar_system_id.is_some() {
                    None
                } else {
                    Some(cd)
                }
            }
            (None, None) => bound_entry
                .map(|b| b.object_id)
                .filter(|&id| {
                    eve_sde::classification::is_station_id(&ctx.sde, id)
                        || eve_sde::classification::is_structure_id(id)
                        || snap.structures.contains_key(&id)
                }),
        };
        let current_sys = if char_sys > 0 { char_sys } else { session.solar_system_id.map(|s| s as i64).unwrap_or(0) };
        let mut trashed: Vec<eve_db::InventoryItemRecord> = Vec::with_capacity(item_ids.len());
        for &item_id in &item_ids {
            let Some(item) = snap.items.get(&item_id) else {
                return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Item {item_id} not found"), client_error: None });
            };
            if crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_any_sys_in_snap(snap, item_id) {
                let msg = format!("Cannot trash dungeon object {item_id}");
                return Err(BridgeRpcError::with_client_error("DeleteFailed", msg.clone(), eve_proto::ClientError::CustomInfo(msg)));
            }
            if item.owner_id != char_id {
                return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Item {item_id} is not owned by character {char_id}"), client_error: None });
            }
            if item_id == active_ship_id || snap.is_character_boarded_or_saved_ship(char_id, session.ship_id, item_id) {
                return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Cannot trash active ship {item_id}"), client_error: None });
            }
            if eve_sde::classification::is_solar_system_id(&ctx.sde, item.location_id)
                && ctx.sde.types.get(&item.type_id).is_some_and(|t| matches!(t.category_id, 6 | 65))
            {
                return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Cannot trash in-space ship or structure {item_id}"), client_error: None });
            }
            let is_fitted = matches!(item.flag as u16, 11..=34 | 87 | 92..=94 | 125..=132 | 158 | 164..=171);
            if is_fitted {
                return Err(BridgeRpcError { code: "CannotTrashFittedItem".into(), message: format!("Cannot trash fitted item {item_id}"), client_error: None });
            }
            if item.flag == InventoryFlag::Locked || snap.is_item_in_alsc_lock(item_id) || snap.is_item_or_ancestor_locked_or_impounded(item_id) {
                return Err(BridgeRpcError { code: "ItemLocked".into(), message: format!("Item {item_id} is locked by an active contract, industry job, or container"), client_error: None });
            }
            if fitting_containers_ships::container_has_active_audit_log_snap(snap, item_id, now_unix) {
                return Err(BridgeRpcError { code: "ContainerHasActiveAuditLog".into(), message: format!("Container {item_id} has audit log entries younger than 3 weeks and cannot be trashed"), client_error: None });
            }
            if item.flag as u16 == 36 {
                return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Cannot trash item {item_id} in Asset Safety"), client_error: None });
            }
            if let Some(st_id) = expected_station {
                let in_station = item.location_id == st_id || snap.items.get(&item.location_id).is_some_and(|parent| parent.location_id == st_id);
                if current_dock != Some(st_id) || !in_station {
                    return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Item {item_id} is located at {}, not accessible station {st_id}", item.location_id), client_error: None });
                }
            } else if let Some(dock_id) = current_dock {
                let active_ship_at_dock = active_ship_id > 0 && snap.items.get(&active_ship_id).is_some_and(|s| s.location_id == dock_id);
                let in_accessible_hangar = item.location_id == dock_id
                    || (active_ship_at_dock && item.location_id == active_ship_id)
                    || snap.items.get(&item.location_id).is_some_and(|parent| {
                        parent.location_id == dock_id || (active_ship_at_dock && parent.location_id == active_ship_id)
                    });
                if !in_accessible_hangar {
                    return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Item {item_id} at {} is not in an accessible hangar at {dock_id}", item.location_id), client_error: None });
                }
            } else {
                let active_ship_in_sys = active_ship_id > 0 && snap.items.get(&active_ship_id).is_some_and(|s| s.location_id == current_sys);
                let in_active_ship = active_ship_in_sys
                    && (item.location_id == active_ship_id || snap.items.get(&item.location_id).is_some_and(|parent| parent.location_id == active_ship_id));
                let space_entity_id = if current_sys > 0 && item.location_id == current_sys {
                    Some(item_id)
                } else if current_sys > 0 && snap.items.get(&item.location_id).is_some_and(|parent| parent.location_id == current_sys) {
                    Some(item.location_id)
                } else {
                    None
                };
                let in_nearby_space = if let Some(ent_id) = space_entity_id {
                    let sys_u32 = current_sys as u32;
                    let ship_pos = ctx
                        .systems
                        .get_ball_position_sync(sys_u32, active_ship_id)
                        .or_else(|| {
                            snap.item_positions
                                .get(&active_ship_id)
                                .copied()
                                .map(glam::DVec3::from)
                        });
                    let ent_pos = ctx
                        .systems
                        .get_ball_position_sync(sys_u32, ent_id)
                        .or_else(|| {
                            snap.item_positions
                                .get(&ent_id)
                                .copied()
                                .map(glam::DVec3::from)
                        });
                    let ship_radius = snap
                        .items
                        .get(&active_ship_id)
                        .and_then(|i| ctx.sde.types.get(&i.type_id))
                        .map(|t| t.radius.max(0.0))
                        .unwrap_or(0.0);
                    let ent_radius = snap
                        .items
                        .get(&ent_id)
                        .and_then(|i| ctx.sde.types.get(&i.type_id))
                        .map(|t| t.radius.max(0.0))
                        .unwrap_or(0.0);
                    match (ship_pos, ent_pos) {
                        (Some(sp), Some(ep)) => {
                            (sp.distance(ep) - ship_radius - ent_radius).max(0.0) <= 2_500.0
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                if !in_active_ship && !in_nearby_space {
                    return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Item {item_id} at {} is not accessible while undocked in system {current_sys}", item.location_id), client_error: None });
                }
            }
            if snap.items.ids_in_location(item_id).next().is_some() {
                return Err(BridgeRpcError { code: "DeleteFailed".into(), message: format!("Cannot trash non-empty container or fitted ship {item_id}"), client_error: None });
            }
            trashed.push(item.clone());
        }
        let mut balls_to_remove: Vec<(u32, i64)> = Vec::new();
        let mut removed_items: Vec<eve_db::InventoryItemRecord> = Vec::with_capacity(trashed.len());
        for old_item in &trashed {
            let item_id = old_item.item_id;
            let old_location_id = old_item.location_id;
            let Some(removed) = snap.items.remove(&item_id) else {
                continue;
            };
            snap.item_custom_names.remove(&item_id);
            snap.item_positions.remove(&item_id);
            snap.sp6_lifecycle.space_object_meta.remove(&item_id);
            if eve_sde::classification::is_solar_system_id(&ctx.sde, old_location_id) {
                balls_to_remove.push((old_location_id as u32, item_id));
            }
            removed_items.push(removed);
        }
        for old_item in &removed_items {
            let old_location_id = old_item.location_id;
            let is_empty_jetcan = snap
                .items
                .get(&old_location_id)
                .is_some_and(|p| {
                    p.type_id == 23
                        && eve_sde::classification::is_solar_system_id(&ctx.sde, p.location_id)
                })
                && !crate::services::pve_dungeon_runtime_hooks::is_owned_dungeon_object_any_sys_in_snap(
                    snap,
                    old_location_id,
                )
                && snap.items.ids_in_location(old_location_id).next().is_none();
            if is_empty_jetcan {
                if let Some(jetcan) = snap.items.remove(&old_location_id) {
                    snap.item_custom_names.remove(&old_location_id);
                    snap.item_positions.remove(&old_location_id);
                    snap.sp6_lifecycle.space_object_meta.remove(&old_location_id);
                    balls_to_remove.push((jetcan.location_id as u32, old_location_id));
                }
            }
        }
        Ok((removed_items, balls_to_remove))
    })?;

    for (sys_id, ball_id) in balls_to_remove {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            handle.try_remove_ball(ball_id);
        }
    }
    for old_item in &trashed {
        if old_item.location_id > 0 {
            crate::services::pve_dungeon_runtime::on_dungeon_container_cargo_changed(
                ctx,
                char_id,
                session.solar_system_id,
                old_item.location_id,
                0,
                old_item.type_id,
                i64::try_from(old_item.quantity).unwrap_or(i64::MAX).max(1),
            )
            .await;
        }
        ctx.invalidate_ship_fitting(old_item.item_id);
    }
    // Client `TrashInvItems` expects an empty list on full success and error dialog keys only for failures.
    Ok(PyRep::List(Vec::new()))
}

fn handle_get_dirt_timestamp(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    ServerContext::require_character(session)?;
    let Some(ship_id) = args
        .first()
        .and_then(|a| a.as_i64())
        .or(session.ship_id)
    else {
        return Err(BridgeRpcError {
            code: "InvalidArguments".into(),
            message: "ship.GetDirtTimestamp expects (itemID,)".into(),
            client_error: None,
        });
    };
    let ts = ctx.db.with_snapshot(|snap| {
        snap.items.get(&ship_id).and_then(|item| {
            item.dynamic_attributes
                .get(&1969)
                .copied()
                .map(|v| v as i64)
        })
    });
    match ts {
        Some(t) => Ok(PyRep::Integer(t)),
        None => {
            let exists = ctx.db.with_snapshot(|snap| snap.items.contains_key(&ship_id));
            if exists {
                Ok(PyRep::Integer(ctx.now_blueos_filetime_ticks()))
            } else {
                Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("ship {ship_id} not found"),
                    client_error: None,
                })
            }
        }
    }
}

fn handle_reset_dirt_timestamp(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let Some(ship_id) = args
        .first()
        .and_then(|a| a.as_i64())
        .or(session.ship_id)
    else {
        return Err(BridgeRpcError {
            code: "InvalidArguments".into(),
            message: "ship.ResetDirtTimestamp expects (itemID,)".into(),
            client_error: None,
        });
    };
    let now = ctx.now_blueos_filetime_ticks();
    let ts_i64 = (now as f64) as i64;
    ctx.db.try_with_mut_snapshot(|snap| {
        let Some(item) = snap.items.get_mut(&ship_id) else {
            return Err(BridgeRpcError {
                code: "ItemNotFound".into(),
                message: format!("ship {ship_id} not found"),
                client_error: None,
            });
        };
        if item.owner_id != char_id {
            return Err(BridgeRpcError {
                code: "ShipOwnershipViolation".into(),
                message: format!("Ship {ship_id} is not owned by character {char_id}"),
                client_error: None,
            });
        }
        item.dynamic_attributes.insert(1969, ts_i64 as f64);
        item.version += 1;
        Ok(PyRep::Integer(ts_i64))
    })
}

/// Thin RPC dispatcher for ship boarding/ejection, container launch, corvette spawn,
/// mastery/certificates, killmarks, repair quotes, fitting simulation, trash, and dirt (`CMB-66`).
pub(crate) async fn handle_ships_mastery_and_fitting_ext(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    Box::pin(async move {
        match (service, method) {
            ("ship", "Eject") | ("ship", "LeaveShip") => {
                Some(handle_ship_eject_or_leave(ctx, session, method, args, kwargs).await)
            }
            ("ship", "BoardStoredShip") => {
                Some(handle_board_stored_ship(ctx, session, args, kwargs).await)
            }
            ("ship", "Board") => Some(handle_ship_board(ctx, session, args).await),
            ("ship", "StoreVessel")
            | ("ship", "Scoop")
            | ("ship", "ScoopToSMA")
            | ("ship", "ScoopToFleetHangar")
            | ("ship", "ScoopToInfrastructureHold")
            | ("ship", "ScoopToMobileDepotHold") => {
                Some(handle_ship_scoop_and_store(ctx, session, method, args, kwargs).await)
            }
            ("ship", "GetShipConfiguration")
            | ("ship", "ConfigureShip")
            | ("ship", "SetShipPassword") => {
                Some(handle_ship_configuration(ctx, session, method, args))
            }
            ("eject", "LaunchShipOrContainerFromWreckOrContainer")
            | ("ship", "LaunchFromContainer") => {
                Some(handle_launch_from_container(ctx, session, args, kwargs).await)
            }
            ("dogmaIM", "CreateNewbieShip") => {
                Some(handle_dogma_create_newbie_ship(ctx, session, args).await)
            }
            ("dogmaIM", "GetRequiredSkillLevels") => {
                Some(handle_get_required_skill_levels(ctx, session, args))
            }
            ("dogmaIM", "GetMyCertificates") => Some(handle_get_my_certificates(ctx, session)),
            ("dogmaIM", "GetCurrCharMasteryLevel") | ("ship", "GetCurrCharMasteryLevel") => {
                Some(handle_get_curr_char_mastery_level(ctx, session, args))
            }
            ("dogmaIM", "GetCertificatesForShipByMasteryLevel") => {
                Some(handle_get_certificates_for_ship_by_mastery_level(ctx, session, args))
            }
            ("dogmaIM", "GetSkillsRequiredForMasteryLevel")
            | ("ship", "GetSkillsRequiredForMasteryLevel") => {
                Some(handle_get_skills_required_for_mastery_level(ctx, session, args))
            }
            ("shipKillCounter", "GetItemKillCountPlayer") => {
                Some(handle_get_item_kill_count_player(ctx, session, args))
            }
            ("shipKillCounter", "SetShipKillCounter") => {
                Some(handle_set_ship_kill_counter(ctx, session, args))
            }
            ("repairSvc", "GetDamagedModulesAndRepairCost") => {
                Some(handle_get_damaged_modules_and_repair_cost(ctx, session, args))
            }
            ("ship", "FitShips") => {
                crate::services::fitting_saved_apply::handle_fit_ships(ctx, session, args, kwargs)
                    .await
            }
            ("ship", "GetShipFittingInfo") => {
                Some(handle_get_ship_fitting_info(ctx, session, args, kwargs))
            }
            ("invbroker", "TrashItems") => {
                Some(handle_trash_items(ctx, session, bound_entry, args).await)
            }
            ("ship", "GetDirtTimestamp") => Some(handle_get_dirt_timestamp(ctx, session, args)),
            ("ship", "ResetDirtTimestamp") => {
                Some(handle_reset_dirt_timestamp(ctx, session, args))
            }
            ("ship", "SafeLogoff") => {
                Some(crate::sp6_lifecycle::handle_safe_logoff(ctx, session).await)
            }
            ("ship", "AbortSafeLogoff") => {
                Some(crate::sp6_lifecycle::handle_abort_safe_logoff(
                    ctx,
                    session,
                    "SAFE_LOGOFF_ABORT_GENERIC",
                ))
            }
            _ => None,
        }
    })
    .await
}

async fn handle_board_stored_ship(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    board_stored_ship(ctx, session, args, kwargs).await
}

async fn handle_ship_scoop_and_store(
    ctx: &ServerContext,
    session: &mut SessionState,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    fitting_ship_bays::ship_scoop_and_store(ctx, session, method, args, kwargs).await
}

fn handle_ship_configuration(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    ship_configuration(ctx, session, method, args)
}

fn handle_get_my_certificates(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    get_my_certificates_pyrep(ctx, session)
}

/// Builds the unmanned [`eve_destiny::SlimItemMeta`] (`char_id = None`) for a ship vacated via
/// `ship.Eject` or ship-to-ship `ship.Board`.
fn build_vacated_ship_slim_meta(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
) -> eve_destiny::SlimItemMeta {
    let existing = sys.view().slim_meta(ship_id).cloned();
    let ship_tid = ctx
        .db
        .with_snapshot(|s| s.items.get(&ship_id).map(|i| i.type_id))
        .unwrap_or(587);
    let mut meta = match existing {
        Some(m) if m.owner_id > 1 => m,
        _ => ctx.build_ship_slim_meta(char_id, ship_tid),
    };
    meta.char_id = None;
    meta.is_cloaked = false;
    meta
}

/// Builds the [`eve_destiny::Ball`] and [`eve_destiny::CombatState`] for an in-space ejected
/// Capsule (`type_id = 670`) from Dogma/SDE attributes (or `250/200/220` capsule HP when synthetic
/// test SDE lacks type `670`).
fn build_ejected_capsule_ball_and_combat_state(
    ctx: &ServerContext,
    char_id: i64,
    capsule_id: i64,
    pod_pos: DVec3,
) -> (eve_destiny::Ball, eve_destiny::CombatState) {
    let pod_sde = ctx.sde.types.get(&670);
    let max_velocity = pod_sde
        .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::MAX_VELOCITY).copied())
        .filter(|&v| v > 0.0)
        .unwrap_or(350.0);
    let inertia = pod_sde
        .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::AGILITY).copied())
        .filter(|&v| v > 0.0)
        .unwrap_or(1.0);
    let mass = pod_sde
        .map(|t| t.mass)
        .filter(|&v| v > 0.0)
        .unwrap_or(16_000.0);
    let radius = pod_sde
        .map(|t| t.radius.max(15.0))
        .unwrap_or(22.0);
    let combat_state = if pod_sde.is_some() {
        ctx.build_ship_combat_state(char_id, capsule_id, 670)
    } else {
        let mut cs = eve_destiny::CombatState {
            shield_hp: 250.0,
            max_shield_hp: 250.0,
            armor_hp: 200.0,
            max_armor_hp: 200.0,
            structure_hp: 220.0,
            max_structure_hp: 220.0,
            capacitor: 100.0,
            max_capacitor: 100.0,
            signature_radius: 25.0,
            base_signature_radius: Some(25.0),
            base_max_velocity: Some(max_velocity),
            base_mass: Some(mass),
            base_inertia: Some(inertia),
            base_max_shield_hp: Some(250.0),
            base_max_armor_hp: Some(200.0),
            base_max_structure_hp: Some(220.0),
            base_max_capacitor: Some(100.0),
            ..eve_destiny::CombatState::default()
        };
        crate::sp6_lifecycle::apply_persisted_hp_to_combat_state(ctx, capsule_id, &mut cs);
        cs
    };
    let ball = eve_destiny::Ball {
        id: capsule_id,
        type_id: 670,
        position: pod_pos,
        velocity: DVec3::ZERO,
        max_velocity: combat_state.base_max_velocity.unwrap_or(max_velocity),
        inertia: combat_state.base_inertia.unwrap_or(inertia),
        mass: combat_state.base_mass.unwrap_or(mass),
        radius,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    (ball, combat_state)
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext, session: &'a mut SessionState, bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str, method: &'a str, args: &'a [PyRep], kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_ships_mastery_and_fitting_ext(
        ctx, session, bound_entry, service, method, args, kwargs,
    ))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("ship", "Eject", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "LeaveShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "BoardStoredShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "Board", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "StoreVessel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "Scoop", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "ScoopToSMA", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "ScoopToFleetHangar", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "ScoopToInfrastructureHold", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "ScoopToMobileDepotHold", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "GetShipConfiguration", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "ConfigureShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "SetShipPassword", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("eject", "LaunchShipOrContainerFromWreckOrContainer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "LaunchFromContainer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "CreateNewbieShip", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetRequiredSkillLevels", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetMyCertificates", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetCurrCharMasteryLevel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "GetCurrCharMasteryLevel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetCertificatesForShipByMasteryLevel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("dogmaIM", "GetSkillsRequiredForMasteryLevel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "GetSkillsRequiredForMasteryLevel", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("shipKillCounter", "GetItemKillCountPlayer", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("shipKillCounter", "SetShipKillCounter", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("repairSvc", "GetDamagedModulesAndRepairCost", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "FitShips", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "GetShipFittingInfo", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "TrashItems", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "GetDirtTimestamp", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "ResetDirtTimestamp", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "SafeLogoff", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("ship", "AbortSafeLogoff", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "fitting_ships_mastery_tests.rs"]
mod fitting_ships_mastery_tests;
#[cfg(test)]
#[path = "fitting_ships_mastery_edges2_tests.rs"]
mod fitting_ships_mastery_edges2_tests;

