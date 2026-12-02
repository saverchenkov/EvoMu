//! `agents_missions_helpers` — Helper logic, reward formulas, and resolution for agent missions.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::{
    MissionInstanceStore, MissionKind, MissionState, OwnerNoteRecord, SolarSystemId,
    StandingTransactionRecord, WorldStateSnapshot,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ClientError, PyRep};
use eve_sde::{AgentInfo, MissionTemplate, SdeRegistry, TypeId};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

/// EVE static type IDs referenced across mission briefings, objectives, and in-space agents.
pub const TYPE_SOLAR_SYSTEM: i64 = 5;
pub const TYPE_AGENT_IN_SPACE: u32 = 24;
pub const TYPE_CREDITS: i64 = 29;
pub const TYPE_TRITANIUM: TypeId = 34;
pub const TYPE_DEFAULT_STATION: i64 = 1529;
pub const TYPE_DEFAULT_PIRATE_TAG: TypeId = 17_202;

/// Canonical V24 EVE `agentTypeID` values (`sde_agents.agent_type_id`).
pub const AGENT_TYPE_BASIC: u32 = 2;
pub const AGENT_TYPE_TUTORIAL: u32 = 3;
pub const AGENT_TYPE_RESEARCH: u32 = 4;
pub const AGENT_TYPE_CONCORD_DATA_CENTER: u32 = 5;
pub const AGENT_TYPE_GENERIC_STORYLINE: u32 = 6;
pub const AGENT_TYPE_STORYLINE: u32 = 7;
pub const AGENT_TYPE_EVENT_COSMOS: u32 = 8;
pub const AGENT_TYPE_FACTIONAL_WARFARE: u32 = 9;
pub const AGENT_TYPE_EPIC_ARC: u32 = 10;
pub const AGENT_TYPE_AURA: u32 = 11;
pub const AGENT_TYPE_CAREER: u32 = 12;
pub const AGENT_TYPE_HERALDRY: u32 = 13;

/// Canonical V24 EVE NPC corporation `divisionID` values (`sde_agents.division_id`).
pub const DIVISION_RESEARCH: u32 = 18;
pub const DIVISION_DISTRIBUTION: u32 = 22;
pub const DIVISION_MINING: u32 = 23;
pub const DIVISION_SECURITY: u32 = 24;
pub const DIVISION_HERALDRY: u32 = 37;

/// R&D agent prerequisite and research-point skill type IDs.
pub const SKILL_SCIENCE: TypeId = 3402;
pub const SKILL_MECHANICS: TypeId = 3392;
pub const SKILL_POWER_GRID_MANAGEMENT: TypeId = 3413;
pub const SKILL_CPU_MANAGEMENT: TypeId = 3426;
pub const SKILL_RESEARCH_PROJECT_MANAGEMENT: TypeId = 12179;
pub const SKILL_NEGOTIATION: TypeId = 3356;

/// Default EVE Online mission offer and accepted expiration windows (7 days).
pub const DEFAULT_MISSION_OFFER_DURATION_SECS: u64 = 7 * 86_400;
pub const DEFAULT_MISSION_ACCEPT_DURATION_SECS: u64 = 7 * 86_400;

/// Returns the offer expiration window in seconds for a mission offer.
pub fn mission_offer_duration_secs(_kind: MissionKind, _is_storyline: bool) -> u64 {
    DEFAULT_MISSION_OFFER_DURATION_SECS
}

/// Returns the accepted mission completion window in seconds.
pub fn mission_accept_duration_secs(_kind: MissionKind) -> u64 {
    DEFAULT_MISSION_ACCEPT_DURATION_SECS
}

/// Canonical V24 `agentMgr.DoAction` dialogue button / action IDs (`1..=19`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub(crate) enum AgentDialogueAction {
    ViewMission = 1,
    RequestMission = 2,
    Accept = 3,
    AcceptChoice = 4,
    AcceptRemotely = 5,
    Complete = 6,
    CompleteRemotely = 7,
    Continue = 8,
    Decline = 9,
    Defer = 10,
    Quit = 11,
    StartResearch = 12,
    CancelResearch = 13,
    BuyDatacores = 14,
    LocateCharacter = 15,
    LocateAccept = 16,
    LocateReject = 17,
    Yes = 18,
    No = 19,
}

impl AgentDialogueAction {
    pub(crate) const fn try_from_i64(value: i64) -> Option<Self> {
        match value {
            1 => Some(Self::ViewMission),
            2 => Some(Self::RequestMission),
            3 => Some(Self::Accept),
            4 => Some(Self::AcceptChoice),
            5 => Some(Self::AcceptRemotely),
            6 => Some(Self::Complete),
            7 => Some(Self::CompleteRemotely),
            8 => Some(Self::Continue),
            9 => Some(Self::Decline),
            10 => Some(Self::Defer),
            11 => Some(Self::Quit),
            12 => Some(Self::StartResearch),
            13 => Some(Self::CancelResearch),
            14 => Some(Self::BuyDatacores),
            15 => Some(Self::LocateCharacter),
            16 => Some(Self::LocateAccept),
            17 => Some(Self::LocateReject),
            18 => Some(Self::Yes),
            19 => Some(Self::No),
            _ => None,
        }
    }

    pub(crate) const fn as_i64(self) -> i64 {
        self as i64
    }

    pub(crate) const fn is_special(self) -> bool {
        matches!(
            self,
            Self::StartResearch
                | Self::CancelResearch
                | Self::BuyDatacores
                | Self::LocateCharacter
                | Self::LocateAccept
                | Self::LocateReject
                | Self::Yes
                | Self::No
        )
    }
}

/// Resolves a character's active solar system ID from the session, falling back to the
/// persisted character row when the session has not cached `solar_system_id`.
pub(crate) fn resolve_character_solar_system_id(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
) -> Option<u32> {
    session.solar_system_id.or_else(|| {
        ctx.db
            .with_snapshot(|snap| snap.characters.get(&char_id).map(|c| c.solar_system_id))
    })
}

/// Shared remote accept/completion eligibility rule: storyline missions, Data Center / COSMOS
/// special agents, and Anomic Burner encounters may be accepted or completed remotely (when no
/// physical item turn-in is required for completion).
pub(crate) fn is_mission_remote_eligible(
    agent_info: &AgentInfo,
    tmpl: Option<&MissionTemplate>,
    is_anomic_burner: bool,
) -> bool {
    is_storyline_agent_type(agent_info.agent_type_id)
        || tmpl.is_some_and(is_storyline_template)
        || matches!(
            agent_info.agent_type_id,
            AGENT_TYPE_CONCORD_DATA_CENTER | AGENT_TYPE_EVENT_COSMOS
        )
        || is_anomic_burner
}

/// Resolves the canonical initial encounter wave count, wave NPC type list, and objective text
/// once at offer time so offer and accept never disagree on wave size or ship pool.
///
/// When a Wiki deadspace layout exists for `tmpl.dungeon_id`, `wave_tids` stays empty so
/// `agents_missions_dungeon` materializes the multi-room Wiki dungeon verbatim while reporting
/// its exact initial NPC count.
pub(crate) fn resolve_initial_encounter_wave(
    ctx: &ServerContext,
    tmpl: &MissionTemplate,
    agent_info: &AgentInfo,
    target_sys: u32,
) -> (u32, Vec<TypeId>, String) {
    let enc = resolve_security_mission_encounter(ctx, tmpl, agent_info, target_sys);
    let wiki_count = tmpl
        .dungeon_id
        .filter(|&d| d > 0)
        .and_then(|sde_did| {
            super::agents_missions_dungeon::count_wiki_dungeon_initial_npcs(
                ctx,
                target_sys,
                sde_did,
                &tmpl.title,
            )
        });
    if let Some(wiki_cnt) = wiki_count {
        return (wiki_cnt.max(1), Vec::new(), enc.objective_text);
    }
    let count = enc.wave_npc_count.max(1) as usize;
    let pool = enc.npc_type_ids.as_slice();
    let mut wave_tids = Vec::with_capacity(count);
    for i in 0..count {
        let tid = if !pool.is_empty() {
            pool[i % pool.len()]
        } else {
            resolve_mission_npc_type(ctx)
        };
        wave_tids.push(tid);
    }
    (count as u32, wave_tids, enc.objective_text)
}

/// Maps an internal [`eve_db::MissionInstanceStore`] invariant error into a typed [`BridgeRpcError`].
pub fn mission_store_rpc_err(err: impl std::fmt::Display) -> BridgeRpcError {
    let msg = err.to_string();
    BridgeRpcError::with_client_error("MissionStoreError", msg.clone(), ClientError::CustomInfo(msg))
}

pub fn parse_mission_id(args: &[PyRep]) -> Result<u32, BridgeRpcError> {
    let raw = args.first().and_then(|a| a.as_i64()).ok_or_else(|| BridgeRpcError {
        code: "InvalidMissionId".into(),
        message: "mission_id argument is required".into(),
        client_error: None,
    })?;
    u32::try_from(raw).map_err(|_| BridgeRpcError {
        code: "InvalidMissionId".into(),
        message: format!("mission_id {raw} is out of valid u32 range"),
        client_error: None,
    })
}

pub fn is_storyline_template(tmpl: &eve_sde::MissionTemplate) -> bool {
    if tmpl
        .content_template
        .as_deref()
        .is_some_and(|ct| ct.contains("Storyline"))
    {
        return true;
    }
    let t = tmpl.title.to_lowercase();
    t.contains("storyline") || t.contains("important") || t.contains("materials for war")
}

pub fn is_storyline_agent_type(agent_type_id: u32) -> bool {
    matches!(
        agent_type_id,
        AGENT_TYPE_GENERIC_STORYLINE | AGENT_TYPE_STORYLINE
    )
}

pub fn is_unsupported_direct_agent_type(agent_type_id: u32) -> bool {
    matches!(agent_type_id, AGENT_TYPE_AURA | AGENT_TYPE_CAREER)
}

pub fn is_rnd_agent(agent: &eve_sde::AgentInfo) -> bool {
    agent.agent_type_id == AGENT_TYPE_RESEARCH
}

pub fn is_fw_agent(agent: &eve_sde::AgentInfo) -> bool {
    matches!(
        agent.corporation_id,
        1000121 | 1000147 | 1000085 | 1000009 | 1000179 | 1000180 | 1000181 | 1000182
    )
}

/// Returns `true` when `title` names an Anomic / Burner encounter mission.
pub(crate) fn is_anomic_burner_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("anomic") || lower.contains("burner")
}

pub fn rnd_tritanium_required_qty(agent_level: u8) -> i32 {
    // Scaled by agent level: Level 1: 300, Level 2: 900, Level 3: 2700, Level 4: 8100, Level 5: 24300
    let lvl = agent_level.clamp(1, 5) as u32;
    300 * 3_i32.pow(lvl - 1)
}

pub fn mission_bonus_duration(agent_level: u8) -> u64 {
    // Bonus timer of 10 min (600s) to 6 h (21,600s)
    let dur = match agent_level {
        1 => 1_800,  // 30 min
        2 => 3_600,  // 1 hour
        3 => 7_200,  // 2 hours
        4 => 14_400, // 4 hours
        _ => 21_600, // 6 hours
    };
    dur.clamp(600, 21_600)
}

pub fn mission_matches_agent_pool(
    tmpl: &eve_sde::MissionTemplate,
    agent: &eve_sde::AgentInfo,
) -> bool {
    if is_storyline_template(tmpl) {
        return false;
    }
    let ct = tmpl.content_template.as_deref().unwrap_or_default();
    if ct.contains("EpicArc") && agent.agent_type_id != AGENT_TYPE_EPIC_ARC {
        return false;
    }
    let title_lc = tmpl.title.to_lowercase();
    if (title_lc.contains("anomic") || title_lc.contains("burner")) && agent.level < 4 {
        return false;
    }
    match agent.agent_type_id {
        AGENT_TYPE_EPIC_ARC => ct.contains("EpicArc"),
        AGENT_TYPE_RESEARCH => ct.contains("Research"),
        AGENT_TYPE_HERALDRY => ct.contains("Heraldry") || ct.contains("BasicKill"),
        AGENT_TYPE_CAREER => {
            ct.contains("BasicKill") || ct.contains("BasicCourier") || ct.contains("BasicMining")
        }
        AGENT_TYPE_CONCORD_DATA_CENTER | AGENT_TYPE_EVENT_COSMOS => {
            ct.contains("BasicKill") || ct.contains("BasicCourier") || ct.contains("BasicTrade")
        }
        AGENT_TYPE_AURA => false,
        _ => match agent.division_id {
            DIVISION_RESEARCH => ct.contains("Research") || tmpl.is_courier,
            DIVISION_DISTRIBUTION => ct.contains("BasicCourier"),
            DIVISION_MINING => ct.contains("BasicMining") || title_lc.contains("mining"),
            DIVISION_SECURITY => ct.contains("BasicKill"),
            DIVISION_HERALDRY => ct.contains("Heraldry") || ct.contains("BasicKill"),
            _ => ct.contains("BasicKill") || ct.contains("BasicCourier"),
        },
    }
}

/// Level- and dungeon-difficulty-aware variant of [`mission_matches_agent_pool`].
/// Enforces `sde.dungeons[dungeon_id].difficulty == agent.level` for dungeon-backed
/// regular missions, while permitting L4+ agents (`agent.level >= 4`) to draw difficulty-5
/// `"Anomic"` / `"Burner"` missions.
pub fn mission_matches_agent_pool_with_sde(
    sde: &eve_sde::SdeRegistry,
    tmpl: &eve_sde::MissionTemplate,
    agent: &eve_sde::AgentInfo,
) -> bool {
    if !mission_matches_agent_pool(tmpl, agent) {
        return false;
    }
    if is_anomic_burner_title(&tmpl.title) {
        return agent.level >= 4;
    }
    let dungeon_diff = tmpl
        .dungeon_id
        .and_then(|did| sde.dungeons.get(&did))
        .and_then(|d| d.difficulty)
        .and_then(|d| u8::try_from(d).ok())
        .filter(|&d| (1..=5).contains(&d));
    dungeon_diff.is_none_or(|diff| diff == agent.level.clamp(1, 5))
}

pub fn resolve_fw_warzone_system(agent_corp_id: i64) -> u32 {
    // Selects a canonical FW warzone system appropriate for militia
    match agent_corp_id {
        1000121 | 1000181 => 30002062, // Federal Defense Union -> Onnamon
        1000147 | 1000179 => 30002097, // 24th Imperial Crusade -> Mehatoor
        1000085 | 1000182 => 30002098, // Tribal Liberation Force -> Amo
        1000009 | 1000180 => 30002061, // State Protectorate -> Pynekoh
        _ => 30002062,
    }
}

pub fn resolve_agent_and_corp_for_system(
    ctx: &ServerContext,
    char_id: i64,
    sys_id: u32,
    station_id: Option<i64>,
    is_storyline: bool,
) -> (i64, i64) {
    let preferred_station = station_id.or_else(|| {
        ctx.db
            .get_character(char_id)
            .ok()
            .map(|ch| ch.home_station_id)
    });
    resolve_agent_and_corp_for_system_with_preferred_station(
        ctx,
        sys_id,
        preferred_station,
        is_storyline,
    )
}

pub fn resolve_agent_and_corp_for_system_with_preferred_station(
    ctx: &ServerContext,
    sys_id: u32,
    preferred_station: Option<i64>,
    is_storyline: bool,
) -> (i64, i64) {
    let cur_sys = ctx.sde.solar_systems.get(&sys_id);
    let cur_constellation = cur_sys.map(|s| s.constellation_id);
    let cur_region = cur_sys.map(|s| s.region_id);
    let primary_corp = cur_sys
        .and_then(|s| {
            preferred_station
                .and_then(|sid| s.stations.iter().find(|st| st.station_id == sid))
                .or_else(|| s.stations.first())
        })
        .map(|st| st.owner_corporation_id)
        .or_else(|| ctx.sde.npc_corporations.keys().copied().min())
        .unwrap_or(0);

    let agent = if is_storyline {
        ctx.sde
            .agents
            .values()
            .filter(|a| a.solar_system_id == Some(sys_id) && is_storyline_agent_type(a.agent_type_id))
            .min_by_key(|a| a.agent_id)
            .or_else(|| {
                ctx.sde.agents.values().filter(|a| {
                    a.corporation_id == primary_corp && is_storyline_agent_type(a.agent_type_id)
                }).min_by_key(|a| a.agent_id)
            })
            .or_else(|| {
                ctx.sde.agents.values().filter(|a| {
                    is_storyline_agent_type(a.agent_type_id)
                        && a.solar_system_id.and_then(|s| ctx.sde.solar_systems.get(&s)).map(|s| s.constellation_id)
                            == cur_constellation
                }).min_by_key(|a| a.agent_id)
            })
            .or_else(|| {
                ctx.sde.agents.values().filter(|a| {
                    is_storyline_agent_type(a.agent_type_id)
                        && a.solar_system_id.and_then(|s| ctx.sde.solar_systems.get(&s)).map(|s| s.region_id)
                            == cur_region
                }).min_by_key(|a| a.agent_id)
            })
    } else {
        let is_eligible_regular = |a: &eve_sde::AgentInfo| -> bool {
            !is_storyline_agent_type(a.agent_type_id)
                && !is_unsupported_direct_agent_type(a.agent_type_id)
        };
        preferred_station
            .and_then(|sid| {
                ctx.sde.agents.values().filter(|a| {
                    a.solar_system_id == Some(sys_id)
                        && a.station_id == Some(sid)
                        && is_eligible_regular(a)
                }).min_by_key(|a| (a.level, a.agent_id))
            })
            .or_else(|| {
                ctx.sde.agents.values().filter(|a| {
                    a.solar_system_id == Some(sys_id)
                        && a.corporation_id == primary_corp
                        && is_eligible_regular(a)
                }).min_by_key(|a| (a.level, a.agent_id))
            })
            .or_else(|| {
                ctx.sde.agents
                    .values()
                    .filter(|a| a.solar_system_id == Some(sys_id) && is_eligible_regular(a))
                    .min_by_key(|a| (a.level, a.agent_id))
            })
    };

    match agent {
        Some(a) => (a.agent_id, a.corporation_id),
        None => (0, primary_corp),
    }
}

pub fn resolve_mission_npc_type(ctx: &ServerContext) -> u32 {
    let is_l1_frigate_rat = |inv: &eve_sde::InvType| -> bool {
        if !inv
            .default_attributes
            .contains_key(&eve_sde::attr_ids::ENTITY_KILL_BOUNTY)
            || inv.radius < 25.0
        {
            return false;
        }
        let shield = inv
            .default_attributes
            .get(&eve_sde::attr_ids::SHIELD_CAPACITY)
            .copied()
            .unwrap_or(0.0);
        let armor = inv
            .default_attributes
            .get(&eve_sde::attr_ids::ARMOR_HP)
            .copied()
            .unwrap_or(0.0);
        let hull = inv
            .default_attributes
            .get(&eve_sde::attr_ids::HP_STRUCT)
            .copied()
            .unwrap_or(0.0);
        (50.0..=450.0).contains(&(shield + armor + hull))
    };

    let mut group_ids: Vec<u32> = ctx
        .sde
        .npc_spawn_groups
        .values()
        .filter(|sg| sg.ship_class == 1)
        .map(|sg| sg.group_id)
        .collect();
    group_ids.sort_unstable();
    for gid in group_ids {
        if let Some(sg) = ctx.sde.npc_spawn_groups.get(&gid) {
            for &tid in &sg.npc_type_ids {
                if let Some(inv) = ctx.sde.types.get(&tid) {
                    if is_l1_frigate_rat(inv) {
                        return tid;
                    }
                }
            }
        }
    }
    ctx.sde
        .types
        .values()
        .filter(|t| t.category_id == eve_sde::classification::cat_ids::ENTITY && is_l1_frigate_rat(t))
        .map(|t| t.type_id)
        .min()
        .unwrap_or(0)
}

/// Resolves the Connections skill (`Mining Connections = 3893`, `Distribution Connections = 3894`,
/// `Security Connections = 3895`) for an NPC corporation division using V24 SDE division metadata.
pub fn resolve_division_connections_skill(
    ctx: &ServerContext,
    division_id: u32,
) -> Option<eve_db::TypeId> {
    if let Ok(divisions) = ctx.sde.load_npc_corporation_divisions() {
        if let Some(div) = divisions.values().find(|d| d.division_id == division_id) {
            let lower = div.internal_name.to_lowercase();
            if lower.contains("distribution") {
                return Some(3894);
            }
            if lower.contains("mining") {
                return Some(3893);
            }
            if lower.contains("security") {
                return Some(3895);
            }
        }
    }
    match division_id {
        22 | 27 => Some(3894),                    // Distribution Connections
        23 => Some(3893),                         // Mining Connections
        24 | 20 | 21 | 25 | 26 | 28 => Some(3895), // Security Connections
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CharacterMissionRewards {
    pub isk_reward: i64,
    pub lp_reward: i64,
    pub bonus_reward: i64,
}

/// Origin of a mission's base `(ISK, bonus ISK, bonus window, base LP)` definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewardCatalogSource {
    /// Directly calibrated from documented EVE University Wiki mission reward reports.
    WikiCatalog,
    /// Real SDE Heraldry (`Paragon`) LP columns paired with a server-calibrated stipend.
    SdeHeraldryAndDerivedStipend,
    /// Server-calibrated multi-signal reward curve when FSD keeps CCP reward columns server-side.
    DerivedMissionCurve,
}

/// Base (unskilled, security-unadjusted) reward catalog definition for a single mission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissionRewardDefinition {
    pub base_isk: i64,
    pub time_bonus_isk: i64,
    pub time_bonus_window_secs: u64,
    pub base_lp: i64,
    pub base_lp_alpha: i64,
    pub grants_lp: bool,
    pub source: RewardCatalogSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MissionRewardCategory {
    Security,
    Courier,
    Mining,
    Storyline,
    EpicArc,
    Research,
    Career,
    DataCenter,
    Cosmos,
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn stable_mission_seed(mission_id: u32, norm_title: &str) -> u64 {
    let mut h: u64 = 0xCBF2_9CE4_8422_2325 ^ u64::from(mission_id);
    for &b in norm_title.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01B3);
    }
    splitmix64(h ^ (u64::from(mission_id) << 32))
}

fn normalized_mission_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn round_isk_to(amount: i64, step: i64) -> i64 {
    if step <= 1 {
        return amount.max(1);
    }
    (((amount + step / 2) / step) * step).max(step)
}

fn parse_chain_step_ratio(norm_title: &str) -> Option<f64> {
    let start = norm_title.rfind('(')?;
    let end = norm_title[start..].find(')')? + start;
    let inner = norm_title[start + 1..end].trim();
    let (left, right) = inner.split_once(" of ")?;
    let step: u32 = left.trim().parse().ok()?;
    let total: u32 = right.trim().parse().ok()?;
    if total == 0 || step == 0 || step > total {
        return None;
    }
    Some(f64::from(step) / f64::from(total))
}

/// Curated per-mission reward definitions sourced from documented EVE University Wiki mission reports
/// (`wiki:Denial_Of_Reconnaissance`, `wiki:Interstellar_Railroad`, `wiki:Patriotic_Measures`,
/// `wiki:Foreign_Investment`, `wiki:Serpentis_Extravaganza_(Level_3)`, `wiki:The_Sansha_Spies_(Level_4)`,
/// `wiki:Desperate_Maneuvers`, Storyline reports, and SOE / Empire Epic Arc reports) verified against
/// real `sde_missions` IDs and titles.
fn wiki_mission_reward_override(
    mission_id: u32,
    norm_title: &str,
    effective_lvl: u8,
) -> Option<MissionRewardDefinition> {
    let wiki = |lvl: u8, base_isk: i64, time_bonus_isk: i64, win_s: u64, base_lp: i64| {
        (
            Some(lvl),
            MissionRewardDefinition {
                base_isk,
                time_bonus_isk,
                time_bonus_window_secs: win_s.clamp(600, 21_600),
                base_lp,
                base_lp_alpha: if base_lp > 0 { (base_lp / 2).max(1) } else { 0 },
                grants_lp: base_lp > 0,
                source: RewardCatalogSource::WikiCatalog,
            },
        )
    };
    let no_lp_wiki = |base_isk: i64, time_bonus_isk: i64, win_s: u64| {
        (
            None::<u8>,
            MissionRewardDefinition {
                base_isk,
                time_bonus_isk,
                time_bonus_window_secs: win_s.clamp(600, 21_600),
                base_lp: 0,
                base_lp_alpha: 0,
                grants_lp: false,
                source: RewardCatalogSource::WikiCatalog,
            },
        )
    };

    let (canon_lvl, def) = match (mission_id, norm_title) {
        // Regular L1-L4 Security missions (`BasicKillMission`)
        (13777, "denial of reconnaissance") => wiki(1, 67_000, 64_000, 3_600, 73),
        (13492, "interstellar railroad (3 of 4)") => wiki(1, 14_000, 9_000, 3_600, 14),
        (13493, "interstellar railroad (4 of 4)") => wiki(1, 15_000, 16_000, 3_600, 19),
        (13514, "patriotic measures (4 of 5)") => wiki(1, 29_000, 37_000, 3_840, 35),
        (4886, "foreign investment") => wiki(2, 82_000, 75_000, 5_400, 113),
        (1140, "serpentis extravaganza") => wiki(3, 692_000, 799_000, 10_800, 1_829),
        (900, "the sansha spies") => wiki(4, 358_000, 510_000, 14_400, 1_979),
        (13741, "desperate maneuvers") => wiki(4, 2_600_000, 2_800_000, 21_600, 13_202),
        // Regular L1 Courier missions (`BasicCourierMission`)
        (13491, "interstellar railroad (2 of 4)") => wiki(1, 20_000, 20_000, 3_600, 21),
        (13512, "patriotic measures (2 of 5)") => wiki(1, 24_000, 25_000, 2_640, 23),
        // Storyline missions (`grants_lp = false` per `wiki:Loyalty_Points`)
        (1872, "the audesder war effort, hand in the voucher (1 of 8)") => {
            no_lp_wiki(298_000, 289_000, 2_880)
        }
        (2056, "civilian pullout") => no_lp_wiki(730_000, 761_000, 14_400),
        (1900, "civilian pullout - more civilians to evacuate") => {
            no_lp_wiki(759_000, 802_000, 14_340)
        }
        (2825, "courier gone missing (1 of 2)") => no_lp_wiki(15_000_000, 10_000_000, 10_800),
        (2570, "heads of management (1 of 2)") => no_lp_wiki(10_000_000, 6_000_000, 21_600),
        (15219, "soothe the salvage beast") => no_lp_wiki(1_950_000, 2_300_000, 14_700),
        // Epic Arc missions (`grants_lp = false` per `wiki:Loyalty_Points`)
        (14117, "a beacon beckons") => no_lp_wiki(100_000, 169_000, 3_600),
        (14118, "agent inquiry") => no_lp_wiki(100_000, 178_500, 3_600),
        (14135, "an economy under threat") => no_lp_wiki(100_000, 131_000, 3_600),
        (14390, "burning down the hive") => no_lp_wiki(150_000, 210_500, 3_600),
        (14406, "a call to trial") => no_lp_wiki(200_000, 39_000, 3_600),
        (14511, "an honorable betrayal") => no_lp_wiki(300_000, 1_000_000, 21_600),
        (14597, "almost unmasked") => no_lp_wiki(300_000, 1_500_000, 21_600),
        (14607, "a general's best friend") => no_lp_wiki(5_000_000, 1_000_000, 21_600),
        (14821, "a different kind of director") => no_lp_wiki(5_000_000, 1_000_000, 21_600),
        (14851, "a demonstration") => no_lp_wiki(6_000_000, 1_000_000, 21_600),
        (14946, "carry on") => no_lp_wiki(10_000_000, 1_000_000, 21_600),
        _ => return None,
    };
    if canon_lvl.is_some_and(|lvl| effective_lvl != lvl) {
        return None;
    }
    Some(def)
}

/// DERIVED: Server-calibrated Anomic Burner mission rewards anchored to L4 Burner dungeon
/// difficulty 5 and the `wiki:Anomic_missions` bounty tiers (Agent/Team 5M bounty tier vs Base 13M-22M tier),
/// since FSD omits CCP server ISK/LP/bonus columns.
fn derived_anomic_burner_rewards(
    mission_id: u32,
    norm_title: &str,
    effective_lvl: u8,
) -> Option<MissionRewardDefinition> {
    if effective_lvl < 4 {
        return None;
    }
    let mk = |base_isk: i64, time_bonus_isk: i64, win_s: u64, base_lp: i64| {
        MissionRewardDefinition {
            base_isk,
            time_bonus_isk,
            time_bonus_window_secs: win_s,
            base_lp,
            base_lp_alpha: (base_lp / 2).max(1),
            grants_lp: true,
            source: RewardCatalogSource::DerivedMissionCurve,
        }
    };
    let named = match mission_id {
        // Anomic Agent (pirate frigate pockets)
        16087 if norm_title == "anomic agent" => Some(mk(3_350_000, 1_920_000, 7_200, 8_750)),
        16089 if norm_title == "anomic agent" => Some(mk(2_950_000, 1_680_000, 7_200, 7_900)),
        16090 if norm_title == "anomic agent" => Some(mk(3_200_000, 1_840_000, 7_200, 8_400)),
        16091 if norm_title == "anomic agent" => Some(mk(3_050_000, 1_760_000, 7_200, 8_150)),
        16092 if norm_title == "anomic agent" => Some(mk(3_450_000, 1_980_000, 7_200, 8_900)),
        // Anomic Team (assault frigate + logi pockets)
        16093 if norm_title == "anomic team" => Some(mk(3_400_000, 1_950_000, 7_200, 9_000)),
        16094 if norm_title == "anomic team" => Some(mk(3_550_000, 2_050_000, 7_200, 9_300)),
        16095 if norm_title == "anomic team" => Some(mk(3_680_000, 2_120_000, 7_200, 9_550)),
        16096 if norm_title == "anomic team" => Some(mk(3_820_000, 2_210_000, 7_200, 9_800)),
        // Anomic Base (cruiser/battlecruiser burner bases)
        16152 if norm_title == "anomic base" => Some(mk(5_600_000, 2_850_000, 10_800, 13_500)),
        16153 if norm_title == "anomic base" => Some(mk(4_900_000, 2_450_000, 10_800, 12_000)),
        16154 if norm_title == "anomic base" => Some(mk(6_200_000, 3_150_000, 10_800, 14_500)),
        16168 if norm_title == "anomic base" => Some(mk(4_400_000, 2_250_000, 10_800, 11_000)),
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    if norm_title.contains("anomic") || norm_title.contains("burner") {
        let seed = stable_mission_seed(mission_id, norm_title);
        let (base_isk, base_lp, win_s) = if norm_title.contains("base") {
            let isk = round_isk_to(4_300_000 + ((seed % 20) as i64) * 95_000, 1_000);
            let lp = 10_800 + ((splitmix64(seed ^ 17) % 38) as i64) * 100;
            (isk, lp, 10_800_u64)
        } else {
            let isk = round_isk_to(2_950_000 + ((seed % 18) as i64) * 50_000, 1_000);
            let lp = 7_800 + ((splitmix64(seed ^ 17) % 21) as i64) * 100;
            (isk, lp, 7_200_u64)
        };
        let bonus_pct = 54 + ((seed >> 12) % 16) as i64;
        return Some(mk(
            base_isk,
            round_isk_to(base_isk * bonus_pct / 100, 1_000),
            win_s,
            base_lp,
        ));
    }
    None
}

/// DERIVED: Combines real SDE Heraldry (`Paragon`) LP columns (`lp_omega`, `lp_alpha`) with a
/// server-calibrated hull-tier ISK stipend and bonus timer since FSD omits Paragon ISK columns.
fn resolve_heraldry_reward_definition(
    mission_id: u32,
    tmpl: &eve_sde::MissionTemplate,
    norm_title: &str,
) -> MissionRewardDefinition {
    let seed = stable_mission_seed(mission_id, norm_title);
    let base_lp = if tmpl.lp_omega > 0 { tmpl.lp_omega } else { 2_000 };
    let base_lp_alpha = if tmpl.lp_alpha > 0 {
        tmpl.lp_alpha
    } else {
        (base_lp / 10).max(1)
    };
    let lp_span = (base_lp - 1_500).clamp(0, 3_500);
    let base_isk = round_isk_to(115_000 + lp_span * 28 + ((seed % 17) as i64) * 2_500, 500);
    let bonus_pct = 62 + ((seed >> 10) % 33) as i64;
    let time_bonus_isk = round_isk_to(base_isk * bonus_pct / 100, 500);
    let win_mins = 40 + ((seed >> 20) % 45);
    MissionRewardDefinition {
        base_isk,
        time_bonus_isk,
        time_bonus_window_secs: (win_mins * 60).clamp(1_800, 5_400),
        base_lp,
        base_lp_alpha,
        grants_lp: true,
        source: RewardCatalogSource::SdeHeraldryAndDerivedStipend,
    }
}

fn classify_reward_category(
    tmpl: Option<&eve_sde::MissionTemplate>,
    norm_title: &str,
    agent_info: Option<&eve_sde::AgentInfo>,
) -> MissionRewardCategory {
    let ct = tmpl
        .and_then(|t| t.content_template.as_deref())
        .unwrap_or_default();
    if ct.contains("EpicArc") || agent_info.is_some_and(|a| a.agent_type_id == AGENT_TYPE_EPIC_ARC)
    {
        return MissionRewardCategory::EpicArc;
    }
    if tmpl.is_some_and(is_storyline_template)
        || agent_info.is_some_and(|a| is_storyline_agent_type(a.agent_type_id))
    {
        return MissionRewardCategory::Storyline;
    }
    if agent_info.is_some_and(|a| a.agent_type_id == AGENT_TYPE_CAREER) {
        return MissionRewardCategory::Career;
    }
    if agent_info.is_some_and(|a| a.agent_type_id == AGENT_TYPE_CONCORD_DATA_CENTER) {
        return MissionRewardCategory::DataCenter;
    }
    if agent_info.is_some_and(|a| a.agent_type_id == AGENT_TYPE_EVENT_COSMOS) {
        return MissionRewardCategory::Cosmos;
    }
    if ct.contains("Research") || agent_info.is_some_and(is_rnd_agent) {
        return MissionRewardCategory::Research;
    }
    if ct.contains("Mining")
        || norm_title.contains("mining")
        || (!ct.contains("Kill") && agent_info.is_some_and(|a| a.division_id == DIVISION_MINING))
    {
        return MissionRewardCategory::Mining;
    }
    if ct.contains("Trade")
        || ct.contains("Courier")
        || tmpl.is_some_and(|t| t.is_courier)
        || (!ct.contains("Kill") && agent_info.is_some_and(|a| matches!(a.division_id, 22 | 27)))
    {
        return MissionRewardCategory::Courier;
    }
    MissionRewardCategory::Security
}

fn lerp_i64(lo: i64, hi: i64, unit_u64: u64) -> i64 {
    let t = (unit_u64 % 10_000) as f64 / 9_999.0;
    lo + (((hi - lo) as f64) * t).round() as i64
}

/// DERIVED: Server-calibrated per-mission reward curve calibrated to documented EVE mission ranges by
/// `(category, effective_lvl, dungeon_difficulty, chain_step)` using independent per-mission hash lanes
/// for ISK, LP, bonus ratio (intentionally never fixed at 0.50), and bonus timer window (`[600, 21_600]`s,
/// keeping L1 windows strictly `< 7_200`s).
fn derive_mission_reward_definition(
    mission_id: u32,
    tmpl: Option<&eve_sde::MissionTemplate>,
    norm_title: &str,
    category: MissionRewardCategory,
    effective_lvl: u8,
    dungeon_diff: Option<u8>,
    dungeon_arch: Option<u32>,
) -> MissionRewardDefinition {
    let idx = usize::from(effective_lvl.clamp(1, 5)) - 1;
    let (isk_lo, isk_hi, lp_lo, lp_hi, win_lo_m, win_hi_m) = match category {
        MissionRewardCategory::Security => [
            (16_000_i64, 70_000_i64, 18_i64, 92_i64, 25_u64, 75_u64),
            (68_000, 190_000, 88, 310, 45, 110),
            (260_000, 780_000, 540, 2_050, 90, 210),
            (780_000, 2_650_000, 2_250, 8_400, 180, 360),
            (2_400_000, 6_400_000, 8_200, 22_000, 240, 360),
        ][idx],
        MissionRewardCategory::Courier => [
            (18_000, 46_000, 18, 58, 20, 65),
            (54_000, 142_000, 68, 195, 35, 90),
            (180_000, 460_000, 340, 940, 60, 150),
            (540_000, 1_420_000, 1_150, 3_650, 90, 240),
            (1_250_000, 2_750_000, 3_200, 8_200, 120, 300),
        ][idx],
        MissionRewardCategory::Mining => [
            (20_000, 54_000, 22, 72, 25, 75),
            (62_000, 165_000, 84, 245, 45, 100),
            (220_000, 540_000, 440, 1_220, 75, 180),
            (640_000, 1_680_000, 1_520, 4_450, 120, 270),
            (1_450_000, 3_100_000, 4_100, 10_200, 180, 360),
        ][idx],
        MissionRewardCategory::Storyline => [
            (75_000, 185_000, 0, 0, 30, 80),
            (190_000, 480_000, 0, 0, 60, 150),
            (480_000, 1_250_000, 0, 0, 120, 240),
            (1_250_000, 3_600_000, 0, 0, 180, 360),
            (3_100_000, 6_500_000, 0, 0, 240, 360),
        ][idx],
        MissionRewardCategory::EpicArc => [
            (95_000, 235_000, 0, 0, 30, 80),
            (245_000, 610_000, 0, 0, 60, 150),
            (650_000, 1_700_000, 0, 0, 120, 240),
            (1_550_000, 5_200_000, 0, 0, 180, 360),
            (3_500_000, 8_500_000, 0, 0, 240, 360),
        ][idx],
        MissionRewardCategory::Career => (38_000, 92_000, 0, 0, 30, 60),
        MissionRewardCategory::DataCenter => [
            (18_000, 48_000, 0, 0, 30, 60),
            (45_000, 120_000, 0, 0, 30, 90),
            (95_000, 260_000, 0, 0, 60, 120),
            (220_000, 620_000, 0, 0, 60, 180),
            (480_000, 1_150_000, 0, 0, 90, 240),
        ][idx],
        MissionRewardCategory::Cosmos => [
            (55_000, 145_000, 0, 0, 30, 80),
            (160_000, 420_000, 0, 0, 60, 150),
            (420_000, 1_100_000, 0, 0, 120, 240),
            (1_050_000, 2_900_000, 0, 0, 180, 360),
            (2_500_000, 5_600_000, 0, 0, 240, 360),
        ][idx],
        // R&D daily missions double daily Research Points for 1 day and award 0 ISK / 0 LP.
        MissionRewardCategory::Research => (0, 0, 0, 0, 30, 90),
    };

    let seed = stable_mission_seed(mission_id, norm_title)
        ^ u64::from(dungeon_arch.unwrap_or(0)).wrapping_mul(0x9E37_79B1);
    let h_isk = splitmix64(seed ^ 0x9E37_79B9_7F4A_7C15);
    let h_lp = splitmix64(seed ^ 0xBF58_476D_1CE4_E5B9);
    let h_ratio = splitmix64(seed ^ 0x94D0_49BB_1331_11EB);
    let h_win = splitmix64(seed ^ 0xD6E8_FEB8_6659_FD93);

    // Subtle chain-step & dungeon-difficulty weighting keeps multi-part finales and harder dungeons distinct.
    let chain_mult = parse_chain_step_ratio(norm_title).map_or(1.0, |r| 0.90 + 0.25 * r);
    let diff_mult = match dungeon_diff {
        Some(d) if d > effective_lvl => 1.12,
        Some(d) if d < effective_lvl => 0.92,
        _ => 1.0,
    };

    let (base_isk, time_bonus_isk) = if isk_hi <= 0 {
        (0, 0)
    } else {
        let step = if isk_hi <= 100_000 { 500 } else { 1_000 };
        let raw_isk =
            ((lerp_i64(isk_lo, isk_hi, h_isk) as f64) * chain_mult * diff_mult).round() as i64;
        let base = round_isk_to(raw_isk.clamp(isk_lo, isk_hi.saturating_mul(5) / 4), step);

        // Bonus ratio spans [64%, 128%] (never flat 50%).
        let bonus_pct = 64 + (h_ratio % 65) as i64;
        let bonus = round_isk_to(base * bonus_pct / 100, step);
        (base, bonus)
    };

    let win_span = (win_hi_m - win_lo_m).max(1);
    let win_mins = win_lo_m + (h_win % (win_span + 1));
    let max_win_secs = if effective_lvl == 1 || category == MissionRewardCategory::Career {
        5_400
    } else {
        21_600
    };
    let time_bonus_window_secs = (win_mins * 60).clamp(600, max_win_secs);

    let grants_lp = lp_hi > 0;
    let (base_lp, base_lp_alpha) = if !grants_lp {
        (0, 0)
    } else if let Some(t) = tmpl.filter(|t| t.lp_omega > 0) {
        let alpha = if t.lp_alpha > 0 {
            t.lp_alpha
        } else {
            (t.lp_omega / 2).max(1)
        };
        (t.lp_omega, alpha)
    } else {
        let raw_lp = ((lerp_i64(lp_lo, lp_hi, h_lp) as f64) * chain_mult * diff_mult).round() as i64;
        let omega = raw_lp.clamp(lp_lo, lp_hi.saturating_mul(5) / 4).max(1);
        (omega, (omega / 2).max(1))
    };

    MissionRewardDefinition {
        base_isk,
        time_bonus_isk,
        time_bonus_window_secs,
        base_lp,
        base_lp_alpha,
        grants_lp,
        source: RewardCatalogSource::DerivedMissionCurve,
    }
}

/// Resolves the per-mission base `(ISK, time_bonus_isk, time_bonus_window_secs, base_lp)` definition
/// from curated EVE Wiki entries, real SDE Heraldry LP columns, or calibrated multi-signal curves.
pub fn resolve_mission_reward_definition(
    ctx: &ServerContext,
    char_id: i64,
    agent_id: i64,
    mission_id: u32,
) -> MissionRewardDefinition {
    let tmpl = ctx.sde.missions.get(&mission_id);
    let agent_info = ctx.sde.agents.get(&agent_id);
    let offered_lvl = ctx.db.with_snapshot(|snap| {
        snap.missions
            .get_by_character_template(char_id, mission_id)
            .and_then(|m| m.offered_level)
    });
    let dungeon = tmpl
        .and_then(|t| t.dungeon_id)
        .and_then(|did| ctx.sde.dungeons.get(&did));
    let dungeon_diff = dungeon
        .and_then(|d| d.difficulty)
        .and_then(|d| u8::try_from(d).ok())
        .filter(|&d| (1..=5).contains(&d));
    let is_storyline_or_epic = agent_info.is_some_and(|a| {
        is_storyline_agent_type(a.agent_type_id) || a.agent_type_id == AGENT_TYPE_EPIC_ARC
    })
        || tmpl.is_some_and(|t| {
            is_storyline_template(t)
                || t.content_template
                    .as_deref()
                    .is_some_and(|ct| ct.contains("EpicArc"))
        });
    let effective_lvl = if is_storyline_or_epic {
        offered_lvl
            .or(dungeon_diff)
            .or_else(|| agent_info.map(|a| a.level))
            .unwrap_or(1)
            .clamp(1, 5)
    } else {
        match (offered_lvl, agent_info.map(|a| a.level)) {
            (Some(ol), Some(al)) => ol.min(al).clamp(1, 5),
            (Some(ol), None) => ol.clamp(1, 5),
            (None, Some(al)) => al.clamp(1, 5),
            (None, None) => dungeon_diff.unwrap_or(1).clamp(1, 5),
        }
    };

    let norm_title = tmpl
        .map(|t| normalized_mission_title(&t.title))
        .unwrap_or_default();
    let is_heraldry = tmpl.is_some_and(|t| {
        t.content_template
            .as_deref()
            .is_some_and(|ct| ct.contains("Heraldry"))
    }) || agent_info.is_some_and(|a| a.agent_type_id == AGENT_TYPE_HERALDRY);

    let mut def = if let Some(wiki_def) =
        wiki_mission_reward_override(mission_id, &norm_title, effective_lvl)
    {
        let mut out = wiki_def;
        if let Some(t) = tmpl.filter(|t| t.lp_omega > 0 && out.grants_lp) {
            out.base_lp = t.lp_omega;
            out.base_lp_alpha = if t.lp_alpha > 0 {
                t.lp_alpha
            } else {
                (t.lp_omega / 2).max(1)
            };
        }
        out
    } else if is_heraldry {
        if let Some(t) = tmpl {
            resolve_heraldry_reward_definition(mission_id, t, &norm_title)
        } else {
            derive_mission_reward_definition(
                mission_id,
                None,
                &norm_title,
                MissionRewardCategory::Courier,
                effective_lvl,
                dungeon_diff,
                dungeon.and_then(|d| d.archetype_id),
            )
        }
    } else if let Some(anomic_def) =
        derived_anomic_burner_rewards(mission_id, &norm_title, effective_lvl)
    {
        let mut out = anomic_def;
        if let Some(t) = tmpl.filter(|t| t.lp_omega > 0) {
            out.base_lp = t.lp_omega;
            out.base_lp_alpha = if t.lp_alpha > 0 {
                t.lp_alpha
            } else {
                (t.lp_omega / 2).max(1)
            };
        }
        out
    } else {
        let category = classify_reward_category(tmpl, &norm_title, agent_info);
        let capped_diff = dungeon_diff.map(|d| d.min(effective_lvl));
        derive_mission_reward_definition(
            mission_id,
            tmpl,
            &norm_title,
            category,
            effective_lvl,
            capped_diff,
            dungeon.and_then(|d| d.archetype_id),
        )
    };

    // Data Center, COSMOS, Epic Arc, Aura, Career, R&D, and Storyline agents pay 0 LP.
    let is_rnd_mission = agent_info.is_some_and(is_rnd_agent)
        || tmpl.is_some_and(|t| {
            t.content_template
                .as_deref()
                .is_some_and(|ct| ct.contains("Research"))
        });
    let no_lp_agent = agent_info.is_some_and(|a| {
        is_rnd_agent(a)
            || is_storyline_agent_type(a.agent_type_id)
            || matches!(
                a.agent_type_id,
                AGENT_TYPE_CONCORD_DATA_CENTER
                    | AGENT_TYPE_EVENT_COSMOS
                    | AGENT_TYPE_EPIC_ARC
                    | AGENT_TYPE_AURA
                    | AGENT_TYPE_CAREER
            )
    });
    let no_lp_tmpl = tmpl.is_some_and(|t| {
        is_storyline_template(t)
            || t.content_template
                .as_deref()
                .is_some_and(|ct| ct.contains("EpicArc"))
    });
    if is_rnd_mission {
        def.base_isk = 0;
        def.time_bonus_isk = 0;
    }
    if is_rnd_mission || no_lp_agent || no_lp_tmpl {
        def.grants_lp = false;
        def.base_lp = 0;
        def.base_lp_alpha = 0;
    }

    def
}

/// Returns the per-mission bonus completion window in seconds (`[600, 21_600]`).
pub fn mission_bonus_window_secs(
    ctx: &ServerContext,
    char_id: i64,
    agent_id: i64,
    mission_id: u32,
) -> u64 {
    resolve_mission_reward_definition(ctx, char_id, agent_id, mission_id)
        .time_bonus_window_secs
        .clamp(600, 21_600)
}

/// Computes mission rewards `(isk_reward, lp_reward, bonus_reward)` from per-mission reward
/// definitions (`wiki:Missions`, `wiki:Loyalty_Points`), agent solar-system true security
/// (`1.6288 - true_sec`), and character Connections/Negotiation skills
/// (`feat:pve.mission-lp-isk-reward-formula`, `feat:pve.mission-complete`, `plan:E-5`).
pub fn compute_character_mission_rewards(
    ctx: &ServerContext,
    char_id: i64,
    agent_id: i64,
    mission_id: u32,
    sys_id: u32,
) -> CharacterMissionRewards {
    let def = resolve_mission_reward_definition(ctx, char_id, agent_id, mission_id);
    let agent_info = ctx.sde.agents.get(&agent_id);
    let agent_sys_id = agent_info.and_then(|a| a.solar_system_id).unwrap_or(sys_id);
    let true_sec = ctx
        .sde
        .solar_systems
        .get(&agent_sys_id)
        .map(|s| s.security_status)
        .unwrap_or(1.0);

    let conn_skill_id =
        agent_info.and_then(|a| resolve_division_connections_skill(ctx, a.division_id));

    let (is_alpha, neg_lvl, conn_lvl) = ctx.db.with_snapshot(|snap| {
        let alpha = snap
            .characters
            .get(&char_id)
            .is_some_and(|c| c.clone_grade <= 1);
        let sk = snap.skills.get(&char_id);
        let neg = sk.and_then(|m| m.get(&3356)).map_or(0, |s| s.level);
        let conn = conn_skill_id
            .and_then(|sid| sk.and_then(|m| m.get(&sid)))
            .map_or(0, |s| s.level);
        (alpha, neg, conn)
    });

    let sec_factor = (1.6288 - true_sec).max(0.01);
    let conn_factor = 1.0 + 0.10 * (conn_lvl.min(5) as f64);
    let chosen_base_lp = if is_alpha {
        def.base_lp_alpha
    } else {
        def.base_lp
    };
    let lp_reward = if !def.grants_lp {
        0
    } else {
        ((chosen_base_lp as f64) * sec_factor * conn_factor).round() as i64
    };

    let neg_factor = 1.0 + 0.05 * (neg_lvl.min(5) as f64);
    let isk_reward = ((def.base_isk as f64) * neg_factor).round() as i64;
    let bonus_reward = ((def.time_bonus_isk as f64) * neg_factor).round() as i64;

    CharacterMissionRewards {
        isk_reward,
        lp_reward,
        bonus_reward,
    }
}

pub fn resolve_target_agent_id(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    sys_id: u32,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> (i64, bool) {
    resolve_target_agent_id_with_bound(ctx, session, None, char_id, sys_id, args, _kwargs)
}

pub fn resolve_target_agent_id_with_bound(
    ctx: &ServerContext,
    session: &SessionState,
    bound_entry: Option<&crate::router::BoundObjectEntry>,
    char_id: i64,
    sys_id: u32,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> (i64, bool) {
    if let Some(bound_agent) = bound_entry
        .filter(|b| b.service == "agentMgr" && b.object_id > 0)
        .map(|b| b.object_id)
    {
        return (bound_agent, true);
    }
    if let Some(first_val) = args.first().and_then(|a| a.as_i64()) {
        if ctx.sde.agents.contains_key(&first_val) {
            return (first_val, true);
        }
    }
    if let Some(second_val) = args.get(1).and_then(|a| a.as_i64()) {
        if ctx.sde.agents.contains_key(&second_val) {
            return (second_val, true);
        }
    }
    if let Some(bound_agent) = ctx.bound_objects.read().ok().and_then(|map| {
        map.values()
            .filter(|b| {
                b.session_id == session.session_id && b.service == "agentMgr" && b.object_id > 0
            })
            .max_by_key(|b| b.bound_id)
            .map(|b| b.object_id)
    }) {
        return (bound_agent, true);
    }
    let (default_aid, _) =
        resolve_agent_and_corp_for_system(ctx, char_id, sys_id, session.station_id, false);
    (default_aid, false)
}

pub fn resolve_target_mission_id(
    ctx: &ServerContext,
    char_id: i64,
    agent_id: i64,
    expected_state: Option<MissionState>,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Result<u32, BridgeRpcError> {
    if let Some(second_arg) = args.get(1).and_then(|a| a.as_i64()) {
        if let Ok(mid) = u32::try_from(second_arg) {
            if ctx.sde.missions.contains_key(&mid)
                || ctx.db.with_snapshot(|snap| {
                    snap.missions.contains_character_template(char_id, mid)
                        || snap
                            .missions
                            .latest_history_for_character_template(char_id, mid)
                            .is_some()
                })
            {
                return Ok(mid);
            }
        }
    }
    if let Some(first_arg) = args.first().and_then(|a| a.as_i64()) {
        if first_arg > 19 {
            if let Ok(mid) = u32::try_from(first_arg) {
                if ctx.sde.missions.contains_key(&mid)
                    || ctx.db.with_snapshot(|snap| {
                        snap.missions.contains_character_template(char_id, mid)
                            || snap
                                .missions
                                .latest_history_for_character_template(char_id, mid)
                                .is_some()
                    })
                {
                    return Ok(mid);
                }
            }
        }
    }
    let found = ctx.db.with_snapshot(|snap| {
        snap.missions
            .iter_by_character(char_id)
            .filter(|m| {
                (agent_id <= 0 || m.agent_id == agent_id)
                    && expected_state.map_or(m.state.is_active(), |st| m.state == st)
            })
            .map(|m| m.template_id)
            .min()
            .or_else(|| {
                (agent_id <= 0)
                    .then(|| {
                        snap.missions
                            .iter_by_character(char_id)
                            .filter(|m| expected_state.is_none_or(|st| m.state == st))
                            .map(|m| m.template_id)
                            .min()
                    })
                    .flatten()
            })
            .or_else(|| {
                snap.missions
                    .iter_by_character(char_id)
                    .filter(|m| agent_id <= 0 || m.agent_id == agent_id)
                    .map(|m| m.template_id)
                    .min()
            })
    });
    found.ok_or_else(|| BridgeRpcError {
        code: "MissionNotActive".into(),
        message: format!(
            "No matching active mission found for character {char_id} and agent {agent_id}"
        ),
        client_error: None,
    })
}

pub fn reclaim_courier_cargo(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    mission_id: u32,
) {
    let courier_grant = snap
        .missions
        .get_by_character_template(char_id, mission_id)
        .and_then(|m| m.courier().map(|c| (c.granted_item_id, c.granted_qty)));
    if let Some((cid, granted_qty)) = courier_grant {
        // Only run reclaim for courier missions that were actually accepted (R-MSN-RECLAIM-01, R-MSN-MINT-03)
        if cid.is_some() || granted_qty > 0 {
            let tag = format!("courier_cargo:{char_id}:{mission_id}");
            let mut remaining_to_reclaim = granted_qty.max(1);
            let tagged_items: Vec<(i64, i32)> = snap
                .items
                .iter()
                .filter(|(&iid, it)| {
                    it.owner_id == char_id
                        && (Some(iid) == cid
                            || snap
                                .item_custom_names
                                .get(&iid)
                                .map_or(false, |name| name == &tag))
                })
                .map(|(&iid, it)| (iid, it.quantity))
                .collect();
            for (iid, qty) in tagged_items {
                if qty <= remaining_to_reclaim {
                    snap.remove_system_cleanup_item(iid);
                    remaining_to_reclaim -= qty;
                } else {
                    if let Some(it) = snap.items.get_mut(&iid) {
                        it.quantity -= remaining_to_reclaim;
                        it.version += 1;
                    }
                    snap.item_custom_names.remove(&iid);
                    remaining_to_reclaim = 0;
                }
            }
            let _ = snap.missions
                .update_by_character_template(char_id, mission_id, |m| {
                    if let Some(c) = m.courier_mut() {
                        c.granted_item_id = None;
                        c.granted_qty = 0;
                    }
                });
        }
    }
}

pub(super) fn resolve_agent_corp_and_faction(
    ctx: &ServerContext,
    char_id: i64,
    agent_id: i64,
    sys_id: u32,
    station_id: Option<i64>,
    is_storyline: bool,
) -> (i64, Option<i64>) {
    let corp_id = ctx
        .sde
        .agents
        .get(&agent_id)
        .map(|a| a.corporation_id)
        .unwrap_or_else(|| {
            resolve_agent_and_corp_for_system(ctx, char_id, sys_id, station_id, is_storyline).1
        });
    let faction_id = ctx
        .sde
        .npc_corporations
        .get(&corp_id)
        .and_then(|c| c.faction_id)
        .map(i64::from);
    (corp_id, faction_id)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_mission_penalty_standings(
    ctx: &ServerContext,
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: i64,
    agent_id: i64,
    corp_id: i64,
    faction_id: Option<i64>,
    agent_delta: f64,
    corp_delta: f64,
    faction_pct: f64,
    event_type_id: i64,
) -> Vec<(i64, f64, f64)> {
    let mut changes: Vec<(i64, f64, f64)> = Vec::new();
    let mut actual_corp_delta: Option<f64> = None;
    let mut actual_agent_delta: Option<f64> = None;
    if let Some(ch) = snap.characters.get_mut(&char_id) {
        if corp_delta.abs() > 1e-9 {
            let cur = ch.standings.get(&corp_id).copied().unwrap_or(0.0);
            let next = (cur + corp_delta).clamp(-10.0, 10.0);
            let delta = next - cur;
            if delta.abs() > 1e-9 {
                ch.standings.insert(corp_id, next);
                changes.push((corp_id, next, delta));
                actual_corp_delta = Some(delta);
            }
        }
        if agent_delta.abs() > 1e-9 && agent_id > 0 {
            let cur_ag = ch.standings.get(&agent_id).copied().unwrap_or(0.0);
            let next_ag = (cur_ag + agent_delta).clamp(-10.0, 10.0);
            let delta_ag = next_ag - cur_ag;
            if delta_ag.abs() > 1e-9 {
                ch.standings.insert(agent_id, next_ag);
                changes.push((agent_id, next_ag, delta_ag));
                actual_agent_delta = Some(delta_ag);
            }
        }
    }
    if let Some(delta_ag) = actual_agent_delta.filter(|d| d.abs() > 1e-9) {
        let ev_id = snap.alloc_entity_id();
        snap.standing_transactions
            .entry(char_id)
            .or_default()
            .push(StandingTransactionRecord {
                event_id: ev_id,
                from_id: agent_id,
                to_id: char_id,
                modification: delta_ag,
                event_type_id,
            });
    }
    if let Some(delta_corp) = actual_corp_delta.filter(|d| d.abs() > 1e-9) {
        let ev_id = snap.alloc_entity_id();
        snap.standing_transactions
            .entry(char_id)
            .or_default()
            .push(StandingTransactionRecord {
                event_id: ev_id,
                from_id: corp_id,
                to_id: char_id,
                modification: delta_corp,
                event_type_id,
            });
    }
    if let Some(fac_id) = faction_id {
        if faction_pct.abs() > 1e-9 {
            let mut fac_changes: Vec<(i64, f64, f64)> = Vec::new();
            super::agents_standings_arcs::apply_faction_standing_with_derived(
                ctx,
                snap,
                char_id,
                fac_id,
                faction_pct,
                true,
                &mut fac_changes,
            );
            for (entity_id, new_val, delta) in fac_changes {
                if delta.abs() > 1e-9 {
                    let ev_id = snap.alloc_entity_id();
                    snap.standing_transactions
                        .entry(char_id)
                        .or_default()
                        .push(StandingTransactionRecord {
                            event_id: ev_id,
                            from_id: entity_id,
                            to_id: char_id,
                            modification: delta,
                            event_type_id,
                        });
                    changes.push((entity_id, new_val, delta));
                }
            }
        }
    }
    changes
}

pub async fn abandon_or_decline_mission(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    mission_id: u32,
) -> Result<(String, bool, bool), BridgeRpcError> {
    abandon_or_decline_mission_with_expected_state(ctx, session, char_id, mission_id, None).await
}

/// Abandons an accepted mission (`Quit`) or declines an offered mission (`Declined`), optionally
/// enforcing `expected_state` so `RemoveOfferFromJournal` can only remove `Offered` missions
/// without ever quitting an `Accepted` mission.
pub async fn abandon_or_decline_mission_with_expected_state(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    mission_id: u32,
    expected_state: Option<MissionState>,
) -> Result<(String, bool, bool), BridgeRpcError> {
    let (m_sys_id, ball_ids, ast_id, st_changes, new_state, penalty_applied, was_accepted) =
        ctx.db.try_with_mut_snapshot(|snap| {
            let Some(existing) = snap.missions.get_by_character_template(char_id, mission_id)
            else {
                return Err(BridgeRpcError {
                    code: "MissionNotActive".into(),
                    message: format!(
                        "Mission {mission_id} is not active or offered for character {char_id}"
                    ),
                    client_error: None,
                });
            };
            if !existing.state.is_active() {
                return Err(BridgeRpcError {
                    code: "MissionNotActive".into(),
                    message: format!(
                        "Mission {mission_id} is in terminal state '{}' and cannot be abandoned",
                        existing.state.as_str()
                    ),
                    client_error: None,
                });
            }
            if let Some(required) = expected_state {
                if existing.state != required {
                    let msg = format!(
                        "Mission {mission_id} is in state '{}', expected '{}'",
                        existing.state.as_str(),
                        required.as_str()
                    );
                    return Err(BridgeRpcError::with_client_error(
                        "InvalidMissionState",
                        msg.clone(),
                        ClientError::CustomInfo(msg),
                    ));
                }
            }
            let was_accepted = existing.state == MissionState::Accepted;
            let m_sys_id = existing.solar_system_id;
            let m_agent_id = existing.agent_id;
            let m_bmid = existing.bookmark_id;
            let m_ast_id = existing.asteroid_entity_id;
            let mut m_dungeon_inst_id = existing.dungeon_instance_id;
            let mut ball_ids = existing.spawned_npc_ball_ids().to_vec();
            let next_state = if was_accepted {
                MissionState::Quit
            } else {
                MissionState::Declined
            };
            let new_state = next_state.as_str().to_string();
            let now = ctx.now_unix();
            let mut standing_penalty_applied = false;
            let mut st_changes: Vec<(i64, f64, f64)> = Vec::new();

            // Reclaim granted courier cargo and remove persisted mission asteroid while active.
            reclaim_courier_cargo(snap, char_id, mission_id);
            if m_ast_id.is_some() || m_dungeon_inst_id.is_some() {
                let _ = snap.missions.update_by_character_template(char_id, mission_id, |m| {
                    m.asteroid_entity_id = None;
                    m.dungeon_instance_id = None;
                });
            }
            if let Some(aid) = m_ast_id {
                snap.asteroids.remove(&aid);
            }
            super::agents_missions_dungeon::finish_mission_dungeon_in_snap(
                snap,
                m_dungeon_inst_id.take(),
                char_id,
                true,
                now,
                &mut ball_ids,
            );
            let corp_id = ctx
                .sde
                .agents
                .get(&m_agent_id)
                .map(|a| a.corporation_id)
                .unwrap_or_else(|| {
                    let preferred_station = session
                        .station_id
                        .or_else(|| snap.characters.get(&char_id).map(|c| c.home_station_id));
                    resolve_agent_and_corp_for_system_with_preferred_station(
                        ctx,
                        m_sys_id,
                        preferred_station,
                        false,
                    )
                    .1
                });
            let faction_id = ctx
                .sde
                .npc_corporations
                .get(&corp_id)
                .and_then(|c| c.faction_id)
                .map(i64::from);

            let is_rnd = ctx
                .sde
                .agents
                .get(&m_agent_id)
                .is_some_and(|a| is_rnd_agent(a));

            if was_accepted {
                if ctx.sde.missions.contains_key(&mission_id) {
                    st_changes = apply_mission_penalty_standings(
                        ctx,
                        snap,
                        char_id,
                        m_agent_id,
                        corp_id,
                        faction_id,
                        -0.10,
                        -0.10,
                        -0.5,
                        83,
                    );
                    standing_penalty_applied = true;
                }
                if let Some(bmid) = m_bmid {
                    snap.bookmarks.remove(&bmid);
                }
            } else if !is_rnd {
                // R&D agent mission decline has no standing penalty and does not stop research
                let last_decline = snap
                    .last_mission_decline_times
                    .get(&char_id)
                    .copied()
                    .unwrap_or(0);
                if now.saturating_sub(last_decline) < 14_400 {
                    st_changes = apply_mission_penalty_standings(
                        ctx,
                        snap,
                        char_id,
                        m_agent_id,
                        corp_id,
                        faction_id,
                        -0.05,
                        -0.05,
                        -0.25,
                        83,
                    );
                    standing_penalty_applied = true;
                }
                snap.last_mission_decline_times.insert(char_id, now);
            }
            snap.missions
                .archive_by_character_template(char_id, mission_id, next_state, now)
                .map_err(mission_store_rpc_err)?;
            Ok((
                m_sys_id,
                ball_ids,
                m_ast_id,
                st_changes,
                new_state,
                standing_penalty_applied,
                was_accepted,
            ))
        })?;

    super::notify_standing_changes(ctx, char_id, &st_changes);

    super::agents_missions_dungeon::despawn_mission_cleanup_balls(
        ctx, m_sys_id, ast_id, &ball_ids,
    )
    .await;

    Ok((new_state, penalty_applied, was_accepted))
}

/// Materializes an accepted mining mission's persisted asteroid into `handle` when a pilot enters
/// the mission pocket (`PVE-020` / `PVE-022`).
pub(super) async fn ensure_mission_asteroid_spawned_with_handle(
    ctx: &ServerContext,
    handle: &crate::system_actor::SystemHandle,
    char_id: i64,
    solar_system_id: u32,
    target_mission_id: Option<u32>,
) {
    let candidates: Vec<(u32, i64, eve_db::AsteroidRecord, f64)> = ctx.db.with_snapshot(|snap| {
        let mut out = Vec::new();
        for m in snap.missions.iter_by_character(char_id) {
            if m.state != MissionState::Accepted
                || m.kind != eve_db::MissionKind::Mining
                || m.solar_system_id != solar_system_id
            {
                continue;
            }
            if let Some(target_id) = target_mission_id {
                if m.template_id != target_id {
                    continue;
                }
            }
            let Some(ast_id) = m.asteroid_entity_id else {
                continue;
            };
            let Some(rec) = snap.asteroids.get(&ast_id) else {
                continue;
            };
            if rec.solar_system_id != solar_system_id || rec.quantity <= 0 {
                continue;
            }
            let ore_vol = ctx
                .sde
                .types
                .get(&rec.type_id)
                .map(|t| t.volume.max(0.01))
                .unwrap_or(0.1);
            out.push((m.template_id, ast_id, rec.clone(), ore_vol));
        }
        out
    });
    for (mission_id, ast_id, rec, ore_vol) in candidates {
        if handle.get_ball_position_sync(ast_id).is_some() {
            continue;
        }
        let qty_u64 = u64::try_from(rec.quantity.max(0)).unwrap_or(0);
        if qty_u64 == 0 {
            continue;
        }
        let initial_u64 = u64::try_from(rec.initial_quantity.max(rec.quantity)).unwrap_or(qty_u64);
        let ast_ball = eve_destiny::Ball {
            id: ast_id,
            type_id: rec.type_id,
            position: glam::DVec3::new(rec.position.0, rec.position.1, rec.position.2),
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: 50_000.0,
            radius: rec.radius,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Stop,
        };
        let ast_state = crate::system_actor::AsteroidState {
            asteroid_id: ast_id,
            belt_id: rec.belt_id,
            type_id: rec.type_id,
            initial_units: initial_u64,
            remaining_units: qty_u64,
            unit_volume: ore_vol,
            depleted: false,
            respawn_at_tick: None,
        };
        if let Err(err) = handle.spawn_asteroid(ast_state, ast_ball).await {
            tracing::warn!(
                char_id,
                solar_system_id,
                mission_id,
                asteroid_id = ast_id,
                error = %err,
                "failed to materialize mission asteroid on pocket entry"
            );
        }
    }
}

/// Pocket-entry materialization bridge for Mining mission asteroids (`PVE-020` / `PVE-022`).
pub async fn ensure_mission_asteroid_spawned_on_pocket_entry(
    ctx: &ServerContext,
    char_id: i64,
    solar_system_id: u32,
    target_mission_id: Option<u32>,
) {
    let has_candidate = ctx.db.with_snapshot(|snap| {
        snap.missions.iter_by_character(char_id).any(|m| {
            m.state == MissionState::Accepted
                && m.kind == eve_db::MissionKind::Mining
                && m.solar_system_id == solar_system_id
                && target_mission_id.is_none_or(|mid| m.template_id == mid)
                && m.asteroid_entity_id
                    .is_some_and(|aid| snap.asteroids.get(&aid).is_some_and(|r| r.quantity > 0))
        })
    });
    if !has_candidate {
        return;
    }
    let Some(handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    ensure_mission_asteroid_spawned_with_handle(ctx, &handle, char_id, solar_system_id, target_mission_id).await;
}

#[derive(Debug, Clone)]
pub struct CourierMissionDetails {
    pub cargo_type_id: eve_db::TypeId,
    pub cargo_quantity: i32,
    pub destination_station_id: i64,
    pub origin_station_id: i64,
}

// DERIVED: Courier mission cargo type and quantity formulaically derived from mission title keywords and template ID
pub fn resolve_courier_mission_details(
    ctx: &ServerContext,
    tmpl: &eve_sde::MissionTemplate,
    agent: &eve_sde::AgentInfo,
) -> Result<CourierMissionDetails, BridgeRpcError> {
    let title_lower = tmpl.title.to_lowercase();
    // DERIVED: Cargo type ID and quantity mapped from mission title keywords
    let (cargo_type_id, cargo_quantity) = if title_lower.contains("marine") {
        (3810, 10 + ((tmpl.mission_id % 5) as i32) * 2)
    } else if title_lower.contains("militant") {
        (25373, 10 + ((tmpl.mission_id % 5) as i32) * 2)
    } else if title_lower.contains("arms") || title_lower.contains("weapon") {
        (9844, 10 + ((tmpl.mission_id % 6) as i32) * 2)
    } else if title_lower.contains("drug")
        || title_lower.contains("medicine")
        || title_lower.contains("antibiotic")
    {
        (43, 20 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("party") || title_lower.contains("spirits") {
        (9850, 20 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("tobacco") {
        (9852, 20 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("quafe") {
        (3699, 30 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("wheat") || title_lower.contains("food") {
        (3673, 25 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("tool") || title_lower.contains("breakdown") {
        (21632, 10 + ((tmpl.mission_id % 5) as i32) * 2)
    } else if title_lower.contains("document")
        || title_lower.contains("report")
        || title_lower.contains("data")
        || title_lower.contains("secret")
        || title_lower.contains("tidings")
        || title_lower.contains("lead")
        || title_lower.contains("outbreak")
        || title_lower.contains("interrogation")
        || title_lower.contains("piracy")
        || title_lower.contains("gift")
    {
        (3814, 5 + ((tmpl.mission_id % 5) as i32))
    } else {
        let fallback_pool: [eve_db::TypeId; 8] = [3814, 3810, 25373, 9844, 43, 9850, 3699, 21632];
        let tid = fallback_pool[(tmpl.mission_id as usize) % fallback_pool.len()];
        let qty = 10 + ((tmpl.mission_id % 7) as i32) * 2;
        (tid, qty)
    };

    let agent_station = agent.station_id.or_else(|| {
        agent.solar_system_id.and_then(|sys| {
            ctx.sde.stations.values().filter(|st| st.solar_system_id == sys).map(|st| st.station_id).min()
        })
    }).ok_or_else(|| BridgeRpcError {
        code: "InvalidMissionLocation".into(),
        message: format!("Agent {} has no station or solar system in SDE", agent.agent_id),
        client_error: None,
    })?;

    let agent_sys = agent.solar_system_id.or_else(|| {
        ctx.sde.stations.get(&agent_station).map(|st| st.solar_system_id)
    }).ok_or_else(|| BridgeRpcError {
        code: "AgentMissingSolarSystem".into(),
        message: format!("Agent {} has no resolvable solar system in SDE", agent.agent_id),
        client_error: None,
    })?;
    let agent_constellation = ctx.sde.solar_systems.get(&agent_sys).map(|s| s.constellation_id);

    let mut candidate_stations: Vec<i64> = ctx
        .sde
        .stations
        .values()
        .filter(|st| {
            st.station_id != agent_station
                && ctx
                    .sde
                    .solar_systems
                    .get(&st.solar_system_id)
                    .map(|s| s.constellation_id)
                    == agent_constellation
        })
        .map(|st| st.station_id)
        .collect();
    candidate_stations.sort_unstable();

    // DERIVED: Destination station selected deterministically from reachable candidate stations in constellation or region
    let destination_station_id = if !candidate_stations.is_empty() {
        candidate_stations[(tmpl.mission_id as usize) % candidate_stations.len()]
    } else {
        let agent_region = ctx.sde.solar_systems.get(&agent_sys).map(|s| s.region_id);
        let mut reg_stations: Vec<i64> = ctx
            .sde
            .stations
            .values()
            .filter(|st| {
                st.station_id != agent_station
                    && ctx
                        .sde
                        .solar_systems
                        .get(&st.solar_system_id)
                        .map(|s| s.region_id)
                        == agent_region
            })
            .map(|st| st.station_id)
            .collect();
        reg_stations.sort_unstable();
        if !reg_stations.is_empty() {
            reg_stations[(tmpl.mission_id as usize) % reg_stations.len()]
        } else {
            ctx.sde
                .stations
                .keys()
                .copied()
                .find(|&sid| sid != agent_station)
                .ok_or_else(|| BridgeRpcError {
                    code: "NoDestinationStationAvailable".into(),
                    message: format!("No destination station available for courier mission {}", tmpl.mission_id),
                    client_error: None,
                })?
        }
    };

    Ok(CourierMissionDetails {
        cargo_type_id,
        cargo_quantity,
        destination_station_id,
        origin_station_id: agent_station,
    })
}

#[derive(Debug, Clone)]
pub struct TradeMissionDetails {
    pub trade_type_id: eve_db::TypeId,
    pub trade_quantity: i32,
}

// DERIVED: Trade mission required commodity type and quantity derived from mission title keywords and template ID
pub fn resolve_trade_mission_details(
    _ctx: &ServerContext,
    tmpl: &eve_sde::MissionTemplate,
) -> TradeMissionDetails {
    let title_lower = tmpl.title.to_lowercase();
    // DERIVED: Commodity type ID and quota mapped from title keywords and template ID
    let (trade_type_id, trade_quantity) = if title_lower.contains("trit") {
        (34, 1_000 + ((tmpl.mission_id % 10) as i32) * 100)
    } else if title_lower.contains("entertainment") || title_lower.contains("holoreel") {
        (3647, 10 + ((tmpl.mission_id % 5) as i32) * 5)
    } else if title_lower.contains("microorganism") || title_lower.contains("antibiotic") {
        (43, 25 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("oil") || title_lower.contains("synthetic") {
        (3691, 15 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("wheat") || title_lower.contains("grain") {
        (3673, 25 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("oxygen") || title_lower.contains("gas") {
        (3683, 20 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("livestock") || title_lower.contains("cattle") || title_lower.contains("animal") {
        (3725, 10 + ((tmpl.mission_id % 5) as i32) * 5)
    } else if title_lower.contains("food") || title_lower.contains("goods") {
        (3673, 20 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("drill") || title_lower.contains("tool") {
        (21632, 10 + ((tmpl.mission_id % 5) as i32) * 2)
    } else if title_lower.contains("laser") || title_lower.contains("electronic") {
        (3687, 15 + ((tmpl.mission_id % 5) as i32) * 5)
    } else if title_lower.contains("wine") || title_lower.contains("spirits") {
        (42, 20 + ((tmpl.mission_id % 10) as i32) * 5)
    } else if title_lower.contains("pyroxeres") {
        (1224, 200 + ((tmpl.mission_id % 5) as i32) * 50)
    } else if title_lower.contains("scordite") {
        (1228, 300 + ((tmpl.mission_id % 5) as i32) * 50)
    } else {
        let pool: [(eve_db::TypeId, i32); 8] = [
            (43, 25),    // Antibiotics
            (3691, 20),  // Synthetic Oil
            (3673, 30),  // Wheat
            (3683, 25),  // Oxygen
            (3725, 10),  // Livestock
            (3647, 15),  // Holoreels
            (34, 1000),  // Tritanium
            (21632, 10), // Tools
        ];
        let (tid, base_qty) = pool[(tmpl.mission_id as usize) % pool.len()];
        let qty = if tid == 34 {
            base_qty + ((tmpl.mission_id % 10) as i32) * 100
        } else {
            base_qty + ((tmpl.mission_id % 5) as i32) * 5
        };
        (tid, qty)
    };

    TradeMissionDetails {
        trade_type_id,
        trade_quantity,
    }
}

/// Computes a deterministic SplitMix64 seed from character, agent, and archived offer count.
pub fn mission_offer_selection_seed(char_id: i64, agent_id: i64, history_count: u64) -> u64 {
    let mut s = (char_id as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    s ^= (agent_id as u64).wrapping_mul(0xA076_1D64_78BD_642F);
    s.rotate_left(17) ^ history_count.wrapping_mul(0xE703_7ED1_A0B4_28DB)
}

/// Deterministically selects a repeatable mission template using SplitMix64 recency weighting.
///
/// Sorts candidates by `mission_id`, excludes `recent_templates.first()` when `candidates.len() >= 2`
/// to avoid immediate back-to-back repeats, and assigns weight `4` to non-recent templates vs `1`
/// to recent templates.
pub fn select_weighted_mission_template<'a>(
    candidates: &[&'a eve_sde::MissionTemplate],
    recent_templates: &[u32],
    seed: u64,
) -> Option<&'a eve_sde::MissionTemplate> {
    if candidates.is_empty() {
        return None;
    }
    let mut sorted: Vec<&'a eve_sde::MissionTemplate> = candidates.to_vec();
    sorted.sort_by_key(|m| m.mission_id);

    let pool: Vec<&'a eve_sde::MissionTemplate> = if sorted.len() >= 2 {
        if let Some(&immediate_prev) = recent_templates.first() {
            let filtered: Vec<&'a eve_sde::MissionTemplate> = sorted
                .iter()
                .copied()
                .filter(|m| m.mission_id != immediate_prev)
                .collect();
            if filtered.is_empty() {
                sorted
            } else {
                filtered
            }
        } else {
            sorted
        }
    } else {
        sorted
    };

    let total_weight: u64 = pool
        .iter()
        .map(|m| if recent_templates.contains(&m.mission_id) { 1 } else { 4 })
        .sum();
    if total_weight == 0 {
        return pool.first().copied();
    }

    let mut x = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    let mixed = x ^ (x >> 31);
    let mut roll = mixed % total_weight;
    for m in &pool {
        let w = if recent_templates.contains(&m.mission_id) {
            1
        } else {
            4
        };
        if roll < w {
            return Some(*m);
        }
        roll -= w;
    }
    pool.first().copied()
}

/// DERIVED: Resolved ship hull requirement for a Paragon Heraldry turn-in mission (`PVE-018`).
///
/// FSD/SDE does not ship Paragon mission-to-ship-hull mappings; see [`resolve_heraldry_mission_details`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeraldryMissionDetails {
    pub ship_type_id: eve_db::TypeId,
    pub quantity: i32,
}

/// DERIVED: Resolves a packaged T1 ship hull for a Paragon Heraldry turn-in mission from a
/// server-calibrated `lp_omega` tier table (`mission_id % tier.len()`), because FSD/SDE does not
/// ship target ship-hull columns for Paragon Heraldry missions. `ctx.sde.types` is consulted only
/// to verify that the selected hull type ID exists in SDE.
pub fn resolve_heraldry_mission_details(
    ctx: &ServerContext,
    tmpl: &eve_sde::MissionTemplate,
) -> HeraldryMissionDetails {
    let tier: &[eve_db::TypeId] = if tmpl.lp_omega <= 2_500 {
        &[583, 585, 587, 589, 594, 597, 603, 608]
    } else if tmpl.lp_omega <= 3_000 {
        &[16236, 16238, 16240, 16242, 32880]
    } else if tmpl.lp_omega <= 3_600 {
        &[648, 650, 652, 1944]
    } else {
        &[621, 624, 627, 629]
    };
    let picked = tier[(tmpl.mission_id as usize) % tier.len()];
    let ship_type_id = if ctx.sde.types.contains_key(&picked) {
        picked
    } else {
        tier.iter()
            .copied()
            .find(|tid| ctx.sde.types.contains_key(tid))
            .unwrap_or(587)
    };
    HeraldryMissionDetails {
        ship_type_id,
        quantity: 1,
    }
}

#[derive(Debug, Clone)]
pub struct MiningMissionDetails {
    pub ore_type_id: eve_db::TypeId,
    pub required_units: i32,
    pub objective_text: String,
}

// DERIVED: Mining mission target ore type and quantity derived from mission title keywords and template ID
pub fn resolve_mining_mission_details(
    ctx: &ServerContext,
    tmpl: &eve_sde::MissionTemplate,
) -> MiningMissionDetails {
    let title_lower = tmpl.title.to_lowercase();
    // DERIVED: Ore type ID and required units mapped from title keywords
    let (ore_type_id, required_units) = if title_lower.contains("banidine") {
        (28617, 500)
    } else if title_lower.contains("augumene") {
        (28618, 500)
    } else if title_lower.contains("mercium") {
        (28619, 500)
    } else if title_lower.contains("lyavite") {
        (28620, 250)
    } else if title_lower.contains("pithix") {
        (28621, 250)
    } else if title_lower.contains("arisite") {
        (28622, 100)
    } else if title_lower.contains("geodite") {
        (28624, 50)
    } else if title_lower.contains("gneiss") {
        (1229, 100)
    } else if title_lower.contains("omber") {
        (1227, 500)
    } else if title_lower.contains("kernite") {
        (20, 250)
    } else if title_lower.contains("pyroxeres") {
        (1224, 500)
    } else if title_lower.contains("scordite") {
        (1228, 500)
    } else if title_lower.contains("plagioclase") {
        (18, 500)
    } else if title_lower.contains("veldspar") {
        (1230, 500)
    } else {
        let pool: [(eve_db::TypeId, i32); 4] = [
            (1230, 500),  // Veldspar
            (1228, 500),  // Scordite
            (1224, 500),  // Pyroxeres
            (20, 250),    // Kernite
        ];
        pool[(tmpl.mission_id as usize) % pool.len()]
    };

    let ore_name = ctx
        .sde
        .types
        .get(&ore_type_id)
        .map(|t| t.name.as_str())
        .unwrap_or("ore");
    let objective_text = format!("Mine {required_units} units of {ore_name} and deliver to the agent station hangar.");

    MiningMissionDetails {
        ore_type_id,
        required_units,
        objective_text,
    }
}

#[derive(Debug, Clone)]
pub struct SecurityMissionEncounter {
    pub dungeon_id: u32,
    pub dungeon_name: String,
    pub faction_id: u32,
    pub spawn_group_id: u32,
    pub npc_type_ids: Vec<eve_db::TypeId>,
    pub wave_npc_count: u32,
    pub objective_text: String,
    pub briefing_text: String,
}

// DERIVED: Security mission dungeon encounter, target faction, and wave parameters derived from mission title, agent level, and SDE dungeons
pub fn resolve_security_mission_encounter(
    ctx: &ServerContext,
    tmpl: &eve_sde::MissionTemplate,
    agent: &eve_sde::AgentInfo,
    sys_id: u32,
) -> SecurityMissionEncounter {
    let agent_level = agent.level.clamp(1, 5) as u32;
    let agent_sys_id = agent.solar_system_id.unwrap_or(sys_id);
    let region_id = ctx.sde.solar_systems.get(&agent_sys_id).map(|s| s.region_id);
    let region_name = region_id
        .and_then(|rid| ctx.sde.regions.get(&rid))
        .map(|r| r.name.to_lowercase());
    let sys_name = ctx
        .sde
        .solar_systems
        .get(&agent_sys_id)
        .map(|s| s.name.to_lowercase());
    let region_faction = region_id
        .and_then(|rid| ctx.sde.regions.get(&rid))
        .and_then(|r| r.faction_id);
    let agent_faction = ctx
        .sde
        .npc_corporations
        .get(&agent.corporation_id)
        .and_then(|c| c.faction_id)
        .unwrap_or(0);
    let title_clean = tmpl
        .title
        .to_lowercase()
        .replace(['(', ')', '-', ':', '\''], " ");
    let title_words: Vec<&str> = title_clean
        .split_whitespace()
        .filter(|w| w.len() > 3 && !matches!(*w, "the" | "part" | "level" | "mission"))
        .collect();

    // DERIVED: Dungeon matched from title keywords, system/region, agent faction, archetype 20, or SDE pool
    let matched_dungeon = ctx
        .sde
        .dungeons
        .values()
        .filter(|d| {
            let d_name_low = d.name.to_lowercase();
            tmpl.title.to_lowercase().contains(&d_name_low)
                || d_name_low.contains(&tmpl.title.to_lowercase())
                || title_words.iter().filter(|&&w| d_name_low.contains(w)).count() >= 2
        })
        .min_by_key(|d| {
            let diff_dist = d.difficulty.unwrap_or(agent_level).abs_diff(agent_level);
            (diff_dist, d.dungeon_id)
        })
        .or_else(|| {
            // DERIVED: Filter candidate dungeons by matching system or region
            ctx.sde
                .dungeons
                .values()
                .filter(|d| {
                    let d_name_low = d.name.to_lowercase();
                    let sys_match = sys_name.as_ref().is_some_and(|sn| d_name_low.contains(sn));
                    let reg_match = region_name.as_ref().is_some_and(|rn| d_name_low.contains(rn));
                    let fac_match = region_faction.is_some_and(|rf| d.faction_id == Some(rf));
                    (sys_match || reg_match || fac_match)
                        && d.difficulty.unwrap_or(agent_level) == agent_level
                })
                .min_by_key(|d| (d.dungeon_id as usize + tmpl.mission_id as usize) % 1000)
        })
        .or_else(|| {
            if agent_faction > 0 {
                ctx.sde
                    .dungeons
                    .values()
                    .filter(|d| d.faction_id == Some(agent_faction) && d.difficulty == Some(agent_level))
                    .min_by_key(|d| (d.dungeon_id as usize + tmpl.mission_id as usize) % 1000)
            } else {
                None
            }
        })
        .or_else(|| {
            ctx.sde
                .dungeons
                .values()
                .filter(|d| d.archetype_id == Some(20) && d.difficulty == Some(agent_level))
                .min_by_key(|d| (d.dungeon_id as usize + tmpl.mission_id as usize) % 1000)
        })
        .or_else(|| {
            ctx.sde
                .dungeons
                .values()
                .filter(|d| d.archetype_id == Some(20))
                .min_by_key(|d| d.dungeon_id)
        })
        .or_else(|| {
            ctx.sde.dungeons.values().min_by_key(|d| d.dungeon_id)
        });

    let (dungeon_id, dungeon_name, dungeon_faction, dungeon_difficulty) = match matched_dungeon {
        Some(d) => (
            d.dungeon_id,
            d.name.clone(),
            d.faction_id.unwrap_or(agent_faction),
            d.difficulty.unwrap_or(agent_level),
        ),
        None => (
            0,
            "Encounter Pocket".to_string(),
            agent_faction,
            agent_level,
        ),
    };

    let dungeon_title_lc = dungeon_name.to_lowercase();
    let explicit_sleeper_or_drifter = title_clean.contains("sleeper")
        || title_clean.contains("drifter")
        || dungeon_title_lc.contains("sleeper")
        || dungeon_title_lc.contains("drifter");
    // SDE faction `500021` ("Unknown") is a sentinel for unspecified/generic mission enemies;
    // avoid mapping it to Roaming Sleepers / Autothysian Lancers unless explicitly Sleeper/Drifter.
    let effective_dungeon_faction = if dungeon_faction == 500_021 && !explicit_sleeper_or_drifter {
        0
    } else {
        dungeon_faction
    };

    // DERIVED: Identify hostile faction from dungeon faction, mission title keywords, or agent faction
    let target_faction_id = if effective_dungeon_faction > 0 {
        effective_dungeon_faction
    } else if title_clean.contains("guristas") {
        500010
    } else if title_clean.contains("angel") {
        500011
    } else if title_clean.contains("blood") {
        500012
    } else if title_clean.contains("sansha") {
        500019
    } else if title_clean.contains("serpentis") {
        500020
    } else if agent_faction > 0 {
        agent_faction
    } else {
        ctx.sde.npc_spawn_groups.values().map(|sg| sg.faction_id).find(|&f| f > 0 && f != 500_021).unwrap_or(0)
    };

    let target_faction_name = match target_faction_id {
        500010 => "Guristas",
        500011 => "Angel Cartel",
        500012 => "Blood Raiders",
        500019 => "Sansha's Nation",
        500020 => "Serpentis",
        _ => ctx.sde.factions.get(&target_faction_id).map(|f| f.name.as_str()).unwrap_or("Hostile"),
    };

    // DERIVED: Ship class derived from encounter difficulty level (1 = Frigate, 2 = Cruiser, 3+ = Battleship)
    let target_ship_class = match dungeon_difficulty {
        1 => 1,
        2 => 2,
        3 => 2,
        _ => 3,
    };

    let is_combat_mission_spawn_group = |sg: &eve_sde::NpcSpawnGroupInfo| {
        if sg.npc_type_ids.is_empty() {
            return false;
        }
        // Exclude non-combatant props/structures and invulnerable CONCORD/Police/Sentry groups by canonical SDE group_id
        if crate::services::combat_crimewatch::combat_legacy_ess::is_non_combat_npc_prop_group(sg.group_id)
            || crate::services::combat_crimewatch::combat_legacy_ess::is_invulnerable_npc_authority_group(sg.group_id)
        {
            return false;
        }
        // Exclude roaming/wormhole Sleeper & Drifter groups unless explicitly Sleeper/Drifter
        if !explicit_sleeper_or_drifter
            && target_faction_id != 500_024
            && crate::services::combat_crimewatch::combat_legacy_ess::is_sleeper_or_drifter_npc_group(sg.group_id)
        {
            return false;
        }
        true
    };

    let matching_group = ctx
        .sde
        .npc_spawn_groups
        .values()
        .filter(|sg| {
            let name_low = sg.group_name.to_lowercase();
            is_combat_mission_spawn_group(sg)
                && (name_low.contains(&target_faction_name.to_lowercase()) || sg.faction_id == target_faction_id)
                && sg.ship_class == target_ship_class
        })
        .min_by_key(|sg| (sg.group_id, sg.spawn_group_id))
        .or_else(|| {
            ctx.sde
                .npc_spawn_groups
                .values()
                .filter(|sg| is_combat_mission_spawn_group(sg) && (sg.faction_id == target_faction_id || sg.group_name.contains("Deadspace")))
                .min_by_key(|sg| (sg.ship_class.abs_diff(target_ship_class), sg.group_id, sg.spawn_group_id))
        })
        .or_else(|| {
            ctx.sde
                .npc_spawn_groups
                .values()
                .filter(|sg| is_combat_mission_spawn_group(sg))
                .min_by_key(|sg| (sg.ship_class.abs_diff(target_ship_class), sg.group_id, sg.spawn_group_id))
        });

    let (spawn_group_id, npc_type_ids) = match matching_group {
        Some(sg) => (sg.spawn_group_id, sg.npc_type_ids.clone()),
        None => (0, vec![resolve_mission_npc_type(ctx)]),
    };

    // DERIVED: Wave NPC count scaled by agent level and dungeon difficulty (level 1 / starter = 1, higher levels = 3-6)
    let wave_npc_count = if agent.level <= 1 || dungeon_difficulty <= 1 {
        1
    } else {
        match dungeon_difficulty {
            2 => 3,
            3 => 4,
            4 => 5,
            _ => 6,
        }
    };

    let sys_name = ctx
        .sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| format!("System {sys_id}"));

    let objective_text = format!(
        "Infiltrate {} in {} and eliminate all hostile {} vessels ({} enemies).",
        dungeon_name, sys_name, target_faction_name, wave_npc_count
    );
    let briefing_text = format!(
        "Agent {} operation: {}. Hostile {} forces detected at {}. Neutralize the encounter and report back.",
        agent.agent_id, tmpl.title, target_faction_name, dungeon_name
    );

    SecurityMissionEncounter {
        dungeon_id,
        dungeon_name,
        faction_id: target_faction_id,
        spawn_group_id,
        npc_type_ids,
        wave_npc_count,
        objective_text,
        briefing_text,
    }
}

/// Handles destruction of an NPC in space, decrementing npcs_remaining for any active mission tracking that NPC ball.
pub fn on_mission_npc_destroyed_core(
    db: &eve_db::WorldRepository,
    sys_id: u32,
    npc_id: i64,
    _killer_char_id: Option<i64>,
) {
    super::agents_missions_dungeon::on_mission_npc_destroyed_sync(db, sys_id, npc_id);
}

/// Collects sorted, deduplicated positive `agent_id`s across a character's active and archived missions.
pub fn collect_character_mission_agent_ids(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
) -> Vec<i64> {
    let mut agent_ids: Vec<i64> = snap
        .missions
        .iter_by_character(char_id)
        .filter(|m| m.agent_id > 0)
        .map(|m| m.agent_id)
        .chain(
            snap.missions
                .iter_history_by_character(char_id)
                .filter(|e| e.agent_id > 0)
                .map(|e| e.agent_id),
        )
        .collect();
    agent_ids.sort_unstable();
    agent_ids.dedup();
    agent_ids
}

/// Reconstructs a `MissionInstance` from an archived [`eve_db::MissionHistoryEntry`],
/// hydrating courier destination and cargo metadata from SDE when absent.
pub fn hydrate_mission_from_history_entry(
    ctx: &ServerContext,
    entry: &eve_db::MissionHistoryEntry,
    fallback_sys_id: u32,
    fallback_station_id: Option<i64>,
) -> eve_db::MissionInstance {
    let agent_info = ctx.sde.agents.get(&entry.agent_id);
    let origin_sid = agent_info.and_then(|a| a.station_id).or(fallback_station_id);
    let mission_sys_id = agent_info
        .and_then(|a| a.solar_system_id)
        .unwrap_or(fallback_sys_id);
    let mut inst = eve_db::MissionInstance::from_history_entry(entry, mission_sys_id, origin_sid);
    if inst.kind == eve_db::MissionKind::Courier && inst.destination_station_id().is_none() {
        if let (Some(tmpl), Some(agent)) =
            (ctx.sde.missions.get(&inst.template_id), agent_info)
        {
            if let Ok(details) = resolve_courier_mission_details(ctx, tmpl, agent) {
                if let Some(courier) = inst.courier_mut() {
                    courier.cargo_type_id = Some(details.cargo_type_id);
                    courier.quantity = details.cargo_quantity;
                    courier.destination_station_id = Some(details.destination_station_id);
                }
                if inst.origin_station_id.is_none() {
                    inst.origin_station_id = Some(details.origin_station_id);
                }
            }
        }
        if inst.destination_station_id().is_none() {
            let fallback_dest = inst.origin_station_id.or(fallback_station_id).or_else(|| {
                (mission_sys_id > 0)
                    .then(|| {
                        ctx.sde
                            .stations
                            .values()
                            .filter(|st| st.solar_system_id == mission_sys_id)
                            .map(|st| st.station_id)
                            .min()
                    })
                    .flatten()
            });
            if let Some(dest_sid) = fallback_dest {
                if let Some(courier) = inst.courier_mut() {
                    courier.destination_station_id = Some(dest_sid);
                    if courier.cargo_type_id.is_none() {
                        courier.cargo_type_id = Some(3814);
                    }
                    if courier.quantity <= 0 {
                        courier.quantity = 1;
                    }
                }
            }
        }
    }
    inst
}

/// Returns `true` only for regular Security/Distribution/Mining (`2`), R&D (`4`), and Epic Arc (`10`, `11`)
/// agents that increment the 16-mission Storyline counter (`feat:pve.storyline-offer-counter`),
/// excluding Tutorial (`3`), Data Center (`5`), Storyline (`6`, `7`), CONCORD/COSMOS (`8`), FW (`9`), and Career (`12`).
pub fn is_storyline_qualifying_agent_type(agent_type_id: u32) -> bool {
    matches!(
        agent_type_id,
        AGENT_TYPE_BASIC | AGENT_TYPE_RESEARCH | AGENT_TYPE_EPIC_ARC | AGENT_TYPE_AURA
    )
}

fn rnd_skill_level(snap: &WorldStateSnapshot, char_id: i64, type_id: TypeId) -> u8 {
    snap.skills
        .get(&char_id)
        .and_then(|m| m.get(&type_id))
        .map(|s| s.level)
        .unwrap_or(0)
}

fn agent_mission_history_note_id(char_id: i64) -> i64 {
    -(8_300_000_000_000_i64.saturating_add(char_id.abs()))
}

pub fn record_agent_mission_completed(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    agent_id: i64,
) {
    let nid = agent_mission_history_note_id(char_id);
    let mut completed: Vec<i64> = snap
        .owner_notes
        .get(&nid)
        .and_then(|n| serde_json::from_str(&n.note).ok())
        .unwrap_or_default();
    if !completed.contains(&agent_id) {
        completed.push(agent_id);
        if let Ok(note) = serde_json::to_string(&completed) {
            snap.owner_notes.insert(
                nid,
                OwnerNoteRecord {
                    note_id: nid,
                    character_id: -5,
                    item_id: char_id,
                    label: format!("agent_completed:{char_id}"),
                    note,
                    timestamp_unix: 0,
                },
            );
        }
    }
}

pub fn has_completed_mission_with_agent(
    snap: &WorldStateSnapshot,
    char_id: i64,
    agent_id: i64,
) -> bool {
    if snap
        .missions
        .has_history_for_agent_state(char_id, agent_id, MissionState::Completed)
    {
        return true;
    }
    let nid = agent_mission_history_note_id(char_id);
    snap.owner_notes
        .get(&nid)
        .and_then(|n| serde_json::from_str::<Vec<i64>>(&n.note).ok())
        .is_some_and(|v| v.contains(&agent_id))
}

/// Resolves the group-333 Datacore `TypeId` matching a group-270 R&D science field skill via SDE
/// dogma attribute `182` (`requiredSkill1`). Returns `None` for non-research skills and for science
/// skills that have no corresponding Datacore in the V24 SDE (`feat:pve.datacore-purchase`).
pub fn resolve_datacore_for_research_skill(
    sde: &SdeRegistry,
    research_type_id: TypeId,
) -> Option<TypeId> {
    if research_type_id == SKILL_SCIENCE || research_type_id == SKILL_RESEARCH_PROJECT_MANAGEMENT {
        return None;
    }
    if !sde
        .types
        .get(&research_type_id)
        .is_some_and(|t| t.group_id == eve_sde::classification::group_ids::SCIENCE)
    {
        return None;
    }
    sde.types
        .values()
        .filter(|t| {
            t.group_id == eve_sde::classification::group_ids::DATACORES
                && t.published
                && t.default_attributes
                    .get(&182)
                    .is_some_and(|&req_sk| req_sk as u32 == research_type_id)
        })
        .min_by_key(|t| t.type_id)
        .map(|t| t.type_id)
}

/// Validates all R&D agent access requirements (`feat:pve.research-agent-access-requirements`):
/// - Docked in the agent's station
/// - Requested science field skill is offered by this R&D agent (`agent_info.research_skills`) and maps to a valid SDE Datacore
/// - Science V
/// - Mechanics V, Power Grid Management V, or CPU Management V
/// - Agent's field skill >= 1
/// - Concurrent R&D agents <= 1 + Research Project Management level (max 6)
/// - Normal effective standing for agent level toward agent, corp, or faction (5.0 for level 4)
/// - Effective corporation standing >= (required standing - 2.0) (3.0 for level 4)
pub fn validate_rnd_research_access(
    ctx: &ServerContext,
    station_id_opt: Option<i64>,
    sys_id: SolarSystemId,
    snap: &WorldStateSnapshot,
    char_id: i64,
    agent_info: &AgentInfo,
    requested_field_skill: Option<TypeId>,
) -> Result<(TypeId, u8), BridgeRpcError> {
    if station_id_opt.is_none()
        || agent_info.solar_system_id.is_some_and(|asys| asys != sys_id)
        || agent_info
            .station_id
            .is_some_and(|ast| Some(ast) != station_id_opt)
    {
        let msg = format!(
            "Must be docked in R&D agent {}'s station to start research",
            agent_info.agent_id
        );
        return Err(BridgeRpcError::with_client_error(
            "AgentNotCoLocated",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }

    let req_field_skill = match requested_field_skill {
        Some(sk) => {
            if resolve_datacore_for_research_skill(&ctx.sde, sk).is_none() {
                let msg = format!(
                    "Type {sk} is not a valid Datacore-producing R&D science field skill"
                );
                return Err(BridgeRpcError::with_client_error(
                    "InvalidResearchSkill",
                    msg.clone(),
                    ClientError::CustomInfo(msg),
                ));
            }
            if !agent_info.research_skills.is_empty() && !agent_info.research_skills.contains(&sk) {
                let msg = format!(
                    "R&D agent {} does not offer research in skill {sk}",
                    agent_info.agent_id
                );
                return Err(BridgeRpcError::with_client_error(
                    "InvalidResearchSkill",
                    msg.clone(),
                    ClientError::CustomInfo(msg),
                ));
            }
            sk
        }
        None => agent_info
            .research_skills
            .iter()
            .copied()
            .find(|&sk| resolve_datacore_for_research_skill(&ctx.sde, sk).is_some())
            .ok_or_else(|| {
                let msg = format!(
                    "R&D agent {} has no Datacore-producing research field skills",
                    agent_info.agent_id
                );
                BridgeRpcError::with_client_error(
                    "InvalidResearchSkill",
                    msg.clone(),
                    ClientError::CustomInfo(msg),
                )
            })?,
    };

    if rnd_skill_level(snap, char_id, SKILL_SCIENCE) < 5 {
        let msg = "Starting R&D research requires Science V".to_string();
        return Err(BridgeRpcError::with_client_error(
            "ErrorNoRelevantResearchSkills",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }

    let has_eng_5 = rnd_skill_level(snap, char_id, SKILL_MECHANICS) >= 5
        || rnd_skill_level(snap, char_id, SKILL_POWER_GRID_MANAGEMENT) >= 5
        || rnd_skill_level(snap, char_id, SKILL_CPU_MANAGEMENT) >= 5;
    if !has_eng_5 {
        let msg = "Starting R&D research requires Mechanics V, Power Grid Management V, or CPU Management V".to_string();
        return Err(BridgeRpcError::with_client_error(
            "ErrorNoRelevantResearchSkills",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }

    let field_lvl = rnd_skill_level(snap, char_id, req_field_skill);
    if field_lvl < 1 {
        let msg = format!(
            "Starting R&D research with agent {} requires field skill {req_field_skill} >= 1",
            agent_info.agent_id
        );
        return Err(BridgeRpcError::with_client_error(
            "ErrorNoRelevantResearchSkills",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }

    let entries = super::agents_standings_arcs::load_rnd_research_entries(snap, char_id);
    let already_active = entries.iter().any(|e| e.agent_id == agent_info.agent_id);
    if !already_active {
        let rpm_lvl = rnd_skill_level(snap, char_id, SKILL_RESEARCH_PROJECT_MANAGEMENT).min(5);
        let max_agents = (1 + rpm_lvl as usize).min(6);
        if entries.len() >= max_agents {
            let msg = format!(
                "Character already has {} active R&D agents (maximum {max_agents} with Research Project Management {rpm_lvl})",
                entries.len()
            );
            return Err(BridgeRpcError::with_client_error(
                "MaxResearchAgentsReached",
                msg.clone(),
                ClientError::CustomInfo(msg),
            ));
        }
    }

    let req_st = match agent_info.level {
        1 => -1.99,
        2 => 1.0,
        3 => 3.0,
        4 => 5.0,
        _ => 7.0,
    };
    let fac_id = ctx
        .sde
        .npc_corporations
        .get(&agent_info.corporation_id)
        .and_then(|c| c.faction_id)
        .map(i64::from);
    let eff_any = super::agents_standings_arcs::compute_effective_agent_standing(
        ctx,
        snap,
        char_id,
        agent_info.agent_id,
        agent_info.corporation_id,
        fac_id,
    );
    if eff_any < req_st {
        let msg = format!(
            "R&D agent {} (level {}) requires effective standing >= {req_st:.1} (have {eff_any:.2})",
            agent_info.agent_id, agent_info.level
        );
        return Err(BridgeRpcError::with_client_error(
            "InsufficientAgentStanding",
            msg.clone(),
            ClientError::CustomInfo(msg),
        ));
    }
    if agent_info.level > 1 {
        let eff_corp = super::agents_standings_arcs::compute_effective_agent_standing(
            ctx,
            snap,
            char_id,
            0,
            agent_info.corporation_id,
            None,
        );
        let min_corp_st = req_st - 2.0;
        if eff_corp < min_corp_st {
            let msg = format!(
                "R&D agent {} (level {}) requires effective corporation standing >= {min_corp_st:.1} (have {eff_corp:.2})",
                agent_info.agent_id, agent_info.level
            );
            return Err(BridgeRpcError::with_client_error(
                "InsufficientAgentStanding",
                msg.clone(),
                ClientError::CustomInfo(msg),
            ));
        }
    }

    Ok((req_field_skill, field_lvl))
}

/// Computes R&D RP/day (`feat:pve.research-agent-rp-formula`):
/// `RP/day = (1 + (20 + 5*Negotiation + agentStanding)/100) * (fieldSkill + agentLevel)^2`
/// where `agentStanding` is personal standing with the agent, modified by Connections only after
/// at least one mission has been completed for that agent (and by Diplomacy when negative).
pub fn compute_rnd_rp_per_day(
    ctx: &ServerContext,
    snap: &WorldStateSnapshot,
    char_id: i64,
    agent_id: i64,
    agent_level: u8,
    field_skill_lvl: u8,
) -> f64 {
    let neg_lvl = rnd_skill_level(snap, char_id, SKILL_NEGOTIATION).min(5) as f64;
    let raw_agent_st = snap
        .characters
        .get(&char_id)
        .and_then(|c| c.standings.get(&agent_id))
        .copied()
        .unwrap_or(0.0);
    let agent_st =
        if has_completed_mission_with_agent(snap, char_id, agent_id) || raw_agent_st < 0.0 {
            super::agents_standings_arcs::compute_effective_standing_breakdown(
                ctx,
                snap,
                char_id,
                agent_id,
                raw_agent_st,
                true,
            )
            .0
        } else {
            raw_agent_st.clamp(-10.0, 10.0)
        };
    let mult = 1.0 + (20.0 + 5.0 * neg_lvl + agent_st) / 100.0;
    let base = (field_skill_lvl.min(5) as f64) + (agent_level as f64);
    mult * base.powi(2)
}

pub fn max_affordable_datacores(total_rp: f64) -> i32 {
    if total_rp <= 0.0 {
        0
    } else {
        (total_rp / 100.0).floor() as i32
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StorylineCounterState {
    counts: HashMap<String, u32>,
}

fn storyline_counter_note_id(char_id: i64) -> i64 {
    -(8_400_000_000_000_i64.saturating_add(char_id.abs()))
}

/// Identifies InterBus and all Factional Warfare militia corporations purely from SDE faction and
/// NPC corporation records (`feat:pve.storyline-offer-counter`).
pub fn is_interbus_or_militia_corp(sde: &SdeRegistry, corp_id: i64) -> bool {
    if sde
        .factions
        .values()
        .any(|f| f.militia_corporation_id == Some(corp_id))
    {
        return true;
    }
    let Some(corp) = sde.npc_corporations.get(&corp_id) else {
        return false;
    };
    if corp.name.eq_ignore_ascii_case("InterBus") {
        return true;
    }
    corp.faction_id
        .and_then(|fid| sde.factions.get(&fid))
        .is_some_and(|f| f.name.eq_ignore_ascii_case("InterBus"))
}

fn stargate_jump_distances(sde: &SdeRegistry, origin: SolarSystemId) -> HashMap<SolarSystemId, u32> {
    let mut adj: HashMap<SolarSystemId, Vec<SolarSystemId>> = HashMap::new();
    for j in sde.jumps.values() {
        adj.entry(j.from_solar_system_id)
            .or_default()
            .push(j.to_solar_system_id);
    }
    let mut dist = HashMap::new();
    let mut q = VecDeque::new();
    dist.insert(origin, 0);
    q.push_back(origin);
    for _ in 0..sde.solar_systems.len().max(1) {
        let Some(cur) = q.pop_front() else {
            break;
        };
        let next_d = dist[&cur] + 1;
        if let Some(neighbors) = adj.get(&cur) {
            for &nb in neighbors {
                if !dist.contains_key(&nb) {
                    dist.insert(nb, next_d);
                    q.push_back(nb);
                }
            }
        }
    }
    dist
}

/// Increments the `(faction_id, level)` mission counter and, on every 16th completion,
/// selects the nearest qualifying Storyline agent and returns `(storyline_agent_id, level)`
/// (`feat:pve.storyline-offer-counter`).
pub fn record_mission_completion_and_resolve_storyline(
    ctx: &ServerContext,
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    completed_agent: &AgentInfo,
) -> Option<(i64, u8)> {
    record_agent_mission_completed(snap, char_id, completed_agent.agent_id);
    if !is_storyline_qualifying_agent_type(completed_agent.agent_type_id)
        || is_interbus_or_militia_corp(&ctx.sde, completed_agent.corporation_id)
    {
        return None;
    }
    let faction_id = ctx
        .sde
        .npc_corporations
        .get(&completed_agent.corporation_id)
        .and_then(|c| c.faction_id)?;
    let origin_sys_id = completed_agent.solar_system_id?;
    let level = completed_agent.level.clamp(1, 5);

    let nid = storyline_counter_note_id(char_id);
    let legacy_seed = if snap.owner_notes.contains_key(&nid) {
        0
    } else {
        snap.mission_tally.get(&char_id).copied().unwrap_or(0)
    };
    let mut state: StorylineCounterState = snap
        .owner_notes
        .get(&nid)
        .and_then(|n| serde_json::from_str(&n.note).ok())
        .unwrap_or_default();
    let key = format!("{faction_id}:{level}");
    let entry = state.counts.entry(key).or_insert(legacy_seed);
    *entry += 1;
    let count = *entry;
    if let Ok(note) = serde_json::to_string(&state) {
        snap.owner_notes.insert(
            nid,
            OwnerNoteRecord {
                note_id: nid,
                character_id: -5,
                item_id: char_id,
                label: format!("storyline_counter:{char_id}"),
                note,
                timestamp_unix: 0,
            },
        );
    }
    if count % 16 != 0 {
        return None;
    }

    let origin_sys = ctx.sde.solar_systems.get(&origin_sys_id)?;
    let require_highsec = origin_sys.security_status >= 0.45;
    let origin_pos = DVec3::from_array(origin_sys.galactic_pos_ly);
    let jump_dists = stargate_jump_distances(&ctx.sde, origin_sys_id);

    let eligible: Vec<&AgentInfo> = ctx
        .sde
        .agents
        .values()
        .filter(|a| is_storyline_agent_type(a.agent_type_id))
        .filter(|a| !is_interbus_or_militia_corp(&ctx.sde, a.corporation_id))
        .filter(|a| {
            ctx.sde
                .npc_corporations
                .get(&a.corporation_id)
                .and_then(|c| c.faction_id)
                == Some(faction_id)
        })
        .filter(|a| {
            let Some(sid) = a.solar_system_id else {
                return false;
            };
            let Some(sys) = ctx.sde.solar_systems.get(&sid) else {
                return false;
            };
            !require_highsec || sys.security_status >= 0.45
        })
        .collect();

    let has_exact_level = eligible.iter().any(|a| a.level == level);
    let mut candidates: Vec<(&AgentInfo, u32, f64)> = eligible
        .into_iter()
        .filter(|a| {
            if has_exact_level {
                a.level == level
            } else {
                a.agent_type_id == AGENT_TYPE_GENERIC_STORYLINE || a.level == level
            }
        })
        .map(|a| {
            let sid = a.solar_system_id.unwrap_or(origin_sys_id);
            let jumps = jump_dists.get(&sid).copied().unwrap_or(u32::MAX);
            let ly = ctx
                .sde
                .solar_systems
                .get(&sid)
                .map(|s| DVec3::from_array(s.galactic_pos_ly).distance(origin_pos))
                .unwrap_or(f64::MAX);
            (a, jumps, ly)
        })
        .collect();

    candidates.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.0.agent_id.cmp(&b.0.agent_id))
    });

    let has_pending_offer = |agent_id: i64| -> bool {
        snap.missions
            .iter_by_character(char_id)
            .any(|m| m.agent_id == agent_id && m.state.is_active())
    };

    candidates
        .iter()
        .find(|(a, _, _)| !has_pending_offer(a.agent_id))
        .or_else(|| candidates.first())
        .map(|(a, _, _)| (a.agent_id, level))
}

/// Selects a repeatable Storyline `MissionTemplate` matching `level` (`1..=5`) via SDE dungeon
/// difficulty and seeded recency weighting across archived storyline history.
pub fn select_storyline_mission_for_level<'a>(
    sde: &'a SdeRegistry,
    missions: &MissionInstanceStore,
    char_id: i64,
    level: u8,
) -> Option<&'a MissionTemplate> {
    let target_diff = u32::from(level.clamp(1, 5));
    let mut storyline_hist: Vec<&eve_db::MissionHistoryEntry> = missions
        .iter_history_by_character(char_id)
        .filter(|e| {
            sde.missions
                .get(&e.template_id)
                .is_some_and(is_storyline_template)
        })
        .collect();
    storyline_hist.sort_by(|a, b| {
        (b.ended_at_unix, b.instance_id).cmp(&(a.ended_at_unix, a.instance_id))
    });
    let recent_templates: Vec<u32> = storyline_hist.iter().take(3).map(|e| e.template_id).collect();
    let seed = mission_offer_selection_seed(
        char_id,
        i64::from(target_diff),
        storyline_hist.len() as u64,
    );

    let level_candidates: Vec<&'a MissionTemplate> = sde
        .missions
        .values()
        .filter(|sm| {
            is_storyline_template(sm)
                && !missions.contains_character_template(char_id, sm.mission_id)
                && sm
                    .dungeon_id
                    .and_then(|did| sde.dungeons.get(&did))
                    .and_then(|d| d.difficulty)
                    == Some(target_diff)
        })
        .collect();
    select_weighted_mission_template(&level_candidates, &recent_templates, seed).or_else(|| {
        let all_candidates: Vec<&'a MissionTemplate> = sde
            .missions
            .values()
            .filter(|sm| {
                is_storyline_template(sm)
                    && !missions.contains_character_template(char_id, sm.mission_id)
            })
            .collect();
        select_weighted_mission_template(&all_candidates, &recent_templates, seed)
    })
}

#[cfg(test)]
#[path = "agents_missions_helpers_tests.rs"]
mod agents_missions_helpers_tests;


