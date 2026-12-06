//! Core types and actor state definitions for `system_actor`.

#![forbid(unsafe_code)]

use eve_db::lock_rank::{RankedMutex, RankedRwLock, RANK_LEAF};
use eve_destiny::{
    Ball, BallId, CombatProtectionSnapshot, CombatState, DamageVector, DestinyEvent, SlimItemMeta,
};
use eve_proto::PyRep;
use eve_sde::{SdeRegistry, SolarSystemId};
use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Origin classification of an active ship warp (`#1175`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarpProvenance {
    /// Solo player warp or fleet warp initiated via client or fleet RPCs.
    PlayerOrFleetWarp,
    /// SP-6 outbound emergency warp triggered on mid-space disconnect.
    DisconnectedEmergencyWarp,
    /// SP-6 return warp restoring a reconnecting pilot to pre-disconnect coordinates.
    ReconnectReturnWarp,
}

/// Sub-warp navigation action deferred when client/server differ by 1 tick at warp exit (`#1454`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PendingPostWarpAction {
    Stop,
    GotoPoint { point: glam::DVec3 },
    GotoDirection { direction: glam::DVec3 },
    AlignToPoint { target_pos: glam::DVec3 },
    Orbit { target_id: BallId, range: f64 },
}

/// Per-system authoritative ship warp tracking owned by `SystemActorState` (`#1541`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActorWarpState {
    pub provenance: HashMap<BallId, WarpProvenance>,
    pub active_warps: HashMap<BallId, CharacterId>,
    pub return_warps: HashSet<BallId>,
    pub pending_warp_finished: HashSet<BallId>,
    /// Deferred navigation commands queued on the final tick before warp exit (`#1454`).
    pub pending_post_warp_actions: HashMap<BallId, PendingPostWarpAction>,
}

impl ActorWarpState {
    /// Records an active player or fleet warp for `ball_id` and `char_id` (`#1175`, `#1541`).
    pub fn track_player_or_fleet_warp(&mut self, ball_id: BallId, char_id: CharacterId) {
        self.provenance.insert(ball_id, WarpProvenance::PlayerOrFleetWarp);
        self.pending_warp_finished.remove(&ball_id);
        self.pending_post_warp_actions.remove(&ball_id);
        self.return_warps.remove(&ball_id);
        self.active_warps.insert(ball_id, char_id);
    }

    /// Records an SP-6 reconnect return warp for `ball_id` (`#1454`, `#1541`).
    pub fn track_return_warp(&mut self, ball_id: BallId) {
        self.provenance.insert(ball_id, WarpProvenance::ReconnectReturnWarp);
        self.active_warps.remove(&ball_id);
        self.pending_warp_finished.remove(&ball_id);
        self.pending_post_warp_actions.remove(&ball_id);
        self.return_warps.insert(ball_id);
    }

    /// Clears all actor warp tracking state for `ball_id`.
    pub fn clear_ball(&mut self, ball_id: BallId, clear_pending_finished: bool) {
        self.provenance.remove(&ball_id);
        self.active_warps.remove(&ball_id);
        self.return_warps.remove(&ball_id);
        self.pending_post_warp_actions.remove(&ball_id);
        if clear_pending_finished {
            self.pending_warp_finished.remove(&ball_id);
        }
    }

    /// Consumes a landed warp notification token for `ball_id` once upon client poll (`#1175`, `#1454`).
    pub fn consume_warp_finished(&mut self, ball_id: BallId) -> bool {
        self.provenance.remove(&ball_id);
        self.return_warps.remove(&ball_id);
        let removed_active = self.active_warps.remove(&ball_id).is_some();
        let removed_pending = self.pending_warp_finished.remove(&ball_id);
        removed_active || removed_pending
    }
}

/// State of an individual harvestable asteroid entity in space (`SP-4`, `MN-01`, `MN-02`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsteroidState {
    pub asteroid_id: BallId,
    pub belt_id: BallId,
    pub type_id: u32,
    pub initial_units: u64,
    pub remaining_units: u64,
    pub unit_volume: f64,
    pub depleted: bool,
    pub respawn_at_tick: Option<u64>,
}

/// Result of an individual mining/harvesting extraction cycle (`MN-01`, `MN-02`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MiningExtractionResult {
    pub mined_units: u64,
    pub wasted_units: u64,
    pub remaining_units: u64,
    pub ore_type_id: u32,
    pub depleted: bool,
}

#[derive(Debug, Clone)]
pub struct TickBroadcast {
    pub solar_system_id: SolarSystemId,
    pub tick: u64,
    /// Monotonic per-system broadcast sequence number assigned at `event_tx.send` time (`GH #1172`).
    pub broadcast_seq: u64,
    pub events: Vec<DestinyEvent>,
    pub observer_events: BTreeMap<BallId, Vec<DestinyEvent>>,
    pub observer_updates_pyrep: BTreeMap<BallId, PyRep>,
}

#[derive(Debug, Clone, Default)]
pub struct ActiveModuleCycle {
    pub ship_id: BallId,
    pub module_id: i64,
    pub module_type_id: u32,
    pub owner_char_id: Option<CharacterId>,
    pub effect_name: String,
    pub target_id: Option<BallId>,
    pub repeat: i32,
    pub duration_s: f64,
    pub elapsed_s: f64,
    pub cap_need_per_cycle: f64,
    pub speed_boost_factor: f64,
    pub linked_turrets: Vec<i64>,
    pub ammo_type_id: Option<u32>,
    pub damage_vector: DamageVector,
    pub cap_drain_target: f64,
    pub cap_transfer_target: f64,
    pub nosferatu_blood_raider_override: bool,
    pub shield_boost_amount: f64,
    pub armor_repair_amount: f64,
    pub hull_repair_amount: f64,
    pub remote_shield_amount: f64,
    pub remote_armor_amount: f64,
    pub remote_hull_amount: f64,
    pub remote_cap_amount: f64,
    pub remote_optimal: f64,
    pub remote_falloff: f64,
    pub mutadaptive_spool_step: f64,
    pub mutadaptive_spool_max: f64,
    pub current_spool_cycles: u32,
    pub cap_booster_inject_amount: f64,
    pub is_asb: bool,
    pub asb_fallback_cap_need: f64,
    pub is_aar: bool,
    pub aar_paste_rate: i32,
    pub aar_base_armor_repair: f64,
    pub is_rah: bool,
    pub rah_shift_amount: f64,
    pub is_adc: bool,
    pub ehe_hull_resists: Option<[f64; 4]>,
    pub target_velocity_multiplier: Option<f64>,
    pub immobilize_self: bool,
    pub self_disallow_assistance: bool,
    pub self_ewar_immune: bool,
    pub self_disable_mwd_mjd: bool,
    pub self_mass_multiplier: Option<f64>,
    pub is_auto_targeter: bool,
    pub auto_target_max_range: f64,
    pub auto_target_max_locks: usize,
    pub auto_target_scan_res: f64,
    pub crystal_volatility_chance: f64,
    pub crystal_volatility_damage: f64,
    pub is_overloaded: bool,
    pub pending_overloaded: Option<bool>,
    pub rack_idx: usize,
    pub heat_damage_per_cycle: f64,
    pub reactivation_delay_s: f64,
    pub is_mwd_or_mjd: bool,
    pub warp_scramble_points: i32,
    pub disables_target_mwd_mjd: bool,
    pub warp_core_stab_bonus: i32,
    pub hic_bubble_radius_m: Option<f64>,
    pub hic_velocity_multiplier: Option<f64>,
    pub hic_sig_multiplier: Option<f64>,
    pub hic_mass_addition: Option<f64>,
    pub mjd_jump_distance_m: Option<f64>,
    pub mjfg_field_params: Option<(f64, usize, usize)>,
    pub grants_interdiction_nullification: bool,
    pub effective_max_capacitor: Option<f64>,
    /// Maximum effective range in meters for targeted modules (`plan:DG-4`).
    /// Deactivates module cycle if target moves outside this range.
    pub max_effective_range_m: Option<f64>,
    pub lance_beam_dir: Option<DVec3>,
    pub grappler_optimal_m: f64,
    pub grappler_falloff_m: f64,
    pub grappler_speed_factor_pct: f64,
    pub weapon_is_turret: bool,
    pub weapon_is_missile: bool,
    pub weapon_is_guided_missile: bool,
    pub weapon_optimal_m: f64,
    pub weapon_falloff_m: f64,
    pub weapon_tracking_speed: f64,
    pub weapon_sig_resolution_m: f64,
    pub missile_explosion_radius_m: f64,
    pub missile_explosion_velocity_ms: f64,
    pub missile_drf: f64,
    pub missile_max_velocity_ms: f64,
    pub missile_flight_time_s: f64,
    pub missile_ball_radius: f64,
    pub missile_reload_ms: f64,
    pub missile_charge_type_id: Option<TypeId>,
    pub missile_charge_capacity: u32,
    pub reload_remaining_sim_s: f64,
    /// Unix timestamp (seconds) when this module cycle was added or began its current cycle (`#498`).
    pub started_at_unix: u64,
    /// Captured session `scene_epoch` of the owning pilot when this cycle was accepted (`#1190`).
    /// `None` for NPCs, structures, or synthetically constructed cycles without a pilot session.
    pub origin_scene_epoch: Option<u64>,
    /// Pre-classified special self-module category populated on cycle creation from SDE dogma effect IDs (`RT-50`).
    pub special_module_kind: SpecialModuleKind,
}

/// Pre-classified special self-module category stored on [`ActiveModuleCycle`] (`RT-50`),
/// avoiding per-rebuild string lowercasing/matching and hardcoded type-ID checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpecialModuleKind {
    #[default]
    None,
    Bastion,
    Triage,
    Siege,
    IndustrialCore,
    MicroJump,
}

impl SpecialModuleKind {
    /// Classifies a module type once at cycle creation using SDE dogma effect IDs.
    pub fn from_sde_type(inv_type: &eve_sde::InvType, has_mjd_or_mjfg_params: bool) -> Self {
        const EFFECT_BASTION: u16 = 6658;
        const EFFECT_TRIAGE: u16 = 6581;
        const EFFECT_SIEGE: u16 = 6582;
        const EFFECT_NPC_SIEGE: u16 = 6885;
        const EFFECT_INDUSTRIAL_CORE: u16 = 4575;
        const EFFECT_COMPACT_INDUSTRIAL_CORE: u16 = 8119;
        const EFFECT_NPC_INDUSTRIAL_CORE: u16 = 12002;
        const EFFECT_MJD: u16 = 4921;
        const EFFECT_MJFD: u16 = 6208;
        const EFFECT_CAPITAL_MJFD: u16 = 12126;

        for &eff_id in &inv_type.effect_ids {
            match eff_id {
                EFFECT_BASTION => return Self::Bastion,
                EFFECT_TRIAGE => return Self::Triage,
                EFFECT_SIEGE | EFFECT_NPC_SIEGE => return Self::Siege,
                EFFECT_INDUSTRIAL_CORE | EFFECT_COMPACT_INDUSTRIAL_CORE | EFFECT_NPC_INDUSTRIAL_CORE => {
                    return Self::IndustrialCore;
                }
                EFFECT_MJD | EFFECT_MJFD | EFFECT_CAPITAL_MJFD => return Self::MicroJump,
                _ => {}
            }
        }
        if has_mjd_or_mjfg_params {
            Self::MicroJump
        } else {
            Self::None
        }
    }
}

impl ActiveModuleCycle {
    /// Populates `special_module_kind` once from SDE effect IDs or MJD/MJFG parameters if still `None`.
    pub(crate) fn classify_special_module_kind_if_unset(&mut self, sde: Option<&eve_sde::SdeRegistry>) {
        if self.special_module_kind != SpecialModuleKind::None {
            return;
        }
        let has_jump_params = self.mjd_jump_distance_m.is_some() || self.mjfg_field_params.is_some();
        if let Some(inv_type) = sde.and_then(|s| s.types.get(&self.module_type_id)) {
            self.special_module_kind = SpecialModuleKind::from_sde_type(inv_type, has_jump_params);
        } else if has_jump_params {
            self.special_module_kind = SpecialModuleKind::MicroJump;
        }
    }

    /// Returns `true` when this cycle paid upfront at activation for an end-of-cycle
    /// repair or capacitor-vampire transfer (`#890`) that must finish its current cycle
    /// on `Deactivate` rather than being dropped mid-cycle.
    pub fn has_paid_end_of_cycle_effect(&self) -> bool {
        self.armor_repair_amount > 0.0
            || self.hull_repair_amount > 0.0
            || (self.remote_armor_amount > 0.0 && self.mutadaptive_spool_step <= 0.0)
            || self.remote_hull_amount > 0.0
            || (self.is_aar && self.aar_base_armor_repair > 0.0)
            || (self.cap_transfer_target > 0.0 && self.remote_cap_amount <= 0.0)
    }
}

#[derive(Debug, Clone)]
pub struct ActiveNaniteRepair {
    pub char_id: CharacterId,
    pub ship_id: BallId,
    pub module_id: i64,
    pub initial_damage_hp: f64,
    pub paste_total_needed: i32,
    pub paste_consumed_so_far: i32,
    pub duration_s: f64,
    pub elapsed_s: f64,
}

#[derive(Debug, Clone)]
pub struct PendingAnchoringDisruptor {
    pub id: BallId,
    pub type_id: u32,
    pub position: DVec3,
    pub radius: f64,
    pub remaining_s: f64,
}

#[derive(Debug, Clone)]
pub enum PendingCycleAction {
    SalvageEnd {
        char_id: CharacterId,
        ship_id: BallId,
        module_id: i64,
        module_type_id: u32,
        wreck_id: BallId,
        repeat: i32,
        effect_name: String,
        next_cycle_cap_deducted: bool,
        deducted_cap_gj: f64,
    },
    LanceBeamFired {
        attacker_char_id: CharacterId,
        attacker_ship_id: BallId,
        attacker_ship_type_id: u32,
        module_id: i64,
        module_type_id: u32,
        hits: Vec<(BallId, f64)>,
    },
    RepeatCycleStart {
        char_id: CharacterId,
        ship_id: BallId,
        module_id: i64,
        module_type_id: u32,
        target_id: Option<BallId>,
        duration_s: f64,
        is_overloaded: bool,
        effect_name: String,
    },
    SyncOverloadState {
        char_id: Option<CharacterId>,
        ship_id: BallId,
        module_id: i64,
        is_overloaded: bool,
    },
    InvalidateShipFitting {
        char_id: Option<CharacterId>,
        ship_id: BallId,
    },
    CycleWeaponDamage {
        attacker_char_id: Option<CharacterId>,
        attacker_ship_id: BallId,
        attacker_ship_type_id: u32,
        target_id: BallId,
        target_char_id: Option<CharacterId>,
        module_type_id: u32,
        applied_dmg: f64,
        notified: bool,
    },
    CycleWeaponMiss {
        attacker_char_id: Option<CharacterId>,
        attacker_ship_id: BallId,
        target_id: BallId,
        target_char_id: Option<CharacterId>,
        module_type_id: u32,
        notified: bool,
    },
    CycleChargeItemMutations {
        char_id: CharacterId,
        ship_id: BallId,
        diffs: Vec<(
            Option<eve_db::InventoryItemRecord>,
            Option<eve_db::InventoryItemRecord>,
        )>,
    },
    ShipCapacitorChanged {
        char_id: CharacterId,
        ship_id: BallId,
        new_cap: f64,
        max_cap: f64,
        old_cap: f64,
        notified: bool,
    },
    AutoReloadStarted {
        char_id: CharacterId,
        module_ids: Vec<ItemId>,
        charge_type_id: TypeId,
        time_ms: f64,
        reload_until_unix: u64,
        sim_deadline_s: f64,
        notified: bool,
    },
    NoChargesDeactivated {
        char_id: CharacterId,
        module_type_id: TypeId,
        notified: bool,
    },
    CareerProgressEvent {
        char_id: CharacterId,
        source_ship_id: BallId,
        target_id: BallId,
        kind: CareerProgressKind,
        amount: f64,
    },
}

/// Typed EWAR category mapped directly to AIR Career Program sub-kinds (`RT-102`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EwarCareerKind {
    Webify,
    TargetPaint,
    WarpScramble,
    WarpDisrupt,
    WeaponDisrupt,
}

impl EwarCareerKind {
    /// Maps an EWAR special-FX jamming label to its typed career category.
    pub fn from_jam_type(jam_type: &str) -> Option<Self> {
        match jam_type {
            "webify" => Some(Self::Webify),
            "ewTargetPaint" => Some(Self::TargetPaint),
            "warpScramblerMWD" => Some(Self::WarpScramble),
            "warpScrambler" | "focusedWarpScrambler" => Some(Self::WarpDisrupt),
            "ewTrackingDisrupt" | "ewGuidanceDisrupt" => Some(Self::WeaponDisrupt),
            _ => None,
        }
    }

    /// Returns the AIR Career Program `sub_kind` discriminator stored in DB goal progress.
    pub const fn as_goal_sub_kind(self) -> &'static str {
        match self {
            Self::Webify => "webify",
            Self::TargetPaint => "target_paint",
            Self::WarpScramble => "warp_scramble",
            Self::WarpDisrupt => "warp_disrupt",
            Self::WeaponDisrupt => "weapon_disrupt",
        }
    }
}

/// Typed capacitor warfare category emitted by neut/nos/remote-cap cycles (`RT-102`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapWarfareCareerKind {
    Nosferatu,
    Neutralizer,
    CapTransfer,
}

impl CapWarfareCareerKind {
    /// Returns `true` when this capacitor event represents friendly transfer rather than hostile drain.
    pub const fn is_cap_transfer(self) -> bool {
        matches!(self, Self::CapTransfer)
    }

    /// Returns the AIR Career Program `sub_kind` discriminator stored in DB goal progress.
    pub const fn as_goal_sub_kind(self) -> &'static str {
        match self {
            Self::Nosferatu => "nosferatu",
            Self::Neutralizer => "neutralizer",
            Self::CapTransfer => "cap_transfer",
        }
    }
}

/// Typed remote repair category emitted by armor/shield logistics cycles (`RT-102`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoteRepairCareerKind {
    ArmorRepair,
    ShieldBoost,
}

impl RemoteRepairCareerKind {
    /// Returns the AIR Career Program `sub_kind` discriminator stored in DB goal progress.
    pub const fn as_goal_sub_kind(self) -> &'static str {
        match self {
            Self::ArmorRepair => "armor_repair",
            Self::ShieldBoost => "shield_boost",
        }
    }
}

/// Typed career-goal and Homefront progress event emitted by the system actor (`RT-102`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CareerProgressKind {
    Ewar(EwarCareerKind),
    CapWarfare(CapWarfareCareerKind),
    RemoteRepair(RemoteRepairCareerKind),
}

/// Queued guided missile launch awaiting next-tick `AddBalls2` acquisition batching.
#[derive(Debug, Clone)]
pub(crate) struct PendingMissileLaunch {
    pub queued_tick: u64,
    pub char_id: CharacterId,
    pub owner_id: i64,
    pub corp_id: i64,
    pub alliance_id: i64,
    pub attacker_ship_id: BallId,
    pub target_ball_id: BallId,
    pub master_module_id: ItemId,
    pub launcher_module_id: ItemId,
    pub module_type_id: TypeId,
    pub ammo_type_id: TypeId,
    pub max_velocity_ms: f64,
    pub flight_time_s: f64,
    pub ball_radius: f64,
    pub explosion_radius_m: f64,
    pub explosion_velocity_ms: f64,
    pub drf: f64,
    pub damage_vector: DamageVector,
    pub duration_ms: f64,
}

/// Queued deployment `OnSpecialFX` emitted on the tick after missile `AddBalls2`.
#[derive(Debug, Clone)]
pub(crate) struct PendingMissileDeployFx {
    pub emit_at_tick: u64,
    pub attacker_ship_id: BallId,
    pub target_ball_id: BallId,
    pub master_module_id: ItemId,
    pub module_type_id: TypeId,
    pub ammo_type_id: TypeId,
    pub duration_ms: f64,
}

/// Live in-flight guided missile ball tracked in `SystemActorState`.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct ActiveGuidedMissile {
    pub ball_id: BallId,
    pub spawn_tick: u64,
    pub char_id: CharacterId,
    pub attacker_ship_id: BallId,
    pub target_ball_id: BallId,
    pub module_id: ItemId,
    pub module_type_id: TypeId,
    pub ammo_type_id: TypeId,
    pub max_velocity_ms: f64,
    pub flight_time_s: f64,
    pub elapsed_sim_s: f64,
    pub min_visual_sim_s: f64,
    pub impacted: bool,
    pub explosion_radius_m: f64,
    pub explosion_velocity_ms: f64,
    pub drf: f64,
    pub damage_vector: DamageVector,
}

/// Staggered 10-tick cadence for per-system condition checkpoints (`RFC-1 E-4`, `T-5`, `#919`).
pub const CONDITION_CHECKPOINT_CADENCE_TICKS: u64 = 10;

/// Returns `true` when `tick` is a staggered condition-checkpoint tick for `solar_system_id`
/// (`(tick + solar_system_id) % 10 == 0`).
#[inline]
pub const fn is_condition_checkpoint_tick(solar_system_id: SolarSystemId, tick: u64) -> bool {
    tick.wrapping_add(solar_system_id as u64) % CONDITION_CHECKPOINT_CADENCE_TICKS == 0
}

/// Dirty-only in-space ship condition checkpoint entry emitted in [`StepOutput`] (`RFC-1 E-4`, `T-2`, `T-5`).
#[derive(Debug, Clone)]
pub struct ConditionCheckpointEntry {
    pub ball_id: BallId,
    pub space_entry_epoch: u64,
    pub combat_state: Option<CombatState>,
    pub position: [f64; 3],
}

/// Cached last-checkpointed ball state inside [`SystemActorState`] for dirty-only filtering (`T-5`).
#[derive(Debug, Clone, PartialEq)]
pub struct LastCheckpointedBallState {
    pub space_entry_epoch: u64,
    pub shield_hp: f64,
    pub armor_hp: f64,
    pub structure_hp: f64,
    pub capacitor: f64,
    pub position: [f64; 3],
}

#[derive(Default)]
struct PendingDestroyedJournalInner {
    pending: Vec<(BallId, Option<CharacterId>)>,
    in_flight: HashMap<u64, Vec<(BallId, Option<CharacterId>)>>,
    next_delivery_id: u64,
    #[cfg(test)]
    recorded_total: u64,
    #[cfg(test)]
    acked_total: u64,
}

/// Durable actor-side outbox for destroyed balls awaiting downstream commit acknowledgement.
#[derive(Clone)]
pub(crate) struct PendingDestroyedOutbox {
    journal: Arc<RankedMutex<PendingDestroyedJournalInner, RANK_LEAF>>,
    non_empty: Arc<AtomicBool>,
}

impl Default for PendingDestroyedOutbox {
    fn default() -> Self {
        Self {
            journal: Arc::new(RankedMutex::new(PendingDestroyedJournalInner::default())),
            non_empty: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl std::fmt::Debug for PendingDestroyedOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDestroyedOutbox")
            .field("non_empty", &self.is_non_empty())
            .finish()
    }
}

impl PendingDestroyedOutbox {
    fn refresh_non_empty(inner: &PendingDestroyedJournalInner, non_empty: &AtomicBool) {
        non_empty.store(
            !inner.pending.is_empty() || !inner.in_flight.is_empty(),
            Ordering::Release,
        );
    }

    fn push_unique_into(
        pending: &mut Vec<(BallId, Option<CharacterId>)>,
        in_flight: &HashMap<u64, Vec<(BallId, Option<CharacterId>)>>,
        entry: (BallId, Option<CharacterId>),
    ) -> bool {
        let already_tracked = pending.iter().any(|&(bid, _)| bid == entry.0)
            || in_flight
                .values()
                .flatten()
                .any(|&(bid, _)| bid == entry.0);
        if !already_tracked {
            pending.push(entry);
            true
        } else {
            false
        }
    }

    fn record_entries(
        &self,
        entries: impl IntoIterator<Item = (BallId, Option<CharacterId>)>,
    ) {
        let mut guard = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        for entry in entries {
            let inserted = {
                let PendingDestroyedJournalInner {
                    pending,
                    in_flight,
                    ..
                } = &mut *guard;
                Self::push_unique_into(pending, in_flight, entry)
            };
            #[cfg(test)]
            if inserted {
                guard.recorded_total = guard.recorded_total.saturating_add(1);
            }
            #[cfg(not(test))]
            let _ = inserted;
        }
        Self::refresh_non_empty(&guard, &self.non_empty);
    }

    /// Returns true when any destroyed ball is pending checkout or awaiting delivery ack.
    /// Lock-free so hibernation/eviction checks can query it under arbitrary lock ranks.
    pub(crate) fn is_non_empty(&self) -> bool {
        self.non_empty.load(Ordering::Acquire)
    }

    pub(crate) fn record_one(&self, ball_id: BallId, attacker_char_id: Option<CharacterId>) {
        self.record_entries(std::iter::once((ball_id, attacker_char_id)));
    }

    pub(crate) fn record_batch(&self, entries: &[(BallId, Option<CharacterId>)]) {
        if entries.is_empty() {
            return;
        }
        self.record_entries(entries.iter().copied());
    }

    fn issue_lease_locked(
        &self,
        guard: &mut PendingDestroyedJournalInner,
        batch: Vec<(BallId, Option<CharacterId>)>,
    ) -> Option<Arc<PendingDestroyedDeliveryGuard>> {
        if batch.is_empty() {
            Self::refresh_non_empty(guard, &self.non_empty);
            return None;
        }
        guard.next_delivery_id = guard.next_delivery_id.wrapping_add(1);
        let delivery_id = guard.next_delivery_id;
        guard.in_flight.insert(delivery_id, batch);
        Self::refresh_non_empty(guard, &self.non_empty);
        Some(Arc::new(PendingDestroyedDeliveryGuard {
            outbox: self.clone(),
            delivery_id,
            acked: AtomicBool::new(false),
        }))
    }

    /// Drains currently pending destroyed balls into an in-flight lease that rolls back on Drop
    /// unless [`PendingDestroyedDeliveryGuard::ack`] is called after downstream persistence succeeds.
    pub(crate) fn checkout_for_step(
        &self,
    ) -> (
        Vec<(BallId, Option<CharacterId>)>,
        Option<Arc<PendingDestroyedDeliveryGuard>>,
    ) {
        let mut guard = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        let batch = std::mem::take(&mut guard.pending);
        let lease = self.issue_lease_locked(&mut guard, batch.clone());
        (batch, lease)
    }

    /// Checks out a specific sub-batch (such as immediate volley deaths) from `pending` into an
    /// independent in-flight lease without disturbing unrelated pending entries.
    pub(crate) fn checkout_entries(
        &self,
        entries: &[(BallId, Option<CharacterId>)],
    ) -> (
        Vec<(BallId, Option<CharacterId>)>,
        Option<Arc<PendingDestroyedDeliveryGuard>>,
    ) {
        if entries.is_empty() {
            return (Vec::new(), None);
        }
        let mut guard = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        let mut checked_out = Vec::with_capacity(entries.len());
        for &(ball_id, _) in entries {
            if let Some(pos) = guard.pending.iter().position(|&(bid, _)| bid == ball_id) {
                checked_out.push(guard.pending.remove(pos));
            }
        }
        let lease = self.issue_lease_locked(&mut guard, checked_out.clone());
        (checked_out, lease)
    }

    #[cfg(test)]
    pub(crate) fn pending_and_in_flight_counts(&self) -> (usize, usize) {
        let guard = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        let in_flight_items: usize = guard.in_flight.values().map(Vec::len).sum();
        (guard.pending.len(), in_flight_items)
    }

    #[cfg(test)]
    pub(crate) fn totals(&self) -> (u64, u64) {
        let guard = self.journal.lock().unwrap_or_else(|e| e.into_inner());
        (guard.recorded_total, guard.acked_total)
    }
}

/// RAII lease tying an emitted [`StepOutput`] batch to downstream commit completion.
/// Dropping without [`Self::ack`] returns the batch to the front of [`PendingDestroyedOutbox`].
pub(crate) struct PendingDestroyedDeliveryGuard {
    outbox: PendingDestroyedOutbox,
    delivery_id: u64,
    acked: AtomicBool,
}

impl std::fmt::Debug for PendingDestroyedDeliveryGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingDestroyedDeliveryGuard")
            .field("delivery_id", &self.delivery_id)
            .field("acked", &self.acked.load(Ordering::Acquire))
            .finish()
    }
}

impl PendingDestroyedDeliveryGuard {
    pub(crate) fn ack(&self) {
        if !self.acked.swap(true, Ordering::AcqRel) {
            let mut guard = self.outbox.journal.lock().unwrap_or_else(|e| e.into_inner());
            let removed = guard.in_flight.remove(&self.delivery_id);
            #[cfg(test)]
            if let Some(batch) = removed {
                guard.acked_total = guard.acked_total.saturating_add(batch.len() as u64);
            }
            #[cfg(not(test))]
            let _ = removed;
            PendingDestroyedOutbox::refresh_non_empty(&guard, &self.outbox.non_empty);
        }
    }
}

impl Drop for PendingDestroyedDeliveryGuard {
    fn drop(&mut self) {
        if self.acked.load(Ordering::Acquire) {
            return;
        }
        let mut guard = self.outbox.journal.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(batch) = guard.in_flight.remove(&self.delivery_id) {
            let existing = std::mem::take(&mut guard.pending);
            let mut restored = Vec::with_capacity(batch.len().saturating_add(existing.len()));
            for entry in batch.into_iter().chain(existing) {
                PendingDestroyedOutbox::push_unique_into(&mut restored, &guard.in_flight, entry);
            }
            guard.pending = restored;
        }
        PendingDestroyedOutbox::refresh_non_empty(&guard, &self.outbox.non_empty);
    }
}

/// Snapshot of dirty per-system fighter state tagged with lifecycle generation and monotonic
/// revision so concurrent flushers cannot overwrite newer checkpoints or retired generations.
#[derive(Debug, Clone)]
pub struct FighterCheckpointSnapshot {
    pub(crate) state: super::SystemFighterState,
    pub(crate) lifecycle_gen: u64,
    pub(crate) rev: u64,
    pub(crate) dirty_stamp: u64,
}

/// Structured actor outbox produced by a single [`SystemActor`] step (`RFC-1 E-4`, `#919`).
#[derive(Debug, Clone, Default)]
pub struct StepOutput {
    pub solar_system_id: SolarSystemId,
    pub tick: u64,
    pub dt_sim: f64,
    pub landed_warps: Vec<(BallId, [f64; 3])>,
    pub destroyed_balls: Vec<(BallId, Option<CharacterId>)>,
    pub(crate) destroyed_lease: Option<Arc<PendingDestroyedDeliveryGuard>>,
    pub lock_completed_events: Vec<(CharacterId, BallId)>,
    pub target_lost_events: Vec<(CharacterId, BallId)>,
    pub cycle_actions: Vec<PendingCycleAction>,
    pub condition_checkpoint: Option<Vec<ConditionCheckpointEntry>>,
    pub fighter_checkpoint: Option<FighterCheckpointSnapshot>,
    pub broadcast: Option<TickBroadcast>,
    pub(crate) has_post_unlock_work: bool,
}

/// Structured actor outbox produced by an immediate [`super::SystemCommand::FireWeaponCycleVolley`].
#[derive(Debug, Clone, Default)]
pub struct WeaponVolleyOutput {
    pub destroyed: Vec<(BallId, Option<CharacterId>)>,
    pub(crate) destroyed_lease: Option<Arc<PendingDestroyedDeliveryGuard>>,
    pub actions: Vec<PendingCycleAction>,
    pub(crate) has_post_unlock_work: bool,
}

/// Per-session `beyonce.UpdateStateRequest` cooldown state stored per `ServerContext` on `SystemRegistry` (`#1169`, `RT-91`, `#1196`).
#[derive(Debug, Clone, Copy)]
pub struct ExplicitUpdateStateGuard {
    pub sys_id: u32,
    pub ship_id: i64,
    pub last_push_tick: u64,
}

/// Sim-clock state for an active module reload (`#1081`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModuleReloadSimEntry {
    pub remaining_sim_s: f64,
    pub min_wall_until_unix: u64,
    pub tidi_stretched: bool,
}

/// Canonical reason why ship cloak and/or invulnerability protection is evaluated or broken (`#1486`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProtectionBreakReason {
    /// Activating a non-exempt module breaks gate cloak and undock/warp-exit/location invuln,
    /// while leaving an active non-gate cloak module intact.
    ModuleActivation,
    /// Locking a target breaks gate cloak and undock/warp-exit/location invuln while preserving non-gate cloak.
    TargetLock,
    /// Initiating warp breaks gate cloak, non-covert active cloak, and invuln while preserving covert cloak.
    WarpInitiation,
    /// Issuing subwarp movement breaks gate cloak and invuln while preserving active module cloaks.
    SubwarpMovement,
    /// Generic non-cloak space action breaks gate cloak and invuln while preserving active non-gate cloak.
    SessionAction,
    /// ESS acceleration gate entry forcibly strips all cloak types (gate, non-covert, covert) and cloak cycles.
    EssGateEntry,
    /// Explicit manual protection clear breaks all cloaks, cloak cycles, and invulnerability timers.
    Manual,
}

impl ProtectionBreakReason {
    /// Returns `true` when this reason forcibly strips an active Covert Ops cloak module.
    pub const fn breaks_covert_cloak(self) -> bool {
        matches!(self, Self::EssGateEntry | Self::Manual)
    }

    /// Returns `true` when this reason breaks an active non-covert cloak module (`!gate && !covert`).
    pub const fn breaks_non_covert_module_cloak(self) -> bool {
        matches!(self, Self::WarpInitiation | Self::EssGateEntry | Self::Manual)
    }

    /// Returns `true` when this reason clears post-jump/undock/warp-exit/location invulnerability timers.
    pub const fn clears_invuln(self) -> bool {
        !matches!(self, Self::EssGateEntry)
    }
}

/// Summary of an active cloak `ActiveModuleCycle` stripped atomically by forced decloak (`#1486`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedCloakCycleInfo {
    pub module_id: ItemId,
    pub module_type_id: u32,
    pub is_covert: bool,
    pub effect_name: String,
}

/// Structured transition events returned atomically by actor-owned `break_protection` / `force_decloak` (`#1486`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProtectionBreakEvents {
    /// `true` if a post-jump/post-session gate cloak broke (`OnJumpCloakCancelled`).
    pub gate_cloak_broken: bool,
    /// `true` if an active non-gate module cloak (`!gate`) broke.
    pub non_gate_cloak_broken: bool,
    /// `true` if an active Covert Ops cloak (`!gate && covert`) broke.
    pub covert_cloak_broken: bool,
    /// `true` if ship-side `undock_invulnerable_remaining_ticks` cancelled.
    pub undock_invuln_cancelled: bool,
    /// `true` if `undock_invulnerable_remaining_ticks` cancelled
    /// (`OnInvulnCancelled` must emit at most once when `true`).
    pub invuln_cancelled: bool,
    /// `true` if `warp_exit_invulnerable_remaining_ticks` cleared on this transition.
    pub warp_exit_invuln_cancelled: bool,
    /// `true` if `is_tethered` cleared on this transition.
    pub tether_broken: bool,
    /// `true` if `slim_meta.is_cloaked` cleared or `deactivate_cloak` ran.
    pub slim_cloak_cleared: bool,
    /// Cloak `ActiveModuleCycle`s removed atomically when decloaking (`#1486`).
    pub removed_cloak_cycles: Vec<RemovedCloakCycleInfo>,
    /// Post-decloak sensor recalibration targeting delay active after break (seconds).
    pub decloak_targeting_delay_s: f64,
    /// Monotonic simulation clock elapsed seconds when this break ran (`sim_elapsed_secs`).
    pub sim_elapsed_secs: f64,
}

impl ProtectionBreakEvents {
    /// Returns `true` if any cloak (gate or module) transitioned out of cloaked state.
    pub fn any_cloak_broken(&self) -> bool {
        self.gate_cloak_broken
            || self.non_gate_cloak_broken
            || self.slim_cloak_cleared
            || !self.removed_cloak_cycles.is_empty()
    }

    /// Returns `true` when client `OnJumpCloakCancelled` should fire for a broken gate cloak.
    pub fn should_emit_jump_cloak_cancelled(&self) -> bool {
        self.gate_cloak_broken
    }
}

/// Explicit owner/cause for each runtime baseline field stored on a ship ball (`RT-44`),
/// replacing float-comparison and magic-default (`250.0` / `120_000.0`) heuristics during `ApplyFitProjection`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum BaselineProvenance {
    /// Default unhydrated placeholder (`CombatState::default()`).
    #[default]
    Uninitialized,
    /// Derived from hull defaults, active fit projection, or `sync_ship_ballpark_stats`.
    FitOrHull,
    /// Capacitor baseline hydrated from an active module cycle before fit projection ran.
    ModuleCapHydration,
    /// Custom baseline supplied directly in a ball-spawn `CombatState` (without `base_*`);
    /// preserved as a floor if higher than the initial fit baseline, or promoted to `FitOrHull`
    /// if the initial fit provides a higher value.
    SpawnCustomMin,
    /// Explicitly overridden outside the fitting engine (`SetCombatState`, `ModifyCombatState`,
    /// or `SetCombatStateHpBounds`).
    ExternalOverride,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CombatBaselineProvenance {
    pub max_velocity: BaselineProvenance,
    pub mass: BaselineProvenance,
    pub inertia: BaselineProvenance,
    pub signature_radius: BaselineProvenance,
    pub max_shield_hp: BaselineProvenance,
    pub max_armor_hp: BaselineProvenance,
    pub max_structure_hp: BaselineProvenance,
    pub max_capacitor: BaselineProvenance,
    pub capacitor_recharge_time_ms: BaselineProvenance,
}

/// Actor-owned unified protection record tracked per ship ball on the actor sim clock (`#1486`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct ActorShipProtection {
    pub owner_char_id: Option<CharacterId>,
    pub snapshot: CombatProtectionSnapshot,
    pub has_active_cloak_cycle: bool,
    pub updated_sim_elapsed_secs: f64,
    pub updated_sim_unix_secs: u64,
}

impl ActorShipProtection {
    /// Returns `true` when any cloak state (gate or module) is engaged.
    pub fn has_any_cloak(&self) -> bool {
        self.snapshot.has_any_cloak() || self.has_active_cloak_cycle
    }

    /// Returns `true` when an active module cloak (excluding gate cloak) is engaged.
    pub fn has_active_non_gate_cloak(&self) -> bool {
        self.snapshot.has_active_non_gate_cloak_or_vel() || self.has_active_cloak_cycle
    }

    /// Returns `true` when any protection (tether, gate cloak, undock, or warp exit) is active.
    pub fn is_protected(&self) -> bool {
        self.snapshot.is_invulnerable()
    }
}

/// Atomic Disruptive Lance activation request executed inside the system actor loop (`#1486`).
#[derive(Debug, Clone)]
pub struct AtomicLancerActivationRequest {
    pub char_id: CharacterId,
    pub ship_id: BallId,
    pub module_id: ItemId,
    pub cap_cost: f64,
    pub real_now_unix: u64,
}

/// Atomic module-activation request executed inside the system actor loop (`#1486`).
#[derive(Debug, Clone)]
pub struct AtomicActivateCycleRequest {
    pub char_id: CharacterId,
    pub cycle: ActiveModuleCycle,
    pub allow_while_warping: bool,
    pub allow_while_cloaked: bool,
    pub replace_existing_cycle: bool,
    pub break_protection: bool,
    pub break_reason: ProtectionBreakReason,
    pub require_ball_in_space: bool,
    pub real_now_unix: u64,
}

/// Structured outcome returned by [`super::SystemCommand::ActivateModuleCycleAtomic`] (`#1486`).
#[derive(Debug, Clone, Default)]
pub struct AtomicActivateCycleOutcome {
    pub protection_events: ProtectionBreakEvents,
    pub capacitor_after: f64,
    pub target_cap_drained: f64,
    pub target_shield_boosted: f64,
}

#[derive(Debug, Default)]
pub(in crate::system_actor) struct AdoptedColdProbes {
    pub scanner: HashMap<i64, crate::router::ActiveScannerProbe>,
    pub moon: Vec<crate::router::ActiveMoonSurveyProbe>,
    pub scan_contexts: HashMap<
        i64,
        Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>,
    >,
    pub scanner_epoch: u64,
    pub moon_epoch: u64,
    pub npc_runtime: Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>,
    pub npc_runtime_epoch: u64,
    pub npc_spawns: Option<crate::system_actor::npc_tactical_state_types::NpcSpawnManager>,
    pub npc_spawn_entity_ids: Arc<HashSet<i64>>,
}

#[derive(Debug, Default)]
pub(in crate::system_actor) enum ColdProbeHandoffState {
    #[default]
    AwaitingPublish,
    PendingAdoption(AdoptedColdProbes),
    Adopted,
    Closed,
}

#[derive(Default)]
pub(crate) struct SystemActorState {
    pub active_module_cycles: Vec<ActiveModuleCycle>,
    pub external_active_modules: std::collections::HashSet<(BallId, ItemId)>,
    /// Active repeating mining-module cycles for ships in this solar system (`MN-04`, `#1541`).
    pub mining_cycles: HashMap<i64, crate::system_actor::actor_state_types::ActiveMiningCycle>,
    /// Live scanner probes launched in this solar system (`#1541`).
    pub active_scanner_probes: HashMap<i64, crate::router::ActiveScannerProbe>,
    /// Monotonic bulk-replacement epoch applied to `active_scanner_probes` (`#1541`).
    pub scanner_probe_epoch: u64,
    /// Ephemeral (`crash-lost`) per-character probe scan contexts in this solar system (`#1541`).
    pub(crate) active_probe_scan_contexts: HashMap<
        i64,
        Vec<crate::system_actor::actor_state_types::ActiveProbeScanContext>,
    >,
    /// Live moon survey probes launched in this solar system (`#1541`).
    pub active_moon_probes: Vec<crate::router::ActiveMoonSurveyProbe>,
    /// Monotonic bulk-replacement epoch applied to `active_moon_probes` (`#1541`).
    pub moon_probe_epoch: u64,
    /// Actor-owned per-system NPC runtime partition (`G3s-N2b`, `#1541`).
    pub(crate) npc_runtime: Arc<crate::system_actor::npc_tactical_state_types::SystemNpcRuntime>,
    /// Monotonic bulk-replacement epoch applied to `npc_runtime` (`G3s-N2b`, `#1541`).
    pub(crate) npc_runtime_epoch: u64,
    /// Shared Cold -> Live handoff slot read inside `view_tx.send_modify` (`#1541`).
    pub(in crate::system_actor) pending_cold_probes: Option<Arc<std::sync::Mutex<ColdProbeHandoffState>>>,
    pub protection_registry: HashMap<BallId, ActorShipProtection>,
    pub pending_anchoring_disruptors: Vec<PendingAnchoringDisruptor>,
    pub active_nanite_repairs: Vec<ActiveNaniteRepair>,
    pub ship_rack_heat: HashMap<BallId, [f64; 3]>,
    pub rah_incoming_damage: HashMap<BallId, [f64; 4]>,
    pub base_scramble_strengths: HashMap<BallId, i32>,
    pub base_core_strengths: HashMap<BallId, i32>,
    pub asteroids: HashMap<BallId, AsteroidState>,
    pub asteroid_templates: HashMap<BallId, (AsteroidState, Ball)>,
    pub sde_opt: Option<Arc<SdeRegistry>>,
    pub db_opt: Option<Arc<eve_db::WorldRepository>>,
    pub mechanic_rng_opt: Option<Arc<crate::rng::MechanicRng>>,
    pub sim_elapsed_secs: f64,
    pub pending_cycle_actions: Vec<PendingCycleAction>,
    pub tactical: crate::system_actor::npc_tactical_state_types::TacticalSystemRuntime,
    pub ewar_state: super::ActorEwarState,
    pub module_cooldowns: super::ActorModuleCooldownState,
    pub module_cooldown_checkpoint_dirty: bool,
    pub module_cooldown_persist_epoch: u64,
    pub module_cooldown_checkpoint_seq: u64,
    pub has_tidi_history: bool,
    pub pending_notifications_opt: Option<Arc<RankedRwLock<HashMap<i64, Vec<crate::router::PendingMachoNotification>>, RANK_LEAF>>>,
    pub notify_tx_opt: Option<tokio::sync::broadcast::Sender<(i64, crate::router::PendingMachoNotification)>>,
    pub ball_space_entry_epochs: HashMap<BallId, u64>,
    pub ship_despawn_epochs: HashMap<BallId, u64>,
    pub next_ship_despawn_epoch: u64,
    pub fit_projections: HashMap<BallId, eve_dogma::FitProjection>,
    pub(crate) combat_baseline_provenance: HashMap<BallId, CombatBaselineProvenance>,
    pub weapon_cycle_start_modules: std::collections::HashSet<(BallId, i64)>,
    /// Active sim-clock-governed turret/launcher reload countdowns (`#1081`).
    pub module_reload_sim_remaining: HashMap<i64, ModuleReloadSimEntry>,
    pub last_checkpointed_balls: HashMap<BallId, LastCheckpointedBallState>,
    pub hibernated: Arc<std::sync::atomic::AtomicBool>,
    pub hibernated_since_unix: Arc<std::sync::atomic::AtomicU64>,
    pub idle_ticks: Arc<std::sync::atomic::AtomicU64>,
    pub dynamic_ball_count: Arc<std::sync::atomic::AtomicUsize>,
    pub pending_missile_launches: Vec<PendingMissileLaunch>,
    pub pending_missile_deploy_fx: Vec<PendingMissileDeployFx>,
    pub active_guided_missiles: Vec<ActiveGuidedMissile>,
    pub next_missile_ball_id: i64,
    pub(crate) pending_destroyed_balls: PendingDestroyedOutbox,
    pub(crate) warp_state: ActorWarpState,
    /// Serializes monotonic `TickBroadcast.broadcast_seq` assignment with `event_tx.send` (`GH #1172`).
    pub(crate) broadcast_seq_gate: Arc<std::sync::Mutex<u64>>,
    pub active_drone_miners: HashMap<BallId, super::DroneMiningState>,
    pub drone_next_ready_unix: HashMap<BallId, u64>,
    pub next_post_unlock_seq: u64,
    pub pending_item_qty_deltas: std::collections::VecDeque<(u64, ItemId, i32)>,
    pub pending_crystal_dmg_deltas: std::collections::VecDeque<(u64, ItemId, f64)>,
    pub(crate) post_unlock_shadows: PostUnlockActorShadows,
    pub fighters: super::SystemFighterState,
    pub(crate) fighters_dirty_stamp: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) fighters_needs_sqlite_hydration: bool,
    pub(crate) fighters_rev: u64,
    pub(crate) fighters_lifecycle_gen: u64,
    pub(crate) fighters_persist: Arc<super::fighters_persistence::FighterPersistCoord>,
    pub(crate) pending_launch_reservations: HashMap<i64, ((i64, usize), (i64, u32))>,
    pub(crate) pending_recall_or_scoop_claims: HashMap<i64, super::PendingClaimedSquadron>,
    pub(crate) fighters_removed_pre_hydration: HashSet<i64>,
    pub active_drones_in_space: HashMap<BallId, super::DroneSpaceState>,
    /// In-flight `LaunchDrones` capacity/bandwidth reservations held between `ReserveDroneLaunches`
    /// and DB commit/`FinalizeDroneLaunches`. Stored separately from `active_drones_in_space` and
    /// never published into `SystemView` so negative reservation IDs cannot leak into command,
    /// mining, fitting, fleet, or evacuation scans (`#1541`).
    pub(crate) reserved_drone_launches: HashMap<BallId, super::DroneSpaceState>,
    /// Transient in-memory claim map preventing double-scoop races without mutating
    /// `active_drones_in_space` or dirtying SQLite checkpoints until a scoop commits.
    /// Stores an optional deferred abandon/disconnect action stamped if warp/logoff/abandon
    /// arrives while the scoop awaits DB commit (`ReleaseClaim` executes it; `ConsumeScoop` discards it).
    pub(crate) scoop_claimed_drones: HashMap<BallId, Option<super::PendingScoopAbandon>>,
    pub(crate) active_drones_checkpoint_dirty: bool,
    pub(crate) active_drones_checkpoint_seq: u64,
    pub(crate) active_drones_needs_sqlite_hydration: bool,
    pub(crate) active_drones_removed_pre_hydration: HashSet<BallId>,
    pub(crate) drone_hydration: super::ActiveDronesSharedCtx,
    pub weapon_effects: super::ActorWeaponEffectsState,
    pub(crate) weapon_effects_dirty: bool,
    pub(crate) weapon_effects_seq: u64,
    pub(crate) weapon_effects_dispatched_seq: u64,
    pub(crate) weapon_effects_needs_sqlite_hydration: bool,
    pub(crate) weapon_effects_removed_pre_hydration: super::WeaponEffectsRemovedPreHydration,
    pub(crate) weapon_effects_coord: Arc<super::WeaponEffectsFlushCoord>,
    /// System-local NPC spawn manager and cooldowns (`G3r`, `#1541`).
    pub(crate) npc_spawns: crate::system_actor::npc_tactical_state_types::NpcSpawnManager,
    /// Tracks whether `npc_spawns` has been adopted or explicitly initialized by a test helper.
    pub(crate) npc_spawns_initialized: bool,
    /// Ephemeral gate/station sentry-gun grid aggression state keyed by offender ship ID (`G3s-2b`, `#1541`).
    pub(crate) sentry_gun_aggression:
        HashMap<i64, crate::system_actor::npc_tactical_state_types::SentryAggressionState>,
    /// Ephemeral active `/soak logi` encounter state in this solar system (`G3s-2b`, `#1541`).
    pub(crate) gm_logi_soak: Option<crate::system_actor::actor_state_types::GmLogiSoakState>,
    /// Monotonic non-zero counter for `/soak logi` encounters in this actor (`G3s-2b`, `#1541`).
    pub(crate) next_gm_logi_soak_id: u64,
    /// Ephemeral active `/deadwarp` round-trip states keyed by ship ID in this solar system (`G3s-2b`, `#1541`).
    pub(crate) gm_deadwarps: HashMap<i64, crate::system_actor::actor_state_types::GmDeadwarpState>,
    /// Monotonic non-zero counter for `/deadwarp` entries in this actor (`G3s-2b`, `#1541`).
    pub(crate) next_gm_deadwarp_id: u64,
    /// One-shot panic trigger armed via `SystemHandle::arm_panic_next_command_for_testkit`.
    #[cfg(any(test, feature = "testkit"))]
    pub(in crate::system_actor) panic_next_command_for_testkit: bool,
}

impl SystemActorState {
    pub(crate) fn allocate_gm_logi_soak_id(&mut self) -> u64 {
        let id = self.next_gm_logi_soak_id.max(1);
        self.next_gm_logi_soak_id = id.wrapping_add(1).max(1);
        id
    }

    pub(crate) fn allocate_gm_deadwarp_id(&mut self) -> u64 {
        let id = self.next_gm_deadwarp_id.max(1);
        self.next_gm_deadwarp_id = id.wrapping_add(1).max(1);
        id
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingFobStateShadow {
    pub shield_hp: f64,
    pub armor_hp: f64,
    pub hull_hp: f64,
    pub reinforced_until_unix: Option<u64>,
    pub destroyed: bool,
    pub work_seq: u64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PostUnlockActorShadows {
    pub mmju_spool_fired_at: HashMap<ItemId, (u64, u64)>,
    pub observatory_pings_done: HashMap<ItemId, (u32, u64)>,
    pub abyssal_boundary_ticks: HashMap<ItemId, (Option<u32>, u64)>,
    pub abyssal_active_clouds: HashMap<ItemId, (Option<TypeId>, u64)>,
    pub arena_hazard_ticks: HashMap<ItemId, (Option<u32>, u64)>,
    pub depot_reinforced_until: HashMap<BallId, (u64, u64)>,
    pub fob_states: HashMap<BallId, PendingFobStateShadow>,
    pub rack_heat_pending: HashMap<BallId, ([f64; 3], u64)>,
    pub pending_overheat_dmg_deltas: std::collections::VecDeque<(u64, ItemId, f64, bool)>,
    pub restored_doomsday_cycles: HashMap<(BallId, u64, u32), u64>,
    pub restored_warp_suppressions: HashMap<(BallId, u64), u64>,
}

/// Pre-cleanup runtime `CombatState` flags preserved across DB-preserving `TakeBall`
/// so `RestoreBall` restores exact origin-actor state (`#1237`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TakenBallPreCleanupCombatFlags {
    pub rah_armor_resonance: Option<[f64; 4]>,
    pub is_covert_cloak: bool,
    pub cloak_stabilization_remaining_s: f64,
    pub decloak_targeting_delay_remaining_s: f64,
    pub cloak_velocity_multiplier: Option<f64>,
}

/// Atomic snapshot of a ball removed from a solar system (`#842`, `#917` E-2).
#[derive(Debug, Clone)]
pub struct TakenBall {
    pub tick: u64,
    pub ball: Ball,
    pub combat_state: Option<CombatState>,
    pub slim_meta: Option<SlimItemMeta>,
    pub cycles_cleared: usize,
    pub removed_own_cycles: Vec<ActiveModuleCycle>,
    pub pre_cleanup_combat_flags: Option<TakenBallPreCleanupCombatFlags>,
    pub active_wubble_debuff:
        Option<crate::system_actor::npc_tactical_state_types::ActiveWubbleDebuff>,
}

/// Result of non-blocking [`SystemHandle::try_repair_combat_state_sync`] (`#1167`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRepairCombatOutcome {
    /// Target ball has no live combat state in this system (e.g., docked ship).
    NotPresent,
    /// Repaired synchronously on `Ballpark`, emitted `OnDamageStateChange`, and persisted to DB.
    Applied,
    /// `Ballpark` was write-contended (`WouldBlock`); repair command queued via `try_send`.
    QueuedAsync,
    /// `Ballpark` was write-contended and mailbox/locks prevented `try_send`; caller should `.await`
    /// [`SystemHandle::repair_combat_state`] outside DB locks.
    NeedsAsyncFallback,
}

/// Request payload for [`super::SystemCommand::ExecuteExtendedNpcAttack`] (`#1342`).
pub struct ExtendedNpcAttackActorInput {
    pub sde: Arc<SdeRegistry>,
    pub mechanic_rng: Arc<crate::rng::MechanicRng>,
    pub npc: crate::system_actor::npc_tactical_state_types::ExtendedNpcEntity,
    pub weapon_rt: crate::system_actor::npc_tactical_state_types::ExtendedNpcWeaponRuntime,
    pub target_id: BallId,
    pub target_radius: f64,
    pub dist: f64,
    pub target_sig_radii: Arc<HashMap<BallId, f64>>,
    pub is_capital_target: bool,
    pub sleeper_sentry_can_fire: bool,
    pub edencom_meta:
        Option<Arc<crate::system_actor::npc_tactical_state_types::EdencomHostilityMeta>>,
    pub destroyed_in_call: HashSet<BallId>,
    pub target_already_scrammed: bool,
}

/// Result payload returned by [`super::SystemCommand::ExecuteExtendedNpcAttack`] (`#1342`).
#[derive(Debug, Clone)]
pub struct ExtendedNpcAttackActorOutput {
    pub npc: crate::system_actor::npc_tactical_state_types::ExtendedNpcEntity,
    pub weapon_rt: crate::system_actor::npc_tactical_state_types::ExtendedNpcWeaponRuntime,
    pub destroyed_in_tick: Vec<(BallId, BallId, Ball)>,
    pub homefront_damage_events: Vec<(BallId, BallId, f64)>,
    pub scrammed_target: bool,
    pub did_aggress: bool,
}

/// Request payload for [`super::SystemCommand::ReconnectLiveShipInSpace`] (`#1342`, `plan:SP-6`).
#[derive(Debug, Clone)]
pub struct ReconnectLiveShipRequest {
    pub ship_id: BallId,
    pub char_id: CharacterId,
    pub pre_warp_eligible: bool,
    pub pre_warp_pos_opt: Option<[f64; 3]>,
    pub warp_speed: f64,
    pub keep_client_warp: bool,
}

/// Request payload for [`super::SystemCommand::SpawnReconnectedShipInSpace`] (`#1342`, `plan:SP-6`).
#[derive(Debug, Clone)]
pub struct SpawnReconnectedShipRequest {
    pub ball: Ball,
    pub combat_state: CombatState,
    pub slim_meta: SlimItemMeta,
    pub char_id: CharacterId,
    pub pre_warp_eligible: bool,
    pub pre_warp_pos_opt: Option<[f64; 3]>,
    pub effective_warp_speed: f64,
    pub resume_client_warp: bool,
}

/// Request payload for [`super::SystemCommand::StepLogiSoakCycle`] (`#1342`, `G3s-2b`).
#[derive(Debug, Clone)]
pub struct LogiSoakCycleActorInput {
    pub expected_soak_id: u64,
    pub eligible_npcs: Vec<BallId>,
    pub live_ids: Vec<BallId>,
    pub target_ship_id: BallId,
    pub orbit_range_m: f64,
    pub shield_total: f64,
    pub armor_total: f64,
    pub mod_type_ids: [u32; 2],
    pub fx_duration_ms: f64,
    pub fx_parity: u8,
    pub wire_dbuffs: Vec<(i64, f64, i64)>,
    pub cycle_tick: u64,
    pub cycle_unix: u64,
}

/// Request payload for [`super::SystemCommand::StepDeadwarps`] (`G3s-2b`, `#1541`).
#[derive(Debug, Clone)]
pub struct StepDeadwarpsActorInput {
    /// `(ship_id, expected_deadwarp_id, reached_anchor_unix)`
    pub to_delay: Vec<(BallId, u64, u64)>,
    /// `(ship_id, expected_deadwarp_id, char_id, curr_pos, origin, warp_speed_au_s)`
    pub launch_returns: Vec<(BallId, u64, CharacterId, DVec3, DVec3, f64)>,
    /// `(ship_id, expected_deadwarp_id, expected_phase, arrived_pos)`
    pub to_remove: Vec<(
        BallId,
        u64,
        crate::system_actor::actor_state_types::DeadwarpPhase,
        Option<[f64; 3]>,
    )>,
}

/// Outcome returned by [`super::SystemCommand::StepDeadwarps`] (`G3s-2b`, `#1541`).
#[derive(Debug, Clone, Default)]
pub struct StepDeadwarpsActorOutput {
    pub returned_ok: Vec<BallId>,
    pub failed_returns: Vec<BallId>,
    pub committed_arrivals: Vec<(BallId, [f64; 3])>,
    pub applied: bool,
}

pub type CharacterId = i64;
pub type ItemId = i64;
pub type TypeId = u32;
pub type NpcDeathFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
pub type NpcDeathHook = Arc<dyn Fn(SolarSystemId, BallId, Option<CharacterId>) -> NpcDeathFuture + Send + Sync>;
pub type ModuleDeactivationHook = Arc<dyn Fn(SolarSystemId, CharacterId, &ActiveModuleCycle) + Send + Sync>;
pub type ModuleDeactivationPostUnlockHook = Arc<
    dyn Fn(SolarSystemId, CharacterId, ActiveModuleCycle, super::ModuleEwarFlushSnapshot)
        + Send
        + Sync,
>;
pub type PairedModuleDeactivationPostUnlockHook =
    (ModuleDeactivationHook, ModuleDeactivationPostUnlockHook);
pub type TargetLockCompletedHook = Arc<dyn Fn(CharacterId, BallId) + Send + Sync>;
pub type SystemStepFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;
pub type SystemStepHook =
    Arc<dyn Fn(SolarSystemId, f64, Vec<(BallId, Option<CharacterId>)>) -> SystemStepFuture + Send + Sync>;
pub(crate) type PostUnlockHookAction = Box<dyn FnOnce() + Send>;

/// World-sim callback handling deployable-specific damage inside `system_actor` (`#1681`, `#1682`).
pub(crate) type HandleBallDamageInActorCollectingFn = fn(
    &Option<Arc<eve_db::WorldRepository>>,
    &Option<Arc<SdeRegistry>>,
    SolarSystemId,
    BallId,
    DamageVector,
    &mut eve_destiny::Ballpark,
    u64,
    Option<(&mut HashMap<BallId, (u64, u64)>, u64)>,
    &mut super::post_unlock::PostUnlockOps,
) -> Option<(f64, bool, Option<Ball>)>;

/// World-sim runtime hooks injected into `system_actor` via `SdeRegistry` during
/// `ServerContext` initialization (`#1681`, `#1682`).
#[derive(Clone, Copy)]
pub(crate) struct SystemActorHooks {
    /// Deployable damage handler invoked before generic ballpark damage application.
    pub(crate) handle_ball_damage_in_actor_collecting: HandleBallDamageInActorCollectingFn,
}

/// Registers world-sim `system_actor` hooks onto `sde` during `ServerContext` initialization.
pub(crate) fn register_system_actor_hooks(sde: &SdeRegistry, hooks: SystemActorHooks) {
    sde.set_runtime_hook(hooks);
}

/// Returns the registered [`SystemActorHooks`] for `sde`, if installed.
pub(crate) fn try_system_actor_hooks(sde: &SdeRegistry) -> Option<Arc<SystemActorHooks>> {
    sde.get_runtime_hook::<SystemActorHooks>()
}

/// Invokes the injected deployable ball-damage hook when both `db_opt` and `sde_opt` are present
/// and [`SystemActorHooks`] has been installed on the [`SdeRegistry`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_deployable_ball_damage_via_hook(
    db_opt: &Option<Arc<eve_db::WorldRepository>>,
    sde_opt: &Option<Arc<SdeRegistry>>,
    solar_system_id: SolarSystemId,
    ball_id: BallId,
    damage: DamageVector,
    ballpark: &mut eve_destiny::Ballpark,
    now_unix: u64,
    depot_reinf_shadow: Option<(&mut HashMap<BallId, (u64, u64)>, u64)>,
    post_unlock: &mut super::post_unlock::PostUnlockOps,
) -> Option<(f64, bool, Option<Ball>)> {
    if db_opt.is_none() {
        return None;
    }
    let hooks = sde_opt.as_deref().and_then(try_system_actor_hooks)?;
    (hooks.handle_ball_damage_in_actor_collecting)(
        db_opt,
        sde_opt,
        solar_system_id,
        ball_id,
        damage,
        ballpark,
        now_unix,
        depot_reinf_shadow,
        post_unlock,
    )
}

/// World-sim callback restoring persisted space objects and mid-warp tracking when
/// activating a solar system actor (`#1681`, `#1682`).
pub(crate) type PopulatePersistedSpaceObjectsWithWarpsFn = fn(
    &mut eve_destiny::Ballpark,
    SolarSystemId,
    &SdeRegistry,
    &Arc<eve_db::WorldRepository>,
    &mut ActorWarpState,
) -> Vec<PendingAnchoringDisruptor>;

/// World-sim persistence hydration hooks injected into `system_actor` via [`SdeRegistry`]
/// during `ServerContext` initialization (`#1681`, `#1682`).
#[derive(Clone, Copy)]
pub(crate) struct SystemActorPersistenceHooks {
    /// Persisted space-object and mid-warp restoration handler invoked on actor activation.
    pub(crate) populate_persisted_space_objects_with_warps:
        PopulatePersistedSpaceObjectsWithWarpsFn,
}

/// Registers world-sim `system_actor` persistence hooks onto `sde` during `ServerContext` initialization.
pub(crate) fn register_system_actor_persistence_hooks(
    sde: &SdeRegistry,
    hooks: SystemActorPersistenceHooks,
) {
    sde.set_runtime_hook(hooks);
}

/// Returns the registered [`SystemActorPersistenceHooks`] for `sde`, if installed.
pub(crate) fn try_system_actor_persistence_hooks(
    sde: &SdeRegistry,
) -> Option<Arc<SystemActorPersistenceHooks>> {
    sde.get_runtime_hook::<SystemActorPersistenceHooks>()
}

/// Invokes the injected persisted space-object restoration hook when
/// [`SystemActorPersistenceHooks`] has been installed on `sde`, or returns an empty
/// pending-disruptor list for bare [`SdeRegistry`] instances without `ServerContext` wiring.
pub(crate) fn populate_persisted_space_objects_with_warps_via_hook(
    ballpark: &mut eve_destiny::Ballpark,
    solar_system_id: SolarSystemId,
    sde: &SdeRegistry,
    db: &Arc<eve_db::WorldRepository>,
    warp_state: &mut ActorWarpState,
) -> Vec<PendingAnchoringDisruptor> {
    let Some(hooks) = try_system_actor_persistence_hooks(sde) else {
        return Vec::new();
    };
    (hooks.populate_persisted_space_objects_with_warps)(
        ballpark,
        solar_system_id,
        sde,
        db,
        warp_state,
    )
}

/// DERIVED: Default active-entity + module-cycle load units per worker node before load-induced Time Dilation engages.
pub const DEFAULT_NODE_LOAD_TIDI_THRESHOLD: usize = 80;

/// DERIVED: Runtime worker-node assignment, fleet-fight reinforcement, and simulation clock rebase tracking
/// (`feat:serverops.node-balancing`, `feat:serverops.time-dilation`, `notify:DoSimClockRebase`).
/// Automatic load-induced TiDi is disabled by default (`auto_tidi_enabled = false`) and must be explicitly
/// enabled by operator/GM command (`set_auto_cluster_tidi_enabled`).
#[derive(Debug, Clone)]
pub struct ClusterNodeRegistry {
    /// DERIVED: Default general-purpose worker node pool (`[1, 2, 3, 4]`).
    pub worker_nodes: Vec<u32>,
    pub system_node_overrides: HashMap<SolarSystemId, u32>,
    /// Dedicated reinforced nodes (`node_id -> exclusive solar_system_id`).
    pub reinforced_nodes: HashMap<u32, SolarSystemId>,
    /// Explicit GM/operator Time Dilation overrides (`solar_system_id -> factor`).
    pub manual_tidi_overrides: HashMap<SolarSystemId, f64>,
    /// Last emitted authoritative destiny `(anchor_wall_ft, anchor_sim_ft, tidi_factor)` per system.
    pub sim_clock_anchoring: HashMap<SolarSystemId, (i64, i64, f64)>,
    /// Systems that experienced genuine TiDi (`< 1.0`) or physics overrun dilation (excludes pure
    /// `1.0x` clock-offset anchors so module reactivation delays advance across `ctx.advance_secs`, `#1196`).
    pub tidi_history_systems: std::collections::HashSet<SolarSystemId>,
    /// Preserved per-character continuous jump clock `(solar_system_id, anchor_wall_ft, anchor_sim_ft, tidi_factor)` across TiDi jumps (`#1080`).
    pub character_jump_clocks: HashMap<i64, (SolarSystemId, i64, i64, f64)>,
    pub node_load_tidi_threshold: usize,
    pub next_dedicated_node_id: u32,
    pub auto_tidi_enabled: bool,
    /// Per-system latency-driven TiDi autoscaler master enable (`true` by default per `#1081`).
    pub latency_auto_tidi_enabled: bool,
    /// Per-system latency autoscaler state machines (`#1081`).
    pub system_tidi_autoscalers: HashMap<SolarSystemId, crate::system_actor::tidi_autoscaler::SystemTidiAutoscaler>,
    /// Monotonic rebase generation per system incremented on each emitted `DoSimClockRebase`.
    pub rebase_generation_by_system: HashMap<SolarSystemId, u64>,
    /// Last `(solar_system_id, rebase_generation)` delivered to a character (`DoSimClockRebase` once per entry/change).
    pub char_rebased_system_gen: HashMap<i64, (SolarSystemId, u64)>,
    /// Last monotonic sim FILETIME stamp emitted on space activation/FX per system (preserved across `0.5 -> 1.0`).
    pub last_sim_activation_ft_by_system: HashMap<SolarSystemId, i64>,
    pub scheduled_downtime_enabled: bool,
}

impl Default for ClusterNodeRegistry {
    fn default() -> Self {
        Self {
            worker_nodes: vec![1, 2, 3, 4],
            system_node_overrides: HashMap::new(),
            reinforced_nodes: HashMap::new(),
            manual_tidi_overrides: HashMap::new(),
            sim_clock_anchoring: HashMap::new(),
            tidi_history_systems: std::collections::HashSet::new(),
            character_jump_clocks: HashMap::new(),
            node_load_tidi_threshold: DEFAULT_NODE_LOAD_TIDI_THRESHOLD,
            next_dedicated_node_id: 100,
            auto_tidi_enabled: false,
            latency_auto_tidi_enabled: true,
            system_tidi_autoscalers: HashMap::new(),
            rebase_generation_by_system: HashMap::new(),
            char_rebased_system_gen: HashMap::new(),
            last_sim_activation_ft_by_system: HashMap::new(),
            scheduled_downtime_enabled: true,
        }
    }
}

#[cfg(test)]
use super::{BallDamageFractions, SystemCommand, SystemView, TestAccessOp};

#[cfg(test)]
#[path = "types_tests.rs"]
mod types_tests;


