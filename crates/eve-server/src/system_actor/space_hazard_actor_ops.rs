//! In-actor Abyssal hazard/pylon ticks, Abyssal room conduit unlocks, Proving Grounds
//! arena boundary hazard steps, Zarzakh gravity hazard ticks, and supporting SDE/DB helpers
//! (`Option 2D` runtime layer boundary).

#![forbid(unsafe_code)]

use crate::router::binding::binding_helpers::GROUP_CARGO_CONTAINER;
use crate::router::cache_notifications::dispatch_scope_from_db;
use crate::router::notify_registry::{
    emit_typed_target_to_char_capped, emit_typed_target_to_char_with_id_type, OnDeathzoneStateUpdate,
    OnPVPFilamentsCharacterStatistics, OnPVPFilamentsLeaderboard, OnSessionChanged,
    TypedNotification,
};
use crate::router::session_transition::apply_character_transition_opt_sde_in_snap;
use crate::router::{PendingMachoNotification, TransitionLocation};
use crate::system_actor::post_unlock::{
    PostCommitBallparkOp, PostUnlockCommitCallback, PostUnlockOps, PostUnlockSnapOp,
};
use eve_db::lock_rank::{AnyRwLock, RankedRwLock, RANK_LEAF};
use eve_db::{
    DetailedKillmail, InventoryFlag, InventoryItemRecord, IskCents, KillmailAttackerEntry,
    KillmailItemEntry, KillmailRecord, PvpArenaMatchInstance, PvpEventSchedule, PvpFilamentStore,
    WallFileTime, WorldRepository, WorldStateSnapshot,
};
use eve_destiny::{Ball, Ballpark, CombatState, DamageVector, MovementMode, SlimItemMeta};
use eve_proto::PyRep;
use eve_sde::classification::{
    cat_ids, group_ids, is_abyssal_system as sde_is_abyssal_system,
    is_abyssal_system_id_range, type_ids, ABYSSAL_SYSTEM_ID_RANGE, STATION_ID_MIN,
    ZARZAKH_SYSTEM_ID,
};
use eve_sde::{attr_ids, InvType, SdeRegistry, SolarSystemId, TypeId};
use glam::DVec3;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

type CharacterId = i64;
type ItemId = i64;

pub const ABYSSAL_SPACE_SYSTEM_ID: SolarSystemId = 32_000_001;
pub const VOID_SPACE_SYSTEM_ID: SolarSystemId = 32_000_002;
pub const ABYSSAL_ROOM_BOUNDARY_RADIUS_M: f64 = 75_000.0;

pub const TACHYON_CLOUD_TYPE_ID: TypeId = 80_876;
pub const PROVING_TACHYON_CLOUD_TYPE_ID: TypeId = 64_896;
pub const BIOLUMINESCENT_CLOUD_SMALL_TYPE_ID: TypeId = 47_439;
pub const BIOLUMINESCENT_CLOUD_TYPE_ID: TypeId = 47_440;
pub const BIOLUMINESCENT_CLOUD_LARGE_TYPE_ID: TypeId = 47_441;
pub const FILAMENT_CLOUD_SMALL_TYPE_ID: TypeId = 47_620;
pub const FILAMENT_CLOUD_TYPE_ID: TypeId = 47_472;
pub const FILAMENT_CLOUD_LARGE_TYPE_ID: TypeId = 47_473;
pub const SPATIAL_CLOUD_RADIUS_M: f64 = 15_000.0;

pub const MULTIBODY_TRACKING_PYLON_TYPE_ID: TypeId = 47_469;
pub const MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID: TypeId = 47_470;
pub const AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID: TypeId = 47_437;
pub const AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID: TypeId = 47_438;
pub const AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID: TypeId = 48_254;

pub const PROVING_ARENA_MIN_X_M: f64 = 50_000_000.0;
pub const PROVING_ARENA_SLOT_STRIDE_M: f64 = 5_000_000.0;
pub const PROVING_ARENA_BOUNDARY_RADIUS_M: f64 = 75_000.0;
pub const PROVING_ARENA_DURATION_SECS: u64 = 900;
pub const PROVING_WIN_POINTS: i64 = 100;
pub const PROVING_LOSS_POINTS: i64 = 25;
pub const PROVING_HAZARD_BASE_DPS: f64 = 250.0;
pub const PROVING_HAZARD_RAMP_PER_TICK: f64 = 0.5;

const TYPE_CORPSE: TypeId = 25;
const GROUP_BIOMASS: u32 = 14;
const GROUP_CAPSULE: u32 = 29;
const GROUP_SENTRY_DRONE: u32 = 100;
const TYPE_SOLO_PROVING_REWARD_FALLBACK: u32 = 52_996;
const ABYSSAL_DEATHZONE_ATTACKER_CORP_ID: i64 = 1_000_298;
const DEFAULT_FALLBACK_CORP_ID: i64 = 1_000_009;
const FULCRUM_STATION_ID: i64 = 60_015_187;
const ABYSSAL_SYNTH_BALL_END: i64 = 100_000_000;

const ZARZAKH_SAFE_GROUPS: &[u32] = &[group_ids::SUN + 4, 15, 4549]; // Stargate (10), Station (15), Interstellar Shipcaster (4549)
const ZARZAKH_SHIPCASTER_TYPES: &[TypeId] = &[78_334, 79_018];
const SUPPRESSOR_EXEMPT_DRONE_TYPE: TypeId = 60_481;
const SUPPRESSOR_TESSERA_START: TypeId = 48_262;
const SUPPRESSOR_TESSERA_END: TypeId = 48_265;
const SUPPRESSOR_EXTRA_GROUPS: &[u32] = &[1997, 4037, 297];
const PYLON_EXCLUDED_GROUPS: &[u32] = &[1971, 1981, 1991, 4081];
const PYLON_EXCLUDED_TYPES: &[TypeId] = &[47_685, 47_686, 47_951, 49_661, 49_662];

/// Deterministic lookup of a single SDE dogma attribute ID by exact attribute name.
pub fn find_attr_id_by_name(sde: &SdeRegistry, name: &str) -> Option<u16> {
    sde.attributes
        .values()
        .find(|a| a.name == name)
        .map(|a| a.attribute_id)
}

/// Computes deterministic ESI killmail hash (`SHA-1` of `<victim><attacker><shipType><filetime>`).
pub fn compute_killmail_esi_hash(
    victim_char_id: i64,
    final_blow_attacker_id: i64,
    victim_ship_type_id: u32,
    kill_time_unix: u64,
) -> String {
    let kill_time_ft = WallFileTime::from_unix_secs_saturating(kill_time_unix).as_ticks() as u128;
    let payload = format!(
        "{}{}{}{}",
        if victim_char_id > 0 {
            victim_char_id.to_string()
        } else {
            "None".to_string()
        },
        if final_blow_attacker_id > 0 {
            final_blow_attacker_id.to_string()
        } else {
            "None".to_string()
        },
        victim_ship_type_id,
        kill_time_ft
    );
    sha1_hex(payload.as_bytes())
}

fn sha1_hex(data: &[u8]) -> String {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0x00);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let mut a = h0;
        let mut b = h1;
        let mut c = h2;
        let mut d = h3;
        let mut e = h4;

        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

/// Actor-local equivalent of clearing persisted ship combat HP/damage attributes on destruction.
fn clear_ship_combat_damage_in_snap(snap: &mut WorldStateSnapshot, ship_id: i64) {
    if let Some(it) = snap.get_any_item_mut(ship_id) {
        let removed_h = it.dynamic_attributes.remove(&attr_ids::DAMAGE).is_some();
        let removed_a = it
            .dynamic_attributes
            .remove(&attr_ids::ARMOR_DAMAGE)
            .is_some();
        let removed_s = it
            .dynamic_attributes
            .remove(&attr_ids::SHIELD_CHARGE)
            .is_some();
        let removed_c = it.dynamic_attributes.remove(&18u16).is_some();
        if removed_h || removed_a || removed_s || removed_c {
            it.version += 1;
        }
    }
    snap.sp6_lifecycle.ship_combat_hp.remove(&ship_id);
    if ship_id > 0 {
        let remove_meta = if let Some(meta) = snap.sp6_lifecycle.ship_combat_hp.get_mut(&(-ship_id))
        {
            meta.shield_hp = 0.0;
            meta.armor_hp == 0.0 && meta.hull_hp == 0.0
        } else {
            false
        };
        if remove_meta {
            snap.sp6_lifecycle.ship_combat_hp.remove(&(-ship_id));
        }
    }
}

pub(crate) fn zarzakh_safe_zones(
    ballpark: &Ballpark,
    sde: Option<&SdeRegistry>,
    cfg: &eve_sde::ZarzakhDeathzoneConfig,
) -> Vec<(DVec3, f64)> {
    let mut zones = Vec::new();
    let default_r = cfg.default_safe_zone_radius_m;

    for b in ballpark.balls.values() {
        if let Some(&r) = cfg.immunity_ranges_m.get(&b.type_id) {
            zones.push((b.position, r));
        } else if sde
            .and_then(|s| s.space_components_by_type.get(&b.type_id))
            .is_some_and(|c| c.iter().any(|name| name == "deathzoneImmunityGenerator"))
        {
            zones.push((b.position, default_r));
        }
    }

    if let Some(sde) = sde {
        for sg in sde
            .stargates()
            .values()
            .filter(|g| g.from_solar_system_id == ZARZAKH_SYSTEM_ID)
        {
            zones.push((sg.position, default_r));
        }
        if let Some(st) = sde.stations.get(&FULCRUM_STATION_ID) {
            zones.push((st.position, default_r));
        }
    }

    for b in ballpark.balls.values() {
        let has_shipcaster_component = sde
            .and_then(|s| s.space_components_by_type.get(&b.type_id))
            .is_some_and(|c| c.iter().any(|name| name == "shipcasterLauncher"));
        let group_id = sde
            .and_then(|s| s.types.get(&b.type_id).map(|t| t.group_id))
            .or_else(|| ballpark.ball_slim_meta.get(&b.id).map(|m| m.group_id))
            .unwrap_or(0);
        if b.id == FULCRUM_STATION_ID
            || ZARZAKH_SHIPCASTER_TYPES.contains(&b.type_id)
            || has_shipcaster_component
            || ZARZAKH_SAFE_GROUPS.contains(&group_id)
        {
            zones.push((b.position, default_r));
        }
    }
    zones
}

fn is_zarzakh_hazard_eligible(ball: &Ball, ballpark: &Ballpark, sde: Option<&SdeRegistry>) -> bool {
    if let Some(sde) = sde {
        let Some(ty) = sde.types.get(&ball.type_id) else {
            return false;
        };
        if let Some(list) = sde.type_lists.get(&573) {
            return list.contains(ty);
        }
        return ty.category_id == cat_ids::SHIP
            || ty.category_id == cat_ids::DRONE
            || ty.group_id == GROUP_CARGO_CONTAINER;
    }
    ballpark.ball_slim_meta.get(&ball.id).is_some_and(|m| {
        m.category_id == cat_ids::SHIP
            || m.category_id == cat_ids::DRONE
            || m.group_id == GROUP_CARGO_CONTAINER
    })
}

#[inline]
fn is_ball_committed_warp(ball: &Ball) -> bool {
    matches!(
        ball.mode,
        MovementMode::Warp {
            phase: eve_destiny::WarpPhase::Accelerating
                | eve_destiny::WarpPhase::Cruising
                | eve_destiny::WarpPhase::Decelerating,
            ..
        }
    )
}

#[inline]
fn is_ball_hazard_invulnerable(ballpark: &Ballpark, ball_id: i64) -> bool {
    ballpark.combat_states.get(&ball_id).is_some_and(|cs| {
        cs.is_tethered
            || cs.gate_cloak_remaining_ticks > 0
            || cs.undock_invulnerable_remaining_ticks > 0
            || cs.warp_exit_invulnerable_remaining_ticks > 0
    })
}

pub(crate) fn step_zarzakh_gravity_hazard_with_notifications(
    ballpark: &mut Ballpark,
    sde: Option<&SdeRegistry>,
    db_opt: Option<&Arc<WorldRepository>>,
    sys_id: u32,
    pending_notifications_opt: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx_opt: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
) -> Vec<i64> {
    if sys_id != ZARZAKH_SYSTEM_ID {
        return Vec::new();
    }
    let cfg = sde
        .map(SdeRegistry::zarzakh_deathzone_config)
        .unwrap_or_default();
    let safe_zones = zarzakh_safe_zones(ballpark, sde, &cfg);
    let now_tick = ballpark.current_tick;
    let safety_secs = u64::from(cfg.damage_generator.safety_duration_secs);
    let warn_secs = u64::from(cfg.damage_generator.warning_duration_secs);
    let period_secs = u64::from(cfg.damage_generator.damage_tick_period_secs.max(1));
    let inc_frac = cfg.damage_generator.hull_damage_fraction_increase_per_tick;
    let peak_frac = cfg.damage_generator.peak_hull_damage_fraction_per_tick;

    let eligible_ids: Vec<i64> = ballpark
        .balls
        .values()
        .filter(|b| is_zarzakh_hazard_eligible(b, ballpark, sde))
        .map(|b| b.id)
        .collect();
    let eligible_set: HashSet<i64> = eligible_ids.iter().copied().collect();
    ballpark
        .zarzakh_tracking
        .retain(|bid, _| eligible_set.contains(bid));

    let mut pending_damage: Vec<(i64, f64)> = Vec::new();
    // (ball_id, ui_state: 0 = safe/clear, 1 = warning, 2 = danger, remaining_to_dmg_secs)
    let mut state_transitions: Vec<(i64, u8, u64)> = Vec::new();

    for &bid in &eligible_ids {
        let Some(ball_snap) = ballpark.balls.get(&bid).cloned() else {
            continue;
        };
        let in_safe_zone = safe_zones
            .iter()
            .any(|&(center, radius)| ball_snap.position.distance(center) <= radius);
        if in_safe_zone {
            if let Some(prev) = ballpark.zarzakh_tracking.remove(&bid) {
                if prev.ui_state != 0 {
                    state_transitions.push((bid, 0, 0));
                }
            }
            continue;
        }

        let in_committed_warp = is_ball_committed_warp(&ball_snap);
        if in_committed_warp || is_ball_hazard_invulnerable(ballpark, bid) {
            if let Some(entry) = ballpark.zarzakh_tracking.get_mut(&bid) {
                if now_tick < entry.last_seen_tick {
                    entry.next_damage_tick =
                        now_tick.saturating_add(safety_secs).saturating_add(period_secs);
                    entry.ticks_applied = 0;
                    if entry.ui_state != 0 {
                        entry.ui_state = 0;
                        state_transitions.push((bid, 0, 0));
                    }
                } else {
                    let paused_ticks = now_tick.saturating_sub(entry.last_seen_tick);
                    entry.next_damage_tick = entry.next_damage_tick.saturating_add(paused_ticks);
                    if in_committed_warp && entry.ui_state != 0 {
                        entry.ui_state = 0;
                        state_transitions.push((bid, 0, 0));
                    }
                }
                entry.last_seen_tick = now_tick;
            }
            continue;
        }

        let entry =
            ballpark
                .zarzakh_tracking
                .entry(bid)
                .or_insert(eve_destiny::ZarzakhExposureState {
                    next_damage_tick: now_tick
                        .saturating_add(safety_secs)
                        .saturating_add(period_secs),
                    ticks_applied: 0,
                    last_seen_tick: now_tick,
                    ui_state: 0,
                });
        if now_tick < entry.last_seen_tick {
            *entry = eve_destiny::ZarzakhExposureState {
                next_damage_tick: now_tick
                    .saturating_add(safety_secs)
                    .saturating_add(period_secs),
                ticks_applied: 0,
                last_seen_tick: now_tick,
                ui_state: 0,
            };
        }
        entry.last_seen_tick = now_tick;

        let Some(cs) = ballpark.combat_states.get(&bid) else {
            continue;
        };
        let max_hull = cs.max_structure_hp.max(cs.structure_hp);
        if max_hull <= 0.0 {
            continue;
        }

        let mut total_frac = 0.0;
        while entry.next_damage_tick <= now_tick {
            entry.ticks_applied = entry.ticks_applied.saturating_add(1);
            let tick_frac = (f64::from(entry.ticks_applied) * inc_frac).min(peak_frac);
            total_frac += tick_frac;
            entry.next_damage_tick = entry.next_damage_tick.saturating_add(period_secs);
        }
        let remaining_to_dmg = entry.next_damage_tick.saturating_sub(now_tick);
        let desired_ui_state = if entry.ticks_applied > 0 {
            2
        } else if warn_secs > 0 && remaining_to_dmg <= warn_secs.saturating_add(period_secs) {
            1
        } else {
            0
        };
        if desired_ui_state != entry.ui_state {
            entry.ui_state = desired_ui_state;
            state_transitions.push((bid, desired_ui_state, remaining_to_dmg));
        }
        if total_frac > 0.0 {
            pending_damage.push((bid, total_frac * max_hull));
        }
    }

    let mut destroyed = Vec::new();
    for (bid, raw_hull_dmg) in pending_damage {
        if let Some((_, is_destroyed, _)) =
            ballpark.apply_direct_structure_damage_to_ball(bid, raw_hull_dmg)
        {
            if is_destroyed {
                ballpark.zarzakh_tracking.remove(&bid);
                destroyed.push(bid);
            }
        }
    }

    if (pending_notifications_opt.is_some() || notify_tx_opt.is_some())
        && !state_transitions.is_empty()
    {
        let destroyed_set: HashSet<i64> = destroyed.iter().copied().collect();
        let now_ft = db_opt
            .map(|db| db.clock().now_blueos_filetime_ticks())
            .unwrap_or_else(|| {
                let secs = if ballpark.sim_unix_secs > 0 {
                    ballpark.sim_unix_secs
                } else {
                    eve_destiny::current_system_unix_secs()
                };
                WallFileTime::from_unix_secs_saturating(secs).as_ticks()
            });
        let ramp_ticks = (peak_frac / inc_frac.max(1e-6)).ceil() as i64;
        let max_ramp_ft_delta = ramp_ticks
            .saturating_mul(period_secs as i64)
            .saturating_mul(10_000_000);
        for (bid, ui_state, remaining_secs) in state_transitions {
            if ui_state != 0 && destroyed_set.contains(&bid) {
                continue;
            }
            let owner_info = db_opt
                .and_then(|db| {
                    db.with_snapshot(|snap| {
                        snap.characters
                            .character_by_active_ship(bid)
                            .filter(|c| {
                                c.solar_system_id == sys_id
                                    && c.station_id.is_none()
                                    && c.structure_id.is_none()
                            })
                            .map(|c| (c.character_id, Some(c.user_id)))
                    })
                })
                .or_else(|| {
                    ballpark
                        .ball_slim_meta
                        .get(&bid)
                        .and_then(|m| m.char_id)
                        .filter(|&cid| cid > 0)
                        .map(|cid| (cid, None))
                });
            let Some((cid, uid_opt)) = owner_info else {
                continue;
            };
            let tracking_data = match ui_state {
                0 => PyRep::None,
                1 | 2 => {
                    let danger_start_ft = if ui_state == 2 {
                        now_ft
                    } else {
                        now_ft.saturating_add((remaining_secs as i64).saturating_mul(10_000_000))
                    };
                    let danger_level = if ui_state == 2 { 1.0 } else { 0.5 };
                    PyRep::keyval([
                        ("damageStartTimestamp", PyRep::Integer(danger_start_ft)),
                        (
                            "damageMaxTimestamp",
                            PyRep::Integer(danger_start_ft.saturating_add(max_ramp_ft_delta)),
                        ),
                        ("dangerLevel", PyRep::Real(danger_level)),
                    ])
                }
                _ => PyRep::None,
            };
            emit_typed_target_to_char_capped(
                db_opt.and_then(|db| dispatch_scope_from_db(db)),
                db_opt.map_or(0, |db| db.next_notification_seq_id()),
                pending_notifications_opt,
                notify_tx_opt,
                cid,
                uid_opt,
                "charid",
                now_ft,
                256,
                OnDeathzoneStateUpdate {
                    solar_system_id: i64::from(sys_id),
                    ship_id: bid,
                    tracking_data,
                },
            );
        }
    }

    destroyed
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct AbyssalRoomNpcDestroyedDbOp {
    pub pocket_id: i64,
    pub room_idx: usize,
    pub now_sec: u64,
}

pub(crate) fn apply_abyssal_room_npc_destroyed_in_snap(
    snap: &mut WorldStateSnapshot,
    op: &AbyssalRoomNpcDestroyedDbOp,
) {
    for p in snap
        .abyssal_state
        .pockets
        .values_mut()
        .filter(|p| p.pocket_id == op.pocket_id)
    {
        if let Some(room) = p.rooms.get_mut(op.room_idx) {
            if !room.cleared {
                room.cleared = true;
                room.gate_unlocked_at_sec.get_or_insert(op.now_sec);
            }
        }
    }
}

impl PostUnlockSnapOp for AbyssalRoomNpcDestroyedDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        _sde_opt: Option<&SdeRegistry>,
        _post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        apply_abyssal_room_npc_destroyed_in_snap(snap, self);
    }
}

/// Proactively unlocks the Abyssal room conduit immediately when the final room NPC is destroyed on a ballpark tick,
/// queuing the `abyssal_state` mutation into `post_unlock` (`#1170`).
pub(crate) fn on_abyssal_room_npc_destroyed_in_ballpark_collecting(
    ballpark: &mut Ballpark,
    db: &Arc<WorldRepository>,
    solar_system_id: SolarSystemId,
    npc_ball_id: i64,
    post_unlock: &mut PostUnlockOps,
) -> bool {
    if !is_abyssal_system_id_range(solar_system_id) {
        return false;
    }
    let now_sec = db.clock().now_unix_secs();
    let unlocked = db.with_snapshot(|snap| {
        let st = &snap.abyssal_state;
        let mut target: Option<(i64, usize)> = None;
        for p in st
            .pockets
            .values()
            .filter(|p| !p.completed && !p.collapsed_destroyed)
        {
            for (r_idx, r) in p.rooms.iter().enumerate() {
                if !r.cleared && r.npc_ball_ids.contains(&npc_ball_id) {
                    let all_gone = r
                        .npc_ball_ids
                        .iter()
                        .all(|&bid| bid == npc_ball_id || !ballpark.balls.contains_key(&bid));
                    if all_gone {
                        target = Some((p.pocket_id, r_idx));
                        break;
                    }
                }
            }
            if target.is_some() {
                break;
            }
        }
        target
    });
    if let Some((pid, r_idx)) = unlocked {
        let gate_id = 1_895_000_000 + pid * 10 + (r_idx as i64 + 1);
        post_unlock.push_custom_snap_op(AbyssalRoomNpcDestroyedDbOp {
            pocket_id: pid,
            room_idx: r_idx,
            now_sec,
        });
        ballpark.set_ball_interactive(gate_id, true);
        ballpark.emit_client_controller_event(gate_id, None, "GateActivate", 1, None);
        return true;
    }
    false
}

/// Resolves a character's home station and solar system dynamically from persisted character/corp records and SDE.
pub fn resolve_character_home_station_and_system(
    snap: &WorldStateSnapshot,
    sde: &SdeRegistry,
    char_id: CharacterId,
) -> (i64, SolarSystemId, u32, u32) {
    let ch_opt = snap.characters.get(&char_id);
    let cand_station = ch_opt
        .map(|c| c.home_station_id)
        .filter(|&sid| sid > 0 && sde.stations.contains_key(&sid))
        .or_else(|| {
            ch_opt
                .and_then(|c| snap.corporations.get(&c.corporation_id))
                .and_then(|corp| corp.hq_station_id)
                .filter(|&sid| sid > 0 && sde.stations.contains_key(&sid))
        })
        .or_else(|| sde.stations.keys().copied().min())
        .unwrap_or(0);
    let home_sys_id = sde
        .stations
        .get(&cand_station)
        .map(|st| st.solar_system_id)
        .or_else(|| {
            ch_opt
                .map(|c| c.solar_system_id)
                .filter(|&sys| !sde_is_abyssal_system(sde, sys) && sde.solar_systems.contains_key(&sys))
        })
        .or_else(|| sde.solar_systems.keys().copied().min())
        .unwrap_or(0);
    let (const_id, reg_id) = sde
        .solar_systems
        .get(&home_sys_id)
        .map(|s| (s.constellation_id, s.region_id))
        .unwrap_or((0, 0));
    (cand_station, home_sys_id, const_id, reg_id)
}

pub(crate) fn is_spatial_hazard_cloud_type(tid: TypeId) -> bool {
    matches!(
        tid,
        TACHYON_CLOUD_TYPE_ID
            | PROVING_TACHYON_CLOUD_TYPE_ID
            | BIOLUMINESCENT_CLOUD_SMALL_TYPE_ID
            | BIOLUMINESCENT_CLOUD_TYPE_ID
            | BIOLUMINESCENT_CLOUD_LARGE_TYPE_ID
            | FILAMENT_CLOUD_SMALL_TYPE_ID
            | FILAMENT_CLOUD_TYPE_ID
            | FILAMENT_CLOUD_LARGE_TYPE_ID
    )
}

pub fn spatial_cloud_radius_m(
    sde_opt: Option<&SdeRegistry>,
    cloud_tid: TypeId,
    fallback_radius: f64,
) -> f64 {
    if let Some(r) = sde_opt
        .and_then(|s| s.types.get(&cloud_tid))
        .and_then(|t| t.default_attributes.get(&54).copied())
        .filter(|&r| r > 0.0)
    {
        return r;
    }
    match cloud_tid {
        BIOLUMINESCENT_CLOUD_SMALL_TYPE_ID | FILAMENT_CLOUD_SMALL_TYPE_ID => 5_000.0,
        TACHYON_CLOUD_TYPE_ID | BIOLUMINESCENT_CLOUD_TYPE_ID | FILAMENT_CLOUD_TYPE_ID => 15_000.0,
        PROVING_TACHYON_CLOUD_TYPE_ID
        | BIOLUMINESCENT_CLOUD_LARGE_TYPE_ID
        | FILAMENT_CLOUD_LARGE_TYPE_ID => 40_000.0,
        _ => fallback_radius.max(SPATIAL_CLOUD_RADIUS_M),
    }
}

pub(crate) fn cloud_modifiers_for_type(
    cloud_tid: Option<TypeId>,
) -> (f64, f64, f64, f64, f64, Option<&'static str>) {
    match cloud_tid {
        Some(TACHYON_CLOUD_TYPE_ID | PROVING_TACHYON_CLOUD_TYPE_ID) => {
            (4.0, 4.0, 0.5, 1.0, 1.0, Some("TachyonCloud"))
        }
        Some(
            BIOLUMINESCENT_CLOUD_SMALL_TYPE_ID
            | BIOLUMINESCENT_CLOUD_TYPE_ID
            | BIOLUMINESCENT_CLOUD_LARGE_TYPE_ID,
        ) => (1.0, 4.0, 1.0, 1.0, 1.0, Some("BioluminescentCloud")),
        Some(FILAMENT_CLOUD_SMALL_TYPE_ID) => (1.0, 1.0, 1.0, 0.5, 1.0, Some("FilamentCloud")),
        Some(FILAMENT_CLOUD_TYPE_ID) => (1.0, 1.0, 1.0, 0.6, 1.0, Some("FilamentCloud")),
        Some(FILAMENT_CLOUD_LARGE_TYPE_ID) => (1.0, 1.0, 1.0, 0.7, 1.0, Some("FilamentCloud")),
        _ => (1.0, 1.0, 1.0, 1.0, 1.0, None),
    }
}

pub fn suppressor_radius_m(
    sde_opt: Option<&SdeRegistry>,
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

pub fn suppressor_pulse_damage(
    sde_opt: Option<&SdeRegistry>,
    suppressor_tid: TypeId,
) -> DamageVector {
    if let Some(t) = sde_opt.and_then(|s| s.types.get(&suppressor_tid)) {
        let em = t.default_attributes.get(&114).copied().unwrap_or(0.0);
        let ex = t.default_attributes.get(&116).copied().unwrap_or(0.0);
        let ki = t.default_attributes.get(&117).copied().unwrap_or(0.0);
        let th = t.default_attributes.get(&118).copied().unwrap_or(0.0);
        if em + ex + ki + th > 0.0 {
            return DamageVector {
                em,
                thermal: th,
                kinetic: ki,
                explosive: ex,
            };
        }
    }
    DamageVector {
        em: 0.0,
        thermal: 0.0,
        kinetic: 0.0,
        explosive: 90.0,
    }
}

pub fn tracking_pylon_radius_and_mult(
    sde_opt: Option<&SdeRegistry>,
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

pub fn is_suppressor_target_type(t: &InvType) -> bool {
    let is_sentry = t.category_id == cat_ids::DRONE
        && (t.default_attributes.get(&37).is_some_and(|&v| v < 1.0)
            || t.type_id == SUPPRESSOR_EXEMPT_DRONE_TYPE);
    if is_sentry || (SUPPRESSOR_TESSERA_START..=SUPPRESSOR_TESSERA_END).contains(&t.type_id) {
        return false;
    }
    matches!(
        t.category_id,
        cat_ids::CHARGE | cat_ids::DRONE | cat_ids::FIGHTER
    ) || SUPPRESSOR_EXTRA_GROUPS.contains(&t.group_id)
}

pub fn is_tracking_pylon_beneficiary(t: &InvType) -> bool {
    if t.category_id == cat_ids::SHIP || t.group_id == GROUP_SENTRY_DRONE {
        return true;
    }
    t.category_id == cat_ids::ENTITY
        && !PYLON_EXCLUDED_GROUPS.contains(&t.group_id)
        && !PYLON_EXCLUDED_TYPES.contains(&t.type_id)
}

pub(crate) fn spawn_faction_corvette_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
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
    snap.insert_item_record(InventoryItemRecord {
        item_id: corvette_id,
        type_id: corvette_type_id,
        owner_id: cid,
        location_id,
        flag: InventoryFlag::Hangar,
        quantity: 1,
        singleton: true,
        version: 1,
        ..Default::default()
    });
    corvette_id
}

pub fn destroy_pod_and_respawn_faction_corvette_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    cid: CharacterId,
    death_sys: SolarSystemId,
    death_pos: [f64; 3],
    now_unix: u64,
) -> (i64, SolarSystemId, ItemId, ItemId, i64) {
    let mut imp_tids = snap.active_implants.remove(&cid).unwrap_or_default();
    let imp_items: Vec<(ItemId, TypeId)> = snap
        .items
        .items_in_location(cid)
        .filter(|i| i.flag == InventoryFlag::Implant)
        .map(|i| (i.item_id, i.type_id))
        .collect();
    for (iid, tid) in imp_items {
        snap.remove_system_cleanup_item(iid);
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
        destroyed_entries.push(KillmailItemEntry {
            type_id: imp_tid,
            flag: InventoryFlag::Implant as u16,
            qty_dropped: 0,
            qty_destroyed: 1,
            singleton: true,
        });
    }

    snap.next_entity_id += 1;
    let corpse_id = snap.next_entity_id;
    snap.insert_item_record(InventoryItemRecord {
        item_id: corpse_id,
        type_id: TYPE_CORPSE,
        owner_id: cid,
        location_id: death_sys as i64,
        flag: InventoryFlag::None,
        quantity: 1,
        singleton: true,
        version: 1,
        ..Default::default()
    });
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
    let dest_loc = if sde_opt.is_some() {
        TransitionLocation::Station {
            solar_system_id: None,
            station_id: home_station_id,
        }
    } else {
        TransitionLocation::Station {
            solar_system_id: Some(home_sys_id),
            station_id: home_station_id,
        }
    };
    let _ = apply_character_transition_opt_sde_in_snap(
        snap,
        sde_opt,
        cid,
        dest_loc,
        Some(corvette_id),
        false,
        false,
    );
    let (vic_corp, vic_all) = snap
        .characters
        .get(&cid)
        .map(|ch| (ch.corporation_id, ch.alliance_id))
        .unwrap_or((DEFAULT_FALLBACK_CORP_ID, None));

    snap.next_entity_id += 1;
    let pod_kid = snap.next_entity_id;
    let pod_total_isk = 1_000.0 + items_isk;
    snap.record_killmail(
        KillmailRecord {
            kill_id: pod_kid,
            victim_character_id: cid,
            attacker_character_id: 0,
            attacker_corp_id: ABYSSAL_DEATHZONE_ATTACKER_CORP_ID,
            solar_system_id: death_sys,
            ship_type_id: type_ids::CAPSULE,
            total_value_isk: pod_total_isk,
            ..Default::default()
        },
        now_unix,
    );
    let km_hash = compute_killmail_esi_hash(cid, 0, type_ids::CAPSULE, now_unix);
    snap.combat_crimewatch_state.detailed_killmails.insert(
        pod_kid,
        DetailedKillmail {
            kill_id: pod_kid,
            kill_time_unix: now_unix,
            solar_system_id: death_sys,
            victim_character_id: cid,
            victim_corporation_id: vic_corp,
            victim_alliance_id: vic_all,
            victim_ship_type_id: type_ids::CAPSULE,
            victim_damage_taken: 100.0,
            victim_position: death_pos,
            attackers: vec![KillmailAttackerEntry {
                character_id: 0,
                corporation_id: ABYSSAL_DEATHZONE_ATTACKER_CORP_ID,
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
    sde_opt: Option<&SdeRegistry>,
    op: &AbyssalPylonsDbOp,
) -> Vec<PostCommitBallparkOp> {
    let mut effects = Vec::new();
    match op {
        AbyssalPylonsDbOp::ProbeDestroyed { ball_id } => {
            snap.remove_system_cleanup_item(*ball_id);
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
                        .character_by_active_ship(*ball_id)
                        .map(|c| c.character_id)
                })
                .unwrap_or(*owner_hint);
            clear_ship_combat_damage_in_snap(snap, *ball_id);
            snap.remove_system_cleanup_item(*ball_id);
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
                    let mut drop_children = Vec::new();
                    for &c_id in &caches_to_purge {
                        drop_children.extend(snap.items.ids_in_location(c_id));
                        snap.remove_system_cleanup_item(c_id);
                        snap.item_positions.remove(&c_id);
                    }
                    for child_id in drop_children {
                        snap.remove_system_cleanup_item(child_id);
                    }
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
                    .and_then(|sde| sde.types.get(&TYPE_CORPSE))
                    .map(|t| {
                        (
                            t.group_id,
                            t.category_id,
                            (!t.name.is_empty()).then(|| t.name.clone()),
                        )
                    })
                    .unwrap_or((GROUP_BIOMASS, cat_ids::CELESTIAL, None));
                effects.push(PostCommitBallparkOp::AddBallWithCombatAndMeta {
                    ball: Ball {
                        id: corpse_id,
                        type_id: TYPE_CORPSE,
                        position: DVec3::from_array(*b_pos),
                        velocity: DVec3::ZERO,
                        max_velocity: 0.0,
                        inertia: 1.0,
                        mass: 80.0,
                        radius: 2.0,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    combat_state: None,
                    slim_meta: SlimItemMeta {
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
                        .character_by_active_ship(*ball_id)
                        .map(|c| c.character_id)
                })
                .unwrap_or(*owner_hint);
            let base_price = sde_opt
                .and_then(|sde| sde.types.get(b_type))
                .map(|t| t.base_price)
                .unwrap_or(250_000.0);
            let ship_children: Vec<i64> = snap.items.ids_in_location(*ball_id).collect();
            snap.remove_system_cleanup_item(*ball_id);
            snap.item_positions.remove(ball_id);
            snap.module_online_states.remove(ball_id);
            snap.sp6_lifecycle.ship_combat_hp.remove(ball_id);
            for child_id in ship_children {
                snap.remove_system_cleanup_item(child_id);
            }
            snap.next_entity_id += 1;
            let cap_id = snap.next_entity_id;
            snap.insert_item_record(InventoryItemRecord {
                item_id: cap_id,
                type_id: type_ids::CAPSULE,
                owner_id: cid,
                location_id: *solar_system_id as i64,
                flag: InventoryFlag::None,
                quantity: 1,
                singleton: true,
                version: 1,
                ..Default::default()
            });
            snap.item_positions.insert(cap_id, *b_pos);
            if cid > 0 {
                let _ = apply_character_transition_opt_sde_in_snap(
                    snap,
                    sde_opt,
                    cid,
                    TransitionLocation::KeepCurrent,
                    Some(cap_id),
                    false,
                    false,
                );
                if sde_opt.is_none() {
                    if let Some(ch) = snap.characters.get_mut(&cid) {
                        ch.system_epoch += 1;
                    }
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
                    KillmailRecord {
                        kill_id: kid,
                        victim_character_id: cid,
                        attacker_character_id: 0,
                        attacker_corp_id: ABYSSAL_DEATHZONE_ATTACKER_CORP_ID,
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
                .and_then(|sde| sde.types.get(&type_ids::CAPSULE))
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty());
            effects.push(PostCommitBallparkOp::AddBallWithCombatAndMeta {
                ball: Ball {
                    id: cap_id,
                    type_id: type_ids::CAPSULE,
                    position: DVec3::from_array(*b_pos),
                    velocity: DVec3::ZERO,
                    max_velocity: 200.0,
                    inertia: 0.2,
                    mass: 1_000.0,
                    radius: 15.0,
                    speed_fraction: 0.0,
                    mode: MovementMode::Stop,
                },
                combat_state: Some(CombatState {
                    shield_hp: 0.0,
                    max_shield_hp: 0.0,
                    armor_hp: 0.0,
                    max_armor_hp: 0.0,
                    structure_hp: 100.0,
                    max_structure_hp: 100.0,
                    ..Default::default()
                }),
                slim_meta: SlimItemMeta {
                    group_id: GROUP_CAPSULE,
                    category_id: cat_ids::SHIP,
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
        sde_opt: Option<&SdeRegistry>,
        post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        _post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        post_commit_bp_ops.extend(apply_abyssal_pylons_in_snap(snap, sde_opt, self));
    }
}

pub(crate) fn step_abyssal_hazards_and_pylons_in_ballpark_for_tick_collecting(
    ballpark: &mut Ballpark,
    sde_opt: Option<&SdeRegistry>,
    db_opt: Option<&Arc<WorldRepository>>,
    solar_system_id: SolarSystemId,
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
                Some(v) => {
                    map.insert(k, v);
                }
                None => {
                    map.remove(&k);
                }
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

fn is_non_base_abyssal_system(sys_id: SolarSystemId) -> bool {
    is_abyssal_system_id_range(sys_id) && sys_id > *ABYSSAL_SYSTEM_ID_RANGE.start()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_abyssal_hazards_and_pylons_in_ballpark_with_options(
    ballpark: &mut Ballpark,
    sde_opt: Option<&SdeRegistry>,
    db_opt: Option<&Arc<WorldRepository>>,
    solar_system_id: SolarSystemId,
    defer_ship_death_to_step_hook: bool,
    boundary_ticks_shadow: Option<(&mut HashMap<i64, (Option<u32>, u64)>, u64)>,
    active_clouds_shadow: Option<(&mut HashMap<i64, (Option<TypeId>, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) -> Vec<i64> {
    let mut suppressor_destroyed = Vec::new();
    if !is_non_base_abyssal_system(solar_system_id) || solar_system_id == VOID_SPACE_SYSTEM_ID {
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
            for p in &active_pockets {
                let z = (p.current_room.saturating_sub(1) as f64) * 50_000.0;
                let center = DVec3::from_array(p.grid_offset) + DVec3::new(0.0, 0.0, z);
                pocket_by_ship.insert(p.ship_id, p.pocket_id);
                room_center_by_ship.insert(p.ship_id, center);
                room_center_by_char.insert(p.character_id, center);
            }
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
            let pvp_store = load_pvp_store(snap);
            let mut arena_chars: HashSet<i64> = HashSet::new();
            for m in pvp_store.active_matches.values() {
                if m.arena_solar_system_id == solar_system_id {
                    for team in effective_match_teams(&pvp_store, m) {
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
                for it in snap.items.items_in_location(i64::from(solar_system_id)) {
                    if arena_chars.contains(&it.owner_id) {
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
                    if u32::try_from(it.location_id)
                        .ok()
                        .is_some_and(is_non_base_abyssal_system)
                        && it.location_id != i64::from(solar_system_id)
                    {
                        return true;
                    }
                }
                if snap
                    .characters
                    .character_by_active_ship(raw_id)
                    .is_some_and(|ch| {
                        ch.station_id.is_none()
                            && ch.structure_id.is_none()
                            && is_non_base_abyssal_system(ch.solar_system_id)
                            && ch.solar_system_id != solar_system_id
                    })
                {
                    return true;
                }
                if snap
                    .abyssal_state
                    .void_space_sessions
                    .values()
                    .any(|vs| vs.ship_id == raw_id)
                {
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
    overlay_tombstone_shadow(
        &mut boundary_ticks,
        boundary_ticks_shadow.as_ref().map(|(sh, _)| &**sh),
    );
    overlay_tombstone_shadow(
        &mut active_clouds,
        active_clouds_shadow.as_ref().map(|(sh, _)| &**sh),
    );
    let prev_boundary_ticks = boundary_ticks.clone();
    let prev_active_clouds = active_clouds.clone();

    let mut suppressors: Vec<(Option<i64>, DVec3, f64, DamageVector)> = Vec::new();
    let mut tracking_pylons: Vec<(Option<i64>, DVec3, f64, f64)> = Vec::new();
    for (&bid, b) in &ballpark.balls {
        if !ballpark
            .combat_states
            .get(&bid)
            .map(|cs| cs.structure_hp > 0.0)
            .unwrap_or(true)
        {
            continue;
        }
        let py_pocket = (bid >= 1_899_000_000).then_some((bid - 1_899_000_000) / 100);
        if matches!(
            b.type_id,
            AUTOMATA_SUPPRESSOR_SMALL_TYPE_ID
                | AUTOMATA_SUPPRESSOR_MEDIUM_TYPE_ID
                | AUTOMATA_SUPPRESSOR_LARGE_TYPE_ID
        ) {
            let s_range = suppressor_radius_m(sde_opt, b.type_id, b.radius);
            let s_dmg = suppressor_pulse_damage(sde_opt, b.type_id);
            suppressors.push((py_pocket, b.position, s_range, s_dmg));
        } else if matches!(
            b.type_id,
            MULTIBODY_TRACKING_PYLON_TYPE_ID | MULTIBODY_TRACKING_PYLON_MEDIUM_TYPE_ID
        ) {
            let (p_range, p_mult) = tracking_pylon_radius_and_mult(sde_opt, b.type_id, b.radius);
            tracking_pylons.push((py_pocket, b.position, p_range, p_mult));
        }
    }

    if !suppressors.is_empty() {
        let mut damages: Vec<(i64, DamageVector)> = Vec::new();
        for (&bid, b) in &ballpark.balls {
            if arena_ships.contains(&bid) {
                continue;
            }
            let b_pocket = pocket_by_ship
                .get(&bid)
                .copied()
                .or_else(|| (STATION_ID_MIN..ABYSSAL_SYNTH_BALL_END).contains(&bid).then_some(bid / 100));
            let sde_type = sde_opt.and_then(|sde| sde.types.get(&b.type_id));
            if sde_type.is_some_and(is_suppressor_target_type) {
                for &(spocket, spos, srange, sdmg) in &suppressors {
                    if (spocket.is_none() || b_pocket.is_none() || spocket == b_pocket)
                        && b.position.distance(spos) <= srange
                    {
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
                    on_abyssal_room_npc_destroyed_in_ballpark_collecting(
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
        .filter(|&id| {
            ballpark.combat_states.contains_key(&id)
                && !ballpark.is_static_ball(id)
                && !arena_ships.contains(&id)
        })
        .collect();

    for &sid in &ship_ids {
        let Some(b) = ballpark.balls.get(&sid) else {
            continue;
        };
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
            .or_else(|| (STATION_ID_MIN..ABYSSAL_SYNTH_BALL_END).contains(&sid).then_some(sid / 100));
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
                || (STATION_ID_MIN..ABYSSAL_SYNTH_BALL_END).contains(&bid)
            {
                return None;
            }
            let is_pod = b.type_id == type_ids::CAPSULE;
            let sde_t = sde_opt.and_then(|s| s.types.get(&b.type_id));
            let is_probe = sde_t.is_some_and(|t| t.group_id == group_ids::SCANNER_PROBE);
            let is_ship = !is_pod
                && sde_t
                    .map(|t| t.category_id == cat_ids::SHIP)
                    .unwrap_or_else(|| {
                        pocket_by_ship.contains_key(&bid)
                            || ballpark
                                .ball_slim_meta
                                .get(&bid)
                                .is_some_and(|m| m.char_id.is_some())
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
                (b_pos.x < PROVING_ARENA_MIN_X_M - 1_000_000.0).then_some(DVec3::ZERO)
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
            if let Some((_, true, _)) =
                ballpark.apply_direct_structure_damage_to_ball(bid, raw_hull_dmg)
            {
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
                deferred_boundary_destructions
                    .push(AbyssalPylonsDbOp::ProbeDestroyed { ball_id: bid });
            }
            continue;
        }
        if !suppressor_destroyed.contains(&bid) {
            suppressor_destroyed.push(bid);
        }
        let will_run_step_hook = defer_ship_death_to_step_hook
            && db_opt.is_some_and(|db| {
                db.with_snapshot(|s| {
                    s.items.contains_key(&bid)
                        && s.characters.character_by_active_ship(bid).is_some()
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
            deferred_boundary_destructions.push(
                AbyssalPylonsDbOp::ShipBoundaryDestroyedNonDeferred {
                    solar_system_id,
                    ball_id: bid,
                    b_type,
                    b_pos: [b_pos.x, b_pos.y, b_pos.z],
                    owner_hint,
                    t_count,
                    now_unix: now_u,
                },
            );
        } else {
            let cap_id = bid.saturating_add(900_000_000);
            if let Some(&center) = room_center_by_ship.get(&bid) {
                room_center_by_ship.insert(cap_id, center);
            }
            boundary_ticks.insert(cap_id, t_count);
            let cap_cs = CombatState {
                shield_hp: 0.0,
                max_shield_hp: 0.0,
                armor_hp: 0.0,
                max_armor_hp: 0.0,
                structure_hp: 100.0,
                max_structure_hp: 100.0,
                ..Default::default()
            };
            ballpark.add_ball(Ball {
                id: cap_id,
                type_id: type_ids::CAPSULE,
                position: b_pos,
                velocity: DVec3::ZERO,
                max_velocity: 200.0,
                inertia: 0.2,
                mass: 1_000.0,
                radius: 15.0,
                speed_fraction: 0.0,
                mode: MovementMode::Stop,
            });
            ballpark.combat_states.insert(cap_id, cap_cs);
            let cap_name = sde_opt
                .and_then(|s| s.types.get(&type_ids::CAPSULE))
                .map(|t| t.name.clone())
                .filter(|n| !n.is_empty());
            ballpark.set_ball_slim_meta(
                cap_id,
                SlimItemMeta {
                    group_id: GROUP_CAPSULE,
                    category_id: cat_ids::SHIP,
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
            .or_else(|| (STATION_ID_MIN..ABYSSAL_SYNTH_BALL_END).contains(&sid).then_some(sid / 100));
        let current_cloud = clouds
            .iter()
            .find(|(cpocket, _, cpos, cradius)| {
                (cpocket.is_none() || s_pocket.is_none() || *cpocket == s_pocket)
                    && pos.distance(*cpos) < *cradius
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

pub(crate) fn parse_ymd_utc_seconds(ymd: &str, end_of_day: bool) -> Option<i64> {
    let mut parts = ymd.split('-');
    let y: i64 = parts.next()?.parse().ok()?;
    let m: i64 = parts.next()?.parse().ok()?;
    let d: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let y_adj = if m <= 2 { y - 1 } else { y };
    let era = (if y_adj >= 0 { y_adj } else { y_adj - 399 }) / 400;
    let yoe = y_adj - era * 400;
    let m_adj = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * m_adj + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + if end_of_day { 86_399 } else { 0 })
}

pub(crate) const PVP_EVENT_DATES_RES: &str = "res:/staticdata/pvpfilamenteventdates.fsdbinary";
pub(crate) const PVP_MATCH_TYPES_RES: &str = "res:/staticdata/pvpfilamentmatchtypes.fsdbinary";

struct CachedSdePvpEvents(Vec<PvpEventSchedule>);

fn build_sde_pvp_events(sde: &SdeRegistry) -> Option<(Vec<PvpEventSchedule>, bool)> {
    let dates = sde.load_cfsd_table(PVP_EVENT_DATES_RES).ok()?;
    let match_types_res = sde.load_cfsd_nested(PVP_MATCH_TYPES_RES);
    let match_types_loaded = match_types_res.is_ok();
    let match_types = match_types_res.unwrap_or_default();
    let mut out = Vec::new();
    for (event_id, rec) in dates {
        if rec.int("QA").unwrap_or(0) != 0 || rec.str("region").unwrap_or("ccp") != "ccp" {
            continue;
        }
        let Some(start_str) = rec.str("startDate") else {
            continue;
        };
        let Some(end_str) = rec.str("endDate") else {
            continue;
        };
        let Some(start_unix) = parse_ymd_utc_seconds(start_str, false) else {
            continue;
        };
        let Some(end_unix) = parse_ymd_utc_seconds(end_str, true) else {
            continue;
        };
        let match_type_id = rec.int("matchTypeID").unwrap_or(0);
        let filament_type_id = match_types
            .get(&match_type_id.to_string())
            .and_then(|v| v.get("filamentTypeID"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let type_ids = if filament_type_id > 0 {
            vec![filament_type_id]
        } else {
            Vec::new()
        };
        let (event_name, description) = u32::try_from(filament_type_id)
            .ok()
            .and_then(|tid| sde.types.get(&tid))
            .map(|t| (t.name.clone(), t.description.clone()))
            .unwrap_or_else(|| (format!("Proving Grounds #{event_id}"), String::new()));
        out.push(PvpEventSchedule {
            event_id,
            schedule_id: event_id,
            event_name,
            description,
            match_type_id,
            start_unix,
            end_unix,
            type_ids,
        });
    }
    out.sort_by_key(|e| e.event_id);
    Some((out, match_types_loaded))
}

pub(crate) fn with_sde_pvp_events_slice<R>(
    sde: &SdeRegistry,
    f: impl FnOnce(&[PvpEventSchedule]) -> R,
) -> R {
    if !sde.resources.contains_key(PVP_EVENT_DATES_RES) {
        return f(&[]);
    }
    let mut uncached: Option<Vec<PvpEventSchedule>> = None;
    if let Some(cached) = sde.try_get_or_init_derived::<CachedSdePvpEvents>(|| {
        let (out, match_types_loaded) = build_sde_pvp_events(sde)?;
        if !out.is_empty() && match_types_loaded {
            Some(CachedSdePvpEvents(out))
        } else {
            uncached = Some(out);
            None
        }
    }) {
        return f(&cached.0);
    }
    f(uncached.as_deref().unwrap_or(&[]))
}

pub(crate) fn load_sde_pvp_events(sde: &SdeRegistry) -> Vec<PvpEventSchedule> {
    with_sde_pvp_events_slice(sde, |events| events.to_vec())
}

pub fn ensure_events_from_sde(sde: &SdeRegistry, store: &mut PvpFilamentStore) {
    if !store.seeded_default_events && store.events.is_empty() {
        store.seeded_default_events = true;
        store.events = load_sde_pvp_events(sde);
    }
}

pub fn lookup_sde_event_ids(sde: &SdeRegistry, event_id: i64) -> Option<(i64, i64)> {
    with_sde_pvp_events_slice(sde, |events| {
        events
            .iter()
            .find(|e| e.event_id == event_id)
            .map(|e| (e.match_type_id, e.schedule_id))
    })
}

#[derive(Debug, Clone)]
pub struct PvpFilamentMatchSpec {
    pub fleet_size: usize,
    pub number_of_fleets: usize,
    pub ship_restrictions_list_id: Option<u32>,
    pub max_meta_level: u32,
    pub banned_modules_list_id: Option<u32>,
    pub limited_modules_list_id: Option<u32>,
    pub number_of_limited_modules: usize,
    pub rewards: Vec<(u32, u32)>,
}

struct CachedSdePvpMatchSpecs(Arc<HashMap<u32, PvpFilamentMatchSpec>>);

pub(crate) fn load_sde_pvp_match_specs(
    sde: &SdeRegistry,
) -> Option<Arc<HashMap<u32, PvpFilamentMatchSpec>>> {
    if !sde.resources.contains_key(PVP_MATCH_TYPES_RES) {
        return None;
    }
    sde.try_get_or_init_derived::<CachedSdePvpMatchSpecs>(|| {
        let match_types = sde.load_cfsd_nested(PVP_MATCH_TYPES_RES).ok()?;
        let mut map = HashMap::new();
        for (_mt_id, val) in match_types {
            let fid = val.get("filamentTypeID").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            if fid == 0 {
                continue;
            }
            let fleet_size = val
                .get("fleetSize")
                .and_then(|v| v.as_u64())
                .unwrap_or(1)
                .max(1) as usize;
            let number_of_fleets = val
                .get("numberOfFleets")
                .and_then(|v| v.as_u64())
                .unwrap_or(2)
                .max(2) as usize;
            let ship_restrictions_list_id = val
                .get("shipRestrictions")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .filter(|&v| v > 0);
            let raw_meta = val
                .get("moduleAndImplantMetaLevelRestrictions")
                .and_then(|v| v.as_u64())
                .unwrap_or(5) as u32;
            let max_meta_level = if raw_meta == 0 { 5 } else { raw_meta };
            let banned_modules_list_id = val
                .get("bannedModulesTypeListID")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .filter(|&v| v > 0);
            let limited_modules_list_id = val
                .get("limitedAmountOfModulesTypeListID")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
                .filter(|&v| v > 0);
            let number_of_limited_modules = val
                .get("numberOfLimitedModules")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as usize;
            let mut rewards = Vec::new();
            if let Some(arr) = val.get("rewards").and_then(|v| v.as_array()) {
                for entry in arr {
                    let tid = entry.get("typeID").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    let amt = entry.get("amount").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
                    if tid > 0 && amt > 0 {
                        rewards.push((tid, amt));
                    }
                }
            }
            map.insert(
                fid,
                PvpFilamentMatchSpec {
                    fleet_size,
                    number_of_fleets,
                    ship_restrictions_list_id,
                    max_meta_level,
                    banned_modules_list_id,
                    limited_modules_list_id,
                    number_of_limited_modules,
                    rewards,
                },
            );
        }
        (!map.is_empty()).then(|| CachedSdePvpMatchSpecs(Arc::new(map)))
    })
    .map(|cached| Arc::clone(&cached.0))
}

pub fn get_pvp_filament_match_spec(
    sde: &SdeRegistry,
    filament_type_id: u32,
) -> PvpFilamentMatchSpec {
    if let Some(specs) = load_sde_pvp_match_specs(sde) {
        if let Some(spec) = specs.get(&filament_type_id) {
            return spec.clone();
        }
    }
    let name = sde
        .types
        .get(&filament_type_id)
        .map(|t| t.name.as_str())
        .unwrap_or("");
    let (fleet_size, number_of_fleets) = if name.contains("3v3") {
        (3, 2)
    } else if name.contains("2v2") {
        (2, 2)
    } else if name.contains("FFA") || name.contains("1v1v1v1") {
        (1, 4)
    } else {
        (1, 2)
    };
    PvpFilamentMatchSpec {
        fleet_size,
        number_of_fleets,
        ship_restrictions_list_id: None,
        max_meta_level: 5,
        banned_modules_list_id: None,
        limited_modules_list_id: None,
        number_of_limited_modules: 0,
        rewards: Vec::new(),
    }
}

pub fn load_pvp_store(snap: &WorldStateSnapshot) -> PvpFilamentStore {
    snap.pvp_filament_state.as_inner().clone()
}

pub fn save_pvp_store(snap: &mut WorldStateSnapshot, store: &PvpFilamentStore) {
    snap.pvp_filament_state = store.clone().into();
}

pub(crate) fn get_stats_source(
    store: &PvpFilamentStore,
    event_id: i64,
) -> &HashMap<i64, (i64, i64, i64, i64, f64)> {
    if event_id > 0 {
        if let Some(es) = store.event_stats.get(&event_id) {
            if !es.is_empty() {
                return es;
            }
        }
    }
    &store.stats
}

pub fn build_leaderboard_rows(store: &PvpFilamentStore) -> Vec<PyRep> {
    build_leaderboard_rows_for_event(store, 0)
}

pub fn build_leaderboard_rows_for_event(store: &PvpFilamentStore, event_id: i64) -> Vec<PyRep> {
    let stats_map = get_stats_source(store, event_id);
    let mut rows: Vec<(i64, (i64, i64, i64, i64, f64))> = stats_map
        .iter()
        .filter_map(|(&cid, &st)| (st.0 > 0 || st.1 > 0 || st.2 > 0 || st.3 > 0).then_some((cid, st)))
        .collect();
    rows.sort_by(|(cid_a, a), (cid_b, b)| {
        b.2.cmp(&a.2)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.total_cmp(&a.4))
            .then_with(|| cid_a.cmp(cid_b))
    });
    rows.into_iter()
        .take(100)
        .enumerate()
        .map(|(idx, (cid, (wins, losses, score, _k, _d)))| {
            PyRep::keyval([
                ("characterID", PyRep::Integer(cid)),
                ("rank", PyRep::Integer((idx + 1) as i64)),
                ("score", PyRep::Integer(score)),
                ("wins", PyRep::Integer(wins)),
                ("losses", PyRep::Integer(losses)),
            ])
        })
        .collect()
}

pub fn build_leaderboard_rows_dict_for_event(store: &PvpFilamentStore, event_id: i64) -> Vec<PyRep> {
    let stats_map = get_stats_source(store, event_id);
    let mut rows: Vec<(i64, (i64, i64, i64, i64, f64))> = stats_map
        .iter()
        .filter_map(|(&cid, &st)| (st.0 > 0 || st.1 > 0 || st.2 > 0 || st.3 > 0).then_some((cid, st)))
        .collect();
    rows.sort_by(|(cid_a, a), (cid_b, b)| {
        b.2.cmp(&a.2)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.total_cmp(&a.4))
            .then_with(|| cid_a.cmp(cid_b))
    });
    rows.into_iter()
        .take(100)
        .enumerate()
        .map(|(idx, (cid, (wins, losses, score, _k, _d)))| {
            PyRep::Dict(vec![
                (PyRep::String("character_id".into()), PyRep::Integer(cid)),
                (PyRep::String("rank".into()), PyRep::Integer((idx + 1) as i64)),
                (PyRep::String("score".into()), PyRep::Integer(score)),
                (PyRep::String("wins".into()), PyRep::Integer(wins)),
                (PyRep::String("losses".into()), PyRep::Integer(losses)),
                (PyRep::String("draws".into()), PyRep::Integer(0)),
            ])
        })
        .collect()
}

pub fn build_character_statistics_dict_for_event(
    store: &PvpFilamentStore,
    event_id: i64,
    char_id: i64,
) -> PyRep {
    let stats_map = get_stats_source(store, event_id);
    let (w, l, s, k, d) = stats_map.get(&char_id).copied().unwrap_or((0, 0, 0, 0, 0.0));
    let mut rows: Vec<(i64, (i64, i64, i64, i64, f64))> = stats_map
        .iter()
        .filter_map(|(&cid, &st)| (st.0 > 0 || st.1 > 0 || st.2 > 0 || st.3 > 0).then_some((cid, st)))
        .collect();
    rows.sort_by(|(cid_a, a), (cid_b, b)| {
        b.2.cmp(&a.2)
            .then_with(|| b.0.cmp(&a.0))
            .then_with(|| b.3.cmp(&a.3))
            .then_with(|| b.4.total_cmp(&a.4))
            .then_with(|| cid_a.cmp(cid_b))
    });
    let rank = rows
        .iter()
        .position(|(cid, _)| *cid == char_id)
        .map(|idx| (idx + 1) as i64)
        .unwrap_or(0);
    PyRep::Dict(vec![
        (PyRep::String("character_id".into()), PyRep::Integer(char_id)),
        (PyRep::String("rank".into()), PyRep::Integer(rank)),
        (PyRep::String("score".into()), PyRep::Integer(s)),
        (PyRep::String("wins".into()), PyRep::Integer(w)),
        (PyRep::String("losses".into()), PyRep::Integer(l)),
        (PyRep::String("draws".into()), PyRep::Integer(0)),
        (PyRep::String("kills".into()), PyRep::Integer(k)),
        (PyRep::String("damageDealt".into()), PyRep::Real(d)),
    ])
}

pub fn credit_proving_grounds_match_rewards_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    filament_type_id: u32,
    winning_pilots: &[i64],
) {
    if winning_pilots.is_empty() {
        return;
    }
    let mut rewards = sde_opt
        .filter(|_| filament_type_id > 0)
        .map(|sde| get_pvp_filament_match_spec(sde, filament_type_id).rewards)
        .unwrap_or_default();
    if rewards.is_empty() {
        rewards.push((TYPE_SOLO_PROVING_REWARD_FALLBACK, 1_000_000));
    }
    for &cid in winning_pilots {
        let home_station_id = if let Some(sde) = sde_opt {
            resolve_character_home_station_and_system(snap, sde, cid).0
        } else {
            snap.characters
                .get(&cid)
                .map(|c| c.home_station_id)
                .filter(|&h| h > 0)
                .unwrap_or(60_000_004)
        };
        for &(reward_type_id, amount) in &rewards {
            if amount == 0 {
                continue;
            }
            if reward_type_id == TYPE_SOLO_PROVING_REWARD_FALLBACK {
                let isk = IskCents::from_isk(i64::from(amount));
                if let Some(ch) = snap.characters.get_mut(&cid) {
                    ch.balance = IskCents(ch.balance.0.saturating_add(isk.0));
                    let bal = ch.balance;
                    snap.append_journal(
                        cid,
                        "ProvingGroundsReward",
                        isk,
                        bal,
                        "Abyssal Proving Grounds match victory reward",
                    );
                }
            } else {
                snap.next_entity_id += 1;
                let iid = snap.next_entity_id;
                snap.insert_item_record(InventoryItemRecord {
                    item_id: iid,
                    type_id: reward_type_id,
                    owner_id: cid,
                    location_id: home_station_id,
                    flag: InventoryFlag::Hangar,
                    quantity: i32::try_from(amount).unwrap_or(i32::MAX),
                    singleton: false,
                    version: 1,
                    ..Default::default()
                });
            }
        }
    }
}

pub fn effective_match_teams(store: &PvpFilamentStore, m: &PvpArenaMatchInstance) -> Vec<Vec<i64>> {
    if let Some(teams) = store.match_teams.get(&m.match_id) {
        if !teams.is_empty() {
            return teams.clone();
        }
    }
    vec![m.team_a.clone(), m.team_b.clone()]
}

pub fn match_contains_char(store: &PvpFilamentStore, m: &PvpArenaMatchInstance, cid: i64) -> bool {
    effective_match_teams(store, m)
        .iter()
        .any(|t| t.contains(&cid))
}

pub fn are_opposing_in_match(
    store: &PvpFilamentStore,
    m: &PvpArenaMatchInstance,
    char_a: i64,
    char_b: i64,
) -> bool {
    let teams = effective_match_teams(store, m);
    let ta = teams.iter().position(|t| t.contains(&char_a));
    let tb = teams.iter().position(|t| t.contains(&char_b));
    matches!((ta, tb), (Some(ia), Some(ib)) if ia != ib)
}

pub(crate) fn enqueue_pvp_char_notification<N: TypedNotification>(
    db: &WorldRepository,
    pending_opt: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx_opt: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    cid: i64,
    notif: N,
) {
    if pending_opt.is_none() {
        return;
    }
    let Some(uid) = db.with_snapshot(|s| s.characters.get(&cid).map(|c| c.user_id)) else {
        return;
    };
    if !db
        .get_online_session(uid)
        .is_some_and(|os| os.character_id == Some(cid))
    {
        return;
    }
    let created_filetime = WallFileTime::from_unix_secs_saturating(db.clock().now_unix_secs()).as_ticks();
    emit_typed_target_to_char_with_id_type(
        dispatch_scope_from_db(db),
        db.next_notification_seq_id(),
        pending_opt,
        notify_tx_opt,
        cid,
        Some(uid),
        N::DEFAULT_ID_TYPE,
        created_filetime,
        notif,
    );
}

pub fn notify_pvp_stats_for_pilots_in_db(
    db: &WorldRepository,
    sde_opt: Option<&SdeRegistry>,
    pending_opt: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx_opt: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    event_id: i64,
    pilots: &[i64],
) {
    if pilots.is_empty() || pending_opt.is_none() {
        return;
    }
    let (match_type_id, schedule_id, pilot_stats, leaderboard) = db.with_snapshot(|snap| {
        let store = load_pvp_store(snap);
        let (mt_id, sched_id) = store
            .events
            .iter()
            .find(|e| e.event_id == event_id)
            .map(|e| (e.match_type_id, e.schedule_id))
            .or_else(|| sde_opt.and_then(|sde| lookup_sde_event_ids(sde, event_id)))
            .unwrap_or((event_id, event_id));
        let pstats: Vec<(i64, PyRep)> = pilots
            .iter()
            .map(|&cid| {
                (
                    cid,
                    build_character_statistics_dict_for_event(&store, event_id, cid),
                )
            })
            .collect();
        let lb = build_leaderboard_rows_dict_for_event(&store, event_id);
        (mt_id, sched_id, pstats, lb)
    });
    let lb_notif = PyRep::Dict(vec![
        (PyRep::String("eventID".into()), PyRep::Integer(event_id)),
        (PyRep::String("event_id".into()), PyRep::Integer(event_id)),
        (
            PyRep::String("matchTypeID".into()),
            PyRep::Integer(match_type_id),
        ),
        (
            PyRep::String("scheduleID".into()),
            PyRep::Integer(schedule_id),
        ),
        (PyRep::String("entries".into()), PyRep::List(leaderboard)),
    ]);
    for (cid, stats_rep) in pilot_stats {
        let stat_notif = PyRep::Dict(vec![
            (PyRep::String("eventID".into()), PyRep::Integer(event_id)),
            (PyRep::String("event_id".into()), PyRep::Integer(event_id)),
            (
                PyRep::String("matchTypeID".into()),
                PyRep::Integer(match_type_id),
            ),
            (
                PyRep::String("scheduleID".into()),
                PyRep::Integer(schedule_id),
            ),
            (PyRep::String("statistics".into()), stats_rep),
        ]);
        enqueue_pvp_char_notification(
            db,
            pending_opt,
            notify_tx_opt,
            cid,
            OnPVPFilamentsCharacterStatistics { info: stat_notif },
        );
        enqueue_pvp_char_notification(
            db,
            pending_opt,
            notify_tx_opt,
            cid,
            OnPVPFilamentsLeaderboard {
                info: lb_notif.clone(),
            },
        );
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ProvingArenaElimination {
    pub match_id: i64,
    pub char_id: i64,
    pub ship_id: i64,
    pub ship_type_id: u32,
    pub pos: [f64; 3],
    pub will_run_step_hook: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ProvingArenaPostCommit {
    pub respawned_pilots: Vec<(i64, i64, i64, u32, i64)>,
    pub ejected_pods: Vec<(i64, i64, i64)>,
    pub concluded_matches: Vec<(i64, Vec<i64>)>,
    pub pending_notifications_opt:
        Option<Arc<RankedRwLock<HashMap<i64, Vec<PendingMachoNotification>>, RANK_LEAF>>>,
    pub notify_tx_opt: Option<tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
}

#[derive(Debug, Clone)]
pub(crate) struct ProvingArenaTickDbOp {
    pub hazard_tick_upserts: Vec<(i64, u32)>,
    pub hazard_tick_removes: Vec<i64>,
    pub eliminated: Vec<ProvingArenaElimination>,
    pub now_unix: u64,
    pub pending_notifications_opt:
        Option<Arc<RankedRwLock<HashMap<i64, Vec<PendingMachoNotification>>, RANK_LEAF>>>,
    pub notify_tx_opt: Option<tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    pub standalone_post_commit: Option<Arc<Mutex<Option<ProvingArenaPostCommit>>>>,
}

pub(crate) fn apply_proving_arena_tick_in_snap(
    snap: &mut WorldStateSnapshot,
    sde_opt: Option<&SdeRegistry>,
    op: &ProvingArenaTickDbOp,
) -> (Vec<PostCommitBallparkOp>, Option<ProvingArenaPostCommit>) {
    let mut store = load_pvp_store(snap);
    if store.active_matches.is_empty() {
        return (Vec::new(), None);
    }

    let mut store_dirty = false;
    for &sid in &op.hazard_tick_removes {
        if store.hazard_ticks.remove(&sid).is_some() {
            store_dirty = true;
        }
    }
    for &(sid, next_tick) in &op.hazard_tick_upserts {
        if store.hazard_ticks.get(&sid).copied() != Some(next_tick) {
            store.hazard_ticks.insert(sid, next_tick);
            store_dirty = true;
        }
    }

    let mut respawned_pilots: Vec<(i64, i64, i64, u32, i64)> = Vec::new();
    let mut ejected_pods: Vec<(i64, i64, i64)> = Vec::new();
    let mut concluded_matches: Vec<(i64, Vec<i64>)> = Vec::new();
    let mut pending_rewards: Vec<(u32, Vec<i64>)> = Vec::new();
    let mut ballpark_effects: Vec<PostCommitBallparkOp> = Vec::new();

    let mut touched_matches: Vec<i64> = Vec::new();
    for elim in &op.eliminated {
        let mid = elim.match_id;
        let cid = elim.char_id;
        let ship_id = elim.ship_id;
        let ship_type_id = elim.ship_type_id;
        let pos = DVec3::from_array(elim.pos);

        if store.hazard_ticks.remove(&ship_id).is_some() {
            store_dirty = true;
        }

        if !elim.will_run_step_hook {
            let base_price = sde_opt
                .and_then(|sde| sde.types.get(&ship_type_id))
                .map(|t| t.base_price)
                .unwrap_or(250_000.0);
            clear_ship_combat_damage_in_snap(snap, ship_id);
            let ship_children: Vec<i64> = snap.items.ids_in_location(ship_id).collect();
            snap.remove_system_cleanup_item(ship_id);
            snap.item_positions.remove(&ship_id);
            snap.module_online_states.remove(&ship_id);
            for child_id in ship_children {
                snap.remove_system_cleanup_item(child_id);
            }
            if ship_type_id != type_ids::CAPSULE {
                snap.next_entity_id += 1;
                let kid = snap.next_entity_id;
                snap.record_killmail(
                    KillmailRecord {
                        kill_id: kid,
                        victim_character_id: cid,
                        attacker_character_id: 0,
                        attacker_corp_id: ABYSSAL_DEATHZONE_ATTACKER_CORP_ID,
                        solar_system_id: ABYSSAL_SPACE_SYSTEM_ID,
                        ship_type_id,
                        total_value_isk: base_price,
                        ..Default::default()
                    },
                    op.now_unix,
                );
                snap.next_entity_id += 1;
                let cap_id = snap.next_entity_id;
                snap.insert_item_record(InventoryItemRecord {
                    item_id: cap_id,
                    type_id: type_ids::CAPSULE,
                    owner_id: cid,
                    location_id: i64::from(ABYSSAL_SPACE_SYSTEM_ID),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                });
                snap.item_positions.insert(cap_id, [pos.x, pos.y, pos.z]);
                let _ = apply_character_transition_opt_sde_in_snap(
                    snap,
                    sde_opt,
                    cid,
                    TransitionLocation::KeepCurrent,
                    Some(cap_id),
                    false,
                    false,
                );
                let (mass, radius, inertia, max_vel, shield, armor, hull, sig) = sde_opt
                    .and_then(|sde| sde.types.get(&type_ids::CAPSULE))
                    .map(|t| {
                        let a = &t.default_attributes;
                        (
                            t.mass.max(12_000.0),
                            t.radius.max(18.0),
                            a.get(&attr_ids::AGILITY).copied().unwrap_or(0.5),
                            a.get(&attr_ids::MAX_VELOCITY).copied().unwrap_or(250.0),
                            a.get(&attr_ids::SHIELD_CAPACITY).copied().unwrap_or(250.0),
                            a.get(&attr_ids::ARMOR_HP).copied().unwrap_or(250.0),
                            a.get(&attr_ids::HP_STRUCT).copied().unwrap_or(250.0),
                            a.get(&attr_ids::SIGNATURE_RADIUS).copied().unwrap_or(25.0),
                        )
                    })
                    .unwrap_or((12_000.0, 18.0, 0.5, 250.0, 250.0, 250.0, 250.0, 25.0));
                let cap_name = sde_opt
                    .and_then(|sde| sde.types.get(&type_ids::CAPSULE))
                    .map(|t| t.name.clone())
                    .filter(|n| !n.is_empty());
                ballpark_effects.push(PostCommitBallparkOp::AddBallWithCombatAndMeta {
                    ball: Ball {
                        id: cap_id,
                        type_id: type_ids::CAPSULE,
                        position: pos,
                        velocity: DVec3::ZERO,
                        max_velocity: max_vel,
                        inertia,
                        mass,
                        radius,
                        speed_fraction: 0.0,
                        mode: MovementMode::Stop,
                    },
                    combat_state: Some(CombatState {
                        shield_hp: shield,
                        max_shield_hp: shield,
                        armor_hp: armor,
                        max_armor_hp: armor,
                        structure_hp: hull,
                        max_structure_hp: hull,
                        signature_radius: sig,
                        base_signature_radius: Some(sig),
                        ..CombatState::default()
                    }),
                    slim_meta: SlimItemMeta {
                        group_id: GROUP_CAPSULE,
                        category_id: cat_ids::SHIP,
                        owner_id: cid,
                        char_id: Some(cid),
                        name: cap_name,
                        ..Default::default()
                    },
                });
                ejected_pods.push((cid, ship_id, cap_id));
            } else {
                let (home_station_id, home_sys_id, corvette_id, _, _) =
                    destroy_pod_and_respawn_faction_corvette_in_snap(
                        snap,
                        sde_opt,
                        cid,
                        ABYSSAL_SPACE_SYSTEM_ID,
                        [pos.x, pos.y, pos.z],
                        op.now_unix,
                    );
                respawned_pilots.push((cid, ship_id, home_station_id, home_sys_id, corvette_id));
            }
        }
        if store.match_eliminated.entry(mid).or_default().insert(cid) {
            store_dirty = true;
        }
        if store.queue.remove(&cid).is_some() {
            store_dirty = true;
        }
        if !touched_matches.contains(&mid) {
            touched_matches.push(mid);
        }
    }

    for mid in touched_matches {
        let Some(m_snap) = store.active_matches.get(&mid).cloned() else {
            continue;
        };
        if !m_snap.active {
            continue;
        }
        let teams = effective_match_teams(&store, &m_snap);
        let elim = store.match_eliminated.get(&mid).cloned().unwrap_or_default();
        let surviving_team_indices: Vec<usize> = teams
            .iter()
            .enumerate()
            .filter_map(|(idx, t)| t.iter().any(|&c| !elim.contains(&c)).then_some(idx))
            .collect();
        if surviving_team_indices.len() <= 1 {
            let win_team_idx = surviving_team_indices.first().copied();
            let winner_cid = win_team_idx.and_then(|ti| {
                teams[ti]
                    .iter()
                    .copied()
                    .find(|c| !elim.contains(c))
                    .or_else(|| teams[ti].first().copied())
            });
            if let Some(m) = store.active_matches.get_mut(&mid) {
                m.active = false;
                m.winner_char_id = winner_cid;
            }
            let ev_id = m_snap.event_id;
            let mut all_participants = Vec::new();
            for (t_idx, team) in teams.iter().enumerate() {
                let is_win = win_team_idx == Some(t_idx);
                for &cid in team {
                    if !all_participants.contains(&cid) {
                        all_participants.push(cid);
                    }
                    store.queue.remove(&cid);
                    let st = store.stats.entry(cid).or_insert((0, 0, 0, 0, 0.0));
                    let est = store
                        .event_stats
                        .entry(ev_id)
                        .or_default()
                        .entry(cid)
                        .or_insert((0, 0, 0, 0, 0.0));
                    if is_win {
                        st.0 += 1;
                        st.2 += PROVING_WIN_POINTS;
                        est.0 += 1;
                        est.2 += PROVING_WIN_POINTS;
                    } else {
                        st.1 += 1;
                        st.2 += PROVING_LOSS_POINTS;
                        est.1 += 1;
                        est.2 += PROVING_LOSS_POINTS;
                    }
                }
            }
            concluded_matches.push((ev_id, all_participants));
            if let Some(ti) = win_team_idx {
                let fil_tid = store.match_filament_types.get(&mid).copied().unwrap_or(0);
                pending_rewards.push((fil_tid, teams[ti].clone()));
            }
            store_dirty = true;
        }
    }

    if store_dirty {
        save_pvp_store(snap, &store);
    }
    for (fil_tid, winners) in pending_rewards {
        credit_proving_grounds_match_rewards_in_snap(snap, sde_opt, fil_tid, &winners);
    }

    let post_commit = if !respawned_pilots.is_empty()
        || !ejected_pods.is_empty()
        || !concluded_matches.is_empty()
    {
        Some(ProvingArenaPostCommit {
            respawned_pilots,
            ejected_pods,
            concluded_matches,
            pending_notifications_opt: op.pending_notifications_opt.clone(),
            notify_tx_opt: op.notify_tx_opt.clone(),
        })
    } else {
        None
    };

    if let (Some(slot), Some(pc)) = (&op.standalone_post_commit, &post_commit) {
        if let Ok(mut guard) = slot.lock() {
            *guard = Some(pc.clone());
        }
        return (ballpark_effects, None);
    }

    (ballpark_effects, post_commit)
}

impl PostUnlockSnapOp for ProvingArenaTickDbOp {
    fn apply_in_snap(
        &self,
        snap: &mut WorldStateSnapshot,
        sde_opt: Option<&SdeRegistry>,
        post_commit_bp_ops: &mut Vec<PostCommitBallparkOp>,
        post_commit_callbacks: &mut Vec<PostUnlockCommitCallback>,
    ) {
        let (effects, pc_opt) = apply_proving_arena_tick_in_snap(snap, sde_opt, self);
        post_commit_bp_ops.extend(effects);
        if let Some(pc) = pc_opt {
            post_commit_callbacks.push(Box::new(move |db_arc, sde_opt| {
                emit_proving_arena_post_commit(db_arc, sde_opt, None, None, pc);
            }));
        }
    }
}

pub(crate) fn emit_proving_arena_post_commit(
    db: &Arc<WorldRepository>,
    sde_opt: Option<&SdeRegistry>,
    pending_notifications_dyn: Option<&dyn AnyRwLock<HashMap<i64, Vec<PendingMachoNotification>>>>,
    notify_tx_dyn: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    post_commit: ProvingArenaPostCommit,
) {
    let pending_ref = pending_notifications_dyn.or_else(|| {
        post_commit
            .pending_notifications_opt
            .as_deref()
            .map(|a| a as &dyn AnyRwLock<_>)
    });
    let notify_tx_ref = notify_tx_dyn.or(post_commit.notify_tx_opt.as_ref());

    for (cid, old_ship_id, home_station_id, home_sys_id, corvette_id) in
        post_commit.respawned_pilots
    {
        let char_meta = db.with_snapshot(|s| {
            s.characters
                .get(&cid)
                .map(|c| (c.user_id as i64, c.corporation_id, c.alliance_id))
        });
        let (uid_i64, corp_id, alliance_id) =
            char_meta.unwrap_or((0, DEFAULT_FALLBACK_CORP_ID, None));
        let sess_rep = PyRep::keyval([
            ("charid", PyRep::Integer(cid)),
            ("userid", PyRep::Integer(uid_i64)),
            ("corpid", PyRep::Integer(corp_id)),
            ("allianceid", alliance_id.map_or(PyRep::None, PyRep::Integer)),
            ("stationid", PyRep::Integer(home_station_id)),
            ("structureid", PyRep::None),
            ("solarsystemid2", PyRep::Integer(i64::from(home_sys_id))),
            ("solarsystemid", PyRep::None),
            ("shipid", PyRep::Integer(corvette_id)),
        ]);
        let change_dict = PyRep::Dict(vec![
            (
                PyRep::String("solarsystemid".into()),
                PyRep::Tuple(vec![
                    PyRep::Integer(i64::from(ABYSSAL_SPACE_SYSTEM_ID)),
                    PyRep::None,
                ]),
            ),
            (
                PyRep::String("solarsystemid2".into()),
                PyRep::Tuple(vec![
                    PyRep::Integer(i64::from(ABYSSAL_SPACE_SYSTEM_ID)),
                    PyRep::Integer(i64::from(home_sys_id)),
                ]),
            ),
            (
                PyRep::String("stationid".into()),
                PyRep::Tuple(vec![PyRep::None, PyRep::Integer(home_station_id)]),
            ),
            (
                PyRep::String("shipid".into()),
                PyRep::Tuple(vec![PyRep::Integer(old_ship_id), PyRep::Integer(corvette_id)]),
            ),
        ]);
        enqueue_pvp_char_notification(
            db,
            pending_ref,
            notify_tx_ref,
            cid,
            OnSessionChanged {
                is_remote: false,
                session: sess_rep,
                change: change_dict,
            },
        );
    }
    for (cid, old_ship_id, cap_id) in post_commit.ejected_pods {
        let char_meta = db.with_snapshot(|s| {
            s.characters
                .get(&cid)
                .map(|c| (c.user_id as i64, c.corporation_id, c.alliance_id))
        });
        let (uid_i64, corp_id, alliance_id) =
            char_meta.unwrap_or((0, DEFAULT_FALLBACK_CORP_ID, None));
        let sess_rep = PyRep::keyval([
            ("charid", PyRep::Integer(cid)),
            ("userid", PyRep::Integer(uid_i64)),
            ("corpid", PyRep::Integer(corp_id)),
            ("allianceid", alliance_id.map_or(PyRep::None, PyRep::Integer)),
            (
                "solarsystemid2",
                PyRep::Integer(i64::from(ABYSSAL_SPACE_SYSTEM_ID)),
            ),
            (
                "solarsystemid",
                PyRep::Integer(i64::from(ABYSSAL_SPACE_SYSTEM_ID)),
            ),
            ("shipid", PyRep::Integer(cap_id)),
        ]);
        let change_dict = PyRep::Dict(vec![(
            PyRep::String("shipid".into()),
            PyRep::Tuple(vec![PyRep::Integer(old_ship_id), PyRep::Integer(cap_id)]),
        )]);
        enqueue_pvp_char_notification(
            db,
            pending_ref,
            notify_tx_ref,
            cid,
            OnSessionChanged {
                is_remote: false,
                session: sess_rep,
                change: change_dict,
            },
        );
    }
    for (ev_id, participants) in post_commit.concluded_matches {
        notify_pvp_stats_for_pilots_in_db(
            db,
            sde_opt,
            pending_ref,
            notify_tx_ref,
            ev_id,
            &participants,
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_proving_grounds_arena_hazards_in_ballpark_for_tick_collecting(
    ballpark: &mut Ballpark,
    sde_opt: Option<&SdeRegistry>,
    db_opt: Option<&Arc<WorldRepository>>,
    solar_system_id: SolarSystemId,
    pending_notifications_opt: Option<
        &Arc<RankedRwLock<HashMap<i64, Vec<PendingMachoNotification>>, RANK_LEAF>>,
    >,
    notify_tx_opt: Option<&tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    arena_hazard_ticks_shadow: Option<(&mut HashMap<i64, (Option<u32>, u64)>, u64)>,
    post_unlock: &mut PostUnlockOps,
) -> Vec<i64> {
    step_proving_grounds_arena_hazards_in_ballpark_with_options(
        ballpark,
        sde_opt,
        db_opt,
        solar_system_id,
        true,
        pending_notifications_opt.cloned(),
        notify_tx_opt.cloned(),
        arena_hazard_ticks_shadow,
        None,
        post_unlock,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_proving_grounds_arena_hazards_in_ballpark_with_options(
    ballpark: &mut Ballpark,
    _sde_opt: Option<&SdeRegistry>,
    db_opt: Option<&Arc<WorldRepository>>,
    solar_system_id: SolarSystemId,
    defer_ship_death_to_step_hook: bool,
    pending_notifications_opt: Option<
        Arc<RankedRwLock<HashMap<i64, Vec<PendingMachoNotification>>, RANK_LEAF>>,
    >,
    notify_tx_opt: Option<tokio::sync::broadcast::Sender<(i64, PendingMachoNotification)>>,
    mut arena_hazard_ticks_shadow: Option<(&mut HashMap<i64, (Option<u32>, u64)>, u64)>,
    standalone_post_commit: Option<Arc<Mutex<Option<ProvingArenaPostCommit>>>>,
    post_unlock: &mut PostUnlockOps,
) -> Vec<i64> {
    let mut destroyed_balls = Vec::new();
    if solar_system_id != ABYSSAL_SPACE_SYSTEM_ID {
        return destroyed_balls;
    }
    let Some(db) = db_opt else {
        return destroyed_balls;
    };
    let now_unix = db.clock().now_unix_secs();

    struct ArenaScanCandidate {
        match_id: i64,
        char_id: i64,
        ship_id: i64,
        center: DVec3,
        exceeded_timer: bool,
        already_eliminated: bool,
        db_hazard_ticks: Option<u32>,
        will_run_step_hook: bool,
    }

    let candidates: Vec<ArenaScanCandidate> = db.with_snapshot(|snap| {
        let store = load_pvp_store(snap);
        if store.active_matches.is_empty() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for m_snap in store
            .active_matches
            .values()
            .filter(|m| m.arena_solar_system_id == ABYSSAL_SPACE_SYSTEM_ID)
        {
            let mid = m_snap.match_id;
            let teams = effective_match_teams(&store, m_snap);
            let center = store
                .match_arena_offsets
                .get(&mid)
                .copied()
                .map(DVec3::from_array)
                .or_else(|| ballpark.balls.get(&m_snap.end_gate_id).map(|b| b.position))
                .unwrap_or(DVec3::ZERO);
            let exceeded_timer =
                now_unix > m_snap.started_unix.saturating_add(PROVING_ARENA_DURATION_SECS);
            for &cid in teams.iter().flatten() {
                if m_snap.exited_pilots.contains(&cid) {
                    continue;
                }
                let already_eliminated = store
                    .match_eliminated
                    .get(&mid)
                    .is_some_and(|e| e.contains(&cid));
                let Some(ship_id) = snap
                    .characters
                    .get(&cid)
                    .filter(|c| c.solar_system_id == ABYSSAL_SPACE_SYSTEM_ID)
                    .map(|c| c.active_ship_id)
                    .filter(|&sid| sid > 0)
                else {
                    continue;
                };
                let db_hazard_ticks = store.hazard_ticks.get(&ship_id).copied();
                let will_run_step_hook = defer_ship_death_to_step_hook
                    && snap.items.contains_key(&ship_id)
                    && snap.characters.character_by_active_ship(ship_id).is_some();
                out.push(ArenaScanCandidate {
                    match_id: mid,
                    char_id: cid,
                    ship_id,
                    center,
                    exceeded_timer,
                    already_eliminated,
                    db_hazard_ticks,
                    will_run_step_hook,
                });
            }
        }
        out
    });

    if candidates.is_empty() {
        return destroyed_balls;
    }

    let mut hazard_tick_upserts: Vec<(i64, u32)> = Vec::new();
    let mut hazard_tick_removes: Vec<i64> = Vec::new();
    let mut eliminated: Vec<ProvingArenaElimination> = Vec::new();

    for cand in candidates {
        let Some((ship_pos, ship_type_id)) = ballpark
            .balls
            .get(&cand.ship_id)
            .map(|b| (b.position, b.type_id))
        else {
            continue;
        };
        if cand.already_eliminated && ship_type_id != type_ids::CAPSULE {
            continue;
        }
        let effective_prev_tick = match arena_hazard_ticks_shadow
            .as_ref()
            .and_then(|(sh, _)| sh.get(&cand.ship_id).copied())
        {
            Some((v_opt, _)) => v_opt,
            None => cand.db_hazard_ticks,
        };
        let outside_sphere = ship_pos.distance(cand.center) > PROVING_ARENA_BOUNDARY_RADIUS_M;
        if !outside_sphere && !cand.exceeded_timer {
            if effective_prev_tick.is_some() {
                if let Some((sh, seq)) = arena_hazard_ticks_shadow.as_mut() {
                    sh.insert(cand.ship_id, (None, *seq));
                }
                hazard_tick_removes.push(cand.ship_id);
            }
            continue;
        }
        let next_tick = effective_prev_tick.unwrap_or(0) + 1;

        let rem_dmg =
            PROVING_HAZARD_BASE_DPS * (1.0 + PROVING_HAZARD_RAMP_PER_TICK * f64::from(next_tick - 1));
        if let Some((_, true, _)) = ballpark.apply_true_damage_to_ball(cand.ship_id, rem_dmg) {
            if let Some((sh, seq)) = arena_hazard_ticks_shadow.as_mut() {
                sh.insert(cand.ship_id, (None, *seq));
            }
            hazard_tick_removes.push(cand.ship_id);
            destroyed_balls.push(cand.ship_id);
            eliminated.push(ProvingArenaElimination {
                match_id: cand.match_id,
                char_id: cand.char_id,
                ship_id: cand.ship_id,
                ship_type_id,
                pos: [ship_pos.x, ship_pos.y, ship_pos.z],
                will_run_step_hook: cand.will_run_step_hook,
            });
        } else {
            if let Some((sh, seq)) = arena_hazard_ticks_shadow.as_mut() {
                sh.insert(cand.ship_id, (Some(next_tick), *seq));
            }
            hazard_tick_upserts.push((cand.ship_id, next_tick));
        }
    }

    if !hazard_tick_upserts.is_empty() || !hazard_tick_removes.is_empty() || !eliminated.is_empty() {
        post_unlock.push_custom_snap_op(ProvingArenaTickDbOp {
            hazard_tick_upserts,
            hazard_tick_removes,
            eliminated,
            now_unix,
            pending_notifications_opt,
            notify_tx_opt,
            standalone_post_commit,
        });
    }

    destroyed_balls
}
