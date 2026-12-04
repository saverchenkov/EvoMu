//! `charUnboundMgr.GetCharacterSelectionData` — the character selection screen's data source in the
//! V24.01 client (`loginCharacterselection/charselData.pyj` `FetchCharacterInfoForUserID`).
//!
//! The client unpacks `(userDetails, trainingDetails, characterDetails, wars)`:
//! - `userDetails[0]`: `characterSlots`, `maxCharacterSlots`, `userName`, `creationDate`, `subscriptionEndTime`;
//! - `trainingDetails`: the 2-tuple of multiple-character-training end times;
//! - `characterDetails`: one row per character, read by attribute (`characterID`, `stationID`,
//!   `solarSystemID`, `balance`, `skillPoints`, `corporationID`, `allianceID`, `shipTypeID`, `raceID`,
//!   `bloodlineID`, `gender`, `skillTypeID`/`toLevel`/training times, `logoffDate`, ...);
//! - `wars`: rows with `characterID`, `warID`, `declaredByID`, `againstID`, `mutual`, `ally`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Character slots per account in V24 (three characters per account).
pub(crate) const MAX_CHARACTERS_PER_ACCOUNT: usize = 3;
const ACCOUNT_CHARACTER_SLOTS: i64 = MAX_CHARACTERS_PER_ACCOUNT as i64;

/// Private JSON side-store key in `item_custom_names`.
pub(crate) const CHARACTER_LIFECYCLE_STORE_KEY: i64 = -10_000_005;

/// DERIVED: delay between `PrepareCharacterForDelete` and an allowed `DeleteCharacter`.
/// The live value is not present in the client or SDE; 10 hours is an assumption.
pub const BIOMASS_DELAY_SECS: u64 = 10 * 3_600;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LifecycleStore {
    /// characterID -> unix time the delete was prepared.
    #[serde(default)]
    pub delete_prepared_unix: HashMap<i64, u64>,
    /// userID -> validation toggle state (`charUnboundMgr.ToggleValidation`).
    #[serde(default)]
    pub validation_toggled_by_user: HashMap<u64, bool>,
}

pub fn load_lifecycle_store(snap: &eve_db::WorldStateSnapshot) -> LifecycleStore {
    snap.item_custom_names
        .get(&CHARACTER_LIFECYCLE_STORE_KEY)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default()
}

pub fn is_character_delete_pending(snap: &eve_db::WorldStateSnapshot, char_id: i64) -> bool {
    load_lifecycle_store(snap).delete_prepared_unix.contains_key(&char_id)
}

pub fn save_lifecycle_store(snap: &mut eve_db::WorldStateSnapshot, store: &LifecycleStore) {
    if let Ok(json) = serde_json::to_string(store) {
        snap.item_custom_names
            .insert(CHARACTER_LIFECYCLE_STORE_KEY, json);
    }
}

/// Pre-dispatch slot-limit, banned-word, character-lock, and pending-deletion
/// guards for `charUnboundMgr.{CreateCharacterWithDoll,SelectCharacterID}`
/// whose main handlers execute downstream of `RpcRegistry`.
pub fn handle_pre_dispatch_guards(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("charUnboundMgr", "CreateCharacterWithDoll") => {
            let user_id = match ServerContext::require_auth(session) {
                Ok(u) => u,
                Err(e) => return Some(Err(e)),
            };
            if ctx.db.get_characters_for_user(user_id).len() >= MAX_CHARACTERS_PER_ACCOUNT {
                return Some(Err(BridgeRpcError::new(
                    "MaxCharacterSlotsReached",
                    format!("An account can hold at most {MAX_CHARACTERS_PER_ACCOUNT} characters"),
                )));
            }
            if let Some(name) = crate::router::RpcArgs::positional(args)
                .get_raw(0, "")
                .and_then(|a| a.as_str())
            {
                if !crate::services::lookup_svc::is_word_allowed(name) {
                    return Some(Err(BridgeRpcError::new(
                        "UserError",
                        "CharacterNameContainsBannedWords",
                    )));
                }
            }
            None
        }
        ("charUnboundMgr", "SelectCharacterID") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let char_id = crate::router::RpcArgs::new(args, kwargs)
                .get_raw(0, "")
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("charID").and_then(|v| v.as_i64()))?;
            let lock = ctx.db.with_snapshot(|s| {
                if let Some(blob) = s.cluster_and_runtime.character_locks.get(&char_id) {
                    return Some(format!("Character {char_id} is locked ({blob})"));
                }
                if load_lifecycle_store(s).delete_prepared_unix.contains_key(&char_id) {
                    return Some(format!("Character {char_id} is pending deletion"));
                }
                None
            });
            if let Some(reason) = lock {
                return Some(Err(BridgeRpcError::new("CharacterLocked", reason)));
            }
            None
        }
        _ => None,
    }
}

fn unix_to_filetime(unix_secs: u64) -> i64 {
    (unix_secs as i64 + 11_644_473_600).saturating_mul(10_000_000)
}

pub fn get_character_selection_data(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<PyRep, BridgeRpcError> {
    let user_id = ServerContext::require_auth(session)?;
    if (ctx.is_shutting_down() || crate::services::serverops_cluster::is_downtime_active_in_db(ctx))
        && !session.has_gm_role()
    {
        return Err(BridgeRpcError {
            code: "ClusterShuttingDown".into(),
            message: "Cluster shutdown in progress.".into(),
            client_error: None,
        });
    }
    let chars = ctx.db.get_characters_for_user(user_id);
    let now_unix = ctx.now_unix();
    let user_name = ctx
        .db
        .with_snapshot(|s| s.accounts.values().find(|a| a.user_id == user_id).map(|a| a.username.clone()))
        .unwrap_or_default();
    // DERIVED: the account record has no creation time; the oldest character's creation date
    // stands in (or "now" for an account without characters).
    let created_unix = chars.iter().map(|c| c.create_date_unix).filter(|t| *t > 0).min().unwrap_or(now_unix);
    let user_details = PyRep::List(vec![PyRep::keyval([
        ("characterSlots", PyRep::Integer(ACCOUNT_CHARACTER_SLOTS)),
        ("maxCharacterSlots", PyRep::Integer(ACCOUNT_CHARACTER_SLOTS)),
        ("userName", PyRep::String(user_name)),
        ("creationDate", PyRep::Integer(unix_to_filetime(created_unix))),
        ("subscriptionEndTime", PyRep::None),
    ])]);
    let (training_details, rows, wars) = ctx.db.with_snapshot(|snap| {
        let store = super::account_services::load_store(snap);
        let lifecycle_store = load_lifecycle_store(snap);
        let mct_slots: Vec<u64> = snap
            .cluster_and_runtime
            .mct_slots
            .get(&user_id)
            .cloned()
            .or_else(|| store.mct_slots.get(&user_id).cloned())
            .unwrap_or_default();
        let active_mct: Vec<u64> = mct_slots.into_iter().filter(|&exp| exp > now_unix).collect();
        let training_details = if active_mct.is_empty() {
            PyRep::Tuple(vec![PyRep::None, PyRep::None])
        } else {
            let end_times: Vec<PyRep> = active_mct
                .iter()
                .map(|&exp| {
                    let ft = unix_to_filetime(exp);
                    PyRep::keyval([
                        ("trainingEnds", PyRep::Integer(ft)),
                        ("trainingEndTime", PyRep::Integer(ft)),
                        ("endTime", PyRep::Integer(ft)),
                    ])
                })
                .collect();
            PyRep::Tuple(vec![PyRep::Integer(active_mct.len() as i64), PyRep::List(end_times)])
        };

        let mut rows = Vec::new();
        let mut wars = Vec::new();
        for c in &chars {
            let ship_type = snap
                .items
                .get(&c.active_ship_id)
                .map(|i| PyRep::Integer(i64::from(i.type_id)))
                .unwrap_or(PyRep::None);
            let is_queue_paused = snap.paused_skill_queues.contains(&c.character_id);
            let queue_head = (!is_queue_paused)
                .then(|| snap.skill_queues.get(&c.character_id).and_then(|q| q.first()))
                .flatten();
            let (skill_type, to_level, start_t, end_t, finish_sp, trained_sp) = match queue_head {
                Some(e) => {
                    let start = e.started_at_unix.unwrap_or(now_unix);
                    let eff_dur = super::jump_clone_names::effective_skill_queue_entry_duration_seconds(
                        ctx,
                        snap,
                        c.character_id,
                        e,
                    )
                    .max(0.0);
                    let end_ft = unix_to_filetime(start)
                        + if eff_dur > 0.0 && eff_dur < 1.0 {
                            ((eff_dur * 10_000_000.0).round() as i64).max(1)
                        } else {
                            (eff_dur as i64) * 10_000_000
                        };
                    (
                        PyRep::Integer(i64::from(e.type_id)),
                        PyRep::Integer(i64::from(e.target_level)),
                        PyRep::Integer(unix_to_filetime(start)),
                        PyRep::Integer(end_ft),
                        PyRep::Real(e.end_sp),
                        PyRep::Real(e.start_sp),
                    )
                }
                None => (PyRep::None, PyRep::None, PyRep::None, PyRep::None, PyRep::None, PyRep::None),
            };
            let queue_end = (!is_queue_paused)
                .then(|| snap.skill_queues.get(&c.character_id).filter(|q| !q.is_empty()))
                .flatten()
                .map(|q| {
                    let start = q[0].started_at_unix.unwrap_or(now_unix);
                    let total: f64 = q
                        .iter()
                        .map(|e| {
                            super::jump_clone_names::effective_skill_queue_entry_duration_seconds(
                                ctx,
                                snap,
                                c.character_id,
                                e,
                            )
                            .max(0.0)
                        })
                        .sum();
                    let end_ft = unix_to_filetime(start)
                        + if total > 0.0 && total < 1.0 {
                            ((total * 10_000_000.0).round() as i64).max(1)
                        } else {
                            (total as i64) * 10_000_000
                        };
                    PyRep::Integer(end_ft)
                });
            let unread = snap
                .mails
                .iter()
                .filter(|m| {
                    m.recipient_id == c.character_id
                        && !snap.deleted_mails.contains(&(c.character_id, m.message_id))
                        && !snap.read_mails.contains(&(c.character_id, m.message_id))
                })
                .count();
            let is_resculpt_pending = store.resculpt_pending.contains(&c.character_id)
                || snap
                    .cluster_and_runtime
                    .resculpt_pending
                    .contains(&c.character_id);
            let paperdoll_state = if is_resculpt_pending { 1 } else { 0 };
            let alliance_id = c
                .alliance_id
                .or_else(|| snap.corporations.get(&c.corporation_id).and_then(|co| co.alliance_id));
            let delete_prepare_dt = lifecycle_store
                .delete_prepared_unix
                .get(&c.character_id)
                .map(|&prep| PyRep::Integer(unix_to_filetime(prep.saturating_add(BIOMASS_DELAY_SECS))))
                .unwrap_or(PyRep::None);
            rows.push(PyRep::keyval([
                ("characterID", PyRep::Integer(c.character_id)),
                ("characterName", PyRep::String(c.name.clone())),
                ("stationID", c.station_id.or(c.structure_id).map(PyRep::Integer).unwrap_or(PyRep::None)),
                ("solarSystemID", PyRep::Integer(i64::from(c.solar_system_id))),
                ("balance", PyRep::Real(c.balance.to_wire_f64())),
                // DERIVED: wallet deltas since the previous session are not tracked, so no change.
                ("balanceChange", PyRep::Real(0.0)),
                ("skillPoints", PyRep::Real(c.skill_points)),
                ("corporationID", PyRep::Integer(c.corporation_id)),
                ("allianceID", alliance_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
                ("factionID", c.war_faction_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
                ("unreadMailCount", PyRep::Integer(unread as i64)),
                ("shipTypeID", ship_type),
                ("raceID", PyRep::Integer(i64::from(c.race_id))),
                ("bloodlineID", PyRep::Integer(i64::from(c.bloodline_id))),
                ("gender", PyRep::Integer(i64::from(c.gender))),
                ("paperdollState", PyRep::Integer(paperdoll_state)),
                ("finishedSkills", PyRep::List(Vec::new())),
                ("skillTypeID", skill_type),
                ("toLevel", to_level),
                ("trainingStartTime", start_t),
                ("trainingEndTime", end_t),
                ("queueEndTime", queue_end.unwrap_or(PyRep::None)),
                ("finishSP", finish_sp),
                ("trainedSP", trained_sp),
                ("deletePrepareDateTime", delete_prepare_dt),
                ("lockTypeID", PyRep::None),
                // DERIVED: logoff times are not stored; the creation date stands in so the client's
                // "most recently played first" sort is at least stable.
                ("logoffDate", PyRep::Integer(unix_to_filetime(c.create_date_unix.max(1)))),
            ]));
            for w in snap.wars.values().filter(|w| w.active) {
                let involved = w.aggressor_corp_id == c.corporation_id || w.defender_corp_id == c.corporation_id;
                if involved {
                    wars.push(PyRep::keyval([
                        ("characterID", PyRep::Integer(c.character_id)),
                        ("warID", PyRep::Integer(w.war_id)),
                        ("declaredByID", PyRep::Integer(w.aggressor_corp_id)),
                        ("againstID", PyRep::Integer(w.defender_corp_id)),
                        ("mutual", PyRep::Bool(w.mutual)),
                        ("ally", PyRep::Bool(false)),
                    ]));
                }
            }
        }
        (training_details, rows, wars)
    });
    Ok(PyRep::Tuple(vec![user_details, training_details, PyRep::List(rows), PyRep::List(wars)]))
}

#[cfg(test)] #[path = "char_selection_tests.rs"] mod char_selection_tests;

