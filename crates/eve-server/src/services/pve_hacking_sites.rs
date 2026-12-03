//! `pve_hacking_sites` — Data Sites, Relic Sites, Node-Grid Hacking Minigame (`hackingMgr`),
//! Loot Spew Mini-Containers, Ghost Site Hidden Timer & Detonation, and Sleeper Cache Rift Puzzles.
//!
// parity: feat:pve.data-sites, feat:pve.relic-sites, feat:pve.hacking-minigame
// parity: feat:pve.loot-spew, feat:pve.ghost-sites, feat:pve.sleeper-caches

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::pve_exploration::{
    next_pve_seq, now_sec, pve_custom_info_err, PveRpcErrorCode, read_pve_exploration_reg,
    try_with_pve_exploration_reg, try_with_pve_exploration_reg_snap, with_pve_exploration_reg,
    HackingGameSession, HackingGameStatus, HackingNodeKind, HackingTargetKind, HackingTileState,
    HackingUtilityKind, PveExplorationRegistry, SpewedLootCan,
};
#[cfg(test)]
use crate::services::pve_exploration::ensure_system_pve_sites_seeded;
pub use crate::services::pve_hacking_board::{
    build_hacking_grid_procedural, build_hacking_grid_procedural_with_sde, detonate_ghost_site,
    detonate_ghost_site_with_can, hacking_tile_distance_indicator,
    handle_second_hack_failure_explosion, resolve_fitted_analyzer_virus_stats,
    resolve_hacking_turn_combat,
};
use eve_db::service_domains::HomefrontProgressRecord;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SolarSystemId;
use std::collections::HashMap;

type ItemId = i64;

/// Maximum failed/abandoned attempts per character before lockout on Upwell structure hacks.
const STRUCTURE_CHAR_LOCKOUT_FAILURES: u8 = 2;
/// Maximum failed/abandoned attempts per character before lockout on Homefront hacks (`PVE-186`).
/// Allows two retries (matching Suspicious Signal retry expectations) before locking out that
/// character while leaving fleetmates free to complete the array without softlocking the site.
const HOMEFRONT_CHAR_LOCKOUT_FAILURES: u8 = 3;

pub fn hacking_tile_axial_coords(tile_idx: u32) -> (i32, i32) {
    ((tile_idx % 6) as i32, (tile_idx / 6) as i32)
}

pub fn hacking_hex_distance(a: u32, b: u32) -> u32 {
    let (q1, r1) = hacking_tile_axial_coords(a);
    let (q2, r2) = hacking_tile_axial_coords(b);
    (((q1 - q2).abs() + (r1 - r2).abs() + (q1 + r1 - q2 - r2).abs()) / 2) as u32
}

pub fn are_hacking_tiles_adjacent(a: u32, b: u32) -> bool {
    hacking_hex_distance(a, b) == 1
}

pub fn is_blocking_defensive_tile(t: &HackingTileState) -> bool {
    t.coherence > 0 && matches!(t.kind, HackingNodeKind::Firewall | HackingNodeKind::Antivirus | HackingNodeKind::VirusSuppressor | HackingNodeKind::RestorationNode)
}

pub fn hacking_tile_distance_to_core(tile_idx: u32, tiles: &[HackingTileState]) -> u32 {
    let core_idx = tiles
        .iter()
        .find(|t| t.kind == HackingNodeKind::SystemCore)
        .map(|t| t.tile_index)
        .unwrap_or(15);
    if tile_idx == core_idx {
        return 0;
    }
    hacking_hex_distance(tile_idx, core_idx).max(1)
}

// parity: feat:exploration.hacking-node-network, feat:exploration.hacking-coherence-and-strength
pub fn build_hacking_grid(container_id: ItemId, is_relic: bool) -> Vec<HackingTileState> {
    build_hacking_grid_procedural(container_id, is_relic, 2, 0)
}

/// Generate scattered mini-containers around a successfully hacked Data or Relic container (`feat:pve.loot-spew`).
// parity: feat:pve.loot-spew, feat:pve.data-sites, feat:pve.relic-sites
pub fn spawn_loot_spew_for_container(
    ctx: &ServerContext,
    reg: &mut PveExplorationRegistry,
    solar_system_id: SolarSystemId,
    container_id: ItemId,
    is_relic: bool,
    center: [f64; 3],
) -> Vec<SpewedLootCan> {
    let loot_items = crate::services::pve_exploration_sites::generate_exploration_container_loot(
        &ctx.sde,
        solar_system_id,
        is_relic,
    );

    let now = now_sec(reg);
    let mut cans = Vec::with_capacity(loot_items.len());
    for (idx, (loot_tid, loot_qty, _)) in loot_items.into_iter().enumerate() {
        let can_id = 1_890_000_000 + next_pve_seq(reg);
        let can_pos = [
            center[0] + ((idx as f64) - 1.5) * 800.0,
            center[1] + ((idx % 2) as f64) * 600.0,
            center[2] + 250.0,
        ];
        let can = SpewedLootCan {
            can_item_id: can_id,
            parent_container_id: container_id,
            solar_system_id,
            position: can_pos,
            loot_type_id: loot_tid,
            loot_quantity: loot_qty,
            spawned_at_sec: now,
            despawn_at_sec: now + 60,
            scooped: false,
        };
        reg.spewed_cans.insert(can_id, can.clone());
        cans.push(can);
    }
    cans
}

enum DungeonHackingErr {
    AlreadyFinished,
    InProgress,
    TargetNotFound,
}

fn dungeon_hacking_err(kind: DungeonHackingErr) -> BridgeRpcError {
    match kind {
        DungeonHackingErr::AlreadyFinished => {
            pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished, "Container has already been hacked")
        }
        DungeonHackingErr::InProgress => pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyInProgress,
            "Another pilot is already hacking this target",
        ),
        DungeonHackingErr::TargetNotFound => {
            pve_custom_info_err(PveRpcErrorCode::TargetNotFound, "Target container not found")
        }
    }
}

pub(crate) fn next_hacking_rng_u64_from_opt(val: Option<u64>) -> Result<u64, BridgeRpcError> {
    val.ok_or_else(|| {
        pve_custom_info_err(PveRpcErrorCode::RngUnavailable,
            "Mechanic RNG unavailable while generating hacking state",
        )
    })
}

fn next_hacking_rng_u64(ctx: &ServerContext) -> Result<u64, BridgeRpcError> {
    next_hacking_rng_u64_from_opt(ctx.mechanic_rng.try_next_u64())
}

fn resolve_game_target_kind(
    reg: &PveExplorationRegistry,
    key: (i64, i64),
    game: &HackingGameSession,
) -> HackingTargetKind {
    reg.hacking_target_kinds
        .get(&key)
        .copied()
        .unwrap_or_else(|| HackingTargetKind::from_legacy_site_id(&game.site_id))
}

/// Atomically verifies inside an open `WorldStateSnapshot` transaction that `container_id` is
/// still an active, unhacked Homefront array/werpost whose acceleration gate `char_id` has
/// entered (`PVE-145`, `PVE-186`).
fn check_homefront_target_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
) -> Result<(), BridgeRpcError> {
    for rec in snap.dungeon_runtime.homefront_runtimes.values() {
        if rec.solar_system_id != sys_id || rec.completed || rec.failed {
            continue;
        }
        let target_state = match &rec.progress {
            HomefrontProgressRecord::SuspiciousSignal {
                array_ball_ids,
                arrays_hacked,
                ..
            } => array_ball_ids
                .iter()
                .position(|&id| id == container_id)
                .map(|idx| arrays_hacked.get(idx).copied().unwrap_or(false)),
            HomefrontProgressRecord::SalvageResearch {
                werpost_ball_id,
                werpost_activated,
                ..
            } if *werpost_ball_id == container_id => Some(*werpost_activated),
            _ => None,
        };
        let Some(already_completed) = target_state else {
            continue;
        };
        if !rec.started || !rec.entered_pilots.contains_key(&char_id) {
            return Err(pve_custom_info_err(PveRpcErrorCode::GateNotEntered,
                "Pilot has not entered the Homefront acceleration gate",
            ));
        }
        if already_completed {
            return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished,
                "Homefront hacking target has already been hacked",
            ));
        }
        return Ok(());
    }
    Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
        "Homefront hacking target is no longer active",
    ))
}

/// Single authoritative hacking board difficulty resolver across exploration cans, seasonal
/// relays, dungeon objects, Upwell structures, and Homefront arrays (`PVE-189`, `PVE-083`).
#[allow(clippy::too_many_arguments)]
fn resolve_hacking_difficulty(
    sde: &eve_sde::SdeRegistry,
    sys_id: SolarSystemId,
    target_kind: HackingTargetKind,
    is_relic: bool,
    is_ghost: bool,
    is_sleeper_cache: bool,
    site_tier_opt: Option<u8>,
    homefront_difficulty_opt: Option<i64>,
    container_type_id: Option<u32>,
) -> u8 {
    let sys_sec = sde
        .solar_systems
        .get(&sys_id)
        .map(|s| s.security_status)
        .unwrap_or(0.0);
    let effective_site_tier = match target_kind {
        HackingTargetKind::HomefrontStructure => {
            homefront_difficulty_opt.map(|d| (d.clamp(1, 5)) as u8)
        }
        HackingTargetKind::UpwellStructure => None,
        HackingTargetKind::ExplorationContainer
        | HackingTargetKind::SeasonalRelay
        | HackingTargetKind::DungeonObject { .. } => site_tier_opt,
    };
    let min_difficulty: u8 = match target_kind {
        HackingTargetKind::HomefrontStructure => effective_site_tier.unwrap_or(2),
        HackingTargetKind::UpwellStructure => 4,
        _ if is_ghost || is_sleeper_cache => 4,
        _ if eve_sde::classification::is_wormhole_system(sde, sys_id) || sys_sec <= 0.0 => 3,
        _ if sys_sec < 0.45 || is_relic => 2,
        _ => 1,
    };
    let sde_tier = container_type_id
        .and_then(|tid| sde.get_type(tid))
        .and_then(|t| t.default_attributes.get(&1919).copied())
        .filter(|&v| v >= 1.0)
        .map(|v| (v as u8).clamp(1, 5));
    sde_tier
        .or(effective_site_tier)
        .map(|t| t.clamp(min_difficulty, 5))
        .unwrap_or(min_difficulty)
}

fn invalid_tile_index_err() -> BridgeRpcError {
    pve_custom_info_err(PveRpcErrorCode::InvalidTileIndex, "Tile index missing or malformed")
}

fn resolve_hacking_space_context(
    ctx: &ServerContext,
    session: &SessionState,
) -> Result<(i64, SolarSystemId, i64), BridgeRpcError> {
    let (char_id, sys_id) = ctx.require_undocked_space_system(
        session,
        "ShipDocked",
        "Cannot access hacking minigame while docked",
        false,
        false,
    )?;
    let resolved_ship_id = match session.ship_id {
        Some(sid) => sid,
        None => ctx.db.with_snapshot(|s| {
            s.characters
                .get(&char_id)
                .map(|ch| ch.active_ship_id)
                .unwrap_or(0)
        }),
    };
    if resolved_ship_id <= 0 {
        return Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship"));
    }
    Ok((char_id, sys_id, resolved_ship_id))
}

fn purge_dungeon_hacking_games_in_reg(
    reg: &mut crate::services::pve_exploration::PveExplorationRegistry,
    instance_id: Option<i64>,
    container_ids: &[i64],
) -> bool {
    let doomed: Vec<(i64, i64)> = reg
        .hacking_games
        .iter()
        .filter_map(|(&k, g)| {
            let HackingTargetKind::DungeonObject {
                instance_id: game_inst_id,
            } = resolve_game_target_kind(reg, k, g)
            else {
                return None;
            };
            let match_inst = instance_id.is_some_and(|iid| iid == game_inst_id);
            let match_can = container_ids.contains(&k.1);
            (match_inst || match_can).then_some(k)
        })
        .collect();
    if doomed.is_empty() {
        return false;
    }
    for k in doomed {
        reg.hacking_games.remove(&k);
        reg.hacking_target_kinds.remove(&k);
        reg.self_repair_turns.remove(&k);
    }
    true
}

pub(crate) fn purge_dungeon_hacking_games_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    instance_id: Option<i64>,
    container_ids: &[i64],
    now_unix: u64,
) {
    let Some(note) = snap
        .owner_notes
        .get_mut(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
    else {
        return;
    };
    let Ok(mut reg) =
        serde_json::from_str::<crate::services::pve_exploration::PveExplorationRegistry>(&note.note)
    else {
        return;
    };
    if !purge_dungeon_hacking_games_in_reg(&mut reg, instance_id, container_ids) {
        return;
    }
    if let Ok(updated) = serde_json::to_string(&reg) {
        note.note = updated;
        note.timestamp_unix = note.timestamp_unix.max(now_unix);
    }
}

pub(crate) fn is_valid_hackable_target_readonly(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
) -> bool {
    if container_id <= 0 {
        return false;
    }
    let in_exploration_site = read_pve_exploration_reg(ctx, |reg| {
        reg.hacking_games
            .get(&(char_id, container_id))
            .is_some_and(|g| {
                g.solar_system_id == sys_id
                    && g.is_in_progress(false)
                    && !matches!(
                        resolve_game_target_kind(reg, (char_id, container_id), g),
                        HackingTargetKind::DungeonObject { .. }
                    )
            })
            || reg.sites_by_system.get(&sys_id).is_some_and(|sites| {
                sites
                    .iter()
                    .any(|s| !s.cleared && s.hackable_can_ids.contains(&container_id))
            })
    });
    if in_exploration_site {
        return true;
    }
    if matches!(
        crate::services::pve_homefront_sites::is_homefront_hackable_structure(
            ctx,
            char_id,
            sys_id,
            container_id,
        ),
        Ok(Some(_))
    ) {
        return true;
    }
    if crate::services::pve_dungeon_runtime::find_hackable_dungeon_object(ctx, sys_id, container_id)
        .is_some_and(|t| t.room_entered && !t.already_hacked)
    {
        return true;
    }
    ctx.db.with_snapshot(|s| {
        let caller_corp = s
            .characters
            .get(&char_id)
            .map(|c| c.corporation_id)
            .or(session.corporation_id)
            .unwrap_or(0);
        s.structures.get(&container_id).is_some_and(|st| {
            st.solar_system_id == sys_id
                && st.state != "Destroyed"
                && (caller_corp == 0 || caller_corp != st.owner_corp_id)
        })
    })
}

fn validate_clicked_tile_in_reg(
    session: &SessionState,
    reg: &PveExplorationRegistry,
    char_id: i64,
    container_id: i64,
    tile_idx: u32,
) -> Result<(), BridgeRpcError> {
    let Some(game) = reg.hacking_games.get(&(char_id, container_id)) else {
        return Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
            format!("No active hacking game on container {container_id}"),
        ));
    };
    if session.solar_system_id != Some(game.solar_system_id) {
        return Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
            "Cannot continue hacking minigame from another solar system",
        ));
    }
    if !game.is_in_progress(false) {
        return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished,
            format!("Hacking game on container {container_id} is already finished"),
        ));
    }
    if tile_idx >= game.tiles.len() as u32 {
        return Err(BridgeRpcError::user_error("InvalidTileIndex"));
    }
    if !game.tiles[tile_idx as usize].revealed {
        let accessible = game.tiles.iter().any(|adj| {
            adj.revealed
                && !is_blocking_defensive_tile(adj)
                && are_hacking_tiles_adjacent(adj.tile_index, tile_idx)
        });
        if !accessible {
            return Err(BridgeRpcError::user_error("TileNotAccessible"));
        }
    }
    Ok(())
}

fn validate_utility_game_and_slot<'a>(
    session: &SessionState,
    reg: &'a PveExplorationRegistry,
    char_id: i64,
    container_id: i64,
    slot_idx: usize,
    allow_active_status: bool,
) -> Result<(&'a HackingGameSession, HackingUtilityKind), BridgeRpcError> {
    let Some(game) = reg.hacking_games.get(&(char_id, container_id)) else {
        return Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
            format!("No active hacking game on container {container_id}"),
        ));
    };
    if session.solar_system_id != Some(game.solar_system_id) {
        return Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
            "Cannot continue hacking minigame from another solar system",
        ));
    }
    let status_ok = game.is_in_progress(allow_active_status);
    if !status_ok {
        return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished,
            format!("Hacking game on container {container_id} is already finished"),
        ));
    }
    let Some(util) = game.utilities.get(slot_idx).and_then(|u| *u) else {
        return Err(pve_custom_info_err(PveRpcErrorCode::UtilitySlotEmpty,
            format!("Utility slot {slot_idx} is empty"),
        ));
    };
    Ok((game, util))
}

fn apply_hacking_utility_effect(
    reg: &mut PveExplorationRegistry,
    char_id: i64,
    container_id: i64,
    slot_idx: usize,
    util: HackingUtilityKind,
    chosen_tile: Option<u32>,
) -> Result<PyRep, BridgeRpcError> {
    let game = reg.hacking_games.get_mut(&(char_id, container_id)).ok_or_else(|| {
        pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
            format!("No active hacking game on container {container_id}"),
        )
    })?;
    game.utilities[slot_idx] = None;
    match util {
        HackingUtilityKind::SelfRepair => {
            reg.self_repair_turns.insert((char_id, container_id), 3);
        }
        HackingUtilityKind::KernelRot => {
            if let Some(tid) = chosen_tile {
                if let Some(t) = game.tiles.get_mut(tid as usize) {
                    t.coherence = (t.coherence / 2).max(1);
                }
            } else if let Some(t) = game.tiles.iter_mut().find(|t| t.revealed && t.coherence > 0) {
                t.coherence = (t.coherence / 2).max(1);
            }
        }
        HackingUtilityKind::PolymorphicShield => {
            game.polymorphic_shield_charges += 2;
        }
        HackingUtilityKind::SecondaryVector => {
            let target = chosen_tile
                .or_else(|| {
                    game.tiles
                        .iter()
                        .find(|t| t.revealed && t.coherence > 0)
                        .map(|t| t.tile_index)
                })
                .unwrap_or(0);
            game.secondary_vector_target = Some((target, 3));
        }
    }
    Ok(PyRep::keyval([
        ("containerID", PyRep::Integer(container_id)),
        ("usedSlot", PyRep::Integer(slot_idx as i64)),
        ("virusCoherence", PyRep::Integer(game.virus_coherence as i64)),
        (
            "polymorphicShieldCharges",
            PyRep::Integer(game.polymorphic_shield_charges as i64),
        ),
    ]))
}

fn find_active_hacking_container(ctx: &ServerContext, char_id: i64) -> Option<i64> {
    read_pve_exploration_reg(ctx, |reg| {
        reg.hacking_games
            .iter()
            .find(|((cid, _), g)| *cid == char_id && g.is_in_progress(true))
            .map(|((_, cont_id), _)| *cont_id)
            .or_else(|| {
                reg.hacking_games
                    .keys()
                    .find(|(cid, _)| *cid == char_id)
                    .map(|(_, cont_id)| *cont_id)
            })
    })
    .or_else(|| crate::services::inventory_fitting::fitting_scanners_superweapons::active_hacking_target_for_char(ctx, char_id))
}

fn extract_tile_index(arg: Option<&PyRep>) -> Option<i64> {
    match arg? {
        PyRep::Integer(i) => Some(*i),
        PyRep::Tuple(items) | PyRep::List(items) => {
            if items.len() >= 2 {
                let x = items[0].as_i64()?;
                let y = items[1].as_i64()?;
                Some((y.saturating_mul(6).saturating_add(x)).clamp(0, 23))
            } else {
                items.first().and_then(|v| v.as_i64())
            }
        }
        _ => None,
    }
}

/// Fail closed unless the pilot's ship is spawned in space, uncloaked, fitted with a matching
/// analyzer module, and within analyzer range of the target container.
///
/// Never synthesizes `[0.0, 0.0, 0.0]` when a container's position is unknown (`PVE-146`):
/// if neither the ballpark ball, `item_positions`, nor an explicit `fallback_site_pos` provides
/// coordinates, returns `TargetNotFound`.
#[allow(clippy::too_many_arguments)]
async fn check_ship_in_space_uncloaked_and_range(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    ship_id: i64,
    sys_id: SolarSystemId,
    container_id: i64,
    fallback_site_pos: Option<[f64; 3]>,
    is_relic: bool,
    cloak_msg: &str,
) -> Result<(i32, i32, usize, f64), BridgeRpcError> {
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Err(BridgeRpcError::ship_not_in_space(
            ship_id,
            Some(char_id),
            Some(sys_id),
            "hacking_site",
            format!("Ship {ship_id} is not spawned in space in system {sys_id}"),
        ));
    };
    let sb = match sys_handle.get_ball_snapshot(ship_id).await {
        Ok(Some((_, ball))) => ball,
        _ => {
            return Err(BridgeRpcError::ship_not_in_space(
                ship_id,
                Some(char_id),
                Some(sys_id),
                "hacking_site",
                format!("Ship {ship_id} is not spawned in space in system {sys_id}"),
            ));
        }
    };
    if sys_handle
        .get_combat_state(ship_id)
        .await
        .ok()
        .flatten()
        .is_some_and(|cs| cs.is_cloaked)
    {
        return Err(pve_custom_info_err(PveRpcErrorCode::CannotHackWhileCloaked, cloak_msg));
    }
    let stats = resolve_fitted_analyzer_virus_stats(ctx, session, char_id, is_relic)?;
    let max_range = stats.3;
    let can_ball = sys_handle.get_ball_snapshot(container_id).await.ok().flatten();
    let can_pos = if let Some((_, cb)) = &can_ball {
        cb.position
    } else if let Some(pos) = ctx.db.with_snapshot(|s| s.item_positions.get(&container_id).copied()) {
        glam::DVec3::from_array(pos)
    } else if let Some(pos) = fallback_site_pos {
        glam::DVec3::from_array(pos)
    } else {
        return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
            format!("Target container {container_id} has no known in-space position"),
        ));
    };
    let can_radius = can_ball.map(|(_, b)| b.radius).unwrap_or(0.0);
    let dist = (sb.position.distance(can_pos) - sb.radius - can_radius).max(0.0);
    if dist > max_range {
        return Err(pve_custom_info_err(PveRpcErrorCode::OutOfRange,
            format!("Target container is {dist:.1} m away (analyzer max range is {max_range:.1} m)"),
        ));
    }
    Ok(stats)
}

async fn validate_active_hacking_ship_and_range(
    ctx: &ServerContext,
    session: &SessionState,
    char_id: i64,
    container_id: i64,
) -> Result<(), BridgeRpcError> {
    let (_, _, ship_id) = resolve_hacking_space_context(ctx, session)?;
    let game_meta = read_pve_exploration_reg(ctx, |reg| {
        reg.hacking_games.get(&(char_id, container_id)).map(|g| {
            let target_kind = resolve_game_target_kind(reg, (char_id, container_id), g);
            let spos = reg
                .sites_by_system
                .get(&g.solar_system_id)
                .and_then(|l| l.iter().find(|s| s.site_id == g.site_id))
                .map(|s| s.position);
            (g.solar_system_id, g.is_relic, target_kind, spos)
        })
    });
    if let Some((g_sys_id, g_is_relic, target_kind, site_pos_opt)) = game_meta {
        if session.solar_system_id != Some(g_sys_id) {
            return Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
                "Cannot continue hacking minigame from another solar system",
            ));
        }
        let fallback_pos = match target_kind {
            HackingTargetKind::DungeonObject { .. } => {
                let Some(dh) = crate::services::pve_dungeon_runtime::find_hackable_dungeon_object(
                    ctx,
                    g_sys_id,
                    container_id,
                )
                .filter(|dh| dh.room_entered && !dh.already_hacked) else {
                    crate::services::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
                        reg.hacking_games.remove(&(char_id, container_id));
                        reg.hacking_target_kinds.remove(&(char_id, container_id));
                        reg.self_repair_turns.remove(&(char_id, container_id));
                    });
                    return Err(dungeon_hacking_err(DungeonHackingErr::TargetNotFound));
                };
                Some(dh.position)
            }
            HackingTargetKind::UpwellStructure => ctx.db.with_snapshot(|s| {
                s.structures
                    .get(&container_id)
                    .filter(|st| st.solar_system_id == g_sys_id && st.state != "Destroyed")
                    .map(|st| st.position)
            }),
            HackingTargetKind::HomefrontStructure => None,
            HackingTargetKind::ExplorationContainer | HackingTargetKind::SeasonalRelay => site_pos_opt,
        };
        let _ = check_ship_in_space_uncloaked_and_range(
            ctx,
            session,
            char_id,
            ship_id,
            g_sys_id,
            container_id,
            fallback_pos,
            g_is_relic,
            "Cannot continue hacking minigame while cloaked",
        )
        .await?;
    }
    Ok(())
}

pub async fn handle_pve_hacking(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // parity: feat:pve.hacking-minigame, feat:pve.data-sites, feat:pve.relic-sites, feat:pve.ghost-sites, feat:pve.sleeper-caches
        ("hackingMgr", "StartNewGameInstance") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(sys_id) = session.solar_system_id else {
                return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoSolarSystem,
                    "Session has no active solar system",
                )));
            };
            // BF-PVE-HACK-PROXIMITY-FAILOPEN-04: Reject hacking while docked before any site lookup or state mutation.
            if session.station_id.is_some() || session.structure_id.is_some() {
                return Some(Err(pve_custom_info_err(PveRpcErrorCode::ShipDocked,
                    "Cannot initiate hacking minigame while docked",
                )));
            }
            let container_id = if args.len() == 1 && matches!(args.first(), Some(PyRep::None)) {
                0
            } else if let Some(explicit_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .filter(|&id| args.len() == 1 || id >= 1_000_000)
            {
                explicit_id
            } else if let Some(second_id) = args.get(1).and_then(|a| a.as_i64()).filter(|&id| id >= 1_000_000) {
                second_id
            } else {
                find_active_hacking_container(ctx, char_id).unwrap_or_else(|| {
                    read_pve_exploration_reg(ctx, |reg| {
                        reg.sites_by_system
                            .get(&sys_id)
                            .and_then(|sites| {
                                sites
                                    .iter()
                                    .filter(|s| !s.cleared)
                                    .flat_map(|s| s.hackable_can_ids.iter().copied())
                                    .find(|&cid| !reg.hacked_containers.contains(&(sys_id, cid)))
                            })
                            .unwrap_or(0)
                    })
                })
            };
            if container_id == 0 {
                return Some(Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                    "Target container not specified",
                )));
            }

            let hf_hack = match crate::services::pve_homefront_sites::is_homefront_hackable_structure(
                ctx,
                char_id,
                sys_id,
                container_id,
            ) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let struct_info = if hf_hack.is_some() {
                None
            } else {
                ctx.db.with_snapshot(|s| {
                    let caller_corp = s.characters.get(&char_id).map(|c| c.corporation_id).or(session.corporation_id).unwrap_or(0);
                    s.structures.get(&container_id).filter(|st| st.solar_system_id == sys_id && st.state != "Destroyed").map(|st| (st.position, st.owner_corp_id, caller_corp))
                })
            };
            if let Some((_, owner_corp_id, caller_corp)) = struct_info {
                if caller_corp != 0 && caller_corp == owner_corp_id {
                    return Some(Err(pve_custom_info_err(PveRpcErrorCode::CannotHackOwnStructure,
                        "Cannot run a Data Analyzer hack against a structure owned by your own corporation",
                    )));
                }
            }
            let struct_pos = struct_info.map(|(p, _, _)| p);
            let dungeon_hack = if hf_hack.is_some() || struct_info.is_some() {
                None
            } else {
                crate::services::pve_dungeon_runtime::find_hackable_dungeon_object(
                    ctx,
                    sys_id,
                    container_id,
                )
            };
            if let Some(ref dh) = dungeon_hack {
                if !dh.room_entered {
                    return Some(Err(dungeon_hacking_err(DungeonHackingErr::TargetNotFound)));
                }
                if dh.already_hacked {
                    return Some(Err(dungeon_hacking_err(DungeonHackingErr::AlreadyFinished)));
                }
            }
            let hf_pos_opt = if hf_hack.is_some() || dungeon_hack.is_some() {
                if let Some(sys_h) = ctx.systems.get_handle(sys_id) {
                    sys_h
                        .get_ball_snapshot(container_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|(_, b)| b.position.to_array())
                        .or_else(|| ctx.db.with_snapshot(|s| s.item_positions.get(&container_id).copied()))
                } else {
                    ctx.db.with_snapshot(|s| s.item_positions.get(&container_id).copied())
                }
            } else {
                None
            };
            let seasonal_site_ids: std::collections::HashSet<String> =
                if hf_hack.is_none() && dungeon_hack.is_none() && struct_pos.is_none() {
                    ctx.db.with_snapshot(|snap| {
                        snap.pve_special_sites
                            .seasonal_event_sites
                            .get(&sys_id)
                            .map(|list| {
                                list.iter()
                                    .map(|ev| format!("SHK-{}-{}", ev.dungeon_id, ev.instance_id))
                                    .collect()
                            })
                            .unwrap_or_default()
                    })
                } else {
                    std::collections::HashSet::new()
                };
            struct StartTargetMeta {
                site_id: String,
                target_kind: HackingTargetKind,
                is_relic: bool,
                is_ghost: bool,
                is_sleeper_cache: bool,
                fallback_pos: Option<[f64; 3]>,
                site_tier_opt: Option<u8>,
            }
            let site_res = read_pve_exploration_reg(ctx, |reg| -> Result<StartTargetMeta, BridgeRpcError> {
                if let Some((hf_is_relic, _)) = hf_hack {
                    if reg.structure_char_failures.get(&(char_id, container_id)).copied().unwrap_or(0)
                        >= HOMEFRONT_CHAR_LOCKOUT_FAILURES
                    {
                        return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished,
                            "You have failed to hack this Homefront target too many times and are locked out",
                        ));
                    }
                    if reg.hacking_games.values().any(|g| g.container_id == container_id && g.is_in_progress(false)) {
                        return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyInProgress, "Another pilot is already hacking this target"));
                    }
                    // Fail closed if the Homefront array/werpost has no known ball or item position (`PVE-146`).
                    let Some(hf_pos) = hf_pos_opt else {
                        return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                            format!("Homefront hacking target {container_id} has no known in-space position"),
                        ));
                    };
                    return Ok(StartTargetMeta {
                        site_id: format!("HOMEFRONT_{container_id}"),
                        target_kind: HackingTargetKind::HomefrontStructure,
                        is_relic: hf_is_relic,
                        is_ghost: false,
                        is_sleeper_cache: false,
                        fallback_pos: Some(hf_pos),
                        site_tier_opt: None,
                    });
                }
                if let Some(ref dh) = dungeon_hack {
                    if reg.hacking_games.values().any(|g| g.container_id == container_id && g.is_in_progress(false)) {
                        return Err(dungeon_hacking_err(DungeonHackingErr::InProgress));
                    }
                    return Ok(StartTargetMeta {
                        site_id: format!("DUNGEON_{}_{container_id}", dh.instance_id),
                        target_kind: HackingTargetKind::DungeonObject {
                            instance_id: dh.instance_id,
                        },
                        is_relic: dh.hack_is_relic,
                        is_ghost: false,
                        is_sleeper_cache: false,
                        fallback_pos: Some(hf_pos_opt.unwrap_or(dh.position)),
                        site_tier_opt: None,
                    });
                }
                if let Some(st_pos) = struct_pos {
                    if reg.structure_char_failures.get(&(char_id, container_id)).copied().unwrap_or(0)
                        >= STRUCTURE_CHAR_LOCKOUT_FAILURES
                    {
                        return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished, "You have failed to hack this structure twice and are locked out"));
                    }
                    if reg.hacking_games.values().any(|g| g.container_id == container_id && g.is_in_progress(false)) {
                        return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyInProgress, "Another pilot is already hacking this target"));
                    }
                    return Ok(StartTargetMeta {
                        site_id: format!("STRUCTURE_{container_id}"),
                        target_kind: HackingTargetKind::UpwellStructure,
                        is_relic: false,
                        is_ghost: false,
                        is_sleeper_cache: false,
                        fallback_pos: Some(st_pos),
                        site_tier_opt: None,
                    });
                }
                let now = now_sec(reg);
                let sites = reg.sites_by_system.get(&sys_id).ok_or_else(|| pve_custom_info_err(PveRpcErrorCode::TargetNotFound, "Target container not found"))?;
                let s = sites.iter().find(|x| x.hackable_can_ids.contains(&container_id) && !x.cleared).ok_or_else(|| pve_custom_info_err(PveRpcErrorCode::TargetNotFound, "Target container not found"))?;
                let ghost_timer_expired = s.site_category == "Ghost"
                    && !s.ghost_detonated
                    && s.ghost_timer_started_at
                        .is_some_and(|st| now >= st + s.ghost_detonate_after_sec.max(90));
                if !ghost_timer_expired
                    && ((s.site_category == "Ghost" && s.ghost_detonated)
                        || reg.hacked_containers.contains(&(sys_id, container_id))
                        || reg.failure_counts.get(&(sys_id, container_id)).copied().unwrap_or(0) >= 2)
                {
                    return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished, "Container has already been hacked or emptied"));
                }
                if reg.hacking_games.values().any(|g| g.container_id == container_id && g.is_in_progress(false)) {
                    return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyInProgress, "Another pilot is already hacking this container"));
                }
                let target_kind = if seasonal_site_ids.contains(&s.site_id)
                    || HackingTargetKind::from_legacy_site_id(&s.site_id)
                        == HackingTargetKind::SeasonalRelay
                {
                    HackingTargetKind::SeasonalRelay
                } else {
                    HackingTargetKind::ExplorationContainer
                };
                Ok(StartTargetMeta {
                    site_id: s.site_id.clone(),
                    target_kind,
                    is_relic: s.site_category == "Relic",
                    is_ghost: s.site_category == "Ghost",
                    is_sleeper_cache: s.site_category == "SleeperCache",
                    fallback_pos: Some(s.position),
                    site_tier_opt: s.ded_rating.or(s.wormhole_class),
                })
            });

            let StartTargetMeta {
                site_id,
                target_kind,
                is_relic,
                is_ghost,
                is_sleeper_cache,
                fallback_pos,
                site_tier_opt,
            } = match site_res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let ship_id = match session.ship_id {
                Some(sid) if sid > 0 => sid,
                _ => return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveShip, "Session has no active ship"))),
            };

            let (virus_coh, virus_str, utility_slots, _analyzer_max_range) =
                match check_ship_in_space_uncloaked_and_range(
                    ctx,
                    session,
                    char_id,
                    ship_id,
                    sys_id,
                    container_id,
                    if target_kind == HackingTargetKind::HomefrontStructure {
                        None
                    } else {
                        fallback_pos
                    },
                    is_relic,
                    "Cannot initiate hacking minigame while cloaked",
                )
                .await
                {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };

            if is_ghost {
                let ghost_expired = with_pve_exploration_reg(ctx, |reg| {
                    let now = now_sec(reg);
                    let expired = if let Some(sites) = reg.sites_by_system.get_mut(&sys_id) {
                        if let Some(s) = sites.iter_mut().find(|x| x.site_id == site_id) {
                            let dur = s.ghost_detonate_after_sec.max(90);
                            if s.ghost_timer_started_at.is_none() {
                                s.ghost_timer_started_at = Some(now);
                                s.ghost_detonate_after_sec = dur;
                            }
                            !s.ghost_detonated
                                && s.ghost_timer_started_at
                                    .is_some_and(|st| now >= st + s.ghost_detonate_after_sec)
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if expired {
                        reg.hacked_containers.insert((sys_id, container_id));
                    }
                    expired
                });

                if ghost_expired {
                    let (dmg, npcs) = detonate_ghost_site(ctx, session, sys_id, &site_id).await;
                    return Some(Ok(PyRep::keyval([
                        ("status", PyRep::String("GhostSiteDetonated".into())),
                        ("explosiveDamageApplied", PyRep::Real(dmg)),
                        (
                            "spawnedPirateNpcBallIDs",
                            PyRep::List(npcs.into_iter().map(PyRep::Integer).collect()),
                        ),
                    ])));
                }
            }

            let container_type_id = ctx
                .db
                .with_snapshot(|s| s.get_any_item(container_id).map(|i| i.type_id));
            let difficulty = resolve_hacking_difficulty(
                &ctx.sde,
                sys_id,
                target_kind,
                is_relic,
                is_ghost,
                is_sleeper_cache,
                site_tier_opt,
                hf_hack.map(|(_, d)| d),
                container_type_id,
            );
            let rng_seed = match next_hacking_rng_u64(ctx) {
                Ok(seed) => seed,
                Err(e) => return Some(Err(e)),
            };
            let game = match try_with_pve_exploration_reg_snap(ctx, |reg, snap| -> Result<HackingGameSession, BridgeRpcError> {
                match target_kind {
                    HackingTargetKind::HomefrontStructure => {
                        if reg.structure_char_failures.get(&(char_id, container_id)).copied().unwrap_or(0)
                            >= HOMEFRONT_CHAR_LOCKOUT_FAILURES
                        {
                            return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished,
                                "You have failed to hack this Homefront target too many times and are locked out",
                            ));
                        }
                        check_homefront_target_in_snap(snap, char_id, sys_id, container_id)?;
                    }
                    HackingTargetKind::DungeonObject { .. } => {
                        let live_dh = crate::services::pve_dungeon_runtime::find_hackable_dungeon_object_in_snap(
                            snap,
                            sys_id,
                            container_id,
                        )
                        .filter(|dh| dh.room_entered)
                        .ok_or_else(|| dungeon_hacking_err(DungeonHackingErr::TargetNotFound))?;
                        if live_dh.already_hacked {
                            return Err(dungeon_hacking_err(DungeonHackingErr::AlreadyFinished));
                        }
                    }
                    HackingTargetKind::UpwellStructure => {
                        let caller_corp = snap
                            .characters
                            .get(&char_id)
                            .map(|c| c.corporation_id)
                            .or(session.corporation_id)
                            .unwrap_or(0);
                        let Some(st) = snap
                            .structures
                            .get(&container_id)
                            .filter(|st| st.solar_system_id == sys_id && st.state != "Destroyed")
                        else {
                            return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                                "Target structure is no longer available",
                            ));
                        };
                        if caller_corp != 0 && caller_corp == st.owner_corp_id {
                            return Err(pve_custom_info_err(PveRpcErrorCode::CannotHackOwnStructure,
                                "Cannot run a Data Analyzer hack against a structure owned by your own corporation",
                            ));
                        }
                        if reg.structure_char_failures.get(&(char_id, container_id)).copied().unwrap_or(0)
                            >= STRUCTURE_CHAR_LOCKOUT_FAILURES
                        {
                            return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished, "You have failed to hack this structure twice and are locked out"));
                        }
                    }
                    HackingTargetKind::ExplorationContainer | HackingTargetKind::SeasonalRelay => {
                        let now = now_sec(reg);
                        let sites = reg.sites_by_system.get(&sys_id).ok_or_else(|| pve_custom_info_err(PveRpcErrorCode::TargetNotFound, "Target container not found"))?;
                        let s = sites.iter().find(|x| x.hackable_can_ids.contains(&container_id) && !x.cleared).ok_or_else(|| pve_custom_info_err(PveRpcErrorCode::TargetNotFound, "Target container not found"))?;
                        let ghost_timer_expired = s.site_category == "Ghost"
                            && !s.ghost_detonated
                            && s.ghost_timer_started_at
                                .is_some_and(|st| now >= st + s.ghost_detonate_after_sec.max(90));
                        if !ghost_timer_expired
                            && ((s.site_category == "Ghost" && s.ghost_detonated)
                                || reg.hacked_containers.contains(&(sys_id, container_id))
                                || reg.failure_counts.get(&(sys_id, container_id)).copied().unwrap_or(0) >= 2)
                        {
                            return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyFinished, "Container has already been hacked or emptied"));
                        }
                    }
                }
                if reg.hacking_games.values().any(|g| g.container_id == container_id && g.is_in_progress(false)) {
                    return Err(pve_custom_info_err(PveRpcErrorCode::HackingGameAlreadyInProgress, "Another pilot is already hacking this target"));
                }
                let game_id = 500_000 + next_pve_seq(reg);
                let tiles = build_hacking_grid_procedural_with_sde(
                    Some(&ctx.sde),
                    container_id,
                    container_type_id,
                    is_relic,
                    difficulty,
                    rng_seed,
                );
                let g = HackingGameSession {
                    game_id,
                    character_id: char_id,
                    solar_system_id: sys_id,
                    container_id,
                    site_id: site_id.clone(),
                    is_relic,
                    is_ghost_site: is_ghost,
                    is_sleeper_cache_puzzle: is_sleeper_cache,
                    virus_coherence: virus_coh,
                    max_virus_coherence: virus_coh,
                    base_virus_strength: virus_str,
                    polymorphic_shield_charges: 0,
                    secondary_vector_target: None,
                    utilities: vec![None; utility_slots],
                    tiles,
                    status: HackingGameStatus::InProgress.as_str().into(),
                };
                reg.hacking_games.insert((char_id, container_id), g.clone());
                reg.hacking_target_kinds.insert((char_id, container_id), target_kind);
                reg.self_repair_turns.remove(&(char_id, container_id));
                Ok(g)
            }) {
                Ok(g) => g,
                Err(e) => return Some(Err(e)),
            };

            let start_indicator = hacking_tile_distance_indicator(0, &game.tiles);
            let start_events = vec![PyRep::Dict(vec![
                (PyRep::String("eventID".into()), PyRep::Integer(1)),
                (
                    PyRep::String("eventData".into()),
                    PyRep::keyval([
                        ("gameID", PyRep::Integer(game.game_id)),
                        ("containerID", PyRep::Integer(container_id)),
                        ("tileIndex", PyRep::Integer(0)),
                        ("gridTopology", PyRep::String("Hexagonal".into())),
                        ("status", PyRep::String("InProgress".into())),
                        ("virusCoherence", PyRep::Integer(game.virus_coherence as i64)),
                        ("virusStrength", PyRep::Integer(game.base_virus_strength as i64)),
                        ("distanceIndicator", PyRep::Integer(start_indicator as i64)),
                    ]),
                ),
            ])];
            crate::router::notify_registry::push_typed_session_notification(
                session,
                crate::router::notify_registry::OnHackingTurnComplete {
                    events: start_events,
                },
            );
            Some(Ok(PyRep::keyval([
                ("gameID", PyRep::Integer(game.game_id)),
                ("containerID", PyRep::Integer(container_id)),
                ("siteID", PyRep::String(site_id)),
                ("virusCoherence", PyRep::Integer(game.virus_coherence as i64)),
                ("virusStrength", PyRep::Integer(game.base_virus_strength as i64)),
                ("gridSize", PyRep::Integer(game.tiles.len() as i64)),
                ("gridTopology", PyRep::String("Hexagonal".into())),
                ("distanceIndicator", PyRep::Integer(start_indicator as i64)),
                ("status", PyRep::String("InProgress".into())),
            ])))
        }

        // parity: feat:pve.hacking-minigame, feat:pve.loot-spew, feat:pve.ghost-sites, feat:pve.sleeper-caches
        ("hackingMgr", "ClickedOnTile") => {
            let (char_id, _sys_id, _ship_id) =
                match resolve_hacking_space_context(ctx, session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
            let (container_id, raw_tile_idx) = if args.len() >= 2 {
                let Some(cid) = args[0].as_i64() else {
                    return Some(Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                        "Target container not specified",
                    )));
                };
                let Some(coord) = extract_tile_index(args.get(1)) else {
                    return Some(Err(invalid_tile_index_err()));
                };
                (cid, coord)
            } else {
                let Some(cid) = find_active_hacking_container(ctx, char_id) else {
                    return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
                        "No active hacking session for character",
                    )));
                };
                let Some(coord) = extract_tile_index(args.first()) else {
                    return Some(Err(invalid_tile_index_err()));
                };
                (cid, coord)
            };
            let Ok(tile_idx) = u32::try_from(raw_tile_idx) else {
                return Some(Err(BridgeRpcError::user_error("InvalidTileIndex")));
            };
            if let Err(e) = validate_active_hacking_ship_and_range(ctx, session, char_id, container_id).await {
                return Some(Err(e));
            }
            if let Err(e) = read_pve_exploration_reg(ctx, |reg| {
                validate_clicked_tile_in_reg(session, reg, char_id, container_id, tile_idx)
            }) {
                return Some(Err(e));
            }

            let now_unix = ctx.now_unix();
            let step_res = try_with_pve_exploration_reg_snap(ctx, |reg, snap| {
                let _now = now_sec(reg);
                if let Err(e) = validate_clicked_tile_in_reg(session, reg, char_id, container_id, tile_idx) {
                    return Ok(Err(e));
                }
                let Some(mut game) = reg.hacking_games.remove(&(char_id, container_id)) else {
                    return Ok(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
                        format!("No active hacking game on container {container_id}"),
                    )));
                };
                let target_kind = resolve_game_target_kind(reg, (char_id, container_id), &game);
                if matches!(target_kind, HackingTargetKind::DungeonObject { .. })
                    && !crate::services::pve_dungeon_runtime::find_hackable_dungeon_object_in_snap(
                        snap,
                        game.solar_system_id,
                        container_id,
                    )
                    .is_some_and(|dh| dh.room_entered && !dh.already_hacked)
                {
                    reg.hacking_target_kinds.remove(&(char_id, container_id));
                    reg.self_repair_turns.remove(&(char_id, container_id));
                    return Ok(Err(dungeon_hacking_err(DungeonHackingErr::TargetNotFound)));
                }
                let mut timer_expired = false;
                if game.is_ghost_site {
                    timer_expired = crate::services::pve_sleeper_caches::is_ghost_site_timer_expired(
                        reg,
                        game.solar_system_id,
                        &game.site_id,
                    );
                    if timer_expired {
                        game.set_status(HackingGameStatus::Failed);
                    }
                }

                let (kind_name, rem_coh, eff_str, core_destroyed) =
                    resolve_hacking_turn_combat(&mut game, tile_idx);
                if !core_destroyed && game.virus_coherence > 0 {
                    if let Some(rem) = reg.self_repair_turns.get_mut(&(char_id, container_id)) {
                        if *rem > 0 {
                            let heal_roll = next_hacking_rng_u64(ctx)?;
                            let heal = 5 + (heal_roll % 6) as i32;
                            game.virus_coherence += heal;
                            *rem -= 1;
                            if *rem == 0 {
                                reg.self_repair_turns.remove(&(char_id, container_id));
                            }
                        }
                    }
                }

                let mut spewed = Vec::new();
                let mut puzzle_solved = false;
                let already_hacked = reg.hacked_containers.contains(&(game.solar_system_id, container_id));
                let revealed_count = game.tiles.iter().filter(|t| t.revealed).count();
                let hack_prog = if core_destroyed {
                    1.0
                } else {
                    (revealed_count as f64 / game.tiles.len().max(1) as f64).clamp(0.0, 1.0)
                };
                if timer_expired || game.virus_coherence <= 0 {
                    game.set_status(HackingGameStatus::Failed);
                } else if core_destroyed {
                    game.set_status(HackingGameStatus::Won);
                    if !already_hacked && target_kind == HackingTargetKind::ExplorationContainer {
                        let center = reg
                            .sites_by_system
                            .get(&game.solar_system_id)
                            .and_then(|l| l.iter().find(|s| s.site_id == game.site_id))
                            .map(|s| s.position)
                            .unwrap_or([0.0, 0.0, 0.0]);
                        spewed = spawn_loot_spew_for_container(
                            ctx,
                            reg,
                            game.solar_system_id,
                            container_id,
                            game.is_relic,
                            center,
                        );
                        if game.is_sleeper_cache_puzzle {
                            puzzle_solved = true;
                            if let Some(sites) = reg.sites_by_system.get_mut(&game.solar_system_id) {
                                if let Some(s) = sites.iter_mut().find(|x| x.site_id == game.site_id) {
                                    let node_idx = s
                                        .hackable_can_ids
                                        .iter()
                                        .position(|&id| id == container_id)
                                        .unwrap_or((container_id % 10) as usize);
                                    match node_idx {
                                        0 => s.sleeper_rift_stabilized = true,
                                        1 => s.sleeper_sentry_disabled = true,
                                        _ => s.sleeper_gas_cloud_active = false,
                                    }
                                }
                            }
                        }
                    }
                }

                let game_status = game.game_status();
                let mut failed_twice = false;
                let mut dungeon_effects = None;
                let mut homefront_clear_relay: Option<(SolarSystemId, i64)> = None;
                let mut keep_game_in_reg = true;
                match game_status {
                    HackingGameStatus::Won => {
                        reg.self_repair_turns.remove(&(char_id, container_id));
                        match target_kind {
                            HackingTargetKind::HomefrontStructure => {
                                // Claim the Homefront objective in the same snapshot transaction so
                                // unlock state and array/werpost completion commit atomically, and
                                // avoid `reg.hacked_containers` so re-armed Suspicious Signal arrays
                                // stay hackable after the 90s vulnerability window expires (`BF-1516-01`).
                                match crate::services::pve_homefront_sites::claim_homefront_structure_hacked_in_snap(
                                    snap,
                                    char_id,
                                    game.solar_system_id,
                                    container_id,
                                    true,
                                ) {
                                    Ok(relay) => {
                                        homefront_clear_relay = relay;
                                        crate::services::inventory_fitting::fitting_scanners_superweapons::unlock_hacking_container_state_in_snap(
                                            snap,
                                            char_id,
                                            container_id,
                                            now_unix,
                                        )?;
                                    }
                                    Err(e) => {
                                        reg.hacking_target_kinds.remove(&(char_id, container_id));
                                        reg.self_repair_turns.remove(&(char_id, container_id));
                                        return Ok(Err(e));
                                    }
                                }
                            }
                            HackingTargetKind::DungeonObject { instance_id } => {
                                let pre_note = snap
                                    .owner_notes
                                    .get(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
                                    .map(|n| n.note.clone());
                                let Some(eff) =
                                    crate::services::pve_dungeon_runtime::on_dungeon_can_hacked_in_snap(
                                        snap,
                                        &ctx.sde,
                                        char_id,
                                        game.solar_system_id,
                                        container_id,
                                        now_unix,
                                    )?
                                else {
                                    reg.hacking_target_kinds.remove(&(char_id, container_id));
                                    return Ok(Err(dungeon_hacking_err(DungeonHackingErr::TargetNotFound)));
                                };
                                dungeon_effects = Some(eff);
                                let mut purged_this_game = false;
                                if let Some(note) = snap
                                    .owner_notes
                                    .get(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
                                {
                                    if pre_note.as_deref() != Some(note.note.as_str()) {
                                        if let Ok(mut reconciled) = serde_json::from_str::<
                                            crate::services::pve_exploration::PveExplorationRegistry,
                                        >(&note.note)
                                        {
                                            reconciled.db_weak = reg.db_weak.clone();
                                            reconciled.current_now_sec = reg.current_now_sec;
                                            *reg = reconciled;
                                            purged_this_game =
                                                !reg.hacking_games.contains_key(&(char_id, container_id));
                                        }
                                    }
                                }
                                let dungeon_inst_id = (instance_id > 0).then_some(instance_id);
                                let dungeon_finished = dungeon_inst_id.is_some_and(|iid| {
                                    snap.dungeon_runtime
                                        .instances
                                        .get(&iid)
                                        .is_none_or(|inst| inst.completed || inst.failed)
                                });
                                if dungeon_finished {
                                    purge_dungeon_hacking_games_in_reg(reg, dungeon_inst_id, &[container_id]);
                                    purged_this_game = true;
                                }
                                reg.self_repair_turns.remove(&(char_id, container_id));
                                keep_game_in_reg = !purged_this_game;
                            }
                            HackingTargetKind::UpwellStructure => {
                                crate::services::inventory_fitting::fitting_scanners_superweapons::unlock_hacking_container_state_in_snap(
                                    snap,
                                    char_id,
                                    container_id,
                                    now_unix,
                                )?;
                            }
                            HackingTargetKind::ExplorationContainer | HackingTargetKind::SeasonalRelay => {
                                reg.hacked_containers.insert((game.solar_system_id, container_id));
                                crate::services::inventory_fitting::fitting_scanners_superweapons::unlock_hacking_container_state_in_snap(
                                    snap,
                                    char_id,
                                    container_id,
                                    now_unix,
                                )?;
                            }
                        }
                    }
                    HackingGameStatus::Failed => {
                        reg.self_repair_turns.remove(&(char_id, container_id));
                        match target_kind {
                            HackingTargetKind::DungeonObject { .. } => {
                                // Dungeon cans remain retryable cleanly if failed.
                            }
                            HackingTargetKind::HomefrontStructure
                            | HackingTargetKind::UpwellStructure => {
                                let fc = reg
                                    .structure_char_failures
                                    .entry((game.character_id, container_id))
                                    .or_insert(0);
                                *fc = fc.saturating_add(1);
                            }
                            HackingTargetKind::ExplorationContainer | HackingTargetKind::SeasonalRelay => {
                                let fc = reg
                                    .failure_counts
                                    .entry((game.solar_system_id, container_id))
                                    .or_insert(0);
                                *fc = fc.saturating_add(1);
                                if *fc >= 2 || game.is_ghost_site {
                                    reg.hacked_containers.insert((game.solar_system_id, container_id));
                                }
                                if *fc >= 2 && !game.is_ghost_site {
                                    failed_twice = true;
                                }
                            }
                        }
                    }
                    HackingGameStatus::InProgress => {}
                }

                let dist_to_core = hacking_tile_distance_to_core(tile_idx, &game.tiles);
                let dist_indicator = if keep_game_in_reg {
                    hacking_tile_distance_indicator(tile_idx, &game.tiles)
                } else {
                    dist_to_core.clamp(1, 5)
                };
                let detonate =
                    game.is_ghost_site && (game_status == HackingGameStatus::Failed || timer_expired);
                let out_tuple = (
                    game.solar_system_id, game.site_id.clone(), target_kind, game.is_relic,
                    game_status, game.status.clone(), game.virus_coherence, eff_str, kind_name,
                    rem_coh, dist_indicator, spewed, detonate, timer_expired, failed_twice,
                    puzzle_solved, already_hacked, hack_prog, dungeon_effects,
                    homefront_clear_relay,
                );
                if keep_game_in_reg {
                    reg.hacking_games.insert((char_id, container_id), game);
                    reg.hacking_target_kinds.insert((char_id, container_id), target_kind);
                } else {
                    reg.hacking_target_kinds.remove(&(char_id, container_id));
                }
                Ok(Ok(out_tuple))
            });

            let (
                sys_id, site_id, target_kind, is_relic, status_kind, status, virus_coh, eff_strength,
                tile_kind_str, tile_coh, dist_indicator, spewed_cans, trigger_ghost_detonation,
                ghost_timer_expired, trigger_second_fail_explosion, sleeper_puzzle_solved,
                already_hacked, hack_prog, dungeon_effects, homefront_clear_relay,
            ) = match step_res {
                Ok(Ok(v)) => v,
                Ok(Err(e)) | Err(e) => return Some(Err(e)),
            };
            crate::services::notify_emitters_space_dungeons::emit_local_hack_progress_updated(
                ctx,
                sys_id,
                container_id,
                hack_prog,
            );

            let (ghost_dmg, ghost_npcs) = if trigger_ghost_detonation {
                let target_can = if ghost_timer_expired { None } else { Some(container_id) };
                detonate_ghost_site_with_can(ctx, session, sys_id, &site_id, target_can).await
            } else {
                (0.0, Vec::new())
            };
            let (can_exploded, can_explosion_dmg, damaged_ships, destroyed_loot_count) =
                if trigger_second_fail_explosion
                    && matches!(
                        target_kind,
                        HackingTargetKind::ExplorationContainer | HackingTargetKind::SeasonalRelay
                    )
                {
                    handle_second_hack_failure_explosion(ctx, sys_id, &site_id, container_id, is_relic).await
                } else {
                    (false, 0.0, Vec::new(), 0)
                };

            if status_kind == HackingGameStatus::Won {
                if let Some((relay_sys_id, relay_id)) = homefront_clear_relay {
                    crate::services::pve_homefront_sites::untether_homefront_relay(
                        ctx,
                        relay_sys_id,
                        relay_id,
                    )
                    .await;
                }
                crate::services::inventory_fitting::fitting_scanners_superweapons::finish_hacking_container_unlock_side_effects(
                    ctx, char_id, container_id,
                );
                if let Some(effects) = dungeon_effects {
                    crate::services::pve_dungeon_runtime::flush_dungeon_trigger_effects(
                        ctx,
                        sys_id,
                        effects,
                    )
                    .await;
                }
            }
            if status_kind == HackingGameStatus::Won
                && !already_hacked
                && matches!(
                    target_kind,
                    HackingTargetKind::ExplorationContainer
                        | HackingTargetKind::SeasonalRelay
                        | HackingTargetKind::UpwellStructure
                )
            {
                if target_kind == HackingTargetKind::SeasonalRelay {
                    crate::services::pve_special_sites_combat::on_seasonal_relay_hacked(
                        ctx,
                        sys_id,
                        &site_id,
                        char_id,
                    )
                    .await;
                }
                ctx.db.with_mut_snapshot(|s| {
                    let entry = s
                        .seasons_and_campaigns
                        .hacking_wins
                        .entry(char_id)
                        .or_insert(0);
                    *entry = entry.saturating_add(1);
                });
                if !crate::services::quasar_career_goals::is_career_starter_system(&ctx.sde, sys_id) {
                    crate::quasar_gateway::isolate_side_effect("pve_hacking_sites.career_hacking", || {
                        for kind in ["hacking", "advanced_hacking"] {
                            ctx.quasar_gateway.progression.career_goals.on_career_gameplay_event(
                                char_id as u32,
                                crate::services::quasar_career_goals::solar_system_career_event(
                                    &ctx.sde,
                                    kind,
                                    sys_id,
                                ),
                                1,
                                &ctx.quasar_gateway,
                            );
                        }
                    });
                }
                crate::services::pve_exploration_sites::materialize_spewed_cans_core(
                    &ctx.db, &ctx.systems, char_id, &spewed_cans,
                ).await;
            }

            let (q, r) = hacking_tile_axial_coords(tile_idx);
            let dmg_ships_py: Vec<PyRep> = damaged_ships.into_iter().map(PyRep::Integer).collect();
            let turn_events = vec![PyRep::Dict(vec![
                (PyRep::String("eventID".into()), PyRep::Integer(1)),
                (
                    PyRep::String("eventData".into()),
                    PyRep::keyval([
                        ("containerID", PyRep::Integer(container_id)),
                        ("tileIndex", PyRep::Integer(tile_idx as i64)),
                        ("hexQ", PyRep::Integer(q as i64)),
                        ("hexR", PyRep::Integer(r as i64)),
                        ("nodeKind", PyRep::String(tile_kind_str.clone())),
                        ("status", PyRep::String(status.clone())),
                        ("virusCoherence", PyRep::Integer(virus_coh as i64)),
                        ("virusStrength", PyRep::Integer(eff_strength as i64)),
                        ("nodeCoherence", PyRep::Integer(tile_coh as i64)),
                        ("distanceIndicator", PyRep::Integer(dist_indicator as i64)),
                        ("containerExploded", PyRep::Bool(can_exploded)),
                        ("containerDestroyed", PyRep::Bool(can_exploded)),
                        ("explosionDamage", PyRep::Real(can_explosion_dmg)),
                        ("damagedShipIDs", PyRep::List(dmg_ships_py.clone())),
                        ("destroyedLootCount", PyRep::Integer(destroyed_loot_count as i64)),
                    ]),
                ),
            ])];
            crate::router::notify_registry::push_typed_session_notification(
                session,
                crate::router::notify_registry::OnHackingTurnComplete {
                    events: turn_events,
                },
            );
            let spew_py: Vec<PyRep> = spewed_cans
                .iter()
                .map(|c| {
                    PyRep::keyval([
                        ("canItemID", PyRep::Integer(c.can_item_id)),
                        ("lootTypeID", PyRep::Integer(c.loot_type_id as i64)),
                        ("quantity", PyRep::Integer(c.loot_quantity)),
                        ("despawnAt", PyRep::Integer(c.despawn_at_sec as i64)),
                    ])
                })
                .collect();

            let revealed_reinforce = (status_kind == HackingGameStatus::Won
                && target_kind == HackingTargetKind::UpwellStructure)
                .then(|| {
                    ctx.db.with_snapshot(|s| {
                        (s.structure_vulnerability_windows.get(&container_id).copied().unwrap_or((18, 5)),
                         crate::services::station_structure::structure_upwell_ops::load_ext_state(s).pending_reinforce_schedule.get(&container_id).copied())
                    })
                });
            Some(Ok(PyRep::keyval([
                ("containerID", PyRep::Integer(container_id)), ("tileIndex", PyRep::Integer(tile_idx as i64)),
                ("hexQ", PyRep::Integer(q as i64)), ("hexR", PyRep::Integer(r as i64)),
                ("nodeKind", PyRep::String(tile_kind_str)), ("nodeCoherence", PyRep::Integer(tile_coh as i64)),
                ("distanceIndicator", PyRep::Integer(dist_indicator as i64)), ("virusCoherence", PyRep::Integer(virus_coh as i64)),
                ("virusStrength", PyRep::Integer(eff_strength as i64)), ("status", PyRep::String(status)),
                ("spewedContainers", PyRep::List(spew_py)), ("containerDestroyed", PyRep::Bool(can_exploded)),
                ("containerExploded", PyRep::Bool(can_exploded)), ("explosionDamage", PyRep::Real(can_explosion_dmg)),
                ("damagedShipIDs", PyRep::List(dmg_ships_py)), ("destroyedLootCount", PyRep::Integer(destroyed_loot_count as i64)),
                ("ghostDetonated", PyRep::Bool(trigger_ghost_detonation)), ("ghostExplosiveDamage", PyRep::Real(ghost_dmg)),
                ("ghostSpawnedNpcBallIDs", PyRep::List(ghost_npcs.into_iter().map(PyRep::Integer).collect())),
                ("sleeperPuzzleSolved", PyRep::Bool(sleeper_puzzle_solved)),
                ("reinforceHour", revealed_reinforce.map_or(PyRep::None, |((h, _), _)| PyRep::Integer(h as i64))),
                ("reinforceWeekday", revealed_reinforce.map_or(PyRep::None, |((_, d), _)| PyRep::Integer(d as i64))),
                ("nextReinforceHour", revealed_reinforce.and_then(|(_, p)| p.map(|(nh, _, _)| PyRep::Integer(nh as i64))).unwrap_or(PyRep::None)),
                ("nextReinforceWeekday", revealed_reinforce.and_then(|(_, p)| p.map(|(_, nd, _)| PyRep::Integer(nd as i64))).unwrap_or(PyRep::None)),
                ("applyAfterUnix", revealed_reinforce.and_then(|(_, p)| p.map(|(_, _, at)| PyRep::Integer(at as i64))).unwrap_or(PyRep::None)),
            ])))
        }

        // parity: feat:pve.hacking-minigame, feat:exploration.hack-failure-container-explosion
        ("hackingMgr", "QuitHackingAttempt") => {
            let (char_id, sys_id, _) =
                match resolve_hacking_space_context(ctx, session) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                };
            let Some(container_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| find_active_hacking_container(ctx, char_id))
            else {
                return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
                    "No active hacking game for character",
                )));
            };
            let game_check = read_pve_exploration_reg(ctx, |reg| {
                reg.hacking_games
                    .get(&(char_id, container_id))
                    .map(|g| g.solar_system_id == sys_id)
            });
            match game_check {
                None => {
                    return Some(Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
                        format!("No active hacking game on container {container_id}"),
                    )));
                }
                Some(false) => {
                    return Some(Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
                        "Cannot quit hacking minigame from another solar system",
                    )));
                }
                Some(true) => {}
            }
            let quit_res = try_with_pve_exploration_reg(ctx, |reg| {
                let Some(game) = reg.hacking_games.get(&(char_id, container_id)) else {
                    return Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
                        format!("No active hacking game on container {container_id}"),
                    ));
                };
                if game.solar_system_id != sys_id {
                    return Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
                        "Cannot quit hacking minigame from another solar system",
                    ));
                }
                reg.self_repair_turns.remove(&(char_id, container_id));
                let game = reg.hacking_games.remove(&(char_id, container_id)).expect("checked present");
                let target_kind = reg
                    .hacking_target_kinds
                    .remove(&(char_id, container_id))
                    .unwrap_or_else(|| HackingTargetKind::from_legacy_site_id(&game.site_id));
                let mut explode_info = None;
                let mut ghost_info = None;
                if game.is_in_progress(false) {
                    let sid = game.solar_system_id;
                    match target_kind {
                        HackingTargetKind::DungeonObject { .. } => {
                            // Dungeon containers remain retryable.
                        }
                        HackingTargetKind::HomefrontStructure
                        | HackingTargetKind::UpwellStructure => {
                            let fc = reg
                                .structure_char_failures
                                .entry((char_id, container_id))
                                .or_insert(0);
                            *fc = fc.saturating_add(1);
                        }
                        HackingTargetKind::ExplorationContainer | HackingTargetKind::SeasonalRelay => {
                            let fc = reg.failure_counts.entry((sid, container_id)).or_insert(0);
                            *fc = fc.saturating_add(1);
                            if *fc >= 2 || game.is_ghost_site {
                                reg.hacked_containers.insert((sid, container_id));
                            }
                            if game.is_ghost_site {
                                ghost_info = Some((sid, game.site_id.clone()));
                            } else if *fc >= 2 {
                                explode_info = Some((sid, game.site_id.clone(), game.is_relic));
                            }
                        }
                    }
                }
                Ok((explode_info, ghost_info))
            });
            let (second_fail_info, ghost_detonate_info) = match quit_res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if let Some((sid, site_id)) = ghost_detonate_info {
                let _ = detonate_ghost_site_with_can(ctx, session, sid, &site_id, Some(container_id)).await;
            }
            if let Some((sid, site_id, is_relic)) = second_fail_info {
                let _ = handle_second_hack_failure_explosion(ctx, sid, &site_id, container_id, is_relic).await;
            }
            Some(Ok(PyRep::Bool(true)))
        }

        // parity: rpc:hackingMgr.UsedUtilityElementOnVirus
        ("hackingMgr", "UsedUtilityElementOnVirus") => {
            Some(handle_hacking_used_utility_on_virus(ctx, session, args).await)
        }

        ("hackingMgr", "values") => Some(handle_hacking_values(ctx, session, args)),

        // parity: feat:pve.hacking-minigame
        ("hackingMgr", "UsedUtilityElement") => {
            Some(handle_hacking_used_utility(ctx, session, args).await)
        }

        ("hackingMgr", "GetMyHackProgress") => {
            Some(handle_hacking_get_progress(ctx, session, args))
        }

        _ => None,
    }
}

fn validate_virus_utility_target_in_reg(
    session: &SessionState,
    reg: &PveExplorationRegistry,
    char_id: i64,
    container_id: i64,
    slot_idx: usize,
    target_tile_opt: Option<u32>,
) -> Result<HackingUtilityKind, BridgeRpcError> {
    let (game, util) = validate_utility_game_and_slot(
        session,
        reg,
        char_id,
        container_id,
        slot_idx,
        true,
    )?;
    if matches!(
        util,
        HackingUtilityKind::KernelRot | HackingUtilityKind::SecondaryVector
    ) {
        if let Some(tid) = target_tile_opt {
            let Some(t) = game.tiles.get(tid as usize) else {
                return Err(BridgeRpcError::user_error("InvalidTileIndex"));
            };
            if !t.revealed || t.coherence <= 0 {
                return Err(BridgeRpcError::user_error("TargetTileNotRevealed"));
            }
        } else if !game.tiles.iter().any(|t| t.revealed && t.coherence > 0) {
            return Err(BridgeRpcError::user_error("TargetTileNotRevealed"));
        }
    }
    Ok(util)
}

async fn handle_hacking_used_utility_on_virus(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (char_id, _, _) = resolve_hacking_space_context(ctx, session)?;
    let (container_id, raw_slot) = match args {
        [PyRep::Integer(a), PyRep::Integer(b), ..] => {
            if *a > 1000 { (*a, *b) } else { (*b, *a) }
        }
        [PyRep::Integer(a)] => {
            let active_cid = read_pve_exploration_reg(ctx, |reg| {
                reg.hacking_games
                    .keys()
                    .find(|(cid, _)| *cid == char_id)
                    .map(|(_, cont_id)| *cont_id)
            });
            let Some(cid) = active_cid else {
                return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                    "Target container not specified",
                ));
            };
            (cid, *a)
        }
        _ => {
            return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                "Target container not specified",
            ));
        }
    };
    let Ok(slot_idx) = usize::try_from(raw_slot) else {
        return Err(pve_custom_info_err(PveRpcErrorCode::UtilitySlotEmpty,
            format!("Utility slot {raw_slot} is empty"),
        ));
    };
    let target_tile_u32 = match args.get(2).and_then(|a| a.as_i64()) {
        Some(raw_t) => match u32::try_from(raw_t) {
            Ok(tid) => Some(tid),
            Err(_) => return Err(BridgeRpcError::user_error("InvalidTileIndex")),
        },
        None => None,
    };
    validate_active_hacking_ship_and_range(ctx, session, char_id, container_id).await?;
    read_pve_exploration_reg(ctx, |reg| {
        validate_virus_utility_target_in_reg(session, reg, char_id, container_id, slot_idx, target_tile_u32)
    })?;

    try_with_pve_exploration_reg(ctx, |reg| {
        let util = validate_virus_utility_target_in_reg(
            session,
            reg,
            char_id,
            container_id,
            slot_idx,
            target_tile_u32,
        )?;
        apply_hacking_utility_effect(reg, char_id, container_id, slot_idx, util, target_tile_u32)
    })
}

fn handle_hacking_values(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (char_id, sys_id, _) = resolve_hacking_space_context(ctx, session)?;
    let Some(container_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
            "Target container not specified",
        ));
    };
    let tiles_opt = read_pve_exploration_reg(ctx, |reg| {
        reg.hacking_games.get(&(char_id, container_id)).map(|g| {
            if g.solar_system_id != sys_id {
                return Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
                    "Cannot read hacking board from another solar system",
                ));
            }
            let tiles = g
                .tiles
                .iter()
                .map(|t| {
                    let node_type = if t.revealed {
                        format!("{:?}", t.kind)
                    } else {
                        "Unrevealed".into()
                    };
                    let mut kv = vec![
                        ("tileIndex", PyRep::Integer(t.tile_index as i64)),
                        ("revealed", PyRep::Bool(t.revealed)),
                        ("nodeType", PyRep::String(node_type)),
                        (
                            "coherence",
                            PyRep::Integer(if t.revealed { t.coherence as i64 } else { 0 }),
                        ),
                        (
                            "strength",
                            PyRep::Integer(if t.revealed { t.strength as i64 } else { 0 }),
                        ),
                    ];
                    if t.revealed {
                        kv.push((
                            "distanceIndicator",
                            PyRep::Integer(
                                hacking_tile_distance_indicator(t.tile_index, &g.tiles) as i64,
                            ),
                        ));
                    }
                    PyRep::keyval(kv)
                })
                .collect::<Vec<_>>();
            Ok(tiles)
        })
    });
    if let Some(res) = tiles_opt {
        return res.map(PyRep::List);
    }
    if is_valid_hackable_target_readonly(ctx, session, char_id, sys_id, container_id) {
        return Ok(PyRep::List(Vec::new()));
    }
    Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
        format!("No active hacking game on container {container_id}"),
    ))
}

fn validate_explicit_utility_target_in_reg(
    session: &SessionState,
    reg: &PveExplorationRegistry,
    char_id: i64,
    container_id: i64,
    slot_idx: usize,
    target_tile: u32,
) -> Result<HackingUtilityKind, BridgeRpcError> {
    let (game, util) = validate_utility_game_and_slot(
        session,
        reg,
        char_id,
        container_id,
        slot_idx,
        false,
    )?;
    if matches!(
        util,
        HackingUtilityKind::KernelRot | HackingUtilityKind::SecondaryVector
    ) {
        let Some(t) = game.tiles.get(target_tile as usize) else {
            return Err(BridgeRpcError::user_error("InvalidTileIndex"));
        };
        if !t.revealed || t.coherence <= 0 {
            return Err(BridgeRpcError::user_error("TargetTileNotRevealed"));
        }
    }
    Ok(util)
}

async fn handle_hacking_used_utility(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (char_id, _, _) = resolve_hacking_space_context(ctx, session)?;
    let (container_id, raw_slot, raw_tile_idx) = if args.len() >= 3 {
        let Some(cid) = args.first().and_then(|a| a.as_i64()) else {
            return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
                "Target container not specified",
            ));
        };
        let Some(slot) = args.get(1).and_then(|a| a.as_i64()) else {
            return Err(pve_custom_info_err(PveRpcErrorCode::UtilitySlotEmpty,
                "Utility slot not specified",
            ));
        };
        let Some(tile) = extract_tile_index(args.get(2)) else {
            return Err(invalid_tile_index_err());
        };
        (cid, slot, tile)
    } else {
        let Some(cid) = find_active_hacking_container(ctx, char_id) else {
            return Err(pve_custom_info_err(PveRpcErrorCode::NoActiveHackingGame,
                "No active hacking session for character",
            ));
        };
        let Some(slot) = args.first().and_then(|a| a.as_i64()) else {
            return Err(pve_custom_info_err(PveRpcErrorCode::UtilitySlotEmpty,
                "Utility slot not specified",
            ));
        };
        let tile = match args.get(1) {
            Some(arg) => extract_tile_index(Some(arg)).ok_or_else(invalid_tile_index_err)?,
            // V24 1-arg UsedUtilityElement([slot]) omits target tile for self-targeted utilities.
            None => 0,
        };
        (cid, slot, tile)
    };
    let Ok(slot_idx) = usize::try_from(raw_slot) else {
        return Err(pve_custom_info_err(PveRpcErrorCode::UtilitySlotEmpty,
            format!("Utility slot {raw_slot} is empty"),
        ));
    };
    let Ok(target_tile_u32) = u32::try_from(raw_tile_idx) else {
        return Err(BridgeRpcError::user_error("InvalidTileIndex"));
    };
    validate_active_hacking_ship_and_range(ctx, session, char_id, container_id).await?;
    read_pve_exploration_reg(ctx, |reg| {
        validate_explicit_utility_target_in_reg(
            session,
            reg,
            char_id,
            container_id,
            slot_idx,
            target_tile_u32,
        )
    })?;

    try_with_pve_exploration_reg(ctx, |reg| {
        let util = validate_explicit_utility_target_in_reg(
            session,
            reg,
            char_id,
            container_id,
            slot_idx,
            target_tile_u32,
        )?;
        apply_hacking_utility_effect(
            reg,
            char_id,
            container_id,
            slot_idx,
            util,
            Some(target_tile_u32),
        )
    })
}

fn format_hacking_progress_reply(
    container_id: i64,
    game: Option<&HackingGameSession>,
    caller_sys_id: SolarSystemId,
) -> Result<PyRep, BridgeRpcError> {
    if let Some(g) = game {
        if g.solar_system_id != caller_sys_id {
            return Err(pve_custom_info_err(PveRpcErrorCode::NotInSiteSystem,
                "Cannot read hacking progress from another solar system",
            ));
        }
        Ok(PyRep::keyval([
            ("containerID", PyRep::Integer(container_id)),
            ("status", PyRep::String(g.status.clone())),
            ("virusCoherence", PyRep::Integer(g.virus_coherence as i64)),
        ]))
    } else {
        Ok(PyRep::keyval([
            ("containerID", PyRep::Integer(container_id)),
            ("status", PyRep::String("NotStarted".into())),
            ("virusCoherence", PyRep::Integer(0)),
        ]))
    }
}

fn handle_hacking_get_progress(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    let (char_id, sys_id, _) = resolve_hacking_space_context(ctx, session)?;
    let explicit_cid = args.first().and_then(|a| a.as_i64());
    if let Some(container_id) = explicit_cid {
        let active_opt = read_pve_exploration_reg(ctx, |reg| {
            reg.hacking_games
                .get(&(char_id, container_id))
                .map(|game| format_hacking_progress_reply(container_id, Some(game), sys_id))
        });
        if let Some(res) = active_opt {
            return res;
        }
        if is_valid_hackable_target_readonly(ctx, session, char_id, sys_id, container_id) {
            return format_hacking_progress_reply(container_id, None, sys_id);
        }
        return Err(pve_custom_info_err(PveRpcErrorCode::TargetNotFound,
            format!("Target container {container_id} is not a hackable target"),
        ));
    }
    let container_id = find_active_hacking_container(ctx, char_id).unwrap_or(0);
    read_pve_exploration_reg(ctx, |reg| {
        format_hacking_progress_reply(
            container_id,
            reg.hacking_games.get(&(char_id, container_id)),
            sys_id,
        )
    })
}

use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle_pve_hacking(ctx, session, service, method, args, kwargs))
}

pub(crate) const RPCS: &[RpcEntry] = &[
    rpc_entry("hackingMgr", "StartNewGameInstance", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("hackingMgr", "ClickedOnTile", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("hackingMgr", "QuitHackingAttempt", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("hackingMgr", "UsedUtilityElementOnVirus", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("hackingMgr", "values", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("hackingMgr", "UsedUtilityElement", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("hackingMgr", "GetMyHackProgress", RpcDispatchHandler::Async(dispatch_rpc)),
];

#[cfg(test)]
#[path = "pve_hacking_sites_tests.rs"]
mod pve_hacking_sites_tests;
