//! `eve-destiny` — EVE Online 1 Hz Space Simulation, Kinematics, Combat, EWAR, & CrimeWatch Engine ("Destiny").
//!
//! Implements:
//! - Deterministic sphere-kinematics (`Ballpark`), exponential velocity approach, align time,
//!   velocity-plane orbit trajectories, symmetric short/long warp kinematics, and all 13 `DSTBALL_*` modes (`0..=12`)
//! - Cloaking & `2,000m` proximity decloaking
//! - Target lock time & max target calculation (`#43`–`#45`)
//! - Turret ChanceToHit, hit quality $Q \in [0.5, 1.49]$, and $3.0\times$ wrecking shots (`#46`–`#49`)
//! - Missile damage application (`#50`–`#51`), Breacher Pod DoT (`#52`), Vorton Projector 4-bounce chain (`#53`),
//!   and Entropic Disintegrator spooling (`#54`)
//! - Shield / Armor / Structure damage propagation, wreck spawning, and CrimeWatch 2.0 / CONCORD response (`#132`–`#138`)

#![forbid(unsafe_code)]

pub use glam::DVec3;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod ballpark;
pub mod physics;
pub mod wire;
mod wire_batch;
pub use ballpark::is_hibernation_blocking_ball_components;
pub use physics::{combat, is_warp_finishing_within, is_warp_finishing_within_1s};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod ballpark_lifecycle_tests;
#[cfg(test)]
mod physics_combat_collision_tests;
#[cfg(test)]
mod mutation_math_and_grid_tests;
#[cfg(test)]
mod ballpark_deep_extra_unit_tests;
#[cfg(test)]
mod physics_wire_deep_extra_unit_tests;
#[cfg(test)]
mod navigation_and_bumping_edge_tests;
#[cfg(test)]
mod physics_math_and_warp_edge_tests;

pub type BallId = i64;

/// 1 Astronomical Unit in meters (exact EVE constant).
pub const AU_METERS: f64 = 149_597_870_700.0;

/// Standard EVE V24 grid bubble radius in meters (`8,000 km` = `8,000,000 m`).
pub const BUBBLE_RADIUS_METERS: f64 = 8_000_000.0;

/// Bubble transition threshold in meters (`10,000 km` = `10,000,000 m`, `SP-3`).
pub const BUBBLE_TRANSITION_THRESHOLD_METERS: f64 = 10_000_000.0;

/// Proximity decloak distance in meters (`2,000m` surface-to-surface).
pub const DECLOAK_DISTANCE_METERS: f64 = 2_000.0;

/// Cosine similarity threshold (`cos >= 0.9998`, ~1.15 deg) for coalescing near-duplicate `CmdGotoDirection`.
pub const DESTINY_GOTO_DUPLICATE_COSINE_THRESHOLD: f64 = 0.9998;

/// Explicit phase inside a `MovementMode::Warp` trajectory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WarpPhase {
    /// Accelerating sub-warp until velocity reaches 75% of `max_velocity` along the warp vector.
    Aligning,
    /// Exponential warp acceleration ($k_a = k_{\text{warp}}$) up to $v_{\text{peak}}$.
    Accelerating,
    /// Constant-speed cruise at $v_{\text{peak}} = v_{\text{cruise}}$ (only reached on long warps).
    Cruising,
    /// Exponential deceleration ($k_d = \min(k_{\text{warp}} / 3, 2.0)\text{ s}^{-1}$) down to sub-warp dropout speed.
    Decelerating,
}

/// EVE Destiny movement modes (`dstBallMode` `0..=12`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MovementMode {
    GotoDirection {
        direction: DVec3,
    },
    Follow {
        target_id: BallId,
        range: f64,
    },
    Stop,
    Warp {
        origin: DVec3,
        destination: DVec3,
        warp_speed_au_s: f64,
        total_distance: f64,
        phase: WarpPhase,
        elapsed_warp_time: f64,
    },
    Orbit {
        target_id: BallId,
        range: f64,
    },
    Missile {
        target_id: BallId,
    },
    Mushroom,
    Boid,
    Troll,
    Miniball,
    Field,
    Rigid,
    Formation,
}

    impl MovementMode {
    pub fn new_warp(origin: DVec3, destination: DVec3, warp_speed_au_s: f64) -> Self {
        let total_distance = (destination - origin).length();
        Self::Warp {
            origin,
            destination,
            warp_speed_au_s,
            total_distance,
            phase: WarpPhase::Aligning,
            elapsed_warp_time: 0.0,
        }
    }
}

/// State for a `DSTBALL_MUSHROOM` (`MovementMode::Mushroom`) expanding shockwave ball (`_destiny.so` `AddMushroom` / `Ballpark::Evolve`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MushroomState {
    /// Target maximum radius (`followRange` in `MUSHROOM_Struct`, `_destiny.so` `0x370c6`).
    pub max_radius: f64,
    /// Expansion duration in seconds (`unknown125` in `MUSHROOM_Struct`, `_destiny.so` `0x370d6`).
    pub duration_s: f64,
    /// Simulation tick at which the mushroom started (`effectStamp` in `MUSHROOM_Struct`, `_destiny.so` `0x370d2`).
    pub effect_stamp: u64,
    /// Owner entity ID (`ownerID` in `MUSHROOM_Struct`, `_destiny.so` `0x370e5`).
    pub owner_id: i64,
}

/// State for a `DSTBALL_TROLL` (`MovementMode::Troll`) free coasting ball that freezes into `DSTBALL_RIGID`
/// at `effect_stamp` (`_destiny.so` `SetBallTroll` `0x3cea0`, `Ballpark::Evolve` `0x2d103`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrollState {
    /// Simulation tick (`effectStamp` in `TROLL_Struct`) at which the troll ball becomes `MovementMode::Rigid`.
    pub effect_stamp: u64,
}

/// State for a `DSTBALL_MINIBALL` (`MovementMode::Miniball`) collision sub-sphere attached to a parent ball
/// (`_destiny.so` `AddMiniball` `0x36130`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MiniballState {
    /// Parent ball ID (`owner_id` at `+0x60` in `_destiny.so` `AddMiniball` `0x36243`).
    pub parent_id: BallId,
    /// Offset from the parent ball's center (`+0x120..+0x130` in `_destiny.so` `AddMiniball` `0x36222`).
    pub relative_offset: DVec3,
}

/// State for a `DSTBALL_FORMATION` (`MovementMode::Formation`) formation-following ball
/// (`_destiny.so` `FormationFollow` `0x37a90`, `Ballpark::Evolve` `0x275e5`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FormationState {
    /// Leader ball ID (`followID` in `FORMATION_Struct`, `_destiny.so` `0x37c0e`).
    pub leader_id: BallId,
    /// Slot offset `(right, up, forward)` in the leader's local heading basis (`_destiny.so` `0x27620..0x27739`).
    pub slot_offset: DVec3,
    /// Follow range parameter (`followRange` in `FORMATION_Struct`).
    pub follow_range: f64,
    /// Simulation tick stamp (`effectStamp` in `FORMATION_Struct`).
    pub effect_stamp: u64,
}

/// 4-channel damage vector (`EM`, `Thermal`, `Kinetic`, `Explosive`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct DamageVector {
    pub em: f64,
    pub thermal: f64,
    pub kinetic: f64,
    pub explosive: f64,
}

impl DamageVector {
    pub const fn new(em: f64, thermal: f64, kinetic: f64, explosive: f64) -> Self {
        Self {
            em,
            thermal,
            kinetic,
            explosive,
        }
    }

    pub fn total(&self) -> f64 {
        self.em + self.thermal + self.kinetic + self.explosive
    }

    pub fn scaled(&self, factor: f64) -> Self {
        Self {
            em: self.em * factor,
            thermal: self.thermal * factor,
            kinetic: self.kinetic * factor,
            explosive: self.explosive * factor,
        }
    }
}

/// Shield, Armor, and Structure HP & Resonance state for a combat-capable `Ball`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CombatState {
    pub shield_hp: f64,
    pub max_shield_hp: f64,
    pub armor_hp: f64,
    pub max_armor_hp: f64,
    pub structure_hp: f64,
    pub max_structure_hp: f64,
    /// Shield damage resonance `[EM, Thermal, Kinetic, Explosive]` (`1.0` = 0% resistance).
    pub shield_resonance: [f64; 4],
    /// Armor damage resonance `[EM, Thermal, Kinetic, Explosive]` (`1.0` = 0% resistance).
    pub armor_resonance: [f64; 4],
    /// Structure damage resonance `[EM, Thermal, Kinetic, Explosive]` (`1.0` = 0% resistance).
    pub structure_resonance: [f64; 4],
    #[serde(default = "default_recharge_time_ms")]
    pub shield_recharge_time_ms: f64,
    #[serde(default = "default_recharge_time_ms")]
    pub capacitor_recharge_time_ms: f64,
    pub capacitor: f64,
    pub max_capacitor: f64,
    pub signature_radius: f64,
    #[serde(default)]
    pub base_signature_radius: Option<f64>,
    pub is_cloaked: bool,
    pub is_tethered: bool,
    pub warp_scramble_strength: i32,
    pub warp_core_strength: i32,
    pub entropic_spool_cycles: u32,
    /// Active Breacher Pod DoT `(flat_dmg_per_sec, pct_max_hp_per_sec, remaining_ticks)`.
    pub active_breacher_dot: Option<(f64, f64, u32)>,
    /// Fractional second accumulator for Breacher Pod DoT `remaining_ticks` decay under sub-second TiDi steps (`BF-1169-02`).
    #[serde(default)]
    pub breacher_dot_tick_accum: f64,
    /// Remaining ticks of gate cloak invulnerability (SP-5).
    #[serde(default)]
    pub gate_cloak_remaining_ticks: u32,
    /// Remaining ticks of 30s station undock invulnerability (`feat:navigation.undock`).
    #[serde(default)]
    pub undock_invulnerable_remaining_ticks: u32,
    /// Remaining ticks of 10s post-warp exit invulnerability (`feat:navigation.warp-exit-invulnerability`, `SP-3`).
    #[serde(default)]
    pub warp_exit_invulnerable_remaining_ticks: u32,
    /// Synchronizes external action breaks (`AddModuleCycle` / `AddTargetLock` clearing `undock_invulnerable_remaining_ticks`)
    /// with `warp_exit_invulnerable_remaining_ticks` and `gate_cloak_remaining_ticks`.
    #[serde(default)]
    pub sync_invuln_with_undock_timer: bool,
    #[serde(default)]
    pub is_interdiction_nullified: bool,
    /// True when the ship/NPC is immune to Stasis Webifiers (`feat:pve.insurgency-ice-heist`).
    #[serde(default)]
    pub is_web_immune: bool,
    /// Remaining seconds of active ECM jam suppression (`feat:modules.ecm`, `DG-5`).
    #[serde(default)]
    pub ecm_jammed_remaining_s: f64,
    #[serde(default)]
    pub ecm_jammed_by: Vec<BallId>,
    /// True when an active Warp Scrambler or Scripted HIC WDFG disables MWD and MJD (`feat:modules.warp-disruptor`, `feat:modules.warp-disruption-field`).
    #[serde(default)]
    pub is_mwd_mjd_disabled: bool,
    /// True when remote assistance is disallowed, e.g. active unscripted HIC WDFG (`disallowAssistance` attr 854).
    #[serde(default)]
    pub disallow_assistance: bool,
    /// True when an active Covert Ops Cloaking Device II (`11578`) allows warping while cloaked (`feat:modules.covert-ops-cloak`).
    #[serde(default)]
    pub is_covert_cloak: bool,
    /// Remaining seconds of the 15-minute (`900 s`) Cloak Stabilization timer (`3118`, `feat:modules.cloak-stabilization-timer`).
    #[serde(default)]
    pub cloak_stabilization_remaining_s: f64,
    /// Remaining seconds of post-decloak sensor recalibration targeting delay (`560`, `feat:modules.cloak-prototype`, `feat:modules.covert-ops-cloak`).
    #[serde(default)]
    pub decloak_targeting_delay_remaining_s: f64,
    /// Configured sensor recalibration targeting delay in seconds for the currently active cloak (`560`).
    #[serde(default)]
    pub cloak_configured_targeting_delay_s: f64,
    /// Original uncloaked / unboosted / unpenalized baselines populated when entering space or updating fitting/skills (`#584`).
    #[serde(default)]
    pub base_max_velocity: Option<f64>,
    #[serde(default)]
    pub base_mass: Option<f64>,
    #[serde(default)]
    pub base_inertia: Option<f64>,
    #[serde(default)]
    pub base_shield_resonance: Option<[f64; 4]>,
    #[serde(default)]
    pub base_armor_resonance: Option<[f64; 4]>,
    #[serde(default)]
    pub base_structure_resonance: Option<[f64; 4]>,
    #[serde(default)]
    pub base_max_shield_hp: Option<f64>,
    #[serde(default)]
    pub base_max_armor_hp: Option<f64>,
    #[serde(default)]
    pub base_max_structure_hp: Option<f64>,
    #[serde(default)]
    pub base_max_capacitor: Option<f64>,
    #[serde(default)]
    pub base_capacitor_recharge_time_ms: Option<f64>,
    /// Declarative active cloak velocity multiplier (e.g. `0.25` for `-75%`, `0.0` for gate cloak, `None` when uncloaked).
    #[serde(default)]
    pub cloak_velocity_multiplier: Option<f64>,
    /// Remaining seconds of Micro Jump Field Generator (`37479`) spool-up (`feat:modules.micro-jump-field-generator`).
    #[serde(default)]
    pub mjfg_spool_remaining_s: f64,
    /// Declarative active MJFG `+150%` (`2.5`) signature bloom multiplier (`None` when not spooling).
    #[serde(default)]
    pub mjfg_sig_multiplier: Option<f64>,
    /// Declarative Target Painter / projected signature bloom multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub tp_sig_multiplier: Option<f64>,
    /// Declarative external ability/phenomena velocity multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub external_velocity_multiplier: Option<f64>,
    /// Declarative external ability/phenomena signature multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub external_sig_multiplier: Option<f64>,
    /// Declarative external phenomena inertia multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub external_inertia_multiplier: Option<f64>,
    /// Declarative Abyssal spatial cloud velocity multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub cloud_velocity_multiplier: Option<f64>,
    /// Declarative Abyssal spatial cloud signature radius multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub cloud_sig_multiplier: Option<f64>,
    /// Declarative Abyssal spatial cloud inertia multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub cloud_inertia_multiplier: Option<f64>,
    /// Declarative Abyssal spatial cloud capacitor recharge multiplier (`None` -> `1.0`).
    #[serde(default)]
    pub cloud_cap_recharge_multiplier: Option<f64>,
    /// Declarative CRAB Beacon interference resonance multiplier (`None` -> `1.0`, `0.90` when linked).
    #[serde(default)]
    pub crab_resonance_multiplier: Option<f64>,
    /// Declarative fallback Wormhole Pulsar max shield multiplier.
    #[serde(default)]
    pub env_max_shield_multiplier: Option<f64>,
    /// Declarative fallback Wormhole Wolf-Rayet max armor multiplier.
    #[serde(default)]
    pub env_max_armor_multiplier: Option<f64>,
    /// Declarative fallback Wormhole Cataclysmic Variable max capacitor multiplier.
    #[serde(default)]
    pub env_max_cap_multiplier: Option<f64>,
    /// Declarative fallback Wormhole Pulsar / Wolf-Rayet signature multiplier.
    #[serde(default)]
    pub env_sig_multiplier: Option<f64>,
    /// True when an active self module (e.g. Bastion / Siege / Triage / Indy Core) immobilizes the hull.
    #[serde(default)]
    pub module_immobilized: bool,
    /// Aggregate self propulsion multiplier (`MWD` / `AB`), default `1.0`.
    #[serde(default = "default_one_f64")]
    pub prop_velocity_multiplier: f64,
    /// Aggregate self HIC WDFG velocity multiplier, default `1.0`.
    #[serde(default = "default_one_f64")]
    pub hic_velocity_multiplier: f64,
    /// Optional hard maximum velocity cap in m/s (e.g. Orbital Skyhook silo link `1_000.0` m/s).
    #[serde(default)]
    pub max_velocity_cap: Option<f64>,
    /// Aggregate stacking-penalized web / grappler / wubble velocity multiplier, default `1.0`.
    #[serde(default = "default_one_f64")]
    pub web_velocity_multiplier: f64,
    /// Aggregate active module mass multiplier (e.g. HIC infopoint / plate toggle), default `1.0`.
    #[serde(default = "default_one_f64")]
    pub module_mass_multiplier: f64,
    /// Aggregate active module flat mass addition (e.g. HIC heavy bubble mass addition), default `0.0`.
    #[serde(default)]
    pub module_mass_addition: f64,
    /// Aggregate active self module signature multiplier (e.g. HIC sig bloom), default `1.0`.
    #[serde(default = "default_one_f64")]
    pub module_sig_multiplier: f64,
    /// True while Assault Damage Control (`ADC`) is cycling (`0.25` all resonances).
    #[serde(default)]
    pub adc_active: bool,
    /// Active Emergency Hull Energizer (`CEHE`) structure resonance override while cycling.
    #[serde(default)]
    pub ehe_hull_resists: Option<[f64; 4]>,
    /// Active Reactive Armor Hardener (`RAH`) shifted armor resonance profile while cycling.
    #[serde(default)]
    pub rah_armor_resonance: Option<[f64; 4]>,
    /// Capacitor recorded on the previous 1 Hz step to detect MJFG activation on Command Destroyers.
    #[serde(default)]
    pub last_step_capacitor: Option<f64>,
    /// True when a Capital Micro Jump Field Generator (`83485`) is active on a Capital ship.
    #[serde(default)]
    pub is_capital_mjfg: bool,
    /// True during a disconnect emergency warp so warp bubbles do not block or catch logoff warps (`feat:navigation.warp-bubble-drag-and-catch`).
    #[serde(default)]
    pub is_emergency_warping: bool,
    /// Active turret tracking speed multiplier (e.g., Abyssal Multibody Tracking Pylon `1.8`).
    #[serde(default = "default_one_f64")]
    pub tracking_speed_multiplier: f64,
    /// Active local shield boost amount multiplier (e.g., Abyssal Filament Cloud `0.6`).
    #[serde(default = "default_one_f64")]
    pub shield_boost_multiplier: f64,
    /// Per-entity deterministic PRNG state (`OF-31`).
    #[serde(default = "default_combat_rng_state")]
    pub rng_state: u64,
    /// Remaining seconds of Disruptive Lance warp/jump/dock/tether suppression (`feat:modules.lance-doomsday-directional-geometry`).
    #[serde(default)]
    pub lance_disrupted_remaining_s: f64,
    /// Previous tick's `is_cloaked` state for grid observer transition diffing (`#871`).
    #[serde(default)]
    pub was_cloaked_last_tick: bool,
}

fn default_recharge_time_ms() -> f64 { 120_000.0 }
fn default_one_f64() -> f64 { 1.0 }
fn default_combat_rng_state() -> u64 { 0x9E37_79B9_7F4A_7C15 }

impl Default for CombatState {
    fn default() -> Self {
        Self {
            shield_hp: 450.0,
            max_shield_hp: 450.0,
            armor_hp: 450.0,
            max_armor_hp: 450.0,
            structure_hp: 350.0,
            max_structure_hp: 350.0,
            shield_resonance: [1.0, 1.0, 1.0, 1.0],
            armor_resonance: [1.0, 1.0, 1.0, 1.0],
            structure_resonance: [1.0, 1.0, 1.0, 1.0],
            shield_recharge_time_ms: 120_000.0,
            capacitor_recharge_time_ms: 120_000.0,
            capacitor: 250.0,
            max_capacitor: 250.0,
            signature_radius: 35.0,
            base_signature_radius: None,
            is_cloaked: false,
            is_tethered: false,
            warp_scramble_strength: 0,
            warp_core_strength: 1,
            entropic_spool_cycles: 0,
            active_breacher_dot: None,
            breacher_dot_tick_accum: 0.0,
            gate_cloak_remaining_ticks: 0,
            undock_invulnerable_remaining_ticks: 0,
            warp_exit_invulnerable_remaining_ticks: 0,
            sync_invuln_with_undock_timer: false,
            is_interdiction_nullified: false,
            is_web_immune: false,
            ecm_jammed_remaining_s: 0.0,
            ecm_jammed_by: Vec::new(),
            is_mwd_mjd_disabled: false,
            disallow_assistance: false,
            is_covert_cloak: false,
            cloak_stabilization_remaining_s: 0.0,
            decloak_targeting_delay_remaining_s: 0.0,
            cloak_configured_targeting_delay_s: 0.0,
            base_max_velocity: None,
            base_mass: None,
            base_inertia: None,
            base_shield_resonance: None,
            base_armor_resonance: None,
            base_structure_resonance: None,
            base_max_shield_hp: None,
            base_max_armor_hp: None,
            base_max_structure_hp: None,
            base_max_capacitor: None,
            base_capacitor_recharge_time_ms: None,
            cloak_velocity_multiplier: None,
            mjfg_spool_remaining_s: 0.0,
            mjfg_sig_multiplier: None,
            tp_sig_multiplier: None,
            external_velocity_multiplier: None,
            external_sig_multiplier: None,
            external_inertia_multiplier: None,
            cloud_velocity_multiplier: None,
            cloud_sig_multiplier: None,
            cloud_inertia_multiplier: None,
            cloud_cap_recharge_multiplier: None,
            crab_resonance_multiplier: None,
            env_max_shield_multiplier: None,
            env_max_armor_multiplier: None,
            env_max_cap_multiplier: None,
            env_sig_multiplier: None,
            module_immobilized: false,
            prop_velocity_multiplier: 1.0,
            hic_velocity_multiplier: 1.0,
            max_velocity_cap: None,
            web_velocity_multiplier: 1.0,
            module_mass_multiplier: 1.0,
            module_mass_addition: 0.0,
            module_sig_multiplier: 1.0,
            adc_active: false,
            ehe_hull_resists: None,
            rah_armor_resonance: None,
            last_step_capacitor: None,
            is_capital_mjfg: false,
            is_emergency_warping: false,
            tracking_speed_multiplier: 1.0,
            shield_boost_multiplier: 1.0,
            rng_state: default_combat_rng_state(),
            lance_disrupted_remaining_s: 0.0,
            was_cloaked_last_tick: false,
        }
    }
}

/// Unified read-only snapshot of a [`CombatState`]'s cloak and invulnerability timers.
///
/// Reconciles `gate_cloak_remaining_ticks`, `undock_invulnerable_remaining_ticks`,
/// `warp_exit_invulnerable_remaining_ticks`, `sync_invuln_with_undock_timer`, `is_cloaked`,
/// `is_covert_cloak`, and `is_tethered` into a single consistent view.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CombatProtectionSnapshot {
    pub is_cloaked: bool,
    pub is_covert_cloak: bool,
    pub is_tethered: bool,
    pub has_cloak_velocity_multiplier: bool,
    pub gate_cloak_remaining_ticks: u32,
    pub undock_invulnerable_remaining_ticks: u32,
    pub warp_exit_invulnerable_remaining_ticks: u32,
    pub sync_invuln_with_undock_timer: bool,
}

impl CombatProtectionSnapshot {
    /// Returns `true` when post-jump/post-session gate cloak is active and not yet synced off.
    pub fn has_gate_cloak(self) -> bool {
        if self.sync_invuln_with_undock_timer && self.undock_invulnerable_remaining_ticks == 0 {
            return false;
        }
        self.gate_cloak_remaining_ticks > 0
    }

    /// Returns `true` when any cloak state (gate cloak or active cloak module) is engaged.
    pub fn has_any_cloak(self) -> bool {
        if self.sync_invuln_with_undock_timer
            && self.undock_invulnerable_remaining_ticks == 0
            && self.gate_cloak_remaining_ticks > 0
        {
            return false;
        }
        self.is_cloaked || self.has_gate_cloak()
    }

    /// Returns `true` when an active module cloak (excluding gate cloak) is engaged.
    pub fn has_active_non_gate_cloak(self) -> bool {
        self.has_any_cloak() && !self.has_gate_cloak()
    }

    /// Returns `true` when non-gate cloak or residual cloak velocity dampening is active.
    pub fn has_active_non_gate_cloak_or_vel(self) -> bool {
        self.has_active_non_gate_cloak()
            || (!self.has_gate_cloak() && self.has_cloak_velocity_multiplier)
    }

    /// Returns `true` when an active Covert Ops cloak module is engaged (excluding gate cloak).
    pub fn has_active_covert_cloak(self) -> bool {
        self.has_active_non_gate_cloak() && self.is_covert_cloak
    }

    /// Returns `true` when an active non-covert cloak module is engaged (excluding gate cloak).
    pub fn has_active_non_covert_cloak(self) -> bool {
        self.has_active_non_gate_cloak() && !self.is_covert_cloak
    }

    /// Returns `true` when warp-exit invulnerability is active and not yet synced off.
    pub fn has_warp_exit_invuln(self) -> bool {
        if self.sync_invuln_with_undock_timer && self.undock_invulnerable_remaining_ticks == 0 {
            return false;
        }
        self.warp_exit_invulnerable_remaining_ticks > 0
    }

    /// Returns `true` when any form of invulnerability is active (tether, gate cloak, undock, or warp exit).
    pub fn is_invulnerable(self) -> bool {
        self.is_tethered
            || self.has_gate_cloak()
            || self.undock_invulnerable_remaining_ticks > 0
            || self.has_warp_exit_invuln()
    }

    /// Alias for callers checking whether damage/tackle protection is active.
    pub fn is_protected(self) -> bool {
        self.is_invulnerable()
    }

    /// Returns `true` when a targeted effect cannot reach this ball (cloaked or protected).
    pub fn blocks_targeted_effect(self) -> bool {
        self.has_any_cloak() || self.is_protected()
    }

    /// Returns `true` when an untargeted area effect cannot reach this ball (protected only).
    pub fn blocks_area_effect(self) -> bool {
        self.is_protected()
    }
}

impl CombatState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Captures any unset (`None`) immutable baselines from the current `ball` + `self` attributes (`#584`).
    pub fn capture_missing_baselines(&mut self, ball: &Ball) {
        if self.base_max_velocity.is_none()
            && ball.max_velocity > 0.0
            && !self.module_immobilized
        {
            self.base_max_velocity = Some(ball.max_velocity);
        }
        if self.base_mass.is_none() && ball.mass > 0.0 {
            self.base_mass = Some(ball.mass);
        }
        if self.base_inertia.is_none() && ball.inertia > 0.0 {
            self.base_inertia = Some(ball.inertia);
        }
        if self.base_signature_radius.is_none() && self.signature_radius > 0.0 {
            self.base_signature_radius = Some(self.signature_radius);
        }
        if self.base_shield_resonance.is_none() {
            self.base_shield_resonance = Some(self.shield_resonance);
        }
        if self.base_armor_resonance.is_none() {
            self.base_armor_resonance = Some(self.armor_resonance);
        }
        if self.base_structure_resonance.is_none() {
            self.base_structure_resonance = Some(self.structure_resonance);
        }
        if self.base_max_shield_hp.is_none() {
            self.base_max_shield_hp = Some(self.max_shield_hp);
        }
        if self.base_max_armor_hp.is_none() {
            self.base_max_armor_hp = Some(self.max_armor_hp);
        }
        if self.base_max_structure_hp.is_none() {
            self.base_max_structure_hp = Some(self.max_structure_hp);
        }
        if self.base_max_capacitor.is_none() {
            self.base_max_capacitor = Some(self.max_capacitor);
        }
        if self.base_capacitor_recharge_time_ms.is_none() {
            self.base_capacitor_recharge_time_ms = Some(self.capacitor_recharge_time_ms);
        }
    }

    /// Declaratively recomputes effective kinematics and combat attributes on `ball` and `self`
    /// from immutable baselines and currently active modifiers (`#584`).
    pub fn recompute_attributes(&mut self, ball: &mut Ball) {
        self.capture_missing_baselines(ball);

        let base_v = self.base_max_velocity.unwrap_or(ball.max_velocity);
        let env_v = self.external_velocity_multiplier.unwrap_or(1.0)
            * self.cloud_velocity_multiplier.unwrap_or(1.0);
        let self_v = if self.module_immobilized {
            0.0
        } else if let Some(cm) = self.cloak_velocity_multiplier {
            cm.max(0.0) * self.hic_velocity_multiplier
        } else {
            self.prop_velocity_multiplier * self.hic_velocity_multiplier
        };
        let raw_v = (base_v * env_v * self_v * self.web_velocity_multiplier).max(0.0);
        ball.max_velocity = match self.max_velocity_cap {
            Some(cap) => raw_v.min(cap.max(0.0)),
            None => raw_v,
        };

        let base_m = self.base_mass.unwrap_or(ball.mass);
        ball.mass = (base_m * self.module_mass_multiplier + self.module_mass_addition).max(1.0);

        let base_i = self.base_inertia.unwrap_or(ball.inertia);
        ball.inertia = (base_i
            * self.external_inertia_multiplier.unwrap_or(1.0)
            * self.cloud_inertia_multiplier.unwrap_or(1.0))
        .max(0.001);

        self.recompute_combat_attributes();
    }

    /// Declaratively recomputes `CombatState`-local attributes (signature radius, capacitor
    /// recharge, max HP/cap, and resistances) without requiring a `Ball` entry (`#584`).
    pub fn recompute_combat_attributes(&mut self) {
        if self.base_signature_radius.is_none() && self.signature_radius > 0.0 {
            self.base_signature_radius = Some(self.signature_radius);
        }
        if self.base_shield_resonance.is_none() {
            self.base_shield_resonance = Some(self.shield_resonance);
        }
        if self.base_armor_resonance.is_none() {
            self.base_armor_resonance = Some(self.armor_resonance);
        }
        if self.base_structure_resonance.is_none() {
            self.base_structure_resonance = Some(self.structure_resonance);
        }
        if self.base_max_shield_hp.is_none() {
            self.base_max_shield_hp = Some(self.max_shield_hp);
        }
        if self.base_max_armor_hp.is_none() {
            self.base_max_armor_hp = Some(self.max_armor_hp);
        }
        if self.base_max_structure_hp.is_none() {
            self.base_max_structure_hp = Some(self.max_structure_hp);
        }
        if self.base_max_capacitor.is_none() {
            self.base_max_capacitor = Some(self.max_capacitor);
        }
        if self.base_capacitor_recharge_time_ms.is_none() {
            self.base_capacitor_recharge_time_ms = Some(self.capacitor_recharge_time_ms);
        }

        let base_sig = self.base_signature_radius.unwrap_or(self.signature_radius);
        self.signature_radius = (base_sig
            * self.module_sig_multiplier
            * self.mjfg_sig_multiplier.unwrap_or(1.0)
            * self.tp_sig_multiplier.unwrap_or(1.0)
            * self.external_sig_multiplier.unwrap_or(1.0)
            * self.cloud_sig_multiplier.unwrap_or(1.0)
            * self.env_sig_multiplier.unwrap_or(1.0))
        .max(1.0);

        let base_cap_ms = self
            .base_capacitor_recharge_time_ms
            .unwrap_or(self.capacitor_recharge_time_ms);
        self.capacitor_recharge_time_ms = if base_cap_ms <= 0.0 {
            0.0
        } else {
            (base_cap_ms * self.cloud_cap_recharge_multiplier.unwrap_or(1.0)).max(1_000.0)
        };

        if let Some(base_ms) = self.base_max_shield_hp {
            self.max_shield_hp = (base_ms * self.env_max_shield_multiplier.unwrap_or(1.0)).max(0.0);
            self.shield_hp = self.shield_hp.min(self.max_shield_hp);
        }
        if let Some(base_ma) = self.base_max_armor_hp {
            self.max_armor_hp = (base_ma * self.env_max_armor_multiplier.unwrap_or(1.0)).max(0.0);
            self.armor_hp = self.armor_hp.min(self.max_armor_hp);
        }
        if let Some(base_mh) = self.base_max_structure_hp {
            self.max_structure_hp = base_mh.max(0.0);
            self.structure_hp = self.structure_hp.min(self.max_structure_hp);
        }
        if let Some(base_mc) = self.base_max_capacitor {
            self.max_capacitor = (base_mc * self.env_max_cap_multiplier.unwrap_or(1.0)).max(0.0);
            self.capacitor = self.capacitor.min(self.max_capacitor);
        }

        let mut sr = self.base_shield_resonance.unwrap_or(self.shield_resonance);
        let mut ar = self.base_armor_resonance.unwrap_or(self.armor_resonance);
        let mut hr = self.base_structure_resonance.unwrap_or(self.structure_resonance);

        if let Some(rah) = self.rah_armor_resonance {
            ar = rah;
        }
        if let Some(crab_m) = self.crab_resonance_multiplier {
            sr = sr.map(|r| (r * crab_m).clamp(0.01, 1.0));
            ar = ar.map(|r| (r * crab_m).clamp(0.01, 1.0));
            hr = hr.map(|r| (r * crab_m).clamp(0.01, 1.0));
        }
        if let Some(ehe) = self.ehe_hull_resists {
            hr = ehe;
        }
        if self.adc_active {
            sr = [0.25; 4];
            ar = [0.25; 4];
            hr = [0.25; 4];
        }
        self.shield_resonance = sr;
        self.armor_resonance = ar;
        self.structure_resonance = hr;
    }

    /// Mixes an entity/type seed with `0x9E37_79B9_7F4A_7C15` via SplitMix64, guaranteeing a non-zero `rng_state`.
    pub const fn seed_rng_from_u64(raw: u64) -> u64 {
        let mut z = raw.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let out = z ^ (z >> 31);
        if out == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            out
        }
    }

    pub fn set_interdiction_nullified(&mut self, nullified: bool) {
        self.is_interdiction_nullified = nullified;
    }

    pub fn is_warp_scrambled(&self) -> bool {
        self.warp_core_strength < 0
            || (self.warp_scramble_strength > 0
                && self.warp_scramble_strength >= self.warp_core_strength)
    }

    /// Reconciles external module activation or target lock initiation that cleared `undock_invulnerable_remaining_ticks`.
    /// Returns a consistent protection snapshot across all cloak and invulnerability fields.
    pub fn protection_snapshot(&self) -> CombatProtectionSnapshot {
        CombatProtectionSnapshot {
            is_cloaked: self.is_cloaked,
            is_covert_cloak: self.is_covert_cloak,
            is_tethered: self.is_tethered,
            has_cloak_velocity_multiplier: self.cloak_velocity_multiplier.is_some(),
            gate_cloak_remaining_ticks: self.gate_cloak_remaining_ticks,
            undock_invulnerable_remaining_ticks: self.undock_invulnerable_remaining_ticks,
            warp_exit_invulnerable_remaining_ticks: self.warp_exit_invulnerable_remaining_ticks,
            sync_invuln_with_undock_timer: self.sync_invuln_with_undock_timer,
        }
    }

    /// Returns `true` when post-jump/post-session gate cloak is active and not synced off.
    pub fn has_gate_cloak(&self) -> bool {
        self.protection_snapshot().has_gate_cloak()
    }

    /// Returns `true` when any cloak state (gate cloak or active module cloak) is active.
    pub fn has_any_cloak(&self) -> bool {
        self.protection_snapshot().has_any_cloak()
    }

    /// Returns `true` when an active module cloak (excluding gate cloak) is engaged.
    pub fn has_active_non_gate_cloak(&self) -> bool {
        self.protection_snapshot().has_active_non_gate_cloak()
    }

    /// Returns `true` when an active Covert Ops cloak module is engaged (excluding gate cloak).
    pub fn has_active_covert_cloak(&self) -> bool {
        self.protection_snapshot().has_active_covert_cloak()
    }

    /// Returns `true` when an active non-covert cloak module is engaged (excluding gate cloak).
    pub fn has_active_non_covert_cloak(&self) -> bool {
        self.protection_snapshot().has_active_non_covert_cloak()
    }

    /// Returns `true` when tether, gate cloak, undock, or warp-exit invulnerability is active.
    pub fn is_protected(&self) -> bool {
        self.protection_snapshot().is_protected()
    }

    /// Returns `true` when a targeted effect cannot reach this ball (cloaked or protected).
    pub fn blocks_targeted_effect(&self) -> bool {
        self.protection_snapshot().blocks_targeted_effect()
    }

    /// Returns `true` when an untargeted area effect cannot reach this ball (protected only).
    pub fn blocks_area_effect(&self) -> bool {
        self.protection_snapshot().blocks_area_effect()
    }

    /// Initializes synchronized gate cloak and session-change invulnerability timers after jump/gate transit.
    pub fn apply_jump_cloak_and_invuln_timers(&mut self, ticks: u32) {
        self.is_cloaked = ticks > 0;
        self.gate_cloak_remaining_ticks = ticks;
        self.undock_invulnerable_remaining_ticks = ticks;
        self.warp_exit_invulnerable_remaining_ticks = 0;
        self.sync_invuln_with_undock_timer = ticks > 0;
    }

    /// Clears synchronized action-breakable protection timers (gate cloak, undock invuln, warp-exit invuln),
    /// returning `(gate_cloak_broken, undock_invuln_cancelled)` while preserving active non-gate module cloaks.
    pub fn clear_action_invuln(&mut self) -> (bool, bool) {
        self.sync_action_breaks();
        let gate_cloak_broken = self.gate_cloak_remaining_ticks > 0;
        let undock_invuln_cancelled = self.undock_invulnerable_remaining_ticks > 0;
        if gate_cloak_broken {
            self.gate_cloak_remaining_ticks = 0;
            self.is_cloaked = false;
            self.cloak_velocity_multiplier = None;
        }
        self.undock_invulnerable_remaining_ticks = 0;
        self.warp_exit_invulnerable_remaining_ticks = 0;
        self.sync_invuln_with_undock_timer = false;
        (gate_cloak_broken, undock_invuln_cancelled)
    }

    /// Clears all cloak state (gate cloak, non-covert cloak, covert cloak) and velocity/stabilization timers.
    /// Returns `(was_gate_cloak, was_non_gate_cloak)`.
    pub fn clear_all_cloak_state(&mut self) -> (bool, bool) {
        self.sync_action_breaks();
        let was_gate = self.gate_cloak_remaining_ticks > 0;
        let was_non_gate = self.is_cloaked && !was_gate;
        self.is_cloaked = false;
        self.was_cloaked_last_tick = false;
        self.is_covert_cloak = false;
        self.gate_cloak_remaining_ticks = 0;
        self.cloak_velocity_multiplier = None;
        self.cloak_stabilization_remaining_s = 0.0;
        (was_gate, was_non_gate)
    }

    /// Synchronizes action-induced `undock_invulnerable_remaining_ticks == 0` breaks onto
    /// `warp_exit_invulnerable_remaining_ticks` and `gate_cloak_remaining_ticks` (`#1245`, `#1384`).
    pub fn sync_action_breaks(&mut self) {
        if self.sync_invuln_with_undock_timer && self.undock_invulnerable_remaining_ticks == 0 {
            self.warp_exit_invulnerable_remaining_ticks = 0;
            if self.gate_cloak_remaining_ticks > 0 {
                self.gate_cloak_remaining_ticks = 0;
                self.is_cloaked = false;
            }
            self.sync_invuln_with_undock_timer = false;
        }
    }

    /// Returns `true` if the ship is currently inside its 10s post-warp invulnerability window.
    pub fn is_warp_exit_invulnerable(&self) -> bool {
        self.protection_snapshot().has_warp_exit_invuln()
    }

    /// Returns `true` if the ship is currently invulnerable due to tether, gate cloak, undock, or post-warp invulnerability.
    pub fn is_invulnerable(&self) -> bool {
        self.protection_snapshot().is_invulnerable()
    }

    /// Applies a [`DamageVector`] through Shield -> Armor -> Structure layers using each layer's
    /// 4-channel `[EM, Thermal, Kinetic, Explosive]` resonance profile.
    /// Returns `(total_applied_damage, destroyed)`.
    pub fn apply_damage(&mut self, dmg: DamageVector) -> (f64, bool) {
        self.sync_action_breaks();
        if self.is_invulnerable() {
            return (0.0, false);
        }
        let mut rem_vec = DamageVector {
            em: dmg.em.max(0.0),
            thermal: dmg.thermal.max(0.0),
            kinetic: dmg.kinetic.max(0.0),
            explosive: dmg.explosive.max(0.0),
        };
        if rem_vec.total() <= 0.0 {
            return (0.0, self.structure_hp <= 1e-6);
        }

        let mut total_applied = 0.0;

        // 1. Shield layer
        if self.shield_hp > 0.0 && rem_vec.total() > 0.0 {
            let eff = rem_vec.em * self.shield_resonance[0]
                + rem_vec.thermal * self.shield_resonance[1]
                + rem_vec.kinetic * self.shield_resonance[2]
                + rem_vec.explosive * self.shield_resonance[3];
            if eff > 0.0 {
                if self.shield_hp >= eff {
                    self.shield_hp -= eff;
                    total_applied += eff;
                    rem_vec = DamageVector::default();
                } else {
                    let absorbed_fraction = (self.shield_hp / eff).clamp(0.0, 1.0);
                    total_applied += self.shield_hp;
                    self.shield_hp = 0.0;
                    rem_vec = rem_vec.scaled(1.0 - absorbed_fraction);
                }
            } else {
                rem_vec = DamageVector::default();
            }
        }

        // 2. Armor layer
        if self.armor_hp > 0.0 && rem_vec.total() > 0.0 {
            let eff = rem_vec.em * self.armor_resonance[0]
                + rem_vec.thermal * self.armor_resonance[1]
                + rem_vec.kinetic * self.armor_resonance[2]
                + rem_vec.explosive * self.armor_resonance[3];
            if eff > 0.0 {
                if self.armor_hp >= eff {
                    self.armor_hp -= eff;
                    total_applied += eff;
                    rem_vec = DamageVector::default();
                } else {
                    let absorbed_fraction = (self.armor_hp / eff).clamp(0.0, 1.0);
                    total_applied += self.armor_hp;
                    self.armor_hp = 0.0;
                    rem_vec = rem_vec.scaled(1.0 - absorbed_fraction);
                }
            } else {
                rem_vec = DamageVector::default();
            }
        }

        // 3. Structure layer
        if self.structure_hp > 0.0 && rem_vec.total() > 0.0 {
            let eff = rem_vec.em * self.structure_resonance[0]
                + rem_vec.thermal * self.structure_resonance[1]
                + rem_vec.kinetic * self.structure_resonance[2]
                + rem_vec.explosive * self.structure_resonance[3];
            if eff > 0.0 {
                let take = eff.min(self.structure_hp);
                self.structure_hp -= take;
                total_applied += take;
            }
        }

        let destroyed = self.structure_hp <= 1e-6;
        (total_applied, destroyed)
    }

    /// Applies resistance-ignoring true damage (e.g. Breacher Pod DoT) across Shield -> Armor -> Structure.
    /// Returns `(total_applied_damage, destroyed)`.
    pub fn apply_true_damage(&mut self, amount: f64) -> (f64, bool) {
        self.sync_action_breaks();
        if self.is_tethered
            || self.gate_cloak_remaining_ticks > 0
            || self.undock_invulnerable_remaining_ticks > 0
            || self.warp_exit_invulnerable_remaining_ticks > 0
        {
            return (0.0, false);
        }
        let mut rem = amount.max(0.0);
        if rem <= 0.0 {
            return (0.0, self.structure_hp <= 1e-6);
        }
        let mut total_applied = 0.0;
        if self.shield_hp > 0.0 && rem > 0.0 {
            let take = rem.min(self.shield_hp);
            self.shield_hp -= take;
            total_applied += take;
            rem -= take;
        }
        if self.armor_hp > 0.0 && rem > 0.0 {
            let take = rem.min(self.armor_hp);
            self.armor_hp -= take;
            total_applied += take;
            rem -= take;
        }
        if self.structure_hp > 0.0 && rem > 0.0 {
            let take = rem.min(self.structure_hp);
            self.structure_hp -= take;
            total_applied += take;
        }
        let destroyed = self.structure_hp <= 1e-6;
        (total_applied, destroyed)
    }
}

/// Physical & kinematic state of a single entity ("Ball") inside a solar system's `Ballpark`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ball {
    pub id: BallId,
    pub type_id: u32,
    pub position: DVec3,
    pub velocity: DVec3,
    pub max_velocity: f64,
    pub inertia: f64,
    pub mass: f64,
    pub radius: f64,
    pub speed_fraction: f64,
    pub mode: MovementMode,
}

impl Ball {
    /// Computes the ship's friction/alignment time constant $\tau = \frac{I \cdot M}{10^6}$ in seconds.
    #[inline]
    pub fn time_constant(&self) -> f64 {
        (self.inertia * self.mass) / 1_000_000.0
    }

    /// Computes the time in seconds required to reach 75% of max velocity from rest (warp align time):
    /// $$t_{\text{align}} = -\ln(0.25) \cdot \tau \approx 1.38629436 \cdot \tau$$
    #[inline]
    pub fn align_time_seconds(&self) -> f64 {
        -0.25_f64.ln() * self.time_constant()
    }

    /// Server 1 Hz tick count required to enter warp from rest (`ceil(align_time_seconds)`).
    #[inline]
    pub fn align_server_ticks(&self) -> u64 {
        self.align_time_seconds().ceil().max(1.0) as u64
    }

    /// Surface-to-surface distance in meters between `self` and `other` (`#1004`).
    #[inline]
    pub fn surface_distance(&self, other: &Ball) -> f64 {
        (self.position.distance(other.position) - self.radius.max(0.0) - other.radius.max(0.0))
            .max(0.0)
    }
}

/// High-level state synchronization events emitted by the `Ballpark` each 1 Hz server tick.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action")]
pub enum DestinyEvent {
    SetState {
        observer_ball_id: BallId,
    },
    AddBall {
        ball: Ball,
    },
    AddBalls2 {
        balls: Vec<Ball>,
    },
    RemoveBall {
        ball_id: BallId,
    },
    RemoveBalls {
        ball_ids: Vec<BallId>,
    },
    GotoDirection {
        ball_id: BallId,
        direction: [f64; 3],
    },
    Follow {
        ball_id: BallId,
        target_id: BallId,
        range: f64,
    },
    SetSpeedFraction {
        ball_id: BallId,
        fraction: f64,
    },
    Orbit {
        ball_id: BallId,
        target_id: BallId,
        range: f64,
    },
    Stop {
        ball_id: BallId,
    },
    WarpTo {
        ball_id: BallId,
        destination: [f64; 3],
        warp_speed_au_s: f64,
    },
    SetBallMassive {
        ball_id: BallId,
        is_massive: bool,
    },
    OnDamageStateChange {
        ball_id: BallId,
        shield_ratio: f64,
        armor_ratio: f64,
        structure_ratio: f64,
    },
    /// Wire action `TerminalPlayDestructionEffect(shipID, destructionEffectId)` (`michelle.pyj:1596`).
    /// `None` makes the client fall back to `destructionEffectType.EXPLOSION` (`michelle.pyj:1609`).
    TerminalExplosion {
        ball_id: BallId,
        destruction_effect_id: Option<i64>,
    },
    Collision {
        ball_a: BallId,
        ball_b: BallId,
    },
    OnTarget {
        mode: String,
        source_id: BallId,
        target_id: BallId,
    },
    TargetLockFailed {
        source_id: BallId,
        target_id: BallId,
    },
    OnActivatingWarp {
        ball_id: BallId,
    },
    OnDeactivatingWarp {
        ball_id: BallId,
    },
    OnSpecialFX {
        ball_id: BallId,
        module_id: Option<i64>,
        guid: String,
        is_active: bool,
    },
    /// Timed / targeted `OnSpecialFX` notification (e.g. stargate `effects.GateActivity`, `effects.JumpOut`, `effects.JumpIn`).
    OnSpecialFXTimed {
        ball_id: BallId,
        module_id: Option<i64>,
        target_id: Option<BallId>,
        guid: String,
        start: bool,
        is_active: bool,
        duration_ms: Option<f64>,
        repeat: Option<i64>,
        graphic_info: Option<Vec<i64>>,
    },
    CloakBall {
        ball_id: BallId,
        cloaked: u8,
    },
    GotoPoint {
        ball_id: BallId,
        point: [f64; 3],
    },
    OnClientControllerEvent {
        ball_id: BallId,
        target_id: Option<BallId>,
        event_name: String,
        value: i64,
        delay: Option<f64>,
    },
    OnDbuffUpdated {
        ball_id: BallId,
        dbuffs: Vec<(i64, f64, i64)>,
    },
    OnDotVictimUpdated {
        ball_id: BallId,
        flat_dps: f64,
        pct_dps: f64,
        remaining_ticks: u32,
        #[serde(default)]
        expiry_filetime: i64,
    },
    OnDroneStateChange {
        drone_id: BallId,
        owner_id: i64,
        controller_id: i64,
        activity_state: i64,
        type_id: u32,
        controller_owner_id: i64,
        target_id: Option<BallId>,
    },
    OnFleetDamageStateChange {
        ball_id: BallId,
        shield_ratio: f64,
        armor_ratio: f64,
        structure_ratio: f64,
    },
    OnShipStateUpdate {
        module_states: Vec<(i64, i64, u32, i64, f64, f64)>,
    },
    OnSlimItemChange {
        ball_id: BallId,
    },
    OnSovereigntyChanged {
        solar_system_id: u32,
        alliance_id: i64,
    },
    PackagedAction {
        actions_bytes: Vec<u8>,
    },
    SetBallFree {
        ball_id: BallId,
        is_free: bool,
    },
    SetBallHarmonic {
        ball_id: BallId,
        harmonic: i32,
    },
    SetBallInteractive {
        ball_id: BallId,
        is_interactive: bool,
    },
    SetBallRadius {
        ball_id: BallId,
        radius: f64,
    },
    SetMaxSpeed { ball_id: BallId, max_speed: f64 },
    SetBallPosition {
        ball_id: BallId,
        position: [f64; 3],
    },
    SetBallVelocity {
        ball_id: BallId,
        velocity: [f64; 3],
    },
    AddBalls {
        balls: Vec<Ball>,
    },
    OnAudioActivated,
    OnDroneControlLost {
        drone_id: BallId,
    },
    OnDroneStateChange2 {
        drone_id: BallId,
        owner_id: i64,
        controller_id: i64,
        activity_state: i64,
        type_id: u32,
        controller_owner_id: i64,
        target_id: Option<BallId>,
    },
    OnFleetStateChange {
        fleet_id: i64,
        member_id: i64,
        fleet_state: i64,
    },
    ScatterEwars {
        ball_id: BallId,
        effect_states: Vec<u8>,
    },
    SetControllerVariableOnBall {
        ball_id: BallId,
        var_name: String,
        value: i64,
    },
}

/// Combat target lock state (`#43`–`#45`, `DG-4`, `DG-5`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetLock {
    pub target_id: BallId,
    pub lock_time_ms: f64,
    pub remaining_lock_ms: f64,
    pub locked: bool,
    #[serde(default)]
    pub max_range_m: Option<f64>,
}

// parity: plan:SP-1, feat:navigation.celestials-balls, plan:SP-2, feat:navigation.bubbles-grid
// parity: plan:P-7, feat:navigation.destiny-updates

/// Metadata used to populate `foo.SlimItem` and `MassSector` in `SetState` and `AddBalls2` (`P-7`, `SP-1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SlimItemMeta {
    pub group_id: u32,
    pub category_id: u32,
    pub owner_id: i64,
    pub char_id: Option<i64>,
    pub corp_id: i64,
    pub alliance_id: i64,
    pub security_status: f64,
    pub is_cloaked: bool,
    #[serde(default)] pub skin_id: Option<u32>,
    #[serde(default)] pub skin_material_set_id: Option<u32>,
    #[serde(default)] pub jump_target: Option<(i64, u32)>,
    #[serde(default)] pub war_faction_id: Option<i64>,
    #[serde(default)] pub name: Option<String>,
    #[serde(default)] pub origin_system_owner_id: Option<i64>,
    #[serde(default)] pub dest_system_owner_id: Option<i64>,
    /// Launching attacker ship/structure ID for missile balls (`V24 missile.pyj`).
    #[serde(default)] pub source_ship_id: Option<i64>,
    /// Launcher module item IDs associated with this missile volley (`V24 missile.pyj`).
    #[serde(default)] pub launch_modules: Vec<i64>,
    /// Static orientation `[yaw_deg, pitch_deg, roll_deg]` in degrees (`dunRotation` on `foo.SlimItem`).
    #[serde(default)] pub dun_rotation: Option<[f64; 3]>,
}

impl Default for SlimItemMeta {
    fn default() -> Self {
        Self {
            group_id: 25,
            category_id: 6,
            owner_id: 1,
            char_id: None,
            corp_id: -1,
            alliance_id: -1,
            security_status: 0.0,
            is_cloaked: false,
            skin_id: None,
            skin_material_set_id: None,
            jump_target: None,
            war_faction_id: None,
            name: None,
            origin_system_owner_id: None,
            dest_system_owner_id: None,
            source_ship_id: None,
            launch_modules: Vec::new(),
            dun_rotation: None,
        }
    }
}

/// Maximum extent from a grid's original center when expanded by moving entities (`20,000 km`, `Grid.md:13`).
pub const MAX_GRID_EXTENT_METERS: f64 = 20_000_000.0;

/// Proximity threshold (`100 km`) to a grid wall at which non-warping dynamic balls trigger boundary expansion (`Grid.md:13`).
pub const GRID_WALL_EXPANSION_THRESHOLD_METERS: f64 = 100_000.0;

/// Shared spatial grid ("bubble") in a solar system (`SP-2`, `Grid.md`).
///
/// Grids are fixed in space (NOT relative to individual observers), have definite
/// boundaries ("grid walls") at `min_bounds..=max_bounds` (default `8,000 km` in each
/// cardinal direction from `center`, i.e., a `16,000 km` edge cube), and are
/// dynamically created, expanded, contracted, and deleted as dynamic entities move.
/// Two pre-existing grids never merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GridBubble {
    pub id: u64,
    pub center: DVec3,
    pub min_bounds: DVec3,
    pub max_bounds: DVec3,
    pub base_radius: f64,
    pub members: BTreeSet<BallId>,
}

impl GridBubble {
    pub fn new(id: u64, center: DVec3, radius: f64) -> Self {
        let half = DVec3::splat(radius);
        Self {
            id,
            center,
            min_bounds: center - half,
            max_bounds: center + half,
            base_radius: radius,
            members: BTreeSet::new(),
        }
    }

    /// Returns `true` if `pos` lies within this grid's fixed 3D boundaries (`min_bounds..=max_bounds`).
    #[inline]
    pub fn contains(&self, pos: DVec3) -> bool {
        pos.x >= self.min_bounds.x
            && pos.x <= self.max_bounds.x
            && pos.y >= self.min_bounds.y
            && pos.y <= self.max_bounds.y
            && pos.z >= self.min_bounds.z
            && pos.z <= self.max_bounds.z
    }

    /// Returns `true` if `[min_b, max_b]` overlaps this grid's 3D bounding box.
    #[inline]
    pub fn overlaps_bounds(&self, min_b: DVec3, max_b: DVec3) -> bool {
        self.min_bounds.x < max_b.x
            && self.max_bounds.x > min_b.x
            && self.min_bounds.y < max_b.y
            && self.max_bounds.y > min_b.y
            && self.min_bounds.z < max_b.z
            && self.max_bounds.z > min_b.z
    }
}

/// A warp disruption bubble in space (e.g. mobile warp disruptor, interdictor probe, or bubble field) (`SP-6`, `Z-3`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WarpBubble {
    pub id: BallId,
    pub position: DVec3,
    pub radius: f64,
}

impl WarpBubble {
    pub fn new(id: BallId, position: DVec3, radius: f64) -> Self {
        Self {
            id,
            position,
            radius: radius.max(1.0),
        }
    }

    /// Checks if a point is inside the bubble.
    pub fn contains(&self, point: DVec3) -> bool {
        self.position.distance(point) <= self.radius + 1e-3
    }

    /// Checks if a warp path from `origin` to `destination` intersects this bubble.
    /// If it does, returns the intercept point where the warp path enters the bubble perimeter.
    pub fn intercept_warp(&self, origin: DVec3, destination: DVec3) -> Option<DVec3> {
        let dir = destination - origin;
        let dist = dir.length();
        if dist < 1.0 {
            return None;
        }
        let dir_norm = dir / dist;

        // Vector from origin to bubble center
        let to_center = self.position - origin;
        let proj = to_center.dot(dir_norm);

        // Closest approach distance squared to bubble center
        let d2 = to_center.length_squared() - proj * proj;
        let r2 = self.radius * self.radius;
        if d2 > r2 {
            // Ray does not intersect sphere
            return None;
        }

        // Distance from closest point to sphere perimeter along ray
        let thc = (r2 - d2).max(0.0).sqrt();
        let t0 = proj - thc; // entry point along ray
        let t1 = proj + thc; // exit point along ray

        // Stop/catch bubble (within 500 km in front of destination) or drag bubble (within 500 km behind destination):
        // Check segment overlap of bubble chord [t0, t1] with [max(0, dist - 500_000.0), dist + 500_000.0].
        let win_start = (dist - 500_000.0).max(0.0);
        let win_end = dist + 500_000.0;
        if t1 < win_start || t0 > win_end {
            return None;
        }
        if t0 <= 0.0 && t1 >= 0.0 {
            return Some(origin);
        }
        if t0 > 0.0 {
            Some(origin + dir_norm * t0)
        } else {
            None
        }
    }
}

/// Manages warp disruption bubbles in a solar system / ballpark (`SP-6`, `Z-3`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WarpBubbleMgr {
    pub bubbles: BTreeMap<BallId, WarpBubble>,
}

impl WarpBubbleMgr {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_bubble(&mut self, bubble: WarpBubble) {
        self.bubbles.insert(bubble.id, bubble);
    }

    pub fn remove_bubble(&mut self, id: BallId) -> Option<WarpBubble> {
        self.bubbles.remove(&id)
    }

    pub fn is_scrambled_at(&self, position: DVec3) -> bool {
        self.bubbles.values().any(|b| b.contains(position))
    }

    /// Evaluates if a warp from `origin` to `destination` is intercepted by any bubble.
    /// Returns the earliest intercept point if any bubble intersects the warp path.
    pub fn check_interception(&self, origin: DVec3, destination: DVec3) -> Option<(BallId, DVec3)> {
        let mut earliest: Option<(BallId, DVec3, f64)> = None;

        for bubble in self.bubbles.values() {
            if let Some(intercept) = bubble.intercept_warp(origin, destination) {
                let dist = origin.distance(intercept);
                match &earliest {
                    Some((_, _, min_dist)) if dist >= *min_dist => {}
                    _ => {
                        earliest = Some((bubble.id, intercept, dist));
                    }
                }
            }
        }

        earliest.map(|(id, pos, _)| (id, pos))
    }
}

fn default_constellation_id() -> u32 {
    20_000_020
}

fn default_next_grid_id() -> u64 {
    1
}

/// Optional V24 `OnSpecialFX` 14-arg wire metadata stored sidecar on `Ballpark`.
#[derive(Debug, Clone, Default)]
pub struct SpecialFxWireMeta {
    pub module_type_id: Option<u32>,
    pub target_id: Option<BallId>,
    pub other_type_id: Option<u32>,
    pub is_offensive: bool,
    pub duration_ms: Option<f64>,
    pub repeat: Option<i64>,
}

/// Stargate activation state (`CLOSED = 0`, `ACTIVATING = 1`, `OPEN = 2`; `#1080`).
pub const STARGATE_ACTIVATION_STATE_CLOSED: i64 = 0;
pub const STARGATE_ACTIVATION_STATE_ACTIVATING: i64 = 1;
pub const STARGATE_ACTIVATION_STATE_OPEN: i64 = 2;

/// Authoritative stargate `ACTIVATING -> OPEN` transition length (`3,000 ms`, `#1080`).
pub const STARGATE_ACTIVATION_TRANSITION_MS: u64 = 3_000;

/// Per-stargate activation state tracked on `Ballpark` (`#1080`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StargateActivationState {
    pub activation_state: i64,
    /// Remaining transition milliseconds when advanced via `Ballpark::step(dt)`.
    pub transition_remaining_ms: u64,
    /// Optional epoch-millisecond deadline (`> now_ms` while `ACTIVATING`, `0` when settled).
    #[serde(default)]
    pub activation_transition_at_ms: u64,
}

impl Default for StargateActivationState {
    fn default() -> Self {
        Self {
            activation_state: STARGATE_ACTIVATION_STATE_OPEN,
            transition_remaining_ms: 0,
            activation_transition_at_ms: 0,
        }
    }
}

/// Represents a solar system's active space simulation instance (`Destiny.Ballpark`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ballpark {
    pub solar_system_id: u32,
    #[serde(default = "default_constellation_id")]
    pub constellation_id: u32,
    pub current_tick: u64,
    pub bubble_radius_meters: f64,
    pub balls: BTreeMap<BallId, Ball>,
    pub combat_states: BTreeMap<BallId, CombatState>,
    pub pending_events: Vec<DestinyEvent>,
    #[serde(default)]
    pub static_ball_ids: BTreeSet<BallId>,
    #[serde(default)]
    pub non_free_ball_ids: BTreeSet<BallId>,
    #[serde(default)]
    pub ball_group_ids: BTreeMap<BallId, u32>,
    #[serde(default)]
    pub ball_slim_meta: BTreeMap<BallId, SlimItemMeta>,
    #[serde(default)]
    pub grids: BTreeMap<u64, GridBubble>,
    #[serde(default)]
    pub ball_grid_ids: BTreeMap<BallId, u64>,
    #[serde(default = "default_next_grid_id")]
    pub next_grid_id: u64,
    #[serde(default)]
    pub observer_events: BTreeMap<BallId, Vec<DestinyEvent>>,
    /// Per-observer events deferred until `deliver_tick <= self.current_tick` (`#1018`).
    #[serde(default)]
    pub scheduled_observer_events: Vec<(u64, BallId, DestinyEvent)>,
    /// Per-observer map of `target_ball_id -> last_add_tick` covering `AddBalls`/`AddBalls2`
    /// events queued or drained, so any `RemoveBalls` at `current_tick <= add_tick` is deferred
    /// past `add_tick` (`#933`).
    #[serde(skip, default)]
    pub(crate) observer_last_add_tick: BTreeMap<BallId, BTreeMap<BallId, u64>>,
    /// Observer ball IDs currently completing an in-space ship handoff whose incremental
    /// queue (`AddBalls2`) must be held for explicit `drain_observer_updates` rather than
    /// drained prematurely by background ticks or peer flushes (`#1018`, `H-2`).
    #[serde(default)]
    pub pending_handoff_observers: BTreeSet<BallId>,
    #[serde(default)]
    pub target_locks: BTreeMap<BallId, Vec<TargetLock>>,
    #[serde(default)]
    pub warp_bubble_mgr: WarpBubbleMgr,
    #[serde(default)]
    pub mushroom_states: BTreeMap<BallId, MushroomState>,
    #[serde(default)]
    pub troll_states: BTreeMap<BallId, TrollState>,
    #[serde(default)]
    pub miniball_states: BTreeMap<BallId, MiniballState>,
    #[serde(default)]
    pub formation_states: BTreeMap<BallId, FormationState>,
    #[serde(default)]
    pub ball_harmonics: BTreeMap<BallId, i32>,
    #[serde(default)]
    pub ball_interactive_overrides: BTreeMap<BallId, bool>,
    #[serde(default)]
    pub ball_wormhole_stages: BTreeMap<BallId, (i64, f64)>,
    #[serde(default)]
    pub stargate_activation_states: BTreeMap<BallId, StargateActivationState>,
    #[serde(skip, default)]
    pub active_wubble_multipliers: BTreeMap<BallId, f64>,
    #[serde(default)]
    pub sim_unix_secs: u64,
    /// When `Some`, only balls in this set accumulate per-observer event queues (`#868`).
    /// When `None`, every dynamic grid member accumulates an observer queue (default compatibility).
    #[serde(default)]
    pub registered_observers: Option<BTreeSet<BallId>>,
    /// Monotonically incremented whenever static balls are added, removed, or repositioned.
    #[serde(skip, default)]
    pub(crate) static_epoch: u64,
    /// Optional V24 `OnSpecialFX` 14-arg wire metadata keyed by `(ball_id, module_id, guid)`.
    #[serde(skip, default)]
    pub special_fx_meta: BTreeMap<(BallId, Option<i64>, String), SpecialFxWireMeta>,
    /// Deferred V24 `OnSpecialFX` metadata retained across `emit_tick..=emit_tick + 1` when
    /// a caster or target ball is removed while its `OnSpecialFX` event is still queued (`#1396`).
    #[serde(skip, default)]
    pub(crate) pending_pruned_fx_meta:
        BTreeMap<(BallId, Option<i64>, String), (u64, SpecialFxWireMeta)>,
    /// Live scene tick at which each dynamic ball was last acquired via `add_ball` or `AddBalls2` grid entry/decloak (`#1078`).
    #[serde(skip, default)]
    pub last_acquired_tick_by_ball: BTreeMap<BallId, u64>,
    /// Tracks elapsed simulation ticks spent in `WarpPhase::Aligning` per ball (`#1159`).
    #[serde(skip, default)]
    pub(crate) warp_align_ticks: BTreeMap<BallId, u32>,
    /// Tracks `current_tick` when a ball naturally transitioned from `WarpPhase::Aligning`
    /// into active warp (`Accelerating` / `Cruising`) so commands can apply 1-tick entry tolerance (`#1454`).
    #[serde(skip, default)]
    pub(crate) warp_accel_entered_tick: BTreeMap<BallId, u64>,
    /// Per-target active ECM jam source ownership keyed by target `BallId` (`#1310`).
    #[serde(default)]
    pub ecm_jam_sources: BTreeMap<BallId, EcmJamSources>,
    /// Per-ball Zarzakh gravity-hazard exposure state (`#1331`, `D-6`).
    #[serde(default)]
    pub zarzakh_tracking: BTreeMap<BallId, ZarzakhExposureState>,
    /// Fractional simulation seconds accumulated since the last `current_tick` increment (`#1169`).
    #[serde(skip, default)]
    pub sim_tick_accum: f64,
    /// Per-instance capital-ship group/type lookup derived from an [`eve_sde::SdeRegistry`] (`#1583`).
    #[serde(skip, default)]
    pub(crate) capital_ship_catalog: Option<std::sync::Arc<CapitalShipCatalog>>,
    /// Monotonic simulation step counter incremented once per positive `Ballpark::step` call (`#1078`, `RT-105`).
    #[serde(skip, default)]
    pub(crate) sim_step_seq: u64,
    /// `sim_step_seq` of the most recent owner `GotoDirection` echo queued or coalesced per ball (`#1078`, `RT-105`).
    #[serde(skip, default)]
    pub(crate) last_owner_goto_step_seq: BTreeMap<BallId, u64>,
}

/// Per-ball Zarzakh Jovian gravity-hazard exposure timer stored directly on [`Ballpark`] (`#1331`, `D-6`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZarzakhExposureState {
    /// Simulation tick (`ballpark.current_tick`) at which the next hull damage tick fires.
    pub next_damage_tick: u64,
    /// Number of ramping hazard damage ticks already applied during the current exposure window.
    pub ticks_applied: u32,
    /// Last `ballpark.current_tick` observed for this entity (used to pause timers during warp/invuln).
    pub last_seen_tick: u64,
    /// Last emitted deathzone UI state (`0` = safe/none, `1` = warning, `2` = active damage).
    #[serde(default)]
    pub ui_state: u8,
}

/// Per-target active ECM jam source ownership stored on [`Ballpark`] to avoid enlarging [`CombatState`] (`#1310`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EcmJamSources {
    /// Active per-module targeted ECM jams `(source_ball_id, module_id, remaining_s)`.
    pub module_jams: Vec<(BallId, i64, f64)>,
    /// Active non-module ECM jams (drones, fighters, bursts, structures): `(source_ball_id, remaining_s)`.
    pub external_jams: Vec<(Option<BallId>, f64)>,
}

/// Converts Unix epoch seconds to Windows FILETIME (`100ns` ticks since 1601-01-01 UTC).
#[inline]
pub fn unix_to_filetime(unix_secs: u64) -> i64 {
    (unix_secs as i64 + 11_644_473_600) * 10_000_000
}

/// Returns wall-clock Unix epoch seconds, or `0` if the system clock precedes the Unix epoch.
#[inline]
pub fn current_system_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Ballpark {
    /// Spawns a `DSTBALL_MUSHROOM` (`MovementMode::Mushroom`) expanding shockwave ball (`_destiny.so` `Ballpark::AddMushroom` `0x36fd0`).
    /// Starts at `radius = 0.0` with `velocity = DVec3::ZERO` and expands by $R(t) = R_{\max} (t / T)^{0.25}$ until expiring at $t \ge T$.
    pub fn add_mushroom_ball(&mut self, id: BallId, type_id: u32, position: DVec3, max_radius: f64, duration_s: f64, mass: f64, owner_id: i64) -> bool {
        if duration_s <= 0.0 || !duration_s.is_finite() || self.balls.contains_key(&id) {
            return false;
        }
        let ball = Ball {
            id,
            type_id,
            position,
            velocity: DVec3::ZERO,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: mass.max(1.0),
            radius: 0.0,
            speed_fraction: 0.0,
            mode: MovementMode::Mushroom,
        };
        self.mushroom_states.insert(
            id,
            MushroomState {
                max_radius: max_radius.max(0.0),
                duration_s,
                effect_stamp: self.current_tick,
                owner_id,
            },
        );
        let added = self.add_ball(ball);
        if let Some(meta) = self.ball_slim_meta.get_mut(&id) {
            meta.owner_id = owner_id;
        }
        added
    }

    /// Configures `ball_id` into `DSTBALL_TROLL` (`MovementMode::Troll`, `_destiny.so` `Ballpark::SetBallTroll` `0x3cea0`):
    /// a free sub-warp coasting ball (`speed_fraction = 0.0`) that freezes into `MovementMode::Rigid` after `duration_ticks`.
    pub fn set_ball_troll(&mut self, ball_id: BallId, duration_ticks: u64) -> Result<u64, String> {
        let Some(ball) = self.balls.get_mut(&ball_id) else {
            return Err(format!("Ball {ball_id} not found in ballpark"));
        };
        let effect_stamp = self.current_tick + duration_ticks.max(1);
        ball.mode = MovementMode::Troll;
        ball.speed_fraction = 0.0;
        self.static_ball_ids.remove(&ball_id);
        self.troll_states
            .insert(ball_id, TrollState { effect_stamp });
        Ok(effect_stamp)
    }

    /// Turns `DSTBALL_BOID` (`MovementMode::Boid`) mode on or off for `ball_id` (`_destiny.so` `Ballpark::SetBoid` `0x71870`).
    /// When `enabled` is `false`, transitions `ball_id` to `MovementMode::Stop` (`speed_fraction = 0.0`).
    pub fn set_boid(&mut self, ball_id: BallId, enabled: bool) -> Result<(), String> {
        if !self.balls.contains_key(&ball_id) {
            return Err(format!("Ball {ball_id} not found in ballpark"));
        }
        if enabled {
            if let Some(ball) = self.balls.get_mut(&ball_id) {
                ball.mode = MovementMode::Boid;
            }
            Ok(())
        } else {
            self.set_mode(ball_id, MovementMode::Stop)
        }
    }

    /// Attaches a `DSTBALL_MINIBALL` (`MovementMode::Miniball`) collision sub-sphere to `parent_id` at `relative_offset`
    /// (`_destiny.so` `Ballpark::AddMiniball` `0x36130`).
    pub fn add_miniball(
        &mut self,
        id: BallId,
        parent_id: BallId,
        relative_offset: DVec3,
        radius: f64,
    ) -> Result<(), String> {
        if radius <= 0.0 || !radius.is_finite() {
            return Err("Miniball radius must be positive".into());
        }
        if self.balls.contains_key(&id) {
            return Err(format!("Ball {id} already exists in ballpark"));
        }
        let Some((parent_pos, parent_vel, parent_mass, parent_type)) = self
            .balls
            .get(&parent_id)
            .map(|b| (b.position, b.velocity, b.mass, b.type_id))
        else {
            return Err(format!("Parent ball {parent_id} not found in ballpark"));
        };
        let ball = Ball {
            id,
            type_id: parent_type,
            position: parent_pos + relative_offset,
            velocity: parent_vel,
            max_velocity: 0.0,
            inertia: 1.0,
            mass: parent_mass.max(1.0),
            radius,
            speed_fraction: 0.0,
            mode: MovementMode::Miniball,
        };
        self.miniball_states.insert(
            id,
            MiniballState {
                parent_id,
                relative_offset,
            },
        );
        self.add_ball(ball);
        Ok(())
    }

    /// Places `ball_id` into `DSTBALL_FORMATION` (`MovementMode::Formation`) tracking `leader_id` at local `slot_offset`
    /// `(right, up, forward)` in the leader's heading basis (`_destiny.so` `Ballpark::FormationFollow` `0x37a90`).
    pub fn formation_follow(
        &mut self,
        ball_id: BallId,
        leader_id: BallId,
        slot_offset: DVec3,
        follow_range: f64,
    ) -> Result<(), String> {
        if ball_id == leader_id {
            return Err("Ball cannot formation-follow itself".into());
        }
        if !self.balls.contains_key(&leader_id) {
            return Err(format!("Leader ball {leader_id} not found in ballpark"));
        }
        let Some(ball) = self.balls.get_mut(&ball_id) else {
            return Err(format!("Ball {ball_id} not found in ballpark"));
        };
        ball.mode = MovementMode::Formation;
        if ball.speed_fraction <= 0.0 {
            ball.speed_fraction = 1.0;
        }
        self.formation_states.insert(
            ball_id,
            FormationState {
                leader_id,
                slot_offset,
                follow_range,
                effect_stamp: self.current_tick,
            },
        );
        Ok(())
    }

    /// Removes `ship_id` from space for docking into `station_id` while preserving any
    /// already-queued observer events for `ship_id`. The `OnDockingAccepted(itemID)` Macho
    /// notification is emitted separately by the server (`#1188`).
    pub fn accept_docking(&mut self, ship_id: BallId, station_id: BallId) -> Option<Ball> {
        let station_pos = self
            .balls
            .get(&station_id)
            .map(|b| b.position)
            .unwrap_or(DVec3::ZERO);
        self.accept_docking_at(ship_id, station_id, station_pos)
    }

    /// Removes `ship_id` from space for docking at `station_id` / `station_pos` while preserving
    /// any already-queued observer events for `ship_id` (`#1188`).
    pub fn accept_docking_at(
        &mut self,
        ship_id: BallId,
        station_id: BallId,
        station_pos: DVec3,
    ) -> Option<Ball> {
        let _ = (station_id, station_pos);
        self.remove_ball_preserving_observer_events(ship_id)
    }

    /// Updates `ball_id`'s force-field harmonic state and emits [`DestinyEvent::SetBallHarmonic`] (`destiny:SetBallHarmonic`).
    pub fn set_ball_harmonic(&mut self, ball_id: BallId, harmonic: i32) -> bool {
        if !self.balls.contains_key(&ball_id) {
            return false;
        }
        self.ball_harmonics.insert(ball_id, harmonic);
        self.emit_event(
            Some(ball_id),
            DestinyEvent::SetBallHarmonic { ball_id, harmonic },
        );
        true
    }

    /// Returns `true` if `ball_id` has `BALL_FLAG_IS_FREE` (mobile sub-warp/warp ball) rather than
    /// being a `Rigid` / `Field` static ball or a stationary pinned ball (`non_free_ball_ids`).
    pub fn is_ball_free(&self, ball_id: BallId) -> bool {
        if self.non_free_ball_ids.contains(&ball_id) || self.is_static_ball(ball_id) {
            return false;
        }
        !self
            .balls
            .get(&ball_id)
            .is_some_and(|b| matches!(b.mode, MovementMode::Rigid | MovementMode::Field))
    }

    /// Sets or clears `ball_id`'s pinned (`!BALL_FLAG_IS_FREE`) flag without emitting `SetBallFree`
    /// (for pre-spawn pinning so initial `AddBalls2` / `SetState` omits `BALL_FLAG_IS_FREE` directly).
    pub fn mark_ball_non_free(&mut self, ball_id: BallId, is_free: bool) {
        if is_free {
            self.non_free_ball_ids.remove(&ball_id);
        } else {
            self.non_free_ball_ids.insert(ball_id);
            if let Some(ball) = self.balls.get_mut(&ball_id) {
                ball.velocity = DVec3::ZERO;
                ball.speed_fraction = 0.0;
            }
        }
    }

    /// Updates `ball_id`'s free-movement flag and emits [`DestinyEvent::SetBallFree`] (`destiny:SetBallFree`).
    pub fn set_ball_free(&mut self, ball_id: BallId, is_free: bool) -> bool {
        let Some(ball) = self.balls.get_mut(&ball_id) else {
            return false;
        };
        if !is_free {
            ball.velocity = DVec3::ZERO;
            ball.speed_fraction = 0.0;
            ball.mode = MovementMode::Stop;
            self.non_free_ball_ids.insert(ball_id);
        } else {
            self.non_free_ball_ids.remove(&ball_id);
        }
        self.emit_event(
            Some(ball_id),
            DestinyEvent::SetBallFree { ball_id, is_free },
        );
        true
    }

    /// Updates `ball_id`'s interactive flag, records the override for future `AddBalls2`/`SetState`
    /// binary frames, and emits [`DestinyEvent::SetBallInteractive`] (`destiny:SetBallInteractive`).
    pub fn set_ball_interactive(&mut self, ball_id: BallId, is_interactive: bool) -> bool {
        if !self.balls.contains_key(&ball_id) {
            return false;
        }
        self.ball_interactive_overrides.insert(ball_id, is_interactive);
        self.emit_event(
            Some(ball_id),
            DestinyEvent::SetBallInteractive {
                ball_id,
                is_interactive,
            },
        );
        true
    }

    /// Packages a batch of inner [`DestinyEvent`]s into marshaled `DoDestinyUpdate` bytes and emits [`DestinyEvent::PackagedAction`] (`destiny:PackagedAction`).
    pub fn emit_packaged_actions(&mut self, ball_id: Option<BallId>, events: &[DestinyEvent]) {
        let inner = crate::wire::encode_destiny_updates(self.current_tick as u32, events, Some(self));
        let actions_bytes = eve_proto::marshal::encode(&inner);
        self.emit_event(ball_id, DestinyEvent::PackagedAction { actions_bytes });
    }

    /// Broadcasts a solar-system sovereignty change (`destiny:OnSovereigntyChanged`).
    pub fn set_sovereignty(&mut self, alliance_id: i64) {
        self.emit_event(
            None,
            DestinyEvent::OnSovereigntyChanged {
                solar_system_id: self.solar_system_id,
                alliance_id,
            },
        );
    }

    /// Emits a client scene controller event on `ball_id` (`destiny:OnClientControllerEvent`).
    pub fn emit_client_controller_event(
        &mut self,
        ball_id: BallId,
        target_id: Option<BallId>,
        event_name: impl Into<String>,
        value: i64,
        delay: Option<f64>,
    ) -> bool {
        if !self.balls.contains_key(&ball_id) {
            return false;
        }
        self.emit_event(
            Some(ball_id),
            DestinyEvent::OnClientControllerEvent {
                ball_id,
                target_id,
                event_name: event_name.into(),
                value,
                delay,
            },
        );
        true
    }

    /// Broadcasts module attribute state updates for `ship_id` (`destiny:OnShipStateUpdate`).
    pub fn update_ship_module_states(
        &mut self,
        ship_id: BallId,
        module_states: Vec<(i64, i64, u32, i64, f64, f64)>,
    ) -> bool {
        if !self.balls.contains_key(&ship_id) {
            return false;
        }
        self.emit_event(
            Some(ship_id),
            DestinyEvent::OnShipStateUpdate { module_states },
        );
        true
    }

    /// Updates dynamic dogma buffs on `ball_id` and emits [`DestinyEvent::OnDbuffUpdated`] (`destiny:OnDbuffUpdated`).
    pub fn update_dbuffs(&mut self, ball_id: BallId, dbuffs: Vec<(i64, f64, i64)>) -> bool {
        if !self.balls.contains_key(&ball_id) {
            return false;
        }
        self.emit_event(
            Some(ball_id),
            DestinyEvent::OnDbuffUpdated { ball_id, dbuffs },
        );
        true
    }

    /// Returns the ballpark simulation clock in Unix seconds, falling back to the host wall clock when unset.
    #[inline]
    pub fn effective_unix_secs(&self) -> u64 {
        if self.sim_unix_secs > 0 {
            self.sim_unix_secs
        } else {
            current_system_unix_secs()
        }
    }

    /// Monotonic counter incremented when static balls are added, removed, or moved.
    #[inline]
    pub fn static_epoch(&self) -> u64 {
        self.static_epoch
    }

    /// Applies or updates a Breacher Pod DoT on `ball_id` and emits [`DestinyEvent::OnDotVictimUpdated`] (`destiny:OnDotVictimUpdated`).
    pub fn apply_breacher_dot(
        &mut self,
        ball_id: BallId,
        flat_dps: f64,
        pct_dps: f64,
        duration_ticks: u32,
    ) -> bool {
        self.apply_breacher_dot_with_expiry(ball_id, flat_dps, pct_dps, duration_ticks, 0)
    }

    /// Applies or updates a Breacher Pod DoT on `ball_id` with an explicit FILETIME `expiry_filetime` (or `0` to derive from `effective_unix_secs`).
    pub fn apply_breacher_dot_with_expiry(
        &mut self,
        ball_id: BallId,
        flat_dps: f64,
        pct_dps: f64,
        duration_ticks: u32,
        expiry_filetime: i64,
    ) -> bool {
        if !self.balls.contains_key(&ball_id) {
            return false;
        }
        let cs = self.combat_states.entry(ball_id).or_default();
        cs.breacher_dot_tick_accum = 0.0;
        cs.active_breacher_dot = if duration_ticks > 0 {
            Some((flat_dps, pct_dps, duration_ticks))
        } else {
            None
        };
        let resolved_expiry = if duration_ticks > 0 {
            if expiry_filetime > 0 {
                expiry_filetime
            } else {
                unix_to_filetime(self.effective_unix_secs().saturating_add(duration_ticks as u64))
            }
        } else {
            0
        };
        self.emit_event(
            Some(ball_id),
            DestinyEvent::OnDotVictimUpdated {
                ball_id,
                flat_dps,
                pct_dps,
                remaining_ticks: duration_ticks,
                expiry_filetime: resolved_expiry,
            },
        );
        true
    }

    /// Emits a drone state transition (`destiny:OnDroneStateChange`).
    #[allow(clippy::too_many_arguments)]
    pub fn update_drone_state(
        &mut self,
        drone_id: BallId,
        owner_id: i64,
        controller_id: i64,
        activity_state: i64,
        type_id: u32,
        controller_owner_id: i64,
        target_id: Option<BallId>,
    ) {
        self.emit_event(
            Some(drone_id),
            DestinyEvent::OnDroneStateChange {
                drone_id,
                owner_id,
                controller_id,
                activity_state,
                type_id,
                controller_owner_id,
                target_id,
            },
        );
    }

    /// Emits `OnFleetStateChange(fleetState)` to all observers in `member_id`'s bubble
    /// (`eve/client/script/parklife/michelle.pyj:1934` `Park.OnFleetStateChange(self, fleetState)`).
    ///
    /// parity: destiny:OnFleetStateChange
    pub fn update_fleet_state(
        &mut self,
        fleet_id: i64,
        member_id: BallId,
        fleet_state: i64,
    ) -> bool {
        if !self.balls.contains_key(&member_id) {
            return false;
        }
        self.emit_event(
            Some(member_id),
            DestinyEvent::OnFleetStateChange {
                fleet_id,
                member_id,
                fleet_state,
            },
        );
        true
    }

    /// Binds an [`eve_sde::SdeRegistry`]'s derived capital-ship catalog to this [`Ballpark`].
    pub fn bind_sde(&mut self, sde: &eve_sde::SdeRegistry) {
        self.capital_ship_catalog = Some(capital_ship_catalog_for_sde(sde));
    }

    /// Builder variant of [`Ballpark::bind_sde`].
    pub fn with_sde(mut self, sde: &eve_sde::SdeRegistry) -> Self {
        self.bind_sde(sde);
        self
    }
}

/// Derived per-[`eve_sde::SdeRegistry`] catalog classifying ship groups and types as capital hulls.
#[derive(Debug, Clone)]
pub struct CapitalShipCatalog {
    pub(crate) cap_groups: std::collections::HashSet<u32>,
    pub(crate) type_to_group: std::collections::HashMap<u32, u32>,
}

impl CapitalShipCatalog {
    /// Canonical capital ship group IDs used when no SDE database is bound or loadable.
    pub fn default_fallback() -> Self {
        Self {
            cap_groups: std::collections::HashSet::from([
                30, 485, 513, 547, 659, 883, 902, 1538, 4594, 5120,
            ]),
            type_to_group: std::collections::HashMap::new(),
        }
    }

    /// Builds the capital-ship group/type catalog from the provided [`eve_sde::SdeRegistry`].
    pub fn from_sde(sde: &eve_sde::SdeRegistry) -> Self {
        let mut catalog = Self::default_fallback();
        for (&tid, ty) in &sde.types {
            if ty.category_id == 6 {
                catalog.type_to_group.insert(tid, ty.group_id);
                let rig_size = ty.default_attributes.get(&1547).copied().unwrap_or(0.0);
                let is_cap_size = ty.default_attributes.get(&1785).copied().unwrap_or(0.0);
                if rig_size >= 4.0 || is_cap_size > 0.0 {
                    catalog.cap_groups.insert(ty.group_id);
                }
            }
        }
        catalog
    }

    /// Returns `true` when `ship_type_id` / `ship_group_id` resolves to a capital ship hull.
    pub fn is_capital_ship(&self, ship_type_id: u32, ship_group_id: u32) -> bool {
        let grp = if ship_group_id != 0 {
            ship_group_id
        } else {
            self.type_to_group.get(&ship_type_id).copied().unwrap_or(0)
        };
        self.cap_groups.contains(&grp)
    }
}

/// Returns the shared per-[`eve_sde::SdeRegistry`] [`CapitalShipCatalog`].
pub fn capital_ship_catalog_for_sde(
    sde: &eve_sde::SdeRegistry,
) -> std::sync::Arc<CapitalShipCatalog> {
    struct CachedCapitalShipCatalog(std::sync::Arc<CapitalShipCatalog>);
    sde.get_or_init_derived(|| {
        CachedCapitalShipCatalog(std::sync::Arc::new(CapitalShipCatalog::from_sde(sde)))
    })
    .0
    .clone()
}
#[cfg(test)] #[path = "destiny_lib_unit_tests.rs"] mod destiny_lib_unit_tests;

