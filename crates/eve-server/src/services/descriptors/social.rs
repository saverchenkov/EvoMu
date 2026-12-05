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
        file: "services/character_energy.rs",
        rpcs: crate::services::character_energy::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_expert_systems.rs",
        rpcs: crate::services::character_expert_systems::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_certificates.rs",
        rpcs: crate::services::character_certificates::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_access_group_bookmarks.rs",
        rpcs: crate::services::fleet_social::fleet_social_access_group_bookmarks::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_finder_tactical.rs",
        rpcs: crate::services::fleet_social::fleet_social_finder_tactical::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_bookmarks.rs",
        rpcs: crate::services::fleet_social::fleet_social_bookmarks::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_skill_ops.rs",
        rpcs: crate::services::character_skill_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/corp_registry_ops.rs",
        rpcs: crate::services::corp_registry_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_clones_implants.rs",
        rpcs: crate::services::character_skills::character_clones_implants::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_skills_helpers.rs",
        rpcs: crate::services::character_skills::character_skills_helpers::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_contacts.rs",
        rpcs: crate::services::character_skills::character_contacts::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_fleet_ops.rs",
        rpcs: crate::services::fleet_social::fleet_social_fleet_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_fleets.rs",
        rpcs: crate::services::fleet_social::fleet_social_fleets::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_chat_auth_ops.rs",
        rpcs: crate::services::fleet_social::fleet_social_chat::fleet_social_chat_auth_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_mail.rs",
        rpcs: crate::services::fleet_social::fleet_social_mail::RPCS,
    },
    CompiledRpcModule {
        file: "services/mailing_lists_ops.rs",
        rpcs: crate::services::fleet_social::fleet_social_mail::mailing_lists_ops::RPCS,
    },
    CompiledRpcModule {
        file: "services/social_corp_fleet.rs",
        rpcs: crate::services::social_corp_fleet::RPCS,
    },
    CompiledRpcModule {
        file: "services/social_wars.rs",
        rpcs: crate::services::social_corp_fleet::social_wars::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_corp_gov.rs",
        rpcs: crate::services::fleet_social::fleet_social_corp_gov::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_corp_tail_dispatch.rs",
        rpcs: crate::services::fleet_social::fleet_social_corp_tail_dispatch::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social.rs",
        rpcs: crate::services::fleet_social::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_chat.rs",
        rpcs: crate::services::fleet_social::fleet_social_chat::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_lifecycle.rs",
        rpcs: crate::services::character_lifecycle::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_skills.rs",
        rpcs: crate::services::character_skills::RPCS,
    },
    CompiledRpcModule {
        file: "services/character_gm_tools.rs",
        rpcs: crate::services::character_skills::character_gm_tools::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_corps.rs",
        rpcs: crate::services::fleet_social::fleet_social_corps::RPCS,
    },
    CompiledRpcModule {
        file: "services/fleet_social_scanning.rs",
        rpcs: crate::services::fleet_social::fleet_social_scanning::RPCS,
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
        crate::services::social_corp_fleet::social_corp_projects::record_server_project_activity(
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

        let ctx_repo = ServerContext::with_repository(Arc::clone(&db));
        assert!(ctx_repo
            .installed_service_layer_bundles()
            .contains(&"social_lifecycle"));
        assert!(ctx_repo
            .social_extras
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

        let ctx_default = ServerContext::new();
        assert!(ctx_default
            .installed_service_layer_bundles()
            .contains(&"social_lifecycle"));
        let ctx_sde = ServerContext::with_sde_and_repository(
            Arc::new(SdeRegistry::with_canonical_seed()),
            Arc::new(WorldRepository::new_empty()),
        );
        assert!(ctx_sde
            .installed_service_layer_bundles()
            .contains(&"social_lifecycle"));

        // Verify `mark_signature_scanned` dispatches through the social gameplay-event hook to
        // advance `ScanSignatures` corporation projects without direct `router -> social` deps.
        let now_s = ctx_repo.now_unix();
        let (proj_id, _) = crate::services::social_corp_fleet::social_corp_projects::create_canonical_project(
            &ctx_repo.db,
            crate::services::social_corp_fleet::social_corp_projects::CanonicalProjectSpec {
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
}
