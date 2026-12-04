//! Helper state, SDE campaign resolution, enrollment isolation, and 120-minute logon
//! milestone persistence for `campaigns_and_milestones`.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};

use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

use crate::router::ServerContext;
use crate::services::campaigns_and_milestones::{get_sde_login_campaigns, SdeLoginCampaign};
use crate::services::cosmetics_ui_ops::{
    load_cosmetics_ui_state, SeasonalCampaignSchedule,
};

/// V24 `milestones/common/constants.pyj`: `MILESTONE_HUNDRED_AND_TWENTY_MINUTES_ID = 1`.
pub const MILESTONE_HUNDRED_AND_TWENTY_MINUTES_ID: i64 = 1;

/// V24 `milestones/common/constants.pyj`: `MILESTONE_REWARD_NUMBER_OF_MINUTES_GRACE_PERIOD = 119` minutes (7,140s).
pub const MILESTONE_REWARD_NUMBER_OF_MINUTES_GRACE_PERIOD_SECS: u64 = 119 * 60;

/// V24 `milestones/common/constants.pyj`: `MILESTONE_REWARD_NUMBER_OF_MINUTES = 120` minutes (7,200s).
pub const MILESTONE_REWARD_NUMBER_OF_MINUTES_SECS: u64 = 120 * 60;

/// V24 `milestones/common/constants.pyj`: `MILESTONE_HUNDRED_AND_TWENTY_MINUTES_REWARD_AMOUNT = 500000` ISK.
pub const MILESTONE_HUNDRED_AND_TWENTY_MINUTES_REWARD_ISK: i64 = 500_000;

/// Persistent per-character accumulated play-time tracking for login milestones.
pub use eve_db::{CharacterMilestoneState, ScheduledDailyCampaign};

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

pub use crate::services::serverops_cluster::{
    load_milestone_state, pause_milestone_playtime, pause_milestone_playtime_in_snap,
    record_milestone_logon, save_milestone_state,
};

/// Resolves the active daily login campaign for `char_id` from per-character enrollment,
/// scheduled campaign state in SQLite, or the V24 SDE catalog (`seasonalcampaignsloginrewards.fsdbinary`).
pub fn resolve_daily_campaign<'a>(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    now_unix: u64,
    campaigns: &'a BTreeMap<i64, SdeLoginCampaign>,
) -> Result<(i64, bool, &'a SdeLoginCampaign), BridgeRpcError> {
    if campaigns.is_empty() {
        return Err(err(
            "CampaignNotFound",
            "No login campaigns available in SDE seasonalcampaignsloginrewards",
        ));
    }

    let ext = load_cosmetics_ui_state(snap);
    let per_char_cid = snap
        .seasons_and_campaigns
        .login_campaign_enrollments
        .get(&char_id)
        .copied();

    let scheduled = snap
        .seasons_and_campaigns
        .daily_login_campaign_schedule
        .as_ref()
        .filter(|s| {
            now_unix >= s.start_unix && s.end_unix.map_or(true, |end| now_unix < end)
        });

    let campaign_id = if let Some(cid) = per_char_cid {
        cid
    } else if let Some(ref sched) = scheduled {
        sched.campaign_id
    } else if let Some(cid) = ext.active_login_campaign_id {
        cid
    } else {
        // Select the active evergreen daily login track from the SDE catalog (non-retro-claim 30+ day track).
        campaigns
            .iter()
            .filter(|(_, c)| c.track_length() >= 30 && !c.retro_claim)
            .max_by_key(|(&cid, c)| (c.track_length(), std::cmp::Reverse(cid)))
            .or_else(|| {
                campaigns
                    .iter()
                    .max_by_key(|(&cid, c)| (c.track_length(), std::cmp::Reverse(cid)))
            })
            .map(|(&cid, _)| cid)
            .ok_or_else(|| {
                err(
                    "CampaignNotFound",
                    "No eligible daily login campaign found in SDE seasonalcampaignsloginrewards",
                )
            })?
    };

    let campaign = campaigns.get(&campaign_id).ok_or_else(|| {
        err(
            "CampaignNotFound",
            format!("Login campaign {campaign_id} not found in SDE seasonalcampaignsloginrewards"),
        )
    })?;

    let is_rookie = scheduled
        .as_ref()
        .filter(|s| s.campaign_id == campaign_id)
        .and_then(|s| s.is_rookie)
        .unwrap_or_else(|| campaign.track_length() <= 14);

    Ok((campaign_id, is_rookie, campaign))
}

/// Enrolls only `session.character_id` into a specific SDE daily login campaign without mutating
/// global campaign schedules or other characters' state, and emits `OnCampaignEnrollmentChanged`
/// scoped to that character.
#[allow(dead_code)]
pub(crate) fn handle_login_campaign_enroll(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (_, char_id) = ServerContext::require_character(session)?;
    let campaign_id = args
        .first()
        .and_then(|v| v.as_i64())
        .ok_or_else(|| err("InvalidArgument", "enroll_in_campaign requires campaign_id integer"))?;

    let campaigns = get_sde_login_campaigns(&ctx.sde);
    if !campaigns.contains_key(&campaign_id) {
        return Err(err(
            "CampaignNotFound",
            format!("Login campaign {campaign_id} not found in SDE seasonalcampaignsloginrewards"),
        ));
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.seasons_and_campaigns
            .login_campaign_enrollments
            .insert(char_id, campaign_id);
    });

    crate::services::notify_emitters_character_services::emit_campaign_enrollment_changed(
        ctx, char_id,
    );

    Ok(PyRep::Bool(true))
}

/// Resolves active seasonal campaign schedule from persisted snapshot state.
pub fn active_seasonal_schedule_from_snapshot(
    snap: &eve_db::WorldStateSnapshot,
    ext: &crate::services::cosmetics_ui_ops::CosmeticsUiExtendedState,
    now_unix: u64,
) -> Option<SeasonalCampaignSchedule> {
    ext.active_seasonal_schedule
        .as_ref()
        .filter(|s| now_unix >= s.start_unix && now_unix < s.end_unix)
        .cloned()
        .or_else(|| {
            snap.seasons_and_campaigns
                .seasonal_login_schedule
                .as_ref()
                .filter(|s| now_unix >= s.start_unix && now_unix < s.end_unix)
                .map(|s| SeasonalCampaignSchedule {
                    campaign_id: s.campaign_id,
                    start_unix: s.start_unix,
                    end_unix: s.end_unix,
                    turnover_secs: s.turnover_secs,
                })
        })
}

struct CachedTypeNameIds(std::sync::Arc<HashMap<u32, u32>>);

fn cached_type_name_ids(sde: &eve_sde::SdeRegistry) -> std::sync::Arc<HashMap<u32, u32>> {
    sde.get_or_init_derived::<CachedTypeNameIds>(|| {
        let map = sde
            .load_raw_types_fsdbinary()
            .map(|(_, recs)| recs.into_iter().map(|(tid, r)| (tid, r.type_name_id)).collect())
            .unwrap_or_default();
        CachedTypeNameIds(std::sync::Arc::new(map))
    })
    .0
    .clone()
}

/// Resolves reward label message ID from `res:/staticdata/types.fsdbinary` (`type_name_id`),
/// falling back to the campaign's title message ID when the item type lacks a name ID.
pub fn resolve_reward_label_message_id(
    ctx: &ServerContext,
    type_id: u32,
    campaign: &SdeLoginCampaign,
) -> i64 {
    let type_name_ids = cached_type_name_ids(&ctx.sde);
    let msg_id = type_name_ids
        .get(&type_id)
        .copied()
        .filter(|&id| id > 0)
        .unwrap_or(campaign.campaign_name_id);
    i64::from(msg_id)
}

/// Resolves the character's reward delivery station/structure from active session docking or
/// persistent character docking (`None` when undocked in space so rewards enqueue in redeeming bay).
pub fn resolve_reward_station_id(
    sess_docked: Option<i64>,
    c: &eve_db::CharacterRecord,
) -> Option<i64> {
    sess_docked
        .filter(|&id| id > 0)
        .or_else(|| c.station_id.filter(|&id| id > 0))
        .or_else(|| c.structure_id.filter(|&id| id > 0))
}
