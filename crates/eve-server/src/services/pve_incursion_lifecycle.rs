//! `pve_incursion_lifecycle` — Sansha Incursion Constellation Role Selection, Influence Regen,
//! Withdrawal Timer, Respawn Cadence, System-Wide DBuffs, Multi-Wave Progression & World Event Tales.
//!
// parity: feat:pve.incursion-spawn-lifecycle, feat:pve.incursion-influence, feat:pve.incursion-system-effects, feat:pve.incursion-site-classes, feat:pve.tales

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::pve_incursion_sites::{
    derive_incursion_site_position, make_incursion_site, make_site_npc_ball,
    seed_incursion_for_constellation, ConstellationId,
    IncursionNpcSpawn, IncursionSiteEntry, IncursionSystemEffects, IncursionTaleRecord,
    INCURSION_TALE_TEMPLATE_ID,
};
use crate::services::pve_special_sites::{
    next_spec_seq, read_pve_special_reg, spec_now_sec, with_pve_special_reg,
};
use crate::system_actor::SystemRegistry;
use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const INCURSION_EFFECT_BEACON_VANGUARD: u32 = 3069;
pub const INCURSION_EFFECT_BEACON_ASSAULT: u32 = 3493;
pub const INCURSION_EFFECT_BEACON_HQ: u32 = 3494;

// DERIVED: 24-hour withdrawal duration after the Kundalini Manifest mothership is defeated (EVE Wiki Incursions).
pub const INCURSION_WITHDRAWAL_DURATION_SEC: u64 = 86_400;
// DERIVED: 12-hour respawn cadence after an incursion finishes withdrawing before a new constellation spawns.
pub const INCURSION_RESPAWN_CADENCE_SEC: u64 = 43_200;
// DERIVED: Sansha influence regeneration rate while sites are not run (+2% per hour).
pub const INCURSION_INFLUENCE_REGEN_PER_HOUR: f64 = 0.02;
// DERIVED: Target concurrent active Sansha incursions across New Eden.
pub const TARGET_ACTIVE_INCURSIONS: usize = 3;
// DERIVED: World-event tale template ID for roaming Metaliminal Storms.
pub const STORM_TALE_TEMPLATE_ID: i64 = 5203;

pub use eve_db::{IncursionLifecycleMeta, IncursionSiteWaveMeta};

pub(crate) fn build_incursion_npc_combat_state(
    sde: &eve_sde::SdeRegistry,
    type_id: u32,
) -> eve_destiny::CombatState {
    let mut cs = crate::services::pve_special_sites::build_special_site_npc_combat_state(sde, type_id);
    if let Some(t) = sde.types.get(&type_id) {
        if let Some(&sr) = t.default_attributes.get(&eve_sde::attr_ids::SHIELD_RECHARGE_RATE).filter(|&&v| v > 0.0) {
            cs.shield_recharge_time_ms = sr;
        }
        if let Some(&cr) = t.default_attributes.get(&eve_sde::attr_ids::RECHARGE_RATE).filter(|&&v| v > 0.0) {
            cs.capacitor_recharge_time_ms = cr;
        }
    }
    cs
}

pub use eve_db::WorldEventTaleRecord;

use crate::services::pve_exploration::{pve_custom_info_err, PveRpcErrorCode};

/// Role-assigned solar systems within a Sansha Incursion constellation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstellationSystemRoles {
    pub staging: SolarSystemId,
    pub vanguard: Vec<SolarSystemId>,
    pub assault: Vec<SolarSystemId>,
    pub hq: SolarSystemId,
}

/// Returns SDE constellations eligible for Sansha Incursions:
/// - Known-space constellations (`< 21_000_000`) with no Pochven/Jove/Zarzakh/Wormhole systems (`< 30_100_000`)
/// - Excludes major trade hub constellations (`20_000_020`) and starter/school constellations
/// - Has at least 6 solar systems so Staging (1), Vanguard (2+), Assault (2+), and HQ (1) have distinct systems
pub fn eligible_incursion_constellations(ctx: &ServerContext) -> Vec<(ConstellationId, f64)> {
    let trade_hubs: &[ConstellationId] = &[20_000_020];
    let starter_corps: HashSet<i64> = ctx
        .sde
        .schools
        .values()
        .map(|s| s.corporation_id as i64)
        .chain(ctx.sde.bloodlines.values().map(|b| b.corporation_id as i64))
        .collect();
    let starter_systems: HashSet<SolarSystemId> = ctx
        .sde
        .schools
        .values()
        .map(|s| s.solar_system_id)
        .chain(
            ctx.sde
                .stations
                .values()
                .filter(|st| starter_corps.contains(&(st.owner_corporation_id as i64)))
                .map(|st| st.solar_system_id),
        )
        .filter(|&id| id > 0)
        .collect();
    let starter_constellations: HashSet<ConstellationId> = ctx
        .sde
        .solar_systems
        .values()
        .filter(|s| starter_systems.contains(&s.solar_system_id))
        .map(|s| s.constellation_id)
        .collect();

    let mut out: Vec<(ConstellationId, f64)> = ctx
        .sde
        .constellations
        .keys()
        .copied()
        .filter(|&cid| cid < 21_000_000 && !trade_hubs.contains(&cid) && !starter_constellations.contains(&cid))
        .filter_map(|cid| {
            let sys: Vec<_> = ctx
                .sde
                .solar_systems
                .values()
                .filter(|s| s.constellation_id == cid)
                .collect();
            if sys.len() < 6 || sys.iter().any(|s| s.solar_system_id >= 30_100_000) {
                return None;
            }
            let avg_sec = sys.iter().map(|s| s.security_status).sum::<f64>() / (sys.len() as f64);
            if (-1.0..=0.85).contains(&avg_sec) {
                Some((cid, avg_sec))
            } else {
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        let a_empire = (0.1..=0.8).contains(&a.1);
        let b_empire = (0.1..=0.8).contains(&b.1);
        b_empire
            .cmp(&a_empire)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.cmp(&b.0))
    });
    out
}

/// Assigns distinct Staging, Vanguard, Assault, and HQ solar system roles within a constellation
/// by traversing the SDE intra-constellation stargate graph (`sde.jumps`), returning `None` when
/// `sys_list` is empty instead of fabricating a sentinel solar system ID (`PVE-068`).
pub fn try_assign_constellation_system_roles(
    sde: &SdeRegistry,
    constellation_id: ConstellationId,
    sys_list: &[SolarSystemId],
) -> Option<ConstellationSystemRoles> {
    let first_sys = *sys_list.first()?;
    let sys_set: HashSet<SolarSystemId> = sys_list.iter().copied().collect();
    let mut intra_adj: HashMap<SolarSystemId, std::collections::BTreeSet<SolarSystemId>> = HashMap::new();
    let mut external_gates: HashMap<SolarSystemId, usize> = HashMap::new();

    for jump in sde.jumps.values() {
        if !sys_set.contains(&jump.from_solar_system_id) {
            continue;
        }
        let to_in_const = sys_set.contains(&jump.to_solar_system_id)
            || sde
                .solar_systems
                .get(&jump.to_solar_system_id)
                .is_some_and(|s| s.constellation_id == constellation_id && sys_set.contains(&s.solar_system_id));
        if to_in_const {
            intra_adj
                .entry(jump.from_solar_system_id)
                .or_default()
                .insert(jump.to_solar_system_id);
            intra_adj
                .entry(jump.to_solar_system_id)
                .or_default()
                .insert(jump.from_solar_system_id);
        } else {
            *external_gates.entry(jump.from_solar_system_id).or_insert(0) += 1;
        }
    }

    let stg = sys_list
        .iter()
        .copied()
        .max_by_key(|&sid| {
            let ext = external_gates.get(&sid).copied().unwrap_or(0);
            let deg = intra_adj.get(&sid).map(|n| n.len()).unwrap_or(0);
            (ext > 0, ext, std::cmp::Reverse(deg), std::cmp::Reverse(sid))
        })
        .unwrap_or(first_sys);

    let mut dist: HashMap<SolarSystemId, usize> = HashMap::with_capacity(sys_list.len());
    dist.insert(stg, 0);
    let mut frontier = vec![stg];
    for _ in 0..sys_list.len() {
        if frontier.is_empty() {
            break;
        }
        let mut next = Vec::new();
        for u in frontier {
            let du = dist[&u];
            if let Some(nbrs) = intra_adj.get(&u) {
                for &v in nbrs {
                    if let std::collections::hash_map::Entry::Vacant(e) = dist.entry(v) {
                        e.insert(du + 1);
                        next.push(v);
                    }
                }
            }
        }
        frontier = next;
    }

    let hq = sys_list
        .iter()
        .copied()
        .filter(|&sid| sid != stg)
        .max_by_key(|&sid| {
            let d = dist.get(&sid).copied().unwrap_or(sys_list.len());
            let deg = intra_adj.get(&sid).map(|n| n.len()).unwrap_or(0);
            let ext = external_gates.get(&sid).copied().unwrap_or(0);
            (d, deg == 1, std::cmp::Reverse(ext), std::cmp::Reverse(deg), sid)
        })
        .unwrap_or(stg);

    let mut remaining: Vec<SolarSystemId> = sys_list
        .iter()
        .copied()
        .filter(|&sid| sid != stg && sid != hq)
        .collect();
    remaining.sort_by_key(|&sid| {
        let d = dist.get(&sid).copied().unwrap_or(sys_list.len());
        let ext = external_gates.get(&sid).copied().unwrap_or(0);
        (d, std::cmp::Reverse(ext), sid)
    });

    let (vanguard, assault) = match remaining.as_slice() {
        [] => (vec![stg], vec![hq]),
        [only] => (vec![*only], vec![*only]),
        _ => {
            let assault_count = (remaining.len() / 2).clamp(1, 2);
            let split_at = remaining.len() - assault_count;
            (remaining[..split_at].to_vec(), remaining[split_at..].to_vec())
        }
    };
    Some(ConstellationSystemRoles {
        staging: stg,
        vanguard,
        assault,
        hq,
    })
}

/// Assigns distinct Staging, Vanguard, Assault, and HQ solar system roles within a constellation
/// by traversing the SDE intra-constellation stargate graph (`sde.jumps`):
/// - Staging: entry/border system with external constellation gates (maximizing external gates).
/// - HQ: deepest interior / dead-end pocket (maximizing BFS hop distance from Staging, preferring degree-1 pockets).
/// - Vanguard: systems nearest to Staging by stargate hop distance.
/// - Assault: intermediate deeper systems between Vanguard and HQ.
///
/// For an empty `sys_list`, returns `(0, Vec::new(), Vec::new(), 0)` without fabricating a hardcoded
/// solar system ID (`PVE-068`). Prefer [`try_assign_constellation_system_roles`] for new callers.
pub fn assign_constellation_system_roles(
    sde: &SdeRegistry,
    constellation_id: ConstellationId,
    sys_list: &[SolarSystemId],
) -> (SolarSystemId, Vec<SolarSystemId>, Vec<SolarSystemId>, SolarSystemId) {
    match try_assign_constellation_system_roles(sde, constellation_id, sys_list) {
        Some(roles) => (roles.staging, roles.vanguard, roles.assault, roles.hq),
        None => (0, Vec::new(), Vec::new(), 0),
    }
}

/// Validates that a site tier spawns only in a system assigned the matching incursion role.
pub fn validate_site_role_for_system(
    inc: &IncursionTaleRecord,
    solar_system_id: SolarSystemId,
    tier: &str,
) -> Result<(), BridgeRpcError> {
    let valid = match tier {
        "Staging" => solar_system_id == inc.staging_solar_system_id,
        "Vanguard" => inc.vanguard_solar_system_ids.contains(&solar_system_id),
        "Assault" => inc.assault_solar_system_ids.contains(&solar_system_id),
        "Headquarters" | "Mothership" | "Boss" => solar_system_id == inc.hq_solar_system_id,
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(pve_custom_info_err(PveRpcErrorCode::InvalidIncursionSiteSystem,
            format!(
                "Incursion site class {tier} cannot spawn in system {solar_system_id} for constellation {}",
                inc.constellation_id
            ),
        ))
    }
}

/// Spawns a new incursion site of `tier` into `solar_system_id` only if `solar_system_id` has the matching role.
pub fn spawn_incursion_site_in_role_system(
    ctx: &ServerContext,
    constellation_id: ConstellationId,
    solar_system_id: SolarSystemId,
    tier: &str,
    dungeon_id: u32,
    dungeon_name: &str,
) -> Result<IncursionSiteEntry, BridgeRpcError> {
    let (inf_delta, locked) = match tier {
        "Staging" | "Vanguard" => (0.05, false),
        "Assault" => (0.20, false),
        "Headquarters" => (0.25, false),
        "Mothership" => (1.0, true),
        _ => {
            return Err(pve_custom_info_err(PveRpcErrorCode::InvalidIncursionSiteClass,
                format!("Unknown incursion site class: {tier}"),
            ));
        }
    };
    with_pve_special_reg(ctx, |reg| {
        let inc = reg.incursions.get_mut(&constellation_id).ok_or_else(|| {
            pve_custom_info_err(PveRpcErrorCode::IncursionNotFound,
                format!("No active incursion in constellation {constellation_id}"),
            )
        })?;
        validate_site_role_for_system(inc, solar_system_id, tier)?;
        let pos = derive_incursion_site_position(&ctx.sde, solar_system_id, inc.sites.len());
        let entry = make_incursion_site(
            constellation_id,
            dungeon_id,
            dungeon_name,
            solar_system_id,
            tier,
            crate::services::pve_incursion_sites::incursion_site_payout_band(&ctx.sde, solar_system_id, tier),
            inf_delta,
            locked,
            pos,
        );
        reg.incursion_site_participants.remove(&entry.site_id);
        reg.incursion_site_waves.insert(
            entry.site_id.clone(),
            IncursionSiteWaveMeta {
                current_wave: 1,
                total_waves: if tier == "Mothership" {
                    1
                } else if tier == "Staging" {
                    2
                } else {
                    3
                },
            },
        );
        inc.sites.push(entry.clone());
        Ok(entry)
    })
}

pub fn build_wave_reinforcements(
    boss_ball_id: i64,
    tier: &str,
    wave: u8,
) -> Vec<IncursionNpcSpawn> {
    let base_id = boss_ball_id * 10 + (wave as i64) * 20;
    match tier {
        "Headquarters" | "Mothership" | "Boss" => vec![
            IncursionNpcSpawn { npc_ball_id: base_id + 1, type_id: 2845, offset: [2_800.0, 900.0, -400.0], destroyed: false },
            IncursionNpcSpawn { npc_ball_id: base_id + 2, type_id: 2933, offset: [-2_400.0, -1_100.0, 600.0], destroyed: false },
            IncursionNpcSpawn { npc_ball_id: base_id + 3, type_id: 2936, offset: [1_400.0, 1_600.0, 350.0], destroyed: false },
        ],
        "Assault" => vec![
            IncursionNpcSpawn { npc_ball_id: base_id + 1, type_id: 2933, offset: [-1_900.0, 1_300.0, 250.0], destroyed: false },
            IncursionNpcSpawn { npc_ball_id: base_id + 2, type_id: 2859, offset: [1_600.0, -900.0, -350.0], destroyed: false },
        ],
        _ => vec![
            IncursionNpcSpawn { npc_ball_id: base_id + 1, type_id: 2936, offset: [1_100.0, 700.0, 200.0], destroyed: false },
            IncursionNpcSpawn { npc_ball_id: base_id + 2, type_id: 2909, offset: [-550.0, -450.0, 350.0], destroyed: false },
        ],
    }
}

pub async fn advance_incursion_wave_on_escort_kill(
    systems: &Arc<SystemRegistry>,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
    solar_system_id: SolarSystemId,
    site_id: &str,
) {
    let now_sec = db.clock().now_unix_secs();
    let next_wave_spawns = crate::services::pve_special_sites::with_pve_special_reg_db(db, now_sec, |reg| {
        for inc in reg.incursions.values_mut() {
            if inc.state == "Ended" || inc.state == "Withdrawing" {
                continue;
            }
            if let Some(site) = inc.sites.iter_mut().find(|s| s.site_id == site_id && s.solar_system_id == solar_system_id) {
                if site.boss_destroyed {
                    return None;
                }
                let all_escorts_dead = !site.escort_spawns.is_empty()
                    && site.escort_spawns.iter().all(|e| e.destroyed);
                if !all_escorts_dead {
                    return None;
                }
                let wave_meta = reg
                    .incursion_site_waves
                    .entry(site.site_id.clone())
                    .or_insert(IncursionSiteWaveMeta {
                        current_wave: 1,
                        total_waves: if site.tier == "Staging" { 2 } else { 3 },
                    });
                if wave_meta.current_wave >= wave_meta.total_waves {
                    return None;
                }
                wave_meta.current_wave += 1;
                let reinforcements = build_wave_reinforcements(
                    site.boss_npc_ball_id,
                    &site.tier,
                    wave_meta.current_wave,
                );
                let mut to_spawn = Vec::with_capacity(reinforcements.len() + 1);
                if wave_meta.current_wave >= wave_meta.total_waves {
                    to_spawn.push((site.boss_npc_ball_id, site.boss_type_id, DVec3::from_array(site.position)));
                }
                for r in reinforcements {
                    to_spawn.push((r.npc_ball_id, r.type_id, DVec3::from_array(site.position) + DVec3::new(r.offset[0], r.offset[1], r.offset[2])));
                    site.escort_spawns.push(r);
                }
                return Some(to_spawn);
            }
        }
        None
    });

    if let Some(spawns) = next_wave_spawns {
        if let Some(sys_handle) = systems.get_handle(solar_system_id) {
            for (bid, tid, pos) in spawns {
                systems.claim_special_site_ball(solar_system_id, bid);
                if sys_handle.get_ball_snapshot(bid).await.ok().flatten().is_none() {
                    let _ = sys_handle
                        .spawn_ball_with_combat(
                            make_site_npc_ball(bid, tid, pos),
                            build_incursion_npc_combat_state(sde, tid),
                        )
                        .await;
                }
            }
        }
    }
}

/// Lock-free computation of active Sansha Incursion system effects directly from `snap`.
pub(crate) fn compute_incursion_system_effects_in_snap(
    sde: &eve_sde::SdeRegistry,
    snap: &eve_db::WorldStateSnapshot,
    solar_system_id: SolarSystemId,
) -> Option<IncursionSystemEffects> {
    let const_id = sde
        .solar_systems
        .get(&solar_system_id)
        .map(|s| s.constellation_id)?;
    let inc = snap.pve_special_sites.incursions.get(&const_id)?;
    if inc.influence <= 0.0
        || inc.mothership_defeated
        || inc.state == "Ended"
        || inc.state == "Withdrawing"
    {
        return None;
    }
    let (effect_type_id, base_mag) = if solar_system_id == inc.hq_solar_system_id {
        (INCURSION_EFFECT_BEACON_HQ, 0.50)
    } else if inc.assault_solar_system_ids.contains(&solar_system_id) {
        (INCURSION_EFFECT_BEACON_ASSAULT, 0.25)
    } else if inc.vanguard_solar_system_ids.contains(&solar_system_id)
        || solar_system_id == inc.staging_solar_system_id
    {
        (INCURSION_EFFECT_BEACON_VANGUARD, 0.10)
    } else {
        return None;
    };
    let inf = inc.influence.clamp(0.0, 1.0);
    let mag = base_mag * inf;
    Some(IncursionSystemEffects {
        constellation_id: const_id,
        effect_type_id,
        influence: inf,
        // Drop Sansha cyno suppression while the Mothership encounter is mobilized (influence <= 0.10)
        // so fleets can cyno in capitals even if slight influence regeneration occurs before engagement.
        cyno_jammed: inf > 0.0 && ((!inc.mothership_spawned && inc.state != "Mobilizing") || inf > 0.10),
        shield_penalty: mag,
        armor_penalty: mag,
        capacitor_penalty: mag,
        damage_penalty: mag,
        resistance_penalty: mag,
        bounty_penalty: mag,
        lp_penalty: mag,
    })
}

/// Computes active Sansha Incursion system effects for `solar_system_id`, scaled by influence.
/// Returns `None` if no incursion is active or once the incursion enters `Withdrawing` / `Ended`.
pub fn compute_incursion_system_effects(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
) -> Option<IncursionSystemEffects> {
    ctx.db.with_snapshot(|snap| {
        compute_incursion_system_effects_in_snap(&ctx.sde, snap, solar_system_id)
    })
}

/// Returns the active Sansha system-wide dbuffs `(dbuff_id, value)` for `solar_system_id`,
/// scaled by influence. Returns an empty vector when the incursion withdraws or ends.
pub fn get_incursion_system_wide_dbuffs(
    ctx: &ServerContext,
    solar_system_id: SolarSystemId,
) -> Vec<(u32, f64)> {
    let Some(eff) = compute_incursion_system_effects(ctx, solar_system_id) else {
        return Vec::new();
    };
    let pct = eff.resistance_penalty * 100.0;
    // dbuff 10 = Shield Resistance PostPercent (`[271, 272, 273, 274]`)
    // dbuff 13 = Armor Resistance PostPercent (`[267, 268, 269, 270]`)
    vec![(10, pct), (13, pct)]
}

/// Synchronizes SDE Sansha Incursion System Effect beacons (`3069`, `3493`, `3494`) in `snap.items`
/// for all active incursion systems and removes them from withdrawing/ended systems.
pub fn sync_incursion_system_effect_beacons(ctx: &ServerContext) {
    let desired_by_sys: HashMap<SolarSystemId, u32> = read_pve_special_reg(ctx, |reg| {
        let mut map = HashMap::new();
        for inc in reg.incursions.values() {
            if inc.influence <= 0.0
                || inc.mothership_defeated
                || inc.state == "Ended"
                || inc.state == "Withdrawing"
            {
                continue;
            }
            map.insert(inc.staging_solar_system_id, INCURSION_EFFECT_BEACON_VANGUARD);
            for &s in &inc.vanguard_solar_system_ids {
                map.insert(s, INCURSION_EFFECT_BEACON_VANGUARD);
            }
            for &s in &inc.assault_solar_system_ids {
                map.insert(s, INCURSION_EFFECT_BEACON_ASSAULT);
            }
            map.insert(inc.hq_solar_system_id, INCURSION_EFFECT_BEACON_HQ);
        }
        map
    });

    let needs_sync = ctx.db.with_snapshot(|snap| {
        let has_stale = snap.items.values().any(|item| {
            matches!(
                item.type_id,
                INCURSION_EFFECT_BEACON_VANGUARD
                    | INCURSION_EFFECT_BEACON_ASSAULT
                    | INCURSION_EFFECT_BEACON_HQ
            ) && desired_by_sys.get(&(u32::try_from(item.location_id).unwrap_or(0)))
                != Some(&item.type_id)
        });
        if has_stale {
            return true;
        }
        desired_by_sys.iter().any(|(&sys_id, &beacon_tid)| {
            !snap.items.values().any(|item| {
                item.type_id == beacon_tid
                    && u32::try_from(item.location_id).ok() == Some(sys_id)
            })
        })
    });
    if !needs_sync {
        return;
    }

    ctx.db.with_mut_snapshot(|snap| {
        let stale_ids: Vec<i64> = snap
            .items
            .iter()
            .filter_map(|(&iid, item)| {
                if !matches!(
                    item.type_id,
                    INCURSION_EFFECT_BEACON_VANGUARD
                        | INCURSION_EFFECT_BEACON_ASSAULT
                        | INCURSION_EFFECT_BEACON_HQ
                ) {
                    return None;
                }
                let sys_id = u32::try_from(item.location_id).unwrap_or(0);
                if desired_by_sys.get(&sys_id) == Some(&item.type_id) {
                    None
                } else {
                    Some(iid)
                }
            })
            .collect();
        for iid in stale_ids {
            snap.items.remove(&iid);
            snap.item_positions.remove(&iid);
        }

        let mut existing_sys: HashSet<SolarSystemId> = snap
            .items
            .values()
            .filter(|i| {
                matches!(
                    i.type_id,
                    INCURSION_EFFECT_BEACON_VANGUARD
                        | INCURSION_EFFECT_BEACON_ASSAULT
                        | INCURSION_EFFECT_BEACON_HQ
                )
            })
            .filter_map(|i| u32::try_from(i.location_id).ok())
            .collect();

        for (sys_id, beacon_tid) in desired_by_sys {
            if existing_sys.insert(sys_id) {
                let beacon_id = 1_896_900_000 + i64::from(sys_id % 100_000);
                snap.items.insert(
                    beacon_id,
                    InventoryItemRecord {
                        item_id: beacon_id,
                        type_id: beacon_tid,
                        owner_id: 500_019,
                        location_id: i64::from(sys_id),
                        flag: InventoryFlag::None,
                        quantity: 1,
                        singleton: true,
                        ..Default::default()
                    },
                );
                snap.item_positions.insert(beacon_id, [0.0, 0.0, 0.0]);
            }
        }
    });
}

/// Advances incursion influence regeneration, withdrawal timers, and respawn cadence when the
/// simulated PvE clock moves forward.
pub fn advance_incursion_lifecycles(ctx: &ServerContext) {
    let has_incursions = crate::services::pve_special_sites::read_pve_special_reg(ctx, |reg| {
        !reg.incursions.is_empty()
    });
    if !has_incursions {
        return;
    }
    let (started_tales, ended_tales, regen_updates, balls_to_despawn, balls_to_spawn) =
        with_pve_special_reg(ctx, |reg| {
            if reg.incursions.is_empty() {
                return (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
            }
            let now_sec = spec_now_sec(reg);
            let mut despawn = Vec::new();
            let mut ended_list = Vec::new();
            let mut regen_list = Vec::new();
            let mut participant_sites_to_clear = Vec::new();
            let mut latest_ended_sec: u64 = 0;
            let mut latest_spawned_sec: u64 = 0;

            let cids: Vec<ConstellationId> = reg.incursions.keys().copied().collect();
            for cid in cids {
                let meta = reg
                    .incursion_lifecycle
                    .entry(cid)
                    .or_insert_with(|| IncursionLifecycleMeta {
                        spawned_at_sec: now_sec,
                        last_site_completed_sec: now_sec,
                        last_regen_sec: now_sec,
                        withdraw_until_sec: None,
                        ended_at_sec: None,
                    });
                if meta.spawned_at_sec == 0 {
                    meta.spawned_at_sec = now_sec;
                }
                latest_spawned_sec = latest_spawned_sec.max(meta.spawned_at_sec);
                if let Some(ended) = meta.ended_at_sec {
                    latest_ended_sec = latest_ended_sec.max(ended);
                }

                let Some(inc) = reg.incursions.get_mut(&cid) else {
                    continue;
                };
                if inc.state == "Ended" {
                    continue;
                }

                if inc.state == "Withdrawing" {
                    let withdraw_until = meta
                        .withdraw_until_sec
                        .unwrap_or(meta.last_site_completed_sec + INCURSION_WITHDRAWAL_DURATION_SEC);
                    if now_sec >= withdraw_until {
                        inc.state = "Ended".into();
                        meta.ended_at_sec = Some(now_sec);
                        latest_ended_sec = latest_ended_sec.max(now_sec);
                        ended_list.push((cid, inc.tale_id));
                        for s in &inc.sites {
                            participant_sites_to_clear.push(s.site_id.clone());
                            despawn.push((s.solar_system_id, s.boss_npc_ball_id));
                            for esc in &s.escort_spawns {
                                despawn.push((s.solar_system_id, esc.npc_ball_id));
                            }
                        }
                    }
                    continue;
                }

                // Regenerate influence over time while sites are not run (+2% per hour)
                let baseline = meta.last_regen_sec.max(meta.last_site_completed_sec);
                if now_sec > baseline && inc.influence < 1.0 {
                    let elapsed = now_sec - baseline;
                    let regen = (elapsed as f64) * (INCURSION_INFLUENCE_REGEN_PER_HOUR / 3600.0);
                    let old_inf = inc.influence;
                    inc.influence = (inc.influence + regen).min(1.0);
                    meta.last_regen_sec = now_sec;
                    if (inc.influence - old_inf).abs() > 1e-9 {
                        regen_list.push((cid, inc.tale_id, inc.influence));
                    }
                    if inc.influence > 0.10 && inc.mothership_spawned && !inc.mothership_defeated {
                        inc.mothership_spawned = false;
                        inc.state = "Established".into();
                        if let Some(ms) = inc.sites.iter_mut().find(|s| s.tier == "Mothership") {
                            participant_sites_to_clear.push(ms.site_id.clone());
                            despawn.push((ms.solar_system_id, ms.boss_npc_ball_id));
                            for esc in &ms.escort_spawns {
                                despawn.push((ms.solar_system_id, esc.npc_ball_id));
                            }
                            ms.boss_npc_ball_id += 1_000;
                            let next_boss_bid = ms.boss_npc_ball_id;
                            let (next_b_tid, fresh_escorts) =
                                super::pve_incursion_sites::get_sansha_encounter_composition(
                                    next_boss_bid,
                                    ms.dungeon_id,
                                    &ms.tier,
                                );
                            ms.boss_type_id = next_b_tid;
                            ms.escort_spawns = fresh_escorts;
                        }
                    }
                }
            }
            for sid in participant_sites_to_clear {
                reg.incursion_site_participants.remove(&sid);
            }

        // Respawn cadence: maintain TARGET_ACTIVE_INCURSIONS once cooldown elapses after an incursion ends
        let mut started = Vec::new();
        let mut spawn_balls = Vec::new();
        let active_cids: HashSet<ConstellationId> = reg
            .incursions
            .iter()
            .filter(|(_, inc)| inc.state != "Ended")
            .map(|(&cid, _)| cid)
            .collect();
        let used_cids: HashSet<ConstellationId> = reg.incursions.keys().copied().collect();
        let deficit = TARGET_ACTIVE_INCURSIONS.saturating_sub(active_cids.len());
        let cadence_ready = latest_ended_sec > 0
            && now_sec >= latest_ended_sec.saturating_add(INCURSION_RESPAWN_CADENCE_SEC)
            && now_sec >= latest_spawned_sec.saturating_add(INCURSION_RESPAWN_CADENCE_SEC);

        if deficit > 0 && cadence_ready {
            let eligible = eligible_incursion_constellations(ctx);
            let candidates: Vec<ConstellationId> = eligible
                .iter()
                .map(|&(cid, _)| cid)
                .filter(|cid| !active_cids.contains(cid) && !used_cids.contains(cid))
                .chain(
                    eligible
                        .iter()
                        .map(|&(cid, _)| cid)
                        .filter(|cid| !active_cids.contains(cid) && used_cids.contains(cid)),
                )
                .take(deficit)
                .collect();

            for cid in candidates {
                seed_incursion_for_constellation(ctx, reg, cid);
                reg.incursion_lifecycle.insert(
                    cid,
                    IncursionLifecycleMeta {
                        spawned_at_sec: now_sec,
                        last_site_completed_sec: now_sec,
                        last_regen_sec: now_sec,
                        withdraw_until_sec: None,
                        ended_at_sec: None,
                    },
                );
                if let Some(inc) = reg.incursions.get(&cid) {
                    started.push((inc.tale_id, inc.staging_solar_system_id));
                    for s in &inc.sites {
                        if s.locked_until_low_influence {
                            continue;
                        }
                        let on_final_wave = reg
                            .incursion_site_waves
                            .get(&s.site_id)
                            .is_none_or(|w| w.current_wave >= w.total_waves);
                        if on_final_wave {
                            spawn_balls.push((s.solar_system_id, s.boss_npc_ball_id, s.boss_type_id, DVec3::from_array(s.position)));
                        }
                        for esc in &s.escort_spawns {
                            if !esc.destroyed {
                                let esc_pos = DVec3::from_array(s.position) + DVec3::new(esc.offset[0], esc.offset[1], esc.offset[2]);
                                spawn_balls.push((s.solar_system_id, esc.npc_ball_id, esc.type_id, esc_pos));
                            }
                        }
                    }
                }
            }
        }

        (started, ended_list, regen_list, despawn, spawn_balls)
    });

    if !started_tales.is_empty()
        || !ended_tales.is_empty()
        || !balls_to_despawn.is_empty()
        || !balls_to_spawn.is_empty()
    {
        sync_incursion_system_effect_beacons(ctx);
    }

    let now_u = ctx.now_unix();
    for (tale_id, staging) in started_tales {
        publish_incursion_tale_notice(ctx.quasar_gateway.as_ref(), true, tale_id, staging, now_u);
        if let Some(const_id) = ctx.sde.solar_systems.get(&staging).map(|s| s.constellation_id) {
            for (&sys_id, sys_rec) in &ctx.sde.solar_systems {
                if sys_rec.constellation_id == const_id {
                    emit_active_incursion_tale_data_for_system(ctx, sys_id);
                }
            }
        }
    }
    for (cid, tale_id, new_inf) in regen_updates {
        crate::services::notify_emitters_tournaments_anomalies::emit_tale_influence_update(
            ctx, cid, tale_id, new_inf,
        );
    }
    for (cid, tale_id) in ended_tales {
        crate::services::notify_emitters_tournaments_anomalies::emit_tale_remove_for_constellation(
            ctx,
            cid,
            tale_id,
            1,
            INCURSION_TALE_TEMPLATE_ID as i64,
        );
    }

    if (!balls_to_despawn.is_empty() || !balls_to_spawn.is_empty())
        && tokio::runtime::Handle::try_current().is_ok()
    {
        let systems = ctx.systems.clone();
        let sde = ctx.sde.clone();
        tokio::spawn(async move {
            for (sys_id, bid) in balls_to_despawn {
                if let Some(h) = systems.get_handle(sys_id) {
                    let _ = h.remove_ball(bid).await;
                }
            }
            for (sys_id, bid, tid, pos) in balls_to_spawn {
                let Some(h) = systems.get_handle(sys_id) else {
                    continue;
                };
                if !systems.claim_special_site_ball(sys_id, bid) {
                    continue;
                }
                if h.get_ball_snapshot(bid).await.ok().flatten().is_none() {
                    let cs = build_incursion_npc_combat_state(&sde, tid);
                    let _ = h.spawn_ball_with_combat(make_site_npc_ball(bid, tid, pos), cs).await;
                }
            }
        });
    }
}

/// Registers a custom world-event tale (e.g., invasion, campaign event) in the live tale registry.
pub fn register_world_event_tale(ctx: &ServerContext, tale: WorldEventTaleRecord) -> i64 {
    with_pve_special_reg(ctx, |reg| {
        let tid = if tale.tale_id > 0 {
            tale.tale_id
        } else {
            900_000 + next_spec_seq(reg)
        };
        let mut rec = tale;
        rec.tale_id = tid;
        reg.world_event_tales.insert(tid, rec);
        tid
    })
}

fn str_dict<const N: usize>(entries: [(&str, PyRep); N]) -> PyRep {
    PyRep::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (PyRep::String(k.into()), v))
            .collect(),
    )
}

fn build_incursion_tale_py(inc: &IncursionTaleRecord) -> PyRep {
    let mut scene_types_map: Vec<(PyRep, PyRep)> = Vec::new();
    let mut system_states: Vec<(PyRep, PyRep)> = Vec::new();
    scene_types_map.push((
        PyRep::Integer(inc.staging_solar_system_id as i64),
        PyRep::String("incursionStaging".into()),
    ));
    system_states.push((
        PyRep::Integer(inc.staging_solar_system_id as i64),
        PyRep::String(inc.state.clone()),
    ));
    for &v_sys in &inc.vanguard_solar_system_ids {
        scene_types_map.push((
            PyRep::Integer(v_sys as i64),
            PyRep::String("incursionLightInfestation".into()),
        ));
        system_states.push((
            PyRep::Integer(v_sys as i64),
            PyRep::String(inc.state.clone()),
        ));
    }
    for &a_sys in &inc.assault_solar_system_ids {
        scene_types_map.push((
            PyRep::Integer(a_sys as i64),
            PyRep::String("incursionMediumInfestation".into()),
        ));
        system_states.push((
            PyRep::Integer(a_sys as i64),
            PyRep::String(inc.state.clone()),
        ));
    }
    scene_types_map.push((
        PyRep::Integer(inc.hq_solar_system_id as i64),
        PyRep::String("incursionHeavyInfestation".into()),
    ));
    system_states.push((
        PyRep::Integer(inc.hq_solar_system_id as i64),
        PyRep::String(inc.state.clone()),
    ));

    let sites_py: Vec<PyRep> = inc
        .sites
        .iter()
        .map(|s| {
            let available = !s.locked_until_low_influence || inc.mothership_spawned;
            PyRep::keyval([
                ("siteID", PyRep::String(s.site_id.clone())),
                ("dungeonID", PyRep::Integer(s.dungeon_id as i64)),
                ("dungeonName", PyRep::String(s.dungeon_name.clone())),
                ("solarSystemID", PyRep::Integer(s.solar_system_id as i64)),
                ("tier", PyRep::String(s.tier.clone())),
                ("minPilots", PyRep::Integer(s.min_pilots as i64)),
                ("maxOptimalPilots", PyRep::Integer(s.max_optimal_pilots as i64)),
                ("baseIsk", PyRep::Integer(s.base_isk)),
                ("baseConcordLP", PyRep::Integer(s.base_concord_lp)),
                ("bossNpcBallID", PyRep::Integer(s.boss_npc_ball_id)),
                ("available", PyRep::Bool(available)),
            ])
        })
        .collect();

    str_dict([
        ("taleID", PyRep::Integer(inc.tale_id)),
        ("templateID", PyRep::Integer(INCURSION_TALE_TEMPLATE_ID as i64)),
        ("templateClassID", PyRep::String("worldEvents".into())),
        ("managerSolarSystemID", PyRep::Integer(inc.staging_solar_system_id as i64)),
        ("solar_system_id", PyRep::Integer(inc.staging_solar_system_id as i64)),
        ("locationID", PyRep::Integer(inc.staging_solar_system_id as i64)),
        ("constellationID", PyRep::Integer(inc.constellation_id as i64)),
        ("constellationName", PyRep::String(inc.constellation_name.clone())),
        ("influence", PyRep::Real(inc.influence)),
        ("state", PyRep::String(inc.state.clone())),
        ("systemState", PyRep::String(inc.state.clone())),
        ("systemStates", PyRep::Dict(system_states)),
        ("aggressorFactionID", PyRep::Integer(500_019)),
        ("templateNameID", PyRep::Integer(564035)),
        ("templateDescriptionID", PyRep::Integer(564036)),
        ("endTime", PyRep::Integer(inc.lockout_until_filetime.unwrap_or(0))),
        (
            "hasFinalEncounter",
            PyRep::Bool(inc.mothership_spawned && !inc.mothership_defeated),
        ),
        ("mothershipSpawned", PyRep::Bool(inc.mothership_spawned)),
        ("mothershipDefeated", PyRep::Bool(inc.mothership_defeated)),
        ("sceneTypesByLocationID", PyRep::Dict(scene_types_map)),
        ("sites", PyRep::List(sites_py)),
    ])
}

/// Collects all active world event tales (Sansha Incursions, Triglavian/EDENCOM Invasions,
/// Metaliminal Storms, and registered world events) as subscriptable `PyRep::Dict` entries.
pub fn collect_all_world_event_tales(
    ctx: &ServerContext,
    template_filter: Option<i64>,
) -> Vec<PyRep> {
    let now_sec = ctx.now_unix();
    let now_ft = ((now_sec + 11_644_473_600) * 10_000_000) as i64;
    let mut out = crate::services::pve_special_sites::with_readonly_pve_special_reg(ctx, |reg| {
        let mut out = Vec::new();

        // 1. Sansha Incursion tales (templateID = 5158)
        if template_filter.is_none() || template_filter == Some(INCURSION_TALE_TEMPLATE_ID as i64) {
            for inc in reg.incursions.values().filter(|i| i.state != "Ended") {
                if template_filter.is_some() {
                    out.push(str_dict([
                        ("tale_id", PyRep::Integer(inc.tale_id)),
                        ("taleID", PyRep::Integer(inc.tale_id)),
                        ("template_id", PyRep::Integer(INCURSION_TALE_TEMPLATE_ID as i64)),
                        ("templateID", PyRep::Integer(INCURSION_TALE_TEMPLATE_ID as i64)),
                        ("solar_system_id", PyRep::Integer(inc.staging_solar_system_id as i64)),
                        ("solarSystemID", PyRep::Integer(inc.staging_solar_system_id as i64)),
                        ("managerSolarSystemID", PyRep::Integer(inc.staging_solar_system_id as i64)),
                        ("constellationID", PyRep::Integer(inc.constellation_id as i64)),
                        ("state", PyRep::String(inc.state.clone())),
                        ("systemState", PyRep::String(inc.state.clone())),
                        ("influence", PyRep::Real(inc.influence)),
                        ("start_date", PyRep::Integer(now_ft - 864_000_000_000)),
                        (
                            "end_date",
                            PyRep::Integer(
                                inc.lockout_until_filetime
                                    .unwrap_or(now_ft + 864_000_000_000),
                            ),
                        ),
                    ]));
                } else {
                    out.push(build_incursion_tale_py(inc));
                }
            }
        }

        // 2. Triglavian Invasion / Minor Victory world event tales (DERIVED templateID = 5201)
        if template_filter.is_none() || template_filter == Some(5201) {
            for &sys_id in &reg.triglavian_minor_victory_systems {
                let const_id = ctx
                    .sde
                    .solar_systems
                    .get(&sys_id)
                    .map(|s| s.constellation_id)
                    .unwrap_or(0);
                let active_sites = reg
                    .triglavian_sites
                    .get(&sys_id)
                    .map(|v| v.iter().filter(|s| !s.completed).count())
                    .unwrap_or(0);
                let tale_id = 850_000 + i64::from(sys_id % 100_000);
                let sys_state = if active_sites > 0 {
                    "TriglavianInvasionActive"
                } else {
                    "TriglavianMinorVictory"
                };
                let trig_name_id = if active_sites > 0 { 546_083 } else { 564_038 };
                if template_filter.is_some() {
                    out.push(str_dict([
                        ("tale_id", PyRep::Integer(tale_id)),
                        ("taleID", PyRep::Integer(tale_id)),
                        ("template_id", PyRep::Integer(5201)),
                        ("templateID", PyRep::Integer(5201)),
                        ("templateNameID", PyRep::Integer(trig_name_id)),
                        ("aggressorFactionID", PyRep::Integer(500_026)),
                        ("solar_system_id", PyRep::Integer(i64::from(sys_id))),
                        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                        ("managerSolarSystemID", PyRep::Integer(i64::from(sys_id))),
                        ("constellationID", PyRep::Integer(i64::from(const_id))),
                        ("state", PyRep::String(sys_state.into())),
                        ("systemState", PyRep::String(sys_state.into())),
                        ("activeSites", PyRep::Integer(active_sites as i64)),
                        ("start_date", PyRep::Integer(now_ft - 864_000_000_000)),
                        ("end_date", PyRep::Integer(now_ft + 864_000_000_000)),
                        ("endTime", PyRep::Integer(now_ft + 864_000_000_000)),
                    ]));
                } else {
                    out.push(str_dict([
                        ("taleID", PyRep::Integer(tale_id)),
                        ("templateID", PyRep::Integer(5201)),
                        ("templateNameID", PyRep::Integer(trig_name_id)),
                        ("templateClassID", PyRep::String("triglavianInvasion".into())),
                        ("managerSolarSystemID", PyRep::Integer(i64::from(sys_id))),
                        ("solar_system_id", PyRep::Integer(i64::from(sys_id))),
                        ("locationID", PyRep::Integer(i64::from(sys_id))),
                        ("constellationID", PyRep::Integer(i64::from(const_id))),
                        ("state", PyRep::String(sys_state.into())),
                        ("systemState", PyRep::String(sys_state.into())),
                        ("activeSites", PyRep::Integer(active_sites as i64)),
                        ("aggressorFactionID", PyRep::Integer(500_026)),
                        ("endTime", PyRep::Integer(now_ft + 864_000_000_000)),
                        (
                            "sceneTypesByLocationID",
                            PyRep::Dict(vec![(
                                PyRep::Integer(i64::from(sys_id)),
                                PyRep::String("triglavianMinorVictory".into()),
                            )]),
                        ),
                    ]));
                }
            }
        }

        // 3. EDENCOM Fortress & Minor Victory defense tales (DERIVED templateID = 5202)
        if template_filter.is_none() || template_filter == Some(5202) {
            for (&sys_id, is_fortress) in reg
                .edencom_fortress_systems
                .iter()
                .map(|s| (s, true))
                .chain(reg.edencom_minor_victory_systems.iter().map(|s| (s, false)))
            {
                let const_id = ctx
                    .sde
                    .solar_systems
                    .get(&sys_id)
                    .map(|s| s.constellation_id)
                    .unwrap_or(0);
                let tale_id = 860_000 + i64::from(sys_id % 100_000);
                let sys_state = if is_fortress {
                    "EdencomFortress"
                } else {
                    "EdencomMinorVictory"
                };
                let eden_name_id = if is_fortress { 562_402 } else { 565_828 };
                if template_filter.is_some() {
                    out.push(str_dict([
                        ("tale_id", PyRep::Integer(tale_id)),
                        ("taleID", PyRep::Integer(tale_id)),
                        ("template_id", PyRep::Integer(5202)),
                        ("templateID", PyRep::Integer(5202)),
                        ("templateNameID", PyRep::Integer(eden_name_id)),
                        ("aggressorFactionID", PyRep::Integer(500_027)),
                        ("solar_system_id", PyRep::Integer(i64::from(sys_id))),
                        ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                        ("managerSolarSystemID", PyRep::Integer(i64::from(sys_id))),
                        ("constellationID", PyRep::Integer(i64::from(const_id))),
                        ("state", PyRep::String(sys_state.into())),
                        ("systemState", PyRep::String(sys_state.into())),
                        ("start_date", PyRep::Integer(now_ft - 864_000_000_000)),
                        ("end_date", PyRep::Integer(now_ft + 864_000_000_000)),
                        ("endTime", PyRep::Integer(now_ft + 864_000_000_000)),
                    ]));
                } else {
                    out.push(str_dict([
                        ("taleID", PyRep::Integer(tale_id)),
                        ("templateID", PyRep::Integer(5202)),
                        ("templateNameID", PyRep::Integer(eden_name_id)),
                        ("templateClassID", PyRep::String("edencomDefense".into())),
                        ("managerSolarSystemID", PyRep::Integer(i64::from(sys_id))),
                        ("solar_system_id", PyRep::Integer(i64::from(sys_id))),
                        ("locationID", PyRep::Integer(i64::from(sys_id))),
                        ("constellationID", PyRep::Integer(i64::from(const_id))),
                        ("state", PyRep::String(sys_state.into())),
                        ("systemState", PyRep::String(sys_state.into())),
                        ("aggressorFactionID", PyRep::Integer(500_027)),
                        ("endTime", PyRep::Integer(now_ft + 864_000_000_000)),
                        (
                            "sceneTypesByLocationID",
                            PyRep::Dict(vec![(
                                PyRep::Integer(i64::from(sys_id)),
                                PyRep::String(sys_state.into()),
                            )]),
                        ),
                    ]));
                }
            }
        }

        // 4. Roaming Metaliminal Storm tales (DERIVED templateID = 5203)
        if template_filter.is_none() || template_filter == Some(STORM_TALE_TEMPLATE_ID) {
            for storm in &reg.roaming_storms {
                let sys_id = storm.center_solar_system_id;
                let const_id = ctx
                    .sde
                    .solar_systems
                    .get(&sys_id)
                    .map(|s| s.constellation_id)
                    .unwrap_or(0);
                let tale_id = 870_000 + i64::from(storm.storm_id);
                let weather_name = format!("Metaliminal{:?}Storm", storm.weather);
                let end_ft = if storm.next_move_at_sec > 0 {
                    ((storm.next_move_at_sec + 11_644_473_600) * 10_000_000) as i64
                } else {
                    now_ft + 864_000_000_000
                };
                out.push(str_dict([
                    ("tale_id", PyRep::Integer(tale_id)),
                    ("taleID", PyRep::Integer(tale_id)),
                    ("template_id", PyRep::Integer(STORM_TALE_TEMPLATE_ID)),
                    ("templateID", PyRep::Integer(STORM_TALE_TEMPLATE_ID)),
                    ("templateNameID", PyRep::Integer(568_980)),
                    ("templateClassID", PyRep::String("metaliminalStorm".into())),
                    ("aggressorFactionID", PyRep::Integer(500_026)),
                    ("managerSolarSystemID", PyRep::Integer(i64::from(sys_id))),
                    ("solar_system_id", PyRep::Integer(i64::from(sys_id))),
                    ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
                    ("locationID", PyRep::Integer(i64::from(sys_id))),
                    ("constellationID", PyRep::Integer(i64::from(const_id))),
                    ("state", PyRep::String(weather_name.clone())),
                    ("systemState", PyRep::String(weather_name)),
                    ("start_date", PyRep::Integer(now_ft - 432_000_000_000)),
                    ("end_date", PyRep::Integer(end_ft)),
                    ("endTime", PyRep::Integer(end_ft)),
                ]));
            }
        }

        // 5. Registered custom world-event tales (e.g., active invasion campaigns)
        for wt in reg.world_event_tales.values() {
            if wt.state == "Ended" {
                continue;
            }
            if template_filter.is_some() && template_filter != Some(wt.template_id) {
                continue;
            }
            let start_ft = ((wt.start_unix + 11_644_473_600) * 10_000_000) as i64;
            let end_ft = ((wt.end_unix + 11_644_473_600) * 10_000_000) as i64;
            let tpl_lower = wt.template_class_id.to_ascii_lowercase();
            let tpl_name_id = if tpl_lower.contains("triglavian") {
                546_083
            } else if tpl_lower.contains("edencom") {
                564_037
            } else if tpl_lower.contains("storm") {
                568_980
            } else {
                564_035
            };
            let aggressor_faction = if wt.aggressor_faction_id > 0 {
                wt.aggressor_faction_id
            } else {
                500_019
            };
            out.push(str_dict([
                ("tale_id", PyRep::Integer(wt.tale_id)),
                ("taleID", PyRep::Integer(wt.tale_id)),
                ("template_id", PyRep::Integer(wt.template_id)),
                ("templateID", PyRep::Integer(wt.template_id)),
                ("templateNameID", PyRep::Integer(tpl_name_id)),
                ("templateClassID", PyRep::String(wt.template_class_id.clone())),
                ("managerSolarSystemID", PyRep::Integer(i64::from(wt.solar_system_id))),
                ("solar_system_id", PyRep::Integer(i64::from(wt.solar_system_id))),
                ("solarSystemID", PyRep::Integer(i64::from(wt.solar_system_id))),
                ("locationID", PyRep::Integer(i64::from(wt.solar_system_id))),
                ("constellationID", PyRep::Integer(i64::from(wt.constellation_id))),
                ("aggressorFactionID", PyRep::Integer(aggressor_faction)),
                ("state", PyRep::String(wt.state.clone())),
                ("systemState", PyRep::String(wt.state.clone())),
                ("influence", PyRep::Real(wt.influence)),
                ("start_date", PyRep::Integer(start_ft)),
                ("end_date", PyRep::Integer(end_ft)),
                ("endTime", PyRep::Integer(end_ft)),
            ]));
        }

        out
    });

    // 6. Quasar active_tales started via eve.tale.api.StartTaleRequest
    let extra_tales = ctx
        .quasar_gateway
        .progression
        .extra
        .active_tales
        .read()
        .unwrap_or_else(|e| e.into_inner());
    for (&tale_id, &(tpl_id, sys_id, started)) in extra_tales.iter() {
        if template_filter.is_some() && template_filter != Some(i64::from(tpl_id)) {
            continue;
        }
        let start_ft = ((started + 11_644_473_600) * 10_000_000) as i64;
        let const_id = ctx
            .sde
            .solar_systems
            .get(&sys_id)
            .map(|s| s.constellation_id)
            .unwrap_or(0);
        out.push(str_dict([
            ("tale_id", PyRep::Integer(i64::from(tale_id))),
            ("taleID", PyRep::Integer(i64::from(tale_id))),
            ("template_id", PyRep::Integer(i64::from(tpl_id))),
            ("templateID", PyRep::Integer(i64::from(tpl_id))),
            ("templateNameID", PyRep::Integer(564_035)),
            ("aggressorFactionID", PyRep::Integer(500_019)),
            ("managerSolarSystemID", PyRep::Integer(i64::from(sys_id))),
            ("solar_system_id", PyRep::Integer(i64::from(sys_id))),
            ("solarSystemID", PyRep::Integer(i64::from(sys_id))),
            ("locationID", PyRep::Integer(i64::from(sys_id))),
            ("constellationID", PyRep::Integer(i64::from(const_id))),
            ("state", PyRep::String("Active".into())),
            ("systemState", PyRep::String("Active".into())),
            ("start_date", PyRep::Integer(start_ft)),
            ("end_date", PyRep::Integer(now_ft + 864_000_000_000)),
            ("endTime", PyRep::Integer(now_ft + 864_000_000_000)),
        ]));
    }

    out
}

/// Publishes `eve_public.tale.api.StartedNotice` / `StoppedNotice` for an incursion tale.
pub fn publish_incursion_tale_notice(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    started: bool,
    tale_id: i64,
    staging_solar_system_id: SolarSystemId,
    now_unix: u64,
) {
    use crate::services::quasar_goal_tale_notices as notices;
    crate::quasar_gateway::isolate_side_effect(
        "pve_incursion_lifecycle.publish_incursion_tale_notice",
        || {
            let payload = notices::tale_lifecycle(
                started,
                tale_id.max(0) as u64,
                INCURSION_TALE_TEMPLATE_ID,
                staging_solar_system_id as u64,
            );
            let _ = gateway.publish_notice_isolated(
                notices::tale_scope(),
                "pve_incursion_lifecycle.tale_lifecycle",
                payload,
                now_unix,
            );
        },
    );
}

/// When a site completion ended its incursion (mothership defeated), announces the tale stop.
pub fn publish_incursion_tale_stopped_if_ended(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    result: &crate::services::pve_incursion_sites::IncursionCompletionResult,
) {
    if !result.incursion_ended {
        return;
    }
    let now = db.clock().now_unix_secs();
    let ended = crate::services::pve_special_sites::with_pve_special_reg_db(db, now, |reg| {
        reg.incursions
            .values_mut()
            .find(|inc| inc.sites.iter().any(|s| s.site_id == result.site_id))
            .filter(|inc| !inc.tale_stop_published)
            .map(|inc| {
                // Claimed under the registry lock: only the first caller for this end publishes.
                inc.tale_stop_published = true;
                (inc.tale_id, inc.staging_solar_system_id)
            })
    });
    if let Some((tale_id, staging)) = ended {
        publish_incursion_tale_notice(gateway, false, tale_id, staging, now);
    }
}

pub fn notify_incursion_site_completed(
    gateway: &crate::quasar_gateway::PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    site_sys: SolarSystemId,
    result: &crate::services::pve_incursion_sites::IncursionCompletionResult,
) {
    publish_incursion_tale_stopped_if_ended(gateway, db, result);
    let now = db.clock().now_unix_secs();
    let did = result
        .site_id
        .rsplit('-')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(INCURSION_TALE_TEMPLATE_ID as u32);
    gateway.progression.extra.on_system_tale_encounter_completed(
        site_sys,
        "Incursion",
        did,
        1,
        now,
        gateway,
    );
    if result.concord_lp_per_pilot > 0 {
        let now_ft = ((now as i64) + 11_644_473_600) * 10_000_000;
        let paid_lp: Vec<(i64, i64)> =
            crate::services::pve_special_sites::with_pve_special_reg_db(db, now, |reg| {
                reg.incursion_lp_logs
                    .iter()
                    .filter_map(|(&pid, logs)| {
                        logs.iter()
                            .rev()
                            .find(|e| {
                                e.site_id == result.site_id
                                    && e.concord_lp_earned > 0
                                    && (now_ft - e.timestamp_filetime).abs() <= 600_000_000
                            })
                            .map(|e| (pid, e.concord_lp_earned))
                    })
                    .collect()
            });
        for (pid, lp_amt) in paid_lp {
            crate::services::quasar_career_goals::record_lp_career_event_gateway(
                gateway,
                pid,
                false,
                lp_amt,
            );
        }
    }
}

pub fn emit_active_incursion_tale_data_for_system(ctx: &ServerContext, sys_id: SolarSystemId) {
    let found = with_pve_special_reg(ctx, |reg| {
        reg.incursions
            .values()
            .find(|inc| {
                inc.state != "Ended"
                    && (inc.staging_solar_system_id == sys_id
                        || inc.hq_solar_system_id == sys_id
                        || inc.vanguard_solar_system_ids.contains(&sys_id)
                        || inc.assault_solar_system_ids.contains(&sys_id))
            })
            .map(|inc| (inc.tale_id, build_incursion_tale_py(inc)))
    });
    if let Some((tale_id, payload)) = found {
        crate::services::notify_emitters_tournaments_anomalies::emit_tale_data_for_system(
            ctx, sys_id, tale_id, payload,
        );
    }
}

pub fn emit_incursion_completion_macho_notifications(
    ctx: &ServerContext,
    result: &crate::services::pve_incursion_sites::IncursionCompletionResult,
) {
    let info = with_pve_special_reg(ctx, |reg| {
        reg.incursions
            .values()
            .find(|inc| inc.sites.iter().any(|s| s.site_id == result.site_id))
            .map(|inc| (inc.constellation_id, inc.tale_id))
    });
    if let Some((cid, tale_id)) = info {
        crate::services::notify_emitters_tournaments_anomalies::emit_tale_influence_update(
            ctx,
            cid,
            tale_id,
            result.influence,
        );
        if result.incursion_ended {
            crate::services::notify_emitters_tournaments_anomalies::emit_tale_remove_for_constellation(
                ctx,
                cid,
                tale_id,
                1,
                INCURSION_TALE_TEMPLATE_ID as i64,
            );
        }
    }
}

#[cfg(test)]
#[path = "pve_incursion_lifecycle_tests.rs"]
mod pve_incursion_lifecycle_tests;
