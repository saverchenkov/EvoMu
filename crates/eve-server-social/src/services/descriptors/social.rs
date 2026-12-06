//! `social` service-family RPC and slash-command descriptors (`#1681`).

#![forbid(unsafe_code)]

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::service_layer_bundle::{
    ContextGameplayEventHook, ContextLifecycleHook, ContextTickHook, ServiceGameplayEvent,
    ServiceLayerBundle,
};
use crate::router::slash_registry::{
    SlashCommandEntry, SlashFamilyDescriptor, SlashHandler, ROLE_GM, ROLE_HIGH_GM, ROLE_QA_GM,
    ROLE_SPAWN_GM,
};
use crate::router::ServerContext;
use crate::services::character_gm_auth_slash as gm_auth_slash;

/// Compiled RPC modules owned by the `social` family (characters, skills, corps, fleets, mail, chat).
pub const RPC_MODULES: &[CompiledRpcModule] = &[
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_energy.rs",
        rpcs: crate::services::character_energy::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_expert_systems.rs",
        rpcs: crate::services::character_expert_systems::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_certificates.rs",
        rpcs: crate::services::character_certificates::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_access_group_bookmarks.rs",
        rpcs: crate::services::fleet_social::fleet_social_access_group_bookmarks::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_finder_tactical.rs",
        rpcs: crate::services::fleet_social::fleet_social_finder_tactical::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_bookmarks.rs",
        rpcs: crate::services::fleet_social::fleet_social_bookmarks::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_skill_ops.rs",
        rpcs: crate::services::character_skill_ops::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/corp_registry_ops.rs",
        rpcs: crate::services::corp_registry_ops::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_clones_implants.rs",
        rpcs: crate::services::character_skills::character_clones_implants::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_skills_helpers.rs",
        rpcs: crate::services::character_skills::character_skills_helpers::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_contacts.rs",
        rpcs: crate::services::character_skills::character_contacts::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_fleet_ops.rs",
        rpcs: crate::services::fleet_social::fleet_social_fleet_ops::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_fleets.rs",
        rpcs: crate::services::fleet_social::fleet_social_fleets::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_chat_auth_ops.rs",
        rpcs: crate::services::fleet_social::fleet_social_chat::fleet_social_chat_auth_ops::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_mail.rs",
        rpcs: crate::services::fleet_social::fleet_social_mail::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/mailing_lists_ops.rs",
        rpcs: crate::services::fleet_social::fleet_social_mail::mailing_lists_ops::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/social_corp_fleet.rs",
        rpcs: crate::services::social_corp_fleet::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/social_wars.rs",
        rpcs: crate::services::social_corp_fleet::social_wars::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_corp_gov.rs",
        rpcs: crate::services::fleet_social::fleet_social_corp_gov::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_corp_tail_dispatch.rs",
        rpcs: crate::services::fleet_social::fleet_social_corp_tail_dispatch::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social.rs",
        rpcs: crate::services::fleet_social::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_chat.rs",
        rpcs: crate::services::fleet_social::fleet_social_chat::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_lifecycle.rs",
        rpcs: crate::services::character_lifecycle::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_skills.rs",
        rpcs: crate::services::character_skills::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/character_gm_tools.rs",
        rpcs: crate::services::character_skills::character_gm_tools::RPCS,
    },
    CompiledRpcModule {
        file: "crates/eve-server-social/src/services/fleet_social_corps.rs",
        rpcs: crate::services::fleet_social::fleet_social_corps::RPCS,
    },
];

/// RPC family descriptor for `social`.
pub const RPC_DESCRIPTOR: RpcFamilyDescriptor = RpcFamilyDescriptor {
    family: "social",
    modules: RPC_MODULES,
};

/// GM/QA slash commands owned by the `social` family.
pub const SLASH_COMMANDS: &[SlashCommandEntry] = &[
    SlashCommandEntry::exact(
        "autotidi",
        &[],
        true,
        ROLE_GM,
        "/autotidi <threshold|off>",
        None,
        "Configure automatic Time Dilation threshold",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_autotidi_slash),
    ),
    SlashCommandEntry::exact(
        "backintime",
        &[],
        true,
        ROLE_GM,
        "/backintime [me]",
        Some("/backintime [me] - Reset trained skills and queue back to racial starter profile"),
        "Reset trained skills and queue back to racial starter profile",
        SlashHandler::Sync(crate::services::gm_soak_commands::dispatch_backintime_slash),
    ),
    SlashCommandEntry::exact(
        "ban",
        &[],
        true,
        ROLE_GM,
        "/ban <account_id> [duration_seconds] [reason]",
        Some("/ban <account_id> [duration_seconds] [reason] - Ban account"),
        "Ban account",
        SlashHandler::Sync(gm_auth_slash::dispatch_ban_slash),
    ),
    SlashCommandEntry::exact(
        "contact",
        &[],
        true,
        ROLE_GM,
        "/contact <entityID> [standing]",
        None,
        "Set contact standing towards character, corp, or alliance",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_contact_slash),
    ),
    SlashCommandEntry::exact(
        "createccpevent",
        &[],
        true,
        ROLE_HIGH_GM,
        "/createccpevent <dateTime> <duration> <importance> <title> [| <description>]",
        None,
        "Broadcast a CCP calendar event notice",
        SlashHandler::Sync(gm_auth_slash::dispatch_createccpevent_slash),
    ),
    SlashCommandEntry::exact(
        "createitem",
        &[],
        true,
        ROLE_GM,
        "/createitem [me|<characterID>] <typeID> [quantity]",
        Some("/giveitem [me|<characterID>] <typeID> [quantity] | /createitem [me|<characterID>] <typeID> [quantity] - Spawn item into docked hangar or active ship cargo"),
        "Spawn item into docked hangar or active ship cargo",
        SlashHandler::Sync(gm_auth_slash::dispatch_giveitem_slash),
    ),
    SlashCommandEntry::exact(
        "deadwarp",
        &[],
        true,
        ROLE_GM,
        "/deadwarp [status|stop]",
        Some("/deadwarp [status|stop] - Warp ship to deterministic safe anchor ~2 AU off-grid and return"),
        "Warp ship to deterministic safe anchor ~2 AU off-grid and return",
        SlashHandler::Async(crate::services::gm_soak_commands::dispatch_deadwarp_slash),
    ),
    SlashCommandEntry::exact(
        "despawn",
        &[],
        true,
        ROLE_SPAWN_GM,
        "/despawn <entityID>",
        Some("/unspawn <entityID> - Remove spawned space entity"),
        "Remove spawned space entity",
        SlashHandler::Async(crate::services::character_skills::character_gm_tools::dispatch_unspawn_slash),
    ),
    SlashCommandEntry::exact(
        "downtime",
        &[],
        true,
        ROLE_GM,
        "/downtime [seconds]",
        None,
        "Inspect or adjust server downtime countdown",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_downtime_slash),
    ),
    SlashCommandEntry::exact(
        "energy",
        &[],
        true,
        ROLE_GM,
        "/energy [charID|shipID] <amount>",
        None,
        "Set ship capacitor energy",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_energy_slash),
    ),
    SlashCommandEntry::exact(
        "fit",
        &[],
        true,
        ROLE_GM,
        "/fit <typeID> [slot]",
        Some("/fit <typeID> [slot] - Fit a module or rig onto active ship"),
        "Fit a module or rig onto active ship",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_fit_slash),
    ),
    SlashCommandEntry::exact(
        "getattr",
        &[],
        true,
        ROLE_QA_GM,
        "/getattr [me|<itemID>] <attribute>",
        Some("/getattr [me|<itemID>] <attribute> - Read dogma attribute on ship or item"),
        "Read dogma attribute on ship or item",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_getattr_slash),
    ),
    SlashCommandEntry::exact(
        "giveisk",
        &[],
        true,
        ROLE_GM,
        "/giveisk [me|<characterID>] <amount>",
        Some("/giveisk [me|<characterID>] <amount> - Add positive integer ISK to wallet"),
        "Add positive integer ISK to wallet",
        SlashHandler::Sync(gm_auth_slash::dispatch_giveisk_slash),
    ),
    SlashCommandEntry::exact(
        "giveitem",
        &[],
        true,
        ROLE_GM,
        "/giveitem [me|<characterID>] <typeID> [quantity]",
        Some("/giveitem [me|<characterID>] <typeID> [quantity] | /createitem [me|<characterID>] <typeID> [quantity] - Spawn item into docked hangar or active ship cargo"),
        "Spawn item into docked hangar or active ship cargo",
        SlashHandler::Sync(gm_auth_slash::dispatch_giveitem_slash),
    ),
    SlashCommandEntry::exact(
        "giveskill",
        &[],
        true,
        ROLE_GM,
        "/giveskill [me|<characterID>] <typeID> <0-5>",
        Some("/setskill [me|<characterID>] <typeID> <0-5> - Set character skill level"),
        "Set character skill level",
        SlashHandler::Sync(gm_auth_slash::dispatch_setskill_slash),
    ),
    SlashCommandEntry::exact(
        "heal",
        &[],
        true,
        ROLE_GM,
        "/heal [targetID]",
        Some("/heal [targetID] - Restore shield, armor, hull, and capacitor"),
        "Restore shield, armor, hull, and capacitor",
        SlashHandler::Async(gm_auth_slash::dispatch_heal_slash),
    ),
    SlashCommandEntry::exact(
        "help",
        &[],
        true,
        ROLE_GM,
        "/help [command]",
        Some("/help [command] - List available slash commands or show usage for a command"),
        "List available slash commands or show usage for a command",
        SlashHandler::Sync(gm_auth_slash::dispatch_help_slash),
    ),
    SlashCommandEntry::exact(
        "kick",
        &[],
        true,
        ROLE_GM,
        "/kick <account_id> [reason]",
        Some("/kick <account_id> [reason] - Disconnect active account sessions"),
        "Disconnect active account sessions",
        SlashHandler::Sync(gm_auth_slash::dispatch_kick_slash),
    ),
    SlashCommandEntry::exact(
        "kill",
        &[],
        true,
        ROLE_GM,
        "/kill <entityID>",
        Some("/kill <entityID> - Destroy ship or space entity"),
        "Destroy ship or space entity",
        SlashHandler::Async(crate::services::character_skills::character_gm_tools::dispatch_kill_slash),
    ),
    SlashCommandEntry::exact(
        "load",
        &[],
        true,
        ROLE_GM,
        "/load [me|<targetID>] <typeID> [quantity]",
        Some("/load [me|<targetID>] <typeID> [quantity] - Spawn item into active ship cargo or hangar"),
        "Spawn item into active ship cargo or hangar",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_load_slash),
    ),
    SlashCommandEntry::exact(
        "location",
        &[],
        true,
        ROLE_QA_GM,
        "/location [characterID]",
        Some("/location [characterID] - Show character location and coordinates"),
        "Show character location and coordinates",
        SlashHandler::Async(crate::services::character_skills::character_gm_tools::dispatch_location_slash),
    ),
    SlashCommandEntry::exact(
        "moveme",
        &[],
        true,
        ROLE_QA_GM,
        "/moveme [systemID|stationID]",
        Some("/tr [me|<characterID>] <solarSystemID|stationID> [noblock] - Move to system or station"),
        "Move to system or station",
        SlashHandler::Async(gm_auth_slash::dispatch_teleport_slash),
    ),
    SlashCommandEntry::exact(
        "online",
        &[],
        true,
        ROLE_QA_GM,
        "/online [moduleID|all]",
        Some("/online [moduleID|all] - Online fitted modules"),
        "Online fitted modules",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_online_slash),
    ),
    SlashCommandEntry::exact(
        "reinforce",
        &[],
        true,
        ROLE_GM,
        "/reinforce <nodeID>",
        None,
        "Request solar system node reinforcement",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_reinforce_slash),
    ),
    SlashCommandEntry::exact(
        "role",
        &[],
        true,
        ROLE_HIGH_GM,
        "/role <account_id> <role_mask|name>",
        Some("/role <account_id> <role_mask|name> - Set account service role mask"),
        "Set account service role mask",
        SlashHandler::SyncMut(gm_auth_slash::dispatch_role_slash),
    ),
    SlashCommandEntry::exact(
        "season",
        &[],
        true,
        ROLE_GM,
        "/season <addpoints|completechallenge|reset> ...",
        None,
        "Manage Seasonal Progression / Agency points",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_season_slash),
    ),
    SlashCommandEntry::exact(
        "secstatus",
        &[],
        true,
        ROLE_GM,
        "/secstatus [charID] <value>",
        None,
        "Set character security status",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_secstatus_slash),
    ),
    SlashCommandEntry::exact(
        "session",
        &[],
        true,
        ROLE_GM,
        "/session | /session ledger <character|me> [limit]",
        Some("/session | /session ledger <character|me> [limit] - Inspect session dict, wire state, and outbound ledger"),
        "Inspect session dict, wire state, and outbound ledger",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_session_slash),
    ),
    SlashCommandEntry::exact(
        "setattr",
        &[],
        true,
        ROLE_GM,
        "/setattr [me|<itemID>] <attribute> <value>",
        Some("/setattr [me|<itemID>] <attribute> <value> - Set dogma attribute"),
        "Set dogma attribute",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_setattr_slash),
    ),
    SlashCommandEntry::exact(
        "setskill",
        &[],
        true,
        ROLE_GM,
        "/setskill [me|<characterID>] <typeID> <0-5>",
        Some("/setskill [me|<characterID>] <typeID> <0-5> - Set character skill level"),
        "Set character skill level",
        SlashHandler::Sync(gm_auth_slash::dispatch_setskill_slash),
    ),
    SlashCommandEntry::exact(
        "soak",
        &[],
        true,
        ROLE_GM,
        "/soak logi <count|status|stop>",
        Some("/soak logi <count|status|stop> - Spawn or manage NPC logistics soak ring around GM ship"),
        "Spawn or manage NPC logistics soak ring around GM ship",
        SlashHandler::Async(crate::services::gm_soak_commands::dispatch_soak_slash),
    ),
    SlashCommandEntry::exact(
        "spawn",
        &[],
        true,
        ROLE_SPAWN_GM,
        "/spawn [me|<characterID>] <typeID> [qty]",
        Some("/spawn [me|<characterID>] <typeID> [qty] | /spawnnpc [me|<characterID>] <typeID> - Spawn NPC/entity in system"),
        "Spawn entity or NPC in system",
        SlashHandler::Async(crate::services::character_skills::character_gm_tools::dispatch_spawn_slash),
    ),
    SlashCommandEntry::exact(
        "spawnnpc",
        &[],
        true,
        ROLE_SPAWN_GM,
        "/spawnnpc [me|<characterID>] <typeID>",
        Some("/spawn [me|<characterID>] <typeID> [qty] | /spawnnpc [me|<characterID>] <typeID> - Spawn NPC/entity in system"),
        "Spawn NPC entity in system",
        SlashHandler::Async(gm_auth_slash::dispatch_spawnnpc_slash),
    ),
    SlashCommandEntry::exact(
        "spawnwreck",
        &[],
        true,
        ROLE_GM,
        "/spawnwreck <typeID> [count]",
        Some("/spawnwreck <typeID> [count] - Spawn lootable wrecks with deterministic salvage and hull materials"),
        "Spawn lootable wrecks with deterministic salvage and hull materials",
        SlashHandler::Async(crate::services::character_skills::character_gm_tools::dispatch_spawnwreck_slash),
    ),
    SlashCommandEntry::exact(
        "standing",
        &[],
        true,
        ROLE_GM,
        "/standing <entityID> [value]",
        None,
        "Set contact standing towards character, corp, or alliance",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_contact_slash),
    ),
    SlashCommandEntry::exact(
        "suspend",
        &[],
        true,
        ROLE_GM,
        "/suspend <account_id> <duration_seconds> [reason]",
        Some("/suspend <account_id> <duration_seconds> [reason] - Temporarily suspend account"),
        "Temporarily suspend account",
        SlashHandler::Sync(gm_auth_slash::dispatch_suspend_slash),
    ),
    SlashCommandEntry::exact(
        "sysjunkclear",
        &[],
        true,
        ROLE_GM,
        "/sysjunkclear",
        Some("/sysjunkclear - Purge wrecks, jetcans, and expired deployables in current solar system"),
        "Purge wrecks, jetcans, and expired deployables in current solar system",
        SlashHandler::Async(crate::services::gm_soak_commands::dispatch_sysjunkclear_slash),
    ),
    SlashCommandEntry::exact(
        "teleport",
        &[],
        true,
        ROLE_GM,
        "/teleport [me|<characterID>] <solarSystemID|stationID> [noblock]",
        Some("/tr [me|<characterID>] <solarSystemID|stationID> [noblock] - Move to system or station"),
        "Move to system or station",
        SlashHandler::Async(gm_auth_slash::dispatch_teleport_slash),
    ),
    SlashCommandEntry::exact(
        "tidi",
        &[],
        true,
        ROLE_GM,
        "/tidi [factor]",
        None,
        "Inspect or set solar system Time Dilation factor",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_tidi_slash),
    ),
    SlashCommandEntry::exact(
        "tr",
        &[],
        true,
        ROLE_GM,
        "/tr [me|<characterID>] <solarSystemID|stationID> [noblock]",
        Some("/tr [me|<characterID>] <solarSystemID|stationID> [noblock] - Move to system or station"),
        "Move to system or station",
        SlashHandler::Async(gm_auth_slash::dispatch_teleport_slash),
    ),
    SlashCommandEntry::exact(
        "translocate",
        &[],
        true,
        ROLE_QA_GM,
        "/translocate [me|<characterID>] <solarSystemID|stationID> [noblock]",
        Some("/tr [me|<characterID>] <solarSystemID|stationID> [noblock] - Move to system or station"),
        "Move to system or station",
        SlashHandler::Async(gm_auth_slash::dispatch_teleport_slash),
    ),
    SlashCommandEntry::exact(
        "unban",
        &[],
        true,
        ROLE_GM,
        "/unban <account_id>",
        Some("/unban <account_id> - Remove account ban"),
        "Remove account ban",
        SlashHandler::Sync(gm_auth_slash::dispatch_unban_slash),
    ),
    SlashCommandEntry::exact(
        "unspawn",
        &[],
        true,
        ROLE_SPAWN_GM,
        "/unspawn <entityID>",
        Some("/unspawn <entityID> - Remove spawned space entity"),
        "Remove spawned space entity",
        SlashHandler::Async(crate::services::character_skills::character_gm_tools::dispatch_unspawn_slash),
    ),
    SlashCommandEntry::exact(
        "unsuspend",
        &[],
        true,
        ROLE_GM,
        "/unsuspend <account_id>",
        Some("/unsuspend <account_id> - Remove account suspension"),
        "Remove account suspension",
        SlashHandler::Sync(gm_auth_slash::dispatch_unsuspend_slash),
    ),
    SlashCommandEntry::exact(
        "whoami",
        &[],
        true,
        ROLE_QA_GM,
        "/whoami",
        Some("/whoami - Show current session character, corp, location, ship, and role"),
        "Show current session character, corp, location, ship, and role",
        SlashHandler::Sync(crate::services::character_skills::character_gm_tools::dispatch_whoami_slash),
    ),
];

/// Slash-command family descriptor for `social`.
pub const SLASH_DESCRIPTOR: SlashFamilyDescriptor = SlashFamilyDescriptor {
    family: "social",
    commands: SLASH_COMMANDS,
};

fn run_pending_auto_kicks_on_downtime(ctx: &ServerContext) {
    let _ = crate::services::fleet_social::execute_pending_auto_kicks_on_downtime(ctx);
}

fn run_sweep_expired_expert_systems_all(ctx: &ServerContext, _now_unix: i64) {
    crate::services::character_expert_systems::sweep_expired_expert_systems_all(
        ctx,
        ctx.now_blueos_filetime_ticks(),
    );
}

fn run_tick_fleet_lifecycle(ctx: &ServerContext, _now_unix: i64) {
    crate::services::fleet_social::fleet_social_notify::tick_fleet_lifecycle(ctx);
}

fn run_sweep_expired_bookmarks_and_notify(ctx: &ServerContext, now_unix: i64) {
    let _ = crate::services::fleet_social::sweep_expired_bookmarks_and_notify(
        ctx,
        u64::try_from(now_unix).unwrap_or(0),
    );
}

fn run_sync_all_alliance_timers(ctx: &ServerContext, _now_unix: i64) {
    crate::services::social_corp_fleet::sync_all_alliance_timers(ctx);
}

fn run_promote_all_due_corp_grants(ctx: &ServerContext, _now_unix: i64) {
    crate::services::fleet_social::fleet_social_corps::promote_all_due_corp_grants(ctx);
}

fn run_sync_wars(ctx: &ServerContext, _now_unix: i64) {
    crate::services::social_corp_fleet::social_wars::social_wars_helpers::sync_wars(ctx);
}

fn handle_social_gameplay_event(ctx: &ServerContext, event: ServiceGameplayEvent<'_>) {
    if let ServiceGameplayEvent::SignatureScanned {
        char_id,
        solar_system_id,
    } = event
    {
        crate::services::social_corp_projects::record_server_project_activity(
            ctx,
            char_id,
            &["ScanSignatures"],
            1,
            Some(solar_system_id as i64),
        );
    }
}

/// Ordered `ServerContext` startup hooks owned by the `social` service layer.
///
/// Order is preserved strictly: hydrate persisted social state into `social_extras` before
/// pruning offline fleets and channels.
pub const SOCIAL_CONTEXT_STARTUP_HOOKS: &[ContextLifecycleHook] = &[
    ContextLifecycleHook {
        name: "social.hydrate_social_state_from_db",
        handler: crate::services::fleet_social::hydrate_social_state_from_db,
    },
    ContextLifecycleHook {
        name: "social.prune_offline_fleets_and_channels",
        handler: crate::services::fleet_social::fleet_social_notify::prune_offline_fleets_and_channels,
    },
];

/// Ordered daily downtime hooks owned by the `social` service layer.
pub const SOCIAL_DOWNTIME_HOOKS: &[ContextLifecycleHook] = &[ContextLifecycleHook {
    name: "social.execute_pending_auto_kicks_on_downtime",
    handler: run_pending_auto_kicks_on_downtime,
}];

/// Ordered periodic server-clock tick hooks owned by the `social` service layer.
pub const SOCIAL_PERIODIC_TICK_HOOKS: &[ContextTickHook] = &[
    ContextTickHook {
        name: "social.sweep_expired_expert_systems_all",
        handler: run_sweep_expired_expert_systems_all,
    },
    ContextTickHook {
        name: "social.tick_fleet_lifecycle",
        handler: run_tick_fleet_lifecycle,
    },
    ContextTickHook {
        name: "social.sweep_expired_bookmarks_and_notify",
        handler: run_sweep_expired_bookmarks_and_notify,
    },
    ContextTickHook {
        name: "social.sync_all_alliance_timers",
        handler: run_sync_all_alliance_timers,
    },
    ContextTickHook {
        name: "social.promote_all_due_corp_grants",
        handler: run_promote_all_due_corp_grants,
    },
    ContextTickHook {
        name: "social.sync_wars",
        handler: run_sync_wars,
    },
];

/// Ordered runtime gameplay-event hooks owned by the `social` service layer.
pub const SOCIAL_GAMEPLAY_EVENT_HOOKS: &[ContextGameplayEventHook] = &[ContextGameplayEventHook {
    name: "social.record_signature_scan_project_activity",
    handler: handle_social_gameplay_event,
}];

/// Pre-extraction [`ServiceLayerBundle`] carrying only `social` lifecycle, downtime, periodic
/// tick, and gameplay-event hooks (`#1682` Track 5a-2a, Track 5c).
///
/// RPC/slash/teardown descriptors stay wired via defaults until Track 5b extracts
/// `crates/eve-server-social/` so zero duplicate registrations occur.
pub const fn social_lifecycle_bundle() -> ServiceLayerBundle {
    ServiceLayerBundle::new("social_lifecycle")
        .with_context_startup_hooks(SOCIAL_CONTEXT_STARTUP_HOOKS)
        .with_downtime_hooks(SOCIAL_DOWNTIME_HOOKS)
        .with_periodic_tick_hooks(SOCIAL_PERIODIC_TICK_HOOKS)
        .with_gameplay_event_hooks(SOCIAL_GAMEPLAY_EVENT_HOOKS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::{auth_session, test_ctx};
    use eve_machonet::service_roles;
    use eve_proto::PyRep;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::Arc;

    use eve_db::{
        BookmarkRecord, CorpGovState, ExpertSystemRecord, FleetRecord, MailingListRecord,
        WorldRepository,
    };
    use eve_sde::SdeRegistry;

    #[test]
    fn social_lifecycle_bundle_exposes_only_lifecycle_and_tick_hooks() {
        let bundle = social_lifecycle_bundle();
        assert_eq!(bundle.name, "social_lifecycle");
        assert!(bundle.rpc_descriptors.is_empty());
        assert!(bundle.slash_descriptors.is_empty());
        assert!(bundle.startup_hooks.is_empty());
        assert!(bundle.gateway_startup_hooks.is_empty());
        assert!(bundle.teardown_registrations.is_empty());
        assert!(bundle.teardown_hooks.is_empty());
        assert!(bundle.quasar_service_registrars.is_empty());
        assert!(bundle.quasar_event_hooks.is_empty());
        assert_eq!(
            bundle
                .context_startup_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec![
                "social.hydrate_social_state_from_db",
                "social.prune_offline_fleets_and_channels",
            ]
        );
        assert_eq!(
            bundle
                .downtime_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["social.execute_pending_auto_kicks_on_downtime"]
        );
        assert_eq!(
            bundle
                .periodic_tick_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec![
                "social.sweep_expired_expert_systems_all",
                "social.tick_fleet_lifecycle",
                "social.sweep_expired_bookmarks_and_notify",
                "social.sync_all_alliance_timers",
                "social.promote_all_due_corp_grants",
                "social.sync_wars",
            ]
        );
        assert_eq!(
            bundle
                .gameplay_event_hooks
                .iter()
                .map(|h| h.name)
                .collect::<Vec<_>>(),
            vec!["social.record_signature_scan_project_activity"]
        );
    }

    #[test]
    fn default_server_constructors_install_social_lifecycle_and_run_startup_downtime_and_tick_hooks() {
        let db = Arc::new(WorldRepository::new_empty());
        let now_unix = db.clock().now_unix_secs();
        let now_ft = (now_unix as i64 + 11_644_473_600) * 10_000_000;
        let test_cid = 90_000_001_i64;
        let kick_cid = 90_777_888_i64;
        let test_corp_id = 98_000_001_i64;
        db.with_mut_snapshot(|snap| {
            eve_db::WorldRepository::populate_demo_snapshot(snap);
            if let Some(mut kicked_ch) = snap.characters.get(&test_cid).cloned() {
                kicked_ch.character_id = kick_cid;
                kicked_ch.corporation_id = test_corp_id;
                kicked_ch.bloodline_id = 1;
                snap.characters.insert(kick_cid, kicked_ch);
            }
            if let Some(corp) = snap.corporations.get_mut(&test_corp_id) {
                corp.members.insert(kick_cid);
            }
            // Persisted mailing list must be hydrated into `social_extras` during startup.
            snap.mailing_lists.insert(
                880_001,
                MailingListRecord {
                    list_id: 880_001,
                    name: "BundleHydrateList".to_string(),
                    owner_id: test_corp_id,
                    default_access: 1,
                    default_role: 0,
                    cost: 0,
                    members: HashMap::from([(test_cid, 2)]),
                    entity_access: HashMap::new(),
                    welcome_mail: None,
                    mail_ids: HashSet::new(),
                },
            );
            // Stale offline fleet must be pruned during startup by `prune_offline_fleets_and_channels`.
            snap.fleets.insert(
                770_001,
                FleetRecord {
                    fleet_id: 770_001,
                    boss_id: test_cid,
                    motd: String::new(),
                    free_move: false,
                    ..Default::default()
                },
            );
            // Bookmark expiring in 60s to verify periodic tick hook execution on `advance_secs`.
            snap.bookmarks.insert(
                550_001,
                BookmarkRecord {
                    bookmark_id: 550_001,
                    owner_id: test_cid,
                    label: "expiring".to_string(),
                    solar_system_id: 30_000_142,
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    item_id: Some(60_003_760),
                    memo: String::new(),
                    folder_id: None,
                    is_shared: false,
                },
            );
            snap.bookmark_expiries.insert(550_001, now_unix + 60);
            // Queued auto-kick on a member to verify downtime hook runs across `advance_secs(86_400)`.
            let mut gov = CorpGovState::default();
            gov.pending_auto_kicks.insert(kick_cid, now_unix);
            snap.corp_governance.insert(test_corp_id, gov);
            // Expiring expert system to verify expert system sweep hook runs via periodic tick.
            snap.node_graph_state.expert_systems.insert(
                test_cid,
                BTreeMap::from([(
                    57_452,
                    ExpertSystemRecord {
                        type_id: 57_452,
                        inserted_at_ft: now_ft - 1_000,
                        expires_at_ft: now_ft + 30 * 10_000_000,
                        skills_granted: BTreeMap::from([(3300, 4)]),
                    },
                )]),
            );
        });

        let ctx_repo = ServerContext::with_repository(Arc::clone(&db))
            .with_service_layer_bundle(crate::service_layer_bundle());
        assert!(ctx_repo
            .installed_service_layer_bundles()
            .contains(&"social"));
        assert!(ctx_repo
            .social_extras()
            .lock()
            .unwrap()
            .mailing_lists
            .contains_key(&880_001));
        assert!(ctx_repo.db.with_snapshot(|s| !s.fleets.contains_key(&770_001)));

        // Advance past bookmark/expert-system expiry and across a daily downtime boundary.
        ctx_repo.advance_secs(86_400);
        ctx_repo.db.with_snapshot(|snap| {
            assert!(!snap.bookmarks.contains_key(&550_001));
            assert!(snap
                .node_graph_state
                .expert_systems
                .get(&test_cid)
                .is_none_or(|m| m.is_empty()));
            assert!(snap
                .corp_governance
                .get(&test_corp_id)
                .is_none_or(|g| !g.pending_auto_kicks.contains_key(&kick_cid)));
            assert!(snap
                .corporations
                .get(&test_corp_id)
                .is_none_or(|c| !c.members.contains(&kick_cid)));
        });

        let ctx_default = ServerContext::new()
            .with_service_layer_bundle(crate::service_layer_bundle());
        assert!(ctx_default
            .installed_service_layer_bundles()
            .contains(&"social"));
        let ctx_sde = ServerContext::with_sde_and_repository(
            Arc::new(SdeRegistry::with_canonical_seed()),
            Arc::new(WorldRepository::new_empty()),
        )
        .with_service_layer_bundle(crate::service_layer_bundle());
        assert!(ctx_sde
            .installed_service_layer_bundles()
            .contains(&"social"));

        // Verify `mark_signature_scanned` dispatches through the social gameplay-event hook to
        // advance `ScanSignatures` corporation projects without direct `router -> social` deps.
        let now_s = ctx_repo.now_unix();
        let (proj_id, _) = crate::services::social_corp_projects::create_canonical_project(
            &ctx_repo.db,
            crate::services::social_corp_projects::CanonicalProjectSpec {
                corp_id: test_corp_id,
                creator_id: test_cid,
                name: "ScanSigsBundleTest".to_string(),
                description: String::new(),
                target_quantity: 5,
                initial_quantity: 0,
                escrow: eve_db::IskCents::ZERO,
                isk_per_unit: eve_db::IskCents::ZERO,
                wallet_division: 1,
                matcher_type: "ScanSignatures".to_string(),
                is_freelance: false,
                auto_payout_on_contribution: false,
                max_per_character: None,
                expires_unix: None,
                filter_id: Some(30_000_142),
                batch_size: 1,
                now_unix: now_s,
                min_project_id: 950_000,
            },
        )
        .expect("create ScanSignatures corp project");
        assert!(ctx_repo.mark_signature_scanned(test_cid, 30_000_142, 777_888));
        assert!(!ctx_repo.mark_signature_scanned(test_cid, 30_000_142, 777_888));
        let cur_qty = ctx_repo
            .db
            .with_snapshot(|snap| snap.corp_projects.get(&proj_id).map(|p| p.current_quantity));
        assert_eq!(cur_qty, Some(1));
    }

    #[tokio::test]
    async fn social_rpc_error_facts_t3a_and_closure_boundaries() {
        use crate::test_helpers::{
            assert_rejected_wire_facts, assert_ship_not_in_space, auth_session, test_ctx,
        };
        use eve_db::{
            FleetMemberRecord, FleetRecord, FleetRole, InventoryFlag, InventoryItemRecord,
        };
        use eve_machonet::{service_roles, SessionState};
        use eve_proto::{PyRep, RejectionFacts, UserErrorKey};
        use std::collections::HashMap;

        let mut ctx = test_ctx();
        let uid = 91_201_u64;
        let char_id = 91_201_001_i64;
        let burst_uid = 91_202_u64;
        let burst_char_id = 91_201_003_i64;
        let target_cid = 91_201_002_i64;
        let corp_id = 98_201_001_i64;
        let sys_id = 30_000_142_u32;
        let ship_id = 1_912_000_100_i64;
        let titan_ship_id = 1_912_000_101_i64;
        let burst_only_ship_id = 1_912_000_103_i64;
        let burst_mod_id = 1_912_000_201_i64;
        let missing_mod_id = 999_888_777_i64;
        let fleet_id = 512_001_i64;
        let kw = HashMap::new();

        let drone_tid = 993_401_u32;
        {
            let reg = std::sync::Arc::make_mut(&mut ctx.sde);
            let mut rec = reg.types.values().next().cloned().expect("base SDE type");
            rec.type_id = drone_tid;
            rec.group_id = 100;
            rec.category_id = 18;
            rec.name = format!("TestType_{drone_tid}");
            rec.radius = 5_000.0;
            rec.mass = 1.0e11;
            rec.default_attributes.clear();
            reg.types.insert(drone_tid, rec);
        }
        let burst_tid = ctx
            .sde
            .lowest_matching_type(|t| t.group_id == 1770)
            .map(|t| t.type_id)
            .unwrap_or(42_990);

        ctx.db.with_mut_snapshot(|snap| {
            let seed = snap.characters.values().next().cloned().expect("seed char");
            let mut ch = seed.clone();
            ch.character_id = char_id;
            ch.user_id = uid;
            ch.corporation_id = corp_id;
            ch.solar_system_id = sys_id;
            ch.station_id = None;
            ch.structure_id = None;
            ch.active_ship_id = ship_id;
            snap.characters.insert(char_id, ch);

            let mut t_ch = seed.clone();
            t_ch.character_id = target_cid;
            t_ch.user_id = uid + 1;
            t_ch.corporation_id = corp_id;
            t_ch.solar_system_id = sys_id;
            t_ch.station_id = None;
            t_ch.structure_id = None;
            t_ch.active_ship_id = ship_id + 1;
            snap.characters.insert(target_cid, t_ch);

            let mut bch = seed;
            bch.character_id = burst_char_id;
            bch.user_id = burst_uid;
            bch.corporation_id = corp_id;
            bch.solar_system_id = sys_id;
            bch.station_id = None;
            bch.structure_id = None;
            bch.active_ship_id = burst_only_ship_id;
            snap.characters.insert(burst_char_id, bch);

            snap.items.insert(
                ship_id,
                InventoryItemRecord {
                    item_id: ship_id,
                    type_id: 587,
                    owner_id: char_id,
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.items.insert(
                titan_ship_id,
                InventoryItemRecord {
                    item_id: titan_ship_id,
                    type_id: 671,
                    owner_id: char_id,
                    location_id: i64::from(sys_id),
                    flag: InventoryFlag::None,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.items.insert(
                burst_mod_id,
                InventoryItemRecord {
                    item_id: burst_mod_id,
                    type_id: burst_tid,
                    owner_id: burst_char_id,
                    location_id: burst_only_ship_id,
                    flag: InventoryFlag::HiSlot0,
                    quantity: 1,
                    singleton: true,
                    ..Default::default()
                },
            );
            snap.fleets.insert(
                fleet_id,
                FleetRecord {
                    fleet_id,
                    boss_id: char_id,
                    members: vec![char_id, target_cid, burst_char_id],
                    member_details: HashMap::from([
                        (
                            char_id,
                            FleetMemberRecord {
                                character_id: char_id,
                                role: FleetRole::FleetCommander,
                                job: 2,
                                ..Default::default()
                            },
                        ),
                        (
                            target_cid,
                            FleetMemberRecord {
                                character_id: target_cid,
                                role: FleetRole::SquadMember,
                                job: 0,
                                ..Default::default()
                            },
                        ),
                        (
                            burst_char_id,
                            FleetMemberRecord {
                                character_id: burst_char_id,
                                role: FleetRole::SquadMember,
                                job: 0,
                                ..Default::default()
                            },
                        ),
                    ]),
                    ..Default::default()
                },
            );
        });

        let expected_priv_mask = service_roles::ROLE_GMH
            | service_roles::ROLE_GML
            | service_roles::ROLE_GMS
            | service_roles::ROLE_ADMIN;

        // 1. charUnboundMgr.GetQAStarterSystemIDs & warRegistry.GMJoinDefender InsufficientRole
        let mut qa_session = auth_session(uid, char_id, corp_id, sys_id);
        qa_session.role = service_roles::ROLE_QA;
        let qa_err = ctx
            .dispatch_rpc(
                &mut qa_session,
                "charUnboundMgr",
                None,
                "GetQAStarterSystemIDs",
                &[],
                &kw,
                None,
            )
            .await
            .expect_err("QA role must not pass privileged charUnboundMgr GM gate");
        let (facts, _) = assert_rejected_wire_facts(
            "charUnboundMgr",
            "GetQAStarterSystemIDs",
            Some(char_id),
            &qa_err,
            "InsufficientRole",
            UserErrorKey::InsufficientRoles,
        );
        assert_eq!(
            facts,
            &RejectionFacts::InsufficientRole {
                required_role_mask: expected_priv_mask,
                actual_role_mask: service_roles::ROLE_QA,
                action: "charUnboundMgr.GetQAStarterSystemIDs".into(),
            }
        );

        let mut player_sess = auth_session(uid, char_id, corp_id, sys_id);
        player_sess.role = service_roles::ROLE_PLAYER_DEFAULT;
        let war_err = ctx
            .dispatch_rpc(
                &mut player_sess,
                "warRegistry",
                None,
                "GMJoinDefender",
                &[],
                &kw,
                None,
            )
            .await
            .expect_err("non-GM warRegistry.GMJoinDefender must fail");
        let (facts, _) = assert_rejected_wire_facts(
            "warRegistry",
            "GMJoinDefender",
            Some(char_id),
            &war_err,
            "InsufficientRole",
            UserErrorKey::InsufficientRoles,
        );
        assert_eq!(
            facts,
            &RejectionFacts::InsufficientRole {
                required_role_mask: expected_priv_mask,
                actual_role_mask: player_sess.role,
                action: "warRegistry.GMJoinDefender".into(),
            }
        );

        // 2. allianceRegistry.GMForceAcceptApplication GMRoleRequired
        let ally_err = ctx
            .dispatch_rpc(
                &mut player_sess,
                "allianceRegistry",
                None,
                "GMForceAcceptApplication",
                &[PyRep::Integer(corp_id)],
                &kw,
                None,
            )
            .await
            .expect_err("non-GM GMForceAcceptApplication must fail");
        let (facts, _) = assert_rejected_wire_facts(
            "allianceRegistry",
            "GMForceAcceptApplication",
            Some(char_id),
            &ally_err,
            "GMRoleRequired",
            UserErrorKey::InsufficientRoles,
        );
        assert_eq!(
            facts,
            &RejectionFacts::InsufficientRole {
                required_role_mask: service_roles::ROLE_GM_MASK,
                actual_role_mask: player_sess.role,
                action: "GMForceAcceptApplication".into(),
            }
        );

        // 3. character_gm_auth_slash::dispatch_createccpevent_slash InsufficientRole
        let mut gml_sess = player_sess.clone();
        gml_sess.role = service_roles::ROLE_GML;
        let ccp_inv = crate::router::slash_registry::SlashInvocation {
            raw: "/createccpevent 1 60 1 Gala | Desc",
            head_raw: "createccpevent",
            head_lower: "createccpevent".into(),
            rest: "1 60 1 Gala | Desc",
            had_whitespace_after_head: true,
        };
        let ccp_err = crate::services::character_gm_auth_slash::dispatch_createccpevent_slash(
            &ctx,
            &gml_sess,
            &ccp_inv,
        )
        .expect_err("ROLE_GML without ROLE_GMH must fail /createccpevent");
        assert_eq!(ccp_err.code, "InsufficientRole");
        assert!(matches!(
            ccp_err.client_error.as_deref(),
            Some(eve_proto::ClientError::Rejected {
                key: UserErrorKey::InsufficientRoles,
                facts,
                ..
            }) if facts == &RejectionFacts::InsufficientRole {
                required_role_mask: service_roles::ROLE_GMH,
                actual_role_mask: service_roles::ROLE_GML,
                action: "slash./createccpevent".into(),
            }
        ));
        let (ccp_wire, ccp_fb) = crate::router::rpc_fault_policy::map_call_req_error_with_telemetry(
            &crate::flight_recorder::FlightRecorder::new(),
            Some(char_id),
            "slash",
            "SlashCmd",
            &ccp_err,
        );
        assert!(!ccp_fb);
        assert!(matches!(
            ccp_wire,
            eve_proto::ClientError::User {
                key: UserErrorKey::SlashError,
                ..
            }
        ));

        // 4. character_gm_tools FittingValidationFailed (/fit drone into HiSlot0 = 11)
        let mut gm_sess = auth_session(uid, char_id, corp_id, sys_id);
        gm_sess.role = service_roles::ROLE_GM_MASK;
        gm_sess.ship_id = Some(ship_id);
        let fit_err = ctx
            .dispatch_rpc(
                &mut gm_sess,
                "slash",
                None,
                "SlashCmd",
                &[PyRep::String(format!("/fit {ship_id} {drone_tid} 11"))],
                &kw,
                None,
            )
            .await
            .expect_err("/fit drone into HiSlot0 must fail with FittingValidationFailed");
        assert_eq!(fit_err.code, "FittingValidationFailed");
        let Some(eve_proto::ClientError::Rejected { key, args, facts }) =
            fit_err.client_error.as_deref()
        else {
            panic!(
                "expected ClientError::Rejected on /fit error, got {:?}",
                fit_err.client_error
            );
        };
        assert_eq!(*key, UserErrorKey::ModuleFitFailed);
        assert!(args
            .iter()
            .any(|(k, v)| k == "moduleName" && v == &PyRep::String(format!("TestType_{drone_tid}"))));
        assert!(matches!(
            facts,
            RejectionFacts::FittingValidationFailed {
                ship_id: Some(sid),
                item_id: None,
                module_type_id: Some(tid),
                reason,
            } if *sid == ship_id && *tid == i64::from(drone_tid) && reason.contains("cannot be fitted")
        ));

        // 5. fleet_social_finder_tactical: LockFromBroadcast while docked
        let mut docked_fleet_sess = auth_session(uid, char_id, corp_id, sys_id);
        docked_fleet_sess.station_id = Some(60_003_760);
        docked_fleet_sess.ship_id = Some(ship_id);
        docked_fleet_sess.fleet_id = Some(fleet_id);
        let lock_err =
            crate::services::fleet_social::fleet_social_finder_tactical::handle_fleet_watchlist_ops(
                &ctx,
                &mut docked_fleet_sess,
                "LockFromBroadcast",
                &[PyRep::Integer(target_cid)],
            )
            .await
            .expect("handled")
            .expect_err("docked LockFromBroadcast must fail with ShipNotInSpace");
        assert_ship_not_in_space(
            "fleet_social_finder_tactical",
            "handle_fleet_watchlist_ops",
            Some(char_id),
            &lock_err,
            ship_id,
            Some(char_id),
            Some(sys_id),
            "lock_broadcast_target",
        );

        // 6. fleet_social_bookmarks: BookmarkLocation when ship ball is absent
        let mut space_sess = auth_session(uid, char_id, corp_id, sys_id);
        space_sess.ship_id = Some(ship_id);
        ctx.sync_session(&mut space_sess);
        let bm_err = ctx
            .dispatch_rpc(
                &mut space_sess,
                "bookmark",
                None,
                "BookmarkLocation",
                &[PyRep::String("Safe Spot".into())],
                &kw,
                None,
            )
            .await
            .expect_err("in-space BookmarkLocation without ship ball must fail");
        assert_ship_not_in_space(
            "bookmark",
            "BookmarkLocation",
            Some(char_id),
            &bm_err,
            ship_id,
            Some(char_id),
            Some(sys_id),
            "bookmark_in_space",
        );

        // 7. fleetMgr.WarpToMember while caller is docked -> fleet_social_fleet_ops ShipNotInSpace
        let sys_h = ctx.systems.get_or_spawn(sys_id);
        let _ = sys_h
            .spawn_ball(eve_destiny::Ball {
                id: ship_id + 1,
                type_id: 587,
                position: glam::DVec3::new(500_000.0, 0.0, 0.0),
                velocity: glam::DVec3::ZERO,
                max_velocity: 300.0,
                inertia: 1.0,
                mass: 1_000_000.0,
                radius: 40.0,
                speed_fraction: 0.0,
                mode: eve_destiny::MovementMode::Stop,
            })
            .await;
        docked_fleet_sess.character_id = Some(char_id);
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&char_id).unwrap().station_id = Some(60_003_760);
        });
        let fleet_warp_err = ctx
            .dispatch_rpc(
                &mut docked_fleet_sess,
                "fleetMgr",
                None,
                "WarpToMember",
                &[PyRep::Integer(target_cid)],
                &kw,
                None,
            )
            .await
            .expect_err("WarpToMember while caller is docked must fail with ShipNotInSpace");
        assert_ship_not_in_space(
            "fleetMgr",
            "WarpToMember",
            Some(char_id),
            &fleet_warp_err,
            ship_id,
            Some(char_id),
            Some(sys_id),
            "fleet_warp",
        );
        ctx.db.with_mut_snapshot(|snap| {
            snap.characters.get_mut(&char_id).unwrap().station_id = None;
        });

        // 8. corp_registry_burst_fallback: dogmaIM.Activate burst fallback when ball absent
        let mut burst_sess = auth_session(burst_uid, burst_char_id, corp_id, sys_id);
        burst_sess.ship_id = Some(burst_only_ship_id);
        burst_sess.fleet_id = Some(fleet_id);
        ctx.sync_session(&mut burst_sess);
        let burst_err = ctx
            .dispatch_rpc(
                &mut burst_sess,
                "dogmaIM",
                None,
                "Activate",
                &[PyRep::Integer(burst_mod_id)],
                &kw,
                None,
            )
            .await
            .expect_err("burst fallback without ship ball must fail");
        assert_ship_not_in_space(
            "dogmaIM",
            "Activate",
            Some(burst_char_id),
            &burst_err,
            burst_only_ship_id,
            Some(burst_char_id),
            Some(sys_id),
            "command_burst",
        );

        // 9. character_clone_jump_rules: activate_clone_vat_bay unknown module
        let vat_err = crate::services::character_clone_jump_rules::activate_clone_vat_bay(
            &ctx,
            &sys_h,
            char_id,
            titan_ship_id,
            missing_mod_id,
        )
        .await
        .expect_err("activate_clone_vat_bay with missing module must fail");
        let (facts, _) = assert_rejected_wire_facts(
            "dogmaIM",
            "Activate",
            Some(char_id),
            &vat_err,
            "ModuleNotFound",
            UserErrorKey::ItemNotFound,
        );
        assert_eq!(
            facts,
            &RejectionFacts::ModuleNotFound {
                module_id: missing_mod_id,
                owner_entity_id: Some(titan_ship_id),
                type_id: None,
            }
        );

        // 10. character_expert_systems: node_graph.process_client_graph_message AIR NPE gate
        ctx.db.with_mut_snapshot(|snap| {
            snap.npe_progress.insert(
                char_id,
                eve_db::NpeProgressRecord {
                    character_id: char_id,
                    node_graph_id: 473,
                    current_node_id: 1,
                    completed: false,
                    career_goal_progress: HashMap::new(),
                    claimed_goals: HashSet::new(),
                },
            );
        });
        let mut npe_session = auth_session(uid, char_id, corp_id, sys_id);
        let npe_err = ctx
            .dispatch_rpc(
                &mut npe_session,
                "node_graph",
                None,
                "process_client_graph_message",
                &[
                    PyRep::Integer(473),
                    PyRep::Integer(0),
                    PyRep::String("complete_air_npe".into()),
                ],
                &kw,
                None,
            )
            .await
            .expect_err("non-GM AIR NPE control message must fail");
        let (facts, _) = assert_rejected_wire_facts(
            "node_graph",
            "process_client_graph_message",
            Some(char_id),
            &npe_err,
            // rpc-lint: allow "InsufficientRole" is the expected BridgeRpcError code, not a node_graph RPC
            "InsufficientRole",
            UserErrorKey::InsufficientRoles,
        );
        assert_eq!(
            facts,
            &RejectionFacts::InsufficientRole {
                required_role_mask: service_roles::ROLE_GM_MASK,
                actual_role_mask: npe_session.role,
                action: "air_npe_control_graph".into(),
            }
        );
        let _ = SessionState::new(1);
    }

    #[tokio::test]
    async fn social_and_core_slash_registry_full_72_bijection_and_dispatch_parity() {
        use crate::router::slash_registry::{dispatch_slash_command_async, SlashDispatchOutcome};

        let ctx = test_ctx();
        let reg = ctx.slash_registry();
        let all = reg.all_remote_slash_commands();
        assert_eq!(all.len(), 72, "expected 72 total advertised slash commands (27 core + 45 social)");
        assert!(all.windows(2).all(|w| w[0] < w[1]));

        let qa_gm = service_roles::ROLE_QA | service_roles::ROLE_GM_MASK;
        let spawn_gm = service_roles::ROLE_SPAWN | service_roles::ROLE_GM_MASK;
        let high_gm = service_roles::ROLE_GMH
            | service_roles::ROLE_GMS
            | service_roles::ROLE_ADMIN
            | service_roles::ROLE_ROLEADMIN;

        assert_eq!(reg.required_slash_role("/whoami"), qa_gm);
        assert_eq!(reg.required_slash_role("/WHOAMI"), service_roles::ROLE_GM_MASK);
        assert_eq!(reg.required_slash_role("whoami"), service_roles::ROLE_GM_MASK);
        assert_eq!(reg.required_slash_role("/online"), qa_gm);
        assert_eq!(
            reg.slash_command_usage("/online"),
            Some("/online [moduleID|all] - Online fitted modules")
        );
        assert_eq!(reg.required_slash_role("/location"), qa_gm);
        assert_eq!(reg.required_slash_role("/getattr me 37"), qa_gm);
        assert_eq!(reg.required_slash_role("/moveme 30000142"), qa_gm);
        assert_eq!(reg.required_slash_role("/translocate 30000142"), qa_gm);
        assert_eq!(reg.required_slash_role("/spawn 587 1"), spawn_gm);
        assert_eq!(reg.required_slash_role("/unspawn 123"), spawn_gm);
        assert_eq!(reg.required_slash_role("/despawn 123"), spawn_gm);
        assert_eq!(reg.required_slash_role("/spawnnpc 1001"), spawn_gm);
        assert_eq!(reg.required_slash_role("/role 1 GMH"), high_gm);
        assert_eq!(reg.required_slash_role("/createccpevent 1 2 3 hi"), high_gm);
        assert_eq!(reg.required_slash_role("/giveisk 100"), service_roles::ROLE_GM_MASK);
        assert_eq!(reg.required_slash_role("/WHOAMI"), service_roles::ROLE_GM_MASK);

        let gm_reason = reg.format_remote_command_list_reason(service_roles::ROLE_GM_MASK);
        assert!(gm_reason.contains("'giveisk'") && gm_reason.contains("'heal'"));
        let help_all = reg.format_slash_help(service_roles::ROLE_GM_MASK, None);
        assert!(help_all.starts_with("Available slash commands (72): "));
        assert!(reg.format_slash_help(service_roles::ROLE_GM_MASK, Some("/load")).contains("/load"));
        assert!(reg.format_slash_help(service_roles::ROLE_GM_MASK, Some("tidi")).contains("no detailed usage entry"));
        assert!(reg.format_slash_help(service_roles::ROLE_GML, Some("role")).contains("requires a higher role"));

        let demo_uid = ctx
            .db
            .with_snapshot(|s| s.accounts.values().next().map(|a| a.user_id))
            .expect("seeded account");
        let cid = 90_000_001_i64;
        let sys_id = 30_000_142_u32;
        let ship_id = ctx
            .db
            .with_snapshot(|s| s.characters.get(&cid).map(|c| c.active_ship_id))
            .filter(|&id| id > 0)
            .unwrap_or(100_000_001);
        let mut sess = auth_session(demo_uid, cid, 98_000_001, sys_id);
        sess.ship_id = Some(ship_id);

        // Role gates + sync fast-path + admin/gameplay execution via SlashRegistry.
        sess.role = service_roles::ROLE_GML;
        let help_gml = dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/help".into())])
            .await
            .expect("/help succeeds");
        assert!(help_gml.as_str().is_some_and(|s| s.contains("/giveisk") && s.contains("/heal")));
        let help_role = dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/help role".into())])
            .await
            .expect("/help role");
        assert!(help_role.as_str().is_some_and(|s| s.contains("/role: requires a higher role")));

        let SlashDispatchOutcome::Handled(Ok(sync_isk)) =
            reg.dispatch_slash_command(&ctx, &sess, "slash", &[PyRep::String("/giveisk 250".into())])
        else {
            panic!("expected sync Ok for /giveisk");
        };
        assert!(sync_isk.dict_get("newBalanceISK").is_some());

        sess.role = service_roles::ROLE_GM_MASK
            | service_roles::ROLE_ADMIN
            | service_roles::ROLE_ROLEADMIN
            | service_roles::ROLE_SPAWN
            | service_roles::ROLE_QA;
        ctx.db.with_mut_snapshot(|snap| {
            snap.accounts.insert(
                "social_slash_target".into(),
                eve_db::AccountRecord {
                    user_id: 77_702,
                    username: "social_slash_target".into(),
                    password_token: String::new(),
                    role: eve_db::service_roles::ROLE_PLAYER_DEFAULT,
                    banned_until_unix: None,
                    ban_reason: None,
                },
            );
            if let Some(ch) = snap.characters.get_mut(&cid) {
                ch.station_id = None;
                ch.structure_id = None;
                ch.solar_system_id = sys_id;
                ch.active_ship_id = ship_id;
            }
        });
        let _ = ctx
            .systems
            .get_or_spawn(sys_id)
            .spawn_ball_with_combat(
                eve_destiny::Ball {
                    id: ship_id,
                    type_id: 606,
                    position: glam::DVec3::ZERO,
                    velocity: glam::DVec3::ZERO,
                    max_velocity: 300.0,
                    inertia: 1.0,
                    mass: 1_000_000.0,
                    radius: 30.0,
                    speed_fraction: 0.0,
                    mode: eve_destiny::MovementMode::Stop,
                },
                eve_destiny::CombatState::default(),
            )
            .await;

        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/ban social_slash_target 600 test".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/unban social_slash_target".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/suspend social_slash_target 300 wait".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/unsuspend social_slash_target".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/role social_slash_target GML".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/kick social_slash_target bye".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/giveitem 34 25".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/createitem 587 1".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/setskill 3300 4".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/giveskill 3300 0".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/spawnnpc 587".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/tr me 30000144".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/teleport 30000142".into())]).await.is_ok());
        assert!(dispatch_slash_command_async(&ctx, &mut sess, "publicQaToolsServer", &[PyRep::String("/heal".into())]).await.is_ok());

        for cmd in [
            "/setattr me 37 450.5",
            "/getattr me 37",
            "/fit me 2048",
            "/load me 2048 1",
            "/contact 90000002 6.0",
            "/standing 90000002 4.0",
            "/downtime",
            "/tidi status",
            "/reinforce",
            "/autotidi off",
            "/energy 500",
            "/secstatus 3.5",
            "/season reset_goals",
            "/session",
            "/backintime me",
            "/soak logi status",
            "/deadwarp status",
            "/sysjunkclear",
        ] {
            assert!(
                dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String(cmd.into())])
                    .await
                    .is_ok(),
                "{cmd}"
            );
        }

        let mut qa_sess = auth_session(demo_uid, cid, 98_000_001, sys_id);
        qa_sess.role = service_roles::ROLE_QA;
        for ok_cmd in ["/whoami", "/online", "/location", "/moveme 30000144", "/translocate 30000142"] {
            assert!(
                dispatch_slash_command_async(&ctx, &mut qa_sess, "publicQaToolsServer", &[PyRep::String(ok_cmd.into())])
                    .await
                    .is_ok(),
                "{ok_cmd}"
            );
        }

        let spawn_err = dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/spawn 99999999 587 2".into())])
            .await
            .expect_err("unknown 3-arg /spawn must reject");
        assert_eq!(spawn_err.code, "CharacterNotFound"); // rpc-lint: allow MachoNet error code assertion
        let wreck_err = dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/spawnwreck 99999999 587 2".into())])
            .await
            .expect_err("unknown 3-arg /spawnwreck must reject");
        assert_eq!(wreck_err.code, "CharacterNotFound"); // rpc-lint: allow MachoNet error code assertion
        let upper_err = dispatch_slash_command_async(&ctx, &mut sess, "slash", &[PyRep::String("/WHOAMI".into())])
            .await
            .expect_err("/WHOAMI exact-case rejected");
        assert_eq!(upper_err.code, "UnknownSlashCommand"); // rpc-lint: allow MachoNet error code assertion
    }
}
