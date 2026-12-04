//! `economy` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};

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
