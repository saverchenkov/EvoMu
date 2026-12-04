//! Secure fallback handler for fleet Command Burst (`group 1770`) `dogmaIM.Activate` / `Deactivate`
//! when the active ship ball is spawned in space without a full hull `InventoryItemRecord` (`#477`).
//!
//! Delegates downward to [`crate::services::tactical_modules::handle_fleet_burst_fallback_with_scope`]
//! while supplying the canonical fleet command boost-scope rule from `fleet_social`.

#![forbid(unsafe_code)]

use crate::router::ServerContext;
use eve_machonet::SessionState;
use eve_proto::{BridgeRpcError, PyRep};

pub(in crate::services) async fn handle_fleet_burst_fallback(
    ctx: &ServerContext,
    session: &SessionState,
    service: &str,
    method: &str,
    args: &[PyRep],
) -> Option<Result<PyRep, BridgeRpcError>> {
    crate::services::tactical_modules::handle_fleet_burst_fallback_with_scope(
        ctx,
        session,
        service,
        method,
        args,
        crate::services::fleet_social::is_in_fleet_boost_scope,
    )
    .await
}

#[cfg(test)]
#[path = "corp_registry_burst_fallback_edges_tests.rs"]
mod corp_registry_burst_fallback_edges_tests;
