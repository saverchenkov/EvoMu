//! Wormhole profiles, cosmic signatures/anomalies, cosmic wormhole jumps, and `scanMgr` probe scanning re-exports.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use crate::services::space_destiny::{record_session_change_timer, wormhole_item_id_for_signature};
pub use crate::services::wormhole_lifecycle_ops::*;
use eve_db::types::{CosmicAnomalyRecord, CosmicSignatureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};
use eve_sde::SolarSystemId;
use glam::DVec3;

#[path = "space_probe_scanning.rs"]
pub mod space_probe_scanning;
pub use space_probe_scanning::*;

const BEYONCE_SVC: &str = "beyonce";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WormholeBuckets {
    pub destination_class: &'static str,
    pub max_ship_size: &'static str,
    pub lifetime_bucket: &'static str,
    pub mass_stability_bucket: &'static str,
    pub lifetime_description: &'static str,
    pub mass_stability_description: &'static str,
}

// parity: feat:wormholes.mass-reduction-and-destabilization, feat:wormholes.lifetime-decay-stages, feat:navigation.wormhole-info-buckets
pub fn derive_wormhole_buckets(wh: &CosmicSignatureRecord, now_unix: u64, sde: &eve_sde::SdeRegistry) -> WormholeBuckets {
    derive_wormhole_buckets_for_type(
        wh.wormhole_type_id, wh.destination_system_id.unwrap_or(0), wh.max_jump_mass_kg,
        wh.remaining_mass_kg, wh.max_mass_kg, wh.created_unix, wh.lifetime_seconds, wh.collapsed, now_unix, sde,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn derive_wormhole_buckets_raw(
    dest_sys: u32, max_jump_mass_kg: f64, remaining_mass_kg: f64, max_mass_kg: f64,
    created_unix: u64, lifetime_seconds: u64, collapsed: bool, now_unix: u64, sde: &eve_sde::SdeRegistry,
) -> WormholeBuckets {
    derive_wormhole_buckets_for_type(
        None, dest_sys, max_jump_mass_kg, remaining_mass_kg, max_mass_kg, created_unix, lifetime_seconds, collapsed, now_unix, sde,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn derive_wormhole_buckets_for_type(
    wh_type_id: Option<u32>, dest_sys: u32, max_jump_mass_kg: f64, remaining_mass_kg: f64, max_mass_kg: f64,
    created_unix: u64, lifetime_seconds: u64, collapsed: bool, now_unix: u64, sde: &eve_sde::SdeRegistry,
) -> WormholeBuckets {
    let wh_type = wh_type_id.and_then(|tid| sde.wormhole_types.get(&tid));
    let eff_jump_mass = if max_jump_mass_kg > 0.0 { max_jump_mass_kg } else { wh_type.map(|w| w.max_jump_mass).unwrap_or(0.0) };
    let eff_max_mass = if max_mass_kg > 0.0 { max_mass_kg } else { wh_type.map(|w| w.max_stable_mass).unwrap_or(0.0) };
    let eff_lifetime = if lifetime_seconds > 0 { lifetime_seconds } else { wh_type.map(|w| (w.max_stable_time_min * 60.0) as u64).unwrap_or(0) };

    let wh_class_id = sde
        .solar_systems
        .get(&dest_sys)
        .and_then(|s| {
            s.wormhole_class_id.or_else(|| {
                sde.constellations
                    .get(&s.constellation_id)
                    .and_then(|c| c.wormhole_class_id)
                    .or_else(|| sde.regions.get(&s.region_id).and_then(|r| r.wormhole_class_id))
            })
        })
        .or_else(|| wh_type.map(|w| w.target_system_class).filter(|&c| c > 0));

    // DERIVED: Destination classification resolved from SDE solar system/constellation/region wormholeClassID or sde_wormhole_types.target_system_class
    let dest_class = match wh_class_id {
        Some(12) => "Thera",
        Some(14..=18) => "Drifter",
        Some(25) => "Triglavian",
        Some(1..=3 | 13) => "C1-3",
        Some(4..=5) => "C4-5",
        Some(6) => "C6",
        Some(7) => "High-Sec",
        Some(8) => "Low-Sec",
        Some(9..=11) => "Null-Sec",
        _ => {
            let sec = sde.solar_systems.get(&dest_sys).map(|s| s.security_status).unwrap_or(0.0);
            if sec >= 0.45 { "High-Sec" } else if sec > 0.0 { "Low-Sec" } else { "Null-Sec" }
        }
    };

    // DERIVED: Ship size category bucket thresholds derived from sde_wormhole_types.max_jump_mass (5M, 62M, 375M/410M, 1B/2B kg)
    let max_ship_size = if eff_jump_mass > 0.0 && eff_jump_mass <= 20_000_000.0 {
        "Small"
    } else if eff_jump_mass > 0.0 && eff_jump_mass <= 62_000_000.0 {
        "Medium"
    } else if eff_jump_mass > 0.0 && eff_jump_mass <= 500_000_000.0 {
        "Large"
    } else if eff_jump_mass > 500_000_000.0 {
        "Extra Large"
    } else {
        "Large"
    };

    // DERIVED: Lifetime stage bucket intervals derived from elapsed time against sde_wormhole_types.max_stable_time_min
    let elapsed = now_unix.saturating_sub(created_unix);
    let remaining_seconds = eff_lifetime.saturating_sub(elapsed);
    let lifetime_bucket = if collapsed || eff_lifetime == 0 || elapsed >= eff_lifetime || remaining_seconds == 0 {
        "expired"
    } else if remaining_seconds < 3_600 {
        "<1h"
    } else if remaining_seconds < 4 * 3_600 {
        "<4h"
    } else if remaining_seconds <= 24 * 3_600 {
        "<1 day"
    } else {
        ">1 day"
    };

    // Show-info lifetime strings for the 3 canonical remaining-lifetime bands (>24h, 4h-24h, <4h).
    let lifetime_description = if remaining_seconds > 24 * 3_600 && !collapsed {
        "This wormhole has not yet begun its natural cycle of decay and is not likely to disappear for some time"
    } else if remaining_seconds >= 4 * 3_600 && !collapsed {
        "This wormhole is beginning to decay, and probably won't last another day"
    } else {
        "This wormhole is reaching the end of its natural lifetime and is likely to collapse very soon"
    };

    // DERIVED: Mass stability bucket threshold derived from remaining_mass_kg / sde_wormhole_types.max_stable_mass
    let mass_ratio = if eff_max_mass > 0.0 { remaining_mass_kg / eff_max_mass } else { 0.0 };
    let (mass_stability_bucket, mass_stability_description) = if remaining_mass_kg <= 0.0 || mass_ratio < 0.10 {
        ("<10%", "This wormhole has had its stability critically disrupted by the mass of numerous ships passing through and is on the verge of collapse.")
    } else if mass_ratio < 0.50 {
        ("<50%", "This wormhole has had its stability reduced by ships passing through it, but not to a critical degree yet.")
    } else {
        (">50%", "This wormhole has not yet had its stability significantly disrupted by ships passing through it.")
    };

    WormholeBuckets {
        destination_class: dest_class,
        max_ship_size,
        lifetime_bucket,
        mass_stability_bucket,
        lifetime_description,
        mass_stability_description,
    }
}

pub use super::space_pochven_wormholes::{is_pochven_wormhole, pochven_wormhole_ball_position};

/// Returns `true` when `sig_id` originates from a cross-system mirror (`K162-*`),
/// special site (`DNG-*`), phased asteroid field (`PHS-*`), or lazy wake exploration seeding
/// (`DED-*`, `DSG-*`, `GHO-*`, `SLC-*`, `DAT-<sys_id>`, `REL-<sys_id>`) rather than
/// `ensure_system_signatures_and_anomalies`.
pub(crate) fn is_non_scan_mgr_signature(sig_id: &str, sys_id: SolarSystemId) -> bool {
    sig_id.starts_with("K162-")
        || sig_id.starts_with("DNG-")
        || sig_id.starts_with("PHS-")
        || sig_id.starts_with("DED-")
        || sig_id.starts_with("DSG-")
        || sig_id.starts_with("GHO-")
        || sig_id.starts_with("SLC-")
        || sig_id
            .strip_prefix("DAT-")
            .or_else(|| sig_id.strip_prefix("REL-"))
            .is_some_and(|rest| {
                rest.split('-')
                    .next()
                    .and_then(|head| head.parse::<SolarSystemId>().ok())
                    == Some(sys_id)
            })
}

pub async fn ensure_system_signatures_and_anomalies(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
) -> (Vec<CosmicSignatureRecord>, Vec<CosmicAnomalyRecord>) {
    let now_unix = ctx.now_unix();
    let mut expired_balls_to_despawn: Vec<(SolarSystemId, i64)> = Vec::new();
    let mut expired_sig_ids: Vec<String> = Vec::new();
    let mut collapsed_mirror_deltas: Vec<(SolarSystemId, String)> = Vec::new();
    let mut added_sigs: Vec<CosmicSignatureRecord> = Vec::new();
    let mut expired_anom_ids: Vec<String> = Vec::new();
    let is_drifter_sys = is_drifter_system(sys_id);
    let sys_wh_class = system_wormhole_profile_sde(&ctx.sde, sys_id).0;
    let (sigs, anomalies, materialized_exits) = ctx
        .db
        .try_with_mut_snapshot(|snap| {
            let mut freshly_seeded_drifter: Option<Vec<CosmicSignatureRecord>> = None;
            let was_non_empty = snap
                .cosmic_signatures
                .get(&sys_id)
                .is_some_and(|existing| !existing.is_empty());
            let needs_seed = match snap.cosmic_signatures.get(&sys_id) {
                None => true,
                Some(existing) => {
                    existing.is_empty()
                        || existing
                            .iter()
                            .all(|s| is_non_scan_mgr_signature(&s.signature_id, sys_id))
                }
            };
            let list = snap.cosmic_signatures.entry(sys_id).or_default();
            let mut reseeded_sigs: Vec<CosmicSignatureRecord> = Vec::new();
            if needs_seed {
                let mut v = static_wormhole_template(ctx, sys_id, now_unix, 0);
                if is_drifter_sys {
                    freshly_seeded_drifter = Some(v.clone());
                } else {
                    v.extend([
                        make_site_sig(
                            format!("REL-{}", 200 + (sys_id % 700)),
                            sys_id,
                            "Relic Site",
                            "Ruined Sansha Relic Site",
                            [-8.0, 1.0, 15.0],
                            now_unix,
                        ),
                        make_site_sig(
                            format!("DAT-{}", 300 + (sys_id % 600)),
                            sys_id,
                            "Data Site",
                            "Local Information Repository",
                            [5.0, -11.0, 3.0],
                            now_unix,
                        ),
                        make_site_sig(
                            format!("CBT-{}", 400 + (sys_id % 500)),
                            sys_id,
                            "Combat Site",
                            "Pirate Fleet Base",
                            [-14.0, 0.0, -8.0],
                            now_unix,
                        ),
                        make_site_sig(
                            format!("GAS-{}", 500 + (sys_id % 400)),
                            sys_id,
                            "Gas Site",
                            "Amber Cytoserocin Nebula",
                            [9.0, -4.0, 7.0],
                            now_unix,
                        ),
                        make_site_sig(
                            format!("ORE-{}", 600 + (sys_id % 300)),
                            sys_id,
                            "Ore Site",
                            "Rare Ore Site (Jaspet & Hemorphite)",
                            [-11.0, 6.0, -13.0],
                            now_unix,
                        ),
                    ]);
                }
                if was_non_empty {
                    reseeded_sigs = v.clone();
                }
                list.extend(v);
            }

            let mut spawned_replacements = Vec::new();
            let mut collapsed_parents = Vec::new();
            let base_len = list.len() as u32;
            for (idx, sig) in list.iter_mut().enumerate() {
                if !sig.collapsed
                    && sig.lifetime_seconds > 0
                    && now_unix >= sig.created_unix.saturating_add(sig.lifetime_seconds)
                {
                    sig.collapsed = true;
                    expired_sig_ids.push(sig.signature_id.clone());
                    if sig.sig_group == "Wormhole" {
                        let ent_id = wormhole_item_id_for_signature(sys_id, &sig.signature_id);
                        expired_balls_to_despawn.push((sys_id, ent_id));
                        if let Some(dest_sys) = sig.destination_system_id {
                            let exit_id =
                                wormhole_exit_item_id_for_signature(dest_sys, &sig.signature_id);
                            expired_balls_to_despawn.push((dest_sys, exit_id));
                            collapsed_mirror_deltas
                                .push((dest_sys, format!("K162-{}", sig.signature_id)));
                        }
                        collapsed_parents.push(sig.clone());
                        if let Some(rep) = build_static_replacement_wormhole(
                            ctx,
                            sys_id,
                            sig,
                            now_unix,
                            base_len + (idx as u32) + 1,
                        ) {
                            spawned_replacements.push(rep);
                        }
                    }
                }
            }
            added_sigs = reseeded_sigs;
            added_sigs.extend(spawned_replacements.clone());
            list.extend(spawned_replacements);
            let sigs_clone = list.clone();

            for parent in &collapsed_parents {
                sync_k162_mirror_in_snap(snap, parent);
            }
            if !collapsed_parents.is_empty() {
                let mut prune_anchors = Vec::with_capacity(collapsed_parents.len() * 2);
                for parent in &collapsed_parents {
                    if let Some(orig_id) = parent.signature_id.strip_prefix("K162-") {
                        prune_anchors.push(wormhole_exit_item_id_for_signature(sys_id, orig_id));
                        if let Some(dest_sys) = parent.destination_system_id {
                            prune_anchors.push(wormhole_item_id_for_signature(dest_sys, orig_id));
                        }
                    } else {
                        prune_anchors.push(wormhole_item_id_for_signature(sys_id, &parent.signature_id));
                        if let Some(dest_sys) = parent.destination_system_id {
                            prune_anchors.push(wormhole_exit_item_id_for_signature(
                                dest_sys,
                                &parent.signature_id,
                            ));
                        }
                    }
                }
                super::space_pochven_wormholes::prune_pochven_wh_destroyed_guards_in_snap(
                    snap,
                    &prune_anchors,
                );
            }
            if let Some(drifter_v) = freshly_seeded_drifter {
                seed_drifter_kspace_beacons_in_snap(ctx, snap, sys_id, &drifter_v);
            }

            let mut mat_exits = std::collections::HashMap::new();
            for sig in &sigs_clone {
                if sig.sig_group == "Wormhole"
                    && !sig.collapsed
                    && !sig.signature_id.starts_with("K162-")
                {
                    if let Some(d_sys) = sig.destination_system_id {
                        let k162_id = format!("K162-{}", sig.signature_id);
                        if let Some(k_rec) = snap
                            .cosmic_signatures
                            .get(&d_sys)
                            .and_then(|l| l.iter().find(|s| s.signature_id == k162_id && !s.collapsed))
                        {
                            mat_exits.insert(
                                sig.signature_id.clone(),
                                (
                                    pochven_wormhole_ball_position(&ctx.sde, k_rec),
                                    k_rec.wormhole_type_id.unwrap_or(26_272),
                                ),
                            );
                        }
                    }
                }
            }

            let anoms = if let Some(anom_list) = snap.cosmic_anomalies.get_mut(&sys_id) {
                for anom in anom_list.iter_mut() {
                    if !anom.cleared
                        && anom.lifetime_seconds > 0
                        && now_unix >= anom.created_unix.saturating_add(anom.lifetime_seconds)
                    {
                        anom.cleared = true;
                        expired_anom_ids.push(anom.anomaly_id.clone());
                    }
                }
                anom_list.clone()
            } else {
                Vec::new()
            };
            Ok::<_, std::convert::Infallible>((sigs_clone, anoms, mat_exits))
        })
        .unwrap();

    crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
        ctx,
        sys_id,
        &added_sigs,
        &expired_sig_ids,
    );
    for (m_sys, m_sig_id) in collapsed_mirror_deltas {
        crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
            ctx,
            m_sys,
            &[],
            &[m_sig_id],
        );
    }
    crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_anomaly_delta(
        ctx,
        sys_id,
        &[],
        &expired_anom_ids,
    );

    for (b_sys, b_id) in expired_balls_to_despawn {
        if let Some(h) = ctx.systems.get_handle(b_sys) {
            let _ = h.remove_ball(b_id).await;
        }
    }

    let is_pochven_sys =
        ctx.sde.solar_systems.get(&sys_id).map(|s| s.region_id) == Some(10_000_070);
    if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
        for sig in &sigs {
            if sig.sig_group == "Wormhole" && !sig.collapsed {
                let wh_item_id = wormhole_item_id_for_signature(sys_id, &sig.signature_id);
                let ball_pos = pochven_wormhole_ball_position(&ctx.sde, sig);
                let (_, wh_size, _, wh_age, _) = compute_wormhole_stages_with_sde(sig, now_unix, Some(&ctx.sde));
                let _ = sys_handle
                    .set_ball_wormhole_stages(wh_item_id, wh_age, wh_size)
                    .await;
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
                            type_id: sig.wormhole_type_id.unwrap_or(26272),
                            position: ball_pos,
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
                if is_pochven_wormhole(&ctx.sde, sig) {
                    if is_pochven_sys && sig.signal_strength >= 1.0 {
                        let _ = super::space_pochven_wormholes::open_pochven_wormhole_and_spawn_guards(
                            ctx,
                            sys_id,
                            sig,
                            wh_item_id,
                        )
                        .await;
                    } else {
                        let _ = super::space_pochven_wormholes::ensure_pochven_side_guards(
                            ctx,
                            sys_id,
                            wh_item_id,
                            ball_pos,
                            is_pochven_sys,
                        )
                        .await;
                    }
                }
                if sys_wh_class == 0 && is_drifter_wormhole(&ctx.sde, sig) {
                    let _ =
                        ensure_drifter_kspace_guards(ctx, sys_id, sig, wh_item_id, ball_pos).await;
                }
                // Destination K162 exit balls materialize once a ship first jumps through,
                // when remaining lifetime drops below 15h (54,000 s), when a Pochven wormhole
                // is scanned to 1.0 from Pochven, or for Drifter K-space beacons.
                if !sig.signature_id.starts_with("K162-") {
                    if let Some(&(exit_pos, exit_type_id)) = materialized_exits.get(&sig.signature_id) {
                        if let Some(dest_sys) = sig.destination_system_id {
                            let exit_id =
                                wormhole_exit_item_id_for_signature(dest_sys, &sig.signature_id);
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
                                            type_id: exit_type_id,
                                            position: exit_pos,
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
                            }
                        }
                    }
                }
            }
        }
    }

    (sigs, anomalies)
}

async fn sweep_expired_wormholes(
    ctx: &ServerContext,
    filter_sys: Option<SolarSystemId>,
    now_unix: u64,
) {
    let has_work = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures.iter().any(|(&sys_id, list)| {
            list.iter().any(|sig| {
                let matches_scope = filter_sys.is_none_or(|t| {
                    sys_id == t || sig.destination_system_id == Some(t)
                });
                matches_scope
                    && sig.sig_group == "Wormhole"
                    && !sig.collapsed
                    && sig.lifetime_seconds > 0
                    && (now_unix >= sig.created_unix.saturating_add(sig.lifetime_seconds)
                        || (!is_pochven_wormhole(&ctx.sde, sig)
                            && should_materialize_k162_by_lifetime(sig, now_unix)
                            && sig.destination_system_id.is_some_and(|d| {
                                !is_k162_materialized_in_snap(snap, d, &sig.signature_id)
                            })))
            })
        })
    });
    if !has_work {
        return;
    }

    let mut expired_balls_to_despawn: Vec<(SolarSystemId, i64)> = Vec::new();
    let mut new_wormholes_to_spawn: Vec<(SolarSystemId, CosmicSignatureRecord)> = Vec::new();
    let mut k162_to_materialize: Vec<(SolarSystemId, i64, CosmicSignatureRecord, DVec3)> =
        Vec::new();
    let mut collapsed_parents: Vec<CosmicSignatureRecord> = Vec::new();
    let mut parents_to_materialize_k162: Vec<CosmicSignatureRecord> = Vec::new();
    let mut sig_deltas: Vec<(SolarSystemId, Vec<CosmicSignatureRecord>, Vec<String>)> = Vec::new();

    ctx.db.with_mut_snapshot(|snap| {
        let sys_ids: Vec<SolarSystemId> = snap.cosmic_signatures.keys().copied().collect();
        for sys_id in sys_ids {
            let Some(list) = snap.cosmic_signatures.get_mut(&sys_id) else {
                continue;
            };
            let mut spawned_replacements = Vec::new();
            let mut removed_ids = Vec::new();
            let base_len = list.len() as u32;
            for (idx, sig) in list.iter_mut().enumerate() {
                let matches_scope = filter_sys.is_none_or(|t| {
                    sys_id == t || sig.destination_system_id == Some(t)
                });
                if matches_scope
                    && sig.sig_group == "Wormhole"
                    && !sig.collapsed
                    && !sig.signature_id.starts_with("K162-")
                    && sig.lifetime_seconds > 0
                    && now_unix >= sig.created_unix.saturating_add(sig.lifetime_seconds)
                {
                    sig.collapsed = true;
                    removed_ids.push(sig.signature_id.clone());
                    let ent_id = wormhole_item_id_for_signature(sys_id, &sig.signature_id);
                    expired_balls_to_despawn.push((sys_id, ent_id));
                    if let Some(dest_sys) = sig.destination_system_id {
                        let exit_id =
                            wormhole_exit_item_id_for_signature(dest_sys, &sig.signature_id);
                        expired_balls_to_despawn.push((dest_sys, exit_id));
                        sig_deltas.push((
                            dest_sys,
                            Vec::new(),
                            vec![format!("K162-{}", sig.signature_id)],
                        ));
                    }
                    collapsed_parents.push(sig.clone());
                    if let Some(rep) = build_static_replacement_wormhole(
                        ctx,
                        sys_id,
                        sig,
                        now_unix,
                        base_len + (idx as u32) + 1,
                    ) {
                        new_wormholes_to_spawn.push((sys_id, rep.clone()));
                        spawned_replacements.push(rep);
                    }
                } else if matches_scope
                    && sig.sig_group == "Wormhole"
                    && !sig.collapsed
                    && sig.signature_id.starts_with("K162-")
                    && sig.lifetime_seconds > 0
                    && now_unix >= sig.created_unix.saturating_add(sig.lifetime_seconds)
                {
                    sig.collapsed = true;
                    removed_ids.push(sig.signature_id.clone());
                    let orig_id = sig.signature_id.trim_start_matches("K162-");
                    let exit_id = wormhole_exit_item_id_for_signature(sys_id, orig_id);
                    expired_balls_to_despawn.push((sys_id, exit_id));
                } else if matches_scope
                    && !is_pochven_wormhole(&ctx.sde, sig)
                    && should_materialize_k162_by_lifetime(sig, now_unix)
                {
                    parents_to_materialize_k162.push(sig.clone());
                }
            }
            if !spawned_replacements.is_empty() || !removed_ids.is_empty() {
                sig_deltas.push((sys_id, spawned_replacements.clone(), removed_ids));
            }
            list.extend(spawned_replacements);
        }
        for parent in &collapsed_parents {
            sync_k162_mirror_in_snap(snap, parent);
        }
        if !expired_balls_to_despawn.is_empty() {
            let prune_anchors: Vec<i64> = expired_balls_to_despawn
                .iter()
                .map(|&(_, anchor_id)| anchor_id)
                .collect();
            super::space_pochven_wormholes::prune_pochven_wh_destroyed_guards_in_snap(
                snap,
                &prune_anchors,
            );
        }
        for parent in &parents_to_materialize_k162 {
            if let Some(dest_sys) = parent.destination_system_id {
                if let Some((k_exit_id, k_rec, k_pos)) =
                    materialize_k162_exit_in_snap(ctx, snap, parent, dest_sys)
                {
                    sig_deltas.push((dest_sys, vec![k_rec.clone()], Vec::new()));
                    k162_to_materialize.push((dest_sys, k_exit_id, k_rec, k_pos));
                }
            }
        }
    });

    for (d_sys, added, removed) in sig_deltas {
        crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
            ctx, d_sys, &added, &removed,
        );
    }
    for (b_sys, b_id) in expired_balls_to_despawn {
        if let Some(h) = ctx.systems.get_handle(b_sys) {
            let _ = h.remove_ball(b_id).await;
        }
    }
    for (d_sys, k_exit_id, k_rec, k_pos) in k162_to_materialize {
        if let Some(dh) = ctx.systems.get_handle(d_sys) {
            if dh.get_ball_snapshot(k_exit_id).await.ok().flatten().is_none() {
                let _ = dh
                    .spawn_ball(Ball {
                        id: k_exit_id,
                        type_id: k_rec.wormhole_type_id.unwrap_or(26_272),
                        position: k_pos,
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: k_rec.remaining_mass_kg.max(1.0),
                        radius: 1500.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Rigid,
                    })
                    .await;
            }
        }
    }
    for (sys_id, rep) in new_wormholes_to_spawn {
        if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
            let new_wh_id = wormhole_item_id_for_signature(sys_id, &rep.signature_id);
            let wh_pos = super::space_pochven_wormholes::pochven_wormhole_ball_position(&ctx.sde, &rep);
            let _ = sys_handle
                .spawn_ball(Ball {
                    id: new_wh_id,
                    type_id: rep.wormhole_type_id.unwrap_or(26272),
                    position: wh_pos,
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: rep.remaining_mass_kg.max(1.0),
                    radius: 1500.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Rigid,
                })
                .await;
        }
    }
}

/// SystemActor periodic step wormhole expiry sweep for `sys_id` (`feat:wormholes.lifetime-decay-stages`).
pub async fn collapse_expired_wormholes_in_system(
    ctx: &ServerContext,
    sys_id: SolarSystemId,
    now_unix: u64,
) {
    sweep_expired_wormholes(ctx, Some(sys_id), now_unix).await;
    let stage_updates: Vec<(i64, i64, f64)> = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures
            .get(&sys_id)
            .map(|list| {
                list.iter()
                    .filter(|s| s.sig_group == "Wormhole" && !s.collapsed)
                    .map(|s| {
                        let ball_id = if s.signature_id.starts_with("K162-") {
                            wormhole_exit_item_id_for_signature(
                                sys_id,
                                s.signature_id.trim_start_matches("K162-"),
                            )
                        } else {
                            wormhole_item_id_for_signature(sys_id, &s.signature_id)
                        };
                        let (_, wh_size, _, wh_age, _) = compute_wormhole_stages_with_sde(s, now_unix, Some(&ctx.sde));
                        (ball_id, wh_age, wh_size)
                    })
                    .collect()
            })
            .unwrap_or_default()
    });
    if !stage_updates.is_empty() {
        if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
            for (ball_id, wh_age, wh_size) in stage_updates {
                let _ = sys_handle
                    .set_ball_wormhole_stages(ball_id, wh_age, wh_size)
                    .await;
            }
        }
    }
}

/// Background cluster wormhole expiry sweep:
/// despawns both entrance and exit balls of expired wormholes and spawns static replacement wormholes.
pub async fn expire_and_respawn_wormholes_in_cluster(ctx: &ServerContext, now_unix: u64) {
    sweep_expired_wormholes(ctx, None, now_unix).await;
}

pub fn compute_wormhole_stages(wh: &CosmicSignatureRecord, now_unix: u64) -> (&'static str, f64, &'static str, i64, bool) {
    compute_wormhole_stages_with_sde(wh, now_unix, None)
}

pub fn compute_wormhole_stages_with_sde(
    wh: &CosmicSignatureRecord,
    now_unix: u64,
    sde: Option<&eve_sde::SdeRegistry>,
) -> (&'static str, f64, &'static str, i64, bool) {
    let wh_type = sde.and_then(|s| wh.wormhole_type_id.and_then(|tid| s.wormhole_types.get(&tid)));
    let eff_lifetime = if wh.lifetime_seconds > 0 { wh.lifetime_seconds } else { wh_type.map(|w| (w.max_stable_time_min * 60.0) as u64).unwrap_or(0) };
    let eff_max_mass = if wh.max_mass_kg > 0.0 { wh.max_mass_kg } else { wh_type.map(|w| w.max_stable_mass).unwrap_or(0.0) };
    let elapsed = now_unix.saturating_sub(wh.created_unix);
    let remaining_seconds = eff_lifetime.saturating_sub(elapsed);
    let lifetime_pct = if eff_lifetime == 0 || elapsed >= eff_lifetime {
        0.0
    } else {
        remaining_seconds as f64 / eff_lifetime as f64
    };
    let (lifetime_stage, wormhole_age) =
        if wh.collapsed || eff_lifetime == 0 || elapsed >= eff_lifetime || remaining_seconds == 0 {
            ("Collapsed_Expired", 3)
        } else if remaining_seconds < 4 * 3_600 {
            ("ReachingEndOfLifetime", 2)
        } else if remaining_seconds <= 24 * 3_600 {
            ("BeginningToDecay", 1)
        } else {
            ("Healthy", 0)
        };

    let mass_pct = if eff_max_mass > 0.0 { wh.remaining_mass_kg / eff_max_mass } else { 0.0 };
    let (mass_stage, wormhole_size) = if wh.remaining_mass_kg <= 0.0 {
        ("Collapsed_Exhausted", 0.0)
    } else if mass_pct < 0.10 {
        ("Critical", 0.1)
    } else if mass_pct < 0.50 {
        ("Destabilized", 0.5)
    } else {
        ("Stable", 1.0)
    };
    let is_collapsed = wh.collapsed || lifetime_pct <= 0.0 || wh.remaining_mass_kg <= 0.0;
    (mass_stage, wormhole_size, lifetime_stage, wormhole_age, is_collapsed)
}

struct ValidatedWormholeJumpPreflight {
    sig_host_sys: SolarSystemId,
    wh_idx: usize,
    is_reverse_exit_jump: bool,
    wh_id: i64,
    dest_sys: SolarSystemId,
    exit_wh_id: i64,
    sig_id_str: String,
    ch_const: u32,
    ch_reg: u32,
    ch_active_ship: i64,
    already_collapsed: Option<BridgeRpcError>,
}

#[allow(clippy::too_many_arguments)]
fn validate_cosmic_wormhole_jump_in_snap(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    char_id: i64,
    old_sys: SolarSystemId,
    ship_id: i64,
    ship_mass: f64,
    current_ball: &Ball,
    exit_ball_pos_opt: Option<DVec3>,
    wh_arg_i64: Option<i64>,
    wh_arg_str: Option<&str>,
    now_unix: u64,
) -> Result<ValidatedWormholeJumpPreflight, BridgeRpcError> {
    let ch = snap.characters.get(&char_id).ok_or_else(|| BridgeRpcError {
        code: "SystemTransitionFailed".into(),
        message: format!("Character {char_id} not found"),
        client_error: None,
    })?;
    if ch.station_id.is_some() || ch.structure_id.is_some() {
        return Err(BridgeRpcError {
            code: "SystemTransitionFailed".into(),
            message: format!("Character {char_id} is docked and cannot transition in space"),
            client_error: None,
        });
    }
    if ch.solar_system_id != old_sys {
        return Err(BridgeRpcError {
            code: "SystemTransitionFailed".into(),
            message: format!(
                "Character {char_id} moved to solar system {} concurrently",
                ch.solar_system_id
            ),
            client_error: None,
        });
    }
    let ch_const = ch.constellation_id;
    let ch_reg = ch.region_id;
    let ch_active_ship = ch.active_ship_id;

    // Resolve canonical parent signature even if jumping via materialized `K162-<orig_id>` string or `exit_wh_id`.
    let mut reverse_parent_opt: Option<(SolarSystemId, String)> = None;
    let mut local_k162_pos_opt: Option<DVec3> = None;
    if let Some(local_sigs) = snap.cosmic_signatures.get(&old_sys) {
        if let Some(local_k162) = local_sigs.iter().find(|s| {
            s.sig_group == "Wormhole"
                && s.signature_id.starts_with("K162-")
                && (wh_arg_str == Some(s.signature_id.as_str())
                    || wh_arg_i64 == Some(wormhole_item_id_for_signature(old_sys, &s.signature_id)))
        }) {
            local_k162_pos_opt = Some(pochven_wormhole_ball_position(&ctx.sde, local_k162));
            let orig_id = local_k162.signature_id[5..].to_string();
            if let Some(parent_sys) = local_k162.destination_system_id {
                if snap.cosmic_signatures.get(&parent_sys).is_some_and(|ps| {
                    ps.iter().any(|p| p.sig_group == "Wormhole" && p.signature_id == orig_id)
                }) {
                    reverse_parent_opt = Some((parent_sys, orig_id));
                }
            }
        }
    }
    if reverse_parent_opt.is_none() {
        let has_non_k162_local = snap.cosmic_signatures.get(&old_sys).is_some_and(|sigs| {
            sigs.iter().any(|s| {
                s.sig_group == "Wormhole"
                    && !s.signature_id.starts_with("K162-")
                    && (wh_arg_str == Some(s.signature_id.as_str())
                        || wh_arg_i64
                            == Some(wormhole_item_id_for_signature(old_sys, &s.signature_id)))
            })
        });
        if !has_non_k162_local {
            for (&psys, sigs) in &snap.cosmic_signatures {
                if let Some(parent) = sigs.iter().find(|s| {
                    s.sig_group == "Wormhole"
                        && !s.signature_id.starts_with("K162-")
                        && s.destination_system_id == Some(old_sys)
                        && (wh_arg_i64
                            == Some(wormhole_exit_item_id_for_signature(old_sys, &s.signature_id))
                            || wh_arg_str == Some(format!("K162-{}", s.signature_id).as_str()))
                }) {
                    reverse_parent_opt = Some((psys, parent.signature_id.clone()));
                    break;
                }
            }
        }
    }

    let (sig_host_sys, is_reverse_exit_jump, target_parent_sig_id) =
        if let Some((psys, orig_id)) = reverse_parent_opt {
            (psys, true, Some(orig_id))
        } else {
            (old_sys, false, None)
        };
    let ship_type_id = snap
        .items
        .get(&ship_id)
        .map(|i| i.type_id)
        .unwrap_or(current_ball.type_id);

    let Some(sigs) = snap.cosmic_signatures.get(&sig_host_sys) else {
        return Err(BridgeRpcError {
            code: "WormholeNotFound".into(),
            message: "No signatures in system".into(),
            client_error: None,
        });
    };
    let matches_wh = |s: &CosmicSignatureRecord| {
        s.sig_group == "Wormhole"
            && if let Some(ref pid) = target_parent_sig_id {
                s.signature_id == *pid
            } else {
                wh_arg_str == Some(s.signature_id.as_str())
                    || wh_arg_i64 == Some(wormhole_item_id_for_signature(old_sys, &s.signature_id))
            }
    };
    let Some(wh_idx) = sigs
        .iter()
        .position(|s| !s.collapsed && matches_wh(s))
        .or_else(|| sigs.iter().position(matches_wh))
    else {
        return Err(BridgeRpcError {
            code: "WormholeNotFound".into(),
            message: format!("Wormhole not found in system {old_sys}"),
            client_error: None,
        });
    };

    let sig = &sigs[wh_idx];
    let sig_id_str = sig.signature_id.clone();
    let (wh_id, dest_sys, exit_wh_id) = if is_reverse_exit_jump {
        let local_exit_id = wormhole_exit_item_id_for_signature(old_sys, &sig_id_str);
        let parent_entrance_id = wormhole_item_id_for_signature(sig_host_sys, &sig_id_str);
        (local_exit_id, sig_host_sys, parent_entrance_id)
    } else {
        let entrance_id = wormhole_item_id_for_signature(old_sys, &sig_id_str);
        let d_sys = sig.destination_system_id.unwrap_or(31_000_005);
        let exit_id = wormhole_exit_item_id_for_signature(d_sys, &sig_id_str);
        (entrance_id, d_sys, exit_id)
    };

    let pol_expiry = snap.wh_polarizations.get(&(char_id, wh_id)).copied().unwrap_or(0);
    if pol_expiry > now_unix {
        return Err(BridgeRpcError {
            code: "WormholePolarized".into(),
            message: format!(
                "Character is polarized for wormhole {} for another {} seconds",
                wh_id,
                pol_expiry.saturating_sub(now_unix)
            ),
            client_error: None,
        });
    }

    let wh_pos = exit_ball_pos_opt
        .or(local_k162_pos_opt)
        .unwrap_or_else(|| pochven_wormhole_ball_position(&ctx.sde, sig));
    let dist = current_ball.position.distance(wh_pos);
    if dist > 2_500.0 {
        return Err(BridgeRpcError {
            code: "OutsideWormholeJumpRange".into(),
            message: format!("Ship is {:.1} m from wormhole (must be <= 2500 m)", dist),
            client_error: None,
        });
    }

    let elapsed = now_unix.saturating_sub(sig.created_unix);
    if elapsed >= sig.lifetime_seconds || sig.collapsed {
        let code = if elapsed >= sig.lifetime_seconds {
            "WormholeCollapsed"
        } else {
            "WormholeMassCollapsed"
        };
        return Ok(ValidatedWormholeJumpPreflight {
            sig_host_sys,
            wh_idx,
            is_reverse_exit_jump,
            wh_id,
            dest_sys,
            exit_wh_id,
            sig_id_str,
            ch_const,
            ch_reg,
            ch_active_ship,
            already_collapsed: Some(BridgeRpcError {
                code: code.into(),
                message: "Wormhole has collapsed".into(),
                client_error: None,
            }),
        });
    }

    let (origin_class, _, _, _) = system_wormhole_profile_sde(&ctx.sde, old_sys);
    let (dest_class, dest_is_thera, dest_is_shattered, _) =
        system_wormhole_profile_sde(&ctx.sde, dest_sys);
    let max_jump = sig.max_jump_mass_kg;
    if is_small_ship_wormhole(sig.wormhole_type_id, max_jump, origin_class, dest_class) {
        check_small_ship_wormhole_eligibility(&ctx.sde, ship_type_id, ship_mass)?;
    } else if (max_jump > 0.0 && ship_mass > max_jump)
        || ((dest_is_thera || dest_is_shattered || (1..=4).contains(&dest_class))
            && ship_mass > 375_000_000.0)
    {
        return Err(BridgeRpcError {
            code: "ShipTooHeavyForWormhole".into(),
            message: format!(
                "Ship mass {:.1} kg exceeds wormhole jump limit {:.1} kg",
                ship_mass, max_jump
            ),
            client_error: None,
        });
    }

    let already_collapsed = if sig.remaining_mass_kg <= 0.0 {
        Some(BridgeRpcError {
            code: "WormholeMassCollapsed".into(),
            message: "Wormhole lacks remaining mass capacity and has collapsed".into(),
            client_error: None,
        })
    } else {
        None
    };

    Ok(ValidatedWormholeJumpPreflight {
        sig_host_sys,
        wh_idx,
        is_reverse_exit_jump,
        wh_id,
        dest_sys,
        exit_wh_id,
        sig_id_str,
        ch_const,
        ch_reg,
        ch_active_ship,
        already_collapsed,
    })
}

// parity: feat:wormholes.mass-reduction-and-destabilization
#[allow(clippy::too_many_arguments)]
struct CosmicWormholeJumpedInfo {
    dest_sys_id: SolarSystemId,
    wh_item_id: i64,
    exit_wh_id: i64,
    sig_id_str: String,
    remaining_mass: f64,
    max_jump_mass: f64,
    mass_stage: &'static str,
    wh_size: f64,
    life_stage: &'static str,
    wh_age: i64,
    is_collapsed: bool,
    buckets: WormholeBuckets,
    updated_sys_id: SolarSystemId,
}

enum WormholeJumpTxOutcome {
    Collapsed(BridgeRpcError),
    Jumped(CosmicWormholeJumpedInfo),
}

struct CosmicWormholePostTxEffects {
    collapsed_balls_to_remove: Vec<(SolarSystemId, i64)>,
    replacement_to_spawn: Option<(SolarSystemId, CosmicSignatureRecord)>,
    collapsed_sig_delta: Option<(SolarSystemId, String)>,
    collapsed_mirror_delta: Option<(SolarSystemId, String)>,
    k162_to_materialize: Option<(SolarSystemId, i64, CosmicSignatureRecord, DVec3)>,
    fallback_exit_pos: Option<DVec3>,
}

struct CosmicWormholePostTxSummary {
    rep_sig_id: Option<String>,
    rep_wh_id: Option<i64>,
    rep_wh_type_id: Option<u32>,
    fallback_exit_pos: Option<DVec3>,
}

fn system_transition_failed_error(message: impl Into<String>) -> BridgeRpcError {
    BridgeRpcError {
        code: "SystemTransitionFailed".into(),
        message: message.into(),
        client_error: None,
    }
}

fn cancel_wormhole_jump_failed(
    ctx: &ServerContext,
    char_id: i64,
    message: impl Into<String>,
) -> BridgeRpcError {
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnWormholeJumpCancel,
    );
    system_transition_failed_error(message)
}

struct CosmicWormholePreparedJump {
    now_unix: u64,
    ship_mass: f64,
    prop_mass_add: f64,
    exit_ball_pos_opt: Option<DVec3>,
    old_handle: Option<crate::system_actor::SystemHandle>,
    dest_handle: Option<crate::system_actor::SystemHandle>,
    taken_opt: Option<crate::system_actor::TakenBall>,
}

pub(crate) async fn execute_cosmic_wormhole_jump(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    old_sys: SolarSystemId,
    ship_id: i64,
    current_ball: Ball,
    wh_arg_i64: Option<i64>,
    wh_arg_str: Option<&str>,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let mut prep = match prepare_and_take_cosmic_wormhole_jump(
        ctx, char_id, old_sys, ship_id, &current_ball, wh_arg_i64, wh_arg_str,
    )
    .await?
    {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };

    let (res, effects) = run_cosmic_wormhole_jump_tx(
        ctx,
        char_id,
        old_sys,
        ship_id,
        prep.ship_mass,
        &current_ball,
        prep.exit_ball_pos_opt,
        wh_arg_i64,
        wh_arg_str,
        prep.now_unix,
        prep.taken_opt.as_ref().and_then(|t| t.combat_state.as_ref()),
    );
    drop(current_ball);

    let post_summary = apply_cosmic_wormhole_post_tx_space_updates(
        ctx,
        res.is_ok(),
        effects,
    )
    .await;

    match res {
        Ok(WormholeJumpTxOutcome::Collapsed(err)) => {
            if let (Some(taken), Some(old_handle)) = (prep.taken_opt.take(), prep.old_handle.as_ref()) {
                let _ = old_handle.restore_ball(taken).await;
            }
            Some(Err(err))
        }
        Ok(WormholeJumpTxOutcome::Jumped(info)) => {
            let Some(taken) = prep.taken_opt.take() else {
                return Some(Err(system_transition_failed_error(format!(
                    "Ship {ship_id} is no longer in solar system {old_sys}"
                ))));
            };
            complete_cosmic_wormhole_arrival(
                ctx,
                session,
                char_id,
                ship_id,
                prep.now_unix,
                prep.ship_mass,
                prep.prop_mass_add,
                prep.dest_handle.take(),
                taken,
                info,
                post_summary,
            )
            .await
        }
        Err(e) => {
            if let (Some(taken), Some(old_handle)) = (prep.taken_opt.take(), prep.old_handle.as_ref()) {
                let _ = old_handle.restore_ball(taken).await;
            }
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnWormholeJumpCancel,
            );
            Some(Err(e))
        }
    }
}

async fn prepare_and_take_cosmic_wormhole_jump(
    ctx: &ServerContext,
    char_id: i64,
    old_sys: SolarSystemId,
    ship_id: i64,
    current_ball: &Ball,
    wh_arg_i64: Option<i64>,
    wh_arg_str: Option<&str>,
) -> Option<Result<CosmicWormholePreparedJump, BridgeRpcError>> {
    let now_unix = ctx.now_unix();
    if let Some(active_timer) =
        crate::services::space_destiny::check_session_change_timer_active(ctx, char_id, now_unix, None)
    {
        ctx.emit_typed(
            crate::router::NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnWormholeJumpCancel,
        );
        return Some(Err(BridgeRpcError {
            code: "SessionChangeInProgress".into(),
            message: format!(
                "Cannot jump wormhole while 10s session-change timer ({}) is active",
                active_timer.reason
            ),
            client_error: None,
        }));
    }

    let has_explicit_expired = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures.get(&old_sys).is_some_and(|sigs| {
            sigs.iter().any(|s| {
                s.sig_group == "Wormhole"
                    && (wh_arg_str == Some(s.signature_id.as_str())
                        || wh_arg_i64
                            == Some(wormhole_item_id_for_signature(old_sys, &s.signature_id)))
            })
        }) || snap.cosmic_signatures.iter().any(|(_, sigs)| {
            sigs.iter().any(|s| {
                s.sig_group == "Wormhole"
                    && s.destination_system_id == Some(old_sys)
                    && (wh_arg_i64
                        == Some(wormhole_exit_item_id_for_signature(old_sys, &s.signature_id))
                        || wh_arg_str == Some(format!("K162-{}", s.signature_id).as_str()))
            })
        })
    });
    if !has_explicit_expired {
        let _ = ensure_system_signatures_and_anomalies(ctx, old_sys).await;
    }
    let has_matching_sig = ctx.db.with_snapshot(|snap| {
        snap.cosmic_signatures.get(&old_sys).is_some_and(|sigs| {
            sigs.iter().any(|s| {
                s.sig_group == "Wormhole"
                    && (wh_arg_str == Some(s.signature_id.as_str())
                        || wh_arg_i64
                            == Some(wormhole_item_id_for_signature(old_sys, &s.signature_id)))
            })
        }) || snap.cosmic_signatures.iter().any(|(_, sigs)| {
            sigs.iter().any(|s| {
                s.sig_group == "Wormhole"
                    && s.destination_system_id == Some(old_sys)
                    && (wh_arg_i64
                        == Some(wormhole_exit_item_id_for_signature(old_sys, &s.signature_id))
                        || wh_arg_str == Some(format!("K162-{}", s.signature_id).as_str()))
            })
        })
    });
    if !has_matching_sig && wh_arg_str.is_none() {
        return None;
    }

    let (ship_mass, prop_mass_add) = compute_effective_ship_jump_mass(ctx, ship_id, current_ball.mass);
    let old_handle = ctx.systems.get_handle(old_sys);
    let exit_ball_pos_opt = match (wh_arg_i64, old_handle.as_ref()) {
        (Some(arg_id), Some(h)) => h
            .get_ball_snapshot(arg_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position),
        _ => None,
    };

    let preflight = match ctx.db.with_snapshot(|snap| {
        validate_cosmic_wormhole_jump_in_snap(
            ctx,
            snap,
            char_id,
            old_sys,
            ship_id,
            ship_mass,
            current_ball,
            exit_ball_pos_opt,
            wh_arg_i64,
            wh_arg_str,
            now_unix,
        )
    }) {
        Ok(p) => p,
        Err(e) => {
            ctx.emit_typed(
                crate::router::NotificationTarget::Character(char_id),
                crate::router::notify_registry::OnWormholeJumpCancel,
            );
            return Some(Err(e));
        }
    };

    let (dest_handle, taken_opt) = if preflight.already_collapsed.is_none() {
        let ship_in_origin = match old_handle.as_ref() {
            Some(old_h) => old_h
                .get_ball_snapshot(ship_id)
                .await
                .ok()
                .flatten()
                .is_some(),
            None => false,
        };
        if !ship_in_origin {
            return Some(Err(cancel_wormhole_jump_failed(
                ctx,
                char_id,
                format!("Ship {ship_id} is no longer in solar system {old_sys}"),
            )));
        }
        let dest_h = match ctx
            .systems
            .wake_for_session_arrival_async(
                preflight.dest_sys,
                crate::system_actor::SessionArrivalWakeReason::Jump,
            )
            .await
        {
            Ok(dh) => dh,
            Err(e) => {
                return Some(Err(cancel_wormhole_jump_failed(
                    ctx,
                    char_id,
                    format!(
                        "Failed to activate destination solar system {}: {e}",
                        preflight.dest_sys
                    ),
                )));
            }
        };
        let taken = match old_handle.as_ref() {
            Some(h) => h.take_ball(ship_id).await,
            None => None,
        };
        let Some(taken) = taken else {
            return Some(Err(cancel_wormhole_jump_failed(
                ctx,
                char_id,
                format!("Ship {ship_id} is no longer in solar system {old_sys}"),
            )));
        };
        (Some(dest_h), Some(taken))
    } else {
        (None, None)
    };

    Some(Ok(CosmicWormholePreparedJump {
        now_unix,
        ship_mass,
        prop_mass_add,
        exit_ball_pos_opt,
        old_handle,
        dest_handle,
        taken_opt,
    }))
}

#[allow(clippy::too_many_arguments)]
fn run_cosmic_wormhole_jump_tx(
    ctx: &ServerContext,
    char_id: i64,
    old_sys: SolarSystemId,
    ship_id: i64,
    ship_mass: f64,
    current_ball: &Ball,
    exit_ball_pos_opt: Option<DVec3>,
    wh_arg_i64: Option<i64>,
    wh_arg_str: Option<&str>,
    now_unix: u64,
    prev_cs_for_db: Option<&eve_destiny::CombatState>,
) -> (Result<WormholeJumpTxOutcome, BridgeRpcError>, CosmicWormholePostTxEffects) {
    let mut collapsed_balls_to_remove: Vec<(SolarSystemId, i64)> = Vec::new();
    let mut replacement_to_spawn: Option<(SolarSystemId, CosmicSignatureRecord)> = None;
    let mut collapsed_sig_delta: Option<(SolarSystemId, String)> = None;
    let mut collapsed_mirror_delta: Option<(SolarSystemId, String)> = None;
    let mut k162_to_materialize: Option<(SolarSystemId, i64, CosmicSignatureRecord, DVec3)> = None;
    let mut fallback_exit_pos: Option<DVec3> = None;

    let res = ctx.db.try_with_mut_snapshot(|snap| {
        let p = validate_cosmic_wormhole_jump_in_snap(
            ctx,
            snap,
            char_id,
            old_sys,
            ship_id,
            ship_mass,
            current_ball,
            exit_ball_pos_opt,
            wh_arg_i64,
            wh_arg_str,
            now_unix,
        )?;

        let (
            dest_sys,
            wh_id,
            exit_wh_id,
            sig_id_str,
            rem_mass,
            max_jump,
            mass_stage,
            wh_size,
            life_stage,
            wh_age,
            is_collapsed,
            buckets,
            parent_snapshot,
        ) = match {
            let Some(sigs) = snap.cosmic_signatures.get_mut(&p.sig_host_sys) else {
                return Err(BridgeRpcError {
                    code: "WormholeNotFound".into(),
                    message: "No signatures in system".into(),
                    client_error: None,
                });
            };
            let next_seq = sigs.len() as u32 + 1;
            let mut record_collapse = |sigs_vec: &mut Vec<CosmicSignatureRecord>, idx: usize| {
                let was_collapsed = sigs_vec[idx].collapsed;
                sigs_vec[idx].collapsed = true;
                collapsed_balls_to_remove.push((old_sys, p.wh_id));
                collapsed_balls_to_remove.push((p.dest_sys, p.exit_wh_id));
                if !was_collapsed {
                    collapsed_sig_delta = Some((p.sig_host_sys, p.sig_id_str.clone()));
                    let mirror_sys = if p.is_reverse_exit_jump { old_sys } else { p.dest_sys };
                    collapsed_mirror_delta = Some((mirror_sys, format!("K162-{}", p.sig_id_str)));
                    if let Some(rep) = build_static_replacement_wormhole(
                        ctx,
                        p.sig_host_sys,
                        &sigs_vec[idx],
                        now_unix,
                        next_seq,
                    ) {
                        replacement_to_spawn = Some((p.sig_host_sys, rep.clone()));
                        sigs_vec.push(rep);
                    }
                }
            };

            if let Some(collapse_err) = p.already_collapsed {
                record_collapse(sigs, p.wh_idx);
                Err(collapse_err)
            } else {
                let wh_idx = p.wh_idx;
                let max_jump = sigs[wh_idx].max_jump_mass_kg;
                sigs[wh_idx].remaining_mass_kg -= ship_mass;
                if sigs[wh_idx].remaining_mass_kg <= 0.0 {
                    record_collapse(sigs, wh_idx);
                }

                let (mass_stage, wh_size, life_stage, wh_age, is_collapsed) =
                    compute_wormhole_stages_with_sde(&sigs[wh_idx], now_unix, Some(&ctx.sde));
                let buckets = derive_wormhole_buckets(&sigs[wh_idx], now_unix, &ctx.sde);
                let rem_mass = sigs[wh_idx].remaining_mass_kg;
                let parent_snapshot = sigs[wh_idx].clone();

                Ok((
                    p.dest_sys,
                    p.wh_id,
                    p.exit_wh_id,
                    p.sig_id_str,
                    rem_mass,
                    max_jump,
                    mass_stage,
                    wh_size,
                    life_stage,
                    wh_age,
                    is_collapsed,
                    buckets,
                    parent_snapshot,
                ))
            }
        } {
            Ok(vals) => vals,
            Err(collapse_err) => {
                let prune_ids = [p.wh_id, p.exit_wh_id];
                super::space_pochven_wormholes::prune_pochven_wh_destroyed_guards_in_snap(
                    snap,
                    &prune_ids,
                );
                return Ok(WormholeJumpTxOutcome::Collapsed(collapse_err));
            }
        };

        // Materialize destination K162 signature on first jump through (`feat:navigation.wormhole-k162-exit-materialization`)
        if !p.is_reverse_exit_jump && !is_collapsed && !parent_snapshot.signature_id.starts_with("K162-") {
            if let Some((k_exit_id, k_rec, _k_pos)) =
                materialize_k162_exit_in_snap(ctx, snap, &parent_snapshot, dest_sys)
            {
                let exit_ball_pos = pochven_wormhole_ball_position(&ctx.sde, &k_rec);
                fallback_exit_pos = Some(exit_ball_pos);
                k162_to_materialize = Some((dest_sys, k_exit_id, k_rec, exit_ball_pos));
            }
        }
        if fallback_exit_pos.is_none() {
            fallback_exit_pos = if p.is_reverse_exit_jump {
                Some(pochven_wormhole_ball_position(&ctx.sde, &parent_snapshot))
            } else {
                snap.cosmic_signatures
                    .get(&dest_sys)
                    .and_then(|l| l.iter().find(|s| s.signature_id == format!("K162-{sig_id_str}")))
                    .map(|k_rec| pochven_wormhole_ball_position(&ctx.sde, k_rec))
                    .or_else(|| {
                        Some(DVec3::from_array(
                            pick_system_celestial_position(
                                ctx,
                                dest_sys,
                                (exit_wh_id as u32).wrapping_add(1),
                            )
                            .0,
                        ))
                    })
            };
        }
        sync_k162_mirror_in_snap(snap, &parent_snapshot);
        if is_collapsed {
            let prune_ids = [wh_id, exit_wh_id];
            super::space_pochven_wormholes::prune_pochven_wh_destroyed_guards_in_snap(
                snap,
                &prune_ids,
            );
        }

        snap.wh_polarizations.insert((char_id, dest_sys as i64), now_unix + 300);
        snap.wh_polarizations.insert((char_id, wh_id), now_unix + 300);

        let (const_id, reg_id) = ctx
            .sde
            .solar_systems
            .get(&dest_sys)
            .map(|s| (s.constellation_id, s.region_id))
            .unwrap_or_else(|| {
                (
                    if p.ch_const != 0 { p.ch_const } else { 20_000_020 },
                    if p.ch_reg != 0 { p.ch_reg } else { 10_000_002 },
                )
            });
        let updated_sys_id = {
            let ch = snap.characters.get_mut(&char_id).ok_or_else(|| BridgeRpcError {
                code: "SystemTransitionFailed".into(),
                message: format!("Character {char_id} not found"),
                client_error: None,
            })?;
            ch.solar_system_id = dest_sys;
            ch.constellation_id = const_id;
            ch.region_id = reg_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.version += 1;
            ch.system_epoch += 1;
            ch.solar_system_id
        };
        if let Some(ship) = snap.items.get_mut(&p.ch_active_ship) {
            ship.location_id = dest_sys as i64;
            ship.flag = eve_db::InventoryFlag::None;
            ship.version += 1;
        }
        if ship_id != p.ch_active_ship {
            if let Some(ship) = snap.items.get_mut(&ship_id) {
                ship.location_id = dest_sys as i64;
                ship.flag = eve_db::InventoryFlag::None;
                ship.version += 1;
            }
        }
        crate::sp6_lifecycle::leave_space_in_snap(
            snap,
            ship_id,
            prev_cs_for_db,
            Some(dest_sys),
            None,
        );
        crate::sp6_lifecycle::enter_space_in_snap(snap, ship_id, dest_sys);

        Ok(WormholeJumpTxOutcome::Jumped(CosmicWormholeJumpedInfo {
            dest_sys_id: dest_sys,
            wh_item_id: wh_id,
            exit_wh_id,
            sig_id_str,
            remaining_mass: rem_mass,
            max_jump_mass: max_jump,
            mass_stage,
            wh_size,
            life_stage,
            wh_age,
            is_collapsed,
            buckets,
            updated_sys_id,
        }))
    });

    let effects = CosmicWormholePostTxEffects {
        collapsed_balls_to_remove,
        replacement_to_spawn,
        collapsed_sig_delta,
        collapsed_mirror_delta,
        k162_to_materialize,
        fallback_exit_pos,
    };
    (res, effects)
}

async fn apply_cosmic_wormhole_post_tx_space_updates(
    ctx: &ServerContext,
    tx_ok: bool,
    effects: CosmicWormholePostTxEffects,
) -> CosmicWormholePostTxSummary {
    let CosmicWormholePostTxEffects {
        collapsed_balls_to_remove,
        replacement_to_spawn,
        collapsed_sig_delta,
        collapsed_mirror_delta,
        k162_to_materialize,
        fallback_exit_pos,
    } = effects;
    if tx_ok {
        for (b_sys, rem_id) in &collapsed_balls_to_remove {
            if let Some(h) = ctx.systems.get_handle(*b_sys) {
                let _ = h.remove_ball(*rem_id).await;
            }
        }
        if let Some((host_sys, collapsed_id)) = collapsed_sig_delta {
            let added_vec: Vec<CosmicSignatureRecord> = replacement_to_spawn
                .as_ref()
                .filter(|(s, _)| *s == host_sys)
                .map(|(_, r)| r.clone())
                .into_iter()
                .collect();
            crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
                ctx,
                host_sys,
                &added_vec,
                &[collapsed_id],
            );
        }
        if let Some((m_sys, m_id)) = collapsed_mirror_delta {
            crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
                ctx,
                m_sys,
                &[],
                &[m_id],
            );
        }
        if let Some((d_sys, k_exit_id, k_rec, k_pos)) = k162_to_materialize {
            if let Some(dh) = ctx.systems.get_handle(d_sys) {
                if dh.get_ball_snapshot(k_exit_id).await.ok().flatten().is_none() {
                    let _ = dh
                        .spawn_ball(Ball {
                            id: k_exit_id,
                            type_id: 26272,
                            position: k_pos,
                            velocity: DVec3::ZERO,
                            max_velocity: 0.0,
                            inertia: 1.0,
                            mass: k_rec.remaining_mass_kg.max(1.0),
                            radius: 1500.0,
                            speed_fraction: 0.0,
                            mode: MovementMode::Rigid,
                        })
                        .await;
                }
                if is_pochven_wormhole(&ctx.sde, &k_rec) {
                    let d_is_poch = ctx.sde.solar_systems.get(&d_sys).map(|s| s.region_id) == Some(10_000_070);
                    let _ = super::space_pochven_wormholes::ensure_pochven_side_guards(
                        ctx, d_sys, k_exit_id, k_pos, d_is_poch,
                    )
                    .await;
                }
            }
            crate::services::fleet_social::fleet_social_scanning::emit_signal_tracker_signature_delta(
                ctx,
                d_sys,
                &[k_rec],
                &[],
            );
        }
        if let Some((rep_host_sys, rep)) = &replacement_to_spawn {
            if let Some(rep_handle) = ctx.systems.get_handle(*rep_host_sys) {
                let new_wh_id = wormhole_item_id_for_signature(*rep_host_sys, &rep.signature_id);
                let _ = rep_handle
                    .spawn_ball(Ball {
                        id: new_wh_id,
                        type_id: rep.wormhole_type_id.unwrap_or(26272),
                        position: pochven_wormhole_ball_position(&ctx.sde, rep),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: rep.remaining_mass_kg.max(1.0),
                        radius: 1500.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Rigid,
                    })
                    .await;
            }
        }
    }
    let rep_sig_id: Option<String> = replacement_to_spawn.as_ref().map(|(_, rep)| rep.signature_id.clone());
    let rep_wh_id: Option<i64> = replacement_to_spawn
        .as_ref()
        .map(|(rep_host_sys, rep)| wormhole_item_id_for_signature(*rep_host_sys, &rep.signature_id));
    let rep_wh_type_id: Option<u32> = replacement_to_spawn.as_ref().and_then(|(_, rep)| rep.wormhole_type_id);
    CosmicWormholePostTxSummary {
        rep_sig_id,
        rep_wh_id,
        rep_wh_type_id,
        fallback_exit_pos,
    }
}

#[inline(never)]
async fn resolve_cosmic_wormhole_exit_pos(
    ctx: &ServerContext,
    dest_sys_id: SolarSystemId,
    dest_handle_opt: Option<&crate::system_actor::SystemHandle>,
    exit_wh_id: i64,
    fallback_exit_pos: Option<DVec3>,
) -> DVec3 {
    let snap_pos = match dest_handle_opt {
        Some(h) => {
            let _ = ensure_system_signatures_and_anomalies(ctx, dest_sys_id).await;
            h.get_ball_snapshot(exit_wh_id)
                .await
                .ok()
                .flatten()
                .map(|(_, b)| b.position)
        }
        None => {
            if let Ok(new_handle) = ctx
                .systems
                .wake_for_session_arrival_async(
                    dest_sys_id,
                    crate::system_actor::SessionArrivalWakeReason::Jump,
                )
                .await
            {
                let _ = ensure_system_signatures_and_anomalies(ctx, dest_sys_id).await;
                new_handle
                    .get_ball_snapshot(exit_wh_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|(_, b)| b.position)
            } else {
                None
            }
        }
    };
    snap_pos
        .or(fallback_exit_pos)
        .unwrap_or_else(|| {
            DVec3::from_array(
                pick_system_celestial_position(
                    ctx,
                    dest_sys_id,
                    (exit_wh_id as u32).wrapping_add(1),
                )
                .0,
            )
        })
}

#[allow(clippy::too_many_arguments)]
fn build_arriving_wormhole_ship_bundle(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    dest_sys_id: SolarSystemId,
    taken: crate::system_actor::TakenBall,
    exit_wh_pos: DVec3,
    env_effect: &str,
) -> (Ball, eve_destiny::CombatState, eve_destiny::SlimItemMeta) {
    let crate::system_actor::TakenBall {
        ball: mut new_ball,
        combat_state: prev_cs,
        ..
    } = taken;
    // Spawn arriving ship on grid within ~5 km (2,200 m from center, outside the 1,500 m
    // wormhole sphere and within the 2,500 m jump-in/return-transit radius) of the exit wormhole.
    new_ball.position = exit_wh_pos + DVec3::new(2_200.0, 0.0, 0.0);
    new_ball.velocity = DVec3::ZERO;
    new_ball.speed_fraction = 0.0;
    new_ball.mode = MovementMode::Stop;

    let mut combat_state = ctx.build_ship_combat_state(char_id, ship_id, new_ball.type_id);
    combat_state.capture_missing_baselines(&new_ball);
    combat_state.is_cloaked = true;
    combat_state.gate_cloak_remaining_ticks = 60;
    combat_state.undock_invulnerable_remaining_ticks = 60;
    combat_state.sync_invuln_with_undock_timer = true;
    if let Some((_, _, _, eff_tid)) =
        eve_dogma::resolve_system_wormhole_phenomenon(&ctx.sde, dest_sys_id, None)
    {
        // `combat_state` already includes SDE system phenomena via `build_ship_combat_state` ->
        // `apply_active_dbuffs_and_system_effects_to_ship_attrs`; apply phenomenon only to ball kinematics here.
        let base_v = combat_state.base_max_velocity.unwrap_or(new_ball.max_velocity).max(1e-6);
        let base_in = combat_state.base_inertia.unwrap_or(new_ball.inertia).max(1e-6);
        let mut eff_attrs = std::collections::HashMap::from([
            (eve_sde::attr_ids::MAX_VELOCITY, base_v),
            (eve_sde::attr_ids::AGILITY, base_in),
        ]);
        if eve_dogma::apply_wormhole_phenomenon_to_attributes(
            &ctx.sde,
            eff_tid,
            6,
            false,
            &mut eff_attrs,
        ) {
            let v_mult = *eff_attrs.get(&eve_sde::attr_ids::MAX_VELOCITY).unwrap_or(&base_v) / base_v;
            let in_mult = *eff_attrs.get(&eve_sde::attr_ids::AGILITY).unwrap_or(&base_in) / base_in;
            combat_state.external_velocity_multiplier = ((v_mult - 1.0).abs() > 1e-9).then_some(v_mult);
            combat_state.external_inertia_multiplier = ((in_mult - 1.0).abs() > 1e-9).then_some(in_mult);
        }
    } else {
        match env_effect {
            "Pulsar" => {
                combat_state.env_max_shield_multiplier = Some(1.30);
                combat_state.env_sig_multiplier = Some(1.30);
            }
            "Wolf-Rayet" => {
                combat_state.env_max_armor_multiplier = Some(1.30);
                combat_state.env_sig_multiplier = Some(0.85);
            }
            "Black Hole" => {
                combat_state.external_velocity_multiplier = Some(1.30);
                combat_state.external_inertia_multiplier = Some(1.15);
            }
            "Cataclysmic Variable" => {
                combat_state.env_max_cap_multiplier = Some(1.30);
            }
            _ => {}
        }
    }
    combat_state.recompute_attributes(&mut new_ball);
    combat_state.shield_hp = combat_state.max_shield_hp;
    combat_state.armor_hp = combat_state.max_armor_hp;
    combat_state.capacitor = combat_state.max_capacitor;
    if let Some(pcs) = prev_cs {
        let s_frac = (pcs.shield_hp / pcs.max_shield_hp.max(1.0)).clamp(0.0, 1.0);
        let a_frac = (pcs.armor_hp / pcs.max_armor_hp.max(1.0)).clamp(0.0, 1.0);
        let h_frac = (pcs.structure_hp / pcs.max_structure_hp.max(1.0)).clamp(0.0, 1.0);
        let c_frac = (pcs.capacitor / pcs.max_capacitor.max(1.0)).clamp(0.0, 1.0);
        combat_state.shield_hp = combat_state.max_shield_hp * s_frac;
        combat_state.armor_hp = combat_state.max_armor_hp * a_frac;
        combat_state.structure_hp = combat_state.max_structure_hp * h_frac;
        combat_state.capacitor = combat_state.max_capacitor * c_frac;
    }
    let mut slim_meta = ctx.build_ship_slim_meta(char_id, new_ball.type_id);
    slim_meta.is_cloaked = true;
    (new_ball, combat_state, slim_meta)
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
async fn spawn_arriving_wormhole_ship(
    ctx: &ServerContext,
    char_id: i64,
    ship_id: i64,
    dest_sys_id: SolarSystemId,
    dest_handle_opt: Option<crate::system_actor::SystemHandle>,
    now_unix: u64,
    taken: crate::system_actor::TakenBall,
    exit_wh_pos: DVec3,
    env_effect: &str,
) -> Result<(), BridgeRpcError> {
    let (new_ball, combat_state, slim_meta) =
        build_arriving_wormhole_ship_bundle(ctx, char_id, ship_id, dest_sys_id, taken, exit_wh_pos, env_effect);
    let new_handle = match dest_handle_opt {
        Some(h) => h,
        None => ctx
            .systems
            .wake_for_session_arrival_async(
                dest_sys_id,
                crate::system_actor::SessionArrivalWakeReason::Jump,
            )
            .await
            .map_err(|e| {
                system_transition_failed_error(format!(
                    "Failed to activate destination solar system {dest_sys_id}: {e}"
                ))
            })?,
    };
    let spawn_tick = new_handle
        .spawn_ball_with_meta(new_ball, combat_state, slim_meta)
        .await
        .map_err(|e| {
            system_transition_failed_error(format!(
                "Failed to spawn ship {ship_id} in solar system {dest_sys_id}: {e}"
            ))
        })?;
    record_session_change_timer(ctx, char_id, now_unix, dest_sys_id, spawn_tick, "wormhole_jump");
    crate::services::combat_crimewatch::schedule_highsec_criminal_concord_if_needed(
        ctx,
        char_id,
        ship_id,
        dest_sys_id,
        now_unix,
    );
    Ok(())
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
async fn complete_cosmic_wormhole_arrival(
    ctx: &ServerContext,
    session: &mut SessionState,
    char_id: i64,
    ship_id: i64,
    now_unix: u64,
    ship_mass: f64,
    prop_mass_add: f64,
    dest_handle_opt: Option<crate::system_actor::SystemHandle>,
    taken: crate::system_actor::TakenBall,
    info: CosmicWormholeJumpedInfo,
    post_summary: CosmicWormholePostTxSummary,
) -> Option<Result<PyRep, BridgeRpcError>> {
    let CosmicWormholeJumpedInfo {
        dest_sys_id,
        wh_item_id,
        exit_wh_id,
        sig_id_str,
        remaining_mass,
        max_jump_mass,
        mass_stage,
        wh_size,
        life_stage,
        wh_age,
        is_collapsed,
        buckets,
        updated_sys_id,
    } = info;
    let CosmicWormholePostTxSummary {
        rep_sig_id,
        rep_wh_id,
        rep_wh_type_id,
        fallback_exit_pos,
    } = post_summary;
    let _ = ctx.execute_session_transition_sync(
        Some(session),
        crate::router::SessionTransitionSpec::for_kind(
            char_id,
            crate::router::TransitionKind::JumpSystem { solar_system_id: updated_sys_id },
            "wormhole_jump",
        )
        .with_apply_db(false)
        .with_emit_on_session_changed(false),
    );
    crate::services::map_service::record_solar_system_jump(ctx, char_id, dest_sys_id);

    let exit_wh_pos = resolve_cosmic_wormhole_exit_pos(
        ctx,
        dest_sys_id,
        dest_handle_opt.as_ref(),
        exit_wh_id,
        fallback_exit_pos,
    )
    .await;
    let (dest_wh_class, dest_is_thera, dest_is_shattered, env_effect) =
        system_wormhole_profile_sde(&ctx.sde, dest_sys_id);
    if let Err(e) = spawn_arriving_wormhole_ship(
        ctx,
        char_id,
        ship_id,
        dest_sys_id,
        dest_handle_opt,
        now_unix,
        taken,
        exit_wh_pos,
        env_effect,
    )
    .await
    {
        return Some(Err(e));
    }

    let new_beyonce_id = match ctx.bind_object(session, BEYONCE_SVC, dest_sys_id as i64) {
        Ok(b) => b,
        Err(e) => return Some(Err(e)),
    };
    crate::services::serverops_cluster::emit_sim_clock_rebase_on_entry_if_needed(
        ctx,
        char_id,
        dest_sys_id,
    );

    Some(Ok(PyRep::keyval([
        ("success", PyRep::Bool(true)), ("solarSystemID", PyRep::Integer(dest_sys_id as i64)),
        ("destinationSystemID", PyRep::Integer(dest_sys_id as i64)), ("beyonceBoundID", PyRep::Integer(new_beyonce_id as i64)),
        ("wormholeID", PyRep::Integer(wh_item_id)), ("exitWormholeID", PyRep::Integer(exit_wh_id)),
        ("signatureID", PyRep::String(sig_id_str)), ("shipJumpMassKg", PyRep::Real(ship_mass)),
        ("propulsionMassAdditionKg", PyRep::Real(prop_mass_add)), ("remainingMassKg", PyRep::Real(remaining_mass)),
        ("maxJumpMassKg", PyRep::Real(max_jump_mass)), ("massStage", PyRep::String(mass_stage.into())),
        ("massStabilityBucket", PyRep::String(buckets.mass_stability_bucket.into())),
        ("massStabilityDescription", PyRep::String(buckets.mass_stability_description.into())),
        ("wormholeSize", PyRep::Real(wh_size)), ("lifetimeStage", PyRep::String(life_stage.into())),
        ("lifetimeBucket", PyRep::String(buckets.lifetime_bucket.into())),
        ("lifetimeDescription", PyRep::String(buckets.lifetime_description.into())),
        ("wormholeAge", PyRep::Integer(wh_age)), ("collapsed", PyRep::Bool(is_collapsed)),
        ("replacementSignatureID", rep_sig_id.map(PyRep::String).unwrap_or(PyRep::None)),
        ("replacementWormholeID", rep_wh_id.map(PyRep::Integer).unwrap_or(PyRep::None)),
        ("replacementWormholeTypeID", rep_wh_type_id.map(|t| PyRep::Integer(t as i64)).unwrap_or(PyRep::None)),
        ("wormholeClass", PyRep::Integer(dest_wh_class as i64)), ("isThera", PyRep::Bool(dest_is_thera)),
        ("isShattered", PyRep::Bool(dest_is_shattered)), ("delayedLocal", PyRep::Bool(dest_wh_class > 0)),
        ("environmentalEffect", PyRep::String(env_effect.into())),
    ])))
}

#[cfg(test)]
#[path = "space_docking_cloaking_tests.rs"]
mod space_docking_cloaking_tests;

