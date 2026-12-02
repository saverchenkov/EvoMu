//! `character_clone_jump_rules` — V24 Jump clone rules, preconditions, fees, and space restrictions.
//!
//! Implements:
//! - `feat:clones.alpha-jump-clone-access`
//! - `feat:clones.clone-jump-booster-and-implant-handling`
//! - `feat:clones.clone-jump-preconditions-and-fees`
//! - `feat:clones.pochven-clone-restrictions`
//! - `feat:clones.same-location-clone-swap`
//! - `feat:clones.wormhole-clone-jump-ban`
//! - `feat:clones.jump-clone-structure-dock`

#![forbid(unsafe_code)]

use crate::formulas::clone_jump_cooldown_seconds;
use crate::router::{NotificationTarget, ServerContext};
use crate::services::station_structure::structure_upwell_ops;
use eve_db::{InventoryFlag, IskCents, WorldStateSnapshot};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{is_structure_id, type_ids};

/// Pochven region ID (10000070).
pub const POCHVEN_REGION_ID: u32 = 10_000_070;
/// Thera solar system ID (31000005).
pub const THERA_SYSTEM_ID: u32 = 31_000_005;
/// Canonical NPC station clone jump leave-behind fee: 900,000 ISK.
pub const NPC_LEAVE_BEHIND_FEE_CENTS: i64 = 900_000_00;

/// Checks whether an Upwell structure is operational, cored, fueled, and has an online
/// Standup Cloning Center I (`35894`) fitted in a service slot.
pub(crate) fn structure_has_online_clone_bay(snap: &WorldStateSnapshot, structure_id: i64) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return false;
    };
    if !crate::services::station_structure::structure_lifecycle::is_operational(&st.state)
        || matches!(
            st.state.as_str(),
            "HullReinforce" | "HullReinforced" | "Unanchored" | "Offline"
        )
        || !st.quantum_core_installed
        || st.fuel_blocks == 0
    {
        return false;
    }
    snap.items.values().any(|i| {
        i.location_id == structure_id
            && i.type_id == 35894
            && i.flag.is_service_slot()
            && snap.module_online_states.get(&i.item_id).copied().unwrap_or(false)
    })
}

/// Checks if an Alpha clone has capacity to install a new jump clone.
/// Per V24 rules, Alpha characters cannot install new jump clones (Omega capacity required).
pub fn check_alpha_clone_install_capacity(
    snap: &WorldStateSnapshot,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    if let Some(ch) = snap.characters.get(&char_id) {
        if ch.clone_grade <= 1 {
            return Err(BridgeRpcError {
                code: "OmegaCapacityRequired".into(),
                message: "Installing jump clones requires an active Omega clone account".into(),
                client_error: None,
            });
        }
    }
    Ok(())
}

/// Evaluates structure clone bay access against Upwell structure access lists and per-service ACLs,
/// returning `Ok(Some(fee_cents))` when a per-ACL-group Clone Bay fee is configured for `char_id`.
pub fn check_structure_clone_bay_access_at(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix_opt: Option<u64>,
) -> Result<Option<IskCents>, BridgeRpcError> {
    let bps_opt = crate::services::structure_profile_services::require_structure_service_access_in_snap(
        None,
        snap,
        structure_id,
        char_id,
        crate::services::structure_profile_services::StructureServiceKind::CloneBay,
        now_unix_opt.unwrap_or(0),
    )?;
    Ok(bps_opt.map(|bps| IskCents((bps / 100).max(0))))
}

/// Evaluates structure clone bay access against Upwell structure access lists.
pub fn check_structure_clone_bay_access(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
) -> Result<(), BridgeRpcError> {
    check_structure_clone_bay_access_at(snap, structure_id, char_id, None).map(|_| ())
}

/// Computes clone jump fee at an Upwell structure (`SETTING_CLONINGBAY_TAX` flat ISK
/// setting, legacy `35894` override, or standing tier fallback).
pub fn compute_structure_clone_fee(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    standing: f64,
) -> IskCents {
    compute_structure_clone_fee_at(snap, structure_id, standing, None)
}

/// Computes clone jump fee at an Upwell structure at `now_unix_opt` so due delayed
/// `ChangeProfiles` transitions are honored alongside active profiles.
pub fn compute_structure_clone_fee_at(
    snap: &WorldStateSnapshot,
    structure_id: i64,
    standing: f64,
    now_unix_opt: Option<u64>,
) -> IskCents {
    let ext = structure_upwell_ops::load_ext_state(snap);
    if let Some(prof) = crate::services::structure_profile_services::effective_profile_for_structure(
        &ext,
        structure_id,
        now_unix_opt,
    ) {
        if let Some(&bps) = prof
            .service_settings
            .get(&crate::services::structure_profile_services::SETTING_CLONINGBAY_TAX)
        {
            return IskCents((bps / 100).max(0));
        }
        if let Some(&legacy_isk) = prof.service_settings.get(&35_894) {
            return IskCents((legacy_isk.saturating_mul(100)).max(100));
        }
    }
    if standing >= 5.0 {
        IskCents(100) // 1 ISK minimum
    } else if standing >= 0.0 {
        IskCents(500) // 5 ISK
    } else {
        IskCents(1000) // 10 ISK
    }
}

/// Handles `jumpCloneSvc.CloneJump` with comprehensive V24 precondition, fee, and space rules.
pub fn handle_clone_jump(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    let (_, char_id) = match ServerContext::require_character(session) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    if session.station_id.is_none() && session.structure_id.is_none() {
        return Some(Err(BridgeRpcError {
            code: "MustBeDocked".into(),
            message: "Clone jump requires being docked at a station or structure".into(),
            client_error: None,
        }));
    }
    let (target_jc_id, confirm_destroy_existing) = match args {
        [_, jc, _, confirm, ..] => (
            jc.as_i64().unwrap_or(0),
            matches!(confirm, PyRep::Bool(true)) || confirm.as_i64().is_some_and(|n| n != 0),
        ),
        [_, jc, ..] | [jc] => (jc.as_i64().unwrap_or(0), false),
        [] => (0, false),
    };
    if target_jc_id <= 0 {
        return Some(Err(BridgeRpcError::new(
            "InvalidJumpCloneID",
            "CloneJump requires a positive jumpCloneID",
        )));
    }

    let now_unix = ctx.now_unix();
    let pre_ship_host: Option<(i64, u32)> = ctx.db.with_snapshot(|snap| {
        let loc_id = snap
            .jump_clones
            .get(&char_id)?
            .iter()
            .find(|c| c.jump_clone_id == target_jc_id)?
            .location_id;
        let ship_it = snap.items.get(&loc_id)?;
        if !ctx.sde.types.get(&ship_it.type_id).is_some_and(|t| matches!(t.group_id, 30 | 883)) {
            return None;
        }
        let host_sys = snap
            .characters
            .get(&ship_it.owner_id)
            .map(|c| c.solar_system_id)
            .unwrap_or(0);
        Some((loc_id, host_sys))
    });
    let live_host_ball_state: Option<(u32, [f64; 3], bool)> = pre_ship_host.and_then(|(ship_id, sys_id)| {
        if sys_id == 0 {
            return None;
        }
        let sys_handle = ctx.systems.get_handle(sys_id)?;
        let view = sys_handle.view();
        let b = view.balls.get(&ship_id)?;
        let cloaked = view.is_ball_cloaked(ship_id);
        let adj_x = b.position.x + b.radius.max(250.0) + 150.0;
        Some((sys_id, [adj_x, b.position.y, b.position.z], cloaked))
    });

    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let sync_level = snap
            .skills
            .get(&char_id)
            .and_then(|m| m.get(&33399))
            .map(|s| s.level)
            .unwrap_or(0);
        let full_cooldown_sec = clone_jump_cooldown_seconds(sync_level);

        let Some(ch_check) = snap.characters.get(&char_id) else {
            return Err(BridgeRpcError::new(
                "CharacterNotFound",
                format!("Character {char_id} not found"),
            ));
        };
        // Authoritative departure dock lookup from DB inside transaction (never fall back to
        // session state, which can lag undock and leave a live ship ball behind in space, `ECO-126`).
        let departure_loc_id = ch_check.station_id.or(ch_check.structure_id).ok_or_else(|| {
            BridgeRpcError::new(
                "MustBeDocked",
                "Clone jump requires being docked at a station or structure",
            )
        })?;
        let departure_has_clone_bay = if is_structure_id(departure_loc_id) {
            structure_has_online_clone_bay(snap, departure_loc_id)
        } else {
            ctx.sde
                .solar_systems
                .values()
                .flat_map(|s| s.stations.iter())
                .find(|st| st.station_id == departure_loc_id)
                .map(|st| st.has_clone_bay)
                .unwrap_or(false)
        };

        let dest_loc_id = {
            let clones = snap.jump_clones.get(&char_id).ok_or_else(|| BridgeRpcError {
                code: "JumpCloneNotFound".into(),
                message: format!("Jump clone {target_jc_id} not found"),
                client_error: None,
            })?;
            let c = clones
                .iter()
                .find(|c| c.jump_clone_id == target_jc_id)
                .ok_or_else(|| BridgeRpcError {
                    code: "JumpCloneNotFound".into(),
                    message: format!("Jump clone {target_jc_id} not found"),
                    client_error: None,
                })?;
            c.location_id
        };
        let same_station = dest_loc_id == departure_loc_id;
        let same_location_swap = same_station && departure_has_clone_bay;
        let same_structure_swap =
            same_station && is_structure_id(dest_loc_id) && departure_has_clone_bay;
        if !departure_has_clone_bay {
            return Err(BridgeRpcError {
                code: "StationHasNoCloneBay".into(),
                message: format!(
                    "Clone jump from {departure_loc_id} requires an active clone bay to store your left-behind clone"
                ),
                client_error: None,
            });
        }
        let effective_cooldown = if same_location_swap { 0 } else { full_cooldown_sec };

        // feat:clones.clone-jump-preconditions-and-fees: no session-change timer running
        if crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None).is_some() {
            return Err(BridgeRpcError {
                code: "SessionChangeTimerActive".into(),
                message: "Session change timer is active".into(),
                client_error: None,
            });
        }

        // feat:clones.same-location-clone-swap: jumping to clone stored in the same NPC station or Upwell structure
        // incurs no cooldown and is allowed while cooldown is active.
        if !same_location_swap
            && ch_check.last_clone_jump_unix > 0
            && now_unix < ch_check.last_clone_jump_unix.saturating_add(full_cooldown_sec)
        {
            return Err(BridgeRpcError {
                code: "CloneJumpCooldownActive".into(),
                message: format!(
                    "Clone jump is on cooldown for {} seconds",
                    ch_check
                        .last_clone_jump_unix
                        .saturating_add(full_cooldown_sec)
                        .saturating_sub(now_unix)
                ),
                client_error: None,
            });
        }

        // Resolve departure solar_system_id and region_id
        let mut dep_custom_acl_fee: Option<IskCents> = None;
        let (dep_sys_id, dep_reg_id) = if is_structure_id(departure_loc_id) {
            let st = snap.structures.get(&departure_loc_id).ok_or_else(|| BridgeRpcError {
                code: "DepartureStructureNotFound".into(),
                message: format!("Departure structure {departure_loc_id} not found"),
                client_error: None,
            })?;
            dep_custom_acl_fee =
                check_structure_clone_bay_access_at(snap, departure_loc_id, char_id, Some(now_unix))?;
            let sys = ctx.sde.solar_systems.get(&st.solar_system_id).ok_or_else(|| BridgeRpcError {
                code: "DepartureSystemNotFound".into(),
                message: format!("Departure system {} not found in SDE", st.solar_system_id),
                client_error: None,
            })?;
            (st.solar_system_id, sys.region_id)
        } else {
            let (sys, _) = ctx
                .sde
                .solar_systems
                .values()
                .find_map(|sys| {
                    sys.stations
                        .iter()
                        .find(|st| st.station_id == departure_loc_id)
                        .map(|st| (sys, st))
                })
                .ok_or_else(|| BridgeRpcError {
                    code: "DepartureStationNotFound".into(),
                    message: format!("Departure station {departure_loc_id} not found in SDE"),
                    client_error: None,
                })?;
            (sys.solar_system_id, sys.region_id)
        };

        // Resolve destination solar_system_id, constellation_id, and region_id
        let mut ship_clone_spawn_pos: Option<[f64; 3]> = None;
        let (dest_sys_id, dest_const_id, dest_reg_id) = if is_structure_id(dest_loc_id) {
            let Some(st) = snap.structures.get(&dest_loc_id) else {
                return Err(BridgeRpcError {
                    code: "CloneDestinationNotFound".into(),
                    message: format!("Destination structure {dest_loc_id} no longer exists"),
                    client_error: None,
                });
            };
            if !structure_has_online_clone_bay(snap, dest_loc_id) {
                return Err(BridgeRpcError {
                    code: "StructureHasNoCloneBay".into(),
                    message: format!(
                        "Destination structure {dest_loc_id} does not have an online Standup Cloning Center service"
                    ),
                    client_error: None,
                });
            }
            // feat:clones.jump-clone-structure-dock: clone bay on Upwell structures is access-list gated
            let _ = check_structure_clone_bay_access_at(snap, dest_loc_id, char_id, Some(now_unix))?;

            let sys_id = st.solar_system_id;
            let Some(sys) = ctx.sde.solar_systems.get(&sys_id) else {
                return Err(BridgeRpcError {
                    code: "CloneDestinationNotFound".into(),
                    message: format!("Destination solar system {sys_id} not found in SDE"),
                    client_error: None,
                });
            };
            (sys_id, sys.constellation_id, sys.region_id)
        } else if let Some(host_ship) = snap.items.get(&dest_loc_id).filter(|it| {
            ctx.sde.types.get(&it.type_id).is_some_and(|t| matches!(t.group_id, 30 | 883))
        }) {
            // feat:modules.clone-vat-bay-fuel: jumping to a clone installed in a Titan or Rorqual Clone Vat Bay
            let host_owner = host_ship.owner_id;
            let Some(host_ch) = snap.characters.get(&host_owner) else {
                return Err(BridgeRpcError {
                    code: "NoActiveCloneVatBay".into(),
                    message: "Host ship pilot not found".into(),
                    client_error: None,
                });
            };
            if host_ch.active_ship_id != dest_loc_id || host_ch.station_id.is_some() || host_ch.structure_id.is_some() {
                return Err(BridgeRpcError {
                    code: "NoActiveCloneVatBay".into(),
                    message: "Host Titan or Rorqual must be piloted in space".into(),
                    client_error: None,
                });
            }
            let in_fleet = char_id == host_owner
                || snap.fleets.values().any(|f| f.members.contains(&char_id) && f.members.contains(&host_owner));
            if !in_fleet {
                return Err(BridgeRpcError {
                    code: "NotInHostShipFleet".into(),
                    message: "Clone jump to a ship Clone Vat Bay requires being in the host pilot's fleet".into(),
                    client_error: None,
                });
            }
            if !is_ship_clone_vat_bay_active(ctx, snap, dest_loc_id, now_unix) {
                return Err(BridgeRpcError {
                    code: "NoActiveCloneVatBay".into(),
                    message: "Host ship Clone Vat Bay is not currently active".into(),
                    client_error: None,
                });
            }
            let sys_id = host_ch.solar_system_id;
            let Some(sys) = ctx.sde.solar_systems.get(&sys_id) else {
                return Err(BridgeRpcError {
                    code: "CloneDestinationNotFound".into(),
                    message: format!("Host ship solar system {sys_id} not found in SDE"),
                    client_error: None,
                });
            };
            let has_active_cloak = snap.items.values().any(|i| {
                i.location_id == dest_loc_id
                    && matches!(i.flag as u16, 11..=34)
                    && snap.module_active_states.contains(&i.item_id)
                    && ctx.sde.types.get(&i.type_id).is_some_and(|t| t.group_id == 330)
            });
            let Some((_, live_spawn_pos, live_cloaked)) = live_host_ball_state.filter(|(ls, _, _)| *ls == sys_id) else {
                return Err(BridgeRpcError {
                    code: "NoActiveCloneVatBay".into(),
                    message: "Host Titan or Rorqual is not present in live space".into(),
                    client_error: None,
                });
            };
            if live_cloaked || has_active_cloak {
                return Err(BridgeRpcError {
                    code: "ShipCloaked".into(),
                    message: "Cannot clone jump to a cloaked Titan or Rorqual".into(),
                    client_error: None,
                });
            }
            ship_clone_spawn_pos = Some(live_spawn_pos);
            (sys_id, sys.constellation_id, sys.region_id)
        } else {
            let Some((sys, dest_station)) = ctx.sde.solar_systems.values().find_map(|sys| {
                sys.stations
                    .iter()
                    .find(|st| st.station_id == dest_loc_id)
                    .map(|st| (sys, st))
            }) else {
                return Err(BridgeRpcError {
                    code: "CloneDestinationNotFound".into(),
                    message: format!("Destination station {dest_loc_id} not found in SDE"),
                    client_error: None,
                });
            };
            if !dest_station.has_clone_bay {
                return Err(BridgeRpcError {
                    code: "StationHasNoCloneBay".into(),
                    message: format!("Destination station {dest_loc_id} does not have an active clone bay"),
                    client_error: None,
                });
            }
            (sys.solar_system_id, sys.constellation_id, sys.region_id)
        };

        // feat:clones.clone-jump-preconditions-and-fees: in a capsule (not in any ship)
        let active_ship_opt = snap
            .characters
            .get(&char_id)
            .and_then(|c| (c.active_ship_id > 0).then_some(c.active_ship_id))
            .or(session.ship_id);
        if let Some(active_ship_id) = active_ship_opt {
            let is_capsule = snap
                .items
                .get(&active_ship_id)
                .is_some_and(|it| type_ids::is_capsule(it.type_id));
            if !is_capsule {
                return Err(BridgeRpcError {
                    code: "MustBeInCapsule".into(),
                    message: "Clone jump requires being in a capsule (not in any ship)".into(),
                    client_error: None,
                });
            }
        }

        // feat:clones.clone-jump-preconditions-and-fees: Infomorph Psychology I required for any clone action
        let psych_level = snap
            .skills
            .get(&char_id)
            .and_then(|m| m.get(&24242))
            .map(|s| s.level)
            .unwrap_or(0);
        if psych_level < 1 {
            return Err(BridgeRpcError {
                code: "InfomorphPsychologyRequired".into(),
                message: "Clone actions require Infomorph Psychology level 1 or higher".into(),
                client_error: None,
            });
        }

        // feat:clones.wormhole-clone-jump-ban:
        // Clone jumps into, out of or between wormhole systems are refused, except to and from Thera.
        // In-structure clone swaps inside a W-space Upwell structure are allowed.
        if !same_station {
            let dep_wh = crate::services::quasar_social_chat::is_wormhole_system(dep_sys_id) && dep_sys_id != THERA_SYSTEM_ID;
            let dest_wh = crate::services::quasar_social_chat::is_wormhole_system(dest_sys_id) && dest_sys_id != THERA_SYSTEM_ID;
            if dep_wh || dest_wh {
                return Err(BridgeRpcError {
                    code: "CannotCloneJumpInWormholeSpace".into(),
                    message: "Clone jumps into, out of or between wormhole systems are refused (except to/from Thera)".into(),
                    client_error: None,
                });
            }
        }

        // feat:clones.pochven-clone-restrictions:
        // Clone jumps into Pochven are refused. Clone bays in Pochven allow local clone swaps only.
        if !same_station {
            if dest_reg_id == POCHVEN_REGION_ID {
                return Err(BridgeRpcError {
                    code: "CannotCloneJumpToPochven".into(),
                    message: "Clone jumps into Pochven are refused; clone bays in Pochven allow local clone swaps only".into(),
                    client_error: None,
                });
            }
            if dep_reg_id == POCHVEN_REGION_ID {
                return Err(BridgeRpcError {
                    code: "CannotCloneJumpFromPochven".into(),
                    message: "Clone bays in Pochven allow local clone swaps only".into(),
                    client_error: None,
                });
            }
            if dest_loc_id == 60_015_187 {
                let war_fac = snap.characters.get(&char_id).and_then(|c| c.war_faction_id);
                if !matches!(war_fac, Some(500_010 | 500_011)) {
                    return Err(BridgeRpcError {
                        code: "FulcrumCloneRequiresPirateEnlistment".into(),
                        message: "Clone jump to The Fulcrum requires pirate militia enlistment".into(),
                        client_error: None,
                    });
                }
            }
        }

        // Enforce one-jump-clone-per-location invariant on departure (`ECO-127`): jumping away from
        // `departure_loc_id` turns the active body into a jump clone there, so refuse unless the
        // client explicitly confirmed destroying the existing local clone.
        let existing_dep_clone_ids: Vec<i64> = if same_station {
            Vec::new()
        } else {
            snap.jump_clones
                .get(&char_id)
                .map(|clones| {
                    clones
                        .iter()
                        .filter(|c| {
                            c.jump_clone_id != target_jc_id && c.location_id == departure_loc_id
                        })
                        .map(|c| c.jump_clone_id)
                        .collect()
                })
                .unwrap_or_default()
        };
        if !existing_dep_clone_ids.is_empty() && !confirm_destroy_existing {
            return Err(BridgeRpcError::new(
                "JumpCloneAlreadyAtStation",
                format!(
                    "Character already has a jump clone installed at {departure_loc_id}; confirm destruction before clone jumping"
                ),
            ));
        }

        // feat:clones.clone-jump-preconditions-and-fees:
        // Leaving current body behind at an NPC station costs 900,000 ISK, debited and journaled.
        // At an Upwell structure the owner sets the fee per standing, minimum 1 ISK (in-structure swap is free).
        if !same_structure_swap {
            let leave_behind_fee = if is_structure_id(departure_loc_id) {
                if let Some(acl_fee) = dep_custom_acl_fee {
                    acl_fee
                } else {
                    let owner_corp = snap.structures.get(&departure_loc_id).map(|s| s.owner_corp_id).unwrap_or(0);
                    let standing = snap
                        .characters
                        .get(&char_id)
                        .and_then(|c| c.standings.get(&owner_corp).copied())
                        .unwrap_or(0.0);
                    compute_structure_clone_fee_at(snap, departure_loc_id, standing, Some(now_unix))
                }
            } else {
                IskCents(NPC_LEAVE_BEHIND_FEE_CENTS)
            };

            let balance_after = {
                let ch = snap.characters.get_mut(&char_id).unwrap();
                let new_bal = ch.balance.checked_sub(leave_behind_fee).ok_or_else(|| {
                    BridgeRpcError {
                        code: "InsufficientFunds".into(),
                        message: format!("Leaving your clone behind requires {} ISK", leave_behind_fee.to_wire_f64()),
                        client_error: None,
                    }
                })?;
                ch.balance = new_bal;
                new_bal
            };

            if leave_behind_fee.0 > 0 {
                snap.append_journal(
                    char_id,
                    "CloneJumpFee",
                    IskCents(-leave_behind_fee.0),
                    balance_after,
                    if is_structure_id(departure_loc_id) {
                        format!("Clone jump leave-behind fee at structure {departure_loc_id}")
                    } else {
                        "Clone jump leave-behind body fee at NPC station".into()
                    },
                );
            }
            if is_structure_id(departure_loc_id) {
                if let Some(owner_corp_id) = snap.structures.get(&departure_loc_id).map(|st| st.owner_corp_id) {
                    crate::services::station_structure::structure_upwell_ops::credit_structure_owner_corp_div1(
                        snap, owner_corp_id, leave_behind_fee, 10, "CloneJumpFee", char_id,
                        format!("Clone jump leave-behind fee from {char_id} at structure {departure_loc_id}"), now_unix,
                    );
                }
            }
        }

        // Swap clone record to departure station (old body becomes jump clone at departure_loc_id),
        // destroying any confirmed duplicate clone already stored at `departure_loc_id`.
        if !existing_dep_clone_ids.is_empty() {
            if let Some(clones) = snap.jump_clones.get_mut(&char_id) {
                clones.retain(|c| !existing_dep_clone_ids.contains(&c.jump_clone_id));
            }
            crate::services::jump_clone_names::remove_jump_clone_names_in_snap(
                snap,
                &existing_dep_clone_ids,
            );
        }
        let jc_idx = {
            let clones = snap.jump_clones.entry(char_id).or_default();
            let idx = clones
                .iter()
                .position(|c| c.jump_clone_id == target_jc_id)
                .unwrap();
            clones[idx].location_id = departure_loc_id;
            idx
        };

        // Ensure character is placed in a Capsule (670 or 33328) at dest_loc_id, or spawn a fresh
        // capsule in space near the host ship for Clone Vat Bay jumps without hijacking unrelated pods.
        let cap_loc = if ship_clone_spawn_pos.is_some() { dest_sys_id as i64 } else { dest_loc_id };
        let cap_flag = if ship_clone_spawn_pos.is_some() { InventoryFlag::None } else { InventoryFlag::Hangar };
        let existing_capsule_id = if ship_clone_spawn_pos.is_some() {
            None
        } else {
            snap.items
                .items_owned_by(char_id)
                .find(|i| {
                    type_ids::is_capsule(i.type_id)
                        && i.location_id == cap_loc
                        && i.flag == cap_flag
                })
                .map(|i| i.item_id)
        };
        let capsule_id = if let Some(cid) = existing_capsule_id {
            cid
        } else {
            snap.next_entity_id += 1;
            let cid = snap.next_entity_id;
            snap.items.insert(
                cid,
                eve_db::InventoryItemRecord {
                    item_id: cid,
                    type_id: type_ids::CAPSULE,
                    owner_id: char_id,
                    location_id: cap_loc,
                    flag: cap_flag,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            cid
        };
        if let Some(pos) = ship_clone_spawn_pos {
            snap.item_positions.insert(capsule_id, pos);
        }

        // feat:clones.clone-jump-booster-and-implant-handling:
        // Skills, standings, corporation membership and active cerebral accelerators transfer.
        // Implants stay in old body (which becomes jump clone). Active boosters and side effects removed.
        let active_implants = {
            let char_implants = snap.active_implants.entry(char_id).or_default();
            if let Some(clones_mut) = snap.jump_clones.get_mut(&char_id) {
                std::mem::swap(char_implants, &mut clones_mut[jc_idx].implants);
            }
            char_implants.clone()
        };
        let boosters_stripped =
            crate::services::implant_plugging::sync_clone_jump_implants_and_boosters(
                &ctx.sde,
                snap,
                char_id,
            );

        let target_loc = if ship_clone_spawn_pos.is_some() {
            crate::router::TransitionLocation::Space { solar_system_id: dest_sys_id }
        } else if is_structure_id(dest_loc_id) {
            crate::router::TransitionLocation::Structure { solar_system_id: Some(dest_sys_id), structure_id: dest_loc_id }
        } else {
            crate::router::TransitionLocation::Station { solar_system_id: Some(dest_sys_id), station_id: dest_loc_id }
        };
        crate::router::apply_character_transition_in_snap(
            snap,
            &ctx.sde,
            char_id,
            target_loc,
            Some(capsule_id),
            false,
            false,
        )
        .map_err(|e| {
            BridgeRpcError::new(
                "CloneJumpTransitionFailed",
                format!("Failed to transition character on clone jump: {e}"),
            )
        })?;
        if !same_location_swap {
            if let Some(ch) = snap.characters.get_mut(&char_id) {
                ch.last_clone_jump_unix = now_unix;
            }
        }
        let cleared_zarzakh_gate = if dest_sys_id != 30_100_000 {
            snap.zarzakh_gate_locks.remove(&char_id).map(|(gid, _)| gid)
        } else {
            None
        };
        Ok((
            target_jc_id,
            departure_loc_id,
            dest_loc_id,
            dest_sys_id,
            dest_const_id,
            dest_reg_id,
            capsule_id,
            effective_cooldown,
            active_implants,
            boosters_stripped,
            cleared_zarzakh_gate,
            ship_clone_spawn_pos,
        ))
    });

    match res {
        Ok((
            jc_id,
            departure_loc_id,
            dest_loc_id,
            dest_sys_id,
            _dest_const_id,
            _dest_reg_id,
            capsule_id,
            cooldown_sec,
            active_implants,
            boosters_stripped,
            cleared_zarzakh_gate,
            ship_clone_spawn_pos,
        )) => {
            if let Some(locked_gate_id) = cleared_zarzakh_gate {
                crate::services::quasar_sov_services::publish_stargate_lock_deactivated_notice(
                    &ctx.quasar_gateway,
                    char_id,
                    30_100_000,
                    locked_gate_id,
                    now_unix,
                );
            }
            if let Some(spawn_pos) = ship_clone_spawn_pos {
                let (ch_corp_id, ch_alliance_id, ch_sec_status) = ctx.db.with_snapshot(|s| {
                    if let Some(ch) = s.characters.get(&char_id) {
                        let all_id = ch
                            .alliance_id
                            .or_else(|| s.corporations.get(&ch.corporation_id).and_then(|co| co.alliance_id))
                            .unwrap_or(-1);
                        (ch.corporation_id, all_id, ch.security_status)
                    } else {
                        (-1, -1, 0.0)
                    }
                });
                match ctx.systems.wake_for_session_arrival(
                    dest_sys_id,
                    crate::system_actor::SessionArrivalWakeReason::CloneJump,
                ) {
                    Ok(sys_handle) => {
                        let cap_sde = ctx.sde.types.get(&type_ids::CAPSULE);
                        sys_handle.try_spawn_ball_with_meta(
                            eve_destiny::Ball {
                                id: capsule_id,
                                type_id: type_ids::CAPSULE,
                                position: glam::DVec3::from_array(spawn_pos),
                                velocity: glam::DVec3::ZERO,
                                max_velocity: cap_sde
                                    .and_then(|t| t.default_attributes.get(&37).copied())
                                    .unwrap_or(335.0),
                                inertia: cap_sde
                                    .and_then(|t| t.default_attributes.get(&70).copied())
                                    .unwrap_or(0.25),
                                mass: cap_sde.map(|t| t.mass.max(1_000.0)).unwrap_or(16_000.0),
                                radius: cap_sde.map(|t| t.radius.max(15.0)).unwrap_or(15.0),
                                speed_fraction: 0.0,
                                mode: eve_destiny::MovementMode::Stop,
                            },
                            ctx.build_ship_combat_state(char_id, capsule_id, type_ids::CAPSULE),
                            eve_destiny::SlimItemMeta {
                                group_id: cap_sde.map(|t| t.group_id).unwrap_or(29),
                                category_id: 6,
                                owner_id: char_id,
                                char_id: Some(char_id),
                                corp_id: ch_corp_id,
                                alliance_id: ch_alliance_id,
                                security_status: ch_sec_status,
                                is_cloaked: false,
                                name: cap_sde.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
                                ..Default::default()
                            },
                        );
                    }
                    Err(err) => {
                        tracing::warn!(
                            solar_system_id = dest_sys_id,
                            char_id,
                            capsule_id,
                            error = %err,
                            "failed to wake destination system for ship clone jump capsule spawn"
                        );
                    }
                }
            }
            let clone_dock = if ship_clone_spawn_pos.is_some() {
                None
            } else {
                Some((dest_loc_id, is_structure_id(dest_loc_id)))
            };
            let timer_reason = if dest_loc_id == departure_loc_id {
                "clone_swap"
            } else {
                "clone_jump"
            };
            let clone_spec = crate::router::SessionTransitionSpec::for_kind(
                char_id,
                crate::router::TransitionKind::CloneJump {
                    solar_system_id: dest_sys_id,
                    dock_id: clone_dock,
                    ship_id: Some(capsule_id),
                },
                timer_reason,
            )
            .with_apply_db(false)
            .with_cleanup_departing_space(false)
            .with_sync_local_chat(false)
            .with_emit_on_session_changed(false);
            let _ = ctx.execute_session_transition_sync(Some(session), clone_spec);
            crate::services::space_destiny::record_session_change_timer(
                ctx,
                char_id,
                now_unix,
                dest_sys_id,
                0,
                timer_reason,
            );
            ctx.invalidate_bound_objects_for_session_transition(
                char_id,
                dest_sys_id,
                Some(departure_loc_id),
                timer_reason,
            );
            if timer_reason == "clone_jump" {
                crate::services::map_service::record_solar_system_visit(ctx, char_id, dest_sys_id);
            }
            if departure_loc_id != dest_loc_id {
                crate::services::jump_clone_names::emit_station_jump_clone_invalidated(
                    ctx,
                    char_id,
                    departure_loc_id,
                    false,
                );
            }
            crate::services::jump_clone_names::emit_station_jump_clone_invalidated(
                ctx,
                char_id,
                dest_loc_id,
                true,
            );
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnCloneJumpUpdate,
            );
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnServerImplantsChanged,
            );
            if boosters_stripped {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnServerBoostersChanged,
                );
            }
            ctx.push_brain_update(char_id);
            let implant_reps: Vec<PyRep> = active_implants
                .into_iter()
                .map(|t| PyRep::Integer(t as i64))
                .collect();
            Some(Ok(PyRep::keyval([
                ("jumpCloneID", PyRep::Integer(jc_id)),
                ("locationID", PyRep::Integer(dest_loc_id)),
                ("solarSystemID", PyRep::Integer(dest_sys_id as i64)),
                ("shipID", PyRep::Integer(capsule_id)),
                ("cooldownSeconds", PyRep::Integer(cooldown_sec as i64)),
                ("activeImplants", PyRep::List(implant_reps)),
            ])))
        }
        Err(e) => Some(Err(e)),
    }
}

pub use eve_db::CloneVatBayState;

pub fn load_clone_vat_bay_state(snap: &eve_db::WorldStateSnapshot) -> CloneVatBayState {
    snap.cluster_and_runtime.clone_vat_bay_state.clone()
}

pub fn save_clone_vat_bay_state(snap: &mut eve_db::WorldStateSnapshot, st: &CloneVatBayState) {
    snap.cluster_and_runtime.clone_vat_bay_state = st.clone();
}

/// Returns `true` iff `host_ship_id` is a Titan (`30`) or Rorqual (`883`) with a currently active Clone Vat Bay cycle.
pub fn is_ship_clone_vat_bay_active(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    host_ship_id: i64,
    now_unix: u64,
) -> bool {
    let valid_hull = snap
        .items
        .get(&host_ship_id)
        .and_then(|s| ctx.sde.types.get(&s.type_id))
        .is_some_and(|t| matches!(t.group_id, 30 | 883));
    if !valid_hull {
        return false;
    }
    let st = load_clone_vat_bay_state(snap);
    if let Some(&(mod_id, until_unix)) = st.active_by_ship.get(&host_ship_id) {
        return now_unix < until_unix
            && snap.module_online_states.get(&mod_id).copied().unwrap_or(true)
            && snap.module_active_states.contains(&mod_id);
    }
    false
}

fn collect_clone_vat_bay_fuel_stacks(
    s: &eve_db::WorldStateSnapshot,
    ship_id: i64,
    module_id: i64,
    char_id: i64,
    fuel_type: u32,
    needed: i32,
    now_unix: u64,
) -> Result<Vec<(i64, InventoryFlag, i32)>, BridgeRpcError> {
    let st = load_clone_vat_bay_state(s);
    if st.active_by_ship.get(&ship_id).is_some_and(|&(_, u)| now_unix < u) {
        return Err(BridgeRpcError {
            code: "ModuleAlreadyActive".into(),
            message: format!("Clone Vat Bay is already active on ship {ship_id}"),
            client_error: None,
        });
    }
    let Some(mod_it) = s.items.get(&module_id) else {
        return Err(BridgeRpcError::module_not_found(
            module_id,
            Some(ship_id),
            None,
            false,
            format!("Module {module_id} not found"),
        ));
    };
    if mod_it.location_id != ship_id || mod_it.owner_id != char_id {
        return Err(BridgeRpcError {
            code: "ModuleNotFitted".into(),
            message: format!("Module {module_id} is no longer fitted to ship {ship_id}"),
            client_error: None,
        });
    }
    let mut stacks: Vec<(i64, InventoryFlag, i32)> = s
        .items
        .values()
        .filter(|i| {
            i.location_id == ship_id
                && i.type_id == fuel_type
                && !i.singleton
                && i.quantity > 0
                && !s.is_item_or_ancestor_locked_or_impounded(i.item_id)
                && matches!(i.flag, InventoryFlag::SpecializedFuelBay | InventoryFlag::Cargo)
        })
        .map(|i| (i.item_id, i.flag, i.quantity))
        .collect();
    stacks.sort_by_key(|&(id, flg, _)| (if flg == InventoryFlag::SpecializedFuelBay { 0 } else { 1 }, id));
    let have: i64 = stacks.iter().map(|x| i64::from(x.2)).sum();
    if have < i64::from(needed) {
        return Err(BridgeRpcError {
            code: "NotEnoughFuel".into(),
            message: format!("Clone Vat Bay requires {needed} x type {fuel_type}, ship holds {have}"),
            client_error: None,
        });
    }
    Ok(stacks)
}

// parity: feat:modules.clone-vat-bay-fuel
/// Activates a Clone Vat Bay (`group_id == 815`) on a Titan (`30`) or Rorqual (`883`),
/// consuming Liquid Ozone once from fuel bay/cargo and immobilizing the ship (`feat:modules.clone-vat-bay-fuel`).
pub async fn activate_clone_vat_bay(
    ctx: &ServerContext,
    sys: &crate::system_actor::SystemHandle,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
) -> Result<PyRep, BridgeRpcError> {
    let (ship_type_id, mod_type_id) = ctx.db.with_snapshot(|s| {
        (
            s.items.get(&ship_id).map(|i| i.type_id).unwrap_or(0),
            s.items.get(&module_id).map(|i| i.type_id).unwrap_or(0),
        )
    });
    let ship_type = ctx.sde.types.get(&ship_type_id).ok_or_else(|| BridgeRpcError {
        code: "ShipNotFound".into(),
        message: "Ship type unknown".into(),
        client_error: None,
    })?;
    if !matches!(ship_type.group_id, 30 | 883) {
        return Err(BridgeRpcError {
            code: "ShipCannotFitModule".into(),
            message: "Clone Vat Bay requires a Titan or Rorqual".into(),
            client_error: None,
        });
    }
    if crate::services::inventory_fitting::fitting_module_cycles::is_ship_actively_cloaked(
        ctx, sys, ship_id,
    )
    .await
    {
        return Err(BridgeRpcError {
            code: "ShipCloaked".into(),
            message: "Cannot activate Clone Vat Bay while cloaked".into(),
            client_error: None,
        });
    }
    let mod_type = ctx.sde.types.get(&mod_type_id).ok_or_else(|| {
        BridgeRpcError::module_not_found(
            module_id,
            Some(ship_id),
            (mod_type_id > 0).then_some(i64::from(mod_type_id)),
            false,
            "Module type unknown",
        )
    })?;
    let (duration_ms, fuel_qty) = if let Ok(fit) = ctx.get_or_rebuild_ship_fitting(char_id, ship_id) {
        let ev = fit.evaluated_context(&ctx.sde);
        let m = ev.ship_located_items.iter().find(|m| m.item_id == module_id);
        let d = m.map(|m| m.get_attribute(eve_dogma::attr_ids::DURATION, &ctx.sde)).unwrap_or(0.0);
        let q = m.map(|m| m.get_attribute(714, &ctx.sde)).unwrap_or(0.0);
        (
            if d > 0.0 { d } else { mod_type.default_attributes.get(&73).copied().unwrap_or(300_000.0) },
            if q > 0.0 { q } else { mod_type.default_attributes.get(&714).copied().unwrap_or(200.0) },
        )
    } else {
        (
            mod_type.default_attributes.get(&73).copied().unwrap_or(300_000.0),
            mod_type.default_attributes.get(&714).copied().unwrap_or(200.0),
        )
    };
    let fuel_type = mod_type
        .default_attributes
        .get(&713)
        .copied()
        .map(|v| v as u32)
        .filter(|&v| v > 0)
        .unwrap_or(16_273);
    let needed = fuel_qty.max(1.0).ceil() as i32;

    let duration_s = (duration_ms / 1000.0).max(1.0);
    let now_unix = ctx.now_unix();
    let until_unix = now_unix.saturating_add(duration_s.ceil() as u64);

    struct ReservedCloneVatBayDb {
        consumed_items: Vec<(eve_db::InventoryItemRecord, i32)>,
        item_diffs: Vec<(eve_db::InventoryItemRecord, Option<eve_db::InventoryItemRecord>)>,
        prev_active_by_ship: Option<(i64, u64)>,
    }

    let (reserved, fuel_guard) = ctx.db.try_with_mut_snapshot(
        |s| -> Result<
            (
                ReservedCloneVatBayDb,
                crate::services::tactical_modules::ActiveFuelReserveGuard,
            ),
            BridgeRpcError,
        > {
            let stacks = collect_clone_vat_bay_fuel_stacks(
                s, ship_id, module_id, char_id, fuel_type, needed, now_unix,
            )?;
            let mut st = load_clone_vat_bay_state(s);
            let prev_active_by_ship = st.active_by_ship.get(&ship_id).copied();
            let mut consumed_items = Vec::new();
            let mut rem = needed;
            for (iid, _, qty) in stacks {
                if rem <= 0 {
                    break;
                }
                if let Some((pre, take)) = s.reserve_consume_stack_for_rollback(iid, rem.min(qty)) {
                    consumed_items.push((pre, take));
                    rem -= take;
                }
            }
            let item_diffs = consumed_items
                .iter()
                .map(|(pre, _)| (pre.clone(), s.items.get(&pre.item_id).cloned()))
                .collect();
            st.active_by_ship.insert(ship_id, (module_id, until_unix));
            save_clone_vat_bay_state(s, &st);
            let fuel_guard = ctx
                .active_fuel_reserves
                .begin_reserve(consumed_items.iter().map(|(pre, _)| pre.item_id));
            Ok((
                ReservedCloneVatBayDb {
                    consumed_items,
                    item_diffs,
                    prev_active_by_ship,
                },
                fuel_guard,
            ))
        },
    )?;

    if let Err(e) = crate::services::inventory_fitting::fitting_module_cycles::commit_module_cycle_atomic_with_notifications(
        ctx,
        sys,
        char_id,
        ship_id,
        crate::system_actor::ActiveModuleCycle {
            ship_id,
            module_id,
            module_type_id: mod_type.type_id,
            owner_char_id: Some(char_id),
            effect_name: "effects.CloneVatBay".to_string(),
            repeat: 0,
            duration_s,
            immobilize_self: true,
            started_at_unix: now_unix,
            ..Default::default()
        },
        false,
        false,
        true,
        crate::system_actor::ProtectionBreakReason::ModuleActivation,
    )
    .await
    {
        let _ = ctx.db.tx::<(), eve_db::TxError>(
            "rollback_clone_vat_bay_reserve",
            |wtx| {
                let diffs = wtx.snap.rollback_restore_consumed_stacks_if_exposed(
                    &reserved.consumed_items,
                    |pre, _, _| ctx.should_emit_item_on_exact_rollback(Some(&fuel_guard), pre.item_id),
                );
                let mut st = load_clone_vat_bay_state(wtx.snap);
                if st.active_by_ship.get(&ship_id).copied() == Some((module_id, until_unix)) {
                    match reserved.prev_active_by_ship {
                        Some(prev) => {
                            st.active_by_ship.insert(ship_id, prev);
                        }
                        None => {
                            st.active_by_ship.remove(&ship_id);
                        }
                    }
                    save_clone_vat_bay_state(wtx.snap, &st);
                }
                crate::router::delta_projection::push_item_diffs_tx_effects(
                    wtx.snap,
                    wtx.effects,
                    &ctx.sde,
                    char_id,
                    &diffs,
                );
                Ok(())
            },
        );
        drop(fuel_guard);
        if e.contains("CannotActivateCloaked") {
            return Err(BridgeRpcError::with_client_error(
                "ShipCloaked",
                e,
                eve_proto::ClientError::user(eve_proto::UserErrorKey::ShipCloaked),
            ));
        }
        return Err(
            crate::services::inventory_fitting::fitting_module_cycles::map_atomic_cycle_activation_error_for_ship(
                ctx,
                sys,
                char_id,
                ship_id,
                mod_type.type_id,
                None,
                None,
                e,
            )
            .await,
        );
    }

    ctx.emit_reserved_fuel_item_diffs(
        "emit_clone_vat_fuel_diffs",
        char_id,
        &reserved.item_diffs,
        fuel_guard,
    );

    // Mark DB active/online states AFTER actor commit so stale-cycle reconciliation inside
    // `activate_module_cycle_atomic` cannot strip `module_active_states` during reactivation.
    ctx.db.with_mut_snapshot(|s| {
        s.module_online_states.insert(module_id, true);
        s.module_active_states.insert(module_id);
    });

    Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("shipID", PyRep::Integer(ship_id)),
        ("active", PyRep::Bool(true)),
        ("cloneVatBayActive", PyRep::Bool(true)),
        ("fuelTypeID", PyRep::Integer(fuel_type as i64)),
        ("fuelConsumed", PyRep::Integer(needed as i64)),
        ("durationSeconds", PyRep::Real(duration_s)),
        ("activeUntilUnix", PyRep::Integer(until_unix as i64)),
    ]))
}

#[cfg(test)]
#[path = "character_clone_jump_rules_tests.rs"]
mod character_clone_jump_rules_tests;

#[path = "character_clone_jump_rules_cov_unit_tests.rs"]
#[cfg(test)]
mod character_clone_jump_rules_cov_unit_tests;

