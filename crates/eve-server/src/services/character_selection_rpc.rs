//! `character_selection_rpc` — Unbound Character Selection, Creation, & Name Validation (`CH-3`, `ECO-81`, `ECO-82`).
//!
//! Extracted from `character_gm_tools.rs` so account character-selection/creation RPCs live in their
//! own semantic module while preserving GM slash/QA tooling separation.

#![forbid(unsafe_code)]

use super::{
    catch_up_skill_queue, is_valid_doll_or_portrait_payload, notify_watchlist_logon,
    serialize_doll_pyrep, serialize_portrait_pyrep,
};
use crate::router::{RpcArgs, ServerContext};
use eve_db::SkillHistoryEntry;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, DBRowDescriptor, PyRep};
use std::collections::HashMap;

fn clear_session_selection_state(session: &mut SessionState) {
    session.character_id = None;
    session.corporation_id = None;
    session.alliance_id = None;
    session.war_faction_id = None;
    session.corp_role = 0;
    session.fleet_id = None;
    crate::router::clear_session_character_state(session);
}

fn displaced_selection_error(
    ctx: &ServerContext,
    user_id: u64,
    session_id: u64,
) -> BridgeRpcError {
    match ctx.db.check_session_revoked(user_id, session_id, ctx.now_unix()) {
        Some((code, msg)) if code == "MultiLoginBlocked" => {
            crate::router::binding::session_kicked_error(msg)
        }
        Some((code, msg)) => crate::router::binding::session_revoked_error(code, msg),
        None => crate::router::binding::session_kicked_error(
            "Session displaced before character selection completed",
        ),
    }
}

/// Cleans up a session whose `SelectCharacterID` call lost the login/reconnect race (`ECO-81`).
///
/// Consumes any recorded `pending_displaced_logoff(session_id)` entry and ensures both the
/// incoming `char_id` and any different previously bound displaced character (`pending_cid`)
/// are logged off if offline and without an active disconnect ship hold.
pub(crate) fn finalize_displaced_character_selection(
    ctx: &ServerContext,
    session: &mut SessionState,
    user_id: u64,
    char_id: i64,
) -> BridgeRpcError {
    let err = displaced_selection_error(ctx, user_id, session.session_id);
    let pending = ctx.take_pending_displaced_logoff(session.session_id);
    let mut candidates = Vec::with_capacity(2);
    candidates.push((user_id, char_id));
    if let Some((pending_uid, pending_cid)) = pending {
        if pending_cid != char_id {
            candidates.push((pending_uid, pending_cid));
        }
    }
    for (cand_uid, cand_cid) in candidates {
        let belongs_to_user = ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&cand_cid)
                .is_some_and(|ch| ch.user_id == cand_uid)
        });
        if belongs_to_user
            && !ctx.is_character_online(cand_cid, cand_uid)
            && !crate::sp6_lifecycle::has_active_disconnected_ship(&ctx.db, cand_cid)
        {
            ctx.logoff_character_sync(cand_cid, None);
        }
    }
    clear_session_selection_state(session);
    err
}

/// DERIVED: Validates character name syntax, ASCII alphanumeric + space/hyphen/apostrophe rules,
/// word count (1..=3 words, 3..=37 chars), and reserved prefix/banned token checks (`feat:character.name-validation`).
/// CCP's server-side profanity/reserved-word table is not part of the client staticdata distribution.
pub fn is_valid_character_name_syntax(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.len() != name.len() || !(3..=37).contains(&trimmed.len()) {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() || !bytes[bytes.len() - 1].is_ascii_alphanumeric() {
        return false;
    }
    let mut space_count = 0usize;
    let mut prev_special = false;
    for ch in trimmed.chars() {
        let is_special = matches!(ch, ' ' | '-' | '\'');
        if !ch.is_ascii_alphanumeric() && !is_special {
            return false;
        }
        if ch == ' ' {
            space_count += 1;
        }
        if is_special && prev_special {
            return false;
        }
        prev_special = is_special;
    }
    if space_count > 2 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if ["ccp ", "ccp-", "ccp", "gm ", "isd ", "dev "]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return false;
    }
    if ["admin", "moderator", "concord", "fuck", "shit", "hitler", "nazi"]
        .iter()
        .any(|b| lower.contains(b))
    {
        return false;
    }
    true
}

/// DERIVED: Fallback first and family name pools per bloodline when SDE agent names are unavailable (`feat:character.random-name`).
/// CCP's server-side random character name tables are not shipped in the client staticdata archives.
pub fn bloodline_name_pools(
    bloodline_id: u32,
) -> (&'static [&'static str], &'static [&'static str]) {
    match bloodline_id {
        // Caldari: Deteis (1), Civire (2), Achura (11)
        1 => (
            &["Tibus", "Kari", "Matti", "Tuomas", "Eetu", "Sanna", "Ilmari", "Aino"],
            &["Heth", "Kallio", "Lindqvist", "Koskinen", "Hakkarainen", "Nieminen", "Vaananen", "Lehtonen"],
        ),
        2 => (
            &["Kael", "Vesper", "Corin", "Bren", "Talia", "Jarek", "Mira", "Rhea"],
            &["Mercer", "Stark", "Kruger", "Holloway", "Vance", "Blackwood", "Keller", "Cross"],
        ),
        11 => (
            &["Kenji", "Akira", "Sora", "Yuki", "Ren", "Haruki", "Kaede", "Mei"],
            &["Takahashi", "Watanabe", "Kobayashi", "Ito", "Saito", "Yamamoto", "Nakamura", "Kato"],
        ),
        // Minmatar: Sebiestor (3), Brutor (4), Vherokior (14)
        3 => (
            &["Toran", "Sari", "Nesta", "Valen", "Eirik", "Freja", "Sigurd", "Astrid"],
            &["Kouris", "Solari", "Nilsen", "Solberg", "Hagen", "Bakke", "Lund", "Strand"],
        ),
        4 => (
            &["Karishal", "Malaetu", "Krag", "Vuk", "Dragan", "Zoran", "Milena", "Tara"],
            &["Shakor", "Saraki", "Novak", "Kovac", "Horvat", "Babic", "Jovanovic", "Vukic"],
        ),
        14 => (
            &["Temujin", "Altai", "Batu", "Chotan", "Sarnai", "Zaya", "Nergui", "Oyun"],
            &["Khasar", "Borjigin", "Chonos", "Olkhunut", "Jalayir", "Taidjut", "Merkit", "Tatar"],
        ),
        // Amarr: Amarr (5), Ni-Kunni (6), Khanid (13)
        5 => (
            &["Jamyl", "Catiz", "Aritcio", "Heideran", "Uriam", "Doriam", "Maximilian", "Aurelia"],
            &["Sarum", "Tash-Murkon", "Kor-Azor", "Kador", "Ardishapur", "Khanid", "Valate", "Dacella"],
        ),
        6 => (
            &["Rashid", "Tariq", "Nadia", "Layla", "Zayd", "Faris", "Samira", "Yasmin"],
            &["Al-Maktoum", "Qadir", "Sarkis", "Mansoor", "Hakim", "Nasser", "Bakr", "Zaman"],
        ),
        13 => (
            &["Garkeh", "Darius", "Cyrus", "Khosrow", "Shirin", "Roxana", "Bahram", "Azadeh"],
            &["Khanid", "Ravan", "Pahlavi", "Sasan", "Arshak", "Karen", "Mihran", "Suren"],
        ),
        // Gallente: Gallente (7), Intaki (8), Jin-Mei (12)
        7 => (
            &["Jacus", "Souro", "Celes", "Laurent", "Camille", "Etienne", "Manon", "Luc"],
            &["Roden", "Foiritan", "Aguard", "Moreau", "Laurent", "Dubois", "Mercier", "Blanc"],
        ),
        8 => (
            &["Vindhya", "Aarav", "Priya", "Kiran", "Dev", "Ananya", "Rohan", "Meera"],
            &["Isu", "Chatterjee", "Sen", "Bose", "Mukherjee", "Dasgupta", "Banerjee", "Roy"],
        ),
        12 => (
            &["Liang", "Wei", "Chen", "Ming", "Xia", "Jian", "Hua", "Zhen"],
            &["Zhang", "Wang", "Liu", "Huang", "Zhao", "Wu", "Zhou", "Xu"],
        ),
        _ => (
            &["Alexander", "Lyra", "Orion", "Selene", "Caelum", "Aethel", "Elena", "Vesper"],
            &["Vander", "Artemis", "Vandermeer", "O'Neill", "Solari", "Mercer", "Kallio", "Stark"],
        ),
    }
}

pub(crate) fn create_character_with_doll_with_options(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    options: crate::starter_characters::StarterCharOptions,
) -> Result<PyRep, BridgeRpcError> {
    let user_id = ServerContext::require_auth(session)?;
    let Some((name_arg, rest_args)) = args.split_first() else {
        return Err(BridgeRpcError::new(
            "InvalidCharacterName",
            "CreateCharacterWithDoll requires charactername string",
        ));
    };
    let Some(name) = name_arg.as_str() else {
        return Err(BridgeRpcError::new(
            "InvalidCharacterName",
            "CreateCharacterWithDoll requires charactername string",
        ));
    };
    if !is_valid_character_name_syntax(name) || !crate::services::lookup_svc::is_word_allowed(name)
    {
        return Err(BridgeRpcError::new(
            "InvalidCharacterName",
            format!("Character name '{name}' violates EVE naming rules"),
        ));
    }

    // V24.01 ccSvc.CreateCharacterWithDoll passes 10 args:
    // (charactername, raceID, bloodlineID, genderID, ancestryID, charInfo, portraitInfo, schoolID, None, qa_starter_system_id)
    // Also support legacy 7-arg callers without raceID at args[1].
    if args.len() < 7 {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "CreateCharacterWithDoll requires (charactername, [raceID,] bloodlineID, genderID, ancestryID, charInfo, portraitInfo, schoolID)",
        ));
    }
    let has_race_arg = match rest_args {
        [_, _, _, arg4, arg5, ..] => {
            !is_valid_doll_or_portrait_payload(arg4) && is_valid_doll_or_portrait_payload(arg5)
        }
        _ => false,
    };
    let tail = if has_race_arg {
        rest_args.split_first().map(|(_, r)| r).unwrap_or(&[])
    } else {
        rest_args
    };
    let [bloodline_arg, gender_arg, ancestry_arg, char_info_rep, portrait_info_rep, school_arg, extra @ ..] =
        tail
    else {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "CreateCharacterWithDoll requires (charactername, [raceID,] bloodlineID, genderID, ancestryID, charInfo, portraitInfo, schoolID)",
        ));
    };
    let Some(bloodline_id) = bloodline_arg.as_i64().map(|v| v as u32) else {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "CreateCharacterWithDoll requires integer bloodlineID",
        ));
    };
    let Some(gid) = gender_arg.as_i64() else {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "CreateCharacterWithDoll requires integer genderID (0 or 1)",
        ));
    };
    if !(0..=1).contains(&gid) {
        return Err(BridgeRpcError::new(
            "InvalidGender",
            format!("Invalid genderID {gid}; expected 0 (female) or 1 (male)"),
        ));
    }
    let gender_id = gid as u32;
    let Some(ancestry_id) = ancestry_arg.as_i64().map(|v| v as u32) else {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "CreateCharacterWithDoll requires integer ancestryID",
        ));
    };
    if !is_valid_doll_or_portrait_payload(char_info_rep)
        || !is_valid_doll_or_portrait_payload(portrait_info_rep)
    {
        return Err(BridgeRpcError::new(
            "InvalidDollInfo",
            "charInfo and portraitInfo must be non-empty structured appearance descriptors (KeyVal or Dict)",
        ));
    }
    let Some(school_id) = school_arg.as_i64().map(|v| v as u32) else {
        return Err(BridgeRpcError::new(
            "InvalidArgument",
            "CreateCharacterWithDoll requires integer schoolID",
        ));
    };
    let Some(race_id) = ctx.sde.bloodlines.get(&bloodline_id).map(|b| b.race_id) else {
        return Err(BridgeRpcError::new(
            "CharacterCreationFailed",
            format!("Unknown bloodline_id {bloodline_id}"),
        ));
    };
    let doll_str = serialize_doll_pyrep(char_info_rep);
    let portrait_str = serialize_portrait_pyrep(portrait_info_rep);
    let is_qa_or_gm = ServerContext::has_gm_role_mask(session.role, ServerContext::ROLE_GM_QA_MASK);
    let qa_starter_system_id = if is_qa_or_gm {
        match extra {
            [_, sys_arg, ..] => sys_arg.as_i64().map(|v| v as u32).filter(|&sys_id| {
                ctx.sde
                    .solar_systems
                    .get(&sys_id)
                    .is_some_and(|sys| !sys.stations.is_empty())
            }),
            _ => None,
        }
    } else {
        None
    };

    let res = ctx.db.create_character_with_system(
        user_id,
        name,
        race_id,
        bloodline_id,
        ancestry_id,
        school_id,
        &ctx.sde,
        qa_starter_system_id,
    );
    match res {
        Ok(ch) => {
            let now_ft = ctx.now_blueos_filetime_ticks();
            let now_unix = ctx.now_unix();
            ctx.db.with_mut_snapshot(|snap| {
                if let Some(c_mut) = snap.characters.get_mut(&ch.character_id) {
                    c_mut.gender = gender_id;
                    c_mut.create_date_unix = now_unix;
                }
                snap.character_doll_info
                    .insert(ch.character_id, (doll_str, portrait_str));
                crate::services::operations_manager::mark_new_character_tutorial_pending(
                    snap,
                    ch.character_id,
                    now_unix,
                );
                if let Some(smap) = snap.skills.get(&ch.character_id).cloned() {
                    let hist = snap.skill_history.entry(ch.character_id).or_default();
                    let mut sorted: Vec<_> = smap.values().collect();
                    sorted.sort_by_key(|s| s.type_id);
                    for s in sorted {
                        hist.push(SkillHistoryEntry {
                            log_date_ft: now_ft,
                            event_type_id: 33, // 33 = SkillEventCharCreation
                            skill_type_id: s.type_id,
                            skill_level: s.level,
                            absolute_points: s.skill_points,
                        });
                    }
                }
                if crate::starter_characters::should_grant_default_starter_plex(options) {
                    let starter_plex_balance = ctx.feature_flags_snapshot().starter_plex_balance;
                    crate::starter_characters::grant_starter_plex_in_snapshot(
                        snap,
                        user_id,
                        ch.character_id,
                        starter_plex_balance,
                        now_unix,
                    );
                }
            });
            Ok(PyRep::Integer(ch.character_id))
        }
        Err(e) => Err(BridgeRpcError::new("CharacterCreationFailed", e.to_string())),
    }
}

pub fn handle_char_unbound(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("charUnboundMgr", "GetCharactersToSelect") => {
            let user_id = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let chars = ctx.db.get_characters_for_user(user_id);
            let rows = ctx.db.with_snapshot(|snap| {
                chars
                    .into_iter()
                    .map(|c| {
                        let (ship_type_rep, ship_name_rep) = snap
                            .items
                            .get(&c.active_ship_id)
                            .map(|item| {
                                let name = snap
                                    .item_custom_names
                                    .get(&item.item_id)
                                    .cloned()
                                    .or_else(|| ctx.esi_state.get_custom_item_name(item.item_id))
                                    .or_else(|| {
                                        ctx.sde.types.get(&item.type_id).map(|t| t.name.clone())
                                    })
                                    .map(PyRep::String)
                                    .unwrap_or(PyRep::None);
                                (PyRep::Integer(item.type_id as i64), name)
                            })
                            .unwrap_or((PyRep::None, PyRep::None));
                        vec![
                            PyRep::Integer(c.character_id),
                            PyRep::String(c.name),
                            PyRep::Integer(c.corporation_id),
                            c.alliance_id.map(PyRep::Integer).unwrap_or(PyRep::None),
                            c.station_id
                                .or(c.structure_id)
                                .map(PyRep::Integer)
                                .unwrap_or(PyRep::None),
                            PyRep::Integer(c.solar_system_id as i64),
                            PyRep::Integer(c.constellation_id as i64),
                            PyRep::Integer(c.region_id as i64),
                            PyRep::Real(c.balance.to_wire_f64()),
                            PyRep::Real(c.skill_points),
                            ship_type_rep,
                            ship_name_rep,
                            PyRep::Real(c.security_status),
                        ]
                    })
                    .collect()
            });

            Some(Ok(
                DBRowDescriptor::character_select_list_header().build_crowset(rows),
            ))
        }

        ("charUnboundMgr", "ValidateNameEx") => {
            let _ = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let name = args
                .split_first()
                .and_then(|(a, _)| a.as_str())
                .unwrap_or("");
            let valid = is_valid_character_name_syntax(name)
                && crate::services::lookup_svc::is_word_allowed(name)
                && ctx.db.with_snapshot(|s| !s.has_character_name_ci(name));
            Some(Ok(PyRep::Bool(valid)))
        }

        ("charUnboundMgr", "GetValidRandomName") => {
            let _ = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let bloodline_id = if let Some((arg0, _)) = args.split_first() {
                let Some(bid) = arg0.as_i64().filter(|&v| v > 0).map(|v| v as u32) else {
                    return Some(Err(BridgeRpcError::new(
                        "InvalidBloodline",
                        "GetValidRandomName requires a valid positive bloodlineID",
                    )));
                };
                if !ctx.sde.bloodlines.contains_key(&bid) {
                    return Some(Err(BridgeRpcError::new(
                        "InvalidBloodline",
                        format!("Bloodline {bid} does not exist in SDE"),
                    )));
                }
                bid
            } else {
                1
            };
            let (first_names, last_names) = bloodline_name_pools(bloodline_id);
            let seed =
                ctx.now_unix() ^ (session.session_id as u64) ^ ((bloodline_id as u64) << 16);
            let mut chosen = String::new();
            for i in 0..100 {
                let f_idx = ((seed + i) as usize) % first_names.len();
                let l_idx = (((seed / 7) + i * 3) as usize) % last_names.len();
                let candidate = format!("{} {}", first_names[f_idx], last_names[l_idx]);
                let exists = ctx.db.with_snapshot(|s| s.has_character_name_ci(&candidate));
                if !exists && is_valid_character_name_syntax(&candidate) {
                    chosen = candidate;
                    break;
                }
            }
            if chosen.is_empty() {
                chosen = format!("{} {}", first_names[0], ctx.now_unix() % 1_000_000);
            }
            Some(Ok(PyRep::String(chosen)))
        }

        ("charUnboundMgr", "CreateCharacterWithDoll") => {
            Some(create_character_with_doll_with_options(
                ctx,
                session,
                args,
                crate::starter_characters::StarterCharOptions::default(),
            ))
        }

        ("charUnboundMgr", "SelectCharacterID") => {
            let user_id = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            let Some(char_id) = RpcArgs::new(args, kwargs)
                .get_raw_any(0, &["charID"])
                .and_then(|a| a.as_i64())
            else {
                return Some(Err(BridgeRpcError::new(
                    "InvalidArgument",
                    "SelectCharacterID requires integer characterID",
                )));
            };

            let mut c = match ctx.db.select_character_for_user(user_id, char_id) {
                Ok(ch) => ch,
                Err(e) => {
                    return Some(Err(BridgeRpcError::new("CharacterSelectionDenied", e.to_string())));
                }
            };

            let prev_cid = session.character_id.filter(|&id| id != c.character_id);
            let was_online = session.character_id == Some(c.character_id)
                || crate::services::character_contacts::is_character_online(ctx, c.character_id);
            let mut holds_online_lock = false;
            if let Some(os) = ctx.db.get_online_session(user_id) {
                if os.session_id != session.session_id {
                    clear_session_selection_state(session);
                    if os.character_id == Some(c.character_id) {
                        return Some(Err(BridgeRpcError::new(
                            "CharacterAlreadyOnline",
                            format!(
                                "Character {} is already online on another active session",
                                c.character_id
                            ),
                        )));
                    }
                    return Some(Err(crate::router::binding::session_kicked_error(
                        "Session displaced before character selection completed",
                    )));
                }
                holds_online_lock = true;
            }
            if let Some((code, msg)) =
                ctx.db
                    .check_session_revoked(user_id, session.session_id, ctx.now_unix())
            {
                clear_session_selection_state(session);
                return Some(Err(if code == "MultiLoginBlocked" {
                    crate::router::binding::session_kicked_error(msg)
                } else {
                    crate::router::binding::session_revoked_error(code, msg)
                }));
            }
            if let Some(prev_cid) = prev_cid {
                // Switch the OnlineSession character binding first so concurrent cluster ticks
                // observe `prev_cid` as offline once `logoff_character_sync` records its ship hold.
                if holds_online_lock
                    && ctx
                        .db
                        .acquire_online_lock(
                            user_id,
                            session.session_id,
                            None,
                            false,
                            ctx.now_unix(),
                        )
                        .is_err()
                {
                    clear_session_selection_state(session);
                    return Some(Err(crate::router::binding::session_kicked_error(
                        "Session displaced before character switch completed",
                    )));
                }
                ctx.logoff_character_sync(prev_cid, Some(session));
                clear_session_selection_state(session);
            }
            // Hold `reconnect_hold_sessions[char_id]` across `acquire_online_lock(Some(char_id))`
            // and `reconnect_character_in_space_sync` so claiming the online lock before
            // reconnect blocks concurrent displaced-session cleanup from emergency-warping the ship
            // without letting `on_advance_secs(0)` prune a still-active disconnect hold.
            let reconnect_guard = crate::router::binding::ReconnectHoldGuard::acquire(
                ctx,
                c.character_id,
                session.session_id,
            );
            if holds_online_lock
                && ctx
                    .db
                    .acquire_online_lock(
                        user_id,
                        session.session_id,
                        Some(c.character_id),
                        false,
                        ctx.now_unix(),
                    )
                    .is_err()
            {
                drop(reconnect_guard);
                clear_session_selection_state(session);
                return Some(Err(displaced_selection_error(ctx, user_id, session.session_id)));
            }
            ctx.clear_pending_displaced_logoffs_for_char(user_id, c.character_id);
            ctx.release_session_bindings(session.session_id);
            ctx.clear_notifications_for_char(c.character_id);
            ctx.set_active_dispatch_char(Some(c.character_id));
            let eff_sys = crate::services::pve_special_sites::reconcile_abyssal_login(
                ctx,
                c.character_id,
                c.solar_system_id,
                c.active_ship_id,
            );
            crate::services::structure_control_ops::release_all_structure_control_for_character(
                ctx,
                None,
                c.character_id,
            );
            c = ctx.db.get_character(c.character_id).unwrap_or(c);
            let (resolved_bloodline, resolved_race) =
                crate::router::session_transition::resolve_character_bloodline_and_race(
                    &c,
                    Some(&ctx.sde),
                );
            if c.bloodline_id != resolved_bloodline || c.race_id != resolved_race {
                ctx.db.with_mut_snapshot(|snap| {
                    if let Some(ch_mut) = snap.characters.get_mut(&c.character_id) {
                        ch_mut.bloodline_id = resolved_bloodline;
                        ch_mut.race_id = resolved_race;
                        ch_mut.version += 1;
                    }
                });
                c.bloodline_id = resolved_bloodline;
                c.race_id = resolved_race;
            }
            let now_unix = ctx.now_unix();
            let pre_reconnect_sys = c.solar_system_id;
            if c.station_id.is_none() && c.structure_id.is_none() {
                let reconnect_res =
                    crate::sp6_lifecycle::try_reconnect_character_in_space_sync(ctx, c.character_id);
                match reconnect_res {
                    Ok(_) => {
                        drop(reconnect_guard);
                        if let Ok(reloaded) = ctx.db.get_character(c.character_id) {
                            c = reloaded;
                        }
                    }
                    Err(e) => {
                        if holds_online_lock
                            && ctx
                                .db
                                .acquire_online_lock(
                                    user_id,
                                    session.session_id,
                                    None,
                                    false,
                                    ctx.now_unix(),
                                )
                                .is_err()
                            && session.session_id != 0
                            && ctx
                                .db
                                .get_online_session(user_id)
                                .is_some_and(|os| os.session_id == session.session_id)
                        {
                            let _ = ctx.db.release_online_lock(user_id, session.session_id);
                        }
                        drop(reconnect_guard);
                        clear_session_selection_state(session);
                        ctx.set_active_dispatch_char(None);
                        let msg = e.to_string();
                        return Some(Err(BridgeRpcError::with_client_error(
                            "SystemUnavailable",
                            msg.clone(),
                            eve_proto::ClientError::CustomInfo(msg),
                        )));
                    }
                }
            } else {
                drop(reconnect_guard);
            }
            let eff_sys = if c.solar_system_id != pre_reconnect_sys && c.solar_system_id != 0 {
                c.solar_system_id
            } else {
                eff_sys
            };
            ctx.record_prelogoff_hold_session(c.character_id, None);
            let displaced_during_reconnect = ctx
                .db
                .check_session_revoked(user_id, session.session_id, ctx.now_unix())
                .is_some()
                || match ctx.db.get_online_session(user_id) {
                    Some(os) => {
                        os.session_id != session.session_id
                            || (holds_online_lock && os.character_id != Some(c.character_id))
                    }
                    None => holds_online_lock,
                };
            if displaced_during_reconnect {
                return Some(Err(finalize_displaced_character_selection(
                    ctx,
                    session,
                    user_id,
                    c.character_id,
                )));
            }

            crate::services::fleet_social::fleet_social_persistence::clear_forced_session_syncs(
                ctx,
                c.character_id,
            );
            let _ = crate::services::fw_enlistment::take_forced_war_faction_sync(
                ctx,
                c.character_id,
            );
            let actor = ctx.db.with_snapshot(|snap| {
                eve_db::CorpActor::resolve(snap, &ctx.sde, c.character_id, now_unix)
            });
            session.character_id = Some(c.character_id);
            session.corporation_id = (actor.corp_id > 0).then_some(actor.corp_id);
            session.alliance_id = actor.alliance_id;
            session.war_faction_id = c.war_faction_id;
            crate::router::session_transition::apply_session_from_character_in_system(
                session,
                &c,
                Some(eff_sys),
                None,
                Some(&ctx.sde),
            );
            session.corp_role = actor.wire_session_corp_role();
            if c.station_id.is_none() && c.structure_id.is_none() {
                let _ =
                    crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
                        ctx,
                        c.character_id,
                        eff_sys,
                    );
            }

            crate::quasar_gateway::isolate_side_effect(
                "character_selection_rpc.SelectCharacterID.post_select_hooks",
                || {
                    ctx.sync_character_local_chat(c.character_id, None, eff_sys);
                    crate::services::fleet_social::fleet_social_notify::on_character_select(
                        ctx,
                        session,
                        c.character_id,
                        was_online,
                    );
                    let _ = crate::services::fleet_social::mint_or_rotate_xmpp_auth_token(
                        ctx,
                        c.character_id,
                    );
                    catch_up_skill_queue(ctx, c.character_id);
                    notify_watchlist_logon(ctx, c.character_id);
                    crate::services::space_destiny::record_session_change_timer(
                        ctx,
                        c.character_id,
                        now_unix,
                        eff_sys,
                        0,
                        "login",
                    );
                },
            );

            Some(Ok(PyRep::keyval([
                ("characterID", PyRep::Integer(c.character_id)),
                ("corporationID", PyRep::Integer(c.corporation_id)),
                ("shipID", PyRep::Integer(c.active_ship_id)),
                ("solarSystemID", PyRep::Integer(eff_sys as i64)),
                ("sessionChangeReason", PyRep::String("charsel".into())),
            ])))
        }

        _ => None,
    }
}

pub(crate) fn dispatch_select_character_id<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> crate::router::rpc_registry::RpcBoxFuture<'a> {
    Box::pin(async move {
        if let Some(res) = crate::services::character_lifecycle::handle_pre_dispatch_guards(
            ctx, session, service, method, args, kwargs,
        ) {
            return Some(res);
        }
        let prev_cid_before_select = session.character_id;
        let res = handle_char_unbound(ctx, session, service, method, args, kwargs)?;
        if res.is_ok() {
            crate::quasar_gateway::isolate_side_effect(
                "dispatch.SelectCharacterID.secondary_hooks",
                || {
                    if let Some(old_cid) = prev_cid_before_select {
                        crate::services::season_manager::clear_season_session_initialized(
                            ctx, old_cid,
                        );
                    }
                    if let (Some(old_cid), Some(new_cid)) =
                        (prev_cid_before_select, session.character_id)
                    {
                        if old_cid != new_cid {
                            crate::services::campaigns_and_milestones::playtime::pause_milestone_playtime(
                                &ctx.db,
                                old_cid,
                                ctx.now_unix(),
                            );
                        }
                    }
                    if let Some(cid) = session.character_id {
                        crate::services::season_manager::clear_season_session_initialized(
                            ctx, cid,
                        );
                    }
                },
            );
            if let Some(old_cid) = prev_cid_before_select {
                ctx.clear_space_ballpark_bootstrapped(old_cid);
                ctx.clear_brain_primed_for_char(old_cid);
            }
            if let Some(cid) = session.character_id {
                ctx.clear_space_ballpark_bootstrapped(cid);
                ctx.clear_brain_primed_for_char(cid);
                crate::sp6_lifecycle::clear_safe_logoff(&ctx.db, cid);
                crate::services::character_skill_ops::migrate_obsolete_skills_on_login(ctx, cid);
                crate::services::pve_special_sites::ensure_abyssal_room_balls_for_ctx(ctx, cid)
                    .await;
                if let Some(sys) = session.solar_system_id {
                    crate::services::map_service::record_solar_system_visit(ctx, cid, sys);
                    if session.station_id.is_none() && session.structure_id.is_none() {
                        crate::router::dispatch::maybe_emit_login_sim_clock_rebase(ctx, cid, sys);
                    }
                }
                crate::services::market_contracts::sweep_and_notify_expired_for_char(ctx, cid);
                crate::services::industry_pi::sync_character_pi_colonies_on_login(ctx, cid);
                crate::services::nav_warp_interdiction::sync_waypoints_on_login(ctx, cid);
                if let Some(st_id) = session.station_id {
                    crate::services::notify_emitters_combat_ess_progression::emit_char_station_notification(
                        ctx, cid, st_id, true,
                    );
                }
            }
        }
        Some(res)
    })
}

pub(crate) fn dispatch_create_character_with_doll(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if let Some(res) = crate::services::character_lifecycle::handle_pre_dispatch_guards(
        ctx, session, service, method, args, kwargs,
    ) {
        return Some(res);
    }
    handle_char_unbound(ctx, session, service, method, args, kwargs)
}
