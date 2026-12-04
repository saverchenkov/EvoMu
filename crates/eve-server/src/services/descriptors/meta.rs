//! `meta` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{
    SlashCommandEntry, SlashFamilyDescriptor, SlashHandler, ROLE_GM, ROLE_QA_GM,
};

/// Compiled RPC modules owned by the `meta` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/fast_checkout_and_activity.rs",
        rpcs: crate::services::fast_checkout_and_activity::RPCS,
    },
    CompiledRpcModule {
        file: "services/operations_manager.rs",
        rpcs: crate::services::operations_manager::RPCS,
    },
    CompiledRpcModule {
        file: "services/project_discovery.rs",
        rpcs: crate::services::project_discovery::RPCS,
    },
    CompiledRpcModule {
        file: "services/season_manager.rs",
        rpcs: crate::services::season_manager::RPCS,
    },
    CompiledRpcModule {
        file: "services/tourney_service.rs",
        rpcs: crate::services::tourney_service::RPCS,
    },
    CompiledRpcModule {
        file: "services/tourney_arena.rs",
        rpcs: crate::services::tourney_service::tourney_arena::RPCS,
    },
    CompiledRpcModule {
        file: "services/campaigns_and_milestones.rs",
        rpcs: crate::services::campaigns_and_milestones::RPCS,
    },
    CompiledRpcModule {
        file: "services/cosmetics_events.rs",
        rpcs: crate::services::cosmetics_events::RPCS,
    },
    CompiledRpcModule {
        file: "services/cosmetics_ui_ops.rs",
        rpcs: crate::services::cosmetics_ui_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/hypernet_raffle_ops.rs",
        rpcs: crate::services::hypernet_raffle_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/implant_plugging.rs",
        rpcs: crate::services::implant_plugging::RPCS,
    },
    CompiledRpcModule {
        file: "services/shipcaster_ops.rs",
        rpcs: crate::services::shipcaster_ops::RPCS,
    },
];

/// RPC family descriptor for `meta`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "meta",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `meta` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[
    SlashCommandEntry::exact(
        "pd",
        &[],
        true,
        ROLE_GM,
        "/pd <config|consensus|bonus> ...",
        None,
        "Manage Project Discovery progression",
        SlashHandler::Sync(crate::services::project_discovery::dispatch_pd_slash),
    ),
    SlashCommandEntry::exact(
        "survey",
        &[],
        true,
        ROLE_QA_GM,
        "/survey <schedule|activate|complete> ...",
        None,
        "Manage player survey status",
        SlashHandler::Sync(crate::services::operations_survey_handlers::dispatch_survey_slash),
    ),
];

/// Slash-command family descriptor for `meta`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "meta",
    commands: SLASH_COMMANDS,
};
