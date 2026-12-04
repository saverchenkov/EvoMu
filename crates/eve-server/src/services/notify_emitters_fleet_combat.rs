//! Batch 30 state-backed notification emitters matching V24 client payload shapes.
//!
//! Covers:
//! - `notify:OnOperationReplayed`
//! - `notify:OnUiRevealForced`
//! - `notify:OnPasswordChanged`
//! - `notify:OnInvalidateCacheForLocations`
//! - `notify:OnMultiEvent`
//! - `notify:OnSolarSystemLPChange`
//! - `notify:OnVictoryPointStateUpdated`
//! - `notify:OnWeaponsTimerUpdate`
//! - `notify:OnPvpTimerUpdate`
//! - `notify:OnCriminalTimerUpdate`
//! - `notify:OnSystemCriminalFlagUpdates`
//! - `notify:OnShipDeath`

#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    BallparkScene, OnCriminalTimerUpdate, OnFleetStateChange, OnInvalidateCacheForLocations,
    OnOperationReplayed, OnPasswordChanged, OnPvpTimerUpdate, OnShipDeath, OnSolarSystemLPChange,
    OnUiRevealForced, OnVictoryPointStateUpdated, OnWeaponsTimerUpdate,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_db::clock::SimFileTime;
use eve_proto::PyRep;
use eve_sde::TypeId;

/// Emits `OnOperationReplayed(categoryID, operationID)` (`2` args, `id_type = "charid"`).
/// Emitter for notify:OnOperationReplayed
pub fn emit_operation_replayed(ctx: &ServerContext, char_id: i64, cat_id: i64, op_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnOperationReplayed {
            category_id: cat_id,
            operation_id: op_id,
        },
    );
}

/// Emits `OnUiRevealForced()` (`0` args, `id_type = "charid"`).
/// Emitter for notify:OnUiRevealForced
pub fn emit_ui_reveal_forced(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(NotificationTarget::Character(char_id), OnUiRevealForced {});
}

/// Emits `OnPasswordChanged(which, containerItem)` (`2` args, `id_type = "charid"`).
/// Emitter for notify:OnPasswordChanged
pub fn emit_password_changed(
    ctx: &ServerContext,
    char_id: i64,
    which: i64,
    container_id: i64,
    type_id: TypeId,
) {
    let container_item = PyRep::keyval([
        ("itemID", PyRep::Integer(container_id)),
        ("typeID", PyRep::Integer(i64::from(type_id))),
    ]);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnPasswordChanged {
            which,
            container_item,
        },
    );
}

/// Emits `OnInvalidateCacheForLocations(locationIDs)` (`1` arg, `id_type = "charid"`).
/// Emitter for notify:OnInvalidateCacheForLocations
pub fn emit_invalidate_cache_for_locations(
    ctx: &ServerContext,
    target: NotificationTarget,
    location_ids: &[i64],
) {
    if location_ids.is_empty() {
        return;
    }
    ctx.emit_typed(
        target,
        OnInvalidateCacheForLocations {
            location_ids: location_ids.to_vec(),
        },
    );
}

/// Emits `OnMultiEvent(events)` (`1` arg, `id_type = "charid"`).
/// Emitter for notify:OnMultiEvent
pub fn emit_multi_event(ctx: &ServerContext, char_id: i64, events: &[(&str, i64, &str)]) {
    if !events.is_empty() {
        let _ = ctx.notify_target_events(char_id, events);
    }
}

/// Emits `OnSolarSystemLPChange(oldPoints, newPoints)` (`2` args, `id_type = "solarsystemid"`).
/// Emitter for notify:OnSolarSystemLPChange
pub fn emit_solar_system_lp_change(
    ctx: &ServerContext,
    sys_id: u32,
    old_points: i64,
    new_points: i64,
) {
    if old_points == new_points {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnSolarSystemLPChange {
            old_points,
            new_points,
        },
    );
}

/// Emits `OnVictoryPointStateUpdated(solarsystemID, newVictoryPointState)` (`2` args, `id_type = "solarsystemid"`).
/// Emitter for notify:OnVictoryPointStateUpdated
pub fn emit_victory_point_state_updated(
    ctx: &ServerContext,
    sys_id: u32,
    new_vp: i64,
    contested: f64,
    threshold_i: i64,
) {
    let vp_state = PyRep::keyval([
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
        ("victoryPoints", PyRep::Integer(new_vp)),
        ("contestedPercentage", PyRep::Real(contested)),
        ("threshold", PyRep::Integer(threshold_i)),
    ]);
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnVictoryPointStateUpdated {
            solar_system_id: i64::from(sys_id),
            new_victory_point_state: vp_state,
        },
    );
}

/// Emits `OnWeaponsTimerUpdate(state, expiryTime)` (`2` args, `id_type = "charid"`).
/// Emitter for notify:OnWeaponsTimerUpdate
pub fn emit_weapons_timer_update(
    ctx: &ServerContext,
    char_id: i64,
    state_code: i64,
    expiry_time: Option<SimFileTime>,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnWeaponsTimerUpdate {
            state: state_code,
            expiry_time,
            do_alert: None,
        },
    );
}

/// Emits `OnPvpTimerUpdate(state, expiryTime)` (`2` args, `id_type = "charid"`).
/// Emitter for notify:OnPvpTimerUpdate
pub fn emit_pvp_timer_update(
    ctx: &ServerContext,
    char_id: i64,
    state_code: i64,
    expiry_time: Option<SimFileTime>,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnPvpTimerUpdate {
            state: state_code,
            expiry_time,
            do_alert: None,
        },
    );
}

/// Emits `OnCriminalTimerUpdate(state, expiryTime)` (`2` args, `id_type = "charid"`).
/// Emitter for notify:OnCriminalTimerUpdate
pub fn emit_criminal_timer_update(
    ctx: &ServerContext,
    char_id: i64,
    state_code: i64,
    expiry_time: Option<SimFileTime>,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnCriminalTimerUpdate {
            state: state_code,
            expiry_time,
            do_alert: None,
        },
    );
}

/// Emits `OnSystemCriminalFlagUpdates(newIdles, newSuspects, newCriminals)` (`3` args, `id_type = "solarsystemid"`).
/// Emitter for notify:OnSystemCriminalFlagUpdates
pub fn emit_system_criminal_flag_updates(
    ctx: &ServerContext,
    sys_id: u32,
    new_idles: &[i64],
    new_suspects: &[i64],
    new_criminals: &[i64],
) {
    if !new_idles.is_empty() || !new_suspects.is_empty() || !new_criminals.is_empty() {
        let _ = ctx.notify_system_criminal_flag_updates(sys_id, new_idles, new_suspects, new_criminals);
    }
}

/// Emits `OnShipDeath()` (`0` args, `id_type = "charid"`) and records AIR `destruction`
/// when the destroyed hull is a non-capsule, non-corvette capsuleer ship (`group_id` not `29 | 237`).
pub fn emit_ship_death_with_type(
    ctx: &ServerContext,
    char_id: i64,
    destroyed_ship_type_id: Option<u32>,
) {
    if char_id <= 0 {
        return;
    }
    let resolved_ship_type_opt = destroyed_ship_type_id.or_else(|| {
        ctx.db.with_snapshot(|snap| {
            snap.combat_crimewatch_state
                .detailed_killmails
                .values()
                .filter(|dkm| dkm.victim_character_id == char_id)
                .max_by_key(|dkm| dkm.kill_id)
                .map(|dkm| dkm.victim_ship_type_id)
        })
    });
    if let Some(ship_type_id) = resolved_ship_type_opt {
        let is_pod_or_corvette = ctx
            .sde
            .types
            .get(&ship_type_id)
            .is_some_and(|t| matches!(t.group_id, 29 | 237));
        if ship_type_id != 670 && ship_type_id != 33_328 && !is_pod_or_corvette {
            crate::services::quasar_career_goals::record_career_sub_kind(
                ctx,
                char_id,
                "destruction",
                None,
                1,
            );
        }
    }
    ctx.emit_typed(NotificationTarget::Character(char_id), OnShipDeath {});
}

/// Emits `OnShipDeath()` (`0` args, `id_type = "charid"`).
/// Emitter for notify:OnShipDeath
pub fn emit_ship_death(ctx: &ServerContext, char_id: i64) {
    emit_ship_death_with_type(ctx, char_id, None);
}

/// Fleet options as `FleetSvc.Clear` initialises them: `KeyVal(isFreeMove, isRegistered, autoJoinSquadID)`.
pub(crate) fn options_keyval(free_move: bool, registered: bool, auto_join: Option<i64>) -> PyRep {
    PyRep::keyval([
        ("isFreeMove", PyRep::Bool(free_move)),
        ("isRegistered", PyRep::Bool(registered)),
        (
            "autoJoinSquadID",
            auto_join.map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
    ])
}

/// Hydrates the in-memory fleet watchlist cache from the persisted database snapshot once.
pub fn ensure_fleet_watchlist_loaded(ctx: &ServerContext) {
    {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        if ex.watchlist_loaded {
            return;
        }
        ex.watchlist_loaded = true;
    }
    let persisted = ctx.db.with_snapshot(|snap| {
        (!snap.fleet_and_social_ops.fleet_watchlist.is_empty())
            .then(|| snap.fleet_and_social_ops.fleet_watchlist.clone())
    });
    if let Some(map) = persisted {
        let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        for (wid, set) in map {
            ex.watchlist.entry(wid).or_insert(set);
        }
    }
}

/// Builds the `OnFleetStateChange` `KeyVal` payload (`targetTags`, `options`, damage state).
pub fn build_fleet_state_keyval(
    ctx: &ServerContext,
    fleet_id: Option<i64>,
    target_char_id: i64,
    shield_ratio: f64,
    armor_ratio: f64,
    hull_ratio: f64,
) -> PyRep {
    let (tags_dict, auto_join) = {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        let tags = fleet_id
            .and_then(|fid| ex.target_tags.get(&fid))
            .map(|m| {
                m.iter()
                    .map(|(&tid, tag)| (PyRep::Integer(tid), PyRep::String(tag.clone())))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let aj = fleet_id
            .and_then(|fid| ex.auto_join_squads.get(&fid))
            .copied()
            .flatten();
        (tags, aj)
    };
    let (free_move, registered) = fleet_id
        .and_then(|fid| {
            ctx.db
                .with_snapshot(|snap| snap.fleets.get(&fid).map(|f| (f.free_move, f.is_registered)))
        })
        .unwrap_or((false, false));
    PyRep::keyval([
        ("targetTags", PyRep::Dict(tags_dict)),
        ("options", options_keyval(free_move, registered, auto_join)),
        ("characterID", PyRep::Integer(target_char_id)),
        ("shieldRatio", PyRep::Real(shield_ratio)),
        ("armorRatio", PyRep::Real(armor_ratio)),
        ("hullRatio", PyRep::Real(hull_ratio)),
        (
            "damageState",
            PyRep::Dict(vec![(
                PyRep::Integer(target_char_id),
                PyRep::Tuple(vec![
                    PyRep::Real(shield_ratio),
                    PyRep::Real(armor_ratio),
                    PyRep::Real(hull_ratio),
                ]),
            )]),
        ),
    ])
}

/// Streams damage updates (`OnFleetStateChange`) to characters watching `target_char_id`.
pub fn stream_fleet_watchlist_damage(
    ctx: &ServerContext,
    target_char_id: i64,
    shield_ratio: f64,
    armor_ratio: f64,
    hull_ratio: f64,
) {
    ensure_fleet_watchlist_loaded(ctx);
    let watchers: Vec<i64> = {
        let ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
        ex.watchlist
            .iter()
            .filter_map(|(&watcher_id, targets)| {
                if targets.contains(&target_char_id) {
                    Some(watcher_id)
                } else {
                    None
                }
            })
            .collect()
    };
    if watchers.is_empty() {
        return;
    }
    let (fleet_id, target_space_sys, valid_watchers) = ctx.db.with_snapshot(|snap| {
        let ch_opt = snap.characters.get(&target_char_id);
        let space_sys = ch_opt.and_then(|_| ctx.space_char_sys_in_snapshot(snap, target_char_id));
        let fid_opt = snap
            .fleets
            .values()
            .find(|f| f.members.contains(&target_char_id) || f.member_details.contains_key(&target_char_id))
            .map(|f| f.fleet_id);
        let valid: Vec<i64> = if space_sys.is_some() {
            if let Some(fid) = fid_opt {
                if let Some(f) = snap.fleets.get(&fid) {
                    watchers
                        .into_iter()
                        .filter(|wid| f.members.contains(wid) || f.member_details.contains_key(wid))
                        .collect()
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        (fid_opt, space_sys, valid)
    });
    let Some(target_sys) = target_space_sys else {
        return;
    };
    if valid_watchers.is_empty() {
        return;
    }
    let Some(fleet_scene) = BallparkScene::try_solar_system(target_sys) else {
        return;
    };
    let fleet_state = build_fleet_state_keyval(
        ctx,
        fleet_id,
        target_char_id,
        shield_ratio,
        armor_ratio,
        hull_ratio,
    );
    for watcher_id in valid_watchers {
        ctx.emit_typed_in_ballpark(
            NotificationTarget::Character(watcher_id),
            fleet_scene,
            OnFleetStateChange {
                fleet_state: fleet_state.clone(),
            },
        );
    }
}

/// Clears any fleet target tags associated with `target_id` upon target destruction (`feat:fleet.target-tagging`).
pub fn clear_destroyed_target_tag(ctx: &ServerContext, target_id: i64) {
    let affected_fleets: Vec<(i64, i64)> = {
        let modified_fleets: Vec<i64> = {
            let mut ex = ctx.fleet_extras.lock().unwrap_or_else(|e| e.into_inner());
            let mut modified = Vec::new();
            for (&fleet_id, tags) in ex.target_tags.iter_mut() {
                if tags.remove(&target_id).is_some() {
                    modified.push(fleet_id);
                }
            }
            modified
        };
        if modified_fleets.is_empty() {
            Vec::new()
        } else {
            ctx.db.with_snapshot(|snap| {
                modified_fleets
                    .into_iter()
                    .map(|fleet_id| {
                        let boss_id = snap.fleets.get(&fleet_id).map(|f| f.boss_id).unwrap_or(0);
                        (fleet_id, boss_id)
                    })
                    .collect()
            })
        }
    };
    for (fleet_id, boss_id) in affected_fleets {
        let fleet_state = build_fleet_state_keyval(ctx, Some(fleet_id), boss_id, 1.0, 1.0, 1.0);
        ctx.emit_typed_with_id_type(
            NotificationTarget::Fleet(fleet_id),
            "fleetid",
            OnFleetStateChange { fleet_state },
        );
    }
}

#[cfg(test)]
#[path = "notify_emitters_fleet_combat_tests.rs"]
mod notify_emitters_fleet_combat_tests;

