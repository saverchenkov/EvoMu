//! GM soak, deadwarp, session inspection, wreck spawning, and character reset commands (`#1088`).

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::router::slash_registry::{SlashBoxFuture, SlashInvocation};
use crate::router::{NotificationTarget, ServerContext};
use crate::services::inventory_fitting::fitting_scanners_superweapons::ActiveDbuffEntry;
use crate::services::mobile_deployables::{
    read_deployable_state_snap, write_deployable_state_snap, GROUP_MOBILE_CYNO_BEACON,
    GROUP_MOBILE_CYNO_INHIBITOR, GROUP_MOBILE_DEPOT, GROUP_MOBILE_MICRO_JUMP_UNIT,
    GROUP_MOBILE_OBSERVATORY, GROUP_MOBILE_TRACTOR, GROUP_MOBILE_WARP_DISRUPTOR,
};
use crate::services::mobile_deployables_ext::{GROUP_MOBILE_SCAN_INHIBITOR, GROUP_MOBILE_SIPHON};
use eve_destiny::{unix_to_filetime, DestinyEvent, MovementMode, SpecialFxWireMeta};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use glam::DVec3;
use std::collections::{BTreeSet, HashMap, HashSet};

const SOAK_LOGI_ORBIT_RANGE_M: f64 = 12_000.0;
const SOAK_LOGI_REP_RANGE_M: f64 = 75_000.0;
const SOAK_LOGI_SHIELD_REP_PER_CYCLE: f64 = 450.0;
const SOAK_LOGI_ARMOR_REP_PER_CYCLE: f64 = 450.0;
const SOAK_LOGI_CYCLE_INTERVAL_TICKS: u64 = 2;
const SOAK_LOGI_DBUFF_TTL_SECS: u64 = 30;
const GM_LOGI_SOAK_DBUFF_SOURCE_ID: i64 = -1_088_001;
const DEFAULT_LOGI_SOAK_SHIELD_MOD_TYPE_ID: u32 = 3_596;
const DEFAULT_LOGI_SOAK_ARMOR_MOD_TYPE_ID: u32 = 11_357;
const SOAK_LOGI_FX_SLOTS: [(&str, u8); 2] = [
    ("effects.ShieldTransfer", 0),
    ("effects.RemoteArmourRepair", 1),
];
const DEADWARP_DISTANCE_AU: f64 = 2.0;
const DEADWARP_ARRIVAL_TOLERANCE_M: f64 = 150_000.0;
const DEFAULT_SESSION_LEDGER_LIMIT: usize = 50;
const GROUP_CARGO_CONTAINER: u32 = 12;
const GROUP_WRECK: u32 = 186;
const DEFAULT_WRECK_TYPE_ID: u32 = 26_557;

/// V24 SDE Shield/Armor Command Burst dbuffs cycled by `/soak logi` cruisers (`dbuff_id`, `value`).
const SOAK_LOGI_COMMAND_BURST_DBUFFS: [(u32, f64); 4] = [
    (10, 15.0),  // Shield Burst: Shield Harmonizing
    (11, -15.0), // Shield Burst: Active Shielding
    (13, 15.0),  // Armor Burst: Armor Energizing
    (14, -15.0), // Armor Burst: Rapid Repair
];

/// Active `/soak logi` encounter state tracked per live solar system in `SystemActorState`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GmLogiSoakState {
    #[serde(default)]
    pub soak_id: u64,
    pub solar_system_id: u32,
    pub target_char_id: i64,
    pub target_ship_id: i64,
    pub npc_type_id: u32,
    pub npc_ids: Vec<i64>,
    pub seed: u64,
    pub cycle_count: u64,
    pub cycle_interval_ticks: u64,
    pub last_cycle_tick: u64,
    pub started_unix: u64,
    pub last_cycle_unix: u64,
    pub total_shield_repaired: f64,
    pub total_armor_repaired: f64,
}

/// Phase state machine for multi-tick `/deadwarp` round trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeadwarpPhase {
    Outbound,
    AtAnchorDelay,
    Returning,
}

impl DeadwarpPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outbound => "Outbound",
            Self::AtAnchorDelay => "AtAnchorDelay",
            Self::Returning => "Returning",
        }
    }
}

/// Active `/deadwarp` state tracked per ship ID in the owning live `SystemActorState`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GmDeadwarpState {
    #[serde(default)]
    pub deadwarp_id: u64,
    pub char_id: i64,
    pub solar_system_id: u32,
    pub ship_id: i64,
    pub origin_pos: [f64; 3],
    pub anchor_pos: [f64; 3],
    pub warp_speed_au_s: f64,
    pub phase: DeadwarpPhase,
    pub started_unix: u64,
    pub reached_anchor_unix: Option<u64>,
}

fn err(code: &str, message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: code.into(),
        message: message.into(),
        client_error: None,
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub(crate) fn deterministic_logi_soak_seed(
    solar_system_id: u32,
    char_id: i64,
    ship_id: i64,
    count: usize,
) -> u64 {
    let mut s = splitmix64(u64::from(solar_system_id) ^ 0x1088_0001_u64);
    s = splitmix64(s ^ (char_id as u64));
    s = splitmix64(s ^ (ship_id as u64));
    s = splitmix64(s ^ (count as u64));
    s.max(1)
}

pub(crate) fn deterministic_deadwarp_anchor(
    origin: DVec3,
    solar_system_id: u32,
    ship_id: i64,
) -> DVec3 {
    let seed = splitmix64(
        u64::from(solar_system_id)
            ^ (ship_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ 0xDEAD_1088,
    )
    .max(1);
    let rng = MechanicRng::seeded(seed);
    let u0 = rng.try_unit_f64().unwrap_or(0.25);
    let u1 = rng.try_unit_f64().unwrap_or(0.5);
    let theta = u0 * std::f64::consts::TAU;
    let phi = (u1 - 0.5) * 0.4;
    let cos_phi = phi.cos();
    let dir = DVec3::new(theta.cos() * cos_phi, phi.sin(), theta.sin() * cos_phi).normalize_or(DVec3::X);
    origin + dir * (DEADWARP_DISTANCE_AU * crate::services::space_destiny::AU_IN_METERS)
}

pub(crate) fn pick_logi_npc_type_id(sde: &eve_sde::SdeRegistry) -> u32 {
    // Prefer category 11 NPC logistics cruisers, then logistics ships, then any category 11 entity.
    for candidate in [
        29_768_u32, // Independent Osprey
        29_754,     // Independent Augoror
        29_780,     // Independent Exequror
        29_793,     // Independent Scythe
        11_985,     // Basilisk
        11_987,     // Guardian
        11_978,     // Scimitar
        11_989,     // Oneiros
    ] {
        if sde.types.contains_key(&candidate) {
            return candidate;
        }
    }
    if let Some((&tid, _)) = sde.types.iter().find(|(_, t)| t.category_id == 11) {
        return tid;
    }
    if let Some((&tid, _)) = sde.types.iter().find(|(_, t)| t.group_id == 832) {
        return tid;
    }
    29_768
}

/// Resolves a published V24 repair module type ID for the given `/soak logi` FX GUID.
pub(crate) fn pick_logi_soak_module_type_id(sde: &eve_sde::SdeRegistry, guid: &str) -> u32 {
    let (preferred, fallback_group, default_tid) = match guid {
        "effects.ShieldTransfer" => (
            [3_596_u32, 3_586, 3_606],
            41_u32,
            DEFAULT_LOGI_SOAK_SHIELD_MOD_TYPE_ID,
        ),
        "effects.RemoteArmourRepair" => (
            [11_357_u32, 11_355, 11_359],
            325_u32,
            DEFAULT_LOGI_SOAK_ARMOR_MOD_TYPE_ID,
        ),
        _ => return DEFAULT_LOGI_SOAK_SHIELD_MOD_TYPE_ID,
    };
    for candidate in preferred {
        if sde.types.contains_key(&candidate) {
            return candidate;
        }
    }
    if let Some((&tid, _)) = sde
        .types
        .iter()
        .filter(|(_, t)| t.group_id == fallback_group && t.published)
        .min_by_key(|(&tid, _)| tid)
    {
        return tid;
    }
    default_tid
}

/// Derives a deterministic synthetic module ID for an NPC logi FX slot and alternating cycle parity.
pub(crate) fn logi_soak_synthetic_module_id(npc_id: i64, slot: u8, parity: u8) -> i64 {
    let encoded = (npc_id.unsigned_abs() % 100_000_000_000)
        .saturating_mul(4)
        .saturating_add(u64::from(slot & 1).saturating_mul(2))
        .saturating_add(u64::from(parity & 1))
        .saturating_add(2_000_000);
    -(encoded as i64)
}

/// Resolves both `/soak logi` remote-repair module type IDs ordered by [`SOAK_LOGI_FX_SLOTS`].
fn logi_soak_fx_module_type_ids(sde: &eve_sde::SdeRegistry) -> [u32; 2] {
    [
        pick_logi_soak_module_type_id(sde, "effects.ShieldTransfer"),
        pick_logi_soak_module_type_id(sde, "effects.RemoteArmourRepair"),
    ]
}

/// Registers `special_fx_meta` and emits `DestinyEvent::OnSpecialFX` for all FX slots on one NPC.
pub(crate) fn emit_logi_soak_fx_for_npc(
    bp: &mut eve_destiny::Ballpark,
    mod_type_ids: [u32; 2],
    npc_id: i64,
    target_ship_id: i64,
    duration_ms: f64,
    parity: u8,
    is_active: bool,
) {
    for (guid, slot) in SOAK_LOGI_FX_SLOTS {
        let mod_id = logi_soak_synthetic_module_id(npc_id, slot, parity);
        let mod_type_id = mod_type_ids[usize::from(slot)];
        bp.special_fx_meta.insert(
            (npc_id, Some(mod_id), guid.to_string()),
            SpecialFxWireMeta {
                module_type_id: Some(mod_type_id),
                target_id: Some(target_ship_id),
                other_type_id: None,
                is_offensive: false,
                duration_ms: Some(duration_ms),
                repeat: Some(0),
            },
        );
        bp.emit_event(
            Some(npc_id),
            DestinyEvent::OnSpecialFX {
                ball_id: npc_id,
                module_id: Some(mod_id),
                guid: guid.to_string(),
                is_active,
            },
        );
    }
}

fn resolve_gm_soak_space_ship(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    command_label: &str,
) -> Result<(u32, i64), BridgeRpcError> {
    let msg = format!("{command_label} requires an active ship undocked in space");
    if session.character_id == Some(cid) {
        match ctx.require_undocked_space_ship(session, "MustBeInSpace", &msg, true, false) {
            Ok((_, sys_id, ship_id)) => return Ok((sys_id, ship_id)),
            Err(e) if e.code == "MustBeInSpace" => return Err(e),
            Err(_) => {}
        }
    }
    let db_space = ctx.db.with_snapshot(|snap| {
        snap.characters.get(&cid).and_then(|c| {
            (c.station_id.is_none()
                && c.structure_id.is_none()
                && c.solar_system_id > 0
                && c.active_ship_id > 0)
                .then_some((c.solar_system_id, c.active_ship_id))
        })
    });
    if session.station_id.is_none() && session.structure_id.is_none() {
        if let Some((sys_id, ship_id)) = db_space {
            return Ok((sys_id, ship_id));
        }
    }
    Err(err("MustBeInSpace", msg))
}

fn is_deployable_group(group_id: u32) -> bool {
    matches!(
        group_id,
        GROUP_MOBILE_DEPOT
            | GROUP_MOBILE_TRACTOR
            | GROUP_MOBILE_MICRO_JUMP_UNIT
            | GROUP_MOBILE_CYNO_BEACON
            | GROUP_MOBILE_CYNO_INHIBITOR
            | GROUP_MOBILE_SCAN_INHIBITOR
            | GROUP_MOBILE_SIPHON
            | GROUP_MOBILE_OBSERVATORY
            | GROUP_MOBILE_WARP_DISRUPTOR
    )
}

pub(crate) fn ring_positions_around(
    center: DVec3,
    count: usize,
    radius_m: f64,
    seed: u64,
) -> Vec<DVec3> {
    let rng = MechanicRng::seeded(seed);
    let base_angle = rng.try_unit_f64().unwrap_or(0.0) * std::f64::consts::TAU;
    let step = std::f64::consts::TAU / (count.max(1) as f64);
    (0..count)
        .map(|i| {
            let angle = base_angle + step * (i as f64);
            let vertical = (rng.try_unit_f64().unwrap_or(0.5) - 0.5) * 1_000.0;
            center + DVec3::new(angle.cos() * radius_m, vertical, angle.sin() * radius_m)
        })
        .collect()
}

fn remove_soak_dbuffs_and_notify(
    ctx: &ServerContext,
    solar_system_id: u32,
    char_id: i64,
    ship_id: i64,
) {
    let now_unix = ctx.now_unix();
    let remaining_wire: Vec<(i64, f64, i64)> = ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        let mut rem = Vec::new();
        if let Some(entries) = dbuffs.get_mut(&ship_id) {
            entries.retain(|e| e.source_module_id != GM_LOGI_SOAK_DBUFF_SOURCE_ID);
            entries.retain(|e| e.expires_at_unix > now_unix);
            for e in entries.iter() {
                rem.push((
                    i64::from(e.dbuff_id),
                    e.value,
                    unix_to_filetime(e.expires_at_unix),
                ));
            }
            if entries.is_empty() {
                dbuffs.remove(&ship_id);
            }
        }
        rem
    });

    if let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) {
        if let Err(err) = sys_handle.update_ball_dbuffs_sync(ship_id, remaining_wire) {
            tracing::warn!(solar_system_id, ship_id, %err, "update_ball_dbuffs_sync failed");
        }
    }
    ctx.invalidate_ship_fitting(ship_id);
    ctx.push_fit_projection(char_id, ship_id);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnDbuffUpdated { ship_id },
    );
}

async fn stop_logi_soak_in_system(
    ctx: &ServerContext,
    solar_system_id: u32,
) -> Option<GmLogiSoakState> {
    let sys_handle = ctx.systems.get_handle(solar_system_id)?;
    let prev = sys_handle.take_gm_logi_soak(None).await?;
    let sys_handle_opt = Some(sys_handle);
    if let Some(ref sys_handle) = sys_handle_opt {
        if prev.cycle_count > 0 && !prev.npc_ids.is_empty() {
            let mod_type_ids = logi_soak_fx_module_type_ids(&ctx.sde);
            let fx_duration_ms = (prev.cycle_interval_ticks as f64) * 1_000.0;
            let active_parity = ((prev.cycle_count - 1) % 2) as u8;
            if let Err(err) = sys_handle
                .emit_logi_soak_stop_fx(
                    prev.npc_ids.clone(),
                    prev.target_ship_id,
                    mod_type_ids,
                    fx_duration_ms,
                    active_parity,
                )
                .await
            {
                tracing::warn!(solar_system_id, %err, "emit_logi_soak_stop_fx failed");
            }
            // Flush stop FX while special_fx_meta and cruiser balls are still live (`#1088`).
            let _ = sys_handle.flush_peer_observer_updates(None).await;
        }
    }
    let _ = crate::domain::combat_ops::despawn_entities_in_ballpark(
        ctx,
        sys_handle_opt.as_ref(),
        &prev.npc_ids,
        false,
        false,
        Some(solar_system_id),
    )
    .await;
    remove_soak_dbuffs_and_notify(ctx, solar_system_id, prev.target_char_id, prev.target_ship_id);
    Some(prev)
}

fn logi_soak_status_pyrep(
    cmd: &str,
    solar_system_id: u32,
    state_opt: Option<&GmLogiSoakState>,
    stopped_count: Option<usize>,
) -> PyRep {
    let mut pairs: Vec<(&str, PyRep)> = vec![
        ("command", PyRep::String(cmd.to_string())),
        ("solarSystemID", PyRep::Integer(i64::from(solar_system_id))),
    ];
    if let Some(stopped) = stopped_count {
        pairs.push(("active", PyRep::Bool(false)));
        pairs.push(("stoppedCount", PyRep::Integer(stopped as i64)));
        if let Some(st) = state_opt {
            pairs.push(("targetShipID", PyRep::Integer(st.target_ship_id)));
            pairs.push(("cycleCount", PyRep::Integer(st.cycle_count as i64)));
            pairs.push(("seed", PyRep::Integer(st.seed as i64)));
        }
        return PyRep::keyval(pairs);
    }
    match state_opt {
        Some(st) => {
            pairs.push(("active", PyRep::Bool(true)));
            pairs.push(("targetCharID", PyRep::Integer(st.target_char_id)));
            pairs.push(("targetShipID", PyRep::Integer(st.target_ship_id)));
            pairs.push(("npcTypeID", PyRep::Integer(i64::from(st.npc_type_id))));
            pairs.push(("npcCount", PyRep::Integer(st.npc_ids.len() as i64)));
            pairs.push((
                "npcIDs",
                PyRep::List(st.npc_ids.iter().copied().map(PyRep::Integer).collect()),
            ));
            pairs.push(("seed", PyRep::Integer(st.seed as i64)));
            pairs.push(("cycleCount", PyRep::Integer(st.cycle_count as i64)));
            pairs.push(("startedUnix", PyRep::Integer(st.started_unix as i64)));
            pairs.push(("lastCycleUnix", PyRep::Integer(st.last_cycle_unix as i64)));
            pairs.push(("totalShieldRepaired", PyRep::Real(st.total_shield_repaired)));
            pairs.push(("totalArmorRepaired", PyRep::Real(st.total_armor_repaired)));
        }
        None => {
            pairs.push(("active", PyRep::Bool(false)));
            pairs.push(("npcCount", PyRep::Integer(0)));
            pairs.push(("npcIDs", PyRep::List(Vec::new())));
            pairs.push(("cycleCount", PyRep::Integer(0)));
        }
    }
    PyRep::keyval(pairs)
}

async fn handle_soak_parsed(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
    parsed: crate::router::slash_registry::SoakSlashArgs,
) -> Result<PyRep, BridgeRpcError> {
    let caller_sys = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&cid).map(|c| c.solar_system_id))
        .or(session.solar_system_id)
        .unwrap_or(0);

    let count = match parsed {
        crate::router::slash_registry::SoakSlashArgs::Logi(
            crate::router::slash_registry::SoakLogiAction::Status,
        ) => {
            let state = ctx
                .systems
                .get_handle(caller_sys)
                .and_then(|h| (*h.view().gm_logi_soak).clone());
            return Ok(logi_soak_status_pyrep(cmd, caller_sys, state.as_ref(), None));
        }
        crate::router::slash_registry::SoakSlashArgs::Logi(
            crate::router::slash_registry::SoakLogiAction::Stop,
        ) => {
            let prev = stop_logi_soak_in_system(ctx, caller_sys).await;
            let stopped_n = prev.as_ref().map_or(0, |s| s.npc_ids.len());
            return Ok(logi_soak_status_pyrep(
                cmd,
                caller_sys,
                prev.as_ref(),
                Some(stopped_n),
            ));
        }
        crate::router::slash_registry::SoakSlashArgs::Logi(
            crate::router::slash_registry::SoakLogiAction::Start { count },
        ) => count,
    };

    let (sys_id, ship_id) = resolve_gm_soak_space_ship(ctx, session, cid, "/soak logi")?;
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(err(
            "ShipNotFound",
            format!("Active ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };
    let Some((bp_tick, ship_ball)) = sys_handle
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
    else {
        return Err(err(
            "ShipNotFound",
            format!("Active ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };

    // Replace any existing logi soak in the system cleanly without leaving stale cruisers.
    let _ = stop_logi_soak_in_system(ctx, sys_id).await;

    let npc_type_id = pick_logi_npc_type_id(&ctx.sde);
    let seed = deterministic_logi_soak_seed(sys_id, cid, ship_id, count);
    let positions = ring_positions_around(ship_ball.position, count, SOAK_LOGI_ORBIT_RANGE_M, seed);
    let specs: Vec<(u32, &str, u32, DVec3)> = positions
        .into_iter()
        .map(|pos| (npc_type_id, "GmLogiSoak", 0_u32, pos))
        .collect();

    let spec_count = specs.len() as i64;
    let start_ball_id = ctx.db.with_mut_snapshot(|snap| {
        let start = snap.next_entity_id + 1;
        snap.next_entity_id += spec_count;
        start
    });
    let mut npc_ids = Vec::with_capacity(specs.len());
    let mut built = Vec::with_capacity(specs.len());
    for (idx, &(tid, archetype_hint, spawn_group_id, pos)) in specs.iter().enumerate() {
        let ball_id = start_ball_id + idx as i64;
        let rng_seed = ctx
            .combat_rng_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (ball, cs, npc_meta, entity) =
            crate::services::combat_crimewatch::combat_npc_ai::build_specialized_npc_spawn_item(
                &ctx.sde,
                sys_id,
                ball_id,
                tid,
                archetype_hint,
                spawn_group_id,
                pos,
                rng_seed,
                &mut |entity| {
                    entity.archetype = "GmLogiSoak".to_string();
                    entity.faction_id = 500_021;
                    entity.damage_vector = Default::default();
                    entity.remote_shield_rep = SOAK_LOGI_SHIELD_REP_PER_CYCLE;
                    entity.remote_armor_rep = SOAK_LOGI_ARMOR_REP_PER_CYCLE;
                    entity.remote_rep_range = SOAK_LOGI_REP_RANGE_M;
                    entity.optimal_range = SOAK_LOGI_ORBIT_RANGE_M;
                    entity.orbit_range = SOAK_LOGI_ORBIT_RANGE_M;
                    entity.bounty_isk = 0.0;
                },
            );
        if let Err(domain_err) = crate::domain::combat_ops::spawn_entity_in_ballpark(
            ctx,
            &sys_handle,
            crate::domain::combat_ops::SpawnEntityInBallparkRequest {
                entity_id: Some(ball_id),
                db_item: None,
                ball,
                payload: crate::domain::combat_ops::SpawnBallPayload::Meta {
                    combat_state: cs,
                    slim_meta: npc_meta,
                },
                mark_non_interactive: false,
            },
        )
        .await
        {
            let _ = crate::domain::combat_ops::despawn_entities_in_ballpark(
                ctx,
                Some(&sys_handle),
                &npc_ids,
                false,
                false,
                Some(sys_id),
            )
            .await;
            return Err(crate::services::domain_err_to_rpc(domain_err));
        }
        built.push((ball_id, entity));
        npc_ids.push(ball_id);
    }
    crate::combat::npc_ai_weapons_loot::clear_extended_npc_weapon_runtime(ctx, sys_id, &npc_ids);
    crate::services::combat_crimewatch::insert_extended_npcs(
        ctx,
        sys_id,
        built.into_iter().map(|(_, entity)| entity),
    );

    for &npc_id in &npc_ids {
        let _ = sys_handle
            .set_movement_mode(
                npc_id,
                MovementMode::Orbit {
                    target_id: ship_id,
                    range: SOAK_LOGI_ORBIT_RANGE_M,
                },
            )
            .await;
    }

    let now_unix = ctx.now_unix();
    let mut soak_state = GmLogiSoakState {
        soak_id: 0,
        solar_system_id: sys_id,
        target_char_id: cid,
        target_ship_id: ship_id,
        npc_type_id,
        npc_ids,
        seed,
        cycle_count: 0,
        cycle_interval_ticks: SOAK_LOGI_CYCLE_INTERVAL_TICKS,
        last_cycle_tick: bp_tick,
        started_unix: now_unix,
        last_cycle_unix: 0,
        total_shield_repaired: 0.0,
        total_armor_repaired: 0.0,
    };

    crate::services::lookup_svc::register_gm_soak_step_hook(
        &ctx.sde,
        crate::services::lookup_svc::GmSoakStepHook {
            step_gm_soak_and_deadwarp_for_system,
        },
    );
    let Some(assigned_soak_id) = sys_handle.set_gm_logi_soak(soak_state.clone()).await else {
        let _ = crate::domain::combat_ops::despawn_entities_in_ballpark(
            ctx,
            Some(&sys_handle),
            &soak_state.npc_ids,
            false,
            false,
            Some(sys_id),
        )
        .await;
        return Err(err(
            "SystemStopping",
            format!("Solar system {sys_id} actor stopped before /soak logi started"),
        ));
    };
    soak_state.soak_id = assigned_soak_id;

    Ok(logi_soak_status_pyrep(cmd, sys_id, Some(&soak_state), None))
}

fn deadwarp_status_pyrep(
    cmd: &str,
    ship_id: i64,
    solar_system_id: u32,
    state_opt: Option<&GmDeadwarpState>,
    stopped: Option<bool>,
) -> PyRep {
    let mut pairs: Vec<(&str, PyRep)> = vec![
        ("command", PyRep::String(cmd.to_string())),
        ("shipID", PyRep::Integer(ship_id)),
        ("solarSystemID", PyRep::Integer(i64::from(solar_system_id))),
        ("distanceAU", PyRep::Real(DEADWARP_DISTANCE_AU)),
    ];
    if let Some(did_stop) = stopped {
        pairs.push(("active", PyRep::Bool(false)));
        pairs.push(("stopped", PyRep::Bool(did_stop)));
        pairs.push(("phase", PyRep::String("Stopped".into())));
        return PyRep::keyval(pairs);
    }
    match state_opt {
        Some(st) => {
            pairs.push(("active", PyRep::Bool(true)));
            pairs.push(("phase", PyRep::String(st.phase.as_str().to_string())));
            pairs.push((
                "originPos",
                PyRep::List(st.origin_pos.into_iter().map(PyRep::Real).collect()),
            ));
            pairs.push((
                "anchorPos",
                PyRep::List(st.anchor_pos.into_iter().map(PyRep::Real).collect()),
            ));
            pairs.push(("warpSpeedAuS", PyRep::Real(st.warp_speed_au_s)));
            pairs.push(("startedUnix", PyRep::Integer(st.started_unix as i64)));
            pairs.push((
                "reachedAnchorUnix",
                st.reached_anchor_unix
                    .map(|u| PyRep::Integer(u as i64))
                    .unwrap_or(PyRep::None),
            ));
        }
        None => {
            pairs.push(("active", PyRep::Bool(false)));
            pairs.push(("phase", PyRep::String("Idle".into())));
        }
    }
    PyRep::keyval(pairs)
}

async fn handle_deadwarp_parsed(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
    parsed: crate::router::slash_registry::DeadwarpSlashArgs,
) -> Result<PyRep, BridgeRpcError> {
    let (caller_sys, caller_ship) = ctx
        .db
        .with_snapshot(|snap| {
            snap.characters
                .get(&cid)
                .map(|c| (c.solar_system_id, c.active_ship_id))
        })
        .unwrap_or((
            session.solar_system_id.unwrap_or(0),
            session.ship_id.unwrap_or(0),
        ));

    match parsed {
        crate::router::slash_registry::DeadwarpSlashArgs::Status => {
            let found = ctx
                .systems
                .find_live_gm_deadwarp_for_ship_or_char(caller_ship, cid);
            let st = found.as_ref().map(|(_, s)| s);
            return Ok(deadwarp_status_pyrep(
                cmd,
                found.as_ref().map_or(caller_ship, |(_, s)| s.ship_id),
                found.as_ref().map_or(caller_sys, |(sid, s)| {
                    if s.solar_system_id > 0 {
                        s.solar_system_id
                    } else {
                        *sid
                    }
                }),
                st,
                None,
            ));
        }
        crate::router::slash_registry::DeadwarpSlashArgs::Stop => {
            let found = ctx
                .systems
                .find_live_gm_deadwarp_for_ship_or_char(caller_ship, cid);
            let removed = if let Some((found_sys, found_st)) = found {
                if let Some(found_handle) = ctx.systems.get_handle(found_sys) {
                    found_handle
                        .remove_gm_deadwarp(found_st.ship_id, Some(cid))
                        .await
                        .map(|st| (found_sys, st))
                } else {
                    None
                }
            } else {
                None
            };
            let (target_sys, target_ship) = removed
                .as_ref()
                .map(|(found_sys, s)| {
                    let sys = if s.solar_system_id > 0 {
                        s.solar_system_id
                    } else {
                        *found_sys
                    };
                    (sys, s.ship_id)
                })
                .unwrap_or((caller_sys, caller_ship));
            if target_sys > 0 && target_ship > 0 {
                if let Some(sys_handle) = ctx.systems.get_handle(target_sys) {
                    let _ = sys_handle
                        .set_movement_mode(target_ship, MovementMode::Stop)
                        .await;
                    crate::services::space_destiny::clear_warp_tracking(
                        &sys_handle,
                        target_ship,
                    );
                }
            }
            return Ok(deadwarp_status_pyrep(
                cmd,
                target_ship,
                target_sys,
                None,
                Some(removed.is_some()),
            ));
        }
        crate::router::slash_registry::DeadwarpSlashArgs::Start => {}
    }

    let (sys_id, ship_id) = resolve_gm_soak_space_ship(ctx, session, cid, "/deadwarp")?;
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(err(
            "ShipNotFound",
            format!("Active ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };
    let Some((_, ship_ball)) = sys_handle
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
    else {
        return Err(err(
            "ShipNotFound",
            format!("Active ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };

    crate::services::nav_warp_interdiction::ensure_not_in_active_warp(&ship_ball.mode)?;

    let origin_pos = ship_ball.position;
    let anchor_pos = deterministic_deadwarp_anchor(origin_pos, sys_id, ship_id);
    let warp_speed =
        crate::services::space_destiny::compute_pilot_warp_speed_au_s(ctx, cid, sys_id, ship_ball.type_id)
            .max(1.5);
    let mode = MovementMode::new_warp(origin_pos, anchor_pos, warp_speed);

    if let Err(reason) = sys_handle
        .set_warp_movement_mode(
            ship_id,
            mode,
            crate::system_actor::WarpProvenance::PlayerOrFleetWarp,
        )
        .await
    {
        return Err(err(
            "DestinyCommandFailed",
            format!("/deadwarp outbound warp failed: {reason}"),
        ));
    }

    crate::services::space_destiny::track_player_or_fleet_warp(&sys_handle, ship_id, cid);

    let mut state = GmDeadwarpState {
        deadwarp_id: 0,
        char_id: cid,
        solar_system_id: sys_id,
        ship_id,
        origin_pos: origin_pos.to_array(),
        anchor_pos: anchor_pos.to_array(),
        warp_speed_au_s: warp_speed,
        phase: DeadwarpPhase::Outbound,
        started_unix: ctx.now_unix(),
        reached_anchor_unix: None,
    };
    crate::services::lookup_svc::register_gm_soak_step_hook(
        &ctx.sde,
        crate::services::lookup_svc::GmSoakStepHook {
            step_gm_soak_and_deadwarp_for_system,
        },
    );
    let Some(assigned_deadwarp_id) = sys_handle.insert_gm_deadwarp(ship_id, state.clone()).await
    else {
        crate::services::space_destiny::clear_warp_tracking(&sys_handle, ship_id);
        return Err(err(
            "SystemStopping",
            format!("Solar system {sys_id} actor stopped before /deadwarp started"),
        ));
    };
    state.deadwarp_id = assigned_deadwarp_id;

    Ok(deadwarp_status_pyrep(cmd, ship_id, sys_id, Some(&state), None))
}

/// Live PvE site object/container/wreck IDs in a solar system that `/sysjunkclear` must never purge.
struct ProtectedPveSiteObjects {
    ids: HashSet<i64>,
}

impl ProtectedPveSiteObjects {
    fn collect_in_snap(
        snap: &eve_db::WorldStateSnapshot,
        sys_id: u32,
        now_unix: u64,
        now_ft: i64,
    ) -> Self {
        let mut ids = HashSet::new();

        // Exploration sites (hackable cans, DED gates, active NPCs), un-scooped active spewed loot
        // cans, and wormhole decloaked relays stored in `PVE_EXPLORATION_NOTE_ID`.
        if let Some(note) = snap
            .owner_notes
            .get(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
        {
            if let Ok(reg) = serde_json::from_str::<
                crate::services::pve_exploration::PveExplorationRegistry,
            >(&note.note)
            {
                if let Some(sites) = reg.sites_by_system.get(&sys_id) {
                    for site in sites {
                        if !site.cleared
                            && !crate::services::pve_exploration::is_site_expired_in_reg(
                                &reg, site, now_unix,
                            )
                        {
                            for &can_id in &site.hackable_can_ids {
                                if can_id > 0 {
                                    ids.insert(can_id);
                                }
                            }
                            if let Some(gid) = site.gate_ball_id.filter(|&id| id > 0) {
                                ids.insert(gid);
                            }
                            for &nid in &site.active_npc_ball_ids {
                                if nid > 0 {
                                    ids.insert(nid);
                                }
                            }
                        }
                    }
                }
                for can in reg.spewed_cans.values() {
                    if can.solar_system_id == sys_id
                        && !can.scooped
                        && now_unix < can.despawn_at_sec
                        && can.can_item_id > 0
                    {
                        ids.insert(can.can_item_id);
                    }
                }
                for relay in reg.active_relays.values() {
                    if relay.solar_system_id == sys_id {
                        if relay.relay_ball_id > 0 {
                            ids.insert(relay.relay_ball_id);
                        }
                        if let Some(dbid) = relay.spawned_drifter_ball_id.filter(|&id| id > 0) {
                            ids.insert(dbid);
                        }
                    }
                }
            }
        }

        // Active seasonal event site relays and encounter balls.
        if let Some(sites) = snap.pve_special_sites.seasonal_event_sites.get(&sys_id) {
            let active_season_id =
                crate::services::pve_special_sites_combat::active_season_in_snapshot(snap, now_ft)
                    .map(|s| s.season_id);
            let details_map =
                crate::services::pve_special_sites_combat::load_seasonal_site_details_map(snap);
            for site in sites {
                if crate::services::pve_special_sites_combat::seasonal_site_valid_in_snap(
                    snap,
                    sys_id,
                    site,
                    active_season_id,
                    now_ft,
                    now_unix,
                ) {
                    if site.boss_npc_ball_id > 0 {
                        ids.insert(site.boss_npc_ball_id);
                    }
                    for &ebid in &site.escort_ball_ids {
                        if ebid > 0 {
                            ids.insert(ebid);
                        }
                    }
                    if let Some(d) = details_map.get(&site.instance_id) {
                        if d.relay_ball_id > 0 {
                            ids.insert(d.relay_ball_id);
                        }
                    }
                }
            }
        }

        // Active Abyssal pocket caches/subnodes/traces, Drifter/Triglavian beacons, observatories,
        // and active GM dungeon editor room spawns.
        for pocket in snap.abyssal_state.pockets.values() {
            if pocket.completed || pocket.collapsed_destroyed {
                continue;
            }
            if pocket.abyssal_solar_system_id == sys_id {
                for room in &pocket.rooms {
                    if room.cache_item_id > 0 {
                        ids.insert(room.cache_item_id);
                        ids.insert(room.cache_item_id + 500_000);
                    }
                }
            }
            if pocket.origin_solar_system_id == sys_id && pocket.trace_ball_id > 0 {
                ids.insert(pocket.trace_ball_id);
            }
        }
        if let Some(hive) = snap.pve_special_sites.drifter_hives.get(&sys_id) {
            if !hive.cleared {
                for room in &hive.rooms {
                    if room.beacon_ball_id > 0 {
                        ids.insert(room.beacon_ball_id);
                    }
                }
            }
        }
        if let Some(sites) = snap.pve_special_sites.triglavian_sites.get(&sys_id) {
            for site in sites {
                if !site.completed && site.beacon_ball_id > 0 {
                    ids.insert(site.beacon_ball_id);
                }
            }
        }
        for obs in snap.fob_observatory_state.observatory_sites.values() {
            if obs.solar_system_id == sys_id {
                if obs.gate_id > 0 {
                    ids.insert(obs.gate_id);
                }
                if obs.world_ark_id > 0 {
                    ids.insert(obs.world_ark_id);
                }
            }
        }
        for ed in snap.dungeon_editor.active_editors.values() {
            if ed.solar_system_id == Some(sys_id) {
                for &bid in &ed.spawned_ball_ids {
                    if bid > 0 {
                        ids.insert(bid);
                    }
                }
            }
        }

        Self { ids }
    }

    fn contains(&self, snap: &eve_db::WorldStateSnapshot, id: i64) -> bool {
        self.ids.contains(&id)
            || crate::services::pve_dungeon_runtime_hooks::is_active_dungeon_object_in_snap(
                snap, id,
            )
            || crate::services::pve_homefront_runtime::is_active_homefront_space_object_in_snap(
                snap, id,
            )
    }
}

async fn handle_sysjunkclear_parsed(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
    _parsed: crate::router::slash_registry::SysJunkClearSlashArgs,
) -> Result<PyRep, BridgeRpcError> {
    let sys_id = ctx
        .db
        .with_snapshot(|snap| snap.characters.get(&cid).map(|c| c.solar_system_id))
        .or(session.solar_system_id)
        .unwrap_or(0);
    if sys_id == 0 {
        return Err(err(
            "SolarSystemNotFound",
            "Caller has no active solar system for /sysjunkclear",
        ));
    }

    let now_unix = ctx.now_unix();
    let now_ft = ctx.now_blueos_filetime_ticks();
    let sys_id_i64 = i64::from(sys_id);
    let mut wreck_ids: HashSet<i64> = HashSet::new();
    let mut jetcan_ids: HashSet<i64> = HashSet::new();
    let mut expired_dep_ids: HashSet<i64> = HashSet::new();
    let mut warp_bubble_ids: HashSet<i64> = HashSet::new();

    // Snapshot candidate ballpark wrecks/containers before taking the DB snapshot (Systems -> Ballpark
    // -> DB Snapshot lock order) so every live PvE site registry check evaluates on the same snapshot
    // and never purges ballpark-only PvE props like Deadspace Relay Beacons (`type_id == 23`).
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let ball_candidates: Vec<(i64, bool)> = if let Some(ref sys_handle) = sys_handle_opt {
        let view = sys_handle.view();
        let mut candidates = Vec::new();
        for (&bid, b) in &view.balls {
            let group_id = view
                .group_id(bid)
                .or_else(|| ctx.sde.types.get(&b.type_id).map(|t| t.group_id))
                .unwrap_or(0);
            if group_id == GROUP_WRECK {
                candidates.push((bid, true));
            } else if b.type_id == 23 || group_id == GROUP_CARGO_CONTAINER {
                candidates.push((bid, false));
            }
        }
        candidates
    } else {
        Vec::new()
    };

    ctx.db.with_snapshot(|snap| {
        let protected_pve =
            ProtectedPveSiteObjects::collect_in_snap(snap, sys_id, now_unix, now_ft);
        let dep_state = read_deployable_state_snap(snap);
        for rec in dep_state.deployables.values() {
            if rec.solar_system_id == sys_id
                && now_unix >= rec.expires_at_unix
                && !protected_pve.contains(snap, rec.item_id)
            {
                expired_dep_ids.insert(rec.item_id);
            }
        }
        for item in snap.items.values() {
            if item.location_id != sys_id_i64 || protected_pve.contains(snap, item.item_id) {
                continue;
            }
            let sde_type = ctx.sde.types.get(&item.type_id);
            let group_id = sde_type.map(|t| t.group_id).unwrap_or(0);
            let is_wreck = group_id == GROUP_WRECK
                || sde_type.is_some_and(|t| t.category_id == 2 && t.name.ends_with(" Wreck"));
            if is_wreck {
                wreck_ids.insert(item.item_id);
                continue;
            }
            if item.type_id == 23 || group_id == GROUP_CARGO_CONTAINER {
                jetcan_ids.insert(item.item_id);
                continue;
            }
            if group_id == GROUP_MOBILE_WARP_DISRUPTOR {
                if let Some(start_u) = snap
                    .sp6_lifecycle
                    .space_object_meta
                    .get(&item.item_id)
                    .and_then(|m| m.anchor_start_unix.or(m.created_unix))
                {
                    let decay_secs =
                        crate::sp6_lifecycle::sde_mobile_warp_disruptor_decay_secs(&ctx.sde, item.type_id);
                    if now_unix >= start_u.saturating_add(decay_secs) {
                        expired_dep_ids.insert(item.item_id);
                        warp_bubble_ids.insert(item.item_id);
                    }
                }
            }
        }
        // Also include persisted container-lifetime wrecks/jetcans and any ballpark-only wreck/jetcan balls.
        for entry in snap.combat_crimewatch_state.container_lifetimes.values() {
            if entry.solar_system_id != sys_id
                || expired_dep_ids.contains(&entry.item_id)
                || protected_pve.contains(snap, entry.item_id)
            {
                continue;
            }
            let group_id = ctx
                .sde
                .types
                .get(&entry.type_id)
                .map(|t| t.group_id)
                .unwrap_or(0);
            if entry.type_id == 23 || group_id == GROUP_CARGO_CONTAINER {
                jetcan_ids.insert(entry.item_id);
            } else if group_id == GROUP_WRECK
                || (!is_deployable_group(group_id)
                    && !ctx
                        .sde
                        .types
                        .get(&entry.type_id)
                        .is_some_and(|t| t.effect_ids.contains(&649) && t.capacity > 0.0))
            {
                wreck_ids.insert(entry.item_id);
            }
        }
        for (bid, is_wreck) in ball_candidates {
            if expired_dep_ids.contains(&bid) || protected_pve.contains(snap, bid) {
                continue;
            }
            if is_wreck {
                wreck_ids.insert(bid);
            } else {
                jetcan_ids.insert(bid);
            }
        }
    });

    if let Some(ref sys_handle) = sys_handle_opt {
        for &bid in &warp_bubble_ids {
            let _ = sys_handle.remove_warp_bubble(bid).await;
        }
    }

    let mut all_purged: Vec<i64> = wreck_ids
        .iter()
        .chain(jetcan_ids.iter())
        .chain(expired_dep_ids.iter())
        .copied()
        .collect::<BTreeSet<i64>>()
        .into_iter()
        .collect();
    all_purged.sort_unstable();

    if !all_purged.is_empty() {
        let _ = crate::domain::combat_ops::despawn_entities_in_ballpark(
            ctx,
            sys_handle_opt.as_ref(),
            &all_purged,
            true,
            false,
            None,
        )
        .await;
        if !expired_dep_ids.is_empty() {
            ctx.db.with_mut_snapshot(|snap| {
                write_deployable_state_snap(snap, |dep_state| {
                    for &did in &expired_dep_ids {
                        dep_state.deployables.remove(&did);
                        dep_state.damaged_items.remove(&did);
                        dep_state.observatory_pings_done.remove(&did);
                        dep_state.cloak_activated_unix.remove(&did);
                        dep_state.siphon_last_cycle_unix.remove(&did);
                    }
                    dep_state
                        .mmju_spools
                        .retain(|_, spool| !expired_dep_ids.contains(&spool.unit_id));
                });
            });
        }
    }

    let wrecks_purged = wreck_ids.len() as i64;
    let jetcans_purged = jetcan_ids.len() as i64;
    let expired_deployables_purged = expired_dep_ids.len() as i64;
    let total_purged = all_purged.len() as i64;

    Ok(PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
        ("wrecksPurged", PyRep::Integer(wrecks_purged)),
        ("jetcansPurged", PyRep::Integer(jetcans_purged)),
        (
            "expiredDeployablesPurged",
            PyRep::Integer(expired_deployables_purged),
        ),
        ("totalPurged", PyRep::Integer(total_purged)),
        (
            "purgedItemIDs",
            PyRep::List(all_purged.into_iter().map(PyRep::Integer).collect()),
        ),
    ]))
}

fn opt_i64_rep(v: Option<i64>) -> PyRep {
    v.map(PyRep::Integer).unwrap_or(PyRep::None)
}

fn opt_u32_rep(v: Option<u32>) -> PyRep {
    v.map(|x| PyRep::Integer(i64::from(x))).unwrap_or(PyRep::None)
}

fn ledger_entry_to_pyrep(e: &crate::flight_recorder::OutboundLedgerEntry) -> PyRep {
    PyRep::keyval([
        ("timestampMillis", PyRep::Integer(e.timestamp_millis as i64)),
        ("disposition", PyRep::String(e.disposition.to_string())),
        ("packetKind", PyRep::String(e.packet_kind.clone())),
        ("byteSize", PyRep::Integer(e.byte_size as i64)),
        (
            "stamp",
            e.stamp.map(|s| PyRep::Integer(i64::from(s))).unwrap_or(PyRep::None),
        ),
        ("reason", PyRep::String(e.reason.clone())),
        (
            "elapsedMicros",
            e.elapsed_since_request_micros
                .map(|us| PyRep::Integer(us as i64))
                .unwrap_or(PyRep::None),
        ),
        ("bootstrap", PyRep::Bool(e.bootstrap)),
    ])
}

fn destiny_stamp_to_pyrep(s: &crate::flight_recorder::DestinyStampRecord) -> PyRep {
    PyRep::keyval([
        ("timestampMillis", PyRep::Integer(s.timestamp_millis as i64)),
        ("sessionID", PyRep::Integer(s.session_id as i64)),
        ("stamp", PyRep::Integer(i64::from(s.stamp))),
        ("action", PyRep::String(s.action.clone())),
        ("entityID", s.entity_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        (
            "clientCurrentTick",
            s.client_current_tick
                .map(|t| PyRep::Integer(t as i64))
                .unwrap_or(PyRep::None),
        ),
    ])
}

fn handle_session_dump(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
) -> PyRep {
    let sid = session.session_id;
    let now_unix = ctx.now_unix();

    let session_dict = PyRep::keyval([
        ("sessionID", PyRep::Integer(sid as i64)),
        (
            "userid",
            session
                .user_id
                .map(|u| PyRep::Integer(u as i64))
                .unwrap_or(PyRep::None),
        ),
        ("charid", opt_i64_rep(session.character_id)),
        ("corpid", opt_i64_rep(session.corporation_id)),
        ("allianceid", opt_i64_rep(session.alliance_id)),
        ("stationid", opt_i64_rep(session.station_id)),
        ("structureid", opt_i64_rep(session.structure_id)),
        ("solarsystemid", opt_u32_rep(session.solar_system_id)),
        ("solarsystemid2", opt_u32_rep(session.solar_system_id)),
        ("constellationid", opt_u32_rep(session.constellation_id)),
        ("regionid", opt_u32_rep(session.region_id)),
        ("shipid", opt_i64_rep(session.ship_id)),
        ("raceid", opt_u32_rep(session.race_id)),
        ("corprole", PyRep::Integer(session.corp_role as i64)),
        (
            "corpAccountKey",
            PyRep::Integer(i64::from(session.corp_account_key)),
        ),
        ("fleetid", opt_i64_rep(session.fleet_id)),
        ("warfactionid", opt_i64_rep(session.war_faction_id)),
        ("role", PyRep::Integer(session.role as i64)),
        ("languageID", PyRep::String(session.language_id.clone())),
        ("address", PyRep::String(session.address.clone())),
        ("userType", PyRep::Integer(session.user_type)),
        ("maxSessionTime", opt_i64_rep(session.max_session_time)),
    ]);

    let wire_snap = ctx.flight_recorder.get_wire_state(sid);
    let active_sys = wire_snap
        .as_ref()
        .and_then(|w| w.solar_system_id)
        .or(session.solar_system_id);
    let in_space = wire_snap.as_ref().map(|w| w.in_space).unwrap_or_else(|| {
        session.station_id.is_none()
            && session.structure_id.is_none()
            && session.solar_system_id.is_some()
    });
    let (is_observer_registered, grid_ball_count, current_tick) =
        if let (true, Some(sys_id)) = (in_space, active_sys) {
            if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
                let view = sys_handle.view();
                let obs_ship = session.ship_id.unwrap_or(0);
                let registered = obs_ship > 0
                    && view
                        .registered_observers
                        .as_ref()
                        .is_some_and(|set| set.contains(&obs_ship));
                let mut visible: HashSet<i64> = view.static_ball_ids.iter().copied().collect();
                if let Some(gid) = (obs_ship > 0).then(|| view.ball_grid_ids.get(&obs_ship)).flatten() {
                    if let Some(bubble) = view.grids.get(gid) {
                        visible.extend(bubble.members.iter().copied());
                    }
                }
                (registered, visible.len(), view.current_tick)
            } else {
                (false, 0, 0)
            }
        } else {
            (false, 0, 0)
        };

    let materialized = wire_snap
        .as_ref()
        .map(|w| w.materialized)
        .unwrap_or(is_observer_registered);
    let materialized_set_size = wire_snap
        .as_ref()
        .map(|w| w.materialized_set_size)
        .unwrap_or_else(|| if materialized { grid_ball_count } else { 0 });

    let timer_opt = crate::services::space_destiny::get_session_change_timer(ctx, cid)
        .filter(|t| now_unix < t.expires_unix);
    let pending_session_change_rep = match &timer_opt {
        Some(t) => PyRep::keyval([
            ("active", PyRep::Bool(true)),
            ("expiresUnix", PyRep::Integer(t.expires_unix as i64)),
            (
                "remainingSeconds",
                PyRep::Integer(t.expires_unix.saturating_sub(now_unix) as i64),
            ),
            ("systemID", PyRep::Integer(i64::from(t.system_id))),
            ("startedTick", PyRep::Integer(t.started_tick as i64)),
            ("reason", PyRep::String(t.reason.clone())),
        ]),
        None => PyRep::None,
    };

    let wire_state_rep = PyRep::keyval([
        ("hasWireSession", PyRep::Bool(wire_snap.is_some())),
        ("materialized", PyRep::Bool(materialized)),
        (
            "materializedSetSize",
            PyRep::Integer(materialized_set_size as i64),
        ),
        ("gridBallCount", PyRep::Integer(grid_ball_count as i64)),
        (
            "observerRegistered",
            PyRep::Bool(is_observer_registered),
        ),
        ("inSpace", PyRep::Bool(in_space)),
        (
            "destinyState",
            PyRep::String(
                wire_snap
                    .as_ref()
                    .map(|w| w.destiny_state.clone())
                    .unwrap_or_else(|| "Unwired".to_string()),
            ),
        ),
        (
            "epoch",
            PyRep::Integer(wire_snap.as_ref().map(|w| w.epoch as i64).unwrap_or(0)),
        ),
        (
            "setStateStamp",
            wire_snap
                .as_ref()
                .and_then(|w| w.set_state_stamp)
                .map(|s| PyRep::Integer(i64::from(s)))
                .unwrap_or(PyRep::None),
        ),
        (
            "lastStamp",
            wire_snap
                .as_ref()
                .and_then(|w| w.last_stamp)
                .map(|s| PyRep::Integer(i64::from(s)))
                .unwrap_or(PyRep::None),
        ),
        (
            "lastClientTick",
            wire_snap
                .as_ref()
                .and_then(|w| w.last_client_tick)
                .map(|t| PyRep::Integer(t as i64))
                .unwrap_or(PyRep::None),
        ),
        ("currentSystemTick", PyRep::Integer(current_tick as i64)),
        ("pendingSessionChange", pending_session_change_rep.clone()),
    ]);

    let ledger = ctx
        .flight_recorder
        .get_outbound_ledger(sid, DEFAULT_SESSION_LEDGER_LIMIT);
    let stamps = ctx
        .flight_recorder
        .get_destiny_stamps(sid, DEFAULT_SESSION_LEDGER_LIMIT);
    let rpc_hist = ctx
        .flight_recorder
        .get_history_relative_to_now(sid, DEFAULT_SESSION_LEDGER_LIMIT);

    let ledger_reps: Vec<PyRep> = ledger.iter().map(ledger_entry_to_pyrep).collect();
    let stamp_reps: Vec<PyRep> = stamps.iter().map(destiny_stamp_to_pyrep).collect();
    let rpc_reps: Vec<PyRep> = rpc_hist
        .iter()
        .map(|h| {
            PyRep::keyval([
                ("timestampMillis", PyRep::Integer(h.timestamp_millis as i64)),
                ("offsetMs", PyRep::Integer(h.offset_ms)),
                ("service", PyRep::String(h.service.clone())),
                ("method", PyRep::String(h.method.clone())),
                ("boundID", h.bound_id.map(|b| PyRep::Integer(b as i64)).unwrap_or(PyRep::None)),
                ("durationMicros", PyRep::Integer(h.duration_micros as i64)),
                ("status", PyRep::String(h.status.clone())),
            ])
        })
        .collect();

    PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("characterID", PyRep::Integer(cid)),
        ("sessionID", PyRep::Integer(sid as i64)),
        ("sessionDict", session_dict),
        ("wireState", wire_state_rep),
        ("materialized", PyRep::Bool(materialized)),
        (
            "hasPendingSessionChange",
            PyRep::Bool(timer_opt.is_some()),
        ),
        ("pendingSessionChange", pending_session_change_rep),
        ("ledgerCount", PyRep::Integer(ledger_reps.len() as i64)),
        ("destinyStampCount", PyRep::Integer(stamp_reps.len() as i64)),
        ("rpcHistoryCount", PyRep::Integer(rpc_reps.len() as i64)),
        ("entries", PyRep::List(ledger_reps)),
        ("destinyStamps", PyRep::List(stamp_reps)),
        ("rpcHistory", PyRep::List(rpc_reps)),
    ])
}

pub(crate) fn handle_session_cmd(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
) -> Result<PyRep, BridgeRpcError> {
    let parts: Vec<&str> = cmd.split_whitespace().collect();
    if parts.len() == 1 {
        return Ok(handle_session_dump(ctx, session, cid, cmd));
    }
    if parts.get(1).copied() != Some("ledger") {
        return Err(err(
            "InvalidArguments",
            "Usage: /session OR /session ledger <characterID|characterName|me> [limit]",
        ));
    }
    let Some(target_arg) = parts.get(2).copied() else {
        return Err(err(
            "InvalidArguments",
            "Usage: /session ledger <characterID|characterName|me> [limit]",
        ));
    };
    let limit = match parts.get(3) {
        Some(raw) => match raw.parse::<usize>() {
            Ok(n) if n > 0 => n.min(crate::flight_recorder::MAX_OUTBOUND_LEDGER_PER_SESSION),
            _ => {
                return Err(err(
                    "InvalidArguments",
                    format!("Invalid ledger limit '{raw}'; expected positive integer"),
                ));
            }
        },
        None => DEFAULT_SESSION_LEDGER_LIMIT,
    };

    let resolved: Option<(i64, u64, String)> = if target_arg.eq_ignore_ascii_case("me") {
        ctx.db
            .with_snapshot(|snap| {
                snap.characters
                    .get(&cid)
                    .map(|c| (c.character_id, c.user_id, c.name.clone()))
            })
            .or_else(|| Some((cid, session.user_id.unwrap_or(0), format!("char:{cid}"))))
    } else if let Ok(target_cid) = target_arg.parse::<i64>() {
        ctx.db.with_snapshot(|snap| {
            snap.characters
                .get(&target_cid)
                .map(|c| (c.character_id, c.user_id, c.name.clone()))
        })
    } else {
        ctx.db.with_snapshot(|snap| {
            snap.characters
                .values()
                .find(|c| c.name.eq_ignore_ascii_case(target_arg))
                .map(|c| (c.character_id, c.user_id, c.name.clone()))
        })
    };

    let Some((target_cid, target_uid, target_name)) = resolved else {
        return Err(err(
            "CharacterNotFound",
            format!("Character '{target_arg}' not found"),
        ));
    };

    let target_sid = if target_cid == cid {
        Some(session.session_id)
    } else {
        ctx.db
            .get_online_session(target_uid)
            .filter(|os| os.character_id.is_none() || os.character_id == Some(target_cid))
            .map(|os| os.session_id)
    };
    let Some(target_sid) = target_sid else {
        return Err(err(
            "SessionNotFound",
            format!("Character {target_cid} ({target_name}) has no active session"),
        ));
    };

    let ledger = ctx.flight_recorder.get_outbound_ledger(target_sid, limit);
    let stamps = ctx.flight_recorder.get_destiny_stamps(target_sid, limit);
    let seq_counters = ctx.flight_recorder.session_sequencer_counters(target_sid);
    let inv_violations = ctx
        .flight_recorder
        .get_session_invariant_violations(target_sid, limit);
    let prevented_jolts = ctx
        .flight_recorder
        .get_session_prevented_jolts(target_sid, limit);

    let sorted_counts = |map: &HashMap<String, u64>| -> PyRep {
        let mut pairs: Vec<(&String, &u64)> = map.iter().collect();
        pairs.sort_by(|(a, _), (b, _)| a.cmp(b));
        PyRep::Dict(
            pairs
                .into_iter()
                .map(|(k, &v)| (PyRep::String(k.clone()), PyRep::Integer(v as i64)))
                .collect(),
        )
    };

    let entry_reps: Vec<PyRep> = ledger.iter().map(ledger_entry_to_pyrep).collect();
    let stamp_reps: Vec<PyRep> = stamps.iter().map(destiny_stamp_to_pyrep).collect();
    let violation_reps: Vec<PyRep> = inv_violations
        .iter()
        .map(|v| {
            PyRep::keyval([
                ("timestampMillis", PyRep::Integer(v.timestamp_millis as i64)),
                ("epoch", PyRep::Integer(i64::from(v.epoch))),
                ("stamp", PyRep::Integer(i64::from(v.stamp))),
                ("invariant", PyRep::String(v.invariant.clone())),
                ("detail", PyRep::String(v.detail.clone())),
            ])
        })
        .collect();
    let jolt_reps: Vec<PyRep> = prevented_jolts
        .iter()
        .map(|j| {
            PyRep::keyval([
                ("timestampMillis", PyRep::Integer(j.timestamp_millis as i64)),
                ("epoch", PyRep::Integer(i64::from(j.epoch))),
                ("batchStamp", PyRep::Integer(i64::from(j.batch_stamp))),
                ("trustedStamp", PyRep::Integer(i64::from(j.trusted_stamp))),
                ("reason", PyRep::String(j.reason.clone())),
            ])
        })
        .collect();

    Ok(PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("characterID", PyRep::Integer(target_cid)),
        ("characterName", PyRep::String(target_name)),
        ("sessionID", PyRep::Integer(target_sid as i64)),
        ("count", PyRep::Integer(entry_reps.len() as i64)),
        ("entries", PyRep::List(entry_reps)),
        ("destinyStamps", PyRep::List(stamp_reps)),
        (
            "droppedDependentNotifications",
            PyRep::Integer(seq_counters.dropped_dependent_notifications as i64),
        ),
        (
            "droppedDependentByName",
            sorted_counts(&seq_counters.dropped_dependent_by_name),
        ),
        (
            "invariantViolations",
            PyRep::Integer(seq_counters.invariant_violations as i64),
        ),
        (
            "invariantViolationsByName",
            sorted_counts(&seq_counters.invariant_violations_by_name),
        ),
        (
            "preventedJolts",
            PyRep::Integer(seq_counters.prevented_jolts as i64),
        ),
        ("invariantViolationEntries", PyRep::List(violation_reps)),
        ("preventedJoltEntries", PyRep::List(jolt_reps)),
    ]))
}

fn handle_backintime_parsed(
    ctx: &ServerContext,
    cid: i64,
    cmd: &str,
    _parsed: crate::router::slash_registry::BackInTimeSlashArgs,
) -> Result<PyRep, BridgeRpcError> {
    let outcome = crate::domain::skills::reset_character_skills_to_race_starter(ctx, cid)
        .map_err(crate::services::domain_err_to_rpc)?;

    Ok(PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("characterID", PyRep::Integer(outcome.char_id)),
        ("raceID", PyRep::Integer(i64::from(outcome.race_id))),
        (
            "starterSkillCount",
            PyRep::Integer(outcome.starter_skill_count as i64),
        ),
        (
            "removedSkillCount",
            PyRep::Integer(outcome.removed_skill_count as i64),
        ),
        ("totalSkillPoints", PyRep::Real(outcome.total_skill_points)),
        ("freeSkillPoints", PyRep::Real(outcome.free_skill_points)),
        ("queueLength", PyRep::Integer(0)),
    ]))
}

pub(crate) fn derive_sde_wreck_loot(
    sde: &eve_sde::SdeRegistry,
    source_type_id: u32,
    wreck_type_id: u32,
    seed: u64,
) -> Vec<(u32, i32)> {
    let rng = MechanicRng::seeded(seed.max(1));
    let mut loot: Vec<(u32, i32)> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();

    // 1. SDE salvage material yield for this wreck race/difficulty.
    for (mat_tid, qty) in sde.salvage_materials_for_wreck(wreck_type_id, true) {
        if qty > 0 && seen.insert(mat_tid) {
            loot.push((mat_tid, qty));
        }
    }

    // 2. SDE type_materials slice derived deterministically from the destroyed hull's BOM.
    if let Some(mats) = sde.type_materials.get(&source_type_id) {
        for m in mats {
            if m.quantity == 0 || !seen.insert(m.material_type_id) {
                continue;
            }
            let frac = 0.05 + rng.try_unit_f64().unwrap_or(0.5) * 0.20;
            let drop_qty = (((m.quantity as f64) * frac).round() as i32).max(1);
            loot.push((m.material_type_id, drop_qty));
            if loot.len() >= 6 {
                break;
            }
        }
    }

    // 3. Minimal-SDE safety net only when stripped unit-test SDE has empty salvage/material tables.
    if loot.is_empty() {
        for fallback_tid in [25_595_u32, 34_u32] {
            if sde.types.contains_key(&fallback_tid) {
                loot.push((fallback_tid, 1));
                break;
            }
        }
    }
    loot
}

pub(crate) async fn handle_spawnwreck_parsed(
    ctx: &ServerContext,
    session: &SessionState,
    cid: i64,
    cmd: &str,
    source_type_id: u32,
    count: usize,
) -> Result<PyRep, BridgeRpcError> {
    if !ctx.sde.types.contains_key(&source_type_id) {
        return Err(err(
            "TypeNotFound",
            format!("Type ID {source_type_id} not found in SDE"),
        ));
    }

    let (sys_id, ship_id) = resolve_gm_soak_space_ship(ctx, session, cid, "/spawnwreck")?;
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(err(
            "ShipNotFound",
            format!("Active ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };
    let Some((_, ship_ball)) = sys_handle
        .get_ball_snapshot(ship_id)
        .await
        .ok()
        .flatten()
    else {
        return Err(err(
            "ShipNotFound",
            format!("Active ship {ship_id} is not present in solar system {sys_id}"),
        ));
    };

    let wreck_type_id = ctx
        .sde
        .resolve_wreck_type_id(source_type_id, None)
        .unwrap_or(DEFAULT_WRECK_TYPE_ID);
    let now_unix = ctx.now_unix();
    let base_seed = splitmix64(
        u64::from(source_type_id)
            ^ (cid as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ u64::from(sys_id),
    );
    let origin = ship_ball.position;
    let wreck_sde = ctx.sde.types.get(&wreck_type_id);
    let source_name = ctx
        .sde
        .types
        .get(&source_type_id)
        .map(|t| t.name.clone())
        .unwrap_or_else(|| format!("Type {source_type_id}"));
    let wreck_name = wreck_sde
        .map(|t| t.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| format!("{source_name} Wreck"));

    let mut wreck_ids: Vec<i64> = Vec::with_capacity(count);
    let mut total_loot_items = 0_usize;
    let mut sample_loot_reps: Vec<PyRep> = Vec::new();

    for idx in 0..count {
        let pos = origin + DVec3::new(1_800.0 + (idx as f64) * 350.0, 0.0, 0.0);
        let loot_entries: Vec<(u32, i32, bool)> = derive_sde_wreck_loot(
            &ctx.sde,
            source_type_id,
            wreck_type_id,
            splitmix64(base_seed ^ (idx as u64)),
        )
        .into_iter()
        .map(|(tid, qty)| (tid, qty, false))
        .collect();

        let spawned = match crate::domain::combat_ops::spawn_wreck_with_loot_in_ballpark(
            ctx,
            &sys_handle,
            crate::domain::combat_ops::SpawnWreckWithLootRequest {
                solar_system_id: sys_id,
                owner_char_id: cid,
                pos,
                now_unix,
                wreck_type_id,
                loot_entries,
                name_override: Some(wreck_name.clone()),
            },
        )
        .await
        {
            Ok(out) => out,
            Err(domain_err) => {
                if !wreck_ids.is_empty() {
                    let _ = crate::domain::combat_ops::despawn_entities_in_ballpark(
                        ctx,
                        Some(&sys_handle),
                        &wreck_ids,
                        true,
                        false,
                        None,
                    )
                    .await;
                }
                return Err(crate::services::domain_err_to_rpc(domain_err));
            }
        };

        let wid = spawned.wreck_id;
        for item in spawned.loot_items {
            total_loot_items += 1;
            if sample_loot_reps.len() < 32 {
                sample_loot_reps.push(PyRep::keyval([
                    ("wreckID", PyRep::Integer(wid)),
                    ("itemID", PyRep::Integer(item.item_id)),
                    ("typeID", PyRep::Integer(i64::from(item.type_id))),
                    ("quantity", PyRep::Integer(i64::from(item.quantity))),
                ]));
            }
        }
        crate::services::combat_crimewatch::combat_wrecks_killmails::register_container_lifetime(
            ctx,
            wid,
            sys_id,
            wreck_type_id,
            cid,
            now_unix,
            false,
        );
        wreck_ids.push(wid);
    }

    let first_wid = wreck_ids.first().copied().unwrap_or(0);
    Ok(PyRep::keyval([
        ("command", PyRep::String(cmd.to_string())),
        ("sourceTypeID", PyRep::Integer(i64::from(source_type_id))),
        ("wreckTypeID", PyRep::Integer(i64::from(wreck_type_id))),
        ("count", PyRep::Integer(wreck_ids.len() as i64)),
        ("wreckID", PyRep::Integer(first_wid)),
        (
            "wreckIDs",
            PyRep::List(wreck_ids.into_iter().map(PyRep::Integer).collect()),
        ),
        ("lootItemCount", PyRep::Integer(total_loot_items as i64)),
        ("lootItems", PyRep::List(sample_loot_reps)),
        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
    ]))
}

/// Registry dispatch target for `/soak` (`#1193`).
pub(crate) fn dispatch_soak_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        let (_, cid) = ServerContext::require_character(session)?;
        let parsed = crate::router::slash_registry::parse_soak_slash_args(inv.rest)?;
        handle_soak_parsed(ctx, session, cid, inv.raw, parsed).await
    })
}

/// Registry dispatch target for `/deadwarp` (`#1193`).
pub(crate) fn dispatch_deadwarp_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        let (_, cid) = ServerContext::require_character(session)?;
        let parsed = crate::router::slash_registry::parse_deadwarp_slash_args(inv.rest)?;
        handle_deadwarp_parsed(ctx, session, cid, inv.raw, parsed).await
    })
}

/// Registry dispatch target for `/sysjunkclear` (`#1193`).
pub(crate) fn dispatch_sysjunkclear_slash<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    inv: &'a SlashInvocation<'a>,
) -> SlashBoxFuture<'a> {
    Box::pin(async move {
        let (_, cid) = ServerContext::require_character(session)?;
        let parsed = crate::router::slash_registry::parse_sysjunkclear_slash_args(inv.rest)?;
        handle_sysjunkclear_parsed(ctx, session, cid, inv.raw, parsed).await
    })
}

/// Registry dispatch target for `/backintime` (`#1193`).
pub(crate) fn dispatch_backintime_slash(
    ctx: &ServerContext,
    session: &SessionState,
    inv: &SlashInvocation<'_>,
) -> Result<PyRep, BridgeRpcError> {
    let (_, cid) = ServerContext::require_character(session)?;
    let parsed = crate::router::slash_registry::parse_backintime_slash_args(inv.rest)?;
    handle_backintime_parsed(ctx, cid, inv.raw, parsed)
}

fn step_deadwarps_for_system(ctx: &ServerContext, solar_system_id: u32) {
    step_deadwarps_for_system_with_hook(ctx, solar_system_id, || {});
}

fn step_deadwarps_for_system_with_hook(
    ctx: &ServerContext,
    solar_system_id: u32,
    before_write_hook: impl FnOnce(),
) {
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    let (entries, ball_snaps) = {
        let view = sys_handle.view();
        if view.gm_deadwarps.is_empty() {
            return;
        }
        let entries: Vec<GmDeadwarpState> = view.gm_deadwarps.values().cloned().collect();
        let ball_snaps: HashMap<i64, (DVec3, bool)> = entries
            .iter()
            .filter_map(|st| {
                view.ball(st.ship_id)
                    .map(|b| (st.ship_id, (b.position, matches!(b.mode, MovementMode::Warp { .. }))))
            })
            .collect();
        (entries, ball_snaps)
    };
    before_write_hook();

    let now_unix = ctx.now_unix();
    let mut to_remove: Vec<(i64, u64, DeadwarpPhase, Option<[f64; 3]>)> = Vec::new();
    let mut to_delay: Vec<(i64, u64, u64)> = Vec::new();
    let mut launch_returns: Vec<(i64, u64, i64, DVec3, DVec3, f64)> = Vec::new();

    for st in entries {
        let Some(&(pos, in_warp)) = ball_snaps.get(&st.ship_id) else {
            to_remove.push((st.ship_id, st.deadwarp_id, st.phase, None));
            continue;
        };
        let origin = DVec3::from_array(st.origin_pos);
        let anchor = DVec3::from_array(st.anchor_pos);

        match st.phase {
            DeadwarpPhase::Outbound => {
                if !in_warp {
                    if pos.distance(anchor) <= DEADWARP_ARRIVAL_TOLERANCE_M {
                        to_delay.push((st.ship_id, st.deadwarp_id, now_unix));
                    } else {
                        to_remove.push((st.ship_id, st.deadwarp_id, st.phase, None));
                    }
                }
            }
            DeadwarpPhase::AtAnchorDelay => {
                launch_returns.push((
                    st.ship_id,
                    st.deadwarp_id,
                    st.char_id,
                    pos,
                    origin,
                    st.warp_speed_au_s,
                ));
            }
            DeadwarpPhase::Returning => {
                if !in_warp {
                    to_remove.push((st.ship_id, st.deadwarp_id, st.phase, Some(pos.to_array())));
                }
            }
        }
    }

    if to_remove.is_empty() && to_delay.is_empty() && launch_returns.is_empty() {
        return;
    }

    match sys_handle.step_deadwarps_sync(crate::system_actor::StepDeadwarpsActorInput {
        to_delay,
        launch_returns,
        to_remove,
    }) {
        Ok(out) => {
            if !out.committed_arrivals.is_empty() {
                ctx.db.with_mut_snapshot(|snap| {
                    for (ship_id, pos) in out.committed_arrivals {
                        snap.item_positions.insert(ship_id, pos);
                    }
                });
            }
        }
        Err(err) => {
            tracing::warn!(
                solar_system_id,
                %err,
                "step_deadwarps_sync failed; keeping deadwarp state until actor responds"
            );
        }
    }
}

fn step_logi_soak_for_system(ctx: &ServerContext, solar_system_id: u32) {
    step_logi_soak_for_system_with_hook(ctx, solar_system_id, || {});
}

fn step_logi_soak_for_system_with_hook(
    ctx: &ServerContext,
    solar_system_id: u32,
    before_write_hook: impl FnOnce(),
) {
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    let (soak, bp_tick, target_pos_opt, target_in_warp, live_npcs) = {
        let view = sys_handle.view();
        let Some(soak) = (*view.gm_logi_soak).clone() else {
            return;
        };
        let target_info = view
            .ball(soak.target_ship_id)
            .map(|b| (b.position, matches!(b.mode, MovementMode::Warp { .. })));
        let live: Vec<(i64, u32, DVec3)> = soak
            .npc_ids
            .iter()
            .filter_map(|&nid| view.ball(nid).map(|b| (nid, b.type_id, b.position)))
            .collect();
        (
            soak,
            view.current_tick,
            target_info.map(|(p, _)| p),
            target_info.is_some_and(|(_, w)| w),
            live,
        )
    };
    before_write_hook();

    let now_unix = ctx.now_unix();
    let live_ids: Vec<i64> = live_npcs.iter().map(|&(nid, _, _)| nid).collect();
    if live_ids.is_empty() {
        if let Some(prev) = sys_handle.take_gm_logi_soak_sync(Some(soak.soak_id)) {
            remove_soak_dbuffs_and_notify(
                ctx,
                solar_system_id,
                prev.target_char_id,
                prev.target_ship_id,
            );
        }
        return;
    }

    let Some(target_pos) = target_pos_opt else {
        if live_ids.len() != soak.npc_ids.len() {
            let _ = sys_handle.update_gm_logi_soak_npc_ids_sync(soak.soak_id, live_ids);
        }
        return;
    };

    if target_in_warp {
        return;
    }

    let due = soak.cycle_count == 0
        || bp_tick >= soak.last_cycle_tick.saturating_add(soak.cycle_interval_ticks);
    if !due {
        if live_ids.len() != soak.npc_ids.len() {
            let _ = sys_handle.update_gm_logi_soak_npc_ids_sync(soak.soak_id, live_ids);
        }
        return;
    }

    let eligible_npcs: Vec<i64> = live_npcs
        .iter()
        .filter(|(_, _, pos)| pos.distance(target_pos) <= SOAK_LOGI_REP_RANGE_M)
        .map(|&(nid, _, _)| nid)
        .collect();
    if eligible_npcs.is_empty() {
        return;
    }

    let shield_total = SOAK_LOGI_SHIELD_REP_PER_CYCLE * (eligible_npcs.len() as f64);
    let armor_total = SOAK_LOGI_ARMOR_REP_PER_CYCLE * (eligible_npcs.len() as f64);
    let dbuff_expires_unix = now_unix.saturating_add(SOAK_LOGI_DBUFF_TTL_SECS);
    let dbuff_expires_ft = unix_to_filetime(dbuff_expires_unix);
    let wire_dbuffs: Vec<(i64, f64, i64)> = SOAK_LOGI_COMMAND_BURST_DBUFFS
        .iter()
        .map(|&(id, val)| (i64::from(id), val, dbuff_expires_ft))
        .collect();

    let mod_type_ids = logi_soak_fx_module_type_ids(&ctx.sde);
    let fx_duration_ms = (soak.cycle_interval_ticks as f64) * 1_000.0;
    let fx_parity = (soak.cycle_count % 2) as u8;
    let target_char_id = soak.target_char_id;
    let target_ship_id = soak.target_ship_id;
    match sys_handle.step_logi_soak_cycle_sync(crate::system_actor::LogiSoakCycleActorInput {
        expected_soak_id: soak.soak_id,
        eligible_npcs,
        live_ids,
        target_ship_id,
        orbit_range_m: SOAK_LOGI_ORBIT_RANGE_M,
        shield_total,
        armor_total,
        mod_type_ids,
        fx_duration_ms,
        fx_parity,
        wire_dbuffs,
        cycle_tick: bp_tick,
        cycle_unix: now_unix,
    }) {
        Ok(Some(_)) => {}
        Ok(None) => return,
        Err(err) => {
            tracing::warn!(
                solar_system_id,
                ship_id = target_ship_id,
                %err,
                "step_logi_soak_cycle_sync failed"
            );
            return;
        }
    }

    ctx.scanners_superweapons.with_ship_dbuffs_mut(|dbuffs| {
        let list = dbuffs.entry(target_ship_id).or_default();
        list.retain(|e| {
            e.source_module_id != GM_LOGI_SOAK_DBUFF_SOURCE_ID && e.expires_at_unix > now_unix
        });
        for &(dbuff_id, val) in &SOAK_LOGI_COMMAND_BURST_DBUFFS {
            list.push(ActiveDbuffEntry {
                dbuff_id,
                value: val,
                expires_at_unix: dbuff_expires_unix,
                source_module_id: GM_LOGI_SOAK_DBUFF_SOURCE_ID,
            });
        }
    });

    ctx.invalidate_ship_fitting(target_ship_id);
    ctx.push_fit_projection(target_char_id, target_ship_id);
    ctx.emit_typed(
        NotificationTarget::Character(target_char_id),
        crate::router::notify_registry::OnDbuffUpdated {
            ship_id: target_ship_id,
        },
    );
}

/// Steps active `/soak logi` and `/deadwarp` automation for `solar_system_id` once per simulation tick (`#1088`).
pub fn step_gm_soak_and_deadwarp_for_system(ctx: &ServerContext, solar_system_id: u32) {
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    let view = sys_handle.view();
    if view.gm_logi_soak.is_none() && view.gm_deadwarps.is_empty() {
        return;
    }
    if !view.gm_deadwarps.is_empty() {
        step_deadwarps_for_system(ctx, solar_system_id);
    }
    if view.gm_logi_soak.is_some() {
        step_logi_soak_for_system(ctx, solar_system_id);
    }
}

#[cfg(test)]
#[path = "gm_soak_commands_tests.rs"]
mod gm_soak_commands_tests;
