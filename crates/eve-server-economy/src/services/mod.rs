//! Economy domain service modules and explicit non-economy re-export facade (`#1682`).

#![forbid(unsafe_code)]

pub mod descriptors;

// Moved `economy` layer modules (`29` production modules here + `descriptors/economy.rs` + nested submodules).
pub mod contracts_service;
pub use contracts_service as contracts;
pub mod fast_checkout_and_activity;
pub mod hypernet_raffle_ops;
pub mod industry_pi;
pub mod lp_store;
pub mod lp_store_catalog;
pub mod market_contracts;
pub mod market_price_history;
pub mod market_trading;
pub mod quasar_economy_planetary_industry;
pub mod repair_service;
pub mod wallet_ledger;
pub mod wallet_serverops;
pub mod wallet_services_ext;

#[cfg(test)]
mod contracts_courier_and_auction_unit_tests;
#[cfg(test)]
mod contracts_deep_extra_unit_tests;
#[cfg(test)]
mod contracts_service_extra_unit_tests;
#[cfg(test)]
mod contracts_wtb_and_auction_lifecycle_unit_tests;
#[cfg(test)]
mod industry_deep_extra_unit_tests;
#[cfg(test)]
mod industry_jobs_and_facilities_unit_tests;
#[cfg(test)]
mod market_crossed_order_fills_unit_tests;
#[cfg(test)]
mod market_orders_deep_extra_unit_tests;
#[cfg(test)]
mod market_orders_escrow_extra_unit_tests;
#[cfg(test)]
mod market_price_history_extra_unit_tests;
#[cfg(test)]
mod market_quote_deep_extra_unit_tests;
#[cfg(test)]
mod pi_helpers_extra_unit_tests;
#[cfg(test)]
mod planetary_interaction_deep_extra_unit_tests;
#[cfg(test)]
mod plex_ship_skyhook_link_security_tests;
#[cfg(test)]
mod reprocessing_deep_extra_unit_tests;
#[cfg(test)]
mod wallet_accounting_store_deep_extra_unit_tests;
#[cfg(test)]
mod wallet_services_ext_extra_unit_tests;
#[cfg(test)]
mod wallet_station_direct_trade_unit_tests;

// Explicit non-colliding re-exports of staying `eve-server` services called by `economy` modules.
#[allow(unused_imports)]
pub use eve_server::services::{
    account_services, agents_missions, combat_crimewatch, combat_npc_encounters, domain_err_to_rpc,
    fitting_containers_ships, fw_services, inventory_bound, inventory_fitting,
    inventory_fitting_rpc, inventory_stacking, lookup_svc, macho_cluster_mgmt, mining_advanced,
    mining_cycle, mining_sites, notify_emitters_character_services, notify_emitters_fleet_combat,
    notify_emitters_missing, notify_emitters_missing2, notify_emitters_skills_trade_godma,
    notify_emitters_tournaments_anomalies, project_discovery, pve_abyssal_hazards,
    pve_dungeon_runtime, pve_special_sites, quasar_auth_user, quasar_campaign_state,
    quasar_career_goals, quasar_char_skill_services, quasar_cosmetics_live,
    quasar_entitlement_membership, quasar_fleet_navigation_services, quasar_payment_store,
    quasar_payment_store_types, quasar_social_chat, quasar_social_corp, serverops_cluster,
    sov_gameplay, sov_services, space_destiny, space_entity_mining, space_mining_harvest,
    station_structure, station_structure_handlers, store_purchase_engine,
    structure_profile_services,
};
