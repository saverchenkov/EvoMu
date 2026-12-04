//! `sov_gameplay` — Live Equinox Sovereignty, Mercenary Den, Orbital Skyhook, Entosis & Flex Structure Mechanics (`SO-5`, `Q-8`).
//!
//! Exposes ONLY live server protocol, combat, module, and cluster-tick entrypoints:
//! - Orbital Skyhook anchoring, 1 Hz linear reagent maturity & ship-link silo theft (`sov_gameplay_skyhook`).
//! - Mercenary Den `structureDeployment.Anchor` (`handle_anchor_mercenary_den_rpc`), `beyonce.CallComponentFromClient`
//!   (`handle_mercden_component_call`), live `dogmaIM.Activate` target attack (`apply_mercenary_den_weapon_damage`),
//!   Remote Shield Booster repair (`apply_mercenary_den_shield_repair`), and MTO combat completion (`on_space_entity_destroyed`).
//! - ADM-scaled vulnerability windows (`apply_adm_scaled_vulnerability_window_in_snap`), live Entosis Link activation
//!   validation (`precheck_entosis_activation`, `register_entosis_capture_target`), and elapsed-time ADM-scaled
//!   Entosis Hub reinforcement & Constellation Command Node capture (`tick_entosis_captures`).
//! - Sovereignty Hub combat/prospecting upgrade anomaly spawning, Flex structure upgrade gates
//!   (`require_flex_sov_upgrade_online`), and Tenebrex Cyno Jammer 5-minute spool-up & reinforcement disable
//!   (`is_tenebrex_jammer_active_in_snap`).

#![forbid(unsafe_code)]

#[path = "sov_gameplay_skyhook.rs"]
pub mod sov_gameplay_skyhook;
pub use sov_gameplay_skyhook::*;

#[path = "sov_gameplay_entosis.rs"]
pub mod sov_gameplay_entosis;
pub use sov_gameplay_entosis::*;

use crate::router::{NotificationTarget, ServerContext};
use crate::services::quasar_sov_hub::PendingNotices;
use crate::services::quasar_sov_mercden::{
    cleanup_destroyed_mercenary_den_in_snap, push_definitions_updated_notice_with_sde,
    push_evolution_notice, refresh_activities_with_sde, simulate_den_in_snap_with_sde,
    tick_den_with_sde, with_mercenary_den_workforce_reconcile, MERCENARY_DEN_ABSOLUTE_MAX,
    TYPE_MERCENARY_DEN_MANAGEMENT,
};
use crate::services::sov_services::{
    emit_sov_structures_updated, require_sov_character, sov_fault_into_bridge_rpc_error,
    try_sov_mut_snapshot, TYPE_ORBITAL_SKYHOOK, TYPE_SOVEREIGNTY_HUB,
};
use eve_db::{InventoryFlag, InventoryItemRecord, PersistedMercenaryDen, UpwellStructureRecord};
use eve_destiny::{Ball, MovementMode};
use eve_machonet::SessionState;
use eve_proto::{
    BridgeRpcError, ClientError, InternalFaultKind, ItemQty, PyRep, RejectionFacts, RpcFault,
    UserErrorArg, UserErrorKey,
};
use glam::DVec3;
use std::sync::{Arc, RwLock};

/// SDE group names whose published types are sovereignty structures (`Sovereignty Hub` and
/// `Territorial Claim Unit`). Type IDs are read from the SDE so unpublished QA/test hubs are
/// excluded automatically.
pub const SOV_STRUCTURE_GROUP_NAMES: [&str; 2] = ["Sovereignty Hub", "Territorial Claim Unit"];

/// Published SDE types in the sovereignty-structure groups.
pub fn sov_structure_type_ids(
    sde: &eve_sde::SdeRegistry,
) -> std::collections::BTreeSet<eve_sde::TypeId> {
    let groups: std::collections::BTreeSet<u32> = sde
        .groups
        .values()
        .filter(|g| SOV_STRUCTURE_GROUP_NAMES.contains(&g.name.as_str()))
        .map(|g| g.group_id)
        .collect();
    sde.types
        .values()
        .filter(|t| t.published && groups.contains(&t.group_id))
        .map(|t| t.type_id)
        .collect()
}

/// SDE type ID for Mercenary Den (`85230`).
pub use crate::services::quasar_sov_mercden::TYPE_MERCENARY_DEN;
/// SDE type ID for Infomorph Decryption Key (`85746`).
pub const TYPE_INFOMORPH_DECRYPTION_KEY: u32 = 85_746;
/// Maximum anchoring & extraction distance from a Temperate planet's Orbital Skyhook (`10,000 m`).
pub const MERC_DEN_MAX_SKYHOOK_DIST_M: f64 = 10_000.0;
/// Mercenary Den reinforcement duration (24 hours = `86,400 s`).
pub const MERC_DEN_REINFORCEMENT_SECS: u64 = 24 * 3_600;
/// Mercenary Den post-reinforcement vulnerability window (6 hours = `21,600 s`).
pub const MERC_DEN_VULNERABILITY_WINDOW_SECS: u64 = 6 * 3_600;
/// Base shield & hull HP of an anchored Mercenary Den.
pub const MERC_DEN_BASE_HP: f64 = 5_000.0;

pub(crate) fn flush_quasar_notice_items(
    ctx: &ServerContext,
    items: &[(crate::quasar_gateway::NoticeScope, eve_proto::quasar::GoogleAny)],
    now_unix: u64,
) {
    for (scope, msg) in items {
        let _ = ctx.quasar_gateway.publish_notice(scope.clone(), msg.clone(), now_unix);
    }
}

pub(crate) fn flush_pending_quasar(ctx: &ServerContext, pending: &PendingNotices, now_unix: u64) {
    let items: Vec<_> = pending
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect();
    flush_quasar_notice_items(ctx, &items, now_unix);
}

/// Result of tearing down a Skyhook's runtime state together with its attached Mercenary Dens.
#[derive(Debug, Default)]
pub(crate) struct SkyhookAndDensCleanup {
    pub removed_dens: Vec<(i64, i64)>,
    pub removed_mto_balls: Vec<i64>,
}

/// Cleans up a destroyed or decommissioned Skyhook's runtime maps, its Mercenary Den tax rate,
/// and all attached Mercenary Dens (`skyhook_id`), returning `(den_id, owner_char_id)` pairs
/// and removed MTO site ball IDs for Ballpark and notification cleanup.
pub(crate) fn cleanup_skyhook_and_attached_dens_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    skyhook_id: i64,
) -> SkyhookAndDensCleanup {
    cleanup_destroyed_skyhook_in_snap(snap, skyhook_id);
    snap.sov_runtime.mercenary_den_tax_pct.remove(&skyhook_id);
    let mut attached: Vec<(i64, i64)> = snap
        .sov_runtime
        .mercenary_dens
        .values()
        .filter(|md| md.skyhook_id == skyhook_id)
        .map(|md| (md.den_id, md.owner_char_id))
        .collect();
    attached.sort_unstable_by_key(|(did, _)| *did);
    let mut out = SkyhookAndDensCleanup::default();
    for (did, owner_cid) in attached {
        let (removed_den, mut balls) = cleanup_destroyed_mercenary_den_in_snap(snap, did);
        let owner = removed_den.map(|d| d.owner_char_id).unwrap_or(owner_cid);
        out.removed_dens.push((did, owner));
        out.removed_mto_balls.append(&mut balls);
    }
    out
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

pub(crate) fn ship_free_cargo_m3_fault(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> Result<f64, RpcFault> {
    let ship_item = snap.items.get(&ship_id).ok_or_else(|| {
        RpcFault::internal(
            InternalFaultKind::NotFound,
            format!("Active ship {ship_id} not found in inventory"),
        )
    })?;
    let cap = ship_item
        .dynamic_attributes
        .get(&38)
        .copied()
        .or_else(|| ctx.sde.types.get(&ship_item.type_id).map(|t| t.capacity))
        .unwrap_or(0.0);
    if cap <= 0.0 {
        return Err(RpcFault::client(ClientError::hold_capacity_error(
            UserErrorKey::NotEnoughCargoSpace,
            0.0,
            0.0,
        )));
    }
    let used: f64 = snap
        .items
        .values()
        .filter(|it| it.location_id == ship_id && it.flag == InventoryFlag::Cargo)
        .map(|it| {
            let unit_vol = ctx.sde.types.get(&it.type_id).map(|t| t.volume).unwrap_or(1.0);
            (it.quantity.max(1) as f64) * unit_vol
        })
        .sum();
    Ok((cap - used).max(0.0))
}

#[cfg(test)]
pub(crate) fn ship_free_cargo_m3(
    ctx: &ServerContext,
    snap: &eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> Result<f64, BridgeRpcError> {
    ship_free_cargo_m3_fault(ctx, snap, ship_id).map_err(sov_fault_into_bridge_rpc_error)
}

// =========================================================================
// 1. Mercenary Den Anchoring, Component Extraction, Combat & Repair
// =========================================================================

/// Returns `true` iff `sys_id` is claimable sovereign null-security space (excludes high/low-sec,
/// wormholes, Zarzakh `30100000`, Pochven `10000070`, and NPC-sovereignty constellations/regions).
pub fn is_claimable_nullsec_system(sde: &eve_sde::SdeRegistry, sys_id: u32) -> bool {
    let Some(s) = sde.solar_systems.get(&sys_id) else {
        return false;
    };
    if s.security_status > 0.0 || sys_id >= 31_000_000 || sys_id == 30_100_000 || s.region_id == 10_000_070 {
        return false;
    }
    sde.constellations.get(&s.constellation_id).and_then(|c| c.faction_id).is_none()
        && sde.regions.get(&s.region_id).and_then(|r| r.faction_id).is_none()
}

/// Live `structureDeployment.Anchor` / `posMgr.AnchorStructure` handler for `TYPE_MERCENARY_DEN` (`85230`).
pub async fn handle_anchor_mercenary_den_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    handle_anchor_mercenary_den_rpc_fault(ctx, session, args)
        .await
        .map_err(sov_fault_into_bridge_rpc_error)
}

async fn handle_anchor_mercenary_den_rpc_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, RpcFault> {
    let (_, char_id) = require_sov_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(RpcFault::client(ClientError::rejected(
            UserErrorKey::CantShipNotPresent,
            RejectionFacts::ShipNotInSpace {
                ship_id: session.ship_id.unwrap_or(0),
                char_id: Some(char_id),
                solar_system_id: session.solar_system_id,
                action: "anchor_mercenary_den".into(),
            },
        )));
    }
    let sys_id = session.solar_system_id.ok_or_else(|| {
        RpcFault::session_mismatch("No active solar system")
    })?;
    let ship_id = session.ship_id.filter(|&id| id > 0).ok_or_else(|| {
        RpcFault::session_mismatch("Active ship required in space")
    })?;
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let ship_ball_opt = match sys_handle_opt {
        Some(ref sys_handle) => sys_handle.get_ball_snapshot(ship_id).await.ok().flatten(),
        None => None,
    };
    let (Some(sys_handle), Some((_, ship_ball))) = (sys_handle_opt, ship_ball_opt) else {
        return Err(RpcFault::client(ClientError::rejected(
            UserErrorKey::CantShipNotPresent,
            RejectionFacts::ShipNotInSpace {
                ship_id,
                char_id: Some(char_id),
                solar_system_id: Some(sys_id),
                action: "anchor_mercenary_den".into(),
            },
        )));
    };
    if let Err(e) = crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
        Some(&sys_handle),
        &ship_ball,
        eve_proto::WarpCommand::AnchorStructureOrOrbital,
        "anchor_mercenary_den",
        true,
    ) {
        return Err(RpcFault::client(
            e.client_error
                .as_deref()
                .cloned()
                .unwrap_or_else(|| ClientError::CustomInfo(e.message)),
        ));
    }

    let first_arg = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let notify_item_id = ctx.db.with_snapshot(|snap| {
        if first_arg > 0 && first_arg != i64::from(TYPE_MERCENARY_DEN) {
            first_arg
        } else {
            snap.items
                .values()
                .filter(|i| {
                    i.owner_id == char_id
                        && i.location_id == ship_id
                        && i.flag == InventoryFlag::Cargo
                        && i.type_id == TYPE_MERCENARY_DEN
                        && i.quantity >= 1
                })
                .map(|i| i.item_id)
                .min()
                .unwrap_or(first_arg)
        }
    });
    let emit_invalid = |reason: &str| {
        ctx.emit_typed(
            NotificationTarget::Character(char_id),
            crate::router::notify_registry::OnMercenaryDenRegistrationInvalid {
                notify_msg: reason.to_string(),
                notify_args: PyRep::Dict(vec![(
                    PyRep::String("itemID".into()),
                    PyRep::Integer(notify_item_id),
                )]),
            },
        );
    };
    if !is_claimable_nullsec_system(&ctx.sde, sys_id) {
        emit_invalid("SovereigntyNullsecRequired");
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::CantAnchor,
            [("type", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN)))],
        )));
    }

    // Support both V24 `structureDeployment.Anchor` 10-arg calls (`itemID, x, z, yaw, profileID,
    // structureName, bio, reinforceWeekday, reinforceHour, extraConfig`) and 1..=3 arg calls.
    let (explicit_skyhook_id, explicit_planet_id, custom_xz, custom_name) = if args.len() >= 4 {
        let extra = args.get(9);
        let xz = args
            .get(1)
            .and_then(|a| a.as_f64())
            .zip(args.get(2).and_then(|a| a.as_f64()))
            .filter(|(x, z)| x.is_finite() && z.is_finite());
        let name = args
            .get(5)
            .and_then(|a| a.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        (
            extract_extra_var(extra, "skyhookID").filter(|&v| v > 0),
            extract_extra_var(extra, "planetID").filter(|&v| v > 0),
            xz,
            name,
        )
    } else {
        (
            args.get(1).and_then(|a| a.as_i64()).filter(|&v| v > 0),
            args.get(2).and_then(|a| a.as_i64()).filter(|&v| v > 0),
            None,
            None,
        )
    };

    // Resolve host Skyhook in system and measure live ship-to-Skyhook distance.
    let candidates: Vec<(i64, DVec3, Option<i64>)> = ctx.db.with_snapshot(|snap| {
        snap.structures
            .values()
            .filter(|st| {
                st.type_id == TYPE_ORBITAL_SKYHOOK
                    && st.solar_system_id == sys_id
                    && !st.state.eq_ignore_ascii_case("destroyed")
                    && explicit_skyhook_id.is_none_or(|want| st.structure_id == want)
            })
            .map(|st| {
                let pid = snap.sov_runtime.skyhook_planets.get(&st.structure_id).copied();
                (st.structure_id, DVec3::from_array(st.position), pid)
            })
            .collect()
    });
    if candidates.is_empty() {
        emit_invalid("SkyhookNotFound");
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedRequiresNearbySkyhook,
            [
                ("minDistance", UserErrorArg::Real(MERC_DEN_MAX_SKYHOOK_DIST_M)),
                ("typeID", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN))),
            ],
        )));
    }

    let mut chosen: Option<(i64, DVec3, Option<i64>, f64)> = None;
    for (sh_id, fallback_pos, pid) in candidates {
        let sh_pos = sys_handle
            .get_ball_snapshot(sh_id)
            .await
            .ok()
            .flatten()
            .map(|(_, b)| b.position)
            .unwrap_or(fallback_pos);
        let dist = (ship_ball.position.distance(sh_pos) - ship_ball.radius - 500.0).max(0.0);
        if chosen.as_ref().is_none_or(|c| dist < c.3) {
            chosen = Some((sh_id, sh_pos, pid, dist));
        }
    }
    let (skyhook_id, sh_pos, skyhook_planet_opt, dist_m) = chosen.expect("non-empty candidates");
    let deploy_dist_m = custom_xz
        .map(|(x, z)| (DVec3::new(x, sh_pos.y, z).distance(sh_pos) - 500.0).max(0.0))
        .unwrap_or(0.0);
    if dist_m > MERC_DEN_MAX_SKYHOOK_DIST_M || deploy_dist_m > MERC_DEN_MAX_SKYHOOK_DIST_M {
        emit_invalid("MercenaryDenTooFarFromSkyhook");
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedRequiresNearbySkyhook,
            [
                ("minDistance", UserErrorArg::Real(MERC_DEN_MAX_SKYHOOK_DIST_M)),
                ("typeID", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN))),
            ],
        )));
    }

    let planet_id = match (skyhook_planet_opt, explicit_planet_id) {
        (Some(sp), Some(ep)) if sp != ep => {
            emit_invalid("DenPlanetMismatch");
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidArgument,
                format!("Planet {ep} does not match Skyhook {skyhook_id} planet {sp}"),
            ));
        }
        (Some(sp), _) => sp,
        (None, Some(ep)) => ep,
        (None, None) => {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidState,
                format!("Orbital Skyhook {skyhook_id} has no bound planet"),
            ));
        }
    };
    let is_temperate = ctx
        .sde
        .celestials_in_system(sys_id)
        .iter()
        .any(|c| c.celestial_id == planet_id && c.type_id == 11);
    if !is_temperate {
        emit_invalid("PlanetNotTemperate");
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::MercenaryDenDeploymentFailedMustBeTemperatePlanet,
            [("typeID", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN)))],
        )));
    }

    let now = ctx.now_unix();
    let pending: PendingNotices = Arc::new(RwLock::new(Vec::new()));
    let den_pos = custom_xz
        .map(|(x, z)| DVec3::new(x, sh_pos.y, z))
        .unwrap_or_else(|| DVec3::new(sh_pos.x + 2_500.0, sh_pos.y, sh_pos.z));
    let den_name = custom_name.unwrap_or_else(|| format!("Mercenary Den ({char_id})"));

    let den_id_res = try_sov_mut_snapshot(&ctx.db, |snap| {
        if snap
            .system_states
            .get(&sys_id)
            .and_then(|s| s.sov_alliance_id)
            .is_none()
        {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidState,
                format!("System {sys_id} does not have claimed sovereignty"),
            ));
        }
        let skill_lvl = snap
            .skills
            .get(&char_id)
            .and_then(|m| m.get(&TYPE_MERCENARY_DEN_MANAGEMENT))
            .map(|r| u64::from(r.level))
            .unwrap_or(0)
            .min(MERCENARY_DEN_ABSOLUTE_MAX);
        let owned = snap
            .sov_runtime
            .mercenary_dens
            .values()
            .filter(|d| d.owner_char_id == char_id)
            .count() as u64;
        if skill_lvl == 0 || owned >= skill_lvl {
            if skill_lvl >= MERCENARY_DEN_ABSOLUTE_MAX {
                return Err(RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::MercenaryDenDeploymentFailedMaximumDensReached,
                    [("typeID", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN)))],
                )));
            }
            let req_level = (skill_lvl + 1).min(MERCENARY_DEN_ABSOLUTE_MAX);
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::MercenaryDenDeploymentFailedSkillLimits,
                [
                    ("typeID", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN))),
                    (
                        "skillTypeID",
                        UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN_MANAGEMENT)),
                    ),
                    ("level", UserErrorArg::Int(req_level as i64)),
                ],
            )));
        }
        if snap
            .sov_runtime
            .mercenary_dens
            .values()
            .any(|d| d.skyhook_id == skyhook_id)
        {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::MercenaryDenDeploymentFailedSkyhookAlreadyOccupied,
                [("typeID", UserErrorArg::Int(i64::from(TYPE_MERCENARY_DEN)))],
            )));
        }
        let item_id = if first_arg > 0 && first_arg != i64::from(TYPE_MERCENARY_DEN) {
            let it = snap.items.get(&first_arg).filter(|i| i.type_id == TYPE_MERCENARY_DEN && i.quantity >= 1).ok_or_else(|| {
                RpcFault::internal(
                    InternalFaultKind::NotFound,
                    format!("Mercenary Den item {first_arg} not found"),
                )
            })?;
            if it.owner_id != char_id {
                return Err(RpcFault::client(ClientError::rejected(
                    UserErrorKey::CantDoThatWithSomeoneElsesStuff,
                    RejectionFacts::OwnershipOrLocationViolation {
                        item_id: first_arg,
                        owner_id: Some(it.owner_id),
                        location_id: Some(it.location_id),
                        required_owner_id: Some(char_id),
                        required_location_id: Some(ship_id),
                    },
                )));
            }
            if it.location_id != ship_id || it.flag != InventoryFlag::Cargo {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    format!("Mercenary Den item {first_arg} must be in active ship cargo"),
                ));
            }
            if snap.is_item_or_ancestor_locked_or_impounded(first_arg) {
                return Err(RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::ItemLocked,
                    [("item", UserErrorArg::Str(format!("Mercenary Den item {first_arg}")))],
                )));
            }
            first_arg
        } else {
            snap.items
                .values()
                .filter(|i| {
                    i.owner_id == char_id
                        && i.location_id == ship_id
                        && i.flag == InventoryFlag::Cargo
                        && i.type_id == TYPE_MERCENARY_DEN
                        && i.quantity >= 1
                        && snap
                            .validate_item_for_consumption(
                                i,
                                &eve_db::ConsumeExactOptions {
                                    active_ship_id: Some(ship_id),
                                    ..eve_db::ConsumeExactOptions::for_owner_exact(
                                        Some(char_id),
                                        i.owner_id,
                                        eve_db::ItemClassPolicy::ExactAssembledItem,
                                    )
                                },
                            )
                            .is_ok()
                })
                .map(|i| i.item_id)
                .min()
                .ok_or_else(|| {
                    RpcFault::internal(
                        InternalFaultKind::NotFound,
                        "Ship cargo does not contain an unlocked Mercenary Den (85230)",
                    )
                })?
        };
        snap.consume_exact_item_quantity(
            item_id,
            1,
            eve_db::ConsumeExactOptions::for_owner_exact(
                Some(char_id),
                char_id,
                eve_db::ItemClassPolicy::ExactAssembledItem,
            ),
        )
        .map_err(|e| RpcFault::internal(InternalFaultKind::InvalidState, e.to_string()))?;

        snap.next_entity_id += 1;
        let den_id = snap.next_entity_id;
        let pos_arr = [den_pos.x, den_pos.y, den_pos.z];
        snap.structures.insert(
            den_id,
            UpwellStructureRecord {
                structure_id: den_id,
                type_id: TYPE_MERCENARY_DEN,
                owner_corp_id: 0,
                solar_system_id: sys_id,
                name: den_name,
                position: pos_arr,
                state: "ShieldVulnerable".into(),
                quantum_core_installed: true,
                fuel_blocks: 100,
                shield_hp: MERC_DEN_BASE_HP,
                armor_hp: MERC_DEN_BASE_HP,
                hull_hp: MERC_DEN_BASE_HP,
                reinforced_until_unix: 0,
                last_damage_tick: 0,
                last_damage_unix: 0,
                self_destruct_at_unix: None,
            },
        );
        let den = PersistedMercenaryDen {
            den_id,
            owner_char_id: char_id,
            skyhook_id,
            solar_system_id: sys_id,
            planet_id,
            type_id: TYPE_MERCENARY_DEN,
            enabled: true,
            cargo_extraction_enabled: true,
            development_level: 0,
            anarchy_level: 0,
            simulated_at_unix: now,
            infomorphs: 0,
            next_activity_generation_unix: now,
        };
        push_definitions_updated_notice_with_sde(&pending, Some(&ctx.sde), &den);
        snap.sov_runtime.mercenary_dens.insert(den_id, den);
        snap.sov_runtime
            .mercenary_den_reinforcement
            .insert(den_id, (0, 0, 100));
        snap.sov_runtime.mercenary_den_tax_pct.entry(skyhook_id).or_insert(0);
        refresh_activities_with_sde(snap, Some(&ctx.sde), &pending, den_id, now);
        Ok(den_id)
    });

    let den_id = match den_id_res {
        Ok(id) => id,
        Err(err) => {
            match &err {
                RpcFault::Client(ce) => match ce.as_user_error().map(|(k, _)| k) {
                    Some(
                        UserErrorKey::MercenaryDenDeploymentFailedSkillLimits
                        | UserErrorKey::MercenaryDenDeploymentFailedMaximumDensReached,
                    ) => emit_invalid("MercenaryDenCapExceeded"),
                    Some(UserErrorKey::MercenaryDenDeploymentFailedSkyhookAlreadyOccupied) => {
                        emit_invalid("MercenaryDenAlreadyAnchoredOnSkyhook")
                    }
                    _ => {}
                },
                RpcFault::Internal {
                    kind: InternalFaultKind::InvalidState,
                    detail,
                } if detail.contains("claimed sovereignty") => {
                    emit_invalid("SovereigntyNotClaimed");
                }
                _ => {}
            }
            return Err(err);
        }
    };

    let _ = sys_handle
        .spawn_ball(Ball {
            id: den_id,
            type_id: TYPE_MERCENARY_DEN,
            position: den_pos,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 0.0,
            mass: 1.0e7,
            radius: 150.0,
            speed_fraction: 0.0,
            mode: MovementMode::Rigid,
        })
        .await;
    flush_pending_quasar(ctx, &pending, now);
    ctx.emit_typed(
        NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnMercenaryDenRegistrationSuccess {
            notify_msg: "MercenaryDenRegistered".to_string(),
            notify_args: PyRep::Dict(vec![(
                PyRep::String("itemID".into()),
                PyRep::Integer(den_id),
            )]),
        },
    );
    emit_sov_structures_updated(ctx, sys_id, &[den_id]);
    Ok(PyRep::keyval([
        ("structureID", PyRep::Integer(den_id)),
        ("denID", PyRep::Integer(den_id)),
        ("skyhookID", PyRep::Integer(skyhook_id)),
        ("ownerCharID", PyRep::Integer(char_id)),
        ("typeID", PyRep::Integer(TYPE_MERCENARY_DEN as i64)),
    ]))
}

/// Live `beyonce.CallComponentFromClient` handler for `comp_name == "mercenaryDen"`.
pub async fn handle_mercden_component_call(
    ctx: &ServerContext,
    session: &SessionState,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    den_id: i64,
    comp_name: &str,
    comp_method: &str,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    handle_mercden_component_call_fault(
        ctx,
        session,
        sys_id,
        char_id,
        ship_id,
        den_id,
        comp_name,
        comp_method,
        args,
    )
    .await
    .map_err(sov_fault_into_bridge_rpc_error)
}

#[allow(clippy::too_many_arguments)]
async fn handle_mercden_component_call_fault(
    ctx: &ServerContext,
    _session: &SessionState,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    den_id: i64,
    comp_name: &str,
    comp_method: &str,
    _args: &[PyRep],
) -> Result<PyRep, RpcFault> {
    if !matches!(
        comp_method,
        "extract_infomorphs_to_ship" | "ExtractInfomorphsToShip" | "extract_infomorphs"
    ) {
        return Err(RpcFault::internal(
            InternalFaultKind::NotSupported,
            format!("Unsupported Mercenary Den component method {comp_name}.{comp_method}"),
        ));
    }
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let ship_ball_opt = match sys_handle_opt {
        Some(ref sys_handle) => sys_handle.get_ball_snapshot(ship_id).await.ok().flatten(),
        None => None,
    };
    let (Some(sys_handle), Some((_, ship_ball))) = (sys_handle_opt, ship_ball_opt) else {
        return Err(RpcFault::client(ClientError::rejected(
            UserErrorKey::CantShipNotPresent,
            RejectionFacts::ShipNotInSpace {
                ship_id,
                char_id: Some(char_id),
                solar_system_id: Some(sys_id),
                action: "mercden_component_call".into(),
            },
        )));
    };
    let den_pos = ctx
        .db
        .with_snapshot(|s| s.structures.get(&den_id).map(|st| (st.solar_system_id, st.position)))
        .ok_or_else(|| {
            RpcFault::internal(
                InternalFaultKind::NotFound,
                format!("Mercenary Den {den_id} not found"),
            )
        })?;
    if den_pos.0 != sys_id {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::MercenaryDenMustBeInShipInSolarsystem,
        )));
    }
    let live_den_pos = sys_handle
        .get_ball_snapshot(den_id)
        .await
        .ok()
        .flatten()
        .map(|(_, b)| b.position)
        .unwrap_or_else(|| DVec3::from_array(den_pos.1));
    let dist = (ship_ball.position.distance(live_den_pos) - ship_ball.radius - 150.0).max(0.0);
    if dist > MERC_DEN_MAX_SKYHOOK_DIST_M {
        let target_name = crate::services::inventory_fitting::resolve_target_display_name(ctx, den_id);
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::TargetNotWithinRangeGeneric,
            [
                ("targetName", UserErrorArg::Str(target_name)),
                ("desiredRange", UserErrorArg::Real(MERC_DEN_MAX_SKYHOOK_DIST_M)),
            ],
        )));
    }

    let now = ctx.now_unix();
    let pending: PendingNotices = Arc::new(RwLock::new(Vec::new()));
    let (owner_share, tax_share) = try_sov_mut_snapshot(&ctx.db, |snap| {
        let reinf = snap
            .sov_runtime
            .mercenary_den_reinforcement
            .get(&den_id)
            .copied()
            .unwrap_or((0, 0, 100));
        let den_check = snap
            .sov_runtime
            .mercenary_dens
            .get(&den_id)
            .cloned()
            .ok_or_else(|| {
                RpcFault::internal(
                    InternalFaultKind::NotFound,
                    format!("Mercenary Den {den_id} not found"),
                )
            })?;
        if den_check.owner_char_id != char_id {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::MercenaryDenUnknown,
            )));
        }
        if !den_check.enabled || now < reinf.0 {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::MercenaryDenExtractionDeniedReinforced,
            )));
        }
        if reinf.2 < 50 {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::MercenaryDenExtractionWithoutShieldHp,
                [
                    ("minShieldHpPercent", UserErrorArg::Int(50)),
                    ("currentShieldHpPercent", UserErrorArg::Int(i64::from(reinf.2))),
                ],
            )));
        }
        let free_m3 = ship_free_cargo_m3_fault(ctx, snap, ship_id)?;
        let unit_vol = ctx
            .sde
            .types
            .get(&TYPE_INFOMORPH_DECRYPTION_KEY)
            .map(|t| t.volume)
            .unwrap_or(0.01)
            .max(1e-6);
        let max_owner_units = ((free_m3 + 1e-9) / unit_vol).floor() as u32;
        tick_den_with_sde(snap, Some(&ctx.sde), &pending, den_id, now);
        let den_mut = snap.sov_runtime.mercenary_dens.get(&den_id).expect("checked");
        let total = den_mut.infomorphs;
        if total == 0 {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidState,
                "Mercenary Den currently holds 0 Infomorph Decryption Keys",
            ));
        }
        let skyhook_id = den_mut.skyhook_id;
        let tax_pct = u32::from(
            snap.sov_runtime
                .mercenary_den_tax_pct
                .get(&skyhook_id)
                .copied()
                .unwrap_or(0)
                .min(100),
        );
        let full_tax_qty = (total.saturating_mul(tax_pct)) / 100;
        let full_owner_qty = total.saturating_sub(full_tax_qty);
        if full_owner_qty > 0 && max_owner_units == 0 {
            return Err(RpcFault::client(ClientError::hold_capacity_error(
                UserErrorKey::NotEnoughCargoSpace,
                unit_vol,
                free_m3.max(0.0),
            )));
        }
        let extracted_total = if max_owner_units >= full_owner_qty || tax_pct >= 100 {
            total
        } else {
            let scaled = (u64::from(max_owner_units) * 100) / u64::from(100 - tax_pct);
            u32::try_from(scaled.min(u64::from(total))).unwrap_or(total)
        };
        if extracted_total == 0 {
            return Err(RpcFault::client(ClientError::hold_capacity_error(
                UserErrorKey::NotEnoughCargoSpace,
                unit_vol,
                free_m3.max(0.0),
            )));
        }
        let den_mut = snap.sov_runtime.mercenary_dens.get_mut(&den_id).expect("checked");
        den_mut.infomorphs = total.saturating_sub(extracted_total);
        let tax_qty = (extracted_total.saturating_mul(tax_pct)) / 100;
        let owner_qty = extracted_total.saturating_sub(tax_qty);

        if let Ok(owner_qty_i32) = ItemQty::try_from_u32(owner_qty)
            .map(|q| q.try_into_stack_i32().unwrap_or(i32::MAX))
        {
            snap.next_entity_id += 1;
            let item_id = snap.next_entity_id;
            snap.items.insert(
                item_id,
                InventoryItemRecord {
                    item_id,
                    type_id: TYPE_INFOMORPH_DECRYPTION_KEY,
                    owner_id: char_id,
                    location_id: ship_id,
                    flag: InventoryFlag::Cargo,
                    quantity: owner_qty_i32,
                    ..Default::default()
                },
            );
        }
        if let Ok(tax_qty_i32) = ItemQty::try_from_u32(tax_qty)
            .map(|q| q.try_into_stack_i32().unwrap_or(i32::MAX))
        {
            let sov_corp = snap
                .structures
                .get(&skyhook_id)
                .map(|s| s.owner_corp_id)
                .unwrap_or(0);
            snap.next_entity_id += 1;
            let tax_item_id = snap.next_entity_id;
            snap.items.insert(
                tax_item_id,
                InventoryItemRecord {
                    item_id: tax_item_id,
                    type_id: TYPE_INFOMORPH_DECRYPTION_KEY,
                    owner_id: sov_corp.max(char_id),
                    location_id: skyhook_id,
                    flag: InventoryFlag::Hangar,
                    quantity: tax_qty_i32,
                    ..Default::default()
                },
            );
        }
        Ok((owner_qty, tax_qty))
    })?;
    flush_pending_quasar(ctx, &pending, now);
    Ok(PyRep::keyval([
        ("denID", PyRep::Integer(den_id)),
        ("ownerShare", PyRep::Integer(owner_share as i64)),
        ("taxShare", PyRep::Integer(tax_share as i64)),
        ("typeID", PyRep::Integer(TYPE_INFOMORPH_DECRYPTION_KEY as i64)),
    ]))
}

/// Restores a Mercenary Den to `ShieldVulnerable` (`100%` shield) after its post-reinforcement
/// vulnerability window expires, re-enabling the Den and reconciling Sovereignty Hub workforce.
pub(crate) fn recover_mercenary_den_from_vuln_expiry(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: Option<&eve_sde::SdeRegistry>,
    pending: &PendingNotices,
    den_id: i64,
    now: u64,
) {
    with_mercenary_den_workforce_reconcile(snap, sde, pending, den_id, now, |snap| {
        if let Some(st) = snap.structures.get_mut(&den_id) {
            st.state = "ShieldVulnerable".into();
            st.shield_hp = MERC_DEN_BASE_HP;
            st.reinforced_until_unix = 0;
        }
        snap.sov_runtime
            .mercenary_den_reinforcement
            .insert(den_id, (0, 0, 100));
        if let Some(den_mut) = snap.sov_runtime.mercenary_dens.get_mut(&den_id) {
            if !den_mut.enabled {
                den_mut.enabled = true;
                den_mut.simulated_at_unix = now;
                push_evolution_notice(pending, den_mut);
            }
        }
    });
}

#[cfg(test)]
pub(crate) fn tick_mercenary_den_reinforcements_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    pending: &PendingNotices,
    now: u64,
) {
    tick_mercenary_den_reinforcements_in_snap_with_sde(snap, None, pending, now);
}

pub(crate) fn tick_mercenary_den_reinforcements_in_snap_with_sde(
    snap: &mut eve_db::WorldStateSnapshot,
    sde: Option<&eve_sde::SdeRegistry>,
    pending: &PendingNotices,
    now: u64,
) {
    let mut entries: Vec<(i64, (u64, u64, u8))> = snap
        .sov_runtime
        .mercenary_den_reinforcement
        .iter()
        .map(|(&id, &v)| (id, v))
        .collect();
    for (&den_id, st) in &snap.structures {
        if st.type_id == TYPE_MERCENARY_DEN
            && matches!(st.state.as_str(), "HullReinforced" | "HullVulnerable")
            && st.reinforced_until_unix > 0
            && !snap.sov_runtime.mercenary_den_reinforcement.contains_key(&den_id)
        {
            if st.state == "HullReinforced" {
                entries.push((den_id, (st.reinforced_until_unix, 0, 0)));
            } else {
                entries.push((den_id, (st.reinforced_until_unix, st.reinforced_until_unix, 0)));
            }
        }
    }
    for (den_id, (reinf_until, vuln_end, _)) in entries {
        let Some((is_destroyed, is_hull_reinf)) = snap
            .structures
            .get(&den_id)
            .map(|st| (st.state.eq_ignore_ascii_case("destroyed"), st.state == "HullReinforced"))
        else {
            continue;
        };
        if is_destroyed {
            continue;
        }
        if vuln_end > 0 && now >= vuln_end {
            recover_mercenary_den_from_vuln_expiry(snap, sde, pending, den_id, now);
        } else if reinf_until > 0 && now >= reinf_until && is_hull_reinf {
            if let Some(st) = snap.structures.get_mut(&den_id) {
                st.state = "HullVulnerable".into();
                if vuln_end == 0 {
                    let next_vuln = reinf_until + 900;
                    st.reinforced_until_unix = next_vuln;
                    snap.sov_runtime
                        .mercenary_den_reinforcement
                        .insert(den_id, (reinf_until, next_vuln, 0));
                }
            }
        }
    }
}

/// Applies live weapon damage (`dogmaIM.Activate`) to a Mercenary Den:
/// - Depleting shield puts the den into a 24h reinforcement with a 6h vulnerability window and disables it.
/// - Attacks during the 24h reinforcement or outside the 6h window are rejected.
/// - Depleting hull inside the 6h vulnerability window destroys the den and rolls a 50% drop per stored stack.
pub async fn apply_mercenary_den_weapon_damage(
    ctx: &ServerContext,
    den_id: i64,
    damage: f64,
) -> Result<PyRep, BridgeRpcError> {
    apply_mercenary_den_weapon_damage_fault(ctx, den_id, damage)
        .await
        .map_err(sov_fault_into_bridge_rpc_error)
}

pub(crate) async fn apply_mercenary_den_weapon_damage_fault(
    ctx: &ServerContext,
    den_id: i64,
    damage: f64,
) -> Result<PyRep, RpcFault> {
    let now = ctx.now_unix();
    let pending: PendingNotices = Arc::new(RwLock::new(Vec::new()));
    enum Outcome {
        Damaged { state: String, shield_hp: f64, hull_hp: f64, reinf_until: u64, vuln_end: u64 },
        Destroyed { sys_id: u32, owner_cid: i64, wreck_id: i64, wreck_type: u32, wreck_pos: [f64; 3], dropped_stacks: usize, dropped_qty: u32, removed_mto_balls: Vec<i64> },
    }
    let wreck_type = ctx
        .sde
        .resolve_wreck_type_id(TYPE_MERCENARY_DEN, None)
        .unwrap_or(86_175);
    let outcome = try_sov_mut_snapshot(&ctx.db, |snap| {
        let (mut reinf_until, mut vuln_end, _) = snap
            .sov_runtime
            .mercenary_den_reinforcement
            .get(&den_id)
            .copied()
            .unwrap_or((0, 0, 100));
        if reinf_until > 0 && now < reinf_until {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::SovStructureReinforcedCantPerformOperation,
                [("structure", UserErrorArg::Str("Mercenary Den".into()))],
            )));
        }
        let Some((sys_id, pos_arr, is_destroyed)) = snap.structures.get(&den_id).map(|st| {
            (
                st.solar_system_id,
                st.position,
                st.state.eq_ignore_ascii_case("destroyed"),
            )
        }) else {
            return Err(RpcFault::internal(
                InternalFaultKind::NotFound,
                format!("Mercenary Den {den_id} not found"),
            ));
        };
        if is_destroyed {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidState,
                format!("Mercenary Den {den_id} is already destroyed"),
            ));
        }
        if vuln_end > 0 && now >= vuln_end {
            reinf_until = 0;
            vuln_end = 0;
            recover_mercenary_den_from_vuln_expiry(snap, Some(&ctx.sde), &pending, den_id, now);
        }
        let st = snap.structures.get_mut(&den_id).expect("checked");
        st.last_damage_unix = now;

        // Phase 1: Shield layer before reinforcement (or while awaiting >=50% repair outside active window).
        if reinf_until == 0 {
            st.shield_hp = (st.shield_hp - damage.max(0.0)).max(0.0);
            let mut shield_pct = ((st.shield_hp / MERC_DEN_BASE_HP) * 100.0).round().clamp(0.0, 100.0) as u8;
            let depleted = st.shield_hp <= 0.0;
            if depleted {
                reinf_until = now + MERC_DEN_REINFORCEMENT_SECS;
                vuln_end = reinf_until + MERC_DEN_VULNERABILITY_WINDOW_SECS;
                shield_pct = 0;
                st.state = "HullReinforced".into();
                st.reinforced_until_unix = reinf_until;
            }
            let st_s = st.state.clone();
            let s_hp = st.shield_hp;
            let h_hp = st.hull_hp;
            if depleted {
                with_mercenary_den_workforce_reconcile(snap, Some(&ctx.sde), &pending, den_id, now, |snap| {
                    if snap.sov_runtime.mercenary_dens.contains_key(&den_id) {
                        let _ = simulate_den_in_snap_with_sde(&mut snap.sov_runtime, Some(&ctx.sde), den_id, now);
                        let den_mut = snap.sov_runtime.mercenary_dens.get_mut(&den_id).expect("checked");
                        den_mut.enabled = false;
                        push_evolution_notice(&pending, den_mut);
                    }
                });
            }
            snap.sov_runtime
                .mercenary_den_reinforcement
                .insert(den_id, (reinf_until, vuln_end, shield_pct));
            return Ok(Outcome::Damaged { state: st_s, shield_hp: s_hp, hull_hp: h_hp, reinf_until, vuln_end });
        }

        // Phase 2: Inside the 6-hour post-reinforcement vulnerability window (`reinf_until <= now < vuln_end`).
        st.state = "HullVulnerable".into();
        st.hull_hp = (st.hull_hp - damage.max(0.0)).max(0.0);
        if st.hull_hp > 0.0 {
            let st_s = st.state.clone();
            let s_hp = st.shield_hp;
            let h_hp = st.hull_hp;
            return Ok(Outcome::Damaged { state: st_s, shield_hp: s_hp, hull_hp: h_hp, reinf_until, vuln_end });
        }

        // Destroyed! Roll 50% drop chance independently for each stored Infomorph Decryption Key stack.
        st.state = "Destroyed".into();
        let (removed_den, removed_mto_balls) = with_mercenary_den_workforce_reconcile(
            snap,
            Some(&ctx.sde),
            &pending,
            den_id,
            now,
            |snap| cleanup_destroyed_mercenary_den_in_snap(snap, den_id),
        );
        let owner_cid = removed_den.as_ref().map(|d| d.owner_char_id).unwrap_or(0);

        let mut stack_sizes: Vec<u32> = Vec::new();
        let item_ids: Vec<i64> = snap
            .items
            .values()
            .filter(|i| i.location_id == den_id && i.type_id == TYPE_INFOMORPH_DECRYPTION_KEY && i.quantity > 0)
            .map(|i| i.item_id)
            .collect();
        for iid in item_ids {
            if let Some(it) = snap.remove_system_cleanup_item(iid) {
                if let Ok(q) = u32::try_from(it.quantity) {
                    stack_sizes.push(q);
                }
            }
        }
        if let Some(den_rec) = &removed_den {
            let full = den_rec.infomorphs / 50;
            let rem = den_rec.infomorphs % 50;
            stack_sizes.extend(std::iter::repeat_n(50, full as usize));
            if rem > 0 {
                stack_sizes.push(rem);
            }
        }

        snap.next_entity_id += 1;
        let wreck_id = snap.next_entity_id;
        snap.items.insert(
            wreck_id,
            InventoryItemRecord {
                item_id: wreck_id,
                type_id: wreck_type,
                owner_id: owner_cid.max(1),
                location_id: i64::from(sys_id),
                quantity: 1,
                singleton: true,
                ..Default::default()
            },
        );
        snap.item_positions.insert(wreck_id, pos_arr);

        let mut dropped_stacks = 0usize;
        let mut dropped_qty = 0u32;
        for (idx, qty) in stack_sizes.into_iter().enumerate() {
            let roll = splitmix64((den_id as u64) ^ ((idx as u64).wrapping_mul(0x9E37_79B9)) ^ u64::from(qty));
            if (roll & 1) == 0 {
                let qty_i32 = ItemQty::try_from_u32(qty)
                    .map_or(1, |q| q.try_into_stack_i32().unwrap_or(i32::MAX));
                dropped_stacks += 1;
                dropped_qty = dropped_qty.saturating_add(u32::try_from(qty_i32).unwrap_or(0));
                snap.next_entity_id += 1;
                let lid = snap.next_entity_id;
                snap.items.insert(
                    lid,
                    InventoryItemRecord {
                        item_id: lid,
                        type_id: TYPE_INFOMORPH_DECRYPTION_KEY,
                        owner_id: owner_cid.max(1),
                        location_id: wreck_id,
                        flag: InventoryFlag::Cargo,
                        quantity: qty_i32,
                        ..Default::default()
                    },
                );
            }
        }
        Ok(Outcome::Destroyed { sys_id, owner_cid, wreck_id, wreck_type, wreck_pos: pos_arr, dropped_stacks, dropped_qty, removed_mto_balls })
    })?;

    flush_pending_quasar(ctx, &pending, now);
    match outcome {
        Outcome::Damaged { state, shield_hp, hull_hp, reinf_until, vuln_end } => Ok(PyRep::keyval([
            ("structureID", PyRep::Integer(den_id)),
            ("state", PyRep::String(state)),
            ("shieldHP", PyRep::Real(shield_hp)),
            ("hullHP", PyRep::Real(hull_hp)),
            ("reinforcedUntil", PyRep::Integer(reinf_until as i64)),
            ("vulnerabilityEnds", PyRep::Integer(vuln_end as i64)),
            ("vulnerabilityEndsAt", PyRep::Integer(vuln_end as i64)),
        ])),
        Outcome::Destroyed { sys_id, owner_cid, wreck_id, wreck_type, wreck_pos, dropped_stacks, dropped_qty, removed_mto_balls } => {
            if let Some(sys_handle) = ctx.systems.get_handle(sys_id) {
                let _ = sys_handle.remove_ball(den_id).await;
                for bid in removed_mto_balls {
                    let _ = sys_handle.remove_ball(bid).await;
                }
                let _ = sys_handle
                    .spawn_ball(Ball {
                        id: wreck_id,
                        type_id: wreck_type,
                        position: DVec3::from_array(wreck_pos),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 0.0,
                        mass: 50_000.0,
                        radius: 40.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Rigid,
                    })
                    .await;
            }
            if owner_cid > 0 {
                ctx.emit_typed(
                    NotificationTarget::Character(owner_cid),
                    crate::router::notify_registry::OnMyMercenaryDenRemoved {
                        notify_msg: "MercenaryDenRemoved".to_string(),
                        notify_args: PyRep::Dict(vec![(
                            PyRep::String("itemID".into()),
                            PyRep::Integer(den_id),
                        )]),
                    },
                );
            }
            emit_sov_structures_updated(ctx, sys_id, &[den_id]);
            Ok(PyRep::keyval([
                ("structureID", PyRep::Integer(den_id)),
                ("state", PyRep::String("Destroyed".into())),
                ("wreckID", PyRep::Integer(wreck_id)),
                ("droppedStacks", PyRep::Integer(dropped_stacks as i64)),
                ("droppedQuantity", PyRep::Integer(dropped_qty as i64)),
            ]))
        }
    }
}

/// Applies Remote Shield Booster (`group_id == 41 | 1697`) repair to a Mercenary Den after its 24h
/// reinforcement timer expires, re-enabling the den once shields reach `>= 50%`.
pub async fn apply_mercenary_den_shield_repair(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    den_id: i64,
    repair_hp: f64,
) -> Result<(u8, bool), BridgeRpcError> {
    apply_mercenary_den_shield_repair_fault(ctx, sys_id, ship_id, den_id, repair_hp)
        .await
        .map_err(sov_fault_into_bridge_rpc_error)
}

async fn apply_mercenary_den_shield_repair_fault(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    den_id: i64,
    repair_hp: f64,
) -> Result<(u8, bool), RpcFault> {
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let ship_ball_opt = match sys_handle_opt {
        Some(ref sys_handle) => sys_handle.get_ball_snapshot(ship_id).await.ok().flatten(),
        None => None,
    };
    let (Some(sys_handle), Some((_, ship_ball))) = (sys_handle_opt, ship_ball_opt) else {
        return Err(RpcFault::client(ClientError::rejected(
            UserErrorKey::CantShipNotPresent,
            RejectionFacts::ShipNotInSpace {
                ship_id,
                char_id: None,
                solar_system_id: Some(sys_id),
                action: "mercenary_den_shield_repair".into(),
            },
        )));
    };
    let den_pos_opt = ctx
        .db
        .with_snapshot(|s| s.structures.get(&den_id).map(|st| (st.solar_system_id, st.position)));
    let Some((den_sys, pos_arr)) = den_pos_opt else {
        return Err(RpcFault::internal(
            InternalFaultKind::NotFound,
            format!("Mercenary Den {den_id} not found"),
        ));
    };
    if den_sys != sys_id {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidState,
            "Mercenary Den is not in the same solar system",
        ));
    }
    let den_pos = sys_handle
        .get_ball_snapshot(den_id)
        .await
        .ok()
        .flatten()
        .map(|(_, b)| b.position)
        .unwrap_or_else(|| DVec3::from_array(pos_arr));
    let den_dist = ship_ball.position.distance(den_pos);
    if den_dist > 50_000.0 {
        return Err(RpcFault::client(ClientError::target_too_far(
            crate::services::inventory_fitting::resolve_target_display_name(ctx, den_id),
            ship_ball.type_id as i64,
            den_dist,
        )));
    }

    let now = ctx.now_unix();
    let pending: PendingNotices = Arc::new(RwLock::new(Vec::new()));
    let res = try_sov_mut_snapshot(&ctx.db, |snap| {
        let (mut reinf_until, mut vuln_end, _) = snap
            .sov_runtime
            .mercenary_den_reinforcement
            .get(&den_id)
            .copied()
            .unwrap_or((0, 0, 100));
        if reinf_until > 0 && now < reinf_until {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::SovStructureReinforcedCantPerformOperation,
                [("structure", UserErrorArg::Str("Mercenary Den".into()))],
            )));
        }
        let is_destroyed = match snap.structures.get(&den_id) {
            Some(st) => st.state.eq_ignore_ascii_case("destroyed"),
            None => {
                return Err(RpcFault::internal(
                    InternalFaultKind::NotFound,
                    format!("Mercenary Den {den_id} not found"),
                ));
            }
        };
        if is_destroyed {
            return Err(RpcFault::internal(
                InternalFaultKind::InvalidState,
                format!("Mercenary Den {den_id} is already destroyed"),
            ));
        }
        let was_enabled = snap
            .sov_runtime
            .mercenary_dens
            .get(&den_id)
            .is_some_and(|d| d.enabled);
        let mut recovered_from_expiry = false;
        if vuln_end > 0 && now >= vuln_end {
            reinf_until = 0;
            vuln_end = 0;
            recovered_from_expiry = true;
            recover_mercenary_den_from_vuln_expiry(snap, Some(&ctx.sde), &pending, den_id, now);
        }
        let st = snap.structures.get_mut(&den_id).expect("checked");
        st.shield_hp = (st.shield_hp + repair_hp.max(500.0)).min(MERC_DEN_BASE_HP);
        let pct = ((st.shield_hp / MERC_DEN_BASE_HP) * 100.0).round().clamp(0.0, 100.0) as u8;
        let mut enabled_now = recovered_from_expiry
            && !was_enabled
            && snap
                .sov_runtime
                .mercenary_dens
                .get(&den_id)
                .is_some_and(|d| d.enabled);
        if pct >= 50 {
            st.state = "ShieldVulnerable".into();
            st.reinforced_until_unix = 0;
            if recovered_from_expiry {
                // `recover_mercenary_den_from_vuln_expiry` already reconciled workforce,
                // cleared reinforcement timers, re-enabled the Den, and queued its notice.
                snap.sov_runtime.mercenary_den_reinforcement.insert(den_id, (0, 0, pct));
            } else {
                enabled_now = with_mercenary_den_workforce_reconcile(
                    snap,
                    Some(&ctx.sde),
                    &pending,
                    den_id,
                    now,
                    |snap| {
                        snap.sov_runtime.mercenary_den_reinforcement.insert(den_id, (0, 0, pct));
                        if let Some(den_mut) = snap.sov_runtime.mercenary_dens.get_mut(&den_id) {
                            den_mut.enabled = true;
                            den_mut.simulated_at_unix = now;
                            push_evolution_notice(&pending, den_mut);
                            true
                        } else {
                            false
                        }
                    },
                );
            }
        } else {
            snap.sov_runtime
                .mercenary_den_reinforcement
                .insert(den_id, (reinf_until, vuln_end, pct));
        }
        Ok((pct, enabled_now))
    })?;
    flush_pending_quasar(ctx, &pending, now);
    Ok(res)
}

/// Dispatches high-slot weapon damage to Mercenary Dens, Skyhooks, or FW/Insurgency structures,
/// consuming weapon ammo charges and stamping `last_damage_tick`.
fn consume_special_structure_attack_charges_fault(
    ctx: &ServerContext,
    char_id: i64,
    structure_id: i64,
    st_type_id: u32,
    is_fw_ins: bool,
    charges: &[i64],
) -> Result<(Vec<(eve_db::InventoryItemRecord, i32)>, Vec<(i64, String)>), RpcFault> {
    if st_type_id != TYPE_MERCENARY_DEN
        && st_type_id != crate::services::sov_services::TYPE_ORBITAL_SKYHOOK
        && !is_fw_ins
    {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            format!("Structure {structure_id} is not a special target"),
        ));
    }
    let charge_opts = eve_db::ConsumeExactOptions {
        reject_fitted: false,
        ..eve_db::ConsumeExactOptions::for_owner_exact(
            Some(char_id),
            char_id,
            eve_db::ItemClassPolicy::ExactAssembledItem,
        )
    };
    let mut charge_counts: std::collections::BTreeMap<i64, i32> = std::collections::BTreeMap::new();
    for &cid in charges {
        let entry = charge_counts.entry(cid).or_insert(0);
        *entry = entry
            .checked_add(1)
            .ok_or_else(|| RpcFault::client(ClientError::no_charges(0)))?;
    }
    if charge_counts.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    try_sov_mut_snapshot(&ctx.db, |snap| {
        let mut backups = Vec::with_capacity(charge_counts.len());
        let mut cnames = Vec::new();
        for (&cid, &needed) in &charge_counts {
            let pre_rec = snap
                .items
                .get(&cid)
                .cloned()
                .ok_or_else(|| RpcFault::client(ClientError::no_charges(0)))?;
            if let Some(pre_cname) = snap.item_custom_names.get(&cid).cloned() {
                cnames.push((cid, pre_cname));
            }
            snap.consume_exact_item_quantity(cid, needed, charge_opts.clone())
                .map_err(|_| RpcFault::client(ClientError::no_charges(0)))?;
            backups.push((pre_rec, needed));
        }
        Ok((backups, cnames))
    })
}

pub async fn dispatch_special_structure_attack(
    ctx: &ServerContext,
    char_id: i64,
    structure_id: i64,
    st_type_id: u32,
    is_fw_ins: bool,
    volley_dmg: f64,
    tick: u64,
    charges: &[i64],
) -> Result<PyRep, BridgeRpcError> {
    let (consumed_backups, consumed_cnames) = consume_special_structure_attack_charges_fault(
        ctx,
        char_id,
        structure_id,
        st_type_id,
        is_fw_ins,
        charges,
    )
    .map_err(sov_fault_into_bridge_rpc_error)?;
    let dmg_res = if st_type_id == TYPE_MERCENARY_DEN {
        apply_mercenary_den_weapon_damage(ctx, structure_id, volley_dmg).await
    } else if st_type_id == crate::services::sov_services::TYPE_ORBITAL_SKYHOOK {
        let q = volley_dmg.max(0.0) * 0.25;
        sov_gameplay_skyhook::apply_skyhook_weapon_damage_with_attacker(
            ctx,
            structure_id,
            q,
            q,
            q,
            q,
            char_id,
        )
    } else {
        crate::services::fw_gameplay::apply_fw_or_insurgency_structure_damage(ctx, char_id, structure_id, volley_dmg).await
    };
    let rep = match dmg_res {
        Ok(rep) => rep,
        Err(e) => {
            if !consumed_backups.is_empty() {
                ctx.db.with_mut_snapshot(|snap| {
                    let absent_cnames: Vec<(i64, i64, String)> = consumed_cnames.iter().filter(|(iid, _)| !snap.items.contains_key(iid))
                        .filter_map(|(iid, cname)| consumed_backups.iter().find(|(p, _)| p.item_id == *iid).map(|(p, _)| (*iid, p.owner_id, cname.clone())))
                        .collect();
                    snap.rollback_restore_consumed_stacks(&consumed_backups);
                    for (iid, expected_owner, cname) in absent_cnames {
                        if snap.items.get(&iid).is_some_and(|it| it.owner_id == expected_owner) { snap.item_custom_names.insert(iid, cname); }
                    }
                });
            }
            return Err(e);
        }
    };
    try_sov_mut_snapshot(&ctx.db, |snap| {
        if let Some(s) = snap.structures.get_mut(&structure_id) {
            s.last_damage_tick = tick;
        }
        Ok(())
    })
    .map_err(sov_fault_into_bridge_rpc_error)?;
    Ok(rep)
}

/// Applies secondary side-effects (suspect timers in corrupted Stage-5 high-sec, cyno jammer state notices)
/// after an Upwell structure takes normal damage.
pub fn handle_normal_structure_damage_aftermath(
    ctx: &ServerContext,
    caller_sys: u32,
    sys_sec: f64,
    char_id: i64,
    ship_id: i64,
    st_type_id: u32,
    out_state: &str,
    hs_stage5_suspect: bool,
    now: u64,
) {
    if hs_stage5_suspect {
        if let Ok(mut cw) = ctx.crimewatch.write() {
            let _ = cw.handle_combat_aggression(char_id, 0, ship_id, caller_sys, sys_sec, false, now);
        }
    }
    if st_type_id == TYPE_TENEBREX_CYNO_JAMMER
        && matches!(out_state, "ArmorReinforced" | "HullReinforced" | "Destroyed")
    {
        ctx.emit_typed(
            crate::router::NotificationTarget::SolarSystem(caller_sys),
            crate::router::notify_registry::OnCynoJammerChanged {
                solar_system_id: caller_sys as i64,
                status: 0,
            },
        );
    }
}

pub async fn handle_confirm_skyhook_sov_management(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    handle_confirm_skyhook_sov_management_fault(ctx, session, args)
        .await
        .map_err(sov_fault_into_bridge_rpc_error)
}

pub(crate) async fn handle_confirm_skyhook_sov_management_fault(
    ctx: &ServerContext,
    session: &SessionState,
    args: &[PyRep],
) -> Result<PyRep, RpcFault> {
    let (_, char_id) = require_sov_character(session)?;
    let Some(skyhook_id) = args.first().and_then(|a| a.as_i64()) else {
        return Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "ConfirmSkyhookSovManagement requires skyhookID",
        ));
    };
    let tax_pct = args
        .get(1)
        .and_then(|a| a.as_i64())
        .unwrap_or(0)
        .clamp(0, 100) as u8;

    let now_unix = ctx.now_unix();
    let is_authorized = ctx.db.with_snapshot(|snap| {
        let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        let Some(corp) = snap.corporations.get(&corp_id) else {
            return false;
        };
        let (is_ceo, eff_roles) = snap.effective_corp_roles_at_db(corp_id, char_id, None, now_unix);
        let has_role = is_ceo
            || (eff_roles
                & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER))
                != 0;
        if !has_role {
            return false;
        }
        let Some(st) = snap.structures.get(&skyhook_id) else {
            return false;
        };
        st.owner_corp_id == corp_id
            || snap
                .system_states
                .get(&st.solar_system_id)
                .and_then(|s| s.sov_alliance_id)
                .is_some_and(|aid| corp.alliance_id == Some(aid))
    });

    if !is_authorized {
        return Err(RpcFault::client(ClientError::user(
            UserErrorKey::CantConfigureCorpStationMgrRoleLacking,
        )));
    }

    ctx.db.with_mut_snapshot(|snap| {
        snap.sov_runtime.mercenary_den_tax_pct.insert(skyhook_id, tax_pct);
    });

    Ok(PyRep::keyval([
        ("skyhookID", PyRep::Integer(skyhook_id)),
        ("taxPercent", PyRep::Integer(tax_pct as i64)),
    ]))
}

pub fn try_handle_sov_hub_data_hack(
    ctx: &ServerContext,
    char_id: i64,
    target_id: i64,
    module_id: i64,
    mod_type: &eve_sde::InvType,
    base_coherence: f64,
    base_strength: f64,
) -> Option<Result<PyRep, BridgeRpcError>> {
    try_handle_sov_hub_data_hack_fault(
        ctx,
        char_id,
        target_id,
        module_id,
        mod_type,
        base_coherence,
        base_strength,
    )
    .map(|res| res.map_err(sov_fault_into_bridge_rpc_error))
}

fn try_handle_sov_hub_data_hack_fault(
    ctx: &ServerContext,
    char_id: i64,
    target_id: i64,
    module_id: i64,
    mod_type: &eve_sde::InvType,
    base_coherence: f64,
    base_strength: f64,
) -> Option<Result<PyRep, RpcFault>> {
    let sov_hub_opt = ctx.db.with_snapshot(|snap| {
        let st = snap.structures.get(&target_id)?;
        if st.type_id != crate::services::sov_services::TYPE_SOVEREIGNTY_HUB {
            return None;
        }
        let caller_char = snap.characters.get(&char_id)?;
        let caller_corp = caller_char.corporation_id;
        let caller_aid = snap.corporations.get(&caller_corp).and_then(|c| c.alliance_id).unwrap_or(0);
        let hub_corp = st.owner_corp_id;
        let hub_aid = snap.corporations.get(&hub_corp).and_then(|c| c.alliance_id).unwrap_or(0);
        let is_friendly = caller_corp == hub_corp || (caller_aid != 0 && caller_aid == hub_aid);
        let is_destroyed = st.state == "Destroyed";
        Some((st.solar_system_id, is_friendly, is_destroyed))
    });
    let (_hub_sys, is_friendly, is_destroyed) = sov_hub_opt?;
    if mod_type.name.contains("Relic") || matches!(mod_type.type_id, 22177 | 22178) {
        return Some(Err(RpcFault::internal(
            InternalFaultKind::InvalidArgument,
            "Hacking a Sovereignty Hub requires a Data Analyzer",
        )));
    }
    if is_destroyed {
        return Some(Err(RpcFault::internal(
            InternalFaultKind::InvalidState,
            "Cannot hack destroyed Sovereignty Hub",
        )));
    }
    if is_friendly {
        return Some(Err(RpcFault::internal(
            InternalFaultKind::PermissionDenied,
            "Cannot hack your own corporation or alliance Sovereignty Hub",
        )));
    }
    let skills = ctx.character_skill_levels(char_id);
    let hack_lvl = skills.get(&3405).copied().unwrap_or(0).max(skills.get(&3408).copied().unwrap_or(0));
    if hack_lvl == 0 {
        return Some(Err(RpcFault::internal(
            InternalFaultKind::PermissionDenied,
            "Hacking (3405) or Archaeology (3408) skill required to operate analyzer",
        )));
    }
    let coherence = base_coherence + 10.0 * (hack_lvl as f64);
    let strength = base_strength + 2.0 * (hack_lvl as f64);

    ctx.scanners_superweapons.with_hacking_mut(|st| {
        st.active_hacking_target_by_char.insert(char_id, target_id);
        st.hacking_states.insert(
            target_id,
            crate::services::inventory_fitting::fitting_scanners_superweapons::HackingSessionState {
                container_id: target_id,
                analyzer_module_id: module_id,
                virus_coherence: coherence,
                virus_strength: strength,
                core_hp_remaining: 40.0,
                unlocked: false,
            },
        );
    });

    let start_event_data = PyRep::Dict(vec![
        (
            PyRep::String("moduleTypeID".into()),
            PyRep::Integer(mod_type.type_id as i64),
        ),
        (PyRep::String("moduleID".into()), PyRep::Integer(module_id)),
        (PyRep::String("containerID".into()), PyRep::Integer(target_id)),
        (PyRep::String("targetID".into()), PyRep::Integer(target_id)),
    ]);
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnHackingStart {
            event_data: start_event_data,
        },
    );
    let virus_data = PyRep::keyval([
        ("containerID", PyRep::Integer(target_id)),
        ("coherence", PyRep::Real(coherence)),
        ("strength", PyRep::Real(strength)),
    ]);
    ctx.emit_typed(
        crate::router::NotificationTarget::Character(char_id),
        crate::router::notify_registry::OnHackingVirusChanged {
            object_data: virus_data,
            event_id: 1,
        },
    );

    Some(Ok(PyRep::keyval([
        ("moduleID", PyRep::Integer(module_id)),
        ("targetID", PyRep::Integer(target_id)),
        ("virusCoherence", PyRep::Real(coherence)),
        ("virusStrength", PyRep::Real(strength)),
        ("coreRestored", PyRep::Bool(true)),
        ("containerUnlocked", PyRep::Bool(false)),
        ("hubID", PyRep::Integer(target_id)),
        ("hacked", PyRep::Bool(false)),
    ])))
}

/// Anchors a Sovereignty Hub (`32458`) in an unclaimed claimable null-sec system via `structureDeployment.Anchor`.
pub async fn handle_anchor_sov_hub_rpc(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, BridgeRpcError> {
    handle_anchor_sov_hub_rpc_fault(ctx, session, args)
        .await
        .map_err(sov_fault_into_bridge_rpc_error)
}

async fn handle_anchor_sov_hub_rpc_fault(
    ctx: &ServerContext,
    session: &mut SessionState,
    args: &[PyRep],
) -> Result<PyRep, RpcFault> {
    let (_, char_id) = require_sov_character(session)?;
    if session.station_id.is_some() || session.structure_id.is_some() {
        return Err(RpcFault::client(ClientError::rejected(
            UserErrorKey::CantShipNotPresent,
            RejectionFacts::ShipNotInSpace {
                ship_id: session.ship_id.unwrap_or(0),
                char_id: Some(char_id),
                solar_system_id: session.solar_system_id,
                action: "anchor_sov_hub".into(),
            },
        )));
    }
    let sys_id = session
        .solar_system_id
        .ok_or_else(|| RpcFault::session_mismatch("Session has no active solarSystemID"))?;
    let ship_id = session.ship_id.unwrap_or_else(|| ctx.db.with_snapshot(|s| s.characters.get(&char_id).map(|c| c.active_ship_id).unwrap_or(0)));
    if !is_claimable_nullsec_system(&ctx.sde, sys_id) {
        return Err(RpcFault::client(ClientError::user_with_args(
            UserErrorKey::CantAnchor,
            [("type", UserErrorArg::Int(i64::from(TYPE_SOVEREIGNTY_HUB)))],
        )));
    }
    let sys_handle_opt = ctx.systems.get_handle(sys_id);
    let ship_ball_opt = match sys_handle_opt {
        Some(ref sys_handle) => sys_handle
            .get_ball_snapshot(ship_id)
            .await
            .map_err(|e| RpcFault::internal(InternalFaultKind::ActorUnavailable, e))?,
        None => None,
    };
    let (Some(sys_handle), Some((_, ship_ball))) = (sys_handle_opt, ship_ball_opt) else {
        return Err(RpcFault::client(ClientError::rejected(
            UserErrorKey::CantShipNotPresent,
            RejectionFacts::ShipNotInSpace {
                ship_id,
                char_id: Some(char_id),
                solar_system_id: Some(sys_id),
                action: "anchor_sov_hub".into(),
            },
        )));
    };
    if let Err(e) = crate::services::nav_warp_interdiction::enforce_ball_warp_reject_or_accept(
        Some(&sys_handle),
        &ship_ball,
        eve_proto::WarpCommand::AnchorStructureOrOrbital,
        "anchor_sov_hub",
        true,
    ) {
        return Err(RpcFault::client(
            e.client_error
                .as_deref()
                .cloned()
                .unwrap_or_else(|| ClientError::CustomInfo(e.message)),
        ));
    }
    let name = args.iter().filter_map(|a| a.as_str()).map(str::trim).filter(|s| !s.is_empty()).next_back().unwrap_or("Sovereignty Hub").to_string();
    let first_arg = args.first().and_then(|a| a.as_i64()).unwrap_or(0);
    let now = ctx.now_unix();
    let hub_id = try_sov_mut_snapshot(&ctx.db, |snap| {
        let corp_id = snap.characters.get(&char_id).map(|c| c.corporation_id).unwrap_or(0);
        let ally_id = eve_db::corp_actor::resolve_corp_alliance_id(
            snap,
            &ctx.sde,
            corp_id,
            snap.characters.get(&char_id),
        )
            .ok_or_else(|| {
                RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::CannotLaunchRequiresAlliance,
                    [("deployTypeID", UserErrorArg::Int(i64::from(TYPE_SOVEREIGNTY_HUB)))],
                ))
            })?;
        let (is_ceo, roles) =
            snap.effective_corp_roles_at_db(corp_id, char_id, None, now);
        if !is_ceo && (roles & (eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STATION_MANAGER)) == 0 {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::CantAnchorGantryInsufficientRoles,
                [("typeName", UserErrorArg::Str("Sovereignty Hub".into()))],
            )));
        }
        if snap.system_states.get(&sys_id).and_then(|s| s.sov_alliance_id).is_some_and(|aid| aid != ally_id) {
            return Err(RpcFault::client(ClientError::user_with_args(
                UserErrorKey::CantAnchorStructureRequiresSovereignty,
                [("typeID", UserErrorArg::Int(i64::from(TYPE_SOVEREIGNTY_HUB)))],
            )));
        }
        if snap.structures.values().any(|s| s.solar_system_id == sys_id && s.type_id == TYPE_SOVEREIGNTY_HUB && !s.state.eq_ignore_ascii_case("destroyed")) {
            return Err(RpcFault::client(ClientError::user(
                UserErrorKey::CantAnchorInfrastructureHubAnotherHubPresent,
            )));
        }
        let item_id = if first_arg > 0 && first_arg != i64::from(TYPE_SOVEREIGNTY_HUB) {
            let it = snap.items.get(&first_arg).filter(|i| i.type_id == TYPE_SOVEREIGNTY_HUB && i.quantity >= 1)
                .ok_or_else(|| {
                    RpcFault::internal(
                        InternalFaultKind::NotFound,
                        format!("Sovereignty Hub item {first_arg} not found"),
                    )
                })?;
            if it.owner_id != char_id && it.owner_id != corp_id {
                return Err(RpcFault::client(ClientError::rejected(
                    UserErrorKey::CantDoThatWithSomeoneElsesStuff,
                    RejectionFacts::OwnershipOrLocationViolation {
                        item_id: first_arg,
                        owner_id: Some(it.owner_id),
                        location_id: Some(it.location_id),
                        required_owner_id: Some(char_id),
                        required_location_id: Some(ship_id),
                    },
                )));
            }
            if it.location_id != ship_id || it.flag != InventoryFlag::Cargo {
                return Err(RpcFault::internal(
                    InternalFaultKind::InvalidState,
                    format!("Sovereignty Hub item {first_arg} must be in active ship cargo"),
                ));
            }
            if snap.is_item_or_ancestor_locked_or_impounded(first_arg) {
                return Err(RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::ItemLocked,
                    [("item", UserErrorArg::Str(format!("Sovereignty Hub item {first_arg}")))],
                )));
            }
            first_arg
        } else {
            snap.items.values()
                .filter(|i| {
                    i.type_id == TYPE_SOVEREIGNTY_HUB
                        && i.location_id == ship_id
                        && i.flag == InventoryFlag::Cargo
                        && (i.owner_id == char_id || i.owner_id == corp_id)
                        && i.quantity >= 1
                        && snap
                            .validate_item_for_consumption(
                                i,
                                &eve_db::ConsumeExactOptions {
                                    active_ship_id: Some(ship_id),
                                    ..eve_db::ConsumeExactOptions::for_owner_exact(
                                        Some(char_id),
                                        i.owner_id,
                                        eve_db::ItemClassPolicy::ExactAssembledItem,
                                    )
                                },
                            )
                            .is_ok()
                })
                .map(|i| i.item_id).min()
                .ok_or_else(|| {
                    RpcFault::internal(
                        InternalFaultKind::NotFound,
                        "Unlocked Sovereignty Hub item not found in active ship cargo",
                    )
                })?
        };
        if let Some(hub_owner) = snap.items.get(&item_id).map(|i| i.owner_id) {
            let mut opts = eve_db::ConsumeExactOptions::for_owner_exact(
                Some(char_id),
                hub_owner,
                eve_db::ItemClassPolicy::ExactAssembledItem,
            );
            opts.active_ship_id = Some(ship_id);
            snap.consume_exact_item_quantity(item_id, 1, opts).map_err(|_| {
                RpcFault::client(ClientError::user_with_args(
                    UserErrorKey::ItemLocked,
                    [("item", UserErrorArg::Str(format!("Sovereignty Hub item {item_id}")))],
                ))
            })?;
        }
        snap.next_entity_id += 1;
        let id = 1_000_000_000_000 + snap.next_entity_id;
        let _ = ally_id;
        snap.structures.insert(id, UpwellStructureRecord {
            structure_id: id, type_id: TYPE_SOVEREIGNTY_HUB, owner_corp_id: corp_id, solar_system_id: sys_id,
            name: name.clone(), position: ship_ball.position.to_array(),
            state: crate::services::station_structure::structure_lifecycle::STATE_ONLINING.into(),
            quantum_core_installed: true, fuel_blocks: 0,
            shield_hp: 15_000_000.0, armor_hp: 25_000_000.0, hull_hp: 40_000_000.0,
            reinforced_until_unix: now + 900, last_damage_tick: 0, last_damage_unix: 0, self_destruct_at_unix: None,
        });
        snap.system_states.entry(sys_id).or_default().solar_system_id = sys_id;
        let _ = sov_gameplay_entosis::apply_adm_scaled_vulnerability_window_in_snap(
            snap,
            id,
            ((now / 3_600) % 24) as u32,
        );
        Ok(id)
    })?;
    let _ = sys_handle.spawn_ball(Ball {
        id: hub_id, type_id: TYPE_SOVEREIGNTY_HUB, position: ship_ball.position, velocity: DVec3::ZERO,
        max_velocity: 0.0, inertia: 1.0, mass: 1.0e9, radius: 3_500.0, speed_fraction: 0.0, mode: MovementMode::Rigid,
    }).await;
    Ok(PyRep::keyval([("structureID", PyRep::Integer(hub_id)), ("state", PyRep::String("Onlining".into()))]))
}

#[cfg(test)] #[path = "sov_gameplay_tests.rs"]
mod sov_gameplay_tests;

#[cfg(test)]
#[path = "sov_gameplay_edges2_tests.rs"]
mod sov_gameplay_edges2_tests;

#[cfg(test)]
mod r3_charge_policy_tests {
    use super::*;

    #[tokio::test]
    async fn dispatch_special_structure_attack_rejects_bpc_charge_without_damage() {
        let ctx = ServerContext::new();
        let char_id = 90_000_001_i64;
        let den_id = 1_099_000_111_i64;
        let bpc_charge_id = 1_099_000_112_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(1_099_000_100, InventoryItemRecord {
                item_id: 1_099_000_100, type_id: 587, owner_id: char_id,
                location_id: 30_000_142, flag: InventoryFlag::None, quantity: 1, singleton: true, ..Default::default()
            });
            snap.structures.insert(
                den_id,
                UpwellStructureRecord {
                    structure_id: den_id,
                    type_id: TYPE_MERCENARY_DEN,
                    owner_corp_id: 98_000_001,
                    solar_system_id: 30_000_142,
                    name: "BPC Test Den".into(),
                    position: [0.0, 0.0, 0.0],
                    state: "ShieldVulnerable".into(),
                    shield_hp: 5_000.0,
                    armor_hp: 5_000.0,
                    hull_hp: 5_000.0,
                    ..Default::default()
                },
            );
            snap.sov_runtime.mercenary_dens.insert(
                den_id,
                PersistedMercenaryDen {
                    den_id,
                    owner_char_id: char_id,
                    solar_system_id: 30_000_142,
                    skyhook_id: 1_099_000_110,
                    planet_id: 40_000_001,
                    type_id: TYPE_MERCENARY_DEN,
                    enabled: true,
                    ..Default::default()
                },
            );
            snap.items.insert(
                bpc_charge_id,
                InventoryItemRecord {
                    item_id: bpc_charge_id,
                    type_id: 200,
                    owner_id: char_id,
                    location_id: 1_099_000_100,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 2,
                    is_blueprint_copy: true,
                    ..Default::default()
                },
            );
        });

        let err = dispatch_special_structure_attack(
            &ctx,
            char_id,
            den_id,
            TYPE_MERCENARY_DEN,
            false,
            1_000.0,
            77,
            &[bpc_charge_id],
        )
        .await
        .expect_err("BPC weapon charge must fail before dealing damage");
        assert!(!err.message.is_empty());
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.structures[&den_id].shield_hp, 5_000.0);
            assert_eq!(snap.structures[&den_id].last_damage_tick, 0);
            assert_eq!(snap.items[&bpc_charge_id].quantity, 2);
        });

        // R4-04: Foreign-owned charge rejects before dealing damage; valid charge stays intact if target damage fails.
        let foreign_charge_id = 1_099_000_113_i64;
        let valid_charge_id = 1_099_000_114_i64;
        let dead_den_id = 1_099_000_115_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                foreign_charge_id,
                InventoryItemRecord {
                    item_id: foreign_charge_id,
                    type_id: 200,
                    owner_id: char_id + 99,
                    location_id: 1_099_000_100,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 2,
                    ..Default::default()
                },
            );
            snap.items.insert(
                valid_charge_id,
                InventoryItemRecord {
                    item_id: valid_charge_id,
                    type_id: 200,
                    owner_id: char_id,
                    location_id: 1_099_000_100,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 3,
                    ..Default::default()
                },
            );
            snap.structures.insert(
                dead_den_id,
                UpwellStructureRecord {
                    structure_id: dead_den_id,
                    type_id: TYPE_MERCENARY_DEN,
                    owner_corp_id: 98_000_001,
                    solar_system_id: 30_000_142,
                    name: "Destroyed Den".into(),
                    state: "Destroyed".into(),
                    ..Default::default()
                },
            );
        });
        assert_eq!(
            dispatch_special_structure_attack(
                &ctx,
                char_id,
                den_id,
                TYPE_MERCENARY_DEN,
                false,
                1_000.0,
                78,
                &[foreign_charge_id],
            )
            .await
            .unwrap_err()
            .code,
            "NoChargesLoaded"
        );
        assert_eq!(
            dispatch_special_structure_attack(
                &ctx,
                char_id,
                dead_den_id,
                TYPE_MERCENARY_DEN,
                false,
                1_000.0,
                79,
                &[valid_charge_id],
            )
            .await
            .unwrap_err()
            .code,
            "InvalidState"
        );
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.structures[&den_id].shield_hp, 5_000.0);
            assert_eq!(snap.items[&foreign_charge_id].quantity, 2);
            assert_eq!(snap.items[&valid_charge_id].quantity, 3);
        });

        // R7-04: Duplicate cid against 1-round stack rejects before damage, concurrent 1-round race consumes once, and failed damage restores 1-round stack.
        let one_round_id = 1_099_000_116_i64;
        ctx.db.with_mut_snapshot(|snap| {
            snap.items.insert(
                one_round_id,
                InventoryItemRecord {
                    item_id: one_round_id, type_id: 200, owner_id: char_id,
                    location_id: 1_099_000_100, flag: InventoryFlag::HiSlot0, quantity: 1,
                    ..Default::default()
                },
            );
        });
        assert_eq!(
            dispatch_special_structure_attack(
                &ctx, char_id, den_id, TYPE_MERCENARY_DEN, false, 1_000.0, 80, &[one_round_id, one_round_id],
            ).await.unwrap_err().code,
            "NoChargesLoaded"
        );
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.structures[&den_id].shield_hp, 5_000.0);
            assert_eq!(snap.items[&one_round_id].quantity, 1);
        });
        assert_eq!(
            dispatch_special_structure_attack(
                &ctx, char_id, dead_den_id, TYPE_MERCENARY_DEN, false, 1_000.0, 81, &[one_round_id],
            ).await.unwrap_err().code,
            "InvalidState"
        );
        ctx.db.with_snapshot(|snap| {
            assert_eq!(snap.items[&one_round_id].quantity, 1);
        });
        let race_charges = [one_round_id];
        let (r1, r2) = tokio::join!(
            dispatch_special_structure_attack(&ctx, char_id, den_id, TYPE_MERCENARY_DEN, false, 1_000.0, 82, &race_charges),
            dispatch_special_structure_attack(&ctx, char_id, den_id, TYPE_MERCENARY_DEN, false, 1_000.0, 83, &race_charges),
        );
        assert!(matches!((r1, r2), (Ok(_), Err(_)) | (Err(_), Ok(_))));
        ctx.db.with_snapshot(|snap| {
            assert!(!snap.items.contains_key(&one_round_id));
            assert_eq!(snap.structures[&den_id].shield_hp, 4_000.0);
        });
    }
}


