//! `encounter_surveillance_system` — Encounter Surveillance System (`essMgr`) cache priming and handlers.

use crate::router::ServerContext;
use crate::services::combat_crimewatch::{char_safety_level, SafetyLevel};
use crate::services::combat_crimewatch::crimewatch_timers::emit_crimewatch_timer_notifications;
use crate::services::space_destiny::get_ess_reserve_pulses;
use eve_db::{InventoryFlag, IskCents};
use eve_destiny::MovementMode;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{classify_system, SystemClass};

fn is_ess_eligible_nullsec_system(sde: &eve_sde::SdeRegistry, sys_id: u32) -> bool {
    sde.solar_systems.contains_key(&sys_id)
        && matches!(
            classify_system(sde, sys_id),
            SystemClass::NullSec
                | SystemClass::Pochven
                | SystemClass::Zarzakh
                | SystemClass::Special
        )
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum EssQuadrant {
    Nw,
    Ne,
    Se,
    Sw,
}

fn system_ess_quadrant(sde: &eve_sde::SdeRegistry, sys_id: u32) -> EssQuadrant {
    let Some(sys) = sde.solar_systems.get(&sys_id) else {
        return EssQuadrant::Nw;
    };
    match sys.region_id {
        // SCC North-West Encounter Surveillance Quadrant (+ adjacent NPC null)
        10_000_003 | 10_000_010 | 10_000_023 | 10_000_034 | 10_000_035 | 10_000_045
        | 10_000_046 | 10_000_051 | 10_000_055 | 10_000_058 | 10_000_015 | 10_000_041
        | 10_000_057 => EssQuadrant::Nw,
        // SCC North-East Encounter Surveillance Quadrant
        10_000_007 | 10_000_013 | 10_000_018 | 10_000_021 | 10_000_027 | 10_000_040
        | 10_000_053 | 10_000_066 => EssQuadrant::Ne,
        // SCC South-East Encounter Surveillance Quadrant (+ adjacent NPC null)
        10_000_005 | 10_000_006 | 10_000_008 | 10_000_009 | 10_000_025 | 10_000_029
        | 10_000_061 | 10_000_062 | 10_000_011 | 10_000_012 => EssQuadrant::Se,
        // SCC South-West Encounter Surveillance Quadrant (+ adjacent NPC null)
        10_000_014 | 10_000_031 | 10_000_039 | 10_000_047 | 10_000_050 | 10_000_056
        | 10_000_059 | 10_000_060 | 10_000_063 | 10_000_022 => EssQuadrant::Sw,
        _ => match (sys.galactic_pos_ly[0] > 0.0, sys.galactic_pos_ly[2] >= 0.0) {
            (false, true) => EssQuadrant::Nw,
            (true, true) => EssQuadrant::Ne,
            (true, false) => EssQuadrant::Se,
            (false, false) => EssQuadrant::Sw,
        },
    }
}

fn ess_key_quadrant_and_duration(type_id: u32) -> Option<(EssQuadrant, u64)> {
    match type_id {
        57714 => Some((EssQuadrant::Nw, 15)),
        57715 => Some((EssQuadrant::Nw, 45)),
        57716 => Some((EssQuadrant::Ne, 15)),
        57719 => Some((EssQuadrant::Ne, 45)),
        57717 => Some((EssQuadrant::Se, 15)),
        57718 => Some((EssQuadrant::Se, 45)),
        57720 => Some((EssQuadrant::Sw, 15)),
        57721 => Some((EssQuadrant::Sw, 45)),
        _ => None,
    }
}

fn select_ess_reserve_key_inner<'a, F>(
    sde: &eve_sde::SdeRegistry,
    items: impl Iterator<Item = &'a eve_db::InventoryItemRecord>,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    target_arg: Option<i64>,
    mut extra_filter: F,
) -> Result<(i64, u32, u64), BridgeRpcError>
where
    F: FnMut(&eve_db::InventoryItemRecord) -> bool,
{
    let sys_quad = system_ess_quadrant(sde, sys_id);
    let mut saw_wrong_quadrant_key = false;
    let mut matching: Vec<(i64, u32, u64)> = Vec::new();
    for i in items {
        if i.owner_id != char_id
            || i.location_id != ship_id
            || i.flag != InventoryFlag::Cargo
            || i.quantity < 1
        {
            continue;
        }
        if let Some(target_iid) = target_arg {
            if i.item_id != target_iid && i.type_id as i64 != target_iid {
                continue;
            }
        }
        let is_sde_ess_key_group = sde
            .types
            .get(&i.type_id)
            .is_some_and(|t| t.group_id == 4102);
        let Some((key_quad, dur_mins)) = ess_key_quadrant_and_duration(i.type_id) else {
            let _ = is_sde_ess_key_group;
            continue;
        };
        if !extra_filter(i) {
            continue;
        }
        if key_quad != sys_quad {
            saw_wrong_quadrant_key = true;
            continue;
        }
        matching.push((i.item_id, i.type_id, dur_mins));
    }
    matching.sort_by_key(|&(iid, _, _)| iid);
    if let Some(found) = matching.first().copied() {
        return Ok(found);
    }
    if saw_wrong_quadrant_key {
        Err(BridgeRpcError {
            code: "EssReserveKeyWrongQuadrant".into(),
            message: format!(
                "ESS Reserve Security Key quadrant does not match solar system {sys_id}"
            ),
            client_error: None,
        })
    } else {
        Err(BridgeRpcError {
            code: "MissingEssReserveSecurityKey".into(),
            message: "Unlocking the ESS Reserve Bank requires a matching-quadrant ESS Reserve Security Key (type 57714..57721) in active ship cargo".into(),
            client_error: None,
        })
    }
}

/// Selects and validates an ESS Reserve Security Key (`57714..=57721`) in `ship_id` cargo against
/// `validate_item_for_consumption` (`ExactBlueprintOrSingleton`, `reject_blueprint_copy: true`) so
/// BPCs, courier items, mutated items, insured items, and locked stacks never shadow valid keys.
pub(crate) fn select_valid_ess_reserve_key_in_cargo(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    target_arg: Option<i64>,
) -> Result<(i64, u32, u64), BridgeRpcError> {
    select_ess_reserve_key_inner(sde, snap.items.values(), char_id, ship_id, sys_id, target_arg, |i| {
        let key_opts = eve_db::ConsumeExactOptions {
            reject_blueprint_copy: true,
            active_ship_id: Some(ship_id),
            ..eve_db::ConsumeExactOptions::for_owner_exact(
                Some(char_id),
                i.owner_id,
                eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
            )
        };
        snap.validate_item_for_consumption(i, &key_opts).is_ok()
    })
}

/// Validates and selects an ESS Reserve Security Key (`57714..=57721`, group `4102`) in `ship_id`
/// cargo matching `sys_id`'s SCC quadrant. Never accepts non-key cargo items even when `target_arg` is provided.
#[cfg(test)]
pub(crate) fn select_ess_reserve_key_in_cargo<'a>(
    sde: &eve_sde::SdeRegistry,
    items: impl Iterator<Item = &'a eve_db::InventoryItemRecord>,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    target_arg: Option<i64>,
) -> Result<(i64, u32, u64), BridgeRpcError> {
    select_ess_reserve_key_inner(sde, items, char_id, ship_id, sys_id, target_arg, |_| true)
}

/// Canonical cache priming structure for system ESS reserve and main banks.
///
/// Returns the expected cache priming structure for system ESS reserve and main banks
/// as consumed by `eve/client/script/ui/shared/dynamicResource/dynamicResourceSvc.pyj`.
pub fn prime_cache_result(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    ServerContext::require_character(session)?;

    // Accept optional solarSystemID in args[0], defaulting to session.solar_system_id
    let sys_id = args
        .first()
        .and_then(|a| match a {
            PyRep::Integer(v) => u32::try_from(*v).ok(),
            _ => None,
        })
        .or(session.solar_system_id);

    let Some(sys_id) = sys_id else {
        return Ok(PyRep::None);
    };

    if !is_ess_eligible_nullsec_system(&ctx.sde, sys_id) {
        return Ok(PyRep::None);
    }

    let now_u = ctx.now_unix();
    let rep = ctx.db.with_snapshot(|snap| {
        let Some(st) = snap.system_states.get(&sys_id) else {
            return PyRep::None;
        };
        let rt_until = snap
            .combat_crimewatch_state
            .ess_reserve_unlocked_until
            .get(&sys_id)
            .copied()
            .unwrap_or(0);
        let pulse_st = get_ess_reserve_pulses(snap, sys_id);
        let eff_until = pulse_st.unlocked_until_unix.max(rt_until);
        let rem_pulses = if pulse_st.unlocked_until_unix > 0 && eff_until <= now_u {
            0
        } else {
            pulse_st.pulses_remaining
        };
        let ess_id = 820_000_000 + sys_id as i64;

        let main_bank_link = if let Some(linked_char_id) = st.ess_linked_character_id {
            let started_tick = st.ess_link_started_tick.unwrap_or(0);
            PyRep::Dict(vec![
                (PyRep::String("characterID".into()), PyRep::Integer(linked_char_id)),
                (PyRep::String("linkID".into()), PyRep::Integer(1)),
                (
                    PyRep::String("startedAt".into()),
                    PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(started_tick)),
                ),
                (
                    PyRep::String("completesAt".into()),
                    PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(started_tick + 390)),
                ),
            ])
        } else {
            PyRep::None
        };

        PyRep::Dict(vec![
            (PyRep::String("solarSystemID".into()), PyRep::Integer(sys_id as i64)),
            (PyRep::String("essID".into()), PyRep::Integer(ess_id)),
            (PyRep::String("beaconID".into()), PyRep::Integer(ess_id)),
            (
                PyRep::String("mainValue".into()),
                PyRep::Real(st.ess_main_bank.to_wire_f64()),
            ),
            (
                PyRep::String("reserveValue".into()),
                PyRep::Real(st.ess_reserve_bank.to_wire_f64()),
            ),
            (PyRep::String("mainBankLink".into()), main_bank_link),
            (
                PyRep::String("reserveBankLastPulseInitiated".into()),
                pulse_st.last_pulse_sec
                    .map(|s| PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(s)))
                    .unwrap_or(PyRep::None),
            ),
            (
                PyRep::String("reserveBankPulsesRemaining".into()),
                PyRep::Integer(rem_pulses as i64),
            ),
            (
                PyRep::String("reserveBankPulsesTotal".into()),
                PyRep::Integer(pulse_st.pulses_total as i64),
            ),
            (
                PyRep::String("reserveBankActiveLinks".into()),
                PyRep::Integer(0),
            ),
        ])
    });

    Ok(rep)
}

/// Handles `essMgr.AttemptLinkToMainBank` and `essMgr.AttemptLinkToReserveBank`.
pub async fn handle_ess_link(
    ctx: &ServerContext,
    session: &SessionState,
    method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "ShipDocked".into(),
            message: "Cannot link to ESS while docked".into(),
            client_error: None,
        });
    }
    let Some(ship_id) = session.ship_id else {
        return Err(BridgeRpcError {
            code: "NoActiveShip".into(),
            message: "Session has no active ship".into(),
            client_error: None,
        });
    };
    let Some(sys_id) = session.solar_system_id else {
        return Err(BridgeRpcError {
            code: "NoSolarSystem".into(),
            message: "Session has no active solar system".into(),
            client_error: None,
        });
    };
    let sys_sec = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.security_status)
        .unwrap_or(1.0);
    if !is_ess_eligible_nullsec_system(&ctx.sde, sys_id) {
        return Err(BridgeRpcError {
            code: "EssOnlyInNullSec".into(),
            message: format!(
                "ESS banks only exist in K-space null-sec systems (system {sys_id} has security {sys_sec:.2})"
            ),
            client_error: None,
        });
    }

    let safety = char_safety_level(ctx, char_id).unwrap_or(SafetyLevel::Red);
    if safety == SafetyLevel::Green {
        return Err(BridgeRpcError::user_error("CantDoInCurrentSafetyLevel"));
    }

    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "ess_link",
            "Active ship ball is not in space",
        ));
    };
    let Some((current_tick, ship_ball)) = sys_handle
        .get_ball_snapshot(ship_id)
        .await
        .map_err(|e| BridgeRpcError {
            code: "DestinyQueryFailed".into(),
            message: e,
            client_error: None,
        })?
    else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "ess_link",
            "Active ship ball is not in space",
        ));
    };
    if ship_ball.type_id == 670 {
        return Err(BridgeRpcError {
            code: "CantDoThatInPod".into(),
            message: "Capsules cannot link to an Encounter Surveillance System".into(),
            client_error: None,
        });
    }
    if matches!(ship_ball.mode, MovementMode::Warp { .. }) {
        return Err(BridgeRpcError {
            code: "ShipWarping".into(),
            message: "Cannot link to ESS while warping".into(),
            client_error: None,
        });
    }
    let ship_cs = sys_handle.get_combat_state(ship_id).await.ok().flatten();
    if ship_cs.as_ref().is_some_and(|cs| cs.structure_hp <= 0.0) {
        return Err(BridgeRpcError {
            code: "ShipDestroyed".into(),
            message: "Destroyed ships cannot link to an Encounter Surveillance System".into(),
            client_error: None,
        });
    }
    let is_cloaked = ship_cs.as_ref().is_some_and(|cs| cs.is_cloaked)
        || sys_handle
            .view()
            .slim_meta(ship_id)
            .is_some_and(|sm| sm.is_cloaked);
    if is_cloaked {
        return Err(BridgeRpcError {
            code: "CantLinkWhileCloaked".into(),
            message: "Cannot link to ESS while cloaked".into(),
            client_error: None,
        });
    }

    let Some(ess_ball_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(BridgeRpcError {
            code: "EssBeaconNotPresent".into(),
            message: "ESS link requires an explicit integer essBallID".into(),
            client_error: None,
        });
    };
    let Some((_, ess_ball)) = sys_handle
        .get_ball_snapshot(ess_ball_id)
        .await
        .map_err(|e| BridgeRpcError {
            code: "DestinyQueryFailed".into(),
            message: e,
            client_error: None,
        })?
    else {
        return Err(BridgeRpcError {
            code: "EssBeaconNotPresent".into(),
            message: format!("No ESS beacon present in solar system {sys_id}"),
            client_error: None,
        });
    };
    if ess_ball.type_id != 32882 {
        return Err(BridgeRpcError {
            code: "EssBeaconNotPresent".into(),
            message: format!("Ball {ess_ball_id} is not an Encounter Surveillance System (32882)"),
            client_error: None,
        });
    }

    let dist = ship_ball.position.distance(ess_ball.position);
    if dist > 2_500.0 {
        return Err(BridgeRpcError {
            code: "OutsideEssLinkRange".into(),
            message: format!("Ship is {:.1} m from ESS beacon (must be <= 2500 m)", dist),
            client_error: None,
        });
    }

    let now_unix = ctx.now_unix();

    enum AttemptLinkTxOutcome {
        ExpiredReserveLinkSevered,
        DeferredError {
            err: BridgeRpcError,
            severed_other_char: Option<i64>,
        },
        LinkedOrPaid {
            payout: f64,
            link_started_only: bool,
            unlocked_until_new: Option<u64>,
            reserve_terminated: bool,
            severed_other_char: Option<i64>,
        },
    }

    let tx_outcome = ctx.db.try_with_mut_snapshot(|snap| -> Result<AttemptLinkTxOutcome, BridgeRpcError> {
        let is_reserve = method == "AttemptLinkToReserveBank";
        let mut unlocked_until_new: Option<u64> = None;
        let unlocked_until = snap
            .combat_crimewatch_state
            .ess_reserve_unlocked_until
            .get(&sys_id)
            .copied()
            .unwrap_or(0);
        let mut pulse_st = crate::services::space_destiny::get_ess_reserve_pulses(snap, sys_id);
        let mut eff_unlocked_until = pulse_st.unlocked_until_unix.max(unlocked_until);
        // Reserve Bank stays unlocked strictly while `eff_unlocked_until > now_unix`; never allow
        // stale `pulses_remaining > 0` with `unlocked_until_unix == 0` to keep it permanently open.
        let mut is_unlocked = eff_unlocked_until > now_unix;
        let mut cleared_stale_unlock = false;
        let mut severed_other_char: Option<i64> = None;
        let mut consumed_new_key = false;
        if is_reserve {
            if let Some(other) = pulse_st.reserve_linked_character_id {
                if other != char_id {
                    if eff_unlocked_until > 0 && now_unix >= eff_unlocked_until {
                        pulse_st.reserve_linked_character_id = None;
                        pulse_st.reserve_link_started_tick = None;
                        pulse_st.link_started_unix = None;
                        pulse_st.unlocked_until_unix = 0;
                        pulse_st.pulses_remaining = 0;
                        pulse_st.pulses_total = 0;
                        pulse_st.last_pulse_sec = None;
                        crate::services::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
                        snap.combat_crimewatch_state
                            .ess_reserve_unlocked_until
                            .remove(&sys_id);
                        eff_unlocked_until = 0;
                        is_unlocked = false;
                        cleared_stale_unlock = true;
                        severed_other_char = Some(other);
                    } else {
                        return Err(BridgeRpcError {
                            code: "EssReserveAlreadyLinked".into(),
                            message: format!("ESS Reserve Bank in system {sys_id} is already linked by character {other}"),
                            client_error: None,
                        });
                    }
                }
            }
        } else if let Some(st) = snap.system_states.get(&sys_id) {
            if let Some(other) = st.ess_linked_character_id {
                if other != char_id {
                    return Err(BridgeRpcError {
                        code: "EssAlreadyLinked".into(),
                        message: format!("ESS Main Bank in system {sys_id} is already linked by character {other}"),
                        client_error: None,
                    });
                }
            }
        }
        let already_linked = if is_reserve {
            pulse_st.reserve_linked_character_id == Some(char_id)
        } else {
            snap.system_states
                .get(&sys_id)
                .is_some_and(|st| st.ess_linked_character_id == Some(char_id))
        };
        if is_reserve && already_linked && (eff_unlocked_until == 0 || now_unix >= eff_unlocked_until) {
            pulse_st.reserve_linked_character_id = None;
            pulse_st.reserve_link_started_tick = None;
            pulse_st.link_started_unix = None;
            pulse_st.unlocked_until_unix = 0;
            pulse_st.pulses_remaining = 0;
            pulse_st.pulses_total = 0;
            pulse_st.last_pulse_sec = None;
            crate::services::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
            snap.combat_crimewatch_state
                .ess_reserve_unlocked_until
                .remove(&sys_id);
            return Ok(AttemptLinkTxOutcome::ExpiredReserveLinkSevered);
        }
        if is_reserve && !already_linked {
            if is_unlocked {
                if pulse_st.pulses_total == 0 && pulse_st.last_pulse_sec.is_none() {
                    let mins = ((eff_unlocked_until.saturating_sub(now_unix) + 59) / 60).max(1) as u32;
                    pulse_st.pulses_total = mins;
                    pulse_st.pulses_remaining = mins;
                }
                if pulse_st.unlocked_until_unix == 0 && eff_unlocked_until > now_unix {
                    pulse_st.unlocked_until_unix = eff_unlocked_until;
                }
                if pulse_st.pulses_remaining == 0 {
                    return Err(BridgeRpcError {
                        code: "EssReservePulsesExhausted".into(),
                        message: "All ESS Reserve Bank pulses for this key have been exhausted".into(),
                        client_error: None,
                    });
                }
            } else {
                if pulse_st.unlocked_until_unix > 0
                    || pulse_st.pulses_remaining > 0
                    || pulse_st.pulses_total > 0
                    || pulse_st.last_pulse_sec.is_some()
                    || unlocked_until > 0
                {
                    pulse_st.unlocked_until_unix = 0;
                    pulse_st.pulses_remaining = 0;
                    pulse_st.pulses_total = 0;
                    pulse_st.last_pulse_sec = None;
                    crate::services::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
                    snap.combat_crimewatch_state
                        .ess_reserve_unlocked_until
                        .remove(&sys_id);
                    cleared_stale_unlock = true;
                }
                let (key_id, _key_type_id, dur_mins) = match select_valid_ess_reserve_key_in_cargo(
                    &ctx.sde,
                    snap,
                    char_id,
                    ship_id,
                    sys_id,
                    None,
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        if cleared_stale_unlock {
                            return Ok(AttemptLinkTxOutcome::DeferredError {
                                err: e,
                                severed_other_char,
                            });
                        }
                        return Err(e);
                    }
                };
                if let Some(key_owner) = snap.items.get(&key_id).map(|i| i.owner_id) {
                    let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                        Some(char_id),
                        key_owner,
                        eve_db::ItemClassPolicy::ExactBlueprintOrSingleton,
                    );
                    opts.reject_blueprint_copy = true;
                    opts.active_ship_id = Some(ship_id);
                    snap.consume_exact_item_quantity(key_id, 1, opts)
                        .map_err(|e| BridgeRpcError {
                            code: "EssKeyLocked".into(),
                            message: e.to_string(),
                            client_error: None,
                        })?;
                    consumed_new_key = true;
                }
                let new_until = now_unix + dur_mins * 60;
                unlocked_until_new = Some(new_until);
                snap.combat_crimewatch_state
                    .ess_reserve_unlocked_until
                    .insert(sys_id, new_until);
                pulse_st.unlocked_until_unix = new_until;
                pulse_st.pulses_total = dur_mins as u32;
                pulse_st.pulses_remaining = dur_mins as u32;
                pulse_st.last_pulse_sec = None;
            }
        }
        let Some(st) = snap.system_states.get_mut(&sys_id) else {
            return Err(BridgeRpcError {
                code: "SystemStateNotFound".into(),
                message: format!("No ESS state for solar system {sys_id}"),
                client_error: None,
            });
        };
        let bank_available = if is_reserve {
            st.ess_reserve_bank.0
        } else {
            st.ess_main_bank.0
        };
        if bank_available <= 0 {
            let err = BridgeRpcError {
                code: "EssBankEmpty".into(),
                message: format!("ESS Bank in system {sys_id} is empty"),
                client_error: None,
            };
            if cleared_stale_unlock && !consumed_new_key {
                return Ok(AttemptLinkTxOutcome::DeferredError {
                    err,
                    severed_other_char,
                });
            }
            return Err(err);
        };

        if !already_linked {
            if is_reserve {
                // Record the initial link tick so manual Pulse #1 completes after the 5-tick link
                // warmup, while background `tick_ess_reserve_bank_links` and subsequent manual
                // pulses enforce the 60-second cadence via `last_pulse_sec`.
                pulse_st.reserve_linked_character_id = Some(char_id);
                pulse_st.reserve_link_started_tick = Some(current_tick);
                pulse_st.link_started_unix = Some(now_unix);
                crate::services::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
            } else {
                st.ess_linked_character_id = Some(char_id);
                st.ess_link_started_tick = Some(current_tick);
            }
            return Ok(AttemptLinkTxOutcome::LinkedOrPaid {
                payout: 0.0,
                link_started_only: true,
                unlocked_until_new,
                reserve_terminated: false,
                severed_other_char,
            });
        }
        let start_tick = if is_reserve {
            pulse_st.reserve_link_started_tick.unwrap_or(current_tick)
        } else {
            st.ess_link_started_tick.unwrap_or(current_tick)
        };
        if current_tick < start_tick.saturating_add(5) {
            return Err(BridgeRpcError {
                code: "EssLinkTimerNotElapsed".into(),
                message: format!(
                    "ESS link requires 5 ticks to complete (started at {}, current {})",
                    start_tick, current_tick
                ),
                client_error: None,
            });
        }
        let mut reserve_terminated = false;
        let bank = if is_reserve {
            if pulse_st.pulses_remaining == 0 {
                return Err(BridgeRpcError {
                    code: "EssReservePulsesExhausted".into(),
                    message: "All ESS Reserve Bank pulses for this key have been exhausted".into(),
                    client_error: None,
                });
            }
            if pulse_st.last_pulse_sec.is_some_and(|last| now_unix < last.saturating_add(60)) {
                return Err(BridgeRpcError {
                    code: "EssReservePulseCooldown".into(),
                    message: "ESS Reserve Bank pulse is on 60s cooldown".into(),
                    client_error: None,
                });
            }
            let p = crate::services::pve_ess_reserve_banks::compute_ess_reserve_pulse_payout_cents(
                st.ess_reserve_bank.0,
                pulse_st.pulses_total,
                pulse_st.pulses_remaining,
            );
            st.ess_reserve_bank = IskCents(st.ess_reserve_bank.0.saturating_sub(p));
            pulse_st.pulses_remaining = pulse_st.pulses_remaining.saturating_sub(1);
            pulse_st.last_pulse_sec = Some(now_unix);
            if pulse_st.pulses_remaining == 0 || st.ess_reserve_bank.0 <= 0 {
                reserve_terminated = true;
                pulse_st.reserve_linked_character_id = None;
                pulse_st.reserve_link_started_tick = None;
                pulse_st.link_started_unix = None;
                if pulse_st.pulses_remaining == 0 {
                    pulse_st.unlocked_until_unix = 0;
                    pulse_st.pulses_total = 0;
                    pulse_st.last_pulse_sec = None;
                    snap.combat_crimewatch_state
                        .ess_reserve_unlocked_until
                        .remove(&sys_id);
                }
            }
            crate::services::space_destiny::set_ess_reserve_pulses(snap, sys_id, &pulse_st);
            IskCents(p)
        } else {
            st.ess_linked_character_id = None;
            st.ess_link_started_tick = None;
            let b = st.ess_main_bank;
            st.ess_main_bank = IskCents(0);
            st.ess_main_bank_contributors.clear();
            st.ess_cycle_started_unix = 0;
            b
        };

        if let Some(ch) = snap.characters.get_mut(&char_id) {
            ch.balance = ch.balance.checked_add(bank).unwrap_or(ch.balance);
            let bal_after = ch.balance;
            let (entry_type, desc) = if is_reserve {
                (
                    "ESSReserveBankPayout",
                    format!("ESS Reserve Bank pulse payout in system {sys_id}"),
                )
            } else {
                (
                    "ESSMainBankTheft",
                    format!("ESS Main Bank hack payout in system {sys_id}"),
                )
            };
            let j_id = snap.append_journal(char_id, entry_type, bank, bal_after, desc);
            snap.wallet_journal_timestamps.insert(j_id, now_unix);
        }
        if bank.0 > 0 {
            let list = if is_reserve {
                snap.combat_crimewatch_state
                    .ess_reserve_bank_thefts
                    .entry(sys_id)
                    .or_default()
            } else {
                snap.combat_crimewatch_state
                    .ess_main_bank_thefts
                    .entry(sys_id)
                    .or_default()
            };
            list.push((char_id, bank.to_wire_f64(), now_unix));
        }
        Ok(AttemptLinkTxOutcome::LinkedOrPaid {
            payout: bank.to_wire_f64(),
            link_started_only: false,
            unlocked_until_new,
            reserve_terminated,
            severed_other_char,
        })
    })?;

    let (payout, link_started_only, unlocked_until_new, reserve_terminated) = match tx_outcome {
        AttemptLinkTxOutcome::ExpiredReserveLinkSevered => {
            super::notify_emitters_combat_ess_progression::emit_reserve_bank_player_link_disconnected(
                ctx,
                char_id,
                sys_id,
                0,
            );
            let msg = format!("ESS Reserve Bank unlock window in system {sys_id} has expired");
            return Err(BridgeRpcError::with_client_error(
                "EssReserveWindowExpired",
                msg.clone(),
                eve_proto::ClientError::CustomInfo(msg),
            ));
        }
        AttemptLinkTxOutcome::DeferredError {
            err,
            severed_other_char,
        } => {
            if let Some(other_cid) = severed_other_char {
                super::notify_emitters_combat_ess_progression::emit_reserve_bank_player_link_disconnected(
                    ctx,
                    other_cid,
                    sys_id,
                    0,
                );
            }
            return Err(err);
        }
        AttemptLinkTxOutcome::LinkedOrPaid {
            payout,
            link_started_only,
            unlocked_until_new,
            reserve_terminated,
            severed_other_char,
        } => {
            if let Some(other_cid) = severed_other_char {
                super::notify_emitters_combat_ess_progression::emit_reserve_bank_player_link_disconnected(
                    ctx,
                    other_cid,
                    sys_id,
                    0,
                );
            }
            (payout, link_started_only, unlocked_until_new, reserve_terminated)
        }
    };

    if unlocked_until_new.is_some() {
        if let Some(sde_sys) = ctx.sde.solar_systems.get(&sys_id) {
            let reg_id = sde_sys.region_id as i64;
            super::notify_emitters_combat_ess_progression::emit_reserve_bank_unlock(ctx, sys_id, reg_id);
        }
    }
    if link_started_only {
        let (snap_main_cents, snap_reserve_cents) = ctx.db.with_snapshot(|snap| {
            snap.system_states
                .get(&sys_id)
                .map(|s| (s.ess_main_bank, s.ess_reserve_bank))
                .unwrap_or((IskCents(0), IskCents(0)))
        });
        if method == "AttemptLinkToReserveBank" {
            super::notify_emitters_combat_ess_progression::emit_ess_reserve_bank_link_notification(ctx, sys_id);
            super::quasar_fleet_navigation_services::emit_ess_reserve_bank_primed(
                &ctx.quasar_gateway,
                sys_id,
                snap_reserve_cents,
                now_unix,
            );
        } else {
            super::notify_emitters_combat_ess_progression::emit_ess_main_bank_link_notification(ctx, sys_id);
            super::quasar_fleet_navigation_services::emit_ess_main_bank_link_established(
                &ctx.quasar_gateway,
                char_id as u32,
                sys_id,
                ship_id.max(0) as u64,
                snap_main_cents,
                snap_reserve_cents,
                now_unix,
            );
            super::quasar_fleet_navigation_services::emit_ess_main_bank_primed(
                &ctx.quasar_gateway,
                sys_id,
                snap_main_cents,
                now_unix,
            );
        }
    }

    // Linking to an ESS Main/Reserve Bank activates a 15-minute Suspect Timer and 60s Weapons Timer
    let suspect_until = now_unix.saturating_add(900);
    let weapon_until = now_unix.saturating_add(60);
    {
        let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
        let st = cw.get_or_create(char_id);
        st.suspect_flag_until_unix = st.suspect_flag_until_unix.max(suspect_until);
        st.pvp_timer_until_unix = st.pvp_timer_until_unix.max(suspect_until);
        st.weapon_timer_until_unix = st.weapon_timer_until_unix.max(weapon_until);
    }
    emit_crimewatch_timer_notifications(ctx, char_id, now_unix);

    if payout > 0.0 {
        let now_u = ctx.now_unix();
        let (post_main_cents, post_reserve_cents) = ctx.db.with_snapshot(|snap| {
            snap.system_states
                .get(&sys_id)
                .map(|s| (s.ess_main_bank, s.ess_reserve_bank))
                .unwrap_or((IskCents(0), IskCents(0)))
        });
        let link_id = ess_ball_id;
        if method != "AttemptLinkToReserveBank" {
            super::notify_emitters_combat_ess_progression::emit_main_bank_player_hack_success(ctx, char_id, sys_id, link_id);
            super::notify_emitters_combat_ess_progression::emit_main_bank_player_link_disconnected(ctx, char_id, sys_id, "Completed", link_id);
            let stolen_cents = IskCents((payout * 100.0).round() as i64);
            super::quasar_fleet_navigation_services::emit_ess_main_bank_theft_completed(
                &ctx.quasar_gateway,
                char_id as u32,
                sys_id,
                post_reserve_cents,
                stolen_cents,
                IskCents(0),
                now_u,
            );
        } else if reserve_terminated {
            // V24 `dynamicresources.common.ess.const.UNLINKED_MANUAL = 0` (`unlink_reason_description(0) -> None`, normal completion disconnect)
            super::notify_emitters_combat_ess_progression::emit_reserve_bank_player_link_disconnected(ctx, char_id, sys_id, 0);
        }
        super::quasar_fleet_navigation_services::emit_ess_solar_system_persisted(
            &ctx.quasar_gateway,
            sys_id,
            post_main_cents,
            post_reserve_cents,
            now_u,
        );
        let ess_data = PyRep::Dict(vec![
            (PyRep::String("solarSystemID".into()), PyRep::Integer(sys_id as i64)),
            (PyRep::String("mainBank".into()), PyRep::Real(post_main_cents.to_wire_f64())),
            (PyRep::String("reserveBank".into()), PyRep::Real(post_reserve_cents.to_wire_f64())),
        ]);
        super::notify_emitters_combat_ess_progression::emit_system_ess_data_changed(ctx, sys_id as i64, ess_data);
    }
    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(sys_id as i64)),
        ("linked", PyRep::Bool(true)),
        ("linkStartedOnly", PyRep::Bool(link_started_only)),
        ("stolenISK", PyRep::Real(payout)),
        ("suspectFlagged", PyRep::Bool(true)),
        ("suspectTimerUntilUnix", PyRep::Integer(suspect_until as i64)),
    ]))
}

/// Validates active ESS Main Bank links at 1 Hz, severing any link whose pilot left the
/// solar system, docked, cloaked, warped, entered a Capsule, was destroyed, or moved > 2,500 m
/// from the ESS beacon.
pub async fn tick_ess_main_bank_links(ctx: &ServerContext) -> usize {
    let active_links: Vec<(u32, i64)> = ctx.db.with_snapshot(|snap| {
        snap.system_states
            .iter()
            .filter_map(|(&sid, st)| st.ess_linked_character_id.map(|cid| (sid, cid)))
            .collect()
    });
    let mut severed_count = 0usize;
    for (sys_id, char_id) in active_links {
        let ship_id_opt = ctx.db.with_snapshot(|snap| {
            let ch = snap.characters.get(&char_id)?;
            if ch.solar_system_id != sys_id
                || ch.station_id.is_some()
                || ch.structure_id.is_some()
                || ch.active_ship_id <= 0
            {
                return None;
            }
            Some(ch.active_ship_id)
        });
        let mut ess_id_hint = 820_000_000 + sys_id as i64;
        let mut link_ok = false;
        if let Some(ship_id) = ship_id_opt {
            if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
                if let Some((_, ship_ball)) = sys_h.get_ball_snapshot(ship_id).await.ok().flatten() {
                    let not_pod_or_warp = ship_ball.type_id != 670
                        && !matches!(ship_ball.mode, MovementMode::Warp { .. });
                    let cs_opt = sys_h.get_combat_state(ship_id).await.ok().flatten();
                    let alive = cs_opt.as_ref().is_none_or(|cs| cs.structure_hp > 0.0);
                    let cloaked = cs_opt.as_ref().is_some_and(|cs| cs.is_cloaked)
                        || sys_h
                            .view()
                            .slim_meta(ship_id)
                            .is_some_and(|sm| sm.is_cloaked);
                    if not_pod_or_warp && alive && !cloaked {
                        let balls = sys_h.list_balls().await.unwrap_or_default();
                        if let Some(ess) = balls.into_iter().find(|b| {
                            b.type_id == 32_882
                                || b.type_id == 56_002
                                || b.id == 820_000_000 + sys_id as i64
                        }) {
                            ess_id_hint = ess.id;
                            link_ok = ship_ball.position.distance(ess.position) <= 2_500.0;
                        }
                    }
                }
            }
        }
        if !link_ok {
            let was_severed = ctx.db.with_mut_snapshot(|snap| {
                let Some(st) = snap.system_states.get_mut(&sys_id) else {
                    return false;
                };
                if st.ess_linked_character_id != Some(char_id) {
                    return false;
                }
                st.ess_linked_character_id = None;
                st.ess_link_started_tick = None;
                true
            });
            if was_severed {
                severed_count += 1;
                super::notify_emitters_combat_ess_progression::emit_main_bank_player_link_disconnected(
                    ctx,
                    char_id,
                    sys_id,
                    "OutOfRange",
                    ess_id_hint,
                );
            }
        }
    }
    severed_count
}

#[cfg(test)]
#[path = "encounter_surveillance_system_tests.rs"]
mod encounter_surveillance_system_tests;

#[cfg(test)]
mod r3_ess_key_policy_tests {
    use super::*;

    #[test]
    fn select_valid_ess_reserve_key_skips_bpc_insured_and_courier_keys() {
        let ctx = ServerContext::new();
        let char_id = 90_000_001_i64;
        let ship_id = 1_963_001_i64;
        let nw_sys = ctx
            .sde
            .solar_systems
            .values()
            .find(|s| system_ess_quadrant(&ctx.sde, s.solar_system_id) == EssQuadrant::Nw)
            .map(|s| s.solar_system_id)
            .expect("NW solar system");

        let bpc_key = 963_010_i64;
        let courier_key = 963_011_i64;
        let insured_key = 963_012_i64;
        let valid_key = 963_013_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                ship_id,
                eve_db::InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 587,
                    owner_id: char_id,
                    location_id: i64::from(nw_sys),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            for (iid, bpc, ins) in [
                (bpc_key, true, 0.0),
                (courier_key, false, 0.0),
                (insured_key, false, 100_000.0),
                (valid_key, false, 0.0),
            ] {
                snap.items.insert(
                    iid,
                    eve_db::InventoryItemRecord {
                        item_id: iid,
                        type_id: 57714,
                        owner_id: char_id,
                        location_id: ship_id,
                        flag: InventoryFlag::Cargo,
                        quantity: 1,
                        singleton: false,
                        is_blueprint_copy: bpc,
                        insured_payout_isk: ins,
                        ..Default::default()
                    },
                );
            }
            snap.item_custom_names
                .insert(courier_key, format!("courier_cargo:{char_id}:88"));

            let (chosen_id, chosen_tid, _) = select_valid_ess_reserve_key_in_cargo(
                &ctx.sde,
                snap,
                char_id,
                ship_id,
                nw_sys,
                None,
            )
            .expect("must skip invalid keys and pick valid sibling");
            assert_eq!(chosen_id, valid_key);
            assert_eq!(chosen_tid, 57714);
        });
    }
}

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> eve_sde::SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| eve_sde::SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return eve_sde::SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn ess_nullsec_eligibility_preserves_legacy_v24_boundaries() {
        let sde = real_v24_sde();
        assert!(!is_ess_eligible_nullsec_system(&sde, 30_000_142)); // HighSec
        assert!(!is_ess_eligible_nullsec_system(&sde, 30_002_086)); // LowSec
        assert!(is_ess_eligible_nullsec_system(&sde, 30_004_759));  // NullSec
        assert!(is_ess_eligible_nullsec_system(&sde, 30_000_021));  // Pochven (preserved)
        assert!(is_ess_eligible_nullsec_system(&sde, 30_100_000));  // Zarzakh (preserved)
        assert!(is_ess_eligible_nullsec_system(&sde, 30_000_420));  // Special UUA-F4 (preserved)
        assert!(!is_ess_eligible_nullsec_system(&sde, 31_000_001)); // Wormhole
        assert!(!is_ess_eligible_nullsec_system(&sde, 32_000_001)); // Abyssal
        assert!(!is_ess_eligible_nullsec_system(&sde, 34_000_001)); // Void V-001
        assert!(!is_ess_eligible_nullsec_system(&sde, 36_000_001)); // Void GPMS-01
    }
}

