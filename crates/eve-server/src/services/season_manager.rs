//! `season_manager` — Seasonal event and challenge tracking service (`seasonManager`).
//!
//! Tracks active seasons, character challenges, progress, rewards, and loot tables.
#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    OnChallengeCompleted, OnChallengeExpired, OnChallengeProgressUpdate,
    OnChallengeRewardsGranted, OnRedeemingQueueUpdated, OnRedeemingTokensUpdated,
    OnSeasonOmegaRewardsClaimed, OnSeasonSelected, OnSeasonalGoalCompleted,
    OnSeasonalPointsUpdated, OnSeasonsFsdDataChanged,
};
use crate::router::{NotificationTarget, ServerContext};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::HashMap;

pub const SEASON_STATE_KEY_PREFIX: &str = "season_state:";

pub use eve_db::{CharacterChallenge, CharacterSeasonState};

pub fn load_season_state_from_blobs(snap: &eve_db::WorldStateSnapshot, char_id: i64) -> CharacterSeasonState {
    snap.seasons_and_campaigns
        .season_states
        .get(&char_id)
        .cloned()
        .unwrap_or_default()
}

pub fn save_season_state_to_blobs(snap: &mut eve_db::WorldStateSnapshot, char_id: i64, state: &CharacterSeasonState) {
    snap.seasons_and_campaigns
        .season_states
        .insert(char_id, state.clone());
}

pub use self::{
    load_season_state_from_blobs as load_season_state,
    save_season_state_to_blobs as save_season_state,
};

pub use super::season_fsd::*;

#[path = "season_manager_ops.rs"]
pub(crate) mod ops;

/// Active challenge dictionary entries `(challenge_id, seasons.common.challenge.Challenge)` sorted by `challenge_id`.
fn sorted_challenge_dict(
    st: &CharacterSeasonState,
    char_id: i64,
    sde: &eve_sde::SdeRegistry,
) -> Vec<(PyRep, PyRep)> {
    let mut list: Vec<_> = st.challenges.values().filter(|c| !c.claimed).collect();
    list.sort_by_key(|c| c.challenge_id);
    list.into_iter()
        .map(|c| {
            (
                PyRep::Integer(c.challenge_id),
                challenge_to_v24_object(c, st.season_points, char_id, sde),
            )
        })
        .collect()
}

fn emit_expired_challenges(
    ctx: &ServerContext,
    char_id: i64,
    season_points: i64,
    expired: &[(i64, CharacterChallenge)],
) {
    for (old_id, new_ch) in expired {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnChallengeExpired {
                challenge_id: *old_id,
                new_challenge: challenge_to_v24_object(new_ch, season_points, char_id, &ctx.sde),
            },
        );
    }
}

fn lock_cluster_misc(
    ctx: &ServerContext,
) -> eve_db::lock_rank::RankedMutexGuard<
    '_,
    crate::services::cluster_macho_misc_services::ClusterMiscRuntimeState,
    { eve_db::lock_rank::RANK_LEAF },
> {
    ctx.cluster_misc_state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn requires_space_presence_for_client_event(event_type: &str) -> bool {
    matches!(
        event_type,
        "client_doubleClickInSpace"
            | "client_selectSpaceBracket"
            | "client_approach"
            | "client_orbit"
            | "client_orbitAsteroid"
            | "client_lockAsteroid"
            | "client_orbitHostileNPC"
            | "client_lockHostileNPC"
            | "client_lockTarget"
            | "client_activateGun"
            | "client_launchProbes"
            | "client_reachPerfectScanResult"
            | "client_bookmarkWormhole"
            | "client_lootItems"
            | "client_activateSalvager"
    )
}

/// Marks `session_id` as holding initialized V24 `SeasonService` challenge state for `char_id`.
pub(crate) fn mark_season_session_initialized(ctx: &ServerContext, char_id: i64, session_id: u64) {
    if char_id <= 0 {
        return;
    }
    let mut guard = lock_cluster_misc(ctx);
    guard.season_initialized_sessions.insert(char_id, session_id);
}

/// Clears any initialized `SeasonService` session marker for `char_id`.
pub(crate) fn clear_season_session_initialized(ctx: &ServerContext, char_id: i64) {
    if char_id <= 0 {
        return;
    }
    let mut guard = lock_cluster_misc(ctx);
    guard.season_initialized_sessions.remove(&char_id);
}

/// Clears all initialized `SeasonService` session markers across online characters
/// when a broadcast season lifecycle event resets client `SeasonService` state.
pub(crate) fn clear_all_season_sessions_initialized(ctx: &ServerContext) {
    let mut guard = lock_cluster_misc(ctx);
    guard.season_initialized_sessions.clear();
}

fn is_season_session_initialized(ctx: &ServerContext, char_id: i64, session_id: u64) -> bool {
    if char_id <= 0 {
        return false;
    }
    let guard = lock_cluster_misc(ctx);
    guard.season_initialized_sessions.get(&char_id).copied() == Some(session_id)
}

#[derive(Clone, Copy)]
struct SeasonCatalogActivity {
    has_any_season_entries: bool,
    active_for_char: bool,
}

/// Inspects preloaded `catalog` to determine whether any season is active (`end_time_ft > now_ft`)
/// and whether `st.selected_season_id` (if selected) has not already ended.
fn inspect_season_activity_with_catalog(
    st: &CharacterSeasonState,
    catalog: &std::collections::BTreeMap<i64, SeasonConfig>,
    now_ft: i64,
) -> SeasonCatalogActivity {
    let has_any_season_entries = !catalog.is_empty();
    let any_active = catalog.values().any(|cfg| cfg.end_time_ft > now_ft);
    let selected_ended = st.selected_season_id > 0
        && catalog
            .get(&st.selected_season_id)
            .is_some_and(|cfg| cfg.end_time_ft <= now_ft);
    SeasonCatalogActivity {
        has_any_season_entries,
        active_for_char: any_active && !selected_ended,
    }
}

/// Inspects whether `seasons_catalog` has any active season (`end_time_ft > now_ft`) and
/// whether `st.selected_season_id` (if selected) has not already ended.
fn inspect_season_activity(
    st: &CharacterSeasonState,
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    now_ft: i64,
) -> SeasonCatalogActivity {
    let catalog = load_seasons_catalog(snap, sde, now_ft);
    inspect_season_activity_with_catalog(st, &catalog, now_ft)
}

/// Expires active challenges on cluster ticks for already-initialized online sessions and
/// emits `OnChallengeExpired(old_id, new_challenge)` so live clients replace stale entries in place.
pub(crate) fn sweep_expired_online_challenges(ctx: &ServerContext) {
    let initialized: Vec<(i64, u64)> = {
        let guard = lock_cluster_misc(ctx);
        let mut entries: Vec<(i64, u64)> = guard
            .season_initialized_sessions
            .iter()
            .map(|(&cid, &sid)| (cid, sid))
            .collect();
        entries.sort_by_key(|(cid, _)| *cid);
        entries
    };
    if initialized.is_empty() {
        return;
    }

    let now_ft = ctx.now_blueos_filetime_ticks();
    let inspected: Vec<(i64, u64, u64, bool, bool)> = ctx.db.with_snapshot(|snap| {
        // Load the catalog once per tick instead of rebuilding per initialized character.
        let catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
        let default_state = CharacterSeasonState::default();
        initialized
            .into_iter()
            .map(|(cid, init_sid)| {
                let Some(user_id) = snap.characters.get(&cid).map(|c| c.user_id) else {
                    return (cid, init_sid, 0, false, false);
                };
                let st = snap
                    .seasons_and_campaigns
                    .season_states
                    .get(&cid)
                    .unwrap_or(&default_state);
                let active_for_char =
                    inspect_season_activity_with_catalog(st, &catalog, now_ft).active_for_char;
                let has_expired = st.challenges.values().any(|ch| {
                    !ch.claimed
                        && !ch.is_dormant
                        && ch.expiration_date > 0
                        && now_ft >= ch.expiration_date
                });
                (cid, init_sid, user_id, active_for_char, has_expired)
            })
            .collect()
    });

    let mut active_candidates: Vec<(i64, u64)> = Vec::new();
    let mut stale_chars: Vec<(i64, u64)> = Vec::new();
    for (cid, init_sid, user_id, active_for_char, has_expired) in inspected {
        let is_current = user_id != 0
            && ctx
                .db
                .get_online_session(user_id)
                .is_some_and(|s| s.character_id == Some(cid) && s.session_id == init_sid);
        if !is_current || !active_for_char {
            stale_chars.push((cid, init_sid));
        } else if has_expired {
            active_candidates.push((cid, init_sid));
        }
    }

    let mut pending_emissions: Vec<(i64, u64, i64, Vec<(i64, CharacterChallenge)>)> = Vec::new();
    if !active_candidates.is_empty() {
        ctx.db.with_mut_snapshot(|snap| {
            let mut_now_ft = ctx.now_blueos_filetime_ticks();
            // Load catalogs and localized challenge definitions once for all candidates in this tick.
            let activity_catalog = load_seasons_catalog(snap, &ctx.sde, mut_now_ft);
            let bounds_catalog = ops::load_fsd_seasons_catalog_clean(snap, &ctx.sde, mut_now_ft);
            let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
            for (cid, init_sid) in active_candidates {
                let mut st = load_season_state_from_blobs(snap, cid);
                if !inspect_season_activity_with_catalog(&st, &activity_catalog, mut_now_ft)
                    .active_for_char
                {
                    stale_chars.push((cid, init_sid));
                    continue;
                }
                let (season_end_ft, max_active) = ops::resolve_season_bounds_from_catalog(
                    &st,
                    snap,
                    &bounds_catalog,
                    mut_now_ft,
                );
                let expired = ops::fill_and_normalize_character_challenges(
                    &mut st,
                    &defs,
                    snap,
                    cid,
                    mut_now_ft,
                    season_end_ft,
                    max_active,
                );
                sync_character_challenges_with_defs(&mut st, &defs, snap, cid);
                save_season_state_to_blobs(snap, cid, &st);
                if !expired.is_empty() {
                    pending_emissions.push((cid, init_sid, st.season_points, expired));
                }
            }
        });
    }

    if !stale_chars.is_empty() {
        let mut guard = lock_cluster_misc(ctx);
        for (cid, init_sid) in stale_chars {
            if guard.season_initialized_sessions.get(&cid).copied() == Some(init_sid) {
                guard.season_initialized_sessions.remove(&cid);
            }
        }
    }

    for (cid, init_sid, pts, expired) in pending_emissions {
        let still_initialized = {
            let guard = lock_cluster_misc(ctx);
            guard.season_initialized_sessions.get(&cid).copied() == Some(init_sid)
        };
        if still_initialized {
            emit_expired_challenges(ctx, cid, pts, &expired);
        }
    }
}

fn resolve_season_bounds(
    st: &CharacterSeasonState,
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    now_ft: i64,
) -> (i64, usize) {
    ops::resolve_season_bounds_clean(st, snap, sde, now_ft)
}

fn read_character_season_state<F, R>(ctx: &ServerContext, char_id: i64, f: F) -> R
where
    F: FnOnce(&CharacterSeasonState, &eve_db::WorldStateSnapshot) -> R,
{
    ctx.db.with_snapshot(|snap| {
        let mut st = load_season_state_from_blobs(snap, char_id);
        let now_ft = ctx.now_blueos_filetime_ticks();
        let (season_end_ft, max_active) = resolve_season_bounds(&st, snap, &ctx.sde, now_ft);
        let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
        let _ = ops::fill_and_normalize_character_challenges(&mut st, &defs, snap, char_id, now_ft, season_end_ft, max_active);
        sync_character_challenges_with_defs(&mut st, &defs, snap, char_id);
        f(&st, snap)
    })
}

pub fn with_season_state<F, R>(ctx: &ServerContext, char_id: i64, f: F) -> Result<R, BridgeRpcError>
where
    F: FnOnce(&mut CharacterSeasonState, &mut eve_db::WorldStateSnapshot) -> Result<R, BridgeRpcError>,
{
    ctx.db.try_with_mut_snapshot(|snap| {
        let mut state = load_season_state_from_blobs(snap, char_id);
        let out = f(&mut state, snap)?;
        save_season_state_to_blobs(snap, char_id, &state);
        Ok(out)
    })
}

pub fn challenge_to_keyval(c: &CharacterChallenge, season_points: i64) -> PyRep {
    PyRep::keyval([
        ("challengeID", PyRep::Integer(c.challenge_id)),
        ("challenge_id", PyRep::Integer(c.challenge_id)),
        ("seasonID", PyRep::Integer(c.season_id)),
        ("season_id", PyRep::Integer(c.season_id)),
        ("seasonPoints", PyRep::Integer(season_points)),
        ("season_points", PyRep::Integer(season_points)),
        ("title", PyRep::String(c.title.clone())),
        ("description", PyRep::String(c.description.clone())),
        ("points", PyRep::Integer(c.points)),
        ("progress", PyRep::Integer(c.progress)),
        ("maxProgress", PyRep::Integer(c.max_progress)),
        ("max_progress", PyRep::Integer(c.max_progress)),
        ("completed", PyRep::Bool(c.completed)),
        ("claimed", PyRep::Bool(c.claimed)),
        ("isDormant", PyRep::Bool(c.is_dormant)),
        ("is_dormant", PyRep::Bool(c.is_dormant)),
        ("expirationDate", PyRep::Integer(c.expiration_date)),
        ("expiration_date", PyRep::Integer(c.expiration_date)),
    ])
}

/// Encodes a [`CharacterChallenge`] as a V24 `seasons.common.challenge.Challenge` instance (`PyObjectEx2`)
/// so client methods (`has_unclaimed_completion_rewards`, `is_progress_complete`, `has_completion_rewards`)
/// and Rust `.dict_get(...)` inspections both work seamlessly.
pub fn challenge_to_v24_object(
    c: &CharacterChallenge,
    season_points: i64,
    char_id: i64,
    sde: &eve_sde::SdeRegistry,
) -> PyRep {
    let meta_map = ops::fsd_challenge_ui_meta(sde);
    let meta = meta_map.get(&c.challenge_id);
    let opt_id = |id: i64| -> PyRep {
        if id > 0 {
            PyRep::Integer(id)
        } else {
            PyRep::None
        }
    };
    let reward_date = if c.completed && !c.claimed {
        PyRep::Integer(c.expiration_date.max(1))
    } else {
        PyRep::None
    };
    let finish_date = if c.claimed {
        PyRep::Integer(c.expiration_date.max(1))
    } else {
        PyRep::None
    };
    let reward_type = if c.reward_type_id > 0 {
        PyRep::Integer(c.reward_type_id as i64)
    } else {
        PyRep::None
    };
    let state_dict = PyRep::Dict(vec![
        (PyRep::String("challenge_id".into()), PyRep::Integer(c.challenge_id)),
        (PyRep::String("challengeID".into()), PyRep::Integer(c.challenge_id)),
        (PyRep::String("challenge_type_id".into()), PyRep::Integer(c.challenge_id)),
        (PyRep::String("character_id".into()), PyRep::Integer(char_id)),
        (PyRep::String("season_id".into()), PyRep::Integer(c.season_id)),
        (PyRep::String("seasonID".into()), PyRep::Integer(c.season_id)),
        (PyRep::String("season_points".into()), PyRep::Integer(season_points)),
        (PyRep::String("seasonPoints".into()), PyRep::Integer(season_points)),
        (
            PyRep::String("event_type".into()),
            PyRep::String(meta.map(|m| m.event_type.clone()).unwrap_or_default()),
        ),
        (PyRep::String("expiration_date".into()), PyRep::Integer(c.expiration_date)),
        (PyRep::String("expirationDate".into()), PyRep::Integer(c.expiration_date)),
        (PyRep::String("finish_date".into()), finish_date),
        (PyRep::String("is_expired".into()), PyRep::Bool(false)),
        (PyRep::String("progress".into()), PyRep::Integer(c.progress)),
        (PyRep::String("max_progress".into()), PyRep::Integer(c.max_progress.max(1))),
        (PyRep::String("maxProgress".into()), PyRep::Integer(c.max_progress.max(1))),
        (
            PyRep::String("message_text".into()),
            opt_id(meta.map(|m| m.message_text_id).unwrap_or(0)),
        ),
        (
            PyRep::String("progress_text".into()),
            opt_id(meta.map(|m| m.progress_text_id).unwrap_or(0)),
        ),
        (
            PyRep::String("name".into()),
            opt_id(meta.map(|m| m.display_name_id).unwrap_or(0)),
        ),
        (
            PyRep::String("challenge_category".into()),
            PyRep::String(
                meta.map(|m| m.challenge_category.clone())
                    .unwrap_or_else(|| "PvE".to_string()),
            ),
        ),
        (
            PyRep::String("challenge_security".into()),
            PyRep::String(meta.map(|m| m.challenge_security.clone()).unwrap_or_default()),
        ),
        (PyRep::String("points_awarded".into()), PyRep::Integer(c.points)),
        (
            PyRep::String("isk_awarded".into()),
            PyRep::Integer(meta.map(|m| m.isk_awarded).unwrap_or(0)),
        ),
        (
            PyRep::String("is_coop".into()),
            PyRep::Bool(meta.is_some_and(|m| m.is_coop)),
        ),
        (
            PyRep::String("expiration_minutes".into()),
            PyRep::Integer(meta.map(|m| m.expiration_time_minutes).unwrap_or(0)),
        ),
        (PyRep::String("received_date".into()), PyRep::Integer(c.expiration_date)),
        (PyRep::String("start_date".into()), PyRep::Integer(c.expiration_date)),
        (
            PyRep::String("should_be_active_on_season_start".into()),
            PyRep::Bool(meta.map(|m| m.should_be_active_on_season_start).unwrap_or(!c.is_dormant)),
        ),
        (
            PyRep::String("should_only_appear_once_per_season".into()),
            PyRep::Bool(meta.is_some_and(|m| m.should_only_appear_once_per_season)),
        ),
        (
            PyRep::String("next_challenge".into()),
            meta.and_then(|m| m.next_challenge).map(PyRep::Integer).unwrap_or(PyRep::None),
        ),
        (
            PyRep::String("is_chained".into()),
            PyRep::Bool(meta.is_some_and(|m| m.is_chained)),
        ),
        (
            PyRep::String("should_not_expire_at_downtime".into()),
            PyRep::Bool(meta.is_some_and(|m| m.should_not_expire_at_downtime)),
        ),
        (PyRep::String("is_dormant".into()), PyRep::Bool(c.is_dormant)),
        (PyRep::String("isDormant".into()), PyRep::Bool(c.is_dormant)),
        (PyRep::String("reward_type".into()), reward_type),
        (PyRep::String("reward_amount".into()), PyRep::Integer(c.reward_quantity as i64)),
        (PyRep::String("reward_date".into()), reward_date),
        (
            PyRep::String("reward_type_soul_bound".into()),
            PyRep::Bool(meta.is_some_and(|m| m.reward_type_soul_bound)),
        ),
        (PyRep::String("title".into()), PyRep::String(c.title.clone())),
        (PyRep::String("description".into()), PyRep::String(c.description.clone())),
        (PyRep::String("points".into()), PyRep::Integer(c.points)),
        (PyRep::String("completed".into()), PyRep::Bool(c.completed)),
        (PyRep::String("claimed".into()), PyRep::Bool(c.claimed)),
    ]);
    PyRep::ObjectEx {
        is_type_2: true,
        header: Box::new(PyRep::Tuple(vec![
            PyRep::Tuple(vec![PyRep::Token("seasons.common.challenge.Challenge".into())]),
            state_dict,
        ])),
        list: Vec::new(),
        dict: Vec::new(),
    }
}

/// Builds the complete V24 `character_progress` `util.KeyVal` shared by `OnSeasonSelected`
/// and `get_character_progress_by_character_id` (fixes `#1043` and `#1044`).
#[allow(clippy::too_many_arguments)]
fn build_character_progress_keyval(
    st: &CharacterSeasonState,
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    char_id: i64,
    season_id: i64,
    max_season_points_override: Option<i64>,
    now_ft: i64,
    extra_fields: Vec<(&'static str, PyRep)>,
) -> PyRep {
    let claimed_cnt = (st.claimed_challenges.len()
        + st.challenges.values().filter(|c| c.claimed).count()) as i64;
    let max_pts = max_season_points_override
        .filter(|&p| p > 0)
        .unwrap_or_else(|| ops::resolve_season_max_points(snap, sde, season_id, now_ft))
        .max(10);
    let reward_tids = ops::resolve_season_reward_type_ids(sde, season_id);
    let (seasonal_goals, next_seasonal_goal, last_seasonal_goal) =
        ops::build_seasonal_goals_payload(st, max_pts, &reward_tids);
    let mut fields = vec![
        ("character_id", PyRep::Integer(char_id)),
        ("characterID", PyRep::Integer(char_id)),
        ("season_id", PyRep::Integer(season_id)),
        ("seasonID", PyRep::Integer(season_id)),
        ("total_points", PyRep::Integer(st.season_points)),
        ("season_points", PyRep::Integer(st.season_points)),
        ("seasonal_points", PyRep::Integer(st.season_points)),
        ("seasonPoints", PyRep::Integer(st.season_points)),
        ("max_seasonal_points", PyRep::Integer(max_pts)),
        ("seasonal_goals", seasonal_goals),
        ("next_seasonal_goal", next_seasonal_goal),
        ("last_seasonal_goal", last_seasonal_goal),
        ("claimedRewards", PyRep::Integer(claimed_cnt)),
        ("current_reward_index", PyRep::Integer(claimed_cnt)),
        ("challenges", PyRep::Dict(sorted_challenge_dict(st, char_id, sde))),
    ];
    fields.extend(extra_fields);
    PyRep::keyval(fields)
}


pub fn default_challenge(ch_id: i64, season_id: i64, now_ft: i64) -> CharacterChallenge {
    if let Some(def) = default_seasonal_challenge_definitions().into_iter().find(|d| d.challenge_id == ch_id) {
        def.to_character_challenge(season_id, now_ft)
    } else {
        let expiration_date = now_ft + 7 * 86_400 * 10_000_000;
        CharacterChallenge {
            challenge_id: ch_id,
            season_id,
            title: format!("Challenge {ch_id}"),
            description: String::new(),
            points: 10,
            progress: 0,
            max_progress: 1,
            completed: false,
            claimed: false,
            is_dormant: false,
            expiration_date,
            client_event_driven: true,
            reward_type_id: 0,
            reward_quantity: 0,
            baseline_progress: 0,
        }
    }
}

pub fn get_current_activity_count(
    event_type: &str,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> i64 {
    match event_type {
        "totalMined" | "volumeMined" => snap
            .mining_ledger
            .iter()
            .filter(|e| e.character_id == char_id)
            .map(|e| e.quantity)
            .sum::<i64>(),
        "destroyHostileNPC" => snap
            .killmails
            .values()
            .filter(|k| {
                k.attacker_character_id == char_id
                    && k.victim_character_id != 0
                    && k.victim_character_id != char_id
                    && !snap.characters.contains_key(&k.victim_character_id)
                    && !snap.corporations.contains_key(&k.victim_character_id)
            })
            .count() as i64,
        "hackingMiniGameWon" => snap
            .seasons_and_campaigns
            .hacking_wins
            .get(&char_id)
            .copied()
            .unwrap_or(0) as i64,
        "industryJobsCompleted" | "typeManufacturedCount" => snap
            .industry_jobs
            .values()
            .filter(|j| {
                j.installer_id == char_id
                    && j.activity_id == 1
                    && (j.status.eq_ignore_ascii_case("delivered")
                        || j.status.eq_ignore_ascii_case("completed")
                        || j.status == "102")
            })
            .count() as i64,
        _ => 0,
    }
}

pub fn ensure_character_challenges_with_limit(
    st: &mut CharacterSeasonState,
    defs: &[SeasonalChallengeDef],
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    now_ft: i64,
    season_end_ft: i64,
    max_active: usize,
) -> Vec<(i64, CharacterChallenge)> {
    let max_active = max_active.max(1);
    let def_map: HashMap<i64, &SeasonalChallengeDef> = defs.iter().map(|d| (d.challenge_id, d)).collect();

    // Evict already-claimed entries out of active `challenges` into `claimed_challenges` without ever resetting them.
    let claimed_ids: Vec<i64> = st
        .challenges
        .iter()
        .filter(|(_, c)| c.claimed)
        .map(|(&cid, _)| cid)
        .collect();
    for cid in claimed_ids {
        if let Some(ch) = st.challenges.remove(&cid) {
            if def_map.get(&cid).is_some_and(|d| d.should_only_appear_once_per_season) {
                st.completed_once_per_season_ids.insert(cid);
            }
            st.claimed_challenges.insert(cid, ch);
        }
    }

    // Evict expired unclaimed non-dormant challenges instead of resetting claimed/one-shot entries in place.
    let mut expired_ids: Vec<i64> = st
        .challenges
        .iter()
        .filter(|(_, c)| !c.claimed && !c.is_dormant && c.expiration_date > 0 && now_ft >= c.expiration_date)
        .map(|(&cid, _)| cid)
        .collect();
    expired_ids.sort_unstable();
    for &cid in &expired_ids {
        st.challenges.remove(&cid);
        if def_map.get(&cid).is_some_and(|d| d.should_only_appear_once_per_season) {
            st.completed_once_per_season_ids.insert(cid);
        }
    }

    let mut active_count = st
        .challenges
        .values()
        .filter(|c| !c.is_dormant && !c.claimed)
        .count();
    let mut newly_inserted: Vec<CharacterChallenge> = Vec::new();

    for allow_expired_reuse in [false, true] {
        if active_count >= max_active {
            break;
        }
        for def in defs {
            if active_count >= max_active {
                break;
            }
            if def.is_dormant
                || st.challenges.contains_key(&def.challenge_id)
                || st.claimed_challenges.contains_key(&def.challenge_id)
                || st.completed_once_per_season_ids.contains(&def.challenge_id)
            {
                continue;
            }
            if !allow_expired_reuse && expired_ids.contains(&def.challenge_id) {
                continue;
            }
            let mut ch = def.to_character_challenge_with_end(st.selected_season_id, now_ft, season_end_ft);
            ch.baseline_progress = get_current_activity_count(&def.event_type, snap, char_id);
            newly_inserted.push(ch.clone());
            st.challenges.insert(def.challenge_id, ch);
            active_count += 1;
        }
    }
    expired_ids
        .into_iter()
        .zip(newly_inserted)
        .collect()
}

pub fn ensure_character_challenges(
    st: &mut CharacterSeasonState,
    defs: &[SeasonalChallengeDef],
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    now_ft: i64,
) {
    let _ = ensure_character_challenges_with_limit(
        st,
        defs,
        snap,
        char_id,
        now_ft,
        now_ft + 30 * 86_400 * 10_000_000,
        4,
    );
}

pub fn ensure_challenges_with_defs(st: &mut CharacterSeasonState, defs: &[SeasonalChallengeDef], now_ft: i64) {
    for def in defs {
        if st.claimed_challenges.contains_key(&def.challenge_id)
            || st.completed_once_per_season_ids.contains(&def.challenge_id)
        {
            continue;
        }
        st.challenges.entry(def.challenge_id).or_insert_with(|| {
            def.to_character_challenge(st.selected_season_id, now_ft)
        });
    }
}

pub fn ensure_challenges(st: &mut CharacterSeasonState, now_ft: i64) {
    let defs = default_seasonal_challenge_definitions();
    ensure_challenges_with_defs(st, &defs, now_ft);
}

pub fn sync_character_challenges_with_defs(
    st: &mut CharacterSeasonState,
    defs: &[SeasonalChallengeDef],
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) {
    let def_map: HashMap<i64, &SeasonalChallengeDef> = defs.iter().map(|d| (d.challenge_id, d)).collect();
    for ch in st.challenges.values_mut() {
        if ch.is_dormant {
            continue;
        }
        let Some(def) = def_map.get(&ch.challenge_id) else {
            continue;
        };
        let current = get_current_activity_count(&def.event_type, snap, char_id);
        let effective = current.saturating_sub(ch.baseline_progress);
        if effective > ch.progress {
            ch.progress = effective.min(ch.max_progress);
            if ch.progress >= ch.max_progress {
                ch.completed = true;
            }
        }
    }
}

pub fn sync_character_challenges(
    st: &mut CharacterSeasonState,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) {
    let defs = load_challenge_definitions(snap);
    sync_character_challenges_with_defs(st, &defs, snap, char_id);
}

pub fn get_character_challenges_for_quasar(
    snap: &eve_db::WorldStateSnapshot,
    sde: Option<&eve_sde::SdeRegistry>,
    now_ft: i64,
    char_id: i64,
) -> Vec<CharacterChallenge> {
    let mut state = load_season_state_from_blobs(snap, char_id);
    let defs = match sde {
        Some(s) => ops::load_localized_challenge_definitions(snap, s),
        None => load_challenge_definitions(snap),
    };
    let (_, default_end_ft) = ops::active_fsd_epoch_window_ft(now_ft);
    let (season_end_ft, max_active) = match sde {
        Some(s) => resolve_season_bounds(&state, snap, s, now_ft),
        None => (default_end_ft, 4),
    };
    let _ = ops::fill_and_normalize_character_challenges(
        &mut state,
        &defs,
        snap,
        char_id,
        now_ft,
        season_end_ft,
        max_active,
    );
    sync_character_challenges_with_defs(&mut state, &defs, snap, char_id);
    let mut list: Vec<_> = state.challenges.into_values().collect();
    list.sort_by_key(|c| c.challenge_id);
    list
}

fn season_config_to_keyval(cfg: &SeasonConfig, defs: &[SeasonalChallengeDef]) -> PyRep {
    let mut tracked: Vec<String> = defs.iter().map(|d| d.event_type.clone()).collect();
    tracked.sort();
    tracked.dedup();
    // V24.01 localization.GetByMessageID(None) returns ""; passing 0 emits an unresolved marker.
    let opt_msg_id = |id: i64| {
        if id > 0 {
            PyRep::Integer(id)
        } else {
            PyRep::None
        }
    };
    PyRep::keyval([
        ("season_id", PyRep::Integer(cfg.season_id)),
        ("seasonID", PyRep::Integer(cfg.season_id)),
        ("template_id", PyRep::Integer(cfg.template_id)),
        ("title", PyRep::Integer(cfg.title_message_id)),
        ("seasonName", PyRep::String(cfg.season_name.clone())),
        ("news", PyRep::Integer(cfg.description_message_id)),
        ("navigation_card_picture_path", PyRep::String(cfg.navigation_card_picture_path.clone())),
        ("content_card_picture_path", PyRep::String(cfg.navigation_card_picture_path.clone())),
        ("background_no_logo", PyRep::String(cfg.background_no_logo.clone())),
        ("agencyLargeSeasonSelectionTitleID", PyRep::Integer(cfg.large_selection_title_id)),
        ("seasonSelectionDescriptionID", PyRep::Integer(cfg.description_message_id)),
        ("seasonSelectionHintID", PyRep::Integer(cfg.hint_message_id)),
        ("seasonSelectionTitleID", PyRep::Integer(cfg.title_message_id)),
        ("agency_card_title", opt_msg_id(cfg.title_message_id)),
        ("agency_card_hint", opt_msg_id(cfg.hint_message_id)),
        // Must stay None: V24.01 CustomContentGroupCard.ConstructBaseLayout branches on
        // `if self.agencyCardDescriptionID`, then ConstructDescriptionCont reads the
        // misspelled `self.agencyCardDescription` and crashes with AttributeError if truthy.
        ("agency_card_description", PyRep::None),
        ("start_time", PyRep::Integer(cfg.start_time_ft)),
        ("end_time", PyRep::Integer(cfg.end_time_ft)),
        ("multiple_season_running", PyRep::Bool(cfg.multiple_season_running)),
        ("is_auto_claim_enabled", PyRep::Bool(false)),
        ("feature_tag_id", PyRep::None),
        ("max_active_challenges", PyRep::Integer(cfg.max_active_challenges)),
        ("tracked_event_types", PyRep::List(tracked.into_iter().map(PyRep::String).collect())),
    ])
}

/// Dispatches calls to `seasonManager`.
use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

pub const RPCS: &[RpcEntry] = &[
    rpc_entry("seasonManager", "get_max_active_challenges", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "get_season_end_time", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "select_season", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "get_season_data_for_character", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "fill_up_and_return_challenges_for_character", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "get_challenge", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "challenge_is_dormant", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "get_challenge_expiration_date", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "process_client_event", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "claim_challenge_rewards", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "get_loot_table_by_typeID", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "get_character_progress_by_character_id", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "claim_goal_reward", RpcDispatchHandler::Sync(handle_season_manager)),
    rpc_entry("seasonManager", "reload_fsd_data", RpcDispatchHandler::Sync(handle_season_manager)),
];

pub fn handle_season_manager(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if service != "seasonManager" {
        return None;
    }

    match (service, method) {
        ("seasonManager", "get_max_active_challenges") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let max_ch = ctx.db.with_snapshot(|snap| {
                if let Some(cfg) = &snap.seasons_and_campaigns.season_configuration {
                    return cfg.max_active_challenges.max(1);
                }
                let st = load_season_state_from_blobs(snap, char_id);
                let catalog = load_seasons_catalog(snap, &ctx.sde, ctx.now_blueos_filetime_ticks());
                if let Some(cfg) = catalog.get(&st.selected_season_id) {
                    return cfg.max_active_challenges.max(1);
                }
                let defs = load_challenge_definitions_with_sde(snap, &ctx.sde);
                defs.iter().filter(|d| !d.is_dormant).count().min(4).max(1) as i64
            });
            Some(Ok(PyRep::Integer(max_ch)))
        }
        ("seasonManager", "get_season_end_time") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let end_ft_opt = ctx.db.with_snapshot(|snap| {
                let st = load_season_state_from_blobs(snap, char_id);
                let now_ft = ctx.now_blueos_filetime_ticks();
                ops::resolve_season_end_time_readonly(
                    snap,
                    &ctx.sde,
                    st.selected_season_id,
                    now_ft,
                )
            });
            Some(Ok(end_ft_opt.map(PyRep::Integer).unwrap_or(PyRep::None)))
        }
        ("seasonManager", "select_season") => {
            // Resolve active season schedule from persisted catalog or SDE community_track_templates
            // when not overridden in service_state_blobs (rpc:seasonManager.select_season)
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Some(res) = crate::services::notify_emitters_seasons_tactical::handle_select_season_clear_if_none_or_zero(ctx, char_id, args.first()) {
                return Some(res);
            }
            let Some(season_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidSeasonId".into(),
                    message: "select_season requires an integer season ID".into(),
                    client_error: None,
                }));
            };
            let res = with_season_state(ctx, char_id, |st, snap| {
                let now_ft = ctx.now_blueos_filetime_ticks();
                let catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
                let Some(active_cfg) = catalog.get(&season_id).cloned() else {
                    return Err(BridgeRpcError {
                        code: "InvalidSeasonId".into(),
                        message: format!("Unknown or inactive season ID {season_id}"),
                        client_error: None,
                    });
                };
                if active_cfg.end_time_ft <= now_ft {
                    return Err(BridgeRpcError {
                        code: "InvalidSeasonId".into(),
                        message: format!("Season ID {season_id} has already ended"),
                        client_error: None,
                    });
                }
                st.selected_season_id = season_id;
                for ch in st.challenges.values_mut().chain(st.claimed_challenges.values_mut()) {
                    ch.season_id = season_id;
                }
                snap.seasons_and_campaigns
                    .active_seasons
                    .insert(char_id, season_id);

                let defs = load_challenge_definitions_with_sde(snap, &ctx.sde);
                let season_data_kv = season_config_to_keyval(&active_cfg, &defs);
                let character_progress_kv = build_character_progress_keyval(
                    st,
                    snap,
                    &ctx.sde,
                    char_id,
                    season_id,
                    Some(active_cfg.max_season_points),
                    now_ft,
                    Vec::new(),
                );
                Ok((season_data_kv, character_progress_kv))
            });
            match res {
                Ok((season_data_kv, character_progress_kv)) => {
                    mark_season_session_initialized(ctx, char_id, session.session_id);
                    ctx.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnSeasonSelected {
                            character_id: char_id,
                            season_data: season_data_kv,
                            character_progress: character_progress_kv,
                        },
                    );
                    Some(Ok(PyRep::Bool(true)))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("seasonManager", "get_season_data_for_character") => {
            // Load character season state, SDE community_track_templates schedule, and
            // challenge definitions (rpc:seasonManager.get_season_data_for_character)
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let (rep, has_active_season) = ctx.db.with_mut_snapshot(|snap| {
                let st = load_season_state_from_blobs(snap, char_id);
                let now_ft = ctx.now_blueos_filetime_ticks();
                let unseeded = snap.seasons_and_campaigns.seasons_catalog.is_empty();
                let catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
                if unseeded {
                    snap.seasons_and_campaigns.seasons_catalog = catalog.clone();
                }
                let defs = load_challenge_definitions_with_sde(snap, &ctx.sde);
                let active: Vec<&SeasonConfig> = catalog
                    .values()
                    .filter(|cfg| cfg.end_time_ft > now_ft)
                    .collect();
                if active.is_empty() {
                    (PyRep::None, false)
                } else if st.selected_season_id == 0 && active.len() > 1 {
                    let list: Vec<PyRep> = active
                        .into_iter()
                        .map(|cfg| season_config_to_keyval(cfg, &defs))
                        .collect();
                    (PyRep::List(list), true)
                } else if let Some(cfg) = catalog
                    .get(&st.selected_season_id)
                    .filter(|c| c.end_time_ft > now_ft)
                    .or_else(|| active.first().copied())
                {
                    (season_config_to_keyval(cfg, &defs), true)
                } else {
                    (PyRep::None, false)
                }
            });
            if !has_active_season {
                clear_season_session_initialized(ctx, char_id);
            }
            Some(Ok(rep))
        }
        ("seasonManager", "fill_up_and_return_challenges_for_character") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let res = with_season_state(ctx, char_id, |st, snap| {
                let now_ft = ctx.now_blueos_filetime_ticks();
                let season_active = inspect_season_activity(st, snap, &ctx.sde, now_ft).active_for_char;
                let (season_end_ft, max_active) = resolve_season_bounds(st, snap, &ctx.sde, now_ft);
                let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                let expired = ops::fill_and_normalize_character_challenges(st, &defs, snap, char_id, now_ft, season_end_ft, max_active);
                sync_character_challenges_with_defs(st, &defs, snap, char_id);
                Ok((sorted_challenge_dict(st, char_id, &ctx.sde), st.season_points, expired, season_active))
            });
            match res {
                Ok((challenges, pts, expired, season_active)) => {
                    if season_active {
                        mark_season_session_initialized(ctx, char_id, session.session_id);
                    } else {
                        clear_season_session_initialized(ctx, char_id);
                    }
                    emit_expired_challenges(ctx, char_id, pts, &expired);
                    Some(Ok(PyRep::Dict(challenges)))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("seasonManager", "get_challenge") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ch_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "ChallengeNotFound".into(),
                    message: "get_challenge requires a challenge ID".into(),
                    client_error: None,
                }));
            };
            let res = read_character_season_state(ctx, char_id, |st, snap| {
                if let Some(c) = st.challenges.get(&ch_id).or_else(|| st.claimed_challenges.get(&ch_id)) {
                    Ok(challenge_to_v24_object(c, st.season_points, char_id, &ctx.sde))
                } else {
                    let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                    if let Some(def) = defs.iter().find(|d| d.challenge_id == ch_id) {
                        let now_ft = ctx.now_blueos_filetime_ticks();
                        let (season_end_ft, _) = resolve_season_bounds(st, snap, &ctx.sde, now_ft);
                        let ch = ops::build_character_challenge(def, st.selected_season_id, snap, char_id, now_ft, season_end_ft, def.is_dormant);
                        Ok(challenge_to_v24_object(&ch, st.season_points, char_id, &ctx.sde))
                    } else {
                        Err(BridgeRpcError {
                            code: "ChallengeNotFound".into(),
                            message: format!("Challenge {ch_id} not found"),
                            client_error: None,
                        })
                    }
                }
            });
            Some(res)
        }
        ("seasonManager", "challenge_is_dormant") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ch_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "ChallengeNotFound".into(),
                    message: "challenge_is_dormant requires a challenge ID".into(),
                    client_error: None,
                }));
            };
            let res = read_character_season_state(ctx, char_id, |st, snap| {
                if let Some(c) = st.challenges.get(&ch_id).or_else(|| st.claimed_challenges.get(&ch_id)) {
                    let is_dormant = c.is_dormant || (c.completed && !c.claimed);
                    Ok(PyRep::Bool(is_dormant))
                } else {
                    let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                    if let Some(def) = defs.iter().find(|d| d.challenge_id == ch_id) {
                        Ok(PyRep::Bool(def.is_dormant))
                    } else {
                        Err(BridgeRpcError {
                            code: "ChallengeNotFound".into(),
                            message: format!("Challenge {ch_id} not found"),
                            client_error: None,
                        })
                    }
                }
            });
            Some(res)
        }
        ("seasonManager", "get_challenge_expiration_date") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(ch_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "ChallengeNotFound".into(),
                    message: "get_challenge_expiration_date requires a challenge ID".into(),
                    client_error: None,
                }));
            };
            let res = read_character_season_state(ctx, char_id, |st, snap| {
                if let Some(c) = st.challenges.get(&ch_id).or_else(|| st.claimed_challenges.get(&ch_id)) {
                    Ok(PyRep::Integer(c.expiration_date))
                } else {
                    let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                    if let Some(def) = defs.iter().find(|d| d.challenge_id == ch_id) {
                        let now_ft = ctx.now_blueos_filetime_ticks();
                        let (season_end_ft, _) = resolve_season_bounds(st, snap, &ctx.sde, now_ft);
                        let ch = ops::build_character_challenge(def, st.selected_season_id, snap, char_id, now_ft, season_end_ft, def.is_dormant);
                        Ok(PyRep::Integer(ch.expiration_date))
                    } else {
                        Err(BridgeRpcError {
                            code: "ChallengeNotFound".into(),
                            message: format!("Challenge {ch_id} not found"),
                            client_error: None,
                        })
                    }
                }
            });
            Some(res)
        }
        ("seasonManager", "process_client_event") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let arg0_int = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| kwargs.get("challenge_id").and_then(|v| v.as_i64()));
            let arg0_str = args
                .first()
                .and_then(|a| a.as_str())
                .or_else(|| kwargs.get("event_name").and_then(|v| v.as_str()))
                .or_else(|| kwargs.get("event_type").and_then(|v| v.as_str()));
            if arg0_int.is_none() && arg0_str.is_none() {
                return Some(Err(BridgeRpcError {
                    code: "ChallengeNotFound".into(),
                    message: "Challenge not found".into(),
                    client_error: None,
                }));
            }
            if let Some(raw_amt) = kwargs
                .get("amount")
                .filter(|v| !matches!(v, PyRep::None))
                .or_else(|| {
                    args.get(1)
                        .filter(|v| !matches!(v, PyRep::None | PyRep::Dict(_) | PyRep::KeyVal(_)))
                })
            {
                if raw_amt.as_i64().is_none_or(|n| n <= 0) {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidEventProgress".into(),
                        message: "Event progress increment must be a positive integer".into(),
                        client_error: None,
                    }));
                }
            }
            let extra_data_raw = kwargs
                .get("extra_data")
                .or_else(|| args.get(2))
                .or_else(|| args.get(1).filter(|a| matches!(a, PyRep::Dict(_) | PyRep::KeyVal(_))))
                .filter(|a| !matches!(a, PyRep::None));
            if let Some(ed) = extra_data_raw {
                if !matches!(ed, PyRep::Dict(_) | PyRep::KeyVal(_)) {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidChallengeEvent".into(),
                        message: "Client event extra_data must be a mapping or KeyVal".into(),
                        client_error: None,
                    }));
                }
            }
            let extra_data = extra_data_raw;
            let cond_catalog = fsd_challenge_conditions(&ctx.sde);
            let res = with_season_state(ctx, char_id, |st, snap| {
                // Every client UI event advances at most 1 step regardless of client-supplied amount.
                const CLIENT_EVENT_STEP: i64 = 1;
                let now_ft = ctx.now_blueos_filetime_ticks();
                let activity = inspect_season_activity(st, snap, &ctx.sde, now_ft);
                // Do not progress challenges when the configured season catalog has ended.
                if !activity.active_for_char && activity.has_any_season_entries {
                    return Ok((Vec::new(), st.season_points, Vec::new(), false, true));
                }
                let (season_end_ft, max_active) = resolve_season_bounds(st, snap, &ctx.sde, now_ft);
                let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                let expired = ops::fill_and_normalize_character_challenges(st, &defs, snap, char_id, now_ft, season_end_ft, max_active);
                sync_character_challenges_with_defs(st, &defs, snap, char_id);
                let in_space = snap
                    .characters
                    .get(&char_id)
                    .is_some_and(|ch| ch.station_id.is_none() && ch.structure_id.is_none() && ch.active_ship_id > 0);
                let mut updates: Vec<(i64, i64, bool)> = Vec::new();
                if let Some(ch_id) = arg0_int {
                    let def_opt = defs.iter().find(|d| d.challenge_id == ch_id);
                    let Some(ch) = st.challenges.get_mut(&ch_id) else {
                        if def_opt.is_some_and(|d| !d.client_event_driven) {
                            return Err(BridgeRpcError {
                                code: "InvalidChallengeEvent".into(),
                                message: "Server-side activity challenge cannot be progressed via client events".into(),
                                client_error: None,
                            });
                        }
                        return Err(BridgeRpcError {
                            code: "ChallengeNotFound".into(),
                            message: "Challenge not found".into(),
                            client_error: None,
                        });
                    };
                    if ch.is_dormant {
                        return Err(BridgeRpcError {
                            code: "ChallengeDormant".into(),
                            message: "Dormant challenge cannot be progressed".into(),
                            client_error: None,
                        });
                    }
                    let is_client_driven = def_opt.map(|d| d.client_event_driven).unwrap_or(ch.client_event_driven);
                    if !is_client_driven {
                        return Err(BridgeRpcError {
                            code: "InvalidChallengeEvent".into(),
                            message: "Server-side activity challenge cannot be progressed via client events".into(),
                            client_error: None,
                        });
                    }
                    if def_opt.is_some_and(|d| requires_space_presence_for_client_event(&d.event_type) && !in_space) {
                        return Ok((expired, st.season_points, updates, activity.active_for_char, activity.has_any_season_entries));
                    }
                    if def_opt.is_some_and(|d| !matches_challenge_conditions(d, extra_data, &cond_catalog)) {
                        return Ok((expired, st.season_points, updates, activity.active_for_char, activity.has_any_season_entries));
                    }
                    if ch.claimed || ch.completed {
                        return Ok((expired, st.season_points, updates, activity.active_for_char, activity.has_any_season_entries));
                    }
                    let was_completed = ch.completed;
                    ch.progress = ch.progress.saturating_add(CLIENT_EVENT_STEP).min(ch.max_progress);
                    if ch.progress >= ch.max_progress {
                        ch.completed = true;
                    }
                    updates.push((ch_id, ch.progress, !was_completed && ch.completed));
                } else if let Some(ev_name) = arg0_str {
                    if requires_space_presence_for_client_event(ev_name) && !in_space {
                        return Ok((expired, st.season_points, updates, activity.active_for_char, activity.has_any_season_entries));
                    }
                    let mut matching_ids: Vec<i64> = st
                        .challenges
                        .values()
                        .filter(|ch| {
                            if ch.is_dormant || ch.claimed || ch.completed {
                                return false;
                            }
                            let Some(def) = defs.iter().find(|d| d.challenge_id == ch.challenge_id) else {
                                return false;
                            };
                            def.client_event_driven
                                && def.event_type == ev_name
                                && matches_challenge_conditions(def, extra_data, &cond_catalog)
                        })
                        .map(|ch| ch.challenge_id)
                        .collect();
                    matching_ids.sort_unstable();
                    for cid in matching_ids {
                        if let Some(ch) = st.challenges.get_mut(&cid) {
                            let was_completed = ch.completed;
                            ch.progress = ch.progress.saturating_add(CLIENT_EVENT_STEP).min(ch.max_progress);
                            if ch.progress >= ch.max_progress {
                                ch.completed = true;
                            }
                            updates.push((cid, ch.progress, !was_completed && ch.completed));
                        }
                    }
                }
                Ok((expired, st.season_points, updates, activity.active_for_char, activity.has_any_season_entries))
            });
            match res {
                Ok((expired, pts, updates, season_active, has_catalog_entries)) => {
                    if !season_active && has_catalog_entries {
                        clear_season_session_initialized(ctx, char_id);
                    }
                    if season_active && is_season_session_initialized(ctx, char_id, session.session_id) {
                        emit_expired_challenges(ctx, char_id, pts, &expired);
                    }
                    if season_active || !has_catalog_entries {
                        for (cid, new_prog, newly_completed) in updates {
                            ctx.emit_typed(
                                NotificationTarget::Character(char_id),
                                OnChallengeProgressUpdate {
                                    challenge_id: cid,
                                    new_progress: new_prog,
                                },
                            );
                            if newly_completed {
                                ctx.emit_typed(
                                    NotificationTarget::Character(char_id),
                                    OnChallengeCompleted { challenge_id: cid },
                                );
                            }
                        }
                    }
                    Some(Ok(PyRep::None))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("seasonManager", "claim_challenge_rewards") => {
            let (uid, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let session_dock = session.station_id.or(session.structure_id);
            let Some(ch_id) = args.first().and_then(|a| a.as_i64()) else {
                return Some(Err(BridgeRpcError {
                    code: "ChallengeNotFound".into(),
                    message: "claim_challenge_rewards requires a challenge ID".into(),
                    client_error: None,
                }));
            };
            let now_unix = ctx.now_unix();
            let res = with_season_state(ctx, char_id, |st, snap| {
                let docked_location = session_dock.or_else(|| {
                    snap.characters
                        .get(&char_id)
                        .and_then(|c| c.station_id.or(c.structure_id))
                });
                let now_ft = ctx.now_blueos_filetime_ticks();
                let season_active = inspect_season_activity(st, snap, &ctx.sde, now_ft).active_for_char;
                let (season_end_ft, max_active) = resolve_season_bounds(st, snap, &ctx.sde, now_ft);
                let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                let expired = ops::fill_and_normalize_character_challenges(st, &defs, snap, char_id, now_ft, season_end_ft, max_active);
                let def_opt = defs.iter().find(|d| d.challenge_id == ch_id).cloned();
                sync_character_challenges_with_defs(st, &defs, snap, char_id);
                if st.claimed_challenges.contains_key(&ch_id)
                    || (!st.challenges.contains_key(&ch_id) && st.completed_once_per_season_ids.contains(&ch_id))
                {
                    return Err(BridgeRpcError {
                        code: "ChallengeAlreadyClaimed".into(),
                        message: "Challenge rewards already claimed".into(),
                        client_error: None,
                    });
                }
                let Some(ch_ref) = st.challenges.get(&ch_id) else {
                    return Err(BridgeRpcError {
                        code: "ChallengeNotFound".into(),
                        message: "Challenge not found".into(),
                        client_error: None,
                    });
                };
                if ch_ref.is_dormant {
                    return Err(BridgeRpcError {
                        code: "ChallengeDormant".into(),
                        message: "Dormant challenge cannot be claimed".into(),
                        client_error: None,
                    });
                }
                if ch_ref.claimed {
                    return Err(BridgeRpcError {
                        code: "ChallengeAlreadyClaimed".into(),
                        message: "Challenge rewards already claimed".into(),
                        client_error: None,
                    });
                }
                if !ch_ref.completed && ch_ref.progress < ch_ref.max_progress {
                    return Err(BridgeRpcError {
                        code: "ChallengeNotCompleted".into(),
                        message: "Challenge is not yet completed".into(),
                        client_error: None,
                    });
                }
                let mut ch = st.challenges.remove(&ch_id).expect("verified present");
                ch.completed = true;
                ch.claimed = true;
                let (prev_pts, reward_pts) = (st.season_points, ch.points);
                let (r_tid, r_qty, client_driven) = (ch.reward_type_id, ch.reward_quantity, ch.client_event_driven);
                if def_opt.as_ref().is_some_and(|d| d.should_only_appear_once_per_season) {
                    st.completed_once_per_season_ids.insert(ch_id);
                }
                st.claimed_challenges.insert(ch_id, ch);
                st.season_points += reward_pts;
                let pts = st.season_points;
                let mut new_balance_cents: Option<i64> = None;
                if let Some(ref def) = def_opt {
                    if !client_driven && def.isk_awarded > 0 {
                        let add_cents = eve_db::IskCents::from_isk(def.isk_awarded).0;
                        if let Some(char_rec) = snap.characters.get_mut(&char_id) {
                            char_rec.balance = eve_db::IskCents(char_rec.balance.0.saturating_add(add_cents));
                            char_rec.version = char_rec.version.wrapping_add(1);
                            new_balance_cents = Some(char_rec.balance.0);
                        }
                        if let Some(bal) = new_balance_cents {
                            snap.next_entity_id += 1;
                            let jid = snap.next_entity_id;
                            snap.wallet_journal.push(eve_db::WalletJournalEntry {
                                entry_id: jid,
                                character_id: char_id,
                                entry_type: "seasonal_challenge_reward".into(),
                                amount: eve_db::IskCents(add_cents),
                                balance_after: eve_db::IskCents(bal),
                                reason: format!("Seasonal challenge {ch_id} ISK reward"),
                            });
                            snap.wallet_journal_timestamps.insert(jid, now_unix);
                        }
                    }
                    if let Some(next_id) = def.next_challenge {
                        let next_def = defs.iter().find(|d| d.challenge_id == next_id);
                        if let Some(existing) = st.challenges.get_mut(&next_id) {
                            if existing.is_dormant {
                                if let Some(nd) = next_def {
                                    existing.baseline_progress = get_current_activity_count(&nd.event_type, snap, char_id);
                                }
                                existing.is_dormant = false;
                            }
                        } else if let Some(nd) = next_def {
                            let mut next_ch = nd.to_character_challenge_with_end(st.selected_season_id, now_ft, season_end_ft);
                            next_ch.is_dormant = false;
                            next_ch.baseline_progress = get_current_activity_count(&nd.event_type, snap, char_id);
                            st.challenges.insert(next_id, next_ch);
                        }
                    }
                }
                let is_omega = snap.characters.get(&char_id).map(|c| c.clone_grade >= 2).unwrap_or(false);
                let eff_season_id = if st.selected_season_id > 0 {
                    st.selected_season_id
                } else {
                    let catalog = ops::load_fsd_seasons_catalog_clean(snap, &ctx.sde, now_ft);
                    catalog
                        .values()
                        .find(|c| c.end_time_ft > now_ft)
                        .or_else(|| catalog.values().next())
                        .map(|c| c.season_id)
                        .unwrap_or(1)
                };
                let mut enqueued_redeem = false;
                let delivered_rep = if !client_driven && r_tid > 0 && r_qty > 0 {
                    if let Some(loc_id) = docked_location {
                        let granted = crate::domain::items::grant_item_in_snap(
                            None,
                            snap,
                            None,
                            crate::domain::items::GrantItemRequest::explicit(
                                char_id,
                                loc_id,
                                eve_db::InventoryFlag::Hangar,
                                r_tid,
                                r_qty,
                            ),
                        )
                        .map_err(super::domain_err_to_rpc)?;
                        PyRep::Integer(granted.item.item_id)
                    } else {
                        let tok_id = crate::services::account_services::enqueue_redeem_token_in_snapshot(
                            snap,
                            uid,
                            r_tid,
                            r_qty,
                            format!("Seasonal challenge {ch_id} reward"),
                            None,
                            None,
                        );
                        enqueued_redeem = true;
                        PyRep::Integer(tok_id)
                    }
                } else {
                    PyRep::None
                };
                let rep = PyRep::keyval([
                    ("challengeID", PyRep::Integer(ch_id)), ("claimed", PyRep::Bool(true)),
                    ("seasonPoints", PyRep::Integer(pts)), ("rewardGranted", PyRep::Bool(true)),
                    ("rewardPoints", PyRep::Integer(reward_pts)), ("deliveredItemID", delivered_rep),
                ]);
                Ok((rep, eff_season_id, prev_pts, pts, is_omega, expired, new_balance_cents, enqueued_redeem, season_active))
            });
            match res {
                Ok((rep, season_id, prev_pts, pts, is_omega, expired, _new_balance_cents, enqueued_redeem, season_active)) => {
                    if !season_active {
                        clear_season_session_initialized(ctx, char_id);
                    } else if is_season_session_initialized(ctx, char_id, session.session_id) {
                        emit_expired_challenges(ctx, char_id, pts, &expired);
                    }
                    if enqueued_redeem {
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            OnRedeemingQueueUpdated {},
                        );
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            OnRedeemingTokensUpdated {},
                        );
                    }
                    ctx.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnChallengeRewardsGranted { challenge_id: ch_id },
                    );
                    ctx.emit_typed(
                        NotificationTarget::Character(char_id),
                        OnSeasonalPointsUpdated {
                            season_id,
                            new_points: pts,
                        },
                    );
                    // Emit OnSeasonalGoalCompleted and Omega reward tier notifications across 10-point goal milestones
                    let (prev_goal, new_goal) = (prev_pts / 10, pts / 10);
                    let reward_tids = ops::resolve_season_reward_type_ids(&ctx.sde, season_id);
                    for g_idx in prev_goal..new_goal {
                        let reward_tid = if reward_tids.is_empty() {
                            34
                        } else {
                            reward_tids[(g_idx as usize) % reward_tids.len()]
                        };
                        let goal_data = ops::build_seasonal_goal_dict(
                            g_idx,
                            (g_idx + 1) * 10,
                            reward_tid,
                            true,
                            false,
                        );
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            OnSeasonalGoalCompleted {
                                goal_index: g_idx,
                                goal_data,
                            },
                        );
                    }
                    if is_omega && new_goal > prev_goal {
                        let claimed_goals: Vec<i64> = (prev_goal..new_goal).collect();
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            OnSeasonOmegaRewardsClaimed {
                                claimed_goal_indexes: claimed_goals,
                            },
                        );
                    }
                    Some(Ok(rep))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("seasonManager", "get_loot_table_by_typeID") => {
            if let Err(e) = ServerContext::require_character(session) {
                return Some(Err(e));
            }
            let Some(type_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&tid| tid > 0 && ctx.sde.types.contains_key(&tid))
            else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidTypeId".into(),
                    message: "Invalid or unknown type ID".into(),
                    client_error: None,
                }));
            };
            let custom_loot: Option<Vec<(u32, i64, f64)>> = ctx.db.with_snapshot(|snap| {
                snap.seasons_and_campaigns
                    .season_loot_tables
                    .get(&type_id)
                    .cloned()
            });
            let entries = custom_loot.unwrap_or_else(|| {
                fsd_crate_loot_tables(&ctx.sde)
                    .get(&type_id)
                    .cloned()
                    .unwrap_or_default()
            });
            let list: Vec<PyRep> = entries
                .into_iter()
                .map(|(tid, qty, prob)| {
                    PyRep::keyval([
                        ("typeID", PyRep::Integer(tid as i64)),
                        ("quantity", PyRep::Integer(qty)),
                        ("probability", PyRep::Real(prob)),
                    ])
                })
                .collect();
            Some(Ok(PyRep::List(list)))
        }
        ("seasonManager", "get_character_progress_by_character_id") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let goal_filter = if let Some(raw_goal_id) = args.first().and_then(|a| a.as_i64()) {
                let Ok(goal_id) = u32::try_from(raw_goal_id) else {
                    return Some(Err(BridgeRpcError {
                        code: "InvalidGoalId".into(),
                        message: format!("goal_id {raw_goal_id} is out of valid u32 range"),
                        client_error: None,
                    }));
                };
                let milestones = crate::services::quasar_career_goals::default_career_milestones();
                let Some(resolved) = crate::domain::career_goals::resolve_career_goal_or_milestone(
                    &ctx.sde,
                    &ctx.quasar_gateway.progression.career_goals,
                    &milestones,
                    char_id,
                    goal_id,
                ) else {
                    return Some(Err(BridgeRpcError {
                        code: "ChallengeNotFound".into(),
                        message: format!("Goal or challenge {goal_id} not found"),
                        client_error: None,
                    }));
                };
                Some((
                    goal_id,
                    resolved
                        .career_points_progress
                        .map(|cp| (cp, resolved.required_progress)),
                ))
            } else {
                None
            };
            let res = with_season_state(ctx, char_id, |st, snap| {
                let now_ft = ctx.now_blueos_filetime_ticks();
                let season_active = inspect_season_activity(st, snap, &ctx.sde, now_ft).active_for_char;
                let (season_end_ft, max_active) = resolve_season_bounds(st, snap, &ctx.sde, now_ft);
                let defs = ops::load_localized_challenge_definitions(snap, &ctx.sde);
                let _ = ops::fill_and_normalize_character_challenges(st, &defs, snap, char_id, now_ft, season_end_ft, max_active);
                sync_character_challenges_with_defs(st, &defs, snap, char_id);
                let eff_season_id = if st.selected_season_id > 0 {
                    st.selected_season_id
                } else {
                    let catalog = ops::load_fsd_seasons_catalog_clean(snap, &ctx.sde, now_ft);
                    catalog
                        .values()
                        .find(|c| c.end_time_ft > now_ft)
                        .or_else(|| catalog.values().next())
                        .map(|c| c.season_id)
                        .unwrap_or(1)
                };
                let mut extra = Vec::new();
                if let Some((goal_id, milestone_cp)) = goal_filter {
                    let (prog, req_prog, from_cp) = if let Some((cp, req)) = milestone_cp {
                        (cp, req, true)
                    } else {
                        let req = ctx
                            .sde
                            .career_goals
                            .get(&goal_id)
                            .map(|g| g.target_progress.max(1))
                            .unwrap_or(1);
                        let cur = snap
                            .npe_progress
                            .get(&char_id)
                            .and_then(|n| n.career_goal_progress.get(&goal_id).copied())
                            .unwrap_or(0);
                        (cur, req, false)
                    };
                    extra.push(("goalID", PyRep::Integer(goal_id as i64)));
                    extra.push(("currentProgress", PyRep::Integer(prog as i64)));
                    extra.push(("requiredProgress", PyRep::Integer(req_prog as i64)));
                    extra.push(("verifiedFromCareerPoints", PyRep::Bool(from_cp)));
                }
                let kv = build_character_progress_keyval(
                    st,
                    snap,
                    &ctx.sde,
                    char_id,
                    eff_season_id,
                    None,
                    now_ft,
                    extra,
                );
                Ok((kv, season_active))
            });
            match res {
                Ok((rep, season_active)) => {
                    // The RPC reply already contains post-expiry challenges (stripped of expired IDs
                    // with replacements inserted). Emitting OnChallengeExpired(old_id, new_ch) here
                    // races V24 SeasonService._fetch_character_data / _ReplaceChallenge and logs
                    // "Replace challenge failed for challenge" because old_id is absent from the dict.
                    if season_active {
                        mark_season_session_initialized(ctx, char_id, session.session_id);
                    } else {
                        clear_season_session_initialized(ctx, char_id);
                    }
                    Some(Ok(rep))
                }
                Err(e) => Some(Err(e)),
            }
        }
        ("seasonManager", "claim_goal_reward") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let raw_goal_id = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
            let Ok(goal_id) = u32::try_from(raw_goal_id) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidGoalId".into(),
                    message: format!("goal_id {raw_goal_id} is out of valid u32 range"),
                    client_error: None,
                }));
            };
            let milestones = crate::services::quasar_career_goals::default_career_milestones();
            let Some(resolved) = crate::domain::career_goals::resolve_career_goal_or_milestone(
                &ctx.sde,
                &ctx.quasar_gateway.progression.career_goals,
                &milestones,
                char_id,
                goal_id,
            ) else {
                return Some(Err(BridgeRpcError {
                    code: "ChallengeNotFound".into(),
                    message: format!("Goal or challenge {goal_id} not found"),
                    client_error: None,
                }));
            };
            let target_prog = resolved.required_progress;
            let sp_reward = resolved.sp_reward;
            let cp_prog = resolved.career_points_progress;
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let cur_prog = cp_prog.unwrap_or_else(|| {
                    snap.npe_progress
                        .get(&char_id)
                        .and_then(|n| n.career_goal_progress.get(&goal_id).copied())
                        .unwrap_or(0)
                });
                crate::domain::career_goals::claim_career_goal_or_milestone_in_snap(
                    snap,
                    &ctx.quasar_gateway.progression.career_goals,
                    char_id,
                    goal_id,
                    cur_prog,
                    target_prog,
                    sp_reward,
                )
                .map_err(super::domain_err_to_rpc)
            });
            match res {
                Ok(new_free_sp) => Some(Ok(PyRep::keyval([
                    ("goalID", PyRep::Integer(goal_id as i64)),
                    ("spReward", PyRep::Real(sp_reward)),
                    ("freeSkillPoints", PyRep::Real(new_free_sp)),
                ]))),
                Err(e) => Some(Err(e)),
            }
        }
        ("seasonManager", "reload_fsd_data") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Err(e) = ServerContext::require_gm_role(session) {
                return Some(Err(e));
            }
            let res = with_season_state(ctx, char_id, |st, snap| {
                let now_ft = ctx.now_blueos_filetime_ticks();
                let mut defs = fsd_challenge_definitions(&ctx.sde).to_vec();
                for def in &mut defs {
                    ops::localize_challenge_def(def, &ctx.sde);
                }
                snap.seasons_and_campaigns.challenge_definitions = defs.clone();
                // Rebuild the FSD season catalog from scratch while keeping any operator
                // season_configuration override intact so active selections remain valid.
                let mut reload_snap = eve_db::WorldStateSnapshot::default();
                reload_snap.seasons_and_campaigns.season_configuration =
                    snap.seasons_and_campaigns.season_configuration.clone();
                let seasons = load_seasons_catalog(&reload_snap, &ctx.sde, now_ft);
                let cfg = seasons.get(&st.selected_season_id).or_else(|| seasons.values().next());
                let (_, default_end_ft) = ops::active_fsd_epoch_window_ft(now_ft);
                let season_end_ft = cfg.map(|c| c.end_time_ft).unwrap_or(default_end_ft);
                let max_active = snap
                    .seasons_and_campaigns
                    .season_configuration
                    .as_ref()
                    .map(|c| usize::try_from(c.max_active_challenges.max(1)).unwrap_or(4))
                    .or_else(|| cfg.map(|c| usize::try_from(c.max_active_challenges.max(1)).unwrap_or(4)))
                    .unwrap_or(4);
                snap.seasons_and_campaigns.seasons_catalog = seasons;
                let _ = ops::fill_and_normalize_character_challenges(st, &defs, snap, char_id, now_ft, season_end_ft, max_active);
                Ok(())
            });
            match res {
                Ok(()) => {
                    // V24 SeasonService.OnSeasonsFsdDataChanged clears client challenges and
                    // re-fetches via get_character_progress_by_character_id; clear all online
                    // initialized sessions before broadcasting to NotificationTarget::All.
                    clear_all_season_sessions_initialized(ctx);
                    let sent = ctx.emit_typed(NotificationTarget::All, OnSeasonsFsdDataChanged {});
                    if !sent.iter().any(|n| n.recipient_char_id == char_id) {
                        ctx.emit_typed(
                            NotificationTarget::Character(char_id),
                            OnSeasonsFsdDataChanged {},
                        );
                    }
                    Some(Ok(PyRep::Bool(true)))
                }
                Err(e) => Some(Err(e)),
            }
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "season_manager_tests.rs"]
mod season_manager_tests;
#[cfg(test)]
#[path = "season_manager_edges2_tests.rs"]
mod season_manager_edges2_tests;

