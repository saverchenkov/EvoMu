//! `space_mining_harvest` — Gameplay progression event dispatch on mining harvest / yield.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::quasar_campaign_state::CampaignEvent;

/// Concrete authentic contribution method for harvesting a type of SDE group `group_id`:
/// Ice (465) -> `MineIce`, Harvestable Cloud (711) -> `MineGas`, moon ore groups (1884, 1920-1923)
/// -> `MineMoon`, any other ore -> `MineAsteroid`.
pub fn mining_contribution_method(group_id: u32) -> &'static str {
    match group_id {
        465 => "MineIce",
        711 => "MineGas",
        1884 | 1920..=1923 => "MineMoon",
        _ => "MineAsteroid",
    }
}

pub fn dispatch_mining_gameplay_events(ctx: &ServerContext, char_id: i64, units: u64, sys_id: u32, ore_type_id: u32) {
    if units > 0 {
        crate::quasar_gateway::isolate_side_effect("space_mining_harvest.progression", || {
            ctx.quasar_gateway
                .progression
                .daily_goals
                .on_gameplay_event(char_id as u32, 2, units, &ctx.quasar_gateway);
            let ore_group_id = ctx.sde.types.get(&ore_type_id).map(|t| t.group_id);
            ctx.quasar_gateway
                .progression
                .career_goals
                .on_career_gameplay_event(
                    char_id as u32,
                    crate::services::quasar_career_goals::CareerGameplayEvent {
                        activity_kind: "mining",
                        type_id: Some(ore_type_id),
                        group_id: ore_group_id,
                        solar_system_id: Some(sys_id),
                        ..Default::default()
                    },
                    units,
                    &ctx.quasar_gateway,
                );
            ctx.quasar_gateway
                .progression
                .extra
                .on_campaign_gameplay_event(
                    char_id as u32,
                    CampaignEvent {
                        method: mining_contribution_method(ctx.sde.types.get(&ore_type_id).map(|t| t.group_id).unwrap_or(0)),
                        type_id: Some(ore_type_id),
                        solar_system_id: Some(sys_id),
                        faction_id: None,
                    },
                    units,
                    ctx.now_unix(),
                    &ctx.quasar_gateway,
                );
            let ore_vol = ctx.sde.types.get(&ore_type_id).map(|t| t.volume).unwrap_or(0.1) * (units as f64);
            let now_unix = ctx.now_unix();
            ctx.quasar_gateway.progression.achievements.on_gameplay_event_by_name(char_id as u32, &["timesMined"], 1, now_unix, &ctx.quasar_gateway);
            ctx.quasar_gateway.progression.achievements.on_gameplay_event_by_name(char_id as u32, &["totalMined"], units, now_unix, &ctx.quasar_gateway);
            ctx.quasar_gateway.progression.achievements.on_gameplay_event_by_name(char_id as u32, &["volumeMined"], ore_vol.round().max(1.0) as u64, now_unix, &ctx.quasar_gateway);
            crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
                ctx,
                char_id,
                &["MineMaterials", "MineOre"],
                units,
                Some(ore_type_id as i64),
            );
        });
        let ore_vol = ctx
            .sde
            .types
            .get(&ore_type_id)
            .map(|t| t.volume.max(0.1))
            .unwrap_or(1.0)
            * (units as f64);
        crate::services::sov_gameplay::record_sov_system_activity(ctx, sys_id, 0, ore_vol);
    }
}

pub fn deposit_mined_ore_and_record_ledger(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    target_flag: eve_db::InventoryFlag,
    ore_type_id: u32,
    mined_units: u64,
) {
    deposit_mined_ore_and_record_ledger_with_waste(
        ctx,
        char_id,
        ship_id,
        sys_id,
        target_flag,
        ore_type_id,
        mined_units,
        0,
    );
}

/// Resolves the specific online Upwell Refinery (`group_id == 1406`, excluding Metenox `81826`,
/// `state != "Destroyed"`, online Moon Drill) eligible to observe mining from `asteroid_id` /
/// `ast_pos` in `sys_id`. Returns `None` for non-moon ores (belts, anomalies, ice, gas),
/// non-Refinery structures, offline/destroyed Refineries, or non-matching moon fields.
pub fn resolve_moon_observer_structure_id(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    sys_id: u32,
    ore_type_id: u32,
    asteroid_id: Option<i64>,
    ast_pos: Option<[f64; 3]>,
) -> Option<i64> {
    let is_moon_ore = ctx
        .sde
        .types
        .get(&ore_type_id)
        .is_some_and(|t| matches!(t.group_id, 1884 | 1920..=1923));
    if !is_moon_ore {
        return None;
    }

    let is_eligible_refinery = |st: &eve_db::UpwellStructureRecord| -> bool {
        if st.solar_system_id != sys_id || st.state == "Destroyed" || st.type_id == 81826 {
            return false;
        }
        let is_refinery_group = ctx
            .sde
            .types
            .get(&st.type_id)
            .map_or_else(|| matches!(st.type_id, 35835 | 35836), |t| t.group_id == 1406);
        is_refinery_group
            && crate::services::mining_advanced::structure_has_online_moon_drill(
                snap,
                st.structure_id,
            )
    };

    if let Some(aid) = asteroid_id {
        if let Some(ext) = snap
            .moon_extractions
            .values()
            .find(|ext| ext.spawned_asteroid_ids.contains(&aid))
        {
            return snap
                .structures
                .get(&ext.structure_id)
                .filter(|st| is_eligible_refinery(st))
                .map(|st| st.structure_id);
        }
        if let Some(ast) = snap.asteroids.get(&aid) {
            if ast.belt_id > 0 {
                if snap.structures.contains_key(&ast.belt_id) {
                    return snap
                        .structures
                        .get(&ast.belt_id)
                        .filter(|st| is_eligible_refinery(st))
                        .map(|st| st.structure_id);
                }
                // Asteroid belongs to a regular asteroid belt or anomaly, not a structure moon field.
                return None;
            }
        }
    }

    let pos = ast_pos.or_else(|| {
        asteroid_id.and_then(|aid| {
            snap.asteroids
                .get(&aid)
                .map(|a| [a.position.0, a.position.1, a.position.2])
        })
    })?;
    const MAX_MOON_FIELD_DIST_SQ: f64 = 250_000.0 * 250_000.0;
    snap.structures
        .values()
        .filter(|st| is_eligible_refinery(st))
        .filter_map(|st| {
            let dx = st.position[0] - pos[0];
            let dy = st.position[1] - pos[1];
            let dz = st.position[2] - pos[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            (dist_sq <= MAX_MOON_FIELD_DIST_SQ).then_some((dist_sq, st.structure_id))
        })
        .min_by(|(d1, id1), (d2, id2)| {
            d1.partial_cmp(d2)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| id1.cmp(id2))
        })
        .map(|(_, id)| id)
}

/// Deposits mined ore (and residue waste) into ship inventory, records the character mining
/// ledger, and writes an observer mining ledger entry only when harvesting a moon-ore asteroid
/// from an eligible online Upwell Refinery's moon field.
pub fn deposit_mined_ore_for_asteroid_and_record_ledger_with_waste(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    target_flag: eve_db::InventoryFlag,
    ore_type_id: u32,
    mined_units: u64,
    wasted_units: u64,
    asteroid_id: Option<i64>,
    ast_pos: Option<[f64; 3]>,
) {
    if (mined_units > 0)
        .then(|| {
            ctx.db
                .add_or_stack_item(char_id, ship_id, target_flag, ore_type_id, mined_units as i64)
                .ok()
        })
        .flatten()
        .is_some()
    {
        let now_unix = ctx.now_unix_secs();
        let _ = ctx.db.record_mining_ledger_entry_with_waste(
            char_id,
            sys_id,
            ore_type_id,
            mined_units as i64,
            wasted_units as i64,
            now_unix,
        );
        let obs_id = ctx.db.with_snapshot(|snap| {
            resolve_moon_observer_structure_id(ctx, snap, sys_id, ore_type_id, asteroid_id, ast_pos)
        });
        if let Some(obs_id) = obs_id {
            let _ = ctx.db.record_observer_mining_ledger_entry(
                obs_id,
                char_id,
                ore_type_id,
                mined_units as i64,
                now_unix,
            );
        }
        dispatch_mining_gameplay_events(ctx, char_id, mined_units, sys_id, ore_type_id);
        crate::services::wormhole_pve_escalations::on_asteroid_mined_in_system(ctx, sys_id, char_id);
    }
}

pub fn deposit_mined_ore_and_record_ledger_with_waste(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    sys_id: u32,
    target_flag: eve_db::InventoryFlag,
    ore_type_id: u32,
    mined_units: u64,
    wasted_units: u64,
) {
    deposit_mined_ore_for_asteroid_and_record_ledger_with_waste(
        ctx,
        char_id,
        ship_id,
        sys_id,
        target_flag,
        ore_type_id,
        mined_units,
        wasted_units,
        None,
        None,
    );
}

/// Seeds or respawns the regional `"IceBelt"` cosmic anomaly and its SDE ice asteroids in a
/// designated ice solar system (`plan:MN-08`, 4-hour = `14,400`s respawn after depletion).
fn ice_belt_has_remaining_asteroid<'a>(
    mut asteroids: impl Iterator<Item = &'a eve_db::AsteroidRecord>,
    sys_id: u32,
    anom_pos: glam::DVec3,
) -> bool {
    asteroids.any(|a| {
        a.solar_system_id == sys_id
            && a.quantity > 0
            && glam::DVec3::new(a.position.0, a.position.1, a.position.2).distance(anom_pos)
                <= 50_000.0
    })
}

fn ice_belt_ready_for_respawn(anoms: &[eve_db::CosmicAnomalyRecord], now: u64) -> bool {
    let has_uncleared = anoms
        .iter()
        .any(|a| a.anomaly_type == "IceBelt" && !a.cleared);
    !has_uncleared
        && anoms.iter().any(|a| {
            a.anomaly_type == "IceBelt"
                && a.cleared
                && crate::services::mining_sites::is_ice_belt_ready_to_respawn(
                    now.saturating_sub(a.created_unix),
                )
        })
}

fn ice_belt_needs_clear_or_respawn(
    snap: &eve_db::WorldStateSnapshot,
    sys_id: u32,
    now: u64,
    seed_if_missing: bool,
) -> bool {
    let anoms = snap
        .cosmic_anomalies
        .get(&sys_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let needs_clear = anoms
        .iter()
        .filter(|a| a.anomaly_type == "IceBelt" && !a.cleared)
        .any(|anom| {
            !ice_belt_has_remaining_asteroid(
                snap.asteroids.values(),
                sys_id,
                glam::DVec3::from_array(anom.position),
            )
        });
    if needs_clear {
        return true;
    }
    let has_any_ice = anoms.iter().any(|a| a.anomaly_type == "IceBelt");
    (!has_any_ice && seed_if_missing) || ice_belt_ready_for_respawn(anoms, now)
}

pub(crate) fn build_ice_belt_asteroid_ball_and_state(
    aid: i64,
    tid: eve_sde::TypeId,
    units: u64,
    uvol: f64,
    rad: f64,
    pos: glam::DVec3,
    mass: f64,
) -> (crate::system_actor::AsteroidState, eve_destiny::Ball) {
    (
        crate::system_actor::AsteroidState {
            asteroid_id: aid,
            belt_id: 0,
            type_id: tid,
            initial_units: units,
            remaining_units: units,
            unit_volume: uvol,
            depleted: false,
            respawn_at_tick: None,
        },
        eve_destiny::Ball {
            id: aid,
            type_id: tid,
            position: pos,
            velocity: glam::DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass,
            radius: rad,
            speed_fraction: 0.0,
            mode: eve_destiny::MovementMode::Rigid,
        },
    )
}

pub(crate) type IceBeltRespawnDelta = (
    Vec<i64>,
    Vec<(i64, eve_sde::TypeId, u64, f64, f64, glam::DVec3)>,
);

pub(crate) type IceBeltRespawnFullDelta = (
    Vec<i64>,
    Vec<(i64, eve_sde::TypeId, u64, f64, f64, glam::DVec3)>,
    Vec<eve_db::CosmicAnomalyRecord>,
    Vec<String>,
    Vec<eve_db::CosmicSignatureRecord>,
    Vec<String>,
);

pub(crate) fn tick_ice_belt_respawn_core(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    sys_id: u32,
    now: u64,
) -> IceBeltRespawnDelta {
    tick_ice_belt_respawn_core_with_mode(sde, db, sys_id, now, true)
}

pub(crate) fn tick_ice_belt_respawn_core_with_mode(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    sys_id: u32,
    now: u64,
    seed_if_missing: bool,
) -> IceBeltRespawnDelta {
    let (old_ids, spawned, _, _, _, _) =
        tick_ice_belt_respawn_core_with_deltas(sde, db, sys_id, now, seed_if_missing);
    (old_ids, spawned)
}

pub(crate) fn tick_ice_belt_respawn_core_with_deltas(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    sys_id: u32,
    now: u64,
    seed_if_missing: bool,
) -> IceBeltRespawnFullDelta {
    if !crate::services::mining_sites::is_designated_ice_system(sys_id) {
        return (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }
    let Some(Ok(site)) = crate::services::mining_sites::resolve_regional_ice_belt(sde, sys_id)
    else {
        return (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    };
    if !site
        .asteroids
        .iter()
        .all(|a| sde.types.contains_key(&a.type_id))
    {
        return (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }
    if !db.with_snapshot(|snap| ice_belt_needs_clear_or_respawn(snap, sys_id, now, seed_if_missing))
    {
        return (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    }
    let type_vol_rad = |tid: u32| -> (f64, f64) {
        sde.types
            .get(&tid)
            .map(|t| (t.volume.max(0.001), t.radius.max(50.0)))
            .unwrap_or((0.001, 50.0))
    };
    let ice_pos =
        crate::services::sov_fw_insurgency::derive_system_site_position(sde, sys_id, 4, 10.5);
    let ice_pos_vec = glam::DVec3::from_array(ice_pos);

    db.with_mut_snapshot(|snap| {
        let mut newly_cleared_ids = Vec::new();
        if let Some(anoms) = snap.cosmic_anomalies.get_mut(&sys_id) {
            for anom in anoms.iter_mut().filter(|a| a.anomaly_type == "IceBelt" && !a.cleared) {
                let anom_pos = glam::DVec3::from_array(anom.position);
                if !ice_belt_has_remaining_asteroid(snap.asteroids.values(), sys_id, anom_pos) {
                    anom.cleared = true;
                    anom.remaining_volume = 0.0;
                    anom.created_unix = now;
                    anom.lifetime_seconds =
                        crate::services::mining_sites::ICE_BELT_RESPAWN_DELAY_SECS;
                    newly_cleared_ids.push(anom.anomaly_id.clone());
                }
            }
        }
        if !newly_cleared_ids.is_empty() {
            if let Some(sigs) = snap.cosmic_signatures.get_mut(&sys_id) {
                for s in sigs.iter_mut().filter(|s| newly_cleared_ids.contains(&s.signature_id)) {
                    s.collapsed = true;
                    s.signal_strength = 0.0;
                }
            }
        }

        let anoms = snap
            .cosmic_anomalies
            .get(&sys_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let has_any_ice = anoms.iter().any(|a| a.anomaly_type == "IceBelt");
        if (!has_any_ice && !seed_if_missing)
            || (has_any_ice && !ice_belt_ready_for_respawn(anoms, now))
        {
            return (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                newly_cleared_ids.clone(),
                Vec::new(),
                newly_cleared_ids,
            );
        }

        let mut old_ids = Vec::new();
        snap.asteroids.retain(|&aid, a| {
            let remove = a.solar_system_id == sys_id
                && a.belt_id == 0
                && glam::DVec3::new(a.position.0, a.position.1, a.position.2)
                    .distance(ice_pos_vec)
                    <= 50_000.0;
            if remove {
                old_ids.push(aid);
            }
            !remove
        });
        let mut removed_anom_ids = newly_cleared_ids.clone();
        if let Some(anoms) = snap.cosmic_anomalies.get_mut(&sys_id) {
            anoms.retain(|a| {
                let drop_rec = a.anomaly_type == "IceBelt";
                if drop_rec && !removed_anom_ids.contains(&a.anomaly_id) {
                    removed_anom_ids.push(a.anomaly_id.clone());
                }
                !drop_rec
            });
        }
        let mut removed_sig_ids = newly_cleared_ids;
        if let Some(sigs) = snap.cosmic_signatures.get_mut(&sys_id) {
            sigs.retain(|s| {
                let drop_rec = s.sig_group == "IceBelt";
                if drop_rec && !removed_sig_ids.contains(&s.signature_id) {
                    removed_sig_ids.push(s.signature_id.clone());
                }
                !drop_rec
            });
        }

        snap.next_entity_id += 1;
        let anom_id = format!("DNG-{}-{}", site.dungeon_id, snap.next_entity_id);
        let mut volume = 0.0_f64;
        let mut spawned = Vec::with_capacity(site.asteroids.len());
        for (i, a) in site.asteroids.iter().enumerate() {
            let off = crate::services::mining_sites::asteroid_offset(i);
            let pos = [ice_pos[0] + off[0], ice_pos[1] + off[1], ice_pos[2] + off[2]];
            let (uvol, rad) = type_vol_rad(a.type_id);
            volume += a.units as f64 * uvol;
            snap.next_entity_id += 1;
            let aid = snap.next_entity_id;
            snap.asteroids.insert(
                aid,
                eve_db::AsteroidRecord {
                    asteroid_id: aid,
                    solar_system_id: sys_id,
                    belt_id: 0,
                    type_id: a.type_id,
                    quantity: a.units,
                    initial_quantity: a.units,
                    position: (pos[0], pos[1], pos[2]),
                    radius: rad,
                },
            );
            spawned.push((
                aid,
                a.type_id,
                a.units as u64,
                uvol,
                rad,
                glam::DVec3::from_array(pos),
            ));
        }
        let anom_rec = eve_db::CosmicAnomalyRecord {
            anomaly_id: anom_id.clone(),
            solar_system_id: sys_id,
            name: site.name.clone(),
            anomaly_type: "IceBelt".into(),
            position: ice_pos,
            signal_strength: 1.0,
            ore_types: site.ore_types(),
            remaining_volume: volume,
            created_unix: now,
            lifetime_seconds: crate::services::mining_sites::ICE_BELT_RESPAWN_DELAY_SECS,
            cleared: false,
        };
        let sig_rec = eve_db::CosmicSignatureRecord {
            signature_id: anom_id,
            solar_system_id: sys_id,
            sig_group: "IceBelt".into(),
            type_name: site.name.clone(),
            signal_strength: 1.0,
            position: ice_pos,
            wormhole_type_id: None,
            destination_system_id: None,
            created_unix: now,
            lifetime_seconds: crate::services::mining_sites::ICE_BELT_RESPAWN_DELAY_SECS,
            max_mass_kg: 0.0,
            remaining_mass_kg: 0.0,
            max_jump_mass_kg: 0.0,
            collapsed: false,
        };
        snap.cosmic_anomalies
            .entry(sys_id)
            .or_default()
            .push(anom_rec.clone());
        snap.cosmic_signatures
            .entry(sys_id)
            .or_default()
            .push(sig_rec.clone());
        (
            old_ids,
            spawned,
            vec![anom_rec],
            removed_anom_ids,
            vec![sig_rec],
            removed_sig_ids,
        )
    })
}

pub(crate) fn tick_ice_belt_respawn_with_handle(
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
    handle: &crate::system_actor::SystemHandle,
    sys_id: u32,
    now: u64,
) {
    let (old_ids, newly_spawned) = tick_ice_belt_respawn_core_with_mode(sde, db, sys_id, now, false);
    if !old_ids.is_empty() || !newly_spawned.is_empty() {
        for old_id in old_ids {
            handle.try_remove_ball(old_id);
        }
        for (aid, tid, units, uvol, rad, pos) in newly_spawned {
            let (st, ball) = build_ice_belt_asteroid_ball_and_state(
                aid, tid, units, uvol, rad, pos, 80_000.0,
            );
            handle.try_spawn_asteroid(st, ball);
        }
    }
}

pub(crate) fn tick_ice_belt_respawn_in_seed_ctx(
    seed_ctx: &mut crate::system_actor::SystemContentSeedContext<'_>,
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
) {
    if !seed_ctx.db_read_safe {
        return;
    }
    let (old_ids, newly_spawned) = tick_ice_belt_respawn_core_with_mode(
        sde,
        db,
        seed_ctx.solar_system_id,
        seed_ctx.now_unix_secs(),
        false,
    );
    for old_id in old_ids {
        let _ = seed_ctx.ballpark.remove_ball(old_id);
    }
    for (aid, tid, units, uvol, rad, pos) in newly_spawned {
        let (st, ball) =
            build_ice_belt_asteroid_ball_and_state(aid, tid, units, uvol, rad, pos, 80_000.0);
        seed_ctx.spawn_asteroid(st, ball);
    }
}

pub fn tick_ice_belt_respawn_sync(ctx: &ServerContext, sys_id: u32) {
    let (old_ids, newly_spawned) =
        tick_ice_belt_respawn_core(&ctx.sde, &ctx.db, sys_id, ctx.now_unix_secs());
    if !old_ids.is_empty() || !newly_spawned.is_empty() {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            for old_id in old_ids {
                handle.try_remove_ball(old_id);
            }
            for (aid, tid, units, uvol, rad, pos) in newly_spawned {
                let (st, ball) = build_ice_belt_asteroid_ball_and_state(
                    aid, tid, units, uvol, rad, pos, 80_000.0,
                );
                handle.try_spawn_asteroid(st, ball);
            }
        }
    }
}

/// Evaluates 4-hour ice belt respawn timers across all systems with a depleted `"IceBelt"` anomaly.
pub fn tick_all_ice_belt_respawns_sync(ctx: &ServerContext) {
    let now = ctx.now_unix();
    let sys_ids: Vec<u32> = ctx.db.with_snapshot(|snap| {
        snap.cosmic_anomalies
            .iter()
            .filter_map(|(&sys_id, anoms)| ice_belt_ready_for_respawn(anoms, now).then_some(sys_id))
            .collect()
    });
    for sys_id in sys_ids {
        tick_ice_belt_respawn_sync(ctx, sys_id);
    }
}

const fn wh_row(type_id: eve_sde::TypeId, total_units: i64) -> super::mining_sites::OreQuantityRow {
    super::mining_sites::OreQuantityRow {
        selector: super::mining_sites::OreSelector::Type(type_id),
        total_units,
    }
}

/// Guarded W-space ore anomaly definition.
///
/// DERIVED (from eve-wiki; SDE dungeons lack wormhole class column): wormhole class bands
/// (`wh_class_min..=wh_class_max`) and Sleeper guard waves are transcribed from EVE University
/// wiki deposit articles, while asteroid type layouts and counts come from SDE `sde_dungeons`
/// and `sde_dungeon_asteroid_counts`.
#[derive(Debug, Clone, Copy)]
pub struct WormholeOreSiteDef {
    pub dungeon_name: &'static str,
    pub wh_class_min: u8,
    pub wh_class_max: u8,
    pub rows: &'static [super::mining_sites::OreQuantityRow],
    pub guards: &'static [(eve_sde::TypeId, u32)],
    pub source: &'static str,
}

// DERIVED (from eve-wiki; SDE dungeons lack wormhole class column)
pub const WORMHOLE_ORE_SITES: &[WormholeOreSiteDef] = &[
    WormholeOreSiteDef {
        dungeon_name: "Ordinary Perimeter Deposit",
        wh_class_min: 1,
        wh_class_max: 6,
        rows: &[wh_row(46678, 10_000), wh_row(46676, 20_000), wh_row(46679, 20_000), wh_row(46683, 200_000), wh_row(46684, 200_000), wh_row(46686, 1_620_000)],
        guards: &[(30209, 3), (30210, 2)],
        source: "eve-wiki/articles/Ordinary_Perimeter_Deposit.md:25-37",
    },
    WormholeOreSiteDef {
        dungeon_name: "Common Perimeter Deposit",
        wh_class_min: 1,
        wh_class_max: 6,
        rows: &[wh_row(46678, 20_000), wh_row(46676, 30_000), wh_row(46679, 40_000), wh_row(46683, 300_000), wh_row(46684, 300_000), wh_row(46686, 520_000)],
        guards: &[(30209, 5)],
        source: "eve-wiki/articles/Common_Perimeter_Deposit.md:24-35",
    },
    WormholeOreSiteDef {
        dungeon_name: "Unexceptional Frontier Deposit",
        wh_class_min: 1,
        wh_class_max: 6,
        rows: &[wh_row(46678, 30_000), wh_row(46676, 50_000), wh_row(46679, 60_000), wh_row(46683, 400_000), wh_row(46684, 400_000)],
        guards: &[(30211, 1), (30209, 2), (30210, 2)],
        source: "eve-wiki/articles/Unexceptional_Frontier_Deposit.md:26-38",
    },
    WormholeOreSiteDef {
        dungeon_name: "Average Frontier Deposit",
        wh_class_min: 1,
        wh_class_max: 6,
        rows: &[wh_row(46678, 30_000), wh_row(46676, 39_999), wh_row(46679, 450_000), wh_row(46683, 300_000), wh_row(46684, 300_000), wh_row(46686, 700_000)],
        guards: &[(30209, 3), (30200, 1)],
        source: "eve-wiki/articles/Average_Frontier_Deposit.md:27-39",
    },
    WormholeOreSiteDef {
        dungeon_name: "Isolated Core Deposit",
        wh_class_min: 5,
        wh_class_max: 6,
        rows: &[wh_row(46678, 36_000), wh_row(46676, 48_000), wh_row(46679, 72_000), wh_row(46683, 720_000), wh_row(46684, 720_000)],
        guards: &[(30201, 1), (30209, 2)],
        source: "eve-wiki/articles/Isolated_Core_Deposit.md:26-37",
    },
    WormholeOreSiteDef {
        dungeon_name: "Rarified Core Deposit",
        wh_class_min: 5,
        wh_class_max: 6,
        rows: &[wh_row(46678, 100_000), wh_row(46676, 160_000), wh_row(46679, 200_000), wh_row(46683, 1_200_000), wh_row(46684, 1_000_000), wh_row(46686, 960_000)],
        guards: &[(30196, 1), (30206, 2)],
        source: "eve-wiki/articles/Rarified_Core_Deposit.md:30-42",
    },
    WormholeOreSiteDef {
        dungeon_name: "Uncommon Core Deposit",
        wh_class_min: 5,
        wh_class_max: 6,
        rows: &[wh_row(46678, 40_000), wh_row(46676, 60_000), wh_row(46679, 70_000), wh_row(46683, 590_000), wh_row(46684, 600_000), wh_row(46686, 500_000)],
        guards: &[(30202, 1), (30210, 2)],
        source: "eve-wiki/articles/Uncommon_Core_Deposit.md:26-38",
    },
    WormholeOreSiteDef {
        dungeon_name: "Unusual Core Deposit",
        wh_class_min: 5,
        wh_class_max: 6,
        rows: &[wh_row(46678, 70_000), wh_row(46676, 100_000), wh_row(46679, 120_000), wh_row(46683, 800_000), wh_row(46684, 800_000)],
        guards: &[(30200, 2)],
        source: "eve-wiki/articles/Unusual_Core_Deposit.md:24-34",
    },
    WormholeOreSiteDef {
        dungeon_name: "Infrequent Core Deposit",
        wh_class_min: 5,
        wh_class_max: 6,
        rows: &[wh_row(46678, 50_000), wh_row(46676, 70_000), wh_row(46679, 90_000), wh_row(46683, 400_000), wh_row(46684, 400_000), wh_row(46686, 868_000)],
        guards: &[(30203, 2)],
        source: "eve-wiki/articles/Infrequent_Core_Deposit.md:25-36",
    },
    WormholeOreSiteDef {
        dungeon_name: "Exceptional Core Deposit",
        wh_class_min: 5,
        wh_class_max: 6,
        rows: &[wh_row(46678, 80_000), wh_row(46676, 120_000), wh_row(46679, 160_000), wh_row(46683, 1_000_000), wh_row(46684, 1_000_000), wh_row(46686, 1_530_000)],
        guards: &[(30196, 1)],
        source: "eve-wiki/articles/Exceptional_Core_Deposit.md:29-40",
    },
    WormholeOreSiteDef {
        dungeon_name: "Shattered Debris Field",
        wh_class_min: 12,
        wh_class_max: 18,
        rows: &[wh_row(46678, 250_000), wh_row(46676, 460_000), wh_row(46679, 200_000), wh_row(46683, 383_730), wh_row(46686, 1_631_280)],
        guards: &[(30212, 2), (30203, 1)],
        source: "eve-wiki/articles/Shattered_Debris_Field.md:26-41",
    },
];

// DERIVED (from eve-wiki; SDE dungeons lack wormhole class column)
pub fn wormhole_ore_sites_for_class(wh_class: u8) -> Vec<&'static WormholeOreSiteDef> {
    match wh_class {
        1..=6 => WORMHOLE_ORE_SITES
            .iter()
            .filter(|d| wh_class >= d.wh_class_min && wh_class <= d.wh_class_max)
            .collect(),
        // C13 small-ship shattered: C1..=C3 deposits + Shattered Debris Field (no C5-C6 Core Deposits).
        13 => WORMHOLE_ORE_SITES
            .iter()
            .filter(|d| (d.wh_class_min <= 3 && d.wh_class_max >= 1) || d.dungeon_name == "Shattered Debris Field")
            .collect(),
        // Thera (C12) and Drifter shattered (C14..=C18): non-Core C1..=C4 deposits + Shattered Debris Field.
        12 | 14..=18 => WORMHOLE_ORE_SITES
            .iter()
            .filter(|d| (d.wh_class_min <= 4 && d.wh_class_max >= 1) || d.dungeon_name == "Shattered Debris Field")
            .collect(),
        _ => WORMHOLE_ORE_SITES
            .iter()
            .filter(|d| 3 >= d.wh_class_min && 3 <= d.wh_class_max)
            .collect(),
    }
}

pub fn resolve_wormhole_ore_site_with_dungeon(
    sde: &eve_sde::SdeRegistry,
    def: &WormholeOreSiteDef,
) -> Result<(u32, Vec<(eve_sde::TypeId, i64)>), String> {
    let site_def = super::mining_sites::OreSiteDef {
        dungeon_name: def.dungeon_name,
        kind: super::mining_sites::SiteKind::Anomaly,
        band: super::mining_sites::SiteBand::NullSec,
        rows: def.rows,
        source: def.source,
    };
    let resolved = super::mining_sites::resolve_ore_site(sde, &site_def)?;
    Ok((
        resolved.dungeon_id,
        resolved.asteroids.into_iter().map(|a| (a.type_id, a.units)).collect(),
    ))
}

pub fn resolve_wormhole_ore_site(
    sde: &eve_sde::SdeRegistry,
    def: &WormholeOreSiteDef,
) -> Result<Vec<(eve_sde::TypeId, i64)>, String> {
    resolve_wormhole_ore_site_with_dungeon(sde, def).map(|(_, rocks)| rocks)
}

/// SDE type ID of the "Shattered Planet" celestial marking shattered wormhole systems.
pub const SHATTERED_PLANET_TYPE_ID: u32 = 30_889;
/// Default wormhole class used when a synthetic J-space system lacks SDE `wormhole_class_id`.
const DEFAULT_UNCLASSIFIED_WH_CLASS: u8 = 3;

/// Resolves the wormhole mining class (`1..=6 | 12..=18`) for `sys_id` from SDE (`PVE-067`).
///
/// Unclassified J-space systems (`31_000_000..32_000_000` without `wormhole_class_id`) default to
/// `DEFAULT_UNCLASSIFIED_WH_CLASS` (3) consistently across both seeding and unseeded prediction.
pub fn resolve_wormhole_ore_class_for_system(
    sde: &eve_sde::SdeRegistry,
    sys_id: u32,
) -> Option<u8> {
    let sys = sde.solar_systems.get(&sys_id)?;
    let wh_class_opt = sys
        .wormhole_class_id
        .or_else(|| {
            sde.constellations
                .get(&sys.constellation_id)
                .and_then(|c| c.wormhole_class_id)
        })
        .or_else(|| {
            sde.regions
                .get(&sys.region_id)
                .and_then(|r| r.wormhole_class_id)
        })
        .map(|c| c as u8);
    if eve_sde::classification::is_wormhole_system(sde, sys_id)
        || wh_class_opt.is_some_and(|c| matches!(c, 1..=6 | 12..=18))
    {
        Some(
            wh_class_opt
                .filter(|&c| matches!(c, 1..=6 | 12..=18))
                .unwrap_or(DEFAULT_UNCLASSIFIED_WH_CLASS),
        )
    } else {
        None
    }
}

/// Shared single-source-of-truth wormhole ore anomaly candidate pool used by both live seeding
/// (`sample_wormhole_ore_sites_for_system`) and unseeded Agency/cache prediction (`PVE-067`).
///
/// Shattered status is determined from wormhole class (`12..=18`) or a `SHATTERED_PLANET_TYPE_ID`
/// (`30_889`) celestial in SDE, matching all moonless shattered wormholes as well as shattered
/// systems that also contain moons (e.g. `31001159`, `31002177`).
pub fn wormhole_ore_candidate_pool_for_system(
    sde: &eve_sde::SdeRegistry,
    sys_id: u32,
    wh_class: u8,
) -> (bool, Vec<&'static WormholeOreSiteDef>) {
    let has_shattered_celestial = sde
        .celestials_in_system_slice(sys_id)
        .iter()
        .any(|c| c.type_id == SHATTERED_PLANET_TYPE_ID);
    let is_shattered = matches!(wh_class, 12..=18) || has_shattered_celestial;
    let candidates = if (1..=6).contains(&wh_class) && has_shattered_celestial {
        let lo = wh_class.saturating_sub(1).max(1);
        let hi = (wh_class + 1).min(6);
        WORMHOLE_ORE_SITES
            .iter()
            .filter(|d| {
                (d.wh_class_min <= hi && d.wh_class_max >= lo)
                    || d.dungeon_name == "Shattered Debris Field"
            })
            .collect()
    } else {
        wormhole_ore_sites_for_class(wh_class)
    };
    (is_shattered, candidates)
}

pub fn sample_wormhole_ore_sites_for_system(
    sde: &eve_sde::SdeRegistry,
    rng: &crate::rng::MechanicRng,
    sys_id: u32,
    wh_class: u8,
) -> Vec<&'static WormholeOreSiteDef> {
    let (is_shattered, mut candidates) =
        wormhole_ore_candidate_pool_for_system(sde, sys_id, wh_class);
    let target_count = candidates.len().min(4);
    let start_idx = if is_shattered {
        if let Some(pos) = candidates.iter().position(|d| d.dungeon_name == "Shattered Debris Field") {
            candidates.swap(0, pos);
            1
        } else {
            0
        }
    } else {
        0
    };
    for i in start_idx..target_count {
        let rem = candidates.len() - i;
        let pick = i + ((rng.try_next_u64().unwrap_or(0) as usize) % rem);
        candidates.swap(i, pick);
    }
    candidates.truncate(target_count);
    candidates
}

pub fn collect_persisted_wormhole_guard_sites(
    snap: &eve_db::WorldStateSnapshot,
    sys_id: u32,
) -> Vec<([f64; 3], &'static WormholeOreSiteDef)> {
    snap.cosmic_anomalies
        .get(&sys_id)
        .map(|anoms| {
            anoms
                .iter()
                .filter(|a| a.anomaly_type == "OreAnomaly" && !a.cleared)
                .filter_map(|a| {
                    WORMHOLE_ORE_SITES
                        .iter()
                        .find(|def| def.dungeon_name == a.name)
                        .map(|def| (a.position, def))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Resolves total reprocessable base materials across `portions` batches from SDE
/// `sde_type_materials` (`type_materials` for fixed-output items; `randomized_type_materials`
/// for Prismaticite `90041`/`90307` and Unrefined Minerals `90283..=90298`, rolling each
/// batch independently and accumulating per-mineral base quantities).
pub fn resolve_reprocessable_materials_for_portions(
    sde: &eve_sde::SdeRegistry,
    inv_type: &eve_sde::InvType,
    item_id: i64,
    next_entity_id: i64,
    rng_bits: u64,
    portions: i32,
    deterministic_quote: bool,
) -> Option<Vec<eve_sde::TypeMaterialEntry>> {
    if let Some(mats) = sde.type_materials.get(&inv_type.type_id).filter(|m| !m.is_empty()) {
        let p = portions.max(0) as u64;
        return Some(
            mats.iter()
                .map(|m| eve_sde::TypeMaterialEntry {
                    material_type_id: m.material_type_id,
                    quantity: m.quantity.saturating_mul(p),
                })
                .collect(),
        );
    }
    let rand_mats = sde.randomized_type_materials_for(inv_type.type_id);
    if rand_mats.is_empty() {
        return None;
    }
    let total_batches = portions.max(0) as usize;
    if total_batches == 0 {
        return Some(Vec::new());
    }
    let sim_batches = total_batches.min(10_000);
    let mut totals = vec![0_u64; rand_mats.len()];
    let base_seed = (item_id as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(next_entity_id as u64)
        ^ rng_bits;
    for batch_idx in 0..sim_batches {
        let (idx, qty) = if deterministic_quote {
            let idx = if rand_mats.len() == 1 {
                0
            } else {
                (item_id.unsigned_abs() as usize).wrapping_add(batch_idx) % rand_mats.len()
            };
            let entry = &rand_mats[idx];
            let lo = entry.quantity_min.min(entry.quantity_max);
            let hi = entry.quantity_min.max(entry.quantity_max);
            (idx, lo + (hi - lo) / 2)
        } else {
            let mut s = base_seed.wrapping_add((batch_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
            s = (s ^ (s >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            s = (s ^ (s >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            s ^= s >> 31;
            let idx = if rand_mats.len() == 1 { 0 } else { (s as usize) % rand_mats.len() };
            let entry = &rand_mats[idx];
            let lo = entry.quantity_min.min(entry.quantity_max);
            let hi = entry.quantity_min.max(entry.quantity_max);
            let qty = if lo == hi {
                lo
            } else {
                let qty_roll = s.rotate_left(31).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                lo + (qty_roll % (hi - lo + 1))
            };
            (idx, qty)
        };
        totals[idx] = totals[idx].saturating_add(qty);
    }
    let mut out = Vec::new();
    for (entry, sum) in rand_mats.iter().zip(totals.into_iter()) {
        if sum == 0 {
            continue;
        }
        let scaled = if total_batches > sim_batches {
            ((u128::from(sum) * (total_batches as u128)) / (sim_batches as u128)) as u64
        } else {
            sum
        };
        out.push(eve_sde::TypeMaterialEntry {
            material_type_id: entry.material_type_id,
            quantity: scaled,
        });
    }
    Some(out)
}

pub fn resolve_reprocessable_materials(
    sde: &eve_sde::SdeRegistry,
    inv_type: &eve_sde::InvType,
    item_id: i64,
    next_entity_id: i64,
    rng_bits: u64,
    deterministic_quote: bool,
) -> Option<Vec<eve_sde::TypeMaterialEntry>> {
    resolve_reprocessable_materials_for_portions(
        sde,
        inv_type,
        item_id,
        next_entity_id,
        rng_bits,
        1,
        deterministic_quote,
    )
}

pub const WORMHOLE_GUARD_TYPE_IDS: &[eve_sde::TypeId] =
    &[30209, 30210, 30211, 30212, 30200, 30201, 30202, 30203, 30206, 30196];

pub fn build_wormhole_guard_wave(
    next_entity_id: &mut i64,
    centre: [f64; 3],
    guards: &[(eve_sde::TypeId, u32)],
    out: &mut Vec<(i64, eve_sde::TypeId, glam::DVec3)>,
) {
    let total: u32 = guards.iter().map(|&(_, c)| c).sum();
    let mut idx: u32 = 0;
    for &(npc_tid, count) in guards {
        for _ in 0..count {
            *next_entity_id += 1;
            let angle = (idx as f64) * std::f64::consts::TAU / (total.max(1) as f64);
            idx += 1;
            out.push((
                *next_entity_id,
                npc_tid,
                glam::DVec3::new(centre[0] + angle.cos() * 4_500.0, centre[1] + 500.0, centre[2] + angle.sin() * 4_500.0),
            ));
        }
    }
}

pub(crate) fn build_wh_ore_guard_ball_and_meta(
    sde: &eve_sde::SdeRegistry,
    npc_tid: eve_sde::TypeId,
    gid: i64,
    gpos: glam::DVec3,
) -> (eve_destiny::Ball, eve_destiny::CombatState, eve_destiny::SlimItemMeta) {
    let npc_rec = sde.types.get(&npc_tid);
    let npc_rad = npc_rec.map(|t| t.radius.max(25.0)).unwrap_or(45.0);
    let npc_mass = npc_rec.map(|t| t.mass.max(10_000.0)).unwrap_or(1_200_000.0);
    let max_vel = npc_rec
        .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::MAX_VELOCITY))
        .copied()
        .unwrap_or(320.0);
    // DERIVED: Sleeper NPC types lack dogma attr 70 (agility) in SDE; default 1.0 matches space_destiny.rs.
    let inertia = npc_rec
        .and_then(|t| t.default_attributes.get(&eve_sde::attr_ids::AGILITY))
        .copied()
        .unwrap_or(1.0);
    let ball = eve_destiny::Ball {
        id: gid,
        type_id: npc_tid,
        position: gpos,
        velocity: glam::DVec3::ZERO,
        max_velocity: max_vel,
        inertia,
        mass: npc_mass,
        radius: npc_rad,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    };
    let fac_owner = npc_rec
        .and_then(|t| t.faction_id)
        .filter(|&f| f > 0)
        .map(i64::from)
        .unwrap_or(500_021);
    let npc_meta = eve_destiny::SlimItemMeta {
        group_id: npc_rec.map(|t| t.group_id).unwrap_or(301),
        category_id: npc_rec.map(|t| t.category_id).unwrap_or(11),
        owner_id: fac_owner,
        char_id: None,
        corp_id: crate::services::combat_crimewatch::combat_npc_ai::resolve_npc_corp_id_for_sde_faction(
            sde,
            fac_owner,
        ),
        alliance_id: -1,
        security_status: -1.0,
        is_cloaked: false,
        name: npc_rec.and_then(|t| (!t.name.is_empty()).then(|| t.name.clone())),
        ..Default::default()
    };
    let cs = crate::services::pve_exploration_seeding::build_type_combat_state_from_sde(sde, npc_tid);
    (ball, cs, npc_meta)
}

pub async fn spawn_wormhole_ore_guards(
    ctx: &ServerContext,
    sys_id: u32,
    guard_waves: Vec<(i64, eve_sde::TypeId, glam::DVec3)>,
) {
    if guard_waves.is_empty() {
        return;
    }
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    for (gid, npc_tid, gpos) in guard_waves {
        let (ball, cs, npc_meta) = build_wh_ore_guard_ball_and_meta(&ctx.sde, npc_tid, gid, gpos);
        let _ = handle.spawn_ball_with_meta(ball, cs, npc_meta).await;
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct WhOreAnomalyGuardState {
    pub guards_spawned: bool,
    pub surviving_guards: Vec<(i64, eve_sde::TypeId, [f64; 3])>,
}

const WH_ORE_GUARD_STATE_KEY: &str = "wh_ore_anomaly_guards";

fn load_wh_ore_guard_states(
    snap: &eve_db::WorldStateSnapshot,
) -> std::collections::HashMap<String, WhOreAnomalyGuardState> {
    snap.quasar_state_blobs
        .get(WH_ORE_GUARD_STATE_KEY)
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default()
}

fn save_wh_ore_guard_states(
    snap: &mut eve_db::WorldStateSnapshot,
    states: &std::collections::HashMap<String, WhOreAnomalyGuardState>,
) {
    if let Ok(json) = serde_json::to_string(states) {
        snap.quasar_state_blobs.insert(WH_ORE_GUARD_STATE_KEY.into(), json);
    }
}

pub fn record_initial_wormhole_guard_wave(
    snap: &mut eve_db::WorldStateSnapshot,
    anomaly_id: &str,
    centre: [f64; 3],
    guards: &[(eve_sde::TypeId, u32)],
    out: &mut Vec<(i64, eve_sde::TypeId, glam::DVec3)>,
) {
    let start_len = out.len();
    build_wormhole_guard_wave(&mut snap.next_entity_id, centre, guards, out);
    let mut states = load_wh_ore_guard_states(snap);
    let surviving_guards = out[start_len..]
        .iter()
        .map(|&(gid, tid, pos)| (gid, tid, pos.to_array()))
        .collect();
    states.insert(
        anomaly_id.to_string(),
        WhOreAnomalyGuardState {
            guards_spawned: true,
            surviving_guards,
        },
    );
    save_wh_ore_guard_states(snap, &states);
}

pub fn on_wormhole_ore_guard_destroyed_db(db: &eve_db::WorldRepository, npc_ball_id: i64) {
    let id_needle = npc_ball_id.to_string();
    let might_match = db.with_snapshot(|snap| {
        snap.quasar_state_blobs
            .get(WH_ORE_GUARD_STATE_KEY)
            .is_some_and(|raw| raw.contains(&id_needle))
    });
    if !might_match {
        return;
    }
    db.with_mut_snapshot(|snap| {
        let mut states = load_wh_ore_guard_states(snap);
        let mut changed = false;
        for st in states.values_mut() {
            let before = st.surviving_guards.len();
            st.surviving_guards.retain(|&(gid, _, _)| gid != npc_ball_id);
            changed |= st.surviving_guards.len() != before;
        }
        if changed {
            save_wh_ore_guard_states(snap, &states);
        }
    });
}

fn collect_wh_ore_anoms_matching_sde(
    db: &eve_db::WorldRepository,
    sys_id: u32,
) -> Vec<(String, [f64; 3], &'static WormholeOreSiteDef)> {
    db.with_snapshot(|snap| {
        snap.cosmic_anomalies
            .get(&sys_id)
            .map(|list| {
                list.iter()
                    .filter(|a| a.anomaly_type == "OreAnomaly" && !a.cleared)
                    .filter_map(|a| {
                        WORMHOLE_ORE_SITES
                            .iter()
                            .find(|def| def.dungeon_name == a.name)
                            .map(|def| (a.anomaly_id.clone(), a.position, def))
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

fn collect_unhydrated_wh_ore_anoms(
    db: &eve_db::WorldRepository,
    systems: &crate::system_actor::SystemRegistry,
    sys_id: u32,
) -> Vec<(String, [f64; 3], &'static WormholeOreSiteDef)> {
    collect_wh_ore_anoms_matching_sde(db, sys_id)
        .into_iter()
        .filter(|(aid, _, _)| systems.claim_wh_ore_anomaly_hydration(sys_id, aid))
        .collect()
}

fn append_missing_surviving_guards(
    st: &WhOreAnomalyGuardState,
    existing_ids: &std::collections::HashSet<i64>,
    out: &mut Vec<(i64, eve_sde::TypeId, glam::DVec3)>,
) {
    for &(gid, tid, pos) in &st.surviving_guards {
        if !existing_ids.contains(&gid) {
            out.push((gid, tid, glam::DVec3::from_array(pos)));
        }
    }
}

fn plan_wh_ore_guard_hydration_waves(
    db: &eve_db::WorldRepository,
    unhydrated: Vec<(String, [f64; 3], &'static WormholeOreSiteDef)>,
    existing_balls: &[eve_destiny::Ball],
) -> Vec<(i64, eve_sde::TypeId, glam::DVec3)> {
    let existing_ids: std::collections::HashSet<i64> = existing_balls.iter().map(|b| b.id).collect();
    let (all_spawned, pre_out) = db.with_snapshot(|snap| {
        let states = load_wh_ore_guard_states(snap);
        let mut out = Vec::new();
        for (aid, _, _) in &unhydrated {
            let Some(st) = states.get(aid).filter(|st| st.guards_spawned) else {
                return (false, Vec::new());
            };
            append_missing_surviving_guards(st, &existing_ids, &mut out);
        }
        (true, out)
    });
    if all_spawned {
        return pre_out;
    }
    db.with_mut_snapshot(|snap| {
        let mut states = load_wh_ore_guard_states(snap);
        let mut states_dirty = false;
        let mut out = Vec::new();
        for (aid, centre, def) in unhydrated {
            if let Some(st) = states.get(&aid).filter(|st| st.guards_spawned) {
                append_missing_surviving_guards(st, &existing_ids, &mut out);
                continue;
            }
            let c_vec = glam::DVec3::from_array(centre);
            let nearby: Vec<(i64, eve_sde::TypeId, [f64; 3])> = existing_balls
                .iter()
                .filter(|b| {
                    WORMHOLE_GUARD_TYPE_IDS.contains(&b.type_id)
                        && b.position.distance(c_vec) <= 15_000.0
                })
                .map(|b| (b.id, b.type_id, b.position.to_array()))
                .collect();
            if !nearby.is_empty() {
                states.insert(
                    aid,
                    WhOreAnomalyGuardState {
                        guards_spawned: true,
                        surviving_guards: nearby,
                    },
                );
                states_dirty = true;
                continue;
            }
            let start_len = out.len();
            build_wormhole_guard_wave(&mut snap.next_entity_id, centre, def.guards, &mut out);
            let surviving = out[start_len..]
                .iter()
                .map(|&(gid, tid, p)| (gid, tid, p.to_array()))
                .collect();
            states.insert(
                aid,
                WhOreAnomalyGuardState {
                    guards_spawned: true,
                    surviving_guards: surviving,
                },
            );
            states_dirty = true;
        }
        if states_dirty {
            save_wh_ore_guard_states(snap, &states);
        }
        out
    })
}

pub(crate) fn hydrate_wormhole_ore_guards_in_seed_ctx(
    target: &mut crate::services::pve_content_providers::ActivationBallSink<'_, '_>,
    sde: &eve_sde::SdeRegistry,
    db: &eve_db::WorldRepository,
) {
    if !target.db_read_safe() {
        return;
    }
    let sys_id = target.solar_system_id();
    let unhydrated: Vec<_> = collect_wh_ore_anoms_matching_sde(db, sys_id)
        .into_iter()
        .filter(|(aid, _, _)| target.claim_wh_ore_anomaly_hydration(aid))
        .collect();
    if unhydrated.is_empty() {
        return;
    }
    let existing = target.snapshot_balls();
    let waves = plan_wh_ore_guard_hydration_waves(db, unhydrated, &existing);
    for (gid, npc_tid, gpos) in waves {
        let (ball, cs, npc_meta) = build_wh_ore_guard_ball_and_meta(sde, npc_tid, gid, gpos);
        target.spawn_ball_with_meta(ball, cs, npc_meta);
    }
}

pub async fn hydrate_wormhole_ore_guards_if_needed(ctx: &ServerContext, sys_id: u32) {
    let Some(handle) = ctx.systems.get_handle(sys_id) else {
        return;
    };
    let unhydrated = collect_unhydrated_wh_ore_anoms(&ctx.db, &ctx.systems, sys_id);
    if unhydrated.is_empty() {
        return;
    }
    let existing = handle.list_balls().await.unwrap_or_default();
    let waves = plan_wh_ore_guard_hydration_waves(&ctx.db, unhydrated, &existing);
    spawn_wormhole_ore_guards(ctx, sys_id, waves).await;
}

pub async fn respawn_wormhole_ore_guards_if_missing(
    ctx: &ServerContext,
    sys_id: u32,
    _sites: &[([f64; 3], &'static crate::services::mining_sites::WormholeOreSiteDef)],
) {
    hydrate_wormhole_ore_guards_if_needed(ctx, sys_id).await;
}

pub async fn spawn_seeded_site_entities(
    ctx: &ServerContext,
    sys_id: u32,
    newly_spawned: Vec<(i64, u32, u64, f64, f64, glam::DVec3)>,
    guard_waves: Vec<(i64, u32, glam::DVec3)>,
) {
    if !newly_spawned.is_empty() {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            for (aid, tid, units, uvol, rad, pos) in newly_spawned {
                let (st, ball) = build_ice_belt_asteroid_ball_and_state(
                    aid, tid, units, uvol, rad, pos, 50_000.0,
                );
                let _ = handle.spawn_asteroid(st, ball).await;
            }
        }
    }
    if !guard_waves.is_empty() && ctx.systems.get_handle(sys_id).is_some() {
        let seeded_anom_ids: Vec<String> = ctx.db.with_snapshot(|snap| {
            let states = load_wh_ore_guard_states(snap);
            snap.cosmic_anomalies
                .get(&sys_id)
                .map(|list| {
                    list.iter()
                        .filter(|a| {
                            a.anomaly_type == "OreAnomaly"
                                && !a.cleared
                                && states.contains_key(&a.anomaly_id)
                        })
                        .map(|a| a.anomaly_id.clone())
                        .collect()
                })
                .unwrap_or_default()
        });
        for aid in seeded_anom_ids {
            let _ = ctx.systems.claim_wh_ore_anomaly_hydration(sys_id, &aid);
        }
        spawn_wormhole_ore_guards(ctx, sys_id, guard_waves).await;
    }
}

pub use eve_db::PhasedAsteroidFieldState;

#[cfg(test)]
#[path = "space_mining_harvest_tests.rs"]
mod space_mining_harvest_tests;
