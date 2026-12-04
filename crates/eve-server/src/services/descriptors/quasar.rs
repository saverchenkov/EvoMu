//! `quasar` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};

/// Compiled RPC modules owned by the `quasar` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[CompiledRpcModule {
    file: "quasar_gateway_helpers.rs",
    rpcs: crate::quasar_gateway::RPCS,
}];

/// RPC family descriptor for `quasar`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "quasar",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `quasar` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `quasar`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "quasar",
    commands: SLASH_COMMANDS,
};
