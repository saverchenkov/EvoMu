//! Cluster Miscellaneous & Shipcaster Shared State + `charMgr` Settings RPC Handlers.
//!
//! Provides SDE-backed, persisted implementations for:
//! - `charMgr.SaveCharacterSetting` and `charMgr.DeleteCharacterSetting`
//! - Shared shipcaster state, Zarzakh Horizon Siege state, and ballpark object helpers
//!   (shipcaster RPCs dispatch directly via `services::shipcaster_ops::RPCS`)

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_db::WorldRepository;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SdeRegistry;
use std::collections::HashMap;
use std::sync::Arc;

/// Per-character limits to prevent memory and storage exhaustion.
const MAX_SETTINGS_PER_CHAR: usize = 500;
const MAX_SETTING_KEY_LEN: usize = 128;
const MAX_SETTING_VAL_SERIALIZED_BYTES: usize = 4_096;

/// World-sim runtime hook ports inverted from `pve` (`pve_content_providers`) into
/// `foundation` (`cluster_macho_misc_services`) via [`register_misc_waypoints_hooks`] (`#1682`).
#[derive(Clone, Copy)]
pub struct MiscWaypointsWorldSimHooks {
    pub sync_waypoints_on_login: fn(&ServerContext, i64),
    pub sync_waypoints_from_char_settings:
        fn(&ServerContext, i64, &PyRep) -> Result<(), BridgeRpcError>,
}

/// Registers navigation waypoint hooks onto `sde` during `ServerContext` initialization.
pub fn register_misc_waypoints_hooks(sde: &SdeRegistry, hooks: MiscWaypointsWorldSimHooks) {
    sde.set_runtime_hook(hooks);
}

fn try_misc_waypoints_hooks(sde: &SdeRegistry) -> Option<Arc<MiscWaypointsWorldSimHooks>> {
    sde.get_runtime_hook::<MiscWaypointsWorldSimHooks>()
}

pub use crate::router::service_runtime_state::{
    default_pirate_fob_pads, sde_launchers, sde_starter_launchers, ClusterMiscRuntimeState,
    LandingPadRecord, LauncherRecord, StarterLauncherRecord, HORIZON_SIEGE_ACTIVE_SECS,
    HORIZON_SIEGE_COOLDOWN_SECS, HORIZON_SIEGE_WARNING_SECS,
};
use crate::router::service_runtime_state::{
    launcher_from_db, launcher_to_db, pad_from_db, pad_to_db, starter_launcher_from_db,
    starter_launcher_to_db,
};
#[cfg(test)]
use crate::router::service_runtime_state::starter_type_and_faction_for_race;
pub use eve_db::{
    HorizonSiegePhase, OfferedLoadSlot, PendingZarzakhTollQuote, ZarzakhHorizonSiegeState,
};

/// Executes a closure with exclusive access to the miscellaneous runtime state mutex.
/// SDE-backed shipcaster launchers are seeded once during server startup.
pub fn with_misc_state<R>(
    ctx: &ServerContext,
    f: impl FnOnce(&mut ClusterMiscRuntimeState) -> R,
) -> R {
    with_misc_state_arc(&ctx.cluster_misc_state, &ctx.sde, f)
}

pub(crate) fn with_misc_state_arc<R>(
    misc: &std::sync::Arc<
        eve_db::lock_rank::RankedMutex<ClusterMiscRuntimeState, { eve_db::lock_rank::RANK_LEAF }>,
    >,
    _sde: &SdeRegistry,
    f: impl FnOnce(&mut ClusterMiscRuntimeState) -> R,
) -> R {
    let mut guard = misc.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Persists the character settings and cluster travel state to SQLite via `service_state_blobs`.
pub(crate) fn persist_misc_state(ctx: &ServerContext) {
    persist_misc_state_arc(&ctx.cluster_misc_state, &ctx.sde, &ctx.db);
}

pub(crate) fn persist_misc_state_arc(
    misc: &std::sync::Arc<
        eve_db::lock_rank::RankedMutex<ClusterMiscRuntimeState, { eve_db::lock_rank::RANK_LEAF }>,
    >,
    sde: &SdeRegistry,
    db: &WorldRepository,
) {
    let p = with_misc_state_arc(misc, sde, |st| eve_db::PersistedClusterMiscState {
        persisted_shipcaster_state: st.sde_initialized,
        char_settings: st.char_settings.clone(),
        landing_pads: st.landing_pads.iter().map(pad_to_db).collect(),
        launchers: st.launchers.iter().map(launcher_to_db).collect(),
        starter_launchers: st
            .starter_launchers
            .iter()
            .map(starter_launcher_to_db)
            .collect(),
        used_starter_shipcaster_chars: st.used_starter_shipcaster_chars.clone(),
        offered_load_slots: st.offered_load_slots.clone(),
        char_energy: HashMap::new(),
        target_cooldowns: st.target_cooldowns.clone(),
        target_charges: st.target_charges.clone(),
        zarzakh_toll_quotes: st.zarzakh_toll_quotes.clone(),
        zarzakh_horizon_siege: st.zarzakh_horizon_siege.clone(),
    });
    let _ = db.try_with_mut_snapshot(|snap| {
        let mut p = p;
        // `char_energy` lives authoritatively in `WorldStateSnapshot`; never overwrite DB energy
        // when persisting unrelated runtime misc state.
        p.char_energy = snap
            .cluster_and_runtime
            .cluster_misc_state
            .as_ref()
            .map(|m| m.char_energy.clone())
            .unwrap_or_default();
        snap.cluster_and_runtime.cluster_misc_state = Some(p);
        Ok::<(), String>(())
    });
}

/// Returns the dictionary of saved character UI settings for consumption by `charMgr.GetCharacterSettings`.
pub(crate) fn get_character_settings_dict(ctx: &ServerContext, char_id: i64) -> PyRep {
    if let Some(hooks) = try_misc_waypoints_hooks(&ctx.sde) {
        (hooks.sync_waypoints_on_login)(ctx, char_id);
    }
    with_misc_state(ctx, |st| {
        let settings = st.char_settings.get(&char_id).cloned().unwrap_or_default();
        let entries: Vec<(PyRep, PyRep)> = settings
            .into_iter()
            .map(|(k, v)| (PyRep::String(k), v))
            .collect();
        PyRep::Dict(entries)
    })
}

pub fn populate_shipcaster_balls(solar_system_id: u32, ballpark: &mut eve_destiny::Ballpark) {
    populate_shipcaster_balls_with_sde(solar_system_id, ballpark, None, None);
}

pub fn populate_shipcaster_balls_from_db(
    solar_system_id: u32,
    ballpark: &mut eve_destiny::Ballpark,
    db: Option<&Arc<WorldRepository>>,
) {
    populate_shipcaster_balls_with_sde(solar_system_id, ballpark, None, db);
}

pub fn populate_shipcaster_balls_with_sde(
    solar_system_id: u32,
    ballpark: &mut eve_destiny::Ballpark,
    sde: Option<&SdeRegistry>,
    db: Option<&Arc<WorldRepository>>,
) {
    let persisted = db.and_then(|repo| {
        repo.with_snapshot(|snap| snap.cluster_and_runtime.cluster_misc_state.clone())
    });
    let launchers = persisted
        .as_ref()
        .filter(|p| p.persisted_shipcaster_state && !p.launchers.is_empty())
        .map(|p| p.launchers.iter().cloned().map(launcher_from_db).collect())
        .or_else(|| sde.map(sde_launchers))
        .unwrap_or_default();
    let starter_launchers = persisted
        .as_ref()
        .filter(|p| p.persisted_shipcaster_state && !p.starter_launchers.is_empty())
        .map(|p| {
            p.starter_launchers
                .iter()
                .cloned()
                .map(starter_launcher_from_db)
                .collect()
        })
        .or_else(|| sde.map(sde_starter_launchers))
        .unwrap_or_default();
    let now_unix = db.map(|d| d.clock().now_unix_secs()).unwrap_or(0);
    let pads = persisted
        .filter(|p| p.persisted_shipcaster_state)
        .map(|p| p.landing_pads.into_iter().map(pad_from_db).collect())
        .unwrap_or_else(|| default_pirate_fob_pads(now_unix));
    for l in launchers {
        if l.solar_system_id == solar_system_id {
            let (group_id, category_id) = if l.type_id == 79_018 {
                (4549, 65)
            } else {
                sde.and_then(|s| s.types.get(&l.type_id))
                    .map(|t| (t.group_id, t.category_id))
                    .unwrap_or((4549, 2))
            };
            ballpark.add_static_ball_with_meta(
                eve_destiny::Ball {
                    id: l.item_id,
                    type_id: l.type_id,
                    position: l.position,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 0.0,
                    mass: 1.0e10,
                    radius: 20_000.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Rigid,
                },
                eve_destiny::SlimItemMeta {
                    group_id,
                    category_id,
                    owner_id: l.faction_id as i64,
                    char_id: None,
                    corp_id: 0,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    ..Default::default()
                },
            );
        }
    }
    for sl in starter_launchers {
        if sl.solar_system_id == solar_system_id {
            let (group_id, category_id) = sde
                .and_then(|s| s.types.get(&sl.type_id))
                .map(|t| (t.group_id, t.category_id))
                .unwrap_or((4549, 2));
            ballpark.add_static_ball_with_meta(
                eve_destiny::Ball {
                    id: sl.item_id,
                    type_id: sl.type_id,
                    position: sl.position,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 0.0,
                    mass: 1.0e10,
                    radius: 20_000.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Rigid,
                },
                eve_destiny::SlimItemMeta {
                    group_id,
                    category_id,
                    owner_id: sl.faction_id as i64,
                    char_id: None,
                    corp_id: 0,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    ..Default::default()
                },
            );
        }
    }
    for p in pads {
        if p.solar_system_id == solar_system_id {
            let (group_id, category_id) = if p.type_id == 79_018 {
                (4549, 65)
            } else {
                sde.and_then(|s| s.types.get(&p.type_id))
                    .map(|t| (t.group_id, t.category_id))
                    .unwrap_or((4547, 2))
            };
            ballpark.add_static_ball_with_meta(
                eve_destiny::Ball {
                    id: p.item_id,
                    type_id: p.type_id,
                    position: p.position,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 0.0,
                    mass: 1.0e10,
                    radius: 20_000.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Rigid,
                },
                eve_destiny::SlimItemMeta {
                    group_id,
                    category_id,
                    owner_id: p.faction_id as i64,
                    char_id: None,
                    corp_id: 0,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    ..Default::default()
                },
            );
        }
    }
}

pub fn is_character_online(ctx: &ServerContext, target_char_id: i64) -> bool {
    let uid_opt = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&target_char_id).map(|c| c.user_id));
    uid_opt.is_some_and(|uid| {
        ctx.db
            .get_online_session(uid)
            .is_some_and(|os| os.character_id == Some(target_char_id))
    })
}

pub fn get_or_create_offered_load_slot(
    ctx: &ServerContext,
    char_id: i64,
    current_sys: u32,
) -> Option<(String, u32)> {
    let cap = with_misc_state(ctx, |st| {
        st.system_population_caps
            .get(&current_sys)
            .copied()
            .unwrap_or(usize::MAX)
    });

    let chars_in_sys: Vec<i64> = ctx.db.with_snapshot(|snap| {
        snap.characters
            .values()
            .filter(|c| c.solar_system_id == current_sys)
            .map(|c| c.character_id)
            .collect()
    });
    let online_count = chars_in_sys
        .into_iter()
        .filter(|&cid| is_character_online(ctx, cid))
        .count();

    if online_count >= cap {
        let mut adj_systems: Vec<u32> = ctx
            .sde
            .jumps
            .values()
            .filter(|j| j.from_solar_system_id == current_sys)
            .map(|j| j.to_solar_system_id)
            .collect();
        if adj_systems.is_empty() {
            return None;
        }
        adj_systems.sort_by_key(|&sys| {
            let sys_chars: Vec<i64> = ctx.db.with_snapshot(|snap| {
                snap.characters
                    .values()
                    .filter(|c| c.solar_system_id == sys)
                    .map(|c| c.character_id)
                    .collect()
            });
            sys_chars
                .into_iter()
                .filter(|&cid| is_character_online(ctx, cid))
                .count()
        });
        let alt_sys = adj_systems[0];
        let slot_key = uuid::Uuid::new_v4().to_string();
        with_misc_state(ctx, |st| {
            st.offered_load_slots.insert(
                char_id,
                OfferedLoadSlot {
                    slot_key: slot_key.clone(),
                    original_system_id: current_sys,
                    offered_system_ids: vec![alt_sys],
                    expires_unix: ctx.now_unix() + 300,
                },
            );
        });
        Some((slot_key, alt_sys))
    } else {
        None
    }
}

pub fn validate_and_consume_offered_load_slot(
    ctx: &ServerContext,
    char_id: i64,
    selected_sys: u32,
    slot_key: &str,
) -> bool {
    with_misc_state(ctx, |st| {
        if let Some(offer) = st.offered_load_slots.get(&char_id) {
            if offer.slot_key == slot_key
                && offer.offered_system_ids.contains(&selected_sys)
                && ctx.now_unix() <= offer.expires_unix
            {
                st.offered_load_slots.remove(&char_id);
                return true;
            }
        }
        false
    })
}

fn rpc_err(code: impl Into<String>, msg: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: msg.into(),
        client_error: None,
    }
}

/// Dispatches requests for miscellaneous cluster and shipcaster RPC services.
pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &std::collections::HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        ("charMgr", "SaveCharacterSetting") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(key) = args.first().and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                return Some(Err(rpc_err(
                    "CustomError",
                    "SaveCharacterSetting requires a non-empty setting key",
                )));
            };
            if key.len() > MAX_SETTING_KEY_LEN {
                return Some(Err(rpc_err("CustomError", "Setting key exceeds maximum length")));
            }
            let val = args.get(1).cloned().unwrap_or(PyRep::Bool(true));
            let serialized_len = serde_json::to_string(&val).map(|s| s.len()).unwrap_or(usize::MAX);
            if serialized_len > MAX_SETTING_VAL_SERIALIZED_BYTES {
                return Some(Err(rpc_err(
                    "CustomError",
                    "Setting value exceeds maximum allowed size",
                )));
            }

            if key == "waypoints" {
                let Some(hooks) = try_misc_waypoints_hooks(&ctx.sde) else {
                    return Some(Err(eve_proto::RpcFault::internal(
                        eve_proto::InternalFaultKind::InvariantViolation,
                        "misc waypoints world-sim hooks are not registered",
                    )
                    .into_bridge_rpc_error()));
                };
                return Some(
                    (hooks.sync_waypoints_from_char_settings)(ctx, char_id, &val)
                        .map(|()| PyRep::Bool(true)),
                );
            }

            let insert_res = with_misc_state(ctx, |st| {
                let user_settings = st.char_settings.entry(char_id).or_default();
                if !user_settings.contains_key(key) && user_settings.len() >= MAX_SETTINGS_PER_CHAR {
                    return Err(rpc_err(
                        "CustomError",
                        "Character settings limit reached (maximum 500 keys)",
                    ));
                }
                user_settings.insert(key.to_owned(), val);
                Ok(())
            });

            if let Err(e) = insert_res {
                return Some(Err(e));
            }

            persist_misc_state(ctx);
            Some(Ok(PyRep::Bool(true)))
        }

        ("charMgr", "DeleteCharacterSetting") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(key) = args.first().and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                return Some(Err(rpc_err(
                    "CustomError",
                    "DeleteCharacterSetting requires a non-empty setting key",
                )));
            };
            if key == "waypoints" {
                ctx.db.with_mut_snapshot(|snap| {
                    if let Some(ch) = snap.characters.get_mut(&char_id) {
                        ch.autopilot_waypoints.clear();
                    }
                });
            }
            let _ = with_misc_state(ctx, |st| {
                st.char_settings
                    .get_mut(&char_id)
                    .and_then(|m| m.remove(key))
            });
            persist_misc_state(ctx);
            Some(Ok(PyRep::Bool(true)))
        }

        // Shipcaster RPCs (`shipCasterLandingPadMgr`, `shipCasterLauncherMgr`,
        // `starterShipcasterTravelMgr`, `shipcasterTravelMgr`) dispatch directly via
        // `services::shipcaster_ops::RPCS` (`rpc_registry`); keep only same-layer fallback.
        _ => crate::services::notify_emitters_skills_trade_godma::handle_misc_batch9(
            ctx,
            session,
            service,
            method,
            args,
        ),
    }
}

pub fn check_and_apply_shipcaster_target_cooldown(
    ctx: &ServerContext,
    pad_id: i64,
    cooldown_secs: u64,
) -> Result<(), BridgeRpcError> {
    let now = ctx.now_unix();
    let res = with_misc_state(ctx, |st| {
        if let Some(&expires) = st.target_cooldowns.get(&pad_id) {
            if now < expires {
                return Err(BridgeRpcError {
                    code: "ShipcasterTargetOnCooldown".into(),
                    message: format!(
                        "Shipcaster destination pad {pad_id} is on cooldown for {} more seconds",
                        expires - now
                    ),
                    client_error: None,
                });
            }
            st.target_charges.insert(pad_id, 1);
        }
        let charges = st.target_charges.entry(pad_id).or_insert(1);
        if *charges == 0 {
            return Err(BridgeRpcError {
                code: "ShipcasterTargetNoCharges".into(),
                message: format!("Shipcaster destination pad {pad_id} has 0 remaining charges"),
                client_error: None,
            });
        }
        *charges -= 1;
        st.target_cooldowns.insert(pad_id, now + cooldown_secs);
        Ok(())
    });
    if res.is_ok() {
        persist_misc_state(ctx);
    }
    res
}

fn advance_horizon_siege_at(state: &mut ZarzakhHorizonSiegeState, now_unix: u64) -> bool {
    let prev_phase = state.phase;
    let prev_restricted = state.fulcrum_restricted_to_pirates;
    if state.phase == HorizonSiegePhase::Warning
        && state.active_start_unix > 0
        && now_unix >= state.active_start_unix
    {
        if now_unix < state.active_until_unix {
            state.phase = HorizonSiegePhase::Active;
            state.phase_started_unix = state.active_start_unix;
            state.fulcrum_restricted_to_pirates = true;
            state.instability_points = state.instability_points.max(100);
        } else if now_unix < state.cooldown_until_unix {
            state.phase = HorizonSiegePhase::Stabilizing;
            state.phase_started_unix = state.active_until_unix;
            state.fulcrum_restricted_to_pirates = false;
        } else {
            state.phase = HorizonSiegePhase::Normal;
            state.phase_started_unix = state.cooldown_until_unix;
            state.fulcrum_restricted_to_pirates = false;
            state.instability_points = 0;
        }
    }
    if state.phase == HorizonSiegePhase::Active
        && state.active_until_unix > 0
        && now_unix >= state.active_until_unix
    {
        if now_unix < state.cooldown_until_unix {
            state.phase = HorizonSiegePhase::Stabilizing;
            state.phase_started_unix = state.active_until_unix;
            state.fulcrum_restricted_to_pirates = false;
        } else {
            state.phase = HorizonSiegePhase::Normal;
            state.phase_started_unix = state.cooldown_until_unix;
            state.fulcrum_restricted_to_pirates = false;
            state.instability_points = 0;
        }
    }
    if state.phase == HorizonSiegePhase::Stabilizing
        && state.cooldown_until_unix > 0
        && now_unix >= state.cooldown_until_unix
    {
        state.phase = HorizonSiegePhase::Normal;
        state.phase_started_unix = state.cooldown_until_unix;
        state.fulcrum_restricted_to_pirates = false;
        state.instability_points = 0;
    }
    state.phase != prev_phase || state.fulcrum_restricted_to_pirates != prev_restricted
}

fn emit_zarzakh_horizon_siege_changed(_ctx: &ServerContext, _state: &ZarzakhHorizonSiegeState) {
    // Horizon Siege state is kept server-side only; do not emit `OnInsurgencyStateChangedForFaction`
    // with a synthetic keyval payload.
}

pub fn tick_zarzakh_horizon_siege(ctx: &ServerContext, now_unix: u64) -> ZarzakhHorizonSiegeState {
    let (state, changed) = with_misc_state(ctx, |st| {
        let changed = advance_horizon_siege_at(&mut st.zarzakh_horizon_siege, now_unix);
        (st.zarzakh_horizon_siege.clone(), changed)
    });
    if changed {
        let is_active = state.phase == HorizonSiegePhase::Active;
        ctx.db.with_mut_snapshot(|snap| {
            snap.service_state_blobs
                .remove("zarzakh_horizon_siege_active");
            let _ = snap
                .kv_mut(eve_db::Ns::ZarzakhHorizonSiegeActive)
                .set_with_unix(0, "", &is_active, now_unix);
        });
        persist_misc_state(ctx);
        emit_zarzakh_horizon_siege_changed(ctx, &state);
    }
    state
}

pub fn get_zarzakh_horizon_siege_state(ctx: &ServerContext) -> ZarzakhHorizonSiegeState {
    tick_zarzakh_horizon_siege(ctx, ctx.now_unix())
}

/// Schedules a Zarzakh Horizon Siege warning countdown (`HORIZON_SIEGE_WARNING_SECS = 300s`)
/// when an Insurgency Forward Operating Base enters armor reinforcement (`feat:navigation.zarzakh-local-horizon-siege`).
pub fn schedule_zarzakh_horizon_siege(
    ctx: &ServerContext,
    campaign_id: Option<i64>,
) -> ZarzakhHorizonSiegeState {
    let now = ctx.now_unix();
    let state = with_misc_state(ctx, |st| {
        let _ = advance_horizon_siege_at(&mut st.zarzakh_horizon_siege, now);
        if st.zarzakh_horizon_siege.phase != HorizonSiegePhase::Active {
            let active_start = now + HORIZON_SIEGE_WARNING_SECS;
            let active_until = active_start + HORIZON_SIEGE_ACTIVE_SECS;
            let cooldown_until = active_until + HORIZON_SIEGE_COOLDOWN_SECS;
            st.zarzakh_horizon_siege = ZarzakhHorizonSiegeState {
                phase: HorizonSiegePhase::Warning,
                phase_started_unix: now,
                active_start_unix: active_start,
                active_until_unix: active_until,
                cooldown_until_unix: cooldown_until,
                instability_points: st
                    .zarzakh_horizon_siege
                    .instability_points
                    .saturating_add(50)
                    .min(100),
                triggered_by_campaign_id: campaign_id,
                fulcrum_restricted_to_pirates: false,
            };
        }
        st.zarzakh_horizon_siege.clone()
    });
    let is_active = state.phase == HorizonSiegePhase::Active;
    ctx.db.with_mut_snapshot(|snap| {
        snap.service_state_blobs
            .remove("zarzakh_horizon_siege_active");
        let _ = snap
            .kv_mut(eve_db::Ns::ZarzakhHorizonSiegeActive)
            .set_with_unix(0, "", &is_active, now);
    });
    persist_misc_state(ctx);
    emit_zarzakh_horizon_siege_changed(ctx, &state);
    state
}

/// Immediately activates a Zarzakh Horizon Siege (`HorizonSiegePhase::Active`) when an Insurgency FOB
/// is destroyed or an Insurgency resolves as `EmpireWin` (`feat:navigation.zarzakh-local-horizon-siege`,
/// `feat:navigation.deathless-shipcaster-zarzakh`).
pub fn trigger_zarzakh_horizon_siege(
    ctx: &ServerContext,
    campaign_id: Option<i64>,
    duration_secs: u64,
) -> ZarzakhHorizonSiegeState {
    let now = ctx.now_unix();
    let dur = duration_secs.max(1);
    let state = with_misc_state(ctx, |st| {
        st.zarzakh_horizon_siege = ZarzakhHorizonSiegeState {
            phase: HorizonSiegePhase::Active,
            phase_started_unix: now,
            active_start_unix: now,
            active_until_unix: now + dur,
            cooldown_until_unix: now + dur + HORIZON_SIEGE_COOLDOWN_SECS,
            instability_points: 100,
            triggered_by_campaign_id: campaign_id,
            fulcrum_restricted_to_pirates: true,
        };
        st.zarzakh_horizon_siege.clone()
    });
    ctx.db.with_mut_snapshot(|snap| {
        snap.service_state_blobs
            .remove("zarzakh_horizon_siege_active");
        let _ = snap
            .kv_mut(eve_db::Ns::ZarzakhHorizonSiegeActive)
            .set_with_unix(0, "", &true, now);
    });
    persist_misc_state(ctx);
    emit_zarzakh_horizon_siege_changed(ctx, &state);
    state
}

pub fn is_zarzakh_horizon_siege_active(ctx: &ServerContext) -> bool {
    let state = get_zarzakh_horizon_siege_state(ctx);
    if state.phase == HorizonSiegePhase::Active {
        return true;
    }
    ctx.db.with_snapshot(|snap| {
        snap.kv(eve_db::Ns::ZarzakhHorizonSiegeActive)
            .get::<bool>(0, "")
            .or_else(|| {
                snap.service_state_blobs
                    .get("zarzakh_horizon_siege_active")
                    .and_then(|v| v.parse::<bool>().ok())
            })
            .unwrap_or(false)
    })
}

pub fn set_zarzakh_horizon_siege_active(ctx: &ServerContext, active: bool) {
    if active {
        let _ = trigger_zarzakh_horizon_siege(ctx, None, HORIZON_SIEGE_ACTIVE_SECS);
    } else {
        let now = ctx.now_unix();
        let state = with_misc_state(ctx, |st| {
            st.zarzakh_horizon_siege = ZarzakhHorizonSiegeState {
                phase: HorizonSiegePhase::Normal,
                phase_started_unix: now,
                active_start_unix: 0,
                active_until_unix: 0,
                cooldown_until_unix: 0,
                instability_points: 0,
                triggered_by_campaign_id: None,
                fulcrum_restricted_to_pirates: false,
            };
            st.zarzakh_horizon_siege.clone()
        });
        ctx.db.with_mut_snapshot(|snap| {
            snap.service_state_blobs
                .remove("zarzakh_horizon_siege_active");
            let _ = snap
                .kv_mut(eve_db::Ns::ZarzakhHorizonSiegeActive)
                .set_with_unix(0, "", &false, now);
        });
        persist_misc_state(ctx);
        emit_zarzakh_horizon_siege_changed(ctx, &state);
    }
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a std::collections::HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("charMgr", "SaveCharacterSetting", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("charMgr", "DeleteCharacterSetting", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)] #[path = "cluster_macho_misc_services_tests.rs"] mod cluster_macho_misc_services_tests;

