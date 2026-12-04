//! `quasar_season_challenges` — Pure DB/SDE Seasonal Challenge Projection (`Q-4`, `#1682`).
//!
//! Hosts the stateless snapshot/SDE seasonal challenge definitions, FSD localization/bounds
//! helpers, and Quasar projection (`get_character_challenges_for_quasar`) in the `quasar` layer
//! so both `quasar_progression_extra` and `season_manager` (`meta`) share a single canonical
//! implementation without upward `quasar -> meta` dependencies.

#![forbid(unsafe_code)]

use eve_db::{CharacterChallenge, CharacterSeasonState, SeasonConfig, SeasonalChallengeDef, WorldStateSnapshot};
use eve_sde::SdeRegistry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

pub(crate) const FILETIME_TICKS_PER_SEC: i64 = 10_000_000;
pub(crate) const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
pub(crate) const DEFAULT_SEASON_BASE_FT: i64 = 133_500_000_000_000_000;
pub(crate) const DEFAULT_SEASON_DURATION_FT: i64 = 30 * 86_400 * FILETIME_TICKS_PER_SEC;

struct CachedLocalizedChallengeTexts(Arc<HashMap<i64, (String, String, i64, i64)>>);

/// Cached map of `challenge_id -> (localized_title, localized_description, display_name_id, message_text_id)`
/// resolved directly from `challenges.fsdbinary` and `localization_fsd_en-us.pickle`.
fn fsd_localized_challenge_texts(
    sde: &SdeRegistry,
) -> Arc<HashMap<i64, (String, String, i64, i64)>> {
    sde.get_or_init_derived::<CachedLocalizedChallengeTexts>(|| {
        let mut out = HashMap::new();
        let msg_table = sde.load_all_localized_messages_en_us().unwrap_or_default();
        if let Ok(raw) = sde.challenges() {
            for (k, v) in raw {
                let Ok(cid) = k.parse::<i64>() else {
                    continue;
                };
                let disp_id = v.get("display_name_id").and_then(|n| n.as_i64()).unwrap_or(0);
                let msg_id = v.get("message_text_id").and_then(|n| n.as_i64()).unwrap_or(0);
                let title = u32::try_from(disp_id)
                    .ok()
                    .and_then(|id| msg_table.get(&id).cloned())
                    .unwrap_or_default();
                let desc = u32::try_from(msg_id)
                    .ok()
                    .and_then(|id| msg_table.get(&id).cloned())
                    .unwrap_or_default();
                out.insert(cid, (title, desc, disp_id, msg_id));
            }
        }
        CachedLocalizedChallengeTexts(Arc::new(out))
    })
    .0
    .clone()
}

/// Computes the next daily 11:00:00 UTC downtime in BlueOS FILETIME (100ns ticks since 1601-01-01).
pub fn next_downtime_filetime_ticks(now_ft: i64) -> i64 {
    const EPOCH_DIFF_SECS: i64 = 11_644_473_600;
    const TICKS_PER_SEC: i64 = 10_000_000;
    const DOWNTIME_UTC_SECS: i64 = 11 * 3_600;
    let now_unix = (now_ft / TICKS_PER_SEC) - EPOCH_DIFF_SECS;
    if now_unix <= 0 {
        return now_ft.saturating_add(86_400 * TICKS_PER_SEC);
    }
    let day_start = now_unix.div_euclid(86_400) * 86_400;
    let today_dt_ft = (day_start + DOWNTIME_UTC_SECS + EPOCH_DIFF_SECS) * TICKS_PER_SEC;
    if now_ft < today_dt_ft {
        today_dt_ft
    } else {
        today_dt_ft + 86_400 * TICKS_PER_SEC
    }
}

pub trait SeasonalChallengeDefExt {
    fn to_character_challenge_with_end(&self, season_id: i64, now_ft: i64, season_end_ft: i64) -> CharacterChallenge;
    fn to_character_challenge(&self, season_id: i64, now_ft: i64) -> CharacterChallenge;
}

impl SeasonalChallengeDefExt for SeasonalChallengeDef {
    fn to_character_challenge_with_end(&self, season_id: i64, now_ft: i64, season_end_ft: i64) -> CharacterChallenge {
        let expiration_date = if self.expiration_time_minutes > 0 {
            now_ft + self.expiration_time_minutes * 60 * 10_000_000
        } else if self.should_not_expire_at_downtime {
            if season_end_ft > now_ft {
                season_end_ft
            } else {
                now_ft + 30 * 86_400 * 10_000_000
            }
        } else {
            let dt_ft = next_downtime_filetime_ticks(now_ft);
            if season_end_ft > now_ft {
                dt_ft.min(season_end_ft)
            } else {
                dt_ft
            }
        };
        CharacterChallenge {
            challenge_id: self.challenge_id,
            season_id,
            title: self.title.clone(),
            description: self.description.clone(),
            points: self.points,
            progress: 0,
            max_progress: self.max_progress,
            completed: false,
            claimed: false,
            is_dormant: self.is_dormant,
            expiration_date,
            client_event_driven: self.client_event_driven,
            reward_type_id: self.reward_type_id,
            reward_quantity: self.reward_quantity,
            baseline_progress: 0,
        }
    }

    fn to_character_challenge(&self, season_id: i64, now_ft: i64) -> CharacterChallenge {
        self.to_character_challenge_with_end(season_id, now_ft, now_ft + 30 * 86_400 * 10_000_000)
    }
}

/// Merges an operator `season_configuration` override onto `catalog`.
///
/// When `cfg.season_id` is absent from `catalog` and `cfg.end_time_ft <= 0`, uses the active
/// FSD cadence window for `anchor_ft` instead of `SeasonConfig::default()`'s stale 2024 epoch.
pub(crate) fn merge_season_config_override(
    catalog: &mut BTreeMap<i64, SeasonConfig>,
    cfg: &SeasonConfig,
    anchor_ft: i64,
    alias_season_one: bool,
) {
    let mut merged = catalog.get(&cfg.season_id).cloned().unwrap_or_else(|| {
        let (default_start_ft, default_end_ft) =
            active_fsd_epoch_window_ft(anchor_ft);
        SeasonConfig {
            season_id: cfg.season_id,
            start_time_ft: if cfg.end_time_ft > 0 {
                cfg.start_time_ft
            } else {
                default_start_ft
            },
            end_time_ft: if cfg.end_time_ft > 0 {
                cfg.end_time_ft
            } else {
                default_end_ft
            },
            ..SeasonConfig::default()
        }
    });
    merged.season_id = cfg.season_id;
    merged.max_active_challenges = cfg.max_active_challenges;
    if cfg.max_season_points > 0 {
        merged.max_season_points = cfg.max_season_points;
    }
    if !cfg.season_name.is_empty() {
        merged.season_name = cfg.season_name.clone();
    }
    if cfg.end_time_ft > merged.end_time_ft {
        merged.start_time_ft = cfg.start_time_ft;
        merged.end_time_ft = cfg.end_time_ft;
    }
    if alias_season_one {
        catalog.insert(merged.season_id, merged.clone());
        catalog.insert(1, merged);
    } else {
        catalog.insert(merged.season_id, merged);
    }
}

fn json_bool_flag(v: Option<&serde_json::Value>) -> bool {
    v.and_then(|x| x.as_bool().or_else(|| x.as_i64().map(|n| n != 0)))
        .unwrap_or(false)
}

struct CachedFsdChallengeConditions(Arc<BTreeMap<String, u64>>);

/// Decodes all 33 V24 challenge condition keys and IDs from `res:/staticdata/challengeconditions.fsdbinary`.
pub fn fsd_challenge_conditions(sde: &eve_sde::SdeRegistry) -> Arc<BTreeMap<String, u64>> {
    sde.get_or_init_derived::<CachedFsdChallengeConditions>(|| {
        let mut map = BTreeMap::new();
        if let Ok(raw) = sde.challenge_conditions() {
            for (k, v) in raw {
                let id = v
                    .get("value")
                    .and_then(|n| n.as_u64())
                    .or_else(|| v.as_u64())
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                    .unwrap_or(0);
                map.insert(k, id);
            }
        }
        CachedFsdChallengeConditions(Arc::new(map))
    })
    .0
    .clone()
}

struct CachedFsdChallenges(Arc<Vec<SeasonalChallengeDef>>);

/// Decodes all 1,210 V24 seasonal challenges from `res:/staticdata/challenges.fsdbinary`.
pub fn fsd_challenge_definitions(sde: &eve_sde::SdeRegistry) -> Arc<Vec<SeasonalChallengeDef>> {
    sde.get_or_init_derived::<CachedFsdChallenges>(|| {
        let cond_catalog = fsd_challenge_conditions(sde);
        let Ok(raw) = sde.challenges() else {
            return CachedFsdChallenges(Arc::new(Vec::new()));
        };
        let mut parsed: Vec<(i64, serde_json::Value)> = raw
            .into_iter()
            .filter_map(|(k, v)| k.parse::<i64>().ok().map(|id| (id, v)))
            .collect();
        parsed.sort_by_key(|(id, _)| *id);
        let next_targets: HashSet<i64> = parsed
            .iter()
            .filter_map(|(_, v)| v.get("next_challenge").and_then(|n| n.as_i64()).filter(|&n| n > 0))
            .collect();
        let defs = parsed
            .into_iter()
            .map(|(cid, v)| {
                let event_type = v
                    .get("achievement_event_type")
                    .and_then(|s| s.as_str())
                    .unwrap_or("destroyHostileNPC")
                    .to_string();
                let category = v
                    .get("challenge_category")
                    .and_then(|s| s.as_str())
                    .unwrap_or("PvE");
                let disp_id = v.get("display_name_id").and_then(|n| n.as_i64()).unwrap_or(0);
                let msg_id = v.get("message_text_id").and_then(|n| n.as_i64()).unwrap_or(0);
                let points = v.get("points_awarded").and_then(|n| n.as_i64()).unwrap_or(0);
                let max_progress = v.get("max_progress").and_then(|n| n.as_i64()).unwrap_or(1).max(1);
                let exp_mins = v
                    .get("expiration_time_minutes")
                    .and_then(|n| n.as_i64())
                    .unwrap_or(0);
                let isk_awarded = v.get("isk_awarded").and_then(|n| n.as_i64()).unwrap_or(0);
                let next_challenge = v
                    .get("next_challenge")
                    .and_then(|n| n.as_i64())
                    .filter(|&n| n > 0);
                let active_start = json_bool_flag(v.get("should_be_active_on_season_start"));
                let no_expire_dt = json_bool_flag(v.get("should_not_expire_at_downtime"));
                let once_per_season = json_bool_flag(v.get("should_only_appear_once_per_season"));
                let mut event_conditions = BTreeMap::new();
                if let Some(conds) = v.get("event_conditions").and_then(|c| c.as_object()) {
                    for (ck, cv) in conds {
                        if !cond_catalog.is_empty() && !cond_catalog.contains_key(ck) {
                            continue;
                        }
                        if let Some(arr) = cv.as_array() {
                            let vals: Vec<i64> = arr.iter().filter_map(|x| x.as_i64()).collect();
                            if !vals.is_empty() {
                                event_conditions.insert(ck.clone(), vals);
                            }
                        }
                    }
                }
                let reward_type_id = v
                    .get("reward")
                    .and_then(|r| r.get("type_id"))
                    .and_then(|n| n.as_u64())
                    .unwrap_or(0) as u32;
                let reward_quantity = v
                    .get("reward")
                    .and_then(|r| r.get("amount"))
                    .and_then(|n| n.as_i64())
                    .unwrap_or(0) as i32;
                let client_event_driven = event_type.starts_with("client_");
                // DERIVED: V24 FSD has no explicit dormancy flag; derive dormancy from
                // `should_be_active_on_season_start == 0` or being a `next_challenge` target.
                let is_dormant = !active_start || next_targets.contains(&cid);
                // DERIVED: challenges.fsdbinary has no per-season binding or localized text table in FSD;
                // default season_id to 1 and format title from category, challenge ID, and message ID.
                SeasonalChallengeDef {
                    challenge_id: cid,
                    season_id: 1,
                    event_type,
                    title: format!("{category} #{cid} (msg:{disp_id})"),
                    description: format!("msg:{msg_id}"),
                    points,
                    max_progress,
                    client_event_driven,
                    reward_type_id,
                    reward_quantity,
                    is_dormant,
                    expiration_time_minutes: exp_mins,
                    isk_awarded,
                    next_challenge,
                    should_be_active_on_season_start: active_start,
                    should_not_expire_at_downtime: no_expire_dt,
                    should_only_appear_once_per_season: once_per_season,
                    event_conditions,
                }
            })
            .collect();
        CachedFsdChallenges(Arc::new(defs))
    })
    .0
    .clone()
}

struct CachedStarterSeasonalChallenges(Arc<Vec<SeasonalChallengeDef>>);

/// Returns the starter active challenges from `res:/staticdata/challenges.fsdbinary` for `sde`.
pub fn default_seasonal_challenge_definitions_with_sde(
    sde: &eve_sde::SdeRegistry,
) -> Arc<Vec<SeasonalChallengeDef>> {
    sde.get_or_init_derived::<CachedStarterSeasonalChallenges>(|| {
        let defs: Vec<SeasonalChallengeDef> = fsd_challenge_definitions(sde)
            .iter()
            .filter(|d| !d.is_dormant)
            .take(4)
            .cloned()
            .collect();
        CachedStarterSeasonalChallenges(Arc::new(defs))
    })
    .0
    .clone()
}

/// Returns the starter active challenges from `res:/staticdata/challenges.fsdbinary`.
pub fn default_seasonal_challenge_definitions() -> Vec<SeasonalChallengeDef> {
    if let Ok(sde) = crate::with_default_sde_db_path(|p| {
        eve_sde::SdeRegistry::open_progression_resources_only(p)
    }) {
        let defs = default_seasonal_challenge_definitions_with_sde(&sde);
        if !defs.is_empty() {
            return (*defs).clone();
        }
    }
    Vec::new()
}

pub fn load_challenge_definitions_with_sde(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
) -> Vec<SeasonalChallengeDef> {
    if !snap.seasons_and_campaigns.challenge_definitions.is_empty() {
        return snap.seasons_and_campaigns.challenge_definitions.clone();
    }
    let fsd = fsd_challenge_definitions(sde);
    if !fsd.is_empty() {
        return fsd.to_vec();
    }
    default_seasonal_challenge_definitions()
}

pub fn load_challenge_definitions(snap: &eve_db::WorldStateSnapshot) -> Vec<SeasonalChallengeDef> {
    if !snap.seasons_and_campaigns.challenge_definitions.is_empty() {
        return snap.seasons_and_campaigns.challenge_definitions.clone();
    }
    default_seasonal_challenge_definitions()
}

pub fn load_season_state_from_blobs(snap: &eve_db::WorldStateSnapshot, char_id: i64) -> CharacterSeasonState {
    snap.seasons_and_campaigns
        .season_states
        .get(&char_id)
        .cloned()
        .unwrap_or_default()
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

/// Apply authentic English localization strings from `localization_fsd_en-us.pickle` to a
/// `SeasonalChallengeDef`, replacing any unresolved `Category #id (msg:...)` placeholders.
pub fn localize_challenge_def(def: &mut SeasonalChallengeDef, sde: &SdeRegistry) {
    let loc_texts = fsd_localized_challenge_texts(sde);
    if let Some((loc_title, loc_desc, disp_id, msg_id)) = loc_texts.get(&def.challenge_id) {
        if !loc_title.is_empty()
            && (def.title.is_empty() || def.title.contains("(msg:"))
        {
            def.title = loc_title.clone();
        } else if (def.title.is_empty() || def.title.contains("(msg:")) && *disp_id > 0 {
            if let Some(t) = u32::try_from(*disp_id)
                .ok()
                .and_then(|id| sde.localized_message_en_us(id))
            {
                if !t.is_empty() {
                    def.title = t;
                }
            }
        }
        if !loc_desc.is_empty()
            && (def.description.is_empty() || def.description.starts_with("msg:"))
        {
            def.description = loc_desc.clone();
        } else if (def.description.is_empty() || def.description.starts_with("msg:")) && *msg_id > 0
        {
            if let Some(d) = u32::try_from(*msg_id)
                .ok()
                .and_then(|id| sde.localized_message_en_us(id))
            {
                if !d.is_empty() {
                    def.description = d;
                }
            }
        }
    }
}

/// Load challenge definitions for `snap`, enriching FSD challenges with localized titles/descriptions.
pub fn load_localized_challenge_definitions(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
) -> Vec<SeasonalChallengeDef> {
    if !snap.seasons_and_campaigns.challenge_definitions.is_empty() {
        let mut defs = snap.seasons_and_campaigns.challenge_definitions.clone();
        for def in &mut defs {
            localize_challenge_def(def, sde);
        }
        return defs;
    }
    let mut defs = fsd_challenge_definitions(sde).to_vec();
    for def in &mut defs {
        localize_challenge_def(def, sde);
    }
    defs
}

/// Compute the next EVE daily downtime (`11:00 UTC`) in Windows FILETIME ticks at or after `now_ft`.
pub fn next_downtime_filetime_ticks_ops(now_ft: i64) -> i64 {
    let now_unix = (now_ft / FILETIME_TICKS_PER_SEC).saturating_sub(EPOCH_DIFF_SECS).max(0);
    let dt_offset = 11 * 3_600_i64;
    let shifted = now_unix.saturating_sub(dt_offset);
    let next_day_unix = (shifted / 86_400 + 1) * 86_400 + dt_offset;
    (next_day_unix + EPOCH_DIFF_SECS) * FILETIME_TICKS_PER_SEC
}

/// Build an FSD season catalog from `seasonselection.fsdbinary`, `community_track_templates.fsdbinary`,
/// and `seasonalcampaignsloginrewards.fsdbinary` without inventing ordinal `2..=4` aliases.
pub fn load_fsd_seasons_catalog_clean(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    anchor_ft: i64,
) -> BTreeMap<i64, SeasonConfig> {
    if !snap.seasons_and_campaigns.seasons_catalog.is_empty() {
        let mut parsed = snap.seasons_and_campaigns.seasons_catalog.clone();
        if let Some(cfg) = &snap.seasons_and_campaigns.season_configuration {
            merge_season_config_override(&mut parsed, cfg, anchor_ft, false);
        }
        return parsed;
    }

    let sel = sde
        .load_cfsd_nested("res:/staticdata/seasonselection.fsdbinary")
        .unwrap_or_default();
    let nav_path = sel
        .get("navigation_card_picture_path")
        .or_else(|| sel.get("navigationCardPicturePath"))
        .and_then(|v| v.as_str())
        .unwrap_or("res:/UI/Texture/classes/seasons/agency/seasonSelectionCard.png")
        .to_string();
    let title_id = sel
        .get("seasonSelectionTitleID")
        .and_then(|v| v.as_i64())
        .unwrap_or(583_333);
    let desc_id = sel
        .get("seasonSelectionDescriptionID")
        .and_then(|v| v.as_i64())
        .unwrap_or(583_334);
    let hint_id = sel
        .get("seasonSelectionHintID")
        .and_then(|v| v.as_i64())
        .unwrap_or(583_335);
    let large_title_id = sel
        .get("agencyLargeSeasonSelectionTitleID")
        .and_then(|v| v.as_i64())
        .unwrap_or(583_380);

    let (base_start_ft, base_end_ft) = active_fsd_epoch_window_ft(anchor_ft);
    let default_max_ch = 4_i64;
    let mut out = BTreeMap::new();

    if let Ok(tracks) = sde.load_cfsd_nested("res:/staticdata/community_track_templates.fsdbinary") {
        let localized_title = u32::try_from(title_id)
            .ok()
            .and_then(|id| sde.localized_message_en_us(id));
        for (id_str, val) in tracks {
            let Ok(sid) = id_str.parse::<i64>() else {
                continue;
            };
            let sname = val
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| localized_title.clone())
                .unwrap_or_else(|| format!("Season {sid}"));
            let goal_pts = val.get("goal").and_then(|v| v.as_i64()).unwrap_or(100);
            out.insert(
                sid,
                SeasonConfig {
                    season_id: sid,
                    template_id: sid,
                    max_active_challenges: default_max_ch,
                    max_season_points: goal_pts,
                    season_name: sname,
                    title_message_id: title_id,
                    description_message_id: desc_id,
                    hint_message_id: hint_id,
                    large_selection_title_id: large_title_id,
                    navigation_card_picture_path: nav_path.clone(),
                    background_no_logo: nav_path.clone(),
                    start_time_ft: base_start_ft,
                    end_time_ft: base_end_ft,
                    multiple_season_running: false,
                },
            );
        }
    }

    if let Ok(campaigns) =
        sde.load_cfsd_nested("res:/staticdata/seasonalcampaignsloginrewards.fsdbinary")
    {
        for (k, val) in campaigns {
            let Ok(cid) = k.parse::<i64>() else {
                continue;
            };
            let cname_id = val
                .get("campaignName")
                .and_then(|v| v.as_i64())
                .unwrap_or(title_id);
            let loc_name = u32::try_from(cname_id)
                .ok()
                .and_then(|id| sde.localized_message_en_us(id))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Seasonal Campaign {cid}"));
            let bg = val
                .get("windowHeaderBackground")
                .and_then(|v| v.as_str())
                .unwrap_or(nav_path.as_str())
                .to_string();
            out.insert(
                cid,
                SeasonConfig {
                    season_id: cid,
                    template_id: cid,
                    max_active_challenges: default_max_ch,
                    max_season_points: 1_000,
                    season_name: loc_name,
                    title_message_id: cname_id,
                    description_message_id: desc_id,
                    hint_message_id: hint_id,
                    large_selection_title_id: large_title_id,
                    navigation_card_picture_path: nav_path.clone(),
                    background_no_logo: bg,
                    start_time_ft: base_start_ft,
                    end_time_ft: base_end_ft,
                    multiple_season_running: true,
                },
            );
        }
    }

    if let Some(cfg) = &snap.seasons_and_campaigns.season_configuration {
        merge_season_config_override(&mut out, cfg, anchor_ft, false);
    }
    let multi = out.len() > 1;
    for cfg in out.values_mut() {
        cfg.multiple_season_running = multi;
    }
    out
}

/// Deterministic FSD season cadence epoch window `(start_ft, end_ft)` covering `now_ft`.
pub fn active_fsd_epoch_window_ft(now_ft: i64) -> (i64, i64) {
    let idx = (now_ft - DEFAULT_SEASON_BASE_FT).div_euclid(DEFAULT_SEASON_DURATION_FT);
    let start_ft = DEFAULT_SEASON_BASE_FT + idx * DEFAULT_SEASON_DURATION_FT;
    let end_ft = start_ft + DEFAULT_SEASON_DURATION_FT;
    (start_ft, end_ft)
}

/// Resolve active `(season_end_ft, max_active_challenges)` from a preloaded FSD/snapshot catalog
/// so per-tick sweeps avoid rebuilding the catalog for every online character.
pub fn resolve_season_bounds_from_catalog(
    st: &CharacterSeasonState,
    snap: &WorldStateSnapshot,
    catalog: &BTreeMap<i64, SeasonConfig>,
    now_ft: i64,
) -> (i64, usize) {
    let max_override = snap
        .seasons_and_campaigns
        .season_configuration
        .as_ref()
        .map(|cfg| cfg.max_active_challenges.max(1));
    let cfg = catalog
        .get(&st.selected_season_id)
        .or_else(|| catalog.values().find(|c| c.end_time_ft > now_ft))
        .or_else(|| catalog.values().next());
    let (_, default_end_ft) = active_fsd_epoch_window_ft(now_ft);
    let end_ft = cfg
        .map(|c| c.end_time_ft)
        .filter(|&ft| ft > now_ft)
        .unwrap_or(default_end_ft);
    let max_ch = max_override
        .or_else(|| cfg.map(|c| c.max_active_challenges.max(1)))
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(4);
    (end_ft, max_ch)
}

/// Resolve active `(season_end_ft, max_active_challenges)` for challenge generation and progress tracking.
pub fn resolve_season_bounds_clean(
    st: &CharacterSeasonState,
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    now_ft: i64,
) -> (i64, usize) {
    let catalog = load_fsd_seasons_catalog_clean(snap, sde, now_ft);
    resolve_season_bounds_from_catalog(st, snap, &catalog, now_ft)
}

/// Compute effective expiration FILETIME for a challenge based on its FSD `expiration_time_minutes`,
/// `should_not_expire_at_downtime`, and active season `season_end_ft`.
pub fn compute_challenge_expiration_ft(
    def: &SeasonalChallengeDef,
    now_ft: i64,
    season_end_ft: i64,
) -> i64 {
    if def.expiration_time_minutes > 0 {
        let dur_ft = def.expiration_time_minutes * 60 * FILETIME_TICKS_PER_SEC;
        let exp = now_ft.saturating_add(dur_ft);
        if season_end_ft > now_ft {
            return exp.min(season_end_ft);
        }
        return exp;
    }
    if !def.should_not_expire_at_downtime {
        let dt_ft = next_downtime_filetime_ticks_ops(now_ft);
        if season_end_ft > now_ft {
            return dt_ft.min(season_end_ft);
        }
        return dt_ft;
    }
    if season_end_ft > now_ft {
        season_end_ft
    } else {
        now_ft.saturating_add(86_400 * FILETIME_TICKS_PER_SEC)
    }
}

/// Fill character challenges up to `max_active` and normalize expiration dates & localized metadata.
pub fn fill_and_normalize_character_challenges(
    st: &mut CharacterSeasonState,
    defs: &[SeasonalChallengeDef],
    snap: &WorldStateSnapshot,
    char_id: i64,
    now_ft: i64,
    season_end_ft: i64,
    max_active: usize,
) -> Vec<(i64, CharacterChallenge)> {
    let mut expired = ensure_character_challenges_with_limit(
        st,
        defs,
        snap,
        char_id,
        now_ft,
        season_end_ft,
        max_active,
    );
    let def_map: HashMap<i64, &SeasonalChallengeDef> =
        defs.iter().map(|d| (d.challenge_id, d)).collect();
    for ch in st.challenges.values_mut() {
        if let Some(def) = def_map.get(&ch.challenge_id) {
            if !def.title.is_empty() && (ch.title.is_empty() || ch.title.contains("(msg:")) {
                ch.title = def.title.clone();
            }
            if !def.description.is_empty()
                && (ch.description.is_empty() || ch.description.starts_with("msg:"))
            {
                ch.description = def.description.clone();
            }
            if ch.points == 0 && def.points > 0 {
                ch.points = def.points;
            }
            if ch.expiration_date <= 0 {
                ch.expiration_date = compute_challenge_expiration_ft(def, now_ft, season_end_ft);
            }
        }
    }
    for (_, new_ch) in &mut expired {
        if let Some(def) = def_map.get(&new_ch.challenge_id) {
            new_ch.expiration_date = compute_challenge_expiration_ft(def, now_ft, season_end_ft);
            if let Some(live) = st.challenges.get_mut(&new_ch.challenge_id) {
                live.expiration_date = new_ch.expiration_date;
            }
        }
    }
    expired
}

pub fn get_character_challenges_for_quasar(
    snap: &eve_db::WorldStateSnapshot,
    sde: Option<&eve_sde::SdeRegistry>,
    now_ft: i64,
    char_id: i64,
) -> Vec<CharacterChallenge> {
    let mut state = load_season_state_from_blobs(snap, char_id);
    let defs = match sde {
        Some(s) => load_localized_challenge_definitions(snap, s),
        None => load_challenge_definitions(snap),
    };
    let (_, default_end_ft) = active_fsd_epoch_window_ft(now_ft);
    let (season_end_ft, max_active) = match sde {
        Some(s) => resolve_season_bounds_clean(&state, snap, s, now_ft),
        None => (default_end_ft, 4),
    };
    let _ = fill_and_normalize_character_challenges(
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
