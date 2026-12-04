//! `space` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};

/// Compiled RPC modules owned by the `space` family (combat, space navigation, and ship fitting).
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/pvp_filament_mgr.rs",
        rpcs: crate::services::pvp_filament_mgr::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_module_cycles.rs",
        rpcs: crate::services::inventory_fitting::fitting_module_cycles::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_dogma_ops.rs",
        rpcs: crate::services::inventory_fitting::fitting_dogma_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_mgr_service.rs",
        rpcs: crate::services::inventory_fitting::fitting_mgr_service::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_saved_multifit.rs",
        rpcs: crate::services::inventory_fitting::fitting_saved_multifit::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_fighters.rs",
        rpcs: crate::services::combat_crimewatch::combat_fighters::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_npcs_drones.rs",
        rpcs: crate::services::combat_crimewatch::combat_npcs_drones::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_entity_mining.rs",
        rpcs: crate::services::space_entity_mining::RPCS,
    },
    CompiledRpcModule {
        file: "services/crimewatch_bounty.rs",
        rpcs: crate::services::combat_crimewatch::crimewatch_bounty::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_wrecks_killmails.rs",
        rpcs: crate::services::combat_crimewatch::combat_wrecks_killmails::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_dogma_im.rs",
        rpcs: crate::services::inventory_fitting::fitting_dogma_im::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_ships_mastery.rs",
        rpcs: crate::services::inventory_fitting::fitting_ships_mastery::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_containers_ships_ops.rs",
        rpcs: crate::services::inventory_fitting::fitting_containers_ships_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_cyno_filaments.rs",
        rpcs: crate::services::space_destiny::space_cyno_filaments::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_destiny.rs",
        rpcs: crate::services::space_destiny::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_conduit_jump.rs",
        rpcs: crate::services::inventory_fitting::fitting_cyno_portal::fitting_conduit_jump::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_mining_lasers.rs",
        rpcs: crate::services::inventory_fitting::fitting_mining_lasers::RPCS,
    },
    CompiledRpcModule {
        file: "services/fitting_scanners_superweapons.rs",
        rpcs: crate::services::inventory_fitting::fitting_scanners_superweapons::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_entity_ops.rs",
        rpcs: crate::services::space_entity_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_warp_jump.rs",
        rpcs: crate::services::space_destiny::space_warp_jump::RPCS,
    },
    CompiledRpcModule {
        file: "services/space_probe_scanning.rs",
        rpcs: crate::services::space_destiny::space_docking_cloaking::space_probe_scanning::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_crimewatch.rs",
        rpcs: crate::services::combat_crimewatch::RPCS,
    },
    CompiledRpcModule {
        file: "services/combat_legacy_ess.rs",
        rpcs: crate::services::combat_crimewatch::combat_legacy_ess::RPCS,
    },
    CompiledRpcModule {
        file: "services/crimewatch_timers.rs",
        rpcs: crate::services::combat_crimewatch::crimewatch_timers::RPCS,
    },
    CompiledRpcModule {
        file: "services/shipcaster_ops.rs",
        rpcs: crate::services::shipcaster_ops::RPCS,
    },
];

/// RPC family descriptor for `space`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "space",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `space` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[];

/// Slash-command family descriptor for `space`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "space",
    commands: SLASH_COMMANDS,
};
