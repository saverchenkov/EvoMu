//! `notify_emitters_skills_trade_godma` — Server-side V24 notification emitters & handlers for
//! skills, injectors, milestones, redeeming, trade priming, market repackage, Godma, and localization.

#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    OnAllowWarUpdated, OnCfgDataChanged, OnEffectMessage, OnModuleAttributeChanges,
    OnMultipleCharactersTrainingUpdated, OnNesIntroStateChanged, OnNonDiminishingInjectionsAdded,
    OnNonDiminishingInjectionsRemoved, OnPlayerStateUpdated, OnPlexDepositFailed,
    OnPlexWithdrawFailed, OnPodOrCorvetteAssembly, OnPrimingNeededForTradeItems,
    OnRedeemingQueueUpdated, OnSellRepackageErrors, OnServerMessage, OnSkillBundleInjected,
    OnSkillForcedRefresh, OnSubscriptionChangedServer, OnSubscriptionTimeUpdateServer,
};
use crate::router::{NotificationTarget, ServerContext};
use crate::services::notify_emitters_character_services::{
    emit_alpha_injection_available,
    emit_datacore_bought, emit_milestone_timer_started,
};
use eve_db::{
    InventoryFlag, IskCents, WorldStateSnapshot,
};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::TypeId;
use crate::services::notify_emitters_space_dungeons::emit_module_activation_godma_notifications;
use std::collections::BTreeMap;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RndResearchEntry {
    pub agent_id: i64,
    pub research_type_id: TypeId,
    pub points_per_day: f64,
    pub initial_points: f64,
    pub started_unix: u64,
}

pub(crate) fn rnd_research_note_id(char_id: i64) -> i64 {
    -(5_100_000_000_000_i64.saturating_add(char_id.abs()))
}

pub fn load_rnd_research_entries(
    snap: &WorldStateSnapshot,
    char_id: i64,
) -> Vec<RndResearchEntry> {
    snap.owner_notes
        .get(&rnd_research_note_id(char_id))
        .and_then(|n| serde_json::from_str(&n.note).ok())
        .unwrap_or_default()
}

pub fn save_rnd_research_entries(
    snap: &mut WorldStateSnapshot,
    char_id: i64,
    entries: &[RndResearchEntry],
) {
    let nid = rnd_research_note_id(char_id);
    if let Ok(note) = serde_json::to_string(entries) {
        snap.owner_notes.insert(
            nid,
            eve_db::OwnerNoteRecord {
                note_id: nid,
                character_id: -5,
                item_id: char_id,
                label: format!("rnd_research:{char_id}"),
                note,
                timestamp_unix: 0,
            },
        );
    }
    snap.char_research_agents.insert(
        char_id,
        entries
            .iter()
            .map(|e| eve_db::CharacterResearchAgentRecord {
                agent_id: e.agent_id,
                skill_type_id: e.research_type_id as u32,
                started_at_unix: e.started_unix,
                points_per_day: e.points_per_day,
                remainder_points: e.initial_points,
            })
            .collect(),
    );
}

fn is_alpha_avail_notified(snap: &WorldStateSnapshot, char_id: i64) -> bool {
    snap.kv(eve_db::Ns::AlphaAvailNotified)
        .get::<bool>(char_id, "")
        .unwrap_or(false)
}

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

const SHIP_ATTR_DELTA_EPS: f64 = 1e-9;

fn resolved_ship_attr_val(
    ctx: &ServerContext,
    attrs: &BTreeMap<u16, f64>,
    attr_id: u16,
) -> f64 {
    attrs.get(&attr_id).copied().unwrap_or_else(|| {
        ctx.sde
            .attributes
            .get(&attr_id)
            .map(|a| a.default_value)
            .unwrap_or(0.0)
    })
}

/// Evaluates and snapshots all ship attributes (including hold capacities and fitting loads).
pub(crate) fn snapshot_ship_fitting_attrs(
    ctx: &ServerContext,
    fit: &eve_dogma::ShipFittingEngine,
) -> BTreeMap<u16, f64> {
    let eval_ctx = fit.evaluated_context(&ctx.sde);
    let mut attr_ids_set: std::collections::BTreeSet<u16> = eval_ctx
        .ship
        .base_attributes
        .keys()
        .copied()
        .chain(eval_ctx.ship.modifiers.iter().map(|m| m.target_attribute_id))
        .collect();
    for attr_id in [
        eve_sde::attr_ids::CPU_LOAD,
        eve_sde::attr_ids::POWER_LOAD,
        eve_sde::attr_ids::CAPACITY,
        eve_sde::attr_ids::DRONE_CAPACITY,
        908, // shipMaintenanceBayCapacity
        912, // fleetHangarCapacity
    ] {
        attr_ids_set.insert(attr_id);
    }
    attr_ids_set
        .into_iter()
        .map(|attr_id| (attr_id, eval_ctx.ship.get_attribute(attr_id, &ctx.sde)))
        .collect()
}

/// Rebuilds `ship_id`'s fitting and snapshots its ship attributes when accessible.
pub(crate) fn snapshot_ship_fitting_attrs_for_ship(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
) -> Option<BTreeMap<u16, f64>> {
    ctx.get_or_rebuild_ship_fitting(char_id, ship_id)
        .ok()
        .map(|fit| snapshot_ship_fitting_attrs(ctx, &fit))
}

/// Returns true if any ship attribute differs by more than [`SHIP_ATTR_DELTA_EPS`].
pub(crate) fn ship_fitting_attrs_have_delta(
    ctx: &ServerContext,
    before: &BTreeMap<u16, f64>,
    after: &BTreeMap<u16, f64>,
) -> bool {
    before
        .keys()
        .chain(after.keys())
        .copied()
        .collect::<std::collections::BTreeSet<u16>>()
        .into_iter()
        .any(|attr_id| {
            let old_val = resolved_ship_attr_val(ctx, before, attr_id);
            let new_val = resolved_ship_attr_val(ctx, after, attr_id);
            old_val.is_finite()
                && new_val.is_finite()
                && (new_val - old_val).abs() > SHIP_ATTR_DELTA_EPS
        })
}

pub(crate) fn emit_ship_fitting_attr_changes(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    before: &BTreeMap<u16, f64>,
    after: &BTreeMap<u16, f64>,
) {
    let now_ft = ctx.now_system_sim_filetime_ticks_for_ship(char_id, ship_id);
    let mut keys: std::collections::BTreeSet<u16> = before.keys().copied().collect();
    keys.extend(after.keys().copied());
    keys.insert(eve_sde::attr_ids::CPU_LOAD);
    keys.insert(eve_sde::attr_ids::POWER_LOAD);
    let mut changes = Vec::new();
    for attr_id in keys {
        let old_val = resolved_ship_attr_val(ctx, before, attr_id);
        let new_val = resolved_ship_attr_val(ctx, after, attr_id);
        if !old_val.is_finite() || !new_val.is_finite() {
            continue;
        }
        if (new_val - old_val).abs() > SHIP_ATTR_DELTA_EPS
            || matches!(
                attr_id,
                eve_sde::attr_ids::CPU_LOAD | eve_sde::attr_ids::POWER_LOAD
            )
        {
            changes.push(PyRep::Tuple(vec![
                PyRep::String("OnModuleAttributeChange".into()),
                PyRep::Integer(char_id),
                PyRep::Integer(ship_id),
                PyRep::Integer(i64::from(attr_id)),
                PyRep::Integer(now_ft),
                PyRep::Real(new_val),
                PyRep::Real(old_val),
                PyRep::None,
            ]));
        }
    }
    if !changes.is_empty() {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnModuleAttributeChanges {
                changes: PyRep::List(changes),
            },
        );
    }
}

/// Diffs `before` against `after_fit` and emits `OnModuleAttributeChanges` for ship deltas.
pub(crate) fn emit_ship_fitting_attr_changes_from_fit(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    before_opt: Option<&BTreeMap<u16, f64>>,
    after_fit: &eve_dogma::ShipFittingEngine,
    only_if_changed: bool,
) -> Option<BTreeMap<u16, f64>> {
    let before = before_opt?;
    let after = snapshot_ship_fitting_attrs(ctx, after_fit);
    if only_if_changed && !ship_fitting_attrs_have_delta(ctx, before, &after) {
        return Some(after);
    }
    emit_ship_fitting_attr_changes(ctx, char_id, ship_id, before, &after);
    Some(after)
}

/// Rebuilds `ship_id`'s fitting, diffs against `before_opt`, and emits `OnModuleAttributeChanges`.
pub(crate) fn emit_ship_fitting_attr_changes_for_ship(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    before_opt: Option<&BTreeMap<u16, f64>>,
    only_if_changed: bool,
) -> Option<BTreeMap<u16, f64>> {
    before_opt?;
    let after_fit = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok()?;
    emit_ship_fitting_attr_changes_from_fit(
        ctx,
        char_id,
        ship_id,
        before_opt,
        &after_fit,
        only_if_changed,
    )
}
/// Clears the Alpha injector ready notification latch when an Alpha injector is consumed.
pub fn clear_alpha_avail_notified(snap: &mut WorldStateSnapshot, char_id: i64) {
    snap.kv_mut(eve_db::Ns::AlphaAvailNotified)
        .remove(char_id, "");
}

/// Emits `OnNonDiminishingInjectionsAdded(amount)` (`1` arg, `id_type = "charid"`).
// parity: notify:OnNonDiminishingInjectionsAdded
pub fn emit_non_diminishing_injections_added(ctx: &ServerContext, char_id: i64, added_qty: i64) {
    if added_qty <= 0 {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnNonDiminishingInjectionsAdded { amount: added_qty },
    );
}

/// Emits `OnNonDiminishingInjectionsRemoved()` (`0` args, `id_type = "charid"`).
// parity: notify:OnNonDiminishingInjectionsRemoved
pub fn emit_non_diminishing_injections_removed(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnNonDiminishingInjectionsRemoved {},
    );
}

/// Emits `OnSkillBundleInjected(numberOfSkills, sp)` (`2` args, `id_type = "charid"`).
pub fn emit_skill_bundle_injected(ctx: &ServerContext, char_id: i64, num_skills: i64, sp: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnSkillBundleInjected {
            number_of_skills: num_skills,
            sp,
        },
    );
}

/// Emits `OnSkillForcedRefresh()` (`0` args, `id_type = "charid"`).
// parity: notify:OnSkillForcedRefresh
pub fn emit_skill_forced_refresh(ctx: &ServerContext, char_id: i64) {
    ctx.emit_typed(NotificationTarget::Character(char_id), OnSkillForcedRefresh {});
}

/// Emits `OnMultipleCharactersTrainingUpdated()` (`0` args, `id_type = "charid"`) to all characters on `user_id`.
// parity: notify:OnMultipleCharactersTrainingUpdated
pub fn emit_multiple_characters_training_updated(ctx: &ServerContext, user_id: u64) {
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
            OnMultipleCharactersTrainingUpdated {},
        );
    }
}

/// Emits `OnMilestoneTimerStarted(timeLeft)` (`1` arg, `id_type = "charid"`).
// parity: notify:OnMilestoneTimerStarted
pub fn emit_login_milestone_timer_started(ctx: &ServerContext, char_id: i64, time_left_ft: i64) {
    emit_milestone_timer_started(ctx, char_id, time_left_ft);
}

/// Evaluates expired 24-hour Daily Alpha Injector cooldowns on cluster tick.
// parity: notify:OnAlphaInjectionAvailable
pub fn sweep_due_login_milestones_and_alpha_injectors(ctx: &ServerContext, _now_unix: u64) {
    let now_ft = ctx.now_blueos_filetime_ticks();

    let candidates = ctx.db.with_snapshot(|snap| {
        let cooldowns = super::implant_plugging::load_alpha_injector_cooldowns(snap);
        if cooldowns.is_empty() {
            return Vec::new();
        }
        let mut alpha_ready = Vec::new();
        let mut cd_cids: Vec<i64> = cooldowns.keys().copied().collect();
        cd_cids.sort_unstable();
        for cid in cd_cids {
            let Some(&last_ft) = cooldowns.get(&cid) else {
                continue;
            };
            let is_alpha = snap
                .characters
                .get(&cid)
                .is_some_and(|c| c.clone_grade <= 1);
            if !is_alpha
                || now_ft
                    < last_ft.saturating_add(super::implant_plugging::ALPHA_INJECTOR_COOLDOWN_TICKS)
                || is_alpha_avail_notified(snap, cid)
            {
                continue;
            }
            alpha_ready.push(cid);
        }
        alpha_ready
    });

    if candidates.is_empty() {
        return;
    }

    let ready_alpha_chars = ctx.db.with_mut_snapshot(|snap| {
        let mut to_emit = Vec::new();
        for cid in candidates {
            if !is_alpha_avail_notified(snap, cid) {
                let _ = snap
                    .kv_mut(eve_db::Ns::AlphaAvailNotified)
                    .set(cid, "", &true);
                to_emit.push(cid);
            }
        }
        to_emit
    });

    for cid in ready_alpha_chars {
        emit_alpha_injection_available(ctx, cid);
    }
}

/// Emits `OnRedeemingQueueUpdated()` (`0` args, `id_type = "charid"`) to `preferred_char_id` or all characters on `user_id`.
// parity: notify:OnRedeemingQueueUpdated
pub fn emit_redeeming_queue_updated_for_user(
    ctx: &ServerContext,
    user_id: u64,
    preferred_char_id: Option<i64>,
) {
    let char_ids: Vec<i64> = if let Some(cid) = preferred_char_id {
        vec![cid]
    } else {
        ctx.db.with_snapshot(|snap| {
            let mut ids: Vec<i64> = snap
                .characters
                .values()
                .filter(|c| c.user_id == user_id)
                .map(|c| c.character_id)
                .collect();
            ids.sort_unstable();
            ids
        })
    };
    for cid in char_ids {
        ctx.emit_typed(NotificationTarget::Character(cid), OnRedeemingQueueUpdated {});
    }
}

/// Emits `OnPodOrCorvetteAssembly(item_id, type_id)` (`2` args, `id_type = "charid"`).
// parity: notify:OnPodOrCorvetteAssembly
pub fn emit_pod_or_corvette_assembly(
    ctx: &ServerContext,
    char_id: i64,
    item_id: i64,
    type_id: TypeId,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnPodOrCorvetteAssembly {
            item_id,
            type_id: i64::from(type_id),
        },
    );
}

/// Emits `OnPlayerStateUpdated(playerState)` (`1` arg, `id_type = "charid"`).
// parity: notify:OnPlayerStateUpdated
pub fn emit_player_state_updated(ctx: &ServerContext, char_id: i64, player_state_rep: PyRep) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnPlayerStateUpdated {
            player_state: player_state_rep,
        },
    );
}

/// Emits `OnSubscriptionChangedServer(newState)` (`1` arg, `id_type = "charid"`).
// parity: notify:OnSubscriptionChangedServer
pub fn emit_subscription_changed_server(ctx: &ServerContext, char_id: i64, new_grade: u32) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnSubscriptionChangedServer {
            new_state: i64::from(new_grade),
        },
    );
}

/// Emits `OnSubscriptionTimeUpdateServer(omegaTime)` (`1` arg, `id_type = "charid"`) to all characters on `user_id`.
// parity: notify:OnSubscriptionTimeUpdateServer
pub fn emit_subscription_time_update_server(ctx: &ServerContext, user_id: u64, until_unix: u64) {
    let omega_ft = if until_unix > 0 {
        ctx.wall_unix_to_filetime(until_unix)
    } else {
        eve_db::clock::WallFileTime::ZERO
    };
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
            OnSubscriptionTimeUpdateServer {
                omega_time: omega_ft,
            },
        );
    }
}

/// Handles `corpRegistry.SetAllowWar` / `GetAllowWar`, emitting `OnAllowWarUpdated(corpID, allowWar)`
/// strictly to `NotificationTarget::Corporation(corp_id)` (`id_type = "corpid"`).
// parity: notify:OnAllowWarUpdated
/// Emits `OnAllowWarUpdated(corpID, allowWar)` to all online members of `corp_id`.
// parity: notify:OnAllowWarUpdated
pub fn emit_allow_war_updated(ctx: &ServerContext, corp_id: i64, allow_war: bool) {
    ctx.emit_typed(
        NotificationTarget::Corporation(corp_id),
        OnAllowWarUpdated { corp_id, allow_war },
    );
}

/// Emits `OnNesIntroStateChanged(character_id, new_state_id)` (`2` args, `id_type = "charid"`).
// parity: notify:OnNesIntroStateChanged
pub fn emit_nes_intro_state_changed(ctx: &ServerContext, char_id: i64, new_state_id: i64) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnNesIntroStateChanged {
            character_id: char_id,
            new_state_id,
        },
    );
}

pub use crate::services::crate_loot_service::handle_crate_service;


/// R&D agent prerequisite skill type IDs shared by datacore resolution and agent access checks.
pub const SKILL_SCIENCE: TypeId = 3402;
pub const SKILL_RESEARCH_PROJECT_MANAGEMENT: TypeId = 12179;

/// Resolves the group-333 Datacore `TypeId` matching a group-270 R&D science field skill via SDE
/// dogma attribute `182` (`requiredSkill1`). Returns `None` for non-research skills and for science
/// skills that have no corresponding Datacore in the V24 SDE (`feat:pve.datacore-purchase`).
pub fn resolve_datacore_for_research_skill(
    sde: &eve_sde::SdeRegistry,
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

/// Returns the maximum whole number of datacores purchasable at `100` RP each from `total_rp`.
pub fn max_affordable_datacores(total_rp: f64) -> i32 {
    if total_rp <= 0.0 {
        0
    } else {
        (total_rp / 100.0).floor() as i32
    }
}

/// Extracted R&D agent datacore purchase handler (action `14`), emitting `OnDatacoreBought(charID, agentID, balance)`.
// parity: notify:OnDatacoreBought
pub fn handle_rnd_buy_datacores(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    agent_id: i64,
    sys_id: u32,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let qty_opt = match args.get(2).and_then(|a| a.as_i64()) {
        Some(raw) => i32::try_from(raw).ok().filter(|&q| (1..=100_000).contains(&q)),
        None => Some(1),
    };
    let Some(qty) = qty_opt else {
        return Err(err(
            "InvalidDatacoreQuantity",
            "Datacore quantity must be between 1 and 100,000",
        ));
    };
    let Some(agent_info) = ctx.sde.agents.get(&agent_id) else {
        return Err(err(
            "UnknownAgent",
            format!("R&D agent {agent_id} does not exist in SDE"),
        ));
    };
    if session.station_id.is_none()
        || agent_info.solar_system_id.is_some_and(|asys| asys != sys_id)
        || agent_info.station_id != session.station_id
    {
        return Err(err(
            "AgentNotCoLocated",
            format!("Must be docked in R&D agent {agent_id}'s station to redeem datacores"),
        ));
    }
    let now_unix = ctx.now_unix();
    let Some(station_id) = session.station_id else {
        return Err(err(
            "AgentNotCoLocated",
            format!("Must be docked in R&D agent {agent_id}'s station to redeem datacores"),
        ));
    };
    let (item_id, dc_type_id, rem_rp, bal_after_isk) = ctx.db.try_with_mut_snapshot(|snap| {
        let mut entries = load_rnd_research_entries(snap, char_id);
        let Some(entry) = entries.iter_mut().find(|e| e.agent_id == agent_id) else {
            return Err(err(
                "ResearchNotActive",
                format!("No active R&D research with agent {agent_id}"),
            ));
        };
        let Some(dc_type_id) = resolve_datacore_for_research_skill(
            &ctx.sde,
            entry.research_type_id,
        ) else {
            return Err(err(
                "InvalidResearchSkill",
                format!("Research field {} does not produce a redeemable SDE datacore", entry.research_type_id),
            ));
        };
        let elapsed_days = (now_unix.saturating_sub(entry.started_unix) as f64) / 86_400.0;
        let total_rp = entry.initial_points + entry.points_per_day * elapsed_days;
        let max_offered = max_affordable_datacores(total_rp);
        let rp_cost = 100.0 * (qty as f64);
        if qty > max_offered || total_rp + 1e-6 < rp_cost {
            return Err(err(
                "InsufficientResearchPoints",
                format!("Buying {qty} datacore(s) requires {rp_cost:.1} RP, character has {total_rp:.1} RP (max {max_offered})"),
            ));
        }
        // DERIVED: 10,000 ISK per datacore redemption fee
        let isk_cost = IskCents::from_isk(10_000 * i64::from(qty));
        let Some(ch) = snap.characters.get_mut(&char_id) else {
            return Err(err("CharacterNotFound", format!("Character {char_id} not found")));
        };
        if ch.balance < isk_cost {
            return Err(err(
                "InsufficientFunds",
                "Insufficient ISK to redeem R&D datacores",
            ));
        }
        ch.balance = ch.balance.checked_sub(isk_cost).unwrap_or(IskCents(0));
        let bal_after = ch.balance;
        let bal_wire = bal_after.to_wire_f64();
        snap.append_journal(
            char_id,
            "DatacoreFee",
            IskCents(-isk_cost.0),
            bal_after,
            format!("Redeemed {qty} datacore(s) from R&D agent {agent_id}"),
        );
        let rem_rp = (total_rp - rp_cost).max(0.0);
        entry.initial_points = rem_rp;
        entry.started_unix = now_unix;
        save_rnd_research_entries(snap, char_id, &entries);
        let granted = crate::domain::items::grant_item_in_snap(
            None,
            snap,
            None,
            crate::domain::items::GrantItemRequest::explicit(
                char_id,
                station_id,
                InventoryFlag::Hangar,
                dc_type_id,
                qty,
            ),
        )
        .map_err(crate::services::domain_err_to_rpc)?;
        Ok((granted.item.item_id, dc_type_id, rem_rp, bal_wire))
    })?;
    emit_datacore_bought(ctx, char_id, agent_id, bal_after_isk);
    Ok(PyRep::keyval([
        ("agentID", PyRep::Integer(agent_id)),
        ("datacoreItemID", PyRep::Integer(item_id)),
        ("datacoreTypeID", PyRep::Integer(dc_type_id as i64)),
        ("quantity", PyRep::Integer(qty as i64)),
        ("remainingResearchPoints", PyRep::Real(rem_rp)),
    ]))
}

/// Emits `OnPrimingNeededForTradeItems(itemIDsToPrime)` (`1` arg, `id_type = "charid"`) to the trade partner.
// parity: notify:OnPrimingNeededForTradeItems
pub fn emit_priming_needed_for_trade_items(
    ctx: &ServerContext,
    partner_char_id: i64,
    item_ids: &[i64],
) {
    if item_ids.is_empty() || partner_char_id <= 0 {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::Character(partner_char_id),
        OnPrimingNeededForTradeItems {
            item_ids_to_prime: item_ids.to_vec(),
        },
    );
}

/// Counts how many items in a multi-sell order are assembled and damaged (hull, armor, or fitted module/heat damage).
pub fn count_damaged_sell_items(
    snap: &eve_db::WorldStateSnapshot,
    damaged_fitted_ships: &std::collections::HashSet<i64>,
    char_id: i64,
    caller_corp_id: i64,
    use_corp: bool,
    parsed_items: &[(i64, u32, i64, eve_db::IskCents, i32, i64)],
) -> i64 {
    let mut damaged_count: i64 = 0;
    for (station_id, type_id, raw_item_id, _, _, _) in parsed_items {
        let candidate_opt = if *raw_item_id > 0 {
            snap.items.get(raw_item_id)
        } else {
            snap.items.values().find(|i| {
                i.type_id == *type_id
                    && i.singleton
                    && (snap.is_item_consumable_by(i, char_id, Some(*station_id), None)
                        || (use_corp
                            && i.owner_id == caller_corp_id
                            && i.location_id == *station_id
                            && i.flag != eve_db::InventoryFlag::Locked
                            && !snap.is_item_locked_in_contract_or_job(i.item_id)))
            })
        };
        if let Some(item) = candidate_opt {
            if item.singleton {
                let hull_or_armor_dmg = item
                    .dynamic_attributes
                    .get(&eve_sde::attr_ids::DAMAGE)
                    .copied()
                    .unwrap_or(0.0)
                    > 0.0
                    || item
                        .dynamic_attributes
                        .get(&eve_sde::attr_ids::ARMOR_DAMAGE)
                        .copied()
                        .unwrap_or(0.0)
                        > 0.0;
                let module_dmg = damaged_fitted_ships.contains(&item.item_id);
                if hull_or_armor_dmg || module_dmg {
                    damaged_count += 1;
                }
            }
        }
    }
    damaged_count
}

/// Emits `OnSellRepackageErrors(repackageErrorCount)` (`1` arg, `id_type = "charid"`).
// parity: notify:OnSellRepackageErrors
pub fn emit_sell_repackage_errors(
    ctx: &ServerContext,
    char_id: i64,
    error_code: &str,
    count: i64,
) {
    if count <= 0 || error_code != "CantRepackageDamagedItem" {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnSellRepackageErrors {
            repackage_error_count: PyRep::Dict(vec![(
                PyRep::String("CantRepackageDamagedItem".into()),
                PyRep::Integer(count),
            )]),
        },
    );
}

pub use crate::services::fitting_module_online::{
    handle_dogma_set_module_online, handle_dogma_take_module_offline,
};

/// Emits `OnGodmaEffectInfo` for a module activation event.
// parity: notify:OnGodmaEffectInfo
pub fn emit_godma_effect_info_for_module(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    module_id: i64,
    module_type_id: TypeId,
    effect_name: &str,
    duration_s: f64,
    target_id_opt: Option<i64>,
) {
    emit_module_activation_godma_notifications(
        ctx,
        char_id,
        ship_id,
        module_id,
        module_type_id,
        effect_name,
        duration_s,
        target_id_opt,
    );
}

/// Emits V24-conformant 7-column `OnCfgDataChanged("evelocations", [locationID, locationName, solarSystemID, x, y, z, None])`
/// (`id_type = "solarsystemid"`) matching `config_service.rs` `evelocations` schema.
// parity: notify:OnCfgDataChanged
pub fn emit_structure_cfg_data_changed(
    ctx: &ServerContext,
    sys_id: u32,
    structure_id: i64,
    new_name: &str,
    pos: [f64; 3],
) {
    ctx.emit_typed(
        NotificationTarget::SolarSystem(sys_id),
        OnCfgDataChanged {
            what: "evelocations".into(),
            data: PyRep::List(vec![
                PyRep::Integer(structure_id),
                PyRep::String(new_name.to_string()),
                PyRep::Integer(i64::from(sys_id)),
                PyRep::Real(pos[0]),
                PyRep::Real(pos[1]),
                PyRep::Real(pos[2]),
                PyRep::None,
            ]),
        },
    );
}

pub use eve_db::{BrowserLockdownPolicyState, FlaggedSiteEntry};

fn load_browser_lockdown_policy(snap: &eve_db::WorldStateSnapshot) -> (bool, String, Vec<FlaggedSiteEntry>) {
    let raw = snap
        .cluster_and_runtime
        .browser_lockdown_policy
        .clone()
        .unwrap_or_default();
    (raw.lockdown, raw.default_home_page, raw.flagged_sites)
}

fn md5_hex_digest(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
        0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
        0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
        0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
        0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;
    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            m[i] = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(K[i])
                    .wrapping_add(m[g])
                    .rotate_left(S[i]),
            );
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());
    let mut out = String::with_capacity(32);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Computes the V24 `SitesSvc.__PopulateSystemLists` MD5 hex digest (`hashlib.md5(str(flaggedSites)).hexdigest()`).
///
/// parity: rpc:browserLockdownSvc.GetFlaggedSitesHash, rpc:browserLockdownSvc.GetFlaggedSitesList
fn compute_flagged_sites_hash(sites: &[FlaggedSiteEntry]) -> String {
    let repr = if sites.is_empty() {
        "[]".to_string()
    } else {
        let items: Vec<String> = sites
            .iter()
            .map(|s| format!("{{'siteUrl': '{}', 'siteFlag': {}}}", s.site_url, s.site_flag))
            .collect();
        format!("[{}]", items.join(", "))
    };
    md5_hex_digest(repr.as_bytes())
}

pub fn set_browser_lockdown_policy(
    snap: &mut eve_db::WorldStateSnapshot,
    lockdown: bool,
    default_home_page: &str,
    flagged_sites: Vec<(String, i64)>,
) {
    snap.cluster_and_runtime.browser_lockdown_policy = Some(BrowserLockdownPolicyState {
        lockdown,
        default_home_page: default_home_page.to_string(),
        flagged_sites: flagged_sites
            .into_iter()
            .map(|(site_url, site_flag)| FlaggedSiteEntry { site_url, site_flag })
            .collect(),
    });
}

/// Dispatches `browserLockdownSvc` queries backed by `WorldStateSnapshot.cluster_and_runtime.browser_lockdown_policy`.
pub fn handle_misc_cluster_localization(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    _args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("browserLockdownSvc", "IsBrowserInLockdown") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let lockdown = ctx
                .db
                .with_snapshot(|snap| load_browser_lockdown_policy(snap).0);
            Some(Ok(PyRep::Bool(lockdown)))
        }
        ("browserLockdownSvc", "GetDefaultHomePage") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let home = ctx
                .db
                .with_snapshot(|snap| load_browser_lockdown_policy(snap).1);
            Some(Ok(PyRep::String(home)))
        }
        ("browserLockdownSvc", "GetFlaggedSitesList") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let sites = ctx
                .db
                .with_snapshot(|snap| load_browser_lockdown_policy(snap).2);
            Some(Ok(PyRep::List(
                sites
                    .into_iter()
                    .map(|entry| {
                        PyRep::Dict(vec![
                            (PyRep::String("siteUrl".into()), PyRep::String(entry.site_url)),
                            (PyRep::String("siteFlag".into()), PyRep::Integer(entry.site_flag)),
                        ])
                    })
                    .collect(),
            )))
        }
        ("browserLockdownSvc", "GetFlaggedSitesHash") => {
            if let Err(e) = ServerContext::require_auth(session) {
                return Some(Err(e));
            }
            let hash = ctx.db.with_snapshot(|snap| {
                let (_, _, sites) = load_browser_lockdown_policy(snap);
                compute_flagged_sites_hash(&sites)
            });
            Some(Ok(PyRep::String(hash)))
        }
        _ => None,
    }
}

#[doc(hidden)]
pub use handle_misc_cluster_localization as handle_misc_batch9;

/// Broadcasts `OnServerMessage(message)` to all connected clients.
// parity: notify:OnServerMessage
pub fn emit_server_message_broadcast(ctx: &ServerContext, message: &str) {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return;
    }
    ctx.emit_typed(
        NotificationTarget::All,
        OnServerMessage {
            msg: trimmed.to_string(),
        },
    );
}

const LOCALIZATION_NOTE_ID: i64 = -8_960_000_000_000;

/// Extracted `localizationServer.GetAllTextChanges` handler.
pub fn handle_get_all_text_changes(
    ctx: &ServerContext,
    session: &SessionState,
    _args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let user_id = ServerContext::require_auth(session)?;
    let key_id = user_id as i64;
    ctx.db.with_snapshot(|snap| {
        let qa_wrap = snap
            .cluster_and_runtime
            .localization_qa_wrap_users
            .get(&key_id)
            .copied()
            .unwrap_or(false);
        let overrides: BTreeMap<i64, String> = snap
            .owner_notes
            .get(&LOCALIZATION_NOTE_ID)
            .and_then(|n| serde_json::from_str(&n.note).ok())
            .unwrap_or_default();
        if overrides.is_empty() {
            Ok(PyRep::None)
        } else {
            Ok(PyRep::Dict(
                overrides
                    .into_iter()
                    .map(|(id, txt)| {
                        let rendered = if qa_wrap {
                            // DERIVED: [QA:{id}] {txt} wrap format is derived (client qaSettings.pyj source not in repo).
                            format!("[QA:{id}] {txt}")
                        } else {
                            txt
                        };
                        (PyRep::Integer(id), PyRep::String(rendered))
                    })
                    .collect(),
            ))
        }
    })
}

/// Extracted `localizationServer.UpdateLocalizationQAWrap` handler.
pub fn handle_update_localization_qa_wrap(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let user_id = ServerContext::require_auth(session)?;
    let qa_roles = eve_machonet::service_roles::ROLE_QA
        | eve_db::service_roles::ROLE_GMH
        | eve_db::service_roles::ROLE_GML
        | eve_machonet::service_roles::ROLE_PROGRAMMER
        | eve_db::service_roles::ROLE_CONTENT;
    if !session.has_gm_role() && (session.role & qa_roles) == 0 {
        return Err(err(
            "RoleRequired",
            "localizationServer.UpdateLocalizationQAWrap requires QA, GM, or Content/Programmer role",
        ));
    }
    let Some(enabled) = args.first().and_then(|a| {
        a.as_bool().or_else(|| match a {
            PyRep::Integer(0) => Some(false),
            PyRep::Integer(1) => Some(true),
            _ => None,
        })
    }) else {
        return Err(err(
            "UnimplementedRPC",
            "UpdateLocalizationQAWrap requires a boolean enableQaWrap flag",
        ));
    };
    let key_id = user_id as i64;
    ctx.db.with_mut_snapshot(|snap| {
        let map = &mut snap.cluster_and_runtime.localization_qa_wrap_users;
        if enabled {
            if map.len() >= 256 && !map.contains_key(&key_id) {
                if let Some(first_k) = map.keys().next().copied() {
                    map.remove(&first_k);
                }
            }
            map.insert(key_id, true);
        } else {
            map.remove(&key_id);
        }
    });
    Ok(PyRep::Bool(enabled))
}

/// Emits `OnEffectMessage(msgkey, args)` (`2` args, `id_type = "charid"`).
/// Matches `eve/client/script/environment/godma.pyj:Godma.OnEffectMessage`.
pub fn emit_effect_message(
    ctx: &ServerContext,
    char_id: i64,
    msg_key: &str,
    msg_args: &[(&str, PyRep)],
) {
    let args_dict = msg_args
        .iter()
        .map(|(k, v)| (PyRep::String((*k).to_string()), v.clone()))
        .collect();
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnEffectMessage {
            msgkey: msg_key.to_string(),
            args: PyRep::Dict(args_dict),
        },
    );
}

/// Emits `OnPlexDepositFailed(error_key, reference)` (`2` args, `id_type = "charid"`).
/// Matches `vgs/common/listeners.pyj:PlexDepositListener.OnPlexDepositFailed`.
pub fn emit_plex_deposit_failed(
    ctx: &ServerContext,
    char_id: i64,
    error_key: &str,
    reference: PyRep,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnPlexDepositFailed {
            error_key: error_key.to_string(),
            reference,
        },
    );
}

/// Emits `OnPlexWithdrawFailed(error_key, reference)` (`2` args, `id_type = "charid"`).
/// Matches `vgs/common/listeners.pyj:PlexWithdrawalListener.OnPlexWithdrawFailed`.
pub fn emit_plex_withdraw_failed(
    ctx: &ServerContext,
    char_id: i64,
    error_key: &str,
    reference: PyRep,
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnPlexWithdrawFailed {
            error_key: error_key.to_string(),
            reference,
        },
    );
}

pub(crate) fn ship_hold_capacity_error_key(flag_u16: u16) -> eve_proto::UserErrorKey {
    match flag_u16 {
        87 => eve_proto::UserErrorKey::NotEnoughDroneBaySpace,
        158 => eve_proto::UserErrorKey::NotEnoughFighterBaySpace,
        90 | 133..=151 | 155 | 177 | 179 | 181 | 182 | 185 => {
            eve_proto::UserErrorKey::NotEnoughSpecialBaySpace
        }
        _ => eve_proto::UserErrorKey::NotEnoughCargoSpace,
    }
}

#[cfg(test)]
pub(crate) fn ship_hold_capacity_error_code(flag_u16: u16) -> &'static str {
    ship_hold_capacity_error_key(flag_u16).as_str()
}

pub(crate) fn ship_hold_capacity_error(
    flag_u16: u16,
    hold_capacity: f64,
    used_vol: f64,
    required_vol: f64,
) -> BridgeRpcError {
    let available_vol = (hold_capacity - used_vol).max(0.0);
    BridgeRpcError::hold_capacity_error(
        ship_hold_capacity_error_key(flag_u16),
        required_vol,
        available_vol,
    )
}

use crate::router::rpc_registry::{rpc_entry, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &std::collections::HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    handle_misc_cluster_localization(ctx, session, service, method, args)
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("browserLockdownSvc", "IsBrowserInLockdown", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("browserLockdownSvc", "GetDefaultHomePage", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("browserLockdownSvc", "GetFlaggedSitesList", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
    rpc_entry("browserLockdownSvc", "GetFlaggedSitesHash", RpcDispatchHandler::SyncReadOnlySession(dispatch_rpc)),
];

#[cfg(test)]
#[path = "notify_emitters_skills_trade_godma_tests.rs"]
mod notify_emitters_skills_trade_godma_tests;

