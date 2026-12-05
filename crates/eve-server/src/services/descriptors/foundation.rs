//! `foundation` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::service_layer_bundle::{ContextTickHook, ServiceLayerBundle};
use crate::router::slash_registry::{
    SlashCommandEntry, SlashFamilyDescriptor, SlashHandler, ROLE_GM, ROLE_STRUCTURE_GM,
};
use crate::router::ServerContext;

/// Compiled RPC modules owned by the `foundation` family.
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "services/lookup_svc.rs",
        rpcs: crate::services::lookup_svc::RPCS,
    },
    CompiledRpcModule {
        file: "services/ingamereport_ops.rs",
        rpcs: crate::services::ingamereport_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/config_service.rs",
        rpcs: crate::services::config_service::RPCS,
    },
    CompiledRpcModule {
        file: "services/security_mgr.rs",
        rpcs: crate::services::security_mgr::RPCS,
    },
    CompiledRpcModule {
        file: "services/jump_clone_names.rs",
        rpcs: crate::services::jump_clone_names::RPCS,
    },
    CompiledRpcModule {
        file: "services/map_service.rs",
        rpcs: crate::services::map_service::RPCS,
    },
    CompiledRpcModule {
        file: "services/notify_emitters_skills_trade_godma.rs",
        rpcs: crate::services::notify_emitters_skills_trade_godma::RPCS,
    },
    CompiledRpcModule {
        file: "services/cluster_macho_misc_services.rs",
        rpcs: crate::services::cluster_macho_misc_services::RPCS,
    },
    CompiledRpcModule {
        file: "services/macho_cluster_mgmt.rs",
        rpcs: crate::services::macho_cluster_mgmt::RPCS,
    },
    CompiledRpcModule {
        file: "services/serverops_cluster.rs",
        rpcs: crate::services::serverops_cluster::RPCS,
    },
    CompiledRpcModule {
        file: "services/client_login.rs",
        rpcs: crate::services::client_login::RPCS,
    },
    CompiledRpcModule {
        file: "services/account_services.rs",
        rpcs: crate::services::account_services::RPCS,
    },
    CompiledRpcModule {
        file: "services/petitioner_ops.rs",
        rpcs: crate::services::petitioner_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/auth_cache.rs",
        rpcs: crate::services::auth_cache::RPCS,
    },
    CompiledRpcModule {
        file: "services/time_control.rs",
        rpcs: crate::services::time_control::RPCS,
    },
];

/// RPC family descriptor for `foundation`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "foundation",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `foundation` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[
    SlashCommandEntry::icase(
        "achievements",
        &[],
        true,
        ROLE_GM,
        "/achievements <subcommand>",
        None,
        "Grant or inspect character achievements",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_achievements_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "advancetime",
        &[],
        true,
        ROLE_GM,
        "/advancetime <seconds>",
        Some("/advancetime <seconds> - Advance simulation clock"),
        "Advance simulation clock",
        SlashHandler::Async(
            crate::services::notify_emitters_character_services::dispatch_advancetime_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "campaign",
        &[],
        true,
        ROLE_GM,
        "/campaign <subcommand>",
        None,
        "Manage seasonal / live campaigns",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_campaign_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "chatban",
        &[],
        true,
        ROLE_GM,
        "/chatban <characterID> [minutes] [reason]",
        None,
        "Mute character from chat channels",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_chatban_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "chatunban",
        &[],
        true,
        ROLE_GM,
        "/chatunban <characterID>",
        None,
        "Remove chat ban from character",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_chatunban_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "cleartimers",
        &[],
        true,
        ROLE_GM,
        "/cleartimers",
        Some("/cleartimers - Clear active admin timers"),
        "Clear active admin timers",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_cleartimers_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "completeindustry",
        &[],
        true,
        ROLE_GM,
        "/completeindustry [charID]",
        Some("/finishjobs [charID] - Finish active industry jobs"),
        "Finish active industry jobs",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_completeindustry_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "completeskills",
        &[],
        true,
        ROLE_GM,
        "/completeskills [charID]",
        Some("/completeskills [charID] - Finish active skill training queue"),
        "Finish active skill training queue",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_completeskills_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "fastcheckout",
        &[],
        true,
        ROLE_GM,
        "/fastcheckout [itemID]",
        None,
        "Fast checkout market/NES fulfillment",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_fastcheckout_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "fastforward",
        &[],
        true,
        ROLE_GM,
        "/fastforward <seconds>",
        Some("/advancetime <seconds> - Advance simulation clock"),
        "Advance simulation clock",
        SlashHandler::Async(
            crate::services::notify_emitters_character_services::dispatch_advancetime_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "ff",
        &[],
        true,
        ROLE_GM,
        "/ff <seconds>",
        Some("/advancetime <seconds> - Advance simulation clock"),
        "Advance simulation clock",
        SlashHandler::Async(
            crate::services::notify_emitters_character_services::dispatch_advancetime_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "finishjobs",
        &[],
        true,
        ROLE_GM,
        "/finishjobs [charID]",
        Some("/finishjobs [charID] - Finish active industry jobs"),
        "Finish active industry jobs",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_completeindustry_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "finishskills",
        &[],
        true,
        ROLE_GM,
        "/finishskills [charID]",
        Some("/completeskills [charID] - Finish active skill training queue"),
        "Finish active skill training queue",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_completeskills_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "finishstructure",
        &[],
        true,
        ROLE_GM,
        "/finishstructure [structureID]",
        Some("/finishstructure [structureID] - Finish structure timer"),
        "Finish structure timer",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_upwelltimer_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "fwcapture",
        &[],
        true,
        ROLE_GM,
        "/fwcapture <solarSystemID> [factionID]",
        None,
        "Advance Factional Warfare system capture state",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_fwcapture_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "industrytimer",
        &[],
        true,
        ROLE_GM,
        "/industrytimer [charID]",
        Some("/finishjobs [charID] - Finish active industry jobs"),
        "Finish active industry jobs",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_completeindustry_slash,
        ),
    ),
    SlashCommandEntry::exact(
        "operation",
        &[],
        true,
        ROLE_GM,
        "/operation <deactivate|replay|skip|reset_progress|reload_fsd|reveal_ui> ...",
        None,
        "Manage AIR NPE / Operations state",
        SlashHandler::Sync(
            crate::services::notify_emitters_operations_nodegraph::dispatch_operation_slash,
        ),
    ),
    SlashCommandEntry::exact(
        "setomega",
        &[],
        true,
        ROLE_GM,
        "/setomega <userID> <until_unix>",
        Some("/setomega <userID> <until_unix> - Set Omega clone expiration timestamp"),
        "Set Omega clone expiration timestamp",
        SlashHandler::Sync(crate::services::account_services::dispatch_account_slash),
    ),
    SlashCommandEntry::exact(
        "setunderage",
        &[],
        true,
        ROLE_GM,
        "/setunderage <userID> <1|true|0|false>",
        Some("/setunderage <userID> <1|true|0|false> - Set account underage flag"),
        "Set account underage flag",
        SlashHandler::Sync(crate::services::account_services::dispatch_account_slash),
    ),
    SlashCommandEntry::icase(
        "shutdown",
        &[],
        true,
        ROLE_GM,
        "/shutdown [seconds|cancel]",
        None,
        "Schedule or cancel cluster shutdown",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_shutdown_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "spawnanomaly",
        &[],
        true,
        ROLE_GM,
        "/spawnanomaly [type]",
        None,
        "Spawn cosmic anomaly in current solar system",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_spawnanomaly_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "structure",
        &[],
        true,
        ROLE_STRUCTURE_GM,
        "/structure <subcommand> <structureID> ...",
        None,
        "Manage Upwell structure state and timers",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_structure_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "structuretimer",
        &[],
        true,
        ROLE_GM,
        "/structuretimer [structureID]",
        Some("/finishstructure [structureID] - Finish structure timer"),
        "Finish structure timer",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_upwelltimer_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "trainskills",
        &[],
        true,
        ROLE_GM,
        "/trainskills [charID]",
        Some("/completeskills [charID] - Finish active skill training queue"),
        "Finish active skill training queue",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_completeskills_slash,
        ),
    ),
    SlashCommandEntry::icase(
        "upwelltimer",
        &[],
        true,
        ROLE_GM,
        "/upwelltimer [structureID]",
        Some("/finishstructure [structureID] - Finish structure timer"),
        "Finish structure timer",
        SlashHandler::Sync(
            crate::services::notify_emitters_character_services::dispatch_upwelltimer_slash,
        ),
    ),
];

/// Slash-command family descriptor for `foundation`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "foundation",
    commands: SLASH_COMMANDS,
};

fn run_purge_expired_boosters_all(ctx: &ServerContext, now_unix: i64) {
    crate::services::implant_plugging::purge_expired_boosters_all(
        ctx,
        u64::try_from(now_unix).unwrap_or(0),
    );
}

/// Ordered periodic server-clock tick hooks owned by the `foundation` / `platform` service layer.
pub const FOUNDATION_PERIODIC_TICK_HOOKS: &[ContextTickHook] = &[ContextTickHook {
    name: "foundation.purge_expired_boosters_all",
    handler: run_purge_expired_boosters_all,
}];

/// Pre-extraction [`ServiceLayerBundle`] carrying `foundation` periodic tick hooks (`#1682` Track 5c).
pub const fn foundation_lifecycle_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("foundation_lifecycle")
        .with_periodic_tick_hooks(FOUNDATION_PERIODIC_TICK_HOOKS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Arc;

    use eve_db::{InventoryFlag, InventoryItemRecord, WorldRepository};

    #[test]
    fn foundation_lifecycle_bundle_purges_expired_boosters_on_tick() {
        let bundle = foundation_lifecycle_bundle();
        assert_eq!(bundle.name, "foundation_lifecycle");
        assert_eq!(
            bundle
                .periodic_tick_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["foundation.purge_expired_boosters_all"]
        );

        let db = Arc::new(WorldRepository::new_empty());
        let now_unix = db.clock().now_unix_secs();
        let booster_id = 992_001_i64;
        db.with_mut_snapshot(|snap| {
            eve_db::WorldRepository::populate_demo_snapshot(snap);
            snap.items.insert(
                booster_id,
                InventoryItemRecord {
                    item_id: booster_id,
                    type_id: 28672,
                    owner_id: 90_000_001,
                    location_id: 90_000_001,
                    flag: InventoryFlag::Booster,
                    quantity: 1,
                    singleton: true,
                    version: 1,
                    dynamic_attributes: HashMap::from([(
                        crate::services::implant_plugging::DYN_ATTR_BOOSTER_EXPIRY_UNIX,
                        (now_unix + 20) as f64,
                    )]),
                    source_mutaplasmid_id: None,
                    insured_payout_isk: 0.0,
                    is_blueprint_copy: false,
                    blueprint_runs_remaining: None,
                },
            );
        });

        let ctx = ServerContext::with_repository(db);
        assert!(ctx
            .installed_service_layer_bundles()
            .contains(&"foundation_lifecycle"));
        ctx.advance_secs(30);
        assert!(ctx
            .db
            .with_snapshot(|snap| !snap.items.contains_key(&booster_id)));
    }
}
