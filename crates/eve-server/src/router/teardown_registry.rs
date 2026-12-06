//! Exhaustive declarative `Transition` teardown registry (`#1190`, `#848`, `#428`, `#1122`).
//!
//! Centralizes the cross-subsystem teardown matrix across every `TransitionKind` and
//! `Disconnect` so new transitions or subsystems cannot silently drop cleanup hooks.

#![forbid(unsafe_code)]

use std::collections::HashMap;

use eve_db::CharacterRecord;
use eve_machonet::SessionState;
use eve_proto::PyRep;

use super::notify_registry::OnTradeCancel;
use super::session_transition::{SessionTransitionSpec, TransitionKind};
use super::{NotificationTarget, ServerContext};

/// Distinct service-layer teardown hook slots wired into [`TeardownHookTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeardownHookId {
    DeactivateShipModulesOnLeaveSpace,
    CancelOpenTradesForCharacter,
    CollectActiveSystemWideEffectsInSystem,
    EmitSystemWideEffectStopForCharacter,
    ClearShipCloakActivated,
    ScheduleHighsecCriminalConcordIfNeeded,
    EmitUpdateSystemWideEffectsInfo,
    NotifyWatchlistPresence,
    FleetSocialOnCharacterLogout,
    FleetSocialHandleCharacterDisconnect,
    RevokeXmppAuthToken,
}

impl TeardownHookId {
    pub const CORE: [Self; 7] = [
        Self::DeactivateShipModulesOnLeaveSpace,
        Self::CancelOpenTradesForCharacter,
        Self::CollectActiveSystemWideEffectsInSystem,
        Self::EmitSystemWideEffectStopForCharacter,
        Self::ClearShipCloakActivated,
        Self::ScheduleHighsecCriminalConcordIfNeeded,
        Self::EmitUpdateSystemWideEffectsInfo,
    ];

    /// Complete canonical list of required service-layer teardown hook slots.
    pub const ALL: [Self; 11] = [
        Self::DeactivateShipModulesOnLeaveSpace,
        Self::CancelOpenTradesForCharacter,
        Self::CollectActiveSystemWideEffectsInSystem,
        Self::EmitSystemWideEffectStopForCharacter,
        Self::ClearShipCloakActivated,
        Self::ScheduleHighsecCriminalConcordIfNeeded,
        Self::EmitUpdateSystemWideEffectsInfo,
        Self::NotifyWatchlistPresence,
        Self::FleetSocialOnCharacterLogout,
        Self::FleetSocialHandleCharacterDisconnect,
        Self::RevokeXmppAuthToken,
    ];

    /// Stable identifier used in diagnostics and duplicate-registration errors.
    pub const fn label(self) -> &'static str {
        match self {
            Self::DeactivateShipModulesOnLeaveSpace => "deactivate_ship_modules_on_leave_space",
            Self::CancelOpenTradesForCharacter => "cancel_open_trades_for_character",
            Self::CollectActiveSystemWideEffectsInSystem => {
                "collect_active_system_wide_effects_in_system"
            }
            Self::EmitSystemWideEffectStopForCharacter => {
                "emit_system_wide_effect_stop_for_character"
            }
            Self::ClearShipCloakActivated => "clear_ship_cloak_activated",
            Self::ScheduleHighsecCriminalConcordIfNeeded => {
                "schedule_highsec_criminal_concord_if_needed"
            }
            Self::EmitUpdateSystemWideEffectsInfo => "emit_update_system_wide_effects_info",
            Self::NotifyWatchlistPresence => "notify_watchlist_presence",
            Self::FleetSocialOnCharacterLogout => "fleet_social_on_character_logout",
            Self::FleetSocialHandleCharacterDisconnect => {
                "fleet_social_handle_character_disconnect"
            }
            Self::RevokeXmppAuthToken => "revoke_xmpp_auth_token",
        }
    }
}

/// Typed function pointer variants registered into [`TeardownHookTable`].
#[derive(Clone, Copy)]
pub enum TeardownHookHandler {
    DeactivateShipModules(fn(&ServerContext, i64, i64)),
    CancelOpenTrades(fn(&ServerContext, i64)),
    CollectActiveSystemWideEffects(fn(&ServerContext, Option<u32>, bool) -> Vec<(i64, i64, u32)>),
    EmitSystemWideEffectStop(fn(&ServerContext, i64, i64, i64, i64)),
    ClearShipCloakActivated(fn(&ServerContext, i64)),
    ScheduleHighsecCriminalConcord(fn(&ServerContext, i64, i64, u32, u64)),
    EmitUpdateSystemWideEffectsInfo(fn(&ServerContext, i64, Option<u32>, bool)),
    NotifyWatchlistPresence(fn(&ServerContext, i64, bool)),
    FleetSocialOnCharacterLogout(fn(&ServerContext, i64)),
    FleetSocialHandleCharacterDisconnect(fn(&ServerContext, i64)),
    RevokeXmppAuthToken(fn(&ServerContext, i64)),
}

/// Single declarative service hook registration entry for [`TeardownHookTable`].
#[derive(Clone, Copy)]
pub struct TeardownHookRegistration {
    pub id: TeardownHookId,
    pub handler: TeardownHookHandler,
}

/// Validation failure returned when assembling [`TeardownHookTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeardownHookTableError {
    Duplicate(TeardownHookId),
    HandlerMismatch(TeardownHookId),
    Missing(TeardownHookId),
}

impl TeardownHookId {
    const fn diagnostic_messages(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::DeactivateShipModulesOnLeaveSpace => (
                "duplicate teardown hook registration: deactivate_ship_modules_on_leave_space",
                "mismatched teardown hook handler variant: deactivate_ship_modules_on_leave_space",
                "missing required teardown hook: deactivate_ship_modules_on_leave_space",
            ),
            Self::CancelOpenTradesForCharacter => (
                "duplicate teardown hook registration: cancel_open_trades_for_character",
                "mismatched teardown hook handler variant: cancel_open_trades_for_character",
                "missing required teardown hook: cancel_open_trades_for_character",
            ),
            Self::CollectActiveSystemWideEffectsInSystem => (
                "duplicate teardown hook registration: collect_active_system_wide_effects_in_system",
                "mismatched teardown hook handler variant: collect_active_system_wide_effects_in_system",
                "missing required teardown hook: collect_active_system_wide_effects_in_system",
            ),
            Self::EmitSystemWideEffectStopForCharacter => (
                "duplicate teardown hook registration: emit_system_wide_effect_stop_for_character",
                "mismatched teardown hook handler variant: emit_system_wide_effect_stop_for_character",
                "missing required teardown hook: emit_system_wide_effect_stop_for_character",
            ),
            Self::ClearShipCloakActivated => (
                "duplicate teardown hook registration: clear_ship_cloak_activated",
                "mismatched teardown hook handler variant: clear_ship_cloak_activated",
                "missing required teardown hook: clear_ship_cloak_activated",
            ),
            Self::ScheduleHighsecCriminalConcordIfNeeded => (
                "duplicate teardown hook registration: schedule_highsec_criminal_concord_if_needed",
                "mismatched teardown hook handler variant: schedule_highsec_criminal_concord_if_needed",
                "missing required teardown hook: schedule_highsec_criminal_concord_if_needed",
            ),
            Self::EmitUpdateSystemWideEffectsInfo => (
                "duplicate teardown hook registration: emit_update_system_wide_effects_info",
                "mismatched teardown hook handler variant: emit_update_system_wide_effects_info",
                "missing required teardown hook: emit_update_system_wide_effects_info",
            ),
            Self::NotifyWatchlistPresence => (
                "duplicate teardown hook registration: notify_watchlist_presence",
                "mismatched teardown hook handler variant: notify_watchlist_presence",
                "missing required teardown hook: notify_watchlist_presence",
            ),
            Self::FleetSocialOnCharacterLogout => (
                "duplicate teardown hook registration: fleet_social_on_character_logout",
                "mismatched teardown hook handler variant: fleet_social_on_character_logout",
                "missing required teardown hook: fleet_social_on_character_logout",
            ),
            Self::FleetSocialHandleCharacterDisconnect => (
                "duplicate teardown hook registration: fleet_social_handle_character_disconnect",
                "mismatched teardown hook handler variant: fleet_social_handle_character_disconnect",
                "missing required teardown hook: fleet_social_handle_character_disconnect",
            ),
            Self::RevokeXmppAuthToken => (
                "duplicate teardown hook registration: revoke_xmpp_auth_token",
                "mismatched teardown hook handler variant: revoke_xmpp_auth_token",
                "missing required teardown hook: revoke_xmpp_auth_token",
            ),
        }
    }
}

impl TeardownHookTableError {
    /// Static diagnostic string usable in compile-time `const` panics.
    pub const fn as_static_str(self) -> &'static str {
        match self {
            Self::Duplicate(id) => id.diagnostic_messages().0,
            Self::HandlerMismatch(id) => id.diagnostic_messages().1,
            Self::Missing(id) => id.diagnostic_messages().2,
        }
    }
}

impl std::fmt::Display for TeardownHookTableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Duplicate(id) => write!(f, "duplicate teardown hook registration: {}", id.label()),
            Self::HandlerMismatch(id) => {
                write!(f, "mismatched teardown hook handler variant for {}", id.label())
            }
            Self::Missing(id) => write!(f, "missing required teardown hook: {}", id.label()),
        }
    }
}

/// Complete typed callback table supplying domain teardown hooks to the runtime teardown engine.
#[derive(Clone, Copy)]
pub struct TeardownHookTable {
    pub deactivate_ship_modules_on_leave_space: fn(&ServerContext, i64, i64),
    pub cancel_open_trades_for_character: fn(&ServerContext, i64),
    pub collect_active_system_wide_effects_in_system:
        fn(&ServerContext, Option<u32>, bool) -> Vec<(i64, i64, u32)>,
    pub emit_system_wide_effect_stop_for_character: fn(&ServerContext, i64, i64, i64, i64),
    pub clear_ship_cloak_activated: fn(&ServerContext, i64),
    pub schedule_highsec_criminal_concord_if_needed: fn(&ServerContext, i64, i64, u32, u64),
    pub emit_update_system_wide_effects_info: fn(&ServerContext, i64, Option<u32>, bool),
    pub notify_watchlist_presence: fn(&ServerContext, i64, bool),
    pub fleet_social_on_character_logout: fn(&ServerContext, i64),
    pub fleet_social_handle_character_disconnect: fn(&ServerContext, i64),
    pub revoke_xmpp_auth_token: fn(&ServerContext, i64),
}

impl TeardownHookTable {
    fn noop_notify_watchlist_presence(_ctx: &ServerContext, _char_id: i64, _online: bool) {}

    fn noop_on_character_logout(_ctx: &ServerContext, _char_id: i64) {}

    fn noop_handle_character_disconnect(_ctx: &ServerContext, _char_id: i64) {}

    fn noop_revoke_xmpp_auth_token(_ctx: &ServerContext, _char_id: i64) {}

    const fn apply_registration_slot_const(
        &mut self,
        entry: TeardownHookRegistration,
    ) -> Result<(), TeardownHookTableError> {
        match (entry.id, entry.handler) {
            (
                TeardownHookId::DeactivateShipModulesOnLeaveSpace,
                TeardownHookHandler::DeactivateShipModules(f),
            ) => self.deactivate_ship_modules_on_leave_space = f,
            (
                TeardownHookId::CancelOpenTradesForCharacter,
                TeardownHookHandler::CancelOpenTrades(f),
            ) => self.cancel_open_trades_for_character = f,
            (
                TeardownHookId::CollectActiveSystemWideEffectsInSystem,
                TeardownHookHandler::CollectActiveSystemWideEffects(f),
            ) => self.collect_active_system_wide_effects_in_system = f,
            (
                TeardownHookId::EmitSystemWideEffectStopForCharacter,
                TeardownHookHandler::EmitSystemWideEffectStop(f),
            ) => self.emit_system_wide_effect_stop_for_character = f,
            (
                TeardownHookId::ClearShipCloakActivated,
                TeardownHookHandler::ClearShipCloakActivated(f),
            ) => self.clear_ship_cloak_activated = f,
            (
                TeardownHookId::ScheduleHighsecCriminalConcordIfNeeded,
                TeardownHookHandler::ScheduleHighsecCriminalConcord(f),
            ) => self.schedule_highsec_criminal_concord_if_needed = f,
            (
                TeardownHookId::EmitUpdateSystemWideEffectsInfo,
                TeardownHookHandler::EmitUpdateSystemWideEffectsInfo(f),
            ) => self.emit_update_system_wide_effects_info = f,
            (
                TeardownHookId::NotifyWatchlistPresence,
                TeardownHookHandler::NotifyWatchlistPresence(f),
            ) => self.notify_watchlist_presence = f,
            (
                TeardownHookId::FleetSocialOnCharacterLogout,
                TeardownHookHandler::FleetSocialOnCharacterLogout(f),
            ) => self.fleet_social_on_character_logout = f,
            (
                TeardownHookId::FleetSocialHandleCharacterDisconnect,
                TeardownHookHandler::FleetSocialHandleCharacterDisconnect(f),
            ) => self.fleet_social_handle_character_disconnect = f,
            (
                TeardownHookId::RevokeXmppAuthToken,
                TeardownHookHandler::RevokeXmppAuthToken(f),
            ) => self.revoke_xmpp_auth_token = f,
            (id, _) => return Err(TeardownHookTableError::HandlerMismatch(id)),
        }
        Ok(())
    }

    /// Validates and atomically applies slot override registrations onto `self`, rejecting
    /// duplicate [`TeardownHookId`] entries within `entries` or mismatched handler variants without
    /// modifying `self` on error.
    pub fn try_apply_registrations(
        &mut self,
        entries: &[TeardownHookRegistration],
    ) -> Result<(), String> {
        let mut staged = *self;
        let mut seen = std::collections::HashSet::with_capacity(entries.len());
        for &entry in entries {
            if !seen.insert(entry.id) {
                return Err(TeardownHookTableError::Duplicate(entry.id).to_string());
            }
            staged
                .apply_registration_slot_const(entry)
                .map_err(|err| err.to_string())?;
        }
        *self = staged;
        Ok(())
    }

    /// Validates and builds a [`TeardownHookTable`] at compile time or runtime, rejecting
    /// duplicate [`TeardownHookId`] entries, mismatched handler variants, and missing slots.
    pub const fn try_from_registrations_const(
        entries: &[TeardownHookRegistration],
    ) -> Result<Self, TeardownHookTableError> {
        let mut deactivate = None;
        let mut cancel_trades = None;
        let mut collect_effects = None;
        let mut emit_stop = None;
        let mut clear_cloak = None;
        let mut schedule_concord = None;
        let mut emit_effects_info = None;
        let mut notify_watchlist = None;
        let mut on_logout = None;
        let mut handle_disconnect = None;
        let mut revoke_xmpp = None;

        let mut i = 0;
        while i < entries.len() {
            let entry = entries[i];
            match (entry.id, entry.handler) {
                (TeardownHookId::DeactivateShipModulesOnLeaveSpace, TeardownHookHandler::DeactivateShipModules(f)) => {
                    if deactivate.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    deactivate = Some(f);
                }
                (TeardownHookId::CancelOpenTradesForCharacter, TeardownHookHandler::CancelOpenTrades(f)) => {
                    if cancel_trades.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    cancel_trades = Some(f);
                }
                (TeardownHookId::CollectActiveSystemWideEffectsInSystem, TeardownHookHandler::CollectActiveSystemWideEffects(f)) => {
                    if collect_effects.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    collect_effects = Some(f);
                }
                (TeardownHookId::EmitSystemWideEffectStopForCharacter, TeardownHookHandler::EmitSystemWideEffectStop(f)) => {
                    if emit_stop.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    emit_stop = Some(f);
                }
                (TeardownHookId::ClearShipCloakActivated, TeardownHookHandler::ClearShipCloakActivated(f)) => {
                    if clear_cloak.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    clear_cloak = Some(f);
                }
                (TeardownHookId::ScheduleHighsecCriminalConcordIfNeeded, TeardownHookHandler::ScheduleHighsecCriminalConcord(f)) => {
                    if schedule_concord.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    schedule_concord = Some(f);
                }
                (TeardownHookId::EmitUpdateSystemWideEffectsInfo, TeardownHookHandler::EmitUpdateSystemWideEffectsInfo(f)) => {
                    if emit_effects_info.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    emit_effects_info = Some(f);
                }
                (TeardownHookId::NotifyWatchlistPresence, TeardownHookHandler::NotifyWatchlistPresence(f)) => {
                    if notify_watchlist.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    notify_watchlist = Some(f);
                }
                (TeardownHookId::FleetSocialOnCharacterLogout, TeardownHookHandler::FleetSocialOnCharacterLogout(f)) => {
                    if on_logout.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    on_logout = Some(f);
                }
                (TeardownHookId::FleetSocialHandleCharacterDisconnect, TeardownHookHandler::FleetSocialHandleCharacterDisconnect(f)) => {
                    if handle_disconnect.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    handle_disconnect = Some(f);
                }
                (TeardownHookId::RevokeXmppAuthToken, TeardownHookHandler::RevokeXmppAuthToken(f)) => {
                    if revoke_xmpp.is_some() {
                        return Err(TeardownHookTableError::Duplicate(entry.id));
                    }
                    revoke_xmpp = Some(f);
                }
                (id, _) => return Err(TeardownHookTableError::HandlerMismatch(id)),
            }
            i += 1;
        }

        let Some(deactivate_ship_modules_on_leave_space) = deactivate else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::DeactivateShipModulesOnLeaveSpace,
            ));
        };
        let Some(cancel_open_trades_for_character) = cancel_trades else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::CancelOpenTradesForCharacter,
            ));
        };
        let Some(collect_active_system_wide_effects_in_system) = collect_effects else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::CollectActiveSystemWideEffectsInSystem,
            ));
        };
        let Some(emit_system_wide_effect_stop_for_character) = emit_stop else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::EmitSystemWideEffectStopForCharacter,
            ));
        };
        let Some(clear_ship_cloak_activated) = clear_cloak else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::ClearShipCloakActivated,
            ));
        };
        let Some(schedule_highsec_criminal_concord_if_needed) = schedule_concord else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::ScheduleHighsecCriminalConcordIfNeeded,
            ));
        };
        let Some(emit_update_system_wide_effects_info) = emit_effects_info else {
            return Err(TeardownHookTableError::Missing(
                TeardownHookId::EmitUpdateSystemWideEffectsInfo,
            ));
        };
        // Extracted social-layer teardown slots default to no-ops inside `eve-server`
        // until `eve_server_social::service_layer_bundle()` overrides them at composition time (#1682).
        let notify_watchlist_presence = match notify_watchlist {
            Some(f) => f,
            None => Self::noop_notify_watchlist_presence,
        };
        let fleet_social_on_character_logout = match on_logout {
            Some(f) => f,
            None => Self::noop_on_character_logout,
        };
        let fleet_social_handle_character_disconnect = match handle_disconnect {
            Some(f) => f,
            None => Self::noop_handle_character_disconnect,
        };
        let revoke_xmpp_auth_token = match revoke_xmpp {
            Some(f) => f,
            None => Self::noop_revoke_xmpp_auth_token,
        };

        Ok(Self {
            deactivate_ship_modules_on_leave_space,
            cancel_open_trades_for_character,
            collect_active_system_wide_effects_in_system,
            emit_system_wide_effect_stop_for_character,
            clear_ship_cloak_activated,
            schedule_highsec_criminal_concord_if_needed,
            emit_update_system_wide_effects_info,
            notify_watchlist_presence,
            fleet_social_on_character_logout,
            fleet_social_handle_character_disconnect,
            revoke_xmpp_auth_token,
        })
    }

    /// Validates and constructs a [`TeardownHookTable`], returning descriptive errors on
    /// duplicates, variant mismatches, or missing slots.
    pub fn try_from_registrations(entries: &[TeardownHookRegistration]) -> Result<Self, String> {
        Self::try_from_registrations_const(entries).map_err(|e| e.to_string())
    }

    /// Panicking convenience wrapper around [`Self::try_from_registrations`].
    pub fn from_registrations(entries: &[TeardownHookRegistration]) -> Self {
        Self::try_from_registrations(entries)
            .unwrap_or_else(|err| panic!("teardown hook table validation failed: {err}"))
    }
}

/// Normalized lifecycle triggers handled by the declarative teardown registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransitionTrigger {
    Dock,
    Undock,
    JumpSystem,
    BoardShip,
    EjectToPod,
    CloneJump,
    DeathRespawn,
    Teleport,
    CharacterLogin,
    Logout,
    Disconnect,
}

impl TransitionTrigger {
    /// Total list of transition and disconnect triggers in canonical order.
    pub const ALL: [Self; 11] = [
        Self::Dock,
        Self::Undock,
        Self::JumpSystem,
        Self::BoardShip,
        Self::EjectToPod,
        Self::CloneJump,
        Self::DeathRespawn,
        Self::Teleport,
        Self::CharacterLogin,
        Self::Logout,
        Self::Disconnect,
    ];

    /// Exhaustively maps a runtime `TransitionKind` to its registry trigger.
    pub const fn from_kind(kind: TransitionKind) -> Self {
        match kind {
            TransitionKind::Dock { .. } => Self::Dock,
            TransitionKind::Undock { .. } => Self::Undock,
            TransitionKind::JumpSystem { .. } => Self::JumpSystem,
            TransitionKind::BoardShip { .. } => Self::BoardShip,
            TransitionKind::EjectToPod { .. } => Self::EjectToPod,
            TransitionKind::CloneJump { .. } => Self::CloneJump,
            TransitionKind::DeathRespawn { .. } => Self::DeathRespawn,
            TransitionKind::Teleport { .. } => Self::Teleport,
            TransitionKind::CharacterLogin { .. } => Self::CharacterLogin,
            TransitionKind::Logout => Self::Logout,
        }
    }
}

/// Every stateful subsystem participating in transition/disconnect teardown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeardownSubsystem {
    TradeSessions,
    SafeLogoffState,
    SystemWideEffects,
    ModuleCycles,
    TargetLocks,
    DronesAndFighters,
    Probes,
    SelfDestructTimer,
    ConcordResponse,
    CloakAndTether,
    BoundObjects,
    LocalChatMembership,
    DisconnectPresenceAndControl,
}

impl TeardownSubsystem {
    /// Total list of teardown-managed subsystems.
    pub const ALL: [Self; 13] = [
        Self::TradeSessions,
        Self::SafeLogoffState,
        Self::SystemWideEffects,
        Self::ModuleCycles,
        Self::TargetLocks,
        Self::DronesAndFighters,
        Self::Probes,
        Self::SelfDestructTimer,
        Self::ConcordResponse,
        Self::CloakAndTether,
        Self::BoundObjects,
        Self::LocalChatMembership,
        Self::DisconnectPresenceAndControl,
    ];
}

/// Ordered teardown execution stage within a transition or disconnect lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TeardownPhase {
    PreDepartingSpace = 0,
    PreDbCommit = 1,
    InDbCommit = 2,
    PostTransitionSync = 3,
    SessionFinalize = 4,
}

/// Declarative action executed for a `(TeardownSubsystem, TransitionTrigger)` cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeardownHookAction {
    CancelOpenTrades,
    CleanupOrAbortSafeLogoff { emit_abort_on_pending: bool },
    ClearSafeLogoffSilent,
    DeactivateShipModulesWhenLeavingSpace,
    ClearBallparkTargetLocksAndDepartingBall,
    AbandonDronesFightersAndResetProbes,
    AbortSelfDestructTimer,
    ClearCloakAndWarpSettle,
    CleanupCombatStorageAndSyncConcord,
    EmitDepartingSystemWideEffectsStopAndSyncInfo,
    InvalidateScopedBoundObjects,
    SyncLocalChatMembership,
    RunDisconnectPresenceAndControlCleanup,
    NoOp,
}

/// Single declarative policy cell in the exhaustive transition teardown matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TeardownPolicyRow {
    pub subsystem: TeardownSubsystem,
    pub trigger: TransitionTrigger,
    pub phase: TeardownPhase,
    pub action: TeardownHookAction,
    pub rationale: &'static str,
}

/// Exhaustive declarative teardown matrix over every `(TeardownSubsystem, TransitionTrigger)` pair.
pub const fn declared_teardown_policy(
    subsystem: TeardownSubsystem,
    trigger: TransitionTrigger,
) -> TeardownPolicyRow {
    use TeardownHookAction as A;
    use TeardownPhase as P;
    use TeardownSubsystem as S;
    use TransitionTrigger as T;

    let (phase, action, rationale) = match subsystem {
        S::TradeSessions => match trigger {
            T::Dock | T::Undock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport | T::CharacterLogin
            | T::Logout | T::Disconnect => (
                P::InDbCommit, A::CancelOpenTrades,
                "Cancel open player trades and unlock escrowed items on every transition, logout, or disconnect (#848).",
            ),
        },
        S::SafeLogoffState => match trigger {
            T::Dock | T::Undock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport => (
                P::PreDbCommit, A::CleanupOrAbortSafeLogoff { emit_abort_on_pending: true },
                "Clear completed safe-logoff state or abort active safe-logoff countdown on action (#428).",
            ),
            T::CharacterLogin | T::Logout | T::Disconnect => (
                P::PostTransitionSync, A::ClearSafeLogoffSilent,
                "Purge completed or stale safe-logoff entry silently during login, logout, or disconnect (#428).",
            ),
        },
        S::SystemWideEffects => match trigger {
            T::Dock | T::JumpSystem | T::CloneJump | T::DeathRespawn
            | T::Teleport | T::Logout | T::Disconnect => (
                P::PostTransitionSync, A::EmitDepartingSystemWideEffectsStopAndSyncInfo,
                "Emit char-scoped OnSystemWideEffectStop on space/system exit and resync info bubble (#1122).",
            ),
            T::Undock | T::BoardShip | T::EjectToPod | T::CharacterLogin => (
                P::PostTransitionSync, A::NoOp,
                "Destination stays in or enters same-system space; session diff syncs destination effects.",
            ),
        },
        S::ModuleCycles => match trigger {
            T::Dock | T::JumpSystem | T::CloneJump | T::DeathRespawn | T::Teleport => (
                P::PreDepartingSpace, A::DeactivateShipModulesWhenLeavingSpace,
                "Deactivate active ship modules and superweapons before departing space scene.",
            ),
            T::Undock | T::BoardShip | T::EjectToPod | T::CharacterLogin | T::Logout | T::Disconnect => (
                P::PreDepartingSpace, A::NoOp,
                "Not leaving space via transition cleanup or handled by disconnect hold lifecycle.",
            ),
        },
        S::TargetLocks => match trigger {
            T::Dock | T::JumpSystem | T::CloneJump | T::DeathRespawn | T::Teleport => (
                P::PreDepartingSpace, A::ClearBallparkTargetLocksAndDepartingBall,
                "Clear ballpark target locks and remove or dock departing vessel ball.",
            ),
            T::Undock | T::BoardShip | T::EjectToPod | T::CharacterLogin | T::Logout | T::Disconnect => (
                P::PreDepartingSpace, A::NoOp,
                "No ballpark removal needed or handled by disconnect hold lifecycle.",
            ),
        },
        S::DronesAndFighters => match trigger {
            T::Dock | T::JumpSystem | T::CloneJump | T::DeathRespawn | T::Teleport => (
                P::PreDepartingSpace, A::AbandonDronesFightersAndResetProbes,
                "Abandon deployed drones/fighters and break controller ownership when leaving space (#206).",
            ),
            T::Undock | T::BoardShip | T::EjectToPod | T::CharacterLogin | T::Logout | T::Disconnect => (
                P::PreDepartingSpace, A::NoOp,
                "No space exit or handled by vessel handoff / disconnect hold rules.",
            ),
        },
        S::Probes => match trigger {
            T::Dock | T::JumpSystem | T::CloneJump | T::DeathRespawn | T::Teleport => (
                P::PreDepartingSpace, A::AbandonDronesFightersAndResetProbes,
                "Sync scanner probe state when leaving space.",
            ),
            T::Undock | T::BoardShip | T::EjectToPod | T::CharacterLogin | T::Logout | T::Disconnect => (
                P::PreDepartingSpace, A::NoOp,
                "Probe state stays attached unless leaving space cleanly.",
            ),
        },
        S::SelfDestructTimer => match trigger {
            T::Dock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport | T::Disconnect => (
                P::PreDepartingSpace, A::AbortSelfDestructTimer,
                "Abort pending vessel self-destruct timer when leaving or swapping ship cleanly (#78).",
            ),
            T::Undock | T::CharacterLogin | T::Logout => (
                P::PreDepartingSpace, A::NoOp,
                "Docked ship or login/logout view switch does not hold an in-space countdown.",
            ),
        },
        S::ConcordResponse => match trigger {
            T::Dock | T::Undock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport | T::CharacterLogin
            | T::Logout | T::Disconnect => (
                P::PostTransitionSync, A::CleanupCombatStorageAndSyncConcord,
                "Prune in-space ALSC authorization on departure and schedule high-sec criminal CONCORD on space entry (#559).",
            ),
        },
        S::CloakAndTether => match trigger {
            T::Dock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport | T::Logout | T::Disconnect => (
                P::PostTransitionSync, A::ClearCloakAndWarpSettle,
                "Clear cloak activation timestamp and warp-stop settle deadline on space or ship exit.",
            ),
            T::Undock | T::CharacterLogin => (
                P::PostTransitionSync, A::NoOp,
                "Not departing an existing in-space vessel state.",
            ),
        },
        S::BoundObjects => match trigger {
            T::Dock | T::Undock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport | T::Logout | T::Disconnect => (
                P::SessionFinalize, A::InvalidateScopedBoundObjects,
                "Invalidate scoped Macho bound objects on scene, station, or session change.",
            ),
            T::CharacterLogin => (
                P::SessionFinalize, A::NoOp,
                "Initial login binds fresh objects rather than invalidating prior bounds.",
            ),
        },
        S::LocalChatMembership => match trigger {
            T::JumpSystem | T::CloneJump | T::DeathRespawn | T::Teleport | T::CharacterLogin => (
                P::PostTransitionSync, A::SyncLocalChatMembership,
                "Move local solar-system chat channel membership to destination system.",
            ),
            T::Dock | T::Undock | T::BoardShip | T::EjectToPod | T::Logout | T::Disconnect => (
                P::PostTransitionSync, A::NoOp,
                "Same solar system retains local chat or disconnect/logout fleet-social handles removal.",
            ),
        },
        S::DisconnectPresenceAndControl => match trigger {
            T::Disconnect => (
                P::PostTransitionSync, A::RunDisconnectPresenceAndControlCleanup,
                "Run safe/combat disconnect ship handling, watchlist offline, fleet/social disconnect, XMPP revocation, and queue purge.",
            ),
            T::Dock | T::Undock | T::JumpSystem | T::BoardShip | T::EjectToPod
            | T::CloneJump | T::DeathRespawn | T::Teleport | T::CharacterLogin | T::Logout => (
                P::PostTransitionSync, A::NoOp,
                "Online client connection remains attached.",
            ),
        },
    };
    TeardownPolicyRow { subsystem, trigger, phase, action, rationale }
}

/// Returns the policy cell for `(subsystem, trigger)`.
pub fn lookup_teardown_policy(
    subsystem: TeardownSubsystem,
    trigger: TransitionTrigger,
) -> TeardownPolicyRow {
    declared_teardown_policy(subsystem, trigger)
}

/// Collects the complete matrix across every `(TeardownSubsystem, TransitionTrigger)` pair.
pub fn all_teardown_policies() -> Vec<TeardownPolicyRow> {
    let mut rows = Vec::with_capacity(TeardownSubsystem::ALL.len() * TransitionTrigger::ALL.len());
    for subsystem in TeardownSubsystem::ALL {
        for trigger in TransitionTrigger::ALL {
            rows.push(declared_teardown_policy(subsystem, trigger));
        }
    }
    rows
}

pub(crate) fn policy_matches(
    subsystem: TeardownSubsystem,
    trigger: TransitionTrigger,
    action: TeardownHookAction,
) -> bool {
    declared_teardown_policy(subsystem, trigger).action == action
}

/// Captured pre-transition spatial and vessel state before DB or session mutation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DepartingSceneSnapshot {
    pub sys_id: u32,
    pub dock_id: Option<i64>,
    pub ship_id: i64,
    pub in_space: bool,
}

fn departing_from_sources(
    session_opt: Option<&SessionState>,
    pre_ch: Option<&CharacterRecord>,
    prefer_session: bool,
    fallback_ch_dock_on_session: bool,
) -> DepartingSceneSnapshot {
    let sess_sys = session_opt.and_then(|s| s.solar_system_id);
    let sess_dock = session_opt.and_then(|s| s.station_id.or(s.structure_id));
    let sess_ship = session_opt.and_then(|s| s.ship_id);
    let ch_sys = pre_ch.map(|c| c.solar_system_id);
    let ch_dock = pre_ch.and_then(|c| c.station_id.or(c.structure_id));
    let ch_ship = pre_ch.map(|c| c.active_ship_id);
    let (sys_id, dock_id, ship_id) = if prefer_session {
        (
            sess_sys.or(ch_sys).unwrap_or(0),
            if fallback_ch_dock_on_session { sess_dock.or(ch_dock) } else { sess_dock },
            sess_ship.or(ch_ship).unwrap_or(0),
        )
    } else {
        (
            ch_sys.or(sess_sys).unwrap_or(0),
            ch_dock.or(sess_dock),
            ch_ship.or(sess_ship).unwrap_or(0),
        )
    };
    DepartingSceneSnapshot { sys_id, dock_id, ship_id, in_space: dock_id.is_none() && sys_id != 0 }
}

/// Resolves the departing `(solar_system_id, dock_id, active_ship_id)` accurately for both
/// DB-owning transitions (`apply_db == true`) and session-sync calls (`apply_db == false`)
/// where callers mutated DB before invoking `execute_session_transition*`.
pub fn resolve_departing_scene(
    prev_session: &SessionState,
    pre_ch: Option<&CharacterRecord>,
    has_live_session: bool,
    spec: &SessionTransitionSpec,
) -> DepartingSceneSnapshot {
    let is_login = matches!(spec.kind, TransitionKind::CharacterLogin { .. });
    let use_session =
        !spec.apply_db && has_live_session && !is_login && prev_session.solar_system_id.is_some();
    departing_from_sources(Some(prev_session), pre_ch, use_session, false)
}

/// Releases `"trademgr"` bound objects and emits `OnTradeCancel` to both parties for
/// trades cancelled inside a DB transaction (`#848`).
pub fn emit_cancelled_trade_notifications(
    ctx: &ServerContext,
    cancelled_trades: &[(i64, i64, i64)],
) {
    for &(trade_id, char_a, char_b) in cancelled_trades {
        ctx.release_bound_objects_for_object("trademgr", trade_id);
        for party in [char_a, char_b] {
            ctx.emit_typed(
                NotificationTarget::Character(party),
                OnTradeCancel {
                    container_id: trade_id,
                },
            );
        }
    }
}

/// Cross-system, dock, or ship-swap `Teleport` runs full departing-space teardown; same-system,
/// same-ship space teleports (`/tr` within one solar system) keep in-space modules, target locks,
/// drones, probes, and self-destruct intact (`BF-TEARDOWN-01`).
pub(crate) fn allows_departing_space_or_ship_teardown(
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
) -> bool {
    match spec.kind {
        TransitionKind::Teleport { solar_system_id, dock_id, ship_id } if departing.in_space => {
            dock_id.is_some()
                || solar_system_id != departing.sys_id
                || ship_id.is_some_and(|next_ship| next_ship > 0 && next_ship != departing.ship_id)
        }
        _ => true,
    }
}

/// Returns whether asynchronous `Ballpark` target-lock clearance and ball removal should run.
pub fn should_run_departing_ballpark_cleanup(
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
) -> bool {
    let trigger = TransitionTrigger::from_kind(spec.kind);
    spec.cleanup_departing_space
        && departing.in_space
        && departing.ship_id > 0
        && allows_departing_space_or_ship_teardown(spec, departing)
        && policy_matches(
            TeardownSubsystem::TargetLocks,
            trigger,
            TeardownHookAction::ClearBallparkTargetLocksAndDepartingBall,
        )
}

/// Clears any stored safe-logoff state for `char_id` on login, undock, ship board, or action.
pub fn clear_safe_logoff(db: &std::sync::Arc<eve_db::WorldRepository>, char_id: i64) {
    db.with_mut_snapshot(|snap| {
        snap.sp6_lifecycle.as_inner_mut().safe_logoffs.remove(&char_id);
    });
}

/// Increments and returns the monotonic self-destruct generation counter for `ship_id` (`#1174`, `#1541`).
pub fn bump_self_destruct_generation_in_snap(
    snap: &mut eve_db::WorldStateSnapshot,
    ship_id: i64,
) -> u64 {
    let gens = &mut snap.sp6_lifecycle.as_inner_mut().self_destruct_generations;
    let next = gens
        .get(&ship_id)
        .copied()
        .unwrap_or(0)
        .wrapping_add(1)
        .max(1);
    gens.insert(ship_id, next);
    next
}

/// Aborts any active self-destruct countdown for `ship_id` in persisted SP6 state atomically
/// (`#539`, `#1174`, `#1541`).
pub fn abort_self_destruct_for_ship(ctx: &ServerContext, ship_id: i64) -> bool {
    ctx.db.with_mut_snapshot(|snap| {
        let aborted = snap
            .sp6_lifecycle
            .as_inner_mut()
            .self_destructs
            .remove(&ship_id)
            .is_some();
        if aborted {
            bump_self_destruct_generation_in_snap(snap, ship_id);
        }
        aborted
    })
}

/// Executes pre-DB transition teardown hooks using the supplied [`TeardownHookTable`].
pub fn run_pre_transition_teardown_sync_with_hooks(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
    hooks: &TeardownHookTable,
) {
    use TeardownHookAction as A;
    use TeardownSubsystem as S;

    let trigger = TransitionTrigger::from_kind(spec.kind);
    if spec.clear_completed_safe_logoff
        && matches!(
            declared_teardown_policy(S::SafeLogoffState, trigger).action,
            A::CleanupOrAbortSafeLogoff { .. }
        )
    {
        let _ = crate::sp6_lifecycle::maybe_abort_safe_logoff_on_action(
            ctx,
            spec.char_id,
            spec.reason,
        );
    }

    if !allows_departing_space_or_ship_teardown(spec, departing) {
        return;
    }

    if spec.cleanup_departing_space && departing.in_space && departing.ship_id > 0 {
        let abandon = policy_matches(S::DronesAndFighters, trigger, A::AbandonDronesFightersAndResetProbes)
            || policy_matches(S::Probes, trigger, A::AbandonDronesFightersAndResetProbes);
        if spec.abandon_drones && abandon {
            crate::sp6_lifecycle::abandon_drones_and_fighters_for_ship_sync(
                ctx, spec.char_id, departing.ship_id, departing.sys_id,
            );
        }
    }

    if spec.abort_self_destruct && policy_matches(S::SelfDestructTimer, trigger, A::AbortSelfDestructTimer) {
        if departing.ship_id > 0 {
            abort_self_destruct_for_ship(ctx, departing.ship_id);
        }
        if let Some(target_sid) = spec.kind.target_ship_id() {
            if target_sid > 0 && target_sid != departing.ship_id {
                abort_self_destruct_for_ship(ctx, target_sid);
            }
        }
    }

    if spec.cleanup_departing_space
        && departing.in_space
        && departing.ship_id > 0
        && spec.deactivate_modules
        && policy_matches(S::ModuleCycles, trigger, A::DeactivateShipModulesWhenLeavingSpace)
    {
        (hooks.deactivate_ship_modules_on_leave_space)(ctx, spec.char_id, departing.ship_id);
    }
    if spec.char_id > 0 {
        ctx.scanners_superweapons.clear_hacking_session_for_char(spec.char_id);
    }
}

/// Executes pre-DB transition teardown hooks according to `declared_teardown_policy`.
pub fn run_pre_transition_teardown_sync(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
) {
    let hooks = ctx.teardown_hooks();
    run_pre_transition_teardown_sync_with_hooks(ctx, spec, departing, &hooks);
}

/// Cancels open direct trades via DB mutation using the supplied [`TeardownHookTable`].
pub fn run_non_db_trade_teardown_sync_with_hooks(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    hooks: &TeardownHookTable,
) {
    let trigger = TransitionTrigger::from_kind(spec.kind);
    if spec.close_active_trades
        && policy_matches(
            TeardownSubsystem::TradeSessions,
            trigger,
            TeardownHookAction::CancelOpenTrades,
        )
    {
        (hooks.cancel_open_trades_for_character)(ctx, spec.char_id);
    }
}

/// Cancels open direct trades via DB mutation when a transition skipped `apply_db` (`#848`).
pub fn run_non_db_trade_teardown_sync(ctx: &ServerContext, spec: &SessionTransitionSpec) {
    let hooks = ctx.teardown_hooks();
    run_non_db_trade_teardown_sync_with_hooks(ctx, spec, &hooks);
}

fn emit_departing_system_wide_stops_if_exited(
    ctx: &ServerContext,
    char_id: i64,
    departing: &DepartingSceneSnapshot,
    exited_space_scene: bool,
    hooks: &TeardownHookTable,
) {
    if !exited_space_scene {
        return;
    }
    let active = (hooks.collect_active_system_wide_effects_in_system)(
        ctx,
        Some(departing.sys_id),
        true,
    );
    for (effect_id, source_item_id, source_type_id) in active {
        (hooks.emit_system_wide_effect_stop_for_character)(
            ctx,
            char_id,
            effect_id,
            source_item_id,
            i64::from(source_type_id),
        );
    }
}

/// Clears a ship's cloak activation timestamp (for Mobile Observatory targeting) and warp settle
/// deadline using the supplied [`TeardownHookTable`].
pub(crate) fn clear_ship_cloak_and_warp_settle_for_ship_with_hooks(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
    hooks: &TeardownHookTable,
) {
    (hooks.clear_ship_cloak_activated)(ctx, ship_id);
    if sys_id != 0 {
        if let Some(handle) = ctx.systems.get_handle(sys_id) {
            handle.clear_warp_stopped_at(ship_id);
        }
    }
}

/// Clears a ship's cloak activation timestamp (for Mobile Observatory targeting) and warp settle deadline.
pub(crate) fn clear_ship_cloak_and_warp_settle_for_ship(
    ctx: &ServerContext,
    sys_id: u32,
    ship_id: i64,
) {
    let hooks = ctx.teardown_hooks();
    clear_ship_cloak_and_warp_settle_for_ship_with_hooks(ctx, sys_id, ship_id, &hooks);
}

fn clear_ship_cloak_and_warp_settle(
    ctx: &ServerContext,
    departing: &DepartingSceneSnapshot,
    hooks: &TeardownHookTable,
) {
    clear_ship_cloak_and_warp_settle_for_ship_with_hooks(
        ctx,
        departing.sys_id,
        departing.ship_id,
        hooks,
    );
}

fn prune_alsc_shipping_storage(ctx: &ServerContext, char_id: i64) {
    let has_entries = ctx.db.with_snapshot(|snap| {
        snap.combat_crimewatch_state
            .authorized_shipping_storage
            .iter()
            .any(|&(_, owner)| owner == char_id)
    });
    if has_entries {
        ctx.db.with_mut_snapshot(|snap| {
            snap.combat_crimewatch_state
                .as_inner_mut()
                .authorized_shipping_storage
                .retain(|&(_, owner)| owner != char_id);
        });
    }
}

fn compute_space_exit_state(
    departing: &DepartingSceneSnapshot,
    updated_ch: Option<&CharacterRecord>,
    is_logout: bool,
) -> (Option<u32>, bool, i64, bool) {
    let (next_sys_opt, next_in_space, next_ship) = match updated_ch {
        Some(ch) if !is_logout => (
            (ch.solar_system_id != 0).then_some(ch.solar_system_id),
            ch.station_id.is_none() && ch.structure_id.is_none() && ch.solar_system_id != 0,
            ch.active_ship_id,
        ),
        _ => (None, false, 0),
    };
    let exited_space_scene = departing.in_space
        && (is_logout || !next_in_space || next_sys_opt != Some(departing.sys_id));
    (next_sys_opt, next_in_space, next_ship, exited_space_scene)
}

/// Executes post-DB / pre-session-finalize registry hooks using the supplied [`TeardownHookTable`].
pub fn run_post_db_pre_finalize_hooks_sync_with_hooks(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
    updated_ch: Option<&CharacterRecord>,
    hooks: &TeardownHookTable,
) {
    let trigger = TransitionTrigger::from_kind(spec.kind);
    let is_logout = matches!(spec.kind, TransitionKind::Logout) || spec.reason == "logout";
    let (next_sys_opt, next_in_space, next_ship, exited_space_scene) =
        compute_space_exit_state(departing, updated_ch, is_logout);

    use TeardownHookAction as A;
    use TeardownSubsystem as S;

    if spec.clear_completed_safe_logoff
        && policy_matches(S::SafeLogoffState, trigger, A::ClearSafeLogoffSilent)
    {
        clear_safe_logoff(&ctx.db, spec.char_id);
    }

    if spec.sync_local_chat
        && policy_matches(S::LocalChatMembership, trigger, A::SyncLocalChatMembership)
    {
        if let Some(ch) = updated_ch {
            let prev_opt =
                if matches!(spec.kind, TransitionKind::CharacterLogin { .. }) || departing.sys_id == 0 {
                    None
                } else {
                    Some(departing.sys_id)
                };
            ctx.sync_character_local_chat(spec.char_id, prev_opt, ch.solar_system_id);
        }
    }

    if policy_matches(S::CloakAndTether, trigger, A::ClearCloakAndWarpSettle)
        && departing.in_space
        && departing.ship_id > 0
        && (exited_space_scene || (next_ship > 0 && next_ship != departing.ship_id))
    {
        clear_ship_cloak_and_warp_settle(ctx, departing, hooks);
    }

    if !is_logout
        && departing.ship_id > 0
        && departing.sys_id != 0
        && next_ship == departing.ship_id
    {
        if let Some(next_sys) = next_sys_opt {
            if next_sys != departing.sys_id {
                if let Err(err) = ctx.systems.transfer_ship_fighter_tubes(
                    departing.sys_id,
                    next_sys,
                    departing.ship_id,
                ) {
                    tracing::error!(
                        char_id = spec.char_id,
                        from_sys = departing.sys_id,
                        to_sys = next_sys,
                        ship_id = departing.ship_id,
                        error = %err,
                        "Failed to transfer ship fighter tubes across system transition"
                    );
                }
            }
        }
    }

    if policy_matches(S::ConcordResponse, trigger, A::CleanupCombatStorageAndSyncConcord) {
        if exited_space_scene {
            prune_alsc_shipping_storage(ctx, spec.char_id);
        }
        if let Some(next_sys) = next_sys_opt.filter(|_| !is_logout && next_in_space && next_ship > 0)
        {
            (hooks.schedule_highsec_criminal_concord_if_needed)(
                ctx, spec.char_id, next_ship, next_sys, ctx.now_unix(),
            );
        }
    }

    if spec.emit_system_wide_effect_stop
        && policy_matches(S::SystemWideEffects, trigger, A::EmitDepartingSystemWideEffectsStopAndSyncInfo)
    {
        emit_departing_system_wide_stops_if_exited(
            ctx,
            spec.char_id,
            departing,
            exited_space_scene,
            hooks,
        );
    }
}

/// Executes post-DB / pre-session-finalize registry hooks: `LocalChatMembership`,
/// `CloakAndTether`, `ConcordResponse`, and departing `SystemWideEffects` stop events.
pub fn run_post_db_pre_finalize_hooks_sync(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
    updated_ch: Option<&CharacterRecord>,
) {
    let hooks = ctx.teardown_hooks();
    run_post_db_pre_finalize_hooks_sync_with_hooks(ctx, spec, departing, updated_ch, &hooks);
    let is_logout = matches!(spec.kind, TransitionKind::Logout) || spec.reason == "logout";
    if is_logout && spec.char_id > 0 {
        ctx.invoke_service_teardown_hooks(
            crate::router::service_layer_bundle::ServiceTeardownTrigger::Logout,
            spec.char_id,
        );
    }
}

/// Ensures `OnUpdateSystemWideEffectsInfo` is emitted after exiting a space scene using the
/// supplied [`TeardownHookTable`].
pub fn run_post_finalize_system_wide_sync_with_hooks(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
    updated_ch: Option<&CharacterRecord>,
    diff: &HashMap<String, (PyRep, PyRep)>,
    emitted_session_changed_to_char: bool,
    hooks: &TeardownHookTable,
) {
    let trigger = TransitionTrigger::from_kind(spec.kind);
    if !spec.emit_system_wide_effect_stop
        || !policy_matches(
            TeardownSubsystem::SystemWideEffects,
            trigger,
            TeardownHookAction::EmitDepartingSystemWideEffectsStopAndSyncInfo,
        )
    {
        return;
    }
    let is_logout = matches!(spec.kind, TransitionKind::Logout) || spec.reason == "logout";
    let (next_sys_opt, next_in_space, _, exited_space_scene) =
        compute_space_exit_state(departing, updated_ch, is_logout);
    if !exited_space_scene {
        return;
    }
    let already_synced = spec.emit_on_session_changed
        && emitted_session_changed_to_char
        && !diff.is_empty()
        && diff.keys().any(|k| {
            matches!(
                k.as_str(),
                "shipid" | "solarsystemid" | "solarsystemid2" | "stationid" | "structureid"
            )
        });
    if !already_synced {
        (hooks.emit_update_system_wide_effects_info)(
            ctx, spec.char_id, next_sys_opt, next_in_space,
        );
    }
}

/// Ensures `OnUpdateSystemWideEffectsInfo` is emitted after exiting a space scene even when
/// `emit_on_session_changed` was skipped (`emit_on_session_changed == false`, empty diff, or `Logout`).
pub fn run_post_finalize_system_wide_sync(
    ctx: &ServerContext,
    spec: &SessionTransitionSpec,
    departing: &DepartingSceneSnapshot,
    updated_ch: Option<&CharacterRecord>,
    diff: &HashMap<String, (PyRep, PyRep)>,
    emitted_session_changed_to_char: bool,
) {
    let hooks = ctx.teardown_hooks();
    run_post_finalize_system_wide_sync_with_hooks(
        ctx,
        spec,
        departing,
        updated_ch,
        diff,
        emitted_session_changed_to_char,
        &hooks,
    );
}

fn run_character_logoff_or_disconnect_teardown_sync_with_hooks(
    ctx: &ServerContext,
    char_id: i64,
    session_opt: Option<&SessionState>,
    hooks: &TeardownHookTable,
    is_explicit_logout: bool,
) {
    use TeardownHookAction as A;
    use TeardownSubsystem as S;

    let pre_ch = ctx.db.get_character(char_id).ok();
    let departing = departing_from_sources(session_opt, pre_ch.as_ref(), true, true);

    let dc = TransitionTrigger::Disconnect;
    if policy_matches(S::TradeSessions, dc, A::CancelOpenTrades) {
        (hooks.cancel_open_trades_for_character)(ctx, char_id);
    }
    if policy_matches(S::SystemWideEffects, dc, A::EmitDepartingSystemWideEffectsStopAndSyncInfo)
        && departing.in_space
    {
        emit_departing_system_wide_stops_if_exited(ctx, char_id, &departing, true, hooks);
        (hooks.emit_update_system_wide_effects_info)(ctx, char_id, None, false);
    }
    if policy_matches(S::DisconnectPresenceAndControl, dc, A::RunDisconnectPresenceAndControlCleanup)
    {
        let held_ship = crate::sp6_lifecycle::handle_character_logoff_or_disconnect_sync(ctx, char_id);
        if policy_matches(S::CloakAndTether, dc, A::ClearCloakAndWarpSettle)
            && held_ship.is_none()
            && departing.in_space
            && departing.ship_id > 0
        {
            clear_ship_cloak_and_warp_settle(ctx, &departing, hooks);
        }
        if policy_matches(S::SelfDestructTimer, dc, A::AbortSelfDestructTimer)
            && held_ship.is_none()
            && departing.ship_id > 0
        {
            abort_self_destruct_for_ship(ctx, departing.ship_id);
        }
        if policy_matches(S::SafeLogoffState, dc, A::ClearSafeLogoffSilent) {
            clear_safe_logoff(&ctx.db, char_id);
        }
        if policy_matches(S::ConcordResponse, dc, A::CleanupCombatStorageAndSyncConcord)
            && departing.in_space
        {
            prune_alsc_shipping_storage(ctx, char_id);
        }
        (hooks.notify_watchlist_presence)(ctx, char_id, false);
        // Disconnect preserves fleet membership for the 120s grace window, boss handover,
        // and pending invites (`#1760`); explicit logout immediately leaves all fleets.
        if is_explicit_logout {
            (hooks.fleet_social_on_character_logout)(ctx, char_id);
        } else {
            (hooks.fleet_social_handle_character_disconnect)(ctx, char_id);
        }
        (hooks.revoke_xmpp_auth_token)(ctx, char_id);
        if let Ok(mut cn) = ctx.systems.cluster_nodes.write() {
            cn.char_rebased_system_gen.remove(&char_id);
        }
    }
    if policy_matches(S::BoundObjects, dc, A::InvalidateScopedBoundObjects) {
        ctx.invalidate_bound_objects_for_session_transition(char_id, 0, None, "logout");
    }

    ctx.scanners_superweapons.clear_hacking_session_for_char(char_id);
    ctx.clear_notifications_for_char(char_id);
}

/// Executes the full declarative `TransitionTrigger::Disconnect` teardown pipeline using the
/// supplied [`TeardownHookTable`].
pub fn run_disconnect_teardown_sync_with_hooks(
    ctx: &ServerContext,
    char_id: i64,
    session_opt: Option<&SessionState>,
    hooks: &TeardownHookTable,
) {
    run_character_logoff_or_disconnect_teardown_sync_with_hooks(
        ctx,
        char_id,
        session_opt,
        hooks,
        false,
    );
}

/// Executes the full character logoff teardown pipeline for explicit logout
/// (`authentication.Logout` / `userSvc.UserLogOffCharacter`) using the supplied
/// [`TeardownHookTable`].
pub fn run_explicit_logout_teardown_sync_with_hooks(
    ctx: &ServerContext,
    char_id: i64,
    session_opt: Option<&SessionState>,
    hooks: &TeardownHookTable,
) {
    run_character_logoff_or_disconnect_teardown_sync_with_hooks(
        ctx,
        char_id,
        session_opt,
        hooks,
        true,
    );
}

/// Executes the full declarative `TransitionTrigger::Disconnect` teardown pipeline.
pub fn run_disconnect_teardown_sync(
    ctx: &ServerContext,
    char_id: i64,
    session_opt: Option<&SessionState>,
) {
    let hooks = ctx.teardown_hooks();
    run_disconnect_teardown_sync_with_hooks(ctx, char_id, session_opt, &hooks);
    if char_id > 0 {
        ctx.invoke_service_teardown_hooks(
            crate::router::service_layer_bundle::ServiceTeardownTrigger::Disconnect,
            char_id,
        );
    }
}

/// Executes the full character teardown pipeline for explicit logout (`authentication.Logout` /
/// `userSvc.UserLogOffCharacter`).
pub fn run_explicit_logout_teardown_sync(
    ctx: &ServerContext,
    char_id: i64,
    session_opt: Option<&SessionState>,
) {
    let hooks = ctx.teardown_hooks();
    run_explicit_logout_teardown_sync_with_hooks(ctx, char_id, session_opt, &hooks);
    if char_id > 0 {
        ctx.invoke_service_teardown_hooks(
            crate::router::service_layer_bundle::ServiceTeardownTrigger::Logout,
            char_id,
        );
    }
}

#[cfg(test)]
#[path = "teardown_registry_tests.rs"]
mod tests;
