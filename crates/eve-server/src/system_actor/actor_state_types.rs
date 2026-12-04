//! Pure POD runtime state types and ballpark FX helpers owned by `system_actor` (`#1681`).
//!
//! Moved down from upper service modules (`gm_soak_commands`, `mining_cycle`,
//! `space_probe_scanning`, and `tactical_module_mechanics`) so `system_actor` owns its runtime
//! state shapes without upward dependencies, while original service modules re-export them
//! downward for source compatibility.

#![forbid(unsafe_code)]

use eve_destiny::{Ballpark, DestinyEvent, SpecialFxWireMeta};

/// Remote-repair special FX slot GUIDs and indices used by `/soak logi` (`#1088`).
pub(crate) const SOAK_LOGI_FX_SLOTS: [(&str, u8); 2] = [
    ("effects.ShieldTransfer", 0),
    ("effects.RemoteArmourRepair", 1),
];

/// Active `/soak logi` encounter state tracked per live solar system in `SystemActorState`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GmLogiSoakState {
    #[serde(default)]
    pub soak_id: u64,
    pub solar_system_id: u32,
    pub target_char_id: i64,
    pub target_ship_id: i64,
    pub npc_type_id: u32,
    pub npc_ids: Vec<i64>,
    pub seed: u64,
    pub cycle_count: u64,
    pub cycle_interval_ticks: u64,
    pub last_cycle_tick: u64,
    pub started_unix: u64,
    pub last_cycle_unix: u64,
    pub total_shield_repaired: f64,
    pub total_armor_repaired: f64,
}

/// Phase state machine for multi-tick `/deadwarp` round trips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DeadwarpPhase {
    Outbound,
    AtAnchorDelay,
    Returning,
}

impl DeadwarpPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outbound => "Outbound",
            Self::AtAnchorDelay => "AtAnchorDelay",
            Self::Returning => "Returning",
        }
    }
}

/// Active `/deadwarp` state tracked per ship ID in the owning live `SystemActorState`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct GmDeadwarpState {
    #[serde(default)]
    pub deadwarp_id: u64,
    pub char_id: i64,
    pub solar_system_id: u32,
    pub ship_id: i64,
    pub origin_pos: [f64; 3],
    pub anchor_pos: [f64; 3],
    pub warp_speed_au_s: f64,
    pub phase: DeadwarpPhase,
    pub started_unix: u64,
    pub reached_anchor_unix: Option<u64>,
}

/// Derives a deterministic synthetic module ID for an NPC logi FX slot and alternating cycle parity.
pub(crate) fn logi_soak_synthetic_module_id(npc_id: i64, slot: u8, parity: u8) -> i64 {
    let encoded = (npc_id.unsigned_abs() % 100_000_000_000)
        .saturating_mul(4)
        .saturating_add(u64::from(slot & 1).saturating_mul(2))
        .saturating_add(u64::from(parity & 1))
        .saturating_add(2_000_000);
    -(encoded as i64)
}

/// Registers `special_fx_meta` and emits `DestinyEvent::OnSpecialFX` for all FX slots on one NPC.
pub(crate) fn emit_logi_soak_fx_for_npc(
    bp: &mut Ballpark,
    mod_type_ids: [u32; 2],
    npc_id: i64,
    target_ship_id: i64,
    duration_ms: f64,
    parity: u8,
    is_active: bool,
) {
    for (guid, slot) in SOAK_LOGI_FX_SLOTS {
        let mod_id = logi_soak_synthetic_module_id(npc_id, slot, parity);
        let mod_type_id = mod_type_ids[usize::from(slot)];
        bp.special_fx_meta.insert(
            (npc_id, Some(mod_id), guid.to_string()),
            SpecialFxWireMeta {
                module_type_id: Some(mod_type_id),
                target_id: Some(target_ship_id),
                other_type_id: None,
                is_offensive: false,
                duration_ms: Some(duration_ms),
                repeat: Some(0),
            },
        );
        bp.emit_event(
            Some(npc_id),
            DestinyEvent::OnSpecialFX {
                ball_id: npc_id,
                module_id: Some(mod_id),
                guid: guid.to_string(),
                is_active,
            },
        );
    }
}

/// What a mining module harvests, derived from its SDE default effect and required skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MiningKind {
    /// `miningLaser` effect on a module whose required skills include the target's required skill.
    Asteroid,
    /// `miningClouds` effect (gas cloud harvesters).
    Gas,
}

/// One running mining module.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveMiningCycle {
    pub char_id: i64,
    pub ship_id: i64,
    pub module_id: i64,
    pub target_id: i64,
    pub solar_system_id: u32,
    pub kind: MiningKind,
    pub effect_name: String,
    /// Server time (ms) at which the current cycle started.
    pub cycle_start_ms: u64,
    /// Effective module `duration` (ms) captured when the cycle started.
    pub duration_ms: u64,
}

pub const PROBE_STATE_INACTIVE: i32 = 0;
pub const PROBE_STATE_IDLE: i32 = 1;
pub const PROBE_STATE_MOVING: i32 = 2;
pub const PROBE_STATE_WARPING: i32 = 3;
pub const PROBE_STATE_SCANNING: i32 = 4;
pub const PROBE_STATE_RETURNING: i32 = 5;

/// Emits `OnProbeWarpEnd`, `OnProbeStateChanged`, and `OnSystemScanStopped` as probe timers elapse.
#[derive(Clone, Debug)]
pub struct ActiveProbeScanContext {
    pub(crate) probe_ids: Vec<i64>,
    pub(crate) sys_id: u32,
    pub(crate) ship_id: i64,
    pub(crate) system_epoch: u64,
    pub(crate) online_session_id: Option<u64>,
    pub(crate) rpc_session_id: u64,
}

#[derive(Clone, Debug)]
pub struct CharSpaceSessionState {
    pub(crate) in_space: bool,
    pub(crate) solar_system_id: u32,
    pub(crate) active_ship_id: i64,
    pub(crate) system_epoch: u64,
    pub(crate) online_session_id: Option<u64>,
}

pub(crate) fn is_scan_context_valid_for_state(
    scan_ctx: &ActiveProbeScanContext,
    st: Option<&CharSpaceSessionState>,
) -> bool {
    let Some(st) = st else {
        return false;
    };
    st.in_space
        && st.solar_system_id == scan_ctx.sys_id
        && st.system_epoch == scan_ctx.system_epoch
        && (scan_ctx.ship_id == 0
            || st.active_ship_id == 0
            || st.active_ship_id == scan_ctx.ship_id)
        && st.online_session_id == scan_ctx.online_session_id
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveInterdictionProbe {
    pub probe_id: i64,
    pub probe_type_id: u32,
    pub solar_system_id: u32,
    pub remaining_s: f64,
    pub is_wubble: bool,
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct LauncherFireStamp {
    pub fired_unix: u64,
    pub fired_tick: u64,
    pub fired_sim_s: f64,
}
