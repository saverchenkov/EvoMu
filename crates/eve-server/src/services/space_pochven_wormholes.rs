//! `space_pochven_wormholes` — Pochven entry/exit wormholes and non-deadspace geometry.
//!
//! Implements:
//! - `feat:navigation.pochven-wormholes`:
//!   - Wormholes connecting Pochven and k-space/w-space.
//!   - Cosmic signature sits ~30 km from the actual wormhole ball (non-deadspace grid).
//!   - Exit K162 opens when scanned from the Pochven side.
//!   - Guard NPCs spawned: Triglavians (48087, 48092) outside Pochven, Pochven mix
//!     (48087 Triglavian, 47958 Drifter, 48245 Sleeper, 47876 Rogue Drone) inside Pochven.

#![forbid(unsafe_code)]

use glam::DVec3;
use eve_db::lock_rank::{RankedRwLock, RANK_LEAF};
use eve_db::{CosmicSignatureRecord, WorldRepository};
use eve_destiny::{Ball, CombatState, MovementMode, SlimItemMeta};
use eve_proto::BridgeRpcError;
use crate::router::ServerContext;
use crate::services::combat_crimewatch::{CombatRuntimeState, ExtendedNpcEntity};
use crate::services::pve_content_providers::ActivationBallSink;
use crate::services::space_destiny::wormhole_item_id_for_signature;
use super::space_docking_cloaking::{make_wh_sig, pick_system_celestial_position, wormhole_exit_item_id_for_signature};
use eve_sde::{SdeRegistry, SolarSystemId};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub const POCHVEN_REGION_ID: u32 = 10_000_070;
pub(crate) const POCHVEN_WH_DESTROYED_GUARDS_NOTE_ID: i64 = -8_300_000_000_004;

pub(crate) fn load_pochven_wh_destroyed_guards(
    snap: &eve_db::WorldStateSnapshot,
) -> BTreeMap<i64, BTreeSet<i64>> {
    crate::services::pve_special_sites::load_json_owner_note(
        snap,
        POCHVEN_WH_DESTROYED_GUARDS_NOTE_ID,
    )
}

pub(crate) fn save_pochven_wh_destroyed_guards(
    snap: &mut eve_db::WorldStateSnapshot,
    guards: &BTreeMap<i64, BTreeSet<i64>>,
) {
    crate::services::pve_special_sites::save_json_owner_note(
        snap,
        POCHVEN_WH_DESTROYED_GUARDS_NOTE_ID,
        "pochven_wh_destroyed_guards",
        guards.is_empty(),
        guards,
    );
}

fn pochven_wh_anchor_and_guard_count(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    is_pochven_sys: bool,
    sig: &CosmicSignatureRecord,
) -> Option<(i64, usize)> {
    let matches_wh = sig.sig_group == "Wormhole"
        && (is_pochven_sys
            || (sig.signature_id.starts_with("K162-")
                && (is_pochven_wormhole(sde, sig)
                    || sig.signature_id.starts_with("K162-PCH-")
                    || sig.signature_id.starts_with("K162-PCW-"))));
    if !matches_wh {
        return None;
    }
    let is_pochven_side = !sig.signature_id.starts_with("K162-") && is_pochven_sys;
    let anchor_id = if sig.signature_id.starts_with("K162-") {
        wormhole_exit_item_id_for_signature(sys_id, sig.signature_id.trim_start_matches("K162-"))
    } else {
        wormhole_item_id_for_signature(sys_id, &sig.signature_id)
    };
    let guard_count = if is_pochven_side { 6 } else { 2 };
    Some((anchor_id, guard_count))
}

fn find_pochven_wh_anchor_for_guard_in_snap(
    snap: &eve_db::WorldStateSnapshot,
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    npc_ball_id: i64,
) -> Option<i64> {
    let is_pochven_sys = sde
        .solar_systems
        .get(&sys_id)
        .is_some_and(|s| s.region_id == POCHVEN_REGION_ID);
    let sigs = snap.cosmic_signatures.get(&sys_id)?;
    for s in sigs {
        if s.collapsed {
            continue;
        }
        if let Some((anchor_id, guard_count)) =
            pochven_wh_anchor_and_guard_count(sde, sys_id, is_pochven_sys, s)
        {
            for idx in 0..guard_count {
                if anchor_id.saturating_add(10 + idx as i64) == npc_ball_id {
                    return Some(anchor_id);
                }
            }
        }
    }
    None
}

pub(crate) fn on_pochven_wormhole_guard_destroyed_core(
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
    sys_id: SolarSystemId,
    npc_ball_id: i64,
) -> bool {
    let candidate = db.with_snapshot(|snap| {
        find_pochven_wh_anchor_for_guard_in_snap(snap, sde, sys_id, npc_ball_id)
    });
    if candidate.is_none() {
        return false;
    }
    db.with_mut_snapshot(|snap| {
        let Some(anchor_id) =
            find_pochven_wh_anchor_for_guard_in_snap(snap, sde, sys_id, npc_ball_id)
        else {
            return false;
        };
        let mut destroyed = load_pochven_wh_destroyed_guards(snap);
        if destroyed.entry(anchor_id).or_default().insert(npc_ball_id) {
            save_pochven_wh_destroyed_guards(snap, &destroyed);
        }
        true
    })
}

pub(crate) fn prune_pochven_wh_destroyed_guards_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    anchor_ids: &[i64],
) {
    if anchor_ids.is_empty()
        || !snap
            .owner_notes
            .contains_key(&POCHVEN_WH_DESTROYED_GUARDS_NOTE_ID)
    {
        return;
    }
    let mut destroyed = load_pochven_wh_destroyed_guards(snap);
    let mut changed = false;
    for anchor_id in anchor_ids {
        changed |= destroyed.remove(anchor_id).is_some();
    }
    if changed {
        save_pochven_wh_destroyed_guards(snap, &destroyed);
    }
}

pub fn is_pochven_wormhole(sde: &eve_sde::SdeRegistry, sig: &CosmicSignatureRecord) -> bool {
    matches!(
        sig.wormhole_type_id,
        Some(56_026 | 56_535..=56_565 | 92_287..=92_289 | 97_881..=97_882)
    ) || sde.solar_systems.get(&sig.solar_system_id).map(|s| s.region_id) == Some(POCHVEN_REGION_ID)
        || sig
            .destination_system_id
            .and_then(|d| sde.solar_systems.get(&d))
            .map(|s| s.region_id)
            == Some(POCHVEN_REGION_ID)
}

pub fn pochven_wormhole_ball_position(
    sde: &eve_sde::SdeRegistry,
    sig: &CosmicSignatureRecord,
) -> DVec3 {
    let base = DVec3::from_array(sig.position);
    if is_pochven_wormhole(sde, sig) {
        base + DVec3::new(30_000.0, 0.0, 0.0)
    } else {
        base
    }
}

/// Returns all reachable K-space solar systems within `max_ly` Euclidean light-years of `origin_sys_id`
/// using SDE `galactic_pos_ly` coordinates (`feat:navigation.pochven-filaments`, `feat:navigation.pochven-wormholes`).
pub fn pochven_kspace_neighbors_within_ly(
    sde: &eve_sde::SdeRegistry,
    origin_sys_id: SolarSystemId,
    max_ly: f64,
) -> Vec<SolarSystemId> {
    let Some(origin_sys) = sde.solar_systems.get(&origin_sys_id) else {
        return Vec::new();
    };
    if origin_sys.galactic_pos_ly == [0.0; 3] {
        return Vec::new();
    }
    let origin_ly = DVec3::from_array(origin_sys.galactic_pos_ly);
    let mut out: Vec<SolarSystemId> = sde
        .solar_systems
        .values()
        .filter(|s| {
            s.solar_system_id != origin_sys_id
                && s.solar_system_id < 31_000_000
                && s.solar_system_id != 30_100_000
                && !matches!(
                    s.region_id,
                    POCHVEN_REGION_ID | 10_000_004 | 10_000_017 | 10_000_019 | 10_001_000
                )
                && s.galactic_pos_ly != [0.0; 3]
                && origin_ly.distance(DVec3::from_array(s.galactic_pos_ly)) <= max_ly
        })
        .map(|s| s.solar_system_id)
        .collect();
    out.sort_unstable();
    out
}

/// Returns a Pochven solar system within `max_ly` Euclidean light-years of K-space system `k_sys_id`,
/// or `None` if `k_sys_id` is outside Pochven home-region proximity.
pub fn nearest_pochven_system_within_ly(
    sde: &eve_sde::SdeRegistry,
    k_sys_id: SolarSystemId,
    max_ly: f64,
    seq: u32,
) -> Option<SolarSystemId> {
    let k_sys = sde.solar_systems.get(&k_sys_id)?;
    if k_sys.region_id == POCHVEN_REGION_ID
        || k_sys_id >= 31_000_000
        || k_sys_id == 30_100_000
        || k_sys.galactic_pos_ly == [0.0; 3]
    {
        return None;
    }
    let k_ly = DVec3::from_array(k_sys.galactic_pos_ly);
    let mut matches: Vec<SolarSystemId> = sde
        .solar_systems
        .values()
        .filter(|s| {
            s.region_id == POCHVEN_REGION_ID
                && s.galactic_pos_ly != [0.0; 3]
                && k_ly.distance(DVec3::from_array(s.galactic_pos_ly)) <= max_ly
        })
        .map(|s| s.solar_system_id)
        .collect();
    matches.sort_unstable();
    if matches.is_empty() {
        None
    } else {
        let idx = ((k_sys_id as usize).wrapping_add(seq as usize)) % matches.len();
        Some(matches[idx])
    }
}

/// Derives `(border_systems, internal_systems, home_systems)` in Pochven (`region_id == 10_000_070`)
/// directly from SDE constellation membership and stargate jump graph topology.
pub fn pochven_topology_pools(
    sde: &eve_sde::SdeRegistry,
) -> (Vec<SolarSystemId>, Vec<SolarSystemId>, Vec<SolarSystemId>) {
    let mut poch_const: BTreeMap<SolarSystemId, u32> = BTreeMap::new();
    for s in sde.solar_systems.values() {
        if s.region_id == POCHVEN_REGION_ID {
            poch_const.insert(s.solar_system_id, s.constellation_id);
        }
    }
    let mut adj: BTreeMap<SolarSystemId, BTreeSet<SolarSystemId>> = BTreeMap::new();
    for &sid in poch_const.keys() {
        adj.entry(sid).or_default();
    }
    for j in sde.jumps.values() {
        if poch_const.contains_key(&j.from_solar_system_id)
            && poch_const.contains_key(&j.to_solar_system_id)
        {
            adj.entry(j.from_solar_system_id)
                .or_default()
                .insert(j.to_solar_system_id);
            adj.entry(j.to_solar_system_id)
                .or_default()
                .insert(j.from_solar_system_id);
        }
    }
    let mut border = Vec::new();
    let mut home = Vec::new();
    let mut internal = Vec::new();
    for (&sid, &cid) in &poch_const {
        let neighbors = adj.get(&sid);
        let is_border = neighbors.is_some_and(|ns| {
            ns.iter()
                .any(|n| poch_const.get(n).is_some_and(|&nc| nc != cid))
        });
        let is_home = !is_border
            && neighbors.is_some_and(|ns| {
                ns.len() == 2
                    && ns
                        .iter()
                        .all(|n| adj.get(n).is_some_and(|n_adj| n_adj.len() == 3))
            });
        if is_border {
            border.push(sid);
        } else if is_home {
            home.push(sid);
        } else {
            internal.push(sid);
        }
    }
    (border, internal, home)
}

/// Resolves SDE-backed candidate destination systems for Pochven entry and exit filaments (`56065..=56081`).
pub fn resolve_pochven_filament_candidates(
    ctx: &ServerContext,
    fil_type_id: u32,
    old_sys: SolarSystemId,
    char_id: i64,
) -> Result<Vec<SolarSystemId>, BridgeRpcError> {
    let (border, internal, home) = pochven_topology_pools(&ctx.sde);
    let krai_systems = |krai_name: &str| -> Vec<SolarSystemId> {
        let mut v: Vec<SolarSystemId> = ctx
            .sde
            .solar_systems
            .values()
            .filter(|s| {
                s.region_id == POCHVEN_REGION_ID
                    && ctx
                        .sde
                        .constellations
                        .get(&s.constellation_id)
                        .is_some_and(|c| c.name.eq_ignore_ascii_case(krai_name))
            })
            .map(|s| s.solar_system_id)
            .collect();
        v.sort_unstable();
        v
    };
    let mut candidates: Vec<SolarSystemId> = match fil_type_id {
        // Glorification-1/5/15 'Devana' Filament -> Triglavian Minor Victory systems
        56_065..=56_067 => {
            let mut v: Vec<SolarSystemId> =
                crate::services::pve_special_sites::triglavian_minor_victory_systems()
                    .iter()
                    .copied()
                    .filter(|sid| ctx.sde.solar_systems.contains_key(sid))
                    .collect();
            v.sort_unstable();
            v
        }
        // Proximity-5/15 'Extraction' Filament -> K-space systems within <= 5.0 LY of Pochven origin
        56_068..=56_069 => pochven_kspace_neighbors_within_ly(&ctx.sde, old_sys, 5.0),
        // Cladistic-5/15 'Krai Perun' / 'Krai Veles' / 'Krai Svarog' Filaments
        56_070..=56_071 => krai_systems("Krai Perun"),
        56_072..=56_073 => krai_systems("Krai Veles"),
        56_074..=56_075 => krai_systems("Krai Svarog"),
        // Border-5/15 'Pochven' Filament -> 6 Pochven border systems
        56_076..=56_077 => border,
        // Internal-5/15 'Pochven' Filament -> 18 Pochven internal systems
        56_078..=56_079 => internal,
        // Home-5/15 'Pochven' Filament -> 3 Pochven clade home systems
        56_080..=56_081 => home.clone(),
        _ => border,
    };
    let trig_standing = ctx.db.with_snapshot(|s| {
        s.characters
            .get(&char_id)
            .and_then(|c| c.standings.get(&500_026).copied())
            .unwrap_or(0.0)
    });
    if trig_standing < 6.0 {
        if matches!(fil_type_id, 56_080..=56_081) {
            return Err(BridgeRpcError {
                code: "SystemCheck_JumpFailed_StandingsTooLow".into(),
                message: "Triglavian standings below 6.0".into(),
                client_error: None,
            });
        }
        candidates.retain(|s| !home.contains(s));
    }
    Ok(candidates)
}

pub fn pochven_static_wormholes(
    sde: &eve_sde::SdeRegistry,
    sys_id: SolarSystemId,
    seq: u32,
    now_unix: u64,
) -> Vec<CosmicSignatureRecord> {
    let k_neighbors = pochven_kspace_neighbors_within_ly(sde, sys_id, 5.0);
    let k_dest = if !k_neighbors.is_empty() {
        let idx = ((sys_id as usize).wrapping_mul(7).wrapping_add(seq as usize)) % k_neighbors.len();
        k_neighbors[idx]
    } else {
        let mut fallback: Vec<SolarSystemId> = sde
            .solar_systems
            .values()
            .filter(|s| s.solar_system_id < 31_000_000 && s.region_id != POCHVEN_REGION_ID)
            .map(|s| s.solar_system_id)
            .collect();
        fallback.sort_unstable();
        fallback
            .get(((sys_id as usize).wrapping_add(seq as usize)) % fallback.len().max(1))
            .copied()
            .unwrap_or_else(|| sde.solar_systems.keys().copied().next().unwrap_or(sys_id))
    };
    let mut c4_systems: Vec<SolarSystemId> = sde
        .solar_systems
        .values()
        .filter(|s| s.wormhole_class_id == Some(4))
        .map(|s| s.solar_system_id)
        .collect();
    c4_systems.sort_unstable();
    let c4_dest = if !c4_systems.is_empty() {
        let idx = ((sys_id as usize).wrapping_mul(11).wrapping_add(seq as usize)) % c4_systems.len();
        c4_systems[idx]
    } else {
        sde.solar_systems
            .values()
            .find(|s| s.wormhole_class_id.is_some())
            .map(|s| s.solar_system_id)
            .unwrap_or(sys_id)
    };
    let get_wh_attrs = |tid: u32| {
        sde.wormhole_types.get(&tid).map(|w| (
            w.max_stable_time_min as u64 * 60,
            w.max_stable_mass,
            w.max_jump_mass
        )).unwrap_or((43_200, 1_000_000_000.0, 410_000_000.0))
    };
    let (life_c729, mass_c729, jump_c729) = get_wh_attrs(56_026);
    let (life_r081, mass_r081, jump_r081) = get_wh_attrs(56_541);
    let pos_c729 = pochven_celestial_offset_position(sde, sys_id, seq);
    let pos_r081 = pochven_celestial_offset_position(sde, sys_id, seq.wrapping_add(1));
    vec![
        make_wh_sig(
            format!("PCH-{}", 100 + ((sys_id + seq * 19) % 900)),
            sys_id,
            "Wormhole C729".into(),
            pos_c729,
            56_026,
            k_dest,
            now_unix,
            life_c729,
            mass_c729,
            jump_c729,
        ),
        make_wh_sig(
            format!("PCW-{}", 200 + ((sys_id + seq * 23) % 700)),
            sys_id,
            "Wormhole R081".into(),
            pos_r081,
            56_541,
            c4_dest,
            now_unix,
            life_r081,
            mass_r081,
            jump_r081,
        ),
    ]
}

fn pochven_celestial_offset_position(
    sde: &eve_sde::SdeRegistry,
    sys_id: SolarSystemId,
    seed: u32,
) -> [f64; 3] {
    let celestials: Vec<_> = sde
        .celestials_in_system(sys_id)
        .into_iter()
        .filter(|c| c.position.length() < 1.0e14)
        .collect();
    if !celestials.is_empty() {
        let idx = (sys_id as usize).wrapping_add((seed as usize).wrapping_mul(7)) % celestials.len();
        let c = &celestials[idx];
        return [
            (c.position.x + 15_000.0) / 149_597_870_700.0,
            (c.position.y - 10_000.0) / 149_597_870_700.0,
            (c.position.z + 5_000.0) / 149_597_870_700.0,
        ];
    }
    let angle = ((sys_id.wrapping_mul(37).wrapping_add(seed.wrapping_mul(53)) % 360) as f64)
        .to_radians();
    [8.0 * angle.cos(), 1.5, 8.0 * angle.sin()]
}

fn build_pochven_guard_spawn(
    sde: &SdeRegistry,
    sys_id: SolarSystemId,
    gid: i64,
    npc_tid: u32,
    g_pos: DVec3,
    rng_seed: u64,
) -> (Ball, CombatState, SlimItemMeta, ExtendedNpcEntity) {
    let archetype =
        crate::services::combat_crimewatch::combat_npc_ai::derive_npc_archetype_from_sde(
            sde,
            npc_tid,
        );
    let (mut ball, cs, mut entity) =
        crate::combat::npc_ai_weapons_loot::build_specialized_npc_components_for_sde(
            sde, sys_id, gid, npc_tid, archetype, 0, g_pos, rng_seed,
        );
    let sde_t = sde.types.get(&npc_tid);
    if let Some(sde_t) = sde_t {
        if sde_t.mass > 0.0 {
            ball.mass = sde_t.mass;
        }
        if sde_t.radius > 0.0 {
            ball.radius = sde_t.radius;
        }
        if sde_t.faction_id.is_none() {
            entity.faction_id = match npc_tid {
                48_087 | 48_092 => 500_026,
                47_876 => 500_025,
                48_245 => 500_005,
                _ => 500_024,
            };
        }
    }
    let fac_owner: i64 = if entity.faction_id > 0 {
        entity.faction_id as i64
    } else {
        500_024
    };
    let guard_meta = SlimItemMeta {
        group_id: sde_t.map(|t| t.group_id).unwrap_or(0),
        category_id: sde_t.map(|t| t.category_id).unwrap_or(11),
        owner_id: fac_owner,
        char_id: None,
        corp_id: crate::services::combat_crimewatch::combat_npc_ai::resolve_npc_corp_id_for_sde_faction(
            sde,
            fac_owner,
        ),
        alliance_id: -1,
        security_status: -1.0,
        is_cloaked: false,
        name: sde_t.map(|t| t.name.clone()).filter(|n| !n.is_empty()),
        ..Default::default()
    };
    (ball, cs, guard_meta, entity)
}

pub(crate) fn hydrate_pochven_wormholes_in_activation(
    target: &mut ActivationBallSink<'_, '_>,
    sde: &Arc<SdeRegistry>,
    db: &Arc<WorldRepository>,
    combat_ephemeral: &Arc<RankedRwLock<CombatRuntimeState, RANK_LEAF>>,
) {
    if !target.db_read_safe() {
        return;
    }
    let sys_id = target.solar_system_id();
    let now = target.now_unix_secs();
    let is_pochven_sys = sde
        .solar_systems
        .get(&sys_id)
        .is_some_and(|s| s.region_id == POCHVEN_REGION_ID);
    let (sigs, destroyed_guards): (Vec<CosmicSignatureRecord>, BTreeMap<i64, BTreeSet<i64>>) = db
        .with_snapshot(|snap| {
            let sigs = snap
                .cosmic_signatures
                .get(&sys_id)
                .into_iter()
                .flatten()
                .filter(|s| {
                    !s.collapsed
                        && (s.lifetime_seconds == 0
                            || now < s.created_unix.saturating_add(s.lifetime_seconds))
                        && s.sig_group == "Wormhole"
                        && (is_pochven_sys
                            || (s.signature_id.starts_with("K162-")
                                && (is_pochven_wormhole(sde, s)
                                    || s.signature_id.starts_with("K162-PCH-")
                                    || s.signature_id.starts_with("K162-PCW-"))))
                })
                .cloned()
                .collect();
            let destroyed = load_pochven_wh_destroyed_guards(snap);
            (sigs, destroyed)
        });
    if sigs.is_empty() {
        return;
    }
    let mut candidate_entities: Vec<(i64, ExtendedNpcEntity)> = Vec::new();
    for s in &sigs {
        let is_pochven_side = !s.signature_id.starts_with("K162-") && is_pochven_sys;
        let (anchor_id, wh_type_id) = if s.signature_id.starts_with("K162-") {
            (
                wormhole_exit_item_id_for_signature(
                    sys_id,
                    s.signature_id.trim_start_matches("K162-"),
                ),
                s.wormhole_type_id.unwrap_or(26_272),
            )
        } else {
            (
                wormhole_item_id_for_signature(sys_id, &s.signature_id),
                s.wormhole_type_id.unwrap_or(56_026),
            )
        };
        let wh_pos = pochven_wormhole_ball_position(sde, s);
        if !target.has_ball(anchor_id) {
            target.spawn_ball(Ball {
                id: anchor_id,
                type_id: wh_type_id,
                position: wh_pos,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: s.remaining_mass_kg.max(1.0),
                radius: 1500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            });
        }
        let guard_types: &[u32] = if is_pochven_side {
            &[48_087, 47_958, 56_337, 56_328, 56_319, 47_876]
        } else {
            &[48_087, 48_092]
        };
        let destroyed_for_anchor = destroyed_guards.get(&anchor_id);
        for (idx, &npc_tid) in guard_types.iter().enumerate() {
            let gid = anchor_id.saturating_add(10 + idx as i64);
            if destroyed_for_anchor.is_some_and(|set| set.contains(&gid)) {
                continue;
            }
            let g_pos = wh_pos + DVec3::new(2_000.0 + (idx as f64) * 1_500.0, 0.0, 0.0);
            let rng_seed = gid.unsigned_abs() ^ (u64::from(npc_tid) << 32);
            let (ball, cs, guard_meta, entity) =
                build_pochven_guard_spawn(sde, sys_id, gid, npc_tid, g_pos, rng_seed);
            if !target.has_ball(gid) {
                target.spawn_ball_with_meta(ball, cs, guard_meta);
            }
            candidate_entities.push((gid, entity));
        }
    }
    if candidate_entities.is_empty() {
        return;
    }
    let db_cl = Arc::clone(db);
    let combat_cl = Arc::clone(combat_ephemeral);
    target.stage_post_commit(move || {
        crate::services::combat_crimewatch::with_mut_combat_runtime_with_locks(
            &db_cl,
            combat_cl.as_ref(),
            |rt| {
                for (gid, entity) in candidate_entities {
                    rt.npc_entities.entry(gid).or_insert(entity);
                }
            },
        );
    });
}

pub async fn ensure_pochven_side_guards(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    anchor_id: i64,
    wh_pos: DVec3,
    is_pochven_side: bool,
) -> Vec<i64> {
    // Only populate guard NPCs when the target solar system is already active;
    // cold systems materialize wormholes and guards when a pilot enters.
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return Vec::new();
    };
    let destroyed_for_anchor: BTreeSet<i64> = ctx.db.with_snapshot(|snap| {
        load_pochven_wh_destroyed_guards(snap)
            .remove(&anchor_id)
            .unwrap_or_default()
    });
    let guard_types: &[u32] = if is_pochven_side {
        &[48_087, 47_958, 56_337, 56_328, 56_319, 47_876]
    } else {
        &[48_087, 48_092]
    };
    let mut guard_ids = Vec::with_capacity(guard_types.len());
    for (idx, &npc_tid) in guard_types.iter().enumerate() {
        let gid = anchor_id.saturating_add(10 + idx as i64);
        if destroyed_for_anchor.contains(&gid) {
            continue;
        }
        guard_ids.push(gid);
        if sys_handle
            .get_ball_snapshot(gid)
            .await
            .ok()
            .flatten()
            .is_some()
        {
            continue;
        }
        let g_pos = wh_pos + DVec3::new(2_000.0 + (idx as f64) * 1_500.0, 0.0, 0.0);
        let rng_seed = ctx
            .combat_rng_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ^ (u64::from(npc_tid) << 32);
        let (ball, cs, guard_meta, entity) =
            build_pochven_guard_spawn(&ctx.sde, sys_id, gid, npc_tid, g_pos, rng_seed);
        let _ = sys_handle.spawn_ball_with_meta(ball, cs, guard_meta).await;
        crate::services::combat_crimewatch::with_mut_combat_runtime(ctx, |rt| {
            rt.npc_entities.insert(gid, entity);
        });
    }
    guard_ids
}

pub async fn open_pochven_wormhole_and_spawn_guards(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    sig: &CosmicSignatureRecord,
    wh_item_id: i64,
) -> (DVec3, Vec<i64>) {
    let wh_pos = pochven_wormhole_ball_position(&ctx.sde, sig);
    if sig.collapsed {
        return (wh_pos, Vec::new());
    }
    let is_pochven_side = ctx.sde.solar_systems.get(&sys_id).map(|s| s.region_id) == Some(10_000_070);
    // Avoid waking unvisited solar systems when probing/opening wormhole geometry.
    let Some(sys_handle) = ctx.systems.get_handle(sys_id) else {
        return (wh_pos, Vec::new());
    };
    if sys_handle
        .get_ball_snapshot(wh_item_id)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        let _ = sys_handle
            .spawn_ball(Ball {
                id: wh_item_id,
                type_id: sig.wormhole_type_id.unwrap_or(56_026),
                position: wh_pos,
                velocity: DVec3::ZERO,
                max_velocity: 0.0,
                inertia: 1.0,
                mass: sig.remaining_mass_kg.max(1.0),
                radius: 1500.0,
                speed_fraction: 0.0,
                mode: MovementMode::Rigid,
            })
            .await;
    }
    if is_pochven_side {
        if let Some(dest_sys) = sig.destination_system_id {
            let exit_id = wormhole_exit_item_id_for_signature(dest_sys, &sig.signature_id);
            let (exit_sig_pos, _) = pick_system_celestial_position(ctx, dest_sys, (wh_item_id as u32).wrapping_add(1));
            let k162_sig_id = format!("K162-{}", sig.signature_id);
            let mut added_k162: Vec<CosmicSignatureRecord> = Vec::new();
            ctx.db.with_mut_snapshot(|snap| {
                let d_list = snap.cosmic_signatures.entry(dest_sys).or_default();
                if !d_list.iter().any(|s| s.signature_id == k162_sig_id) {
                    let rec = CosmicSignatureRecord {
                        signature_id: k162_sig_id,
                        solar_system_id: dest_sys,
                        sig_group: "Wormhole".into(),
                        type_name: "Unstable Wormhole (K162)".into(),
                        position: exit_sig_pos,
                        signal_strength: 0.0,
                        wormhole_type_id: Some(26_272),
                        destination_system_id: Some(sys_id),
                        created_unix: sig.created_unix,
                        lifetime_seconds: sig.lifetime_seconds,
                        max_mass_kg: sig.max_mass_kg,
                        remaining_mass_kg: sig.remaining_mass_kg,
                        max_jump_mass_kg: sig.max_jump_mass_kg,
                        collapsed: false,
                    };
                    added_k162.push(rec.clone());
                    d_list.push(rec);
                }
            });
            if !added_k162.is_empty() {
                crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
                    ctx,
                    dest_sys,
                    &added_k162,
                    &[],
                );
            }
            let exit_ball_pos = DVec3::from_array(exit_sig_pos) + DVec3::new(30_000.0, 0.0, 0.0);
            // Persist the K162 signature in DB even when `dest_sys` is cold, and only
            // materialize the exit wormhole ball and K-space guards if `dest_sys` is live.
            if let Some(dest_handle) = ctx.systems.get_handle(dest_sys) {
                if dest_handle
                    .get_ball_snapshot(exit_id)
                    .await
                    .ok()
                    .flatten()
                    .is_none()
                {
                    let _ = dest_handle
                        .spawn_ball(Ball {
                            id: exit_id,
                            type_id: 26_272,
                            position: exit_ball_pos,
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: sig.remaining_mass_kg.max(1.0),
                            radius: 1500.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Rigid,
                        })
                        .await;
                }
                let _ = ensure_pochven_side_guards(ctx, dest_sys, exit_id, exit_ball_pos, false).await;
            }
        }
    }
    let guard_ids = ensure_pochven_side_guards(ctx, sys_id, wh_item_id, wh_pos, is_pochven_side).await;
    (wh_pos, guard_ids)
}

#[cfg(test)] #[path = "space_pochven_wormholes_tests.rs"]
mod space_pochven_wormholes_tests;

#[path = "space_pochven_wormholes_cov_unit_tests.rs"]
#[cfg(test)]
mod space_pochven_wormholes_cov_unit_tests;


