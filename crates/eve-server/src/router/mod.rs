//! Authenticated RPC and Quasar protobuf router (`M1`–`M8`).
//!
//! Encapsulates `ServerContext` initialization, remote object binding (`MachoBindObject`),
//! session validation, and central RPC dispatch across the 12 modular domain services.

pub mod binding;
pub mod binding_auth;
mod binding_effects;
pub(crate) mod binding_transition_policy;
pub mod cache_notifications;
#[cfg(test)]
mod canonical_wire_cov_unit_tests;
#[cfg(test)]
mod canonical_wire_regression_tests;
pub mod client_wire;
pub mod context;
mod context_charges;
mod context_clock;
mod context_ewar_cooldowns;
mod context_runtime_persistence;
pub mod context_skills_boosters;
pub mod delta_commit_listener;
mod delta_item_corp;
mod delta_item_recipients;
pub mod delta_item_switch;
pub mod delta_projection;
pub mod destiny_delivery_policy;
pub mod dispatch;
mod dispatch_active_char;
pub mod esi_http;
pub mod esi_runtime_state;
pub mod notify_registry;
pub mod notify_registry_emit;
#[cfg(any(test, feature = "testkit"))]
pub mod notify_shape_check;
pub mod notify_types;
pub mod reply_registry;
pub mod rpc_args;
pub mod rpc_fault_policy;
pub mod rpc_read_set;
pub mod rpc_registry;
pub mod service_layer_bundle;
pub mod service_runtime_state;
pub mod session;
pub mod session_transition;
pub mod slash_registry;
pub mod startup_seeds;
pub mod teardown_registry;
#[cfg(any(test, feature = "testkit"))]
pub mod fixture_census;
#[cfg(any(test, feature = "testkit"))]
pub mod test_context;

pub use binding::{SessionCleanupGuard, SessionCloseEvent, SessionEndReason};
pub use cache_notifications::*;
pub use context::*;
#[cfg(any(test, feature = "testkit"))]
pub use test_context::TestContext;
pub use delta_projection::{
    materialize_pending_notifications, project_fit_attribute_diff, resolve_all_notifications,
    resolve_projected_recipients, DefaultDeltaProjection, DefaultGodmaFitHook, DeltaProjection,
    DeltaProjectionHook, DeltaProjectionInput, DeltaSink, DeltaStateCache, FitProjectionDiff,
    FitProjectionSnapshot, OnlineCharacterLookup, PlexDelta, ProjectedNotification,
    ProjectedTarget, ResolvedNotification,
};
pub use dispatch::box_fut;
pub use eve_proto::{
    ClientError, IskCents, UserErrorArg, UserErrorKey, UserErrorPresentation,
    UI_LABEL_SHIP_TOO_LARGE, V24_PROGRAMMATIC_USER_ERROR_KEYS,
};
pub use reply_registry::{into_client_reply, ToClient};
pub use rpc_args::{check_str_bounds, check_str_rep_max, RpcArgs};
pub use service_layer_bundle::{
    ClockAdvanceContext, ContextClockAdvanceHook, ContextGameplayEventHook, ContextLifecycleHook,
    ContextSessionSyncHook, ContextShipGangBurstHook, ContextTickHook, ServiceGameplayEvent,
    ServiceLayerBundle, ServiceTeardownHook, ServiceTeardownTrigger,
};
pub use session_transition::*;
pub use teardown_registry::*;

/// Canonical MachoNet error code returned for unimplemented RPC methods.
pub const ERR_UNIMPLEMENTED: &str = "UnimplementedRPC";

/// Shared insufficient-role error for senior GM service endpoints (`ROLE_SENIOR_GM_MASK`).
pub fn insufficient_senior_gm_role_err(
    session: &eve_machonet::SessionState,
    rpc: &str,
) -> eve_proto::BridgeRpcError {
    eve_proto::BridgeRpcError::insufficient_role(
        eve_machonet::service_roles::ROLE_SENIOR_GM_MASK,
        session.role,
        rpc,
        format!("{rpc} requires ROLE_GMH, ROLE_GML, ROLE_GMS, or ROLE_ADMIN"),
    )
}

#[cfg(test)]
mod binding_deep_extra_unit_tests;
#[cfg(test)]
mod binding_hooks_and_skills_extra_unit_tests;
#[cfg(test)]
mod cache_notifications_deep_extra_unit_tests;
#[cfg(test)]
pub(crate) mod context_test_helpers_tests;
#[cfg(test)]
mod delta_item_recipients_tests;
#[cfg(test)]
mod delta_item_switch_e2e_tests;
#[cfg(test)]
mod delta_projection_tests;
#[cfg(test)]
mod dispatch_deep_extra_unit_tests;
#[cfg(test)]
mod notify_registry_tests;
#[cfg(test)]
mod session_sync_object_binding_security_tests;
#[cfg(test)]
mod router_advanced_branches_tests;
#[cfg(test)]
mod runtime_persistence_tests;
#[cfg(test)]
mod session_context_deep_extra_unit_tests;
#[cfg(test)]
mod tests;
