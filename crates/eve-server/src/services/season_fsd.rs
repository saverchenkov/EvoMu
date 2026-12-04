//! V24 FSD static data loaders for `seasonManager` (`challenges.fsdbinary`,
//! `challengeevents.fsdbinary`, `challengeconditions.fsdbinary`, `seasonselection.fsdbinary`,
//! `community_track_templates.fsdbinary`, `seasonalcampaignsloginrewards.fsdbinary`, `crates.fsdbinary`).
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

pub use crate::services::quasar_progression_extra::season_challenges::{
    default_seasonal_challenge_definitions, default_seasonal_challenge_definitions_with_sde,
    fsd_challenge_conditions, fsd_challenge_definitions, load_challenge_definitions,
    load_challenge_definitions_with_sde, next_downtime_filetime_ticks, SeasonalChallengeDefExt,
};
pub(crate) use crate::services::quasar_progression_extra::season_challenges::merge_season_config_override;
pub use eve_db::{SeasonConfig, SeasonalChallengeDef};

pub const SEASON_CONFIG_KEY: &str = "season_manager:season_configuration";
pub const SEASONS_CATALOG_KEY: &str = "season_manager:seasons";
pub const SEASON_LOOT_TABLES_KEY: &str = "season_manager:loot_tables";
pub const SEASONAL_CHALLENGES_CONFIG_KEY: &str = "season_manager:challenge_definitions";

/// Default catalog builder using FSD data (`eve_db::SeasonConfig` is the persisted record).

/// Builds the default season catalog from `res:/staticdata/seasonselection.fsdbinary`,
/// `res:/staticdata/community_track_templates.fsdbinary`, and
/// `res:/staticdata/seasonalcampaignsloginrewards.fsdbinary` using the server's `SdeRegistry`.
pub fn default_fsd_seasons(
    sde: &eve_sde::SdeRegistry,
    init_start_ft: i64,
) -> BTreeMap<i64, SeasonConfig> {
    let mut out = BTreeMap::new();
    let sel = sde
        .load_cfsd_nested("res:/staticdata/seasonselection.fsdbinary")
        .unwrap_or_default();
    let nav_path = sel
        .get("navigation_card_picture_path")
        .and_then(|v| v.as_str())
        .unwrap_or("res:/UI/Texture/classes/agency/navigationCards/CrimsonHarvest2026_Agency_Navicons_400x666.png")
        .to_string();
    let title_id = sel.get("seasonSelectionTitleID").and_then(|v| v.as_i64()).unwrap_or(583_333);
    let desc_id = sel.get("seasonSelectionDescriptionID").and_then(|v| v.as_i64()).unwrap_or(583_334);
    let hint_id = sel.get("seasonSelectionHintID").and_then(|v| v.as_i64()).unwrap_or(583_335);
    let large_title_id = sel
        .get("agencyLargeSeasonSelectionTitleID")
        .and_then(|v| v.as_i64())
        .unwrap_or(583_380);

    // Compute the 30-day season schedule epoch window covering `init_start_ft`
    // and default active-challenge cap 4.
    let (base_start_ft, base_end_ft) =
        crate::services::season_manager::ops::active_fsd_epoch_window_ft(init_start_ft);
    let max_ch = 4_i64;

    if let Ok(tracks) = sde.load_cfsd_nested("res:/staticdata/community_track_templates.fsdbinary") {
        for (id_str, val) in tracks {
            if let Ok(sid) = id_str.parse::<i64>() {
                let sname = val.get("name").and_then(|v| v.as_str()).unwrap_or("Crimson Harvest").to_string();
                let goal_pts = val.get("goal").and_then(|v| v.as_i64()).unwrap_or(100);
                out.insert(
                    sid,
                    SeasonConfig {
                        season_id: sid,
                        template_id: sid,
                        max_active_challenges: max_ch,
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
    }

    if let Ok(campaigns) = sde.load_cfsd_nested("res:/staticdata/seasonalcampaignsloginrewards.fsdbinary") {
        let mut camp_list: Vec<(i64, serde_json::Value)> = campaigns
            .into_iter()
            .filter_map(|(k, v)| k.parse::<i64>().ok().map(|id| (id, v)))
            .collect();
        camp_list.sort_by_key(|(id, _)| *id);
        for (idx, (cid, val)) in camp_list.into_iter().enumerate() {
            let cname_id = val.get("campaignName").and_then(|v| v.as_i64()).unwrap_or(title_id);
            let bg = val
                .get("windowHeaderBackground")
                .and_then(|v| v.as_str())
                .unwrap_or(nav_path.as_str())
                .to_string();
            // DERIVED: seasonalcampaignsloginrewards.fsdbinary has no point-track goal or plain-text name;
            // derive a 1,000-point cap and label from the campaign ID.
            let cfg = SeasonConfig {
                season_id: cid,
                template_id: cid,
                max_active_challenges: max_ch,
                max_season_points: 1_000,
                season_name: format!("Seasonal Campaign {cid}"),
                title_message_id: cname_id,
                description_message_id: desc_id,
                hint_message_id: hint_id,
                large_selection_title_id: large_title_id,
                navigation_card_picture_path: nav_path.clone(),
                background_no_logo: bg,
                start_time_ft: base_start_ft,
                end_time_ft: base_end_ft,
                multiple_season_running: true,
            };
            out.insert(cid, cfg.clone());
            // DERIVED: Map ordinal season IDs 2..=4 when not present in community_track_templates.
            let ordinal_sid = (idx as i64) + 2;
            if ordinal_sid <= 4 && !out.contains_key(&ordinal_sid) {
                let mut alias_cfg = cfg;
                alias_cfg.season_id = ordinal_sid;
                out.insert(ordinal_sid, alias_cfg);
            }
        }
    }
    let multi = out.len() > 1;
    for cfg in out.values_mut() {
        cfg.multiple_season_running = multi;
    }
    out
}

pub fn load_seasons_catalog(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    init_start_ft: i64,
) -> BTreeMap<i64, SeasonConfig> {
    let mut catalog = if !snap.seasons_and_campaigns.seasons_catalog.is_empty() {
        snap.seasons_and_campaigns.seasons_catalog.clone()
    } else {
        default_fsd_seasons(sde, init_start_ft)
    };
    if let Some(cfg) = &snap.seasons_and_campaigns.season_configuration {
        merge_season_config_override(&mut catalog, cfg, init_start_ft, true);
    }
    catalog
}

pub fn load_season_config(snap: &eve_db::WorldStateSnapshot) -> SeasonConfig {
    snap.seasons_and_campaigns
        .season_configuration
        .clone()
        .unwrap_or_default()
}

/// Evaluates `extra_data` from `seasonManager.process_client_event` against imported `challengeconditions`
/// and the challenge's `event_conditions` table.
pub fn matches_challenge_conditions(
    def: &SeasonalChallengeDef,
    extra_data: Option<&eve_proto::PyRep>,
    cond_catalog: &BTreeMap<String, u64>,
) -> bool {
    if def.event_conditions.values().all(Vec::is_empty) {
        return true;
    }
    let Some(ed) = extra_data else {
        return false;
    };
    for (cond_key, allowed_vals) in &def.event_conditions {
        if allowed_vals.is_empty() {
            continue;
        }
        if !cond_catalog.is_empty() && !cond_catalog.contains_key(cond_key) {
            return false;
        }
        let cond_id = cond_catalog.get(cond_key).copied().map(|id| id as i64);
        let val_opt = match ed {
            eve_proto::PyRep::Dict(entries) => entries
                .iter()
                .find(|(k, _)| {
                    k.as_str() == Some(cond_key.as_str())
                        || (cond_id.is_some() && k.as_i64() == cond_id)
                })
                .map(|(_, v)| v),
            eve_proto::PyRep::KeyVal(_) => ed.dict_get(cond_key),
            _ => None,
        };
        let Some(val) = val_opt else {
            return false;
        };
        let matched = if let Some(n) = val.as_i64() {
            allowed_vals.contains(&n)
        } else if let eve_proto::PyRep::List(items) | eve_proto::PyRep::Tuple(items) = val {
            items
                .iter()
                .filter_map(|x| x.as_i64())
                .any(|n| allowed_vals.contains(&n))
        } else {
            false
        };
        if !matched {
            return false;
        }
    }
    true
}

struct CachedFsdCrateLootTables(Arc<BTreeMap<u32, Vec<(u32, i64, f64)>>>);

/// Decodes authentic reward crate loot tables from `res:/staticdata/crates.fsdbinary`.
pub fn fsd_crate_loot_tables(
    sde: &eve_sde::SdeRegistry,
) -> Arc<BTreeMap<u32, Vec<(u32, i64, f64)>>> {
    sde.get_or_init_derived::<CachedFsdCrateLootTables>(|| {
        let mut map: BTreeMap<u32, Vec<(u32, i64, f64)>> = BTreeMap::new();
        if let Ok(cfsd) = sde.load_cfsd_nested("res:/staticdata/crates.fsdbinary") {
            for (_k, v) in cfsd {
                let Some(type_id) = v.get("typeID").and_then(|t| t.as_u64()).map(|t| t as u32) else {
                    continue;
                };
                let mut entries = Vec::new();
                if let Some(list) = v.get("fixedLootItems").and_then(|l| l.as_array()) {
                    for item_val in list {
                        if let Some(tid) = item_val.as_u64().map(|n| n as u32) {
                            if sde.types.contains_key(&tid) {
                                entries.push((tid, 1_i64, 1.0_f64));
                            }
                        }
                    }
                }
                if entries.is_empty() {
                    if let Some(fits) = v.get("fittings").and_then(|f| f.as_array()) {
                        if !fits.is_empty() {
                            if let Some(crate_type) = sde.types.get(&type_id) {
                                let name_lower = crate_type.name.to_lowercase();
                                if let Some(ship) = sde
                                    .types
                                    .values()
                                    .filter(|t| t.category_id == 6 && t.published && name_lower.contains(&t.name.to_lowercase()))
                                    .max_by_key(|t| t.name.len())
                                {
                                    entries.push((ship.type_id, 1_i64, 1.0_f64));
                                }
                            }
                        }
                    }
                }
                if !entries.is_empty() {
                    map.insert(type_id, entries);
                }
            }
        }
        CachedFsdCrateLootTables(Arc::new(map))
    })
    .0
    .clone()
}

#[cfg(test)] #[path = "season_fsd_tests.rs"] mod season_fsd_tests;

#[cfg(test)]
#[path = "season_fsd_edges_tests.rs"]
mod season_fsd_edges_tests;

