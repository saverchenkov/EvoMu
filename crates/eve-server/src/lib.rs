//! `eve-server` — Library exports for the `EvoMu` EVE Online server emulator.

#![forbid(unsafe_code)]
#![deny(clippy::large_futures)]

pub mod bug_reporting;
pub mod combat;
pub mod config;
pub mod critical_log;
pub mod domain;
pub mod esi;
pub mod flight_recorder;
pub mod formulas;
pub mod living_world;
pub mod living_world_haulers;
pub mod log_ring_buffer;
pub mod quasar_gateway;
pub mod rng;
pub mod macho_listener;
pub mod ops_metrics;
pub mod outbound_scene_scope;
pub mod outbound_sequencer;
pub mod router;
pub mod sequencer_invariants;
pub mod services;
pub mod sp6_lifecycle;
pub mod sso;
pub mod starter_characters;
pub mod static_data;
pub mod system_actor;
pub mod world_seeder;
pub mod lifecycle;
pub mod ops_telemetry;
pub mod warn_limiter;

pub use services::inventory_fitting::{dna_to_fitting, fitting_to_dna, saved_fitting_to_dna};

pub(crate) use services::runtime_hooks::{
    GatewayChatModerationState, GatewayProgressionManagers,
};

#[inline]
pub(crate) fn default_quasar_gateway_wiring(
    db: &std::sync::Arc<eve_db::WorldRepository>,
    sde: &std::sync::Arc<eve_sde::SdeRegistry>,
) -> (
    std::sync::Arc<GatewayProgressionManagers>,
    std::sync::Arc<GatewayChatModerationState>,
    quasar_gateway::QuasarGatewayHooks,
) {
    services::runtime_hooks::default_quasar_gateway_wiring(db, sde)
}

#[inline]
pub(crate) fn default_gateway_startup_seeds(
) -> &'static [router::startup_seeds::GatewayStartupSeedEntry] {
    services::runtime_hooks::DEFAULT_GATEWAY_STARTUP_SEEDS
}

#[inline]
pub(crate) fn default_startup_global_seeds(
) -> &'static [router::startup_seeds::StartupGlobalSeedEntry] {
    services::runtime_hooks::DEFAULT_STARTUP_GLOBAL_SEEDS
}

#[inline]
pub(crate) fn default_special_site_global_seeds(
) -> &'static [router::startup_seeds::SpecialSiteGlobalSeedEntry] {
    services::runtime_hooks::DEFAULT_SPECIAL_SITE_GLOBAL_SEEDS
}

#[cfg(any(test, feature = "testkit"))]
#[inline]
pub(crate) fn default_special_sites_fixture_hooks(
) -> &'static router::startup_seeds::SpecialSitesFixtureHooks {
    &services::runtime_hooks::DEFAULT_SPECIAL_SITES_FIXTURE_HOOKS
}

#[inline]
pub(crate) fn default_teardown_hooks() -> &'static router::teardown_registry::TeardownHookTable {
    &services::runtime_hooks::DEFAULT_TEARDOWN_HOOKS
}

/// Default ESI HTTP request delegation hook wired into [`router::ServerContext`] and
/// [`eve_server_bin`] until `crates/eve-esi` is extracted out of `eve-server` (`#1680`).
#[inline]
pub fn default_esi_http_handler() -> std::sync::Arc<dyn router::esi_http::EsiHttpHandler> {
    std::sync::Arc::new(router::esi_http::EsiHttpDelegate(
        esi::handle_sso_delegated_esi_request,
    ))
}

use services::descriptors as service_descriptors;

/// Returns all compiled per-family RPC descriptors for the workspace (`#1681`).
pub const fn default_rpc_family_descriptors()
    -> &'static [router::rpc_registry::RpcFamilyDescriptor]
{
    service_descriptors::ALL_RPC_FAMILY_DESCRIPTORS
}

/// Flat slice of all compiled RPC modules concatenated from [`default_rpc_family_descriptors`].
pub const DEFAULT_COMPILED_RPC_MODULES: &'static [router::rpc_registry::CompiledRpcModule] =
    service_descriptors::ALL_COMPILED_RPC_MODULES;

/// Returns all compiled per-family slash-command descriptors for the workspace (`#1681`).
pub const fn default_slash_family_descriptors()
    -> &'static [router::slash_registry::SlashFamilyDescriptor]
{
    service_descriptors::ALL_SLASH_FAMILY_DESCRIPTORS
}

/// Flat, alphabetically sorted slice of all slash commands concatenated from
/// [`default_slash_family_descriptors`].
pub const DEFAULT_SLASH_COMMAND_ENTRIES: &'static [router::slash_registry::SlashCommandEntry] =
    service_descriptors::ALL_SLASH_COMMAND_ENTRIES;

#[cfg(any(test, feature = "testkit"))]
pub mod probe_test_helpers;

#[cfg(any(test, feature = "testkit"))]
pub(crate) use eve_testkit::{lock_test_env_read, TestEnvReadGuard};
#[cfg(test)]
pub(crate) use eve_testkit::{lock_test_env_write, TestEnvWriteGuard};

/// Resolves `eve_sde::SdeRegistry::default_db_path()` and invokes `f` under a shared test-env
/// read guard so concurrent `EVOMU_SDE_PATH` poisoning tests cannot race with fallback loaders.
#[inline]
pub(crate) fn with_default_sde_db_path<R>(f: impl FnOnce(&std::path::Path) -> R) -> R {
    #[cfg(any(test, feature = "testkit"))]
    let _env_guard = lock_test_env_read();
    let path = eve_sde::SdeRegistry::default_db_path();
    f(&path)
}

#[cfg(test)]
mod config_starter_state_deep_extra_unit_tests;
#[cfg(test)]
mod fast_checkout_plex_tests;
#[cfg(test)]
mod fast_checkout_offers_and_tokens_tests;
#[cfg(test)]
mod flight_recorder_misc_deep_extra_unit_tests;
#[cfg(test)]
mod formulas_extra_unit_tests;
#[cfg(test)]
mod living_world_seeder_deep_extra_unit_tests;
#[cfg(test)]
mod lifecycle_bug_reporting_deep_extra_unit_tests;
#[cfg(test)]
mod macho_listener_deep_extra_unit_tests;
#[cfg(test)]
mod quasar_gateway_deep_extra_unit_tests;
#[cfg(test)]
mod quasar_grpc_unit_tests;
#[cfg(test)]
mod bug_reporting_cluster_salvage_security_tests;
#[cfg(test)]
mod rng_extra_unit_tests;
#[cfg(test)]
mod sp6_system_actor_edge_unit_tests;
#[cfg(test)]
mod starter_characters_deep_extra_unit_tests;
#[cfg(test)]
mod server_core_cov_unit_tests;
#[cfg(test)]
mod combat_ship_fit_edge_unit_tests;
