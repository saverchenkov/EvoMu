//! `pve` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};

/// Compiled RPC modules owned by the `pve` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/pve_incursion_sites.rs",
        rpcs: crate::services::pve_incursion_sites::RPCS,
    },
    CompiledRpcModule {
        file: "services/insurgency_services.rs",
        rpcs: crate::services::insurgency_services::RPCS,
    },
    CompiledRpcModule {
        file: "services/abyssal_void_mgr.rs",
        rpcs: crate::services::abyssal_void_mgr::RPCS,
    },
    CompiledRpcModule {
        file: "services/agents_missions.rs",
        rpcs: crate::services::agents_missions::RPCS,
    },
    CompiledRpcModule {
        file: "services/pve_special_sites.rs",
        rpcs: crate::services::pve_special_sites::RPCS,
    },
    CompiledRpcModule {
        file: "services/agents_missions_rpc.rs",
        rpcs: crate::services::agents_missions_rpc::RPCS,
    },
    CompiledRpcModule {
        file: "services/pve_exploration.rs",
        rpcs: crate::services::pve_exploration::RPCS,
    },
    CompiledRpcModule {
        file: "services/pve_hacking_sites.rs",
        rpcs: crate::services::pve_hacking_sites::RPCS,
    },
    CompiledRpcModule {
        file: "services/pve_dungeon_cache.rs",
        rpcs: crate::services::pve_dungeon_cache::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_scanning.rs",
        rpcs: crate::services::fleet_social_scanning::RPCS,
    },
];

/// RPC family descriptor for `pve`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "pve",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `pve` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `pve`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "pve",
    commands: SLASH_COMMANDS,
};
