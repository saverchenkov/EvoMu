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
    OnCriminalTimerUpdate, OnInvalidateCacheForLocations, OnOperationReplayed, OnPasswordChanged,
    OnPvpTimerUpdate, OnShipDeath, OnSolarSystemLPChange, OnUiRevealForced,
    OnVictoryPointStateUpdated, OnWeaponsTimerUpdate,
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

#[cfg(test)]
#[path = "notify_emitters_fleet_combat_tests.rs"]
mod notify_emitters_fleet_combat_tests;

