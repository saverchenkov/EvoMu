//! `pve_abyssal_pylons` — Abyssal automated pylons (V24 SDE Suppressors & Multibody Tracking Pylons),
//! per-ship spherical 75 km room boundary enforcement, full capsule destruction, and fitted ship kinematics.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::pve_abyssal_hazards::{
    cloud_modifiers_for_type, is_spatial_hazard_cloud_type, resolve_character_home_station_and_system,
    spatial_cloud_radius_m, ABYSSAL_ROOM_BOUNDARY_RADIUS_M, AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID,
    AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID, AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID,
    MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID, MULTIBODY_TRACKING_PYLON_TYPE_ID,
};
use crate::services::pve_special_sites::read_abyssal_state;
use crate::system_actor::post_unlock::{
    execute_post_unlock_ops_for_standalone, PostCommitBallparkOp, PostUnlockCommitCallback,
    PostUnlockOps, PostUnlockSnapOp,
};
use eve_db::WorldStateSnapshot;
use eve_sde::{attr_ids, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::{HashMap, HashSet};

type CharacterId = i64;
type ItemId = i64;

/// Builds a space `Ball` for `ship_id` using fitted Dogma kinematics (`maxVelocity` `37`, `agility` `70`,
/// `mass` `4`, `radius` `162`) with V24 SDE hull fallbacks.
pub fn build_fitted_ship_space_ball(
    ctx: &ServerContext,
    char_id: CharacterId,
    ship_id: ItemId,
    ship_type_id: TypeId,
    position: DVec3,
) -> eve_destiny::Ball {
    let sde_type = ctx.sde.types.get(&ship_type_id);
    let fit_opt = ctx.get_or_rebuild_ship_fitting(char_id, ship_id).ok();
    let mut eff_attrs: HashMap<u16, f64> = [
        (
            attr_ids::MAX_VELOCITY,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(attr_ids::MAX_VELOCITY, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| {
                    sde_type
                        .and_then(|t| t.default_attributes.get(&attr_ids::MAX_VELOCITY).copied())
                        .filter(|&v| v > 0.0)
                })
                .unwrap_or(250.0),
        ),
        (
            attr_ids::AGILITY,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(attr_ids::AGILITY, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| {
                    sde_type
                        .and_then(|t| t.default_attributes.get(&attr_ids::AGILITY).copied())
                        .filter(|&v| v > 0.0)
                })
                .unwrap_or(0.5),
        ),
        (
            attr_ids::MASS,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(attr_ids::MASS, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| sde_type.map(|t| t.mass).filter(|&m| m > 0.0))
                .unwrap_or(1_000_000.0),
        ),
        (
            162,
            fit_opt
                .as_ref()
                .map(|f| f.ship.get_attribute(162, &ctx.sde))
                .filter(|&v| v > 0.0)
                .or_else(|| sde_type.map(|t| t.radius).filter(|&r| r > 0.0))
                .unwrap_or(50.0),
        ),
    ]
    .into_iter()
    .collect();
    crate::services::inventory_fitting::fitting_scanners_superweapons::apply_active_dbuffs_and_system_effects_to_ship_attrs(ctx, ship_id, &mut eff_attrs);
    let max_velocity = eff_attrs[&attr_ids::MAX_VELOCITY];
    let inertia = eff_attrs[&attr_ids::AGILITY];
    let mass = eff_attrs[&attr_ids::MASS];
    let radius = eff_attrs[&162];
    eve_destiny::Ball {
        id: ship_id,
        type_id: ship_type_id,
        position,
        velocity: DVec3::ZERO,
        max_velocity,
        inertia,
        mass,
        radius,
        speed_fraction: 0.0,
        mode: eve_destiny::MovementMode::Stop,
    }
}

/// Resolves V24 SDE `maxRange` (`attr 54`) for Deviant Automata Suppressors (`47437` = 15 km, `47438` = 40 km, `48254` = 40 km),
/// with auditor 25 km Medium fallback when requested or when SDE is omitted.
pub fn suppressor_radius_m(
    sde_opt: Option<&eve_sde::SdeRegistry>,
    suppressor_tid: TypeId,
    fallback_radius: f64,
) -> f64 {
    if fallback_radius > 0.0 && sde_opt.is_none() {
        return fallback_radius;
    }
    if let Some(r) = sde_opt
        .and_then(|s| s.types.get(&suppressor_tid))
        .and_then(|t| t.default_attributes.get(&54).copied())
        .filter(|&r| r > 0.0)
    {
        return r;
    }
    if fallback_radius > 0.0 {
        return fallback_radius;
    }
    match suppressor_tid {
        AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID => 15_000.0,
        AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID => 25_000.0,
        AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID => 40_000.0,
        _ => fallback_radius.max(15_000.0),
    }
}

/// Resolves V24 SDE pulse damage (`attr 114/116/117/118`) for Deviant Automata Suppressors,
/// with explosive-only warhead fallback when tower SDE attributes omit turret damage channels.
pub fn suppressor_pulse_damage(
    sde_opt: Option<&eve_sde::SdeRegistry>,
    suppressor_tid: TypeId,
) -> eve_destiny::DamageVector {
    if let Some(t) = sde_opt.and_then(|s| s.types.get(&suppressor_tid)) {
        let em = t.default_attributes.get(&114).copied().unwrap_or(0.0);
        let ex = t.default_attributes.get(&116).copied().unwrap_or(0.0);
        let ki = t.default_attributes.get(&117).copied().unwrap_or(0.0);
        let th = t.default_attributes.get(&118).copied().unwrap_or(0.0);
        if em + ex + ki + th > 0.0 {
            return eve_destiny::DamageVector {
                em,
                thermal: th,
                kinetic: ki,
                explosive: ex,
            };
        }
    }
    eve_destiny::DamageVector {
        em: 0.0,
        thermal: 0.0,
        kinetic: 0.0,
        explosive: 90.0,
    }
}

/// Samples a seeded/varied subset of spatial hazard clouds (`1..=2` of `3`) and automated pylons
/// (`1..=2` of `5`) per Abyssal room so rooms do not unconditionally spawn all 8 hazards.
pub fn sample_abyssal_room_hazards(
    ctx: &ServerContext,
    pocket_id: i64,
    room: u8,
) -> ([bool; 3], [bool; 5]) {
    let mut state = ctx
        .mechanic_rng
        .try_next_u64()
        .unwrap_or((pocket_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
        .wrapping_add((room as u64).wrapping_mul(0x517C_C1B7_2722_0A95));
    let draw = crate::rng::splitmix64_next(&mut state);
    let cloud_count = 1 + ((draw & 1) as usize);
    let c_start = ((draw >> 2) as usize) % 3;
    let c_step = 1 + (((draw >> 5) as usize) % 2);
    let mut clouds = [false; 3];
    for k in 0..cloud_count {
        clouds[(c_start + k * c_step) % 3] = true;
    }
    let pylon_count = 1 + (((draw >> 8) as usize) % 2);
    let p_start = ((draw >> 11) as usize) % 5;
    let p_step = 1 + (((draw >> 15) as usize) % 4);
    let mut pylons = [false; 5];
    for k in 0..pylon_count {
        pylons[(p_start + k * p_step) % 5] = true;
    }
    (clouds, pylons)
}

/// Resolves V24 SDE `maxRange` (`attr 54`) and `warfareBuff1Value` (`attr 2469`) tracking multiplier
/// (`47469` Short-Range = `15,000` m `1.8x`, `47470` Medium-Range = `40,000` m `1.6x`).
pub fn tracking_pylon_radius_and_mult(
    sde_opt: Option<&eve_sde::SdeRegistry>,
    pylon_tid: TypeId,
    fallback_radius: f64,
) -> (f64, f64) {
    let sde_t = sde_opt.and_then(|s| s.types.get(&pylon_tid));
    let radius = sde_t
        .and_then(|t| t.default_attributes.get(&54).copied())
        .filter(|&r| r > 0.0)
        .unwrap_or_else(|| match pylon_tid {
            MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID => 40_000.0,
            MULTIBODY_TRACKING_PYLON_TYPE_ID => 15_000.0,
            _ => fallback_radius.max(15_000.0),
        });
    let bonus_pct = sde_t
        .and_then(|t| t.default_attributes.get(&2469).copied())
        .filter(|&b| b > 0.0)
        .unwrap_or(if pylon_tid == MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID {
            60.0
        } else {
            80.0
        });
    (radius, 1.0 + bonus_pct / 100.0)
}

/// V24 SDE `typeList 46` (`AoE Point Defense Targets`) with stationary Sentry Drone (`attr 37 < 1.0`)
/// and Tessera cruiser (`48262..=48265`) exclusions (`BF-04`).
pub fn is_suppressor_target_type(t: &eve_sde::InvType) -> bool {
    let is_sentry = t.category_id == 18
        && (t.default_attributes.get(&37).is_some_and(|&v| v < 1.0) || t.type_id == 60_481);
    if is_sentry || matches!(t.type_id, 48_262..=48_265) {
        return false;
    }
    matches!(t.category_id, 8 | 18 | 87) || matches!(t.group_id, 1997 | 4037 | 297)
}

/// Player ships (`category 6`), Sentry Drones (`group 100`), and NPC combat ships/entities (`category 11`,
/// excluding clouds/pylons/traces/gates/caches) receive the Multibody Tracking Pylon aura (`BF-04`).
pub fn is_tracking_pylon_beneficiary(t: &eve_sde::InvType) -> bool {
    if t.category_id == 6 || t.group_id == 100 {
        return true;
    }
    t.category_id == 11
        && !matches!(t.group_id, 1971 | 1981 | 1991 | 4081)
        && !matches!(t.type_id, 47_685 | 47_686 | 47_951 | 49_661 | 49_662)
}

fn spawn_faction_corvette_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    cid: CharacterId,
    location_id: i64,
    race_id: u32,
) -> ItemId {
    let corvette_type_id = sde_opt
        .and_then(|sde| sde.race(race_id))
        .and_then(|r| r.corvette_type_id)
        .unwrap_or(match race_id {
            1 => 601,
            2 => 588,
            4 => 596,
            _ => 606,
        });

    snap.next_entity_id += 1;
    let corvette_id = snap.next_entity_id;
    snap.items.insert(
        corvette_id,
        eve_db::InventoryItemRecord {
            item_id: corvette_id,
            type_id: corvette_type_id,
            owner_id: cid,
            location_id,
            flag: eve_db::InventoryFlag::Hangar,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        },
    );
    corvette_id
}

/// Destroys a pilot's capsule (`670`), removes all plugged-in `InventoryFlag::Implant` items, clears
/// `active_implants`, spawns a `Corpse` (`type_id = 25`) in `death_sys`, records `KillmailRecord` +
/// `DetailedKillmail`, and re-homes the pilot into their race rookie corvette (`601 / 588 / 596 / 606`).
pub fn destroy_pod_and_respawn_faction_corvette_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    cid: CharacterId,
    death_sys: SolarSystemId,
    death_pos: [f64; 3],
    now_unix: u64,
) -> (i64, SolarSystemId, ItemId, ItemId, i64) {
    let mut imp_tids = snap.active_implants.remove(&cid).unwrap_or_default();
    let imp_items: Vec<(ItemId, TypeId)> = snap
        .items
        .values()
        .filter(|i| i.location_id == cid && i.flag == eve_db::InventoryFlag::Implant)
        .map(|i| (i.item_id, i.type_id))
        .collect();
    for (iid, tid) in imp_items {
        snap.items.remove(&iid);
        if !imp_tids.contains(&tid) {
            imp_tids.push(tid);
        }
    }
    let mut items_isk = 0.0;
    let mut destroyed_entries = Vec::new();
    for imp_tid in imp_tids {
        items_isk += sde_opt
            .and_then(|sde| sde.types.get(&imp_tid))
            .map(|t| t.base_price)
            .filter(|&p| p > 0.0)
            .unwrap_or(1_000.0);
        destroyed_entries.push(eve_db::KillmailItemEntry {
            type_id: imp_tid,
            flag: eve_db::InventoryFlag::Implant as u16,
            qty_dropped: 0,
            qty_destroyed: 1,
            singleton: true,
        });
    }

    snap.next_entity_id += 1;
    let corpse_id = snap.next_entity_id;
    snap.items.insert(
        corpse_id,
        eve_db::InventoryItemRecord {
            item_id: corpse_id,
            type_id: 25,
            owner_id: cid,
            location_id: death_sys as i64,
            flag: eve_db::InventoryFlag::None,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        },
    );
    snap.item_positions.insert(corpse_id, death_pos);

    let (home_station_id, home_sys_id, const_id, reg_id) = match sde_opt {
        Some(sde) => resolve_character_home_station_and_system(snap, sde, cid),
        None => snap
            .characters
            .get(&cid)
            .map(|c| {
                let st_id = if c.home_station_id > 0 {
                    c.home_station_id
                } else {
                    snap.corporations
                        .get(&c.corporation_id)
                        .and_then(|corp| corp.hq_station_id)
                        .or(c.station_id)
                        .unwrap_or(0)
                };
                let sys_id = snap
                    .sp6_lifecycle
                    .abyssal_sessions
                    .get(&cid)
                    .map(|s| s.origin_system_id)
                    .filter(|&s| s > 0)
                    .unwrap_or(c.solar_system_id);
                (st_id, sys_id, c.constellation_id, c.region_id)
            })
            .unwrap_or((0, 0, 0, 0)),
    };
    let race_id = snap.characters.get(&cid).map(|c| c.race_id).unwrap_or(8);
    let corvette_id = spawn_faction_corvette_in_snap(snap, sde_opt, cid, home_station_id, race_id);
    let _ = (home_sys_id, const_id, reg_id);
    if let Some(sde) = sde_opt {
        let _ = crate::router::apply_character_transition_in_snap(
            snap,
            sde,
            cid,
            crate::router::TransitionLocation::Station {
                solar_system_id: None,
                station_id: home_station_id,
            },
            Some(corvette_id),
            false,
            false,
        );
    } else if let Some(ch) = snap.characters.get_mut(&cid) {
        ch.active_ship_id = corvette_id;
        ch.station_id = Some(home_station_id);
        ch.structure_id = None;
        ch.solar_system_id = home_sys_id;
        ch.constellation_id = const_id;
        ch.region_id = reg_id;
        ch.version += 1;
        ch.system_epoch += 1;
    }
    let (vic_corp, vic_all) = snap
        .characters
        .get(&cid)
        .map(|ch| (ch.corporation_id, ch.alliance_id))
        .unwrap_or((1_000_009, None));

    snap.next_entity_id += 1;
    let pod_kid = snap.next_entity_id;
    let pod_total_isk = 1_000.0 + items_isk;
    snap.record_killmail(
        eve_db::KillmailRecord {
            kill_id: pod_kid,
            victim_character_id: cid,
            attacker_character_id: 0,
            attacker_corp_id: 1_000_298,
            solar_system_id: death_sys,
            ship_type_id: 670,
            total_value_isk: pod_total_isk,
            ..Default::default()
        },
        now_unix,
    );
    let km_hash = crate::services::combat_crimewatch::compute_killmail_esi_hash(cid, 0, 670, now_unix);
    snap.combat_crimewatch_state.detailed_killmails.insert(
        pod_kid,
        eve_db::DetailedKillmail {
            kill_id: pod_kid,
            kill_time_unix: now_unix,
            solar_system_id: death_sys,
            victim_character_id: cid,
            victim_corporation_id: vic_corp,
            victim_alliance_id: vic_all,
            victim_ship_type_id: 670,
            victim_damage_taken: 100.0,
            victim_position: death_pos,
            attackers: vec![eve_db::KillmailAttackerEntry {
                character_id: 0,
                corporation_id: 1_000_298,
                alliance_id: None,
                ship_type_id: 0,
                weapon_type_id: 0,
                damage_done: 100.0,
                final_blow: true,
                security_status: 0.0,
            }],
            dropped_items: Vec::new(),
            destroyed_items: destroyed_entries,
            total_value_isk: pod_total_isk,
            killmail_hash: km_hash,
        },
    );
    (home_station_id, home_sys_id, corvette_id, corpse_id, pod_kid)
}

/// Pulses automated pylons in `sys_id`, applying V24 SDE Automata Suppressor AoE damage and Multibody Tracking Pylon aura.
pub async fn pulse_abyssal_automated_pylons(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> (usize, usize) {
    let pocket_by_ship: HashMap<i64, i64> = read_abyssal_state(ctx, |st| {
        let mut map = HashMap::new();
        for p in st.pockets.values().filter(|p| !p.completed && !p.collapsed_destroyed) {
            map.insert(p.ship_id, p.pocket_id);
            for &sid in &p.fleet_ship_ids {
                map.insert(sid, p.pocket_id);
            }
            for r in &p.rooms {
                for &nid in &r.npc_ball_ids {
                    map.insert(nid, p.pocket_id);
                }
            }
        }
        map
    });
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return (0, 0);
    };
    let balls = sys_handle.list_balls().await.unwrap_or_default();
    let mut suppressors: Vec<(Option<i64>, DVec3, f64, eve_destiny::DamageVector)> = Vec::new();
    let mut tracking_pylons: Vec<(Option<i64>, DVec3, f64, f64)> = Vec::new();
    for b in &balls {
        let is_alive = sys_handle
            .get_combat_state(b.id)
            .await
            .ok()
            .flatten()
            .map(|cs| cs.structure_hp > 0.0)
            .unwrap_or(true);
        if !is_alive {
            continue;
        }
        let py_pocket = (b.id >= 1_899_000_000).then_some((b.id - 1_899_000_000) / 100);
        if matches!(
            b.type_id,
            AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID | AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID | AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID
        ) {
            let s_range = suppressor_radius_m(Some(&ctx.sde), b.type_id, b.radius);
            let s_dmg = suppressor_pulse_damage(Some(&ctx.sde), b.type_id);
            suppressors.push((py_pocket, b.position, s_range, s_dmg));
        } else if matches!(
            b.type_id,
            MULTIBODY_TRACKING_PYLON_TYPE_ID | MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID
        ) {
            let (p_range, p_mult) = tracking_pylon_radius_and_mult(Some(&ctx.sde), b.type_id, b.radius);
            tracking_pylons.push((py_pocket, b.position, p_range, p_mult));
        }
    }

    let mut damaged_count = 0usize;
    let mut tracking_buffed_count = 0usize;
    let mut killed_targets = Vec::new();
    for b in &balls {
        let Some(t) = ctx.sde.types.get(&b.type_id) else { continue };
        let b_pocket = pocket_by_ship
            .get(&b.id)
            .copied()
            .or_else(|| (60_000_000..100_000_000).contains(&b.id).then_some(b.id / 100));
        if is_suppressor_target_type(t) {
            for &(spocket, spos, srange, sdmg) in &suppressors {
                if (spocket.is_none() || b_pocket.is_none() || spocket == b_pocket) && b.position.distance(spos) <= srange {
                    if let Ok(Some((_, destroyed, _))) = sys_handle.apply_damage(b.id, sdmg).await {
                        if destroyed {
                            killed_targets.push(b.id);
                        }
                    }
                    damaged_count += 1;
                    if killed_targets.last() == Some(&b.id) {
                        break;
                    }
                }
            }
        }

        if is_tracking_pylon_beneficiary(t) && !killed_targets.contains(&b.id) {
            let mut desired_mult = 1.0_f64;
            for &(ppocket, ppos, prange, pmult) in &tracking_pylons {
                if (ppocket.is_none() || b_pocket.is_none() || ppocket == b_pocket)
                    && b.position.distance(ppos) <= prange
                    && pmult > desired_mult
                {
                    desired_mult = pmult;
                }
            }
            if let Ok(Some(mut cs)) = sys_handle.get_combat_state(b.id).await {
                if (cs.tracking_speed_multiplier - desired_mult).abs() > 1e-6 {
                    cs.tracking_speed_multiplier = desired_mult;
                    let _ = sys_handle.set_combat_state(b.id, cs).await;
                }
            }
            if desired_mult > 1.0 {
                tracking_buffed_count += 1;
            }
        }
    }
    if !killed_targets.is_empty() {
        crate::services::combat_crimewatch::remove_extended_npcs(ctx, sys_id, &killed_targets);
        let drone_kill_ids = killed_targets.clone();
        let _ = sys_handle
            .mutate_active_drones(move |drones, _, _| {
                let mut dirty = false;
                for kid in drone_kill_ids {
                    if drones.remove(&kid).is_some() && kid > 0 {
                        dirty = true;
                    }
                }
                (dirty, ())
            })
            .await;
        for kid in killed_targets {
            let _ = crate::services::pve_special_sites_abyssal::on_abyssal_room_npc_destroyed_core(
                &ctx.systems,
                &ctx.db,
                sys_id,
                kid,
            )
            .await;
        }
    }
    (damaged_count, tracking_buffed_count)
}

/// Removes active scanner probes that have strayed beyond their owner's 75 km Abyssal room boundary.
pub fn prune_out_of_bounds_abyssal_probes(ctx: &ServerContext, sys_id: SolarSystemId) {
    if !(32_000_001..=32_999_999).contains(&sys_id) {
        return;
    }
    let room_centers: HashMap<CharacterId, DVec3> = read_abyssal_state(ctx, |st| {
        st.pockets
            .values()
            .filter(|p| !p.completed && !p.collapsed_destroyed)
            .map(|p| {
                let z = (p.current_room.saturating_sub(1) as f64) * 50_000.0;
                (p.character_id, DVec3::from_array(p.grid_offset) + DVec3::new(0.0, 0.0, z))
            })
            .collect()
    });
    let removed_probes: Vec<i64> = ctx.systems.mutate_scanner_probes_for_system_sync(sys_id, move |probes| {
        let mut removed = Vec::new();
        probes.retain(|&pid, pr| {
            if pid <= 0 || pr.solar_system_id != sys_id {
                return true;
            }
            let center = room_centers.get(&pr.owner_char_id).copied().unwrap_or(DVec3::ZERO);
            let outside = DVec3::from_array(pr.position).distance(center) > ABYSSAL_ROOM_BOUNDARY_RADIUS_M;
            if outside {
                removed.push(pid);
            }
            !outside
        });
        removed
    });
    if !removed_probes.is_empty() {
        crate::services::space_probe_scanning::sync_scanner_probes_to_db(ctx);
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            for pid in removed_probes {
                handle.try_remove_ball(pid);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum AbyssalPylonsDbOp {
    ProbeDestroyed {
        ball_id: i64,
    },
    PodBoundaryDestroyed {
        solar_system_id: SolarSystemId,
        ball_id: i64,
        b_pos: [f64; 3],
        owner_hint: i64,
        now_unix: u64,
    },
    ShipBoundaryDestroyedNonDeferred {
        solar_system_id: SolarSystemId,
        ball_id: i64,
        b_type: TypeId,
        b_pos: [f64; 3],
        owner_hint: i64,
        t_count: u32,
        now_unix: u64,
    },
    SyncBoundaryTicks {
        upserts: Vec<(i64, u32)>,
        removes: Vec<i64>,
    },
    SyncActiveClouds {
        upserts: Vec<(i64, TypeId)>,
        removes: Vec<i64>,
    },
}

pub(crate) fn apply_abyssal_pylons_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    op: &AbyssalPylonsDbOp,
) -> Vec<PostCommitBallparkOp> {
    let mut effects = Vec::new();
    match op {
        AbyssalPylonsDbOp::ProbeDestroyed { ball_id } => {
            snap.items.remove(ball_id);
            snap.item_positions.remove(ball_id);
        }
        AbyssalPylonsDbOp::PodBoundaryDestroyed {
            solar_system_id,
            ball_id,
            b_pos,
            owner_hint,
            now_unix,
        } => {
            let mut spawned_corpse: Option<(ItemId, CharacterId)> = None;
            let mut final_cleanup: Option<(SolarSystemId, Vec<i64>, Vec<i64>)> = None;
            let cid = snap
                .items
                .get(ball_id)
                .map(|i| i.owner_id)
                .filter(|&o| o > 0)
                .or_else(|| {
                    snap.characters
                        .values()
                        .find(|c| c.active_ship_id == *ball_id)
                        .map(|c| c.character_id)
                })
                .unwrap_or(*owner_hint);
            crate::sp6_lifecycle::clear_ship_combat_damage_in_snap(snap, *ball_id);
            snap.items.remove(ball_id);
            snap.item_positions.remove(ball_id);
            if cid > 0 {
                snap.sp6_lifecycle.abyssal_sessions.remove(&cid);
                let mut caches_to_purge: Vec<i64> = Vec::new();
                let p_info = snap.abyssal_state.pockets.get_mut(&cid).map(|p| {
                    p.collapsed_destroyed = true;
                    p.completed = true;
                    let npcs: Vec<i64> = p
                        .rooms
                        .iter()
                        .flat_map(|r| r.npc_ball_ids.iter().copied())
                        .collect();
                    (p.pocket_id, p.origin_solar_system_id, p.trace_ball_id, npcs)
                });
                if let Some((pid, origin_sys, bound_tid, npcs)) = p_info {
                    let any_other_alive = snap.abyssal_state.pockets.values().any(|other| {
                        other.pocket_id == pid && !other.completed && !other.collapsed_destroyed
                    });
                    if !any_other_alive {
                        let mut trace_ids = Vec::new();
                        if bound_tid > 0 {
                            trace_ids.push(bound_tid);
                        }
                        snap.abyssal_state.traces.retain(|&tid, t| {
                            if t.pocket_id == Some(pid) || (bound_tid > 0 && tid == bound_tid) {
                                if !trace_ids.contains(&tid) {
                                    trace_ids.push(tid);
                                }
                                false
                            } else {
                                true
                            }
                        });
                        let mut room_balls = npcs;
                        for r in 1..=3_i64 {
                            let mid = 1_895_000_000 + pid * 10 + r;
                            let cid_b = 1_896_000_000 + pid * 10 + r;
                            let sid_b = cid_b + 500_000;
                            room_balls.extend([mid, cid_b, sid_b]);
                            caches_to_purge.extend([cid_b, sid_b]);
                            for c in 1..=3_i64 {
                                room_balls.push(1_898_000_000 + pid * 100 + r * 10 + c);
                            }
                            for py in 1..=5_i64 {
                                room_balls.push(1_899_000_000 + pid * 100 + r * 10 + py);
                            }
                        }
                        final_cleanup = Some((origin_sys, trace_ids, room_balls));
                    }
                }
                if !caches_to_purge.is_empty() {
                    for &c_id in &caches_to_purge {
                        snap.items.remove(&c_id);
                        snap.item_positions.remove(&c_id);
                    }
                    snap.items
                        .retain(|_, it| !caches_to_purge.contains(&it.location_id));
                }
                let (_, _, _, corpse_id, _) = destroy_pod_and_respawn_faction_corvette_in_snap(
                    snap,
                    sde_opt,
                    cid,
                    *solar_system_id,
                    *b_pos,
                    *now_unix,
                );
                spawned_corpse = Some((corpse_id, cid));
            }
            if let Some((origin_sys, trace_ids, room_balls)) = final_cleanup {
                for rbid in room_balls {
                    effects.push(PostCommitBallparkOp::RemoveBall { ball_id: rbid });
                }
                if origin_sys != *solar_system_id && !trace_ids.is_empty() {
                    effects.push(PostCommitBallparkOp::RemoveCrossSystemTraceBalls {
                        origin_sys,
                        trace_ids,
                    });
                }
            }
            if let Some((corpse_id, cid)) = spawned_corpse {
                let (c_grp, c_cat, c_name) = sde_opt
                    .and_then(|sde| sde.types.get(&25))
                    .map(|t| {
                        (
                            t.group_id,
                            t.category_id,
                            (!t.name.is_empty()).then(|| t.name.clone()),
                        )
                    })
                    .unwrap_or((14, 2, None));
                effects.push(PostCommitBallparkOp::AddBallWithCombatAndMeta {
                    ball: eve_destiny::Ball {
                        id: corpse_id,
                        type_id: 25,
                        position: DVec3::from_array(*b_pos),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 80.0,
                        radius: 2.0,
                        speed_fraction: 0.0,
                        mode: eve_destiny::MovementMode::Stop,
                    },
                    combat_state: None,
                    slim_meta: eve_destiny::SlimItemMeta {
                        group_id: c_grp,
                        category_id: c_cat,
                        owner_id: cid,
                        char_id: None,
                        corp_id: -1,
                        alliance_id: -1,
                        security_status: 0.0,
                        is_cloaked: false,
                        name: c_name,
                        ..Default::default()
                    },
                });
            }
        }
        AbyssalPylonsDbOp::ShipBoundaryDestroyedNonDeferred {
            solar_system_id,
            ball_id,
            b_type,
            b_pos,
            owner_hint,
            t_count,
            now_unix,
        } => {
            let cid = snap
                .items
                .get(ball_id)
                .map(|i| i.owner_id)
                .filter(|&o| o > 0)
                .or_else(|| {
                    snap.characters
                        .values()
                        .find(|c| c.active_ship_id == *ball_id)
                        .map(|c| c.character_id)
                })
                .unwrap_or(*owner_hint);
            let base_price = sde_opt
                .and_then(|sde| sde.types.get(b_type))
                .map(|t| t.base_price)
                .unwrap_or(250_000.0);
            snap.items.remove(ball_id);
            snap.item_positions.remove(ball_id);
            snap.module_online_states.remove(ball_id);
            snap.sp6_lifecycle.ship_combat_hp.remove(ball_id);
            snap.items.retain(|_, it| it.location_id != *ball_id);
            snap.next_entity_id += 1;
            let cap_id = snap.next_entity_id;
            snap.items.insert(
                cap_id,
                eve_db::InventoryItemRecord {
                    item_id: cap_id,
                    type_id: 670,
                    owner_id: cid,
                    location_id: *solar_system_id as i64,
                    flag: eve_db::InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    ..Default::default()
                },
            );
            snap.item_positions.insert(cap_id, *b_pos);
            if cid > 0 {
                if let Some(sde) = sde_opt {
                    let _ = crate::router::apply_character_transition_in_snap(
                        snap,
                        sde,
                        cid,
                        crate::router::TransitionLocation::KeepCurrent,
                        Some(cap_id),
                        false,
                        false,
                    );
                } else if let Some(ch) = snap.characters.get_mut(&cid) {
                    ch.active_ship_id = cap_id;
                    ch.version += 1;
                    ch.system_epoch += 1;
                }
                let room_opt = snap
                    .abyssal_state
                    .pockets
                    .get(&cid)
                    .map(|p| (p.pocket_id, p.current_room));
                if let Some(p) = snap.abyssal_state.pockets.get_mut(&cid) {
                    p.ship_id = cap_id;
                    if !p.fleet_ship_ids.contains(&cap_id) {
                        p.fleet_ship_ids.push(cap_id);
                    }
                }
                if let Some((pid, rnum)) = room_opt {
                    for other in snap
                        .abyssal_state
                        .pockets
                        .values_mut()
                        .filter(|o| o.pocket_id == pid)
                    {
                        other.ship_room.remove(ball_id);
                        other.ship_room.insert(cap_id, rnum);
                    }
                }
                snap.next_entity_id += 1;
                let kid = snap.next_entity_id;
                snap.record_killmail(
                    eve_db::KillmailRecord {
                        kill_id: kid,
                        victim_character_id: cid,
                        attacker_character_id: 0,
                        attacker_corp_id: 1_000_298,
                        solar_system_id: *solar_system_id,
                        ship_type_id: *b_type,
                        total_value_isk: base_price,
                        ..Default::default()
                    },
                    *now_unix,
                );
            }
            snap.abyssal_state.boundary_ticks.insert(cap_id, *t_count);
            let cap_name = sde_opt
                .and_then(|sde| sde.types.get(&670))
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty());
            effects.push(PostCommitBallparkOp::AddBallWithCombatAndMeta {
                ball: eve_destiny::Ball {
                    id: cap_id,
                    type_id: 670,
                    position: DVec3::from_array(*b_pos),
                    velocity: DVec3::ZERO,
                    max_velocity: 200.0,
                    inertia: 0.2,
                    mass: 1_000.0,
                    radius: 15.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                combat_state: Some(eve_destiny::CombatState {
                    shield_hp: 0.0,
                    max_shield_hp: 0.0,
                    armor_hp: 0.0,
                    max_armor_hp: 0.0,
                    structure_hp: 100.0,
                    max_structure_hp: 100.0,
                    ..Default::default()
                }),
                slim_meta: eve_destiny::SlimItemMeta {
                    group_id: 29,
                    category_id: 6,
                    owner_id: cid,
                    char_id: (cid > 0).then_some(cid),
                    corp_id: -1,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    name: cap_name,
                    ..Default::default()
                },
            });
        }
        AbyssalPylonsDbOp::SyncBoundaryTicks { upserts, removes } => {
            for &bid in removes {
                snap.abyssal_state.boundary_ticks.remove(&bid);
            }
            for &(bid, val) in upserts {
                snap.abyssal_state.boundary_ticks.insert(bid, val);
            }
        }
        AbyssalPylonsDbOp::SyncActiveClouds { upserts, removes } => {
            for &bid in removes {
                snap.abyssal_state.active_clouds.remove(&bid);
            }
            for &(bid, tid) in upserts {
                snap.abyssal_state.active_clouds.insert(bid, tid);
            }
        }
    }
    effects
}

impl PostUnlockSnapOp for AbyssalPylonsDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        sde_opt: Option<&eve_sde::SdeRegistry>,
        post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        post_commit_bp_ops.extend(apply_abyssal_pylons_in_snap(snap, sde_opt, self));
    }
}

/// Real-time 1 Hz tick evaluation of Abyssal hazard clouds, automated pylons, force-decloak, and per-ship 75 km boundary damage.
/// Returns any ball IDs destroyed by Deviant Automata Suppressors (or Abyssal boundaries when stepped) during this tick.
/// Standalone/test wrapper that executes collected post-unlock ops immediately (`assert_no_actor_locks_before_db_tx`).
pub fn step_abyssal_hazards_and_pylons_in_ballpark(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
) -> Vec<i64> {
    let mut ops = PostUnlockOps::default();
    let res = step_abyssal_hazards_and_pylons_in_ballpark_with_options(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        false,
        None,
        None,
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        sde_opt,
        ops,
        Some(ballpark),
        None,
    );
    res
}

#[cfg(test)]
pub(crate) fn step_abyssal_hazards_and_pylons_in_ballpark_for_tick(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
) -> Vec<i64> {
    let mut ops = PostUnlockOps::default();
    let res = step_abyssal_hazards_and_pylons_in_ballpark_for_tick_collecting(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        None,
        None,
        &mut ops,
    );
    execute_post_unlock_ops_for_standalone(
        db_opt.map(|d| &**d),
        db_opt,
        sde_opt,
        ops,
        Some(ballpark),
        None,
    );
    res
}

pub(crate) fn step_abyssal_hazards_and_pylons_in_ballpark_for_tick_collecting(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
    boundary_ticks_shadow: Option<(&mut HashMap<i64, (Option<u32>, u64)>, u64)>,
    active_clouds_shadow: Option<(&mut HashMap<i64, (Option<TypeId>, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) -> Vec<i64> {
    step_abyssal_hazards_and_pylons_in_ballpark_with_options(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        true,
        boundary_ticks_shadow,
        active_clouds_shadow,
        post_unlock,
    )
}

fn overlay_tombstone_shadow<V: Copy>(
    map: &mut HashMap<i64, V>,
    shadow: Option<&HashMap<i64, (Option<V>, u64)>>,
) {
    if let Some(sh) = shadow {
        for (&k, &(val_opt, _)) in sh {
            match val_opt {
                Some(v) => { map.insert(k, v); }
                None => { map.remove(&k); }
            }
        }
    }
}

fn diff_and_update_tombstone_shadow<V: Copy + PartialEq>(
    prev: &HashMap<i64, V>,
    curr: &HashMap<i64, V>,
    mut shadow: Option<(&mut HashMap<i64, (Option<V>, u64)>, u64)>,
) -> (Vec<(i64, V)>, Vec<i64>) {
    let upserts: Vec<(i64, V)> = curr
        .iter()
        .filter_map(|(&k, &v)| (prev.get(&k) != Some(&v)).then_some((k, v)))
        .collect();
    let removes: Vec<i64> = prev
        .keys()
        .copied()
        .filter(|k| !curr.contains_key(k))
        .collect();
    if let Some((sh, seq)) = shadow.as_mut() {
        for &(k, v) in &upserts {
            sh.insert(k, (Some(v), *seq));
        }
        for &k in &removes {
            sh.insert(k, (None, *seq));
        }
    }
    (upserts, removes)
}

#[allow(clippy::too_many_arguments)]
fn step_abyssal_hazards_and_pylons_in_ballpark_with_options(
    ballpark: &mut eve_destiny::Ballpark,
    sde_opt: Option<&eve_sde::SdeRegistry>,
    db_opt: Option<&std::sync::Arc<eve_db::WorldRepository>>,
    solar_system_id: eve_sde::SolarSystemId,
    defer_ship_death_to_step_hook: bool,
    boundary_ticks_shadow: Option<(&mut HashMap<i64, (Option<u32>, u64)>, u64)>,
    active_clouds_shadow: Option<(&mut HashMap<i64, (Option<TypeId>, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) -> Vec<i64> {
    let mut suppressor_destroyed = Vec::new();
    if !(32_000_001..=32_999_999).contains(&solar_system_id)
        || solar_system_id == crate::services::abyssal_void_mgr::VOID_SPACE_SYSTEM_ID
    {
        return suppressor_destroyed;
    }
    let mut pocket_by_ship: HashMap<i64, i64> = HashMap::new();
    let mut room_center_by_ship: HashMap<i64, DVec3> = HashMap::new();
    let mut room_center_by_char: HashMap<i64, DVec3> = HashMap::new();
    let mut pocket_npc_ids: HashSet<i64> = HashSet::new();
    let mut arena_ships: HashSet<i64> = HashSet::new();
    let mut active_clouds: HashMap<i64, TypeId> = HashMap::new();
    let mut boundary_ticks: HashMap<i64, u32> = HashMap::new();
    if let Some(db) = db_opt {
        db.with_snapshot(|snap| {
            for vs in snap.abyssal_state.void_space_sessions.values() {
                arena_ships.insert(vs.ship_id);
                if let Some(ch) = snap.characters.get(&vs.char_id) {
                    arena_ships.insert(ch.active_ship_id);
                }
            }
            let active_pockets: Vec<_> = snap
                .abyssal_state
                .pockets
                .values()
                .filter(|p| !p.completed && !p.collapsed_destroyed)
                .collect();
            // First pass: bind each active pilot's own ship & character to their authoritative `current_room`
            for p in &active_pockets {
                let z = (p.current_room.saturating_sub(1) as f64) * 50_000.0;
                let center = DVec3::from_array(p.grid_offset) + DVec3::new(0.0, 0.0, z);
                pocket_by_ship.insert(p.ship_id, p.pocket_id);
                room_center_by_ship.insert(p.ship_id, center);
                room_center_by_char.insert(p.character_id, center);
            }
            // Second pass: fill fallback fleet ships via per-ship `ship_room` without overwriting any pilot's own room
            for p in &active_pockets {
                for &sid in &p.fleet_ship_ids {
                    pocket_by_ship.entry(sid).or_insert(p.pocket_id);
                    room_center_by_ship.entry(sid).or_insert_with(|| {
                        let sr = p.ship_room.get(&sid).copied().unwrap_or(p.current_room);
                        let z = (sr.saturating_sub(1) as f64) * 50_000.0;
                        DVec3::from_array(p.grid_offset) + DVec3::new(0.0, 0.0, z)
                    });
                }
                for r in &p.rooms {
                    for &nid in &r.npc_ball_ids {
                        pocket_npc_ids.insert(nid);
                        pocket_by_ship.entry(nid).or_insert(p.pocket_id);
                    }
                }
            }
            let pvp_store = crate::services::pvp_filament_mgr::load_pvp_store(snap);
            let mut arena_chars: HashSet<i64> = HashSet::new();
            for m in pvp_store.active_matches.values() {
                if m.arena_solar_system_id == solar_system_id {
                    for team in crate::services::pvp_filament_arena::effective_match_teams(&pvp_store, m) {
                        for cid in team {
                            if !m.exited_pilots.contains(&cid) {
                                arena_chars.insert(cid);
                                if let Some(ch) = snap.characters.get(&cid) {
                                    if ch.solar_system_id == m.arena_solar_system_id
                                        && ch.active_ship_id > 0
                                    {
                                        arena_ships.insert(ch.active_ship_id);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !arena_chars.is_empty() {
                for it in snap.items.values() {
                    if it.location_id == solar_system_id as i64 && arena_chars.contains(&it.owner_id) {
                        arena_ships.insert(it.item_id);
                    }
                }
            }
            let belongs_to_other_abyssal_or_arena_space = |bid: i64| -> bool {
                let raw_id = bid.abs();
                if ballpark.balls.contains_key(&raw_id) {
                    return false;
                }
                if let Some(it) = snap.items.get(&raw_id) {
                    if (32_000_001_i64..=32_999_999_i64).contains(&it.location_id)
                        && it.location_id != i64::from(solar_system_id)
                    {
                        return true;
                    }
                }
                if snap.characters.values().any(|ch| {
                    ch.active_ship_id == raw_id
                        && ch.station_id.is_none()
                        && ch.structure_id.is_none()
                        && (32_000_001..=32_999_999).contains(&ch.solar_system_id)
                        && ch.solar_system_id != solar_system_id
                }) {
                    return true;
                }
                if snap.abyssal_state.void_space_sessions.values().any(|vs| vs.ship_id == raw_id) {
                    return true;
                }
                snap.abyssal_state.pockets.values().any(|p| {
                    !p.completed
                        && !p.collapsed_destroyed
                        && p.abyssal_solar_system_id != solar_system_id
                        && (p.ship_id == raw_id
                            || p.fleet_ship_ids.contains(&raw_id)
                            || p.ship_room.contains_key(&raw_id)
                            || p.rooms.iter().any(|r| r.npc_ball_ids.contains(&raw_id)))
                })
            };
            active_clouds = snap
                .abyssal_state
                .active_clouds
                .iter()
                .filter(|&(&bid, _)| !belongs_to_other_abyssal_or_arena_space(bid))
                .map(|(&bid, &tid)| (bid, tid))
                .collect();
            boundary_ticks = snap
                .abyssal_state
                .boundary_ticks
                .iter()
                .filter(|&(&bid, _)| !belongs_to_other_abyssal_or_arena_space(bid))
                .map(|(&bid, &cnt)| (bid, cnt))
                .collect();
        });
    }
    overlay_tombstone_shadow(&mut boundary_ticks, boundary_ticks_shadow.as_ref().map(|(sh, _)| &**sh));
    overlay_tombstone_shadow(&mut active_clouds, active_clouds_shadow.as_ref().map(|(sh, _)| &**sh));
    let prev_boundary_ticks = boundary_ticks.clone();
    let prev_active_clouds = active_clouds.clone();

    let mut suppressors: Vec<(Option<i64>, DVec3, f64, eve_destiny::DamageVector)> = Vec::new();
    let mut tracking_pylons: Vec<(Option<i64>, DVec3, f64, f64)> = Vec::new();
    for (&bid, b) in &ballpark.balls {
        if !ballpark.combat_states.get(&bid).map(|cs| cs.structure_hp > 0.0).unwrap_or(true) {
            continue;
        }
        let py_pocket = (bid >= 1_899_000_000).then_some((bid - 1_899_000_000) / 100);
        if matches!(
            b.type_id,
            AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID | AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID | AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID
        ) {
            let s_range = suppressor_radius_m(sde_opt, b.type_id, b.radius);
            let s_dmg = suppressor_pulse_damage(sde_opt, b.type_id);
            suppressors.push((py_pocket, b.position, s_range, s_dmg));
        } else if matches!(b.type_id, MULTIBODY_TRACKING_PYLON_TYPE_ID | MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID) {
            let (p_range, p_mult) = tracking_pylon_radius_and_mult(sde_opt, b.type_id, b.radius);
            tracking_pylons.push((py_pocket, b.position, p_range, p_mult));
        }
    }

    if !suppressors.is_empty() {
        let mut damages: Vec<(i64, eve_destiny::DamageVector)> = Vec::new();
        for (&bid, b) in &ballpark.balls {
            if arena_ships.contains(&bid) {
                continue;
            }
            let b_pocket = pocket_by_ship
                .get(&bid)
                .copied()
                .or_else(|| (60_000_000..100_000_000).contains(&bid).then_some(bid / 100));
            let sde_type = sde_opt.and_then(|sde| sde.types.get(&b.type_id));
            if sde_type.is_some_and(is_suppressor_target_type) {
                for &(spocket, spos, srange, sdmg) in &suppressors {
                    if (spocket.is_none() || b_pocket.is_none() || spocket == b_pocket) && b.position.distance(spos) <= srange {
                        damages.push((bid, sdmg));
                        break;
                    }
                }
            }
        }
        for (target_id, dmg) in damages {
            if let Some((_, true, _)) = ballpark.apply_damage_to_ball(target_id, dmg) {
                suppressor_destroyed.push(target_id);
                if let Some(db) = db_opt {
                    crate::services::pve_special_sites_abyssal::on_abyssal_room_npc_destroyed_in_ballpark_collecting(
                        ballpark,
                        db,
                        solar_system_id,
                        target_id,
                        post_unlock,
                    );
                }
            }
        }
    }

    let ship_ids: Vec<i64> = ballpark
        .balls
        .keys()
        .copied()
        .filter(|&id| ballpark.combat_states.contains_key(&id) && !ballpark.is_static_ball(id) && !arena_ships.contains(&id))
        .collect();

    for &sid in &ship_ids {
        let Some(b) = ballpark.balls.get(&sid) else { continue };
        if let Some(cs) = ballpark.combat_states.get_mut(&sid) {
            if cs.is_cloaked {
                cs.is_cloaked = false;
            }
        }
        if let Some(sm) = ballpark.ball_slim_meta.get_mut(&sid) {
            if sm.is_cloaked {
                sm.is_cloaked = false;
            }
        }
        let is_beneficiary = sde_opt
            .and_then(|s| s.types.get(&b.type_id))
            .map(is_tracking_pylon_beneficiary)
            .unwrap_or(true);
        if !is_beneficiary {
            continue;
        }
        let s_pocket = pocket_by_ship
            .get(&sid)
            .copied()
            .or_else(|| (60_000_000..100_000_000).contains(&sid).then_some(sid / 100));
        let mut desired = 1.0_f64;
        for &(ppocket, ppos, prange, pmult) in &tracking_pylons {
            if (ppocket.is_none() || s_pocket.is_none() || ppocket == s_pocket)
                && b.position.distance(ppos) <= prange
                && pmult > desired
            {
                desired = pmult;
            }
        }
        if let Some(cs) = ballpark.combat_states.get_mut(&sid) {
            cs.tracking_speed_multiplier = desired;
        }
    }

    let boundary_candidates: Vec<(i64, TypeId, DVec3, bool, bool)> = ballpark
        .balls
        .iter()
        .filter_map(|(&bid, b)| {
            if ballpark.is_static_ball(bid)
                || arena_ships.contains(&bid)
                || bid >= 1_895_000_000
                || pocket_npc_ids.contains(&bid)
                || (60_000_000..100_000_000).contains(&bid)
            {
                return None;
            }
            let is_pod = b.type_id == 670;
            let sde_t = sde_opt.and_then(|s| s.types.get(&b.type_id));
            let is_probe = sde_t.is_some_and(|t| t.group_id == 479);
            let is_ship = !is_pod
                && sde_t
                    .map(|t| t.category_id == 6)
                    .unwrap_or_else(|| {
                        pocket_by_ship.contains_key(&bid)
                            || ballpark.ball_slim_meta.get(&bid).is_some_and(|m| m.char_id.is_some())
                            || ballpark.combat_states.contains_key(&bid)
                    });
            (is_pod || is_probe || is_ship).then_some((bid, b.type_id, b.position, is_probe, is_pod))
        })
        .collect();

    let mut boundary_destroyed: Vec<(i64, TypeId, DVec3, bool, bool, u32, i64)> = Vec::new();
    for (bid, b_type, b_pos, is_probe, is_pod) in boundary_candidates {
        let owner_hint = ballpark
            .ball_slim_meta
            .get(&bid)
            .map(|m| m.owner_id)
            .unwrap_or(0);
        let center_opt = room_center_by_ship
            .get(&bid)
            .copied()
            .or_else(|| {
                ballpark.ball_slim_meta.get(&bid).and_then(|m| {
                    room_center_by_char
                        .get(&m.owner_id)
                        .or_else(|| m.char_id.and_then(|cid| room_center_by_char.get(&cid)))
                        .copied()
                })
            })
            .or_else(|| {
                (b_pos.x < crate::services::pvp_filament_mgr::PROVING_ARENA_MIN_X_M - 1_000_000.0)
                    .then_some(DVec3::ZERO)
            });
        let Some(center) = center_opt else {
            boundary_ticks.remove(&bid);
            continue;
        };
        if b_pos.distance(center) <= ABYSSAL_ROOM_BOUNDARY_RADIUS_M {
            boundary_ticks.remove(&bid);
            continue;
        }
        let prev_val = boundary_ticks.get(&bid).copied().unwrap_or(0);
        let t_count = prev_val + 1;
        boundary_ticks.insert(bid, t_count);
        let per_type = 250.0 * (1.0 + 0.5 * ((t_count as f64) - 1.0));
        if let Some(res_sum) = ballpark.combat_states.get(&bid).map(|cs| {
            cs.structure_resonance[0]
                + cs.structure_resonance[1]
                + cs.structure_resonance[2]
                + cs.structure_resonance[3]
        }) {
            let raw_hull_dmg = per_type * res_sum;
            if let Some((_, true, _)) = ballpark.apply_direct_structure_damage_to_ball(bid, raw_hull_dmg) {
                boundary_ticks.remove(&bid);
                boundary_destroyed.push((bid, b_type, b_pos, is_probe, is_pod, t_count, owner_hint));
            }
        } else if is_probe {
            let _ = ballpark.remove_ball(bid);
            boundary_ticks.remove(&bid);
            boundary_destroyed.push((bid, b_type, b_pos, true, false, t_count, owner_hint));
        }
    }

    let mut deferred_boundary_destructions: Vec<AbyssalPylonsDbOp> = Vec::new();
    for (bid, b_type, b_pos, is_probe, is_pod, t_count, owner_hint) in boundary_destroyed {
        if is_probe {
            if db_opt.is_some() {
                deferred_boundary_destructions.push(AbyssalPylonsDbOp::ProbeDestroyed { ball_id: bid });
            }
            continue;
        }
        if !suppressor_destroyed.contains(&bid) {
            suppressor_destroyed.push(bid);
        }
        let will_run_step_hook = defer_ship_death_to_step_hook
            && db_opt.is_some_and(|db| {
                db.with_snapshot(|s| {
                    s.items.contains_key(&bid) && s.characters.values().any(|c| c.active_ship_id == bid)
                })
            });
        if will_run_step_hook {
            if !is_pod {
                boundary_ticks.insert(-bid, t_count);
            }
            continue;
        }
        if is_pod {
            if let Some(db) = db_opt {
                let now_u = db.clock().now_unix_secs();
                deferred_boundary_destructions.push(AbyssalPylonsDbOp::PodBoundaryDestroyed {
                    solar_system_id,
                    ball_id: bid,
                    b_pos: [b_pos.x, b_pos.y, b_pos.z],
                    owner_hint,
                    now_unix: now_u,
                });
            }
            continue;
        }
        if let Some(db) = db_opt {
            let now_u = db.clock().now_unix_secs();
            deferred_boundary_destructions.push(AbyssalPylonsDbOp::ShipBoundaryDestroyedNonDeferred {
                solar_system_id,
                ball_id: bid,
                b_type,
                b_pos: [b_pos.x, b_pos.y, b_pos.z],
                owner_hint,
                t_count,
                now_unix: now_u,
            });
        } else {
            let cap_id = bid.saturating_add(900_000_000);
            if let Some(&center) = room_center_by_ship.get(&bid) {
                room_center_by_ship.insert(cap_id, center);
            }
            boundary_ticks.insert(cap_id, t_count);
            let cap_cs = eve_destiny::CombatState {
                shield_hp: 0.0,
                max_shield_hp: 0.0,
                armor_hp: 0.0,
                max_armor_hp: 0.0,
                structure_hp: 100.0,
                max_structure_hp: 100.0,
                ..Default::default()
            };
            ballpark.add_ball(eve_destiny::Ball {
                id: cap_id,
                type_id: 670,
                position: b_pos,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 0.2,
                mass: 1_000.0,
                radius: 15.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            });
            ballpark.combat_states.insert(cap_id, cap_cs);
            let cap_name = sde_opt
                .and_then(|s| s.types.get(&670))
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty());
            ballpark.set_ball_slim_meta(
                cap_id,
                eve_destiny::SlimItemMeta {
                    group_id: 29,
                    category_id: 6,
                    owner_id: owner_hint,
                    char_id: (owner_hint > 0).then_some(owner_hint),
                    corp_id: -1,
                    alliance_id: -1,
                    security_status: 0.0,
                    is_cloaked: false,
                    name: cap_name,
                    ..Default::default()
                },
            );
        }
    }

    boundary_ticks.retain(|bid, _| *bid < 0 || ballpark.balls.contains_key(bid));
    if boundary_ticks != prev_boundary_ticks && db_opt.is_some() {
        let (upserts, removes) = diff_and_update_tombstone_shadow(
            &prev_boundary_ticks,
            &boundary_ticks,
            boundary_ticks_shadow,
        );
        if !upserts.is_empty() || !removes.is_empty() {
            post_unlock.push_custom_snap_op(AbyssalPylonsDbOp::SyncBoundaryTicks {
                upserts,
                removes,
            });
        }
    }
    for op in deferred_boundary_destructions {
        post_unlock.push_custom_snap_op(op);
    }

    let mut clouds: Vec<(Option<i64>, TypeId, DVec3, f64)> = Vec::new();
    for (&bid, b) in &ballpark.balls {
        if is_spatial_hazard_cloud_type(b.type_id) {
            let c_pocket = (bid >= 1_898_000_000).then_some((bid - 1_898_000_000) / 100);
            let c_range = spatial_cloud_radius_m(sde_opt, b.type_id, b.radius);
            clouds.push((c_pocket, b.type_id, b.position, c_range));
        }
    }

    if clouds.is_empty() && active_clouds.is_empty() {
        return suppressor_destroyed;
    }

    active_clouds.retain(|bid, _| ballpark.balls.contains_key(bid));

    for sid in ship_ids {
        let Some(pos) = ballpark.balls.get(&sid).map(|b| b.position) else {
            continue;
        };
        let s_pocket = pocket_by_ship
            .get(&sid)
            .copied()
            .or_else(|| (60_000_000..100_000_000).contains(&sid).then_some(sid / 100));
        let current_cloud = clouds
            .iter()
            .find(|(cpocket, _, cpos, cradius)| {
                (cpocket.is_none() || s_pocket.is_none() || *cpocket == s_pocket) && pos.distance(*cpos) < *cradius
            })
            .map(|(_, tid, _, _)| *tid);

        let prev_cloud = active_clouds.get(&sid).copied();
        let (cur_v, cur_sig, cur_in, cur_b, cur_cap, _) = cloud_modifiers_for_type(current_cloud);
        if prev_cloud == current_cloud {
            if let Some(cs) = ballpark.combat_states.get_mut(&sid) {
                cs.shield_boost_multiplier = cur_b;
            }
            continue;
        }

        if let Some(cs) = ballpark.combat_states.get_mut(&sid) {
            if let Some(b) = ballpark.balls.get(&sid) {
                cs.capture_missing_baselines(b);
            }
            cs.cloud_velocity_multiplier = (cur_v != 1.0).then_some(cur_v);
            cs.cloud_sig_multiplier = (cur_sig != 1.0).then_some(cur_sig);
            cs.cloud_inertia_multiplier = (cur_in != 1.0).then_some(cur_in);
            cs.shield_boost_multiplier = cur_b;
            cs.cloud_cap_recharge_multiplier = (cur_cap != 1.0).then_some(cur_cap);
        }
        ballpark.recompute_ball_attributes(sid);
        if let Some(cid) = current_cloud {
            active_clouds.insert(sid, cid);
        } else {
            active_clouds.remove(&sid);
        }
    }

    if active_clouds != prev_active_clouds && db_opt.is_some() {
        let (upserts, removes) = diff_and_update_tombstone_shadow(
            &prev_active_clouds,
            &active_clouds,
            active_clouds_shadow,
        );
        if !upserts.is_empty() || !removes.is_empty() {
            post_unlock.push_custom_snap_op(AbyssalPylonsDbOp::SyncActiveClouds {
                upserts,
                removes,
            });
        }
    }
    suppressor_destroyed
}

pub(crate) fn on_abyssal_boundary_death_hook(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
    victim_char_id: CharacterId,
    destroyed_ship_id: i64,
    ejected_capsule_id: Option<i64>,
) {
    if victim_char_id <= 0 {
        return;
    }
    let mut final_cleanup: Option<(SolarSystemId, Vec<i64>, Vec<i64>)> = None;
    ctx.db.with_mut_snapshot(|snap| {
        let carried_tick = snap.abyssal_state.boundary_ticks.remove(&-destroyed_ship_id);
        if let (Some(t_count), Some(cap_id)) = (carried_tick, ejected_capsule_id) {
            snap.abyssal_state.boundary_ticks.insert(cap_id, t_count);
        }

        let Some(existing_room) = snap
            .abyssal_state
            .pockets
            .get(&victim_char_id)
            .filter(|p| !p.completed && !p.collapsed_destroyed && p.abyssal_solar_system_id == solar_system_id)
            .map(|p| (p.pocket_id, p.current_room))
        else {
            return;
        };

        if let Some(cap_id) = ejected_capsule_id {
            let (pid, rnum) = existing_room;
            if let Some(p) = snap.abyssal_state.pockets.get_mut(&victim_char_id) {
                p.ship_id = cap_id;
                if !p.fleet_ship_ids.contains(&cap_id) {
                    p.fleet_ship_ids.push(cap_id);
                }
            }
            for other in snap.abyssal_state.pockets.values_mut().filter(|o| o.pocket_id == pid) {
                other.ship_room.remove(&destroyed_ship_id);
                other.ship_room.insert(cap_id, rnum);
            }
        } else {
            snap.sp6_lifecycle.abyssal_sessions.remove(&victim_char_id);
            let p_info = snap.abyssal_state.pockets.get_mut(&victim_char_id).map(|p| {
                p.collapsed_destroyed = true;
                p.completed = true;
                let npcs: Vec<i64> = p
                    .rooms
                    .iter()
                    .flat_map(|r| r.npc_ball_ids.iter().copied())
                    .collect();
                (p.pocket_id, p.origin_solar_system_id, p.trace_ball_id, npcs)
            });
            let mut caches_to_purge: Vec<i64> = Vec::new();
            if let Some((pid, origin_sys, bound_tid, npcs)) = p_info {
                let any_other_alive = snap.abyssal_state.pockets.values().any(|other| {
                    other.pocket_id == pid && !other.completed && !other.collapsed_destroyed
                });
                if !any_other_alive {
                    let mut trace_ids = Vec::new();
                    if bound_tid > 0 {
                        trace_ids.push(bound_tid);
                    }
                    snap.abyssal_state.traces.retain(|&tid, t| {
                        if t.pocket_id == Some(pid) || (bound_tid > 0 && tid == bound_tid) {
                            if !trace_ids.contains(&tid) {
                                trace_ids.push(tid);
                            }
                            false
                        } else {
                            true
                        }
                    });
                    let mut room_balls = npcs;
                    for r in 1..=3_i64 {
                        let mid = 1_895_000_000 + pid * 10 + r;
                        let cid_b = 1_896_000_000 + pid * 10 + r;
                        let sid_b = cid_b + 500_000;
                        room_balls.extend([mid, cid_b, sid_b]);
                        caches_to_purge.extend([cid_b, sid_b]);
                        for c in 1..=3_i64 {
                            room_balls.push(1_898_000_000 + pid * 100 + r * 10 + c);
                        }
                        for py in 1..=5_i64 {
                            room_balls.push(1_899_000_000 + pid * 100 + r * 10 + py);
                        }
                    }
                    final_cleanup = Some((origin_sys, trace_ids, room_balls));
                }
            }
            if !caches_to_purge.is_empty() {
                for &c_id in &caches_to_purge {
                    snap.items.remove(&c_id);
                    snap.item_positions.remove(&c_id);
                }
                snap.items.retain(|_, it| !caches_to_purge.contains(&it.location_id));
            }
            if let Some((dock_id, race_id, active_ship_id, sys_now)) = snap
                .characters
                .get(&victim_char_id)
                .and_then(|ch| {
                    ch.station_id
                        .or(ch.structure_id)
                        .map(|did| (did, ch.race_id, ch.active_ship_id, ch.solar_system_id))
                })
            {
                let respawned_in_pod = !(32_000_000..=32_999_999).contains(&sys_now)
                    && snap
                        .items
                        .get(&active_ship_id)
                        .is_some_and(|ship| ship.type_id == 670 && ship.location_id == dock_id);
                if respawned_in_pod {
                    let corvette_id = spawn_faction_corvette_in_snap(
                        snap,
                        Some(&ctx.sde),
                        victim_char_id,
                        dock_id,
                        race_id,
                    );
                    let _ = crate::router::apply_character_transition_in_snap(
                        snap,
                        &ctx.sde,
                        victim_char_id,
                        crate::router::TransitionLocation::KeepCurrent,
                        Some(corvette_id),
                        false,
                        false,
                    );
                }
            }
        }
    });

    if let Some((origin_sys, trace_ids, room_balls)) = final_cleanup {
        if let Some(sys_h) = ctx.systems.get_handle(solar_system_id) {
            for rbid in room_balls {
                let _ = sys_h.remove_ball_sync(rbid);
            }
        }
        if origin_sys != solar_system_id {
            if let Some(origin_h) = ctx.systems.get_handle(origin_sys) {
                for tid in trace_ids {
                    let _ = origin_h.remove_ball_sync(tid);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "pve_abyssal_pylons_tests.rs"]
mod pve_abyssal_pylons_tests;
