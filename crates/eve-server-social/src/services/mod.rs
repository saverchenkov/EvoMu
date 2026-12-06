//! Social domain service modules and explicit non-social re-export facade (`#1682`).

#![forbid(unsafe_code)]

pub mod descriptors;

// Moved `social` layer modules (`17` production modules + nested submodules + unit test modules).
pub mod character_certificates;
pub mod character_clone_jump_rules;
pub mod character_energy;
pub mod character_expert_systems;
pub mod character_gm_auth_slash;
pub mod character_gm_helpers;
pub mod character_lifecycle;
pub mod character_skill_ops;
pub mod character_skills;
pub use character_skills::character_contacts;
pub mod corp_gov_delegation;
pub mod corp_medals_bulletins;
pub mod corp_registry_ops;
pub mod fleet_social;
pub mod fleet_social_chat_acl_helpers;
pub mod gm_soak_commands;
pub mod mail_notify;
pub mod social_corp_fleet;

#[cfg(test)]
mod character_gm_tools_extra_unit_tests;
#[cfg(test)]
mod character_lifecycle_extra_unit_tests;
#[cfg(test)]
mod character_skill_clone_deep_extra_unit_tests;
#[cfg(test)]
mod character_skill_ops_extra_unit_tests;
#[cfg(test)]
mod character_skills_extra_unit_tests;
#[cfg(test)]
mod character_skills_injection_and_rpcs_unit_tests;
#[cfg(test)]
mod corp_goal_crate_reprocess_security_tests;
#[cfg(test)]
mod corp_gov_votes_sanctions_deep_extra_unit_tests;
#[cfg(test)]
mod corp_registry_actions_and_tracking_unit_tests;
#[cfg(test)]
mod corp_registry_ops_extra_unit_tests;
#[cfg(test)]
mod corp_registry_roles_deep_extra_unit_tests;
#[cfg(test)]
mod fleet_social_calendar_ops_extra_unit_tests;
#[cfg(test)]
mod fleet_social_chat_extra_unit_tests;
#[cfg(test)]
mod fleet_social_corp_assets_and_aggression_unit_tests;
#[cfg(test)]
mod fleet_social_corp_gov_extra_unit_tests;
#[cfg(test)]
mod fleet_social_corp_shares_and_votes_unit_tests;
#[cfg(test)]
mod fleet_social_corp_tail_dispatch_extra_unit_tests;
#[cfg(test)]
mod fleet_social_corp_tail_extra_unit_tests;
#[cfg(test)]
mod fleet_social_deep_extra_unit_tests;
#[cfg(test)]
mod fleet_social_extra_unit_tests;
#[cfg(test)]
mod fleet_social_finder_tactical_extra_unit_tests;
#[cfg(test)]
mod fleet_social_persistence_extra_unit_tests;
#[cfg(test)]
mod mail_chat_notifications_deep_extra_unit_tests;
#[cfg(test)]
mod mailing_lists_ops_extra_unit_tests;
#[cfg(test)]
mod social_alliance_and_corp_delivery_unit_tests;
#[cfg(test)]
mod social_corp_fleet_extra_unit_tests;

// Explicit non-colliding re-exports of staying `eve-server` services called by `social` modules.
#[allow(unused_imports)]
pub use eve_server::services::{
    account_services, agents_missions, air_npe_nodegraph_runner, auth_cache,
    campaigns_and_milestones, char_selection, client_login, cluster_macho_misc_services,
    combat_crimewatch, config_service, crate_loot_service, domain_err_to_rpc,
    fitting_containers_ships, fleet_social_scanning, fw_enlistment, fw_gameplay, fw_services,
    implant_plugging, insurgency_complex_ops, insurgency_services, inventory_bound,
    inventory_fitting, inventory_fitting_rpc, jump_clone_names, lookup_svc, map_service,
    mobile_deployables, mobile_deployables_ext,
    nav_warp_interdiction, notify_emitters_channel_events, notify_emitters_character_services,
    notify_emitters_combat_ess_progression, notify_emitters_fleet_combat,
    notify_emitters_operations_nodegraph, notify_emitters_seasons_tactical,
    notify_emitters_skills_trade_godma, operations_manager, operations_manager_helpers,
    pve_abyssal_hazards, pve_crab_beacons, pve_dungeon_runtime, pve_dungeon_runtime_hooks,
    pve_dungeon_runtime_rpc, pve_ess_reserve_banks, pve_exploration, pve_homefront_runtime,
    pve_incursion_sites, pve_special_sites, pve_special_sites_abyssal, pve_special_sites_combat,
    quasar_auth_user, quasar_career_goals, quasar_payment_store, quasar_payment_store_types,
    quasar_social_chat, quasar_social_corp, quasar_sov_services, season_manager, serverops_cluster,
    social_corp_projects, sov_gameplay, sov_services, space_destiny, space_nav_movement_guard,
    station_structure, structure_acl_defense_rules, structure_control_ops,
    structure_profile_services, tactical_modules, tourney_service, wormhole_lifecycle_ops,
    wormhole_pve_seeding,
};

// Explicit re-exports of moved `eve-server-economy` services called by `social` modules.
#[allow(unused_imports)]
pub use eve_server_economy::services::{
    contracts_service, industry_pi, lp_store, market_contracts, market_trading, wallet_ledger,
    wallet_serverops, wallet_services_ext,
};

#[cfg(any(test, feature = "testkit"))]
#[allow(unused_imports)]
pub use eve_server::services::{drone_test_helpers, fighter_test_helpers, mission_fixture, npc_runtime_test_helpers};
