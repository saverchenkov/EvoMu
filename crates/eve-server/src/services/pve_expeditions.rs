//! `pve_expeditions` — Multi-step PvE Escalations and Expeditions (`feat:pve.escalations`, `feat:pve.expeditions`).
//!
//! Provides dynamic multi-step expedition progression in character journal/state with dynamic steps,
//! spawning of destination dungeon instances in destination solar systems, and step progression
//! when destination encounters are defeated.

#![forbid(unsafe_code)]

#[path = "pve_expeditions_ops.rs"]
mod ops;

use serde::{Deserialize, Serialize};

use crate::router::ServerContext;
use eve_db::lock_rank::AnyRwLock;
use eve_machonet::SessionState;
use crate::services::pve_exploration::{
    build_wave_npc_balls_in_snap, next_pve_seq, now_sec, pve_custom_info_err, PveRpcErrorCode,
    with_pve_exploration_reg_snap_db, ExplorationSiteId, PveExplorationRegistry, PveSiteInstance,
};
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SolarSystemId;

pub type CharacterId = i64;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EscalatingPathEntry {
    pub instance_id: i64,
    pub character_id: CharacterId,
    pub source_dungeon_id: u32,
    pub expedition_dungeon_id: u32,
    pub expedition_name: String,
    pub destination_solar_system_id: SolarSystemId,
    pub step_index: u8,
    pub total_steps: u8,
    pub journal_text: String,
    pub created_at_sec: u64,
    pub expires_at_sec: u64,
    pub dungeons_entered: Vec<u32>,
    #[serde(default)]
    pub journal_entry_template_id: u32,
}

impl EscalatingPathEntry {
    pub fn effective_journal_entry_template_id(&self) -> u32 {
        if self.journal_entry_template_id > 0 {
            self.journal_entry_template_id
        } else {
            280_000 + u32::from(self.step_index.max(1))
        }
    }
}

pub fn find_escalation_destination_system_sde(sde: &eve_sde::SdeRegistry, origin_sys_id: SolarSystemId) -> SolarSystemId {
    let mut candidate = origin_sys_id;
    let adj_systems: Vec<u32> = sde
        .jumps
        .values()
        .filter(|j| j.from_solar_system_id == origin_sys_id)
        .map(|j| j.to_solar_system_id)
        .collect();
    if let Some(&next) = adj_systems.first() {
        candidate = next;
    }
    if candidate == origin_sys_id {
        candidate = match origin_sys_id {
            30_000_142 => 30_000_144, // Jita -> Perimeter
            30_000_144 => 30_000_145, // Perimeter -> Urlen
            30_002_187 => 30_002_188, // Amarr
            30_002_659 => 30_002_660, // Dodixie
            30_002_510 => 30_002_511, // Rens
            other => (other + 1).max(30_000_001),
        };
    }
    candidate
}

pub fn find_escalation_destination_system(ctx: &ServerContext, origin_sys_id: SolarSystemId) -> SolarSystemId {
    find_escalation_destination_system_sde(&ctx.sde, origin_sys_id)
}

pub fn expedition_dungeon_chain(source_dungeon_id: u32) -> (u32, &'static str, u8) {
    match source_dungeon_id {
        // Guristas
        1420 => (1420, "Guristas Scout Outpost", 3),
        1215 | 1421 => (1421, "Guristas Hallucinogen Supply Waypoint", 3),
        1232 | 1422 => (1422, "Chasing the Dragon", 4),
        2283 | 2402 => (2402, "Guristas Fleet Staging Point", 4),
        2134 | 2321 | 2403 => (2403, "The Maze", 4),

        // Blood Raiders
        2141 | 1430 => (1430, "Blood Raider Scout Outpost", 3),
        1218 | 1431 => (1431, "Blood Raider Crimson Hand Supply Depot", 3),
        1229 | 1432 => (1432, "Blood Raider Fleet Staging Point", 4),
        2282 | 2410 => (2410, "Blood Raider Fleet Staging Point 2", 4),
        2319 | 2411 => (2411, "Crimson Gauntlet", 4),

        // Sansha's Nation
        2135 | 1440 => (1440, "Sansha Scout Outpost", 3),
        1216 | 1441 => (1441, "Sansha Supply Yard", 3),
        1230 | 1442 => (1442, "Sansha Fleet Staging Point", 4),
        2290 | 2420 => (2420, "Centus Assembly Complex", 4),
        2327 | 2421 => (2421, "True Creations Research Facility", 4),

        // Serpentis
        2140 | 1450 => (1450, "Serpentis Scout Outpost", 3),
        1217 | 1451 => (1451, "Serpentis Supply Depot", 3),
        1231 | 1452 => (1452, "Serpentis Fleet Staging Point", 4),
        2300 | 2430 => (2430, "Serpentis Fleet Staging Point 2", 4),
        2330 | 2431 => (2431, "Serpentis Corporation Hydroponics Site", 4),

        // Angel Cartel
        2132 | 1410 => (1410, "Angel Scout Outpost", 3),
        1214 | 1411 => (1411, "Angel Cartel Supply Waypoint", 3),
        1228 | 1412 => (1412, "Angel Fleet Staging Point", 4),
        2115 | 2525 => (2525, "Angel Domination Fleet Staging Point 2.", 4),
        2311 | 2396 => (2396, "Angel Cartel Naval Shipyard", 4),

        // Fallbacks based on dungeon ID ranges
        d if d < 1500 => (1420, "Pirate Scout Outpost", 3),
        d if d < 2200 => (1422, "Pirate Outpost Escalation", 4),
        d if d < 2300 => (2402, "Pirate Fleet Staging Point", 4),
        _ => (2403, "The Maze", 4),
    }
}

pub fn expedition_dungeon_for_step(base_dungeon_id: u32, step_index: u8) -> u32 {
    base_dungeon_id + (step_index.saturating_sub(1) as u32)
}

/// Synthetic per-site escalation probabilities (`PVE-075`).
///
/// // DERIVED: Probability weights are calibrated around the 20% CombatAnomaly baseline across
/// site tiers, DED ratings, and SDE dungeon name/difficulty tiers; exact drop rates are not
/// present in EVE SDE.
pub fn escalation_chance_for_site(
    sde: &eve_sde::SdeRegistry,
    site_category: &str,
    dungeon_id: u32,
    ded_rating: Option<u8>,
) -> f64 {
    // DERIVED: synthetic per-tier probabilities (not imported from SDE).
    const DED_LOW_CHANCE: f64 = 0.12;
    const DED_MID_CHANCE: f64 = 0.18;
    const DED_HIGH_CHANCE: f64 = 0.25;
    const ANOM_HIDEAWAY_CHANCE: f64 = 0.20;
    const ANOM_BURROW_REFUGE_DEN_CHANCE: f64 = 0.21;
    const ANOM_RALLY_PORT_HUB_CHANCE: f64 = 0.23;
    const ANOM_HAVEN_CHANCE: f64 = 0.25;
    const ANOM_SANCTUM_CHANCE: f64 = 0.28;
    const COMBAT_SIGNATURE_BASE_CHANCE: f64 = 0.20;
    const COMBAT_SIGNATURE_HIGH_CHANCE: f64 = 0.24;

    if let Some(rating) = ded_rating.filter(|&r| site_category == "DED" && (1..=10).contains(&r)) {
        return match rating {
            1..=3 => DED_LOW_CHANCE,
            4..=6 => DED_MID_CHANCE,
            _ => DED_HIGH_CHANCE,
        };
    }
    match site_category {
        "DED" => DED_MID_CHANCE,
        "CombatAnomaly" => {
            let lower = sde
                .dungeons
                .get(&dungeon_id)
                .map(|d| d.name.to_ascii_lowercase())
                .unwrap_or_default();
            if lower.contains("sanctum") {
                ANOM_SANCTUM_CHANCE
            } else if lower.contains("haven") {
                ANOM_HAVEN_CHANCE
            } else if lower.contains("rally point")
                || lower.contains("port")
                || lower.contains("hub")
                || lower.contains("vigil")
            {
                ANOM_RALLY_PORT_HUB_CHANCE
            } else if lower.contains("burrow")
                || lower.contains("refuge")
                || lower.contains("den")
                || lower.contains("yard")
                || lower.contains("watch")
            {
                ANOM_BURROW_REFUGE_DEN_CHANCE
            } else {
                ANOM_HIDEAWAY_CHANCE
            }
        }
        "CombatSignature" => {
            let diff = sde
                .dungeons
                .get(&dungeon_id)
                .and_then(|d| d.difficulty)
                .unwrap_or(0);
            if diff >= 5 {
                COMBAT_SIGNATURE_HIGH_CHANCE
            } else {
                COMBAT_SIGNATURE_BASE_CHANCE
            }
        }
        _ => 0.0,
    }
}

pub fn roll_escalation_chance_for_site(
    rng: &crate::rng::MechanicRng,
    sde: &eve_sde::SdeRegistry,
    site_category: &str,
    dungeon_id: u32,
    ded_rating: Option<u8>,
) -> bool {
    let chance = escalation_chance_for_site(sde, site_category, dungeon_id, ded_rating);
    chance > 0.0 && rng.roll(chance)
}

pub fn roll_escalation_chance(ctx: &ServerContext) -> bool {
    roll_escalation_chance_for_site(&ctx.mechanic_rng, &ctx.sde, "CombatSignature", 0, None)
}

#[allow(clippy::too_many_arguments)]
pub async fn create_escalation_expedition_with_options_core(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    sde: &std::sync::Arc<eve_sde::SdeRegistry>,
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    char_id: CharacterId,
    solar_system_id: SolarSystemId,
    source_dungeon_id: u32,
    target_dungeon_id: Option<u32>,
    target_title: Option<&str>,
    _pos: [f64; 3],
) -> Option<EscalatingPathEntry> {
    let chain_seed_did = target_dungeon_id
        .filter(|&id| id > 0 && sde.dungeons.contains_key(&id))
        .unwrap_or(source_dungeon_id);
    let chain = ops::resolve_sde_escalation_chain(sde, chain_seed_did, solar_system_id);
    let exp_base_did = target_dungeon_id
        .filter(|&id| id > 0)
        .unwrap_or_else(|| chain.dungeon_for_step(1));
    let exp_name = target_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| sde.dungeons.get(&exp_base_did).map(|d| d.name.trim().to_string()))
        .unwrap_or_else(|| chain.expedition_name.clone());
    let total_steps = chain.total_steps;
    let dest_sys_id = find_escalation_destination_system_sde(sde, solar_system_id);
    let journal_text = ops::format_escalation_journal_text(
        sde,
        &exp_name,
        1,
        total_steps,
        exp_base_did,
        dest_sys_id,
    );

    let (entry, _created_ts) = crate::services::pve_exploration::with_pve_exploration_reg_db(db, db.clock().now_unix_secs(), |reg| {
        let ts = now_sec(reg);
        let inst_id = 910_000 + next_pve_seq(reg);
        let e = EscalatingPathEntry {
            instance_id: inst_id,
            character_id: char_id,
            source_dungeon_id,
            expedition_dungeon_id: exp_base_did,
            expedition_name: exp_name.clone(),
            destination_solar_system_id: dest_sys_id,
            step_index: 1,
            total_steps,
            journal_text,
            created_at_sec: ts,
            expires_at_sec: ts + 86_400,
            dungeons_entered: vec![source_dungeon_id],
            journal_entry_template_id: chain.journal_template_id,
        };
        reg.escalations_by_char.entry(char_id).or_default().push(e.clone());
        (e, ts)
    });

    let dest_pos = [
        -45_000_000.0 + (entry.step_index as f64) * 5_000_000.0,
        15_000_000.0,
        30_000_000.0,
    ];
    db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        let bm_id = snap.next_entity_id;
        snap.bookmarks.insert(
            bm_id,
            eve_db::BookmarkRecord {
                bookmark_id: bm_id,
                owner_id: char_id,
                label: format!("Escalation: {} [Step 1/{total_steps}]", entry.expedition_name),
                solar_system_id: dest_sys_id,
                x: dest_pos[0],
                y: dest_pos[1],
                z: dest_pos[2],
                item_id: Some(entry.instance_id),
                memo: entry.journal_text.clone(),
                folder_id: None,
                is_shared: false,
            },
        );
        snap.item_positions.insert(bm_id, dest_pos);
        if entry.expires_at_sec > 0 {
            snap.bookmark_expiries.insert(bm_id, entry.expires_at_sec);
        }
    });

    spawn_expedition_site_instance_core(sde, systems, db, &entry).await;
    Some(entry)
}

pub async fn create_escalation_expedition_core(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    sde: &std::sync::Arc<eve_sde::SdeRegistry>,
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    char_id: CharacterId,
    solar_system_id: SolarSystemId,
    source_dungeon_id: u32,
    _dungeon_name: &str,
    pos: [f64; 3],
) -> Option<EscalatingPathEntry> {
    create_escalation_expedition_with_options_core(
        db,
        sde,
        systems,
        char_id,
        solar_system_id,
        source_dungeon_id,
        None,
        None,
        pos,
    )
    .await
}

pub fn expedition_sig_id(instance_id: i64, step_index: u8) -> String {
    let h = instance_id
        .unsigned_abs()
        .wrapping_mul(31)
        .wrapping_add(u64::from(step_index));
    let c0 = (b'A' + ((h % 26) as u8)) as char;
    let c1 = (b'A' + (((h / 26) % 26) as u8)) as char;
    let c2 = (b'A' + (((h / 676) % 26) as u8)) as char;
    let num = ((h / 17_576) % 900) + 100;
    format!("{c0}{c1}{c2}-{num:03}")
}

fn dungeon_scan_strength(sde: &eve_sde::SdeRegistry, dungeon_id: u32) -> f64 {
    sde.dungeons
        .get(&dungeon_id)
        .and_then(|d| d.difficulty)
        .map(|diff| (1.0 / (diff.max(1) as f64)).clamp(0.05, 1.0))
        .unwrap_or(0.5)
}

fn register_and_emit_expedition_signature(
    ctx: &ServerContext,
    entry: &EscalatingPathEntry,
    exp_pos: [f64; 3],
) {
    let sig_id = expedition_sig_id(entry.instance_id, entry.step_index);
    let scan_strength = dungeon_scan_strength(&ctx.sde, entry.expedition_dungeon_id);
    crate::services::notify_emitters_space_dungeons::emit_cosmic_signature_added(
        ctx,
        entry.destination_solar_system_id,
        &sig_id,
        &entry.expedition_name,
        exp_pos,
    );
    ctx.db.with_mut_snapshot(|snap| {
        if let Some(list) = snap.cosmic_signatures.get_mut(&entry.destination_solar_system_id) {
            if let Some(sig) = list.iter_mut().find(|s| s.signature_id == sig_id) {
                sig.signal_strength = scan_strength;
            }
        }
    });
    crate::services::notify_emitters_tournaments_anomalies::emit_dungeon_instance_added(
        ctx,
        entry.destination_solar_system_id,
        entry.instance_id,
        i64::from(entry.expedition_dungeon_id),
        &sig_id,
        scan_strength,
    );
}

pub async fn create_escalation_expedition(
    ctx: &ServerContext,
    char_id: CharacterId,
    solar_system_id: SolarSystemId,
    source_dungeon_id: u32,
    dungeon_name: &str,
    pos: [f64; 3],
) -> Option<EscalatingPathEntry> {
    let entry = create_escalation_expedition_core(&ctx.db, &ctx.sde, &ctx.systems, char_id, solar_system_id, source_dungeon_id, dungeon_name, pos).await?;
    let exp_pos = [
        -45_000_000.0 + (entry.step_index as f64) * 5_000_000.0,
        15_000_000.0,
        30_000_000.0,
    ];
    let _ = crate::services::pve_dungeon_runtime::spawn_sde_dungeon_runtime_instance(
        ctx,
        char_id,
        entry.destination_solar_system_id,
        entry.expedition_dungeon_id,
        "Expedition",
        exp_pos,
        false,
    )
    .await;
    crate::services::notify_emitters_space_dungeons::emit_escalation_created_or_advanced(
        ctx,
        char_id,
        entry.instance_id,
        entry.expedition_dungeon_id,
        true,
    );
    register_and_emit_expedition_signature(ctx, &entry, exp_pos);
    Some(entry)
}

pub async fn spawn_expedition_site_instance_core(
    sde: &std::sync::Arc<eve_sde::SdeRegistry>,
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    db: &std::sync::Arc<eve_db::WorldRepository>,
    entry: &EscalatingPathEntry,
) {
    let dest_sys = entry.destination_solar_system_id;
    let site_id = format!("EXP-{}-{}", entry.instance_id, entry.step_index);
    let pos = [
        -45_000_000.0 + (entry.step_index as f64) * 5_000_000.0,
        15_000_000.0,
        30_000_000.0,
    ];
    // Always allocate and persist Wave-1 NPC ball IDs inside DB snapshot without touching `systems`
    // so remote Cold destination systems stay Cold until activation, when
    // `collect_activation_expedition_balls` materializes surviving wave NPCs into the ballpark (#1542).
    let initial_balls = with_pve_exploration_reg_snap_db(db, db.clock().now_unix_secs(), |reg, snap| {
        let initial_balls = build_wave_npc_balls_in_snap(sde, snap, dest_sys, 1, pos, None);
        let spawned_ids: Vec<i64> = initial_balls.iter().map(|b| b.id).collect();
        let has_guards = !spawned_ids.is_empty();
        let exp_site_inst_id = ExplorationSiteId::new(snap.alloc_entity_id());
        reg.assign_site_instance_id(&site_id, exp_site_inst_id);
        let sites = reg.sites_by_system.entry(dest_sys).or_default();
        sites.retain(|s| s.site_id != site_id);
        sites.push(PveSiteInstance {
            site_id,
            dungeon_id: entry.expedition_dungeon_id,
            dungeon_name: format!(
                "{} [Step {}/{}]",
                entry.expedition_name, entry.step_index, entry.total_steps
            ),
            solar_system_id: dest_sys,
            site_category: "Expedition".into(),
            ded_rating: None,
            wormhole_class: None,
            position: pos,
            probe_required: false,
            signal_strength: 1.0,
            current_room: 1,
            total_rooms: ops::sde_dungeon_room_count(sde, entry.expedition_dungeon_id),
            current_wave: 1,
            total_waves: 2,
            active_npc_ball_ids: spawned_ids,
            hackable_can_ids: Vec::new(),
            npc_guards_spawned: has_guards,
            ghost_timer_started_at: None,
            ghost_detonate_after_sec: 0,
            ghost_detonated: false,
            sleeper_rift_stabilized: true,
            sleeper_sentry_disabled: true,
            sleeper_gas_cloud_active: false,
            cleared: false,
            created_unix: entry.created_at_sec,
            lifetime_seconds: entry.expires_at_sec.saturating_sub(entry.created_at_sec),
            expedition_instance_id: Some(entry.instance_id),
            gate_ball_id: None,
            ..Default::default()
        });
        initial_balls
    });

    if let Some(sys_handle) = systems.get_handle(dest_sys) {
        for b in initial_balls {
            let cs = crate::services::pve_exploration_seeding::build_type_combat_state_from_sde(
                sde,
                b.type_id,
            );
            let _ = sys_handle.spawn_ball_with_combat(b, cs).await;
        }
    }
}

/// Pure read-only collection of active wave NPC balls for non-cleared, non-expired `"Expedition"`
/// sites in `solar_system_id` so system activation hydrates Cold destination systems (`#1542`).
pub(crate) fn collect_activation_expedition_balls(
    snap: &eve_db::WorldStateSnapshot,
    sde: &eve_sde::SdeRegistry,
    solar_system_id: SolarSystemId,
    now_unix: u64,
) -> Vec<(eve_destiny::Ball, eve_destiny::CombatState)> {
    let Some(note) = snap
        .owner_notes
        .get(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
    else {
        return Vec::new();
    };
    let Ok(reg) = serde_json::from_str::<PveExplorationRegistry>(&note.note) else {
        return Vec::new();
    };
    let Some(sites) = reg.sites_by_system.get(&solar_system_id) else {
        return Vec::new();
    };
    let npc_type_id =
        crate::services::pve_exploration_seeding::pirate_npc_type_for_system(sde, solar_system_id);
    let mut out = Vec::new();
    for site in sites {
        if site.site_category != "Expedition"
            || site.cleared
            || site.active_npc_ball_ids.is_empty()
            || crate::services::pve_exploration::is_site_expired_in_reg(&reg, site, now_unix)
        {
            continue;
        }
        for (i, &bid) in site.active_npc_ball_ids.iter().enumerate() {
            let ball = eve_destiny::Ball {
                id: bid,
                type_id: npc_type_id,
                position: glam::DVec3::new(
                    site.position[0] + (i as f64) * 2_500.0,
                    site.position[1] + (site.current_wave as f64) * 1_500.0,
                    site.position[2],
                ),
                velocity: glam::DVec3::ZERO,
                max_velocity: 420.0,
                inertia: 1.0,
                mass: 2_500_000.0,
                radius: 180.0,
                speed_fraction: 0.75,
                mode: eve_destiny::MovementMode::Stop,
            };
            let cs = crate::services::pve_exploration_seeding::build_type_combat_state_from_sde(
                sde,
                npc_type_id,
            );
            out.push((ball, cs));
        }
    }
    out
}

pub async fn spawn_expedition_site_instance(
    ctx: &ServerContext,
    entry: &EscalatingPathEntry,
) {
    spawn_expedition_site_instance_core(&ctx.sde, &ctx.systems, &ctx.db, entry).await;
}

fn remove_escalation_bookmarks_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    char_id: CharacterId,
    instance_ids: &[i64],
) {
    let mut removed_bm_ids = Vec::new();
    snap.bookmarks.retain(|bm_id, b| {
        let remove = b.owner_id == char_id
            && b.item_id.is_some_and(|iid| instance_ids.contains(&iid));
        if remove {
            removed_bm_ids.push(*bm_id);
        }
        !remove
    });
    for bm_id in removed_bm_ids {
        snap.bookmark_expiries.remove(&bm_id);
        snap.item_positions.remove(&bm_id);
    }
}

fn collect_and_despawn_escalation_runtime_instances(
    db: &eve_db::WorldRepository,
    char_id: CharacterId,
    targets: &[(SolarSystemId, u32)],
) -> Vec<(SolarSystemId, Vec<i64>)> {
    if targets.is_empty() {
        return Vec::new();
    }
    db.with_mut_snapshot(|snap| {
        let mut removed_by_sys: std::collections::HashMap<SolarSystemId, Vec<i64>> =
            std::collections::HashMap::new();
        for inst in snap.dungeon_runtime.instances.values_mut() {
            if inst.despawned
                || inst.owner_char_id != char_id
                || !matches!(inst.category.as_str(), "Expedition" | "Escalation")
                || !targets
                    .iter()
                    .any(|&(sys_id, did)| inst.solar_system_id == sys_id && inst.dungeon_id == did)
            {
                continue;
            }
            let entry = removed_by_sys.entry(inst.solar_system_id).or_default();
            if let Some(eg) = inst.entry_gate_ball_id.take() {
                entry.push(eg);
            }
            for room in &mut inst.rooms {
                if let Some(g) = room.gate_ball_id.take() {
                    entry.push(g);
                }
                for obj in &mut room.objects {
                    if obj.spawned && obj.ball_id > 0 {
                        entry.push(obj.ball_id);
                        obj.spawned = false;
                    }
                }
                for grp in &mut room.npc_groups {
                    entry.extend(grp.npc_ball_ids.drain(..));
                    grp.cleared = true;
                }
                room.cleared = true;
            }
            inst.despawned = true;
        }
        removed_by_sys.into_iter().collect()
    })
}

pub(crate) fn merge_despawn_ball_batches(
    primary: Vec<(SolarSystemId, Vec<i64>)>,
    secondary: Vec<(SolarSystemId, Vec<i64>)>,
) -> Vec<(SolarSystemId, Vec<i64>)> {
    let mut merged: std::collections::BTreeMap<SolarSystemId, Vec<i64>> =
        std::collections::BTreeMap::new();
    for (sys_id, balls) in primary.into_iter().chain(secondary) {
        if balls.is_empty() {
            continue;
        }
        let bucket = merged.entry(sys_id).or_default();
        for bid in balls {
            if !bucket.contains(&bid) {
                bucket.push(bid);
            }
        }
    }
    merged.into_iter().collect()
}

fn clear_and_drain_escalation_sites_in_reg(
    reg: &mut PveExplorationRegistry,
    site_ids: &[String],
    inst_ids: &[i64],
) -> Vec<(SolarSystemId, Vec<i64>)> {
    let mut batches: std::collections::BTreeMap<SolarSystemId, Vec<i64>> =
        std::collections::BTreeMap::new();
    for sites in reg.sites_by_system.values_mut() {
        for s in sites.iter_mut() {
            let matches_site = site_ids.iter().any(|sid| sid == &s.site_id);
            let matches_inst = s
                .expedition_instance_id
                .is_some_and(|iid| inst_ids.contains(&iid));
            if matches_site || matches_inst {
                s.cleared = true;
                if !s.active_npc_ball_ids.is_empty() {
                    batches
                        .entry(s.solar_system_id)
                        .or_default()
                        .extend(s.active_npc_ball_ids.drain(..));
                }
            }
        }
    }
    batches.into_iter().collect()
}

pub(crate) fn despawn_escalation_balls_in_loaded_systems(
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    batches: Vec<(SolarSystemId, Vec<i64>)>,
) -> impl std::future::Future<Output = ()> + Send {
    let systems = std::sync::Arc::clone(systems);
    async move {
        for (sys_id, balls) in batches {
            if let Some(sys_handle) = systems.get_handle(sys_id) {
                for bid in balls {
                    let _ = sys_handle.remove_ball(bid).await;
                }
            }
        }
    }
}

/// Returns `true` when an escalation entry carries a finite expiry timestamp that has elapsed.
pub(crate) fn is_escalation_entry_expired(entry: &EscalatingPathEntry, now: u64) -> bool {
    entry.expires_at_sec > 0 && now >= entry.expires_at_sec
}

/// Returns `true` when `reg.escalations_by_char` holds an expired entry for `instance_id`.
pub(crate) fn linked_escalation_is_expired(
    reg: &PveExplorationRegistry,
    instance_id: i64,
    now: u64,
) -> bool {
    reg.escalations_by_char
        .values()
        .flatten()
        .any(|e| e.instance_id == instance_id && is_escalation_entry_expired(e, now))
}

#[derive(Default)]
pub(crate) struct PrunedEscalationsCleanup {
    pub(crate) expired_by_char: Vec<(CharacterId, Vec<EscalatingPathEntry>, Vec<(SolarSystemId, u32)>)>,
    pub(crate) site_npc_batches: Vec<(SolarSystemId, Vec<i64>)>,
}

/// Removes expired escalation entries matching `instance_id` and clears/drains their sites.
pub(crate) fn prune_expired_escalation_for_instance_in_reg(
    reg: &mut PveExplorationRegistry,
    instance_id: i64,
    now: u64,
) -> PrunedEscalationsCleanup {
    let mut expired_by_char = Vec::new();
    let mut site_ids = Vec::new();
    let mut inst_ids = Vec::new();
    let char_ids: Vec<CharacterId> = reg.escalations_by_char.keys().copied().collect();
    for cid in char_ids {
        let Some(list) = reg.escalations_by_char.get_mut(&cid) else {
            continue;
        };
        let mut expired = Vec::new();
        let mut kept = Vec::new();
        for e in list.drain(..) {
            if e.instance_id == instance_id && is_escalation_entry_expired(&e, now) {
                site_ids.push(format!("EXP-{}-{}", e.instance_id, e.step_index));
                if !inst_ids.contains(&e.instance_id) {
                    inst_ids.push(e.instance_id);
                }
                expired.push(e);
            } else {
                kept.push(e);
            }
        }
        *list = kept;
        if !expired.is_empty() {
            let remaining_active: Vec<(SolarSystemId, u32)> = list
                .iter()
                .filter(|e| !is_escalation_entry_expired(e, now))
                .map(|e| (e.destination_solar_system_id, e.expedition_dungeon_id))
                .collect();
            expired_by_char.push((cid, expired, remaining_active));
        }
    }
    let site_npc_batches = if site_ids.is_empty() && inst_ids.is_empty() {
        Vec::new()
    } else {
        clear_and_drain_escalation_sites_in_reg(reg, &site_ids, &inst_ids)
    };
    PrunedEscalationsCleanup {
        expired_by_char,
        site_npc_batches,
    }
}

/// Despawns DB runtime instances, bookmarks, and cosmic signatures for pruned expired escalations.
pub(crate) fn despawn_expired_escalations_in_db(
    db: &eve_db::WorldRepository,
    expired_by_char: &[(CharacterId, Vec<EscalatingPathEntry>, Vec<(SolarSystemId, u32)>)],
    site_npc_batches: Vec<(SolarSystemId, Vec<i64>)>,
) -> Vec<(SolarSystemId, Vec<i64>)> {
    let mut removed_balls = site_npc_batches;
    let mut has_expired = false;
    for (char_id, expired, remaining_active) in expired_by_char {
        if expired.is_empty() {
            continue;
        }
        has_expired = true;
        let despawn_targets: Vec<(SolarSystemId, u32)> = expired
            .iter()
            .filter(|e| {
                !remaining_active.iter().any(|&(sys_id, did)| {
                    sys_id == e.destination_solar_system_id && did == e.expedition_dungeon_id
                })
            })
            .map(|e| (e.destination_solar_system_id, e.expedition_dungeon_id))
            .collect();
        let runtime_balls =
            collect_and_despawn_escalation_runtime_instances(db, *char_id, &despawn_targets);
        removed_balls = merge_despawn_ball_batches(removed_balls, runtime_balls);
    }
    if has_expired {
        db.with_mut_snapshot(|snap| {
            for (char_id, expired, _) in expired_by_char {
                if expired.is_empty() {
                    continue;
                }
                let expired_instance_ids: Vec<i64> =
                    expired.iter().map(|e| e.instance_id).collect();
                remove_escalation_bookmarks_in_snap(snap, *char_id, &expired_instance_ids);
                for e in expired {
                    let sig_id = expedition_sig_id(e.instance_id, e.step_index);
                    if let Some(sigs) =
                        snap.cosmic_signatures.get_mut(&e.destination_solar_system_id)
                    {
                        for s in sigs.iter_mut().filter(|s| s.signature_id == sig_id) {
                            s.collapsed = true;
                        }
                    }
                }
            }
        });
    }
    removed_balls
}

pub(crate) async fn finalize_expired_escalation_pruning_core(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    cleanup: PrunedEscalationsCleanup,
    extra_balls: Vec<(SolarSystemId, Vec<i64>)>,
) {
    let combined = merge_despawn_ball_batches(cleanup.site_npc_batches, extra_balls);
    let removed_balls = despawn_expired_escalations_in_db(db, &cleanup.expired_by_char, combined);
    if !removed_balls.is_empty() {
        despawn_escalation_balls_in_loaded_systems(systems, removed_balls).await;
    }
}

pub(crate) fn emit_pruned_escalation_notifications(
    ctx: &ServerContext,
    expired_by_char: &[(CharacterId, Vec<EscalatingPathEntry>)],
) {
    for (char_id, expired_entries) in expired_by_char {
        if expired_entries.is_empty() {
            continue;
        }
        for e in expired_entries {
            let sig_id = expedition_sig_id(e.instance_id, e.step_index);
            crate::services::notify_emitters_tournaments_anomalies::emit_dungeon_instance_removed(
                ctx,
                e.destination_solar_system_id,
                e.instance_id,
                &sig_id,
                i64::from(e.expedition_dungeon_id),
            );
        }
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(*char_id),
            crate::router::notify_registry::OnEscalatingPathChange,
        );
    }
}

pub async fn advance_expedition_step_core(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    sde: &std::sync::Arc<eve_sde::SdeRegistry>,
    systems: &std::sync::Arc<crate::system_actor::SystemRegistry>,
    char_id: CharacterId,
    instance_id: i64,
) -> Result<Option<EscalatingPathEntry>, BridgeRpcError> {
    let mut updated_entry = None;
    let mut completed = false;
    let mut expired_pruned: Option<EscalatingPathEntry> = None;
    let mut prev_runtime_target: Option<(SolarSystemId, u32)> = None;
    let mut remaining_active_targets: Vec<(SolarSystemId, u32)> = Vec::new();
    let mut cleared_site_ids: Vec<String> = Vec::new();
    let mut cleared_inst_ids: Vec<i64> = Vec::new();

    let site_npc_batches = crate::services::pve_exploration::with_pve_exploration_reg_db(
        db,
        db.clock().now_unix_secs(),
        |reg| {
            let ts = now_sec(reg);
            if let Some(list) = reg.escalations_by_char.get_mut(&char_id) {
                if let Some(pos) = list.iter().position(|e| e.instance_id == instance_id) {
                    if is_escalation_entry_expired(&list[pos], ts) {
                        let expired = list.remove(pos);
                        cleared_site_ids
                            .push(format!("EXP-{}-{}", expired.instance_id, expired.step_index));
                        cleared_inst_ids.push(instance_id);
                        expired_pruned = Some(expired);
                    } else {
                        let entry = &mut list[pos];
                        prev_runtime_target =
                            Some((entry.destination_solar_system_id, entry.expedition_dungeon_id));
                        cleared_site_ids
                            .push(format!("EXP-{}-{}", entry.instance_id, entry.step_index));
                        entry.dungeons_entered.push(entry.expedition_dungeon_id);

                        if entry.step_index < entry.total_steps {
                            entry.step_index += 1;
                            let next_dest = find_escalation_destination_system_sde(
                                sde,
                                entry.destination_solar_system_id,
                            );
                            entry.destination_solar_system_id = next_dest;
                            let chain = ops::resolve_sde_escalation_chain(
                                sde,
                                entry.source_dungeon_id,
                                next_dest,
                            );
                            entry.expedition_dungeon_id = chain.dungeon_for_step(entry.step_index);
                            if let Some(d) = sde.dungeons.get(&entry.expedition_dungeon_id) {
                                entry.expedition_name = d.name.trim().to_string();
                            }
                            entry.expires_at_sec = ts + 86_400;
                            entry.journal_text = ops::format_escalation_journal_text(
                                sde,
                                &entry.expedition_name,
                                entry.step_index,
                                entry.total_steps,
                                entry.expedition_dungeon_id,
                                next_dest,
                            );
                            updated_entry = Some(entry.clone());
                        } else {
                            completed = true;
                            cleared_inst_ids.push(instance_id);
                            let mut done_entry = entry.clone();
                            done_entry.journal_text = format!(
                                "Expedition '{}' has been fully completed! All pirate overseers neutralized.",
                                done_entry.expedition_name
                            );
                            list.retain(|e| e.instance_id != instance_id);
                            updated_entry = Some(done_entry);
                        }
                    }
                    remaining_active_targets = list
                        .iter()
                        .filter(|e| !is_escalation_entry_expired(e, ts))
                        .map(|e| (e.destination_solar_system_id, e.expedition_dungeon_id))
                        .collect();
                }
            }
            if cleared_site_ids.is_empty() && cleared_inst_ids.is_empty() {
                Vec::new()
            } else {
                clear_and_drain_escalation_sites_in_reg(reg, &cleared_site_ids, &cleared_inst_ids)
            }
        },
    );

    if let Some(expired_entry) = expired_pruned {
        finalize_expired_escalation_pruning_core(
            db,
            systems,
            PrunedEscalationsCleanup {
                expired_by_char: vec![(char_id, vec![expired_entry], remaining_active_targets)],
                site_npc_batches,
            },
            Vec::new(),
        )
        .await;
        return Ok(None);
    }

    let runtime_balls = if let Some((prev_sys, prev_did)) = prev_runtime_target {
        if !remaining_active_targets.contains(&(prev_sys, prev_did)) {
            collect_and_despawn_escalation_runtime_instances(db, char_id, &[(prev_sys, prev_did)])
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    let despawn_batches = merge_despawn_ball_batches(site_npc_batches, runtime_balls);
    if !despawn_batches.is_empty() {
        despawn_escalation_balls_in_loaded_systems(systems, despawn_batches).await;
    }

    if let Some(ref entry) = updated_entry {
        if !completed {
            spawn_expedition_site_instance_core(sde, systems, db, entry).await;
            let dest_pos = [
                -45_000_000.0 + (entry.step_index as f64) * 5_000_000.0,
                15_000_000.0,
                30_000_000.0,
            ];

            db.with_mut_snapshot(|snap| {
                if let Some(bm) = snap
                    .bookmarks
                    .values_mut()
                    .find(|b| b.owner_id == char_id && b.item_id == Some(instance_id))
                {
                    let bm_id = bm.bookmark_id;
                    bm.solar_system_id = entry.destination_solar_system_id;
                    bm.x = dest_pos[0];
                    bm.y = dest_pos[1];
                    bm.z = dest_pos[2];
                    bm.label = format!(
                        "Escalation: {} [Step {}/{}]",
                        entry.expedition_name, entry.step_index, entry.total_steps
                    );
                    bm.memo = entry.journal_text.clone();
                    snap.item_positions.insert(bm_id, dest_pos);
                    if entry.expires_at_sec > 0 {
                        snap.bookmark_expiries.insert(bm_id, entry.expires_at_sec);
                    } else {
                        snap.bookmark_expiries.remove(&bm_id);
                    }
                }
            });
        } else {
            let dest_sys = entry.destination_solar_system_id;
            let pos = [
                -45_000_000.0 + (entry.step_index as f64) * 5_000_000.0,
                15_000_000.0,
                30_000_000.0,
            ];
            crate::services::pve_exploration::drop_site_loot_into_space_core(db, systems, dest_sys, char_id, pos, 19419, 1).await;

            db.with_mut_snapshot(|snap| {
                remove_escalation_bookmarks_in_snap(snap, char_id, &[instance_id]);
            });
        }
    }

    Ok(updated_entry)
}

pub async fn advance_expedition_step(
    ctx: &ServerContext,
    char_id: CharacterId,
    instance_id: i64,
) -> Result<Option<EscalatingPathEntry>, BridgeRpcError> {
    let prev_info = crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
        reg.escalations_by_char
            .get(&char_id)
            .and_then(|list| list.iter().find(|e| e.instance_id == instance_id))
            .map(|e| (e.destination_solar_system_id, e.expedition_dungeon_id, e.step_index))
    });
    let updated = advance_expedition_step_core(&ctx.db, &ctx.sde, &ctx.systems, char_id, instance_id).await?;
    if let Some((prev_sys, prev_did, prev_step)) = prev_info {
        let old_sig_id = expedition_sig_id(instance_id, prev_step);
        ctx.db.with_mut_snapshot(|snap| {
            if let Some(list) = snap.cosmic_signatures.get_mut(&prev_sys) {
                for sig in list.iter_mut().filter(|s| s.signature_id == old_sig_id) {
                    sig.collapsed = true;
                }
            }
        });
        crate::services::notify_emitters_tournaments_anomalies::emit_dungeon_instance_removed(
            ctx,
            prev_sys,
            instance_id,
            &old_sig_id,
            i64::from(prev_did),
        );
        if let Some(ref entry) = updated {
            crate::services::notify_emitters_space_dungeons::emit_escalation_created_or_advanced(
                ctx,
                char_id,
                entry.instance_id,
                entry.expedition_dungeon_id,
                true,
            );
            if entry.step_index > prev_step {
                let exp_pos = [
                    -45_000_000.0 + (entry.step_index as f64) * 5_000_000.0,
                    15_000_000.0,
                    30_000_000.0,
                ];
                register_and_emit_expedition_signature(ctx, entry, exp_pos);
            }
        } else {
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnEscalatingPathChange,
            );
        }
    }
    Ok(updated)
}

pub(crate) fn emit_expedition_destruction_notifications(
    db: &eve_db::WorldRepository,
    pending_notifications: &dyn AnyRwLock<
        std::collections::HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>,
    >,
    notify_tx: &tokio::sync::broadcast::Sender<(
        i64,
        crate::router::cache_notifications::PendingMachoNotification,
    )>,
    cleared_sys_and_did: Option<(SolarSystemId, u32)>,
    new_escalation: Option<&EscalatingPathEntry>,
    advanced_step: Option<&EscalatingPathEntry>,
) {
    if let Some(esc) = new_escalation {
        let sig_id = expedition_sig_id(esc.instance_id, esc.step_index);
        let instance = PyRep::keyval([
            ("instanceID", PyRep::Integer(esc.instance_id)),
            ("dungeonID", PyRep::Integer(i64::from(esc.expedition_dungeon_id))),
            ("signatureID", PyRep::String(sig_id)),
            ("scanStrengthValue", PyRep::Real(0.5)),
        ]);
        crate::router::notify_registry::emit_typed_to_solar_system_in_space_core(
            db,
            pending_notifications,
            notify_tx,
            esc.destination_solar_system_id,
            crate::router::notify_registry::OnDungeonInstanceAdded {
                solar_system_id: i64::from(esc.destination_solar_system_id),
                instance,
            },
        );
    }

    if let Some(esc) = advanced_step {
        let has_more_steps = esc.dungeons_entered.len() < usize::from(esc.total_steps);
        let prev_step = if has_more_steps {
            esc.step_index.saturating_sub(1).max(1)
        } else {
            esc.step_index
        };
        let old_sig_id = expedition_sig_id(esc.instance_id, prev_step);
        let (prev_sys, prev_did) = cleared_sys_and_did.unwrap_or((esc.destination_solar_system_id, esc.expedition_dungeon_id));
        crate::router::notify_registry::emit_typed_to_solar_system_in_space_core(
            db,
            pending_notifications,
            notify_tx,
            prev_sys,
            crate::router::notify_registry::OnDungeonInstanceRemoved {
                solar_system_id: i64::from(prev_sys),
                instance_id: esc.instance_id,
                signature_id: old_sig_id,
                dungeon_id: i64::from(prev_did),
            },
        );
        if has_more_steps && esc.step_index > prev_step {
            let new_sig_id = expedition_sig_id(esc.instance_id, esc.step_index);
            let instance = PyRep::keyval([
                ("instanceID", PyRep::Integer(esc.instance_id)),
                ("dungeonID", PyRep::Integer(i64::from(esc.expedition_dungeon_id))),
                ("signatureID", PyRep::String(new_sig_id)),
                ("scanStrengthValue", PyRep::Real(0.5)),
            ]);
            crate::router::notify_registry::emit_typed_to_solar_system_in_space_core(
                db,
                pending_notifications,
                notify_tx,
                esc.destination_solar_system_id,
                crate::router::notify_registry::OnDungeonInstanceAdded {
                    solar_system_id: i64::from(esc.destination_solar_system_id),
                    instance,
                },
            );
        }
    }
}

/// Collapses cleared expedition signatures and registers/notifies destination escalation steps
/// during combat resolution (`pve_exploration_sites::notify_pve_destruction_events`).
pub fn emit_expedition_combat_notifications(
    db: &eve_db::WorldRepository,
    pending_notifications: &dyn AnyRwLock<
        std::collections::HashMap<i64, Vec<crate::router::cache_notifications::PendingMachoNotification>>,
    >,
    notify_tx: &tokio::sync::broadcast::Sender<(
        i64,
        crate::router::cache_notifications::PendingMachoNotification,
    )>,
    cleared_site_id: Option<&str>,
    new_escalation: Option<&EscalatingPathEntry>,
    advanced_step: Option<&EscalatingPathEntry>,
) {
    if let Some(site_id) = cleared_site_id {
        if let Some(rest) = site_id.strip_prefix("EXP-") {
            if let Some((inst_s, step_s)) = rest.rsplit_once('-') {
                if let (Ok(inst_id), Ok(step_idx)) = (inst_s.parse::<i64>(), step_s.parse::<u8>()) {
                    let old_sig_id = expedition_sig_id(inst_id, step_idx);
                    let site_info = db.with_mut_snapshot(|snap| {
                        let found = snap
                            .owner_notes
                            .get(&crate::services::pve_exploration::PVE_EXPLORATION_NOTE_ID)
                            .and_then(|n| {
                                serde_json::from_str::<PveExplorationRegistry>(&n.note).ok()
                            })
                            .and_then(|reg| {
                                reg.sites_by_system.iter().find_map(|(&sys, list)| {
                                    list.iter()
                                        .find(|s| s.site_id == site_id)
                                        .map(|s| (sys, s.dungeon_id))
                                })
                            });
                        if let Some((sys, _)) = found {
                            if let Some(sigs) = snap.cosmic_signatures.get_mut(&sys) {
                                for sig in sigs.iter_mut().filter(|s| s.signature_id == old_sig_id) {
                                    sig.collapsed = true;
                                }
                            }
                        }
                        found
                    });
                    if let Some((sys_id, did)) = site_info {
                        crate::services::notify_emitters_tournaments_anomalies::push_system_space_notification_typed(
                            db,
                            pending_notifications,
                            notify_tx,
                            sys_id,
                            crate::router::notify_registry::OnDungeonInstanceRemoved {
                                solar_system_id: i64::from(sys_id),
                                instance_id: inst_id,
                                signature_id: old_sig_id,
                                dungeon_id: i64::from(did),
                            },
                        );
                    }
                }
            }
        }
    }

    for esc in [new_escalation, advanced_step]
        .into_iter()
        .flatten()
        .filter(|e| e.dungeons_entered.len() < usize::from(e.total_steps))
    {
        let sig_id = expedition_sig_id(esc.instance_id, esc.step_index);
        let sys_id = esc.destination_solar_system_id;
        let now_u = db.clock().now_unix_secs();
        db.with_mut_snapshot(|snap| {
            let list = snap.cosmic_signatures.entry(sys_id).or_default();
            if !list.iter().any(|s| s.signature_id == sig_id) {
                list.push(eve_db::CosmicSignatureRecord {
                    signature_id: sig_id.clone(),
                    solar_system_id: sys_id,
                    sig_group: "Combat Site".to_string(),
                    type_name: esc.expedition_name.clone(),
                    signal_strength: 0.5,
                    position: [
                        -45_000_000.0 + (esc.step_index as f64) * 5_000_000.0,
                        15_000_000.0,
                        30_000_000.0,
                    ],
                    wormhole_type_id: None,
                    destination_system_id: None,
                    max_jump_mass_kg: 0.0,
                    max_mass_kg: 0.0,
                    remaining_mass_kg: 0.0,
                    created_unix: now_u,
                    lifetime_seconds: 86_400,
                    collapsed: false,
                });
            }
        });
        let instance = PyRep::keyval([
            ("instanceID", PyRep::Integer(esc.instance_id)),
            ("dungeonID", PyRep::Integer(i64::from(esc.expedition_dungeon_id))),
            ("signatureID", PyRep::String(sig_id)),
            ("scanStrengthValue", PyRep::Real(0.5)),
        ]);
        crate::services::notify_emitters_tournaments_anomalies::push_system_space_notification_typed(
            db,
            pending_notifications,
            notify_tx,
            sys_id,
            crate::router::notify_registry::OnDungeonInstanceAdded {
                solar_system_id: i64::from(sys_id),
                instance,
            },
        );
    }
}

fn dungeon_kv_for_id(sde: &eve_sde::SdeRegistry, dungeon_id: u32, fallback_name: &str) -> PyRep {
    let (name, faction_id, archetype_id) = sde
        .dungeons
        .get(&dungeon_id)
        .map(|d| {
            (
                d.name.clone(),
                d.faction_id.map(|f| PyRep::Integer(i64::from(f))).unwrap_or(PyRep::None),
                d.archetype_id.map(|a| PyRep::Integer(i64::from(a))).unwrap_or(PyRep::None),
            )
        })
        .unwrap_or_else(|| (fallback_name.to_string(), PyRep::None, PyRep::None));
    PyRep::keyval([
        ("dungeonID", PyRep::Integer(i64::from(dungeon_id))),
        ("dungeonName", PyRep::String(name)),
        ("dungeonNameID", PyRep::None),
        ("factionID", faction_id),
        ("archetypeID", archetype_id),
    ])
}

fn dungeon_instance_kv_for_id(
    sde: &eve_sde::SdeRegistry,
    instance_id: i64,
    solar_system_id: SolarSystemId,
    dungeon_id: u32,
    fallback_name: &str,
) -> PyRep {
    let (name, faction_id, archetype_id) = sde
        .dungeons
        .get(&dungeon_id)
        .map(|d| {
            (
                d.name.clone(),
                d.faction_id.map(|f| PyRep::Integer(i64::from(f))).unwrap_or(PyRep::None),
                d.archetype_id.map(|a| PyRep::Integer(i64::from(a))).unwrap_or(PyRep::None),
            )
        })
        .unwrap_or_else(|| (fallback_name.to_string(), PyRep::None, PyRep::None));
    PyRep::keyval([
        ("instanceID", PyRep::Integer(instance_id)),
        ("solarSystemID", PyRep::Integer(i64::from(solar_system_id))),
        ("dungeonID", PyRep::Integer(i64::from(dungeon_id))),
        ("dungeonName", PyRep::String(name)),
        ("dungeonNameID", PyRep::None),
        ("factionID", faction_id),
        ("archetypeID", archetype_id),
    ])
}

pub fn get_my_escalating_path_details_rowset(ctx: &ServerContext, char_id: CharacterId) -> PyRep {
    let (has_expired, active_readonly) =
        crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
            let now = now_sec(reg);
            let Some(list) = reg.escalations_by_char.get(&char_id) else {
                return (false, Vec::new());
            };
            let has_expired = list
                .iter()
                .any(|e| is_escalation_entry_expired(e, now));
            if has_expired {
                (true, Vec::new())
            } else {
                (false, list.clone())
            }
        });
    let (active_entries, expired_entries, site_npc_despawn_batches) = if has_expired {
        crate::services::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
            let now = now_sec(reg);
            let mut expired = Vec::new();
            let active = if let Some(list) = reg.escalations_by_char.get_mut(&char_id) {
                let mut kept = Vec::new();
                for e in list.drain(..) {
                    if !is_escalation_entry_expired(&e, now) {
                        kept.push(e);
                    } else {
                        expired.push(e);
                    }
                }
                *list = kept.clone();
                kept
            } else {
                Vec::new()
            };
            let site_ids: Vec<String> = expired
                .iter()
                .map(|e| format!("EXP-{}-{}", e.instance_id, e.step_index))
                .collect();
            let inst_ids: Vec<i64> = expired.iter().map(|e| e.instance_id).collect();
            let site_npc_batches = if site_ids.is_empty() && inst_ids.is_empty() {
                Vec::new()
            } else {
                clear_and_drain_escalation_sites_in_reg(reg, &site_ids, &inst_ids)
            };
            (active, expired, site_npc_batches)
        })
    } else {
        (active_readonly, Vec::new(), Vec::new())
    };

    if !expired_entries.is_empty() {
        let active_targets: Vec<(SolarSystemId, u32)> = active_entries
            .iter()
            .map(|a| (a.destination_solar_system_id, a.expedition_dungeon_id))
            .collect();
        let removed_balls = despawn_expired_escalations_in_db(
            &ctx.db,
            &[(char_id, expired_entries.clone(), active_targets)],
            site_npc_despawn_batches,
        );
        if !removed_balls.is_empty() {
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                let systems = std::sync::Arc::clone(&ctx.systems);
                rt.spawn(despawn_escalation_balls_in_loaded_systems(
                    &systems,
                    removed_balls,
                ));
            }
        }
        emit_pruned_escalation_notifications(ctx, &[(char_id, expired_entries)]);
    }

    let columns = vec![
        "instanceID",
        "sourceDungeonID",
        "dungeonID",
        "dungeonName",
        "dungeonNameID",
        "destinationSolarSystemID",
        "solarSystemID",
        "stepIndex",
        "totalSteps",
        "journalText",
        "createdAt",
        "expiresAt",
        "expiryTime",
        "journalEntryTemplateID",
        "dungeon",
        "destDungeon",
        "srcDungeon",
    ];

    let rows: Vec<Vec<PyRep>> = active_entries
        .into_iter()
        .map(|e| {
            let expiry_ft = ((e.expires_at_sec as i64) + 11_644_473_600) * 10_000_000;
            let dungeon_kv = dungeon_instance_kv_for_id(
                &ctx.sde,
                e.instance_id,
                e.destination_solar_system_id,
                e.expedition_dungeon_id,
                &e.expedition_name,
            );
            let dest_kv = dungeon_kv_for_id(&ctx.sde, e.expedition_dungeon_id, &e.expedition_name);
            let src_kv = dungeon_kv_for_id(&ctx.sde, e.source_dungeon_id, &e.expedition_name);
            let template_id = e.effective_journal_entry_template_id();
            vec![
                PyRep::Integer(e.instance_id),
                PyRep::Integer(i64::from(e.source_dungeon_id)),
                PyRep::Integer(i64::from(e.expedition_dungeon_id)),
                PyRep::String(e.expedition_name),
                PyRep::None,
                PyRep::Integer(i64::from(e.destination_solar_system_id)),
                PyRep::Integer(i64::from(e.destination_solar_system_id)),
                PyRep::Integer(i64::from(e.step_index)),
                PyRep::Integer(i64::from(e.total_steps)),
                PyRep::String(e.journal_text),
                PyRep::Integer(e.created_at_sec as i64),
                PyRep::Integer(e.expires_at_sec as i64),
                PyRep::Integer(expiry_ft),
                PyRep::Integer(i64::from(template_id)),
                dungeon_kv,
                dest_kv,
                src_kv,
            ]
        })
        .collect();

    PyRep::rowset(columns, rows)
}

pub fn get_escalating_path_dungeons_entered(reg: &PveExplorationRegistry, char_id: CharacterId) -> Vec<PyRep> {
    let now = now_sec(reg);
    reg.escalations_by_char
        .get(&char_id)
        .map(|list| {
            list.iter()
                .filter(|e| !is_escalation_entry_expired(e, now))
                .flat_map(|e| e.dungeons_entered.iter().copied())
                .map(|d| PyRep::Integer(d as i64))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

pub async fn validate_and_advance_pve_site_room(
    ctx: &ServerContext,
    session: &mut SessionState,
    sys_id: SolarSystemId,
    raw_site_id: &str,
) -> Result<PyRep, BridgeRpcError> {
    validate_and_advance_pve_site_room_impl(ctx, session, sys_id, raw_site_id, || async {}).await
}

#[cfg(test)]
pub(crate) async fn validate_and_advance_pve_site_room_with_pre_prune_hook<F, Fut>(
    ctx: &ServerContext,
    session: &mut SessionState,
    sys_id: SolarSystemId,
    raw_site_id: &str,
    on_needs_expiry_prune: F,
) -> Result<PyRep, BridgeRpcError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    validate_and_advance_pve_site_room_impl(
        ctx,
        session,
        sys_id,
        raw_site_id,
        on_needs_expiry_prune,
    )
    .await
}

async fn validate_and_advance_pve_site_room_impl<F, Fut>(
    ctx: &ServerContext,
    session: &mut SessionState,
    sys_id: SolarSystemId,
    raw_site_id: &str,
    on_needs_expiry_prune: F,
) -> Result<PyRep, BridgeRpcError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    if let (Some(char_id), Some(ship_id)) = (session.character_id, session.ship_id) {
        ctx.validate_ship_movement(
            char_id,
            ship_id,
            crate::services::space_nav_movement_guard::MovementIntent::AccelerationGate {
                sys_id,
                kind: crate::services::space_nav_movement_guard::AccelerationGateKind::DedOrExploration,
            },
        )
        .await?;
    }
    enum ValidateRoomRead {
        NeedsExpiryPrune(String),
        Ready {
            rating_to_check: Option<u8>,
            sleeper_info: Option<(
                crate::services::pve_sleeper_caches::SleeperCacheTier,
                bool,
                PveSiteInstance,
            )>,
            site_pos_opt: Option<[f64; 3]>,
            canonical_site_id: Option<String>,
        },
    }
    fn inspect_room_state(
        reg: &PveExplorationRegistry,
        sys_id: SolarSystemId,
        raw_site_id: &str,
    ) -> ValidateRoomRead {
        let now = now_sec(reg);
        let key = crate::services::pve_exploration::ExplorationSiteKeyRef(raw_site_id);
        let live_site = reg.sites_by_system.get(&sys_id).and_then(|l| {
            crate::services::pve_exploration::find_site_by_canonical_key_in_reg(reg, l, key, now)
        });
        if live_site.is_none() {
            let expired_sid = reg
                .sites_by_system
                .get(&sys_id)
                .and_then(|l| {
                    l.iter().find(|s| {
                        !s.cleared
                            && s.canonical_key() == key
                            && crate::services::pve_exploration::is_site_expired_in_reg(reg, s, now)
                    })
                })
                .map(|s| s.site_id.clone());
            if let Some(exp_sid) = expired_sid {
                return ValidateRoomRead::NeedsExpiryPrune(exp_sid);
            }
        }
        let r = live_site.and_then(|s| s.ded_rating);
        let s_info = live_site.and_then(|s| {
            if s.site_category == "SleeperCache" {
                let tier = crate::services::pve_sleeper_caches::sleeper_cache_tier_for_dungeon(
                    s.dungeon_id,
                )
                .unwrap_or(crate::services::pve_sleeper_caches::SleeperCacheTier::Standard);
                Some((tier, s.sleeper_rift_stabilized, s.clone()))
            } else {
                None
            }
        });
        let pos = live_site.map(|s| s.position);
        ValidateRoomRead::Ready {
            rating_to_check: r,
            sleeper_info: s_info,
            site_pos_opt: pos,
            canonical_site_id: live_site.map(|s| s.site_id.clone()),
        }
    }
    let mut site_id = raw_site_id.to_string();
    let read_lookup = crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
        inspect_room_state(reg, sys_id, &site_id)
    });
    let (rating_to_check, sleeper_info, site_pos_opt, canonical_site_id) = match read_lookup {
        ValidateRoomRead::NeedsExpiryPrune(exp_sid) => {
            on_needs_expiry_prune().await;
            enum WritePruneOutcome {
                Pruned(crate::services::pve_exploration::ExpiredSitePruneResult),
                Ready {
                    rating_to_check: Option<u8>,
                    sleeper_info: Option<(
                        crate::services::pve_sleeper_caches::SleeperCacheTier,
                        bool,
                        PveSiteInstance,
                    )>,
                    site_pos_opt: Option<[f64; 3]>,
                    canonical_site_id: Option<String>,
                },
            }
            // If the candidate site changed between read and write (e.g. concurrently pruned and
            // re-seeded with a live site), re-evaluate inside the same write lock so we neither
            // prune a fresh active site nor skip DED/proximity/Sleeper validation (`BF-1516-02`).
            let outcome = crate::services::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
                let mut cur_exp_sid = exp_sid;
                loop {
                    let now = now_sec(reg);
                    if let Some(pruned) = crate::services::pve_exploration::expire_and_prune_site_in_reg(
                        reg, sys_id, &cur_exp_sid, now,
                    ) {
                        return WritePruneOutcome::Pruned(pruned);
                    }
                    match inspect_room_state(reg, sys_id, &site_id) {
                        ValidateRoomRead::NeedsExpiryPrune(next_exp_sid) => {
                            cur_exp_sid = next_exp_sid;
                        }
                        ValidateRoomRead::Ready {
                            rating_to_check,
                            sleeper_info,
                            site_pos_opt,
                            canonical_site_id,
                        } => {
                            return WritePruneOutcome::Ready {
                                rating_to_check,
                                sleeper_info,
                                site_pos_opt,
                                canonical_site_id,
                            };
                        }
                    }
                }
            });
            match outcome {
                WritePruneOutcome::Pruned(pruned) => {
                    return Err(
                        crate::services::pve_exploration::reject_expired_site_prune(ctx, pruned)
                            .await,
                    );
                }
                WritePruneOutcome::Ready {
                    rating_to_check,
                    sleeper_info,
                    site_pos_opt,
                    canonical_site_id,
                } => (rating_to_check, sleeper_info, site_pos_opt, canonical_site_id),
            }
        }
        ValidateRoomRead::Ready {
            rating_to_check,
            sleeper_info,
            site_pos_opt,
            canonical_site_id,
        } => (rating_to_check, sleeper_info, site_pos_opt, canonical_site_id),
    };
    if let Some(cid) = canonical_site_id {
        site_id = cid;
    }

    if let Some(rating) = rating_to_check {
        let ship = session.ship_id.and_then(|sid| {
            ctx.db.with_snapshot(|snap| {
                snap.items.get(&sid).and_then(|item| {
                    ctx.sde
                        .types
                        .get(&item.type_id)
                        .map(|t| (item.type_id, t.mass))
                })
            })
        });
        let Some((ship_tid, mass)) = ship else {
            return Err(pve_custom_info_err(PveRpcErrorCode::ShipNotFound,
                "Acceleration gate activation requires an active ship item with an SDE hull type",
            ));
        };
        crate::services::pve_exploration_sites::check_ded_gate_ship_allowed(
            &ctx.sde, rating, ship_tid, mass,
        )?;
    }

    let mut cached_ship_ball_type: Option<u32> = None;
    if let Some(site_pos) = site_pos_opt {
        let ship_ball = match session.ship_id {
            Some(sid) => match ctx.systems.get_handle(sys_id) {
                Some(h) => h.get_ball_snapshot(sid).await.ok().flatten().map(|(_, b)| b),
                None => None,
            },
            None => None,
        };
        if let Some(ball) = ship_ball {
            cached_ship_ball_type = Some(ball.type_id);
            let dist = ball.position.distance(glam::DVec3::from_array(site_pos));
            if dist > 2_500.0 {
                return Err(pve_custom_info_err(PveRpcErrorCode::GateOutOfRange,
                    format!(
                        "Pilot is {dist:.1}m from acceleration gate; must be within 2,500m to activate"
                    ),
                ));
            }
        } else if session.ship_id.is_none() || rating_to_check.is_some() || sleeper_info.is_some()
        {
            return Err(pve_custom_info_err(PveRpcErrorCode::NotInSpace,
                "Acceleration gate activation requires the pilot's ship in space",
            ));
        }
    }

    if let Some((tier, stabilized, site_clone)) = sleeper_info {
        let hull = session
            .ship_id
            .and_then(|sid| {
                ctx.db.with_snapshot(|snap| {
                    snap.items
                        .get(&sid)
                        .and_then(|item| ctx.sde.types.get(&item.type_id))
                        .map(|t| (t.group_id, t.mass))
                })
            })
            .or_else(|| {
                cached_ship_ball_type
                    .and_then(|tid| ctx.sde.types.get(&tid))
                    .map(|t| (t.group_id, t.mass))
            });
        let Some((grp, mass)) = hull else {
            return Err(pve_custom_info_err(PveRpcErrorCode::ShipNotFound,
                "Sleeper Cache gate activation requires an active ship with an SDE hull type",
            ));
        };
        crate::services::pve_sleeper_caches::validate_sleeper_cache_passage(
            tier, stabilized, grp, mass,
        )?;
        crate::services::pve_sleeper_caches::apply_sleeper_hazard_damage_if_active(
            ctx,
            session,
            sys_id,
            &site_clone,
        )
        .await;
    }

    let (out, meta) = crate::services::pve_exploration_sites::advance_site_wave_or_complete_with_meta(
        ctx, session, sys_id, &site_id,
    )
    .await?;

    if let Some(char_id) = session.character_id {
        let life = if meta.lifetime_seconds == 0 {
            86_400
        } else {
            meta.lifetime_seconds
        };
        let exp_ft = ((meta.created_unix.saturating_add(life) as i64) + 11_644_473_600) * 10_000_000;
        let fallback_room_id = i64::from(meta.dungeon_id.max(1)) * 100 + i64::from(meta.current_wave);
        crate::services::notify_emitters_space_dungeons::emit_dungeon_progression_notifications(
            ctx,
            char_id,
            sys_id,
            &meta.site_category,
            &meta.dungeon_name,
            i64::from(meta.dungeon_id),
            meta.expedition_instance_id.unwrap_or(fallback_room_id),
            fallback_room_id,
            meta.position,
            meta.current_wave,
            meta.total_waves,
            meta.cleared,
            exp_ft,
        );
    }
    Ok(out)
}

pub fn enter_combat_anomaly_site(
    ctx: &ServerContext,
    char_id: CharacterId,
    sys_id: SolarSystemId,
    site_id: &str,
) -> Result<PyRep, BridgeRpcError> {
    enum EnterSiteRead {
        NotFound,
        Cleared,
        NeedsWrite,
        Active(PveSiteInstance),
    }
    enum EnterSiteLookup {
        NotFound,
        Cleared,
        Expired(crate::services::pve_exploration::ExpiredSitePruneResult),
        Active(PveSiteInstance),
    }
    let read_res = crate::services::pve_exploration::read_pve_exploration_reg(ctx, |reg| {
        let now = now_sec(reg);
        let Some(site) = reg.sites_by_system.get(&sys_id).and_then(|l| {
            crate::services::pve_exploration::find_site_by_canonical_key_any_state_in_reg(
                reg,
                l,
                crate::services::pve_exploration::ExplorationSiteKeyRef(site_id),
                now,
            )
        }) else {
            return EnterSiteRead::NotFound;
        };
        if site.cleared {
            return EnterSiteRead::Cleared;
        }
        if crate::services::pve_exploration::is_site_expired_in_reg(reg, site, now) {
            return EnterSiteRead::NeedsWrite;
        }
        let needs_esc_mark = reg.escalations_by_char.get(&char_id).is_some_and(|list| {
            list.iter().any(|esc| {
                !is_escalation_entry_expired(esc, now)
                    && (site.expedition_instance_id == Some(esc.instance_id)
                        || (esc.destination_solar_system_id == sys_id
                            && esc.expedition_dungeon_id == site.dungeon_id))
                    && !esc.dungeons_entered.contains(&site.dungeon_id)
            })
        });
        if needs_esc_mark {
            EnterSiteRead::NeedsWrite
        } else {
            EnterSiteRead::Active(site.clone())
        }
    });
    let lookup = match read_res {
        EnterSiteRead::NotFound => EnterSiteLookup::NotFound,
        EnterSiteRead::Cleared => EnterSiteLookup::Cleared,
        EnterSiteRead::Active(site) => EnterSiteLookup::Active(site),
        EnterSiteRead::NeedsWrite => crate::services::pve_exploration::with_pve_exploration_reg(ctx, |reg| {
            let now = now_sec(reg);
            let matched = reg.sites_by_system.get(&sys_id).and_then(|l| {
                crate::services::pve_exploration::find_site_by_canonical_key_any_state_in_reg(
                    reg,
                    l,
                    crate::services::pve_exploration::ExplorationSiteKeyRef(site_id),
                    now,
                )
                .map(|s| {
                    (
                        s.site_id.clone(),
                        s.cleared,
                        crate::services::pve_exploration::is_site_expired_in_reg(reg, s, now),
                        s.clone(),
                    )
                })
            });
            let Some((matched_sid, cleared, expired, site)) = matched else {
                return EnterSiteLookup::NotFound;
            };
            if cleared {
                return EnterSiteLookup::Cleared;
            }
            if expired {
                return match crate::services::pve_exploration::expire_and_prune_site_in_reg(
                    reg,
                    sys_id,
                    &matched_sid,
                    now,
                ) {
                    Some(pruned) => EnterSiteLookup::Expired(pruned),
                    None => EnterSiteLookup::NotFound,
                };
            }
            if let Some(list) = reg.escalations_by_char.get_mut(&char_id) {
                for esc in list.iter_mut() {
                    if !is_escalation_entry_expired(esc, now)
                        && (site.expedition_instance_id == Some(esc.instance_id)
                            || (esc.destination_solar_system_id == sys_id
                                && esc.expedition_dungeon_id == site.dungeon_id))
                        && !esc.dungeons_entered.contains(&site.dungeon_id)
                    {
                        esc.dungeons_entered.push(site.dungeon_id);
                    }
                }
            }
            EnterSiteLookup::Active(site)
        }),
    };
    let site = match lookup {
        EnterSiteLookup::NotFound => {
            return Err(pve_custom_info_err(PveRpcErrorCode::AnomalyNotFound,
                format!("Combat anomaly {site_id} not found"),
            ));
        }
        EnterSiteLookup::Cleared => {
            return Err(pve_custom_info_err(PveRpcErrorCode::SiteAlreadyCleared,
                format!("Combat anomaly {site_id} is already cleared"),
            ));
        }
        EnterSiteLookup::Expired(pruned) => {
            let expired_sid = pruned.site_id.clone();
            let expired_chars =
                crate::services::pve_exploration::finalize_expired_site_prune_sync(ctx, pruned);
            emit_pruned_escalation_notifications(ctx, &expired_chars);
            return Err(pve_custom_info_err(PveRpcErrorCode::SiteExpired,
                format!("Combat anomaly {expired_sid} has expired"),
            ));
        }
        EnterSiteLookup::Active(site) => site,
    };

    let life = if site.lifetime_seconds == 0 {
        86_400
    } else {
        site.lifetime_seconds
    };
    let exp_ft = ((site.created_unix.saturating_add(life) as i64) + 11_644_473_600) * 10_000_000;
    let fallback_room_id = i64::from(site.dungeon_id.max(1)) * 100 + i64::from(site.current_wave);
    crate::services::notify_emitters_space_dungeons::emit_dungeon_progression_notifications(
        ctx,
        char_id,
        sys_id,
        &site.site_category,
        &site.dungeon_name,
        i64::from(site.dungeon_id),
        site.expedition_instance_id.unwrap_or(fallback_room_id),
        fallback_room_id,
        site.position,
        site.current_wave,
        site.total_waves,
        site.cleared,
        exp_ft,
    );
    crate::quasar_gateway::isolate_side_effect("pve_expeditions.career_site_entry", || {
        crate::services::quasar_career_goals::record_site_entry_career_goals(
            ctx,
            char_id,
            sys_id,
            &site.site_id,
            Some(site.dungeon_id),
            Some(&site.dungeon_name),
            &site.site_category,
        );
    });

    Ok(PyRep::keyval([
        ("siteID", PyRep::String(site.site_id)),
        ("dungeonID", PyRep::Integer(site.dungeon_id as i64)),
        ("dungeonName", PyRep::String(site.dungeon_name)),
        ("currentWave", PyRep::Integer(site.current_wave as i64)),
        ("totalWaves", PyRep::Integer(site.total_waves as i64)),
        (
            "activeNpcBallIDs",
            PyRep::List(
                site.active_npc_ball_ids
                    .into_iter()
                    .map(PyRep::Integer)
                    .collect(),
            ),
        ),
    ]))
}

#[cfg(test)]
#[path = "pve_expeditions_tests.rs"]
mod pve_expeditions_tests;

#[cfg(test)]
#[path = "pve_expeditions_edges_tests.rs"]
mod pve_expeditions_edges_tests;
