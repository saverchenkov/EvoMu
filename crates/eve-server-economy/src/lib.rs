//! `eve-server-economy` — Extracted economy domain service layer crate (`#1678`, `#1682`).
//!
//! Owns regional market orders, escrow and corporate authorization, price history, contracts,
//! industry facilities, blueprints, jobs and rigs, planetary industry and orbital customs,
//! loyalty-point stores, wallet ledger/serverops/direct trade, repairshop, fast checkout,
//! hypernet raffles, and Quasar economy/planetary-industry gateway handlers.
//! Wires all RPC tables, read-only rules, teardown hooks, Quasar gateway registrars, and
//! periodic tick hooks into [`eve_server::router::ServerContext`] via [`service_layer_bundle`].

#![forbid(unsafe_code)]
#![deny(clippy::large_futures)]

// Re-export `eve_server` top-level items while shadowing `services` with our local explicit
// `pub mod services` facade so moved modules keep `crate::services::…` paths collision-free.
#[allow(unused_imports)]
pub(crate) use eve_server::*;

pub mod services;

use std::sync::Arc;

use eve_db::WorldRepository;
use eve_proto::quasar::QuasarDescriptorRegistry;
use eve_sde::SdeRegistry;

use crate::quasar_gateway::{PublicGatewayRouter, QuasarServiceRegistration};
use crate::router::rpc_fault_policy::RpcFaultPolicyRule;
use crate::router::rpc_registry::CompiledRpcModule;
use crate::router::service_layer_bundle::ServiceLayerBundle;
use crate::router::teardown_registry::{
    TeardownHookHandler, TeardownHookId, TeardownHookRegistration,
};

fn register_economy_quasar_pi_gateway(
    router: &PublicGatewayRouter,
    db: &Arc<WorldRepository>,
    sde: &Arc<SdeRegistry>,
) {
    services::quasar_economy_planetary_industry::register_economy_planetary_industry_handlers(
        router,
        Arc::clone(db),
        Arc::clone(sde),
        Arc::clone(&router.descriptors),
    );
}

/// Ordered Quasar Public Gateway service registrars owned by `eve-server-economy`.
pub const ECONOMY_QUASAR_SERVICE_REGISTRARS: &[QuasarServiceRegistration] =
    &[QuasarServiceRegistration {
        name: "quasar_economy_planetary_industry",
        register: register_economy_quasar_pi_gateway,
    }];

/// Re-exported descriptor registration helper so test harnesses can inspect gateway handler wiring.
pub fn register_economy_gateway_handlers_with_descriptors(
    router: &PublicGatewayRouter,
    db: Arc<WorldRepository>,
    sde: Arc<SdeRegistry>,
    descriptors: Arc<QuasarDescriptorRegistry>,
) {
    services::quasar_economy_planetary_industry::register_economy_planetary_industry_handlers(
        router,
        db,
        sde,
        descriptors,
    );
}

/// Ordered per-character teardown slot registrations owned by `eve-server-economy`.
pub const ECONOMY_TEARDOWN_REGISTRATIONS: &[TeardownHookRegistration] =
    &[TeardownHookRegistration {
        id: TeardownHookId::CancelOpenTradesForCharacter,
        handler: TeardownHookHandler::CancelOpenTrades(
            services::wallet_services_ext::cancel_open_trades_for_character,
        ),
    }];

/// Sorted list of handler-audited read-only `(service, method)` RPC pairs owned by `eve-server-economy` (`52` entries).
pub const ECONOMY_READ_ONLY_RPCS: &[(&str, &str)] = &[
    ("FastCheckoutService", "GetTestingConfiguration"),
    ("FastCheckoutService", "IsFastCheckoutEnabledForUser"),
    ("FastCheckoutService", "get_tutorial_completion_status"),
    ("FastCheckoutService", "is_enabled"),
    ("LPStoreMgr", "GetAvailableOffersFromCorp"),
    ("LPSvc", "GetAllMyCharacterWalletLPBalances"),
    ("LPSvc", "GetAllMyCorporationWalletLPBalances"),
    ("RWManager", "get_closest_rw_stations"),
    ("RWManager", "solarsystem_contains_rw_instances"),
    ("account", "GetEntryTypes"),
    ("account", "GetTransactions"),
    ("activityMgr", "GetActivitiesPopState"),
    ("activityMgr", "GetActivityBadgeStatuses"),
    ("blueprintManager", "GetBlueprintData"),
    ("blueprintManager", "GetBlueprintDataByOwner"),
    ("blueprintManager", "GetLimits"),
    ("contractProxy", "GetLoginInfo"),
    ("facilityManager", "GetFacilities"),
    ("facilityManager", "GetFacilitiesByID"),
    ("facilityManager", "GetFacility"),
    ("facilityManager", "GetFacilityLocations"),
    ("facilityManager", "GetMaxActivityModifiers"),
    ("industryManager", "GetJob"),
    ("industryManager", "GetJobCounts"),
    ("industryManager", "GetJobsByOwner"),
    ("map", "GetIndustryCostModifier"),
    ("map", "GetIndustryJobsOverLast24Hours"),
    ("marketProxy", "CharGetTransactions"),
    ("marketProxy", "CorpGetTransactions"),
    ("marketProxy", "GetCharEscrow"),
    ("marketProxy", "GetCharOrders"),
    ("marketProxy", "GetMarketGroupTypes"), // rpc-lint: allow legacy marketProxy method migrated 1:1 from market_trading::handle
    ("marketProxy", "GetMarketGroups"),
    ("marketProxy", "GetNewPriceHistory"),
    ("marketProxy", "GetOldPriceHistory"),
    ("marketProxy", "GetTypesInMarketGroup"), // rpc-lint: allow legacy marketProxy method migrated 1:1 from market_trading::handle
    ("planetMgr", "GMGetCompleteResource"),
    ("planetMgr", "GMGetLocalDistributionReport"),
    ("planetMgr", "GMGetSynchedServerState"),
    ("planetMgr", "GetCommandCenterLevel"),
    ("planetMgr", "GetCommandPinsForPlanet"),
    ("planetMgr", "GetExtractorsForPlanet"),
    ("planetMgr", "GetFullNetworkForOwner"),
    ("planetOrbitalRegistryBroker", "GetSettingsInfo"),
    ("planetOrbitalRegistryBroker", "GetTaxRate"),
    ("raffleProxy", "AmIBanned"),
    ("rewardMgr", "GetRewardLPLogs"),
    ("storeManager", "GetCategories"),
    ("storeManager", "GetProducts"),
    ("storeManager", "get_categories"),
    ("storeManager", "get_offers"),
    ("storeManager", "get_products"),
];

/// Declarative RPC fault-policy rules owned by `eve-server-economy` (`0` overrides; all economy errors propagate).
pub const ECONOMY_FAULT_POLICY_RULES: &[RpcFaultPolicyRule] = &[];

/// Returns all compiled RPC modules owned by `eve-server-economy`.
pub const fn compiled_rpc_modules() -> &'static [CompiledRpcModule] {
    services::descriptors::economy::RPC_MODULES
}

/// Complete [`ServiceLayerBundle`] wiring the extracted `economy` service layer into a
/// [`ServerContext`].
pub const fn service_layer_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("economy")
        .with_rpc_descriptors(&[services::descriptors::economy::RPC_DESCRIPTOR])
        .with_read_only_rpcs(ECONOMY_READ_ONLY_RPCS)
        .with_fault_policy_rules(ECONOMY_FAULT_POLICY_RULES)
        .with_slash_descriptors(&[services::descriptors::economy::SLASH_DESCRIPTOR])
        .with_teardown_registrations(ECONOMY_TEARDOWN_REGISTRATIONS)
        .with_quasar_service_registrars(ECONOMY_QUASAR_SERVICE_REGISTRARS)
        .with_periodic_tick_hooks(services::descriptors::economy::ECONOMY_PERIODIC_TICK_HOOKS)
}

#[cfg(test)]
#[path = "economy_test_helpers_tests.rs"]
pub mod test_helpers;

#[cfg(test)]
mod fast_checkout_offers_and_tokens_tests;

#[cfg(test)]
mod economy_router_dispatch_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    fn workspace_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root two levels above crates/eve-server-economy")
            .to_path_buf()
    }

    #[test]
    fn compiled_rpc_module_files_match_disk_and_have_non_empty_entries() {
        let root = workspace_root();
        let services_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/services");
        let mut registered_files = BTreeSet::new();

        for module in compiled_rpc_modules() {
            assert!(
                registered_files.insert(module.file),
                "duplicate module path in eve-server-economy RPC_MODULES: {}",
                module.file
            );
            assert!(
                !module.rpcs.is_empty(),
                "economy module {} must export at least one RPCS entry",
                module.file
            );
            let full = root.join(module.file);
            assert!(
                full.is_file(),
                "compiled economy RPC module missing on disk: {}",
                full.display()
            );
        }

        // Guard against orphan service files in `crates/eve-server-economy/src/services/` declaring
        // `const RPCS` without being included in `descriptors::economy::RPC_MODULES`.
        for entry in std::fs::read_dir(&services_dir).expect("read eve-server-economy src/services") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .expect("utf-8 file name");
            if file_name == "mod.rs"
                || file_name.ends_with("_tests.rs")
                || file_name.ends_with("_unit_tests.rs")
                || file_name.ends_with("_edges_tests.rs")
            {
                continue;
            }
            let raw = std::fs::read_to_string(&path).expect("read economy service source");
            if raw.contains("const RPCS: &[RpcEntry]") {
                let rel_key = format!("crates/eve-server-economy/src/services/{file_name}");
                assert!(
                    registered_files.contains(rel_key.as_str()),
                    "unregistered RPCS module in eve-server-economy: {rel_key}"
                );
            }
        }
    }

    #[test]
    fn economy_read_only_rpcs_are_sorted_unique_and_registered_as_read_on_bundle_context() {
        for pair in ECONOMY_READ_ONLY_RPCS.windows(2) {
            assert!(
                pair[0] < pair[1],
                "ECONOMY_READ_ONLY_RPCS must be strictly sorted and unique; found {:?} before {:?}",
                pair[0],
                pair[1]
            );
        }
        let ctx = crate::test_helpers::test_ctx();
        let reg = &ctx.rpc_registry;
        for &(svc, meth) in ECONOMY_READ_ONLY_RPCS {
            let entry = reg
                .lookup(svc, meth)
                .unwrap_or_else(|| panic!("missing economy read-only entry for {svc}.{meth}"));
            assert_eq!(
                entry.access,
                crate::router::rpc_registry::RpcAccess::Read,
                "expected Read access for {svc}.{meth}"
            );
        }
        assert!(reg.validate_fault_policy_table(ECONOMY_FAULT_POLICY_RULES).is_ok());
    }

    #[test]
    fn economy_bundle_wires_teardown_quasar_and_sde_runtime_hooks() {
        let bare_ctx = crate::router::ServerContext::with_repository(Arc::new(
            WorldRepository::with_demo_seed(),
        ));
        assert!(
            bare_ctx
                .sde
                .get_runtime_hook::<crate::sp6_lifecycle::ClusterTickEconomyHooks>()
                .is_none(),
            "bare eve-server ServerContext without economy bundle must not install economy SDE hooks"
        );

        let econ_ctx = bare_ctx.with_service_layer_bundle(service_layer_bundle());
        assert!(econ_ctx
            .installed_service_layer_bundles()
            .contains(&"economy"));
        assert!(
            econ_ctx
                .sde
                .get_runtime_hook::<crate::sp6_lifecycle::ClusterTickEconomyHooks>()
                .is_some(),
            "economy bundle must register ClusterTickEconomyHooks"
        );
        assert!(
            econ_ctx
                .sde
                .get_runtime_hook::<services::serverops_cluster::ServerOpsEconomyHooks>()
                .is_some(),
            "economy bundle must register ServerOpsEconomyHooks"
        );
        assert!(
            econ_ctx
                .sde
                .get_runtime_hook::<services::inventory_fitting::fitting_saved_multifit::RepairServiceEconomyHooks>()
                .is_some(),
            "economy bundle must register RepairServiceEconomyHooks"
        );
        assert_eq!(
            econ_ctx.teardown_hooks().cancel_open_trades_for_character as *const () as usize,
            services::wallet_services_ext::cancel_open_trades_for_character as *const () as usize,
            "economy bundle must override CancelOpenTradesForCharacter teardown hook"
        );
    }
}
