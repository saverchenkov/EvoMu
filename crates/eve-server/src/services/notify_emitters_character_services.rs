//! `notify_emitters_character_services` — Server-side V24 notification emitters for Character Services
//! (Social, GM/Cluster, Agents, Industry, Seasons/Campaigns, Cosmetics/FastCheckout, Skills, ESI).

#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    OnAchievementsReset, OnAirNpeStateChanged, OnAllowWarUpdated, OnAlphaInjectionAvailable,
    OnCCPNotification, OnCampaignEnrollmentChanged, OnChallengeExpired,
    OnCharacterPermanentlyBanned, OnCharacterTemporarilyBanned, OnCharacterUnbanned,
    OnClusterShutdownCancelled, OnClusterShutdownInitiated, OnCommunityFittingsUpdated,
    OnContextualOfferPurchased, OnCrateLootSpawned, OnCrimewatchEngagementEnded,
    OnDatacoreBought, OnDestinationChange, OnEpicJournalChange, OnFacilitiesUpdated,
    OnFastCheckoutEnabledChanged, OnFleetLootEvent, OnFleetRespawnPointsUpdate,
    OnGlobalConfigUpdated, OnIncomingAgentMessage, OnIncomingTransmission, OnIndustryMaterials,
    OnInvalidateCacheForLocations, OnLocationAttributeChange, OnLoginMilestoneAchieved,
    OnLogonSkillsTrained, OnMilestoneTimerStarted, OnModuleAttributeChange,
};
use crate::router::slash_registry::{
    unknown_slash_error, SlashBoxFuture, SlashInvocation,
};
#[cfg(test)]
use crate::router::slash_registry::parse_slash_invocation;
use crate::router::{NotificationTarget, ServerContext};
use eve_db::{UserFastCheckoutState, WorldRepository, WorldStateSnapshot};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ItemQty, PyRep};
use eve_sde::classification::is_solar_system_id;
use eve_sde::TypeId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// World-sim runtime hook ports inverted from `pve` (`pve_content_providers`) into
/// `foundation` (`notify_emitters_character_services`) via [`register_character_services_world_sim_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct CharacterServicesWorldSimHooks {
    pub add_victory_points: fn(&ServerContext, u32, i64) -> (i64, f64),
    pub clear_upwell_timers_in_snap: fn(&mut WorldStateSnapshot, &[i64], u64),
    pub sync_all_structures: fn(&ServerContext),
    pub gm_set_structure_state:
        fn(&ServerContext, i64, i64) -> Result<(String, String), BridgeRpcError>,
    pub emit_crimewatch_timer_notifications: fn(&ServerContext, i64, u64),
}

/// Registers world-sim character/slash runtime hooks onto `sde` during `ServerContext` initialization.
pub fn register_character_services_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
    hooks: CharacterServicesWorldSimHooks,
) {
    sde.set_runtime_hook(hooks);
}

fn try_character_services_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<Arc<CharacterServicesWorldSimHooks>> {
    sde.get_runtime_hook::<CharacterServicesWorldSimHooks>()
}

fn require_character_services_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Result<Arc<CharacterServicesWorldSimHooks>, BridgeRpcError> {
    try_character_services_world_sim_hooks(sde).ok_or_else(|| {
        eve_proto::RpcFault::internal(
            eve_proto::InternalFaultKind::InvariantViolation,
            "character_services world-sim hooks are not registered",
        )
        .into_bridge_rpc_error()
    })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct IndustryJobCostMeta {
    pub eiv_isk: f64,
    pub system_cost_index: f64,
    pub structure_cost_modifier: f64,
    pub base_job_cost_isk: f64,
    pub facility_tax_rate: f64,
    pub facility_tax_isk: f64,
    pub scc_surcharge_isk: f64,
    #[serde(default)]
    pub alpha_clone_tax_isk: f64,
    pub total_cost_isk: f64,
    #[serde(default)]
    pub decryptor_type_id: Option<TypeId>,
    #[serde(default)]
    pub product_type_id: TypeId,
    #[serde(default)]
    pub invented_runs: i32,
    #[serde(default)]
    pub invented_me: f64,
    #[serde(default)]
    pub invented_te: f64,
    #[serde(default)]
    pub inv_prob: f64,
    #[serde(default)]
    pub use_corp: bool,
    #[serde(default)]
    pub owner_id: i64,
    #[serde(default)]
    pub paused_at_unix: Option<u64>,
    #[serde(default)]
    pub blueprint_original_flag: Option<eve_db::InventoryFlag>,
    /// Consumed BOM quantities recorded in `i64` so multi-run jobs above `i32::MAX` never truncate.
    #[serde(default)]
    pub consumed_materials: Vec<(TypeId, i64)>,
    #[serde(default)]
    pub blueprint_location_id: i64,
    #[serde(default)]
    pub output_location_id: i64,
    #[serde(default)]
    pub location_id: i64,
    #[serde(default)]
    pub output_flag: Option<eve_db::InventoryFlag>,
    #[serde(default)]
    pub ready_before_offline: bool,
    #[serde(default)]
    pub completed_unix: Option<u64>,
    #[serde(default)]
    pub completed_character_id: Option<i64>,
}

pub fn job_cost_note_id(job_id: i64) -> i64 {
    -(2_000_000_000_000_i64.saturating_add(job_id.abs()))
}

pub fn save_job_cost_meta(
    snap: &mut WorldStateSnapshot,
    job_id: i64,
    meta: &IndustryJobCostMeta,
) {
    let nid = job_cost_note_id(job_id);
    if let Ok(js) = serde_json::to_string(meta) {
        snap.owner_notes.insert(
            nid,
            eve_db::OwnerNoteRecord {
                note_id: nid,
                character_id: -3,
                item_id: job_id,
                label: format!("ind_job_cost:{job_id}"),
                note: js,
                timestamp_unix: 0,
            },
        );
    }
}

pub fn load_job_cost_meta(
    snap: &WorldStateSnapshot,
    job_id: i64,
) -> Option<IndustryJobCostMeta> {
    let nid = job_cost_note_id(job_id);
    snap.owner_notes
        .get(&nid)
        .and_then(|n| serde_json::from_str::<IndustryJobCostMeta>(&n.note).ok())
}

/// Returns `true` when `char_id` is an active member of player corporation `target_corp_id`
/// in `snap` and holds CEO status or any role bit in `required_roles` from authoritative DB state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn has_corp_monitor_access_in_snap(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    session: Option<&SessionState>,
    char_id: i64,
    target_corp_id: i64,
    location_id: Option<i64>,
    required_roles: u64,
    now_unix: u64,
) -> bool {
    let _ = session;
    if eve_db::is_npc_corporation(&ctx.sde, target_corp_id) {
        return false;
    }
    let char_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .filter(|&id| id > 0)
        .unwrap_or(0);
    if char_corp != target_corp_id {
        return false;
    }
    let Some(corp) = snap.corporations.get(&target_corp_id) else {
        return false;
    };
    if eve_db::corp_actor::is_excluded_corp_member(corp, char_id) {
        return false;
    }
    let (is_ceo, caller_roles) =
        snap.effective_corp_roles_at_db(target_corp_id, char_id, location_id, now_unix);
    is_ceo || (caller_roles & required_roles) != 0
}

fn resolve_industry_facility_solar_system(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    facility_id: i64,
) -> Option<u32> {
    if let Some(st) = snap.structures.get(&facility_id) {
        if st.state == "Destroyed" {
            return None;
        }
        return Some(st.solar_system_id);
    }
    if let Some(it) = snap.items.get(&facility_id) {
        if matches!(
            it.type_id,
            35825 | 35826 | 35827 | 35835 | 35836 | 47512..=47516
        ) {
            let sys_id = if is_solar_system_id(&ctx.sde, it.location_id) {
                it.location_id as u32
            } else {
                snap.structures
                    .get(&facility_id)
                    .or_else(|| snap.structures.get(&it.location_id))
                    .map(|s| s.solar_system_id)
                    .or_else(|| ctx.sde.location_solar_system(it.location_id))
                    .or_else(|| snap.characters.get(&it.owner_id).map(|c| c.solar_system_id))
                    .or_else(|| {
                        snap.characters
                            .characters_by_corporation(it.owner_id)
                            .next()
                            .map(|c| c.solar_system_id)
                    })
                    .or_else(|| snap.characters.range(..).next().map(|(_, c)| c.solar_system_id))
                    .unwrap_or(0)
            };
            return Some(sys_id);
        }
    }
    if let Some(station) = ctx.sde.stations.get(&facility_id) {
        return Some(station.solar_system_id);
    }
    for sys in ctx.sde.solar_systems.values() {
        if sys.stations.iter().any(|s| s.station_id == facility_id) {
            return Some(sys.solar_system_id);
        }
    }
    None
}

pub(crate) fn emit_industry_job(
    ctx: &ServerContext,
    char_id: i64,
    owner_id: i64,
    job_id: i64,
    bp_iid: i64,
    status: i64,
    runs: i64,
) {
    let eff_owner = if owner_id > 0 { owner_id } else { char_id };
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnIndustryJob {
            job_id,
            owner_id: eff_owner,
            blueprint_id: bp_iid,
            installer_id: char_id,
            status,
            successful_runs: runs,
        },
    );
    if status == 1 {
        let fac_sys = ctx.db.with_snapshot(|snap| {
            snap.industry_jobs
                .get(&job_id)
                .and_then(|j| resolve_industry_facility_solar_system(ctx, snap, j.facility_id))
        });
        if let Some(sys_id) = fac_sys {
            crate::services::notify_emitters_tournaments_anomalies::emit_system_activity_updated(
                ctx, sys_id,
            );
        }
    }
}

pub fn load_mutes_from_db(db: &WorldRepository) -> HashMap<u32, (u64, String)> {
    db.with_snapshot(|snap| {
        snap.quasar_state_blobs
            .get("quasar_chat_mutes")
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default()
    })
}

pub fn save_mutes_to_db_unlocked(db: &WorldRepository, mutes: &HashMap<u32, (u64, String)>) {
    if mutes.is_empty() {
        let has_key =
            db.with_snapshot(|snap| snap.quasar_state_blobs.contains_key("quasar_chat_mutes"));
        if has_key {
            let _ = db.try_with_mut_snapshot(|snap| {
                snap.quasar_state_blobs.remove("quasar_chat_mutes");
                Ok::<(), String>(())
            });
        }
        return;
    }
    if let Ok(json) = serde_json::to_string(mutes) {
        let already = db.with_snapshot(|snap| {
            snap.quasar_state_blobs
                .get("quasar_chat_mutes")
                .is_some_and(|s| s == &json)
        });
        if !already {
            let _ = db.try_with_mut_snapshot(|snap| {
                snap.quasar_state_blobs
                    .insert("quasar_chat_mutes".into(), json);
                Ok::<(), String>(())
            });
        }
    }
}

pub fn get_user_fast_checkout_state(ctx: &ServerContext, user_id: u64) -> UserFastCheckoutState {
    ctx.db.with_snapshot(|snap| {
        snap.seasons_and_campaigns
            .fast_checkout_states
            .get(&user_id)
            .cloned()
            .unwrap_or_default()
    })
}

pub fn save_user_fast_checkout_state(
    ctx: &ServerContext,
    user_id: u64,
    state: &UserFastCheckoutState,
) {
    ctx.db.with_mut_snapshot(|snap| {
        snap.seasons_and_campaigns
            .fast_checkout_states
            .insert(user_id, state.clone());
    });
}

pub fn set_user_fast_checkout_enabled(ctx: &ServerContext, user_id: u64, enabled: bool) {
    ctx.db.with_mut_snapshot(|snap| {
        let st = snap
            .seasons_and_campaigns
            .fast_checkout_states
            .entry(user_id)
            .or_default();
        st.enabled = enabled;
    });
}

/// Default daily login campaign ID from `res:/staticdata/seasonalcampaignsloginrewards.fsdbinary`
/// (campaign `2261`: Capsuleer Day XXI, 30-day track with Alpha and Omega item rewards).
pub const DEFAULT_LOGIN_CAMPAIGN_ID: i64 = 2261;

/// Default daily reward turnover time in seconds past 00:00:00 UTC (11:00:00 EVE downtime).
pub const DEFAULT_SEASONAL_TURNOVER_SECS: u32 = 11 * 3_600;

/// Formats daily reward turnover seconds-from-midnight as `%H:%M:%S` per V24 `loginrewards/common/const.pyj` (`TIME_STRING_FORMAT`).
pub fn format_turnover_hms(turnover_secs: u32) -> String {
    let s = turnover_secs % 86_400;
    format!("{:02}:{:02}:{:02}", s / 3_600, (s % 3_600) / 60, s % 60)
}

/// Parses a `%H:%M:%S` daily turnover string into seconds past 00:00:00 UTC.
pub fn parse_turnover_hms(hms: &str) -> Option<u32> {
    let parts: Vec<&str> = hms.trim().split(':').collect();
    if parts.len() != 3 {
        return None;
    }
    let hh: u32 = parts[0].parse().ok()?;
    let mm: u32 = parts[1].parse().ok()?;
    let ss: u32 = parts[2].parse().ok()?;
    if hh >= 24 || mm >= 60 || ss >= 60 {
        return None;
    }
    Some(hh * 3_600 + mm * 60 + ss)
}

/// Reward entry decoded from `res:/staticdata/seasonalcampaignsloginrewards.fsdbinary`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdeLoginRewardEntry {
    pub type_id: u32,
    pub quantity: u32,
    pub tier: u32,
    pub blueprint_runs: Option<u32>,
    pub blueprint_material_level: Option<u32>,
    pub blueprint_productivity_level: Option<u32>,
    pub redeemed_expiry_days: Option<u32>,
    pub is_auto_injected_booster_or_skin: bool,
    pub overlay_texture_path: Option<String>,
}

/// Campaign definition decoded from `res:/staticdata/seasonalcampaignsloginrewards.fsdbinary`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdeLoginCampaign {
    pub campaign_id: i64,
    pub campaign_name_id: u32,
    pub auto_claim: bool,
    pub retro_claim: bool,
    pub window_header_background: Option<String>,
    pub alpha_rewards: BTreeMap<u32, SdeLoginRewardEntry>,
    pub omega_rewards: BTreeMap<u32, SdeLoginRewardEntry>,
}

impl SdeLoginCampaign {
    /// Total reward track length derived from the SDE campaign's reward tables.
    pub fn track_length(&self) -> i64 {
        self.alpha_rewards.len().max(self.omega_rewards.len()) as i64
    }
}

struct CachedSdeLoginCampaigns(Arc<BTreeMap<i64, SdeLoginCampaign>>);

fn parse_reward_map(val: Option<&serde_json::Value>) -> BTreeMap<u32, SdeLoginRewardEntry> {
    let mut out = BTreeMap::new();
    let Some(obj) = val.and_then(|v| v.as_object()) else {
        return out;
    };
    for (day_str, r) in obj {
        let Ok(day_idx) = day_str.parse::<u32>() else {
            continue;
        };
        let Some(type_id) = r.get("typeID").and_then(|v| v.as_u64()).map(|v| v as u32) else {
            continue;
        };
        let quantity = r
            .get("quantity")
            .and_then(|v| v.as_u64())
            .and_then(|v| {
                ItemQty::try_from_u64(v)
                    .and_then(ItemQty::try_into_stack_i32)
                    .ok()
            })
            .and_then(|q| u32::try_from(q).ok())
            .unwrap_or(1);
        let tier = r
            .get("tier")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
            .unwrap_or(0);
        out.insert(
            day_idx,
            SdeLoginRewardEntry {
                type_id,
                quantity,
                tier,
                blueprint_runs: r
                    .get("blueprintRuns")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| u32::try_from(v).ok()),
                blueprint_material_level: r
                    .get("blueprintMaterialLevel")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32),
                blueprint_productivity_level: r
                    .get("blueprintProductivityLevel")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32),
                redeemed_expiry_days: r
                    .get("redeemedExpiryDays")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32),
                is_auto_injected_booster_or_skin: r
                    .get("isAutoInjectedBoosterOrSkin")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
                    != 0,
                overlay_texture_path: r
                    .get("overlayTexturePath")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            },
        );
    }
    out
}

pub fn get_sde_login_campaigns(sde: &eve_sde::SdeRegistry) -> Arc<BTreeMap<i64, SdeLoginCampaign>> {
    sde.get_or_init_derived::<CachedSdeLoginCampaigns>(|| {
        let mut map = BTreeMap::new();
        if let Ok(raw) = sde.load_cfsd_nested("res:/staticdata/seasonalcampaignsloginrewards.fsdbinary") {
            for (cid_str, val) in raw {
                let Ok(campaign_id) = cid_str.parse::<i64>() else {
                    continue;
                };
                let campaign_name_id = val
                    .get("campaignName")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32)
                    .unwrap_or(0);
                let auto_claim = val.get("autoClaim").and_then(|v| v.as_u64()).unwrap_or(0) != 0;
                let retro_claim = val.get("retroClaim").and_then(|v| v.as_u64()).unwrap_or(0) != 0;
                let window_header_background = val
                    .get("windowHeaderBackground")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let alpha_rewards = parse_reward_map(val.get("alphaRewards"));
                let omega_rewards = parse_reward_map(val.get("omegaRewards"));
                map.insert(
                    campaign_id,
                    SdeLoginCampaign {
                        campaign_id,
                        campaign_name_id,
                        auto_claim,
                        retro_claim,
                        window_header_background,
                        alpha_rewards,
                        omega_rewards,
                    },
                );
            }
        }
        CachedSdeLoginCampaigns(Arc::new(map))
    })
    .0
    .clone()
}

pub(crate) const COSMETICS_UI_STATE_KEY: i64 = -7_700_002;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkinLicenseEntry {
    pub skin_id: u32,
    pub license_type_id: u32,
    pub activated_at_unix: u64,
    /// `None` = permanent licence.
    pub expires_at_unix: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredLinkRecord {
    pub owner_char_id: i64,
    pub name: String,
    /// Opaque client payload, stored verbatim and returned unchanged.
    pub data: PyRep,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub setting_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeasonalCampaignSchedule {
    pub campaign_id: i64,
    pub start_unix: u64,
    pub end_unix: u64,
    #[serde(default)]
    pub turnover_secs: u32,
}

mod claimed_days_by_char_campaign_serde {
    use super::*;
    use serde::ser::SerializeMap;

    pub fn serialize<S: serde::Serializer>(
        map: &HashMap<(i64, i64), Vec<u64>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_map(Some(map.len()))?;
        for (&(char_id, campaign_id), days) in map {
            s.serialize_entry(&format!("{char_id}:{campaign_id}"), days)?;
        }
        s.end()
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<HashMap<(i64, i64), Vec<u64>>, D::Error> {
        let raw = HashMap::<String, Vec<u64>>::deserialize(deserializer)?;
        let mut out = HashMap::with_capacity(raw.len());
        for (k, days) in raw {
            if let Some((c_str, camp_str)) = k.split_once(':') {
                if let (Ok(char_id), Ok(campaign_id)) = (c_str.parse::<i64>(), camp_str.parse::<i64>()) {
                    out.insert((char_id, campaign_id), days);
                }
            } else if let Ok(char_id) = k.parse::<i64>() {
                out.insert((char_id, DEFAULT_LOGIN_CAMPAIGN_ID), days);
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CosmeticsUiExtendedState {
    pub skin_license_entries: HashMap<i64, Vec<SkinLicenseEntry>>,
    pub next_link_id: i64,
    pub overview_presets: HashMap<i64, StoredLinkRecord>,
    pub shared_settings: HashMap<i64, StoredLinkRecord>,
    pub achievements_by_char: HashMap<i64, Vec<i64>>,
    pub achievement_counters_by_char: HashMap<i64, HashMap<String, i64>>,
    pub contextual_offer_events: HashMap<i64, Vec<(String, i64, u64)>>,
    pub nes_intro_skipped: HashMap<i64, u64>,
    pub opened_crates: HashMap<i64, u64>,
    pub claimed_crate_loot: HashMap<i64, Vec<i64>>,
    pub claimed_milestones: HashMap<i64, Vec<i64>>,
    #[serde(default)]
    pub characters_warped: Vec<i64>,
    #[serde(default, with = "claimed_days_by_char_campaign_serde")]
    pub login_campaign_claimed_days: HashMap<(i64, i64), Vec<u64>>,
    #[serde(default)]
    pub last_login_reward_claim_day_by_char: HashMap<i64, u64>,
    #[serde(default)]
    pub seasonal_claimed_days: HashMap<i64, Vec<u64>>,
    #[serde(default)]
    pub active_login_campaign_id: Option<i64>,
    #[serde(default)]
    pub active_seasonal_campaign_id: Option<i64>,
    #[serde(default)]
    pub active_seasonal_schedule: Option<SeasonalCampaignSchedule>,
    #[serde(default)]
    pub seasonal_claim_history: HashMap<i64, BTreeMap<i64, Vec<(i64, u8)>>>,
    #[serde(default)]
    pub milestone_logons: HashMap<i64, u64>,
    #[serde(default)]
    pub community_track_qa_mode: bool,
    #[serde(default)]
    pub client_telemetry_events: Vec<String>,
    #[serde(default)]
    pub browser_lockdown: bool,
    #[serde(default)]
    pub browser_default_home_page: Option<String>,
    #[serde(default)]
    pub browser_flagged_sites: Vec<String>,
}

pub fn load_cosmetics_ui_state(snap: &WorldStateSnapshot) -> CosmeticsUiExtendedState {
    snap.item_custom_names
        .get(&COSMETICS_UI_STATE_KEY)
        .and_then(|raw| serde_json::from_str::<CosmeticsUiExtendedState>(raw).ok())
        .unwrap_or_default()
}

pub fn save_cosmetics_ui_state(snap: &mut WorldStateSnapshot, state: &CosmeticsUiExtendedState) {
    if let Ok(json) = serde_json::to_string(state) {
        snap.item_custom_names.insert(COSMETICS_UI_STATE_KEY, json);
    }
}

/// Emits `OnModuleAttributeChange` (8-arg V24 `StateManager.OnModuleAttributeChange`)
/// and, when the item resides inside a ship/container (`loc_id > 0 && loc_id != owner_id`),
/// `OnLocationAttributeChange` (7-arg V24 `StateManager.OnLocationAttributeChange`).
#[allow(clippy::too_many_arguments)]
pub fn emit_setattr_notifications(
    ctx: &ServerContext,
    owner_id: i64,
    loc_id: i64,
    item_id: i64,
    attr_id: u16,
    now_sim: eve_db::clock::SimFileTime,
    val: f64,
    old_val: f64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(owner_id),
        OnModuleAttributeChange {
            owner_id,
            item_id,
            attribute_id: i64::from(attr_id),
            time: now_sim,
            new_value: val,
            old_value: old_val,
            effective_time: now_sim,
            scatter: true,
        },
    );
    if loc_id > 0 && loc_id != owner_id {
        ctx.emit_typed(
            NotificationTarget::Character(owner_id),
            OnLocationAttributeChange {
                owner_id,
                location_id: loc_id,
                item_key: item_id,
                attribute_id: i64::from(attr_id),
                t: now_sim,
                value: val,
                old_value: old_val,
            },
        );
    }
}

/// Broadcasts `OnClusterShutdownCancelled(explanationLabel)` to all online clients.
pub fn emit_cluster_shutdown_cancelled(ctx: &ServerContext, explanation_label: &str) {
    let label = if explanation_label.trim().is_empty() {
        "UI/Shared/ClusterShutdownDelayed"
    } else {
        explanation_label.trim()
    };
    ctx.emit_typed(
        NotificationTarget::All,
        OnClusterShutdownCancelled {
            explanation_label: label.to_string(),
        },
    );
}

/// Broadcasts `OnGlobalConfigUpdated(key, value)` to all online clients.
pub fn emit_global_config_updated(ctx: &ServerContext, key: &str, val: &PyRep) {
    ctx.emit_typed(
        NotificationTarget::All,
        OnGlobalConfigUpdated {
            key: key.to_string(),
            val: val.clone(),
        },
    );
}

/// Emits `OnAirNpeStateChanged(character_id, new_state_id)` (`AirNpeState.SKIPPED = 3`).
pub fn emit_air_npe_skipped(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnAirNpeStateChanged {
            character_id: char_id,
            new_state_id: 3,
        },
    );
}

/// Emits `OnDatacoreBought(characterID, agentID, balance)` upon R&D agent datacore purchase.
pub fn emit_datacore_bought(ctx: &ServerContext, char_id: i64, agent_id: i64, balance_isk: f64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDatacoreBought {
            character_id: char_id,
            agent_id,
            balance: balance_isk,
        },
    );
}

/// Emits `OnIncomingAgentMessage`, `OnIncomingTransmission`, and (for Epic Arc agents, `agent_type_id == 10`)
/// `OnEpicJournalChange` upon mission acceptance or completion.
pub fn emit_agent_mission_dialogue(
    ctx: &ServerContext,
    char_id: i64,
    agent_id: i64,
    agent_type_id: u32,
    title: &str,
    body: &str,
    completed: bool,
) {
    let label = if completed {
        "UI/Agents/Dialogue/StandardMissionCompleted"
    } else {
        "UI/Agents/Dialogue/StandardMissionAccepted"
    };
    let clean_header = title.trim_start_matches("[d]").trim();
    let header_str = if clean_header.is_empty() {
        "Agent Transmission"
    } else {
        clean_header
    };
    let text_str = if body.trim().is_empty() {
        header_str
    } else {
        body.trim()
    };
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnIncomingAgentMessage {
            agent_id,
            message: PyRep::Tuple(vec![
                PyRep::String(label.to_string()),
                PyRep::Dict(vec![
                    (
                        PyRep::String("missionName".into()),
                        PyRep::String(header_str.to_string()),
                    ),
                    (PyRep::String("agentID".into()), PyRep::Integer(agent_id)),
                ]),
            ]),
        },
    );
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnIncomingTransmission {
            transmission: PyRep::keyval([
                ("header", PyRep::String(header_str.to_string())),
                ("text", PyRep::String(text_str.to_string())),
                (
                    "icon",
                    PyRep::String("res:/UI/Texture/WindowIcons/agent.png".into()),
                ),
                ("agentID", PyRep::Integer(agent_id)),
            ]),
            is_agent_mission: true,
        },
    );
    if agent_type_id == 10 {
        ctx.emit_typed(NotificationTarget::Character(char_id), OnEpicJournalChange {});
    }
}

/// Emits `OnAllowWarUpdated(corpID, allowWar)` (`id_type = "corpid"`) to each member corporation
/// of `alliance_id` when `allianceRegistry.UpdateAlliance` updates war-eligibility settings.
pub fn emit_allow_war_updated_for_alliance(
    ctx: &ServerContext,
    alliance_id: i64,
    allow_war: bool,
) {
    let member_corps: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut corps: Vec<i64> = snap
            .corporations
            .values()
            .filter(|c| c.alliance_id == Some(alliance_id))
            .map(|c| c.corporation_id)
            .collect();
        corps.sort_unstable();
        corps.dedup();
        corps
    });
    ctx.db.with_mut_snapshot(|snap| {
        for &cid in &member_corps {
            snap.fleet_and_social_ops
                .corp_allow_war
                .insert(cid, allow_war);
        }
    });
    for corp_id in member_corps {
        ctx.emit_typed(
            NotificationTarget::Corporation(corp_id),
            OnAllowWarUpdated { corp_id, allow_war },
        );
    }
}

/// Emits `OnInvalidateCacheForLocations(locationIDs)` when `location_ids` is non-empty.
pub fn emit_invalidate_cache_for_locations(
    ctx: &ServerContext,
    target: NotificationTarget,
    location_ids: &[i64],
) {
    if location_ids.is_empty() {
        return;
    }
    ctx.emit_typed(
        target,
        OnInvalidateCacheForLocations {
            location_ids: location_ids.to_vec(),
        },
    );
}

/// Emits `OnCampaignEnrollmentChanged()` when a pilot enrolls in or starts a login campaign.
pub fn emit_campaign_enrollment_changed(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnCampaignEnrollmentChanged {},
    );
}

/// Emits `OnChallengeExpired(challenge_id, new_challenge)` for an expired seasonal challenge.
pub fn emit_challenge_expired(ctx: &ServerContext, char_id: i64, challenge_id: i64, new_kv: PyRep) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnChallengeExpired {
            challenge_id,
            new_challenge: new_kv,
        },
    );
}

/// Emits `OnContextualOfferPurchased(offerID, purchaseInfo)` with real purchase metadata.
pub fn emit_contextual_offer_purchased(ctx: &ServerContext, char_id: i64, offer_id: i64) {
    if offer_id <= 0 {
        return;
    }
    let now_ft = ctx.now_blueos_filetime_ticks();
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnContextualOfferPurchased {
            offer_id,
            purchase_info: PyRep::Dict(vec![
                (PyRep::String("offerID".into()), PyRep::Integer(offer_id)),
                (PyRep::String("purchasedAt".into()), PyRep::Integer(now_ft)),
                (PyRep::String("confirmed".into()), PyRep::Bool(true)),
            ]),
        },
    );
}

/// Emits `OnCrateLootSpawned()` when opening an inventory crate reveals its loot table.
pub fn emit_crate_loot_spawned(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(NotificationTarget::Character(char_id), OnCrateLootSpawned {});
}

/// Emits `OnFastCheckoutEnabledChanged(is_fast_checkout_enabled)` to characters on `user_id`.
pub fn emit_fast_checkout_enabled_changed(ctx: &ServerContext, user_id: u64, enabled: bool) {
    let char_ids: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut ids: Vec<i64> = snap
            .characters
            .values()
            .filter(|c| c.user_id == user_id)
            .map(|c| c.character_id)
            .collect();
        ids.sort_unstable();
        ids
    });
    for cid in char_ids {
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            OnFastCheckoutEnabledChanged {
                is_fast_checkout_enabled: enabled,
            },
        );
    }
}

/// Emits `OnFacilitiesUpdated(facilityIDs)` when facility taxes or settings change.
pub fn emit_facilities_updated(
    ctx: &ServerContext,
    solar_system_id: Option<u32>,
    char_id: i64,
    facility_id: i64,
) {
    if let Some(sys_id) = solar_system_id {
        ctx.emit_typed_with_id_type(
            NotificationTarget::SolarSystem(sys_id),
            "solarsystemid",
            OnFacilitiesUpdated {
                facility_ids: vec![facility_id],
            },
        );
    } else {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnFacilitiesUpdated {
                facility_ids: vec![facility_id],
            },
        );
    }
}

pub const INDUSTRY_MATERIAL_MONITORS_NOTE_ID: i64 = -8_950_000_000_001_i64;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct IndustryMaterialMonitorSub {
    pub char_id: i64,
    pub owner_id: i64,
    pub location_id: i64,
    pub flag_id: i64,
}

pub fn load_industry_material_monitors(
    snap: &eve_db::WorldStateSnapshot,
) -> std::collections::BTreeMap<i64, IndustryMaterialMonitorSub> {
    snap.owner_notes
        .get(&INDUSTRY_MATERIAL_MONITORS_NOTE_ID)
        .and_then(|n| serde_json::from_str(&n.note).ok())
        .unwrap_or_default()
}

pub fn save_industry_material_monitors(
    snap: &mut eve_db::WorldStateSnapshot,
    monitors: &std::collections::BTreeMap<i64, IndustryMaterialMonitorSub>,
) {
    snap.owner_notes.insert(
        INDUSTRY_MATERIAL_MONITORS_NOTE_ID,
        eve_db::OwnerNoteRecord {
            note_id: INDUSTRY_MATERIAL_MONITORS_NOTE_ID,
            character_id: 0,
            item_id: 0,
            label: "industry_material_monitors".into(),
            note: serde_json::to_string(monitors).unwrap_or_default(),
            timestamp_unix: 0,
        },
    );
}

/// Checks whether `sub.char_id` is authorized to query `sub.flag_id` materials in `sub.owner_id`'s hangar
/// using DB-authoritative corporation membership and location-scoped roles.
fn can_query_industry_monitor_div(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    sub: &IndustryMaterialMonitorSub,
    now_unix: u64,
) -> bool {
    if sub.owner_id == sub.char_id {
        return true;
    }
    let div_bits = if let Some(div_idx) = eve_db::corp_division_from_flag_id(sub.flag_id) {
        eve_db::corp_roles::ROLE_HANGAR_CAN_TAKE[div_idx]
            | eve_db::corp_roles::ROLE_HANGAR_CAN_QUERY[div_idx]
    } else {
        0
    };
    let required_roles = eve_db::corp_roles::ROLE_DIRECTOR
        | eve_db::corp_roles::ROLE_FACTORY_MANAGER
        | div_bits;
    has_corp_monitor_access_in_snap(
        ctx,
        snap,
        None,
        sub.char_id,
        sub.owner_id,
        Some(sub.location_id).filter(|&id| id > 0),
        required_roles,
        now_unix,
    )
}

/// Collects total unlocked, non-singleton stack quantities grouped by `type_id`
/// for `(owner_id, location_id, flag_id)`.
pub fn collect_available_monitor_materials(
    snap: &eve_db::WorldStateSnapshot,
    owner_id: i64,
    location_id: i64,
    flag_id: i64,
) -> std::collections::BTreeMap<u32, i64> {
    let mut avail_map = std::collections::BTreeMap::new();
    for it in snap.items.values() {
        if it.owner_id == owner_id
            && it.location_id == location_id
            && (it.flag as i64) == flag_id
            && it.quantity > 0
            && !it.singleton
            && !snap.is_item_or_ancestor_locked_or_impounded(it.item_id)
        {
            *avail_map.entry(it.type_id).or_insert(0) += i64::from(it.quantity);
        }
    }
    avail_map
}

fn build_monitor_material_entries(
    snap: &eve_db::WorldStateSnapshot,
    sub: &IndustryMaterialMonitorSub,
    extra_tids: impl IntoIterator<Item = u32>,
) -> Vec<(PyRep, PyRep)> {
    let mut avail_map =
        collect_available_monitor_materials(snap, sub.owner_id, sub.location_id, sub.flag_id);
    for tid in extra_tids {
        avail_map.entry(tid).or_insert(0);
    }
    avail_map
        .into_iter()
        .map(|(tid, qty)| (PyRep::Integer(i64::from(tid)), PyRep::Integer(qty)))
        .collect()
}

/// Emits `OnIndustryMaterials(monitorID, materials)` (`materials = {typeID: remaining_available_qty}`)
/// per V24 `IndustryService.OnIndustryMaterials` / `Material.update_available` to subscribed monitors
/// when an industry job consumes materials from the monitored hangar/container.
#[allow(clippy::too_many_arguments)]
pub fn emit_industry_materials_consumed(
    ctx: &ServerContext,
    char_id: i64,
    _job_id: i64,
    facility_id: i64,
    docked_id: i64,
    job_owner_id: i64,
    use_corp: bool,
    input_flag: eve_db::InventoryFlag,
    input_container_id: Option<i64>,
    consumed: &[(u32, i64)],
) {
    if consumed.is_empty() {
        return;
    }
    let mut tids: Vec<u32> = consumed
        .iter()
        .filter(|&&(_, qty)| qty > 0)
        .map(|&(tid, _)| tid)
        .collect();
    tids.sort_unstable();
    tids.dedup();
    if tids.is_empty() {
        return;
    }
    let target_loc = input_container_id.unwrap_or(facility_id);
    let target_flag = if use_corp {
        input_flag as i64
    } else {
        eve_db::InventoryFlag::Hangar as i64
    };
    let target_owner = if use_corp { job_owner_id } else { char_id };

    let matching_subs: Vec<(i64, IndustryMaterialMonitorSub)> = ctx.db.with_snapshot(|snap| {
        load_industry_material_monitors(snap)
            .into_iter()
            .filter(|(_, sub)| {
                let loc_match = sub.location_id == target_loc
                    || (input_container_id.is_none() && sub.location_id == docked_id);
                sub.owner_id == target_owner && loc_match && sub.flag_id == target_flag
            })
            .collect()
    });
    if matching_subs.is_empty() {
        return;
    }

    let now_unix = ctx.now_unix();
    for (monitor_id, sub) in matching_subs {
        if crate::router::delta_commit_listener::is_industry_monitor_covered(ctx, monitor_id, &tids)
        {
            continue;
        }
        let Some(entries) = ctx.db.with_snapshot(|snap| {
            if !can_query_industry_monitor_div(ctx, snap, &sub, now_unix) {
                return None;
            }
            Some(build_monitor_material_entries(snap, &sub, tids.iter().copied()))
        }) else {
            continue;
        };
        ctx.emit_typed(
            NotificationTarget::Character(sub.char_id),
            OnIndustryMaterials {
                job_id: monitor_id,
                materials: PyRep::Dict(entries),
            },
        );
    }
}

/// Emits `OnIndustryMaterials(monitorID, materials)` to active `industryMonitor` subscribers
/// whose `(owner_id, location_id, flag_id)` matches any affected item scope `(owner_id, location_id, flag_id, type_id)`.
///
/// Because V24 `IndustryService.OnIndustryMaterials` assigns `job.available = materials` (replacing
/// the full dict rather than merging keys), the emitted dict includes all currently available
/// non-singleton unlocked items in the monitored scope plus `0` for affected `type_id`s with none left.
pub fn emit_industry_materials_for_scopes(
    ctx: &ServerContext,
    scopes: &[(i64, i64, i64, u32)],
) {
    if scopes.is_empty() {
        return;
    }
    let matching_subs: Vec<(i64, IndustryMaterialMonitorSub)> = ctx.db.with_snapshot(|snap| {
        let monitors = load_industry_material_monitors(snap);
        if monitors.is_empty() {
            return Vec::new();
        }
        monitors
            .into_iter()
            .filter(|(_, sub)| {
                scopes.iter().any(|&(owner_id, loc_id, flag_id, _)| {
                    sub.owner_id == owner_id
                        && sub.location_id == loc_id
                        && sub.flag_id == flag_id
                })
            })
            .collect()
    });
    if matching_subs.is_empty() {
        return;
    }

    let now_unix = ctx.now_unix();
    for (monitor_id, sub) in matching_subs {
        let scope_tids: Vec<u32> = scopes
            .iter()
            .filter_map(|&(owner_id, loc_id, flag_id, tid)| {
                (owner_id == sub.owner_id && loc_id == sub.location_id && flag_id == sub.flag_id)
                    .then_some(tid)
            })
            .collect();
        if crate::router::delta_commit_listener::is_industry_monitor_covered(
            ctx,
            monitor_id,
            &scope_tids,
        ) {
            continue;
        }
        let Some(entries) = ctx.db.with_snapshot(|snap| {
            if !can_query_industry_monitor_div(ctx, snap, &sub, now_unix) {
                return None;
            }
            Some(build_monitor_material_entries(snap, &sub, scope_tids.into_iter()))
        }) else {
            continue;
        };
        ctx.emit_typed(
            NotificationTarget::Character(sub.char_id),
            OnIndustryMaterials {
                job_id: monitor_id,
                materials: PyRep::Dict(entries),
            },
        );
    }
}

/// Emits `OnLogonSkillsTrained(skillInfos, canTrain)` when offline skill queue catch-up finishes >= 1 skill.
pub fn emit_logon_skills_trained(
    ctx: &ServerContext,
    char_id: i64,
    trained: &[(u32, u8, u8, f64)],
    can_train: bool,
) {
    if trained.is_empty() {
        return;
    }
    let mut skill_map: HashMap<u32, (u8, u8, f64)> = HashMap::new();
    for &(tid, prev_lvl, new_lvl, sp) in trained {
        skill_map
            .entry(tid)
            .and_modify(|e| {
                e.1 = e.1.max(new_lvl);
                e.2 = e.2.max(sp);
            })
            .or_insert((prev_lvl, new_lvl, sp));
    }
    let mut keys: Vec<u32> = skill_map.keys().copied().collect();
    keys.sort_unstable();
    let entries: Vec<(PyRep, PyRep)> = keys
        .into_iter()
        .map(|tid| {
            let (prev_lvl, new_lvl, sp) = skill_map[&tid];
            (
                PyRep::Integer(i64::from(tid)),
                PyRep::keyval([
                    ("currentLevel", PyRep::Integer(i64::from(prev_lvl))),
                    ("skillLevel", PyRep::Integer(i64::from(new_lvl))),
                    ("skillPoints", PyRep::Real(sp)),
                ]),
            )
        })
        .collect();
    if entries.is_empty() {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnLogonSkillsTrained {
            skill_infos: PyRep::Dict(entries),
            can_train,
        },
    );
}

/// Emits `OnDestinationChange(solarSystemID, clearOtherWaypoints, first)` on ESI waypoint update.
pub fn emit_destination_change(
    ctx: &ServerContext,
    char_id: i64,
    destination_id: i64,
    clear_other_waypoints: bool,
    add_to_beginning: bool,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnDestinationChange {
            solar_system_id: destination_id,
            clear_other_waypoints,
            first: add_to_beginning,
        },
    );
}

/// Emits `OnFleetRespawnPointsUpdate(respawnPoints)` to `fleet_id` when accessible clone bays/vats exist.
pub fn emit_fleet_respawn_points_if_any(ctx: &ServerContext, fleet_id: i64) {
    if fleet_id <= 0 {
        return;
    }
    let points: Vec<PyRep> = ctx.db.with_snapshot(|snap| {
        let Some(fleet) = snap.fleets.get(&fleet_id) else {
            return Vec::new();
        };
        let boss_corp = snap
            .characters
            .get(&fleet.boss_id)
            .map(|c| c.corporation_id)
            .unwrap_or(0);
        let mut structure_ids: Vec<i64> = snap
            .structures
            .values()
            .filter(|st| {
                st.owner_corp_id == boss_corp
                    && st.state != "destroyed"
                    && st.state != "unanchored"
                    && snap.items.values().any(|i| {
                        i.location_id == st.structure_id
                            && (i.type_id == 35_894
                                || ctx
                                    .sde
                                    .types
                                    .get(&i.type_id)
                                    .is_some_and(|t| t.group_id == 1415 || t.name.contains("Cloning Center")))
                            && i.flag.is_service_slot()
                            && snap.module_online_states.get(&i.item_id).copied().unwrap_or(false)
                    })
            })
            .map(|st| st.structure_id)
            .collect();
        structure_ids.sort_unstable();
        structure_ids
            .into_iter()
            .filter_map(|sid| {
                let st = snap.structures.get(&sid)?;
                Some(PyRep::keyval([
                    ("solarsystemID", PyRep::Integer(i64::from(st.solar_system_id))),
                    ("extraInfo", PyRep::Integer(st.structure_id)),
                    ("locationID", PyRep::Integer(st.structure_id)),
                    ("typeID", PyRep::Integer(i64::from(st.type_id))),
                ]))
            })
            .collect()
    });
    if points.is_empty() {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::Fleet(fleet_id),
        OnFleetRespawnPointsUpdate {
            respawn_points: PyRep::List(points),
        },
    );
}

/// Emits `OnFleetLootEvent(lootEvents)` (`{(charID, typeID): qty}`) when a fleet member loots from space.
pub fn emit_fleet_loot_event_if_in_fleet(
    ctx: &ServerContext,
    char_id: i64,
    fleet_id_opt: Option<i64>,
    looted_items: &[(u32, i32)],
) {
    let Some(fleet_id) = fleet_id_opt.filter(|&f| f > 0) else {
        return;
    };
    let mut counts: HashMap<u32, i64> = HashMap::new();
    for &(tid, qty) in looted_items {
        if qty > 0 {
            *counts.entry(tid).or_insert(0) += i64::from(qty);
        }
    }
    if counts.is_empty() {
        return;
    }
    let mut tids: Vec<u32> = counts.keys().copied().collect();
    tids.sort_unstable();
    let entries: Vec<(PyRep, PyRep)> = tids
        .into_iter()
        .map(|tid| {
            (
                PyRep::Tuple(vec![
                    PyRep::Integer(char_id),
                    PyRep::Integer(i64::from(tid)),
                ]),
                PyRep::Integer(counts[&tid]),
            )
        })
        .collect();
    ctx.emit_typed(
        NotificationTarget::Fleet(fleet_id),
        OnFleetLootEvent {
            loot_events: PyRep::Dict(entries),
        },
    );
}

/// Emits `OnAlphaInjectionAvailable()` when daily alpha injection becomes available for `char_id`.
pub fn emit_alpha_injection_available(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnAlphaInjectionAvailable {},
    );
}

/// Emits `OnCCPNotification(title, subtitle, text, notificationTypeID, language, reference_id)`.
pub fn emit_ccp_notification(
    ctx: &ServerContext,
    target: NotificationTarget,
    title: &str,
    subtitle: &str,
    text: &str,
    notification_type_id: i64,
    reference_id: i64,
) {
    ctx.emit_typed(
        target,
        OnCCPNotification {
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            text: text.to_string(),
            notification_type_id,
            language: None,
            reference_id,
        },
    );
}

/// Broadcasts `OnCommunityFittingsUpdated()` when community fittings are modified.
pub fn emit_community_fittings_updated(ctx: &ServerContext) {
    ctx.emit_typed(NotificationTarget::All, OnCommunityFittingsUpdated {});
}

/// Emits `OnLoginMilestoneAchieved(milestoneID, iskAmount)`.
pub fn emit_login_milestone_achieved(
    ctx: &ServerContext,
    char_id: i64,
    milestone_id: i64,
    isk_amount: f64,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnLoginMilestoneAchieved {
            milestone_id,
            isk_amount,
        },
    );
}

/// Emits `OnMilestoneTimerStarted(timeLeft)`.
pub fn emit_milestone_timer_started(ctx: &ServerContext, char_id: i64, time_left: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnMilestoneTimerStarted { time_left },
    );
}

const CHAR_ID_PREFIX_MIN: i64 = 3_000_000;
const UPWELL_STRUCTURE_ID_MIN: i64 = 1_000_000_000_000;

fn resolve_optional_target_char<'a, 'b>(
    ctx: &ServerContext,
    caller_cid: i64,
    args: &'a [&'b str],
    cmd_head_lower: &str,
) -> Result<(i64, &'a [&'b str]), BridgeRpcError> {
    let Some(first) = args.first().copied() else {
        return Ok((caller_cid, args));
    };
    if first.eq_ignore_ascii_case("me") || first.eq_ignore_ascii_case("self") {
        return Ok((caller_cid, &args[1..]));
    }
    if let Ok(parsed) = first.parse::<i64>() {
        if parsed > 0 {
            let (is_char, is_known_domain_id) = ctx.db.with_snapshot(|s| {
                let is_char = parsed == caller_cid || s.characters.contains_key(&parsed);
                let is_known_domain_id = match cmd_head_lower {
                    "upwelltimer" | "structuretimer" | "finishstructure" => {
                        parsed >= UPWELL_STRUCTURE_ID_MIN || s.structures.contains_key(&parsed)
                    }
                    "completeindustry" | "finishjobs" | "industrytimer" => {
                        s.industry_jobs.contains_key(&parsed)
                    }
                    _ => false,
                };
                (is_char, is_known_domain_id)
            });
            if is_char {
                return Ok((parsed, &args[1..]));
            }
            if parsed >= CHAR_ID_PREFIX_MIN && !is_known_domain_id {
                return Err(BridgeRpcError {
                    code: "CharacterNotFound".into(),
                    message: format!("Character {parsed} not found"),
                    client_error: None,
                });
            }
        }
    }
    Ok((caller_cid, args))
}

fn resolve_target_solar_system(
    ctx: &ServerContext,
    caller_cid: i64,
    caller_sys: Option<u32>,
    target_cid: i64,
) -> u32 {
    if target_cid != caller_cid {
        ctx.db
            .with_snapshot(|s| s.characters.get(&target_cid).map(|c| c.solar_system_id))
            .filter(|&s| s > 0)
            .or(caller_sys)
            .unwrap_or(0)
    } else {
        caller_sys
            .or_else(|| {
                ctx.db
                    .with_snapshot(|s| s.characters.get(&caller_cid).map(|c| c.solar_system_id))
            })
            .unwrap_or(0)
    }
}

/// Registry dispatch target for `/achievements` (`#1193`).
pub(crate) fn dispatch_achievements_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    if !parts.first().is_some_and(|s| s.eq_ignore_ascii_case("reset")) {
        return Err(unknown_slash_error(inv.raw));
    }
    let target_cid = parts.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(caller_cid);
    ctx.quasar_gateway.progression.achievements.clear_character(target_cid as u32);
    ctx.db.with_mut_snapshot(|snap| {
        let mut ext = load_cosmetics_ui_state(snap);
        ext.achievements_by_char.remove(&target_cid);
        ext.achievement_counters_by_char.remove(&target_cid);
        save_cosmetics_ui_state(snap, &ext);
    });
    ctx.emit_typed(NotificationTarget::Character(target_cid), OnAchievementsReset {});
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("reset", PyRep::Bool(true)),
    ]))
}

/// Registry dispatch target for `/chatban` (`#1193`).
pub(crate) fn dispatch_chatban_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let Some(target_cid) = parts.first().and_then(|s| s.parse::<i64>().ok()).filter(|&id| id > 0) else {
        return Err(BridgeRpcError::user_error("InvalidSlashArguments"));
    };
    let Ok(cid_u32) = u32::try_from(target_cid) else {
        return Err(BridgeRpcError::user_error("InvalidSlashArguments"));
    };
    let mode = parts.get(1).copied().unwrap_or("3600");
    let is_perm = mode.eq_ignore_ascii_case("perm") || mode.eq_ignore_ascii_case("permanent");
    let now_unix = ctx.now_unix();
    let now_ft = ctx.now_machonet_wall_filetime();
    let (expiry_unix, expiry_ft, reason) = if is_perm {
        (
            u64::MAX,
            eve_db::clock::WallFileTime::from_ticks(i64::MAX),
            "Permanent GM chat ban".to_string(),
        )
    } else {
        let secs = mode.parse::<i64>().unwrap_or(3600).max(1);
        (
            now_unix.saturating_add(secs as u64),
            now_ft.saturating_add_secs(secs),
            "Temporary GM chat ban".to_string(),
        )
    };
    let mutes_snapshot = {
        let mut mutes = ctx
            .quasar_gateway
            .chat_moderation
            .mutes
            .write()
            .unwrap_or_else(|e| e.into_inner());
        mutes.retain(|_, (exp, _)| *exp > now_unix);
        mutes.insert(cid_u32, (expiry_unix, reason));
        mutes.clone()
    };
    save_mutes_to_db_unlocked(&ctx.db, &mutes_snapshot);
    if is_perm {
        ctx.emit_typed(NotificationTarget::Character(target_cid), OnCharacterPermanentlyBanned {});
    } else {
        ctx.emit_typed(
            NotificationTarget::Character(target_cid),
            OnCharacterTemporarilyBanned { ban_expiry: expiry_ft },
        );
    }
    Ok(PyRep::keyval([
        ("characterID", PyRep::Integer(target_cid)),
        ("permanent", PyRep::Bool(is_perm)),
        ("banExpiry", PyRep::Integer(expiry_ft.as_ticks())),
    ]))
}

/// Registry dispatch target for `/chatunban` (`#1193`).
pub(crate) fn dispatch_chatunban_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let Some(target_cid) = parts.first().and_then(|s| s.parse::<i64>().ok()).filter(|&id| id > 0) else {
        return Err(BridgeRpcError::user_error("InvalidSlashArguments"));
    };
    if let Ok(cid_u32) = u32::try_from(target_cid) {
        let mutes_snapshot = {
            let mut mutes = ctx
                .quasar_gateway
                .chat_moderation
                .mutes
                .write()
                .unwrap_or_else(|e| e.into_inner());
            mutes.remove(&cid_u32);
            mutes.clone()
        };
        save_mutes_to_db_unlocked(&ctx.db, &mutes_snapshot);
    }
    ctx.emit_typed(NotificationTarget::Character(target_cid), OnCharacterUnbanned {});
    Ok(PyRep::keyval([
        ("characterID", PyRep::Integer(target_cid)),
        ("unbanned", PyRep::Bool(true)),
    ]))
}

/// Registry dispatch target for `/campaign` (`#1193`).
pub(crate) fn dispatch_campaign_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let Some(sub) = parts.first().copied() else {
        return Err(unknown_slash_error(inv.raw));
    };
    if sub.eq_ignore_ascii_case("enroll") {
        let Some(campaign_id) = parts.get(1).and_then(|s| s.parse::<i64>().ok()).filter(|&id| id > 0) else {
            return Err(BridgeRpcError { code: "InvalidSlashArguments".into(), message: "Usage: /campaign enroll <campaign_id> [character_id]".into(), client_error: None });
        };
        let target_cid = match parts.get(2) {
            Some(raw) => match raw.parse::<i64>().ok().filter(|&id| id > 0) {
                Some(id) => id,
                None => return Err(BridgeRpcError { code: "InvalidSlashArguments".into(), message: "character_id must be a positive integer".into(), client_error: None }),
            },
            None if caller_cid > 0 => caller_cid,
            None => return Err(BridgeRpcError { code: "InvalidSlashArguments".into(), message: "character_id is required when no character is selected".into(), client_error: None }),
        };
        let sde_campaigns = get_sde_login_campaigns(&ctx.sde);
        if !sde_campaigns.is_empty() && !sde_campaigns.contains_key(&campaign_id) {
            return Err(BridgeRpcError { code: "CampaignNotFound".into(), message: format!("Login campaign {campaign_id} not found in SDE seasonalcampaignsloginrewards"), client_error: None });
        }
        ctx.db.with_mut_snapshot(|snap| {
            snap.seasons_and_campaigns.login_campaign_enrollments.insert(target_cid, campaign_id);
        });
        emit_campaign_enrollment_changed(ctx, target_cid);
        return Ok(PyRep::keyval([
            ("campaignID", PyRep::Integer(campaign_id)),
            ("characterID", PyRep::Integer(target_cid)),
            ("enrolled", PyRep::Bool(true)),
        ]));
    }
    if sub.eq_ignore_ascii_case("seasonal") {
        if parts.get(1).is_some_and(|s| s.eq_ignore_ascii_case("off") || s.eq_ignore_ascii_case("stop")) {
            ctx.db.with_mut_snapshot(|snap| {
                let mut ext = load_cosmetics_ui_state(snap);
                ext.active_seasonal_schedule = None;
                ext.active_seasonal_campaign_id = None;
                save_cosmetics_ui_state(snap, &ext);
            });
            emit_campaign_enrollment_changed(ctx, caller_cid);
            return Ok(PyRep::keyval([("active", PyRep::Bool(false))]));
        }
        let Some(campaign_id) = parts.get(1).and_then(|s| s.parse::<i64>().ok()) else {
            return Err(BridgeRpcError { code: "InvalidSlashArguments".into(), message: "Usage: /campaign seasonal <campaign_id|off> [duration_days] [HH:MM:SS]".into(), client_error: None });
        };
        if !get_sde_login_campaigns(&ctx.sde).contains_key(&campaign_id) {
            return Err(BridgeRpcError { code: "CampaignNotFound".into(), message: format!("Seasonal campaign {campaign_id} not found in SDE seasonalcampaignsloginrewards"), client_error: None });
        }
        let duration_days = match parts.get(2) {
            Some(raw) => match raw.parse::<u64>().ok().filter(|d| (1..=365).contains(d)) {
                Some(d) => d,
                None => return Err(BridgeRpcError { code: "InvalidSlashArguments".into(), message: "duration_days must be in 1..=365".into(), client_error: None }),
            },
            None => 30,
        };
        let turnover_secs = match parts.get(3) {
            Some(hms) => match parse_turnover_hms(hms) {
                Some(secs) => secs,
                None => return Err(BridgeRpcError { code: "InvalidSlashArguments".into(), message: "turnover time must match HH:MM:SS".into(), client_error: None }),
            },
            None => DEFAULT_SEASONAL_TURNOVER_SECS,
        };
        let now = ctx.now_unix();
        let end_unix = now.saturating_add(duration_days * 86_400);
        ctx.db.with_mut_snapshot(|snap| {
            let mut ext = load_cosmetics_ui_state(snap);
            ext.active_seasonal_campaign_id = Some(campaign_id);
            ext.active_seasonal_schedule = Some(SeasonalCampaignSchedule {
                campaign_id,
                start_unix: now,
                end_unix,
                turnover_secs,
            });
            save_cosmetics_ui_state(snap, &ext);
        });
        emit_campaign_enrollment_changed(ctx, caller_cid);
        return Ok(PyRep::keyval([
            ("campaignID", PyRep::Integer(campaign_id)),
            ("startUnix", PyRep::Integer(now as i64)),
            ("endUnix", PyRep::Integer(end_unix as i64)),
            ("turnoverTime", PyRep::String(format_turnover_hms(turnover_secs))),
        ]));
    }
    Err(unknown_slash_error(inv.raw))
}

/// Registry dispatch target for `/shutdown` (`#1193`).
pub(crate) fn dispatch_shutdown_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    if parts.first().is_some_and(|s| s.eq_ignore_ascii_case("cancel")) {
        let label = parts.get(1).copied().unwrap_or("UI/Shared/ClusterShutdownDelayed");
        {
            let mut st = ctx.cluster_state.write().unwrap_or_else(|e| e.into_inner());
            st.shutdown_in_progress = false;
        }
        emit_cluster_shutdown_cancelled(ctx, label);
        return Ok(PyRep::keyval([
            ("cancelled", PyRep::Bool(true)),
            ("explanationLabel", PyRep::String(label.to_string())),
        ]));
    }
    if let Some(raw_secs) = parts.first().and_then(|s| s.parse::<u64>().ok()) {
        let secs: u64 = raw_secs.max(60).min(86400 * 30);
        let reason = parts.get(1).copied().unwrap_or("ServerRestart");
        let now_ft = ctx.now_machonet_wall_filetime();
        let target_ft = now_ft.saturating_add_secs(secs as i64);
        {
            let mut st = ctx.cluster_state.write().unwrap_or_else(|e| e.into_inner());
            st.shutdown_in_progress = true;
        }
        let explanation = if reason.contains("Delay") {
            "UI/Shared/ClusterShutdownDelayed"
        } else {
            "UI/Shared/ShutdownNotificationTitle"
        };
        ctx.emit_typed(
            NotificationTarget::All,
            OnClusterShutdownInitiated {
                explanation_label: explanation.into(),
                when: target_ft,
                duration: secs as i64,
            },
        );
        return Ok(PyRep::keyval([
            ("shutdownInitiated", PyRep::Bool(true)),
            ("targetFt", PyRep::Integer(target_ft.as_ticks())),
        ]));
    }
    Err(unknown_slash_error(inv.raw))
}

/// Registry dispatch target for `/fastcheckout` (`#1193`).
pub(crate) fn dispatch_fastcheckout_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let enabled = parts
        .first()
        .map(|s| *s == "1" || s.eq_ignore_ascii_case("true") || s.eq_ignore_ascii_case("on"))
        .unwrap_or(true);
    let uid = ctx
        .db
        .with_snapshot(|s| s.characters.get(&caller_cid).map(|c| c.user_id))
        .unwrap_or(0);
    if uid > 0 {
        let prev = get_user_fast_checkout_state(ctx, uid).enabled;
        if prev != enabled {
            set_user_fast_checkout_enabled(ctx, uid, enabled);
            emit_fast_checkout_enabled_changed(ctx, uid, enabled);
        }
    }
    Ok(PyRep::Bool(enabled))
}

/// Registry dispatch target for `/spawnanomaly` (`#1193`).
pub(crate) fn dispatch_spawnanomaly_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let (target_cid, rem) =
        resolve_optional_target_char(ctx, caller_cid, &parts, inv.head_lower.as_str())?;
    let sys_id = resolve_target_solar_system(ctx, caller_cid, session.solar_system_id, target_cid);
    let dungeon_id = rem.first().and_then(|s| s.parse::<u32>().ok()).unwrap_or(10_001);
    let (anom_id, inst_id) =
        super::notify_emitters_space_dungeons::spawn_and_emit_cosmic_anomaly(ctx, sys_id, dungeon_id);
    Ok(PyRep::keyval([
        ("targetID", PyRep::String(anom_id)),
        ("instanceID", PyRep::Integer(inst_id)),
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
    ]))
}

/// Registry dispatch target for `/fwcapture` (`#1193`).
pub(crate) fn dispatch_fwcapture_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let sys_id = parts.first().and_then(|s| s.parse::<u32>().ok()).or(session.solar_system_id).unwrap_or(0);
    let vp = parts.get(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(75_000);
    let hooks = require_character_services_world_sim_hooks(&ctx.sde)?;
    let (new_vp, contested) = (hooks.add_victory_points)(ctx, sys_id, vp);
    Ok(PyRep::keyval([
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
        ("victoryPoints", PyRep::Integer(new_vp)),
        ("contestedPercentage", PyRep::Real(contested)),
    ]))
}

fn exec_advancetime_sync(
    ctx: &ServerContext,
    caller_cid: i64,
    inv: &SlashInvocation<'_>,
) -> Result<(PyRep, i64, u64), BridgeRpcError> {
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let (target_cid, secs) = {
        let (mut cid_res, rem) =
            resolve_optional_target_char(ctx, caller_cid, &parts, inv.head_lower.as_str())?;
        let mut parsed_secs: Option<u64> = None;
        for tok in rem {
            if tok.eq_ignore_ascii_case("me") || tok.eq_ignore_ascii_case("self") {
                continue;
            }
            if cid_res == caller_cid {
                if let Ok(parsed) = tok.parse::<i64>() {
                    if parsed > 0
                        && (parsed == caller_cid
                            || ctx.db.with_snapshot(|s| s.characters.contains_key(&parsed)))
                    {
                        cid_res = parsed;
                        continue;
                    }
                    if parsed >= CHAR_ID_PREFIX_MIN {
                        return Err(BridgeRpcError {
                            code: "CharacterNotFound".into(),
                            message: format!("Character {parsed} not found"),
                            client_error: None,
                        });
                    }
                }
            }
            if parsed_secs.is_none() {
                if let Ok(s) = tok.parse::<u64>() {
                    parsed_secs = Some(s);
                }
            }
        }
        (cid_res, parsed_secs.unwrap_or(3600))
    };
    // #1005 / #1015: Advance server timers without emitting `DoSimClockRebase` so live
    // client `Ballpark.AdjustTimes` and `blue.os` clocks are not pushed into the future
    // (`router/dispatch.rs` `timeControl.AdvanceClock` parity). Async slash dispatch
    // (`dispatch_advancetime_slash`) also invokes `fast_forward_and_sync_space_clock` so live
    // `SystemActor` capacitor/shield and HUD stay synced.
    ctx.advance_secs_without_sim_clock_rebase(secs);
    crate::router::session_transition::clear_session_change_timer(ctx, target_cid);
    let rep = PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("advancedSeconds", PyRep::Integer(secs as i64)),
        ("nowUnix", PyRep::Integer(ctx.now_unix() as i64)),
    ]);
    Ok((rep, target_cid, secs))
}

/// Registry dispatch target for `/advancetime`, `/fastforward`, and `/ff` (`#1193`).
pub(crate) fn dispatch_advancetime_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        let (_, cid) = ServerContext::require_character(session)?;
        let (rep, adv_cid, adv_secs) = exec_advancetime_sync(ctx, cid, inv)?;
        if adv_secs > 0 {
            let explicit_space = if adv_cid == cid {
                match (session.solar_system_id, session.ship_id) {
                    (Some(sys_id), Some(ship_id))
                        if session.station_id.is_none()
                            && session.structure_id.is_none()
                            && sys_id > 0
                            && ship_id > 0 =>
                    {
                        Some((sys_id, ship_id))
                    }
                    _ => None,
                }
            } else {
                None
            };
            fast_forward_and_sync_space_clock(ctx, adv_cid, explicit_space, adv_secs).await;
        }
        Ok(rep)
    })
}

/// Registry dispatch target for `/completeskills`, `/trainskills`, and `/finishskills` (`#1193`).
pub(crate) fn dispatch_completeskills_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let (target_cid, rem) =
        resolve_optional_target_char(ctx, caller_cid, &parts, inv.head_lower.as_str())?;
    let arg = rem.first().copied().unwrap_or("all");
    let advance_s: f64 = if arg.eq_ignore_ascii_case("all") {
        31_536_000.0 * 5.0
    } else if let Ok(secs) = arg.parse::<u64>() {
        secs as f64
    } else {
        31_536_000.0 * 5.0
    };
    let (pre_queue_len, pre_skill_state): (usize, Vec<(u32, u8, f64)>) =
        ctx.db.with_mut_snapshot(|snap| {
            snap.paused_skill_queues.remove(&target_cid);
            let mut tids = Vec::new();
            let qlen = snap
                .skill_queues
                .get(&target_cid)
                .map(|q| {
                    for e in q {
                        if !tids.contains(&e.type_id) {
                            tids.push(e.type_id);
                        }
                    }
                    q.len()
                })
                .unwrap_or(0);
            let skills = snap.skills.get(&target_cid);
            let state = tids
                .into_iter()
                .map(|tid| {
                    let (lvl, sp) = skills
                        .and_then(|m| m.get(&tid))
                        .map(|r| (r.level, r.skill_points))
                        .unwrap_or((0, 0.0));
                    (tid, lvl, sp)
                })
                .collect();
            (qlen, state)
        });
    ctx.advance_skill_queues(advance_s);
    let (rem_q, total_sp, completed_any, partial_tids) = ctx.db.with_snapshot(|snap| {
        let qlen = snap.skill_queues.get(&target_cid).map(|q| q.len()).unwrap_or(0);
        let sp = snap.characters.get(&target_cid).map(|c| c.skill_points).unwrap_or(0.0);
        let skills = snap.skills.get(&target_cid);
        let mut completed_any = qlen < pre_queue_len;
        let mut partial_tids = Vec::new();
        for (tid, prev_lvl, prev_sp) in &pre_skill_state {
            let (cur_lvl, cur_sp) = skills
                .and_then(|m| m.get(tid))
                .map(|r| (r.level, r.skill_points))
                .unwrap_or((0, 0.0));
            if cur_lvl > *prev_lvl {
                completed_any = true;
            } else if cur_sp > *prev_sp {
                partial_tids.push(*tid);
            }
        }
        (qlen, sp, completed_any, partial_tids)
    });
    if !completed_any {
        if !partial_tids.is_empty() {
            crate::services::jump_clone_names::emit_server_skills_changed(
                ctx,
                target_cid,
                &partial_tids,
                Some("SkillTrained"),
            );
        }
        let _ = ctx.notify_new_skill_queue_saved(
            target_cid,
            crate::services::jump_clone_names::skill_queue_rowset(ctx, target_cid),
        );
    }
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("remainingQueueLen", PyRep::Integer(rem_q as i64)),
        ("totalSkillPoints", PyRep::Real(total_sp)),
    ]))
}

/// Registry dispatch target for `/upwelltimer`, `/structuretimer`, and `/finishstructure` (`#1193`).
pub(crate) fn dispatch_upwelltimer_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let (target_cid, rem) =
        resolve_optional_target_char(ctx, caller_cid, &parts, inv.head_lower.as_str())?;
    let target_sid_opt = rem.first().and_then(|s| s.parse::<i64>().ok());
    let now = ctx.now_unix();
    let sys_id = resolve_target_solar_system(ctx, caller_cid, session.solar_system_id, target_cid);
    let world_hooks = require_character_services_world_sim_hooks(&ctx.sde)?;
    let matched_ids: Vec<i64> = ctx.db.with_mut_snapshot(|snap| {
        let mut sids: Vec<i64> = snap
            .structures
            .values()
            .filter(|st| match target_sid_opt {
                Some(sid) => st.structure_id == sid,
                None => st.solar_system_id == sys_id,
            })
            .map(|st| st.structure_id)
            .collect();
        sids.sort_unstable();
        for &sid in &sids {
            if let Some(st) = snap.structures.get_mut(&sid) {
                if st.reinforced_until_unix > now {
                    st.reinforced_until_unix = now;
                }
                if let Some(sd) = st.self_destruct_at_unix {
                    if sd > now {
                        st.self_destruct_at_unix = Some(now);
                    }
                }
            }
        }
        (world_hooks.clear_upwell_timers_in_snap)(snap, &sids, now);
        sids
    });
    (world_hooks.sync_all_structures)(ctx);
    let transitions: Vec<PyRep> = ctx.db.with_snapshot(|snap| {
        matched_ids
            .iter()
            .map(|&sid| {
                let st_state = snap
                    .structures
                    .get(&sid)
                    .map(|s| s.state.clone())
                    .unwrap_or_else(|| "PackagedOrRemoved".into());
                PyRep::keyval([
                    ("structureID", PyRep::Integer(sid)),
                    ("newState", PyRep::String(st_state)),
                ])
            })
            .collect()
    });
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("updatedCount", PyRep::Integer(transitions.len() as i64)),
        ("structures", PyRep::List(transitions)),
    ]))
}

/// Registry dispatch target for `/structure` (`#1193`).
pub(crate) fn dispatch_structure_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let _ = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    if parts.len() != 3 || !parts.first().is_some_and(|s| s.eq_ignore_ascii_case("state")) {
        return Err(BridgeRpcError { code: "InvalidSlashArgument".into(), message: "Usage: /structure state <structure_id> <state_id>".into(), client_error: None });
    }
    let (Some(structure_id), Some(state_id)) = (
        parts.get(1).and_then(|s| s.parse::<i64>().ok()),
        parts.get(2).and_then(|s| s.parse::<i64>().ok()),
    ) else {
        return Err(BridgeRpcError { code: "InvalidSlashArgument".into(), message: "Usage: /structure state <structure_id> <state_id>".into(), client_error: None });
    };
    let hooks = require_character_services_world_sim_hooks(&ctx.sde)?;
    let (old_state, new_state) = (hooks.gm_set_structure_state)(ctx, structure_id, state_id)?;
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("structureID", PyRep::Integer(structure_id)),
        ("stateID", PyRep::Integer(state_id)),
        ("oldState", PyRep::String(old_state)),
        ("newState", PyRep::String(new_state)),
    ]))
}

/// Registry dispatch target for `/completeindustry`, `/finishjobs`, and `/industrytimer` (`#1193`).
pub(crate) fn dispatch_completeindustry_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let (target_cid, rem) =
        resolve_optional_target_char(ctx, caller_cid, &parts, inv.head_lower.as_str())?;
    let target_job = rem.first().and_then(|s| s.parse::<i64>().ok());
    let now = ctx.now_unix();
    let corp_id = ctx
        .db
        .with_snapshot(|s| s.characters.get(&target_cid).map(|c| c.corporation_id))
        .unwrap_or(0);
    let completed_jobs: Vec<(i64, i64, i64, i64, u32)> = ctx.db.with_mut_snapshot(|snap| {
        let mut matched = Vec::new();
        for job in snap.industry_jobs.values_mut() {
            if !matches!(job.status.as_str(), "Active" | "Ready") {
                continue;
            }
            let matches = match target_job {
                Some(jid) => job.job_id == jid,
                None => job.installer_id == target_cid || job.installer_id == corp_id,
            };
            if matches {
                job.status = "Ready".into();
                job.start_unix = now.saturating_sub(job.duration_seconds.max(1));
                matched.push((job.job_id, job.installer_id, job.blueprint_item_id, job.runs));
            }
        }
        matched.sort_unstable_by_key(|(jid, _, _, _)| *jid);
        matched
            .into_iter()
            .map(|(jid, installer_id, bp_iid, runs)| {
                let owner_id = load_job_cost_meta(snap, jid)
                    .map(|m| m.owner_id)
                    .filter(|&id| id > 0)
                    .unwrap_or(installer_id);
                (jid, installer_id, owner_id, bp_iid, runs)
            })
            .collect()
    });
    for (jid, installer_id, owner_id, bp_iid, runs) in &completed_jobs {
        emit_industry_job(
            ctx, *installer_id, *owner_id, *jid, *bp_iid, 3, *runs as i64,
        );
        if target_cid != *installer_id {
            emit_industry_job(
                ctx, target_cid, *owner_id, *jid, *bp_iid, 3, *runs as i64,
            );
        }
    }
    let completed_ids: Vec<i64> = completed_jobs.into_iter().map(|(jid, _, _, _, _)| jid).collect();
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("readyJobCount", PyRep::Integer(completed_ids.len() as i64)),
        ("jobIDs", PyRep::List(completed_ids.into_iter().map(PyRep::Integer).collect())),
    ]))
}

/// Registry dispatch target for `/cleartimers` (`#1193`).
pub(crate) fn dispatch_cleartimers_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, caller_cid) = ServerContext::require_character(session)?;
    let parts: Vec<&str> = inv.rest.split_whitespace().collect();
    let (target_cid, rem) =
        resolve_optional_target_char(ctx, caller_cid, &parts, inv.head_lower.as_str())?;
    if let Some(bad_tok) = rem.first() {
        return Err(BridgeRpcError {
            code: "CharacterNotFound".into(),
            message: format!("Character '{bad_tok}' not found for /cleartimers"),
            client_error: None,
        });
    }
    let now_unix = ctx.now_unix();
    crate::router::session_transition::clear_session_change_timer(ctx, target_cid);
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(ch) = snap.characters.get_mut(&target_cid) {
            ch.last_clone_jump_unix = 0;
            ch.jump_fatigue_minutes = 0.0;
            ch.jump_cooldown_until_unix = 0;
            ch.jump_fatigue_until_unix = 0;
        }
        snap.item_custom_names.remove(&(-8_800_000 - target_cid));
    });
    {
        let mut cw = ctx.crimewatch.write().unwrap_or_else(|e| e.into_inner());
        if let Some(pst) = cw.states.get_mut(&target_cid) {
            pst.weapon_timer_until_unix = 0;
            pst.pvp_timer_until_unix = 0;
            pst.suspect_flag_until_unix = 0;
            pst.criminal_flag_until_unix = 0;
            pst.pending_concord_arrival = None;
        }
    }
    let cleared_engagements: Vec<i64> = ctx.db.with_mut_snapshot(|snap| {
        if snap
            .combat_crimewatch_state
            .disapproval_flags
            .contains_key(&target_cid)
        {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .disapproval_flags
                .remove(&target_cid);
        }
        if snap.combat_crimewatch_state.npc_timers.contains_key(&target_cid) {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .npc_timers
                .remove(&target_cid);
        }
        let has_any = snap
            .combat_crimewatch_state
            .limited_engagements
            .contains_key(&target_cid)
            || snap
                .combat_crimewatch_state
                .limited_engagements
                .values()
                .any(|m| m.contains_key(&target_cid));
        if !has_any {
            return Vec::new();
        }
        let le = &mut snap
            .combat_crimewatch_state
            .as_inner_mut()
            .limited_engagements;
        let mut targets: Vec<i64> = le
            .remove(&target_cid)
            .map(|m| m.into_keys().collect())
            .unwrap_or_default();
        for other_map in le.values_mut() {
            other_map.remove(&target_cid);
        }
        le.retain(|_, m| !m.is_empty());
        targets.sort_unstable();
        targets
    });
    if let Some(hooks) = try_character_services_world_sim_hooks(&ctx.sde) {
        (hooks.emit_crimewatch_timer_notifications)(ctx, target_cid, now_unix);
    }
    for target_id in cleared_engagements {
        ctx.emit_typed(
            NotificationTarget::Character(target_cid),
            OnCrimewatchEngagementEnded { other_char_id: target_id },
        );
    }
    ctx.db.with_mut_snapshot(|snap| {
        let cw = &snap.combat_crimewatch_state;
        if cw.crimewatch_timer_states.contains_key(&target_cid)
            || cw.crimewatch_timer_triggered_at.contains_key(&target_cid)
        {
            let cw_mut = snap.combat_crimewatch_state.as_inner_mut();
            cw_mut.crimewatch_timer_states.remove(&target_cid);
            cw_mut.crimewatch_timer_triggered_at.remove(&target_cid);
        }
    });
    Ok(PyRep::keyval([
        ("command", PyRep::String(inv.raw.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("cleared", PyRep::Bool(true)),
    ]))
}

/// Legacy test shim delegating directly to Batch 3 registry command handlers (`#1193`).
#[cfg(test)]
pub fn handle_batch3_gm_slash_cmd(
    ctx: &ServerContext,
    caller_cid: i64,
    caller_sys: Option<u32>,
    cmd: &str,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let inv = parse_slash_invocation(cmd)?;
    let sess = SessionState {
        user_id: Some(1),
        character_id: Some(caller_cid),
        solar_system_id: caller_sys,
        ..SessionState::default()
    };
    let res = match inv.head_lower.as_str() {
        "achievements" => dispatch_achievements_slash(ctx, &sess, &inv),
        "chatban" => dispatch_chatban_slash(ctx, &sess, &inv),
        "chatunban" => dispatch_chatunban_slash(ctx, &sess, &inv),
        "campaign" => dispatch_campaign_slash(ctx, &sess, &inv),
        "shutdown" => dispatch_shutdown_slash(ctx, &sess, &inv),
        "fastcheckout" => dispatch_fastcheckout_slash(ctx, &sess, &inv),
        "spawnanomaly" => dispatch_spawnanomaly_slash(ctx, &sess, &inv),
        "fwcapture" => dispatch_fwcapture_slash(ctx, &sess, &inv),
        "advancetime" | "fastforward" | "ff" => {
            exec_advancetime_sync(ctx, caller_cid, &inv).map(|(rep, _, _)| rep)
        }
        "completeskills" | "trainskills" | "finishskills" => {
            dispatch_completeskills_slash(ctx, &sess, &inv)
        }
        "upwelltimer" | "structuretimer" | "finishstructure" => {
            dispatch_upwelltimer_slash(ctx, &sess, &inv)
        }
        "structure" => dispatch_structure_slash(ctx, &sess, &inv),
        "completeindustry" | "finishjobs" | "industrytimer" => {
            dispatch_completeindustry_slash(ctx, &sess, &inv)
        }
        "cleartimers" => dispatch_cleartimers_slash(ctx, &sess, &inv),
        _ => return None,
    };
    match res {
        Err(ref e)
            if e.code == "UnknownSlashCommand"
                && matches!(
                    inv.head_lower.as_str(),
                    "achievements" | "campaign" | "shutdown"
                ) =>
        {
            None
        }
        other => Some(other),
    }
}

/// Fast-forwards a character's in-space `SystemActor` simulation (`fast_forward_clock`), persists any
/// recharged capacitor/shield attributes to `items[ship_id].dynamic_attributes`, and emits
/// `OnCapacitorChange` / `OnModuleAttributeChanges` so client HUD and dogma remain in sync (#1268).
pub(crate) async fn fast_forward_and_sync_space_clock(
    ctx: &ServerContext,
    target_cid: i64,
    explicit_space: Option<(u32, i64)>,
    secs: u64,
) {
    if secs == 0 {
        return;
    }
    let space = explicit_space.or_else(|| {
        if target_cid <= 0 {
            return None;
        }
        ctx.db.with_snapshot(|snap| {
            let ch = snap.characters.get(&target_cid)?;
            if ch.station_id.is_none()
                && ch.structure_id.is_none()
                && ch.solar_system_id > 0
                && ch.active_ship_id > 0
            {
                Some((ch.solar_system_id, ch.active_ship_id))
            } else {
                None
            }
        })
    });
    let Some((sys_id, ship_id)) = space else {
        return;
    };
    if sys_id == 0 || ship_id <= 0 {
        return;
    }

    let Some(sys_h) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let pre_cs = sys_h.get_combat_state(ship_id).await.ok().flatten();
    let _ = sys_h.fast_forward_clock(ship_id, secs).await;
    let Some(post_cs) = sys_h.get_combat_state(ship_id).await.ok().flatten() else {
        return;
    };

    let cap_changed = pre_cs
        .as_ref()
        .is_none_or(|pre| (post_cs.capacitor - pre.capacitor).abs() > 1e-6);
    let shield_changed = pre_cs
        .as_ref()
        .is_none_or(|pre| (post_cs.shield_hp - pre.shield_hp).abs() > 1e-6);

    let mut attr_updates: Vec<(u16, f64)> = Vec::with_capacity(2);
    if cap_changed && post_cs.max_capacitor > 0.0 {
        attr_updates.push((18_u16, post_cs.capacitor.clamp(0.0, post_cs.max_capacitor)));
    }
    if shield_changed && post_cs.max_shield_hp > 0.0 {
        attr_updates.push((
            eve_sde::attr_ids::SHIELD_CHARGE,
            post_cs.shield_hp.clamp(0.0, post_cs.max_shield_hp),
        ));
    }
    if !attr_updates.is_empty() {
        let _ = crate::domain::items::set_item_dynamic_attributes_tx(
            ctx,
            "fast_forward_sync_space_clock",
            ship_id,
            &attr_updates,
            false,
            Some(sys_id),
        );
    }

    let notify_cid = if target_cid > 0 {
        target_cid
    } else {
        ctx.db.with_snapshot(|snap| {
            snap.characters
                .values()
                .find(|c| {
                    c.active_ship_id == ship_id
                        && c.solar_system_id == sys_id
                        && c.station_id.is_none()
                        && c.structure_id.is_none()
                })
                .map(|c| c.character_id)
                .unwrap_or(0)
        })
    };
    if notify_cid > 0 {
        if cap_changed && post_cs.max_capacitor > 0.0 {
            let _ = ctx.notify_ship_capacitor_change(
                notify_cid,
                ship_id,
                post_cs.capacitor,
                post_cs.max_capacitor,
                pre_cs.as_ref().map(|c| c.capacitor),
            );
        }
        if shield_changed && post_cs.max_shield_hp > 0.0 {
            let now_ft = ctx.now_system_sim_filetime_ticks_for_ship(notify_cid, ship_id);
            let old_shield = pre_cs
                .as_ref()
                .map(|c| c.shield_hp)
                .unwrap_or(post_cs.shield_hp);
            ctx.emit_typed(
                NotificationTarget::Character(notify_cid),
                crate::router::notify_registry::OnModuleAttributeChanges {
                    changes: PyRep::List(vec![PyRep::Tuple(vec![
                        PyRep::String("OnModuleAttributeChange".into()),
                        PyRep::Integer(notify_cid),
                        PyRep::Integer(ship_id),
                        PyRep::Integer(i64::from(eve_sde::attr_ids::SHIELD_CHARGE)),
                        PyRep::Integer(now_ft),
                        PyRep::Real(post_cs.shield_hp),
                        PyRep::Real(old_shield),
                        PyRep::None,
                    ])]),
                },
            );
        }
    }
}

#[cfg(test)]
#[path = "notify_emitters_character_services_tests.rs"]
mod notify_emitters_character_services_tests;


