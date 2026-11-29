//! C5/C6 capital escalations (`Upgraded Avenger`), Drifter response escalations
//! (`Decloaked Transmission Relay` -> `Arithmos Tyrannos` / `Hyleus Tyrannos`),
//! delayed Shattered Debris/Ice waves, and W-space site downtime despawn.
//!
// parity: feat:pve.wormhole-capital-escalations, feat:pve.wormhole-drifter-response-escalation
// parity: feat:pve.wormhole-site-downtime-despawn, feat:pve.sleeper-sentry-towers, feat:pve.wormhole-site-capital-escalation-cap

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::combat_crimewatch::{
    with_mut_combat_runtime, with_mut_combat_runtime_with_locks, CombatRuntimeState, ExtendedNpcEntity,
};
use crate::services::pve_exploration::{
    with_pve_exploration_reg, with_pve_exploration_reg_db, ItemId,
};
use crate::services::pve_exploration_seeding::build_type_combat_state_from_sde;
pub use crate::services::wormhole_pve_seeding::*;
use crate::system_actor::SystemRegistry;
use eve_db::WorldRepository;
use eve_destiny::{Ball, DamageVector, MovementMode, SlimItemMeta};
use eve_sde::{SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use eve_db::lock_rank::AnyRwLock;
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) async fn cleanup_unclaimed_wh_balls(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    ids: &[i64],
) {
    if ids.is_empty() {
        return;
    }
    if let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) {
        for &bid in ids {
            let _ = sys_handle.remove_ball(bid).await;
        }
    }
    with_mut_combat_runtime(ctx, |rt| {
        for bid in ids {
            rt.npc_entities.remove(bid);
        }
    });
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ActiveCapitalEscalationEntry {
    pub ship_id: i64,
    pub character_id: i64,
    pub is_dreadnought: bool,
    pub warp_in_pos: [f64; 3],
    pub avenger_ball_ids: Vec<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DecloakedRelayInfo {
    pub relay_ball_id: i64,
    pub solar_system_id: SolarSystemId,
    pub site_id: String,
    pub position: [f64; 3],
    pub capital_was_on_grid: bool,
    pub triggered: bool,
    pub spawned_drifter_ball_id: Option<i64>,
    pub spawned_drifter_type_id: Option<u32>,
    pub last_warp_unix: u64,
    pub last_warp_sim_s: f64,
    pub warp_hop_count: u32,
}

fn build_wh_npc_slim_meta(
    sde: &SdeRegistry,
    type_id: TypeId,
    faction_id: i64,
    default_group_id: u32,
) -> SlimItemMeta {
    let sde_t = sde.types.get(&type_id);
    SlimItemMeta {
        group_id: sde_t.map(|t| t.group_id).unwrap_or(default_group_id),
        category_id: sde_t.map(|t| t.category_id).unwrap_or(11),
        owner_id: faction_id,
        char_id: None,
        corp_id: crate::services::combat_crimewatch::combat_npc_ai::resolve_npc_corp_id_for_sde_faction(
            sde,
            faction_id,
        ),
        alliance_id: -1,
        security_status: -1.0,
        is_cloaked: false,
        name: sde_t.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
        ..Default::default()
    }
}

/// Spawns `Upgraded Avenger` (`37472`) capital escalation battleships (`3` in C5, `4` in C6)
/// with `30,000 m` signature radius, web, scram, and neut (`feat:pve.wormhole-capital-escalations`).
pub async fn spawn_upgraded_avengers_core(
    systems: &Arc<SystemRegistry>,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
    combat_ephemeral: &dyn AnyRwLock<CombatRuntimeState>,
    solar_system_id: SolarSystemId,
    wh_class: u8,
    center: DVec3,
    batch_offset: usize,
) -> Vec<i64> {
    let count = if wh_class >= 6 { 4 } else { 3 };
    let tid: TypeId = 37_472; // Upgraded Avenger
    let Some(sde_type) = sde.types.get(&tid) else {
        return Vec::new();
    };
    let attr = |aid: u16| -> Option<f64> { sde_type.default_attributes.get(&aid).copied() };
    let Some(sys_handle) = systems.get_handle(solar_system_id) else {
        return Vec::new();
    };
    let mut ids = Vec::with_capacity(count);
    let mut entities = Vec::with_capacity(count);
    for i in 0..count {
        let bid = db.with_mut_snapshot(|snap| {
            snap.next_entity_id += 1;
            snap.next_entity_id
        });
        let pos = center
            + DVec3::new(
                ((i as f64) - 1.5) * 3_500.0,
                ((batch_offset as f64) + 1.0) * 2_000.0,
                ((i % 2) as f64) * 2_500.0,
            );
        let mut cs = build_type_combat_state_from_sde(sde, tid);
        cs.signature_radius = attr(552).unwrap_or(0.0);
        let ball = Ball {
            id: bid,
            type_id: tid,
            position: pos,
            velocity: DVec3::ZERO,
            max_velocity: attr(37).unwrap_or(0.0),
            inertia: 1.0,
            mass: sde_type.mass,
            radius: sde_type.radius,
            speed_fraction: 0.0,
            mode: MovementMode::Stop,
        };
        let avenger_meta = build_wh_npc_slim_meta(sde, tid, 500_005, sde_type.group_id);
        let _ = sys_handle.spawn_ball_with_meta(ball, cs, avenger_meta).await;
        let dmg_mult = attr(64).unwrap_or(0.0);
        let entity = ExtendedNpcEntity {
            ball_id: bid,
            type_id: tid,
            faction_id: 500_005,
            archetype: "Sleeper".into(),
            solar_system_id,
            spawn_group_id: 0,
            target_id: None,
            aggression_threat: HashMap::new(),
            threat_table: HashMap::new(),
            bounty_isk: 0.0,
            optimal_range: attr(54).unwrap_or(0.0),
            orbit_range: attr(416).unwrap_or(0.0),
            damage_vector: DamageVector {
                em: attr(114).unwrap_or(0.0) * dmg_mult,
                thermal: attr(118).unwrap_or(0.0) * dmg_mult,
                kinetic: attr(117).unwrap_or(0.0) * dmg_mult,
                explosive: attr(116).unwrap_or(0.0) * dmg_mult,
            },
            entropic_cycles: 0,
            drifter_overshield_hp: 0.0,
            drifter_doomsday_fired: false,
            web_speed_factor: attr(20).unwrap_or(0.0),
            web_range: attr(514).or_else(|| attr(580)).unwrap_or(0.0),
            scram_strength: attr(105).unwrap_or(0.0),
            scram_range: attr(103).or_else(|| attr(582)).unwrap_or(0.0),
            neut_amount: attr(97).unwrap_or(0.0),
            ecm_jammed: false,
            remote_shield_rep: 0.0,
            remote_armor_rep: 0.0,
            remote_rep_range: 0.0,
            tag_drop_type_id: None,
            spawn_position: pos,
            sleeper_wh_class: wh_class,
            custom_cargo_loot: None,
        };
        entities.push(entity);
        ids.push(bid);
    }
    if !entities.is_empty() {
        with_mut_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
            for entity in entities {
                rt.npc_entities.insert(entity.ball_id, entity);
            }
        });
    }
    ids
}

/// Spawns a `Decloaked Transmission Relay` (`41589`) when a C5/C6 combat or Sleeper data/relic site
/// finishes (`feat:pve.wormhole-drifter-response-escalation`).
#[allow(clippy::too_many_arguments)]
pub async fn spawn_decloaked_transmission_relay_core(
    systems: &Arc<SystemRegistry>,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
    combat_ephemeral: &dyn AnyRwLock<CombatRuntimeState>,
    solar_system_id: SolarSystemId,
    site_id: &str,
    pos: [f64; 3],
) -> Option<i64> {
    // Guard before flipping `site.relay_spawned` so cold wormhole systems remain Cold without
    // losing their future relay trigger (#1542).
    let Some(sys_handle) = systems.get_handle(solar_system_id) else {
        return None;
    };
    let now_unix = db.clock().now_unix_secs();
    let should_spawn = with_pve_exploration_reg_db(db, now_unix, |reg| {
        let Some(site) = reg
            .sites_by_system
            .get_mut(&solar_system_id)
            .and_then(|l| l.iter_mut().find(|s| s.site_id == site_id))
        else {
            return false;
        };
        if site.relay_spawned {
            return false;
        }
        let qualifies = matches!(site.wormhole_class, Some(5 | 6))
            && matches!(site.site_category.as_str(), "WormholeCombat" | "Data" | "Relic");
        if !qualifies {
            return false;
        }
        site.relay_spawned = true;
        true
    });
    if !should_spawn {
        return None;
    }

    let site_vec = DVec3::from_array(pos);
    let on_grid_ship_types: Vec<u32> = {
        let view = sys_handle.view();
        view.balls
            .values()
            .filter(|b| {
                !matches!(b.mode, MovementMode::Warp { .. })
                    && b.position.distance(site_vec) <= 100_000.0
            })
            .map(|b| b.type_id)
            .collect()
    };
    let capital_was_on_grid = on_grid_ship_types.iter().any(|tid| {
        sde.types
            .get(tid)
            .is_some_and(|t| is_any_capital_group(t.group_id))
    });

    let relay_tid: TypeId = 41_589; // Decloaked Transmission Relay
    let relay_type = sde.types.get(&relay_tid)?;
    let relay_bid = db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        snap.next_entity_id
    });
    let cs = build_type_combat_state_from_sde(sde, relay_tid);
    let ball = Ball {
        id: relay_bid,
        type_id: relay_tid,
        position: site_vec,
        velocity: DVec3::ZERO,
        max_velocity: 0.0,
        inertia: 1.0,
        mass: relay_type.mass,
        radius: relay_type.radius,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let relay_meta = build_wh_npc_slim_meta(sde, relay_tid, 500_024, relay_type.group_id);
    let _ = sys_handle.spawn_ball_with_meta(ball, cs, relay_meta).await;
    let entity = ExtendedNpcEntity {
        ball_id: relay_bid,
        type_id: relay_tid,
        faction_id: 500_024,
        archetype: "TransmissionRelay".into(),
        solar_system_id,
        spawn_group_id: 0,
        target_id: None,
        aggression_threat: HashMap::new(),
        threat_table: HashMap::new(),
        bounty_isk: 0.0,
        optimal_range: 0.0,
        orbit_range: 0.0,
        damage_vector: DamageVector::default(),
        entropic_cycles: 0,
        drifter_overshield_hp: 0.0,
        drifter_doomsday_fired: false,
        web_speed_factor: 0.0,
        web_range: 0.0,
        scram_strength: 0.0,
        scram_range: 0.0,
        neut_amount: 0.0,
        ecm_jammed: false,
        remote_shield_rep: 0.0,
        remote_armor_rep: 0.0,
        remote_rep_range: 0.0,
        tag_drop_type_id: None,
        spawn_position: site_vec,
        sleeper_wh_class: 6,
        custom_cargo_loot: None,
    };
    with_mut_combat_runtime_with_locks(db, combat_ephemeral, |rt| {
        rt.npc_entities.insert(relay_bid, entity);
    });

    with_pve_exploration_reg_db(db, now_unix, |reg| {
        reg.active_relays.insert(
            relay_bid,
            DecloakedRelayInfo {
                relay_ball_id: relay_bid,
                solar_system_id,
                site_id: site_id.to_string(),
                position: pos,
                capital_was_on_grid,
                triggered: false,
                spawned_drifter_ball_id: None,
                spawned_drifter_type_id: None,
                last_warp_unix: now_unix,
                last_warp_sim_s: sys_handle.sim_elapsed_secs(),
                warp_hop_count: 0,
            },
        );
    });
    Some(relay_bid)
}

/// Attacking a `Decloaked Transmission Relay` (`41589`) spawns `Arithmos Tyrannos` (`37473`) if a capital
/// was on grid when the relay spawned, otherwise `Hyleus Tyrannos` (`86498`).
pub fn on_decloaked_relay_attacked_sync(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    relay_ball_id: i64,
) -> Option<(i64, TypeId)> {
    // Check live system handle before marking `info.triggered` or inserting combat state so
    // cold systems remain Cold and untriggered (#1542).
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return None;
    };
    let relay_info = with_pve_exploration_reg(ctx, |reg| {
        let info = reg.active_relays.get_mut(&relay_ball_id)?;
        if info.triggered {
            return None;
        }
        info.triggered = true;
        Some(info.clone())
    })?;

    let is_arithmos = relay_info.capital_was_on_grid;
    let drifter_tid: TypeId = if is_arithmos { 37_473 } else { 86_498 };
    let sde_type = ctx.sde.types.get(&drifter_tid)?;
    let attr = |aid: u16| -> Option<f64> { sde_type.default_attributes.get(&aid).copied() };
    let drifter_bid = ctx.db.with_mut_snapshot(|snap| {
        snap.next_entity_id += 1;
        snap.next_entity_id
    });
    let spawn_pos = DVec3::from_array(relay_info.position) + DVec3::new(3_500.0, 0.0, 0.0);
    let mut cs = build_type_combat_state_from_sde(&ctx.sde, drifter_tid);
    cs.warp_core_strength = 3;
    let ball = Ball {
        id: drifter_bid,
        type_id: drifter_tid,
        position: spawn_pos,
        velocity: DVec3::ZERO,
        max_velocity: attr(37).unwrap_or(0.0),
        inertia: 1.5,
        mass: sde_type.mass,
        radius: sde_type.radius,
        speed_fraction: 0.0,
        mode: MovementMode::Stop,
    };
    let drifter_meta = build_wh_npc_slim_meta(&ctx.sde, drifter_tid, 500_024, sde_type.group_id);
    if let Err(err) = sys_handle.spawn_ball_with_meta_sync(ball, cs, drifter_meta) {
        tracing::warn!(
            solar_system_id,
            drifter_bid,
            error = %err,
            "spawn_ball_with_meta_sync failed for wormhole drifter escalation"
        );
    }

    let dmg_mult = attr(64).unwrap_or(0.0);
    let mut entity = ExtendedNpcEntity {
        ball_id: drifter_bid,
        type_id: drifter_tid,
        faction_id: 500_024,
        archetype: "Drifter".into(),
        solar_system_id,
        spawn_group_id: 0,
        target_id: None,
        aggression_threat: HashMap::new(),
        threat_table: HashMap::new(),
        bounty_isk: 0.0,
        optimal_range: attr(54).unwrap_or(0.0),
        orbit_range: attr(416).unwrap_or(0.0),
        damage_vector: DamageVector {
            em: attr(114).unwrap_or(0.0) * dmg_mult,
            thermal: attr(118).unwrap_or(0.0) * dmg_mult,
            kinetic: attr(117).unwrap_or(0.0) * dmg_mult,
            explosive: attr(116).unwrap_or(0.0) * dmg_mult,
        },
        entropic_cycles: 0,
        drifter_overshield_hp: 0.0,
        drifter_doomsday_fired: false,
        web_speed_factor: attr(20).unwrap_or(0.0),
        web_range: attr(514).or_else(|| attr(580)).unwrap_or(0.0),
        scram_strength: attr(105).unwrap_or(0.0),
        scram_range: attr(103).or_else(|| attr(582)).unwrap_or(0.0),
        neut_amount: attr(97).unwrap_or(0.0),
        ecm_jammed: false,
        remote_shield_rep: 0.0,
        remote_armor_rep: 0.0,
        remote_rep_range: 0.0,
        tag_drop_type_id: None,
        spawn_position: spawn_pos,
        sleeper_wh_class: 6,
        custom_cargo_loot: None,
    };
    crate::services::wormhole_pve_escalations_ops::configure_drifter_response_boss_entity(
        &ctx.sde,
        &mut entity,
    );
    with_mut_combat_runtime(ctx, |rt| {
        rt.npc_entities.insert(drifter_bid, entity);
    });

    let now_unix = ctx.now_unix_secs();
    let now_sim = sys_handle.sim_elapsed_secs();
    with_pve_exploration_reg(ctx, |reg| {
        if let Some(info) = reg.active_relays.get_mut(&relay_ball_id) {
            info.spawned_drifter_ball_id = Some(drifter_bid);
            info.spawned_drifter_type_id = Some(drifter_tid);
            info.last_warp_unix = now_unix;
            info.last_warp_sim_s = now_sim;
        }
    });
    Some((drifter_bid, drifter_tid))
}

fn pick_drifter_roam_destination(
    sde: &SdeRegistry,
    solar_system_id: SolarSystemId,
    cur_pos: DVec3,
    hop_index: u32,
) -> DVec3 {
    let celestials = sde.celestials_in_system(solar_system_id);
    if !celestials.is_empty() {
        for offset in 0..celestials.len() {
            let idx = ((hop_index as usize) + offset) % celestials.len();
            let dir = (celestials[idx].position - cur_pos).normalize_or_zero();
            let standoff = if matches!(celestials[idx].group_id, 6 | 7 | 8) {
                celestials[idx].radius.max(0.0) + 35_000.0
            } else {
                35_000.0
            };
            let candidate = celestials[idx].position - dir * standoff + DVec3::new(0.0, 15_000.0, -20_000.0);
            if candidate.distance(cur_pos) >= 1_000_000.0 {
                return candidate;
            }
        }
    }
    let angle = ((hop_index.wrapping_mul(73) % 360) as f64).to_radians();
    let r = 6.0 * crate::services::space_destiny::AU_IN_METERS;
    DVec3::new(r * angle.cos(), 1.2 * crate::services::space_destiny::AU_IN_METERS, r * angle.sin())
}

/// Steps wormhole PvE state per system tick:
/// - Tracks first warp-in activation (`activated_at_downtime`) for W-space sites.
/// - Triggers delayed Sleeper waves on Shattered Debris/Ice Fields.
/// - Triggers C5/C6 capital escalations (`Upgraded Avenger`: 3 in C5, 4 in C6, capped at 2 per
///   capital class / 4 total) and despawns escalation NPCs when the capital leaves or moves > 100 km.
/// - Completes C5/C6 Data/Relic sites when all guards are dead and all cans hacked, spawning a
///   `Decloaked Transmission Relay`.
/// - Warps `Arithmos Tyrannos` / `Hyleus Tyrannos` around the system if alive and not warp-scrambled.
pub async fn step_wormhole_pve_system(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    _dt: f64,
) {
    crate::services::space_destiny::space_docking_cloaking::collapse_expired_wormholes_in_system(
        ctx,
        solar_system_id,
        ctx.now_unix_secs(),
    )
    .await;
    if !(31_000_000..32_000_000).contains(&solar_system_id) {
        return;
    }
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    let view = sys_handle.view();
    let active_ships: HashMap<i64, (i64, u32)> = ctx.db.with_snapshot(|snap| {
        snap.characters
            .values()
            .filter(|c| {
                c.solar_system_id == solar_system_id
                    && c.station_id.is_none()
                    && c.structure_id.is_none()
                    && c.active_ship_id > 0
            })
            .filter_map(|c| {
                let tid = snap.items.get(&c.active_ship_id)?.type_id;
                let gid = ctx.sde.types.get(&tid).map(|t| t.group_id).unwrap_or(0);
                Some((c.active_ship_id, (c.character_id, gid)))
            })
            .collect()
    });

    let now_unix = ctx.now_unix_secs();
    let sim_elapsed_s = sys_handle.sim_elapsed_secs();

    let (
        avengers_to_despawn,
        avengers_to_spawn,
        delayed_waves_to_spawn,
        relays_to_spawn,
        drifter_warps,
        damaged_relays,
    ) = with_pve_exploration_reg(ctx, |reg| {
        let mut despawn_ids: Vec<i64> = Vec::new();
        let mut spawn_avenger_jobs: Vec<(String, i64, u8, [f64; 3], usize)> = Vec::new();
        let mut spawn_delayed_jobs: Vec<(String, u8, [f64; 3])> = Vec::new();
        let mut spawn_relay_jobs: Vec<(String, [f64; 3])> = Vec::new();
        let mut warp_jobs: Vec<(i64, DVec3, DVec3)> = Vec::new();

        let hacked = reg.hacked_containers.clone();
        let dt_counter = reg.downtime_counter;

        if let Some(sites) = reg.sites_by_system.get_mut(&solar_system_id) {
            for site in sites.iter_mut() {
                if site.wormhole_class.is_none() {
                    continue;
                }
                let site_vec = DVec3::from_array(site.position);

                // Despawn escalation Avengers if triggering capital left grid/system or moved > 100 km
                site.active_escalation_capitals.retain(|entry| {
                    let still_on_grid = active_ships.contains_key(&entry.ship_id)
                        && view.ball(entry.ship_id).is_some_and(|b| {
                            !matches!(b.mode, MovementMode::Warp { .. })
                                && b.position.distance(site_vec) <= 100_000.0
                                && b.position.distance(DVec3::from_array(entry.warp_in_pos))
                                    <= 100_000.0
                        });
                    if !still_on_grid {
                        despawn_ids.extend(entry.avenger_ball_ids.iter().copied());
                    }
                    still_on_grid
                });

                if site.cleared {
                    if !site.relay_spawned
                        && matches!(site.wormhole_class, Some(5 | 6))
                        && matches!(
                            site.site_category.as_str(),
                            "WormholeCombat" | "Data" | "Relic"
                        )
                    {
                        spawn_relay_jobs.push((site.site_id.clone(), site.position));
                    }
                    continue;
                }

                // Auto-complete Sleeper Data/Relic site when all guards dead and all cans hacked
                if matches!(site.site_category.as_str(), "Data" | "Relic")
                    && site.active_npc_ball_ids.is_empty()
                    && !site.hackable_can_ids.is_empty()
                    && site
                        .hackable_can_ids
                        .iter()
                        .all(|cid| hacked.contains(&(solar_system_id, *cid)))
                {
                    site.cleared = true;
                    if matches!(site.wormhole_class, Some(5 | 6)) && !site.relay_spawned {
                        spawn_relay_jobs.push((site.site_id.clone(), site.position));
                    }
                    continue;
                }

                // Check ships currently on grid (within 100 km and not warping)
                let mut on_grid_ships: Vec<(i64, i64, u32, [f64; 3])> = Vec::new();
                for (&ship_id, &(char_id, gid)) in &active_ships {
                    if let Some(sb) = view.ball(ship_id) {
                        if !matches!(sb.mode, MovementMode::Warp { .. })
                            && sb.position.distance(site_vec) <= 100_000.0
                        {
                            on_grid_ships.push((
                                ship_id,
                                char_id,
                                gid,
                                [sb.position.x, sb.position.y, sb.position.z],
                            ));
                        }
                    }
                }
                if on_grid_ships.is_empty() {
                    continue;
                }

                // First warp-in activates the W-space site for downtime despawn tracking
                site.activated_at_downtime.get_or_insert(dt_counter);

                // Delayed Sleeper wave for Shattered Debris / Ice Fields
                if site.is_shattered_resource_site && !site.delayed_wave_triggered {
                    site.delayed_wave_triggered = true;
                    site.current_wave = 1;
                    spawn_delayed_jobs.push((
                        site.site_id.clone(),
                        site.wormhole_class.unwrap_or(3),
                        site.position,
                    ));
                }

                // C5/C6 Capital Escalations (max 2 per class: Dreadnought vs Carrier/FAX, 4 total)
                if let Some(wh_c @ (5 | 6)) = site.wormhole_class {
                    if matches!(
                        site.site_category.as_str(),
                        "WormholeCombat" | "Data" | "Relic"
                    ) {
                        for (ship_id, char_id, gid, ship_pos) in on_grid_ships {
                            let Some(is_dread) = capital_escalation_class_for_group(gid) else {
                                continue;
                            };
                            if site
                                .active_escalation_capitals
                                .iter()
                                .any(|e| e.ship_id == ship_id)
                            {
                                continue;
                            }
                            let allowed = if is_dread {
                                if site.dread_escalation_triggers < 2 {
                                    site.dread_escalation_triggers += 1;
                                    true
                                } else {
                                    false
                                }
                            } else if site.carrier_escalation_triggers < 2 {
                                site.carrier_escalation_triggers += 1;
                                true
                            } else {
                                false
                            };
                            if allowed {
                                let batch = (site.dread_escalation_triggers
                                    + site.carrier_escalation_triggers)
                                    as usize;
                                site.active_escalation_capitals.push(
                                    ActiveCapitalEscalationEntry {
                                        ship_id,
                                        character_id: char_id,
                                        is_dreadnought: is_dread,
                                        warp_in_pos: ship_pos,
                                        avenger_ball_ids: Vec::new(),
                                    },
                                );
                                spawn_avenger_jobs.push((
                                    site.site_id.clone(),
                                    ship_id,
                                    wh_c,
                                    site.position,
                                    batch,
                                ));
                            }
                        }
                    }
                }
            }
        }

        let mut damaged_relays: Vec<i64> = Vec::new();
        for relay in reg.active_relays.values() {
            if relay.solar_system_id == solar_system_id && !relay.triggered {
                let was_attacked = match view.combat_state(relay.relay_ball_id) {
                    Some(rcs) => {
                        rcs.shield_hp < rcs.max_shield_hp
                            || rcs.armor_hp < rcs.max_armor_hp
                            || rcs.structure_hp < rcs.max_structure_hp
                    }
                    None => !view.contains_ball(relay.relay_ball_id),
                };
                if was_attacked {
                    damaged_relays.push(relay.relay_ball_id);
                }
            }
        }

        // Check Arithmos Tyrannos / Hyleus Tyrannos roaming warp-around if alive and not warp-scrambled
        for relay in reg.active_relays.values_mut() {
            if relay.solar_system_id != solar_system_id || !relay.triggered {
                continue;
            }
            let Some(drifter_bid) = relay.spawned_drifter_ball_id else {
                continue;
            };
            let Some(dball) = view.ball(drifter_bid) else {
                continue;
            };
            let is_scrambled = view.is_ball_scrambled(drifter_bid);
            if is_scrambled {
                continue;
            }
            // DERIVED: 240s per-grid Drifter loiter interval before warping to next celestial.
            let elapsed_u = now_unix.saturating_sub(relay.last_warp_unix);
            let elapsed_s = (sim_elapsed_s - relay.last_warp_sim_s).max(0.0);
            if (elapsed_u >= 240 || elapsed_s >= 240.0)
                && !matches!(dball.mode, MovementMode::Warp { .. })
            {
                let next_pos = pick_drifter_roam_destination(
                    &ctx.sde,
                    solar_system_id,
                    dball.position,
                    relay.warp_hop_count + 1,
                );
                relay.last_warp_unix = now_unix;
                relay.last_warp_sim_s = sim_elapsed_s;
                relay.warp_hop_count = relay.warp_hop_count.saturating_add(1);
                warp_jobs.push((drifter_bid, dball.position, next_pos));
            }
        }

        (
            despawn_ids,
            spawn_avenger_jobs,
            spawn_delayed_jobs,
            spawn_relay_jobs,
            warp_jobs,
            damaged_relays,
        )
    });
    drop(view);

    for relay_bid in damaged_relays {
        let _ = on_decloaked_relay_attacked_sync(ctx, solar_system_id, relay_bid);
    }

    for &bid in &avengers_to_despawn {
        let _ = sys_handle.remove_ball(bid).await;
    }
    if !avengers_to_despawn.is_empty() {
        with_mut_combat_runtime(ctx, |rt| {
            for bid in &avengers_to_despawn {
                rt.npc_entities.remove(bid);
            }
        });
    }

    for (site_id, ship_id, wh_c, site_pos, batch) in avengers_to_spawn {
        let ids = spawn_upgraded_avengers_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            &ctx.combat_ephemeral,
            solar_system_id,
            wh_c,
            DVec3::from_array(site_pos),
            batch,
        )
        .await;
        let attached = with_pve_exploration_reg(ctx, |reg| {
            let Some(site) = reg
                .sites_by_system
                .get_mut(&solar_system_id)
                .and_then(|l| l.iter_mut().find(|s| !s.cleared && s.site_id == site_id))
            else {
                return false;
            };
            if let Some(entry) = site
                .active_escalation_capitals
                .iter_mut()
                .find(|e| e.ship_id == ship_id)
            {
                entry.avenger_ball_ids = ids.clone();
                true
            } else {
                false
            }
        });
        if !attached {
            cleanup_unclaimed_wh_balls(ctx, solar_system_id, &ids).await;
        }
    }

    for (site_id, wh_c, site_pos) in delayed_waves_to_spawn {
        let wave_ids = crate::services::pve_exploration_sites::spawn_sleeper_wave_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            &ctx.combat_ephemeral,
            solar_system_id,
            wh_c,
            1,
            DVec3::from_array(site_pos),
        )
        .await;
        let attached = with_pve_exploration_reg(ctx, |reg| {
            if let Some(site) = reg
                .sites_by_system
                .get_mut(&solar_system_id)
                .and_then(|l| l.iter_mut().find(|s| !s.cleared && s.site_id == site_id))
            {
                site.active_npc_ball_ids = wave_ids.clone();
                site.npc_guards_spawned = true;
                true
            } else {
                false
            }
        });
        if !attached {
            cleanup_unclaimed_wh_balls(ctx, solar_system_id, &wave_ids).await;
        }
    }

    for (site_id, site_pos) in relays_to_spawn {
        let _ = spawn_decloaked_transmission_relay_core(
            &ctx.systems,
            &ctx.db,
            &ctx.sde,
            &ctx.combat_ephemeral,
            solar_system_id,
            &site_id,
            site_pos,
        )
        .await;
    }

    let had_drifter_warp_or_despawn = !drifter_warps.is_empty() || !avengers_to_despawn.is_empty();
    let mut warped_positions = Vec::with_capacity(drifter_warps.len());
    for (drifter_bid, cur_pos, next_pos) in drifter_warps {
        let _ = sys_handle
            .set_movement_mode(drifter_bid, MovementMode::new_warp(cur_pos, next_pos, 3.0))
            .await;
        warped_positions.push((drifter_bid, next_pos));
    }
    if !warped_positions.is_empty() {
        with_mut_combat_runtime(ctx, |rt| {
            for (drifter_bid, next_pos) in warped_positions {
                if let Some(npc) = rt.npc_entities.get_mut(&drifter_bid) {
                    npc.spawn_position = next_pos;
                }
            }
        });
    }
    if had_drifter_warp_or_despawn {
        crate::services::combat_crimewatch::combat_npc_ai::step_extended_npc_ai_sync(ctx, solar_system_id);
    }
}

/// Triggers the single delayed Sleeper wave if a pilot mines an asteroid in a Shattered Debris Field
/// or Shattered Ice Field (`feat:navigation.standard-shattered-wormholes`).
pub fn on_asteroid_mined_in_system(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    _char_id: i64,
) {
    if !(31_000_000..32_000_000).contains(&solar_system_id) {
        return;
    }
    // Cold systems cannot have active miners on grid and must remain pure no-ops without
    // flipping `delayed_wave_triggered` or waking the system (#1542).
    let Some(sys_handle) = ctx.systems.get_handle(solar_system_id) else {
        return;
    };
    let to_trigger: Vec<(String, u8, [f64; 3])> = with_pve_exploration_reg(ctx, |reg| {
        let dt_counter = reg.downtime_counter;
        let Some(sites) = reg.sites_by_system.get_mut(&solar_system_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for site in sites.iter_mut() {
            if site.is_shattered_resource_site && !site.delayed_wave_triggered && !site.cleared {
                site.activated_at_downtime.get_or_insert(dt_counter);
                site.delayed_wave_triggered = true;
                site.current_wave = 1;
                out.push((
                    site.site_id.clone(),
                    site.wormhole_class.unwrap_or(3),
                    site.position,
                ));
            }
        }
        out
    });
    if to_trigger.is_empty() {
        return;
    }
    for (site_id, wh_c, site_pos) in to_trigger {
        let (trigger_tid, other_tids) =
            crate::services::pve_exploration_sites::sleeper_npc_types_for_class_and_wave(wh_c, 1);
        let sentry_tid = sleeper_sentry_type_for_class(wh_c);
        let blue_loot =
            crate::services::pve_exploration_sites::sleeper_blue_loot_for_class(&ctx.sde, wh_c);
        let center = DVec3::from_array(site_pos);
        let mut spawned_ids = Vec::new();
        let mut spawned_entities = Vec::new();
        for (idx, tid) in std::iter::once(trigger_tid)
            .chain(other_tids)
            .enumerate()
        {
            let bid = ctx.db.with_mut_snapshot(|snap| {
                snap.next_entity_id += 1;
                snap.next_entity_id
            });
            let pos = center
                + DVec3::new(
                    ((idx as f64) - 1.0) * 2_500.0,
                    ((idx % 2) as f64) * 1_500.0,
                    0.0,
                );
            let sde_t = ctx.sde.types.get(&tid);
            let sde_attr = |aid: u16| sde_t.and_then(|t| t.default_attributes.get(&aid).copied());
            let mut cs = build_type_combat_state_from_sde(&ctx.sde, tid);
            if let Some(sig_rad) = sde_attr(552).filter(|&v| v > 0.0) {
                cs.signature_radius = sig_rad;
            }
            let ball = Ball {
                id: bid,
                type_id: tid,
                position: pos,
                velocity: DVec3::ZERO,
                max_velocity: sde_attr(37).filter(|&v| v > 0.0).unwrap_or(350.0),
                inertia: 0.8,
                mass: sde_t.map(|t| t.mass).filter(|&v| v > 0.0).unwrap_or(5_000_000.0),
                radius: sde_t.map(|t| t.radius).filter(|&v| v > 0.0).unwrap_or(45.0),
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            };
            let sleeper_meta = build_wh_npc_slim_meta(&ctx.sde, tid, 500_005, 0);
            sys_handle.try_spawn_ball_with_meta(ball, cs, sleeper_meta);
            let dmg_mult = sde_attr(64).unwrap_or(1.0);
            let em = sde_attr(114).unwrap_or(0.0) * dmg_mult;
            let th = sde_attr(118).unwrap_or(0.0) * dmg_mult;
            let ki = sde_attr(117).unwrap_or(0.0) * dmg_mult;
            let ex = sde_attr(116).unwrap_or(0.0) * dmg_mult;
            let damage_vector = if em > 0.0 || th > 0.0 || ki > 0.0 || ex > 0.0 {
                DamageVector {
                    em,
                    thermal: th,
                    kinetic: ki,
                    explosive: ex,
                }
            } else {
                DamageVector {
                    em: 80.0,
                    thermal: 80.0,
                    kinetic: 80.0,
                    explosive: 80.0,
                }
            };
            let remote_shield_rep = sde_attr(68).unwrap_or(0.0);
            let remote_armor_rep = sde_attr(84).unwrap_or(0.0);
            let remote_rep_range = if remote_shield_rep > 0.0 || remote_armor_rep > 0.0 {
                25_000.0
            } else {
                0.0
            };
            spawned_entities.push(ExtendedNpcEntity {
                ball_id: bid,
                type_id: tid,
                faction_id: 500_005,
                archetype: "Sleeper".into(),
                solar_system_id,
                spawn_group_id: 0,
                target_id: None,
                aggression_threat: HashMap::new(),
                threat_table: HashMap::new(),
                bounty_isk: 0.0,
                optimal_range: sde_attr(54).filter(|&v| v > 0.0).unwrap_or(20_000.0),
                orbit_range: sde_attr(416).filter(|&v| v > 0.0).unwrap_or(15_000.0),
                damage_vector,
                entropic_cycles: 0,
                drifter_overshield_hp: 0.0,
                drifter_doomsday_fired: false,
                web_speed_factor: sde_attr(20).filter(|&v| v < 0.0).unwrap_or(-50.0),
                web_range: sde_attr(514)
                    .or_else(|| sde_attr(580))
                    .unwrap_or(if sde_t.is_some() { 0.0 } else { 15_000.0 }),
                scram_strength: sde_attr(105)
                    .unwrap_or(if sde_t.is_some() { 0.0 } else { 2.0 }),
                scram_range: sde_attr(103)
                    .or_else(|| sde_attr(582))
                    .unwrap_or(if sde_t.is_some() { 0.0 } else { 12_000.0 }),
                neut_amount: sde_attr(97)
                    .unwrap_or(if sde_t.is_some() { 0.0 } else { 120.0 }),
                ecm_jammed: false,
                remote_shield_rep,
                remote_armor_rep,
                remote_rep_range,
                tag_drop_type_id: None,
                spawn_position: pos,
                sleeper_wh_class: wh_c,
                custom_cargo_loot: blue_loot,
            });
            spawned_ids.push(bid);
        }
        let sbid = ctx.db.with_mut_snapshot(|snap| {
            snap.next_entity_id += 1;
            snap.next_entity_id
        });
        let (sball, scs, sentity) = build_sleeper_sentry_entity(
            &ctx.sde,
            solar_system_id,
            sbid,
            sentry_tid,
            center + DVec3::new(3_000.0, 0.0, 2_500.0),
            wh_c,
        );
        let sentry_meta = build_wh_npc_slim_meta(&ctx.sde, sentry_tid, 500_005, 383);
        sys_handle.try_spawn_ball_with_meta(sball, scs, sentry_meta);
        spawned_entities.push(sentity);
        with_mut_combat_runtime(ctx, |rt| {
            for entity in spawned_entities {
                rt.npc_entities.insert(entity.ball_id, entity);
            }
        });
        spawned_ids.push(sbid);

        with_pve_exploration_reg(ctx, |reg| {
            if let Some(site) = reg
                .sites_by_system
                .get_mut(&solar_system_id)
                .and_then(|l| l.iter_mut().find(|s| s.site_id == site_id))
            {
                site.active_npc_ball_ids = spawned_ids;
                site.npc_guards_spawned = true;
            }
        });
    }
}

/// Processes downtime maintenance for W-space PvE sites:
/// - Resets per-site capital escalation counters (`dread_escalation_triggers`, `carrier_escalation_triggers`)
///   so escalation waves regenerate after downtime (`feat:pve.wormhole-capital-escalations`,
///   `feat:pve.wormhole-site-capital-escalation-cap`).
/// - Despawns activated W-space sites at the 3rd downtime after activation if completed, and at the
///   4th downtime after activation if left unfinished (`feat:pve.wormhole-site-downtime-despawn`).
pub fn process_wormhole_sites_on_downtime(ctx: &ServerContext) -> usize {
    let despawned_sites: Vec<(SolarSystemId, String, [f64; 3], Vec<i64>, Vec<ItemId>)> =
        with_pve_exploration_reg(ctx, |reg| {
            reg.downtime_counter = reg.downtime_counter.saturating_add(1);
            let dt = reg.downtime_counter;
            let mut removed = Vec::new();
            for (&sys_id, sites) in reg.sites_by_system.iter_mut() {
                sites.retain_mut(|site| {
                    if site.wormhole_class.is_none() {
                        return true;
                    }
                    // Regenerate capital escalation triggers at downtime
                    site.dread_escalation_triggers = 0;
                    site.carrier_escalation_triggers = 0;

                    let Some(act_dt) = site.activated_at_downtime else {
                        return true;
                    };
                    let elapsed_dt = dt.saturating_sub(act_dt);
                    let should_despawn = if site.cleared {
                        elapsed_dt >= 3
                    } else {
                        elapsed_dt >= 4
                    };
                    if should_despawn {
                        let mut ball_ids = std::mem::take(&mut site.active_npc_ball_ids);
                        for cap_entry in &site.active_escalation_capitals {
                            ball_ids.extend(cap_entry.avenger_ball_ids.iter().copied());
                        }
                        removed.push((
                            sys_id,
                            site.site_id.clone(),
                            site.position,
                            ball_ids,
                            std::mem::take(&mut site.hackable_can_ids),
                        ));
                        false
                    } else {
                        true
                    }
                });
            }
            if !removed.is_empty() {
                let mut relay_extra_balls: HashMap<(SolarSystemId, String), Vec<i64>> =
                    HashMap::new();
                reg.active_relays.retain(|_, relay| {
                    let belongs = removed.iter().any(|(rsys, rsite_id, _, _, _)| {
                        *rsys == relay.solar_system_id && rsite_id == &relay.site_id
                    });
                    if belongs {
                        let entry = relay_extra_balls
                            .entry((relay.solar_system_id, relay.site_id.clone()))
                            .or_default();
                        entry.push(relay.relay_ball_id);
                        if let Some(dbid) = relay.spawned_drifter_ball_id {
                            entry.push(dbid);
                        }
                    }
                    !belongs
                });
                for (rsys, rsite_id, _, ball_ids, _) in &mut removed {
                    if let Some(extra) = relay_extra_balls.remove(&(*rsys, rsite_id.clone())) {
                        for bid in extra {
                            if !ball_ids.contains(&bid) {
                                ball_ids.push(bid);
                            }
                        }
                    }
                    for &bid in ball_ids.iter() {
                        reg.sentry_last_fire_unix.remove(&bid);
                        reg.sentry_last_fire_sim_s.remove(&bid);
                    }
                }
            }
            removed
        });

    if despawned_sites.is_empty() {
        return 0;
    }

    let mut per_sys_removed_ids: HashMap<SolarSystemId, Vec<String>> = HashMap::new();
    let mut all_removed_balls: Vec<(SolarSystemId, i64)> = Vec::new();
    let mut removed_ast_balls: Vec<(SolarSystemId, i64)> = Vec::new();

    ctx.db.with_mut_snapshot(|snap| {
        for (sys_id, site_id, pos, ball_ids, can_ids) in &despawned_sites {
            if let Some(anoms) = snap.cosmic_anomalies.get_mut(sys_id) {
                anoms.retain(|a| &a.anomaly_id != site_id);
            }
            if let Some(sigs) = snap.cosmic_signatures.get_mut(sys_id) {
                sigs.retain(|s| &s.signature_id != site_id);
            }
            for &cid in can_ids {
                snap.items.remove(&cid);
                snap.item_positions.remove(&cid);
                all_removed_balls.push((*sys_id, cid));
            }
            for &bid in ball_ids {
                all_removed_balls.push((*sys_id, bid));
            }
            let site_vec = DVec3::from_array(*pos);
            snap.asteroids.retain(|&aid, a| {
                let is_site_ast = a.solar_system_id == *sys_id
                    && a.belt_id == 0
                    && DVec3::new(a.position.0, a.position.1, a.position.2).distance(site_vec)
                        <= 50_000.0;
                if is_site_ast {
                    removed_ast_balls.push((*sys_id, aid));
                }
                !is_site_ast
            });
            per_sys_removed_ids
                .entry(*sys_id)
                .or_default()
                .push(site_id.clone());
        }
    });

    if !all_removed_balls.is_empty() || !removed_ast_balls.is_empty() {
        with_mut_combat_runtime(ctx, |rt| {
            for (_, bid) in all_removed_balls.iter().chain(removed_ast_balls.iter()) {
                rt.npc_entities.remove(bid);
            }
        });
    }

    for (sys_id, bid) in all_removed_balls.iter().chain(removed_ast_balls.iter()) {
        if let Some(sys_handle) = ctx.systems.get_handle(*sys_id) {
            sys_handle.try_remove_ball(*bid);
        }
    }

    for (sys_id, ids) in per_sys_removed_ids {
        crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_anomaly_delta(
            ctx,
            sys_id,
            &[],
            &ids,
        );
        crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
            ctx,
            sys_id,
            &[],
            &ids,
        );
    }

    despawned_sites.len()
}

#[cfg(test)]
pub(crate) fn register_test_triggered_drifter_relay(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    relay_ball_id: i64,
    drifter_ball_id: i64,
) {
    let now_unix = ctx.now_unix();
    let sys_handle = ctx.systems.get_or_spawn(solar_system_id);
    with_pve_exploration_reg(ctx, |reg| {
        reg.active_relays.insert(
            relay_ball_id,
            DecloakedRelayInfo {
                relay_ball_id,
                solar_system_id,
                site_id: format!("WH-TEST-{relay_ball_id}"),
                position: [0.0; 3],
                capital_was_on_grid: true,
                triggered: true,
                spawned_drifter_ball_id: Some(drifter_ball_id),
                spawned_drifter_type_id: Some(34_495),
                last_warp_unix: now_unix,
                last_warp_sim_s: sys_handle.sim_elapsed_secs(),
                warp_hop_count: 0,
            },
        );
    });
}

#[cfg(test)]
#[path = "wormhole_pve_escalations_tests.rs"]
mod wormhole_pve_escalations_tests;

#[cfg(test)]
#[path = "wormhole_pve_escalations_edges_b4_tests.rs"]
mod wormhole_pve_escalations_edges_b4_tests;

