//! `economy` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::service_layer_bundle::{ContextTickHook, ServiceLayerBundle};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};
use crate::router::ServerContext;

/// Compiled RPC modules owned by the `economy` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/lp_store.rs",
        rpcs: crate::services::lp_store::RPCS,
    },
    CompiledRpcModule {
        file: "services/mining_advanced.rs",
        rpcs: crate::services::mining_advanced::RPCS,
    },
    CompiledRpcModule {
        file: "services/mining_compression.rs",
        rpcs: crate::services::mining_advanced::mining_compression::RPCS,
    },
    CompiledRpcModule {
        file: "services/industry_facilities_bps.rs",
        rpcs: crate::services::industry_pi::industry_facilities_bps::RPCS,
    },
    CompiledRpcModule {
        file: "services/pi_colonies.rs",
        rpcs: crate::services::industry_pi::pi_colonies::RPCS,
    },
    CompiledRpcModule {
        file: "services/pi_orbital_registry.rs",
        rpcs: crate::services::industry_pi::pi_orbital_registry::RPCS,
    },
    CompiledRpcModule {
        file: "services/pi_orbitals_gm.rs",
        rpcs: crate::services::industry_pi::pi_orbitals_gm::RPCS,
    },
    CompiledRpcModule {
        file: "services/pi_orbitals.rs",
        rpcs: crate::services::industry_pi::pi_orbitals::RPCS,
    },
    CompiledRpcModule {
        file: "services/market_orders_escrow.rs",
        rpcs: crate::services::market_trading::market_orders_escrow::RPCS,
    },
    CompiledRpcModule {
        file: "services/inventory_stacking_ops.rs",
        rpcs: crate::services::inventory_stacking::inventory_stacking_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/contracts_service.rs",
        rpcs: crate::services::contracts_service::RPCS,
    },
    CompiledRpcModule {
        file: "services/market_contracts.rs",
        rpcs: crate::services::market_contracts::RPCS,
    },
    CompiledRpcModule {
        file: "services/wallet_serverops.rs",
        rpcs: crate::services::wallet_serverops::RPCS,
    },
    CompiledRpcModule {
        file: "services/market_trading.rs",
        rpcs: crate::services::market_trading::RPCS,
    },
    CompiledRpcModule {
        file: "services/wallet_ledger.rs",
        rpcs: crate::services::wallet_ledger::RPCS,
    },
    CompiledRpcModule {
        file: "services/inventory_bound.rs",
        rpcs: crate::services::inventory_bound::RPCS,
    },
    CompiledRpcModule {
        file: "services/industry_pi.rs",
        rpcs: crate::services::industry_pi::RPCS,
    },
    CompiledRpcModule {
        file: "services/industry_job_queries.rs",
        rpcs: crate::services::industry_pi::industry_job_queries::RPCS,
    },
    CompiledRpcModule {
        file: "services/industry_jobs.rs",
        rpcs: crate::services::industry_pi::industry_jobs::RPCS,
    },
    CompiledRpcModule {
        file: "services/industry_jobs_lifecycle.rs",
        rpcs: crate::services::industry_pi::industry_jobs::industry_jobs_lifecycle::RPCS,
    },
    CompiledRpcModule {
        file: "services/wallet_services_ext.rs",
        rpcs: crate::services::wallet_services_ext::RPCS,
    },
    CompiledRpcModule {
        file: "services/inventory_fitting_rpc.rs",
        rpcs: crate::services::inventory_fitting_rpc::RPCS,
    },
    CompiledRpcModule {
        file: "services/mining_sites.rs",
        rpcs: crate::services::mining_sites::RPCS,
    },
    CompiledRpcModule {
        file: "services/fast_checkout_and_activity.rs",
        rpcs: crate::services::fast_checkout_and_activity::RPCS,
    },
    CompiledRpcModule {
        file: "services/hypernet_raffle_ops.rs",
        rpcs: crate::services::hypernet_raffle_ops::RPCS,
    },
];

/// RPC family descriptor for `economy`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "economy",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `economy` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `economy`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "economy",
    commands: SLASH_COMMANDS,
};

fn run_sweep_expired_contracts_and_notify(ctx: &ServerContext, now_unix: i64) {
    let _ = crate::services::contracts_service::sweep_expired_contracts_and_notify(
        ctx,
        u64::try_from(now_unix).unwrap_or(0),
    );
}

/// Ordered periodic server-clock tick hooks owned by the `economy` service layer.
pub const ECONOMY_PERIODIC_TICK_HOOKS: &[ContextTickHook] = &[ContextTickHook {
    name: "economy.sweep_expired_contracts_and_notify",
    handler: run_sweep_expired_contracts_and_notify,
}];

/// Pre-extraction [`ServiceLayerBundle`] carrying `economy` periodic tick hooks (`#1682` Track 5c).
pub const fn economy_lifecycle_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("economy_lifecycle")
        .with_periodic_tick_hooks(ECONOMY_PERIODIC_TICK_HOOKS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use eve_db::{ContractRecord, WorldRepository};

    #[test]
    fn economy_lifecycle_bundle_exposes_only_periodic_tick_hooks_and_sweeps_contracts() {
        let bundle = economy_lifecycle_bundle();
        assert_eq!(bundle.name, "economy_lifecycle");
        assert!(bundle.rpc_descriptors.is_empty());
        assert!(bundle.slash_descriptors.is_empty());
        assert!(bundle.startup_hooks.is_empty());
        assert!(bundle.gateway_startup_hooks.is_empty());
        assert!(bundle.teardown_registrations.is_empty());
        assert!(bundle.teardown_hooks.is_empty());
        assert!(bundle.quasar_service_registrars.is_empty());
        assert!(bundle.quasar_event_hooks.is_empty());
        assert!(bundle.context_startup_hooks.is_empty());
        assert!(bundle.downtime_hooks.is_empty());
        assert!(bundle.gameplay_event_hooks.is_empty());
        assert_eq!(
            bundle
                .periodic_tick_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["economy.sweep_expired_contracts_and_notify"]
        );

        let db = Arc::new(WorldRepository::new_empty());
        let now_unix = db.clock().now_unix_secs();
        db.with_mut_snapshot(|snap| {
            eve_db::WorldRepository::populate_demo_snapshot(snap);
            snap.contracts.insert(
                991_001,
                ContractRecord {
                    contract_id: 991_001,
                    issuer_id: 90_000_001,
                    issuer_corp_id: 98_000_001,
                    assignee_id: 0,
                    acceptor_id: None,
                    contract_type: "Courier".to_string(),
                    status: "Outstanding".to_string(),
                    availability: "Public".to_string(),
                    start_station_id: 60_003_760,
                    end_station_id: 60_003_760,
                    expiration_unix: now_unix + 30,
                    ..Default::default()
                },
            );
        });
        let ctx = ServerContext::with_repository(db);
        assert!(ctx
            .installed_service_layer_bundles()
            .contains(&"economy_lifecycle"));
        ctx.advance_secs(60);
        let status = ctx
            .db
            .with_snapshot(|snap| snap.contracts.get(&991_001).map(|c| c.status.clone()));
        assert_ne!(status.as_deref(), Some("Outstanding"));
    }
}
