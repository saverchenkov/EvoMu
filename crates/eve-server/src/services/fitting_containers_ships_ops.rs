//! `fitting_containers_ships_ops` — Extracted inventory broker, item locking,
//! encoded item decoding, and validated charge-unloading handlers (`#394`).

#![forbid(unsafe_code)]

use super::*;

pub(crate) use eve_db::{
    AlscLogEntryRecord as AlscLogEntry, ContainerConfigRecord as ContainerConfig,
    ShipAccessConfigRecord as ShipAccessConfig,
};
#[cfg(test)]
pub(crate) use eve_db::MAX_ALSC_LOGS_PER_CONTAINER;

#[inline]
pub(crate) fn map_kv_err(err: String) -> BridgeRpcError {
    <BridgeRpcError as eve_db::FromWalError>::from_wal_error(err)
}

#[inline]
pub(crate) fn container_password_snap(
    snap: &eve_db::WorldStateSnapshot,
    container_id: i64,
    which: i64,
) -> Option<String> {
    let sub_key = if which == 2 { "2" } else { "1" };
    snap.kv(eve_db::Ns::ContainerPassword)
        .get::<String>(container_id, sub_key)
        .filter(|s| !s.is_empty())
}

pub(crate) fn set_container_password_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    container_id: i64,
    which: i64,
    password: &str,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    let sub_key = if which == 2 { "2" } else { "1" };
    if password.is_empty() {
        snap.kv_mut(eve_db::Ns::ContainerPassword)
            .remove(container_id, sub_key);
        Ok(())
    } else {
        snap.kv_mut(eve_db::Ns::ContainerPassword)
            .set_with_unix(container_id, sub_key, &password, now_unix)
            .map_err(map_kv_err)
    }
}

#[inline]
pub(crate) fn container_config_snap(
    snap: &eve_db::WorldStateSnapshot,
    container_id: i64,
) -> ContainerConfig {
    snap.kv(eve_db::Ns::ContainerConfig)
        .get::<ContainerConfig>(container_id, "")
        .unwrap_or_default()
}

pub(crate) fn set_container_config_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    container_id: i64,
    cfg: &ContainerConfig,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    snap.kv_mut(eve_db::Ns::ContainerConfig)
        .set_with_unix(container_id, "", cfg, now_unix)
        .map_err(map_kv_err)
}

#[inline]
pub(crate) fn is_container_unlocked_snap(
    snap: &eve_db::WorldStateSnapshot,
    target_id: i64,
    char_id: i64,
) -> bool {
    snap.kv(eve_db::Ns::ContainerUnlockedChar)
        .get::<bool>(target_id, &char_id.to_string())
        .unwrap_or(false)
}

pub(crate) fn set_container_unlocked_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    target_id: i64,
    char_id: i64,
    unlocked: bool,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    let sub_key = char_id.to_string();
    if unlocked {
        snap.kv_mut(eve_db::Ns::ContainerUnlockedChar)
            .set_with_unix(target_id, sub_key, &true, now_unix)
            .map_err(map_kv_err)
    } else {
        snap.kv_mut(eve_db::Ns::ContainerUnlockedChar)
            .remove(target_id, &sub_key);
        Ok(())
    }
}

pub(crate) fn clear_container_unlocks_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    target_id: i64,
) -> usize {
    snap.kv_mut(eve_db::Ns::ContainerUnlockedChar)
        .clear_entity(target_id)
}

pub(crate) fn set_alsc_item_locked_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    item_id: i64,
    locked: bool,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if locked {
        snap.kv_mut(eve_db::Ns::AlscLockedItem)
            .set_with_unix(item_id, "", &true, now_unix)
            .map_err(map_kv_err)
    } else {
        snap.kv_mut(eve_db::Ns::AlscLockedItem)
            .remove(item_id, "");
        Ok(())
    }
}

#[inline]
pub(crate) fn container_alsc_logs_snap(
    snap: &eve_db::WorldStateSnapshot,
    container_id: i64,
) -> Vec<AlscLogEntry> {
    snap.kv(eve_db::Ns::ContainerAlscLogs)
        .get::<Vec<AlscLogEntry>>(container_id, "")
        .unwrap_or_default()
}

pub(crate) fn append_alsc_log_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    container_id: i64,
    entry: AlscLogEntry,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    eve_db::push_alsc_log_in_kv(snap, container_id, entry, now_unix).map_err(map_kv_err)
}

#[inline]
pub(crate) fn ship_access_config_snap(
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> ShipAccessConfig {
    snap.kv(eve_db::Ns::ShipAccessConfig)
        .get::<ShipAccessConfig>(ship_id, "")
        .unwrap_or_default()
}

#[inline]
pub(crate) fn ship_password_snap(
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> Option<String> {
    ship_access_config_snap(snap, ship_id)
        .password
        .filter(|s| !s.is_empty())
}

pub(crate) fn set_ship_access_config_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    ship_id: i64,
    cfg: &ShipAccessConfig,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    snap.kv_mut(eve_db::Ns::ShipAccessConfig)
        .set_with_unix(ship_id, "", cfg, now_unix)
        .map_err(map_kv_err)
}

#[inline]
pub(crate) fn custom_item_flag_snap(
    snap: &eve_db::WorldStateSnapshot,
    item_id: i64,
) -> Option<u16> {
    snap.kv(eve_db::Ns::CustomItemFlag).get::<u16>(item_id, "")
}

pub(crate) fn set_custom_item_flag_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    item_id: i64,
    flag_u16: Option<u16>,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if let Some(f) = flag_u16 {
        snap.kv_mut(eve_db::Ns::CustomItemFlag)
            .set_with_unix(item_id, "", &f, now_unix)
            .map_err(map_kv_err)
    } else {
        snap.kv_mut(eve_db::Ns::CustomItemFlag).remove(item_id, "");
        Ok(())
    }
}

pub(crate) fn apply_add_move_kv_side_effects_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    pending_alsc_take: Option<&(i64, AlscLogEntry)>,
    item_ids: &[i64],
    flag_opt: Option<u16>,
    now_unix: u64,
) -> Result<(), BridgeRpcError> {
    if let Some((cid, entry)) = pending_alsc_take {
        append_alsc_log_snap(snap, *cid, entry.clone(), now_unix)?;
    }
    for &id in item_ids {
        if flag_opt.is_some() || custom_item_flag_snap(snap, id).is_some() {
            set_custom_item_flag_snap(snap, id, flag_opt, now_unix)?;
        }
    }
    Ok(())
}

fn validate_clear_charges_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
    char_skills: &std::collections::HashMap<u32, u8>,
) -> Result<(Vec<i64>, Vec<i64>), BridgeRpcError> {
    let Some(ship) = snap.items.get(&ship_id) else {
        return Err(BridgeRpcError {
            code: "ShipNotFound".into(),
            message: format!("Ship {ship_id} not found"),
            client_error: None,
        });
    };
    let ship_cat = ctx.sde.types.get(&ship.type_id).map(|t| t.category_id).unwrap_or(0);
    if ship.owner_id != char_id || ship_cat != 6 {
        return Err(BridgeRpcError {
            code: "InvalidFittingTarget".into(),
            message: format!("Target {ship_id} is not a ship owned by character {char_id}"),
            client_error: None,
        });
    }
    let charges: Vec<(i64, InventoryFlag, f64, i32, bool)> = snap
        .items
        .items_in_location(ship_id)
        .filter(|it| {
            it.owner_id == char_id
                && matches!(it.flag as u16, 11..=34)
                && ctx.sde.types.get(&it.type_id).is_some_and(|t| t.category_id == 8)
        })
        .map(|it| {
            let vol = ctx.sde.types.get(&it.type_id).map(|t| t.volume).unwrap_or(0.0);
            let locked = it.flag == InventoryFlag::Locked
                || snap.is_item_or_ancestor_locked_or_impounded(it.item_id)
                || snap.is_item_in_alsc_lock(it.item_id);
            (it.item_id, it.flag, vol, it.quantity.max(0), locked)
        })
        .collect();
    if ship.flag == InventoryFlag::Locked
        || snap.is_item_or_ancestor_locked_or_impounded(ship_id)
        || charges.iter().any(|&(_, _, _, _, locked)| locked)
    {
        return Err(BridgeRpcError {
            code: "ItemLocked".into(),
            message: format!("Ship {ship_id} is locked"),
            client_error: None,
        });
    }

    let occupied_flags: std::collections::HashSet<InventoryFlag> =
        charges.iter().map(|&(_, flg, _, _, _)| flg).collect();

    let mod_ids: Vec<i64> = snap
        .items
        .items_in_location(ship_id)
        .filter(|it| {
            occupied_flags.contains(&it.flag)
                && ctx.sde.types.get(&it.type_id).is_none_or(|t| t.category_id != 8)
        })
        .map(|it| it.item_id)
        .collect();

    for &mid in &mod_ids {
        if snap.module_active_states.contains(&mid) {
            return Err(BridgeRpcError {
                code: "ModuleIsActive".into(),
                message: format!("Cannot unload charges while module {mid} is active"),
                client_error: None,
            });
        }
    }

    let mut engine = eve_dogma::ShipFittingEngine::from_sde(ship_id, ship.type_id, &ctx.sde)
        .with_character_skills(char_skills.clone());
    for it in snap.items.items_in_location(ship_id) {
        if matches!(it.flag as u16, 11..=34 | 92..=94 | 125..=132)
            && ctx.sde.types.get(&it.type_id).is_none_or(|t| t.category_id != 8)
        {
            let online = snap.module_online_states.get(&it.item_id).copied().unwrap_or(true);
            let _ = engine.fit_module_with_state(it.item_id, it.type_id, it.flag as u16, online, &ctx.sde);
        }
    }
    let eval_ctx = engine.evaluated_context(&ctx.sde);
    let cargo_cap = eval_ctx
        .ship
        .get_attribute(eve_sde::attr_ids::CAPACITY, &ctx.sde)
        .max(0.0);
    let existing_cargo_vol: f64 = snap
        .items
        .items_in_location_with_flag(ship_id, InventoryFlag::Cargo)
        .map(|i| {
            ctx.sde.types.get(&i.type_id).map(|t| t.volume).unwrap_or(0.0)
                * (i.quantity.max(0) as f64)
        })
        .sum();
    let incoming_vol: f64 = charges
        .iter()
        .map(|&(_, _, vol, qty, _)| vol * (qty as f64))
        .sum();
    if incoming_vol > 0.0 && existing_cargo_vol + incoming_vol > cargo_cap + 1e-4 {
        return Err(BridgeRpcError {
            code: "CapacityExceeded".into(),
            message: format!(
                "Ship cargo capacity {cargo_cap} m³ exceeded: total {:.1} m³",
                existing_cargo_vol + incoming_vol
            ),
            client_error: None,
        });
    }

    let c_ids: Vec<i64> = charges.into_iter().map(|(id, _, _, _, _)| id).collect();
    Ok((c_ids, mod_ids))
}

pub(crate) async fn handle_clear_charges(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_id = args
        .first()
        .and_then(|a| a.as_i64())
        .filter(|&id| id > 0)
        .or_else(|| bound_entry.map(|b| b.object_id).filter(|&id| id > 0))
        .or(session.ship_id)
        .unwrap_or(0);
    if ship_id <= 0 {
        return Err(BridgeRpcError {
            code: "InvalidFittingTarget".into(),
            message: "ClearCharges requires a valid shipID".into(),
            client_error: None,
        });
    }

    let char_skills = ctx.character_skill_levels(char_id);
    let (pre_charge_ids, mod_ids_in_charge_slots) = ctx
        .db
        .with_snapshot(|snap| validate_clear_charges_in_snap(ctx, snap, char_id, ship_id, &char_skills))?;
    if pre_charge_ids.is_empty() && mod_ids_in_charge_slots.is_empty() {
        return Ok(PyRep::None);
    }

    if let Some(sys_id) = session.solar_system_id {
        // Cold solar systems hold no active in-space module cycles; avoid waking them for docked ClearCharges.
        if let Some(sys) = ctx.systems.get_handle(sys_id) {
            for &mid in &mod_ids_in_charge_slots {
                if sys.has_active_module_cycle_sync(ship_id, mid) {
                    return Err(BridgeRpcError {
                        code: "ModuleIsActive".into(),
                        message: format!("Cannot unload charges while module {mid} is active"),
                        client_error: None,
                    });
                }
            }
        }
    }

    ctx.db.try_with_mut_snapshot(|snap| -> Result<(), BridgeRpcError> {
        let (charge_ids, mod_ids) =
            validate_clear_charges_in_snap(ctx, snap, char_id, ship_id, &char_skills)?;
        for &mid in &mod_ids {
            snap.module_active_charges.remove(&mid);
        }
        for cid in charge_ids {
            if !snap.items.get(&cid).is_some_and(|c| {
                c.owner_id == char_id
                    && c.location_id == ship_id
                    && matches!(c.flag as u16, 11..=34)
            }) {
                continue;
            }
            if let Some(it) = snap.items.get_mut(&cid) {
                it.singleton = false;
            }
            let mut spec = eve_db::TransferItemSpec::move_whole(
                Some(char_id),
                Some(char_id),
                Some(char_id),
                ship_id,
                InventoryFlag::Cargo,
            );
            spec.reject_fitted = false;
            spec.merge_at_destination = true;
            spec.active_ship_id = Some(ship_id);
            snap.transfer_inventory_item(cid, spec)
                .map_err(|e| BridgeRpcError::custom_info(e.to_string()))?;
        }
        Ok(())
    })?;

    ctx.invalidate_ship_fitting(ship_id);
    Ok(PyRep::None)
}

pub(crate) async fn handle_ext_tail(
    ctx: &ServerContext,
    session: &mut SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("invbroker", "FitFitting") => Some(
            crate::services::fitting_saved_apply::handle_invbroker_fit_fitting(
                ctx,
                session,
                bound_entry,
                args,
                kwargs,
            ),
        ),

        ("invbroker", "GetAssetWorth") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (asset_worth, plex_worth) = ctx.db.with_snapshot(|snap| {
                snap.items
                    .items_owned_by(char_id)
                    .fold((0.0, 0.0), |(assets, plex), it| {
                        let val = ctx
                            .sde
                            .types
                            .get(&it.type_id)
                            .map(|t| t.base_price)
                            .unwrap_or(0.0)
                            * (it.quantity.max(1) as f64);
                        if it.type_id == 44_992 {
                            (assets, plex + val)
                        } else {
                            (assets + val, plex)
                        }
                    })
            });
            Some(Ok(PyRep::Tuple(vec![
                PyRep::Real(asset_worth),
                PyRep::Real(plex_worth),
            ])))
        }

        ("invbroker", "GetPriceForItems") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let item_ids: Vec<i64> = match args.first() {
                Some(PyRep::List(l) | PyRep::Tuple(l)) => l.iter().filter_map(|x| x.as_i64()).collect(),
                Some(PyRep::Integer(id)) => vec![*id],
                _ => Vec::new(),
            };
            let total: f64 = ctx.db.with_snapshot(|snap| {
                item_ids
                    .iter()
                    .filter_map(|id| snap.items.get(id))
                    .filter(|it| it.owner_id == char_id)
                    .map(|it| {
                        ctx.sde
                            .types
                            .get(&it.type_id)
                            .map(|t| t.base_price)
                            .unwrap_or(0.0)
                            * (it.quantity.max(1) as f64)
                    })
                    .sum()
            });
            Some(Ok(PyRep::Real(total)))
        }

        ("invbroker", "HasExistingPasswordSet") => Some(handle_has_existing_password_set(
            ctx,
            session,
            bound_entry,
            args,
            kwargs,
        )),

        ("invbroker", "ImportExportWithPlanet") => {
            Some(handle_import_export_with_planet(ctx, session, bound_entry, args, kwargs))
        }

        ("invbroker", "ListIncludingContainers") | ("invbroker", "ListStationItems") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let st_filter = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| bound_entry.map(|b| b.object_id))
                .filter(|&id| id >= eve_sde::classification::STATION_ID_MIN);
            let items = ctx.db.get_items_for_character(char_id);
            let rows: Vec<Vec<PyRep>> = items
                .iter()
                .filter(|it| match st_filter {
                    Some(st_id) => {
                        it.location_id == st_id
                            || items
                                .iter()
                                .any(|p| p.item_id == it.location_id && p.location_id == st_id)
                    }
                    None => true,
                })
                .map(|it| item_to_packed_cells(ctx, it))
                .collect();
            Some(Ok(DBRowDescriptor::inv_item_header().build_crowset(rows)))
        }

        ("invbroker", "ListStations") => Some(handle_list_stations(ctx, session, args, kwargs)),

        ("invbroker", "Reprocess") => {
            let (_, _) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.station_id.or(session.structure_id).is_none() {
                return Some(Err(BridgeRpcError {
                    code: "NotDocked".into(),
                    message: "Reprocessing requires being docked at a station or structure".into(),
                    client_error: None,
                }));
            }
            let has_items = match args.first() {
                Some(PyRep::List(list)) => list.iter().any(|a| a.as_i64().is_some()),
                Some(first) => first.as_i64().is_some(),
                None => false,
            };
            if !has_items {
                return Some(Ok(PyRep::List(Vec::new())));
            }
            crate::services::space_entity_mining::handle(
                ctx,
                session,
                "reprocessingSvc",
                "Reprocess",
                args,
                bound_entry,
            )
            .await
        }

        ("invbroker", "RetrievePassword") => {
            Some(handle_retrieve_password(ctx, session, bound_entry, args, kwargs))
        }

        ("itemLocking", "GetLockedItemLocations") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let corp_id = session.corporation_id.unwrap_or(0);
            let locs: Vec<PyRep> = ctx.db.with_snapshot(|snap| {
                let mut set = std::collections::BTreeSet::new();
                let corp_items = (corp_id > 0 && corp_id != char_id)
                    .then(|| snap.items.items_owned_by(corp_id))
                    .into_iter()
                    .flatten();
                for item in snap.items.items_owned_by(char_id).chain(corp_items) {
                    let in_job = snap.industry_jobs.values().any(|j| j.status == "Active" && j.blueprint_item_id == item.item_id);
                    let vote_locked = corp_id > 0 && item.owner_id == corp_id && item.flag == InventoryFlag::Locked && !in_job;
                    let container_or_escrow = (item.owner_id == char_id || (corp_id > 0 && item.owner_id == corp_id))
                        && (snap.is_item_in_alsc_lock(item.item_id) || snap.contracts.contains_key(&item.location_id));
                    if vote_locked || container_or_escrow {
                        set.insert(item.location_id);
                    }
                }
                set.into_iter().map(PyRep::Integer).collect()
            });
            Some(Ok(PyRep::List(locs)))
        }

        ("itemLocking", "GetItemsByLocation") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let corp_id = session.corporation_id.unwrap_or(0);
            let loc_id = args.first().and_then(|a| a.as_i64());
            let locked_entries: Vec<(PyRep, PyRep)> = ctx.db.with_snapshot(|snap| {
                let candidate_items: Vec<&eve_db::InventoryItemRecord> = if let Some(l) = loc_id {
                    snap.items.items_in_location(l).collect()
                } else {
                    let corp_items = (corp_id > 0 && corp_id != char_id)
                        .then(|| snap.items.items_owned_by(corp_id))
                        .into_iter()
                        .flatten();
                    let mut owned: Vec<&eve_db::InventoryItemRecord> = snap
                        .items
                        .items_owned_by(char_id)
                        .chain(corp_items)
                        .collect();
                    owned.sort_by_key(|it| it.item_id);
                    owned
                };
                candidate_items
                    .into_iter()
                    .filter(|item| {
                        let in_job = snap.industry_jobs.values().any(|j| j.status == "Active" && j.blueprint_item_id == item.item_id);
                        let vote_locked = corp_id > 0 && item.owner_id == corp_id && item.flag == InventoryFlag::Locked && !in_job;
                        let container_or_escrow = (item.owner_id == char_id || (corp_id > 0 && item.owner_id == corp_id))
                            && (snap.is_item_in_alsc_lock(item.item_id) || snap.contracts.contains_key(&item.location_id));
                        vote_locked || container_or_escrow
                    })
                    .map(|item| (
                        PyRep::Integer(item.item_id),
                        PyRep::keyval([
                            ("itemID", PyRep::Integer(item.item_id)), ("typeID", PyRep::Integer(item.type_id as i64)),
                            ("locationID", PyRep::Integer(item.location_id)), ("ownerID", PyRep::Integer(item.owner_id)), ("flagID", PyRep::Integer(item.flag as i64)),
                        ]),
                    ))
                    .collect()
            });
            Some(Ok(PyRep::Dict(locked_entries)))
        }

        ("encodedItems", "DecodeItem") => {
            let (_, _char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let (item_id_opt, fallback_tid_opt) = match args.first() {
                Some(PyRep::Integer(id)) => (Some(*id), args.get(1).and_then(|a| a.as_i64())),
                Some(PyRep::Tuple(v) | PyRep::List(v)) => (v.first().and_then(|x| x.as_i64()), v.get(1).and_then(|x| x.as_i64())),
                Some(PyRep::String(s)) => {
                    let mut parts = s.split(':');
                    (parts.next().and_then(|x| x.trim().parse::<i64>().ok()), parts.next().and_then(|x| x.trim().parse::<i64>().ok()))
                }
                _ => (kwargs.get("itemID").and_then(|v| v.as_i64()), kwargs.get("typeID").and_then(|v| v.as_i64())),
            };
            let Some(raw_id) = item_id_opt else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "DecodeItem requires itemID or encoded link".into(),
                    client_error: None,
                }));
            };
            let item_opt = ctx.db.with_snapshot(|snap| snap.items.get(&raw_id).cloned());
            let type_id = item_opt
                .as_ref()
                .map(|i| i.type_id)
                .or_else(|| fallback_tid_opt.map(|t| t as TypeId))
                .unwrap_or(raw_id as TypeId);
            let Some(type_info) = ctx.sde.types.get(&type_id) else {
                return Some(Err(BridgeRpcError {
                    code: "TypeNotFound".into(),
                    message: format!("Encoded item type {type_id} not found"),
                    client_error: None,
                }));
            };
            let custom_name = ctx.db.with_snapshot(|snap| snap.item_custom_names.get(&raw_id).cloned()).unwrap_or_default();
            let mut merged_attrs = type_info.default_attributes.clone();
            let mut dyn_entries = Vec::new();
            let mut muta_id_rep = PyRep::None;
            let mut is_bpc = false;
            let mut owner_rep = PyRep::None;
            if let Some(ref item) = item_opt {
                owner_rep = PyRep::Integer(item.owner_id);
                is_bpc = item.is_blueprint_copy;
                if let Some(m) = item.source_mutaplasmid_id { muta_id_rep = PyRep::Integer(m as i64); }
                for (&aid, &val) in &item.dynamic_attributes {
                    merged_attrs.insert(aid, val);
                    dyn_entries.push((PyRep::Integer(aid as i64), PyRep::Real(val)));
                }
            }
            let attr_entries: Vec<(PyRep, PyRep)> = merged_attrs
                .into_iter().map(|(k, v)| (PyRep::Integer(k as i64), PyRep::Real(v))).collect();
            Some(Ok(PyRep::keyval([
                ("itemID", PyRep::Integer(raw_id)), ("typeID", PyRep::Integer(type_id as i64)),
                ("typeName", PyRep::String(type_info.name.clone())), ("customName", PyRep::String(custom_name)),
                ("ownerID", owner_rep), ("isBlueprintCopy", PyRep::Bool(is_bpc)),
                ("sourceMutaplasmidID", muta_id_rep), ("dynamicAttributes", PyRep::Dict(dyn_entries)),
                ("attributes", PyRep::Dict(attr_entries)),
            ])))
        }

        _ => handle_ships_mastery_and_fitting_ext(ctx, session, bound_entry, service, method, args, kwargs).await,
    }
}

fn parse_pi_xfer_entries(
    rep: Option<&PyRep>,
    field_name: &str,
) -> Result<std::collections::BTreeMap<i64, u64>, BridgeRpcError> {
    let mut out = std::collections::BTreeMap::new();
    match rep {
        None | Some(PyRep::None) => Ok(out),
        Some(PyRep::Dict(entries)) => {
            for (k, v) in entries {
                let key = k.as_i64().filter(|&id| id > 0).ok_or_else(|| BridgeRpcError {
                    code: "InvalidCommodity".into(),
                    message: format!("{field_name} keys must be positive integer item/type IDs"),
                    client_error: None,
                })?;
                let qty = v.as_i64().filter(|&q| q > 0).ok_or_else(|| BridgeRpcError {
                    code: "InvalidCommodityQuantity".into(),
                    message: format!("{field_name} quantities must be positive integers"),
                    client_error: None,
                })?;
                let slot = out.entry(key).or_insert(0);
                *slot = slot.checked_add(qty as u64).ok_or_else(|| BridgeRpcError {
                    code: "InvalidCommodityQuantity".into(),
                    message: format!("{field_name} quantity overflow"),
                    client_error: None,
                })?;
            }
            Ok(out)
        }
        Some(PyRep::KeyVal(entries)) => {
            for (k, v) in entries {
                let key = k.parse::<i64>().ok().filter(|&id| id > 0).ok_or_else(|| BridgeRpcError {
                    code: "InvalidCommodity".into(),
                    message: format!("{field_name} keys must be positive integer item/type IDs"),
                    client_error: None,
                })?;
                let qty = v.as_i64().filter(|&q| q > 0).ok_or_else(|| BridgeRpcError {
                    code: "InvalidCommodityQuantity".into(),
                    message: format!("{field_name} quantities must be positive integers"),
                    client_error: None,
                })?;
                let slot = out.entry(key).or_insert(0);
                *slot = slot.checked_add(qty as u64).ok_or_else(|| BridgeRpcError {
                    code: "InvalidCommodityQuantity".into(),
                    message: format!("{field_name} quantity overflow"),
                    client_error: None,
                })?;
            }
            Ok(out)
        }
        _ => Err(BridgeRpcError {
            code: "InvalidTransferArguments".into(),
            message: format!("{field_name} must be a dict or None"),
            client_error: None,
        }),
    }
}

struct PlannedPocoImports {
    consumptions: Vec<(i64, i32)>,
    pin_additions: Vec<(TypeId, u64)>,
    total_vol_m3: f64,
    total_base_isk: f64,
}

fn is_in_poco_or_ship_import_location(
    it: &eve_db::InventoryItemRecord,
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

fn plan_poco_import_transfers(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    import_map: &std::collections::BTreeMap<i64, u64>,
    customs_office_loc_id: i64,
    planet_id: i64,
    orbital_id_opt: Option<i64>,
    ship_id_opt: Option<i64>,
    commodity_opts: &eve_db::ConsumeExactOptions,
) -> Result<PlannedPocoImports, BridgeRpcError> {
    use crate::services::industry_pi::{
        ensure_valid_pi_commodity_type, is_valid_pi_commodity_type, pi_commodity_tier_base_cost,
    };

    let mut consumptions = Vec::new();
    let mut pin_additions = Vec::with_capacity(import_map.len());
    let mut reserved_by_item: HashMap<i64, i32> = HashMap::new();
    let mut total_vol_m3 = 0.0_f64;
    let mut total_base_isk = 0.0_f64;

    for (&key_id, &qty) in import_map {
        let qty_i32 = i32::try_from(qty).map_err(|_| BridgeRpcError {
            code: "InvalidCommodityQuantity".into(),
            message: format!("Import quantity {qty} overflows i32"),
            client_error: None,
        })?;
        let tid = if let Some(item) = snap.items.get(&key_id) {
            if item.owner_id != char_id {
                return Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("Import item {key_id} not found or not owned"),
                    client_error: None,
                });
            }
            ensure_valid_pi_commodity_type(&ctx.sde, item.type_id)?;
            if item.flag == InventoryFlag::Locked
                || snap.is_item_or_ancestor_locked_or_impounded(item.item_id)
            {
                return Err(BridgeRpcError {
                    code: "ItemLocked".into(),
                    message: format!("Import item {key_id} is locked"),
                    client_error: None,
                });
            }
            if !is_in_poco_or_ship_import_location(
                item,
                customs_office_loc_id,
                planet_id,
                orbital_id_opt,
                ship_id_opt,
            ) {
                return Err(BridgeRpcError {
                    code: "ColocationRequired".into(),
                    message: format!(
                        "Import item {key_id} must be in customs office hangar or active ship cargo"
                    ),
                    client_error: None,
                });
            }
            snap.validate_item_for_consumption(item, commodity_opts)
                .map_err(|err| BridgeRpcError {
                    code: "InvalidCommodityItemState".into(),
                    message: format!("Import item {key_id} cannot be imported ({err})"),
                    client_error: None,
                })?;
            let reserved = reserved_by_item.get(&key_id).copied().unwrap_or(0);
            let remaining_avail = u64::try_from(item.quantity.saturating_sub(reserved)).unwrap_or(0);
            if remaining_avail < qty {
                return Err(BridgeRpcError {
                    code: "InsufficientCommodityQuantity".into(),
                    message: format!(
                        "Import item {key_id} has quantity {}, cannot import {qty}",
                        remaining_avail
                    ),
                    client_error: None,
                });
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
                return Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("Import commodity/item {key_id} not found"),
                    client_error: None,
                });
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
                    return Err(BridgeRpcError {
                        code: "InvalidCommodityItemState".into(),
                        message: format!(
                            "Commodity type {tid} cannot be imported because matching items are non-stackable, locked, or modified ({reason})"
                        ),
                        client_error: None,
                    });
                }
                if let Some(locked_id) = first_locked_id {
                    return Err(BridgeRpcError {
                        code: "ItemLocked".into(),
                        message: format!(
                            "Commodity type {tid} stack {locked_id} is locked"
                        ),
                        client_error: None,
                    });
                }
                if avail_u128 == 0 {
                    return Err(BridgeRpcError {
                        code: "ItemNotFound".into(),
                        message: format!(
                            "Commodity type {tid} not found in customs office hangar or ship cargo"
                        ),
                        client_error: None,
                    });
                }
                return Err(BridgeRpcError {
                    code: "InsufficientCommodityQuantity".into(),
                    message: format!(
                        "Available quantity ({avail_u128}) of type {tid} is less than import quantity ({qty})"
                    ),
                    client_error: None,
                });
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
                let take_i32 = i32::try_from(take_u64).map_err(|_| BridgeRpcError {
                    code: "InvalidCommodityQuantity".into(),
                    message: format!("Import quantity {take_u64} overflows i32"),
                    client_error: None,
                })?;
                reserved_by_item.insert(iid, res.saturating_add(take_i32));
                consumptions.push((iid, take_i32));
                rem -= take_u64;
            }
            if rem > 0 {
                return Err(BridgeRpcError {
                    code: "InsufficientCommodityQuantity".into(),
                    message: format!("Unable to allocate {qty} units of commodity type {tid}"),
                    client_error: None,
                });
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

fn handle_import_export_with_planet(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    use crate::services::industry_pi::{
        commit_poco_commodity_tax, ensure_valid_pi_commodity_type, is_launchpad_pin,
        load_pi_network, pi_commodity_tier_base_cost, pin_contents_volume_m3,
        pin_storage_capacity_m3, prepare_poco_commodity_tax, resolve_orbital_and_planet,
        save_pi_network,
    };

    let (_, char_id) = ServerContext::require_character(session)?;

    let (co_id_opt, spaceport_pin_id, import_rep, export_rep) = if args.len() >= 3
        && args.first().and_then(|a| a.as_i64()).is_some()
        && args.get(1).and_then(|a| a.as_i64()).is_some()
        && matches!(
            args.get(2),
            Some(PyRep::Dict(_) | PyRep::KeyVal(_) | PyRep::None)
        ) {
        (
            args.first().and_then(|a| a.as_i64()),
            args.get(1).and_then(|a| a.as_i64()).unwrap_or(0),
            args.get(2),
            args.get(3),
        )
    } else {
        (
            bound_entry
                .map(|b| b.object_id)
                .or_else(|| kwargs.get("customsOfficeID").and_then(|v| v.as_i64())),
            args.first()
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("spaceportPinID").and_then(|v| v.as_i64()))
                .unwrap_or(0),
            args.get(1).or_else(|| kwargs.get("importData")),
            args.get(2).or_else(|| kwargs.get("exportData")),
        )
    };

    if spaceport_pin_id <= 0 {
        return Err(BridgeRpcError {
            code: "PinNotFound".into(),
            message: "ImportExportWithPlanet requires a valid spaceportPinID".into(),
            client_error: None,
        });
    }

    let import_map = parse_pi_xfer_entries(import_rep, "importData")?;
    let export_map = parse_pi_xfer_entries(export_rep, "exportData")?;
    if import_map.is_empty() && export_map.is_empty() {
        return Err(BridgeRpcError {
            code: "InvalidTransferArguments".into(),
            message: "ImportExportWithPlanet requires non-empty importData or exportData".into(),
            client_error: None,
        });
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
                    return Err(BridgeRpcError {
                        code: "ColonyNotFound".into(),
                        message: format!(
                            "No planetary colony found for character {char_id} matching customs office {raw_co_id}"
                        ),
                        client_error: None,
                    });
                };
                if orb_opt.is_none()
                    && !snap.structures.get(&raw_co_id).is_some_and(|st| {
                        snap.planetary_colonies
                            .get(&(char_id, matched_pid))
                            .is_some_and(|c| c.solar_system_id == st.solar_system_id)
                    })
                    && raw_co_id != matched_pid
                {
                    return Err(BridgeRpcError {
                        code: "InvalidCustomsOffice".into(),
                        message: format!("Object {raw_co_id} is not a customs office for planet {matched_pid}"),
                        client_error: None,
                    });
                }
                (orb_opt.or_else(|| snap.structures.contains_key(&raw_co_id).then_some(raw_co_id)), matched_pid)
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
                .ok_or_else(|| BridgeRpcError {
                    code: "ColonyNotFound".into(),
                    message: format!(
                        "No planetary colony found for character {char_id} and spaceport pin {spaceport_pin_id}"
                    ),
                    client_error: None,
                })?;
            resolve_orbital_and_planet(snap, found_pid)
        };

        let Some(col) = snap.planetary_colonies.get(&(char_id, planet_id)).cloned() else {
            return Err(BridgeRpcError {
                code: "ColonyNotFound".into(),
                message: format!("No colony found for character {char_id} on planet {planet_id}"),
                client_error: None,
            });
        };
        if current_sys_id != Some(col.solar_system_id) {
            return Err(BridgeRpcError {
                code: "ColonyNotInCurrentSystem".into(),
                message: format!(
                    "Planetary colony {planet_id} is in solar system {}, not {:?}",
                    col.solar_system_id, current_sys_id
                ),
                client_error: None,
            });
        }

        let mut net = load_pi_network(snap, char_id, planet_id, col.command_center_level);
        let pin_idx = net
            .pins
            .iter()
            .position(|p| p.pin_id == spaceport_pin_id)
            .ok_or_else(|| BridgeRpcError {
                code: "PinNotFound".into(),
                message: format!("Spaceport pin {spaceport_pin_id} not found on planet {planet_id}"),
                client_error: None,
            })?;
        if !is_launchpad_pin(&ctx.sde, net.pins[pin_idx].type_id) {
            return Err(BridgeRpcError {
                code: "InvalidPinTypeForLaunch".into(),
                message: format!(
                    "Pin {spaceport_pin_id} (type {}) is not a planetary launchpad/spaceport",
                    net.pins[pin_idx].type_id
                ),
                client_error: None,
            });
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
            let tid = u32::try_from(tid_raw).map_err(|_| BridgeRpcError {
                code: "InvalidCommodity".into(),
                message: format!("Unknown commodity typeID {tid_raw}"),
                client_error: None,
            })?;
            ensure_valid_pi_commodity_type(&ctx.sde, tid)?;
            let qty_i32 = i32::try_from(qty).map_err(|_| BridgeRpcError {
                code: "InvalidCommodityQuantity".into(),
                message: format!("Export quantity {qty} overflows i32"),
                client_error: None,
            })?;
            let avail = net.pins[pin_idx].contents.get(&tid).copied().unwrap_or(0);
            if avail < qty {
                return Err(BridgeRpcError {
                    code: "InsufficientCommoditiesForRouting".into(),
                    message: format!(
                        "Spaceport pin {spaceport_pin_id} has {avail} of type {tid}, cannot export {qty}"
                    ),
                    client_error: None,
                });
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
        if import_vol_m3 > 0.0 && (pin_cur_vol - export_vol_m3).max(0.0) + import_vol_m3 > pin_cap_m3 + 1e-6 {
            return Err(BridgeRpcError {
                code: "LaunchpadCapacityExceeded".into(),
                message: format!(
                    "Cannot import {import_vol_m3:.1} m3 into spaceport {spaceport_pin_id} (capacity {pin_cap_m3:.0} m3)"
                ),
                client_error: None,
            });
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
            if (co_cur_vol - import_vol_m3).max(0.0) + export_vol_m3 > CUSTOMS_OFFICE_CAPACITY_M3 + 1e-6 {
                return Err(BridgeRpcError {
                    code: "CustomsOfficeCapacityExceeded".into(),
                    message: format!(
                        "Cannot export {export_vol_m3:.1} m3 to customs office {customs_office_loc_id} (capacity {CUSTOMS_OFFICE_CAPACITY_M3:.0} m3)"
                    ),
                    client_error: None,
                });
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
                .map_err(|err| BridgeRpcError {
                    code: "InvalidCommodityItemState".into(),
                    message: format!("Failed to consume import commodity item {iid}: {err}"),
                    client_error: None,
                })?;
        }
        for (tid, qty) in planned_imports.pin_additions {
            let entry = net.pins[pin_idx].contents.entry(tid).or_insert(0);
            *entry = entry.checked_add(qty).ok_or_else(|| BridgeRpcError {
                code: "InvalidCommodityQuantity".into(),
                message: format!("Launchpad commodity quantity overflow for type {tid}"),
                client_error: None,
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
            let existing_id = snap
                .items
                .items_in_location_with_flag(customs_office_loc_id, InventoryFlag::Hangar)
                .filter(|it| {
                    it.owner_id == char_id
                        && it.type_id == tid
                        && snap.is_clean_stackable_item(it)
                        && it.quantity.checked_add(qty_i32).is_some()
                })
                .min_by_key(|it| it.item_id)
                .map(|it| it.item_id);
            if let Some(eid) = existing_id {
                if let Some(stack) = snap.items.get_mut(&eid) {
                    stack.quantity = stack.quantity.checked_add(qty_i32).ok_or_else(|| {
                        BridgeRpcError {
                            code: "InvalidCommodityQuantity".into(),
                            message: format!(
                                "Export quantity {qty_i32} overflows customs office stack {eid}"
                            ),
                            client_error: None,
                        }
                    })?;
                    stack.version += 1;
                }
            } else {
                snap.next_entity_id += 1;
                let nid = snap.next_entity_id;
                snap.items.insert(
                    nid,
                    eve_db::InventoryItemRecord {
                        item_id: nid,
                        type_id: tid,
                        owner_id: char_id,
                        location_id: customs_office_loc_id,
                        flag: InventoryFlag::Hangar,
                        quantity: qty_i32,
                        singleton: false,
                        is_blueprint_copy: false,
                        blueprint_runs_remaining: None,
                        version: 1,
                        ..Default::default()
                    },
                );
            }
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

fn handle_has_existing_password_set(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let caller_loc = session
        .station_id
        .or(session.structure_id)
        .or_else(|| session.solar_system_id.map(i64::from));
    let (arg0, arg1) = match args {
        [a0, a1, ..] => (Some(a0), Some(a1)),
        [a0] => (Some(a0), None),
        [] => (None, None),
    };
    let explicit_container_arg = kwargs.contains_key("containerID")
        || arg0.and_then(|a| a.as_i64()).is_some_and(|v| {
            // Disambiguate bound 1-arg `HasExistingPasswordSet(which)` (including invalid slots
            // like `3` or `99`) from explicit `(container_id, which)` or large entity-ID calls.
            (args.len() >= 2 && v > 2) || v >= 1_000
        });
    let item_bound =
        bound_entry.filter(|b| !explicit_container_arg && Some(b.object_id) != caller_loc);
    let parse_which = |positional: Option<&PyRep>| -> i64 {
        match positional {
            Some(v) => v.as_i64().unwrap_or(0),
            None => match kwargs.get("which") {
                Some(kw_w) => kw_w.as_i64().unwrap_or(0),
                None => 1,
            },
        }
    };
    let (container_id, which) = if let Some(b) = item_bound {
        (b.object_id, parse_which(arg0))
    } else {
        let cid = kwargs
            .get("containerID")
            .and_then(|v| v.as_i64())
            .or_else(|| arg0.and_then(|a| a.as_i64()))
            .unwrap_or(0);
        (cid, parse_which(arg1))
    };
    if !matches!(which, 1 | 2) {
        return Err(BridgeRpcError {
            code: "InvalidPasswordType".into(),
            message: format!("Invalid container password slot {which}; expected 1 or 2"),
            client_error: None,
        });
    }
    let has_pw = ctx.db.with_snapshot(|snap| -> Result<bool, BridgeRpcError> {
        super::fitting_containers_ships::authorize_container_inspect_in_snap(
            ctx,
            session,
            snap,
            char_id,
            container_id,
            true,
        )?;
        Ok(container_password_snap(snap, container_id, which).is_some())
    })?;
    Ok(PyRep::Bool(has_pw))
}

fn handle_retrieve_password(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&BoundObjectEntry>,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let caller_loc = session
        .station_id
        .or(session.structure_id)
        .or_else(|| session.solar_system_id.map(i64::from));
    let explicit_container_arg = args.first().and_then(|a| a.as_i64()).is_some_and(|v| v > 2)
        || kwargs.contains_key("containerID");
    let item_bound = bound_entry.filter(|b| !explicit_container_arg && Some(b.object_id) != caller_loc);
    let (container_id, which) = if let Some(b) = item_bound {
        let w = args
            .first()
            .and_then(|a| a.as_i64())
            .or_else(|| kwargs.get("which").and_then(|v| v.as_i64()))
            .unwrap_or(1);
        (b.object_id, w)
    } else {
        let cid = args
            .first()
            .and_then(|a| a.as_i64())
            .or_else(|| kwargs.get("containerID").and_then(|v| v.as_i64()))
            .unwrap_or(0);
        let w = args
            .get(1)
            .and_then(|a| a.as_i64())
            .or_else(|| kwargs.get("which").and_then(|v| v.as_i64()))
            .unwrap_or(1);
        (cid, w)
    };
    if !matches!(which, 1 | 2) {
        return Err(BridgeRpcError {
            code: "InvalidPasswordType".into(),
            message: format!("Invalid container password slot {which}; expected 1 or 2"),
            client_error: None,
        });
    }
    if container_id <= 0 {
        return Err(BridgeRpcError {
            code: "InvalidArguments".into(),
            message: "RetrievePassword requires a valid containerID".into(),
            client_error: None,
        });
    }

    let now_unix = ctx.now_unix_secs();
    let pw_type_str = if which == 2 { "config" } else { "general" };
    let pw_opt = ctx.db.try_with_mut_snapshot(|snap| -> Result<Option<String>, BridgeRpcError> {
        let item = snap.items.get(&container_id).ok_or_else(|| BridgeRpcError {
            code: "ItemNotFound".into(),
            message: format!("Secure container {container_id} not found or not owned"),
            client_error: None,
        })?;
        let corp_id = session
            .corporation_id
            .or_else(|| snap.characters.get(&char_id).map(|c| c.corporation_id))
            .unwrap_or(0);
        if item.owner_id != char_id {
            if corp_id == 0 || item.owner_id != corp_id {
                return Err(BridgeRpcError {
                    code: "ItemNotFound".into(),
                    message: format!("Secure container {container_id} not found or not owned"),
                    client_error: None,
                });
            }
            let (is_ceo, eff_role) = snap.effective_corp_roles_at_db(
                corp_id,
                char_id,
                Some(item.location_id),
                ctx.now_unix(),
            );
            if !is_ceo
                && (eff_role
                    & (eve_db::corp_roles::ROLE_DIRECTOR
                        | eve_db::corp_roles::ROLE_EQUIPMENT_CONFIG))
                    == 0
            {
                return Err(BridgeRpcError {
                    code: "CorpRoleRequired".into(),
                    message: "Corporation CEO/Director role required to retrieve container password"
                        .into(),
                    client_error: None,
                });
            }
        }
        let item_tid = item.type_id;
        let grp_id = ctx.sde.types.get(&item_tid).map(|t| t.group_id).unwrap_or(0);
        if !matches!(grp_id, 340 | 448) {
            return Err(BridgeRpcError {
                code: "ContainerDoesNotSupportPassword".into(),
                message: format!("Container {container_id} (group {grp_id}) does not support passwords"),
                client_error: None,
            });
        }

        let pw = container_password_snap(snap, container_id, which);
        if which == 1 && pw.is_some() {
            set_container_unlocked_snap(snap, container_id, char_id, true, now_unix)?;
        }
        append_alsc_log_snap(
            snap,
            container_id,
            AlscLogEntry {
                timestamp_unix: now_unix,
                actor_id: char_id,
                action: "ALSCActionRetrievePassword".into(),
                item_id: container_id,
                item_type_id: item_tid,
                quantity: 1,
            },
            now_unix,
        )?;
        if let Some((log_corp_id, _, loc_id, loc_flag)) =
            resolve_corp_container_log_target(snap, container_id)
        {
            snap.corp_container_logs.entry(log_corp_id).or_default().push(
                eve_db::CorpContainerLogEntry {
                    logged_at_unix: now_unix,
                    container_id,
                    container_type_id: item_tid as i32,
                    character_id: char_id,
                    location_id: loc_id,
                    location_flag: loc_flag,
                    action: "retrieve_password".into(),
                    password_type: Some(pw_type_str.into()),
                    type_id: None,
                    quantity: None,
                    old_config_bitmask: None,
                    new_config_bitmask: None,
                },
            );
        }
        Ok(pw)
    })?;

    Ok(pw_opt.map(PyRep::String).unwrap_or(PyRep::None))
}

pub(crate) fn edge_distance_in_space_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    sys_id: u32,
    ship_id: i64,
    target_id: i64,
    target_type_id: u32,
) -> Option<f64> {
    let sys_h = ctx.systems.get_handle(sys_id);
    let pos = |id: i64| {
        sys_h
            .as_ref()
            .and_then(|h| h.get_ball_position_sync(id))
            .or_else(|| snap.item_positions.get(&id).copied().map(glam::DVec3::from))
    };
    let (s, u) = pos(ship_id).zip(pos(target_id))?;
    let ship_r = snap
        .items
        .get(&ship_id)
        .and_then(|si| ctx.sde.types.get(&si.type_id))
        .map(|t| t.radius)
        .unwrap_or(0.0);
    let target_r = ctx.sde.types.get(&target_type_id).map(|t| t.radius).unwrap_or(0.0);
    Some((s.distance(u) - ship_r - target_r).max(0.0))
}

/// Verifies caller docking co-location or in-space <=2,500m edge distance to `ship`.
/// Returns `Ok(false)` when the caller is in space and `ship` is not in space (e.g. docked/stored).
pub(crate) fn verify_ship_proximity_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    ship: &eve_db::InventoryItemRecord,
    target_id: i64,
    is_host_ship: bool,
) -> Result<bool, BridgeRpcError> {
    let ch_dock = session.station_id.or(session.structure_id).unwrap_or(0);
    if ch_dock > 0 {
        if ship.location_id != ch_dock {
            let what = if is_host_ship {
                format!("container {target_id}'s host ship")
            } else {
                format!("ship {target_id}'s location")
            };
            let msg = format!("Character {char_id} is not docked at {what}");
            return Err(BridgeRpcError::with_client_error(
                "BoundObjectOwnershipViolation",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        }
        return Ok(true);
    }
    if eve_sde::classification::is_solar_system_id(&ctx.sde, ship.location_id) {
        let sys_id = session.solar_system_id.unwrap_or(0);
        if sys_id == 0 || ship.location_id != sys_id as i64 {
            let msg = if is_host_ship {
                format!("Caller must be in space in system {} to list container {target_id}", ship.location_id)
            } else {
                format!("Caller must be in space in system {} to list ship {target_id}", ship.location_id)
            };
            return Err(BridgeRpcError::with_client_error(
                "NotInSameSolarSystem",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        }
        let caller_ship_id = session.ship_id.unwrap_or(0);
        let Some(edge_dist) =
            edge_distance_in_space_snap(ctx, snap, sys_id, caller_ship_id, ship.item_id, ship.type_id)
        else {
            let msg = if is_host_ship {
                format!("Host ship {} position is out of range", ship.item_id)
            } else {
                format!("Ship {target_id} position is out of range")
            };
            return Err(BridgeRpcError::with_client_error(
                "OutOfRange",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        };
        if edge_dist > 2_500.0 {
            let msg = if is_host_ship {
                format!("Container {target_id} is out of range ({edge_dist:.1}m > 2500m)")
            } else {
                format!("Ship {target_id} is out of range ({edge_dist:.1}m > 2500m)")
            };
            return Err(BridgeRpcError::with_client_error(
                "OutOfRange",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        }
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn list_with_optional_ship_unlock<F>(
    ctx: &ServerContext,
    char_id: i64,
    try_unlock: bool,
    f: F,
) -> Result<Vec<Vec<PyRep>>, BridgeRpcError>
where
    F: Fn(&eve_db::WorldStateSnapshot) -> Result<(Option<i64>, Vec<Vec<PyRep>>), BridgeRpcError>,
{
    if try_unlock {
        let now_unix = ctx.now_unix_secs();
        ctx.db.try_with_mut_snapshot(|snap| {
            let (unlock_ship_id, rows) = f(snap)?;
            if let Some(sid) = unlock_ship_id {
                set_container_unlocked_snap(snap, sid, char_id, true, now_unix)?;
            }
            Ok(rows)
        })
    } else {
        ctx.db.with_snapshot(|snap| Ok(f(snap)?.1))
    }
}

pub(crate) fn verify_nested_unit_list_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    session: &SessionState,
    char_id: i64,
    bound_loc_id: i64,
    supplied_pw_opt: Option<&str>,
) -> Result<Option<i64>, BridgeRpcError> {
    let Some(it) = snap.items.get(&bound_loc_id) else {
        let msg = format!("Container {bound_loc_id} no longer exists");
        return Err(BridgeRpcError::with_client_error(
            "BoundObjectOwnershipViolation",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    };
    if session.has_gm_role() {
        return Ok(None);
    }
    if let Some((host_ship, _)) = crate::services::inventory_bound::find_ship_bay_ancestor_in_snap(
        ctx, snap, it.location_id, it.flag as u16,
    ) {
        if host_ship.owner_id != char_id {
            let live_host_id = crate::services::inventory_bound::check_foreign_ship_bay_ancestor_chain_in_snap(
                ctx, snap, session, char_id, it.location_id, it.flag as u16, supplied_pw_opt, false,
            )?;
            if !verify_ship_proximity_in_snap(ctx, snap, session, char_id, host_ship, bound_loc_id, true)? {
                let msg = format!("Character {char_id} lacks spatial access to container {bound_loc_id}'s host ship");
                return Err(BridgeRpcError::with_client_error(
                    "BoundObjectOwnershipViolation",
                    msg.clone(),
                    eve_proto::ClientError::CustomInfo(msg),
                ));
            }
            return Ok(live_host_id);
        }
    }
    if it.owner_id != char_id && it.owner_id != 0 {
        let msg = format!("Character {char_id} lacks access to container {bound_loc_id}");
        return Err(BridgeRpcError::with_client_error(
            "BoundObjectOwnershipViolation",
            msg.clone(),
            eve_proto::ClientError::CustomInfo(msg),
        ));
    }
    Ok(None)
}

pub(crate) fn foreign_ship_deny_err(deny_sma: bool, msg: String) -> BridgeRpcError {
    if deny_sma {
        BridgeRpcError::with_client_error("SMAAccessDenied", msg.clone(), eve_proto::ClientError::CustomInfo(msg))
    } else {
        BridgeRpcError::with_client_error("FleetHangarAccessDenied", msg.clone(), eve_proto::ClientError::CustomInfo(msg))
    }
}

fn parse_py_bool_flag(rep: &PyRep) -> Option<bool> {
    rep.as_bool().or_else(|| rep.as_i64().map(|v| v != 0))
}

struct CorpOfficeStationIndex {
    office_by_val: HashMap<i64, i64>,
    office_by_key: HashMap<i64, i64>,
}

impl CorpOfficeStationIndex {
    fn build(sde: &eve_sde::SdeRegistry, snap: &eve_db::WorldStateSnapshot, corp_id: i64) -> Self {
        let mut office_by_val = HashMap::new();
        let mut office_by_key = HashMap::new();
        if let Some(offices) = snap.corp_governance.get(&corp_id).map(|g| &g.offices) {
            office_by_val.reserve(offices.len());
            for (&k, &v) in offices {
                office_by_val.entry(v).or_insert(k);
                if eve_sde::classification::is_station_id(sde, v)
                    || snap.structures.contains_key(&v)
                {
                    office_by_key.entry(k).or_insert(v);
                }
            }
        }
        Self {
            office_by_val,
            office_by_key,
        }
    }

    fn resolve(
        &self,
        snap: &eve_db::WorldStateSnapshot,
        corp_id: i64,
        raw_loc: i64,
    ) -> i64 {
        if let Some(parent) = snap
            .items
            .get(&raw_loc)
            .filter(|p| p.type_id == eve_sde::classification::type_ids::OFFICE && p.owner_id == corp_id)
        {
            return parent.location_id;
        }
        self.office_by_val
            .get(&raw_loc)
            .or_else(|| self.office_by_key.get(&raw_loc))
            .copied()
            .unwrap_or(raw_loc)
    }
}

fn corp_asset_required_role(flag: eve_db::InventoryFlag) -> Option<u64> {
    match flag {
        eve_db::InventoryFlag::CorpSAG1 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[0]),
        eve_db::InventoryFlag::CorpSAG2 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[1]),
        eve_db::InventoryFlag::CorpSAG3 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[2]),
        eve_db::InventoryFlag::CorpSAG4 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[3]),
        eve_db::InventoryFlag::CorpSAG5 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[4]),
        eve_db::InventoryFlag::CorpSAG6 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[5]),
        eve_db::InventoryFlag::CorpSAG7 => Some(eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[6]),
        eve_db::InventoryFlag::Deliveries
        | eve_db::InventoryFlag::CorpDeliveries
        | eve_db::InventoryFlag::CapsuleerDeliveries => {
            Some(eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_QUERY)
        }
        _ => None,
    }
}

/// Builds the `ListStations` `util.Rowset` for `invbroker` / `charMgr` / `charUnboundMgr` (`#1369`, `#1380`, `ECO-67`).
///
/// Matches V24 `assetsWindow.py:1131-1135` and `invbroker.ListStations` by returning
/// `["stationID", "solarSystemID", "itemCount", "typeID"]` for NPC stations and in-space
/// Upwell structures owned by `char_id` (or the authorized corporation when `is_corp` is set),
/// using indexed owner iteration and per-call office/station/role caches.
pub(crate) fn handle_list_stations(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let rpc = crate::router::RpcArgs::new(args, kwargs);
    let blueprint_only = rpc
        .get_raw_any(0, &["blueprintOnly", "blueprint_only"])
        .and_then(parse_py_bool_flag)
        .unwrap_or(false);
    let is_corp = rpc
        .get_raw_any(1, &["isCorp", "isCorporation", "is_corp"])
        .and_then(parse_py_bool_flag)
        .unwrap_or(false);
    let owner_id = if is_corp {
        session
            .corporation_id
            .filter(|&cid| cid > 0)
            .ok_or_else(|| {
                BridgeRpcError::new("CorporationNotFound", "No corporation in active session")
            })?
    } else {
        char_id
    };
    let now_unix = ctx.now_unix();
    let full_corp_roles = eve_db::corp_roles::ROLE_DIRECTOR
        | eve_db::corp_roles::ROLE_ACCOUNTANT
        | eve_db::corp_roles::ROLE_JUNIOR_ACCOUNTANT
        | eve_db::corp_roles::ROLE_TRADER
        | eve_db::corp_roles::ROLE_STATION_MANAGER;
    let all_hangar_query_roles = eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY
        .iter()
        .copied()
        .fold(0u64, |acc, r| acc | r);
    let any_asset_query_roles =
        full_corp_roles | all_hangar_query_roles | eve_db::corp_roles::ROLE_DELIVERIES_HANGAR_QUERY;

    let rows = ctx.db.with_snapshot(|snap| -> Result<Vec<Vec<PyRep>>, BridgeRpcError> {
        let has_full_global_corp_access = if is_corp {
            if !snap.corporations.contains_key(&owner_id) {
                return Err(BridgeRpcError::new(
                    "CorporationNotFound",
                    format!("Corporation {owner_id} not found"),
                ));
            }
            let bd = eve_db::corp_role_breakdown(snap, owner_id, char_id, now_unix);
            if !bd.is_ceo && (bd.any_active_roles() & any_asset_query_roles) == 0 {
                return Err(BridgeRpcError::new(
                    "CorpRoleDenied",
                    "Viewing corporation asset stations requires Director, Accountant, Trader, Station Manager, or Hangar Query role",
                ));
            }
            bd.is_ceo || (bd.roles & full_corp_roles) != 0
        } else {
            false
        };

        let office_index = is_corp.then(|| CorpOfficeStationIndex::build(&ctx.sde, snap, owner_id));
        let mut resolved_loc_cache: HashMap<i64, i64> = HashMap::new();
        let mut st_info_cache: HashMap<i64, (bool, Option<(i64, i64)>)> = HashMap::new();
        let mut loc_roles_cache: HashMap<i64, (bool, u64)> = HashMap::new();
        let mut vis_cache: HashMap<(i64, u16), bool> = HashMap::new();
        let mut counts_by_station: std::collections::BTreeMap<i64, (i64, i64, i64)> =
            std::collections::BTreeMap::new();

        for item in snap.items.items_owned_by(owner_id) {
            if item.quantity <= 0 || item.type_id == eve_sde::classification::type_ids::OFFICE {
                continue;
            }
            if eve_db::WorldStateSnapshot::is_fitted_slot_flag(item.flag)
                || crate::services::structure_acl_defense_rules::is_structure_fuel_flag(item.flag)
            {
                continue;
            }
            if blueprint_only
                && !ctx
                    .sde
                    .types
                    .get(&item.type_id)
                    .is_some_and(|t| t.category_id == eve_sde::classification::cat_ids::BLUEPRINT)
            {
                continue;
            }
            let loc_id = if let Some(ref idx) = office_index {
                *resolved_loc_cache
                    .entry(item.location_id)
                    .or_insert_with(|| idx.resolve(snap, owner_id, item.location_id))
            } else {
                item.location_id
            };
            let (is_station, st_info) = *st_info_cache.entry(loc_id).or_insert_with(|| {
                if eve_sde::classification::is_station_id(&ctx.sde, loc_id) {
                    (
                        true,
                        ctx.sde
                            .stations
                            .get(&loc_id)
                            .map(|st| (i64::from(st.solar_system_id), i64::from(st.station_type_id))),
                    )
                } else {
                    (
                        false,
                        snap.structures
                            .get(&loc_id)
                            .filter(|st| {
                                crate::services::station_structure::structure_lifecycle::is_in_space_structure_state(
                                    &st.state,
                                )
                            })
                            .map(|st| (i64::from(st.solar_system_id), i64::from(st.type_id))),
                    )
                }
            });
            if !is_station && item.flag == eve_db::InventoryFlag::FighterBay {
                continue;
            }
            if let Some((sys_id, st_type_id)) = st_info {
                if is_corp {
                    let visible = *vis_cache
                        .entry((loc_id, item.flag as u16))
                        .or_insert_with(|| {
                            let Some(div_role) = corp_asset_required_role(item.flag) else {
                                return false;
                            };
                            if has_full_global_corp_access {
                                return true;
                            }
                            let (is_ceo_loc, loc_role) =
                                *loc_roles_cache.entry(loc_id).or_insert_with(|| {
                                    snap.effective_corp_roles_at_db(
                                        owner_id,
                                        char_id,
                                        Some(loc_id),
                                        now_unix,
                                    )
                                });
                            if is_ceo_loc
                                || loc_role == u64::MAX
                                || (loc_role & full_corp_roles) != 0
                            {
                                return true;
                            }
                            eve_db::corp_roles::has_role(loc_role, div_role)
                        });
                    if !visible {
                        continue;
                    }
                }
                let entry = counts_by_station
                    .entry(loc_id)
                    .or_insert((sys_id, 0, st_type_id));
                entry.1 += 1;
            }
        }
        Ok(counts_by_station
            .into_iter()
            .map(|(station_id, (solar_system_id, item_count, st_type_id))| {
                vec![
                    PyRep::Integer(station_id),
                    PyRep::Integer(solar_system_id),
                    PyRep::Integer(item_count),
                    PyRep::Integer(st_type_id),
                ]
            })
            .collect())
    })?;
    Ok(PyRep::rowset(
        vec!["stationID", "solarSystemID", "itemCount", "typeID"],
        rows,
    ))
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    bound_entry: Option<&'a BoundObjectEntry>,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_ext_tail(ctx, session, bound_entry, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("invbroker", "FitFitting", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "GetAssetWorth", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "GetPriceForItems", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "HasExistingPasswordSet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "ImportExportWithPlanet", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "ListIncludingContainers", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "ListStationItems", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "ListStations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "Reprocess", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("invbroker", "RetrievePassword", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("itemLocking", "GetLockedItemLocations", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("itemLocking", "GetItemsByLocation", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
    rpc_entry("encodedItems", "DecodeItem", RpcDispatchHandler::BoundAsync(dispatch_rpc)),
];

#[cfg(test)]
#[path = "fitting_containers_ships_ops_cov_unit_tests.rs"]
mod fitting_containers_ships_ops_cov_unit_tests;

#[cfg(test)]
#[path = "fitting_containers_ships_ops_edges_tests.rs"]
mod fitting_containers_ships_ops_edges_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    fn extract_crowset_item_ids(rep: &PyRep) -> BTreeSet<i64> {
        let PyRep::ObjectEx { list, .. } = rep else {
            panic!("expected CRowset PyRep::ObjectEx, got {rep:?}");
        };
        list.iter()
            .map(|row| match row {
                PyRep::DBRow { columns, .. } => columns
                    .iter()
                    .find_map(|(k, v)| (k == "itemID").then(|| v.as_i64()).flatten())
                    .expect("itemID column in DBRow"),
                other => panic!("expected PyRep::DBRow, got {other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn list_station_items_preserves_non_1t_structure_and_container_filter() {
        let ctx = ServerContext::with_sde_and_repository(
            Arc::new(eve_sde::SdeRegistry::with_canonical_seed()),
            Arc::new(eve_db::WorldRepository::with_demo_seed()),
        );
        let char_id = 90_000_555i64;
        let non_1t_structure_id = 97_200_301i64;
        let other_station_id = 60_003_760i64;
        let direct_item_id = 97_200_310i64;
        let container_id = 97_200_311i64;
        let nested_item_id = 97_200_312i64;
        let leaked_station_item_id = 97_200_313i64;

        ctx.db.with_mut_snapshot(|snap| {
            snap.structures.insert(
                non_1t_structure_id,
                eve_db::UpwellStructureRecord {
                    structure_id: non_1t_structure_id,
                    type_id: 35832,
                    owner_corp_id: 1_000_009,
                    solar_system_id: 30_000_142,
                    name: "Non-1T Test Structure".into(),
                    state: "ShieldVulnerable".into(),
                    ..Default::default()
                },
            );
            for (item_id, loc_id) in [
                (direct_item_id, non_1t_structure_id),
                (container_id, non_1t_structure_id),
                (nested_item_id, container_id),
                (leaked_station_item_id, other_station_id),
            ] {
                snap.items.insert(
                    item_id,
                    eve_db::InventoryItemRecord {
                        item_id,
                        type_id: 587,
                        owner_id: char_id,
                        location_id: loc_id,
                        flag: InventoryFlag::Hangar,
                        quantity: 1,
                        singleton: true,
                        ..Default::default()
                    },
                );
            }
        });

        let mut sess = SessionState::new(97_555);
        sess.user_id = Some(1);
        sess.character_id = Some(char_id);
        sess.corporation_id = Some(1_000_009);
        let kw = HashMap::new();

        for method in ["ListIncludingContainers", "ListStationItems"] {
            let rep = handle_ext_tail(
                &ctx,
                &mut sess,
                None,
                "invbroker",
                method,
                &[PyRep::Integer(non_1t_structure_id)],
                &kw,
            )
            .await
            .expect("handled")
            .expect("ok");
            let got = extract_crowset_item_ids(&rep);
            assert_eq!(
                got,
                BTreeSet::from([direct_item_id, container_id, nested_item_id]),
                "{method} must filter strictly to non-1T structure {non_1t_structure_id} without leaking {other_station_id}"
            );
            assert!(!got.contains(&leaked_station_item_id));
        }
    }
}

