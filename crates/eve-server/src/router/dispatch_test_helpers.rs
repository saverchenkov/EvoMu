//! Test-only forwarding shim keeping external `eve-server-it` suites compiling
//! without introducing `runtime -> world-sim` edges in `router/dispatch.rs` or
//! `router/dispatch_test_helpers.rs` (`#1681`).

/// Test-only helper delegating to the registered `mining_sites::seed_system_mining_sites_from_sde` hook.
pub async fn seed_system_mining_sites_from_sde(
    ctx: &crate::router::ServerContext,
    sys_id: u32,
) {
    crate::router::service_runtime_state::invoke_seed_mining_sites_test_hook(ctx, sys_id).await;
}
