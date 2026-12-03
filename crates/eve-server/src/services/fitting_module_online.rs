//! `fitting_module_online` — `dogmaIM.SetModuleOnline` / `TakeModuleOffline` handlers and
//! shared active-ship / location / DB-fitted validation (`#1073`, `#1351`, `#1500`).

#![forbid(unsafe_code)]

use crate::router::{NotificationTarget, RpcArgs, ServerContext};
use crate::services::fitting_cycles_overheat::is_item_record_burned_out;
use crate::services::inventory_fitting::fitting_module_cycles::{
    ATTR_REACTIVATION_DELAY, EFFECT_ONLINE,
};
use crate::services::notify_emitters_skills_trade_godma::{
    emit_ship_fitting_attr_changes, snapshot_ship_fitting_attrs,
};
use crate::services::notify_emitters_space_dungeons::flush_module_ewar_end;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldStateSnapshot};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ClientError, PyRep, UserErrorArg, UserErrorKey};
use std::collections::{BTreeMap, HashSet};

/// Minimum capacitor fraction required to online a fitted module in space (`75%`, `ECO-95`).
pub(crate) const SPACE_ONLINE_MIN_CAPACITOR_FRACTION: f64 = 0.75;

#[derive(Clone, Copy)]
struct ValidatedShipModule {
    mod_type_id: u32,
    solar_system_id: u32,
    is_docked: bool,
    is_burned: bool,
}

fn system_unavailable_err(message: String) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "SystemUnavailable",
        message,
        ClientError::CustomInfo("Solar system simulation is temporarily unavailable".to_owned()),
    )
}

fn ship_ownership_err(message: String) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "ShipOwnershipViolation",
        message,
        ClientError::user(UserErrorKey::CantDoThatWithSomeoneElsesStuff),
    )
}

fn not_active_ship_err(message: String) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "NotActiveShip",
        message.clone(),
        ClientError::CustomInfo(message),
    )
}

fn invalid_location_err(message: String) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "InvalidLocation",
        message.clone(),
        ClientError::CustomInfo(message),
    )
}

fn module_burned_out_err(message: String) -> BridgeRpcError {
    BridgeRpcError::with_client_error(
        "ModuleBurnedOut",
        message.clone(),
        ClientError::CustomInfo(message),
    )
}

fn not_enough_capacitor_err(capacitor: f64, max_capacitor: f64) -> BridgeRpcError {
    let min_pct = (SPACE_ONLINE_MIN_CAPACITOR_FRACTION * 100.0).round() as u32;
    let msg = format!(
        "Capacitor level ({capacitor:.1} GJ / {max_capacitor:.1} GJ) is below {min_pct}% requirement to online modules in space"
    );
    BridgeRpcError::with_client_error(
        "NotEnoughCapacitorToOnline",
        msg,
        ClientError::user_with_args(
            UserErrorKey::NotEnoughEnergy,
            [
                ("effectname", UserErrorArg::Str("online".to_owned())),
                (
                    "need",
                    UserErrorArg::Real(SPACE_ONLINE_MIN_CAPACITOR_FRACTION * max_capacitor),
                ),
                ("got", UserErrorArg::Real(capacitor)),
            ],
        ),
    )
}

/// Fail-closed capacitor gate for onlining ship modules in space (`ECO-95`).
///
/// Rejects when the ship has no active solar system handle, has no live combat state in the
/// actor, the actor fails to answer, or live capacitor is below [`SPACE_ONLINE_MIN_CAPACITOR_FRACTION`].
pub(crate) async fn enforce_space_online_capacitor(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    solar_system_id: u32,
    caller: &str,
) -> Result<(), BridgeRpcError> {
    if solar_system_id == 0 {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            None,
            caller,
            format!("Active ship {ship_id} has no solar system for in-space onlining"),
        ));
    }
    let Some(sys) = ctx.systems.get_handle(solar_system_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(solar_system_id),
            caller,
            format!("Solar system {solar_system_id} is not active for in-space onlining"),
        ));
    };
    match sys.get_combat_state(ship_id).await {
        Ok(Some(cs)) => {
            if cs.max_capacitor > 0.0
                && cs.capacitor < SPACE_ONLINE_MIN_CAPACITOR_FRACTION * cs.max_capacitor
            {
                return Err(not_enough_capacitor_err(cs.capacitor, cs.max_capacitor));
            }
            Ok(())
        }
        Ok(None) => Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(solar_system_id),
            caller,
            format!("Active ship {ship_id} is not spawned in system {solar_system_id}"),
        )),
        Err(err) => Err(system_unavailable_err(format!(
            "System actor unavailable while checking capacitor for ship {ship_id} in {caller}: {err}"
        ))),
    }
}

fn module_not_fitted_err(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    mod_opt: Option<&InventoryItemRecord>,
    reason: impl Into<String>,
) -> BridgeRpcError {
    let own_mod_type_id = mod_opt
        .filter(|m| m.owner_id == char_id)
        .map(|m| m.type_id)
        .filter(|&tid| tid > 0);
    let module_name = own_mod_type_id
        .and_then(|tid| ctx.sde.types.get(&tid))
        .map(|t| t.name.as_str())
        .unwrap_or("Module");
    BridgeRpcError::fitting_validation_failed(
        Some(ship_id),
        Some(module_id),
        own_mod_type_id.map(i64::from),
        module_name,
        reason,
    )
}

fn resolve_session_or_db_ship_id(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
) -> i64 {
    session.ship_id.filter(|&id| id > 0).unwrap_or_else(|| {
        ctx.db.with_snapshot(|s| {
            s.characters
                .get(&char_id)
                .map(|c| c.active_ship_id)
                .unwrap_or(0)
        })
    })
}

fn parse_ship_and_module_ids(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    args: &[PyRep],
) -> (i64, i64) {
    let rpc = RpcArgs::positional(args);
    let arg0 = rpc.get_raw(0, "");
    let arg1 = rpc.get_raw(1, "");
    if let Some(mod_id) = arg1.and_then(PyRep::as_i64) {
        let ship_id = match arg0 {
            Some(rep) => rep.as_i64().unwrap_or(0),
            None => resolve_session_or_db_ship_id(ctx, session, char_id),
        };
        return (ship_id, mod_id);
    }
    if let Some(mod_id) = arg0.and_then(PyRep::as_i64) {
        // 1-arg call form `[module_id]` (or `[module_id, "online"]`): resolve the active ship
        // from session/DB rather than treating arg0 as `ship_id` (`ECO-89`).
        if arg1.is_none() || arg1.is_some_and(|rep| rep.as_str().is_some()) {
            return (resolve_session_or_db_ship_id(ctx, session, char_id), mod_id);
        }
    }
    (0, 0)
}

fn is_module_burned_out(ctx: &ServerContext, item: Option<&InventoryItemRecord>) -> bool {
    is_item_record_burned_out(&ctx.sde, item, None)
}

fn is_ship_fitted_module_slot(flag: InventoryFlag) -> bool {
    eve_dogma::is_toggleable_module_slot_flag(flag as u16)
}

fn is_valid_fitted_ship_module_in_snap<'a>(
    snap: &'a WorldStateSnapshot,
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
) -> Option<&'a InventoryItemRecord> {
    let mod_it = snap.items.get(&module_id)?;
    let mod_cat = ctx
        .sde
        .types
        .get(&mod_it.type_id)
        .map(|t| t.category_id)
        .unwrap_or(0);
    (mod_it.owner_id == char_id
        && mod_it.location_id == ship_id
        && mod_it.quantity == 1
        && is_ship_fitted_module_slot(mod_it.flag)
        && matches!(mod_cat, 7 | 32))
    .then_some(mod_it)
}

fn validate_ship_module_online_offline_in_snap(
    snap: &WorldStateSnapshot,
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
) -> Result<ValidatedShipModule, BridgeRpcError> {
    let ch = snap.characters.get(&char_id).ok_or_else(|| {
        not_active_ship_err(format!(
            "Character {char_id} record missing for ship {ship_id}"
        ))
    })?;
    if ship_id <= 0 && ch.active_ship_id <= 0 {
        return Err(not_active_ship_err(format!(
            "Character {char_id} has no active ship"
        )));
    }

    let Some(ship_item) = snap.items.get(&ship_id) else {
        return Err(ship_ownership_err(format!(
            "Ship {ship_id} is not owned by character {char_id}"
        )));
    };
    let ship_cat = ctx
        .sde
        .types
        .get(&ship_item.type_id)
        .map(|t| t.category_id)
        .unwrap_or(0);
    if ship_item.owner_id != char_id
        || ship_cat != 6
        || !matches!(ship_item.flag, InventoryFlag::None | InventoryFlag::Hangar)
    {
        return Err(ship_ownership_err(format!(
            "Ship {ship_id} is not owned by character {char_id}"
        )));
    }

    if ch.active_ship_id <= 0 || ch.active_ship_id != ship_id {
        return Err(not_active_ship_err(format!(
            "Ship {ship_id} is not character {char_id}'s active ship ({})",
            ch.active_ship_id
        )));
    }
    if session.ship_id.is_some_and(|sid| sid != ship_id) {
        return Err(not_active_ship_err(format!(
            "Session ship {:?} does not match active ship {ship_id}",
            session.ship_id
        )));
    }

    if ch.station_id.is_some() && ch.structure_id.is_some() {
        return Err(invalid_location_err(format!(
            "Character {char_id} has inconsistent station and structure location"
        )));
    }
    if session.station_id != ch.station_id
        || session.structure_id != ch.structure_id
        || session
            .solar_system_id
            .is_some_and(|sys_id| sys_id != ch.solar_system_id)
    {
        return Err(invalid_location_err(format!(
            "Session location does not match authoritative location for character {char_id}"
        )));
    }
    let dock_loc = ch.station_id.or(ch.structure_id);
    if let Some(dock_id) = dock_loc {
        if ship_item.location_id != dock_id {
            return Err(invalid_location_err(format!(
                "Ship {ship_id} is not at character {char_id}'s docked location {dock_id}"
            )));
        }
    } else if ch.solar_system_id == 0 || ship_item.location_id != i64::from(ch.solar_system_id) {
        return Err(invalid_location_err(format!(
            "Ship {ship_id} is not in character {char_id}'s solar system {}",
            ch.solar_system_id
        )));
    }

    let Some(mod_it) = is_valid_fitted_ship_module_in_snap(snap, ctx, char_id, ship_id, module_id)
    else {
        let raw_mod = snap.items.get(&module_id);
        let reason = match raw_mod {
            Some(m)
                if m.owner_id == char_id
                    && m.location_id == ship_id
                    && m.quantity == 1
                    && matches!(
                        ctx.sde
                            .types
                            .get(&m.type_id)
                            .map(|t| t.category_id)
                            .unwrap_or(0),
                        eve_sde::classification::cat_ids::MODULE
                            | eve_sde::classification::cat_ids::SUBSYSTEM
                    )
                    && matches!(
                        eve_sde::classification::classify_slot_flag(m.flag as u16),
                        eve_sde::classification::SlotKind::Rig
                            | eve_sde::classification::SlotKind::Subsystem
                    ) =>
            {
                format!(
                    "Module {module_id} in slot {} cannot be toggled online or offline on ship {ship_id}: rigs and subsystems cannot be toggled online or offline",
                    m.flag as u16
                )
            }
            _ => format!("Module {module_id} is not fitted on ship {ship_id}"),
        };
        return Err(module_not_fitted_err(
            ctx,
            char_id,
            ship_id,
            module_id,
            raw_mod,
            reason,
        ));
    };

    Ok(ValidatedShipModule {
        mod_type_id: mod_it.type_id,
        solar_system_id: ch.solar_system_id,
        is_docked: dock_loc.is_some(),
        is_burned: is_module_burned_out(ctx, Some(mod_it)),
    })
}

/// Pre-validated state computed read-only before taking a ship module offline (`#1351`).
pub(crate) struct PreparedTakeModuleOffline {
    fit: eve_dogma::ShipFittingEngine,
    mod_type_id: u32,
    was_active_type: Option<u32>,
    #[allow(dead_code)]
    offline_mod_ids: Vec<i64>,
}

fn fitting_validation_err_for_module(
    ctx: &ServerContext,
    ship_id: i64,
    module_id: i64,
    mod_type_id: u32,
    reason: String,
) -> BridgeRpcError {
    let module_name = (mod_type_id > 0)
        .then(|| ctx.sde.types.get(&mod_type_id))
        .flatten()
        .map(|t| t.name.as_str())
        .unwrap_or("Module");
    BridgeRpcError::fitting_validation_failed(
        Some(ship_id),
        Some(module_id),
        (mod_type_id > 0).then_some(i64::from(mod_type_id)),
        module_name,
        reason,
    )
}

/// Re-derives the live ship fitting and CPU/PG offline cascade directly from the commit
/// transaction snapshot (`ECO-97`) using [`ServerContext::build_ship_fitting_from_snapshot`] so
/// concurrent fitting changes, active states, loaded charges, stances, overload, and fresh skills
/// are evaluated identically to `get_or_rebuild_ship_fitting`.
#[allow(clippy::type_complexity)]
fn recompute_take_module_offline_in_snap(
    snap: &WorldStateSnapshot,
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    fallback_mod_type_id: u32,
    external: &crate::router::ShipFittingExternalInputs,
) -> Result<
    (
        eve_dogma::ShipFittingEngine,
        BTreeMap<u16, f64>,
        BTreeMap<u16, f64>,
        Vec<i64>,
    ),
    BridgeRpcError,
> {
    let (mut live_fit, auto_offlined) =
        ctx.build_ship_fitting_from_snapshot(snap, char_id, ship_id, external)?;
    let before_ship_attrs = snapshot_ship_fitting_attrs(ctx, &live_fit);
    let previously_not_offline: HashSet<i64> = live_fit
        .modules
        .values()
        .filter(|m| m.item_id != module_id && m.state != eve_dogma::ModuleState::Offline)
        .map(|m| m.item_id)
        .collect();
    if let Err(e) = live_fit.take_module_offline(module_id, &ctx.sde) {
        let eff_tid = live_fit
            .modules
            .get(&module_id)
            .map(|m| m.type_id)
            .filter(|&tid| tid > 0)
            .unwrap_or(fallback_mod_type_id);
        return Err(fitting_validation_err_for_module(
            ctx, ship_id, module_id, eff_tid, e,
        ));
    }
    let after_ship_attrs = snapshot_ship_fitting_attrs(ctx, &live_fit);
    let mut cascade_offline_ids: Vec<i64> = live_fit
        .modules
        .values()
        .filter(|m| {
            m.item_id != module_id
                && m.state == eve_dogma::ModuleState::Offline
                && (previously_not_offline.contains(&m.item_id)
                    || auto_offlined.contains(&m.item_id))
                && is_valid_fitted_ship_module_in_snap(snap, ctx, char_id, ship_id, m.item_id)
                    .is_some()
        })
        .map(|m| m.item_id)
        .collect();
    for mid in auto_offlined {
        if mid != module_id
            && is_valid_fitted_ship_module_in_snap(snap, ctx, char_id, ship_id, mid).is_some()
        {
            cascade_offline_ids.push(mid);
        }
    }
    cascade_offline_ids.sort_unstable();
    cascade_offline_ids.dedup();
    Ok((
        live_fit,
        before_ship_attrs,
        after_ship_attrs,
        cascade_offline_ids,
    ))
}

/// Validates active ship, location, DB-fitted slot, space burnout, active space cloak, and
/// fitting rules without mutating DB or actor cycle state so callers (like
/// `Deactivate(..., "online")`) never leave partial mutations.
pub(crate) async fn prepare_dogma_take_module_offline(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
) -> Result<PreparedTakeModuleOffline, BridgeRpcError> {
    let validated = ctx.db.with_snapshot(|s| {
        validate_ship_module_online_offline_in_snap(s, ctx, session, char_id, ship_id, module_id)
    })?;
    if validated.is_burned && !validated.is_docked {
        return Err(module_burned_out_err(format!(
            "Module {module_id} is burned out and cannot be offlined in space"
        )));
    }

    crate::services::inventory_fitting::fitting_module_cycles::enforce_space_active_cloak_module_guard(
        ctx, session, ship_id,
    )
    .await?;

    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id)?;
    let mod_type_id = fit.modules.get(&module_id).map(|m| m.type_id).unwrap_or(0);
    let was_active_type = fit
        .modules
        .get(&module_id)
        .filter(|m| {
            matches!(
                m.state,
                eve_dogma::ModuleState::Active | eve_dogma::ModuleState::Overloaded
            )
        })
        .map(|m| m.type_id);
    let previously_not_offline: HashSet<i64> = fit
        .modules
        .values()
        .filter(|m| m.item_id != module_id && m.state != eve_dogma::ModuleState::Offline)
        .map(|m| m.item_id)
        .collect();
    if let Err(e) = fit.take_module_offline(module_id, &ctx.sde) {
        let eff_mod_type_id = if mod_type_id > 0 {
            mod_type_id
        } else {
            validated.mod_type_id
        };
        return Err(fitting_validation_err_for_module(
            ctx,
            ship_id,
            module_id,
            eff_mod_type_id,
            e,
        ));
    }
    let offline_mod_ids = fit
        .modules
        .values()
        .filter(|m| {
            m.item_id != module_id
                && previously_not_offline.contains(&m.item_id)
                && m.state == eve_dogma::ModuleState::Offline
        })
        .map(|m| m.item_id)
        .collect();

    Ok(PreparedTakeModuleOffline {
        fit,
        mod_type_id,
        was_active_type,
        offline_mod_ids,
    })
}

async fn stop_cycles_before_offline_commit(
    ctx: &ServerContext,
    sys_opt: Option<&crate::system_actor::SystemHandle>,
    char_id: i64,
    ship_id: i64,
    primary_module_id: i64,
    module_ids: &[i64],
    stopped_mining_mods: &mut HashSet<i64>,
    stopped_actor_mods: &mut HashSet<(u32, i64)>,
    primary_rem_delay: &mut Option<f64>,
) -> Result<(), BridgeRpcError> {
    for &mid in module_ids {
        if !stopped_mining_mods.contains(&mid) {
            // Only mark stopped after mining deactivation succeeds; fail closed on `Some(Err)`.
            match crate::services::mining_cycle::deactivate(ctx, char_id, Some(ship_id), mid).await
            {
                Some(Err(err)) => return Err(err),
                None | Some(Ok(_)) => {
                    stopped_mining_mods.insert(mid);
                }
            }
        }
        if let Some(sys) = sys_opt {
            if stopped_actor_mods.contains(&(sys.solar_system_id, mid)) {
                continue;
            }
            match sys.remove_module_cycle(ship_id, mid).await {
                Ok(Some(rem_delay)) if mid == primary_module_id => {
                    *primary_rem_delay = Some(rem_delay);
                    stopped_actor_mods.insert((sys.solar_system_id, mid));
                }
                Ok(_) => {
                    stopped_actor_mods.insert((sys.solar_system_id, mid));
                }
                Err(err) => {
                    return Err(system_unavailable_err(format!(
                        "Failed to stop active cycle for module {mid} on ship {ship_id} before offlining: {err}"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Validates and derives the live cascade offline list from a read-only snapshot view.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn validate_and_derive_offline_cascade_in_snap(
    snap: &WorldStateSnapshot,
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    external: &crate::router::ShipFittingExternalInputs,
) -> Result<
    (
        ValidatedShipModule,
        eve_dogma::ShipFittingEngine,
        BTreeMap<u16, f64>,
        BTreeMap<u16, f64>,
        Vec<i64>,
        Option<u32>,
    ),
    BridgeRpcError,
> {
    let v =
        validate_ship_module_online_offline_in_snap(snap, ctx, session, char_id, ship_id, module_id)?;
    if v.is_burned && !v.is_docked {
        return Err(module_burned_out_err(format!(
            "Module {module_id} is burned out and cannot be offlined in space"
        )));
    }
    let (live_fit, before_attrs, after_attrs, live_offline_ids) =
        recompute_take_module_offline_in_snap(
            snap,
            ctx,
            char_id,
            ship_id,
            module_id,
            v.mod_type_id,
            external,
        )?;
    let commit_sys_id = session
        .solar_system_id
        .or((v.solar_system_id > 0).then_some(v.solar_system_id));
    Ok((
        v,
        live_fit,
        before_attrs,
        after_attrs,
        live_offline_ids,
        commit_sys_id,
    ))
}

/// Persists a validated `TakeModuleOffline` transition and emits cycle/EWAR/Godma updates.
pub(crate) async fn commit_dogma_take_module_offline(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    prepared: PreparedTakeModuleOffline,
) -> Result<PyRep, BridgeRpcError> {
    const MAX_OFFLINE_COMMIT_ATTEMPTS: u8 = 4;
    let PreparedTakeModuleOffline {
        fit,
        mod_type_id,
        was_active_type,
        offline_mod_ids: _,
    } = prepared;

    enum OfflineCommitOutcome {
        NeedsActorStop {
            stop_mod_ids: Vec<i64>,
            eff_sys_id: Option<u32>,
        },
        Committed {
            validated: ValidatedShipModule,
            live_fit: eve_dogma::ShipFittingEngine,
            before_ship_attrs: BTreeMap<u16, f64>,
            after_ship_attrs: BTreeMap<u16, f64>,
            committed_offline_ids: Vec<i64>,
        },
    }

    let mut stopped_mining_mods: HashSet<i64> = HashSet::new();
    let mut stopped_actor_mods: HashSet<(u32, i64)> = HashSet::new();
    let mut last_checked_absent_sys_id: Option<u32> = None;
    let mut primary_rem_delay: Option<f64> = None;
    let mut attempt = 0_u8;
    let (committed, live_fit, before_ship_attrs, after_ship_attrs, committed_offline_ids) = loop {
        if let Some(absent_sid) = last_checked_absent_sys_id {
            if ctx.systems.get_handle(absent_sid).is_some() {
                last_checked_absent_sys_id = None;
            }
        }
        let external = ctx.collect_ship_fitting_external_inputs(
            char_id,
            ship_id,
            fit.ship.type_id,
            &fit.gang_bursts,
        );
        // Attempt 0 runs read-only without acquiring the DB writer mutex because no cycles have
        // been stopped yet; subsequent attempts take `try_with_mut_snapshot` to commit atomically.
        let outcome = if attempt == 0 {
            ctx.db.with_snapshot(|snap| -> Result<OfflineCommitOutcome, BridgeRpcError> {
                let (_, _, _, _, live_offline_ids, commit_sys_id) =
                    validate_and_derive_offline_cascade_in_snap(
                        snap, ctx, session, char_id, ship_id, module_id, &external,
                    )?;
                let mut stop_mod_ids = Vec::with_capacity(1 + live_offline_ids.len());
                stop_mod_ids.push(module_id);
                stop_mod_ids.extend(live_offline_ids);
                Ok(OfflineCommitOutcome::NeedsActorStop {
                    stop_mod_ids,
                    eff_sys_id: commit_sys_id,
                })
            })?
        } else {
            ctx.db.try_with_mut_snapshot(
                |snap| -> Result<OfflineCommitOutcome, BridgeRpcError> {
                    // ECO-94 / ECO-97: validate and recompute the live cascade BEFORE stopping any
                    // mining or actor cycles so failed commits and resolved cascades never kill live cycles.
                    let (v, live_fit, before_attrs, after_attrs, live_offline_ids, commit_sys_id) =
                        validate_and_derive_offline_cascade_in_snap(
                            snap, ctx, session, char_id, ship_id, module_id, &external,
                        )?;
                    let mut missing = Vec::new();
                    for mid in std::iter::once(module_id).chain(live_offline_ids.iter().copied()) {
                        if !stopped_mining_mods.contains(&mid)
                            || commit_sys_id.is_some_and(|sid| {
                                last_checked_absent_sys_id != Some(sid)
                                    && !stopped_actor_mods.contains(&(sid, mid))
                            })
                        {
                            missing.push(mid);
                        }
                    }
                    if !missing.is_empty() {
                        if attempt + 1 >= MAX_OFFLINE_COMMIT_ATTEMPTS {
                            let msg = format!(
                                "Ship {ship_id} fitting changed concurrently while stopping cycles for module {module_id}; please retry"
                            );
                            return Err(BridgeRpcError::with_client_error(
                                "FittingConflictRetry",
                                msg.clone(),
                                ClientError::CustomInfo(msg),
                            ));
                        }
                        return Ok(OfflineCommitOutcome::NeedsActorStop {
                            stop_mod_ids: missing,
                            eff_sys_id: commit_sys_id,
                        });
                    }
                    snap.module_online_states.insert(module_id, false);
                    snap.clear_module_active_state(module_id);
                    ServerContext::clear_persisted_module_overload(snap, ship_id, module_id);
                    for &mid in &live_offline_ids {
                        snap.module_online_states.insert(mid, false);
                        snap.clear_module_active_state(mid);
                        ServerContext::clear_persisted_module_overload(snap, ship_id, mid);
                    }
                    if snap
                        .sov_runtime
                        .entosis_active_links
                        .get(&ship_id)
                        .is_some_and(|l| {
                            l.module_id == module_id || live_offline_ids.contains(&l.module_id)
                        })
                    {
                        if let Some(link) = snap.sov_runtime.entosis_active_links.remove(&ship_id) {
                            snap.sov_runtime
                                .entosis_target_cycles
                                .remove(&(link.target_id, ship_id));
                        }
                    }
                    Ok(OfflineCommitOutcome::Committed {
                        validated: v,
                        live_fit,
                        before_ship_attrs: before_attrs,
                        after_ship_attrs: after_attrs,
                        committed_offline_ids: live_offline_ids,
                    })
                },
            )?
        };
        match outcome {
            OfflineCommitOutcome::NeedsActorStop {
                stop_mod_ids,
                eff_sys_id,
            } => {
                let sys_opt = eff_sys_id.and_then(|sys_id| ctx.systems.get_handle(sys_id));
                if eff_sys_id.is_some() && sys_opt.is_none() {
                    last_checked_absent_sys_id = eff_sys_id;
                }
                stop_cycles_before_offline_commit(
                    ctx,
                    sys_opt.as_ref(),
                    char_id,
                    ship_id,
                    module_id,
                    &stop_mod_ids,
                    &mut stopped_mining_mods,
                    &mut stopped_actor_mods,
                    &mut primary_rem_delay,
                )
                .await?;
                attempt += 1;
            }
            OfflineCommitOutcome::Committed {
                validated,
                live_fit,
                before_ship_attrs,
                after_ship_attrs,
                committed_offline_ids,
            } => break (validated, live_fit, before_ship_attrs, after_ship_attrs, committed_offline_ids),
        }
    };

    // Immediately drop cached fit before post-commit sweeps so concurrent `Activate` sees offline state.
    ctx.invalidate_ship_fitting_cache_only(ship_id);

    if let Some(m_tid) = was_active_type {
        let mod_state = live_fit.build_effective_module_state(module_id, m_tid, false, &ctx.sde);
        let react_delay_ms = mod_state.get_attribute(ATTR_REACTIVATION_DELAY, &ctx.sde);
        if react_delay_ms > 0.0 {
            ctx.record_module_reactivation_delay(ship_id, module_id, react_delay_ms / 1000.0);
        }
    }
    let mut cleanup_mods = Vec::with_capacity(1 + committed_offline_ids.len());
    cleanup_mods.push(module_id);
    cleanup_mods.extend(committed_offline_ids.iter().copied());
    let eff_sys_id = session
        .solar_system_id
        .or((committed.solar_system_id > 0).then_some(committed.solar_system_id));
    let eff_sys_handle = eff_sys_id.and_then(|sys_id| ctx.systems.get_handle(sys_id));
    // Post-commit idempotent cycle cleanup closes any TOCTOU window where an `Activate` started a
    // cycle between pre-commit stop and the DB commit (`GH1509-T1-R3-02`).
    for &mid in &cleanup_mods {
        if let Some(Err(err)) =
            crate::services::mining_cycle::deactivate(ctx, char_id, Some(ship_id), mid).await
        {
            tracing::warn!(
                char_id,
                ship_id,
                module_id = mid,
                code = %err.code,
                error = %err.message,
                "TakeModuleOffline post-commit mining cycle cleanup failed"
            );
        }
        if let Some(ref sys) = eff_sys_handle {
            match sys.remove_module_cycle(ship_id, mid).await {
                Ok(Some(rem_delay)) if mid == module_id && primary_rem_delay.is_none() => {
                    primary_rem_delay = Some(rem_delay);
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        char_id,
                        ship_id,
                        module_id = mid,
                        error = %err,
                        "TakeModuleOffline post-commit actor cycle cleanup failed"
                    );
                }
            }
        }
        if let Some(sys_id) = eff_sys_id {
            ctx.systems
                .unregister_external_active_module(sys_id, ship_id, mid);
        } else {
            ctx.systems
                .unregister_external_active_module_in_loaded_systems(ship_id, mid);
        }
    }
    ctx.invalidate_and_push_fit(ship_id);
    let mut affected_ewar = Vec::new();
    for &mid in &cleanup_mods {
        affected_ewar.extend(flush_module_ewar_end(
            ctx,
            char_id,
            eff_sys_id,
            ship_id,
            mid,
        ));
        crate::services::tactical_modules::remove_projected_remote_assistance(ctx, ship_id, mid);
    }
    if let Some(rem_delay) = primary_rem_delay.filter(|d| *d > 0.0) {
        let is_cycle_gated = ctx
            .sde
            .types
            .get(&committed.mod_type_id)
            .is_some_and(|t| {
                crate::services::inventory_fitting::fitting_module_cycles::is_cycle_gated_module_group(t.group_id)
            });
        if is_cycle_gated {
            ctx.record_module_reactivation_delay(ship_id, module_id, rem_delay);
        }
    }
    if let Some(sys) = eff_sys_id.and_then(|sys_id| ctx.systems.get_handle(sys_id)) {
        for tid in affected_ewar {
            let tp_mult = ctx.effective_target_painter_multiplier(tid);
            sys.try_recompute_combat_attributes(tid, move |t_cs| {
                t_cs.tp_sig_multiplier = (tp_mult > 1.0 + 1e-6).then_some(tp_mult);
            });
        }
    }

    if ctx
        .notify_module_online_state(char_id, module_id, false)
        .is_empty()
    {
        tracing::debug!(
            char_id,
            ship_id,
            module_id,
            "TakeModuleOffline emitted 0 online-state notifications (no active listener)"
        );
    }
    emit_ship_fitting_attr_changes(ctx, char_id, ship_id, &before_ship_attrs, &after_ship_attrs);
    let eff_tid = if mod_type_id > 0 {
        mod_type_id
    } else {
        committed.mod_type_id
    };
    if eff_tid > 0 {
        let eff_id = ctx
            .effect_id_for_module(eff_tid, Some("online"))
            .unwrap_or(i64::from(EFFECT_ONLINE)) as i32;
        if ctx
            .notify_godma_ship_effect(
                NotificationTarget::Character(char_id),
                module_id,
                eff_id,
                false,
                0,
                0,
            )
            .is_empty()
        {
            tracing::debug!(
                char_id,
                ship_id,
                module_id,
                eff_id,
                "TakeModuleOffline emitted 0 OnGodmaShipEffect notifications"
            );
        }
    }

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("online", PyRep::Bool(false)),
    ]))
}

/// Extracted `dogmaIM.SetModuleOnline` handler updating online state and emitting
/// `OnModuleAttributeChanges` and `OnGodmaShipEffect` without re-priming `effectsByItemEffect` (`#1073`).
pub async fn handle_dogma_set_module_online(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (ship_id, module_id) = parse_ship_and_module_ids(ctx, session, char_id, args);
    if ctx.db.with_snapshot(|s| s.structures.contains_key(&ship_id)) {
        return crate::services::station_structure::structure_lifecycle_rpc::handle_structure_module_online(
            ctx, session, ship_id, module_id, true,
        );
    }

    let validated = ctx.db.with_snapshot(|s| {
        validate_ship_module_online_offline_in_snap(s, ctx, session, char_id, ship_id, module_id)
    })?;
    if validated.is_burned && !validated.is_docked {
        return Err(module_burned_out_err(format!(
            "Module {module_id} is burned out and cannot be onlined in space"
        )));
    }

    crate::services::inventory_fitting::fitting_module_cycles::enforce_space_active_cloak_module_guard(
        ctx, session, ship_id,
    )
    .await?;

    if !validated.is_docked {
        enforce_space_online_capacitor(
            ctx,
            char_id,
            ship_id,
            validated.solar_system_id,
            "SetModuleOnline",
        )
        .await?;
    }

    let mut fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id)?;
    let before_ship_attrs = snapshot_ship_fitting_attrs(ctx, &fit);
    if let Err(e) = fit.set_module_online(module_id, &ctx.sde) {
        if e.starts_with("ModuleBurnedOut") {
            return Err(module_burned_out_err(e));
        }
        let eff_mod_type_id = fit
            .modules
            .get(&module_id)
            .map(|m| m.type_id)
            .unwrap_or(validated.mod_type_id);
        return Err(fitting_validation_err_for_module(
            ctx,
            ship_id,
            module_id,
            eff_mod_type_id,
            e,
        ));
    }
    let after_ship_attrs = snapshot_ship_fitting_attrs(ctx, &fit);
    let committed_mod_type_id = ctx.db.try_with_mut_snapshot(|snap| {
        let committed = validate_ship_module_online_offline_in_snap(
            snap, ctx, session, char_id, ship_id, module_id,
        )?;
        if committed.is_burned && !committed.is_docked {
            return Err(module_burned_out_err(format!(
                "Module {module_id} is burned out and cannot be onlined in space"
            )));
        }
        snap.module_online_states.insert(module_id, true);
        Ok(committed.mod_type_id)
    })?;
    ctx.invalidate_and_push_fit(ship_id);

    if ctx
        .notify_module_online_state(char_id, module_id, true)
        .is_empty()
    {
        tracing::debug!(
            char_id,
            ship_id,
            module_id,
            "SetModuleOnline emitted 0 online-state notifications (no active listener)"
        );
    }
    emit_ship_fitting_attr_changes(ctx, char_id, ship_id, &before_ship_attrs, &after_ship_attrs);
    let eff_tid = if committed_mod_type_id > 0 {
        committed_mod_type_id
    } else {
        validated.mod_type_id
    };
    if eff_tid > 0 {
        let eff_id = ctx
            .effect_id_for_module(eff_tid, Some("online"))
            .unwrap_or(i64::from(EFFECT_ONLINE)) as i32;
        if ctx
            .notify_godma_ship_effect(
                NotificationTarget::Character(char_id),
                module_id,
                eff_id,
                true,
                0,
                0,
            )
            .is_empty()
        {
            tracing::debug!(
                char_id,
                ship_id,
                module_id,
                eff_id,
                "SetModuleOnline emitted 0 OnGodmaShipEffect notifications"
            );
        }
    }

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("online", PyRep::Bool(true)),
    ]))
}

/// Extracted `dogmaIM.TakeModuleOffline` handler emitting online/overload/EWAR end updates
/// without flushing the fitted module from client `godma.invitems`.
pub async fn handle_dogma_take_module_offline(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let (ship_id, module_id) = parse_ship_and_module_ids(ctx, session, char_id, args);
    if ctx.db.with_snapshot(|s| s.structures.contains_key(&ship_id)) {
        return crate::services::station_structure::structure_lifecycle_rpc::handle_structure_module_online(
            ctx, session, ship_id, module_id, false,
        );
    }
    let prepared =
        prepare_dogma_take_module_offline(ctx, session, char_id, ship_id, module_id).await?;
    commit_dogma_take_module_offline(ctx, session, char_id, ship_id, module_id, prepared).await
}

#[cfg(test)]
#[path = "fitting_module_online_tests.rs"]
mod fitting_module_online_tests;
