//! Unified V24 command-by-warp-phase policy table and tolerance evaluator (`#1454`).
//!
//! Centralizes every warp-phase guard across movement, module activation, docking/jumping,
//! bay operations, and deployment commands into a single declarative matrix keyed by
//! `(WarpCommand, WarpPhaseKind)`, applied with +/- 1 tick client/server phase-skew tolerance.

#![forbid(unsafe_code)]

use crate::client_error::{ClientError, RejectionFacts, UserErrorKey, WarpPhaseKind};
use crate::BridgeRpcError;

/// Canonical command categories governed by [`WARP_COMMAND_PHASE_TABLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarpCommand {
    // --- Movement & Navigation ---
    /// `beyonce.CmdWarpToStuff`, `CmdWarpToStuffAutopilot`, `agentMgr.WarpTo*`,
    /// `fleetMgr.WarpToMember`, `MovementIntent::{Warp, AgencyWarp, VectorWarp}`.
    WarpTo,
    /// `MovementIntent::BookmarkWarp` (direct bookmark warp validation).
    BookmarkWarp,
    /// `beyonce.CmdGotoBookmark` (< 150 km) and `agentMgr.GotoLocation` (< 150 km).
    SubwarpBookmarkGoto,
    /// `beyonce.CmdStop`.
    Stop,
    /// `beyonce.CmdSetSpeedFraction`.
    SetSpeedFraction,
    /// `beyonce.CmdFollowBall`.
    FollowBall,
    /// `beyonce.CmdOrbit`.
    Orbit,
    /// `beyonce.CmdAlignTo`.
    AlignTo,
    /// `beyonce.CmdGotoDirection` / `CmdSteerDirection`.
    GotoDirection,
    /// `beyonce.CmdGotoPoint`.
    GotoPoint,

    // --- Docking & Jumps ---
    /// `beyonce.CmdDock`, `stationSvc.Dock`, `structureDocking.Dock`.
    Dock,
    /// `beyonce.CmdStargateJump`.
    StargateJump,
    /// `beyonce.CmdJumpThroughStructure` / `MovementIntent::AnsiblexJump`.
    AnsiblexJump,
    /// Wormholes, Abyssal/Void filaments, cyno jumps, bridges, conduit/shipcaster jumps, acceleration gates.
    RestrictedJumpOrFilament,
    /// `MovementIntent::RandomFilament` (filament warp-rejection error code).
    RandomFilament,

    // --- Modules & Combat ---
    /// Covert Ops Cloaking Device (`group_id == 330` warp-safe cloak).
    ActivateWarpSafeCloak,
    /// Interdiction Nullifier (`group_id == 4117`).
    ActivateNullifier,
    /// General module activation (`dogmaIM.Activate`), `superWeaponMgr.*`, `ship.LaunchDrones`.
    ActivateModule,
    /// Mining lasers and ore/ice/gas/moon harvesters (`entity.CmdMineRepeatedly`, `mining_cycle`).
    Mine,
    /// Deployed Micro Jump Units (`MJU`/`MMJU`).
    ActivateDeployable,
    /// Carrier fighter ability triggers (`FighterAbility`; allowed during pre-warp `Aligning`).
    ActivateFighterAbility,
    /// Opening fighter tubes while in warp.
    OpenFighterTubes,

    // --- Deployment & Ship/Bay Management ---
    /// `structureDeployment.Anchor` (Upwell structures, Merc Den, Skyhook, Sov Hub) and `posMgr.AnchorOrbital`.
    AnchorStructureOrOrbital,
    /// `posMgr.AnchorStructure` / `DeployItem` (Mobile Depots, MTUs, Bubbles, Cyno Inhibitors, CRAB, Containers).
    DeployMobileOrPosStructure,
    /// `ship.Drop` (cargo-dropped deployables and FW beacon constructors).
    DropDeployable,
    /// `ship.Jettison`, `invbroker.Jettison`.
    JettisonCargo,
    /// `corp.SetPassword` / `ship.SetPassword` on space container (`CannotDoWhileWarpingOrCloaked`).
    SetContainerPassword,
    /// `ship.Eject`, `ship.Board` (direct pilot eject/board allowed during pre-warp `Aligning`).
    EjectOrBoardShip,
    /// `ship.BoardStoredShip` (bay board restricted in all warp phases including `Aligning`).
    ShipBayTransferOrBoard,
    /// Ship Maintenance Bay store (`CantStoreInWarp`).
    StoreShipInBay,
}

/// Canonical action produced by consulting [`WARP_COMMAND_PHASE_TABLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarpPhaseOutcome {
    /// Allow the command to execute immediately (e.g., cancels `Aligning`, terminates arriving dock/jump warp).
    Accept,
    /// Return RPC success (`Ok(PyRep::None)`) without mutating warp trajectory (e.g., `#1439` autopilot tail approach).
    NoopSuccess,
    /// Queue the command and apply it atomically when the active warp completes on the next tick (e.g., `#1207` exit `CmdStop`).
    DeferUntilWarpEnd,
    /// Reject the command with a typed V24 error mapped cleanly from the table.
    Reject(WarpRejectionKind),
}

/// Typed rejection variants emitted by [`WARP_COMMAND_PHASE_TABLE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WarpRejectionKind {
    /// Navigation override during active warp (`code = "ShipAlreadyInWarp"`, `UserErrorKey::ShipInWarp`).
    ShipAlreadyInWarp,
    /// Restricted action / out-of-window dock or deploy in warp (`code = "ShipInWarp"`, `UserErrorKey::ShipInWarp`).
    ShipInWarp,
    /// Module / space action in active warp (`code = "CantActivateInWarp"`, `UserErrorKey::DeniedActivateInWarp`).
    CantActivateInWarp,
    /// Interdiction Nullifier past `Aligning` (`code = "CannotActivateInWarp"`, `UserErrorKey::DeniedActivateInWarp`).
    CannotActivateNullifierInWarp,
    /// Mining in warp (`code = "CannotMineInWarp"`, `UserErrorKey::DeniedActivateInWarp`).
    CannotMineInWarp,
    /// Fighter tube access in warp (`code = "CannotOpenFighterTubesWhileWarping"`, `UserErrorKey::CannotOpenFighterTubesWhileWarping`).
    CannotOpenFighterTubesWhileWarping,
    /// Storing ship into SMB in warp (`code = "CantStoreInWarp"`, `UserErrorKey::ShipInWarp`).
    CantStoreInWarp,
    /// Modifying a space container while warping or cloaked (`code = "CannotDoWhileWarpingOrCloaked"`, `UserErrorKey::ShipInWarp`).
    CannotDoWhileWarpingOrCloaked,
    /// Random filament in warp (`code = "CannotActivateFilamentInWarp"`, `UserErrorKey::ShipInWarp`).
    CannotActivateFilamentInWarp,
}

impl WarpRejectionKind {
    /// Canonical internal error code string for server-side logs and unit tests.
    pub const fn code(self) -> &'static str {
        match self {
            Self::ShipAlreadyInWarp => "ShipAlreadyInWarp",
            Self::ShipInWarp => "ShipInWarp",
            Self::CantActivateInWarp => "CantActivateInWarp",
            Self::CannotActivateNullifierInWarp => "CannotActivateInWarp",
            Self::CannotMineInWarp => "CannotMineInWarp",
            Self::CannotOpenFighterTubesWhileWarping => "CannotOpenFighterTubesWhileWarping",
            Self::CantStoreInWarp => "CantStoreInWarp",
            Self::CannotDoWhileWarpingOrCloaked => "CannotDoWhileWarpingOrCloaked",
            Self::CannotActivateFilamentInWarp => "CannotActivateFilamentInWarp",
        }
    }

    /// Canonical V24 wire `UserErrorKey` returned to the EVE client.
    pub const fn user_error_key(self) -> UserErrorKey {
        match self {
            Self::ShipAlreadyInWarp
            | Self::ShipInWarp
            | Self::CantStoreInWarp
            | Self::CannotDoWhileWarpingOrCloaked
            | Self::CannotActivateFilamentInWarp => UserErrorKey::ShipInWarp,
            Self::CannotOpenFighterTubesWhileWarping => UserErrorKey::CannotOpenFighterTubesWhileWarping,
            Self::CantActivateInWarp
            | Self::CannotActivateNullifierInWarp
            | Self::CannotMineInWarp => UserErrorKey::DeniedActivateInWarp,
        }
    }

    /// Materializes the typed [`BridgeRpcError`] for a rejected warp command.
    pub fn into_bridge_error(
        self,
        ship_id: Option<i64>,
        action: impl Into<String>,
        phase: WarpPhaseKind,
        message: impl Into<String>,
    ) -> BridgeRpcError {
        let phase_str = phase.as_str().to_owned();
        let action_str = action.into();
        let msg = message.into();
        match self {
            Self::ShipAlreadyInWarp => {
                BridgeRpcError::ship_already_in_warp(ship_id, action_str, Some(phase_str), msg)
            }
            Self::ShipInWarp => BridgeRpcError::ship_in_warp(ship_id, action_str, Some(phase_str), msg),
            Self::CantActivateInWarp => {
                BridgeRpcError::cant_activate_in_warp(ship_id, action_str, Some(phase_str), msg)
            }
            Self::CannotActivateNullifierInWarp
            | Self::CannotMineInWarp
            | Self::CannotOpenFighterTubesWhileWarping
            | Self::CantStoreInWarp
            | Self::CannotDoWhileWarpingOrCloaked
            | Self::CannotActivateFilamentInWarp => {
                let key = self.user_error_key();
                BridgeRpcError {
                    code: self.code().to_owned(),
                    message: msg.clone(),
                    client_error: Some(Box::new(ClientError::Rejected {
                        key,
                        args: key.default_args_with_message(&msg),
                        facts: RejectionFacts::ShipInWarp {
                            ship_id,
                            action: action_str,
                            warp_phase: Some(phase_str),
                        },
                    })),
                }
            }
        }
    }
}

/// Complete per-command policy specification across all 4 `WarpPhaseKind` states plus boundary tolerances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarpCommandPolicyRow {
    pub command: WarpCommand,
    /// Policy while server is in `WarpPhaseKind::Aligning`.
    pub aligning: WarpPhaseOutcome,
    /// Policy while server is in `WarpPhaseKind::Accelerating`.
    pub accelerating: WarpPhaseOutcome,
    /// Policy while server is in `WarpPhaseKind::Cruising`.
    pub cruising: WarpPhaseOutcome,
    /// Policy while server is in `WarpPhaseKind::Decelerating` (outside exit tolerance).
    pub decelerating: WarpPhaseOutcome,
    /// Outcome when `Aligning -> Accelerating` occurred within the last 1 tick on a stepped ballpark
    /// (`within_align_entry_1_tick`) and the client may still believe it is in `Aligning`.
    pub on_entry_1_tick_grace: Option<WarpPhaseOutcome>,
    /// Outcome when `Decelerating` is within the `<= 1.0 s` (1 tick) warp-exit window (`within_warp_exit_1_tick`).
    pub on_exit_1_tick_tail: Option<WarpPhaseOutcome>,
    /// Outcome when `Decelerating` is within the `<= 4.0 s` V24 client decel lead (`within_warp_exit_decel_lead`, `#1001`/`#1439`).
    pub on_exit_decel_lead: Option<WarpPhaseOutcome>,
    /// If `true`, `on_exit_decel_lead` and `ship_within_target_perimeter` require `target_at_warp_destination`.
    pub requires_matching_destination_for_exit: bool,
    /// Outcome when the ship is already inside the target surface perimeter and warped toward it.
    pub on_target_perimeter: Option<WarpPhaseOutcome>,
}

impl WarpCommandPolicyRow {
    /// Base cell for an exact [`WarpPhaseKind`] without boundary adjustments.
    pub const fn base_outcome(&self, phase: WarpPhaseKind) -> WarpPhaseOutcome {
        match phase {
            WarpPhaseKind::Aligning => self.aligning,
            WarpPhaseKind::Accelerating => self.accelerating,
            WarpPhaseKind::Cruising => self.cruising,
            WarpPhaseKind::Decelerating => self.decelerating,
        }
    }
}

const fn row_uniform(
    command: WarpCommand,
    aligning: WarpPhaseOutcome,
    tunnel: WarpPhaseOutcome,
) -> WarpCommandPolicyRow {
    WarpCommandPolicyRow {
        command,
        aligning,
        accelerating: tunnel,
        cruising: tunnel,
        decelerating: tunnel,
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: None,
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    }
}

/// Authoritative `#1454` unified `(WarpCommand, WarpPhaseKind)` matrix derived from V24 client
/// call sites and exception handling.
pub const WARP_COMMAND_PHASE_TABLE: &[WarpCommandPolicyRow] = &[
    // --- Movement & Navigation ---
    row_uniform(
        WarpCommand::WarpTo,
        WarpPhaseOutcome::Accept,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
    ),
    row_uniform(
        WarpCommand::BookmarkWarp,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
    ),
    WarpCommandPolicyRow {
        command: WarpCommand::SubwarpBookmarkGoto,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::DeferUntilWarpEnd),
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::Stop,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        // `#1207`: `CmdStopShip` in V24 does not catch `ShipInWarp`; defer cleanly within 1 tick of landing.
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::DeferUntilWarpEnd),
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::SetSpeedFraction,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        // HUD / autopilot sends unguarded `CmdSetSpeedFraction(1.0)` across align->accel boundary.
        on_entry_1_tick_grace: Some(WarpPhaseOutcome::NoopSuccess),
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::NoopSuccess),
        // `#1439`: `AutoPilot.AP_ApproachDestID` sends `CmdSetSpeedFraction(1.0)` in the last seconds of warp.
        on_exit_decel_lead: Some(WarpPhaseOutcome::NoopSuccess),
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::FollowBall,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::NoopSuccess),
        // `#1439`: `AutoPilot.AP_ApproachDestID` sends `CmdFollowBall(destID, 0.0)` right after `CmdSetSpeedFraction(1.0)`.
        on_exit_decel_lead: Some(WarpPhaseOutcome::NoopSuccess),
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::Orbit,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::DeferUntilWarpEnd),
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::AlignTo,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::DeferUntilWarpEnd),
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::GotoDirection,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::DeferUntilWarpEnd),
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    WarpCommandPolicyRow {
        command: WarpCommand::GotoPoint,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp),
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::DeferUntilWarpEnd),
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },

    // --- Docking & Jumps ---
    WarpCommandPolicyRow {
        command: WarpCommand::Dock,
        aligning: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        on_entry_1_tick_grace: None,
        // `#1001` & `#1207`: Client `autopilot.py` / `structureDocking.py` docks upon reaching station/structure decel lead.
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::Accept),
        on_exit_decel_lead: Some(WarpPhaseOutcome::Accept),
        requires_matching_destination_for_exit: true,
        on_target_perimeter: Some(WarpPhaseOutcome::Accept),
    },
    WarpCommandPolicyRow {
        command: WarpCommand::StargateJump,
        aligning: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        on_entry_1_tick_grace: None,
        // `#1001`: Gate jump during final <= 4.0s decel to that gate terminates warp and jumps.
        on_exit_1_tick_tail: Some(WarpPhaseOutcome::Accept),
        on_exit_decel_lead: Some(WarpPhaseOutcome::Accept),
        requires_matching_destination_for_exit: true,
        on_target_perimeter: Some(WarpPhaseOutcome::Accept),
    },
    row_uniform(
        WarpCommand::AnsiblexJump,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::RestrictedJumpOrFilament,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::RandomFilament,
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotActivateFilamentInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotActivateFilamentInWarp),
    ),

    // --- Modules & Combat ---
    row_uniform(
        WarpCommand::ActivateWarpSafeCloak,
        WarpPhaseOutcome::Accept,
        WarpPhaseOutcome::Accept,
    ),
    WarpCommandPolicyRow {
        command: WarpCommand::ActivateNullifier,
        aligning: WarpPhaseOutcome::Accept,
        accelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::CannotActivateNullifierInWarp),
        cruising: WarpPhaseOutcome::Reject(WarpRejectionKind::CannotActivateNullifierInWarp),
        decelerating: WarpPhaseOutcome::Reject(WarpRejectionKind::CannotActivateNullifierInWarp),
        // Bubble interception is locked at Aligning -> Accelerating before tunnel entry; nullifiers must activate before entry.
        on_entry_1_tick_grace: None,
        on_exit_1_tick_tail: None,
        on_exit_decel_lead: None,
        requires_matching_destination_for_exit: false,
        on_target_perimeter: None,
    },
    row_uniform(
        WarpCommand::ActivateModule,
        WarpPhaseOutcome::Accept,
        WarpPhaseOutcome::Reject(WarpRejectionKind::CantActivateInWarp),
    ),
    row_uniform(
        WarpCommand::Mine,
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotMineInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotMineInWarp),
    ),
    row_uniform(
        WarpCommand::ActivateDeployable,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::ActivateFighterAbility,
        WarpPhaseOutcome::Accept,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::OpenFighterTubes,
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotOpenFighterTubesWhileWarping),
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotOpenFighterTubesWhileWarping),
    ),

    // --- Deployment & Ship/Bay Management ---
    row_uniform(
        WarpCommand::AnchorStructureOrOrbital,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::DeployMobileOrPosStructure,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::DropDeployable,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::JettisonCargo,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::SetContainerPassword,
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotDoWhileWarpingOrCloaked),
        WarpPhaseOutcome::Reject(WarpRejectionKind::CannotDoWhileWarpingOrCloaked),
    ),
    row_uniform(
        WarpCommand::EjectOrBoardShip,
        WarpPhaseOutcome::Accept,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::ShipBayTransferOrBoard,
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp),
    ),
    row_uniform(
        WarpCommand::StoreShipInBay,
        WarpPhaseOutcome::Reject(WarpRejectionKind::CantStoreInWarp),
        WarpPhaseOutcome::Reject(WarpRejectionKind::CantStoreInWarp),
    ),
];

/// Context describing server warp phase and client/server 1-tick skew tolerance inputs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WarpPhaseToleranceContext {
    /// Server's current `WarpPhaseKind`, or `None` when not in `MovementMode::Warp`.
    pub phase: Option<WarpPhaseKind>,
    /// `true` when the ship naturally transitioned from `Aligning` into `Accelerating` within
    /// the last `1` tick on `Ballpark`.
    pub within_align_entry_1_tick: bool,
    /// `true` when `phase == Decelerating` and the ship will exit warp within `<= 1.0 s` (1 tick).
    pub within_warp_exit_1_tick: bool,
    /// `true` when `phase == Decelerating` and the ship will exit warp within `<= 4.0 s` (`#1001`/`#1439`).
    pub within_warp_exit_decel_lead: bool,
    /// `true` when the warp destination lies inside the target dock/gate surface perimeter.
    pub target_at_warp_destination: bool,
    /// `true` when the ship's current position is already inside the target surface perimeter.
    pub ship_within_target_perimeter: bool,
    /// Optional nonzero flag for `SetSpeedFraction` (`false` when `fraction == 0.0` manual stop request).
    pub speed_fraction_nonzero: bool,
}

/// Looks up the row for `command` in [`WARP_COMMAND_PHASE_TABLE`].
pub fn warp_command_policy_row(command: WarpCommand) -> &'static WarpCommandPolicyRow {
    WARP_COMMAND_PHASE_TABLE
        .iter()
        .find(|row| row.command == command)
        .expect("every WarpCommand variant must appear in WARP_COMMAND_PHASE_TABLE")
}

/// Evaluates [`WARP_COMMAND_PHASE_TABLE`] for `(command, ctx)` with `+/- 1 tick` client/server phase
/// tolerance and decel-exit approach/docking rules.
pub fn evaluate_warp_command_policy(
    command: WarpCommand,
    ctx: WarpPhaseToleranceContext,
) -> WarpPhaseOutcome {
    let Some(phase) = ctx.phase else {
        return WarpPhaseOutcome::Accept;
    };
    let row = warp_command_policy_row(command);

    if let Some(outcome) = row.on_target_perimeter {
        if ctx.ship_within_target_perimeter
            && (!row.requires_matching_destination_for_exit || ctx.target_at_warp_destination)
        {
            return outcome;
        }
    }

    if phase == WarpPhaseKind::Decelerating {
        let dest_ok = !row.requires_matching_destination_for_exit || ctx.target_at_warp_destination;
        if dest_ok {
            if command == WarpCommand::SetSpeedFraction && !ctx.speed_fraction_nonzero {
                // `CmdSetSpeedFraction(0.0)` behaves like `CmdStop` rather than an autopilot throttle no-op:
                // defer within 1 tick of warp exit to cancel coast, and reject earlier in Decelerating.
                if ctx.within_warp_exit_1_tick {
                    return WarpPhaseOutcome::DeferUntilWarpEnd;
                }
            } else {
                if ctx.within_warp_exit_1_tick {
                    if let Some(outcome) = row.on_exit_1_tick_tail {
                        return outcome;
                    }
                }
                if ctx.within_warp_exit_decel_lead {
                    if let Some(outcome) = row.on_exit_decel_lead {
                        return outcome;
                    }
                }
            }
        }
    }

    if phase == WarpPhaseKind::Accelerating && ctx.within_align_entry_1_tick {
        if let Some(outcome) = row.on_entry_1_tick_grace {
            if command != WarpCommand::SetSpeedFraction || ctx.speed_fraction_nonzero {
                return outcome;
            }
        }
    }

    row.base_outcome(phase)
}

/// Evaluates [`WARP_COMMAND_PHASE_TABLE`] given an explicit client/server tick skew (`-1`, `0`, `+1`)
/// for deterministic table verification across phase boundaries.
///
/// - `server_tick_delta == 0`: server and client agree (`base_outcome(phase)` or decel-exit when in exit tail).
/// - `server_tick_delta == +1`: server stepped 1 tick **ahead** of client (`within_align_entry_1_tick` when in `Accelerating` right after `Aligning`).
/// - `server_tick_delta == -1`: server is 1 tick **behind** client (at warp exit `Decelerating` -> `within_warp_exit_1_tick`).
pub fn evaluate_warp_command_for_tick_skew(
    command: WarpCommand,
    server_phase: WarpPhaseKind,
    server_tick_delta: i8,
    matching_dest: bool,
) -> WarpPhaseOutcome {
    let ctx = WarpPhaseToleranceContext {
        phase: Some(server_phase),
        within_align_entry_1_tick: server_phase == WarpPhaseKind::Accelerating && server_tick_delta > 0,
        within_warp_exit_1_tick: server_phase == WarpPhaseKind::Decelerating && server_tick_delta < 0,
        within_warp_exit_decel_lead: server_phase == WarpPhaseKind::Decelerating
            && server_tick_delta < 0,
        target_at_warp_destination: matching_dest,
        ship_within_target_perimeter: false,
        speed_fraction_nonzero: true,
    };
    evaluate_warp_command_policy(command, ctx)
}

/// Checks if a raw `Ballpark` / `SystemActor` string error indicates a warp rejection and converts
/// it via [`WARP_COMMAND_PHASE_TABLE`] (`WarpRejectionKind::into_bridge_error`).
pub fn map_actor_warp_rejection_error(
    command: WarpCommand,
    ship_id: Option<i64>,
    action: &str,
    phase: Option<WarpPhaseKind>,
    raw_err: &str,
) -> Option<BridgeRpcError> {
    let kind = if raw_err.contains("CantActivateInWarp") {
        WarpRejectionKind::CantActivateInWarp
    } else if raw_err.contains("ShipAlreadyInWarp") {
        WarpRejectionKind::ShipAlreadyInWarp
    } else if raw_err.contains("ShipInWarp") {
        WarpRejectionKind::ShipInWarp
    } else {
        return None;
    };
    let effective_phase = phase.unwrap_or(match kind {
        WarpRejectionKind::ShipInWarp => WarpPhaseKind::Aligning,
        _ => WarpPhaseKind::Cruising,
    });
    let _ = warp_command_policy_row(command);
    Some(kind.into_bridge_error(ship_id, action, effective_phase, raw_err))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn warp_command_phase_table_covers_every_variant_and_tick_skew_cases() {
        let seen: HashSet<WarpCommand> =
            WARP_COMMAND_PHASE_TABLE.iter().map(|r| r.command).collect();
        assert_eq!(
            seen.len(),
            WARP_COMMAND_PHASE_TABLE.len(),
            "WARP_COMMAND_PHASE_TABLE must not contain duplicate WarpCommand rows"
        );
        // Spot-check all 30 variants resolve cleanly without panicking.
        let all_cmds = [
            WarpCommand::WarpTo,
            WarpCommand::BookmarkWarp,
            WarpCommand::SubwarpBookmarkGoto,
            WarpCommand::Stop,
            WarpCommand::SetSpeedFraction,
            WarpCommand::FollowBall,
            WarpCommand::Orbit,
            WarpCommand::AlignTo,
            WarpCommand::GotoDirection,
            WarpCommand::GotoPoint,
            WarpCommand::Dock,
            WarpCommand::StargateJump,
            WarpCommand::AnsiblexJump,
            WarpCommand::RestrictedJumpOrFilament,
            WarpCommand::RandomFilament,
            WarpCommand::ActivateWarpSafeCloak,
            WarpCommand::ActivateNullifier,
            WarpCommand::ActivateModule,
            WarpCommand::Mine,
            WarpCommand::ActivateDeployable,
            WarpCommand::ActivateFighterAbility,
            WarpCommand::OpenFighterTubes,
            WarpCommand::AnchorStructureOrOrbital,
            WarpCommand::DeployMobileOrPosStructure,
            WarpCommand::DropDeployable,
            WarpCommand::JettisonCargo,
            WarpCommand::SetContainerPassword,
            WarpCommand::EjectOrBoardShip,
            WarpCommand::ShipBayTransferOrBoard,
            WarpCommand::StoreShipInBay,
        ];
        assert_eq!(seen.len(), all_cmds.len());

        for &cmd in &all_cmds {
            for phase in [
                WarpPhaseKind::Aligning,
                WarpPhaseKind::Accelerating,
                WarpPhaseKind::Cruising,
                WarpPhaseKind::Decelerating,
            ] {
                for delta in [-1_i8, 0, 1] {
                    let out = evaluate_warp_command_for_tick_skew(cmd, phase, delta, true);
                    match cmd {
                        WarpCommand::ActivateWarpSafeCloak => {
                            assert_eq!(out, WarpPhaseOutcome::Accept);
                        }
                        WarpCommand::OpenFighterTubes => {
                            assert_eq!(
                                out,
                                WarpPhaseOutcome::Reject(
                                    WarpRejectionKind::CannotOpenFighterTubesWhileWarping
                                )
                            );
                        }
                        WarpCommand::RandomFilament => {
                            assert_eq!(
                                out,
                                WarpPhaseOutcome::Reject(
                                    WarpRejectionKind::CannotActivateFilamentInWarp
                                )
                            );
                        }
                        _ => {}
                    }
                }
            }
        }

        // `#1207`: CmdStop / CmdOrbit / CmdGotoPoint / Dock tolerate 1-tick exit skew.
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::Stop,
                WarpPhaseKind::Decelerating,
                -1,
                false,
            ),
            WarpPhaseOutcome::DeferUntilWarpEnd
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::Stop,
                WarpPhaseKind::Decelerating,
                0,
                false,
            ),
            WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp)
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::Dock,
                WarpPhaseKind::Decelerating,
                -1,
                true,
            ),
            WarpPhaseOutcome::Accept
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::Dock,
                WarpPhaseKind::Decelerating,
                -1,
                false,
            ),
            WarpPhaseOutcome::Reject(WarpRejectionKind::ShipInWarp)
        );

        // `#1439`: Autopilot CmdSetSpeedFraction(1.0) + CmdFollowBall become NoopSuccess across boundaries,
        // whereas manual CmdSetSpeedFraction(0.0) rejects in entry grace / early decel and defers within 1 tick of exit.
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::SetSpeedFraction,
                WarpPhaseKind::Accelerating,
                1,
                false,
            ),
            WarpPhaseOutcome::NoopSuccess
        );
        assert_eq!(
            evaluate_warp_command_policy(
                WarpCommand::SetSpeedFraction,
                WarpPhaseToleranceContext {
                    phase: Some(WarpPhaseKind::Accelerating),
                    within_align_entry_1_tick: true,
                    speed_fraction_nonzero: false,
                    ..Default::default()
                },
            ),
            WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp)
        );
        assert_eq!(
            evaluate_warp_command_policy(
                WarpCommand::SetSpeedFraction,
                WarpPhaseToleranceContext {
                    phase: Some(WarpPhaseKind::Decelerating),
                    within_warp_exit_decel_lead: true,
                    within_warp_exit_1_tick: false,
                    speed_fraction_nonzero: false,
                    ..Default::default()
                },
            ),
            WarpPhaseOutcome::Reject(WarpRejectionKind::ShipAlreadyInWarp)
        );
        assert_eq!(
            evaluate_warp_command_policy(
                WarpCommand::SetSpeedFraction,
                WarpPhaseToleranceContext {
                    phase: Some(WarpPhaseKind::Decelerating),
                    within_warp_exit_1_tick: true,
                    speed_fraction_nonzero: false,
                    ..Default::default()
                },
            ),
            WarpPhaseOutcome::DeferUntilWarpEnd
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::FollowBall,
                WarpPhaseKind::Decelerating,
                -1,
                false,
            ),
            WarpPhaseOutcome::NoopSuccess
        );
        // Aligning-allowed commands and ActivateNullifier (rejected once in Accelerating, no entry grace).
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::SubwarpBookmarkGoto,
                WarpPhaseKind::Aligning,
                0,
                false,
            ),
            WarpPhaseOutcome::Accept
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::ActivateFighterAbility,
                WarpPhaseKind::Aligning,
                0,
                false,
            ),
            WarpPhaseOutcome::Accept
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::EjectOrBoardShip,
                WarpPhaseKind::Aligning,
                0,
                false,
            ),
            WarpPhaseOutcome::Accept
        );
        assert_eq!(
            evaluate_warp_command_for_tick_skew(
                WarpCommand::ActivateNullifier,
                WarpPhaseKind::Accelerating,
                1,
                false,
            ),
            WarpPhaseOutcome::Reject(WarpRejectionKind::CannotActivateNullifierInWarp)
        );

        // Typed error mapping preserves canonical UserErrorKey + RejectionFacts.
        let err = map_actor_warp_rejection_error(
            WarpCommand::Stop,
            Some(99_001),
            "CmdStop",
            Some(WarpPhaseKind::Cruising),
            "ShipAlreadyInWarp: busy",
        )
        .expect("mapped ShipAlreadyInWarp");
        assert_eq!(err.code, "ShipAlreadyInWarp");
        assert_eq!(
            err.client_error
                .as_ref()
                .and_then(|c| c.as_user_error())
                .map(|(k, _)| k),
            Some(UserErrorKey::ShipInWarp)
        );
    }
}
