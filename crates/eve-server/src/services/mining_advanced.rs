//! `mining_advanced` — Advanced Mining Systems (`MN-13`..`MN-18`).
//!
//! Implements:
//! - `MN-13`: Moon extraction lifecycle (`moonExtractions.*`): StartNewExtraction, CancelExtraction,
//!   FractureChunkWithStructure, GetExtractionsForCorp, GetMoonResourcesForStructure,
//!   GetExtractionAndEventIDFromStructureID, and chunk explosion into minable moon asteroids.
//! - `MN-14`: Auto moon mining service (`autoMoonMining.*`): RequestMiningDetails, RequestMiningCycleOutput
//!   (Metenox Moon Drill 40% efficiency, fuel consumption, and output bay deposits).
//! - `MN-15`: Corp mining ledger service (`corpMiningLedger.*`): GetObserverLedger, GetObserversWithMiningEvents,
//!   and observer volume mining tracking.
//! - `MN-16`: In-space and structure compression & decompression (`inSpaceCompressionMgr.*`,
//!   `structureCompressionMgr.*`): CompressItemInSpace, CompressItemInStructure, DecompressGasInStructure,
//!   GetMyGasDecompressionEfficiency.
//! - `MN-18`: Career goal mining progression verified strictly from mining ledger entries.

#![forbid(unsafe_code)]

use crate::router::{NotificationTarget, ServerContext};
use eve_db::{
    AutoMoonMinerRecord, InventoryFlag, MoonExtractionRecord,
};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, ItemQty, PyRep};
use eve_sde::classification::{
    classify_owner, classify_system, is_high_sec_system, OwnerKind, SystemClass,
};
use eve_sde::{SdeRegistry, TypeId};
use glam::DVec3;
use std::collections::HashMap;

/// Resolves the nearest SDE moon celestial (`group_id == 8`) in `solar_system_id` to `pos`.
pub(crate) fn resolve_structure_moon_id(sde: &eve_sde::SdeRegistry, solar_system_id: u32, pos: [f64; 3]) -> Option<i64> {
    sde.celestials_in_system(solar_system_id).into_iter().filter(|c| c.group_id == 8).min_by(|a, b| {
        let da = (a.position.x - pos[0]).powi(2) + (a.position.y - pos[1]).powi(2) + (a.position.z - pos[2]).powi(2);
        let db = (b.position.x - pos[0]).powi(2) + (b.position.y - pos[1]).powi(2) + (b.position.z - pos[2]).powi(2);
        da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
    }).map(|c| c.celestial_id)
}

pub(crate) fn structure_has_online_moon_drill(snap: &eve_db::WorldStateSnapshot, structure_id: i64) -> bool {
    let Some(st) = snap.structures.get(&structure_id) else {
        return false;
    };
    if !crate::services::station_structure::structure_lifecycle::is_operational(&st.state)
        || matches!(
            st.state.as_str(),
            "HullReinforce" | "HullReinforced" | "Unanchored" | "Offline"
        )
        || !st.quantum_core_installed
        || st.fuel_blocks == 0
    {
        return false;
    }
    snap.items.values().any(|it| {
        it.location_id == structure_id
            && it.type_id == 45009
            && it.flag != InventoryFlag::Hangar
            && (it.flag.is_service_slot() || matches!(it.flag as u16, 11..=34))
            && snap.module_online_states.get(&it.item_id).copied().unwrap_or(false)
    })
}

fn moon_ores_restricted_to_r4(sde: &eve_sde::SdeRegistry, solar_system_id: u32) -> bool {
    matches!(
        classify_system(sde, solar_system_id),
        SystemClass::HighSec
            | SystemClass::Wormhole(_)
            | SystemClass::Abyssal
            | SystemClass::Void
    )
}

/// Deterministically derives a 3-ore moon composition from SDE moon ore groups (`1884`, `1920..=1923`)
/// keyed by `solar_system_id` security band and the SDE `moon_id`.
pub(crate) fn derive_moon_ores_from_sde(sde: &eve_sde::SdeRegistry, solar_system_id: u32, moon_id: i64) -> Vec<(TypeId, f64)> {
    let (_, _, is_shattered, _) = crate::services::space_destiny::space_docking_cloaking::system_wormhole_profile_sde(sde, solar_system_id);
    let is_pochven = sde.solar_systems.get(&solar_system_id).is_some_and(|s| s.region_id == 10_000_070);
    if is_shattered || is_pochven || solar_system_id == 30_100_000 {
        return Vec::new();
    }
    let restrict_to_r4 = moon_ores_restricted_to_r4(sde, solar_system_id);
    let is_base_moon_ore = |t: &eve_sde::InvType| -> bool {
        t.published && !["Compressed", "Brimful", "Bountiful", "Shining", "Glistening", "Glowing", "Twinkling", "Shimmering", "Resplendent", "Sparkling", "Dazzling", "Lavish"].iter().any(|p| t.name.contains(p))
    };
    let mut base_moon_ores: Vec<TypeId> = sde.types.values()
        .filter(|t| (if restrict_to_r4 { t.group_id == 1884 } else { matches!(t.group_id, 1884 | 1920..=1923) }) && is_base_moon_ore(t))
        .map(|t| t.type_id).collect();
    base_moon_ores.sort_unstable();
    if base_moon_ores.len() < 3 {
        return vec![(45492, 0.40), (45490, 0.35), (45494, 0.25)];
    }
    let h = (moon_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut idx0 = (h as usize) % base_moon_ores.len();
    if !restrict_to_r4 {
        let higher_ores: Vec<usize> = base_moon_ores.iter().enumerate()
            .filter(|(_, &tid)| sde.types.get(&tid).is_some_and(|t| matches!(t.group_id, 1920..=1923)))
            .map(|(i, _)| i).collect();
        if !higher_ores.is_empty() { idx0 = higher_ores[(h as usize) % higher_ores.len()]; }
    }
    let idx1 = ((h >> 16) as usize % (base_moon_ores.len() - 1) + idx0 + 1) % base_moon_ores.len();
    let mut idx2 = ((h >> 32) as usize) % base_moon_ores.len();
    while idx2 == idx0 || idx2 == idx1 { idx2 = (idx2 + 1) % base_moon_ores.len(); }
    let w0 = 35 + ((h >> 40) % 15) as u32;
    let w1 = 25 + ((h >> 48) % 15) as u32;
    let w2 = 100u32.saturating_sub(w0 + w1);
    vec![(base_moon_ores[idx0], (w0 as f64) / 100.0), (base_moon_ores[idx1], (w1 as f64) / 100.0), (base_moon_ores[idx2], (w2 as f64) / 100.0)]
}

fn find_improved_variant(sde: &eve_sde::SdeRegistry, base_ore_tid: TypeId) -> TypeId {
    let Some(base_t) = sde.types.get(&base_ore_tid) else { return base_ore_tid; };
    sde.types.values().find(|t| {
        t.published && t.group_id == base_t.group_id && t.type_id != base_ore_tid && !t.name.contains("Compressed")
            && t.name.ends_with(&base_t.name)
            && ["Brimful ", "Bountiful ", "Replete ", "Copious ", "Lavish "].iter().any(|p| t.name.starts_with(p))
    }).map(|t| t.type_id).unwrap_or(base_ore_tid)
}

fn find_jackpot_variant(sde: &eve_sde::SdeRegistry, base_ore_tid: TypeId) -> TypeId {
    let Some(base_t) = sde.types.get(&base_ore_tid) else { return base_ore_tid; };
    sde.types.values().find(|t| {
        t.published && t.group_id == base_t.group_id && t.type_id != base_ore_tid && !t.name.contains("Compressed")
            && t.name.ends_with(&base_t.name)
            && ["Glistening ", "Glowing ", "Twinkling ", "Shimmering ", "Shining ", "Resplendent ", "Sparkling ", "Dazzling "].iter().any(|p| t.name.starts_with(p))
    }).map(|t| t.type_id).unwrap_or(base_ore_tid)
}

/// Computes the auto-fracture delay after chunk arrival (default 3h = 10,800s, modified by refinery rigs).
fn compute_auto_fracture_delay_secs(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
) -> u64 {
    let mut bonus_pct = 0.0_f64;
    for it in snap.items.values() {
        if it.location_id == structure_id
            && matches!(
                it.flag,
                InventoryFlag::RigSlot0 | InventoryFlag::RigSlot1 | InventoryFlag::RigSlot2
            )
        {
            if let Some(rig_t) = sde.types.get(&it.type_id) {
                let attr_bonus = rig_t
                    .default_attributes
                    .get(&2707)
                    .copied()
                    .unwrap_or(0.0);
                bonus_pct += attr_bonus.max(0.0);
            }
        }
    }
    (10_800.0 * (1.0 + bonus_pct / 100.0)).round() as u64
}

fn build_moon_chunk_asteroids(
    sde: &eve_sde::SdeRegistry,
    snap: &mut eve_db::WorldStateSnapshot,
    structure_id: i64,
    sys_id: u32,
    st_pos: [f64; 3],
    base_ores: &[(TypeId, f64)],
    total_chunk_volume_m3: f64,
    is_jackpot: bool,
) -> (Vec<i64>, Vec<(i64, TypeId, u64, f64, DVec3)>) {
    let base_pos = DVec3::new(st_pos[0], st_pos[1], st_pos[2]);
    let mut spawned_specs = Vec::new();
    let mut spawned_ids = Vec::new();
    let mut slot_idx = 0usize;

    for &(base_tid, frac) in base_ores {
        let variants: Vec<(TypeId, f64)> = if is_jackpot {
            vec![(find_jackpot_variant(sde, base_tid), frac)]
        } else {
            let imp_tid = find_improved_variant(sde, base_tid);
            vec![(base_tid, frac * 0.5), (imp_tid, frac * 0.5)]
        };
        for (ore_tid, slice_frac) in variants {
            let uvol = sde
                .types
                .get(&ore_tid)
                .map(|t| t.volume.max(0.1))
                .unwrap_or(10.0);
            let units = (((total_chunk_volume_m3 * slice_frac) / uvol).round() as u64).max(1);
            snap.next_entity_id += 1;
            let ast_id = 950_000_000 + snap.next_entity_id;
            let offset = DVec3::new(
                (slot_idx as f64 + 1.0) * 3_500.0,
                (slot_idx as f64) * 2_000.0,
                -(slot_idx as f64 + 1.0) * 3_000.0,
            );
            slot_idx += 1;
            let pos = base_pos + offset;
            snap.asteroids.insert(
                ast_id,
                eve_db::AsteroidRecord {
                    asteroid_id: ast_id,
                    solar_system_id: sys_id,
                    belt_id: structure_id,
                    type_id: ore_tid,
                    quantity: units as i64,
                    initial_quantity: units as i64,
                    position: (pos.x, pos.y, pos.z),
                    radius: 60.0,
                },
            );
            spawned_ids.push(ast_id);
            spawned_specs.push((ast_id, ore_tid, units, uvol, pos));
        }
    }
    (spawned_ids, spawned_specs)
}

async fn spawn_moon_asteroid_balls(
    ctx: &ServerContext,
    sys_id: u32,
    spawned_specs: Vec<(i64, TypeId, u64, f64, DVec3)>,
) -> Vec<PyRep> {
    let handle_opt = ctx.systems.get_handle(sys_id);
    let mut ore_tids = Vec::with_capacity(spawned_specs.len());
    for (ast_id, ore_tid, units, uvol, pos) in spawned_specs {
        ore_tids.push(PyRep::Integer(ore_tid as i64));
        let Some(ref handle) = handle_opt else {
            continue;
        };
        let ball = Ball {
            id: ast_id, type_id: ore_tid, position: pos, velocity: DVec3::ZERO,
            max_velocity: 0.0, inertia: 1.0, mass: 50_000.0, radius: 60.0,
            speed_fraction: 0.0, mode: MovementMode::Stop,
        };
        // Keep `AsteroidState.belt_id = 0` so finite moon ore never registers in `asteroid_templates`
        // for 11:00 UTC SDE belt downtime respawn; SQLite observer ledgers read `AsteroidRecord.belt_id`.
        let ast_state = crate::system_actor::AsteroidState {
            asteroid_id: ast_id, belt_id: 0, type_id: ore_tid,
            initial_units: units, remaining_units: units, unit_volume: uvol,
            depleted: false, respawn_at_tick: None,
        };
        let _ = handle.spawn_asteroid(ast_state, ball).await;
    }
    ore_tids
}

fn record_fractured_moon_field(
    snap: &mut eve_db::WorldStateSnapshot,
    structure_id: i64,
    sys_id: u32,
    decay_unix: u64,
    asteroid_ids: Vec<i64>,
) {
    if asteroid_ids.is_empty() {
        return;
    }
    let fields = &mut snap.mining_and_ess_state.moon_fractured_fields;
    if !fields.iter().any(|(_, _, d, ids)| *d == decay_unix && *ids == asteroid_ids) {
        fields.push((structure_id, sys_id, decay_unix, asteroid_ids));
    }
}

fn resolve_moon_structure_id(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
    kwargs: &HashMap<String, PyRep>,
) -> Option<i64> {
    args.first()
        .and_then(|a| a.as_i64())
        .or_else(|| kwargs.get("structureID").and_then(|v| v.as_i64()))
        .or(session.structure_id)
        .or(session.station_id)
        .or_else(|| {
            session
                .ship_id
                .filter(|sid| ctx.db.with_snapshot(|snap| snap.structures.contains_key(sid)))
        })
        .or_else(|| {
            session.character_id.and_then(|cid| {
                ctx.db.with_snapshot(|snap| {
                    snap.characters
                        .get(&cid)
                        .and_then(|c| c.structure_id.or(c.station_id))
                        .filter(|sid| snap.structures.contains_key(sid))
                })
            })
        })
}

/// Server-driven moon extraction auto-fracture (3h after `chunk_arrival_unix`) and 48h fractured
/// asteroid field decay tick (`plan:MN-13`, `R-MN13-LAZY-LEAK`).
pub async fn tick_all_moon_extractions(ctx: &ServerContext) {
    let now = ctx.now_unix();
    let has_work = ctx.db.with_snapshot(|snap| {
        snap.mining_and_ess_state
            .moon_fractured_fields
            .iter()
            .any(|(_, _, decay_unix, _)| now >= *decay_unix)
            || snap.moon_extractions.iter().any(|(&structure_id, ext)| {
                if !snap.structures.contains_key(&structure_id) {
                    return false;
                }
                if ext.status != "Cancelled" && ext.status != "Decayed" && now >= ext.natural_decay_unix {
                    return true;
                }
                if ext.status == "Started" || ext.status == "Ready" {
                    let delay_secs = compute_auto_fracture_delay_secs(&ctx.sde, snap, structure_id);
                    now >= ext.chunk_arrival_unix.saturating_add(delay_secs)
                        && now < ext.natural_decay_unix
                } else {
                    false
                }
            })
    });
    if !has_work {
        return;
    }
    let (decayed_balls, auto_fractures) = ctx.db.with_mut_snapshot(|snap| {
        let mut decayed: Vec<(u32, Vec<i64>)> = Vec::new();
        let mut active_fields = Vec::new();
        for (sid, sys_id, decay_unix, ids) in std::mem::take(&mut snap.mining_and_ess_state.moon_fractured_fields) {
            if now >= decay_unix {
                for &aid in &ids {
                    snap.asteroids.remove(&aid);
                }
                decayed.push((sys_id, ids));
            } else {
                active_fields.push((sid, sys_id, decay_unix, ids));
            }
        }
        snap.mining_and_ess_state.moon_fractured_fields = active_fields;

        let struct_ids: Vec<i64> = snap.moon_extractions.keys().copied().collect();
        let mut auto_list = Vec::new();
        for structure_id in struct_ids {
            let Some(st) = snap.structures.get(&structure_id) else { continue; };
            let (sys_id, st_pos, owner_corp) = (st.solar_system_id, st.position, st.owner_corp_id);
            let delay_secs = compute_auto_fracture_delay_secs(&ctx.sde, snap, structure_id);
            let Some(ext) = snap.moon_extractions.get(&structure_id).cloned() else { continue; };

            if ext.status != "Cancelled" && now >= ext.natural_decay_unix {
                if let Some(ext_mut) = snap.moon_extractions.get_mut(&structure_id) {
                    let ids = std::mem::take(&mut ext_mut.spawned_asteroid_ids);
                    for &aid in &ids {
                        snap.asteroids.remove(&aid);
                    }
                    ext_mut.status = "Decayed".into();
                    if !ids.is_empty() {
                        decayed.push((sys_id, ids));
                    }
                }
                continue;
            }

            if (ext.status == "Started" || ext.status == "Ready")
                && now >= ext.chunk_arrival_unix.saturating_add(delay_secs)
                && now < ext.natural_decay_unix
            {
                let base_ores = if ext.moon_ores.is_empty() {
                    derive_moon_ores_from_sde(&ctx.sde, sys_id, ext.moon_id)
                } else {
                    ext.moon_ores.clone()
                };
                let (moon_id, start_ts, arr_ts, dec_ts) = (
                    ext.moon_id,
                    ext.extraction_start_unix,
                    ext.chunk_arrival_unix,
                    ext.natural_decay_unix,
                );
                let duration_secs = arr_ts.saturating_sub(start_ts).max(518_400);
                let total_chunk_volume_m3 = (duration_secs as f64 / 3600.0) * 30_000.0;
                let (spawned_ids, spawned_specs) = build_moon_chunk_asteroids(
                    &ctx.sde, snap, structure_id, sys_id, st_pos, &base_ores, total_chunk_volume_m3, false,
                );
                record_fractured_moon_field(snap, structure_id, sys_id, dec_ts, spawned_ids.clone());
                if let Some(ext_mut) = snap.moon_extractions.get_mut(&structure_id) {
                    ext_mut.status = "Fractured".into();
                    ext_mut.auto_fracture = true;
                    ext_mut.spawned_asteroid_ids = spawned_ids;
                }
                let update_rep = PyRep::keyval([
                    ("structureID", PyRep::Integer(structure_id)),
                    ("moonID", PyRep::Integer(moon_id)),
                    ("extractionStartTime", PyRep::Integer(start_ts as i64)),
                    ("chunkArrivalTime", PyRep::Integer(arr_ts as i64)),
                    ("naturalDecayTime", PyRep::Integer(dec_ts as i64)),
                    ("status", PyRep::String("Fractured".into())),
                    ("autoFractured", PyRep::Bool(true)),
                    ("readyToFracture", PyRep::Bool(true)),
                ]);
                auto_list.push((structure_id, sys_id, owner_corp, update_rep, spawned_specs));
            }
        }
        (decayed, auto_list)
    });

    for (sys_id, ids) in decayed_balls {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            for aid in ids {
                let _ = handle.remove_ball(aid).await;
            }
        }
    }
    for (_structure_id, sys_id, owner_corp, update_rep, spawned_specs) in auto_fractures {
        let _ = spawn_moon_asteroid_balls(ctx, sys_id, spawned_specs).await;
        ctx.emit_typed(
            NotificationTarget::Corporation(owner_corp),
            crate::router::notify_registry::OnMoonExtractionUpdate {
                extraction: Some(update_rep),
            },
        );
    }
}

#[path = "mining_compression.rs"]
pub mod mining_compression;
pub use mining_compression::*;


use crate::router::rpc_registry::{rpc_entry, RpcBoxFuture, RpcDispatchHandler, RpcEntry};

fn dispatch_rpc<'a>(
    ctx: &'a ServerContext,
    session: &'a mut SessionState,
    service: &'a str,
    method: &'a str,
    args: &'a [PyRep],
    kwargs: &'a HashMap<String, PyRep>,
) -> RpcBoxFuture<'a> {
    Box::pin(handle(ctx, session, service, method, args, kwargs))
}

pub const RPCS: &[RpcEntry] = &[
    rpc_entry("moonExtractions", "StartNewExtraction", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("moonExtractions", "CancelExtraction", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("moonExtractions", "FractureChunkWithStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("moonExtractions", "GetExtractionsForCorp", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("moonExtractions", "GetMoonResourcesForStructure", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("moonExtractions", "GetExtractionAndEventIDFromStructureID", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("autoMoonMining", "RequestMiningDetails", RpcDispatchHandler::Async(dispatch_rpc)),
    rpc_entry("autoMoonMining", "RequestMiningCycleOutput", RpcDispatchHandler::Async(dispatch_rpc)),
];

pub async fn handle(
    ctx: &ServerContext,
    session: &mut SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
    _kwargs: &HashMap<String, PyRep>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    match (service, method) {
        // ====================================================================
        // MN-13: Moon Extractions Lifecycle (moonExtractions.*)
        // ====================================================================
        ("moonExtractions", "StartNewExtraction") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let sess_struct_id = resolve_moon_structure_id(ctx, session, &[], _kwargs);
            let (structure_id, explicit_dur) = if args.len() >= 2 {
                (args.first().and_then(|a| a.as_i64()), args.get(1).and_then(|a| a.as_i64()))
            } else if let Some(arg0) = args.first().and_then(|a| a.as_i64()) {
                let arg0_is_known_struct = ctx.db.with_snapshot(|snap| snap.structures.contains_key(&arg0));
                if !arg0_is_known_struct && sess_struct_id.is_some() && arg0 < 100_000_000 {
                    (sess_struct_id, Some(arg0))
                } else {
                    (Some(arg0), None)
                }
            } else {
                (
                    sess_struct_id,
                    _kwargs
                        .get("duration")
                        .or_else(|| _kwargs.get("extractionLength"))
                        .and_then(|v| v.as_i64()),
                )
            };
            let Some(structure_id) = structure_id else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "StartNewExtraction requires structureID".into(),
                    client_error: None,
                }));
            };

            // Server-authoritative extraction timings (`docs/eve-wiki/Moon_mining.md:107-112`):
            // duration must be in 6d..=56d (`518_400..=4_838_400` seconds, default 6d = 518,400s),
            // natural decay window fixed at 48h (172,800s) after chunk arrival.
            let now = ctx.now_unix();
            let duration_secs = match explicit_dur {
                Some(raw_dur) => {
                    let secs = if raw_dur > now as i64 {
                        (raw_dur as u64).saturating_sub(now)
                    } else if raw_dur > 0 {
                        raw_dur as u64
                    } else {
                        0
                    };
                    if !(518_400..=4_838_400).contains(&secs) {
                        return Some(Err(BridgeRpcError {
                            code: "InvalidExtractionDuration".into(),
                            message: format!(
                                "Moon extraction duration must be between 6 days (518400s) and 56 days (4838400s), got {secs}s"
                            ),
                            client_error: None,
                        }));
                    }
                    secs
                }
                None => 518_400,
            };
            let start_time = now;
            let arrival_time = start_time + duration_secs;
            let decay_time = arrival_time + 172_800;

            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(st) = snap.structures.get(&structure_id) else {
                    return Err(BridgeRpcError {
                        code: "StructureNotFound".into(),
                        message: format!("Structure {structure_id} not found"),
                        client_error: None,
                    });
                };

                let caller_corp = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .unwrap_or(0);
                if st.owner_corp_id != caller_corp
                    || !mining_compression::caller_has_structure_extraction_role(
                        snap,
                        char_id,
                        caller_corp,
                        now,
                    )
                {
                    return Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: format!(
                            "Character {char_id} (corp {caller_corp}) lacks permissions on structure {structure_id} (corp {})",
                            st.owner_corp_id
                        ),
                        client_error: None,
                    });
                }
                if !matches!(st.type_id, 35835 | 35836) {
                    return Err(BridgeRpcError {
                        code: "InvalidStructureType".into(),
                        message: format!(
                            "Moon extraction requires an Athanor (35835) or Tatara (35836) refinery, got structure type {}",
                            st.type_id
                        ),
                        client_error: None,
                    });
                }
                if !structure_has_online_moon_drill(snap, structure_id) {
                    return Err(BridgeRpcError {
                        code: "StructureServiceOffline".into(),
                        message: "Refinery must be operational with a Quantum Core, fuel blocks, and an online Standup Moon Drill I (45009)".into(),
                        client_error: None,
                    });
                }

                let st_sys_id = st.solar_system_id;
                if let Some((prev_decay, prev_ids)) = snap.moon_extractions.get(&structure_id).map(|e| {
                    let is_active = (e.status == "Started" || e.status == "Ready") && now < e.natural_decay_unix;
                    if is_active {
                        return Err(BridgeRpcError {
                            code: "ExtractionAlreadyActive".into(),
                            message: format!("Structure {structure_id} already has an active moon extraction in state {}", e.status),
                            client_error: None,
                        });
                    }
                    Ok((e.natural_decay_unix, e.spawned_asteroid_ids.clone()))
                }).transpose()? {
                    if !prev_ids.is_empty() {
                        record_fractured_moon_field(snap, structure_id, st_sys_id, prev_decay, prev_ids);
                    }
                }
                let st = snap.structures.get(&structure_id).unwrap();

                let Some(moon_id) = resolve_structure_moon_id(&ctx.sde, st.solar_system_id, st.position) else {
                    return Err(BridgeRpcError {
                        code: "NoMoonInSystem".into(),
                        message: format!("No SDE moon celestial found in system {}", st.solar_system_id),
                        client_error: None,
                    });
                };

                let moon_ores = derive_moon_ores_from_sde(&ctx.sde, st.solar_system_id, moon_id);

                let max_cal_id = snap.calendar_events.keys().copied().max().unwrap_or(0);
                snap.next_entity_id = snap.next_entity_id.max(max_cal_id) + 1;
                let event_id = snap.next_entity_id;
                let moon_name = ctx
                    .sde
                    .celestials_in_system(st.solar_system_id)
                    .into_iter()
                    .find(|c| c.celestial_id == moon_id)
                    .map(|c| c.name)
                    .unwrap_or_else(|| format!("Moon {moon_id}"));
                let st_name = st.name.clone();
                let st_corp = st.owner_corp_id;
                let arrival_ft = (arrival_time as i64 + 11_644_473_600) * 10_000_000;
                // DERIVED: automated calendar event duration in minutes equals the natural decay window (`ASTEROID_DECAY_DURATION = 172_800s = 2880m`).
                let decay_mins = ((decay_time.saturating_sub(arrival_time)) / 60) as i64;
                let ev_title = format!("Moon Extraction Ready: {moon_name} ({st_name})");
                let ev_desc = format!(
                    "Automated moon extraction chunk arrival at {st_name} orbiting {moon_name}"
                );
                snap.calendar_events.insert(
                    event_id,
                    eve_db::CalendarEventRecord {
                        event_id,
                        owner_id: st_corp,
                        creator_id: char_id,
                        event_date_time: arrival_ft,
                        duration: decay_mins,
                        importance: 1,
                        title: ev_title.clone(),
                        description: ev_desc.clone(),
                        scope: "Automated".into(),
                        responses: HashMap::new(),
                        is_deleted: false,
                    },
                );

                let record = MoonExtractionRecord {
                    structure_id,
                    moon_id,
                    extraction_start_unix: start_time,
                    chunk_arrival_unix: arrival_time,
                    natural_decay_unix: decay_time,
                    status: "Started".into(),
                    auto_fracture: false,
                    event_id,
                    moon_ores: moon_ores.clone(),
                    spawned_asteroid_ids: Vec::new(),
                };

                snap.moon_extractions.insert(structure_id, record);
                Ok((structure_id, moon_id, start_time, arrival_time, decay_time, event_id, moon_ores, st_corp, arrival_ft, decay_mins, ev_title, ev_desc))
            });

            match res {
                Ok((s_id, m_id, st, arr, dec, ev_id, ores, st_corp, arrival_ft, decay_mins, ev_title, ev_desc)) => {
                    {
                        let mut s = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner());
                        s.next_id = s.next_id.max(ev_id);
                        s.calendar_events.insert(
                            ev_id,
                            crate::services::fleet_social::fleet_social_persistence::CalendarEventState {
                                event_id: ev_id, owner_id: st_corp, creator_id: char_id,
                                event_date_time: arrival_ft, duration: decay_mins, importance: 1,
                                title: ev_title.clone(), description: ev_desc,
                                _scope: "Automated".into(), responses: HashMap::new(), is_deleted: false,
                            },
                        );
                    }
                    crate::services::fleet_social::persist_social_state(ctx);
                    ctx.emit_typed(
                        NotificationTarget::Corporation(st_corp),
                        crate::router::notify_registry::OnNewCalendarEvent {
                            event_id: ev_id,
                            owner_id: st_corp,
                            event_date_time: eve_db::clock::WallFileTime::from_ticks(arrival_ft),
                            event_duration: decay_mins,
                            event_title: ev_title.clone(),
                            importance: 1,
                            auto_event_type: 1,
                            do_blink: true,
                        },
                    );
                    let chunk_vol_m3 = ((arr.saturating_sub(st)) as f64 / 3600.0) * 30_000.0;
                    let ore_list: Vec<PyRep> = ores
                        .into_iter()
                        .map(|(tid, pct)| {
                            PyRep::keyval([
                                ("typeID", PyRep::Integer(tid as i64)),
                                ("yield", PyRep::Real(pct)),
                                ("volumeM3", PyRep::Real(chunk_vol_m3 * pct)),
                            ])
                        })
                        .collect();

                    let reply = PyRep::keyval([
                        ("structureID", PyRep::Integer(s_id)),
                        ("moonID", PyRep::Integer(m_id)),
                        ("extractionStartTime", PyRep::Integer(st as i64)),
                        ("chunkArrivalTime", PyRep::Integer(arr as i64)),
                        ("naturalDecayTime", PyRep::Integer(dec as i64)),
                        ("chunkVolumeM3", PyRep::Real(chunk_vol_m3)),
                        ("status", PyRep::String("Started".into())),
                        ("eventID", PyRep::Integer(ev_id)),
                        ("readyToFracture", PyRep::Bool(false)),
                        ("moonOres", PyRep::List(ore_list)),
                    ]);
                    ctx.emit_typed(
                        NotificationTarget::Corporation(st_corp),
                        crate::router::notify_registry::OnMoonExtractionUpdate {
                            extraction: Some(reply.clone()),
                        },
                    );
                    Some(Ok(reply))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("moonExtractions", "CancelExtraction") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let Some(structure_id) = resolve_moon_structure_id(ctx, session, args, _kwargs) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "CancelExtraction requires structureID".into(),
                    client_error: None,
                }));
            };

            let now = ctx.now_unix();
            let res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(st) = snap.structures.get(&structure_id) else {
                    return Err(BridgeRpcError {
                        code: "StructureNotFound".into(),
                        message: format!("Structure {structure_id} not found"),
                        client_error: None,
                    });
                };
                let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                if st.owner_corp_id != caller_corp
                    || !mining_compression::caller_has_structure_extraction_role(
                        snap,
                        char_id,
                        caller_corp,
                        now,
                    )
                {
                    return Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: "Character lacks permission to cancel extraction".into(),
                        client_error: None,
                    });
                }
                let Some(ext) = snap.moon_extractions.get_mut(&structure_id) else {
                    return Err(BridgeRpcError {
                        code: "NoActiveExtraction".into(),
                        message: format!("No active moon extraction on structure {structure_id}"),
                        client_error: None,
                    });
                };
                if ext.status != "Started" && ext.status != "Ready" {
                    return Err(BridgeRpcError {
                        code: "CannotCancelExtraction".into(),
                        message: format!("Cannot cancel moon extraction in status {}", ext.status),
                        client_error: None,
                    });
                }
                let ev_id = ext.event_id;
                let arrival_ft = (ext.chunk_arrival_unix as i64 + 11_644_473_600) * 10_000_000;
                ext.status = "Cancelled".into();
                if let Some(cev) = snap.calendar_events.get_mut(&ev_id) {
                    cev.is_deleted = true;
                }
                Ok((ev_id, caller_corp, arrival_ft))
            });

            match res {
                Ok((ev_id, caller_corp, arrival_ft)) => {
                    if let Some(cev) = ctx.social_extras.lock().unwrap_or_else(|e| e.into_inner()).calendar_events.get_mut(&ev_id) {
                        cev.is_deleted = true;
                    }
                    crate::services::fleet_social::persist_social_state(ctx);
                    ctx.emit_typed(
                        NotificationTarget::Corporation(caller_corp),
                        crate::router::notify_registry::OnRemoveCalendarEvent {
                            event_id: ev_id,
                            event_date_time: eve_db::clock::WallFileTime::from_ticks(arrival_ft),
                            is_deleted: true,
                        },
                    );
                    ctx.emit_typed(
                        NotificationTarget::Corporation(caller_corp),
                        crate::router::notify_registry::OnMoonExtractionUpdate { extraction: None },
                    );
                    Some(Ok(PyRep::Bool(true)))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("moonExtractions", "FractureChunkWithStructure") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let Some(structure_id) = resolve_moon_structure_id(ctx, session, args, _kwargs) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "FractureChunkWithStructure requires structureID".into(),
                    client_error: None,
                }));
            };

            let now = ctx.now_unix();
            // DERIVED: 15% jackpot probability roll via deterministic seeded/CSPRNG `ctx.mechanic_rng`
            let is_jackpot = ctx.mechanic_rng.try_unit_f64().unwrap_or(0.5) < 0.15;

            let commit_res = ctx.db.try_with_mut_snapshot(|snap| {
                let Some(st) = snap.structures.get(&structure_id) else {
                    return Err(BridgeRpcError {
                        code: "StructureNotFound".into(),
                        message: format!("Structure {structure_id} not found"),
                        client_error: None,
                    });
                };
                let (sys_id, st_pos, owner_corp_id) = (st.solar_system_id, st.position, st.owner_corp_id);

                let caller_corp = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
                if owner_corp_id != caller_corp
                    || !mining_compression::caller_has_structure_extraction_role(
                        snap,
                        char_id,
                        caller_corp,
                        now,
                    )
                {
                    return Err(BridgeRpcError {
                        code: "AccessDenied".into(),
                        message: "Character lacks corporation permission to fracture chunk".into(),
                        client_error: None,
                    });
                }
                if !structure_has_online_moon_drill(snap, structure_id) {
                    return Err(BridgeRpcError {
                        code: "StructureServiceOffline".into(),
                        message: "Refinery must be operational with a Quantum Core, fuel blocks, and an online Standup Moon Drill I (45009) to fracture chunk".into(),
                        client_error: None,
                    });
                }

                let Some(ext) = snap.moon_extractions.get(&structure_id) else {
                    return Err(BridgeRpcError {
                        code: "NoActiveExtraction".into(),
                        message: format!("No active extraction to fracture on structure {structure_id}"),
                        client_error: None,
                    });
                };
                if ext.status == "Fractured" {
                    return Err(BridgeRpcError {
                        code: "ExtractionAlreadyFractured".into(),
                        message: format!("Moon extraction on structure {structure_id} has already been fractured"),
                        client_error: None,
                    });
                }
                if ext.status != "Started" && ext.status != "Ready" {
                    return Err(BridgeRpcError {
                        code: "InvalidExtractionState".into(),
                        message: format!("Cannot fracture extraction in status {}", ext.status),
                        client_error: None,
                    });
                }
                if now < ext.chunk_arrival_unix {
                    return Err(BridgeRpcError {
                        code: "ChunkNotReadyToFracture".into(),
                        message: format!("Moon chunk has not yet arrived (now={now}, arrival={})", ext.chunk_arrival_unix),
                        client_error: None,
                    });
                }

                let base_ores = if ext.moon_ores.is_empty() {
                    derive_moon_ores_from_sde(&ctx.sde, sys_id, ext.moon_id)
                } else {
                    ext.moon_ores.clone()
                };

                // Moon extraction chunk volume scales linearly at 30,000 m³/hour (`docs/eve-wiki/Moon_mining.md:107-112`)
                let duration_secs = ext.chunk_arrival_unix.saturating_sub(ext.extraction_start_unix).max(518_400);
                let total_chunk_volume_m3 = (duration_secs as f64 / 3600.0) * 30_000.0;

                let (moon_id, start_ts, arr_ts, dec_ts, ev_id) = (
                    ext.moon_id,
                    ext.extraction_start_unix,
                    ext.chunk_arrival_unix,
                    ext.natural_decay_unix,
                    ext.event_id,
                );
                let (spawned_ids, spawned_specs) = build_moon_chunk_asteroids(
                    &ctx.sde, snap, structure_id, sys_id, st_pos, &base_ores, total_chunk_volume_m3, is_jackpot,
                );
                record_fractured_moon_field(snap, structure_id, sys_id, dec_ts, spawned_ids.clone());

                let ext_mut = snap.moon_extractions.get_mut(&structure_id).unwrap();
                ext_mut.status = "Fractured".into();
                ext_mut.auto_fracture = false;
                ext_mut.spawned_asteroid_ids = spawned_ids.clone();

                Ok((sys_id, owner_corp_id, spawned_ids, spawned_specs, total_chunk_volume_m3, moon_id, start_ts, arr_ts, dec_ts, ev_id))
            });

            match commit_res {
                Ok((sys_id, owner_corp_id, ast_ids, spawned_specs, total_chunk_volume_m3, moon_id, start_ts, arr_ts, dec_ts, ev_id)) => {
                    let ore_tids = spawn_moon_asteroid_balls(ctx, sys_id, spawned_specs).await;
                    let ast_id_reps: Vec<PyRep> = ast_ids.iter().map(|&id| PyRep::Integer(id)).collect();
                    let reply = PyRep::keyval([
                        ("structureID", PyRep::Integer(structure_id)),
                        ("moonID", PyRep::Integer(moon_id)),
                        ("extractionStartTime", PyRep::Integer(start_ts as i64)),
                        ("chunkArrivalTime", PyRep::Integer(arr_ts as i64)),
                        ("naturalDecayTime", PyRep::Integer(dec_ts as i64)),
                        ("eventID", PyRep::Integer(ev_id)),
                        ("readyToFracture", PyRep::Bool(false)),
                        ("autoFractured", PyRep::Bool(false)),
                        ("fractured", PyRep::Bool(true)),
                        ("status", PyRep::String("Fractured".into())),
                        ("chunkVolumeM3", PyRep::Real(total_chunk_volume_m3)),
                        ("asteroidCount", PyRep::Integer(ast_ids.len() as i64)),
                        ("asteroidIDs", PyRep::List(ast_id_reps)),
                        ("oreTypes", PyRep::List(ore_tids)),
                        ("isJackpot", PyRep::Bool(is_jackpot)),
                        ("jackpotBonus", PyRep::Real(if is_jackpot { 2.0 } else { 1.0 })),
                    ]);
                    ctx.emit_typed(
                        NotificationTarget::Corporation(owner_corp_id),
                        crate::router::notify_registry::OnMoonExtractionUpdate {
                            extraction: Some(reply.clone()),
                        },
                    );
                    Some(Ok(reply))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("moonExtractions", "GetExtractionsForCorp") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let caller_corp = ctx.db.with_snapshot(|snap| {
                snap.characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .or(session.corporation_id)
                    .unwrap_or(0)
            });
            let corp_id = args.first().and_then(|a| a.as_i64()).unwrap_or(caller_corp);
            if (corp_id <= 0 || corp_id != caller_corp) && !session.has_gm_role() {
                return Some(Err(crate::services::account_services::err(
                    "AccessDenied",
                    format!("Cannot query moon extractions for foreign corporation {corp_id}"),
                )));
            }
            let now = ctx.now_unix();
            let extractions = match ctx.db.with_snapshot(|snap| -> Result<Vec<_>, BridgeRpcError> {
                if !session.has_gm_role() {
                    if let Some(corp) = snap.corporations.get(&corp_id) {
                        if corp.ceo_id != char_id
                            && !corp.members.is_empty()
                            && !corp.members.contains(&char_id)
                        {
                            return Err(crate::services::account_services::err(
                                "AccessDenied",
                                format!("Character {char_id} is not a member of corporation {corp_id}"),
                            ));
                        }
                        let (is_ceo, eff_roles) =
                            snap.effective_corp_roles_at_db(corp_id, char_id, None, now);
                        if !is_ceo
                            && !eve_db::corp_roles::has_role(
                                eff_roles,
                                eve_db::corp_roles::ROLE_STATION_MANAGER,
                            )
                        {
                            return Err(crate::services::account_services::err(
                                "AccessDenied",
                                "Querying corporate moon extractions requires Station Manager or Director role",
                            ));
                        }
                    } else if classify_owner(&ctx.sde, corp_id) == OwnerKind::NpcCorporation {
                        return Err(crate::services::account_services::err(
                            "AccessDenied",
                            "NPC corporations cannot manage moon extractions",
                        ));
                    } else {
                        return Err(crate::services::account_services::err(
                            "AccessDenied",
                            "Querying corporate moon extractions requires Station Manager or Director role",
                        ));
                    }
                }
                Ok(snap
                    .moon_extractions
                    .values()
                    .filter(|ext| snap.structures.get(&ext.structure_id).map(|s| s.owner_corp_id == corp_id).unwrap_or(false))
                    .cloned()
                    .collect::<Vec<_>>())
            }) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let list: Vec<PyRep> = extractions
                .into_iter()
                .map(|e| {
                    let effective_status = if e.status != "Cancelled" && now >= e.natural_decay_unix {
                        "Decayed".to_string()
                    } else if e.status == "Started" && now >= e.chunk_arrival_unix {
                        "Ready".to_string()
                    } else {
                        e.status.clone()
                    };
                    let ready = effective_status == "Ready" || effective_status == "Fractured";
                    PyRep::keyval([
                        ("structureID", PyRep::Integer(e.structure_id)),
                        ("moonID", PyRep::Integer(e.moon_id)),
                        ("extractionStartTime", PyRep::Integer(e.extraction_start_unix as i64)),
                        ("chunkArrivalTime", PyRep::Integer(e.chunk_arrival_unix as i64)),
                        ("naturalDecayTime", PyRep::Integer(e.natural_decay_unix as i64)),
                        ("status", PyRep::String(effective_status)),
                        ("autoFractured", PyRep::Bool(e.auto_fracture)),
                        ("readyToFracture", PyRep::Bool(ready)),
                    ])
                })
                .collect();

            Some(Ok(PyRep::List(list)))
        }

        ("moonExtractions", "GetMoonResourcesForStructure") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(structure_id) = resolve_moon_structure_id(ctx, session, args, _kwargs) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "GetMoonResourcesForStructure requires structureID".into(),
                    client_error: None,
                }));
            };

            let struct_info = ctx.db.with_snapshot(|snap| {
                let caller_corp = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .unwrap_or(0);
                let Some(st) = snap.structures.get(&structure_id) else {
                    return Err(BridgeRpcError {
                        code: "StructureNotFound".into(),
                        message: format!("Structure {structure_id} not found"),
                        client_error: None,
                    });
                };
                if st.owner_corp_id != caller_corp {
                    return Err(BridgeRpcError {
                        code: "NotStructureOwnerCorp".into(),
                        message: format!(
                            "Character {char_id} (corp {caller_corp}) does not belong to structure {structure_id} owner corp {}",
                            st.owner_corp_id
                        ),
                        client_error: None,
                    });
                }
                let existing_moon = snap.moon_extractions.get(&structure_id).map(|e| e.moon_id);
                Ok((st.solar_system_id, st.position, existing_moon))
            });
            let (sys_id, pos, existing_moon) = match struct_info {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(moon_id) = existing_moon.or_else(|| resolve_structure_moon_id(&ctx.sde, sys_id, pos)) else {
                return Some(Err(BridgeRpcError {
                    code: "NoMoonInSystem".into(),
                    message: format!("No SDE moon celestial found in system {sys_id}"),
                    client_error: None,
                }));
            };

            let resources = derive_moon_ores_from_sde(&ctx.sde, sys_id, moon_id);

            let list: Vec<PyRep> = resources
                .into_iter()
                .map(|(tid, frac)| {
                    let name = ctx
                        .sde
                        .types
                        .get(&tid)
                        .map(|t| t.name.clone())
                        .unwrap_or_else(|| format!("Type {tid}"));
                    PyRep::keyval([
                        ("typeID", PyRep::Integer(tid as i64)),
                        ("oreName", PyRep::String(name)),
                        ("yield", PyRep::Real(frac)),
                        ("moonID", PyRep::Integer(moon_id)),
                    ])
                })
                .collect();

            Some(Ok(PyRep::List(list)))
        }

        ("moonExtractions", "GetExtractionAndEventIDFromStructureID") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            let Some(structure_id) = resolve_moon_structure_id(ctx, session, args, _kwargs) else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "GetExtractionAndEventIDFromStructureID requires structureID".into(),
                    client_error: None,
                }));
            };

            let now = ctx.now_unix();
            let check_res = ctx.db.with_snapshot(|snap| {
                let caller_corp = snap
                    .characters
                    .get(&char_id)
                    .map(|c| c.corporation_id)
                    .unwrap_or(0);
                if let Some(st) = snap.structures.get(&structure_id) {
                    if st.owner_corp_id != caller_corp {
                        return Err(BridgeRpcError {
                            code: "NotStructureOwnerCorp".into(),
                            message: format!(
                                "Character {char_id} (corp {caller_corp}) does not belong to structure {structure_id} owner corp {}",
                                st.owner_corp_id
                            ),
                            client_error: None,
                        });
                    }
                } else {
                    return Err(BridgeRpcError {
                        code: "StructureNotFound".into(),
                        message: format!("Structure {structure_id} not found"),
                        client_error: None,
                    });
                }
                let d = compute_auto_fracture_delay_secs(&ctx.sde, snap, structure_id);
                Ok((snap.moon_extractions.get(&structure_id).cloned(), d))
            });
            let (ext, delay_secs) = match check_res {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            if let Some(e) = ext {
                let effective_status = if e.status != "Cancelled" && now >= e.natural_decay_unix {
                    "Decayed".to_string()
                } else if e.status == "Started" && now >= e.chunk_arrival_unix {
                    "Ready".to_string()
                } else {
                    e.status
                };
                let active_count = if effective_status == "Decayed" {
                    0
                } else {
                    e.spawned_asteroid_ids.len() as i64
                };
                let ast_id_reps: Vec<PyRep> = e
                    .spawned_asteroid_ids
                    .iter()
                    .map(|&id| PyRep::Integer(id))
                    .collect();
                let extraction_kv = PyRep::keyval([
                    ("structureID", PyRep::Integer(e.structure_id)),
                    ("moonID", PyRep::Integer(e.moon_id)),
                    ("extractionStartTime", PyRep::Integer(e.extraction_start_unix as i64)),
                    ("chunkArrivalTime", PyRep::Integer(e.chunk_arrival_unix as i64)),
                    ("autoFractureTime", PyRep::Integer(e.chunk_arrival_unix.saturating_add(delay_secs) as i64)),
                    ("naturalDecayTime", PyRep::Integer(e.natural_decay_unix as i64)),
                    ("status", PyRep::String(effective_status)),
                    ("autoFractured", PyRep::Bool(e.auto_fracture)),
                    ("eventID", PyRep::Integer(e.event_id)),
                    ("activeAsteroidCount", PyRep::Integer(active_count)),
                    ("asteroidIDs", PyRep::List(ast_id_reps)),
                ]);
                Some(Ok(PyRep::Tuple(vec![
                    extraction_kv,
                    PyRep::Integer(e.event_id),
                ])))
            } else {
                Some(Ok(PyRep::Tuple(vec![PyRep::None, PyRep::None])))
            }
        }

        // ====================================================================
        // MN-14: Auto Moon Mining Service (autoMoonMining.*)
        // ====================================================================
        ("autoMoonMining", "RequestMiningDetails") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let Some(structure_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| _kwargs.get("structureID").and_then(|v| v.as_i64()))
            else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "RequestMiningDetails requires structureID".into(),
                    client_error: None,
                }));
            };

            let fuel_per_cycle = metenox_fuel_per_cycle(&ctx.sde);
            let gas_per_cycle: u32 = METENOX_MAGMATIC_GAS_PER_CYCLE;
            let now = ctx.now_unix();

            // Read-only query (`R73 P2-4`, `R-MN14-FALSE`): never mutate `snap.auto_moon_miners` on `RequestMiningDetails`.
            let res = ctx.db.with_snapshot(|snap| {
                let existing = snap.auto_moon_miners.get(&structure_id);
                let efficiency = existing.map(|r| r.efficiency).unwrap_or(0.40);
                let cycle_duration_seconds = existing.map(|r| r.cycle_duration_seconds).unwrap_or(3600);
                let last_cycle_unix = existing.map(|r| r.last_cycle_unix).unwrap_or(now);

                let info = inspect_metenox_drill(&ctx.sde, snap, structure_id, char_id, efficiency, now)?;
                let (remaining_cap, bay_units) = metenox_output_bay_remaining_capacity(&ctx.sde, snap, structure_id);
                let per_cycle_vol: f64 = info
                    .hourly_materials
                    .iter()
                    .map(|&(tid, qty)| {
                        let uvol = ctx.sde.types.get(&tid).map(|t| t.volume).unwrap_or(0.1);
                        (qty as f64) * uvol
                    })
                    .sum();
                let status = if info.total_struct_fuel < fuel_per_cycle {
                    "OutOfFuel".into()
                } else if info.total_struct_gas < gas_per_cycle {
                    "OutOfMagmaticGas".into()
                } else if remaining_cap < per_cycle_vol {
                    "OutputBayFull".into()
                } else {
                    "Active".into()
                };

                let view = AutoMoonMinerRecord {
                    structure_id,
                    fuel_units_remaining: info.total_struct_fuel,
                    magmatic_gas_remaining: info.total_struct_gas,
                    efficiency,
                    cycle_duration_seconds,
                    last_cycle_unix,
                    ore_type_id: info.primary_mat_tid,
                    hourly_yield: info.hourly_yield,
                    status,
                };

                Ok((view, info.moon_id, info.hourly_materials, remaining_cap, bay_units))
            });

            match res {
                Ok((rec, moon_id, mats, remaining_cap, bay_units)) => {
                    let next_harvest_unix = rec.last_cycle_unix.saturating_add(rec.cycle_duration_seconds);
                    let next_harvest_filetime = (next_harvest_unix as i64 + 11_644_473_600) * 10_000_000;
                    let output_materials: Vec<PyRep> = mats
                        .iter()
                        .map(|&(tid, qty)| {
                            let uvol = ctx.sde.types.get(&tid).map(|t| t.volume).unwrap_or(0.1);
                            PyRep::Tuple(vec![
                                PyRep::Integer(tid as i64),
                                PyRep::Integer(qty as i64),
                                PyRep::Real((qty as f64) * uvol),
                            ])
                        })
                        .collect();
                    let mat_list: Vec<PyRep> = mats
                        .into_iter()
                        .map(|(tid, qty)| {
                            PyRep::keyval([
                                ("typeID", PyRep::Integer(tid as i64)),
                                ("quantity", PyRep::Integer(qty as i64)),
                            ])
                        })
                        .collect();
                    Some(Ok(PyRep::keyval([
                        ("availableFuel", PyRep::Integer(rec.fuel_units_remaining as i64)),
                        ("moonID", PyRep::Integer(moon_id)),
                        ("nextHarvestTime", PyRep::Integer(next_harvest_filetime)),
                        ("outputMaterials", PyRep::List(output_materials)),
                        ("remainingOutputBayCapacity", PyRep::Real(remaining_cap)),
                        ("structureID", PyRep::Integer(rec.structure_id)),
                        ("efficiency", PyRep::Real(rec.efficiency)),
                        ("cycleTimeSeconds", PyRep::Integer(rec.cycle_duration_seconds as i64)),
                        ("fuelConsumptionPerCycle", PyRep::Integer(fuel_per_cycle as i64)),
                        ("magmaticGasPerCycle", PyRep::Integer(gas_per_cycle as i64)),
                        ("fuelRemaining", PyRep::Integer(rec.fuel_units_remaining as i64)),
                        ("magmaticGasRemaining", PyRep::Integer(rec.magmatic_gas_remaining as i64)),
                        ("status", PyRep::String(rec.status)),
                        ("hourlyYield", PyRep::Integer(rec.hourly_yield as i64)),
                        ("oreTypeID", PyRep::Integer(rec.ore_type_id as i64)),
                        ("primaryMaterialTypeID", PyRep::Integer(rec.ore_type_id as i64)),
                        ("hourlyMoonMaterials", PyRep::List(mat_list)),
                        ("harvestedUnitsInBay", PyRep::Integer(bay_units)),
                    ])))
                }
                Err(e) => Some(Err(e)),
            }
        }

        ("autoMoonMining", "RequestMiningCycleOutput") => {
            let (_, char_id) = match ServerContext::require_character(session) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };

            let Some(structure_id) = args
                .first()
                .and_then(|a| a.as_i64())
                .or_else(|| _kwargs.get("structureID").and_then(|v| v.as_i64()))
            else {
                return Some(Err(BridgeRpcError {
                    code: "InvalidArgument".into(),
                    message: "RequestMiningCycleOutput requires structureID".into(),
                    client_error: None,
                }));
            };

            // Read-only query (`client_expectations.json:50680-50681`, `R-MN14-FALSE`):
            // returns per-cycle materials list `[(type_id, quantity, volume), ...]` for `OutputMaterialsSection(materials_per_cycle=)`.
            let now = ctx.now_unix();
            let res = ctx.db.with_snapshot(|snap| {
                let efficiency = snap
                    .auto_moon_miners
                    .get(&structure_id)
                    .map(|r| r.efficiency)
                    .unwrap_or(0.40);
                let info = inspect_metenox_drill(&ctx.sde, snap, structure_id, char_id, efficiency, now)?;
                let tuples: Vec<PyRep> = info
                    .hourly_materials
                    .into_iter()
                    .map(|(tid, qty)| {
                        let uvol = ctx.sde.types.get(&tid).map(|t| t.volume).unwrap_or(0.1);
                        PyRep::Tuple(vec![
                            PyRep::Integer(tid as i64),
                            PyRep::Integer(qty as i64),
                            PyRep::Real((qty as f64) * uvol),
                        ])
                    })
                    .collect();
                Ok(PyRep::List(tuples))
            });

            Some(res)
        }

        _ => mining_compression::handle_compression(ctx, session, service, method, args, _kwargs)
            .await,
    }
}

fn metenox_fuel_per_cycle(sde: &SdeRegistry) -> u32 {
    sde.types.get(&82941).and_then(|t| t.default_attributes.get(&2109).copied()).unwrap_or(5.0).round().max(1.0) as u32
}

fn metenox_output_bay_remaining_capacity(sde: &SdeRegistry, snap: &eve_db::WorldStateSnapshot, structure_id: i64) -> (f64, i64) {
    // DERIVED: SDE type 81826 (Metenox Moon Drill) outputMoonMaterialBayCapacity (attr 5693) = 500,000 m³, synthetic test fallback 480,000 m³.
    let type_cap = |t: &eve_sde::InvType| {
        t.default_attributes
            .get(&5693)
            .copied()
            .filter(|&c| c > 0.0)
            .or_else(|| (t.capacity > 0.0).then_some(t.capacity))
    };
    let default_cap = sde.types.get(&81826).and_then(type_cap).unwrap_or(480_000.0);
    let total_cap = snap.structures.get(&structure_id).and_then(|st| sde.types.get(&st.type_id)).and_then(type_cap).unwrap_or(default_cap);
    let mut used_vol = 0.0_f64;
    let mut bay_units = 0_i64;
    for it in snap.items.values() {
        if it.location_id == structure_id && matches!(it.flag, InventoryFlag::SpecializedMineralHold | InventoryFlag::SpecializedMaterialBay) && it.quantity > 0 {
            let uvol = sde.types.get(&it.type_id).map(|t| t.volume).unwrap_or(0.1);
            used_vol += (it.quantity as f64) * uvol;
            if sde.types.get(&it.type_id).is_some_and(|t| t.group_id == 427) {
                bay_units += it.quantity as i64;
            }
        }
    }
    ((total_cap - used_vol).max(0.0), bay_units)
}

pub(super) fn collect_metenox_reagent_counts(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    structure_id: i64,
    st_owner_corp: i64,
    fallback_actor: Option<(i64, i64)>,
) -> (u32, u32, bool, u32) {
    let st_fuel = snap
        .structures
        .get(&structure_id)
        .map(|s| s.fuel_blocks)
        .unwrap_or(0);
    let mut item_fuel = 0u32;
    let mut has_any_bay_fuel_stack = false;
    let mut gas = 0u32;
    for it in snap.items.values() {
        if it.location_id != structure_id
            || !matches!(it.flag, InventoryFlag::StructureFuel | InventoryFlag::SpecializedFuelBay)
            || it.quantity <= 0
        {
            continue;
        }
        let is_fuel_block = sde.types.get(&it.type_id).is_some_and(|t| t.group_id == 1136);
        if is_fuel_block {
            has_any_bay_fuel_stack = true;
        }
        let owner_ok = if st_owner_corp != 0 {
            it.owner_id == st_owner_corp
        } else if let Some((cid, ccorp)) = fallback_actor {
            it.owner_id == cid || it.owner_id == ccorp
        } else {
            true
        };
        if owner_ok
            && snap
                .validate_item_for_consumption(
                    it,
                    &eve_db::ConsumeExactOptions::for_owner_exact(
                        None,
                        it.owner_id,
                        eve_db::ItemClassPolicy::StackableCommodity,
                    ),
                )
                .is_ok()
        {
            let qty_u32 = u32::try_from(it.quantity).unwrap_or(0);
            if is_fuel_block {
                item_fuel = item_fuel.saturating_add(qty_u32);
            } else if it.type_id == 81143 {
                gas = gas.saturating_add(qty_u32);
            }
        }
    }
    let fuel = if has_any_bay_fuel_stack {
        item_fuel
    } else {
        st_fuel
    };
    (fuel, item_fuel, has_any_bay_fuel_stack, gas)
}

/// Server-driven hourly Metenox Moon Drill production tick (`plan:MN-14`, `R-MN14-FALSE`, `R-MN14-PROD-TICK`).
pub fn tick_all_metenox_moon_drills(ctx: &ServerContext, prev_unix: u64, now_unix: u64) {
    let has_due_metenox = ctx.db.with_snapshot(|s| {
        s.structures.values().any(|st| {
            if !st.quantum_core_installed
                || !matches!(
                    st.state.as_str(),
                    "ShieldVulnerable" | "ArmorVulnerable" | "HullVulnerable" | "Online" | "Operating"
                )
                || !ctx.sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 4744)
            {
                return false;
            }
            if is_high_sec_system(&ctx.sde, st.solar_system_id) {
                return false;
            }
            if resolve_structure_moon_id(&ctx.sde, st.solar_system_id, st.position).is_none() {
                return false;
            }
            match s.auto_moon_miners.get(&st.structure_id) {
                None => true,
                Some(rec) => now_unix.saturating_sub(rec.last_cycle_unix) >= rec.cycle_duration_seconds.max(1),
            }
        })
    });
    if !has_due_metenox {
        return;
    }
    let fuel_per_cycle = metenox_fuel_per_cycle(&ctx.sde);
    let gas_per_cycle: u32 = METENOX_MAGMATIC_GAS_PER_CYCLE;

    let metenox_ids: Vec<(i64, u32, i64, [f64; 3])> = ctx.db.with_mut_snapshot(|snap| {
        snap.mining_and_ess_state.metenox_last_tick_unix = now_unix;
        // SDE group 4744 (Upwell Moon Drill, type 81826 Metenox Moon Drill); requires Quantum Core and online/anchored state.
        snap.structures
            .values()
            .filter(|st| {
                st.quantum_core_installed
                    && matches!(
                        st.state.as_str(),
                        "ShieldVulnerable" | "ArmorVulnerable" | "HullVulnerable" | "Online" | "Operating"
                    )
                    && ctx.sde.types.get(&st.type_id).is_some_and(|t| t.group_id == 4744)
            })
            .map(|st| (st.structure_id, st.solar_system_id, st.owner_corp_id, st.position))
            .collect()
    });
    if metenox_ids.is_empty() {
        return;
    }

    for (structure_id, st_sys_id, st_owner_corp, st_pos) in metenox_ids {
        if is_high_sec_system(&ctx.sde, st_sys_id) {
            continue;
        }
        let Some(moon_id) = resolve_structure_moon_id(&ctx.sde, st_sys_id, st_pos) else {
            continue;
        };

        let mut rollback_meta: Option<(u32, u64, f64, u64)> = None;
        let tx_res: Result<(), ()> = ctx.db.try_with_mut_snapshot(|snap| {
            let efficiency = snap
                .auto_moon_miners
                .get(&structure_id)
                .map(|r| r.efficiency)
                .unwrap_or(0.40);
            let cycle_secs = snap
                .auto_moon_miners
                .get(&structure_id)
                .map(|r| r.cycle_duration_seconds.max(1) as u64)
                .unwrap_or(3600);
            let hourly_materials =
                derive_metenox_moon_materials(&ctx.sde, st_sys_id, moon_id, efficiency, 1);
            let Some(&(primary_mat_tid, _)) = hourly_materials.first() else {
                return Ok(());
            };
            let hourly_yield: u64 = hourly_materials.iter().map(|&(_, q)| q).sum();
            let per_cycle_vol: f64 = hourly_materials
                .iter()
                .map(|&(tid, qty)| {
                    (qty as f64) * ctx.sde.types.get(&tid).map(|t| t.volume).unwrap_or(0.1)
                })
                .sum();

            let (init_fuel, init_item_fuel, has_any_bay_fuel_stack, init_gas) =
                collect_metenox_reagent_counts(&ctx.sde, snap, structure_id, st_owner_corp, None);
            let last_cycle_unix = snap
                .auto_moon_miners
                .entry(structure_id)
                .or_insert_with(|| AutoMoonMinerRecord {
                    structure_id,
                    fuel_units_remaining: init_fuel,
                    magmatic_gas_remaining: init_gas,
                    efficiency,
                    cycle_duration_seconds: cycle_secs,
                    last_cycle_unix: prev_unix,
                    ore_type_id: primary_mat_tid,
                    hourly_yield,
                    status: "Active".into(),
                })
                .last_cycle_unix;

            let elapsed_cycles =
                (now_unix.saturating_sub(last_cycle_unix) / cycle_secs).min(1_000) as u32;
            if elapsed_cycles == 0 {
                return Ok(());
            }

            let (rem_cap_before, _) =
                metenox_output_bay_remaining_capacity(&ctx.sde, snap, structure_id);
            let max_cap_cycles = if per_cycle_vol > 0.0 {
                (rem_cap_before / per_cycle_vol).floor() as u32
            } else {
                elapsed_cycles
            };
            let runnable_cycles = elapsed_cycles
                .min(init_fuel / fuel_per_cycle)
                .min(init_gas / gas_per_cycle)
                .min(max_cap_cycles);

            if runnable_cycles > 0 {
                let consumed_fuel = runnable_cycles * fuel_per_cycle;
                let mut rem_fuel = consumed_fuel;
                let mut rem_gas = runnable_cycles * gas_per_cycle;
                for (rem_ref, is_fuel) in [(&mut rem_fuel, true), (&mut rem_gas, false)] {
                    if *rem_ref == 0 {
                        continue;
                    }
                    let mut ids: Vec<i64> = snap
                        .items
                        .values()
                        .filter(|it| {
                            it.location_id == structure_id
                                && (st_owner_corp == 0 || it.owner_id == st_owner_corp)
                                && matches!(
                                    it.flag,
                                    InventoryFlag::StructureFuel | InventoryFlag::SpecializedFuelBay
                                )
                                && it.quantity > 0
                                && snap
                                    .validate_item_for_consumption(
                                        it,
                                        &eve_db::ConsumeExactOptions::for_owner_exact(
                                            None,
                                            it.owner_id,
                                            eve_db::ItemClassPolicy::StackableCommodity,
                                        ),
                                    )
                                    .is_ok()
                                && if is_fuel {
                                    ctx.sde.types.get(&it.type_id).is_some_and(|t| t.group_id == 1136)
                                } else {
                                    it.type_id == 81143
                                }
                        })
                        .map(|it| it.item_id)
                        .collect();
                    ids.sort_unstable();
                    for iid in ids {
                        if *rem_ref == 0 {
                            break;
                        }
                        let Some((owner_id, avail)) =
                            snap.items.get(&iid).map(|it| (it.owner_id, it.quantity))
                        else {
                            continue;
                        };
                        let take = u32::try_from(avail).unwrap_or(0).min(*rem_ref);
                        let Ok(take_i32) =
                            ItemQty::try_from_u32(take).and_then(ItemQty::try_into_stack_i32)
                        else {
                            continue;
                        };
                        let opts = eve_db::ConsumeExactOptions::for_owner_exact(
                            None,
                            owner_id,
                            eve_db::ItemClassPolicy::StackableCommodity,
                        );
                        if snap.consume_exact_item_quantity(iid, take_i32, opts).is_ok() {
                            *rem_ref -= take;
                        }
                    }
                }
                if !has_any_bay_fuel_stack && rem_fuel > 0 && rem_gas == 0 {
                    let st_blocks = snap
                        .structures
                        .get(&structure_id)
                        .map(|s| s.fuel_blocks)
                        .unwrap_or(0);
                    if st_blocks >= rem_fuel {
                        if let Some(st_mut) = snap.structures.get_mut(&structure_id) {
                            st_mut.fuel_blocks -= rem_fuel;
                        }
                        rem_fuel = 0;
                    }
                } else if has_any_bay_fuel_stack && rem_fuel == 0 && rem_gas == 0 {
                    if let Some(st_mut) = snap.structures.get_mut(&structure_id) {
                        let remaining_item_fuel = init_item_fuel.saturating_sub(consumed_fuel);
                        st_mut.fuel_blocks = st_mut
                            .fuel_blocks
                            .saturating_sub(consumed_fuel)
                            .min(remaining_item_fuel);
                    }
                }
                if rem_fuel != 0 || rem_gas != 0 {
                    rollback_meta = Some((primary_mat_tid, hourly_yield, efficiency, cycle_secs));
                    return Err(());
                }

                for &(mat_tid, per_cycle_qty) in &hourly_materials {
                    let mat_qty = per_cycle_qty.saturating_mul(runnable_cycles as u64);
                    let add_qty = i32::try_from(mat_qty).unwrap_or(i32::MAX);
                    if add_qty <= 0 {
                        continue;
                    }
                    let _ = snap.mint_inventory_item_in_snap(eve_db::MintItemSpec {
                        type_id: mat_tid,
                        owner_id: st_owner_corp,
                        location_id: structure_id,
                        flag: InventoryFlag::SpecializedMineralHold,
                        quantity: add_qty,
                        singleton: false,
                        is_blueprint_copy: false,
                        blueprint_runs_remaining: None,
                        merge_existing_stack: true,
                    });
                }
            }

            let (after_fuel, _, _, after_gas) =
                collect_metenox_reagent_counts(&ctx.sde, snap, structure_id, st_owner_corp, None);
            let (rem_cap_after, _) =
                metenox_output_bay_remaining_capacity(&ctx.sde, snap, structure_id);
            if let Some(am) = snap.auto_moon_miners.get_mut(&structure_id) {
                am.fuel_units_remaining = after_fuel;
                am.magmatic_gas_remaining = after_gas;
                am.ore_type_id = primary_mat_tid;
                am.hourly_yield = hourly_yield;
                am.last_cycle_unix = if runnable_cycles < elapsed_cycles {
                    now_unix
                } else {
                    last_cycle_unix.saturating_add((runnable_cycles as u64) * cycle_secs)
                };
                am.status = if after_fuel < fuel_per_cycle {
                    "OutOfFuel".into()
                } else if after_gas < gas_per_cycle {
                    "OutOfMagmaticGas".into()
                } else if rem_cap_after < per_cycle_vol {
                    "OutputBayFull".into()
                } else {
                    "Active".into()
                };
            }
            Ok(())
        });

        if let (Err(()), Some((primary_mat_tid, hourly_yield, efficiency, cycle_secs))) =
            (tx_res, rollback_meta)
        {
            ctx.db.with_mut_snapshot(|snap| {
                let (after_fuel, _, _, after_gas) = collect_metenox_reagent_counts(
                    &ctx.sde,
                    snap,
                    structure_id,
                    st_owner_corp,
                    None,
                );
                let am = snap
                    .auto_moon_miners
                    .entry(structure_id)
                    .or_insert_with(|| AutoMoonMinerRecord {
                        structure_id,
                        fuel_units_remaining: after_fuel,
                        magmatic_gas_remaining: after_gas,
                        efficiency,
                        cycle_duration_seconds: cycle_secs,
                        last_cycle_unix: prev_unix,
                        ore_type_id: primary_mat_tid,
                        hourly_yield,
                        status: "ConsumeError".into(),
                    });
                am.fuel_units_remaining = after_fuel;
                am.magmatic_gas_remaining = after_gas;
                am.status = if after_fuel < fuel_per_cycle {
                    "OutOfFuel".into()
                } else if after_gas < gas_per_cycle {
                    "OutOfMagmaticGas".into()
                } else {
                    "ConsumeError".into()
                };
            });
        }
    }
}

#[cfg(test)]
#[path = "mining_advanced_tests.rs"]
mod mining_advanced_tests;

#[cfg(test)]
#[path = "mining_advanced_edges2_tests.rs"]
mod mining_advanced_edges2_tests;

#[cfg(test)]
mod location_classification_regression_tests {
    use super::*;

    fn real_v24_sde() -> eve_sde::SdeRegistry {
        if let Some(sde) = crate::with_default_sde_db_path(|def| {
            def.exists()
                .then(|| eve_sde::SdeRegistry::open(def).expect("open default V24 evomu_sde.sqlite"))
        }) {
            return sde;
        }
        let mut dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for _ in 0..6 {
            let candidate = dir.join("data/evomu_sde.sqlite");
            if candidate.exists() {
                return eve_sde::SdeRegistry::open(&candidate).expect("open V24 evomu_sde.sqlite");
            }
            if !dir.pop() {
                break;
            }
        }
        panic!("data/evomu_sde.sqlite not found");
    }

    #[test]
    fn moon_ore_and_metenox_highsec_filters_preserve_v24_semantics() {
        let sde = real_v24_sde();
        assert!(moon_ores_restricted_to_r4(&sde, 30_000_142));  // HighSec
        assert!(!moon_ores_restricted_to_r4(&sde, 30_002_086)); // LowSec
        assert!(!moon_ores_restricted_to_r4(&sde, 30_004_759)); // NullSec
        assert!(!moon_ores_restricted_to_r4(&sde, 30_000_420)); // Special UUA-F4
        assert!(moon_ores_restricted_to_r4(&sde, 31_000_001));  // Wormhole
        assert!(moon_ores_restricted_to_r4(&sde, 32_000_001));  // Abyssal
        assert!(moon_ores_restricted_to_r4(&sde, 34_000_001));  // Void V-001
        assert!(moon_ores_restricted_to_r4(&sde, 36_000_001));  // Void GPMS-01

        assert!(is_high_sec_system(&sde, 30_000_142));
        assert!(!is_high_sec_system(&sde, 30_000_021)); // Pochven
        assert!(!is_high_sec_system(&sde, 30_100_000)); // Zarzakh
        assert!(!is_high_sec_system(&sde, 36_000_001)); // Void GPMS-01 (sec=1.0)
    }
}

