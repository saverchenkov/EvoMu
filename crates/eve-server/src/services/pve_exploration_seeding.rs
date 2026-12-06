//! `pve_exploration_seeding` — Cosmic anomalies, signatures, and DED complexes seeding.

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::router::ServerContext;
use crate::services::combat_crimewatch::{
    extended_npcs_in_system_with_locks, insert_extended_npcs, insert_extended_npcs_with_locks,
    ExtendedNpcEntity,
};
use crate::services::pve_content_providers::{
    build_default_slim_meta_from_sde, spawn_npc_entity_ball_in_sink, ActivationBallSink,
};
use crate::system_actor::SystemRegistry;
use crate::services::pve_exploration::{
    is_site_expired_in_reg, now_sec, read_pve_exploration_reg, read_pve_exploration_reg_db,
    with_pve_exploration_reg_snap_db, wormhole_class_for_system, ExplorationSiteId, ItemId,
    PveExplorationRegistry, PveSiteInstance, PveSiteKind,
};
use eve_db::{
    CosmicAnomalyRecord, CosmicSignatureRecord, DungeonInstanceId, DungeonObjectiveStatus,
    DungeonRuntimeInstance, InventoryFlag, InventoryItemRecord, WorldRepository,
};
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
use eve_sde::{SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PirateFaction {
    Guristas,
    BloodRaiders,
    Sansha,
    Serpentis,
    AngelCartel,
}

pub fn pirate_faction_for_system(sde: &eve_sde::SdeRegistry, solar_system_id: SolarSystemId) -> PirateFaction {
    let Some(sys) = sde.solar_systems.get(&solar_system_id) else {
        return PirateFaction::Guristas;
    };
    let con_fac = sde.constellations.get(&sys.constellation_id).and_then(|c| c.faction_id);
    let reg = sde.regions.get(&sys.region_id);
    let reg_fac = reg.and_then(|r| r.faction_id);
    let fac = con_fac.or(reg_fac).unwrap_or(0);
    let reg_name = reg.map(|r| r.name.as_str()).unwrap_or("");

    match fac {
        500001 | 500010 => PirateFaction::Guristas,
        500003 | 500012 | 500019 | 500007 => {
            if reg_name == "Derelik" || reg_name == "Tash-Murkon" || reg_name == "Stain" || reg_name == "Catch" {
                PirateFaction::Sansha
            } else {
                PirateFaction::BloodRaiders
            }
        }
        500004 | 500011 => PirateFaction::Serpentis,
        500002 | 500015 => PirateFaction::AngelCartel,
        _ => {
            if reg_name.contains("Forge") || reg_name.contains("Lonetrek") || reg_name.contains("Citadel") || reg_name.contains("Black Rise") {
                PirateFaction::Guristas
            } else if reg_name.contains("Sinq") || reg_name.contains("Everyshore") || reg_name.contains("Essence") || reg_name.contains("Placid") || reg_name.contains("Verge") {
                PirateFaction::Serpentis
            } else if reg_name.contains("Domain") || reg_name.contains("Kador") || reg_name.contains("Kor-Azor") || reg_name.contains("Devoid") || reg_name.contains("Bleak") {
                PirateFaction::BloodRaiders
            } else {
                PirateFaction::AngelCartel
            }
        }
    }
}

// parity: feat:pve.combat-anomalies, feat:pve.wormhole-sites
pub fn anomaly_dungeons_for_system(
    sde: &eve_sde::SdeRegistry,
    solar_system_id: SolarSystemId,
    true_sec: f64,
) -> Vec<(u32, &'static str, &'static str, u8, Option<u8>)> {
    if let Some(wh_class) = wormhole_class_for_system(solar_system_id) {
        return match wh_class {
            1 | 2 => vec![
                (3707, "Perimeter Ambush Point", "WormholeCombat", 3, Some(wh_class)),
                (3708, "Perimeter Camp", "WormholeCombat", 3, Some(wh_class)),
            ],
            3 | 4 => vec![
                (3710, "Fortification Frontier Stronghold", "WormholeCombat", 3, Some(wh_class)),
                (3713, "Outpost Frontier Stronghold", "WormholeCombat", 3, Some(wh_class)),
            ],
            _ => vec![
                (3704, "Core Citadel", "WormholeCombat", 4, Some(wh_class)),
                (3716, "Core Garrison", "WormholeCombat", 4, Some(wh_class)),
            ],
        };
    }
    match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::Guristas => if true_sec >= 0.5 {
            vec![(2134, "Guristas Hideaway", "CombatAnomaly", 2, None), (1215, "Guristas Watch", "CombatAnomaly", 3, None)]
        } else if true_sec > 0.0 {
            vec![(1232, "Guristas Vigil", "CombatAnomaly", 3, None), (2283, "Guristas Haven", "CombatAnomaly", 3, None)]
        } else {
            vec![(2283, "Guristas Haven", "CombatAnomaly", 3, None), (2321, "Guristas Sanctum", "CombatAnomaly", 4, None)]
        },
        PirateFaction::BloodRaiders => if true_sec >= 0.5 {
            vec![(2141, "Blood Hideaway", "CombatAnomaly", 2, None), (1218, "Blood Watch", "CombatAnomaly", 3, None)]
        } else if true_sec > 0.0 {
            vec![(1229, "Blood Vigil", "CombatAnomaly", 3, None), (2282, "Blood Haven", "CombatAnomaly", 3, None)]
        } else {
            vec![(2282, "Blood Haven", "CombatAnomaly", 3, None), (2319, "Blood Sanctum", "CombatAnomaly", 4, None)]
        },
        PirateFaction::Sansha => if true_sec >= 0.5 {
            vec![(2135, "Sansha Hideaway", "CombatAnomaly", 2, None), (1216, "Sansha Watch", "CombatAnomaly", 3, None)]
        } else if true_sec > 0.0 {
            vec![(1230, "Sansha Vigil", "CombatAnomaly", 3, None), (2290, "Sansha Haven", "CombatAnomaly", 3, None)]
        } else {
            vec![(2290, "Sansha Haven", "CombatAnomaly", 3, None), (2327, "Sansha Sanctum", "CombatAnomaly", 4, None)]
        },
        PirateFaction::Serpentis => if true_sec >= 0.5 {
            vec![(2140, "Serpentis Hideaway", "CombatAnomaly", 2, None), (1217, "Serpentis Watch", "CombatAnomaly", 3, None)]
        } else if true_sec > 0.0 {
            vec![(1231, "Serpentis Vigil", "CombatAnomaly", 3, None), (2300, "Serpentis Haven", "CombatAnomaly", 3, None)]
        } else {
            vec![(2300, "Serpentis Haven", "CombatAnomaly", 3, None), (2330, "Serpentis Sanctum", "CombatAnomaly", 4, None)]
        },
        PirateFaction::AngelCartel => if true_sec >= 0.5 {
            vec![(2132, "Angel Hideaway", "CombatAnomaly", 2, None), (1214, "Angel Watch", "CombatAnomaly", 3, None)]
        } else if true_sec > 0.0 {
            vec![(1228, "Angel Vigil", "CombatAnomaly", 3, None), (2115, "Angel Haven", "CombatAnomaly", 3, None)]
        } else {
            vec![(2115, "Angel Haven", "CombatAnomaly", 3, None), (2311, "Angel Sanctum", "CombatAnomaly", 4, None)]
        },
    }
}

// parity: feat:pve.ded-complexes
pub fn ded_complex_for_rating(
    sde: &eve_sde::SdeRegistry,
    solar_system_id: SolarSystemId,
    ded_rating: u8,
) -> (u32, &'static str) {
    match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::Guristas => match ded_rating {
            1 => (1012, "Guristas Pithi Invaded Station"), 2 | 3 => (5302, "Guristas Guerilla Grounds"),
            4 => (98, "Guristas Scout Outpost"), 5 => (167, "Guristas Troop Reinvigoration Camp"), _ => (140, "The Maze"),
        },
        PirateFaction::BloodRaiders => match ded_rating {
            1 => (1012, "Blood Raider Scouting Station"), 2 | 3 => (5317, "Blood Raider Human Farm"),
            4 => (106, "Mul-Zatah Monastery"), 5 => (5221, "Blood Raider Prison Camp"), _ => (2260, "Blood Raider Naval Shipyard"),
        },
        PirateFaction::Sansha => match ded_rating {
            1 => (1012, "Sansha Outpost"), 2 | 3 => (110, "Sansha's Command Relay Outpost"),
            4 => (111, "Sansha Military Outpost"), 5 => (49, "Sansha War Supply Complex"), _ => (249, "Sansha's Fortified Outpost"),
        },
        PirateFaction::Serpentis => match ded_rating {
            1 => (1012, "Serpentis Base"), 2 => (116, "Serpentis Drug Outlet"), 3 => (51, "Serpentis Narcotic Warehouses"),
            4 => (119, "Serpentis Phi-Outpost"), 5 => (5269, "Serpentis Corporation Hydroponics Site"), _ => (144, "Serpentis Fleet Shipyard"),
        },
        PirateFaction::AngelCartel => match ded_rating {
            1 => (1012, "Knaaninn Aranuri"), 2 | 3 => (150, "Angel Creo-Corp Mining"), 4 | 5 => (168, "Angel's Red Light District"),
            6 => (47, "Crimson Hand Supply Depot"), 7 => (59, "Angel Military Operations Complex"), 8 => (5203, "Angel Naval Shipyard"),
            9 => (2519, "Angel Domination Fleet Staging Point"), _ => (141, "Angel Cartel Naval Shipyard"),
        },
    }
}

// parity: feat:pve.ghost-sites
pub fn ghost_site_dungeon_for_system(
    sde: &eve_sde::SdeRegistry,
    solar_system_id: SolarSystemId,
    true_sec: f64,
    wh_class: Option<u8>,
) -> (u32, String) {
    let (tier_offset, tier_prefix) = if wh_class.is_some() {
        (3u32, "Superior")
    } else if true_sec <= 0.0 {
        (2, "Improved")
    } else if true_sec < 0.5 {
        (1, "Standard")
    } else {
        (0, "Lesser")
    };
    let (base_did, faction_label) = match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::AngelCartel => (5533u32, "Angel"),
        PirateFaction::BloodRaiders => (5537, "Blood Raider"),
        PirateFaction::Guristas => (5541, "Guristas"),
        PirateFaction::Sansha => (5545, "Sansha"),
        PirateFaction::Serpentis => (5549, "Serpentis"),
    };
    let expected_name = format!("{tier_prefix} {faction_label} Covert Research Facility");
    let target_did = base_did + tier_offset;
    if let Some(d) = sde.dungeons.get(&target_did) {
        return (target_did, d.name.trim().to_string());
    }
    if let Some((&did, d)) = sde.dungeons.iter().find(|(_, d)| d.name.trim() == expected_name) {
        return (did, d.name.trim().to_string());
    }
    (target_did, expected_name)
}

// parity: feat:pve.sleeper-caches
pub fn sleeper_cache_dungeon_for_system(
    sde: &eve_sde::SdeRegistry,
    true_sec: f64,
    wh_class: Option<u8>,
) -> (u32, String) {
    let (target_did, expected_name) = if wh_class.is_some() || true_sec <= 0.0 {
        (5632u32, "Superior Sleeper Cache")
    } else if true_sec < 0.5 {
        (5609, "Standard Sleeper Cache")
    } else {
        (5604, "Limited Sleeper Cache")
    };
    if let Some(d) = sde.dungeons.get(&target_did) {
        return (target_did, d.name.trim().to_string());
    }
    if let Some((&did, d)) = sde.dungeons.iter().find(|(_, d)| d.name.trim() == expected_name) {
        return (did, d.name.trim().to_string());
    }
    (target_did, expected_name.to_string())
}

fn make_sig_record(
    signature_id: String,
    solar_system_id: SolarSystemId,
    sig_group: &str,
    type_name: String,
    position: [f64; 3],
    created_unix: u64,
) -> CosmicSignatureRecord {
    CosmicSignatureRecord {
        signature_id,
        solar_system_id,
        sig_group: sig_group.into(),
        type_name,
        position,
        signal_strength: 0.0,
        wormhole_type_id: None,
        destination_system_id: None,
        created_unix,
        lifetime_seconds: 86_400,
        max_mass_kg: 0.0,
        remaining_mass_kg: 0.0,
        max_jump_mass_kg: 0.0,
        collapsed: false,
    }
}

fn make_can_record(can_id: ItemId, type_id: TypeId, solar_system_id: SolarSystemId) -> InventoryItemRecord {
    InventoryItemRecord {
        item_id: can_id,
        type_id,
        owner_id: 1_000_125,
        location_id: solar_system_id as i64,
        flag: InventoryFlag::None,
        quantity: 1,
        singleton: true,
        ..Default::default()
    }
}

/// Deterministic clustered container offsets around a signature warp-in point (`#1777`).
/// Keeps all 3 cans separated on grid while staying within T1/T2 analyzer `maxRange` (`<= 5 km`).
pub(crate) fn clustered_can_position(site_pos: [f64; 3], index: usize) -> [f64; 3] {
    const OFFSETS: [[f64; 3]; 3] = [
        [1_500.0, 0.0, 0.0],
        [-1_200.0, 1_400.0, 400.0],
        [200.0, -1_500.0, -1_200.0],
    ];
    let off = OFFSETS[index % OFFSETS.len()];
    [
        site_pos[0] + off[0],
        site_pos[1] + off[1],
        site_pos[2] + off[2],
    ]
}

/// Builds the stationary non-hibernation-blocking ballpark [`Ball`] for a seeded exploration container.
pub(crate) fn build_hackable_can_ball(can_id: i64, type_id: TypeId, pos: [f64; 3]) -> Ball {
    Ball {
        id: can_id,
        type_id,
        position: DVec3::from_array(pos),
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: 50_000.0,
        radius: 30.0,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    }
}

/// Exploration signature site archetype used to pick an authentic SDE hackable container type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HackableSiteKind {
    Data,
    Relic,
    Ghost,
    SleeperCache,
}

fn hackable_faction_prefix(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> &'static str {
    match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::Guristas => "Guristas ",
        PirateFaction::BloodRaiders => "Blood ",
        PirateFaction::Sansha => "Sansha ",
        PirateFaction::Serpentis => "Serpentis ",
        PirateFaction::AngelCartel => "Angel ",
    }
}

/// Resolves an authentic V24 hackable container `TypeId` directly from `sde.types`
/// (`category_id == cat_ids::ENTITY`, container group in `eve_sde::classification`, matching
/// required skill `182` and security/site tier `1919`).
pub(crate) fn resolve_hackable_container_type_id(
    sde: &SdeRegistry,
    kind: HackableSiteKind,
    solar_system_id: SolarSystemId,
    wh_class: Option<u8>,
    true_sec: f64,
) -> TypeId {
    const ATTR_REQUIRED_SKILL_1: u16 = 182;
    const ATTR_HACKING_DIFFICULTY: u16 = 1919;
    const SKILL_ARCHAEOLOGY: f64 = 13_278.0;
    const SKILL_HACKING: f64 = 21_718.0;

    let (required_skill, target_diff, empty_sde_fallback) = match kind {
        HackableSiteKind::Relic => {
            let diff = if wh_class.is_some() || true_sec <= 0.0 {
                3_i32
            } else {
                2
            };
            let fb = if wh_class.is_some() { 21_690 } else { 33_246 };
            (SKILL_ARCHAEOLOGY, diff, fb)
        }
        HackableSiteKind::Data => {
            let diff = if wh_class.is_some() || true_sec <= 0.0 {
                3_i32
            } else if true_sec < 0.45 {
                2
            } else {
                1
            };
            let fb = if wh_class.is_some() { 30_518 } else { 33_249 };
            (SKILL_HACKING, diff, fb)
        }
        HackableSiteKind::Ghost => (SKILL_HACKING, 4_i32, 33_534),
        HackableSiteKind::SleeperCache => (SKILL_HACKING, 4_i32, 34_572),
    };

    let faction_prefix = hackable_faction_prefix(sde, solar_system_id);
    let pick_best = |theme_match: &dyn Fn(&eve_sde::InvType) -> bool, require_skill: bool| {
        sde.types
            .values()
            .filter(|t| {
                t.category_id == eve_sde::classification::cat_ids::ENTITY
                    && eve_sde::classification::is_container_type(sde, t.type_id)
                    && (!require_skill
                        || t.default_attributes.get(&ATTR_REQUIRED_SKILL_1).copied()
                            == Some(required_skill))
                    && theme_match(t)
            })
            .min_by_key(|t| {
                let diff_delta = t
                    .default_attributes
                    .get(&ATTR_HACKING_DIFFICULTY)
                    .copied()
                    .map(|d| ((d as i32) - target_diff).abs())
                    .unwrap_or(99);
                (diff_delta, t.type_id)
            })
            .map(|t| t.type_id)
    };

    let theme_hit = match kind {
        HackableSiteKind::Ghost => pick_best(&|t| t.name.starts_with("Secure "), true),
        HackableSiteKind::SleeperCache => {
            pick_best(&|t| t.name.contains("Sleeper Databank"), true)
        }
        HackableSiteKind::Data | HackableSiteKind::Relic if wh_class.is_some() => {
            pick_best(&|t| t.name.contains("Sleeper "), true)
        }
        HackableSiteKind::Data | HackableSiteKind::Relic => {
            pick_best(&|t| t.name.starts_with(faction_prefix), true)
        }
    };

    theme_hit
        .or_else(|| pick_best(&|_| true, true))
        .or_else(|| pick_best(&|_| true, false))
        .unwrap_or(empty_sde_fallback)
}

/// Builds `(Ball, CombatState, SlimItemMeta)` for a hackable exploration container resolved from SDE.
pub(crate) fn build_hackable_can_ball_and_meta(
    sde: &SdeRegistry,
    can_id: i64,
    type_id: TypeId,
    pos: [f64; 3],
) -> (Ball, CombatState, SlimItemMeta) {
    let ball = build_hackable_can_ball(can_id, type_id, pos);
    let meta = build_default_slim_meta_from_sde(sde, type_id);
    (ball, CombatState::default(), meta)
}

const EXPLORATION_SEED_INFLIGHT_SLOT_KEY: &str = "pve_exploration_system_seeding_inflight";

struct ExplorationSeedInflightSlot {
    inflight: std::sync::Mutex<HashSet<SolarSystemId>>,
    notify: Arc<tokio::sync::Notify>,
}

impl ExplorationSeedInflightSlot {
    fn new() -> Self {
        Self {
            inflight: std::sync::Mutex::new(HashSet::new()),
            notify: Arc::new(tokio::sync::Notify::new()),
        }
    }
}

/// RAII claim guard serializing exploration/wormhole/Pochven seeding per solar system
/// across both sync activation/tick callers and async seeders (`BF-06`).
pub(crate) struct ExplorationSeedClaimGuard {
    slot: Arc<ExplorationSeedInflightSlot>,
    solar_system_id: SolarSystemId,
}

impl Drop for ExplorationSeedClaimGuard {
    fn drop(&mut self) {
        let mut set = self.slot.inflight.lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.solar_system_id);
        self.slot.notify.notify_waiters();
    }
}

fn try_claim_in_slot(
    slot: &Arc<ExplorationSeedInflightSlot>,
    solar_system_id: SolarSystemId,
) -> Option<ExplorationSeedClaimGuard> {
    let mut set = slot.inflight.lock().unwrap_or_else(|e| e.into_inner());
    if set.insert(solar_system_id) {
        Some(ExplorationSeedClaimGuard {
            slot: Arc::clone(slot),
            solar_system_id,
        })
    } else {
        None
    }
}

pub(crate) fn try_claim_exploration_seed(
    db: &WorldRepository,
    solar_system_id: SolarSystemId,
) -> Option<ExplorationSeedClaimGuard> {
    let slot = db.get_or_init_transient_runtime_slot(
        EXPLORATION_SEED_INFLIGHT_SLOT_KEY,
        ExplorationSeedInflightSlot::new,
    );
    try_claim_in_slot(&slot, solar_system_id)
}

pub(crate) async fn acquire_exploration_seed_async(
    db: &WorldRepository,
    solar_system_id: SolarSystemId,
) -> ExplorationSeedClaimGuard {
    let slot = db.get_or_init_transient_runtime_slot(
        EXPLORATION_SEED_INFLIGHT_SLOT_KEY,
        ExplorationSeedInflightSlot::new,
    );
    loop {
        let notified = slot.notify.notified();
        tokio::pin!(notified);
        let _registered = notified.as_mut().enable();
        if let Some(guard) = try_claim_in_slot(&slot, solar_system_id) {
            return guard;
        }
        notified.await;
    }
}

fn is_wh_or_pochven_system(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> (bool, bool) {
    let is_wh = wormhole_class_for_system(solar_system_id).is_some();
    let is_pochven = sde
        .solar_systems
        .get(&solar_system_id)
        .is_some_and(|s| s.region_id == 10_000_070);
    (is_wh, is_pochven)
}

struct PlannedCombatAnomSpec {
    site_id: String,
    dungeon_id: u32,
    dungeon_name: String,
    category: &'static str,
    waves: u8,
    wh_class: Option<u8>,
    pos: [f64; 3],
}

struct PlannedExploreSigSpec {
    sig_id: String,
    dungeon_id: u32,
    name: String,
    grp: &'static str,
    cat: &'static str,
    pos: [f64; 3],
    can_tid: TypeId,
    has_guards: bool,
}

struct KspaceOrWhExplorationPlan {
    wh_class: Option<u8>,
    updated_anom_positions: Vec<(String, [f64; 3])>,
    anom_specs: Vec<PlannedCombatAnomSpec>,
    ded_rating: u8,
    ded_did: u32,
    ded_name: String,
    ded_sig_id: String,
    ded_pos: [f64; 3],
    ded_gate_type_id: Option<TypeId>,
    dsg_sig_id: String,
    dsg_plan: PreparedDeadspaceDungeonPlan,
    sig_specs: Vec<PlannedExploreSigSpec>,
}

struct CommittedKspaceOrWhExploration {
    added_anoms: Vec<CosmicAnomalyRecord>,
    added_sigs: Vec<CosmicSignatureRecord>,
    stale_ball_ids: Vec<i64>,
    balls_to_spawn: Vec<Ball>,
    sleeper_waves: Vec<crate::services::pve_exploration_sites::PreparedSleeperWavePlan>,
    dsg_gates: Vec<(i64, [f64; 3], Option<u32>)>,
    dsg_objs: Vec<crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder>,
    dsg_npcs: Vec<crate::services::pve_dungeon_runtime::NpcSpawnOrder>,
}

fn prepare_kspace_or_wh_exploration_plan(
    sde: &SdeRegistry,
    db: &WorldRepository,
    mechanic_rng: &MechanicRng,
    solar_system_id: SolarSystemId,
    now: u64,
) -> KspaceOrWhExplorationPlan {
    let true_sec = sde
        .solar_systems
        .get(&solar_system_id)
        .map(|s| s.security_status)
        .unwrap_or(0.5);
    let wh_class = wormhole_class_for_system(solar_system_id);
    let existing_anoms: HashMap<String, (bool, [f64; 3])> = db.with_snapshot(|snap| {
        snap.cosmic_anomalies
            .get(&solar_system_id)
            .map(|list| {
                list.iter()
                    .map(|a| (a.anomaly_id.clone(), (a.cleared, a.position)))
                    .collect()
            })
            .unwrap_or_default()
    });
    let mut updated_anom_positions = Vec::new();
    let mut anom_specs = Vec::new();
    for (idx, (did, default_name, cat, waves, wh_c)) in
        anomaly_dungeons_for_system(sde, solar_system_id, true_sec)
            .into_iter()
            .enumerate()
    {
        let d_name = sde
            .dungeons
            .get(&did)
            .map(|d| d.name.trim().to_string())
            .unwrap_or_else(|| default_name.to_string());
        let site_id = format!("PVE-ANOM-{solar_system_id}-{}", idx + 1);
        let default_pos = [
            25_000_000_000.0 + (idx as f64) * 5_000_000_000.0,
            12_000_000_000.0,
            -8_000_000_000.0,
        ];
        let pos = match existing_anoms.get(&site_id) {
            Some((true, _)) => continue,
            Some((false, prev_pos)) => {
                let r_sq = prev_pos[0] * prev_pos[0]
                    + prev_pos[1] * prev_pos[1]
                    + prev_pos[2] * prev_pos[2];
                if r_sq < 1_000_000_000.0 * 1_000_000_000.0 {
                    updated_anom_positions.push((site_id.clone(), default_pos));
                    default_pos
                } else {
                    *prev_pos
                }
            }
            None => default_pos,
        };
        anom_specs.push(PlannedCombatAnomSpec {
            site_id,
            dungeon_id: did,
            dungeon_name: d_name,
            category: cat,
            waves,
            wh_class: wh_c,
            pos,
        });
    }

    let ded_rating: u8 = if true_sec >= 0.5 {
        3
    } else if true_sec > 0.0 {
        5
    } else {
        10
    };
    let (ded_did, ded_fallback_name) = ded_complex_for_rating(sde, solar_system_id, ded_rating);
    let ded_name = sde
        .dungeons
        .get(&ded_did)
        .map(|d| d.name.trim().to_string())
        .unwrap_or_else(|| ded_fallback_name.to_string());
    let ded_sig_id = format!("DED-{solar_system_id}-{ded_rating}");
    let ded_pos = [45_000_000.0, -20_000_000.0, 15_000_000.0];
    let ded_gate_type_id = sde
        .types
        .values()
        .filter(|t| t.group_id == 366)
        .min_by_key(|t| (t.name != "Acceleration Gate", t.type_id))
        .map(|t| t.type_id);

    let (dsg_did, dsg_name) = dsg_deadspace_dungeon_spec(sde, solar_system_id);
    let dsg_sig_id = format!("DSG-{solar_system_id}");
    let dsg_pos = [68_000_000.0, -34_000_000.0, 26_000_000.0];
    let dsg_plan = prepare_sde_deadspace_dungeon_plan(
        sde,
        db,
        mechanic_rng,
        solar_system_id,
        dsg_did,
        &dsg_name,
        dsg_pos,
        now,
    );

    let guarded = wh_class.is_some() || true_sec <= 0.0;
    let (gho_did, gho_name) =
        ghost_site_dungeon_for_system(sde, solar_system_id, true_sec, wh_class);
    let (slc_did, slc_name) = sleeper_cache_dungeon_for_system(sde, true_sec, wh_class);
    let data_can_tid = resolve_hackable_container_type_id(
        sde,
        HackableSiteKind::Data,
        solar_system_id,
        wh_class,
        true_sec,
    );
    let relic_can_tid = resolve_hackable_container_type_id(
        sde,
        HackableSiteKind::Relic,
        solar_system_id,
        wh_class,
        true_sec,
    );
    let ghost_can_tid = resolve_hackable_container_type_id(
        sde,
        HackableSiteKind::Ghost,
        solar_system_id,
        wh_class,
        true_sec,
    );
    let sleeper_cache_can_tid = resolve_hackable_container_type_id(
        sde,
        HackableSiteKind::SleeperCache,
        solar_system_id,
        wh_class,
        true_sec,
    );
    let raw_sig_specs = [
        (
            format!("DAT-{solar_system_id}"),
            if guarded { 3729 } else { 1133 },
            if guarded {
                "Unsecured Frontier Enclave Relay"
            } else {
                "Digital Plexus"
            },
            "Data",
            "Data",
            [-32_000_000.0, 28_000_000.0, -10_000_000.0],
            data_can_tid,
            guarded,
        ),
        (
            format!("REL-{solar_system_id}"),
            if guarded { 3722 } else { 1286 },
            if guarded {
                "Forgotten Core Data Field"
            } else {
                "Ancient Ruins"
            },
            "Relic",
            "Relic",
            [-38_000_000.0, -30_000_000.0, 22_000_000.0],
            relic_can_tid,
            guarded,
        ),
        (
            format!("GHO-{solar_system_id}"),
            gho_did,
            gho_name.as_str(),
            "Data",
            "Ghost",
            [52_000_000.0, 42_000_000.0, -18_000_000.0],
            ghost_can_tid,
            false,
        ),
        (
            format!("SLC-{solar_system_id}"),
            slc_did,
            slc_name.as_str(),
            "Data",
            "SleeperCache",
            [-58_000_000.0, 14_000_000.0, 35_000_000.0],
            sleeper_cache_can_tid,
            true,
        ),
    ];
    let sig_specs = raw_sig_specs
        .into_iter()
        .map(|(sig_id, did, fallback_name, grp, cat, pos, can_tid, has_guards)| {
            let name = sde
                .dungeons
                .get(&did)
                .map(|d| d.name.trim().to_string())
                .unwrap_or_else(|| fallback_name.to_string());
            PlannedExploreSigSpec {
                sig_id,
                dungeon_id: did,
                name,
                grp,
                cat,
                pos,
                can_tid,
                has_guards,
            }
        })
        .collect();

    KspaceOrWhExplorationPlan {
        wh_class,
        updated_anom_positions,
        anom_specs,
        ded_rating,
        ded_did,
        ded_name,
        ded_sig_id,
        ded_pos,
        ded_gate_type_id,
        dsg_sig_id,
        dsg_plan,
        sig_specs,
    }
}

/// Determines whether an existing site record should survive a system re-seed (`PVE-155`).
///
/// Uses typed site classification ([`PveSiteKind`]) and live state (`!cleared`, not expired)
/// instead of brittle `"SHK-"` / `"GHK-"` string-prefix heuristics so active/in-progress
/// non-expedition sites (anomalies, DED complexes, Data/Relic/Ghost/SleeperCache, seasonal
/// sites, and expeditions) are never wiped or duplicated on re-seed.
fn should_retain_site_on_reseed(
    reg: &PveExplorationRegistry,
    site: &PveSiteInstance,
    now: u64,
) -> bool {
    if site.cleared || is_site_expired_in_reg(reg, site, now) {
        return false;
    }
    match site.site_kind() {
        PveSiteKind::Expedition
        | PveSiteKind::Ghost
        | PveSiteKind::CombatAnomaly
        | PveSiteKind::CombatSignature
        | PveSiteKind::WormholeCombat
        | PveSiteKind::DedComplex
        | PveSiteKind::Deadspace
        | PveSiteKind::Data
        | PveSiteKind::Relic
        | PveSiteKind::SleeperCache
        | PveSiteKind::ShatteredDebris
        | PveSiteKind::Other => true,
    }
}

fn commit_kspace_or_wh_exploration_db(
    db: &Arc<WorldRepository>,
    sde: &SdeRegistry,
    solar_system_id: SolarSystemId,
    now: u64,
    plan: KspaceOrWhExplorationPlan,
) -> Option<CommittedKspaceOrWhExploration> {
    with_pve_exploration_reg_snap_db(db, now, |reg, snap| {
        if reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false) {
            return None;
        }
        reg.seeded_systems.insert(solar_system_id, true);

        let effective_now = now_sec(reg);
        let mut retained_existing = Vec::new();
        let mut dropped_can_ids = Vec::new();
        let mut stale_ball_ids = Vec::new();
        if let Some(list) = reg.sites_by_system.get(&solar_system_id) {
            for s in list {
                if should_retain_site_on_reseed(reg, s, effective_now) {
                    retained_existing.push(s.clone());
                } else {
                    dropped_can_ids.extend(s.hackable_can_ids.iter().copied());
                    stale_ball_ids.extend(s.hackable_can_ids.iter().copied());
                    stale_ball_ids.extend(s.active_npc_ball_ids.iter().copied());
                    if let Some(gid) = s.gate_ball_id {
                        stale_ball_ids.push(gid);
                    }
                }
            }
        }
        crate::services::pve_exploration::cleanup_hacking_state_for_cans_in_reg(
            reg,
            solar_system_id,
            &dropped_can_ids,
        );
        let retained_ids: HashSet<String> = retained_existing
            .iter()
            .map(|s| s.site_id.clone())
            .collect();

        let mut sites = Vec::new();
        let mut site_instance_ids: Vec<(String, ExplorationSiteId)> = Vec::new();
        let mut new_anoms = Vec::new();
        let mut new_sigs = Vec::new();
        let mut cans_to_insert = Vec::new();
        let mut can_spawns: Vec<(i64, [f64; 3])> = Vec::new();
        let mut balls_to_spawn = Vec::new();
        let mut sleeper_waves = Vec::new();

        // If a retained anomaly's CosmicAnomalyRecord is missing from `snap.cosmic_anomalies`
        // (e.g. removed or desynced prior to re-seeding), restore its record so signal tracker
        // delta notifications and UI anomaly lists stay consistent with `sites_by_system`.
        for retained in &retained_existing {
            if !retained.probe_required
                && matches!(
                    retained.site_kind(),
                    PveSiteKind::CombatAnomaly | PveSiteKind::WormholeCombat
                )
            {
                let has_anom_row = snap
                    .cosmic_anomalies
                    .get(&solar_system_id)
                    .is_some_and(|list| {
                        list.iter().any(|a| a.anomaly_id == retained.site_id && !a.cleared)
                    });
                if !has_anom_row {
                    new_anoms.push(CosmicAnomalyRecord {
                        anomaly_id: retained.site_id.clone(),
                        solar_system_id,
                        anomaly_type: "Combat".into(),
                        name: retained.dungeon_name.clone(),
                        position: retained.position,
                        signal_strength: 1.0,
                        ore_types: Vec::new(),
                        remaining_volume: 0.0,
                        created_unix: retained.created_unix,
                        lifetime_seconds: retained.lifetime_seconds,
                        cleared: false,
                    });
                    if !reg.site_instance_ids.contains_key(&retained.site_id) {
                        site_instance_ids.push((
                            retained.site_id.clone(),
                            ExplorationSiteId::new(snap.alloc_entity_id()),
                        ));
                    }
                }
            }
        }

        for spec in plan.anom_specs {
            if retained_ids.contains(&spec.site_id) {
                continue;
            }
            let site_inst_id = ExplorationSiteId::new(snap.alloc_entity_id());
            let npc_ids = if let Some(wh_c) = spec.wh_class {
                let wave_plan = crate::services::pve_exploration_sites::plan_sleeper_wave_in_snap(
                    sde,
                    snap,
                    solar_system_id,
                    wh_c,
                    1,
                    DVec3::from_array(spec.pos),
                );
                let ids = wave_plan.npc_ids.clone();
                sleeper_waves.push(wave_plan);
                ids
            } else {
                let npcs = build_wave_npc_balls_in_snap(
                    sde,
                    snap,
                    solar_system_id,
                    1,
                    spec.pos,
                    None,
                );
                let ids = npcs.iter().map(|b| b.id).collect();
                balls_to_spawn.extend(npcs);
                ids
            };
            new_anoms.push(CosmicAnomalyRecord {
                anomaly_id: spec.site_id.clone(),
                solar_system_id,
                anomaly_type: "Combat".into(),
                name: spec.dungeon_name.clone(),
                position: spec.pos,
                signal_strength: 1.0,
                ore_types: Vec::new(),
                remaining_volume: 0.0,
                created_unix: now,
                lifetime_seconds: 86_400,
                cleared: false,
            });
            site_instance_ids.push((spec.site_id.clone(), site_inst_id));
            sites.push(PveSiteInstance {
                site_id: spec.site_id,
                dungeon_id: spec.dungeon_id,
                dungeon_name: spec.dungeon_name,
                solar_system_id,
                site_category: spec.category.into(),
                wormhole_class: spec.wh_class,
                position: spec.pos,
                probe_required: false,
                signal_strength: 1.0,
                current_room: 1,
                total_rooms: 1,
                current_wave: 1,
                total_waves: spec.waves,
                active_npc_ball_ids: npc_ids,
                npc_guards_spawned: true,
                created_unix: now,
                lifetime_seconds: 86_400,
                ..Default::default()
            });
        }

        if !retained_ids.contains(&plan.ded_sig_id) {
            let ded_site_inst_id = ExplorationSiteId::new(snap.alloc_entity_id());
            let ded_room1_npcs =
                build_wave_npc_balls_in_snap(sde, snap, solar_system_id, 1, plan.ded_pos, None);
            let ded_gate_ball_id = plan.ded_gate_type_id.map(|_| snap.alloc_entity_id());
            if let (Some(gid), Some(gtid)) = (ded_gate_ball_id, plan.ded_gate_type_id) {
                balls_to_spawn.push(Ball {
                    id: gid,
                    type_id: gtid,
                    position: DVec3::from_array(plan.ded_pos),
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 100_000_000.0,
                    radius: 200.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                });
            }
            let ded_npc_ids: Vec<i64> = ded_room1_npcs.iter().map(|b| b.id).collect();
            balls_to_spawn.extend(ded_room1_npcs);
            new_sigs.push(make_sig_record(
                plan.ded_sig_id.clone(),
                solar_system_id,
                "Combat",
                plan.ded_name.clone(),
                plan.ded_pos,
                now,
            ));
            site_instance_ids.push((plan.ded_sig_id.clone(), ded_site_inst_id));
            sites.push(PveSiteInstance {
                site_id: plan.ded_sig_id,
                dungeon_id: plan.ded_did,
                dungeon_name: plan.ded_name,
                solar_system_id,
                site_category: "DED".into(),
                ded_rating: Some(plan.ded_rating),
                position: plan.ded_pos,
                probe_required: true,
                current_room: 1,
                total_rooms: 3,
                current_wave: 1,
                total_waves: 3,
                active_npc_ball_ids: ded_npc_ids,
                gate_ball_id: ded_gate_ball_id,
                npc_guards_spawned: true,
                created_unix: now,
                lifetime_seconds: 86_400,
                ..Default::default()
            });
        }

        let (dsg_gates, dsg_objs, dsg_npcs) = if !retained_ids.contains(&plan.dsg_sig_id) {
            let dsg_dungeon_id = plan.dsg_plan.dungeon_id;
            let dsg_name = plan.dsg_plan.dungeon_name.clone();
            let dsg_pos = plan.dsg_plan.base_pos;
            let (dsg_instance_id, gates, objs, npcs) =
                commit_deadspace_dungeon_plan_in_snap(snap, solar_system_id, now, plan.dsg_plan);
            new_sigs.push(make_sig_record(
                plan.dsg_sig_id.clone(),
                solar_system_id,
                "Combat",
                dsg_name.clone(),
                dsg_pos,
                now,
            ));
            let dsg_site_inst_id = ExplorationSiteId::new(snap.alloc_entity_id());
            site_instance_ids.push((plan.dsg_sig_id.clone(), dsg_site_inst_id));
            sites.push(PveSiteInstance {
                site_id: plan.dsg_sig_id,
                dungeon_id: dsg_dungeon_id,
                dungeon_name: dsg_name,
                solar_system_id,
                site_category: "Deadspace".into(),
                position: dsg_pos,
                probe_required: true,
                current_room: 1,
                total_rooms: 2,
                current_wave: 1,
                total_waves: 2,
                npc_guards_spawned: true,
                created_unix: now,
                lifetime_seconds: 86_400,
                expedition_instance_id: Some(dsg_instance_id),
                ..Default::default()
            });
            (gates, objs, npcs)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };

        for spec in plan.sig_specs {
            if retained_ids.contains(&spec.sig_id) {
                continue;
            }
            let site_inst_id = ExplorationSiteId::new(snap.alloc_entity_id());
            let can_ids: Vec<i64> = (0..3).map(|_| snap.alloc_entity_id()).collect();
            for (idx, &cid) in can_ids.iter().enumerate() {
                let can_pos = clustered_can_position(spec.pos, idx);
                cans_to_insert.push(make_can_record(cid, spec.can_tid, solar_system_id));
                can_spawns.push((cid, can_pos));
                balls_to_spawn.push(build_hackable_can_ball(cid, spec.can_tid, can_pos));
            }
            let guard_ids: Vec<i64> = if let (true, Some(wh_c)) = (spec.has_guards, plan.wh_class)
            {
                let wave_plan = crate::services::pve_exploration_sites::plan_sleeper_wave_in_snap(
                    sde,
                    snap,
                    solar_system_id,
                    wh_c,
                    1,
                    DVec3::from_array(spec.pos),
                );
                let ids = wave_plan.npc_ids.clone();
                sleeper_waves.push(wave_plan);
                ids
            } else if spec.has_guards {
                let guard_balls = build_wave_npc_balls_in_snap(
                    sde,
                    snap,
                    solar_system_id,
                    1,
                    spec.pos,
                    Some(3),
                );
                let ids = guard_balls.iter().map(|b| b.id).collect();
                balls_to_spawn.extend(guard_balls);
                ids
            } else {
                Vec::new()
            };
            let ghost_detonate_after_sec = if spec.cat == "Ghost" { 90 } else { 0 };
            new_sigs.push(make_sig_record(
                spec.sig_id.clone(),
                solar_system_id,
                spec.grp,
                spec.name.clone(),
                spec.pos,
                now,
            ));
            site_instance_ids.push((spec.sig_id.clone(), site_inst_id));
            sites.push(PveSiteInstance {
                site_id: spec.sig_id,
                dungeon_id: spec.dungeon_id,
                dungeon_name: spec.name,
                solar_system_id,
                site_category: spec.cat.into(),
                wormhole_class: plan.wh_class,
                position: spec.pos,
                probe_required: true,
                current_room: 1,
                total_rooms: if spec.cat == "SleeperCache" { 3 } else { 1 },
                current_wave: 1,
                total_waves: if spec.cat == "SleeperCache" { 2 } else { 1 },
                active_npc_ball_ids: guard_ids,
                hackable_can_ids: can_ids,
                npc_guards_spawned: spec.has_guards,
                ghost_detonate_after_sec,
                sleeper_gas_cloud_active: spec.cat == "SleeperCache",
                created_unix: now,
                lifetime_seconds: 86_400,
                ..Default::default()
            });
        }

        crate::services::pve_exploration::remove_hackable_cans_in_snap(snap, &dropped_can_ids);
        let mut added_a = Vec::new();
        let sys_anoms = snap.cosmic_anomalies.entry(solar_system_id).or_default();
        for (aid, next_pos) in plan.updated_anom_positions {
            if let Some(a) = sys_anoms.iter_mut().find(|x| x.anomaly_id == aid) {
                a.position = next_pos;
            }
        }
        for a in new_anoms {
            if !sys_anoms.iter().any(|x| x.anomaly_id == a.anomaly_id) {
                added_a.push(a.clone());
                sys_anoms.push(a);
            }
        }
        let mut added_s = Vec::new();
        let sys_sigs = snap.cosmic_signatures.entry(solar_system_id).or_default();
        for s in new_sigs {
            if let Some(existing_sig) = sys_sigs.iter_mut().find(|x| x.signature_id == s.signature_id) {
                if existing_sig.collapsed {
                    *existing_sig = s.clone();
                    added_s.push(s);
                }
            } else {
                added_s.push(s.clone());
                sys_sigs.push(s);
            }
        }
        for item in cans_to_insert {
            snap.items.insert(item.item_id, item);
        }
        for (cid, can_pos) in can_spawns {
            snap.item_positions.insert(cid, can_pos);
        }

        let existing = reg.sites_by_system.entry(solar_system_id).or_default();
        *existing = retained_existing;
        for site in sites {
            if !existing.iter().any(|x| x.site_id == site.site_id) {
                existing.push(site);
            }
        }
        for (sid, inst_id) in site_instance_ids {
            reg.site_instance_ids.entry(sid).or_insert(inst_id);
        }

        Some(CommittedKspaceOrWhExploration {
            added_anoms: added_a,
            added_sigs: added_s,
            stale_ball_ids,
            balls_to_spawn,
            sleeper_waves,
            dsg_gates,
            dsg_objs,
            dsg_npcs,
        })
    })
}

// parity: feat:pve.combat-anomalies, feat:pve.combat-signatures, feat:pve.ded-complexes
// parity: feat:pve.data-sites, feat:pve.relic-sites, feat:pve.ghost-sites, feat:pve.sleeper-caches, feat:pve.wormhole-sites
pub async fn ensure_system_pve_sites_seeded(ctx: &ServerContext, solar_system_id: SolarSystemId) {
    let already_seeded = read_pve_exploration_reg(ctx, |reg| {
        reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false)
    });
    if already_seeded {
        return;
    }
    let (is_wh, is_pochven) = is_wh_or_pochven_system(&ctx.sde, solar_system_id);
    if (is_wh || is_pochven) && ctx.systems.get_handle(solar_system_id).is_none() {
        return;
    }
    let _seed_guard = acquire_exploration_seed_async(&ctx.db, solar_system_id).await;
    let already_seeded_locked = read_pve_exploration_reg(ctx, |reg| {
        reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false)
    });
    if already_seeded_locked {
        return;
    }
    if (is_wh || is_pochven) && ctx.systems.get_handle(solar_system_id).is_none() {
        return;
    }
    if crate::services::wormhole_pve_seeding::seed_special_wormhole_pve_sites_locked(
        ctx,
        solar_system_id,
    )
    .await
    {
        return;
    }
    if is_pochven {
        seed_pochven_hypnosian_sites_and_celestials_locked(ctx, solar_system_id).await;
        return;
    }

    let now = ctx.now_unix();
    let plan = prepare_kspace_or_wh_exploration_plan(
        &ctx.sde,
        &ctx.db,
        &ctx.mechanic_rng,
        solar_system_id,
        now,
    );
    let Some(committed) =
        commit_kspace_or_wh_exploration_db(&ctx.db, &ctx.sde, solar_system_id, now, plan)
    else {
        return;
    };

    if let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) {
        for stale_bid in committed.stale_ball_ids {
            let _ = sys_handle.remove_ball(stale_bid).await;
        }
        for ball in committed.balls_to_spawn {
            let (cs, meta) = build_ball_meta_from_sde(&ctx.sde, ball.type_id, solar_system_id);
            let _ = sys_handle.spawn_ball_with_meta(ball, cs, meta).await;
        }
        crate::services::pve_exploration_sites::spawn_prepared_sleeper_waves_in_system(
            ctx,
            solar_system_id,
            committed.sleeper_waves,
        )
        .await;
        for (ball_id, pos, gate_type_id) in committed.dsg_gates {
            if sys_handle
                .get_ball_snapshot(ball_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                let tid = gate_type_id
                    .filter(|&id| id > 0)
                    .unwrap_or(crate::services::pve_dungeon_runtime::ACCELERATION_GATE_TYPE_ID);
                let (ball, cs, meta) =
                    build_dungeon_prop_ball_meta(&ctx.sde, ball_id, tid, pos, 1_500.0, false);
                let _ = sys_handle.spawn_ball_with_meta(ball, cs, meta).await;
            }
        }
        for order in committed.dsg_objs {
            if sys_handle
                .get_ball_snapshot(order.ball_id)
                .await
                .ok()
                .flatten()
                .is_none()
            {
                if order.is_asteroid {
                    let (ast, ball) =
                        crate::services::pve_dungeon_runtime_hooks::build_dungeon_asteroid_ball_and_state(
                            &ctx.sde,
                            order.ball_id,
                            order.type_id,
                            order.position,
                            order.radius,
                            order.ore_initial_quantity,
                            order.ore_remaining_units,
                        );
                    let _ = sys_handle.spawn_asteroid(ast, ball).await;
                } else {
                    let (ball, cs, meta) = build_dungeon_prop_from_order(&ctx.sde, &order);
                    let _ = sys_handle.spawn_ball_with_meta(ball, cs, meta).await;
                }
            }
        }
        if !committed.dsg_npcs.is_empty() {
            let mut built_entities = Vec::with_capacity(committed.dsg_npcs.len());
            for order in &committed.dsg_npcs {
                let (ball, cs, meta, entity) =
                    build_dungeon_npc_from_order(&ctx.sde, solar_system_id, order);
                let ball_id = ball.id;
                let _ = sys_handle.spawn_ball_with_meta(ball, cs, meta).await;
                built_entities.push((ball_id, entity));
            }
            insert_extended_npcs(
                ctx,
                solar_system_id,
                built_entities.into_iter().map(|(_, ent)| ent),
            );
        }
    }

    crate::services::fleet_social_scanning::emit_signal_tracker_anomaly_delta(
        ctx,
        solar_system_id,
        &committed.added_anoms,
        &[],
    );
    crate::services::fleet_social_scanning::emit_signal_tracker_signature_delta(
        ctx,
        solar_system_id,
        &committed.added_sigs,
        &[],
    );
}

fn build_ball_meta_from_sde(
    sde: &SdeRegistry,
    ball_type_id: TypeId,
    solar_system_id: SolarSystemId,
) -> (CombatState, SlimItemMeta) {
    if eve_sde::classification::is_container_type(sde, ball_type_id) {
        let (_, cs, meta) = build_hackable_can_ball_and_meta(sde, 0, ball_type_id, [0.0; 3]);
        return (cs, meta);
    }
    let cs = build_type_combat_state_from_sde(sde, ball_type_id);
    let default_fac = crate::combat::npc_ai::regional_pirate_faction_id_for_sde(sde, solar_system_id);
    let ty = sde.types.get(&ball_type_id);
    let cat_id = ty.map(|t| t.category_id).unwrap_or(11);
    let grp_id = ty.map(|t| t.group_id).unwrap_or(301);
    let meta = if cat_id == 11 {
        let fac_owner = ty
            .and_then(|t| t.faction_id)
            .filter(|&f| f > 0)
            .unwrap_or(default_fac) as i64;
        SlimItemMeta {
            group_id: grp_id,
            category_id: 11,
            owner_id: fac_owner,
            char_id: None,
            corp_id: crate::services::combat_crimewatch::combat_npc_ai::resolve_npc_corp_id_for_sde_faction(
                sde,
                fac_owner,
            ),
            alliance_id: -1,
            security_status: -1.0,
            is_cloaked: false,
            name: ty.and_then(|t| (!t.name.is_empty()).then(|| t.name.clone())),
            ..Default::default()
        }
    } else {
        build_default_slim_meta_from_sde(sde, ball_type_id)
    };
    (cs, meta)
}

fn dsg_deadspace_dungeon_spec(sde: &SdeRegistry, solar_system_id: SolarSystemId) -> (u32, String) {
    let (dsg_did, dsg_fallback_name) = match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::Guristas => (98u32, "Guristas Scout Outpost"),
        PirateFaction::BloodRaiders => (106, "Mul-Zatah Monastery"),
        PirateFaction::Sansha => (110, "Sansha's Command Relay Outpost"),
        PirateFaction::Serpentis => (119, "Serpentis Phi-Outpost"),
        PirateFaction::AngelCartel => (59, "Angel Military Operations Complex"),
    };
    let dsg_name = sde
        .dungeons
        .get(&dsg_did)
        .map(|d| d.name.trim().to_string())
        .unwrap_or_else(|| dsg_fallback_name.to_string());
    (dsg_did, dsg_name)
}

fn build_dungeon_prop_ball_meta(
    sde: &SdeRegistry,
    ball_id: i64,
    tid: u32,
    pos: [f64; 3],
    radius: f64,
    destructible: bool,
) -> (Ball, CombatState, SlimItemMeta) {
    let mut ball =
        crate::services::pve_special_sites::make_site_npc_ball(ball_id, tid, DVec3::from_array(pos));
    ball.max_velocity = 0.0;
    ball.speed_fraction = 0.0;
    ball.mode = MovementMode::Stop;
    ball.radius = radius;
    let cs = if destructible {
        crate::services::pve_dungeon_runtime_hooks::build_destructible_object_combat_state(sde, tid)
    } else {
        CombatState::default()
    };
    (ball, cs, build_default_slim_meta_from_sde(sde, tid))
}

fn build_dungeon_prop_from_order(
    sde: &SdeRegistry,
    order: &crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder,
) -> (Ball, CombatState, SlimItemMeta) {
    let tid = if order.type_id > 0 {
        order.type_id
    } else {
        crate::services::pve_dungeon_runtime::DEFAULT_CONTAINER_TYPE_ID
    };
    build_dungeon_prop_ball_meta(
        sde,
        order.ball_id,
        tid,
        order.position,
        order.radius.max(100.0),
        order.destructible,
    )
}

fn spawn_dungeon_gate_and_object_balls(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &SdeRegistry,
    gates: Vec<(i64, [f64; 3], Option<u32>)>,
    objs: Vec<crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder>,
) {
    for (ball_id, pos, gate_type_id) in gates {
        if target.has_ball(ball_id) {
            continue;
        }
        let tid = gate_type_id
            .filter(|&id| id > 0)
            .unwrap_or(crate::services::pve_dungeon_runtime::ACCELERATION_GATE_TYPE_ID);
        let (ball, cs, meta) = build_dungeon_prop_ball_meta(sde, ball_id, tid, pos, 1_500.0, false);
        target.spawn_ball_with_meta(ball, cs, meta);
    }
    for order in objs {
        if target.has_ball(order.ball_id) {
            continue;
        }
        if order.is_asteroid {
            let (ast, ball) =
                crate::services::pve_dungeon_runtime_hooks::build_dungeon_asteroid_ball_and_state(
                    sde,
                    order.ball_id,
                    order.type_id,
                    order.position,
                    order.radius,
                    order.ore_initial_quantity,
                    order.ore_remaining_units,
                );
            target.spawn_asteroid(ast, ball);
        } else {
            let (ball, cs, meta) = build_dungeon_prop_from_order(sde, &order);
            target.spawn_ball_with_meta(ball, cs, meta);
        }
    }
}

fn build_dungeon_npc_from_order(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    order: &crate::services::pve_dungeon_runtime::NpcSpawnOrder,
) -> (Ball, CombatState, SlimItemMeta, ExtendedNpcEntity) {
    let seed = order.ball_id.unsigned_abs() ^ (u64::from(order.type_id) << 16);
    let (ball, mut cs, mut meta, mut entity) =
        crate::services::combat_crimewatch::combat_npc_ai::build_specialized_npc_spawn_item(
            sde,
            sys_id,
            order.ball_id,
            order.type_id,
            "",
            u32::from(order.group_id),
            DVec3::from_array(order.pos),
            seed,
            &mut |_| {},
        );
    if !order.destructible {
        cs.is_tethered = true;
    }
    if let Some(name) = &order.custom_name {
        meta.name = Some(name.clone());
    }
    if let Some(bounty_isk) = order.bounty_isk_override {
        entity.bounty_isk = bounty_isk.max(0) as f64;
    }
    (ball, cs, meta, entity)
}

struct PreparedDeadspaceDungeonPlan {
    existing: Option<i64>,
    dungeon_id: u32,
    dungeon_name: String,
    base_pos: [f64; 3],
    archetype: String,
    disallow_mwd: bool,
    rooms: Vec<eve_db::DungeonRuntimeRoom>,
    objectives: Vec<eve_db::DungeonObjective>,
}

#[allow(clippy::too_many_arguments)]
fn prepare_sde_deadspace_dungeon_plan(
    sde: &SdeRegistry,
    db: &WorldRepository,
    mechanic_rng: &MechanicRng,
    sys_id: SolarSystemId,
    dungeon_id: u32,
    dungeon_name: &str,
    base_pos: [f64; 3],
    _now: u64,
) -> PreparedDeadspaceDungeonPlan {
    let existing = db.with_snapshot(|snap| {
        snap.dungeon_runtime.instances.values().find_map(|inst| {
            (!crate::services::pve_dungeon_runtime::instance_is_finished(inst)
                && inst.solar_system_id == sys_id
                && inst.dungeon_id == dungeon_id
                && inst.base_position == base_pos)
                .then_some(inst.instance_id)
        })
    });
    let sde_dungeon = sde.dungeons.get(&dungeon_id);
    let (rooms, objectives) = if existing.is_none() {
        crate::services::pve_dungeon_runtime_rpc::resolve_rooms_and_objectives_with_content_fallback_db(
            sde,
            db,
            mechanic_rng,
            sys_id,
            dungeon_id,
            dungeon_name,
            base_pos,
            true,
        )
    } else {
        (Vec::new(), Vec::new())
    };
    let disallow_mwd = existing.is_none()
        && (crate::services::pve_dungeon_editor::is_dungeon_or_room_mwd_disallowed_db(
            db,
            i64::from(dungeon_id),
            None,
        ) || sde_dungeon
            .is_some_and(|d| matches!(d.archetype_id, Some(3 | 4 | 6 | 8 | 24 | 51))));
    let archetype = sde_dungeon
        .and_then(|d| d.archetype_id)
        .map(|id| format!("archetype:{id}"))
        .unwrap_or_else(|| "Deadspace".to_string());
    PreparedDeadspaceDungeonPlan {
        existing,
        dungeon_id,
        dungeon_name: dungeon_name.to_string(),
        base_pos,
        archetype,
        disallow_mwd,
        rooms,
        objectives,
    }
}

#[allow(clippy::type_complexity)]
fn commit_deadspace_dungeon_plan_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sys_id: SolarSystemId,
    now: u64,
    plan: PreparedDeadspaceDungeonPlan,
) -> (
    i64,
    Vec<(i64, [f64; 3], Option<u32>)>,
    Vec<crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder>,
    Vec<crate::services::pve_dungeon_runtime::NpcSpawnOrder>,
) {
    let inst_id = if let Some(id) = plan.existing {
        id
    } else {
        let first_room_index = plan.rooms.first().map(|r| r.room_index).unwrap_or(1);
        let fallback_obj_id = plan.rooms.first().map(|r| r.room_id * 10 + 1).unwrap_or(0);
        let init_obj_id = plan
            .objectives
            .iter()
            .find(|o| {
                o.status == DungeonObjectiveStatus::Active
                    && o.room_index == Some(first_room_index)
            })
            .or_else(|| {
                plan.objectives
                    .iter()
                    .find(|o| o.status == DungeonObjectiveStatus::Active && o.room_index.is_none())
            })
            .or_else(|| {
                plan.objectives
                    .iter()
                    .find(|o| o.status == DungeonObjectiveStatus::Active)
            })
            .map(|o| o.objective_id)
            .unwrap_or(fallback_obj_id);
        let id = DungeonInstanceId::new(snap.alloc_entity_id()).as_i64();
        crate::services::pve_dungeon_runtime::prune_stale_despawned_instances_in_snap(snap, now);
        snap.dungeon_runtime.insert_instance(DungeonRuntimeInstance {
            instance_id: id,
            dungeon_id: plan.dungeon_id,
            dungeon_name: plan.dungeon_name,
            category: "Deadspace".into(),
            archetype: plan.archetype,
            solar_system_id: sys_id,
            owner_char_id: 0,
            base_position: plan.base_pos,
            disallow_mwd: plan.disallow_mwd,
            entry_gate_ball_id: None,
            entry_gate_pos: Some(plan.base_pos),
            entry_gate_locked: false,
            current_room_index: 0,
            rooms: plan.rooms,
            objectives: plan.objectives,
            completed: false,
            despawned: false,
            active_objective_id: init_obj_id,
            last_completed_task_id: None,
            completed_task_ids: Vec::new(),
            created_unix: now,
            ..Default::default()
        });
        id
    };

    match crate::services::pve_dungeon_runtime::plan_materialize_dungeon_room_in_snap(
        snap, sys_id, inst_id, 0, now,
    ) {
        Ok((gate_plans, obj_plans, npc_plans, _, _, _, _)) => {
            (inst_id, gate_plans, obj_plans, npc_plans)
        }
        Err(_) => (inst_id, Vec::new(), Vec::new(), Vec::new()),
    }
}

const TORPID_SLEEPER_HIVE_DUNGEON_ID: u32 = 9006;
const HYPNOSIAN_TIER_TYPES: [TypeId; 3] = [56_337, 56_328, 56_319];
const TORPID_HIVE_POS: [f64; 3] = [32_000_000_000.0, 14_000_000_000.0, -9_000_000_000.0];

fn collect_pochven_hypnosian_npc_specs(
    sde: &SdeRegistry,
    solar_system_id: SolarSystemId,
    already_cleared: bool,
) -> (Vec<(TypeId, &'static str, u32, DVec3)>, Option<usize>) {
    let mut npc_specs: Vec<(TypeId, &'static str, u32, DVec3)> = Vec::new();
    let mut hive_spawn_start_idx = None;
    if !already_cleared {
        hive_spawn_start_idx = Some(npc_specs.len());
        let base = DVec3::from_array(TORPID_HIVE_POS);
        for (i, &tid) in HYPNOSIAN_TIER_TYPES.iter().enumerate() {
            let offset = DVec3::new((i as f64 - 1.0) * 3_500.0, 800.0 * (i as f64), 0.0);
            npc_specs.push((
                tid,
                "PochvenHypnosianSleeper",
                TORPID_SLEEPER_HIVE_DUNGEON_ID,
                base + offset,
            ));
        }
    }
    let mut celestials: Vec<_> = sde
        .celestials_in_system_slice(solar_system_id)
        .iter()
        .filter(|c| matches!(c.group_id, 7 | 8 | 10))
        .collect();
    if celestials.is_empty() {
        celestials = sde.celestials_in_system_slice(solar_system_id).iter().collect();
    }
    celestials.sort_by_key(|c| c.celestial_id);
    for cel in celestials.into_iter().take(2) {
        let safe_clearance = cel.radius.max(5_000.0) + 15_000.0;
        let anchor = cel.position + DVec3::new(safe_clearance, 0.0, 0.0);
        for (i, &tid) in HYPNOSIAN_TIER_TYPES.iter().enumerate() {
            let offset = DVec3::new((i as f64) * 2_500.0, (i as f64 - 1.0) * 1_500.0, 0.0);
            npc_specs.push((tid, "PochvenHypnosianSleeper", 0, anchor + offset));
        }
    }
    (npc_specs, hive_spawn_start_idx)
}

fn commit_pochven_hive_in_db(
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
    solar_system_id: SolarSystemId,
    now: u64,
    already_cleared: bool,
    npc_count: usize,
    hive_spawn_start_idx: Option<usize>,
) -> Option<(Vec<CosmicAnomalyRecord>, i64)> {
    let site_id = format!("PVE-POCHVEN-HIVE-{solar_system_id}");
    let hive_name = sde
        .dungeons
        .get(&TORPID_SLEEPER_HIVE_DUNGEON_ID)
        .map(|d| d.name.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Torpid Sleeper Hive".to_string());

    with_pve_exploration_reg_snap_db(db, now, |reg, snap| {
        if reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false) {
            return None;
        }
        reg.seeded_systems.insert(solar_system_id, true);

        let start_ball_id = snap.next_entity_id + 1;
        snap.next_entity_id += npc_count as i64;
        let hive_npc_ids =
            if hive_spawn_start_idx == Some(0) && npc_count >= HYPNOSIAN_TIER_TYPES.len() {
                (0..HYPNOSIAN_TIER_TYPES.len() as i64)
                    .map(|offset| start_ball_id + offset)
                    .collect()
            } else {
                Vec::new()
            };

        let (added_anoms, hive_site_inst_id) = if !already_cleared {
            let sid = ExplorationSiteId::new(snap.alloc_entity_id());
            let sys_anoms = snap.cosmic_anomalies.entry(solar_system_id).or_default();
            if sys_anoms.iter().any(|a| a.anomaly_id == site_id) {
                (Vec::new(), Some(sid))
            } else {
                let anom = CosmicAnomalyRecord {
                    anomaly_id: site_id.clone(),
                    solar_system_id,
                    anomaly_type: "Combat".into(),
                    name: hive_name.clone(),
                    position: TORPID_HIVE_POS,
                    signal_strength: 1.0,
                    ore_types: Vec::new(),
                    remaining_volume: 0.0,
                    created_unix: now,
                    lifetime_seconds: 86_400,
                    cleared: false,
                };
                sys_anoms.push(anom.clone());
                (vec![anom], Some(sid))
            }
        } else {
            (Vec::new(), None)
        };

        let hive_site = PveSiteInstance {
            site_id: site_id.clone(),
            dungeon_id: TORPID_SLEEPER_HIVE_DUNGEON_ID,
            dungeon_name: hive_name,
            solar_system_id,
            site_category: "Combat".into(),
            wormhole_class: None,
            position: TORPID_HIVE_POS,
            probe_required: false,
            signal_strength: 1.0,
            current_room: 1,
            total_rooms: 1,
            current_wave: 1,
            total_waves: 1,
            active_npc_ball_ids: hive_npc_ids,
            npc_guards_spawned: true,
            created_unix: now,
            lifetime_seconds: 86_400,
            ..Default::default()
        };

        let existing = reg.sites_by_system.entry(solar_system_id).or_default();
        if !already_cleared && !existing.iter().any(|s| s.site_id == hive_site.site_id) {
            existing.push(hive_site);
            if let Some(hid) = hive_site_inst_id {
                reg.assign_site_instance_id(&site_id, hid);
            }
        }

        Some((added_anoms, start_ball_id))
    })
}

fn seed_pochven_hypnosian_sites_in_activation_locked(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &Arc<SdeRegistry>,
    db: &Arc<WorldRepository>,
    systems: &SystemRegistry,
) {
    let solar_system_id = target.solar_system_id();
    let now = target.now_unix_secs();
    if read_pve_exploration_reg_db(db, now, |reg| {
        reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false)
    }) {
        return;
    }
    let site_id = format!("PVE-POCHVEN-HIVE-{solar_system_id}");
    let already_cleared = db.with_snapshot(|snap| {
        snap.cosmic_anomalies
            .get(&solar_system_id)
            .and_then(|list| list.iter().find(|a| a.anomaly_id == site_id))
            .is_some_and(|a| a.cleared)
    });
    let (npc_specs, hive_spawn_start_idx) =
        collect_pochven_hypnosian_npc_specs(sde, solar_system_id, already_cleared);
    if let Some((added_anoms, start_ball_id)) = commit_pochven_hive_in_db(
        sde,
        db,
        solar_system_id,
        now,
        already_cleared,
        npc_specs.len(),
        hive_spawn_start_idx,
    ) {
        let _spawned_ids =
            crate::services::combat_crimewatch::combat_npc_ai::spawn_specialized_npc_batch_in_seed_ctx_with_start_id(
                target,
                sde.as_ref(),
                systems,
                &npc_specs,
                start_ball_id,
            );
        target.emit_signal_tracker_deltas(db.as_ref(), sde.as_ref(), &added_anoms, &[], &[], &[]);
    }
}

/// Synchronous activation/tick seeding of Pochven Torpid Sleeper Hive & celestial Hypnosian
/// defenders into [`ActivationBallSink`] (`#1542`).
pub(crate) fn seed_pochven_hypnosian_sites_in_activation(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &Arc<SdeRegistry>,
    db: &Arc<WorldRepository>,
    systems: &SystemRegistry,
) {
    if !target.db_read_safe() {
        return;
    }
    let Some(_guard) = try_claim_exploration_seed(db.as_ref(), target.solar_system_id()) else {
        return;
    };
    seed_pochven_hypnosian_sites_in_activation_locked(target, sde, db, systems);
}

/// Read-pure rehydration of already-persisted exploration/wormhole/Pochven balls on
/// `Cold -> Loading -> Live` activation (`0` DB writes on unseeded or clean re-wake, `#1542`).
pub(crate) fn rehydrate_exploration_sites_in_activation(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
    systems: &SystemRegistry,
) {
    if !target.db_read_safe() {
        return;
    }
    let sys_id = target.solar_system_id();
    let now = target.now_unix_secs();
    let is_pochven = sde
        .solar_systems
        .get(&sys_id)
        .is_some_and(|s| s.region_id == 10_000_070);
    let (active_sites, already_seeded): (Vec<PveSiteInstance>, bool) =
        read_pve_exploration_reg_db(db, now, |reg| {
            let sites = reg
                .sites_by_system
                .get(&sys_id)
                .into_iter()
                .flatten()
                .filter(|s| !s.cleared && !is_site_expired_in_reg(reg, s, now))
                .cloned()
                .collect();
            let seeded = reg.seeded_systems.get(&sys_id).copied().unwrap_or(false);
            (sites, seeded)
        });
    if !is_pochven && active_sites.is_empty() {
        return;
    }

    let gate_type_id = sde
        .types
        .values()
        .filter(|t| t.group_id == 366)
        .min_by_key(|t| (t.name != "Acceleration Gate", t.type_id))
        .map(|t| t.type_id);

    let (
        can_balls,
        dsg_gates,
        dsg_objs,
        dsg_npcs,
        shattered_asts,
    ) = db.with_snapshot(|snap| {
        let mut can_balls: Vec<(i64, TypeId, [f64; 3])> = Vec::new();
        let mut dsg_gates: Vec<(i64, [f64; 3], Option<u32>)> = Vec::new();
        let mut dsg_objs: Vec<crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder> = Vec::new();
        let mut dsg_npcs: Vec<crate::services::pve_dungeon_runtime::NpcSpawnOrder> = Vec::new();
        let mut seen_dsg_insts: HashSet<i64> = HashSet::new();
        let mut has_shattered_site = false;

        for site in &active_sites {
            if site.is_shattered_resource_site {
                has_shattered_site = true;
            }
            for &cid in &site.hackable_can_ids {
                if let (Some(item), Some(&pos)) =
                    (snap.items.get(&cid), snap.item_positions.get(&cid))
                {
                    can_balls.push((cid, item.type_id, pos));
                }
            }
            if let Some(inst_id) = site.expedition_instance_id {
                if seen_dsg_insts.insert(inst_id) {
                    if let Some(inst) = snap.dungeon_runtime.instances.get(&inst_id) {
                        if !crate::services::pve_dungeon_runtime::instance_is_finished(inst)
                            && !inst.despawned
                            && inst.solar_system_id == sys_id
                        {
                            if let (Some(eg_id), Some(eg_pos)) =
                                (inst.entry_gate_ball_id, inst.entry_gate_pos)
                            {
                                dsg_gates.push((eg_id, eg_pos, None));
                            }
                            for r in &inst.rooms {
                                if !r.spawned {
                                    continue;
                                }
                                if !r.gate_links.is_empty() {
                                    for gl in &r.gate_links {
                                        if gl.spawned {
                                            if let Some(gid) = gl.gate_ball_id {
                                                dsg_gates.push((
                                                    gid,
                                                    gl.gate_position,
                                                    gl.gate_type_id,
                                                ));
                                            }
                                        }
                                    }
                                } else if let Some(gid) = r.gate_ball_id {
                                    dsg_gates.push((
                                        gid,
                                        [
                                            r.position[0] + 5_000.0,
                                            r.position[1],
                                            r.position[2],
                                        ],
                                        None,
                                    ));
                                }
                                for o in &r.objects {
                                    if !o.spawned || o.destroyed || o.ball_id <= 0 {
                                        continue;
                                    }
                                    let pos = snap.item_positions.get(&o.ball_id).copied().unwrap_or(o.position);
                                    if crate::services::pve_dungeon_runtime_hooks::is_dungeon_asteroid_obj(o) {
                                        let (def_init, def_rem) =
                                            crate::services::pve_dungeon_runtime_hooks::resolve_dungeon_asteroid_units(o);
                                        let (init, rem) = match snap.asteroids.get(&o.ball_id) {
                                            Some(rec) => (
                                                (rec.initial_quantity.max(rec.quantity).max(0) as u64).max(def_init.min(rec.quantity.max(0) as u64)),
                                                rec.quantity.max(0) as u64,
                                            ),
                                            None => (def_init, def_rem),
                                        };
                                        let init = if init > 0 { init } else { def_init };
                                        if rem == 0 {
                                            continue;
                                        }
                                        dsg_objs.push(crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder {
                                            ball_id: o.ball_id,
                                            type_id: o.type_id,
                                            position: pos,
                                            radius: o.radius,
                                            destructible: false,
                                            is_asteroid: true,
                                            ore_initial_quantity: init,
                                            ore_remaining_units: rem,
                                        });
                                    } else {
                                        dsg_objs.push(crate::services::pve_dungeon_runtime::actions::ObjectSpawnOrder {
                                            ball_id: o.ball_id,
                                            type_id: o.type_id,
                                            position: pos,
                                            radius: o.radius,
                                            destructible: o.destructible,
                                            ..Default::default()
                                        });
                                    }
                                }
                                for (g_idx, g) in r.npc_groups.iter().enumerate() {
                                    if !g.spawned || g.cleared {
                                        continue;
                                    }
                                    let entries = g.effective_entries();
                                    let expanded: Vec<(&eve_db::DungeonNpcSpawnEntry, usize)> =
                                        entries
                                            .iter()
                                            .flat_map(|e| {
                                                (0..e.count.max(1)).map(move |sub_i| (e, sub_i))
                                            })
                                            .collect();
                                    for (idx, &npc_id) in g.npc_ball_ids.iter().enumerate() {
                                        if npc_id <= 0 {
                                            continue;
                                        }
                                        let meta_opt = g.npc_ball_meta.get(&npc_id);
                                        let pair = meta_opt
                                            .is_none()
                                            .then(|| {
                                                expanded
                                                    .get(idx)
                                                    .or_else(|| expanded.first())
                                                    .copied()
                                            })
                                            .flatten();
                                        let type_id = meta_opt
                                            .map(|m| m.type_id)
                                            .or_else(|| pair.map(|(e, _)| e.type_id))
                                            .unwrap_or(16_981);
                                        let (spawn_idx, offset_m, destructible) =
                                            if let Some(m) = meta_opt {
                                                (m.spawn_index, m.offset_m, m.destructible)
                                            } else {
                                                (
                                                    idx,
                                                    pair.and_then(|(e, sub_i)| {
                                                        e.relative_offsets_m.get(sub_i).copied()
                                                    }),
                                                    pair.is_none_or(|(e, _)| {
                                                        e.destructible.unwrap_or(true)
                                                    }),
                                                )
                                            };
                                        let pos =
                                            crate::services::pve_dungeon_runtime::npc_spawn_position(
                                                r.position,
                                                g_idx,
                                                spawn_idx,
                                                offset_m,
                                            );
                                        dsg_npcs.push(
                                            crate::services::pve_dungeon_runtime::NpcSpawnOrder {
                                                ball_id: npc_id,
                                                type_id,
                                                group_id: g.group_id,
                                                pos,
                                                custom_name: g
                                                    .npc_ball_names
                                                    .get(&npc_id)
                                                    .cloned()
                                                    .or_else(|| {
                                                        pair.and_then(|(e, _)| {
                                                            e.custom_name.clone()
                                                        })
                                                    }),
                                                destructible,
                                                bounty_isk_override: g
                                                    .npc_ball_bounties
                                                    .get(&npc_id)
                                                    .copied(),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        let shattered_asts: Vec<eve_db::AsteroidRecord> = if has_shattered_site {
            snap.asteroids
                .values()
                .filter(|a| a.solar_system_id == sys_id && a.belt_id == 0 && a.quantity > 0)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        (
            can_balls,
            dsg_gates,
            dsg_objs,
            dsg_npcs,
            shattered_asts,
        )
    });

    for site in &active_sites {
        if let (Some(gid), Some(gtid)) = (site.gate_ball_id, gate_type_id) {
            if site.site_category == "DED" && !target.has_ball(gid) {
                let (cs, meta) = build_ball_meta_from_sde(sde, gtid, sys_id);
                target.spawn_ball_with_meta(
                    Ball {
                        id: gid,
                        type_id: gtid,
                        position: DVec3::from_array(site.position),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 100_000_000.0,
                        radius: 200.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    cs,
                    meta,
                );
            }
        }
    }
    for (cid, tid, pos) in can_balls {
        if !target.has_ball(cid) {
            let (ball, cs, meta) = build_hackable_can_ball_and_meta(sde, cid, tid, pos);
            target.spawn_ball_with_meta(ball, cs, meta);
        }
    }
    spawn_dungeon_gate_and_object_balls(target, sde, dsg_gates, dsg_objs);

    for rec in shattered_asts {
        if !target.has_ball(rec.asteroid_id) {
            if let Some(t) = sde.types.get(&rec.type_id) {
                let (uvol, default_rad) = (t.volume.max(0.001), t.radius.max(50.0));
                let rad = if rec.radius > 0.0 {
                    rec.radius
                } else {
                    default_rad
                };
                let (mut st, ball) =
                    crate::services::space_mining_harvest::build_ice_belt_asteroid_ball_and_state(
                        rec.asteroid_id,
                        rec.type_id,
                        rec.quantity.max(0) as u64,
                        uvol,
                        rad,
                        DVec3::new(rec.position.0, rec.position.1, rec.position.2),
                        50_000.0,
                    );
                st.initial_units = rec.initial_quantity.max(rec.quantity).max(0) as u64;
                target.spawn_asteroid(st, ball);
            }
        }
    }

    let wanted_npc_ids: HashSet<i64> = active_sites
        .iter()
        .flat_map(|s| s.active_npc_ball_ids.iter().copied())
        .collect();
    let (site_entities, pochven_entities, existing_npc_ids): (
        HashMap<i64, ExtendedNpcEntity>,
        Vec<ExtendedNpcEntity>,
        HashSet<i64>,
    ) = {
        let sys_entities = extended_npcs_in_system_with_locks(systems, sys_id);
        let by_id: HashMap<i64, ExtendedNpcEntity> = sys_entities
            .into_iter()
            .map(|e| (e.ball_id, e))
            .collect();
        let mut site_ents = HashMap::new();
        for &bid in &wanted_npc_ids {
            if let Some(ent) = by_id.get(&bid) {
                site_ents.insert(bid, ent.clone());
            }
        }
        let poch_ents = if is_pochven {
            by_id
                .values()
                .filter(|n| {
                    n.archetype == "PochvenHypnosianSleeper"
                        && matches!(n.spawn_group_id, 0 | TORPID_SLEEPER_HIVE_DUNGEON_ID)
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let dsg_present: HashSet<i64> = dsg_npcs
            .iter()
            .filter(|o| by_id.contains_key(&o.ball_id))
            .map(|o| o.ball_id)
            .collect();
        (site_ents, poch_ents, dsg_present)
    };

    let mut entities_to_register: Vec<(i64, ExtendedNpcEntity)> = Vec::new();
    for order in &dsg_npcs {
        let (ball, cs, meta, entity) = build_dungeon_npc_from_order(sde, sys_id, order);
        let ball_id = ball.id;
        if !target.has_ball(ball_id) {
            target.spawn_ball_with_meta(ball, cs, meta);
        }
        if !existing_npc_ids.contains(&ball_id) {
            entities_to_register.push((ball_id, entity));
        }
    }

    for site in &active_sites {
        let wh_wave_meta = site.wormhole_class.map(|wh_c| {
            let (trigger_tid, other_tids) =
                crate::services::pve_exploration_sites::sleeper_npc_types_for_class_and_wave(
                    wh_c,
                    site.current_wave,
                );
            let blue_loot =
                crate::services::pve_exploration_sites::sleeper_blue_loot_for_class(sde, wh_c);
            (wh_c, trigger_tid, other_tids, blue_loot)
        });
        for (idx, &bid) in site.active_npc_ball_ids.iter().enumerate() {
            if let Some(ent) = site_entities.get(&bid) {
                if !target.has_ball(bid) {
                    spawn_npc_entity_ball_in_sink(target, sde, ent);
                }
            } else if let Some((wh_c, trigger_tid, ref other_tids, blue_loot)) = wh_wave_meta {
                let combat_count = 1 + other_tids.len();
                let entity = if site.current_wave == 1 && idx >= combat_count {
                    let sentry_tid =
                        crate::services::wormhole_pve_seeding::sleeper_sentry_type_for_class(wh_c);
                    let pos = DVec3::from_array(site.position) + DVec3::new(3_000.0, 0.0, 2_500.0);
                    let (_ball, _cs, entity) =
                        crate::services::wormhole_pve_seeding::build_sleeper_sentry_entity(
                            sde, sys_id, bid, sentry_tid, pos, wh_c,
                        );
                    entity
                } else {
                    let npc_tid = if idx == 0 {
                        trigger_tid
                    } else {
                        other_tids.get(idx - 1).copied().unwrap_or(trigger_tid)
                    };
                    let pos = DVec3::from_array(site.position)
                        + DVec3::new(
                            ((idx as f64) - 1.0) * 2_500.0,
                            ((idx % 2) as f64) * 1_500.0,
                            ((idx / 2) as f64) * 2_000.0,
                        );
                    let (_ball, _cs, entity) =
                        crate::services::pve_exploration_sites::build_sleeper_npc_ball_and_entity(
                            sde, sys_id, bid, npc_tid, pos, wh_c, blue_loot,
                        );
                    entity
                };
                if !target.has_ball(bid) {
                    spawn_npc_entity_ball_in_sink(target, sde, &entity);
                }
                entities_to_register.push((bid, entity));
            } else if !target.has_ball(bid) {
                let npc_type_id = pirate_npc_type_for_system(sde, sys_id);
                let pos = DVec3::new(
                    site.position[0] + (idx as f64) * 2_500.0,
                    site.position[1] + (site.current_wave as f64) * 1_500.0,
                    site.position[2],
                );
                let (cs, meta) = build_ball_meta_from_sde(sde, npc_type_id, sys_id);
                target.spawn_ball_with_meta(
                    Ball {
                        id: bid,
                        type_id: npc_type_id,
                        position: pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 420.0,
                        inertia: 1.0,
                        mass: 2_500_000.0,
                        radius: 180.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    cs,
                    meta,
                );
            }
        }
    }

    let mut stale_hyp_ids = Vec::new();
    if is_pochven {
        let celestial_specs = if already_seeded {
            collect_pochven_hypnosian_npc_specs(sde, sys_id, true).0
        } else {
            Vec::new()
        };
        for ent in &pochven_entities {
            let matches_celestial = already_seeded
                && ent.spawn_group_id == 0
                && celestial_specs.iter().any(|&(tid, _, _, pos)| {
                    ent.type_id == tid && ent.spawn_position.distance(pos) <= 1.0
                });
            if wanted_npc_ids.contains(&ent.ball_id) || matches_celestial {
                spawn_npc_entity_ball_in_sink(target, sde, ent);
            } else if !target.has_ball(ent.ball_id) {
                stale_hyp_ids.push(ent.ball_id);
            }
        }
    }
    if !entities_to_register.is_empty() || !stale_hyp_ids.is_empty() {
        target.stage_post_commit_with_handle(move |_handle, registry| {
            crate::services::pve_content_providers::update_extended_npc_entities(
                registry,
                sys_id,
                entities_to_register,
                &stale_hyp_ids,
            );
        });
    }
}

/// Synchronous exploration seeding entry point invoked on active-subscriber maintenance ticks
/// or Pochven first wake (`#1542`).
pub(crate) fn seed_exploration_sites_in_activation(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &Arc<SdeRegistry>,
    db: &Arc<WorldRepository>,
    systems: &SystemRegistry,
    mechanic_rng: &Arc<MechanicRng>,
) {
    if !target.db_read_safe() {
        return;
    }
    let solar_system_id = target.solar_system_id();
    let now = target.now_unix_secs();
    let Some(_guard) = try_claim_exploration_seed(db.as_ref(), solar_system_id) else {
        return;
    };
    if read_pve_exploration_reg_db(db, now, |reg| {
        reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false)
    }) {
        return;
    }
    if crate::services::wormhole_pve_seeding::seed_special_wormhole_pve_sites_in_activation_locked(
        target,
        sde,
        db,
        systems,
    ) {
        return;
    }
    if is_wh_or_pochven_system(sde, solar_system_id).1 {
        seed_pochven_hypnosian_sites_in_activation_locked(
            target,
            sde,
            db,
            systems,
        );
        return;
    }

    let plan =
        prepare_kspace_or_wh_exploration_plan(sde, db, mechanic_rng, solar_system_id, now);
    let Some(committed) =
        commit_kspace_or_wh_exploration_db(db, sde, solar_system_id, now, plan)
    else {
        return;
    };

    for stale_bid in committed.stale_ball_ids {
        target.remove_ball(stale_bid);
    }
    for ball in committed.balls_to_spawn {
        if !target.has_ball(ball.id) {
            let (cs, meta) = build_ball_meta_from_sde(sde, ball.type_id, solar_system_id);
            target.spawn_ball_with_meta(ball, cs, meta);
        }
    }
    crate::services::pve_exploration_sites::spawn_prepared_sleeper_waves_in_activation(
        target,
        systems,
        committed.sleeper_waves,
    );
    spawn_dungeon_gate_and_object_balls(target, sde, committed.dsg_gates, committed.dsg_objs);
    if !committed.dsg_npcs.is_empty() {
        let mut built_entities = Vec::with_capacity(committed.dsg_npcs.len());
        for order in &committed.dsg_npcs {
            let (ball, cs, meta, entity) =
                build_dungeon_npc_from_order(sde, solar_system_id, order);
            let ball_id = ball.id;
            if !target.has_ball(ball_id) {
                target.spawn_ball_with_meta(ball, cs, meta);
            }
            built_entities.push((ball_id, entity));
        }
        target.stage_post_commit_with_handle(move |_handle, registry| {
            insert_extended_npcs_with_locks(
                registry,
                solar_system_id,
                built_entities.into_iter().map(|(_, ent)| ent),
            );
        });
    }
    target.emit_signal_tracker_deltas(
        db.as_ref(),
        sde.as_ref(),
        &committed.added_anoms,
        &[],
        &committed.added_sigs,
        &[],
    );
}

async fn seed_pochven_hypnosian_sites_and_celestials_locked(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
) {
    let now = ctx.now_unix();
    if read_pve_exploration_reg_db(&ctx.db, now, |reg| {
        reg.seeded_systems.get(&solar_system_id).copied().unwrap_or(false)
    }) {
        return;
    }
    let site_id = format!("PVE-POCHVEN-HIVE-{solar_system_id}");
    let already_cleared = ctx.db.with_snapshot(|snap| {
        snap.cosmic_anomalies
            .get(&solar_system_id)
            .and_then(|list| list.iter().find(|a| a.anomaly_id == site_id))
            .is_some_and(|a| a.cleared)
    });
    let (npc_specs, hive_spawn_start_idx) =
        collect_pochven_hypnosian_npc_specs(&ctx.sde, solar_system_id, already_cleared);
    let Some((added_anoms, start_ball_id)) = commit_pochven_hive_in_db(
        &ctx.sde,
        &ctx.db,
        solar_system_id,
        now,
        already_cleared,
        npc_specs.len(),
        hive_spawn_start_idx,
    ) else {
        return;
    };

    let mut built = Vec::with_capacity(npc_specs.len());
    let _spawned_ids =
        crate::services::combat_crimewatch::combat_npc_ai::spawn_specialized_npc_batch_with_start_id(
            ctx,
            solar_system_id,
            &npc_specs,
            start_ball_id,
            |_| {},
            &mut built,
        )
        .await;
    if !built.is_empty() {
        insert_extended_npcs(
            ctx,
            solar_system_id,
            built.into_iter().map(|(_, entity)| entity),
        );
    }
    if !added_anoms.is_empty() {
        crate::services::fleet_social_scanning::emit_signal_tracker_anomaly_delta(
            ctx,
            solar_system_id,
            &added_anoms,
            &[],
        );
    }
}

pub fn pirate_npc_type_for_system(sde: &eve_sde::SdeRegistry, solar_system_id: SolarSystemId) -> TypeId {
    match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::Guristas => 16_981,     // Pithi Arrogator (category 11)
        PirateFaction::BloodRaiders => 16_932, // Corpii Diviner (category 11)
        PirateFaction::Sansha => 17_059,       // Centii Butcher (category 11)
        PirateFaction::Serpentis => 17_035,    // Coreli Guardian Scout (category 11)
        PirateFaction::AngelCartel => 16_874,  // Gistii Ambusher (category 11)
    }
}

pub fn pirate_commander_loot_for_system(sde: &eve_sde::SdeRegistry, solar_system_id: SolarSystemId) -> (TypeId, &'static str) {
    match pirate_faction_for_system(sde, solar_system_id) {
        PirateFaction::Guristas => (19_403, "Dread Guristas Modified Module"),
        PirateFaction::BloodRaiders => (19_404, "Dark Blood Modified Module"),
        PirateFaction::Sansha => (19_405, "True Sansha Modified Module"),
        PirateFaction::Serpentis => (19_406, "Shadow Serpentis Modified Module"),
        PirateFaction::AngelCartel => (19_407, "Domination Modified Module"),
    }
}

/// Builds wave NPC balls using persistent snapshot IDs (`PVE-213`: `alloc_entity_id()`).
pub fn build_wave_npc_balls_in_snap(
    sde: &eve_sde::SdeRegistry,
    snap: &mut eve_db::WorldStateSnapshot,
    solar_system_id: SolarSystemId,
    wave_number: u8,
    center: [f64; 3],
    wormhole_class: Option<u8>,
) -> Vec<Ball> {
    let npc_type_id: TypeId = match wormhole_class {
        Some(1 | 2) => 30_192,
        Some(3 | 4) => 30_195,
        Some(_) => 30_198,
        None => pirate_npc_type_for_system(sde, solar_system_id),
    };
    let count = (wave_number as usize).clamp(2, 4);
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let ball_id = snap.alloc_entity_id();
        out.push(Ball {
            id: ball_id,
            type_id: npc_type_id,
            position: DVec3::new(
                center[0] + (i as f64) * 2_500.0,
                center[1] + (wave_number as f64) * 1_500.0,
                center[2],
            ),
            velocity: DVec3::ZERO,
            max_velocity: 420.0,
            inertia: 1.0,
            mass: 2_500_000.0,
            radius: 180.0,
            speed_fraction: 0.75,
            mode: MovementMode::Stop,
        });
    }
    out
}

/// Builds wave NPC balls outside an active snapshot transaction using `db.with_mut_snapshot`.
pub fn build_wave_npc_balls(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    solar_system_id: SolarSystemId,
    wave_number: u8,
    center: [f64; 3],
    wormhole_class: Option<u8>,
) -> Vec<Ball> {
    db.with_mut_snapshot(|snap| {
        build_wave_npc_balls_in_snap(
            sde,
            snap,
            solar_system_id,
            wave_number,
            center,
            wormhole_class,
        )
    })
}

pub fn build_type_combat_state_from_sde(sde: &eve_sde::SdeRegistry, type_id: u32) -> eve_destiny::CombatState {
    if let Some(t) = sde.types.get(&type_id) {
        let a = &t.default_attributes;
        let shield = a.get(&eve_sde::attr_ids::SHIELD_CAPACITY).copied().unwrap_or(50.0);
        let armor = a.get(&eve_sde::attr_ids::ARMOR_HP).copied().unwrap_or(50.0);
        let hull = a.get(&eve_sde::attr_ids::HP_STRUCT).copied().unwrap_or(50.0);
        let cap = a.get(&eve_sde::attr_ids::CAPACITOR_CAPACITY).copied().unwrap_or(100.0);
        let sig = a.get(&eve_sde::attr_ids::SIGNATURE_RADIUS).copied().unwrap_or(t.radius.max(25.0));
        let shield_rech = a.get(&eve_sde::attr_ids::SHIELD_RECHARGE_RATE).copied().unwrap_or(120_000.0);
        let cap_rech = a.get(&eve_sde::attr_ids::RECHARGE_RATE).copied().unwrap_or(120_000.0);
        eve_destiny::CombatState {
            shield_hp: shield,
            max_shield_hp: shield,
            armor_hp: armor,
            max_armor_hp: armor,
            structure_hp: hull,
            max_structure_hp: hull,
            capacitor: cap,
            max_capacitor: cap,
            signature_radius: sig,
            shield_recharge_time_ms: shield_rech,
            capacitor_recharge_time_ms: cap_rech,
            ..eve_destiny::CombatState::default()
        }
    } else {
        eve_destiny::CombatState::default()
    }
}

#[cfg(test)]
#[path = "pve_exploration_seeding_tests.rs"]
mod pve_exploration_seeding_tests;

#[cfg(test)]
#[path = "pve_exploration_seeding_edges_tests.rs"]
mod pve_exploration_seeding_edges_tests;

