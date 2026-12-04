//! `structures` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};

/// Compiled RPC modules owned by the `structures` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/fw_enlistment.rs",
        rpcs: crate::services::fw_enlistment::RPCS,
    },
    CompiledRpcModule {
        file: "services/fw_gameplay_rpc.rs",
        rpcs: crate::services::fw_gameplay::fw_gameplay_rpc::RPCS,
    },
    CompiledRpcModule {
        file: "services/sov_warzone_dynamic.rs",
        rpcs: crate::services::sov_warzone_dynamic::RPCS,
    },
    CompiledRpcModule {
        file: "services/structure_profiles_directory.rs",
        rpcs: crate::services::station_structure::structure_profiles_directory::RPCS,
    },
    CompiledRpcModule {
        file: "services/structure_profiles_rpc.rs",
        rpcs: crate::services::station_structure::structure_profiles_rpc::RPCS,
    },
    CompiledRpcModule {
        file: "services/structure_upwell_ops.rs",
        rpcs: crate::services::station_structure::structure_upwell_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/structure_acl_defense_rules.rs",
        rpcs: crate::services::structure_acl_defense_rules::RPCS,
    },
    CompiledRpcModule {
        file: "services/station_structure.rs",
        rpcs: crate::services::station_structure::RPCS,
    },
    CompiledRpcModule {
        file: "services/sov_fw_insurgency.rs",
        rpcs: crate::services::sov_fw_insurgency::RPCS,
    },
    CompiledRpcModule {
        file: "services/sov_services.rs",
        rpcs: crate::services::sov_services::RPCS,
    },
    CompiledRpcModule {
        file: "services/fw_services.rs",
        rpcs: crate::services::fw_services::RPCS,
    },
    CompiledRpcModule {
        file: "services/fw_insurgency.rs",
        rpcs: crate::services::sov_fw_insurgency::fw_insurgency::RPCS,
    },
];

/// RPC family descriptor for `structures`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "structures",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `structures` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `structures`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "structures",
    commands: SLASH_COMMANDS,
};
