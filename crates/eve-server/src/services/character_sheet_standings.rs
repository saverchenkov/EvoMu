//! `character_sheet_standings` — Character sheet (`charUnboundMgr`/`charMgr.GetCharacterInfo`)
//! and NPC/faction/character standings (`standingMgr`) extracted from `character_clones_implants.rs` (`ECO-71`).

#![forbid(unsafe_code)]

use super::{alpha_skill_cap_for_character, catch_up_skill_queue, effective_character_attributes};
use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

/// Handles `charUnboundMgr.GetCharacterInfo`, `charMgr.GetCharacterInfo`, and `standingMgr` RPCs.
pub(crate) fn handle_sheet_and_standings(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("charUnboundMgr", "GetCharacterInfo") | ("charMgr", "GetCharacterInfo") => {
            let user_id = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let chars = ctx.db.get_characters_for_user(user_id);
            let target_char_id = args
                .split_first()
                .and_then(|(first, _)| first.as_i64())
                .or(session.character_id);
            let Some(cid) = target_char_id else {
                return Some(Err(BridgeRpcError::new(
                    "CharacterNotSelected",
                    "GetCharacterInfo requires an explicit charID argument or selected character",
                )));
            };
            if !chars.iter().any(|ch| ch.character_id == cid) {
                return Some(Err(BridgeRpcError::new(
                    "CharacterOwnershipMismatch",
                    format!("Character {cid} does not belong to user {user_id}"),
                )));
            }
            catch_up_skill_queue(ctx, cid);
            let Some(c) = ctx.db.get_character(cid).ok() else {
                return Some(Err(BridgeRpcError::new(
                    "CharacterNotFound",
                    format!("Character {cid} not found"),
                )));
            };
            let sheet = ctx.db.with_snapshot(|snap| {
                let (ship_type_id, ship_name) = snap
                    .items
                    .get(&c.active_ship_id)
                    .map(|item| {
                        let nm = snap
                            .item_custom_names
                            .get(&item.item_id)
                            .cloned()
                            .or_else(|| ctx.esi_state.get_custom_item_name(item.item_id))
                            .or_else(|| ctx.sde.types.get(&item.type_id).map(|t| t.name.clone()))
                            .unwrap_or_else(|| format!("Ship {}", item.type_id));
                        (item.type_id as i64, nm)
                    })
                    .unwrap_or((0, String::new()));
                let (doll_dna, portrait_meta) = snap
                    .character_doll_info
                    .get(&cid)
                    .cloned()
                    .unwrap_or_else(|| {
                        (
                            format!("bloodline:{}", c.bloodline_id),
                            "portrait:default".to_string(),
                        )
                    });
                let queue = snap.skill_queues.get(&cid).cloned().unwrap_or_default();
                let (training_skill_id, training_level, training_start_sp, training_dest_sp) = queue
                    .split_first()
                    .map(|(q, _)| {
                        (
                            q.type_id as i64,
                            q.target_level as i64,
                            q.start_sp,
                            q.end_sp,
                        )
                    })
                    .unwrap_or((0, 0, 0.0, 0.0));
                let mut skills_list = Vec::new();
                if let Some(smap) = snap.skills.get(&cid) {
                    let mut sorted: Vec<_> = smap.values().collect();
                    sorted.sort_by_key(|s| s.type_id);
                    for s in sorted {
                        let active_lvl = if c.clone_grade <= 1 {
                            s.level.min(alpha_skill_cap_for_character(
                                &ctx.sde,
                                c.race_id,
                                s.type_id,
                            ))
                        } else {
                            s.level
                        };
                        skills_list.push(PyRep::keyval([
                            ("typeID", PyRep::Integer(s.type_id as i64)),
                            ("skillLevel", PyRep::Integer(s.level as i64)),
                            ("activeSkillLevel", PyRep::Integer(active_lvl as i64)),
                            ("skillPoints", PyRep::Real(s.skill_points)),
                        ]));
                    }
                }
                let implants_list: Vec<PyRep> = snap
                    .active_implants
                    .get(&cid)
                    .map(|v| v.iter().map(|&tid| PyRep::Integer(tid as i64)).collect())
                    .unwrap_or_default();
                let jump_clones_list: Vec<PyRep> = snap
                    .jump_clones
                    .get(&cid)
                    .map(|v| {
                        v.iter()
                            .map(|jc| {
                                PyRep::keyval([
                                    ("jumpCloneID", PyRep::Integer(jc.jump_clone_id)),
                                    ("locationID", PyRep::Integer(jc.location_id)),
                                    (
                                        "implants",
                                        PyRep::List(
                                            jc.implants
                                                .iter()
                                                .map(|&t| PyRep::Integer(t as i64))
                                                .collect(),
                                        ),
                                    ),
                                ])
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut standings_entries: Vec<_> = c.standings.iter().collect();
                standings_entries.sort_by_key(|(&fid, _)| fid);
                let standings_list: Vec<PyRep> = standings_entries
                    .into_iter()
                    .map(|(&from_id, &val)| {
                        PyRep::keyval([
                            ("fromID", PyRep::Integer(from_id)),
                            ("standing", PyRep::Real(val)),
                        ])
                    })
                    .collect();
                let kill_rights_list: Vec<PyRep> = snap
                    .kill_rights
                    .values()
                    .filter(|kr| kr.owner_id == cid || kr.target_id == cid)
                    .map(|kr| {
                        PyRep::keyval([
                            ("killRightID", PyRep::Integer(kr.kill_right_id)),
                            ("fromID", PyRep::Integer(kr.owner_id)),
                            ("toID", PyRep::Integer(kr.target_id)),
                            ("isActiveSuspect", PyRep::Bool(kr.is_active_suspect)),
                            ("price", PyRep::Real(kr.activation_fee.to_wire_f64())),
                        ])
                    })
                    .collect();
                let (eff_cha, eff_int, eff_mem, eff_per, eff_wil) =
                    effective_character_attributes(&ctx.sde, snap, cid);
                let attrs_kv = PyRep::keyval([
                    ("charisma", PyRep::Integer(eff_cha.round() as i64)),
                    ("intelligence", PyRep::Integer(eff_int.round() as i64)),
                    ("memory", PyRep::Integer(eff_mem.round() as i64)),
                    ("perception", PyRep::Integer(eff_per.round() as i64)),
                    ("willpower", PyRep::Integer(eff_wil.round() as i64)),
                    ("baseCharisma", PyRep::Integer(c.neural.charisma as i64)),
                    (
                        "baseIntelligence",
                        PyRep::Integer(c.neural.intelligence as i64),
                    ),
                    ("baseMemory", PyRep::Integer(c.neural.memory as i64)),
                    ("basePerception", PyRep::Integer(c.neural.perception as i64)),
                    ("baseWillpower", PyRep::Integer(c.neural.willpower as i64)),
                    ("bonusRemaps", PyRep::Integer(c.neural.bonus_remaps as i64)),
                    (
                        "lastRemapDate",
                        c.neural
                            .last_remap_unix
                            .map(|u| PyRep::Integer(u as i64))
                            .unwrap_or(PyRep::None),
                    ),
                    (
                        "accruedRemapCooldownDate",
                        c.neural
                            .remap_cooldown_until_unix
                            .map(|u| PyRep::Integer(u as i64))
                            .unwrap_or(PyRep::None),
                    ),
                ]);

                let (medals_list, decorations_list) =
                    crate::services::fleet_social::fleet_social_corps::get_character_medals_and_decorations(snap, cid);

                PyRep::keyval([
                    ("characterID", PyRep::Integer(c.character_id)),
                    ("characterName", PyRep::String(c.name)),
                    ("corporationID", PyRep::Integer(c.corporation_id)),
                    (
                        "allianceID",
                        c.alliance_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                    ),
                    ("stationID", PyRep::Integer(c.station_id.unwrap_or(0))),
                    (
                        "structureID",
                        c.structure_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                    ),
                    ("solarSystemID", PyRep::Integer(c.solar_system_id as i64)),
                    (
                        "constellationID",
                        PyRep::Integer(c.constellation_id as i64),
                    ),
                    ("regionID", PyRep::Integer(c.region_id as i64)),
                    ("raceID", PyRep::Integer(c.race_id as i64)),
                    ("bloodlineID", PyRep::Integer(c.bloodline_id as i64)),
                    ("ancestryID", PyRep::Integer(c.ancestry_id as i64)),
                    ("schoolID", PyRep::Integer(c.school_id as i64)),
                    ("gender", PyRep::Integer(c.gender as i64)),
                    ("createDateTime", PyRep::Integer(c.create_date_unix as i64)),
                    ("balance", PyRep::Real(c.balance.to_wire_f64())),
                    ("skillPoints", PyRep::Real(c.skill_points)),
                    ("freeSkillPoints", PyRep::Real(c.free_skill_points)),
                    ("securityStatus", PyRep::Real(c.security_status)),
                    ("cloneGrade", PyRep::Integer(c.clone_grade as i64)),
                    ("shipID", PyRep::Integer(c.active_ship_id)),
                    ("shipTypeID", PyRep::Integer(ship_type_id)),
                    ("shipName", PyRep::String(ship_name)),
                    ("dollInfo", PyRep::String(doll_dna.clone())),
                    ("paperdollState", PyRep::String(doll_dna)),
                    ("portraitInfo", PyRep::String(portrait_meta)),
                    ("trainingSkillTypeID", PyRep::Integer(training_skill_id)),
                    ("trainingToLevel", PyRep::Integer(training_level)),
                    ("trainingStartSP", PyRep::Real(training_start_sp)),
                    ("trainingDestinationSP", PyRep::Real(training_dest_sp)),
                    ("skillQueueLength", PyRep::Integer(queue.len() as i64)),
                    ("skills", PyRep::List(skills_list)),
                    ("attributes", attrs_kv),
                    ("implants", PyRep::List(implants_list)),
                    ("jumpClones", PyRep::List(jump_clones_list)),
                    ("standings", PyRep::List(standings_list)),
                    ("killRights", PyRep::List(kill_rights_list)),
                    ("medals", PyRep::List(medals_list)),
                    ("decorations", PyRep::List(decorations_list)),
                ])
            });
            if service == "charUnboundMgr" {
                Some(Ok(PyRep::List(vec![sheet])))
            } else {
                Some(Ok(sheet))
            }
        }

        ("standingMgr", "GetCharStandings") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rows = ctx.db.with_snapshot(|snap| {
                snap.characters
                    .get(&char_id)
                    .map(|c| {
                        let mut entries: Vec<(i64, f64)> = c
                            .standings
                            .iter()
                            .filter(|(&from_id, _)| {
                                crate::services::agents_missions::agents_standings_arcs::is_valid_standing_owner_id(
                                    ctx, snap, from_id,
                                )
                            })
                            .map(|(&from_id, &val)| (from_id, val))
                            .collect();
                        entries.sort_by_key(|&(fid, _)| fid);
                        entries
                            .into_iter()
                            .map(|(from_id, val)| vec![PyRep::Integer(from_id), PyRep::Real(val)])
                            .collect()
                    })
                    .unwrap_or_default()
            });
            Some(Ok(PyRep::rowset(vec!["fromID", "standing"], rows)))
        }

        ("standingMgr", "GetStandingTransactions") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let from_filter = args
                .split_first()
                .and_then(|(first, _)| first.as_i64())
                .filter(|&id| id > 0);
            let rows = ctx.db.with_snapshot(|snap| {
                snap.standing_transactions
                    .get(&char_id)
                    .map(|txs| {
                        txs.iter()
                            .filter(|tx| {
                                from_filter.map_or(true, |f| f == tx.from_id)
                                    && crate::services::agents_missions::agents_standings_arcs::is_valid_standing_owner_id(
                                        ctx, snap, tx.from_id,
                                    )
                                    && crate::services::agents_missions::agents_standings_arcs::is_valid_standing_owner_id(
                                        ctx, snap, tx.to_id,
                                    )
                            })
                            .map(|tx| {
                                vec![
                                    PyRep::Integer(tx.event_id),
                                    PyRep::Integer(tx.from_id),
                                    PyRep::Integer(tx.to_id),
                                    PyRep::Real(tx.modification),
                                    PyRep::Integer(tx.event_type_id),
                                ]
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            });
            Some(Ok(PyRep::rowset(
                vec!["eventID", "fromID", "toID", "modification", "eventTypeID"],
                rows,
            )))
        }

        _ => None,
    }
}
