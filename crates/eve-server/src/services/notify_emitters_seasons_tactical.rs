//! `notify_emitters_seasons_tactical` — Real Gameplay & Service Notification Emitters (Seasons & Space/Fleet/Combat).
//!
//! Provides stateful service transition helpers and notification emitters for:
//! - Group 1: Seasonal lifecycle & challenge expiration (`OnSeasonStarted`, `OnSeasonEnded`,
//!   `OnSeasonSelectionCleared`, `OnSeasonalGoalsReset`, `OnChallengeExpired`).
//! - Group 4: Space combat, cloak, invulnerability, weapon bank ammo, fleet escalation,
//!   and mobile cyno beacon notifications (`OnRestoringInvulnUpdated`, `OnJumpCloakCancelled`,
//!   `OnChargeLoadedToModule`, `OnAmmoInBankChanged`, `OnFleetJumpBeaconDeployableChange`,
//!   `OnFleetEscalatingPathMessage`).

#![forbid(unsafe_code)]

use crate::router::notify_registry::{
    OnAmmoInBankChanged, OnChallengeExpired, OnChargeBeingLoadedToModule, OnChargeLoadedToModule,
    OnFleetEscalatingPathMessage, OnRestoringInvulnUpdated, OnSeasonEnded,
    OnSeasonSelectionCleared, OnSeasonStarted, OnSeasonalGoalsReset, OnSeasonsFsdDataChanged,
    TypedNotification,
};
use crate::router::{NotificationTarget, ServerContext};
use crate::services::season_manager::{
    clear_all_season_sessions_initialized, clear_season_session_initialized, default_fsd_seasons,
    ensure_character_challenges, load_challenge_definitions_with_sde, load_season_state_from_blobs,
    load_seasons_catalog, save_season_state_to_blobs, sync_character_challenges_with_defs,
    with_season_state, SeasonConfig,
};
use crate::system_actor::SystemHandle;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use std::collections::BTreeMap;

const TICKS_PER_DAY_FT: i64 = 86_400 * 10_000_000;

/// Item group ID for Mobile Cynosural Beacon (`4093`).
pub const GROUP_MOBILE_CYNO_BEACON: u32 = 4093;

/// World-sim runtime hook ports inverted from `pve` (`pve_content_providers`) into
/// `foundation` (`notify_emitters_seasons_tactical`) via [`register_seasons_tactical_world_sim_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct SeasonsTacticalWorldSimHooks {
    pub break_gate_cloak_protection: for<'a> fn(
        &'a ServerContext,
        &'a SystemHandle,
        i64,
        i64,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = bool> + Send + 'a>,
    >,
    pub extract_id_collection: fn(Option<&PyRep>) -> Vec<i64>,
    pub is_wear_only_non_singleton_crystal: fn(&eve_db::InventoryItemRecord) -> bool,
    pub set_modules_reload_until: fn(&ServerContext, &[i64], u64),
    pub emit_godma_charge_sublocation_prime:
        fn(&ServerContext, i64, i64, &eve_db::InventoryItemRecord),
    pub emit_charge_sublocation_quantity_change:
        fn(&ServerContext, i64, i64, eve_db::InventoryFlag, u32, i32, i32),
}

/// Registers tactical space/fitting/combat runtime hooks onto `sde` during `ServerContext` initialization.
pub fn register_seasons_tactical_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
    hooks: SeasonsTacticalWorldSimHooks,
) {
    sde.set_runtime_hook(hooks);
}

fn try_seasons_tactical_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Option<std::sync::Arc<SeasonsTacticalWorldSimHooks>> {
    sde.get_runtime_hook::<SeasonsTacticalWorldSimHooks>()
}

fn require_seasons_tactical_world_sim_hooks(
    sde: &eve_sde::SdeRegistry,
) -> Result<std::sync::Arc<SeasonsTacticalWorldSimHooks>, BridgeRpcError> {
    try_seasons_tactical_world_sim_hooks(sde).ok_or_else(|| {
        eve_proto::RpcFault::internal(
            eve_proto::InternalFaultKind::InvariantViolation,
            "seasons_tactical world-sim hooks are not registered",
        )
        .into_bridge_rpc_error()
    })
}

fn rpc_err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

fn broadcast_typed_char_event<N: TypedNotification + Clone>(
    ctx: &ServerContext,
    notif: N,
    fallback_char_id: Option<i64>,
) {
    let sent = ctx.emit_typed(NotificationTarget::All, notif.clone());
    if let Some(cid) = fallback_char_id {
        if cid > 0 && !sent.iter().any(|n| n.recipient_char_id == cid) {
            ctx.emit_typed(NotificationTarget::Character(cid), notif);
        }
    }
}

pub(crate) fn broadcast_char_event(
    ctx: &ServerContext,
    event: &str,
    _args: Vec<PyRep>,
    fallback_char_id: Option<i64>,
) {
    match event {
        "OnSeasonStarted" => {
            clear_all_season_sessions_initialized(ctx);
            broadcast_typed_char_event(ctx, OnSeasonStarted {}, fallback_char_id);
        }
        "OnSeasonEnded" => {
            clear_all_season_sessions_initialized(ctx);
            broadcast_typed_char_event(ctx, OnSeasonEnded {}, fallback_char_id);
        }
        "OnSeasonsFsdDataChanged" => {
            clear_all_season_sessions_initialized(ctx);
            broadcast_typed_char_event(ctx, OnSeasonsFsdDataChanged {}, fallback_char_id);
        }
        other => {
            debug_assert!(false, "unexpected broadcast_char_event: {other}");
        }
    }
}

fn season_phase_label(cfg: &SeasonConfig, now_ft: i64) -> &'static str {
    if cfg.start_time_ft <= now_ft && now_ft < cfg.end_time_ft {
        "active"
    } else if now_ft >= cfg.end_time_ft {
        "ended"
    } else {
        "upcoming"
    }
}

/// Checks season start/end transitions against `now_blueos_filetime_ticks` and emits
/// `OnSeasonStarted`, `OnSeasonEnded`, and `OnSeasonSelectionCleared` when seasons transition.
pub fn check_and_emit_season_transitions(ctx: &ServerContext) {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let needs_mut = ctx.db.with_snapshot(|snap| {
        if !snap.seasons_and_campaigns.announced_season_init {
            return true;
        }
        let mut catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
        if let Some(cfg) = &snap.seasons_and_campaigns.season_configuration {
            catalog.entry(cfg.season_id).or_insert_with(|| cfg.clone());
        }
        if snap.seasons_and_campaigns.seasons_catalog.is_empty() && !catalog.is_empty() {
            return true;
        }
        let announced = &snap.seasons_and_campaigns.announced_season_states;
        catalog
            .iter()
            .any(|(sid, cfg)| announced.get(sid).map(String::as_str) != Some(season_phase_label(cfg, now_ft)))
    });
    if !needs_mut {
        return;
    }
    let (newly_started, newly_ended, cleared_chars) = ctx.db.with_mut_snapshot(|snap| {
        let unseeded = snap.seasons_and_campaigns.seasons_catalog.is_empty();
        let mut catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
        if let Some(cfg) = &snap.seasons_and_campaigns.season_configuration {
            catalog.entry(cfg.season_id).or_insert_with(|| cfg.clone());
        }
        if unseeded {
            snap.seasons_and_campaigns.seasons_catalog = catalog.clone();
        }

        let initialized = snap.seasons_and_campaigns.announced_season_init;
        let mut announced: BTreeMap<i64, String> = snap
            .seasons_and_campaigns
            .announced_season_states
            .clone();

        if !initialized {
            for (&sid, cfg) in &catalog {
                announced.insert(sid, season_phase_label(cfg, now_ft).to_string());
            }
            snap.seasons_and_campaigns.announced_season_init = true;
            snap.seasons_and_campaigns.announced_season_states = announced;
            return (Vec::new(), Vec::new(), Vec::new());
        }

        let mut started = Vec::new();
        let mut ended = Vec::new();
        let mut season_ids: Vec<i64> = catalog.keys().copied().collect();
        season_ids.sort_unstable();
        for sid in season_ids {
            let Some(cfg) = catalog.get(&sid) else { continue; };
            let cur = season_phase_label(cfg, now_ft);
            let prev = announced.get(&sid).map(String::as_str);
            if prev != Some("active") && cur == "active" {
                started.push(sid);
            } else if prev != Some("ended") && cur == "ended" {
                ended.push(sid);
            }
            announced.insert(sid, cur.to_string());
        }

        let mut cleared = Vec::new();
        if !ended.is_empty() {
            let mut char_ids: Vec<i64> = snap.characters.keys().copied().collect();
            char_ids.sort_unstable();
            for cid in char_ids {
                let mut st = load_season_state_from_blobs(snap, cid);
                if st.selected_season_id > 0 && ended.contains(&st.selected_season_id) {
                    st.selected_season_id = 0;
                    save_season_state_to_blobs(snap, cid, &st);
                    snap.seasons_and_campaigns.active_seasons.remove(&cid);
                    cleared.push(cid);
                }
            }
        }

        snap.seasons_and_campaigns.announced_season_states = announced;
        (started, ended, cleared)
    });

    if !newly_started.is_empty() {
        broadcast_char_event(ctx, "OnSeasonStarted", vec![], None);
    }
    if !newly_ended.is_empty() {
        broadcast_char_event(ctx, "OnSeasonEnded", vec![], None);
    }
    for cid in cleared_chars {
        clear_season_session_initialized(ctx, cid);
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            OnSeasonSelectionCleared {},
        );
    }
}

/// Emits `OnChallengeExpired(challenge_id, new_challenge)` for each refreshed expired challenge.
pub fn emit_expired_challenges(ctx: &ServerContext, char_id: i64, expired: Vec<(i64, PyRep)>) {
    for (expired_id, new_challenge_kv) in expired {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnChallengeExpired {
                challenge_id: expired_id,
                new_challenge: new_challenge_kv,
            },
        );
    }
}

/// Handles `seasonManager.select_season(None | 0)` to clear the character's selected season.
pub fn handle_select_season_clear_if_none_or_zero(
    ctx: &ServerContext,
    char_id: i64,
    arg0: Option<&PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    if !matches!(arg0, Some(PyRep::None) | Some(PyRep::Integer(0))) {
        return None;
    }
    let res = with_season_state(ctx, char_id, |st, snap| {
        st.selected_season_id = 0;
        snap.seasons_and_campaigns.active_seasons.remove(&char_id);
        Ok(())
    });
    match res {
        Ok(()) => {
            clear_season_session_initialized(ctx, char_id);
            ctx.emit_typed(
                NotificationTarget::Character(char_id),
                OnSeasonSelectionCleared {},
            );
            Some(Ok(PyRep::Bool(true)))
        }
        Err(e) => Some(Err(e)),
    }
}

fn start_season_impl(
    ctx: &ServerContext,
    caller_char_id: i64,
    season_id: i64,
    duration_days: i64,
) -> Result<PyRep, BridgeRpcError> {
    if season_id <= 0 {
        return Err(rpc_err("InvalidSeasonId", "season_id must be a positive integer"));
    }
    if duration_days <= 0 {
        return Err(rpc_err("InvalidArgument", "duration_days must be a positive integer"));
    }
    let now_ft = ctx.now_blueos_filetime_ticks();
    let end_ft = now_ft.saturating_add(duration_days.saturating_mul(TICKS_PER_DAY_FT));
    ctx.db.with_mut_snapshot(|snap| {
        let mut catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
        let mut cfg = catalog
            .get(&season_id)
            .cloned()
            .unwrap_or_else(|| SeasonConfig {
                season_id,
                template_id: season_id,
                season_name: format!("Season {season_id}"),
                ..SeasonConfig::default()
            });
        cfg.season_id = season_id;
        cfg.start_time_ft = now_ft;
        cfg.end_time_ft = end_ft;
        catalog.insert(season_id, cfg.clone());
        snap.seasons_and_campaigns.seasons_catalog = catalog;
        snap.seasons_and_campaigns.season_configuration = Some(cfg);
        snap.seasons_and_campaigns.announced_season_init = true;
        snap.seasons_and_campaigns
            .announced_season_states
            .insert(season_id, "active".into());
    });
    broadcast_char_event(ctx, "OnSeasonStarted", vec![], Some(caller_char_id));
    Ok(PyRep::keyval([
        ("seasonID", PyRep::Integer(season_id)),
        ("started", PyRep::Bool(true)),
        ("endTime", PyRep::Integer(end_ft)),
    ]))
}

fn end_season_impl(
    ctx: &ServerContext,
    caller_char_id: i64,
    season_id: i64,
) -> Result<PyRep, BridgeRpcError> {
    if season_id <= 0 {
        return Err(rpc_err("InvalidSeasonId", "season_id must be a positive integer"));
    }
    let now_ft = ctx.now_blueos_filetime_ticks();
    let cleared_chars = ctx.db.try_with_mut_snapshot(|snap| {
        let mut catalog = load_seasons_catalog(snap, &ctx.sde, now_ft);
        let Some(cfg) = catalog.get_mut(&season_id) else {
            return Err(rpc_err(
                "InvalidSeasonId",
                format!("Unknown season ID {season_id}"),
            ));
        };
        cfg.end_time_ft = now_ft;
        snap.seasons_and_campaigns.seasons_catalog = catalog;
        snap.seasons_and_campaigns.announced_season_init = true;
        snap.seasons_and_campaigns
            .announced_season_states
            .insert(season_id, "ended".into());

        let mut cleared = Vec::new();
        let mut char_ids: Vec<i64> = snap.characters.keys().copied().collect();
        char_ids.sort_unstable();
        for cid in char_ids {
            let mut st = load_season_state_from_blobs(snap, cid);
            if st.selected_season_id == season_id {
                st.selected_season_id = 0;
                save_season_state_to_blobs(snap, cid, &st);
                snap.seasons_and_campaigns.active_seasons.remove(&cid);
                cleared.push(cid);
            }
        }
        Ok(cleared)
    })?;

    broadcast_char_event(ctx, "OnSeasonEnded", vec![], Some(caller_char_id));
    for &cid in &cleared_chars {
        clear_season_session_initialized(ctx, cid);
        ctx.emit_typed(
            NotificationTarget::Character(cid),
            OnSeasonSelectionCleared {},
        );
    }
    Ok(PyRep::keyval([
        ("seasonID", PyRep::Integer(season_id)),
        ("ended", PyRep::Bool(true)),
        ("clearedCharacters", PyRep::Integer(cleared_chars.len() as i64)),
    ]))
}

fn reset_seasonal_goals_impl(ctx: &ServerContext, target_cid: i64) -> Result<PyRep, BridgeRpcError> {
    let now_ft = ctx.now_blueos_filetime_ticks();
    ctx.db.try_with_mut_snapshot(|snap| {
        if !snap.characters.contains_key(&target_cid) {
            return Err(rpc_err(
                "CharacterNotFound",
                format!("Character {target_cid} not found"),
            ));
        }
        let defs = load_challenge_definitions_with_sde(snap, &ctx.sde);
        let mut st = load_season_state_from_blobs(snap, target_cid);
        st.season_points = 0;
        for ch in st.challenges.values_mut() {
            if !ch.claimed {
                ch.progress = 0;
                ch.completed = false;
            }
        }
        let _ = ensure_character_challenges(&mut st, &defs, snap, target_cid, now_ft);
        sync_character_challenges_with_defs(&mut st, &defs, snap, target_cid);
        save_season_state_to_blobs(snap, target_cid, &st);
        Ok(())
    })?;
    ctx.emit_typed(
        NotificationTarget::Character(target_cid),
        OnSeasonalGoalsReset {},
    );
    Ok(PyRep::keyval([
        ("characterID", PyRep::Integer(target_cid)),
        ("reset", PyRep::Bool(true)),
        ("seasonPoints", PyRep::Integer(0)),
    ]))
}

/// Handles GM `/season` slash subcommands given trimmed arguments `rest` (`start`, `end`, `clear_selection`, `reset_goals`).
pub(crate) fn handle_season_slash_rest(
    ctx: &ServerContext,
    caller_char_id: i64,
    rest: &str,
) -> Result<PyRep, BridgeRpcError> {
    let parts: Vec<&str> = rest.split_whitespace().collect();
    match parts.first().copied() {
        Some("start") => {
            let Some(sid) = parts.get(1).and_then(|s| s.parse::<i64>().ok()).filter(|&id| id > 0) else {
                return Err(rpc_err(
                    "InvalidSlashArgument",
                    "Usage: /season start <season_id> [duration_days]",
                ));
            };
            let days = match parts.get(2) {
                Some(s) => match s.parse::<i64>().ok().filter(|&d| d > 0) {
                    Some(d) => d,
                    None => {
                        return Err(rpc_err(
                            "InvalidSlashArgument",
                            "duration_days must be a positive integer",
                        ));
                    }
                },
                None => 30,
            };
            start_season_impl(ctx, caller_char_id, sid, days)
        }
        Some("end") => {
            let Some(sid) = parts.get(1).and_then(|s| s.parse::<i64>().ok()).filter(|&id| id > 0) else {
                return Err(rpc_err(
                    "InvalidSlashArgument",
                    "Usage: /season end <season_id>",
                ));
            };
            end_season_impl(ctx, caller_char_id, sid)
        }
        Some("clear_selection" | "clear") => {
            let target_cid = match parts.get(1) {
                Some(s) => match s.parse::<i64>().ok().filter(|&id| id > 0) {
                    Some(id) => id,
                    None => {
                        return Err(rpc_err(
                            "InvalidSlashArgument",
                            "Usage: /season clear_selection [char_id]",
                        ));
                    }
                },
                None => caller_char_id,
            };
            let exists = ctx
                .db
                .with_snapshot(|snap| snap.characters.contains_key(&target_cid));
            if !exists {
                return Err(rpc_err(
                    "CharacterNotFound",
                    format!("Character {target_cid} not found"),
                ));
            }
            handle_select_season_clear_if_none_or_zero(ctx, target_cid, Some(&PyRep::None))
                .unwrap_or_else(|| Ok(PyRep::Bool(true)))
        }
        Some("reset_goals" | "reset") => {
            let target_cid = match parts.get(1) {
                Some(s) => match s.parse::<i64>().ok().filter(|&id| id > 0) {
                    Some(id) => id,
                    None => {
                        return Err(rpc_err(
                            "InvalidSlashArgument",
                            "Usage: /season reset_goals [char_id]",
                        ));
                    }
                },
                None => caller_char_id,
            };
            reset_seasonal_goals_impl(ctx, target_cid)
        }
        _ => Err(rpc_err(
            "InvalidSlashArgument",
            "Usage: /season <start|end|clear_selection|reset_goals> ...",
        )),
    }
}

/// Handles GM `/season` slash commands (`start`, `end`, `clear_selection`, `reset_goals`).
pub fn handle_season_slash(
    ctx: &ServerContext,
    caller_char_id: i64,
    cmd: &str,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let inv = crate::router::slash_registry::parse_slash_invocation(cmd)?;
    if inv.head_raw != "season" {
        return None;
    }
    Some(handle_season_slash_rest(ctx, caller_char_id, inv.rest))
}

/// Checks catalog diff on `seasonManager.reload_fsd_data` and emits `OnSeasonStarted` / `OnSeasonEnded`.
pub fn reconcile_seasons_on_fsd_reload(ctx: &ServerContext, caller_char_id: i64) {
    let now_ft = ctx.now_blueos_filetime_ticks();
    let _ = default_fsd_seasons(&ctx.sde, now_ft);
    check_and_emit_season_transitions(ctx);
    broadcast_char_event(ctx, "OnSeasonsFsdDataChanged", vec![], Some(caller_char_id));
}

// ============================================================================
// Group 4: Space Combat, Invulnerability, Weapon Bank Ammo, Fleet & Deployables
// ============================================================================

/// Emits `OnRestoringInvulnUpdated(shipID, endTimeFt, durationFt)` when undock or gate/jump
/// invulnerability starts.
pub fn emit_restoring_invuln_updated(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    duration_ft: i64,
) {
    let end_ft = ctx
        .now_system_sim_filetime_for_char(char_id)
        .saturating_add_ticks(duration_ft);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnRestoringInvulnUpdated {
            ship_id,
            end_time: end_ft,
            duration: duration_ft,
        },
    );
}

/// Breaks gate cloak and action invulnerability on `ship_id` via the system actor
/// and emits `OnJumpCloakCancelled` / `OnInvulnCancelled` if active (`#1486`).
pub async fn break_gate_cloak_and_notify(
    ctx: &ServerContext,
    handle: &SystemHandle,
    char_id: i64,
    ship_id: i64,
) -> bool {
    let Some(hooks) = try_seasons_tactical_world_sim_hooks(&ctx.sde) else {
        return false;
    };
    (hooks.break_gate_cloak_protection)(ctx, handle, char_id, ship_id).await
}

/// Emits `OnChargeLoadedToModule()` and, for any affected grouped weapon bank master,
/// `OnAmmoInBankChanged(masterID)`.
pub fn emit_charge_and_bank_ammo_loaded(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    loaded_mod_ids: &[i64],
) {
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnChargeLoadedToModule {},
    );
    emit_bank_ammo_changed_if_grouped(ctx, char_id, ship_id, loaded_mod_ids);
}

/// Emits `OnAmmoInBankChanged(masterID)` for each weapon bank master on `ship_id` whose members
/// intersect `mod_ids`.
pub fn emit_bank_ammo_changed_if_grouped(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    mod_ids: &[i64],
) {
    let mut masters: Vec<i64> = ctx.db.with_snapshot(|snap| {
        snap.weapon_banks
            .get(&ship_id)
            .map(|banks| {
                banks
                    .iter()
                    .filter(|(master, slaves)| {
                        mod_ids.contains(master) || slaves.iter().any(|s| mod_ids.contains(s))
                    })
                    .map(|(&master, _)| master)
                    .collect()
            })
            .unwrap_or_default()
    });
    masters.sort_unstable();
    masters.dedup();
    for master_id in masters {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            OnAmmoInBankChanged { master_id },
        );
    }
}

/// Resolves `char_id`'s current fleet ID from `snap.fleets` if any.
pub fn char_fleet_id(ctx: &ServerContext, char_id: i64) -> Option<i64> {
    ctx.db.with_snapshot(|snap| {
        snap.fleets
            .values()
            .find(|f| f.boss_id == char_id || f.members.contains(&char_id))
            .map(|f| f.fleet_id)
    })
}

/// Emits `OnFleetJumpBeaconDeployableChange(..., active=false)` when a Mobile Cyno Beacon is scooped or unanchored.
pub fn on_deployable_deactivated(ctx: &ServerContext, session_fleet_id: Option<i64>, item_id: i64) {
    let info = ctx.db.with_snapshot(|snap| {
        let st = &snap.deployable_state;
        if let Some(rec) = st.deployables.get(&item_id) {
            if rec.group_id != GROUP_MOBILE_CYNO_BEACON {
                return None;
            }
            let fleet_id = session_fleet_id.or_else(|| {
                snap.fleets
                    .values()
                    .find(|f| f.boss_id == rec.owner_id || f.members.contains(&rec.owner_id))
                    .map(|f| f.fleet_id)
            })?;
            return Some((fleet_id, rec.solar_system_id, rec.owner_id));
        }
        let item = snap.items.get(&item_id)?;
        let item_type = ctx.sde.types.get(&item.type_id)?;
        if item_type.group_id != GROUP_MOBILE_CYNO_BEACON {
            return None;
        }
        let sys_id = (item.location_id > 0 && item.location_id < 100_000_000)
            .then_some(item.location_id as u32)?;
        let fleet_id = session_fleet_id.or_else(|| {
            snap.fleets
                .values()
                .find(|f| f.boss_id == item.owner_id || f.members.contains(&item.owner_id))
                .map(|f| f.fleet_id)
        })?;
        Some((fleet_id, sys_id, item.owner_id))
    });
    if let Some((fleet_id, sys_id, owner_id)) = info {
        crate::services::notify_emitters_space_dungeons::emit_fleet_jump_beacon_deployable_change(
            ctx,
            Some(fleet_id),
            item_id,
            sys_id,
            owner_id,
            false,
        );
    }
}

/// Emits `OnFleetEscalatingPathMessage(charID, journalEntryTemplateID)` to the character's fleet
/// when an escalation expedition is discovered or advances a step.
pub fn emit_fleet_escalating_path_if_in_fleet(
    ctx: &ServerContext,
    char_id: i64,
    dungeon_id: u32,
) {
    let Some(fleet_id) = char_fleet_id(ctx, char_id) else {
        return;
    };
    ctx.emit_typed(
        NotificationTarget::Fleet(fleet_id),
        OnFleetEscalatingPathMessage {
            char_id,
            journal_entry_template_id: i64::from(dungeon_id),
        },
    );
}

/// Handles `dogmaIM.LoadAmmo`, emitting `OnChargeBeingLoadedToModule`, `OnChargeLoadedToModule`,
/// and `OnAmmoInBankChanged` for any grouped weapon bank masters.
pub(crate) fn validate_load_ammo_module_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    mod_id: i64,
    char_id: i64,
    ship_id: i64,
) -> Result<eve_db::InventoryItemRecord, BridgeRpcError> {
    let Some(mod_item) = snap.items.get(&mod_id).cloned() else {
        return Err(BridgeRpcError::module_not_found(
            mod_id,
            Some(ship_id),
            None,
            true,
            format!("Target module {mod_id} not found"),
        ));
    };
    if mod_item.owner_id != char_id
        || mod_item.location_id != ship_id
        || !matches!(mod_item.flag as u16, 11..=34 | 125..=132)
    {
        return Err(rpc_err(
            "ModuleOwnershipViolation",
            format!("Target module {mod_id} is not fitted on ship {ship_id} owned by character {char_id}"),
        ));
    }
    Ok(mod_item)
}

pub(crate) fn handle_load_ammo(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    use eve_db::InventoryFlag;

    let (_, char_id) = ServerContext::require_character(session)?;
    let ship_id = args.first().and_then(|a| a.as_i64()).or(session.ship_id).unwrap_or(0);
    let owns_ship = ctx
        .db
        .with_snapshot(|s| s.items.get(&ship_id).is_some_and(|sh| sh.owner_id == char_id));
    if !owns_ship {
        return Err(rpc_err(
            "ShipOwnershipViolation",
            format!("Ship {ship_id} is not owned by character {char_id}"),
        ));
    }
    let tactical_hooks = require_seasons_tactical_world_sim_hooks(&ctx.sde)?;
    let requested_module_ids: Vec<i64> = match args.get(1) {
        Some(v) => {
            let ids = (tactical_hooks.extract_id_collection)(Some(v));
            if ids.is_empty() {
                v.as_i64().into_iter().collect()
            } else {
                ids
            }
        }
        None => Vec::new(),
    };
    let charge_item_ids: Vec<i64> = match args.get(2) {
        Some(v) => {
            let ids = (tactical_hooks.extract_id_collection)(Some(v));
            if ids.is_empty() {
                v.as_i64().into_iter().collect()
            } else {
                ids
            }
        }
        None => Vec::new(),
    };
    let Some(&first_charge_id) = charge_item_ids.first() else {
        return Err(rpc_err("InvalidArgument", "LoadAmmo requires charge itemID"));
    };

    let (charge_type_id, avail_qty) = ctx.db.with_snapshot(|snap| {
        let Some(stack) = snap.items.get(&first_charge_id) else {
            return Err(rpc_err("ItemNotFound", format!("Charge item {first_charge_id} not found")));
        };
        if stack.owner_id != char_id {
            return Err(rpc_err(
                "ItemOwnershipViolation",
                format!("Charge item {first_charge_id} is not owned by character {char_id}"),
            ));
        }
        let current_dock = session.station_id.or(session.structure_id).or_else(|| {
            snap.characters
                .get(&char_id)
                .and_then(|c| c.station_id.or(c.structure_id))
        });
        let in_ship_ammo_hold = stack.owner_id == char_id
            && stack.quantity > 0
            && stack.flag != InventoryFlag::Locked
            && stack.location_id == ship_id
            && matches!(stack.flag, InventoryFlag::Cargo | InventoryFlag::SpecializedAmmoHold)
            && snap.is_ship_colocated_with_character(char_id, ship_id, current_dock)
            && !snap.is_item_locked_in_contract_or_job(first_charge_id);
        let in_container_in_ship = stack.owner_id == char_id
            && stack.quantity > 0
            && stack.flag != InventoryFlag::Locked
            && snap.items.get(&stack.location_id).is_some_and(|parent| {
                parent.location_id == ship_id
                    && matches!(parent.flag, InventoryFlag::Cargo | InventoryFlag::SpecializedAmmoHold)
            })
            && snap.is_ship_colocated_with_character(char_id, ship_id, current_dock)
            && !snap.is_item_locked_in_contract_or_job(first_charge_id);
        if !snap.is_item_consumable_by(stack, char_id, current_dock, Some(ship_id))
            && !in_ship_ammo_hold
            && !in_container_in_ship
        {
            return Err(rpc_err(
                "AmmoNotReachable",
                format!("Charge item {first_charge_id} must be unlocked in your current station hangar or active ship cargo/ammo hold and not in a contract"),
            ));
        }
        Ok((stack.type_id, stack.quantity))
    })?;
    let charge_vol = ctx
        .sde
        .types
        .get(&charge_type_id)
        .map(|t| {
            let v = if t.volume > 0.0 {
                t.volume
            } else {
                t.default_attributes.get(&161).copied().unwrap_or(0.0)
            };
            v.max(0.0001)
        })
        .unwrap_or(0.0025);

    let all_target_modules: Vec<i64> = ctx.db.with_snapshot(|snap| {
        let mut out = Vec::new();
        for &req_id in &requested_module_ids {
            let resolved_mod_id = if snap.items.contains_key(&req_id) {
                req_id
            } else if let Some(found) = snap.items.values().find(|i| {
                i.owner_id == char_id && i.location_id == ship_id && (i.flag as i64) == req_id
            }) {
                found.item_id
            } else {
                req_id
            };
            if let Some(bank) = snap.weapon_banks.get(&ship_id).and_then(|b| b.get(&resolved_mod_id))
            {
                for &m in bank {
                    if !out.contains(&m) {
                        out.push(m);
                    }
                }
            } else if !out.contains(&resolved_mod_id) {
                out.push(resolved_mod_id);
            }
        }
        out
    });
    if all_target_modules.is_empty() {
        return Ok(PyRep::None);
    }

    for &mod_id in &all_target_modules {
        let mod_item = ctx
            .db
            .with_snapshot(|snap| validate_load_ammo_module_in_snap(snap, mod_id, char_id, ship_id))?;
        if let (Some(wt), Some(ct)) = (
            ctx.sde.types.get(&mod_item.type_id),
            ctx.sde.types.get(&charge_type_id),
        ) {
            let wt_cap = if wt.capacity > 0.0 {
                wt.capacity
            } else {
                wt.default_attributes.get(&38).copied().unwrap_or(0.0)
            };
            let ct_vol = if ct.volume > 0.0 {
                ct.volume
            } else {
                ct.default_attributes.get(&161).copied().unwrap_or(0.0)
            };
            let aar_paste_ok = matches!(wt.group_id, 1199 | 1698) && ct.type_id == 28668;
            let cap_booster_ok = matches!(wt.group_id, 76 | 1156 | 1697)
                && ct.group_id == 87
                && ct_vol <= wt_cap.max(1.0) + 1e-6;
            let wubble_probe_ok = wt.group_id == 589
                && matches!(ct.group_id, 548 | 4088)
                && ct_vol <= wt_cap.max(1.0) + 1e-6;
            if !ServerContext::is_charge_compatible_with_weapon(wt, ct)
                && !aar_paste_ok
                && !cap_booster_ok
                && !wubble_probe_ok
            {
                return Err(rpc_err(
                    "IncompatibleAmmo",
                    format!("Charge {} is incompatible with weapon {}", ct.name, wt.name),
                ));
            }
            if matches!(ct.group_id, 482 | 663) {
                ctx.db.with_snapshot(|snap| {
                    ctx.check_type_skill_prerequisites_in_snapshot(snap, char_id, charge_type_id)
                })?;
            }
        }
    }

    let mut reload_time_ms = 10_000.0;
    let mut first_mod_group_id = 0u32;
    let mut per_mod_caps: Vec<(i64, i32)> = Vec::with_capacity(all_target_modules.len());
    for (idx, &mod_id) in all_target_modules.iter().enumerate() {
        let mut cap_rounds = 1i32;
        if let Some(mod_item) = ctx.db.with_snapshot(|snap| snap.items.get(&mod_id).cloned()) {
            if let Some(mod_t) = ctx.sde.types.get(&mod_item.type_id) {
                if idx == 0 {
                    first_mod_group_id = mod_t.group_id;
                    if let Some(&rt) = mod_t.default_attributes.get(&1795) {
                        reload_time_ms = rt;
                    } else if matches!(mod_t.group_id, 511 | 1245) {
                        reload_time_ms = 35_000.0;
                    }
                    if matches!(mod_t.group_id, 511 | 1245) && reload_time_ms <= 0.0 {
                        reload_time_ms = 35_000.0;
                    }
                    if mod_t.group_id == 1770 {
                        let cbs_lvl = ctx
                            .character_skill_levels(char_id)
                            .get(&43728)
                            .copied()
                            .unwrap_or(0)
                            .min(5);
                        reload_time_ms = 60_000.0 * (1.0 - 0.10 * (cbs_lvl as f64));
                    }
                }
                let cap = if mod_t.capacity > 0.0 {
                    mod_t.capacity
                } else {
                    mod_t.default_attributes.get(&38).copied().unwrap_or(0.0)
                }
                .max(0.0);
                if cap > 0.0 {
                    cap_rounds = ((cap / charge_vol) + 1e-9).floor() as i32;
                }
            }
        }
        per_mod_caps.push((mod_id, cap_rounds.max(1)));
    }

    let num_mods = all_target_modules.len() as i32;
    if avail_qty < num_mods {
        return Err(rpc_err(
            "InsufficientQuantity",
            format!("Need at least {num_mods} charges, but only {avail_qty} available in stack"),
        ));
    }
    let fair_share = (avail_qty / num_mods).max(1);
    let mut mod_allocations: Vec<(i64, i32)> = Vec::with_capacity(per_mod_caps.len());
    let mut total_needed = 0i32;
    for &(mod_id, cap_rounds) in &per_mod_caps {
        let alloc = cap_rounds.min(fair_share).max(1);
        mod_allocations.push((mod_id, alloc));
        total_needed += alloc;
    }

    let old_fit_loads = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .ok()
        .map(|f| {
            let eval_ctx = f.evaluated_context(&ctx.sde);
            (
                eval_ctx.ship.get_attribute(eve_sde::attr_ids::CPU_LOAD, &ctx.sde),
                eval_ctx.ship.get_attribute(eve_sde::attr_ids::POWER_LOAD, &ctx.sde),
            )
        });
    let cargo_cap_opt = ctx
        .get_or_rebuild_ship_fitting(char_id, ship_id)
        .ok()
        .map(|f| f.evaluated_context(&ctx.sde).ship.get_attribute(38, &ctx.sde))
        .filter(|&c| c > 0.0)
        .or_else(|| {
            ctx.db.with_snapshot(|snap| {
                snap.items
                    .get(&ship_id)
                    .and_then(|s| ctx.sde.types.get(&s.type_id))
                    .map(|t| t.capacity)
                    .filter(|&c| c > 0.0)
            })
        });

    let item_diffs = ctx.db.try_with_mut_snapshot(|snap| {
        if let Some(cargo_cap) = cargo_cap_opt {
            let source_in_cargo = snap
                .items
                .get(&first_charge_id)
                .is_some_and(|s| {
                    (s.location_id == ship_id && s.flag == InventoryFlag::Cargo)
                        || snap.items.get(&s.location_id).is_some_and(|p| p.location_id == ship_id && p.flag == InventoryFlag::Cargo)
                });
            let type_vol = |type_id: u32| -> f64 {
                ctx.sde
                    .types
                    .get(&type_id)
                    .map(|t| {
                        if t.volume > 0.0 {
                            t.volume
                        } else {
                            t.default_attributes.get(&161).copied().unwrap_or(0.0)
                        }
                    })
                    .unwrap_or(0.0)
            };
            let current_cargo_used: f64 = snap
                .items
                .values()
                .filter(|i| i.location_id == ship_id && i.flag == InventoryFlag::Cargo)
                .map(|i| type_vol(i.type_id) * (i.quantity as f64))
                .sum();
            let removed_from_cargo_vol = if source_in_cargo {
                charge_vol * (total_needed as f64)
            } else {
                0.0
            };
            let mut unloaded_to_cargo_vol = 0.0;
            for &(mod_id, _) in &mod_allocations {
                if let Some(mod_item) = snap.items.get(&mod_id) {
                    let slot_flag = mod_item.flag;
                    for prev in snap.items.values().filter(|i| {
                        i.location_id == ship_id && i.flag == slot_flag && i.item_id != mod_id
                    }) {
                        let pv = type_vol(prev.type_id);
                        unloaded_to_cargo_vol += pv * (prev.quantity as f64);
                    }
                }
            }
            if unloaded_to_cargo_vol > 0.0
                && (current_cargo_used - removed_from_cargo_vol + unloaded_to_cargo_vol)
                    > cargo_cap + 1e-4
            {
                let available_vol =
                    (cargo_cap - (current_cargo_used - removed_from_cargo_vol)).max(0.0);
                return Err(BridgeRpcError::with_client_error(
                    "NotEnoughCargoSpace",
                    format!("Not enough cargo space on ship {ship_id} to unload existing charges ({unloaded_to_cargo_vol:.1} m³ needed)"),
                    eve_proto::ClientError::hold_capacity_error(
                        eve_proto::UserErrorKey::NotEnoughCargoSpace,
                        unloaded_to_cargo_vol,
                        available_vol,
                    ),
                ));
            }
        }

        for &(mod_id, _) in &mod_allocations {
            let _ = validate_load_ammo_module_in_snap(snap, mod_id, char_id, ship_id)?;
        }
        let mut diffs: Vec<(Option<eve_db::InventoryItemRecord>, Option<eve_db::InventoryItemRecord>)> =
            Vec::new();
        let pre_source = snap.items.get(&first_charge_id).cloned().ok_or_else(|| {
            BridgeRpcError::from_user_key(eve_proto::UserErrorKey::ItemNotFound)
        })?;
        let charge_owner = pre_source.owner_id;
        let charge_group = ctx.sde.types.get(&charge_type_id).map(|ct| ct.group_id);
        let is_crystal_type = matches!(charge_group, Some(86 | 374 | 375 | 482 | 663));
        let is_script_type = matches!(charge_group, Some(907..=911 | 1153 | 1400 | 1549..=1551 | 1559 | 1569 | 1701 | 1702));
        let single_mod = mod_allocations.len() == 1 && total_needed == 1 && pre_source.quantity == 1;
        let is_single_crystal_move = is_crystal_type
            && single_mod
            && (pre_source.singleton
                || (tactical_hooks.is_wear_only_non_singleton_crystal)(&pre_source));
        let is_single_script_move = is_script_type && single_mod && pre_source.singleton;
        let policy = if is_single_crystal_move { eve_db::ItemClassPolicy::ExactAssembledItem }
            else if is_single_script_move { eve_db::ItemClassPolicy::ExactBlueprintOrSingleton }
            else { eve_db::ItemClassPolicy::StackableCommodity };
        let consume_opts = eve_db::ConsumeExactOptions {
            reject_blueprint_copy: true,
            ..eve_db::ConsumeExactOptions::for_owner_exact(Some(char_id), charge_owner, policy)
        };
        snap.consume_exact_item_quantity(first_charge_id, total_needed, consume_opts)
            .map_err(|e| rpc_err("InventoryError", e.to_string()))?;
        let post_source = snap.items.get(&first_charge_id).cloned();
        let move_source_in_place = mod_allocations.len() == 1 && post_source.is_none();
        if !move_source_in_place {
            diffs.push((Some(pre_source.clone()), post_source));
        }
        for &(mod_id, alloc_qty) in &mod_allocations {
            let Some(mod_item) = snap.items.get(&mod_id).cloned() else {
                continue;
            };
            if mod_item.owner_id != char_id
                || mod_item.location_id != ship_id
                || !matches!(mod_item.flag as u16, 11..=34 | 125..=132)
            {
                continue;
            }
            let slot_flag = mod_item.flag;
            let prev_charges: Vec<i64> = snap
                .items
                .values()
                .filter(|i| i.location_id == ship_id && i.flag == slot_flag && i.item_id != mod_id)
                .map(|i| i.item_id)
                .collect();
            for pid in prev_charges {
                if let Some(pi) = snap.items.get_mut(&pid) {
                    let pre = pi.clone();
                    pi.flag = InventoryFlag::Cargo;
                    if pi.quantity == 1
                        && !pi.dynamic_attributes.is_empty()
                        && ctx.sde.types.get(&pi.type_id).is_some_and(|ct| {
                            matches!(ct.group_id, 86 | 374 | 375 | 482 | 663)
                        })
                    {
                        pi.singleton = true;
                    }
                    pi.version += 1;
                    diffs.push((Some(pre), Some(pi.clone())));
                }
            }
            if move_source_in_place {
                let mut moved_rec = pre_source.clone();
                moved_rec.location_id = ship_id;
                moved_rec.flag = slot_flag;
                moved_rec.quantity = alloc_qty;
                moved_rec.singleton = pre_source.singleton || (is_crystal_type && alloc_qty == 1);
                moved_rec.version = pre_source.version + 1;
                snap.items.insert(first_charge_id, moved_rec.clone());
                diffs.push((Some(pre_source.clone()), Some(moved_rec)));
            } else {
                let next_max = snap
                    .next_entity_id
                    .max(snap.items.keys().copied().max().unwrap_or(1_000_000));
                snap.next_entity_id = next_max + 1;
                let new_charge_id = snap.next_entity_id;
                let new_rec = eve_db::InventoryItemRecord {
                    item_id: new_charge_id,
                    type_id: charge_type_id,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: slot_flag,
                    quantity: alloc_qty,
                    singleton: is_crystal_type && alloc_qty == 1,
                    version: 1,
                    ..Default::default()
                };
                // Newly split charge stacks are canonical creations `(None, Some(new_rec))`:
                // post-commit delta projection emits `OnItemChange` with `{ixLocationID (3): 0}`.
                // V24 `clientDogmaLocation.OnItemChange`/`IsFitted`, `godma.OnItemChange`, and
                // `invCache._ProcessItemChange` resolve `wasFitted=False -> isFitted=True` from
                // the new `itemID`, fitting `flagID`, and `{3: 0}` without synthetic `ixFlag`.
                snap.items.insert(new_charge_id, new_rec.clone());
                diffs.push((None, Some(new_rec)));
            }
        }
        Ok(diffs)
    })?;

    let mut expelled_sublocs: Vec<(eve_db::InventoryFlag, u32, i32)> = Vec::new();
    let mut loaded_sublocs: Vec<eve_db::InventoryItemRecord> = Vec::new();
    for (pre, post) in item_diffs {
        if let Some(ref pre_rec) = pre {
            if pre_rec.location_id == ship_id
                && matches!(pre_rec.flag as u16, 11..=34 | 125..=132)
                && pre_rec.quantity > 0
                && ctx
                    .sde
                    .types
                    .get(&pre_rec.type_id)
                    .is_some_and(|t| t.category_id == 8)
                && post
                    .as_ref()
                    .is_none_or(|p| p.location_id != ship_id || p.flag != pre_rec.flag)
            {
                expelled_sublocs.push((pre_rec.flag, pre_rec.type_id, pre_rec.quantity));
            }
        }
        if let Some(ref post_rec) = post {
            if post_rec.location_id == ship_id
                && matches!(post_rec.flag as u16, 11..=34 | 125..=132)
                && post_rec.quantity > 0
                && ctx
                    .sde
                    .types
                    .get(&post_rec.type_id)
                    .is_some_and(|t| t.category_id == 8)
            {
                loaded_sublocs.push(post_rec.clone());
            }
        }
    }

    let is_in_space = session.station_id.is_none() && session.structure_id.is_none();
    let is_script = ctx.sde.types.get(&charge_type_id).is_some_and(|t| t.group_id == 908);
    if is_in_space && !is_script && first_mod_group_id != 481 && reload_time_ms > 0.0 {
        let reload_secs = (reload_time_ms / 1000.0).ceil() as u64;
        (tactical_hooks.set_modules_reload_until)(
            ctx,
            &all_target_modules,
            ctx.now_unix_secs() + reload_secs,
        );
        if let Some(sys_id) = session.solar_system_id {
            if ctx.systems.get_handle(sys_id).is_some() {
                let sim_now = ctx.systems.get_system_sim_elapsed(sys_id);
                ctx.systems.record_module_reload_sim_deadlines(
                    &all_target_modules,
                    sys_id,
                    sim_now,
                    sim_now + (reload_time_ms / 1000.0),
                );
            }
        }
    }

    ctx.invalidate_ship_fitting(ship_id);
    for (old_flag, old_type_id, old_qty) in expelled_sublocs {
        let replaced_same_type = loaded_sublocs
            .iter()
            .any(|n| n.flag == old_flag && n.type_id == old_type_id);
        if !replaced_same_type {
            (tactical_hooks.emit_charge_sublocation_quantity_change)(
                ctx,
                char_id,
                ship_id,
                old_flag,
                old_type_id,
                old_qty,
                0,
            );
        }
    }
    for loaded_rec in &loaded_sublocs {
        (tactical_hooks.emit_godma_charge_sublocation_prime)(ctx, char_id, ship_id, loaded_rec);
        (tactical_hooks.emit_charge_sublocation_quantity_change)(
            ctx,
            char_id,
            ship_id,
            loaded_rec.flag,
            loaded_rec.type_id,
            0,
            loaded_rec.quantity,
        );
    }

    let _ = ctx.emit_typed(
        NotificationTarget::Character(char_id),
        OnChargeBeingLoadedToModule {
            item_ids: all_target_modules.clone(),
            charge_type_id: charge_type_id as i64,
            time_ms: reload_time_ms,
        },
    );
    emit_charge_and_bank_ammo_loaded(ctx, char_id, ship_id, &all_target_modules);
    if let (Some((old_cpu, old_pg)), Ok(new_fit)) =
        (old_fit_loads, ctx.get_or_rebuild_ship_fitting(char_id, ship_id))
    {
        let eval_ctx = new_fit.evaluated_context(&ctx.sde);
        let new_cpu = eval_ctx.ship.get_attribute(eve_sde::attr_ids::CPU_LOAD, &ctx.sde);
        let new_pg = eval_ctx.ship.get_attribute(eve_sde::attr_ids::POWER_LOAD, &ctx.sde);
        let _ = ctx.notify_ship_fitting_load_changes(
            char_id, ship_id, old_cpu, new_cpu, old_pg, new_pg,
        );
    }
    let (charge_gid, charge_cid) = ctx
        .sde
        .types
        .get(&charge_type_id)
        .map(|t| (t.group_id, t.category_id))
        .unwrap_or((0, 0));
    crate::services::operations_manager_helpers::record_server_operation_event(
        ctx,
        char_id,
        "loadChargesCount",
        &[
            ("typeID", charge_type_id.to_string()),
            ("groupID", charge_gid.to_string()),
            ("categoryID", charge_cid.to_string()),
        ],
        total_needed.max(1) as u32,
    );

    Ok(PyRep::keyval([
        ("reloadTimeMs", PyRep::Real(reload_time_ms)),
        ("totalLoaded", PyRep::Integer(total_needed as i64)),
    ]))
}

#[cfg(test)]
#[path = "notify_emitters_seasons_tactical_tests.rs"]
mod notify_emitters_seasons_tactical_tests;

