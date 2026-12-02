//! `character_clones_implants` — Jump Clones, Implants, Standings, & PaperDoll (`CH-3`, `CH-4`, `S-4`).

#![forbid(unsafe_code)]

use crate::formulas::clone_jump_cooldown_seconds;
use crate::router::ServerContext;
use eve_db::{IskCents, JumpCloneRecord};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;

#[cfg(test)]
pub(crate) use super::character_paper_doll::paperdoll_data_keyval;

/// Canonical jump clone installation fee at NPC stations (`900,000 ISK` per `Jump_clones.md:20, 54`; `R23-P1-2`).
pub fn jump_clone_install_fee_cents() -> IskCents {
    IskCents::from_isk(900_000)
}

/// Resolves Upwell structure clone bay access and installation fee in cents (`0.0` ISK inclusive)
/// across per-service ACL rules (`23` / `35_894`), flat scalar `SETTING_CLONINGBAY_TAX` (`23`),
/// legacy `35_894` override, or the `900,000 ISK` canonical default when unconfigured.
fn resolve_structure_clone_install_fee_cents_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
    char_id: i64,
    now_unix: u64,
) -> Result<IskCents, BridgeRpcError> {
    if let Some(custom_fee) =
        crate::services::character_clone_jump_rules::check_structure_clone_bay_access_at(
            snap,
            structure_id,
            char_id,
            Some(now_unix),
        )?
    {
        return Ok(custom_fee);
    }
    let ext = crate::services::station_structure::structure_upwell_ops::load_ext_state(snap);
    if let Some(prof) =
        crate::services::structure_profile_services::effective_profile_for_structure(
            &ext,
            structure_id,
            Some(now_unix),
        )
    {
        if let Some(&legacy_isk) = prof.service_settings.get(&35_894) {
            return Ok(IskCents(legacy_isk.saturating_mul(100).max(0)));
        }
    }
    Ok(jump_clone_install_fee_cents())
}

pub fn handle_clones_and_sheet(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("jumpCloneSvc", "InstallCloneInStation") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if session.station_id.is_none() {
                return Some(Err(BridgeRpcError::new(
                    "MustBeDocked",
                    "InstallCloneInStation requires being docked at an NPC station",
                )));
            }
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let station_id = snap
                    .characters
                    .get(&char_id)
                    .and_then(|c| c.station_id)
                    .or(session.station_id)
                    .ok_or_else(|| {
                        BridgeRpcError::new(
                            "MustBeDocked",
                            "InstallCloneInStation requires being docked at an NPC station",
                        )
                    })?;
                let is_structure = snap.structures.contains_key(&station_id);
                let mut station_owner_corp_id: Option<i64> = None;
                let mut station_owner_faction_id: Option<i64> = None;
                if is_structure {
                    if !crate::services::character_clone_jump_rules::structure_has_online_clone_bay(
                        snap,
                        station_id,
                    ) {
                        return Err(BridgeRpcError::new(
                            "NoCloneBayService",
                            format!(
                                "Structure {station_id} does not have an online Standup Cloning Center service module fitted in a service slot"
                            ),
                        ));
                    }
                } else {
                    let station_info = ctx.sde.stations.get(&station_id).or_else(|| {
                        ctx.sde
                            .solar_systems
                            .values()
                            .flat_map(|s| s.stations.iter())
                            .find(|st| st.station_id == station_id)
                    });
                    let Some(station) = station_info else {
                        return Err(BridgeRpcError::new(
                            "StationNotFound",
                            format!("Station {station_id} not found in SDE"),
                        ));
                    };
                    if !crate::services::station_structure::npc_station_offers_service(
                        &ctx.sde,
                        station_id,
                        10,
                    ) && !crate::services::station_structure::npc_station_offers_service(
                        &ctx.sde,
                        station_id,
                        24,
                    ) {
                        return Err(BridgeRpcError::new(
                            "StationHasNoCloneBay",
                            format!(
                                "Station {} ({station_id}) does not have a medical/clone bay service",
                                station.name
                            ),
                        ));
                    }
                    station_owner_corp_id = Some(station.owner_corporation_id);
                    station_owner_faction_id = station.owner_faction_id;
                }
                if station_id == 60_015_187 {
                    let war_fac = snap.characters.get(&char_id).and_then(|c| c.war_faction_id);
                    if !matches!(war_fac, Some(500_010 | 500_011)) {
                        return Err(BridgeRpcError {
                            code: "FulcrumCloneRequiresPirateEnlistment".into(),
                            message: "Clone installation at The Fulcrum requires pirate militia enlistment".into(),
                            client_error: None,
                        });
                    }
                }
                // Enforce NPC station owner standing check (`feat:clones.jump-clone-install`)
                crate::services::character_clone_jump_rules::check_alpha_clone_install_capacity(snap, char_id)?;
                let resolved_structure_fee = if is_structure {
                    Some(resolve_structure_clone_install_fee_cents_in_snap(
                        snap,
                        station_id,
                        char_id,
                        ctx.now_unix(),
                    )?)
                } else {
                    None
                };
                if let Some(owner_corp_id) = station_owner_corp_id {
                    let corp_standing = snap
                        .characters
                        .get(&char_id)
                        .and_then(|c| c.standings.get(&owner_corp_id).copied())
                        .unwrap_or(0.0);
                    let faction_standing = station_owner_faction_id
                        .and_then(|fid| {
                            snap.characters
                                .get(&char_id)
                                .and_then(|c| c.standings.get(&fid).copied())
                        })
                        .unwrap_or(0.0);
                    if corp_standing < 0.0 || faction_standing < 0.0 {
                        return Err(BridgeRpcError {
                            code: "InsufficientStanding".into(),
                            message: format!(
                                "Character standing ({:.2}) with station owner {owner_corp_id} is below the required threshold (0.0) to install a jump clone",
                                corp_standing.min(faction_standing)
                            ),
                            client_error: None,
                        });
                    }
                }

                // Read Infomorph Psychology (24242), Advanced Infomorph Psychology (33407), Elite Infomorph Psychology (73910 / 55025),
                // and Infomorph Synchronizing (33399) from character's trained skills
                let skill_map = snap.skills.get(&char_id);
                let psych_level = skill_map
                    .and_then(|m| m.get(&24242))
                    .map(|s| s.level)
                    .unwrap_or(0);
                if psych_level < 1 {
                    return Err(BridgeRpcError {
                        code: "InfomorphPsychologyRequired".into(),
                        message: "Installing a jump clone requires Infomorph Psychology level 1 or higher".into(),
                        client_error: None,
                    });
                }
                let adv_psych_level = skill_map
                    .and_then(|m| m.get(&33407))
                    .map(|s| s.level)
                    .unwrap_or(0);
                let elite_psych_level = skill_map
                    .and_then(|m| m.get(&73910).or_else(|| m.get(&55025)))
                    .map(|s| s.level)
                    .unwrap_or(0);
                let max_clones = (psych_level as usize)
                    .saturating_add(adv_psych_level as usize)
                    .saturating_add(elite_psych_level as usize);
                let sync_level = skill_map
                    .and_then(|m| m.get(&33399))
                    .map(|s| s.level)
                    .unwrap_or(0);

                let clones = snap.jump_clones.entry(char_id).or_default();
                if clones.iter().any(|c| c.location_id == station_id) {
                    return Err(BridgeRpcError {
                        code: "JumpCloneAlreadyAtStation".into(),
                        message: format!(
                            "Character already has a jump clone installed at station {station_id}"
                        ),
                        client_error: None,
                    });
                }
                if clones.len() >= max_clones {
                    return Err(BridgeRpcError {
                        code: "MaxJumpClonesReached".into(),
                        message: format!(
                            "Character has reached the maximum of {max_clones} installed jump clones"
                        ),
                        client_error: None,
                    });
                }

                // Deduct canonical 900,000 ISK clone installation fee (`Jump_clones.md:20, 54`), or resolved structure clone bay fee
                let install_fee = resolved_structure_fee.unwrap_or_else(jump_clone_install_fee_cents);
                let Some(ch) = snap.characters.get_mut(&char_id) else {
                    return Err(BridgeRpcError {
                        code: "CharacterNotFound".into(),
                        message: format!("Character {char_id} not found"),
                        client_error: None,
                    });
                };
                let Some(new_bal) = ch.balance.checked_sub(install_fee) else {
                    return Err(BridgeRpcError {
                        code: "InsufficientFunds".into(),
                        message: format!("Installing a jump clone requires {} ISK", install_fee.to_wire_f64()),
                        client_error: None,
                    });
                };
                ch.balance = new_bal;
                if install_fee.0 > 0 {
                    snap.append_journal(
                        char_id,
                        "JumpCloneInstallationFee",
                        IskCents(-install_fee.0),
                        new_bal,
                        format!("Installed jump clone at station {station_id}"),
                    );
                    if is_structure {
                        if let Some(owner_corp_id) = snap.structures.get(&station_id).map(|s| s.owner_corp_id) {
                            crate::services::station_structure::structure_upwell_ops::credit_structure_owner_corp_div1(
                                snap, owner_corp_id, install_fee, 10, "JumpCloneInstallationFee", char_id,
                                format!("Jump clone installation fee from {char_id} at structure {station_id}"), ctx.now_unix(),
                            );
                        }
                    }
                }

                snap.next_entity_id += 1;
                let id = snap.next_entity_id;
                let clones = snap.jump_clones.entry(char_id).or_default();
                clones.push(JumpCloneRecord {
                    jump_clone_id: id,
                    character_id: char_id,
                    location_id: station_id,
                    implants: Vec::new(),
                });
                Ok((id, clone_jump_cooldown_seconds(sync_level), station_id))
            });
            match res {
                Ok((jc_id, cooldown_sec, station_id)) => {
                    crate::services::jump_clone_names::emit_station_jump_clone_invalidated(ctx, char_id, station_id, false);
                    Some(Ok(PyRep::keyval([
                        ("jumpCloneID", PyRep::Integer(jc_id)),
                        ("locationID", PyRep::Integer(station_id)),
                        ("cooldownSeconds", PyRep::Integer(cooldown_sec as i64)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("jumpCloneSvc", "InstallCloneInStructure") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                // Re-read docked structure from authoritative DB state inside the write
                // transaction so an undock race or stale session cannot install into a
                // structure the character is no longer docked in.
                let Some(structure_id) =
                    snap.characters.get(&char_id).and_then(|c| c.structure_id)
                else {
                    return Err(BridgeRpcError::new(
                        "MustBeDocked",
                        "InstallCloneInStructure requires being docked at an Upwell structure",
                    ));
                };
                crate::services::character_clone_jump_rules::check_alpha_clone_install_capacity(snap, char_id)?;
                if !snap.structures.contains_key(&structure_id) {
                    return Err(BridgeRpcError::new(
                        "StructureNotFound",
                        format!("Structure {structure_id} not found"),
                    ));
                }
                if !crate::services::character_clone_jump_rules::structure_has_online_clone_bay(
                    snap,
                    structure_id,
                ) {
                    return Err(BridgeRpcError::new(
                        "NoCloneBayService",
                        format!(
                            "Structure {structure_id} does not have an online Standup Cloning Center service module fitted in a service slot"
                        ),
                    ));
                }
                let resolved_structure_fee =
                    resolve_structure_clone_install_fee_cents_in_snap(
                        snap,
                        structure_id,
                        char_id,
                        ctx.now_unix(),
                    )?;

                let skill_map = snap.skills.get(&char_id);
                let psych_level = skill_map
                    .and_then(|m| m.get(&24242))
                    .map(|s| s.level)
                    .unwrap_or(0);
                if psych_level < 1 {
                    return Err(BridgeRpcError {
                        code: "InfomorphPsychologyRequired".into(),
                        message: "Installing a jump clone requires Infomorph Psychology level 1 or higher".into(),
                        client_error: None,
                    });
                }
                let adv_psych_level = skill_map
                    .and_then(|m| m.get(&33407))
                    .map(|s| s.level)
                    .unwrap_or(0);
                let elite_psych_level = skill_map
                    .and_then(|m| m.get(&73910).or_else(|| m.get(&55025)))
                    .map(|s| s.level)
                    .unwrap_or(0);
                let max_clones = (psych_level as usize)
                    .saturating_add(adv_psych_level as usize)
                    .saturating_add(elite_psych_level as usize);
                let sync_level = skill_map
                    .and_then(|m| m.get(&33399))
                    .map(|s| s.level)
                    .unwrap_or(0);

                let clones = snap.jump_clones.entry(char_id).or_default();
                if clones.iter().any(|c| c.location_id == structure_id) {
                    return Err(BridgeRpcError {
                        code: "JumpCloneAlreadyAtStation".into(),
                        message: format!(
                            "Character already has a jump clone installed at structure {structure_id}"
                        ),
                        client_error: None,
                    });
                }
                if clones.len() >= max_clones {
                    return Err(BridgeRpcError {
                        code: "MaxJumpClonesReached".into(),
                        message: format!(
                            "Character has reached the maximum of {max_clones} installed jump clones"
                        ),
                        client_error: None,
                    });
                }

                let install_fee = resolved_structure_fee;
                let Some(ch) = snap.characters.get_mut(&char_id) else {
                    return Err(BridgeRpcError {
                        code: "CharacterNotFound".into(),
                        message: format!("Character {char_id} not found"),
                        client_error: None,
                    });
                };
                let Some(new_bal) = ch.balance.checked_sub(install_fee) else {
                    return Err(BridgeRpcError {
                        code: "InsufficientFunds".into(),
                        message: format!("Installing a jump clone requires {} ISK", install_fee.to_wire_f64()),
                        client_error: None,
                    });
                };
                ch.balance = new_bal;
                if install_fee.0 > 0 {
                    snap.append_journal(
                        char_id,
                        "JumpCloneInstallationFee",
                        IskCents(-install_fee.0),
                        new_bal,
                        format!("Installed jump clone at structure {structure_id}"),
                    );
                    if let Some(owner_corp_id) = snap.structures.get(&structure_id).map(|s| s.owner_corp_id) {
                        crate::services::station_structure::structure_upwell_ops::credit_structure_owner_corp_div1(
                            snap, owner_corp_id, install_fee, 10, "JumpCloneInstallationFee", char_id,
                            format!("Jump clone installation fee from {char_id} at structure {structure_id}"), ctx.now_unix(),
                        );
                    }
                }

                snap.next_entity_id += 1;
                let id = snap.next_entity_id;
                let clones = snap.jump_clones.entry(char_id).or_default();
                clones.push(JumpCloneRecord {
                    jump_clone_id: id,
                    character_id: char_id,
                    location_id: structure_id,
                    implants: Vec::new(),
                });
                Ok((id, clone_jump_cooldown_seconds(sync_level), structure_id))
            });
            match res {
                Ok((jc_id, cooldown_sec, structure_id)) => {
                    crate::services::jump_clone_names::emit_station_jump_clone_invalidated(ctx, char_id, structure_id, false);
                    Some(Ok(PyRep::keyval([
                        ("jumpCloneID", PyRep::Integer(jc_id)),
                        ("locationID", PyRep::Integer(structure_id)),
                        ("cooldownSeconds", PyRep::Integer(cooldown_sec as i64)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("jumpCloneSvc", "SetJumpCloneName") => {
            handle_set_jump_clone_name(ctx, session, args)
        }

        ("jumpCloneSvc", "ValidateInstallJumpClone") => {
            handle_validate_install_jump_clone(ctx, session, args)
        }
        ("jumpCloneSvc", "GetShipCloneState") => {
            handle_get_ship_clone_state(ctx, session, args)
        }

        ("jumpCloneSvc", "ResetLastCloneJumpTime") => {
            Some(crate::services::sov_services::handle_reset_last_clone_jump_time(ctx, session))
        }
        ("jumpCloneSvc", "GetCloneState") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (clone_rows, implant_rows, last_jump) = ctx.db.with_snapshot(|snap| {
                let mut c_rows = Vec::new();
                let mut i_rows = Vec::new();
                if let Some(clones) = snap.jump_clones.get(&char_id) {
                    for c in clones {
                        c_rows.push(vec![
                            PyRep::Integer(c.jump_clone_id),
                            PyRep::Integer(c.location_id),
                            PyRep::String(crate::services::jump_clone_names::name_of(snap, c.jump_clone_id)),
                        ]);
                        for (idx, &imp_tid) in c.implants.iter().enumerate() {
                            let implant_id = c
                                .jump_clone_id
                                .max(1)
                                .saturating_mul(1_000)
                                .saturating_add((idx as i64) + 1);
                            i_rows.push(vec![
                                PyRep::Integer(c.jump_clone_id),
                                PyRep::Integer(implant_id),
                                PyRep::Integer(imp_tid as i64),
                            ]);
                        }
                    }
                }
                let last_jump = snap.characters.get(&char_id).and_then(|ch| {
                    if ch.last_clone_jump_unix > 0 {
                        Some(PyRep::Integer((ch.last_clone_jump_unix as i64 + 11644473600) * 10_000_000))
                    } else {
                        None
                    }
                }).unwrap_or(PyRep::None);
                (c_rows, i_rows, last_jump)
            });
            let clones_rs = PyRep::rowset(vec!["jumpCloneID", "locationID", "cloneName"], clone_rows);
            Some(Ok(PyRep::keyval([
                ("clones", clones_rs),
                ("implants", PyRep::rowset(vec!["jumpCloneID", "implantID", "typeID"], implant_rows)),
                ("timeLastJump", last_jump),
            ])))
        }

        ("jumpCloneSvc", "GetStationCloneState") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(docked_loc_id) = session.station_id.or(session.structure_id) else {
                return Some(Err(BridgeRpcError {
                    code: "MustBeDocked".into(),
                    message:
                        "GetStationCloneState requires being docked at a station or structure"
                            .into(),
                    client_error: None,
                }));
            };
            let rows = ctx.db.with_snapshot(|snap| {
                snap.jump_clones
                    .get(&char_id)
                    .map(|clones| {
                        clones
                            .iter()
                            .filter(|c| c.location_id == docked_loc_id)
                            .map(|c| {
                                vec![
                                    PyRep::Integer(c.jump_clone_id),
                                    PyRep::Integer(c.location_id),
                                    PyRep::String(crate::services::jump_clone_names::name_of(snap, c.jump_clone_id)),
                                ]
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });
            Some(Ok(PyRep::rowset(vec!["jumpCloneID", "locationID", "cloneName"], rows)))
        }

        ("jumpCloneSvc", "GetPriceForClone") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(docked_loc_id) = session.station_id.or(session.structure_id) else {
                return Some(Err(BridgeRpcError {
                    code: "MustBeDocked".into(),
                    message: "GetPriceForClone requires being docked at a station or structure"
                        .into(),
                    client_error: None,
                }));
            };
            let is_npc_clone_station = ctx
                .sde
                .solar_systems
                .values()
                .flat_map(|s| s.stations.iter())
                .any(|st| st.station_id == docked_loc_id && st.has_clone_bay);
            let now_unix = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| -> Result<f64, BridgeRpcError> {
                if is_npc_clone_station {
                    return Ok(jump_clone_install_fee_cents().to_wire_f64());
                }
                if !crate::services::character_clone_jump_rules::structure_has_online_clone_bay(
                    snap,
                    docked_loc_id,
                ) {
                    return Err(BridgeRpcError {
                        code: "StationHasNoCloneBay".into(),
                        message: format!(
                            "Facility {docked_loc_id} does not have an active clone bay"
                        ),
                        client_error: None,
                    });
                }
                let fee = resolve_structure_clone_install_fee_cents_in_snap(
                    snap,
                    docked_loc_id,
                    char_id,
                    now_unix,
                )?;
                Ok(fee.to_wire_f64())
            });
            Some(res.map(PyRep::Real))
        }

        ("jumpCloneSvc", "CloneJump") => {
            crate::services::character_clone_jump_rules::handle_clone_jump(ctx, session, args)
        }

        ("jumpCloneSvc", "DestroyInstalledClone") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let jc_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            if jc_id <= 0 {
                return Some(Err(BridgeRpcError::new(
                    "InvalidJumpCloneID",
                    "DestroyInstalledClone requires a positive jump clone ID",
                )));
            }
            let removed_loc = match ctx.db.try_with_mut_snapshot(|snap| {
                let Some(clones) = snap.jump_clones.get_mut(&char_id) else {
                    return Err(BridgeRpcError::new(
                        "CloneNotFound",
                        format!("Jump clone {jc_id} not found for character {char_id}"),
                    ));
                };
                let Some(pos) = clones.iter().position(|c| c.jump_clone_id == jc_id) else {
                    return Err(BridgeRpcError::new(
                        "CloneNotFound",
                        format!("Jump clone {jc_id} not found for character {char_id}"),
                    ));
                };
                let loc = clones.swap_remove(pos).location_id;
                if clones.is_empty() {
                    snap.jump_clones.remove(&char_id);
                }
                crate::services::jump_clone_names::remove_jump_clone_names_in_snap(snap, &[jc_id]);
                Ok(loc)
            }) {
                Ok(loc) => loc,
                Err(e) => return Some(Err(e)),
            };
            crate::services::jump_clone_names::emit_station_jump_clone_invalidated(
                ctx,
                char_id,
                removed_loc,
                false,
            );
            Some(Ok(PyRep::Bool(true)))
        }

        ("charMgr", "ListStations") | ("charUnboundMgr", "ListStations") => {
            Some(handle_list_stations(ctx, session, args, _kwargs))
        }

        // CH-3/4/5: PaperDoll, Character Sheet, Standings, Contacts, & Online Status
        _ => super::character_paper_doll::handle_paperdoll(ctx, session, service, method, args)
            .or_else(|| {
                super::character_sheet_standings::handle_sheet_and_standings(
                    ctx, session, service, method, args,
                )
            })
            .or_else(|| {
                super::character_contacts::handle_contacts(ctx, session, service, method, args, _kwargs)
            }),
    }
}

fn handle_set_jump_clone_name(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    Some(crate::services::jump_clone_names::set_jump_clone_name(
        ctx, session, args,
    ))
}

fn handle_validate_install_jump_clone(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    Some(crate::services::jump_clone_names::validate_install_jump_clone(
        ctx, session, args,
    ))
}

pub(crate) use crate::services::inventory_fitting::fitting_containers_ships_ops::handle_list_stations;

fn handle_get_ship_clone_state(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    Some(crate::services::jump_clone_names::get_ship_clone_state(
        ctx, session, args,
    ))
}

use crate::router::rpc_registry::{
    rpc_entry, rpc_entry_with_caller, RpcCallerClass, RpcDispatchHandler, RpcEntry, RpcSceneClass,
};

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry_with_caller("charUnboundMgr", "GetCharacterInfo", RpcCallerClass::Account, RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("charMgr", "GetCharacterInfo", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "InstallCloneInStation", RpcDispatchHandler::Sync(handle_clones_and_sheet)).with_scene(RpcSceneClass::Docked),
    rpc_entry("jumpCloneSvc", "InstallCloneInStructure", RpcDispatchHandler::Sync(handle_clones_and_sheet)).with_scene(RpcSceneClass::Docked),
    rpc_entry("jumpCloneSvc", "SetJumpCloneName", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "ValidateInstallJumpClone", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "ResetLastCloneJumpTime", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "GetCloneState", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "GetStationCloneState", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "GetShipCloneState", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "GetPriceForClone", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("jumpCloneSvc", "CloneJump", RpcDispatchHandler::Sync(handle_clones_and_sheet)).with_scene(RpcSceneClass::Docked),
    rpc_entry("jumpCloneSvc", "DestroyInstalledClone", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("standingMgr", "GetCharStandings", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("standingMgr", "GetStandingTransactions", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("paperDollServer", "GetMyPaperDollData", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry_with_caller("paperDollServer", "GetPaperDollData", RpcCallerClass::Account, RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry_with_caller("paperDollServer", "GetPaperDollDataBatch", RpcCallerClass::Account, RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry_with_caller("paperDollServer", "GetPaperDollPortraitDataFor", RpcCallerClass::Account, RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("paperDollServer", "UpdateExistingCharacterFull", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("paperDollServer", "UpdateExistingCharacterLimited", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("charMgr", "ListStations", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
    rpc_entry("charUnboundMgr", "ListStations", RpcDispatchHandler::Sync(handle_clones_and_sheet)),
];

#[cfg(test)]
#[path = "character_clones_implants_tests.rs"]
mod character_clones_implants_tests;

#[cfg(test)]
#[path = "character_clones_implants_edges2_tests.rs"]
mod character_clones_implants_edges2_tests;

