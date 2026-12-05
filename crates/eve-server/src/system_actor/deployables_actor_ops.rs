//! In-actor mobile deployable simulation, POS forcefield entry checks, dungeon ownership
//! filters, and packaged-volume calculations (`Option 2D` runtime layer boundary).

#![forbid(unsafe_code)]

use crate::rng::MechanicRng;
use crate::router::binding::binding_helpers::{
    is_container_group, ship_access_config_snap, GROUP_AUDIT_LOG_SECURE_CONTAINER,
    GROUP_CARGO_CONTAINER, GROUP_SECURE_CARGO_CONTAINER, GROUP_WRECK, TYPE_CARGO_CONTAINER_JETCAN,
};
use crate::system_actor::post_unlock::{
    DeferredDeactivationHookOp, PostCommitBallparkOp, PostUnlockCommitCallback, PostUnlockIntent,
    PostUnlockOps, PostUnlockSnapOp,
};
use crate::system_actor::space_hazard_actor_ops::find_attr_id_by_name;
use crate::system_actor::ActiveModuleCycle;
use eve_db::{
    DungeonRuntimeObject, InventoryFlag, InventoryItemRecord, MmjuSpoolEntry,
    MobileDeployableRecord, MobileDeployableRuntimeState, PendingDecloakNotice, WorldRepository,
    WorldStateSnapshot,
};
use eve_destiny::{Ball, MovementMode, SlimItemMeta};
use eve_sde::classification::{cat_ids, classify_slot_flag, group_ids, SlotKind};
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;
use std::collections::HashMap;
use std::sync::Arc;

pub const GROUP_MOBILE_SIPHON: u32 = 1247;
pub const GROUP_MOBILE_TRACTOR: u32 = 1250;
pub const GROUP_MOBILE_OBSERVATORY: u32 = 4107;
const GROUP_MOBILE_WARP_DISRUPTOR: u32 = 361;
const GROUP_CONTROL_TOWER: u32 = 365;

pub const OBSERVATORY_PING_INTERVAL_SECS: u64 = 600; // 10 minutes
pub const OBSERVATORY_TOTAL_PINGS: u32 = 12;
pub const OBSERVATORY_DECLOAK_PROB: f64 = 0.40; // 40% per ping after stabilization
pub const CLOAK_STABILIZATION_SECS: u64 = 900; // 15 minutes

pub const MMJU_ACTIVATION_RANGE_M: f64 = 6_500.0; // 6,500 m surface distance
pub const MMJU_JUMP_DISTANCE_M: f64 = 100_000.0; // 100 km
pub const MMJU_MAX_SHIP_MASS_KG: f64 = 1_000_000_000.0; // 1 billion kg

pub const SIPHON_MAX_GRID_DIST_M: f64 = 150_000.0; // 150 km on-grid range
pub const SIPHON_CYCLE_SECS: u64 = 3_600; // 1 hour per siphon cycle

pub(crate) const SHIP_PASSWORD_HASH_PREFIX: &str = "sha256$shippw$";

const EXTENDED_SUBSYSTEM_SLOT_START: u16 = 130;
const EXTENDED_SUBSYSTEM_SLOT_END: u16 = 132;

const SIPHON_TARGET_POS_GROUPS: &[u32] = &[365, 404, 416, 436, 484, 977];
const SIPHON_RAW_MOON_GROUPS: &[u32] = &[427, 1884, 1920, 1921, 1922, 1923];
const SIPHON_PROCESSED_MOON_GROUPS: &[u32] = &[428, 429];
const SIPHON_POLYMER_GROUP: u32 = 974;

const PKG_CAPSULE: u32 = 29;
const PKG_SHUTTLE: u32 = 31;
const PKG_CORVETTE: u32 = 237;
const PKG_FRIGATE: u32 = 25;
const PKG_ASSAULT_FRIGATE: u32 = 324;
const PKG_COVERT_OPS: u32 = 830;
const PKG_INTERCEPTOR: u32 = 831;
const PKG_STEALTH_BOMBER: u32 = 834;
const PKG_EXPEDITION_FRIGATE: u32 = 1283;
const PKG_EAF: u32 = 893;
const PKG_LOGI_FRIGATE: u32 = 1527;
const PKG_MINING_BARGE: u32 = 463;
const PKG_EXHUMER: u32 = 543;
const PKG_DESTROYER: u32 = 420;
const PKG_INTERDICTOR: u32 = 541;
const PKG_TACTICAL_DESTROYER: u32 = 1305;
const PKG_COMMAND_DESTROYER: u32 = 1534;
const PKG_CRUISER: u32 = 26;
const PKG_HAC: u32 = 358;
const PKG_LOGI_CRUISER: u32 = 832;
const PKG_FORCE_RECON: u32 = 833;
const PKG_HIC: u32 = 894;
const PKG_COMBAT_RECON: u32 = 906;
const PKG_STRATEGIC_CRUISER: u32 = 963;
const PKG_COMMAND_SHIP: u32 = 540;
const PKG_ATTACK_BC: u32 = 1201;
const PKG_HAULER: u32 = 28;
const PKG_DEEP_SPACE_TRANSPORT: u32 = 380;
const PKG_BLOCKADE_RUNNER: u32 = 1202;

fn packaged_ship_volume_for_group(group_id: u32, raw_volume: f64) -> f64 {
    // Packaged EVE ship volumes by group
    match group_id {
        PKG_CAPSULE | PKG_SHUTTLE | PKG_CORVETTE => 500.0,
        PKG_FRIGATE
        | PKG_ASSAULT_FRIGATE
        | PKG_COVERT_OPS
        | PKG_INTERCEPTOR
        | PKG_STEALTH_BOMBER
        | PKG_EAF
        | PKG_EXPEDITION_FRIGATE
        | PKG_LOGI_FRIGATE => 2_500.0,
        PKG_MINING_BARGE | PKG_EXHUMER => 3_750.0,
        PKG_DESTROYER
        | PKG_INTERDICTOR
        | PKG_TACTICAL_DESTROYER
        | PKG_COMMAND_DESTROYER => 5_000.0,
        PKG_CRUISER
        | PKG_HAC
        | PKG_LOGI_CRUISER
        | PKG_FORCE_RECON
        | PKG_HIC
        | PKG_COMBAT_RECON
        | PKG_STRATEGIC_CRUISER => 10_000.0,
        group_ids::COMBAT_BATTLECRUISER | PKG_COMMAND_SHIP | PKG_ATTACK_BC => 15_000.0,
        PKG_HAULER | PKG_DEEP_SPACE_TRANSPORT | PKG_BLOCKADE_RUNNER => 20_000.0,
        group_ids::BATTLESHIP | group_ids::BLACK_OPS | group_ids::MARAUDER => 50_000.0,
        _ if raw_volume > 50_000.0 => (raw_volume * 0.05).clamp(50_000.0, 1_000_000.0),
        _ => raw_volume.min(2_500.0),
    }
}

/// Computes unit volume of an inventory item, respecting packaged hull/container volumes when `!item.singleton`.
pub(crate) fn effective_item_unit_volume(sde: &SdeRegistry, item: &InventoryItemRecord) -> f64 {
    let Some(t) = sde.types.get(&item.type_id) else {
        return 0.0;
    };
    if item.singleton {
        return t.volume;
    }
    if t.category_id == cat_ids::SHIP {
        return packaged_ship_volume_for_group(t.group_id, t.volume);
    }
    if is_container_group(t.group_id, t.type_id) {
        return (t.volume * 0.1).min(5_000.0);
    }
    t.volume
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len().max(b.len());
    let mut diff = (a.len() != b.len()) as u8;
    for i in 0..len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= x ^ y;
    }
    diff == 0
}

/// Computes a domain-separated SHA-256 digest for ship / POS forcefield password storage (`CMB-69`).
pub(crate) fn hash_ship_password(password: &str) -> String {
    let mut material = Vec::with_capacity("evomu-ship-pw-v1:".len() + password.len());
    material.extend_from_slice(b"evomu-ship-pw-v1:");
    material.extend_from_slice(password.as_bytes());
    format!(
        "{SHIP_PASSWORD_HASH_PREFIX}{}",
        eve_proto::quasar::sha256_hex(&material)
    )
}

/// Constant-time comparison of two plaintext ship / POS forcefield passwords (`CMB-69`).
pub(crate) fn ship_passwords_match(ship_pw: &str, tower_pw: &str) -> bool {
    constant_time_eq(
        hash_ship_password(ship_pw).as_bytes(),
        hash_ship_password(tower_pw).as_bytes(),
    )
}

pub fn can_enter_forcefield_in_snap_at(
    snap: &WorldStateSnapshot,
    char_id: i64,
    ship_id: i64,
    tower_id: i64,
    now_unix: u64,
) -> bool {
    let owner_id = snap
        .items
        .get(&tower_id)
        .map(|i| i.owner_id)
        .or_else(|| snap.structures.get(&tower_id).map(|s| s.owner_corp_id));
    let Some(owner_id) = owner_id else {
        return false;
    };
    let char_corp = snap
        .characters
        .get(&char_id)
        .map(|c| c.corporation_id)
        .unwrap_or(0);
    let tower_corp_id = if snap.corporations.contains_key(&owner_id) {
        owner_id
    } else {
        snap.characters
            .get(&owner_id)
            .map(|c| c.corporation_id)
            .unwrap_or(owner_id)
    };
    if owner_id == char_id {
        return true;
    }
    if tower_corp_id != 0 && tower_corp_id == char_corp {
        let (is_ceo, eff_roles) =
            snap.effective_corp_roles_at_db(tower_corp_id, char_id, None, now_unix);
        let pos_admin_roles =
            eve_db::corp_roles::ROLE_DIRECTOR | eve_db::corp_roles::ROLE_STARBASE_CONFIG;
        if is_ceo || (eff_roles & pos_admin_roles) != 0 {
            return true;
        }
    }
    let Some(settings) = snap.starbase_settings.get(&tower_id) else {
        return false;
    };
    let tower_alliance_id = snap
        .characters
        .get(&owner_id)
        .and_then(|c| c.alliance_id)
        .or_else(|| {
            snap.corporations
                .get(&tower_corp_id)
                .and_then(|c| c.alliance_id)
        })
        .unwrap_or(0);
    let char_alliance = snap
        .characters
        .get(&char_id)
        .and_then(|c| c.alliance_id)
        .unwrap_or(0);
    if (settings.allow_corporation_members && tower_corp_id != 0 && tower_corp_id == char_corp)
        || (settings.allow_alliance_members
            && tower_alliance_id != 0
            && tower_alliance_id == char_alliance)
    {
        return true;
    }
    if let Some(ref pw) = settings.password {
        if !pw.is_empty() {
            let ship_pw = ship_access_config_snap(snap, ship_id)
                .password
                .filter(|s| !s.is_empty());
            return ship_pw
                .as_deref()
                .is_some_and(|stored| ship_passwords_match(stored, pw));
        }
    }
    false
}

pub(crate) fn pos_tower_has_fuel(snap: &WorldStateSnapshot, tower_id: i64) -> bool {
    let mut has_any_bay_entry = false;
    for f in snap.items.items_in_location(tower_id) {
        has_any_bay_entry = true;
        if f.quantity > 0 {
            return true;
        }
    }
    !has_any_bay_entry
}

pub fn is_pos_forcefield_blocked_in_snap(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    ballpark: &eve_destiny::Ballpark,
    sys_id: u32,
    char_id: i64,
    ship_id: i64,
    positions: &[DVec3],
    now_unix: u64,
) -> bool {
    for item in snap.items.items_in_location(sys_id as i64) {
        if item.singleton
            && sde
                .types
                .get(&item.type_id)
                .is_some_and(|t| t.group_id == GROUP_CONTROL_TOWER)
            && snap.starbase_settings.contains_key(&item.item_id)
            && snap.module_online_states.get(&item.item_id) != Some(&false)
            && !item.dynamic_attributes.get(&2).is_some_and(|&v| v <= 0.0)
        {
            if !pos_tower_has_fuel(snap, item.item_id) {
                continue;
            }
            let rad = sde
                .types
                .get(&item.type_id)
                .and_then(|t| t.default_attributes.get(&680).copied())
                .unwrap_or(35_000.0);
            let tpos = snap
                .item_positions
                .get(&item.item_id)
                .copied()
                .map(DVec3::from_array)
                .or_else(|| ballpark.balls.get(&item.item_id).map(|b| b.position));
            if let Some(tp) = tpos {
                if positions.iter().any(|p| p.distance(tp) <= rad)
                    && !can_enter_forcefield_in_snap_at(
                        snap,
                        char_id,
                        ship_id,
                        item.item_id,
                        now_unix,
                    )
                {
                    return true;
                }
            }
        }
    }
    for st in snap.structures.values() {
        if st.solar_system_id == sys_id
            && st.fuel_blocks > 0
            && !matches!(
                st.state.as_str(),
                "Destroyed"
                    | "Unanchored"
                    | "Offline"
                    | "Anchoring"
                    | "AnchorVulnerable"
                    | "NoCore"
            )
            && snap.module_online_states.get(&st.structure_id) != Some(&false)
            && sde
                .types
                .get(&st.type_id)
                .is_some_and(|t| t.group_id == GROUP_CONTROL_TOWER)
            && snap.starbase_settings.contains_key(&st.structure_id)
        {
            let rad = sde
                .types
                .get(&st.type_id)
                .and_then(|t| t.default_attributes.get(&680).copied())
                .unwrap_or(35_000.0);
            let tp = DVec3::from_array(st.position);
            if positions.iter().any(|p| p.distance(tp) <= rad)
                && !can_enter_forcefield_in_snap_at(
                    snap,
                    char_id,
                    ship_id,
                    st.structure_id,
                    now_unix,
                )
            {
                return true;
            }
        }
    }
    false
}

pub(crate) fn is_dungeon_asteroid_obj(obj: &DungeonRuntimeObject) -> bool {
    obj.is_asteroid || obj.ore_initial_quantity > 0
}

fn is_owned_dungeon_object_matching_in_snap(
    snap: &WorldStateSnapshot,
    sys_id_opt: Option<SolarSystemId>,
    ball_id: i64,
    require_destructible: bool,
) -> bool {
    if ball_id <= 0 {
        return false;
    }
    snap.dungeon_runtime.instances.values().any(|inst| {
        sys_id_opt.is_none_or(|sid| inst.solar_system_id == sid)
            && inst.rooms.iter().any(|r| {
                r.objects.iter().any(|o| {
                    o.ball_id == ball_id
                        && (o.spawned || o.destroyed)
                        && if require_destructible {
                            o.destructible
                        } else {
                            o.is_container
                                || o.is_hackable
                                || o.destructible
                                || is_dungeon_asteroid_obj(o)
                        }
                })
            })
    })
}

/// Returns `true` if `ball_id` belongs to any spawned or destroyed dungeon container/destructible
/// object in `sys_id` (`P2-NOTE-01` PvP/CrimeWatch exemption for non-destructible cans too).
pub fn is_owned_dungeon_object_in_snap(
    snap: &WorldStateSnapshot,
    sys_id: SolarSystemId,
    ball_id: i64,
) -> bool {
    is_owned_dungeon_object_matching_in_snap(snap, Some(sys_id), ball_id, false)
}

/// System-agnostic sibling of [`is_owned_dungeon_object_in_snap`] for CrimeWatch paths without a
/// `SolarSystemId` (`OWN-DIFF-P1-02`, `P2-NOTE-01`).
pub fn is_owned_dungeon_object_any_sys_in_snap(
    snap: &WorldStateSnapshot,
    ball_id: i64,
) -> bool {
    is_owned_dungeon_object_matching_in_snap(snap, None, ball_id, false)
}

pub fn read_deployable_state_snap(snap: &WorldStateSnapshot) -> MobileDeployableRuntimeState {
    snap.deployable_state.as_inner().clone()
}

pub fn write_deployable_state_snap<R>(
    snap: &mut WorldStateSnapshot,
    f: impl FnOnce(&mut MobileDeployableRuntimeState) -> R,
) -> R {
    f(&mut snap.deployable_state)
}

pub(crate) fn is_siphon_target_pos_group(group_id: u32) -> bool {
    SIPHON_TARGET_POS_GROUPS.contains(&group_id)
}

pub(crate) fn mmju_jump_dir(b: &Ball) -> DVec3 {
    if b.velocity.length_squared() > 1e-4 {
        b.velocity.normalize()
    } else if let MovementMode::GotoDirection { direction } = b.mode {
        if direction.length_squared() > 1e-4 {
            direction.normalize()
        } else {
            DVec3::X
        }
    } else {
        DVec3::X
    }
}

fn is_non_disruptor_meta_in_system(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    solar_system_id: u32,
    item_id: i64,
) -> bool {
    let sys_loc = i64::from(solar_system_id);
    if let Some(it) = snap.items.get(&item_id) {
        it.location_id == sys_loc
            && sde
                .types
                .get(&it.type_id)
                .is_none_or(|t| t.group_id != GROUP_MOBILE_WARP_DISRUPTOR)
    } else {
        snap.deployable_state
            .deployables
            .get(&item_id)
            .is_some_and(|r| r.solar_system_id == solar_system_id)
    }
}

/// Records wreck or jetcan container creation metadata directly in `snap.sp6_lifecycle.space_object_meta`.
fn record_container_meta_in_snap(
    snap: &mut WorldStateSnapshot,
    item_id: i64,
    created_unix: u64,
) {
    let meta = snap
        .sp6_lifecycle
        .space_object_meta
        .entry(item_id)
        .or_default();
    if meta.created_unix.is_none() {
        meta.created_unix = Some(created_unix);
    }
}

#[derive(Debug, Clone)]
pub(crate) enum MobileDeployableDbOp {
    SweepExpired {
        expired_ids: Vec<i64>,
    },
    AdvanceTimers {
        solar_system_id: u32,
        now_unix: u64,
    },
    RemoveMissingMtu {
        item_id: i64,
    },
    LootMtuCargo {
        mtu_item_id: i64,
        target_id: i64,
        mtu_capacity: f64,
    },
    UpdateMtuTargetPosition {
        target_id: i64,
        new_pos: [f64; 3],
    },
    DepotReinforce {
        ball_id: i64,
        reinforced_until_unix: u64,
    },
    DepotDestroyed {
        solar_system_id: u32,
        ball_id: i64,
        owner_id: i64,
        pos_arr: [f64; 3],
        now_unix: u64,
    },
    MtuDestroyed {
        solar_system_id: u32,
        ball_id: i64,
        owner_id: i64,
        pos_arr: [f64; 3],
        now_unix: u64,
    },
    SimpleDeployableDestroyed {
        ball_id: i64,
    },
}

fn destroy_deployable_with_loot_drop_in_snap(
    snap: &mut WorldStateSnapshot,
    solar_system_id: u32,
    ball_id: i64,
    owner_id: i64,
    pos_arr: [f64; 3],
    now_unix: u64,
) -> Option<i64> {
    let mut spawned_can_id = None;
    let hold_items: Vec<i64> = snap
        .items
        .ids_in_location(ball_id)
        .filter(|id| snap.items.get(id).is_some_and(|i| i.quantity > 0))
        .collect();
    if !hold_items.is_empty() {
        snap.next_entity_id += 1;
        let can_id = snap.next_entity_id;
        snap.insert_item_record(InventoryItemRecord {
            item_id: can_id,
            type_id: TYPE_CARGO_CONTAINER_JETCAN,
            owner_id,
            location_id: solar_system_id as i64,
            flag: InventoryFlag::None,
            quantity: 1,
            singleton: true,
            version: 1,
            ..Default::default()
        });
        snap.item_positions.insert(can_id, pos_arr);
        record_container_meta_in_snap(snap, can_id, now_unix);
        spawned_can_id = Some(can_id);

        for iid in hold_items {
            let roll = ((now_unix ^ (iid as u64)).wrapping_mul(6364136223846793005) >> 32) as f64
                / 4294967296.0;
            if roll < 0.50 {
                if let Some(it) = snap.get_any_item_mut(iid) {
                    it.location_id = can_id;
                    it.flag = InventoryFlag::Cargo;
                    it.version += 1;
                }
            } else {
                snap.remove_system_cleanup_item(iid);
            }
        }
    }
    snap.remove_system_cleanup_item(ball_id);
    snap.item_positions.remove(&ball_id);
    snap.sp6_lifecycle.space_object_meta.remove(&ball_id);
    snap.sp6_lifecycle.ship_combat_hp.remove(&ball_id);
    write_deployable_state_snap(snap, |st| {
        st.deployables.remove(&ball_id);
    });
    spawned_can_id
}

pub(crate) fn apply_mobile_deployable_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    op: &MobileDeployableDbOp,
) -> Option<PostCommitBallparkOp> {
    match op {
        MobileDeployableDbOp::SweepExpired { expired_ids } => {
            write_deployable_state_snap(snap, |st| {
                for &eid in expired_ids {
                    st.deployables.remove(&eid);
                    st.observatory_pings_done.remove(&eid);
                    st.siphon_last_cycle_unix.remove(&eid);
                }
            });
            for &eid in expired_ids {
                let child_ids: Vec<i64> = snap.items.ids_in_location(eid).collect();
                for cid in child_ids {
                    snap.remove_system_cleanup_item(cid);
                }
                snap.remove_system_cleanup_item(eid);
                snap.item_positions.remove(&eid);
                snap.sp6_lifecycle.space_object_meta.remove(&eid);
            }
            None
        }
        MobileDeployableDbOp::AdvanceTimers {
            solar_system_id,
            now_unix,
        } => {
            if !snap.deployable_state.deployables.is_empty() {
                write_deployable_state_snap(snap, |st| {
                    for rec in st.deployables.values_mut() {
                        if rec.solar_system_id == *solar_system_id {
                            if rec.reinforced_until_unix.is_some_and(|u| *now_unix >= u) {
                                rec.reinforced_until_unix = None;
                            }
                            if !rec.is_unanchored
                                && !rec.anchor_completed
                                && rec.anchor_start_unix > 0
                                && *now_unix
                                    >= rec
                                        .anchor_start_unix
                                        .saturating_add(rec.anchor_duration_secs)
                            {
                                rec.anchor_completed = true;
                            }
                        }
                    }
                });
            }
            if let Some(sde) = sde_opt {
                let meta_ids: Vec<i64> = snap
                    .sp6_lifecycle
                    .space_object_meta
                    .iter()
                    .filter_map(|(&iid, meta)| {
                        (!meta.anchor_completed
                            && meta.anchor_start_unix.is_some_and(|start| {
                                *now_unix
                                    >= start.saturating_add(meta.anchoring_delay_secs.ceil() as u64)
                            })
                            && is_non_disruptor_meta_in_system(snap, sde, *solar_system_id, iid))
                        .then_some(iid)
                    })
                    .collect();
                for iid in meta_ids {
                    if let Some(meta) = snap.sp6_lifecycle.space_object_meta.get_mut(&iid) {
                        meta.anchor_completed = true;
                    }
                }
            }
            None
        }
        MobileDeployableDbOp::RemoveMissingMtu { item_id } => {
            write_deployable_state_snap(snap, |st| {
                st.deployables.remove(item_id);
            });
            None
        }
        MobileDeployableDbOp::LootMtuCargo {
            mtu_item_id,
            target_id,
            mtu_capacity,
        } => {
            if let Some(sde) = sde_opt {
                if !snap.items.contains_key(mtu_item_id)
                    || is_owned_dungeon_object_any_sys_in_snap(snap, *target_id)
                {
                    return None;
                }
                let mut current_vol: f64 = snap
                    .items
                    .items_in_location(*mtu_item_id)
                    .filter(|c| c.quantity > 0)
                    .map(|c| {
                        let u_vol = effective_item_unit_volume(sde, c);
                        u_vol * (c.quantity.max(1) as f64)
                    })
                    .sum();

                let child_ids: Vec<i64> = snap
                    .items
                    .ids_in_location(*target_id)
                    .filter(|id| snap.items.get(id).is_some_and(|c| c.quantity > 0))
                    .collect();

                for cid in child_ids {
                    let Some(child) = snap.items.get(&cid).cloned() else {
                        continue;
                    };
                    let u_vol = effective_item_unit_volume(sde, &child);
                    let total_vol = u_vol * (child.quantity.max(1) as f64);
                    if current_vol + total_vol <= *mtu_capacity {
                        if let Some(child_mut) = snap.get_any_item_mut(cid) {
                            child_mut.location_id = *mtu_item_id;
                            child_mut.flag = InventoryFlag::Cargo;
                            child_mut.version += 1;
                        }
                        current_vol += total_vol;
                    }
                }
            }
            None
        }
        MobileDeployableDbOp::UpdateMtuTargetPosition { target_id, new_pos } => {
            if snap.items.contains_key(target_id)
                && !is_owned_dungeon_object_any_sys_in_snap(snap, *target_id)
            {
                snap.item_positions.insert(*target_id, *new_pos);
            }
            None
        }
        MobileDeployableDbOp::DepotReinforce {
            ball_id,
            reinforced_until_unix,
        } => {
            write_deployable_state_snap(snap, |st| {
                if let Some(r) = st.deployables.get_mut(ball_id) {
                    r.reinforced_until_unix = Some(*reinforced_until_unix);
                }
            });
            None
        }
        MobileDeployableDbOp::DepotDestroyed {
            solar_system_id,
            ball_id,
            owner_id,
            pos_arr,
            now_unix,
        } => {
            let actively_reinforced = read_deployable_state_snap(snap)
                .deployables
                .get(ball_id)
                .is_some_and(|rec| rec.reinforced_until_unix.is_some_and(|u| *now_unix < u));
            if actively_reinforced {
                return None;
            }
            destroy_deployable_with_loot_drop_in_snap(
                snap,
                *solar_system_id,
                *ball_id,
                *owner_id,
                *pos_arr,
                *now_unix,
            )
            .map(|can_id| PostCommitBallparkOp::AddStaticBallWithMeta {
                ball: Ball {
                    id: can_id,
                    type_id: TYPE_CARGO_CONTAINER_JETCAN,
                    position: DVec3::from_array(*pos_arr),
                    velocity: DVec3::ZERO,
                    max_velocity: 0.0,
                    inertia: 1.0,
                    mass: 1_000.0,
                    radius: 20.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Rigid,
                },
                slim_meta: SlimItemMeta {
                    group_id: GROUP_CARGO_CONTAINER,
                    category_id: cat_ids::CELESTIAL,
                    owner_id: *owner_id,
                    ..Default::default()
                },
            })
        }
        MobileDeployableDbOp::MtuDestroyed {
            solar_system_id,
            ball_id,
            owner_id,
            pos_arr,
            now_unix,
        } => {
            let _ = destroy_deployable_with_loot_drop_in_snap(
                snap,
                *solar_system_id,
                *ball_id,
                *owner_id,
                *pos_arr,
                *now_unix,
            );
            None
        }
        MobileDeployableDbOp::SimpleDeployableDestroyed { ball_id } => {
            snap.remove_system_cleanup_item(*ball_id);
            snap.item_positions.remove(ball_id);
            snap.sp6_lifecycle.space_object_meta.remove(ball_id);
            snap.sp6_lifecycle.ship_combat_hp.remove(ball_id);
            write_deployable_state_snap(snap, |st| {
                st.deployables.remove(ball_id);
            });
            None
        }
    }
}

impl PostUnlockSnapOp for MobileDeployableDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        sde_opt: Option<&SdeRegistry>,
        post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        if let Some(effect) = apply_mobile_deployable_in_snap(snap, sde_opt, self) {
            post_commit_bp_ops.push(effect);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_mobile_deployables_in_actor_collecting(
    ballpark: &mut eve_destiny::Ballpark,
    active_module_cycles: &mut Vec<ActiveModuleCycle>,
    mechanic_rng: &MechanicRng,
    sde_opt: Option<&SdeRegistry>,
    db_opt: Option<&Arc<WorldRepository>>,
    rng_opt: Option<&MechanicRng>,
    solar_system_id: u32,
    dt: f64,
    now_unix: u64,
    mmju_shadow: Option<(&mut HashMap<i64, (u64, u64)>, u64)>,
    mut obs_ping_shadow: Option<(&mut HashMap<i64, (u32, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) {
    let (Some(db), Some(sde)) = (db_opt, sde_opt) else {
        return;
    };

    // Single lightweight snapshot check to return early on idle ticks without repeated locks/JSON parses.
    let (needs_ext, expired_ids, has_timer_transition, active_mtus) = db.with_snapshot(|snap| {
        let meta_due = snap
            .sp6_lifecycle
            .space_object_meta
            .iter()
            .any(|(&iid, meta)| {
                !meta.anchor_completed
                    && meta.anchor_start_unix.is_some_and(|start| {
                        now_unix >= start.saturating_add(meta.anchoring_delay_secs.ceil() as u64)
                    })
                    && is_non_disruptor_meta_in_system(snap, sde, solar_system_id, iid)
            });
        let st = &snap.deployable_state;
        if st.deployables.is_empty() && st.mmju_spools.is_empty() {
            return (false, Vec::new(), meta_due, Vec::new());
        }

        let mmju_due = st
            .mmju_spools
            .values()
            .any(|e| e.solar_system_id == solar_system_id && now_unix >= e.complete_at_unix);
        let mut ext_due = mmju_due;
        let mut expired = Vec::new();
        let mut dep_due = false;
        let mut mtus = Vec::new();

        for r in st.deployables.values() {
            if r.solar_system_id != solar_system_id {
                continue;
            }
            let active_t0 = r.anchor_start_unix.saturating_add(r.anchor_duration_secs);
            if now_unix >= r.expires_at_unix {
                expired.push(r.item_id);
            }
            if r.reinforced_until_unix.is_some_and(|u| now_unix >= u)
                || (!r.is_unanchored
                    && !r.anchor_completed
                    && r.anchor_start_unix > 0
                    && now_unix >= active_t0)
            {
                dep_due = true;
            }
            if !ext_due && !r.is_unanchored && now_unix >= active_t0 {
                if r.group_id == GROUP_MOBILE_OBSERVATORY && snap.items.contains_key(&r.item_id) {
                    let eff_now = now_unix.min(r.expires_at_unix.saturating_sub(1));
                    let due_pings = (((eff_now.saturating_sub(active_t0))
                        / OBSERVATORY_PING_INTERVAL_SECS)
                        as u32
                        + 1)
                    .min(OBSERVATORY_TOTAL_PINGS);
                    if due_pings
                        > st
                            .observatory_pings_done
                            .get(&r.item_id)
                            .copied()
                            .unwrap_or(0)
                    {
                        ext_due = true;
                    }
                } else if r.group_id == GROUP_MOBILE_SIPHON && now_unix < r.expires_at_unix {
                    let last_t = st
                        .siphon_last_cycle_unix
                        .get(&r.item_id)
                        .copied()
                        .unwrap_or(active_t0)
                        .max(active_t0);
                    if now_unix.saturating_sub(last_t) >= SIPHON_CYCLE_SECS {
                        ext_due = true;
                    }
                }
            }
            if r.group_id == GROUP_MOBILE_TRACTOR
                && !r.is_unanchored
                && snap.items.contains_key(&r.item_id)
                && (r.anchor_completed || (r.anchor_start_unix > 0 && now_unix >= active_t0))
            {
                mtus.push(r.clone());
            }
        }

        (ext_due, expired, dep_due || meta_due, mtus)
    });

    if !needs_ext && expired_ids.is_empty() && !has_timer_transition && active_mtus.is_empty() {
        return;
    }

    // 0. Process pending MMJU 12s spools, Mobile Observatory 10m pings, and Mobile Siphon cycles before expiry removal
    if needs_ext {
        step_ext_deployables_in_actor_collecting(
            ballpark,
            Some(active_module_cycles),
            sde,
            db,
            rng_opt.or(Some(mechanic_rng)),
            solar_system_id,
            now_unix,
            mmju_shadow,
            obs_ping_shadow.as_mut().map(|(m, seq)| (&mut **m, *seq)),
            post_unlock,
        );
    }

    // 1. Expiry sweep: find all deployables in this solar system where now_unix >= expires_at_unix.
    // Keep `obs_ping_shadow` intact until `SweepExpired` / `ObservatoryStep` commits; post-commit
    // `prune_committed(done_seq)` and `shadow.retain(|_, (_, seq)| *seq > committed_seq)` prune it.
    if !expired_ids.is_empty() {
        for &eid in &expired_ids {
            ballpark.balls.remove(&eid);
            ballpark.combat_states.remove(&eid);
        }
        post_unlock.push_custom_snap_op(MobileDeployableDbOp::SweepExpired { expired_ids });
    }

    // 2. Clear expired reinforcement timers and mark completed anchoring transitions
    if has_timer_transition {
        post_unlock.push_custom_snap_op(MobileDeployableDbOp::AdvanceTimers {
            solar_system_id,
            now_unix,
        });
    }

    // 3. MTU tractoring and looting
    enum MtuScan {
        MissingItem,
        Skip,
        Candidates(Vec<(i64, f64, DVec3)>),
    }

    for mtu in active_mtus {
        let mtu_pos = DVec3::from_array(mtu.position);
        let mtu_type = sde.types.get(&mtu.type_id);
        let mtu_capacity = mtu_type
            .map(|t| t.capacity)
            .filter(|&c| c > 0.0)
            .unwrap_or(27_000.0); // Derived fallback: 27,000 m³
        // SDE dogma attribute 54 (maxRange) or 76 (maxTargetRange) for MTU tractor beam range (MD-P1-4)
        let max_tractor_range = mtu_type
            .and_then(|t| {
                t.default_attributes
                    .get(&54)
                    .or_else(|| t.default_attributes.get(&76))
                    .copied()
            })
            .unwrap_or(125_000.0); // Derived fallback: 125km
        // SDE dogma attribute 1045 (maxTractorVelocity) for MTU tractor beam pulling speed (MD-P1-4)
        let tractor_speed = mtu_type
            .and_then(|t| t.default_attributes.get(&1045).copied())
            .unwrap_or(1_000.0); // Derived fallback: 1,000 m/s
        let loot_radius = 2_500.0; // Derived: standard EVE looting radius

        let owner_in_ballpark = ballpark
            .ball_slim_meta
            .values()
            .any(|m| m.char_id == Some(mtu.owner_id));
        let scan = db.with_snapshot(|snap| {
            if !snap.items.contains_key(&mtu.item_id) {
                return MtuScan::MissingItem;
            }
            let owner_char = snap.characters.get(&mtu.owner_id);
            if owner_char.is_some_and(|c| {
                c.station_id.is_some()
                    || c.structure_id.is_some()
                    || c.solar_system_id != solar_system_id
            }) {
                return MtuScan::Skip;
            }
            let owner_in_system = owner_in_ballpark
                || owner_char.is_some_and(|c| {
                    c.solar_system_id == solar_system_id
                        && c.station_id.is_none()
                        && c.structure_id.is_none()
                });
            if !owner_in_system {
                return MtuScan::Skip;
            }

            let current_mtu_vol: f64 = snap
                .items
                .items_in_location(mtu.item_id)
                .filter(|it| it.quantity > 0)
                .map(|it| {
                    let u_vol = effective_item_unit_volume(sde, it);
                    u_vol * (it.quantity.max(1) as f64)
                })
                .sum();
            let mut raw_targets: Vec<(i64, DVec3)> = Vec::new();
            for it in snap.items.items_in_location(solar_system_id as i64) {
                if it.item_id == mtu.item_id || it.owner_id != mtu.owner_id {
                    continue;
                }
                if is_owned_dungeon_object_in_snap(snap, solar_system_id, it.item_id) {
                    continue;
                }
                let is_wreck = sde
                    .types
                    .get(&it.type_id)
                    .is_some_and(|t| t.group_id == GROUP_WRECK);
                let is_container = it.type_id == TYPE_CARGO_CONTAINER_JETCAN
                    || sde.types.get(&it.type_id).is_some_and(|t| {
                        t.group_id == GROUP_CARGO_CONTAINER
                            || t.group_id == GROUP_SECURE_CARGO_CONTAINER
                            || t.group_id == GROUP_AUDIT_LOG_SECURE_CONTAINER
                    });
                if !is_wreck && !is_container {
                    continue;
                }
                if let Some(pos) = ballpark
                    .balls
                    .get(&it.item_id)
                    .map(|b| b.position)
                    .or_else(|| {
                        snap.item_positions
                            .get(&it.item_id)
                            .copied()
                            .map(DVec3::from_array)
                    })
                {
                    raw_targets.push((it.item_id, pos));
                }
            }

            let mut list = Vec::new();
            for (tid, p) in raw_targets {
                let dist = (p - mtu_pos).length();
                if dist > max_tractor_range {
                    continue;
                }
                let mut has_any = false;
                let mut can_loot_any = false;
                for c in snap.items.items_in_location(tid) {
                    if c.quantity > 0 {
                        has_any = true;
                        if dist <= loot_radius {
                            let u_vol = effective_item_unit_volume(sde, c);
                            if current_mtu_vol + u_vol * (c.quantity.max(1) as f64) <= mtu_capacity
                            {
                                can_loot_any = true;
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
                if !has_any || (dist <= loot_radius && !can_loot_any) {
                    continue;
                }
                list.push((tid, dist, p));
            }
            MtuScan::Candidates(list)
        });

        let candidates = match scan {
            MtuScan::MissingItem => {
                post_unlock.push_custom_snap_op(MobileDeployableDbOp::RemoveMissingMtu {
                    item_id: mtu.item_id,
                });
                continue;
            }
            MtuScan::Skip => continue,
            MtuScan::Candidates(list) => list,
        };

        if candidates.is_empty() {
            continue;
        }

        // Closest first
        let Some((target_id, target_dist, target_pos)) = candidates
            .into_iter()
            .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        else {
            continue;
        };

        if target_dist <= loot_radius {
            // Loot cargo into MTU hold, enforcing capacity
            post_unlock.push_custom_snap_op(MobileDeployableDbOp::LootMtuCargo {
                mtu_item_id: mtu.item_id,
                target_id,
                mtu_capacity,
            });
        } else {
            // Tractor target towards MTU at tractor_speed
            let dir = (mtu_pos - target_pos).normalize_or_zero();
            let step = tractor_speed * dt;
            let new_pos = if step >= target_dist - loot_radius {
                mtu_pos - dir * loot_radius
            } else {
                target_pos + dir * step
            };
            if let Some(b) = ballpark.balls.get_mut(&target_id) {
                b.position = new_pos;
            }
            post_unlock.push_custom_snap_op(MobileDeployableDbOp::UpdateMtuTargetPosition {
                target_id,
                new_pos: [new_pos.x, new_pos.y, new_pos.z],
            });
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum MobileExtDbOp {
    MmjuComplete {
        solar_system_id: u32,
        now_unix: u64,
        due_ship_ids: Vec<i64>,
        jumped_positions: Vec<(i64, [f64; 3])>,
    },
    ObservatoryStep {
        now_unix: u64,
        updated_obs: Vec<(i64, u32)>,
        decloaked_ships: Vec<i64>,
        cleared_active_modules: Vec<i64>,
        notices: Vec<PendingDecloakNotice>,
    },
    StepSiphons {
        solar_system_id: u32,
        only_unit_id: Option<i64>,
        now_unix: u64,
    },
}

pub(crate) fn apply_mobile_ext_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    op: &MobileExtDbOp,
) {
    match op {
        MobileExtDbOp::MmjuComplete {
            solar_system_id,
            now_unix,
            due_ship_ids,
            jumped_positions,
        } => {
            write_deployable_state_snap(snap, |st| {
                for &sid in due_ship_ids {
                    if st.mmju_spools.get(&sid).is_some_and(|e| {
                        e.solar_system_id == *solar_system_id && *now_unix >= e.complete_at_unix
                    }) {
                        st.mmju_spools.remove(&sid);
                    }
                }
            });
            for &(sid, pos) in jumped_positions {
                snap.item_positions.insert(sid, pos);
            }
        }
        MobileExtDbOp::ObservatoryStep {
            now_unix,
            updated_obs,
            decloaked_ships,
            cleared_active_modules,
            notices,
        } => {
            for &mid in cleared_active_modules {
                snap.clear_module_active_state(mid);
            }
            if !updated_obs.is_empty() || !decloaked_ships.is_empty() || !notices.is_empty() {
                write_deployable_state_snap(snap, |st| {
                    for &(oid, cnt) in updated_obs {
                        let prev = st.observatory_pings_done.get(&oid).copied().unwrap_or(0);
                        if cnt > prev {
                            st.observatory_pings_done.insert(oid, cnt);
                            if let Some(rec) = st.deployables.get_mut(&oid) {
                                rec.last_ping_unix = Some(*now_unix);
                            }
                        }
                    }
                    for &sid in decloaked_ships {
                        st.cloak_activated_unix.remove(&sid);
                    }
                    st.pending_decloak_notifications
                        .extend(notices.iter().cloned());
                });
            }
        }
        MobileExtDbOp::StepSiphons {
            solar_system_id,
            only_unit_id,
            now_unix,
        } => {
            if let Some(sde) = sde_opt {
                apply_step_siphons_in_snap(snap, sde, *solar_system_id, *only_unit_id, *now_unix);
            }
        }
    }
}

impl PostUnlockSnapOp for MobileExtDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        sde_opt: Option<&SdeRegistry>,
        _post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        apply_mobile_ext_in_snap(snap, sde_opt, self);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_ext_deployables_in_actor_collecting(
    ballpark: &mut eve_destiny::Ballpark,
    active_module_cycles: Option<&mut Vec<ActiveModuleCycle>>,
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
    rng_opt: Option<&MechanicRng>,
    solar_system_id: u32,
    now_unix: u64,
    mmju_shadow: Option<(&mut HashMap<i64, (u64, u64)>, u64)>,
    obs_ping_shadow: Option<(&mut HashMap<i64, (u32, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) {
    step_mmju_spools_in_actor_collecting(
        ballpark,
        active_module_cycles.as_deref().map(Vec::as_slice),
        sde,
        db,
        solar_system_id,
        now_unix,
        mmju_shadow,
        post_unlock,
    );
    step_observatories_in_actor_collecting(
        ballpark,
        active_module_cycles,
        sde,
        db,
        rng_opt,
        solar_system_id,
        now_unix,
        obs_ping_shadow,
        post_unlock,
    );
    step_siphons_collecting(db, solar_system_id, None, now_unix, post_unlock);
}

#[allow(clippy::too_many_arguments)]
fn step_mmju_spools_in_actor_collecting(
    ballpark: &mut eve_destiny::Ballpark,
    active_module_cycles: Option<&[ActiveModuleCycle]>,
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
    solar_system_id: u32,
    now_unix: u64,
    mut mmju_shadow: Option<(&mut HashMap<i64, (u64, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) {
    let (committed_seq, completed): (u64, Vec<MmjuSpoolEntry>) = db.with_snapshot(|snap| {
        let cseq = snap
            .sp6_lifecycle
            .post_unlock_committed_seq
            .get(&solar_system_id)
            .copied()
            .unwrap_or(0);
        if snap.deployable_state.mmju_spools.is_empty() {
            return (cseq, Vec::new());
        }
        let due = read_deployable_state_snap(snap)
            .mmju_spools
            .values()
            .filter(|e| {
                let pending_same = mmju_shadow
                    .as_ref()
                    .and_then(|(m, _)| m.get(&e.ship_id).copied())
                    .is_some_and(|(at, seq)| at == e.complete_at_unix && seq > cseq);
                e.solar_system_id == solar_system_id
                    && now_unix >= e.complete_at_unix
                    && !pending_same
            })
            .cloned()
            .collect();
        (cseq, due)
    });
    if let Some((m, _)) = mmju_shadow.as_mut() {
        m.retain(|_, (_, seq)| *seq > committed_seq);
    }
    if completed.is_empty() {
        return;
    }
    if let Some((m, pending_seq)) = mmju_shadow.as_mut() {
        for e in &completed {
            m.insert(e.ship_id, (e.complete_at_unix, *pending_seq));
        }
    }
    let due_ship_ids: Vec<i64> = completed.iter().map(|e| e.ship_id).collect();
    let mut jumped_positions: Vec<(i64, [f64; 3])> = Vec::new();
    let siege_attr = find_attr_id_by_name(sde, "siegeModeWarpStatus");
    let disallow_dock_attr = find_attr_id_by_name(sde, "disallowDocking");
    let disallow_jump_attr = find_attr_id_by_name(sde, "disallowDriveJumping");
    for entry in completed {
        let Some(ship_ball) = ballpark.balls.get(&entry.ship_id).cloned() else {
            continue;
        };
        let jump_dir = mmju_jump_dir(&ship_ball);
        let dest_pos = ship_ball.position + jump_dir * MMJU_JUMP_DISTANCE_M;
        if active_module_cycles
            .is_some_and(|cycles| cycles.iter().any(|c| c.ship_id == entry.ship_id && c.immobilize_self))
        {
            continue;
        }
        let valid_in_db = db.with_snapshot(|snap| {
            let st = read_deployable_state_snap(snap);
            let rec = st.deployables.get(&entry.unit_id)?;
            let is_active = !rec.is_unanchored
                && now_unix < rec.expires_at_unix
                && (rec.anchor_completed
                    || (rec.anchor_start_unix > 0
                        && now_unix >= rec.anchor_start_unix.saturating_add(rec.anchor_duration_secs)));
            if rec.solar_system_id != solar_system_id || !is_active || !snap.items.contains_key(&entry.unit_id) {
                return None;
            }
            let pilot_aboard = snap.characters.get(&entry.char_id).is_some_and(|c| {
                c.active_ship_id == entry.ship_id
                    && c.station_id.is_none()
                    && c.structure_id.is_none()
                    && c.solar_system_id == solar_system_id
            });
            if !pilot_aboard {
                return None;
            }
            let skyhook_linked = snap
                .sov_runtime
                .skyhook_silo_links
                .values()
                .any(|&(_, sid, until, _)| sid == entry.ship_id && now_unix < until);
            let immobilizer_active = snap.items.items_in_location(entry.ship_id).any(|it| {
                let flag_u16 = it.flag as u16;
                let fitted_rack_or_sub = matches!(
                    classify_slot_flag(flag_u16),
                    SlotKind::Low | SlotKind::Med | SlotKind::High | SlotKind::Subsystem
                ) || (EXTENDED_SUBSYSTEM_SLOT_START..=EXTENDED_SUBSYSTEM_SLOT_END)
                    .contains(&flag_u16);
                fitted_rack_or_sub
                    && snap.is_module_active_state(it.item_id)
                    && sde.types.get(&it.type_id).is_some_and(|t| {
                        let attr_nz = |aid: Option<u16>| {
                            aid.and_then(|a| t.default_attributes.get(&a).copied())
                                .unwrap_or(0.0)
                                != 0.0
                        };
                        attr_nz(siege_attr) || attr_nz(disallow_dock_attr) || attr_nz(disallow_jump_attr)
                    })
            });
            if skyhook_linked
                || immobilizer_active
                || is_pos_forcefield_blocked_in_snap(
                    snap,
                    sde,
                    ballpark,
                    solar_system_id,
                    entry.char_id,
                    entry.ship_id,
                    &[ship_ball.position, dest_pos],
                    now_unix,
                )
            {
                return None;
            }
            let pos = snap
                .item_positions
                .get(&entry.unit_id)
                .copied()
                .map(DVec3::from_array)
                .unwrap_or_else(|| DVec3::from_array(rec.position));
            Some(pos)
        });
        let Some(unit_pos) = valid_in_db else {
            continue;
        };
        let is_blocked = ballpark.is_ball_scrambled(entry.ship_id)
            || ballpark
                .combat_states
                .get(&entry.ship_id)
                .is_some_and(|cs| cs.is_cloaked || cs.is_mwd_mjd_disabled);
        if is_blocked {
            continue;
        }
        let unit_radius = ballpark
            .balls
            .get(&entry.unit_id)
            .map(|u| u.radius)
            .unwrap_or(150.0);
        let surface_dist =
            ((ship_ball.position - unit_pos).length() - ship_ball.radius - unit_radius).max(0.0);
        let can_jump = !matches!(ship_ball.mode, MovementMode::Warp { .. })
            && surface_dist <= MMJU_ACTIVATION_RANGE_M
            && ship_ball.mass < MMJU_MAX_SHIP_MASS_KG;
        if !can_jump {
            continue;
        }
        if let Ok(new_pos) = ballpark.micro_jump(entry.ship_id, MMJU_JUMP_DISTANCE_M) {
            jumped_positions.push((entry.ship_id, new_pos.to_array()));
        }
    }
    post_unlock.push_custom_snap_op(MobileExtDbOp::MmjuComplete {
        solar_system_id,
        now_unix,
        due_ship_ids,
        jumped_positions,
    });
}

#[allow(clippy::too_many_arguments)]
fn step_observatories_in_actor_collecting(
    ballpark: &mut eve_destiny::Ballpark,
    mut active_module_cycles: Option<&mut Vec<ActiveModuleCycle>>,
    sde: &SdeRegistry,
    db: &Arc<WorldRepository>,
    rng_opt: Option<&MechanicRng>,
    solar_system_id: u32,
    now_unix: u64,
    mut obs_ping_shadow: Option<(&mut HashMap<i64, (u32, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) {
    let (committed_seq, observatories, mut pings_done_map, cloak_starts): (
        u64,
        Vec<MobileDeployableRecord>,
        HashMap<i64, u32>,
        HashMap<i64, u64>,
    ) = db.with_snapshot(|snap| {
        let cseq = snap
            .sp6_lifecycle
            .post_unlock_committed_seq
            .get(&solar_system_id)
            .copied()
            .unwrap_or(0);
        let st = read_deployable_state_snap(snap);
        let obs = st
            .deployables
            .values()
            .filter(|r| {
                r.solar_system_id == solar_system_id
                    && r.group_id == GROUP_MOBILE_OBSERVATORY
                    && !r.is_unanchored
                    && snap.items.contains_key(&r.item_id)
            })
            .cloned()
            .collect();
        (cseq, obs, st.observatory_pings_done, st.cloak_activated_unix)
    });
    if let Some((shadow, _)) = obs_ping_shadow.as_mut() {
        shadow.retain(|_, (_, seq)| *seq > committed_seq);
    }
    if observatories.is_empty() {
        return;
    }
    if let Some((shadow, _)) = obs_ping_shadow.as_ref() {
        for (&oid, &(cnt, seq)) in shadow.iter() {
            if seq > committed_seq {
                pings_done_map
                    .entry(oid)
                    .and_modify(|v| *v = (*v).max(cnt))
                    .or_insert(cnt);
            }
        }
    }

    let mut obs_sorted = observatories;
    obs_sorted.sort_by_key(|r| r.item_id);

    let mut cloaked_ships: Vec<(i64, f64)> = ballpark
        .combat_states
        .iter()
        .filter(|(_, cs)| cs.is_cloaked && cs.gate_cloak_remaining_ticks == 0)
        .map(|(&sid, cs)| (sid, cs.cloak_stabilization_remaining_s))
        .collect();
    cloaked_ships.sort_by_key(|(sid, _)| *sid);

    let mut decloaked_ships: Vec<i64> = Vec::new();
    let mut updated_obs: Vec<(i64, u32)> = Vec::new();

    for obs in obs_sorted {
        let active_start = obs.anchor_start_unix.saturating_add(obs.anchor_duration_secs);
        if now_unix < active_start {
            continue;
        }
        let eff_now = now_unix.min(obs.expires_at_unix.saturating_sub(1));
        let due_pings = (((eff_now.saturating_sub(active_start)) / OBSERVATORY_PING_INTERVAL_SECS)
            as u32
            + 1)
        .min(OBSERVATORY_TOTAL_PINGS);
        let done = pings_done_map.get(&obs.item_id).copied().unwrap_or(0);
        if due_pings <= done {
            continue;
        }
        pings_done_map.insert(obs.item_id, due_pings);
        if let Some((shadow, pending_seq)) = obs_ping_shadow.as_mut() {
            shadow.insert(obs.item_id, (due_pings, *pending_seq));
        }
        updated_obs.push((obs.item_id, due_pings));

        for ping_idx in (done + 1)..=due_pings {
            let ping_ts =
                active_start.saturating_add(((ping_idx - 1) as u64) * OBSERVATORY_PING_INTERVAL_SECS);
            for &(ship_id, stab_rem_s) in &cloaked_ships {
                if decloaked_ships.contains(&ship_id) {
                    continue;
                }
                let cloak_start = cloak_starts.get(&ship_id).copied().unwrap_or(0);
                if stab_rem_s > 0.0 && ping_ts < cloak_start.saturating_add(CLOAK_STABILIZATION_SECS)
                {
                    continue;
                }
                if rng_opt.is_some_and(|r| r.roll(OBSERVATORY_DECLOAK_PROB)) {
                    decloaked_ships.push(ship_id);
                }
            }
        }
    }

    if updated_obs.is_empty() && decloaked_ships.is_empty() {
        return;
    }

    let mut notices = Vec::new();
    let mut cleared_active_modules = Vec::new();
    for &sid in &decloaked_ships {
        let mut removed_cloaks = Vec::new();
        if let Some(cycles) = active_module_cycles.as_deref_mut() {
            let mut kept = Vec::with_capacity(cycles.len());
            for cyc in cycles.drain(..) {
                let is_cloak = cyc.ship_id == sid
                    && (cyc.effect_name.to_ascii_lowercase().contains("cloak")
                        || sde
                            .types
                            .get(&cyc.module_type_id)
                            .is_some_and(|t| t.group_id == group_ids::CLOAKING_DEVICE));
                if is_cloak {
                    removed_cloaks.push(cyc);
                } else {
                    kept.push(cyc);
                }
            }
            *cycles = kept;
        }
        for rc in &removed_cloaks {
            cleared_active_modules.push(rc.module_id);
        }

        let need_fallback = removed_cloaks.is_empty();
        let (pilot_opt, fallback_cloak_mod) = db.with_snapshot(|snap| {
            let pilot = snap
                .characters
                .character_by_active_ship(sid)
                .map(|c| c.character_id)
                .or_else(|| snap.items.get(&sid).map(|i| i.owner_id));
            let fb = if need_fallback {
                snap.items
                    .items_in_location(sid)
                    .find(|i| {
                        sde.types
                            .get(&i.type_id)
                            .is_some_and(|t| t.group_id == group_ids::CLOAKING_DEVICE)
                    })
                    .map(|i| (i.item_id, i.type_id))
            } else {
                None
            };
            (pilot, fb)
        });
        if let Some((mid, _)) = fallback_cloak_mod {
            cleared_active_modules.push(mid);
        }

        if removed_cloaks.is_empty() {
            if let Some((mid, mtid)) = fallback_cloak_mod {
                removed_cloaks.push(ActiveModuleCycle {
                    ship_id: sid,
                    module_id: mid,
                    module_type_id: mtid,
                    owner_char_id: pilot_opt,
                    effect_name: "effects.Cloak".to_string(),
                    repeat: 1,
                    duration_s: 5.0,
                    ..Default::default()
                });
            }
        }

        let cloak_mod_id_opt = removed_cloaks.first().map(|c| c.module_id);
        let sde_tgt_delay_s = removed_cloaks
            .first()
            .and_then(|c| sde.types.get(&c.module_type_id))
            .and_then(|t| t.default_attributes.get(&560).copied())
            .map(|ms| if ms > 200.0 { ms / 1000.0 } else { ms })
            .unwrap_or(5.0)
            .max(5.0);
        if let Some(cs) = ballpark.combat_states.get_mut(&sid) {
            if cs.cloak_configured_targeting_delay_s <= 0.0 {
                cs.cloak_configured_targeting_delay_s = sde_tgt_delay_s;
            }
        }
        ballpark.deactivate_cloak(sid);
        if let Some(mut meta) = ballpark.ball_slim_meta.get(&sid).cloned() {
            meta.is_cloaked = false;
            ballpark.change_slim_item(sid, meta);
        }
        ballpark.emit_event(
            Some(sid),
            eve_destiny::DestinyEvent::OnSpecialFX {
                ball_id: sid,
                module_id: cloak_mod_id_opt,
                guid: "effects.Cloak".to_string(),
                is_active: false,
            },
        );
        let fallback_owner_id = ballpark
            .ball_slim_meta
            .get(&sid)
            .and_then(|m| (m.owner_id > 0).then_some(m.owner_id));
        if pilot_opt.is_some() || fallback_owner_id.is_some() {
            for rc in removed_cloaks {
                post_unlock.push(PostUnlockIntent::DeactivationHook(
                    DeferredDeactivationHookOp {
                        solar_system_id,
                        char_id: pilot_opt,
                        fallback_owner_id,
                        cycle: rc,
                    },
                ));
            }
        }
        if let Some(cid) = pilot_opt.filter(|&c| c > 0) {
            notices.push(PendingDecloakNotice {
                char_id: cid,
                ship_id: sid,
                module_id: cloak_mod_id_opt.unwrap_or(0),
            });
        }
    }

    post_unlock.push_custom_snap_op(MobileExtDbOp::ObservatoryStep {
        now_unix,
        updated_obs,
        decloaked_ships,
        cleared_active_modules,
        notices,
    });
}

fn step_siphons_collecting(
    db: &Arc<WorldRepository>,
    solar_system_id: u32,
    only_unit_id: Option<i64>,
    now_unix: u64,
    post_unlock: &mut PostUnlockOps,
) {
    let has_due_siphon = db.with_snapshot(|snap| {
        if !snap
            .deployable_state
            .deployables
            .values()
            .any(|v| v.group_id == GROUP_MOBILE_SIPHON)
            && !snap.owner_notes.values().any(|n| n.note.contains("1247"))
        {
            return false;
        }
        let st = read_deployable_state_snap(snap);
        st.deployables.values().any(|r| {
            if r.solar_system_id != solar_system_id
                || r.group_id != GROUP_MOBILE_SIPHON
                || !only_unit_id.is_none_or(|uid| r.item_id == uid)
                || r.is_unanchored
                || now_unix >= r.expires_at_unix
            {
                return false;
            }
            let active_t0 = r.anchor_start_unix.saturating_add(r.anchor_duration_secs);
            if now_unix < active_t0 {
                return false;
            }
            let last_t = st
                .siphon_last_cycle_unix
                .get(&r.item_id)
                .copied()
                .unwrap_or(active_t0)
                .max(active_t0);
            now_unix.saturating_sub(last_t) >= SIPHON_CYCLE_SECS
        })
    });
    if has_due_siphon {
        post_unlock.push_custom_snap_op(MobileExtDbOp::StepSiphons {
            solar_system_id,
            only_unit_id,
            now_unix,
        });
    }
}

pub(crate) fn apply_step_siphons_in_snap(
    snap: &mut WorldStateSnapshot,
    sde: &SdeRegistry,
    solar_system_id: u32,
    only_unit_id: Option<i64>,
    now_unix: u64,
) {
    let st = read_deployable_state_snap(snap);
    let mut units: Vec<(MobileDeployableRecord, u64)> = st
        .deployables
        .values()
        .filter(|r| {
            r.solar_system_id == solar_system_id
                && r.group_id == GROUP_MOBILE_SIPHON
                && only_unit_id.is_none_or(|uid| r.item_id == uid)
                && !r.is_unanchored
                && snap.items.contains_key(&r.item_id)
                && now_unix < r.expires_at_unix
                && (r.anchor_completed
                    || (r.anchor_start_unix > 0
                        && now_unix >= r.anchor_start_unix.saturating_add(r.anchor_duration_secs)))
        })
        .map(|r| {
            let active_t0 = r.anchor_start_unix.saturating_add(r.anchor_duration_secs);
            let last_t = st
                .siphon_last_cycle_unix
                .get(&r.item_id)
                .copied()
                .unwrap_or(active_t0)
                .max(active_t0);
            (r.clone(), last_t)
        })
        .collect();
    units.sort_by_key(|(r, _)| r.item_id);

    let mut cycle_updates: Vec<(i64, u64)> = Vec::new();
    for (unit, last_t) in units {
        let cycles = now_unix.saturating_sub(last_t) / SIPHON_CYCLE_SECS;
        if cycles == 0 {
            continue;
        }
        let new_last = last_t.saturating_add(cycles * SIPHON_CYCLE_SECS);
        cycle_updates.push((unit.item_id, new_last));

        let Some(u_type) = sde.types.get(&unit.type_id) else {
            continue;
        };
        let cap_m3 = u_type.capacity.max(0.0);
        if cap_m3 <= 0.0 {
            continue;
        }
        let raw_rate = u_type.default_attributes.get(&1928).copied().unwrap_or(0.0) as i64;
        let pro_rate = u_type.default_attributes.get(&1929).copied().unwrap_or(0.0) as i64;
        let poly_rate = u_type.default_attributes.get(&1933).copied().unwrap_or(0.0) as i64;
        let waste_pct = u_type
            .default_attributes
            .get(&1930)
            .copied()
            .unwrap_or(10.0)
            .max(0.0);

        let upos = snap
            .item_positions
            .get(&unit.item_id)
            .copied()
            .map(DVec3::from_array)
            .unwrap_or_else(|| DVec3::from_array(unit.position));

        let mut target_locs: Vec<i64> = snap
            .items
            .items_in_location(solar_system_id as i64)
            .filter(|it| {
                sde.types
                    .get(&it.type_id)
                    .is_some_and(|t| is_siphon_target_pos_group(t.group_id))
                    && snap
                        .item_positions
                        .get(&it.item_id)
                        .is_some_and(|p| (upos - DVec3::from_array(*p)).length() <= SIPHON_MAX_GRID_DIST_M)
            })
            .map(|it| it.item_id)
            .collect();
        target_locs.sort_unstable();
        target_locs.dedup();
        if target_locs.is_empty() {
            continue;
        }

        let mut used_m3: f64 = snap
            .items
            .items_in_location(unit.item_id)
            .filter(|i| i.quantity > 0)
            .map(|i| {
                sde.types.get(&i.type_id).map(|t| t.volume).unwrap_or(0.01) * (i.quantity as f64)
            })
            .sum();

        for (rate, kind) in [(raw_rate, 0u8), (pro_rate, 1u8), (poly_rate, 2u8)] {
            if rate <= 0 {
                continue;
            }
            let mut rem_steal = rate.saturating_mul(cycles as i64);
            let mut stack_ids: Vec<i64> = Vec::new();
            for &loc_id in &target_locs {
                let pos_owner_opt = snap.items.get(&loc_id).map(|pos| pos.owner_id);
                for i in snap.items.items_in_location(loc_id) {
                    if pos_owner_opt == Some(i.owner_id)
                        && matches!(i.flag, InventoryFlag::Cargo | InventoryFlag::None)
                        && i.quantity > 0
                        && !snap.is_item_locked_in_contract_or_job(i.item_id)
                        && sde.types.get(&i.type_id).is_some_and(|t| match kind {
                            0 => SIPHON_RAW_MOON_GROUPS.contains(&t.group_id),
                            1 => SIPHON_PROCESSED_MOON_GROUPS.contains(&t.group_id),
                            _ => t.group_id == SIPHON_POLYMER_GROUP,
                        })
                    {
                        stack_ids.push(i.item_id);
                    }
                }
            }
            stack_ids.sort_unstable();

            for sid in stack_ids {
                if rem_steal <= 0 {
                    break;
                }
                let Some((mat_tid, avail)) = snap
                    .items
                    .get(&sid)
                    .map(|i| (i.type_id, i64::from(i.quantity)))
                else {
                    continue;
                };
                let u_vol = sde
                    .types
                    .get(&mat_tid)
                    .map(|t| t.volume)
                    .unwrap_or(0.01)
                    .max(0.0001);
                let max_fit = ((cap_m3 - used_m3).max(0.0) / u_vol).floor() as i64;
                if max_fit <= 0 {
                    break;
                }
                // Total removed = stolen + ceil(stolen * waste%), capped by `avail`.
                let max_from_avail = if waste_pct > 0.0 {
                    ((avail as f64) / (1.0 + waste_pct / 100.0)).floor().max(1.0) as i64
                } else {
                    avail
                };
                let stolen = rem_steal.min(max_fit).min(max_from_avail).min(avail);
                if stolen <= 0 {
                    continue;
                }
                let waste = (((stolen as f64) * (waste_pct / 100.0)).ceil() as i64).min(avail - stolen);
                let total_drain = stolen + waste;
                let stolen_i32 = i32::try_from(stolen).unwrap_or(i32::MAX);

                let mut emptied = false;
                if let Some(src_it) = snap.get_any_item_mut(sid) {
                    let next_qty = (i64::from(src_it.quantity) - total_drain).max(0);
                    src_it.quantity = i32::try_from(next_qty).unwrap_or(0);
                    src_it.version += 1;
                    emptied = src_it.quantity <= 0;
                }
                if emptied {
                    snap.remove_system_cleanup_item(sid);
                }

                let existing_dest = snap
                    .items
                    .items_in_location(unit.item_id)
                    .find(|i| i.type_id == mat_tid && !i.singleton)
                    .map(|i| i.item_id);
                if let Some(did) = existing_dest {
                    if let Some(dst) = snap.get_any_item_mut(did) {
                        dst.quantity = dst.quantity.saturating_add(stolen_i32);
                        dst.version += 1;
                    }
                } else {
                    snap.next_entity_id += 1;
                    let nid = snap.next_entity_id;
                    snap.insert_item_record(InventoryItemRecord {
                        item_id: nid,
                        type_id: mat_tid,
                        owner_id: unit.owner_id,
                        location_id: unit.item_id,
                        flag: InventoryFlag::Cargo,
                        quantity: stolen_i32,
                        singleton: false,
                        version: 1,
                        ..Default::default()
                    });
                }
                used_m3 += u_vol * (stolen as f64);
                rem_steal -= stolen;
            }
        }
    }

    if !cycle_updates.is_empty() {
        write_deployable_state_snap(snap, |st_mut| {
            for (uid, ts) in cycle_updates {
                st_mut.siphon_last_cycle_unix.insert(uid, ts);
            }
        });
    }
}
