//! `character_contacts` — Character Sheet, Biography, Owner Notes, Contacts, Labels, Blocklist, & Home Station (`CH-4`).

#![forbid(unsafe_code)]

use crate::router::esi_runtime_state::EsiContactEntry;
use crate::router::{NotificationTarget, ServerContext};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::classification::{
    classify_owner, is_player_corporation, is_station_id, is_structure_id, OwnerKind,
};
use std::collections::HashMap;

pub use crate::domain::mail::is_blocked_by;
pub use crate::services::fleet_social::fleet_social_persistence::{
    label_ids_from_mask, label_mask_from_ids, sync_char_contacts_to_db,
};

#[path = "character_contacts_helpers.rs"]
mod character_contacts_helpers;
#[allow(unused_imports)]
pub use character_contacts_helpers::{
    is_character_online, notify_watchlist_logon, notify_watchlist_presence, parse_id_list,
};
pub(crate) use character_contacts_helpers::check_mail_recipient_blocks;
use character_contacts_helpers::{
    handle_home_station_candidates, handle_self_destruct_clone,
};


/// Converts Unix epoch seconds (or pre-converted FILETIME ticks) to 64-bit Win32 FILETIME ticks.
fn unix_to_filetime(ts: u64) -> i64 {
    if ts > 100_000_000_000 {
        ts as i64
    } else {
        ((ts as i64) + 11_644_473_600) * 10_000_000
    }
}

pub fn handle_contacts(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("charMgr", "GetPublicInfo3") => {
            let target_char_id = args
                .first()
                .and_then(|a| a.as_i64())
                .or(session.character_id);
            let Some(cid) = target_char_id else {
                return Some(Err(BridgeRpcError { code: "CharacterNotSelected".into(), message: "GetPublicInfo3 requires an explicit charID or selected character".into(), client_error: None }));
            };
            let res = ctx.db.with_snapshot(|snap| {
                snap.characters.get(&cid).cloned().map(|mut c| {
                    if c.alliance_id.is_none() {
                        c.alliance_id = snap.corporations.get(&c.corporation_id).and_then(|co| co.alliance_id);
                    }
                    let (_, portrait) = snap.character_doll_info.get(&cid).cloned().unwrap_or_else(|| (String::new(), format!("portrait:bloodline:{}", c.bloodline_id)));
                    (c, portrait)
                })
            });
            let Some((c, portrait_info)) = res else {
                return Some(Err(BridgeRpcError { code: "CharacterNotFound".into(), message: format!("Character {cid} not found"), client_error: None }));
            };
            let (war_fac, rank) = c.war_faction_id.map(|wfid| {
                let st = c.standings.get(&wfid).copied().unwrap_or(0.0);
                (Some(wfid), crate::services::fw_services::calculate_militia_rank(st))
            }).unwrap_or((None, 0));
            let create_date_ft = unix_to_filetime(c.create_date_unix);
            let war_fac_rep = war_fac.map(PyRep::Integer).unwrap_or(PyRep::None);
            // V24 callers (`characterInfoWindow`, `infoContentBase`, `charsheet/membership`,
            // `nodegraph`) evaluate `if info:` and index `info[0].<col>` on a 1-row Rowset (#1456).
            Some(Ok(PyRep::rowset(
                vec![
                    "characterID",
                    "characterName",
                    "corporationID",
                    "allianceID",
                    "raceID",
                    "bloodlineID",
                    "ancestryID",
                    "schoolID",
                    "securityStatus",
                    "description",
                    "title",
                    "gender",
                    "createDateTime",
                    "startDateTime",
                    "portraitInfo",
                    "warFactionID",
                    "militiaFactionID",
                    "militiaRank",
                    "rank",
                ],
                vec![vec![
                    PyRep::Integer(c.character_id),
                    PyRep::String(c.name),
                    PyRep::Integer(c.corporation_id),
                    c.alliance_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                    PyRep::Integer(c.race_id as i64),
                    PyRep::Integer(c.bloodline_id as i64),
                    PyRep::Integer(c.ancestry_id as i64),
                    PyRep::Integer(c.school_id as i64),
                    PyRep::Real(c.security_status),
                    PyRep::String(c.description),
                    PyRep::String(c.title),
                    PyRep::Integer(c.gender as i64),
                    PyRep::Integer(create_date_ft),
                    PyRep::Integer(create_date_ft),
                    PyRep::String(portrait_info),
                    war_fac_rep.clone(),
                    war_fac_rep,
                    PyRep::Integer(rank),
                    PyRep::Integer(rank),
                ]],
            )))
        }

        ("charMgr", "GetPrivateInfo") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_cid = args.first().and_then(|a| a.as_i64()).unwrap_or(char_id);
            if target_cid != char_id {
                return Some(Err(BridgeRpcError { code: "CharacterOwnershipMismatch".into(), message: format!("GetPrivateInfo can only be queried for the active character {char_id}"), client_error: None }));
            }
            let Some(c) = ctx.db.with_snapshot(|snap| snap.characters.get(&char_id).cloned()) else {
                return Some(Err(BridgeRpcError { code: "CharacterNotFound".into(), message: format!("Character {char_id} not found"), client_error: None }));
            };
            let (skills_list, attrs_kv, implants_list, jump_clones_list, standings_list, kill_rights_list) =
                ctx.db.with_snapshot(|snap| {
                    let mut skills_list = Vec::new();
                    if let Some(smap) = snap.skills.get(&char_id) {
                        let mut sorted: Vec<_> = smap.values().collect();
                        sorted.sort_by_key(|s| s.type_id);
                        for s in sorted {
                            skills_list.push(PyRep::keyval([("typeID", PyRep::Integer(s.type_id as i64)), ("skillLevel", PyRep::Integer(s.level as i64)), ("skillPoints", PyRep::Real(s.skill_points))]));
                        }
                    }
                    let (eff_cha, eff_int, eff_mem, eff_per, eff_wil) =
                        crate::services::character_skills::effective_character_attributes(&ctx.sde, snap, char_id);
                    let attrs_kv = PyRep::keyval([
                        ("charisma", PyRep::Integer(eff_cha.round() as i64)), ("intelligence", PyRep::Integer(eff_int.round() as i64)),
                        ("memory", PyRep::Integer(eff_mem.round() as i64)), ("perception", PyRep::Integer(eff_per.round() as i64)),
                        ("willpower", PyRep::Integer(eff_wil.round() as i64)),
                    ]);
                    let implants_list: Vec<PyRep> = snap
                        .active_implants
                        .get(&char_id)
                        .map(|v| v.iter().map(|&tid| PyRep::Integer(tid as i64)).collect())
                        .unwrap_or_default();
                    let jump_clones_list: Vec<PyRep> = snap
                        .jump_clones
                        .get(&char_id)
                        .map(|v| v.iter().map(|jc| PyRep::keyval([("jumpCloneID", PyRep::Integer(jc.jump_clone_id)), ("locationID", PyRep::Integer(jc.location_id)), ("implants", PyRep::List(jc.implants.iter().map(|&t| PyRep::Integer(t as i64)).collect()))])).collect())
                        .unwrap_or_default();
                    let standings_list: Vec<PyRep> = c
                        .standings
                        .iter()
                        .map(|(&fid, &val)| PyRep::keyval([("fromID", PyRep::Integer(fid)), ("standing", PyRep::Real(val))]))
                        .collect();
                    let kill_rights_list: Vec<PyRep> = snap
                        .kill_rights
                        .values()
                        .filter(|kr| kr.owner_id == char_id || kr.target_id == char_id)
                        .map(|kr| PyRep::keyval([("killRightID", PyRep::Integer(kr.kill_right_id)), ("fromID", PyRep::Integer(kr.owner_id)), ("toID", PyRep::Integer(kr.target_id))]))
                        .collect();
                    (skills_list, attrs_kv, implants_list, jump_clones_list, standings_list, kill_rights_list)
                });
            let (medals_list, decorations_list) = ctx.db.with_snapshot(|snap| {
                crate::services::fleet_social::fleet_social_corps::get_character_medals_and_decorations(snap, char_id)
            });
            Some(Ok(PyRep::keyval([
                ("characterID", PyRep::Integer(c.character_id)), ("charName", PyRep::String(c.name.clone())),
                ("characterName", PyRep::String(c.name)), ("gender", PyRep::Integer(c.gender as i64)),
                ("createDateTime", PyRep::Integer(unix_to_filetime(c.create_date_unix))), ("raceID", PyRep::Integer(c.race_id as i64)),
                ("bloodlineID", PyRep::Integer(c.bloodline_id as i64)), ("ancestryID", PyRep::Integer(c.ancestry_id as i64)),
                ("schoolID", PyRep::Integer(c.school_id as i64)), ("corporationID", PyRep::Integer(c.corporation_id)),
                ("allianceID", c.alliance_id.map(PyRep::Integer).unwrap_or(PyRep::None)), ("balance", PyRep::Real(c.balance.to_wire_f64())),
                ("skillPoints", PyRep::Real(c.skill_points)), ("freeSkillPoints", PyRep::Real(c.free_skill_points)),
                ("securityStatus", PyRep::Real(c.security_status)), ("cloneStationID", PyRep::Integer(c.home_station_id)),
                ("skills", PyRep::List(skills_list)), ("attributes", attrs_kv), ("implants", PyRep::List(implants_list)),
                ("jumpClones", PyRep::List(jump_clones_list)), ("standings", PyRep::List(standings_list)),
                ("killRights", PyRep::List(kill_rights_list)), ("medals", PyRep::List(medals_list)),
                ("decorations", PyRep::List(decorations_list)),
            ])))
        }

        ("charMgr", "GetCharacterDescription") => {
            let target_char_id = args
                .first()
                .and_then(|a| a.as_i64())
                .or(session.character_id);
            let Some(cid) = target_char_id else {
                return Some(Err(BridgeRpcError {
                    code: "CharacterNotSelected".into(),
                    message: "GetCharacterDescription requires charID or selected character".into(),
                    client_error: None,
                }));
            };
            let desc = ctx.db.with_snapshot(|snap| {
                snap.characters.get(&cid).map(|c| c.description.clone())
            }).unwrap_or_default();
            Some(Ok(PyRep::String(desc)))
        }

        ("charMgr", "SetCharacterDescription") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let desc = args.first().and_then(|a| a.as_str()).unwrap_or("");
            if desc.len() > 5000 {
                return Some(Err(BridgeRpcError {
                    code: "DescriptionTooLong".into(),
                    message: "Character description exceeds 5000 characters limit".into(),
                    client_error: None,
                }));
            }
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(ch) = snap.characters.get_mut(&char_id) {
                    ch.description = desc.to_string();
                }
            });
            Some(Ok(PyRep::None))
        }

        ("charMgr", "GetEmployementRecordAndCharacterTransfers")
        | ("corporationSvc", "GetEmployementRecordAndCharacterTransfers") => {
            let target_char_id = args.first().and_then(|a| a.as_i64()).or(session.character_id);
            let Some(cid) = target_char_id else {
                return Some(Err(BridgeRpcError {
                    code: "CharacterNotSelected".into(),
                    message: "GetEmployementRecordAndCharacterTransfers requires charID or selected character".into(),
                    client_error: None,
                }));
            };
            // V24.01 `Info.GetEmploymentHistorySubContent` (`infosvc.pyj:3565-3605`) reads
            // `job.corporationID`, `job.deleted`, and `FmtDate(job.startDate, 'ls')` /
            // `(nextDateRaw - job.startDate) / const.DAY` (64-bit Win32 FILETIME ticks, `#750`).
            let mut rows = Vec::new();
            ctx.db.with_snapshot(|snap| {
                let is_corp_deleted = |corp_id: i64| -> i64 {
                    i64::from(is_player_corporation(&ctx.sde, corp_id) && !snap.corporations.contains_key(&corp_id))
                };
                if let Some(hist) = snap.employment_history.get(&cid) {
                    if !hist.is_empty() {
                        let mut indexed: Vec<(usize, &_)> =
                            hist.iter().enumerate().collect();
                        indexed.sort_by(|(idx_a, a), (idx_b, b)| {
                            b.1.cmp(&a.1).then_with(|| idx_b.cmp(idx_a))
                        });
                        for (idx, entry) in indexed {
                            rows.push(vec![
                                PyRep::Integer((idx + 1) as i64),
                                PyRep::Integer(entry.0),
                                PyRep::Integer(unix_to_filetime(entry.1)),
                                PyRep::Integer(is_corp_deleted(entry.0)),
                            ]);
                        }
                    }
                }
                if rows.is_empty() {
                    if let Some(c) = snap.characters.get(&cid) {
                        rows.push(vec![
                            PyRep::Integer(1),
                            PyRep::Integer(c.corporation_id),
                            PyRep::Integer(unix_to_filetime(c.create_date_unix)),
                            PyRep::Integer(is_corp_deleted(c.corporation_id)),
                        ]);
                    }
                }
            });
            let history = PyRep::rowset(
                vec!["recordID", "corporationID", "startDate", "deleted"],
                rows,
            );
            Some(Ok(PyRep::Tuple(vec![history, PyRep::List(Vec::new())])))
        }

        ("charMgr", "AddOwnerNote") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_id = args.first().and_then(|a| a.as_i64()).unwrap_or(char_id);
            let label = args.get(1).and_then(|a| a.as_str()).unwrap_or("Default").to_string();
            let note = args.get(2).and_then(|a| a.as_str()).unwrap_or("").to_string();
            let now_unix = ctx.now_unix();
            let note_id = ctx.db.with_mut_snapshot(|snap| {
                snap.next_entity_id += 1;
                let id = snap.next_entity_id;
                snap.owner_notes.insert(id, eve_db::OwnerNoteRecord {
                    note_id: id,
                    character_id: char_id,
                    item_id: target_id,
                    label,
                    note,
                    timestamp_unix: now_unix,
                });
                id
            });
            Some(Ok(PyRep::Integer(note_id)))
        }

        ("charMgr", "GetOwnerNote") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let target_id = args.first().and_then(|a| a.as_i64()).unwrap_or(char_id);
            let rows = ctx.db.with_snapshot(|snap| {
                snap.owner_notes
                    .values()
                    .filter(|n| n.character_id == char_id && n.item_id == target_id)
                    .map(|n| {
                        vec![
                            PyRep::Integer(n.note_id),
                            PyRep::Integer(n.item_id),
                            PyRep::String(n.label.clone()),
                            PyRep::String(n.note.clone()),
                            PyRep::Integer(unix_to_filetime(n.timestamp_unix)),
                        ]
                    })
                    .collect()
            });
            Some(Ok(PyRep::rowset(
                vec!["noteID", "itemID", "label", "note", "timestamp"],
                rows,
            )))
        }

        ("charMgr", "EditOwnerNote") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let note_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let label = args.get(1).and_then(|a| a.as_str());
            let note = args.get(2).and_then(|a| a.as_str());
            let updated = ctx.db.with_mut_snapshot(|snap| {
                if let Some(n) = snap.owner_notes.get_mut(&note_id) {
                    if n.character_id == char_id {
                        if let Some(l) = label { n.label = l.to_string(); }
                        if let Some(nt) = note { n.note = nt.to_string(); }
                        n.timestamp_unix = ctx.now_unix();
                        return true;
                    }
                }
                false
            });
            Some(Ok(PyRep::Bool(updated)))
        }

        ("charMgr", "RemoveOwnerNote") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let note_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let removed = ctx.db.with_mut_snapshot(|snap| {
                if let Some(n) = snap.owner_notes.get(&note_id) {
                    if n.character_id == char_id {
                        snap.owner_notes.remove(&note_id);
                        return true;
                    }
                }
                false
            });
            Some(Ok(PyRep::Bool(removed)))
        }

        ("charMgr", "GetOwnerNoteLabels") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let labels = ctx.db.with_snapshot(|snap| {
                let mut set = std::collections::BTreeSet::new();
                for n in snap.owner_notes.values() {
                    if n.character_id == char_id {
                        set.insert(n.label.clone());
                    }
                }
                set.into_iter()
                    .enumerate()
                    .map(|(idx, s)| {
                        let lbl = if s.chars().count() < 2 {
                            // FABRICATED(#933): fallback short-label prefix moved from client_compat.rs
                            "N:General".to_string()
                        } else {
                            s
                        };
                        PyRep::keyval([
                            ("noteID", PyRep::Integer((idx + 1) as i64)),
                            ("label", PyRep::String(lbl)),
                        ])
                    })
                    .collect()
            });
            Some(Ok(PyRep::List(labels)))
        }

        ("charMgr", "RespecCharacter")
        | ("skillMgr2", "RespecCharacter") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (cha_opt, int_opt, mem_opt, per_opt, wil_opt) = match args.first() {
                Some(PyRep::Dict(map)) => {
                    let get_u8 = |k: &str| {
                        map.iter()
                            .find(|(key, _)| key.as_str() == Some(k))
                            .and_then(|(_, v)| v.as_i64())
                            .map(|v| v as u8)
                    };
                    (
                        get_u8("charisma"),
                        get_u8("intelligence"),
                        get_u8("memory"),
                        get_u8("perception"),
                        get_u8("willpower"),
                    )
                }
                Some(PyRep::KeyVal(kv)) => (
                    kv.get("charisma").and_then(|v| v.as_i64()).map(|v| v as u8),
                    kv.get("intelligence").and_then(|v| v.as_i64()).map(|v| v as u8),
                    kv.get("memory").and_then(|v| v.as_i64()).map(|v| v as u8),
                    kv.get("perception").and_then(|v| v.as_i64()).map(|v| v as u8),
                    kv.get("willpower").and_then(|v| v.as_i64()).map(|v| v as u8),
                ),
                _ => (
                    args.first().and_then(|v| v.as_i64()).map(|v| v as u8).or_else(|| kwargs.get("charisma").and_then(|v| v.as_i64()).map(|v| v as u8)),
                    args.get(1).and_then(|v| v.as_i64()).map(|v| v as u8).or_else(|| kwargs.get("intelligence").and_then(|v| v.as_i64()).map(|v| v as u8)),
                    args.get(2).and_then(|v| v.as_i64()).map(|v| v as u8).or_else(|| kwargs.get("memory").and_then(|v| v.as_i64()).map(|v| v as u8)),
                    args.get(3).and_then(|v| v.as_i64()).map(|v| v as u8).or_else(|| kwargs.get("perception").and_then(|v| v.as_i64()).map(|v| v as u8)),
                    args.get(4).and_then(|v| v.as_i64()).map(|v| v as u8).or_else(|| kwargs.get("willpower").and_then(|v| v.as_i64()).map(|v| v as u8)),
                ),
            };
            let (Some(cha), Some(int), Some(mem), Some(per), Some(wil)) =
                (cha_opt, int_opt, mem_opt, per_opt, wil_opt)
            else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidRemapArguments".into(),
                    message: "Remap requires charisma, intelligence, memory, perception, and willpower values".into(),
                    client_error: None,
                }));
            };

            let now_unix = ctx.now_unix();
            match ctx.db.remap_neural_attributes(char_id, cha, int, mem, per, wil, now_unix) {
                Ok(ch) => {
                    ctx.emit_typed(
                        NotificationTarget::Character(char_id),
                        crate::router::notify_registry::OnRespecInfoChanged {},
                    );
                    Some(Ok(PyRep::keyval([
                        ("characterID", PyRep::Integer(char_id)),
                        ("charisma", PyRep::Integer(ch.neural.charisma as i64)),
                        ("intelligence", PyRep::Integer(ch.neural.intelligence as i64)),
                        ("memory", PyRep::Integer(ch.neural.memory as i64)),
                        ("perception", PyRep::Integer(ch.neural.perception as i64)),
                        ("willpower", PyRep::Integer(ch.neural.willpower as i64)),
                        ("bonusRemaps", PyRep::Integer(ch.neural.bonus_remaps as i64)),
                        (
                            "lastRemapUnix",
                            PyRep::Integer(ch.neural.last_remap_unix.unwrap_or(0) as i64),
                        ),
                    (
                        "remapCooldownUntilUnix",
                        PyRep::Integer(ch.neural.remap_cooldown_until_unix.unwrap_or(0) as i64),
                    ),
                ])))
                }
                Err(e) => Some(Err(BridgeRpcError {
                    code: "RemapFailed".into(),
                    message: e.to_string(),
                    client_error: None,
                })),
            }
        }

        ("charMgr", "GetContactList") | ("charMgr", "GetContacts") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let char_exists = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&char_id));
            if !char_exists {
                return Some(Err(BridgeRpcError {
                    code: "CharacterNotFound".into(),
                    message: format!("Character {char_id} not found"),
                    client_error: None,
                }));
            }
            let mut address_rows = Vec::new();
            let mut blocked_rows = Vec::new();
            if let Ok(guard) = ctx.esi_state.char_contacts.read() {
                if let Some(list) = guard.get(&char_id) {
                    let mut entries: Vec<_> = list.iter().collect();
                    entries.sort_by_key(|e| e.contact_id);
                    for entry in entries {
                        if entry.is_blocked {
                            blocked_rows.push(vec![
                                PyRep::Integer(entry.contact_id),
                                PyRep::Integer(entry.contact_id),
                            ]);
                        }
                        let is_blocked_only = entry.is_blocked
                            && entry.standing == 0.0
                            && !entry.is_watched
                            && entry.label_ids.is_empty();
                        if !is_blocked_only {
                            let mask = label_mask_from_ids(&entry.label_ids);
                            address_rows.push(vec![
                                PyRep::Integer(entry.contact_id),
                                PyRep::Bool(entry.is_watched),
                                PyRep::Real(entry.standing),
                                PyRep::Integer(mask),
                            ]);
                        }
                    }
                }
            }
            let label_rows = ctx.db.with_snapshot(|snap| {
                let mut labels = snap
                    .char_contact_labels
                    .get(&char_id)
                    .cloned()
                    .unwrap_or_default();
                labels.sort_by_key(|(lid, _)| *lid);
                labels
                    .into_iter()
                    .map(|(lid, lname)| vec![PyRep::Integer(lid), PyRep::String(lname)])
                    .collect()
            });
            Some(Ok(PyRep::keyval([
                (
                    "addresses",
                    PyRep::rowset(
                        vec!["contactID", "inWatchlist", "relationshipID", "labelMask"],
                        address_rows,
                    ),
                ),
                (
                    "blocked",
                    PyRep::rowset(vec!["contactID", "senderID"], blocked_rows),
                ),
                (
                    "labels",
                    PyRep::rowset(vec!["labelID", "name"], label_rows),
                ),
            ])))
        }

        ("charMgr", "AddContact") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(contact_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "AddContact requires contactID".into(),
                    client_error: None,
                }));
            };
            if contact_id <= 0 || contact_id == char_id {
                return Some(Err(BridgeRpcError {
                    code: "InvalidContactID".into(),
                    message: "contactID must be a positive entity ID distinct from self".into(),
                    client_error: None,
                }));
            }
            let valid_entity = ctx.db.with_snapshot(|snap| {
                snap.characters.contains_key(&contact_id)
                    || snap.corporations.contains_key(&contact_id)
                    || snap.alliances.contains_key(&contact_id)
                    || contact_id >= 1_000
            });
            if !valid_entity {
                return Some(Err(BridgeRpcError {
                    code: "ContactNotFound".into(),
                    message: format!("Contact entity {contact_id} not found"),
                    client_error: None,
                }));
            }
            let rpc = crate::router::RpcArgs::new(args, kwargs);
            let standing = match rpc.req_finite_f64(1, "standing") {
                Ok(s) => s.clamp(-10.0, 10.0),
                Err(e) => return Some(Err(e)),
            };
            let in_watchlist = match rpc.opt_bool(2, "inWatchlist") {
                Ok(Some(b)) => b,
                Ok(None) => false,
                Err(_) => match args.get(2) {
                    Some(PyRep::Integer(i @ (0 | 1))) => *i == 1,
                    _ => {
                        return Some(Err(BridgeRpcError {
                            code: "InvalidArgument".into(),
                            message: "Expected boolean for 'inWatchlist' (arg[2])".into(),
                            client_error: None,
                        }));
                    }
                },
            };
            // V24 positional layout is `(contactID, standing, inWatchlist, notify, note)` — `args[3]` is `notify`.
            let req_label_mask = kwargs
                .get("labelMask")
                .or_else(|| kwargs.get("label_mask"))
                .and_then(|a| a.as_i64())
                .map(|m| m.max(0) as u64);
            let contact_type = match classify_owner(&ctx.sde, contact_id) {
                OwnerKind::Alliance => "alliance",
                OwnerKind::NpcCorporation | OwnerKind::PlayerCorporation => "corporation",
                _ => "character",
            };

            let Ok(mut guard) = ctx.esi_state.char_contacts.write() else {
                return Some(Err(BridgeRpcError { code: "LockPoisoned".into(), message: "Contact state lock poisoned".into(), client_error: None }));
            };
            let list = guard.entry(char_id).or_default();
            let existing_pos = list.iter().position(|e| e.contact_id == contact_id);
            let is_new_contact = existing_pos.is_none();
            if is_new_contact && list.len() >= 1_024 {
                return Some(Err(BridgeRpcError { code: "MaxContactsExceeded".into(), message: "Character has reached the maximum of 1,024 contacts".into(), client_error: None }));
            }
            let (is_blocked, label_mask) = if let Some(idx) = existing_pos {
                list[idx].standing = standing;
                list[idx].is_watched = in_watchlist;
                if let Some(m) = req_label_mask {
                    list[idx].label_ids = label_ids_from_mask(m);
                }
                (list[idx].is_blocked, label_mask_from_ids(&list[idx].label_ids))
            } else {
                let label_ids = req_label_mask.map(label_ids_from_mask).unwrap_or_default();
                let mask = label_mask_from_ids(&label_ids);
                list.push(EsiContactEntry { contact_id, contact_type: contact_type.to_string(), standing, is_watched: in_watchlist, is_blocked: false, label_ids });
                (false, mask)
            };
            drop(guard);
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            if let Err(e) = crate::services::fleet_social::fleet_social_persistence::record_contact_notification_if_requested(
                ctx, char_id, contact_id, standing, false, args, kwargs,
            ) {
                return Some(Err(e));
            }

            // AddressBookSvc.OnPersonalContactsAdded(contacts, relationshipID, watchlist, labelMask):
            // each contact is read as `contact.contactID` / `contact.isOnline`. (`OnContactChange` is
            // scattered client-side by that handler, so the server does not send it.)
            let contact = PyRep::keyval([
                ("contactID", PyRep::Integer(contact_id)),
                ("isOnline", PyRep::Bool(!is_blocked_by(ctx, contact_id, char_id) && is_character_online(ctx, contact_id))),
            ]);
            if ctx.sde.agents.contains_key(&contact_id) {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnAgentAdded {
                        entity_id: contact_id,
                    },
                );
            }
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnPersonalContactsAdded {
                    contacts: vec![contact],
                    relationship_id: standing,
                    watchlist: in_watchlist,
                    label_mask,
                },
            );
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnSetPlayerStanding {
                    contact_id,
                    standing,
                },
            );
            if is_new_contact {
                crate::services::quasar_career_goals::record_career_sub_kind(
                    ctx,
                    char_id,
                    "social",
                    Some("add_contact"),
                    1,
                );
            }

            Some(Ok(PyRep::keyval([
                ("contactID", PyRep::Integer(contact_id)),
                ("standing", PyRep::Real(standing)),
                ("inWatchlist", PyRep::Bool(in_watchlist)),
                ("blocked", PyRep::Bool(is_blocked)),
                ("labelMask", PyRep::Integer(label_mask)),
            ])))
        }

        ("charMgr", "EditContact") | ("charMgr", "EditContactsRelationshipID") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&char_id));
            let contact_ids = parse_id_list(args.first());
            if contact_ids.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: format!("{method} requires at least one contactID"),
                    client_error: None,
                }));
            }
            let rpc = crate::router::RpcArgs::new(args, kwargs);
            let standing = match rpc.req_finite_f64(1, "standing") {
                Ok(s) => s.clamp(-10.0, 10.0),
                Err(e) => return Some(Err(e)),
            };
            let watchlist_opt = if method == "EditContact" {
                match rpc.opt_bool(2, "inWatchlist") {
                    Ok(v) => v,
                    Err(_) => match args.get(2) {
                        Some(PyRep::Integer(i @ (0 | 1))) => Some(*i == 1),
                        _ => {
                            return Some(Err(BridgeRpcError {
                                code: "InvalidArgument".into(),
                                message: "Expected boolean for 'inWatchlist' (arg[2])".into(),
                                client_error: None,
                            }));
                        }
                    },
                }
            } else {
                None
            };
            let label_mask_opt = if method == "EditContact" {
                kwargs.get("labelMask").or_else(|| kwargs.get("label_mask")).and_then(|a| a.as_i64()).map(|m| m.max(0) as u64)
            } else {
                None
            };

            let mut updated_count = 0usize;
            if let Ok(mut guard) = ctx.esi_state.char_contacts.write() {
                let list = guard.entry(char_id).or_default();
                for &cid in &contact_ids {
                    if let Some(entry) = list.iter_mut().find(|e| e.contact_id == cid) {
                        entry.standing = standing;
                        if let Some(w) = watchlist_opt {
                            entry.is_watched = w;
                        }
                        if let Some(m) = label_mask_opt {
                            entry.label_ids = label_ids_from_mask(m);
                        }
                    } else {
                        list.push(EsiContactEntry {
                            contact_id: cid,
                            contact_type: "character".to_string(),
                            standing,
                            is_watched: watchlist_opt.unwrap_or(false),
                            is_blocked: false,
                            label_ids: label_mask_opt.map(label_ids_from_mask).unwrap_or_default(),
                        });
                    }
                    updated_count += 1;
                }
            }
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            if method == "EditContact" {
                for &cid in &contact_ids {
                    if let Err(e) = crate::services::fleet_social::fleet_social_persistence::record_contact_notification_if_requested(
                        ctx, char_id, cid, standing, true, args, kwargs,
                    ) {
                        return Some(Err(e));
                    }
                }
            }
            let id_reps: Vec<PyRep> = contact_ids.iter().map(|&id| PyRep::Integer(id)).collect();
            // AddressBookSvc.OnPersonalContactsUpdated(contactIDs, standing, inWatchlist): `None` keeps
            // the client's current value (EditContactsRelationshipID leaves the watchlist untouched).
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnPersonalContactsUpdated {
                    contact_ids: contact_ids.clone(),
                    standing,
                    in_watchlist: watchlist_opt,
                },
            );
            for &cid in &contact_ids {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnSetPlayerStanding {
                        contact_id: cid,
                        standing,
                    },
                );
            }
            Some(Ok(PyRep::keyval([
                ("updatedCount", PyRep::Integer(updated_count as i64)),
                ("standing", PyRep::Real(standing)),
                ("contactIDs", PyRep::List(id_reps)),
            ])))
        }

        ("charMgr", "DeleteContacts") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let _ = ctx.db.with_snapshot(|snap| snap.characters.contains_key(&char_id));
            let contact_ids = parse_id_list(args.first());
            if contact_ids.is_empty() {
                return Some(Err(BridgeRpcError { code: "InvalidArgument".into(), message: "DeleteContacts requires contactIDs".into(), client_error: None }));
            }
            let mut removed_ids = Vec::new();
            if let Ok(mut guard) = ctx.esi_state.char_contacts.write() {
                if let Some(list) = guard.get_mut(&char_id) {
                    for &cid in &contact_ids {
                        if let Some(pos) = list.iter().position(|e| e.contact_id == cid) {
                            list.swap_remove(pos);
                            removed_ids.push(cid);
                        }
                    }
                }
            }
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            let id_reps: Vec<PyRep> = contact_ids.iter().map(|&id| PyRep::Integer(id)).collect();
            // AddressBookSvc.OnPersonalContactsDeleted(contacts): each entry is read as `contact.contactID`.
            if !removed_ids.is_empty() {
                let deleted: Vec<PyRep> = removed_ids
                    .iter()
                    .map(|&id| PyRep::keyval([("contactID", PyRep::Integer(id))]))
                    .collect();
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnPersonalContactsDeleted { contacts: deleted },
                );
                for &cid in &removed_ids {
                    ctx.emit_typed(
                        NotificationTarget::Character(char_id),
                        crate::router::notify_registry::OnContactNoLongerContact { char_id: cid },
                    );
                }
            }
            Some(Ok(PyRep::keyval([
                ("deletedCount", PyRep::Integer(removed_ids.len() as i64)),
                ("contactIDs", PyRep::List(id_reps)),
            ])))
        }

        ("charMgr", "BlockOwners") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&char_id));
            let owner_ids = parse_id_list(args.first());
            if owner_ids.is_empty() || owner_ids.iter().any(|&id| id <= 0 || id == char_id) {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "BlockOwners requires valid positive ownerIDs distinct from self"
                        .into(),
                    client_error: None,
                }));
            }
            let mut blocked_count = 0usize;
            if let Ok(mut guard) = ctx.esi_state.char_contacts.write() {
                let list = guard.entry(char_id).or_default();
                for &oid in &owner_ids {
                    if let Some(entry) = list.iter_mut().find(|e| e.contact_id == oid) {
                        entry.is_blocked = true;
                        blocked_count += 1;
                    } else {
                        if list.len() >= 1_024 {
                            return Some(Err(BridgeRpcError {
                                code: "MaxContactsExceeded".into(),
                                message: "Character has reached the maximum of 1,024 contacts/blocked owners".into(),
                                client_error: None,
                            }));
                        }
                        list.push(EsiContactEntry {
                            contact_id: oid,
                            contact_type: "character".to_string(),
                            standing: 0.0,
                            is_watched: false,
                            is_blocked: true,
                            label_ids: Vec::new(),
                        });
                        blocked_count += 1;
                    }
                }
            }
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            let id_reps: Vec<PyRep> = owner_ids.iter().map(|&id| PyRep::Integer(id)).collect();
            // `OnBlockContacts` is scattered by the client itself (AddressBookSvc.BlockOwner).
            Some(Ok(PyRep::keyval([
                ("blockedCount", PyRep::Integer(blocked_count as i64)),
                ("blockedIDs", PyRep::List(id_reps)),
            ])))
        }

        ("charMgr", "UnblockOwners") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&char_id));
            let owner_ids = parse_id_list(args.first());
            if owner_ids.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "UnblockOwners requires ownerIDs".into(),
                    client_error: None,
                }));
            }
            let mut unblocked_ids = Vec::new();
            if let Ok(mut guard) = ctx.esi_state.char_contacts.write() {
                if let Some(list) = guard.get_mut(&char_id) {
                    for &oid in &owner_ids {
                        if let Some(entry) = list.iter_mut().find(|e| e.contact_id == oid) {
                            if entry.is_blocked {
                                entry.is_blocked = false;
                                unblocked_ids.push(oid);
                            }
                        }
                    }
                }
            }
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            let id_reps: Vec<PyRep> = owner_ids.iter().map(|&id| PyRep::Integer(id)).collect();
            // `OnUnblockContacts` is scattered by the client itself (AddressBookSvc.UnblockOwner);
            // ContactsForm.OnUnblockContact(contactID) only reloads the contacts tab.
            for &oid in &unblocked_ids {
                ctx.emit_typed(
                    NotificationTarget::Character(char_id),
                    crate::router::notify_registry::OnUnblockContact { contact_id: oid },
                );
            }
            Some(Ok(PyRep::keyval([
                ("unblockedCount", PyRep::Integer(unblocked_ids.len() as i64)),
                ("unblockedIDs", PyRep::List(id_reps)),
            ])))
        }

        ("charMgr", "CreateLabel") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let rpc = crate::router::RpcArgs::positional(args);
            let raw_name = match rpc.opt_str_max(0, "name", 64, 256) {
                Ok(v) => v.map(str::trim).unwrap_or(""),
                Err(e) => return Some(Err(e)),
            };
            if raw_name.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLabelName".into(),
                    message: "CreateLabel requires a non-empty label name".into(),
                    client_error: None,
                }));
            }
            let name = raw_name;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let labels = snap.char_contact_labels.entry(char_id).or_default();
                let used_mask = labels.iter().fold(0i64, |acc, (lid, _)| acc | *lid);
                let mut label_id = 1i64;
                while (used_mask & label_id) != 0 && label_id < (1i64 << 60) {
                    label_id <<= 1;
                }
                labels.push((label_id, name.to_string()));
                labels.sort_by_key(|(lid, _)| *lid);
                Ok::<i64, BridgeRpcError>(label_id)
            });
            match res {
                Ok(label_id) => Some(Ok(PyRep::Integer(label_id))),
                Err(e) => Some(Err(e)),
            }
        }

        ("charMgr", "GetLabels") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let dict_entries = ctx.db.with_snapshot(|snap| {
                let mut labels = snap
                    .char_contact_labels
                    .get(&char_id)
                    .cloned()
                    .unwrap_or_default();
                labels.sort_by_key(|(lid, _)| *lid);
                labels
                    .into_iter()
                    .map(|(lid, lname)| {
                        (
                            PyRep::Integer(lid),
                            PyRep::keyval([
                                ("labelID", PyRep::Integer(lid)),
                                ("name", PyRep::String(lname)),
                            ]),
                        )
                    })
                    .collect()
            });
            Some(Ok(PyRep::Dict(dict_entries)))
        }

        ("charMgr", "EditLabel") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(label_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "EditLabel requires labelID".into(),
                    client_error: None,
                }));
            };
            let rpc = crate::router::RpcArgs::positional(args);
            let raw_new_name = match rpc.opt_str_max(1, "name", 64, 256) {
                Ok(v) => v.map(str::trim).unwrap_or(""),
                Err(e) => return Some(Err(e)),
            };
            if raw_new_name.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidLabelName".into(),
                    message: "EditLabel requires a non-empty label name".into(),
                    client_error: None,
                }));
            }
            let new_name = raw_new_name;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let found = snap
                    .char_contact_labels
                    .get_mut(&char_id)
                    .and_then(|labels| labels.iter_mut().find(|(lid, _)| *lid == label_id))
                    .map(|(_, lname)| *lname = new_name.to_string())
                    .is_some();
                if !found {
                    return Err(BridgeRpcError {
                        code: "LabelNotFound".into(),
                        message: format!("Contact label {label_id} not found"),
                        client_error: None,
                    });
                }
                Ok(())
            });
            if let Err(e) = res {
                return Some(Err(e));
            }
            Some(Ok(PyRep::keyval([
                ("labelID", PyRep::Integer(label_id)),
                ("name", PyRep::String(new_name.to_string())),
            ])))
        }

        ("charMgr", "DeleteLabel") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(label_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "DeleteLabel requires labelID".into(),
                    client_error: None,
                }));
            };
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let mut removed = false;
                if let Some(labels) = snap.char_contact_labels.get_mut(&char_id) {
                    let before = labels.len();
                    labels.retain(|(lid, _)| *lid != label_id);
                    removed = labels.len() < before;
                }
                if let Some(list) = snap.char_contacts.get_mut(&char_id) {
                    for entry in list.iter_mut() {
                        entry.label_ids.retain(|&id| id != label_id);
                    }
                }
                Ok::<bool, BridgeRpcError>(removed)
            });
            let removed = match res {
                Ok(r) => r,
                Err(e) => return Some(Err(e)),
            };
            if let Ok(mut cguard) = ctx.esi_state.char_contacts.write() {
                if let Some(list) = cguard.get_mut(&char_id) {
                    for entry in list.iter_mut() {
                        entry.label_ids.retain(|&id| id != label_id);
                    }
                }
            }
            if let Ok(mut se) = ctx.social_extras().lock() {
                if let Some(cmap) = se.contacts.get_mut(&char_id) {
                    for (_, _, mask) in cmap.values_mut() {
                        *mask &= !(label_id as u64);
                    }
                }
            }
            Some(Ok(PyRep::keyval([
                ("labelID", PyRep::Integer(label_id)),
                ("deleted", PyRep::Bool(removed)),
            ])))
        }

        ("charMgr", "AssignLabels") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&char_id));
            let contact_ids = parse_id_list(args.first());
            let label_mask = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
            if contact_ids.is_empty() || label_mask <= 0 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "AssignLabels requires contactIDs and positive labelMask".into(),
                    client_error: None,
                }));
            }
            let mut updated = 0usize;
            if let Ok(mut guard) = ctx.esi_state.char_contacts.write() {
                if let Some(list) = guard.get_mut(&char_id) {
                    for &cid in &contact_ids {
                        if let Some(entry) = list.iter_mut().find(|e| e.contact_id == cid) {
                            for bit in 0..62 {
                                let bit_val = 1i64 << bit;
                                if (label_mask & bit_val) != 0
                                    && !entry.label_ids.contains(&bit_val)
                                {
                                    entry.label_ids.push(bit_val);
                                }
                            }
                            updated += 1;
                        }
                    }
                }
            }
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            Some(Ok(PyRep::keyval([
                ("updatedCount", PyRep::Integer(updated as i64)),
                ("labelMask", PyRep::Integer(label_mask)),
            ])))
        }

        ("charMgr", "RemoveLabels") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let _ = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&char_id));
            let contact_ids = parse_id_list(args.first());
            let label_mask = args.get(1).and_then(|a| a.as_i64()).unwrap_or(0);
            if contact_ids.is_empty() || label_mask <= 0 {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "RemoveLabels requires contactIDs and positive labelMask".into(),
                    client_error: None,
                }));
            }
            let mut updated = 0usize;
            if let Ok(mut guard) = ctx.esi_state.char_contacts.write() {
                if let Some(list) = guard.get_mut(&char_id) {
                    for &cid in &contact_ids {
                        if let Some(entry) = list.iter_mut().find(|e| e.contact_id == cid) {
                            entry.label_ids.retain(|&id| (label_mask & id) == 0);
                            updated += 1;
                        }
                    }
                }
            }
            if let Err(e) = sync_char_contacts_to_db(ctx, char_id) {
                return Some(Err(e));
            }
            Some(Ok(PyRep::keyval([
                ("updatedCount", PyRep::Integer(updated as i64)),
                ("labelMask", PyRep::Integer(label_mask)),
            ])))
        }

        // parity: feat:character.online-status, rpc:onlineStatus.GetOnlineStatus
        ("onlineStatus", "GetOnlineStatus") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if args.len() == 1 {
                if let Some(target_cid) = args[0].as_i64() {
                    let online = !is_blocked_by(ctx, target_cid, char_id)
                        && !is_blocked_by(ctx, char_id, target_cid)
                        && is_character_online(ctx, target_cid);
                    return Some(Ok(PyRep::Bool(online)));
                }
            }
            let mut id_list = Vec::new();
            for a in args {
                match a {
                    PyRep::List(items) | PyRep::Tuple(items) => {
                        for item in items {
                            if let Some(cid) = item.as_i64() { id_list.push(cid); }
                        }
                    }
                    _ => if let Some(cid) = a.as_i64() { id_list.push(cid); },
                }
            }
            if id_list.is_empty() {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "GetOnlineStatus requires target characterID or characterIDs".into(),
                    client_error: None,
                }));
            }
            let entries: Vec<(PyRep, PyRep)> = id_list
                .into_iter()
                .map(|cid| {
                    let online = !is_blocked_by(ctx, cid, char_id)
                        && !is_blocked_by(ctx, char_id, cid)
                        && is_character_online(ctx, cid);
                    (PyRep::Integer(cid), PyRep::Bool(online))
                })
                .collect();
            Some(Ok(PyRep::Dict(entries)))
        }

        ("onlineStatus", "GetInitialState") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let mut watched_ids: Vec<i64> = ctx
                .esi_state
                .char_contacts
                .read()
                .ok()
                .and_then(|g| {
                    g.get(&char_id).map(|list| {
                        list.iter()
                            .filter(|e| e.is_watched)
                            .map(|e| e.contact_id)
                            .collect()
                    })
                })
                .unwrap_or_default();
            ctx.db.with_snapshot(|snap| {
                if let Some(db_list) = snap.char_contacts.get(&char_id) {
                    for c in db_list {
                        if c.is_watched && !watched_ids.contains(&c.contact_id) {
                            watched_ids.push(c.contact_id);
                        }
                    }
                }
            });
            watched_ids.sort_unstable();
            watched_ids.dedup();
            let rows: Vec<Vec<PyRep>> = watched_ids
                .into_iter()
                .map(|cid| {
                    let online = !is_blocked_by(ctx, cid, char_id)
                        && !is_blocked_by(ctx, char_id, cid)
                        && is_character_online(ctx, cid);
                    vec![PyRep::Integer(cid), PyRep::Bool(online)]
                })
                .collect();
            Some(Ok(PyRep::rowset(vec!["contactID", "online"], rows)))
        }

        ("charMgr", "GetHomeStation") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match ctx.db.get_character(char_id) {
                Ok(ch) => Some(Ok(PyRep::Integer(ch.home_station_id))),
                Err(e) => Some(Err(BridgeRpcError { code: "CharacterNotFound".into(), message: e.to_string(), client_error: None })),
            }
        }

        ("home_station", "get_home_station") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            match ctx.db.get_character(char_id) {
                Ok(ch) => {
                    let sde_info = ctx.sde.solar_systems.values().find_map(|sys| {
                        sys.stations
                            .iter()
                            .find(|st| st.station_id == ch.home_station_id)
                            .map(|st| (st.station_type_id, sys.solar_system_id))
                    });
                    let (st_type_id, st_sys_id) = sde_info.unwrap_or_else(|| {
                        ctx.db.with_snapshot(|snap| {
                            snap.structures
                                .get(&ch.home_station_id)
                                .map(|st| (st.type_id, st.solar_system_id))
                                .unwrap_or((1529, ch.solar_system_id))
                        })
                    });
                    let school_st = ctx
                        .sde
                        .schools
                        .get(&ch.school_id)
                        .map(|s| s.station_id)
                        .filter(|&id| id > 0);
                    let is_fallback = Some(ch.home_station_id) == school_st;
                    Some(Ok(PyRep::keyval([
                        ("id", PyRep::Integer(ch.home_station_id)),
                        ("station_id", PyRep::Integer(ch.home_station_id)),
                        ("type_id", PyRep::Integer(st_type_id as i64)),
                        ("solar_system_id", PyRep::Integer(st_sys_id as i64)),
                        ("is_fallback", PyRep::Bool(is_fallback)),
                    ])))
                }
                Err(e) => Some(Err(BridgeRpcError { code: "CharacterNotFound".into(), message: e.to_string(), client_error: None })),
            }
        }

        ("charMgr", "SetHomeStation") | ("home_station", "set_home_station") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let Some(new_home_id) = args.first().and_then(|a| a.as_i64()).or(session.station_id).or(session.structure_id) else {
                return Some(Err(BridgeRpcError { code: "MustBeDockedAtTargetStation".into(), message: "set_home_station requires a target station ID".into(), client_error: None }));
            };
            let is_sde_station = ctx.sde.solar_systems.values().any(|s| s.stations.iter().any(|st| st.station_id == new_home_id));
            if !is_sde_station {
                if let Err(e) = ctx.db.with_snapshot(|snap| crate::services::station_structure::structure_lifecycle::validate_home_station_structure(ctx, snap, char_id, new_home_id)) {
                    return Some(Err(e));
                }
            } else if ctx.sde.solar_systems.values().any(|s| s.region_id == 10_000_070 && s.stations.iter().any(|st| st.station_id == new_home_id)) {
                return Some(Err(BridgeRpcError { code: "CannotSetMedicalCloneInPochven".into(), message: "A medical clone cannot be set in Pochven".into(), client_error: None }));
            }
            let now_unix = ctx.now_unix_secs();
            let is_local_docked = session.station_id == Some(new_home_id) || session.structure_id == Some(new_home_id);
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(ch) = snap.characters.get(&char_id) else {
                    return Err(BridgeRpcError { code: "CharacterNotFound".into(), message: format!("Character {char_id} not found"), client_error: None });
                };
                let (school_id, corp_id) = (ch.school_id, ch.corporation_id);
                if !is_local_docked {
                    let school_st = ctx.sde.schools.get(&school_id).map(|s| s.station_id).filter(|&id| id > 0);
                    let corp_hq_st = snap.corporations.get(&corp_id).and_then(|c| c.hq_station_id).filter(|&id| id > 0);
                    if Some(new_home_id) != school_st && Some(new_home_id) != corp_hq_st {
                        return Err(BridgeRpcError { code: "MustBeDockedAtTargetStation".into(), message: format!("Station {new_home_id} is not a remote candidate"), client_error: None });
                    }
                    let cd_key = -10_000_099 - char_id;
                    let next_allowed = snap
                        .kv(eve_db::Ns::HomeStationRemoteCooldown)
                        .get::<u64>(char_id, "")
                        .or_else(|| {
                            snap.owner_notes
                                .get(&cd_key)
                                .and_then(|n| n.note.parse::<u64>().ok())
                        })
                        .unwrap_or(0);
                    if now_unix < next_allowed {
                        return Err(BridgeRpcError { code: "HomeStationRemoteCooldownActive".into(), message: format!("Remote home station change on cooldown until {next_allowed}"), client_error: None });
                    }
                    let next_time = now_unix + 365 * 86_400;
                    snap.owner_notes.remove(&cd_key);
                    let _ = snap
                        .kv_mut(eve_db::Ns::HomeStationRemoteCooldown)
                        .set_with_unix(char_id, "", &next_time, now_unix);
                }
                let ch = snap.characters.get_mut(&char_id).unwrap();
                ch.home_station_id = new_home_id;
                Ok(ch.home_station_id)
            });
            match res {
                Ok(hid) => {
                    ctx.emit_typed(
                        NotificationTarget::Character(char_id),
                        crate::router::notify_registry::OnHomeStationChanged {
                            new_home_station_id: hid,
                        },
                    );
                    Some(Ok(PyRep::Integer(hid)))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("charMgr", "GetAssetWorth") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let (asset_worth, plex_worth) = ctx.db.with_snapshot(|snap| {
                snap.items.values().filter(|it| it.owner_id == char_id).fold((0.0, 0.0), |(assets, plex), it| {
                    let val = ctx.sde.types.get(&it.type_id).map(|t| t.base_price).unwrap_or(0.0) * (it.quantity.max(1) as f64);
                    if it.type_id == 44_992 { (assets, plex + val) } else { (assets + val, plex) }
                })
            });
            Some(Ok(PyRep::Tuple(vec![PyRep::Real(asset_worth), PyRep::Real(plex_worth)])))
        }

        ("charMgr", "List")
        | ("charMgr", "ListIncludingContainers")
        | ("charMgr", "ListStationItems") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let st_filter = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| is_station_id(&ctx.sde, id) || is_structure_id(id));
            let include_containers = method == "ListIncludingContainers";
            let items = ctx.db.get_items_for_character(char_id);
            let mut rows: Vec<Vec<PyRep>> = items
                .iter()
                .filter(|it| match st_filter {
                    Some(st_id) => {
                        it.location_id == st_id
                            || (include_containers
                                && items.iter().any(|p| p.item_id == it.location_id && p.location_id == st_id))
                    }
                    None => true,
                })
                .map(|it| crate::services::inventory_bound::item_to_packed_cells(ctx, it))
                .collect();
            if rows.is_empty() {
                rows = items
                    .iter()
                    .map(|it| crate::services::inventory_bound::item_to_packed_cells(ctx, it))
                    .collect();
            }
            Some(Ok(eve_proto::DBRowDescriptor::inv_item_header().build_crowset(rows)))
        }

        // parity: feat:character.home-station
        ("home_station", "get_home_station_candidates") => {
            Some(handle_home_station_candidates(ctx, session))
        }

        ("home_station", "get_next_remote_change_time") => {
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let next_time = ctx.db.with_snapshot(|snap| {
                snap.kv(eve_db::Ns::HomeStationRemoteCooldown)
                    .get::<u64>(char_id, "")
                    .map(|t| t as i64)
                    .or_else(|| {
                        snap.owner_notes
                            .get(&(-10_000_099 - char_id))
                            .and_then(|n| n.note.parse::<i64>().ok())
                    })
                    .unwrap_or(0)
            });
            let rep = if next_time <= 0 {
                PyRep::None
            } else if next_time < 10_000_000_000 {
                PyRep::Integer(crate::sp6_lifecycle::unix_to_filetime(next_time as u64))
            } else {
                PyRep::Integer(next_time)
            };
            Some(Ok(rep))
        }

        ("home_station", "reset_remote_change_time") => {
            if !session.has_gm_role() {
                return Some(Err(BridgeRpcError {
                    // rpc-lint: allow "AccessDenied" is an error code, not a home_station method
                    code: "AccessDenied".into(),
                    message: "reset_remote_change_time requires GM/QA privileges".into(),
                    client_error: None,
                }));
            }
            let (_, char_id) = match ServerContext::require_character(session) { Ok(v) => v, Err(e) => return Some(Err(e)) };
            let _ = ctx.db.try_with_mut_snapshot(|snap| {
                snap.owner_notes.remove(&(-10_000_099 - char_id));
                snap.kv_mut(eve_db::Ns::HomeStationRemoteCooldown)
                    .remove(char_id, "");
                Ok::<(), std::convert::Infallible>(())
            });
            Some(Ok(PyRep::Integer(0)))
        }

        // parity: feat:character.self-destruct-clone
        ("home_station", "self_destruct_clone") => {
            Some(handle_self_destruct_clone(ctx, session))
        }

        _ => {
            if service == "mailMgr" && method == "SendMail" {
                if let Err(err) = check_mail_recipient_blocks(ctx, session, args) {
                    return Some(Err(err));
                }
            }
            super::character_gm_tools::handle_char_unbound(ctx, session, service, method, args, kwargs)
        }
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("charMgr", "GetPublicInfo3", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetPrivateInfo", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetCharacterDescription", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "SetCharacterDescription", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetEmployementRecordAndCharacterTransfers", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("corporationSvc", "GetEmployementRecordAndCharacterTransfers", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "AddOwnerNote", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetOwnerNote", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "EditOwnerNote", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "RemoveOwnerNote", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetOwnerNoteLabels", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "RespecCharacter", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("skillMgr2", "RespecCharacter", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetContactList", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetContacts", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "AddContact", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "EditContact", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "EditContactsRelationshipID", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "DeleteContacts", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "BlockOwners", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "UnblockOwners", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "CreateLabel", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetLabels", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "EditLabel", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "DeleteLabel", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "AssignLabels", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "RemoveLabels", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("onlineStatus", "GetOnlineStatus", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("onlineStatus", "GetInitialState", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetHomeStation", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("home_station", "get_home_station", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "SetHomeStation", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("home_station", "set_home_station", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "GetAssetWorth", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "List", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "ListIncludingContainers", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("charMgr", "ListStationItems", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("home_station", "get_home_station_candidates", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("home_station", "get_next_remote_change_time", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("home_station", "reset_remote_change_time", RpcDispatchHandler::Sync(handle_contacts)),
    rpc_entry("home_station", "self_destruct_clone", RpcDispatchHandler::Sync(handle_contacts)),
];

#[cfg(test)] #[path = "character_contacts_unit_tests.rs"] mod character_contacts_unit_tests;
#[cfg(test)] #[path = "character_contacts_edges2_tests.rs"] mod character_contacts_edges2_tests;

